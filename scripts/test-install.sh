#!/usr/bin/env bash
# Real apt installs with the hook, each scenario in a fresh Ubuntu container.
# Run it with `make test-install`, which builds the hook first.
#
# Without arguments this runs on the host and only starts containers. With
# `--in-container NAME` it runs one scenario inside one, as a user with sudo.
# It never touches the host's apt.
set -euo pipefail
export LC_ALL=C

scenarios=(record missing crash-signal crash-exit sleep reinstall uninstall)

# ---- on the host ----

run_all() {
  cd "$(dirname "${BASH_SOURCE[0]}")/.."
  docker compose build install-test

  local output passed=0 failed=0 scenario status
  output=$(mktemp)
  trap "rm -f '$output'" EXIT

  for scenario in "${scenarios[@]}"; do
    echo
    echo "== $scenario"
    status=0
    docker compose run --rm -T install-test \
      /work/scripts/test-install.sh --in-container "$scenario" </dev/null 2>&1 |
      tee "$output" || status=$?
    passed=$((passed + $(grep -c '^PASS ' "$output" || true)))
    failed=$((failed + $(grep -c '^FAIL ' "$output" || true)))
    # A scenario counts only if it reached its own last line.
    if ((status != 0)) || ! grep -qx "END $scenario" "$output"; then
      echo "FAIL scenario $scenario ran to the end"
      echo "  expected: the line 'END $scenario' and exit code 0"
      echo "  found:    exit code $status"
      failed=$((failed + 1))
    fi
  done

  echo
  echo "test-install: $passed checks passed, $failed failed, in ${#scenarios[@]} scenarios"
  ((failed == 0 && passed > 0))
}

# ---- in a container ----

program=/usr/local/lib/why-installed/hook
config=/etc/apt/apt.conf.d/90why-installed
log=/var/log/why-installed/hook.log
history=/var/log/apt/history.log
ran=/tmp/fake-hook-ran

pass() {
  echo "PASS $*"
}

# fail WHAT EXPECTED FOUND
fail() {
  echo "FAIL $1"
  echo "  expected: $2"
  echo "  found:    $3"
}

# same WHAT EXPECTED FOUND
same() {
  if [[ $2 == "$3" ]]; then
    pass "$1: $3"
  else
    fail "$1" "$2" "$3"
  fi
}

# quietly COMMAND...: shows the output only if the command fails.
quietly() {
  local status=0
  "$@" >/tmp/quiet.log 2>&1 </dev/null || status=$?
  ((status == 0)) || tail -n 40 /tmp/quiet.log
  return "$status"
}

# as_sam_in_web COMMAND...: the way the owner installs, from a project folder.
as_sam_in_web() {
  (cd /home/sam/web && quietly "$@")
}

installed() {
  dpkg-query -W -f '${db:Status-Status}' "$1" 2>/dev/null | grep -qx installed
}

# check_install WHAT PACKAGE: installs it, and requires that apt succeeded.
check_install() {
  local status=0
  as_sam_in_web sudo apt-get install -y "$2" || status=$?
  if ((status == 0)) && installed "$2"; then
    pass "$1: apt-get install -y $2 succeeded"
  else
    fail "$1" "apt-get install -y $2 to succeed" "exit code $status"
  fi
}

log_lines() {
  sudo cat "$log" | wc -l
}

prepare() {
  quietly sudo apt-get update
  quietly sudo /work/scripts/hook.sh install
}

# fake_hook BODY: replaces the hook with a script that notes that it ran.
fake_hook() {
  printf '#!/bin/sh\necho ran >>%s\n%s\n' "$ran" "$1" | sudo tee "$program" >/dev/null
  sudo chmod 755 "$program"
}

check_fake_ran() {
  if [[ -s $ran ]]; then
    pass 'apt did run the replacement hook'
  else
    fail 'apt ran the replacement hook' "a line in $ran" 'no such file'
  fi
}

