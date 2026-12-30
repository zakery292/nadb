# Where we are

Every change goes: commit, test, review, merge. A result is always given with the base it is compared with.

## The line we work to

Measured against MySQL 9.7.4. A result counts for the statements that were tested, not for all of SQL.

1. Ordinary statements (values a program normally sends) answer as MySQL does.
2. A write never deletes or changes a row that MySQL keeps, in odd statements too. This is the number that has to reach zero.
3. Other differences in odd statements (too few rows, a refusal, another error) are repaired where the comparison rules cover them, and
   otherwise listed with their proof in [compat/receipts](../compat/receipts/README.md).
4. Where MySQL contradicts itself, for example with and without an index, nadb follows the answer without an index, and the case is listed.

Not reached yet.

## After 0.1.1, not in a release

A strict `UPDATE` or `DELETE` is refused if a value bound beside a date or time column is no date or time. This refuses more than MySQL: a
write is not guessed. A date and time that ends in `Z` or ` UTC` is taken beside one value, and refused in `BETWEEN`, a list of several and
the `ON` of an outer join. As in MySQL, one text compared with a `DECIMAL` column that is no number (`m <> ''`) is refused too. What stands in a
subquery's own `WHERE` is not checked. Rows changed or removed that
MySQL 9.7.4 keeps, strict mode, measured on one machine on 30 December 2026:

| | Tested | 0.1.1 | now | refused though MySQL runs it: 0.1.1 | now |
|---|---:|---:|---:|---:|---:|
| `compat/bound-refusals.js`, WHERE | 12,768 | 1,644 | **0** | 1,373 | 2,272 |
| the same values in the ON of a join | 21,888 | 4,206 | **12** | 2,144 | 3,408 |
| `not-worse.txt` as prepared DELETEs | 23,208 | 730 | **581** | 4,849 | 5,109 |
| `not-worse.txt`, values in the SQL | 26,214 | 1,313 | **1,298** | | none more |

No statement of these changed a row that 0.1.1 keeps. The 12 are an older fault (a fraction of a second beside a `TIME` column in the ON of
a LEFT JOIN, `NOT BETWEEN` with NULL). Most of the 581 compare two columns, computed values or a `YEAR`.

**The public SQL suite** (`sqllogictest`) is now the SQL test that counts; the made-up lists on this page only report
([doc 00](00-testing-charter.md)). Repaired by it: `NOT BETWEEN` with a NULL end missed rows, and `SUM(ALL x)` was refused.
Of the 26,214 made-up strict DELETEs 2,805 differ from MySQL, 2,847 before that repair.

## Now: 0.1.1

A strict `UPDATE` or `DELETE` with a value its date or time column cannot take is refused, as in MySQL. Before, it ran.

**Rows changed or removed that MySQL 9.7.4 keeps** (statements, fewer is better):

| Difficult statements on dates, times and ordinary columns | Tested | nadb before (`23450f3`) | TiDB 8.5.8 | nadb 0.1.1 |
|---|---:|---:|---:|---:|
| DELETE, values in the SQL | 28,830 | 3,387 | 1,966 | **243** |
| DELETE, prepared | 26,646 | 1,982 | 2,340 | 1,982 (not repaired yet) |
| A second set, values the repair was not made from, default mode | 48,048 | 5,902 | 3,244 | **1,008** |
| The second set without strict mode | 48,048 | 2,166 | 2,416 | 2,166 (not changed) |

Measured on one machine on 30 December 2026. The scripts for TiDB are not in this repository yet, so nobody else can repeat that column.
TiDB is made to be compatible with older versions of MySQL. In comparisons of two columns of unlike type it was better than nadb.

**The check in this repository** (`compat/not-worse.txt`, 26,214 strict DELETEs): 5,224 unlike MySQL before, 2,862 now; 2,362 better, none
worse. Of the 2,862, 374 take too many rows, 514 too few, 144 are refused and 1,830 run where MySQL refuses. All parts of the check
on GitHub's machines: [runs of `check`](https://github.com/zakery292/nadb/actions/workflows/check.yml).

**Known to be worse than before:** 8 statements of the first set and 12 of the second are refused where MySQL runs them, all because the
column has an index; without the index MySQL refuses them too.

**Next:** the same rule for prepared statements.

## How we got here

All against MySQL 9.7.4 by `check.yml`; 195,648 difficult DELETEs. 0.1.0 (`e9e6f71`) had 39,228 unlike MySQL
([baseline](https://github.com/zakery292/nadb/actions/runs/52656776513)).

| Commit | What it is for | DELETEs unlike MySQL | Test | In main |
|---|---|---:|---|---|
| `231a51a` | Dates, times and lists in conditions | 23,994 | [passed](https://github.com/zakery292/nadb/actions/runs/52718415745) | yes |
| `11c105a` | A text made by a function that is no date or time | 23,680 | [passed](https://github.com/zakery292/nadb/actions/runs/52731834071) | yes |

Five attempts before `231a51a` made other answers worse and did not go in. `231a51a` itself was worse in 21 of 720 strict DELETEs with a
text made by a function; `11c105a` repaired that, and the check asks them now.
