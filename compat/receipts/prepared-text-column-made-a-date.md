# Prepared beside a VARCHAR that was then made a DATETIME: MySQL does not find the row for the number 20240506, nadb does

nadb compares the column with that day and finds the row, as both do for a statement prepared after the change. MySQL finds nothing with =, and with <> every row. The same for a column made a TIME.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

MySQL 8.0.45, nadb built from the commit after 7a207e7 that repairs a kept DATE, 2026-12-29T08:17Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-06'), (2, '2024-07-01')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare find: SELECT id FROM t WHERE d = ?` | ok | ok |
| 4 | B | `ALTER TABLE t MODIFY d DATETIME` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `execute find [20240506]` | 1 | (no rows) |
| 6 | A | `prepare anew: SELECT id FROM t WHERE d = ?` | ok | ok |
| 7 | A | `execute anew [20240506]` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
