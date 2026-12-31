# why-installed Implementation Plan

> **For agentic workers:** This project uses the Orchestration section of the owner's `../CLAUDE.md`, which is outside this repository (`docs/keep/setup-orchestrator.sh` holds the same text): each task goes to `implementer`, then `qa-tester`, then `reviewer`. Steps use checkbox (`- [ ]`) syntax for tracking. Read the spec as well as your task.

**Goal:** A command-line tool that remembers why each apt package was installed and exports a commented package list for a new machine.

**Architecture:** A tiny root program, run by apt, appends the time, user, folder and command of each install to a log. A separate user program combines that log with apt's logs and bash history in SQLite, then answers `why` and `export`. All checks and builds run in Docker; the finished tool runs on the host.

**Tech Stack:** Rust 1.99.1 (edition 2024), `rusqlite` 0.44.0 (bundled SQLite), Bash, Docker Compose, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-29-why-installed-design.md`

## Global Constraints

- The only direct outside dependency is `rusqlite`, `default-features = false`, `features = ["bundled"]`, in `cli` only. `hook` has none. No dev-dependencies.
- No unsafe code. All lints in spec section 10 are build errors. Exceptions use `#[expect(lint, reason = "...")]`.
- An unknown fact is `None` in Rust, `NULL` in SQLite and the word `unknown` on screen. Never substitute a default.
- The hook must never change the outcome or noticeably delay an apt command.
- `why-installed` refuses to run as root and makes no network requests.
- Commands started by the tool run with `LC_ALL=C`, with arguments passed directly, never through a shell.
- Exit codes: `0` success, `1` no record for that package, `2` failure.
- Output goes through `writeln!`, never `println!`.
- Test data uses invented users, folders and notes. Never copy the owner's real logs or history.
- Containers get no Docker socket and are not privileged.
- Write the failing test first. Run `make check` before each commit.
- The GitHub repository is public. Work on a branch. When a task has passed QA and review, update the status in `README.md`, tick the task's steps here, move the branch's commits to `main` without squashing them, and push. Never push a task that has not passed, and never force-push.
- Commits use the owner's GitHub noreply address. Never commit personal details, real logs or real history.

## Review Focus

- Output piped to a program that closes early (`export | head -1`): exit quietly, with no panic or error text. *(Task 9)*
- A package name that is misspelled or not installed: say so and exit `1`. *(Task 8)*
- A package removed and installed again: show the latest install and keep the note. *(Task 6)*
- The hook is not installed, or its log is unreadable: warn once and still answer. *(Task 7)*
- Two copies running at once: the second waits briefly and does not fail or duplicate records. *(Task 6)*

## File Structure

```
Cargo.toml  Cargo.lock  clippy.toml  dependencies.allow
Dockerfile  compose.yaml  Makefile  CLAUDE.md  README.md  LICENSE
hook/src/lib.rs        log line format, shared with cli
hook/src/process.rs    find the apt process and its folder
hook/src/main.rs       write one line, always exit 0
cli/src/main.rs        run a command, print errors, set the exit code
cli/src/args.rs        command-line parsing
cli/src/clean.rs       make text safe to show on a terminal
cli/src/terminal.rs    take the lines that wait in the terminal
cli/src/error.rs       the Error enum
cli/src/random.rs      random input for the tests
cli/src/apt_log.rs     parse apt history logs
cli/src/shell_history.rs  parse bash history
cli/src/store.rs       SQLite tables and queries
cli/src/import.rs      match hook lines to entries; run an import
cli/src/system.rs      start apt-mark, dpkg-query, apt-cache, apt, gzip
cli/src/why.rs         render one package or the diary; ask for a note
cli/src/export.rs      work out origins; render the list
scripts/               check.sh check-deps.sh check-lints.sh plants.sh hook.sh test-install.sh
.claude/settings.json  .github/workflows/check.yml
```

---

### Task 0: Owner setup (done by the owner, not an agent)

