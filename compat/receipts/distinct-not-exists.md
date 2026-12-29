# SELECT DISTINCT by an index with NOT EXISTS: MySQL loses the row

By the index MySQL looks at one row of each group and drops the group when NOT EXISTS is false for that row. Without the index, and without DISTINCT (step 8), the row is there.

**Claim: they differ: MySQL is wrong.** Steps that differ: 6. MySQL itself gives nadb's answer of step 6 in step 7.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, KEY (y, x))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, NULL, 3), (2, NULL, 3), (3, NULL, 3)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `CREATE TABLE u (id INT PRIMARY KEY)` | ok | ok |
| 4 | A | `INSERT INTO u VALUES (1), (2), (3)` | ok, 3 row(s) | ok, 3 row(s) |
| 5 | A | `ANALYZE TABLE t, u` | nadb_receipt.t, analyze, status, OK / nadb_receipt.u, analyze, status, OK | nadb_receipt.t, analyze, status, OK / nadb_receipt.u, analyze, status, OK |
| 6 | A | `SELECT DISTINCT q.y, q.x FROM t q WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.id > q.id)` | 3, null | (no rows) |
| 7 | A | `SELECT DISTINCT q.y, q.x FROM t q IGNORE INDEX (y) WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.id > q.id)` | 3, null | 3, null |
| 8 | A | `SELECT q.y, q.x FROM t q WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.id > q.id)` | 3, null | 3, null |

We have not found this in MySQL's manual; the proof is the run above.
