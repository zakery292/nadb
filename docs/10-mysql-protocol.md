# 10 — MySQL wire protocol and driver compatibility

Status: first version, 2026-12-27.

## What it is

`nadb serve ... --mysql HOST:PORT` opens a MySQL protocol port on that node.
Any node can have one: each MySQL connection gets its own connection to the
Peacekeeper over the internal client protocol and follows it across leader
changes, like the CLI does. Code: `crates/nadb/src/mysql.rs`.

| Area | State |
|---|---|
| Handshake | protocol 10, `mysql_native_password` advertised, any credentials accepted (users and grants: doc 06, not built) |
| TLS | not offered; a client that insists is refused with an error |
| COM_QUERY | text result sets; several statements per query (MULTI_STATEMENTS) |
| Prepared statements | COM_STMT_PREPARE / EXECUTE / CLOSE / RESET / SEND_LONG_DATA; parameters are bound into the text as literals, rows answer in the binary format |
| COM_PING, COM_INIT_DB, COM_QUIT, COM_RESET_CONNECTION | yes |
| COM_CHANGE_USER | refused |
| Errors | MySQL codes and SQLSTATEs for the cases drivers branch on: 1062 duplicate key, 1146 no table, 1054 no column, 1048 NOT NULL, 1064 syntax, 1235 not supported |
| FOUND_ROWS | honoured: UPDATE reports rows matched when the client asks |
| Session | `USE`, `SET` (accepted; `autocommit` tracked), `LAST_INSERT_ID()`, `DATABASE()`, `@@variables` answered on the connection |
| Transactions | real: see below. `BEGIN`/`START TRANSACTION`, `COMMIT`, `ROLLBACK`, `SET autocommit = 0/1` |
| Foreign keys | enforced (doc 04): 1452 for a child without its parent, 1451 for a parent with children under RESTRICT / NO ACTION; CASCADE and SET NULL on delete and update, 15 levels deep. `SET FOREIGN_KEY_CHECKS = 0` turns checks off for the connection, as in MySQL; restore loads that way, as dumps do |
| information_schema | `SCHEMATA`, `TABLES`, `COLUMNS`, `STATISTICS`, `TABLE_CONSTRAINTS`, `KEY_COLUMN_USAGE`, `REFERENTIAL_CONSTRAINTS` made from the catalog per query (`crates/nadb-sql/src/infoschema.rs`); `VIEWS`, `TRIGGERS`, `ROUTINES` empty |

## Transactions

Kept on the Peacekeeper (`server.rs`, `Tx`). A transaction's writes collect
in its own batch; its statements read through that batch, so it sees its own
writes and nobody else does until COMMIT. Every read of shared state inside
the transaction (point reads with the value seen, scanned pages with a hash)
is recorded. COMMIT runs when everything before it is applied, reads them
all again, and writes the batch as one log entry only if nothing changed:
otherwise it fails with 1213 (SQLSTATE 40001) and the transaction is rolled
back, which drivers and ORMs already retry. This is optimistic and
serializable: no lost updates, no write skew. It aborts some interleavings
that MySQL would serialize by waiting on row locks; it never blocks.

- Auto-increment ids handed out inside open transactions are reserved, so
  concurrent inserting transactions do not collide on ids.
- A schema change since BEGIN fails the COMMIT; CREATE/DROP inside a
  transaction is refused.
- A leader change drops open transactions: the next statement answers 1213
  "transaction lost". A transaction idle for 10 minutes is rolled back; a
  client that disconnects mid-transaction has it rolled back at once.

`compat/bank.js`: 16 connections move money between 20 accounts for 20 s
(3,103 commits, 4,745 conflicts retried) and, in a second run, with the
Peacekeeper killed 8 s in and restarted 6 s later (2,234 commits, 5 commits
with unknown outcome): the total was exact both times.

## Measured compatibility

`compat/check.js` runs a fixed list of things applications do through mysql2
and Sequelize (`npm install` in `compat/`, then
`node check.js HOST:PORT [--json out.json] [--against MYSQL_HOST:PORT --user U]`).
With `--against`, each check must also give the same result as a real MySQL.
The percentages cover only the checks on the list.

First run, 2026-12-27, local 2-data + witness cluster:

| Group | Passed |
|---|---|
| mysql2 | 26 / 27 (96.3 %) |
| Sequelize | 20 / 23 (87.0 %) |

Same day, after transactions, `ON DUPLICATE KEY UPDATE`, foreign keys and
the review fixes (the list grew by 6 checks):

| Group | Passed |
|---|---|
| mysql2 | 31 / 31 (100 %) |
| Sequelize | 22 / 23 (95.7 %) |

Failing: Sequelize `sync({ alter: true })` (`ALTER TABLE` not supported yet).

## Known gaps (open)

- **Comparisons ignore the collation.** `eval::compare` folds case and
  accents and ignores trailing spaces for all text, so a `utf8mb4_bin` column
  compares case-insensitively in WHERE, and a NO PAD collation still ignores
  trailing spaces. Index reads now agree with full scans in every case
  (they never narrow on binary-collated text), but both differ from MySQL
  for binary collations. Fix sketch: give comparisons the column's TextMode
  when one side is a column. Found by review of 36f73b5.
- No user accounts, password checks or grants (doc 06).
- No TLS.
- `ALTER TABLE`, views,
  subqueries, `UNION`, `RIGHT JOIN`, window functions.
- Result sets are built in memory (refused past 5 M rows) and travel as JSON
  between the Peacekeeper and the protocol thread.
