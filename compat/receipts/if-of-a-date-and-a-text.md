# UNIX_TIMESTAMP(IF(x, date, text)): 0 where MySQL gives NULL

For a text that is no date. The digits after the second differ too.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, s VARCHAR(30), i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-02', 'nope', 0)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT UNIX_TIMESTAMP(IF(i > 0, d, s)) FROM t` | 0 | null |

We have not found this in MySQL's manual; the proof is the run above.
