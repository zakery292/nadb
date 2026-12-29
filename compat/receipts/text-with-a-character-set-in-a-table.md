# A text with its character set (_utf8mb4'x') in a CHECK, a generated column or a default

mysqldump of MySQL 8 writes every such text so. nadb refused the table with 1305 until 29 December 2026, and nadb restore did not make it.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit 767574b, 2026-12-29T03:57Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(9) DEFAULT (CONCAT(_utf8mb4'a', _utf8mb4'b')), g VARCHAR(20) GENERATED ALWAYS AS (CONCAT(id, _utf8mb4'-', s)) STORED, CHECK (s <> _utf8mb4'x'))` | ok | ok |
| 2 | A | `INSERT INTO t (id) VALUES (1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `INSERT INTO t (id, s) VALUES (2, 'X')` | ERROR 3819: Check constraint 't_chk_1' is violated. | ERROR 3819: Check constraint 't_chk_1' is violated. |
| 4 | A | `SELECT * FROM t` | 1, ab, 1-ab | 1, ab, 1-ab |

We have not found this in MySQL's manual; the proof is the run above.
