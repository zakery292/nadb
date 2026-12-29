# WHERE IF(g = 1, ?, decimal) = a text: MySQL compares numbers, nadb texts, and finds other rows

Given 2024-5-6, MySQL makes it the number 2024 and so finds the row. nadb compares the two texts and finds none. (sql_mode without STRICT_TRANS_TABLES.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, n DECIMAL(8,2))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, 1, 7.5), (2, 2, 7.5)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `prepare find: SELECT id FROM t WHERE IF(g = 1, ?, n) = '2024-05-06' ORDER BY id` | ok | ok |
| 5 | A | `execute find ["2024-5-6"]` | (no rows) | 1 |

We have not found this in MySQL's manual; the proof is the run above.
