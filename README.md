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
  A node that got a copy does not vote and cannot lead for 30 s after its start; a new cluster waits for nothing.
- **A data node that fell far behind can stay behind.** If it needs a whole copy, and its `term` in `nadb status` is higher
  than that of the leading node, it gets no copy and its `applied` stands still. No write is lost and no answer is
  wrong, but this node is no second copy meanwhile. Restarting the leading node ends it; a clean restart of the node
  that is behind may not. Found in the simulator only (7 cases, each ended so); the repair comes with the next version.
- **When two of three nodes fail at once and one of them has lost its files, the cluster waits and gives no answer,**
  also after all three run again. A write may have been confirmed by just those two, and no node can know. Nothing is
  thrown away: keep the directory of every node, and start each one with its own files if they are still there. There is
  no command yet to go on with what is left, and `nadb status` does not say the reason (docs/02, part 5).
- **Do not put a node's directory back from a copy.** Not from a backup of the files and not by
  returning a virtual machine to a snapshot: the node has then forgotten what it confirmed, and nothing
  in the directory shows it. Two leaders in one term or lost writes can follow. Start the node with an
  empty directory instead; it gets a copy from the others. One file put back is noticed, except an older
  `hardstate` that lacks only votes from the last 100 ms before a power cut (docs/02, part 5).
- **Do not use what was built from `main` on 29 December 2026 from 09:25 UTC until 0.1.0 was put there** (commits 1353653 to 2271498). It can
  delete rows that every other version and MySQL keep: `DELETE ... WHERE DATE(d) = 20240101101112` took every row of that day. The
  change that did it is taken out; it is in no release.
- **`IFNULL`, `COALESCE`, `IF` or `CASE` of a text and a number, compared with a text, can take the wrong rows, in a
  `DELETE` too.** `DELETE FROM t WHERE IFNULL(name, 0) = 'x'` also deletes the rows where `name` is NULL, at the default settings;
  MySQL keeps them. MySQL makes the whole expression a text, nadb compares row by row, and the number 0 equals any text that
  is no number. With `<>` and `NOT IN` it takes too few rows. Until it is repaired give both the same type: `IFNULL(name, '0')`
  or `COALESCE(name, CAST(i AS CHAR))` are right. With a parameter, `IF(g = 1, ?, i)`, it happens after a change of the table;
  without one such an `IF` finds too little with `LIKE` and `REGEXP`. Found 29 December 2026, being fixed.
- **A node whose disk is full while it takes a copy from the others does not stop.** It asks for the copy again and again and says so only in its log
  (`snapshot fetch failed: No space left on device`). It confirms nothing meanwhile, so the cluster has one copy less than it
  seems. Look for a node whose `applied` in `nadb status` stands still.
- **With more than three nodes, never let two be without their files at the same time.** Each waits to hear all the others first, so
  neither gets a copy. The others go on with every confirmed row, but with five nodes they stop at the next failure. We know no way out yet.
- **If a background thread of the store fails, the node does not notice.** Should the thread that writes tables to disk, merges
  files or writes the list of files end by an error inside it, the node goes on without a word: it confirms writes, which are in its log, and
  after some time a write can hang. We have not seen such an error; we made one on purpose. A node that hangs so must be killed
  and started again. Found 29 December 2026, the repair is written: the node will stop and say why.
- **At `default`, two crashes shortly after each other can cost the last confirmed writes, even if the third node has them on
  its disk.** A `default` write is confirmed when two nodes hold it, and promises to survive one failure. If two of three crash
  within moments, come back, and hear each other but not the third (a bad network just then), they go on without it, and it drops
  what only it still had. Seen once in 2,000 runs of one set-up of the simulator. `instant` writes were all kept.
- **Several failures at once can leave the database standing still, although one node has all the data.** With three data nodes:
  one has lost its files, one has crashed and is back, one is healthy. The healthy one needs the vote of the second, the second
  waits for two healthy nodes, and the first waits for a Peacekeeper to copy from. Nothing is lost and no wrong answer is given,
  but nothing is answered either. Seen in the simulator (2 of 100 runs with crashes, power cuts and wiped disks together).
  The way out, only for a cluster that stands still. Tried with three nodes, five, and four with a witness, not needed with four data
  nodes and harmful there. One node lost its files while another was down: if those files still exist, start that
  node with them and do nothing else. If they are gone, start it with an empty directory. Be sure that this node had really stopped: `nadb status` says `DOWN` also of
  one that runs and is only slow or cut off, and if it still has its files, the `kill -9` below can lose confirmed `default` writes
  that only it has. Leave the node that `nadb status` calls
  `recovering` running. Check that the `follower` shows the same number under `buffer` and `on-disk`, stop that one with `kill -9` (a
  normal stop does not help) and start it again. In 10 of 10 tries the cluster went on within 2 s with every confirmed row.
  Confirmed `instant` writes are then all there; `default` writes of the last moment before the first crash can be missing if the
  `follower` was cut off or behind at that time.
