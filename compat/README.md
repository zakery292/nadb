# compat: nadb next to MySQL

Each of these takes a nadb and a MySQL (8.0) and measures; none guesses.
`npm install` here first (Node 20 or later).

| | |
|---|---|
| `node compare.js NADB MYSQL` | Random and fixed statements on both, every answer side by side. About a minute and a half |
| `node check.js NADB --against MYSQL` | A list: what drivers do, and the features of MySQL. About ten seconds |
| `node bank.js NADB[,NADB...]` | Money moved between accounts by many connections, checked against a ledger; one run that has to go wrong |
| `node receipts.js NADB MYSQL` | The proof of every "MySQL does that too": one table in [receipts](receipts/README.md) |
| `node particledb.js NADB MYSQL` | The single-client faults Jepsen found in another new database (ParticleDB 1.1.4), asked here |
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
- A difference prints its statement and a line such as `--repeat
  numbers/7/3.41`, which makes the tables again and asks that one thing. In
  one round a seed always gives the same statements; how many rounds fit in
  the time depends on the machine.
- `known.js` names differences by reason. **Accepted** ones are documented, or
  MySQL's own answer is the odd one. **Open** ones are defects with a name:
  counted in one line each, and the run still ends with 1. `--allow-open` ends
  with 0 when nothing but open ones is left, to catch only what is new.
  Take an entry out when its defect is fixed; do not widen one to get a
  quiet run.
- `--plant` spoils about every tenth right answer (a value, a row, an error)
  and counts what was not noticed, or would pass as known.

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
