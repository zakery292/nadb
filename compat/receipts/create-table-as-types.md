# CREATE TABLE ... AS SELECT makes columns of other types: TEXT for a number, a time or a VARCHAR

We called the type of a computed column a matter of the answer only. It is stored: a new table has it for good. A TEXT column sorts and compares as text (step 5: 10 before 9). Without rows, whole numbers become TEXT as well.

**Claim: they differ: a fault of nadb, open.** Steps that differ: 3, 5, 8, 10, 13.

MySQL 8.0.45, nadb built from commit 8947f3b, 2026-12-29T00:41Z. Made by `compat/receipts.js`, not by hand.

| | Session | Sent | nadb | MySQL |
|---|---|---|---|---|
| 1 | A | `CREATE TABLE t (id INT PRIMARY KEY, i INT, u INT UNSIGNED, m DECIMAL(9,2), s VARCHAR(9), tm TIME, t3 TIME(3), d DATE)` | ok | ok |
| 2 | A | `CREATE TABLE a AS SELECT i + 1 plus, COUNT(*) n, m * 2 twice, CONCAT(s, 1) joined, NULL nothing FROM t GROUP BY id` | ok | ok |
| 3 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'a' ORDER BY ORDINAL_POSITION` | plus, text / n, text / twice, decimal(65,2) / joined, text / nothing, text | plus, bigint / n, bigint / twice, decimal(10,2) / joined, varchar(11) / nothing, binary(0) |
| 4 | A | `INSERT INTO a (plus) VALUES (9), (10)` | ok, 2 row(s) | ok, 2 row(s) |
| 5 | A | `SELECT plus FROM a ORDER BY plus` | 10 / 9 | 9 / 10 |
| 6 | A | `INSERT INTO t VALUES (1, 1, 1, 1.5, 'x', '10:00:00', '10:00:00.5', '2024-01-01')` | ok, 1 row(s) | ok, 1 row(s) |
| 7 | A | `CREATE TABLE b AS SELECT u + 1 plus, COALESCE(u, 1) either, SUM(i) total, AVG(i) mean, CONCAT(s, 1) joined, LENGTH(s) len, i = 1 same, COALESCE(tm, '1:0') tm_or, COALESCE(d, 20240915) d_or FROM t GROUP BY id` | ok, 1 row(s) | ok, 1 row(s) |
| 8 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'b' ORDER BY ORDINAL_POSITION` | plus, bigint / either, bigint / total, decimal(65,0) / mean, decimal(65,4) / joined, text / len, bigint / same, bigint / tm_or, text / d_or, text | plus, int unsigned / either, int / total, decimal(32,0) / mean, decimal(14,4) / joined, varchar(11) / len, int / same, int / tm_or, varchar(10) / d_or, varchar(10) |
| 9 | A | `CREATE TABLE c AS SELECT tm FROM t UNION SELECT t3 FROM t` | ok, 2 row(s) | ok, 2 row(s) |
| 10 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'c'` | tm, text | tm, time(3) |
| 11 | A | `SET @n = 1.5` | ok | ok |
| 12 | A | `CREATE TABLE d AS SELECT @n v, @n + 1 w` | ok, 1 row(s) | ok, 1 row(s) |
| 13 | A | `SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'd' ORDER BY ORDINAL_POSITION` | v, decimal(65,1) / w, decimal(65,1) | v, decimal(65,30) / w, decimal(65,30) |

We have not found this in MySQL's manual; the proof is the run above.
