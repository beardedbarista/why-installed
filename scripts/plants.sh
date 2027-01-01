#!/usr/bin/env bash
# Proves that each check catches the bug it is for: plants one bug at a time in a
# copy of the project and requires check.sh to fail at the expected step, for the
# expected reason. Run it with `make plants`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

work=$(mktemp -d)
# After Ctrl-C a program that is still stopping can write into the folder during
# or just after its removal. So remove it until it stays away. A second Ctrl-C
# does not cut this short. The last try reports a folder that cannot be removed.
cleanup() {
  trap '' HUP INT TERM
  for _ in 1 2 3 4 5; do
    rm -rf "$work" 2>/dev/null && sleep 1 && [[ ! -e $work ]] && return
    sleep 1
  done
  rm -rf "$work"
}
trap cleanup EXIT

# Each copy of the tree gets its own target folder. A shared one can hand a copy
# the results of another, so that a planted bug goes unseen.
run_check() {
  CARGO_TARGET_DIR=$1-target "$1/scripts/check.sh" >"$1.log" 2>&1
}

# Edits, run inside the copy. They do not depend on what the file already holds.
append() {
  printf '\n%s\n' "$2" >>"$1"
}
prepend() {
  sed -i "1i $2" "$1"
}
# Declares rusqlite a second time, as a dev-dependency, exactly as it is declared now.
add_dev_rusqlite() {
  local line
  line=$(grep '^rusqlite = ' cli/Cargo.toml) || return
  append cli/Cargo.toml "[dev-dependencies]
$line"
}
# Adds a third package to the workspace, one that passes the other checks.
add_member() {
  mkdir -p planted/src &&
    printf '[package]\nname = "planted-member"\nedition = "2024"\n\n[lints]\nworkspace = true\n' \
      >planted/Cargo.toml &&
    echo '//! Planted.' >planted/src/lib.rs &&
    sed -i '/^members = \[/s/\]/, "planted"]/' Cargo.toml
}

mkdir "$work/clean"
tar --exclude=./.git --exclude=./.cache --exclude=./.superpowers \
  --exclude=./dist --exclude=./target -cf - . | tar -xf - -C "$work/clean"

# A project that already fails would make every plant look caught. This run also
# builds the target folder that each plant starts from.
echo '==> unmodified copy'
if ! run_check "$work/clean"; then
  cat "$work/clean.log"
  echo 'plants: the unmodified copy does not pass, so no plant was tried'
  exit 1
fi

total=0
missed=()

miss() {
  echo "NOT CAUGHT: $1: $2"
  missed+=("$1")
}

