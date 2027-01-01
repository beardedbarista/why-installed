//! Answers why a package is installed, and lists every install.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::time::Duration;

use crate::Failure;
use crate::clean::clean;
use crate::error::{Cause, Error};
use crate::import::{self, Paths};
use crate::store::{Install, Source, Store};
use crate::system;

/// A row, and its time as it is shown. `None` is unknown.
#[derive(Debug, Clone)]
pub struct Dated {
    pub install: Install,
    pub shown: Option<String>,
}

/// What is known about one package.
pub struct Answer<'a> {
    pub name: &'a str,
    /// The rows that count, the latest first. See [`counted`].
    pub rows: &'a [Dated],
    pub note: Option<&'a str>,
    pub installed: bool,
    /// What `apt why` said.
    pub apt_why: Option<&'a str>,
}

/// The person who ran the command.
pub struct Person<'a> {
    pub input: &'a mut dyn BufRead,
    /// Whether input and output are both a terminal.
    pub at_terminal: bool,
    /// Takes the lines that wait in the terminal, after the pause it is given.
    pub waiting: &'a mut dyn FnMut(Duration) -> Vec<u8>,
}

/// Whether two records of one run say the package was automatic. If apt chose
/// it for either architecture it was asked for, and if one record does not know,
/// neither do both together.
fn both_automatic(one: Option<bool>, other: Option<bool>) -> Option<bool> {
    match (one, other) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        (None, _) | (_, None) => None,
    }
}

/// Whether two records of one run say that apt logged an error. If either does,
/// it did, and otherwise one that does not know leaves it unknown.
fn either_failed(one: Option<bool>, other: Option<bool>) -> Option<bool> {
    match (one, other) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        (None, _) | (_, None) => None,
    }
}

/// The rows of one package that count, in the order given. Its row from bash
/// history does not if apt's logs have one. With an architecture other than
/// `all`, only its rows and those of an unknown one do. One run that installed
/// for two architectures is one install. Rows from two folders, or from one and
/// an unknown one, are of two runs.
#[must_use]
pub fn counted(rows: Vec<Dated>, arch: Option<&str>) -> Vec<Dated> {
    let logged = rows.iter().any(|row| row.install.source == Source::AptLog);
    let arch = arch.filter(|&arch| arch != "all");
    let mut runs = BTreeMap::new();
    let mut kept: Vec<Dated> = Vec::new();
    for row in rows {
        let other = arch.zip(row.install.arch.as_deref());
        if (logged && row.install.source != Source::AptLog)
            || other.is_some_and(|(wanted, found)| wanted != found)
        {
            continue;
        }
        let run = (
            row.install.local_time.clone(),
            row.install.time,
            row.install.command.clone(),
            // Runs of one command in one second can come from two folders.
            row.install.folder.clone(),
        );
        let place = *runs.entry(run).or_insert(kept.len());
        match kept.get_mut(place) {
            Some(Dated { install, .. }) => {
                install.automatic = both_automatic(install.automatic, row.install.automatic);
                install.failed = either_failed(install.failed, row.install.failed);
            }
            None => kept.push(row),
        }
    }
    kept
}

fn or_unknown(fact: Option<&str>) -> String {
    fact.map_or_else(|| "unknown".to_string(), clean)
}

fn note_line(note: &str) -> String {
    format!("  note:    {}", clean(note))
}

/// The lines that answer for one package.
#[must_use]
pub fn render(answer: &Answer) -> String {
    let name = clean(answer.name);
    let mut lines = Vec::new();
    if let Some(Dated { install, shown }) = answer.rows.first() {
        lines.push(format!(
            "{name}: installed {}",
            or_unknown(shown.as_deref())
        ));
        let label = if install.automatic == Some(true) {
            "came along with:"
        } else {
            "command:"
        };
        let command = or_unknown(install.command.as_deref());
        lines.push(format!("  {label} {command}"));
        let folder = or_unknown(install.folder.as_deref());
        lines.push(format!("  folder:  {folder}"));
        let source = match install.source {
            Source::AptLog => "apt log",
            Source::ShellHistory => "bash history",
        };
        lines.push(format!("  source:  {source}"));
        if install.failed == Some(true) {
            lines.push(
                "  apt logged an error in that run, so it or another package may not have been \
                 fully installed."
                    .to_string(),
            );
        }
        lines.extend(answer.note.map(note_line));
        match answer.rows.len().saturating_sub(1) {
            0 => {}
            1 => lines.push("  1 earlier install".to_string()),
            earlier => lines.push(format!("  {earlier} earlier installs")),
        }
        let said = answer.apt_why.unwrap_or_default().trim_end();
        lines.extend(said.lines().map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("    {}", clean(line))
            }
        }));
        if !answer.installed {
            lines.push("  It is not installed now.".to_string());
        }
    } else if answer.installed {
        lines.push(format!("{name} is installed, but no record says why."));
        lines.push(answer.note.map_or_else(
            || "`why-installed import` also looks in bash history.".to_string(),
            note_line,
        ));
    } else {
        lines.push(format!("{name} is not installed and has no record."));
        lines.extend(answer.note.map(note_line));
    }
    lines.join("\n") + "\n"
}

/// The packages that one run of apt installed.
struct Block<'a> {
    /// Its time, command and folder are those of the run.
    first: &'a Dated,
    /// Apt logged an error for it.
    failed: bool,
    /// Where each name is in `packages`.
    places: BTreeMap<&'a str, usize>,
    /// Each name once, and whether it was automatic.
    packages: Vec<(&'a str, Option<bool>)>,
}

/// One line on a run of apt: its time, command and folder, after `label`.
#[must_use]
pub fn diary_line(row: &Dated, label: &str, failed: bool) -> String {
    format!(
        "{} | {label}{} | folder {}{}",
        or_unknown(row.shown.as_deref()),
        or_unknown(row.install.command.as_deref()),
        or_unknown(row.install.folder.as_deref()),
        if failed { " | error" } else { "" },
    )
}

/// Every install, one block for each run, in the order of the rows. A row from
/// bash history of a package that apt's logs explain is left out.
#[must_use]
pub fn render_diary(rows: &[Dated], notes: &BTreeMap<String, String>) -> String {
    let logged: BTreeSet<&str> = rows
        .iter()
        .filter(|row| row.install.source == Source::AptLog)
        .map(|row| row.install.package.as_str())
        .collect();
    let mut runs = BTreeMap::new();
    let mut blocks: Vec<Block> = Vec::new();
    for row in rows {
        let install = &row.install;
        let name = install.package.as_str();
        let from_apt = install.source == Source::AptLog;
        if !from_apt && logged.contains(name) {
            continue;
        }
        let run = (
            from_apt,
            install.local_time.as_deref(),
            install.time,
            install.command.as_deref(),
            // Runs of one command in one second can come from two folders.
            install.folder.as_deref(),
        );
        let place = *runs.entry(run).or_insert(blocks.len());
        if place == blocks.len() {
            blocks.push(Block {
                first: row,
                failed: false,
                places: BTreeMap::new(),
                packages: Vec::new(),
            });
        }
        let Some(block) = blocks.get_mut(place) else {
            continue;
        };
        block.failed |= install.failed == Some(true);
        let place = *block.places.entry(name).or_insert(block.packages.len());
        match block.packages.get_mut(place) {
            Some((_, automatic)) => *automatic = both_automatic(*automatic, install.automatic),
            None => block.packages.push((name, install.automatic)),
        }
    }

    let mut lines = Vec::new();
    for block in blocks {
        lines.push(diary_line(block.first, "", block.failed));
        let (came, asked): (Vec<_>, Vec<_>) = block
            .packages
            .iter()
            .partition(|(_, automatic)| *automatic == Some(true));
        for (label, packages) in [("", asked), ("came along: ", came)] {
            if packages.is_empty() {
                continue;
            }
            let named: Vec<String> = packages
                .iter()
                .map(|&&(name, _)| match notes.get(name) {
                    Some(note) => format!("{} ({})", clean(name), clean(note)),
                    None => clean(name),
                })
                .collect();
            lines.push(format!("  {label}{}", named.join(" ")));
        }
    }
    lines.into_iter().map(|line| line + "\n").collect()
}

/// The row with its time as it is shown: apt's own text without the seconds,
/// or the time of a bash history row in the computer's zone.
///
/// # Errors
///
/// If the database fails.
pub fn dated(store: &Store, install: Install) -> Result<Dated, Error> {
    let shown = match (install.source, &install.local_time, install.time) {
        (Source::AptLog, Some(local), _) => store
            .read_as_utc(local)?
            .and_then(|_| local.get(..16))
            .map(str::to_string),
        (Source::ShellHistory, _, Some(time)) => store.to_local(time)?,
        (Source::AptLog, None, _) | (Source::ShellHistory, _, None) => None,
    };
    Ok(Dated { install, shown })
}

/// Says how many damaged entries were left out, if any were, since the record
/// that was looked for may be among them.
fn say_damaged(skipped: usize, err: &mut dyn Write) -> Result<(), Failure> {
    if skipped > 0 {
        write!(err, "{}", import::damaged(skipped))?;
    }
    Ok(())
}

/// Runs `why-installed why`, with a package or without, and gives the exit
/// code. It first saves what apt's logs and the hook's log say.
///
/// # Errors
///
/// If the database or `dpkg-query` fails, the note cannot be read, or output
/// cannot be written. With a note to save, whatever fails before it is saved is
/// an [`Error::NoteNotSaved`].
pub fn run(
    paths: &Paths,
    package: Option<&str>,
    note: Option<&str>,
    person: Person,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    let (mut store, skipped, found) = match look_up(paths, package, note, err) {
        Ok(looked_up) => looked_up,
        // Said here, once, for every way to fail before the note is saved.
        Err(cause) if note.is_some() => return Err(Error::NoteNotSaved { cause }.into()),
        Err(cause) => return Err(cause),
    };
    match found {
        Some(found) => one(&mut store, found, note, person, skipped, out, err),
        None => diary(&store, skipped, out, err),
    }
}

/// What is known about the package asked for, before it is answered.
struct Found<'a> {
    /// As it was asked for.
    asked: &'a str,
    name: &'a str,
    rows: Vec<Dated>,
    installed: bool,
    note: Option<String>,
    /// Installed, recorded or noted, so not a misspelling.
    known: bool,
}

/// All that `why` does before it answers: opens the database, saves what the
/// logs say, looks up the package asked for, as `name` or `name:arch`, and
/// saves a note that was given. Returns the database, how many damaged entries
/// were left out, and what was found if a package was asked for.
fn look_up<'a>(
    paths: &Paths,
    package: Option<&'a str>,
    note: Option<&str>,
    err: &mut dyn Write,
) -> Result<(Store, usize, Option<Found<'a>>), Cause> {
    let mut store = Store::open(&paths.database)?;
    let report = import::refresh_to_answer(&mut store, paths)?;
    for warning in &report.warnings {
        writeln!(err, "why-installed: warning: {warning}")?;
    }
    let Some(asked) = package else {
        return Ok((store, report.skipped, None));
    };
    let this_computer;
    let (name, arch) = match asked.split_once(':') {
        // To apt, and in the list of `export`, this computer's own architecture.
        Some((name, "native")) => {
            this_computer = system::architecture()?;
            (name, Some(this_computer.as_str()))
        }
        Some((name, arch)) => (name, Some(arch).filter(|&arch| arch != "all")),
        None => (asked, None),
    };
    let history = store
        .history(name)?
        .into_iter()
        .map(|install| dated(&store, install))
        .collect::<Result<Vec<_>, _>>()?;
    let rows = counted(history, arch);
    let installed = system::is_installed(name, arch)?;
    let mut text = store.note(name)?;
    // A name that is none of these is most likely misspelled.
    let known = installed || !rows.is_empty() || text.is_some();
    if let Some(new) = note.filter(|_| known) {
        let new = new.trim();
        store.set_note(name, new)?;
        text = Some(new.to_string());
    }
    let found = Found {
        asked,
        name,
        rows,
        installed,
        note: text,
        known,
    };
    Ok((store, report.skipped, Some(found)))
}

