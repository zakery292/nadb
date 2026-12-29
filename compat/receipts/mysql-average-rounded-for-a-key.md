# A whole-number key compared with an average: MySQL rounds the average first

The average of id is 5.5 and of x 1.9. MySQL looks 6 and 2 up in the index: the smallest id above 5.5 becomes 7, and x = 1.9 finds a 2. Without the index, or with the number written out (step 12), it answers as nadb.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4, 6, 8, 10, 13, 15. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7. MySQL itself gives nadb's answer of step 8 in step 9. MySQL itself gives nadb's answer of step 10 in step 11. MySQL itself gives nadb's answer of step 13 in step 14. MySQL itself gives nadb's answer of step 15 in step 16.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT, KEY (x))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 2), (3, 2), (4, 2), (5, 2), (6, 2), (7, 2), (8, 2), (9, 2), (10, 2)` | ok, 10 row(s) | ok, 10 row(s) |
| 3 | A | `SELECT AVG(id), AVG(x) FROM t` | 5.5000, 1.9000 | 5.5000, 1.9000 |
| 4 | A | `SELECT MIN(id) FROM t WHERE id > (SELECT AVG(id) FROM t)` | 6 | 7 |
| 5 | A | `SELECT MIN(id) FROM t WHERE id + 0 > (SELECT AVG(id) FROM t)` | 6 | 6 |
| 6 | A | `SELECT MAX(x) FROM t WHERE x = (SELECT AVG(x) FROM t)` | null | 2 |
| 7 | A | `SELECT MAX(x) FROM t IGNORE INDEX (x) WHERE x = (SELECT AVG(x) FROM t)` | null | null |
| 8 | A | `SELECT MIN(x) FROM t WHERE x = (SELECT AVG(x) FROM t)` | null | 2 |
| 9 | A | `SELECT MIN(x) FROM t IGNORE INDEX (x) WHERE x = (SELECT AVG(x) FROM t)` | null | null |
| 10 | A | `SELECT MAX(id) FROM t WHERE id < (SELECT AVG(x) - 0.8 FROM t)` | 1 | null |
| 11 | A | `SELECT MAX(id) FROM t WHERE id + 0 < (SELECT AVG(x) - 0.8 FROM t)` | 1 | 1 |
| 12 | A | `SELECT MIN(id), MAX(x) FROM t WHERE x = 1.9 OR id > 9999` | null, null | null, null |
| 13 | A | `SELECT MIN(id) FROM t WHERE x = (SELECT AVG(x) FROM t)` | null | 2 |
| 14 | A | `SELECT MIN(id) FROM t IGNORE INDEX (x) WHERE x = (SELECT AVG(x) FROM t)` | null | null |
| 15 | A | `SELECT MAX(id) FROM t WHERE id = (SELECT AVG(x) FROM t)` | null | 2 |
| 16 | A | `SELECT MAX(id) FROM t WHERE id + 0 = (SELECT AVG(x) FROM t)` | null | null |

We have not found this in MySQL's manual; the proof is the run above.
