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

<a id="kept-statement-new-table"></a>
## The same after the table was dropped and made again

As kept-statement-alter, with another table under the old name.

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
| 8 | B | `DROP TABLE t` | ok | ok |
| 9 | B | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(16), hit INT)` | ok | ok |
| 10 | B | `INSERT INTO t VALUES (1, '7', 0), (2, '007', 0)` | ok, 2 row(s) | ok, 2 row(s) |
| 11 | A | `execute find ["007"]` | 1 / 2 | 1 / 2 |
| 12 | A | `SELECT id FROM t WHERE v = '007' ORDER BY id` | 2 | 2 |
| 13 | A | `execute mark ["007"]` | ok, 2 row(s) | ok, 2 row(s) |
| 14 | A | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |

<a id="kept-statement-rename"></a>
## The same after the table was renamed away

As kept-statement-alter, with the old table renamed and a new one in its place.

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
| 8 | B | `RENAME TABLE t TO away` | ok | ok |
| 9 | B | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(16), hit INT)` | ok | ok |
| 10 | B | `INSERT INTO t VALUES (1, '7', 0), (2, '007', 0)` | ok, 2 row(s) | ok, 2 row(s) |
| 11 | A | `execute find ["007"]` | 1 / 2 | 1 / 2 |
| 12 | A | `SELECT id FROM t WHERE v = '007' ORDER BY id` | 2 | 2 |
| 13 | A | `execute mark ["007"]` | ok, 2 row(s) | ok, 2 row(s) |
| 14 | A | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |

<a id="prepared-type-after-another-table"></a>
## A change of another table leaves the types of a prepared statement alone

Older versions of nadb took the value as it was sent as soon as any table had changed between the prepare and the run, so that this DELETE found nothing.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare del: DELETE FROM t WHERE COALESCE(d, ?) = '2024-05-06'` | ok | ok |
| 4 | B | `CREATE TABLE u (id INT)` | ok | ok |
| 5 | A | `execute del ["2024-5-6"]` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 |

<a id="prepared-date-after-its-table"></a>
## After a change of its own table a date parameter stays a date, if the value can be read as one

MySQL prepares the statement again after any change of a table it names. The type of the parameter then stays what it was for 2024-5-6 and for the number 20240506; b-7, which is no date, goes in as it was sent.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare a: SELECT id, COALESCE(d, ?) x FROM t ORDER BY id` | ok | ok |
| 4 | A | `prepare b: SELECT id, COALESCE(d, ?) x FROM t ORDER BY id` | ok | ok |
| 5 | A | `prepare c: SELECT id, COALESCE(d, ?) x FROM t ORDER BY id` | ok | ok |
| 6 | B | `ALTER TABLE t ADD COLUMN z INT` | ok | ok |
| 7 | A | `execute a ["2024-5-6"]` | 1, 2024-05-05 / 2, 2024-05-06 | 1, 2024-05-05 / 2, 2024-05-06 |
| 8 | A | `execute b [20240506]` | 1, 2024-05-05 / 2, 2024-05-06 | 1, 2024-05-05 / 2, 2024-05-06 |
| 9 | A | `execute c ["b-7"]` | 1, 2024-05-05 / 2, b-7 | 1, 2024-05-05 / 2, b-7 |

<a id="prepared-date-column-made-a-text"></a>
## A DELETE prepared beside a DATE still compares dates after the column was made a VARCHAR

Versions of nadb before 0.1.0 compared texts then: `d <> ?` given 2024-5-6 also deleted the row with 2024-05-06, and `d = ?` found none. A TIME becomes a text with six digits of the second, there and here, so that `=` finds nothing.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, h TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-06', '01:02:03'), (2, '2024-07-01', '05:00:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare find: SELECT id FROM t WHERE d = ?` | ok | ok |
| 4 | A | `prepare time: SELECT id FROM t WHERE h = ?` | ok | ok |
| 5 | A | `prepare del: DELETE FROM t WHERE d <> ?` | ok | ok |
| 6 | B | `ALTER TABLE t MODIFY d VARCHAR(20), MODIFY h VARCHAR(20)` | ok, 2 row(s) | ok, 2 row(s) |
| 7 | A | `execute find ["2024-5-6"]` | 1 | 1 |
| 8 | A | `execute time ["01:02:03"]` | (no rows) | (no rows) |
| 9 | A | `execute del ["2024-5-6"]` | ok, 1 row(s) | ok, 1 row(s) |
| 10 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 |

<a id="prepared-text-column-made-a-date"></a>
## Prepared beside a VARCHAR that was then made a DATETIME: MySQL does not find the row for the number 20240506, nadb does

nadb compares the column with that day and finds the row, as both do for a statement prepared after the change. MySQL finds nothing with =, and with <> every row. The same for a column made a TIME.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-06'), (2, '2024-07-01')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare find: SELECT id FROM t WHERE d = ?` | ok | ok |
| 4 | B | `ALTER TABLE t MODIFY d DATETIME` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `execute find [20240506]` | 1 | (no rows) |
| 6 | A | `prepare anew: SELECT id FROM t WHERE d = ?` | ok | ok |
| 7 | A | `execute anew [20240506]` | 1 | 1 |

<a id="prepared-times-in-a-list"></a>
## `h IN (?, ?)` beside a TIME finds the rows with these times

MySQL 8 found none.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, h TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '01:02:03'), (2, '05:00:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t WHERE h IN ('05:00:00', '01:02:03') ORDER BY id` | 1 / 2 | 1 / 2 |
| 4 | A | `prepare find: SELECT id FROM t WHERE h IN (?, ?) ORDER BY id` | ok | ok |
| 5 | A | `execute find ["05:00:00","01:02:03"]` | 1 / 2 | 1 / 2 |

<a id="range-text-and-day"></a>
## A text column and a DATE bound in a kept range

The parameter stands beside a text and a date. A text value can denote a day even when its spelling would sort after the upper bound. Check which rows survive a DELETE as well as which ones the comparison selects.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20), d DATE)` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1,'2024-2-3','2024-02-10'),(2,'20240211','2024-02-10'),(3,NULL,'2024-02-10')` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `SELECT id FROM t WHERE '2024-02-10' BETWEEN s AND d ORDER BY id` | 1 | 1 |
| 5 | A | `prepare remove: DELETE FROM t WHERE NOT (? BETWEEN s AND d)` | ok | ok |
| 6 | A | `execute remove ["2024-02-10"]` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT id FROM t ORDER BY id` | 1 / 3 | 1 / 3 |

<a id="check-text-range"></a>
## A text bound that is no date in a CHECK on INSERT

An INSERT sent over the MySQL port can go straight to the row writer. The CHECK must use the strictness of the writing session, even when a previous INSERT used another mode.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = 'STRICT_TRANS_TABLES'` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, s VARCHAR(20), CHECK (d BETWEEN s AND '2024-05-13'))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1,'2024-01-01','x')` | ERROR 3819: Check constraint 't_chk_1' is violated. | ERROR 3819: Check constraint 't_chk_1' is violated. |
| 4 | A | `SET sql_mode = ''` | ok | ok |
| 5 | A | `INSERT INTO t VALUES (2,'2024-01-01','x')` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT id FROM t ORDER BY id` | 2 | 2 |

<a id="kept-nullif-overflow"></a>
## A kept DELETE with NULLIF of a TIME after ALTER

Give the same statement a number outside the TIME range then a timestamp. Repeat the pair after ALTER. Rolling each DELETE back lets us see how the comparison changed on the same rows.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1,'00:05:00'),(2,'10:00:00'),(3,NULL)` | ok, 3 row(s) | ok, 3 row(s) |
| 4 | A | `prepare remove: DELETE FROM t WHERE NULLIF(tm, ?) IS NULL` | ok | ok |
| 5 | A | `BEGIN` | ok | ok |
| 6 | A | `execute remove [8400000]` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 | 1 / 2 |
| 8 | A | `ROLLBACK` | ok | ok |
| 9 | A | `BEGIN` | ok | ok |
| 10 | A | `execute remove ["2024-01-01 10:00:00"]` | ok, 2 row(s) | ok, 2 row(s) |
| 11 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 |
| 12 | A | `ROLLBACK` | ok | ok |
| 13 | A | `ALTER TABLE t ADD COLUMN z INT` | ok | ok |
| 14 | A | `BEGIN` | ok | ok |
| 15 | A | `execute remove [8400000]` | ok, 1 row(s) | ok, 1 row(s) |
| 16 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 | 1 / 2 |
| 17 | A | `ROLLBACK` | ok | ok |
| 18 | A | `BEGIN` | ok | ok |
| 19 | A | `execute remove ["2024-01-01 10:00:00"]` | ok, 1 row(s) | ok, 1 row(s) |
| 20 | A | `SELECT id FROM t ORDER BY id` | 1 / 2 | 1 / 2 |
| 21 | A | `ROLLBACK` | ok | ok |

<a id="between-with-null"></a>
## `i NOT BETWEEN NULL AND 7` is NULL for 8 in nadb, and true in MySQL

8 is above 7, whatever the NULL is. So nadb finds fewer rows with NOT BETWEEN when one end is NULL. Without NOT both find none.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7), (2, 8), (3, NULL)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE i NOT BETWEEN NULL AND 7 ORDER BY id` | (no rows) | 2 |

<a id="prepared-no-date-beside-a-date"></a>
## After a change of its table a prepared comparison of a date with a text that is no date: MySQL takes it as smaller than every date, nadb as NULL