/// Answers for the package asked for, and asks for a note if there is none.
fn one(
    store: &mut Store,
    found: Found,
    note: Option<&str>,
    person: Person,
    skipped: usize,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    let Person {
        input,
        at_terminal,
        waiting,
    } = person;
    let Found {
        asked,
        name,
        rows,
        installed,
        note: text,
        known,
    } = found;
    let automatic = rows
        .first()
        .is_some_and(|row| row.install.automatic == Some(true));
    let apt_why = (installed && automatic)
        .then(|| system::apt_why(asked))
        .flatten();
    let answer = render(&Answer {
        name: asked,
        rows: &rows,
        note: text.as_deref(),
        installed,
        apt_why: apt_why.as_deref(),
    });
    // A note is an answer too.
    let answered = !rows.is_empty() || text.is_some();
    if answered {
        write!(out, "{answer}")?;
    } else {
        write!(err, "{answer}")?;
    }
    if note.is_some() && !known {
        writeln!(err, "The note was not saved.")?;
    }
    if rows.is_empty() {
        say_damaged(skipped, err)?;
    }

    let mut code = u8::from(!answered);
    if at_terminal && known && text.is_none() {
        set_aside(waiting, Duration::ZERO, TYPED_BEFORE, out)?;
        if let Some(new) = ask(input, waiting, out)? {
            let saved = save_typed(store, name, &new, out);
            // Whether or not that worked, the lines after the note are not left
            // for the shell to run.
            set_aside(waiting, PASTE, TYPED_AFTER, out)?;
            saved?;
            code = 0;
        }
    }
    Ok(code)
}

/// Saves a note that was typed, unless one was written while the question
/// waited, which may have been for hours.
fn save_typed(
    store: &mut Store,
    name: &str,
    note: &str,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let added = store
        .add_note(name, note)
        .map_err(|error| Error::NoteNotSaved {
            cause: error.into(),
        })?;
    if added {
        return Ok(());
    }
    writeln!(
        out,
        "Another note was written in the meantime, so yours was not saved. \
         The one there now:"
    )?;
    if let Some(there) = store.note(name)? {
        writeln!(out, "{}", note_line(&there))?;
    }
    Ok(())
}

const TYPED_BEFORE: &str = "Typed before the question, so not used:";
const TYPED_AFTER: &str = "Only one line can be a note, so these were not used:";

/// How long a pasted block may still take to arrive after its first line.
const PASTE: Duration = Duration::from_millis(50);

/// How many of the lines set aside are shown, and how much of each.
const SHOWN_LINES: usize = 5;
const SHOWN_CHARS: usize = 200;

/// Takes the lines that wait in the terminal, so that none of them is read as a
/// note or left for the shell, and shows them under `heading`.
fn set_aside(
    waiting: &mut dyn FnMut(Duration) -> Vec<u8>,
    pause: Duration,
    heading: &str,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let taken = waiting(pause);
    let taken = String::from_utf8_lossy(&taken);
    // A shell that is reading its command line leaves Enter as a carriage return.
    let mut lines = taken
        .split(['\n', '\r'])
        .filter(|line| !line.is_empty())
        .peekable();
    if lines.peek().is_none() {
        return Ok(());
    }
    writeln!(out, "{heading}")?;
    for line in lines.by_ref().take(SHOWN_LINES) {
        let start: String = line.chars().take(SHOWN_CHARS).collect();
        let cut = if start.len() < line.len() { "..." } else { "" };
        writeln!(out, "  {}{cut}", clean(&start))?;
    }
    let more = lines.count();
    if more > 0 {
        writeln!(out, "  and {more} more")?;
    }
    Ok(())
}

/// The most characters that a typed note can have. A terminal drops what goes
/// past 4095 bytes of a line without a word, and deleting some of it then hides
/// that. The lower this limit is, the more must be deleted for that: some 3,000
/// characters of plain English, and fewer of wider ones.
const LONGEST_TYPED: usize = 1_000;

/// Why a typed line cannot be saved, or else the note in it, without the spaces
/// around it.
fn typed_note(line: &[u8]) -> Result<&str, &'static str> {
    // First, since a line may have been cut inside a character.
    if String::from_utf8_lossy(line).chars().count() > LONGEST_TYPED {
        return Err("a typed note can have 1,000 characters at most. Use --note for a longer one.");
    }
    let Ok(text) = str::from_utf8(line) else {
        return Err(
            "part of it cannot be read. On some terminals, backspace deletes half a letter. \
             Type it again, or use --note.",
        );
    };
    let note = text.trim();
    // Arrows and other keys that edit a line arrive as control characters.
    if note.chars().any(|c| c.is_control() && c != '\t') {
        return Err("keys such as the arrows cannot be used here.");
    }
    Ok(note)
}

/// Asks for a note until a line can be saved as it was typed. `None` if nothing
/// was typed, or input ended before the line did. The lines that wait after one
/// that gives no note are set aside here, and after a note by the caller, once
/// it is saved.
fn ask(
    input: &mut dyn BufRead,
    waiting: &mut dyn FnMut(Duration) -> Vec<u8>,
    out: &mut dyn Write,
) -> Result<Option<String>, Failure> {
    loop {
        write!(out, "No note yet. Why did you install it? > ")?;
        out.flush()?;
        let mut line = Vec::new();
        input
            .read_until(b'\n', &mut line)
            .map_err(|cause| Error::NoteNotSaved {
                cause: format!("it could not be read: {cause}").into(),
            })?;
        if line.pop_if(|&mut byte| byte == b'\n').is_none() {
            // So that the shell's prompt starts on a line of its own.
            writeln!(out)?;
            set_aside(waiting, PASTE, TYPED_AFTER, out)?;
            return Ok(None);
        }
        match typed_note(&line) {
            Ok("") => {
                set_aside(waiting, PASTE, TYPED_AFTER, out)?;
                return Ok(None);
            }
            Ok(note) => return Ok(Some(note.to_string())),
            Err(why) => {
                writeln!(out, "Not saved: {why}")?;
                set_aside(waiting, PASTE, TYPED_AFTER, out)?;
            }
        }
    }
}

