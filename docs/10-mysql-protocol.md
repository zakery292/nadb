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
| Transactions | `BEGIN`/`COMMIT` accepted; every statement commits on its own. `ROLLBACK` after a write in the transaction is an **error** (the writes are already committed), never a silent success |
| information_schema | `SCHEMATA`, `TABLES`, `COLUMNS`, `STATISTICS`, `TABLE_CONSTRAINTS`, `KEY_COLUMN_USAGE`, `REFERENTIAL_CONSTRAINTS` made from the catalog per query (`crates/nadb-sql/src/infoschema.rs`); `VIEWS`, `TRIGGERS`, `ROUTINES` empty |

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

Failing, and why:

- `ROLLBACK` undoes a transaction (mysql2) and Sequelize's managed transaction
  rolled back on an error: no multi-statement transactions yet.
- Sequelize `upsert()`: `INSERT ... ON DUPLICATE KEY UPDATE` not supported yet.
- Sequelize `sync({ alter: true })`: `ALTER TABLE` not supported yet.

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
- Transactions, `ON DUPLICATE KEY UPDATE`, `ALTER TABLE`, `REPLACE`, views,
  subqueries, `UNION`, `RIGHT JOIN`, window functions.
- Result sets are built in memory (refused past 5 M rows) and travel as JSON
  between the Peacekeeper and the protocol thread.
