#!/bin/bash
# Wipe a cluster and load SQL dumps into it again, in order, stopping at the
# first restore that is not at parity.
#   scripts/reload.sh --wipe DUMP_DIR db1 db2 ...    loads DUMP_DIR/<db>.sql as database <db>
# --wipe is required: this DELETES every node's data first. Test clusters only;
# never point it at a cluster holding data you cannot load again.
# Runs scripts/hosts-cluster.sh wipe + deploy + start-new (NADB_CLUSTER, NADB_BIN,
# NADB_SERVE_ARGS as there), waits for a Peacekeeper, then `nadb restore` for
# each dump. Reports go to DUMP_DIR/restore-<db>.txt.
# NADB_LOAD_HOST=user@host: the dumps are on that machine (DUMP_DIR is a path
# there) and each restore runs there, with the binary deployed to
# ~/nadb-run/nadb and its key (it must be a cluster host, or have copies there).
set -u
[ "${1:-}" = "--wipe" ] || { echo "usage: $0 --wipe DUMP_DIR db1 [db2 ...]   (deletes all cluster data first)"; exit 2; }
shift
dir=${1:?usage: $0 --wipe DUMP_DIR db1 [db2 ...]}; shift
[ $# -gt 0 ] || { echo "name at least one database"; exit 2; }
here="$(dirname "$0")"
BIN=${NADB_BIN:-"$here/../target/release/nadb"}
: "${NADB_CLUSTER:?set NADB_CLUSTER (see scripts/hosts-cluster.sh)}"
LOAD=${NADB_LOAD_HOST:-}
on_load() { if [ -n "$LOAD" ]; then ssh -o BatchMode=yes "$LOAD" "$1"; else bash -c "$1"; fi; }
# Check every dump BEFORE wiping anything: it must exist and define tables.
for db in "$@"; do
  n=$(on_load "grep -c '^CREATE TABLE' $dir/$db.sql 2>/dev/null") || n=0
  [ "${n:-0}" -gt 0 ] || { echo "refusing to wipe: $dir/$db.sql is missing, unreadable or defines no tables"; exit 2; }
  echo "$db: $n tables in the dump"
done
RBIN=$BIN; [ -n "$LOAD" ] && RBIN='~/nadb-run/nadb'
KEY=${NADB_KEY_FILE:-}; [ -n "$LOAD" ] && [ -n "$KEY" ] && KEY='$HOME/nadb-run/cluster.key'

"$here/hosts-cluster.sh" wipe && "$here/hosts-cluster.sh" deploy && "$here/hosts-cluster.sh" start-new || exit 1
# Wait for a Peacekeeper with every node up (status prints a table; DOWN marks
# a node that does not answer).
up=""
for _ in $(seq 60); do
  st=$("$BIN" status 2>/dev/null)
  if echo "$st" | grep -qw peacekeeper && ! echo "$st" | grep -qw DOWN; then up=1; break; fi
  sleep 1
done
[ -n "$up" ] || { echo "cluster did not come up with every node:"; echo "$st"; exit 1; }
total=$(date +%s)
for db in "$@"; do
  t=$(date +%s)
  on_load "NADB_CLUSTER='$NADB_CLUSTER' NADB_KEY_FILE=\"$KEY\" NADB_TLS='${NADB_TLS:-}' $RBIN restore $dir/$db.sql --db $db > $dir/restore-$db.txt 2>&1"
  rc=$?
  echo "$db: $(on_load "grep -E 'tables restored' $dir/restore-$db.txt | tail -1") ($(( $(date +%s) - t )) s, exit $rc)"
  [ $rc -eq 0 ] || { echo "stopping: $db is not at parity (see $dir/restore-$db.txt)"; exit 1; }
done
echo "all loaded in $(( $(date +%s) - total )) s"
