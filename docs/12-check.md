# 12. Can my database move? `nadb check`

Status: built (roadmap M6.1, M6.2). Reads files, runs them and, given an empty MySQL, compares the answers.

```
mysqldump --routines --events --triggers shop > shop.sql
nadb check shop.sql migrations/ --queries general.log
MYSQL_PWD=... nadb check shop.sql --queries general.log --beside mysql://root@127.0.0.1:3307
```

(`nadb check --page` does the same [on a page](#on-a-page) in the browser.) It starts a nadb of its own in a temporary folder, reachable from this
machine only, runs every statement on it over the MySQL protocol, prints a
report and removes the folder. Without `--beside` nothing is sent anywhere, and
neither your MySQL nor a running nadb is touched. `--report FILE` writes
the same as JSON, `--html FILE` as a page (below).

| Given | Read as |
|---|---|
| `FILE.sql`, a folder (all `.sql` in it, by name) | a dump and migrations, in the order they are run; `DELIMITER` as in the mysql client |
| `--queries LOG` | MySQL's general log, its slow log, or a file of SQL. Statements that differ only in their values are one; at most 20 of each are run |
| `--source FOLDER` | the application's source: the SQL that is written in it as text (below) |
| `--db NAME` | the database of statements that name none (default `app`) |

Leave out `--no-data` when you can: rows that nadb would refuse are found too.

## What it says

| Verdict | Means |
|---|---|
| Must change | nadb refused it. File, line, the reason and, where there is one, what to do instead |
| Needs one of those | it names a table or routine that must change |
| Runs, but not as in MySQL | accepted, and part of it has no effect: `LOCK TABLES`, `ENGINE=MEMORY`, a setting nadb ignores ([a node can refuse these](#refuse-it-when-it-is-sent)) (`FLOAT(7,3)` is still named here too, though 0.1.6 rounds it as MySQL does), a write to a table whose trigger was refused |
| Not known | not tried, or refused for a reason MySQL would have too (a table that is in no file, `?` without its value, accounts). Never counted as good |
| Ran | it was not refused. That is all it means |

A definer that a view or trigger names (`DEFINER=a@b`) is left out here, since the
accounts of the other server are not there. On nadb, as in MySQL, that account
has to exist: make it before the dump is restored.

There is no percentage: one trigger that keeps the stock right weighs more
than ten thousand INSERTs. The end of the report always says what was not
looked at. Exit code: 0 everything given ran, and as in MySQL as far as nadb
knows; 1 something must change; 2 it was not checked; 3 nothing must change,
but something runs differently or is not known, so the report must be read.

A query log's `Prepare` without an `Execute` is "not known", as is a `?`.
A trigger counts for the writes that would set it off: an upsert for those of
UPDATE too, `REPLACE` for those of DELETE, each in the table's own database.

What nadb does not have, with its name and what to do instead, is one table:
`crates/nadb/src/refusal.rs`. The MySQL port answers from it too ("X is not
supported yet by nadb. ...", 1235). Whether the check is right about each of
them is tested by `compat/checker.js`, with a file that uses every feature of
MySQL that `compat/features.js` lists.

A table that is refused for a FULLTEXT or SPATIAL key, a spatial column or
`PARTITION BY` is made without that on the node of the check, and the report
says so, so that what comes after it is tried as well.

## Refuse it when it is sent

New after 0.1.8. What the report calls "Runs, but not as in MySQL" a node can also refuse, or warn of, when a program sends it. Without
the setting nothing changes: all of it is accepted. In the settings file ([doc 13](13-setup.md#5-the-settings-file)) of **every** node that programs connect to:

    differences = locks=refuse, engines=warn

or `nadb serve --differences "locks=refuse, engines=warn"`, or `NADB_DIFFERENCES` in the environment. It takes `accept`, `warn` or `refuse` for all
kinds, one of them for a kind, or both: `warn, locks=refuse`. A kind that is not named is accepted. With a value it cannot read the node does not start.

| Kind | What it refuses |
|---|---|
| `locks` | `LOCK TABLES`, `LOCK INSTANCE FOR BACKUP`, `FLUSH TABLES WITH READ LOCK`. Never `UNLOCK TABLES` |
| `engines` | `CREATE TABLE` and `ALTER TABLE` with an `ENGINE` other than InnoDB (and MariaDB's Aria) |
| `settings` | a `SET` that has no effect here and could change an answer in MySQL (`max_join_size`, `completion_type`), a setting that nobody knows, and `SET character_set_results = latin1` |
| `shows` | `SHOW CREATE TABLE`, `SHOW INDEX`, `SHOW STATUS` (not `LIKE 'Ssl%'`, which is right), `SHOW OPEN TABLES`, `OPTIMIZE TABLE`: their answer is another |

- **refuse**: error 1235. It says what nadb does not do, what to use instead, and the kind. Nothing of the statement is done, and an open transaction stays open.
- **warn**: it runs, and `SHOW WARNINGS` has the same text (1235).
- Both are counted by kind: `nadb_differences_total` on the [metrics](../monitoring/README.md) page.

**A session can choose for itself:** `SET nadb_differences = 'accept'` (or any value above; `DEFAULT` is the node's). `SELECT @@nadb_differences` reads it.
Anybody who is logged in may do that: it is a guard against mistakes, not a right. To load a mysqldump file, which has a `LOCK TABLES` for each table:

    mysql --init-command="SET nadb_differences = 'accept'" -h HOST -u USER -p shop < shop.sql

### Which kinds a program can live with

Each was run on a node with one kind refused (2 January 2027). "Connect" is what it sends by itself.

| Program | At connect | Refused |
|---|---|---|
| `mysql` 8.0 and 9.7, `mariadb` 11.8 | no `SET` | nothing. `mysql --safe-updates` sends `SET ... MAX_JOIN_SIZE=1000000` and ends at `settings=refuse` |
| mysql2 (Node.js) | no `SET` | nothing |
| Sequelize 6 | `SET time_zone` | `shows`: `sync()` asks `SHOW INDEX` |
| PyMySQL, mysqlclient, MySQL Connector/Python | `SET NAMES`, `SET autocommit` | nothing |
| SQLAlchemy 2 | the driver's | `shows`: reading the tables (`reflect`) asks `SHOW CREATE TABLE` |
| Django | `SET NAMES`, `SET autocommit`, `SET SESSION TRANSACTION ISOLATION LEVEL` | `migrate` runs. `shows`: `inspectdb` asks `SHOW INDEX` |
| Connector/J 9.5 (JDBC) | `SET character_set_results = NULL`, `autocommit`, `sql_mode` | nothing |
| `mysqldump` 8.0 from nadb | `SET` of some settings | `shows`: it asks `SHOW CREATE TABLE`. `locks`, unless with `--single-transaction` |

So `locks`, `engines` and `settings` can be refused with these drivers; for `shows`, `warn` is mostly the better choice.
Other programs were not tried: begin with `warn` and look at the metrics. So that no harmless `SET` stops a program, `settings` lets pass what only makes MySQL
faster or slower (`join_buffer_size`, `tmp_table_size` and others: the list `PASSED` in `crates/nadb/src/differences.rs`), though the report above names it.

### What it does not do

- It knows the list above and nothing else. A difference in what a query answers ([doc 10](10-mysql-protocol.md)) is not refused.
- It is for the MySQL port. `nadb sql`, `nadb restore`, the console and the HTTP API take these statements as before.
- Not seen, here and in the report: the engine of a `CREATE TEMPORARY TABLE`, an engine's name in quotes (`ENGINE='MEMORY'`),
  `FLUSH TABLES ... FOR EXPORT`, and `SET SESSION character_set_results = latin1` with the word `SESSION`.
- `FLOAT(M,D)` and triggers that were refused are only in the report.
- A prepared statement is refused when it is executed, not when it is prepared. `LOCK TABLES` cannot be prepared at all (1295, as in MySQL).
- `SET GLOBAL nadb_differences` is refused: change the setting of the node and start it again.

## Beside a MySQL

`--beside mysql://USER@HOST:PORT` (or `mysql://USER@/path/to/mysqld.sock`, the
password in `MYSQL_PWD`) runs the same on a MySQL and compares:

- each SELECT: the rows, their order where it has an ORDER BY, column names and
  types; each write: how many rows it changed; each refusal: the error number;
- after the files, and again after the log, every table whole.

Give it an **empty** MySQL of the version you run, for example a container. The
files are really run there. One that has a database or table of its own is
refused, and what the check made is dropped at the end.

| What | How it is dealt with |
|---|---|
| `NOW()` | both get the same time and the time zone UTC (a dump runs on each one's own clock) |
| `UUID()`, `RAND()`, `@@version`, `information_schema` | not compared, and counted as such |
| Refused by nadb, taken by MySQL | "must change", no longer "not known". A write is tried there and taken back |
| Refused by both | no finding, unless the error number differs |
| AUTO_INCREMENT | MySQL uses up numbers for an INSERT that fails or meets a row that is there, nadb does not. The two are made equal again, or every later id would differ |
| Accounts, `SET GLOBAL`, `KILL`, `FLUSH`, whatever names a file (`LOAD_FILE()`, `INTO OUTFILE`, `DATA DIRECTORY`), another server or MySQL's own databases | never sent to it |

A difference is told once for statements of one shape. Exit code 3 when only
answers differ.

## On a page

```
nadb check --page            # or --page 8099
```

It prints an address to open in a browser on the same machine. There one drops
a dump, a folder of migrations, a query log or the application's source, sees
how far it is, and then what must change. One log at a time; dumps are run
before migrations, and the order can be changed.

Everything stays on the machine. The page listens on 127.0.0.1 only. The
address has a token that works once: the page that used it is the only one that
can ask for anything, also when it is reloaded. Requests under another host
name or from another site are refused. What is dropped is copied to a folder
that only you can read, and removed when the check is done or stopped; the
report is kept in memory until Ctrl-C.

The copy goes straight to the disk, so a dump may be larger than memory. It
takes its own size there, and the nadb of the check about as much again: set
`TMPDIR` if `/tmp` is small or in memory.

`--html FILE` writes the report as one file to pass on. It loads nothing from
anywhere and reads without JavaScript (which adds the filter). It is also made
from a report that is there: `nadb check report.json --html report.html`. It
holds statements from your files with their values, so read it before you pass
it on. More than 500 places of one cause (10,000 in all) are counted but not
written out: the JSON has them all.

## SQL in the source

`--source FOLDER` reads `.js .ts .py .php .rb .java .go .cs` files, finds the
strings that begin like SQL, also when they are joined or have values put in,
and tries them. Each is told with its file and line.

- A value that the program puts in is a `?`: `"... WHERE id = " + id`,
  `${id}`, `%s`, `:id`. Such a statement is read, not run, and "not known", as
  in a log. If it fails for what it asks as soon as it has values, that is told.
- Where the program may put in more than a value (a table's name, a list of
  columns, a condition), or adds to the text later, the statement is not tried:
  "not known", with its line.
- What it changes in rows is undone. `DROP`, `TRUNCATE` and `RENAME` are read,
  not run: the other statements need the tables.
- Text in lower case that nadb cannot read is "not known": it may be no SQL.

It reads strings, not programs. SQL that a query builder or an ORM makes is in
no file, nor is what is put together from pieces in several places. Only a
query log has what the application really sends, so use both. Folders of
others' code or of built files (`node_modules`, `vendor`, `dist`, ...), hidden
ones and files over 4 MiB are left out, and the report says so.

## What it does not do yet

- Without `--beside`, compare answers: a statement can run and answer
  differently. The known differences are in doc 10.
- Run two connections of the log at the same moment: locks, waits and retries
  under load are not tried.
- Run a program: a migration written in another language is read for its SQL
  text (`--source`), as above.
- Say anything about speed or load.
