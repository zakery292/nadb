# WITH that reads the outer row, one subquery further in: MySQL keeps the first row for all

The last two steps ask the same but for one more SELECT around the name. MySQL answers 1, 1, 1 to one and 1, 2, 4 to the other.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO p VALUES (1), (2), (4)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT p.id, (WITH w AS (SELECT p.id) SELECT (SELECT id FROM w)) v FROM p ORDER BY p.id` | 1, 1 / 2, 2 / 4, 4 | 1, 1 / 2, 1 / 4, 1 |
| 4 | A | `SELECT p.id, (WITH w AS (SELECT p.id) SELECT id FROM w) v FROM p ORDER BY p.id` | 1, 1 / 2, 2 / 4, 4 | 1, 1 / 2, 2 / 4, 4 |

We have not found this in MySQL's manual; the proof is the run above.
