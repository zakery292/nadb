# UPDATE t SET v = IFNULL(i, ?) with '7.9': refused as too long

nadb writes the number with 30 digits after the point and then finds it too long for VARCHAR(9). Found while asking the old entry about COALESCE again, which is gone.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, i INT, v VARCHAR(9))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 5, 'q'), (2, NULL, 'q')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare p: UPDATE t SET v = IFNULL(i, ?)` | ok | ok |
| 4 | A | `execute p ["7.9"]` | ERROR 1406: Data too long for column 'v' at row 1 | ok, 2 row(s) |
| 5 | A | `SELECT v FROM t ORDER BY id` | q / q | 5 / 7.9 |

We have not found this in MySQL's manual; the proof is the run above.
