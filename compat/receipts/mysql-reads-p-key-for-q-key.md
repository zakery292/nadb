# The same with a _bin column, in a LEFT JOIN and an inner one

q.k is 'a ' and only the JSON "a " is equal to it (step 11). MySQL compares p.k ('a') instead and joins the row with "a".

**Claim: they differ: MySQL is wrong.** Steps that differ: 7, 9. MySQL itself gives nadb's answer of step 7 in step 8. MySQL itself gives nadb's answer of step 9 in step 10.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, k VARCHAR(9) COLLATE utf8mb4_bin)` | ok | ok |
| 2 | A | `CREATE TABLE q LIKE p` | ok | ok |
| 3 | A | `CREATE TABLE r (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 4 | A | `INSERT INTO p VALUES (1, 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `INSERT INTO q VALUES (1, 'a ')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO r VALUES (1, '"a "'), (2, '"a"')` | ok, 2 row(s) | ok, 2 row(s) |
| 7 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON q.k = p.k LEFT JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 2 |
| 8 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON CONCAT(q.k) = p.k LEFT JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 9 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON q.k = p.k JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 2 |
| 10 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON CONCAT(q.k) = p.k JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 11 | A | `SELECT r.id, q.k = r.j FROM q, r ORDER BY 1` | 1, 1 / 2, 0 | 1, 1 / 2, 0 |

We have not found this in MySQL's manual; the proof is the run above.
