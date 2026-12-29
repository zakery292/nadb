# A DELETE prepared beside a DATE still compares dates after the column was made a VARCHAR

Versions of nadb before 0.1.0 compared texts then: `d <> ?` given 2024-5-6 also deleted the row with 2024-05-06, and `d = ?` found none. A TIME becomes a text with six digits of the second, there and here, so that `=` finds nothing.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit after 7a207e7 that repairs a kept DATE, 2026-12-29T08:17Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, h TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-06', '01:02:03'), (2, '2024-07-01', '05:00:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare find: SELECT id FROM t WHERE d = ?` | ok | ok |
| 4 | A | `prepare time: SELECT id FROM t WHERE h = ?` | ok | ok |
| 5 | A | `prepare del: DELETE FROM t WHERE d <> ?` | ok | ok |
| 6 | B | `ALTER TABLE t MODIFY d VARCHAR(20), MODIFY h VARCHAR(20)` | ok, 2 row(s) | ok, 2 row(s) |
| 7 | A | `execute find ["2024-5-6"]` | 1 | 1 |
| 8 | A | `execute time ["01:02:03"]` | (no rows) | (no rows) |
| 9 | A | `execute del ["2024-5-6"]` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
