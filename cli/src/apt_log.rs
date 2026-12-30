//! Reads apt's history log.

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

/// One package that an entry says was installed.
#[derive(Debug, PartialEq)]
pub struct Installed {
    pub package: String,
    pub arch: String,
    pub version: String,
    /// Installed because another package needed it.
    pub automatic: bool,
}

/// One run of apt that installed something.
#[derive(Debug, PartialEq)]
pub struct Entry {
    /// Local time, as `2026-03-14 10:20:30`.
    pub start_local: String,
    pub command: Option<String>,
    /// The user who asked, if apt recorded one.
    pub uid: Option<u32>,
    pub installed: Vec<Installed>,
}

/// What a log held.
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub entries: Vec<Entry>,
    /// How many entries were damaged and left out.
    pub skipped: usize,
}

/// An entry that cannot be trusted.
struct Damaged;

/// Reads a whole history log. Bytes that are not UTF-8 become U+FFFD.
#[must_use]
pub fn parse(text: &[u8]) -> Parsed {
    let text = String::from_utf8_lossy(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut parsed = Parsed {
        entries: Vec::new(),
        skipped: 0,
    };
    for block in lines.split(|line| line.is_empty()) {
        if block.is_empty() {
            continue;
        }
        match entry(block) {
            Ok(Some(entry)) => parsed.entries.push(entry),
            Ok(None) => {}
            Err(Damaged) => parsed.skipped = parsed.skipped.saturating_add(1),
        }
    }
    parsed
}

/// Reads the lines of one entry. `None` means it installed nothing.
fn entry(lines: &[&str]) -> Result<Option<Entry>, Damaged> {
    let mut fields: Vec<(&str, String)> = Vec::new();
    for &line in lines {
        let field = line
            .split_once(": ")
            .filter(|(name, _)| FIELDS.contains(name));
        if let Some((name, value)) = field {
            if fields.iter().any(|(seen, _)| *seen == name) {
                return Err(Damaged);
            }
            fields.push((name, value.to_string()));
        } else if let Some(("Commandline", command)) = fields.last_mut() {
            // Apt writes the line breaks of a command as they are.
            command.push('\n');
            command.push_str(line);
        }
    }
    let value = |wanted: &str| {
        fields
            .iter()
            .find(|(name, _)| *name == wanted)
            .map(|(_, value)| value.as_str())
    };
    let start_local = value("Start-Date").and_then(start).ok_or(Damaged)?;
    let Some(list) = value("Install") else {
        return Ok(None);
    };
    Ok(Some(Entry {
        start_local,
        command: value("Commandline")
            .filter(|command| !command.is_empty())
            .map(str::to_string),
        uid: value("Requested-By").and_then(uid),
        installed: installed(list).ok_or(Damaged)?,
    }))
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
    use super::{Entry, Installed, Parsed, parse};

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
                installed: vec![
                    installed("terraform", "1.16.1-1", false),
                    installed("libexample", "2.0+dfsg-1", true),
                ],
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

    #[test]
    fn drops_entries_that_install_nothing() {
        let text = b"Start-Date: 2026-03-14  10:20:30
Commandline: apt upgrade
Upgrade: hello:amd64 (2.10-2, 2.10-3)
End-Date: 2026-03-14  10:20:43
";
        assert_eq!(
            parse(text),
            Parsed {
                entries: Vec::new(),
                skipped: 0
            }
        );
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
            format!("{date}{date}{install}"),
            format!("{date}{install}{install}"),
            format!("{date}Commandline: a\nCommandline: b\n{install}"),
            format!("{date}Upgrade: a:amd64 (1, 2)\nUpgrade: b:amd64 (1, 2)\n"),
        ]);
        for case in cases {
            let parsed = parse(case.as_bytes());
            assert_eq!((parsed.entries.len(), parsed.skipped), (0, 1), "{case:?}");
        }
    }

    #[test]
    fn joins_a_command_that_has_line_breaks() {
        let text = ENTRY.replace(
            "apt install terraform",
            "apt install -o A=one\ntwo: three\n  terraform",
        );
        let entry = only_entry(text.as_bytes());
        assert_eq!(
            entry.command.as_deref(),
            Some("apt install -o A=one\ntwo: three\n  terraform")
        );
        assert_eq!(entry.uid, Some(1000));
        assert_eq!(entry.installed.len(), 2);
    }

    #[test]
    fn keeps_an_entry_with_an_error() {
        let text = format!("{ENTRY}Error: Sub-process returned an error code (1)\n");
        assert_eq!(only_entry(text.as_bytes()).installed.len(), 2);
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
