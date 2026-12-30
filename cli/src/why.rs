//! Answers why a package is installed, and lists every install.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};

use crate::Failure;
use crate::error::Error;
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

/// The rows of one package that count, in the order given. Its row from bash
/// history does not if apt's logs have one. With an architecture other than
/// `all`, only its rows and those of an unknown one do. One run that installed
/// for two architectures is one install.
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
        );
        let place = *runs.entry(run).or_insert(kept.len());
        match kept.get_mut(place) {
            Some(Dated { install, .. }) => {
                install.automatic = both_automatic(install.automatic, row.install.automatic);
                install.folder = install.folder.take().or(row.install.folder);
            }
            None => kept.push(row),
        }
    }
    kept
}

/// The text with its control characters written out, so that nothing in a log
/// can send codes to the terminal or fake another line.
fn clean(text: &str) -> String {
    let mut clean = String::new();
    for c in text.chars() {
        if c.is_control() {
            clean.extend(c.escape_default());
        } else {
            clean.push(c);
        }
    }
    clean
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
    first: &'a Dated,
    folder: Option<&'a str>,
    /// Where each name is in `packages`.
    places: BTreeMap<&'a str, usize>,
    /// Each name once, and whether it was automatic.
    packages: Vec<(&'a str, Option<bool>)>,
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
        );
        let place = *runs.entry(run).or_insert(blocks.len());
        if place == blocks.len() {
            blocks.push(Block {
                first: row,
                folder: None,
                places: BTreeMap::new(),
                packages: Vec::new(),
            });
        }
        let Some(block) = blocks.get_mut(place) else {
            continue;
        };
        block.folder = block.folder.or(install.folder.as_deref());
        let place = *block.places.entry(name).or_insert(block.packages.len());
        match block.packages.get_mut(place) {
            Some((_, automatic)) => *automatic = both_automatic(*automatic, install.automatic),
            None => block.packages.push((name, install.automatic)),
        }
    }

    let mut lines = Vec::new();
    for block in blocks {
        lines.push(format!(
            "{} | {} | folder {}",
            or_unknown(block.first.shown.as_deref()),
            or_unknown(block.first.install.command.as_deref()),
            or_unknown(block.folder),
        ));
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
fn dated(store: &Store, install: Install) -> Result<Dated, Error> {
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
/// cannot be written.
pub fn run(
    paths: &Paths,
    package: Option<&str>,
    note: Option<&str>,
    person: Person,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    let mut store = Store::open(&paths.database)?;
    let report = import::refresh(&mut store, paths)?;
    for warning in &report.warnings {
        writeln!(err, "why-installed: warning: {warning}")?;
    }
    match package {
        Some(package) => one(&mut store, package, note, person, report.skipped, out, err),
        None => diary(&store, report.skipped, out, err),
    }
}

/// Answers for the package asked for, as `name` or `name:arch`.
fn one(
    store: &mut Store,
    asked: &str,
    note: Option<&str>,
    person: Person,
    skipped: usize,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8, Failure> {
    let Person { input, at_terminal } = person;
    let (name, arch) = match asked.split_once(':') {
        Some((name, arch)) => (name, Some(arch).filter(|&arch| arch != "all")),
        None => (asked, None),
    };
    let history = store
        .history(name)?
        .into_iter()
        .map(|install| dated(store, install))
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
    if at_terminal
        && known
        && text.is_none()
        && let Some(new) = ask(input, out)?
    {
        store.set_note(name, &new)?;
        code = 0;
    }
    Ok(code)
}

/// Asks for a note and reads one line. `None` if nothing was typed, or input
/// ended before the line did.
fn ask(input: &mut dyn BufRead, out: &mut dyn Write) -> Result<Option<String>, Failure> {
    write!(out, "No note yet. Why did you install it? > ")?;
    out.flush()?;
    let mut line = String::new();
    input.read_line(&mut line).map_err(|cause| Error::Usage {
        command: "why-installed why".to_string(),
        cause: format!("the note was not saved, as it could not be read: {cause}").into(),
    })?;
    if !line.ends_with('\n') {
        // So that the shell's prompt starts on a line of its own.
        writeln!(out)?;
        return Ok(None);
    }
    let note = line.trim();
    Ok((!note.is_empty()).then(|| note.to_string()))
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
    use std::collections::BTreeMap;

    use super::{Answer, Dated, Person, counted, render, render_diary, run};
    use crate::import::Paths;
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
        second.install.folder = Some("/home/sam/web".to_string());
        let rows = counted(vec![first.clone(), second.clone()], None);
        assert_eq!(rows.len(), 1);
        // The command named one of them, so it did not merely come along.
        assert_eq!(rows[0].install.automatic, Some(false));
        assert_eq!(rows[0].install.folder.as_deref(), Some("/home/sam/web"));
        second.install.automatic = None;
        let rows = counted(vec![first.clone(), second.clone()], None);
        assert_eq!(rows[0].install.automatic, None);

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
            };
            Machine { scratch, paths }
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
        let ran = machine.ran(Some("terraform"), None, true, b"caf\xff\n");
        assert_eq!(ran.code, 2);
        assert!(ran.err.contains("not saved"), "{}", ran.err);
        assert_eq!(machine.note("terraform"), None);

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

    #[test]
    fn says_when_nothing_is_recorded() {
        let ran = Machine::new("").ran(None, None, false, b"");
        assert_eq!((ran.code, ran.out.as_str()), (0, ""));
        assert!(ran.err.contains("`why-installed import`"), "{}", ran.err);
    }
}