In MySQL `d <> ?` and `d > ?` given b-7 then find every row that has a date, and a DELETE deletes them (sql_mode without STRICT_TRANS_TABLES). In nadb they find none.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SET sql_mode = ''` | ok | ok |
| 4 | A | `prepare find: SELECT id, d > ? x, d = ? y FROM t ORDER BY id` | ok | ok |
| 5 | B | `ALTER TABLE t ADD COLUMN z INT` | ok | ok |
| 6 | A | `execute find ["b-7","b-7"]` | 1, null, null / 2, null, null | 1, 1, 0 / 2, null, null |

<a id="no-date-is-null-safe-equal-to-null"></a>
## `d <=> ?` with a text that is no date finds the rows without a date

nadb takes the text as NULL, and NULL <=> NULL is true. A DELETE deletes those rows where sql_mode is not strict; strict, both refuse it. MySQL finds none.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SET sql_mode = ''` | ok | ok |
| 4 | A | `prepare del: DELETE FROM t WHERE d <=> ?` | ok | ok |
| 5 | A | `execute del ["b-7"]` | ok, 1 row(s) | ok |
| 6 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 / 2 |

<a id="prepared-decimal-stored-as-text"></a>
## A prepared sum or COALESCE of a DECIMAL that goes into a text has 30 digits after the point

The number is right, its text is not: an application that compares or shows the text gets 9.000000000000000000000000000000 for 9.00. In a number column nothing is wrong.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 6, 8.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, n DECIMAL(8,2), o VARCHAR(60))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7.5, NULL)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `prepare up: UPDATE t SET o = n + ?` | ok | ok |
| 4 | A | `prepare co: UPDATE t SET o = COALESCE(n, ?)` | ok | ok |
| 5 | A | `execute up ["1.50"]` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT o FROM t` | 9.000000000000000000000000000000 | 9.00 |
| 7 | A | `execute co ["6"]` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT o FROM t` | 7.500000000000000000000000000000 | 7.50 |

<a id="prepared-date-text-for-a-decimal"></a>
## A date text and a DECIMAL in a prepared IF comparison

The DECIMAL branch calls for a numeric comparison. Both spellings of the day start with 2024 and the first row matches in permissive mode.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, n DECIMAL(8,2))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, 1, 7.5), (2, 2, 7.5)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `prepare find: SELECT id FROM t WHERE IF(g = 1, ?, n) = '2024-05-06' ORDER BY id` | ok | ok |
| 5 | A | `execute find ["2024-5-6"]` | 1 | 1 |

<a id="strict-delete-by-a-computed-text"></a>
## A strict DELETE whose WHERE makes a number of a worked-out text that is none: MySQL refuses, nadb deletes

The text b-7 is no number. In a DELETE or UPDATE with STRICT_TRANS_TABLES MySQL stops there with 1292 and changes nothing. nadb takes it as 0, so the row goes. With a text column by itself (s = 0) nadb refuses it too.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 7), (2, 2, 8)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `DELETE FROM t WHERE IF(g = 1, 'b-7', i) = 0` | ok, 1 row(s) | ERROR 1292: Truncated incorrect DOUBLE value: 'b-7' |
| 4 | A | `SELECT id FROM t ORDER BY id` | 2 | 1 / 2 |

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

<a id="date-bound-with-a-zero-part"></a>
## BETWEEN, = and DELETE with a date that has a month or day 0

Without NO_ZERO_IN_DATE a DATE can hold 2024-05-00. nadb reads it, as the bound of a BETWEEN, as 0000-00-00, so that a DELETE takes every row up to the upper bound, and refuses = and < with it (1525). A number that is no date, 20240231, does the same with > in every mode. Not repaired yet.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5, 6, 9, 10, 13.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE t (id INT PRIMARY KEY, v DATE, KEY (v))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '0000-00-00'), (2, '2024-00-31'), (3, '2024-05-00'), (4, '2024-05-13'), (5, '2001-03-02')` | ok, 5 row(s) | ok, 5 row(s) |
| 4 | A | `SELECT id FROM t WHERE v BETWEEN '2024-00-31' AND '2024-05-13' ORDER BY id` | 1 / 2 / 3 / 4 / 5 | 2 / 3 / 4 |
| 5 | A | `SELECT id FROM t WHERE v = '2024-05-00'` | ERROR 1525: Incorrect DATE value: '2024-05-00' | 3 |
| 6 | A | `SELECT id FROM t WHERE v < '2024-05-00' ORDER BY id` | ERROR 1525: Incorrect DATE value: '2024-05-00' | 1 / 2 / 5 |
| 7 | A | `SELECT id FROM t WHERE v IN ('2024-05-00', '2001-03-02') ORDER BY id` | 3 / 5 | 3 / 5 |
| 8 | A | `SELECT id FROM t WHERE v > 20240231 ORDER BY id` | 3 / 4 | 3 / 4 |
| 9 | A | `DELETE FROM t WHERE v BETWEEN '2024-05-00' AND '2024-05-13'` | ok, 5 row(s) | ok, 2 row(s) |
| 10 | A | `SELECT id FROM t ORDER BY id` | (no rows) | 1 / 2 / 5 |
| 11 | A | `SET sql_mode = DEFAULT` | ok | ok |
| 12 | A | `DELETE FROM t WHERE v > 20240231` | ok | ok |
| 13 | A | `SELECT COUNT(*) FROM t` | 0 | 3 |

<a id="between-from-a-day-that-is-none"></a>
## BETWEEN '2024-02-31' AND ...: MySQL has one answer with a key and another without

There is no 31 February. Without a key MySQL takes 0000-00-00 for it and finds the row of 2001 too; with a key it goes by the digits, and then the rows of 2001 and of 29 February are neither BETWEEN nor NOT (BETWEEN). nadb has the first answer, with a key and without: so NOT, = 0 and IF() around it take the rows that are left, and no more than in MySQL. A DELETE by a key takes more than in MySQL; in a STRICT mode both refuse it (1292).

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v DATE, k DATE, KEY (k))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2001-03-02', '2001-03-02'), (2, '2024-02-29', '2024-02-29'), (3, '2024-03-01', '2024-03-01'), (4, '2024-05-13', '2024-05-13'), (5, '2025-01-01', '2025-01-01')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT id FROM t WHERE v BETWEEN '2024-02-31' AND '2024-05-13' ORDER BY id` | 1 / 2 / 3 / 4 | 1 / 2 / 3 / 4 |
| 4 | A | `SELECT id FROM t WHERE k BETWEEN '2024-02-31' AND '2024-05-13' ORDER BY id` | 1 / 2 / 3 / 4 | 3 / 4 |
| 5 | A | `SELECT id FROM t WHERE NOT (v BETWEEN '2024-02-31' AND '2024-05-13') ORDER BY id` | 5 | 5 |
| 6 | A | `SELECT id FROM t WHERE NOT (k BETWEEN '2024-02-31' AND '2024-05-13') ORDER BY id` | 5 | 5 |
| 7 | A | `SELECT id FROM t WHERE IF(v BETWEEN '2024-02-31' AND '2024-05-13', 0, 1) ORDER BY id` | 5 | 5 |
| 8 | A | `DELETE FROM t WHERE k BETWEEN '2024-02-31' AND '2024-05-13'` | ERROR 1292: Incorrect date value: '2024-02-31' for column 'k' at row 1 | ERROR 1292: Incorrect date value: '2024-02-31' for column 'k' at row 1 |

<a id="time-in-a-list-with-null"></a>
## h IN (NULL, '10:11:12') beside a TIME finds 10:11:12

h IN (a, b) means h = a OR h = b. MySQL 8 compared texts as soon as the list had a NULL or an empty text. (At the default sql_mode h = '' is refused in a write, so step 7 asks without it.)

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, h TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:11:12'), (2, '20:00:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t WHERE h IN (NULL, '10:11:12')` | 1 | 1 |
| 4 | A | `SELECT id FROM t WHERE h = NULL OR h = '10:11:12'` | 1 | 1 |
| 5 | A | `SELECT id FROM t WHERE h IN ('', '10:11:12')` | 1 | 1 |
| 6 | A | `SET sql_mode = ''` | ok | ok |
| 7 | A | `SELECT id FROM t WHERE h = '' OR h = '10:11:12'` | 1 | 1 |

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

<a id="date-into-int-error-number"></a>
## A date set into a TINYINT: both refuse it, nadb with another error number

Both refuse and change nothing. nadb says 1265, MySQL 1264, so a program that looks at the number behaves differently.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a INT, c DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (2, '2024-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `ALTER TABLE t MODIFY a TINYINT` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ERROR 1264: Out of range value for column 'a' at row 1 |
| 5 | A | `SELECT * FROM t` | 2, 2024-01-01 | 2, 2024-01-01 |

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

<a id="quotient-of-more-than-65-digits"></a>
## A quotient with 63 digits before the point: MySQL cuts it after 9 decimals, nadb gives 12

Both show 12 decimals. MySQL works with 81 digits at most and the last three are 0 then; nadb has them right, but not the same. A shorter quotient is equal (step 4).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (y DECIMAL(38,8), b DECIMAL(65,0))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (200000000000000000000000000000, 5000000000000000000000000000000000)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT y * b / 1.5 FROM t` | 666666666666666666666666666666666666666666666666666666666666666.666666666667 | 666666666666666666666666666666666666666666666666666666666666666.666666666000 |
| 4 | A | `SELECT y * b / 1500 FROM t` | 666666666666666666666666666666666666666666666666666666666666.666666666667 | 666666666666666666666666666666666666666666666666666666666666.666666666667 |

