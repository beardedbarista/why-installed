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
4. Append one line: format version, time, offset from UTC, user ID, position, folder,
   command.

The user ID comes from `SUDO_UID`, or the process owner if that is not set.

The position is the size of `/var/log/apt/history.log` in bytes when the hook runs.
Apt adds its entry at the end of that file after the hook has ended, so this is where
the entry will start. The hook looks at the size once, before it reads the clock, and
never at what the file holds. It writes 0 if there is no such file, and leaves the field
empty if the size cannot be told for another reason or the path is not a regular file.

Apt logs local time without its zone, so the hook records how far local time is
from UTC. It asks `/usr/bin/date +%z`, with the `TZ` and `TZDIR` that apt gave it, for
at most a second. If `date` is missing, fails or hangs, the offset is left empty and the
rest of the line is still written. This is line version 3. The lines of versions 1 and 2
have no position, are no longer read and count as damaged. Nothing was released, and no
installation is known.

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

Both logs hold whole seconds, so no rule that goes by the clock alone can be sure. An
entry is matched by its place instead: the position in the hook's line is the byte at
which the entry starts. An entry's position is that of the line break before its
`Start-Date:`, counted in the bytes of the file. Clocks only say which log is meant.
What the clock showed when the hook ran, from its time and offset, is compared with
what apt wrote, which works after a move to another zone.

An entry ends at a blank line, or at the next line that starts with `Start-Date:`, since
one that was never finished has no blank line after it. One with neither a package list
nor an `End-Date` counts as damaged. A damaged entry, of any kind, whose start can be
read still stood in the log, so it keeps its place and start for the matching: it can take
its hook line, and it counts as another entry in rules 1 and 2. It gets no folder and
gives no row. While logrotate compresses a log, both
`history.log.N` and `history.log.N.gz` exist. Only the first is read, and the second if
the first has gone by then.

1. A hook line belongs to the first entry at its position that starts in the line's own
   second or later, at most two days later. Of entries that start in the same second,
   the one in the older log comes first.
2. An entry gets nothing
   - if it is at position 0 and more than one line belongs to it;
   - if its own line is from the entry's own second, and any other entry at the same
     position, whatever its user and command, starts within two days before or after;
   - if its own line is from the entry's own second, and the first entry of a newer log
     starts in that same second.
3. Of the lines that belong to an entry, the last written is its own. If that one has
   another user or command, the entry gets nothing. No earlier line is tried. If apt
   names no user, the line must be from user 0, which is what the hook writes for root.
4. An entry without a position gets nothing. A line without an offset at the entry's
   position, or a line without a position, makes the entry unknown if it has the
   entry's user and command and its time is within three days of the entry's.
5. An entry without a command gets nothing. Aptitude writes none.
6. The exact time and offset are taken only if the line is less than 30 minutes older
   than the start, the smallest step clocks make for summer time. Otherwise the folder
   counts, and the time is worked out as without a line.

What can still be wrong. Each needs the same user and command, from another folder:

- After a stopped run, which is a normal event, one fault is enough: the next hook
  fails, or the clock is set back between that hook and its entry.
- A hook fails, and a new log is begun around the same second.
- New logs are begun both between runs and between a hook and its own entry, seconds
  apart, or a question waits for over two days while new logs are begun.
- The clock is set back together with a new log, at the same position.
- Two programs write at one moment without apt's lock, which aptitude gives up.
- Someone edits apt's log by hand so that another entry lands on the same byte.
- An entry is cut inside its own `Start-Date:` line, by a crash or a full disk, and
  then a new log is begun between a later run's hook and its entry.
- Clocks go back while a question waits, and apt's reading is then earlier than the
  hook's, after a stopped run. The folder is that run's.

A wrong folder once saved is never replaced. If clocks go back while a question waits
and apt's reading is not earlier than the hook's, the folder is right, and the time can
be up to an hour off.

What is unknown instead:

- an install during which a new log was begun, after its hook and before its entry;
- one that waited over two days at a question;
- one whose hook failed;
- one during whose question clocks went back, so that apt's reading is earlier than the
  hook's, unless a run was stopped before it;
- one whose hook ran in the second that its entry begins, if another log has an entry at
  the same byte less than two days before or after it. This can happen to an install on
  31 December that is the only one in its log, followed by one on 1 January. Logs
  normally change once a month;
- the last install of a log, if its hook ran in the second that its entry begins and the
  first entry of a newer log starts in that second;
- the first install in a new log, if a run was stopped just before it;
- installs made with `aptitude`, and with any other program whose entries in apt's log
  have no command.

