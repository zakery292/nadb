# A text bound that is no date in a CHECK on INSERT

An INSERT sent over the MySQL port can go straight to the row writer. The CHECK must use the strictness of the writing session, even when a previous INSERT used another mode.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from 9fe9c59, 2026-12-29T15:07Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = 'STRICT_TRANS_TABLES'` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, s VARCHAR(20), CHECK (d BETWEEN s AND '2024-05-13'))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1,'2024-01-01','x')` | ERROR 3819: Check constraint 't_chk_1' is violated. | ERROR 3819: Check constraint 't_chk_1' is violated. |
| 4 | A | `SET sql_mode = ''` | ok | ok |
| 5 | A | `INSERT INTO t VALUES (2,'2024-01-01','x')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT id FROM t ORDER BY id` | 2 | 2 |

We have not found this in MySQL's manual; the proof is the run above.
