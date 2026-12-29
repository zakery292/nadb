# SUM(COALESCE(d, dt)) of a DATE and a DATETIME: MySQL adds 20240101, and 20240101000000 with + 0

COALESCE(d, dt) is a DATETIME on both, and + 0 makes 20240101000000 of it. SUM, SIN, FORMAT, DIV and minus take the number of the DATE in MySQL. nadb takes the same number everywhere.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T08:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, dt DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-01', '2024-01-01 10:11:12'), (2, NULL, '2024-01-03 00:00:01')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT SUM(COALESCE(d, dt)) v FROM t` | 40480204000001 | 20240123240102 |
| 4 | A | `SELECT SUM(COALESCE(d, dt) + 0) v FROM t` | 40480204000001 | 40480204000001 |

We have not found this in MySQL's manual; the proof is the run above.
