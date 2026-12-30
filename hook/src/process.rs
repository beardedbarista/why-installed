//! Finds the apt process that started the hook, and the folder it was run from.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

/// What the hook needs to know about one process.
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub parent: u32,
    pub exe: Vec<u8>,
    pub folder: Vec<u8>,
    pub command: Vec<u8>,
}

/// No real chain of parents is this long, so a longer one is a loop.
const MAX_STEPS: u32 = 64;

/// The topmost of the unbroken run of apt processes at or above `start`.
///
/// Returns `None` if there is no apt process, or if the top of the run cannot be
/// known: a process above it cannot be read, or the chain does not end. The
/// lower apt has moved to `/tmp`, so it must not stand in for the topmost.
pub fn find_apt(start: u32, read: impl Fn(u32) -> Option<Process>) -> Option<Process> {
    let mut apt = None;
    let mut pid = start;
    for _ in 0..MAX_STEPS {
        // The parent of the first process is 0: there is nothing above it.
        if pid == 0 {
            return apt;
        }
        let process = read(pid)?;
        pid = process.parent;
        if is_apt(&process.exe) {
            apt = Some(process);
        } else if apt.is_some() {
            return apt;
        }
    }
    None
}

fn is_apt(exe: &[u8]) -> bool {
    let name = exe.rsplit(|&byte| byte == b'/').next();
    matches!(
        name,
        Some(b"apt" | b"apt-get" | b"aptitude" | b"aptitude-curses")
    )
}

/// Reads one process from `/proc`.
pub fn read(pid: u32) -> Option<Process> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let link = |name| {
        Some(
            fs::read_link(dir.join(name))
                .ok()?
                .into_os_string()
                .into_vec(),
        )
    };
    Some(Process {
        parent: parent_of(&fs::read(dir.join("status")).ok()?)?,
        exe: link("exe")?,
        folder: link("cwd")?,
        command: join_arguments(&fs::read(dir.join("cmdline")).ok()?),
    })
}

/// The name of the folder that a `cwd` link in `/proc` points at. The kernel adds
/// ` (deleted)` once the folder has been removed. A real folder may end the same
/// way, so the suffix goes only if nothing exists at the full path.
pub fn folder_name(mut link: Vec<u8>) -> Vec<u8> {
    if let Some(name) = link.strip_suffix(b" (deleted)")
        && is_missing(&link)
    {
        link.truncate(name.len());
    }
    link
}

/// Whether there is certainly nothing at `path`. Any other failure to look leaves
/// that unknown.
fn is_missing(path: &[u8]) -> bool {
    fs::symlink_metadata(OsStr::from_bytes(path)).is_err_and(|error| {
        error.kind() == ErrorKind::NotFound || error.kind() == ErrorKind::NotADirectory
    })
}

/// The parent in `/proc/PID/status`. The same number in `stat` follows the
/// process name, which can contain spaces and brackets.
fn parent_of(status: &[u8]) -> Option<u32> {
    let value = status
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(b"PPid:"))?;
    std::str::from_utf8(value).ok()?.trim().parse().ok()
}