<a id="date-into-bigint-refused"></a>
## A date or time set into a BIGINT, DOUBLE or DECIMAL: MySQL stores it as a number, nadb refuses

MySQL writes 2024-01-01 10:11:12 as 20240101101112. nadb gives an error and changes nothing.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a BIGINT, b DOUBLE, d DECIMAL(20,2), c DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, 1, '2024-01-01 10:11:12')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ok, 1 row(s) |
| 4 | A | `UPDATE t SET b = c` | ERROR 1265: Data truncated for column 'b' at row 1 | ok, 1 row(s) |
| 5 | A | `UPDATE t SET d = c` | ERROR 1366: Incorrect decimal value: '2024-01-01 10:11:12' for column 'd' at row 1 | ok, 1 row(s) |
| 6 | A | `SELECT * FROM t` | 1, 1, 1.00, 2024-01-01 10:11:12 | 20240101101112, 20240101101112, 20240101101112.00, 2024-01-01 10:11:12 |

<a id="float-shown-with-more-digits"></a>
## FLOAT: both store the same number, nadb shows more of its digits

MySQL shows a FLOAT with six digits, nadb with as many as tell it apart from its neighbours. The last step shows that the stored number is the same. A prepared statement gets the same on both.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 4.134917993754883E8), (2, 1234.5678)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT a FROM t ORDER BY id` | 413491800 / 1234.5677 | 413492000 / 1234.57 |
| 4 | A | `prepare all: SELECT a FROM t ORDER BY id` | ok | ok |
| 5 | A | `execute all []` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |
| 6 | A | `SELECT a + 0e0 FROM t ORDER BY id` | 413491808 / 1234.5677490234375 | 413491808 / 1234.5677490234375 |

<a id="float-as-text"></a>
## FLOAT made into text: 0.1 becomes 0.10000000149011612

CONCAT, CAST AS CHAR and GROUP_CONCAT show the digits of the stored number as a DOUBLE. MySQL gives 0.1.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (0.1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT CONCAT(a) FROM t` | 0.10000000149011612 | 0.1 |
| 4 | A | `SELECT CAST(a AS CHAR) FROM t` | 0.10000000149011612 | 0.1 |
| 5 | A | `SELECT GROUP_CONCAT(a) FROM t` | 0.10000000149011612 | 0.1 |
| 6 | A | `SELECT a = 0.1, CONCAT(a) = '0.1' FROM t` | 0, 0 | 0, 1 |

<a id="float-with-decimals-not-rounded"></a>
## FLOAT(10,3): nadb stores the number without rounding it to three decimals

MySQL rounds when it stores. nadb keeps more than the column was made for, so sums and comparisons can differ.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a FLOAT(10,3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1234.56789)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT a FROM t` | 1234.5679 | 1234.568 |
| 4 | A | `SELECT a + 0e0 FROM t` | 1234.56787109375 | 1234.5679931640625 |
| 5 | A | `SELECT COUNT(*) FROM t WHERE a + 0e0 > 1234.5679` | 0 | 1 |

<a id="mysql-json-beside-an-equal-text"></a>
## JSON = text next to a join of two equal texts: MySQL compares the other text

`r.j = q.g` compares the JSON "a" with 'A ', which is false, as step 9 shows on both. Because the join has `p.g = q.g`, MySQL's optimizer puts p.g ('a') where q.g was written. Step 8 says the same join in a way the optimizer does not look through.

**Claim: they differ: MySQL is wrong.** Steps that differ: 7. MySQL itself gives nadb's answer of step 7 in step 8.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 8. MySQL itself gives nadb's answer of step 8 in step 9.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 7, 9. MySQL itself gives nadb's answer of step 7 in step 8. MySQL itself gives nadb's answer of step 9 in step 10.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y VARCHAR(12) COLLATE utf8mb4_bin, KEY (y))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '9\t'), (2, '9'), (3, '9 '), (4, '8'), (5, '7'), (6, '9a')` | ok, 6 row(s) | ok, 6 row(s) |
| 3 | A | `SELECT id FROM t WHERE y LIKE '9%' ORDER BY id` | 1 / 2 / 3 / 6 | 2 / 3 / 6 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (y) WHERE y LIKE '9%' ORDER BY id` | 1 / 2 / 3 / 6 | 1 / 2 / 3 / 6 |

<a id="mysql-text-by-hash"></a>
## GROUP BY and UNION of equal texts with characters without weight: MySQL counts them apart

The second text is '{', a space, a combining accent and a zero-width joiner: equal to '{' (step 3). COUNT(DISTINCT) and GROUP BY with a sort count one, GROUP BY and UNION with a temporary table two.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4, 6. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, u VARCHAR(9), KEY k (u(2)))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, CONVERT(x'617F63' USING utf8mb4)), (2, 'b')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t FORCE INDEX (k) WHERE u > 'ab' ORDER BY id` | 1 / 2 | 2 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (k) WHERE u > 'ab' ORDER BY id` | 1 / 2 | 1 / 2 |

<a id="mysql-range-checked-before-analyze"></a>
## SUM over a range that hangs on the outer row (t.y >= o.x)

With the index, without it, and after FLUSH TABLE. Oracle's own builds of 8.0.45 and 8.0.46 gave NULL for rows that have values.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, KEY (y, x)) STATS_AUTO_RECALC=0` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 0, 2), (2, NULL, 2), (3, NULL, 0), (4, 3, 3), (5, 1, 2), (6, 4, 2), (7, 3, 0), (8, 4, 3), (9, 1, 1), (10, 1, 2)` | ok, 10 row(s) | ok, 10 row(s) |
| 3 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY 1` | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 |
| 4 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t IGNORE INDEX (y) WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY 1` | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 |
| 5 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY o.y, o.x` | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null |
| 6 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t IGNORE INDEX (y) WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY o.y, o.x` | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null |
| 7 | A | `SELECT SUM(y) FROM t WHERE x IS NOT NULL AND y >= 3` | 6 | 6 |
| 8 | A | `FLUSH TABLE t` | ok | ok |
| 9 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY 1` | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 |

<a id="distinct-not-exists"></a>
## SELECT DISTINCT by an index with NOT EXISTS: MySQL loses the row

By the index MySQL looks at one row of each group and drops the group when NOT EXISTS is false for that row. Without the index, and without DISTINCT (step 8), the row is there.

**Claim: they differ: MySQL is wrong.** Steps that differ: 6. MySQL itself gives nadb's answer of step 6 in step 7.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 5, 7, 9, 11. MySQL itself gives nadb's answer of step 5 in step 6. MySQL itself gives nadb's answer of step 7 in step 8. MySQL itself gives nadb's answer of step 9 in step 10. MySQL itself gives nadb's answer of step 11 in step 12.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 5. MySQL itself gives nadb's answer of step 5 in step 7.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 5, 7. MySQL itself gives nadb's answer of step 5 in step 6. MySQL itself gives nadb's answer of step 7 in step 8.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y YEAR, KEY (y))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 2005), (2, '0000'), (3, 1999)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id, y FROM t WHERE y <= 1900 ORDER BY id` | 2, 0 | (no rows) |
| 4 | A | `SELECT id, y FROM t IGNORE INDEX (y) WHERE y <= 1900 ORDER BY id` | 2, 0 | 2, 0 |
| 5 | A | `SELECT id, y FROM t WHERE y BETWEEN 0 AND 1900 ORDER BY id` | 2, 0 | (no rows) |
| 6 | A | `SELECT id, y FROM t IGNORE INDEX (y) WHERE y BETWEEN 0 AND 1900 ORDER BY id` | 2, 0 | 2, 0 |

<a id="mysql-between-of-a-bin-key"></a>
## b BETWEEN 'A' AND 'a' on an indexed _bin column finds 'a' too

With the index, without it, and as >= AND <=. MySQL 8 lost the row by the index.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARCHAR(8) COLLATE utf8mb4_bin, c CHAR(4) COLLATE utf8mb4_bin, KEY (b), KEY (c))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'a', 'a'), (2, 'A', 'A'), (3, 'b', 'b'), (4, '', '')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `SELECT id FROM t WHERE b BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 1 / 2 |
| 4 | A | `SELECT id FROM t IGNORE INDEX (b) WHERE b BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 1 / 2 |
| 5 | A | `SELECT id FROM t WHERE b >= 'A' AND b <= 'a' ORDER BY id` | 1 / 2 | 1 / 2 |
| 6 | A | `SELECT id FROM t WHERE c BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 1 / 2 |
| 7 | A | `SELECT id FROM t IGNORE INDEX (c) WHERE c BETWEEN 'A' AND 'a' ORDER BY id` | 1 / 2 | 1 / 2 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/comparison-operators.html#operator_between

<a id="mysql-keeps-first-outer-row-in-nested-with"></a>
## WITH that reads the outer row, one subquery further in: MySQL keeps the first row for all