Other limits:

- Whether a logged command is long enough to have been cut is counted after each
  unreadable byte became three. So a short command with many bytes that are not UTF-8
  can match a longer one that starts the same.
- On Ubuntu 26.04, `date` is a different program and reads some unusual time zone
  settings differently from apt: a `TZ` such as `EST5EDT` or `CET-1CEST`, a zone name
  in the wrong case, or a `TZDIR` that is missing or has other zone files. The hook
  then records a wrong offset, so the time can be wrong. If this ever matters, start
  with how the hook asks for the offset (section 6).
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
the end. Only its place and start still count in the matching, as above. A missing or
unreadable source produces a warning, not a failure.

`why` and `export` first refresh from the apt and hook logs. Bash history is read
only when the owner runs `import` **(call)**.

## 8. Stored data

SQLite at `$XDG_DATA_HOME/why-installed/why.db`, or under `~/.local/share` if
that is not set. The folder and file are private to the user. The
tool refuses to run as root, so it cannot create a second database by accident **(call)**.

- **installs:** package, architecture, version, time, the local time as apt wrote
  it, offset from UTC, command, folder, user, automatic or chosen, whether apt
  logged an error, and source.
- **notes:** package, text, time written. One note per package.

Saving an apt log entry again fills in its unknown facts and never changes a known
one. Bash history keeps one row per package, for the latest command. A command
with an earlier time, or with no time when the saved one has a time, does not
replace it. Between two commands without times, the one saved last is kept.

Apt writes local time without its zone. If a hook line with an offset matches, the
time is exact, and the offset is stored with it, unless the line was 30 minutes or more
old when apt started. Otherwise the time assumes the zone
that the computer has at the first import, and the offset is empty. If clocks in that
zone skipped the time, it stays unknown until an import in another zone. An exact time
replaces an assumed one, never the reverse. Apt's own text is stored too and tells
entries apart, so that importing again in another time zone adds no duplicates.

Whether apt logged an error is unknown for bash history, and while an entry has
neither an error nor its end. This is version 2 of the database. Opening one of
version 1 adds that column in one transaction and keeps every row and note. Old rows
are unknown there until an import finds their entry again. If the upgrade fails, as
on a full disk or with a read-only file, the database stays version 1: it answers,
and saving installs in it is an error that says why.

Apt logs one error for a whole run, not which package it was. A package that stays
broken makes every later run log one, until it is repaired, so their installs are
marked too, and keep the mark afterwards.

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
warning too, and the answer comes from what is stored. With nothing new in apt's
logs, it only reads them and the database, so that copies do not queue for the write
lock and a read-only database gives no warning. A copy that does write waits up to
15 seconds for another. A database that cannot be
opened or read, or is another program's, is an error. `NAME:` with nothing after the
colon, and `NAME:A:B`, are wrong usage.

**Which rows count**

- If apt's logs have a row for a package, its row from bash history is ignored.
- `NAME:ARCH` uses the rows of that architecture and those of an unknown one. An
  architecture with no rows is "no record". `NAME:all` uses every row, since apt
  logs such packages under the computer's own architecture. `NAME:native` is this
  computer's architecture, as to apt and as the list of `export` writes it.
- One run that installed a package for two architectures is one install. It came
  along only if it did so for both. Rows with different folders, an unknown one
  included, are of different runs, here and in the diary.
- The latest install is shown. An install without a time is ordered by apt's text
  read as UTC, and one with neither comes last.

**The answer**

- The time of a row from apt's logs is apt's own text, without the seconds. That of
  a row from bash history is shown in the computer's zone. One that is not a date is
  `unknown`.
- `source:` is `apt log` or `bash history`.
- If apt logged an error for that run, the next line is `apt logged an error in that
  run, so it or another package may not have been fully installed.` The install still
  counts.
- A `note:` line follows if there is a note, then the number of earlier installs if
  there are any.
- For an automatic package, `came along with:` takes the place of `command:`. If the
  package is installed, the output of `apt why` follows, indented, if that command
  succeeds. Ubuntu 24.04's apt does not have it.
- A package that is not installed now gets the line `It is not installed now.`
- Control characters in anything shown are written out, and so are the characters
  that reorder or break a line on screen, so that a log cannot send codes to the
  terminal or fake a line. Error messages do the same with the user's arguments and
  the command that failed, and with the paths of files and of the database, also in
  warnings.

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
  input with Ctrl-D, saves nothing. A typed note that cannot be saved is an error
  that says the note was not saved.