/// The arguments in `/proc/PID/cmdline`, each ended by a zero byte, as apt logs
/// them: joined with spaces.
fn join_arguments(cmdline: &[u8]) -> Vec<u8> {
    let arguments = cmdline.strip_suffix(b"\0").unwrap_or(cmdline);
    arguments
        .iter()
        .map(|&byte| if byte == 0 { b' ' } else { byte })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    use super::{Process, find_apt, folder_name, join_arguments, parent_of};

    fn process(parent: u32, exe: &str, folder: &str, command: &str) -> Process {
        Process {
            parent,
            exe: exe.as_bytes().to_vec(),
            folder: folder.as_bytes().to_vec(),
            command: command.as_bytes().to_vec(),
        }
    }

    /// The hook, started by the apt in `/tmp`, started by the apt that sam ran.
    fn install() -> HashMap<u32, Process> {
        HashMap::from([
            (
                60,
                process(50, "/usr/local/lib/why-installed/hook", "/tmp", "hook"),
            ),
            (50, process(40, "/usr/bin/dash", "/tmp", "sh -c hook")),
            (
                40,
                process(30, "/usr/bin/apt-get", "/tmp", "apt-get install hello"),
            ),
            (
                30,
                process(
                    20,
                    "/usr/bin/apt-get",
                    "/home/sam/web",
                    "apt-get install hello",
                ),
            ),
            (
                20,
                process(
                    10,
                    "/usr/bin/sudo",
                    "/home/sam/web",
                    "sudo apt-get install hello",
                ),
            ),
            (10, process(0, "/usr/bin/bash", "/home/sam/web", "bash")),
        ])
    }

    fn find(processes: &HashMap<u32, Process>, start: u32) -> Option<Process> {
        find_apt(start, |pid| processes.get(&pid).cloned())
    }

    #[test]
    fn takes_the_topmost_apt() {
        let apt = find(&install(), 60).expect("sam ran apt");
        assert_eq!(apt.folder, b"/home/sam/web");
        assert_eq!(apt, install()[&30]);
    }

    #[test]
    fn ignores_automatic_updates() {
        let processes = HashMap::from([
            (
                30,
                process(20, "/usr/local/lib/why-installed/hook", "/tmp", "hook"),
            ),
            (
                20,
                process(1, "/usr/bin/python3", "/", "unattended-upgrade"),
            ),
            (1, process(0, "/usr/lib/systemd/systemd", "/", "init")),
        ]);
        assert_eq!(find(&processes, 30), None);
    }

    #[test]
    fn stops_on_a_loop() {
        for exe in ["/usr/bin/bash", "/usr/bin/apt"] {
            let reads = Cell::new(0_u32);
            let found = find_apt(7, |_| {
                reads.set(reads.get() + 1);
                assert!(reads.get() <= 64, "read more than 64 processes");
                Some(process(7, exe, "/home/sam/web", "loop"))
            });
            assert_eq!(found, None, "{exe}");
        }
    }

    #[test]
    fn recognises_each_front_end() {
        for (exe, matches) in [
            ("/usr/bin/apt", true),
            ("/usr/bin/apt-get", true),
            ("/usr/bin/aptitude", true),
            ("/usr/bin/aptitude-curses", true),
            ("/usr/bin/apt-cache", false),
            ("/home/sam/apt/tool", false),
        ] {
            let processes = HashMap::from([(5, process(0, exe, "/home/sam/web", "x"))]);
            assert_eq!(find(&processes, 5).is_some(), matches, "{exe}");
        }
    }

    #[test]
    fn gives_up_when_the_chain_above_apt_cannot_be_read() {
        let mut processes = install();
        processes.remove(&20);
        assert_eq!(find(&processes, 60), None);
    }

    #[test]
    fn reads_the_parent_from_status() {
        // The name may hold spaces, brackets and bytes that are not UTF-8.
        let status = b"Name:\ta) R 9 \xff\nState:\tS (sleeping)\nTracerPid:\t0\nPPid:\t42\n";
        assert_eq!(parent_of(status), Some(42));
        assert_eq!(parent_of(b"Name:\tsh\n"), None);
        assert_eq!(parent_of(b"PPid:\tx\n"), None);
    }

    /// A new, empty folder for one test.
    fn scratch(name: &str) -> Vec<u8> {
        let dir = std::env::temp_dir().join(format!("hook-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir.into_os_string().into_vec()
    }

    #[test]
    fn drops_the_suffix_of_a_removed_folder() {
        let dir = scratch("removed");
        for name in ["/gone", "/gone (deleted)"] {
            let removed = [&dir, name.as_bytes()].concat();
            // Only the suffix the kernel added goes, even if the name ends in one.
            let link = [&removed[..], b" (deleted)"].concat();
            assert_eq!(folder_name(link), removed, "{name}");
        }
        std::fs::remove_dir(OsString::from_vec(dir)).unwrap();
    }

    #[test]
    fn keeps_a_real_folder_whose_name_ends_in_deleted() {
        let dir = scratch("real");
        let real = [&dir[..], b"/old (deleted)"].concat();
        let path = PathBuf::from(OsString::from_vec(real.clone()));
        std::fs::create_dir(&path).unwrap();
        assert_eq!(folder_name(real.clone()), real);
        std::fs::remove_dir(path).unwrap();
        std::fs::remove_dir(OsString::from_vec(dir)).unwrap();
    }

    #[test]
    fn joins_arguments_with_spaces() {
        assert_eq!(
            join_arguments(b"apt-get\0install\0-y\0hello\0"),
            b"apt-get install -y hello"
        );
        // An empty last argument is still an argument.
        assert_eq!(join_arguments(b"apt\0\0"), b"apt ");
        assert_eq!(join_arguments(b""), b"");
    }
}
