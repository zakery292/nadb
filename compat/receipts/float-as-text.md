# FLOAT made into text: 0.1 becomes 0.10000000149011612

CONCAT, CAST AS CHAR and GROUP_CONCAT show the digits of the stored number as a DOUBLE. MySQL gives 0.1.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-29T00:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (0.1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT CONCAT(a) FROM t` | 0.10000000149011612 | 0.1 |
| 4 | A | `SELECT CAST(a AS CHAR) FROM t` | 0.10000000149011612 | 0.1 |
| 5 | A | `SELECT GROUP_CONCAT(a) FROM t` | 0.10000000149011612 | 0.1 |
| 6 | A | `SELECT a = 0.1, CONCAT(a) = '0.1' FROM t` | 0, 0 | 0, 1 |

We have not found this in MySQL's manual; the proof is the run above.
