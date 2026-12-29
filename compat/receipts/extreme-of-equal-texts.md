# MIN and MAX of texts that are equal ('a' and 'a ', 'b' and 'B')

Two texts that are equal in the collation are both the largest. MySQL shows one by the index and the other without.

**Claim: they differ: either is allowed.** Steps that differ: 3, 7. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 7 in step 8.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARCHAR(5) COLLATE utf8mb4_bin, KEY (b))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'a '), (2, 'a')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT HEX(MIN(b)), HEX(MAX(b)) FROM t` | 6120, 6120 | 6120, 61 |
| 4 | A | `SELECT HEX(MIN(b)), HEX(MAX(b)) FROM t IGNORE INDEX (b)` | 6120, 6120 | 6120, 6120 |
| 5 | A | `CREATE TABLE u (id INT PRIMARY KEY, b VARCHAR(5), KEY (b))` | ok | ok |
| 6 | A | `INSERT INTO u VALUES (1, 'B'), (2, 'b'), (3, 'a'), (4, 'A')` | ok, 4 row(s) | ok, 4 row(s) |
| 7 | A | `SELECT MIN(b), MAX(b) FROM u` | a, B | a, b |
| 8 | A | `SELECT MIN(b), MAX(b) FROM u IGNORE INDEX (b)` | a, B | a, B |

We have not found this in MySQL's manual; the proof is the run above.
