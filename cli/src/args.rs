//! Reads the command line.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::Error;

/// What the user asked for.
#[derive(Debug, PartialEq)]
pub enum Command {
    Import,
    Why {
        package: Option<String>,
        note: Option<String>,
    },
    Export {
        output: Option<PathBuf>,
    },
    Help,
}

/// Reads the arguments that follow the program's name.
///
/// # Errors
///
/// If they are not one of the forms of a command. Only the path after
/// `--output` may hold bytes that are not UTF-8.
pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Command, Error> {
    let args: Vec<OsString> = args.collect();
    let words: Vec<Option<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    // A package name is never empty and never starts like an option. It may
    // have one architecture after a colon, which is not empty either.
    let named = |word: &str| {
        let mut parts = word.split(':');
        !word.starts_with('-') && parts.clone().count() <= 2 && parts.all(|part| !part.is_empty())
    };
    let why = |package: Option<&str>, note: Option<&str>| Command::Why {
        package: package.map(str::to_string),
        note: note.map(str::to_string),
    };
    Ok(match words.as_slice() {
        [Some("help" | "-h" | "--help")] => Command::Help,
        [Some("import")] => Command::Import,
        [Some("why")] => why(None, None),
        [Some("why"), Some(package)] if named(package) => why(Some(package), None),
        [Some("why"), Some(package), Some("--note"), Some(note)]
            if named(package) && !note.trim().is_empty() =>
        {
            why(Some(package), Some(note))
        }
        [Some("export")] | [Some("export"), Some("--output"), _] => Command::Export {
            output: args.into_iter().nth(2).map(PathBuf::from),
        },
        _ => return Err(refuse(&args)),
    })
}

fn refuse(args: &[OsString]) -> Error {
    let mut command = "why-installed".to_string();
    for arg in args {
        command.push(' ');
        command.push_str(&arg.to_string_lossy());
    }
    Error::Usage {
        command,
        cause: "see `why-installed help`".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    use super::{Command, parse};

    fn parsed(args: &[&str]) -> Command {
        parse(args.iter().map(OsString::from)).unwrap()
    }

    fn refused(args: Vec<OsString>) -> String {
        parse(args.into_iter()).unwrap_err().to_string()
    }

    #[test]
    fn reads_each_form() {
        let why = |package: Option<&str>, note: Option<&str>| Command::Why {
            package: package.map(str::to_string),
            note: note.map(str::to_string),
        };
        assert_eq!(parsed(&["import"]), Command::Import);
        assert_eq!(parsed(&["why"]), why(None, None));
        assert_eq!(parsed(&["why", "jq"]), why(Some("jq"), None));
        assert_eq!(parsed(&["why", "jq:amd64"]), why(Some("jq:amd64"), None));
        assert_eq!(
            parsed(&["why", "jq", "--note", "-v for the web app"]),
            why(Some("jq"), Some("-v for the web app"))
        );
        assert_eq!(parsed(&["export"]), Command::Export { output: None });
        assert_eq!(
            parsed(&["export", "--output", "packages.txt"]),
            Command::Export {
                output: Some(PathBuf::from("packages.txt"))
            }
        );
        for help in ["help", "-h", "--help"] {
            assert_eq!(parsed(&[help]), Command::Help, "{help}");
        }
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        let cases: &[&[&str]] = &[
            &[],
            &["imprt"],
            &["import", "now"],
            &["help", "why"],
            &["why", "jq", "curl"],
            &["why", "jq", "--note"],
            &["why", "jq", "--note", ""],
            &["why", "jq", "--note", "  \t "],
            &["why", "jq", "--note", "a", "b"],
            &["why", "--note", "for work"],
            &["why", "--note"],
            &["why", "--all"],
            &["why", ""],
            &["why", "jq:"],
            &["why", ":amd64"],
            &["why", "jq:amd64:i386"],
            &["why", "jq::amd64"],
            &["why", "jq:", "--note", "for work"],
            &["export", "--output"],
            &["export", "packages.txt"],
            &["export", "--output", "a", "b"],
        ];
        for args in cases {
            let error = refused(args.iter().map(OsString::from).collect());
            assert!(error.starts_with("cannot run `why-installed"), "{error}");
        }
    }

    #[test]
    fn takes_bytes_that_are_not_utf8_only_in_a_path() {
        let odd = || OsString::from_vec(b"caf\xff".to_vec());
        for before in [&[][..], &["why"], &["why", "jq", "--note"], &["export"]] {
            let mut args: Vec<OsString> = before.iter().map(OsString::from).collect();
            args.push(odd());
            assert!(refused(args).contains("caf\u{fffd}"), "{before:?}");
        }
        let args = [OsString::from("export"), "--output".into(), odd()];
        assert_eq!(
            parse(args.into_iter()).unwrap(),
            Command::Export {
                output: Some(PathBuf::from(odd()))
            }
        );
    }
}
