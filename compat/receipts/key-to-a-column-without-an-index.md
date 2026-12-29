# A foreign key to a column that no index of the other table begins with: MySQL refuses it, nadb makes it

MySQL: 1822, with foreign_key_checks = 0 too (step 6), and then also for the other table if that is made after the one with the key (step 9; step 7 has the index). nadb enforces such a key, but reads the whole other table for each row, and a dump of these tables does not load into MySQL. Once nadb refuses it as well, tables of nadb that have one must still open. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 2, 6, 9, 11.

MySQL 8.0.45, nadb built from commit 9835317, 2026-12-29T07:42Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, s INT, t INT, KEY st (s, t))` | ok | ok |
| 2 | A | `CREATE TABLE a (x INT, CONSTRAINT at FOREIGN KEY (x) REFERENCES p (t))` | ok | ERROR 1822: Failed to add the foreign key constraint. Missing index for constraint 'at' in the referenced table 'p' |
| 3 | A | `CREATE TABLE b (x INT, CONSTRAINT bs FOREIGN KEY (x) REFERENCES p (s))` | ok | ok |
| 4 | A | `SET foreign_key_checks = 0` | ok | ok |
| 5 | A | `CREATE TABLE late (x INT, CONSTRAINT lt FOREIGN KEY (x) REFERENCES made_later (t))` | ok | ok |
| 6 | A | `CREATE TABLE c (x INT, CONSTRAINT ct FOREIGN KEY (x) REFERENCES p (t))` | ok | ERROR 1822: Failed to add the foreign key constraint. Missing index for constraint 'ct' in the referenced table 'p' |
| 7 | A | `CREATE TABLE made_later (id INT PRIMARY KEY, t INT, KEY (t))` | ok | ok |
| 8 | A | `DROP TABLE made_later` | ok | ok |
| 9 | A | `CREATE TABLE made_later (id INT PRIMARY KEY, t INT)` | ok | ERROR 1822: Failed to add the foreign key constraint. Missing index for constraint 'lt' in the referenced table 'made_later' |
| 10 | A | `SET foreign_key_checks = 1` | ok | ok |
| 11 | A | `SHOW TABLES` | a / b / c / late / made_later / p | b / late / p |

MySQL's manual: https://dev.mysql.com/doc/refman/8.0/en/create-table-foreign-keys.html ("MySQL requires indexes on foreign keys and referenced keys")
