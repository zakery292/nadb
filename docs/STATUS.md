# Where we are

Every change goes: commit, test, review, merge. A result is always given with the base it is compared with.

## The line we work to

Measured against MySQL 9.7.4. A result counts for the statements that were tested, not for all of SQL.

1. Ordinary statements (values a program normally sends) answer as MySQL does.
2. A write never deletes or changes a row that MySQL keeps, in odd statements too. This is the number that has to reach zero.
3. Other differences in odd statements (too few rows, a refusal, another error) are repaired where the comparison rules cover them, and
   otherwise listed with their proof in [compat/receipts](../compat/receipts/README.md).
4. Where MySQL contradicts itself, for example with and without an index, nadb follows the answer without an index, and the case is listed.

Not reached yet. In `11c105a`, of 195,648 difficult DELETEs 3,418 remove too many rows and 4,894 run where MySQL refuses.

## Baseline of 30 December 2026, 02:00 UTC

Measured against MySQL 9.7.4 by `.github/workflows/check.yml`,
[run 52656776513](https://github.com/zakery292/nadb/actions/runs/52656776513). The statements are chosen to be difficult (dates
beside numbers, odd texts); this is not the share of ordinary statements that go wrong.

| | Tested | Before: 0.1.0 (`e9e6f71`) | DELETE repair (`f7276c3`, not in main) |
|---|---|---|---|
| DELETEs unlike MySQL | 195,648 | 39,228 (20.1 %) | 30,942 (15.8 %) |
| Mixed reads and writes unlike MySQL | 71,507 | 13,334 | 8,763 |
| Answers that got worse | | | 505 |

The run failed because of the 505, so the DELETE repair is not in main.

`main` at that time (`059428a`) was measured by itself afterwards: 39,228 and 13,334, the same as 0.1.0
([run 52662251263](https://github.com/zakery292/nadb/actions/runs/52662251263)).

## Since then

| Commit | What it is for | DELETEs unlike MySQL | Mixed | Got worse | Test | Review | In main |
|---|---|---|---|---|---|---|---|
| `96f5002` | Dates, times and lists in conditions | 25,370 | 7,696 | 1,682 answers, 115 mixed | [failed](https://github.com/zakery292/nadb/actions/runs/52668463284) |  | no |
| `cb42f97` | The same, ranges and lists repaired | 23,994 | 7,633 | 66 reads | [failed](https://github.com/zakery292/nadb/actions/runs/52691370295) |  | no |
| `3834a6c` | The same, prepared LEAST and GREATEST repaired | 23,994 | 7,632 | 20 reads, wrong before too | [failed](https://github.com/zakery292/nadb/actions/runs/52696227269) |  | no |
| `3636d87` | The same, bound IF and CASE in a list of times repaired | 23,994 | 7,632 | 0 of what was asked | [passed](https://github.com/zakery292/nadb/actions/runs/52700326117) | stopped: a wrong DELETE with a second time column in a list | no |
| `9d4eba5` | The same, lists and IF with a second column repaired; the check asks such lists now, not yet such IFs | 23,994 | 7,632 | 0 | [passed](https://github.com/zakery292/nadb/actions/runs/52709351331) | accepted, then held: 10 strict DELETEs took more rows than 0.1.0 where MySQL refuses | no |
| `231a51a` | The same, those 10 refuse now | 23,994 | 7,632 | 0 of what was asked | [passed](https://github.com/zakery292/nadb/actions/runs/52718415745) | **after the merge: a strict DELETE that is worse than in 0.1.0, below** | yes |
| `11c105a` | A strict write with a text that a function makes and that is no date or time refuses | 23,680 | 7,632 | 0 | [passed](https://github.com/zakery292/nadb/actions/runs/52731834071) | nothing worse than `main` or `059428a` in what was tested | yes |

Ordinary statements (values a program sends, 13,548 DELETEs): 0.1.0 and `059428a` differ from MySQL in 1,164, `231a51a` in 1,068.

**Worse than before, in `main` from 1a6ab73 until 11c105a, repaired.** In strict mode MySQL refuses a constant that a function
makes and that is no date or time (`a = NULLIF(b, LOWER('NOPE'))`). Of 720 such DELETEs over columns of unlike type or precision
(`a` TIME and `b` TIME(3), DATE beside DATETIME), `1a6ab73` removed a row that `059428a` kept in 21. The first version of this page said
that none got worse: it was measured only with two columns of the same type. Of 2,288 such DELETEs and UPDATEs `059428a` answers
1,378 unlike MySQL, `11c105a` none; the check asks them all now.
