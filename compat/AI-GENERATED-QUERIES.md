# The AI-generated queries: how to run them

The 26,214 statements in `not-worse.txt` are kept as one regression
count. The 0.1.3 run differed from MySQL on 2,805 of them. See
[the historical results](../docs/unusual-statements.md).
Do not use these totals to estimate application compatibility.

## How to run it

Use Docker, Node.js, the `mysql` client and a local release build.
Start in the repository root on a disposable machine with port 3306 free.
Pass the previous and proposed programs in that order. With the same
program twice you measure a baseline.

```bash
(cd compat && npm ci)
scripts/mysql-refs.sh start 3306 target
OLD=target/release/nadb
NEW=target/release/nadb
result=0
GATE_REPORT=totals.json node compat/not-worse.js "$OLD" "$NEW" 3306 compat/not-worse.txt d strict > differences.txt || result=$?
if [ "$result" -le 1 ]; then node compat/made-up.js totals.json; fi
scripts/mysql-refs.sh stop 3306 target
printf 'Comparison exit status %s\n' "$result"
```

Read the exit status of `not-worse.js` separately. It returns 1 for a
regression and 2 for an incomplete measurement. Stop the disposable
server even if the comparison fails.

## Rules, for people and for AI agents

- It never fails a build and no release waits for it.
- Do not work on single queries of it.
- Do not add to it, and do not make another list like it. This one is enough.
- What does count: common SQL suites written by others (`scripts/public-suite.sh`) and nadb's own tests. See the
  [testing charter](../docs/00-testing-charter.md).

The other generated lists in this folder (`value-order.js`, `oneof-check.js`, `column-lists.js`, `constant-functions.js`, `refusals.js`,
`bound-refusals.js`, `inconsistent.js`) are of the same kind, and the same rules hold for them.
