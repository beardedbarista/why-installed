//! Takes the lines that wait in the terminal, so that nothing typed ahead is
//! read as an answer.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::thread;
use std::time::{Duration, Instant};

/// Two flags of `open`, from Linux's `fcntl.h`, the same on x86-64 and arm64:
/// the terminal does not become the controlling one, and a read that would wait
/// fails instead.
const O_NOCTTY: i32 = 0o400;
const O_NONBLOCK: i32 = 0o4000;

/// How much is read at most, for how long, and through how many ends in a row,
/// so that input that never stops does not hold the program.
const MOST: usize = 1 << 20;
const LONGEST: Duration = Duration::from_millis(500);
const MOST_ENDS: usize = 100;

/// What waits in the terminal, after `pause`: whole lines, and half a line only
/// if it arrived while the shell was still reading the command. Nothing if the
/// terminal cannot be opened.
#[must_use]
pub fn waiting_lines(pause: Duration) -> Vec<u8> {
    thread::sleep(pause);
    // An opening of its own, so that not waiting holds for this one alone and
    // not for standard input, which the shell goes on to use.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK | O_NOCTTY)
        .open("/dev/tty");
    match opened {
        Ok(mut terminal) => drain(&mut terminal),
        Err(_) => Vec::new(),
    }
}

/// All that can be read until a read would wait or fails, or the input ends.
fn drain(source: &mut dyn Read) -> Vec<u8> {
    drain_within(source, LONGEST)
}

/// As [`drain`], for `longest` at most.
fn drain_within(source: &mut dyn Read, longest: Duration) -> Vec<u8> {
    let start = Instant::now();
    let mut waiting = Vec::new();
    let mut buffer = [0; 4_096];
    // A terminal reads as ended for each Ctrl-D that waits, and may have lines
    // after it. Only many ends in a row are the end.
    let mut ends = 0;
    while waiting.len() < MOST && start.elapsed() < longest {
        match source.read(&mut buffer) {
            Ok(0) if ends == MOST_ENDS => break,
            Ok(0) => ends = ends.saturating_add(1),
            Ok(read) => {
                ends = 0;
                waiting.extend(buffer.iter().take(read));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    waiting
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind, Read};
    use std::time::{Duration, Instant};

    use super::{drain, drain_within};

    /// Gives one result for each read, and then would block.
    struct Steps(Vec<io::Result<&'static [u8]>>);

    impl Read for Steps {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.0.remove(0)?.read(buffer)
        }
    }

    /// Input that never stops.
    struct Endless(fn() -> io::Result<usize>);

    impl Read for Endless {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            (self.0)()
        }
    }

    /// Nothing ever arrives for a long while. Then the next read would block, so
    /// that a missing limit fails the test instead of hanging it.
    struct Never(Instant);

    impl Read for Never {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if self.0.elapsed() < Duration::from_secs(30) {
                return Err(ErrorKind::Interrupted.into());
            }
            Err(ErrorKind::WouldBlock.into())
        }
    }

    /// The program's own time limit, not one that a test chose.
    #[test]
    fn gives_up_by_itself_when_nothing_ever_arrives() {
        let start = Instant::now();
        assert_eq!(drain(&mut Never(start)), b"");
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn reads_until_it_would_block_or_ends() {
        let mut steps = Steps(vec![
            Ok(b"one\n"),
            Err(ErrorKind::Interrupted.into()),
            Ok(b"two\n"),
        ]);
        assert_eq!(drain(&mut steps), b"one\ntwo\n");

        // Ctrl-D typed ahead reads as an end, with more after it.
        let mut steps = Steps(vec![Ok(b"one\n"), Ok(b""), Ok(b"two\n")]);
        steps.0.extend((0..=100).map(|_| Ok(&b""[..])));
        steps.0.push(Ok(b"never read"));
        assert_eq!(drain(&mut steps), b"one\ntwo\n");

        let mut steps = Steps(vec![
            Ok(b"one\n"),
            Err(ErrorKind::Other.into()),
            Ok(b"two\n"),
        ]);
        assert_eq!(drain(&mut steps), b"one\n");
    }

    #[test]
    fn reads_past_two_ctrl_d_typed_ahead() {
        let mut steps = Steps(vec![Ok(b""), Ok(b""), Ok(b"a line\n")]);
        assert_eq!(drain(&mut steps), b"a line\n");
    }

    #[test]
    fn reads_past_a_hundred_ends_in_a_row() {
        let mut steps = Steps((0..100).map(|_| Ok(&b""[..])).collect());
        steps.0.push(Ok(b"a line\n"));
        assert_eq!(drain(&mut steps), b"a line\n");
    }

    #[test]
    fn stops_on_input_that_never_does() {
        // Time enough for all of it, however slow the machine.
        let ample = Duration::from_secs(3_600);
        let full = drain_within(&mut Endless(|| Ok(4_096)), ample);
        assert_eq!(full.len(), 1 << 20);
        // Nothing arrives, and it never says to wait: time runs out.
        let short = Duration::from_millis(10);
        let none = drain_within(&mut Endless(|| Err(ErrorKind::Interrupted.into())), short);
        assert_eq!(none, b"");
    }
}
