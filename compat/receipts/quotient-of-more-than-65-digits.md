# A quotient with 63 digits before the point: MySQL cuts it after 9 decimals, nadb gives 12

Both show 12 decimals. MySQL works with 81 digits at most and the last three are 0 then; nadb has them right, but not the same. A shorter quotient is equal (step 4).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.46, nadb built from commit 4232067, 2026-12-29T05:32Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (y DECIMAL(38,8), b DECIMAL(65,0))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (200000000000000000000000000000, 5000000000000000000000000000000000)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT y * b / 1.5 FROM t` | 666666666666666666666666666666666666666666666666666666666666666.666666666667 | 666666666666666666666666666666666666666666666666666666666666666.666666666000 |
| 4 | A | `SELECT y * b / 1500 FROM t` | 666666666666666666666666666666666666666666666666666666666666.666666666667 | 666666666666666666666666666666666666666666666666666666666666.666666666667 |

We have not found this in MySQL's manual; the proof is the run above.
