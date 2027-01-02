# 18. How to repeat our tests

Use an isolated Linux test machine. These tests can drop databases and tables.
Use only disposable servers. Jepsen also changes network rules on the host.

Keep the program, tests and expected answers on the same revision.
The examples use the published 0.1.8 tag.

## Before you start

```bash
git clone https://github.com/zakery292/nadb && cd nadb
git checkout v0.1.8                      # what you test; leave it out for main
cargo build --locked --release -p nadb -p nadb-sim
(cd compat && npm ci)                    # the MySQL driver, for the comparisons
```

- Rust (stable), a C compiler, git, curl. For the comparisons Node.js 20 or newer, the `mysql` client and Docker (for MySQL).
- Allow at least 4 GB of free memory and 10 GB of disk for the basic tests. See individual tests for larger requirements.
- On a machine that does other work, put this before a command, so that it cannot take all the memory:
  `systemd-run --user --scope -q -p MemoryMax=3G -p MemorySwapMax=0 -p CPUQuota=200%`

The comparisons below use nadb on port 7810 and MySQL on port 3306. Check that ports 7810, 7818, 7819 and 3306 are free. Both servers listen on loopback and allow access without a password. Use the same shell for setup and cleanup.

```bash
scripts/mysql-refs.sh start 3306 target  # MySQL 9.7.4, by its fingerprint, in memory
test_dir=$(mktemp -d) || exit 1
NADB_CLUSTER="0=D@127.0.0.1:7818:7819" target/release/nadb serve --id 0 --dir "$test_dir" --mysql 127.0.0.1:7810 --new-cluster &
server_pid=$!
mysql_tzinfo_to_sql /usr/share/zoneinfo 2>/dev/null | mysql -h127.0.0.1 -P3306 -uroot mysql   # time zones by name: a receipt needs them
NADB_CLUSTER="0=D@127.0.0.1:7818:7819" target/release/nadb zones
export MYSQL_USER=root
```

After the tests, stop the two servers. Remove the temporary directory
printed here once you have finished with the results.

```bash
kill "$server_pid"
wait "$server_pid"
scripts/mysql-refs.sh stop 3306 target
printf 'Test data in %s\n' "$test_dir"
```

To test the published program instead of your own build, download it (below) and put its path where `target/release/nadb` stands.

## The tests

"About" is the time on two processors of a shared machine, measured on 31 December 2026, unless it says otherwise.

