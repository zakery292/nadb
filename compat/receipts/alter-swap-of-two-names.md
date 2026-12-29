# Two columns that swap their names in one ALTER TABLE: refused

MySQL reads every name of an ALTER as it was before the statement. nadb goes clause by clause, so it refuses a swap, and does what MySQL refuses (step 3).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 2, 3, 4.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(9))` | ok | ok |
| 2 | A | `ALTER TABLE t RENAME COLUMN a TO b, RENAME COLUMN b TO a` | ERROR 1060: Duplicate column name 'b' | ok |
| 3 | A | `ALTER TABLE t ADD COLUMN c INT, RENAME COLUMN c TO d` | ok | ERROR 1054: Unknown column 'c' in 't' |
| 4 | A | `SELECT GROUP_CONCAT(COLUMN_NAME, DATA_TYPE ORDER BY ORDINAL_POSITION) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE()` | idint,aint,bvarchar,dint | idint,bint,avarchar |

We have not found this in MySQL's manual; the proof is the run above.
