# nadb — Not Another Database (experimental)

A small SQL database that keeps running when a machine dies. It keeps copies on several machines, switches over by itself, and
speaks MySQL's language, so MySQL programs can connect to it. Version 0.1.2, experimental.

[![Public SQL suite: the result of the last nightly run](https://raw.githubusercontent.com/zakery292/nadb/results/public-suite.svg)](https://github.com/zakery292/nadb/actions/workflows/check.yml)

The number is written by the nightly test, not by hand. `sqllogictest` is the public SQL test suite of the SQLite project: 5.7 million
queries with their right answers, written by others. It is a general SQL suite and belongs to no version of MySQL. MySQL 9.7.4
fails 62 of its statements too: 26 are SQLite's own SQL, and 36 join more than 61 tables. nadb fails the same ones; they are
[listed](compat/public-suite-known.json) and not counted as wrong.
Run it yourself: `scripts/public-suite.sh PORT`.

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
| Transactions, savepoints, row locks, `GET_LOCK`, `LOCK TABLES` | Triggers, stored procedures and functions, events |
| Joins, subqueries, `WITH RECURSIVE`, window functions | Full-text search, spatial types |
| JSON columns and functions | `JSON_TABLE` |
| Foreign keys, `CHECK`, generated columns, views, temporary tables | Partitions |
| `ALTER TABLE`, prepared statements, `EXPLAIN` | `LOAD DATA`, `XA` |
| Accounts and rights, TLS, web console | Feeding a MySQL replica (binary log) |
| Switches over by itself when a machine dies; backup and restore | One table spread over many machines |

What is on the "No" list is refused with an error that says what to do instead. Details: [doc 10](docs/10-mysql-protocol.md).

## 4. Jepsen's tests

[Jepsen](https://jepsen.io)'s tests kill, freeze and cut off the machines while programs write, and then look for what is missing. **We run them ourselves;
this is not a review by the Jepsen company.**

| Version | Date | Runs | Confirmed writes | Lost | Old answers |
|---|---|---:|---:|---:|---:|
| 0.1.0 | 29 December 2026 | 56 | 566,035 | **0** | **0** |
| 0.1.2 | to follow: the first run on GitHub | | | | |

- At the isolation level `REPEATABLE READ` six runs failed Jepsen's check. MySQL 8.0 fails the same checks: that level promises less than its name says.
- In one run two nodes refused to start right after they were killed. The test now waits for the old process to end; the table has the repeat, which passed.
- Not tested: power cuts, wrong clocks, slow networks, nodes on separate machines.

The tests are in [`jepsen/`](jepsen/README.md) and run on [GitHub's machines](https://github.com/zakery292/nadb/actions/workflows/jepsen.yml).

## 5. How fast is it beside MySQL?

**No numbers yet.** They come from a run of 48 hours that is not finished. They will stand here with all of this:

| | |
|---|---|
| Machine | processor, memory, disk, operating system |
| Versions | nadb and MySQL, with their settings |
| Conditions | number of machines, how safely each write was stored, connections, size of the data, length |
| Result | writes and reads per second, waiting times (middle, slowest 1 %), memory, side by side |

---

**What is done and what is next: [`docs/ROADMAP.md`](docs/ROADMAP.md). All numbers: [`docs/STATUS.md`](docs/STATUS.md).** Design: `docs/00` to `13`; start with
`00-testing-charter.md` and `02-write-path.md`.

Do not keep data in it that you cannot lose, and do not expose it to an
untrusted network. With a cluster key the nodes speak TLS to each other, and MySQL clients and
browsers may; `--tls require` makes them. Without a key, or with `--tls off`, whoever can listen
reads everything, passwords for the console included (docs/06, part 6).

## Known faults

**Fixed in 0.1.2:** a prepared `UPDATE` or `DELETE` given a value that is no date or time is refused instead of run; `NOT BETWEEN` with a `NULL` end missed rows; `OR` of
several ranges of a key reads by the key instead of the whole table; a join of many tables no longer runs for ever ([list](docs/known-faults.md#fixed-in-012)).
**Fixed in 0.1.1:** many strict writes that MySQL refuses because a value is no date or time ran and removed rows ([list](docs/known-faults.md#fixed-in-011)).
**Fixed in 0.1.0**, so upgrade from anything older: confirmed writes could be lost when a node's files were damaged or gone; a former leader
could answer with old data; prepared statements could write other rows after a table was changed; `nadb restore` could run pieces of a dump.

**Still open, the ones to know before you try it:**

- A strict `UPDATE` or `DELETE` can still run where MySQL refuses if the bad date is worked out, stands in a list with a column, or in a subquery's own `WHERE`.
- `BETWEEN` and `IN` of a date with a number, a time of day or `NULL` can still answer differently. Compare dates with dates, written
  as `'2024-01-31'`.
- At `default`, two crashes within moments can cost the last confirmed writes. With two data nodes and a witness, erasing the sole
  data copy while the other node is behind can lose even an `instant` write. See [the simulator counts](#confirmed-writes-lost-in-simulation).
- After several failures at once the cluster can stand still although nothing is lost. Since 0.1.1
  `nadb status`, the log and client errors identify the crashed and missing nodes. Keep every node’s files for recovery.
- If `nadb restore` ends early, the old table can be gone. Restore into an empty database.

**The whole list, with examples and ways round: [`docs/known-faults.md`](docs/known-faults.md).** Read it before you rely on anything here. In every setup, keep backups.

## Trying to break it

Please do. A fault that you can show helps more than praise.

- **Which version:** the newest release, and name it (`nadb --version`). For `main` name the commit.
- **How to run it:** `nadb try` for a look. For faults of the cluster use three nodes with files of their own ("Running" below),
  so that you can kill, stop, cut off or empty one. `scripts/local-cluster.sh` starts three on one machine.
- **What counts most:** a confirmed write that is gone; an old answer after a new one; rows too many or too few, above all in an
  `UPDATE` or `DELETE`; somebody who reads or writes what they have no right to; a node that takes damaged files for good ones.
  Then: standing still when it should go on, a crash, another answer than MySQL 9.7.4.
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
| `check` on a `check/...` branch | when a change is tried before it goes into `main` | Only then may the change go in. Red means it did not. |
| `release` | when a version is tagged | Yes |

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

## Layout

| Path | What |
|---|---|
| `crates/nadb-core` | The replication state machine. Sans-IO: no clock, socket, file or OS randomness of its own. |
| `crates/nadb-sim` | Deterministic simulator and checkers (charter T1 + T2). |
| `crates/nadb-store` | The storage engine. |
| `crates/nadb-sql` | Parser, catalog, planner and executor. |
| `crates/nadb` | The server and the command line. |
| `ui`, `compat` | The web console; the MySQL driver checks. |
| `jepsen` | Jepsen's tests on nadb, under their own licence (EPL 2.0); nothing of it is in the program. |
| `scripts/seeds.sh` | Run seeds one at a time with a wall-clock cap. |
| `scripts/power.sh`, `scripts/power-mutants.sh` | Power cuts and disk errors on the real files, and the planted bugs they must catch. |
| `scripts/parts-test.py` | Takes parts of the directories away, from one node, two or all: a node starts with all of them, waits for a copy with none, and refuses anything between. |
| `scripts/damage-test.py` | Damages, empties or wipes the files of one node while another one is down or behind: no confirmed write may be missing without a word. |
| `scripts/break-in.py` | Tries to get into a cluster without its key or a login. |
| `scripts/console-test.js` | Tries to get at the console's login with a crafted link, in a real browser. |
| `scripts/mutants.sh` | Mutation check: plants known protocol bugs and confirms the simulator catches each one. |

## Running

**On the shared dev box, always run under a resource limit.** An unbounded run used up all memory on 2026-12-26.

```bash
LIM="systemd-run --user --scope -q -p MemoryMax=3G -p MemorySwapMax=0 -p CPUQuota=300%"
$LIM cargo test --release                                   # PR gate, a few seconds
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

We ran each scenario on the same 2,000 seeds.
Each cell gives **lost / confirmed** at that level, with losses per 1,000 in parentheses.

| Scenario | Default | Instant | Fast |
|---|---:|---:|---:|
| `2d1w` chaos | 66 / 3,990,553 (0.017) | 0 / 1,327,355 (0) | 940 / 1,337,559 (0.703) |
| `2d1w` chaos with `--again` | 0 / 3,607,856 (0) | 0 / 1,200,601 (0) | 1,225 / 1,206,466 (1.015) |
| `2d1w` chaos with `--again --wipes` | 710,238 / 913,088 (777.842) | 236,047 / 303,373 (778.075) | 240,047 / 308,174 (778.933) |
| `3d` chaos with `--again` | 3,656 / 4,402,077 (0.831) | 0 / 1,462,614 (0) | 2,694 / 1,469,947 (1.833) |

Run `$LIM ./target/release/nadb-sim --mode chaos --topology 2d1w --start 100000 --seeds 2000 --threads 3`
with the flags in each row. Use `--topology 3d` for the last row.
The simulator injects faults for ten seconds and then lets the cluster recover. With `--again` it repeatedly
crashes one data node and erases another node’s files. In `2d1w` it erases the witness. In `3d` it erases
a data node. Adding `--wipes` lets other crashes erase disks too. The third row includes runs that erase
**both** data disks. These figures describe the injected faults and workload. They cannot predict
how often a running installation loses a write.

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
scripts/store-mutants.sh        # planted engine bugs the model test must catch (4/4)
```

Model test: 200 seeds × 600 random steps (writes, deletes, flushes,
compactions, crashes mid-job, reopen + replay, rollbacks) against a plain
in-memory reference. Cluster: 400k writes at 28k/s with flushes and
compactions; `kill -9` of all three nodes; both data nodes return identical
scans at the same index before and after.

## Status of the replication core (2026-12-28)

- Core: election, replication, the three durability levels, the witness (receives only entries already flushed on the Peacekeeper), and amnesia-safe recovery (a data node that crashed does not vote until it has caught up, or until f+1 healthy peers have set its voting bar; a witness and a node that was stopped cleanly vote at once).
- Simulator: random faults plus targeted scenarios (cut off the Peacekeeper; amnesia: a follower lags, another crashes with memory-only acks, the Peacekeeper is cut off; and Raft figure 8). Protocol knobs (batch size, timeouts) vary per seed.
- **Planted bugs: not all are caught.** The nine written by hand (`scripts/mutants.sh`) are, two of them only in 1–2 of 1,000 seeds.
  Of 40 put in at random places of the core, the answer path and the log on 29 December 2026, 27 mattered: the tests of the
  crates and the simulator caught 20 and missed 7. One of the seven would have lost a confirmed write when the Peacekeeper
  changes. They were planted, they are not in nadb; the missing tests are being written. This says how much our tests see, and it
  was measured without the tests on real servers.
- Bugs found by the simulator, all fixed: duplicated refusals caused unbounded resends; Peacekeeper–witness empty-Append ping-pong; a checker false positive (a cut-off old Peacekeeper may still ack `fast` writes, which its level allows to be lost).
- Log compaction and snapshot transfer (doc 07 §6): segmented log with a durable base; a wiped follower copies the Peacekeeper's state (2.1 GB in 3 minutes across machines, no elections) and catches up.
- Since then: pre-vote, flow control, a stall fault in the simulator, the storage engine (doc 07), SQL tables and the reference application restore (doc 08: 113 of 113 dev tables restored on three machines, Peacekeeper killed mid-load without loss).
- `nadb check` tells what of a MySQL database would have to change before it can move here (doc 12): it runs the dump, migrations and a query log on a nadb of its own and names file, line and reason.
- Everything else, and what is not built: `docs/ROADMAP.md`.

## Scale-out path (how far one cluster goes)

One cluster is one replicated log, so all its writes are ordered by one
Peacekeeper on one machine: tens of thousands of statements per second
today, an estimated 100–300 k small writes/s once tuned. That is far above
what the reference application writes. Beyond it, in order of cost:

1. **Faster single group**: group many statements per log entry, pipeline
   instead of one statement at a time.
2. **One group per database** (doc 03): each database has its own
   Peacekeeper, placed on different machines, so total writes grow with
   the number of machines. A single table still lives on one machine.
3. **Ranges: one table split across many groups** (the CockroachDB / TiKV
   model). The only way to millions of writes per second into one table;
   needs transactions across groups. Years of work; nothing built so far
   blocks it (a group is an instance of the core).
