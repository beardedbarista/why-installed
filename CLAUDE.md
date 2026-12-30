# why-installed

Records why each apt package was installed. The design is in
`docs/superpowers/specs/2026-12-29-why-installed-design.md`.

## Check

Run `make check` before every commit. It runs in Docker with no network. Do not
use the host's Rust toolchain, and never weaken a lint or a check to make it
pass. An exception to a lint is `#[expect(lint, reason = "...")]` on the
smallest possible scope.

## Publishing

The repository is public on GitHub. Finish a task on a branch, and push it to
`main` only after QA and review have passed. Keep its separate commits, and never
force-push. Update the status in `README.md` with each task. Never commit personal
details, real logs or real shell history.

## Unknown

A fact that was not recorded is unknown. It is `None` in Rust, `NULL` in SQLite
and the word `unknown` on screen. Never substitute a default or a guess: not the
current folder, not the current time, not an empty string.

## Dependencies

The only direct outside dependency is `rusqlite`, with default features off and
`bundled` on, in `cli` only. `hook` has none, because it runs as root. There are
no dev-dependencies. Adding one needs the owner's approval and a written reason.
`dependencies.allow` lists every outside crate at its exact version.

To update one, run `make update CRATE=name`, adding `VERSION=x.y.z` to pick the
version. For `rusqlite`, whose version is exact, edit it in `cli/Cargo.toml` and
run `make update`. A new crate or version needs a look at `dependencies.allow`,
which is edited by hand: `make check` names each line to change. Adding an
outside crate needs the owner's approval.

## Source of the stricter rules

The stricter lints, the check that every package opts in to them,
`overflow-checks` and planted bugs come from
[Paranoid TypeScript](https://github.com/odclcslkrpb5k/paranoid-typescript) and
its Rust appendix, read at commit
[`8eb1e4a`](https://github.com/odclcslkrpb5k/paranoid-typescript/tree/8eb1e4a).
The notice for what is borrowed is in `LICENSE`.

This project differs in these ways:

- Its own checking tools, `cargo-nextest` and `proptest` are not used, to keep
  outside packages to a minimum.
- Fuzzing on a nightly compiler is replaced by seeded random tests.
