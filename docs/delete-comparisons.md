# Extra rows removed by DELETE in both builds

The same five-row fixture was tested on 0.1.0 (`e9e6f71`), the repair
(`130e518`) and MySQL 8.0.45. Each DELETE ran in its own transaction
and was rolled back after reading the surviving IDs. In 244,528 cases
the repair never removed a row that **both** other servers kept. Both
nadb builds still removed at least one row MySQL kept in **39,479
cases**. Four of those cases had different surviving sets between the
two nadb builds. Neither the counts nor this sample estimate the
frequency in applications.

The sweep combined 34 probes with 58 operands and 62 comparison forms
in two modes. Repeated expressions count each time they were generated.
Replaying all 36,573 distinct failing (mode, predicate) pairs on MySQL
reproduced their surviving IDs or errors. In 18,487 cases MySQL refused
the statement and kept all rows. In 20,992 it completed the DELETE.

## Where to work first

The groups are disjoint. A refusal takes priority and is classified by
the MySQL diagnostic. For completed statements, separate comparisons
and lists from ranges, then group ranges by operand types. These are
repair hypotheses. The same operand types can require different
conversions depending on how the value was made.

Each example is the condition in `DELETE FROM t WHERE ...`. Use
`sql_mode=DEFAULT` for examples marked D and `sql_mode=''` for P.
The two counts use those same modes. The last column gives one ID the
repair removed and MySQL kept, followed by the proposed scope.

| Group | Cases | D | P | Example | Lost ID and scope |
|---|---:|---:|---:|---|---|
| Day and number in a range | 9,716 | 3,599 | 6,117 | D `d BETWEEN f AND d` | 3. Several rules. Start with numeric date digits, then distinguish packed constants, text and partial dates. |
| Numeric conversion refused, 1292 | 9,104 | 9,104 | 0 | D `y = @d` | 1. Several conversions need one strict-write check. DOUBLE accounts for 8,931, INTEGER 149 and DECIMAL 24. |
| Date or datetime conversion refused, 1292 | 6,210 | 6,210 | 0 | D `d > 5` | 1. Several rules for invalid constants, truncated dates and datetime precision. |
| Clock and day in a range without a number | 3,632 | 1,542 | 2,090 | D `d BETWEEN tm AND d` | 1. One main rule puts the clock on the statement's date. Check text conversion separately. |
| Clock conversion refused, 1292 | 3,031 | 3,031 | 0 | D `tm < 'x'` | 1. Separate invalid TIME (794) from truncation (2,237). Both must stop a strict write. |
| Clock and number in a range without a day | 2,936 | 796 | 2,140 | D `tm BETWEEN m AND 0` | 5. One main rule uses signed HHMMSS. Text and fractional operands need further checks. |
| Clock, day and number in one range | 1,836 | 805 | 1,031 | D `k BETWEEN tm AND u` | 3. Several rules. Resolve numeric versus temporal comparison before converting either bound. |
| Ordinary comparisons | 1,319 | 583 | 736 | D `d = m` | 3. Several rules. A date compared numerically can lose the time digits of the other operand. |
| IN and NOT IN | 1,114 | 502 | 612 | D `y IN (5, d3)` | 1. Separate one-member equality (200) from mixed lists (914). YEAR and DATETIME can share a year but differ numerically. |
| Text and number ranges without a temporal operand | 254 | 0 | 254 | P `s BETWEEN 5 AND @s` | 1. One common numeric comparison for both bounds, including variables, is the first rule to test. |
| Day and text ranges | 138 | 16 | 122 | P `s BETWEEN d AND CONCAT(s)` | 2. Differentiate stored text, expressions and invalid dates. |
| Invalid temporal constant, 1525 | 125 | 0 | 125 | P `d <=> IF(1,'x','2024-01-01')` | 4. Validate folded constants before comparison. Do not replace an invalid constant with NULL. |
| Clock and text ranges | 47 | 16 | 31 | P `tm BETWEEN '10:11:12' AND 'x'` | 1. Validate both endpoints as clocks, including text that fails conversion. |
| Incompatible collations, 1270 | 17 | 5 | 12 | P `s IN (@n, d3)` | 5. Resolve the common collation before evaluating rows. |
| **Total** | **39,479** | **26,209** | **13,270** | | |

