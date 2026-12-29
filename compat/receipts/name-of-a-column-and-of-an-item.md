# A view with GROUP BY x where x is a column and also what another one is called: refused once the column is gone

MySQL settles at CREATE VIEW which of the two a name is: in GROUP BY the column, in ORDER BY the item if the name stands alone. nadb looked again at each use, went over to the other one when the column was gone, and answered 10, 2 (step 6). And the order of a view was not kept: LIMIT 2 gave other rows (step 10).

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T02:45Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE g (id INT PRIMARY KEY, a INT, x INT)` | ok | ok |
| 3 | A | `INSERT INTO g VALUES (1, 10, 1), (2, 10, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `CREATE VIEW v AS SELECT a AS x, COUNT(*) n FROM g GROUP BY x` | ok | ok |
| 5 | A | `ALTER TABLE g DROP COLUMN x` | ok | ok |
| 6 | A | `SELECT * FROM v` | ERROR 1356: View 'nadb_receipt.v' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | ERROR 1356: View 'nadb_receipt.v' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them |
| 7 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT)` | ok | ok |
| 8 | A | `INSERT INTO t VALUES (1, 30), (2, 20), (3, 10)` | ok, 3 row(s) | ok, 3 row(s) |
| 9 | A | `CREATE VIEW o AS SELECT id AS a, a AS b FROM t ORDER BY b` | ok | ok |
| 10 | A | `SELECT * FROM o LIMIT 2` | 3, 10 / 2, 20 | 3, 10 / 2, 20 |

We have not found this in MySQL's manual; the proof is the run above.
