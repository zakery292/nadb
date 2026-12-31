#!/bin/bash
# The way out of nadb (docs/11-backup.md): mysqldump of a running scratch
# cluster, taken while a client writes, loads into nadb and into MySQL with the
# same rows. Seconds. With triggers. Needs mysql and mysqldump.
#   scripts/dump-drill.sh
# NADB_BIN, DRILL_PORT (default 17100): as backup-drill.sh.
# MYSQL_AT="-h127.0.0.1 -P3306 -uroot" and MYSQL_DB: also load into that empty
# database of a real MySQL (its password in MYSQL_AT_PWD). A few MB.
set -u
here=$(cd "$(dirname "$0")" && pwd)
export NADB_BIN=${NADB_BIN:-$here/../target/release/nadb}
P=${DRILL_PORT:-17100}; DIR=$(mktemp -d /tmp/nadb-dump.XXXXXX)
export NADB_DATA=$DIR/data NADB_CLUSTER="0=D@127.0.0.1:$P:$((P+100)),1=D@127.0.0.1:$((P+1)):$((P+101)),2=W@127.0.0.1:$((P+2)):$((P+102))"
export NADB_ARGS_0="--mysql 127.0.0.1:$((P+206))" NADB_ARGS_1=
trap '"$here/local-cluster.sh" stop >/dev/null; rm -rf "$DIR"' EXIT
at="--no-defaults --ssl-mode=DISABLED --default-character-set=utf8mb4 -h127.0.0.1 -P$((P+206)) -uroot"
nadb() { MYSQL_PWD= mysql $at -N -B "$@"; }
# shellcheck disable=SC2086
real() { MYSQL_PWD=${MYSQL_AT_PWD:-} mysql --no-defaults --default-character-set=utf8mb4 $MYSQL_AT -N -B "$@"; }
fails=0
is() { if [ -n "$2" ] && [ "$2" = "$3" ]; then echo "   ok: $1"; else echo "   FAILED: $1:"; diff <(echo "$2") <(echo "$3") | head -8; fails=$((fails + 1)); fi; }

