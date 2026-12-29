# A joined UPDATE matches four rows in either order and changes four or three

Two assignments use the same column. Reading wa first copies 12 into all three rows. Reading wb first can copy 13 into a row that already contains 13. Roll back between orders so each starts from the same rows. An unforced join can therefore differ in the changed count too.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit 5c17d61, 2026-12-29T23:29Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE wa (id INT PRIMARY KEY, x INT, y INT, KEY (x))` | ok | ok |
| 2 | A | `CREATE TABLE wb (id INT PRIMARY KEY, v INT)` | ok | ok |
| 3 | A | `INSERT INTO wa VALUES (1, 1, 0), (2, 1, 0), (3, 1, 13)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `INSERT INTO wb VALUES (1, 12)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `START TRANSACTION` | ok | ok |
| 6 | A | `counts: UPDATE wa STRAIGHT_JOIN wb ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1` | matched 4, changed 4 | matched 4, changed 4 |
| 7 | A | `SELECT * FROM wa ORDER BY id` | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 |
| 8 | A | `SELECT * FROM wb ORDER BY id` | 1, 13 | 1, 13 |
| 9 | A | `ROLLBACK` | ok | ok |
| 10 | A | `START TRANSACTION` | ok | ok |
| 11 | A | `counts: UPDATE wb STRAIGHT_JOIN wa ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1` | matched 4, changed 3 | matched 4, changed 3 |
| 12 | A | `SELECT * FROM wa ORDER BY id` | 1, 1, 13 / 2, 1, 13 / 3, 1, 13 | 1, 1, 13 / 2, 1, 13 / 3, 1, 13 |
| 13 | A | `SELECT * FROM wb ORDER BY id` | 1, 13 | 1, 13 |
| 14 | A | `ROLLBACK` | ok | ok |

We have not found this in MySQL's manual; the proof is the run above.