- [x] Enable rootless Docker: `sudo apt install uidmap`, then `dockerd-rootless-setuptool.sh install`.
- [x] Confirm: `docker run --rm ubuntu:24.04 true` succeeds without `sudo`.
- [ ] Start a new Claude Code session in this folder and run `/agents`. `Explore`, `implementer`, `qa-tester` and `reviewer` should be listed. Check again after Task 1, because this folder then becomes its own repository. If they are missing, copy `../.claude/agents/` to `.claude/agents/` and the Orchestration section of `../CLAUDE.md` into this project's `CLAUDE.md`.

---

### Task 1: Repository and the check gate

**Files:** Create the root files above, `scripts/check.sh`, `scripts/check-deps.sh`, `scripts/check-lints.sh`, and minimal `hook` and `cli` packages.

**Interfaces:**
- Produces: `make check` (no network), `make build` (writes `dist/hook` and `dist/why-installed`), and the package names `hook` (library and program) and `why-installed` (program).

- [x] **Step 1: Create the repository.** Run `git init -b main` in this folder and commit `docs/` first.
- [x] **Step 2: Write `Cargo.toml`** with members `hook` and `cli`, `rust-version = "1.99"`, and `[profile.release] overflow-checks = true`. Pin `rusqlite` with `=0.44.0`. Both members set `[lints] workspace = true`. Workspace lints:

```toml
[workspace.lints.rust]
unknown_lints = { level = "deny", priority = -100 }
unsafe_code = "forbid"
unused_must_use = "deny"

[workspace.lints.clippy]
pedantic = { level = "deny", priority = -1 }
unwrap_used = "deny"
expect_used = "deny"
panic = "deny"
indexing_slicing = "deny"
string_slice = "deny"
arithmetic_side_effects = "deny"
as_conversions = "deny"
map_err_ignore = "deny"
let_underscore_must_use = "deny"
unused_result_ok = "deny"
wildcard_enum_match_arm = "deny"
print_stdout = "deny"
allow_attributes = "deny"
allow_attributes_without_reason = "deny"
```

  `clippy.toml` sets `allow-unwrap-in-tests`, `allow-expect-in-tests`, `allow-panic-in-tests` and `allow-indexing-slicing-in-tests` to `true`.
- [x] **Step 3: Write the `Dockerfile`** on `ubuntu:24.04` pinned by digest, with `gcc` and Rust 1.99.1 including clippy and rustfmt. Run `cargo fetch --locked` during the image build, and set `CARGO_NET_OFFLINE=true`. In `compose.yaml`, the `check` and `build` services mount the project, use `network_mode: none`, and keep build output in `.cache/target`. Files they create must belong to the owner under both rootless and regular Docker.
- [x] **Step 4: Write the dependency check.** `dependencies.allow` lists the 11 crates as `name version`. `check-deps.sh` compares it with `cargo tree --locked --target all -e normal,build,dev` for the workspace. It also fails if the workspace has a member other than `hook` and `cli`, if `hook` has any dependency, or if `cli` has a direct one other than `hook` by path and `rusqlite` in the exact form that `CLAUDE.md` allows.
- [x] **Step 5: Write `check-lints.sh`.** It fails if any member manifest lacks `[lints]` with `workspace = true`.
- [x] **Step 6: Write `check.sh`**, stopping at the first failure and naming each step: `format`, `lint rules`, `dependencies`, `clippy` (`--workspace --all-targets --locked -- -D warnings`), `tests` (`--workspace --locked`).
- [x] **Step 7: Verify.** `make check` passes. `make build` produces two programs, and `dist/why-installed` starts on the Ubuntu 24.04 host.
- [x] **Step 8: Write `CLAUDE.md`:** what "unknown" means, the dependency rule, `make check`, a credit and link to Paranoid TypeScript at commit `8eb1e4a`, and the differences listed in spec section 10. Add an MIT `LICENSE`, keeping the notice for the borrowed settings.
- [x] **Step 9: Commit** `Set up the workspace and its checks`.

---

### Task 2: Prove the checks catch bugs

**Files:** Create `scripts/plants.sh`; modify `Makefile`.

