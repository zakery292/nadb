# A key on the first characters: an equal text with a character without weight is never found, not even with IGNORE INDEX

The second text is 'a', a zero-width joiner and 'b', equal to 'ab' on both (step 3). MySQL misses it by the key and finds it without. nadb uses the key also where the statement forbids it. We had said MySQL does the same.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARCHAR(9), KEY k (b(2)))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'ab'), (2, CONVERT(x'61E2808D62' USING utf8mb4)), (3, 'x'), (4, 'y'), (5, 'z')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT id, CONCAT(b) = 'ab' FROM t WHERE id < 3 ORDER BY id` | 1, 1 / 2, 1 | 1, 1 / 2, 1 |
| 4 | A | `SELECT id FROM t FORCE INDEX (k) WHERE b = 'ab' ORDER BY id` | 1 | 1 |
| 5 | A | `SELECT id FROM t IGNORE INDEX (k) WHERE b = 'ab' ORDER BY id` | 1 | 1 / 2 |

We have not found this in MySQL's manual; the proof is the run above.
