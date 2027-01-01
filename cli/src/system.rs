//! Starts the system programs this tool reads from.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::panic;
use std::path::Path;
use std::process::Command;
use std::thread;

use crate::clean::clean;
use crate::error::{Cause, Error};
use crate::export::Computer;

/// The names of the packages that are installed now, without architectures.
/// One that was removed but left its configuration behind is not installed.
///
/// # Errors
///
/// If `dpkg-query` cannot be run or does not succeed.
pub fn installed_packages() -> Result<BTreeSet<String>, Error> {
    let format = "-f=${db:Status-Status}\t${Package}\n";
    let listing = run("dpkg-query", &[OsStr::new("-W"), OsStr::new(format)])?;
    Ok(installed_names(&String::from_utf8_lossy(&listing)))
}

/// Whether the package is installed now, in the architecture if one is given.
/// A package for all architectures is installed in each.
///
/// # Errors
///
/// If `dpkg-query` cannot be run or does not succeed.
pub fn is_installed(package: &str, arch: Option<&str>) -> Result<bool, Error> {
    let Some(arch) = arch else {
        return Ok(installed_packages()?.contains(package));
    };
    let format = "-f=${db:Status-Status}\t${Package}:${Architecture}\n";
    let listing = run("dpkg-query", &[OsStr::new("-W"), OsStr::new(format)])?;
    let installed = installed_names(&String::from_utf8_lossy(&listing));
    Ok([arch, "all"]
        .iter()
        .any(|arch| installed.contains(&format!("{package}:{arch}"))))
}

/// What `apt why` says about a package, or `None` if it does not succeed. Not
/// every apt has the command.
#[must_use]
pub fn apt_why(package: &str) -> Option<String> {
    let said = run("apt", &[OsStr::new("why"), OsStr::new(package)]).ok()?;
    Some(String::from_utf8_lossy(&said).into_owned())
}

/// The content of a file, unpacked if its name ends in `.gz`.
///
/// # Errors
///
/// If the file cannot be read, or `gzip` cannot unpack it.
pub fn read_maybe_gzip(path: &Path) -> Result<Vec<u8>, Error> {
    if path.extension().is_some_and(|extension| extension == "gz") {
        return run(
            "gzip",
            &[OsStr::new("-dc"), OsStr::new("--"), path.as_os_str()],
        );
    }
    fs::read(path).map_err(|cause| Error::File {
        path: path.to_path_buf(),
        cause: cause.into(),
    })
}

/// The names `apt-mark` calls manual, with the architecture if it is not the
/// computer's own.
///
/// # Errors
///
/// If `apt-mark` cannot be run or does not succeed.
pub fn manual_packages() -> Result<BTreeSet<String>, Error> {
    let listing = run("apt-mark", &[OsStr::new("showmanual")])?;
    let listing = String::from_utf8_lossy(&listing);
    Ok(listing.lines().map(str::to_string).collect())
}

/// What `apt-cache policy` says about the packages, or about the repositories
/// if none is named.
///
/// # Errors
///
/// If `apt-cache` cannot be run or does not succeed.
pub fn policy(names: &[&str]) -> Result<String, Error> {
    let mut args = vec![OsStr::new("policy")];
    args.extend(names.iter().map(OsStr::new));
    let said = run("apt-cache", &args)?;
    Ok(String::from_utf8_lossy(&said).into_owned())
}

/// The architecture of this computer, as dpkg names it.
///
/// # Errors
///
/// If `dpkg` cannot be run or does not succeed.
pub fn architecture() -> Result<String, Error> {
    let said = run("dpkg", &[OsStr::new("--print-architecture")])?;
    Ok(String::from_utf8_lossy(&said).trim().to_string())
}

/// The content of a file as [`read_maybe_gzip`] gives it, or `None` if there
/// is no such file.
///
/// # Errors
///
/// If it is there and cannot be read or unpacked.
pub fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    match fs::File::open(path) {
        Ok(_) => read_maybe_gzip(path).map(Some),
        Err(cause) if cause.kind() == ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(Error::File {
            path: path.to_path_buf(),
            cause: cause.into(),
        }),
    }
}

