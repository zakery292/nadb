# `i NOT BETWEEN NULL AND 7` is NULL for 8 in nadb, and true in MySQL

8 is above 7, whatever the NULL is. So nadb finds fewer rows with NOT BETWEEN when one end is NULL. Without NOT both find none.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from the commit after 7a207e7 that repairs a kept DATE, 2026-12-29T08:22Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7), (2, 8), (3, NULL)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE i NOT BETWEEN NULL AND 7 ORDER BY id` | (no rows) | 2 |

We have not found this in MySQL's manual; the proof is the run above.
