#!/usr/bin/env bash
# The one check. Run it with `make check`: it needs the tools in the Dockerfile.
# It checks the copy of the tree it is in, and stops at the first failure.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.cache/target}"

step() {
  local name=$1
  shift
  echo "==> $name"
  if ! "$@"; then
    echo "check failed at step: $name"
    exit 1
  fi
}

step 'format' cargo fmt --all --check
step 'lint rules' scripts/check-lints.sh
step 'dependencies' scripts/check-deps.sh
step 'clippy' cargo clippy --workspace --all-targets --locked -- -D warnings
step 'tests' cargo test --workspace --locked
echo 'all checks passed'
