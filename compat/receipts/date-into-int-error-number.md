# A date set into a TINYINT: both refuse it, nadb with another error number

Both refuse and change nothing. nadb says 1265, MySQL 1264, so a program that looks at the number behaves differently.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-29T00:08Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a INT, c DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (2, '2024-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `ALTER TABLE t MODIFY a TINYINT` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ERROR 1264: Out of range value for column 'a' at row 1 |
| 5 | A | `SELECT * FROM t` | 2, 2024-01-01 | 2, 2024-01-01 |

We have not found this in MySQL's manual; the proof is the run above.
