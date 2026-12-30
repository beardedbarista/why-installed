#!/usr/bin/env bash
# Cargo silently skips the shared lints for a member that does not opt in.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

metadata=$(cargo metadata --no-deps --offline --format-version 1)
manifests=$(jq -r '.packages[].manifest_path' <<<"$metadata")
if [[ -z $manifests ]]; then
  echo 'check-lints: found no workspace members'
  exit 1
fi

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
done <<<"$manifests"
exit "$failed"
