# TIME IN (SELECT text): nadb finds, and deletes, rows that are not equal

MySQL compares a TIME and a text column as texts, and so does nadb with = in a join (step 5): '10:00:00' is not '10:0'. With IN and a subquery nadb compares them as times.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 6, 7, 8.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 2 | A | `CREATE TABLE u (s VARCHAR(30))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '10:00:00'), (2, '09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `INSERT INTO u VALUES ('10:0'), ('09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT t.id FROM t JOIN u ON t.tm = u.s` | 2 | 2 |
| 6 | A | `SELECT id FROM t WHERE tm IN (SELECT s FROM u) ORDER BY id` | 1 / 2 | 2 |
| 7 | A | `DELETE FROM t WHERE tm IN (SELECT s FROM u)` | ok, 2 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT id FROM t` | (no rows) | 1 |

We have not found this in MySQL's manual; the proof is the run above.
