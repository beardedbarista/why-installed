#!/usr/bin/env bash
# Real apt installs with the hook, each scenario in a fresh container of Ubuntu
# 24.04, and some of 26.04 as well.
# Run it with `make test-install`, which builds the hook first.
#
# Without arguments this runs on the host and only starts containers. With
# `--in-container NAME` it runs one scenario inside one, as a user with sudo.
# It never touches the host's apt.
set -euo pipefail
export LC_ALL=C

# Which folder `why` then shows for installs that are awkward to tell apart.
folder_scenarios=(quick-runs same-second failed-and-stopped six-at-once
  clock-set-back aptitude new-logs full-disk-0 full-disk-40 full-disk-110)
scenarios=(record missing crash-signal crash-exit sleep reinstall uninstall
  kinds automatic broken-log short-write deleted-folder import
  zone no-date hanging-date why export "${folder_scenarios[@]}")
scenarios_26=(record import export "${folder_scenarios[@]}")

# ---- on the host ----

# run_scenarios UBUNTU SERVICE COUNTS SCENARIO...: runs each in a container of
# SERVICE, prints what it said when it has ended, and writes to COUNTS how many
# checks passed and failed.
run_scenarios() {
  local ubuntu=$1 service=$2 counts=$3
  shift 3

  local output passed=0 failed=0 scenario status full
  output=$work/output-$ubuntu
  for scenario in "$@"; do
    full=''
    [[ $scenario != full-disk-* ]] || full=-full
    status=0
    docker compose run --rm -T "$service$full" \
      /work/scripts/test-install.sh --in-container "$scenario" </dev/null \
      >"$output" 2>&1 || status=$?
    # A scenario counts only if it reached its own last line.
    if ((status != 0)) || ! grep -qx "END $scenario" "$output"; then
      {
        echo "FAIL scenario $scenario ran to the end"
        echo "  expected: the line 'END $scenario' and exit code 0"
        echo "  found:    exit code $status"
      } >>"$output"
    fi
    passed=$((passed + $(grep -c '^PASS ' "$output" || true)))
    failed=$((failed + $(grep -c '^FAIL ' "$output" || true)))
    # The other Ubuntu prints too. One at a time, so that each is whole.
    {
      flock 9
      echo
      echo "== $scenario on Ubuntu $ubuntu"
      cat "$output"
    } 9>"$work/lock"
  done
  echo "$passed $failed" >"$counts"
}

