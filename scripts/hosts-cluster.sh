#!/bin/bash
# Run a nadb cluster across machines over ssh. One node per host.
#   scripts/hosts-cluster.sh deploy | start-new | start | stop | wipe | kill N | start-node N | status | logs N
# NADB_CLUSTER names every node: "id=D|W@host:peerport:clientport,..." (the same
# string every node is given). The binary is copied from $NADB_BIN (default:
# this checkout's release build) to ~/nadb-run/nadb on each host, the console to ~/nadb-run/ui; data and log
# live in ~/nadb-run/data and ~/nadb-run/node.log there. Extra serve flags
# (e.g. --http 0.0.0.0:7300) come from $NADB_SERVE_ARGS.
# `start-new` once, for a cluster that has no data yet; without it nodes that
# have none wait for a copy from the others.
# The cluster key: NADB_KEY_FILE=FILE (nadb key new FILE); deploy copies it to
# ~/nadb-run/cluster.key on each host, and start uses it. While keys are changed
# NADB_KEY_FILE=NEW,OLD (docs/06-access-control.md, section 6). Without a key
# nodes start only with NADB_SERVE_ARGS=--insecure-lan. NADB_TLS=off|require is
# passed on to the nodes (section 6.5).
set -u
BIN=${NADB_BIN:-"$(dirname "$0")/../target/release/nadb"}
: "${NADB_CLUSTER:?set NADB_CLUSTER, e.g. 0=D@10.0.0.1:7100:7200,1=D@10.0.0.2:7100:7200,2=W@10.0.0.3:7100:7200}"
SSH="ssh -o BatchMode=yes -o ConnectTimeout=5"

host_of() { echo "$NADB_CLUSTER" | tr ',' '\n' | awk -F'[=@:]' -v id="$1" '$1==id {print $3}'; }
ids() { echo "$NADB_CLUSTER" | tr ',' '\n' | cut -d= -f1; }

keys() { echo "${NADB_KEY_FILE:-}" | tr ',' '\n' | sed '/^$/d'; }
copy_keys() { # to host $1; over ssh's own pipe, never in a command line
  local n=0 k
  for k in $(keys); do
    $SSH "$1" "umask 077; cat > ~/nadb-run/key.new && mv ~/nadb-run/key.new ~/nadb-run/cluster.key$([ $n = 0 ] || echo .old)" < "$k" || return 1
    n=$((n + 1))
  done
}
key_args() { local n=0; for _ in $(keys); do echo -n " --key-file cluster.key$([ $n = 0 ] || echo .old)"; n=$((n + 1)); done; }

start_node() {
  local h; h=$(host_of "$1")
  $SSH "$h" "cd ~/nadb-run && if [ -f node.pid ] && kill -0 \$(cat node.pid) 2>/dev/null; then echo 'node $1 already running'; else
    NADB_CLUSTER='$NADB_CLUSTER' NADB_TLS='${NADB_TLS:-}' nohup ./nadb serve ${2:-} --id $1 --dir data$(key_args) ${NADB_SERVE_ARGS:-} >>node.log 2>&1 & p=\$!; echo \$p > node.pid
    # (One whose port is taken ends at once.)
    sleep 1; if kill -0 \$p 2>/dev/null; then echo 'node $1 started on $h'; else rm -f node.pid; echo \"node $1 is not running: \$(tail -n 1 node.log)\" >&2; exit 1; fi; fi"
}

stop_node() {
  local h; h=$(host_of "$1")
  $SSH "$h" 'cd ~/nadb-run 2>/dev/null && [ -f node.pid ] && { p=$(cat node.pid); kill $p 2>/dev/null; for _ in $(seq 100); do kill -0 $p 2>/dev/null || break; sleep 0.1; done; kill -9 $p 2>/dev/null; rm -f node.pid; }; true'
}

# Commands over every host exit non-zero if any host failed (and say which).
failed=""
note() { failed="$failed $1"; echo "FAILED on node $1 ($(host_of "$1"))" >&2; }
finish() { [ -z "$failed" ] || { echo "$1 failed on node(s):$failed" >&2; exit 1; }; echo "$2"; }

case "${1:-}" in
  deploy) for i in $(ids); do h=$(host_of "$i"); { $SSH "$h" 'mkdir -p ~/nadb-run' && scp -q "$BIN" "$h:nadb-run/nadb.new" && $SSH "$h" 'mv ~/nadb-run/nadb.new ~/nadb-run/nadb' && scp -qr "$(dirname "$0")/../ui" "$h:nadb-run/" && copy_keys "$h" && echo "deployed to $h"; } || note "$i"; done; finish deploy deployed ;;
  start) for i in $(ids); do start_node "$i" || note "$i"; done; finish start started ;;
  start-new) for i in $(ids); do start_node "$i" --new-cluster || note "$i"; done; finish start-new started ;;
  start-node) start_node "$2" ;;
  stop) for i in $(ids); do stop_node "$i" || note "$i"; done; finish stop stopped ;;
  kill) h=$(host_of "$2"); $SSH "$h" 'kill -9 $(cat ~/nadb-run/node.pid) && rm -f ~/nadb-run/node.pid' && echo "node $2 on $h killed (SIGKILL)" ;;
  wipe) for i in $(ids); do { stop_node "$i" && $SSH "$(host_of "$i")" 'rm -rf ~/nadb-run/data ~/nadb-run/node.log && ! test -e ~/nadb-run/data'; } || note "$i"; done; finish wipe wiped ;;
  status) "$BIN" status ;;
  logs) $SSH "$(host_of "$2")" 'tail -n 30 ~/nadb-run/node.log' ;;
  *) echo "usage: $0 deploy | start-new | start | stop | wipe | kill N | start-node N | status | logs N"; exit 2 ;;
esac