- A typed line that may not be what was meant is not saved. The prompt says why and
  asks again: one of more than 1,000 characters; one with a control character other
  than a tab, as from the arrow keys; and one that is not UTF-8, for which it says
  that part of it cannot be read, and that a half deleted letter can be the reason.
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
  cannot be saved is an error that says the note was not saved.

**The diary**

With no package name, it prints the whole history, oldest first, with undated
entries at the end. This is the "diary" from the original idea **(call)**. Each run
of apt is one block. Packages that came along have a line of their own. The first
line of a block ends in ` | error` if apt logged an error for it.

```
2026-03-14 10:20 | apt install terraform | folder unknown
  terraform (needed for the lab)
  came along: libexample libother
unknown | apt install jq | folder unknown
  jq
```

**Known limits**

- A copy that waits more than 15 seconds for another to finish writing gets
  "database is locked". Nothing that is stored is lost, but a `--note` can be refused
  with an error, and must then be given again.
- Each time, it reads all of both logs, so it gets slower as they grow. With one year
  of them, `import` takes about 0.2 seconds at 300 apt runs a month, and under a
  second at 1,500.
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
  installed. `why` says so, and if the package is not installed now.
- A database of version 1 that cannot be written stays so, and every `why` warns
  that it could not be upgraded.
- If an upgrade is killed and the database is then made read-only, it may not be
  readable until it can be written again. Nothing is lost.

### export

```
# Made by why-installed on Ubuntu 24.04. Use it on the same release:
# If a name is not found, apt installs nothing. A renamed package is installed under its new name.
# Install: sudo apt update && sudo apt install $(grep -v '^#' THIS_FILE)

# 2026-02-05 08:30 | came along with: apt install jq | folder unknown
libjq1

# 2026-02-03 14:40 | apt install nodejs | folder /home/alex/shop
# Installed here from https://deb.nodesource.com/node_22.x nodistro. Without that source, this installs Ubuntu's version.
nodejs

# 2026-01-20 09:12 | apt install cups printer-driver-cups-pdf | folder unknown
# Note: office printer
printer-driver-cups-pdf

# May not suit another computer: boot, kernel and installer packages.
# linux-headers-6.8.0-49-generic
#   2026-02-07 11:05 | apt install linux-headers-6.8.0-49-generic | folder unknown

# For another architecture. First run these, then install them by name:
#   sudo dpkg --add-architecture i386
#   sudo apt update
# libexample1:i386
#   2026-02-10 16:22 | apt install libexample1:i386 | folder unknown

# Not found in this computer's lists of Ubuntu packages. Add the source first, if one is shown.
# example-editor (no repository known)
#   No install recorded.
# terraform (https://apt.releases.hashicorp.com noble)
#   2026-03-01 10:03 | apt install terraform | folder /home/alex/infra
#   Note: work servers
```

The lines that do not start with `#` are the packages to install, and blank lines.
A name that ends in `+` or `-` is written with `:native` after it, as in
`g++:native`: apt reads `NAME+` as a request to install `NAME`, and `NAME-` as one
to remove it, if it finds no package of the whole name. The lines left after
`grep -v '^#'` are therefore the active names, some with that one suffix.

**What is in the list**

- The packages from `apt-mark showmanual`, minus those in
  `/var/log/installer/initial-status.gz`, by name and architecture. One there
  whose `Status:` says it is not installed, such as one removed and not purged,
  does not count. Each appears once. With none left, the list is its top lines
  alone.
- If that file is missing, all are included, and the first line says `# May include
  packages that came with the system: its list of original packages is missing.` If
  it is there but cannot be read or unpacked, or lists no package, nothing is
  written.
- The newer installer closes that folder to all but root and the `adm` group, so
  outside them nobody can say whether the file is there. If the folder of the file
  may not be searched, all are included, and the first line says `# May include
  packages that came with the system: its list of original packages could not be
  looked for.`

**Which repositories count as Ubuntu's**

A repository counts if `apt-cache policy` shows it with `o=Ubuntu`, some `v=`, `n=`
equal to `UBUNTU_CODENAME` from `/etc/os-release`, and an `a=` that does not end in
`-proposed`. The label alone is not enough: an older release and the debug symbol
repository say `o=Ubuntu` too, and their packages would not install. Ubuntu Pro
uses other labels.

If none that counts has `a=` equal to the code name, which is the main suite, or
the code name is unknown, apt's lists are missing or incomplete and every package
would look unknown. Nothing is written, the exit code is 2, and the message says
what is wrong. For missing lists it says to run `sudo apt update`. An existing
`--output` file stays as it was.

**The parts**

