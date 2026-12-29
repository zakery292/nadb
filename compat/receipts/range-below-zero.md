# RANGE 2 PRECEDING over an unsigned column: MySQL refuses where the bound is below 0

Also with other modes. We had this as accepted; MySQL's error follows its rule for unsigned subtraction, and nadb does not follow the rule here. (sql_mode NO_UNSIGNED_SUBTRACTION, which switches the rule off, is refused by nadb.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, u INT UNSIGNED)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 5)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id, SUM(u) OVER (ORDER BY u RANGE 2 PRECEDING) v FROM t ORDER BY id` | 1, 1 / 2, 5 | ERROR 1690: BIGINT UNSIGNED value is out of range in '(<cache>(`nadb_receipt`.`t`.`u`) - 2)' |
| 4 | A | `SET sql_mode = 'NO_UNSIGNED_SUBTRACTION'` | ERROR 1235: sql_mode NO_UNSIGNED_SUBTRACTION is not supported yet | ok |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/out-of-range-and-overflow.html
