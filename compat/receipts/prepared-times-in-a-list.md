# `h IN (?, ?)` beside a TIME: MySQL finds no row, nadb those with these times

With the times written in the statement, and with one parameter alone, MySQL finds them too. With NOT IN (?, ?) it finds every row, nadb the others.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

MySQL 8.0.45, nadb built from the commit after 7a207e7 that repairs a kept DATE, 2026-12-29T08:22Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, h TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '01:02:03'), (2, '05:00:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t WHERE h IN ('05:00:00', '01:02:03') ORDER BY id` | 1 / 2 | 1 / 2 |
| 4 | A | `prepare find: SELECT id FROM t WHERE h IN (?, ?) ORDER BY id` | ok | ok |
| 5 | A | `execute find ["05:00:00","01:02:03"]` | 1 / 2 | (no rows) |

We have not found this in MySQL's manual; the proof is the run above.