The first of these that fits a package decides where it is. Names are sorted within
each part, and an empty part is left out.

1. *May not suit another computer*, commented: the boot loaders it knows, kernels
   and installers. That is every name that starts with `grub`, `systemd-boot`,
   `ubiquity` or `oem-config`; `shim`, `shim-signed`, `refind`,
   `boot-managed-by-snapd`, `nullboot`, `efibootguard`, `extlinux`,
   `dell-recovery-bootloader`, `ostree-boot` and `palo`; for other processors,
   `flash-kernel` and `u-boot-menu`; and every `linux-*` name except `linux-libc-dev` and
   `linux-firmware`. On another computer these can remove its boot loader or not
   be found, or make apt refuse the whole list. One that no repository of Ubuntu's
   offers has its address shown. The boot names were taken from the packages in
   Ubuntu 24.04's and 26.04's amd64 indexes that name a boot loader, and from their
   descriptions.
2. *Not found in this computer's lists of Ubuntu packages*, commented: no version
   is in a repository that counts. The address and suite shown are those of the
   installed version's repository, else of any other, else `no repository known`.
3. *For another architecture*, commented: apt finds none of these until the
   architecture is added.
4. *Active:* the rest.

apt does not find a package of another architecture in the other two commented
parts either, until its architecture is added. Each of them that holds one names
the commands for all of its architectures under its heading.

An active package whose installed version is in a listed repository, and in none of
Ubuntu's, such as Firefox or Node.js from their makers, gets a line that says so.
Not if that repository is Ubuntu Pro's (`UbuntuESM*`). If the installed version is
in no repository, nothing is said: it may only be an older version of Ubuntu's. A
commented package that Ubuntu has gets the line too.

**What each package says**

- The latest recorded install of its architecture, by the rules of *Which rows
  count*: date and time, command and folder as in the diary, and ` | error` if apt
  logged one. A package that came along shows `came along with: COMMAND`.
- `No install recorded.` if there is none.
- `Note: TEXT` if there is a note.

A commented package has its name first and these lines after it, indented. The
latest install is not always why a package is here: if it first came along with
another and was chosen later, apt logs nothing new.

**Top lines**

The system and release are `NAME` and `VERSION_ID` from `/etc/os-release`, each
`unknown` if missing. Then what apt does with a name it does not find, and the
install command. The list holds no date of its own, so the same data gives the same file.

```
sudo apt update && sudo apt install $(grep -v '^#' FILE)
```

Do not change `apt` to `apt-get`, which reads a missing name with `.` or `+` as a
pattern and can install other packages.

There is no `-y`, so that the person decides: apt shows what it would remove and
asks, so read what it says it will remove before saying yes. It does not always ask before
installing: when nothing is removed and it installs as many packages as the command
names, it goes on, even if some of them are others than those named.

The names go on the command line, not through `xargs`: with `xargs`, you cannot
answer apt's questions. A new machine must update apt's lists first.

- **Safety:** every text from outside, such as a command, folder, note, address or
  release, has its control characters and line breaks written out, and stays on a
  line that starts with `#`. Text in a note can never become a package to install.
- **Refresh:** it first saves what apt's logs and the hook's log say, as `why`
  does. Warnings go to standard error, never into the list. One that cannot be
  written never stops the list.
- **`--output FILE`:** the list is written to a new temporary file beside the
  target, which is then renamed. A new file can be read only by its owner, since it
  holds notes and folders. A link is followed, so that it stays a link. An existing
  file keeps its permissions. One that may not be written to is refused, and so is
  anything but a regular file, an empty name, and a file of a group that this
  account may not give a file to. After an error an existing target is unchanged and
  nothing is left beside it. A run that is killed can leave the temporary file.
- **Output closed early**, as by `head`: exit 0 and nothing more is said.

**Known limits**

- On another release a name can be missing, and then nothing is installed.
- A name that apt finds only as something that one other package provides, such
  as that of a renamed package, installs that package under its new name.
- The list of boot packages cannot be complete: one under a name that is not on it
  stays a package to install. If installing it would remove something, apt asks
  first.
- A system set up by Ubuntu's newer installer has no list of its original
  packages, so the list also holds packages that came with Ubuntu.
- An account outside the `adm` group of a system set up by the newer installer
  cannot look for that list, so its list holds packages that came with Ubuntu.
- An original package that was removed and later chosen again is left out.
- A repository that falsely calls itself Ubuntu is believed.
- The list shows folders, commands and notes: look through it before sharing it.
- Notes on packages that are not in the list, such as original, automatic or
  removed ones, are not exported.
