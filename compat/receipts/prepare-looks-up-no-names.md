# PREPARE of a statement with an unknown column is taken

MySQL refuses the PREPARE, nadb each EXECUTE. (An unknown table is refused at the PREPARE by both.)

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T04:47Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `PREPARE p FROM 'SELECT * FROM nowhere'` | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist | ERROR 1146: Table 'nadb_receipt.nowhere' doesn't exist |
| 2 | A | `EXECUTE p` | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE | ERROR 1243: Unknown prepared statement handler (p) given to EXECUTE |
| 3 | A | `prepare q: SELECT nope` | ok | ERROR 1054: Unknown column 'nope' in 'field list' |

We have not found this in MySQL's manual; the proof is the run above.