The last two steps ask the same but for one more SELECT around the name. MySQL answers 1, 1, 1 to one and 1, 2, 4 to the other.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO p VALUES (1), (2), (4)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT p.id, (WITH w AS (SELECT p.id) SELECT (SELECT id FROM w)) v FROM p ORDER BY p.id` | 1, 1 / 2, 2 / 4, 4 | 1, 1 / 2, 1 / 4, 1 |
| 4 | A | `SELECT p.id, (WITH w AS (SELECT p.id) SELECT id FROM w) v FROM p ORDER BY p.id` | 1, 1 / 2, 2 / 4, 4 | 1, 1 / 2, 2 / 4, 4 |

<a id="mysql-average-rounded-for-a-key"></a>
## A whole-number key compared with an average: MySQL rounds the average first

The average of id is 5.5 and of x 1.9. MySQL looks 6 and 2 up in the index: the smallest id above 5.5 becomes 7, and x = 1.9 finds a 2. Without the index, or with the number written out (step 12), it answers as nadb.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4, 6, 8, 10, 13, 15. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7. MySQL itself gives nadb's answer of step 8 in step 9. MySQL itself gives nadb's answer of step 10 in step 11. MySQL itself gives nadb's answer of step 13 in step 14. MySQL itself gives nadb's answer of step 15 in step 16.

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

<a id="mysql-null-safe-row-of-a-subquery"></a>
## (NULL, 2) <=> (SELECT x, z ...) is 1 for two equal rows

Whole, taken apart, and against the columns. MySQL 8 said 0 for the whole.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (x INT, z INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (NULL, 2)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT (NULL, 2) <=> (SELECT x, z FROM t)` | 1 | 1 |
| 4 | A | `SELECT NULL <=> (SELECT x FROM t) AND 2 <=> (SELECT z FROM t)` | 1 | 1 |
| 5 | A | `SELECT (NULL, 2) <=> (x, z) FROM t` | 1 | 1 |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/comparison-operators.html#operator_equal-to ("(a, b) <=> (x, y)" is "(a <=> x) AND (b <=> y)")

<a id="min-of-its-own-order"></a>
## MIN(x) OVER (ORDER BY x ... ROWS) skips NULL

MySQL 8 gave NULL for rows that have values before them.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 3), (2, NULL), (3, 1)` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id, x, MIN(x) OVER (ORDER BY x, id ROWS UNBOUNDED PRECEDING) v FROM t ORDER BY id` | 1, 3, 1 / 2, null, null / 3, 1, 1 | 1, 3, 1 / 2, null, null / 3, 1, 1 |
| 4 | A | `SELECT id, x, MIN(x + 0) OVER (ORDER BY x, id ROWS UNBOUNDED PRECEDING) v FROM t ORDER BY id` | 1, 3, 1 / 2, null, null / 3, 1, 1 | 1, 3, 1 / 2, null, null / 3, 1, 1 |

<a id="unique-value-of-two-rows"></a>
## A value of a unique key that one transaction sees in two rows: MySQL finds one by the index, two without

A reads at REPEATABLE READ, B gives the value 10 up, A takes it for another row. A then sees 10 twice, on both databases (step 8). By the index MySQL shows only one of them. After the COMMIT there is one.

**Claim: they differ: MySQL is wrong.** Steps that differ: 9. MySQL itself gives nadb's answer of step 9 in step 10.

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

<a id="json-last-digit"></a>
## A number in a JSON text is read to its last digit

MySQL 8 read 25e119 as its neighbour.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT CAST(CAST('25e119' AS JSON) AS CHAR), CAST(CAST('18446744073719551615' AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.5e120, 1.844674407371955e19 |
| 2 | A | `SELECT CAST(CAST(25e119 AS JSON) AS CHAR), CAST(CAST(18446744073719551615e0 AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.5e120, 1.844674407371955e19 |

<a id="time-between-no-time"></a>
## TIME BETWEEN 'nope' AND '11:00': MySQL finds rows, and none with >= AND <=

The manual makes the two the same.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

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

**Claim: they differ: MySQL is wrong.** Steps that differ: 4, 6. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7.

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

<a id="other-numbers-stored-from-bytes"></a>
## INSERT ... SELECT of bytes or an ENUM into a number, sql_mode '': another number is stored

The bytes '12' are the number 12 in MySQL; nadb stores 12594, which is 0x3132. An ENUM is stored as 0, not as its place in the list. In strict mode nadb refuses the ENUM (step 10).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 8, 10.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARBINARY(30), e ENUM('b', 'a'))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '12', 'a')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `CREATE TABLE u (id INT PRIMARY KEY, i INT, n DECIMAL(10,0))` | ok | ok |
| 4 | A | `SET sql_mode = ''` | ok | ok |
| 5 | A | `INSERT INTO u (id, i) SELECT 1, b FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `INSERT INTO u (id, i) SELECT 2, e FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `INSERT INTO u (id, n) SELECT 3, b FROM t` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT * FROM u` | 1, 12594, null / 2, 0, null / 3, null, 12594 | 1, 12, null / 2, 2, null / 3, null, 12 |
| 9 | A | `SET sql_mode = 'STRICT_TRANS_TABLES'` | ok | ok |
| 10 | A | `INSERT INTO u (id, i) SELECT 4, e FROM t` | ERROR 1366: Incorrect integer value: 'a' for column 'i' at row 1 | ok, 1 row(s) |

<a id="number-changed-to-a-set"></a>
## ALTER of a SMALLINT to a SET, strict: another set is stored

The number 12 is the member '12' in MySQL; nadb reads it as bits and stores two members, '12,x'.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, s SMALLINT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 12)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `ALTER TABLE t MODIFY s SET('b', 'a', '12', 'x')` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `SELECT s FROM t` | 12,x | 12 |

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

<a id="deviation-of-dates-and-times"></a>
## A date or time where a number is wanted: STDDEV, BIT_OR, d & 255, WHERE tm, SIN(d), SUM(tm) OVER ()

It is 20240101, and a time 100000. nadb took the digits up to the first - or : until 29 December 2026: every date of one year was the same number, STDDEV was 0, and WHERE tm left out 00:05:00. We had this for STDDEV only; it was so wherever a function, an operator or a condition takes a number. Our tests gave numbers to such functions, and dates to functions of dates.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, d DATE, d3 DATETIME(3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '2024-01-01', '2024-01-01 10:11:12.678'), (2, '00:05:00', '2024-01-02', '2024-01-31 23:59:59.5'), (3, '11:00:01', '2024-01-04', '2024-01-04')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT SUM(tm), SUM(d) FROM t` | 210501, 60720307 | 210501, 60720307 |
| 4 | A | `SELECT ROUND(STDDEV(tm), 3), ROUND(STDDEV(d), 3) FROM t` | 49430.916, 1.247 | 49430.916, 1.247 |
| 5 | A | `SELECT ROUND(VAR_SAMP(d), 3) FROM t` | 2.333 | 2.333 |
| 6 | A | `SELECT BIT_AND(tm), BIT_OR(d) FROM t` | 160, 20240111 | 160, 20240111 |
| 7 | A | `SELECT d & 255, d3 \| 0, ~d, CAST(d3 AS SIGNED) FROM t ORDER BY id` | 229, 20240101101113, 18446744073689311514, 20240101101113 / 230, 20240201000000, 18446744073689311513, 20240201000000 / 232, 20240104000000, 18446744073689311511, 20240104000000 | 229, 20240101101113, 18446744073689311514, 20240101101113 / 230, 20240201000000, 18446744073689311513, 20240201000000 / 232, 20240104000000, 18446744073689311511, 20240104000000 |
| 8 | A | `SELECT id FROM t WHERE tm ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |
| 9 | A | `SELECT IF(tm, 1, 0), NOT tm, tm IS TRUE FROM t WHERE id = 2` | 1, 0, 1 | 1, 0, 1 |
| 10 | A | `SELECT id, SUM(tm) OVER (ORDER BY id) s, BIT_OR(d) OVER (ORDER BY id) b FROM t` | 1, 100000, 20240101 / 2, 100500, 20240103 / 3, 210501, 20240111 | 1, 100000, 20240101 / 2, 100500, 20240103 / 3, 210501, 20240111 |
| 11 | A | `SELECT ROUND(SIN(d), 6), FORMAT(tm, 1), LEFT('abc', tm), INTERVAL(tm, 5, 1000) FROM t WHERE id = 1` | 0.697397, 100,000.0, abc, 2 | 0.697397, 100,000.0, abc, 2 |
| 12 | A | `SELECT (SELECT MAX(tm) FROM t) + 0 v` | 110001 | 110001 |

<a id="integer-read-from-a-text"></a>
## WEEK(day, '-1e3'): nadb takes another mode for a text that begins with a negative number

LEFT('abc', '2x'), ROUND(n, '2x') and FROM_DAYS('738000 x') read the integer the text begins with, on both. WEEK does so too, but for '-1e3' nadb gives week 52 and MySQL 9.7.4 week 1. MySQL 8 gave 52 as well. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2x'), (2, ' 1.9'), (3, 'x'), (4, '-1e3')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `SELECT LEFT('abc', s), SUBSTR('abc', s), INSERT('abcd', 1, s, 'x'), REPEAT('a', s) FROM t ORDER BY id` | ab, bc, xcd, aa / a, abc, xbcd, a / , , xabcd,  / , c, x,  | ab, bc, xcd, aa / a, abc, xbcd, a / , , xabcd,  / , c, x,  |
| 4 | A | `SELECT SUBSTRING_INDEX('a.b.c', '.', s), WEEK('2023-01-01', s), MAKEDATE(2024, s), MAKETIME(s, 1, 1) FROM t ORDER BY id` | a.b, 1, 2024-01-02, 02:01:01 / a, 0, 2024-01-01, 01:01:01 / , 1, null, 00:01:01 / c, 52, null, -01:01:01 | a.b, 1, 2024-01-02, 02:01:01 / a, 0, 2024-01-01, 01:01:01 / , 1, null, 00:01:01 / c, 1, null, -01:01:01 |
| 5 | A | `SELECT FROM_DAYS('738000 x'), LEFT('abc', 2.5e0)` | 2020-07-29, ab | 2020-07-29, ab |
| 6 | A | `SHOW WARNINGS` | Warning, 1292, Truncated incorrect INTEGER value: '738000 x' | Warning, 1292, Truncated incorrect INTEGER value: '738000 x' |

<a id="json-array-insert-through-an-object"></a>
## JSON_ARRAY_INSERT(j, '$[0].a[5]', v) where j is an object: nothing is inserted

In JSON_SET and JSON_ARRAY_APPEND $[0] of an object is the object, in JSON_ARRAY_INSERT it is not. nadb took it for the object everywhere until 29 December 2026. Found by compare with another seed; our own cases had arrays there.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, j JSON)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '{"a": [1, 2]}'), (2, '[{"a": [1, 2]}]')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id, JSON_ARRAY_INSERT(j, '$[0].a[5]', 9) v, JSON_ARRAY_INSERT(j, '$.a[0]', 9) w FROM t ORDER BY id` | 1, {"a": [1, 2]}, {"a": [9, 1, 2]} / 2, [{"a": [1, 2, 9]}], [{"a": [1, 2]}] | 1, {"a": [1, 2]}, {"a": [9, 1, 2]} / 2, [{"a": [1, 2, 9]}], [{"a": [1, 2]}] |
| 4 | A | `SELECT JSON_SET(j, '$[0].a[5]', 9) v, JSON_ARRAY_APPEND(j, '$[0].a', 9) w FROM t WHERE id = 1` | {"a": [1, 2, 9]}, {"a": [1, 2, 9]} | {"a": [1, 2, 9]}, {"a": [1, 2, 9]} |

<a id="octal-of-a-decimal"></a>
## OCT(9.5), BIN(n) of a number with a fraction: cut, not rounded

nadb rounded a DECIMAL first (12 for 11) until 29 December 2026, and past 64 bits it wrapped or gave the digits as they were. CONV had it right. Our tests gave integers to OCT and BIN.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT OCT(9.5), BIN(9.6), OCT(9.6e0), BIN(-1.5), OCT(18446744073709551616), OCT(1e20), BIN(3)` | 11, 1001, 11, 1111111111111111111111111111111111111111111111111111111111111111, 1777777777777777777777, 1, 11 | 11, 1001, 11, 1111111111111111111111111111111111111111111111111111111111111111, 1777777777777777777777, 1, 11 |
| 2 | A | `SELECT CONV('', 10, 8), OCT('')` | null, null | null, null |

