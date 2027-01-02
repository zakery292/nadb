# nadb — Not Another Database (experimental)

[![SQL and full tests](https://github.com/zakery292/nadb/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/zakery292/nadb/actions/workflows/check.yml?query=branch%3Amain)
[![Jepsen](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml/badge.svg?branch=main)](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml?query=branch%3Amain)
[![Cluster tests](https://github.com/zakery292/nadb/actions/workflows/tests.yml/badge.svg?branch=main)](https://github.com/zakery292/nadb/actions/workflows/tests.yml?query=branch%3Amain)
[![Sequelize integration results](https://raw.githubusercontent.com/zakery292/nadb/results/sequelize.svg)](https://github.com/zakery292/nadb/blob/results/sequelize-report.md)
[![Same answers as MySQL on random statements](https://raw.githubusercontent.com/zakery292/nadb/results/same-answers.svg)](docs/10-mysql-protocol.md#measured-compatibility)

A small SQL database that keeps running when a machine dies. It keeps copies on several machines, switches over by itself, and
speaks MySQL's language, so MySQL programs can connect to it. Version 0.1.8, experimental.

**0.1.8 is the version you can download** ([releases](https://github.com/zakery292/nadb/releases)). It repairs a [security fault of views](docs/known-faults.md#fixed-in-018) that 0.1.7 has. This page may be ahead of it; the documents
of 0.1.8 are at the [tag v0.1.8](https://github.com/zakery292/nadb/tree/v0.1.8). What came with 0.1.6 or later is marked, and the figures marked 0.1.7 were measured with that version.

**What a confirmed write is worth:** when nadb says yes to an SQL write, it is on the disks of a majority of the machines. It survives the crash of any of them, of all
of them, and a power cut of the whole site, as long as the disks survive. That is how it comes since 0.1.7, with nothing to set. In Jepsen's tests of 0.1.7 none of
605,019 confirmed writes was lost ([the tests](#4-jepsens-tests)), and in our simulator none of 5.3 million in which machines crashed, lost power and were cut off
([the counts](#confirmed-writes-lost-in-simulation)).

[![Public SQL suite: the result of the last nightly run](https://raw.githubusercontent.com/zakery292/nadb/results/public-suite.svg)](https://github.com/zakery292/nadb/actions/workflows/check.yml)

The number is written by the nightly test, not by hand. `sqllogictest` is the public SQL test suite of the SQLite project: 5.7 million
queries with their right answers, written by others. It is a general SQL suite and belongs to no version of MySQL. MySQL 9.7.4
fails 62 of its statements too: 26 are SQLite's own SQL, and 36 join more than 61 tables. nadb fails the same ones; they are
[listed](compat/public-suite-known.json) and not counted as wrong.
Run it yourself: `scripts/public-suite.sh PORT`. How to repeat every test of ours: [doc 18](docs/18-repeat-the-tests.md).

Sequelize's [paired MySQL integration comparison](docs/sequelize-v6-integration.md) lists the passing, failing, skipped, and hook-blocked tests. The badge above shows the last nightly run.

## 1. Can I drop it in and replace MySQL?

**For some applications, to try it.** It is young: keep a backup, as with every database, and try your program first. Your program keeps its MySQL driver (`mysql2` and Sequelize are
tested) and `mysqldump` files load. It will not work without changes if the program needs something that your version does not have ("What can it do?" below). `nadb check` reads your dump,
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

| Since 0.1.5 | Since 0.1.6 | New in 0.1.8 | Not there |
|---|---|---|---|
| Transactions, savepoints, row locks, `GET_LOCK` | [Triggers](docs/14-triggers.md) | [Stored functions](docs/21-functions.md) that read | Functions that write |
| Joins, subqueries, `WITH RECURSIVE`, window functions | [Stored procedures](docs/20-procedures.md), with `CALL` | [Scheduled events](docs/22-events.md) | Partitions |
| JSON columns and functions | `LOAD DATA LOCAL INFILE`, [off until you switch it on](docs/10-mysql-protocol.md#load-data-local-infile) | [`LOAD DATA INFILE`](docs/10-mysql-protocol.md#load-data-infile) of a file on the server, off until you name a folder; `JSON_TABLE` | `LOAD XML` |
| Foreign keys, `CHECK`, generated columns, views, temporary tables | [Full-text search](docs/19-fulltext.md), a first form: one column for each index, `IN BOOLEAN MODE`, words without operators | Natural language mode, scores, operators, several columns in one index | `WITH QUERY EXPANSION` |
| `ALTER TABLE`, prepared statements, `EXPLAIN` | [Databases without tables](docs/10-mysql-protocol.md#databases), and their default character set | `DROP INDEX` without writing the table again | Spatial types |
| Accounts and rights, TLS, backup and restore | The server says it is `9.7.4-nadb` (0.1.5 names an older MySQL) | What runs differently from MySQL can be [refused](docs/12-check.md#refuse-it-when-it-is-sent) | `XA` |
| [Web console](ui/README.md) | In the console: versions of the nodes, a button that looks for updates, SQL that only reads, [backups](docs/11-backup.md#console-backups), [codes at the login](docs/console-security.md) | | Feeding a MySQL replica (binary log) |
| Another machine takes over when one dies | [`nadb hand-over`](docs/16-read-lease.md#handing-over-the-lead): the lead goes to another machine before a planned stop | | One table spread over many machines; adding a machine while the cluster runs |

Everything new in 0.1.8, also what got faster: [the list](docs/ROADMAP.md#new-in-018).

What is missing is refused with an error, mostly one that says what to do instead. Some things are taken and do less than in MySQL: `LOCK TABLES` locks nothing,
an `ENGINE` is ignored (since 0.1.8 a node can [refuse these](docs/12-check.md#refuse-it-when-it-is-sent)), and in 0.1.5 `ALTER TABLE ... ADD FULLTEXT INDEX` made an ordinary index (a search with `MATCH` is refused there). Details:
[doc 10](docs/10-mysql-protocol.md).

Triggers, procedures, full-text indexes and database defaults can be made once **every** machine with data runs 0.1.6 or newer. Before you put a machine back to 0.1.5, drop
the triggers, procedures and full-text indexes ([upgrading](docs/known-faults.md#upgrading)).

## 4. Jepsen's tests

[Jepsen](https://jepsen.io)'s tests kill, freeze and cut off the machines while programs write, and then look for what is missing. **We run them ourselves;
this is not a review by the Jepsen company.**

| Version | Date | Runs | Confirmed writes | Lost | Old answers |
|---|---|---:|---:|---:|---:|
| 0.1.0 | 29 December 2026 | 56 | 566,035 | **0** | **0** |
| 0.1.2 | [30 December 2026](https://github.com/zakery292/nadb/actions/runs/52843112243) | 56 | 569,683 | **0** | **0** |
| 0.1.3 | [31 December 2026](https://github.com/zakery292/nadb/actions/runs/52897607679) | 56 | 603,517 | **0** | **0** |
| 0.1.4 | [31 December 2026](https://github.com/zakery292/nadb/actions/runs/53022697809) | 56 | 620,895 | **0** | **0** |
| 0.1.5 | [1 January 2027](https://github.com/zakery292/nadb/actions/runs/53136131270) | 56 | 603,758 | **0** | **0** |
| 0.1.6 | [1 January 2027](https://github.com/zakery292/nadb/actions/runs/53159685968) | 56 | 590,997 | **0** | **0** |
| 0.1.7 | [2 January 2027](https://github.com/zakery292/nadb/actions/runs/53225431899) | 56 | 605,019 | **0** | **0** |
| 0.1.8 | [2 January 2027](https://github.com/zakery292/nadb/actions/runs/53305431027) | 56 | 563,161 | **0** | **0** |

- At the isolation level `REPEATABLE READ` six runs of each version failed Jepsen's check. At that level two overlapping transactions can each act on what the other
  is changing. A program that needs protection from this uses `SERIALIZABLE` or `SELECT ... FOR UPDATE`.
- Some runs kill all machines at once. At `instant`, which the whole test of 0.1.7 used, none of their writes was lost. In older tests one of them was at `default`,
  which allows a loss then: 28 writes in that of 0.1.4, 34 in that of 0.1.3. They are not in the table.
- In one run of 0.1.0 two nodes refused to start right after they were killed. The test now waits for the old process to end; the table has the repeat, which passed.
- Not tested: power cuts, wrong clocks, slow networks, nodes on separate machines.

The tests are in [`jepsen/`](jepsen/README.md) and run on [GitHub's machines](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml).

## 5. How fast is it beside MySQL?

**Reading single rows, as fast as MySQL.** nadb 0.1.7 with three machines' worth of copies, and one MySQL server, each on four CPUs, sysbench, 2 January 2027. Each second:

| Load | Connections | nadb 0.1.6 | nadb 0.1.7 | MySQL 9.7.4 |
|---|---:|---:|---:|---:|
| One row by its key | 1 | 27,780 | 40,379 | 40,592 |
| One row by its key | 16 | 103,439 | **161,893** | 160,748 |
| One row by its key | 100 | 76,776 | **125,334** | 116,939 |
| One row by its key, prepared | 16 | 95,071 | 145,437 | 174,146 |
| Reads only, 16 queries in each transaction | 16 | 2,923 | 3,965 | 6,427 |
| Count over ten short ranges | 16 | 21,728 | 23,925 | 69,782 |
| Writes only, 6 in each transaction | 100 | (3,225) | **2,179** | 2,095 |
| Writes only, 6 in each transaction | 16 | (4,441) | 551 | 668 |

Longer reads are where MySQL is still clearly ahead. In brackets: 0.1.6 confirmed writes from memory. 0.1.7 waits until they are on disk, as MySQL does, so how fast it
writes depends on how fast the disks confirm. 0.1.8 writes faster and reads about the same: [beside 0.1.7 and MySQL](docs/STATUS.md#018-beside-017-and-mysql-974). [All 24 loads, settings and limits](docs/STATUS.md#017-beside-016-and-mysql-974).

**A real application, for 48 hours: interim results with 0.1.5**, 15 hours in. Both databases get the same load at the same time: about 1,030 device messages a second and 400 people using a web application. Both kept up. **MySQL answered faster and needed about a third of the processor time.** nadb wrote to three machines, MySQL to one.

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

**What is done and what is next: [`docs/ROADMAP.md`](docs/ROADMAP.md). All numbers: [`docs/STATUS.md`](docs/STATUS.md).** Design: `docs/00` to `20`; start with
`00-testing-charter.md` and `02-write-path.md`.

Do not expose it to an
untrusted network. With a cluster key the nodes speak TLS to each other, and MySQL clients and
browsers may; `--tls require` makes them. Without a key, or with `--tls off`, whoever can listen
reads everything, passwords for the console included (docs/06, part 6).

## Known faults

What each version repaired, and what is still wrong, is in [`docs/known-faults.md`](docs/known-faults.md). **Use the newest release.** The gravest faults of older ones:

| Up to and with | What could happen |
|---|---|
| 0.1.4 | In a subquery tied to the outer row by a key, a condition that names no column (`AND 1 = 0`, `AND NULL`, a parameter that is false) was left out from the 16th outer row on: wrong answers, and wrong rows changed by `UPDATE` and `DELETE`, without an error |
| 0.1.4 | An account with wide rights on all databases could change or drop the one that holds the accounts. Without accounts, clients got in without a password |
| 0.1.3 | A second statement hidden in a query ran for every client, which helps an SQL injection. Every `UPDATE` failed in MySQL Connector/J 9.5 |
| 0.1.2 | A node whose storage had stopped went on as if nothing was wrong |
| 0.1.1 | A confirmed `default` write could be lost if a machine crashed and the leader was cut off soon after |
| 0.1.0 | Strict `UPDATE`s and `DELETE`s that MySQL refuses, because a value is no date or time, ran and changed rows |
| before 0.1.0 | Confirmed writes could be lost when files were damaged or gone; old data could be answered; `nadb restore` could run pieces of a dump |

**Still open, the ones to know before you try it:**

- A confirmed write is as safe as the disks it is on. With two data nodes and a witness, while one data node is away, new data is on one disk only: if that
  disk is destroyed before the other is back, it is gone. `nadb status` says so while it lasts. Three data nodes do not have this.
- Who sets `--durability default` himself trades this for speed: two crashes within moments can then cost the last writes.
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
- **What it promises:** `instant`, which every SQL write has unless you set `--durability default`, survives a power cut of all nodes, `default` one failure, `fast` nothing (docs/02). With several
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
| `tests` | for every pull request to `main`, every night, and by hand | Yes: without it nothing goes into `main` |
| `check` | for every pull request to `main`, every night, and by hand | Yes: without it nothing goes into `main` |
| `quick` on a `check/...` branch | when a change is tried, before its review: some minutes | Only then is it reviewed |
| `release` | when a version is tagged | Yes |
| `jepsen` | once before a version is published, and for a change to how writes are confirmed or stored | Yes: without it nothing is published |
| `sequelize` on `main` | every night, and by hand | Yes: the failures we know are listed and do not turn it red |

`tests` simulates clusters with new random faults each time. It can turn red from a fault that is on the
[known list](docs/known-faults.md); it stays red until that is repaired.

## Install

One file, no dependencies: server, commands and web console. Download `nadb-0.1.8-linux-x86_64` (or `-aarch64`) and `SHA256SUMS`
from the [releases page](https://github.com/zakery292/nadb/releases), then in that folder:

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
data copy. If that disk is erased before the second data node catches up, the write is lost. Three data nodes do not have this gap.

Topologies include `2d1w` (two data nodes and a witness), `3d` and `4d1w`.

### Confirmed writes lost in simulation

The same 2,000 seeds for each row, with the simulator of 0.1.7 (2 January 2027; the same seeds always give the same counts).
Each cell gives **lost / confirmed**. SQL writes are at `instant` unless you choose otherwise.

| What happens, again and again for ten seconds | `instant` (as it comes) | `default` | `fast` |
|---|---:|---:|---:|
| Three data nodes (`3d`): crashes of any number together, power cuts, cut networks | **0** / 1,498,777 | 4 / 4,492,377 | 1,256 / 1,503,036 |
| The same, and one data node loses all its files each time (`--again`) | **0** / 1,298,466 | 0 / 3,900,738 | 1,553 / 1,304,536 |
| Two data nodes and a witness (`2d1w`): crashes, power cuts, cut networks | **0** / 1,328,058 | 76 / 3,994,408 | 901 / 1,337,219 |
| The same, and the witness loses all its files each time (`--again`) | **0** / 1,200,581 | 0 / 3,607,707 | 1,225 / 1,206,479 |
| `2d1w`, and the disks of the data nodes are erased as well (`--again --wipes`) | 236,047 / 303,373 | 710,238 / 913,088 | 240,047 / 308,174 |

In the last row the disks that held the data were destroyed, mostly both of them. No database keeps data without a disk; the row is there to show what is counted.
In 0.1.3 the second row lost 3,656 `default` writes.

Run `$LIM ./target/release/nadb-sim --mode chaos --topology 2d1w --start 100000 --seeds 2000 --threads 3`
with the topology and flags of each row.
The simulator injects faults for ten seconds and then lets the cluster recover. With `--again` it repeatedly
crashes one data node and erases another node’s files. In `2d1w` it erases the witness. In `3d` it erases
a data node. Adding `--wipes` lets other crashes erase disks too. These figures describe the injected faults and workload. They cannot predict
how often a running installation loses a write.

With `--again` about one seed in twenty is reported as failed (105 in `2d1w`, 92 in `3d`; 1,987 of the 2,000 with `--wipes`): the cluster stands still at the end, a
[known fault](docs/known-faults.md#open-the-cluster). Nothing is lost in those, and a person can set it going again.

Read the loss counts even when a run passes. A destroyed sole copy is counted even when the cluster correctly
waits for an operator. A write still on disk but unreadable is reported separately. The simulator fails unexplained
losses at `default` and `instant`. It also checks for two Peacekeepers in one term, inconsistent application,
rollback under a single fault, failure to make progress, an event storm or a panic in the core.

## Real cluster (crates/nadb)

The same core with real TCP and a real log, in one program `nadb` that is both the server
and the commands. Which machines belong to the cluster is set at the start and cannot change while it runs.
This is how to run it from the source; to install a release see "Install" above.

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

`nadb bench` measures your own cluster; with `--verify` it reads every confirmed write back.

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

The store has a model test: random writes, deletes, flushes, compactions, crashes and restarts, compared with a plain table in memory
([doc 07](docs/07-storage-engine.md)).

## Keeping copies on several machines: what works

- **One machine leads and orders all writes.** If it dies, another takes over by itself. Leading and answering need a majority of the machines.
- **A confirmed write is on the disks of a majority** (`instant`). Two weaker and faster levels can be chosen: `default` and, for key-value commands, `fast` ([doc 02](docs/02-write-path.md)).
- **A small extra machine without data (a witness)** can give the deciding vote, so two machines with data are enough.
- **No old answers:** a machine that was cut off or frozen must prove that it still leads before it answers ([doc 16](docs/16-read-lease.md), with its limits).
- **A machine that lost its files** gets a whole copy from the leader and catches up.
- **After several failures at once** `nadb status` says why nobody leads, and `nadb go-on` shows what would be lost by going on without a machine.
- **While only one copy of new data is written,** because the other machine with data is away, `nadb status`, the log and the metrics say so (since 0.1.4).
- **Not yet:** adding or removing a machine while the cluster runs.

**How well do our own tests see faults?** We put faults into copies of the code on purpose, at places chosen by chance, to test the tests. They were never in nadb
itself. Of two sets of 40, 57 matter. **The tests of 0.1.7 catch 56 of the 57**; when the sets were made, on 29 and 30 December 2026, they caught 40. Each miss got a
test, and one of them led us to a real fault, repaired in 0.1.3. The last one changes nothing in today's code: what it hides is now noticed elsewhere, with a test of its own.
[All 57, and what caught each](docs/mutants/again-20270102.md).

Faults that the tests were written for are the easier exam. Of 20 new ones that they had never seen, in the code that decides when a client gets its answer, they
caught 16 ([which, and the four missed](docs/mutants/answer-20261231.md#a-separate-exam)).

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
