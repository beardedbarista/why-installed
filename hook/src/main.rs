//! The program apt runs before it installs. It must always exit 0.
//!
//! It appends one line to the log, or nothing if any fact in it is missing. It
//! reports no failure: nothing it could do about one is worth disturbing apt.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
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
        folder: apt.folder,
        command: apt.command,
    }
    .encode();
    let mut log = OpenOptions::new().append(true).open(LOG).ok()?;
    // One write call, so that two hooks cannot interleave their lines.
    let written = log.write(&line).ok()?;
    (written == line.len()).then_some(())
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
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    use super::user_id;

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
