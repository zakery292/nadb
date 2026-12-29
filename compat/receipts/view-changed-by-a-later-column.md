# ORDER BY x + 0 in a view, x being its a + b: a column x added to the table later takes its place in MySQL

MySQL's manual: "The view definition is “frozen” at creation time and is not affected by subsequent changes to the definitions of the underlying tables." Yet MySQL looks this name up again: its SHOW CREATE VIEW goes from x to t.x (steps 5 and 9), and the rows turn round (steps 6 and 10). nadb keeps the x the view was made with. (Written as MySQL writes it, so that the two texts can be compared.)

**Claim: they differ: MySQL is wrong.** Steps that differ: 9, 10. MySQL itself gives nadb's answer of step 9 in step 5. MySQL itself gives nadb's answer of step 10 in step 6.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T03:20Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT)` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, 1, 1), (2, 0, 5), (3, 1, 0)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `CREATE VIEW v AS select `t`.`id` AS `id`,(`t`.`a` + `t`.`b`) AS `x` from `t` order by (`x` + 0)` | ok | ok |
| 5 | A | `SHOW CREATE VIEW v` | v, CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id`,(`t`.`a` + `t`.`b`) AS `x` from `t` order by (`x` + 0), utf8mb4, utf8mb4_0900_ai_ci | v, CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id`,(`t`.`a` + `t`.`b`) AS `x` from `t` order by (`x` + 0), utf8mb4, utf8mb4_0900_ai_ci |
| 6 | A | `SELECT * FROM v` | 3, 1 / 1, 2 / 2, 5 | 3, 1 / 1, 2 / 2, 5 |
| 7 | A | `ALTER TABLE t ADD COLUMN x INT` | ok | ok |
| 8 | A | `UPDATE t SET x = CASE id WHEN 1 THEN 1 WHEN 2 THEN 0 ELSE 2 END` | ok, 3 row(s) | ok, 3 row(s) |
| 9 | A | `SHOW CREATE VIEW v` | v, CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id`,(`t`.`a` + `t`.`b`) AS `x` from `t` order by (`x` + 0), utf8mb4, utf8mb4_0900_ai_ci | v, CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id`,(`t`.`a` + `t`.`b`) AS `x` from `t` order by (`t`.`x` + 0), utf8mb4, utf8mb4_0900_ai_ci |
| 10 | A | `SELECT * FROM v` | 3, 1 / 1, 2 / 2, 5 | 2, 5 / 1, 2 / 3, 1 |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/create-view.html
