#!/bin/bash
# One node's process, called by the runner inside the node's namespace:
#   node.sh start|kill|pause|resume|wipe|keep DIR [command...]
# The process is found by DIR/pid and by its working directory, never by name:
# others may run the same programs on this machine.
set -u
what=$1 dir=$2; shift 2
pid() { local p; p=$(cat "$dir/pid" 2>/dev/null) || return 1
  # (mysqld goes to its data directory, below dir.)
  case "$(readlink "/proc/$p/cwd" 2>/dev/null)/" in "$dir"/*) echo "$p" ;; *) return 1 ;; esac; }
# A process that is gone though nobody here killed it: written down once, with
# what it said last. (A nadb that finds its directory damaged says so and ends.)
fell() { [ -e "$dir/pid" ] && ! pid >/dev/null || return 1
  { echo "=== gone by itself, seen $(date -u +%T.%3N) at \"$what\""; tail -n 6 "$dir/node.log" | cut -c1-600; } >> "$dir/fell.txt"
  echo "=== gone by itself, seen $(date -u +%T.%3N)" >> "$dir/node.log"; rm -f "$dir/pid"; }
fell && echo "fell"
case $what in
  start) p=$(pid) && { echo "running ($p)"; exit 0; }
    mkdir -p "$dir"; cd "$dir" || exit 1
    echo "=== start $(date -u +%T.%3N)" >> node.log
    setsid nohup "$@" >> node.log 2>&1 < /dev/null &
    echo $! > pid; echo started ;;
  kill) p=$(pid) || { echo "not running"; exit 0; }
    echo "=== kill -9 $(date -u +%T.%3N)" >> "$dir/node.log"
    kill -9 "$p"; for _ in $(seq 100); do [ -d "/proc/$p/fd" ] && [ -n "$(readlink "/proc/$p/cwd")" ] || break; sleep 0.05; done
    [ -z "$(readlink "/proc/$p/cwd" 2>/dev/null)" ] || { echo "$p is still there"; exit 3; }
    # (Its last threads may still hold its files: nadb would refuse to start.)
    for _ in $(seq 100); do [ ! -e "$dir/data/running.lock" ] || flock -n "$dir/data/running.lock" true && break; sleep 0.05; done
    rm -f "$dir/pid"; echo killed ;;
  pause) p=$(pid) || { echo "not running"; exit 0; }
    echo "=== pause $(date -u +%T.%3N)" >> "$dir/node.log"; kill -STOP "$p"; echo paused ;;
  resume) p=$(pid) || { echo "not running"; exit 0; }
    echo "=== resume $(date -u +%T.%3N)" >> "$dir/node.log"; kill -CONT "$p"; echo resumed ;;
  wipe) p=$(pid) && { echo "still running ($p)"; exit 3; }
    case $dir in */nodes/10.77.7.*) rm -rf "$dir"; echo wiped ;; *) exit 2 ;; esac ;;
  keep) p=$(pid) && { echo "still running ($p)"; exit 3; } # out of the way, for a look
    [ -d "$dir" ] || { echo "nothing there"; exit 0; }
    case $dir in */nodes/10.77.7.*) k=${dir/\/nodes\//\/nodes-kept\/}; mkdir -p "$(dirname "$k")"; rm -rf "$k"; mv "$dir" "$k"; echo kept ;; *) exit 2 ;; esac ;;
esac
