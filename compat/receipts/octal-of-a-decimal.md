# OCT(9.5), BIN(n) of a number with a fraction: cut, not rounded

nadb rounded a DECIMAL first (12 for 11) until 29 December 2026, and past 64 bits it wrapped or gave the digits as they were. CONV had it right. Our tests gave integers to OCT and BIN.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T09:09Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `SELECT OCT(9.5), BIN(9.6), OCT(9.6e0), BIN(-1.5), OCT(18446744073709551616), OCT(1e20), BIN(3)` | 11, 1001, 11, 1111111111111111111111111111111111111111111111111111111111111111, 1777777777777777777777, 1, 11 | 11, 1001, 11, 1111111111111111111111111111111111111111111111111111111111111111, 1777777777777777777777, 1, 11 |
| 2 | A | `SELECT CONV('', 10, 8), OCT('')` | null, null | null, null |

We have not found this in MySQL's manual; the proof is the run above.
