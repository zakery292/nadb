# BETWEEN, = and DELETE with a date that has a month or day 0

Without NO_ZERO_IN_DATE a DATE can hold 2024-05-00. nadb read it, as the bound of a BETWEEN, as 0000-00-00, so that a DELETE took every row up to the upper bound, and refused = and < with it (1525). A number that is no date, 20240231, did the same with > in every mode.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit 9103da5 and the change of this one, 2026-12-29T07:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, v DATE, KEY (v))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '0000-00-00'), (2, '2024-00-31'), (3, '2024-05-00'), (4, '2024-05-13'), (5, '2001-03-02')` | ok, 5 row(s) | ok, 5 row(s) |
| 4 | A | `SELECT id FROM t WHERE v BETWEEN '2024-00-31' AND '2024-05-13' ORDER BY id` | 2 / 3 / 4 | 2 / 3 / 4 |
| 5 | A | `SELECT id FROM t WHERE v = '2024-05-00'` | 3 | 3 |
| 6 | A | `SELECT id FROM t WHERE v < '2024-05-00' ORDER BY id` | 1 / 2 / 5 | 1 / 2 / 5 |
| 7 | A | `SELECT id FROM t WHERE v IN ('2024-05-00', '2001-03-02') ORDER BY id` | 3 / 5 | 3 / 5 |
| 8 | A | `SELECT id FROM t WHERE v > 20240231 ORDER BY id` | 3 / 4 | 3 / 4 |
| 9 | A | `DELETE FROM t WHERE v BETWEEN '2024-05-00' AND '2024-05-13'` | ok, 2 row(s) | ok, 2 row(s) |
| 10 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 / 5 | 1 / 2 / 5 |
| 11 | A | `SET sql_mode = DEFAULT` | ok | ok |
| 12 | A | `DELETE FROM t WHERE v > 20240231` | ok | ok |
| 13 | A | `SELECT COUNT(*) FROM t` | 3 | 3 |

We have not found this in MySQL's manual; the proof is the run above.
