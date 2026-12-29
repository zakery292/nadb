# A DOUBLE made into text: -0 becomes 0, 4.4e-5 is written out

Also stored, where a DOUBLE is set into a text column. The second was in no list: the random comparison met it with another seed.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 5, 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, f DOUBLE, v VARCHAR(40))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, -0.0e0, NULL), (2, 9, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT CONCAT(f) FROM t WHERE id = 1` | 0 | -0 |
| 4 | A | `UPDATE t SET v = f` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT v FROM t ORDER BY id` | 0 / 9 | -0 / 9 |
| 6 | A | `SELECT CONCAT(1e0 / 22500), CONCAT(1e0 / 3)` | 0.000044444444444444447, 0.3333333333333333 | 4.4444444444444447e-5, 0.3333333333333333 |

We have not found this in MySQL's manual; the proof is the run above.
