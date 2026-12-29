# nadb — Not Another Database (experimental)

A small, true-quorum, high-availability SQL database, started for a production IoT monitoring platform ("the reference application"). The design has four parts:
- one Raft group per placement, with consensus and failover built into the server
- data nodes plus witness voters
- row-change replication with per-write durability (`fast`, default, `--instant`)
- the MySQL wire protocol: `mysql2`, Sequelize and `mysqldump` files work; not all of MySQL does yet

**What is done and what is next: [`docs/ROADMAP.md`](docs/ROADMAP.md).**
Design: `docs/00` to `13`; start with `00-testing-charter.md` and `02-write-path.md`.

Do not keep data in it that you cannot lose, and do not expose it to an
untrusted network. With a cluster key the nodes speak TLS to each other, and MySQL clients and
browsers may; `--tls require` makes them. Without a key, or with `--tls off`, whoever can listen
reads everything, passwords for the console included (docs/06, part 6).

## Known faults

- **Damage to the last write, together with a power cut, is not seen.** A node that finds its log
  damaged (a flipped bit, a piece missing or in the wrong place) refuses to start, so that it cannot
  help to go on without confirmed writes. One case looks like a write that was simply cut short: the
  power goes, and the disk has lost or damaged something from the last moment before, although it
  had said that it was safe. If other nodes are down or damaged as well then, confirmed writes can
  be lost (docs/02, part 5).
- **Two data nodes and a witness can lose confirmed writes to one broken disk.** The witness keeps
  no rows. While one data node is down or behind, new writes are on the other one only. If that disk
  breaks then, nobody has them, and the cluster stops. Three data nodes do not have this gap.
  In every setup, keep backups.
- **A new cluster has to be called new.** A node that starts with an empty directory cannot know
  whether it lost its data. It waits for a copy from the others and does not vote before. Every node
  of a new cluster is therefore started once with `--new-cluster` (`nadb setup` and `nadb try` do it).
- **When two of three nodes fail at once and one of them has lost its files, the cluster waits and gives no answer,**
  also after all three run again. A write may have been confirmed by just those two, and no node can know. Nothing is
  thrown away: keep the directory of every node, and start each one with its own files if they are still there. There is
  no command yet to go on with what is left, and `nadb status` does not say the reason (docs/02, part 5).
- **Do not put a node's directory back from a copy.** Not from a backup of the files and not by
  returning a virtual machine to a snapshot: the node has then forgotten what it confirmed, and nothing
  in the directory shows it. Two leaders in one term or lost writes can follow. Start the node with an
  empty directory instead; it gets a copy from the others. One file put back is noticed, except an older
  `hardstate` that lacks only votes from the last 100 ms before a power cut (docs/02, part 5).
- **Versions before this one can lose confirmed writes: please upgrade,** in the order below. (1) With damaged or
  missing files a node started all the same, as if it had never had what was in them; with another node down or behind,
  confirmed writes were gone without an error. It refuses now. (2) When the leading node changed while another node
  copied the whole state, and the new leading node then failed as well, a confirmed write could be lost. (3) With three
  data nodes, one of them down and one in need of a whole copy, a new leading node could refuse to send it, and nothing
  was confirmed until the third came back. Found in our tests, not reported from a running cluster.
- **Versions without the read lease (before 29 December 2026, 05:45 UTC) can answer with old data: please upgrade, in the order below.** When the leading node
  (the Peacekeeper) was frozen or cut off and woke up after another node had taken over, it could still answer from
  its old state, `SELECT ... FOR UPDATE`, "0 rows changed" and "duplicate entry" included. Confirmed writes were not
  lost by it. Side by side on one busy machine, a frozen Peacekeeper and 12 reads waiting for it: the version before
  gave old answers in 22 of 60 clusters, this one in 0 of 60, with all 720 reads answered. A node now answers only
  while a majority has promised it not to elect another. That rests on clocks: no node's clock may run twice as
  fast as another's, and **a virtual machine that is paused or moved while its clock stands still is not covered**: stop
  the node first. How it works, what it does not cover and how to repeat each test: [docs/16](docs/16-read-lease.md).
  Not yet run on this version: our full Jepsen set.
- **Upgrade in this order: the witness, then the data node that does not lead, the Peacekeeper last,** one at a time,
  and never while a node is down. Otherwise nothing can be read until the others are upgraded. On its first start with
  this version a node does not vote for 30 s; go on when `nadb status` shows that it votes. `nadb install` refuses
  another order. While versions are mixed, change no tables and rely on no `GET_LOCK` ([docs/13](docs/13-setup.md)).
- **At `--durability instant` a `SELECT` can show a write that a power cut then takes back.** It sees a write as soon
  as two data nodes have it in memory, some milliseconds before it is on their disks and its writer is told. If all
  nodes lose power in that moment, the row can be gone although somebody has read it. Writes that were confirmed are
  not lost by this. MySQL does the same without its binary log, and not with it, which is its default. Found on 29 December 2026.
- **A named lock (`GET_LOCK`) ends when its Peacekeeper is cut off,** and the connection that held it is closed. Before
  this version two clients could hold it for a moment. What a client does outside the database after it lost its
  connection is not stopped by that, as with MySQL.
- **The console's table view shows the node it is open on.** On a node that follows it can be a
  moment behind, without any fault. Queries through MySQL are not affected. Part of R9.
