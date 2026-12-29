#!/bin/bash
# The backup drill (docs/11-backup.md): on a scratch cluster of its own, back
# up while clients write, kill nodes during it, damage copies, wipe, restore,
# compare, go on writing. About a minute. Needs the mysql client.
#   scripts/backup-drill.sh
# NADB_BIN: the binary; DRILL_PORT: first of the ports it uses (default 17100);
# DRILL_DIR: where (default: a new directory under /tmp, removed at the end);
# DRILL_MB: size of the bulk table (default 60).
set -u
here=$(cd "$(dirname "$0")" && pwd)
export NADB_BIN=${NADB_BIN:-$here/../target/release/nadb}
P=${DRILL_PORT:-17100}; MB=${DRILL_MB:-60}
DIR=${DRILL_DIR:-$(mktemp -d /tmp/nadb-drill.XXXXXX)}; mkdir -p "$DIR/out"
[ -e "$DIR/data" ] && { echo "$DIR was used before: remove it first"; exit 2; }
export NADB_DATA=$DIR/data
export NADB_CLUSTER="0=D@127.0.0.1:$P:$((P+100)),1=D@127.0.0.1:$((P+1)):$((P+101)),2=W@127.0.0.1:$((P+2)):$((P+102))"
export NADB_ARGS_0="--mysql 127.0.0.1:$((P+206))" NADB_ARGS_1="--mysql 127.0.0.1:$((P+207))"
export MYSQL_PWD=
user=root
n() { "$NADB_BIN" "$@"; }
# SQL on node 0's port, or $port.
sql() { mysql --no-defaults --ssl-mode=DISABLED --default-character-set=utf8mb4 --max-allowed-packet=64M -h127.0.0.1 -P"${port:-$((P+206))}" -u"$user" -N -B "$@"; }
step() { echo; echo "== $*"; }
fails=0
good() { echo "   ok: $*"; }
bad() { echo "   FAILED: $*"; fails=$((fails + 1)); }
is() { if [ -n "$2" ] && [ "$2" = "$3" ]; then good "$1 ($2)"; else bad "$1: $2, expected $3"; fi; }
refused() { # text, words the refusal must have, command...
  local what=$1 words=$2 out; shift 2
  if out=$("$@" 2>&1); then bad "$what was taken"; elif grep -qi -- "$words" <<<"$out"; then good "$what is refused: $(grep -i -m1 -- "$words" <<<"$out" | cut -c1-150)"; else bad "$what: another error: $out"; fi
}
cluster() { "$here/local-cluster.sh" "$@" >/dev/null || { bad "local-cluster.sh $*"; return 1; }; }
kill_node() { # and wait until it is gone
  local pid; pid=$(cat "$NADB_DATA/$1.pid"); kill -9 "$pid"; while kill -0 "$pid" 2>/dev/null; do sleep 0.02; done
}
leader() { local l; for _ in $(seq 100); do l=$(n status 2>/dev/null | awk '$3=="peacekeeper"{print $1}' | tail -1); [ -n "$l" ] && { echo "$l"; return; }; sleep 0.1; done; }
up() { for _ in $(seq 100); do n sql "SELECT 1" 2>/dev/null | grep -q '"ok":true\|unfinished' && return; sleep 0.1; done; bad "the cluster did not start"; }
writers=
stop_writers() { rm -f "$DIR/go"; [ -n "$writers" ] && wait $writers 2>/dev/null; writers=; }
finish() { stop_writers; cluster stop; [ -z "${DRILL_DIR:-}" ] && rm -rf "$DIR"; }
trap finish EXIT
wipe() { cluster stop; rm -rf "$NADB_DATA"; cluster start; user=root; MYSQL_PWD=; up; }
as_drill() { user=drill; MYSQL_PWD=drill-pw; }

