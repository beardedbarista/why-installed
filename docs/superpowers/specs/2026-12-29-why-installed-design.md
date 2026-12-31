# why-installed: design

**Date:** 2026-12-29
**Status:** Approved 2026-12-29 (revision 2: adds Docker and rules borrowed from Paranoid TypeScript)
**Language:** Rust (edition 2024, 1.99.1, supplied by Docker)

Items marked **(call)** were decided by the author of this document, not by the
project owner. They are the ones to check while reading.

## 1. Purpose

`why-installed` is a command-line tool for Ubuntu that remembers why each apt
package was installed: when, from which project folder, with which command, and
an optional note. It turns that record into a short, commented package list for
setting up a new machine.

It is a portfolio project and a tool for the owner's next machine **(call:
inferred, not stated)**.

### Goals

- Answer "why is this here?" from recorded facts.
- Recover as much of the past as the machine still holds.
- Export only the packages the owner chose, with reasons.
- Use as few outside packages as possible.

### Non-goals

- Explaining dependency chains. That is the job of `apt why`.
- Guessing reasons. There is no AI component.
- Snap, pipx, npm, Ansible export and unused-package suggestions. These come
  after the MVP.

### It has failed if

- It ever breaks, blocks or noticeably slows an apt install.
- It ever shows a guess or a default value as a fact.
- An exported list fails to install because of a package it should have flagged.

## 2. What the owner's machine shows

Measured on 2026-12-29, on Ubuntu 24.04.5 with apt 2.8.4.

| Finding | Effect on the design |
|---|---|
| 282 packages are marked manual, but 239 came with the original Ubuntu install | Export must subtract the original install, leaving 43 |
| The apt logs explain 4 of those 43 | Logs alone are not enough |
| Bash history names 30 of the other 39, without dates | Read it too, and show the missing facts as unknown |
| Apt logs are deleted after about 12 months | Copy them into the database on import |
| Apt runs hooks from `/tmp` | The hook must read the folder from a parent process |
| 17 of the 43 are not in Ubuntu's own repositories | Export must separate them |
| `apt why` does not exist in apt 2.8.4 | Use it only where it is available |

## 3. Approaches considered

**Language.** Go and Rust were compared. In a throwaway test of the hook, Rust
took 3.5 ms and Go 6.0 ms per run, of which about 2 ms is process startup. Go is
simpler to build and has a broader standard library. Rust was **chosen by the
owner** for speed and for compiler-enforced handling of missing values and
errors.

**What the hook records.**

1. *Context only (chosen).* The hook saves time, user, folder and command. The
   package names come later from apt's own log. The part that runs as root stays
   very small.
2. *Context and packages.* This needs no matching step, but root code would have
   to parse apt's package data.
3. *The hook writes to SQLite directly.* Simplest to query, but it puts a
   database library in a root process and makes notes need `sudo`.

**Storage.** SQLite is in the original idea and is kept. A plain text file would
remove the only outside package, at the cost of writing our own queries,
duplicate handling and time-zone conversion.

## 4. How it fits together

```
 sudo apt install X
        |
        v
 hook (root) ------> /var/log/why-installed/hook.log
                                  |
 /var/log/apt/history.log* -------+--> import --> why.db --> why
 ~/.bash_history -----------------+        (your home folder)  --> export
```

A Cargo workspace with two packages:

| Package | Runs as | Outside packages |
|---|---|---|
| `hook` | root | None. Standard library only. |
| `cli` (program name `why-installed`) | normal user | `rusqlite` only |

The log line format is written and read by one small library inside `hook`, which
`cli` also uses. The two sides therefore cannot drift apart.

The project has its own git repository in this folder, published on GitHub as
`why-installed`. Each task is pushed to `main` once it has passed QA and review,
so the history shows the work as it happened.

## 5. Outside packages

The rule: **one direct dependency, `rusqlite`.** Adding another needs the owner's
approval and a written reason.

It is used with default features off and `bundled` on, so users need no SQLite
installed. That brings in 11 crates in total: 6 in the finished program and 5
used only while building.