/// Whether the folder of the file may not be searched, so that nobody here can
/// say whether the file is there.
#[must_use]
pub fn hidden(path: &Path) -> bool {
    matches!(fs::metadata(path), Err(cause) if cause.kind() == ErrorKind::PermissionDenied)
}

/// This computer, as `export` asks it.
pub struct Host;

impl Computer for Host {
    fn os_release(&self) -> Result<String, Error> {
        let text = read_if_there(Path::new("/etc/os-release"))?.unwrap_or_default();
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    fn manual_and_sources(&self) -> Result<(BTreeSet<String>, String), Error> {
        // Side by side: each takes apt a while.
        thread::scope(|scope| {
            let manual = scope.spawn(manual_packages);
            let sources = policy(&[]);
            let manual = manual
                .join()
                .unwrap_or_else(|stop| panic::resume_unwind(stop));
            Ok((manual?, sources?))
        })
    }

    fn policy(&self, names: &[&str]) -> Result<String, Error> {
        policy(names)
    }

    fn architecture(&self) -> Result<String, Error> {
        architecture()
    }
}

/// The states of a package that is installed. One that waits for triggers, its
/// own or another's, is.
pub(crate) const INSTALLED: &[&str] = &["installed", "triggers-awaited", "triggers-pending"];

/// The packages `dpkg-query` lists as installed, from lines of state and name.
fn installed_names(listing: &str) -> BTreeSet<String> {
    listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(state, _)| INSTALLED.contains(state))
        .map(|(_, name)| name.to_string())
        .collect()
}

