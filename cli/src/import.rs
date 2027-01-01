//! Gives apt's entries the folders the hook saw, and saves what was installed.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hook::HookLine;

use crate::apt_log::{self, Entry};
use crate::clean::clean_path;
use crate::error::Error;
use crate::shell_history::{self, Typed};
use crate::store::{Install, Source, Store};
use crate::system;

/// Where the sources and the database are.
pub struct Paths {
    /// The folder of apt's history logs.
    pub apt_logs: PathBuf,
    pub hook_log: PathBuf,
    /// Empty if there is no home folder to find it in.
    pub bash_history: PathBuf,
    pub database: PathBuf,
    /// The packages the system was installed with, if the installer listed
    /// them.
    pub installer_status: PathBuf,
}

/// What an import did.
#[derive(Debug)]
pub struct Report {
    pub added: usize,
    /// How many damaged entries and lines were left out.
    pub skipped: usize,
    pub warnings: Vec<String>,
}

/// The sentence that tells how many damaged entries were left out.
#[must_use]
pub fn damaged(skipped: usize) -> String {
    let entries = if skipped == 1 { "entry" } else { "entries" };
    format!("Skipped {skipped} damaged {entries}.\n")
}

/// The longest after its hook line that apt's entry can start, in seconds: two
/// days, for a question that was left waiting.
const MAX_WAIT: i64 = 172_800;

/// How far from an entry a line that lacks a fact casts doubt on it, in seconds:
/// three days.
const MAX_DOUBT: i64 = 259_200;

/// The longest a hook line's clock can be before apt's entry for its offset to
/// be the entry's, in seconds. Summer time moves clocks by 30 minutes at the
/// least, so a gap under that cannot hide such a step.
const MAX_AGE: i64 = 1_799;

/// How long a command in apt's log must be to have perhaps been cut short.
const CUT_AT: usize = 100;

/// One entry's time, read in two ways.
#[derive(Debug, Clone, Copy)]
pub struct Clocks {
    /// Apt's text read as if it were UTC, to compare with the hook's clock.
    pub wall: Option<i64>,
    /// Apt's text read in the computer's zone, which is assumed if nothing
    /// better is known.
    pub local: Option<i64>,
}

/// An entry and what is known of when and where apt wrote it.
pub struct Timed {
    /// The number of its log among those read. The higher it is, the newer.
    pub log: usize,
    pub clocks: Clocks,
    pub entry: Entry,
}

/// What the hook's log tells about an entry.
#[derive(Debug, PartialEq)]
pub struct Matched {
    pub folder: Option<String>,
    /// When it was installed: exact if a line matched, and otherwise apt's text
    /// read in the computer's zone.
    pub time: Option<i64>,
    /// The offset from UTC that made `time` exact, if a line gave one.
    pub utc_offset: Option<i32>,
}

/// An entry that can be looked up by its place.
#[derive(Clone, Copy)]
struct Start {
    wall: i64,
    log: usize,
    /// Its number among all the entries.
    number: usize,
}

/// The entries at each place in a log, in the order of their clocks, and of two
/// in one second the one in the older log first.
struct Places(BTreeMap<u64, Vec<Start>>);

impl Places {
    fn new(entries: &[Timed]) -> Places {
        let mut places: BTreeMap<u64, Vec<Start>> = BTreeMap::new();
        for (number, timed) in entries.iter().enumerate() {
            if let (Some(wall), Some(position)) = (timed.clocks.wall, timed.entry.position) {
                places.entry(position).or_default().push(Start {
                    wall,
                    log: timed.log,
                    number,
                });
            }
        }
        for starts in places.values_mut() {
            starts.sort_by_key(|start| (start.wall, start.log));
        }
        Places(places)
    }

    fn at(&self, position: u64) -> &[Start] {
        self.0.get(&position).map_or(&[], Vec::as_slice)
    }
}

/// The lines that belong to an entry.
#[derive(Clone, Copy)]
struct Claim<'a> {
    /// The one written last, which is the entry's own.
    line: &'a HookLine,
    /// What its clock showed.
    shown: i64,
    offset: i32,
    /// Whether no other line belongs to the entry.
    alone: bool,
}

/// For each entry, the lines that belong to it: those from its place whose entry
/// it is the first to be able to be.
fn claims<'a>(entries: usize, places: &Places, hooks: &'a [HookLine]) -> Vec<Option<Claim<'a>>> {
    let mut claims: Vec<Option<Claim>> = vec![None; entries];
    for line in hooks {
        let (Some(position), Some(offset)) = (line.position, line.offset) else {
            continue;
        };
        let shown = line.time.saturating_add(i64::from(offset));
        let starts = places.at(position);
        let first = starts.partition_point(|start| start.wall < shown);
        let claimed = starts
            .get(first)
            .filter(|start| start.wall.saturating_sub(shown) <= MAX_WAIT)
            .and_then(|start| claims.get_mut(start.number));
        if let Some(claim) = claimed {
            *claim = Some(Claim {
                line,
                shown,
                offset,
                alone: claim.is_none(),
            });
        }
    }
    claims
}

/// The lines that could be anyone's, by their place, if they have one, and their
/// time: those without a position, and those without an offset.
struct Doubts<'a>(BTreeMap<(Option<u64>, i64), Vec<&'a HookLine>>);

impl<'a> Doubts<'a> {
    fn new(hooks: &'a [HookLine]) -> Doubts<'a> {
        let mut doubts: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for line in hooks {
            if line.position.is_none() || line.offset.is_none() {
                doubts
                    .entry((line.position, line.time))
                    .or_default()
                    .push(line);
            }
        }
        Doubts(doubts)
    }

    /// Whether one of them could be the own line of this entry. Its time is
    /// compared with the clock reading as it stands.
    fn cast_on(&self, wall: i64, position: u64, entry: &Entry) -> bool {
        let from = wall.saturating_sub(MAX_DOUBT);
        let to = wall.saturating_add(MAX_DOUBT);
        [None, Some(position)].into_iter().any(|place| {
            self.0
                .range((place, from)..=(place, to))
                .flat_map(|(_, lines)| lines)
                .any(|line| belongs(line, entry))
        })
    }
}

/// The entry's own line, if there is one and nothing puts it in doubt.
fn own<'a>(
    timed: &Timed,
    claim: Claim<'a>,
    places: &Places,
    doubts: &Doubts,
) -> Option<(i64, Claim<'a>)> {
    let (wall, position) = (timed.clocks.wall?, timed.entry.position?);
    // Another run's line was written last, or apt logged no command.
    if !belongs(claim.line, &timed.entry) {
        return None;
    }
    // A new log begins at 0, and so does each of them.
    if position == 0 && !claim.alone {
        return None;
    }
    // Within one second, the line could be that of another entry at this place,
    // or of the first entry of a newer log.
    if claim.shown == wall {
        let near = |start: &Start| start.wall.abs_diff(wall) <= MAX_WAIT.unsigned_abs();
        // The entry itself is one of those found here.
        if places
            .at(position)
            .iter()
            .filter(|start| near(start))
            .count()
            > 1
        {
            return None;
        }
        let began = |start: &Start| start.log > timed.log && start.wall == wall;
        if places.at(0).iter().any(began) {
            return None;
        }
    }
    (!doubts.cast_on(wall, position, &timed.entry)).then_some((wall, claim))
}

/// What the hook's log tells about each entry, in the order of the entries.
///
/// Apt adds its entry where its log ended when the hook ran, so the hook's lines
/// are matched by that place, and not by the clock, which only says which of the
/// logs is meant. An unknown folder is better than a wrong one, so an entry gets
/// nothing when its line is in doubt.
#[must_use]
pub fn match_folders(entries: &[Timed], hooks: &[HookLine]) -> Vec<Matched> {
    let places = Places::new(entries);
    let doubts = Doubts::new(hooks);
    entries
        .iter()
        .zip(claims(entries.len(), &places, hooks))
        .map(|(timed, claim)| {
            let clocks = timed.clocks;
            let Some((wall, claim)) = claim.and_then(|claim| own(timed, claim, &places, &doubts))
            else {
                return Matched {
                    folder: None,
                    time: clocks.local,
                    utc_offset: None,
                };
            };
            // After a longer wait, the clocks may have changed.
            let exact = wall.saturating_sub(claim.shown) <= MAX_AGE;
            let folder = &claim.line.folder;
            Matched {
                folder: (!folder.is_empty()).then(|| String::from_utf8_lossy(folder).into_owned()),
                time: if exact {
                    Some(wall.saturating_sub(i64::from(claim.offset)))
                } else {
                    clocks.local
                },
                utc_offset: exact.then_some(claim.offset),
            }
        })
        .collect()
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
    // Apt may have cut in the middle of a character, or just after a space, and
    // it may end what it cut with one.
    let start = shown.trim_end_matches(' ');
    let start = start.strip_suffix('\u{fffd}').unwrap_or(start);
    let start = start.trim_end_matches(' ');
    logged.len() >= CUT_AT && typed.starts_with(start)
}

