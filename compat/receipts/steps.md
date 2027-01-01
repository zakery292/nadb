# The receipts, step by step

Made by `compat/receipts.js`, not by hand. The overview: [README.md](README.md).

<a id="kept-statement-alter"></a>
## A prepared statement keeps the type its value had, also after ALTER TABLE

Prepared against an INT column, `v = ?` with the text 007 goes on comparing as a number when the column has become text: it finds and CHANGES the row with 7 as well as the one with 007. The same text sent as a plain statement finds only 007. A reviewer reported this as silent corruption by nadb.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v INT, hit INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7, 0), (2, 8, 0)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare find: SELECT id FROM t WHERE v = ? ORDER BY id` | ok | ok |
| 4 | A | `prepare mark: UPDATE t SET hit = hit + 1 WHERE v = ?` | ok | ok |
| 5 | A | `execute find ["007"]` | 1 | 1 |
| 6 | A | `execute mark ["007"]` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | B | `UPDATE t SET hit = 0` | ok, 2 row(s) | ok, 2 row(s) |
| 8 | B | `ALTER TABLE t MODIFY v VARCHAR(16)` | ok, 2 row(s) | ok, 2 row(s) |
| 9 | B | `UPDATE t SET v = '007' WHERE id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `execute find ["007"]` | 1 / 2 | 1 / 2 |
| 11 | A | `SELECT id FROM t WHERE v = '007' ORDER BY id` | 2 | 2 |
| 12 | A | `execute mark ["007"]` | ok, 2 row(s) | ok, 2 row(s) |
| 13 | A | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |

<a id="lost-update-default-level"></a>
## Two transfers at the default isolation level lose an update

Both sessions read the balances, work out new ones and write them. At REPEATABLE READ, the default, the second overwrites the first and money appears from nowhere (300 becomes 310). An outside review found it with our bank test.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, n INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 100), (2, 100), (3, 100)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `BEGIN` | ok | ok |
| 4 | A | `SELECT * FROM t ORDER BY id` | 1, 100 / 2, 100 / 3, 100 | 1, 100 / 2, 100 / 3, 100 |
| 5 | B | `BEGIN` | ok | ok |
| 6 | B | `SELECT * FROM t ORDER BY id` | 1, 100 / 2, 100 / 3, 100 | 1, 100 / 2, 100 / 3, 100 |
| 7 | A | `UPDATE t SET n = 90 WHERE id = 1` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `UPDATE t SET n = 110 WHERE id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `COMMIT` | ok | ok |
| 10 | B | `UPDATE t SET n = 80 WHERE id = 1` | ok, 1 row(s) | ok, 1 row(s) |
| 11 | B | `UPDATE t SET n = 120 WHERE id = 3` | ok, 1 row(s) | ok, 1 row(s) |
| 12 | B | `COMMIT` | ok | ok |
| 13 | A | `SELECT * FROM t ORDER BY id` | 1, 80 / 2, 110 / 3, 120 | 1, 80 / 2, 110 / 3, 120 |
| 14 | A | `SELECT SUM(n) FROM t` | 310 | 310 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/innodb-consistent-read.html (the snapshot holds for SELECT, not for what UPDATE meets); FOR UPDATE: https://dev.mysql.com/doc/refman/9.7/en/innodb-locking-reads.html

<a id="alter-view-keeps-its-definer"></a>
## ALTER VIEW keeps the definer, the SQL SECURITY and the ALGORITHM it does not name

A view reads with the rights of its definer, or, with SQL SECURITY INVOKER, of who asks. Before the repair a plain ALTER VIEW made it one of whoever altered it, with SQL SECURITY DEFINER: after an administrator altered it, everyone who may read the view read with his rights. CREATE OR REPLACE VIEW does start anew, in both.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT)` | ok | ok |
| 2 | A | `CREATE ALGORITHM = TEMPTABLE DEFINER = 'someone'@'%' SQL SECURITY INVOKER VIEW v AS SELECT id FROM t` | ok | ok |
| 3 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, INVOKER, NONE, NO | someone@%, INVOKER, NONE, NO |
| 4 | A | `ALTER VIEW v AS SELECT x FROM t` | ok | ok |
| 5 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, INVOKER, NONE, NO | someone@%, INVOKER, NONE, NO |
| 6 | A | `ALTER SQL SECURITY DEFINER VIEW v AS SELECT x FROM t` | ok | ok |
| 7 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, DEFINER, NONE, NO | someone@%, DEFINER, NONE, NO |
| 8 | A | `ALTER ALGORITHM = MERGE DEFINER = 'another'@'%' VIEW v AS SELECT id FROM t` | ok | ok |
| 9 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | another@%, DEFINER, NONE, YES | another@%, DEFINER, NONE, YES |
| 10 | A | `ALTER DEFINER = CURRENT_USER VIEW v AS SELECT x FROM t` | ok | ok |
| 11 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | the one logged in, DEFINER, NONE, YES | the one logged in, DEFINER, NONE, YES |
| 12 | A | `CREATE OR REPLACE DEFINER = 'someone'@'%' SQL SECURITY INVOKER VIEW v AS SELECT x FROM t WITH CASCADED CHECK OPTION` | ok | ok |
| 13 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | someone@%, INVOKER, CASCADED, YES | someone@%, INVOKER, CASCADED, YES |
| 14 | A | `CREATE OR REPLACE VIEW v AS SELECT x FROM t` | ok | ok |
| 15 | A | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | the one logged in, DEFINER, NONE, YES | the one logged in, DEFINER, NONE, YES |

<a id="names-given-twice"></a>
## CREATE TABLE with two columns, or two keys, of one name is refused

nadb made the table, and the value of the second column was stored as that of the first. Found by a test of nadb restore.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a INT, A INT)` | ERROR 1060: Duplicate column name 'A' | ERROR 1060: Duplicate column name 'A' |
| 2 | A | `CREATE TABLE t (a INT, KEY k (a), KEY K (a))` | ERROR 1061: Duplicate key name 'K' | ERROR 1061: Duplicate key name 'K' |
| 3 | A | `CREATE TABLE t (a INT, KEY (a), KEY (a))` | ok | ok |
| 4 | A | `INSERT INTO t VALUES (1)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `SELECT * FROM t` | 1 | 1 |

<a id="date-into-bigint-refused"></a>
## A date or time set into a BIGINT, DOUBLE or DECIMAL is stored as a number

Both write 2024-01-01 10:11:12 as 20240101101112, and refuse it where the column is too small (1264). nadb up to 0.1.5 gave an error and changed nothing.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a BIGINT, b DOUBLE, d DECIMAL(20,2), c DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1, '2024-01-01 10:11:12')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `UPDATE t SET a = c` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `UPDATE t SET b = c` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `UPDATE t SET d = c` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT * FROM t` | 20240101101112, 20240101101112, 20240101101112.00, 2024-01-01 10:11:12 | 20240101101112, 20240101101112, 20240101101112.00, 2024-01-01 10:11:12 |
| 7 | A | `CREATE TABLE u (i INT, s SMALLINT, b BIGINT, f DOUBLE, m DECIMAL(20,2), d DATE, h TIME(3), c DATETIME)` | ok | ok |
| 8 | A | `INSERT INTO u VALUES (1, 1, 1, 1, 1, '2024-01-01', '-01:02:03.567', '2024-01-01 10:11:12')` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `UPDATE u SET i = d, b = d, f = d, m = d` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `SELECT * FROM u` | 20240101, 1, 20240101, 20240101, 20240101.00, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 | 20240101, 1, 20240101, 20240101, 20240101.00, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 |
| 11 | A | `UPDATE u SET i = h, s = h, b = h, f = h, m = h` | ok, 1 row(s) | ok, 1 row(s) |
| 12 | A | `SELECT * FROM u` | -10204, -10204, -10204, -10203.567, -10203.57, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 | -10204, -10204, -10204, -10203.567, -10203.57, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 |
| 13 | A | `UPDATE u SET i = c` | ERROR 1264: Out of range value for column 'i' at row 1 | ERROR 1264: Out of range value for column 'i' at row 1 |
| 14 | A | `UPDATE u SET s = d` | ERROR 1264: Out of range value for column 's' at row 1 | ERROR 1264: Out of range value for column 's' at row 1 |
| 15 | A | `SELECT * FROM u` | -10204, -10204, -10204, -10203.567, -10203.57, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 | -10204, -10204, -10204, -10203.567, -10203.57, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 |

<a id="float-shown-with-more-digits"></a>
## FLOAT is shown with six digits

The last step shows that more digits are stored, and a prepared statement gets them all. nadb up to 0.1.5 showed as many digits as tell the number apart from its neighbours.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 4.134917993754883E8), (2, 1234.5678)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT a FROM t ORDER BY id` | 413492000 / 1234.57 | 413492000 / 1234.57 |
| 4 | A | `prepare all: SELECT a FROM t ORDER BY id` | ok | ok |
| 5 | A | `execute all []` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |
| 6 | A | `SELECT a + 0e0 FROM t ORDER BY id` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |

