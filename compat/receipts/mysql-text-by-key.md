# LIKE '9%' by an index: MySQL misses a text that ends in a tab

With the index MySQL does not find 9 and a tab; without it, it does.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y VARCHAR(12) COLLATE utf8mb4_bin, KEY (y))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '9\t'), (2, '9'), (3, '9 '), (4, '8'), (5, '7'), (6, '9a')` | ok, 6 row(s) | ok, 6 row(s) |
| 3 | A | `SELECT id FROM t WHERE y LIKE '9%' ORDER BY id` | 1 / 2 / 3 / 6 | 2 / 3 / 6 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (y) WHERE y LIKE '9%' ORDER BY id` | 1 / 2 / 3 / 6 | 1 / 2 / 3 / 6 |

We have not found this in MySQL's manual; the proof is the run above.