<a id="sum-of-distinct-texts"></a>
## SUM(DISTINCT s), AVG(DISTINCT s) of a VARCHAR: '2' and '2.0' are one number

nadb took the texts that differ, MySQL the numbers: 4 for 2 until 29 December 2026, and 4048 for 2024 over two dates in a VARCHAR. COUNT(DISTINCT s) counts texts on both. And the SUM of a VARBINARY over one row was that value, 'a', not 0. Our tests had DISTINCT sums of numbers only.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, g INT, s VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1, '2'), (2, 1, '2.0'), (3, 1, '2x'), (4, 2, '2024-01-01'), (5, 2, '2024-05-06')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT g, SUM(DISTINCT s), AVG(DISTINCT s), COUNT(DISTINCT s) FROM t GROUP BY g ORDER BY g` | 1, 2, 2, 3 / 2, 2024, 2024, 2 | 1, 2, 2, 3 / 2, 2024, 2024, 2 |
| 4 | A | `SELECT SUM(CAST(s AS BINARY)) v FROM t WHERE id = 3` | 2 | 2 |
| 5 | A | `CREATE TABLE u (v VARBINARY(9))` | ok | ok |
| 6 | A | `INSERT INTO u VALUES ('a')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `SELECT SUM(v) v FROM u` | 0 | 0 |

<a id="date-beside-a-number"></a>
## GREATEST(d, 5), LAST_DAY of a TIME, and a sum over rows of which some are dates and some numbers

GREATEST(d, 5): MySQL reads 5 as a date and gives d, nadb compares texts and gives 5. A TIME as a date is that of today in MySQL, 2010 for 10:00:00 in nadb. AVG(IF(.., d, 6)) OVER () is a DOUBLE with four digits shown in MySQL (and takes 2024 for the date, where the same AVG without OVER takes 20240101); with a TIME in the place of 6 MySQL adds DATETIMEs, nadb 2024. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, tm TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-01', '10:00:00'), (2, '2024-01-02', '00:05:00'), (3, '2023-01-01', '00:00:01')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT GREATEST(d, 5), LEAST(d, 5) FROM t ORDER BY id` | 5, 2024-01-01 / 5, 2024-01-02 / 5, 2023-01-01 | 2024-01-01, 2000-00-05 / 2024-01-02, 2000-00-05 / 2023-01-01, 2000-00-05 |
| 4 | A | `SELECT LAST_DAY(tm) = LAST_DAY(CURDATE()) a, CAST(tm AS YEAR) = YEAR(CURDATE()) b FROM t ORDER BY id` | null, 0 / null, 0 / null, 0 | 1, 1 / 1, 1 / 1, 1 |
| 5 | A | `SELECT id, AVG(IF(id = 1, d, 6)) OVER () a FROM t` | 1, 678.6666666666666 / 2, 678.6666666666666 / 3, 678.6666666666666 | 1, 678.6666666666666 / 2, 678.6666666666666 / 3, 678.6666666666666 |
| 6 | A | `SELECT AVG(IF(id = 1, d, 6)) a FROM t` | 6746704.333333333 | 6746704.333333333 |

<a id="year-zero-as-text"></a>
## A YEAR of 0 as a text: 0000 in MySQL, 0 in nadb

CONCAT, LENGTH, MD5 and CAST(y AS CHAR) take the text of the number. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, y YEAR)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 0), (2, 1999)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT y FROM t ORDER BY id` | 0 / 1999 | 0 / 1999 |
| 4 | A | `SELECT CONCAT(y, 'x'), LENGTH(y), CAST(y AS CHAR) FROM t ORDER BY id` | 0x, 1, 0 / 1999x, 4, 1999 | 0000x, 4, 0000 / 1999x, 4, 1999 |

<a id="char-using-of-no-text"></a>
## CHAR(n USING utf8mb4) of bytes that are no text: nadb does not warn, and gives NULL without strict mode too

In strict mode both give NULL. Without it MySQL gives the part before those bytes. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 2, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT HEX(CHAR(65, 200 USING utf8mb4)) v` | null | null |
| 2 | A | `SHOW WARNINGS` | (no rows) | Warning, 1300, Invalid utf8mb4 character string: 'C8' |
| 3 | A | `SET sql_mode = ''` | ok | ok |
| 4 | A | `SELECT HEX(CHAR(65, 200 USING utf8mb4)) v` | null | 41 |

<a id="minus-a-datetime"></a>
## -d, ABS(d) of a DATETIME(3): MySQL loses its last digits

