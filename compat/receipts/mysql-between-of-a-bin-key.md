# b BETWEEN 'A' AND 'a' on an indexed _bin column: MySQL loses the row 'a'

The manual makes BETWEEN the same as >= AND <=. MySQL finds 'a' that way (step 5) and without the index (step 4), but not with BETWEEN by the index. The same for a CHAR.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 6. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 6 in step 7.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARCHAR(8) COLLATE utf8mb4_bin, c CHAR(4) COLLATE utf8mb4_bin, KEY (b), KEY (c))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'a', 'a'), (2, 'A', 'A'), (3, 'b', 'b'), (4, '', '')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `SELECT id FROM t WHERE b BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 2 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (b) WHERE b BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 1 / 2 |
| 5 | A | `SELECT id FROM t WHERE b >= 'A' AND b <= 'a' ORDER BY id` | 1 / 2 | 1 / 2 |
| 6 | A | `SELECT id FROM t WHERE c BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 2 |
| 7 | A | `SELECT id FROM t IGNORE INDEX (c) WHERE c BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 1 / 2 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/comparison-operators.html#operator_between
