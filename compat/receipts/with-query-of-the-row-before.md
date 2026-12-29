# WITH in a subquery, read one subquery further in: MySQL gives the second row what it worked out for the first

c depends on o.y, so it is another one for each row of o: up to 2 for the first row, up to 3 for the second. MySQL makes it once and says 2 for both; asked for the second row alone (step 4), or without the inner subquery (step 5), it says 3. nadb says 3 always.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T02:45Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE o (id INT PRIMARY KEY, y INT)` | ok | ok |
| 2 | A | `INSERT INTO o VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT MAX(m) FROM (SELECT id, (WITH c AS (SELECT y + 1 n) SELECT (SELECT MAX(n) FROM c)) m FROM o) q` | 3 | 2 |
| 4 | A | `SELECT MAX(m) FROM (SELECT id, (WITH c AS (SELECT y + 1 n) SELECT (SELECT MAX(n) FROM c)) m FROM o WHERE id = 2) q` | 3 | 3 |
| 5 | A | `SELECT id, (WITH c AS (SELECT y + 1 n) SELECT MAX(n) FROM c) m FROM o` | 1, 2 / 2, 3 | 1, 2 / 2, 3 |

We have not found this in MySQL's manual; the proof is the run above.
