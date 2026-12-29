# LEFT(s, '2x'), ROUND(n, '2x'), FROM_DAYS(s): the integer a text begins with

nadb read 0 from a text that is not a number to its end, so LEFT('abc', '2x') was empty and FROM_DAYS('738000 x') the zero date, without a warning, until 29 December 2026. Our tests had such texts in sums and CAST only. (MySQL warns twice for LEFT, nadb once.)

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T09:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2x'), (2, ' 1.9'), (3, 'x'), (4, '-1e3')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `SELECT LEFT('abc', s), SUBSTR('abc', s), INSERT('abcd', 1, s, 'x'), REPEAT('a', s) FROM t ORDER BY id` | ab, bc, xcd, aa / a, abc, xbcd, a / , , xabcd,  / , c, x,  | ab, bc, xcd, aa / a, abc, xbcd, a / , , xabcd,  / , c, x,  |
| 4 | A | `SELECT SUBSTRING_INDEX('a.b.c', '.', s), WEEK('2023-01-01', s), MAKEDATE(2024, s), MAKETIME(s, 1, 1) FROM t ORDER BY id` | a.b, 1, 2024-01-02, 02:01:01 / a, 0, 2024-01-01, 01:01:01 / , 1, null, 00:01:01 / c, 52, null, -01:01:01 | a.b, 1, 2024-01-02, 02:01:01 / a, 0, 2024-01-01, 01:01:01 / , 1, null, 00:01:01 / c, 52, null, -01:01:01 |
| 5 | A | `SELECT FROM_DAYS('738000 x'), LEFT('abc', 2.5e0)` | 2020-07-29, ab | 2020-07-29, ab |
| 6 | A | `SHOW WARNINGS` | Warning, 1292, Truncated incorrect INTEGER value: '738000 x' | Warning, 1292, Truncated incorrect INTEGER value: '738000 x' |

We have not found this in MySQL's manual; the proof is the run above.
