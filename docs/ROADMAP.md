# Roadmap

The one place that says what is done and what comes next. The numbered docs
hold the design; when a doc and this page disagree about status, this page is
right. Update the row in the same commit as the work.

Status: ✅ done · 🔨 in progress · ◐ partly done · ⬜ to do · ⏸ parked. Done means in `main`; the newest release is 0.1.4; what it repairs is listed in
[known faults](known-faults.md#fixed-in-015). Last reviewed 2027-01-01; numbers against MySQL: [STATUS](STATUS.md).

## Where it stands

nadb runs a real application's schema and data, answers through the normal
MySQL drivers, and keeps running when a node dies. It is not ready for live
data: MySQL is not complete (M), and power loss
and node replacement are unproven (R).

**Next goal:** two services of the reference application run on nadb in a
development environment for a week without trouble (S1).

**Order** (28 December 2026; which version gets what: [Next](#next)): most of MySQL, not all of it, then what only
nadb has. M5's "now" list and A side by side → the checker (M6) → R → S → H.
Ten advisers with different backgrounds and an independent tester all advised
against completing the manual: what real programs use comes first, and the
rest waits until a real database needs it.
S can start in a development
environment before H is complete. Speed (P) is good enough for S and goes on beside the rest.

## Next

Decided on 31 December 2026 and 1 January 2027. 0.1.4 and 0.1.5 hold repairs only.

| Version | What | Rows |
|---|---|---|
| 0.1.5 | Repairs only: the block cache, which key is read, rows with long values ([list](known-faults.md#fixed-in-015)) | |
| 0.1.6 | Triggers | M5.4 |
| | Databases created, dropped and switched between as in MySQL, also empty ones | M3.5 |
| | The greeting and SQL report `9.7.4-nadb`, matching the [MySQL target](../compat/mysql-versions.json) | |
| | Web console: versions, a “Check for updates” button, progress after an upgrade, every warning of `nadb status`, a checklist before an upgrade, SQL that only reads, a second factor at the login, and after that the upgrade from the page | B8 |
| | [Full-text search](19-fulltext.md) · Boolean WHERE on one TEXT column, with joined searches and rolling upgrade checks. | M5.5 |
| | What still holds others up: an `ALTER` that adds a CHECK reads its table on the main loop (an `UPDATE` or `DELETE` of very many rows [no longer does its work there](02-write-path.md#a-statement-that-changes-very-many-rows)). The memory that very long texts put together take | P10, P12 |
| | The main loop in parts that can be read alone | R13 |
| | [Stored procedures](20-procedures.md) | M5.4 |
| | Known faults: a column of one type into one of another, digits of `FLOAT`, what a prepared statement stores, listeners that begin again, a node without room for its copy ([list](known-faults.md#fixed-since-015-not-released-yet)) | R1, M5.5 |
| | [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile) from a MySQL client in one transaction, cancellable with KILL QUERY and enabled per node at startup or with SET GLOBAL | M5.5 |
| After it | Stored functions, events | M5.4 |
| When a real program needs it | Server-side `LOAD DATA INFILE`, `JSON_TABLE` | M5.5 |
| When somebody asks for it | Partitions, spatial types | M5.3, M5.5 |
| Beside these, in no fixed version | Reads on every node (doc 02); the tests of Prisma, Django, Laravel and Hibernate | M6.3 |

## Built

| Id | What | Doc |
|---|---|---|
| ✅ B1 | Replication: elections with pre-vote, witness voters, three durability levels, log compaction, snapshot transfer. The simulator and core tests check planted faults, including stale recovery replies, forgotten log positions, silent peers and votes after a crash | 02 |
| ✅ B2 | Storage engine: levels, compression, bloom filters, block cache, history reads | 07 |
| ✅ B3 | Restore of a mysqldump with row counts and content checksums | 08 |
| ✅ B4 | SQL: joins (also in brackets), subqueries, derived tables, UNION, grouping, foreign keys, collations, dates | 08, 10 |
| ✅ B4a | Texts are stored in MySQL's order and with its equality for every accepted collation, so ORDER BY, ranges, LIKE 'x%', UNIQUE and joins on texts use the index; the order has a number, and data of another number is refused | 08 |
| ✅ B4b | Writes without STRICT, as in MySQL (a dump turns it off) | 10 |
| ✅ B4c | Restarts: a witness and a cleanly stopped node vote at once; a crashed data node waits only for one that may know more. Late replies from earlier rounds cannot lower the log position required for a vote. Before opening the files, `serve` allows up to 10 s for a killed process to release the directory lock (`scripts/lock-wait-test.py`) | 02 |
| ✅ B5 | MySQL protocol, prepared statements, transactions (MySQL's REPEATABLE READ unless one asks for another level; SERIALIZABLE checks all that was read), `ALTER TABLE` (main forms) | 10 |
| ✅ B6 | Accounts, password login and table grants on the MySQL port | 06, 10 |
| ✅ B7 | Scans, filters and grouping on several threads within a CPU budget; memory budgets; a node outlives a shortage of threads | 08 |
| ✅ B8 | Web console with the warnings of `nadb status`, versions per node, a “Check for updates” button, read-only upgrade checklist, progress after an upgrade and read-only SQL, `nadb top`, driver check (`compat/check.js`) | 10 |
| ✅ B9 | Rows without their long values beside a table file, so a SELECT that does not want a long column does not read it. Not for transactions, `UPDATE`, `DELETE`, row policies and SELECTs with a subquery | 07 |

## M — Finish MySQL

Measured on 2026-12-27 by running each feature on nadb and on MySQL 8.0, and
by counting what the reference application's code uses.

**M1. Answers that differ without an error** (first, because nobody notices)

| Id | What |
|---|---|
| ✅ M1.1 | `HAVING` without `GROUP BY` is ignored |
| ✅ M1.2 | `TIME` columns are compared and sorted as text (`'9:30'`, negative, 100 hours and more) |
| ✅ M1.3 | `expr COLLATE name` is ignored in a query |
| ✅ M1.4 | Number types: `AVG`, `ROUND`, and `/` give a float where MySQL gives a DECIMAL (`5` for `5.0000`); result columns of `SUM`, `MIN`, `MAX` lack their type |
| ✅ M1.5 | `CAST(... AS DATE / DATETIME / JSON)` gives the text back |
| ✅ M1.6 | User variables read as NULL |

**M2. Missing, and used by the application's code**

| Id | What |
|---|---|
| ✅ M2.1 | JSON: `->`, `->>`, `JSON_EXTRACT`, `JSON_UNQUOTE`, `JSON_SET`, `JSON_CONTAINS`, `JSON_LENGTH`, `JSON_OBJECT`, `JSON_ARRAY`, `JSON_ARRAYAGG` (the most used gap) |
| ✅ M2.2 | `UPDATE ... JOIN`, `DELETE ... JOIN` |
| ✅ M2.3 | Window functions: ranking, `LAG`/`LEAD`, `FIRST`/`LAST`/`NTH_VALUE`, aggregates, named windows, `ROWS` and `RANGE` frames; about 19,000 random queries answered as MySQL. Not the DISTINCT, `GROUPS` or `GROUP_CONCAT` forms (nor MySQL). Still open: a case-insensitive column compared with a subquery on a `_bin` column compares case-insensitively |
| ✅ M2.4 | `GET_LOCK`, `RELEASE_LOCK`, `RELEASE_ALL_LOCKS`, `IS_FREE_LOCK`, `IS_USED_LOCK`, `DO`: 30 steps with three connections answered as MySQL | 10 |
| ✅ M2.5 | Views: `CREATE [OR REPLACE]`, `ALTER`, `DROP`, `SHOW CREATE VIEW`, `information_schema.VIEWS`, dumps with views; read with the definer's rights or the caller's. A view that only picks rows and columns uses its table's indexes. Written through as MySQL (M5.3): one table, or an UPDATE of one table of a join, `WITH [LOCAL \| CASCADED] CHECK OPTION`, the definer's right to write (docs/10) |
| ✅ M2.6 | `SELECT ... FOR UPDATE` / `FOR SHARE` / `NOWAIT`: rows are locked, others wait (50 s), deadlocks get 1213; 112 steps with four connections answered as MySQL. `SKIP LOCKED`, `NOWAIT` and `OF table` at every isolation level. Locks cover the index ranges read, sometimes more of a range than InnoDB's |

**M3. Missing, and commonly needed**

| Id | What |
|---|---|
| ✅ M3.1 | `INSERT ... SELECT` (on a write thread, SELECT checked on every table it reads), `CREATE TABLE ... [IGNORE \| REPLACE] [AS] SELECT` (one batch; computed columns get wide types), `INSERT ... AS new [(cols)] ON DUPLICATE KEY` |
| ✅ M3.2 | `WITH [RECURSIVE] name [(columns)] AS (query), ...` before a SELECT, in subqueries, derived tables, views and `INSERT ... WITH ... SELECT`: each name is its query as a derived table (shadowing a table of that name). RECURSIVE: the first members give the first rows, the ones that read the name run again on the last round's rows until none come; UNION DISTINCT stops on cycles, 1000 rounds at most (3636) unless `cte_max_recursion_depth` says otherwise; also before UPDATE and DELETE. Not yet: ORDER BY / LIMIT / GROUP BY / DISTINCT inside the recursive part, MySQL's 3577 checks on where the recursive name may stand |
| ✅ M3.3 | `RIGHT [OUTER] JOIN ... ON` (run as a LEFT JOIN turned round, `*` in written order); `[NOT] REGEXP`, `RLIKE`, `REGEXP_LIKE` / `_INSTR` / `_SUBSTR` / `_REPLACE` (on the `regex` crate: ICU back-references and look-around are refused with 3685, case follows the collation and the match_type); `EXCEPT` / `INTERSECT` [ALL \| DISTINCT] (INTERSECT binds tighter, as MySQL 8.0.31); `GROUP BY ... WITH ROLLUP` (groups sorted by their keys, each followed by its subtotal, the grand total last; HAVING and ORDER BY see all of them; not with DISTINCT or window functions yet) |
| ✅ M3.4 | Functions: `MOD`, `POW`/`POWER`, `SQRT`, `SIGN`, `TRUNCATE`, `RAND()`, `FIELD`, `ELT`, `FIND_IN_SET`, `SUBSTRING_INDEX`, `FORMAT` (en_US), `MD5`, `SHA1`, `SHA2`, `TO_BASE64`/`FROM_BASE64`, `CONV`/`BIN`/`OCT`, `EXP`/`LN`/`LOG*`/`PI`; aggregates `STD`/`STDDEV`/`VARIANCE` + `_POP`/`_SAMP` (merged across threads) |
| ✅ M3.5 | Schema: `TRUNCATE` (the counter restarts at 1, as MySQL, whatever `AUTO_INCREMENT=`; 1701 for a foreign-key parent), `RENAME TABLE` (several pairs, all or none; foreign keys follow, also across databases) and `ALTER TABLE ... RENAME`, [CREATE, ALTER and DROP DATABASE / SCHEMA](10-mysql-protocol.md#databases) (empty names, defaults for new tables, grants and login checks), `ALTER [COLUMN] ... SET DEFAULT` / `DROP DEFAULT` (definition only, no rows rewritten; 1067 for a value the column cannot hold). The rows of a dropped or truncated table are cleared afterwards, in pieces, so its size does not matter |
| ⬜ M3.7 | Done: `INSERT INTO t VALUES ()` / `() VALUES ()` (and 1364 for a required column left out), the `BINARY x` operator, CREATE TABLE refusing a DEFAULT the column cannot hold (1067), the index MySQL adds for a foreign key none serves (named after the constraint, else the column; replaced by a fitting index added later; DROP INDEX refused with 1553; tables made before it keep none until a key is added). An `ALTER` of a table too big for one entry is copied in chunks (rows and about 1 MiB) into a new id, checked against the foreign keys both ways, and swapped in by its last entry; meanwhile the table takes no write and no other DDL (1205), reads see the old table, and a failure leaves the old table as it was; the copy goes on after its client has gone or the Peacekeeper changes (nadb-sql `alter::step`). The server runs those steps beside other writes and holds the table's writes back as a lock wait; checked with the Peacekeeper killed during each of three ALTERs. To do: a computed text column of a recursive WITH query has the width of its first members when they are constants, CASTs and text functions over them (CONCAT, CONCAT_WS, REPEAT, LPAD, LEFT, UPPER, COALESCE...), and longer rows are refused (1406) as in MySQL; one built from a table's column has none yet; REGEXP possessive quantifiers (`a++`) are refused, not run |
| ✅ M3.6 | `EXPLAIN` (TREE by default on the MySQL port, JSON or TRADITIONAL on request, no invented costs, no `ANALYZE` or `FOR CONNECTION`), `SHOW TABLE STATUS`, `SHOW [FULL] PROCESSLIST` and `information_schema.PROCESSLIST` (each node's own connections): doc 10 |
| ✅ M3.8 | No silent yes: what is accepted is done, or refused. Done: `CHECK` constraints (enforced on every write, also behind a column, `ALTER ... CHECK`, 3819; doc 10); `READ ONLY` transactions (1792); `sql_mode` (honoured or refused); `time_zone` (offsets); numbers of more than 38 digits were refused (now M5.6); `SQL_CALC_FOUND_ROWS`; row counts of REPLACE and DROP TABLE; one result type for `IFNULL`, `COALESCE`, `IF`, `CASE` and each `UNION` column, including text comparisons in writes. `NULLIF` compares dates and times by value. Kept parameters beside a `YEAR` take account of earlier values (doc 10); `ROUND`'s digits; a `DATE` next to mixed values and in number lists, including `BETWEEN` with a text column and a kept parameter (doc 10); JSON as a condition; `JSON_VALUE` that does not fit; `PI()`; `DATE '...'`, `TIME '...'`, `TIMESTAMP '...'` in every expression |

**M4. Prove it**

| Id | What |
|---|---|
| ✅ M4.1 | `node compat/compare.js NADB MYSQL`: random and fixed comparisons (joins, nesting, numbers, dates, JSON, windows, `UNION`, views, grouping, writes, row locks), about six minutes; differences are new, open (a cause named in `known.js`, see doc 10) or accepted. It is no gate and does not end green today: [compat](../compat/README.md#comparejs) |
| ✅ M4.2 | `compat/check.js` also measures 785 features next to MySQL. 0.1.3 beside MySQL 9.7.4 on 31 December 2026: 642 the same, 16 different, 103 refused, 3 never, 21 that are not or cannot be asked |
| ✅ M4.3 | The application's migrations run from an empty database: seven services, about 1,080 statements, the same 161 tables with the same row counts as on MySQL 8.0; a second run changes nothing. It needed `SHOW COLUMNS`/`SHOW INDEX` to apply `LIKE` and `WHERE` (they were ignored, so migrations skipped their changes), `CREATE INDEX`, `DROP INDEX`, `PREPARE`/`EXECUTE`, `SET @v = (SELECT ...)`, `CHAR(n) BINARY` |
| ✅ M4.4 | A schema describes itself as on MySQL: the 161 tables of M4.3 give the same `information_schema` columns, indexes and keys, 0 of 3,307 rows different; `SHOW CREATE TABLE` in MySQL's words, or as it was written where that would not make the same table |
| ✅ M4.6 | `sqllogictest`, the public SQL suite of the SQLite project (5.7 million queries), is the SQL test that fails a build: `scripts/public-suite.sh`, all of it in the GitHub check. It found `NOT BETWEEN` with a NULL end and `SUM(ALL x)`, both repaired. The made-up queries below only count (doc 00) |
| ✅ M4.5 | `scripts/not-worse.sh` compares two programs against MySQL in a fresh directory. It checks every case with MySQL, keeps each parameter history together and prints both versions’ totals by form and DELETE outcome. An incomplete run exits 2. A new refusal or too few deletions where the old program agreed fails the check unless explicitly listed and enabled (doc 13) |

**M5. What programs use of the rest of MySQL**

| When | What |
|---|---|
| Now | ✅ warnings, `SKIP LOCKED`, `KILL`, named time zones, `ANALYZE`/`OPTIMIZE`/`CHECK TABLE`, `CHECKSUM TABLE` (nadb row hashes), decimals of 39 to 65 digits |
| When a real database needs it, in the order the checker finds | Following a running MySQL (S3); `EXPLAIN ANALYZE` |
| [Next](#next) | Triggers, procedures, functions, events, full-text search, server-side `LOAD DATA INFILE`, `JSON_TABLE`, partitions, spatial types |
| Never | XA (transactions over several databases), standing in as a MySQL replication source |

`compat/check.js` on 785 features: 642 the same, 16 different, 103 refused (M4.2).
What is missing is here or under Known gaps in docs/10; the list itself grows with what it misses (M5.9).

| Id | What |
|---|---|
| ✅ M5.1 | Functions: `BIT_AND`/`BIT_OR`/`BIT_XOR`, `ANY_VALUE`, trigonometry, `BIT_COUNT`, `RAND(seed)`, `ORD`, `CHAR(... USING ...)`, `AES_ENCRYPT`/`AES_DECRYPT`, `UUID_TO_BIN`/`BIN_TO_UUID`/`IS_UUID`, `INET_ATON` and its family, `SOUNDEX`, `QUOTE`, `SLEEP`, `BENCHMARK`, `JSON_VALUE ... DEFAULT ... ON EMPTY`, `JSON_STORAGE_SIZE`. Built with every other scalar and aggregate function but those listed under Known gaps in docs/10 |
| ✅ M5.2 | Query syntax: `LIKE ... ESCAPE`, row values, `ANY`/`ALL`, a row of a subquery, `NATURAL JOIN`, `SELECT *` over `USING`, `LATERAL`, index hints, `TABLE` and `VALUES`, `INSERT ... SET`, `@v := ...` in a query where MySQL's answer is certain (counters over rows are refused, see docs/10); `ONLY_FULL_GROUP_BY` (1140, 1055, 3065) as MySQL, with functional dependence on keys, WHERE and joins; aggregates of the outer query in subqueries; `database.table.column` in every statement |
| ⬜ M5.3 | Done: temporary tables, tables without a primary key (rows keyed by a hidden id of the statement's time, seed and row number: written order kept; no listing shows it; ALTER keeps it, makes it when a key goes, drops it when one comes; INSERT into such a table takes the serial path), `BIT`, `CREATE TABLE t LIKE u` / `(LIKE u)` (columns, keys and checks as MySQL: checks renamed t_chk_n, no foreign keys, no rows, no counter), ALTER's `ALGORITHM=` / `LOCK=` / `FORCE` (checked, then nadb's own way), table options (ENGINE, COMMENT, ROW_FORMAT, AUTO_INCREMENT moving the counter, a new default CHARSET / COLLATE that leaves the columns there are as they were), `CONVERT TO CHARACTER SET` (every text column, TEXT grown where characters widen). keys on expressions (`KEY ((LOWER(v)))`, also by CREATE INDEX / ALTER: a hidden generated column of the expression that a WHERE naming the expression reads; MySQL's 3756 / 3758 / 3762 / 3837 refusals; the expression shown as written, not in MySQL's form); character sets that hold what they say (1366 for what ascii, latin1 and utf8mb3 cannot hold, CONVERT TO binary to byte types, 3780 for a foreign key's columns that do not go together); views are written through. To do: multi-valued (`CAST(... AS ... ARRAY)`) keys, indexes over the members of a JSON array, `PARTITION BY` |
| ⬜ M5.4 | Triggers (`14-triggers.md`: done), stored procedures (`20-procedures.md`: step 1 done); to do: stored functions, events: [Next](#next) |
| ⬜ M5.5 | `JSON_TABLE`, full-text search, spatial types: [Next](#next) |
| ✅ M5.6 | Named time zones: `nadb zones`, or `mysql_tzinfo_to_sql`, once for the cluster (doc 10). Decimals of 39 to 65 digits; shorter ones are stored as before (upgrade every node before wider ones are written) |
| ✅ M5.7 | ✅ A subquery without outer columns runs once and is looked up (`IN`, `ANY`/`ALL`, rows), one correlated by equality reads its table once when many rows ask, aggregates too (100,000 rows: 0.4 to 0.7 s); ✅ a statement whose client is gone stops, and one past 120 s, a SELECT and an ALTER excepted. ✅ `SKIP LOCKED`, `KILL [QUERY]` on the node asked (not of a running `ALTER`), `SHOW WARNINGS` / `ERRORS`, their count in the packets and `GET DIAGNOSTICS`, `group_concat_max_len`; ✅ isolation levels that have their effect |
| ✅ | `INSERT ... SELECT ... ON DUPLICATE KEY UPDATE` with columns of the SELECT, and subqueries there and in `VALUES`; `INSERT` / `UPDATE` / `DELETE IGNORE`: rows skipped and values adjusted with MySQL's warnings; 1062, 1451 and 1452 in MySQL's words, of the unique key it meets first |
| ✅ | `CHAR(n)` drops trailing spaces (writes, keys, comparisons, ALTER); rows stored before are logged once, `CHECK TABLE` warns of them, `ALTER TABLE t FORCE` mends them. `ENUM ''` is 1265; one- and two-digit years in `YEAR` |
| ⬜ M5.8 | `EXPLAIN ANALYZE` remains open, JSON and TREE supported on the MySQL port. ✅ `ANALYZE`, `OPTIMIZE`, `CHECK` and `REPAIR TABLE` (no histograms); ✅ `SHOW COLLATION`, engine status, engines, plugins, privileges and redacted `SHOW CREATE USER`; ✅ `AUTO_INCREMENT=n` in `SHOW CREATE TABLE` |
| ✅ M5.9 | `compat/features.js` has a line for every function, statement, type and clause we know of in MySQL, or a reason why not (`check.js --coverage`): 785 (M4.2); `nadb check` is right about every refused one and recognises engine status and the session setting `explain_format` |
| ◐ M5.10 | Less common: `COMPRESS` (pure Rust, MySQL framing, bit 55 for stored expressions), `VALIDATE_PASSWORD_STRENGTH` without a component, `DEFAULT(c)`, `CHARSET`/`COLLATION`/`COERCIBILITY`, six settings, invisible indexes, `KEYWORDS`/`PLUGINS`/`*_PRIVILEGES`, `SELECT ... INTO @v`, the rows of an ALTER by copy. Open: `SET GLOBAL time_zone`; a bound `?` in `SEC_TO_TIME`, `ADDTIME`, `GREATEST` | 10 |

**M6. Can my database move?**

| Id | What |
|---|---|
| ✅ M6.1 | `nadb check` (doc 12): runs a dump, migrations and a query log on a nadb of its own and says of each statement whether it runs, runs with less effect, must change (file, line, reason, what to do instead) or is not known. "Not known" never counts as a pass, there is no single percentage, settings nadb ignores are named, nothing leaves the machine. `--page`: drop the files on a page on this machine and see what must change; `--html`: the report as one file to pass on; `--source`: SQL written as text in an application's source (what an ORM makes is only in a query log) |
| ✅ M6.2 | `nadb check --beside` (doc 12): the same on an empty MySQL; rows, order, types, error numbers and rows changed compared for each statement, and every table whole. Two connections at the same moment (locks, retries) are not tried |
| ⬜ M6.3 | [Sequelize's own MySQL tests measured](sequelize-v6-integration.md); [0.1.3 catalog compatibility](known-faults.md#upgrading), quoted dotted table names, primary-constraint removal and internal metadata visibility repaired and tested; runs every night (`sequelize.yml`); Prisma, Django, Laravel, Hibernate still to run |
| ⬜ M6.4 | Only after the known differences in comparisons are repaired (before that it would hide them from the tests): a setting under which an unclear comparison (a year with a text, a date with `'abc'`) is refused with an error that says how to write it, first for DELETE and UPDATE. `nadb check` names the statements it concerns. MySQL's behaviour stays available |

**Sequelize and other ORMs** use their normal MySQL dialect: nothing to
install, no fork, no dialect of our own (Sequelize 6 takes none, 7 only on
wide demand). A small helper package comes with nadb's own features (a token
for row rules, retrying a transaction), over public interfaces only.

M is done when M1 to M3, the "now" list of M5 and M6 are done and M4 passes. What is not built yet
is refused with a clear error, never answered wrongly.

## A — Access and encryption

| Id | What | Doc |
|---|---|---|
| ✅ A1 | A cluster key for the peer port and the internal client port (proven both ways, changed without a stop); a login with a MySQL account on the web console and the HTTP API, which show what its grants allow; without a key a node keeps to its own machine. `scripts/break-in.py` tries to get in | 06 |
| ✅ A2 | TLS: between nodes and for nadb's commands (tied to the cluster key, no certificates to hand out), on the MySQL port and the console (a certificate each node makes, or your own; `--tls require`) | 06 |
| ✅ A3 | `SHOW` and `information_schema` show only what an account may see; roles; column grants | 06, 10 |
| ✅ A4 | Row policies (`CREATE POLICY`, `ENABLE ROW SECURITY`) and signed tokens per statement, transaction or session, on the MySQL port; `/api/rows` and `/api/count` are held to them too (no app token over HTTP yet) | 06, 10 |
| ✅ A6 | `/metrics` for Prometheus on every node, and a Grafana dashboard (`monitoring/`). The node that leads says when new data has only one copy, there, in the log and in `nadb status` | 06 |
| ✅ A7 | Why was a node slow: disk waits, the main loop's turns, elections and leads in `/metrics`, a row for them in the dashboard; slow statements in the log by their shape, never a value (`--slow-ms`); `GET /api/statements`, the shapes that read most (`monitoring/README.md`) | 06 |
| ✅ A5 | The console shows which nodes have a key and TLS. It requires a fresh code to change accounts, roles, grants and policies, displays hidden characters in names and reports partially completed changes. No client changes the system database | 06 |

## R — Survive real life

| Id | What | Doc |
|---|---|---|
| 🔨 R1 | Power loss (`kill -9` keeps the page cache, so it proves nothing here). Done: power cuts and disk errors on recorded real files, for the log, the store, snapshots, three nodes and real servers. To do: cut the power of a virtual machine | 00 |
| ✅ R2 | Backup of a running cluster at one moment, `verify`, restore into an empty cluster (`nadb backup`), proved by `scripts/backup-drill.sh`; `mysqldump --single-transaction` loads into MySQL and nadb (`scripts/dump-drill.sh`). A table larger than the answer budget goes through mysqldump whole since 0.1.1 ([Streaming SELECT](17-streaming-select.md)). A small local result can send fields, rows and end together under one release check. The writer takes typed fields and borrows cell bytes. Planning shares table definitions and reuses expressions. | 11 |
| ⬜ R3 | Add, remove and replace a node while running | 02 |
| 🔨 R4 | Rolling upgrade between two versions. A follower prepares the catalog on its own thread for a change of Peacekeeper (02). Done: `nadb upgrade`, one command on each machine: the order, the check of the download, back to the old program if that is safe (13, section 4a). Open: blocks and log carry a format version; the catalog keeps a `CREATE TABLE` as written, so an older node must not meet a spelling only the newer one knows. Work on old files after an upgrade goes on beside normal use and says how far it is: first the bits that save the second block of a large row (07, "One block for a row"). | 07 |
| ✅ R6 | Under a shortage of threads, address space or CPU the leader stays: elections wait 300 ms (`--election-ms`), reads run on threads started with the server and wait their turn, and an address-space limit sets how many threads and connections there are | 09 |
| ✅ R7 | A node that is cut off or frozen no longer keeps the rows its clients locked: the Peacekeeper closes its links after 5 s of silence and rolls back what was open | 09 |
| ◐ R8 | Jepsen (its MySQL tests and three of ours): crashes, freezes and network cuts, two shapes, two durabilities. No confirmed write was shown to be lost, but that is less than "none was lost": of 234,385 confirmed appends 2,888 were never read again, and one more the history cannot decide. Elle found no break of plain serializability at SERIALIZABLE, which does not forbid old reads; those there were (R9). The `set` runs did not apply the level their name gives. REPEATABLE READ shows what MySQL's shows. It found R7, and with a strictly serializable check also R9. Open: every touched row read again after healing and after a restart, the serving node recorded for each answer, runs of hours, separate machines, wrong clocks. Since then: the full set on 0.1.0 (29 December 2026, 566,035 confirmed writes, 0 lost, 0 old answers), and the tests are in `jepsen/` with a job on GitHub, which ran for 0.1.2 and 0.1.3 with the same result ([README](../README.md#4-jepsens-tests)) | 00 |
| ◐ R9 | A read proves that its node still leads: a lease from the voters' answers, else a round to a majority. Done and described in doc 16; the full Jepsen set on 0.1.0 found no old answer | 16 |
| ⬜ R11 | The testing charter made true before new features: coverage measured and published, fuzzing of every parser that reads the network or a file, planted faults across the SQL layer, all of it every night. Done of it: 40 faults planted in the core, the answer and the log, and a test for each of the seven missed ([report](mutants/core-20261229.md)); a [second](mutants/core-20261230.md) and a [third set](mutants/answer-20261231.md) measured: the code that lets an answer go is where faults are missed | 00 |
| 🔨 R10 | A log damaged in the middle is told from a torn end: the node refuses and says so, it does not forget what it had confirmed | 02 |
| ✅ R12 | A SELECT can say which node was proven to lead for it, in which term, and up to which entry it read (`@@nadb_node`, `@@nadb_term`, `@@nadb_applied`), NULL where that is not exactly known: for testers such as Jepsen (`scripts/who-served-test.js`) | 10 |
| ⬜ R5 | Full disk, slow disk and packet loss on the real cluster | 00 |
| ⬜ R14 | The health of each node's disk is known and used: the time of its flushes, read and write errors, damaged blocks found, a regular read of all blocks, and SMART where the node may ask for it. Shown in the console and as an alarm; a node with a sick disk does not lead while a well one can, and its copy does not count as one of two while another can be had | 02 |
| ⬜ R13 | The main loop in parts that can be read alone. `serve()` in `server.rs` is one function of 2,400 lines; who looks into how a transaction behaves meets replication, writes not confirmed yet, locks, changes of leader, the order of answers and refusals all at once. Taken out one at a time, each with its own state and tests: what may run on the main loop and what must not (today three lists say so, and a missing entry in one of them made it stand still for 32 s), whether a read may be answered, transactions and row locks, the order of answers, the work after `ALTER` and `DROP`. Code is moved, not changed: no new behaviour in the same commit, the simulator, the cluster tests and the speed before and after each. Then `query.rs` (10,400 lines without its tests): planning apart from running | 00 |

## G — Getting started

| Id | What | Doc |
|---|---|---|
| ✅ G1 | `nadb try` (three nodes on one machine), `nadb install` (a systemd service, with undo), a settings file, a Debian package, release files built and tested on GitHub's machines | 13 |
| ✅ G2 | `nadb setup`: from machines that ssh reaches to a running cluster with an account, by questions or from a plan; `--check`, `--undo`, `--json` | 13 |
| ✅ G3 | The same in the browser: `nadb setup --web`, which also undoes a setup | 13 |
| ⬜ G4 | Tried on fresh virtual machines with real ssh, sudo and systemd (so far in containers) | 13 |

## S — Real use

| Id | What |
|---|---|
| ✅ S0 | Copies of two services run on nadb and answer as on MySQL |
| ⬜ S3 | Take over from a running MySQL: load a backup that notes its place in the binary log, replay every change made since, compare the two while both run, then switch after a short stop of writes. Small databases can be copied during a stop instead |
| ⬜ S1 | The same two, in a development environment, for a week: no wrong answer, no lost write, no manual repair |
| ⬜ S2 | The next services, one at a time |

## H — Home and cloud together

The target set-up: two data nodes at home, one data node and the witness in
the cloud. It gives an offsite copy, and the home network can be switched off
for maintenance while the database runs on in the cloud.

Both do not come from the same settings. With four equal voters a majority is
three, so switching the home network off leaves two of four and writes stop.
The way through is to change who votes, before the work and after it:

| | Voters | The fourth node | Survives |
|---|---|---|---|
| Normal | both home nodes, witness | the cloud data node gets every write and does not vote | any one node, or the internet connection; writes run at home speed |
| Maintenance | cloud data node, witness, one home node | the other home node | the home network being off |

While the home network is off, the cloud data node is the only one with the
data, so its disk and the backup (R2) matter then.

| Id | What | Doc |
|---|---|---|
| ✅ H1 | What a node costs: CPU seconds, average cores, bytes sent to nodes and to clients, on the console | 07 |
| ⬜ H2 | A node that copies everything and does not vote (needs R3) | 09 |
| ✅ H3 | [Hand over the lead](16-read-lease.md#handing-over-the-lead) on request, or invite a flushed successor during SIGTERM without delaying the stop for probes |
| ⬜ H4 | One command for the switch to maintenance and back, which refuses until the cloud node has caught up; the simulator runs it | 02, 09 |
| ⬜ H5 | Send less over a paid line: compress what goes to a far node | 09 |
| ⬜ H6 | Drill: home network off for an hour under load, then back | 00 |

(A1, logins, and A2, TLS, had to come before any node leaves the private network.)

## P — Speed

| Id | What |
|---|---|
| ✅ P1 | Filters and grouping over 2.55 M rows: about 0.3 s and 0.55 s on three CPUs |
| 🔨 P2 | CPU per scanned row. Range visitors reuse resident blocks and read ahead over misses (07). What a range reads stays in the cache, which has a small part for what comes new. Integer grouping keys use a stack buffer for their digits (08). Narrow rows still cost about three times as much as in a B-tree database |
| ✅ P2.1 | Range reads [skip stretches of deleted keys](07-storage-engine.md#stretches-without-a-live-row) together when the rows between them are deleted. An old scan stops trying to join them after a newer write prevents a join |
| 🔨 P3 | Done: writes by key start while up to 512 earlier ones wait for confirmation (`overlay.rs`). An `UPDATE` or `DELETE` that searches for its rows does so beside other writes: what it read is compared with what was written meanwhile, it looks again if they meet, and runs alone after three times. Any write that needs a block which is not in memory does the same, so the event loop does not wait for the disk (`ALTER` and some other kinds still do). A peer's message wakes the event loop at once (one connection: about 890 instead of 510 inserts a second). The peer queue holds only messages and link changes. A single entry shares its payload with the peer writers. The disk thread reuses a buffer for small records and takes an append and its adjacent flush in one request. Batches whose keys all follow the catalog skip catalog searches. Log files are filled ahead, so a sync takes about a third of the time. `--durability instant` confirms a write when a majority has it on disk. Open: several whole-table updates of one table at once mostly repeat each other's search; the event loop is one thread |
| ✅ P4 | Joins on several threads, by a better order and with keys worked out once (08) |
| ⬜ P6 | Transaction reads on several threads |
| ⬜ P7 | A read of one row by its key costs 37 µs of the server's CPU, MySQL's 11: first below 25, then towards 16, which gives about 120,000 reads a second on the four cores of the benchmark (82,000 now) |
| ⬜ P8 | Waiting for a locked row: with 32 clients on eight rows and `--durability instant` half the transactions take 8 ms and one in a hundred 260 ms. Aim: below 150 ms, no fewer commits, and nobody left behind |
| ⬜ P9 | What runs inside (checkpoints, compaction, log cleaning) with its times in `/metrics`, to be laid beside a stall |
| ✅ P11 | `OR` by keys: one for each arm, in `SELECT`, `UPDATE` and `DELETE`; a cursor (`at < x OR (at = x AND id < y)`) walks its key and stops at the `LIMIT`; `JOIN ... ON a OR b` (doc 08 §6). `IS NULL` too, alone or as an arm. An OR about one column gives a key its ranges after an equality (`a = 1 AND (c IS NULL OR c > 5)`), and `IS NULL` of a `NOT NULL` column is never true |
| 🔨 P10 | `ALTER TABLE` that rewrites a table while others write to it (a first version was built on older code and is not in `main`; it needs to be brought up to date and tested. `ADD INDEX` first: today it copies the whole table, writes to it wait to the end, and it cannot be stopped. In it the primary key and foreign keys that must be asked again still stop writes) |
| 🔨 P12 | A lagging peer gets [time to replay the log](07-storage-engine.md#keeping-the-log-after-a-snapshot) after installing a snapshot. Snapshots and compactions share a [budget for reading their inputs](07-storage-engine.md#memory-for-a-merge). [Large log entries](07-storage-engine.md#large-log-entries) have sliced checksums, shared payloads and a private merge on each data node. The crash test holds the private root until it sees the log flush. The SQL encoder reserves the full batch size before writing the first byte. Peers that support it can exchange [heartbeats on the other connection](16-read-lease.md#heartbeats-during-a-large-transfer). The [concurrent insert test](16-read-lease.md#concurrent-30-mib-inserts) found long waits for small writes and a leader running out of memory during snapshot transfer. To check: a slow turn of the main loop names the part that took the time. Then find the one of 912 ms seen while loading 20 GB into 0.1.3 (known faults). Seen since: an `ALTER` that copies a large table reads the old one's files on the main loop (turns of 615 and 707 ms, almost all of it waiting for the disk), and a line that says "another statement" does not name its kind. Beside it: rows of a large `INSERT` that were made ready hold the loop for 50 to 240 ms, meant are 5 |
| 🔨 P15 | The allocator: jemalloc instead of glibc, whose arena locks held the main loop (doc 09). To do: hours under the long load, ARM, reads of values of several MB side by side, `ulimit -v` |
| ⬜ P13 | `nadb restore` says "not at parity" when a statement was carried out, its answer was lost and it was sent again, although rows and contents are the same |
| ◐ P14 | A short `SELECT` on the Peacekeeper's MySQL port [runs on its connection's thread](10-mysql-protocol.md#who-runs-a-select) and wakes no other one (three before, more if its rows were streamed). Open: the same in a transaction without asking the loop, and for reads that come through another node |
| ✅ P5 | Ungrouped `MIN` and `MAX` seek the ends of one key range, skipping NULLs and reading past a transaction’s own deletions in pages. A scalar subquery can narrow a single-table read, update or delete once a row has asked for its value. The key and bound must both be integers or have the same DATE or DATETIME type (TIMESTAMP keys at UTC only). If the first pages have no such row, the ordinary scan continues where they ended. `GROUP BY` and `DISTINCT` by the start of a key, with `MIN`/`MAX` of the next column, conditions and `LIMIT`: a seek per group; `LIKE 'abc%'`, ranges of `_bin` texts and of descending keys by the index; of several keys that fit the cheapest to read (since 0.1.4); a range too wide for its index (over a twelfth of it, more with large rows) reads the table; a subquery tied to the outer row by a key asks that key; a joined table met by many rows is held in memory, packed when it is large; rows found by an index are looked up in key order, many at a time, on several threads (08) |

## Later, not planned

A change of rights reaches open connections at once (MySQL: at once).

Placement across sites (03), an embedded engine for offline apps (05), the
offsite vault role (09), one table over many groups (README), a TLA+ model
(00). None is started; nothing built so far blocks them.
