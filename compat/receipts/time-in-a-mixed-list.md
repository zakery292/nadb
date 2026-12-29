# TIME IN (column, '10:0'): nadb loses rows

nadb answers `tm IN (s, '10:0')` otherwise than its own `tm = s OR tm = '10:0'` (step 4). We had this as accepted, as "documented".

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, tm TIME, s VARCHAR(30))` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '10:00:00', '9:30'), (2, '11:00:00', '10:0'), (3, '09:30:00', '09:30:00')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT id FROM t WHERE tm IN (s, '10:0') ORDER BY id` | 3 | 1 / 3 |
| 4 | A | `SELECT id FROM t WHERE tm = s OR tm = '10:0' ORDER BY id` | 1 / 3 | 1 / 3 |

We have not found this in MySQL's manual; the proof is the run above.
