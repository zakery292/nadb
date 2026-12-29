# A text column and a DATE bound in a kept range

The parameter stands beside a text and a date. A text value can denote a day even when its spelling would sort after the upper bound. Check which rows survive a DELETE as well as which ones the comparison selects.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from 9fe9c59, 2026-12-29T15:07Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20), d DATE)` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1,'2024-2-3','2024-02-10'),(2,'20240211','2024-02-10'),(3,NULL,'2024-02-10')` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `SELECT id FROM t WHERE '2024-02-10' BETWEEN s AND d ORDER BY id` | 1 | 1 |
| 5 | A | `prepare remove: DELETE FROM t WHERE NOT (? BETWEEN s AND d)` | ok | ok |
| 6 | A | `execute remove ["2024-02-10"]` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT id FROM t ORDER BY id` | 1 / 3 | 1 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
