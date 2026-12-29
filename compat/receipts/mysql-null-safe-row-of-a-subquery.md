# (NULL, 2) <=> (SELECT x, z ...): MySQL says 0 for two equal rows

Taken apart (step 4) and against the columns themselves (step 5) MySQL says 1.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (x INT, z INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (NULL, 2)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT (NULL, 2) <=> (SELECT x, z FROM t)` | 1 | 0 |
| 4 | A | `SELECT NULL <=> (SELECT x FROM t) AND 2 <=> (SELECT z FROM t)` | 1 | 1 |
| 5 | A | `SELECT (NULL, 2) <=> (x, z) FROM t` | 1 | 1 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/comparison-operators.html#operator_equal-to ("(a, b) <=> (x, y)" is "(a <=> x) AND (b <=> y)")
