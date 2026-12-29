# GREATEST(d, 5), LAST_DAY of a TIME, and a sum over rows of which some are dates and some numbers

GREATEST(d, 5): MySQL reads 5 as a date and gives d, nadb compares texts and gives 5. A TIME as a date is that of today in MySQL, 2010 for 10:00:00 in nadb. AVG(IF(.., d, 6)) OVER () is a DOUBLE with four digits shown in MySQL (and takes 2024 for the date, where the same AVG without OVER takes 20240101); with a TIME in the place of 6 MySQL adds DATETIMEs, nadb 2024. A fault of nadb, open.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 4, 5, 6.

MySQL 8.0.45, nadb built from the commit that adds this receipt, 2026-12-29T08:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, d DATE, tm TIME)` | ok | ok |
| 2 | A | `INSERT INTO t VALUES (1, '2024-01-01', '10:00:00'), (2, '2024-01-02', '00:05:00'), (3, '2023-01-01', '00:00:01')` | ok, 3 row(s) | ok, 3 row(s) |
| 3 | A | `SELECT GREATEST(d, 5), LEAST(d, 5) FROM t ORDER BY id` | 5, 2024-01-01 / 5, 2024-01-02 / 5, 2023-01-01 | 2024-01-01, 2024-01-01 / 2024-01-02, 2024-01-02 / 2023-01-01, 2023-01-01 |
| 4 | A | `SELECT LAST_DAY(tm) = LAST_DAY(CURDATE()) a, CAST(tm AS YEAR) = YEAR(CURDATE()) b FROM t ORDER BY id` | null, 0 / null, 0 / null, 0 | 1, 1 / 1, 1 / 1, 1 |
| 5 | A | `SELECT id, AVG(IF(id = 1, d, 6)) OVER () a FROM t` | 1, 678.6666666666666 / 2, 678.6666666666666 / 3, 678.6666666666666 | 1, 678.6667 / 2, 678.6667 / 3, 678.6667 |
| 6 | A | `SELECT AVG(IF(id = 1, d, 6)) a FROM t` | 6746704.333333333 | 6746704.3333 |

We have not found this in MySQL's manual; the proof is the run above.
