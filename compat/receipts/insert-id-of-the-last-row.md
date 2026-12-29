# The packet of an INSERT may carry the id of a row that was not inserted

When no id was made, the packet carries the id of the last row in the statement, if any row was inserted: also when IGNORE left just that one out. INSERT ... SELECT ... ON DUPLICATE KEY UPDATE never carries it, only an id that was made.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit b3c10b4, 2026-12-29T00:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1), (2, 2, 1)` | ok, 2 row(s), insert id 2 | ok, 2 row(s), insert id 2 |
| 3 | A | `SELECT LAST_INSERT_ID()` | 0 | 0 |
| 4 | A | `INSERT IGNORE INTO t VALUES (7, 7, 1), (9, 1, 1)` | ok, 1 row(s), insert id 9 | ok, 1 row(s), insert id 9 |
| 5 | A | `INSERT IGNORE INTO t VALUES (9, 1, 1)` | ok | ok |
| 6 | A | `INSERT INTO t (k, v) SELECT 1, 5 ON DUPLICATE KEY UPDATE v = 5` | ok, 2 row(s) | ok, 2 row(s) |
| 7 | A | `INSERT INTO t (k, v) SELECT 1, 5 ON DUPLICATE KEY UPDATE id = 50` | ok, 2 row(s) | ok, 2 row(s) |
| 8 | A | `INSERT INTO t (k, v) VALUES (1, 5) ON DUPLICATE KEY UPDATE id = 60` | ok, 2 row(s), insert id 60 | ok, 2 row(s), insert id 60 |
| 9 | A | `SELECT LAST_INSERT_ID()` | 0 | 0 |
| 10 | A | `SELECT * FROM t ORDER BY id` | 2, 2, 1 / 7, 7, 1 / 60, 1, 5 | 2, 2, 1 / 7, 7, 1 / 60, 1, 5 |

We have not found this in MySQL's manual; the proof is the run above.