- **Do not load a dump with stored procedures, functions, triggers or events by `nadb restore`.** It cuts their
  bodies at each `;` and runs pieces of them as statements: an `INSERT` in a procedure nobody called put its row
  into a table, a `DROP TABLE` took a table away. Dump without `--routines` and `--events`, and with
  `--skip-triggers` (mysqldump writes triggers unless told not to). If you have loaded such a dump, load it again
  into an empty cluster. Found 29 December 2026, the fix is written and being checked. Some MySQL 8 dumps also lose
  whole tables with a text in a `CHECK`, a generated column or a default: the report says NOT CREATED.
- **`nadb restore` passes over `SET sql_mode` in a file.** With `NO_BACKSLASH_ESCAPES` a text with a backslash is
  stored changed, and the report still says "identical": that word means "as nadb read the file". What `mysqldump`
  writes by itself is not hit; files made or changed by hand can be. Found 29 December 2026, being fixed.
- **A prepared statement after `USE` runs in the new database.** MySQL keeps the one it was
  prepared in. Only a program that changes its database and goes on with statements prepared
  before is hit, but its writes go to the wrong tables. The fix is written and being tested.
- **Change no tables while the nodes run different versions.** A following node older than 29 December 2026 types a
  prepared statement by the columns before the change: `v = ?` with `007` also finds, updates and deletes the row with `7`.
- **After a change of a column's type, a prepared statement can write other rows.** One that was prepared before
  through a view and failed in between, because the column was gone for a moment (error 1356), can run on another node by the old type:
  `DELETE ... WHERE v <> ?` with `'007'` also deleted the row with `7`. Shown only for a view, and only in this
  order. The fix is written and being checked.
- **Versions before 29 December 2026 lost the keys on `a` in `ALTER TABLE t DROP COLUMN a, ADD COLUMN a ...`,** a
  `UNIQUE` one too, and duplicates were stored from then on. Fixed, but a lost key does not come back by itself:
  how to look for it and put it back is in [doc 10](docs/10-mysql-protocol.md), "ALTER TABLE".
- **Versions older than this one can delete too much with `TIME IN (SELECT text ...)`:** they compare as times, MySQL
  as texts, and so find rows that are not equal. Fixed.
- **`ALTER VIEW` can let people read what they have no right to.** It forgets `SQL SECURITY INVOKER` and the
  `DEFINER` of the view: from then on everyone who may read the view reads with the rights of whoever altered it.
  Shown: a user without a right to a table read its rows after an administrator's `ALTER VIEW`. MySQL keeps both.
  Look at every view that was altered with `SHOW CREATE VIEW`. Found 29 December 2026, being fixed.
- **Make your views again after an upgrade from a version older than this one** (29 December 2026, 02:50 UTC), at least those with a
  subquery of their own, and those whose `GROUP BY`, `ORDER BY` or `HAVING` names something that is a column and a
  title too. When the right column is later renamed or dropped, such an old view can take the name from somewhere
  else, and a `DELETE` through it can delete other rows. nadb cannot repair them by itself: it no longer knows which
  table was meant.
- **Turning one type into another can store a wrong value.** Of 45,570 such writes and `ALTER`s in strict mode, every
  type into every type, 719 stored something else than MySQL, and 3,671 were refused. Without strict mode: 2,130 and
  9,765. For example the bytes `'12'` copied from a `VARBINARY` into an `INT` become 12594. Values written straight
  into their own type were equal in 310 of 312. All numbers: [compat/receipts/matrix.md](compat/receipts/matrix.md).
- **30 faults that we know are listed with their proof** in [compat/receipts](compat/receipts/README.md),
  beside MySQL's own answers. That list is as long as what we have asked so far, not as what there is.
- **`FLOAT` columns differ from MySQL.** A plain `FLOAT` stores the same number but shows more digits,
  and made into text (`CONCAT`, `CAST AS CHAR`) 0.1 reads 0.10000000149011612. `FLOAT(10,3)` is stored
  without rounding to three decimals. `DOUBLE` and `DECIMAL` do not have this. In work; see
  `compat/receipts`.
- **Under many faults at once writes stop.** With fewer than two healthy nodes nadb refuses rather
  than guesses. In our Jepsen runs that lasted up to 70 seconds.

Jepsen's tests are run by us; this is not a review by the Jepsen company. The records will be
attached to each release.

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

Modes:
- `single`: at most one node impaired at a time. Default and instant writes must never be lost.
- `chaos`: any number of crashes, including a site-wide power cut. Only instant writes must survive.

Topologies: `2d1w` (two data nodes and a witness), `3d`, `4d1w`.

A run fails on any of: two Peacekeepers in one term, a confirmed write lost or replaced, two nodes applying different entries, applied entries rolled back under single fault, no progress after faults heal, an event storm, or a panic in the core.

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
- **32,000 seeds pass** with log compaction and snapshots on (6,000 single-fault + 2,000 chaos for each of 2d1w/3d/4d1w/2d) on a dedicated simulation box.
- **Mutation check: every planted bug is caught.** At 100 seeds 7 of 9 are caught; the two 4d1w ones are rare (1–2 per 1,000 seeds, before and after pre-vote) — a known weak spot of the scenarios.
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
