//! Gives apt's entries the folders the hook saw, and saves what was installed.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hook::HookLine;

use crate::apt_log::{self, Entry};
use crate::error::Error;
use crate::store::{Install, Source, Store};
use crate::{shell_history, system};

/// Where the sources and the database are.
pub struct Paths {
    /// The folder of apt's history logs.
    pub apt_logs: PathBuf,
    pub hook_log: PathBuf,
    /// Empty if there is no home folder to find it in.
    pub bash_history: PathBuf,
    pub database: PathBuf,
}

/// What an import did.
#[derive(Debug)]
pub struct Report {
    pub added: usize,
    /// How many damaged entries and lines were left out.
    pub skipped: usize,
    pub warnings: Vec<String>,
}

/// The oldest hook line, in seconds before apt's entry, that can be its own.
const MAX_AGE: i64 = 3600;

/// How long a command in apt's log must be to have perhaps been cut short.
const CUT_AT: usize = 100;

/// One entry's time, read in two ways.
#[derive(Debug, Clone, Copy)]
pub struct Clocks {
    /// Apt's text read as if it were UTC.
    pub wall: Option<i64>,
    /// Apt's text read in the computer's zone.
    pub local: Option<i64>,
}

/// What the hook's log tells about an entry.
#[derive(Debug, PartialEq)]
pub struct Matched {
    pub folder: Option<String>,
    /// When it was installed: exact if a line with an offset matched, and
    /// otherwise apt's text read in the computer's zone.
    pub time: Option<i64>,
    /// The offset from UTC that made `time` exact, if a line gave one.
    pub utc_offset: Option<i32>,
}

/// What the hook's log tells about each entry, in the order of the entries. A
/// hook line is used for one entry at most, and the earlier entry comes first.
#[must_use]
pub fn match_folders(entries: &[(Clocks, Entry)], hooks: &[HookLine]) -> Vec<Matched> {
    let mut oldest_first: Vec<usize> = (0..entries.len()).collect();
    oldest_first.sort_by_key(|&index| entries.get(index).map(|(clocks, _)| clocks.wall));
    let mut used = BTreeSet::new();
    let mut matched: Vec<Matched> = entries
        .iter()
        .map(|(clocks, _)| Matched {
            folder: None,
            time: clocks.local,
            utc_offset: None,
        })
        .collect();
    for index in oldest_first {
        let (Some((clocks, entry)), Some(found)) = (entries.get(index), matched.get_mut(index))
        else {
            continue;
        };
        // Only the latest line can be this run's: apt runs one install at a
        // time, so an older one belongs to another run. Of two equally old
        // ones, the one written last is taken.
        let latest = hooks
            .iter()
            .enumerate()
            .filter_map(|(number, line)| Some((age(*clocks, line)?, number, line)))
            .filter(|&(age, ..)| age >= 0)
            .rev()
            .min_by_key(|&(age, ..)| age);
        let Some((age, number, line)) = latest else {
            continue;
        };
        if age > MAX_AGE || !belongs(line, entry) || !used.insert(number) {
            continue;
        }
        if !line.folder.is_empty() {
            found.folder = Some(String::from_utf8_lossy(&line.folder).into_owned());
        }
        if let (Some(wall), Some(offset)) = (clocks.wall, line.offset)
            && let Some(exact) = wall.checked_sub(i64::from(offset))
        {
            found.time = Some(exact);
            found.utc_offset = Some(offset);
        }
    }
    matched
}

/// The seconds from a hook line to apt's entry. A line with an offset says what
/// the clock showed where it was written, which is compared with what apt wrote.
/// Without one, the entry's time is taken in the computer's zone.
fn age(clocks: Clocks, line: &HookLine) -> Option<i64> {
    match line.offset {
        Some(offset) => {
            let shown = line.time.saturating_add(i64::from(offset));
            clocks.wall.map(|wall| wall.saturating_sub(shown))
        }
        None => clocks.local.map(|local| local.saturating_sub(line.time)),
    }
}

/// Whether the hook line has the user and the command of the entry.
fn belongs(line: &HookLine, entry: &Entry) -> bool {
    let Some(logged) = &entry.command else {
        return false;
    };
    // Apt names no user for root, and the hook writes 0 for it.
    if line.uid != entry.uid.unwrap_or(0) {
        return false;
    }
    let typed = bare(&String::from_utf8_lossy(&line.command));
    let shown = bare(logged);
    if typed == shown {
        return true;
    }
    // Apt may have cut in the middle of a character.
    let start = shown.strip_suffix('\u{fffd}').unwrap_or(&shown);
    logged.len() >= CUT_AT && typed.starts_with(start)
}

/// A command without quotes and line breaks, which apt leaves out of its log.
fn bare(command: &str) -> String {
    command.replace(['"', '\'', '\r', '\n'], "")
}

