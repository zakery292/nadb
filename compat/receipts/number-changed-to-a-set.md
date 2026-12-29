# ALTER of a SMALLINT to a SET, strict: another set is stored

The number 12 is the member '12' in MySQL; nadb reads it as bits and stores two members, '12,x'.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, s SMALLINT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 12)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `ALTER TABLE t MODIFY s SET('b', 'a', '12', 'x')` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `SELECT s FROM t` | 12,x | 12 |

We have not found this in MySQL's manual; the proof is the run above.