**Interfaces:**
- Produces: `make plants`. Each plant is a name, an edit, the step that must fail, and text its output must contain.

- [x] **Step 1: Write the runner.** It copies the tree to a temporary folder, applies one edit, runs `check.sh`, and requires the named step to fail with the expected text. An edit that changes nothing is an error.
- [x] **Step 2: Add these plants:**

| Plant | Step | Expected text |
|---|---|---|
| Badly indented line | format | `Diff in` |
| `[lints]` removed from `hook/Cargo.toml` | lint rules | `hook` |
| Inner `#![allow(...)]` in `hook/src/lib.rs` | lint rules | `inner allow attribute` |
| `hook` given a dependency on `rusqlite` | dependencies | `hook` |
| `let _ = std::fs::remove_file("x");` | clippy | `let_underscore_must_use` |
| `std::fs::remove_file("x").ok();` | clippy | `unused_result_ok` |
| `.unwrap()` outside tests | clippy | `unwrap_used` |
| Call to an `unsafe fn` in an `unsafe` block | clippy | `unsafe` |
| Test asserting `1 == 2` | tests | `FAILED` |
| `[lints]` removed from `cli/Cargo.toml` | lint rules | `cli/Cargo.toml lacks [lints]` |
| A crate in use removed from `dependencies.allow` | dependencies | that crate, `is used but not listed` |
| An unused crate added to `dependencies.allow` | dependencies | that crate, `is listed ... but not used` |
| `rusqlite` also as a dev-dependency of `cli` | dependencies | `rusqlite as a dev-dependency` |
| `rusqlite` with its default features on | dependencies | `rusqlite with default features on` |
| `rusqlite` without an exact version | dependencies | `rusqlite without an exact version` |
| A third package added to the workspace | dependencies | `must not have the member planted-member` |

- [x] **Step 3: Verify.** `make plants` reports 16 of 16 caught. Replace one plant's edit with a harmless comment and confirm the runner fails, then restore it.
- [x] **Step 4: Commit** `Prove each check catches the bug it is for`.

---

### Task 3: The hook log line

**Files:** Create `hook/src/lib.rs` with its tests.

**Interfaces:**
- Produces:

```rust
pub struct HookLine { pub time: i64, pub uid: u32, pub folder: Vec<u8>, pub command: Vec<u8> }
pub enum DecodeError { UnknownVersion, MissingField, BadNumber, BadEscape }
impl HookLine {
    pub fn encode(&self) -> Vec<u8>;                           // ends with one newline
    pub fn decode(line: &[u8]) -> Result<HookLine, DecodeError>; // with or without the newline
}
```

- [x] **Step 1: Write failing tests.**
  - `encodes_fields_in_order`: time 1773498030, uid 1000, folder `/home/sam/my project`, command `apt install hello` gives `1\t1773498030\t1000\t/home/sam/my project\tapt install hello\n`.
  - `round_trips_awkward_bytes`: a folder holding a tab, newline, backslash and byte `0xFF` survives, and the encoded form has exactly one newline and four tabs.
  - `rejects_bad_lines`: `2\t...` gives `UnknownVersion`; three fields give `MissingField`; time `abc` gives `BadNumber`; a trailing lone backslash gives `BadEscape`.
  - `never_panics_on_random_input`: 10,000 inputs from a small seeded generator written in the test; print the seed on failure.
- [x] **Step 2: Run** `make check`. Expected: `tests` or `clippy` fails because the items do not exist.
- [x] **Step 3: Implement.** Escapes are `\\`, `\t`, `\n`, and `\xNN` for bytes that are not valid UTF-8.
- [x] **Step 4: Run** `make check`. Expected: pass.
- [x] **Step 5: Commit** `Add the hook log line format`.

---

### Task 4: The hook, tested with real installs

This settles the first two unknowns in spec section 12. If either assumption is wrong, stop and report before Task 5.

**Files:** Create `hook/src/process.rs`, `hook/src/main.rs`, `scripts/hook.sh`, `scripts/test-install.sh`; modify `compose.yaml`, `Makefile`.

