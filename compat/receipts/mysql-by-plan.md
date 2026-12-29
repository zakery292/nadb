# MySQL with parts of its optimizer switched off gives the answer nadb gives

One example. compare.js puts a difference under this name only after it has asked MySQL again with those parts switched off and got the answer of nadb, each time.

**Claim: they differ: MySQL is wrong.** Steps that differ: 5. MySQL itself gives nadb's answer of step 5 in step 7.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, k VARCHAR(20) COLLATE utf8mb4_bin)` | ok | ok |
| 2 | A | `CREATE TABLE r (id INT PRIMARY KEY, s VARCHAR(20) COLLATE utf8mb4_0900_ai_ci, KEY (s))` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1, 'a'), (2, 'A'), (3, 'a ')` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `INSERT INTO r VALUES (1, 'a'), (2, 'A'), (3, 'a '), (4, 'á')` | ok, 4 row(s) | ok, 4 row(s) |
| 5 | A | `SELECT id FROM r WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 |
| 6 | A | `SET optimizer_switch = 'semijoin=off,materialization=off'` | ok | ok |
| 7 | A | `SELECT id FROM r WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
