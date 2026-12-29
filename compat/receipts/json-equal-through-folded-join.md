# JSON = text next to a join of two equal texts: MySQL loses the row

After ANALYZE, step 8 forces q first. EXPLAIN FORMAT=TREE shows a filter on `r.j = q.g`, so MySQL compares the JSON with 'á' and loses the row. Step 9 forces p first and the filter uses `r.j = p.g`. Both servers find the row. Step 10 checks the equality through CONCAT and step 11 checks each JSON comparison directly.

**Claim: they differ: MySQL is wrong.** Steps that differ: 8. MySQL itself gives nadb's answer of step 8 in step 9.

MySQL 8.0.45, nadb built from commit e9e6f71, 2026-12-29T22:47Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, g VARCHAR(9) COLLATE utf8mb4_unicode_ci)` | ok | ok |
| 2 | A | `CREATE TABLE q LIKE p` | ok | ok |
| 3 | A | `CREATE TABLE r (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 4 | A | `INSERT INTO p VALUES (1, 'a'), (2, 'á')` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `INSERT INTO q VALUES (1, 'á')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO r VALUES (1, '"a"')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `ANALYZE TABLE p, q, r` | nadb_receipt.p, analyze, status, OK / nadb_receipt.q, analyze, status, OK / nadb_receipt.r, analyze, status, OK | nadb_receipt.p, analyze, status, OK / nadb_receipt.q, analyze, status, OK / nadb_receipt.r, analyze, status, OK |
| 8 | A | `SELECT p.id, q.id, r.id FROM q STRAIGHT_JOIN p ON p.g = q.g STRAIGHT_JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | (no rows) |
| 9 | A | `SELECT p.id, q.id, r.id FROM p STRAIGHT_JOIN q ON p.g = q.g STRAIGHT_JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 10 | A | `SELECT p.id, q.id, r.id FROM q STRAIGHT_JOIN p ON CONCAT(p.g) = CONCAT(q.g) STRAIGHT_JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 11 | A | `SELECT p.id, r.j = p.g FROM p, r ORDER BY 1` | 1, 1 / 2, 0 | 1, 1 / 2, 0 |

We have not found this in MySQL's manual; the proof is the run above.