/// Saves what apt's logs and the hook's log say.
///
/// # Errors
///
/// If the database fails. A source that cannot be read is a warning.
pub fn refresh(store: &mut Store, paths: &Paths) -> Result<Report, Error> {
    let mut report = Report {
        added: 0,
        skipped: 0,
        warnings: Vec::new(),
    };
    let entries = apt_entries(&paths.apt_logs, &mut report);
    let hooks = hook_lines(&paths.hook_log, &mut report);

    let mut timed = Vec::new();
    for entry in entries {
        let clocks = Clocks {
            wall: store.read_as_utc(&entry.start_local)?,
            local: store.to_epoch(&entry.start_local)?,
        };
        timed.push((clocks, entry));
    }
    let matched = match_folders(&timed, &hooks);
    let installs: Vec<Install> = timed
        .iter()
        .zip(matched)
        .flat_map(|((_, entry), matched)| logged(entry, &matched))
        .collect();
    report.added = store.save(&installs)?;
    Ok(report)
}

/// As [`refresh`], and then what bash history says about the installed packages
/// that apt's logs do not explain.
///
/// # Errors
///
/// If the database fails. A source that cannot be read is a warning.
pub fn import_all(
    store: &mut Store,
    paths: &Paths,
    installed: &BTreeSet<String>,
) -> Result<Report, Error> {
    let mut report = refresh(store, paths)?;
    if paths.bash_history.as_os_str().is_empty() {
        report
            .warnings
            .push("HOME is not set to a full path, so bash history was not read".to_string());
        return Ok(report);
    }
    let text = match fs::read(&paths.bash_history) {
        Ok(text) => text,
        Err(cause) => {
            report.warnings.push(format!(
                "cannot read {}, so bash history was not read: {cause}",
                paths.bash_history.display()
            ));
            return Ok(report);
        }
    };
    let explained = store.logged_packages()?;
    let mut installs = Vec::new();
    for typed in shell_history::parse(&text) {
        for package in typed.packages {
            if installed.contains(&package) && !explained.contains(&package) {
                installs.push(Install {
                    package,
                    arch: None,
                    version: None,
                    time: typed.time,
                    local_time: None,
                    utc_offset: None,
                    command: Some(typed.command.clone()),
                    folder: None,
                    uid: None,
                    automatic: None,
                    source: Source::ShellHistory,
                });
            }
        }
    }
    report.added = report.added.saturating_add(store.save(&installs)?);
    Ok(report)
}

/// The rows of one apt entry.
fn logged(entry: &Entry, matched: &Matched) -> Vec<Install> {
    entry
        .installed
        .iter()
        .map(|installed| Install {
            package: installed.package.clone(),
            arch: Some(installed.arch.clone()),
            version: Some(installed.version.clone()),
            time: matched.time,
            local_time: Some(entry.start_local.clone()),
            utc_offset: matched.utc_offset,
            command: entry.command.clone(),
            folder: matched.folder.clone(),
            uid: entry.uid,
            automatic: Some(installed.automatic),
            source: Source::AptLog,
        })
        .collect()
}

