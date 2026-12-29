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

- **Damaged or emptied files on a node can lose confirmed writes, without an error.** A node whose log
  was damaged in the middle cuts it there and goes on as if it had never had the rest; one whose
  directory was emptied starts as a new node. If the other data node is healthy and up to date, it
  brings them back. If the other data node was behind and both start together, the shortened data was
  served as if it were everything: seen in our tests with three data nodes **and with two and a
  witness**. If the files of all nodes are gone, they start an empty cluster and say nothing. Played with
  three data nodes: one was stopped, 20 rows were confirmed by the other two, both were killed and one of them emptied;
  all three started again answered "0 rows" in 3 of 3 runs, without an error, and the rows were cut from the last disk
  that held them. **Never start a node with an emptied directory while another node is down, behind or just starting.**
  With the fix the cluster waits instead, and the rows stay. Being fixed: such a node must refuse (R10).
- **With two data nodes and a witness, a confirmed write can be on one data disk only.** The witness
  keeps no rows, only that a write happened. If the other data node is down or behind, the
  Peacekeeper's disk and the witness are enough to confirm, at `default` and at `instant`. If that
  one disk is then lost or damaged, the write cannot be brought back. Three data nodes reduce
  this. In every setup, keep backups.
- **A confirmed write can be lost when the leading node changes while another node copies the whole state,** and the
  new leading node then fails as well, before it has sent its last writes again. Three things must meet: a node that was
  away long enough to need a full copy, a change of the leading node during it, and a second failure right after.
  Found 29 December 2026 in a test of the protocol, then shown with real servers whose copy was slowed down on purpose:
  in 3 of 3 clusters confirmed writes were left on the lost node's disk only, and the other two stopped answering. With
  the fix 3 of 3 kept every write. It comes with the next versions.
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
- **The read lease has a gap: in a rare moment an old answer is still possible.** A node that has just asked whether it may
  stand for election can hear the old Peacekeeper again, promise it not to elect another, and then go on with the election
  all the same when the answer comes. The old one, cut off again in that moment, may answer one more read from its old
  state, for half an election timeout at most. Found on 29 December 2026 by reading the code, then
  shown in a test of the protocol at default settings, with two data nodes and a witness and with three data nodes; not
  seen on running servers. No setting avoids it. Lowering `--election-ms` node by node opens a second, longer one: stop all
  nodes for that. Both are
  repaired in the next version, which is being tested.
- **At `--durability instant` a `SELECT` can show a write that a power cut then takes back.** It sees a write as soon
  as two data nodes have it in memory, some milliseconds before it is on their disks and its writer is told. If all
  nodes lose power in that moment, the row can be gone although somebody has read it. Writes that were confirmed are
  not lost by this. MySQL does the same without its binary log, and not with it, which is its default. Found on 29 December 2026.
- **A named lock (`GET_LOCK`) ends when its Peacekeeper is cut off,** and the connection that held it is closed. Before
  this version two clients could hold it for a moment. What a client does outside the database after it lost its
  connection is not stopped by that, as with MySQL.
- **The console's table view shows the node it is open on.** On a node that follows it can be a
  moment behind, without any fault. Queries through MySQL are not affected. Part of R9.
- **Versions before this one can have run pieces of a dump that `nadb restore` loaded.** Of stored procedures, functions, events
  and some triggers, pieces of the body ran as statements: an `INSERT` put its row in, a `DROP TABLE` took a table away. A plain
  `mysqldump` was enough if a trigger had a `/* comment */` in its body. Whole tables with a text in a `CHECK`, a generated
  column or an expression default were left out (NOT CREATED in the report). `SET sql_mode` in a file was passed over: with
  `NO_BACKSLASH_ESCAPES` a text with a backslash was stored changed, and called identical; what `mysqldump` writes by itself
  is not hit by that. Fixed, but not in what is loaded already: if you loaded such a dump, load it again into an empty cluster.
