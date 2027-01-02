#!/bin/bash
# An index dropped by this version, and an older one that gets the files.
#   scripts/dropped-index-old.sh NEW_BINARY OLD_BINARY [FIRST_PORT]
# On clusters of its own on this machine (OLD: 0.1.7 or 0.1.8, as published):
#   - OLD refuses the files and a backup, and names the table, also where the
#     last index went and its entries are not cleared yet;
#   - NEW goes on with them; after ALTER TABLE ... FORCE OLD reads them;
#   - a node that was away for the drop comes back as OLD, leads, and is right;
#   - with both data nodes NEW and there, the drop takes the quick way.
# Exit code 1 if any of it is not so.
set -u
NEW=$(realpath "$1"); OLD=$(realpath "$2"); P=${3:-28900}
D=$(mktemp -d); BAD=0
declare -A PID
say() { if [ "$1" = 0 ]; then echo "ok    $2"; else echo "BAD   $2: ${3:-}"; BAD=1; fi; }
has() { [[ "$1" == *"$2"* ]]; say $? "$3" "$1"; }
start() { # node, binary, more
  "$2" serve ${3:-} --id "$1" --dir "$D/$C-$1" >>"$D/$C-$1.log" 2>&1 & PID[$1]=$!; }
halt() { kill "${4:--TERM}" "${PID[$1]}" 2>/dev/null; wait "${PID[$1]}" 2>/dev/null; }
trap 'for p in "${PID[@]}"; do kill -9 "$p" 2>/dev/null; done; rm -rf "$D"' EXIT
q() { "$NEW" sql --db app "$1" 2>&1; }
lead() { for _ in $(seq 150); do [ "$("$NEW" status 2>/dev/null | awk '$3 == "peacekeeper" { print $1 }')" = "$1" ] && return 0; sleep 0.2; done; return 1; }
cluster() { C=$1; NADB_CLUSTER=""; for i in $(seq 0 $(($2 - 1))); do k=D; [ "$i" = 2 ] && k=W; NADB_CLUSTER+="${NADB_CLUSTER:+,}$i=$k@127.0.0.1:$((P + i)):$((P + 3 + i))"; done; export NADB_CLUSTER; P=$((P + 10)); }
table() {
  "$NEW" sql "CREATE DATABASE app" >/dev/null
  q "CREATE TABLE t (id INT PRIMARY KEY, email VARCHAR(40), n INT, c INT, UNIQUE KEY uq (email), KEY kn (n), UNIQUE KEY uc (c), KEY kl (c, n))" >/dev/null
  q "INSERT INTO t VALUES (1,'a',10,7),(2,'b',20,8),(3,'c',20,9)" >/dev/null
}
right() { # what
  has "$(q "CHECK TABLE t")" '"status","OK"' "$1: CHECK TABLE"
  has "$(q "SELECT COUNT(*) FROM t FORCE INDEX (kn) WHERE n = 20")" '[[2]]' "$1: rows by an index"
  has "$(q "INSERT INTO t VALUES (9,'z',1,7)")" "Duplicate entry" "$1: a duplicate is refused"
}

reads() { # does OLD take a backup of the cluster as it is?
  rm -f "$D/now.nadb"; "$NEW" backup --to "$D/now.nadb" >/dev/null 2>&1 && [ -s "$D/now.nadb" ] || { say 1 "a backup to ask OLD with"; return 2; }
  out=$("$OLD" backup verify "$D/now.nadb" 2>&1); }

for key in uq kl; do
  echo "== one node, DROP KEY $key, then OLD"
  cluster "one-$key" 1; start 0 "$NEW" --new-cluster; lead 0; table
  has "$(q "ALTER TABLE t DROP KEY $key")" '"ok":true' "dropped"
  "$NEW" backup --to "$D/$key.nadb" >/dev/null 2>&1
  kill -9 "${PID[0]}"; wait "${PID[0]}" 2>/dev/null
  start 0 "$OLD"
  for _ in $(seq 100); do kill -0 "${PID[0]}" 2>/dev/null || break; sleep 0.1; done
  ! kill -0 "${PID[0]}" 2>/dev/null; say $? "OLD ends"; halt 0
  has "$(tail -5 "$D/$C-0.log")" "catalog entry for app.t" "... and names the table"
  out=$("$OLD" backup verify "$D/$key.nadb" 2>&1); [ $? != 0 ]; say $? "OLD refuses the backup" "$out"
  start 0 "$NEW"; lead 0; right "NEW again"
  has "$(q "ALTER TABLE t FORCE")" '"ok":true' "FORCE"
  halt 0; start 0 "$OLD"; lead 0; right "OLD after FORCE"
  has "$(q "ALTER TABLE t ADD KEY more (n, id)")" '"ok":true' "OLD adds an index"; sleep 3; right "... later"
  halt 0
  cluster "into-$key" 1; start 0 "$OLD" --new-cluster; lead 0
  out=$("$OLD" backup restore "$D/$key.nadb" 2>&1); [ $? != 0 ]; say $? "OLD does not restore it" "$out"
  halt 0
done

echo "== three nodes: node 1 is away for the drop and comes back OLD"
cluster three 3; for i in 0 1 2; do start $i "$NEW" --new-cluster; done
"$NEW" wait --secs 30 >/dev/null; table; sleep 3
halt 1; lead 0
has "$(q "ALTER TABLE t DROP KEY uq")" '"ok":true' "dropped while it is away"
reads; say $? "... the table was written again: OLD reads it" "${out:-}"
start 1 "$OLD"; sleep 6; halt 0
lead 1; say $? "OLD leads"; right "OLD leads"
start 0 "$NEW"; sleep 5; halt 1; start 1 "$NEW"; lead 0; sleep 5
has "$(q "ALTER TABLE t DROP KEY kn, ADD COLUMN x INT NULL")" '"ok":true' "both NEW: dropped"
has "$(q "CHECK TABLE t")" '"status","OK"' "... and right"
reads; [ $? = 1 ] && [[ "$out" == *"catalog entry for app.t"* ]]; say $? "... the quick way: OLD refuses it" "${out:-}"
exit $BAD
