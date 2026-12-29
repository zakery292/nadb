# BETWEEN '2024-02-31' AND ...: MySQL has one answer with a key and another without

There is no 31 February. Without a key MySQL takes 0000-00-00 for it and finds the row of 2001 too; with a key it goes by the digits. nadb goes by the digits, with a key and without: the fewer rows, also for a DELETE.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from commit 9103da5 and the change of this one, 2026-12-29T07:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v DATE, k DATE, KEY (k))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2001-03-02', '2001-03-02'), (2, '2024-02-29', '2024-02-29'), (3, '2024-03-01', '2024-03-01'), (4, '2024-05-13', '2024-05-13')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `SELECT id FROM t WHERE v BETWEEN '2024-02-31' AND '2024-05-13' ORDER BY id` | 3 / 4 | 1 / 2 / 3 / 4 |
| 4 | A | `SELECT id FROM t WHERE k BETWEEN '2024-02-31' AND '2024-05-13' ORDER BY id` | 3 / 4 | 3 / 4 |

We have not found this in MySQL's manual; the proof is the run above.
