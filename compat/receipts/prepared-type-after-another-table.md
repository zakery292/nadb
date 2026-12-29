# A change of another table leaves the types of a prepared statement alone

Older versions of nadb took the value as it was sent as soon as any table had changed between the prepare and the run, so that this DELETE found nothing.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare del: DELETE FROM t WHERE COALESCE(d, ?) = '2024-05-06'` | ok | ok |
| 4 | B | `CREATE TABLE u (id INT)` | ok | ok |
| 5 | A | `execute del ["2024-5-6"]` | ok, 1 row(s) | ok, 1 row(s) |
| 6 | A | `SELECT id FROM t ORDER BY id` | 1 | 1 |

We have not found this in MySQL's manual; the proof is the run above.
