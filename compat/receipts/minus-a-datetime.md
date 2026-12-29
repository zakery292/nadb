# -d, ABS(d) of a DATETIME(3): MySQL loses its last digits

It goes through a DOUBLE there, which has 16 digits: 10:11:12.678 becomes 12.680, and 01:01:01.999 becomes 01:01:02.000. 0 - d has them all.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T09:06Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATETIME(3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-01 10:11:12.678'), (2, '2024-01-03 01:01:01.999')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id, -d v FROM t ORDER BY id` | 1, -20240101101112.678 / 2, -20240103010101.999 | 1, -20240101101112.68 / 2, -20240103010102 |
| 4 | A | `SELECT id, 0 - d v FROM t ORDER BY id` | 1, -20240101101112.678 / 2, -20240103010101.999 | 1, -20240101101112.678 / 2, -20240103010101.999 |

We have not found this in MySQL's manual; the proof is the run above.
