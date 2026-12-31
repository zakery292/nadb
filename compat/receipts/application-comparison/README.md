# WordPress and OpenCart: their own SQL on MySQL and NADB

An outside benchmark ("Benchmark B", 31 December 2026) recorded the SQL that WordPress 6.8.1 and OpenCart 3.0.3.9 send, and
ran it on MySQL 9.7.4 and NADB side by side. After every write it compared the whole table, too.

| | Statements | 0.1.3: same as MySQL | With the repair (from 0.1.4) |
|---|---:|---:|---:|
| WordPress | 295 | 278, 17 refused | 295 |
| OpenCart | 113 | 113, 4 of them in another order | the same |

The query of those 4 leaves the order open, so both are right.
No row was changed or deleted wrongly, on either version.

**The fault it found.** WordPress reads its terms with `SELECT DISTINCT t.term_id ... ORDER BY t.name`. MySQL refuses that
only while `ONLY_FULL_GROUP_BY` is on, and WordPress switches it off. NADB 0.1.3 refused it always (error 3065). From 0.1.4
NADB does what MySQL does, with the mode on and off; the test is `only_full_group_by_as_mysql` in `crates/nadb-sql/src/exec.rs`.
The smallest form is [wordpress-3065.sql](wordpress-3065.sql).

## What is here

| File | What |
|---|---|
| [REPORT.md](REPORT.md) | the benchmark's own report on 0.1.3, unchanged; it also has speed figures and says how far they can be trusted |
| [statements.csv](statements.csv) | every statement, with what both databases gave (0.1.3) |
| `results.json`, `innodb.json`, `probes.json`, `*summary.json` | the raw results (0.1.3) |
| [after/](after/) | our run of the same scripts with the repair |
| `wordpress.json`, `opencart.json` | the recorded SQL with its tables and rows: demo data and made-up customers |
| `bench.cjs`, `probes.cjs`, `score.py`, `start.sh`, `stop.sh` | the replay; `wordpress.php`, `opencart.php` recorded the SQL |

All of it is as it came, but for `-v` in `stop.sh`, which removes the container's volume too. We ran 0.1.3 once more ourselves and got the benchmark's result for each statement.

## Repeat it

You need Docker, Node.js and Python 3 on a machine for tests. It takes about two minutes. The databases have no password and
listen on this machine only. Work in a copy, because the scripts write over the result files.

```sh
cp -r compat/receipts/application-comparison /tmp/bench-b && cd /tmp/bench-b
npm ci --ignore-scripts
./start.sh /path/to/nadb        # the full path of the nadb program you want to test
sleep 30                        # until both databases answer
node probes.cjs
node bench.cjs 1                # 1 = one round with times, after the comparison; the report used 5
node bench.cjs 1 --innodb
python3 score.py && python3 score.py --innodb
./stop.sh
```

`"outcomes": {"match": 295}` for WordPress, and `{"match": 109, "order only": 4}` for OpenCart, is the result to expect.

## What it does not show

- It is recorded SQL, not a running shop or site: no checkout, no payments, no plugins, no installation.
- One user at a time, small tables, one NADB node. It says nothing about load or about a machine that dies.

## Licences

`wordpress.json` and `opencart.json` hold tables and demo rows of WordPress and OpenCart, and `wordpress.php` and
`opencart.php` call their code. Those programs are under the GPL: [WordPress](WORDPRESS-LICENSE.txt),
[OpenCart](OPENCART-LICENSE.md). They are kept here as test data only. No part of them is in the NADB program.
