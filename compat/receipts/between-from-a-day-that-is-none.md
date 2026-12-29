# BETWEEN '2024-02-31' AND ...: MySQL has one answer with a key and another without

There is no 31 February. Without a key MySQL takes 0000-00-00 for it and finds the row of 2001 too; with a key it goes by the digits, and then the rows of 2001 and of 29 February are neither BETWEEN nor NOT (BETWEEN). nadb has the first answer, with a key and without: so NOT, = 0 and IF() around it take the rows that are left, and no more than in MySQL. A DELETE by a key takes more than in MySQL; in a STRICT mode both refuse it (1292).

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 3.

MySQL 8.0.45, nadb built from commit 2380919 and the change of this one, 2026-12-29T08:11Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v DATE, k DATE, KEY (k))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2001-03-02', '2001-03-02'), (2, '2024-02-29', '2024-02-29'), (3, '2024-03-01', '2024-03-01'), (4, '2024-05-13', '2024-05-13'), (5, '2025-01-01', '2025-01-01')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT id FROM t WHERE v BETWEEN '2024-02-31' AND '2024-05-13' ORDER BY id` | 1 / 2 / 3 / 4 | 1 / 2 / 3 / 4 |
| 4 | A | `SELECT id FROM t WHERE k BETWEEN '2024-02-31' AND '2024-05-13' ORDER BY id` | 1 / 2 / 3 / 4 | 3 / 4 |
| 5 | A | `SELECT id FROM t WHERE NOT (v BETWEEN '2024-02-31' AND '2024-05-13') ORDER BY id` | 5 | 5 |
| 6 | A | `SELECT id FROM t WHERE NOT (k BETWEEN '2024-02-31' AND '2024-05-13') ORDER BY id` | 5 | 5 |
| 7 | A | `SELECT id FROM t WHERE IF(v BETWEEN '2024-02-31' AND '2024-05-13', 0, 1) ORDER BY id` | 5 | 5 |
| 8 | A | `DELETE FROM t WHERE k BETWEEN '2024-02-31' AND '2024-05-13'` | ERROR 1292: Incorrect date value: '2024-02-31' for column 'k' at row 1 | ERROR 1292: Incorrect date value: '2024-02-31' for column 'k' at row 1 |

We have not found this in MySQL's manual; the proof is the run above.