**Interfaces:**
- Consumes: `HookLine::encode`.
- Produces: `make test-install`; `/usr/local/lib/why-installed/hook`; `/etc/apt/apt.conf.d/90why-installed`; `/var/log/why-installed/hook.log`; and

```rust
pub struct Process { pub parent: u32, pub exe: Vec<u8>, pub folder: Vec<u8>, pub command: Vec<u8> }
pub fn find_apt(start: u32, read: impl Fn(u32) -> Option<Process>) -> Option<Process>;
```

- [x] **Step 1: Write failing unit tests** for `find_apt` using a map of invented processes:
  - `takes_the_topmost_apt`: hook ← sh ← apt in `/tmp` ← apt in `/home/sam/web` ← sudo ← bash returns the folder `/home/sam/web`.
  - `ignores_automatic_updates`: a parent chain of `python3` and `systemd` returns `None`.
  - `stops_on_a_loop`: a process that is its own ancestor returns `None` within 64 steps.
  - `recognises_each_front_end`: `apt`, `apt-get`, `aptitude` and `aptitude-curses` match; `apt-cache` and `/home/sam/apt/tool` do not.
- [x] **Step 2: Implement `find_apt` and `main`.** `main` takes the user ID from `SUDO_UID`, or the owner of `/proc/self`. It joins command arguments with spaces, opens the log for append without creating it, writes the line in one call, and always exits `0`.
- [x] **Step 3: Write `scripts/hook.sh install|uninstall`.** Install the program as root-owned `0755` and the log as `root:adm` `0640`, and use the configuration line from spec section 6. Installing twice changes nothing. `uninstall` keeps the log and prints its path.
- [x] **Step 4: Write the install tests.** Each runs in a fresh Ubuntu 24.04 container as a user with `sudo`:
  - From `/home/sam/web`, `sudo apt-get install -y hello` writes one line with that folder, that user and that command.
  - The line's time is not later than the matching `Start-Date` in apt's log.
  - With the hook replaced in turn by a missing file, a program that crashes, and one that sleeps for 60 seconds, the install succeeds. The sleeping case adds less than 5 seconds.
  - After `uninstall`, apt works and the log remains.
- [x] **Step 5: Run** `make check` and `make test-install`. Expected: both pass.
- [x] **Step 6: Update spec section 12** with what was confirmed.
- [x] **Step 7: Commit** `Record the folder and command of each apt install`.

---

### Task 5: Read apt logs and bash history

**Files:** Create `cli/src/apt_log.rs`, `cli/src/shell_history.rs`.

**Interfaces:**
- Produces:

```rust
// apt_log.rs
pub struct Installed { pub package: String, pub arch: String, pub version: String, pub automatic: bool }
pub struct Entry { pub start_local: String, pub command: Option<String>, pub uid: Option<u32>, pub installed: Vec<Installed> }
pub struct Parsed { pub entries: Vec<Entry>, pub skipped: usize }
pub fn parse(text: &[u8]) -> Parsed;
// shell_history.rs
pub struct Typed { pub time: Option<i64>, pub command: String, pub packages: Vec<String> }
pub fn parse(text: &[u8]) -> Vec<Typed>;
```

- [x] **Step 1: Write failing apt log tests** for this entry:

```
Start-Date: 2026-03-14  10:20:30
Commandline: apt install terraform
Requested-By: sam (1000)
Install: terraform:amd64 (1.16.1-1), libexample:amd64 (2.0+dfsg-1, automatic)
End-Date: 2026-03-14  10:20:43
```

  - `reads_an_entry`: start is `2026-03-14 10:20:30` with one space, uid is 1000, `terraform` is not automatic, and `libexample` is.
  - `keeps_missing_facts_unknown`: without `Requested-By` and `Commandline`, both are `None`.
  - `keeps_entries_that_install_nothing`: an `Upgrade:`-only entry has nothing installed and is not counted as skipped. (Changed in Task 7; at first it was left out.)
  - `skips_and_counts_damage`: an entry with no `Start-Date`, and one with `Install: broken(`, give `skipped == 2` and do not affect a good entry after them.
  - `never_panics_on_random_input`, as in Task 3.