| Need | Usual package | What we do instead |
|---|---|---|
| Command-line parsing | `clap` | Match on `std::env::args_os` |
| Dates and time zones | `chrono` | Store seconds since 1970; let SQLite convert to and from local time |
| Reading `.gz` logs | `flate2` | Run `gzip -dc`, which every Ubuntu system has |
| Log line format | `serde` | Tab-separated text |
| Error types | `anyhow`, `thiserror` | One error enum per package |
| Random test input | `proptest` | A small seeded generator in the tests |

A first build takes about 47 seconds on the owner's machine because it compiles
SQLite. Later builds reuse that work.

## 6. The hook

**When it runs.** Apt's `DPkg::Pre-Invoke`, which fires before apt writes the
`Start-Date` of the matching log entry.

**What it does.**

1. Walk up the parent processes using `/proc`.
2. Find `apt`, `apt-get` or `aptitude`. Follow the unbroken run of such
   processes to the topmost one, because the lower one has moved to `/tmp`.
3. If none is found, write nothing. This covers automatic updates and the
   graphical software centre, which have no meaningful folder.
4. Append one line: format version, time, offset from UTC, user ID, folder, command.

The user ID comes from `SUDO_UID`, or the process owner if that is not set.

Apt logs local time without its zone, so the hook records how far local time is
from UTC. It asks `/usr/bin/date +%z`, with the `TZ` and `TZDIR` that apt gave it, for
at most a second. If `date` is missing, fails or hangs, the offset is left empty and the
rest of the line is still written. This is line version 2. Version 1 had no offset
and can still be read.

Backslashes, tabs, newlines and bytes that are not valid UTF-8 are escaped. The
line is written with a single append.

If only part of the line fits, as on a nearly full disk, the hook removes that
part again, so the log gains the whole line or nothing. The part stays only if the
removal itself fails or another line already follows it. A folder that has been
deleted is recorded by its name, without the ` (deleted)` that the kernel adds.
The suffix stays if something exists at that full path, or if that cannot be
checked.

**It must never affect apt.** The configured command checks that the hook exists,
stops it after 2 seconds, discards its output and always reports success:

```
DPkg::Pre-Invoke {"[ ! -x H ] || timeout 2 H >/dev/null 2>&1 || true";};
```

(`H` stands for `/usr/local/lib/why-installed/hook`.)

**Installing it.** `sudo scripts/hook.sh install` copies the program, creates the
log and adds `/etc/apt/apt.conf.d/90why-installed`. It refuses to install if the
log or its folder is a symbolic link or not what it should be. `uninstall` removes
the program and the configuration but keeps the log.

**Privacy.** The log holds folder names, so it is readable only by root and the
`adm` group. The owner is already in that group.

## 7. Import

`why-installed import` reads three sources and can be run repeatedly without
creating duplicates.

| Source | Gives | Never gives |
|---|---|---|
| Apt history logs | Time, command, user, packages, whether each was automatic | Folder |
| Hook log | Folder, exact time and offset from UTC | Packages |
| `~/.bash_history` | Command, package names, and time only if bash saved it | Folder |

**Matching the hook to the apt log.** An unknown folder is acceptable, a wrong one is
not, so an entry gets nothing when its line is in doubt.

Clocks are compared, not converted times: what the clock showed when the hook ran,
from its time and offset, and what apt wrote. That works after a move to another
zone, and in the hour that repeats when clocks go back. For each apt entry, take the
most recent hook line that is not later than the entry's start time. It counts only
if all of this holds:

- No other entry has used it. Every entry uses up its line, also one that upgraded or
  removed something and installed nothing.
- It is less than 30 minutes old. That is the smallest step clocks make for summer
  time, so a longer gap could hide one.
- It has the same command and user. If apt names no user, the line must be from user
  0, which is what the hook writes for root.
- No other line was written between it and the moment that apt then started. An
  older line is never used instead: apt runs one install at a time, so it belongs to
  another run.
- No unused line with the same command and user seems up to an hour later than the
  entry. The clocks may have gone back between the hook and apt.

A line without an offset does not say what the clock showed. It gives neither folder
nor time. If it has the same command and user, and could be the entry's own in some
time zone, the entry gets nothing from another line either.

What this cannot settle:

- If the hook failed to write the line of an install, an unused line of the same
  command and user from less than 30 minutes before, on the clock, can take its
  place.