<a id="float-as-text"></a>
## FLOAT made into text: 0.1 stays 0.1

In CONCAT, CAST AS CHAR and GROUP_CONCAT. nadb up to 0.1.5 gave the digits of the stored number as a DOUBLE, 0.10000000149011612.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (0.1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT CONCAT(a) FROM t` | 0.1 | 0.1 |
| 4 | A | `SELECT CAST(a AS CHAR) FROM t` | 0.1 | 0.1 |
| 5 | A | `SELECT GROUP_CONCAT(a) FROM t` | 0.1 | 0.1 |
| 6 | A | `SELECT a = 0.1, CONCAT(a) = '0.1' FROM t` | 0, 1 | 0, 1 |

<a id="float-with-decimals-not-rounded"></a>
## FLOAT(10,3) is rounded to three decimals when it is stored

nadb up to 0.1.5 kept more than the column was made for. Rows written then keep their value.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT(10,3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1234.56789)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT a FROM t` | 1234.568 | 1234.568 |
| 4 | A | `SELECT a + 0e0 FROM t` | 1234.5679931640625 | 1234.5679931640625 |
| 5 | A | `SELECT COUNT(*) FROM t WHERE a + 0e0 > 1234.5679` | 1 | 1 |

<a id="json-last-digit"></a>
## A number in a JSON text is read to its last digit

MySQL 8 read 25e119 as its neighbour.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT CAST(CAST('25e119' AS JSON) AS CHAR), CAST(CAST('18446744073719551615' AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.5e120, 1.844674407371955e19 |
| 2 | A | `SELECT CAST(CAST(25e119 AS JSON) AS CHAR), CAST(CAST(18446744073719551615e0 AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.5e120, 1.844674407371955e19 |

<a id="extreme-of-equal-texts"></a>
## MIN and MAX of texts that are equal ('a' and 'a ', 'b' and 'B')

Two texts that are equal in the collation are both the largest. MySQL shows one by the index and the other without.

**Claim: they differ: either is allowed.** Steps that differ: 3, 7. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 7 in step 8.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARCHAR(5) COLLATE utf8mb4_bin, KEY (b))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'a '), (2, 'a')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT HEX(MIN(b)), HEX(MAX(b)) FROM t` | 6120, 6120 | 6120, 61 |
| 4 | A | `SELECT HEX(MIN(b)), HEX(MAX(b)) FROM t IGNORE INDEX (b)` | 6120, 6120 | 6120, 6120 |
| 5 | A | `CREATE TABLE u (id INT PRIMARY KEY, b VARCHAR(5), KEY (b))` | ok | ok |
| 6 | A | `INSERT INTO u VALUES (1, 'B'), (2, 'b'), (3, 'a'), (4, 'A')` | ok, 4 row(s) | ok, 4 row(s) |
| 7 | A | `SELECT MIN(b), MAX(b) FROM u` | a, B | a, b |
| 8 | A | `SELECT MIN(b), MAX(b) FROM u IGNORE INDEX (b)` | a, B | a, B |

<a id="children-go-first"></a>
## DELETE of parent and child in one statement: MySQL refuses or not, by the order its optimizer takes the tables in

nadb deletes the rows of the child first and always succeeds. MySQL deletes such a pair in step 5, where STRAIGHT_JOIN gives the order, and refuses the next one in step 6. The manual: "the MySQL optimizer might process tables in an order that differs from that of their parent/child relationship. In this case, the statement fails and rolls back."

**Claim: they differ: either is allowed.** Steps that differ: 6. MySQL itself gives nadb's answer of step 6 in step 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `CREATE TABLE c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p (id))` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1), (2)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `INSERT INTO c VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `DELETE p, c FROM c STRAIGHT_JOIN p ON c.pid = p.id WHERE p.id = 2` | ok, 2 row(s) | ok, 2 row(s) |
| 6 | A | `DELETE p, c FROM p JOIN c ON c.pid = p.id WHERE p.id = 1` | ok, 2 row(s) | ERROR 1451: Cannot delete or update a parent row: a foreign key constraint fails (`nadb_receipt`.`c`, CONSTRAINT `c_ibfk_1` FOREIGN KEY (`pid`) REFERENCES `p` (`id`)) |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/delete.html

<a id="joined-update-count"></a>
## A joined UPDATE matches four rows in either order and changes four or three

Two assignments use the same column. Reading wa first copies 12 into all three rows. Reading wb first can copy 13 into a row that already contains 13. Roll back between orders so each starts from the same rows. An unforced join can therefore differ in the changed count too.

**Claim: the same on both.** Steps that differ: none.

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

<a id="joined-update-reads-own-write"></a>
## UPDATE of two tables where one SET reads what the other writes: 12, 12, 12 or 12, 13, 13 or 13, 13, 13

The manual: "For multiple-table updates, there is no guarantee that assignments are carried out in any particular order." MySQL gives three answers to one statement, by the order of the tables (steps 7, 10 and 13); nadb gives the first or the last, also by the order they are written in. An application that needs one of them must not write it this way on either. Steps 19 and 22 start with the same rows. The order also changes how many rows MySQL reports as changed.

**Claim: they differ: either is allowed.** Steps that differ: 7. MySQL itself gives nadb's answer of step 7 in step 10.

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

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/update.html

<a id="by-clock-or-by-key"></a>
## The hour that is there twice when summer time ends: MySQL finds one row by an index and two without

The manual describes both answers ("the query produces different results in each case"). nadb gives one of them, the same with and without the index: a time that is written finds both moments, a join of two TIMESTAMP columns goes by the moment.

**Claim: they differ: either is allowed.** Steps that differ: 6, 8, 11. MySQL itself gives nadb's answer of step 6 in step 7. MySQL itself gives nadb's answer of step 8 in step 9. MySQL itself gives nadb's answer of step 11 in step 10.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, ts TIMESTAMP NULL, KEY (ts))` | ok | ok |
| 2 | A | `SET time_zone = '+00:00'` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '2026-10-25 00:30:00'), (2, '2026-10-25 01:30:00'), (3, '2026-10-25 02:30:00')` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `SET time_zone = 'Europe/London'` | ok | ok |
| 5 | A | `SELECT id, ts FROM t ORDER BY id` | 1, 2026-10-25 01:30:00 / 2, 2026-10-25 01:30:00 / 3, 2026-10-25 02:30:00 | 1, 2026-10-25 01:30:00 / 2, 2026-10-25 01:30:00 / 3, 2026-10-25 02:30:00 |
| 6 | A | `SELECT id FROM t WHERE ts = '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 |
| 7 | A | `SELECT id FROM t IGNORE INDEX (ts) WHERE ts = '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 / 2 |
| 8 | A | `SELECT id FROM t WHERE ts <= '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 |
| 9 | A | `SELECT id FROM t IGNORE INDEX (ts) WHERE ts <= '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 / 2 |
| 10 | A | `SELECT x.id, y.id FROM t x JOIN t y ON x.ts = y.ts ORDER BY 1, 2` | 1, 1 / 2, 2 / 3, 3 | 1, 1 / 2, 2 / 3, 3 |
| 11 | A | `SELECT x.id, y.id FROM t x IGNORE INDEX (ts) JOIN t y IGNORE INDEX (ts) ON x.ts = y.ts ORDER BY 1, 2` | 1, 1 / 2, 2 / 3, 3 | 1, 1 / 1, 2 / 2, 1 / 2, 2 / 3, 3 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/timestamp-lookups.html

<a id="key-to-a-column-without-an-index"></a>
## A foreign key to a column that no index of the other table begins with: MySQL refuses it, nadb makes it

MySQL: 1822, with foreign_key_checks = 0 too (step 6), and then also for the other table if that is made after the one with the key (step 9; step 7 has the index). nadb enforces such a key, but reads the whole other table for each row, and a dump of these tables does not load into MySQL. Once nadb refuses it as well, tables of nadb that have one must still open. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 2, 3, 6, 7, 8, 9, 11.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, s INT, t INT, KEY st (s, t))` | ok | ok |
| 2 | A | `CREATE TABLE a (x INT, CONSTRAINT at FOREIGN KEY (x) REFERENCES p (t))` | ok | ERROR 6125: Failed to add the foreign key constraint. Missing unique key for constraint 'at' in the referenced table 'p' |
| 3 | A | `CREATE TABLE b (x INT, CONSTRAINT bs FOREIGN KEY (x) REFERENCES p (s))` | ok | ERROR 6125: Failed to add the foreign key constraint. Missing unique key for constraint 'bs' in the referenced table 'p' |
| 4 | A | `SET foreign_key_checks = 0` | ok | ok |
| 5 | A | `CREATE TABLE late (x INT, CONSTRAINT lt FOREIGN KEY (x) REFERENCES made_later (t))` | ok | ok |
| 6 | A | `CREATE TABLE c (x INT, CONSTRAINT ct FOREIGN KEY (x) REFERENCES p (t))` | ok | ERROR 6125: Failed to add the foreign key constraint. Missing unique key for constraint 'ct' in the referenced table 'p' |
| 7 | A | `CREATE TABLE made_later (id INT PRIMARY KEY, t INT, KEY (t))` | ok | ERROR 6125: Failed to add the foreign key constraint. Missing unique key for constraint 'lt' in the referenced table 'made_later' |
| 8 | A | `DROP TABLE made_later` | ok | ERROR 1051: Unknown table 'nadb_receipt.made_later' |
| 9 | A | `CREATE TABLE made_later (id INT PRIMARY KEY, t INT)` | ok | ERROR 6125: Failed to add the foreign key constraint. Missing unique key for constraint 'lt' in the referenced table 'made_later' |
| 10 | A | `SET foreign_key_checks = 1` | ok | ok |
| 11 | A | `SHOW TABLES` | a / b / c / late / made_later / p | late / p |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/create-table-foreign-keys.html ("MySQL requires indexes on foreign keys and referenced keys")

<a id="alter-loses-a-key"></a>
## DROP COLUMN a, ADD COLUMN a in one ALTER: the keys of the old column are left to the new one, a UNIQUE one too

nadb dropped them without a word until 29 December 2026: the UNIQUE key no longer held, and a value was stored twice.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ua (a), KEY kab (b, a))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1), (2, 2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `ALTER TABLE t DROP COLUMN a, ADD COLUMN a INT` | ok | ok |
| 4 | A | `SELECT INDEX_NAME, SEQ_IN_INDEX, COLUMN_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() ORDER BY 1, 2` | kab, 1, b / kab, 2, a / PRIMARY, 1, id / ua, 1, a | kab, 1, b / kab, 2, a / PRIMARY, 1, id / ua, 1, a |
| 5 | A | `INSERT INTO t VALUES (3, 3, 7), (4, 4, 7)` | ERROR 1062: Duplicate entry '7' for key 't.ua' | ERROR 1062: Duplicate entry '7' for key 't.ua' |
| 6 | A | `SELECT id, a FROM t ORDER BY id` | 1, null / 2, null | 1, null / 2, null |

<a id="prepared-keeps-the-database"></a>
## A prepared statement after USE stays in the database it was prepared in

Until 29 December 2026 nadb looked its tables up in the present database, and the UPDATE changed the row of a table it was not made for (steps 9 to 11).

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, n INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `CREATE DATABASE IF NOT EXISTS {db}_two` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `CREATE TABLE {db}_two.t (id INT PRIMARY KEY, n INT)` | ok | ok |
| 5 | A | `INSERT INTO {db}_two.t VALUES (1, 100)` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `prepare add: UPDATE t SET n = n + 1 WHERE id = ?` | ok | ok |
| 7 | A | `PREPARE look FROM 'SELECT n FROM t'` | ok | ok |
| 8 | A | `USE {db}_two` | ok | ok |
| 9 | A | `execute add [1]` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `EXECUTE look` | 2 | 2 |
| 11 | A | `SELECT 'first', n FROM {db}.t UNION ALL SELECT 'two', n FROM {db}_two.t` | first, 2 / two, 100 | first, 2 / two, 100 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/prepare.html

<a id="create-table-as-types"></a>
## CREATE TABLE ... AS SELECT makes columns of other types: TEXT for a number, a time or a VARCHAR

We called the type of a computed column a matter of the answer only. It is stored: a new table has it for good. A TEXT column sorts and compares as text (step 5: 10 before 9). Without rows, whole numbers become TEXT as well.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 5, 8, 10, 13.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, i INT, u INT UNSIGNED, m DECIMAL(9,2), s VARCHAR(9), tm TIME, t3 TIME(3), d DATE)` | ok | ok |
| 2 | A | `CREATE TABLE a AS SELECT i + 1 plus, COUNT(*) n, m * 2 twice, CONCAT(s, 1) joined, NULL nothing FROM t GROUP BY id` | ok | ok |
| 3 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'a' ORDER BY ORDINAL_POSITION` | plus, text / n, text / twice, decimal(65,2) / joined, text / nothing, text | plus, bigint / n, bigint / twice, decimal(10,2) / joined, varchar(11) / nothing, varbinary(0) |
| 4 | A | `INSERT INTO a (plus) VALUES (9), (10)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT plus FROM a ORDER BY plus` | 10 / 9 | 9 / 10 |
| 6 | A | `INSERT INTO t VALUES (1, 1, 1, 1.5, 'x', '10:00:00', '10:00:00.5', '2024-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `CREATE TABLE b AS SELECT u + 1 plus, COALESCE(u, 1) either, SUM(i) total, AVG(i) mean, CONCAT(s, 1) joined, LENGTH(s) len, i = 1 same, COALESCE(tm, '1:0') tm_or, COALESCE(d, 20240915) d_or FROM t GROUP BY id` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'b' ORDER BY ORDINAL_POSITION` | plus, bigint / either, bigint / total, decimal(65,0) / mean, decimal(65,4) / joined, text / len, bigint / same, bigint / tm_or, text / d_or, text | plus, int unsigned / either, int / total, decimal(32,0) / mean, decimal(14,4) / joined, varchar(11) / len, int / same, int / tm_or, varchar(10) / d_or, varchar(10) |
| 9 | A | `CREATE TABLE c AS SELECT tm FROM t UNION SELECT t3 FROM t` | ok, 2 row(s) | ok, 2 row(s) |
| 10 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'c'` | tm, text | tm, time(3) |
| 11 | A | `SET @n = 1.5` | ok | ok |
| 12 | A | `CREATE TABLE d AS SELECT @n v, @n + 1 w` | ok, 1 row(s) | ok, 1 row(s) |
| 13 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'd' ORDER BY ORDINAL_POSITION` | v, decimal(65,1) / w, decimal(65,1) | v, decimal(65,30) / w, decimal(65,30) |

