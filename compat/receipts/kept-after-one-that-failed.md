# A kept statement that failed, then ran with a number, reads the text after it as a number

MySQL lets go of the parameter's type at the first execution after a change only. When the one before had failed (step 8), nadb did so at the second as well, and step 12 found the texts that are "A", not those that are 0 as numbers.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T03:20Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE p (id INT PRIMARY KEY, v VARCHAR(20))` | ok | ok |
| 2 | A | `INSERT INTO p VALUES (1, '7'), (2, ''), (3, 'A')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SET optimizer_switch = 'derived_condition_pushdown=off'` | ok | ok |
| 4 | A | `prepare s: SELECT id FROM p WHERE v = ? ORDER BY id` | ok | ok |
| 5 | A | `execute s ["A"]` | 3 | 3 |
| 6 | A | `ALTER TABLE p RENAME COLUMN v TO w` | ok | ok |
| 7 | A | `SELECT 1` | 1 | 1 |
| 8 | A | `execute s ["A"]` | ERROR 1054: Unknown column 'v' in 'where clause' | ERROR 1054: Unknown column 'v' in 'where clause' |
| 9 | A | `ALTER TABLE p RENAME COLUMN w TO v` | ok | ok |
| 10 | A | `ALTER TABLE p MODIFY v VARCHAR(21)` | ok | ok |
| 11 | A | `execute s [7]` | 1 | 1 |
| 12 | A | `execute s ["A"]` | 2 / 3 | 2 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