- A token inside the path of an address would be shown.
- If universe or multiverse is switched off on the new machine, their names are not
  found there.
- A new `--output` file on a file system without permissions, such as a FAT
  formatted USB stick, gets the permissions that the system gives every file there.
- A replaced `--output` file belongs to whoever ran the command, with the same
  group and permissions. Other hard links to the old file keep the old list.
- An access control list or other extended attribute of a replaced `--output` file
  is lost. With such a list, its group can then get what the list's mask allowed.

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

- **Base image:** `ubuntu:24.04` with the Rust toolchain added. Some install tests
  also run on `ubuntu:26.04`. The official Rust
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
- **Export:** a note containing a newline and a package name stays a comment, and
  random notes, commands, folders and addresses leave only package names
  uncommented. Real apt (install test): which packages are commented, that apt
  accepts the others, and that the install command lets a package ask.
- **Hook safety (install test):** apt still succeeds when the hook is missing,
  crashes or hangs.
- **Matching:** random histories with known truth, looked at after every event, and
  real installs that are awkward to tell apart, on Ubuntu 24.04 and 26.04.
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

**Confirmed on 2026-12-31** by `make test-install`, in throwaway Ubuntu 24.04
containers with apt 2.8.4 and Ubuntu 26.04 containers with apt 3.2.1, under rootless
Docker, not on the owner's machine:

- During real installs with `sudo apt-get install` and `sudo apt install`, apt ran
  its hooks from `/tmp`, and the hook recorded the folder the command was run
  from, the user and the command. The command equalled `Commandline:` in apt's
  log.
- When the hooks ran, apt's log did not yet hold the `Start-Date` of that
  install. The hook's time, in whole seconds, was not later than it, and its
  position was that of apt's entry.
- `why` showed no wrong folder for quick runs in a row and six at a time, two runs in
  one second, failing, stopped and killed installs, a clock set back, another log
  file, aptitude, rotated logs and a full disk.

On Ubuntu 24.04 alone:

- The install succeeded with the hook missing, killed by a signal, exiting
  non-zero and sleeping for 60 seconds. Sleeping added about 2 seconds.
- A real `sudo aptitude install` was recorded correctly. Its interactive screen
  was not tried.
- The container needs the `SYS_PTRACE` capability. Without it, the hook wrote
  nothing. Checks made by hand, not by `make test-install`, showed why: root could
  not read the folder or program of `apt` or of any process above it.

`export`, on both releases, with a list of original packages made by the test:

- It left uncommented only what Ubuntu's own repositories of that release offer,
  with a stranger's repository labelled `Ubuntu`, one saying `o=Ubuntu` without a
  version, a proposed suite, the focal archive, a local package, an i386 package, a
  `linux-*` package and a boot loader also present. `apt-get install -s` took those
  names.
- The install command of the top lines, run by a user with sudo at a
  pseudo-terminal, asked when it would install more packages than the command
  named: `n` installed nothing, and after `y` a package asked its question in the
  dialog and got the answer. With `grub-xen` added to a list on a machine with
  `grub-pc`, apt showed `grub-pc` among what it would remove, and `n` kept it, also when the
  counts matched. In trials by hand, apt 2.8.4 and 3.2.1 installed two packages
  that were not named, without asking, when the counts matched and nothing was
  removed.
- With apt's lists missing, or only the main suite's, it wrote nothing.
- With the folder of the original list closed as the newer installer closes it, a
  user outside `adm` got every chosen package, under a first line that says the
  list could not be looked for. No system of that installer was tried.
- A run took about 0.9 seconds, best of 5, in the container.

- With a made-up repository, the command of the top lines failed with nothing
  installed for a missing name with `.` or `+` that `apt-get` would read as a
  pattern, and for a missing `NAME+:native` or `NAME-:native` beside `NAME`.
  A list with names that end in `+` or `-` installed exactly those, marked as
  chosen, with and without i386 added.
- On the container with i386 removed again, the commands named above the boot part
  and the *Not found* part made their i386 packages installable.

Not tried: a rebuild of another machine from a list, Ubuntu Pro switched on, a real
PPA, phased updates, a machine upgraded from an older release,
a system set up by the newer installer, `--output` onto a file system without
permissions, and derivatives of Ubuntu.

**Confirmed by `make check`:** the check image builds, and Rust 1.99.1 builds
everything on the Ubuntu 24.04 base.

**Still not verified:**

- The hook has not run on the owner's machine.
- `apt why` on Ubuntu 26.04 has not been tried.

## 13. Left to the builder

Module layout, exact table definitions, message wording, and test fixture design.