# check_line WHAT NUMBER COMMAND: line NUMBER of the hook log, against apt's log.
check_line() {
  local what=$1 number=$2 command=$3
  local line version time uid folder logged
  line=$(sudo sed -n "${number}p" "$log")
  IFS=$'\t' read -r version time uid folder logged <<<"$line"
  same "$what: format version" 1 "$version"
  same "$what: folder" /home/sam/web "$folder"
  same "$what: user ID is sam's" "$(id -u sam)" "$uid"
  same "$what: command" "$command" "$logged"

  # The entry apt wrote for this command: its blank-line separated block.
  local entry start apt_command started
  entry=$(awk -v RS= -v want="Commandline: $command" \
    'index($0 "\n", "\n" want "\n") { entry = $0 } END { print entry }' "$history")
  apt_command=$(sed -n 's/^Commandline: //p' <<<"$entry")
  start=$(sed -n 's/^Start-Date: //p' <<<"$entry")
  if [[ -n $logged && $logged == "$apt_command" ]]; then
    pass "$what: apt's Commandline equals the hook's command: $apt_command"
  else
    fail "$what: apt's Commandline equals the hook's command" \
      "the same, and not empty" "hook '$logged', apt '$apt_command'"
  fi
  if [[ -z $start || -z $time ]]; then
    fail "$what: times" 'a hook time and a Start-Date' "hook '$time', Start-Date '$start'"
    return
  fi
  started=$(date -d "$start" +%s)
  if ((time <= started)); then
    pass "$what: hook time $time is not later than Start-Date $started ($start)"
  else
    fail "$what: hook time is not later than Start-Date" "at most $started ($start)" "$time"
  fi
}

scenario_record() {
  apt --version
  prepare
  # Runs after the hook, and notes what apt had done by then.
  printf 'DPkg::Pre-Invoke {"%s";};\n' \
    "grep -c ^Start-Date: $history >>/tmp/entries-at-hook; readlink /proc/\$PPID/cwd >>/tmp/apt-folder || true" |
    sudo tee /etc/apt/apt.conf.d/91probe >/dev/null

  local before
  before=$(grep -c '^Start-Date:' "$history" || true)
  check_install 'real hook' hello
  same 'apt runs its hooks from' /tmp "$(cat /tmp/apt-folder)"
  same "apt had not yet written this install's Start-Date when the hooks ran (entries then)" \
    "$before" "$(cat /tmp/entries-at-hook)"
  same 'apt wrote one entry for the install (entries after)' \
    "$((before + 1))" "$(grep -c '^Start-Date:' "$history")"
  same 'lines in the hook log after one install' 1 "$(log_lines)"
  check_line 'apt-get' 1 'apt-get install -y hello'
  sudo rm /etc/apt/apt.conf.d/91probe

  as_sam_in_web sudo apt install -y tree
  same 'lines in the hook log after a second install' 2 "$(log_lines)"
  check_line 'apt' 2 'apt install -y tree'

  local status=0
  sudo "$program" || status=$?
  same 'the hook run without apt exits' 0 "$status"
  same 'the hook run without apt writes nothing (lines)' 2 "$(log_lines)"

  sudo rm "$log"
  check_install 'log removed' sl
  if sudo test -e "$log"; then
    fail 'the hook never creates the log' "no $log" 'the file exists'
  else
    pass 'the hook never creates the log'
  fi
}

scenario_missing() {
  prepare
  sudo rm "$program"
  same 'apt is still configured to run the hook' 1 "$(grep -c "$program" "$config")"
  check_install 'hook missing' hello
}

scenario_crash-signal() {
  prepare
  fake_hook 'kill -SEGV $$'
  check_install 'hook killed by SIGSEGV' hello
  check_fake_ran
}

scenario_crash-exit() {
  prepare
  fake_hook 'exit 101'
  check_install 'hook exiting 101' hello
  check_fake_ran
}

# timed_install: installs hello and sets `took` to the milliseconds it needed.
timed_install() {
  local from to
  from=$(date +%s%N)
  check_install "$1" hello
  to=$(date +%s%N)
  took=$(((to - from) / 1000000))
  quietly sudo apt-get remove -y hello
}

