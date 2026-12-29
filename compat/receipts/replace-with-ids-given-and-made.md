# The id after a REPLACE whose rows partly bring their own

MySQL sets ids aside for the statement, and a row that has to delete another one first uses up two. nadb gave the rows of the REPLACE the same ids, but the next INSERT another one than MySQL, until 29 December 2026. No id was given twice.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit a137a91, 2026-12-29T04:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (k INT PRIMARY KEY, id INT AUTO_INCREMENT UNIQUE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 2)` | ok, 2 row(s), insert id 2 | ok, 2 row(s), insert id 2 |
| 3 | A | `REPLACE INTO t (id, k) VALUES (NULL, 6), (12, 6), (NULL, 2)` | ok, 5 row(s), insert id 3 | ok, 5 row(s), insert id 3 |
| 4 | A | `SELECT LAST_INSERT_ID()` | 3 | 3 |
| 5 | A | `INSERT INTO t (k) VALUES (50)` | ok, 1 row(s), insert id 15 | ok, 1 row(s), insert id 15 |
| 6 | A | `SELECT LAST_INSERT_ID()` | 15 | 15 |
| 7 | A | `SELECT * FROM t ORDER BY k` | 1, 1 / 2, 13 / 6, 12 / 50, 15 | 1, 1 / 2, 13 / 6, 12 / 50, 15 |

We have not found this in MySQL's manual; the proof is the run above.
