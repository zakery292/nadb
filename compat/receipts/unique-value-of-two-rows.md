# A value of a unique key that one transaction sees in two rows: MySQL finds one by the index, two without

A reads at REPEATABLE READ, B gives the value 10 up, A takes it for another row. A then sees 10 twice, on both databases (step 8). By the index MySQL shows only one of them. After the COMMIT there is one.

**Claim: they differ: MySQL is wrong.** Steps that differ: 9. MySQL itself gives nadb's answer of step 9 in step 10.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, u INT, UNIQUE (u))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `BEGIN` | ok | ok |
| 5 | A | `SELECT COUNT(*) FROM t` | 3 | 3 |
| 6 | B | `UPDATE t SET u = 11 WHERE id = 1` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `UPDATE t SET u = 10 WHERE id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT id, u FROM t ORDER BY id` | 1, 10 / 2, 10 / 3, 30 | 1, 10 / 2, 10 / 3, 30 |
| 9 | A | `SELECT id, u FROM t WHERE u = 10 ORDER BY id` | 1, 10 / 2, 10 | 1, 10 |
| 10 | A | `SELECT id, u FROM t IGNORE INDEX (u) WHERE u = 10 ORDER BY id` | 1, 10 / 2, 10 | 1, 10 / 2, 10 |
| 11 | A | `COMMIT` | ok | ok |
| 12 | A | `SELECT id, u FROM t ORDER BY id` | 1, 11 / 2, 10 / 3, 30 | 1, 11 / 2, 10 / 3, 30 |

We have not found this in MySQL's manual; the proof is the run above.
