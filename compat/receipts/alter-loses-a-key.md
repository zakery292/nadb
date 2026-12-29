# DROP COLUMN a, ADD COLUMN a in one ALTER: nadb drops the UNIQUE key too, and then stores a value twice

MySQL leaves the keys of the old column to the new one. nadb drops them without a word: a UNIQUE key no longer holds, and a key over two columns loses one.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5, 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ua (a), KEY kab (b, a))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1), (2, 2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `ALTER TABLE t DROP COLUMN a, ADD COLUMN a INT` | ok | ok |
| 4 | A | `SELECT INDEX_NAME, SEQ_IN_INDEX, COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() ORDER BY 1, 2` | kab, 1, b / PRIMARY, 1, id | kab, 1, b / kab, 2, a / PRIMARY, 1, id / ua, 1, a |
| 5 | A | `INSERT INTO t VALUES (3, 3, 7), (4, 4, 7)` | ok, 2 row(s) | ERROR 1062: Duplicate entry '7' for key 't.ua' |
| 6 | A | `SELECT id, a FROM t ORDER BY id` | 1, null / 2, null / 3, 7 / 4, 7 | 1, null / 2, null |

We have not found this in MySQL's manual; the proof is the run above.
