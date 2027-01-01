//! The `why-installed` command.

mod apt_log;
mod args;
mod clean;
mod error;
mod export;
mod import;
#[cfg(test)]
mod random;
#[cfg(test)]
mod scratch;
mod shell_history;
mod store;
mod system;
mod terminal;
mod why;

use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::args::Command;
use crate::error::Error;
use crate::import::Paths;
use crate::store::Store;
use crate::why::Person;

/// Why a command stopped: an [`Error`], or output that could not be written.
type Failure = Box<dyn std::error::Error>;

/// The exit code for a failure.
const FAILED: u8 = 2;

const HELP: &str = "\
why-installed remembers why each apt package was installed.

Usage:
  why-installed import    save the installs in apt's logs, the hook's log
                          and your bash history
  why-installed why       list every install, the oldest first
  why-installed why PACKAGE [--note TEXT]
                          say when a package was installed, with which
                          command and from which folder, and keep a note on it
  why-installed export [--output FILE]
                          list the packages you chose, with why, to set up a
                          new machine; without --output, print the list
  why-installed help      show this text
";

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect();
    let env = |name: &str| std::env::var_os(name);
    let mut input = io::stdin().lock();
    let mut waiting = terminal::waiting_lines;
    let person = Person {
        waiting: &mut waiting,
        at_terminal: input.is_terminal() && io::stdout().is_terminal(),
        input: &mut input,
    };
    let done = effective_uid().map_err(Failure::from).and_then(|uid| {
        run(
            args,
            uid,
            &env,
            person,
            &mut io::stdout(),
            &mut io::stderr(),
        )
    });
    let failure = match done {
        Ok(code) => return ExitCode::from(code),
        Err(failure) => failure,
    };
    // Whoever was reading the output has gone: there is nobody to tell.
    let closed = failure
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == ErrorKind::BrokenPipe);
    if closed {
        return ExitCode::SUCCESS;
    }
    match writeln!(io::stderr(), "why-installed: {failure}") {
        // If that cannot be written either, the exit code still tells.
        Ok(()) | Err(_) => ExitCode::from(FAILED),
    }
}

/// The user this process acts as: the owner of its folder in `/proc`.
fn effective_uid() -> Result<u32, Error> {
    let path = "/proc/self";
    fs::metadata(path)
        .map(|metadata| metadata.uid())
        .map_err(|cause| Error::File {
            path: path.into(),
            cause: cause.into(),
        })
}