- If the clocks go forward by 30 minutes or more, or back by up to an hour, between
  the hook and apt's entry, the folder is unknown.

Accepted as too unlikely to be worth a fix:

- Which lines are used is worked out from the logs that still exist. So if the hook
  failed to write the line of an install, the same command ran less than 30 minutes
  before it, and the entry of that earlier run is in an older log that is now gone
  while the install's own log is still there, the next import can give the install the
  earlier run's folder and time zone. Ubuntu starts a new log each month and keeps 12
  old ones, so this takes about a year, unless someone deletes a log. A fix would save
  the used lines in the database.
- After clocks go back, for summer time, a move west or by hand, the same command can
  run again when the clock shows nearly the same time as the first time. If the two
  are closer than the time between the hook and apt's entry, either install can get
  the other's folder and time. That is usually a second or so, but longer if a
  package has slow steps or asks questions before it is installed.
- If the clocks go back by more than an hour in the moment between the hook and apt's
  entry, an unused line of the same command and user from less than 30 minutes before,
  on the new clock, can give the install a wrong folder and time.
- Whether a logged command is long enough to have been cut is counted after each
  unreadable byte became three. So a short command with many bytes that are not UTF-8
  can match a longer one that starts the same.
- On Ubuntu 26.04, `date` is a different program and reads some unusual time zone
  settings differently from apt: a `TZ` such as `EST5EDT` or `CET-1CEST`, a zone name
  in the wrong case, or a `TZDIR` that is missing or has other zone files. The hook
  then records a wrong offset, so the time can be wrong, and so can the folder of a
  command run more than once. If this ever matters, start with how the hook asks for
  the offset (section 6).
- `date +%z` leaves out seconds. With a made-up `TZ` whose offset has seconds, the
  time can be up to 59 seconds wrong. No zone now in use has such an offset.

Apt removes quotes from the command it logs and cuts long ones short, at no less
than 100 bytes. So "same command" means equal once quotes and line breaks are
removed from both, or, when the logged command is at least 100 bytes long, that the
hook's command starts with it, not counting spaces or half a character at the end.

**Bash history rules.**

- Keep only `apt install` and `apt-get install` commands, with or without
  `sudo`. Nothing else is stored, printed or logged.
- Handle options, several commands on one line, and `name=version`,
  `name/release` and `name:arch`.
- Skip variables, wildcards and file paths.
- Skip simulated and download-only runs, and names ending in `-`, which ask apt to
  remove a package.
- Where a line reaches something only a real shell can work out, such as `$(...)`,
  keep the commands already finished and ignore the rest. Missing an install shows
  as unknown; inventing one would be a false fact.
- Keep a name only if that package is installed now, which drops typos.
- Use it only for packages the apt logs do not explain, now or in an earlier
  import whose logs are gone since.

**Bad input.** A malformed entry is skipped and counted, and the count is shown at
the end. A missing or unreadable source produces a warning, not a failure.

`why` and `export` first refresh from the apt and hook logs. Bash history is read
only when the owner runs `import` **(call)**.

## 8. Stored data

SQLite at `$XDG_DATA_HOME/why-installed/why.db`, or under `~/.local/share` if
that is not set. The folder and file are private to the user. The
tool refuses to run as root, so it cannot create a second database by accident **(call)**.

- **installs:** package, architecture, version, time, the local time as apt wrote
  it, offset from UTC, command, folder, user, automatic or chosen, and source.
- **notes:** package, text, time written. One note per package.

Saving an apt log entry again fills in its unknown facts and never changes a known
one. Bash history keeps one row per package, for the latest command. A command
with an earlier time, or with no time when the saved one has a time, does not
replace it. Between two commands without times, the one saved last is kept.

Apt writes local time without its zone. If a hook line with an offset matches, the
time is exact, and the offset is stored with it. Otherwise the time assumes the zone
that the computer has at the first import, and the offset is empty. If clocks in that
zone skipped the time, it stays unknown until an import in another zone. An exact time
replaces an assumed one, never the reverse. Apt's own text is stored too and tells
entries apart, so that importing again in another time zone adds no duplicates.

The database carries SQLite's `application_id` of this tool. One that belongs to
another program is refused and its content left unchanged. If that program left
unmerged changes beside it, SQLite may merge them into the file.

