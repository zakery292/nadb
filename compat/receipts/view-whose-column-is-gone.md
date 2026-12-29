# A view whose column was renamed is refused, also in a subquery of UPDATE and DELETE

nadb looked for the missing name in the statement around the view: the DELETE below emptied q by q's own column v. A WITH before a statement could see into it in the same way (steps 11 and 12). Now both answer the same.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T01:50Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `CREATE TABLE q (id INT PRIMARY KEY, v INT)` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `INSERT INTO q VALUES (1, 5), (2, 6)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `CREATE VIEW pc AS SELECT id FROM p WHERE v > 0` | ok | ok |
| 6 | A | `ALTER TABLE p RENAME COLUMN v TO w` | ok | ok |
| 7 | A | `SELECT id FROM q WHERE id IN (SELECT id FROM pc)` | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them |
| 8 | A | `UPDATE q SET v = 9 WHERE id IN (SELECT id FROM pc)` | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them |
| 9 | A | `DELETE FROM q WHERE id IN (SELECT id FROM pc)` | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them |
| 10 | A | `DESCRIBE pc` | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | ERROR 1356: View 'nadb_receipt.pc' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them |
| 11 | A | `WITH c AS (SELECT id FROM p WHERE v = 5) UPDATE q SET v = 9 WHERE id IN (SELECT id FROM c)` | ERROR 1054: Unknown column 'v' in 'where clause' | ERROR 1054: Unknown column 'v' in 'where clause' |
| 12 | A | `WITH c AS (SELECT id FROM p WHERE v = 5) DELETE FROM q WHERE id IN (SELECT id FROM c)` | ERROR 1054: Unknown column 'v' in 'where clause' | ERROR 1054: Unknown column 'v' in 'where clause' |
| 13 | A | `SELECT * FROM q ORDER BY id` | 1, 5 / 2, 6 | 1, 5 / 2, 6 |

We have not found this in MySQL's manual; the proof is the run above.
