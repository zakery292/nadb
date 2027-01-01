# nadb — Not Another Database (experimental)

[![SQL and full tests](https://github.com/zakery292/nadb/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/zakery292/nadb/actions/workflows/check.yml?query=branch%3Amain)
[![Jepsen](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml/badge.svg?branch=main)](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml?query=branch%3Amain)
[![Nightly cluster tests](https://github.com/zakery292/nadb/actions/workflows/tests.yml/badge.svg?branch=main)](https://github.com/zakery292/nadb/actions/workflows/tests.yml?query=branch%3Amain)
[![Sequelize integration results](https://raw.githubusercontent.com/zakery292/nadb/results/sequelize.svg)](https://github.com/zakery292/nadb/blob/results/sequelize-report.md)
[![Same answers as MySQL on random statements](https://raw.githubusercontent.com/zakery292/nadb/results/same-answers.svg)](docs/10-mysql-protocol.md#measured-compatibility)

A small SQL database that keeps running when a machine dies. It keeps copies on several machines, switches over by itself, and
speaks MySQL's language, so MySQL programs can connect to it. Version 0.1.5, experimental.

[![Public SQL suite: the result of the last nightly run](https://raw.githubusercontent.com/zakery292/nadb/results/public-suite.svg)](https://github.com/zakery292/nadb/actions/workflows/check.yml)

The number is written by the nightly test, not by hand. `sqllogictest` is the public SQL test suite of the SQLite project: 5.7 million
queries with their right answers, written by others. It is a general SQL suite and belongs to no version of MySQL. MySQL 9.7.4
fails 62 of its statements too: 26 are SQLite's own SQL, and 36 join more than 61 tables. nadb fails the same ones; they are
[listed](compat/public-suite-known.json) and not counted as wrong.
Run it yourself: `scripts/public-suite.sh PORT`. How to repeat every test of ours: [doc 18](docs/18-repeat-the-tests.md).

Sequelize's [paired MySQL integration comparison](docs/sequelize-v6-integration.md) lists the passing, failing, skipped, and hook-blocked tests. The badge above shows the last nightly run.

## 1. Can I drop it in and replace MySQL?

**For some applications, to try it. Not yet for data that you cannot lose.** Your program keeps its MySQL driver (`mysql2` and Sequelize are
tested) and `mysqldump` files load. It will not work without changes if the program needs something from the "No" list below. `nadb check` reads your dump,
migrations or query log and names what would have to change ([doc 12](docs/12-check.md)). What an application can meet that differs:
[compat/receipts](compat/receipts/README.md).

## 2. Which versions of MySQL?

**nadb behaves like MySQL 9.7.4**, and is compared with that version.

| Moving from | Its `mysqldump` file loads into nadb |
|---|---|
| MySQL 5.6.51, the oldest one tried | Yes |
| MySQL 5.7.44, 8.0.46, 8.4.13 | Yes |
| MariaDB 11.8.10 | **No**, not as it is: it names a collation that MySQL and nadb do not have |

This was one small database (two tables, a view, a foreign key, most column types) on 30 December 2026: every row was the same afterwards. It is no proof for
every dump. A program written for 5.6 or 5.7 meets the same changes as when it moves to a new MySQL. We know of no public suite that
gives a score for each version of MySQL.

## 3. What can it do?

| Yes | No |
|---|---|
| Transactions, savepoints, row locks, `GET_LOCK` | Triggers, stored procedures and functions, events |
| Joins, subqueries, `WITH RECURSIVE`, window functions | Full-text search, spatial types |
| JSON columns and functions | `JSON_TABLE` |
| Foreign keys, `CHECK`, generated columns, views, temporary tables | Partitions |
| `ALTER TABLE`, prepared statements, `EXPLAIN` | `LOAD DATA`, `XA` |
| Accounts and rights, TLS, web console | Feeding a MySQL replica (binary log) |
| Switches over by itself when a machine dies; backup and restore | One table spread over many machines |

What is on the "No" list is refused with an error, mostly one that says what to do instead. Two things are taken and do less than in MySQL:
`LOCK TABLES` locks nothing, and `ALTER TABLE ... ADD FULLTEXT INDEX` makes an ordinary index (a search with `MATCH` is refused). Details: [doc 10](docs/10-mysql-protocol.md).

## 4. Jepsen's tests

[Jepsen](https://jepsen.io)'s tests kill, freeze and cut off the machines while programs write, and then look for what is missing. **We run them ourselves;
this is not a review by the Jepsen company.**

| Version | Date | Runs | Confirmed writes | Lost | Old answers |
|---|---|---:|---:|---:|---:|
| 0.1.0 | 29 December 2026 | 56 | 566,035 | **0** | **0** |
| 0.1.2 | [30 December 2026](https://github.com/zakery292/nadb/actions/runs/52843112243) | 56 | 569,683 | **0** | **0** |
| 0.1.3 | [31 December 2026](https://github.com/zakery292/nadb/actions/runs/52897607679) | 56 | 603,517 | **0** | **0** |
| 0.1.4 | [31 December 2026](https://github.com/zakery292/nadb/actions/runs/53022697809) | 56 | 620,895 | **0** | **0** |

- At the isolation level `REPEATABLE READ` six runs of each version failed Jepsen's check. At that level two overlapping transactions can each act on what the other
  is changing. A program that needs protection from this uses `SERIALIZABLE` or `SELECT ... FOR UPDATE`.
- One run kills all machines at once. In that of 0.1.4 28 confirmed `default` writes were gone (0.1.3: 34), which this level allows. They are not in the table.
- In one run of 0.1.0 two nodes refused to start right after they were killed. The test now waits for the old process to end; the table has the repeat, which passed.
- Not tested: power cuts, wrong clocks, slow networks, nodes on separate machines.

The tests are in [`jepsen/`](jepsen/README.md) and run on [GitHub's machines](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml).

## 5. How fast is it beside MySQL?

**Interim test results from the 48-hour test**, 15 hours in. Both databases get the same load at the same time: about 1,030 device messages a second and 400 people using a web application. Both kept up. **MySQL answered faster and needed about a third of the processor time.** nadb wrote to three machines, MySQL to one.

| 1 January 2027, 05:09 to 11:50 UTC | MySQL 8.0.46 | nadb 0.1.5 |
|---|---:|---:|
| Statements per second | 405 | 400 |
| Half answered within | 0.41 ms | 3.3 ms |
| 95 % within | 5.0 ms | 24.8 ms |
| 99 % within | 42 ms | 99 ms |
| Processors used by the database (2 allowed) | about 0.4 | about 1.1 |
| Read from disk, whole machine | 3.7 MB/s | 2.8 MB/s |

Each has 2 processors (Intel Xeon E5-2690 v3), 4 GiB of memory with 2 GB of cache, and spinning disks. This is the load of one application, not the most either can do.

[Machines, settings, load, chart, all readings, and what to know before you compare](benchmarks/2026-12-31/README.md).

---

**What is done and what is next: [`docs/ROADMAP.md`](docs/ROADMAP.md). All numbers: [`docs/STATUS.md`](docs/STATUS.md).** Design: `docs/00` to `17`; start with
`00-testing-charter.md` and `02-write-path.md`.

Do not keep data in it that you cannot lose, and do not expose it to an
untrusted network. With a cluster key the nodes speak TLS to each other, and MySQL clients and
browsers may; `--tls require` makes them. Without a key, or with `--tls off`, whoever can listen
reads everything, passwords for the console included (docs/06, part 6).

## Known faults

**Fixed in 0.1.5:** reads of rows with long texts pushed what is used often out of the memory; `<=>` read the whole table; of several keys
one that finds many rows was taken; a node killed in a large write could take minutes to start ([list](docs/known-faults.md#fixed-in-015)).
**Fixed in 0.1.4:** a second statement hidden in a query ran for every client, which helps an SQL injection; every `UPDATE` failed in MySQL
Connector/J 9.5; after dropping or altering a large table a node could stand still for seconds; short reads waited behind long ones; `USE INDEX`,
`FORCE INDEX` and `IGNORE INDEX` were not followed; a quoted table name with a dot was not found ([list](docs/known-faults.md#fixed-in-014)).
**Fixed in 0.1.3:** with a slow disk the leader could lose the lead over one statement; a node whose storage thread had ended went on
as if nothing was wrong ([list](docs/known-faults.md#fixed-in-013)).
**Fixed in 0.1.2:** a confirmed `default` write could be lost if a machine crashed and the leader was cut off soon after;
a prepared `UPDATE` or `DELETE` given a value that is no date or time is refused instead of run; `NOT BETWEEN` with a `NULL` end missed rows; `OR` of
several ranges of a key reads by the key instead of the whole table; a join of many tables no longer runs for ever ([list](docs/known-faults.md#fixed-in-012)).
**Fixed in 0.1.1:** many strict writes that MySQL refuses because a value is no date or time ran and removed rows ([list](docs/known-faults.md#fixed-in-011)).
**Fixed in 0.1.0**, so upgrade from anything older: confirmed writes could be lost when a node's files were damaged or gone; a former leader
could answer with old data; prepared statements could write other rows after a table was changed; `nadb restore` could run pieces of a dump.

**Still open, the ones to know before you try it:**

- At `default`, two crashes within moments can cost the last confirmed writes. With two data nodes and a witness, erasing the sole
  data copy while the other node is behind can lose even an `instant` write. See [the simulator counts](#confirmed-writes-lost-in-simulation).
- After several failures at once the cluster can stand still although nothing is lost. Since 0.1.1
  `nadb status`, the log and client errors identify the crashed and missing nodes. Keep every node’s files for recovery.
- If `nadb restore` ends early, the rows of the old table can be gone: they go when the new table is made, before its rows are loaded. Restore into an empty database.

**A limitation, not a fault: statements that nobody writes.** An AI made up 26,214 `DELETE`s to be as difficult as possible, such as a date
compared with `TRUE + 0`. How many are answered otherwise than by MySQL 9.7.4:

| nadb 0.1.3 | TiDB 8.5.3 | MariaDB 11.8.10 |
|---:|---:|---:|
| 2,805 | 5,411 | 17,667 |

In 1,408 of its 2,805 nadb deletes a row that MySQL keeps. We know of no program that sends such statements, and to match MySQL in all of them is not
a goal. We used this list while we built nadb, the others did not. [What they are, how it was measured, and why it stays so](docs/unusual-statements.md).

**All known faults, with examples and ways round: [`docs/known-faults.md`](docs/known-faults.md).** Read it before you rely on anything here. In every setup, keep backups.

## Trying to break it

Please do. A fault that you can show helps more than praise.

- **Which version:** the newest release, and name it (`nadb --version`). For `main` name the commit.
- **How to run it:** `nadb try` for a look. For faults of the cluster use three nodes with files of their own ("Running" below),
  so that you can kill, stop, cut off or empty one. `scripts/local-cluster.sh` starts three on one machine.
- **What counts most:** a confirmed write that is gone; an old answer after a new one; rows too many or too few, above all in an
  `UPDATE` or `DELETE`; somebody who reads or writes what they have no right to; a node that takes damaged files for good ones.
  Then: standing still when it should go on, a crash, another answer than MySQL.
- **What it promises:** `default` survives one failure, `instant` a power cut of all nodes, `fast` nothing (docs/02). With several
  failures at once say which level you wrote with.
- **What is known** is in "Known faults" above and, with proof on both servers, in [compat/receipts](compat/receipts/README.md).
  Something worse than what we say there is new: tell us.
- **Our own tests may be wrong too.** Planting a fault in the code and showing that no test sees it is a finding.
- **How to report:** an issue on GitHub with the version, the statements or steps, what you expected and what came. If it lets somebody in,
  please do not write the steps in public first: open an issue that says only that you have one.

## Which tests should be green

[All runs](https://github.com/zakery292/nadb/actions)

| Test | Runs | Should be green |
|---|---|---|
| `tests` on `main` | every night, and by hand | Yes |
| `check` on `main` | every night, and by hand | Yes |
| `quick` on a `check/...` branch | when a change is tried before it goes into `main`: some minutes | Only then may the change go in. Red means it did not. |
| `release` | when a version is tagged | Yes |
| `jepsen` | when a version is published, and by hand | Yes |
| `sequelize` on `main` | every night, and by hand | Yes: the failures we know are listed and do not turn it red |

`tests` simulates clusters with new random faults each night. It can turn red from a fault that is on the
[known list](docs/known-faults.md); it stays red until that is repaired.

## Install

One file, no dependencies: server, commands and web console. From the releases
page, for Linux on x86_64 or aarch64:

```bash
sha256sum --check --ignore-missing SHA256SUMS
chmod +x nadb-*-linux-x86_64 && mv nadb-*-linux-x86_64 nadb
./nadb try                              # three nodes on this machine, to look at
./nadb setup                            # a real cluster on machines that ssh reaches: asks, looks, shows the plan, does it
./nadb setup --web                      # the same as a page in your browser
```

For Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12). What `setup` does, how to
undo it, and the same by hand with `nadb install`:
[`docs/13-setup.md`](docs/13-setup.md).

### Upgrading

```bash
sudo nadb upgrade --check               # which version runs, which is the newest, whose turn it is; changes nothing
sudo nadb upgrade                       # does it, and says when all is well
```

On each machine, one after the other: the witness first, then the data node that does not lead, the leader last. On the wrong one it
changes nothing and says where to go first. **The data stays where it is**; only the program is replaced, and the old one is kept beside it.
If the new version does not start, the old one is put back when that is safe, and you are told. Nothing upgrades by itself.
From 0.1.2 or older, which do not have this command, and from 0.1.3 if the service has its nodes in `NADB_CLUSTER`: download the new file as above and run
`sudo ./nadb upgrade` with that.
Details: [doc 13](docs/13-setup.md), section 4a.

## Layout

| Path | What |
|---|---|
| `crates/nadb-core` | The replication state machine. Sans-IO: no clock, socket, file or OS randomness of its own. |
| `crates/nadb-sim` | Deterministic simulator and checkers (charter T1 + T2). |
| `crates/nadb-store` | The storage engine. |
| `crates/nadb-sql` | Parser, catalog, planner and executor. |
| `crates/nadb-power` | What a power cut or a disk error leaves of the files, for the tests. |
| `crates/nadb` | The server and the command line. |
| `ui`, `compat` | The web console; the comparisons with MySQL. |
| `jepsen` | Jepsen's tests on nadb, under their own licence (EPL 2.0); nothing of it is in the program. |
| `scripts/seeds.sh` | Run seeds one at a time with a wall-clock cap. |
| `scripts/power.sh`, `scripts/power-mutants.sh` | Power cuts and disk errors on the real files, and the planted bugs they must catch. |
| `scripts/parts-test.py` | Takes parts of the directories away, from one node, two or all: a node starts with all of them, waits for a copy with none, and refuses anything between. |
| `scripts/damage-test.py` | Damages, empties or wipes the files of one node while another one is down or behind: no confirmed write may be missing without a word. |
| `scripts/break-in.py` | Tries to get into a cluster without its key or a login. |
| `scripts/console-test.js` | Tries to get at the console's login with a crafted link, in a real browser. |
| `scripts/mutants.sh` | Mutation check: plants known protocol bugs and confirms the simulator catches each one. |

## Running

**Run the tests under a resource limit** on a machine that does other work too: without one they can use up all its memory.

```bash
LIM="systemd-run --user --scope -q -p MemoryMax=3G -p MemorySwapMax=0 -p CPUQuota=300%"
$LIM cargo test --release                                   # some minutes, and more the first time, to build
$LIM ./target/release/nadb-sim --seeds 1000 --threads 3   # batch (ask before long runs)
./target/release/nadb-sim --seed 42 --verbose --mode chaos # replay one seed exactly
```

In `single` the simulator impairs at most one node at a time. In `chaos` it can crash any number together.
A site-wide power cut leaves flushed data on disk. With `--wipes` a disk can instead lose all its files.
An `instant` write needs a majority to flush, but a witness has no rows. In a group with two data nodes
and a witness, when one data node is away the other can confirm both `default` and `instant` writes on one
data copy. If that disk is erased before the second data node catches up, the write is lost.

Topologies include `2d1w` (two data nodes and a witness), `3d` and `4d1w`.

### Confirmed writes lost in simulation

We ran each scenario on the same 2,000 seeds with the simulator of 0.1.3 (31 December 2026; the same seeds always give the same counts).
Each cell gives **lost / confirmed** at that level, with losses per 1,000 in parentheses.

| Scenario | Default | Instant | Fast |
|---|---:|---:|---:|
| `2d1w` chaos | 76 / 3,994,408 (0.019) | 0 / 1,328,058 (0) | 901 / 1,337,219 (0.674) |
| `2d1w` chaos with `--again` | 0 / 3,607,707 (0) | 0 / 1,200,581 (0) | 1,225 / 1,206,479 (1.015) |
| `2d1w` chaos with `--again --wipes` | 710,238 / 913,088 (777.842) | 236,047 / 303,373 (778.075) | 240,047 / 308,174 (778.933) |
| `3d` chaos with `--again` | 3,656 / 4,401,200 (0.831) | 0 / 1,462,330 (0) | 2,685 / 1,469,655 (1.827) |

Run `$LIM ./target/release/nadb-sim --mode chaos --topology 2d1w --start 100000 --seeds 2000 --threads 3`
with the flags in each row. Use `--topology 3d` for the last row.
The simulator injects faults for ten seconds and then lets the cluster recover. With `--again` it repeatedly
crashes one data node and erases another node’s files. In `2d1w` it erases the witness. In `3d` it erases
a data node. Adding `--wipes` lets other crashes erase disks too. The third row includes runs that erase
**both** data disks. These figures describe the injected faults and workload. They cannot predict
how often a running installation loses a write.

With `--again` about one seed in twenty is reported as failed (1,987 of the 2,000 with `--wipes`). In `2d1w` the cluster only stands still at the end, a
[known fault](docs/known-faults.md#open-the-cluster); in `3d` 67 of the 106 have lost `default` writes, the ones in the table.

Read the loss counts even when a run passes. A destroyed sole copy is counted even when the cluster correctly
waits for an operator. A write still on disk but unreadable is reported separately. The simulator fails unexplained
losses at `default` and `instant`. It also checks for two Peacekeepers in one term, inconsistent application,
rollback under a single fault, failure to make progress, an event storm or a panic in the core.

## Real cluster (crates/nadb)

The same core, driven by real TCP and a real write-ahead log, behind a
`nadb` binary that is both server and CLI. Membership is fixed at start-up
for now.

```bash
cargo build --release
scripts/local-cluster.sh start          # 2 data nodes + witness on 127.0.0.1
export NADB_CLUSTER="0=D@127.0.0.1:7100:7200,1=D@127.0.0.1:7101:7201,2=W@127.0.0.1:7102:7202"
nadb status
nadb put order-1 paid --instant         # --fast | (default) | --instant
nadb get order-1                        # from the Peacekeeper; --node N for a local read
nadb bench --n 20000 --conc 16 --level default --verify
nadb top                                # live dashboard; --once prints one frame
scripts/local-cluster.sh kill 1         # SIGKILL a node; start-node 1 brings it back
```

That works on one machine only. For nodes on several, make a cluster key and
give it to every node and every command:

```bash
nadb key new cluster.key                # keep it secret: it opens everything
export NADB_KEY_FILE=cluster.key        # or --key-file cluster.key
```

Then create an account over the MySQL port, on the machine of a node; from
there on that port and the console ask for a login. With a key everything
between nodes is encrypted; MySQL clients and browsers can ask for TLS too, and
`--tls require` makes them. Whose certificate they must trust, and how to change
the key: `docs/06-access-control.md`, section 6.

First numbers (sim box, one machine, 16 connections, 100 B values):
fast 27k writes/s (p50 0.53 ms), default 20k/s (p50 0.76 ms),
instant 5.3k/s (p50 2.9 ms). Failover after `kill -9` of the Peacekeeper:
writes accepted again in ~300 ms (bench reconnects: longest stall 261 ms,
150,000/150,000 writes verified). Eight kill rounds under load with
`--verify`: every acknowledged write present on the new Peacekeeper.

`kill -9` keeps the OS page cache, so it does not test power loss. That is
`scripts/power.sh` (docs/00, T4): it records the file changes of real runs and
checks what a power cut at any of them can leave. Cutting the power of a
virtual machine is to do.

## Storage engine (crates/nadb-store, doc 07)

Versioned and log-structured: every change is stored under (key, log index),
so reads at an index are identical on every replica, `get --at` reads the
past, and a restart replays only the log above the engine's checkpoint.
Flushes and compactions run on a background thread.

```bash
nadb get job:17 --at 2          # time travel, back to the history horizon
nadb scan job: --limit 50       # prefix scan; '*' for everything
scripts/store-mutants.sh        # planted engine bugs the model test must catch
```

Model test: 200 seeds × 600 random steps (writes, deletes, flushes,
compactions, crashes mid-job, reopen + replay, rollbacks) against a plain
in-memory reference. Cluster: 400k writes at 28k/s with flushes and
compactions; `kill -9` of all three nodes; both data nodes return identical
scans at the same index before and after.

## Keeping copies on several machines: what works

- **One machine leads and orders all writes.** If it dies, another takes over by itself. Leading and answering need a majority of the machines.
- **Three levels of safety for each write:** `fast`, `default` and `instant` ([doc 02](docs/02-write-path.md)).
- **A small extra machine without data (a witness)** can give the deciding vote, so two machines with data are enough.
- **No old answers:** a machine that was cut off or frozen must prove that it still leads before it answers ([doc 16](docs/16-read-lease.md), with its limits).
- **A machine that lost its files** gets a whole copy from the leader and catches up.
- **After several failures at once** `nadb status` says why nobody leads, and `nadb go-on` shows what would be lost by going on without a machine.
- **While only one copy of new data is written,** because the other machine with data is away, `nadb status`, the log and the metrics say so (since 0.1.4).
- **Not yet:** adding or removing a machine while the cluster runs.

**How well do our own tests see faults?** On 29 December 2026 we put 40 faults into copies of the code on purpose, to test the tests. They were never in
nadb itself. 13 changed nothing that matters. Of the other 27 our tests caught 20 and missed 7. Tests for three of those seven are in since 0.1.2,
among them the only one that would have lost a confirmed write. The other four have one since 0.1.3, and one of them was a real
fault of nadb: a node did not notice that its storage thread had ended. That is repaired.

A second set of 40 followed on 30 December. Of the 30 that matter, 20 were caught: 19 of 20 in the code that agrees and stores, but
**only 1 of 10 in the code that decides when a client gets its answer** ([all of them](docs/mutants/core-20261230.md)). Tests of three real
machines were written for that, and they now see 7 of 9 of these. In a third set, new places in that same code, they saw 1 of 12
([list](docs/mutants/answer-20261231.md)). Most of those only make an answer later; by reading the code, three could give an old
one, for a moment after a change of leader. None of these faults is in nadb, but a test that would see all of them is still missing. It is being written.

## How far can it grow?

All writes go through one machine, so one cluster writes as fast as that machine can. Adding machines makes it safer, not faster at writing.

| Step | State |
|---|---|
| Make the single leader faster | Being worked on |
| A leader for each database, on different machines | Designed ([doc 03](docs/03-placement.md)), not built |
| One table spread over many machines | Not planned soon: years of work |

If you need that today, nadb is not the right choice. What is done and what is next: [the roadmap](docs/ROADMAP.md).

## Licence

Copyright 2026 Zakery Mattei-Lawson. nadb is free to use, change and pass on under the [Apache License 2.0](LICENSE); keep the [notice](NOTICE) with it.
