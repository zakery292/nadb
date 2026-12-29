# INSERT IGNORE of a duplicate leaves LAST_INSERT_ID() as it was

nadb gave the id it had made for the row that was left out. A program that then uses it writes to a row that is not there. Of several rows the id is that of the first one that went in.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit f2c3a63, 2026-12-29T01:59Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE)` | ok | ok |
| 2 | A | `INSERT INTO t (k) VALUES (1)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 3 | A | `INSERT IGNORE INTO t (k) VALUES (1)` | ok | ok |
| 4 | A | `SELECT LAST_INSERT_ID()` | 1 | 1 |
| 5 | A | `INSERT IGNORE INTO t (k) VALUES (1), (2), (3), (1)` | ok, 2 row(s), insert id 3 | ok, 2 row(s), insert id 3 |
| 6 | A | `SELECT LAST_INSERT_ID()` | 3 | 3 |
| 7 | A | `START TRANSACTION` | ok | ok |
| 8 | A | `INSERT INTO t (k) VALUES (4)` | ok, 1 row(s), insert id 7 | ok, 1 row(s), insert id 7 |
| 9 | A | `ROLLBACK` | ok | ok |
| 10 | A | `SELECT LAST_INSERT_ID()` | 7 | 7 |
| 11 | A | `INSERT IGNORE INTO t (k) VALUES (1)` | ok | ok |
| 12 | A | `SELECT LAST_INSERT_ID()` | 7 | 7 |
| 13 | A | `SELECT * FROM t ORDER BY id` | 1, 1 / 3, 2 / 4, 3 | 1, 1 / 3, 2 / 4, 3 |

We have not found this in MySQL's manual; the proof is the run above.