- **Versions before 0.1.0 can lose confirmed writes: please upgrade,** in the order below. (1) With damaged or
  missing files a node started all the same, as if it had never had what was in them; with another node down or behind,
  confirmed writes were gone without an error (played with real servers: 20 confirmed rows, 3 of 3 runs). It refuses now. (2) When the leading node changed while another node
  copied the whole state, and the new leading node then failed as well, a confirmed write could be lost (3 of 3 clusters whose copy was slowed down on purpose). (3) With three
  data nodes, one of them lost and another in need of a whole copy, a new leading node could refuse to send it. Nothing
  was confirmed for some time (between 4 and 74 s in three tests on real servers; 1 to 2 s now), and no write was lost by it. Found in our tests, not reported from a running cluster.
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
  Do not replace a node or empty its directory in between: nodes from before 0.1.0 cannot give a copy to one of 0.1.0. It
  waits, the others go on; upgrade them, and it gets its copy.
- **The read lease of the versions before 0.1.0 had a gap: in a rare moment an old answer was still possible.** A node
  that had just asked whether it may stand for election could hear the old Peacekeeper again, promise it not to elect
  another, and go on with the election all the same when the answer came. The old one, cut off again in that moment, could
  answer from its old state for half an election timeout at most. Found on 29 December 2026 by reading the code and then
  shown in a test of the protocol, at default settings; not seen on running servers. A node started again with less than
  half the `--election-ms` could do so for longer. Fixed: a node that has promised gives no vote, itself included.
- **At `--durability instant` a `SELECT` can show a write that a power cut then takes back.** It sees a write as soon
  as two data nodes have it in memory, some milliseconds before it is on their disks and its writer is told. If all
  nodes lose power in that moment, the row can be gone although somebody has read it. Writes that were confirmed are
  not lost by this. MySQL does the same without its binary log, and not with it, which is its default. Found on 29 December 2026.
- **A named lock (`GET_LOCK`) ends when its Peacekeeper is cut off,** and the connection that held it is closed. Before
  this version two clients could hold it for a moment. What a client does outside the database after it lost its
  connection is not stopped by that, as with MySQL.
- **The console's table view shows the node it is open on.** On a node that follows it can be a
  moment behind, without any fault. Queries through MySQL are not affected. Part of R9.
- **Versions before 0.1.0 can have run pieces of a dump that `nadb restore` loaded.** Of stored procedures, functions, events
  and some triggers, pieces of the body ran as statements: an `INSERT` put its row in, a `DROP TABLE` took a table away. A plain
  `mysqldump` was enough if a trigger had a `/* comment */` in its body. Whole tables with a text in a `CHECK`, a generated
  column or an expression default were left out (NOT CREATED in the report). `SET sql_mode` in a file was passed over: with
  `NO_BACKSLASH_ESCAPES` a text with a backslash was stored changed, and called identical; what `mysqldump` writes by itself
  is not hit by that. Fixed, but not in what is loaded already: if you loaded such a dump, load it again into an empty cluster.
- **Change no tables while the nodes run different versions.** A following node older than 29 December 2026 types a
  prepared statement by the columns before the change: `v = ?` with `007` also finds, updates and deletes the row with `7`.
- **A `DELETE` with a text that is no number or no date can delete rows where MySQL deletes none.** Two cases, both open:
  `DELETE FROM t WHERE IF(g = 1, 'b-7', i) = 0`, with `i` a number, takes the text as 0 and deletes; MySQL in strict mode,
  its default, refuses the statement (1292). And without strict mode a prepared `DELETE FROM t WHERE d <=> ?`, with `d` a
  date and a text that is no date, deletes the rows where `d` is NULL; MySQL deletes none. Found 29 December 2026.