/// Runs a program, not through a shell, and gives its standard output.
fn run(program: &str, args: &[&OsStr]) -> Result<Vec<u8>, Error> {
    let failed = |cause: Cause| {
        let mut command = program.to_string();
        for arg in args {
            command.push(' ');
            command.push_str(&arg.to_string_lossy());
        }
        Error::Command { command, cause }
    };
    let output = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|cause| failed(cause.into()))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(failed(
            format!("it stopped with {}: {}", output.status, clean(said.trim())).into(),
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::process::Command;

    use super::{
        Host, apt_why, hidden, installed_names, installed_packages, is_installed, read_if_there,
        read_maybe_gzip, run,
    };
    use crate::export::Computer;
    use crate::scratch::Scratch;

    #[test]
    fn keeps_only_installed_packages() {
        let listing = "installed\tripgrep\n\
                       config-files\tremoved\n\
                       not-installed\tnever\n\
                       half-installed\tbroken\n\
                       half-configured\tunfinished\n\
                       unpacked\traw\n\
                       triggers-awaited\tawaiting\n\
                       triggers-pending\tpending\n\
                       installed\tlibexample\n\
                       installed\tlibexample\n";
        let names: Vec<String> = installed_names(listing).into_iter().collect();
        assert_eq!(names, ["awaiting", "libexample", "pending", "ripgrep"]);
    }

    /// The test image is a real Ubuntu, so dpkg has something to say.
    #[test]
    fn asks_dpkg() {
        let installed = installed_packages().unwrap();
        assert!(installed.contains("dpkg"), "{installed:?}");
        assert!(installed.iter().all(|name| !name.contains(':')));
    }

    /// The test image is amd64.
    #[test]
    fn tells_whether_an_architecture_is_installed() {
        for (package, arch, installed) in [
            ("dpkg", None, true),
            ("dpkg", Some("amd64"), true),
            ("dpkg", Some("i386"), false),
            // One for all architectures is installed in each.
            ("debconf", Some("amd64"), true),
            ("no-such-package", None, false),
            ("no-such-package", Some("amd64"), false),
        ] {
            let found = is_installed(package, arch).unwrap();
            assert_eq!(found, installed, "{package} {arch:?}");
        }
    }

    /// The apt of the test image has no `why`.
    #[test]
    fn has_nothing_to_say_without_apt_why() {
        assert_eq!(apt_why("dpkg"), None);
    }

    #[test]
    fn runs_in_the_c_locale() {
        let printed = run("env", &[]).unwrap();
        assert!(
            String::from_utf8_lossy(&printed)
                .lines()
                .any(|line| line == "LC_ALL=C")
        );
    }

    #[test]
    fn says_why_a_command_failed() {
        let error = run("dpkg-query", &[OsStr::new("--no-such-option")])
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("the command `dpkg-query --no-such-option` failed: "),
            "{error}"
        );
        assert!(error.contains("unknown option"), "{error}");

        let error = run("no-such-program", &[]).unwrap_err().to_string();
        assert!(error.contains("`no-such-program`"), "{error}");
    }

    #[test]
    fn writes_out_what_another_program_said() {
        let script = "printf 'a\\033[2J\\nb' >&2; exit 1";
        let error = run("sh", &[OsStr::new("-c"), OsStr::new(script)])
            .unwrap_err()
            .to_string();
        assert!(error.ends_with(": a\\u{1b}[2J\\nb"), "{error:?}");
        assert!(!error.contains(char::is_control), "{error:?}");
    }

    #[test]
    fn reads_plain_and_gzipped_files() {
        let scratch = Scratch::new();
        // Passed through as bytes: not UTF-8, and no newline at the end.
        let content = b"hello\n\xff world";
        let plain = scratch.write("history.log", content);
        assert_eq!(read_maybe_gzip(&plain).unwrap(), content);

        let copy = scratch.write("-n odd.1", content);
        assert!(
            Command::new("gzip")
                .arg("--")
                .arg(&copy)
                .status()
                .unwrap()
                .success()
        );
        let packed = scratch.path().join("-n odd.1.gz");
        assert_eq!(read_maybe_gzip(&packed).unwrap(), content);
    }

    /// The test image is a real Ubuntu without apt's lists.
    #[test]
    fn asks_apt_for_the_export() {
        let computer = Host;
        assert!(computer.os_release().unwrap().contains("UBUNTU_CODENAME="));
        assert_eq!(computer.architecture().unwrap(), "amd64");
        let (manual, sources) = computer.manual_and_sources().unwrap();
        assert!(manual.contains("jq"), "{manual:?}");
        assert!(sources.starts_with("Package files:\n"), "{sources}");
        let said = computer.policy(&["jq", "dpkg"]).unwrap();
        assert!(
            said.contains("\njq:\n") || said.starts_with("jq:\n"),
            "{said}"
        );
        assert!(said.contains(" *** "), "{said}");
    }

    #[test]
    fn tells_a_missing_file_from_one_it_cannot_read() {
        let scratch = Scratch::new();
        let missing = scratch.path().join("initial-status.gz");
        assert_eq!(read_if_there(&missing).unwrap(), None);
        let plain = scratch.write("there", "x");
        assert_eq!(read_if_there(&plain).unwrap(), Some(b"x".to_vec()));
        // Not a folder on the way, and damaged content.
        let damaged = scratch.write("damaged.gz", "this is not gzip");
        for path in [plain.join("below"), damaged] {
            let error = read_if_there(&path).unwrap_err().to_string();
            assert!(error.contains(path.to_str().unwrap()), "{error}");
        }
    }

    /// A folder that may not be searched needs a user without that right,
    /// which the tests need not be: the install test has it.
    #[test]
    fn hides_only_what_may_not_be_searched_for() {
        let scratch = Scratch::new();
        let plain = scratch.write("there", "x");
        let missing = scratch.path().join("missing");
        for path in [
            &plain,
            &missing,
            &plain.join("below"),
            &missing.join("below"),
        ] {
            assert!(!hidden(path), "{path:?}");
        }
    }

    #[test]
    fn names_a_file_it_cannot_read() {
        let scratch = Scratch::new();
        let missing = scratch.path().join("history.log");
        let damaged = scratch.write("history.log.1.gz", "this is not gzip");
        for path in [missing, damaged] {
            let error = read_maybe_gzip(&path).unwrap_err().to_string();
            assert!(error.contains(path.to_str().unwrap()), "{error}");
        }
    }
}
