# SUM over a range that hangs on the outer row (t.y >= o.x): MySQL gives NULL for rows that have values

MySQL plans the range by the index anew for each outer row. Here it gives NULL for every row after the first, or for all; without the index it gives the sums, as nadb. Step 7 is the sum for o.x = 3. It needs a table that is still open since it was made: after FLUSH TABLE the same statement is right (step 9). Why is not known. Ubuntu makes its own build of 8.0.46, which is right from the start, with the same EXPLAIN and as many rows read; the settings that differ do not make it (tried).

**Claim: they differ: MySQL is wrong, in some of its builds.** Steps that differ: 3, 5. MySQL itself gives nadb's answer of step 3 in step 4. MySQL itself gives nadb's answer of step 5 in step 6.

MySQL 8.0.45, nadb built from commit 157cf1a, 2026-12-29T06:29Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, KEY (y, x)) STATS_AUTO_RECALC=0` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, 0, 2), (2, NULL, 2), (3, NULL, 0), (4, 3, 3), (5, 1, 2), (6, 4, 2), (7, 3, 0), (8, 4, 3), (9, 1, 1), (10, 1, 2)` | ok, 10 row(s) | ok, 10 row(s) |
| 3 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY 1` | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 | 1, 15 / 2, null / 3, null / 4, null / 5, null / 6, null / 7, null / 8, null / 9, null / 10, null |
| 4 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t IGNORE INDEX (y) WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY 1` | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 |
| 5 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY o.y, o.x` | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null | 3, null / 7, null / 9, null / 2, null / 1, null / 5, null / 10, null / 6, null / 4, null / 8, null |
| 6 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t IGNORE INDEX (y) WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY o.y, o.x` | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null | 3, null / 7, 6 / 9, 15 / 2, null / 1, 15 / 5, 15 / 10, 15 / 6, null / 4, 6 / 8, null |
| 7 | A | `SELECT SUM(y) FROM t WHERE x IS NOT NULL AND y >= 3` | 6 | 6 |
| 8 | A | `FLUSH TABLE t` | ok | ok |
| 9 | A | `SELECT o.id, (SELECT SUM(t.y) FROM t WHERE t.x IS NOT NULL AND t.y >= o.x) v FROM t o ORDER BY 1` | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 | 1, 15 / 2, null / 3, null / 4, 6 / 5, 15 / 6, null / 7, 6 / 8, null / 9, 15 / 10, 15 |

We have not found this in MySQL's manual; the proof is the run above.
