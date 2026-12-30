#!/usr/bin/env bash
# The dependency rule: the workspace holds only `hook`, in hook/, and
# `why-installed`, in cli/. `hook` has no dependencies; `why-installed` uses only
# `hook`, by path, and `rusqlite`, at an exact version from crates.io with
# default features off and only `bundled` on; and dependencies.allow lists every
# outside crate.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "${BASH_SOURCE[0]}")/.."

failed=0
fail() {
  echo "check-deps: $*"
  failed=1
}

# First what the manifests declare. This needs no lock file, so a new dependency
# is named here even before Cargo.lock lists it. The members come first: any
# member is trusted below, so another could stand in for an outside crate through
# [patch]. It covers dev, build, optional and platform-specific dependencies, and
# features that a package's own [features] table turns on in rusqlite.
metadata=$(cargo metadata --no-deps --offline --format-version 1)
problems=$(jq -r '
  (.workspace_root + "/") as $root
  | ($root + "hook") as $hook
  | {"hook": "hook", "why-installed": "cli"} as $folders
  | ([.packages[].name] as $names
      | $folders | to_entries[] | select(.key | IN($names[]) | not)
      | "the workspace lacks the member \(.key), in \(.value)/"),
    (.packages[] | .name as $package
      | (.manifest_path | ltrimstr($root)) as $manifest
      | if $folders[$package] == null then
          "the workspace must not have the member \($package), with the manifest \($manifest)"
        elif $manifest != "\($folders[$package])/Cargo.toml" then
          "the member \($package) must be in \($folders[$package])/, but its manifest is \($manifest)"
        else empty end),
    (.packages[] | .name as $package
    | (.dependencies[]
      | "\($package) depends on \(.name)" as $on
      | if $package == "hook" then
          "hook must have no dependencies, but has \(.name)"
        elif $package != "why-installed" or (.name != "hook" and .name != "rusqlite") then
          "\($package) must not depend on \(.name)"
        else
          (.kind // empty | "\($on) as a \(.)-dependency; only a normal dependency is allowed"),
          (select(.optional) | "\($on) as optional; it must always be built"),
          (.target // empty | "\($on) only for the platform \(.); it must be for every platform"),
          (.rename // empty | "\($on) under the name \(.); it must keep its own name"),
          if .name == "hook" then
            select(.path != $hook) | "\($on) from elsewhere; it must be the path ../hook"
          else
            (select(.source != "registry+https://github.com/rust-lang/crates.io-index")
              | "\($on) from \(.source // .path); it must come from crates.io"),
            (select(.req | test("^=[0-9]+\\.[0-9]+\\.[0-9]+$") | not)
              | "\($on) without an exact version: it asks for \(.req), not =x.y.z"),
            (select(.uses_default_features) | "\($on) with default features on; they must be off"),
            (select(.features != ["bundled"])
              | "\($on) with the features [\(.features | join(", "))]; they must be exactly bundled")
          end
        end),
    (.features | to_entries[] | .key as $feature | .value[]
      | select(test("^rusqlite\\??/"))
      | "\($package) turns on \(.) in its feature \($feature); only bundled is allowed"))
' <<<"$metadata")
while read -r problem; do
  [[ -z $problem ]] || fail "$problem"
done <<<"$problems"
((failed == 0)) || exit 1

# Then every crate in the build, at its exact version. Those that only another
# platform needs count too: Cargo.lock holds them, and contributors may build them.
members=$(jq -r '.packages[].name' <<<"$metadata")
tree=$(cargo tree --locked --workspace --target all -e normal,build,dev --prefix none -f '{p}')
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
