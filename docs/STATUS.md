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

`main` (`059428a`) has not been measured against 9.7.4 itself. Its SQL code (`878a082`) gave the same counts as 0.1.0 against
MySQL 8.0.46 in [run 52653112764](https://github.com/zakery292/nadb/actions/runs/52653112764).

## Since then

| Commit | What it is for | DELETEs unlike MySQL | Mixed | Got worse | Test | Review | In main |
|---|---|---|---|---|---|---|---|