- **A prepared statement after `USE` runs in the new database.** MySQL keeps the one it was
  prepared in. Only a program that changes its database and goes on with statements prepared
  before is hit, but its writes go to the wrong tables. The fix is written and being tested.
- **Change no tables while the nodes run different versions.** A following node older than 29 December 2026 types a
  prepared statement by the columns before the change: `v = ?` with `007` also finds, updates and deletes the row with `7`.
- **A `DELETE` with a text that is no number or no date can delete rows where MySQL deletes none.** Two cases, both open:
  `DELETE FROM t WHERE IF(g = 1, 'b-7', i) = 0`, with `i` a number, takes the text as 0 and deletes; MySQL in strict mode,
  its default, refuses the statement (1292). And without strict mode a prepared `DELETE FROM t WHERE d <=> ?`, with `d` a
  date and a text that is no date, deletes the rows where `d` is NULL; MySQL deletes none. Found 29 December 2026.
- **A date or time column compared with what is no date or time can empty the table, at the default settings.** On a
  `DATE` or `DATETIME`, `DELETE FROM t WHERE d > -1`, `d <> -1`, `d <> 1.5`, `d <> TRUE` or `d > 20240231` deleted every
  row; on a `TIME`, `v < 'x'`, `v <> '25:61:00'`, `v < 8400000` or `v <> 6000` (there is no minute 60). MySQL refuses each
  of these (1292) and deletes nothing. The same with `UPDATE`, and on a `TIME` with `BETWEEN` and an empty text. On a
  `DECIMAL`, `v <> ''` deletes all rows but those with 0, MySQL refuses it. Real dates, times and numbers are compared
  rightly. Without strict mode `d <= -1` also deletes the rows with `0000-00-00`, MySQL none. Found 29 December 2026,
  being fixed. (Until about 08:30 UTC we said here that strict mode refuses the negative numbers. It does not.)
- **A change of any table can make a prepared statement write or delete other rows.** If some table is made, altered or
  dropped between its prepare and its run, also one it does not name, a parameter inside `COALESCE`, `IF` or `LEAST` is
  taken as it was sent and not in the type MySQL gives it. `DELETE ... WHERE COALESCE(d, ?) = '2024-05-06'` given
  `2024-5-6` deleted nothing, MySQL 4 rows; `DELETE ... WHERE IF(g = 1, ?, i) = 0` given `b-7` deleted 4 rows, MySQL
  refuses it. A parameter compared with a column directly (`s = ?`, `i < ?`, `s IN (?, ?)`) was right in our tests
  as long as its own column kept its type (next point), and so was every one with no change of a table in between. Until the fix is out, change no tables while programs with
  prepared statements run. Found 29 December 2026; the fix is written and being tested.
- **After a change of a column's type, a prepared statement can write other rows.** One that was prepared before
  through a view and failed in between, because the column was gone for a moment (error 1356), can run on another node by the old type:
  `DELETE ... WHERE v <> ?` with `'007'` also deleted the row with `7`. The fix of this one is written and being checked.
  And without a view: prepared while `d` is a `DATE`, `DATETIME` or `TIME`, run after `d` became a `VARCHAR`. MySQL still
  reads the parameter as a date, nadb as plain text: `DELETE ... WHERE d <> ?` given `2024-5-6` also deleted the row with
  `2024-05-06`, `d < ?` deleted both of two rows and MySQL none, `d = ?` found nothing. This is being repaired; until
  then prepare such statements again after the change. Found 29 December 2026.
- **Versions before 29 December 2026 lost the keys on `a` in `ALTER TABLE t DROP COLUMN a, ADD COLUMN a ...`,** a
  `UNIQUE` one too, and duplicates were stored from then on. Fixed, but a lost key does not come back by itself:
  how to look for it and put it back is in [doc 10](docs/10-mysql-protocol.md), "ALTER TABLE".
- **Versions older than this one can delete too much with `TIME IN (SELECT text ...)`:** they compare as times, MySQL
  as texts, and so find rows that are not equal. Fixed.