- [x] **Step 2: Write failing bash history tests:**

| Line | Packages |
|---|---|
| `sudo apt install -y git curl` | `git`, `curl` |
| `cd x && sudo apt-get update; apt-get install htop \| tee log` | `htop` |
| `sudo DEBIAN_FRONTEND=noninteractive apt -t noble-backports install foo=1.2 bar/noble baz:i386` | `foo`, `bar`, `baz` |
| `sudo apt install ./app.deb $PKG lib*` | none, so no result |
| `echo apt install nothing` | none, so no result |
| `apt remove git` | none, so no result |

  - `uses_bash_timestamps`: a preceding `#1773498030` line sets the time; without one it is `None`.
  - `stores_only_the_install_command`: for the second row, `command` is `apt-get install htop` and contains neither `cd x` nor `tee`.
  - `never_panics_on_random_input`.
- [x] **Step 3: Run** `make check`. Expected: fails because the functions do not exist.
- [x] **Step 4: Implement both parsers.** Options that take a value: `-t`, `-o`, `-c`, `--target-release`, `--option`, `--config-file`. A valid package name matches `[a-z0-9][a-z0-9+.-]+`.
- [x] **Step 5: Run** `make check`. Expected: pass.
- [x] **Step 6: Commit** `Read apt logs and bash history`.

---

### Task 6: The database

**Files:** Create `cli/src/store.rs`, `cli/src/error.rs`.

**Interfaces:**
- Produces:

```rust
pub enum Source { AptLog, ShellHistory }   // stored as "apt_log" and "shell_history"
pub struct Install { pub package: String, pub arch: Option<String>, pub version: Option<String>,
    pub time: Option<i64>, pub command: Option<String>, pub folder: Option<String>,
    pub uid: Option<u32>, pub automatic: Option<bool>, pub source: Source }
impl Store {
    pub fn open(path: &Path) -> Result<Store, Error>;                  // creates the folder as 0700, the file as 0600
    pub fn to_epoch(&self, local: &str) -> Result<Option<i64>, Error>;
    pub fn to_local(&self, epoch: i64) -> Result<String, Error>;       // "2026-03-14 10:20"
    pub fn save(&mut self, installs: &[Install]) -> Result<usize, Error>; // number of new rows
    pub fn history(&self, package: &str) -> Result<Vec<Install>, Error>;  // latest first, undated last
    pub fn diary(&self) -> Result<Vec<Install>, Error>;                   // oldest first, undated last
    pub fn note(&self, package: &str) -> Result<Option<String>, Error>;
    pub fn set_note(&mut self, package: &str, text: &str) -> Result<(), Error>;
}
```

  `Error` has variants for database, file, command and usage failures. Each names the file or command involved and keeps its cause.

- [x] **Step 1: Write failing tests:**
  - `saving_twice_adds_nothing`: the second `save` returns `0`.
  - `fills_in_a_folder_later`: saving the same install again with a folder fills the unknown one; saving again without it keeps it.
  - `keeps_unknowns`: every optional field reads back as `None`.
  - `rejects_an_unknown_source`: a direct SQL insert with source `guess` fails.
  - `replaces_shell_history_rows`: a second shell-history command for one package replaces the first, unless its time is earlier, or unknown while the first one's is known.
  - `reinstall_keeps_the_note`: two dated installs give the later one first, and the note is unchanged.
  - `converts_local_time`: with New York's time zone rules, `2026-03-14 10:20:30` gives `1773498030` and back; `nonsense` gives `None`.
  - `second_writer_waits`: with a write held for 200 ms by another connection, `save` succeeds.
