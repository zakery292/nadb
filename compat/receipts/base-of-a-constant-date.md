# OCT(DATE '2024-05-06') of a constant: MySQL gives another number in each row

The first row has 3750, octal for 2024, as nadb says for each; asked for the second row alone (step 5) MySQL says 3750 for it too. BIN and CONV do the same.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T08:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1), (2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT OCT(DATE '2024-05-06') v FROM t WHERE id = 1` | 3750 | 3750 |
| 4 | A | `SELECT MAX(v) FROM (SELECT id, OCT(DATE '2024-05-06') v FROM t LIMIT 9) q` | 3750 | 7246 |
| 5 | A | `SELECT MAX(v) FROM (SELECT id, OCT(DATE '2024-05-06') v FROM t WHERE id = 2 LIMIT 9) q` | 3750 | 3750 |

We have not found this in MySQL's manual; the proof is the run above.
