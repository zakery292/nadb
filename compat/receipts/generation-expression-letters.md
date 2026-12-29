# GENERATION_EXPRESSION: MySQL shows letters beyond ASCII wrongly

MySQL reads the bytes of the text as another character set and shows two letters for one. nadb shows the letter.

**Claim: they differ: MySQL is wrong.** Steps that differ: 2.

MySQL 8.0.46, nadb built from commit b3c10b4, 2026-12-29T00:16Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (s VARCHAR(9), g INT AS (s IN ('ü', 'a')))` | ok | ok |
| 2 | A | `SELECT GENERATION_EXPRESSION FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'nadb_receipt' AND COLUMN_NAME = 'g'` | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) | (`s` in (_utf8mb4\'Ã¼\',_utf8mb4\'a\')) |

We have not found this in MySQL's manual; the proof is the run above.
