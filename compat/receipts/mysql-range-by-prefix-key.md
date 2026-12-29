# A range by a key on the first characters: MySQL misses a text with a character without weight

The first text is 'a', the character 7F and 'c': greater than 'ab', as 7F has no weight. The key holds 'a' and 7F only, which is less than 'ab', and MySQL looks no further back. Without the key it finds the row, as nadb does by the key too. For = both miss such a row by the key: see prefix-key-and-no-weight.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from commit 157cf1a, 2026-12-29T06:29Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, u VARCHAR(9), KEY k (u(2)))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, CONVERT(x'617F63' USING utf8mb4)), (2, 'b')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t FORCE INDEX (k) WHERE u > 'ab' ORDER BY id` | 1 / 2 | 2 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (k) WHERE u > 'ab' ORDER BY id` | 1 / 2 | 1 / 2 |

We have not found this in MySQL's manual; the proof is the run above.
