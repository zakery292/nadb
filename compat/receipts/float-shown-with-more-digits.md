# FLOAT: both store the same number, nadb shows more of its digits

MySQL shows a FLOAT with six digits, nadb with as many as tell it apart from its neighbours. The last step shows that the stored number is the same. A prepared statement gets the same on both.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-29T00:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 4.134917993754883E8), (2, 1234.5678)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT a FROM t ORDER BY id` | 413491800 / 1234.5677 | 413492000 / 1234.57 |
| 4 | A | `prepare all: SELECT a FROM t ORDER BY id` | ok | ok |
| 5 | A | `execute all []` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |
| 6 | A | `SELECT a + 0e0 FROM t ORDER BY id` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |

We have not found this in MySQL's manual; the proof is the run above.
