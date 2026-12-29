# A kept DELETE with NULLIF of a TIME after ALTER

Give the same statement a number outside the TIME range then a timestamp. Repeat the pair after ALTER. Rolling each DELETE back lets us see how the comparison changed on the same rows.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from 9fe9c59, 2026-12-29T15:07Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1,'00:05:00'),(2,'10:00:00'),(3,NULL)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `prepare remove: DELETE FROM t WHERE NULLIF(tm, ?) IS NULL` | ok | ok |
| 5 | A | `BEGIN` | ok | ok |
| 6 | A | `execute remove [8400000]` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 | 1 / 2 |
| 8 | A | `ROLLBACK` | ok | ok |
| 9 | A | `BEGIN` | ok | ok |
| 10 | A | `execute remove ["2024-01-01 10:00:00"]` | ok, 2 row(s) | ok, 2 row(s) |
| 11 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 |
| 12 | A | `ROLLBACK` | ok | ok |
| 13 | A | `ALTER TABLE t ADD COLUMN z INT` | ok | ok |
| 14 | A | `BEGIN` | ok | ok |
| 15 | A | `execute remove [8400000]` | ok, 1 row(s) | ok, 1 row(s) |
| 16 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 | 1 / 2 |
| 17 | A | `ROLLBACK` | ok | ok |
| 18 | A | `BEGIN` | ok | ok |
| 19 | A | `execute remove ["2024-01-01 10:00:00"]` | ok, 1 row(s) | ok, 1 row(s) |
| 20 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 | 1 / 2 |
| 21 | A | `ROLLBACK` | ok | ok |

We have not found this in MySQL's manual; the proof is the run above.
