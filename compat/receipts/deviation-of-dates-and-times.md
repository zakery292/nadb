# STDDEV, VARIANCE, BIT_AND, BIT_OR of a DATE or TIME: wrong numbers

MySQL takes a date for 20240101 and a time for 100000, as SUM and AVG do on both. nadb takes the digits up to the first - or :, so every date of one year is the same number and STDDEV is 0. Found while looking at AVG of a TIME.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5, 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '2024-01-01'), (2, '10:00:01', '2024-01-02'), (3, '11:00:01', '2024-01-04')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT SUM(tm), SUM(d) FROM t` | 310002, 60720307 | 310002, 60720307 |
| 4 | A | `SELECT ROUND(STDDEV(tm), 3), ROUND(STDDEV(d), 3) FROM t` | 0.471, 0 | 4714.281, 1.247 |
| 5 | A | `SELECT ROUND(VAR_SAMP(d), 3) FROM t` | 0 | 2.333 |
| 6 | A | `SELECT BIT_AND(tm), BIT_OR(d) FROM t` | 10, 2024 | 99488, 20240111 |

We have not found this in MySQL's manual; the proof is the run above.
