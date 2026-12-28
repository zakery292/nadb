# A prepared statement keeps the type its value had, also after ALTER TABLE

Prepared against an INT column, `v = ?` with the text 007 goes on comparing as a number when the column has become text: it finds and CHANGES the row with 7 as well as the one with 007. The same text sent as a plain statement finds only 007. A reviewer reported this as silent corruption by nadb.

**Claim: nadb and MySQL answer the same.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-28T23:10Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v INT, hit INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7, 0), (2, 8, 0)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare find: SELECT id FROM t WHERE v = ? ORDER BY id` | ok | ok |
| 4 | A | `prepare mark: UPDATE t SET hit = hit + 1 WHERE v = ?` | ok | ok |
| 5 | A | `execute find ["007"]` | 1 | 1 |
| 6 | A | `execute mark ["007"]` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | B | `UPDATE t SET hit = 0` | ok, 2 row(s) | ok, 2 row(s) |
| 8 | B | `ALTER TABLE t MODIFY v VARCHAR(16)` | ok, 2 row(s) | ok, 2 row(s) |
| 9 | B | `UPDATE t SET v = '007' WHERE id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `execute find ["007"]` | 1 / 2 | 1 / 2 |
| 11 | A | `SELECT id FROM t WHERE v = '007' ORDER BY id` | 2 | 2 |
| 12 | A | `execute mark ["007"]` | ok, 2 row(s) | ok, 2 row(s) |
| 13 | A | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |

We have not found this in MySQL's manual; the proof is the run above.
