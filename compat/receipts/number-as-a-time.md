# MINUTE of COALESCE(number, text): NULL where MySQL gives 59

MySQL takes a text, cut to the largest time 838:59:59.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 1.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT EXTRACT(MINUTE FROM COALESCE(19990731, '20240915')), HOUR('19990731')` | null, 838 | 59, 838 |

We have not found this in MySQL's manual; the proof is the run above.
