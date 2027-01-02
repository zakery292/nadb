# compat: nadb next to MySQL

Run `npm ci` in `compat/` with Node.js 20 or later. Run the commands below
from there. Use only **disposable local servers**. The tools drop
tables, databases and, for access tests, accounts. Never point them
at a database you need. See [test setup](../docs/18-repeat-the-tests.md)
for the server commands.

`NADB` and `MYSQL` stand for `HOST:PORT`. Names ending in `_PORT`
take a number. `OLD` and `NEW` are paths to programs. Check the order
of the ports for each tool. Some take MySQL first. Use tests and expected
answers from the same revision as the server.

The public SQL suite and nadb's own tests decide a pass. The
[generated comparisons](AI-GENERATED-QUERIES.md) report totals. They
do not decide a release.

| Command | What it measures |
|---|---|
| `node compare.js NADB MYSQL` | Random and fixed statements on both, every answer side by side. [Read the exit code](#comparejs) |
| `node check.js NADB --against MYSQL` | A list: what drivers do, and the features of MySQL. About ten seconds |
| `node bank.js NADB[,NADB...]` | Money moved between accounts by many connections, checked against a ledger; one run that has to go wrong |
| `node receipts.js NADB MYSQL` | What an ordinary application can meet when it moves from MySQL, asked on both: one table in [receipts](receipts/README.md) |
| `node matrix.js NADB MYSQL` | The types and operations listed in `matrix.js`, and assigned to every other type: how many answers are not equal, how many values are stored wrong. See the [saved matrix](receipts/matrix.md) |
| `node single-client.js NADB MYSQL` | Statements of one client, without any node failing, that both must answer the same |
| `../scripts/public-suite.sh PORT [PART/OF]` | **The SQL test that fails a build.** `sqllogictest`, the public suite of the SQLite project: 5.7 million queries with their answers, written by others. Fetches one fixed commit (1.1 GB). `SUITE_EVERY=20` runs every 20th file |
| `../scripts/not-worse.sh OLD NEW MYSQL_PORT` | **[AI-generated queries, not a benchmark](AI-GENERATED-QUERIES.md)**: is the new program worse anywhere than the public one, by MySQL's measure? Runs `not-worse.js`, `value-order.js` and `oneof-check.js` and gives one exit code: 0 no, 1 yes, 2 not measured, which is no pass. It starts the nodes itself. Set `OUT` to a new directory in an existing parent without symbolic links, or omit it for a temporary directory |
| `node not-worse.js OLD NEW MYSQL_PORT` | [26,214 AI-generated expressions](AI-GENERATED-QUERIES.md) (`not-worse.txt`) as a generated column, `CHECK`, key, `SELECT`, `DELETE` and prepared. Checks each answer for a regression, even when both versions differ from MySQL. MySQL receives every case. The final line compares both programs with MySQL for each form in each mode, including shared mistakes. Kept statements run in groups of at most 800 SQL texts, each text on one connection across both modes |
| `node value-order.js OLD_PORT NEW_PORT MYSQL_PORT` | Kept `DELETE` statements given values of 14 kinds around changes of the same table and another table, plus pairs of values replayed across a change for five expressions involving `NULLIF` of a TIME. The check fails on extra deletions and on increased severity, including new refusals and newly missed deletions. See `VALUE_ORDER_ALLOW` in the comparison script for exceptions |
| `node constant-functions.js OLD_PORT NEW_PORT MYSQL_PORT` | Strict DELETE and UPDATE with computed text beside temporal columns of equal and different types and precision. Checks error numbers and remaining keys even on a refusal. |
| `node refusals.js NADB_PORT MYSQL_PORT` | UPDATE and DELETE with constants a date or time column cannot take: which rows change, and whether the write is refused. Ends with 1 if a strict write changes a row where MySQL refuses. |
| `node null-or.js NADB_PORT MYSQL_PORT [STATEMENTS] [SEED]` | Random `c IS NULL OR c > 5` and the like beside an equality (6,000 if not said), on columns that may be NULL and that may not, in SELECT, JOIN, LEFT JOIN, UPDATE and DELETE, literal and prepared: nadb against MySQL 9.7.4. Ends with 1 if an answer is wrong, or if nadb reads whole tables where MySQL uses a key. |
| `node or-keys.js NADB_PORT MYSQL_PORT [CONDITIONS] [SEED]` | Random conditions with OR (20,000 if not said) in SELECT, UPDATE and DELETE, literal and prepared: a table with keys against the same rows without any, and against MySQL 9.7.4. Three quarters of them in other time zones, two with clock changes, with `TIMESTAMP` in primary keys (first `nadb zones`). Then joins, LEFT JOINs, subqueries of an outer row and writes by them, one for each 10 conditions. Also what an UPDATE by an OR locks. Ends with 1 if an answer is wrong, a lock differs, or too few were read by keys. |
| `node databases.js MYSQL_PORT NADB_PORT [seed] [rounds]` | Compare database DDL, metadata, case, defaults and two sessions across a drop with MySQL 9.7.4. Use two disposable local instances. |
| `node load-data-random.js MYSQL_PORT NADB_PORT [--seed N] [--files N]` | Requires `local_infile=ON` on both servers. Compares random files and options, including rows, counts, warnings in their order and errors. Ends with 1 on a difference that [doc 10](../docs/10-mysql-protocol.md#load-data-local-infile) does not name. |
| `node number-texts-random.js MYSQL_PORT NADB_PORT [--before PORT] [--seed N] [--cases N] [--kept]` | Random texts written into every number type by INSERT and UPDATE, strict and not, in the statement and as a parameter: value, warnings and error. Ends with 1 on a difference that [known faults](../docs/known-faults.md) does not name, and with `--before` (an earlier build) on anything that was right there. |
| `node number-binds.js MYSQL_PORT NADB_PORT [--before PORT] [--only TYPE] [--kept] [--random N [--seed N]]` | Every type of bound number (and NULL, true, texts) into every type of column: INSERT, IGNORE, UPDATE, ON DUPLICATE KEY and WHERE, strict and not. Ends with 1 on a difference that [known faults](../docs/known-faults.md) does not name, and with `--before` on anything that was right there. See [parameter types](../docs/10-mysql-protocol.md#parameters). |
| `node bound-refusals.js NADB_PORT MYSQL_PORT [OLD_PORT]` | The same for values bound in a prepared UPDATE or DELETE, also in the ON of a join. nadb refuses more than MySQL there on purpose; that is counted. Ends with 1 if a strict write changes more rows than in MySQL (or in OLD), or plain dates and times are answered otherwise. |
| `node prepare-columns.js NADB MYSQL [--all]` | What the answer to a prepare says of a statement's columns, for 148 statements: number and names must be MySQL's, and what an execute then sends. `--all` lists every type, flag and width that differs |
| `java -cp mysql-connector-j.jar ConnectorJ.java NADB_PORT MYSQL_PORT` | What Connector/J reads of prepared statements in 24 settings: prepared by the server or not, with and without cache, cursor and TLS. Passed with Connector/J 8 and 9.5. Needs Java 21 and a driver you download. |
| `cc prepare-columns.c ...` (its first lines say how) | The same for the C client library: the columns a prepare tells, and a cursor of 20,000 rows. |
| `node column-lists.js OLD_PORT NEW_PORT MYSQL_PORT` | Compares temporal columns in IN and NOT IN with a second column, literals, expressions and bound values before and after ALTER. Also checks strict comparisons with NULLIF and calendar extrema. Checks selected keys, affected counts and the rows left or updated. MORE flags new changes to protected keys even when both versions differ from MySQL. The GitHub value-order job runs it against MySQL 9.7.4. |
| `node oneof-check.js OLD_PORT NEW_PORT MYSQL_PORT` | Runs all ONEOF types for seeds 1234, 1235 and 1236. Checks 21,000 rounds per seed, including the rows after each write. Replays each regression on OLD, including answers where OLD already differed. |
| `node inconsistent.js NADB_PORT MYSQL_PORT` | Statements to which MySQL itself has more than one answer: [the list](inconsistent.md). No passes; red if MySQL answers otherwise than on file or is another version, or if nadb writes any but the expected rows |
| `python3 fulltext-scores.py DATABASE SEED "MYSQL COMMAND"` | Ask MySQL for the scores of random full-text queries on random tables, and write them to a file that the test `as_mysql_answers` of nadb-sql compares (`FT_ORACLE=FILE`, [doc 19](../docs/19-fulltext.md)). Makes its tables in the database you name. |
| `node fulltext.js NADB_PORT MYSQL_PORT` | Run the joined search and count together on two local servers. Compare literals and prepared parameters, including edits, soft deletes and missing members of a join ([doc 19](../docs/19-fulltext.md)). Creates and drops its own database on each. |
| `node triggers.js NADB_PORT MYSQL_PORT` | A fixed list of triggers and writes, as text and prepared: rows, errors, counts and ids have to be MySQL's ([docs/14](../docs/14-triggers.md)). Not part of an automatic run yet. A few seconds |
| `node procedures.js NADB_PORT MYSQL_PORT [NAME_FRAGMENT]` | A fixed list of procedures, CALLed as text and prepared: result sets, titles, errors, counts, warnings and rows have to be MySQL's ([docs/20](../docs/20-procedures.md)). Not part of an automatic run yet. Under a minute |
| `node functions.js NADB_PORT MYSQL_PORT [NAME_FRAGMENT]` | A fixed list of stored functions in every kind of statement, as text and prepared: rows, titles, types, errors and warnings have to be MySQL's ([docs/21](../docs/21-functions.md)). Not part of an automatic run yet. Under a minute |
| `node events.js NADB_PORT MYSQL_PORT` | Scheduled events: errors, warnings and what is shown of them have to be MySQL's, and so what some bodies wrote that both ran ([docs/22](../docs/22-events.md)). Not part of an automatic run yet. Ten seconds |
| `node access.js NADB MYSQL` | Accounts, roles and grants: who may do and see what. About ten seconds |
| `node rows.js NADB` | Row policies and signed tokens: each way a token comes, attacks on it, pools, and every form of a query, rights that change under an open transaction, and a large table against one with only the allowed rows. `--http HOST:PORT[,HOST:PORT]`: the HTTP API of these nodes too. About a minute |
| `NADB_PORT=PORT node --test small-commands.js` | Checks the MySQL commands on a disposable local nadb. Each test creates and drops its own database. |
| `NADB_PORT=PORT[,PORT] node --test differences.js` | What [runs, but not as in MySQL](../docs/12-check.md#refuse-it-when-it-is-sent), refused or warned of: as text, prepared, in a packet of several, in a comment, in a procedure and in a transaction. Name both data nodes of a disposable cluster, so that one of them does not lead. |
| `npm test` | Tests of the tools themselves; needs no server |

`compare.js` accepts `NADB` and `MYSQL` as environment variables. It
uses `NADB_USER`, `NADB_PWD`, `MYSQL_USER` and `MYSQL_PWD`. For
`check.js`, pass the MySQL user with `--user`. Both default to database
`compat`. Use `--db NAME` to separate simultaneous runs.

## Comparing two builds

`../scripts/not-worse.sh` runs the ONEOF check even with a shorter expression
list. The result includes a separate line per regression in `oneof.txt`.
A fixed DATE and JSON case checks GREATEST inside BETWEEN in a SELECT,
an UPDATE, a DELETE and a prepared UPDATE before and after ALTER.
A statement and its read after a write have separate IDs. The checker
replays each regression on OLD and requires the same old answer again.
A failed replay, a missing round or a lost connection means the check is incomplete
(exit 2). Use `SELF_CHECK=1` to test that script with two
copies of the same executable.

The three checks rank each answer against MySQL in increasing
order of severity. Agreement is level 0. Differences in type, title or
displayed digits alone are level 1. A refusal or a different refusal
code is level 2. Wrong results and executing what MySQL refuses are
level 3. A higher level fails the check. At level 3, an increase in
any count of wrong, missing or extra rows also fails it.
The checker measures errors in affected and changed counts separately.
For a SELECT or a read after a write, a newly missing key, extra
key or wrong cell fails the check even when another row was repaired.
The checker matches on the ID, or both IDs for a join, and tracks
cells by column number. For IDs present on both versions, reversing
a pair that was in MySQL's order fails. Restoring a row can move its
neighbours without reversing any such pair. The misplaced-row count
is diagnostic only.

Without a unique key the checker matches occurrences of complete
rows and values in each column as multisets. For ORDER BY it numbers
equal rows by occurrence and checks every shared pair in reference
order, even with missing or extra rows. Known limit: without a key,
two DOUBLEs of one answer that lie closer together than the tolerance
(1e-9 of the value) can hide that they changed places; no statement of
the generator gives such an answer.
And where equal rows are partly missing, it may report a change of
order that is none: look at such a case by hand.
The report includes both ranks and the locations of the differences.
This test does not distinguish two wrong values of the same cell at
the same severity. Each check counts the regressions where both
versions differ from MySQL. For expressions this counts cases (mode,
form and expression), for kept deletions individual executions and
for ONEOF individual answers. CREATE is compared even when MySQL
refuses a table. Error numbers matter to this ranking. The separate
absolute totals below still group refusals.

Use a local disposable MySQL with a distinct `GATE_PREFIX` for each
machine or PID namespace. The default is `w_`. The prefix starts with a
lowercase letter, ends in an underscore and can include lowercase letters,
digits and underscores up to 24 characters in total. Each stage creates
a schema named with that prefix, its stage, process ID and 16 random hex
digits. Before a run the script removes interrupted schemas on MySQL
only when the complete name matches, the local PID no longer exists
and no MySQL session has that schema selected. It also recognizes the
old `ord` names with a partition number. Unprefixed names are left alone.

## Which MySQL

[The pinned images](mysql-versions.json) select MySQL 9.7.4 as the
reference on port 3306. MySQL 8.4.13 and 8.0.46 on ports 3307 and 3308
give additional comparisons. Use `../scripts/mysql-refs.sh start` and
`../scripts/mysql-refs.sh stop` to start and stop all three.
Add `3306 target` to each command for the reference alone.

`not-worse.js`, `value-order.js` and `oneof-check.js` accept the target
port or the comma-separated ports `3306,3307,3308`. `scorecard.js`
summarizes the results. The [check workflow](../.github/workflows/check.yml)
runs daily or on request. See [answers that depend on the plan](inconsistent.md).

## compare.js

`parts/` makes the statements, `fixed/*.sql` are written by hand. All tables
and rows are made up. `node compare.js --list` shows the parts and the known
differences; `--help` shows the options.

This report can include both new and known differences. In the
31 December 2026 run of 0.1.3 against 9.7.4 there were 195,001 statements,
556 differences outside the lists and 1,648 attributed to known faults.
These are historical counts. The cases and comparison rules can change.

The driver returns BIGINT and DECIMAL as strings in text and prepared
answers. The comparison keeps their digits. Whole numbers and text have
no tolerance. Only two floating point results may use the tolerance for
the part (by default a relative difference of at most `1e-9`).

For a stored FLOAT or DOUBLE the report also counts answers within that
tolerance with different bits. It prints the statement ID, row, column
and hexadecimal bits of both returned values. In JSON see `closeFloats`.
Each answer counts once even if several cells differ. This diagnostic
alone does not fail a run. The bits describe the returned values at the
reported precision. The text protocol may already have rounded a value.

`not-worse.js` compares the returned strings and bytes, including BIGINT
and DECIMAL digits. Its parameter generator binds plain integers outside
the safe JavaScript range as decimal text. It does the same for plain decimals outside that range or
whose digits would change on conversion to a JavaScript number. Other numeric parameters travel
as DOUBLE. `value-order.js` reads DECIMAL with its
scale and checks full surviving rows. `absolute.js` uses exact equality
for answers and groups server refusals even if the error codes differ.

- `--seconds 120` runs longer, `--seed 7` asks other questions, `--only
  joins,dates` picks parts, `--jobs 1` is kinder to a small machine.
- `ONEOF=nested ONEOF_ROUNDS=21000 node compare.js NADB MYSQL --only oneof --seed 1234`
  runs a separate sweep. Repeat with 1235 and 1236. The first 20,808
  rounds put every ordered pair of 17 column types through six functions
  in every position of IN and BETWEEN, with and without NOT. The next
  144 check literal ranges. The last 48 revisit the first pairs with
  new neighbours. Read every column back after a write, even on error.
  This sweep defaults to `utf8mb4_0900_ai_ci`. Repeat with
  `ONEOF_COLLATION=utf8mb4_general_ci` for the driver setting. Keep
  both environment settings when using `--repeat`. The fixed mixed
  cases exercise both collations. `ONEOF=all` keeps its round numbers.
- A difference prints its statement and a line such as `--repeat
  numbers/7/3.41`, which makes the tables again and asks that one thing. In
  one round a seed always gives the same statements; how many rounds fit in
  the time depends on the machine.
- `known.js` names differences by reason. An entry is one of two:
  - a **fault of nadb** (`open: true`), also a small one, also one that is
    documented. Take the entry out when it is fixed; do not widen one to get a
    quiet run.
  - **allowed**: the entry names a receipt (below) in which MySQL itself gives
    nadb's answer to the same question, or in which either answer is right.
    `npm test` refuses an entry with neither.
- Check the exit status along with the counts.

  | Ends with | |
  |---|---|
  | 0 | no difference, or allowed ones only |
  | 1 | something **new**, that is in no list (or `--plant` was not noticed) |
  | 3 | nothing new, but known **faults** are left. Until 2026-12-29 this was 1 too |
  | 2 | it could not run |

  `--allow-open` turns 3 into 0. It still prints each fault and its count.
  A zero exit code can include differences from MySQL.
- `--plant` spoils about every tenth right answer (a value, a row, an error)
  and prints the number excused by each matching rule. A missed spoil
  or an excused spoil of a table read after a write or any `oneof` answer
  exits with 1, even with `--allow-open`.
  Other excused spoils are reported for review.
- A read of the table after a write has its own verdict. The SQL label
  includes the write for replay. No rule in `known.js` proves the exact
  rows and values of that read. Every difference therefore appears in
  `new` with the read in `read`. When the old combined label would have
  hidden it, `--json` also gives the old rule in `formerly`. The
  `excused` counts in a planted run refer only to deliberately spoiled answers.

In `oneof`, predicate patterns cannot establish an exact set of IDs or a
write count. A different value, row, write reply or one-sided refusal
therefore counts as new even if a known predicate matches. A prepared
statement limit (1461) aborts the comparison even if both sides hit it.

For `joinwrites/502/204.1`, MySQL can match 16 rows and change either
14 or 15. Before this specific UPDATE, the checker runs each forced
join order on MySQL and rolls it back. A changed count is allowed only
if the two complete replies match those two measurements and the numbers
of matched rows agree. The subsequent table reads still stand on their
own. See the [receipt](receipts/steps.md#joined-update-reads-own-write).

What it cannot see: a statement both refuse, a mistake both make, and whatever
no part asks about.

## check.js

Each feature in `features.js` has a small set of statements and one result:
`same`, `different`, `refused` (nadb does not run it), or `no mysql` (MySQL
refuses it itself). `same` means: same for these statements. For `SHOW` and
`EXPLAIN` only the titles of the columns are compared. Two more: `never`
(refused, and in no plan: spatial types come only when somebody asks for them) and `not asked` (it would change
all of the reference server, so only nadb was asked). Without `--against` it
can only say `answered` or `refused`. `--only features` leaves out the drivers.

A feature entry in `features.js` has the form `[name, roadmap id or '', statement...]`.
`--coverage` asks MySQL's own help (`mysql.help_topic`) for functions,
statements and types absent from the list. Missing entries give exit 1.
A normal run returns 0 when the report completes, even with differences.

## checker.js

Is `nadb check` right about what nadb does not have?

    node check.js NADB --against MYSQL --only features --json /tmp/f.json
    node checker.js ../target/release/nadb /tmp/f.json

It writes every feature into one SQL file, lets `nadb check` read it and holds
the two against each other. It fails when a refused feature is not told, or
without what to do instead, or when one that works is said to need a change.

The console can display the output of `check.js --json ../ui/compat.json`. The features are in it
as a group, "MySQL features", only when they were compared with a MySQL.

## access.js

Runs `fixed/access.txt`, a script of several accounts, on both and compares
every answer and the text of every error. `--random 25` makes random grants
instead (tables, columns, through a role) and compares which statements are
refused. It creates and drops the database `w_rows` and accounts named `w_*`,
so it needs an administrator on both: `NADB_USER`, `NADB_PWD`, `MYSQL_USER`,
`MYSQL_PWD`.

## Receipts

**Receipts are for what an ordinary application can meet,** such as ids, transactions, `FLOAT` and `ALTER TABLE`. Statements that nobody
writes get none ([why](AI-GENERATED-QUERIES.md)). For a new one add the case to `receipts/cases.js`, run `node receipts.js NADB MYSQL --write "what nadb was built from"`,
with the target MySQL as the second server, and add the three files it changes: `README.md` (the overview, open faults first; without the cases marked `proof`), `steps.md`
(every step, with both answers) and `answers.json` (the same for the machine). Nobody types them. GitHub runs all of them again every
night and reports it if either server answers otherwise; that fails nothing. A case that is no difference any more becomes `same`: it stays as a check.

A case claims one of four things, and the run has to bear it out:

| `claim`, `wrong` | |
|---|---|
| `same` | every step has the same answer |
| `differs` | a fault of nadb |
| `differs`, `mysql` | MySQL's answer depends on how it is asked: `itself: [[i, j]]` says that MySQL gives in step j what nadb gave in step i, where they differ. Every step that differs needs one |
| `differs`, `neither` | either answer is allowed; `itself` as above |

`--plant` makes each claim and each answer untrue in turn and counts what was not noticed. What the tool cannot see is whether step j
asks the same thing as step i in other words, and whether `why` is a good reason. Read those.

Error numbers are compared. The wording is shown for context.
A case marked `builds` can allow the MySQL difference to disappear if
the named comparison steps still agree. Query plans can vary by build.

## matrix.js

It counts; it is no gate. `known.js` is not asked, nothing is excused, and it ends with 0 whatever it found (2: could not run).
`--types A,B` takes some types, `--json FILE` writes every answer that is not equal, `--plant` changes a sample of equal
answers and exits 1 if any change escaped detection or none was planted. `--write "what nadb was built from"` makes `receipts/matrix.md` anew. It has no
expected counts: a change for the worse shows as a changed file, to whoever reads it. What it does not cover is at the end of that file.
