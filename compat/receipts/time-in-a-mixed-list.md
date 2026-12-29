# TIME IN (column, '10:0') reads each as a time, TIME = column does not

In a list MySQL reads a text as a time, so that '9:30' and '10:0' are found; with = a TIME and a text column compare as texts (step 4). nadb compared the constant as a text too and lost rows until 29 December 2026.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit 33b2a00, 2026-12-29T03:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(30))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '9:30'), (2, '11:00:00', '10:0'), (3, '09:30:00', '09:30:00')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN (s, '10:0') ORDER BY id` | 1 / 3 | 1 / 3 |
| 4 | A | `SELECT id FROM t WHERE tm = s OR tm = '10:0' ORDER BY id` | 1 / 3 | 1 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
