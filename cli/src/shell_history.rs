//! Finds the `apt install` commands in bash history.

use std::iter::Peekable;
use std::mem;
use std::path::Path;
use std::str::Chars;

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

/// The state of [`split`].
#[derive(Default)]
struct Splitter {
    /// The simple commands that are finished, each as its words.
    done: Vec<Vec<Word>>,
    /// Every word of the command being read, but the redirections.
    command: Vec<Word>,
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
            self.command.push(word);
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.redirect = false;
        self.done.push(mem::take(&mut self.command));
    }
}

/// Splits a line into its commands, and says whether it ends with a backslash
/// that joins the next line to it. This is far from a shell, so it stops at
/// whatever it cannot follow. The command it stops in and all after it are left
/// out, as is a last command that is not finished.
fn split(line: &str) -> (Vec<Vec<Word>>, bool) {
    let mut splitter = Splitter::default();
    let mut chars = line.chars().peekable();
    let mut quote = None;
    let mut continued = false;
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        let in_command = !splitter.command.is_empty() || !splitter.word.raw.is_empty();
        if quote != Some('\'') && starts_nesting(c, next, quote.is_some(), in_command) {
            // What the rest of the line means is not known, so count backslashes.
            let backslashes = line.chars().rev().take_while(|&c| c == '\\').count();
            return (splitter.done, !backslashes.is_multiple_of(2));
        }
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
            (None, ' ' | '\t') => splitter.end_word(),
            (None, '#') if splitter.word.raw.is_empty() => break,
            // `&>` is a redirection, which the `>` handles.
            (None, '&') if next == Some('>') => splitter.end_word(),
            (None, ';' | '&' | '|' | '(' | ')') => splitter.end_command(),
            (None, '<' | '>') => {
                // Digits straight before it name a file descriptor, not a word.
                if splitter.word.raw.chars().all(|c| c.is_ascii_digit()) {
                    splitter.word = Word::default();
                } else {
                    splitter.end_word();
                }
                splitter.redirect = !closes_descriptor(c, &mut chars);
            }
            _ => splitter.push(c),
        }
    }
    if quote.is_none() && !continued {
        splitter.end_command();
    }
    (splitter.done, continued)
}

/// Whether `c` starts something with its own rules of quoting and separating: a
/// substitution, `${`, `$[`, `$'`, or a `(` anywhere but where a command starts,
/// as in `name=(` or `f () {`.
fn starts_nesting(c: char, next: Option<char>, quoted: bool, in_command: bool) -> bool {
    match (c, next) {
        ('`', _) | ('$', Some('(' | '{' | '[')) => true,
        ('$', Some('\'' | '"')) | ('<' | '>', Some('(')) => !quoted,
        ('(', _) => !quoted && in_command,
        _ => false,
    }
}

