# nadb beside MySQL: the receipts

What an ordinary application can meet when it moves from MySQL to nadb. Statements that nobody writes are not listed here;
see [the AI-generated queries](../AI-GENERATED-QUERIES.md).

Each line was run on both databases by `compat/receipts.js`; nobody typed the answers. A line opens every step of its run.

Measured 2027-01-01: MySQL 9.7.4, nadb built from 80287003; MySQL 9.7.4, nadb built from e4a454f8. They are asked again every night; a changed answer is reported there:
[![tests](https://github.com/zakery292/nadb/actions/workflows/tests.yml/badge.svg)](https://github.com/zakery292/nadb/actions/workflows/tests.yml)

## Faults of nadb, open: 10

nadb answers otherwise than MySQL, and MySQL is right.

| What | Result | The step that shows it | nadb | MySQL |
|---|---|---|---|---|
| [A foreign key to a column that no index of the other table begins with: MySQL refuses it, nadb makes it](steps.md#key-to-a-column-without-an-index) | they differ: a fault of nadb, open | `CREATE TABLE a (x INT, CONSTRAINT at FOREIGN KEY (x) REFERENCES p (t))` | ok | ERROR 6125: Failed to add the foreign key constraint. Missing unique key for constraint 'at' in the referenced table 'p' |
| [CREATE TABLE ... AS SELECT makes columns of other types: TEXT for a number, a time or a VARCHAR](steps.md#create-table-as-types) | they differ: a fault of nadb, open | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'a' ORDER BY ORDINAL_POSITION` | plus, text / n, text / twice, decimal(65,2) / joined, text / nothing, text | plus, bigint / n, bigint / twice, decimal(10,2) / joined, varchar(11) / nothing, varbinary(0) |
| [SUM of DOUBLEs: 1 where MySQL gives 0](steps.md#sum-of-doubles) | they differ: a fault of nadb, open | `SELECT SUM(f), AVG(f) FROM t` | 0.6, 0.19999999999999998 | 0.6000000000000001, 0.20000000000000004 |
| [d + INTERVAL '5' SECOND: MySQL writes six digits after the second, nadb none](steps.md#seconds-with-digits) | they differ: a fault of nadb, open | `SELECT d + INTERVAL '5' SECOND FROM t` | 2024-01-01 10:00:05 | 2024-01-01 10:00:05.000000 |
| [JSON_TYPE says DOUBLE for a DECIMAL](steps.md#json-type-of-a-decimal) | they differ: a fault of nadb, open | `SELECT JSON_TYPE(CAST(1.5 AS JSON))` | DOUBLE | DECIMAL |
| [Bytes in JSON (JSON_ARRAY, JSON_OBJECT, JSON_ARRAYAGG of a VARBINARY or BLOB): refused](steps.md#json-of-bytes-refused) | they differ: a fault of nadb, open | `SELECT CAST(JSON_ARRAY(b) AS CHAR) FROM t` | ERROR 3144: Cannot create a JSON value from a string with CHARACTER SET 'binary'. | ["base64:type15:QUI="] |
| [PREPARE of a write with an unknown column is taken](steps.md#prepare-looks-up-no-names) | they differ: a fault of nadb, open | `prepare r: UPDATE t SET nope = 1` | ok | ERROR 1054: Unknown column 'nope' in 'field list' |
| [UPDATE or DELETE with a subquery on the same table: nadb does it, MySQL refuses](steps.md#write-reads-its-own-table) | they differ: a fault of nadb, open | `DELETE FROM t WHERE v = (SELECT MIN(v) FROM t)` | ok, 1 row(s) | ERROR 1093: You can't specify target table 't' for update in FROM clause |
| [SHOW CREATE VIEW and information_schema.VIEWS give the text as it was written](steps.md#view-as-it-was-written) | they differ: a fault of nadb, open | `SELECT VIEW_DEFINITION FROM information_schema.VIEWS WHERE TABLE_SCHEMA = DATABASE()` | SELECT id, COUNT(*) c FROM t GROUP BY id | select `nadb_receipt`.`t`.`id` AS `id`,count(0) AS `c` from `nadb_receipt`.`t` group by `nadb_receipt`.`t`.`id` |
| [After an INSERT that failed MySQL leaves a gap in the ids, nadb does not](steps.md#counter-after-failure) | they differ: a fault of nadb, open | `INSERT INTO t (k) VALUES (3)` | ok, 1 row(s), insert id 2 | ok, 1 row(s), insert id 4 |

## Either is allowed: 4

Each names a step in which MySQL gives the other answer itself.

| What | Result | The step that shows it | nadb | MySQL |
|---|---|---|---|---|
| [MIN and MAX of texts that are equal ('a' and 'a ', 'b' and 'B')](steps.md#extreme-of-equal-texts) | they differ: either is allowed | `SELECT HEX(MIN(b)), HEX(MAX(b)) FROM t` | 6120, 6120 | 6120, 61 |
| [DELETE of parent and child in one statement: MySQL refuses or not, by the order its optimizer takes the tables in](steps.md#children-go-first) | they differ: either is allowed | `DELETE p, c FROM p JOIN c ON c.pid = p.id WHERE p.id = 1` | ok, 2 row(s) | ERROR 1451: Cannot delete or update a parent row: a foreign key constraint fails (`nadb_receipt`.`c`, CONSTRAINT `c_ibfk_1` FOREIGN KEY (`pid`) REFERENCES `p` (`id`)) |
| [UPDATE of two tables where one SET reads what the other writes: 12, 12, 12 or 12, 13, 13 or 13, 13, 13](steps.md#joined-update-reads-own-write) | they differ: either is allowed | `SELECT * FROM b ORDER BY id` | 1, 1, 12 / 2, 1, 12 / 3, 1, 12 | 1, 1, 12 / 2, 1, 13 / 3, 1, 13 |
| [The hour that is there twice when summer time ends: MySQL finds one row by an index and two without](steps.md#by-clock-or-by-key) | they differ: either is allowed | `SELECT id FROM t WHERE ts = '2026-10-25 01:30:00' ORDER BY id` | 1 / 2 | 1 |

## The same on both: 21

Asked because somebody doubted it, or because it was once a fault.

| What | Result | The step that shows it | nadb | MySQL |
|---|---|---|---|---|
| [A prepared statement keeps the type its value had, also after ALTER TABLE](steps.md#kept-statement-alter) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |
| [Two transfers at the default isolation level lose an update](steps.md#lost-update-default-level) | the same on both | `SELECT SUM(n) FROM t` | 310 | 310 |
| [ALTER VIEW keeps the definer, the SQL SECURITY and the ALGORITHM it does not name](steps.md#alter-view-keeps-its-definer) | the same on both | `SELECT REPLACE(DEFINER, CURRENT_USER(), 'the one logged in') AS definer, SECURITY_TYPE, CHECK_OPTION, IS_UPDATABLE FROM information_schema.VIEWS WHERE TABLE_SCHEMA = '{db}'` | the one logged in, DEFINER, NONE, YES | the one logged in, DEFINER, NONE, YES |
| [CREATE TABLE with two columns, or two keys, of one name is refused](steps.md#names-given-twice) | the same on both | `SELECT * FROM t` | 1 | 1 |
| [A date or time set into a BIGINT, DOUBLE or DECIMAL is stored as a number](steps.md#date-into-bigint-refused) | the same on both | `SELECT * FROM u` | -10204, -10204, -10204, -10203.567, -10203.57, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 | -10204, -10204, -10204, -10203.567, -10203.57, 2024-01-01, -01:02:03.567, 2024-01-01 10:11:12 |
| [FLOAT is shown with six digits](steps.md#float-shown-with-more-digits) | the same on both | `SELECT a + 0e0 FROM t ORDER BY id` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |
| [FLOAT made into text: 0.1 stays 0.1](steps.md#float-as-text) | the same on both | `SELECT a = 0.1, CONCAT(a) = '0.1' FROM t` | 0, 1 | 0, 1 |
| [FLOAT(10,3) is rounded to three decimals when it is stored](steps.md#float-with-decimals-not-rounded) | the same on both | `SELECT COUNT(*) FROM t WHERE a + 0e0 > 1234.5679` | 1 | 1 |
| [A number in a JSON text is read to its last digit](steps.md#json-last-digit) | the same on both | `SELECT CAST(CAST(25e119 AS JSON) AS CHAR), CAST(CAST(18446744073719551615e0 AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.5e120, 1.844674407371955e19 |
| [A joined UPDATE matches four rows in either order and changes four or three](steps.md#joined-update-count) | the same on both | `counts: UPDATE wa STRAIGHT_JOIN wb ON wb.id=wa.x SET wa.y=COALESCE(wb.v,-1), wb.v=wb.v+1` | matched 4, changed 4 | matched 4, changed 4 |
| [DROP COLUMN a, ADD COLUMN a in one ALTER: the keys of the old column are left to the new one, a UNIQUE one too](steps.md#alter-loses-a-key) | the same on both | `INSERT INTO t VALUES (3, 3, 7), (4, 4, 7)` | ERROR 1062: Duplicate entry '7' for key 't.ua' | ERROR 1062: Duplicate entry '7' for key 't.ua' |
| [A prepared statement after USE stays in the database it was prepared in](steps.md#prepared-keeps-the-database) | the same on both | `SELECT 'first', n FROM {db}.t UNION ALL SELECT 'two', n FROM {db}_two.t` | first, 2 / two, 100 | first, 2 / two, 100 |
| [The id after a REPLACE whose rows partly bring their own](steps.md#replace-with-ids-given-and-made) | the same on both | `SELECT * FROM t ORDER BY k` | 1, 1 / 2, 13 / 6, 12 / 50, 15 | 1, 1 / 2, 13 / 6, 12 / 50, 15 |
| [MySQL cannot read its own dump of a table whose first column is generated](steps.md#mysqldump-of-a-generated-first-column) | the same on both | `SELECT * FROM f` | 2, 1 | 2, 1 |
| [A value given to a generated column is refused](steps.md#value-for-a-generated-column) | the same on both | `INSERT INTO t (id, a) VALUES (1, 7)` | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. | ERROR 3105: The value specified for generated column 'a' in table 't' is not allowed. |
| [Two columns swap their names in one ALTER TABLE](steps.md#alter-swap-of-two-names) | the same on both | `SELECT GROUP_CONCAT(COLUMN_NAME, DATA_TYPE ORDER BY ORDINAL_POSITION) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE()` | idint,bint,avarchar | idint,bint,avarchar |
| [A view whose column was renamed is refused, also in a subquery of UPDATE and DELETE](steps.md#view-whose-column-is-gone) | the same on both | `SELECT * FROM q ORDER BY id` | 1, 5 / 2, 6 | 1, 5 / 2, 6 |
| [ON DUPLICATE KEY UPDATE: the insert id of the packet and LAST_INSERT_ID() are two things](steps.md#insert-id-on-duplicate-key) | the same on both | `SELECT * FROM t ORDER BY id` | 1, 1, 4 / 2, 2, 1 / 5, 3, 1 / 6, 4, 1 / 8, 5, 1 | 1, 1, 4 / 2, 2, 1 / 5, 3, 1 / 6, 4, 1 / 8, 5, 1 |
| [The packet of an INSERT may carry the id of a row that was not inserted](steps.md#insert-id-of-the-last-row) | the same on both | `SELECT * FROM t ORDER BY id` | 2, 2, 1 / 7, 7, 1 / 60, 1, 5 | 2, 2, 1 / 7, 7, 1 / 60, 1, 5 |
| [INSERT IGNORE of a duplicate leaves LAST_INSERT_ID() as it was](steps.md#insert-id-of-an-ignored-duplicate) | the same on both | `SELECT * FROM t ORDER BY id` | 1, 1 / 3, 2 / 4, 3 | 1, 1 / 3, 2 / 4, 3 |
| [A statement that failed changes LAST_INSERT_ID()](steps.md#insert-id-after-failure) | the same on both | `SELECT * FROM t` | 10, 1, 1 | 10, 1, 1 |

18 more cases, in which MySQL's answer depends on how it is asked, are at the end of [steps.md](steps.md#where-mysqls-answer-depends-on-how-it-is-asked): `compare.js` needs their proof.
