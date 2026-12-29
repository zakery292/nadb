# A value given to a generated column is refused

Also with IGNORE, and from a SELECT, even one without rows; only DEFAULT may stand there. nadb took the statement and threw the value away without a word until 29 December 2026, so that a program that wrote into the wrong column was not told.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit 33b2a00, 2026-12-29T03:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT AS (id + 1) STORED)` | ok | ok |
| 2 | A | `INSERT INTO t (id, a) VALUES (1, 7)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 3 | A | `INSERT IGNORE INTO t VALUES (1, 7)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 4 | A | `REPLACE INTO t VALUES (1, NULL)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 5 | A | `INSERT INTO t SELECT * FROM t` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 6 | A | `INSERT INTO t VALUES (1, DEFAULT)` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `UPDATE t SET a = 7` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 8 | A | `UPDATE t SET a = DEFAULT, id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `INSERT INTO t (id) VALUES (2) ON DUPLICATE KEY UPDATE a = 7` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 10 | A | `SELECT * FROM t` | 2, 3 | 2, 3 |

We have not found this in MySQL's manual; the proof is the run above.