- **`NULLIF` of a date or time beside a number or a text, and a `YEAR` beside a parameter, can delete rows where MySQL deletes
  none.** So in every version until now, and an `UPDATE` is hit in the same way. Without strict mode a prepared `DELETE FROM t WHERE
  NULLIF(d, ?) = 2024`, given 20240101 and then `'NaN'`, takes every row whose `d` is in 2024; MySQL takes none. In strict mode too:
  `NULLIF(d, 0) = 2024` written out does the same, and a prepared `NULLIF(tm, ?) IS NOT NULL` given 5 also takes the row with
  `00:00:05`. The first value a statement is given can do it, and so can a value of another kind after others (a number,
  then a text): with `NULLIF`, and with `COALESCE`, `IFNULL`, `LEAST`, `GREATEST`, `IF` or `+` of a `YEAR` and a parameter. Until it is
  repaired write such a condition without them (`d <> 0 AND YEAR(d) = 2024`). Found 29 December 2026, next to be repaired.
- **What a prepared statement works out from a parameter can be stored as another text than in MySQL.** Of 3,332
  prepared statements (`COALESCE`, `IF`, `CASE`, `LEAST`, `GREATEST`, `+` of a column of each kind and a parameter) 415
  answer or store something else; in 305 of them only zeros at the end differ. `UPDATE t SET o = n + ?`, a `DECIMAL` given
  `1.50`, puts `9.000000000000000000000000000000` into the text column `o`, MySQL `9.00`; in a number column it is
  right. The other 110 are other values, most of them with `TIME`: `WHERE IF(g = 1, ?, n) = '2024-05-06'` given
  `2024-5-6` finds a row in MySQL and none here. No change of a table is needed for it. Found 29 December 2026, next to be fixed.
- **Versions before 0.1.0 can write other rows with a prepared statement.** Four ways, fixed (a fifth, with `IF`, is above). If any table
  was made, altered or dropped between its prepare and its run, a parameter inside `COALESCE`, `IF` or `LEAST` was taken
  as it was sent: `DELETE ... WHERE COALESCE(d, ?) = '2024-05-06'` given `2024-5-6` deleted nothing, MySQL 4 rows, and
  `DELETE ... WHERE IF(g = 1, ?, i) = 0` given `b-7` deleted 4 rows, MySQL refuses it. After `USE` it ran in the new
  database and not in the one it was prepared in. And one prepared through a view, whose column was then made a
  `VARCHAR`, gone for a moment and back, could compare texts and not numbers on a node that follows: `v <> ?` with `'007'`
  also deleted the row with `7`. And one prepared beside a `DATE`, `DATETIME` or `TIME` column that was then made a `VARCHAR`
  compared texts: `DELETE ... WHERE d <> ?` given `2024-5-6` also deleted the rows of that day. What was written so
  stays: look at such rows if tables changed while programs ran.
- **Versions before 29 December 2026 lost the keys on `a` in `ALTER TABLE t DROP COLUMN a, ADD COLUMN a ...`,** a
  `UNIQUE` one too, and duplicates were stored from then on. Fixed, but a lost key does not come back by itself:
  how to look for it and put it back is in [doc 10](docs/10-mysql-protocol.md), "ALTER TABLE".
- **Versions before 0.1.0 can delete too much with `TIME IN (SELECT text ...)`:** they compare as times, MySQL
  as texts, and so find rows that are not equal. Fixed.
- **A date or time column compared with what is no date or time can empty the table, at the default settings.** On a
  `DATE` or `DATETIME`, `DELETE FROM t WHERE d > -1`, `d <> -1`, `d <> 1.5`, `d <> TRUE` or `d > 20240231` deleted every
  row; on a `TIME`, `v < 'x'`, `v <> '25:61:00'`, `v < 8400000` or `v <> 6000` (there is no minute 60). MySQL refuses each
  of these (1292) and deletes nothing. The same with `UPDATE`, and on a `TIME` with `BETWEEN` and an empty text. On a
  `DECIMAL`, `v <> ''` deletes all rows but those with 0, MySQL refuses it. Real dates, times and numbers are compared
  rightly. Without strict mode `d <= -1` also deletes the rows with `0000-00-00`, MySQL none. Found 29 December 2026.
  A repair was made and taken out again: it was wrong in other comparisons. It comes back when it is wrong in none that was right.
- **A `BETWEEN` with a date that has a zero as its month or day takes too many rows, in a `DELETE` too.** With
  `sql_mode` without `NO_ZERO_IN_DATE`, `DELETE ... WHERE v BETWEEN '2024-00-31' AND '2024-05-13'` deleted all of five
  rows, MySQL three: nadb reads such a bound as `0000-00-00`. `v = '2024-00-31'` is refused with 1525, also where
  MySQL finds the row. Found 29 December 2026, not repaired yet.
- **More writes that MySQL refuses in a STRICT mode and nadb does not:** an `ENUM`, a `YEAR` or a `JSON` beside a constant that is none of
  its values, a `DATE` or `DATETIME` beside `20240513.5`: `DELETE ... WHERE v <> 20240513.5` empties a table with a `DATETIME`.
