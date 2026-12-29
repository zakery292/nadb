# A column that is equal to the grouped one only by USING: nadb answers what MySQL refuses

Through a RIGHT JOIN a.v is NULL for some rows and not for others, so a group has no one value: MySQL is right to refuse. The other two are names that MySQL does not know in HAVING.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5, 6.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE a (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `CREATE TABLE b (id INT PRIMARY KEY, v INT)` | ok | ok |
| 3 | A | `INSERT INTO a VALUES (1, 5)` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `INSERT INTO b VALUES (1, 5), (2, 5)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT a.v, COUNT(*) FROM a RIGHT JOIN b USING (id, v) GROUP BY b.v` | 5, 2 | ERROR 1055: Expression #1 of SELECT list is not in GROUP BY clause and contains nonaggregated column 'nadb_receipt.a.v' which is not functionally dependent on columns in GROUP BY clause; this is incompatible with sql_mode=only_full_group_by |
| 6 | A | `SELECT b.v, COUNT(*) FROM a JOIN b USING (id, v) GROUP BY id, v HAVING a.v > 1` | 5, 1 | ERROR 1054: Unknown column 'a.v' in 'having clause' |

We have not found this in MySQL's manual; the proof is the run above.
