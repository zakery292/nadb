# ON DUPLICATE KEY UPDATE: the insert id of the packet and LAST_INSERT_ID() are two things

A row that updates another one was given an id, and gives it back. LAST_INSERT_ID() does not change for it. The packet (what drivers call insertId) carries the id of the row it changed, and 0 if nothing changed. In a statement of several rows the id goes to the next row that is inserted: that one is then in both.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit f2c3a63, 2026-12-29T01:59Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t (k, v) VALUES (1, 1)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 3 | A | `INSERT INTO t (k, v) VALUES (2, 1)` | ok, 1 row(s), insert id 2 | ok, 1 row(s), insert id 2 |
| 4 | A | `INSERT INTO t (k, v) VALUES (1, 1) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `SELECT LAST_INSERT_ID()` | 2 | 2 |
| 6 | A | `INSERT INTO t (k, v) VALUES (1, 2) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 2 row(s), insert id 1 | ok, 2 row(s), insert id 1 |
| 7 | A | `SELECT LAST_INSERT_ID()` | 2 | 2 |
| 8 | A | `INSERT INTO t (k, v) VALUES (1, 3), (3, 1), (4, 1) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 4 row(s), insert id 5 | ok, 4 row(s), insert id 5 |
| 9 | A | `SELECT LAST_INSERT_ID()` | 5 | 5 |
| 10 | A | `INSERT INTO t (k, v) VALUES (5, 1), (1, 4) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 3 row(s), insert id 8 | ok, 3 row(s), insert id 8 |
| 11 | A | `SELECT LAST_INSERT_ID()` | 8 | 8 |
| 12 | A | `INSERT INTO t (k, v) VALUES (1, 4) ON DUPLICATE KEY UPDATE id = LAST_INSERT_ID(id)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 13 | A | `SELECT LAST_INSERT_ID()` | 1 | 1 |
| 14 | A | `SELECT * FROM t ORDER BY id` | 1, 1, 4 / 2, 2, 1 / 5, 3, 1 / 6, 4, 1 / 8, 5, 1 | 1, 1, 4 / 2, 2, 1 / 5, 3, 1 / 6, 4, 1 / 8, 5, 1 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/insert-on-duplicate.html, https://dev.mysql.com/doc/refman/8.0/en/information-functions.html#function_last-insert-id