- [x] **Step 2: Run** `make check`. Expected: fails because `Store` does not exist.
- [x] **Step 3: Implement.** Use `STRICT` tables, a `CHECK` on source, a unique index for apt log rows on source, package, architecture, time and command that treats `NULL` as equal, another for shell history on package alone, one transaction per `save`, and a 5-second busy timeout. Let SQLite convert times. Record a schema version with `PRAGMA user_version = 1`, and refuse a newer one. Refuse a database that has no version but has tables: it is another program's.
- [x] **Step 4: Run** `make check`. Expected: pass.
- [x] **Step 5: Commit** `Store installs and notes in SQLite`.

---

### Task 7: Import

**Files:** Create `cli/src/import.rs`, `cli/src/system.rs`, `cli/src/args.rs`; modify `cli/src/main.rs`, `cli/src/store.rs`, `scripts/test-install.sh`.

**Interfaces:**
- Consumes: both `parse` functions, `HookLine::decode`, `Store`.
- Produces:

```rust
// system.rs
pub fn installed_packages() -> Result<BTreeSet<String>, Error>;  // dpkg-query
pub fn read_maybe_gzip(path: &Path) -> Result<Vec<u8>, Error>;   // gzip -dc for .gz
// import.rs
pub struct Paths { pub apt_logs: PathBuf, pub hook_log: PathBuf, pub bash_history: PathBuf,
    pub database: PathBuf }
pub struct Report { pub added: usize, pub skipped: usize, pub warnings: Vec<String> }
pub fn match_folders(entries: &[(i64, Entry)], hooks: &[HookLine]) -> Vec<Option<String>>;
pub fn refresh(store: &mut Store, paths: &Paths) -> Result<Report, Error>;   // apt and hook logs
pub fn import_all(store: &mut Store, paths: &Paths, installed: &BTreeSet<String>) -> Result<Report, Error>;
// args.rs
pub enum Command { Import, Why { package: Option<String>, note: Option<String> }, Export { output: Option<PathBuf> }, Help }
pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Command, Error>;
```

- [x] **Added while building, on the owner's request: time zones.** The hook line becomes version 2 and holds the offset from UTC, `HookLine` gains `offset: Option<i32>`, and `Install` gains `local_time` and `utc_offset`. Matching compares clock readings, so `match_folders` takes them for each entry and returns the folder, the time and the offset. A line in doubt gives nothing, and `apt_log::parse` also returns entries that installed nothing, because they use up their lines. Spec sections 6 to 8 have the rules. New scenarios in `make test-install`: `import`, `zone`, `no-date` and `hanging-date`.

  Since replaced: installs are now matched to hook lines by their place in apt's log, not by the clock. Version 2 lines, used lines and the matching tests below are gone. See spec section 7.
- [x] **Step 1: Write failing matching tests:**
  - `matches_the_latest_earlier_line`: of hook lines at 100 and 200, an entry at 205 takes the one at 200.
  - `uses_each_line_once`: two identical entries at 205 and 206 with one hook line give one folder and one `None`.
  - `never_uses_a_later_line`, `needs_the_same_user` and `needs_the_same_command` each give `None`.
  - `never_uses_a_line_of_another_run`: a matching line gives `None` if a line with another command follows it before the entry, or if it is 30 minutes old or more.
  - `matches_root_without_a_user`: an entry with no user matches a line from user 0, and its user stays unknown.
  - `ignores_quotes`: logged `apt install -o A=b c` matches the hook's `apt install -o "A=b" c`.
  - `accepts_a_shortened_command`: a 150-byte logged command matches a 300-byte hook command that starts with it; a 20-byte one does not.
- [x] **Step 2: Write failing import tests** on temporary folders:
  - `imports_plain_and_gzipped_logs`, and running it again adds `0`.
  - `prefers_apt_logs_over_shell_history`: a package in both has no shell-history row.
  - `drops_names_that_are_not_installed`: the typo `gti` is not stored.
  - `warns_once_and_continues`: a missing hook log gives one warning and the apt entries are still imported.
  - `refresh_never_reads_bash_history`.
  - `another_time_zone_adds_nothing`: the same logs imported again under another `TZ` add `0` and change nothing.
  - `remembers_what_deleted_logs_explained`: a package from an apt log that is gone since gets no shell-history row.
  - `ignores_an_unfinished_hook_line`: a last line without a newline gives no folder, warning or skipped entry.
