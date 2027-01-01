#!/bin/bash
# Before a release: is the new version worse than the public one anywhere, by
# MySQL's measure?
#   scripts/not-worse.sh OLD NEW MYSQL_PORT
# OLD, NEW: nadb programs. MYSQL_PORT: a MySQL 9.7.4 on 127.0.0.1, root without a
# password (a throwaway one). All three checks run even if one finds a regression:
#   compat/value-order.js  a kept DELETE with values of 14 kinds in every order,
#                          around a change of its table and of another
#   compat/not-worse.js    26,214 expressions in six forms, two sql_modes
#   compat/oneof-check.js  three fixed seeds, including reads after writes
# Exit code: 0 not worse, 1 worse, 2 not (wholly) measured: that is no pass.
# PORT=17710: it uses PORT to PORT+39. SELF_CHECK=1 permits identical
# programs for testing the checker itself.
# PARTS=4: how many run side by side. OUT=DIR: a new directory without links.
# GATE_PREFIX=w_ reserves local scratch schemas. See compat/README.md.
# LIST=FILE: other expressions (a short run is no proof for a release).
# VALUE_ORDER_ALLOW=0.1.0 or =bound: permit only the named 1292 refusals (see compat/README.md).
set -u
[ $# = 3 ] || { sed -n '2,17p' "$0" | cut -c3-; exit 2; }
cd "$(dirname "$0")/.." || exit 2
port=${PORT:-17710} parts=${PARTS:-4} my=$3 pids=() data=()
root=$PWD
umask 077
no() { echo "not-worse: $*" >&2; exit 2; }
[ "$parts" -ge 1 ] && [ "$parts" -le 4 ] || no "PARTS is 1 to 4"
# Keep the working directory on the new directory, even if a parent moves.
absolute() { case $1 in /*) printf '%s' "$1" ;; *) printf '%s/%s' "$root" "$1" ;; esac; }
old=$(absolute "$1"); new=$(absolute "$2")
if [[ -v LIST ]]; then
  LIST=$(absolute "$LIST")
  [ -f "$LIST" ] && grep -q '[^[:space:]]' "$LIST" || no "LIST must name a nonempty expression file"
fi
if [ -n "${OUT+x}" ]; then
  [ -n "$OUT" ] || no "OUT cannot be empty"
  out=$(realpath -ms -- "$OUT") || no "invalid OUT"
  parent=${out%/*}
  cd -P -- "${parent:-/}" || no "OUT must have an existing parent"
  [ "$PWD" = "${parent:-/}" ] || no "OUT must not use symbolic links"
  name=./${out##*/}
  mkdir -m 700 -- "$name" || no "OUT must be a new directory"
  cd -P -- "$name" && [ "$PWD" = "$out" ] || no "cannot enter output directory"
else
  out=$(mktemp -d) && cd -P -- "$out" || no "cannot make output directory"
fi
out=$PWD
(cd "$root/compat" && node -e 'require.resolve("mysql2/promise")') || no "run npm install in compat first"
# Copies: a build beside it must not change what is measured.
cp -- "$old" ./old && cp -- "$new" ./new || exit 2
if cmp -s ./old ./new; then
  [ "${SELF_CHECK:-0}" = 1 ] || no "OLD and NEW are the same program"
  echo "SELF CHECK: identical programs"
fi
sha256sum ./old ./new
for ((p = port; p < port + 40; p++)); do (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null && no "port $p is in use (PORT=...)"; done
(exec 3<>"/dev/tcp/127.0.0.1/$my") 2>/dev/null || no "no MySQL on port $my"
node "$root/compat/lib/gate-db.js" "$my" || no "cannot check interrupted schemas"
cleanup() {
  if (( ${#pids[@]} )); then kill "${pids[@]}" 2>/dev/null; wait; fi
  if (( ${#data[@]} )); then rm -rf -- "${data[@]}"; fi
}
trap cleanup EXIT
trap 'exit 2' INT TERM
worst=0
said() { echo "$1: exit code $2"; [ "$2" -gt 2 ] && set -- "$1" 2; [ "$2" -gt "$worst" ] && worst=$2; }

start() { # NAME PORT
  local new=; grep -q -e --new-cluster "./$1" && new=--new-cluster
  local dir
  dir=$(mktemp -d "./data-$1.XXXXXXXX") || no "cannot make node directory"
  data+=("$dir")
  # The second pair must report its own successful bind.
  : > "./$1.log" || no "cannot open node log"
  NADB_CLUSTER="0=D@127.0.0.1:$(($2 + 8)):$(($2 + 9))" "./$1" serve --id 0 --dir "$dir" --mysql "127.0.0.1:$2" $new > "./$1.log" 2>&1 &
  pids+=($!)
  for ((i = 0; i < 150; i++)); do
    # (It says itself that it has the port: another server there is not what is to be measured.)
    grep -q "MySQL protocol on 127.0.0.1:$2" "./$1.log" && kill -0 "${pids[-1]}" 2>/dev/null && return
    kill -0 "${pids[-1]}" 2>/dev/null || break
    sleep 0.2
  done
  tail -5 "./$1.log" >&2; no "$1 did not start"
}
start old $port; start new $((port + 10))
GATE_REPORT=./totals.value node "$root/compat/value-order.js" $port $((port + 10)) "$my" > "./value-order.txt" 2> "./value-order.err" & pids+=($!); wait $!; r=$?; unset 'pids[-1]'
cat "./value-order.txt"; [ $r -gt 1 ] && tail -5 "./value-order.err"
said value-order $r
kill "${pids[@]}" 2>/dev/null; wait; pids=()

run=()
for ((k = 0; k < parts; k++)); do
  GATE_REPORT="./totals.$k" GATE_PORT=$((port + 10 * k)) GATE_PART=$k/$parts GATE_KEEP="./answers.$k" node "$root/compat/not-worse.js" "./old" "./new" "$my" ${LIST:+"$LIST"} > "./part.$k" 2> "./err.$k" &
  run+=($!); pids+=($!)
done
for ((k = 0; k < parts; k++)); do
  wait "${run[k]}"; r=$?; unset 'pids[k]'
  cat "./part.$k"; [ $r -gt 1 ] && tail -5 "./err.$k"
  said "not-worse, part $((k + 1)) of $parts" $r
done
# Run with fresh nodes so no connection or table from earlier checks survives.
mv ./old.log ./value-old.log && mv ./new.log ./value-new.log || no "cannot keep value-order logs"
start old "$port"; start new $((port + 10))
node "$root/compat/oneof-check.js" "$port" $((port + 10)) "$my" > ./oneof.txt 2> ./oneof.err &
pids+=($!); wait $!; r=$?
unset 'pids[-1]'
cat ./oneof.txt
[ "$r" -gt 1 ] && tail -5 ./oneof.err
said oneof "$r"
echo "all answers: $out"
case $worst in 0) echo "NOT WORSE" ;; 1) echo "WORSE" ;; *) echo "NOT MEASURED: no pass" ;; esac
if [ "$worst" -lt 2 ]; then
  node "$root/compat/absolute.js" ./totals.* || exit 2
fi
exit "$worst"
