# FLOAT(10,3): nadb stores the number without rounding it to three decimals

MySQL rounds when it stores. nadb keeps more than the column was made for, so sums and comparisons can differ.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-29T00:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT(10,3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1234.56789)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT a FROM t` | 1234.5679 | 1234.568 |
| 4 | A | `SELECT a + 0e0 FROM t` | 1234.56787109375 | 1234.5679931640625 |
| 5 | A | `SELECT COUNT(*) FROM t WHERE a + 0e0 > 1234.5679` | 0 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
