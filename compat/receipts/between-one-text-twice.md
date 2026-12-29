# BETWEEN 'x' AND 'x' on a DATETIME is an error, BETWEEN 'x' AND 'y' is not

With the same constant twice MySQL makes = of it, and = refuses a text that is no date. A range of two texts, NOT BETWEEN and a list of several find nothing instead. An UPDATE or DELETE in strict mode is refused in each case.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit b3c10b4, 2026-12-29T00:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATETIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2026-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 3 | A | `SELECT id FROM t WHERE d = '1'` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 4 | A | `SELECT id FROM t WHERE d BETWEEN '1' AND '1'` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 5 | A | `SELECT id FROM t WHERE d BETWEEN '1' AND '2'` | (no rows) | (no rows) |
| 6 | A | `SELECT id FROM t WHERE d NOT BETWEEN '1' AND '1'` | 1 | 1 |
| 7 | A | `SELECT id FROM t WHERE d IN ('1')` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 8 | A | `SELECT id FROM t WHERE d IN ('1', '2')` | (no rows) | (no rows) |
| 9 | A | `SELECT id FROM t WHERE (d, id) = ('1', 1)` | ERROR 1525: Incorrect DATETIME value: '1' | ERROR 1525: Incorrect DATETIME value: '1' |
| 10 | A | `DELETE FROM t WHERE d BETWEEN '1' AND '2'` | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 |
| 11 | A | `DELETE FROM t WHERE d IN ('1', '2')` | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 | ERROR 1292: Incorrect datetime value: '1' for column 'd' at row 1 |
| 12 | A | `SELECT * FROM t` | 1, 2026-01-01 00:00:00 | 1, 2026-01-01 00:00:00 |

We have not found this in MySQL's manual; the proof is the run above.