| What it shows | Command | Needs | About | Our results |
|---|---|---|---|---|
| **Unit tests**: the parts do what they are written to do; also power cuts and disk errors on recorded files | `cargo test --release --locked --workspace` | Rust, 3 GB | 11 minutes with the build | [for each pull request and every night](https://github.com/zakery292/nadb/actions/workflows/tests.yml) |
| The comparison tools themselves work | `(cd compat && npm test)` | Node.js | 5 seconds | [`check`, for each pull request and every night](https://github.com/zakery292/nadb/actions/workflows/check.yml) |
| **Simulator** checks for lost writes during one fault at a time | `target/release/nadb-sim --seeds 1000 --threads 2` | the build | 1 minute | [for each pull request and every night](https://github.com/zakery292/nadb/actions/workflows/tests.yml), 3,000 new seeds |
| **Simulator, chaos**: overlapping faults and counts of lost writes | `target/release/nadb-sim --mode chaos --topology 2d1w --start 100000 --seeds 2000 --threads 3` | the build | 1 minute | [README](../README.md#confirmed-writes-lost-in-simulation): compare counts at the same revision with the same options |
| One simulated cluster again, step by step | `target/release/nadb-sim --seed 42 --verbose --mode chaos` | the build | a second | |
| **Mutants**: do our tests notice a fault? Plants known faults in the replication, one at a time | `scripts/mutants.sh` | Rust, python3, **a clone of its own**: it changes the source while it runs | 9 minutes | [`docs/mutants`](mutants) has the sets at random places, made with `scripts/core-mutants.py` |
| The same for the storage | `scripts/store-mutants.sh` | the same | 20 minutes | the script says which one may be missed |
| The same for power cuts and disk errors | `scripts/power-mutants.sh` | the same | not measured | [known faults](known-faults.md#open-the-cluster) names the one that is missed |
| **Beside MySQL**: what an ordinary application can meet | `node compat/receipts.js 127.0.0.1:7810 127.0.0.1:3306` | both servers | 2 seconds | [compat/receipts](../compat/receipts/README.md) |
| Beside MySQL: drivers, and the features one by one | `node compat/check.js 127.0.0.1:7810 --against 127.0.0.1:3306` | both servers | 10 seconds | [roadmap](ROADMAP.md), M4.2 |
| Beside MySQL: random statements | `node compat/compare.js 127.0.0.1:7810 127.0.0.1:3306` | both servers | 6 minutes | [compat](../compat/README.md#comparejs) |
| Beside MySQL: random `JSON_TABLE`, and random files of `LOAD DATA INFILE` | `node compat/json-table-random.js 3306 7810`, [`compat/load-data-random.js`](../compat/load-data-random.js) | both servers | 20 seconds each | none kept |
| Money moved by many clients at once: is any lost? | `node compat/bank.js 127.0.0.1:7810` | nadb | 40 seconds | [for each pull request and every night](https://github.com/zakery292/nadb/actions/workflows/tests.yml) |
| **The public SQL suite** (`sqllogictest`), every 20th file | `SUITE_EVERY=20 scripts/public-suite.sh 7810` | nadb, 1.2 GB for the suite | 5 minutes with the download | |
| The public SQL suite, all of it | `scripts/public-suite.sh 7810` | the same | about 30 minutes of one machine (on GitHub: eight parts of 3 to 6 minutes) | [badge and `check`, for each pull request and every night](https://github.com/zakery292/nadb/actions/workflows/check.yml) |
| **26,214 made-up DELETEs**: nadb, TiDB, MariaDB and PostgreSQL beside MySQL | [below](#the-comparison-of-the-deletes) | Docker, Node.js, python3 | 10 minutes | [delete-comparison](../compat/receipts/delete-comparison/README.md), with every raw answer |
| **Statements of WordPress and OpenCart** beside MySQL | on [its page](../compat/receipts/application-comparison/README.md), "Repeat it" | Docker, Node.js, python3 | 2 minutes (as its own page says) | [application-comparison](../compat/receipts/application-comparison/README.md) |
| **Sequelize's own MySQL tests**, unchanged, on nadb and on MySQL | `python3 scripts/sequelize-suite.py` | Docker, Node.js, systemd, 6 GB; build nadb first, as it builds without the network | 8 minutes | [the comparison](sequelize-v6-integration.md) |
| **Jepsen's tests**: three nodes killed, frozen and cut off while clients write | Run [the launcher](../jepsen/bin/all.sh) with `(cd jepsen && LISTS=smoke bin/all.sh v0.1.8)`. Omit `LISTS=smoke` for all lists | x86_64, sudo without a password, systemd, iptables, 5 GB of memory, 10 GB of disk ([list](../jepsen/README.md)) | some minutes, all of it two and a half hours (as its own page says) | [README](../README.md#4-jepsens-tests), [the runs](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml) |
| **Upgrade**: one node after the other, and each data node killed after every step | `node scripts/upgrade-order-test.js NEW OLD` | two programs of nadb | 15 seconds | none kept |
| A large entry that waits refuses no statement, and accounts that change beside it count as before | `node scripts/in-step-test.js NEW [PORT]` | one program of nadb | 1 minute | none kept |
| A change of very many rows does not hold the main loop, and locks, undoing and keys work as with few | `node scripts/bulk-loop-test.js NEW [PORT] [ROWS]` | one program of nadb, Linux | 1 minute | none kept |
| The system database is not a client's to change; accounts that are gone close the cluster | `node scripts/system-database-test.js NEW [PORT] [OLD]` | one or two programs of nadb | 1 minute | none kept |
| Databases while an older node joins, and ten restores with one joining | `node scripts/databases-joining-test.js NEW OLD [PORT]` | two programs of nadb | 3 minutes | none kept |
| Full-text search while versions are mixed | `node scripts/fulltext-mixed.js NEW OLD` | the same | 2 minutes | none kept |
| Upgrade while clients read and write; the voters go back to the old version | `node scripts/mixed-version-test.js NEW OLD` | the same | 1 minute | none kept |
| **Rehearsal of an upgrade** in use and the way back, also halfway and after `kill -9`; each confirmed write counted on each node alone | `MB=150 MIXED=30 FILES=60 node scripts/upgrade-rehearsal.js NEW OLD`; without these about 40 minutes with 2 GB | the same; 15 GB of free disk for the long one | 6 minutes | none kept |
| **Hours under one load**, two versions side by side: does a program get slower by itself, or need ever more memory | `NODE_PATH=compat/node_modules node scripts/soak.js DIR OLD=PROGRAM NEW=PROGRAM --minutes 180` | systemd user services, 12 GB free disk | 3 hours plus setup | `DIR/lines.jsonl` |
| **Upgrade behind a proxy** that sends clients to one node: what connections see, reads through a node that comes back behind, COMMITs without an answer | `node scripts/upgrade-proxy-test.js NEW OLD` | the same | 1 minute | none kept |
| **Upgrade and downgrade** with the data in place | `node scripts/dotted-names-upgrade-test.js NEW OLD` | the same; OLD is 0.1.3 | 10 seconds | [Sequelize page](sequelize-v6-integration.md#review-follow-up-foreign-keys-and-older-catalogs) |
| `JSON_TABLE` in views, triggers and procedures, and the FILE right, wait until each data node knows them | `node scripts/json-table-upgrade-test.js NEW OLD` | the same; OLD is 0.1.7 | 20 seconds | none kept |
| `LOAD DATA INFILE`: which files, for whom, and what an error leaves | `node scripts/load-data-file-test.js NEW [PORT]` | one program of nadb, Linux | 20 seconds | none kept |
| `nadb upgrade`, including failed downloads and restarts | `node scripts/upgrade-command-test.js NEW OLD` | the same, NEW with a later version number in `Cargo.toml`; systemd, openssl | 1 minute, and the build | [STATUS](STATUS.md) |
| **Speed for one client**, key-value writes | `NADB_CLUSTER="0=D@127.0.0.1:7818:7819" target/release/nadb bench --n 5000 --conc 1` | nadb | 3 seconds | none kept |
| Speed for one client, a `SELECT` by key | [below](#the-speed-of-a-select-for-one-client) | both servers | 15 seconds | none kept |

NEW and OLD stand for the paths of the two programs. The scripts
`in-step-test.js`, `databases-joining-test.js`,
`upgrade-rehearsal.js`, `soak.js` and `upgrade-proxy-test.js`
came with the 0.1.6 tag. For the other upgrade tests check the
required versions in each script. More tests with real nodes: [doc 16](16-read-lease.md), section 16.11.

### The comparison of the DELETEs

This is a historical comparison with 0.1.3. Use an empty directory on
an isolated machine where `/tmp/compare` and the `review-*` containers
do not already exist. Run in Bash and check that the servers started
before collecting answers.

```bash
NADB=/path/to/the/clone
cp $NADB/compat/receipts/delete-comparison/{test.cjs,score.py,start.sh,package.json,package-lock.json} $NADB/compat/not-worse.txt .
cp /path/to/nadb-0.1.3-linux-x86_64 nadb && chmod +x nadb
npm ci
for d in my ma ti pg; do bash start.sh $d; done     # MySQL, MariaDB, TiDB, PostgreSQL, in containers
bash start.sh na > nadb.log 2>&1 &
launcher=$!
sleep 40
for d in my na ti ma mastrict pg; do node test.cjs $d; done
python3 score.py                                    # writes summary.json and outcomes.csv
pkill -TERM -P "$launcher" -x nadb
wait "$launcher"
docker rm -f review-my review-ma review-ti review-pg
```

Compare `summary.json` with the recorded results. Container tags can change. From the repository root, `python3 compat/receipts/delete-comparison/recount.py` counts the archived answers without a database.

### The speed of a SELECT for one client

Use fresh servers without a database named `speed`.

```bash
for port in 7810 3306; do
  mysql -h127.0.0.1 -P$port -uroot -e "CREATE DATABASE speed; CREATE TABLE speed.t (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO speed.t VALUES (1,'one'),(2,'two')" || break
  mysqlslap -h127.0.0.1 -P$port -uroot --no-drop --create-schema=speed --concurrency=1 --number-of-queries=20000 --query="SELECT v FROM t WHERE id = 1"
  mysql -h127.0.0.1 -P$port -uroot -e "DROP DATABASE speed"
done
```

Divide elapsed seconds by 20,000 for the mean time per query. The test reads one row in memory on one machine. The MySQL of `mysql-refs.sh` keeps its data in memory and
does not wait for the disk, so do not compare writes with it.

## Is the download the published file?

```bash
curl -LO https://github.com/zakery292/nadb/releases/download/v0.1.8/nadb-0.1.8-linux-x86_64
curl -LO https://github.com/zakery292/nadb/releases/download/v0.1.8/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS       # nadb-0.1.8-linux-x86_64: OK
chmod +x nadb-0.1.8-linux-x86_64 && ./nadb-0.1.8-linux-x86_64 --version
```

This finds a file that was damaged on the way. It does not find a forged release, as the list comes from the same place ([doc 13](13-setup.md), section 4a). GitHub builds the
files from the tag: [runs of `release`](https://github.com/zakery292/nadb/actions/workflows/release.yml).

## What the outcomes mean

Check the exit code and read the report. A successful run can include known differences.

| Test | Good | Not good |
|---|---|---|
| `cargo test`, `npm test` | exit code 0, `0 failed` | a failed test, by name |
| `nadb-sim` | `0 failed`; `unexplained 0` | a line for each failed seed, with the reason. `LIVENESS`: the cluster stood still, nothing is lost. `LOST`: a confirmed write is gone. With `--again` or `--wipes` some fail as the README says |
| `mutants.sh`, `store-mutants.sh`, `power-mutants.sh` | exit code 0, and `caught` on nearly every line. `no promise broken` or `see core test above`: a fault that the simulator is not expected to see. In `store-mutants.sh` one `MISSED`, `merge tie`, is expected | `MISSED`: the tests do not see this fault. It is a gap in the tests, not a fault of nadb. `NOT PLANTED`, `DOES NOT COMPILE`: says nothing |
| `receipts.js` | `ok`: both servers answer as on file. **It does not say that they answer the same** | another answer than on file |
| `check.js` | exit 0 for a completed comparison report | `different`, `refused`: see the list |
| `compare.js` | 0 allows listed exceptions. 3 signals known open differences | 1 includes new differences and missed checks. 2 means the comparison could not run. See [compare.js](../compat/README.md#comparejs) |
| `bank.js` | each line `ok`. The `unsafe` control must detect a lost update | |
| `public-suite.sh` | `"wrong":0`. `knownInMySQL` counts those that MySQL 9.7.4 fails too | 1: something wrong; 2: not measured |
| `sequelize-suite.py` | 0: only failures that are listed with their reason | 1: a new failure, or one that is gone but still listed; 2 and 3: not measured |
| Jepsen | The [judge](../jepsen/bin/judge.py) reports known `REPEATABLE READ` limits separately | An unexpected failure or missed control |
| upgrade tests | every line `ok`, exit code 0 | `BAD` |

If you get something worse than what we say, please tell us: [README](../README.md#trying-to-break-it).

## What none of these tests shows

- **That there are no faults.** The [client answer tests](mutants/answer-20261231.md) cover all permitted orders of up to six events with one proposed write. Separate tests interleave two writes. Longer histories and the network can expose other faults.
- **A real power cut.** They kill programs and compute from recorded files what a cut can leave. Nobody has pulled the plug, nor cut the power of a virtual machine.
- **Wrong clocks and slow networks between real servers.** The simulator has them; Jepsen's runs do not.
- **Nodes on separate machines, over months.** All of this runs on one machine, for minutes or hours.
- **Speed under a real load,** beside MySQL. The single-client run measures only that query on that machine.
- **Your program.** For that run [`nadb check`](12-check.md) on your dump and query log, and then the program itself on a copy.
- **An independent opinion.** We wrote or chose these tests and run them ourselves. The public SQL suite, Sequelize's tests and most of Jepsen's were written by others.
