# Where we are

Every change goes: commit, test, review, merge. A result is always given with the base it is compared with.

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

Ordinary statements (values a program sends, 13,548 DELETEs): 0.1.0 and `059428a` differ from MySQL in 1,164, `231a51a` in 1,068.

**Worse than before, in `main` since 30 December 2026, 09:35 UTC, being repaired.** In strict mode MySQL refuses a constant that a
function makes and that is no date or time (`a = NULLIF(b, LOWER('NOPE'))`). nadb runs the write. Of 720 such DELETEs over columns of
unlike type or precision (`a` TIME and `b` TIME(3), DATE beside DATETIME), 21 remove a row that `059428a` kept, and 24 remove fewer rows
than `059428a` did; MySQL refuses all 45. The first version of this page said that none got worse: it was measured only with two
columns of the same type. In all, of 1,440 such DELETEs and UPDATEs `059428a` answers 864 unlike MySQL and `231a51a` 462.