# plant NAME STEP TEXT EDIT...: after EDIT, check.sh must fail at STEP, and that
# step's output must contain TEXT.
plant() {
  local name=$1 step=$2 text=$3
  shift 3
  total=$((total + 1))
  local copy=$work/plant-$total
  # -a keeps the file times, so cargo rebuilds what the edit touched and no more.
  cp -a "$work/clean" "$copy"
  cp -a "$work/clean-target" "$copy-target"

  if ! (cd "$copy" && "$@"); then
    miss "$name" 'the edit failed'
  elif diff -rq "$work/clean" "$copy" >/dev/null; then
    miss "$name" 'the edit changed nothing'
  elif run_check "$copy"; then
    miss "$name" 'check.sh passed'
  elif ! grep -qxF -- "check failed at step: $step" "$copy.log"; then
    cat "$copy.log"
    miss "$name" "check.sh did not fail at step: $step"
  elif ! grep -qF -- "$text" <<<"$(sed -n "/^==> $step\$/,/^check failed at step: /{//!p}" "$copy.log")"; then
    cat "$copy.log"
    miss "$name" "step $step failed without the text: $text"
  else
    echo "caught: $name"
  fi
  rm -rf "$copy" "$copy-target" "$copy.log"
}

plant 'badly indented line' 'format' 'Diff in' \
  append hook/src/lib.rs '    pub fn planted() {}'

plant 'member without the shared lints' 'lint rules' 'hook/Cargo.toml lacks [lints]' \
  sed -i '/^\[lints\]$/,/^workspace = true$/d' hook/Cargo.toml

plant 'program without the shared lints' 'lint rules' 'cli/Cargo.toml lacks [lints]' \
  sed -i '/^\[lints\]$/,/^workspace = true$/d' cli/Cargo.toml

plant 'inner allow attribute' 'lint rules' 'hook/src/lib.rs has an inner allow attribute' \
  prepend hook/src/lib.rs '#![allow(clippy::unwrap_used, reason = "x")]'

plant 'dependency in hook' 'dependencies' 'hook must have no dependencies, but has rusqlite' \
  append hook/Cargo.toml '[dependencies.rusqlite]
version = "=0.44.0"'

# The crate and its version, as the list has them now.
listed=$(grep '^rusqlite ' dependencies.allow)

plant 'crate missing from the list' 'dependencies' \
  "$listed is used but not listed in dependencies.allow" \
  sed -i '/^rusqlite /d' dependencies.allow

plant 'listed crate that is not used' 'dependencies' \
  'planted-crate 1.0.0 is listed in dependencies.allow but not used' \
  append dependencies.allow 'planted-crate 1.0.0'

plant 'dev-dependency' 'dependencies' \
  'why-installed depends on rusqlite as a dev-dependency' \
  add_dev_rusqlite

plant 'default features on' 'dependencies' \
  'why-installed depends on rusqlite with default features on' \
  sed -i '/^rusqlite = /s/default-features = false/default-features = true/' cli/Cargo.toml

plant 'version that is not exact' 'dependencies' \
  'why-installed depends on rusqlite without an exact version' \
  sed -i '/^rusqlite = /s/version = "=/version = "/' cli/Cargo.toml

plant 'third workspace member' 'dependencies' \
  'the workspace must not have the member planted-member' \
  add_member

plant 'error discarded with let _' 'clippy' 'let_underscore_must_use' \
  append hook/src/lib.rs 'pub fn planted() {
    let _ = std::fs::remove_file("x");
}'

plant 'error discarded with .ok()' 'clippy' 'unused_result_ok' \
  append hook/src/lib.rs 'pub fn planted() {
    std::fs::remove_file("x").ok();
}'

plant 'unwrap outside tests' 'clippy' 'unwrap_used' \
  append hook/src/lib.rs 'pub fn planted(value: Option<u8>) -> u8 {
    value.unwrap()
}'

plant 'unsafe code' 'clippy' 'usage of an `unsafe` block' \
  append hook/src/lib.rs 'unsafe fn planted_unsafe() {}

pub fn planted() {
    unsafe { planted_unsafe() }
}'

# black_box keeps Clippy from rejecting the assertion before the test can run.
plant 'failing test' 'tests' 'planted_failure ... FAILED' \
  append hook/src/lib.rs '#[cfg(test)]
mod planted {
    #[test]
    fn planted_failure() {
        assert_eq!(std::hint::black_box(1), 2);
    }
}'

# The four parts of the rule for which repositories count as Ubuntu's. Without
# one of them, export lists packages that a new machine cannot install.
rule() {
  plant "$1" 'tests' 'counts_only_this_release_of_ubuntu ... FAILED' \
    sed -i "$2" cli/src/export.rs
}

rule 'any origin counts as Ubuntu' \
  's/let counts = origin == "Ubuntu"/let counts = !origin.is_empty()/'
rule 'a repository without a version counts' \
  's/&& field("v").is_some_and(.*)$/\&\& !release.is_empty()/'
rule 'another release of Ubuntu counts' \
  's/&& field("n") == Some(codename)/\&\& field("n").is_some()/'
rule 'proposed updates count' \
  's/ends_with("-proposed")/ends_with("-planted")/'

# A boot loader left as a package to install removes the new computer's own.
plant 'fewer boot packages are tied to the computer' 'tests' \
  'puts_each_package_in_one_part ... FAILED' \
  sed -i 's/\["grub", "systemd-boot",/["grub-pc", "systemd-boot",/' cli/src/export.rs

# A missing name that ends in + would install the one without it.
plant 'a name that ends in + or - is written as it is' 'tests' \
  'writes_native_after_a_name_that_apt_would_read_as_a_request ... FAILED' \
  sed -i "s/ends_with(\['+', '-'\])/ends_with(['*', '?'])/" cli/src/export.rs

echo "plants: $((total - ${#missed[@]})) of $total caught"
if ((${#missed[@]} > 0)); then
  printf 'plants: not caught: %s\n' "${missed[@]}"
  exit 1
fi
