//! Reads apt's history log.

use std::borrow::Cow;

/// The fields apt writes in an entry.
const FIELDS: &[&str] = &[
    "Start-Date",
    "Commandline",
    "Requested-By",
    "Comment",
    "Install",
    "Reinstall",
    "Upgrade",
    "Downgrade",
    "Remove",
    "Purge",
    "Disappeared",
    "Error",
    "End-Date",
];

/// What an entry says it did to packages. Apt writes at least one of these, or
/// the end.
const ENOUGH: &[&str] = &[
    "Install",
    "Reinstall",
    "Upgrade",
    "Downgrade",
    "Remove",
    "Purge",
    "Disappeared",
    "End-Date",
];

/// The name of the first field of every entry.
const FIRST: &[u8] = b"Start-Date:";

/// One package that an entry says was installed.
#[derive(Debug, PartialEq)]
pub struct Installed {
    pub package: String,
    pub arch: String,
    pub version: String,
    /// Installed because another package needed it.
    pub automatic: bool,
}

/// One run of apt. Two are equal if they say the same, wherever they stand.
#[derive(Debug)]
pub struct Entry {
    /// Local time, as `2026-03-14 10:20:30`.
    pub start_local: String,
    pub command: Option<String>,
    /// The user who asked, if apt recorded one.
    pub uid: Option<u32>,
    /// The size of the log in bytes when apt began to write this entry: the
    /// place of the line break before its first line. `None` if there is none.
    pub position: Option<u64>,
    /// Empty if it only upgraded, removed or reinstalled.
    pub installed: Vec<Installed>,
    /// Whether apt logged an error. `None` while the entry has neither one nor
    /// its end, as while apt is still at work.
    pub failed: Option<bool>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Entry) -> bool {
        // Named one by one, so that a new field is not left out by accident.
        let Entry {
            start_local,
            command,
            uid,
            position: _,
            installed,
            failed,
        } = self;
        *start_local == other.start_local
            && *command == other.command
            && *uid == other.uid
            && *installed == other.installed
            && *failed == other.failed
    }
}

/// What a log held.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub entries: Vec<Entry>,
    /// How many entries were damaged and left out.
    pub skipped: usize,
    /// Those of them whose start could be read, with that and their place and no
    /// other fact. The matching needs to know that they are there.
    pub damaged: Vec<Entry>,
}

/// An entry that cannot be trusted.
struct Damaged;

/// Reads a whole history log. Bytes that are not UTF-8 become U+FFFD.
#[must_use]
pub fn parse(text: &[u8]) -> Parsed {
    let mut parsed = Parsed {
        entries: Vec::new(),
        skipped: 0,
        damaged: Vec::new(),
    };
    for block in blocks(text) {
        if let Ok(entry) = entry(&block) {
            parsed.entries.push(entry);
        } else {
            parsed.skipped = parsed.skipped.saturating_add(1);
            parsed.damaged.extend(standing(&block));
        }
    }
    parsed
}

/// The lines of one entry, or of something that is not one.
struct Block<'a> {
    /// The place in the log, in bytes, of the line break before its first line.
    before: Option<usize>,
    lines: Vec<Cow<'a, str>>,
}

/// Cuts a log at its blank lines, and before each line that begins an entry. An
/// entry that was never finished has no blank line after it.
fn blocks(text: &[u8]) -> Vec<Block<'_>> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut open = false;
    // Where the line begins, counted in the bytes of the file.
    let mut at: usize = 0;
    for raw in text.split_inclusive(|&byte| byte == b'\n') {
        let line = raw
            .strip_suffix(b"\n")
            .map_or(raw, |line| line.strip_suffix(b"\r").unwrap_or(line));
        let first = line.starts_with(FIRST);
        if line.is_empty() {
            open = false;
        } else {
            if first || !open {
                blocks.push(Block {
                    before: at.checked_sub(1),
                    lines: Vec::new(),
                });
                open = true;
            }
            if let Some(block) = blocks.last_mut() {
                block.lines.push(String::from_utf8_lossy(line));
            }
        }
        at = at.saturating_add(raw.len());
    }
    blocks
}

/// What a damaged entry still says for sure: when it started and where it
/// stands. `None` if its first line does not give a start.
fn standing(block: &Block) -> Option<Entry> {
    let first = block.lines.first()?.strip_prefix("Start-Date: ")?;
    Some(Entry {
        start_local: start(first)?,
        command: None,
        uid: None,
        position: place(block),
        installed: Vec::new(),
        failed: None,
    })
}

