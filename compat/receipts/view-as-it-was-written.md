# SHOW CREATE VIEW and information_schema.VIEWS give the text as it was written

MySQL writes every name out. SHOW COLUMNS has no Default for a computed column of a view.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT)` | ok | ok |
| 2 | A | `CREATE VIEW v AS SELECT id, COUNT(*) c FROM t GROUP BY id` | ok | ok |
| 3 | A | `SELECT VIEW_DEFINITION FROM information_schema.VIEWS WHERE TABLE_SCHEMA = DATABASE()` | SELECT id, COUNT(*) c FROM t GROUP BY id | select `nadb_receipt`.`t`.`id` AS `id`,count(0) AS `c` from `nadb_receipt`.`t` group by `nadb_receipt`.`t`.`id` |
| 4 | A | `SHOW COLUMNS FROM v` | id, int, NO, , null,  / c, bigint, NO, , null,  | id, int, NO, , null,  / c, bigint, NO, , 0,  |

We have not found this in MySQL's manual; the proof is the run above.