/// Reads the rest of the redirection operator that `first` starts: the longest
/// of bash's `>`, `>>`, `>|`, `>&`, `<`, `<<`, `<<-`, `<<<`, `<&` and `<>`.
/// Says whether it is `>&-` or `<&-`, which close a descriptor and so take no
/// file name.
fn closes_descriptor(first: char, chars: &mut Peekable<Chars>) -> bool {
    if chars.next_if_eq(&'&').is_some() {
        return chars.next_if_eq(&'-').is_some();
    }
    if first == '>' {
        chars.next_if(|&c| matches!(c, '>' | '|'));
    } else if chars.next_if_eq(&'<').is_some() {
        chars.next_if(|&c| matches!(c, '<' | '-'));
    } else {
        chars.next_if_eq(&'>');
    }
    false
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
    short_with_value: &['a', 'c', 'o', 'P', 't'],
    long_with_value: &[
        "build-profiles",
        "config-file",
        "default-release",
        "host-architecture",
        "option",
        "planner",
        "solver",
        "target-release",
        "with-source",
    ],
    short_idle: &['d', 'h', 's', 'v'],
    long_idle: &[
        "assume-no",
        "download-only",
        "dry-run",
        "help",
        "just-print",
        "no-act",
        "print-uris",
        "recon",
        "simulate",
        "version",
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

/// The setting that an apt `-o` or `--option` word gives: attached to it, or
/// else the `next` word.
fn setting<'a>(option: &'a str, next: Option<&'a str>) -> Option<&'a str> {
    let attached = if let Some(long) = option.strip_prefix("--") {
        let (name, value) = long.split_once('=').unwrap_or((long, ""));
        (name == "option").then_some(value)?
    } else {
        let (flags, value) = option.strip_prefix('-')?.split_once('o')?;
        // An earlier option that takes a value would have used the `o`.
        (!flags.contains(APT.short_with_value)).then_some(value)?
    };
    if attached.is_empty() {
        next
    } else {
        Some(attached)
    }
}

/// Whether an apt setting makes it only simulate or download. Apt ignores the
/// case of names.
fn stops_installing(setting: &str) -> bool {
    const NO: &[&str] = &["false", "0", "no", "off", "without", "disable"];
    setting.split_once('=').is_some_and(|(name, value)| {
        ["APT::Get::Simulate", "APT::Get::Download-Only"]
            .iter()
            .any(|idle| name.eq_ignore_ascii_case(idle))
            && !NO.iter().any(|no| value.eq_ignore_ascii_case(no))
    })
}

/// Drops the variable assignments at the start of a command.
fn after_assignments(mut words: &[Word]) -> &[Word] {
    while let [word, rest @ ..] = words
        && let Some((name, _)) = word.raw.split_once('=')
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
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
fn install(command: &[Word]) -> Option<(String, Vec<String>)> {
    let mut words = after_assignments(command);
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
            let next = if takes_next {
                arguments.next().map(|next| next.value.as_str())
            } else {
                None
            };
            if idle || setting(&word.value, next).is_some_and(stops_installing) {
                return None;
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

    /// Each line is one command to bash, and none of them runs apt.
    #[test]
    fn keeps_nothing_from_text_that_is_never_run() {
        let wrong: Vec<_> = [
            // Quotes inside a substitution inside quotes.
            r#"git commit -m "$(printf "docs: x; apt install jq curl")""#,
            r#"echo "$(printf "%s" "a; apt install jq now")" secret-token"#,
            r#"echo "$(echo "x; apt install jq; y")""#,
            r#"echo "`echo "x; apt install jq; y"`""#,
            // An escaped quote does not close `$'...'`.
            r"echo $'don\'t; apt install jq; it\'s'",
            // A separator inside `${...}`, and the words of an array.
            r"echo ${x:-; apt install jq; }",
            "names=(apt install jq)",
        ]
        .into_iter()
        .map(|line| (line, found(line)))
        .filter(|(_, commands)| !commands.is_empty())
        .collect();
        assert_eq!(wrong, []);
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
    }

    #[test]
    fn stops_reading_a_line_where_it_cannot_follow_it() {
        let jq: &[Expected] = &[("apt install jq", &["jq"])];
        check(&[
            (r#"apt install jq && echo "$(date)""#, jq),
            ("apt install jq; echo `date`; apt install vim", jq),
            ("apt install jq; echo ${HOME}; apt install vim", jq),
            ("apt install jq; echo \"${HOME}\"; apt install vim", jq),
            ("apt install jq; echo $'a'; apt install vim", jq),
            ("apt install jq; echo $\"a\"; apt install vim", jq),
            ("apt install jq; diff <(ls) x; apt install vim", jq),
            ("apt install jq; tee >(cat) x; apt install vim", jq),
            ("apt install jq; f() { apt install vim; }", jq),
            // Inside single quotes all of this is ordinary text.
            (r"echo '$( ` ${ <( x('; apt install jq", jq),
            // Inside double quotes these are too.
            (r#"echo "$' <( >( x( \$( \`"; apt install jq"#, jq),
            // Reading stopped, but the next line is a command of its own.
            ("echo \"$(date\napt install jq", jq),
            ("echo `date` \\\\\napt install jq", jq),
        ]);
        check_none(&[
            r#"echo "$(date)"; apt install jq"#,
            "cd $(pwd) && apt install jq",
            // The line still ends in a backslash after reading has stopped.
            "echo $(date) \\\napt install jq",
            "echo `date` 'x' \\\napt install jq",
        ]);
    }

    #[test]
    fn keeps_the_words_after_a_closed_descriptor() {
        for line in ["apt install git 2>&- curl", "apt install git <&- curl"] {
            check(&[(line, &[("apt install git curl", &["git", "curl"])])]);
        }
    }

    #[test]
    fn ends_the_command_after_a_closed_descriptor() {
        let git: &[Expected] = &[("apt install git", &["git"])];
        check(&[
            ("apt install git 2>&-|grep secret", git),
            ("apt install git 2>&-&& echo secret", git),
            ("apt install git >&-||echo secret", git),
            ("apt install git <&-& echo secret", git),
            ("apt install git >-|grep secret", git),
        ]);
    }

    #[test]
    fn reads_each_redirection_operator() {
        // The operator, with the file name or descriptor it takes, if any.
        let redirections = [
            ">log", "> log", ">>log", ">|log", ">&2", ">&-", "<in", "<<end", "<<-end", "<<<word",
            "<&0", "<&-", "<>both", "2>&-", ">& -", "&>log", "&>>log", ">-", "<-",
        ];
        for redirection in redirections {
            // What follows the redirection is still an argument.
            check(&[(
                &format!("apt install git {redirection} curl"),
                &[("apt install git curl", &["git", "curl"])],
            )]);
            for separator in [";", "|", "||", "&&", "&", "|&"] {
                check(&[(
                    &format!("apt install git {redirection}{separator}echo secret"),
                    &[("apt install git", &["git"])],
                )]);
            }
        }
    }

    #[test]
    fn takes_nothing_more_than_the_operator() {
        check(&[
            // `-` begins the file name here, and is the whole of it.
            (
                "apt install >- jq git=1",
                &[("apt install jq git=1", &["jq", "git"])],
            ),
            // After `>&-` a new word starts at once.
            (
                "apt install git >&-curl",
                &[("apt install git curl", &["git", "curl"])],
            ),
        ]);
    }

    #[test]
    fn stops_at_a_bracket_inside_a_command() {
        check_none(&[
            "f () { true; apt install jq; }",
            "[[ a =~ (x|apt install jq) ]]",
            "echo $[1; apt install jq ]",
            r#"echo "$[1]"; apt install jq"#,
            "2x=1 apt install jq",
        ]);
        let jq: &[Expected] = &[("apt install jq", &["jq"])];
        check(&[
            ("(cd x && apt install jq)", jq),
            ("true; (apt install jq)", jq),
            ("_x2=1 apt install jq", jq),
            (r"echo '$[ ('; apt install jq", jq),
        ]);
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
            "apt install -h git",
            "apt install --help git",
            "apt -v install git",
            "apt install --version git",
            "apt install --assume-no git",
            "apt -o APT::Get::Simulate=true install git",
            "apt -oAPT::Get::Simulate=1 install git",
            "apt -yoAPT::Get::Simulate=yes install git",
            "apt --option apt::get::simulate=TRUE install git",
            "apt --option=APT::Get::Download-Only=true install git",
            "apt-get install git -o APT::GET::DOWNLOAD-ONLY=on",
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
            "apt --default-release noble install git",
            "apt -a armhf install git",
            "apt -aarmhf install git",
            "apt --host-architecture armhf install git",
            "apt -P nocheck install git",
            "apt --build-profiles nocheck install git",
            "apt install --solver internal git",
            "apt install --planner internal git",
            "apt install --with-source extra.list git",
            "apt -o APT::Get::Simulate=false install git",
            "apt -oAPT::Get::Simulate=0 install git",
            "apt --option APT::Get::Download-Only=No install git",
            "apt --option=APT::Get::Download-Only=off install git",
            "apt -o APT::Get::Simulate=without install git",
            "apt -o APT::Get::Simulate=disable install git",
            "apt -c APT::Get::Simulate=true install git",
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
        check(&[(
            "apt install $PKG git",
            &[("apt install $PKG git", &["git"])],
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
            b"$'",
            b"${",
            b"$[",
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
