# What a prepared SET changes in the session stays; its own texts keep the collation of the prepare

nadb put the collation of before the EXECUTE back afterwards, also when the statement itself had set it (step 4 said 1). COLLATION(...) in step 8 is that of the prepare, @@collation_connection the one of now.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T04:47Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `PREPARE p FROM 'SET NAMES utf8mb4 COLLATE utf8mb4_bin'` | ok | ok |
| 3 | A | `EXECUTE p` | ok | ok |
| 4 | A | `SELECT 'A' = 'a', @@collation_connection` | 0, utf8mb4_bin | 0, utf8mb4_bin |
| 5 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 6 | A | `PREPARE q FROM 'SELECT COLLATION(''a''), @@collation_connection'` | ok | ok |
| 7 | A | `SET collation_connection = utf8mb4_general_ci` | ok | ok |
| 8 | A | `EXECUTE q` | utf8mb4_0900_ai_ci, utf8mb4_general_ci | utf8mb4_0900_ai_ci, utf8mb4_general_ci |
| 9 | A | `prepare s: SET collation_connection = utf8mb4_bin, @a = COLLATION('a'), @b = @@collation_connection` | ok | ok |
| 10 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 11 | A | `execute s []` | ok | ok |
| 12 | A | `SELECT @a, @b, @@collation_connection` | utf8mb4_general_ci, utf8mb4_0900_ai_ci, utf8mb4_bin | utf8mb4_general_ci, utf8mb4_0900_ai_ci, utf8mb4_bin |

We have not found this in MySQL's manual; the proof is the run above.