/// A command without quotes and line breaks, which apt leaves out of its log.
fn bare(command: &str) -> String {
    command.replace(['"', '\'', '\r', '\n'], "")
}

/// What apt's logs and the hook's log say was installed.
fn logged_installs(
    store: &Store,
    paths: &Paths,
    report: &mut Report,
) -> Result<Vec<Install>, Error> {
    let entries = apt_entries(&paths.apt_logs, report);
    let hooks = hook_lines(&paths.hook_log, report);

    let mut timed = Vec::new();
    for (log, entry) in entries {
        let clocks = Clocks {
            wall: store.read_as_utc(&entry.start_local)?,
            local: store.to_epoch(&entry.start_local)?,
        };
        timed.push(Timed { log, clocks, entry });
    }
    let matched = match_folders(&timed, &hooks);
    Ok(timed
        .iter()
        .zip(matched)
        .flat_map(|(timed, matched)| logged(&timed.entry, &matched))
        .collect())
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
    let installs = logged_installs(store, paths, &mut report)?;
    report.added = store.save(&installs)?;
    Ok(report)
}

/// As [`refresh`], for a command that can still answer from what is stored:
/// installs that cannot be saved are a warning.
///
/// # Errors
///
/// If the database fails in another way.
pub fn refresh_to_answer(store: &mut Store, paths: &Paths) -> Result<Report, Error> {
    let mut report = Report {
        added: 0,
        skipped: 0,
        warnings: Vec::new(),
    };
    let installs = logged_installs(store, paths, &mut report)?;
    match store.save(&installs) {
        Ok(added) => report.added = added,
        Err(error) => report.warnings.push(format!(
            "what the logs say could not be saved, so this may be out of date: {error}"
        )),
    }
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
                clean_path(&paths.bash_history)
            ));
            return Ok(report);
        }
    };
    let explained = store.logged_packages()?;
    let installs = typed_installs(shell_history::parse(&text), installed, &explained);
    report.added = report.added.saturating_add(store.save(&installs)?);
    Ok(report)
}

/// A row for each package that was typed, is installed and apt does not explain.
fn typed_installs(
    history: Vec<Typed>,
    installed: &BTreeSet<String>,
    explained: &BTreeSet<String>,
) -> Vec<Install> {
    let mut installs = Vec::new();
    for typed in history {
        // A name typed twice is one install. Each row holds the whole command,
        // so repeats would also cost memory with the square of its length.
        let mut named = BTreeSet::new();
        for package in typed.packages {
            if installed.contains(&package)
                && !explained.contains(&package)
                && named.insert(package.clone())
            {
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
                    failed: None,
                    source: Source::ShellHistory,
                });
            }
        }
    }
    installs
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
            failed: entry.failed,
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
    let mut paths: Vec<PathBuf> = logs.into_iter().map(|(_, path)| path).collect();
    // While a log is being compressed, both files are there, and the compressed
    // one is half written.
    let all: BTreeSet<PathBuf> = paths.iter().cloned().collect();
    paths.retain(|path| !is_gzipped(path) || !all.contains(&path.with_extension("")));
    Ok(paths)
}

fn is_gzipped(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "gz")
}

/// What a history log holds. One that has been compressed and removed since it
/// was listed is read from the compressed file.
fn read_log(path: &Path) -> Result<Vec<u8>, Error> {
    system::read_maybe_gzip(path).or_else(|error| {
        let mut compressed = path.as_os_str().to_owned();
        compressed.push(".gz");
        let compressed = PathBuf::from(compressed);
        if !is_gzipped(path) && !path.exists() && compressed.exists() {
            system::read_maybe_gzip(&compressed)
        } else {
            Err(error)
        }
    })
}

