# Two transfers at the default isolation level lose an update

Both sessions read the balances, work out new ones and write them. At REPEATABLE READ, the default, the second overwrites the first and money appears from nowhere (300 becomes 310). An outside review found it with our bank test.

**Claim: nadb and MySQL answer the same.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit dfed6df (same program code as b39b0e7), 2026-12-28T23:10Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, n INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 100), (2, 100), (3, 100)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `BEGIN` | ok | ok |
| 4 | A | `SELECT * FROM t ORDER BY id` | 1, 100 / 2, 100 / 3, 100 | 1, 100 / 2, 100 / 3, 100 |
| 5 | B | `BEGIN` | ok | ok |
| 6 | B | `SELECT * FROM t ORDER BY id` | 1, 100 / 2, 100 / 3, 100 | 1, 100 / 2, 100 / 3, 100 |
| 7 | A | `UPDATE t SET n = 90 WHERE id = 1` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `UPDATE t SET n = 110 WHERE id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `COMMIT` | ok | ok |
| 10 | B | `UPDATE t SET n = 80 WHERE id = 1` | ok, 1 row(s) | ok, 1 row(s) |
| 11 | B | `UPDATE t SET n = 120 WHERE id = 3` | ok, 1 row(s) | ok, 1 row(s) |
| 12 | B | `COMMIT` | ok | ok |
| 13 | A | `SELECT * FROM t ORDER BY id` | 1, 80 / 2, 110 / 3, 120 | 1, 80 / 2, 110 / 3, 120 |
| 14 | A | `SELECT SUM(n) FROM t` | 310 | 310 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/innodb-consistent-read.html (the snapshot holds for SELECT, not for what UPDATE meets); FOR UPDATE: https://dev.mysql.com/doc/refman/8.0/en/innodb-locking-reads.html
