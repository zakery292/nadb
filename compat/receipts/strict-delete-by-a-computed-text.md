# A strict DELETE whose WHERE makes a number of a worked-out text that is none: MySQL refuses, nadb deletes

The text b-7 is no number. In a DELETE or UPDATE with STRICT_TRANS_TABLES MySQL stops there with 1292 and changes nothing. nadb takes it as 0, so the row goes. With a text column by itself (s = 0) nadb refuses it too.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 7), (2, 2, 8)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `DELETE FROM t WHERE IF(g = 1, 'b-7', i) = 0` | ok, 1 row(s) | ERROR 1292: Truncated incorrect DOUBLE value: 'b-7' |
| 4 | A | `SELECT id FROM t ORDER BY id` | 2 | 1 / 2 |

We have not found this in MySQL's manual; the proof is the run above.
