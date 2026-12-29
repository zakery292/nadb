# h IN (NULL, '10:11:12') beside a TIME: MySQL does not find 10:11:12

h IN (a, b) means h = a OR h = b, and written so MySQL finds the row too. With a NULL or an empty text in the list it compares texts, '10:11:12' with '10:11:12.000000' it seems, and finds none. nadb finds the time that is named, also for a DELETE. (At the default sql_mode MySQL refuses h = '' in a write, so step 7 asks without it.)

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 7.

MySQL 8.0.45, nadb built from commit 27d5355, 2026-12-29T09:22Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, h TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:11:12'), (2, '20:00:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t WHERE h IN (NULL, '10:11:12')` | 1 | (no rows) |
| 4 | A | `SELECT id FROM t WHERE h = NULL OR h = '10:11:12'` | 1 | 1 |
| 5 | A | `SELECT id FROM t WHERE h IN ('', '10:11:12')` | 1 | (no rows) |
| 6 | A | `SET sql_mode = ''` | ok | ok |
| 7 | A | `SELECT id FROM t WHERE h = '' OR h = '10:11:12'` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
