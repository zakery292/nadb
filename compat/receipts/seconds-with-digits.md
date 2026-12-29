# d + INTERVAL '5' SECOND: MySQL writes six digits after the second, nadb none

A program that compares the texts, or cuts them, sees it.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (d DATETIME, i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES ('2024-01-01 10:00:00', 1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT d + INTERVAL '5' SECOND FROM t` | 2024-01-01 10:00:05 | 2024-01-01 10:00:05.000000 |
| 4 | A | `SELECT UNIX_TIMESTAMP(DATE_SUB('2024-09-28 14:36:04', INTERVAL i YEAR)) FROM t` | 1695911764 | 1695911764.000000 |

We have not found this in MySQL's manual; the proof is the run above.
