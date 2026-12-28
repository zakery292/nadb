# 12. Can my database move? `nadb check`

Status: built (roadmap M6.1, M6.2). Reads files, runs them and, given an empty MySQL, compares the answers.

```
mysqldump --routines --events --triggers shop > shop.sql
nadb check shop.sql migrations/ --queries general.log
MYSQL_PWD=... nadb check shop.sql --queries general.log --beside mysql://root@127.0.0.1:3307
```

It starts a nadb of its own in a temporary folder, reachable from this
machine only, runs every statement on it over the MySQL protocol, prints a
report and removes the folder. Without `--beside` nothing is sent anywhere, and
neither your MySQL nor a running nadb is touched. `--report FILE` writes the same as JSON.

| Given | Read as |
|---|---|
| `FILE.sql`, a folder (all `.sql` in it, by name) | a dump and migrations, in the order they are run; `DELIMITER` as in the mysql client |
| `--queries LOG` | MySQL's general log, its slow log, or a file of SQL. Statements that differ only in their values are one; at most 20 of each are run |
| `--db NAME` | the database of statements that name none (default `app`) |

Leave out `--no-data` when you can: rows that nadb would refuse are found too.

## What it says

| Verdict | Means |
|---|---|
| Must change | nadb refused it. File, line, the reason and, where there is one, what to do instead |
| Needs one of those | it names a table or routine that must change |
| Runs, but not as in MySQL | accepted, and part of it has no effect: `LOCK TABLES`, `ENGINE=MEMORY`, a setting nadb ignores, a write to a table whose trigger does not run |
| Not known | not tried, or refused for a reason MySQL would have too (a table that is in no file, `?` without its value, accounts). Never counted as good |
| Ran | it was not refused. That is all it means |

There is no percentage: one trigger that keeps the stock right weighs more
than ten thousand INSERTs. The end of the report always says what was not
looked at. Exit code: 0 everything given ran, and as in MySQL as far as nadb
knows; 1 something must change; 2 it was not checked; 3 nothing must change,
but something runs differently or is not known, so the report must be read.

A query log's `Prepare` without an `Execute` is "not known", as is a `?`.
A trigger counts for the writes that would set it off: an upsert for those of
UPDATE too, `REPLACE` for those of DELETE, each in the table's own database.

A table that is refused for a FULLTEXT or SPATIAL key, a spatial column or
`PARTITION BY` is made without that on the node of the check, and the report
says so, so that what comes after it is tried as well.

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

## What it does not do yet

- Without `--beside`, compare answers: a statement can run and answer
  differently. The known differences are in doc 10.
- Run two connections of the log at the same moment: locks, waits and retries
  under load are not tried.
- Read SQL out of an application's source or a migration written in another
  language: give a query log.
- Say anything about speed or load.
