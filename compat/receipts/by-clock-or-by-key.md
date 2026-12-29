# The hour that is there twice when summer time ends: MySQL finds one row by an index and two without

The manual describes both answers ("the query produces different results in each case"). nadb gives one of them, the same with and without the index: a time that is written finds both moments, a join of two TIMESTAMP columns goes by the moment.

**Claim: they differ: either is allowed.** Steps that differ: 6, 8, 11. MySQL itself gives nadb's answer of step 6 in step 7. MySQL itself gives nadb's answer of step 8 in step 9. MySQL itself gives nadb's answer of step 11 in step 10.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, ts TIMESTAMP NULL, KEY (ts))` | ok | ok |
| 2 | A | `SET time_zone = '+00:00'` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '2026-10-25 00:30:00'), (2, '2026-10-25 01:30:00'), (3, '2026-10-25 02:30:00')` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `SET time_zone = 'Europe/London'` | ok | ok |
| 5 | A | `SELECT id, ts FROM t ORDER BY id` | 1, 2026-10-25 01:30:00 / 2, 2026-10-25 01:30:00 / 3, 2026-10-25 02:30:00 | 1, 2026-10-25 01:30:00 / 2, 2026-10-25 01:30:00 / 3, 2026-10-25 02:30:00 |
| 6 | A | `SELECT id FROM t WHERE ts = '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 |
| 7 | A | `SELECT id FROM t IGNORE INDEX (ts) WHERE ts = '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 / 2 |
| 8 | A | `SELECT id FROM t WHERE ts <= '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 |
| 9 | A | `SELECT id FROM t IGNORE INDEX (ts) WHERE ts <= '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 / 2 |
| 10 | A | `SELECT x.id, y.id FROM t x JOIN t y ON x.ts = y.ts ORDER BY 1, 2` | 1, 1 / 2, 2 / 3, 3 | 1, 1 / 2, 2 / 3, 3 |
| 11 | A | `SELECT x.id, y.id FROM t x IGNORE INDEX (ts) JOIN t y IGNORE INDEX (ts) ON x.ts = y.ts ORDER BY 1, 2` | 1, 1 / 2, 2 / 3, 3 | 1, 1 / 1, 2 / 2, 1 / 2, 2 / 3, 3 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/timestamp-lookups.html
