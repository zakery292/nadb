# GROUP BY and UNION of equal texts with characters without weight: MySQL counts them apart

The second text is '{', a space, a combining accent and a zero-width joiner: equal to '{' (step 3). COUNT(DISTINCT) and GROUP BY with a sort count one, GROUP BY and UNION with a temporary table two.

**Claim: they differ: MySQL is wrong.** Steps that differ: 4, 6. MySQL itself gives nadb's answer of step 4 in step 5. MySQL itself gives nadb's answer of step 6 in step 7.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, o VARCHAR(12) COLLATE utf8mb4_unicode_ci)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '{'), (2, CONVERT(x'7B20CC81E2808D' USING utf8mb4))` | ok, 2 row(s) | ok, 2 row(s) |
| 3 | A | `SELECT x.o = y.o FROM t x, t y WHERE x.id = 1 AND y.id = 2` | 1 | 1 |
| 4 | A | `SELECT COUNT(*) FROM (SELECT o FROM t UNION SELECT o FROM t) q` | 1 | 2 |
| 5 | A | `SELECT COUNT(DISTINCT o) FROM t` | 1 | 1 |
| 6 | A | `SELECT COUNT(*) n, MIN(id) i FROM t GROUP BY o ORDER BY i` | 2, 1 | 1, 1 / 1, 2 |
| 7 | A | `SELECT SQL_BIG_RESULT COUNT(*) n, MIN(id) i FROM t GROUP BY o ORDER BY i` | 2, 1 | 2, 1 |

We have not found this in MySQL's manual; the proof is the run above.
