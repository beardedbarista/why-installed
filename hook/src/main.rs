//! The program apt runs before it installs. It must always exit 0.
//!
//! It appends one line to the log, or nothing if a fact in it is missing. Only
//! the offset from UTC and the size of apt's log may be left empty. It reports no failure: nothing it
//! could do about one is worth disturbing apt.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hook::{HookLine, MAX_OFFSET};

mod process;

/// Created by `scripts/hook.sh`, never by the hook.
const LOG: &str = "/var/log/why-installed/hook.log";

/// Apt's log, which gets the entry for this run after the hook has ended.
const APT_LOG: &str = "/var/log/apt/history.log";

/// Says which time zone apt is in.
const DATE: &str = "/usr/bin/date";

/// How long `date` may take. Apt stops the hook after 2 seconds, and the line
/// must be written before then.
const DATE_LIMIT: Duration = Duration::from_secs(1);

/// How often to look whether `date` has ended.
const POLL: Duration = Duration::from_micros(100);

/// An offset and its newline are 6 bytes. More than this is never read.
const MOST_PRINTED: u64 = 16;

fn main() {
    // `None` means nothing was recorded. The exit code is 0 either way.
    record();
}

/// Appends the line for the apt command that is running, if there is one.
fn record() -> Option<()> {
    let apt = process::find_apt(std::process::id(), process::read)?;
    if apt.command.is_empty() {
        return None;
    }
    // Before the clock is read, and before `date`, which can take a while.
    let position = file_size(Path::new(APT_LOG));
    let since_1970 = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let line = HookLine {
        time: i64::try_from(since_1970.as_secs()).ok()?,
        offset: utc_offset(
            DATE,
            std::env::var_os("TZ").as_deref(),
            std::env::var_os("TZDIR").as_deref(),
        ),
        uid: user_id(std::env::var_os("SUDO_UID").as_deref())?,
        position,
        folder: process::folder_name(apt.folder),
        command: apt.command,
    }
    .encode();
    let mut log = OpenOptions::new().append(true).open(LOG).ok()?;
    // One write call, so that two hooks cannot interleave their lines.
    let written = log.write(&line).ok()?;
    if written == line.len() {
        return Some(());
    }
    // A full disk cut the line short. What is left of it would read as a
    // different command, so take it out rather than finish it.
    cut_back(&mut log, written);
    None
}

/// The size of the file at `path` in bytes, 0 if there is none. `None` if it
/// cannot be told, or if it is not a regular file. Its contents are not read.
fn file_size(path: &Path) -> Option<u64> {
    match fs::metadata(path) {
        Ok(found) => found.is_file().then_some(found.len()),
        Err(error) => (error.kind() == ErrorKind::NotFound).then_some(0),
    }
}

/// `date +%z`, with nothing in its environment but what says which zone apt is
/// in.
fn date_command(program: &str, tz: Option<&OsStr>, tzdir: Option<&OsStr>) -> Command {
    let mut date = Command::new(program);
    date.arg("+%z").env_clear().env("LC_ALL", "C");
    if let Some(tz) = tz {
        date.env("TZ", tz);
    }
    if let Some(tzdir) = tzdir {
        date.env("TZDIR", tzdir);
    }
    date
}

/// How far ahead of UTC local time is, in seconds, in the zone that `tz` names,
/// or the computer's zone without it. Apt gives the hook its own environment, so
/// with its `TZ` this is the zone apt logs in. `None` if `program` does not say.
fn utc_offset(program: &str, tz: Option<&OsStr>, tzdir: Option<&OsStr>) -> Option<i32> {
    let mut date = date_command(program, tz, tzdir);
    parse_offset(&output_within(&mut date, DATE_LIMIT)?)
}

/// Runs `command` with nothing on standard input or error, and gives the start
/// of what it printed if it succeeded within `limit`. One that takes longer is
/// killed. Nothing here waits for anything but that limit.
fn output_within(command: &mut Command, limit: Duration) -> Option<Vec<u8>> {
    // A socket and not a pipe, because reading it can be told never to wait.
    let (ours, theirs) = UnixStream::pair().ok()?;
    ours.set_nonblocking(true).ok()?;
    let start = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(theirs))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if start.elapsed() >= limit {
            // It is not waited for, since that could hang too. Once the hook
            // has ended, the system clears it away.
            child.kill().ok()?;
            return None;
        }
        thread::sleep(POLL);
    };
    if !status.success() {
        return None;
    }
    let mut printed = Vec::new();
    match ours.take(MOST_PRINTED).read_to_end(&mut printed) {
        Ok(_) => Some(printed),
        // The other end is still open: `command` holds it, and a child that
        // the program left behind may too.
        Err(error) if error.kind() == ErrorKind::WouldBlock => Some(printed),
        Err(_) => None,
    }
}

