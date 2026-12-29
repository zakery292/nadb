# JSON = text next to a join of two equal texts: MySQL loses the row

The other way round: `r.j = p.g` is true for p 1 (step 9, on both), but MySQL compares q.g ('á', equal to 'a' for the join) and finds no row.

**Claim: they differ: MySQL is wrong.** Steps that differ: 7. MySQL itself gives nadb's answer of step 7 in step 8.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, g VARCHAR(9) COLLATE utf8mb4_unicode_ci)` | ok | ok |
| 2 | A | `CREATE TABLE q LIKE p` | ok | ok |
| 3 | A | `CREATE TABLE r (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 4 | A | `INSERT INTO p VALUES (1, 'a'), (2, 'á')` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `INSERT INTO q VALUES (1, 'á')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO r VALUES (1, '"a"')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON p.g = q.g JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | (no rows) |
| 8 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON CONCAT(p.g) = CONCAT(q.g) JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 9 | A | `SELECT p.id, r.j = p.g FROM p, r ORDER BY 1` | 1, 1 / 2, 0 | 1, 1 / 2, 0 |

We have not found this in MySQL's manual; the proof is the run above.
