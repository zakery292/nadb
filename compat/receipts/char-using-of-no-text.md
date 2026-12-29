# CHAR(n USING utf8mb4) of bytes that are no text: nadb does not warn, and gives NULL without strict mode too

In strict mode both give NULL. Without it MySQL gives the part before those bytes. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 2, 4.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T08:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT HEX(CHAR(65, 200 USING utf8mb4)) v` | null | null |
| 2 | A | `SHOW WARNINGS` | (no rows) | Warning, 1300, Invalid utf8mb4 character string: 'C8' |
| 3 | A | `SET sql_mode = ''` | ok | ok |
| 4 | A | `SELECT HEX(CHAR(65, 200 USING utf8mb4)) v` | null | 41 |

We have not found this in MySQL's manual; the proof is the run above.
