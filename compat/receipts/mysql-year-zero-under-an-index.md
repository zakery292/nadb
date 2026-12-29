# YEAR 0000 below a number under 1901: MySQL loses it by an index

MySQL finds the row in the table and not in the index.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y YEAR, KEY (y))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 2005), (2, '0000'), (3, 1999)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id, y FROM t WHERE y <= 1900 ORDER BY id` | 2, 0 | (no rows) |
| 4 | A | `SELECT id, y FROM t IGNORE INDEX (y) WHERE y <= 1900 ORDER BY id` | 2, 0 | 2, 0 |
| 5 | A | `SELECT id, y FROM t WHERE y BETWEEN 0 AND 1900 ORDER BY id` | 2, 0 | (no rows) |
| 6 | A | `SELECT id, y FROM t IGNORE INDEX (y) WHERE y BETWEEN 0 AND 1900 ORDER BY id` | 2, 0 | 2, 0 |

We have not found this in MySQL's manual; the proof is the run above.