It goes through a DOUBLE there, which has 16 digits: 10:11:12.678 becomes 12.680, and 01:01:01.999 becomes 01:01:02.000. 0 - d has them all.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATETIME(3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-01 10:11:12.678'), (2, '2024-01-03 01:01:01.999')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id, -d v FROM t ORDER BY id` | 1, -20240101101112.678 / 2, -20240103010101.999 | 1, -20240101101112.68 / 2, -20240103010102 |
| 4 | A | `SELECT id, 0 - d v FROM t ORDER BY id` | 1, -20240101101112.678 / 2, -20240103010101.999 | 1, -20240101101112.678 / 2, -20240103010101.999 |

<a id="base-of-a-constant-date"></a>
## OCT(DATE '2024-05-06') of a constant is the same number in each row

MySQL 8 gave another number from the second row on; 9.7.4 gives 3750, octal for 2024, in each.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1), (2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT OCT(DATE '2024-05-06') v FROM t WHERE id = 1` | 3750 | 3750 |
| 4 | A | `SELECT MAX(v) FROM (SELECT id, OCT(DATE '2024-05-06') v FROM t LIMIT 9) q` | 3750 | 3750 |
| 5 | A | `SELECT MAX(v) FROM (SELECT id, OCT(DATE '2024-05-06') v FROM t WHERE id = 2 LIMIT 9) q` | 3750 | 3750 |

<a id="date-or-datetime-in-a-sum"></a>
## SUM(COALESCE(d, dt)) of a DATE and a DATETIME adds the numbers of DATETIMEs

COALESCE(d, dt) is a DATETIME, with + 0 and without. MySQL 8 took the number of the DATE in SUM.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, dt DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-01', '2024-01-01 10:11:12'), (2, NULL, '2024-01-03 00:00:01')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT SUM(COALESCE(d, dt)) v FROM t` | 40480204000001 | 40480204000001 |
| 4 | A | `SELECT SUM(COALESCE(d, dt) + 0) v FROM t` | 40480204000001 | 40480204000001 |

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

<a id="time-in-a-mixed-list"></a>
## TIME IN (column, '10:0') reads each as a time, TIME = column does not

In a list MySQL reads a text as a time, so that '9:30' and '10:0' are found; with = a TIME and a text column compare as texts (step 4). nadb compared the constant as a text too and lost rows until 29 December 2026.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(30))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '9:30'), (2, '11:00:00', '10:0'), (3, '09:30:00', '09:30:00')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN (s, '10:0') ORDER BY id` | 1 / 3 | 1 / 3 |
| 4 | A | `SELECT id FROM t WHERE tm = s OR tm = '10:0' ORDER BY id` | 1 / 3 | 1 / 3 |

<a id="time-in-a-subquery"></a>
## TIME IN (SELECT text) compares texts, as a join does

'10:00:00' is not '10:0'. With IN and a subquery nadb compared them as times until 29 December 2026: it found, and DELETED, rows that are not equal.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 2 | A | `CREATE TABLE u (s VARCHAR(30))` | ok | ok |
| 3 | A | `INSERT INTO t VALUES (1, '10:00:00'), (2, '09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `INSERT INTO u VALUES ('10:0'), ('09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT t.id FROM t JOIN u ON t.tm = u.s` | 2 | 2 |
| 6 | A | `SELECT id FROM t WHERE tm IN (SELECT s FROM u) ORDER BY id` | 2 | 2 |
| 7 | A | `DELETE FROM t WHERE tm IN (SELECT s FROM u)` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT id FROM t` | 1 | 1 |

<a id="mysql-time-in-constants"></a>
## TIME IN ('10:0', 'nope') finds '10:0'

A constant that is no time, or NULL, does not hide the others. MySQL 8 found nothing.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00'), (2, '09:30:00')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN ('10:0', 'nope')` | 1 | 1 |
| 4 | A | `SELECT id FROM t WHERE tm = '10:0' OR tm = 'nope'` | 1 | 1 |
| 5 | A | `SELECT id FROM t WHERE tm IN ('10:0', NULL)` | 1 | 1 |
| 6 | A | `SELECT id FROM t WHERE tm = '10:0' OR tm = NULL` | 1 | 1 |

<a id="text-with-a-character-set-in-a-table"></a>
## A text with its character set (_utf8mb4'x') in a CHECK, a generated column or a default

mysqldump of MySQL 8 writes every such text so. nadb refused the table with 1305 until 29 December 2026, and nadb restore did not make it.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(9) DEFAULT (CONCAT(_utf8mb4'a', _utf8mb4'b')), g VARCHAR(20) GENERATED ALWAYS AS (CONCAT(id, _utf8mb4'-', s)) STORED, CHECK (s <> _utf8mb4'x'))` | ok | ok |
| 2 | A | `INSERT INTO t (id) VALUES (1)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `INSERT INTO t (id, s) VALUES (2, 'X')` | ERROR 3819: Check constraint 't_chk_1' is violated. | ERROR 3819: Check constraint 't_chk_1' is violated. |
| 4 | A | `SELECT * FROM t` | 1, ab, 1-ab | 1, ab, 1-ab |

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

<a id="time-in-with-a-text-that-is-none"></a>
## UPDATE and DELETE with tm IN (s, '10:0') where s holds no time is refused

In strict mode MySQL answers 1292 and changes nothing when the column s has a text that is no time. nadb 0.1.0 took that text as not equal, as both do in a SELECT, and changed the rows that are equal; since 9d427dd it refuses too.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', 'abc'), (2, '11:00:00', '11:0'), (3, '12:00:00', '1:0')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN (s, '10:0') ORDER BY id` | 1 / 2 | 1 / 2 |
| 4 | A | `UPDATE t SET s = 'hit' WHERE tm IN (s, '10:0')` | ERROR 1292: Truncated incorrect time value: 'abc' | ERROR 1292: Truncated incorrect time value: 'abc' |
| 5 | A | `DELETE FROM t WHERE tm IN (s, '10:0')` | ERROR 1292: Truncated incorrect time value: 'abc' | ERROR 1292: Truncated incorrect time value: 'abc' |
| 6 | A | `SELECT * FROM t ORDER BY id` | 1, 10:00:00, abc / 2, 11:00:00, 11:0 / 3, 12:00:00, 1:0 | 1, 10:00:00, abc / 2, 11:00:00, 11:0 / 3, 12:00:00, 1:0 |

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

<a id="prepared-keeps-the-collation"></a>
## A prepared statement after SET NAMES: 'a' = 'A' keeps its answer

In MySQL the texts of a prepared statement keep the collation of the PREPARE.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `PREPARE p FROM "SELECT 'a' = 'A', ? = 'A', COLLATION('a')"` | ok | ok |
| 3 | A | `SET @a = 'a'` | ok | ok |
| 4 | A | `EXECUTE p USING @a` | 1, 1, utf8mb4_0900_ai_ci | 1, 1, utf8mb4_0900_ai_ci |
| 5 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_bin` | ok | ok |
| 6 | A | `EXECUTE p USING @a` | 1, 1, utf8mb4_0900_ai_ci | 1, 1, utf8mb4_0900_ai_ci |

<a id="prefix-key-and-no-weight"></a>
## A key on the first characters: an equal text with a character without weight is never found, not even with IGNORE INDEX

The second text is 'a', a zero-width joiner and 'b', equal to 'ab' on both (step 3). MySQL misses it by the key and finds it without. nadb uses the key also where the statement forbids it. We had said MySQL does the same.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, b VARCHAR(9), KEY k (b(2)))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 'ab'), (2, CONVERT(x'61E2808D62' USING utf8mb4)), (3, 'x'), (4, 'y'), (5, 'z')` | ok, 5 row(s) | ok, 5 row(s) |
| 3 | A | `SELECT id, CONCAT(b) = 'ab' FROM t WHERE id < 3 ORDER BY id` | 1, 1 / 2, 1 | 1, 1 / 2, 1 |
| 4 | A | `SELECT id FROM t FORCE INDEX (k) WHERE b = 'ab' ORDER BY id` | 1 | 1 |
| 5 | A | `SELECT id FROM t IGNORE INDEX (k) WHERE b = 'ab' ORDER BY id` | 1 | 1 / 2 |

<a id="doubles-as-text"></a>
## A DOUBLE made into text: -0 becomes 0, 4.4e-5 is written out

Also stored, where a DOUBLE is set into a text column. The second was in no list: the random comparison met it with another seed.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, f DOUBLE, v VARCHAR(40))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, -0.0e0, NULL), (2, 9, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT CONCAT(f) FROM t WHERE id = 1` | 0 | -0 |
| 4 | A | `UPDATE t SET v = f` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT v FROM t ORDER BY id` | 0 / 9 | -0 / 9 |
| 6 | A | `SELECT CONCAT(1e0 / 22500), CONCAT(1e0 / 3)` | 0.000044444444444444447, 0.3333333333333333 | 4.4444444444444447e-5, 0.3333333333333333 |

<a id="union-of-times"></a>
## UNION of TIME and TIME(3): nadb gives values of two shapes

10:00:00 and 10:00:00.000 are one value in MySQL's UNION and two in nadb's, so nadb answers with a row more. CREATE TABLE AS of it: see create-table-as-types.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a TIME, b TIME(3))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES ('10:00:00', '10:00:00.000')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT a FROM t UNION SELECT b FROM t` | 10:00:00 / 10:00:00.000 | 10:00:00.000 |

<a id="if-of-a-date-and-a-text"></a>
## UNIX_TIMESTAMP(IF(x, date, text)): 0 where MySQL gives NULL

For a text that is no date. The digits after the second differ too.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, s VARCHAR(30), i INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-02', 'nope', 0)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT UNIX_TIMESTAMP(IF(i > 0, d, s)) FROM t` | 0 | null |

<a id="number-as-a-time"></a>
## MINUTE of COALESCE with a number and a text: nadb gives 59, MySQL 0

nadb clips the value to the largest time, 838:59:59, as MySQL 8 did. MySQL 9.7.4 gives 0. HOUR('19990731') is 838 on both. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 1.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT EXTRACT(MINUTE FROM COALESCE(19990731, '20240915')), HOUR('19990731')` | 59, 838 | 0, 838 |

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

<a id="date-above-a-variable-refused"></a>
## d > @v with a text that is no date: refused

MySQL compares as texts. (With = both refuse it.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES ('2026-01-02')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SET @v = 'ab'` | ok | ok |
| 4 | A | `SELECT COUNT(*) FROM t WHERE d < @v` | ERROR 1525: Incorrect DATE value: 'ab' | 0 |
| 5 | A | `SELECT COUNT(*) FROM t WHERE d = @v` | ERROR 1525: Incorrect DATE value: 'ab' | ERROR 1525: Incorrect DATE value: 'ab' |

<a id="parameter-beside-a-null-refused"></a>
## UPDATE t SET v = IFNULL(i, ?) with '7.9': refused as too long

