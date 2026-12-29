# CREATE TABLE with two columns, or two keys, of one name is refused

nadb made the table, and the value of the second column was stored as that of the first. Found by a test of nadb restore.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit 157cf1a, 2026-12-29T06:29Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a INT, A INT)` | ERROR 1060: Duplicate column name 'A' | ERROR 1060: Duplicate column name 'A' |
| 2 | A | `CREATE TABLE t (a INT, KEY k (a), KEY K (a))` | ERROR 1061: Duplicate key name 'K' | ERROR 1061: Duplicate key name 'K' |
| 3 | A | `CREATE TABLE t (a INT, KEY (a), KEY (a))` | ok | ok |
| 4 | A | `INSERT INTO t VALUES (1)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `SELECT * FROM t` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