<a id="sum-of-doubles"></a>
## SUM of DOUBLEs: 1 where MySQL gives 0

nadb adds without rounding in between, MySQL adds one by one. For 1e16, 1, -1e16 that is 1 or 0, not a matter of the last digit; `SUM(f) = 0.6e0` has another answer too, and CREATE TABLE AS stores the other number. We had this as "accepted" because ours is nearer to the true sum. An application gets another number all the same. (The AVG of the first three is not exact in nadb either: 0.19999999999999998.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 7, 9.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, f DOUBLE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 0.1), (2, 0.2), (3, 0.3)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT SUM(f), AVG(f) FROM t` | 0.6, 0.19999999999999998 | 0.6000000000000001, 0.20000000000000004 |
| 4 | A | `SELECT SUM(f) = 0.6e0 FROM t` | 1 | 0 |
| 5 | A | `DELETE FROM t` | ok, 3 row(s) | ok, 3 row(s) |
| 6 | A | `INSERT INTO t VALUES (1, 1e16), (2, 1), (3, -1e16)` | ok, 3 row(s) | ok, 3 row(s) |
| 7 | A | `SELECT SUM(f) FROM t` | 1 | 0 |
| 8 | A | `CREATE TABLE u AS SELECT SUM(f) s FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `SELECT s FROM u` | 1 | 0 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/problems-with-float.html

