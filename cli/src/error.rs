//! What can go wrong.

use std::fmt;
use std::path::PathBuf;

use crate::clean::{clean, clean_path};

/// The error underneath an [`Error`].
pub type Cause = Box<dyn std::error::Error + Send + Sync>;

/// What failed, on which file or command, and why.
#[derive(Debug)]
pub enum Error {
    /// The database could not be opened, read or written.
    Database { path: PathBuf, cause: Cause },
    /// A file or folder could not be read, written or created.
    File { path: PathBuf, cause: Cause },
    /// A program that was started could not be run, or did not succeed.
    Command { command: String, cause: Cause },
    /// `why-installed` itself was called the wrong way.
    Usage { command: String, cause: Cause },
    /// A note that was typed or given could not be saved.
    NoteNotSaved { cause: Cause },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // A cause can repeat the path, so it is made safe too.
            Error::Database { path, cause } => write!(
                f,
                "cannot use the database {}: {}",
                clean_path(path),
                clean(&cause.to_string())
            ),
            Error::File { path, cause } => write!(
                f,
                "cannot use {}: {}",
                clean_path(path),
                clean(&cause.to_string())
            ),
            Error::Command { command, cause } => {
                write!(f, "the command `{}` failed: {cause}", clean(command))
            }
            Error::Usage { command, cause } => {
                write!(f, "cannot run `{}`: {cause}", clean(command))
            }
            Error::NoteNotSaved { cause } => {
                write!(f, "the note was not saved: {}", clean(&cause.to_string()))
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Database { cause, .. }
            | Error::File { cause, .. }
            | Error::Command { cause, .. }
            | Error::Usage { cause, .. }
            | Error::NoteNotSaved { cause } => Some(cause.as_ref()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::io;
    use std::path::PathBuf;

    use super::Error;

    #[test]
    fn writes_out_control_characters_of_a_command() {
        let command = "why-installed why -\u{1b}[2J\n\u{202e}".to_string();
        let cause = || "see `why-installed help`".into();
        let shown = "why-installed why -\\u{1b}[2J\\n\\u{202e}";
        for (error, message) in [
            (
                Error::Usage {
                    command: command.clone(),
                    cause: cause(),
                },
                format!("cannot run `{shown}`: see `why-installed help`"),
            ),
            (
                Error::Command {
                    command,
                    cause: cause(),
                },
                format!("the command `{shown}` failed: see `why-installed help`"),
            ),
        ] {
            assert_eq!(error.to_string(), message);
        }
    }

    /// A folder's name can hold anything, and SQLite repeats it in its cause.
    #[test]
    fn writes_out_control_characters_of_a_path() {
        let path = PathBuf::from("/home/\u{1b}[2J\n/why.db");
        let cause = || "unable to open /home/\u{1b}[2J\n/why.db".into();
        let shown = "/home/\\u{1b}[2J\\n/why.db";
        for (error, message) in [
            (
                Error::Database {
                    path: path.clone(),
                    cause: cause(),
                },
                format!("cannot use the database {shown}: unable to open {shown}"),
            ),
            (
                Error::File {
                    path,
                    cause: cause(),
                },
                format!("cannot use {shown}: unable to open {shown}"),
            ),
            (
                Error::NoteNotSaved { cause: cause() },
                format!("the note was not saved: unable to open {shown}"),
            ),
        ] {
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn says_what_failed_and_keeps_the_cause() {
        let path = PathBuf::from("/home/sam/why.db");
        let cases = [
            (
                Error::Database {
                    path: path.clone(),
                    cause: "disk is full".into(),
                },
                "cannot use the database /home/sam/why.db: disk is full",
                "disk is full",
            ),
            (
                Error::File {
                    path,
                    cause: io::Error::other("permission denied").into(),
                },
                "cannot use /home/sam/why.db: permission denied",
                "permission denied",
            ),
            (
                Error::Command {
                    command: "gzip -dc history.log.1.gz".to_string(),
                    cause: "it stopped with exit status 1".into(),
                },
                "the command `gzip -dc history.log.1.gz` failed: it stopped with exit status 1",
                "it stopped with exit status 1",
            ),
            (
                Error::Usage {
                    command: "why-installed why".to_string(),
                    cause: "give one package name".into(),
                },
                "cannot run `why-installed why`: give one package name",
                "give one package name",
            ),
        ];
        for (error, message, cause) in cases {
            assert_eq!(error.to_string(), message);
            assert_eq!(error.source().unwrap().to_string(), cause, "{message}");
        }
    }
}