nadb writes the number with 30 digits after the point and then finds it too long for VARCHAR(9). Found while asking the old entry about COALESCE again, which is gone.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 4, 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, i INT, v VARCHAR(9))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 5, 'q'), (2, NULL, 'q')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare p: UPDATE t SET v = IFNULL(i, ?)` | ok | ok |
| 4 | A | `execute p ["7.9"]` | ERROR 1406: Data too long for column 'v' at row 1 | ok, 2 row(s) |
| 5 | A | `SELECT v FROM t ORDER BY id` | q / q | 5 / 7.9 |

<a id="prepare-looks-up-no-names"></a>
## PREPARE of a statement with an unknown column is taken

MySQL refuses the PREPARE, nadb each EXECUTE. (An unknown table is refused at the PREPARE by both.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `PREPARE p FROM 'SELECT * FROM nowhere'` | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist |
| 2 | A | `EXECUTE p` | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE |
| 3 | A | `prepare q: SELECT nope` | ok | ERROR 1054: Unknown column 'nope' in 'field list' |

<a id="range-below-zero"></a>
## RANGE 2 PRECEDING over an unsigned column: MySQL refuses where the bound is below 0

Also with other modes. We had this as accepted; MySQL's error follows its rule for unsigned subtraction, and nadb does not follow the rule here. (sql_mode NO_UNSIGNED_SUBTRACTION, which switches the rule off, is refused by nadb.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, u INT UNSIGNED)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 1), (2, 5)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT id, SUM(u) OVER (ORDER BY u RANGE 2 PRECEDING) v FROM t ORDER BY id` | 1, 1 / 2, 5 | ERROR 1690: BIGINT UNSIGNED value is out of range in '(<cache>(`nadb_receipt`.`t`.`u`) - 2)' |
| 4 | A | `SET sql_mode = 'NO_UNSIGNED_SUBTRACTION'` | ERROR 1235: sql_mode NO_UNSIGNED_SUBTRACTION is not supported yet | ok |

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/out-of-range-and-overflow.html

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

<a id="grouped-through-an-outer-join"></a>
## A column that is equal to the grouped one only by USING: nadb answers what MySQL refuses

Through a RIGHT JOIN a.v is NULL for some rows and not for others, so a group has no one value: MySQL is right to refuse. The other two are names that MySQL does not know in HAVING.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE a (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `CREATE TABLE b (id INT PRIMARY KEY, v INT)` | ok | ok |
| 3 | A | `INSERT INTO a VALUES (1, 5)` | ok, 1 row(s) | ok, 1 row(s) |
| 4 | A | `INSERT INTO b VALUES (1, 5), (2, 5)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT a.v, COUNT(*) FROM a RIGHT JOIN b USING (id, v) GROUP BY b.v` | 5, 2 | ERROR 1055: Expression #1 of SELECT list is not in GROUP BY clause and contains nonaggregated column 'nadb_receipt.a.v' which is not functionally dependent on columns in GROUP BY clause; this is incompatible with sql_mode=only_full_group_by |
| 6 | A | `SELECT b.v, COUNT(*) FROM a JOIN b USING (id, v) GROUP BY id, v HAVING a.v > 1` | 5, 1 | ERROR 1054: Unknown column 'a.v' in 'having clause' |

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

<a id="titles-under-ansi-quotes"></a>
## sql_mode ANSI_QUOTES: "a" + 1 is headed `a` + 1

A program that reads an answer by its titles, or a query around it that names the column, does not find it.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (a INT)` | ok | ok |
| 2 | A | `SET sql_mode = 'ANSI_QUOTES'` | ok | ok |
| 3 | A | `titles: SELECT "a" + 1 FROM t` | `a` + 1 | "a" + 1 |
| 4 | A | `SELECT COUNT(*) FROM (SELECT "a" + 1 FROM t) q WHERE `"a" + 1` = 2` | ERROR 1054: Unknown column '"a" + 1' in 'where clause' | 0 |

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

<a id="between-one-text-twice"></a>
## BETWEEN 'x' AND 'x' on a DATETIME is an error, BETWEEN 'x' AND 'y' is not

With the same constant twice MySQL makes = of it, and = refuses a text that is no date. A range of two texts, NOT BETWEEN and a list of several find nothing instead. An UPDATE or DELETE in strict mode is refused in each case.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2026-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT id FROM t WHERE d = '1'` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 4 | A | `SELECT id FROM t WHERE d BETWEEN '1' AND '1'` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 5 | A | `SELECT id FROM t WHERE d BETWEEN '1' AND '2'` | (no rows) | (no rows) |
| 6 | A | `SELECT id FROM t WHERE d NOT BETWEEN '1' AND '1'` | 1 | 1 |
| 7 | A | `SELECT id FROM t WHERE d IN ('1')` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 8 | A | `SELECT id FROM t WHERE d IN ('1', '2')` | (no rows) | (no rows) |
| 9 | A | `SELECT id FROM t WHERE (d, id) = ('1', 1)` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 10 | A | `DELETE FROM t WHERE d BETWEEN '1' AND '2'` | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 |
| 11 | A | `DELETE FROM t WHERE d IN ('1', '2')` | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 |
| 12 | A | `SELECT * FROM t` | 1, 2026-01-01 00:00:00 | 1, 2026-01-01 00:00:00 |

<a id="rows-in-list-no-date"></a>
## A text that is no date in a list of rows: MySQL passes over it, nadb refuses it

nadb reads (d, id) IN ((..), (..)) as d = .. AND id = .. OR ..., and = refuses the text. No wrong rows, but an error where MySQL has none. A difference of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2026-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT id FROM t WHERE (d, id) IN (('1', 1), ('2026-01-01', 1))` | ERROR 1525: Incorrect DATE value: '1' | 1 |

<a id="generation-expression-letters"></a>
## GENERATION_EXPRESSION: MySQL shows letters beyond ASCII wrongly

MySQL reads the bytes of the text as another character set and shows two letters for one, Ã¼ for ü. nadb shows the letter. Step 3 puts the letter back for the two (the bytes of ü read as latin1): then MySQL gives the text nadb gives.

**Claim: they differ: MySQL is wrong.** Steps that differ: 2. MySQL itself gives nadb's answer of step 2 in step 3.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (s VARCHAR(9), g INT AS (s IN ('ü', 'a')))` | ok | ok |
| 2 | A | `SELECT GENERATION_EXPRESSION FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND COLUMN_NAME = 'g'` | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) | (`s` in (_utf8mb4\'Ã¼\',_utf8mb4\'a\')) |
| 3 | A | `SELECT REPLACE(GENERATION_EXPRESSION, CONVERT(CAST('ü' AS BINARY) USING latin1), 'ü') FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND COLUMN_NAME = 'g'` | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) |

<a id="name-of-a-column-and-of-an-item"></a>
## A view with GROUP BY x where x is a column and also what another one is called: refused once the column is gone

MySQL settles at CREATE VIEW which of the two a name is: in GROUP BY the column, in ORDER BY the item if the name stands alone. nadb looked again at each use, went over to the other one when the column was gone, and answered 10, 2 (step 6). And the order of a view was not kept: LIMIT 2 gave other rows (step 10).

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET sql_mode = ''` | ok | ok |
| 2 | A | `CREATE TABLE g (id INT PRIMARY KEY, a INT, x INT)` | ok | ok |
| 3 | A | `INSERT INTO g VALUES (1, 10, 1), (2, 10, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 4 | A | `CREATE VIEW v AS SELECT a AS x, COUNT(*) n FROM g GROUP BY x` | ok | ok |
| 5 | A | `ALTER TABLE g DROP COLUMN x` | ok | ok |
| 6 | A | `SELECT * FROM v` | ERROR 1356: View 'nadb_receipt.v' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them | ERROR 1356: View 'nadb_receipt.v' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them |
| 7 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT)` | ok | ok |
| 8 | A | `INSERT INTO t VALUES (1, 30), (2, 20), (3, 10)` | ok, 3 row(s) | ok, 3 row(s) |
| 9 | A | `CREATE VIEW o AS SELECT id AS a, a AS b FROM t ORDER BY b` | ok | ok |
| 10 | A | `SELECT * FROM o LIMIT 2` | 3, 10 / 2, 20 | 3, 10 / 2, 20 |

<a id="with-query-of-the-row-before"></a>
## WITH in a subquery, read one subquery further in: MySQL gives the second row what it worked out for the first

c depends on o.y, so it is another one for each row of o: up to 2 for the first row, up to 3 for the second. MySQL makes it once and says 2 for both; asked for the second row alone (step 4), or without the inner subquery (step 5), it says 3. nadb says 3 always.

**Claim: they differ: MySQL is wrong.** Steps that differ: 3. MySQL itself gives nadb's answer of step 3 in step 4.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE o (id INT PRIMARY KEY, y INT)` | ok | ok |
| 2 | A | `INSERT INTO o VALUES (1, 1), (2, 2)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT MAX(m) FROM (SELECT id, (WITH c AS (SELECT y + 1 n) SELECT (SELECT MAX(n) FROM c)) m FROM o) q` | 3 | 2 |
| 4 | A | `SELECT MAX(m) FROM (SELECT id, (WITH c AS (SELECT y + 1 n) SELECT (SELECT MAX(n) FROM c)) m FROM o WHERE id = 2) q` | 3 | 3 |
| 5 | A | `SELECT id, (WITH c AS (SELECT y + 1 n) SELECT MAX(n) FROM c) m FROM o` | 1, 2 / 2, 3 | 1, 2 / 2, 3 |

<a id="text-by-prefix-key"></a>
## A key on the first characters of a text: in a range MySQL misses a row that belongs to it, nadb finds it

In MySQL's default collation 'ß' = 'ss'. A key of the first character holds 'ß' whole but only the 's' of 'ss', and MySQL looks for the cut value: by the key it misses the row, without the key (IGNORE INDEX) it finds it. The same with < and BETWEEN, and in UPDATE and DELETE. With = nadb misses the row as well: see prefix-key-and-no-weight.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4. MySQL itself gives nadb's answer of step 4 in step 5.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12), KEY v (v(1))) DEFAULT CHARSET utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `INSERT INTO t (id, v) VALUES (1, 'ß'), (2, 'ss'), (3, 'a')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT 'ß' <= 'ss' COLLATE utf8mb4_0900_ai_ci` | 1 | 1 |
| 4 | A | `SELECT id FROM t FORCE INDEX (v) WHERE v <= 'ss' ORDER BY id` | 1 / 2 / 3 | 2 / 3 |
| 5 | A | `SELECT id FROM t IGNORE INDEX (v) WHERE v <= 'ss' ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |

MySQL's manual: https://bugs.mysql.com/bug.php?id=20447 (the same with latin1_german2_ci, verified in 2006 and still open)

<a id="date-between-other-values"></a>
## v = ? given a number, then a date, then a text: nadb compares the date and the text as numbers

In MySQL a date makes the parameter a date from then on, also for texts after it, and a number after it makes it a number. In nadb the date leaves the number before it in force: the date does not find its day, the text finds every row of its year. Only a program that gives one prepared statement a Date object and other values in turn is hit.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 5, 6.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-11'), (2, '2024')` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare p: SELECT id FROM t WHERE v = ? ORDER BY id` | ok | ok |
| 4 | A | `execute p [2024]` | 1 / 2 | 1 / 2 |
| 5 | A | `execute p ["2024-05-11T00:00:00.000Z"]` | (no rows) | 1 |
| 6 | A | `execute p ["2024-05-11"]` | 1 / 2 | 1 |

<a id="number-through-a-union"></a>
## A number given to `v = ?` on a text column compares as a number, through a UNION too

MySQL 8 compared it as a text in the parts of the UNION and found only '7'.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(12))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '7'), (2, '007'), (3, '7.0'), (4, '8')` | ok, 4 row(s) | ok, 4 row(s) |
| 3 | A | `CREATE VIEW both_of AS SELECT id, v FROM t WHERE id < 3 UNION ALL SELECT id, v FROM t WHERE id > 2` | ok | ok |
| 4 | A | `prepare table: SELECT id FROM t WHERE v = ? ORDER BY id` | ok | ok |
| 5 | A | `execute table [7]` | 1 / 2 / 3 | 1 / 2 / 3 |
| 6 | A | `SELECT id FROM both_of WHERE v = 7 ORDER BY id` | 1 / 2 / 3 | 1 / 2 / 3 |
| 7 | A | `prepare union: SELECT id FROM both_of WHERE v = ? ORDER BY id` | ok | ok |
| 8 | A | `execute union [7]` | 1 / 2 / 3 | 1 / 2 / 3 |
| 9 | A | `SET optimizer_switch = 'derived_condition_pushdown=off'` | ok | ok |
| 10 | A | `prepare again: SELECT id FROM both_of WHERE v = ? ORDER BY id` | ok | ok |
| 11 | A | `execute again [7]` | 1 / 2 / 3 | 1 / 2 / 3 |