scenario_sleep() {
  prepare
  # Fetch the package once, so that neither timed install waits for a download.
  quietly sudo apt-get install -y --download-only hello
  quietly sudo apt-get install -y hello
  quietly sudo apt-get remove -y hello

  local took normal asleep added
  timed_install 'real hook'
  normal=$took
  fake_hook 'exec sleep 60'
  timed_install 'hook sleeping 60 s'
  asleep=$took
  check_fake_ran
  added=$((asleep - normal))
  echo "normal install: $normal ms; with the sleeping hook: $asleep ms"
  if ((added < 5000)); then
    pass "a hook that sleeps for 60 s adds $added ms, which is less than 5000 ms"
  else
    fail 'a sleeping hook adds little time' 'less than 5000 ms' "$added ms"
  fi
}

# The installed files with their owners and modes, and what they hold.
state() {
  sudo stat -c '%n %U:%G %a' "${program%/*}" "$program" "$config" "${log%/*}" "$log"
  sudo sha256sum "$program" "$config" "$log"
}

scenario_reinstall() {
  local status=0 message
  message=$(/work/scripts/hook.sh install 2>&1) || status=$?
  same 'hook.sh without root exits' 2 "$status"
  same 'hook.sh without root says why' \
    'hook.sh: this needs root: sudo scripts/hook.sh install' "$message"

  mkdir -p /tmp/unbuilt/scripts
  cp /work/scripts/hook.sh /tmp/unbuilt/scripts/
  status=0
  message=$(sudo /tmp/unbuilt/scripts/hook.sh install 2>&1) || status=$?
  same 'hook.sh without dist/hook exits' 2 "$status"
  same 'hook.sh without dist/hook says what to run' \
    'hook.sh: dist/hook is missing: run `make build` first' "$message"

  prepare
  check_install 'real hook' hello
  same "sam, in the adm group, can read the log without sudo (lines)" 1 "$(wc -l <"$log")"
  local first
  first=$(state)
  quietly sudo /work/scripts/hook.sh install
  if [[ $(state) == "$first" ]]; then
    pass 'installing twice changes nothing, and keeps the log'
  else
    fail 'installing twice changes nothing' "$first" "$(state)"
  fi
  same 'owner and mode of the program' 'root:root 755' "$(stat -c '%U:%G %a' "$program")"
  same 'owner and mode of the configuration' 'root:root 644' "$(stat -c '%U:%G %a' "$config")"
  same 'owner and mode of the log folder' 'root:adm 750' "$(stat -c '%U:%G %a' "${log%/*}")"
  same 'owner and mode of the log' 'root:adm 640' "$(stat -c '%U:%G %a' "$log")"
  same 'the configuration line' \
    "DPkg::Pre-Invoke {\"[ ! -x $program ] || timeout 2 $program >/dev/null 2>&1 || true\";};" \
    "$(cat "$config")"
}

scenario_uninstall() {
  prepare
  check_install 'real hook' hello
  local kept message left=()
  kept=$(sudo cat "$log")
  message=$(sudo /work/scripts/hook.sh uninstall)
  if grep -qF -- "$log" <<<"$message"; then
    pass "uninstall prints where the log is: $log"
  else
    fail 'uninstall prints where the log is' "$log" "$message"
  fi
  for path in "$program" "$config"; do
    [[ ! -e $path ]] || left+=("$path")
  done
  same 'files left by uninstall' '' "${left[*]}"
  check_install 'after uninstall' tree
  if [[ -n $kept && $(sudo cat "$log") == "$kept" ]]; then
    pass 'the log remains after uninstall, unchanged'
  else
    fail 'the log remains after uninstall' "$kept" "$(sudo cat "$log" 2>&1)"
  fi
}

case "${1-}" in
  '') run_all ;;
  --in-container)
    # Never run a scenario on a real machine.
    [[ -e /.dockerenv && $(id -un) == sam ]] || {
      echo 'test-install: scenarios run only in the test container' >&2
      exit 2
    }
    "scenario_$2"
    echo "END $2"
    ;;
  *)
    echo 'usage: scripts/test-install.sh' >&2
    exit 2
    ;;
esac
