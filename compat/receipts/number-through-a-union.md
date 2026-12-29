# A number given to `v = ?` on a text column: through a UNION, MySQL compares it as a text

On the table itself MySQL compares the number 7 with the texts '7', '007' and '7.0' as numbers and finds all three; so do nadb and a 7 written into the statement. Through a view or derived table that is a UNION of texts, MySQL's prepared statement finds only '7': it moves the condition into the parts of the UNION, and without that (derived_condition_pushdown=off, the last steps) it finds all three as well. nadb gives the same rows on both ways.

**Claim: they differ: MySQL is wrong.** Steps that differ: 8. MySQL itself gives nadb's answer of step 8 in step 11.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T02:58Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '7'), (2, '007'), (3, '7.0'), (4, '8')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `CREATE VIEW both_of AS SELECT id, v FROM t WHERE id < 3 UNION ALL SELECT id, v FROM t WHERE id > 2` | ok | ok |
| 4 | A | `prepare table: SELECT id FROM t WHERE v = ? ORDER BY id` | ok | ok |
| 5 | A | `execute table [7]` | 1 / 2 / 3 | 1 / 2 / 3 |
| 6 | A | `SELECT id FROM both_of WHERE v = 7 ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |
| 7 | A | `prepare union: SELECT id FROM both_of WHERE v = ? ORDER BY id` | ok | ok |
| 8 | A | `execute union [7]` | 1 / 2 / 3 | 1 |
| 9 | A | `SET optimizer_switch = 'derived_condition_pushdown=off'` | ok | ok |
| 10 | A | `prepare again: SELECT id FROM both_of WHERE v = ? ORDER BY id` | ok | ok |
| 11 | A | `execute again [7]` | 1 / 2 / 3 | 1 / 2 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