run_all() {
  cd "$(dirname "${BASH_SOURCE[0]}")/.."
  docker compose build install-test install-test-26

  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT

  # Side by side.
  run_scenarios 24.04 install-test "$work/24" "${scenarios[@]}" &
  run_scenarios 26.04 install-test-26 "$work/26" "${scenarios_26[@]}" &
  wait

  local passed=0 failed=0 counts more_passed more_failed
  for counts in "$work/24" "$work/26"; do
    # A side that ended early has written nothing.
    if ! read -r more_passed more_failed <"$counts"; then
      echo "FAIL the scenarios of one Ubuntu did not all run"
      more_passed=0 more_failed=1
    fi
    passed=$((passed + more_passed))
    failed=$((failed + more_failed))
  done

  echo
  echo "test-install: $passed checks passed, $failed failed, in ${#scenarios[@]} scenarios on 24.04 and ${#scenarios_26[@]} on 26.04"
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

# read_fields LINE: sets version, time, offset, uid, position, folder and
# logged. A tab would not do as the separator: `read` takes two of them for one.
read_fields() {
  IFS=$'\x1f' read -r version time offset uid position folder logged \
    <<<"${1//$'\t'/$'\x1f'}"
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

# check_line WHAT NUMBER COMMAND SINCE: line NUMBER of the hook log, against
# apt's log. SINCE is a time taken before the install.
check_line() {
  local what=$1 number=$2 command=$3 since=$4
  local version time offset uid position folder logged
  read_fields "$(sudo sed -n "${number}p" "$log")"
  same "$what: format version" 3 "$version"
  # The line break before the entry's Start-Date is where apt's log ended.
  local ended
  ended=$(awk -v want="Commandline: $command" '
    /^Start-Date:/ { before = at - 1 }
    $0 == want { found = before }
    { at += length($0) + 1 }
    END { print found }' "$history")
  same "$what: size of apt's log before its entry" "$ended" "$position"
  same "$what: offset from UTC" 0 "$offset"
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
  if ((time >= since)); then
    pass "$what: hook time $time is not earlier than the start of the install, $since"
  else
    fail "$what: hook time is not earlier than the start of the install" \
      "at least $since" "$time"
  fi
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

  local before since
  before=$(grep -c '^Start-Date:' "$history" || true)
  since=$(date +%s)
  check_install 'real hook' hello
  same 'apt runs its hooks from' /tmp "$(cat /tmp/apt-folder)"
  same "apt had not yet written this install's Start-Date when the hooks ran (entries then)" \
    "$before" "$(cat /tmp/entries-at-hook)"
  same 'apt wrote one entry for the install (entries after)' \
    "$((before + 1))" "$(grep -c '^Start-Date:' "$history")"
  same 'lines in the hook log after one install' 1 "$(log_lines)"
  check_line 'apt-get' 1 'apt-get install -y hello' "$since"

  sudo rm /tmp/apt-folder /tmp/entries-at-hook
  before=$(grep -c '^Start-Date:' "$history")
  since=$(date +%s)
  as_sam_in_web sudo apt install -y tree
  same 'apt install: apt runs its hooks from' /tmp "$(cat /tmp/apt-folder)"
  same "apt install: no Start-Date for it yet when the hooks ran (entries then)" \
    "$before" "$(cat /tmp/entries-at-hook)"
  same 'lines in the hook log after a second install' 2 "$(log_lines)"
  check_line 'apt' 2 'apt install -y tree' "$since"
  sudo rm /etc/apt/apt.conf.d/91probe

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

# refuses_log WHAT WHY: hook.sh must refuse to install, say why, and install nothing.
refuses_log() {
  local status=0 message
  message=$(sudo /work/scripts/hook.sh install 2>&1) || status=$?
  same "hook.sh with $1 exits" 2 "$status"
  same "hook.sh with $1 says why" "hook.sh: $2" "$message"
  if [[ -e $config || -e $program ]]; then
    fail "hook.sh with $1 installs nothing" 'no program or configuration' 'one of them'
    sudo rm -f "$config" "$program"
  else
    pass "hook.sh with $1 installs nothing"
  fi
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

  # A log path that is not a plain file: refused before anything is changed.
  local dir=${log%/*} secret=/tmp/secret
  sudo install -m 600 /dev/null "$secret"
  sudo mkdir -p "$log"
  refuses_log 'a folder as the log' "$log is not a regular file"
  sudo rmdir "$log"
  sudo ln -s "$secret" "$log"
  refuses_log 'a link as the log' "$log is a symbolic link"
  sudo rm "$log"
  sudo rmdir "$dir"
  sudo ln -s /tmp "$dir"
  refuses_log 'a link as the log folder' "$dir is a symbolic link"
  sudo rm "$dir"
  sudo touch "$dir"
  refuses_log 'a file as the log folder' "$dir is not a folder"
  sudo rm "$dir"
  same 'the file a link pointed at keeps its owner and mode' 'root:root 600' \
    "$(stat -c '%U:%G %a' "$secret")"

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

  quietly sudo /work/scripts/hook.sh install
  check_install 'installed again after uninstall' sl
  same 'installed again: the old line is kept and one is added (lines)' 2 "$(log_lines)"
}

# check_new_line WHAT BEFORE FOLDER UID COMMAND: exactly one line was added to
# the BEFORE there were, and its fields decode to these.
check_new_line() {
  local what=$1 before=$2 folder=$3 uid=$4 command=$5
  same "$what: lines added" 1 "$(($(log_lines) - before))"
  local logged_uid logged_folder logged_command
  IFS=$'\x1f' read -r _ _ _ logged_uid _ logged_folder logged_command \
    <<<"$(sudo tail -n 1 "$log" | tr '\t' '\037')"
  # %b reads the escapes of the log format: \\ \t \n \xNN.
  if [[ $(printf '%b.' "$logged_folder") == "$folder." ]]; then
    pass "$what: folder reads back as ${folder@Q}"
  else
    fail "$what: folder" "${folder@Q}" "$logged_folder"
  fi
  same "$what: user ID" "$uid" "$logged_uid"
  same "$what: command" "$command" "$logged_command"
}

# Other ways of installing than the two in `record`.
scenario_kinds() {
  prepare
  quietly sudo apt-get install -y aptitude
  local me before odd status=0
  me=$(id -u)

  before=$(log_lines)
  as_sam_in_web sudo aptitude install -y hello
  if installed hello; then
    pass 'aptitude installed hello'
  else
    fail 'aptitude' 'hello to be installed' 'it is not'
  fi
  check_new_line 'aptitude' "$before" /home/sam/web "$me" 'aptitude install -y hello'

  before=$(log_lines)
  as_sam_in_web sudo apt-get remove -y hello
  check_new_line 'remove' "$before" /home/sam/web "$me" 'apt-get remove -y hello'

  # A space, a tab, a backslash, a newline and a byte that is not UTF-8.
  odd=$'/home/sam/web/a b\tc\\d\ne\xfff'
  mkdir "$odd"
  before=$(log_lines)
  (cd "$odd" && quietly sudo apt-get install -y hello)
  check_new_line 'odd folder name' "$before" "$odd" "$me" 'apt-get install -y hello'
  quietly sudo apt-get remove -y hello

  before=$(log_lines)
  as_sam_in_web sudo sh -c 'cd /tmp && apt-get install -y hello'
  check_new_line 'sudo sh -c with cd' "$before" /tmp "$me" 'apt-get install -y hello'
  quietly sudo apt-get remove -y hello

  before=$(log_lines)
  as_sam_in_web sudo env -u SUDO_UID apt-get install -y hello
  check_new_line 'root without sudo' "$before" /home/sam/web 0 'apt-get install -y hello'

  before=$(log_lines)
  as_sam_in_web sudo apt-get install -y no-such-package >/dev/null || status=$?
  same 'installing a package that does not exist exits' 100 "$status"
  same 'installing a package that does not exist writes nothing (lines)' \
    "$before" "$(log_lines)"
}

# Installs that no apt command started, so there is no folder to record.
scenario_automatic() {
  prepare
  quietly sudo apt-get install -y python3-apt
  echo 'DPkg::Pre-Invoke {"echo ran >>/tmp/hooks-ran";};' |
    sudo tee /etc/apt/apt.conf.d/91probe >/dev/null
  local before
  before=$(log_lines)
  as_sam_in_web sudo python3 -c \
    'import apt; cache = apt.Cache(); cache["hello"].mark_install(); cache.commit()'
  if installed hello && [[ -s /tmp/hooks-ran ]]; then
    pass 'a python3-apt program installed hello, and apt ran its hooks'
  else
    fail 'python3-apt' 'hello installed and the hooks run' 'one of them did not happen'
  fi
  same 'python3-apt writes nothing (lines)' "$before" "$(log_lines)"
}

# hello_output NAME: installs hello, keeps what apt printed as NAME, removes it.
hello_output() {
  local status=0
  (cd /home/sam/web && sudo "${@:2}" apt-get install -y hello </dev/null \
    >"/tmp/$1.out" 2>"/tmp/$1.err") || status=$?
  if ((status == 0)) && installed hello; then
    pass "$1: apt-get install -y hello succeeded"
  else
    fail "$1" 'apt-get install -y hello to succeed' "exit code $status"
  fi
  quietly sudo apt-get remove -y hello
}

# check_same_output NAME: apt printed what it prints without the hook.
check_same_output() {
  if cmp -s /tmp/bare.out "/tmp/$1.out" && cmp -s /tmp/bare.err "/tmp/$1.err"; then
    pass "$1: apt printed the same as without the hook"
  else
    fail "$1: output" 'the same as without the hook' \
      "$(diff /tmp/bare.out "/tmp/$1.out"; diff /tmp/bare.err "/tmp/$1.err")"
  fi
}

scenario_broken-log() {
  quietly sudo apt-get update
  quietly sudo apt-get install -y hello
  quietly sudo apt-get remove -y hello
  hello_output bare
  quietly sudo /work/scripts/hook.sh install

  # Root without this capability cannot read the folder apt was run from.
  hello_output 'no SYS_PTRACE' setpriv --bounding-set=-sys_ptrace --inh-caps=-sys_ptrace
  check_same_output 'no SYS_PTRACE'
  # The removal afterwards has the capability, so only installs are counted.
  same 'without SYS_PTRACE the install writes nothing (install lines)' \
    0 "$(sudo grep -c 'apt-get install' "$log" || true)"

  sudo ln -sf /dev/full "$log"
  hello_output 'full disk'
  check_same_output 'full disk'

  sudo rm "$log"
  sudo mkdir "$log"
  hello_output 'log is a folder'
  check_same_output 'log is a folder'
}

# A log that can take only part of the line, as on a nearly full disk. A file
# size limit cuts the write short in the same way. The log is mostly a hole.
scenario_short-write() {
  prepare
  local limit=204800 size old lines
  size=$((limit * 1024 - 56))
  sudo truncate -s $((size - 1)) "$log"
  echo | sudo tee -a "$log" >/dev/null
  old=$(sudo sha256sum <"$log")
  as_sam_in_web sudo bash -c "ulimit -f $limit; exec apt-get install -y hello sl"
  if installed hello && installed sl; then
    pass 'short write: apt succeeded'
  else
    fail 'short write' 'hello and sl installed' 'they are not'
  fi
  same 'short write: size of the log afterwards' "$size" "$(sudo stat -c %s "$log")"
  same 'short write: the log is byte for byte as before' \
    "$old" "$(sudo sha256sum <"$log")"

  # With room again, the next install is recorded after what was there.
  lines=$(log_lines)
  as_sam_in_web sudo apt-get install -y tree
  check_new_line 'after the short write' "$lines" /home/sam/web "$(id -u)" \
    'apt-get install -y tree'
  same 'after the short write: the older log is unchanged' \
    "$old" "$(sudo head -c "$size" "$log" | sha256sum)"
}

# install_from_removed FOLDER: installs hello from FOLDER after removing it, and
# requires one line with that folder's name.
install_from_removed() {
  local before
  before=$(log_lines)
  (cd "$1" && rmdir "$1" && quietly sudo apt-get install -y hello)
  check_new_line "removed ${1##*/}" "$before" "$1" "$(id -u)" 'apt-get install -y hello'
  quietly sudo apt-get remove -y hello
}

# The kernel adds " (deleted)" to the name of a folder that has been removed.
scenario_deleted-folder() {
  prepare
  mkdir /home/sam/web/gone
  install_from_removed /home/sam/web/gone

  # A real folder may end the same way, before and after it is removed.
  local kept='/home/sam/web/old (deleted)' before
  mkdir "$kept"
  before=$(log_lines)
  (cd "$kept" && quietly sudo apt-get install -y hello)
  check_new_line 'real folder ending in (deleted)' "$before" "$kept" "$(id -u)" \
    'apt-get install -y hello'
  quietly sudo apt-get remove -y hello
  install_from_removed "$kept"
}

database=/home/sam/.local/share/why-installed/why.db

# run_import: runs `why-installed import` as sam, away from any project folder,
# and sets `status`, `out` and `err`.
run_import() {
  status=0
  out=$(cd /tmp && "$@" /work/dist/why-installed import 2>/tmp/import.err) || status=$?
  err=$(cat /tmp/import.err)
}

# saved PACKAGE: its rows, with every unknown fact written as NULL.
saved() {
  sqlite3 -nullvalue NULL "$database" \
    "SELECT source, folder, command, uid FROM installs WHERE package = '$1'"
}

# `why-installed import` on real logs.
scenario_import() {
  quietly sudo apt-get update
  # Installed before the hook is, so nothing recorded its folder.
  as_sam_in_web sudo apt-get install -y sqlite3

  # Came with the image, so apt's logs do not explain it. `gti` is a typo.
  printf '%s\n' 'sudo apt install bash gti' 'sudo apt-get install -y hello' \
    >/home/sam/.bash_history

  run_import env XDG_DATA_HOME=/tmp/before-the-hook
  same 'import without the hook exits' 0 "$status"
  same 'import without the hook warns once' \
    "why-installed: warning: the hook is not installed (there is no $log), so folders will be unknown" \
    "$err"

  quietly sudo /work/scripts/hook.sh install
  check_install 'real hook' hello
  as_sam_in_web sudo apt install -y tree

  run_import env
  same 'import exits' 0 "$status"
  same 'import warns about nothing' '' "$err"
  if [[ $out =~ ^'Imported '[1-9][0-9]*' new installs.'$ ]]; then
    pass "import says: $out"
  else
    fail 'import output' 'Imported N new installs.' "$out"
  fi
  run_import env
  same 'a second import exits' 0 "$status"
  same 'a second import adds nothing' 'Imported 0 new installs.' "$out"

  run_import sudo
  same 'import with sudo exits' 2 "$status"
  same 'import with sudo prints no result' '' "$out"
  if [[ $err == *root* ]]; then
    pass "import with sudo says why: $err"
  else
    fail 'import with sudo says why' 'a message about root' "$err"
  fi
  if sudo test -e /root/.local/share/why-installed; then
    fail 'import with sudo makes no database' 'no folder under /root' 'there is one'
  else
    pass 'import with sudo makes no database'
  fi

  same 'owner and mode of the database' 'sam:sam 600' "$(stat -c '%U:%G %a' "$database")"
  same 'owner and mode of its folder' 'sam:sam 700' \
    "$(stat -c '%U:%G %a' "${database%/*}")"

  local me
  me=$(id -u)
  same 'hello: folder, command and user' \
    "apt_log|/home/sam/web|apt-get install -y hello|$me" "$(saved hello)"
  same 'tree: folder, command and user' \
    "apt_log|/home/sam/web|apt install -y tree|$me" "$(saved tree)"
  same 'installed without the hook: folder is NULL' \
    "apt_log|NULL|apt-get install -y sqlite3|$me" "$(saved sqlite3)"
  same 'from bash history: no folder and no user' \
    'shell_history|NULL|apt install bash gti|NULL' "$(saved bash)"
  same 'the typo is not saved' '' "$(saved gti)"
}

# check_zone WHAT PACKAGE OFFSET: the hook's line for the install of PACKAGE
# records OFFSET, and an import under UTC finds its folder and exact time.
check_zone() {
  local what=$1 package=$2 want=$3
  local version time offset uid position folder logged start expected
  read_fields "$(sudo grep "apt-get install -y $package\$" "$log")"
  same "$what: offset in the hook's line" "$want" "$offset"
  start=$(awk -v RS= -v want="Commandline: apt-get install -y $package" \
    'index($0 "\n", "\n" want "\n") { entry = $0 } END { print entry }' "$history" |
    sed -n 's/^Start-Date: //p')
  expected=$(($(date -u -d "$start" +%s) - want))
  if ((time <= expected && expected - time < 60)); then
    pass "$what: apt's Start-Date less the offset is just after the hook's time"
  else
    fail "$what: apt wrote Start-Date in the same zone" "$time or a little more" "$expected"
  fi
  run_import env
  same "$what: import under another zone exits" 0 "$status"
  same "$what: folder, exact time and offset" "/home/sam/web|$expected|$want" \
    "$(sqlite3 "$database" \
      "SELECT folder, time, utc_offset FROM installs WHERE package = '$package'")"
}

# Installs made in zones other than the one they are imported in.
scenario_zone() {
  prepare
  quietly sudo apt-get install -y sqlite3 tzdata
  printf '' >/home/sam/.bash_history
  echo "sam has no TZ, and with one set sudo gives root: $(TZ=XYZ-5:45 sudo printenv TZ || echo none)"

  # A zone given to apt alone, spelled as POSIX rules. Its sign is reversed.
  as_sam_in_web sudo env TZ=XYZ-5:45 apt-get install -y hello
  check_zone 'TZ given to apt' hello 20700

  # The zone of the computer, as most people have it.
  sudo ln -sf /usr/share/zoneinfo/Pacific/Marquesas /etc/localtime
  as_sam_in_web sudo apt-get install -y tree
  # An empty TZ means UTC to apt, whatever the computer's zone.
  as_sam_in_web sudo env TZ= apt-get install -y sl
  sudo ln -sf /usr/share/zoneinfo/Etc/UTC /etc/localtime
  check_zone "the computer's zone" tree -34200
  check_zone 'an empty TZ' sl 0
}

# replace_date BODY: puts a script where the hook looks for `date`. The real one
# is kept as date.real, for this script's own use.
replace_date() {
  sudo mv /usr/bin/date /usr/bin/date.real
  printf '#!/bin/sh\n%s\n' "$1" | sudo tee /usr/bin/date >/dev/null
  sudo chmod 755 /usr/bin/date
}

# check_offsetless WHAT COMMAND: one line in the log, with an empty offset.
check_offsetless() {
  local version time offset uid position folder logged
  same "$1: lines in the hook log" 1 "$(log_lines)"
  read_fields "$(sudo cat "$log")"
  same "$1: version, offset, folder and command" "3||/home/sam/web|$2" \
    "$version|$offset|$folder|$logged"
}

scenario_no-date() {
  prepare
  sudo mv /usr/bin/date /usr/bin/date.real
  check_install 'date missing' hello
  check_offsetless 'date missing' 'apt-get install -y hello'

  # What the hook gives `date`, seen by a `date` that writes it down.
  sudo truncate -s 0 "$log"
  printf '#!/bin/sh\n%s\n' 'env >/tmp/date-env; echo "$@" >/tmp/date-args; echo +0100 >&2; exit 1' |
    sudo tee /usr/bin/date >/dev/null
  sudo chmod 755 /usr/bin/date
  as_sam_in_web sudo env TZ=XYZ-5:45 TZDIR=/tmp/zones apt-get install -y tree
  check_offsetless 'date failing' 'apt-get install -y tree'
  same 'date is asked for the offset' '+%z' "$(cat /tmp/date-args)"
  # The shell that runs the script adds PWD itself.
  same 'date gets LC_ALL, TZ and TZDIR alone' 'LC_ALL=C TZ=XYZ-5:45 TZDIR=/tmp/zones' \
    "$(grep -v '^PWD=' /tmp/date-env | sort | paste -sd ' ')"
}

scenario_hanging-date() {
  prepare
  replace_date 'exec sleep 60'
  local from took
  from=$(date.real +%s)
  check_install 'date hanging' hello
  took=$(($(date.real +%s) - from))
  if ((took < 30)); then
    pass "a date that hangs for 60 s: the install took $took s"
  else
    fail 'a hanging date is stopped' 'an install of less than 30 s' "$took s"
  fi
  local process left=0
  for process in /proc/[0-9]*; do
    [[ $(tr '\0' ' ' <"$process/cmdline" 2>/dev/null) != 'sleep 60 ' ]] || left=$((left + 1))
  done
  same 'the hanging date is left running (processes)' 0 "$left"
  check_offsetless 'date hanging' 'apt-get install -y hello'
}

# run_why ARGS...: runs `why-installed why` as sam, away from any project folder
# and without a terminal, and sets `status`, `out` and `err`.
run_why() {
  status=0
  out=$(cd /tmp && /work/dist/why-installed why "$@" </dev/null 2>/tmp/why.err) || status=$?
  err=$(cat /tmp/why.err)
}

# check_why WHAT STATUS OUT ERR ARGS...
check_why() {
  local what=$1 want_status=$2 want_out=$3 want_err=$4
  run_why "${@:5}"
  same "$what: exit code" "$want_status" "$status"
  same "$what: output" "$want_out" "$out"
  same "$what: errors" "$want_err" "$err"
}

# apt_time COMMAND: when apt says it ran COMMAND, without the seconds.
apt_time() {
  awk -v RS= -v want="Commandline: $1" \
    'index($0 "\n", "\n" want "\n") { entry = $0 } END { print entry }' "$history" |
    sed -n 's/^Start-Date: \(.*\)  \(..:..\):..$/\1 \2/p'
}

prompt='No note yet. Why did you install it? > '
terminal=/tmp/terminal

# wait_for TEXT: waits up to 10 s until the terminal has shown TEXT.
wait_for() {
  for _ in {1..100}; do
    ! grep -qF -- "$1" "$terminal" 2>/dev/null || break
    sleep 0.1
  done
}

# type_keys KEYS: types KEYS, written as for printf.
type_keys() {
  # shellcheck disable=SC2059 # the keys are the format, for their escapes
  printf "$1"
}

# at_terminal KEYS COMMAND [LATER]: runs COMMAND at a pseudo-terminal, types
# KEYS once it has asked and LATER a second after, and sets `status` and `out`.
at_terminal() {
  rm -f "$terminal"
  status=0
  # The typing is not part of a pipeline: a command that ends before it has
  # been typed at would make it fail, and that says nothing about the command.
  (cd /tmp && timeout 30 script -qefc "$2" /dev/null) >"$terminal" < <(
    wait_for "$prompt"
    type_keys "$1"
    sleep 1
    if [[ -n ${3-} ]]; then
      type_keys "$3"
      sleep 1
    fi
  ) || status=$?
  out=$(tr -d '\r' <"$terminal")
}

# in_shell KEYS [ANSWER [AHEAD]]: types KEYS, all at once, at an interactive
# shell at a pseudo-terminal, and ANSWER once `why` asks. AHEAD is typed before
# that, once KEYS have made the shell print `ready-2`. Then leaves the shell, and
# sets `out`.
in_shell() {
  rm -f "$terminal" /tmp/ran-*
  (cd /tmp && HISTFILE=/dev/null timeout 30 script -qfc 'bash --norc --noprofile -i' /dev/null) \
    >"$terminal" < <(
    wait_for 'bash-'
    type_keys "$1"
    if [[ -n ${3-} ]]; then
      wait_for ready-2
      type_keys "$3"
    fi
    if [[ -n ${2-} ]]; then
      wait_for "$prompt"
      type_keys "$2"
    fi
    sleep 2
    type_keys 'exit\n'
    sleep 1
  ) || fail 'the shell at a pseudo-terminal' 'exit code 0' "$(cat "$terminal")"
  out=$(tr -d '\r' <"$terminal")
}

# shows WHAT TEXT: `out` holds TEXT.
shows() {
  if [[ $out == *"$2"* ]]; then
    pass "$1: shown"
  else
    fail "$1: shown" "$2" "$out"
  fi
}

# Lines that wait in the terminal when `why` asks, and when it does not.
check_typed_ahead() {
  local why=/work/dist/why-installed

  in_shell "$why why hello\ntouch /tmp/ran-ahead\n" '\n'
  shows 'typed with the command' 'Typed before the question, so not used:
  touch /tmp/ran-ahead'
  same 'typed with the command: no note' '' "$(note_of hello)"
  same 'typed with the command: not run' '' "$(compgen -G '/tmp/ran-*' || true)"

  # As a paste arrives from a terminal that does not mark pastes.
  in_shell "$why why hello\rtouch /tmp/ran-one\rtouch /tmp/ran-two\r" '\n'
  shows 'pasted with the command' 'Typed before the question, so not used:
  touch /tmp/ran-one
  touch /tmp/ran-two
'
  same 'pasted with the command: no note' '' "$(note_of hello)"
  same 'pasted with the command: not run' '' "$(compgen -G '/tmp/ran-*' || true)"

  # Ctrl-D reads as an end of input, with a line after it.
  # shellcheck disable=SC2016 # the shell at the pseudo-terminal expands it
  in_shell 'echo ready-$((1 + 1)); sleep 2; '"$why why hello\n" '\n' \
    '\004\004touch /tmp/ran-ctrl-d\n'
  shows 'typed after two Ctrl-D' 'Typed before the question, so not used:
  touch /tmp/ran-ctrl-d'
  same 'typed after two Ctrl-D: no note' '' "$(note_of hello)"
  same 'typed after two Ctrl-D: not run' '' "$(compgen -G '/tmp/ran-*' || true)"

  in_shell "$why why jq\n" 'for reading replies\ntouch /tmp/ran-second\ntouch /tmp/ran-third\n'
  same 'three pasted lines: the first is saved' 'for reading replies' "$(note_of jq)"
  shows 'three pasted lines' 'Only one line can be a note, so these were not used:
  touch /tmp/ran-second
  touch /tmp/ran-third'
  same 'three pasted lines: the others are not run' '' "$(compgen -G '/tmp/ran-*' || true)"

  in_shell "$why why jq\ntouch /tmp/ran-after\n"
  shows 'a package with a note' 'note:    for reading replies'
  same 'typed after a command that asks nothing: it runs' /tmp/ran-after \
    "$(compgen -G '/tmp/ran-*' || true)"
}

note_of() {
  sqlite3 "$database" "SELECT text FROM notes WHERE package = '$1'"
}

# asked_again WHAT KEYS REASON: types KEYS at the prompt and then Enter alone.
asked_again() {
  at_terminal "$2\n" '/work/dist/why-installed why hello' '\n'
  same "$1: exit code" 0 "$status"
  if grep -qF -- "Not saved: $3" <<<"$out" && grep -qF -- "${prompt}" <<<"${out##*Not saved: }"; then
    pass "$1: says why and asks again"
  else
    fail "$1: says why and asks again" "Not saved: $3, then the prompt" "$out"
  fi
  same "$1: no note" '' "$(note_of hello)"
}

# The database can be read but not written to.
check_unsaved() {
  local warning='why-installed: warning: what the logs say could not be saved, so this may be out of date: '
  run_why hello
  same "$1: exit code" 0 "$status"
  same "$1: the answer" "$2" "$out"
  if [[ $err == "$warning"* && $err != *$'\n'* ]]; then
    pass "$1: warns once: $err"
  else
    fail "$1: warns once" "$warning..." "$err"
  fi
}

# as_version_1 DATABASE: leaves it as the version before made it.
as_version_1() {
  sqlite3 "$1" 'ALTER TABLE installs DROP COLUMN failed; PRAGMA user_version = 1'
}

# contents DATABASE: every row and note, without what version 2 added.
contents() {
  sqlite3 "$1" 'SELECT package, arch, version, time, local_time, command, folder, uid,
    automatic, source, utc_offset FROM installs;
    SELECT * FROM notes' | sort
}

# all_kept WHAT BEFORE DATABASE: every line of BEFORE is still in DATABASE.
all_kept() {
  same "$1: rows and notes lost" '' "$(comm -23 <(echo "$2") <(contents "$3"))"
}

# Kills `why` at different moments while it upgrades a database. Wherever that
# hits, the database is of one version or the other, with all it held.
check_killed_upgrades() {
  local copy=/tmp/killed/why-installed/why.db delay before wrong=''
  mkdir -p "${copy%/*}"
  cp "$database" /tmp/version-1.db
  as_version_1 /tmp/version-1.db
  before=$(contents /tmp/version-1.db)
  for delay in {1..40}; do
    rm -f "$copy"*
    cp /tmp/version-1.db "$copy"
    (cd /tmp && XDG_DATA_HOME=/tmp/killed timeout --signal=KILL "$(printf '0.%03d' "$delay")" \
      /work/dist/why-installed why hello </dev/null >/dev/null 2>&1) || true
    # The killed `why` can still be exiting, and holds its lock until it is gone.
    [[ $(sqlite3 -cmd '.timeout 15000' "$copy" 'PRAGMA integrity_check') == ok &&
      $(sqlite3 "$copy" 'PRAGMA user_version') == [12] &&
      -z $(comm -23 <(echo "$before") <(contents "$copy")) ]] || wrong+=" $delay"
  done
  same 'killed during an upgrade: the delays in ms that lost something' '' "$wrong"
}

# check_full_upgrade ANSWER: a database on the full disk cannot be upgraded.
check_full_upgrade() {
  local copy=/full/upgrade/why-installed/why.db before
  mkdir -p "${copy%/*}"
  cp "$database" "$copy"
  as_version_1 "$copy"
  before=$(contents "$copy")
  dd if=/dev/zero of=/full/filler bs=1k 2>/dev/null || true
  XDG_DATA_HOME=/full/upgrade check_unsaved 'an upgrade on a full disk' "$1
  note:    to greet people"
  same 'the full disk: the version stays' 1 "$(sqlite3 "$copy" 'PRAGMA user_version')"
  all_kept 'the full disk' "$before" "$copy"
  rm -r /full/filler /full/upgrade
}

# `why-installed why` after real installs.
scenario_why() {
  prepare
  quietly sudo apt-get install -y sqlite3
  as_sam_in_web sudo apt-get install -y hello
  as_sam_in_web sudo apt-get install -y jq

  local hello jq came kept
  hello=$(apt_time 'apt-get install -y hello')
  jq=$(apt_time 'apt-get install -y jq')
  local answer="hello: installed $hello
  command: apt-get install -y hello
  folder:  /home/sam/web
  source:  apt log"
  check_why 'an answer with a folder' 0 "$answer" '' hello
  check_why 'with an architecture' 0 "hello:amd64${answer#hello}" '' hello:amd64

  # Ubuntu 24.04's apt has no `why`, so nothing follows.
  check_why 'an automatic package' 0 "libjq1: installed $jq
  came along with: apt-get install -y jq
  folder:  /home/sam/web
  source:  apt log" '' libjq1

  # An apt that does have `why`, invented.
  mkdir -p /tmp/fake-apt
  printf '#!/bin/sh\necho "jq Depends $2"\n' >/tmp/fake-apt/apt
  chmod +x /tmp/fake-apt/apt
  PATH=/tmp/fake-apt:$PATH check_why 'what apt why says follows' 0 "libjq1: installed $jq
  came along with: apt-get install -y jq
  folder:  /home/sam/web
  source:  apt log
    jq Depends libjq1" '' libjq1
  PATH=/tmp/fake-apt:$PATH check_why 'apt why is for packages that came along' 0 \
    "$answer" '' hello

  run_why
  same 'the diary: exit code' 0 "$status"
  same 'the diary: errors' '' "$err"
  came=$(grep -A2 -xF "$jq | apt-get install -y jq | folder /home/sam/web" <<<"$out" |
    tail -n 2)
  if [[ $came =~ ^'  jq'$'\n''  came along: '.*'libjq1' ]]; then
    pass "the diary: the block for jq: ${came//$'\n'/;}"
  else
    fail 'the diary: the block for jq' 'jq, then libjq1 having come along' "$out"
  fi
  status=0
  (cd /tmp && /work/dist/why-installed why 2>/tmp/why.err | head -n 1 >/dev/null) || status=$?
  same 'the diary, closed early: exit code' 0 "$status"
  same 'the diary, closed early: errors' '' "$(cat /tmp/why.err)"

  check_why 'a misspelled name' 1 '' 'helo is not installed and has no record.' helo
  check_why 'installed with no record' 1 '' 'bash is installed, but no record says why.
`why-installed import` also looks in bash history.' bash

  status=0
  sudo /work/dist/why-installed why hello >/dev/null 2>&1 || status=$?
  same 'why with sudo exits' 2 "$status"

  local program_why=/work/dist/why-installed
  at_terminal '\n' "$program_why why hello"
  same 'Enter alone: exit code' 0 "$status"
  same 'Enter alone: the answer and the prompt' "$answer
$prompt" "$out"
  same 'Enter alone: no note' '' "$(note_of hello)"

  at_terminal '\004' "$program_why why hello"
  same 'Ctrl-D: exit code' 0 "$status"
  # A line break follows the prompt, which $( ) takes off `out`.
  same 'Ctrl-D: the prompt ends its line' "$prompt"$'\r' "$(tail -n 1 "$terminal")"
  same 'Ctrl-D: no note' '' "$(note_of hello)"

  at_terminal '   \n' "$program_why why hello"
  same 'only spaces: exit code' 0 "$status"
  same 'only spaces: no note' '' "$(note_of hello)"

  at_terminal '\003' "$program_why why hello"
  same 'Ctrl-C: exit code' 130 "$status"
  same 'Ctrl-C: no note' '' "$(note_of hello)"

  # With the output in a file there is nobody to read a question.
  at_terminal 'unasked\n' "$program_why why hello >/tmp/redirected"
  same 'output redirected: exit code' 0 "$status"
  same 'output redirected: no prompt' "$answer" "$(cat /tmp/redirected)"
  same 'output redirected: no note' '' "$(note_of hello)"

  asked_again 'a line the terminal cuts' "$(printf 'y%.0s' {1..5000})" \
    'a typed note can have 1,000 characters at most. Use --note for a longer one.'
  asked_again 'arrow keys' 'nedeed\033[D\033[D' 'keys such as the arrows cannot be used here.'
  asked_again 'text that is not UTF-8' 'caf\377' 'part of it cannot be read. On some terminals, backspace deletes half a letter. Type it again, or use --note.'

  check_typed_ahead

  at_terminal 'to greet people\n' "$program_why why hello"
  same 'a typed note: exit code' 0 "$status"
  same 'a typed note is saved' 'to greet people' "$(note_of hello)"
  check_why 'the note is shown' 0 "$answer
  note:    to greet people" '' hello

  chmod 400 "$database"
  check_why 'a read-only database with nothing new' 0 "$answer
  note:    to greet people" '' hello
  quietly sudo apt-get install -y tree
  check_unsaved 'a read-only database' "$answer
  note:    to greet people"
  run_why hello --note another
  same 'a note on a read-only database: exit code' 2 "$status"
  same 'a note on a read-only database: no answer' '' "$out"
  if [[ $err == *"why-installed: the note was not saved: cannot use the database $database: "* ]]; then
    pass 'a note on a read-only database: says that it was not saved'
  else
    fail 'a note on a read-only database: says so' 'the note was not saved: ...' "$err"
  fi
  chmod 600 "$database"
  same 'a note on a read-only database: the old one stays' 'to greet people' "$(note_of hello)"

  # A dpkg-query that fails, so that the package cannot be looked up.
  mkdir -p /tmp/fake-dpkg
  printf '#!/bin/sh\nexit 1\n' >/tmp/fake-dpkg/dpkg-query
  chmod +x /tmp/fake-dpkg/dpkg-query
  PATH=/tmp/fake-dpkg:$PATH run_why hello --note another
  same 'a note with a failing lookup: exit code' 2 "$status"
  if [[ $err == 'why-installed: the note was not saved: the command `dpkg-query '* ]]; then
    pass 'a note with a failing lookup: says that it was not saved'
  else
    fail 'a note with a failing lookup: says so' 'the note was not saved: ...' "$err"
  fi
  same 'a note with a failing lookup: the old one stays' 'to greet people' "$(note_of hello)"

  check_killed_upgrades
  check_full_upgrade "$answer"

  # As the version before left it, and read-only, so that it stays that way.
  as_version_1 "$database"
  kept=$(contents "$database")
  chmod 400 "$database"
  check_unsaved 'a read-only database of version 1' "$answer
  note:    to greet people"
  chmod 600 "$database"
  check_why 'the database is upgraded' 0 "$answer
  note:    to greet people" '' hello
  same 'the upgraded database: its version' 2 "$(sqlite3 "$database" 'PRAGMA user_version')"
  all_kept 'the upgraded database' "$kept" "$database"

  # A full disk, with an install that is not saved yet.
  XDG_DATA_HOME=/full check_why 'a database on the small disk' 0 "$answer" '' hello
  quietly sudo apt-get install -y sl
  dd if=/dev/zero of=/full/filler bs=1k 2>/dev/null || true
  same 'the small disk is full (KiB free)' 0 "$(df -k --output=avail /full | tail -n 1 | tr -d ' ')"
  XDG_DATA_HOME=/full check_unsaved 'a full disk' "$answer"
  status=0
  (cd /tmp && XDG_DATA_HOME=/full /work/dist/why-installed import >/dev/null 2>&1) || status=$?
  same 'import on a full disk exits' 2 "$status"
  rm /full/filler

  quietly sudo apt-get remove -y hello
  check_why 'a removed package' 0 "$answer
  note:    to greet people
  It is not installed now." '' hello


  # An install that fails, so that apt logs an error: a package of ours whose
  # last step does not work.
  mkdir -p /tmp/broken/DEBIAN
  printf '%s\n' 'Package: why-broken' 'Version: 1.0' 'Architecture: all' \
    'Maintainer: Sam <sam@example.invalid>' 'Description: fails on purpose' \
    >/tmp/broken/DEBIAN/control
  printf '#!/bin/sh\nexit 1\n' >/tmp/broken/DEBIAN/postinst
  chmod 755 /tmp/broken /tmp/broken/DEBIAN /tmp/broken/DEBIAN/postinst
  quietly dpkg-deb --build /tmp/broken /tmp/why-broken.deb
  status=0
  as_sam_in_web sudo apt-get install -y /tmp/why-broken.deb >/dev/null || status=$?
  same 'a failing install: apt exits' 100 "$status"
  local broken
  broken=$(apt_time 'apt-get install -y /tmp/why-broken.deb')
  check_why 'an install that apt logged with an error' 0 "why-broken: installed $broken
  command: apt-get install -y /tmp/why-broken.deb
  folder:  /home/sam/web
  source:  apt log
  apt logged an error in that run, so it or another package may not have been fully installed.
  It is not installed now." '' why-broken
  run_why
  if grep -qxF "$broken | apt-get install -y /tmp/why-broken.deb | folder /home/sam/web | error" \
    <<<"$out"; then
    pass 'the diary marks the error'
  else
    fail 'the diary marks the error' 'a line ending in | error' "$out"
  fi
}

# ---- which folder `why` shows ----

# Each install here has a folder of its own, which holds a package of its own as
# p.deb. So every run has the same user and command, and only the folder and the
# package differ. That is the hardest case to tell apart.
runs=/home/sam/runs

# package NAME [POSTINST]: makes the package t-NAME in its folder.
package() {
  local built=/tmp/build/$1
  mkdir -p "$runs/$1" "$built/DEBIAN"
  printf '%s\n' "Package: t-$1" 'Version: 1' 'Architecture: all' \
    'Maintainer: Sam <sam@example.com>' 'Description: made for a test' \
    >"$built/DEBIAN/control"
  if [[ -n ${2-} ]]; then
    printf '#!/bin/sh\n%s\n' "$2" >"$built/DEBIAN/postinst"
    chmod 755 "$built/DEBIAN/postinst"
  fi
  quietly dpkg-deb --root-owner-group -b "$built" "$runs/$1/p.deb"
}

# add NAME [OPTION...]: installs t-NAME from its folder, and gives apt's status.
add() {
  (cd "$runs/$1" && quietly sudo apt-get "${@:2}" install -y ./p.deb)
}

# must NAME [OPTION...]: the same, for an install that has to succeed.
must() {
  add "$@" || fail "installing t-$1" 'apt to succeed' 'it failed'
}

# The hook, and no log of the installs that built the image.
start_folders() {
  quietly sudo /work/scripts/hook.sh install
  sudo rm -f "$history"
}

# folders_are WHAT NAME...: asks `why` about each t-NAME, with the database that
# has been kept since the scenario began and with an empty one. It must show the
# folder that the package was installed from. `!NAME` must show unknown, `-NAME`
# must have no record, and `?NAME` may be any of these three, so it is only
# never wrong.
folders_are() {
  local what=$1
  shift
  local which data item mode name shown wrong right unknown none empty
  empty=$(mktemp -d)
  for which in kept empty; do
    data=/home/sam/.local/share
    [[ $which == kept ]] || data=$empty
    wrong=() right=0 unknown=0 none=0
    for item in "$@"; do
      mode=${item%%[[:alnum:]]*}
      name=${item#"$mode"}
      XDG_DATA_HOME=$data run_why "t-$name"
      shown=$(sed -n 's/^  folder:  //p' <<<"$out")
      if [[ $shown == "$runs/$name" ]]; then
        right=$((right + 1))
        [[ $mode == '' || $mode == '?' ]] || wrong+=("t-$name is known")
      elif [[ $shown == unknown ]]; then
        unknown=$((unknown + 1))
        [[ $mode == '!' || $mode == '?' ]] || wrong+=("t-$name is unknown")
      elif [[ -z $shown && $status == 1 && $out$err == *record* ]]; then
        none=$((none + 1))
        [[ $mode == '-' || $mode == '?' ]] || wrong+=("t-$name has no record")
      else
        wrong+=("t-$name: WRONG, exit $status, ${shown:-$out$err}")
      fi
    done
    if ((${#wrong[@]} == 0)); then
      pass "$what, $which database: $right right, $unknown unknown, $none without a record"
    else
      fail "$what, $which database" 'the folder of each install' "$(printf '%s; ' "${wrong[@]}")"
    fi
  done
  rm -rf "$empty"
}

# diary_is WHAT NAME...: the plain list must show each t-NAME under its folder.
diary_is() {
  local what=$1 name shown wrong=()
  shift
  run_why
  for name in "$@"; do
    shown=$(awk -v package="t-$name" '
      / \| folder / { folder = $0; sub(/.* \| folder /, "", folder); next }
      { for (i = 1; i <= NF; i++) if ($i == package) print folder }' <<<"$out")
    [[ $shown == "$runs/$name" ]] || wrong+=("t-$name is under ${shown:-nothing}")
  done
  if ((${#wrong[@]} == 0)); then
    pass "$what, the plain list: $# installs, each under its own folder"
  else
    fail "$what, the plain list" 'each install under its folder' "$(printf '%s; ' "${wrong[@]}")"
  fi
}

# Whether apt's last two entries started in one second.
last_two_share_a_second() {
  (($(grep '^Start-Date:' "$history" | tail -n 2 | uniq | wc -l) == 1))
}

scenario_quick-runs() {
  start_folders
  local number names=()
  for number in {1..30}; do
    package "q$number"
    names+=("q$number")
  done
  local from
  from=$(date +%s%N)
  for number in {1..30}; do
    must "q$number"
  done
  echo "30 installs in a row, $((($(date +%s%N) - from) / 30000000)) ms each," \
    "$(grep '^Start-Date:' "$history" | uniq -d | wc -l) seconds with more than one start"
  folders_are '30 quick installs' "${names[@]}"
}

# share_a_second WHAT PREFIX [OPTION...]: installs pairs, the second of each with
# OPTION, until both entries of one start in the same second.
share_a_second() {
  local what=$1 prefix=$2 attempt names=()
  shift 2
  for attempt in {1..60}; do
    package "${prefix}a$attempt"
    package "${prefix}b$attempt"
    names+=("${prefix}a$attempt" "${prefix}b$attempt")
    must "${prefix}a$attempt"
    must "${prefix}b$attempt" "$@"
    if last_two_share_a_second; then
      pass "$what: two installs started in one second, at pair $attempt"
      folders_are "$what" "${names[@]}"
      diary_is "$what" "${names[@]}"
      return
    fi
  done
  fail "$what" 'two installs in one second' "none in $attempt pairs"
}

# The two cases that matching by the clock got wrong.
scenario_same-second() {
  start_folders
  share_a_second 'one command from two folders' s
  share_a_second 'another command in the same second' o -q
}

scenario_failed-and-stopped() {
  start_folders
  package first
  must first
  package bad 'exit 1'
  if add bad >/dev/null; then
    fail 'a package that fails' 'apt to fail' 'it succeeded'
  fi
  (cd /home/sam/web && quietly sudo apt-get purge -y t-bad)
  folders_are 'a package that fails, then its removal' first bad

  # Stopped after the hook, and before apt writes its entry.
  echo 'DPkg::Pre-Install-Pkgs {"[ ! -e /tmp/stop-now ]";};' |
    sudo tee /etc/apt/apt.conf.d/91stop >/dev/null
  package stopped
  package afterstop
  touch /tmp/stop-now
  if add stopped >/dev/null; then
    fail 'a stopped run' 'apt to fail' 'it succeeded'
  fi
  rm /tmp/stop-now
  same 'the stopped run left a line (lines from its folder)' 1 \
    "$(sudo grep -c "$runs/stopped" "$log")"
  must afterstop
  folders_are 'stopped between hook and entry, then another' first bad -stopped afterstop

  # Killed in the middle, with its entry begun.
  package slow 'sleep 4'
  package afterkill
  add slow >/dev/null &
  for _ in {1..100}; do
    ! pgrep -f t-slow.postinst >/dev/null || break
    sleep 0.1
  done
  sudo pkill -KILL -x apt-get || fail 'killing apt' 'a running apt-get' 'none'
  sudo pkill -KILL -x dpkg || true
  sudo pkill -KILL -f t-slow.postinst || true
  wait || true
  quietly sudo dpkg --configure -a
  must afterkill
  folders_are 'killed in the middle, then another' first bad -stopped afterstop slow afterkill
}

scenario_six-at-once() {
  start_folders
  local round one number names=()
  for round in 1 2 3; do
    for one in {1..6}; do
      number=p$round$one
      package "$number"
      names+=("$number")
    done
    for one in {1..6}; do
      must "p$round$one" -o DPkg::Lock::Timeout=60 >"/tmp/p$round$one" &
    done
    wait
    cat /tmp/p"$round"?
  done
  folders_are 'six at once, three times' "${names[@]}"
}

scenario_clock-set-back() {
  start_folders
  local number names=()
  package first
  must first
  for number in 1 2 3 4 5; do
    package "c$number"
    names+=("c$number")
    (cd "$runs/c$number" &&
      quietly sudo faketime -f "@2026-06-01 12:00:0$((9 - number))" apt-get install -y ./p.deb)
  done
  # Without this, a clock that was never moved would pass too.
  same 'entries that apt dated by the clock that was set' 5 \
    "$(grep -c '^Start-Date: 2026-06-01' "$history")"
  same 'lines that the hook dated by it' 5 "$(sudo awk -F '\t' \
    '$2 >= 1780315200 && $2 < 1780401600' "$log" | wc -l)"
  folders_are 'the clock set back before each of five runs' first "${names[@]}"

  package other
  package afterother
  must other -o Dir::Log::History=/tmp/other.log
  must afterother
  folders_are 'another log file, then the usual one' first -other afterother

  package later
  package last
  must later -s
  must later -d
  (cd /home/sam/web && quietly sudo apt-get install -y t-first)
  must last
  folders_are 'simulated, download only, nothing to do, then another' first -later last
}

# Aptitude writes no command, so its installs get no folder.
scenario_aptitude() {
  quietly sudo apt-get update
  start_folders
  local number
  for number in 1 2 3; do
    package "a$number"
    must "a$number"
    (cd /home/sam/web && quietly sudo aptitude remove -y "t-a$number")
  done
  folders_are 'apt-get and aptitude in turn' a1 a2 a3

  (cd /home/sam/web && quietly sudo aptitude install -y hello)
  run_why hello
  same 'installed by aptitude: exit code' 0 "$status"
  same 'installed by aptitude: folder' unknown "$(sed -n 's/^  folder:  //p' <<<"$out")"
  same "aptitude's entries have no command" 3 "$(grep -c '^Commandline:' "$history")"
}

rotate() {
  sudo logrotate -f /etc/trial-rotate.conf
}

# Logs that are rotated, as Ubuntu does each month, only much faster.
scenario_new-logs() {
  start_folders
  printf '%s\n' 'su root root' "$history {" ' rotate 12' ' compress' ' missingok' '}' |
    sudo tee /etc/trial-rotate.conf >/dev/null

  # The first install of each log is at position 0. Some of these are unknown,
  # which ones depends on the seconds they fall in.
  package first
  must first
  local number
  for number in 1 2 3; do
    package "r$number"
    rotate
    must "r$number"
  done
  package next
  must next
  folders_are 'a new log before each of three runs' '?first' '?r1' '?r2' '?r3' next
  same 'the older logs are compressed (files)' 3 \
    "$(find "${history%/*}" -name 'history.log.*.gz' | wc -l)"

  # Apt goes on writing into the old log, so the next install is at position 0
  # of a new one, and may be unknown. The one after it is not. The 4 s let the
  # log be rotated while apt still runs, and keep `during` and the first entry of
  # the new log in different seconds, or `during` would rightly be unknown.
  package during 'sleep 4'
  package afterduring
  package settled
  add during >/dev/null &
  for _ in {1..100}; do
    ! pgrep -f t-during.postinst >/dev/null || break
    sleep 0.1
  done
  rotate
  wait || fail 'the install during which the log was rotated' 'apt to succeed' 'it failed'
  must afterduring
  must settled
  folders_are 'rotated during an install, then two more' \
    '?first' '?r1' '?r2' '?r3' next during '?afterduring' settled

  # Between the hook and apt's entry.
  printf 'DPkg::Pre-Install-Pkgs {"[ ! -e /tmp/rotate-now ] || %s";};\n' \
    'logrotate -f /etc/trial-rotate.conf' | sudo tee /etc/apt/apt.conf.d/92rotate >/dev/null
  package between
  package afterbetween
  # `settled` was the last install of its log, and `between` begins the next
  # one. Had both started in one second, `settled` would rightly be unknown.
  sleep 1
  touch /tmp/rotate-now
  must between
  rm /tmp/rotate-now
  must afterbetween
  folders_are 'rotated between hook and entry, then another' \
    '?first' '?r1' '?r2' '?r3' next during '?afterduring' settled '!between' \
    afterbetween
}

# full_disk LEFT: fills the disk that apt's log is on so that LEFT bytes of the
# log's last page are free, tries two installs, frees it and installs two more.
full_disk() {
  local left=$1 size
  start_folders
  package first
  must first
  package fulla
  package fullb
  package space
  package space2
  size=$((4096 * 3 - left - $(stat -c %s "$history")))
  { printf '\n' && head -c $((size - 2)) /dev/zero | tr '\0' x && printf '\n'; } |
    sudo tee -a "$history" >/dev/null
  sudo dd if=/dev/zero of="${history%/*}/fill" bs=4k 2>/dev/null || true
  same 'the disk is full (KiB free)' 0 \
    "$(df -k --output=avail "${history%/*}" | tail -n 1 | tr -d ' ')"
  add fulla >/dev/null || true
  add fullb >/dev/null || true
  same "apt's log took only what was left (bytes)" $((4096 * 3)) "$(stat -c %s "$history")"
  sudo rm "${history%/*}/fill"
  must space
  must space2
  folders_are "a full disk with $left bytes left for two runs" \
    first '?fulla' '?fullb' space space2
}

scenario_full-disk-0() {
  full_disk 0
}

scenario_full-disk-40() {
  full_disk 40
}

scenario_full-disk-110() {
  full_disk 110
}

repos=/tmp/repos

# offer REPO NAME VERSION [ARCHITECTURE [FIELD]]: a package t-NAME, or NAME if
# that starts with `=`, in the flat repository REPO, with FIELD in its control
# file.
offer() {
  local name=t-$2
  [[ $2 != =* ]] || name=${2#=}
  local built=/tmp/offer/$1/$name
  mkdir -p "$repos/$1" "$built/DEBIAN"
  printf '%s\n' "Package: $name" "Version: $3" "Architecture: ${4:-all}" \
    'Maintainer: Sam <sam@example.com>' ${5:+"$5"} 'Description: made for a test' \
    >"$built/DEBIAN/control"
  quietly dpkg-deb --root-owner-group -b "$built" "$repos/$1/$name.deb"
}

# publish REPO [FIELD=VALUE...]: indexes REPO, with these fields in its Release
# file, and adds it to apt's sources.
publish() {
  local repo=$1 field options=()
  shift
  for field in "$@"; do
    options+=(-o "APT::FTPArchive::Release::$field")
  done
  (cd "$repos/$repo" &&
    apt-ftparchive packages . >Packages &&
    apt-ftparchive "${options[@]}" release . >/tmp/Release &&
    mv /tmp/Release Release)
  echo "deb [trusted=yes] file:$repos/$repo ./" |
    sudo tee "/etc/apt/sources.list.d/$repo.list" >/dev/null
}

# A package that asks a question when it is installed, and keeps the answer.
offer_question() {
  local built=/tmp/offer/asks
  mkdir -p "$repos/asks" "$built/DEBIAN"
  printf '%s\n' 'Package: t-asks' 'Version: 1' 'Architecture: all' 'Depends: debconf' \
    'Maintainer: Sam <sam@example.com>' 'Description: made for a test' \
    >"$built/DEBIAN/control"
  printf '%s\n' 'Template: t-asks/licence' 'Type: boolean' 'Default: false' \
    'Description: Accept the licence?' ' A made up licence.' >"$built/DEBIAN/templates"
  printf '%s\n' '#!/bin/sh' 'set -e' '. /usr/share/debconf/confmodule' \
    'db_input critical t-asks/licence || true' 'db_go || true' >"$built/DEBIAN/config"
  printf '%s\n' '#!/bin/sh' 'set -e' '. /usr/share/debconf/confmodule' \
    'db_get t-asks/licence' 'echo "ANSWER $RET" >/tmp/answer' >"$built/DEBIAN/postinst"
  chmod 755 "$built/DEBIAN/config" "$built/DEBIAN/postinst"
  quietly dpkg-deb --root-owner-group -b "$built" "$repos/asks/t-asks.deb"
  publish asks Origin=Example
}

# run_export ARGS...: sets `status`, `out` and `err`.
run_export() {
  status=0
  out=$(cd /tmp && /work/dist/why-installed export "$@" 2>/tmp/export.err) || status=$?
  err=$(cat /tmp/export.err)
}

# The packages to install of the list on standard input, on one line.
active() {
  grep -v '^#' | grep . | paste -sd ' '
}

# part_of NAME: the part of the list in `out` that has NAME commented out.
part_of() {
  awk -v name="$1" '
    /^# May not suit another computer/ { part = "tied" }
    /^# For another architecture/ { part = "foreign" }
    /^# Not found in/ { part = "not found" }
    /^# [^ ]/ && $2 == name { print part }' <<<"$out"
}

# block NAME: the comment lines of the active package NAME, and its name.
block() {
  awk -v RS= -v name="$1" '{ count = split($0, lines, "\n") }
    lines[count] == name' <<<"$out"
}

# outside_adm COMMAND...: runs it as sam without sam's other groups, `adm` among
# them.
outside_adm() {
  sudo setpriv --reuid=sam --regid=sam --clear-groups env HOME=/home/sam "$@"
}

# answer_apt ANSWER: runs the command in /tmp/install.sh at a terminal, types
# ANSWER when apt asks whether to go on, and answers the package's question if
# one follows. Sets `status` and `out` to what the terminal showed.
answer_apt() {
  # The package's script writes its answer as root.
  rm -f "$terminal"
  sudo rm -f /tmp/answer
  status=0
  (cd /tmp && TERM=xterm timeout 120 script -qefc 'bash /tmp/install.sh' /dev/null) \
    >"$terminal" < <(
    for _ in {1..6}; do
      wait_for 'ontinue? [Y/n]'
      ! grep -qF 'ontinue? [Y/n]' "$terminal" || break
    done
    sleep 1
    type_keys "$1\r"
    if [[ $1 == y ]]; then
      for _ in {1..10}; do
        wait_for 'Accept the licence'
        ! grep -qF 'Accept the licence' "$terminal" || break
      done
      sleep 1
      # From No to Yes, and Enter.
      type_keys '\033[D'
      sleep 1
      type_keys '\r'
    fi
    sleep 10
  ) || status=$?
  # Without apt's colours.
  out=$(tr -d '\r' <"$terminal" | sed 's/\x1b\[[0-9;]*m//g')
}

# shows_in WHAT TEXT FOUND: FOUND holds TEXT.
shows_in() {
  if [[ $3 == *"$2"* ]]; then
    pass "$1"
  else
    fail "$1" "$2" "$3"
  fi
}

# listed: each package of the list in `out`, active or commented out.
listed() {
  awk '
    /^[^#]/ { print }
    /^# (May not suit|For another|Not found in)/ { commented = 1 }
    commented && /^# [^ ]+( \(.*\))?$/ { print $2 }' <<<"$out" | sort
}

# check_refused WHAT TARGET ERR: `export --output TARGET` fails, says ERR and
# leaves the file and its folder as they were.
check_refused() {
  local what=$1 target=$2 want=$3 before after
  before=$(ls -A "${target%/*}" && cat "$target")
  run_export --output "$target"
  after=$(ls -A "${target%/*}" && cat "$target")
  same "$what: exit code" 2 "$status"
  if [[ $err == *"$want"* ]]; then
    pass "$what: says why: $err"
  else
    fail "$what: says why" "$want" "$err"
  fi
  same "$what: the file and its folder are as they were" "$before" "$after"
}

# install_line LIST NAMES: writes to /tmp/names.sh the command of LIST's top
# lines, on a file that holds NAMES.
install_line() {
  tr ' ' '\n' <<<"$2" >/tmp/names
  sed -n 's/^# Install: //p' <<<"$1" | sed 's|THIS_FILE|/tmp/names|' >/tmp/names.sh
}

# cut_update: takes `apt update` off the command in the file, where no source has
# changed since the last one. The rest stays as the list printed it.
cut_update() {
  sed -i 's/^sudo apt update && //' "${1-/tmp/names.sh}"
}

# run_line [ANSWER]: runs it, with ANSWER or nothing for apt to read. Sets
# `status` and `out`.
run_line() {
  status=0
  out=$(cd /tmp && bash /tmp/names.sh 2>&1 <<<"${1-}") || status=$?
}

# check_installed WHAT PACKAGE... and check_not_installed WHAT PACKAGE...
check_installed() {
  local what=$1 package
  shift
  for package in "$@"; do
    if installed "$package"; then
      pass "$what: $package is installed"
    else
      fail "$what" "$package installed" "$out"
    fi
  done
}

check_not_installed() {
  local what=$1 package
  shift
  for package in "$@"; do
    if installed "$package"; then
      fail "$what" "$package not installed" "$out"
    else
      pass "$what: $package is not installed"
    fi
  done
}

# check_missing LIST NAME [whole]: the command of LIST on NAME fails and names
# it. With `whole`, its update is run too.
check_missing() {
  install_line "$1" "$2"
  [[ ${3-} == whole ]] || cut_update
  run_line
  same "$2, missing: exit code" 100 "$status"
  shows "$2, missing: apt says so" "Unable to locate package $2"
}

# missing_names LIST: what the command of LIST does with names that no
# repository has, though apt or apt-get could take them for others.
missing_names() {
  # The sources can have changed since the last update: the first command is the
  # whole one.
  local pair name other status out whole=whole
  # Each missing name, and a package that apt-get takes it to match.
  for pair in 't-zr1.0 t-zr1.0-other' 't-zq++1 t-zqq1'; do
    read -r name other <<<"$pair"
    check_missing "$1" "$name" "$whole"
    whole=
    check_not_installed "$name, missing" "$other"
    # The check bites, and so the design says not to use apt-get.
    cut_update
    sed -i 's/sudo apt install/sudo apt-get install/' /tmp/names.sh
    run_line
    same "$name, with apt-get: exit code" 0 "$status"
    check_installed "$name, with apt-get" "$other"
    quietly sudo apt-get remove -y "$other"
  done

  # Beside a package with the shorter name, which `export` writes so.
  check_missing "$1" t-zqplain+:native
  check_not_installed 't-zqplain+:native, missing' t-zqplain
  install_line "$1" t-zqplain+
  cut_update
  same 'the command without its update' \
    "sudo apt install \$(grep -v '^#' /tmp/names)" "$(cat /tmp/names.sh)"
  run_line
  same 'without :native: exit code' 0 "$status"
  check_installed 'without :native, apt installs the shorter name' t-zqplain
  check_missing "$1" t-zqplain-:native
  check_installed 't-zqplain-:native, missing' t-zqplain
  install_line "$1" t-zqplain-
  cut_update
  run_line
  shows 'without :native, apt would remove the shorter name' 'ontinue? [Y/n]'
  quietly sudo apt-get remove -y t-zqplain

  # Of another architecture, where the name ends in its architecture.
  if dpkg --print-foreign-architectures | grep -qx i386; then
    check_missing "$1" t-zqforeign+:i386
    check_not_installed 't-zqforeign+:i386, missing' t-zqforeign:i386
  fi

  # A renamed package: only the new one provides the old name.
  install_line "$1" t-zqold
  cut_update
  run_line
  same 'a renamed package: exit code' 0 "$status"
  check_installed 'a renamed package: the new one' t-zqnew
  quietly sudo apt-get remove -y t-zqnew
}

# The names of every package that is installed.
all_installed() {
  dpkg-query -W -f '${db:Status-Status} ${binary:Package}\n' | grep '^installed ' | sort
}

# plus_names [updated]: a list written by `export`, with names that end in + or
# -, installs exactly those, and apt marks them as chosen. With `updated`, no
# source has changed since the last whole command.
plus_names() {
  local status out list chosen before what plain
  what="names that end in + or -, foreign architectures: $(dpkg --print-foreign-architectures | paste -sd ' ')"
  quietly sudo apt-get install -y t-zx+ t-zy t-zy+ t-zm- minisat+
  # The list's own spelling of a name, asked about.
  plain=$(/work/dist/why-installed why minisat+ 2>&1)
  shows_in "$what: why minisat+ has a record" 'minisat+: installed ' "$plain"
  same "$what: why NAME:native answers like why NAME" "${plain/#minisat+:/minisat+:native:}" \
    "$(/work/dist/why-installed why minisat+:native 2>&1)"
  chosen=$(apt-mark showmanual | sort)
  before=$(all_installed)
  run_export
  list=$out
  same "$what: as written" 'minisat+:native t-zm-:native t-zx+:native t-zy t-zy+:native' \
    "$(active <<<"$list" | tr ' ' '\n' | grep -E '^(minisat|t-z)' | paste -sd ' ')"
  quietly sudo apt-get purge -y t-zx+ t-zy t-zy+ t-zm- minisat+
  # The whole list, as a person would install it, and yes if apt asks.
  printf '%s\n' "$list" >/tmp/plus-list
  sed -n 's/^# Install: //p' <<<"$list" | sed 's|THIS_FILE|/tmp/plus-list|' >/tmp/names.sh
  [[ ${1-} != updated ]] || cut_update
  run_line y
  same "$what: exit code" 0 "$status"
  check_installed "$what" minisat+ t-zm- t-zx+ t-zy t-zy+
  check_not_installed "$what" minisat t-zm t-zx
  same "$what: the same packages as before" "$before" "$(all_installed)"
  same "$what: the same ones are chosen" "$chosen" "$(apt-mark showmanual | sort)"
  quietly sudo apt-get purge -y t-zx+ t-zy t-zy+ t-zm- minisat+
}

# Removes all that is of i386, and i386 itself, as on a new machine. The next
# command from a list, run whole, updates apt's lists.
forget_i386() {
  local packages
  mapfile -t packages < <(dpkg-query -W -f '${binary:Package}\n' | grep ':i386$')
  # libc6:i386 counts as essential, and goes with the rest.
  ((${#packages[@]} == 0)) ||
    quietly sudo apt-get purge -y --allow-remove-essential "${packages[@]}"
  quietly sudo dpkg --remove-architecture i386
}

# another_architecture LIST HEADING NAME: on a machine without i386, following
# the commands under HEADING in LIST makes NAME installable.
another_architecture() {
  local status out what="$3, on a machine without i386"
  forget_i386
  install_line "$1" "$3"
  run_line
  same "$what: exit code" 100 "$status"
  awk -v start="$2" 'index($0, start) == 1 { on = 1 } /^$/ { on = 0 }
    on && /^#   sudo /' <<<"$1" | sed 's/^# *//' >/tmp/architecture.sh
  quietly bash -e /tmp/architecture.sh || fail "$what" 'the commands to work' "$(cat /tmp/architecture.sh)"
  # The list's commands have just updated.
  install_line "$1" "$3"
  cut_update
  run_line
  same "$what, after the commands of the list: exit code" 0 "$status"
  check_installed "$what, after the commands of the list" "$3"
}

# The list of `export` with real apt, and whether apt takes it.
scenario_export() {
  local codename version
  codename=$(sed -n 's/^UBUNTU_CODENAME=//p' /etc/os-release)
  version=$(sed -n 's/^VERSION_ID="\(.*\)"$/\1/p' /etc/os-release)
  prepare
  quietly sudo apt-get install -y apt-utils dialog whiptail
  # What the image holds counts as the original install.
  sudo install -d /var/log/installer
  gzip -c /var/lib/dpkg/status | sudo tee /var/log/installer/initial-status.gz >/dev/null

  # A stranger's repository that calls itself Ubuntu in its label only, and one
  # that offers a newer `hello` than Ubuntu's.
  offer named only 1
  offer named =hello 99
  publish named Origin=Example Label=Ubuntu "Version=$version" "Codename=$codename" \
    "Suite=$codename"
  # Says `o=Ubuntu`, as the debug symbols do, and has no version.
  offer claims claims 1
  publish claims Origin=Ubuntu "Codename=$codename" "Suite=$codename"
  offer proposed proposed 1
  publish proposed Origin=Ubuntu "Version=$version" "Codename=$codename" \
    "Suite=$codename-proposed"
  offer_question
  # Of another architecture and not in Ubuntu, one of them a boot package.
  offer foreign foreign 1 i386
  offer foreign =grub-t-foreign 1 i386
  publish foreign Origin=Example
  # For the names that apt could read as patterns.
  local offered
  for offered in zr1.0-other zqq1 zqplain; do
    offer patterns "$offered" 1
  done
  offer patterns zqnew 1 all 'Provides: t-zqold'
  offer patterns zqforeign 1 i386
  publish patterns Origin=Example
  # An older release of the real Ubuntu.
  echo 'deb [trusted=yes] http://archive.ubuntu.com/ubuntu focal main' |
    sudo tee /etc/apt/sources.list.d/older.list >/dev/null
  sudo dpkg --add-architecture i386
  quietly sudo apt-get update

  local package
  for package in t-only hello t-claims t-proposed libssl1.1 zlib1g:i386 linux-base \
    grub-pc-bin jq tree t-foreign:i386 grub-t-foreign:i386; do
    as_sam_in_web sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y "$package" ||
      fail "installing $package" 'apt to succeed' 'it failed'
  done
  # Came along with jq, and is chosen later: apt logs nothing new.
  as_sam_in_web sudo apt-get install -y libjq1
  package local
  (cd "$runs/local" && quietly sudo apt-get install -y ./p.deb)
  local why=/work/dist/why-installed
  "$why" why hello --note $'greets\nevil-package' >/dev/null
  "$why" why t-only --note 'from a stranger' >/dev/null
  "$why" why tree --note 'removed since' >/dev/null
  quietly sudo apt-get remove -y tree
  # Installed for i386 alone, so not under this computer's own architecture.
  same 'why NAME:native of a package of another architecture alone' \
    't-foreign:native is not installed and has no record.' "$("$why" why t-foreign:native 2>&1)"
  shows_in 'why NAME:i386 of it' 't-foreign:i386: installed ' "$("$why" why t-foreign:i386 2>&1)"

  local from to took best=999999
  for _ in 1 2 3 4 5; do
    from=$(date +%s%N)
    run_export
    to=$(date +%s%N)
    took=$(((to - from) / 1000000))
    ((took >= best)) || best=$took
  done
  echo "export took $best ms at best of 5"
  local list=$out
  printf '%s\n' "$list"

  same 'export: exit code' 0 "$status"
  same 'export: errors' '' "$err"
  same 'export: the first line' \
    "# Made by why-installed on Ubuntu $version. Use it on the same release:" \
    "$(head -n 1 <<<"$out")"
  # One of these would be active with any part of the rule for Ubuntu's
  # repositories left out.
  same 'export: the active packages' 'hello jq libjq1' "$(active <<<"$out")"
  for package in t-only t-claims t-proposed libssl1.1 t-local t-foreign:i386; do
    same "export: $package" 'not found' "$(part_of "$package")"
  done
  for package in linux-base grub-pc-bin grub-t-foreign:i386; do
    same "export: $package" tied "$(part_of "$package")"
  done
  same 'export: zlib1g:i386' foreign "$(part_of zlib1g:i386)"
  shows 'export: the command for the architecture' '#   sudo dpkg --add-architecture i386'
  shows "export: a stranger's address" "# t-only (file:$repos/named ./)"
  shows 'export: an older release' '# libssl1.1 (http://archive.ubuntu.com/ubuntu focal)'
  shows 'export: a local package' '# t-local (no repository known)'
  shows 'export: a note on a commented package' '#   Note: from a stranger'
  same 'export: a removed package is not listed' 0 "$(grep -cw tree <<<"$out")"

  local hello jq
  hello=$(apt_time 'apt-get install -y hello')
  jq=$(apt_time 'apt-get install -y jq')
  same 'export: installed from elsewhere, with a note of two lines' \
    "# $hello | apt-get install -y hello | folder /home/sam/web
# Note: greets\\nevil-package
# Installed here from file:$repos/named ./. Without that source, this installs Ubuntu's version.
hello" "$(block hello)"
  same 'export: came along, and was chosen later' \
    "# $jq | came along with: apt-get install -y jq | folder /home/sam/web
libjq1" "$(block libjq1)"
  # Logged by apt under this computer's architecture, though built for all.
  if grep -qx '#   .* | apt-get install -y t-only | folder /home/sam/web' <<<"$out"; then
    pass 'export: the record of a package for all architectures'
  else
    fail 'export: the record of a package for all architectures' 'its command' "$out"
  fi

  local status=0
  # shellcheck disable=SC2046 # the names are the words, as in the command
  quietly sudo apt install -s $(grep -v '^#' <<<"$list") || status=$?
  same 'apt install -s takes the active packages' 0 "$status"

  # Pins, with priorities of other widths, change nothing.
  printf '%s\n' 'Package: *' 'Pin: release o=Example' 'Pin-Priority: -10' '' \
    'Package: hello' 'Pin: version 99*' 'Pin-Priority: 1001' |
    sudo tee /etc/apt/preferences.d/trial >/dev/null
  local pins
  pins=$(apt-cache policy && apt-cache policy hello)
  for package in ' -10 file:' ' 1001' 'Pinned packages:'; do
    if [[ $pins == *"$package"* ]]; then
      pass "apt shows the pin: $package"
    else
      fail 'apt shows the pins' "$package" "$pins"
    fi
  done
  run_export
  same 'export with pins: the same list' "$list" "$out"
  sudo rm /etc/apt/preferences.d/trial

  status=0
  : >/tmp/export.status
  # The reader has gone before the list is written.
  (cd /tmp && sleep 1 && {
    "$why" export 2>/tmp/export.err
    echo $? >/tmp/export.status
  }) | true || status=$?
  same 'export, closed early: exit code' 0 "$(cat /tmp/export.status)"
  same 'export, closed early: errors' '' "$(cat /tmp/export.err)"

  status=0
  sudo "$why" export >/dev/null 2>&1 || status=$?
  same 'export with sudo exits' 2 "$status"

  local folder=/tmp/lists
  mkdir -p "$folder/real"
  run_export --output "$folder/new"
  same 'export --output: exit code and output' '0:' "$status:$out"
  same 'export --output: the same list' "$list" "$(cat "$folder/new")"
  same 'export --output: only its owner can read a new file' 600 "$(stat -c %a "$folder/new")"
  echo old >"$folder/real/list"
  chmod 640 "$folder/real/list"
  # Not the group a new file of sam's would get.
  chgrp adm "$folder/real/list"
  ln -s real/list "$folder/link"
  run_export --output "$folder/link"
  same 'export --output onto a link: exit code' 0 "$status"
  same 'export --output onto a link: it stays a link' real/list "$(readlink "$folder/link")"
  same 'export --output onto a link: the file it leads to' "$list" "$(cat "$folder/real/list")"
  same 'export --output onto a file: it keeps its permissions' 640 \
    "$(stat -c %a "$folder/real/list")"
  same 'export --output onto a file: it keeps its group' adm "$(stat -c %G "$folder/real/list")"
  same 'export --output: nothing else is left' 'link new real list' \
    "$(ls -A "$folder" "$folder/real" | grep -v '/\|^$' | paste -sd ' ')"

  echo old >"$folder/real/list"
  chmod 400 "$folder/real/list"
  check_refused 'a write-protected file' "$folder/real/list" 'Permission denied'
  # One that sam may write, of a group that sam is not in.
  chmod 666 "$folder/real/list"
  sudo chgrp root "$folder/real/list"
  check_refused 'a file of another group' "$folder/real/list" \
    'the file belongs to a group this account may not give a file to'
  run_export --output ''
  same 'export --output with an empty name: exit code' 2 "$status"
  shows_in 'export --output with an empty name: says why' 'the name of the file is empty' "$err"
  status=0
  (cd /tmp && "$why" export --output /dev/stdout 2>/tmp/export.err) | cat >/tmp/piped || status=$?
  same 'export --output onto a pipe: exit code' 2 "$status"
  same 'export --output onto a pipe: nothing written' '' "$(cat /tmp/piped)"

  echo old >/full/list
  dd if=/dev/zero of=/full/fill bs=4k 2>/dev/null || true
  check_refused 'a full disk' /full/list 'No space left'
  rm /full/fill

  # Without apt's lists, nothing is written, since all would look unknown.
  echo old >"$folder/new"
  sudo mv /var/lib/apt/lists /tmp/apt-lists
  sudo mkdir -p /var/lib/apt/lists/partial
  sudo rm -f /var/cache/apt/*.bin
  check_refused "apt's lists missing" "$folder/new" '`sudo apt update`'
  sudo rm -r /var/lib/apt/lists
  sudo mv /tmp/apt-lists /var/lib/apt/lists
  # The main suite alone is missing: its updates are there.
  mkdir /tmp/main-suite
  sudo find /var/lib/apt/lists -maxdepth 1 -name "*_dists_${codename}_*" \
    -exec mv -t /tmp/main-suite {} +
  sudo rm -f /var/cache/apt/*.bin
  check_refused 'the main suite missing' "$folder/new" '`sudo apt update`'
  sudo find /tmp/main-suite -type f -exec mv -t /var/lib/apt/lists {} +
  sudo rm -f /var/cache/apt/*.bin

  sudo mv /var/log/installer/initial-status.gz /tmp/initial-status.gz
  run_export
  same 'the original list missing: exit code' 0 "$status"
  same 'the original list missing: the first line' \
    '# May include packages that came with the system: its list of original packages is missing.' \
    "$(head -n 1 <<<"$out")"
  echo 'not gzip' | sudo tee /var/log/installer/initial-status.gz >/dev/null
  run_export
  same 'the original list damaged: exit code and output' '2:' "$status:$out"
  sudo mv /tmp/initial-status.gz /var/log/installer/initial-status.gz
  sudo chmod 600 /var/log/installer/initial-status.gz
  sudo chown root:root /var/log/installer/initial-status.gz
  run_export
  same 'the original list unreadable: exit code and output' '2:' "$status:$out"
  sudo chmod 644 /var/log/installer/initial-status.gz

  # The newer installer closes the folder to all but root and `adm`. Whether
  # the file is there then cannot be known outside `adm`.
  sudo chown root:adm /var/log/installer
  sudo chmod 770 /var/log/installer
  run_export
  same 'a closed folder, in adm: exit code' 0 "$status"
  same 'a closed folder, in adm: the original list is used' \
    'hello jq libjq1' "$(active <<<"$out")"
  same 'a closed folder, outside adm: the account is not in adm' sam "$(outside_adm id -nG)"
  status=0
  outside_adm test -e /var/log/installer/initial-status.gz || status=$?
  same 'a closed folder, outside adm: the file cannot be looked for' 1 "$status"
  status=0
  out=$(cd /tmp && outside_adm "$why" export 2>/tmp/export.err) || status=$?
  same 'a closed folder, outside adm: exit code' 0 "$status"
  same 'a closed folder, outside adm: the first line' \
    '# May include packages that came with the system: its list of original packages could not be looked for.' \
    "$(head -n 1 <<<"$out")"
  same 'a closed folder, outside adm: every chosen package is listed' \
    "$(apt-mark showmanual | sort)" "$(listed)"
  same 'a closed folder, outside adm: the warning about the hook log' \
    'why-installed: warning: cannot read /var/log/why-installed/hook.log, so folders will be unknown: Permission denied (os error 13)' \
    "$(cat /tmp/export.err)"
  # Outside `adm` there is a warning. With no one to read it, the file that
  # was asked for is still written.
  : >/tmp/export.status
  (cd /tmp && sleep 1 && {
    outside_adm "$why" export --output /tmp/unread
    echo $? >/tmp/export.status
  }) 2>&1 | true || true
  same 'export --output with its warnings closed early: exit code' 0 "$(cat /tmp/export.status)"
  same 'export --output with its warnings closed early: the file is there' \
    '# May include packages that came with the system: its list of original packages could not be looked for.' \
    "$(head -n 1 /tmp/unread 2>&1)"
  sudo chown root:root /var/log/installer
  sudo chmod 755 /var/log/installer

  # The install command of the top lines, as a new machine would run it: by a
  # user with sudo, at a terminal, with the normal dialog. hello and jq are
  # removed first, with all that jq brought. Apt then installs more packages than
  # the command names: when the two counts match and nothing is removed, it does
  # not ask.
  quietly sudo apt-get remove -y hello jq libjq1 libonig5
  printf '%s\nt-asks\n' "$list" >/tmp/install-list
  sed -n 's/^# Install: //p' <<<"$list" | sed 's|THIS_FILE|/tmp/install-list|' >/tmp/install.sh
  same 'the install command' \
    "sudo apt update && sudo apt install \$(grep -v '^#' /tmp/install-list)" \
    "$(cat /tmp/install.sh)"

  answer_apt n
  shows 'the install command: apt asks before it goes on' 'ontinue? [Y/n]'
  same 'the install command, answered no: exit code' 1 "$status"
  for package in t-asks jq libjq1 hello; do
    if installed "$package"; then
      fail 'the install command, answered no' "$package not installed" "$out"
    else
      pass "the install command, answered no: $package is not installed"
    fi
  done

  answer_apt y
  same 'the install command, answered yes: exit code' 0 "$status"
  same 'the install command: the package could ask' 'ANSWER true' "$(cat /tmp/answer 2>&1)"
  for package in t-asks jq libjq1 hello; do
    if installed "$package"; then
      pass "the install command, answered yes: $package is installed"
    else
      fail 'the install command, answered yes' "$package installed" "$(tail -n 20 <<<"$out")"
    fi
  done

  # A list that holds another boot loader: apt says what goes, and asks. The
  # sources are as they were, so without the update.
  cut_update /tmp/install.sh
  quietly sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y grub-pc
  printf '%s\ngrub-xen\n' "$list" >/tmp/install-list
  answer_apt n
  local removed
  # The heading of apt 2, and of apt 3.
  removed=$(awk '/^(The following packages will be REMOVED|REMOVING):/ { on = 1; next }
    /^[^ ]/ { on = 0 }
    on' <<<"$out")
  if [[ " ${removed//$'\n'/ } " == *' grub-pc '* ]]; then
    pass "another boot loader in the list: grub-pc is under REMOVED: ${removed//$'\n'/ }"
  else
    fail 'another boot loader in the list' 'grub-pc under REMOVED' "$out"
  fi
  same 'another boot loader, answered no: exit code' 1 "$status"
  if installed grub-pc && ! installed grub-xen; then
    pass 'another boot loader, answered no: grub-pc is kept'
  else
    fail 'another boot loader, answered no' 'grub-pc kept and no grub-xen' "$out"
  fi
  # As many names as packages to install: apt asks all the same, as it removes.
  printf 'hello\ngrub-xen\n' >/tmp/install-list
  answer_apt n
  if grep -qE '2 newly installed, 2 to remove|Installing: 2, Removing: 2' <<<"$out"; then
    pass 'a removal with matching counts: two to install and two to remove'
  else
    fail 'a removal with matching counts' 'two to install and two to remove' "$out"
  fi
  shows 'a removal with matching counts: apt asks' 'ontinue? [Y/n]'
  if installed grub-pc; then
    pass 'a removal with matching counts, answered no: grub-pc is kept'
  else
    fail 'a removal with matching counts, answered no' 'grub-pc kept' "$out"
  fi

  # A held package is a chosen one like any other.
  run_export
  local before=$out
  quietly sudo apt-mark hold hello
  run_export
  same 'a held package: the same list' "$before" "$out"
  quietly sudo apt-mark unhold hello

  # Two at once to one file: each succeeds, and the file is one whole list.
  local round first second bad=0
  mkdir -p /tmp/both
  for round in {1..10}; do
    (cd /tmp && "$why" export --output /tmp/both/list) &
    first=$!
    (cd /tmp && "$why" export --output /tmp/both/list) &
    second=$!
    wait "$first" || bad=$((bad + 1))
    wait "$second" || bad=$((bad + 1))
    [[ $(cat /tmp/both/list) == "$before" ]] || bad=$((bad + 1))
  done
  same 'two exports at once: failures in 10 rounds' 0 "$bad"
  same 'two exports at once: nothing else is left' list "$(ls -A /tmp/both)"

  # A folder name with line ends, as the hook records it, stays in its comment.
  local odd=$'/home/sam/web/odd\nevil-package\rmore'
  mkdir -p "$odd"
  quietly sudo apt-get remove -y hello
  (cd "$odd" && quietly sudo apt-get install -y hello)
  run_export
  shows 'a folder name with line ends: written out' 'folder /home/sam/web/odd\nevil-package\rmore'
  same 'a folder name with line ends: the same active packages' \
    "$(active <<<"$before")" "$(active <<<"$out")"

  # Passwords and tokens in the address of a source are not shown.
  offer secret secret 1
  publish secret Origin=Example
  offer token token 1
  publish token Origin=Example
  sudo rm /etc/apt/sources.list.d/secret.list /etc/apt/sources.list.d/token.list
  printf '%s\n' \
    'deb [trusted=yes] http://kim:pa55word@127.0.0.1:8765/secret ./' \
    'deb [trusted=yes] http://t0ken@127.0.0.1:8765/token ./' |
    sudo tee /etc/apt/sources.list.d/private.list >/dev/null
  python3 -I -m http.server 8765 --bind 127.0.0.1 --directory "$repos" >/tmp/http.log 2>&1 &
  local server=$!
  sleep 2
  quietly sudo apt-get update
  quietly sudo apt-get install -y t-secret t-token
  run_export
  kill "$server"
  shows 'a password in an address is left out' '# t-secret (http://127.0.0.1:8765/secret ./)'
  shows 'a token in an address is left out' '# t-token (http://127.0.0.1:8765/token ./)'
  same 'no password or token in the list or the warnings' 0 \
    "$(grep -cE 'pa55word|t0ken|kim:' <<<"$out$err")"
  # The server has gone, and the next updates must not look for it.
  sudo rm /etc/apt/sources.list.d/private.list

  missing_names "$list"
  another_architecture "$list" '# Not found in' t-foreign:i386
  another_architecture "$list" '# May not suit' grub-t-foreign:i386

  # Made to count as Ubuntu's, so that these stay packages to install.
  local ends
  for ends in zx zx+ zy zy+ zm zm-; do
    offer plus "$ends" 1
  done
  publish plus Origin=Ubuntu "Version=$version" "Codename=$codename" "Suite=$codename"
  quietly sudo apt-get update
  # With i386 switched on, and then without it.
  plus_names
  forget_i386
  missing_names "$list"
  plus_names updated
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
