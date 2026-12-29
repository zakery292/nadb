# A date text and a DECIMAL in a prepared IF comparison

The DECIMAL branch calls for a numeric comparison. Both spellings of the day start with 2024 and the first row matches in permissive mode.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from 9fe9c59, 2026-12-29T15:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, n DECIMAL(8,2))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, 1, 7.5), (2, 2, 7.5)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `prepare find: SELECT id FROM t WHERE IF(g = 1, ?, n) = '2024-05-06' ORDER BY id` | ok | ok |
| 5 | A | `execute find ["2024-5-6"]` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