The source is required and limited to known values by the database itself. Time,
command, folder and user may be empty, which always means unknown. In Rust these
are `Option` values, so the code has to handle the unknown case.

## 9. Commands

```
why-installed import
why-installed why [PACKAGE] [--note TEXT]
why-installed export [--output FILE]
```

### why

```
$ why-installed why terraform
terraform: installed 2026-03-14 10:20
  command: apt install terraform
  folder:  unknown
  source:  apt log
No note yet. Why did you install it? >
```

It first saves what apt's logs and the hook's log say, as `import` does. It never
reads bash history. Warnings go to standard error, and the answer follows. If what
is new cannot be saved, as on a full disk or with a read-only database, that is a
warning too, and the answer comes from what is stored. A database that cannot be
opened or read, or is another program's, is an error. `NAME:` with nothing after the
colon, and `NAME:A:B`, are wrong usage.

**Which rows count**

- If apt's logs have a row for a package, its row from bash history is ignored.
- `NAME:ARCH` uses the rows of that architecture and those of an unknown one. An
  architecture with no rows is "no record". `NAME:all` uses every row, since apt
  logs such packages under the computer's own architecture.
- One run that installed a package for two architectures is one install. It came
  along only if it did so for both.
- The latest install is shown. An install without a time is ordered by apt's text
  read as UTC, and one with neither comes last.

**The answer**

- The time of a row from apt's logs is apt's own text, without the seconds. That of
  a row from bash history is shown in the computer's zone. One that is not a date is
  `unknown`.
- `source:` is `apt log` or `bash history`.
- A `note:` line follows if there is a note, then the number of earlier installs if
  there are any.
- For an automatic package, `came along with:` takes the place of `command:`. If the
  package is installed, the output of `apt why` follows, indented, if that command
  succeeds. Ubuntu 24.04's apt does not have it.
- A package that is not installed now gets the line `It is not installed now.`
- Control characters in anything shown are written out, and so are the characters
  that reorder or break a line on screen, so that a log cannot send codes to the
  terminal or fake a line. Error messages do the same with the user's arguments and
  the command that failed.

**Without a row**

| Case | Output | Exit |
|---|---|---|
| Installed, no note | It is installed, no record says why, and `import` also looks in bash history | 1 |
| Installed, with a note | That it is installed with no record, then the note | 0 |
| Not installed, no note | It is not installed and has no record | 1 |
| Not installed, with a note | The same, then the note | 0 |

The messages for exit code 1 go to standard error, and so does the number of
damaged log entries, which is given only when there is no row.

**Notes**

- A note belongs to the name, without the architecture.
- It asks for one only when there is none, the package has a row or is installed,
  and standard input and output are both a terminal. Pressing Enter, or ending the
  input with Ctrl-D, saves nothing.
- A typed line that may not be what was meant is not saved. The prompt says why and
  asks again: one of more than 1,000 characters; one with a control character other
  than a tab, as from the arrow keys; and one that is not UTF-8.
- Lines that already wait in the terminal are never a note. Right before the first
  question it takes them and shows them under `Typed before the question, so not
  used:`. After each line that it reads, and a moment of about 50 ms for a pasted
  block to arrive, it does the same under `Only one line can be a note, so these were
  not used:`, so the shell does not run them. It shows 5 lines at most and counts the
  rest. One of more than 200 characters is cut there and ends in `...`. Empty lines
  are dropped without a word. It stops after 1 MiB or half a second.
- When it asks nothing, it touches nothing, and what was typed ahead goes to the
  shell as usual.
- A typed note never replaces one. If another was written while the prompt waited,
  it says so, shows that one and exits 0.
- `--note TEXT` adds or replaces a note without asking. For a name that is not
  installed and has neither a row nor a note, it says that it saved nothing, since the
  name is most likely misspelled. A text of only spaces is refused. A note that
  cannot be saved is an error.

**The diary**

With no package name, it prints the whole history, oldest first, with undated
entries at the end. This is the "diary" from the original idea **(call)**. Each run
of apt is one block. Packages that came along have a line of their own.

```
2026-03-14 10:20 | apt install terraform | folder unknown
  terraform (needed for the lab)
  came along: libexample libother
unknown | apt install jq | folder unknown
  jq
```

