//! Finds the `apt install` commands in bash history.

use std::mem;
use std::path::Path;

/// One `apt install` command that was typed.
#[derive(Debug, PartialEq)]
pub struct Typed {
    /// Seconds since 1970, if bash saved the time.
    pub time: Option<i64>,
    /// The `apt` command alone: no `sudo`, assignments or redirections.
    pub command: String,
    pub packages: Vec<String>,
}

/// Reads a bash history file. Anything that cannot be understood is left out.
#[must_use]
pub fn parse(text: &[u8]) -> Vec<Typed> {
    let mut found = Vec::new();
    let mut time = None;
    let mut continued = false;
    for line in String::from_utf8_lossy(text).lines() {
        if let Some(digits) = line.strip_prefix('#')
            && !digits.is_empty()
            && digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            time = digits.parse().ok();
            continued = false;
            continue;
        }
        let (commands, unfinished) = split(line);
        // A line that finishes the one before it does not start with a command.
        if !continued {
            found.extend(commands.iter().filter_map(|command| {
                let (command, packages) = install(command)?;
                Some(Typed {
                    time,
                    command,
                    packages,
                })
            }));
        }
        continued = unfinished;
        time = None;
    }
    found
}

/// One word of a command line.
#[derive(Default)]
struct Word {
    /// As typed, quotes included.
    raw: String,
    /// As the program receives it, without quotes and escapes.
    value: String,
}

/// One simple command: what lies between two separators.
#[derive(Default)]
struct Command {
    /// Every word but the redirections.
    words: Vec<Word>,
    /// Set if the command is unfinished or holds a substitution.
    unusable: bool,
}

/// The state of [`split`].
#[derive(Default)]
struct Splitter {
    done: Vec<Command>,
    command: Command,
    word: Word,
    /// The next word is where a redirection goes.
    redirect: bool,
}

impl Splitter {
    /// Adds a character that is both typed and received.
    fn push(&mut self, c: char) {
        self.word.raw.push(c);
        self.word.value.push(c);
    }

    fn end_word(&mut self) {
        let word = mem::take(&mut self.word);
        if !word.raw.is_empty() && !mem::take(&mut self.redirect) {
            self.command.words.push(word);
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.redirect = false;
        self.done.push(mem::take(&mut self.command));
    }
}

/// Splits a line into its commands, and says whether it ends with a backslash.
/// This is far from a shell: it knows enough to tell where a command ends.
fn split(line: &str) -> (Vec<Command>, bool) {
    let mut splitter = Splitter::default();
    let mut chars = line.chars().peekable();
    let mut quote = None;
    // How many brackets of a substitution are open, and whether a backtick is.
    let mut depth = 0_usize;
    let mut backtick = false;
    let mut continued = false;
    while let Some(c) = chars.next() {
        let nested = depth > 0 || backtick;
        match (quote, c) {
            (Some(open), _) if c == open => {
                quote = None;
                splitter.word.raw.push(c);
            }
            (Some('"'), '\\') => {
                splitter.word.raw.push(c);
                if let Some(next) = chars.next() {
                    splitter.word.raw.push(next);
                    if !matches!(next, '\\' | '"' | '$' | '`') {
                        splitter.word.value.push(c);
                    }
                    splitter.word.value.push(next);
                }
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                splitter.word.raw.push(c);
            }
            (None, '\\') => match chars.next() {
                Some(next) => {
                    splitter.word.raw.push(c);
                    splitter.push(next);
                }
                None => continued = true,
            },
            (None, '`') => {
                backtick = !backtick;
                splitter.command.unusable = true;
                splitter.push(c);
            }
            (None, '$' | '<' | '>') if chars.next_if_eq(&'(').is_some() => {
                depth = depth.saturating_add(1);
                splitter.command.unusable = true;
                splitter.push(c);
                splitter.push('(');
            }
            (None, '(') if nested => {
                depth = depth.saturating_add(1);
                splitter.push(c);
            }
            (None, ')') if depth > 0 => {
                depth = depth.saturating_sub(1);
                splitter.push(c);
            }
            // Nothing inside a substitution ends the command around it.
            (None, _) if nested => splitter.push(c),
            (None, ' ' | '\t') => splitter.end_word(),
            (None, '#') if splitter.word.raw.is_empty() => break,
            // `&>` is a redirection, which the `>` handles.
            (None, '&') if chars.peek() == Some(&'>') => splitter.end_word(),
            (None, ';' | '&' | '|' | '(' | ')') => splitter.end_command(),
            (None, '<' | '>') => {
                // Digits straight before it name a file descriptor, not a word.
                if splitter.word.raw.chars().all(|c| c.is_ascii_digit()) {
                    splitter.word = Word::default();
                } else {
                    splitter.end_word();
                }
                while chars
                    .next_if(|next| matches!(next, '<' | '>' | '&' | '|' | '-'))
                    .is_some()
                {}
                splitter.redirect = true;
            }
            _ => splitter.push(c),
        }
    }
    if quote.is_some() || depth > 0 || backtick || continued {
        splitter.command.unusable = true;
    }
    splitter.end_command();
    (splitter.done, continued)
}

/// The options of one program that change how its command line is read.
struct Options {
    /// Short and long options whose value may be the next word.
    short_with_value: &'static [char],
    long_with_value: &'static [&'static str],
    /// Short and long options with which nothing gets installed.
    short_idle: &'static [char],
    long_idle: &'static [&'static str],
}