<a id="replace-with-ids-given-and-made"></a>
## The id after a REPLACE whose rows partly bring their own

MySQL sets ids aside for the statement, and a row that has to delete another one first uses up two. nadb gave the rows of the REPLACE the same ids, but the next INSERT another one than MySQL, until 29 December 2026. No id was given twice.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (k INT PRIMARY KEY, id INT AUTO_INCREMENT UNIQUE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 2)` | ok, 2 row(s), insert id 2 | ok, 2 row(s), insert id 2 |
| 3 | A | `REPLACE INTO t (id, k) VALUES (NULL, 6), (12, 6), (NULL, 2)` | ok, 5 row(s), insert id 3 | ok, 5 row(s), insert id 3 |
| 4 | A | `SELECT LAST_INSERT_ID()` | 3 | 3 |
| 5 | A | `INSERT INTO t (k) VALUES (50)` | ok, 1 row(s), insert id 15 | ok, 1 row(s), insert id 15 |
| 6 | A | `SELECT LAST_INSERT_ID()` | 15 | 15 |
| 7 | A | `SELECT * FROM t ORDER BY k` | 1, 1 / 2, 13 / 6, 12 / 50, 15 | 1, 1 / 2, 13 / 6, 12 / 50, 15 |

<a id="mysqldump-of-a-generated-first-column"></a>
## MySQL cannot read its own dump of a table whose first column is generated

Without --extended-insert mysqldump 8.0.46 writes `INSERT INTO f (y) VALUES (,1)` for such a table. Both refuse that with 1064, so the rows are missing: dump it with --extended-insert (the default). nadb restore names the table.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE f (x INT GENERATED ALWAYS AS (y + 1) VIRTUAL, y INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO `f` (`y`) VALUES (,1)` | ERROR 1064: at byte 30: expected an expression (near ",1)") | ERROR 1064: You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near ',1)' at line 1 |
| 3 | A | `INSERT INTO `f` (`y`) VALUES (1)` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `SELECT * FROM f` | 2, 1 | 2, 1 |

<a id="value-for-a-generated-column"></a>
## A value given to a generated column is refused

Also with IGNORE, and from a SELECT, even one without rows; only DEFAULT may stand there. nadb took the statement and threw the value away without a word until 29 December 2026, so that a program that wrote into the wrong column was not told.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT AS (id + 1) STORED)` | ok | ok |
| 2 | A | `INSERT INTO t (id, a) VALUES (1, 7)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 3 | A | `INSERT IGNORE INTO t VALUES (1, 7)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 4 | A | `REPLACE INTO t VALUES (1, NULL)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 5 | A | `INSERT INTO t SELECT * FROM t` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 6 | A | `INSERT INTO t VALUES (1, DEFAULT)` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `UPDATE t SET a = 7` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 8 | A | `UPDATE t SET a = DEFAULT, id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 9 | A | `INSERT INTO t (id) VALUES (2) ON DUPLICATE KEY UPDATE a = 7` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| 10 | A | `SELECT * FROM t` | 2, 3 | 2, 3 |

<a id="seconds-with-digits"></a>
## d + INTERVAL '5' SECOND: MySQL writes six digits after the second, nadb none

A program that compares the texts, or cuts them, sees it.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (d DATETIME, i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES ('2024-01-01 10:00:00', 1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT d + INTERVAL '5' SECOND FROM t` | 2024-01-01 10:00:05 | 2024-01-01 10:00:05.000000 |
| 4 | A | `SELECT UNIX_TIMESTAMP(DATE_SUB('2024-09-28 14:36:04', INTERVAL i YEAR)) FROM t` | 1695911764 | 1695911764.000000 |

<a id="json-type-of-a-decimal"></a>
## JSON_TYPE says DOUBLE for a DECIMAL

The digits themselves are kept (step 2).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 1.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT JSON_TYPE(CAST(1.5 AS JSON))` | DOUBLE | DECIMAL |
| 2 | A | `SELECT CAST(JSON_ARRAY(12345678901234567890.123456789) AS CHAR)` | [12345678901234567890.123456789] | [12345678901234567890.123456789] |

<a id="json-of-bytes-refused"></a>
## Bytes in JSON (JSON_ARRAY, JSON_OBJECT, JSON_ARRAYAGG of a VARBINARY or BLOB): refused

MySQL keeps them as base64.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (b VARBINARY(9), j JSON)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (x'4142', NULL)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT CAST(JSON_ARRAY(b) AS CHAR) FROM t` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ["base64:type15:QUI="] |
| 4 | A | `SELECT CAST(JSON_ARRAYAGG(b) AS CHAR) FROM t` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ["base64:type15:QUI="] |
| 5 | A | `UPDATE t SET j = JSON_OBJECT('b', b)` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ok, 1 row(s) |
| 6 | A | `SELECT CAST(j AS CHAR) FROM t` | null | {"b": "base64:type15:QUI="} |

<a id="alter-swap-of-two-names"></a>
## Two columns swap their names in one ALTER TABLE

Every name of an ALTER is read as it was before the statement. nadb went clause by clause: it refused a swap, and did what MySQL refuses (step 3).

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(9))` | ok | ok |
| 2 | A | `ALTER TABLE t RENAME COLUMN a TO b, RENAME COLUMN b TO a` | ok | ok |
| 3 | A | `ALTER TABLE t ADD COLUMN c INT, RENAME COLUMN c TO d` | ERROR 1054: Unknown column 'c' in 't' | ERROR 1054: Unknown column 'c' in 't' |
| 4 | A | `SELECT GROUP_CONCAT(COLUMN_NAME, DATA_TYPE ORDER BY ORDINAL_POSITION) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE()` | idint,bint,avarchar | idint,bint,avarchar |

<a id="prepare-looks-up-no-names"></a>
## PREPARE of a write with an unknown column is taken

MySQL refuses the PREPARE, nadb each EXECUTE. An unknown table, and an unknown column of a SELECT, are refused at the PREPARE by both.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `PREPARE p FROM 'SELECT * FROM nowhere'` | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist |
| 2 | A | `EXECUTE p` | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE |
| 3 | A | `prepare q: SELECT nope` | ERROR 1054: Unknown column 'nope' in 'field list' | ERROR 1054: Unknown column 'nope' in 'field list' |
| 4 | A | `CREATE TABLE t (id INT PRIMARY KEY)` | ok | ok |
| 5 | A | `prepare r: UPDATE t SET nope = 1` | ok | ERROR 1054: Unknown column 'nope' in 'field list' |

<a id="write-reads-its-own-table"></a>
## UPDATE or DELETE with a subquery on the same table: nadb does it, MySQL refuses

MySQL: 1093. A test that relies on the refusal, or a statement written by mistake, changes rows in nadb.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `DELETE FROM t WHERE v = (SELECT MIN(v) FROM t)` | ok, 1 row(s) | ERROR 1093: You can't specify target table 't' for update in FROM clause |
| 4 | A | `SELECT * FROM t ORDER BY id` | 2, 2 | 1, 1 / 2, 2 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/update.html ("You cannot update a table and select directly from the same table in a subquery.")

<a id="view-as-it-was-written"></a>
## SHOW CREATE VIEW and information_schema.VIEWS give the text as it was written

MySQL writes every name out. SHOW COLUMNS has no Default for a computed column of a view.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT)` | ok | ok |
| 2 | A | `CREATE VIEW v AS SELECT id, COUNT(*) c FROM t GROUP BY id` | ok | ok |
| 3 | A | `SELECT VIEW_DEFINITION FROM information_schema.VIEWS WHERE TABLE_SCHEMA = DATABASE()` | SELECT id, COUNT(*) c FROM t GROUP BY id | select `nadb_receipt`.`t`.`id` AS `id`,count(0) AS `c` from `nadb_receipt`.`t` group by `nadb_receipt`.`t`.`id` |
| 4 | A | `SHOW COLUMNS FROM v` | id, int, NO, , null,  / c, bigint, NO, , null,  | id, int, NO, , null,  / c, bigint, NO, , 0,  |

