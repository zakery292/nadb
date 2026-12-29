# MIN(v) by an index with v IS NULL OR ...: MySQL gives NULL for groups that have values

MIN skips NULL. MIN(v + 0) over the same rows, and MIN(v) without the index (step 6), give the least value in MySQL too.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, v INT, KEY (g, v))` | ok | ok |
| 2 | A | `INSERT INTO t WITH RECURSIVE n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n WHERE i < 400) SELECT i, i % 4, IF(i % 13 = 0, NULL, i % 50) FROM n` | ok, 400 row(s) | ok, 400 row(s) |
| 3 | A | `ANALYZE TABLE t` | nadb_receipt.t, analyze, status, OK | nadb_receipt.t, analyze, status, OK |
| 4 | A | `SELECT g, MIN(v) FROM t WHERE v IS NULL OR v <> 87 GROUP BY g ORDER BY g` | 0, 0 / 1, 1 / 2, 0 / 3, 1 | 0, null / 1, null / 2, null / 3, null |
| 5 | A | `SELECT g, MIN(v + 0) FROM t WHERE v IS NULL OR v <> 87 GROUP BY g ORDER BY g` | 0, 0 / 1, 1 / 2, 0 / 3, 1 | 0, 0 / 1, 1 / 2, 0 / 3, 1 |
| 6 | A | `SELECT g, MIN(v) FROM t IGNORE INDEX (g) WHERE v IS NULL OR v <> 87 GROUP BY g ORDER BY g` | 0, 0 / 1, 1 / 2, 0 / 3, 1 | 0, 0 / 1, 1 / 2, 0 / 3, 1 |

We have not found this in MySQL's manual; the proof is the run above.
