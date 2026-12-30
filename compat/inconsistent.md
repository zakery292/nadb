# Where MySQL's answer depends on how it is asked

The release and nightly checks print these differences separately. They remain differences in the scoreboard.
Run `node inconsistent.js NADB_PORT MYSQL_PORT` on the test servers to check the recorded answers.
The DATE predicate runs in 15 ways and two SQL modes. The timestamp sorts run on MySQL 9.7.4 in strict mode.

- A change to a recorded MySQL answer requires review. A different nadb sort order, rank or refusal fails the check.
- The DATE predicate also checks the rows after each write. A refusal (1235) counts as a nadb fault and must leave every row unchanged.
- `oneof-check.js` identifies each query by seed, round and exact SQL. For the DATE predicate it requires the recorded refusal.
  For the sorts it requires the exact version, both engines' rows, column names and types.

## Timestamp constants and BIT sort keys

On MySQL 9.7.4 the unsorted `HEX(CASE ... END)` values and the sorted rows disagree.
The fixture has six rows. The timestamp is `2024-05-06 00:00:00`, whose text starts with byte `32` in hex.
The other arm returns one byte or NULL. Sorting these binary strings puts NULL first and gives identical timestamps equal rank.

| Seed and round | Unsorted keys in ID order | MySQL 9.7.4 | nadb |
|---|---|---|---|
| 1235 / 3473.0 | timestamp, 37, timestamp, 78, timestamp, NULL | IDs 6, 1, 2, 3, 4, 5 | IDs 6, 1, 3, 5, 2, 4 |
| 1235 / 10832.0 | 00, timestamp, 07, timestamp, 0A, timestamp | Ranks 1, 5, 2, 3, 4, 5 | Ranks 1, 4, 2, 4, 3, 4 |

Selecting the first sort key as an alias and ordering by that alias also changed the first byte of the displayed
timestamp from `32` to `78` on MySQL 9.7.4. The check measures the bytes before sorting and compares the two
original queries separately. The Rust test also checks grouping, minimum and maximum in both arm orders.

## case-bit-date-constant

A `CASE` (or `IF`) of a `DATE'...'` constant and a `BIT` column, compared with a text. MySQL 8.0.45, 8.0.46 and 8.4.13, last
measured 2026-12-30. **MySQL 9.7.4 has it right:** 1, 2, 3, 5 in all 15 ways. The table is that of `parts/oneof.js` (seed 1235, round 16369), written out in `inconsistent.js`.

    CASE WHEN g = 1 THEN DATE'2024-05-06' WHEN id > 4 THEN b ELSE b END <= '7.0'

| MySQL asked | Rows |
|---|---|
| read forwards; prepared; `UPDATE` and `DELETE` | 1, 2 |
| read backwards | 2, 5 |
| one row at a time; by a key; from a derived table | 1, 2, 3, 5 |

**Expected: 1, 2, 3, 5.** From the rules, not from a vote among the three:

1. The manual, [Flow Control Functions](https://dev.mysql.com/doc/refman/8.0/en/flow-control-functions.html): the type of a `CASE` "is
   the aggregated type of all result values"; not all are BIT and not all are temporal, so "For all other type combinations, the
   result is VARCHAR." (That page does not name DATE with BIT; this is our reading of it.) MySQL's own `CREATE TABLE ... AS SELECT`
   says `varbinary(10)`.
2. The manual, [Type Conversion](https://dev.mysql.com/doc/refman/8.0/en/type-conversion.html): "If both arguments in a comparison
   operation are strings, they are compared as strings."
3. The values, by MySQL's `HEX()` of the same expression: `2024-05-06` for rows 1, 3 and 5, `7` (55) for row 2, `x` (120) for
   row 4, NULL for row 6. As strings `2024-05-06` and `7` come before `7.0`, `x` does not.

MySQL 9.7.4 was asked after these three were written down, and gives the same rows in every way.

Rows 1, 3 and 5 have the same value, so no rule can take one and leave another. What MySQL finds depends on whether a row with the
BIT branch was read before. With `CAST('2024-05-06' AS DATE)` in place of the constant it has the right rows in any order.

nadb: 0.1.0 took rows 1, 3, 5 (2 missing), also in a write. Then it refused; since 30 December 2026 it gives the expected rows in all 15 ways.

### The least that shows it

Three rows, for MySQL's bug tracker: 8.4.13 still has it, 9.7.4 no longer (1, 1, 1, and the `DELETE` leaves no row). Not reported
yet; a search there and in the release notes of 9.x on 2026-12-30 found neither a report nor the repair.

```sql
CREATE TABLE t (id INT PRIMARY KEY, g INT, b BIT(8));
INSERT INTO t VALUES (1, 1, 0), (2, 2, 55), (3, 1, 0);

SELECT id, HEX(CASE WHEN g = 1 THEN DATE'2024-05-06' ELSE b END) AS v,
       CASE WHEN g = 1 THEN DATE'2024-05-06' ELSE b END <= '7.0' AS le
FROM t ORDER BY id;
-- 1  323032342D30352D3036  1
-- 2  37                    1
-- 3  323032342D30352D3036  0     <- the value of row 1, another answer

SELECT id, CASE WHEN g = 1 THEN DATE'2024-05-06' ELSE b END <= '7.0' AS le FROM t WHERE id = 3;
-- 3  1                           <- the same row alone

SELECT id, CASE WHEN g = 1 THEN CAST('2024-05-06' AS DATE) ELSE b END <= '7.0' AS le FROM t ORDER BY id;
-- 1, 1, 1                        <- with a CAST instead of the literal

DELETE FROM t WHERE CASE WHEN g = 1 THEN DATE'2024-05-06' ELSE b END <= '7.0';
SELECT id FROM t;
-- 3                              <- left behind; expected: no row
```