- **`DELETE FROM t WHERE d > 20240231`, with `d` a `DATE`, deletes every row,** also with MySQL's default settings: a number
  that is no date of the calendar is taken as no lower end at all, `>=` and `99999999` too. MySQL deletes the later rows
  only, or refuses (1292). Compare with real dates. Found 29 December 2026; the fix is written and being tested.
- **A `BETWEEN` with a date that has a zero as its month or day takes too many rows, in a `DELETE` too.** With
  `sql_mode` without `NO_ZERO_IN_DATE`, `DELETE ... WHERE v BETWEEN '2024-00-31' AND '2024-05-13'` deleted all of five
  rows, MySQL three: nadb reads such a bound as `0000-00-00`. `v = '2024-00-31'` is refused with 1525, also where
  MySQL finds the row. Found 29 December 2026, being fixed.
- **`ALTER VIEW` in versions older than this one can let people read what they have no right to.** It forgot
  `SQL SECURITY INVOKER` and the `DEFINER` of the view: from then on everyone who may read the view read with the
  rights of whoever altered it. Fixed: it keeps both, as in MySQL. The upgrade does not repair a view that was altered
  before, for nadb no longer knows what it said. Look at every such view with `SHOW CREATE VIEW`, and say it anew where
  it is wrong: `ALTER DEFINER = ... SQL SECURITY INVOKER VIEW v AS SELECT ...`.
- **Make your views again after an upgrade from a version older than this one** (29 December 2026, 02:50 UTC), at least those with a
  subquery of their own, and those whose `GROUP BY`, `ORDER BY` or `HAVING` names something that is a column and a
  title too. When the right column is later renamed or dropped, such an old view can take the name from somewhere
  else, and a `DELETE` through it can delete other rows. nadb cannot repair them by itself: it no longer knows which
  table was meant.
- **Versions older than this one took a table with the same name twice,** `CREATE TABLE t (a INT, a INT)`, and lost
  the value of the second column: `1, 2` was stored as `1, 1`. Now refused with 1060, as in MySQL. A table made that way
  still opens; make it again.
- **Turning one type into another can store a wrong value.** Of 45,570 such writes and `ALTER`s in strict mode, every
  type into every type, 719 stored something else than MySQL, and 3,671 were refused. Without strict mode: 2,130 and
  9,765. For example the bytes `'12'` copied from a `VARBINARY` into an `INT` become 12594. Values written straight
  into their own type were equal in 310 of 312. All numbers: [compat/receipts/matrix.md](compat/receipts/matrix.md).
- **A date or time used as a number can be read as its first digits only.** `NOT tm`, `IF(tm, ...)` and `WHERE tm`, with
  `tm` a `TIME`, take `00:05:00` for 0: `DELETE FROM t WHERE NOT tm` also deleted that row, MySQL only those with `00:00:00`.
  `d & 255`, `SIN(d)`, `STDDEV(d)`, `SUM(tm) OVER ()` and `(SELECT MAX(tm) ...) + 0` count with 2024 for `2024-01-31` or 10 for
  `10:00:00`. `d + 0`, `SUM(d)` and comparisons are right. And `SUM(DISTINCT s)` of texts counts `'2'` and `'2.0'` both. Found 29
  December 2026; the fix is written and being tested.
- **`nadb restore` takes the row security off a table that it makes again.** The file drops the table, and its policies go
  with it: the new one is open to everyone who has a grant on it, and the report does not say so. Set the policies again
  before you let accounts in. Found 29 December 2026; it is going to refuse such a table.
- **`nadb restore` can leave you without the old table.** A file drops a table and makes it again; if the new one is
  refused only because of a foreign key to a table that is not there, the old one is gone already. The import ends with an
  error and names the table (NOT CREATED). MySQL's client does the same. Load into an empty database, or keep a backup.
- **"Identical" in the report of `nadb restore` means: nadb holds the rows of the file as nadb read it.** The MySQL server is
  not asked. Compare some rows of your own before you rely on it.
- **32 faults that we know are listed with their proof** in [compat/receipts](compat/receipts/README.md),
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
