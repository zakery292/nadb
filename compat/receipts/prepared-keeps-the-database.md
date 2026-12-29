# A prepared statement after USE stays in the database it was prepared in

Until 29 December 2026 nadb looked its tables up in the present database, and the UPDATE changed the row of a table it was not made for (steps 9 to 11).

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T05:18Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, n INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `CREATE DATABASE IF NOT EXISTS {db}_two` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `CREATE TABLE {db}_two.t (id INT PRIMARY KEY, n INT)` | ok | ok |
| 5 | A | `INSERT INTO {db}_two.t VALUES (1, 100)` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `prepare add: UPDATE t SET n = n + 1 WHERE id = ?` | ok | ok |
| 7 | A | `PREPARE look FROM 'SELECT n FROM t'` | ok | ok |
| 8 | A | `USE {db}_two` | ok | ok |
| 9 | A | `execute add [1]` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `EXECUTE look` | 2 | 2 |
| 11 | A | `SELECT 'first', n FROM {db}.t UNION ALL SELECT 'two', n FROM {db}_two.t` | first, 2 / two, 100 | first, 2 / two, 100 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/prepare.html