/// How many rotations old a history log is, or `None` if the name is not one.
fn rotation(name: &str) -> Option<u32> {
    if name == "history.log" {
        return Some(0);
    }
    let number = name.strip_prefix("history.log.")?;
    let number = number.strip_suffix(".gz").unwrap_or(number);
    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// The history logs in a folder, the oldest first.
fn history_logs(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut logs = Vec::new();
    for file in fs::read_dir(folder)? {
        let file = file?;
        if let Some(age) = file.file_name().to_str().and_then(rotation) {
            logs.push((Reverse(age), file.path()));
        }
    }
    logs.sort();
    Ok(logs.into_iter().map(|(_, path)| path).collect())
}

/// What every readable history log says was installed.
fn apt_entries(folder: &Path, report: &mut Report) -> Vec<Entry> {
    let unread = |why: String| {
        format!(
            "{why} in {}, so nothing was read from apt's logs",
            folder.display()
        )
    };
    let logs = match history_logs(folder) {
        Ok(logs) => logs,
        Err(cause) => {
            report
                .warnings
                .push(unread(format!("cannot look for history logs ({cause})")));
            return Vec::new();
        }
    };
    if logs.is_empty() {
        report
            .warnings
            .push(unread("there is no history log".to_string()));
    }
    let mut entries = Vec::new();
    for log in logs {
        match system::read_maybe_gzip(&log) {
            Ok(text) => {
                let parsed = apt_log::parse(&text);
                report.skipped = report.skipped.saturating_add(parsed.skipped);
                entries.extend(parsed.entries);
            }
            Err(error) => report.warnings.push(error.to_string()),
        }
    }
    entries
}

/// The finished lines of the hook's log.
fn hook_lines(path: &Path, report: &mut Report) -> Vec<HookLine> {
    let text = match fs::read(path) {
        Ok(text) => text,
        Err(cause) if cause.kind() == ErrorKind::NotFound => {
            report.warnings.push(format!(
                "the hook is not installed (there is no {}), so folders will be unknown",
                path.display()
            ));
            return Vec::new();
        }
        Err(cause) => {
            report.warnings.push(format!(
                "cannot read {}, so folders will be unknown: {cause}",
                path.display()
            ));
            return Vec::new();
        }
    };
    let mut lines = Vec::new();
    // A last line without a newline is still being written.
    for line in text
        .split_inclusive(|&byte| byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
    {
        match HookLine::decode(line) {
            Ok(line) => lines.push(line),
            Err(_) => report.skipped = report.skipped.saturating_add(1),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::process::Command;

    use hook::HookLine;

    use super::{Clocks, Matched, Paths, Report, import_all, match_folders, refresh};
    use crate::apt_log::Entry;
    use crate::scratch::Scratch;
    use crate::store::{Install, Source, Store};

    fn entry(uid: Option<u32>, command: Option<&str>) -> Entry {
        Entry {
            start_local: "2026-03-14 10:20:30".to_string(),
            command: command.map(str::to_string),
            uid,
            installed: Vec::new(),
        }
    }

    /// A computer in UTC, where both readings are the same.
    fn clocks(time: i64) -> Clocks {
        Clocks {
            wall: Some(time),
            local: Some(time),
        }
    }

    /// An entry of sam's, `apt install jq`, at `time`.
    fn at(time: i64) -> (Clocks, Entry) {
        (clocks(time), entry(Some(1000), Some("apt install jq")))
    }

    fn hook(time: i64, folder: &str) -> HookLine {
        HookLine {
            time,
            offset: None,
            uid: 1000,
            folder: folder.as_bytes().to_vec(),
            command: b"apt install jq".to_vec(),
        }
    }

    fn folders(entries: &[(Clocks, Entry)], hooks: &[HookLine]) -> Vec<Option<String>> {
        match_folders(entries, hooks)
            .into_iter()
            .map(|matched| matched.folder)
            .collect()
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "it is compared with what may be unknown"
    )]
    fn some(folder: &str) -> Option<String> {
        Some(folder.to_string())
    }

    #[test]
    fn matches_the_latest_earlier_line() {
        let hooks = [hook(100, "/home/sam/old"), hook(200, "/home/sam/web")];
        assert_eq!(folders(&[at(205)], &hooks), [some("/home/sam/web")]);
        let reversed = [hook(200, "/home/sam/web"), hook(100, "/home/sam/old")];
        assert_eq!(folders(&[at(205)], &reversed), [some("/home/sam/web")]);
        // A line written in the same second is not later.
        assert_eq!(folders(&[at(200)], &hooks), [some("/home/sam/web")]);
    }

    #[test]
    fn answers_in_the_order_of_the_entries() {
        let hooks = [hook(300, "/home/sam/api"), hook(100, "/home/sam/web")];
        assert_eq!(
            folders(&[at(305), at(105)], &hooks),
            [some("/home/sam/api"), some("/home/sam/web")]
        );
    }

    #[test]
    fn uses_each_line_once() {
        let hooks = [hook(200, "/home/sam/web")];
        assert_eq!(
            folders(&[at(205), at(206)], &hooks),
            [some("/home/sam/web"), None]
        );
        // The earlier entry has the better claim, in whatever order they come.
        assert_eq!(
            folders(&[at(206), at(205)], &hooks),
            [None, some("/home/sam/web")]
        );
    }

    #[test]
    fn never_uses_a_later_line() {
        assert_eq!(folders(&[at(199)], &[hook(200, "/home/sam/web")]), [None]);
    }

    #[test]
    fn needs_the_same_user() {
        let other = HookLine {
            uid: 1001,
            ..hook(200, "/home/sam/web")
        };
        assert_eq!(folders(&[at(205)], &[other]), [None]);
    }

    #[test]
    fn needs_the_same_command() {
        let other = HookLine {
            command: b"apt install curl".to_vec(),
            ..hook(200, "/home/sam/web")
        };
        assert_eq!(folders(&[at(205)], &[other]), [None]);
    }

    #[test]
    fn never_uses_a_line_of_another_run() {
        let upgrade = HookLine {
            command: b"apt upgrade".to_vec(),
            ..hook(202, "/home/sam/web")
        };
        let hooks = [hook(200, "/home/sam/web"), upgrade];
        assert_eq!(folders(&[at(205)], &hooks), [None]);

        let hooks = [hook(200, "/home/sam/web")];
        assert_eq!(folders(&[at(3_800)], &hooks), [some("/home/sam/web")]);
        assert_eq!(folders(&[at(3_801)], &hooks), [None]);
        assert_eq!(folders(&[at(i64::MAX)], &[hook(i64::MIN, "/a")]), [None]);
    }

    #[test]
    fn matches_root_without_a_user() {
        let entries = [(clocks(205), entry(None, Some("apt install jq")))];
        let root = HookLine {
            uid: 0,
            ..hook(200, "/root")
        };
        assert_eq!(folders(&entries, &[root]), [some("/root")]);
        assert_eq!(folders(&entries, &[hook(200, "/home/sam/web")]), [None]);
    }

    #[test]
    fn gives_no_folder_without_a_command() {
        let entries = [(clocks(205), entry(Some(1000), None))];
        let empty = HookLine {
            command: Vec::new(),
            ..hook(200, "/home/sam/web")
        };
        assert_eq!(folders(&entries, &[empty]), [None]);
    }

    fn pair(logged: &str, typed: &[u8]) -> Option<String> {
        let entries = [(clocks(205), entry(Some(1000), Some(logged)))];
        let line = HookLine {
            command: typed.to_vec(),
            ..hook(200, "/home/sam/web")
        };
        folders(&entries, &[line]).remove(0)
    }

    #[test]
    fn ignores_quotes() {
        let found = some("/home/sam/web");
        assert_eq!(
            pair("apt install -o A=b c", b"apt install -o \"A=b\" c"),
            found
        );
        assert_eq!(
            pair("apt install -o A=\"b d\" c", b"apt install -o 'A=b\n d' c"),
            found
        );
    }

    #[test]
    fn accepts_a_shortened_command() {
        let long = format!("apt install {}", "a".repeat(288));
        let cut = |length: usize| long.get(..length).unwrap();
        let found = some("/home/sam/web");
        assert_eq!(pair(cut(150), long.as_bytes()), found);
        assert_eq!(pair(cut(100), long.as_bytes()), found);
        assert_eq!(pair(cut(99), long.as_bytes()), None);
        assert_eq!(pair(cut(20), long.as_bytes()), None);
        // The longer one must be the hook's.
        assert_eq!(pair(&long, cut(150).as_bytes()), None);
    }

    #[test]
    fn accepts_a_command_cut_inside_a_character() {
        let typed = format!("apt install {}é rest", "a".repeat(100));
        // Apt stopped after the first of the two bytes of `é`.
        let cut = String::from_utf8_lossy(typed.as_bytes().get(..113).unwrap()).into_owned();
        assert!(cut.ends_with('\u{fffd}'), "{cut}");
        assert_eq!(pair(&cut, typed.as_bytes()), some("/home/sam/web"));
    }

    #[test]
    fn keeps_a_folder_that_is_not_utf8_and_no_empty_one() {
        let odd = HookLine {
            folder: b"/home/sam/caf\xff".to_vec(),
            ..hook(200, "")
        };
        assert_eq!(folders(&[at(205)], &[odd]), [some("/home/sam/caf\u{fffd}")]);
        assert_eq!(folders(&[at(205)], &[hook(200, "")]), [None]);
    }

    /// A line whose offset from UTC is known.
    fn hook_in(time: i64, offset: i32, folder: &str) -> HookLine {
        HookLine {
            offset: Some(offset),
            ..hook(time, folder)
        }
    }

    fn matched(folder: Option<&str>, time: i64, utc_offset: Option<i32>) -> Matched {
        Matched {
            folder: folder.map(str::to_string),
            time: Some(time),
            utc_offset,
        }
    }

    #[test]
    fn compares_clocks_when_the_offset_is_known() {
        // Apt showed 100 000, five hours behind UTC. This computer is in UTC.
        let entries = [at(100_000)];
        let line = hook_in(118_000 - 2, -18_000, "/home/sam/web");
        assert_eq!(
            match_folders(&entries, &[line]),
            [matched(Some("/home/sam/web"), 118_000, Some(-18_000))]
        );
        // The age is the gap between the clocks: an hour and no more.
        for (before, found) in [(0, true), (3_600, true), (3_601, false), (-1, false)] {
            let line = hook_in(118_000 - before, -18_000, "/home/sam/web");
            let folder = folders(&entries, &[line]).remove(0);
            assert_eq!(folder.is_some(), found, "{before}");
        }
    }

    #[test]
    fn an_offset_of_zero_is_not_unknown() {
        // A computer five hours behind UTC reads apt's text as 18 000 later.
        let entries = [(
            Clocks {
                wall: Some(100_000),
                local: Some(118_000),
            },
            entry(Some(1000), Some("apt install jq")),
        )];
        assert_eq!(
            match_folders(&entries, &[hook_in(99_998, 0, "/home/sam/web")]),
            [matched(Some("/home/sam/web"), 100_000, Some(0))]
        );
        assert_eq!(
            match_folders(&entries, &[hook(99_998, "/home/sam/web")]),
            [matched(None, 118_000, None)]
        );
        assert_eq!(
            match_folders(&entries, &[hook(117_998, "/home/sam/web")]),
            [matched(Some("/home/sam/web"), 118_000, None)]
        );
    }

    #[test]
    fn keeps_the_converted_time_without_a_match() {
        let entries = [(
            Clocks {
                wall: Some(100_000),
                local: Some(118_000),
            },
            entry(Some(1000), Some("apt install curl")),
        )];
        let other_command = hook_in(99_998, 0, "/home/sam/web");
        assert_eq!(
            match_folders(&entries, &[other_command]),
            [matched(None, 118_000, None)]
        );
    }

    /// A time that this computer's clocks skipped is no problem for a line that
    /// knows its own zone.
    #[test]
    fn needs_no_converted_time_for_a_line_with_an_offset() {
        let entries = [(
            Clocks {
                wall: Some(100_000),
                local: None,
            },
            entry(Some(1000), Some("apt install jq")),
        )];
        assert_eq!(
            match_folders(&entries, &[hook_in(99_998, 0, "/home/sam/web")]),
            [matched(Some("/home/sam/web"), 100_000, Some(0))]
        );
        assert_eq!(folders(&entries, &[hook(99_998, "/home/sam/web")]), [None]);
    }

    #[test]
    fn picks_the_nearest_clock_of_lines_of_both_kinds() {
        let hooks = [
            hook(99_990, "/home/sam/old"),
            hook_in(99_998, 0, "/home/sam/web"),
        ];
        assert_eq!(folders(&[at(100_000)], &hooks), [some("/home/sam/web")]);
        let hooks = [
            hook_in(99_990, 0, "/home/sam/old"),
            hook(99_998, "/home/sam/web"),
        ];
        assert_eq!(folders(&[at(100_000)], &hooks), [some("/home/sam/web")]);
    }

    /// Imports one entry and one hook line, made `offset` seconds from UTC.
    fn imported_from(start: &str, offset: i32) -> (Install, i64) {
        let (scratch, paths, mut store) = sources();
        scratch.write(
            "apt/history.log",
            logged_entry(&start.replace(' ', "  "), "apt install jq", &["jq"]),
        );
        let shown = store.read_as_utc(start).unwrap().unwrap();
        let exact = shown.checked_sub(i64::from(offset)).unwrap();
        // The hook runs just before apt takes its Start-Date.
        let written = exact.checked_sub(2).unwrap();
        let line = hook_in(written, offset, "/home/sam/web");
        scratch.write("hook.log", line.encode());
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        (store.diary().unwrap().remove(0), exact)
    }

    /// The tests run in UTC, so each of these was made under another zone.
    #[test]
    fn finds_the_folder_and_exact_time_of_another_zone() {
        // Not whole hours, and dates that differ from the date in UTC.
        for (start, offset) in [
            ("2026-03-14 10:20:30", -18_000),
            ("2026-03-14 10:20:30", 19_800),
            ("2026-03-14 10:20:30", 20_700),
            ("2026-03-14 10:20:30", 50_400),
            ("2026-03-14 20:20:30", -39_600),
            ("2026-03-14 10:20:30", 0),
        ] {
            let (saved, exact) = imported_from(start, offset);
            assert_eq!(saved.folder, some("/home/sam/web"), "{offset}");
            assert_eq!(saved.time, Some(exact), "{offset}");
            assert_eq!(saved.local_time, some(start), "{offset}");
            assert_eq!(saved.utc_offset, Some(offset), "{offset}");
        }
    }

    /// New York's clocks show 01:00 to 02:00 twice on 1 November 2026.
    #[test]
    fn tells_both_passes_of_a_repeated_hour_apart() {
        let (scratch, paths, mut store) = sources();
        let log = logged_entry("2026-11-01  01:30:00", "apt install jq", &["jq"])
            + &logged_entry("2026-11-01  01:20:00", "apt install jq", &["jq"]);
        scratch.write("apt/history.log", log);
        // 05:30 and then 06:20 in UTC.
        let first = 1_793_511_000;
        let second = 1_793_514_000;
        let mut lines = hook_in(first - 2, -14_400, "/home/sam/first").encode();
        lines.extend(hook_in(second - 2, -18_000, "/home/sam/second").encode());
        scratch.write("hook.log", lines);
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (2, 0, 0));
        let saved: Vec<(Option<i64>, Option<String>)> = store
            .diary()
            .unwrap()
            .into_iter()
            .map(|install| (install.time, install.folder))
            .collect();
        assert_eq!(
            saved,
            [
                (Some(first), some("/home/sam/first")),
                (Some(second), some("/home/sam/second")),
            ]
        );
    }

    #[test]
    fn still_matches_lines_without_an_offset() {
        for version_1 in [true, false] {
            let (scratch, paths, mut store) = sources();
            let time = store.to_epoch("2026-03-14 10:20:30").unwrap().unwrap();
            let fields = format!("{}\t", time - 2);
            let rest = "1000\t/home/sam/web\tapt install jq\n";
            let line = if version_1 {
                format!("1\t{fields}{rest}")
            } else {
                format!("2\t{fields}\t{rest}")
            };
            scratch.write("hook.log", line);
            assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
            let saved = store.diary().unwrap().remove(0);
            assert_eq!(saved.folder, some("/home/sam/web"), "{version_1}");
            assert_eq!(saved.time, Some(time), "{version_1}");
        }
    }

    /// The apt entry for one run of sam's.
    fn logged_entry(start: &str, command: &str, packages: &[&str]) -> String {
        let list: Vec<String> = packages
            .iter()
            .map(|package| format!("{package}:amd64 (1.0-1)"))
            .collect();
        format!(
            "\nStart-Date: {start}\nCommandline: {command}\nRequested-By: sam (1000)\n\
             Install: {}\nEnd-Date: {start}\n",
            list.join(", ")
        )
    }

    fn jq() -> String {
        logged_entry("2026-03-14  10:20:30", "apt install jq", &["jq"])
    }

    fn paths(scratch: &Scratch) -> Paths {
        Paths {
            apt_logs: scratch.path().join("apt"),
            hook_log: scratch.path().join("hook.log"),
            bash_history: scratch.path().join("bash_history"),
            database: scratch.path().join("data/why.db"),
        }
    }

    /// A scratch folder with one apt log, an empty hook log and empty history.
    fn sources() -> (Scratch, Paths, Store) {
        let scratch = Scratch::new();
        let paths = paths(&scratch);
        scratch.write("apt/history.log", jq());
        scratch.write("hook.log", "");
        scratch.write("bash_history", "");
        let store = Store::open(&paths.database).unwrap();
        (scratch, paths, store)
    }

    fn gzip(scratch: &Scratch, name: &str, content: &str) {
        let path = scratch.write(name, content);
        assert!(Command::new("gzip").arg(path).status().unwrap().success());
    }

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(ToString::to_string).collect()
    }

    fn packages(store: &Store) -> Vec<(String, Source)> {
        store
            .diary()
            .unwrap()
            .into_iter()
            .map(|install| (install.package, install.source))
            .collect()
    }

    fn counts(report: &Report) -> (usize, usize, usize) {
        (report.added, report.skipped, report.warnings.len())
    }

    /// The hook line for `jq`, at the time this computer gives apt's entry.
    fn jq_line(store: &Store) -> Vec<u8> {
        let time = store.to_epoch("2026-03-14 10:20:30").unwrap().unwrap();
        hook(time, "/home/sam/web").encode()
    }

    #[test]
    fn saves_every_fact() {
        let (scratch, paths, mut store) = sources();
        scratch.write("hook.log", jq_line(&store));
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        assert_eq!(
            store.diary().unwrap(),
            [Install {
                package: "jq".to_string(),
                arch: Some("amd64".to_string()),
                version: Some("1.0-1".to_string()),
                time: store.to_epoch("2026-03-14 10:20:30").unwrap(),
                local_time: Some("2026-03-14 10:20:30".to_string()),
                utc_offset: None,
                command: Some("apt install jq".to_string()),
                folder: some("/home/sam/web"),
                uid: Some(1000),
                automatic: Some(false),
                source: Source::AptLog,
            }]
        );
    }

    #[test]
    fn keeps_what_apt_did_not_record_unknown() {
        let (scratch, paths, mut store) = sources();
        // There is no 30 February, so this entry has no time, and so no folder.
        scratch.write(
            "apt/history.log",
            "Start-Date: 2026-02-30  10:20:30\nInstall: jq:amd64 (1.0-1, automatic)\n",
        );
        scratch.write("hook.log", jq_line(&store));
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        let saved = store.diary().unwrap().remove(0);
        assert_eq!(
            (saved.time, saved.command, saved.folder, saved.uid),
            (None, None, None, None)
        );
        assert_eq!(saved.local_time, some("2026-02-30 10:20:30"));
        assert_eq!(saved.automatic, Some(true));
    }

    #[test]
    fn imports_plain_and_gzipped_logs() {
        let (scratch, paths, mut store) = sources();
        let older = |day: u32, package: &str| {
            logged_entry(
                &format!("2026-02-{day:02}  10:20:30"),
                &format!("apt install {package}"),
                &[package],
            )
        };
        scratch.write("apt/history.log.1", older(3, "curl") + &jq());
        gzip(&scratch, "apt/history.log.2", &older(2, "tree"));
        gzip(&scratch, "apt/history.log.12", &older(1, "sl"));
        // None of these is a history log.
        for other in [
            "apt/term.log",
            "apt/history.log.bak",
            "apt/history.log-1",
            "apt/history.log.1.gz.tmp",
            "apt/history.log..gz",
            "apt/history.log.gz",
            "apt/eipp.log.xz",
        ] {
            scratch.write(other, older(4, "other"));
        }
        let report = import_all(&mut store, &paths, &names(&[])).unwrap();
        assert_eq!(counts(&report), (4, 0, 0));
        let found: Vec<String> = packages(&store).into_iter().map(|p| p.0).collect();
        assert_eq!(found, ["sl", "tree", "curl", "jq"]);

        let before = store.diary().unwrap();
        let report = import_all(&mut store, &paths, &names(&[])).unwrap();
        assert_eq!(counts(&report), (0, 0, 0));
        assert_eq!(store.diary().unwrap(), before);
    }

    #[test]
    fn keeps_the_folder_of_an_entry_that_is_in_two_logs() {
        let (scratch, paths, mut store) = sources();
        scratch.write("apt/history.log.1", jq());
        scratch.write("hook.log", jq_line(&store));
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        assert_eq!(store.diary().unwrap()[0].folder, some("/home/sam/web"));
    }

    #[test]
    fn warns_about_a_damaged_log_and_reads_the_others() {
        let (scratch, paths, mut store) = sources();
        let damaged = scratch.write("apt/history.log.1.gz", "this is not gzip");
        fs::create_dir(scratch.path().join("apt/history.log.2")).unwrap();
        scratch.write("apt/history.log.3", "Start-Date: never\n");
        let report = refresh(&mut store, &paths).unwrap();
        assert_eq!(counts(&report), (1, 1, 2));
        let warnings = report.warnings.join("\n");
        assert!(warnings.contains(damaged.to_str().unwrap()), "{warnings}");
        assert!(warnings.contains("history.log.2"), "{warnings}");
    }

    #[test]
    fn warns_when_there_are_no_apt_logs() {
        let (_scratch, paths, mut store) = sources();
        let mut one_warning = || {
            let report = refresh(&mut store, &paths).unwrap();
            assert_eq!(counts(&report), (0, 0, 1));
            let warning = &report.warnings[0];
            assert!(
                warning.contains(paths.apt_logs.to_str().unwrap()),
                "{warning}"
            );
        };
        // First an empty folder, then none.
        fs::remove_file(paths.apt_logs.join("history.log")).unwrap();
        one_warning();
        fs::remove_dir(&paths.apt_logs).unwrap();
        one_warning();
    }

    #[test]
    fn warns_once_and_continues() {
        let (scratch, paths, mut store) = sources();
        let two = logged_entry(
            "2026-03-15  10:20:30",
            "apt install sl tree",
            &["sl", "tree"],
        );
        scratch.write("apt/history.log", jq() + &two);
        fs::remove_file(&paths.hook_log).unwrap();
        let report = refresh(&mut store, &paths).unwrap();
        assert_eq!(counts(&report), (3, 0, 1));
        let warning = &report.warnings[0];
        for part in [
            paths.hook_log.to_str().unwrap(),
            "the hook is not installed",
            "folders will be unknown",
        ] {
            assert!(warning.contains(part), "{warning}");
        }
    }

    #[test]
    fn says_when_the_hook_log_cannot_be_read() {
        let (_scratch, paths, mut store) = sources();
        fs::remove_file(&paths.hook_log).unwrap();
        // A folder cannot be read, even by root.
        fs::create_dir(&paths.hook_log).unwrap();
        let report = refresh(&mut store, &paths).unwrap();
        assert_eq!(counts(&report), (1, 0, 1));
        let warning = &report.warnings[0];
        assert!(
            warning.contains(paths.hook_log.to_str().unwrap()),
            "{warning}"
        );
        assert!(warning.contains("cannot read"), "{warning}");
        assert!(!warning.contains("not installed"), "{warning}");
    }

    #[test]
    fn counts_damaged_hook_lines() {
        let (scratch, paths, mut store) = sources();
        let mut log = b"nonsense\n\n".to_vec();
        log.extend(jq_line(&store));
        scratch.write("hook.log", log);
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 2, 0));
        assert_eq!(store.diary().unwrap()[0].folder, some("/home/sam/web"));
    }

    #[test]
    fn ignores_an_unfinished_hook_line() {
        let (scratch, paths, mut store) = sources();
        let line = jq_line(&store);
        scratch.write("hook.log", line.strip_suffix(b"\n").unwrap());
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        assert_eq!(store.diary().unwrap()[0].folder, None);
    }

    #[test]
    fn prefers_apt_logs_over_shell_history() {
        let (scratch, paths, mut store) = sources();
        scratch.write("bash_history", "#1700000000\nsudo apt install jq curl\n");
        let report = import_all(&mut store, &paths, &names(&["jq", "curl"])).unwrap();
        assert_eq!(counts(&report), (2, 0, 0));
        assert_eq!(
            packages(&store),
            [
                ("curl".to_string(), Source::ShellHistory),
                ("jq".to_string(), Source::AptLog),
            ]
        );
        // Bash history gives the command and the time, and nothing else.
        assert_eq!(
            store.history("curl").unwrap(),
            [Install {
                package: "curl".to_string(),
                arch: None,
                version: None,
                time: Some(1_700_000_000),
                local_time: None,
                utc_offset: None,
                command: Some("apt install jq curl".to_string()),
                folder: None,
                uid: None,
                automatic: None,
                source: Source::ShellHistory,
            }]
        );
    }

    #[test]
    fn drops_names_that_are_not_installed() {
        let (scratch, paths, mut store) = sources();
        scratch.write("bash_history", "apt install gti git\n");
        let report = import_all(&mut store, &paths, &names(&["git"])).unwrap();
        assert_eq!(counts(&report), (2, 0, 0));
        assert_eq!(store.history("gti").unwrap(), []);
        assert_eq!(store.history("git").unwrap().len(), 1);
    }

    #[test]
    fn warns_about_bash_history_it_cannot_read() {
        let (_scratch, mut paths, mut store) = sources();
        fs::remove_file(&paths.bash_history).unwrap();
        let report = import_all(&mut store, &paths, &names(&[])).unwrap();
        assert_eq!(counts(&report), (1, 0, 1));
        let warning = &report.warnings[0];
        assert!(
            warning.contains(paths.bash_history.to_str().unwrap()),
            "{warning}"
        );

        paths.bash_history.clear();
        let report = import_all(&mut store, &paths, &names(&[])).unwrap();
        assert_eq!(counts(&report), (0, 0, 1));
        let warning = &report.warnings[0];
        assert!(warning.contains("HOME"), "{warning}");
    }

    #[test]
    fn refresh_never_reads_bash_history() {
        let (scratch, paths, mut store) = sources();
        scratch.write("bash_history", "apt install curl\n");
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        assert_eq!(store.history("curl").unwrap(), []);
        // Not even to find it unreadable.
        fs::remove_file(&paths.bash_history).unwrap();
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (0, 0, 0));
    }

    #[test]
    fn remembers_what_deleted_logs_explained() {
        let (scratch, paths, mut store) = sources();
        scratch.write("bash_history", "apt install jq\n");
        refresh(&mut store, &paths).unwrap();
        fs::remove_file(scratch.path().join("apt/history.log")).unwrap();
        let report = import_all(&mut store, &paths, &names(&["jq"])).unwrap();
        assert_eq!(report.added, 0);
        assert_eq!(packages(&store), [("jq".to_string(), Source::AptLog)]);
    }

    /// The time zone cannot be changed inside a test, so the test `name` runs
    /// itself again with `TZ` set, to import the files in `scratch`. There it
    /// takes the branch that [`as_child`] is, which adds `expected` installs.
    fn import_under(zone: &str, name: &str, scratch: &Scratch, expected: usize) {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("import::tests::{name}")])
            .env("TZ", zone)
            .env(CHILD, scratch.path())
            .env(EXPECTED, expected.to_string())
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{printed}");
        assert!(printed.contains("1 passed"), "{printed}");
    }

    const CHILD: &str = "WHY_INSTALLED_TEST_IMPORT_IN";
    const EXPECTED: &str = "WHY_INSTALLED_TEST_EXPECTED_NEW";

    /// The import, if this is a run that [`import_under`] started.
    fn as_child() -> bool {
        let Some(folder) = std::env::var_os(CHILD) else {
            return false;
        };
        let folder = std::path::PathBuf::from(folder);
        let paths = Paths {
            apt_logs: folder.join("apt"),
            hook_log: folder.join("hook.log"),
            bash_history: folder.join("bash_history"),
            database: folder.join("data/why.db"),
        };
        let mut store = Store::open(&paths.database).unwrap();
        let report = import_all(&mut store, &paths, &names(&[])).unwrap();
        let expected = std::env::var(EXPECTED).unwrap().parse().unwrap();
        assert_eq!(report.added, expected);
        true
    }

    const NEW_YORK: &str = "EST5EDT,M3.2.0,M11.1.0";
    const BERLIN: &str = "CET-1CEST,M3.5.0,M10.5.0/3";

    #[test]
    fn another_time_zone_adds_nothing() {
        if as_child() {
            return;
        }
        let (scratch, paths, store) = sources();
        let name = "another_time_zone_adds_nothing";
        import_under(NEW_YORK, name, &scratch, 1);
        let first = store.diary().unwrap();
        // 14:20:30 in UTC.
        assert_eq!(first[0].time, Some(1_773_498_030));
        import_under(BERLIN, name, &scratch, 0);
        assert_eq!(store.diary().unwrap(), first);
        assert!(paths.database.exists());
    }

    /// The install was made five and a half hours ahead of UTC. The first import
    /// cannot know that, so what it saves is assumed.
    #[test]
    fn an_exact_time_replaces_an_assumed_one_and_stays() {
        if as_child() {
            return;
        }
        let (scratch, paths, store) = sources();
        let name = "an_exact_time_replaces_an_assumed_one_and_stays";
        let saved = || {
            let saved = store.diary().unwrap().remove(0);
            (saved.time, saved.utc_offset, saved.folder)
        };
        fs::remove_file(&paths.hook_log).unwrap();
        import_under(NEW_YORK, name, &scratch, 1);
        assert_eq!(saved(), (Some(1_773_498_030), None, None));

        // 10:20:30 at +05:30 is 04:50:30 in UTC.
        let exact = 1_773_463_830;
        let line = hook_in(1_773_463_828, 19_800, "/home/sam/web").encode();
        scratch.write("hook.log", line);
        import_under(BERLIN, name, &scratch, 0);
        let known = (Some(exact), Some(19_800), some("/home/sam/web"));
        assert_eq!(saved(), known);

        import_under(BERLIN, name, &scratch, 0);
        fs::remove_file(&paths.hook_log).unwrap();
        import_under(NEW_YORK, name, &scratch, 0);
        import_under("UTC0", name, &scratch, 0);
        assert_eq!(saved(), known);
    }
}