## Testing the proposed conversions

In a second pass on the same fixture, both servers ran a rewritten
DELETE. Success here means **both** kept exactly the IDs of the original
MySQL DELETE. For numeric comparisons each temporal operand became
`(operand + 0)`. For clock and day comparisons without numbers the
clock became `TIMESTAMP(CURRENT_DATE(), operand)` and the day became
`CAST(operand AS DATETIME(6))`. These are diagnostic experiments on
failing cases only. Do not apply them automatically to working queries.

| Group | Rewritten | Same surviving IDs on both |
|---|---:|---:|
| Day and number ranges | 9,716 | 7,926 |
| Clock and day ranges without a number | 3,632 | 3,614 |
| Clock and number ranges without a day | 2,936 | 2,740 |
| Clock, day and number ranges | 1,836 | 1,264 |
| Ordinary comparisons with either conversion | 1,238 | 1,043 |
| Lists with either conversion | 1,087 | 846 |
| **Total** | **20,445** | **17,433** |

## Clock and day ranges after the repair

When a range mixes a day and a clock without a number, compare all
three values as moments. The clock is relative to the session date at
statement start. A known endpoint can also rule out a day when the
other endpoint is NULL. For example, `d NOT BETWEEN NULL AND DATE
'2024-01-01'` selects IDs 3 and 5 below. A probe such as `NULLIF(d,k)`
returns text, so with two TIME bounds its collation decides the order.

On the fixture below, replaying the original predicates against MySQL
8.0.45 gave the following counts for each of DELETE and UPDATE, over
both text and prepared execution. Each of the four paths gave the same
counts. The 3,278 distinct mode and predicate pairs include 3,632 cases
when weighted by their original repetitions.

| Build | Extra rows only | Missing rows only | Both | Exact match |
|---|---:|---:|---:|---:|
| Before (`0ac92f5`) | 3,480 | 0 | 152 | 0 |
| After | 0 | 0 | 0 | 3,632 |

The replay checked affected IDs and errors before rolling each write
back. UPDATE set a separate marker column. These cases were selected
for extra deletions, so they give no estimate of missing rows elsewhere.

## Reproducing the examples

Use a disposable schema with the session time zone set to UTC. The
clock example was measured with the current day between May 2024 and
December 2030. Each row gives a different combination of matching day,
different clock, zero, NULL or negative value.

```sql
CREATE TABLE t (
  id INT PRIMARY KEY, d DATE, k DATE, d3 DATETIME, ts TIMESTAMP NULL,
  tm TIME, y YEAR, m DECIMAL(20,2), n BIGINT, u BIGINT UNSIGNED,
  f DOUBLE, s VARCHAR(30), KEY(k)
);
INSERT INTO t VALUES
(1,'2024-01-01','2024-01-01','2024-01-01 10:11:12','2024-01-01 10:11:12','10:11:12',2024,20240101,20240101,20240101,20240101,'2024-01-01'),
(2,'2024-01-01','2024-05-13','2024-01-01 00:00:00','2024-01-01 00:00:00','20:00:00',2001,5,5,5,5,'x'),
(3,'2024-05-05','2001-03-02','2024-05-05 01:02:03','2024-05-05 01:02:03','00:00:00',0,20240505010203,20240505010203,101112,1e30,'10:11:12'),
(4,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL),
(5,'2030-12-31','2030-12-31','2030-12-31 23:59:59','2030-12-31 23:59:59','-01:00:00',2030,-1,-1,0,0.5,'2030-12-31 23:59:59');
SET @n=20240101, @s='x', @d='2024-01-01';
SET sql_mode=DEFAULT;
BEGIN;
DELETE FROM t WHERE d BETWEEN f AND d;
SELECT id FROM t ORDER BY id;
ROLLBACK;
```
