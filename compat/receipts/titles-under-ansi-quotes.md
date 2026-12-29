# sql_mode ANSI_QUOTES: "a" + 1 is headed `a` + 1

A program that reads an answer by its titles, or a query around it that names the column, does not find it.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a INT)` | ok | ok |
| 2 | A | `SET sql_mode = 'ANSI_QUOTES'` | ok | ok |
| 3 | A | `titles: SELECT "a" + 1 FROM t` | `a` + 1 | "a" + 1 |
| 4 | A | `SELECT COUNT(*) FROM (SELECT "a" + 1 FROM t) q WHERE `"a" + 1` = 2` | ERROR 1054: Unknown column '"a" + 1' in 'where clause' | 0 |

We have not found this in MySQL's manual; the proof is the run above.
