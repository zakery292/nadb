# UPDATE and DELETE with tm IN (s, '10:0') where s holds no time: MySQL refuses, nadb does it

In strict mode MySQL answers 1292 and changes nothing when the column s has a text that is no time. nadb takes that text as not equal, as both do in a SELECT, and changes the rows that are equal. A program that counts on the error is not told of the bad text.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5, 6.

MySQL 8.0.46, nadb built from commit d6f5bca, 2026-12-29T03:47Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', 'abc'), (2, '11:00:00', '11:0'), (3, '12:00:00', '1:0')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN (s, '10:0') ORDER BY id` | 1 / 2 | 1 / 2 |
| 4 | A | `UPDATE t SET s = 'hit' WHERE tm IN (s, '10:0')` | ok, 2 row(s) | ERROR 1292: Truncated incorrect time value: 'abc' |
| 5 | A | `DELETE FROM t WHERE tm IN (s, '10:0')` | ok, 1 row(s) | ERROR 1292: Truncated incorrect time value: 'abc' |
| 6 | A | `SELECT * FROM t ORDER BY id` | 2, 11:00:00, hit / 3, 12:00:00, 1:0 | 1, 10:00:00, abc / 2, 11:00:00, 11:0 / 3, 12:00:00, 1:0 |

We have not found this in MySQL's manual; the proof is the run above.