/// The position of the entry in a block.
fn place(block: &Block) -> Option<u64> {
    block.before.and_then(|before| u64::try_from(before).ok())
}

/// Reads the lines of one entry.
fn entry(block: &Block) -> Result<Entry, Damaged> {
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for line in &block.lines {
        let field = line
            .split_once(": ")
            .filter(|(name, _)| FIELDS.contains(name));
        if let Some((name, value)) = field {
            if fields.iter().any(|(seen, _)| *seen == name) {
                return Err(Damaged);
            }
            fields.push((name, value));
        }
    }
    if !fields.iter().any(|(name, _)| ENOUGH.contains(name)) {
        return Err(Damaged);
    }
    let value = |wanted: &str| {
        fields
            .iter()
            .find(|(name, _)| *name == wanted)
            .map(|&(_, value)| value)
    };
    let start_local = value("Start-Date").and_then(start).ok_or(Damaged)?;
    let installed = match value("Install") {
        Some(list) => installed(list).ok_or(Damaged)?,
        None => Vec::new(),
    };
    Ok(Entry {
        start_local,
        command: value("Commandline")
            .filter(|command| !command.is_empty())
            .map(str::to_string),
        uid: value("Requested-By").and_then(uid),
        // Stray text before an entry is a block of its own, so an entry's first
        // line is its `Start-Date`.
        position: place(block),
        installed,
        // Apt writes an error just before it writes the end.
        failed: match (value("Error"), value("End-Date")) {
            (Some(_), _) => Some(true),
            (None, Some(_)) => Some(false),
            (None, None) => None,
        },
    })
}

/// Turns `2026-03-14  10:20:30` into the same with one space.
fn start(value: &str) -> Option<String> {
    // Every digit of the value must be where this shape has a zero.
    let shape: String = value
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    (shape == "0000-00-00  00:00:00").then(|| value.replacen("  ", " ", 1))
}