- [x] **Step 3: Write failing argument tests:** each form in spec section 9 parses; an unknown command, an extra argument, `--note` without text, and `--note` without a package are usage errors.
- [x] **Step 4: Run** `make check`. Expected: fails because the functions do not exist.
- [x] **Step 5: Implement, and connect `import` in `main.rs`.** It prints `Imported 12 new installs.` and, if there were any, `Skipped 1 damaged entry.` with the real numbers. Refuse to run as root with exit `2`.
- [x] **Step 6: Run** `make check`. Expected: pass.
- [x] **Step 7: Commit** `Import past installs`.

---

### Task 8: `why`

**Files:** Create `cli/src/why.rs`; modify `cli/src/system.rs`, `cli/src/main.rs`.

**Interfaces:**
- Consumes: `Store::history`, `diary`, `note`, `set_note`; `import::refresh`.
- Produces: `pub fn apt_why(package: &str) -> Option<String>` in `system.rs`, which is `None` unless the command succeeds; `pub fn render(...) -> String` and `pub fn render_diary(...) -> String` in `why.rs`, which take data and do no input or output.

- [x] **Step 1: Write failing tests:**
  - `shows_every_fact`: output equals the example in spec section 9 up to the `source:` line.
  - `says_unknown`: a shell-history record shows `installed unknown` and `folder:  unknown`.
  - `mentions_earlier_installs`: three installs add `2 earlier installs`.
  - `explains_automatic_packages`: `libexample` shows `came along with: apt install terraform`.
  - `accepts_an_architecture`: `why hello:amd64` finds `hello`.
  - `diary_puts_undated_last`.
  - `distinguishes_missing_records`: an installed package with no record and a name that is not installed give different messages, and both exit `1`.
  - `shows_the_time_as_apt_wrote_it`: the time shown is apt's own text, whatever the computer's zone is now. The converted time only sorts.
  - `apt_rows_hide_the_shell_history_row`: a package with rows from both is listed and counted from apt's alone.
  - `asks_only_at_a_terminal`: with input or output redirected there is no prompt; Enter alone saves nothing; `--note` saves without asking.
- [x] **Step 2: Run** `make check`. Expected: fails because the functions do not exist.
- [x] **Step 3: Implement and connect.** An installed package with no record can still be given a note.
- [x] **Step 4: Run** `make check`. Expected: pass.
- [x] **Step 5: Commit** `Answer why a package is installed`.

**Follow-up, done:** `why` writes only what is new, installs that apt logged with an
error are marked (database version 2), and a few messages are clearer.

---

### Task 9: `export`

**Files:** Create `cli/src/export.rs`; modify `cli/src/system.rs`, `cli/src/main.rs`.

**Interfaces:**
- Consumes: `read_maybe_gzip`, `Store`.
- Produces:

```rust
// import.rs: `Paths` gains `installer_status: PathBuf`
// system.rs
pub fn manual_packages() -> Result<BTreeSet<String>, Error>;     // apt-mark showmanual
// export.rs
pub enum Origin { Ubuntu, Other(String), Unknown }
pub fn ubuntu_sources(policy: &str) -> BTreeSet<String>;   // from `apt-cache policy`
pub fn origins(policy: &str, ubuntu: &BTreeSet<String>) -> BTreeMap<String, Origin>; // from `apt-cache policy PKG...`
pub fn chosen(manual: &BTreeSet<String>, original: Option<&BTreeSet<String>>) -> BTreeSet<String>;
pub fn render(items: &[Item], original_known: bool) -> String;
// Item: package, origin, latest install if any, note if any
```

