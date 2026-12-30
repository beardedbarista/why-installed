#!/usr/bin/env bash
# Installs or removes the hook on this machine: sudo scripts/hook.sh install
# Build it first with `make build`.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

program=/usr/local/lib/why-installed/hook
config=/etc/apt/apt.conf.d/90why-installed
log_dir=/var/log/why-installed
log=$log_dir/hook.log

# Apt must go on as before if the hook is missing, fails or hangs.
line="DPkg::Pre-Invoke {\"[ ! -x $program ] || timeout 2 $program >/dev/null 2>&1 || true\";};"

die() {
  echo "hook.sh: $*" >&2
  exit 2
}

need_root() {
  ((EUID == 0)) || die "this needs root: sudo scripts/hook.sh $1"
}

# The log must be a plain file in a real folder. The hook could not write to
# anything else, and through a link, chown and chmod would change another file.
check_log_path() {
  local path
  for path in "$log_dir" "$log"; do
    [[ ! -L $path ]] || die "$path is a symbolic link"
  done
  [[ ! -e $log_dir || -d $log_dir ]] || die "$log_dir is not a folder"
  [[ ! -e $log || -f $log ]] || die "$log is not a regular file"
}

install_hook() {
  [[ -f dist/hook ]] || die 'dist/hook is missing: run `make build` first'
  check_log_path

  install -d -m 755 -o root -g root "${program%/*}"
  install -m 755 -o root -g root dist/hook "$program"

  install -d -m 750 -o root -g adm "$log_dir"
  # An existing log is kept as it is.
  [[ -e $log ]] || install -m 640 -o root -g adm /dev/null "$log"
  chown root:adm "$log"
  chmod 640 "$log"

  # Last, and moved into place whole, so that apt never reads half a file or
  # points at a half-installed hook. Apt ignores names that end in `~`.
  printf '%s\n' "$line" >"$config~"
  chown root:root "$config~"
  chmod 644 "$config~"
  mv -f "$config~" "$config"
  echo "installed: apt installs are now recorded in $log"
}

uninstall_hook() {
  # First, so that apt never points at a half-removed hook.
  rm -f "$config" "$config~"
  rm -f "$program"
  [[ ! -d ${program%/*} ]] || rmdir --ignore-fail-on-non-empty "${program%/*}"
  echo 'uninstalled'
  [[ ! -e $log ]] || echo "the log is kept: $log"
}

case "$#:${1-}" in
  1:install)
    need_root install
    install_hook
    ;;
  1:uninstall)
    need_root uninstall
    uninstall_hook
    ;;
  *) die 'usage: sudo scripts/hook.sh install|uninstall' ;;
esac