/// The value as a path, if it says where it is from the root.
fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// Where the database belongs, from `XDG_DATA_HOME` and `HOME`. `command` is
/// the one to name if there is no such place.
fn database_path(
    command: &str,
    data: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf, Error> {
    let data = absolute(data)
        .or_else(|| absolute(home).map(|home| home.join(".local/share")))
        .ok_or_else(|| Error::Usage {
            command: format!("why-installed {command}"),
            cause: "HOME is not set to a full path, so there is no place for the database".into(),
        })?;
    Ok(data.join("why-installed/why.db"))
}

/// The sentences that tell what an import did.
fn summary(added: usize, skipped: usize) -> String {
    let installs = if added == 1 { "install" } else { "installs" };
    let imported = format!("Imported {added} new {installs}.\n");
    if skipped == 0 {
        return imported;
    }
    imported + &import::damaged(skipped)
}

/// Runs one command line and gives the exit code.
fn run(
    args: Vec<OsString>,
    uid: u32,
    env: &dyn Fn(&str) -> Option<OsString>,
    person: Person,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    if args.is_empty() {
        write!(err, "{HELP}")?;
        return Ok(FAILED);
    }
    let command = args::parse(args.into_iter())?;
    let name = match command {
        Command::Help => {
            write!(out, "{HELP}")?;
            return Ok(0);
        }
        Command::Import => "import",
        Command::Why { .. } => "why",
        Command::Export { .. } => "export",
    };
    // Before any file is touched.
    if uid == 0 {
        return Err(Error::Usage {
            command: format!("why-installed {name}"),
            cause: "it does not run as root, which would make a second database; \
                    run it as yourself, without sudo"
                .into(),
        }
        .into());
    }
    match command {
        Command::Help => Ok(0),
        Command::Export { output } => export::run(
            &paths(name, env)?,
            output.as_deref(),
            &system::Host,
            out,
            err,
        ),
        Command::Why { package, note } => why::run(
            &paths(name, env)?,
            package.as_deref(),
            note.as_deref(),
            person,
            out,
            err,
        ),
        Command::Import => {
            import(&paths(name, env)?, out, err)?;
            Ok(0)
        }
    }
}

/// Where this computer keeps the sources, and this user the database.
fn paths(command: &str, env: &dyn Fn(&str) -> Option<OsString>) -> Result<Paths, Error> {
    Ok(Paths {
        apt_logs: "/var/log/apt".into(),
        hook_log: "/var/log/why-installed/hook.log".into(),
        bash_history: absolute(env("HOME"))
            .map(|home| home.join(".bash_history"))
            .unwrap_or_default(),
        database: database_path(command, env("XDG_DATA_HOME"), env("HOME"))?,
        installer_status: "/var/log/installer/initial-status.gz".into(),
    })
}

/// Runs `why-installed import`.
fn import(paths: &Paths, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), Failure> {
    let installed = system::installed_packages()?;
    let mut store = Store::open(&paths.database)?;
    let report = import::import_all(&mut store, paths, &installed)?;
    for warning in &report.warnings {
        writeln!(err, "why-installed: warning: {warning}")?;
    }
    write!(out, "{}", summary(report.added, report.skipped))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    use super::{database_path, run, summary};
    use crate::scratch::Scratch;
    use crate::why::Person;

    /// The exit code, standard output and standard error.
    fn ran(args: &[&str], uid: u32, home: &str) -> (u8, String, String) {
        let args = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let env = |name: &str| (name == "HOME").then(|| OsString::from(home));
        let person = Person {
            waiting: &mut |_| Vec::new(),
            input: &mut &b""[..],
            at_terminal: false,
        };
        let code = match run(args, uid, &env, person, &mut out, &mut err) {
            Ok(code) => code,
            Err(failure) => {
                err.extend(failure.to_string().into_bytes());
                2
            }
        };
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (code, text(out), text(err))
    }

    #[test]
    fn prints_help() {
        for help in ["help", "-h", "--help"] {
            // Help works for root too.
            let (code, out, err) = ran(&[help], 0, "/nowhere");
            assert_eq!((code, err.as_str()), (0, ""), "{help}");
            assert!(out.contains("why-installed import"), "{out}");
            assert!(
                out.contains("why-installed export [--output FILE]"),
                "{out}"
            );
            assert!(!out.contains("not built yet"), "{out}");
        }
        let (code, out, err) = ran(&[], 1000, "/nowhere");
        assert_eq!((code, out.as_str()), (2, ""));
        assert!(err.contains("why-installed import"), "{err}");
    }

    #[test]
    fn names_the_command_that_needs_home() {
        for command in [&["why"][..], &["why", "jq"], &["import"], &["export"]] {
            let (code, _, err) = ran(command, 1000, "sam");
            assert_eq!(code, 2);
            let named = format!("cannot run `why-installed {}`: HOME", command[0]);
            assert!(err.contains(&named), "{err}");
        }
    }

    #[test]
    fn refuses_root_before_touching_a_file() {
        let scratch = Scratch::new();
        let home = scratch.path().to_str().unwrap();
        let written = scratch.path().join("list").display().to_string();
        let export = ["export", "--output", &written];
        for command in [
            &["import"][..],
            &["why"],
            &["why", "jq", "--note", "x"],
            &export,
        ] {
            let (code, out, err) = ran(command, 0, home);
            assert_eq!((code, out.as_str()), (2, ""));
            assert!(err.contains("root"), "{err}");
        }
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }

    #[test]
    fn finds_the_database() {
        let path = |data: Option<&str>, home: Option<&str>| {
            database_path("import", data.map(OsString::from), home.map(OsString::from))
        };
        let in_home = PathBuf::from("/home/sam/.local/share/why-installed/why.db");
        assert_eq!(
            path(Some("/data"), Some("/home/sam")).unwrap(),
            PathBuf::from("/data/why-installed/why.db")
        );
        assert_eq!(
            path(Some("/data"), None).unwrap(),
            PathBuf::from("/data/why-installed/why.db")
        );
        for data in [None, Some(""), Some("data")] {
            assert_eq!(path(data, Some("/home/sam")).unwrap(), in_home, "{data:?}");
        }
        for home in [None, Some(""), Some("sam")] {
            let error = path(Some("data"), home).unwrap_err().to_string();
            assert!(error.contains("HOME"), "{error}");
        }
    }

    #[test]
    fn counts_in_words() {
        assert_eq!(summary(0, 0), "Imported 0 new installs.\n");
        assert_eq!(summary(1, 0), "Imported 1 new install.\n");
        assert_eq!(
            summary(12, 1),
            "Imported 12 new installs.\nSkipped 1 damaged entry.\n"
        );
        assert_eq!(
            summary(2, 3),
            "Imported 2 new installs.\nSkipped 3 damaged entries.\n"
        );
    }
}
