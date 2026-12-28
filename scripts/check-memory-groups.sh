#!/bin/bash
# Linux with systemd, a throwaway machine (CI): the terminal that uses the most
# memory is ended alone by the real systemd-oomd; the others and their holder
# stay. Installs systemd-oomd and lowers its limits. Usage: <this> <nhc>
set -euo pipefail
trap 'echo "check-memory-groups: line $LINENO failed" >&2' ERR
[ "${CI:-}" = true ] || { echo "check-memory-groups: only on a throwaway CI machine" >&2; exit 2; }
nhc=$(realpath "$1")
export XDG_RUNTIME_DIR=/run/user/$(id -u)
unset DBUS_SESSION_BUS_ADDRESS
sudo loginctl enable-linger "$(id -un)"
command -v oomctl >/dev/null || { sudo apt-get update -qq; sudo apt-get install -yqq systemd-oomd; }
until [ -S "$XDG_RUNTIME_DIR/systemd/private" ]; do sleep 0.2; done
grep -q partition\\\|file /proc/swaps || { sudo fallocate -l 2G /oomd.swap; sudo chmod 600 /oomd.swap; sudo mkswap -q /oomd.swap; sudo swapon /oomd.swap; }
systemctl --version | head -1; cat /proc/swaps

run() { "$nhc" --json run --bg -- "$@"; }
state() { "$nhc" --json get "$1"; }
run sleep 600
run python3 -c 'import os,time; b=os.urandom(700<<20); time.sleep(600)'
run sleep 601
"$nhc" ls
sleep 6

service=$(systemctl --user list-units --plain --no-legend 'nearshell-hold-*' | cut -d' ' -f1)
tree=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value "$service")
for group in "$tree"/*/; do echo "$(basename "$group"): $(tr '\n' ' ' <"$group/cgroup.procs") memory $(cat "$group/memory.current")"; done
# These files' size is always 0: read them.
has_programs() { [ -n "$(cat "$1/cgroup.procs")" ]; }
[ -z "$(cat "$tree/cgroup.procs")" ]
grep -qx "$(systemctl --user show -p MainPID --value "$service")" "$tree/holder/cgroup.procs"
for t in 1 2 3; do has_programs "$tree/terminal-$t"; done

# What ends without leaving anything takes its group along.
"$nhc" kill t3
for _ in $(seq 50); do [ -e "$tree/terminal-3" ] || break; sleep 0.1; done
[ ! -e "$tree/terminal-3" ]

# Into swap with it, then let systemd-oomd act on more than 1 % of both.
echo 500M >"$tree/terminal-2/memory.reclaim" || true
echo "in swap: $(cat "$tree/terminal-2/memory.swap.current")"
sudo mkdir -p /etc/systemd/oomd.conf.d
printf '[OOM]\nSwapUsedLimit=1%%\n' | sudo tee /etc/systemd/oomd.conf.d/check.conf
sudo systemctl restart systemd-oomd
# The user manager tells a running one.
systemctl --user set-property --runtime app.slice ManagedOOMSwap=kill
for _ in $(seq 60); do [ "$(state t2 | grep -c '"state": *"finished"')" = 1 ] && break; sleep 0.5; done
oomctl || true
sudo journalctl -u systemd-oomd --no-pager | tail -12
"$nhc" ls --all 2>/dev/null || "$nhc" ls
state t2
sudo journalctl -u systemd-oomd --no-pager >/tmp/oomd.log
grep -q "terminal-2.* due to " /tmp/oomd.log
has_programs "$tree/terminal-1"
systemctl --user is-active "$service"
run true
echo "check-memory-groups: ok"
