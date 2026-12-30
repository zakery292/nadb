# The AI-generated queries: not a benchmark

**This set of queries is AI-generated randomness, to see how nadb and other databases perform.**

**It is not a benchmark but a question. It is not independently validated.** We get 2,805 wrong; others get:

| 26,214 strict `DELETE`s | Answered otherwise than MySQL 9.7.4 |
|---|---:|
| MySQL 9.7.4 | 0, because its answers are what counts as right here |
| nadb | **2,805** |
| TiDB 8.5.8 | 5,411 |
| PostgreSQL 17 | not comparable: it refuses 24,708 of them outright |

Measured on one machine on 30 December 2026. This says nothing about which database is better.

**Any change we make aims not to make this number any worse.** But the SQL inside is obscure, and it is unlikely that anyone would ever
write SQL like this:

```sql
DELETE FROM p WHERE d NOT BETWEEN 20240101101112 AND IF(1, 'x', '2024-01-01');
```

Is a date outside the range from the number 20240101101112 to the letter x? MySQL has an answer. Nobody has the question.

## How to run it

About two minutes. It needs Docker, Node.js and a built nadb, and uses throwaway servers only. From the top folder:

```bash
(cd compat && npm ci)
scripts/mysql-refs.sh start 3306 target
N=target/release/nadb       # OLD and NEW; put a released nadb first to compare with it
GATE_REPORT=totals.json node compat/not-worse.js $N $N 3306 compat/not-worse.txt d strict > differences.txt
node compat/made-up.js totals.json
```

## Rules, for people and for AI agents

- It never fails a build and no release waits for it.
- Do not work on single queries of it.
- Do not add to it, and do not make another list like it. This one is enough.
- What does count: common SQL suites written by others (`scripts/public-suite.sh`) and nadb's own tests. See the
  [testing charter](../docs/00-testing-charter.md).

The other generated lists in this folder (`value-order.js`, `oneof-check.js`, `column-lists.js`, `constant-functions.js`, `refusals.js`,
`bound-refusals.js`, `inconsistent.js`) are of the same kind, and the same rules hold for them.
