# UPDATE of two tables where one SET reads what the other writes: 12, 12, 12 or 12, 13, 13 or 13, 13, 13

The manual: "For multiple-table updates, there is no guarantee that assignments are carried out in any particular order." MySQL gives three answers to one statement, by the order it takes the tables in (steps 7, 10 and 13), and its optimizer chooses that: with 600 other rows in a, which no row of b belongs to, the same statement gives the answer of step 10 without a hint (step 17). The order of the SETs, or a key on b.aid, changed nothing when we tried. nadb gives the first or the last, by the order the tables are written in. An application that needs one of them must not write it this way on either.

**Claim: they differ: either is allowed.** Steps that differ: 7. MySQL itself gives nadb's answer of step 7 in step 10. MySQL itself gives nadb's answer of step 7 in step 17.

MySQL 8.0.45, nadb built from commit 4a82710, 2026-12-29T08:01Z. Made by `compat/receipts.js`, not by hand.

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
| 14 | A | `UPDATE a SET x = 12` | ok, 1 row(s) | ok, 1 row(s) |
| 15 | A | `INSERT INTO a (id, x) WITH RECURSIVE n AS (SELECT 100 i UNION ALL SELECT i + 1 FROM n WHERE i < 700) SELECT i, 12 FROM n` | ok, 601 row(s) | ok, 601 row(s) |
| 16 | A | `UPDATE b JOIN a ON b.aid = a.id SET b.v = a.x, a.x = a.x + 1` | ok, 4 row(s) | ok, 4 row(s) |
| 17 | A | `SELECT * FROM b ORDER BY id` | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/update.html
