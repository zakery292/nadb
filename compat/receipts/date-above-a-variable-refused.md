# d > @v with a text that is no date: refused

MySQL compares as texts. (With = both refuse it.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES ('2026-01-02')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SET @v = 'ab'` | ok | ok |
| 4 | A | `SELECT COUNT(*) FROM t WHERE d < @v` | ERROR 1525: Incorrect DATE value: 'ab' | 0 |
| 5 | A | `SELECT COUNT(*) FROM t WHERE d = @v` | ERROR 1525: Incorrect DATE value: 'ab' | ERROR 1525: Incorrect DATE value: 'ab' |

We have not found this in MySQL's manual; the proof is the run above.
