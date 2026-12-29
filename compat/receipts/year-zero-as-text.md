# A YEAR of 0 as a text: 0000 in MySQL, 0 in nadb

CONCAT, LENGTH, MD5 and CAST(y AS CHAR) take the text of the number. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T08:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y YEAR)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 0), (2, 1999)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT y FROM t ORDER BY id` | 0 / 1999 | 0 / 1999 |
| 4 | A | `SELECT CONCAT(y, 'x'), LENGTH(y), CAST(y AS CHAR) FROM t ORDER BY id` | 0x, 1, 0 / 1999x, 4, 1999 | 0000x, 4, 0000 / 1999x, 4, 1999 |

We have not found this in MySQL's manual; the proof is the run above.
