#!/usr/bin/env bash
# The dependency rule: `hook` has no dependencies, `why-installed` uses only
# `rusqlite` and `hook`, and dependencies.allow lists every outside crate.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "${BASH_SOURCE[0]}")/.."

failed=0
fail() {
  echo "check-deps: $*"
  failed=1
}

# First what the manifests declare. This needs no lock file, so a new dependency
# is named here even before Cargo.lock lists it. It covers dev, build, optional
# and platform-specific dependencies.
metadata=$(cargo metadata --no-deps --offline --format-version 1)
declared=$(jq -r '.packages[] | .name as $package | .dependencies[] | "\($package) \(.name)"' <<<"$metadata")
while read -r package dependency; do
  case "$package $dependency" in
    ' ' | 'why-installed rusqlite' | 'why-installed hook') ;;
    'hook '*) fail "hook must have no dependencies, but has $dependency" ;;
    *) fail "$package must not depend on $dependency" ;;
  esac
done <<<"$declared"
((failed == 0)) || exit 1

# Then every crate that is really built, at its exact version.
members=$(jq -r '.packages[].name' <<<"$metadata")
tree=$(cargo tree --locked --workspace -e normal,build,dev --prefix none -f '{p}')
used=()
while read -r name version source; do
  source=${source%'(*)'}
  source=${source#'(proc-macro)'}
  source=${source# }
  source=${source% }
  [[ -n $name ]] || continue
  if [[ $source == '(/'* ]] && grep -qxF -- "$name" <<<"$members"; then
    continue
  fi
  [[ -z $source ]] || fail "$name does not come from crates.io: $source"
  used+=("$name ${version#v}")
done <<<"$tree"

actual=$(printf '%s\n' "${used[@]}" | sed '/^$/d' | sort -u)
allowed=$(sed -e '/^[[:space:]]*#/d' -e '/^[[:space:]]*$/d' dependencies.allow | sort -u)

extra=$(comm -23 <(echo "$actual") <(echo "$allowed"))
unused=$(comm -13 <(echo "$actual") <(echo "$allowed"))
while read -r crate; do
  [[ -z $crate ]] || fail "$crate is used but not listed in dependencies.allow"
done <<<"$extra"
while read -r crate; do
  [[ -z $crate ]] || fail "$crate is listed in dependencies.allow but not used"
done <<<"$unused"
exit "$failed"
