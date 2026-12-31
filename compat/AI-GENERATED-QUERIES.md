# The AI-generated queries: how to run them

26,214 `DELETE`s that an AI made up to be difficult (`not-worse.txt`). **They are not a benchmark, and to answer all of them as MySQL does is not a
goal.** What they are, the result (nadb 0.1.3: 2,805 not as MySQL) and why it stays so: [unusual statements](../docs/unusual-statements.md).
They are kept for one thing: a change should not make that number worse without our knowing.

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