- **`ALTER VIEW` in versions before 0.1.0 can let people read what they have no right to.** It forgot
  `SQL SECURITY INVOKER` and the `DEFINER` of the view: from then on everyone who may read the view read with the
  rights of whoever altered it. Fixed: it keeps both, as in MySQL. The upgrade does not repair a view that was altered
  before, for nadb no longer knows what it said. Look at every such view with `SHOW CREATE VIEW`, and say it anew where
  it is wrong: `ALTER DEFINER = ... SQL SECURITY INVOKER VIEW v AS SELECT ...`.
- **Make your views again after an upgrade from a version older than this one** (29 December 2026, 02:50 UTC), at least those with a
  subquery of their own, and those whose `GROUP BY`, `ORDER BY` or `HAVING` names something that is a column and a
  title too. When the right column is later renamed or dropped, such an old view can take the name from somewhere
  else, and a `DELETE` through it can delete other rows. nadb cannot repair them by itself: it no longer knows which
  table was meant.
- **Versions before 0.1.0 took a table with the same name twice,** `CREATE TABLE t (a INT, a INT)`, and lost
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
  December 2026; repaired after 0.1.0.
- **While tables are created, altered or dropped without a pause, a prepared statement can be refused with error 1205.**
  `this node does not have the last change to a table yet; nothing was done, try again` is meant so: nothing was written, a
  transaction stays open, send the statement again. The node waits for the last change of any table, not only of its
  own. With up to 50 changes a second none of 97,000 statements was refused (on a node that follows the slowest 1 % took
  up to 101 ms); with about 400 a second most were, on that node. Load a schema first, then start the programs.
- **`nadb restore` takes the row security off a table that it makes again.** The file drops the table, and its policies go
  with it: the new one is open to everyone who has a grant on it, and the report does not say so. Set the policies again
  before you let accounts in. Found 29 December 2026; it is going to refuse such a table.
- **`nadb restore` can leave you without the old table.** A file drops a table and makes it again; if the new one is
  refused only because of a foreign key to a table that is not there, the old one is gone already. The import ends with an
  error and names the table (NOT CREATED). MySQL's client does the same. Load into an empty database, or keep a backup.
- **"Identical" in the report of `nadb restore` means: nadb holds the rows of the file as nadb read it.** The MySQL server is
  not asked. Compare some rows of your own before you rely on it.
- **40 faults that we know are listed with their proof** in [compat/receipts](compat/receipts/README.md),
  beside MySQL's own answers. That list is as long as what we have asked so far, not as what there is.
- **`FLOAT` columns differ from MySQL.** A plain `FLOAT` stores the same number but shows more digits,
  and made into text (`CONCAT`, `CAST AS CHAR`) 0.1 reads 0.10000000149011612. `FLOAT(10,3)` is stored
  without rounding to three decimals. `DOUBLE` and `DECIMAL` do not have this. In work; see
  `compat/receipts`.
- **Under many faults at once writes stop.** With fewer than two healthy nodes nadb refuses rather
  than guesses. In our Jepsen runs that lasted up to 70 seconds.

Jepsen's tests are run by us; this is not a review by the Jepsen company. The records will be
attached to each release.

## Trying to break it

Please do. A fault that you can show helps more than praise.

- **Which version:** the newest release, and name it (`nadb --version`). For `main` name the commit.
- **How to run it:** `nadb try` for a look. For faults of the cluster use three nodes with files of their own ("Running" below),
  so that you can kill, stop, cut off or empty one. `scripts/local-cluster.sh` starts three on one machine.
- **What counts most:** a confirmed write that is gone; an old answer after a new one; rows too many or too few, above all in an
  `UPDATE` or `DELETE`; somebody who reads or writes what they have no right to; a node that takes damaged files for good ones.
  Then: standing still when it should go on, a crash, another answer than MySQL 8.0.
- **What it promises:** `default` survives one failure, `instant` a power cut of all nodes, `fast` nothing (docs/02). With several
  failures at once say which level you wrote with.
- **What is known** is in "Known faults" above and, with proof on both servers, in [compat/receipts](compat/receipts/README.md).
  Something worse than what we say there is new: tell us.
- **Our own tests may be wrong too.** Planting a fault in the code and showing that no test sees it is a finding.
- **How to report:** an issue on GitHub with the version, the statements or steps, what you expected and what came. If it lets somebody in,
  please do not write the steps in public first: open an issue that says only that you have one.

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
