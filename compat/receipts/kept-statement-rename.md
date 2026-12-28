# The same after the table was renamed away

As kept-statement-alter, with the old table renamed and a new one in its place.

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
| 8 | B | `RENAME TABLE t TO away` | ok | ok |
| 9 | B | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(16), hit INT)` | ok | ok |
| 10 | B | `INSERT INTO t VALUES (1, '7', 0), (2, '007', 0)` | ok, 2 row(s) | ok, 2 row(s) |
| 11 | A | `execute find ["007"]` | 1 / 2 | 1 / 2 |
| 12 | A | `SELECT id FROM t WHERE v = '007' ORDER BY id` | 2 | 2 |
| 13 | A | `execute mark ["007"]` | ok, 2 row(s) | ok, 2 row(s) |
| 14 | A | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |

We have not found this in MySQL's manual; the proof is the run above.
