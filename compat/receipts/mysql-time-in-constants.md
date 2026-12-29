# TIME IN ('10:0', 'nope'): MySQL finds nothing, not even '10:0'

One of the constants is no time, or NULL. MySQL then misses the others as well; with = and OR it finds them itself.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

MySQL 8.0.46, nadb built from commit 33b2a00, 2026-12-29T03:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00'), (2, '09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN ('10:0', 'nope')` | 1 | (no rows) |
| 4 | A | `SELECT id FROM t WHERE tm = '10:0' OR tm = 'nope'` | 1 | 1 |
| 5 | A | `SELECT id FROM t WHERE tm IN ('10:0', NULL)` | 1 | (no rows) |
| 6 | A | `SELECT id FROM t WHERE tm = '10:0' OR tm = NULL` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
