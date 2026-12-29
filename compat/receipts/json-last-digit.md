# A number in a JSON text: MySQL reads 25e119 as its neighbour

The same number, given to JSON as a DOUBLE instead of as text, comes out as nadb has it.

**Claim: they differ: MySQL is wrong.** Steps that differ: 1. MySQL itself gives nadb's answer of step 1 in step 2.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T01:04Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT CAST(CAST('25e119' AS JSON) AS CHAR), CAST(CAST('18446744073719551615' AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.4999999999999998e120, 1.8446744073719554e19 |
| 2 | A | `SELECT CAST(CAST(25e119 AS JSON) AS CHAR), CAST(CAST(18446744073719551615e0 AS JSON) AS CHAR)` | 2.5e120, 1.844674407371955e19 | 2.5e120, 1.844674407371955e19 |

We have not found this in MySQL's manual; the proof is the run above.
