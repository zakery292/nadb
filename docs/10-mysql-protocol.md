# 10 — MySQL wire protocol and driver compatibility

Status: describes 0.1.7. In 0.1.5 triggers, procedures, full-text
indexes, `LOAD DATA LOCAL INFILE`, databases without tables, `COMPRESS` and `UNCOMPRESS` are not there, and the server calls itself an older version of MySQL.
What is missing, in order: [roadmap](ROADMAP.md).

## What it is

`nadb serve ... --mysql HOST:PORT` opens a MySQL protocol port on that node.
Any node can have one: each MySQL connection gets its own connection to the
Peacekeeper over the internal client protocol and follows it across leader
changes, like the CLI does. Code: `crates/nadb/src/mysql.rs`.

| Area | State |
|---|---|
| Handshake | protocol 10, `9.7.4-nadb`, `mysql_native_password` advertised, checked against the accounts below; while there are none, anyone may connect |
| TLS | 1.2 and 1.3, for clients that ask for it; `--tls require` refuses the others (3159), `--tls off` does not offer it (doc 06 §6.5) |
| Server version | `VERSION()`, `@@version` and `SHOW VARIABLES LIKE 'version'` give the greeting’s version. `@@version_comment` stays `nadb`. The `VERSION` of `information_schema.TABLES` is the table format (10). |
| Executable comments | `/*!80000 ... */`, `/*!90000 ... */` and `/*!90704 ... */` run. Later versions are skipped, up to the `*/` where MySQL 9.7.4 ends them: one may hold comments, each ending at its own first `*/` and holding none itself; quotes, `#` and `--` in it mean nothing. One without its end is refused (1064). The same holds on the MySQL port, the native port, the console and in `nadb restore` and `nadb check`. Older stored definitions keep the meaning they had when created. The private `/*!99999 NO DEFAULT */` marker still round-trips through dumps. |
| SHOW CREATE | Trigger bodies keep both executable and skipped guards. Views and CHECKs keep active guards and turn future guards into ordinary comments (`/* 90705 … */`). In a view, CHECK, DEFAULT, generated column or row policy made by 0.1.4 or before, a guard for a later version ran and still does: SHOW CREATE, `information_schema` and dumps give what it holds without the guard, so it means the same after a reload. MySQL 9.7.4 shows the resulting SQL without the guards. |
| Connector/J 9.5 | With the 9.7.4 greeting, `DatabaseMetaData.getTypeInfo()` reports `AUTO_INCREMENT=false` for FLOAT and DOUBLE. |
| Connector/Python | At server version 9.2 and above, `cmd_refresh(RefreshOption.GRANT)` raises a deprecation warning before sending `FLUSH PRIVILEGES`. |
| COM_QUERY | text result sets; several statements per query for a client that asked for them (CLIENT_MULTI_STATEMENTS at login, or COM_SET_OPTION); else 1064, as MySQL, and what is behind the `;` never runs. (0.1.3 runs them for every client.) |
| Prepared statements | COM_STMT_PREPARE / EXECUTE / CLOSE / RESET / SEND_LONG_DATA; parameters have types as in MySQL ("Parameters" below) and are bound into the text as literals of them, rows answer in the binary format |
| COM_PING, COM_INIT_DB, COM_QUIT, COM_RESET_CONNECTION | yes |
| COM_CHANGE_USER | refused |
| Errors | MySQL codes and SQLSTATEs for the cases drivers branch on: 1062 duplicate key, 1146 no table, 1054 no column, 1048 NOT NULL, 1064 syntax, 1235 not supported |
| End of the rows | `CLIENT_DEPRECATE_EOF` as in MySQL: a client that asks for it gets no packet between columns and rows, and an OK packet with 0xfe after them; another client gets the old EOF packets |
| Text of an answer | `Rows matched: ...` with its length before it, and SESSION_TRACK told at the login; no change of the session is ever reported. (0.1.3 sent it without the length: every UPDATE failed in Connector/J 9.5.) |
| FOUND_ROWS | honoured: UPDATE reports rows matched when the client asks |
| Session | `USE`, `SET` (assignments read token by token: `autocommit`, `foreign_key_checks`, `sql_mode`, `time_zone`, `transaction_read_only` and more are kept per connection, some are refused: see "Settings of a connection"; all others are accepted and ignored), `LAST_INSERT_ID()`, `DATABASE()`, `@@variables` answered on the connection (those with an effect with its own values) |
| Transactions | real: see below. `BEGIN`/`START TRANSACTION`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `ROLLBACK TO [SAVEPOINT]`, `RELEASE SAVEPOINT`, `SET autocommit = 0/1`; `READ ONLY` (1792 for a write) |
| Subqueries | `(SELECT ...)` as a value (one column, at most one row: 1242/1241 otherwise), `EXISTS (SELECT ...)`, `x [NOT] IN (SELECT ...)`, in SELECT, WHERE, HAVING, ORDER BY, UPDATE and DELETE. Correlated: a column the subquery's own tables do not have comes from the outer row. One that reads no outer column runs once per statement (with RAND() or the like in it, for each row; a derived table in it is made once, where MySQL may draw its RAND() again), and `IN`, `NOT IN`, rows and `op ANY / ALL` are looked up in its answer, not compared row by row. One that reads the outer row only as `column = outer column` of the same type, with no index on that column, reads its table once. Also across several levels. Privileges are checked on every table a statement reads, subqueries included |
| Derived tables | `FROM (SELECT ...) [AS] name`, also in JOIN and nested (ORMs write one for an include with a limit). Run once per statement and held in memory (charged to the result pool); no outer columns inside without LATERAL; duplicate names 1060, no alias 1064 |
| Rows | `(a, b) = (1, 2)`, `<`, `<=>`, `ROW(a, b)`, nested; `(a, b) IN ((1, 2), (3, 4))`; a row of a subquery, `(a, b) IN (SELECT ...)`. Read as the comparisons of their columns, so types, collations and indexes are as for single values. Another number of columns: 1241 |
| `ANY`, `ALL`, `SOME` | With every comparison, and with rows for `= ANY` and `<> ALL` (as MySQL). No rows: `ALL` is true, `ANY` false; a NULL that would decide makes the answer NULL |
| `LIKE ... ESCAPE` | One character or none (1210 otherwise) |
| `database.table.column` | In every clause of a SELECT, INSERT, REPLACE, UPDATE, DELETE and CREATE VIEW, and `database.table.*`; the names of a database and a table match exactly (1054 otherwise). Two tables of one name in two databases can stand in one FROM: `t.c` is then the one that has the column, 1052 if both have it, and after USING or NATURAL the last one, as in MySQL. In CHECK, generated columns and defaults what stands before a column is not looked at (as MySQL). Not in `SHOW ... WHERE` (1235) |
| `USING`, `NATURAL` | `NATURAL [LEFT \| RIGHT] JOIN`; `SELECT *` gives each shared column once, first |
| `LATERAL` | A derived table that names columns of the tables before it. Run once for each different set of values they have, and held with them as the key: many different values mean many runs. In a `LEFT JOIN` too. `EXPLAIN` of one that names such columns is refused (1235), and one inside brackets that names a table outside them |
| `JSON_TABLE` | Since 0.1.8: a JSON document as the rows of a table, in every FROM: [JSON_TABLE](#json_table) |
| Full-text search | FULLTEXT indexes, each on one or several TEXT or VARCHAR columns (0.1.6 and 0.1.7: one) under `utf8mb4_0900_ai_ci`. `MATCH(body) AGAINST(?)` anywhere in a SELECT, in natural language mode with its score, or `IN BOOLEAN MODE` with its operators (0.1.6 and 0.1.7: Boolean mode in WHERE, words and a last `*` only). `WITH QUERY EXPANSION`, and MATCH in writes and views, return 1235. Reads see this transaction’s changes. During upgrade wait for all data nodes before creating or rebuilding indexes. An index that 0.1.5 or older made from `ADD FULLTEXT` is an ordinary one and stays so until you run `ALTER TABLE messages DROP INDEX f, ADD FULLTEXT f(body)` ([doc 19](19-fulltext.md)). |
| Triggers | `BEFORE` and `AFTER` `INSERT`, `UPDATE` and `DELETE`, for each row ([doc 14](14-triggers.md)) |
| Stored procedures | `CREATE PROCEDURE`, `CALL` with `IN`, `OUT` and `INOUT`, several result sets ([doc 20](20-procedures.md)). |
| Stored functions | New in 0.1.8: `CREATE FUNCTION ... RETURNS`, called wherever a value may stand ([doc 21](21-functions.md)). One that writes to a table is refused (1235) |
| Scheduled events | New in 0.1.8: `CREATE EVENT`, one-time and repeated; each moment runs at most once, on the node that leads ([doc 22](22-events.md)) |
| Index hints | `USE`, `FORCE`, `IGNORE INDEX \| KEY [FOR JOIN \| ORDER BY \| GROUP BY]` are checked (1176, 1221) and, since 0.1.4, constrain key choice for reads, joins, UPDATE and DELETE (0.1.3 only checks them); `PRIMARY` can be named. `EXPLAIN` shows the chosen key. Known differences: `FORCE INDEX FOR ORDER BY` without LIMIT, or with WHERE on another column; `FOR GROUP BY` with `COUNT(*)`; `USE INDEX ()` beside `USE INDEX (k)` (MySQL lets the empty list win); `FOR JOIN` / `FOR GROUP BY` with MIN per group. |
| `TABLE`, `VALUES` | `TABLE t`, `VALUES ROW(...), ...` wherever a query may stand, with `ORDER BY` and `LIMIT`. As in MySQL, a `VALUES` statement by itself ignores its `ORDER BY` |
| `INSERT ... SET` | Also `REPLACE`, `ON DUPLICATE KEY UPDATE`, and values that name columns set before |
| `ON DUPLICATE KEY UPDATE` | Its values see the table and, in `INSERT ... SELECT`, the tables of the SELECT (a name both have: 1052; none after GROUP BY, an aggregate or UNION: 1054), the row's alias (`AS new`, `AS new(a, b)`), subqueries over all of them, and `database.table.column`. Names are checked also if no row is there twice |
| Subqueries in `VALUES` | `INSERT INTO t VALUES (1, (SELECT ...))`; one that reads `t` itself is 1093 |
| Duplicate keys | 1062 `Duplicate entry '1-a' for key 't.uk'`, character for character as MySQL's (prefixes, `\x` for bytes, 64 bytes at most). The key named is the one MySQL meets first: the primary key, then unique keys without NULLs, then the other unique ones |
| UNION | `UNION [ALL | DISTINCT]`, parenthesized members, ORDER BY / LIMIT on the union (names and positions of its result columns), in subqueries and derived tables. Names come from the first member; a DISTINCT member removes duplicates from everything before it. DISTINCT compares values exactly (case and accents count, unlike a `_ci` column) |
| String functions | `SUBSTRING`/`SUBSTR`/`MID` (also `FROM ... FOR ...`, negative positions), `LEFT`, `RIGHT`, `LPAD`, `RPAD`, `REPEAT`, `SPACE`, `LOCATE`, `INSTR`, `POSITION`, `REPLACE`, `INSERT`, `REVERSE`, `TRIM` (`BOTH`/`LEADING`/`TRAILING ... FROM`), `LTRIM`, `RTRIM`, `CONCAT_WS`, `ASCII`, `STRCMP`: 44 expressions answered as MySQL does (compared on a MySQL server). `GROUP_CONCAT(... ORDER BY ... SEPARATOR '...')` likewise (7 of 7) |
| Bits | `&`, `\|`, `^`, `~`, `<<`, `>>` over numbers and over binary strings of one length (3513 otherwise), `BIT_COUNT`, `BIT_LENGTH`; `BIT_AND`, `BIT_OR`, `BIT_XOR`, also as window functions over numbers |
| Codes and addresses | `ORD`, `CHAR(... USING cs)`, `HEX`, `QUOTE`, `SOUNDEX`, `SOUNDS LIKE`, `MAKE_SET`, `EXPORT_SET`, `INTERVAL()`, `INET_ATON` / `INET_NTOA` / `INET6_ATON` / `INET6_NTOA`, `IS_IPV4`, `IS_IPV6`, `IS_IPV4_COMPAT`, `IS_IPV4_MAPPED`, `UUID_TO_BIN` / `BIN_TO_UUID` / `IS_UUID` with the swap flag, `UUID_SHORT`, `RANDOM_BYTES`, `COMPRESS`, `UNCOMPRESS`, `FORMAT_BYTES`, `FORMAT_PICO_TIME` |
| `AES_ENCRYPT`, `AES_DECRYPT` | Modes ecb and cbc with keys of 128, 192 and 256 bits, by `block_encryption_mode`. The modes cfb and ofb, and a key derivation function, are refused |
| `RAND(seed)` | MySQL's generator: the same numbers for the same seed, one sequence for each call written in the statement. A seed that is read from the row starts anew for each |
| `SLEEP`, `BENCHMARK` | In what only reads: on the connection's own thread, or on a reader's. They end when the client is gone. In a write, or a `SELECT ... FOR UPDATE`, they are refused (1235): all writes share one thread |
| `LAST_INSERT_ID(n)` | Gives n back and keeps it for the session, also from an UPDATE or `ON DUPLICATE KEY UPDATE`; the answer to the write carries it. A statement that fails keeps it too, as MySQL |
| The insert id | Two values, as in MySQL (`compat/parts/insertids.js` asks for both after every kind of write). `LAST_INSERT_ID()`: the first id made for a row that was then inserted, not for one that updated another row or that IGNORE left out; without one it stays. The packet (a driver's `insertId`): the same id; without one what `LAST_INSERT_ID(n)` said; else, if any row changed, the id the last row of the statement has. Ids are set aside for a statement as InnoDB does it (`autoinc.rs`), so rows get the same ids and leave the same gaps |
| `GROUPING`, `ANY_VALUE` | `GROUPING` in SELECT, HAVING and ORDER BY of a `WITH ROLLUP`; `ANY_VALUE` gives the first row's |
| Dates | `DATE`, `TIME`, `TIMESTAMP`, the parts (`YEAR` ... `MICROSECOND`, `EXTRACT`), `DAYOFWEEK`, `WEEKDAY`, `DAYOFYEAR`, `WEEK`/`YEARWEEK` (all modes), `DAYNAME`, `MONTHNAME`, `LAST_DAY`, `DATE_ADD`/`DATE_SUB` and `+`/`- INTERVAL` (all units), `TIMESTAMPADD`, `TIMESTAMPDIFF`, `DATEDIFF`, `TIMEDIFF`, `ADDTIME`, `DATE_FORMAT`, `STR_TO_DATE`, `UNIX_TIMESTAMP`, `FROM_UNIXTIME`, `CONVERT_TZ` (offsets, and names once the zones are loaded: see "Named time zones"; NULL until then, as MySQL without its zone tables), `MAKEDATE`, `MAKETIME`, `TO_DAYS`, `FROM_DAYS`, `TO_SECONDS`, `SEC_TO_TIME`, `TIME_TO_SEC`, `TIME_FORMAT`, `GET_FORMAT`, `PERIOD_ADD`, `PERIOD_DIFF`. Their columns are typed DATE, TIME or DATETIME, so drivers give dates |
| One of several values | `IFNULL`, `COALESCE`, `IF` and `CASE` take one result type from their alternatives. With a text and a number, `IFNULL(name, 0) = 'x'` compares texts even when the name is NULL. In arithmetic `IF` and `CASE` can supply the selected value as a number. `NULLIF` compares dates and times as for `=`. See [unusual statements](unusual-statements.md) for strict writes and invalid inputs. |
| Comparing dates | What is compared with a date column is read as a date: `'2026-1-5'`, `'2026-01-05T10:00'`, `20260105`. An index still serves it. A text that is no date is refused (1525) by `=`, `<`, `IN` of one, `BETWEEN` a text and the same text, as in MySQL; so is `'0000-00-00'` with NO_ZERO_DATE. In a longer list or another range it fits nothing, but a strict UPDATE or DELETE fails with it (1292). The time zone is UTC |
| `TIME` columns | Compared and sorted as times (`'9:30'`, negative, 100 hours and more); with a number as hhmmss; with a date as today at that time; with a text column as texts, `tm IN (SELECT s ...)` too. In a list of more than one, `tm IN (s, '10:0')`, and in `CASE tm WHEN`, each is read as a time, with a date in the list all as dates. `tm BETWEEN` with a bound that is no time or a column, and a UNION of different precisions differ from MySQL |
| A date or time where a number is wanted | `d & 255`, `STDDEV(d)`, `BIT_OR(tm)`, `SIN(d)`, `WHERE tm`, `SUM(tm) OVER ()`, `LEFT(s, tm)`: the number is 20240101, 100000 or 20240101101112.678, as in MySQL, by the type of the expression; a text `'2024-01-01'` stays 2024. Where nadb and MySQL still differ: receipts `date-beside-a-number` and `year-zero-as-text` (ours), `minus-a-datetime`, `date-or-datetime-in-a-sum`, `base-of-a-constant-date` (MySQL's). |
| Storing dates | Every form MySQL reads (`'2026/1/5'`, `20260105`, an offset); what a column cannot hold of a second rounds; a text that is no date or time is refused (1292). `'2026-00-00'` is kept, for old dumps |
| Writing through views | As MySQL: UPDATE, DELETE and INSERT through a view of one table (or of a view of one), the view's columns its table's, its WHERE added; an UPDATE through a view of a join changes one of its tables (1393), never a DELETE (1395) or an INSERT without columns (1394). Not through a view with DISTINCT, GROUP BY, an aggregate, a window, LIMIT, UNION, a derived table, ALGORITHM=TEMPTABLE or a subquery of its own tables (1288, 1471); a column that is an expression is 1348. `WITH [CASCADED / LOCAL] CHECK OPTION` keeps every row written inside the view (1369), LOCAL its own WHERE, CASCADED those of the views under it too; on a view no row can be written through 1368. The write takes its right on what is under the view, for the definer (SQL SECURITY INVOKER: for who asks), 1356 without it. Not yet: CHECK OPTION on a view of a join, a view of a join of views, `INSERT ... AS alias` through a view. `SHOW CREATE VIEW` gives the SELECT as written |
| Temporary tables | `CREATE TEMPORARY TABLE` (also `AS SELECT`, `LIKE`, `IF NOT EXISTS`), `DROP [TEMPORARY] TABLE`, `TRUNCATE`, every read and write: of the connection that made it, hiding a table or view of its name there; not in SHOW TABLES or information_schema, no foreign key from or to it (1105, MySQL 1215; 1824), no view of it (1352), no implicit commit; gone when the connection ends. `ALTER TABLE` of one (in one step, however many rows; `RENAME TO` alone in its ALTER). Made and dropped at once also inside a transaction: ROLLBACK takes back its rows, not the table. The views of the connection go on reading the table it hides. It is on every data node, so it outlives a failover; a backup leaves it out. Making one takes CREATE TEMPORARY TABLES on the database; after that it needs no right (Grants). Differences: it can be joined with itself (MySQL's 1137 refuses) |
| Character sets | A column holds what its set holds: ascii 7-bit, latin1 as MySQL's (Windows-1252), utf8mb3 and ucs2 no characters past U+FFFF, utf8mb4 everything; other sets everything. A text it cannot hold is refused (1366, `Incorrect string value: '\xC3\xA9' for column 'v' at row n`) by INSERT, UPDATE and a generated column; under IGNORE or without strict mode it is stored with `?` and a warning, as in MySQL. ALTER refuses it in every sql_mode (MySQL: `?` without strict mode). `CONVERT(x USING cs)` and `CAST(x AS CHAR CHARACTER SET cs)` give `?` for those characters. Inside, text is UTF-8 whatever the set; `HEX`, `LENGTH`, `MD5` and others that ask for the bytes get those of the set. `N'x'`, `_utf8mb3'x'`, `_latin1'x'` and the like are of their set and its collation (see "Collations"); `_ucs2'x'` and `_utf16'x'` are 1235. `CONVERT TO CHARACTER SET binary` makes byte columns (latin1 text its latin1 bytes); ENUM and SET then stay text (MySQL: bytes). A foreign key's columns must go together (3780): integers of one size and sign, texts of one set and collation (two collations that compare alike, as two `_ci` of one set, are taken), at CREATE and ALTER with checks on; tables made before keep working |
| `CHAR(n)` | Keeps no spaces at the end of a value: gone on write (also from too long a text, without a word), in keys, comparisons, `LENGTH` and `CONCAT`; the members of an ENUM and a SET the same. What it is compared with keeps its own: `c = 'a '` finds nothing in a `_0900_` collation (NO PAD) and 'a' in the others. A VARCHAR or TEXT keeps its spaces; those too many are cut with note 1265 (ALTER: error 1265). `BINARY(n)` keeps its zero bytes. `sql_mode` PAD_CHAR_TO_FULL_LENGTH is refused. Rows written before nadb did this: see below |
| `YEAR` | 1 to 69 are 2001 to 2069, 70 to 99 are 1970 to 1999, `'0'` is 2000, 0 and `'0000'` are 0; a constant beside a YEAR column is read the same way (`y = 5` finds 2005), not one of a list of numbers |
| Too large | Whole numbers past 64 bits, and decimals past 81 digits (nine groups of nine, as MySQL reckons; a column has up to 65, 30 of them behind the point), are error 1690, never a wrong number. Where MySQL puts an answer into a type without room for it (`MAX(a * b)`, a `UNION` of `DECIMAL(65,0)` and `DECIMAL(65,30)`) it gives that type's largest number, nadb the answer |
| Decimals | Exact, with the digits of MySQL: `AVG(int)` has 4, `/` adds 4, `(1/3)*3` is 1.0000 (MySQL rounds the quotient first: 0.9999). A text in a sum is the number it starts with |
| Sums of DOUBLEs | `SUM` and `AVG` of DOUBLE values are added without the rounding of each addition; MySQL adds one by one. The answers differ, and not only in the last digit: 1e16, 1, -1e16 add up to 1, in MySQL to 0, and `SUM(f) = 0.6e0` can be true here and false there. A known fault ([receipt](../compat/receipts/steps.md#sum-of-doubles)). DECIMAL sums are MySQL's to the digit, a GROUP BY that MySQL runs through a temporary table included (its running sum is held at the argument's digits) |
| Column flags | A result's column definitions (text protocol, prepared EXECUTE) carry MySQL's flags: of a table's column, also through an alias, a view or a derived table, its keys (PRI_KEY, UNIQUE_KEY, MULTIPLE_KEY, PART_KEY), AUTO_INCREMENT, NO_DEFAULT_VALUE, TIMESTAMP and ON_UPDATE_NOW and its type's; of a computed one NOT_NULL as MySQL works it out and BINARY for numbers and dates; never NUM_FLAG, as MySQL. A derived table MySQL works out first (LIMIT, GROUP BY, DISTINCT, UNION) and a query with a window function lose the key flags, as there. The answer to a prepare has the columns too ("Columns at the prepare" below) |
| Order of a joined UPDATE | `UPDATE a JOIN b ... SET a.x = b.v, b.v = ...` where several rows of a join one row of b: which rows read the new value turns on the order of the tables, in MySQL on its plan too. MySQL promises no order; do not write one statement that needs it ([receipt](../compat/receipts/steps.md#joined-update-reads-own-write)) |
| ONLY_FULL_GROUP_BY | On in the default sql_mode, as in MySQL: in a query that groups or aggregates, the select list, ORDER BY and the windows' PARTITION BY and ORDER BY may show only what is grouped, aggregated or fixed by the groups: a GROUP BY column, a column WHERE (or an inner join's ON) sets equal to a constant or to a fixed column, all columns of a table whose primary key, or unique key of NOT NULL columns (or columns an equality fixes), is fixed, also through a merged derived table; a LEFT JOIN's ON fixes only its own table. 1140 without GROUP BY, 1055 with it, 1054 for a HAVING column that is neither selected nor grouped, 3065 for DISTINCT with an ORDER BY column not selected. An aggregate in a subquery that names only the outer query's columns is the outer query's (`SELECT (SELECT SUM(c.g) FROM d LIMIT 1) FROM c` is one row). Without the mode, ungrouped columns show their group's first row, and DISTINCT may be ordered by what is not selected: the first row of the doubles decides. Which of them MySQL takes depends on its plan (with `ORDER BY id DESC LIMIT n` it can be the last one), so for "the latest first" write `GROUP BY author ORDER BY MAX(id) DESC`: that is the same everywhere. Where nadb cannot tell (deeper subqueries, a named window) it lets the query run |
| `COLLATE` in a query | Decides the comparison or the order; no index then. A collation of another character set than the text's is 1253 |
| User variables | At most 16 MiB in one connection. A text keeps the collation of what it is given, as strong as a column's (`u = @v` is 1267 where the two differ). `SET @x = <expression without a subquery>`, read in any statement. `SELECT @a := ...`: in a SELECT that reads no table, item by item; in one that reads tables where the variable stands nowhere else and it is certain which row MySQL assigns last (one row, or an `ORDER BY` of columns over one table). All else is refused (1235): counters over rows (use a window function), `:=` inside an expression or a write |
| `CAST` | All types, with MySQL's rounding, limits and column types |
| `HAVING` | Also without GROUP BY, where it filters rows and may name only what is selected (by its title or its column). With GROUP BY a name is the grouped column before what is selected; one that is neither is refused (1054), but for a column grouped twice or equal to a grouped one through USING |
| `GREATEST`, `LEAST` | Numbers, texts and dates; texts by the collation of the columns among them, bytes next to bytes |
| COUNT(*) | `SELECT COUNT(*) FROM t` with no WHERE / JOIN / GROUP BY walks the narrowest index's keys and reads no rows (2.55 M rows: 0.95 s, against 4.2 s reading rows) |
| Foreign keys | enforced (doc 04): 1452 for a child without its parent, 1451 for a parent with children under RESTRICT / NO ACTION; CASCADE and SET NULL on delete and update, 15 levels deep. `SET FOREIGN_KEY_CHECKS = 0` turns checks off for the connection, as in MySQL; restore loads that way, as dumps do |
| [Databases](#databases) | CREATE, ALTER and DROP DATABASE or SCHEMA, USE, SHOW DATABASES, SHOW CREATE DATABASE and information_schema.SCHEMATA, including empty databases |
| information_schema | `SCHEMATA`, `TABLES`, `COLUMNS`, `STATISTICS`, `TABLE_CONSTRAINTS`, `KEY_COLUMN_USAGE`, `REFERENTIAL_CONSTRAINTS` made from the catalog per query (`crates/nadb-sql/src/infoschema.rs`); `KEYWORDS` (MySQL's 751 words), `PLUGINS` (nadb's own two rows), `USER_PRIVILEGES`, `SCHEMA_PRIVILEGES`, `TABLE_PRIVILEGES`, `COLUMN_PRIVILEGES` (what the account may see); `VIEWS`, `TRIGGERS`, `ROUTINES` (procedures), `PARAMETERS`; `EVENTS` is empty. The tables of `information_schema` itself are not listed in `TABLES` |

## Databases

Connect without a database to create the first one. For example, the following
also works when there are no tables.

```sql
CREATE DATABASE IF NOT EXISTS archive CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;
USE archive;
SHOW DATABASES LIKE 'archive';
SHOW CREATE DATABASE archive;
```

Names are case sensitive and may contain at most 64 characters (1059).
MySQL reserves the system schema `mysql` (3552). An account sees the names it has rights in, including
rights on a single column or through an active role. It also sees
`information_schema` and `performance_schema`. Being listed does not by itself
grant access. A login, `USE` or COM_INIT_DB checks rights before existence.
A missing database gives 1049, or 1044 if the account lacks access. An
unsuccessful change leaves the current selection alone.

`CREATE DATABASE` needs CREATE, `ALTER DATABASE` needs ALTER and
`DROP DATABASE` needs DROP on the database. SCHEMA is a synonym.
Creating an existing name gives 1007 and dropping a missing one gives 1008.
`IF NOT EXISTS` and `IF EXISTS` turn these errors into notes.
`ALTER DATABASE` without a name applies to the current selection.
`CHARACTER SET` and `COLLATE` set defaults for new tables. Existing tables
keep their definitions. The server defaults are utf8mb4 and utf8mb4_0900_ai_ci.
`information_schema.SCHEMATA` and `SHOW CREATE DATABASE` include empty names
and their defaults.

**ENCRYPTION='Y' is a requirement for new tables.** It does not encrypt
existing data. This version has no keyring. An attempt to create an encrypted
table fails with 3185. A table created explicitly with `ENCRYPTION='N'` can
hold plaintext.

Dropping a database removes its permanent tables, views, triggers and stored
procedures in one change. The affected count includes tables and views.
Grants remain, including when the name is used again. Dropping the current
database clears this connection's selection, so `DATABASE()` becomes NULL.
Until this connection selects a database again, an unqualified table
name gives 1046. Another connection that was using it still reports its name.

Existing stores need no conversion. nadb infers names from permanent objects
until it has an explicit catalog record. It also recovers exact names from
grants in an older store. Those grants are the only record of some empty
databases. A grant on a planned database can therefore make that name
visible too. The first change to accounts or DROP DATABASE saves the inferred
names. New grants and grants retained by DROP do not create databases.
Dropping or renaming the last object keeps the name. As in earlier versions, creating a table in a missing schema
can implicitly create that schema. Create databases explicitly for portability.

While an upgrade is under way databases behave as in 0.1.5. This holds as
long as a data node runs an older version or has not said yet what it has.
`CREATE DATABASE` succeeds with a warning (1105). A database created while
nodes of different versions run is kept once it has a table; if it is still
empty after the upgrade, create it again. `ALTER DATABASE` takes only
`utf8mb4` with `utf8mb4_0900_ai_ci`, which changes nothing, and gives 1235 for
the rest. `DROP DATABASE` of an unknown name succeeds, and login and `USE`
refuse no name. Names, defaults and checks begin when every data node has
them.

The Peacekeeper asks each data node at every such statement. One that is away
or silent counts by what it said last, until it makes a new link or says
something else. Every data node keeps that in the file
`databases-known`, also across a restart. One that was never heard, or that
was older when last heard, counts as old.
Versions 0.1.4 and 0.1.5 ignore the records, including any encryption default.
They can read ordinary tables with their inherited character sets. After a
downgrade, empty names and defaults reappear on the next upgrade.
A restore copies the records to an older node too, which keeps them unread.

## Transactions

Kept on the Peacekeeper (`server.rs`, `Tx`). A transaction's writes collect
in its own batch; its statements read through that batch, so it sees its own
writes and nobody else does until COMMIT. Writes and locking reads are of the
present at every level and lock what they touch (`rowlocks.rs`), so
`SET n = n + 1` never loses a change. The isolation level decides what plain
SELECTs see:

| Level | A plain SELECT reads | COMMIT looks at it again |
|---|---|---|
| READ UNCOMMITTED, READ COMMITTED | the present, each time (never what is not committed) | no |
| REPEATABLE READ (the default, as in MySQL) | the moment of the transaction's first SELECT, and its own writes | no |
| SERIALIZABLE | one moment until it writes, then the present | yes |

At REPEATABLE READ, as in MySQL, a value read by a plain SELECT may be old by
the time it is written back, and the other's change is lost: read it
`FOR UPDATE`, write `SET n = n + 1`, or use SERIALIZABLE. A row that others changed
since that moment and the transaction then writes itself is seen as written.
So a value of a unique key can be seen in two rows, the one that had it then
and the one this transaction gave it to: nadb always finds both, MySQL only
the older one when it looks up that one value (P245).
`WITH CONSISTENT SNAPSHOT` takes the moment at once, and `ROLLBACK TO` a
savepoint set before the first read gives a new one. Checked beside MySQL on
31 December 2026, no difference: the parts `isolation` and `locks` of `compare.js`.

At SERIALIZABLE every read of shared state inside
the transaction (point reads with the value seen, scanned pages with a hash)
is recorded. COMMIT runs when everything before it is applied, reads them
all again, and writes the batch as one log entry only if nothing changed:
otherwise it fails with 1213 (SQLSTATE 40001) and the transaction is rolled
back: the application must run it again (few libraries do that by
themselves; Sequelize 6 does not). This is optimistic and
serializable: no lost updates, no write skew. MySQL's SERIALIZABLE refuses
about as many, as deadlocks: 64 clients that read and then raise one of
eight counters had 5,630 refusals for 1,449 done in 4 s, MySQL 4,966 for
1,384; at REPEATABLE READ neither has any, and nadb does 4,725.

- At SERIALIZABLE, until it writes or runs a locking read, a transaction's SELECTs all read
  one moment (a store view and the catalog of its first SELECT), and its
  COMMIT is not checked: a transaction that only reads always commits, however
  many others write (before: 0 of 301 reports beside a writer committed).
  While it has read at most 64 KiB in 64 reads and none of that has changed,
  the moment moves on to the present, so that a write after it meets fewer
  changed rows. MySQL keeps the first moment then; both are what a
  transaction begun at that moment would see. From the first write or
  locking read on, it reads the present and COMMIT checks every read, as
  above.
- Auto-increment ids handed out inside open transactions are reserved, so
  concurrent inserting transactions do not collide on ids (an id is never
  handed out twice, also when the same transaction inserts again later).
- Savepoints are positions in an undo log: after one, the first write to
  each key saves what it replaced, so a savepoint costs nothing and the
  log is never larger than the writes after it. `ROLLBACK TO` replays it
  backwards and drops later savepoints; `RELEASE` drops it and later ones
  (as MySQL); an unknown name is 1305. Reads stay recorded (COMMIT still
  checks them).
- Open transactions of a node together hold at most the answer budget
  (1/8 of memory, 16 to 256 MiB) of writes and undo: a statement past it is
  refused with 1197 and undone; the transaction stays open.
- Inside a transaction each key or page read is recorded once, as a hash
  (not a copy of the row); a key read twice that changed in between fails
  the COMMIT. The read record counts against the same budget: a read that
  takes it past rolls the transaction back, and its next statement says
  why (1197).
- SAVEPOINT names are at most 64 characters (1059), and savepoints count
  against the budget too.
- A panic while running a statement fails that statement ("internal
  error ... nothing was changed"); the connection and the node go on.
- Generated columns, DEFAULT expressions and CHECK constraints with a
  subquery are refused at CREATE / ALTER (3102, 3769, 3815).
- A schema change since BEGIN fails the COMMIT; CREATE/DROP inside a
  transaction is refused.
- A leader change drops open transactions: the next statement answers 1213
  "transaction lost". A transaction idle for 10 minutes is rolled back; a
  client that disconnects mid-transaction has it rolled back at once.

- A statement whose outcome nobody knows (the Peacekeeper died, froze or lost
  its majority while it ran) answers 1053, SQL state 08S01: look before doing
  it again, as after a lost connection with MySQL. 1205 and 1213 say for sure
  that nothing was done. A SELECT outside of a transaction is asked again by
  the node itself.
- With no majority, a statement looks for a Peacekeeper for one limit in
  all, max(10 × election timeout, 3 s), 3 s with the default: then 1205
  when it did not run (it was sent nowhere, or refused), 1053 when it may
  have. A node that has had no Peacekeeper with a majority for 3 s answers a
  new login with 1053 at once. Measured with both voters paused, or the
  Peacekeeper and the witness, on connections opened before: 3.0 to 3.6 s
  (`scripts/no-majority-test.js`). The time a statement runs once it is
  there is not limited by this.
- A connection does not depend on the node that led when it was opened: when
  another one takes over, its next statement goes there, and one that waits is
  answered within a second or so (`scripts/freeze-test.js`).

`compat/bank.js` moves money between accounts from 16 connections and checks it
against a ledger written in the same transactions: at SERIALIZABLE, with
`FOR UPDATE`, and with conditional updates. A fourth run reads plainly at
REPEATABLE READ, the default level: there MySQL loses updates, nadb does too,
and the run passes only if the checks notice it. (An earlier form of this test
checked the sum only, did not say which level it used, and passed when nothing
at all was moved. The figures that stood here came from it and are withdrawn.)

## Named locks

`GET_LOCK` and its kin are kept in the Peacekeeper's memory and belong to the
connection, as in MySQL: names without case, taken several times, waited for
(a circle of waiters is 3058), given back when the connection ends. The calls
in a statement are made once, before it runs, so `GET_LOCK` and `RELEASE_LOCK`
are refused (1235) wherever that could differ from MySQL: in a statement that
reads a table, and in a part that may be skipped (`CASE`, `AND`, `OR`, `WHERE`).
A statement that does not work takes no lock.

A lock is given and kept only while the Peacekeeper is sure it leads: under
its lease (docs/16-read-lease.md). When the lease ends without a new one (a
Peacekeeper cut off or paused, a change of Peacekeeper), all its locks are
gone at that moment, and every connection that held one is closed by itself,
also one that is idle: its client sees the connection lost (2013) at once, or
1053 at its next statement. Such a connection is never moved to the new
Peacekeeper, whatever its next statement is: an UPDATE it sends then fails
and changes nothing. A new Peacekeeper can be elected only after the
promises given to the old one have run out, which is after its lease: by
the nodes' clocks the old holder and the new one do not overlap (measured
on a cut-off Peacekeeper: the holder closed 20 to 40 ms after the moment it
could run again; a new holder 2.2 s after the cut).

What stays: a client that works outside the database while its connection
is gone (writes files, calls another service) is not stopped by any of
this. Its lock ended when its connection did; the work it does after that
must check the connection first, or carry a fencing value of its own. On
MySQL the same holds when a client loses its server.

With voters of a version before the lease (a rolling upgrade under way)
there is no lease, and no round can prove leadership either (they echo
nothing): a new Peacekeeper refuses `GET_LOCK` and its kin then, with an error
that says so, until every voter runs the new version; an older
Peacekeeper gives them as that version did (docs/13).

## Accounts

`crates/nadb/src/auth.rs`. `CREATE USER [IF NOT EXISTS] 'u'[@'h'] IDENTIFIED
[WITH mysql_native_password] BY 'pw'`, `ALTER USER ... IDENTIFIED BY`,
`ACCOUNT LOCK | UNLOCK` at the end of either (3118 at a login),
`DROP USER [IF EXISTS] a, b`, `SET PASSWORD [FOR u] = 'pw'`, and
`CURRENT_USER()`. Accounts are rows of `nadb_system.users`, replicated like
any table; the password is stored as MySQL stores it for
mysql_native_password (`*` + hex SHA1(SHA1(pw))), hashed on the protocol
thread, so the password never reaches the log. `IF EXISTS` for an account
that is not there gives no note (MySQL: 3162).

Which account a name stands for depends on where the client is (doc 06
section 2.1).

Login: the handshake scramble comes from `/dev/urandom`; the client's answer
is checked against the stored hash (constant-time compare). A MySQL 8
client that answers for `caching_sha2_password` is asked to switch to
`mysql_native_password` (AuthSwitchRequest), which mysql2, the mysql CLI (that
of MySQL 9.7.4 too) and Connector/J all accept. `CREATE USER ... IDENTIFIED WITH
caching_sha2_password BY` is taken without a warning and makes an account with
`mysql_native_password`. Wrong or missing password, unknown account: 1045 as
MySQL. Reading the accounts is retried for up to 10 s through an election;
if they still cannot be read the login is refused with 1105 "accounts
cannot be read now; try again" (not 1045: the password was never checked),
never let through.
A password stands in quotes (`'` or `"`), as in MySQL.

Bootstrap: with no account defined the port is open, as before; the first
`CREATE USER` closes it. Dropping the last account opens it again. A
connection that logged in while the port was open is closed (1045) once an
account exists. Every connection, with an account or without, looks at the
accounts again when they changed (docs/06, 6.4: at once on the node that
answered the change), before the next statement, prepare or long-data packet;
where nothing changes it asks nothing. Long data that arrives while the
accounts cannot be read is dropped and the next execute of that
statement is refused (1105), never run with the plain parameter. Which account
a login is for, and when a connection ends with it: docs/06, 2.1.

## Limits

| Limit | Value | Over it |
|---|---|---|
| MySQL connections per node | 1000 (MySQL's max_connections), counted from when a client has sent its login | 1040 Too many connections |
| Connections that have not sent a login (the greeting unanswered, TLS not finished) | 1000 more per node (fewer when files or address space are short), 10 s each | the oldest of the address that has most of them is closed |
| Client-port connections per node | 4000 (each MySQL connection also holds one) | `busy` |
| Prepared statements per connection | 1024 (max_prepared_stmt_count) | 1461 |
| Prepared statement text per connection | 64 MiB | 1153 |
| Long data per connection | 64 MiB (max_allowed_packet) | 1153 at the next execute |
| Writing an answer to a client | 60 s per write (net_write_timeout); a partial write restarts it | connection closed |
| Buffered SELECT results being built or held, all queries together | Same size as the large-answer budget. Within it, 1/32 (up to 4 MiB) is reserved for allocations that total at most 16 KiB per result charge | 1105 before any buffered row, with the wait in milliseconds (currently zero) |
| Large answers (64 KB or more), from built until written to the client | 256 MiB per node, or one eighth of the memory limit (cgroup or physical) if less; one answer at a time always passes | `busy` (retryable) |

## Grants

`GRANT priv [(col, ...)], ... ON {*.* | db.* | db.tbl | tbl} TO acct, ...
[WITH GRANT OPTION]`, `REVOKE priv [(col, ...)], ... ON level FROM acct`,
`REVOKE ALL PRIVILEGES, GRANT OPTION FROM acct`, `SHOW GRANTS [FOR acct [USING
role, ...]]`. Privileges checked: SELECT, INSERT, UPDATE, DELETE, CREATE, DROP,
ALTER, INDEX, REFERENCES, TRIGGER (since 0.1.4, doc 14), EXECUTE, CREATE ROUTINE and ALTER ROUTINE (on `*.*` or `db.*`, since
0.1.6, doc 20; `SHOW PRIVILEGES` does not list these three yet), FILE (only on `*.*`, since 0.1.8), CREATE TEMPORARY TABLES, CREATE USER, GRANT OPTION;
`ALL [PRIVILEGES]` is all but GRANT OPTION. SELECT, INSERT, UPDATE and REFERENCES can be given on
columns. Rows of `nadb_system.grants` (db and tbl `*` = every) and
`column_grants`.

Each statement is checked on the Peacekeeper (`crates/nadb-sql/src/access.rs`;
how a change of grants reaches it: doc 06 section 5): SELECT on every table
read (joins, subqueries at any depth and CTEs too), INSERT (+DELETE for
REPLACE, +UPDATE for ON DUPLICATE KEY UPDATE), UPDATE / DELETE (+SELECT on the
columns they read), UPDATE or DELETE for `FOR UPDATE` and `FOR SHARE`, CREATE /
DROP / ALTER / INDEX for DDL; CREATE USER for account statements other than
changing your own password; GRANT OPTION and the privileges themselves to
grant or revoke them. A view needs SELECT on itself, and its definer (or, with
`SQL SECURITY INVOKER`, the asker) all that it reads, also when a statement
uses only some of its columns (MySQL asks for those only): else 1356. `ALTER
VIEW` keeps the definer, the `SQL SECURITY` and the `ALGORITHM` it does not
name; `CREATE OR REPLACE VIEW` starts anew, with who asks. To name another
account as the definer, or to alter another's view and leave him its definer,
takes CREATE USER (1227; MySQL: SUPER or SET_USER_ID). Until 29 December 2026
`ALTER VIEW` made whoever altered it the definer, with `SQL SECURITY DEFINER`:
an upgrade does not put that back. Look with `SELECT TABLE_SCHEMA, TABLE_NAME,
DEFINER, SECURITY_TYPE FROM information_schema.VIEWS`, and say it anew: `ALTER
DEFINER = ... SQL SECURITY INVOKER VIEW v AS SELECT ...`. A write
through a view takes the asker's right on the view, or on the columns of it that
are written, and the same right of that other account on the table's columns
under them (DELETE: on the table), through each view in between. Refusals are
MySQL's 1142, 1143 (a column), 1044 and 1227. A foreign key (CREATE TABLE or
ALTER ... ADD) needs REFERENCES on every parent table or on the columns it
names: a refused child row says whether a parent row exists, and the key
blocks deletes there. `ALL` below `*.*` leaves out CREATE USER, as MySQL.
`CREATE TABLE ... LIKE` needs SELECT on the whole source (MySQL takes one
column's, and shows the names of the others by it).

**Temporary tables**: making one takes CREATE TEMPORARY TABLES on `db.*` or
`*.*` (on a table it is refused, 1144), and what `AS SELECT` or `LIKE` reads.
After that its connection may do anything with it: no grant, column grant or
row policy of a table of its name counts for it. What it hides keeps them: a
view reads and writes the table under it for whom the view is run, `DROP
TEMPORARY TABLE` needs no right and touches nothing else, and giving it a new
name takes CREATE and INSERT there. Grants of a version before column grants
get CREATE TEMPORARY TABLES where they have CREATE, which stood for it; those of
a version before TRIGGER get it where they have all other rights of their level. SHOW
COLUMNS lists all of its columns (MySQL lists those the grants on the table of
its name allow).

With grants on columns, a NATURAL or USING join needs SELECT on the columns it
compares; MySQL does not ask. A column nadb hides (the row id of a table
without a primary key, a key on an expression) is never asked for: with every
other column granted, `SELECT *` and `INSERT` without a list work. MySQL refuses
both on a table with a key on an expression.

A REVOKE counts from the next statement on, on every node. A transaction that
wrote with a right that was taken away since fails at COMMIT (1213).

**What is shown**: `SHOW DATABASES`, `SHOW TABLES`, `SHOW TABLE STATUS`, `SHOW
COLUMNS` and `information_schema` list only what the account has a right on;
of a table with column grants, only those columns. `SHOW CREATE TABLE` needs a
right on the whole table, `USE db` and logging in with a database any right in
it (1044). A view's text is shown to who may SELECT from it: nadb has no SHOW
VIEW privilege. The tables of rights (`USER_`, `SCHEMA_`, `TABLE_`,
`COLUMN_PRIVILEGES`, `ENABLED_ROLES`, `APPLICABLE_ROLES`) are there.

**Roles** are MySQL's: `CREATE ROLE`, `DROP ROLE`, `GRANT role, ... TO acct,
... [WITH ADMIN OPTION]`, `REVOKE role FROM acct`, `SET ROLE {DEFAULT | NONE |
ALL [EXCEPT ...] | role, ...}`, `SET DEFAULT ROLE ... TO acct`, `ALTER USER acct
DEFAULT ROLE ...`, `CURRENT_ROLE()`, and the global settings
`activate_all_roles_on_login` and `mandatory_roles` (they need CREATE USER on
`*.*`; `SELECT @@...` does not show them). A role granted is not active until it is
a default role or set. A role is an account that cannot log in (3118); it can
be given to another role, not in a circle (4027). After a REVOKE of the role
`CURRENT_ROLE()` goes on naming it, as in MySQL, but it gives nothing.
`COM_RESET_CONNECTION` goes back to the default roles.

An account statement reads what it rests on and writes in one transaction, so
two at the same time do not undo each other, and one that fails for a name
does nothing for the others.

**During an upgrade** from a version without this: statements of accounts that
come in on an upgraded node while the Peacekeeper is not upgraded yet fail
(the connection to it is closed) rather than run unchecked. Views cannot be
read or written through a node that is not upgraded yet by accounts with limits (1105).

`compat/access.js` runs a script of several accounts, or random grants and
statements, on nadb and MySQL side by side.

Bootstrap: the first account, created on the open port, gets ALL
PRIVILEGES ON *.* WITH GRANT OPTION. Accounts created before grants
existed (older builds) keep doing everything until the first GRANT or
REVOKE, which writes that out for each of them, so nobody is locked out by
the change. DROP USER removes the account's grants and roles, and its name
from row policies (doc 06 section 3.2).

## Row security and tokens

The statements and rules are in doc 06 section 3. On this port:

- The hint `/*+ NADB_TOKEN('...') */` stands before a statement or right after
  its first word, alone in its comment; one that is malformed, given twice or
  elsewhere is 1064, not a comment that is passed over. In a text of several
  statements it counts for its own only. `COM_STMT_PREPARE` keeps it with the
  text, so prepare without it and use the transaction's token, or send it as a
  plain query. `EXECUTE` takes one; the text given to `PREPARE` may not (1295).
- `SET LOCAL nadb.token` and `SET SESSION nadb.token` stand alone; any other
  `SET` of something called `nadb.` is 1231. (`SET @name` sets the user's own
  variable, which no policy reads.) A token is checked when it is set. One that
  is refused leaves none behind, not the one before.
- `COM_RESET_CONNECTION` and `COMMIT` / `ROLLBACK` clear as doc 06 says. A
  driver's pool that does not reset (mysql2) keeps a session's token: use the
  other two there.
- `session('name')` works in any statement, and is NULL without a token.

| | |
|---|---|
| 1227 | a token that was refused, or one that `REQUIRE NADB TOKEN` asks for |
| 1369 | a row that a policy does not let in, or a hidden row in the way of an upsert or `REPLACE` |
| 1142 | `ALTER`, `DROP`, `TRUNCATE`, ... of a table whose policies hold the account |
| 1213 | at `COMMIT`: a policy, right or key it wrote under was changed |
| 1054, 3819 | a policy names an unknown column, or something it may not contain |
| 1412 | in a transaction that reads an earlier moment: the view or table was changed or replaced since |
| 3628 | `DROP ROLE` / `DROP USER` of a role that a token mapping gives |
| 1210 | a key that does not fit the algorithm |
| 3959 | a column that a policy uses cannot be dropped or renamed |

`compat/rows.js` runs all of this against a nadb.

## ALTER TABLE

`crates/nadb-sql/src/alter.rs`. Runs `ADD [COLUMN]` (with `FIRST` / `AFTER`),
`MODIFY`, `CHANGE`, `RENAME COLUMN`, `DROP [COLUMN]`, `ADD` / `DROP` of
`PRIMARY KEY`, `[UNIQUE] INDEX`/`KEY`, `[CONSTRAINT] FOREIGN KEY` and `CHECK`,
`DROP CONSTRAINT`, `RENAME INDEX`, several per statement.

The table's CREATE TABLE is rebuilt from its elements as written (each
column keeps its text; keys and foreign keys are printed from the parse with
explicit names, so later drops find them), parsed and checked like a CREATE,
and the rows are rewritten under it: values carried by column name and
coerced to the new type (1265 when one does not fit), new columns given their
default or, NOT NULL without one, the type's implicit default as MySQL,
generated columns recomputed, every index entry rebuilt. A unique key over
duplicates (1062), NOT NULL over NULLs (1138), or a foreign key over orphans
(1452) refuses the whole statement. Catalog entry and rows go in one log
entry: readers see the old table or the new one. A transaction open across
the ALTER fails at COMMIT (the catalog changed), and ALTER inside a
transaction is refused, as CREATE and DROP are.

The answer counts the rows as MySQL does (`Records: 3  Duplicates: 0
Warnings: 0`): all of them where MySQL writes the table again (another type, a
stored column, `ALGORITHM=COPY`, ...), 0 where it works in place. That says
nothing about how nadb does it (`bycopy.rs`). `ALTER INDEX ... INVISIBLE`:
the index is kept and checked, and no query reads by it (`FORCE INDEX` of it is
1176), as in MySQL.

All changes of one ALTER name the columns and keys the table **had**, in whatever
order they are written, as in MySQL: `RENAME COLUMN a TO b, RENAME COLUMN b TO a`
swaps two names. A key follows its columns; `DROP COLUMN a, ADD COLUMN a ...`
leaves the keys of the old `a` to the new one, a `UNIQUE` one too, and is
refused when the new values break it (1062).

**Coming from a version before 29 December 2026:**

- That ALTER dropped the keys on `a` without a word (of a key over several
  columns only `a` went), and a `UNIQUE` one then took values twice. **A lost
  key does not come back with the upgrade.** nadb keeps no record of it, so compare
  each table that had such an ALTER with your schema files: `SHOW KEYS FROM t`.
  Put it back with `ALTER TABLE t ADD UNIQUE KEY ua (a)` (first `DROP KEY` it if
  it is there with fewer columns). With values there twice this is refused
  (1062) and changes nothing; this finds them, for a key over several columns
  with all of them in both places:
  `SELECT a, COUNT(*) FROM t WHERE a IS NOT NULL GROUP BY a HAVING COUNT(*) > 1`.
- A value given to a generated column is refused now (3105), as in MySQL, by
  `INSERT`, `REPLACE` and `UPDATE`, with `IGNORE` and from a `SELECT` too; only
  `DEFAULT` may stand there. Until 29 December 2026 an `INSERT` took such a value
  and threw it away. A program or a dump that names the column must leave it out.
- A `VIRTUAL` generated column in the primary key is refused now (3106), as in
  MySQL. A table that has one works as before, but no other ALTER of it is
  taken, and its `CREATE TABLE` in a dump no longer loads. After the upgrade:
  `ALTER TABLE t DROP COLUMN a, ADD COLUMN a INT GENERATED ALWAYS AS (...) STORED
  AFTER id` (the primary key stays on it), or write `STORED` for `VIRTUAL` in the
  dump. (`nadb backup restore` takes such a table: it
  loads what was stored, not statements.)
- The Peacekeeper works an ALTER out and sends the finished rows and keys; the
  other nodes only write them. Nodes of both versions store the same, also
  after a restart. As long as an old one can be the Peacekeeper it can still
  lose a key: leave such ALTERs until every node is upgraded.

What changes no row takes milliseconds whatever the size of the table: an index
that goes (`DROP INDEX`, `DROP CONSTRAINT` of a unique key; its entries are
cleared afterwards, a few at a time), other names for columns and indexes, new columns at the end that may be NULL and
have no other default, or both in one ALTER (as `RENAME COLUMN a TO a_old, ADD
COLUMN a FLOAT NULL`), defaults, comments, checks that go. Not yet, though
MySQL can: a new column with a default or between others, one that goes, a
longer VARCHAR, an index dropped and another one added in one ALTER.
`ALGORITHM=INSTANT` is read and does not refuse a copy.

**An index dropped, and going back to an older version.** From a quick drop until
the table is next written again, versions without this (0.1.7 and before) cannot
read its definition. While such a data node is in the cluster, is away, or has
not been heard yet, a drop writes the table again as before, so a rolling upgrade
needs no care. After it, one such table stops the whole older node: when it
leads it ends with `catalog entry for app.t: ...`, and its `nadb backup verify`
and `restore` refuse a backup with one. Nothing is damaged. The way back:

1. Start the new version again.
2. `ALTER TABLE t FORCE` for the table it named. Once that has answered, every
   version reads the table. Do so for each table that had an index dropped; if
   one is left, the older version names it.
3. Go back, or take a new backup for the older version.

**Foreign keys of other tables** follow a column that is renamed (`RENAME
COLUMN`, `CHANGE`), in the same log entry, with `foreign_key_checks` on and off
(`refnames.rs`); a table's keys to itself too, and those of a table that is
being copied. An open transaction that used one of these tables gets 1213. As
in MySQL a column a key refers to cannot go (1829), nor its index (1553), nor
get a type that does not fit (3780), and `ALGORITHM=COPY` cannot rename it
(1846). `RENAME TO` may stand beside other changes; for a table with a policy,
or one large enough to be copied in pieces, it is refused (1235). Rows
written with `foreign_key_checks = 0` are asked for their parent by an ALTER
that adds the key, changes a type in it, or is one that MySQL runs by copying
the table (`ALGORITHM=COPY`, another type for any column, `ADD CHECK`): 1452.
Such an ALTER copies a table with foreign keys in nadb too.

A `REPLACE` deletes the row it takes the place of, so `ON DELETE` counts for its
children, but only for the keys whose values the new row does not have: those
who still find their parent stay as they are, as in MySQL 9.

A row may be its own parent (`up = id`). As in MySQL such a row cannot be
deleted while the key is `RESTRICT` (1451: set `up` to NULL first), and no
UPDATE cascades within one table: a referred value that changes is 1451 there,
whatever the key says. An UPDATE that gives a row new values does not make it
its own parent by them at once (1452). Not as MySQL: a cascade that comes back
to the row it began with, through another table, is refused (1452).

A big table is copied in pieces (at most 5,000 rows, 1 MiB or 50 ms each), one
log entry a piece, and the last entry swaps the tables. There is no limit on
rows. While it runs:

- Reads see the old table, and other tables are written as always.
- Writes to the table wait, as for a lock: 1205 after `lock_wait_timeout`, a
  year unless it is set. (MySQL lets many ALTERs run beside writes; nadb does
  not yet.)
- The ALTER waits first for open transactions that wrote or locked rows of the
  table, as MySQL's metadata lock does, and as long (`lock_wait_timeout`). One that wrote the table and commits
  meanwhile fails with 1213.
- What has been copied is in the log, so a new Peacekeeper goes on with it. The
  client that sent the ALTER is told that the outcome is not known: look at the
  table before you send it again.
- A row that does not fit (1062, 1265, ...) ends it with that error, and the
  table is as it was.

Measured by the independent benchmark (one machine, MySQL 8.4 beside it): an
ALTER that rewrites 1 million rows took 3.3 s (MySQL 4.5 s), 5 million 21.5 s
(MySQL 15.6 s). Writes to that table wait for all of it; other tables go on.
Plan a big one like a short outage of that table.

A table without a primary key keeps a 30-byte row id in the key and in the
row, so its rows are larger: a count that reads them all took 3.9 ms where
the same table with an `INT` key took 2.1 ms (100,000 rows of two numbers).
Give a big table a primary key.

`SHOW CREATE TABLE` is written in MySQL's words (`describe.rs`), or as it was made where those would not make the same table again. Unnamed keys are now named
as MySQL names them (the first column, then `_2`, `_3`).

## Compression and password validation

`COMPRESS` returns a little-endian length followed by zlib data. If that
ends in a space it adds a period, as MySQL does. Empty input stays empty.
`UNCOMPRESS` warns on bad data or a wrong length. NULL stays NULL.
The encoder is pure Rust (`miniz_oxide` 0.8.9 with `adler2` 2.0.1, both
available under Apache 2.0). No system zlib is needed to build or run nadb.
MySQL and nadb can read each other's streams. Their compressed bytes may
differ, so compare the uncompressed values. For a write the Peacekeeper
sends the resulting bytes in the batch. Replicas do not recompress them.

`VALIDATE_PASSWORD_STRENGTH` gives 0 for any non-NULL argument, as on MySQL
9.7.4 without its optional password validation component. It gives NULL for
NULL. nadb has no such component. This function cannot assess password strength.

During an upgrade a node that knows these functions can answer a direct
call, including in `SET`. A write that stores only the result needs no
feature bit. This includes the SELECT part of `CREATE TABLE ... SELECT`.

Before saving an expression with `COMPRESS` or `VALIDATE_PASSWORD_STRENGTH`,
the Peacekeeper must see feature bit 55 from every data node. This covers
generated columns, defaults, CHECKs, keys on expressions, views and triggers.
A future Peacekeeper must be able to evaluate the expression. Error 1235
means a node is missing or still needs an upgrade. Upgrade before restoring
a backup with these definitions. If a restore stops at one, finish the
upgrade and resume with the same backup.

## Engine and account information

`SHOW ENGINE INNODB STATUS` and `SHOW ENGINE NADB STATUS` both report the nadb
LSM store in the columns Type, Name and Status. The status includes the node,
term and applied index when known. It has no InnoDB counters.
`SHOW ENGINES` reports transactions and savepoints and no XA.
`SHOW PLUGINS` lists the built-in authentication and storage plugins from
`information_schema.PLUGINS`. `SHOW PRIVILEGES` lists the privileges nadb
can grant.

`SHOW CREATE USER CURRENT_USER()` shows your account. To name another
account you need the same rights as for its `SHOW GRANTS`. The result shows
the authentication plugin and whether the account is locked. It always
replaces the password hash with `<secret>`, even for an administrator.
Do not use that text to recreate a login.

## EXPLAIN

`crates/nadb-sql/src/explain.rs`. `EXPLAIN` (or `DESCRIBE`, `DESC`) before a
SELECT, INSERT, REPLACE, UPDATE or DELETE on the MySQL port gives one column
called `EXPLAIN`. As in MySQL 9.7.4 the default is TREE. Set the session's
`explain_format` to TREE, JSON, TRADITIONAL or TRADITIONAL_STRICT. The last
two give the 12 columns described below. `EXPLAIN FORMAT=JSON`, `FORMAT=TREE`
or `FORMAT=TRADITIONAL` chooses the format for just that statement.
`nadb check` recognises the session setting. It also distinguishes
`SHOW ENGINE INNODB STATUS` from `SHOW STATUS`, which returns no counters.

The port reads the same plan for all three formats. TREE shows the operations
in order. JSON gives `query_type`, `query_plan`, the operation, access type
and any known table, index and row estimate. When the planner reports several
accesses, they appear together under the statement in order. nadb does not
know MySQL's cost or the full nesting of iterator steps. It omits those and
the rewritten SQL. Its JSON is a subset and has no schema version. The
internal SQL interface still uses the traditional columns.

The statement goes through the code that runs it, up to where rows would be read;
there the chosen plan is noted. Nothing is read, written or locked, and a
transaction does not depend on it at COMMIT.

What to know when reading it:

- Tables come in the order they are joined: the order written, a RIGHT JOIN
  turned round, or a better one (doc 08 §6). `Tried first, up to N rows`: this
  order is given up after so many rows for the next one, which is not told.
- `rows` is NULL unless it is known from whole unique keys (`const`, `eq_ref`,
  a list of them): nadb keeps no statistics. `filtered` is 100 when `rows` is
  known and no condition is left to test, otherwise NULL.
- `type`: `const`, `eq_ref`, `ref`, `range`, `index` (a key walked in order
  until the LIMIT is met, or counted) and `ALL`. A `ref` of `const` also
  stands for a value of the outer row in a `DEPENDENT SUBQUERY`.
- `key_len` counts the bytes MySQL would, so it tells how many parts of the
  key are used.
- `index_merge`, `Using union(a,b)`: the arms of an OR are read each by its own
  key (doc 08, "OR by keys"); `key` and `key_len` have one for each. If all use
  the same key it is a `range`. Not told: that the table is read instead when
  more keys are found than may be held.
- `Using join buffer (hash join)`: the table is read once, from the second row
  before it on, and its rows are looked up in memory; `(Block Nested Loop)`:
  the same without a column to look up by. The first row may be looked up by
  another of the `possible_keys`. A table too large to hold is read for each
  row instead: that is only found out when it runs.
- `Using index for group-by`: one or two seeks per group. It is given up for a
  full read when the groups turn out to be tiny.
- `Range checked for each record`: whether a key serves depends on the values
  of the row before it (a text compared with a date, a value in a document).
- Not told, as it is found out when it runs: that a long read or a join runs
  on several threads, which may read another table first and hold the rest;
  that a table looked up by a key very often is held in memory from then on.
  Also not told: foreign keys that are checked or cascade.

A unit test runs 4,000 random queries and compares the keys walked with those
told. `EXPLAIN ANALYZE` is refused (1235). An unknown format is 1791.

It takes the rights the statement takes. A view is told by the tables under
it, so that takes SELECT on them for the one who asks, not for the view's
definer (1345).

## SHOW TABLE STATUS

`SHOW TABLE STATUS [FROM db] [LIKE 'x' | WHERE ...]` is a query on
`information_schema.TABLES`, so the two agree, also in what nadb does not
count: `Rows` and the lengths are 0 and `Create_time` is NULL. It lists the
tables the account has any right on.

## SHOW PROCESSLIST

`SHOW [FULL] PROCESSLIST` and `information_schema.PROCESSLIST` show the
connections of **the node that is asked** (`crates/nadb/src/processes.rs`):
ask each node for all of them. `Id` is `CONNECTION_ID()`, which is unique on
one node only. `Host` is the client's address and port, `Time` the seconds
since the statement started or ended, `Info` the statement (100 characters
without FULL, 64 KiB with it), with `<secret>` for passwords.

An account sees its own connections. nadb has no PROCESS privilege: who may
manage accounts (CREATE USER on `*.*`) sees all, as does everyone while there
are no accounts. The table cannot be joined with others yet (1235), and does
not exist for `nadb sql` and the HTTP API.

## KILL

`KILL [CONNECTION | QUERY] id` is for the connections of the node that is
asked, by the id they have there. An account may end its own; the others
(1095) take the right to manage accounts, as SHOW PROCESSLIST. (As in MySQL,
an id that is not there is 1094, so an account can find out which are.)

- The statement ends with 1317 within a fraction of a second (`GET_LOCK`: a
  second), also one that waits for a row. Its transaction stays open after
  `KILL QUERY`, with what it wrote before; `KILL` closes the connection and
  rolls it back. `SELECT SLEEP(n)` alone gives 1 and no error, as in MySQL.
- A `CREATE`, `ALTER` or `DROP` that runs cannot be stopped: `KILL` is refused
  then (1235). A `COMMIT`, and an INSERT of rows that are being written, are
  carried to their end and answer so.
- A client that goes away has the same effect: a write of its that still
  waits for a row does not happen later.

## Who runs a SELECT

Each wait for another thread is a wait for a CPU, and on a machine that other
programs use as well it can be longer than the read. So on a MySQL port of the
Peacekeeper:

1. The connection's own thread runs it, and no other one is woken, if it is
   outside a transaction, reads stored tables with plain expressions (the list
   in `query/light.rs`), and the last state is on the shelf
   ([doc 16](16-read-lease.md#164-a-read)). The bounds are 1,024 rows, 4 MiB
   and 200 ms read, and 32 KiB of rows.
   A statement that is known to need more rows gets 8,192 (since 0.1.8).
2. In a transaction, or when a write has just changed the state, the loop is
   asked and gives the read back to the connection, with the same bounds.
3. All others run on a query thread: what is not in those bounds, and what
   comes through another node or the client port.

At most 16 reads run at once, on whatever threads, as before. A try that did
not fit is run again from the start as in 3. The next statement like it (the
same but for its numbers and texts) is tried with 8,192 rows. If one does not
fit those, none like it is tried for 500 times what that took, at most 10 s:
each wastes at most a 500th of a CPU, all of them together a fifth.

A try with 8,192 rows needs a place on the CPU that long reads share. It waits
for one only behind another such try. Nor is it made
if the plan shows that more rows are in the range. Beside a long read the
statement is tried with 1,024 rows, as others are: it may be a small one.

Measured for 0.1.8 on a shared machine, without and with the larger try: one
node of each, on copies of one data folder, pinned to 2 CPUs from their start,
both at the same time, CPUs swapped after each round. Three programs on each
CPU computed and slept in turn (about 30 % of it each). 40 connections with
pauses, 490 SELECTs a second, half by key and half a sum over 3,000 rows;
eight rounds of 8 s. Per SELECT:

| | without | with |
|---|---|---|
| wake-ups of connection and query threads | 2.19 | 1.50 |
| CPU used by these threads | 0.73 ms | 0.73 ms |
| time they waited for a CPU | 0.96 ms | 0.74 ms |
| the sum, median | 2.5 ms | 2.0 ms |
| the read by key, median | 0.27 ms | 0.26 ms |

The sum's median was lower in each of the eight rounds; the 95th percentiles
did not differ clearly. **Without other programs on the CPUs there is no gain
in time:** one connection that only sums had 2.98 wake-ups for each without
and 1.00 with, and the same median (1.2 ms). Four connections that sum without
a pause had neither: with 2 CPUs the long reads have one place, and most of
the tries found it taken. Level within the differences between rounds: 1 and 16
connections that read by key without a pause, 16 that write, and sums beside a
join that keeps that place for half a second. Not measured: a cluster of
several nodes, reads that come through another node, tables that do not fit in
the cache.

A `SELECT ... FOR UPDATE`, `UPDATE` or `DELETE` by unique keys in a
transaction, and there an `INSERT` of a few rows without `AUTO_INCREMENT`, is
carried out by the connection's thread too while the loop is busy, and the loop looks whether what it
read is still so ([write path](02-write-path.md#a-statement-tried-by-its-connection)).
A client sees no difference.

### What is not prepared again

Most of what a small statement costs is not its rows but making it ready. Five
short ways save a part of that. None of them keeps a plan: the key is chosen
each time, by the tables as they are then.

- The parsed form of a statement is kept by its text without its numbers and
  texts (`template.rs`), and the new values are put in. It is made the second
  time such a text comes. What is read otherwise, a comment, a variable or
  `LIKE ... ESCAPE`, say, goes to the parser. Only a value the parser takes as
  it is, whatever it says, is put in: a side of a comparison, or one of an
  INSERT. One in a function or in what is selected belongs to the text. At most
  4,096 texts are kept, 16 MiB in all with their parsed forms (by estimate). To
  make them may take only the time that they save, and 1% of a core. When the
  room is full, what was of use in the last second stays: with more texts than
  fit, some are kept and the others go to the parser.
- A condition that compares an INT or a text column with its like takes none
  of the passes for dates, JSON, years and so on (`settled.rs`).
- `id = 5` on the whole primary key, and a join that primary keys narrow to one
  row, are not compared with other ways.
- A SELECT of columns of one table, with plain comparisons or no WHERE, and no
  ORDER BY, goes straight from its parsed form to the rows (`plain.rs`). Not
  where two collations or character sets meet, for a view, a table with row policies, a JSON column or FOR UPDATE, say.
- The answer of a join or a sum that fits one page goes to the client as typed
  rows, as that of a SELECT from one table does, not by way of JSON.

`NADB_TEMPLATES=check` takes the long way as well each time for the parsed form,
the passes, the key of `id = 5` and the SELECT of one table, and stops the statement if they differ;
`off` turns the first of them off. Both are for tests.

## Who served a statement

`SELECT v, @@nadb_node, @@nadb_term, @@nadb_applied FROM t` says of this very
statement, whichever node the client is connected to:

- `@@nadb_node`, `@@nadb_term`: the node whose leadership was proven for it, and
  in which term (by a lease or by a round to a majority; doc 02 §3);
- `@@nadb_applied`: the entry of the log up to which it read. In a transaction
  under REPEATABLE READ that is the moment of its snapshot.

They are for testers, who compare them with who led when. What is not known
exactly is NULL, never a guess: all three in a SELECT without a table (the port
answers it), a locking read, a SELECT inside a write, and anywhere but in the
list of a SELECT; node and term while voters of a version before the lease make
a proof impossible; the entry after a write of the transaction's own under
REPEATABLE READ, whose rows may be newer than the snapshot around them. What a
transaction wrote itself is in its answers and in no entry yet.

## Warnings

`SHOW WARNINGS`, `SHOW ERRORS` (both with `LIMIT`), `SHOW COUNT(*) WARNINGS |
ERRORS`, `@@warning_count`, `@@error_count` and the count in the OK and EOF
packets tell of the last statement. `GET [CURRENT] DIAGNOSTICS` reads that
same list without clearing it. Every other statement begins a new list.
1024 are kept, the others counted; `sql_notes = 0` leaves notes out.
There is a warning, with MySQL's code and words, for:

- what a write with `IGNORE` left out or changed (below), tables that
  `IF EXISTS` did not find and `IF NOT EXISTS` found;
- `/`, `%`, `DIV` by 0 and the logarithm of 0 or less in a query;
- a text that is no number or date where one is asked for: in `+ - * / %`,
  `|` and its like, `CAST`, the rounding functions and those of dates; a text
  that `CAST` cuts; a `GROUP_CONCAT` that is cut;
- old ways of writing: `&&`, `||`, `!`, `BINARY x`, `VALUES(c)`, `:=`,
  `SQL_CALC_FOUND_ROWS`, `utf8`, `utf8mb3`, widths of integers, `ZEROFILL`;
- a `sql_mode` with one of strict mode's parts without the others.

There is **none** where MySQL has one for: a text compared with a number, or
taken for true or false (`WHERE t = 5`, `AND '5a'`); a second index on the same
columns (1831); `HOUR`, `UNIX_TIMESTAMP` and `TIMESTAMPDIFF` of a text that is
no date; a `DECIMAL` that is cut to its type's largest; the statement as MySQL
rewrote it, after `EXPLAIN` (1003). A query that sorts
or leaves rows out may work a value out more or fewer times than MySQL, and
warns as often. `max_error_count` over 1024 is refused. For accounts that do
not manage accounts, a warning about a value read through a view does not show
that value (doc 06 §3.5).

`GET DIAGNOSTICS @n = NUMBER, @r = ROW_COUNT` sets user variables to the
number of conditions kept and the last row count. Use `GET DIAGNOSTICS
CONDITION @n @s = RETURNED_SQLSTATE, @e = MYSQL_ERRNO, @m = MESSAGE_TEXT`
to read the last condition. The first is number 1. An invalid number adds
error 1758 and leaves the variables alone. The origin fields say ISO 9075.
The names of constraints, catalogs, schemas, tables, columns and cursors are
empty. The state of a warning with no known mapping is HY000. In a procedure
it knows fewer names ([doc 20](20-procedures.md), section 6). MySQL refuses PREPARE for it (1295).

## CREATE TABLE from a query

`CREATE TABLE ... [IGNORE | REPLACE] [AS] SELECT ...` creates and fills the
table in one batch. IGNORE and REPLACE use the same rules as INSERT IGNORE
and REPLACE. If several rows have the same primary key, IGNORE keeps the
first with a warning for each duplicate. REPLACE keeps the last and counts
both the deletion and the insertion. Use ORDER BY to specify the order.
Without either option a duplicate fails the statement and leaves no table.

A new table without a character set of its own takes the default of its
[database](#databases).

## JSON_TABLE

Since 0.1.8. `JSON_TABLE(document, path COLUMNS (...)) [AS] name` makes a row
of each value that the path finds:

```sql
SELECT o.id, l.line, l.sku, l.quantity
FROM orders o
JOIN JSON_TABLE(o.items, '$[*]' COLUMNS (
  line FOR ORDINALITY,
  sku VARCHAR(20) PATH '$.sku',
  quantity INT PATH '$.quantity' DEFAULT '1' ON EMPTY,
  gift INT EXISTS PATH '$.gift',
  NESTED PATH '$.tags[*]' COLUMNS (tag VARCHAR(20) PATH '$')
)) AS l;
```

- The document may name columns of the tables before it, in a `LEFT JOIN ... ON TRUE`
  too, and those of an outer query. It stands in subqueries, `WITH`, views,
  procedures, triggers, `INSERT ... SELECT` and joins of `UPDATE` and `DELETE`.
- All of MySQL's column forms: `FOR ORDINALITY`, `PATH`, `EXISTS PATH`, `NESTED PATH`,
  and `NULL`, `ERROR` or `DEFAULT '...'` for `ON EMPTY` and `ON ERROR`. Types,
  cutting, NULLs, error numbers and warnings are those of MySQL 9.7.4, except for
  the list below. A value that does not fit gives NULL unless `ERROR ON ERROR` asks.
- Each different document is read once, and its rows are held once, however many
  rows have it. (Before that the documents of all joined rows are held for a moment, equal ones
  too: 900 times one of 600 KB is refused for its size.) The rows are held until the statement ends and count toward
  the result pool, as those of a derived table. A document is read in its text,
  without building a tree of it. All documents of the rows that `WHERE` leaves are read
  before the first row is answered, also with a `LIMIT`: over a very large table
  narrow it down by other columns, or the statement is refused for its size
  where MySQL would go on.
- While a data node runs 0.1.7 or older, `JSON_TABLE` in a view, a trigger or a
  procedure is refused (1235): that node could not read its catalog. Before you
  **go back to 0.1.7 or older**, drop what has one: such a node does not start with it. Take back the
  [FILE right](#load-data-infile) first too (`REVOKE FILE ON *.* FROM ...`).

Refused with 1235: inside brackets, one that names a table outside them;
`EXISTS PATH` with a JSON, date, time, `ENUM`, `SET` or binary type; `ZEROFILL`.
Different from MySQL:

- 18446744073709551615 in a `DECIMAL` column stays that number or is out of range; MySQL reads -1.
- A document from a derived table that does nothing but name columns works;
  MySQL gives error 1210.
- The `DEFAULT` of an `ENUM` column, and with `ERROR ON ERROR` its value, must be one of the
  members (3669). MySQL refuses most others too, and takes a few, such as `0` or
  `"2020-01-01"`, as an empty text.
- With `ERROR ON ERROR` nadb gives the error; MySQL gives `SHOW WARNINGS` a second line with the value.
- A view made on a connection with another collation compares its texts as
  the connection that reads it, unless the column has a `COLLATE`.

## LOAD DATA LOCAL INFILE

A MySQL client can send a file from its own machine. Enable local files in the
client (for example, `mysql --local-infile=1`) **only when you trust the server**.
Each node starts with local files OFF unless you give `nadb serve` the
`--local-infile` flag or set `local-infile = true` in its configuration file.
Behind a proxy, set it on every node that can receive imports. During an
upgrade, add the option only on nodes that understand it.

An administrator can run `SET GLOBAL local_infile = ON` or `OFF` to change
the switch on the connected node until its next restart. This needs the
global `CREATE USER` right once there are accounts. Check the current node
with `SELECT @@global.local_infile`. With either side disabled the server
refuses the request with error 3948.

For example, a client can send a CSV with a heading and two fields per row.

```sql
LOAD DATA LOCAL INFILE 'customers.csv' INTO TABLE customers
  CHARACTER SET utf8mb4
  FIELDS TERMINATED BY ',' OPTIONALLY ENCLOSED BY '"'
  LINES TERMINATED BY '\n' IGNORE 1 LINES
  (id, @name) SET name = TRIM(@name);
```

Send the statement by itself as text. The server checks the table and rights,
then asks once for the literal filename in that statement. It never opens that
path. Prepared statements, procedures, triggers and a group of statements
cannot request a file. The form without `LOCAL` is [below](#load-data-infile).

The defaults are tabs between fields, a newline between records and a backslash
for escapes. `\N` means NULL. You can change the separators, add a line prefix
with `LINES STARTING BY`, change or turn off escapes with `ESCAPED BY`, or skip
a heading with `IGNORE n LINES`. `CHARACTER SET` accepts utf8mb4 (the default),
utf8mb3, utf8, ascii, latin1 and binary. An empty field separator with no
enclosure reads fixed widths in bytes for common integer, character, binary
and date columns. Use separators with other types and with user variables.

When the escape and enclosure are the same, double that character to escape
it. A generated column consumes a field but the server computes its value.
A missing input variable becomes NULL. In a short row, a missing column that
starts as NULL stays NULL. Otherwise text starts empty and numbers start at
zero. Columns omitted from the input list keep their declared defaults.

Lines, fields and warnings follow MySQL 9.7.4's own reader. One separator at
the end of a line is fine. The last line needs no line end. A quote that is
never closed stays in the value. NULL for a NOT NULL column gives warning 1263
and the zero value. Rows that a CHECK keeps out are not counted.
[Random files](../compat/load-data-random.js) compare rows, counts, warnings
in their order and errors on both servers. What still differs:

- A value for a generated column is skipped without the warning it may give in MySQL;
  a strict `REPLACE` loads the row where MySQL refuses a value that does not fit the column.
- The text 0 for an ENUM column in a strict REPLACE is refused with 1265.
- A zero byte in a text for an ENUM makes it no member (1265). MySQL passes over it.
- A date text with a three-digit year is read as INSERT reads it, where MySQL may store the zero date.
- Line ends and tabs cut from the end of a text that is too long give warning 1265 (1406 if strict), where MySQL has a note.
- The notices 4095, 4096 (odd delimiters in a date) and 1287 (utf8mb3) are not sent.
- After an error SHOW WARNINGS has the first bad value of that row, not all of them, and input variables keep their old values.
- Messages show a value as it is, where MySQL stops at a zero byte and writes other bytes as `\xNN` or `?`.
- An input variable holds its text in UTF-8. In MySQL it keeps the character set of the file, which `HEX(@v)` shows.
- With `CHARACTER SET ascii` a byte that is not ASCII ends the load with 1300.
- On a table with a BEFORE INSERT trigger, NULL that the trigger leaves in a NOT NULL column gives 1048, not 1263.

You can also load through a view that accepts inserts. The account needs
INSERT and, for `REPLACE`, DELETE. The same row policies,
constraints and triggers apply as for ordinary writes. Plain LOCAL and IGNORE
skip duplicate keys with a warning. REPLACE can remove rows. The answer gives
Records, Deleted, Skipped and Warnings.

**One file is one transaction in autocommit.** In an open transaction the
server sets a private savepoint. A failed import rolls back to it, leaving
earlier statements for the caller to commit or roll back. If that rollback
or the release of the savepoint cannot be confirmed, the server abandons the
whole transaction. Error 1213 means you must retry the earlier work too.

`KILL QUERY` during the upload cancels the import with error 1317. The client
must finish sending the file packets, including the empty end packet, before
it can read the error and use the connection again.
A missing end packet, a bad packet number or a 30-second pause waiting for file
data ends the connection. An empty packet ends the file normally. If the client
sends it early there is no way to tell that it meant to send more.

There is no file size limit of its own. The server reads a row at a time and
submits small groups of rows in the same transaction. **All encoded writes
together, including indexes and earlier changes, must fit one log entry
(currently 63 MiB)** and the node's open transactions share a memory budget.
The node receiving the file counts unfinished fields, pending rows and input
variables against that budget, even if another node leads. Run fewer imports
at once if they fill the budget. An oversized import fails with error 1197.
The server discards its writes and reads the rest of the upload so the next
command can run. Send smaller files in separate transactions if committing
them separately is acceptable.

During an upgrade, connect to an updated node. The leader receives ordinary
INSERT IGNORE or REPLACE statements and replicas receive the usual key changes.
The leader can report an oversized transaction after each group without
encoding the previous rows again. An older leader checks the log entry size
only at COMMIT. In that case an open transaction can see a successful LOAD
followed by a failed COMMIT. The shared memory budget still applies.

[Known differences](known-faults.md#other-differences) and tests for
[the client protocol](../scripts/load-data-test.js),
[interrupted and large transfers](../scripts/load-data-test.py),
[loss of a majority and concurrent uploads](../scripts/load-data-cluster-test.py) and
[grants and policies](../scripts/load-data-policy-test.js).

## LOAD DATA INFILE

Since 0.1.8 a node can read a file of its own machine, without `LOCAL`. **It is
off unless the operator names one folder when the node starts:** `nadb serve
--secure-file-priv /srv/import`, or `secure-file-priv = /srv/import` in the
settings file. `SELECT @@secure_file_priv` shows it (NULL: off). It cannot be
changed while the node runs (1238).

```sql
GRANT FILE ON *.* TO 'importer'@'%';
LOAD DATA INFILE '/srv/import/customers.csv' INTO TABLE customers
  FIELDS TERMINATED BY ',' IGNORE 1 LINES;
```

- **The file is read on the node your connection is on,** in the folder that
  node was given. Behind a proxy that can be any of them: put the file on
  each, or connect to the node that has it. The folder can differ from node to node.
- **Only files in that folder.** The whole path is needed. `..` or a symbolic link that leads
  out of it gives 1290, whatever is there. nadb looks at the file it has
  opened, so a link put there at that moment does not help either. A folder
  or a pipe gives 1085, a file that is not there 13. A hard link is the file
  itself: let only those you trust write in the folder.
- The folder must be there when the node starts, apart from the data folder and without the cluster key or the TLS key in it, and readable for
  the user the node runs as. The service of `nadb install` sees nothing in
  `/home`, `/root`, `/tmp` and `/var/tmp`.
- **The account needs the FILE right,** which is given only `ON *.*`, and INSERT
  on the table (DELETE too for `REPLACE`); else 1045. Accounts with all rights
  `ON *.*` have it, also those from before 0.1.8. While a data node runs 0.1.7 or older FILE can be given
  only as part of `ALL` (1235 otherwise).
- Separators, columns, `SET` and sizes are those of [LOAD DATA LOCAL
  INFILE](#load-data-local-infile). Without `IGNORE` or `REPLACE` the first row
  that does not fit ends the statement, and nothing of the file stays: 1062 for a
  duplicate key, and with a strict `sql_mode` 1261, 1262, 1263, 1265, 1366 or 1406 for the
  values. `IGNORE` does as `LOCAL`.

`LOAD XML` is not there. `SELECT ... INTO OUTFILE` writes no files.
[The test](../scripts/load-data-file-test.js) runs a cluster of its own.

## IGNORE

`INSERT IGNORE`, `UPDATE IGNORE` and `DELETE IGNORE` go on where the statement
would fail, with a warning for each (`crates/nadb-sql/src/adjust.rs`):

- a row that would be there twice (1062), break a foreign key (1451, 1452), a
  CHECK (3819) or a view's CHECK OPTION (1369) is left as it was, with all that its
  foreign keys would have changed;
- a value that a column cannot hold becomes the nearest one it can: the end of a
  number's range (1264), the number a text begins with (1265), 0 (1366), a text
  that is cut (1265) or has `?` for what the character set has not (1366), the
  zero date (1264, 1265), `''` for no member of an ENUM (1265); NULL and no
  value at all in a NOT NULL column become the type's 0 (1048, 1364).

Still an error with IGNORE: a subquery that gives several rows (1242: MySQL goes
on), bytes given to a number column or to
one of another character set than UTF-8, a DOUBLE that is too long for a text column, and
a text in JSON given to a number column. In a joined UPDATE the warnings of all values
come before those of all rows.

## ANALYZE, OPTIMIZE, CHECK, REPAIR TABLE

They answer with MySQL's rows. `CHECK TABLE` reads every row, looks its
entries up in each index and counts the entries, whatever words follow it
(`QUICK`, `FAST`: 120,000 rows with an index in 0.3 s); it reads one node's
copy, the Peacekeeper's. nadb keeps no statistics, so `ANALYZE` has nothing to
do; nor has `OPTIMIZE`, which says so in a note. Histograms are refused (1235).
As in MySQL `CHECK` takes `SELECT` on the table, and the
others `SELECT` and `INSERT`; a grant on one column is enough.

`CHECKSUM TABLE a, b [QUICK | EXTENDED]` gives one row per table. Missing
tables and views give NULL and an error in `SHOW WARNINGS`. QUICK gives NULL
as on InnoDB. Otherwise nadb reads the rows in the transaction and adds their
64-bit hashes as for restore (doc 08). Equal rows in any order give the same
number across nodes. Compare numbers only between nadb tables with the same
column types. MySQL uses its own row format. This takes SELECT on the whole
table. Accounts subject to row security get NULL for that table.

## Settings of a connection

`crates/nadb/src/settings.rs` reads a `SET`, `crates/nadb-sql/src/session.rs`
has the rules. Every value is worked out before one is set (an expression, a
user variable, `(SELECT expression)` without FROM), so what mysqldump writes
around a dump works. `SET GLOBAL` of one of the five is refused (1235) unless
it is the default: nadb would forget it.

- **READ ONLY** as in MySQL: `START TRANSACTION READ ONLY`, `SET [SESSION]
  TRANSACTION READ ONLY` and `transaction_read_only`. INSERT, UPDATE, DELETE,
  REPLACE and `SELECT ... FOR UPDATE` are 1792. A CREATE or ALTER commits the
  transaction and runs, unless the session is read only. The isolation level
  has its effect (above); `SET GLOBAL` of another than the default is 1235.
- `COUNT(DISTINCT UUID())`, `COUNT(DISTINCT RAND())`: MySQL counts 1, since
  no column is in it; nadb counts the values the rows have, as MySQL does
  for `COUNT(DISTINCT IF(n > 0, UUID(), NULL))` (P316).
- **sql_mode.** Honoured: `NO_AUTO_VALUE_ON_ZERO`, and with a STRICT mode
  `NO_ZERO_DATE`, `NO_ZERO_IN_DATE` (1292) and `ERROR_FOR_DIVISION_BY_ZERO`
  (1365, 3020 for a logarithm, in a write), and `ONLY_FULL_GROUP_BY` (above).
  `NO_ENGINE_SUBSTITUTION`, `NO_DIR_IN_CREATE` and `IGNORE_SPACE` are taken
  without effect. Without a strict mode INSERT and UPDATE cut or change a value
  that does not fit and warn, as in MySQL. ALTER stays strict: a text too long for
  its new type is 1265 and NULL in a column made NOT NULL 1138, where MySQL
  changes them. `ANSI`, `ANSI_QUOTES`,
  `PIPES_AS_CONCAT` and `REAL_AS_FLOAT` are followed (`ansi.rs` writes the
  statement as nadb reads it); refused in them: `||` in a CREATE or ALTER (but in a trigger it is taken), and
  SHOW CREATE with ANSI_QUOTES. (There a computed column without `AS` is headed
  `` `a` + 1 `` where MySQL heads it `"a" + 1`.) Other modes that change what a statement
  means are refused (1235):
  `NO_BACKSLASH_ESCAPES`, `HIGH_NOT_PRECEDENCE`,
  `NO_UNSIGNED_SUBTRACTION`, `PAD_CHAR_TO_FULL_LENGTH`,
  `TIME_TRUNCATE_FRACTIONAL`, `ALLOW_INVALID_DATES`.
  (Who adds `NO_BACKSLASH_ESCAPES`: the `AS '...'` after a value, and the values
  themselves, are written with backslashes, `quote` in `mysql.rs`.)
  A prepared statement keeps of its prepare, as in MySQL: how sql_mode reads it, the
  database (`DATABASE()` too) and the collation of its texts and parameters; it takes
  the rest, as the time zone and the strict modes, from the session it runs in. This is
  set once, at the prepare (`kept.rs`), and nothing changes it later: neither an error
  nor a table that was dropped and made again. That no database was chosen is kept
  too: such a statement never takes a later one. What a prepared `SET` changes
  in the session stays changed.
- **Refused at the prepare**, as in MySQL: a statement that cannot be read (1064), one
  that needs a database when none is chosen (1046), and one that reads or writes a table
  that is not there (1146). If this node does not have the table, the Peacekeeper is
  asked first. An account without a right to the table hears of that at the execute,
  whether it is there or not. A query with an unknown column (1054), a name that two tables have (1052,
  1060, 1066) or a UNION of unequal members (1222) is refused there too. An unknown
  column in a write and a wrong value in a `SET` are still found at the execute only. On a fresh connection without a database,
  unprepared statements can use `main` implicitly. MySQL says 1046. After the
  current database has been dropped, both give 1046.
- **time_zone**: an offset from -13:59 to +14:00, `SYSTEM` or `UTC` (nadb's own
  time is UTC), or the name of a loaded zone (see "Named time zones"); another
  is 1298, as in a MySQL without zone tables. `NOW()`
  and its like, `FROM_UNIXTIME`, `UNIX_TIMESTAMP(text)`, texts with an offset of
  their own, and TIMESTAMP columns read and written follow it
  (`crates/nadb-sql/src/zone.rs`: a TIMESTAMP is kept in UTC; the statement
  reads rows and keys moved to its time and its writes are moved back). A
  TIMESTAMP takes 1970-01-01 00:00:01 to 2038-01-19 03:14:07 UTC (1292). With an
  offset, and refused with a clear text: a literal DEFAULT of a TIMESTAMP
  column, and an ALTER that rewrites a table that has one; and `SHOW CREATE
  TABLE` shows such a DEFAULT in UTC. Prepared rows go in one by one then.
- **sql_select_limit** cuts a SELECT without a LIMIT of its own, and the lists
  of SHOW; not the SELECT of an INSERT or CREATE TABLE.
- **sql_safe_updates**: an UPDATE or DELETE without LIMIT that finds its rows by
  no key, or by a key for each arm of an OR (as MySQL), is 1175. One of joined
  tables is then refused (1235).
- **lc_time_names** (MySQL's 111 locales, by name or number; 1649),
  **default_week_format**, **div_precision_increment** (0 to 30),
  **cte_max_recursion_depth** (3636) and **insert_id** (for the next INSERT that
  makes an id) work as in MySQL, each for its connection; `SET GLOBAL` of one
  to another value than the default is 1235.
- **innodb_lock_wait_timeout** (1 to 1,073,741,824 s, 50) is how long a statement
  waits for a row, **lock_wait_timeout** (1 to 31,536,000 s, which is also the
  default) how long it waits for the end of an ALTER, or an ALTER for its
  table: then 1205, and an open transaction stays open. A number outside is
  taken for the nearest (warning 1292). The value of the connection that waits
  counts, on any node; one wait may be 20 ms longer. A statement that is woken and
  finds its row taken again goes on with the same wait. `SET GLOBAL` to another
  value than the default is 1235, and the `SET_VAR` hint has no effect.
- `last_insert_id`, `auto_increment_increment`, `auto_increment_offset` and
  `sql_auto_is_null` are refused (1235) unless set to their default, and so is
  SET NAMES of another character set than UTF-8. Others are passed over.
- `ADDTIME(t, d)` with a DATE column adds its day of the month in days, and
  `ADDTIME(t, (SELECT d))` reads the date as a text; MySQL 9.7.4 adds nothing in
  both.
- `nadb restore` loads as a dump asks by its own SETs: with those of mysqldump ids of 0 and
  zero dates stay ([doc 08](08-sql-and-restore.md)).

A statement that is not UTF-8 (`rawtext.rs`): a quoted value is taken as its
bytes (`X'...'`), as mysqldump writes binary columns without `--hex-blob`;
elsewhere it is 1300. A BIT is answered as its bytes, `b'101'` is a value of
bits, and a text written into a BIT is its bytes, all as in MySQL.

### Parameters

A parameter gets its type from where it stands, as MySQL 8 does at PREPARE:
`price + ?` beside a DECIMAL is a DECIMAL, `d >= ?` beside a DATE a DATE. The
value sent is made one of that type, so '1.5' as a text (mysql2 sends texts as
they are, numbers as DOUBLE) adds to a price without a rounding error, and
an index on the column is found. A value of another kind (1.5 for an INT, a
DOUBLE for a DECIMAL) has the statement prepared again: from then on each
parameter has the type of its values, for this statement of this connection, also
after an ALTER of the table. (Where a text is taken, as in `CONCAT(?, 'a')` or beside
a VARCHAR, a number changes nothing: the next text is one.) So `price * ?` given the number 2 and then the text
'2' answers a DOUBLE both times, as in MySQL. `EXECUTE ... USING` does
the same with user variables, and a parameter may count the rows of `LIMIT`,
`ROWS ? PRECEDING`, `NTILE` and `LAG`.
A `YEAR` reads later texts as numbers once a DOUBLE or DECIMAL was bound; in MySQL a text below zero or past 2^64 does that
too (and for an INT, with a line end before `1e400`), here not. A `BIT`, `ENUM` or `SET` column takes
a text sent after a number by the same kept statement as a number, as in MySQL. A `JSON` column does so only in MySQL, which then refuses it (3140).

The value before a parameter matters too. Beside a `YEAR`, a text can be
read as a whole number and a DOUBLE can keep its fraction. A parameter in
`NULLIF(tm, ?)` compares with a TIME, so the number 5 matches `00:00:05`.
If a table change forces a new prepare with a number outside the TIME range,
the following text is read as a number. For example, after 8400000, the text
`'2024-01-01 10:00:00'` no longer matches `10:00:00` in that comparison.
To compare the same sequence of values on two servers, prepare once on each
and execute the values in the same order, including any intervening DDL.

In a `BETWEEN` with a text column and a `DATE` or `DATETIME`, a third text
or date calls for comparing all three as moments, to the microsecond. A date
alone means midnight. A numeric third operand instead compares the digits of
the date with the number that starts the text. When a date column can store a
numeric constant bound, MySQL uses the packed date value for that bound.
A parameter sent as a number keeps its numeric type for that comparison.
In a range without a numeric column or constant, a date sent after a number
can change a range parameter back to a date. When the table changes, a text that cannot be read as the
previous date can make the parameter a text again.

**A kept statement keeps the types of its prepare when the table changes**, as in
MySQL. Prepared beside an INT, `v = ?` with the text '007' still finds both '7'
and '007', and an UPDATE or DELETE writes both, after `ALTER TABLE ... MODIFY v
VARCHAR(16)`, and also when the table was dropped and made again or another
was renamed into its place, on the table itself and through views. Prepare the
statement again after such a change and it finds only '007'. The same for a DATE,
DATETIME or TIME column that is made a VARCHAR or a number: `d <> ?` given '2024-5-6' still
means that day (a TIME becomes the text '01:02:03.000000', as in MySQL). The other way round
it is not the same: prepared beside a VARCHAR that is a DATETIME or a TIME now, MySQL does not find
the row for 20240506 or '9:05:00', nadb does. Four things
move the type on, there and here: a number given beside a VARCHAR
counts from the next change of the table on; a NULL in the first execution
after a change gives the parameter the type the column has by then; a value that cannot be
read as the date the parameter was (`COALESCE(d, ?)` given 'b-7') goes in as it is
sent, while '2024-5-6' and 20240506 stay dates; and an
execution that was refused (no such table or column) lets go of it. (`FLUSH TABLES` counts
as a change in MySQL, not here.) Only the types
move: the statement means the same database as at its prepare. The
part `kept` of `compat/compare.js` compares kept statements over random
changes, the part `presets` what a prepared statement keeps of the session and
what it leaves there.

The types are worked out at the prepare, on the node that the client is
connected to, from its own copy of the tables. That copy can be a moment
behind a change made through another node, so a prepare with parameters first
asks the Peacekeeper which log entry last changed a table or view, and
waits until this node has it (`SqlConn::tables_at`, `Typed::first`): one
question over the network for each prepare on a node that does not lead. Each
execution then carries the log index that its types were worked out at. If a table
changed after it, the Peacekeeper runs nothing and says so, and the node takes in
that change and sends the statement again (`tables_moved`); its parameters keep the
types of the prepare, as in MySQL. A statement whose types cannot be told is refused
with 1205, never typed by an older copy: when there is no Peacekeeper, or when
this node is more than 10 s behind. Two gaps: a former Peacekeeper that
was cut off and does not know it yet answers with its own last entry, until it
must prove for each read that it still leads; and nodes of an older version.
Test: `node scripts/prepare-after-ddl-test.js BINARY`.

**Columns at the prepare.** The answer to `COM_STMT_PREPARE` says how many columns
the statement answers, and describes them, as MySQL does: for every query (SELECT,
UNION, WITH, TABLE, VALUES) and for each SHOW that MySQL reads as a query (TABLES,
COLUMNS, INDEX, DATABASES, VARIABLES, STATUS, TABLE STATUS, TRIGGERS, PROCEDURE STATUS, COLLATION, ...). It
says 0 for a write, and also where MySQL says 0 although rows come: EXPLAIN, SHOW CREATE,
SHOW GRANTS, SHOW ENGINES, SHOW PROCESSLIST, ANALYZE TABLE, CALL. Programs of the C
client library need the number: told 0, many do not fetch the rows, and their next
command fails with 2014, "Commands out of sync". Up to 0.1.5 nadb always said 0.

The columns are those of a run without rows (`query::shape`, `mysql/columns.rs`) over this
node's tables: no row is read, `SLEEP` and lock functions do nothing, a recursive
WITH ends after one round. Each parameter is a NULL of its type. So they are what an execute
sends when it finds no row. An execute can send other types, as in MySQL: `SELECT ?`
is a text at the prepare and a number once one is sent. A computed column whose type
nadb tells only from its values (`DATEDIFF`) is a text at the prepare. Widths differ from MySQL as in any answer.

A prepare of a query costs more for it. One connection, one node, on a busy machine, before and
after: a point read 200 and 250 us, `SELECT *` without parameters 104 and 205 us (it now asks the
Peacekeeper whether a table changed), a join of two tables about 240 and 445 us, a query of
information_schema 169 and 360 us; an INSERT is as before. MySQL took about 320 us for the
point read there. A program that prepares once and runs often does not notice.

**Cursors.** An execute with `CURSOR_TYPE_READ_ONLY` opens a cursor, and `COM_STMT_FETCH` gets
as many rows as it asks for (Connector/J: `useCursorFetch=true` with a fetch size). As in MySQL the
query runs to its end at the execute, so the rows are those of that moment. They wait on the
node: up to 64 KiB in memory, more in a file without a name in the data folder.

| What open cursors may take of a node | Above it, the execute is refused, and the connection goes on |
|---|---|
| Memory: together a quarter of the budget for answers (64 MiB with 2 GiB of memory or more) | 1041 |
| Files: together a sixteenth of the files the node may have open (`ulimit -n`), at most 1,024; one connection a quarter of that, at most 64; none while less than a quarter of the node's files is free | 1041 |
| Disk: together a quarter of what is free above the limit for writes (`--min-free-mb`) plus a tenth and 64 MiB, where a backup stops too | 1021 |

A cursor ends with its last row, a new run or the close of its statement, `COM_STMT_RESET`, a reset or the
end of the connection, and when its client says nothing for `wait_timeout` (8 hours; `SET SESSION wait_timeout`). Then
only the cursor ends (1421 at the next fetch); MySQL ends the connection.
A large result without a cursor is sent as it is read and needs no file.

- A query that reads a table asks the Peacekeeper for the last change first, now also without
  parameters, and is refused with 1205 if this node does not get that change.
- If it cannot be worked out (a value that no example fits), but each item has a name, the
  number and the names are right and the types are texts. Only with a `*` as well does nadb say 0. An account without a right
  to the table gets 0 too, and the error at the execute.
- A table that changes after the prepare: the execute sends the columns of now. If their
  number changed, the C library says 2057, also with MySQL.

Test: `node compat/prepare-columns.js NADB MYSQL` asks both servers about 148 statements.

**No ALTER, CREATE, DROP or RENAME while the nodes have different versions**, from a
version without this to one with it. A statement prepared through a node that is not
upgraded yet is still typed by that node's own copy: right after such a change
`v = ?` can find, change or delete other rows. An upgraded node is not affected: an
older Peacekeeper cannot say which entry changed a table last, so it waits for all
that this Peacekeeper has confirmed.

The node of the connection works the types out, once for a statement and again when
tables change (`params.rs`, `typed.rs`); the Peacekeeper runs plain SQL. A
statement without parameters does none of it. A change of a table made through
another node is seen here a moment later: a parameter may have the type from before
until then. `query()` of mysql2 writes values into the text itself, and
`price + '1.5'` is a DOUBLE, in MySQL too.

A parameter is known by where its `?` stands, never by what a text says
(`parser::parse_marked`; part `marks` of `compat` writes such texts). For the same reason
a name in backticks cannot begin with the characters 1 to 3, and that of a table or
database not hold them (1064; MySQL takes them): names of nadb's own have them.
What a select item with a `?` or a user variable is called goes into the text as `AS
'...'` after the value; no comment means anything to nadb but the hints.
A column whose name begins with `@` is still taken for a variable and read as NULL: give
`@x` in a derived table a name (`SELECT q.x FROM (SELECT @x AS x) q`).

Measured beside MySQL 9.7.4 on 31 December 2026 with 397,290 random statements (`compare.js`,
part `params`): 2,642 differ, 2,006 of them only in the type of a column. The list below was
made beside an older MySQL. Not the same:

- `? / 3` shows more true digits (MySQL cuts at the 9th), `ROUND(x, ?)` no zeros at the
  end. `CASE`, `IF`, `NULLIF` with a parameter beside a DECIMAL: the column has the digits of the
  values, or is a text if one is; MySQL says DECIMAL with 30 digits. The values are the same.
- `STRCMP(number, text)` compares with the text's collation, MySQL byte for byte.
- A text that is no date, compared with a DATE after the statement was prepared again,
  is NULL; MySQL compares the texts. `JSON_EXTRACT(x, number)` is 3143, not 3144.
- Once a Date was sent for a parameter beside a number or a text, later texts for
  the same one stay texts; MySQL reads them as dates, NULL if they are none.
- After a change of a table, or a value of another kind, a text for a time is
  typed by what it looks like. MySQL also looks at how it was typed before, so there
  `ADDTIME` and `TIMEDIFF` of a date alone can differ, and in digits.
- A time alone where a date belongs is NULL (`TIMESTAMP(?)` with '10:00:00';
  MySQL: 2010-00-00). `HOUR(?)`, `TIME(?)` and the like read it as MySQL does,
  which sees a date first: `HOUR(?)` with '10:00:00' is 0, with '10:20:30' 10.
- `ADDTIME(?, x)` and `SUBTIME(?, x)` given a date and time add to its time and
  go on past 24:00:00 or below 0, where MySQL starts the day again.
- A Date among numbers in `GREATEST` or `LEAST` is read as a text.
- After a CREATE TEMPORARY TABLE ... SELECT or LIKE, or an ALTER of a temporary
  table, values go into statements over it as they are sent.
- A user variable that holds a whole DOUBLE counts as an integer.
- A Buffer (sent as a BLOB) is a text of the connection, but bytes as the value of a
  variable: `SET @v = ?`, `SELECT ? INTO @v`, also as the first of `COALESCE`. MySQL
  keeps the bytes in `@v := ?` and through `UPPER`, `LEFT` and `NULLIF` too; here
  the variable is a text then.

### Named time zones

`SET time_zone = 'Europe/London'` and names in `CONVERT_TZ` work once the zones
are loaded, one time for the cluster, from any machine that has them:

```
nadb zones [--from DIR]          # this machine's /usr/share/zoneinfo
mysql_tzinfo_to_sql /usr/share/zoneinfo | mysql -h HOST -P PORT -u root mysql
```

Both fill MySQL's five tables `mysql.time_zone*` through the log, so every node
converts by the same rules, whatever its own zoneinfo says; no node reads its own.
Run it again when the rules change: `nadb zones` writes the new rules beside the
old, moves all names over in one statement and then deletes the old. Rows changed
by hand are seen within a second. The tables hold changes until the end of 2037,
as MySQL's (later years stay on the last). Until then a name is 1298 in `SET` and
NULL in `CONVERT_TZ`.

A TIMESTAMP is kept in UTC, so the hour that is twice in autumn keeps its two
moments through `ORDER BY`, keys, `UNIX_TIMESTAMP(ts)` and an UPDATE of other
columns; anything else works on the time as it reads, and a time written is the
first of the two. A time in the hour that is missing in spring is refused (1292;
with IGNORE the moment of the jump, warning 1299). All as in MySQL
(`crates/nadb-sql/src/tz.rs`, `zone.rs`; compared by `compat/parts/zones.js`).

In that hour MySQL finds other rows by a key than without one. nadb has one
answer for a join and for a group, whatever plan it takes (`moments.rs`,
compared by `compat/parts/moments.js`):

- **Two TIMESTAMP columns** that WHERE or ON finds equal (`=`, `<=>`, also of
  TIMESTAMP and TIMESTAMP(3)), and a TIMESTAMP that `IN`, `ANY`, a row or
  `EXISTS` looks for in a subquery, are equal if they are the same moment.
  That is what MySQL finds by a key; without one it also joins 01:30 with the
  01:30 an hour later.
- **All else is what the clock says**, as in MySQL without a key: `<` and `<>`,
  a DATETIME next to a TIMESTAMP, the column of a derived table or view,
  `GROUP BY`, `DISTINCT`, `UNION`, `COUNT(DISTINCT ts)`, `PARTITION BY`,
  `MIN` and `MAX`. (By a key, or when it sorts, MySQL gives two groups that
  both read 01:30.)
- **A time in the statement** or in a parameter, `ts = '2026-10-25 01:30:00'`,
  `IN`, `BETWEEN`, `<=`, is what the clock says too: both moments, by a key and
  without one, so an UPDATE or DELETE changes the same rows whatever the plan.
  (MySQL finds only the first of the two by a key.) A time in the hour that is
  missing in spring is no row's time: `=` finds nothing. (MySQL finds by a key the
  row at the end of the gap.) `ts` written with an offset,
  `'2026-10-25 01:30:00+00:00'`, is turned into the time of the zone first; to find
  one of the two, compare `UNIX_TIMESTAMP(ts)`.

## CHECK constraints

`crates/nadb-sql/src/checks.rs`. A `CHECK` as a line of the table or behind a
column is asked for every row an INSERT (also the prepared rows of a bulk
INSERT), REPLACE, UPDATE, `ON DUPLICATE KEY UPDATE` or INSERT ... SELECT
writes, after generated columns and NOT NULL, in the order of the names: 3819
if it is false, NULL passes, `INSERT IGNORE` leaves the row out. `ALTER TABLE`
has `ADD CHECK`, `DROP CHECK | CONSTRAINT` and `ALTER CHECK | CONSTRAINT name
[NOT] ENFORCED`; the rows there are checked before one takes effect. Names,
and what MySQL refuses (3812 to 3823, 3959), are as in MySQL.
`information_schema.CHECK_CONSTRAINTS` gives the condition as it was written;
MySQL writes it out anew (`` (`a` > 0) ``).

**Tables of an older nadb**, which kept a `CHECK` and did not ask it, open as
before. From then on it holds for every row written. Rows there already are not
looked at until an `ALTER TABLE` rewrites the table, which then fails with
3819; find them with `SELECT ... WHERE NOT (condition)`. A constraint that nadb
would refuse to create today (MySQL would have too) stays off, and
`TABLE_CONSTRAINTS` lists it as not `ENFORCED`.

## Measured compatibility

Drivers and features: the source of 0.1.6 on 1 January 2027 (commit f5d68a65, a build without optimisation) beside MySQL 9.7.4. Both ran on one
machine, nadb as two data nodes and a witness.
How to repeat it: [doc 18](18-repeat-the-tests.md).

**Drivers.** `compat/check.js` does what applications do through two drivers of Node.js, and wants the same result from both servers:

| Group | Passed |
|---|---|
| mysql2 | 37 / 38 |
| Sequelize | 23 / 23 |

The one that fails expects the table of older MySQL versions from a plain `EXPLAIN`; nadb answers with a tree, as MySQL 9.7.4 does.
Sequelize's own tests, 1,812 of them, are on [their page](sequelize-v6-integration.md).

**Features.** The same program goes through `compat/features.js`, a few statements for each feature:

| Features | Same answer | Different | Refused |
|---|---:|---:|---:|
| Queries | 31 | 0 | 4 |
| Joins | 15 | 0 | 0 |
| Subqueries and sets | 19 | 0 | 0 |
| Window functions | 19 | 0 | 0 |
| JSON | 33 | 0 | 4 |
| Numbers | 61 | 0 | 0 |
| Text | 73 | 0 | 7 |
| Dates and times | 69 | 0 | 1 |
| Writes | 35 | 1 | 3 |
| Transactions and locks | 13 | 1 | 0 |
| Schema | 54 | 4 | 21 |
| Session and information | 95 | 6 | 31 |
| Comparing and deciding | 42 | 0 | 0 |
| Aggregates | 19 | 0 | 0 |
| Information and others | 43 | 0 | 5 |
| Types | 40 | 0 | 0 |
| Partitions | 0 | 0 | 5 |
| Programs in the server | 3 | 0 | 5 |
| **All 785** | 664 | 12 | 88 |

The other 21: 3 the list marks `never` (spatial types, which come only when somebody asks for them; XA; being a replication source), 14 are not asked (most of them accounts), and 4 this MySQL refuses itself.

Of the 5 refused "programs in the server" two were real: stored functions (they run since 0.1.8), and `SIGNAL` outside a procedure. The other three (loops, cursors, handlers) are a
fault of the list: it makes the same procedure twice. They run; [compat/procedures.js](../compat/procedures.js) compares them.

The 12 that differ:

- `LOCK TABLES` is taken and holds nothing back. Use `SELECT ... FOR UPDATE` or `GET_LOCK`. A node can [refuse it](12-check.md#refuse-it-when-it-is-sent), and the engines and answers below.
- Every `ENGINE` is taken and is nadb's own: a MEMORY table is kept, and a BLACKHOLE table holds its rows (3 lines of the list).
- `LOAD DATA LOCAL`: both end with the same error of the driver; only its text differs. [Random files](../compat/load-data-random.js) compare the loading itself.
- `SHOW INDEX` and `SHOW KEYS` have no `Cardinality`, `SHOW OPEN TABLES` is empty, `SHOW FUNCTION STATUS` lacks the
  column `Language`, and `information_schema.PARTITIONS` has other columns.
- A named `CHECK` is shown as it was written, and `OPTIMIZE TABLE` words its note differently.

The list has a line for every function, statement, type and clause of MySQL that we know of, or a reason why not (`check.js --coverage` goes through the
topics of MySQL's own help and names those without a line). Each line weighs the same, common or rare, so 664 of 785 is no measure of how many applications run:
for that ask `nadb check` about your own dump and code ([doc 12](12-check.md)).

**Random statements.** `compat/compare.js` asks both servers the same random and fixed statements: joins, nesting, numbers, dates, JSON, windows, `UNION`,
views, `GROUP BY`, writes, row locks. Main of 31 December 2026, 366,379 statements (seed 1, 220 seconds):

| | Statements |
|---|---:|
| Answered differently, by one of 36 faults listed in `compat/known.js` | 2,292 |
| Answered differently, not looked at yet | 803 |
| Answered differently, and either answer is allowed | 714 |

Of 644 such differences from the parts that had any, two in three are changes of MySQL itself since 8.0
([sorted](known-faults.md#other-differences)).

## CHAR rows of an older version

Versions before CHAR(n) dropped its trailing spaces stored `'a '` as it was
written, in the row and in its keys. Such a row stays as it is: it is read
and compared as `'a '`, so in a `_0900_` collation `c = 'a'` does not find it
and a unique key takes an `'a'` beside it. nadb tells of them: when a node
first becomes the Peacekeeper with this version it looks through the tables with CHAR,
ENUM or SET columns, beside its other work, and logs each table that has some;
`CHECK TABLE t` warns of them at any time. (Ask it too after
restoring a backup that an older version made: once a node has found none, it does
not look again.) To mend a table:

- `ALTER TABLE t FORCE` writes all its rows and keys again (any ALTER that
  changes a column or key does too). Where two rows become equal in a
  unique key it is refused, 1062, with the table unchanged: change one first.
- An UPDATE that sets the column mends that row.
- Tables tied by a foreign key on such a column: with `SET foreign_key_checks = 0`,
  each in turn.

## Values of expressions of an older version

A generated column, a key on an expression (`KEY ((LOWER(v)))`) and a CHECK are
worked out once, when a row is written. Where a later version of nadb gives such
an expression another value, as MySQL's, the rows written before keep the old
one. A key would then miss them, a UNIQUE one lets a duplicate in, and a row may
stand there that its CHECK refuses.

nadb finds such tables by itself. Each version has a number for what its
expressions give. A Peacekeeper that cannot tell that all rows were written under
its own number reads through every table with such values, works them out again
and compares. It does so beside the other work, one table at a time, with at most
a quarter of one core and without holding any lock. The log names each table with
the number of rows and what to do; `CHECK TABLE t` says the same at any time:

- `ALTER TABLE t FORCE` works all values out again. Do it with the `sql_mode` the
  rows were written with: a strict one can refuse what was stored without it.
- **A UNIQUE or PRIMARY KEY over such a column may hold duplicates.** FORCE is refused
  (1062) while it does; the message has the query that finds them.
- A row that its CHECK refuses now: FORCE is refused, 3819, and so is an UPDATE of
  that row. The message has the query for these too. Change or delete them first.

nadb changes no row by itself.

Until a table was read through and found clean, no condition is answered from its
keys on expressions: `WHERE LOWER(v) = 'a'` works the expression out for each row.
It is right, and slower; `EXPLAIN` shows no key. That holds on every data node, and
again after an older version led in between, after a restore, and whenever a
node cannot tell. It does **not** hold for a generated column named by a statement
(`WHERE g = 229`, `SELECT g`): that shows what is stored until FORCE.

- A mended table is clean at once after FORCE; after an UPDATE or DELETE of the
  rows in question when nadb looks again, ten minutes later or more.
- Conditions on temporary tables are never answered from a key on an expression.
- Which `sql_mode` and `time_zone` a row was written with is not kept. A value that
  the expression gives with or without STRICT, or for a TIMESTAMP column in any
  time zone (steps of 15 minutes), counts as right.
- Versions before this one have no such number and do not look, nor do they say it
  in `CHECK TABLE`.

## Collations

Texts compare, sort, group and are unique as in MySQL, for every character,
under these collations:

| Collation | Spaces at the end |
|---|---|
| `utf8mb4_0900_ai_ci` (the default), `_0900_as_ci`, `_0900_as_cs`, `_0900_bin` | count (NO PAD) |
| `utf8mb4_unicode_ci`, `_unicode_520_ci`, `_general_ci`, `_bin`, and the same of utf8mb3 (`utf8_...` too) | do not (PAD SPACE) |
| `ascii_general_ci`, `ascii_bin`, `latin1_swedish_ci`, `latin1_bin` | do not |

**Any other one is refused**, 1235, with the one to use instead: the collations
of a language (`utf8mb4_de_pb_0900_ai_ci`, `utf8mb4_swedish_ci`, ...) and the
other latin1 ones would be ordered wrongly. `nadb check` finds them in a dump.

- **Which collation decides** where several meet is MySQL's rule: COLLATE
  before a column, a column before a constant, a `_bin` one before another of
  its set, a Unicode text before one of latin1 or ascii. Where MySQL
  finds none it is 1267 (two texts), 1270 (three) or 1271, in its words.
- **The connection's collation** is that of the statement's own texts: from the
  client's handshake, `SET NAMES cs [COLLATE c]`, `SET CHARACTER SET`,
  `collation_connection`. Generated columns, CHECK and DEFAULT always use
  `utf8mb4_0900_ai_ci`, whoever writes.
- **Keys** hold a text in a form of its own (`crates/nadb-sql/src/collate.rs`):
  as long as the text for plain ASCII, one byte more under PAD SPACE, longer
  with accents, or with capitals under `_as_cs`. The order has a version for the
  whole cluster: see doc 11 section 7 before changing to another nadb.

Other than MySQL:

- After an INSERT that failed the AUTO_INCREMENT counter is where it was;
  MySQL's has moved on and leaves a gap (`compat/receipts/steps.md#counter-after-failure`).
- `(d, id) IN ((..), (..))` with a text that is no date is 1525; MySQL finds
  nothing for it. In a longer list or a range there is no warning 1292 of it.
- A user variable holding a number has no strength beside texts: `u =
  CONCAT(@n)` is answered where MySQL says 1267. `d > @v` (all but `=`) with a
  text that is no date is 1525 (MySQL compares it as it would a column's text).
- A view keeps for each column in it the table that had it at CREATE VIEW, as MySQL. When
  the table or the column is gone, everything that uses the view is refused with 1356,
  SHOW COLUMNS and DESCRIBE too, and information_schema.COLUMNS has no row for it. (MySQL
  has 1054 where the column stands in the view's own ON.) A view made by a version before
  this does not know its columns' tables: a name in a subquery in it is still looked up at
  each use, so after a column is added, renamed or dropped make such a view again.
  A name that is a column and also what an item is called is settled then too, as in
  MySQL: in `GROUP BY` it is the column; in `ORDER BY` the item if the name stands alone,
  else the column; in `HAVING` the item, but inside an aggregate the column.
- The `ORDER BY` of a view is that of the answer when the statement reads this view alone
  and has no `ORDER BY`, `GROUP BY`, `HAVING`, `DISTINCT` or aggregate of its own.
- A `WITH` before a statement does not see that statement's tables; one in a subquery sees
  the rows around that subquery, wherever in it its name is read.
- A view's own constants take the collation of the connection that reads it
  (MySQL: of the one that made it).
- What a column of a derived table, or a function nadb does not know the collation
  of, meets is not refused with 1267; the column's collation decides.
- A number with COLLATE stays a number.
- **A key on the first characters** (`KEY (t(2))`) misses a text with a character
  without weight (a zero-width joiner, a control character) among them: `t = 'ab'` does not find
  'a', joiner, 'b', though they are equal. MySQL does the same when it uses the
  key, and finds the row when it reads the table. A key on the whole column finds
  it in both.
- MySQL itself misses rows by a key where a text ends in a tab or a space
  (`LIKE 'x%'`, a range), and counts texts that are equal apart in the temporary table of a
  UNION or GROUP BY if they hold characters without weight. nadb gives what
  MySQL gives without the key or the table.

## Known gaps (open)

- CHAR: a foreign key between a CHAR and a VARCHAR
  compares the two values; MySQL finds no parent for some that are equal, and
  finds one for `'b'` in `'b '`.
- YEAR: a user variable, a subquery or a date beside a YEAR column: `y = @v`
  is read as a constant (MySQL: as it is), `y = (SELECT 5)` is not (MySQL: as
  2005). A date stored into a YEAR is refused (1235) in strict mode.
- `CHARSET`, `COLLATION` and `COERCIBILITY` of what nadb can't place (a few
  functions, a variable that holds a
  number) are 1235. `DEFAULT(column)` of a column of a view or derived table, in a
  window query or of a query around is 1235 too.
- **Accepted, but not done** (no error, so easy to miss; found by the feature
  list): `SET` of anything but the settings above.
- Named time zones, in the hour that is twice: MySQL's own answer depends on
  whether it reads by an index (then a time is the first moment that reads so)
  or not (then both). nadb has one answer, by an index too: see "Named time zones".
  A parameter with an offset of its own (`+00:00`) keeps its moment (MySQL: only a
  literal). `=` a time that is missing finds nothing (MySQL by an index: the moment of the
  jump). Zones that count leap seconds (`right/...`) are refused.
- In `ON DUPLICATE KEY UPDATE`, refused (1235): a column of the tables of a
  `SELECT DISTINCT` (put it in a derived table), a subquery that reads the table
  inserted into, `VALUES()` inside a subquery (name the row: `VALUES (...) AS new`),
  a subquery when the INSERT goes through a view.
- `ALTER TABLE ... ADD UNIQUE` may name another of two texts that are equal in the
  collation ('a' for 'A') than MySQL does. A duplicate entry longer than 64
  bytes is cut before a character, not in it. After an ALTER adds a unique key, a row
  that is there twice by several keys is told by the key that MySQL
  names once the table is built anew.
- Digits after the 30th decimal of a literal are rounded away where MySQL shows
  them, and one of more than 81 digits becomes 65 nines without MySQL's warning.
  A `CAST` to a DECIMAL that cannot be is refused by the same numbers (1425 to
  1427), not for a NULL. Decimals past an i128 (39 digits)
  are kept in a form of their own in rows and indexes; all others, and columns
  of any width that hold only such, stay as earlier versions wrote them. A node
  of an earlier version cannot read a row with a longer one: upgrade every node
  before you store them. `SQL_CALC_FOUND_ROWS` belongs to
  the statement's first SELECT; MySQL also takes it in brackets before a UNION and
  in INSERT ... SELECT, nadb says 1234. It reads the whole answer.
- Found by the random comparison, each an open entry in `compat/known.js`:
  - Types: a computed column without values is typed as text; a subquery that
    gives a `SUM` or `AVG` too; computed `UNSIGNED` columns are typed signed; a
    `UNION` of a `TIME` and a date gives the time as it is (MySQL puts today's
    date before it).
  - Numbers: the last digits of `SUM` and `AVG` of a division; in a text
    (`CONCAT`), a `DOUBLE` of minus zero is 0, and a negative one keeps its 17th
    digit.
  - Dates: fractions of a second of dates made from texts; a strict `UPDATE` or
    `DELETE` with `tm IN (s, '10:0')` where `s` holds no time is done, MySQL
    refuses it with 1292.
- Functions that are not there say so (1235): `WEIGHT_STRING`, `EXTRACTVALUE`, `UPDATEXML`,
  `JSON_SCHEMA_VALID` and its report, `LOAD_FILE`, `ICU_VERSION`,
  `STATEMENT_DIGEST` and `_TEXT`,
  `ROLES_GRAPHML`, `PS_THREAD_ID`, `PS_CURRENT_THREAD_ID`, everything about GTIDs and replication, everything
  spatial. So are `BIT_AND`, `BIT_OR` and `BIT_XOR` of a binary string that is
  worked out by a function such as `UNHEX` (a column of one is fine; `CONCAT` of one
  is wrongly answered as a number) or as window functions. A name
  MySQL does not know either is 1305.
- `ANY_VALUE` in the total row of a `WITH ROLLUP` is of the first row (MySQL: the
  last). `BIT_COUNT(-1e30)` is cut to 64 bits (MySQL: 1690).
  `JSON_STORAGE_SIZE` counts a decimal as a double.
- A user variable or a parameter in `ORDER BY` or `GROUP BY` is a constant, as
  in MySQL; only a number written there is the position of a column. A `SET`
  of several variables reads the values from before it, and sets none if one
  fails.
- `ENUM` and `SET` are numbers next to a number, in arithmetic and in `ORDER
  BY` (the member's place; a bit for each member of a `SET`) and texts
  otherwise. MySQL gives `MIN`/`MAX` of an indexed `ENUM` by place, nadb always
  by text.
  A `SET` has at most 64 members (1097).
- Joins without an index build a table of the joined rows in memory and look
  the keys up there (so do joins over most of a long table, doc 08). Compared with MySQL over
  every pair of column types, those that differ compare whole numbers above 2^53
  with a `DOUBLE`, or a `_bin` with a `_0900_` column where only trailing spaces
  differ.
- Grants: `EVENT`, `PROCESS`, `SHOW VIEW` and the other rights that are not under [Grants](#grants) are refused (1064), and so is
  `GRANT ... ON PROCEDURE`; `CREATE` stands for `CREATE VIEW`. `RENAME USER` is refused (1235). The internal client port takes the cluster key
  instead of a login; the HTTP API takes these accounts (doc 06 §6).
- `REQUIRE SSL` on an account is refused (1235). `@@have_ssl`, `@@ssl_cert`,
  `@@require_secure_transport` and the like say what the node has, and `SHOW
  STATUS LIKE 'Ssl_cipher'` what the connection has (`SHOW STATUS` holds
  `Ssl_cipher` and `Ssl_version`, nothing else).
- `ALTER TABLE` forms not run yet (read as unsupported, 1235): adding
  an AUTO_INCREMENT column to a table with rows.
- `ALTER TABLE ... DISABLE|ENABLE KEYS` (in mysqldump files) is accepted and
  does nothing.
- JSON columns are checked (3140; 3157 past 100 levels) and kept in MySQL's
  form: names sorted by length and then bytes, the last of a repeated name,
  `", "` and `": "`. 
- `UPDATE a JOIN b ... SET a.x = b.y` and `DELETE a, b FROM a JOIN b ...` (also
  `UPDATE a, b`, `DELETE FROM a USING ...`, LEFT JOIN, derived tables): each row
  is written once, from the first combination it is in. Changing the
  primary key of a table updated under two names is refused (1706), as in MySQL. Different from MySQL: a
  table that is written may also be read in a subquery (MySQL: 1093), and the
  rows of a child table go before their parents'. A column set without its table
  in a join needs UPDATE on every joined table. While an UPDATE or DELETE looks
  for its rows, reads go on; writes wait.
- A statement whose client is gone is stopped within about a second, also a long
  UPDATE, DELETE or INSERT ... SELECT, and nothing of it is kept (MySQL goes on
  with it). COMMIT, ALTER TABLE and other DDL go on.
- JSON functions follow MySQL: `->`, `->>`, `JSON_EXTRACT` with every path
  form (`[last]`, `[1 to 3]`, `*`, `**`), `_SET`, `_INSERT`, `_REPLACE`,
  `_REMOVE`, `_ARRAY_APPEND`, `_ARRAY_INSERT`, `_CONTAINS`, `_CONTAINS_PATH`,
  `_OVERLAPS`, `MEMBER OF`, `_SEARCH`, `_LENGTH`, `_KEYS`, `_DEPTH`, `_TYPE`,
  `_VALID`, `_OBJECT`, `_ARRAY`, `_MERGE_PATCH`, `_MERGE_PRESERVE`, `_QUOTE`,
  `_UNQUOTE`, `_PRETTY`, `_STORAGE_SIZE`,
  `_STORAGE_FREE` (always 0), `_VALUE` (with `RETURNING`, and `NULL`, `ERROR` or
  `DEFAULT ... ON EMPTY` and `ON ERROR`), `_ARRAYAGG`,
  `_OBJECTAGG`. JSON compares by JSON's types: `j->'$.a' = '1'` is false for
  the number 1; texts from JSON are case-sensitive.
  Different from MySQL: JSON next to a DATE or DATETIME column compares as
  text (MySQL: never equal); `JSON_TYPE` says DOUBLE for a DECIMAL; binary data is
  refused; indexes on array members (`MULTI-VALUED`) are missing.
- `IF()` over a DATE and a text gives the text, but MySQL remembers which it
  was: `HOUR(IF(x, d, 'text'))` and `UNIX_TIMESTAMP(IF(...))` can differ where
  the text is no date.
- `ANY` and `ALL` of a window function (`ROW_NUMBER() OVER () > ALL (...)`)
  and a function that gives another value each time, such as `RAND()`, in a
  comparison of rows are refused (1235).
- `VALUES ... INTO @a` is refused. So is `SIGNAL` as a statement by itself (1235): it runs in triggers and procedures.
- A variable read in arithmetic keeps its own digits (`@n + 1` is `4.00`;
  MySQL pads to 30), and one set to a NULL of a number is a text.
- Whole features that are missing, and what comes when: [roadmap](ROADMAP.md#next), and M5 there.
- A plain SELECT of one table (no grouping, DISTINCT, join, subquery, view, window
  or lock; ORDER BY only if a key has that order) is sent as it is read
  ([doc 17](17-streaming-select.md)). Every other result is built in memory
  (refused past 5 M rows) and travels as JSON between the Peacekeeper and the
  protocol thread.

## Statements by name, and SHOW with a filter

`PREPARE name FROM 'text' | @v`, `EXECUTE name [USING @a, ...]` and
`DEALLOCATE | DROP PREPARE name` are kept per connection (`named_stmt` in
`mysql.rs`) and count towards the same limits as a driver's prepared
statements. The text is read at PREPARE (`Conn::prepare`, the same for a driver's) and runs as
if it had been sent, with every check. PREPARE inside PREPARE: 1295.
What MySQL prepares in neither way is refused for a driver as well (1295 at the
prepare): `USE`, `BEGIN`, `START TRANSACTION`, savepoints, `LOCK` and `UNLOCK TABLES`,
`ALTER VIEW`, `CREATE ROLE`, `CHECK TABLE`, `LOAD DATA`, `SHOW WARNINGS` and more; the
whole list is asked on both by `compat/parts/unprepared.js`. A program
sends them as plain text, as to MySQL.

`SET @v = (SELECT ...)` reads its tables as any SELECT, with the account's
grants. `CREATE [UNIQUE] INDEX` and `DROP INDEX` run as the ALTER TABLE they
are, and need the INDEX privilege.

`LIKE` and `WHERE` apply to every SHOW (`Show::Only`): LIKE to the first
column, WHERE to the columns of the answer; an unknown one is 1054.
