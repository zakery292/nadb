# JSON_TYPE says DOUBLE for a DECIMAL

The digits themselves are kept (step 2).

**Claim: they differ: a fault of nadb, open.** Steps that differ: 1.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT JSON_TYPE(CAST(1.5 AS JSON))` | DOUBLE | DECIMAL |
| 2 | A | `SELECT CAST(JSON_ARRAY(12345678901234567890.123456789) AS CHAR)` | [12345678901234567890.123456789] | [12345678901234567890.123456789] |

We have not found this in MySQL's manual; the proof is the run above.
