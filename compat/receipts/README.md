# nadb beside MySQL: the receipts

Each line was run on both databases by `compat/receipts.js`; nobody typed the answers. A line opens every step of its run.

The times are those of the answers on file. They are asked again every night on GitHub, with its own MySQL, and the run fails if one has changed:
[![tests](https://github.com/zakery292/nadb/actions/workflows/tests.yml/badge.svg)](https://github.com/zakery292/nadb/actions/workflows/tests.yml) (the newest run there has this table with its own times).

| What | Result | The step that shows it | nadb | MySQL | Last proven (UTC) |
|---|---|---|---|---|---|
| [A prepared statement keeps the type its value had, also after ALTER TABLE](kept-statement-alter.md) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 | 2026-12-29 00:08, MySQL 8.0.45 |
| [The same after the table was dropped and made again](kept-statement-new-table.md) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 | 2026-12-29 00:08, MySQL 8.0.45 |
| [The same after the table was renamed away](kept-statement-rename.md) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 | 2026-12-29 00:08, MySQL 8.0.45 |
| [Two transfers at the default isolation level lose an update](lost-update-default-level.md) | the same on both | `SELECT SUM(n) FROM t` | 310 | 310 | 2026-12-29 00:08, MySQL 8.0.45 |
| [A date set into a TINYINT: both refuse it, nadb with another error number](date-into-int-error-number.md) | they differ: a fault of nadb, open | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ERROR 1264: Out of range value for column 'a' at row 1 | 2026-12-29 00:08, MySQL 8.0.45 |
| [A date or time set into a BIGINT, DOUBLE or DECIMAL: MySQL stores it as a number, nadb refuses](date-into-bigint-refused.md) | they differ: a fault of nadb, open | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ok, 1 row(s) | 2026-12-29 00:08, MySQL 8.0.45 |
| [FLOAT: nadb shows more digits than MySQL](float-shown-with-more-digits.md) | they differ: a fault of nadb, open | `SELECT a FROM t` | 413491800 | 413492000 | 2026-12-29 00:08, MySQL 8.0.45 |