const SUDO: Options = Options {
    short_with_value: &['C', 'D', 'g', 'h', 'p', 'R', 'r', 'T', 't', 'U', 'u'],
    long_with_value: &[
        "chdir",
        "chroot",
        "close-from",
        "command-timeout",
        "group",
        "host",
        "other-user",
        "prompt",
        "role",
        "type",
        "user",
    ],
    short_idle: &['e', 'K', 'l', 'V', 'v'],
    long_idle: &["edit", "help", "list", "validate", "version"],
};

const APT: Options = Options {
    short_with_value: &['c', 'o', 't'],
    long_with_value: &["config-file", "option", "target-release"],
    short_idle: &['d', 's'],
    long_idle: &[
        "dry-run",
        "download-only",
        "just-print",
        "no-act",
        "print-uris",
        "recon",
        "simulate",
    ],
};

/// Whether the word is an option: a `-` with something after it.
fn is_option(word: &str) -> bool {
    word.len() > 1 && word.starts_with('-')
}

/// Reads one option word: whether it stops anything being installed, and
/// whether the next word is its value.
fn read_option(option: &str, options: &Options) -> (bool, bool) {
    if let Some(long) = option.strip_prefix("--") {
        let (name, attached) = match long.split_once('=') {
            Some((name, _)) => (name, true),
            None => (long, false),
        };
        let takes_next = !attached && options.long_with_value.contains(&name);
        return (options.long_idle.contains(&name), takes_next);
    }
    // Short options may be bundled. The first that takes a value uses the rest.
    let bundle = option.strip_prefix('-').unwrap_or(option);
    let (flags, takes_next) = match bundle.split_once(options.short_with_value) {
        Some((flags, value)) => (flags, value.is_empty()),
        None => (bundle, false),
    };
    (flags.contains(options.short_idle), takes_next)
}

/// Drops the variable assignments at the start of a command.
fn after_assignments(mut words: &[Word]) -> &[Word] {
    while let [word, rest @ ..] = words
        && let Some((name, _)) = word.raw.split_once('=')
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        words = rest;
    }
    words
}

/// Drops the options of `sudo`, or gives `None` if they mean nothing is run.
fn after_sudo_options(mut words: &[Word]) -> Option<&[Word]> {
    while let [word, rest @ ..] = words
        && is_option(&word.value)
    {
        words = rest;
        if word.value == "--" {
            break;
        }
        let (idle, takes_next) = read_option(&word.value, &SUDO);
        if idle {
            return None;
        }
        if takes_next {
            words = words.get(1..)?;
        }
    }
    Some(words)
}

/// The `apt install` in a command and the packages it names, if it has both.
fn install(command: &Command) -> Option<(String, Vec<String>)> {
    let substitutes = |word: &Word| word.raw.contains("$(") || word.raw.contains('`');
    if command.unusable || command.words.iter().any(substitutes) {
        return None;
    }
    let mut words = after_assignments(&command.words);
    if let [first, rest @ ..] = words
        && first.value == "sudo"
    {
        words = after_assignments(after_sudo_options(rest)?);
    }
    let (program, arguments) = words.split_first()?;
    if !matches!(program.value.as_str(), "apt" | "apt-get") {
        return None;
    }

    let mut operands = Vec::new();
    let mut arguments = arguments.iter();
    let mut options_ended = false;
    while let Some(word) = arguments.next() {
        if options_ended || !is_option(&word.value) {
            operands.push(word.value.as_str());
        } else if word.value == "--" {
            options_ended = true;
        } else {
            let (idle, takes_next) = read_option(&word.value, &APT);
            if idle {
                return None;
            }
            if takes_next {
                arguments.next();
            }
        }
    }
    let (&"install", named) = operands.split_first()? else {
        return None;
    };
    let packages: Vec<String> = named.iter().filter_map(|word| package(word)).collect();
    if packages.is_empty() {
        return None;
    }
    let typed: Vec<&str> = words.iter().map(|word| word.raw.as_str()).collect();
    Some((typed.join(" "), packages))
}

