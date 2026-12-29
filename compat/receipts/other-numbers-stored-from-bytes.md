# INSERT ... SELECT of bytes or an ENUM into a number, sql_mode '': another number is stored

The bytes '12' are the number 12 in MySQL; nadb stores 12594, which is 0x3132. An ENUM is stored as 0, not as its place in the list. In strict mode nadb refuses the ENUM (step 10).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 8, 10.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARBINARY(30), e ENUM('b', 'a'))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '12', 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `CREATE TABLE u (id INT PRIMARY KEY, i INT, n DECIMAL(10,0))` | ok | ok |
| 4 | A | `SET sql_mode = ''` | ok | ok |
| 5 | A | `INSERT INTO u (id, i) SELECT 1, b FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO u (id, i) SELECT 2, e FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `INSERT INTO u (id, n) SELECT 3, b FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT * FROM u` | 1, 12594, null / 2, 0, null / 3, null, 12594 | 1, 12, null / 2, 2, null / 3, null, 12 |
| 9 | A | `SET sql_mode = 'STRICT_TRANS_TABLES'` | ok | ok |
| 10 | A | `INSERT INTO u (id, i) SELECT 4, e FROM t` | ERROR 1366: Incorrect integer value: 'a' for column 'i' at row 1 | ok, 1 row(s) |

We have not found this in MySQL's manual; the proof is the run above.
