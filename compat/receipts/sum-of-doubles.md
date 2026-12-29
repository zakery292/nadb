# SUM of DOUBLEs: 1 where MySQL gives 0

nadb adds without rounding in between, MySQL adds one by one. For 1e16, 1, -1e16 that is 1 or 0, not a matter of the last digit; `SUM(f) = 0.6e0` has another answer too, and CREATE TABLE AS stores the other number. We had this as "accepted" because ours is nearer to the true sum. An application gets another number all the same. (The AVG of the first three is not exact in nadb either: 0.19999999999999998.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 7, 9.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, f DOUBLE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 0.1), (2, 0.2), (3, 0.3)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT SUM(f), AVG(f) FROM t` | 0.6, 0.19999999999999998 | 0.6000000000000001, 0.20000000000000004 |
| 4 | A | `SELECT SUM(f) = 0.6e0 FROM t` | 1 | 0 |
| 5 | A | `DELETE FROM t` | ok, 3 row(s) | ok, 3 row(s) |
| 6 | A | `INSERT INTO t VALUES (1, 1e16), (2, 1), (3, -1e16)` | ok, 3 row(s) | ok, 3 row(s) |
| 7 | A | `SELECT SUM(f) FROM t` | 1 | 0 |
| 8 | A | `CREATE TABLE u AS SELECT SUM(f) s FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `SELECT s FROM u` | 1 | 0 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/problems-with-float.html