/// The user ID in `name (1000)`.
fn uid(value: &str) -> Option<u32> {
    let (_, number) = value.strip_suffix(')')?.rsplit_once(" (")?;
    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// Reads `name:arch (version), name:arch (version, automatic)`.
fn installed(list: &str) -> Option<Vec<Installed>> {
    list.strip_suffix(')')?
        .split("), ")
        .map(|item| {
            let (name, version) = item.split_once(" (")?;
            let (package, arch) = name.split_once(':')?;
            let (version, automatic) = match version.strip_suffix(", automatic") {
                Some(version) => (version, true),
                None => (version, false),
            };
            // A version may hold a colon, after its epoch.
            let whole = |part: &str| !part.is_empty() && !part.contains([' ', ',', '(', ')']);
            let sound = whole(package) && whole(arch) && !arch.contains(':') && whole(version);
            sound.then(|| Installed {
                package: package.to_string(),
                arch: arch.to_string(),
                version: version.to_string(),
                automatic,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Entry, Installed, parse};

    const ENTRY: &str = "\
Start-Date: 2026-03-14  10:20:30
Commandline: apt install terraform
Requested-By: sam (1000)
Install: terraform:amd64 (1.16.1-1), libexample:amd64 (2.0+dfsg-1, automatic)
End-Date: 2026-03-14  10:20:43
";

    fn installed(package: &str, version: &str, automatic: bool) -> Installed {
        Installed {
            package: package.to_string(),
            arch: "amd64".to_string(),
            version: version.to_string(),
            automatic,
        }
    }

    fn only_entry(text: &[u8]) -> Entry {
        let mut parsed = parse(text);
        assert_eq!(parsed.skipped, 0);
        assert_eq!(parsed.entries.len(), 1);
        parsed.entries.remove(0)
    }

    #[test]
    fn reads_an_entry() {
        assert_eq!(
            only_entry(ENTRY.as_bytes()),
            Entry {
                start_local: "2026-03-14 10:20:30".to_string(),
                command: Some("apt install terraform".to_string()),
                uid: Some(1000),
                position: None,
                installed: vec![
                    installed("terraform", "1.16.1-1", false),
                    installed("libexample", "2.0+dfsg-1", true),
                ],
                failed: Some(false),
            }
        );
    }

    #[test]
    fn reads_entries_between_blank_lines() {
        let text = format!("\n{ENTRY}\n\n{ENTRY}");
        let parsed = parse(text.as_bytes());
        assert_eq!((parsed.entries.len(), parsed.skipped), (2, 0));
    }

    #[test]
    fn reads_epochs_and_windows_line_endings() {
        let text = ENTRY
            .replace("1.16.1-1", "2:1.16.1~rc1+really1.15-2")
            .replace('\n', "\r\n");
        let entry = only_entry(text.as_bytes());
        assert_eq!(entry.command.as_deref(), Some("apt install terraform"));
        assert_eq!(
            entry.installed,
            [
                installed("terraform", "2:1.16.1~rc1+really1.15-2", false),
                installed("libexample", "2.0+dfsg-1", true),
            ]
        );
    }

    #[test]
    fn keeps_missing_facts_unknown() {
        let entry =
            only_entry(b"Start-Date: 2026-03-14  10:20:30\nInstall: hello:amd64 (2.10-3)\n");
        assert_eq!((entry.command, entry.uid), (None, None));

        let entry = only_entry(
            b"Start-Date: 2026-03-14  10:20:30\nCommandline: \nInstall: hello:amd64 (2.10-3)\n",
        );
        assert_eq!(entry.command, None);
    }

    #[test]
    fn leaves_an_unreadable_user_unknown() {
        let users = [
            "sam",
            "sam (abc)",
            "sam (-1)",
            "sam (+1)",
            "sam (4294967296)",
            "sam (1000",
            "",
        ];
        for user in users {
            let text = ENTRY.replace("sam (1000)", user);
            assert_eq!(only_entry(text.as_bytes()).uid, None, "{user}");
        }
    }

    /// Each had its own line in the hook's log, and takes part in matching.
    #[test]
    fn keeps_entries_that_install_nothing() {
        for did in [
            "Upgrade: hello:amd64 (2.10-2, 2.10-3)",
            "Remove: hello:amd64 (2.10-3)",
            "Reinstall: hello:amd64 (2.10-3)",
        ] {
            let text = format!(
                "Start-Date: 2026-03-14  10:20:30\nCommandline: apt upgrade\n\
                 Requested-By: sam (1000)\n{did}\nEnd-Date: 2026-03-14  10:20:43\n"
            );
            assert_eq!(
                only_entry(text.as_bytes()),
                Entry {
                    start_local: "2026-03-14 10:20:30".to_string(),
                    command: Some("apt upgrade".to_string()),
                    uid: Some(1000),
                    position: None,
                    installed: Vec::new(),
                    failed: Some(false),
                },
                "{did}"
            );
        }
    }

    #[test]
    fn skips_and_counts_damage() {
        let text = format!(
            "Commandline: apt install lost\nInstall: lost:amd64 (1)\n\n\
             Start-Date: 2026-03-14  10:20:30\nInstall: broken(\n\n{ENTRY}"
        );
        let parsed = parse(text.as_bytes());
        assert_eq!(parsed.skipped, 2);
        assert_eq!(parsed.entries, parse(ENTRY.as_bytes()).entries);
    }

    #[test]
    fn counts_each_kind_of_damage() {
        let date = "Start-Date: 2026-03-14  10:20:30\n";
        let install = "Install: hello:amd64 (2.10-3)\n";
        let bad_dates = [
            "2026-03-14 10:20:30",
            "2026-03-14  10:20",
            "2026-03-14  10:20:30 ",
            "2026-3-14  10:20:30",
            "2026/03/14  10:20:30",
            "yesterday",
            "",
        ];
        let bad_lists = [
            "",
            "hello",
            "hello (2.10-3)",
            "hello:amd64",
            "hello:amd64 ()",
            "hello:amd64 (2.10-3",
            "hello:amd64 (2.10-3), ",
            "hello:amd64 (2.10-3, manual)",
            "hello:amd64 (2.10-3) world:amd64 (1)",
            ":amd64 (1)",
            "hello: (1)",
        ];
        let mut cases: Vec<String> = bad_dates
            .iter()
            .map(|bad| format!("Start-Date: {bad}\n{install}"))
            .collect();
        cases.extend(
            bad_lists
                .iter()
                .map(|bad| format!("{date}Install: {bad}\n")),
        );
        cases.extend([
            format!("{date}{install}{install}"),
            format!("{date}Commandline: a\nCommandline: b\n{install}"),
            format!("{date}Upgrade: a:amd64 (1, 2)\nUpgrade: b:amd64 (1, 2)\n"),
        ]);
        for case in cases {
            let parsed = parse(case.as_bytes());
            assert_eq!((parsed.entries.len(), parsed.skipped), (0, 1), "{case:?}");
        }
    }

    fn positions(text: &[u8]) -> Vec<Option<u64>> {
        parse(text)
            .entries
            .iter()
            .map(|entry| entry.position)
            .collect()
    }

    /// As apt writes it: a blank line and then the entry. The position is the
    /// size of the log before that.
    fn written(before: &[u8]) -> Vec<u8> {
        [before, b"\n", ENTRY.as_bytes()].concat()
    }

    #[test]
    fn gives_each_entry_the_size_of_the_log_before_it() {
        let first = written(b"");
        let second = written(&first);
        let third = written(&second);
        let size = |log: &[u8]| Some(u64::try_from(log.len()).unwrap());
        assert_eq!(positions(&third), [Some(0), size(&first), size(&second)]);
        // Without a line break before it, an entry has no position.
        assert_eq!(positions(ENTRY.as_bytes()), [None]);
    }

    /// The bytes of the file count, not those of the text read from it.
    #[test]
    fn counts_the_position_in_raw_bytes() {
        let odd = b"\nStart-Date: 2026-03-14  10:20:30\r\nCommandline: \xff\xfe\xc3\r\n\
                    Install: hello:amd64 (1)\r\n";
        let log = written(odd);
        let size = u64::try_from(odd.len()).unwrap();
        assert_eq!(positions(&log), [Some(0), Some(size)]);
        let crlf = ENTRY.replace('\n', "\r\n");
        let log = format!("\r\n{crlf}\r\n{crlf}");
        // The line break is the one byte just before `Start-Date`.
        let second = u64::try_from(2 + crlf.len() + 1).unwrap();
        assert_eq!(positions(log.as_bytes()), [Some(1), Some(second)]);
    }

    /// Apt can be stopped, or the disk full, at any byte of an entry. The next
    /// one begins with a line break wherever that left the file.
    #[test]
    fn finds_the_entry_after_one_that_was_cut_at_any_byte() {
        let whole = written(b"");
        for length in 0..=whole.len() {
            let before = whole.get(..length).unwrap();
            let parsed = parse(&written(before));
            let last = parsed.entries.last().unwrap();
            assert_eq!(
                (last.position, last.installed.len()),
                (Some(u64::try_from(length).unwrap()), 2),
                "cut at {length}"
            );
            // What was cut off is an entry, or damage, and never part of the
            // next one.
            assert!(
                parsed.entries.len() + parsed.skipped <= 2,
                "cut at {length}"
            );
        }
    }

    #[test]
    fn ends_an_entry_where_the_next_one_starts() {
        let date = "Start-Date: 2026-03-14  10:20:30\n";
        let cut = format!("\n{date}Commandline: apt install lost\n");
        let log = written(cut.as_bytes());
        let parsed = parse(&log);
        assert_eq!(parsed.skipped, 1);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].position,
            Some(u64::try_from(cut.len()).unwrap())
        );
    }

    #[test]
    fn counts_an_entry_with_neither_packages_nor_an_end_as_damaged() {
        let date = "Start-Date: 2026-03-14  10:20:30\nCommandline: apt upgrade\n";
        assert_eq!(parse(date.as_bytes()).skipped, 1);
        for enough in [
            "End-Date: 2026-03-14  10:20:30",
            "Install: a:amd64 (1)",
            "Reinstall: a:amd64 (1)",
            "Upgrade: a:amd64 (1, 2)",
            "Downgrade: a:amd64 (2, 1)",
            "Remove: a:amd64 (1)",
            "Purge: a:amd64 (1)",
            "Disappeared: a:amd64 (1)",
        ] {
            let parsed = parse(format!("{date}{enough}\n").as_bytes());
            assert_eq!((parsed.entries.len(), parsed.skipped), (1, 0), "{enough}");
        }
    }

    /// Stray text is damage of its own, and takes nothing from the entry after
    /// it.
    #[test]
    fn keeps_stray_text_apart_from_the_next_entry() {
        let parsed = parse(format!("stray text\n{ENTRY}").as_bytes());
        assert_eq!((parsed.entries.len(), parsed.skipped), (1, 1));
        assert_eq!(parsed.entries[0].position, Some(10));
    }

    #[test]
    fn reads_an_entry_longer_than_a_page() {
        let list = vec!["a:amd64 (1)"; 500].join(", ");
        let log = format!("\nStart-Date: 2026-03-14  10:20:30\nInstall: {list}\n\n{ENTRY}");
        assert!(log.len() > 4_096);
        let parsed = parse(log.as_bytes());
        assert_eq!(parsed.entries[0].installed.len(), 500);
        let second = u64::try_from(log.len() - ENTRY.len() - 1).unwrap();
        assert_eq!(parsed.entries[1].position, Some(second));
    }

    /// It stood there, so the matching has to know. Nothing else in it can be
    /// trusted.
    #[test]
    fn keeps_the_place_and_start_of_a_damaged_entry() {
        let date = "Start-Date: 2026-03-14  10:20:30";
        for rest in [
            "",
            "\n",
            "\nCommandline: apt ins",
            "\nCommandline: apt install a\nInstall: a:amd64 (1\n",
            "\nCommandline: a\nCommandline: a\nInstall: a:amd64 (1)\n",
            "\nInstall: a:amd64 (1)\nInstall: a:amd64 (1)\n",
        ] {
            let parsed = parse(format!("\n{date}{rest}").as_bytes());
            assert_eq!((parsed.entries.len(), parsed.skipped), (0, 1), "{rest:?}");
            assert_eq!(
                parsed.damaged,
                [Entry {
                    start_local: "2026-03-14 10:20:30".to_string(),
                    command: None,
                    uid: None,
                    position: Some(0),
                    installed: Vec::new(),
                    failed: None,
                }],
                "{rest:?}"
            );
            assert_eq!(parsed.damaged[0].position, Some(0), "{rest:?}");
        }
        // Without a start that can be read, there is nothing to keep.
        for unreadable in [
            "Start-Date: 2026-03-14  10:2",
            "Start-Date:",
            "Start-Date: never",
            "Commandline: apt install a",
        ] {
            let parsed = parse(format!("\n{unreadable}\n").as_bytes());
            assert_eq!(
                (parsed.damaged.len(), parsed.skipped),
                (0, 1),
                "{unreadable}"
            );
        }
    }

    #[test]
    fn ignores_a_line_that_is_not_a_known_field() {
        let text = ENTRY.replace(
            "apt install terraform",
            "apt install terraform\ntwo: three\n  more",
        );
        assert_eq!(only_entry(text.as_bytes()), only_entry(ENTRY.as_bytes()));
    }

    #[test]
    fn entries_that_differ_in_an_error_are_not_equal() {
        let failed = ENTRY.replace("End-Date", "Error: it broke\nEnd-Date");
        assert_ne!(only_entry(failed.as_bytes()), only_entry(ENTRY.as_bytes()));
    }

    /// Apt's list of packages is not needed for an entry that ran to its end.
    #[test]
    fn keeps_an_ended_entry_with_an_error_and_no_packages() {
        let text = "Start-Date: 2026-03-14  10:20:30\nError: it broke\n\
                    End-Date: 2026-03-14  10:20:40\n";
        let entry = only_entry(text.as_bytes());
        assert_eq!((entry.installed.len(), entry.failed), (0, Some(true)));
    }

    #[test]
    fn keeps_an_entry_with_an_error() {
        // Apt writes the error before the end.
        let text = ENTRY.replace(
            "End-Date",
            "Error: Sub-process returned an error code (1)\nEnd-Date",
        );
        let entry = only_entry(text.as_bytes());
        assert_eq!(entry.installed.len(), 2);
        assert_eq!(entry.failed, Some(true));
    }

    /// Apt writes an error only when the run ends, so until then nobody knows.
    #[test]
    fn does_not_know_yet_whether_an_unfinished_entry_failed() {
        let (running, _) = ENTRY.split_once("End-Date").unwrap();
        assert_eq!(only_entry(running.as_bytes()).failed, None);
    }

    #[test]
    fn marks_bytes_that_are_not_utf8() {
        let text = b"Start-Date: 2026-03-14  10:20:30
Commandline: apt install ./caf\xff.deb
Install: hello:amd64 (2.10-3)
";
        assert_eq!(
            only_entry(text).command.as_deref(),
            Some("apt install ./caf\u{fffd}.deb")
        );
    }

    #[test]
    fn never_panics_on_random_input() {
        const PIECES: &[&[u8]] = &[
            b"Start-Date: ",
            b"Commandline: ",
            b"Requested-By: ",
            b"Install: ",
            b"2026-03-14  10:20:30",
            b"hello:amd64 (1, automatic)",
            b"sam (1000)",
            b"), ",
            b" (",
            b":",
            b"\n",
            b"\n\n",
            b"\xff",
            b"\xc3",
        ];
        const SEED: u64 = 0x5eed_1234_abcd_0002;
        let mut random = crate::random::Random(SEED);
        for round in 0..10_000 {
            let input = random.input(PIECES, ENTRY.as_bytes(), round);
            let parsed = std::panic::catch_unwind(|| parse(&input));
            assert!(
                parsed.is_ok(),
                "seed {SEED:#x}, round {round}, input {}",
                input.escape_ascii()
            );
        }
    }
}
