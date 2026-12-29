# A prepared sum or COALESCE of a DECIMAL that goes into a text has 30 digits after the point

The number is right, its text is not: an application that compares or shows the text gets 9.000000000000000000000000000000 for 9.00. In a number column nothing is wrong.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 6, 8.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, n DECIMAL(8,2), o VARCHAR(60))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7.5, NULL)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `prepare up: UPDATE t SET o = n + ?` | ok | ok |
| 4 | A | `prepare co: UPDATE t SET o = COALESCE(n, ?)` | ok | ok |
| 5 | A | `execute up ["1.50"]` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT o FROM t` | 9.000000000000000000000000000000 | 9.00 |
| 7 | A | `execute co ["6"]` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT o FROM t` | 7.500000000000000000000000000000 | 7.50 |

We have not found this in MySQL's manual; the proof is the run above.
