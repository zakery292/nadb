# Where we are

Every change goes: commit, test, review, merge. A result is always given with the base it is compared with.

## The line we work to

Measured against MySQL 9.7.4 ([the decision](00-testing-charter.md), 30 December 2026):

1. Common SQL compliance suites pass, all of them that we run. Today: `sqllogictest`. This is what fails a build, with nadb's own tests.
2. Ordinary statements (values a program normally sends) answer as MySQL does. What an application can still meet is listed with its proof
   in [compat/receipts](../compat/receipts/README.md).
3. AI-generated queries that nobody would write are [a question, not a benchmark](../compat/AI-GENERATED-QUERIES.md). Changes aim not to make
   their number worse; no single one of them is worked on.

## Now: 0.1.4

Repairs only: fewer statements wait for others ([list](known-faults.md#fixed-in-014)). Each measured on one machine; "beside" is a load of our own.

| | 0.1.3 | 0.1.4 |
|---|---|---|
| `SELECT` with `LIMIT 5` and a join of 21 rows, beside 40 long reads on two CPUs (middle) | 33 s | 0.02 s |
| Longest wait of a write while a dropped table is cleared, 20 ms for each read of the disk | 9 s | under 300 ms |
| Reads by key, joins of 20 rows, sums of 2,000 rows, upserts; 32 connections on two CPUs, both versions built alike | | within 4 % |
| The slowest 1 % of joins of 20 rows in that load | 44 ms | 64 ms |

## 0.1.3

Safer on a slow disk, easier to upgrade, and easier to see why something was slow.

| | Before | 0.1.3 |
|---|---|---|
| Longest turn of the main loop, each read from the disk slowed to 25 ms | 2,112 ms, five changes of leader | under 50 ms, none |
| Median of a small `SELECT` by key through the MySQL port | 1.27 ms | 0.22 ms |
| Writes, same machine | | 1 to 3 % slower |
| History: 1,440 wide rows by an index, 4 of 222 columns wanted | 9.3 ms | 6.5 ms |
| The newest of many rows with 64 KB of JSON each | 20.3 ms, 629 blocks | 12.2 ms, 235 blocks |

The reads were measured on one machine, with a cache far smaller than the data. A query that reads a whole table is as fast as before, one other
(2,688 rows, each in a block of its own) 2 % slower. After an upgrade the files of the old version are read once in the background; until a file is done, it is
read as before ([doc 07](07-storage-engine.md), "One block for a row, not two"). On a slow and busy disk that can take long, and the slowest small reads get about 15 ms slower meanwhile.

`nadb upgrade`: three nodes on one machine, with a client that writes all the time: over 13,000 confirmed rows, none missing, the longest pause 1.1 s.
Not tried: ARM, and nodes on separate machines.

## Before: 0.1.2

A strict `UPDATE` or `DELETE` is refused if a value bound beside a date or time column is no date or time. This refuses more than MySQL: a
write is not guessed. A date and time that ends in `Z` or ` UTC` is taken beside one value, and refused in `BETWEEN`, a list of several and
the `ON` of an outer join. As in MySQL, one text compared with a `DECIMAL` column that is no number (`m <> ''`) is refused too. What stands in a
subquery's own `WHERE` is not checked. Rows changed or removed that
MySQL 9.7.4 keeps, strict mode, measured on one machine on 30 December 2026:

| | Tested | 0.1.1 | 0.1.2 | refused though MySQL runs it: 0.1.1 | 0.1.2 |
|---|---:|---:|---:|---:|---:|
| `compat/bound-refusals.js`, WHERE | 12,768 | 1,644 | **0** | 1,373 | 2,272 |
| the same values in the ON of a join | 21,888 | 4,206 | **12** | 2,144 | 3,408 |
| `not-worse.txt` as prepared DELETEs | 23,208 | 730 | **581** | 4,849 | 5,109 |
| `not-worse.txt`, values in the SQL | 26,214 | 1,313 | **1,298** | | none more |

No statement of these changed a row that 0.1.1 keeps. The 12 are an older fault (a fraction of a second beside a `TIME` column in the ON of
a LEFT JOIN, `NOT BETWEEN` with NULL). Most of the 581 compare two columns, computed values or a `YEAR`.

**The public SQL suite** (`sqllogictest`) is now the SQL test that counts; the AI-generated lists on
this page are [no benchmark](../compat/AI-GENERATED-QUERIES.md). Repaired by it: `NOT BETWEEN` with a NULL end missed rows, and `SUM(ALL x)` was refused.

## Before: 0.1.1

A strict `UPDATE` or `DELETE` with a value its date or time column cannot take is refused, as in MySQL. Before, it ran.

**Rows changed or removed that MySQL 9.7.4 keeps** (statements, fewer is better):

| Difficult statements on dates, times and ordinary columns | Tested | nadb before (`23450f3`) | nadb 0.1.1 |
|---|---:|---:|---:|
| DELETE, values in the SQL | 28,830 | 3,387 | **243** |
| DELETE, prepared | 26,646 | 1,982 | 1,982 (repaired in 0.1.2, above) |
| A second set, values the repair was not made from, default mode | 48,048 | 5,902 | **1,008** |
| The second set without strict mode | 48,048 | 2,166 | 2,166 (not changed) |

Measured on one machine on 30 December 2026.

**The check in this repository** (`compat/not-worse.txt`, 26,214 strict DELETEs): 5,224 unlike MySQL before, 2,862 with 0.1.1; 2,362 better, none
worse. (0.1.3: 2,805.) Of the 2,862, 374 take too many rows, 514 too few, 144 are refused and 1,830 run where MySQL refuses. All parts of the check
on GitHub's machines: [runs of `check`](https://github.com/zakery292/nadb/actions/workflows/check.yml).

**Known to be worse than before:** 8 statements of the first set and 12 of the second are refused where MySQL runs them, all because the
column has an index; without the index MySQL refuses them too.

## How we got here

Up to 0.1.1. All against MySQL 9.7.4 by `check.yml`; 195,648 difficult DELETEs. 0.1.0 (`e9e6f71`) had 39,228 unlike MySQL
([baseline](https://github.com/zakery292/nadb/actions/runs/52656776513)).

| Commit | What it is for | DELETEs unlike MySQL | Test | In main |
|---|---|---:|---|---|
| `231a51a` | Dates, times and lists in conditions | 23,994 | [passed](https://github.com/zakery292/nadb/actions/runs/52718415745) | yes |
| `11c105a` | A text made by a function that is no date or time | 23,680 | [passed](https://github.com/zakery292/nadb/actions/runs/52731834071) | yes |

Five attempts before `231a51a` made other answers worse and did not go in. `231a51a` itself was worse in 21 of 720 strict DELETEs with a
text made by a function; `11c105a` repaired that, and the check asks them now.