/// The package that one argument of `apt install` asks to install, if it can be
/// told. Variables, wildcards and file paths give `None`.
fn package(argument: &str) -> Option<String> {
    let is_path = argument.starts_with(['.', '/', '~'])
        || Path::new(argument)
            .extension()
            .is_some_and(|extension| extension == "deb");
    // A name ending in `-` asks apt to remove that package.
    if is_path || argument.ends_with('-') {
        return None;
    }
    // `name=version`, `name/release` and `name:arch`.
    let name = argument.split(['=', '/', ':']).next()?;
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let valid = name.len() >= 2
        && name.starts_with(plain)
        && name.chars().all(|c| plain(c) || "+.-".contains(c));
    valid.then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::{Typed, parse};

    /// Each command found, as its text and its packages.
    fn found(text: &str) -> Vec<(String, Vec<String>)> {
        parse(text.as_bytes())
            .into_iter()
            .map(|typed| (typed.command, typed.packages))
            .collect()
    }

    /// A command and its packages.
    type Expected<'a> = (&'a str, &'a [&'a str]);

    /// Requires each line to give exactly these commands.
    fn check(cases: &[(&str, &[Expected])]) {
        for (line, expected) in cases {
            let expected: Vec<(String, Vec<String>)> = expected
                .iter()
                .map(|(command, packages)| {
                    let packages = packages.iter().map(ToString::to_string).collect();
                    ((*command).to_string(), packages)
                })
                .collect();
            assert_eq!(found(line), expected, "line: {line}");
        }
    }

    /// Requires each line to give nothing.
    fn check_none(lines: &[&str]) {
        for line in lines {
            assert_eq!(found(line), [], "line: {line}");
        }
    }

    #[test]
    fn finds_the_packages() {
        check(&[
            (
                "sudo apt install -y git curl",
                &[("apt install -y git curl", &["git", "curl"])],
            ),
            (
                "cd x && sudo apt-get update; apt-get install htop | tee log",
                &[("apt-get install htop", &["htop"])],
            ),
            (
                "sudo DEBIAN_FRONTEND=noninteractive apt -t noble-backports install foo=1.2 bar/noble baz:i386",
                &[(
                    "apt -t noble-backports install foo=1.2 bar/noble baz:i386",
                    &["foo", "bar", "baz"],
                )],
            ),
        ]);
        check_none(&[
            "sudo apt install ./app.deb $PKG lib*",
            "echo apt install nothing",
            "apt remove git",
        ]);
    }

    #[test]
    fn stores_only_the_install_command() {
        let typed = parse(b"cd x && sudo apt-get update; apt-get install htop | tee log\n");
        let [only] = typed.as_slice() else {
            panic!("expected one command: {typed:?}");
        };
        assert_eq!(only.command, "apt-get install htop");
        check(&[
            (
                "A=1 sudo B='two words' apt install git >log 2>&1",
                &[("apt install git", &["git"])],
            ),
            (
                "apt install git &>log # for work; apt install vim",
                &[("apt install git", &["git"])],
            ),
            (
                "apt install git 2> errors curl < answers >> log &",
                &[("apt install git curl", &["git", "curl"])],
            ),
            (
                "(cd x && apt install git) || echo no",
                &[("apt install git", &["git"])],
            ),
            (
                "apt install git; apt-get install vim",
                &[
                    ("apt install git", &["git"]),
                    ("apt-get install vim", &["vim"]),
                ],
            ),
        ]);
        check_none(&["# apt install git", "echo x > apt install git"]);
    }

    #[test]
    fn does_not_split_inside_quotes() {
        check(&[
            (
                r#"apt -o "A::B=x; y | z && #" install git"#,
                &[(r#"apt -o "A::B=x; y | z && #" install git"#, &["git"])],
            ),
            (
                r#"apt install 'git' "curl""#,
                &[(r#"apt install 'git' "curl""#, &["git", "curl"])],
            ),
            (
                r#"echo "a \" ; apt install no" && apt install git"#,
                &[("apt install git", &["git"])],
            ),
            (
                r"echo a\; apt install no; apt install git",
                &[("apt install git", &["git"])],
            ),
        ]);
        check_none(&[
            "echo 'x; apt install git'",
            r#"echo "x && apt install git""#,
            // A quote, bracket or line that is never closed: not a whole command.
            "apt install git 'curl",
            r"apt install git \",
        ]);
    }

    #[test]
    fn skips_the_line_that_finishes_another() {
        check_none(&["echo \\\napt install git", "echo \\\nx \\\napt install git"]);
        check(&[(
            "echo \\\nx\napt install git",
            &[("apt install git", &["git"])],
        )]);
    }

    #[test]
    fn leaves_out_commands_with_substitutions() {
        check_none(&[
            "apt install git $(cat list)",
            "apt install git `cat list`",
            "apt install git \"$(cat list)\"",
            "apt install git > $(date).log",
            "apt install git < <(yes)",
            "A=$(date) apt install git",
            "echo $(true; apt install git)",
            "echo `true; apt install git`",
            "echo $( (true); apt install git)",
            "apt install $(cat list | grep x",
        ]);
        check(&[(
            "cd $(pwd; true) && apt install git; echo `date`",
            &[("apt install git", &["git"])],
        )]);
    }

    #[test]
    fn leaves_out_commands_that_install_nothing() {
        check_none(&[
            "apt install -s git",
            "apt -sy install git",
            "apt install -ys git",
            "apt install -d git",
            "apt-get -yd install git",
            "apt install --simulate git",
            "apt install --just-print git",
            "apt install --dry-run git",
            "apt install --recon git",
            "apt install --no-act git",
            "apt install --download-only git",
            "apt install git --print-uris",
            "apt install",
            "apt",
            "apt update",
            "apt reinstall git",
            "pip install git",
        ]);
    }

    #[test]
    fn reads_options_that_take_a_value() {
        for line in [
            "apt -t noble install git",
            "apt -o A=b install git",
            "apt -c file install git",
            "apt -yt noble install git",
            "apt -tnoble-backports install git",
            "apt -oDpkg::Use-Pty=0 install git",
            "apt --target-release noble install git",
            "apt --target-release=noble install git",
            "apt --option A=b install git",
            "apt --config-file file install git",
            "apt install -- git",
        ] {
            check(&[(line, &[(line, &["git"])])]);
        }
    }

    #[test]
    fn reads_the_options_of_sudo() {
        for sudo in [
            "sudo -E",
            "sudo -u root",
            "sudo -Eu root",
            "sudo -uroot",
            "sudo --user root",
            "sudo --user=root",
            "sudo --preserve-env",
            "sudo -H --",
        ] {
            check(&[(
                &format!("{sudo} apt install git"),
                &[("apt install git", &["git"])],
            )]);
        }
        check_none(&[
            "sudo -l apt install git",
            "sudo --list apt install git",
            "sudo -u apt install git",
            "sudo",
            "sudo -u",
        ]);
    }

    #[test]
    fn keeps_only_package_names() {
        check(&[(
            "apt install g++ libc6 gtk+3.0 git- vim:amd64- x Vim app.deb dir/app.deb /tmp/a ~/b ../c {a,b}",
            &[(
                "apt install g++ libc6 gtk+3.0 git- vim:amd64- x Vim app.deb dir/app.deb /tmp/a ~/b ../c {a,b}",
                &["g++", "libc6", "gtk+3.0"],
            )],
        )]);
        check_none(&["apt install git-", "apt install \"$PKG\" 'lib*' ${A}"]);
    }

    #[test]
    fn uses_bash_timestamps() {
        let text = b"#1773498030\napt install git; apt install vim\napt install curl\n\
                     #1773498031\n\napt install htop\n#1773498032\n#note\napt install jq\n\
                     #99999999999999999999\napt install tmux\n";
        let times: Vec<Option<i64>> = parse(text).iter().map(|typed| typed.time).collect();
        assert_eq!(
            times,
            [
                Some(1_773_498_030),
                Some(1_773_498_030),
                None,
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn reads_past_bytes_that_are_not_utf8() {
        assert_eq!(
            parse(b"echo \xff\napt install git\n"),
            [Typed {
                time: None,
                command: "apt install git".to_string(),
                packages: vec!["git".to_string()],
            }]
        );
    }

    #[test]
    fn never_panics_on_random_input() {
        const PIECES: &[&[u8]] = &[
            b"sudo ",
            b"apt ",
            b"install ",
            b"git",
            b" ",
            b"\n",
            b"#1773498030",
            b"'",
            b"\"",
            b"\\",
            b"`",
            b"$(",
            b"(",
            b")",
            b";",
            b"&",
            b"|",
            b">",
            b"<",
            b"#",
            b"-t",
            b"-",
            b"=",
            b"\xff",
            b"\xc3",
        ];
        const SEED: u64 = 0x5eed_1234_abcd_0003;
        const VALID: &[u8] = b"#1773498030\ncd x && sudo -E A=1 apt -t a install 'b c' >log\n";
        let mut random = crate::random::Random(SEED);
        for round in 0..10_000 {
            let input = random.input(PIECES, VALID, round);
            let parsed = std::panic::catch_unwind(|| parse(&input));
            assert!(
                parsed.is_ok(),
                "seed {SEED:#x}, round {round}, input {}",
                input.escape_ascii()
            );
        }
    }
}