- [ ] **Step 1: Write failing tests:**
  - `matches_the_spec_example`: output equals the example in spec section 9.
  - `reads_ubuntu_sources`: a repository labelled `o=Ubuntu` counts; `o=LP-PPA-example` and `o=UbuntuESM` do not.
  - `finds_origins`: a package offered by any Ubuntu source is `Ubuntu`; one offered only by `https://apt.releases.hashicorp.com` is `Other` with that address; one only in `/var/lib/dpkg/status` is `Unknown`.
  - `a_note_cannot_add_a_package`: the note `printer\nevil-package` leaves no uncommented `evil-package` line. Test `\r` and the command field too.
  - `subtracts_the_original_install`, and `says_when_it_is_missing`: the first line is a comment saying that packages from the original install may be included.
  - `is_stable`: the same data gives identical output, sorted by name.
  - `survives_a_closed_pipe`: writing to a closed pipe exits `0` with nothing on standard error.
- [ ] **Step 2: Run** `make check`. Expected: fails because the functions do not exist.
- [ ] **Step 3: Implement and connect.** `--output` writes a temporary file beside the target and renames it, so a failure never leaves half a list.
- [ ] **Step 4: Run** `make check`. Expected: pass.
- [ ] **Step 5: Commit** `Export a commented package list`.

---

### Task 10: Full circle, automation and README

**Files:** Modify `scripts/test-install.sh`, `scripts/plants.sh`, `README.md`; create `.claude/settings.json`. (`.github/workflows/check.yml` was created after Task 5.)

- [ ] **Step 1: Add the full-circle test** to `make test-install`. In one container, install the hook, then install `hello` and `tree` from `/home/sam/web`, and save a note on `hello`. Check that `why hello` shows the folder and note, and export. In a second clean container, install from the list using the command in spec section 9, and check that both packages are present and marked manual.
- [ ] **Step 2: Add three plants** and confirm `make plants` reports 19 of 19: `find_apt` returning the first apt process, `match_folders` accepting later lines, and `render` keeping newlines in notes. Each must fail at `tests` with its own test's name.
- [x] **Step 3 (done early, after Task 5): Write the CI workflow:** `make check`, `make plants`, `make test-install`, and `cargo audit` on `Cargo.lock`, on every push and once a week. Pin actions by commit, with read-only permissions.
- [ ] **Step 4: Add the Stop hook** to `.claude/settings.json`. It runs `make check` and blocks with the failing step's output. If `stop_hook_active` is already true, it reports the failure without blocking again. Test it by breaking the formatting, seeing it block, and restoring the file.
- [ ] **Step 5: Finish `README.md`,** started after Task 4. It should cover what it does, a short example, install and uninstall, what is recorded and where, what it cannot know, and the credit line.
- [ ] **Step 6: Run** `make check`, `make plants` and `make test-install`. Expected: all pass.
- [ ] **Step 7: Commit** `Test the full circle and automate the checks`.
- [ ] **Step 8: Owner:** install the hook on the real machine, run `import`, and record the terminal session.

---

### Task 11: The standards folder

**Files:** Create `../habitual-line-stepper/` with its own local git repository.

- [ ] **Step 1: Copy what worked** into `rust/`: the lint settings, `clippy.toml`, `Dockerfile`, `compose.yaml`, `check.sh`, `check-deps.sh`, `check-lints.sh` and `plants.sh`. Remove everything specific to `why-installed`.
- [ ] **Step 2: Write `general.md`** with the rules that hold in any language: prefer a tool to a written rule, one check command, pinned versions, few dependencies, unknown is never a default, and every check proven by a planted bug. State each rule plainly first; a joke may follow it, never replace it. Do not attribute invented lines to real comedians.
- [ ] **Step 3: Add `claude/`:** the four agent files and the orchestration section from the parent folder, and the owner's setup script, moved from `docs/keep/setup-orchestrator.sh`.
- [ ] **Step 4: Write `README.md`:** how a project adopts it (copy the files, record the commit, list the differences), and credit and link to Paranoid TypeScript and its licence.
- [ ] **Step 5: Verify.** Copy `rust/` into a new empty workspace with two packages; its `make check` and `make plants` pass.
- [ ] **Step 6: Commit locally.** Do not create or push a GitHub repository; the owner does that.