/// Lists every install.
fn diary(
    store: &Store,
    skipped: usize,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    let rows = store
        .diary()?
        .into_iter()
        .map(|install| dated(store, install))
        .collect::<Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        writeln!(
            err,
            "Nothing is recorded yet. Run `why-installed import` to look in apt's logs \
             and your bash history."
        )?;
        say_damaged(skipped, err)?;
        return Ok(0);
    }
    let mut notes = BTreeMap::new();
    let names: BTreeSet<&str> = rows
        .iter()
        .map(|row| row.install.package.as_str())
        .collect();
    for name in names {
        if let Some(note) = store.note(name)? {
            notes.insert(name.to_string(), note);
        }
    }
    write!(out, "{}", render_diary(&rows, &notes))?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use std::cell::RefCell;
    use std::sync::Barrier;
    use std::thread;
    use std::time::Duration;

    use super::{Answer, Dated, Person, counted, render, render_diary, run};
    use crate::import::{Paths, import_all};
    use crate::scratch::Scratch;
    use crate::store::{Install, Source, Store};

    /// An apt row of an install that was asked for.
    fn row(package: &str, local: &str, command: &str) -> Dated {
        Dated {
            install: Install {
                package: package.to_string(),
                arch: Some("amd64".to_string()),
                version: Some("1.0".to_string()),
                time: None,
                local_time: Some(format!("{local}:30")),
                utc_offset: None,
                command: Some(command.to_string()),
                folder: None,
                uid: None,
                automatic: Some(false),
                failed: None,
                source: Source::AptLog,
            },
            shown: Some(local.to_string()),
        }
    }

    /// A row from bash history with no time.
    fn typed(package: &str, command: &str) -> Dated {
        let mut row = row(package, "2026-01-01 00:00", command);
        row.install.arch = None;
        row.install.version = None;
        row.install.local_time = None;
        row.install.automatic = None;
        row.install.source = Source::ShellHistory;
        row.shown = None;
        row
    }

    fn terraform() -> Dated {
        row("terraform", "2026-03-14 10:20", "apt install terraform")
    }

    fn answer<'a>(name: &'a str, rows: &'a [Dated]) -> Answer<'a> {
        Answer {
            name,
            rows,
            note: None,
            installed: true,
            apt_why: None,
        }
    }

    #[test]
    fn shows_every_fact() {
        let rows = [terraform()];
        assert_eq!(
            render(&answer("terraform", &rows)),
            "terraform: installed 2026-03-14 10:20\n\
             \x20 command: apt install terraform\n\
             \x20 folder:  unknown\n\
             \x20 source:  apt log\n"
        );
        let mut rows = [terraform()];
        rows[0].install.folder = Some("/home/sam/web".to_string());
        let shown = render(&Answer {
            note: Some("needed for the lab"),
            ..answer("terraform", &rows)
        });
        assert!(shown.contains("  folder:  /home/sam/web\n"), "{shown}");
        assert!(
            shown.ends_with("  source:  apt log\n  note:    needed for the lab\n"),
            "{shown}"
        );
    }

    #[test]
    fn says_unknown() {
        let mut rows = [typed("jq", "apt install jq")];
        assert_eq!(
            render(&answer("jq", &rows)),
            "jq: installed unknown\n\
             \x20 command: apt install jq\n\
             \x20 folder:  unknown\n\
             \x20 source:  bash history\n"
        );
        rows[0].install.command = None;
        let shown = render(&answer("jq", &rows));
        assert!(shown.contains("  command: unknown\n"), "{shown}");
    }

    #[test]
    fn mentions_earlier_installs() {
        let rows = [terraform(), terraform(), terraform()];
        for (count, last) in [
            (1, "  source:  apt log\n"),
            (2, "  1 earlier install\n"),
            (3, "  2 earlier installs\n"),
        ] {
            let shown = render(&answer("terraform", &rows[..count]));
            assert!(shown.ends_with(last), "{shown}");
        }
    }

    #[test]
    fn explains_automatic_packages() {
        let mut rows = [row(
            "libexample",
            "2026-03-14 10:20",
            "apt install terraform",
        )];
        rows[0].install.automatic = Some(true);
        let shown = render(&answer("libexample", &rows));
        assert!(
            shown.contains("\n  came along with: apt install terraform\n"),
            "{shown}"
        );
        assert!(!shown.contains("command:"), "{shown}");

        let shown = render(&Answer {
            apt_why: Some("terraform Depends libexample\n\nsecond\u{1b}[2J line\r\n"),
            ..answer("libexample", &rows)
        });
        assert!(
            shown.ends_with(
                "  source:  apt log\n    terraform Depends libexample\n\n    \
                 second\\u{1b}[2J line\n"
            ),
            "{shown}"
        );
        for nothing in ["", "\n\n"] {
            let shown = render(&Answer {
                apt_why: Some(nothing),
                ..answer("libexample", &rows)
            });
            assert!(shown.ends_with("  source:  apt log\n"), "{shown}");
        }

        rows[0].install.automatic = None;
        let shown = render(&answer("libexample", &rows));
        assert!(shown.contains("  command: apt install"), "{shown}");
    }

    #[test]
    fn says_when_it_is_not_installed_now() {
        let rows = [terraform(), terraform()];
        let shown = render(&Answer {
            installed: false,
            ..answer("terraform", &rows)
        });
        assert!(
            shown.ends_with("  1 earlier install\n  It is not installed now.\n"),
            "{shown}"
        );
    }

    #[test]
    fn escapes_control_characters() {
        let mut rows = [row(
            "terraform",
            "2026-03-14 10:20",
            "apt\u{1b}[2J\ninstall",
        )];
        rows[0].install.folder = Some("/home/sam/a\tb\rc\u{9b}".to_string());
        let shown = render(&Answer {
            note: Some("one\ntwo"),
            ..answer("terra\u{7}form", &rows)
        });
        assert_eq!(
            shown,
            "terra\\u{7}form: installed 2026-03-14 10:20\n\
             \x20 command: apt\\u{1b}[2J\\ninstall\n\
             \x20 folder:  /home/sam/a\\tb\\rc\\u{9b}\n\
             \x20 source:  apt log\n\
             \x20 note:    one\\ntwo\n"
        );
        let notes = BTreeMap::from([("terraform".to_string(), "one\ntwo".to_string())]);
        let shown = render_diary(&rows, &notes);
        assert_eq!(
            shown,
            "2026-03-14 10:20 | apt\\u{1b}[2J\\ninstall | folder \
             /home/sam/a\\tb\\rc\\u{9b}\n  terraform (one\\ntwo)\n"
        );
    }

    fn arches(rows: Vec<Dated>) -> Vec<Option<String>> {
        rows.into_iter().map(|row| row.install.arch).collect()
    }

    #[test]
    fn keeps_the_rows_of_the_architecture_asked_for() {
        let with = |arch: Option<&str>, command: &str| {
            let mut row = row("hello", "2026-03-14 10:20", command);
            row.install.arch = arch.map(str::to_string);
            row
        };
        let rows = vec![
            with(Some("amd64"), "one"),
            with(Some("i386"), "two"),
            with(None, "three"),
        ];
        let named = |name: &str| Some(name.to_string());
        assert_eq!(arches(counted(rows.clone(), None)).len(), 3);
        assert_eq!(arches(counted(rows.clone(), Some("all"))).len(), 3);
        assert_eq!(
            arches(counted(rows.clone(), Some("i386"))),
            [named("i386"), None]
        );
        assert_eq!(arches(counted(rows.clone(), Some("armhf"))), [None]);
    }

    #[test]
    fn counts_one_run_for_two_architectures_once() {
        let mut first = terraform();
        first.install.automatic = Some(true);
        let mut second = terraform();
        second.install.arch = Some("i386".to_string());
        let rows = counted(vec![first.clone(), second.clone()], None);
        assert_eq!(rows.len(), 1);
        // The command named one of them, so it did not merely come along.
        assert_eq!(rows[0].install.automatic, Some(false));
        second.install.automatic = None;
        let rows = counted(vec![first.clone(), second.clone()], None);
        assert_eq!(rows[0].install.automatic, None);

        // One from another folder, or an unknown one, is another run.
        let mut elsewhere = second.clone();
        elsewhere.install.folder = Some("/home/sam/web".to_string());
        assert_eq!(counted(vec![first.clone(), elsewhere], None).len(), 2);

        second.install.command = Some("apt install terraform:i386".to_string());
        assert_eq!(counted(vec![first, second], None).len(), 2);
    }

    #[test]
    fn apt_rows_hide_the_shell_history_row() {
        let rows = vec![terraform(), typed("terraform", "apt install terraform -y")];
        let kept = counted(rows.clone(), None);
        assert_eq!(kept.len(), 1);
        let shown = render(&answer("terraform", &kept));
        assert!(!shown.contains("earlier"), "{shown}");
        // Even where no apt row is of the architecture.
        assert!(counted(rows.clone(), Some("i386")).is_empty());
        let shown = render_diary(&rows, &BTreeMap::new());
        assert_eq!(
            shown,
            "2026-03-14 10:20 | apt install terraform | folder unknown\n  terraform\n"
        );
    }

    const ERROR_LINE: &str = "  apt logged an error in that run, so it or another package may not \
                              have been fully installed.\n";

    #[test]
    fn says_that_apt_logged_an_error() {
        let mut failed = terraform();
        failed.install.failed = Some(true);
        let mut answered = answer("terraform", std::slice::from_ref(&failed));
        answered.note = Some("for the lab");
        let shown = render(&answered);
        assert!(
            shown.contains(&format!(
                "  source:  apt log\n{ERROR_LINE}  note:    for the lab\n"
            )),
            "{shown}"
        );
        for unfailed in [None, Some(false)] {
            let mut row = terraform();
            row.install.failed = unfailed;
            let shown = render(&answer("terraform", &[row]));
            assert!(!shown.contains("error"), "{shown}");
        }
        // Only the run that is shown counts.
        let shown = render(&answer("terraform", &[terraform(), failed]));
        assert!(!shown.contains("error"), "{shown}");
    }

    #[test]
    fn one_run_for_two_architectures_failed_if_either_row_says_so() {
        let mut other = terraform();
        other.install.arch = Some("i386".to_string());
        other.install.failed = Some(true);
        let kept = counted(vec![terraform(), other], None);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].install.failed, Some(true));
    }

    /// Either order of the two rows, and every value of each.
    #[test]
    fn one_run_is_unknown_unless_one_row_failed_or_both_did_not() {
        const YES: Option<bool> = Some(true);
        const NO: Option<bool> = Some(false);
        for (first, second, together) in [
            (YES, YES, YES),
            (YES, NO, YES),
            (YES, None, YES),
            (NO, NO, NO),
            (NO, None, None),
            (None, None, None),
        ] {
            for (one, other) in [(first, second), (second, first)] {
                let mut amd64 = terraform();
                amd64.install.failed = one;
                let mut i386 = terraform();
                i386.install.arch = Some("i386".to_string());
                i386.install.failed = other;
                let kept = counted(vec![amd64, i386], None);
                assert_eq!(kept.len(), 1);
                assert_eq!(kept[0].install.failed, together, "{one:?} {other:?}");
            }
        }
    }

    #[test]
    fn diary_marks_a_run_that_logged_an_error() {
        let mut failed = terraform();
        failed.install.failed = Some(true);
        let rows = [
            row("libexample", "2026-03-14 10:20", "apt install terraform"),
            failed,
        ];
        assert_eq!(
            render_diary(&rows, &BTreeMap::new()),
            "2026-03-14 10:20 | apt install terraform | folder unknown | error\n\
             \x20 libexample terraform\n"
        );
    }

    #[test]
    fn reads_an_error_from_the_log() {
        let log = LOG.replace(
            "End-Date",
            "Error: Sub-process returned an error code (1)\nEnd-Date",
        );
        let machine = Machine::new(&log);
        let ran = machine.asked("terraform");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        assert!(ran.out.contains(ERROR_LINE), "{}", ran.out);
        let diary = machine.ran(None, None, false, b"");
        assert!(
            diary.out.contains("folder unknown | error\n"),
            "{}",
            diary.out
        );
    }

    /// What apt is doing now is not yet known to have succeeded.
    #[test]
    fn hears_of_an_error_that_came_after_the_first_reading() {
        let (running, _) = LOG.split_once("End-Date").unwrap();
        let machine = Machine::new(running);
        assert!(!machine.asked("terraform").out.contains(ERROR_LINE));
        let ended = format!("{running}Error: it broke\nEnd-Date: 2026-03-14  10:20:40\n");
        std::fs::write(machine.scratch.path().join("apt/history.log"), ended).unwrap();
        let ran = machine.asked("terraform");
        assert!(ran.out.contains(ERROR_LINE), "{}", ran.out);
    }

    #[test]
    fn diary_puts_undated_last() {
        let came = |package: &str| {
            let mut row = row(package, "2026-03-14 10:20", "apt install terraform");
            row.install.automatic = Some(true);
            row
        };
        let mut twice = terraform();
        twice.install.arch = Some("i386".to_string());
        let mut later = row("cups", "2026-03-15 09:00", "apt install cups");
        later.install.folder = Some("/home/sam".to_string());
        let rows = [
            came("libexample"),
            terraform(),
            came("libother"),
            twice,
            later,
            typed("jq", "apt install jq gron"),
            typed("gron", "apt install jq gron"),
        ];
        let notes = BTreeMap::from([
            ("terraform".to_string(), "needed for the lab".to_string()),
            ("libother".to_string(), "odd".to_string()),
        ]);
        assert_eq!(
            render_diary(&rows, &notes),
            "2026-03-14 10:20 | apt install terraform | folder unknown\n\
             \x20 terraform (needed for the lab)\n\
             \x20 came along: libexample libother (odd)\n\
             2026-03-15 09:00 | apt install cups | folder /home/sam\n\
             \x20 cups\n\
             unknown | apt install jq gron | folder unknown\n\
             \x20 jq gron\n"
        );
        // Only packages that came along: no line for the others.
        assert_eq!(
            render_diary(&[came("libexample")], &BTreeMap::new()),
            "2026-03-14 10:20 | apt install terraform | folder unknown\n\
             \x20 came along: libexample\n"
        );
    }

    const LOG: &str = "\
Start-Date: 2026-03-14  10:20:30
Commandline: apt install terraform
Install: terraform:amd64 (1.0), libexample:amd64 (2.0, automatic), hello:amd64 (2.10)
End-Date: 2026-03-14  10:20:40
";

    /// Sources and a database of their own.
    struct Machine {
        scratch: Scratch,
        paths: Paths,
        /// What waits in the terminal, one for each time it is looked at.
        waiting: RefCell<Vec<&'static [u8]>>,
        /// The pause before each look.
        pauses: RefCell<Vec<Duration>>,
    }

    /// What a command gave.
    struct Ran {
        code: u8,
        out: String,
        err: String,
    }

    const PROMPT: &str = "No note yet. Why did you install it? > ";

    impl Machine {
        fn new(log: &str) -> Machine {
            let scratch = Scratch::new();
            scratch.write("apt/history.log", log);
            let paths = Paths {
                apt_logs: scratch.path().join("apt"),
                hook_log: scratch.write("hook.log", ""),
                bash_history: scratch.write(".bash_history", "apt install jq\n"),
                database: scratch.path().join("why.db"),
                installer_status: std::path::PathBuf::new(),
            };
            Machine {
                scratch,
                paths,
                waiting: RefCell::default(),
                pauses: RefCell::default(),
            }
        }

        /// `typed` is what is waiting on standard input, at a terminal or not.
        fn ran(
            &self,
            package: Option<&str>,
            note: Option<&str>,
            at_terminal: bool,
            typed: &[u8],
        ) -> Ran {
            let mut input = typed;
            let person = Person {
                input: &mut input,
                at_terminal,
                waiting: &mut |pause| {
                    self.pauses.borrow_mut().push(pause);
                    let mut waiting = self.waiting.borrow_mut();
                    if waiting.is_empty() {
                        Vec::new()
                    } else {
                        waiting.remove(0).to_vec()
                    }
                },
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = match run(&self.paths, package, note, person, &mut out, &mut err) {
                Ok(code) => code,
                Err(failure) => {
                    err.extend(failure.to_string().into_bytes());
                    2
                }
            };
            let text = |bytes| String::from_utf8(bytes).unwrap();
            Ran {
                code,
                out: text(out),
                err: text(err),
            }
        }

        fn asked(&self, package: &str) -> Ran {
            self.ran(Some(package), None, false, b"")
        }

        fn store(&self) -> Store {
            Store::open(&self.paths.database).unwrap()
        }

        fn note(&self, package: &str) -> Option<String> {
            self.store().note(package).unwrap()
        }

        /// Saves a row as if from bash history.
        fn typed(&self, package: &str, time: Option<i64>) {
            let mut install = typed(package, "apt install it").install;
            install.time = time;
            self.store().save(&[install]).unwrap();
        }
    }

    #[test]
    fn reads_the_logs_before_answering() {
        let machine = Machine::new(LOG);
        let ran = machine.asked("terraform");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        assert_eq!(
            ran.out,
            "terraform: installed 2026-03-14 10:20\n\
             \x20 command: apt install terraform\n\
             \x20 folder:  unknown\n\
             \x20 source:  apt log\n\
             \x20 It is not installed now.\n"
        );
        // Bash history is left to `import`.
        assert_eq!(machine.asked("jq").code, 1);
    }

    /// Runs `why terraform` in many copies at once, and gives what each said on
    /// standard error.
    fn at_once(paths: &Paths) -> Vec<String> {
        const COPIES: usize = 60;
        let ready = Barrier::new(COPIES);
        let copy = || {
            ready.wait();
            let person = Person {
                input: &mut &b""[..],
                at_terminal: false,
                waiting: &mut |_| Vec::new(),
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(paths, Some("terraform"), None, person, &mut out, &mut err);
            assert_eq!(code.unwrap(), 0);
            String::from_utf8(err).unwrap()
        };
        thread::scope(|scope| {
            let copies: Vec<_> = (0..COPIES).map(|_| scope.spawn(copy)).collect();
            copies
                .into_iter()
                .map(|copy| copy.join().unwrap())
                .collect()
        })
    }

    #[test]
    fn copies_with_nothing_new_need_no_write_lock() {
        let machine = Machine::new(LOG);
        machine.asked("terraform");
        // Held throughout, so that a copy that wants to write cannot.
        let other = rusqlite::Connection::open(&machine.paths.database).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(at_once(&machine.paths), vec![String::new(); 60]);
    }

    #[test]
    fn copies_with_something_new_save_each_row_once() {
        let machine = Machine::new(LOG);
        assert_eq!(at_once(&machine.paths), vec![String::new(); 60]);
        let saved = machine.store().diary().unwrap();
        let alone = Machine::new(LOG);
        alone.asked("terraform");
        assert_eq!(saved, alone.store().diary().unwrap());
        assert_ne!(saved, []);
    }

    #[test]
    fn warns_once_and_still_answers() {
        let mut machine = Machine::new(LOG);
        machine.paths.hook_log = machine.scratch.path().join("no-hook.log");
        for package in [Some("terraform"), None] {
            let ran = machine.ran(package, None, false, b"");
            assert_eq!(ran.code, 0);
            assert!(ran.out.contains("apt install terraform"), "{}", ran.out);
            assert_eq!(ran.err.lines().count(), 1, "{}", ran.err);
            assert!(
                ran.err
                    .starts_with("why-installed: warning: the hook is not installed"),
                "{}",
                ran.err
            );
        }
    }

    /// Makes every write to `table` fail, as a full disk would.
    fn refuse_writes(machine: &Machine, table: &str) {
        machine.store();
        rusqlite::Connection::open(&machine.paths.database)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TRIGGER full BEFORE INSERT ON {table}
                 BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END"
            ))
            .unwrap();
    }

    #[test]
    fn answers_from_what_is_stored_when_new_installs_cannot_be_saved() {
        let machine = Machine::new(LOG);
        machine.typed("jq", None);
        refuse_writes(&machine, "installs");
        for package in [Some("jq"), None] {
            let ran = machine.ran(package, None, false, b"");
            assert_eq!(ran.code, 0, "{}", ran.err);
            assert!(ran.out.contains("apt install it"), "{}", ran.out);
            assert_eq!(ran.err.lines().count(), 1, "{}", ran.err);
            assert!(
                ran.err.starts_with(
                    "why-installed: warning: what the logs say could not be saved, so this \
                     may be out of date: "
                ),
                "{}",
                ran.err
            );
            assert!(ran.err.contains("disk is full"), "{}", ran.err);
        }
        // `import` has nothing to answer, so it fails.
        let mut store = machine.store();
        let installed = BTreeSet::new();
        assert!(import_all(&mut store, &machine.paths, &installed).is_err());
    }

    #[test]
    fn fails_when_the_note_asked_for_cannot_be_saved() {
        let machine = Machine::new(LOG);
        refuse_writes(&machine, "notes");
        let ran = machine.ran(Some("terraform"), Some("for the lab"), false, b"");
        assert_eq!((ran.code, ran.out.as_str()), (2, ""));
        assert_note_not_saved(&machine, &ran.err);
    }

    /// Says that the note was not saved, where and why, and not that `why`
    /// did not run.
    fn assert_note_not_saved(machine: &Machine, err: &str) {
        let start = format!(
            "the note was not saved: cannot use the database {}: ",
            machine.paths.database.display()
        );
        assert!(err.starts_with(&start), "{err}");
        assert!(err.ends_with("disk is full"), "{err}");
    }

    #[test]
    fn says_that_a_typed_note_was_not_saved() {
        let machine = Machine::new(LOG);
        refuse_writes(&machine, "notes");
        let ran = machine.ran(Some("terraform"), None, true, b"for the lab\n");
        assert_eq!(ran.code, 2);
        assert!(ran.out.ends_with(PROMPT), "{}", ran.out);
        assert_note_not_saved(&machine, &ran.err);
    }

    /// Input that fails.
    struct Unreadable;

    impl std::io::Read for Unreadable {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("it broke"))
        }
    }

    #[test]
    fn says_that_a_note_that_cannot_be_read_was_not_saved() {
        let machine = Machine::new(LOG);
        let person = Person {
            input: &mut std::io::BufReader::new(Unreadable),
            at_terminal: true,
            waiting: &mut |_| Vec::new(),
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let failure = run(
            &machine.paths,
            Some("terraform"),
            None,
            person,
            &mut out,
            &mut err,
        );
        assert_eq!(
            failure.unwrap_err().to_string(),
            "the note was not saved: it could not be read: it broke"
        );
    }

    /// Ways for `why` to fail before it gets to the note.
    fn broken_machines() -> Vec<(&'static str, Machine)> {
        let newer = Machine::new(LOG);
        newer.store();
        sql(&newer, "PRAGMA user_version = 99");
        let garbage = Machine::new(LOG);
        std::fs::write(
            &garbage.paths.database,
            "no database, but long enough to tell",
        )
        .unwrap();
        let folder = Machine::new(LOG);
        std::fs::create_dir(&folder.paths.database).unwrap();
        // A saved fact that cannot be read, so that looking the package up fails.
        let unreadable = Machine::new(LOG);
        unreadable.asked("terraform");
        sql(&unreadable, "UPDATE installs SET uid = -1");
        vec![
            ("a newer database", newer),
            ("not a database", garbage),
            ("a folder", folder),
            ("a lookup that fails", unreadable),
        ]
    }

    fn sql(machine: &Machine, sql: &str) {
        rusqlite::Connection::open(&machine.paths.database)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    /// Whatever stops `why` before the note is saved, the note was not saved.
    /// Without a note to save, the error is the same, and says nothing of one.
    #[test]
    fn says_that_a_given_note_was_not_saved_whatever_stopped_it() {
        for (name, machine) in broken_machines() {
            let plain = machine.asked("terraform");
            assert_eq!((plain.code, plain.out.as_str()), (2, ""), "{name}");
            assert!(
                plain.err.starts_with("cannot use "),
                "{name}: {}",
                plain.err
            );
            let noted = machine.ran(Some("terraform"), Some("for the lab"), false, b"");
            assert_eq!((noted.code, noted.out.as_str()), (2, ""), "{name}");
            assert_eq!(
                noted.err,
                format!("the note was not saved: {}", plain.err),
                "{name}"
            );
        }
    }

    /// Output that cannot be written.
    struct Closed;

    impl std::io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("nobody reads"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The note is saved by then, so to say that it was not would be false.
    #[test]
    fn says_nothing_of_the_note_when_only_the_answer_cannot_be_written() {
        let machine = Machine::new(LOG);
        let person = Person {
            input: &mut &b""[..],
            at_terminal: false,
            waiting: &mut |_| Vec::new(),
        };
        let mut err = Vec::new();
        let failure = run(
            &machine.paths,
            Some("terraform"),
            Some("for the lab"),
            person,
            &mut Closed,
            &mut err,
        );
        assert_eq!(failure.unwrap_err().to_string(), "nobody reads");
        assert_eq!(err, b"");
        assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
    }

    /// The warning comes before the note is saved, so `why` stops there.
    #[test]
    fn says_that_a_note_was_not_saved_when_a_warning_cannot_be_written() {
        let mut machine = Machine::new(LOG);
        machine.paths.hook_log = machine.scratch.path().join("no-hook.log");
        let person = Person {
            input: &mut &b""[..],
            at_terminal: false,
            waiting: &mut |_| Vec::new(),
        };
        let failure = run(
            &machine.paths,
            Some("terraform"),
            Some("for the lab"),
            person,
            &mut Vec::new(),
            &mut Closed,
        );
        assert_eq!(
            failure.unwrap_err().to_string(),
            "the note was not saved: nobody reads"
        );
        assert_eq!(machine.note("terraform"), None);
    }

    #[test]
    fn counts_damaged_entries_only_when_there_is_no_record() {
        let machine = Machine::new(&format!("{LOG}\nStart-Date: never\n"));
        let ran = machine.asked("terraform");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        for package in ["no-such-package", "dpkg"] {
            let ran = machine.asked(package);
            assert!(
                ran.err.ends_with("Skipped 1 damaged entry.\n"),
                "{}",
                ran.err
            );
        }
        let ran = Machine::new("Start-Date: never\n").ran(None, None, false, b"");
        assert!(ran.err.contains("Skipped 1 damaged entry."), "{}", ran.err);
    }

    #[test]
    fn accepts_an_architecture() {
        let machine = Machine::new(LOG);
        for name in ["hello:amd64", "hello:all"] {
            let ran = machine.asked(name);
            assert_eq!(ran.code, 0, "{}", ran.err);
            let start = format!("{name}: installed 2026-03-14 10:20\n");
            assert!(ran.out.starts_with(&start), "{}", ran.out);
        }
        let ran = machine.asked("hello:i386");
        assert_eq!((ran.code, ran.out.as_str()), (1, ""));
        assert_eq!(ran.err, "hello:i386 is not installed and has no record.\n");
        // The note is on the name.
        let ran = machine.ran(Some("hello:amd64"), Some("greetings"), false, b"");
        assert_eq!(ran.code, 0);
        assert_eq!(machine.note("hello").as_deref(), Some("greetings"));
    }

    /// dpkg is installed in the test image, and no log here explains it.
    #[test]
    fn distinguishes_missing_records() {
        let machine = Machine::new(LOG);
        let installed = machine.asked("dpkg");
        assert_eq!((installed.code, installed.out.as_str()), (1, ""));
        assert_eq!(
            installed.err,
            "dpkg is installed, but no record says why.\n\
             `why-installed import` also looks in bash history.\n"
        );
        let unknown = machine.asked("terrafrom");
        assert_eq!((unknown.code, unknown.out.as_str()), (1, ""));
        assert_eq!(
            unknown.err,
            "terrafrom is not installed and has no record.\n"
        );
    }

    #[test]
    fn a_note_counts_as_a_record() {
        let machine = Machine::new(LOG);
        let ran = machine.ran(Some("dpkg"), Some("  came with it  "), false, b"");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        let answer = "dpkg is installed, but no record says why.\n\
                      \x20 note:    came with it\n";
        assert_eq!(ran.out, answer);
        let ran = machine.asked("dpkg");
        assert_eq!((ran.code, ran.out.as_str()), (0, answer));
        // It is replaced without asking.
        let ran = machine.ran(Some("dpkg"), Some("another"), true, b"");
        assert!(ran.out.ends_with("  note:    another\n"), "{}", ran.out);
    }

    #[test]
    fn saves_no_note_on_a_name_it_does_not_know() {
        let machine = Machine::new(LOG);
        let ran = machine.ran(Some("terrafrom"), Some("for the lab"), true, b"typed\n");
        assert_eq!((ran.code, ran.out.as_str()), (1, ""));
        assert_eq!(
            ran.err,
            "terrafrom is not installed and has no record.\nThe note was not saved.\n"
        );
        assert_eq!(machine.note("terrafrom"), None);
    }

    /// A package that was noted without a record, and removed since.
    #[test]
    fn a_note_answers_for_a_package_that_is_gone() {
        let machine = Machine::new(LOG);
        machine.store().set_note("gone", "from long ago").unwrap();
        let ran = machine.asked("gone");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        let answer =
            |note: &str| format!("gone is not installed and has no record.\n  note:    {note}\n");
        assert_eq!(ran.out, answer("from long ago"));
        // Its name is no misspelling, so the note can be replaced.
        let ran = machine.ran(Some("gone"), Some("for the lab"), false, b"");
        assert_eq!((ran.code, ran.out), (0, answer("for the lab")));
        assert_eq!(machine.note("gone").as_deref(), Some("for the lab"));
    }

    #[test]
    fn asks_only_at_a_terminal() {
        let machine = Machine::new(LOG);
        let ran = machine.ran(Some("terraform"), None, false, b"ignored\n");
        assert!(!ran.out.contains('>'), "{}", ran.out);
        // Enter alone, or only spaces.
        for typed in [&b"\n"[..], b"  \t\n"] {
            let ran = machine.ran(Some("terraform"), None, true, typed);
            assert_eq!(ran.code, 0);
            assert!(ran.out.ends_with(&format!("now.\n{PROMPT}")), "{}", ran.out);
            assert_eq!(machine.note("terraform"), None);
        }
        // The end of input, with or without some text before it.
        for typed in [&b""[..], b"half"] {
            let ran = machine.ran(Some("terraform"), None, true, typed);
            assert_eq!(ran.code, 0);
            assert!(ran.out.ends_with(&format!("{PROMPT}\n")), "{}", ran.out);
            assert_eq!(machine.note("terraform"), None);
        }
        let ran = machine.ran(Some("terraform"), None, true, b" for the lab \nmore\n");
        assert_eq!(ran.code, 0);
        assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
        let ran = machine.ran(Some("terraform"), None, true, b"again\n");
        assert!(!ran.out.contains('>'), "{}", ran.out);

        // --note saves without asking.
        let ran = machine.ran(Some("hello"), Some("greetings"), true, b"typed\n");
        assert!(!ran.out.contains('>'), "{}", ran.out);
        assert_eq!(machine.note("hello").as_deref(), Some("greetings"));

        // Not for a name it does not know, and not in the diary.
        for package in [Some("terrafrom"), None] {
            let ran = machine.ran(package, None, true, b"typed\n");
            assert!(!ran.out.contains('>'), "{}", ran.out);
        }
    }

    #[test]
    fn asks_again_for_a_note_it_cannot_save_as_typed() {
        let long = vec![b'y'; 1_001];
        // Cut inside a character, so that it is too long and not UTF-8 as well.
        let cut = [vec![b'y'; 1_000], b"\xf0\x9f".to_vec()].concat();
        let cases: &[(&[u8], &str)] = &[
            (
                &cut,
                "a typed note can have 1,000 characters at most. Use --note for a longer one.",
            ),
            (
                &long,
                "a typed note can have 1,000 characters at most. Use --note for a longer one.",
            ),
            (
                b"nedeed\x1b[D\x1b[D",
                "keys such as the arrows cannot be used here.",
            ),
            (
                b"one\x7ftwo",
                "keys such as the arrows cannot be used here.",
            ),
            (
                b"caf\xff",
                "part of it cannot be read. On some terminals, backspace deletes half a letter. Type it again, or use --note.",
            ),
        ];
        for &(line, why) in cases {
            let machine = Machine::new(LOG);
            let again = format!("{PROMPT}Not saved: {why}\n{PROMPT}");
            // Enter alone, and the end of input.
            for (end, tail) in [(&b"\n"[..], ""), (b"", "\n")] {
                let typed = [line, b"\n", end].concat();
                let ran = machine.ran(Some("terraform"), None, true, &typed);
                assert_eq!((ran.code, ran.err.as_str()), (0, ""), "{why}");
                assert!(ran.out.ends_with(&format!("{again}{tail}")), "{}", ran.out);
                assert_eq!(machine.note("terraform"), None);
            }
            let typed = [line, b"\nfor the lab\n"].concat();
            let ran = machine.ran(Some("terraform"), None, true, &typed);
            assert!(ran.out.ends_with(&again), "{}", ran.out);
            assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
            // The exit code stays the one of the answer.
            let typed = [line, b"\n\n"].concat();
            assert_eq!(machine.ran(Some("dpkg"), None, true, &typed).code, 1);
        }
    }

    #[test]
    fn saves_a_typed_note_with_a_tab_or_of_the_longest_whole_line() {
        // Characters are counted, not bytes.
        let (longest, widest) = ("y".repeat(1_000), "\u{1f600}".repeat(1_000));
        for note in [longest.as_str(), &widest, "for\tthe lab"] {
            let machine = Machine::new(LOG);
            let typed = format!("{note}\n");
            let ran = machine.ran(Some("terraform"), None, true, typed.as_bytes());
            assert_eq!(ran.code, 0);
            assert_eq!(machine.note("terraform").as_deref(), Some(note));
        }
    }

    const BEFORE: &str = "Typed before the question, so not used:\n";
    const AFTER: &str = "Only one line can be a note, so these were not used:\n";

    impl Machine {
        /// As [`Machine::ran`] at a terminal, where `waiting` is what each look
        /// finds. Also gives the pauses before the looks.
        fn ran_ahead(
            &self,
            package: &str,
            typed: &[u8],
            waiting: &[&'static [u8]],
        ) -> (Ran, Vec<Duration>) {
            *self.waiting.borrow_mut() = waiting.to_vec();
            self.pauses.borrow_mut().clear();
            let ran = self.ran(Some(package), None, true, typed);
            (ran, self.pauses.take())
        }
    }

    const NOW: Duration = Duration::ZERO;
    const SOON: Duration = Duration::from_millis(50);

    #[test]
    fn sets_aside_what_was_typed_before_the_question() {
        let machine = Machine::new(LOG);
        let (ran, pauses) = machine.ran_ahead("terraform", b"for the lab\n", &[b"clear\n\nls\n"]);
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        let end = format!("now.\n{BEFORE}  clear\n  ls\n{PROMPT}");
        assert!(ran.out.ends_with(&end), "{}", ran.out);
        assert_eq!(pauses, [NOW, SOON]);
        assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
    }

    #[test]
    fn sets_aside_the_lines_after_an_answer() {
        // A note, Enter alone and the end of input, with and without a text.
        for (typed, end) in [
            (&b"for the lab\n"[..], ""),
            (b"\n", ""),
            (b"", "\n"),
            (b"half", "\n"),
        ] {
            let machine = Machine::new(LOG);
            let (ran, pauses) = machine.ran_ahead("terraform", typed, &[b"", b"rm one\n"]);
            assert_eq!(ran.code, 0, "{}", ran.err);
            let end = format!("{PROMPT}{end}{AFTER}  rm one\n");
            assert!(ran.out.ends_with(&end), "{}", ran.out);
            assert_eq!(pauses, [NOW, SOON]);
        }
    }

    #[test]
    fn sets_aside_the_lines_after_a_refused_one_before_asking_again() {
        let machine = Machine::new(LOG);
        let (ran, pauses) = machine.ran_ahead(
            "terraform",
            b"caf\xff\nfor the lab\n",
            &[b"", b"pasted\n", b"more\n"],
        );
        let end = format!(
            "{PROMPT}Not saved: part of it cannot be read. On some terminals, backspace deletes half a letter. Type it again, or use --note.\n{AFTER}  pasted\n\
             {PROMPT}{AFTER}  more\n"
        );
        assert!(ran.out.ends_with(&end), "{}", ran.out);
        assert_eq!(pauses, [NOW, SOON, SOON]);
        assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
    }

    #[test]
    fn shows_the_lines_set_aside_when_the_note_is_not_saved() {
        let machine = Machine::new(LOG);
        refuse_writes(&machine, "notes");
        let (ran, _) = machine.ran_ahead("terraform", b"for the lab\n", &[b"", b"rm one\n"]);
        assert_eq!(ran.code, 2);
        assert!(
            ran.out.ends_with(&format!("{AFTER}  rm one\n")),
            "{}",
            ran.out
        );
    }

    #[test]
    fn shows_five_lines_cut_short_and_counts_the_rest() {
        let machine = Machine::new(LOG);
        let lines: &[u8] = "\u{1b}[2J\n\n2\n3\n4\n5\n6\n\n7\n".as_bytes();
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[lines]);
        let end = format!("{BEFORE}  \\u{{1b}}[2J\n  2\n  3\n  4\n  5\n  and 2 more\n{PROMPT}");
        assert!(ran.out.ends_with(&end), "{}", ran.out);

        let long: &'static [u8] = format!("{}tail\n", "\u{e9}".repeat(200)).leak().as_bytes();
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[long]);
        let end = format!("{BEFORE}  {}...\n{PROMPT}", "\u{e9}".repeat(200));
        assert!(ran.out.ends_with(&end), "{}", ran.out);

        // Empty lines alone are not worth a word.
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[b"\n\n", b"\n"]);
        assert!(!ran.out.contains("not used"), "{}", ran.out);
    }

    #[test]
    fn shows_whole_what_is_at_the_limits_of_what_is_shown() {
        let machine = Machine::new(LOG);
        // Five lines are all shown, with nothing more to count.
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[b"1\n2\n3\n4\n5\n"]);
        let end = format!("{BEFORE}  1\n  2\n  3\n  4\n  5\n{PROMPT}");
        assert!(ran.out.ends_with(&end), "{}", ran.out);

        // 200 characters are not cut, however many bytes they are.
        let line = "\u{1f600}".repeat(200);
        let typed: &'static [u8] = format!("{line}\n").leak().as_bytes();
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[typed]);
        let end = format!("{BEFORE}  {line}\n{PROMPT}");
        assert!(ran.out.ends_with(&end), "{}", ran.out);

        // Only empty lines are dropped: spaces and bytes that are not text show.
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[b"   \n\xff\n"]);
        let end = format!("{BEFORE}     \n  \u{fffd}\n{PROMPT}");
        assert!(ran.out.ends_with(&end), "{}", ran.out);
    }

    /// A shell that reads its command line leaves Enter as a carriage return, so
    /// what arrives with the command has one where each line ends.
    #[test]
    fn shows_lines_ended_by_a_carriage_return_one_by_one() {
        let machine = Machine::new(LOG);
        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[b"one\rtwo\r"]);
        let end = format!("{BEFORE}  one\n  two\n{PROMPT}");
        assert!(ran.out.ends_with(&end), "{}", ran.out);

        let (ran, _) = machine.ran_ahead("terraform", b"\n", &[b"\r\r"]);
        assert!(!ran.out.contains("not used"), "{}", ran.out);
    }

    #[test]
    fn leaves_the_terminal_alone_when_it_asks_nothing() {
        let machine = Machine::new(LOG);
        machine.store().set_note("hello", "greetings").unwrap();
        for (package, note, at_terminal) in [
            (Some("hello"), None, true),
            (Some("terraform"), Some("for the lab"), true),
            (Some("terrafrom"), None, true),
            (None, None, true),
            (Some("libexample"), None, false),
        ] {
            machine.ran(package, note, at_terminal, b"typed\n");
            assert_eq!(machine.pauses.take(), [], "{package:?} {note:?}");
        }
    }

    #[test]
    fn asks_about_an_installed_package_without_a_record() {
        let machine = Machine::new(LOG);
        let ran = machine.ran(Some("dpkg"), None, true, b"\n");
        assert_eq!((ran.code, ran.out.as_str()), (1, PROMPT));
        assert!(ran.err.contains("no record says why"), "{}", ran.err);
        let ran = machine.ran(Some("dpkg"), None, true, b"came with it\n");
        assert_eq!(ran.code, 0);
        assert_eq!(machine.note("dpkg").as_deref(), Some("came with it"));
    }

    #[test]
    fn shows_the_time_as_apt_wrote_it() {
        // The clocks of New York skip this hour, and UTC would not.
        let machine = Machine::new(&LOG.replace("2026-03-14  10:20", "2026-03-08  02:30"));
        let ran = machine.asked("terraform");
        assert!(
            ran.out
                .starts_with("terraform: installed 2026-03-08 02:30\n"),
            "{}",
            ran.out
        );
        // The converted time only sorts, so another one changes nothing shown.
        let mut install = terraform().install;
        install.package = "cups".to_string();
        install.time = Some(0);
        machine.store().save(&[install]).unwrap();
        let ran = machine.asked("cups");
        assert!(
            ran.out.starts_with("cups: installed 2026-03-14 10:20\n"),
            "{}",
            ran.out
        );
    }

    /// Tests run in UTC.
    #[test]
    fn shows_a_time_that_is_no_date_as_unknown() {
        let machine = Machine::new(LOG);
        machine.typed("jq", Some(1_773_483_630));
        let ran = machine.asked("jq");
        assert!(
            ran.out.starts_with("jq: installed 2026-03-14 10:20\n"),
            "{}",
            ran.out
        );
        for (number, time) in [i64::MAX, i64::MIN, 253_402_300_800, 1 << 40]
            .into_iter()
            .enumerate()
        {
            let name = format!("odd{number}");
            machine.typed(&name, Some(time));
            let ran = machine.asked(&name);
            let start = format!("{name}: installed unknown\n");
            assert!(
                ran.out.starts_with(&start),
                "{time}: {}{}",
                ran.out,
                ran.err
            );
        }
        let ran = machine.ran(None, None, false, b"");
        assert_eq!(ran.code, 0, "{}", ran.err);
        assert!(ran.out.contains("odd3"), "{}", ran.out);
    }

    #[test]
    fn lists_the_diary_with_notes() {
        let machine = Machine::new(LOG);
        machine
            .store()
            .set_note("terraform", "needed for the lab")
            .unwrap();
        let ran = machine.ran(None, None, true, b"typed\n");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        assert_eq!(
            ran.out,
            "2026-03-14 10:20 | apt install terraform | folder unknown\n\
             \x20 terraform (needed for the lab) hello\n\
             \x20 came along: libexample\n"
        );
    }

    /// `export` writes a name that ends in `+` or `-` as `NAME:native`, and apt
    /// takes `NAME:native` for the package of this computer's architecture.
    #[test]
    fn does_not_call_an_installed_name_with_native_not_installed() {
        let ran = Machine::new("").asked("bash:native");
        assert!(!ran.err.contains("is not installed"), "{}", ran.err);
    }

    /// `NAME:native` has the record and the note of `NAME` on this computer,
    /// which is amd64, and a note given with it is saved on the name.
    #[test]
    fn answers_for_a_name_with_native_from_this_architecture() {
        let machine = Machine::new(LOG);
        let ran = machine.ran(Some("terraform:native"), Some("servers"), false, b"");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""), "{}", ran.out);
        assert!(
            ran.out
                .starts_with("terraform:native: installed 2026-03-14 10:20\n"),
            "{}",
            ran.out
        );
        assert!(ran.out.contains("  note:    servers\n"), "{}", ran.out);
        assert_eq!(machine.note("terraform").as_deref(), Some("servers"));
    }

    /// A record of another architecture alone is none of this computer's.
    #[test]
    fn does_not_take_another_architecture_for_native() {
        let machine = Machine::new("");
        let mut install = typed("libexample1", "apt install it").install;
        install.arch = Some("i386".to_string());
        machine.store().save(&[install]).unwrap();
        assert_eq!(machine.asked("libexample1:i386").code, 0);
        let ran = machine.asked("libexample1:native");
        let said = "libexample1:native is not installed and has no record.\n";
        assert_eq!((ran.code, ran.err.as_str()), (1, said));
    }

    #[test]
    fn says_when_nothing_is_recorded() {
        let ran = Machine::new("").ran(None, None, false, b"");
        assert_eq!((ran.code, ran.out.as_str()), (0, ""));
        assert!(ran.err.contains("`why-installed import`"), "{}", ran.err);
    }

    // Random small histories, checked against a model that shares no code with
    // `why`: it is written from the description of the command.

    struct Dice(u64);

    impl Dice {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 >> 32)
                .unwrap()
                .checked_rem(limit)
                .unwrap()
        }

        fn pick<T: Clone>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())].clone()
        }

        /// `None` once in `one_in`.
        fn maybe<T: Clone>(&mut self, one_in: usize, from: &[T]) -> Option<T> {
            (self.below(one_in) != 0).then(|| self.pick(from))
        }
    }

    /// How many histories are tried: enough to meet the cases, and few, to keep
    /// the tests quick.
    const ROUNDS: u64 = 45;
    const LOG_ROUNDS: u64 = 25;
    /// Names that no computer has installed.
    const NAMES: &[&str] = &["zz-alpha", "zz-beta", "zz-gamma", "zz-delta"];
    const ARCHES: &[&str] = &["amd64", "i386"];
    const COMMANDS: &[&str] = &[
        "apt install one",
        "apt install two -y",
        "apt-get install 'three'",
        "apt install a\u{1b}[2Jb\nc",
    ];
    const FOLDERS: &[&str] = &["/home/sam/web", "/home/kim/lab", "/srv/x\ty"];
    const NOTES: &[&str] = &["for the lab", "say \"hi\"\nnow", "caf\u{e9} \u{1f600}"];
    /// 2026-03-14 00:00:00 UTC.
    const DAY: i64 = 1_773_446_400;

    /// A few minutes after ten, on that day.
    fn minute(number: usize) -> i64 {
        let after_ten = i64::try_from(number).unwrap().saturating_mul(60);
        DAY.saturating_add(36_000).saturating_add(after_ten)
    }

    /// The time of day of a time on that day, in UTC.
    fn clock(time: i64) -> String {
        let seconds = time.saturating_sub(DAY);
        assert!((0..86_400).contains(&seconds));
        format!(
            "2026-03-14 {:02}:{:02}",
            seconds.div_euclid(3_600),
            seconds / 60 % 60
        )
    }

    /// Control characters written out.
    fn written(text: &str) -> String {
        text.chars()
            .map(|c| match c {
                '\n' => "\\n".to_string(),
                '\t' => "\\t".to_string(),
                '\r' => "\\r".to_string(),
                c if u32::from(c) < 32 || (127..160).contains(&u32::from(c)) => {
                    format!("\\u{{{:x}}}", u32::from(c))
                }
                c => c.to_string(),
            })
            .collect()
    }

    /// The rows in the order they are saved, which is the order of their ids.
    fn history(dice: &mut Dice) -> Vec<Install> {
        let mut rows: Vec<Install> = Vec::new();
        let mut runs: Vec<(i64, Option<&str>)> = Vec::new();
        for _ in 0..dice.below(7) {
            // Few times, so that runs often share one.
            let wall = minute(dice.below(4));
            let command = dice.maybe(6, COMMANDS);
            if runs.contains(&(wall, command)) {
                continue;
            }
            runs.push((wall, command));
            let off: i64 = dice.pick(&[-3_600, 0, 0, 0, 3_600]);
            let time = (dice.below(5) != 0).then_some(wall.saturating_sub(off));
            let folder = dice.maybe(3, FOLDERS).map(str::to_string);
            let uid = dice.maybe(4, &[0, 1000, 1001]);
            let failed = dice.maybe(3, &[true, false, false]);
            let mut taken = Vec::new();
            for _ in 0..=dice.below(4) {
                let package = dice.pick(NAMES);
                let arch = dice.pick(ARCHES);
                if taken.contains(&(package, arch)) {
                    continue;
                }
                taken.push((package, arch));
                rows.push(Install {
                    package: package.to_string(),
                    arch: Some(arch.to_string()),
                    version: Some("1.0".to_string()),
                    time,
                    local_time: Some(format!("{}:30", clock(wall))),
                    utc_offset: None,
                    command: command.map(str::to_string),
                    folder: folder.clone(),
                    uid,
                    automatic: dice.maybe(8, &[true, false]),
                    failed,
                    source: Source::AptLog,
                });
            }
        }
        for &package in NAMES {
            if dice.below(3) != 0 {
                continue;
            }
            let wall = minute(dice.below(4));
            let row = Install {
                package: package.to_string(),
                arch: None,
                version: None,
                time: (dice.below(3) != 0).then_some(wall),
                local_time: None,
                utc_offset: None,
                command: dice.maybe(8, COMMANDS).map(str::to_string),
                folder: None,
                uid: None,
                automatic: None,
                failed: None,
                source: Source::ShellHistory,
            };
            // Anywhere among the others.
            let at = dice.below(rows.len().saturating_add(1));
            rows.insert(at, row);
        }
        rows
    }

    /// What a row is ordered by: its time, or apt's text read as UTC.
    fn when(row: &Install) -> Option<i64> {
        row.time.or_else(|| {
            let local = row.local_time.as_deref()?;
            let part = |at: std::ops::Range<usize>| local.get(at).unwrap().parse::<i64>().unwrap();
            let seconds = [(11..13, 3_600), (14..16, 60), (17..19, 1)];
            Some(seconds.into_iter().fold(DAY, |sum, (at, each)| {
                sum.saturating_add(part(at).saturating_mul(each))
            }))
        })
    }

    fn time_shown(row: &Install) -> String {
        match row.source {
            Source::AptLog => row.local_time.as_deref().map_or_else(
                || "unknown".to_string(),
                |local| local.chars().take(16).collect(),
            ),
            Source::ShellHistory => row.time.map_or_else(|| "unknown".to_string(), clock),
        }
    }

    fn known(fact: Option<&str>) -> String {
        fact.map_or_else(|| "unknown".to_string(), written)
    }

    fn run_of(row: &Install) -> (bool, Option<String>, Option<i64>, Option<String>) {
        (
            row.source == Source::AptLog,
            row.local_time.clone(),
            row.time,
            row.command.clone(),
        )
    }

    /// The answer for a package that is not installed: code, output, errors.
    fn expected_answer(rows: &[Install], note: Option<&str>, asked: &str) -> (u8, String, String) {
        let (name, arch) = match asked.split_once(':') {
            Some((name, "all")) => (name, None),
            Some((name, arch)) => (name, Some(arch)),
            None => (asked, None),
        };
        let mine: Vec<(usize, &Install)> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.package == name)
            .collect();
        let logged = mine.iter().any(|(_, row)| row.source == Source::AptLog);
        let mut counted: Vec<(usize, &Install)> = mine
            .into_iter()
            .filter(|(_, row)| !logged || row.source == Source::AptLog)
            .filter(|(_, row)| arch.is_none() || row.arch.is_none() || row.arch.as_deref() == arch)
            .collect();
        // The latest first, undated last, the one saved last first.
        counted.sort_by_key(|&(id, row)| {
            (
                when(row).is_none(),
                std::cmp::Reverse(when(row)),
                std::cmp::Reverse(id),
            )
        });
        let mut runs = Vec::new();
        for (_, row) in &counted {
            if !runs.contains(&run_of(row)) {
                runs.push(run_of(row));
            }
        }
        let note = note.map(|note| format!("  note:    {}\n", written(note)));
        let Some(latest) = runs.first() else {
            let first = format!("{} is not installed and has no record.\n", written(asked));
            return match note {
                Some(note) => (0, first + &note, String::new()),
                None => (1, String::new(), first),
            };
        };
        let in_it: Vec<&Install> = counted
            .iter()
            .map(|&(_, row)| row)
            .filter(|row| run_of(row) == *latest)
            .collect();
        let came_along = in_it.iter().all(|row| row.automatic == Some(true));
        let row = in_it[0];
        let mut out = vec![format!(
            "{}: installed {}\n",
            written(asked),
            time_shown(row)
        )];
        let label = if came_along {
            "came along with:"
        } else {
            "command:"
        };
        out.push(format!("  {label} {}\n", known(row.command.as_deref())));
        out.push(format!("  folder:  {}\n", known(row.folder.as_deref())));
        out.push(
            match row.source {
                Source::AptLog => "  source:  apt log\n",
                Source::ShellHistory => "  source:  bash history\n",
            }
            .to_string(),
        );
        if in_it.iter().any(|row| row.failed == Some(true)) {
            out.push(
                "  apt logged an error in that run, so it or another package may not have been \
                 fully installed.\n"
                    .to_string(),
            );
        }
        out.extend(note);
        match runs.len().saturating_sub(1) {
            0 => {}
            1 => out.push("  1 earlier install\n".to_string()),
            earlier => out.push(format!("  {earlier} earlier installs\n")),
        }
        out.push("  It is not installed now.\n".to_string());
        (0, out.concat(), String::new())
    }

    fn expected_diary(rows: &[Install], notes: &BTreeMap<String, String>) -> String {
        let logged: Vec<&str> = rows
            .iter()
            .filter(|row| row.source == Source::AptLog)
            .map(|row| row.package.as_str())
            .collect();
        let mut ordered: Vec<(usize, &Install)> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.source == Source::AptLog || !logged.contains(&row.package.as_str())
            })
            .collect();
        ordered.sort_by_key(|&(id, row)| (when(row).is_none(), when(row), id));
        let mut runs = Vec::new();
        for (_, row) in &ordered {
            if !runs.contains(&run_of(row)) {
                runs.push(run_of(row));
            }
        }
        let mut out = Vec::new();
        for run in runs {
            let in_it: Vec<&Install> = ordered
                .iter()
                .map(|&(_, row)| row)
                .filter(|row| run_of(row) == run)
                .collect();
            let error = if in_it.iter().any(|row| row.failed == Some(true)) {
                " | error"
            } else {
                ""
            };
            out.push(format!(
                "{} | {} | folder {}{error}\n",
                time_shown(in_it[0]),
                known(in_it[0].command.as_deref()),
                known(in_it[0].folder.as_deref()),
            ));
            let mut names: Vec<&str> = Vec::new();
            for row in &in_it {
                if !names.contains(&row.package.as_str()) {
                    names.push(&row.package);
                }
            }
            let came = |name: &str| {
                in_it
                    .iter()
                    .filter(|row| row.package == name)
                    .all(|row| row.automatic == Some(true))
            };
            for (label, wanted) in [("", false), ("came along: ", true)] {
                let listed: Vec<String> = names
                    .iter()
                    .filter(|name| came(name) == wanted)
                    .map(|&name| match notes.get(name) {
                        Some(note) => format!("{name} ({})", written(note)),
                        None => name.to_string(),
                    })
                    .collect();
                if !listed.is_empty() {
                    out.push(format!("  {label}{}\n", listed.join(" ")));
                }
            }
        }
        out.concat()
    }

    /// What `why` shows for a package that is not installed: code, output,
    /// errors. It does not start `dpkg-query`, which would take most of the
    /// time, so each history also sends one question through the whole command.
    fn answered(store: &Store, asked: &str) -> (u8, String, String) {
        let (name, arch) = match asked.split_once(':') {
            Some((name, arch)) => (name, Some(arch)),
            None => (asked, None),
        };
        let history = store
            .history(name)
            .unwrap()
            .into_iter()
            .map(|install| super::dated(store, install).unwrap())
            .collect();
        let rows = counted(history, arch);
        let note = store.note(name).unwrap();
        let text = render(&Answer {
            note: note.as_deref(),
            installed: false,
            ..answer(asked, &rows)
        });
        if rows.is_empty() && note.is_none() {
            (1, String::new(), text)
        } else {
            (0, text, String::new())
        }
    }

    /// Asks about every name, with every suffix, and one of these through the
    /// whole command.
    fn agrees_on_every_package(
        machine: &Machine,
        dice: &mut Dice,
        rows: &[Install],
        notes: &BTreeMap<String, String>,
        history: &str,
    ) {
        const SUFFIXES: &[&str] = &["", ":amd64", ":i386", ":all"];
        let store = machine.store();
        for &name in NAMES {
            for suffix in SUFFIXES {
                let asked = format!("{name}{suffix}");
                let note = notes.get(name).map(String::as_str);
                assert_eq!(
                    answered(&store, &asked),
                    expected_answer(rows, note, &asked),
                    "{history}, {asked}: {rows:#?}"
                );
            }
        }
        let name = dice.pick(NAMES);
        let asked = format!("{name}{}", dice.pick(SUFFIXES));
        let note = notes.get(name).map(String::as_str);
        let ran = machine.asked(&asked);
        assert_eq!(
            (ran.code, ran.out, ran.err),
            expected_answer(rows, note, &asked),
            "{history}, {asked}: {rows:#?}"
        );
    }

    #[test]
    fn agrees_with_a_model_of_random_histories() {
        for seed in 1..=ROUNDS {
            let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let rows = history(&mut dice);
            // No logs, so that only the saved rows count.
            let machine = Machine::new("");
            machine.store().save(&rows).unwrap();
            let mut notes = BTreeMap::new();
            for &name in NAMES {
                if dice.below(3) == 0 {
                    let note = dice.pick(NOTES);
                    machine.store().set_note(name, note).unwrap();
                    notes.insert(name.to_string(), note.to_string());
                }
            }
            let ran = machine.ran(None, None, false, b"");
            assert_eq!(ran.code, 0, "seed {seed}: {}", ran.err);
            assert_eq!(
                ran.out,
                expected_diary(&rows, &notes),
                "seed {seed}: {rows:#?}"
            );
            agrees_on_every_package(&machine, &mut dice, &rows, &notes, &format!("seed {seed}"));
        }
    }

    /// The same through apt's log and the hook's, where every run has a time of
    /// its own, so that each has one right folder.
    #[test]
    fn never_shows_the_facts_of_another_run() {
        for seed in 1..=LOG_ROUNDS {
            let mut dice = Dice(seed.wrapping_mul(0xd1b5_4a32_d192_ed03) | 1);
            let (mut apt, mut hooks) = (String::new(), Vec::new());
            let mut rows = Vec::new();
            for hour in 0..dice.below(9) {
                let wall = DAY + 3_600 * i64::try_from(hour).unwrap() + 600;
                let command = dice.pick(&["apt install one", "apt install two -y"]);
                let uid: u32 = dice.pick(&[1000, 1001]);
                // Sometimes the hook did not run.
                let folder = dice.maybe(3, &["/home/sam/web", "/home/kim/lab", "/opt/z"]);
                let start = format!("{}:00", clock(wall));
                if let Some(folder) = folder {
                    let line = hook::HookLine {
                        time: wall - 1,
                        offset: Some(0),
                        uid,
                        // Where apt's entry below starts.
                        position: u64::try_from(apt.len()).ok(),
                        folder: folder.as_bytes().to_vec(),
                        command: command.as_bytes().to_vec(),
                    };
                    hooks.extend(line.encode());
                }
                let mut list = Vec::new();
                let mut taken = Vec::new();
                for _ in 0..=dice.below(4) {
                    let package = dice.pick(NAMES);
                    let arch = dice.pick(ARCHES);
                    if taken.contains(&(package, arch)) {
                        continue;
                    }
                    taken.push((package, arch));
                    let automatic = dice.below(2) == 0;
                    let mark = if automatic { ", automatic" } else { "" };
                    list.push(format!("{package}:{arch} (1.0{mark})"));
                    rows.push(Install {
                        package: package.to_string(),
                        arch: Some(arch.to_string()),
                        version: Some("1.0".to_string()),
                        time: Some(wall),
                        local_time: Some(start.clone()),
                        utc_offset: None,
                        command: Some(command.to_string()),
                        folder: folder.map(str::to_string),
                        uid: Some(uid),
                        automatic: Some(automatic),
                        failed: Some(false),
                        source: Source::AptLog,
                    });
                }
                apt.extend([format!(
                    "\nStart-Date: {}\nCommandline: {command}\nRequested-By: x ({uid})\n\
                     Install: {}\nEnd-Date: {}\n",
                    start.replacen(' ', "  ", 1),
                    list.join(", "),
                    start.replacen(' ', "  ", 1),
                )]);
            }
            let machine = Machine::new(&apt);
            std::fs::write(&machine.paths.hook_log, &hooks).unwrap();
            // Twice: a second reading of the same logs changes nothing.
            for pass in 0..2 {
                let ran = machine.ran(None, None, false, b"");
                if rows.is_empty() {
                    assert_eq!(ran.out, "", "seed {seed}");
                } else {
                    assert_eq!(
                        ran.out,
                        expected_diary(&rows, &BTreeMap::new()),
                        "seed {seed}, pass {pass}: {apt}"
                    );
                }
                let history = format!("seed {seed}, pass {pass}: {apt}");
                agrees_on_every_package(&machine, &mut dice, &rows, &BTreeMap::new(), &history);
            }
        }
    }

    /// Two runs of one command in one second, which installed what is listed.
    /// Each has a hook line from its folder, if it is given one.
    fn runs_of_one_second(installs: [&str; 2], folders: [Option<&str>; 2]) -> Machine {
        let wall = DAY + 600;
        let start = format!("{}:00", clock(wall)).replacen(' ', "  ", 1);
        let (mut apt, mut hooks) = (String::new(), Vec::new());
        for (installed, folder) in installs.into_iter().zip(folders) {
            if let Some(folder) = folder {
                let line = hook::HookLine {
                    time: wall,
                    offset: Some(0),
                    uid: 1000,
                    position: u64::try_from(apt.len()).ok(),
                    folder: folder.as_bytes().to_vec(),
                    command: b"apt install ./p.deb".to_vec(),
                };
                hooks.extend(line.encode());
            }
            apt.extend([format!(
                "\nStart-Date: {start}\nCommandline: apt install ./p.deb\n\
                 Requested-By: sam (1000)\nInstall: {installed}\n\
                 End-Date: {start}\n"
            )]);
        }
        let machine = Machine::new(&apt);
        std::fs::write(&machine.paths.hook_log, &hooks).unwrap();
        machine
    }

    /// The diary of two such runs, which installed `one` and `two`.
    fn diary_of_one_second(folders: [Option<&str>; 2]) -> String {
        let machine = runs_of_one_second(["one:amd64 (1.0)", "two:amd64 (1.0)"], folders);
        let ran = machine.ran(None, None, false, b"");
        assert_eq!((ran.code, ran.err.as_str()), (0, ""));
        ran.out
    }

    /// Each run brought the same package along, for an architecture of its own.
    #[test]
    fn keeps_runs_from_two_folders_apart_for_one_package() {
        const WEB: Option<&str> = Some("/home/sam/web");
        const API: Option<&str> = Some("/home/sam/api");
        let shown = clock(DAY + 600);
        let installs = [
            "libexample:amd64 (2.0, automatic)",
            "libexample:i386 (2.0, automatic)",
        ];
        for folders in [[WEB, API], [WEB, None], [None, API]] {
            let ran = runs_of_one_second(installs, folders).asked("libexample");
            assert_eq!(
                ran.out,
                format!(
                    "libexample: installed {shown}\n\
                     \x20 came along with: apt install ./p.deb\n\
                     \x20 folder:  {}\n\
                     \x20 source:  apt log\n\
                     \x20 1 earlier install\n\
                     \x20 It is not installed now.\n",
                    folders[1].unwrap_or("unknown")
                )
            );
        }
    }

    /// One block over both would show a package under a folder that it was not
    /// installed from.
    #[test]
    fn diary_keeps_runs_from_two_folders_apart() {
        let shown = clock(DAY + 600);
        for (folders, second) in [
            (
                [Some("/home/sam/web"), Some("/home/sam/api")],
                "/home/sam/api",
            ),
            ([Some("/home/sam/web"), None], "unknown"),
        ] {
            assert_eq!(
                diary_of_one_second(folders),
                format!(
                    "{shown} | apt install ./p.deb | folder /home/sam/web\n  one\n\
                     {shown} | apt install ./p.deb | folder {second}\n  two\n"
                )
            );
        }
        let other_way = diary_of_one_second([None, Some("/home/sam/api")]);
        assert_eq!(
            other_way,
            format!(
                "{shown} | apt install ./p.deb | folder unknown\n  one\n\
                 {shown} | apt install ./p.deb | folder /home/sam/api\n  two\n"
            )
        );
    }

    /// A person who types `line` only after `meanwhile` has run, which stands
    /// for whatever else happens while the question waits.
    struct Slow<F: FnMut()> {
        meanwhile: Option<F>,
        line: &'static [u8],
    }

    impl<F: FnMut()> std::io::Read for Slow<F> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let read = std::io::BufRead::fill_buf(self)?.read(buf)?;
            std::io::BufRead::consume(self, read);
            Ok(read)
        }
    }

    impl<F: FnMut()> std::io::BufRead for Slow<F> {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            if let Some(mut meanwhile) = self.meanwhile.take() {
                meanwhile();
            }
            Ok(self.line)
        }

        fn consume(&mut self, amount: usize) {
            self.line = &self.line[amount..];
        }
    }

    /// The exit code of `why terraform` for a person who types `line` after
    /// `meanwhile`.
    fn answered_slowly(machine: &Machine, line: &'static [u8], meanwhile: impl FnMut()) -> u8 {
        let mut input = Slow {
            meanwhile: Some(meanwhile),
            line,
        };
        let person = Person {
            input: &mut input,
            at_terminal: true,
            waiting: &mut |_| Vec::new(),
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &machine.paths,
            Some("terraform"),
            None,
            person,
            &mut out,
            &mut err,
        )
        .unwrap();
        assert!(String::from_utf8(out).unwrap().ends_with(PROMPT));
        code
    }

    #[test]
    fn keeps_a_note_written_while_the_question_waited() {
        // One with a record, and one without whose answer exits 1.
        for package in ["terraform", "dpkg"] {
            let machine = Machine::new(LOG);
            let mut input = Slow {
                meanwhile: Some(|| {
                    let ran = machine.ran(Some(package), Some("from other"), false, b"");
                    assert_eq!(ran.code, 0, "{}", ran.err);
                }),
                line: b"from the prompt\n",
            };
            let person = Person {
                input: &mut input,
                at_terminal: true,
                waiting: &mut |_| Vec::new(),
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(
                &machine.paths,
                Some(package),
                None,
                person,
                &mut out,
                &mut err,
            );
            assert_eq!(code.unwrap(), 0);
            let out = String::from_utf8(out).unwrap();
            let said = format!(
                "{PROMPT}Another note was written in the meantime, so yours was not \
                 saved. The one there now:\n  note:    from other\n"
            );
            assert!(out.ends_with(&said), "{out}");
            assert_eq!(machine.note(package).as_deref(), Some("from other"));
        }
    }

    #[test]
    fn holds_no_lock_while_the_question_waits() {
        let machine = Machine::new(LOG);
        let path = machine.paths.database.clone();
        let code = answered_slowly(&machine, b"for the lab\n", || {
            // Another copy gets the write lock at once, not after a wait.
            let other = rusqlite::Connection::open(&path).unwrap();
            other
                .execute_batch(
                    "BEGIN EXCLUSIVE;
                     INSERT INTO notes (package, text, written) VALUES ('hello', 'hi', 0);
                     COMMIT;",
                )
                .unwrap();
        });
        assert_eq!(code, 0);
        assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
        assert_eq!(machine.note("hello").as_deref(), Some("hi"));
    }

    /// An import holds the write lock for a moment.
    #[test]
    fn keeps_a_note_typed_while_another_copy_writes() {
        let machine = Machine::new(LOG);
        let path = machine.paths.database.clone();
        let mut writer = None;
        let code = answered_slowly(&machine, b"for the lab\n", || {
            let other = rusqlite::Connection::open(&path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            writer = Some(std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(700));
                other.execute_batch("COMMIT").unwrap();
            }));
        });
        writer.unwrap().join().unwrap();
        assert_eq!(code, 0);
        assert_eq!(machine.note("terraform").as_deref(), Some("for the lab"));
    }

    /// A terminal hands over at most 4095 bytes of one line and drops the rest
    /// without a word, while it still shows all of them. So a line that long may
    /// have been cut, and saving it silently loses the end of the note.
    #[test]
    fn does_not_save_a_note_the_terminal_may_have_cut_without_saying() {
        let machine = Machine::new(LOG);
        let mut line = vec![b'y'; 4_095];
        line.push(b'\n');
        let ran = machine.ran(Some("terraform"), None, true, &line);
        assert!(
            machine.note("terraform").is_none() || !ran.err.is_empty(),
            "saved without a word, exit {}",
            ran.code
        );
    }

    /// Rows are of one run only if time text, time and command all agree.
    #[test]
    fn tells_runs_apart_by_time_text_time_and_command() {
        let mut first = terraform();
        first.install.time = Some(100);
        let mut other_text = first.clone();
        other_text.install.local_time = Some("2026-03-14 10:21:30".to_string());
        let mut other_time = first.clone();
        other_time.install.time = Some(200);
        let mut other_command = first.clone();
        other_command.install.command = Some("apt install terraform -y".to_string());
        for mut second in [other_text, other_time, other_command] {
            second.install.arch = Some("i386".to_string());
            let rows = vec![first.clone(), second];
            assert_eq!(counted(rows.clone(), None).len(), 2, "{rows:#?}");
            let shown = render_diary(&rows, &BTreeMap::new());
            let blocks = shown.lines().filter(|line| line.contains(" | ")).count();
            assert_eq!(blocks, 2, "{shown}");
        }
    }

    #[test]
    fn keeps_a_note_on_the_name_when_asked_with_an_architecture() {
        let machine = Machine::new(LOG);
        let ran = machine.ran(Some("hello:amd64"), None, true, b"greetings\n");
        assert_eq!(ran.code, 0, "{}", ran.err);
        assert_eq!(machine.note("hello").as_deref(), Some("greetings"));
        assert_eq!(machine.note("hello:amd64"), None);
        for name in ["hello", "hello:amd64", "hello:all"] {
            let ran = machine.ran(Some(name), None, true, b"typed\n");
            assert!(ran.out.contains("  note:    greetings\n"), "{}", ran.out);
            assert!(!ran.out.contains(PROMPT), "{}", ran.out);
        }
    }

    #[test]
    fn escapes_a_package_name_in_the_diary() {
        let rows = [row(
            "bad\u{1b}[2J\rname",
            "2026-03-14 10:20",
            "apt install it",
        )];
        let shown = render_diary(&rows, &BTreeMap::new());
        assert!(shown.ends_with("\n  bad\\u{1b}[2J\\rname\n"), "{shown}");
    }
}
