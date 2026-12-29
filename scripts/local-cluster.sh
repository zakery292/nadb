#!/bin/bash
# Run a 3-node nadb cluster on one machine (two data nodes + a witness).
#   scripts/local-cluster.sh start | stop | kill N | start-node N | status
# `start` makes a new cluster if there is none. `start-node` does not: a node
# whose directory is empty gets its data from the others.
# Data in $NADB_DATA (default /tmp/nadb), logs in $NADB_DATA/N.log.
# With NADB_KEY_FILE set, nodes and commands use that cluster key; without it
# they work on this machine only.
# A node that does not come up is named, and the exit code is 1.
# Extra serve options for node N in $NADB_ARGS_N (e.g. NADB_ARGS_0="--mysql 127.0.0.1:3307").
set -u
BIN=${NADB_BIN:-"$(dirname "$0")/../target/release/nadb"}
DATA=${NADB_DATA:-/tmp/nadb}
export NADB_CLUSTER=${NADB_CLUSTER:-"0=D@127.0.0.1:7100:7200,1=D@127.0.0.1:7101:7201,2=W@127.0.0.1:7102:7202"}

start_node() {
  mkdir -p "$DATA"
  if [ -f "$DATA/$1.pid" ] && kill -0 "$(cat "$DATA/$1.pid")" 2>/dev/null; then echo "node $1 already running"; return; fi
  local extra="NADB_ARGS_$1"
  # shellcheck disable=SC2086
  nohup "$BIN" serve ${2:-} --id "$1" --dir "$DATA/$1" ${!extra:-} >>"$DATA/$1.log" 2>&1 &
  local pid=$!; echo $pid >"$DATA/$1.pid"
  # Its peer and client port, and what $NADB_ARGS_N names.
  local ports; ports=$(echo "$NADB_CLUSTER" | tr ',' '\n' | awk -F: -v id="$1" 'index($1, id "=") == 1 { print $(NF - 1), $NF }')
  # shellcheck disable=SC2086
  ports="$ports $(echo ${!extra:-} | grep -oE -- '--(http|mysql)[ =][^ ]+' | sed 's/.*://' | tr '\n' ' ')"
  # shellcheck disable=SC2086
  "$(dirname "$0")/running.sh" "$1" $pid "$DATA/$1.log" $ports || { rm -f "$DATA/$1.pid"; return 1; }
  echo "node $1 started (pid $pid)"
}

case "${1:-}" in
  start) bad=0; for n in 0 1 2; do start_node $n --new-cluster || bad=1; done; exit $bad ;;
  start-node) start_node "$2" ;;
  kill) kill -9 "$(cat "$DATA/$2.pid")" && echo "node $2 killed (SIGKILL)" ;;
  stop) for n in 0 1 2; do
          if [ -f "$DATA/$n.pid" ]; then
            pid=$(cat "$DATA/$n.pid"); kill "$pid" 2>/dev/null
            # wait until it is gone, so its ports are free for the next start
            for _ in $(seq 100); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
            kill -9 "$pid" 2>/dev/null
            rm -f "$DATA/$n.pid"
          fi
        done; echo stopped ;;
  status) "$BIN" status ;;
  *) echo "usage: $0 start | stop | kill N | start-node N | status"; exit 2 ;;
esac