<a id="view-whose-column-is-gone"></a>
## A view whose column was renamed is refused, also in a subquery of UPDATE and DELETE

nadb looked for the missing name in the statement around the view: the DELETE below emptied q by q's own column v. A WITH before a statement could see into it in the same way (steps 11 and 12). Now both answer the same.

**Claim: the same on both.** Steps that differ: none.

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

<a id="insert-id-on-duplicate-key"></a>
## ON DUPLICATE KEY UPDATE: the insert id of the packet and LAST_INSERT_ID() are two things

A row that updates another one was given an id, and gives it back. LAST_INSERT_ID() does not change for it. The packet (what drivers call insertId) carries the id of the row it changed, and 0 if nothing changed. In a statement of several rows the id goes to the next row that is inserted: that one is then in both.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t (k, v) VALUES (1, 1)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 3 | A | `INSERT INTO t (k, v) VALUES (2, 1)` | ok, 1 row(s), insert id 2 | ok, 1 row(s), insert id 2 |
| 4 | A | `INSERT INTO t (k, v) VALUES (1, 1) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `SELECT LAST_INSERT_ID()` | 2 | 2 |
| 6 | A | `INSERT INTO t (k, v) VALUES (1, 2) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 2 row(s), insert id 1 | ok, 2 row(s), insert id 1 |
| 7 | A | `SELECT LAST_INSERT_ID()` | 2 | 2 |
| 8 | A | `INSERT INTO t (k, v) VALUES (1, 3), (3, 1), (4, 1) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 4 row(s), insert id 5 | ok, 4 row(s), insert id 5 |
| 9 | A | `SELECT LAST_INSERT_ID()` | 5 | 5 |
| 10 | A | `INSERT INTO t (k, v) VALUES (5, 1), (1, 4) ON DUPLICATE KEY UPDATE v = VALUES(v)` | ok, 3 row(s), insert id 8 | ok, 3 row(s), insert id 8 |
| 11 | A | `SELECT LAST_INSERT_ID()` | 8 | 8 |
| 12 | A | `INSERT INTO t (k, v) VALUES (1, 4) ON DUPLICATE KEY UPDATE id = LAST_INSERT_ID(id)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 13 | A | `SELECT LAST_INSERT_ID()` | 1 | 1 |
| 14 | A | `SELECT * FROM t ORDER BY id` | 1, 1, 4 / 2, 2, 1 / 5, 3, 1 / 6, 4, 1 / 8, 5, 1 | 1, 1, 4 / 2, 2, 1 / 5, 3, 1 / 6, 4, 1 / 8, 5, 1 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/insert-on-duplicate.html, https://dev.mysql.com/doc/refman/9.7/en/information-functions.html#function_last-insert-id

<a id="insert-id-of-the-last-row"></a>
## The packet of an INSERT may carry the id of a row that was not inserted

When no id was made, the packet carries the id of the last row in the statement, if any row was inserted: also when IGNORE left just that one out. INSERT ... SELECT ... ON DUPLICATE KEY UPDATE never carries it, only an id that was made.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1), (2, 2, 1)` | ok, 2 row(s), insert id 2 | ok, 2 row(s), insert id 2 |
| 3 | A | `SELECT LAST_INSERT_ID()` | 0 | 0 |
| 4 | A | `INSERT IGNORE INTO t VALUES (7, 7, 1), (9, 1, 1)` | ok, 1 row(s), insert id 9 | ok, 1 row(s), insert id 9 |
| 5 | A | `INSERT IGNORE INTO t VALUES (9, 1, 1)` | ok | ok |
| 6 | A | `INSERT INTO t (k, v) SELECT 1, 5 ON DUPLICATE KEY UPDATE v = 5` | ok, 2 row(s) | ok, 2 row(s) |
| 7 | A | `INSERT INTO t (k, v) SELECT 1, 5 ON DUPLICATE KEY UPDATE id = 50` | ok, 2 row(s) | ok, 2 row(s) |
| 8 | A | `INSERT INTO t (k, v) VALUES (1, 5) ON DUPLICATE KEY UPDATE id = 60` | ok, 2 row(s), insert id 60 | ok, 2 row(s), insert id 60 |
| 9 | A | `SELECT LAST_INSERT_ID()` | 0 | 0 |
| 10 | A | `SELECT * FROM t ORDER BY id` | 2, 2, 1 / 7, 7, 1 / 60, 1, 5 | 2, 2, 1 / 7, 7, 1 / 60, 1, 5 |

<a id="insert-id-of-an-ignored-duplicate"></a>
## INSERT IGNORE of a duplicate leaves LAST_INSERT_ID() as it was

nadb gave the id it had made for the row that was left out. A program that then uses it writes to a row that is not there. Of several rows the id is that of the first one that went in.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE)` | ok | ok |
| 2 | A | `INSERT INTO t (k) VALUES (1)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 3 | A | `INSERT IGNORE INTO t (k) VALUES (1)` | ok | ok |
| 4 | A | `SELECT LAST_INSERT_ID()` | 1 | 1 |
| 5 | A | `INSERT IGNORE INTO t (k) VALUES (1), (2), (3), (1)` | ok, 2 row(s), insert id 3 | ok, 2 row(s), insert id 3 |
| 6 | A | `SELECT LAST_INSERT_ID()` | 3 | 3 |
| 7 | A | `START TRANSACTION` | ok | ok |
| 8 | A | `INSERT INTO t (k) VALUES (4)` | ok, 1 row(s), insert id 7 | ok, 1 row(s), insert id 7 |
| 9 | A | `ROLLBACK` | ok | ok |
| 10 | A | `SELECT LAST_INSERT_ID()` | 7 | 7 |
| 11 | A | `INSERT IGNORE INTO t (k) VALUES (1)` | ok | ok |
| 12 | A | `SELECT LAST_INSERT_ID()` | 7 | 7 |
| 13 | A | `SELECT * FROM t ORDER BY id` | 1, 1 / 3, 2 / 4, 3 | 1, 1 / 3, 2 / 4, 3 |

<a id="insert-id-after-failure"></a>
## A statement that failed changes LAST_INSERT_ID()

The id made for a row that is then undone, and what LAST_INSERT_ID(n) said, stay when the statement fails.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (10, 1, 1)` | ok, 1 row(s), insert id 10 | ok, 1 row(s), insert id 10 |
| 3 | A | `SELECT LAST_INSERT_ID()` | 0 | 0 |
| 4 | A | `INSERT INTO t (k, v) VALUES (2, 1), (1, 1)` | ERROR 1062: Duplicate entry '1' for key 't.k' | ERROR 1062: Duplicate entry '1' for key 't.k' |
| 5 | A | `SELECT LAST_INSERT_ID()` | 11 | 11 |
| 6 | A | `INSERT INTO t (k, v) VALUES (1, LAST_INSERT_ID(77))` | ERROR 1062: Duplicate entry '1' for key 't.k' | ERROR 1062: Duplicate entry '1' for key 't.k' |
| 7 | A | `SELECT LAST_INSERT_ID()` | 77 | 77 |
| 8 | A | `SELECT * FROM t` | 10, 1, 1 | 10, 1, 1 |

<a id="counter-after-failure"></a>
## After an INSERT that failed MySQL leaves a gap in the ids, nadb does not

