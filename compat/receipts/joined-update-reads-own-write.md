# UPDATE of two tables where one SET reads what the other writes: 12, 12, 12 or 12, 13, 13 or 13, 13, 13

The manual: "For multiple-table updates, there is no guarantee that assignments are carried out in any particular order." MySQL gives three answers to one statement, by the order of the tables (steps 7, 10 and 13); nadb gives the first or the last, also by the order they are written in. An application that needs one of them must not write it this way on either. Steps 19 and 22 start with the same rows. The order also changes how many rows MySQL reports as changed.

**Claim: they differ: either is allowed.** Steps that differ: 7. MySQL itself gives nadb's answer of step 7 in step 10.

MySQL 8.0.45, nadb built from commit e9e6f71, 2026-12-29T20:10Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE a (id INT PRIMARY KEY, x INT)` | ok | ok |
| 2 | A | `CREATE TABLE b (id INT PRIMARY KEY, aid INT, v INT)` | ok | ok |
| 3 | A | `INSERT INTO a VALUES (1, 12)` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `INSERT INTO b VALUES (1, 1, 0), (2, 1, 0), (3, 1, 0)` | ok, 3 row(s) | ok, 3 row(s) |
| 5 | A | `UPDATE a SET x = 12` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `UPDATE b JOIN a ON b.aid = a.id SET b.v = a.x, a.x = a.x + 1` | ok, 4 row(s) | ok, 4 row(s) |
| 7 | A | `SELECT * FROM b ORDER BY id` | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 | 1, 1, 12 / 2, 1, 13 / 3, 1, 13 |
| 8 | A | `UPDATE a SET x = 12` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `UPDATE b STRAIGHT_JOIN a ON b.aid = a.id SET b.v = a.x, a.x = a.x + 1` | ok, 4 row(s) | ok, 4 row(s) |
| 10 | A | `SELECT * FROM b ORDER BY id` | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 |
| 11 | A | `UPDATE a SET x = 12` | ok, 1 row(s) | ok, 1 row(s) |
| 12 | A | `UPDATE a STRAIGHT_JOIN b ON b.aid = a.id SET b.v = a.x, a.x = a.x + 1` | ok, 4 row(s) | ok, 4 row(s) |
| 13 | A | `SELECT * FROM b ORDER BY id` | 1, 1, 13 / 2, 1, 13 / 3, 1, 13 | 1, 1, 13 / 2, 1, 13 / 3, 1, 13 |
| 14 | A | `CREATE TABLE wa (id INT PRIMARY KEY, x INT, y INT, KEY (x))` | ok | ok |
| 15 | A | `CREATE TABLE wb (id INT PRIMARY KEY, v INT)` | ok | ok |
| 16 | A | `INSERT INTO wa VALUES (1,1,2),(2,1,2),(3,1,2)` | ok, 3 row(s) | ok, 3 row(s) |
| 17 | A | `INSERT INTO wb VALUES (1,1),(2,2),(3,3)` | ok, 3 row(s) | ok, 3 row(s) |
| 18 | A | `BEGIN` | ok | ok |
| 19 | A | `counts: UPDATE wa STRAIGHT_JOIN wb ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1` | matched 4, changed 4 | matched 4, changed 4 |
| 20 | A | `ROLLBACK` | ok | ok |
| 21 | A | `BEGIN` | ok | ok |
| 22 | A | `counts: UPDATE wb STRAIGHT_JOIN wa ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1` | matched 4, changed 1 | matched 4, changed 1 |
| 23 | A | `ROLLBACK` | ok | ok |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/update.html