ACCOUNTS=200
step "load: types, views, counters, foreign keys, large values, an account"
cluster start || exit 1; up
sql <<SQL || bad "schema"
CREATE DATABASE IF NOT EXISTS drill; USE drill;
CREATE TABLE accounts (id INT PRIMARY KEY, name VARCHAR(40) NOT NULL, balance DECIMAL(12,2) NOT NULL, UNIQUE KEY by_name (name), CHECK (balance > -1000000));
CREATE TABLE moves (id BIGINT AUTO_INCREMENT PRIMARY KEY, src INT NOT NULL, dst INT NOT NULL, amount DECIMAL(12,2) NOT NULL, ref VARCHAR(40) NOT NULL, at TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), UNIQUE KEY (ref), KEY (src), KEY (dst), CONSTRAINT f1 FOREIGN KEY (src) REFERENCES accounts (id), CONSTRAINT f2 FOREIGN KEY (dst) REFERENCES accounts (id));
CREATE TABLE kinds (id INT UNSIGNED AUTO_INCREMENT PRIMARY KEY, t TINYINT, b BIGINT UNSIGNED, de DECIMAL(65,10), f FLOAT, d DOUBLE, s VARCHAR(100), c CHAR(5) COLLATE utf8mb4_bin, bi VARBINARY(20), x BLOB, j JSON, e ENUM('a','b c'), st SET('x','y'), da DATE, ti TIME(2), dt DATETIME(6), ts TIMESTAMP NULL, y YEAR, bt BIT(5), g INT GENERATED ALWAYS AS (t * 2) STORED) AUTO_INCREMENT=1000;
INSERT INTO kinds (t, b, de, f, d, s, c, bi, x, j, e, st, da, ti, dt, ts, y, bt) VALUES
 (-5, 18446744073709551615, '-1234567890123456789012345678901234567890123456789012345.0123456789', 1.5, 1e-300, 'it''s; -- "q" \\\\ žluťoučký 🐎', 'Ab', x'00FF0A', x'0001', '{"a": [1, null, "ž"]}', 'b c', 'x,y', '2024-02-29', '-100:00:00.25', '9999-12-31 23:59:59.999999', '2026-12-27 01:02:03', 1999, 21),
 (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
CREATE TABLE big (id INT PRIMARY KEY, v LONGBLOB);
CREATE TABLE bulk (id INT PRIMARY KEY, grp INT, a VARCHAR(255), KEY (grp));
CREATE TABLE gone (id INT PRIMARY KEY); INSERT INTO gone VALUES (1), (2); DROP TABLE gone;
SQL
{ echo -n "INSERT INTO accounts VALUES "; for i in $(seq $ACCOUNTS); do [ "$i" -gt 1 ] && echo -n ,; echo -n "($i,'acc $i',1000)"; done; echo ";"; } | sql drill
for i in 1 2 3 4; do echo "INSERT INTO big VALUES ($i, x'$(head -c $((i * 1024 * 1024)) /dev/urandom | od -An -v -tx1 | tr -d ' \n')');"; done | sql drill || bad "large values"
awk -v n=$((MB * 5000)) 'BEGIN { srand(7); for (i = 1; i <= n; i++) { if (i % 2000 == 1) printf "%sINSERT INTO bulk VALUES ", (i > 1 ? ";\n" : ""); else printf ","; s = ""; for (k = 0; k < 18; k++) s = s sprintf("%09d", rand() * 1e9); printf "(%d,%d,\"%s\")", i, i % 977, s } print ";" }' | sql drill || bad "bulk rows"
sql -e "CREATE USER drill IDENTIFIED BY 'drill-pw'" || bad "account"
as_drill
sql -e "GRANT ALL PRIVILEGES ON *.* TO drill" || bad "grant"
sql drill <<SQL || bad "views"
CREATE VIEW totals AS SELECT src AS id, SUM(amount) AS sent, COUNT(*) AS n FROM moves GROUP BY src;
CREATE VIEW rich AS SELECT id, name FROM accounts WHERE balance > 1000;
SQL
sql drill <<SQL || bad "row security"
CREATE TABLE secret (id INT PRIMARY KEY, owner VARCHAR(20)); INSERT INTO secret VALUES (1, 'reader'), (2, 'other');
CREATE USER reader IDENTIFIED BY 'reader-pw'; GRANT SELECT ON drill.* TO reader;
ALTER TABLE secret ENABLE ROW SECURITY; CREATE POLICY own ON secret FOR SELECT TO reader USING (owner = 'reader');
SQL
seen() { MYSQL_PWD=reader-pw mysql --no-defaults --ssl-mode=DISABLED --get-server-public-key -h127.0.0.1 -P$((P+206)) -ureader -N -B -e "SELECT GROUP_CONCAT(id) FROM drill.secret"; }
is "what another account sees of a table with row security" "$(seen)" 1
printf 'DROP TABLE IF EXISTS secret;\nCREATE TABLE secret (id INT PRIMARY KEY, owner VARCHAR(20));\nINSERT INTO secret VALUES (3, "x");\n' >"$DIR/secret.sql"
refused "nadb restore over it" "has row security" n restore "$DIR/secret.sql" --db drill
is "what it sees then" "$(seen) of $(sql drill -e 'SELECT COUNT(*) FROM secret')" "1 of 2"
good "$(sql -e 'SELECT COUNT(*) FROM drill.bulk') bulk rows, $(sql -e 'SELECT SUM(LENGTH(v)) FROM drill.big') bytes of large values"

touch "$DIR/go"
# Moves money and notes it in one transaction; over again if a node dies.
writer() {
  local w=$1 k=0
  while [ -e "$DIR/go" ]; do
    k=$((k + 1))
    port=$((P + 206 + (w + k) % 2)) sql drill < <(
      i=0
      while [ -e "$DIR/go" ] && [ $i -lt 2000 ]; do
        i=$((i + 1)); a=$((RANDOM % ACCOUNTS + 1)); b=$((RANDOM % ACCOUNTS + 1)); m=$((RANDOM % 50 + 1))
        [ $a = $b ] && continue
        echo "START TRANSACTION; UPDATE accounts SET balance = balance - $m WHERE id = $a; UPDATE accounts SET balance = balance + $m WHERE id = $b; INSERT INTO moves (src, dst, amount, ref) VALUES ($a, $b, $m, 'w$w-$k-$i'); COMMIT;"
        [ $((i % 20)) = 0 ] && sleep 0.05
      done) 2>/dev/null
    sleep 0.1
  done
}
# The accounts and the notes must agree: only one moment does.
sums() {
  is "the total of all accounts" "$(sql drill -e 'SELECT SUM(balance) FROM accounts')" "$((ACCOUNTS * 1000)).00"
  is "accounts that disagree with their moves" "$(sql drill -e 'SELECT COUNT(*) FROM accounts a WHERE balance <> 1000 - COALESCE((SELECT SUM(amount) FROM moves WHERE src = a.id), 0) + COALESCE((SELECT SUM(amount) FROM moves WHERE dst = a.id), 0)')" 0
}
for w in 1 2 3; do writer $w & writers="$writers $!"; done
sleep 2

step "a backup while three clients write"
m0=$(sql -e 'SELECT COUNT(*) FROM drill.moves')
mkdir -p "$DIR/backups"
n backup --to "$DIR/backups" || bad "backup"
m1=$(sql -e 'SELECT COUNT(*) FROM drill.moves')
A=$(ls "$DIR"/backups/*.backup)
[ "$m1" -gt "$m0" ] && good "$((m1 - m0)) transactions were written meanwhile" || bad "nothing was written meanwhile"
is "its file mode" "$(stat -c %a "$A")" 600
n backup verify "$A" >"$DIR/out/a.txt" && good "whole" || bad "verify"
inA=$(awk '$1=="drill.moves"{print $2}' "$DIR/out/a.txt")
{ [ "$inA" -ge "$m0" ] && [ "$inA" -le "$m1" ]; } && good "it holds $inA moves, between $m0 and $m1" || bad "it holds $inA moves, not between $m0 and $m1"

# Holds a backup still once it has begun, kills a node, lets it go on.
interrupted() { # file, node to kill, more options
  local f=$1 k=$2 b; shift 2
  "$NADB_BIN" backup --to "$f" "$@" >"$DIR/out/b.txt" 2>&1 & b=$!
  for _ in $(seq 500); do [ -s "$(ls "$f".*.part 2>/dev/null | head -1)" ] && break; sleep 0.005; done
  kill -STOP $b 2>/dev/null || bad "the backup was over before the node was killed (make DRILL_MB larger)"
  kill_node "$k"; kill -CONT $b; wait $b
}
step "the Peacekeeper is killed during a backup"
l=$(leader)
interrupted "$DIR/b.backup" "$l" && good "the backup from the other node went on: $(sed -n 2p "$DIR/out/b.txt")" || bad "backup: $(cat "$DIR/out/b.txt")"
n backup verify "$DIR/b.backup" >/dev/null && good "whole" || bad "verify"
leader >/dev/null; cluster start-node "$l"; sleep 2

step "the node that sends the backup is killed"
l=$(leader); f=$((1 - l))
interrupted "$DIR/c.backup" "$f" --node "$f" && bad "a backup without its node" || good "it fails: $(tail -1 "$DIR/out/b.txt" | cut -c1-150)"
is "files it left" "$(ls "$DIR"/c.backup* 2>/dev/null | wc -l)" 0
cluster start-node "$f"; sleep 2

step "damaged copies"
size=$(stat -c %s "$A")
for at in 40 $((size / 2)) $((size - 3)); do
  cp "$A" "$DIR/bad"; old=$(od -An -tu1 -j$at -N1 "$A"); printf "\\x$(printf %x $((old ^ 1)))" | dd of="$DIR/bad" bs=1 seek="$at" conv=notrunc status=none
  refused "byte $at of $size changed" "damaged" n backup verify "$DIR/bad"
done
head -c $((size - 1)) "$A" >"$DIR/bad"; refused "the last byte missing" "cut short\|damaged" n backup verify "$DIR/bad"
head -c $((size / 3)) "$A" >"$DIR/bad"; refused "two thirds missing" "cut short\|damaged" n backup verify "$DIR/bad"
refused "a restore into a cluster that holds data" "not empty" n backup restore "$A"

step "writers stop; what is there, by SQL"
stop_writers
sums
TABLES="accounts moves kinds big bulk totals rich secret"
prints() { for t in $TABLES; do echo "$t $(sql drill -e "SELECT COUNT(*) FROM $t") $(sql drill -e "SELECT * FROM $t ORDER BY 1" | md5sum | cut -c1-32) $(sql drill -e "SHOW CREATE TABLE $t" | md5sum | cut -c1-32)"; done; sql -e "SHOW GRANTS"; }
prints >"$DIR/out/before.txt"; cat "$DIR/out/before.txt" | sed 's/^/   /'
C=$DIR/quiet.backup
n backup --to "$C" || bad "backup"
n backup verify "$C" >"$DIR/out/c.txt" || bad "verify"

step "everything is wiped; the backup made during the writes comes back"
wipe
refused "a restore of a damaged file" "damaged\|cut short" n backup restore "$DIR/bad"
is "tables after that" "$(sql -e "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'drill'")" 0
n backup restore "$A" || bad "restore"
as_drill
is "its moves" "$(sql -e 'SELECT COUNT(*) FROM drill.moves')" "$inA"
sums

step "wiped again; a restore is killed half-way"
wipe
"$NADB_BIN" backup restore "$C" >"$DIR/out/r.txt" 2>&1 & r=$!
for _ in $(seq 500); do n sql "SELECT 1" | grep -q unfinished && break; sleep 0.01; done
kill -9 $r; wait $r 2>/dev/null
refused "a query" "unfinished restore" sql -e "SELECT COUNT(*) FROM drill.bulk"
refused "another backup" "unfinished restore" n backup restore "$A"
refused "a backup of it" "unfinished restore" n backup --to "$DIR/x.backup"
good "the same command again, and the Peacekeeper is killed during it:"
"$NADB_BIN" backup restore "$C" >"$DIR/out/r.txt" 2>&1 & r=$!
sleep 1; l=$(leader); kill_node "$l"
grep -q "loaded in" "$DIR/out/r.txt" && bad "it was loaded before the node was killed (make DRILL_MB larger)"
sleep 1; cluster start-node "$l"
wait $r || bad "restore"
sed 's/^/   /' "$DIR/out/r.txt"
as_drill
prints >"$DIR/out/after.txt"
diff "$DIR/out/before.txt" "$DIR/out/after.txt" && good "every table and view: the same count, content and definition; the grants" || bad "differences"
is "what the other account sees of the table with row security" "$(seen)" 1
n backup --to "$DIR/d.backup" >/dev/null; n backup verify "$DIR/d.backup" >"$DIR/out/d.txt"
diff <(sed 1,3d "$DIR/out/c.txt") <(sed 1,3d "$DIR/out/d.txt") && good "a backup of the restored cluster holds the same keys, table by table" || bad "keys differ"

step "it goes on"
sums
max=$(sql drill -e "SELECT MAX(id) FROM moves")
sql drill -e "INSERT INTO moves (src, dst, amount, ref) VALUES (1, 2, 1, 'after'); UPDATE accounts SET balance = balance - 1 WHERE id = 1; UPDATE accounts SET balance = balance + 1 WHERE id = 2" || bad "write"
id=$(sql drill -e "SELECT id FROM moves WHERE ref = 'after'")
[ "$id" -gt "$max" ] && good "the counter goes on: $id after $max" || bad "the counter gave $id after $max"
refused "a second 'after'" "Duplicate entry" sql drill -e "INSERT INTO moves (src, dst, amount, ref) VALUES (1, 2, 1, 'after')"
refused "a move from nobody" "foreign key" sql drill -e "INSERT INTO moves (src, dst, amount, ref) VALUES (9999, 2, 1, 'nobody')"
refused "a login without the password" "denied" env MYSQL_PWD=no mysql --no-defaults --ssl-mode=DISABLED -h127.0.0.1 -P$((P+206)) -udrill -e "SELECT 1"
touch "$DIR/go"; writers=; for w in 7 8; do writer $w & writers="$writers $!"; done
sleep 2; l=$(leader); kill_node "$l"; port=$((P + 206 + 1 - l)); export port; sleep 2; stop_writers
new=$(sql -e "SELECT COUNT(*) FROM drill.moves WHERE ref LIKE 'w7-%' OR ref LIKE 'w8-%'")
[ "$new" -gt 0 ] && good "$new more transactions, also after the Peacekeeper was killed" || bad "no more writes"
sums

echo
if [ $fails = 0 ]; then echo "drill passed"; else echo "drill: $fails FAILED"; exit 1; fi
