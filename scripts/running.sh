#!/bin/bash
# Is a node that was just started really running? Waits until process PID
# itself listens on every PORT; otherwise says why not, and exits 1.
#   scripts/running.sh NAME PID LOG PORT...      LOG: its log, or - for none
# (A node whose port is taken ends at once, and whoever has the port would
# answer in its place.) For the scripts here that start nodes. Linux.
name=$1 pid=$2 log=$3; shift 3
owns() { # port: does the process have a socket that listens there?
  local hex inode; hex=$(printf ':%04X' "$1")
  for inode in $(awk -v p="$hex" '$4 == "0A" && substr($2, length($2) - 4) == p { print $10 }' /proc/net/tcp /proc/net/tcp6 2>/dev/null); do
    find "/proc/$pid/fd" -lname "socket:\[$inode\]" 2>/dev/null | grep -q . && return 0
  done
  return 1
}
no() {
  echo "node $name is not running: $1" >&2
  # (The kernel gives those to outgoing connections, at any moment.)
  read -r low high </proc/sys/net/ipv4/ip_local_port_range
  local in=; for p in $ports; do [ "$p" -ge "$low" ] && [ "$p" -le "$high" ] && in="$in $p"; done
  [ -n "$in" ] && echo "(the kernel gives ports $low-$high to outgoing connections, so also$in: take some below $low)" >&2
  exit 1
}
ports="$*"
for _ in $(seq 300); do
  # (Z: ended, and its parent has not asked yet.)
  state=$(awk '/^State:/ { print $2 }' "/proc/$pid/status" 2>/dev/null)
  if [ -z "$state" ] || [ "$state" = Z ]; then
    why=; [ "$log" != - ] && why=$(tail -n 1 "$log" 2>/dev/null)
    no "${why:-it ended at once}"
  fi
  all=1; for p in $ports; do owns "$p" || { all=; break; }; done
  [ -n "$all" ] && exit 0
  sleep 0.05
done
no "process $pid does not listen on ports $ports after 15 s"
