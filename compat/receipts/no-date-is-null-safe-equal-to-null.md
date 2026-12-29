# `d <=> ?` with a text that is no date finds the rows without a date

nadb takes the text as NULL, and NULL <=> NULL is true. A DELETE deletes those rows where sql_mode is not strict; strict, both refuse it. MySQL finds none.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5, 6.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SET sql_mode = ''` | ok | ok |
| 4 | A | `prepare del: DELETE FROM t WHERE d <=> ?` | ok | ok |
| 5 | A | `execute del ["b-7"]` | ok, 1 row(s) | ok |
| 6 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 / 2 |

We have not found this in MySQL's manual; the proof is the run above.
