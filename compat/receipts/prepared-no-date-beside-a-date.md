# After a change of its table a prepared comparison of a date with a text that is no date: MySQL takes it as smaller than every date, nadb as NULL

In MySQL `d <> ?` and `d > ?` given b-7 then find every row that has a date, and a DELETE deletes them (sql_mode without STRICT_TRANS_TABLES). In nadb they find none.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 6.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SET sql_mode = ''` | ok | ok |
| 4 | A | `prepare find: SELECT id, d > ? x, d = ? y FROM t ORDER BY id` | ok | ok |
| 5 | B | `ALTER TABLE t ADD COLUMN z INT` | ok | ok |
| 6 | A | `execute find ["b-7","b-7"]` | 1, null, null / 2, null, null | 1, 1, 0 / 2, null, null |

We have not found this in MySQL's manual; the proof is the run above.
