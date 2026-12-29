# A key on the first characters of a text: in a range MySQL misses a row that belongs to it, nadb finds it

In MySQL's default collation 'ß' = 'ss'. A key of the first character holds 'ß' whole but only the 's' of 'ss', and MySQL looks for the cut value: by the key it misses the row, without the key (IGNORE INDEX) it finds it. The same with < and BETWEEN, and in UPDATE and DELETE. With = nadb misses the row as well: see prefix-key-and-no-weight.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T02:58Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12), KEY v (v(1))) DEFAULT CHARSET utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `INSERT INTO t (id, v) VALUES (1, 'ß'), (2, 'ss'), (3, 'a')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT 'ß' <= 'ss' COLLATE utf8mb4_0900_ai_ci` | 1 | 1 |
| 4 | A | `SELECT id FROM t FORCE INDEX (v) WHERE v <= 'ss' ORDER BY id` | 1 / 2 / 3 | 2 / 3 |
| 5 | A | `SELECT id FROM t IGNORE INDEX (v) WHERE v <= 'ss' ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |

MySQL's manual: https://bugs.mysql.com/bug.php?id=20447 (the same with latin1_german2_ci, verified in 2006 and still open)
