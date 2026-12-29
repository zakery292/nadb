# A date or time where a number is wanted: STDDEV, BIT_OR, d & 255, WHERE tm, SIN(d), SUM(tm) OVER ()

It is 20240101, and a time 100000. nadb took the digits up to the first - or : until 29 December 2026: every date of one year was the same number, STDDEV was 0, and WHERE tm left out 00:05:00. We had this for STDDEV only; it was so wherever a function, an operator or a condition takes a number. Our tests gave numbers to such functions, and dates to functions of dates.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T08:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, d DATE, d3 DATETIME(3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '2024-01-01', '2024-01-01 10:11:12.678'), (2, '00:05:00', '2024-01-02', '2024-01-31 23:59:59.5'), (3, '11:00:01', '2024-01-04', '2024-01-04')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT SUM(tm), SUM(d) FROM t` | 210501, 60720307 | 210501, 60720307 |
| 4 | A | `SELECT ROUND(STDDEV(tm), 3), ROUND(STDDEV(d), 3) FROM t` | 49430.916, 1.247 | 49430.916, 1.247 |
| 5 | A | `SELECT ROUND(VAR_SAMP(d), 3) FROM t` | 2.333 | 2.333 |
| 6 | A | `SELECT BIT_AND(tm), BIT_OR(d) FROM t` | 160, 20240111 | 160, 20240111 |
| 7 | A | `SELECT d & 255, d3 \| 0, ~d, CAST(d3 AS SIGNED) FROM t ORDER BY id` | 229, 20240101101113, 18446744073689311514, 20240101101113 / 230, 20240201000000, 18446744073689311513, 20240201000000 / 232, 20240104000000, 18446744073689311511, 20240104000000 | 229, 20240101101113, 18446744073689311514, 20240101101113 / 230, 20240201000000, 18446744073689311513, 20240201000000 / 232, 20240104000000, 18446744073689311511, 20240104000000 |
| 8 | A | `SELECT id FROM t WHERE tm ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |
| 9 | A | `SELECT IF(tm, 1, 0), NOT tm, tm IS TRUE FROM t WHERE id = 2` | 1, 0, 1 | 1, 0, 1 |
| 10 | A | `SELECT id, SUM(tm) OVER (ORDER BY id) s, BIT_OR(d) OVER (ORDER BY id) b FROM t` | 1, 100000, 20240101 / 2, 100500, 20240103 / 3, 210501, 20240111 | 1, 100000, 20240101 / 2, 100500, 20240103 / 3, 210501, 20240111 |
| 11 | A | `SELECT ROUND(SIN(d), 6), FORMAT(tm, 1), LEFT('abc', tm), INTERVAL(tm, 5, 1000) FROM t WHERE id = 1` | 0.697397, 100,000.0, abc, 2 | 0.697397, 100,000.0, abc, 2 |
| 12 | A | `SELECT (SELECT MAX(tm) FROM t) + 0 v` | 110001 | 110001 |

We have not found this in MySQL's manual; the proof is the run above.
