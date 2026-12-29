# A _bin column beside a _0900_ column: by an index MySQL misses texts that differ in spaces at the end

Compared under utf8mb4_bin, which pads with spaces, 'a' = 'a ' (step 13, on both). The index of the other column does not pad, and MySQL still uses it: a join, a subquery, IN and COLLATE each lose rows that MySQL finds itself without that index.

**Claim: they differ: MySQL is wrong.** Steps that differ: 5, 7, 9, 11. MySQL itself gives nadb's answer of step 5 in step 6. MySQL itself gives nadb's answer of step 7 in step 8. MySQL itself gives nadb's answer of step 9 in step 10. MySQL itself gives nadb's answer of step 11 in step 12.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, k VARCHAR(9) COLLATE utf8mb4_bin)` | ok | ok |
| 2 | A | `CREATE TABLE r (id INT PRIMARY KEY, s VARCHAR(9) COLLATE utf8mb4_0900_ai_ci, KEY (s))` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1, 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `INSERT INTO r VALUES (1, 'a'), (2, 'A'), (3, 'a '), (4, 'á')` | ok, 4 row(s) | ok, 4 row(s) |
| 5 | A | `SELECT p.id, r.id FROM p JOIN r ON p.k = r.s ORDER BY 1, 2` | 1, 1 / 1, 3 | 1, 1 |
| 6 | A | `SELECT p.id, r.id FROM p JOIN r IGNORE INDEX (s) ON p.k = r.s ORDER BY 1, 2` | 1, 1 / 1, 3 | 1, 1 / 1, 3 |
| 7 | A | `SELECT id FROM r WHERE s = (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 |
| 8 | A | `SELECT id FROM r IGNORE INDEX (s) WHERE s = (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 / 3 |
| 9 | A | `SELECT id FROM r WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 |
| 10 | A | `SELECT id FROM r IGNORE INDEX (s) WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 / 3 |
| 11 | A | `SELECT id FROM r WHERE s = 'a' COLLATE utf8mb4_bin ORDER BY id` | 1 / 3 | 1 |
| 12 | A | `SELECT id FROM r IGNORE INDEX (s) WHERE s = 'a' COLLATE utf8mb4_bin ORDER BY id` | 1 / 3 | 1 / 3 |
| 13 | A | `SELECT r.id, r.s = p.k FROM r, p ORDER BY 1` | 1, 1 / 2, 0 / 3, 1 / 4, 0 | 1, 1 / 2, 0 / 3, 1 / 4, 0 |

We have not found this in MySQL's manual; the proof is the run above.
