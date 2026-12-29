# MIN(x) OVER (ORDER BY x ... ROWS): MySQL gives NULL where there are values

Aggregates skip NULL. MIN(x + 0) over the same rows is right in MySQL too.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 3), (2, NULL), (3, 1)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id, x, MIN(x) OVER (ORDER BY x, id ROWS UNBOUNDED PRECEDING) v FROM t ORDER BY id` | 1, 3, 1 / 2, null, null / 3, 1, 1 | 1, 3, null / 2, null, null / 3, 1, null |
| 4 | A | `SELECT id, x, MIN(x + 0) OVER (ORDER BY x, id ROWS UNBOUNDED PRECEDING) v FROM t ORDER BY id` | 1, 3, 1 / 2, null, null / 3, 1, 1 | 1, 3, 1 / 2, null, null / 3, 1, 1 |

We have not found this in MySQL's manual; the proof is the run above.
