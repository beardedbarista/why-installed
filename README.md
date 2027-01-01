# why-installed

[![check](https://github.com/beardedbarista/why-installed/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/beardedbarista/why-installed/actions/workflows/check.yml)

You know that package you installed eight months ago? Neither do I.

`why-installed` remembers for you. Every time you install something with apt on
Ubuntu, it writes down when you did it, which folder you were in, and the exact
command you ran. You can add a note too, for when "it seemed like a good
idea at the time" isn't enough detail.

Apt does keep its own log, but it throws it out after about a year and never
mentions which project you were working on. The end goal is a short package list,
with reasons, so you can set up a new machine without playing detective.

> **Work in progress.** It takes notes, answers questions and writes your package list. A test that rebuilds a whole machine from the list is still to come.

## Status

| Part | State |
|---|---|
| Check gate: format, lints, dependency rules, tests | Done |
| Planted bugs that prove each check works | Done |
| Log line format | Done |
| Hook that records each install, tested with real installs | Done |
| Automatic checks on GitHub | Done |
| Read apt's logs and bash history | Done |
| SQLite database | Done |
| `why-installed import` | Done |
| `why-installed why` | Done |
| `why-installed export` | Done |
| Full test from install to a rebuilt machine | Next |

The [design](docs/superpowers/specs/2026-12-29-why-installed-design.md) and the
[build plan](docs/superpowers/plans/2026-12-29-why-installed.md) explain each part.

## What it looks like

An invented example:

```
$ why-installed why terraform
terraform: installed 2026-03-14 10:20
  command: apt install terraform
  folder:  /home/sam/web
  source:  apt log
No note yet. Why did you install it? >
```

## How it works

Apt runs a small program, the hook, before each install, upgrade or removal. The
hook finds the apt command that started it, and adds one line to a log: the time,
the time zone, the user, how long apt's own log is, the folder and the command. That
length is where apt will write its entry, so the two can be matched without
guessing by the clock. `why-installed import`, which runs as you and not as root,
combines that with apt's own logs and your bash history in a small database in
your home folder.

Two rules matter more than the rest:

- **It must never get in apt's way.** Apt still installs the package if the hook is
  missing, crashes, hangs or meets a full disk. A hook that hangs is stopped after
  2 seconds. Normally it adds about 10 ms.
- **It must never show a guess as a fact.** If something was not recorded, it is
  `unknown`.

There is one time it has to assume something. Apt doesn't write down its time zone,
so for installs the hook never saw, such as those from before you set it up, the
time assumes the zone your computer is in at the first import. The database marks
which times are exact.

## Try it

It has been tested in Ubuntu 24.04 and 26.04 containers, not yet on an everyday
machine. You need an x86-64 machine with one of those, `make`, and Docker with
Compose. Rust is not needed.

```
make build
sudo scripts/hook.sh install
```

Installs, upgrades and removals you run with `apt`, `apt-get` or `aptitude` are
then recorded in `/var/log/why-installed/hook.log`. Apt's log does not hold the
command of an `aptitude` install, so `why` shows its command and folder as unknown.
Only root and the `adm` group can read the hook's log, because it holds folder names
and commands. Nothing is sent over the network.

If you installed an older hook, delete its log with
`sudo rm /var/log/why-installed/hook.log` and run both commands again. Its lines can no
longer be read.

To remove the hook and keep the log:

```
sudo scripts/hook.sh uninstall
```

Automatic updates are not recorded, because they have no meaningful folder.

To collect your installs, with or without the hook:

```
dist/why-installed import
```

Run it as yourself, not with `sudo`. It saves them in
`~/.local/share/why-installed/why.db`, which only you can read, and running it again
adds only what is new.

Then ask about a package, keep a note on it, or list everything:

```
dist/why-installed why jq
dist/why-installed why jq --note "reading API replies"
dist/why-installed why
```

On some terminals, such as inside `docker exec`, backspace over a letter like é
deletes half of it. `why` then asks again, and `--note` avoids it.

```
$ dist/why-installed why
2026-03-14 10:20 | apt install jq | folder /home/sam/web
  jq (reading API replies)
  came along: libjq1 libonig5
```

`why` reads apt's logs and the hook's log each time, so new installs are there
without an `import`. Only `import` reads bash history. If apt logged an error in the
run of an install, `why` says that this package or another of the run may not have been
fully installed.

## The package list

This is the part you take to the new machine:

```
dist/why-installed export --output packages.txt
```

It lists the packages you chose yourself, each with when, how, where and your note.
Like `why`, it first reads apt's logs and the hook's log.
An invented, shortened example:

```
# Made by why-installed on Ubuntu 24.04. Use it on the same release:
# apt installs nothing at all if one name is not found.
# Install: sudo apt-get update && sudo apt-get install -o APT::Cmd::Pattern-Only=true $(grep -v '^#' THIS_FILE)

# 2026-01-20 09:12 | apt install cups printer-driver-cups-pdf | folder unknown
# Note: office printer
printer-driver-cups-pdf

# Not found in this computer's lists of Ubuntu packages. Add the source first, if one is shown.
# terraform (https://apt.releases.hashicorp.com noble)
#   2026-03-01 10:03 | apt install terraform | folder /home/alex/infra
#   Note: work servers
```

On the new machine, install what is not commented out:

```
sudo apt-get update && sudo apt-get install -o APT::Cmd::Pattern-Only=true $(grep -v '^#' packages.txt)
```

Use that exact form. With `xargs`, you cannot answer apt's questions. Without
`-o APT::Cmd::Pattern-Only=true`, apt reads a missing name with `.` or `+` as a
pattern and can install other packages.
There is no `-y`, because you decide: apt asks before it removes anything, so read
the REMOVED part before saying yes. It does not always ask before installing.

Commented out are packages that are not in Ubuntu's own repositories, the boot
loaders it knows, kernels and installers, which may not suit another computer, and
packages for another architecture. Without `--output` the list is printed.

Things to know before you trust it:

- Use it on the same Ubuntu release. One name that is not found, and apt installs
  nothing at all. The exception: apt reads `NAME+` as a request to install
  `NAME`, so a missing name that ends in `+` can install the one without it.
- If Ubuntu was set up by its newer installer, there is no record of what came with
  it, so the list holds some of that too, and says so at the top. That installer
  also closes the folder to users outside the `adm` group, and the top line then
  says the list of original packages could not be looked for.
- The list of boot packages cannot be complete. One under a name it does not know
  stays in, and apt asks before it removes anything for it.
- It holds your folders, commands and notes. Read it before you share it.
- A repository that falsely calls itself Ubuntu is believed.

The [design](docs/superpowers/specs/2026-12-29-why-installed-design.md#export) has
every rule and limit.

## Development

Everything runs in Docker, so the checks use the same compiler everywhere. They
have run with both rootless and regular Docker. GitHub runs the first three below on
every push and once a week, and looks for known vulnerabilities.

| Command | What it does |
|---|---|
| `make check` | Format, lints, dependency rules and tests, with no network |
| `make plants` | Plants bugs in copies of the project; each must be caught |
| `make test-install` | Real apt installs in throwaway containers |
| `make build` | Builds the programs into `dist/` |
| `make update` | Changes `Cargo.lock`, with a network. Add `CRATE=name` for one crate, and `VERSION=x.y.z` to pick its version |

The hook runs as root, so it uses only Rust's standard library, with no unsafe
code. The rest of the tool may use one outside package, `rusqlite`.

## Credit

The stricter lints and the planted bugs are borrowed from
[Paranoid TypeScript](https://github.com/odclcslkrpb5k/paranoid-typescript).
[CLAUDE.md](CLAUDE.md) lists where this project differs.

## Licence

[MIT](LICENSE)
