# LIKE and BETWEEN with a latin1 variable that holds an é: MySQL finds nothing by an index

Without the index it finds both rows, as with = (step 8).

**Claim: they differ: MySQL is wrong.** Steps that differ: 4, 6. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(9), KEY (a))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'é'), (2, 'a'), (3, 'É')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SET @e = CONVERT('é' USING latin1)` | ok | ok |
| 4 | A | `SELECT id FROM t WHERE a LIKE @e ORDER BY id` | 1 / 3 | (no rows) |
| 5 | A | `SELECT id FROM t IGNORE INDEX (a) WHERE a LIKE @e ORDER BY id` | 1 / 3 | 1 / 3 |
| 6 | A | `SELECT id FROM t WHERE a BETWEEN @e AND @e ORDER BY id` | 1 / 3 | (no rows) |
| 7 | A | `SELECT id FROM t IGNORE INDEX (a) WHERE a BETWEEN @e AND @e ORDER BY id` | 1 / 3 | 1 / 3 |
| 8 | A | `SELECT id FROM t WHERE a = @e ORDER BY id` | 1 / 3 | 1 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