/// What every readable history log says was installed, and the number of the log
/// that says it.
fn apt_entries(folder: &Path, report: &mut Report) -> Vec<(usize, Entry)> {
    let unread = |why: String| {
        format!(
            "{why} in {}, so nothing was read from apt's logs",
            clean_path(folder)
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
    for (number, log) in logs.iter().enumerate() {
        match read_log(log) {
            Ok(text) => {
                let parsed = apt_log::parse(&text);
                report.skipped = report.skipped.saturating_add(parsed.skipped);
                // A damaged one has no package, so it gives no row.
                let all = parsed.entries.into_iter().chain(parsed.damaged);
                entries.extend(all.map(|entry| (number, entry)));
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
                clean_path(path)
            ));
            return Vec::new();
        }
        Err(cause) => {
            report.warnings.push(format!(
                "cannot read {}, so folders will be unknown: {cause}",
                clean_path(path)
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

    use super::{
        Clocks, Matched, Paths, Report, Timed, import_all, match_folders, read_log, refresh,
        typed_installs,
    };
    use crate::apt_log::Entry;
    use crate::scratch::Scratch;
    use crate::shell_history::Typed;
    use crate::store::{Install, Source, Store};

    /// Where the entries and lines of most tests here are.
    const PLACE: u64 = 100;

    fn entry(uid: Option<u32>, command: Option<&str>) -> Entry {
        Entry {
            start_local: "2026-03-14 10:20:30".to_string(),
            command: command.map(str::to_string),
            uid,
            position: Some(PLACE),
            installed: Vec::new(),
            failed: None,
        }
    }

    /// A computer in UTC, where both readings are the same.
    fn clocks(time: i64) -> Clocks {
        Clocks {
            wall: Some(time),
            local: Some(time),
        }
    }

    /// `entry` of the newest log, started when `clocks` say.
    fn timed(clocks: Clocks, entry: Entry) -> Timed {
        Timed {
            log: 0,
            clocks,
            entry,
        }
    }

    /// An entry of sam's, `apt install jq`, at `time`.
    fn at(time: i64) -> Timed {
        timed(clocks(time), entry(Some(1000), Some("apt install jq")))
    }

    /// The same at another place in another log: the higher the number, the
    /// newer.
    fn placed(time: i64, log: usize, position: u64) -> Timed {
        let mut placed = at(time);
        placed.log = log;
        placed.entry.position = Some(position);
        placed
    }

    /// A line made in UTC.
    fn hook(time: i64, folder: &str) -> HookLine {
        HookLine {
            time,
            offset: Some(0),
            uid: 1000,
            position: Some(PLACE),
            folder: folder.as_bytes().to_vec(),
            command: b"apt install jq".to_vec(),
        }
    }

    fn line_at(time: i64, position: u64, folder: &str) -> HookLine {
        HookLine {
            position: Some(position),
            ..hook(time, folder)
        }
    }

    /// A line that does not say what the clock showed: `date` failed.
    fn unzoned(time: i64, folder: &str) -> HookLine {
        HookLine {
            offset: None,
            ..hook(time, folder)
        }
    }

    /// A line that does not say how long apt's log was.
    fn unplaced(time: i64, folder: &str) -> HookLine {
        HookLine {
            position: None,
            ..hook(time, folder)
        }
    }

    fn folders(entries: &[Timed], hooks: &[HookLine]) -> Vec<Option<String>> {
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

    /// Apt adds its entry where the log ended when the hook ran.
    #[test]
    fn takes_the_line_of_the_entrys_place() {
        let hooks = [
            line_at(200, 100, "/home/sam/web"),
            line_at(201, 900, "/home/sam/other"),
        ];
        assert_eq!(folders(&[at(205)], &hooks), [some("/home/sam/web")]);
        assert_eq!(folders(&[placed(205, 0, 101)], &hooks), [None]);
    }

    #[test]
    fn a_line_belongs_from_its_own_second_up_to_two_days_later() {
        let line = [hook(1_000_000, "/home/sam/web")];
        for (after, found) in [
            (-1, false),
            (0, true),
            (1_860, true),
            (172_800, true),
            (172_801, false),
        ] {
            let entry = at(1_000_000 + after);
            assert_eq!(folders(&[entry], &line)[0].is_some(), found, "{after}");
        }
        assert_eq!(folders(&[at(i64::MAX)], &[hook(i64::MIN, "/a")]), [None]);
    }

    #[test]
    fn a_line_belongs_to_the_first_entry_that_can_have_it() {
        let line = [hook(200, "/home/sam/web")];
        let found = some("/home/sam/web");
        // The earlier of two, in whatever order they come and whichever log.
        let entries = [placed(207, 0, PLACE), placed(205, 1, PLACE)];
        assert_eq!(folders(&entries, &line), [None, found.clone()]);
        let entries = [placed(205, 0, PLACE), placed(207, 1, PLACE)];
        assert_eq!(folders(&entries, &line), [found.clone(), None]);
        // Of two in one second, the one in the older log.
        let entries = [placed(205, 1, PLACE), placed(205, 0, PLACE)];
        assert_eq!(folders(&entries, &line), [None, found]);
    }

    /// A new log begins at 0, so several runs can have had lines there.
    #[test]
    fn takes_nothing_at_the_start_of_a_log_with_two_lines() {
        let entries = [placed(205, 0, 0)];
        let web = line_at(200, 0, "/home/sam/web");
        let api = line_at(201, 0, "/home/sam/api");
        assert_eq!(
            folders(&entries, std::slice::from_ref(&web)),
            [some("/home/sam/web")]
        );
        assert_eq!(folders(&entries, &[web, api]), [None]);
    }

    /// Anywhere else, the runs before the last one added nothing to the log.
    #[test]
    fn of_the_lines_of_a_place_takes_the_one_written_last() {
        let stopped = || hook(100, "/home/sam/old");
        let own = || hook(200, "/home/sam/web");
        let hooks = [stopped(), own()];
        assert_eq!(folders(&[at(205)], &hooks), [some("/home/sam/web")]);
        // Also after the clock was set back between the two.
        let later = hook(150, "/home/sam/web");
        assert_eq!(
            folders(&[at(205)], &[own(), later]),
            [some("/home/sam/web")]
        );
        let upgrade = HookLine {
            command: b"apt upgrade".to_vec(),
            ..hook(201, "/home/sam/api")
        };
        let another_user = HookLine {
            uid: 1001,
            ..hook(201, "/home/sam/api")
        };
        // No earlier line is tried.
        for other in [upgrade, another_user] {
            assert_eq!(folders(&[at(205)], &[own(), other]), [None]);
        }
    }

    /// In one second, the entry could be either of two that were written there.
    #[test]
    fn doubts_a_line_of_the_entrys_second_with_another_entry_at_its_place() {
        let found = |line: i64, other_at: i64| {
            let mut other = placed(other_at, 1, PLACE);
            other.entry = entry(Some(1001), None);
            let entries = [at(1_000_000), other];
            folders(&entries, &[hook(line, "/home/sam/web")]).remove(0)
        };
        for apart in [-172_800, -1, 0, 1, 172_800] {
            assert_eq!(found(1_000_000, 1_000_000 + apart), None, "{apart}");
        }
        for apart in [-172_801, 172_801] {
            assert!(found(1_000_000, 1_000_000 + apart).is_some(), "{apart}");
        }
        // A line from an earlier second is in no doubt, if it is not the other's.
        assert!(found(999_999, 1_100_000).is_some());
        // One at another place says nothing.
        let entries = [at(200), placed(200, 1, PLACE + 1)];
        assert_eq!(
            folders(&entries, &[hook(200, "/home/sam/web")]),
            [some("/home/sam/web"), None]
        );
    }

    /// The hook of the first run in a new log can have written its line in the
    /// second of the last entry of the old one.
    #[test]
    fn doubts_a_line_of_the_second_in_which_a_newer_log_began() {
        let found = |entry_log: usize, newer_start: i64| {
            let entries = [placed(200, entry_log, PLACE), placed(newer_start, 1, 0)];
            folders(&entries, &[hook(200, "/home/sam/web")]).remove(0)
        };
        assert_eq!(found(0, 200), None);
        assert_eq!(found(0, 201), some("/home/sam/web"));
        // A log that is older than the entry's.
        assert_eq!(found(2, 200), some("/home/sam/web"));
        // And a line from before that second.
        let entries = [placed(201, 0, PLACE), placed(201, 1, 0)];
        assert_eq!(
            folders(&entries, &[hook(200, "/home/sam/web")]),
            [some("/home/sam/web"), None]
        );
    }

    #[test]
    fn gives_nothing_to_an_entry_without_a_place_or_a_clock() {
        let line = [hook(200, "/home/sam/web"), unplaced(200, "/home/sam/web")];
        let mut nowhere = at(205);
        nowhere.entry.position = None;
        assert_eq!(folders(&[nowhere], &line[..1]), [None]);
        let mut timeless = at(205);
        timeless.clocks = Clocks {
            wall: None,
            local: None,
        };
        assert_eq!(
            match_folders(&[timeless], &line),
            [Matched {
                folder: None,
                time: None,
                utc_offset: None,
            }]
        );
    }

    /// Either could be the entry's own, and it is not known to be the last.
    #[test]
    fn doubts_a_match_that_a_line_missing_a_fact_could_be() {
        let found = |other: HookLine| {
            let hooks = [other, hook(999_998, "/home/sam/web")];
            folders(&[at(1_000_000)], &hooks).remove(0)
        };
        for ago in [-259_200, -1, 0, 3_600, 259_200] {
            let time = 1_000_000 - ago;
            assert_eq!(found(unzoned(time, "/home/sam/a")), None, "{ago}");
            assert_eq!(found(unplaced(time, "/home/sam/a")), None, "{ago}");
        }
        let web = some("/home/sam/web");
        for ago in [-259_201, 259_201] {
            let time = 1_000_000 - ago;
            assert_eq!(found(unzoned(time, "/home/sam/a")), web, "{ago}");
            assert_eq!(found(unplaced(time, "/home/sam/a")), web, "{ago}");
        }
        // One at another place, and one of another command or user.
        let elsewhere = HookLine {
            position: Some(PLACE + 1),
            ..unzoned(999_999, "/home/sam/a")
        };
        let another_command = HookLine {
            command: b"apt install curl".to_vec(),
            ..unplaced(999_999, "/home/sam/a")
        };
        let another_user = HookLine {
            uid: 1001,
            ..unzoned(999_999, "/home/sam/a")
        };
        for other in [elsewhere, another_command, another_user] {
            assert_eq!(found(other), web);
        }
    }

    /// After half an hour, clocks may have been moved for summer time, so only
    /// the folder is taken from the line.
    #[test]
    fn takes_the_time_only_from_a_line_under_half_an_hour_old() {
        // Apt showed 100 000, five hours behind UTC.
        let entries = [timed(
            Clocks {
                wall: Some(100_000),
                local: Some(7),
            },
            entry(Some(1000), Some("apt install jq")),
        )];
        for (age, time, offset) in [
            (0, 118_000, Some(-18_000)),
            (1_799, 118_000, Some(-18_000)),
            (1_800, 7, None),
            // A wait of 31 minutes at apt's question.
            (1_860, 7, None),
            // The clocks went forward an hour during one.
            (3_660, 7, None),
        ] {
            let line = hook_in(118_000 - age, -18_000, "/home/sam/web");
            assert_eq!(
                match_folders(&entries, &[line]),
                [matched(Some("/home/sam/web"), time, offset)],
                "{age}"
            );
        }
    }

    #[test]
    fn answers_in_the_order_of_the_entries() {
        let hooks = [
            line_at(300, 900, "/home/sam/api"),
            line_at(100, PLACE, "/home/sam/web"),
        ];
        assert_eq!(
            folders(&[placed(305, 0, 900), at(105)], &hooks),
            [some("/home/sam/api"), some("/home/sam/web")]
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

    /// The log is only appended to, so of two lines of one second, the one
    /// written last is the later run's.
    #[test]
    fn of_two_lines_of_one_second_takes_the_one_written_last() {
        let install = || hook(200, "/home/sam/web");
        let upgrade = || HookLine {
            command: b"apt upgrade".to_vec(),
            ..install()
        };
        assert_eq!(folders(&[at(205)], &[install(), upgrade()]), [None]);
        assert_eq!(
            folders(&[at(205)], &[upgrade(), install()]),
            [some("/home/sam/web")]
        );
    }

    /// The computer moved two hours east between two installs and the first
    /// import. Both have their own line, without an offset.
    #[test]
    fn a_move_east_gives_no_install_the_folder_of_another_run() {
        let made_at = |time: i64| {
            let clocks = Clocks {
                wall: Some(time),
                local: time.checked_sub(7_200),
            };
            timed(clocks, entry(Some(1000), Some("apt install jq")))
        };
        let hooks = [
            unzoned(100_000, "/home/sam/a"),
            unzoned(109_000, "/home/sam/b"),
        ];
        let found = folders(&[made_at(100_000), made_at(109_000)], &hooks);
        assert_ne!(found[1], some("/home/sam/a"));
    }

    /// Lord Howe's clocks go forward 30 minutes, here between the hook and
    /// apt's entry.
    #[test]
    fn a_half_hour_forward_between_hook_and_entry_gives_no_exact_time() {
        let installed = 1_791_041_400;
        let entries = [timed(
            Clocks {
                wall: Some(installed + 39_600),
                local: Some(installed),
            },
            entry(Some(1000), Some("apt install jq")),
        )];
        let line = hook_in(installed - 1, 37_800, "/home/sam/web");
        let found = match_folders(&entries, &[line]).remove(0);
        assert_eq!(found, matched(Some("/home/sam/web"), installed, None));
    }

    /// New York's clocks go back between the hook and apt's entry, so the own
    /// line looks later than the entry.
    #[test]
    fn a_step_back_between_hook_and_entry_takes_no_older_line() {
        let installed = 1_793_512_800;
        let entries = [timed(
            Clocks {
                wall: Some(installed - 18_000),
                local: Some(installed),
            },
            entry(Some(1000), Some("apt install jq")),
        )];
        let older = HookLine {
            position: Some(0),
            ..hook_in(installed - 5_400, -14_400, "/home/sam/a")
        };
        let hooks = [older, hook_in(installed - 1, -14_400, "/home/sam/b")];
        assert_eq!(folders(&entries, &hooks), [None]);
    }

    #[test]
    fn matches_root_without_a_user() {
        let entries = [timed(clocks(205), entry(None, Some("apt install jq")))];
        let root = HookLine {
            uid: 0,
            ..hook(200, "/root")
        };
        assert_eq!(folders(&entries, &[root]), [some("/root")]);
        assert_eq!(folders(&entries, &[hook(200, "/home/sam/web")]), [None]);
    }

    #[test]
    fn gives_no_folder_without_a_command() {
        let entries = [timed(clocks(205), entry(Some(1000), None))];
        let empty = HookLine {
            command: Vec::new(),
            ..hook(200, "/home/sam/web")
        };
        assert_eq!(folders(&entries, &[empty]), [None]);
    }

    fn pair(logged: &str, typed: &[u8]) -> Option<String> {
        let entries = [timed(clocks(205), entry(Some(1000), Some(logged)))];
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

    /// Apt 2.8 leaves a space at the end when it cuts in an argument that is
    /// not the last one.
    #[test]
    fn accepts_a_command_that_apt_cut_and_ended_with_a_space() {
        let typed = format!("apt-get -o A::B={} install -y jq", "x".repeat(500));
        let logged = format!("{} ", typed.get(..398).unwrap());
        assert_eq!(pair(&logged, typed.as_bytes()), some("/home/sam/web"));
    }

    #[test]
    fn ignores_no_space_of_a_command_too_short_to_be_cut() {
        assert_eq!(pair("apt install a ", b"apt install abc"), None);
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
    fn accepts_a_command_cut_inside_a_character_and_ended_with_a_space() {
        let typed = format!("apt install {}é rest", "a".repeat(100));
        let cut = String::from_utf8_lossy(typed.as_bytes().get(..113).unwrap()).into_owned();
        assert_eq!(
            pair(&format!("{cut} "), typed.as_bytes()),
            some("/home/sam/web")
        );
    }

    /// Apt cuts at most one character in half. Trimming every unreadable
    /// character would leave less of the command than apt logged.
    #[test]
    fn ignores_no_more_than_one_half_character_of_a_cut_command() {
        let logged = format!("apt-get -o A::B={}", "\u{fffd}".repeat(40));
        assert_eq!(
            pair(&logged, b"apt-get -o A::B=other install -y curl"),
            None
        );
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
        // A line that shows a later second than apt did is not the entry's.
        let line = hook_in(118_001, -18_000, "/home/sam/web");
        assert_eq!(folders(&entries, &[line]), [None]);
    }

    #[test]
    fn an_offset_of_zero_is_not_unknown() {
        // A computer five hours behind UTC reads apt's text as 18 000 later.
        let entries = [timed(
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
        for written in [99_998, 117_998] {
            assert_eq!(
                match_folders(&entries, &[unzoned(written, "/home/sam/web")]),
                [matched(None, 118_000, None)]
            );
        }
    }

    #[test]
    fn keeps_the_converted_time_without_a_match() {
        let entries = [timed(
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
        let entries = [timed(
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
        assert_eq!(
            folders(&entries, &[unzoned(99_998, "/home/sam/web")]),
            [None]
        );
    }

    #[test]
    fn gives_neither_folder_nor_time_from_a_line_without_an_offset() {
        let entries = [at(205)];
        assert_eq!(
            match_folders(&entries, &[unzoned(200, "/home/sam/web")]),
            [matched(None, 205, None)]
        );
        assert_eq!(
            match_folders(&entries, &[hook(200, "/home/sam/web")]),
            [matched(Some("/home/sam/web"), 205, Some(0))]
        );
    }

    #[test]
    fn finds_both_folders_of_a_command_run_twice_in_an_hour() {
        let hooks = [
            hook(1_000, "/home/sam/a"),
            line_at(1_600, 900, "/home/sam/b"),
        ];
        assert_eq!(
            folders(&[at(1_002), placed(1_602, 0, 900)], &hooks),
            [some("/home/sam/a"), some("/home/sam/b")]
        );
    }

    /// Cases found in testing, after a move to another zone or a change of the
    /// clocks: the times of the hook's lines and apt's clock readings.
    #[test]
    fn gives_no_wrong_folder_or_time_in_the_reported_cases() {
        let shown = |wall: i64| {
            let clocks = Clocks {
                wall: Some(wall),
                local: Some(7),
            };
            timed(clocks, entry(Some(1000), Some("apt install jq")))
        };
        let removal = HookLine {
            command: b"apt remove jq".to_vec(),
            ..unzoned(1_773_485_400, "/home/sam/a")
        };
        // Lines without an offset, and a computer since moved two hours west.
        let hooks = [
            unzoned(1_773_482_400, "/home/sam/a"),
            removal,
            unzoned(1_773_489_600, "/home/sam/b"),
        ];
        let mut second = shown(1_773_489_600);
        second.entry.position = Some(900);
        let entries = [shown(1_773_482_400), second];
        for found in match_folders(&entries, &hooks) {
            assert_eq!(found, matched(None, 7, None));
        }
        // Never moved, the second pass of a repeated hour, no offsets.
        let hooks = [
            unzoned(1_793_509_800, "/home/sam/a"),
            unzoned(1_793_514_000, "/home/sam/b"),
        ];
        assert_eq!(
            match_folders(&[shown(1_793_496_000)], &hooks),
            [matched(None, 7, None)]
        );
        // Another run has an offset, and the own line has none.
        let hooks = [
            hook_in(1_773_480_600, 7_200, "/home/sam/a"),
            HookLine {
                position: Some(900),
                ..unzoned(1_773_489_600, "/home/sam/b")
            },
        ];
        let mut own = shown(1_773_489_600);
        own.entry.position = Some(900);
        assert_eq!(match_folders(&[own], &hooks), [matched(None, 7, None)]);
        // The own line is missing, and the computer moved.
        let hooks = [hook(1_773_482_400, "/home/sam/a")];
        let mut own = shown(1_773_484_200);
        own.entry.position = Some(900);
        assert_eq!(match_folders(&[own], &hooks), [matched(None, 7, None)]);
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
        let line = HookLine {
            position: Some(0),
            ..hook_in(written, offset, "/home/sam/web")
        };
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
        let second_place = logged_entry("2026-11-01  01:30:00", "apt install jq", &["jq"]).len();
        scratch.write("apt/history.log", log);
        // 05:30 and then 06:20 in UTC.
        let first = 1_793_511_000;
        let second = 1_793_514_000;
        let line = |time, offset, place: usize, folder| HookLine {
            position: u64::try_from(place).ok(),
            ..hook_in(time, offset, folder)
        };
        let mut lines = line(first - 2, -14_400, 0, "/home/sam/first").encode();
        lines.extend(line(second - 2, -18_000, second_place, "/home/sam/second").encode());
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
    fn takes_nothing_from_a_logged_line_without_an_offset() {
        let (scratch, paths, mut store) = sources();
        let time = store.to_epoch("2026-03-14 10:20:30").unwrap().unwrap();
        let line = format!(
            "3\t{}\t\t1000\t0\t/home/sam/web\tapt install jq\n",
            time - 2
        );
        scratch.write("hook.log", line);
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        let saved = store.diary().unwrap().remove(0);
        assert_eq!(saved.folder, None);
        assert_eq!(saved.time, Some(time));
        assert_eq!(saved.utc_offset, None);
    }

    #[test]
    fn counts_the_lines_of_older_hooks_as_damaged() {
        let (scratch, paths, mut store) = sources();
        let time = store.to_epoch("2026-03-14 10:20:30").unwrap().unwrap();
        let lines = format!(
            "1\t{time}\t1000\t/home/sam/web\tapt install jq\n\
             2\t{time}\t0\t1000\t/home/sam/web\tapt install jq\n"
        );
        scratch.write("hook.log", lines);
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 2, 0));
        assert_eq!(store.diary().unwrap()[0].folder, None);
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

    /// An `apt upgrade` of sam's that installed nothing.
    fn upgraded_only(start: &str) -> String {
        format!(
            "\nStart-Date: {start}\nCommandline: apt upgrade\nRequested-By: sam (1000)\n\
             Upgrade: curl:amd64 (1.0-1, 1.0-2)\nEnd-Date: {start}\n"
        )
    }

    /// The folder of `sl`, which a second `apt upgrade` installed, with a hook
    /// line for each of the `runs` of apt that had one.
    fn folder_after_an_upgrade(runs: &[(&str, &str)]) -> Option<String> {
        let (scratch, paths, mut store) = sources();
        let log = upgraded_only("2026-03-14  10:00:00")
            + &logged_entry("2026-03-14  10:10:00", "apt upgrade", &["sl"]);
        scratch.write("apt/history.log", log);
        let lines: Vec<u8> = runs
            .iter()
            .flat_map(|(start, folder)| {
                let time = store.read_as_utc(start).unwrap().unwrap();
                // Each run's entry is where its line says.
                let place = if start.ends_with("10:00:00") {
                    0
                } else {
                    upgraded_only("2026-03-14  10:00:00").len()
                };
                let mut line = line_at(time, u64::try_from(place).unwrap(), folder);
                line.command = b"apt upgrade".to_vec();
                line.encode()
            })
            .collect();
        scratch.write("hook.log", lines);
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        assert_eq!(packages(&store), [("sl".to_string(), Source::AptLog)]);
        store.diary().unwrap().remove(0).folder
    }

    #[test]
    fn a_run_that_installed_nothing_uses_up_its_line() {
        let first = ("2026-03-14 10:00:00", "/home/sam/a");
        let second = ("2026-03-14 10:10:00", "/home/sam/b");
        assert_eq!(folder_after_an_upgrade(&[first]), None);
        assert_eq!(
            folder_after_an_upgrade(&[first, second]),
            some("/home/sam/b")
        );
    }

    #[test]
    fn makes_one_row_of_a_name_repeated_in_a_command() {
        let typed = |time: i64| Typed {
            time: Some(time),
            command: "apt install jq sl jq jq".to_string(),
            packages: ["jq", "sl", "jq", "jq"].map(String::from).to_vec(),
        };
        let installed = names(&["jq", "sl"]);
        let rows = typed_installs(vec![typed(1), typed(2)], &installed, &names(&[]));
        let rows: Vec<(&str, Option<i64>)> = rows
            .iter()
            .map(|row| (row.package.as_str(), row.time))
            .collect();
        assert_eq!(
            rows,
            [
                ("jq", Some(1)),
                ("sl", Some(1)),
                ("jq", Some(2)),
                ("sl", Some(2))
            ]
        );
    }

    /// Apt's logs as apt writes them, oldest first, and the hook's lines of
    /// some of their runs.
    #[derive(Default)]
    struct Machine {
        /// What is in each log.
        logs: Vec<String>,
        hooks: Vec<u8>,
    }

    impl Machine {
        fn new() -> Machine {
            Machine {
                logs: vec![String::new()],
                hooks: Vec::new(),
            }
        }

        fn rotate(&mut self) {
            self.logs.push(String::new());
        }

        /// The hook of a run of `command` from `folder`, at `time` of 14 March.
        fn hook(&mut self, store: &Store, time: &str, command: &str, folder: &str) {
            let time = store
                .read_as_utc(&format!("2026-03-14 {time}"))
                .unwrap()
                .unwrap();
            let place = self.logs.last().unwrap().len();
            let line = HookLine {
                command: command.as_bytes().to_vec(),
                ..line_at(time, u64::try_from(place).unwrap(), folder)
            };
            self.hooks.extend(line.encode());
        }

        /// The entry that apt then adds, which installs `package`.
        fn entry(&mut self, time: &str, command: &str, package: &str) {
            let start = format!("2026-03-14  {time}");
            let entry = logged_entry(&start, command, &[package]);
            self.logs.last_mut().unwrap().push_str(&entry);
        }

        fn run(&mut self, store: &Store, time: &str, command: &str, folder: &str, package: &str) {
            self.hook(store, time, command, folder);
            self.entry(time, command, package);
        }

        /// Imports the files and gives each package and its folder.
        fn import(
            &self,
            scratch: &Scratch,
            paths: &Paths,
            store: &mut Store,
        ) -> Vec<(String, Option<String>)> {
            for (age, log) in self.logs.iter().rev().enumerate() {
                let name = if age == 0 {
                    "apt/history.log".to_string()
                } else {
                    format!("apt/history.log.{age}")
                };
                scratch.write(&name, log);
            }
            scratch.write("hook.log", &self.hooks);
            refresh(store, paths).unwrap();
            let mut found: Vec<(String, Option<String>)> = store
                .diary()
                .unwrap()
                .into_iter()
                .map(|install| (install.package, install.folder))
                .collect();
            found.sort();
            found
        }
    }

    fn found(rows: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        rows.iter()
            .map(|&(package, folder)| (package.to_string(), folder.map(str::to_string)))
            .collect()
    }

    const WEB: Option<&str> = Some("/home/sam/web");
    const API: Option<&str> = Some("/home/sam/api");

    /// Two runs in one second: both were right before there were quick runs, but
    /// one was unknown.
    #[test]
    fn gives_runs_in_one_second_their_own_folders_beside_another_command() {
        let (scratch, paths, mut store) = sources();
        let mut machine = Machine::new();
        machine.run(&store, "10:20:30", "apt install jq", "/home/sam/web", "jq");
        machine.run(&store, "10:20:30", "apt install sl", "/home/sam/api", "sl");
        assert_eq!(
            machine.import(&scratch, &paths, &mut store),
            found(&[("jq", WEB), ("sl", API)])
        );
    }

    /// One was given the other's folder.
    #[test]
    fn gives_one_command_run_twice_in_a_second_no_wrong_folder() {
        let (scratch, paths, mut store) = sources();
        let mut machine = Machine::new();
        machine.run(&store, "10:20:30", "apt install jq", "/home/sam/web", "jq");
        machine.run(&store, "10:20:30", "apt install jq", "/home/sam/api", "sl");
        assert_eq!(
            machine.import(&scratch, &paths, &mut store),
            found(&[("jq", WEB), ("sl", API)])
        );
        // A second import adds nothing.
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (0, 0, 0));
    }

    /// Both logs have an entry at 0, each with a line of its own second, so
    /// those two are unknown. The others are not.
    #[test]
    fn finds_the_folders_on_both_sides_of_a_new_log() {
        let (scratch, paths, mut store) = sources();
        let mut machine = Machine::new();
        machine.run(&store, "10:00:00", "apt install jq", "/home/sam/web", "jq");
        machine.run(&store, "10:10:00", "apt install sl", "/home/sam/web", "sl");
        machine.rotate();
        machine.run(
            &store,
            "11:00:00",
            "apt install jq",
            "/home/sam/api",
            "tree",
        );
        machine.run(
            &store,
            "11:10:00",
            "apt install jq",
            "/home/sam/api",
            "curl",
        );
        assert_eq!(
            machine.import(&scratch, &paths, &mut store),
            found(&[("curl", API), ("jq", None), ("sl", WEB), ("tree", None)])
        );
    }

    /// The first entries of two logs are at one place. Less than two days apart,
    /// the older one could be either run's, and the newer one has two lines.
    #[test]
    fn gives_no_wrong_folder_to_the_first_entries_of_two_logs() {
        // The same command, another one, and unattended upgrades, which have no
        // line.
        for (second, has_a_line) in [
            ("apt install jq", true),
            ("apt install sl", true),
            ("/usr/bin/unattended-upgrade", false),
        ] {
            let (scratch, paths, mut store) = sources();
            let mut machine = Machine::new();
            machine.run(&store, "10:00:00", "apt install jq", "/home/sam/web", "jq");
            machine.rotate();
            if has_a_line {
                machine.hook(&store, "10:05:00", second, "/home/sam/api");
            }
            machine.entry("10:05:00", second, "sl");
            assert_eq!(
                machine.import(&scratch, &paths, &mut store),
                found(&[("jq", None), ("sl", None)]),
                "{second}"
            );
        }
    }

    /// Apt goes on writing into the old log, so the next run is at position 0,
    /// as is the first entry of the old one. It is unknown only if those two are
    /// less than two days apart.
    #[test]
    fn finds_the_folder_after_a_log_was_changed_during_an_install() {
        for (first_day, found_after) in [("2026-02-14", WEB), ("2026-03-14", None)] {
            let (scratch, paths, mut store) = sources();
            let at = |start: &str| store.read_as_utc(start).unwrap().unwrap();
            let first = format!("{first_day} 09:00:00");
            let older = logged_entry(&first.replace(' ', "  "), "apt install jq", &["first"]);
            let during = logged_entry("2026-03-14  10:00:00", "apt install jq", &["during"]);
            let after = logged_entry("2026-03-14  10:20:00", "apt install jq", &["after"]);
            let place = u64::try_from(older.len()).unwrap();
            let lines = [
                line_at(at(&first), 0, "/home/sam/web"),
                line_at(at("2026-03-14 10:00:00"), place, "/home/sam/web"),
                line_at(at("2026-03-14 10:20:00"), 0, "/home/sam/web"),
            ];
            scratch.write("apt/history.log.1", older + &during);
            scratch.write("apt/history.log", after);
            let lines: Vec<u8> = lines.iter().flat_map(HookLine::encode).collect();
            scratch.write("hook.log", lines);
            refresh(&mut store, &paths).unwrap();
            let folder = |package| store.history(package).unwrap().remove(0).folder;
            assert_eq!(folder("during"), some("/home/sam/web"), "{first_day}");
            assert_eq!(folder("after").as_deref(), found_after, "{first_day}");
        }
    }

    /// What can be left of an entry of 10:00:00: apt stopped while writing it,
    /// or the file damaged.
    const DAMAGED: [&str; 4] = [
        "\nStart-Date: 2026-03-14  10:00:00\nCommandline: apt ins",
        "\nStart-Date: 2026-03-14  10:00:00\nCommandline: apt install jq\n\
         Requested-By: sam (1000)\n",
        "\nStart-Date: 2026-03-14  10:00:00\nCommandline: apt install jq\n\
         Requested-By: sam (1000)\nInstall: jq:amd64 (1.0\n",
        "\nStart-Date: 2026-03-14  10:00:00\nCommandline: apt install jq\n\
         Commandline: apt install jq\nInstall: jq:amd64 (1.0-1)\n",
    ];

    /// A run left a damaged entry at the start of a log. The log was then
    /// changed between another run's hook and its entry.
    #[test]
    fn a_damaged_entry_keeps_its_line_from_a_run_at_its_place() {
        for damaged in DAMAGED {
            let (scratch, paths, mut store) = sources();
            let mut machine = Machine::new();
            machine.hook(&store, "10:00:00", "apt install jq", "/home/sam/web");
            machine.logs[0].push_str(damaged);
            machine.hook(&store, "10:05:00", "apt install jq", "/home/sam/api");
            machine.rotate();
            machine.entry("10:05:00", "apt install jq", "jq");
            assert_eq!(
                machine.import(&scratch, &paths, &mut store),
                found(&[("jq", None)]),
                "{damaged:?}"
            );
            // Once, as before, and there is no row for it.
            assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (0, 1, 0));
        }
    }

    /// Rule 2b. Without the damaged entry the line could be no other's.
    #[test]
    fn a_damaged_entry_puts_one_at_the_same_byte_of_another_log_in_doubt() {
        for (damaged, its_folder) in [(DAMAGED[2], None), ("", WEB)] {
            let (scratch, paths, mut store) = sources();
            let mut machine = Machine::new();
            machine.entry("09:00:00", "apt install jq", "first");
            machine.logs[0].push_str(damaged);
            machine.rotate();
            machine.entry("10:30:00", "apt install jq", "other");
            machine.run(&store, "11:00:00", "apt install jq", "/home/sam/web", "jq");
            let rows = machine.import(&scratch, &paths, &mut store);
            assert_eq!(rows[1], found(&[("jq", its_folder)])[0], "{damaged:?}");
        }
    }

    /// Rule 2c.
    #[test]
    fn a_damaged_first_entry_of_a_newer_log_puts_its_second_in_doubt() {
        for (damaged, its_folder) in [(DAMAGED[1], None), ("", WEB)] {
            let (scratch, paths, mut store) = sources();
            let mut machine = Machine::new();
            machine.entry("09:00:00", "apt install jq", "first");
            machine.run(&store, "10:00:00", "apt install jq", "/home/sam/web", "jq");
            machine.rotate();
            machine.logs[1].push_str(damaged);
            let rows = machine.import(&scratch, &paths, &mut store);
            assert_eq!(rows[1], found(&[("jq", its_folder)])[0], "{damaged:?}");
        }
    }

    #[test]
    fn gives_a_stopped_runs_line_to_no_run_whose_own_lacks_a_fact() {
        for lacking in ["", "\t0\t"] {
            let (scratch, paths, mut store) = sources();
            let mut machine = Machine::new();
            machine.hook(&store, "10:00:00", "apt install jq", "/home/sam/web");
            let time = store.read_as_utc("2026-03-14 10:01:00").unwrap().unwrap();
            let line = if lacking.is_empty() {
                // No position.
                format!("3\t{time}\t0\t1000\t\t/home/sam/api\tapt install jq\n")
            } else {
                format!("3\t{time}\t\t1000\t0\t/home/sam/api\tapt install jq\n")
            };
            machine.hooks.extend_from_slice(line.as_bytes());
            machine.entry("10:01:00", "apt install jq", "jq");
            assert_eq!(
                machine.import(&scratch, &paths, &mut store),
                found(&[("jq", None)])
            );
        }
    }

    /// Aptitude writes no command.
    #[test]
    fn gives_no_folder_to_an_entry_without_a_command() {
        let (scratch, paths, mut store) = sources();
        let mut machine = Machine::new();
        machine.hook(&store, "10:00:00", "aptitude install jq", "/home/sam/web");
        machine.logs[0].push_str(
            "\nStart-Date: 2026-03-14  10:00:00\nInstall: jq:amd64 (1.0-1)\n\
             End-Date: 2026-03-14  10:00:01\n",
        );
        assert_eq!(
            machine.import(&scratch, &paths, &mut store),
            found(&[("jq", None)])
        );
    }

    /// Text that is not UTF-8 becomes longer when read, and must not move what
    /// comes after it.
    #[test]
    fn finds_the_folder_after_bytes_that_are_not_utf8() {
        let (scratch, paths, mut store) = sources();
        let before =
            b"\nStart-Date: 2026-03-14  09:00:00\nCommandline: apt install ./\xff\xfe.deb\n\
                       Install: odd:amd64 (1)\n";
        let time = store.read_as_utc("2026-03-14 10:20:30").unwrap().unwrap();
        let place = u64::try_from(before.len()).unwrap();
        let log = [&before[..], jq().as_bytes()].concat();
        scratch.write("apt/history.log", log);
        scratch.write("hook.log", line_at(time, place, "/home/sam/web").encode());
        refresh(&mut store, &paths).unwrap();
        assert_eq!(
            store.history("jq").unwrap()[0].folder,
            some("/home/sam/web")
        );
    }

    /// While logrotate compresses a log, both files are there, one half written.
    #[test]
    fn reads_a_log_that_is_being_compressed_once() {
        let (scratch, paths, mut store) = sources();
        scratch.write("apt/history.log", "");
        scratch.write("apt/history.log.1", jq());
        scratch.write("apt/history.log.1.gz", b"\x1f\x8b\x08");
        scratch.write("hook.log", jq_line(&store));
        assert_eq!(counts(&refresh(&mut store, &paths).unwrap()), (1, 0, 0));
        assert_eq!(store.diary().unwrap()[0].folder, some("/home/sam/web"));
    }

    /// And the plain one can go between the listing and the reading.
    #[test]
    fn reads_the_compressed_log_if_the_plain_one_has_gone() {
        let scratch = Scratch::new();
        gzip(&scratch, "history.log.1", &jq());
        let plain = scratch.path().join("history.log.1");
        assert_eq!(read_log(&plain).unwrap(), jq().into_bytes());
        // With neither, the error names the log that was looked for.
        let gone = scratch.path().join("history.log.2");
        let error = read_log(&gone).unwrap_err().to_string();
        assert!(error.contains("history.log.2"), "{error}");
        assert!(!error.contains(".gz"), "{error}");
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
            installer_status: std::path::PathBuf::new(),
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

    /// Warnings name the files that could not be read.
    #[test]
    fn warnings_write_out_control_characters_of_a_path() {
        let (scratch, mut paths, mut store) = sources();
        let odd = scratch.path().join("\u{1b}[2J\n");
        // None of them is there, and then the log folder is there but empty.
        paths.apt_logs = odd.join("apt");
        paths.hook_log = odd.join("hook.log");
        paths.bash_history = odd.join("history");
        for round in 0..3 {
            let report = import_all(&mut store, &paths, &names(&["jq"])).unwrap();
            assert_eq!(report.warnings.len(), 3, "{:?}", report.warnings);
            for warning in &report.warnings {
                assert!(warning.contains("\\u{1b}[2J\\n"), "{warning:?}");
                assert!(!warning.contains(char::is_control), "{warning:?}");
            }
            if round == 0 {
                fs::create_dir_all(&paths.apt_logs).unwrap();
            } else {
                // A folder cannot be read as a file.
                fs::create_dir_all(&paths.hook_log).unwrap();
            }
        }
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
        line_at(time, 0, "/home/sam/web").encode()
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
                utc_offset: Some(0),
                command: Some("apt install jq".to_string()),
                folder: some("/home/sam/web"),
                uid: Some(1000),
                automatic: Some(false),
                failed: Some(false),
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

    /// A copy of a log in its older name. From the entry's own second, the line
    /// could be either one's, as at the start of any two logs.
    #[test]
    fn keeps_the_folder_of_an_entry_that_is_in_two_logs() {
        let (scratch, paths, mut store) = sources();
        scratch.write("apt/history.log.1", jq());
        let time = store.to_epoch("2026-03-14 10:20:30").unwrap().unwrap();
        scratch.write("hook.log", line_at(time - 1, 0, "/home/sam/web").encode());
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
                failed: None,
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
            installer_status: std::path::PathBuf::new(),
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
        let line = HookLine {
            position: Some(0),
            ..hook_in(1_773_463_828, 19_800, "/home/sam/web")
        }
        .encode();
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

    /// Random histories of one computer, in which what is true is known. The
    /// logs are looked at after every single event, in two ways: saving each
    /// time, where a saved folder is never replaced, and with nothing saved, as
    /// in a first import.
    mod histories {
        use std::collections::BTreeMap;
        use std::fmt::Write as _;

        use hook::HookLine;

        use super::super::{Clocks, Matched, Paths, Timed, match_folders, refresh};
        use crate::apt_log::{self, Entry};
        use crate::random::Random;
        use crate::scratch::Scratch;
        use crate::store::Store;

        /// What can happen, each with its chance in percent.
        #[derive(Clone, Copy, Default)]
        struct Chances {
            /// A run that is stopped between its hook and apt's entry.
            stopped: usize,
            /// A new log between two runs, and between a hook and its entry.
            new_log: usize,
            new_log_in_a_run: usize,
            /// Runs of other programs, which have no line.
            other_programs: usize,
            failed_hook: usize,
            clock_back: usize,
            clock_back_in_a_run: usize,
            no_offset: usize,
            no_position: usize,
            /// The zone or summer time changes.
            zone: usize,
            /// Apt stops while writing its entry, after the line with its start.
            cut: usize,
        }

        struct Ran {
            log: usize,
            position: u64,
            wall: i64,
            command: Option<&'static str>,
            /// The run of this computer's hook that it was, which installed a
            /// package. `None` for another program.
            run: Option<usize>,
            /// How much of the entry was written, if not all of it.
            cut: Option<usize>,
        }

        #[derive(Default)]
        struct World {
            entries: Vec<Ran>,
            lines: Vec<HookLine>,
            logs: usize,
        }

        const COMMANDS: [&str; 3] = ["apt install jq", "apt install sl", "apt install tree"];

        /// 1 January 2026, in seconds since 1970.
        const NEW_YEAR: i64 = 1_767_225_600;

        fn folder_of(run: usize) -> String {
            format!("/run/{run}")
        }

        /// What apt writes for a clock reading in the first months of 2026.
        fn date(wall: i64) -> String {
            let since = wall.saturating_sub(NEW_YEAR);
            let (mut day, mut month) = (since.div_euclid(86_400), 1_u32);
            for length in [31, 28, 31, 30] {
                if day < length {
                    break;
                }
                day = day.saturating_sub(length);
                month = month.saturating_add(1);
            }
            let second = since.rem_euclid(86_400);
            format!(
                "2026-{month:02}-{:02}  {:02}:{:02}:{:02}",
                day.saturating_add(1),
                second / 3_600,
                second / 60 % 60,
                second % 60
            )
        }

        fn entry_text(ran: &Ran) -> String {
            let mut text = format!("\nStart-Date: {}\n", date(ran.wall));
            if let Some(command) = ran.command {
                writeln!(text, "Commandline: {command}").unwrap();
            }
            let package = ran.run.map_or("other".to_string(), |run| format!("p{run}"));
            writeln!(
                text,
                "Requested-By: sam (1000)\nInstall: {package}:amd64 (1.0-1)\nEnd-Date: {}",
                date(ran.wall)
            )
            .unwrap();
            if let Some(length) = ran.cut {
                text.truncate(length);
            }
            text
        }

        fn pick<T: Copy>(random: &mut Random, from: &[T]) -> T {
            from[random.below(from.len())]
        }

        fn chance(random: &mut Random, percent: usize) -> bool {
            random.below(100) < percent
        }

        /// How long passes, in thousandths of a second: between two runs, and
        /// between a hook and apt's entry. In the first of each pair, runs
        /// follow each other quickly.
        const BETWEEN: [&[i64]; 2] = [
            &[10, 50, 200, 400, 800],
            &[
                300,
                1_000,
                3_000,
                60_000,
                1_900_000,
                4_000_000,
                90_000_000,
                170_000_000,
                300_000_000,
            ],
        ];
        const WITHIN: [&[i64]; 2] = [
            &[10, 50, 200, 400],
            &[
                100,
                500,
                2_000,
                1_860_000,
                4_000_000,
                40_000_000,
                100_000_000,
            ],
        ];

        /// The computer as a history goes on. Times are in thousandths of a
        /// second.
        struct Computer {
            world: World,
            /// The true time, and how far off the clock has been set.
            now: i64,
            step: i64,
            offset: i32,
            /// The size of the newest log.
            position: u64,
            /// Where to cut the next entry.
            cut: Option<usize>,
        }

        impl Computer {
            /// What the clock shows in UTC, in whole seconds.
            fn utc(&self) -> i64 {
                self.now.saturating_add(self.step).div_euclid(1_000)
            }

            fn pass(&mut self, random: &mut Random, lengths: &[i64]) {
                self.now = self.now.saturating_add(pick(random, lengths));
            }

            fn new_log(&mut self) {
                self.world.logs = self.world.logs.saturating_add(1);
                self.position = 0;
            }

            fn set_back(&mut self, random: &mut Random, lengths: &[i64]) {
                self.step = self.step.saturating_sub(pick(random, lengths));
            }

            /// Apt adds an entry.
            fn add(&mut self, command: Option<&'static str>, run: Option<usize>) {
                let mut ran = Ran {
                    log: self.world.logs,
                    position: self.position,
                    wall: self.utc().saturating_add(i64::from(self.offset)),
                    command,
                    run,
                    cut: None,
                };
                if let Some(at) = self.cut.take() {
                    // Anywhere from the end of the start line to the last package.
                    let text = entry_text(&ran);
                    let from = text.match_indices('\n').nth(1).unwrap().0;
                    let to = text.find("(1.0-1)").unwrap();
                    let after = at.checked_rem(to.saturating_sub(from)).unwrap();
                    ran.cut = Some(from.saturating_add(after));
                }
                let length = u64::try_from(entry_text(&ran).len()).unwrap();
                self.position = self.position.saturating_add(length);
                self.world.entries.push(ran);
            }

            /// The hook writes its line, if it does not fail.
            fn hook(&mut self, random: &mut Random, chances: Chances, run: usize, command: &str) {
                if chance(random, chances.failed_hook) {
                    return;
                }
                let no_position = chance(random, chances.no_position);
                let no_offset = chance(random, chances.no_offset);
                self.world.lines.push(HookLine {
                    time: self.utc(),
                    offset: (!no_offset).then_some(self.offset),
                    uid: 1000,
                    position: (!no_position).then_some(self.position),
                    folder: folder_of(run).into_bytes(),
                    command: command.as_bytes().to_vec(),
                });
            }
        }

        /// Makes a history and calls `look` after each event.
        fn history(random: &mut Random, chances: Chances, mut look: impl FnMut(&World)) -> World {
            let commands = pick(random, &[1, 1, 2, 3]);
            let mut computer = Computer {
                world: World::default(),
                now: NEW_YEAR.saturating_add(1_000_000).saturating_mul(1_000),
                step: 0,
                offset: pick(random, &[0, 0, -34_200, 20_700]),
                position: 0,
                cut: None,
            };
            let slow = usize::from(!chance(random, 60));
            for run in 0..random.below(6).saturating_add(2) {
                computer.pass(random, BETWEEN[slow]);
                if chance(random, chances.new_log) {
                    computer.new_log();
                }
                if chance(random, chances.clock_back) {
                    computer.set_back(random, &[300, 1_000, 3_000, 60_000, 3_600_000]);
                }
                if chance(random, chances.zone) {
                    let change = pick(random, &[-3_600, 3_600]);
                    computer.offset = computer.offset.saturating_add(change);
                }
                if chance(random, chances.other_programs) {
                    computer.add(pick(random, &[None, Some("apt install other")]), None);
                    computer.pass(random, &[50, 300, 2_000]);
                }
                let command = COMMANDS[random.below(commands)];
                computer.hook(random, chances, run, command);
                look(&computer.world);
                if chance(random, chances.stopped) {
                    continue;
                }
                computer.pass(random, WITHIN[slow]);
                if chance(random, chances.clock_back_in_a_run) {
                    computer.set_back(random, &[300, 1_000, 3_000, 60_000]);
                }
                if chance(random, chances.new_log_in_a_run) {
                    computer.new_log();
                }
                if chance(random, chances.cut) {
                    computer.cut = Some(random.below(1_000));
                }
                computer.add(Some(command), Some(run));
                look(&computer.world);
                computer.pass(random, &[10, 50, 200]);
            }
            computer.world
        }

        /// The entry as the parser reads what apt wrote of it, at its place in the
        /// log.
        fn read(ran: &Ran) -> Entry {
            let parsed = apt_log::parse(entry_text(ran).as_bytes());
            let mut entry = parsed
                .entries
                .into_iter()
                .chain(parsed.damaged)
                .next()
                .unwrap();
            entry.position = Some(ran.position);
            entry
        }

        fn matched(world: &World) -> Vec<Matched> {
            let entries: Vec<Timed> = world
                .entries
                .iter()
                .map(|ran| Timed {
                    log: ran.log,
                    clocks: Clocks {
                        wall: Some(ran.wall),
                        local: Some(ran.wall),
                    },
                    entry: read(ran),
                })
                .collect();
            match_folders(&entries, &world.lines)
        }

        #[derive(Debug, Default)]
        struct Count {
            installs: usize,
            /// Installs whose folder was saved.
            found: usize,
            saved_wrong: usize,
            /// Wrong among the answers of every look with nothing saved.
            fresh_wrong: usize,
        }

        fn is_wrong(ran: &Ran, folder: &str) -> bool {
            ran.run.map(folder_of).as_deref() != Some(folder)
        }

        fn count(seed: u64, histories: u32, chances: Chances) -> Count {
            let mut random = Random(seed);
            let mut count = Count::default();
            for _ in 0..histories {
                let mut saved: BTreeMap<usize, String> = BTreeMap::new();
                let world = history(&mut random, chances, |world| {
                    for (number, found) in matched(world).into_iter().enumerate() {
                        if let Some(folder) = found.folder {
                            let wrong = is_wrong(&world.entries[number], &folder);
                            count.fresh_wrong =
                                count.fresh_wrong.saturating_add(usize::from(wrong));
                            saved.entry(number).or_insert(folder);
                        }
                    }
                });
                for (number, ran) in world.entries.iter().enumerate() {
                    count.installs = count
                        .installs
                        .saturating_add(usize::from(ran.run.is_some() && ran.cut.is_none()));
                    if let Some(folder) = saved.get(&number) {
                        let wrong = is_wrong(ran, folder);
                        count.saved_wrong = count.saved_wrong.saturating_add(usize::from(wrong));
                        count.found = count.found.saturating_add(usize::from(!wrong));
                    }
                }
            }
            count
        }

        const SEED: u64 = 0x5eed_1234_abcd_0004;
        const HISTORIES: u32 = 500;

        /// No wrong folder, and at least `found` percent of the installs with
        /// their folder, so that a matcher that finds nothing fails.
        fn never_wrong(kinds: &[(&str, Chances, usize)]) {
            for &(kind, chances, found) in kinds {
                let count = count(SEED, HISTORIES, chances);
                assert_eq!(
                    (count.saved_wrong, count.fresh_wrong),
                    (0, 0),
                    "{kind}, seed {SEED:#x}: {count:?}"
                );
                assert!(
                    count.found.saturating_mul(100) >= count.installs.saturating_mul(found),
                    "{kind}, seed {SEED:#x}: {count:?}"
                );
            }
        }

        fn normal() -> Chances {
            Chances::default()
        }

        fn stopped() -> Chances {
            Chances {
                stopped: 30,
                ..normal()
            }
        }

        fn new_logs() -> Chances {
            Chances {
                new_log: 30,
                ..normal()
            }
        }

        #[test]
        fn what_happens_normally_never_gives_a_wrong_folder() {
            let both = Chances {
                new_log: 30,
                ..stopped()
            };
            never_wrong(&[
                ("nothing special", normal(), 99),
                ("stopped runs", stopped(), 88),
                ("new logs", new_logs(), 78),
                ("stopped runs and new logs", both, 68),
                (
                    "both, and other programs",
                    Chances {
                        other_programs: 30,
                        ..both
                    },
                    75,
                ),
            ]);
        }

        #[test]
        fn these_single_faults_never_give_a_wrong_folder() {
            never_wrong(&[
                (
                    "clock back between runs",
                    Chances {
                        clock_back: 30,
                        ..normal()
                    },
                    99,
                ),
                (
                    "clock back during a run",
                    Chances {
                        clock_back_in_a_run: 30,
                        ..normal()
                    },
                    78,
                ),
                (
                    "no offset",
                    Chances {
                        no_offset: 30,
                        new_log: 30,
                        ..stopped()
                    },
                    40,
                ),
                (
                    "no position",
                    Chances {
                        no_position: 30,
                        new_log: 30,
                        ..stopped()
                    },
                    30,
                ),
                (
                    "zone changes",
                    Chances {
                        zone: 30,
                        ..stopped()
                    },
                    88,
                ),
                (
                    "a new log during a run",
                    Chances {
                        new_log_in_a_run: 20,
                        ..stopped()
                    },
                    70,
                ),
                (
                    "stopped runs, and the clock back between them",
                    Chances {
                        clock_back: 30,
                        ..stopped()
                    },
                    88,
                ),
            ]);
        }

        #[test]
        fn cut_entries_never_give_a_wrong_folder() {
            let cut = Chances {
                cut: 30,
                ..normal()
            };
            never_wrong(&[
                ("cut entries", cut, 50),
                (
                    "cut entries, and a new log during a run",
                    Chances {
                        new_log_in_a_run: 20,
                        ..cut
                    },
                    40,
                ),
            ]);
        }

        /// The same histories as files, which apt would write, through the
        /// parser, the import and the database.
        #[test]
        fn written_logs_save_no_wrong_folder() {
            let chances = Chances {
                new_log: 30,
                other_programs: 30,
                cut: 20,
                ..stopped()
            };
            let mut random = Random(SEED);
            let (mut installs, mut found) = (0_usize, 0_usize);
            for number in 0..30 {
                let scratch = Scratch::new();
                let paths = Paths {
                    apt_logs: scratch.path().join("apt"),
                    hook_log: scratch.path().join("hook.log"),
                    bash_history: scratch.path().join("bash_history"),
                    database: scratch.path().join("why.db"),
                    installer_status: std::path::PathBuf::new(),
                };
                let mut kept = Store::open(&paths.database).unwrap();
                let mut look = 0_u32;
                let world = history(&mut random, chances, |world| {
                    write_files(&scratch, world);
                    look = look.saturating_add(1);
                    let fresh = scratch.path().join(format!("fresh-{look}.db"));
                    let mut fresh = Store::open(&fresh).unwrap();
                    for store in [&mut kept, &mut fresh] {
                        let cut = world.entries.iter().filter(|ran| ran.cut.is_some());
                        assert_eq!(refresh(store, &paths).unwrap().skipped, cut.count());
                        for row in store.diary().unwrap() {
                            let right = row.package.replace('p', "/run/");
                            assert!(
                                row.folder.is_none() || row.folder == Some(right),
                                "history {number}, seed {SEED:#x}: {row:?}"
                            );
                        }
                    }
                });
                installs = installs.saturating_add(
                    world
                        .entries
                        .iter()
                        .filter(|r| r.run.is_some() && r.cut.is_none())
                        .count(),
                );
                let rows = kept.diary().unwrap();
                found =
                    found.saturating_add(rows.iter().filter(|row| row.folder.is_some()).count());
            }
            assert!(
                found.saturating_mul(100) >= installs.saturating_mul(60),
                "{found} of {installs}"
            );
        }

        fn write_files(scratch: &Scratch, world: &World) {
            let mut logs = vec![String::new(); world.logs.saturating_add(1)];
            for ran in &world.entries {
                let log = &mut logs[ran.log];
                assert_eq!(u64::try_from(log.len()).unwrap(), ran.position);
                log.push_str(&entry_text(ran));
            }
            for (age, log) in logs.iter().rev().enumerate() {
                let name = if age == 0 {
                    "apt/history.log".to_string()
                } else {
                    format!("apt/history.log.{age}")
                };
                scratch.write(&name, log);
            }
            let lines: Vec<u8> = world.lines.iter().flat_map(HookLine::encode).collect();
            scratch.write("hook.log", lines);
        }
    }
}
