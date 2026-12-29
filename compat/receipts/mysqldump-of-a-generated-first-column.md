# MySQL cannot read its own dump of a table whose first column is generated

Without --extended-insert mysqldump 8.0.46 writes `INSERT INTO f (y) VALUES (,1)` for such a table. Both refuse that with 1064, so the rows are missing: dump it with --extended-insert (the default). nadb restore names the table.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit a137a91, 2026-12-29T04:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE f (x INT GENERATED ALWAYS AS (y + 1) VIRTUAL, y INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO `f` (`y`) VALUES (,1)` | ERROR 1064: at byte 30: expected an expression (near ",1)") | ERROR 1064: You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near ',1)' at line 1 |
| 3 | A | `INSERT INTO `f` (`y`) VALUES (1)` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `SELECT * FROM f` | 2, 1 | 2, 1 |

We have not found this in MySQL's manual; the proof is the run above.