InnoDB does not take its counter back when a statement is undone. In nadb the counter is written with the rows or not at all.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT UNIQUE)` | ok | ok |
| 2 | A | `INSERT INTO t (k) VALUES (1)` | ok, 1 row(s), insert id 1 | ok, 1 row(s), insert id 1 |
| 3 | A | `INSERT INTO t (k) VALUES (2), (1)` | ERROR 1062: Duplicate entry '1' for key 't.k' | ERROR 1062: Duplicate entry '1' for key 't.k' |
| 4 | A | `INSERT INTO t (k) VALUES (3)` | ok, 1 row(s), insert id 2 | ok, 1 row(s), insert id 4 |
| 5 | A | `SELECT * FROM t ORDER BY id` | 1, 1 / 2, 3 | 1, 1 / 4, 3 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/innodb-auto-increment-handling.html ("lost" values)

# Where MySQL's answer depends on how it is asked

Each names a step in which MySQL itself gives the answer nadb gives. `compare.js` needs these.

<a id="mysql-json-beside-an-equal-text"></a>
## JSON = text next to a join of two equal texts: MySQL compares the other text

`r.j = q.g` compares the JSON "a" with 'A ', which is false, as step 9 shows on both. Because the join has `p.g = q.g`, MySQL's optimizer puts p.g ('a') where q.g was written. Step 8 says the same join in a way the optimizer does not look through.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 7. MySQL itself gives nadb's answer of step 7 in step 8.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, g VARCHAR(9) COLLATE utf8mb4_unicode_ci)` | ok | ok |
| 2 | A | `CREATE TABLE q LIKE p` | ok | ok |
| 3 | A | `CREATE TABLE r (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 4 | A | `INSERT INTO p VALUES (1, 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `INSERT INTO q VALUES (1, 'A ')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO r VALUES (1, '"a"')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON p.g = q.g JOIN r ON r.j = q.g` | (no rows) | 1, 1, 1 |
| 8 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON CONCAT(p.g) = CONCAT(q.g) JOIN r ON r.j = q.g` | (no rows) | (no rows) |
| 9 | A | `SELECT r.j = q.g FROM q, r` | 0 | 0 |

<a id="json-equal-through-folded-join"></a>
## JSON = text next to a join of two equal texts: MySQL loses the row

After ANALYZE, step 8 forces q first. EXPLAIN FORMAT=TREE shows a filter on `r.j = q.g`, so MySQL compares the JSON with 'á' and loses the row. Step 9 forces p first and the filter uses `r.j = p.g`. Both servers find the row. Step 10 checks the equality through CONCAT and step 11 checks each JSON comparison directly.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 8. MySQL itself gives nadb's answer of step 8 in step 9.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, g VARCHAR(9) COLLATE utf8mb4_unicode_ci)` | ok | ok |
| 2 | A | `CREATE TABLE q LIKE p` | ok | ok |
| 3 | A | `CREATE TABLE r (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 4 | A | `INSERT INTO p VALUES (1, 'a'), (2, 'á')` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `INSERT INTO q VALUES (1, 'á')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO r VALUES (1, '"a"')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `ANALYZE TABLE p, q, r` | nadb_receipt.p, analyze, status, OK / nadb_receipt.q, analyze, status, OK / nadb_receipt.r, analyze, status, OK | nadb_receipt.p, analyze, status, OK / nadb_receipt.q, analyze, status, OK / nadb_receipt.r, analyze, status, OK |
| 8 | A | `SELECT p.id, q.id, r.id FROM q STRAIGHT_JOIN p ON p.g = q.g STRAIGHT_JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | (no rows) |
| 9 | A | `SELECT p.id, q.id, r.id FROM p STRAIGHT_JOIN q ON p.g = q.g STRAIGHT_JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 10 | A | `SELECT p.id, q.id, r.id FROM q STRAIGHT_JOIN p ON CONCAT(p.g) = CONCAT(q.g) STRAIGHT_JOIN r ON r.j = p.g ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 11 | A | `SELECT p.id, r.j = p.g FROM p, r ORDER BY 1` | 1, 1 / 2, 0 | 1, 1 / 2, 0 |

<a id="mysql-reads-p-key-for-q-key"></a>
## The same with a _bin column, in a LEFT JOIN and an inner one

q.k is 'a ' and only the JSON "a " is equal to it (step 11). MySQL compares p.k ('a') instead and joins the row with "a".

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 7, 9. MySQL itself gives nadb's answer of step 7 in step 8. MySQL itself gives nadb's answer of step 9 in step 10.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, k VARCHAR(9) COLLATE utf8mb4_bin)` | ok | ok |
| 2 | A | `CREATE TABLE q LIKE p` | ok | ok |
| 3 | A | `CREATE TABLE r (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 4 | A | `INSERT INTO p VALUES (1, 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `INSERT INTO q VALUES (1, 'a ')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO r VALUES (1, '"a "'), (2, '"a"')` | ok, 2 row(s) | ok, 2 row(s) |
| 7 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON q.k = p.k LEFT JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 2 |
| 8 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON CONCAT(q.k) = p.k LEFT JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 9 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON q.k = p.k JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 2 |
| 10 | A | `SELECT p.id, q.id, r.id FROM p JOIN q ON CONCAT(q.k) = p.k JOIN r ON q.k = r.j ORDER BY 1, 2, 3` | 1, 1, 1 | 1, 1, 1 |
| 11 | A | `SELECT r.id, q.k = r.j FROM q, r ORDER BY 1` | 1, 1 / 2, 0 | 1, 1 / 2, 0 |

<a id="mysql-text-by-key"></a>
## LIKE '9%' by an index: MySQL misses a text that ends in a tab

With the index MySQL does not find 9 and a tab; without it, it does.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y VARCHAR(12) COLLATE utf8mb4_bin, KEY (y))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '9\t'), (2, '9'), (3, '9 '), (4, '8'), (5, '7'), (6, '9a')` | ok, 6 row(s) | ok, 6 row(s) |
| 3 | A | `SELECT id FROM t WHERE y LIKE '9%' ORDER BY id` | 1 / 2 / 3 / 6 | 2 / 3 / 6 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (y) WHERE y LIKE '9%' ORDER BY id` | 1 / 2 / 3 / 6 | 1 / 2 / 3 / 6 |

<a id="mysql-text-by-hash"></a>
## GROUP BY and UNION of equal texts with characters without weight: MySQL counts them apart

The second text is '{', a space, a combining accent and a zero-width joiner: equal to '{' (step 3). COUNT(DISTINCT) and GROUP BY with a sort count one, GROUP BY and UNION with a temporary table two.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 4, 6. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, o VARCHAR(12) COLLATE utf8mb4_unicode_ci)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '{'), (2, CONVERT(x'7B20CC81E2808D' USING utf8mb4))` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT x.o = y.o FROM t x, t y WHERE x.id = 1 AND y.id = 2` | 1 | 1 |
| 4 | A | `SELECT COUNT(*) FROM (SELECT o FROM t UNION SELECT o FROM t) q` | 1 | 2 |
| 5 | A | `SELECT COUNT(DISTINCT o) FROM t` | 1 | 1 |
| 6 | A | `SELECT COUNT(*) n, MIN(id) i FROM t GROUP BY o ORDER BY i` | 2, 1 | 1, 1 / 1, 2 |
| 7 | A | `SELECT SQL_BIG_RESULT COUNT(*) n, MIN(id) i FROM t GROUP BY o ORDER BY i` | 2, 1 | 2, 1 |

<a id="mysql-range-by-prefix-key"></a>
## A range by a key on the first characters: MySQL misses a text with a character without weight

The first text is 'a', the character 7F and 'c': greater than 'ab', as 7F has no weight. The key holds 'a' and 7F only, which is less than 'ab', and MySQL looks no further back. Without the key it finds the row, as nadb does by the key too. For = both miss such a row by the key: see prefix-key-and-no-weight.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, u VARCHAR(9), KEY k (u(2)))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, CONVERT(x'617F63' USING utf8mb4)), (2, 'b')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t FORCE INDEX (k) WHERE u > 'ab' ORDER BY id` | 1 / 2 | 2 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (k) WHERE u > 'ab' ORDER BY id` | 1 / 2 | 1 / 2 |

<a id="distinct-not-exists"></a>
## SELECT DISTINCT by an index with NOT EXISTS: MySQL loses the row

By the index MySQL looks at one row of each group and drops the group when NOT EXISTS is false for that row. Without the index, and without DISTINCT (step 8), the row is there.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 6. MySQL itself gives nadb's answer of step 6 in step 7.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, KEY (y, x))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, NULL, 3), (2, NULL, 3), (3, NULL, 3)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `CREATE TABLE u (id INT PRIMARY KEY)` | ok | ok |
| 4 | A | `INSERT INTO u VALUES (1), (2), (3)` | ok, 3 row(s) | ok, 3 row(s) |
| 5 | A | `ANALYZE TABLE t, u` | nadb_receipt.t, analyze, status, OK / nadb_receipt.u, analyze, status, OK | nadb_receipt.t, analyze, status, OK / nadb_receipt.u, analyze, status, OK |
| 6 | A | `SELECT DISTINCT q.y, q.x FROM t q WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.id > q.id)` | 3, null | (no rows) |
| 7 | A | `SELECT DISTINCT q.y, q.x FROM t q IGNORE INDEX (y) WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.id > q.id)` | 3, null | 3, null |
| 8 | A | `SELECT q.y, q.x FROM t q WHERE NOT EXISTS (SELECT 1 FROM u r WHERE r.id > q.id)` | 3, null | 3, null |

