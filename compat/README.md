# compat: nadb next to MySQL

Each of these takes a nadb and a MySQL (8.0) and measures; none guesses.
`npm install` here first (Node 20 or later).

| | |
|---|---|
| `node compare.js NADB MYSQL` | Random and fixed statements on both, every answer side by side. About a minute and a half |
| `node check.js NADB --against MYSQL` | A list: what drivers do, and the features of MySQL. About ten seconds |
| `node bank.js NADB[,NADB...]` | Money moved between accounts by many connections, checked against a ledger; one run that has to go wrong |
| `node receipts.js NADB MYSQL` | The proof of every "MySQL does that too": one table in [receipts](receipts/README.md) |
| `node matrix.js NADB MYSQL` | Every column type with every operation, and assigned to every other type: how many answers are not equal, how many values are stored wrong. The table: [matrix](receipts/matrix.md). Seven to eight minutes on a busy machine |
| `node particledb.js NADB MYSQL` | The single-client faults Jepsen found in another new database (ParticleDB 1.1.4), asked here |
| `scripts/not-worse.sh OLD NEW MYSQL_PORT` | Before every release, from the top folder: is the new program worse anywhere than the public one, by MySQL's measure? Runs the three below and gives one exit code: 0 no, 1 yes, 2 not measured, which is no pass. It starts the nodes itself. Set `OUT` to a new directory in an existing parent without symbolic links, or omit it for a temporary directory |
| `node not-worse.js OLD NEW MYSQL_PORT` | 26,214 made-up expressions (`not-worse.txt`) as a generated column, `CHECK`, key, `SELECT`, `DELETE` and prepared. Checks each answer for a regression, even when both versions differ from MySQL. MySQL receives every case. The final line compares both programs with MySQL for each form in each mode, including shared mistakes. Kept statements run in groups of at most 800 SQL texts, each text on one connection across both modes |
| `node value-order.js OLD_PORT NEW_PORT MYSQL_PORT` | Kept `DELETE` statements given values of 14 kinds around changes of the same table and another table, plus pairs of values replayed across a change for five expressions involving `NULLIF` of a TIME. The check fails on extra deletions and on increased severity, including new refusals and newly missed deletions. See [release checks](../docs/13-setup.md#6-making-a-release) for named exceptions |
| `node constant-functions.js OLD_PORT NEW_PORT MYSQL_PORT` | Strict DELETE and UPDATE with computed text beside temporal columns of equal and different types and precision. Checks error numbers and remaining keys even on a refusal. |
| `node refusals.js NADB_PORT MYSQL_PORT` | UPDATE and DELETE with constants a date or time column cannot take: which rows change, and whether the write is refused. Ends with 1 if a strict write changes a row where MySQL refuses. |
| `node column-lists.js OLD_PORT NEW_PORT MYSQL_PORT` | Compares temporal columns in IN and NOT IN with a second column, literals, expressions and bound values before and after ALTER. Also checks strict comparisons with NULLIF and calendar extrema. Checks selected keys, affected counts and the rows left or updated. MORE flags new changes to protected keys even when both versions differ from MySQL. The GitHub value-order job runs it against MySQL 9.7.4. |
| `node oneof-check.js OLD_PORT NEW_PORT MYSQL_PORT` | Runs all ONEOF types for seeds 1234, 1235 and 1236. Checks 21,000 rounds per seed, including the rows after each write. Replays each regression on OLD, including answers where OLD already differed. |
| `node inconsistent.js NADB_PORT MYSQL_PORT` | Statements to which MySQL itself has more than one answer: [the list](inconsistent.md). No passes; red if MySQL answers otherwise than on file or is another version, or if nadb writes any but the expected rows |
| `node access.js NADB MYSQL` | Accounts, roles and grants: who may do and see what. About ten seconds |
| `node rows.js NADB` | Row policies and signed tokens: each way a token comes, attacks on it, pools, and every form of a query, rights that change under an open transaction, and a large table against one with only the allowed rows. `--http HOST:PORT[,HOST:PORT]`: the HTTP API of these nodes too. About a minute |
| `npm test` | Tests of the tools themselves; needs no server |

Addresses are `HOST:PORT`. Passwords are taken from the environment only:
`NADB_USER`, `NADB_PWD`, `MYSQL_PWD`, and for `compare.js` `NADB`, `MYSQL`,
`MYSQL_USER` too. Both tools work in the database `compat` (`--db NAME`) and
**drop their tables there**. Give two runs at once two names.

The release script runs the ONEOF check even with a shorter expression
list. The result includes a separate line per regression in `oneof.txt`.
A fixed DATE and JSON case checks GREATEST inside BETWEEN in a SELECT,
an UPDATE, a DELETE and a prepared UPDATE before and after ALTER.
A statement and its read after a write have separate IDs. The checker
replays each regression on OLD and requires the same old answer again.
A failed replay, a missing round or a lost connection means the check is incomplete
(exit 2). Use `SELF_CHECK=1` to test the release script with two
copies of the same executable.

All three checks rank each answer independently against MySQL, in increasing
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

**The target is MySQL 9.7.4**, the newest release with long-term support. Everything is repaired to its answers. 8.4.13 and 8.0.46 are a
scoreboard: green or red, for information; nothing is repaired for them and they fail nothing. nadb cannot answer as all versions at
once: where MySQL changed an answer, nadb goes with the target, and is red on the older one there. With a new release of MySQL the
target moves, nadb goes red, and is repaired.

`mysql-versions.json` pins the exact versions, `scripts/mysql-refs.sh start` starts them. `not-worse.js`, `value-order.js` and
`oneof-check.js` take the target's port alone, or all three (`3306,3307,3308`); `scorecard.js` makes the scoreboard. It is made every
night on `main` and for each finished repair (`.github/workflows/check.yml`), and a release needs a green run for its very commit.
Where the target contradicts itself: [inconsistent.md](inconsistent.md).

## compare.js

`parts/` makes the statements, `fixed/*.sql` are written by hand. All tables
and rows are made up. `node compare.js --list` shows the parts and the known
differences; `--help` shows the options.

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
- `ONEOF=nested ONEOF_ROUNDS=21000 node compare.js --only oneof --seed 1234`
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
- The last lines and the exit code keep the three apart:

  | Ends with | |
  |---|---|
  | 0 | no difference, or allowed ones only |
  | 1 | something **new**, that is in no list (or `--plant` was not noticed) |
  | 3 | nothing new, but known **faults** are left. Until 2026-12-29 this was 1 too |
  | 2 | it could not run |

  `--allow-open` turns 3 into 0: a gate against new differences. It still
  prints each fault with its count; "0 new" does not mean "the same as MySQL".
  The verdict on a version comes from the release comparison
  (`scripts/not-worse.sh`), never from `compare.js --allow-open` alone.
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

### Checking numeric comparisons

The previous tolerance accepted `1000000000` and `1000000001` as equal in
an INT or numeric COUNT result. It also missed a last-digit change in a
DECIMAL presented as a JavaScript number. The driver already preserved
the BIGINT and DECIMAL string controls. Comparing both protocols on
0.1.0 and MySQL 8.0.45 confirmed that they returned the full digits for
`1152921504606846976` and its successor and for adjacent DECIMAL values
at scale eight. A separate test caught loss of the same large integers
while constructing prepared parameters in the release check.

For this audit, each pair of answers went through both the comparator
at `6bf85b5` and its replacement. A hidden difference means the previous
comparison returned agreement for an answer the new one flagged. No
such IDs occurred. No answer changed difference category and there
were no stored floating point cases with distinct bits inside tolerance.
This counts answers. It does not count additional cells inside an answer
that already differed.

| Seed | 0.1.0 answers | Repair at `b80289a` | Hidden on either build |
|---|---:|---:|---:|
| 1234 | 76,191 | 77,878 | 0 |
| 1235 | 80,702 | 142,953 | 0 |
| 1236 | 83,507 | 73,388 | 0 |

These counts include the 45 parts below. Three additional reference
probes (`fixed-order`, `fixed-generated`, `warnings`) used aggregates
or conversions internally but returned no qualifying value. The first
reference run of `moments` was repeated with the time zones loaded.
Each timed part had 12 seconds with three jobs. Different speeds give
different sample sizes. All six comparison runs returned 1 for existing
differences against MySQL. Only the numeric comparison rules are under
test here.

`ONEOF=all` ran 21,000 rounds per seed. The counts of reported differences
on 0.1.0 were 4,236, 4,277 and 4,108. On the repair they were 2,713, 2,817
and 2,708. No ID and SQL pair appeared only on the repair.

```
--only alters,datenumbers,dates,ends,fixed-views,fixed-unions,fixed-windows,fixed-json,fixed-times,fixed-counter,fixed-clock,fixed-subqueries,fixed-text,fixed-zones,fixed-values,fixed-bytes,fixed-functions,fixed-syntax,fixed-spellings,fixed-written,fixed-checks,fixed-waits,functions,groups,ignore,isolation,jointypes,json,kept,lax,linked,locks,marks,members,moments,names,nesting,numbers,oneof,params,presets,titles,unions,windows,zones
```

### Which rules can hide a row after a write?

Before the separate verdict, 26 of 84 entries in `known.js` accepted
`wrong` or `digits` for at least one part that checks a table after
writing. The part, SQL pattern and answer shape narrow that set further.
This is the full audit of those 26 entries. A rule in the first two groups
was a possible exemption even when a particular sample never hit it.

| Former scope | Rule ids | Risk or restriction |
| --- | --- | --- |
| Prepared writes in `between` | `prepared-times-in-a-list`, `between-with-null`, `prepared-text-among-numbers` | A predicate in the label could excuse a wrong value in **any** column, or a missing row. |
| Particular cell shapes | `no-date-beside-a-date`, `prepared-decimal-as-text`, `json-last-digit`, `joined-update-reads-own-write`, `database-dropped` | The patterns constrain some values or columns. None identifies the complete set of changed rows and cells. |
| Confirmation required | `mysql-text-by-key`, `mysql-text-by-prefix-key`, `mysql-text-by-hash`, `mysql-range-by-prefix-key`, `mysql-no-pad-index-under-pad-collate`, `mysql-year-zero-under-an-index`, `mysql-range-of-a-bin-char`, `mysql-by-clock-or-by-key`, `prefix-key-and-no-weight` | The generated write labels do not support confirming a table read with another MySQL plan. |
| Other statements or evidence | `mysql-by-plan`, `mysql-keeps-first-outer-row-in-nested-with`, `unique-value-of-two-rows`, `mysql-1030-virtual-update`, `parameter-after-its-table-changed`, `set-read-when-it-runs`, `column-read-when-it-runs`, `settings-not-kept`, `variable-of-a-quotient` | Need an alternative plan, a specific query, a storage error, or a session setting absent from the generated table reads. |

After the change **zero entries apply to a table read after a write**.
No entry was added, removed or edited. The checker still judges the
reply to the write itself, including the affected count, under the
original rules. It records the historical rule for a read only for
diagnosis. A future exception would need evidence for the exact keys,
columns and before and after values, including unchanged cells.

For other planted answers, a useful next gate would fail an excused row
loss, value change, invented answer or refusal unless an independent
MySQL replay demonstrates that exact alternative. A broad predicate
pattern gives no such evidence. Keep display-only changes visible
separately when the underlying value agrees.

In a seed 1234 plant run on 0.1.0 covering `between`, `kept`,
`modes`, `presets` and `titles`, all 1,730 spoils were noticed.
Zero planted table reads were excused. These ten other spoils still
matched rules. The counts below are for that run only.

| Rule | Excused | Proposed failure and reason |
| --- | ---: | --- |
| `parameter-after-its-table-changed` | 3 | Fail a lost row. The precision of LEAST cannot change the number returned by a projection. |
| `having-a-repeated-group` | 1 | Fail an invented empty answer in place of an error. A grouping bug alone cannot establish the columns and rows of an accepted query. |
| `set-read-when-it-runs` | 6 | Fail changed cells, row counts and missing rows unless the exact effect on the session is verified. The SET text cannot prove those effects. |

## check.js

Each feature in `features.js` has a small set of statements and one result:
`same`, `different`, `refused` (nadb does not run it), or `no mysql` (MySQL
refuses it itself). `same` means: same for these statements. For `SHOW` and
`EXPLAIN` only the titles of the columns are compared. Two more: `never`
(refused, and nadb is not going to have it) and `not asked` (it would change
all of the reference server, so only nadb was asked). Without `--against` it
can only say `answered` or `refused`. `--only features` leaves out the drivers.

A new one is a line in `features.js`: `[name, roadmap id or '', statement...]`.
`--coverage` asks MySQL's own help (`mysql.help_topic`) for functions,
statements and types that no line names: there should be none.

## checker.js

Is `nadb check` right about what nadb does not have?

    node check.js NADB --against MYSQL --only features --json /tmp/f.json
    node checker.js ../target/release/nadb /tmp/f.json

It writes every feature into one SQL file, lets `nadb check` read it and holds
the two against each other. It fails when a refused feature is not told, or
without what to do instead, or when one that works is said to need a change.

`--json ../ui/compat.json` is what the console shows. The features are in it
as a group, "MySQL features", only when they were compared with a MySQL.

## access.js

Runs `fixed/access.txt`, a script of several accounts, on both and compares
every answer and the text of every error. `--random 25` makes random grants
instead (tables, columns, through a role) and compares which statements are
refused. It creates and drops the database `w_rows` and accounts named `w_*`,
so it needs an administrator on both: `NADB_USER`, `NADB_PWD`, `MYSQL_USER`,
`MYSQL_PWD`.

## Receipts

**Who says "MySQL does the same" or "MySQL is wrong there" puts a receipt into `receipts/`, in the same commit.** Without one it
counts as a fault of nadb. Add the case to `receipts/cases.js`, run `node receipts.js NADB MYSQL --write "what nadb was built from"`,
with the target MySQL as the second server, and add the three files it changes: `README.md` (the overview, open faults first), `steps.md`
(every step, with both answers) and `answers.json` (the same for the machine). Nobody types them. GitHub runs all of them again every
night and fails if either server answers otherwise. A case that is no difference any more becomes `same`: it stays as a check.

A case claims one of four things, and the run has to bear it out:

| `claim`, `wrong` | |
|---|---|
| `same` | every step has the same answer |
| `differs` | a fault of nadb |
| `differs`, `mysql` | MySQL is wrong: `itself: [[i, j]]` says that MySQL gives in step j what nadb gave in step i, where they differ. Every step that differs needs one |
| `differs`, `neither` | either answer is allowed; `itself` as above |

`--plant` makes each claim and each answer untrue in turn and counts what was not noticed. What the tool cannot see is whether step j
asks the same thing as step i in other words, and whether `why` is a good reason. Read those.

Some of MySQL's faults hang on its plan. A receipt that forces the plan with statistics or a small table may read otherwise on another 8.0.

## matrix.js

It counts; it is no gate. `known.js` is not asked, nothing is excused, and it ends with 0 whatever it found (2: could not run).
`--types A,B` takes some types, `--json FILE` writes every answer that is not equal, `--plant` spoils a tenth of the equal
answers and ends with 1 if one is not noticed. `--write "what nadb was built from"` makes `receipts/matrix.md` anew. It has no
expected counts: a change for the worse shows as a changed file, to whoever reads it. What it does not cover is at the end of that file.
