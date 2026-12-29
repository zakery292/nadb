# A text that is no date in a list of rows: MySQL passes over it, nadb refuses it

nadb reads (d, id) IN ((..), (..)) as d = .. AND id = .. OR ..., and = refuses the text. No wrong rows, but an error where MySQL has none. A difference of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.46, nadb built from commit eaba811, 2026-12-29T02:10Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2026-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT id FROM t WHERE (d, id) IN (('1', 1), ('2026-01-01', 1))` | ERROR 1525: Incorrect DATE value: '1' | 1 |

We have not found this in MySQL's manual; the proof is the run above.