<a id="mysql-min-with-null-range"></a>
## MIN(v) by an index with v IS NULL OR ...: MySQL gives NULL for groups that have values

MIN skips NULL. MIN(v + 0) over the same rows, and MIN(v) without the index (step 6), give the least value in MySQL too.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, v INT, KEY (g, v))` | ok | ok |
| 2 | A | `INSERT INTO t WITH RECURSIVE n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n WHERE i < 400) SELECT i, i % 4, IF(i % 13 = 0, NULL, i % 50) FROM n` | ok, 400 row(s) | ok, 400 row(s) |
| 3 | A | `ANALYZE TABLE t` | nadb_receipt.t, analyze, status, OK | nadb_receipt.t, analyze, status, OK |
| 4 | A | `SELECT g, MIN(v) FROM t WHERE v IS NULL OR v <> 87 GROUP BY g ORDER BY g` | 0, 0 / 1, 1 / 2, 0 / 3, 1 | 0, null / 1, null / 2, null / 3, null |
| 5 | A | `SELECT g, MIN(v + 0) FROM t WHERE v IS NULL OR v <> 87 GROUP BY g ORDER BY g` | 0, 0 / 1, 1 / 2, 0 / 3, 1 | 0, 0 / 1, 1 / 2, 0 / 3, 1 |
| 6 | A | `SELECT g, MIN(v) FROM t IGNORE INDEX (g) WHERE v IS NULL OR v <> 87 GROUP BY g ORDER BY g` | 0, 0 / 1, 1 / 2, 0 / 3, 1 | 0, 0 / 1, 1 / 2, 0 / 3, 1 |

<a id="spaces-in-bin-joins"></a>
## A _bin column beside a _0900_ column: by an index MySQL misses texts that differ in spaces at the end

Compared under utf8mb4_bin, which pads with spaces, 'a' = 'a ' (step 13, on both). The index of the other column does not pad, and MySQL still uses it: a join, a subquery, IN and COLLATE each lose rows that MySQL finds itself without that index.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 5, 7, 9, 11. MySQL itself gives nadb's answer of step 5 in step 6. MySQL itself gives nadb's answer of step 7 in step 8. MySQL itself gives nadb's answer of step 9 in step 10. MySQL itself gives nadb's answer of step 11 in step 12.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, k VARCHAR(9) COLLATE utf8mb4_bin)` | ok | ok |
| 2 | A | `CREATE TABLE r (id INT PRIMARY KEY, s VARCHAR(9) COLLATE utf8mb4_0900_ai_ci, KEY (s))` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1, 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `INSERT INTO r VALUES (1, 'a'), (2, 'A'), (3, 'a '), (4, 'á')` | ok, 4 row(s) | ok, 4 row(s) |
| 5 | A | `SELECT p.id, r.id FROM p JOIN r ON p.k = r.s ORDER BY 1, 2` | 1, 1 / 1, 3 | 1, 1 |
| 6 | A | `SELECT p.id, r.id FROM p JOIN r IGNORE INDEX (s) ON p.k = r.s ORDER BY 1, 2` | 1, 1 / 1, 3 | 1, 1 / 1, 3 |
| 7 | A | `SELECT id FROM r WHERE s = (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 |
| 8 | A | `SELECT id FROM r IGNORE INDEX (s) WHERE s = (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 / 3 |
| 9 | A | `SELECT id FROM r WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 |
| 10 | A | `SELECT id FROM r IGNORE INDEX (s) WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 / 3 |
| 11 | A | `SELECT id FROM r WHERE s = 'a' COLLATE utf8mb4_bin ORDER BY id` | 1 / 3 | 1 |
| 12 | A | `SELECT id FROM r IGNORE INDEX (s) WHERE s = 'a' COLLATE utf8mb4_bin ORDER BY id` | 1 / 3 | 1 / 3 |
| 13 | A | `SELECT r.id, r.s = p.k FROM r, p ORDER BY 1` | 1, 1 / 2, 0 / 3, 1 / 4, 0 | 1, 1 / 2, 0 / 3, 1 / 4, 0 |

<a id="mysql-by-plan"></a>
## MySQL with parts of its optimizer switched off gives the answer nadb gives

One example. compare.js puts a difference under this name only after it has asked MySQL again with those parts switched off and got the answer of nadb, each time.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 5. MySQL itself gives nadb's answer of step 5 in step 7.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, k VARCHAR(20) COLLATE utf8mb4_bin)` | ok | ok |
| 2 | A | `CREATE TABLE r (id INT PRIMARY KEY, s VARCHAR(20) COLLATE utf8mb4_0900_ai_ci, KEY (s))` | ok | ok |
| 3 | A | `INSERT INTO p VALUES (1, 'a'), (2, 'A'), (3, 'a ')` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `INSERT INTO r VALUES (1, 'a'), (2, 'A'), (3, 'a '), (4, 'á')` | ok, 4 row(s) | ok, 4 row(s) |
| 5 | A | `SELECT id FROM r WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 |
| 6 | A | `SET optimizer_switch = 'semijoin=off,materialization=off'` | ok | ok |
| 7 | A | `SELECT id FROM r WHERE s IN (SELECT k FROM p WHERE id = 1) ORDER BY id` | 1 / 3 | 1 / 3 |

<a id="big-numbers-as-doubles"></a>
## Whole numbers above 2^53 joined with a DOUBLE: MySQL has one answer by an index and another without

9007199254740993 = 9007199254740992e0 is true in MySQL (step 9), as numbers of two kinds are compared as DOUBLE. By the index on the whole number it finds only the row that is equal digit by digit.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 5, 7. MySQL itself gives nadb's answer of step 5 in step 6. MySQL itself gives nadb's answer of step 7 in step 8.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE a (id INT PRIMARY KEY, u BIGINT UNSIGNED, n DECIMAL(20,2), KEY (u), KEY (n))` | ok | ok |
| 2 | A | `CREATE TABLE b (f DOUBLE)` | ok | ok |
| 3 | A | `INSERT INTO a VALUES (1, 9007199254740993, 9007199254740993), (2, 9007199254740992, 9007199254740992), (3, 9007199254740994, 9007199254740994)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `INSERT INTO b VALUES (9007199254740992)` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `SELECT a.id FROM a JOIN b ON a.u = b.f ORDER BY 1` | 1 / 2 | 2 |
| 6 | A | `SELECT a.id FROM a IGNORE INDEX (u) JOIN b ON a.u = b.f ORDER BY 1` | 1 / 2 | 1 / 2 |
| 7 | A | `SELECT a.id FROM a JOIN b ON a.n = b.f ORDER BY 1` | 1 / 2 | 2 |
| 8 | A | `SELECT a.id FROM a IGNORE INDEX (n) JOIN b ON a.n = b.f ORDER BY 1` | 1 / 2 | 1 / 2 |
| 9 | A | `SELECT a.id, a.u = b.f, a.n = b.f FROM a, b ORDER BY 1` | 1, 1, 1 / 2, 1, 1 / 3, 0, 0 | 1, 1, 1 / 2, 1, 1 / 3, 0, 0 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/type-conversion.html

<a id="mysql-year-zero-under-an-index"></a>
## YEAR 0000 below a number under 1901: MySQL loses it by an index

MySQL finds the row in the table and not in the index.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y YEAR, KEY (y))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 2005), (2, '0000'), (3, 1999)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id, y FROM t WHERE y <= 1900 ORDER BY id` | 2, 0 | (no rows) |
| 4 | A | `SELECT id, y FROM t IGNORE INDEX (y) WHERE y <= 1900 ORDER BY id` | 2, 0 | 2, 0 |
| 5 | A | `SELECT id, y FROM t WHERE y BETWEEN 0 AND 1900 ORDER BY id` | 2, 0 | (no rows) |
| 6 | A | `SELECT id, y FROM t IGNORE INDEX (y) WHERE y BETWEEN 0 AND 1900 ORDER BY id` | 2, 0 | 2, 0 |

<a id="mysql-keeps-first-outer-row-in-nested-with"></a>
## WITH that reads the outer row, one subquery further in: MySQL keeps the first row for all

The last two steps ask the same but for one more SELECT around the name. MySQL answers 1, 1, 1 to one and 1, 2, 4 to the other.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO p VALUES (1), (2), (4)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT p.id, (WITH w AS (SELECT p.id) SELECT (SELECT id FROM w)) v FROM p ORDER BY p.id` | 1, 1 / 2, 2 / 4, 4 | 1, 1 / 2, 1 / 4, 1 |
| 4 | A | `SELECT p.id, (WITH w AS (SELECT p.id) SELECT id FROM w) v FROM p ORDER BY p.id` | 1, 1 / 2, 2 / 4, 4 | 1, 1 / 2, 2 / 4, 4 |

<a id="mysql-average-rounded-for-a-key"></a>
## A whole-number key compared with an average: MySQL rounds the average first

The average of id is 5.5 and of x 1.9. MySQL looks 6 and 2 up in the index: the smallest id above 5.5 becomes 7, and x = 1.9 finds a 2. Without the index, or with the number written out (step 12), it answers as nadb.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 4, 6, 8, 10, 13, 15. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7. MySQL itself gives nadb's answer of step 8 in step 9. MySQL itself gives nadb's answer of step 10 in step 11. MySQL itself gives nadb's answer of step 13 in step 14. MySQL itself gives nadb's answer of step 15 in step 16.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT, KEY (x))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 2), (3, 2), (4, 2), (5, 2), (6, 2), (7, 2), (8, 2), (9, 2), (10, 2)` | ok, 10 row(s) | ok, 10 row(s) |
| 3 | A | `SELECT AVG(id), AVG(x) FROM t` | 5.5000, 1.9000 | 5.5000, 1.9000 |
| 4 | A | `SELECT MIN(id) FROM t WHERE id > (SELECT AVG(id) FROM t)` | 6 | 7 |
| 5 | A | `SELECT MIN(id) FROM t WHERE id + 0 > (SELECT AVG(id) FROM t)` | 6 | 6 |
| 6 | A | `SELECT MAX(x) FROM t WHERE x = (SELECT AVG(x) FROM t)` | null | 2 |
| 7 | A | `SELECT MAX(x) FROM t IGNORE INDEX (x) WHERE x = (SELECT AVG(x) FROM t)` | null | null |
| 8 | A | `SELECT MIN(x) FROM t WHERE x = (SELECT AVG(x) FROM t)` | null | 2 |
| 9 | A | `SELECT MIN(x) FROM t IGNORE INDEX (x) WHERE x = (SELECT AVG(x) FROM t)` | null | null |
| 10 | A | `SELECT MAX(id) FROM t WHERE id < (SELECT AVG(x) - 0.8 FROM t)` | 1 | null |
| 11 | A | `SELECT MAX(id) FROM t WHERE id + 0 < (SELECT AVG(x) - 0.8 FROM t)` | 1 | 1 |
| 12 | A | `SELECT MIN(id), MAX(x) FROM t WHERE x = 1.9 OR id > 9999` | null, null | null, null |
| 13 | A | `SELECT MIN(id) FROM t WHERE x = (SELECT AVG(x) FROM t)` | null | 2 |
| 14 | A | `SELECT MIN(id) FROM t IGNORE INDEX (x) WHERE x = (SELECT AVG(x) FROM t)` | null | null |
| 15 | A | `SELECT MAX(id) FROM t WHERE id = (SELECT AVG(x) FROM t)` | null | 2 |
| 16 | A | `SELECT MAX(id) FROM t WHERE id + 0 = (SELECT AVG(x) FROM t)` | null | null |

<a id="unique-value-of-two-rows"></a>
## A value of a unique key that one transaction sees in two rows: MySQL finds one by the index, two without

A reads at REPEATABLE READ, B gives the value 10 up, A takes it for another row. A then sees 10 twice, on both databases (step 8). By the index MySQL shows only one of them. After the COMMIT there is one.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 9. MySQL itself gives nadb's answer of step 9 in step 10.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, u INT, UNIQUE (u))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `BEGIN` | ok | ok |
| 5 | A | `SELECT COUNT(*) FROM t` | 3 | 3 |
| 6 | B | `UPDATE t SET u = 11 WHERE id = 1` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `UPDATE t SET u = 10 WHERE id = 2` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT id, u FROM t ORDER BY id` | 1, 10 / 2, 10 / 3, 30 | 1, 10 / 2, 10 / 3, 30 |
| 9 | A | `SELECT id, u FROM t WHERE u = 10 ORDER BY id` | 1, 10 / 2, 10 | 1, 10 |
| 10 | A | `SELECT id, u FROM t IGNORE INDEX (u) WHERE u = 10 ORDER BY id` | 1, 10 / 2, 10 | 1, 10 / 2, 10 |
| 11 | A | `COMMIT` | ok | ok |
| 12 | A | `SELECT id, u FROM t ORDER BY id` | 1, 11 / 2, 10 / 3, 30 | 1, 11 / 2, 10 / 3, 30 |

<a id="time-between-no-time"></a>
## TIME BETWEEN 'nope' AND '11:00': MySQL finds rows, and none with >= AND <=

The manual makes the two the same.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(30))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '9:30'), (2, '-05:00:00', '10:0'), (3, '100:00:00', 'nope'), (4, '00:00:00', ''), (5, '09:30:00', '09:30:00')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm BETWEEN 'nope' AND '11:00' ORDER BY id` | (no rows) | 1 / 4 / 5 |
| 4 | A | `SELECT id FROM t WHERE tm >= 'nope' AND tm <= '11:00' ORDER BY id` | (no rows) | (no rows) |
| 5 | A | `SELECT id FROM t WHERE tm BETWEEN s AND '11:00' ORDER BY id` | 4 / 5 | 1 / 4 / 5 |
| 6 | A | `SELECT id FROM t WHERE tm >= s AND tm <= '11:00' ORDER BY id` | 4 / 5 | 4 / 5 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/comparison-operators.html#operator_between

<a id="latin1-variable-in-like"></a>
## LIKE and BETWEEN with a latin1 variable that holds an é: MySQL finds nothing by an index

Without the index it finds both rows, as with = (step 8).

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 4, 6. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(9), KEY (a))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'é'), (2, 'a'), (3, 'É')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SET @e = CONVERT('é' USING latin1)` | ok | ok |
| 4 | A | `SELECT id FROM t WHERE a LIKE @e ORDER BY id` | 1 / 3 | (no rows) |
| 5 | A | `SELECT id FROM t IGNORE INDEX (a) WHERE a LIKE @e ORDER BY id` | 1 / 3 | 1 / 3 |
| 6 | A | `SELECT id FROM t WHERE a BETWEEN @e AND @e ORDER BY id` | 1 / 3 | (no rows) |
| 7 | A | `SELECT id FROM t IGNORE INDEX (a) WHERE a BETWEEN @e AND @e ORDER BY id` | 1 / 3 | 1 / 3 |
| 8 | A | `SELECT id FROM t WHERE a = @e ORDER BY id` | 1 / 3 | 1 / 3 |

<a id="text-by-prefix-key"></a>
## A key on the first characters of a text: in a range MySQL misses a row that belongs to it, nadb finds it

In MySQL's default collation 'ß' = 'ss'. A key of the first character holds 'ß' whole but only the 's' of 'ss', and MySQL looks for the cut value: by the key it misses the row, without the key (IGNORE INDEX) it finds it. The same with < and BETWEEN, and in UPDATE and DELETE. With = nadb misses the row as well: see prefix-key-and-no-weight.

**Claim: nadb answers otherwise than MySQL, and MySQL gives nadb's answer when asked in another way.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12), KEY v (v(1))) DEFAULT CHARSET utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `INSERT INTO t (id, v) VALUES (1, 'ß'), (2, 'ss'), (3, 'a')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT 'ß' <= 'ss' COLLATE utf8mb4_0900_ai_ci` | 1 | 1 |
| 4 | A | `SELECT id FROM t FORCE INDEX (v) WHERE v <= 'ss' ORDER BY id` | 1 / 2 / 3 | 2 / 3 |
| 5 | A | `SELECT id FROM t IGNORE INDEX (v) WHERE v <= 'ss' ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |

MySQL's manual: https://bugs.mysql.com/bug.php?id=20447 (the same with latin1_german2_ci, verified in 2006 and still open)
