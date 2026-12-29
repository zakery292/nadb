# SUM(DISTINCT s), AVG(DISTINCT s) of a VARCHAR: '2' and '2.0' are one number

nadb took the texts that differ, MySQL the numbers: 4 for 2 until 29 December 2026, and 4048 for 2024 over two dates in a VARCHAR. COUNT(DISTINCT s) counts texts on both. And the SUM of a VARBINARY over one row was that value, 'a', not 0. Our tests had DISTINCT sums of numbers only.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T09:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, s VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, '2'), (2, 1, '2.0'), (3, 1, '2x'), (4, 2, '2024-01-01'), (5, 2, '2024-05-06')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT g, SUM(DISTINCT s), AVG(DISTINCT s), COUNT(DISTINCT s) FROM t GROUP BY g ORDER BY g` | 1, 2, 2, 3 / 2, 2024, 2024, 2 | 1, 2, 2, 3 / 2, 2024, 2024, 2 |
| 4 | A | `SELECT SUM(CAST(s AS BINARY)) v FROM t WHERE id = 3` | 2 | 2 |
| 5 | A | `CREATE TABLE u (v VARBINARY(9))` | ok | ok |
| 6 | A | `INSERT INTO u VALUES ('a')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT SUM(v) v FROM u` | 0 | 0 |

We have not found this in MySQL's manual; the proof is the run above.
