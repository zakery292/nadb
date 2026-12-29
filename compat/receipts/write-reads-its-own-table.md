# UPDATE or DELETE with a subquery on the same table: nadb does it, MySQL refuses

MySQL: 1093. A test that relies on the refusal, or a statement written by mistake, changes rows in nadb.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `DELETE FROM t WHERE v = (SELECT MIN(v) FROM t)` | ok, 1 row(s) | ERROR 1093: You can't specify target table 't' for update in FROM clause |
| 4 | A | `SELECT * FROM t ORDER BY id` | 2, 2 | 1, 1 / 2, 2 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/update.html ("You cannot update a table and select directly from the same table in a subquery.")