**Known limits**

- Many copies at once, 40 or more, can get "database is locked". Nothing that is
  stored is lost, but a `--note` can be refused with an error, and must then be given
  again.
- It slows down with a very large number of installs: with one year of hook lines,
  about half a second at 300 apt runs a month, and 10 seconds at 1,500. It gets slower
  as the hook's log grows.
- A terminal drops what goes past 4095 bytes of a typed line. If so much is then
  deleted before Enter that 1,000 characters or fewer are left, the note is saved
  short. That takes about 3,000 deletions in plain English, a few hundred in Chinese
  or Japanese, and a few dozen in a line of emoji, or one Ctrl-W on a very long word.
  `--note` has no such limit.
- Half a line typed ahead without Enter comes first in the note, or is shown as not
  used if it arrived together with the command.
- Lines pasted together with the command over a slow link, in a terminal that does not
  mark pastes, can still be arriving when the question appears. One of them can then
  become the note, and later ones go to the shell. So do lines that arrive later than
  the short wait after an answer.
- After more than 100 Ctrl-D typed ahead in a row, a line after them can become the
  note or go to the shell.
- On a terminal that is not set to UTF-8 input, backspace can leave half a character.
  The note is then not saved, and the prompt says so.
- An install that apt logged with an error still counts, because part of it may be
  installed. `why` says if the package is not installed now.

### export

```
# 2026-01-20 | apt install cups printer-driver-cups-pdf | folder unknown
# Note: office printer
printer-driver-cups-pdf

# Not in Ubuntu's repositories. Add the source first.
# terraform (https://apt.releases.hashicorp.com)
# example-editor (no repository known)
```

- **Included:** packages from `apt-mark showmanual`, minus those in
  `/var/log/installer/initial-status.gz`. If that file is missing, include them
  all and say so at the top.
- **Active lines:** packages for which some version comes from a repository that
  `apt-cache policy` labels `o=Ubuntu`. Everything else is commented out with
  its address, if known.
- **Safety:** notes and commands are flattened to one line, so text in a note can
  never become a package to install.
- **Use:** `grep -v '^#' packages.txt | xargs sudo apt-get install -y`

### Exit codes

`0` success, `1` no record for that package, `2` failure.

## 10. Standards and enforcement

A rule that a tool can check belongs in a tool. Written guidance is only for
matters of judgement.

| Layer | File | Covers |
|---|---|---|
| Compiler and Clippy | `Cargo.toml`, `clippy.toml` | Safety and correctness |
| Formatting | `cargo fmt`, default settings | Style |
| Dependencies | `dependencies.allow`, `scripts/check-deps.sh` | The rule in section 5 |
| Rule coverage | `scripts/check-lints.sh` | Both packages opt in to the shared lints; Cargo silently skips one that does not. Also rejects inner `#![allow(...)]` attributes, which Clippy's `allow_attributes` ignores |
| Single command | `make check` | Runs everything above, plus tests, in Docker |
| Claude Code | `.claude/settings.json` | A Stop hook runs `make check` before AI work can finish |
| CI | `.github/workflows/check.yml` | Runs `make check`, `make plants`, the install tests and a scan for known vulnerabilities, on every push and once a week |
| Judgement | `CLAUDE.md` in this folder | Scope, naming, what "unknown" means |

**Build errors, not warnings:**

- unsafe code
- ignored errors, including those discarded with `let _ =`
- `unwrap`, `expect`, `panic!`, unchecked indexing and unchecked string slicing,
  outside tests
- arithmetic that can overflow, and `as` conversions, which can lose a value
- replacing an error without keeping its cause
- catch-all `_` arms when matching our own enums
- `println!` and `print!`, which crash when output is piped to a closed program
- Clippy's `pedantic` group

Release builds also turn on `overflow-checks`, because by default they wrap to a
wrong number without any error.

An exception needs `#[expect(lint, reason = "...")]` on the smallest possible
scope. The compiler then reports exceptions that are no longer needed.

**Proving the checks work.** For each check, a script plants a bug in a copy of the
project and confirms that the check fails for the expected reason. It runs in CI
and whenever a check changes, not on every `make check` **(call)**.

