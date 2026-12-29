# MINUTE of COALESCE with a number and a text

The text branch gives the expression its type. The value is clipped to the largest time 838:59:59.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from 9fe9c59, 2026-12-29T15:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT EXTRACT(MINUTE FROM COALESCE(19990731, '20240915')), HOUR('19990731')` | 59, 838 | 59, 838 |

We have not found this in MySQL's manual; the proof is the run above.
