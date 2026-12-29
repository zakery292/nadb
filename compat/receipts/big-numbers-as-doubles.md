# Whole numbers above 2^53 joined with a DOUBLE: MySQL has one answer by an index and another without

9007199254740993 = 9007199254740992e0 is true in MySQL (step 9), as numbers of two kinds are compared as DOUBLE. By the index on the whole number it finds only the row that is equal digit by digit.

**Claim: they differ: MySQL is wrong.** Steps that differ: 5, 7. MySQL itself gives nadb's answer of step 5 in step 6. MySQL itself gives nadb's answer of step 7 in step 8.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE a (id INT PRIMARY KEY, u BIGINT UNSIGNED, n DECIMAL(20,2), KEY (u), KEY (n))` | ok | ok |
| 2 | A | `CREATE TABLE b (f DOUBLE)` | ok | ok |
| 3 | A | `INSERT INTO a VALUES (1, 9007199254740993, 9007199254740993), (2, 9007199254740992, 9007199254740992), (3, 9007199254740994, 9007199254740994)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `INSERT INTO b VALUES (9007199254740992)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `SELECT a.id FROM a JOIN b ON a.u = b.f ORDER BY 1` | 1 / 2 | 2 |
| 6 | A | `SELECT a.id FROM a IGNORE INDEX (u) JOIN b ON a.u = b.f ORDER BY 1` | 1 / 2 | 1 / 2 |
| 7 | A | `SELECT a.id FROM a JOIN b ON a.n = b.f ORDER BY 1` | 1 / 2 | 2 |
| 8 | A | `SELECT a.id FROM a IGNORE INDEX (n) JOIN b ON a.n = b.f ORDER BY 1` | 1 / 2 | 1 / 2 |
| 9 | A | `SELECT a.id, a.u = b.f, a.n = b.f FROM a, b ORDER BY 1` | 1, 1, 1 / 2, 1, 1 / 3, 0, 0 | 1, 1, 1 / 2, 1, 1 / 3, 0, 0 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/type-conversion.html
