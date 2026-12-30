# why-installed

Remembers why each apt package was installed on an Ubuntu machine: when, from
which project folder, with which command, and an optional note.

Months after `sudo apt install something`, the package is still there and the
reason is gone. Apt's own log keeps the command for about a year, but never the
folder you were working in. This tool records it at the time, and will turn the
record into a short, commented package list for setting up a new machine.

> **Work in progress.** The part that records installs works. The commands that
> answer questions are not written yet.

## Status

| Part | State |
|---|---|
| Check gate: format, lints, dependency rules, tests | Done |
| Planted bugs that prove each check works | Done |
| Log line format | Done |
| Hook that records each install, tested with real installs | Done |
| Read apt's logs and bash history | Next |
| SQLite database | Planned |
| `why-installed import` | Planned |
| `why-installed why` | Planned |
| `why-installed export` | Planned |
| Full test from install to a rebuilt machine, and CI | Planned |

The [design](docs/superpowers/specs/2026-12-29-why-installed-design.md) and the
[build plan](docs/superpowers/plans/2026-12-29-why-installed.md) explain each part.

## What it will look like

This is the design, not something you can run yet:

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
the user, the folder and the command. Later, a separate program that needs no root access will
combine that with apt's own logs and your bash history.

Two rules matter more than the rest:

- **It must never get in apt's way.** Apt still installs the package if the hook is
  missing, crashes, hangs or meets a full disk. A hook that hangs is stopped after
  2 seconds. Normally it adds about 5 ms.
- **It must never show a guess as a fact.** If something was not recorded, it is
  `unknown`.

## Try the hook

It has been tested in Ubuntu 24.04 containers with apt 2.8.4, not yet on an
everyday machine. You need an x86-64 machine with Ubuntu 24.04, `make`, and Docker
with Compose. Rust is not needed.

```
make build
sudo scripts/hook.sh install
```

Installs, upgrades and removals you run with `apt`, `apt-get` or `aptitude` are
then recorded in `/var/log/why-installed/hook.log`. Only root and the `adm` group
can read it, because it holds folder names and commands. Nothing is sent over the
network.

To remove the hook and keep the log:

```
sudo scripts/hook.sh uninstall
```

Automatic updates are not recorded, because they have no meaningful folder.

## Development

Everything runs in Docker, so the checks use the same compiler everywhere. So far
it has only been run with rootless Docker.

| Command | What it does |
|---|---|
| `make check` | Format, lints, dependency rules and tests, with no network |
| `make plants` | Plants bugs in copies of the project; each must be caught |
| `make test-install` | Real apt installs in throwaway containers |
| `make build` | Builds the programs into `dist/` |

The hook runs as root, so it uses only Rust's standard library, with no unsafe
code. The rest of the tool may use one outside package, `rusqlite`.

## Credit

The stricter lints and the planted bugs are borrowed from
[Paranoid TypeScript](https://github.com/odclcslkrpb5k/paranoid-typescript).
[CLAUDE.md](CLAUDE.md) lists where this project differs.

## Licence

[MIT](LICENSE)
