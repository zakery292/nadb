# 26,214 made-up DELETEs on five databases, 31 December 2026

The raw answers behind the table in [unusual statements](../../../docs/unusual-statements.md). The run was made by another AI system, a GPT
model of OpenAI, for the owner of nadb, with scripts of its own. We counted its raw answers again (`recount.py`) and got the same numbers.
We have not repeated the runs of the other databases ourselves.

| File | What it is |
|---|---|
| `outcomes.csv.gz` | For each statement and database: the error, or the ids of the rows it deleted (`147`: rows 1, 4 and 7). `my` MySQL, `na` nadb, `ti` TiDB, `ma` MariaDB, `mastrict` MariaDB with MySQL's `sql_mode`, `pg` PostgreSQL |
| `recount.py` | Counts the table again from it |
| `test.cjs`, `score.py`, `start.sh`, `package*.json` | The run: seven rows, each statement in a transaction, the table looked at, rolled back |
| `images.txt` | Image digests and the hashes of the program and input list |

- The statements are [`not-worse.txt`](../../not-worse.txt), the nadb is the published 0.1.3 for x86-64.
- TiDB ran as one server with its test store (`unistore`).
- PostgreSQL cannot hold all of the seven rows: two dates with a zero in them became NULL, `TIME` became `INTERVAL`, `YEAR` a number. So it is not in the table.
- The servers started by `start.sh` listen on loopback without passwords.
  Use an isolated machine. The script uses tags that may have moved since
  the run. Compare the image digests with `images.txt`.

From the repository root, run
`python3 compat/receipts/delete-comparison/recount.py` to count the
archived answers without running a server. See [the replay
instructions](../../../docs/18-repeat-the-tests.md#the-comparison-of-the-deletes)
to run the historical comparison.
