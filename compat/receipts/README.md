# nadb beside MySQL: the receipts

Each line was run on both databases by `compat/receipts.js`; nobody typed the answers. A line opens every step of its run.

| What | Result | The step that shows it | nadb | MySQL |
|---|---|---|---|---|
| [A prepared statement keeps the type its value had, also after ALTER TABLE](kept-statement-alter.md) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |
| [The same after the table was dropped and made again](kept-statement-new-table.md) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |
| [The same after the table was renamed away](kept-statement-rename.md) | the same on both | `SELECT id, v, hit FROM t ORDER BY id` | 1, 7, 1 / 2, 007, 1 | 1, 7, 1 / 2, 007, 1 |
| [Two transfers at the default isolation level lose an update](lost-update-default-level.md) | the same on both | `SELECT SUM(n) FROM t` | 310 | 310 |
| [A date set into an INT: refused by both, with another number](date-into-int-error-number.md) | they differ: a fault of nadb, open | `UPDATE t SET a = c` | ERROR 1265: Data truncated for column 'a' at row 1 | ERROR 1264: Out of range value for column 'a' at row 1 |
| [FLOAT: nadb shows more digits than MySQL](float-shown-with-more-digits.md) | they differ: a fault of nadb, open | `SELECT a FROM t` | 413491800 | 413492000 |
