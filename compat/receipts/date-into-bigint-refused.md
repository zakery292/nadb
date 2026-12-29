# A date or time set into a BIGINT, DOUBLE or DECIMAL: MySQL stores it as a number, nadb refuses

MySQL writes 2024-01-01 10:11:12 as 20240101101112. nadb gives an error and changes nothing.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-29T00:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a BIGINT, b DOUBLE, d DECIMAL(20,2), c DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1, '2024-01-01 10:11:12')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ok, 1 row(s) |
| 4 | A | `UPDATE t SET b = c` | ERROR 1265: Data truncated for column 'b' at row 1 | ok, 1 row(s) |
| 5 | A | `UPDATE t SET d = c` | ERROR 1366: Incorrect decimal value: '2024-01-01 10:11:12' for column 'd' at row 1 | ok, 1 row(s) |
| 6 | A | `SELECT * FROM t` | 1, 1, 1.00, 2024-01-01 10:11:12 | 20240101101112, 20240101101112, 20240101101112.00, 2024-01-01 10:11:12 |

We have not found this in MySQL's manual; the proof is the run above.
