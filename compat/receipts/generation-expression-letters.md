# GENERATION_EXPRESSION: MySQL shows letters beyond ASCII wrongly

MySQL reads the bytes of the text as another character set and shows two letters for one, Ã¼ for ü. nadb shows the letter. Step 3 puts the letter back for the two (the bytes of ü read as latin1): then MySQL gives the text nadb gives.

**Claim: they differ: MySQL is wrong.** Steps that differ: 2. MySQL itself gives nadb's answer of step 2 in step 3.

MySQL 8.0.46, nadb built from commit f2c3a63, 2026-12-29T02:00Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (s VARCHAR(9), g INT AS (s IN ('ü', 'a')))` | ok | ok |
| 2 | A | `SELECT GENERATION_EXPRESSION FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND COLUMN_NAME = 'g'` | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) | (`s` in (_utf8mb4\'Ã¼\',_utf8mb4\'a\')) |
| 3 | A | `SELECT REPLACE(GENERATION_EXPRESSION, CONVERT(CAST('ü' AS BINARY) USING latin1), 'ü') FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND COLUMN_NAME = 'g'` | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) | (`s` in (_utf8mb4\'ü\',_utf8mb4\'a\')) |

We have not found this in MySQL's manual; the proof is the run above.
