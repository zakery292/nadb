# v = ? given a number, then a date, then a text: nadb compares the date and the text as numbers

In MySQL a date makes the parameter a date from then on, also for texts after it, and a number after it makes it a number. In nadb the date leaves the number before it in force: the date does not find its day, the text finds every row of its year. Only a program that gives one prepared statement a Date object and other values in turn is hit.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5, 6.

MySQL 8.0.45, nadb built from commit 27d5355, 2026-12-29T09:39Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-11'), (2, '2024')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare p: SELECT id FROM t WHERE v = ? ORDER BY id` | ok | ok |
| 4 | A | `execute p [2024]` | 1 / 2 | 1 / 2 |
| 5 | A | `execute p ["2024-05-11T00:00:00.000Z"]` | (no rows) | 1 |
| 6 | A | `execute p ["2024-05-11"]` | 1 / 2 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
