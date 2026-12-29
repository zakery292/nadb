# Two columns swap their names in one ALTER TABLE

Every name of an ALTER is read as it was before the statement. nadb went clause by clause: it refused a swap, and did what MySQL refuses (step 3).

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.46, nadb built from commit 6a7f79c, 2026-12-29T01:47Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(9))` | ok | ok |
| 2 | A | `ALTER TABLE t RENAME COLUMN a TO b, RENAME COLUMN b TO a` | ok | ok |
| 3 | A | `ALTER TABLE t ADD COLUMN c INT, RENAME COLUMN c TO d` | ERROR 1054: Unknown column 'c' in 't' | ERROR 1054: Unknown column 'c' in 't' |
| 4 | A | `SELECT GROUP_CONCAT(COLUMN_NAME, DATA_TYPE ORDER BY ORDINAL_POSITION) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE()` | idint,bint,avarchar | idint,bint,avarchar |

We have not found this in MySQL's manual; the proof is the run above.
