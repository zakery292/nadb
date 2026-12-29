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
| `scripts/not-worse.sh OLD NEW MYSQL_PORT` | Before every release, from the top folder: is the new program worse anywhere than the public one, by MySQL's measure? Runs the two below and gives one exit code: 0 no, 1 yes, 2 not measured, which is no pass. It starts the nodes itself. Set `OUT` to a new directory in an existing parent without symbolic links, or omit it for a temporary directory |
| `node not-worse.js OLD NEW MYSQL_PORT` | 26,214 made-up expressions (`not-worse.txt`) as a generated column, `CHECK`, key, `SELECT`, `DELETE` and prepared. Told are the answers where the old one agrees with MySQL and the new one does not. MySQL receives every case. The final line compares both programs with MySQL for each form in each mode, including shared mistakes. Kept statements run in groups of at most 800 SQL texts, each text on one connection across both modes |
| `node value-order.js OLD_PORT NEW_PORT MYSQL_PORT` | Kept `DELETE` statements given values of 14 kinds around changes of the same table and another table, plus pairs of values replayed across a change for five expressions involving `NULLIF` of a TIME. The check fails on extra deletions and on every new difference where the old program and MySQL agree, including refusals and too few deletions. See [release checks](../docs/13-setup.md#6-making-a-release) for named exceptions |
| `node access.js NADB MYSQL` | Accounts, roles and grants: who may do and see what. About ten seconds |
| `node rows.js NADB` | Row policies and signed tokens: each way a token comes, attacks on it, pools, and every form of a query, rights that change under an open transaction, and a large table against one with only the allowed rows. `--http HOST:PORT[,HOST:PORT]`: the HTTP API of these nodes too. About a minute |
| `npm test` | Tests of the tools themselves; needs no server |

Addresses are `HOST:PORT`. Passwords are taken from the environment only:
`NADB_USER`, `NADB_PWD`, `MYSQL_PWD`, and for `compare.js` `NADB`, `MYSQL`,
`MYSQL_USER` too. Both tools work in the database `compat` (`--db NAME`) and
**drop their tables there**. Give two runs at once two names.

## compare.js

`parts/` makes the statements, `fixed/*.sql` are written by hand. All tables
and rows are made up. `node compare.js --list` shows the parts and the known
differences; `--help` shows the options.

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
- `--plant` spoils about every tenth right answer (a value, a row, an error)
  and counts what was not noticed, or would pass as allowed or as a known fault.

What it cannot see: a statement both refuse, a mistake both make, and whatever
no part asks about.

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
and add the two files it makes. They hold what was sent, what each server answered, and MySQL's version; nobody types them. GitHub runs all
of them again every night, on its own MySQL, and fails if either server answers otherwise.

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
