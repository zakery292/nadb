# After an INSERT that failed MySQL leaves a gap in the ids, nadb does not

InnoDB does not take its counter back when a statement is undone. In nadb the counter is written with the rows or not at all.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5.

MySQL 8.0.46, nadb built from commit eaba811, 2026-12-29T02:10Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE)` | ok | ok |
| 2 | A | `INSERT INTO t (k) VALUES (1)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 3 | A | `INSERT INTO t (k) VALUES (2), (1)` | ERROR 1062: Duplicate entry '1' for key 't.k' | ERROR 1062: Duplicate entry '1' for key 't.k' |
| 4 | A | `INSERT INTO t (k) VALUES (3)` | ok, 1 row(s), insert id 2 | ok, 1 row(s), insert id 4 |
| 5 | A | `SELECT * FROM t ORDER BY id` | 1, 1 / 2, 3 | 1, 1 / 4, 3 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/innodb-auto-increment-handling.html ("lost" values)
