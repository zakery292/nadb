# PREPARE of a statement with an unknown column or table is taken

MySQL refuses the PREPARE, nadb each EXECUTE. A program that prepares to find out whether a table is there is told yes.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 1, 2, 3.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `PREPARE p FROM 'SELECT * FROM nowhere'` | ok | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist |
| 2 | A | `EXECUTE p` | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE |
| 3 | A | `prepare q: SELECT nope` | ok | ERROR 1054: Unknown column 'nope' in 'field list' |

We have not found this in MySQL's manual; the proof is the run above.
