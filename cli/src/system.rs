//! Starts the system programs this tool reads from.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::error::{Cause, Error};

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

/// The states of a package that is installed. One that waits for triggers, its
/// own or another's, is.
const INSTALLED: &[&str] = &["installed", "triggers-awaited", "triggers-pending"];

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
            format!("it stopped with {}: {}", output.status, said.trim()).into(),
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::process::Command;

    use super::{installed_names, installed_packages, read_maybe_gzip, run};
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