/// Reads `+hhmm` or `-hhmm`, as `date +%z` prints it.
fn parse_offset(printed: &[u8]) -> Option<i32> {
    let printed = printed.strip_suffix(b"\n").unwrap_or(printed);
    let (&sign, digits) = printed.split_first()?;
    if digits.len() != 4 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number: i32 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let (hours, minutes) = (number / 100, number % 100);
    let seconds = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?;
    if minutes >= 60 || seconds > MAX_OFFSET {
        return None;
    }
    match sign {
        b'+' => Some(seconds),
        b'-' => seconds.checked_neg(),
        _ => None,
    }
}

/// Removes the `written` bytes that the last write to `log` appended, unless
/// something has been appended after them: that would be another hook's line.
/// Nothing can be appended between the check and the cut, because apt's own lock
/// keeps two hooks from running at once.
fn cut_back(log: &mut File, written: usize) -> Option<()> {
    // Appending leaves the offset at the end of what this write added, wherever
    // the end of the file was by then.
    let end = log.stream_position().ok()?;
    let start = end.checked_sub(u64::try_from(written).ok()?)?;
    if log.metadata().ok()?.len() != end {
        return None;
    }
    log.set_len(start).ok()
}

/// The user who ran sudo, or without sudo the owner of this process.
fn user_id(sudo_uid: Option<&OsStr>) -> Option<u32> {
    match sudo_uid {
        Some(uid) => uid.to_str()?.parse().ok(),
        None => Some(fs::metadata("/proc/self").ok()?.uid()),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::{
        DATE, cut_back, date_command, file_size, output_within, parse_offset, user_id, utc_offset,
    };

    /// A log holding one old line, and a handle on it that appends.
    fn log(name: &str) -> (PathBuf, File) {
        let path = std::env::temp_dir().join(format!("hook-{name}-{}", std::process::id()));
        std::fs::write(&path, b"old\n").unwrap();
        let log = OpenOptions::new().append(true).open(&path).unwrap();
        (path, log)
    }

    fn append(path: &Path, bytes: &[u8]) {
        let mut log = OpenOptions::new().append(true).open(path).unwrap();
        log.write_all(bytes).unwrap();
    }

    #[test]
    fn cuts_a_partial_line_back_to_where_it_began() {
        let (path, mut log) = log("partial");
        // Another line arrives after the log is opened and before ours.
        append(&path, b"first\n");
        log.write_all(b"par").unwrap();
        assert_eq!(cut_back(&mut log, 3), Some(()));
        assert_eq!(std::fs::read(&path).unwrap(), b"old\nfirst\n");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn never_cuts_a_line_that_followed() {
        let (path, mut log) = log("followed");
        log.write_all(b"par").unwrap();
        append(&path, b"other\n");
        assert_eq!(cut_back(&mut log, 3), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"old\nparother\n");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_an_offset() {
        for (printed, seconds) in [
            ("+0000\n", 0),
            ("-0000\n", 0),
            ("+0530\n", 19_800),
            ("+0545\n", 20_700),
            ("-0500\n", -18_000),
            ("+1400\n", 50_400),
            ("-1100\n", -39_600),
            ("+0059", 3_540),
            ("+2400\n", 86_400),
        ] {
            assert_eq!(
                parse_offset(printed.as_bytes()),
                Some(seconds),
                "{printed:?}"
            );
        }
    }

    #[test]
    fn accepts_no_other_offset() {
        for printed in [
            "",
            "\n",
            "0000\n",
            "+000\n",
            "+00000\n",
            "+00:00\n",
            " +0000\n",
            "+0000 \n",
            "+0000\n\n",
            "+0060\n",
            "+0099\n",
            "+-100\n",
            "++100\n",
            "+1a00\n",
            "UTC\n",
            "+2401\n",
            "-9900\n",
            "+%z\n",
            "+0000\n+0000\n",
        ] {
            assert_eq!(parse_offset(printed.as_bytes()), None, "{printed:?}");
        }
    }

    /// The image has no time zone files, so the zones are spelled out. The sign
    /// of a POSIX rule is the opposite of the offset's.
    #[test]
    fn asks_date_in_the_zone_it_was_given() {
        for (tz, seconds) in [("XYZ-5:45", 20_700), ("XYZ11", -39_600), ("UTC0", 0)] {
            let offset = utc_offset(DATE, Some(OsStr::new(tz)), None);
            assert_eq!(offset, Some(seconds), "{tz}");
        }
    }

    /// Apt's own time functions use both, so `date` must see them.
    #[test]
    fn gives_date_the_zone_and_its_folder() {
        let given = |tz: Option<&str>, tzdir: Option<&str>| {
            let date = date_command(DATE, tz.map(OsStr::new), tzdir.map(OsStr::new));
            let mut given: Vec<String> = date
                .get_envs()
                .map(|(name, value)| format!("{name:?}={value:?}"))
                .collect();
            given.sort();
            given.join(" ")
        };
        assert_eq!(given(None, None), r#""LC_ALL"=Some("C")"#);
        assert_eq!(
            given(Some("Zone"), Some("/zones")),
            r#""LC_ALL"=Some("C") "TZ"=Some("Zone") "TZDIR"=Some("/zones")"#
        );
    }

    #[test]
    fn has_no_offset_if_date_does_not_say() {
        // Missing, failing, and printing something else.
        for program in ["/no/such/date", "/bin/false", "/bin/echo", "/bin/true"] {
            assert_eq!(utc_offset(program, None, None), None, "{program}");
        }
    }

    /// What a shell script printed within `limit`, and how long that took.
    fn shell(script: &str, limit: Duration) -> (Option<Vec<u8>>, Duration) {
        let start = Instant::now();
        let printed = output_within(Command::new("/bin/sh").args(["-c", script]), limit);
        (printed, start.elapsed())
    }

    #[test]
    fn takes_what_is_printed_in_time() {
        let (printed, _) = shell("echo +0530; echo not this >&2", Duration::from_secs(5));
        assert_eq!(printed.as_deref(), Some(&b"+0530\n"[..]));
        assert_eq!(shell("exit 1", Duration::from_secs(5)).0, None);
        // There is nothing to read on standard input.
        let (printed, _) = shell("read line || echo closed", Duration::from_secs(5));
        assert_eq!(printed.as_deref(), Some(&b"closed\n"[..]));
    }

    #[test]
    fn stops_a_program_that_hangs() {
        for script in ["exec sleep 30", "echo +0100; exec sleep 30"] {
            let (printed, took) = shell(script, Duration::from_millis(200));
            assert_eq!(printed, None, "{script}");
            assert!(took >= Duration::from_millis(200), "{script}: {took:?}");
            assert!(took < Duration::from_secs(5), "{script}: {took:?}");
        }
    }

    /// It fills what it writes to, and then waits for a reader.
    #[test]
    fn stops_a_program_that_floods_its_output() {
        for script in ["exec yes", "exec yes +0000"] {
            let (printed, took) = shell(script, Duration::from_millis(200));
            assert_eq!(printed, None, "{script}");
            assert!(took < Duration::from_secs(5), "{script}: {took:?}");
        }
        // One that ends is read only so far, which is too much to be an offset.
        let (printed, _) = shell("yes | head -c 1000", Duration::from_secs(5));
        let printed = printed.unwrap();
        assert!(printed.len() < 100, "{}", printed.len());
        assert_eq!(parse_offset(&printed), None);
    }

    #[test]
    fn does_not_wait_for_a_child_that_keeps_the_output_open() {
        for (script, expected) in [
            ("sleep 30 & echo +0100", &b"+0100\n"[..]),
            ("sleep 30 & exit 0", b""),
        ] {
            let (printed, took) = shell(script, Duration::from_secs(20));
            assert_eq!(printed.as_deref(), Some(expected), "{script}");
            assert!(took < Duration::from_secs(5), "{script}: {took:?}");
        }
    }

    #[test]
    fn measures_a_log() {
        let (path, _log) = log("measured");
        assert_eq!(file_size(&path), Some(4));
        std::fs::write(&path, b"").unwrap();
        assert_eq!(file_size(&path), Some(0));
        // Larger than 32 bits can count, and no disk space for it.
        let large = 5 * 1024 * 1024 * 1024;
        File::create(&path).unwrap().set_len(large).unwrap();
        assert_eq!(file_size(&path), Some(large));
        std::fs::remove_file(&path).unwrap();
        // Apt has not made its log yet.
        assert_eq!(file_size(&path), Some(0));
    }

    #[test]
    fn has_no_size_for_what_cannot_be_measured() {
        let (file, _log) = log("in-the-way");
        // A path through a file, a folder, a device and a link to itself.
        let around = std::env::temp_dir().join(format!("hook-loop-{}", std::process::id()));
        std::os::unix::fs::symlink(&around, &around).unwrap();
        for path in [
            file.join("history.log"),
            std::env::temp_dir(),
            PathBuf::from("/dev/null"),
            around.clone(),
        ] {
            assert_eq!(file_size(&path), None, "{}", path.display());
        }
        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(around).unwrap();
    }

    #[test]
    fn takes_the_user_from_sudo() {
        assert_eq!(user_id(Some(OsStr::new("1001"))), Some(1001));
    }

    #[test]
    fn takes_the_process_owner_without_sudo() {
        let owner = std::fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(user_id(None), Some(owner));
    }

    #[test]
    fn has_no_user_if_sudo_uid_is_not_one() {
        for bad in [&b""[..], b"sam", b"-1", b"4294967296", b"10\xff"] {
            assert_eq!(user_id(Some(OsStr::from_bytes(bad))), None);
        }
    }
}
