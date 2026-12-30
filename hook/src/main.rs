//! The program apt runs before it installs. It must always exit 0.
//!
//! It appends one line to the log, or nothing if any fact in it is missing. It
//! reports no failure: nothing it could do about one is worth disturbing apt.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::time::{SystemTime, UNIX_EPOCH};

use hook::HookLine;

mod process;

/// Created by `scripts/hook.sh`, never by the hook.
const LOG: &str = "/var/log/why-installed/hook.log";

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
    let since_1970 = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let line = HookLine {
        time: i64::try_from(since_1970.as_secs()).ok()?,
        uid: user_id(std::env::var_os("SUDO_UID").as_deref())?,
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

    use super::{cut_back, user_id};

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
