# A statement that failed changes LAST_INSERT_ID()

The id made for a row that is then undone, and what LAST_INSERT_ID(n) said, stay when the statement fails.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit eaba811, 2026-12-29T02:10Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (10, 1, 1)` | ok, 1 row(s), insert id 10 | ok, 1 row(s), insert id 10 |
| 3 | A | `SELECT LAST_INSERT_ID()` | 0 | 0 |
| 4 | A | `INSERT INTO t (k, v) VALUES (2, 1), (1, 1)` | ERROR 1062: Duplicate entry '1' for key 't.k' | ERROR 1062: Duplicate entry '1' for key 't.k' |
| 5 | A | `SELECT LAST_INSERT_ID()` | 11 | 11 |
| 6 | A | `INSERT INTO t (k, v) VALUES (1, LAST_INSERT_ID(77))` | ERROR 1062: Duplicate entry '1' for key 't.k' | ERROR 1062: Duplicate entry '1' for key 't.k' |
| 7 | A | `SELECT LAST_INSERT_ID()` | 77 | 77 |
| 8 | A | `SELECT * FROM t` | 10, 1, 1 | 10, 1, 1 |

We have not found this in MySQL's manual; the proof is the run above.