**Keeping it current.** When a mistake appears in review, fix it, then add a lint
or a test that would have caught it. Add a line to `CLAUDE.md` only if neither is
possible. Remove rules that no longer prevent anything.

**Source.** The stricter lints, the coverage check, `overflow-checks` and planted
bugs come from
[Paranoid TypeScript](https://github.com/odclcslkrpb5k/paranoid-typescript) and its
Rust appendix, read at commit `8eb1e4a`. `CLAUDE.md` links to that commit, credits
it, and lists where this project differs:

- its own checking tools, `cargo-nextest` and `proptest` are not used, to keep
  outside packages to a minimum
- fuzzing on a nightly compiler is replaced by the seeded random tests

Other references: the Clippy lint list, the Rust API Guidelines, the Rust Style
Guide, and the ANSSI secure Rust guide.

## 11. Docker and testing

Docker is the only thing a contributor needs to install. Rust on the host is not
used, so everyone and CI get the same compiler.

| Command | What runs | Network |
|---|---|---|
| `make check` | Format, lints, dependency rules, tests | None |
| `make plants` | Plants bugs in copies; each must be caught by its check | None |
| `make test-install` | Real apt installs in fresh Ubuntu containers | Yes, for apt |
| `make build` | The two finished programs, copied to `dist/` | None |
| `make update` | Changes `Cargo.lock` after a version change | Yes, for crates.io |

- **Base image:** `ubuntu:24.04` with the Rust toolchain added. The official Rust
  image is Debian-based, and a program built against a newer system library may
  not start on Ubuntu 24.04.
- **Pinning:** base images by digest, Rust by exact version, and crates by
  `Cargo.lock` with `--locked`.
- **Dependencies** are downloaded while the image is built, which is why checks can
  run without a network. `make update` uses the stage below that one, without the
  crates, so it works when `Cargo.lock` does not match the manifests.
- **No Docker socket** is mounted into any container, and none runs privileged.
- The finished tool itself does **not** run in Docker. It has to see the host's apt.

Code is written test-first.

- **Parsers:** sample logs with invented names, plus seeded random input that must
  never crash them.
- **Hook log format:** whatever is written must read back identically, including
  odd folder names.
- **Import:** running it twice gives the same database.
- **Unknown values:** a test for each fact that can be missing.
- **Export:** a note containing a newline and a package name stays a comment.
- **Hook safety (install test):** apt still succeeds when the hook is missing,
  crashes or hangs.
- **Full circle (install test):** install a package from a project folder, check
  that `why` reports that folder, export, then rebuild a clean container from the
  list and compare.

**Before building starts:** Docker currently needs `sudo` on the owner's machine,
so the Stop hook could not run the checks. The owner needs to enable Docker for
their normal user. Rootless mode is preferred over the `docker` group, because
that group gives root-level access to every program the user runs, AI agents
included.

**Proof of work:** the rebuild test and a terminal recording made on the owner's
machine.

## 12. Not yet verified

**Confirmed on 2026-12-30** by `make test-install`, in a throwaway Ubuntu 24.04
container with apt 2.8.4 under rootless Docker, not on the owner's machine:

- During real installs with `sudo apt-get install` and `sudo apt install`, apt ran
  its hooks from `/tmp`, and the hook recorded the folder the command was run
  from, the user and the command. The command equalled `Commandline:` in apt's
  log.
- When the hooks ran, apt's log did not yet hold the `Start-Date` of that
  install. The hook's time, in whole seconds, was not later than it.
- The install succeeded with the hook missing, killed by a signal, exiting
  non-zero and sleeping for 60 seconds. Sleeping added about 2 seconds.
- A real `sudo aptitude install` was recorded correctly. Its interactive screen
  was not tried.
- The container needs the `SYS_PTRACE` capability. Without it, the hook wrote
  nothing. Checks made by hand, not by `make test-install`, showed why: root could
  not read the folder or program of `apt` or of any process above it.

**Confirmed by `make check`:** the check image builds, and Rust 1.99.1 builds
everything on the Ubuntu 24.04 base.

**Still not verified:**

- The hook has not run on the owner's machine.
- `apt why` on Ubuntu 26.04 has not been tried.

## 13. Left to the builder

Module layout, exact table definitions, message wording, and test fixture design.
