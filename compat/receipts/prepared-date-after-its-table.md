# After a change of its own table a date parameter stays a date, if the value can be read as one

MySQL prepares the statement again after any change of a table it names. The type of the parameter then stays what it was for 2024-5-6 and for the number 20240506; b-7, which is no date, goes in as it was sent.

**Claim: the same on both.** Steps that differ: none.

MySQL 8.0.45, nadb built from commit 1533ac9 (same program code as c2d20f1), 2026-12-29T07:44Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-05-05'), (2, NULL)` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `prepare a: SELECT id, COALESCE(d, ?) x FROM t ORDER BY id` | ok | ok |
| 4 | A | `prepare b: SELECT id, COALESCE(d, ?) x FROM t ORDER BY id` | ok | ok |
| 5 | A | `prepare c: SELECT id, COALESCE(d, ?) x FROM t ORDER BY id` | ok | ok |
| 6 | B | `ALTER TABLE t ADD COLUMN z INT` | ok | ok |
| 7 | A | `execute a ["2024-5-6"]` | 1, 2024-05-05 / 2, 2024-05-06 | 1, 2024-05-05 / 2, 2024-05-06 |
| 8 | A | `execute b [20240506]` | 1, 2024-05-05 / 2, 2024-05-06 | 1, 2024-05-05 / 2, 2024-05-06 |
| 9 | A | `execute c ["b-7"]` | 1, 2024-05-05 / 2, b-7 | 1, 2024-05-05 / 2, b-7 |

We have not found this in MySQL's manual; the proof is the run above.
