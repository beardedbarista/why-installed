#!/usr/bin/env bash
# Cargo silently skips the shared lints for a member that does not opt in, and
# Clippy's allow_attributes does not see an inner `#![allow]`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

metadata=$(cargo metadata --no-deps --offline --format-version 1)
manifests=$(jq -r '.packages[].manifest_path' <<<"$metadata")
if [[ -z $manifests ]]; then
  echo 'check-lints: found no workspace members'
  exit 1
fi

# `#![allow(` or `#![cfg_attr(..., allow(` at the start of a line. The whole file
# is matched at once, so any whitespace, line breaks included, may sit between
# the parts. It stops habit and accident, not deliberate disguise.
# Known: one inside a block comment or string is rejected too. That errs safe.
inner_allow='(?m)^\s*#\s*!\s*\[\s*(cfg_attr\b[^\]]*?\b)?allow\s*\('

failed=0
while read -r manifest; do
  if ! awk '
    /^[[:space:]]*\[/ { in_lints = /^[[:space:]]*\[lints\][[:space:]]*(#.*)?$/ }
    in_lints && /^[[:space:]]*workspace[[:space:]]*=[[:space:]]*true[[:space:]]*(#.*)?$/ { found = 1 }
    END { exit !found }
  ' "$manifest"; then
    echo "check-lints: ${manifest#"$PWD"/} lacks [lints] with workspace = true"
    failed=1
  fi

  # grep exits 1 when nothing matches, and higher when it could not search.
  status=0
  sources=$(grep -rlPz --include='*.rs' -- "$inner_allow" "${manifest%/*}") || status=$?
  ((status <= 1)) || exit "$status"
  while read -r source; do
    [[ -z $source ]] && continue
    echo "check-lints: ${source#"$PWD"/} has an inner allow attribute;" \
      'use #[expect(lint, reason = "...")] instead'
    failed=1
  done <<<"$sources"
done <<<"$manifests"
exit "$failed"