<a id="view-changed-by-a-later-column"></a>
## ORDER BY x + 0 in a view, x being its a + b: a column x added to the table later takes its place in MySQL

MySQL's manual: "The view definition is “frozen” at creation time and is not affected by subsequent changes to the definitions of the underlying tables." Yet MySQL looks this name up again: its SHOW CREATE VIEW goes from x to t.x (steps 5 and 9), and the rows turn round (steps 6 and 10). nadb keeps the x the view was made with. (Written as MySQL writes it, so that the two texts can be compared.)

**Claim: they differ: MySQL is wrong.** Steps that differ: 9, 10. MySQL itself gives nadb's answer of step 9 in step 5. MySQL itself gives nadb's answer of step 10 in step 6.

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

MySQL's manual: https://dev.mysql.com/doc/refman/9.7/en/create-view.html

<a id="kept-after-one-that-failed"></a>
## A kept statement that failed, then ran with a number, reads the text after it as a number

MySQL lets go of the parameter's type at the first execution after a change only. When the one before had failed (step 8), nadb did so at the second as well, and step 12 found the texts that are "A", not those that are 0 as numbers.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, v VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO p VALUES (1, '7'), (2, ''), (3, 'A')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SET optimizer_switch = 'derived_condition_pushdown=off'` | ok | ok |
| 4 | A | `prepare s: SELECT id FROM p WHERE v = ? ORDER BY id` | ok | ok |
| 5 | A | `execute s ["A"]` | 3 | 3 |
| 6 | A | `ALTER TABLE p RENAME COLUMN v TO w` | ok | ok |
| 7 | A | `SELECT 1` | 1 | 1 |
| 8 | A | `execute s ["A"]` | ERROR 1054: Unknown column 'v' in 'where clause' | ERROR 1054: Unknown column 'v' in 'where clause' |
| 9 | A | `ALTER TABLE p RENAME COLUMN w TO v` | ok | ok |
| 10 | A | `ALTER TABLE p MODIFY v VARCHAR(21)` | ok | ok |
| 11 | A | `execute s [7]` | 1 | 1 |
| 12 | A | `execute s ["A"]` | 2 / 3 | 2 / 3 |

<a id="kept-database-after-an-error"></a>
## A prepared statement whose table is dropped and made again writes to the database it was prepared in

Prepared in nadb_receipt, run (1146) and run again while another database is chosen that has the same table. After the error nadb took the database chosen by then: it changed the row of the other one (step 20).

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 7)` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `DROP DATABASE IF EXISTS {db}_two` | ok | ok |
| 4 | A | `CREATE DATABASE {db}_two` | ok, 1 row(s) | ok, 1 row(s) |
| 5 | A | `CREATE TABLE {db}_two.t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 6 | A | `INSERT INTO {db}_two.t VALUES (1, 9)` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `prepare s: UPDATE t SET v = v + 100 WHERE id = 1` | ok | ok |
| 8 | A | `prepare w: UPDATE t SET v = v + ? WHERE id = 1` | ok | ok |
| 9 | A | `PREPARE p FROM 'UPDATE t SET v = v + 100 WHERE id = 1'` | ok | ok |
| 10 | A | `USE {db}_two` | ok | ok |
| 11 | A | `DROP TABLE {db}.t` | ok | ok |
| 12 | A | `execute s []` | ERROR 1146: Table 'nadb_receipt.t' doesn't exist | ERROR 1146: Table 'nadb_receipt.t' doesn't exist |
| 13 | A | `execute w [100]` | ERROR 1146: Table 'nadb_receipt.t' doesn't exist | ERROR 1146: Table 'nadb_receipt.t' doesn't exist |
| 14 | A | `EXECUTE p` | ERROR 1146: Table 'nadb_receipt.t' doesn't exist | ERROR 1146: Table 'nadb_receipt.t' doesn't exist |
| 15 | A | `CREATE TABLE {db}.t (id INT PRIMARY KEY, v INT)` | ok | ok |
| 16 | A | `INSERT INTO {db}.t VALUES (1, 11)` | ok, 1 row(s) | ok, 1 row(s) |
| 17 | A | `execute s []` | ok, 1 row(s) | ok, 1 row(s) |
| 18 | A | `execute w [100]` | ok, 1 row(s) | ok, 1 row(s) |
| 19 | A | `EXECUTE p` | ok, 1 row(s) | ok, 1 row(s) |
| 20 | A | `SELECT v, (SELECT v FROM {db}_two.t) other FROM {db}.t` | 311, 9 | 311, 9 |
| 21 | A | `DROP DATABASE {db}_two` | ok, 1 row(s) | ok, 1 row(s) |

<a id="kept-session-after-a-set"></a>
## What a prepared SET changes in the session stays; its own texts keep the collation of the prepare

nadb put the collation of before the EXECUTE back afterwards, also when the statement itself had set it (step 4 said 1). COLLATION(...) in step 8 is that of the prepare, @@collation_connection the one of now.

**Claim: the same on both.** Steps that differ: none.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `PREPARE p FROM 'SET NAMES utf8mb4 COLLATE utf8mb4_bin'` | ok | ok |
| 3 | A | `EXECUTE p` | ok | ok |
| 4 | A | `SELECT 'A' = 'a', @@collation_connection` | 0, utf8mb4_bin | 0, utf8mb4_bin |
| 5 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 6 | A | `PREPARE q FROM 'SELECT COLLATION(''a''), @@collation_connection'` | ok | ok |
| 7 | A | `SET collation_connection = utf8mb4_general_ci` | ok | ok |
| 8 | A | `EXECUTE q` | utf8mb4_0900_ai_ci, utf8mb4_general_ci | utf8mb4_0900_ai_ci, utf8mb4_general_ci |
| 9 | A | `prepare s: SET collation_connection = utf8mb4_bin, @a = COLLATION('a'), @b = @@collation_connection` | ok | ok |
| 10 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 11 | A | `execute s []` | ok | ok |
| 12 | A | `SELECT @a, @b, @@collation_connection` | utf8mb4_general_ci, utf8mb4_0900_ai_ci, utf8mb4_bin | utf8mb4_general_ci, utf8mb4_0900_ai_ci, utf8mb4_bin |
