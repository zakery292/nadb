# BETWEEN, = and DELETE with a date that has a month or day 0

Without NO_ZERO_IN_DATE a DATE can hold 2024-05-00. nadb reads it, as the bound of a BETWEEN, as 0000-00-00, so that a DELETE takes every row up to the upper bound, and refuses = and < with it (1525). A number that is no date, 20240231, does the same with > in every mode. Not repaired yet.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5, 6, 7, 8, 9, 10, 13.

MySQL 8.0.45, nadb built from commit 6bdd152, 2026-12-29T10:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, v DATE, KEY (v))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '0000-00-00'), (2, '2024-00-31'), (3, '2024-05-00'), (4, '2024-05-13'), (5, '2001-03-02')` | ok, 5 row(s) | ok, 5 row(s) |
| 4 | A | `SELECT id FROM t WHERE v BETWEEN '2024-00-31' AND '2024-05-13' ORDER BY id` | 1 / 2 / 3 / 4 / 5 | 2 / 3 / 4 |
| 5 | A | `SELECT id FROM t WHERE v = '2024-05-00'` | ERROR 1525: Incorrect DATE value: '2024-05-00' | 3 |
| 6 | A | `SELECT id FROM t WHERE v < '2024-05-00' ORDER BY id` | ERROR 1525: Incorrect DATE value: '2024-05-00' | 1 / 2 / 5 |
| 7 | A | `SELECT id FROM t WHERE v IN ('2024-05-00', '2001-03-02') ORDER BY id` | 1 / 5 | 3 / 5 |
| 8 | A | `SELECT id FROM t WHERE v > 20240231 ORDER BY id` | 2 / 3 / 4 / 5 | 3 / 4 |
| 9 | A | `DELETE FROM t WHERE v BETWEEN '2024-05-00' AND '2024-05-13'` | ok, 5 row(s) | ok, 2 row(s) |
| 10 | A | `SELECT id FROM t ORDER BY id` | (no rows) | 1 / 2 / 5 |
| 11 | A | `SET sql_mode = DEFAULT` | ok | ok |
| 12 | A | `DELETE FROM t WHERE v > 20240231` | ok | ok |
| 13 | A | `SELECT COUNT(*) FROM t` | 0 | 3 |

We have not found this in MySQL's manual; the proof is the run above.
