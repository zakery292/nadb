# UNION of TIME and TIME(3): nadb gives values of two shapes

10:00:00 and 10:00:00.000 are one value in MySQL's UNION and two in nadb's, so nadb answers with a row more. CREATE TABLE AS of it: see create-table-as-types.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a TIME, b TIME(3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES ('10:00:00', '10:00:00.000')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT a FROM t UNION SELECT b FROM t` | 10:00:00 / 10:00:00.000 | 10:00:00.000 |

We have not found this in MySQL's manual; the proof is the run above.
