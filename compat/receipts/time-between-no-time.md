# TIME BETWEEN 'nope' AND '11:00': MySQL finds rows, and none with >= AND <=

The manual makes the two the same.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(30))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '9:30'), (2, '-05:00:00', '10:0'), (3, '100:00:00', 'nope'), (4, '00:00:00', ''), (5, '09:30:00', '09:30:00')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm BETWEEN 'nope' AND '11:00' ORDER BY id` | (no rows) | 1 / 3 / 4 / 5 |
| 4 | A | `SELECT id FROM t WHERE tm >= 'nope' AND tm <= '11:00' ORDER BY id` | (no rows) | (no rows) |
| 5 | A | `SELECT id FROM t WHERE tm BETWEEN s AND '11:00' ORDER BY id` | 4 / 5 | 1 / 3 / 4 / 5 |
| 6 | A | `SELECT id FROM t WHERE tm >= s AND tm <= '11:00' ORDER BY id` | 4 / 5 | 4 / 5 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/comparison-operators.html#operator_between
