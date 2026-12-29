# FLOAT: nadb shows more digits than MySQL

MySQL rounds a FLOAT to six digits when it shows it, nadb gives the shortest number that is the stored value. A difference of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-29T00:06Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (4.134917993754883E8)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT a FROM t` | 413491800 | 413492000 |

We have not found this in MySQL's manual; the proof is the run above.
