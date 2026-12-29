# A prepared statement after SET NAMES: 'a' = 'A' keeps its answer

In MySQL the texts of a prepared statement keep the collation of the PREPARE.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T02:58Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_0900_ai_ci` | ok | ok |
| 2 | A | `PREPARE p FROM "SELECT 'a' = 'A', ? = 'A', COLLATION('a')"` | ok | ok |
| 3 | A | `SET @a = 'a'` | ok | ok |
| 4 | A | `EXECUTE p USING @a` | 1, 1, utf8mb4_0900_ai_ci | 1, 1, utf8mb4_0900_ai_ci |
| 5 | A | `SET NAMES utf8mb4 COLLATE utf8mb4_bin` | ok | ok |
| 6 | A | `EXECUTE p USING @a` | 1, 1, utf8mb4_0900_ai_ci | 1, 1, utf8mb4_0900_ai_ci |

We have not found this in MySQL's manual; the proof is the run above.