"$here/local-cluster.sh" start >/dev/null || exit 1
for _ in $(seq 100); do nadb -e "SELECT 1" >/dev/null 2>&1 && break; sleep 0.1; done
nadb <<'SQL' || exit 1
CREATE DATABASE IF NOT EXISTS out1; USE out1;
CREATE TABLE accounts (id INT PRIMARY KEY, balance DECIMAL(12,2) NOT NULL, CHECK (balance > -1000000));
CREATE TABLE moves (id BIGINT AUTO_INCREMENT PRIMARY KEY, src INT NOT NULL, dst INT NOT NULL, amount DECIMAL(12,2) NOT NULL, at TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), KEY (src), KEY (dst), CONSTRAINT f1 FOREIGN KEY (src) REFERENCES accounts (id), CONSTRAINT f2 FOREIGN KEY (dst) REFERENCES accounts (id));
CREATE TABLE kinds (id INT UNSIGNED AUTO_INCREMENT PRIMARY KEY, t TINYINT, b BIGINT UNSIGNED, de DECIMAL(65,10), f FLOAT, d DOUBLE, s VARCHAR(100), c CHAR(5) COLLATE utf8mb4_bin, bi VARBINARY(20), x BLOB, j JSON, e ENUM('a','b c'), st SET('x','y'), da DATE, ti TIME(2), dt DATETIME(6), ts TIMESTAMP NULL, y YEAR, b1 BIT(1), b5 BIT(5) DEFAULT b'101', b64 BIT(64), vd VARBINARY(4) DEFAULT x'00FF', g INT GENERATED ALWAYS AS (t * 2) STORED, KEY (s(10)), UNIQUE KEY (bi)) COMMENT='all ''kinds''';
INSERT INTO kinds (t, b, de, f, d, s, c, bi, x, j, e, st, da, ti, dt, ts, y, b1, b5, b64) VALUES
 (-5, 18446744073709551615, '-1234567890123456789012345678901234567890123456789012345.0123456789', 1.5, 1e-300, 'it''s; -- "q" \\ \n žluťoučký 🐎', 'Ab', x'00FF0A275C1A22', x'0001', '{"a": [1, null, "ž"], "b": 1.0}', 'b c', 'x,y', '2024-02-29', '-100:00:00.25', '9999-12-31 23:59:59.999999', '2026-12-27 01:02:03', 1999, b'1', b'10101', b'1000000000000000000000000000000000000000000000000000000000000001'),
 (0, 0, 0, 0.1, 0.1, '', '', '', '', '[]', 'a', '', '1000-01-01', '00:00:00', '2000-01-01 00:00:00', NULL, 2155, b'0', 0, x'3231'),
 (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
CREATE TABLE audit (n BIGINT AUTO_INCREMENT PRIMARY KEY, move BIGINT, what VARCHAR(40), KEY (move));
DELIMITER $$
CREATE TRIGGER a_move AFTER INSERT ON moves FOR EACH ROW BEGIN /* first; */ IF NEW.amount > 0 THEN INSERT INTO audit (move, what) VALUES (NEW.id, 'it''s; in'); END IF; END$$
CREATE TRIGGER a_mark AFTER INSERT ON moves FOR EACH ROW BEGIN UPDATE audit SET what = CONCAT(what, '!') WHERE move = NEW.id; END$$
DELIMITER ;
CREATE TRIGGER low BEFORE UPDATE ON kinds FOR EACH ROW SET NEW.s = LOWER(NEW.s);
CREATE TRIGGER kept BEFORE DELETE ON kinds FOR EACH ROW SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'kinds stay';
CREATE TRIGGER up BEFORE UPDATE ON kinds FOR EACH ROW PRECEDES low SET NEW.s = CONCAT(NEW.s, 'X');
SET sql_mode='ANSI';
CREATE TRIGGER joined BEFORE UPDATE ON "kinds" FOR EACH ROW FOLLOWS "low" SET NEW."s" = NEW."s"||'y'||"NEW"."s";
SET sql_mode=DEFAULT;
CREATE VIEW totals AS SELECT src AS id, SUM(amount) AS sent, COUNT(*) AS n FROM moves GROUP BY src;
SQL
{ echo -n "INSERT INTO accounts VALUES (1,1000)"; for i in $(seq 2 50); do echo -n ",($i,1000)"; done; echo ";"; } | nadb out1
echo "INSERT INTO kinds (x) VALUES (x'$(head -c 60000 /dev/urandom | od -An -v -tx1 | tr -d ' \n')')" | nadb out1
touch "$DIR/go"
while [ -e "$DIR/go" ]; do a=$((RANDOM % 50 + 1)); b=$((RANDOM % 50 + 1)); [ $a = $b ] && continue
  echo "START TRANSACTION; UPDATE accounts SET balance = balance - 3 WHERE id = $a; UPDATE accounts SET balance = balance + 3 WHERE id = $b; INSERT INTO moves (src, dst, amount) VALUES ($a, $b, 3); COMMIT;"
done | nadb out1 --force 2>/dev/null & w=$! # (--force: a conflict is only that transaction)
sleep 2

# (One for each move, by the trigger, and none by loading the dump.)
audited="SELECT COUNT(*) FROM moves m WHERE (SELECT GROUP_CONCAT(what) FROM audit WHERE move = m.id) = 'it''s; in!'; SELECT COUNT(*) FROM audit"
triggers="SELECT TRIGGER_NAME, EVENT_MANIPULATION, EVENT_OBJECT_TABLE, ACTION_TIMING, ACTION_ORDER, SQL_MODE, DEFINER FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() ORDER BY 1; SHOW CREATE TRIGGER a_mark; SHOW CREATE TRIGGER a_move; SHOW CREATE TRIGGER low; SHOW CREATE TRIGGER kept; SHOW CREATE TRIGGER up; SHOW CREATE TRIGGER joined"
# (Without the time they were made.)
triggers() { $1 "$2" -e "$triggers" | sed -E 's/\t[0-9]{4}-[0-9-]+ [0-9:.]+$//'; }
# (Accounts are dumped before moves: only one moment for both agrees.)
sums="SELECT SUM(balance) FROM accounts; SELECT COUNT(*) FROM accounts a WHERE balance <> 1000 - COALESCE((SELECT SUM(amount) FROM moves WHERE src = a.id), 0) + COALESCE((SELECT SUM(amount) FROM moves WHERE dst = a.id), 0)"
prints() { # command, database
  local t; for t in accounts moves kinds audit totals; do echo "$t $($1 "$2" -e "SELECT COUNT(*) FROM $t") $($1 "$2" -e "SET time_zone = '+00:00'; SELECT * FROM $t ORDER BY 1" | md5sum)"; done
}
for how in "--single-transaction" "--single-transaction --hex-blob --routines --triggers --events"; do
  echo "== mysqldump $how, while a client writes"
  m0=$(nadb -e "SELECT COUNT(*) FROM out1.moves")
  MYSQL_PWD= mysqldump $at $how out1 >"$DIR/dump.sql" || { echo "   FAILED: mysqldump"; fails=$((fails + 1)); }
  m1=$(nadb -e "SELECT COUNT(*) FROM out1.moves")
  echo "   $((m1 - m0)) transactions were written meanwhile"
  nadb -e "DROP DATABASE IF EXISTS back; CREATE DATABASE back"; nadb back <"$DIR/dump.sql" || fails=$((fails + 1))
  is "loaded into nadb: accounts and moves are of one moment" "$(nadb back -e "$sums")" $'50000.00\n0'
  is "the rows of kinds are the same" "$(nadb back -e "SELECT * FROM kinds" | md5sum)" "$(nadb out1 -e "SELECT * FROM kinds" | md5sum)"
  is "its triggers are the same, in their order" "$(triggers nadb back)" "$(triggers nadb out1)"
  is "and ran for none of the rows of the dump" "$(nadb back -e "$audited")" "$(nadb back -e "SELECT COUNT(*) FROM moves; SELECT COUNT(*) FROM moves")"
  nadb -e "DROP DATABASE IF EXISTS back2; CREATE DATABASE back2"
  "$NADB_BIN" restore "$DIR/dump.sql" --db back2 >"$DIR/r.txt" 2>&1 || { echo "   FAILED: nadb restore"; grep -i "error\|trigger" "$DIR/r.txt" | head -8; fails=$((fails + 1)); }
  is "nadb restore: the same rows, triggers and audit" "$(prints nadb back2; triggers nadb back2; nadb back2 -e "$audited")" "$(prints nadb back; triggers nadb back; nadb back -e "$audited")"
  nadb back2 -e "INSERT INTO moves (id, src, dst, amount) VALUES (99999999, 1, 2, 3)"
  is "and they run there" "$(nadb back2 -e "SELECT what FROM audit WHERE move = 99999999")" "it's; in!"
  nadb back2 -e "INSERT INTO kinds (id, s) VALUES (99, 'A'); UPDATE kinds SET t = 1 WHERE id = 99"
  is "also one written in ANSI" "$(nadb back2 -e "SELECT s FROM kinds WHERE id = 99; SELECT ACTION_STATEMENT FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = 'back2' AND TRIGGER_NAME = 'joined'")" $'axyax\nSET NEW."s" = NEW."s"||\'y\'||"NEW"."s"'
  is "also a refusal" "$(nadb back2 -e "DELETE FROM kinds" 2>&1)" "ERROR 1644 (45000) at line 1: kinds stay"
  if [ -n "${MYSQL_AT:-}" ]; then
    real -e "DROP DATABASE IF EXISTS $MYSQL_DB; CREATE DATABASE $MYSQL_DB"
    real "$MYSQL_DB" <"$DIR/dump.sql" || fails=$((fails + 1))
    is "MySQL holds the same: count and content of every table and view" "$(prints real "$MYSQL_DB")" "$(prints nadb back)"
    is "and the same triggers" "$(triggers real "$MYSQL_DB")" "$(triggers nadb back)"
  fi
done
rm "$DIR/go"; wait $w
echo "== mysqldump --databases out1 back"
MYSQL_PWD= mysqldump $at --databases out1 back --single-transaction >"$DIR/all.sql" || fails=$((fails + 1))
is "both are in it, with every table" "$(grep -c '^CREATE DATABASE\|^CREATE TABLE' "$DIR/all.sql")" 10
# A versioned trigger body survives a round trip to nadb. MySQL itself
# refuses a nested executable comment inside mysqldump's /*!50003 */.
echo "== version guards in a trigger"
nadb <<'SQL' || exit 1
CREATE DATABASE guards; USE guards;
CREATE TABLE t (id INT PRIMARY KEY, a INT);
DELIMITER $$
CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a = NEW.a /*!90704 + 1 */ /*!90705 + 10 */; END$$
DELIMITER ;
SQL
MYSQL_PWD= mysqldump $at --single-transaction guards >"$DIR/guards.sql" || exit 1
is "mysqldump kept both guards" "$(grep -Fc 'NEW.a /*!90704 + 1 */ /*!90705 + 10 */' "$DIR/guards.sql")" 1
nadb -e 'CREATE DATABASE guarded'
"$NADB_BIN" restore "$DIR/guards.sql" --db guarded || exit 1
is "only the current guard runs after restore" "$(nadb guarded -e "INSERT INTO t VALUES (1,0); SELECT a FROM t")" 1
if [ $fails = 0 ]; then echo "dump drill passed"; else echo "dump drill: $fails FAILED"; exit 1; fi
