# Known faults of nadb 0.1.0

Everything we know to be wrong, with what to do about it. The section on unreleased repairs lists faults that still affect 0.1.0.
Each repair has a test. The differences from MySQL with their proof are in [`receipts`](../compat/receipts).

- [Open: the cluster](#open-the-cluster)
- [Open: SQL and restore](#open-sql-and-restore)
- [Limits, and what to know when running it](#limits)
- [Upgrading](#upgrading)
- [Unreleased repairs](#unreleased-repairs)
- [Fixed in 0.1.0, but older versions have them](#fixed-in-010)

## Open: the cluster

- **In 0.1.0 a data node needs much more memory than its cache, and the system can kill it at its limit.** Once the block cache is
  full and old blocks make way for new ones, 0.1.0 takes about 1.6 times what it counts for the cache. Seen in a test with a real
  application: 4 GB of memory, `--cache-mb 2048` (nadb allows up to three quarters without a word), and the leading node was killed
  three times in 25 minutes; MySQL did the same work in 2.3 GB. The other node took over each time, statements on their way got an
  error; every row we could check that had been confirmed was still there. **With 0.1.0 leave `--cache-mb` at its default (a quarter
  of the memory).** In development the buffers are used again and the cache shrinks before the limit: with 768 MiB, where 0.1.0
  was killed, it ran 15 minutes and 11 million replaced blocks. After such a moment the cache stays small until the restart. A jump
  in memory faster than the check (four times a second) can still reach the limit. `nadb_resident_bytes` in `/metrics` shows the use.
  Reproduce on a disposable node with `scripts/cache-memory-test.js`.
- **In 0.1.0 a long SELECT can end with error 1053 after 120 seconds** even with every node healthy. The server stops
  waiting for the first answer on either data node's port. Its message about a possible lack of a majority is misleading.
  Ask in smaller parts along the primary key. In development the wait no longer limits a read. Time spent computing
  rows also does not count against a client's delivery rate. KILL, `max_execution_time` and loss of leadership still
  interrupt reads. The regression test is [long-read-test.py](../scripts/long-read-test.py).
- **A data node that fell far behind can stay behind.** If it needs a whole copy, and its `term` in `nadb status` is higher
  than that of the leading node, it gets no copy and its `applied` stands still. No write is lost and no answer is
  wrong, but this node is no second copy meanwhile. Restarting the leading node ends it; a clean restart of the node
  that is behind may not. Found in the simulator only (7 cases, each ended so); the repair comes with the next version.
- **When two of three nodes fail at once and one of them has lost its files, the cluster waits and gives no answer,**
  also after all three run again. A write may have been confirmed by just those two, and no node can know. Nothing is
  thrown away: keep the directory of every node, and start each one with its own files if they are still there. There is
  no command yet to go on with what is left, and `nadb status` does not say the reason (docs/02, part 5).
- **A node whose disk is full while it takes a copy from the others does not stop.** It asks for the copy again and again and says so only in its log
  (`snapshot fetch failed: No space left on device`). It confirms nothing meanwhile, so the cluster has one copy less than it
  seems. Look for a node whose `applied` in `nadb status` stands still.
- **With more than three nodes, never let two be without their files at the same time.** Each waits to hear all the others first, so
  neither gets a copy. The others go on with every confirmed row, but with five nodes they stop at the next failure. We know no way out yet.
- **If a background thread of the store fails, the node does not notice.** Should the thread that writes tables to disk, merges
  files or writes the list of files end by an error inside it, the node goes on without a word: it confirms writes, which are in its log, and
  after some time a write can hang. We have not seen such an error; we made one on purpose. A node that hangs so must be killed
  and started again. Found 29 December 2026, the repair is written: the node will stop and say why.
- **When two of three nodes crash within moments of each other, the last confirmed `default` writes can be lost.**
  The client can even hear success after both crashes. One node was already down. The second received the write in
  memory and sent a reply, then crashed before flushing it. The reply reached the Peacekeeper after the crash.
  If the two restart and elect a leader without the write, the third can drop its copy, even one on disk.
  An earlier set of 2,000 simulations saw one loss with the third node cut off. All `instant` writes survived.
  The simulator also reproduced a confirmation after both crashes. The `default` guarantee covers one failure.
  Use `instant` to wait for a majority to flush the write to disk. See [the write path](02-write-path.md).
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
  **From the next release on, not in 0.1.0:** `nadb go-on` for the case that a node will not come back with its files. It first only shows
  what may be lost and gives a code that is good for exactly this state; see [the write path](02-write-path.md). Known limit: with five data
  nodes of which two came back empty at the same time, those two still wait for each other.
- **Under many faults at once writes stop.** With fewer than two healthy nodes nadb refuses rather
  than guesses. In our Jepsen runs of 0.1.0 that lasted up to 93 seconds. In that run the test had killed the only
  node with the newest rows and left it down for 92 of them; the other data node lacked confirmed rows, so it must not take over. The first
  write came 1.4 seconds after the node was started again. In other runs the wait was up to 23
  seconds although a restarted node with all sampled rows and the witness, or a second data node, were running and connected. A node that
  crashed waits to hear two others, as it cannot know whether it lost what it had confirmed from memory. Five such waits, rebuilt with
  live servers, are as long with the change that lets such a node vote for the one that led before it: in all five the third
  node was away, and writes went on about a second after it was back and connected (8 seconds in one case, where the network was cut again). So these waits last as long as the third node is away.
- **A node started within moments of a `kill -9` can refuse to start:** `a node is running with ...`. The old process has not let go of its
  files yet. New in 0.1.0; seen once in our Jepsen runs, two nodes stayed down. As a service it is started again after 2 seconds; with a
  script of your own, wait until the old process is gone, or try again. In the development version, `nadb serve` logs the wait once
  and retries for up to 10 seconds. If the directory is still locked it refuses to start. `nadb log cut` still refuses at once.

Jepsen's tests are run by us; this is not a review by the Jepsen company. The records will be
attached to each release.

## Open: SQL and restore

### Which rows a write changes

**A known predicate error could hide a different row after a write.**
The checker used the SQL of a write to classify the result of reading the
table. Even an unrelated change to another column could pass with
`--allow-open`. The [separate read check](../compat/README.md#which-rules-can-hide-a-row-after-a-write)
reports every such difference. No exemption was added.

In particular, **a prepared DELETE on a TIME list can remove extra rows**.
In `between/1234/184.1`, `DELETE FROM bt WHERE h IN (?, ?)` given the text
`10203` and NULL left two rows where MySQL kept three. In
`between/1235/138.1` only one of three survived. See also
`between/1236/23.1` and `between/1236/103.1`. Check the keys on a
disposable copy before using such a write.

Replaying the original `between` and `jsondocs` samples on 0.1.0
(`e9e6f71`) and main (`032c424`, identical code at `7f1645d`) against
MySQL 8.0.45 found **21 previously excused reads of 19 writes**
on each build. The same reads differ on the joint SQL repair (`b80289a`).
The table gives `round.statement` within each part and seed. Both the
single-document read and the full table differed for each JSON insert.
One text differed in its trailing digits. These counts describe observed
values, including formatting differences.

| Part and seed | Rule that excused the read | IDs |
| --- | --- | --- |
| between/1234 | `no-date-beside-a-date` | 82.1, 111.1, 124.1 |
| between/1234 | `between-with-null` | 86.1 |
| between/1234 | `prepared-times-in-a-list` | 121.1, 175.1, 181.1, 184.1 |
| between/1235 | `no-date-beside-a-date` | 226.1, 230.1, 247.1 |
| between/1235 | `prepared-times-in-a-list` | 138.1 |
| between/1236 | `no-date-beside-a-date` | 124.1 |
| between/1236 | `between-with-null` | 77.1 |
| between/1236 | `prepared-times-in-a-list` | 23.1, 103.1 |
| between/1236 | `prepared-decimal-as-text` | 46.1 |
| jsondocs/1235 | `json-last-digit` | 0.120 (twice) |
| jsondocs/1236 | `json-last-digit` | 7.75 (twice) |

The original timed samples reached 803, 1,049 and 750 statements in
`between`, and 4,206, 7,017 and 6,164 in `jsondocs`. For this replay the
stop condition used each original statement count. The old rule totals
on 0.1.0 reconcile exactly with the remaining exemptions plus these reads.

**A prepared write can store the name of a dropped database.**
In `presets`, `UPDATE ... SET v = IFNULL(DATABASE(), 'none')` could
store the previous database name after a drop. The old
`database-dropped` exception matched both subsequent reads in each
of 518.0, 518.1, 519.0 and 519.1. The part uses the same cases for
all seeds. Use a short test database name so the generated name fits
the 20-character column. A longer name can produce a length error.

The same rule also covered 88 differences of error code per seed.
Both servers refused these reads. The IDs have suffixes .0 and .1
on rounds 506–507, 512–513, 518–519, 524–525, 648–651, 668–671,
688–691, 708–711, 728–731, 748–751, 788–791 and 808–811.
Rounds 506, 512, 518 and 524 each have two such reads per suffix.

Across seeds 1234, 1235 and 1236 the original sample therefore had
**45 excused reads with different values or rows** on each build
(21 above plus 8 per seed in `presets`), and **264 excused error-code
differences**. The 45 reads span 31 part/seed/statement IDs. Repeated
reads and the same fixed cases under different seeds are included.

For a separate timed recheck we ran 12 seconds per random part and
21,000 rounds of `ONEOF=all` per seed. We repeated `presets` with short
database names on all three builds. In these timed samples each build
had 8, 10 and 9 excused reads with changed values or rows, respectively,
plus the same 88 error-code differences per seed. Besides the fixed cases
these were `jsondocs/1235/0.120` twice and `between/1236/23.1` once.
The timed samples reached different numbers of statements. Use the IDs
above to repeat particular cases regardless of machine speed.

**Extra reads and extra exemptions count different things.** In the
original three samples, reading the complete table also showed the
state left by 1,632 writes for which an earlier answer already differed.
An earlier checker could observe that difference and still excuse it.
[All round ids by seed](../compat/write-cases.txt) include the 42 cases where
oneof got equal packets and different rows. The previous id and o check
already found all 42, including 1234/4610, 1235/4893, 1235/17003 and
1236/11061. A comparison between two builds can miss a fault both have.

| Seed | oneof, equal packet | oneof, different packet | joinwrites, earlier difference | jsondocs, earlier difference |
| --- | ---: | ---: | ---: | ---: |
| 1234 | 13 | 537 | 6 | 0 |
| 1235 | 15 | 553 | 4 | 1 |
| 1236 | 14 | 522 | 8 | 1 |

The three runs used 12 seconds per random part and 21,000 rounds
of `ONEOF=all` per seed. Counts are distinct statements. A joined update
can leave two tables wrong (30 table differences from 18 updates).
The JSON cases already differed when reading the inserted document.
Use a short database name for presets so that the generated database
name fits in its 20-character column. Presets and locks were repeated
separately, with short names and the final locking schedule.

The separate value-order.js check previously discarded 12,096 calls
before measuring the next execution. On 0.1.0, 2,601 of those calls
differed from MySQL across 70 expressions. There were 144 cases of an
extra deletion, 1,935 of too few deletions, 504 running where MySQL
refused and 18 refusals where MySQL ran. These are calls, including
repeated histories, not 2,601 separate causes.
[History ids](../compat/write-cases.txt) identify
all 867 differing calls repeated for the three planned schema changes.

The 26,214-expression check in both modes measured 308,556 cases
in six forms on 0.1.0 and the candidate. The added reads after inserts
(generated columns, expression keys and CHECK) and DELETE revealed
no further changes to the input fields or previously stored rows in
this run. Many results already differed, including 4,056 direct DELETE
cases on 0.1.0 that lost a row MySQL kept. A matching packet alone
does not establish that the correct rows remain.

What the tools compared before adding whole-table reads

- In compare.js, members could finish a write with just the reply
  and last insert id. The other ordinary generators checked follow-up
  queries only after matching replies. Some read whole tables (for
  example upserts and joinwrites), some projections or one row (marks,
  jsondocs, variables), or warnings and session state. A difference
  could stop the checks before the last table.
- oneof and between read id and o. oneof skipped this on a different
  reply. kept read kw and three columns of kp, stopping on the first
  difference. modes and presets sampled session state and selected
  tables at specified steps. isolation and locks relied on later reads,
  sometimes after rollback. Scripted lock tests now read the writer's
  view, or committed rows at each job commit where an extra scan could
  take locks or observe another transaction's uncommitted change.
- In not-worse.js, d read surviving ids on success. g read the generated
  result, k and c compared insert success or refusal, with a later
  lookup for k. s and p are reads. value-order.js compared ids after a
  successful measured DELETE and skipped the initial calls that set
  the parameter history. Both tools now check all stored fields and
  read after errors too. They use fixed lists and histories, without
  a random seed. Unchanged rows are represented by id only after
  checking all fields against the common input.


- **A `DELETE` with a text that is no number or no date can delete rows where MySQL deletes none.** Two cases, both open:
  `DELETE FROM t WHERE IF(g = 1, 'b-7', i) = 0`, with `i` a number, takes the text as 0 and deletes; MySQL in strict mode,
  its default, refuses the statement (1292). And without strict mode a prepared `DELETE FROM t WHERE d <=> ?`, with `d` a
  date and a text that is no date, deletes the rows where `d` is NULL; MySQL deletes none. Found 29 December 2026.
- **A strict write with an invalid date or time in `NULLIF` can still take extra rows.** For example, MySQL can
  refuse `DELETE FROM t WHERE NULLIF(tm, 'x') IS NOT NULL` with 1292 where nadb deletes rows. Validate the time
  before sending the statement. For prepared writes avoid mixing types between executions. After a table change
  `IF(g = 1, ?, i) IN ('b-7','7x')` can still delete rows where MySQL refuses the conversion.
  In the other direction, nadb can refuse a strict DELETE that MySQL runs. Examples include an empty text after a
  number in `NULLIF(y, ?)` for a YEAR and a time text in `NULLIF(DATE(d3), ?)`.
- **In strict mode a constant that a function makes and that is no date or time does not stop a write.** MySQL refuses
  `DELETE FROM t WHERE a = NULLIF(b, LOWER('NOPE'))` with `a` and `b` times (1292), on an empty table too; nadb runs it and
  removes the rows where `a` equals `b`. The same with `UPPER`, `REPLACE`, `TRIM`, `CONCAT_WS`, `CONCAT('no', CAST('pe' AS CHAR))`,
  and with `COALESCE` of a DATETIME. Open in 0.1.0; `main` since 1a6ab73 is worse where the columns differ in type or precision
  (`a` TIME, `b` TIME(3)): it removes rows that 0.1.0 kept. Found 30 December 2026.
- **What a prepared statement works out from a parameter can be stored as another text than in MySQL.** Of 3,332
  prepared statements (`COALESCE`, `IF`, `CASE`, `LEAST`, `GREATEST`, `+` of a column of each kind and a parameter) 415
  answer or store something else; in 305 of them only zeros at the end differ. `UPDATE t SET o = n + ?`, a `DECIMAL` given
  `1.50`, puts `9.000000000000000000000000000000` into the text column `o`, MySQL `9.00`; in a number column it is
  right. The other 110 are other values, most of them with `TIME`. These counts are from 0.1.0.
  In a kept `JSON_ARRAY(?)`, a date text after a number can give just the year as a number. In a kept
  `IF(g = 1, ?, i)` a decimal sent as text can give the right values with a DOUBLE column type instead of DECIMAL(30).
  In a kept `TIMEDIFF(c, ?)`, with a TIME column, sending a datetime and then a time can give a
  difference where MySQL gives NULL. A text parameter in a nested CASE can also take the wrong WHEN arm.
- **A date or time column compared with what is no date or time can empty the table, at the default settings.** On a
  `DATE` or `DATETIME`, `DELETE FROM t WHERE d > -1`, `d <> -1`, `d <> 1.5`, `d <> TRUE` or `d > 20240231` deleted every
  row; on a `TIME`, `v < 'x'`, `v <> '25:61:00'`, `v < 8400000` or `v <> 6000` (there is no minute 60). MySQL refuses each
  of these (1292) and deletes nothing. The same with `UPDATE`, and on a `TIME` with `BETWEEN` and an empty text. On a
  `DECIMAL`, `v <> ''` deletes all rows but those with 0, MySQL refuses it. It is not only odd values, see the
  next entry. Without strict mode `d <= -1` also deletes the rows with `0000-00-00`, MySQL none. Found 29 December 2026.
  A repair was made and taken out again: it was wrong in other comparisons. It comes back when it is wrong in none that was right.
- **Comparisons of dates and times differ from MySQL far more often than the entries here let you think.** Measured on 0.1.0 on
  29 December 2026 against MySQL 8.0.45, without any change of a table: 26,214 conditions, chosen to be difficult (mostly
  `BETWEEN`, `IN` and `NULLIF` with a `DATE`, `DATETIME`, `TIMESTAMP` or `TIME` column and values that are none), each in strict mode
  and without. Of 52,428 `SELECT`s 15,226 gave another answer, of 46,416 prepared ones 17,042. Of 52,428 `DELETE`s 4,056 took rows
  that MySQL keeps, and 8,196 ran where MySQL refuses. The version before gives nearly the same answers. This says how these
  difficult conditions do, not how many queries of a program are wrong. But valid values are hit too: of 2,206 `SELECT`s with only
  dates that exist 276 differ, and 18 such `DELETE`s took too many rows; with a date beside a time of day 740 of 1,564 and 316.
  Examples: `x NOT BETWEEN day AND NULL` is NULL here, MySQL knows some rows; `day IN (other_day, 20240101000000)`;
  `day BETWEEN '2024-01-01' AND time_column`. Until it is repaired compare a date only with dates of its own kind, written as
  `'2024-01-31'` or `'2024-01-31 10:00:00'`, not with numbers, times of day or NULL, and run a `SELECT` before a `DELETE` with such
  a condition. We knew single cases; the number was not known, because our check compared the new version with the old one.
- **A `BETWEEN` with a date that has a zero as its month or day takes too many rows, in a `DELETE` too.** With
  `sql_mode` without `NO_ZERO_IN_DATE`, `DELETE ... WHERE v BETWEEN '2024-00-31' AND '2024-05-13'` deleted all of five
  rows, MySQL three: nadb reads such a bound as `0000-00-00`. `v = '2024-00-31'` is refused with 1525, also where
  MySQL finds the row. Found 29 December 2026, not repaired yet.
- **More writes that MySQL refuses in a STRICT mode and nadb does not:** an `ENUM`, a `YEAR` or a `JSON` beside a constant that is none of
  its values, a `DATE` or `DATETIME` beside `20240513.5`: `DELETE ... WHERE v <> 20240513.5` empties a table with a `DATETIME`.
- **Turning one type into another can store a wrong value.** Of 45,570 such writes and `ALTER`s in strict mode, every
  type into every type, 719 stored something else than MySQL, and 3,671 were refused. Without strict mode: 2,130 and
  9,765. For example the bytes `'12'` copied from a `VARBINARY` into an `INT` become 12594. Values written straight
  into their own type were equal in 310 of 312. All numbers: [compat/receipts/matrix.md](../compat/receipts/matrix.md).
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
- **42 faults that we know are listed with their proof** in [compat/receipts](../compat/receipts/README.md),
  beside the answers of MySQL 9.7.4. That list is as long as what we have asked so far, not as what there is.
- **`FLOAT` columns differ from MySQL.** A plain `FLOAT` stores the same number but shows more digits,
  and made into text (`CONCAT`, `CAST AS CHAR`) 0.1 reads 0.10000000149011612. `FLOAT(10,3)` is stored
  without rounding to three decimals. `DOUBLE` and `DECIMAL` do not have this. In work; see
  `compat/receipts`.
- **After a change of its own table a prepared `DELETE` can run where MySQL refuses it.** `DELETE FROM t WHERE tm BETWEEN ? AND
  IF(?, ?, ?)`, with `tm` a `TIME` and a text that is no time among the values: MySQL refuses it (1292) for some values, nadb deletes.
  So in 58 of 232 statements we tried, on 0.1.0 and on the version before it. Prepare the statement again after the change. Found 29 December 2026.
  The other way round it refuses `''` beside a number (1292), if a value of another kind was given before the change; MySQL runs it.

## Limits

- **Damage to the last write, together with a power cut, is not seen.** A node that finds its log
  damaged (a flipped bit, a piece missing or in the wrong place) refuses to start, so that it cannot
  help to go on without confirmed writes. One case looks like a write that was simply cut short: the
  power goes, and the disk has lost or damaged something from the last moment before, although it
  had said that it was safe. If other nodes are down or damaged as well then, confirmed writes can
  be lost (docs/02, part 5).
- **Two data nodes and a witness can lose confirmed writes to one broken disk.** The witness keeps
  no rows. While one data node is down or behind, the other and the witness can confirm
  both `default` and `instant` writes with only one data copy. If that disk breaks before the
  other node catches up, nobody has those writes and the cluster stops. Three data nodes do
  not have this gap.
  In every setup, keep backups.
- **A new cluster has to be called new.** A node that starts with an empty directory cannot know
  whether it lost its data. It waits for a copy from the others and does not vote before. Every node
  of a new cluster is therefore started once with `--new-cluster` (`nadb setup` and `nadb try` do it).
  A node that got a copy does not vote and cannot lead for 30 s after its start; a new cluster waits for nothing.
- **Do not put a node's directory back from a copy.** Not from a backup of the files and not by
  returning a virtual machine to a snapshot: the node has then forgotten what it confirmed, and nothing
  in the directory shows it. Two leaders in one term or lost writes can follow. Start the node with an
  empty directory instead; it gets a copy from the others. One file put back is noticed, except an older
  `hardstate` that lacks only votes from the last 100 ms before a power cut (docs/02, part 5).
- **At `--durability instant` a `SELECT` can show a write that a power cut then takes back.** It sees a write as soon
  as two data nodes have it in memory, some milliseconds before it is on their disks and its writer is told. If all
  nodes lose power in that moment, the row can be gone although somebody has read it. Writes that were confirmed are
  not lost by this. MySQL does the same without its binary log, and not with it, which is its default. Found on 29 December 2026.
- **A named lock (`GET_LOCK`) ends when its Peacekeeper is cut off,** and the connection that held it is closed. Before
  this version two clients could hold it for a moment. What a client does outside the database after it lost its
  connection is not stopped by that, as with MySQL.
- **The console's table view shows the node it is open on.** On a node that follows it can be a
  moment behind, without any fault. Queries through MySQL are not affected. Part of R9.
- **In 0.1.0 a `SELECT` of more than 256 MiB is refused** (1105, "the result is too large for this node's memory"; one eighth of the
  memory limit if that is less). It counts for all running queries together, so small queries can be refused beside large ones.
  **`mysqldump` of a table larger than that fails;** take `nadb backup`, or read in pieces (`WHERE id > ... LIMIT ...`). Loading has
  no such limit. In development a plain read of one table is sent row by row and has no such limit, `mysqldump --quick` included.
  Answers that must be built first (sorting without an index, `GROUP BY`, `DISTINCT`, aggregates, window functions) still have it.
  A part of the memory, 1/32 and at most 4 MiB, is then kept for answers up to 16 KiB, so short queries go on beside large ones; the
  large ones are refused a little earlier for it, before their first row and without waiting for room.
- **"Identical" in the report of `nadb restore` means: nadb holds the rows of the file as nadb read it.** The MySQL server is
  not asked. Compare some rows of your own before you rely on it.

## Upgrading

- **Do not use what was built from `main` on 29 December 2026 from 09:25 UTC until 0.1.0 was put there** (commits 1353653 to 2271498). It can
  delete rows that every other version and MySQL keep: `DELETE ... WHERE DATE(d) = 20240101101112` took every row of that day. The
  change that did it is taken out; it is in no release.
- **Upgrade in this order: the witness, then the data node that does not lead, the Peacekeeper last,** one at a time,
  and never while a node is down. Otherwise nothing can be read until the others are upgraded. On its first start with
  this version a node does not vote for 30 s; go on when `nadb status` shows that it votes. `nadb install` refuses
  another order. While versions are mixed, change no tables and rely on no `GET_LOCK` ([docs/13](13-setup.md)).
  Do not replace a node or empty its directory in between: nodes from before 0.1.0 cannot give a copy to one of 0.1.0. It
  waits, the others go on; upgrade them, and it gets its copy.
- **Change no tables while the nodes run different versions.** A following node older than 29 December 2026 types a
  prepared statement by the columns before the change: `v = ?` with `007` also finds, updates and deletes the row with `7`.
- **After an upgrade run `CHECK TABLE` on tables with generated columns, keys on expressions or CHECKs.** Where a version
  repairs what an expression gives, rows written before keep the old value. nadb looks for them after an upgrade, names
  them in the log and in `CHECK TABLE`, and says what to do: mostly `ALTER TABLE t FORCE`. A UNIQUE key over such a column can
  hold duplicates; the message has the query that finds them. Until a table is found clean, conditions are not answered
  from its keys on expressions, so such queries are slower. nadb changes no row by itself. More:
  [doc 10](10-mysql-protocol.md), "Values of expressions of an older version".
- **Make your views again after an upgrade from a version older than this one** (29 December 2026, 02:50 UTC), at least those with a
  subquery of their own, and those whose `GROUP BY`, `ORDER BY` or `HAVING` names something that is a column and a
  title too. When the right column is later renamed or dropped, such an old view can take the name from somewhere
  else, and a `DELETE` through it can delete other rows. nadb cannot repair them by itself: it no longer knows which
  table was meant.

## Unreleased repairs

A separate sweep found 39,479 cases where both 0.1.0 and the repair
removed rows that MySQL kept. See [DELETE comparison examples](delete-comparisons.md)
for the causes, the surviving IDs and the effect of changing conversions.

The table compares 0.1.0 (`e9e6f71`) and the repair (`b80289a`) with
MySQL 8.0.45 on 26,214 conditions in strict and permissive modes. The
prepared forms cover the conditions that accept parameters. Each of the
four partitions uses the same statement history on all three servers.
A case can include several rows. Two refusals count as agreement even
when the error numbers differ.

| Form | Cases | 0.1.0 differences | With repair |
|---|---:|---:|---:|
| SELECT | 52,428 | 15,226 | 14,714 |
| Prepared SELECT, new statement each time | 46,416 | 17,042 | 16,701 |
| Prepared SELECT, kept through a table change | 46,416 | 24,440 | 23,800 |
| DELETE | 52,428 | 16,794 | 16,391 |
| Generated column | 52,428 | 31,045 | 29,177 |
| Expression key | 52,428 | 30,802 | 28,894 |
| CHECK | 52,428 | 26,513 | 25,760 |

Of the 16,391 DELETE differences, 3,929 removed a row MySQL kept,
4,066 missed rows, 308 refused the statement and 8,088 ran it where MySQL
refused it. Test the condition on a disposable copy before using it on data
you need. The counts describe this selection of conditions only.

### Why the earlier comparison missed a write

A development build changed row 3 of the [mixed fixture](../compat/fixed/mixed.sql)
under `utf8mb4_0900_ai_ci`. The predicate was
`GREATEST(d,j) BETWEEN COALESCE(n,t,t) AND e`, with a DATE, a JSON array,
a DECIMAL, a nullable string and an ENUM. MySQL kept the row. The driver
used `utf8mb4_general_ci`, where both engines kept it. Under that setting
nadb added collation markers and widened the decimal to text. Without the
markers it compared the lower bound numerically and the upper bound as
text. The test compared both the affected count and the following read.
It exercised only the connection setting that hid the fault.

With a plain numeric lower bound the same build changed the row under
both settings. The range now uses the date digits for both comparisons
when a number calls for them. The fixture checks both collations and
executes a prepared write on each side of an ALTER.

The original random generator could draw this pair, but it sampled
many other contexts and favoured text neighbours. It guaranteed no
particular function, type pair or position. The 26,214 conditions in
the table above omitted this combination. The separate `ONEOF=nested`
[comparison](../compat/README.md#comparejs) enumerates the pairs and
positions, then checks 144 literal ranges. Its results include any
change to the surviving keys and the updated column.

### When both versions already give a wrong answer

Counting just the queries that first became wrong missed changes to
individual rows. For instance, the YEAR range below changed three rows
in 0.1.0. An earlier repair changed none. MySQL changed just row 2.
Check the keys and values after each write, even if both affected counts
already differ from MySQL.

These are the original `ONEOF=all` rounds by seed. The stable comparisons
are in [mixed.sql](../compat/fixed/mixed.sql). The exceptions below
are covered by `unstable_temporal_case_cannot_choose_rows`.

| Seed and rounds | How the comparison chooses its result |
|---|---|
| 1234 / 4054 | YEAR between a JSON number and a TIME uses the clock's digits. For example, 10:11:12 contributes 101112. |
| 1234 / 6307, 11228, 13217, 20035 and 1235 / 7998, 8110, 8279, 9143, 14814, 15255 | In a correlated comparison the selected temporal branch can supply its digits. Retain the outer column type, including a NULL, and widen a clock in a DATETIME COALESCE before taking its number. |
| 1234 / 12874 and 1236 / 4174, 6946, 10487 | A numeric and a text branch give IF a text value. A failed conversion to a day can compare as zero. A strict write can instead fail with 1292. |
| 1234 / 16029 and 1236 / 10277, 15478 | GREATEST needs the outer JSON or ENUM type to choose the later date before comparison with a date column. |
| 1235 / 3163, 12320 | A numeric range on GREATEST needs the date digits and numeric text bounds. An unknown lower test and a false upper test give false for BETWEEN. |
| 1235 / 3862, 20149 | NULLIF on a clock column supplies text in a date list or range. Midnight compares as zero. A nonzero clock can give a partial day. |
| 1235 / 5824 and 1236 / 7730 | NULLIF on a temporal constant against a TIME column compares clocks. MySQL returns the packed clock of the constant on a mismatch, zero at midnight. |
| 1236 / 4392, 6155 | A text column after a COALESCE parameter affects its type. Sorting must keep an empty string or `'x'` as text. |

**A CASE mixing BIT columns with temporal constants can depend on scan
order.** In round 1235 / 16369 the predicate
`CASE WHEN g=1 THEN DATE'2024-05-06' WHEN id>4 THEN b ELSE b END <= '7.0'`
matched 1 and 2 in ascending order on MySQL 8.0.45, and 5 and 2 in
descending order. By the manual and by each row alone it is 1, 2, 3 and 5
([measured in 15 ways](../compat/inconsistent.md)). nadb does not give that
yet: it returns 1235, a fault of its own, before changing any rows. The
following read therefore shows unchanged values, which differ from MySQL's
completed write.
Ordering and ranking such expressions can also distinguish identical
displayed values (1234 / 18430, 20093 and 1235 / 17064). These sorts
return 1235 too. Convert the branches explicitly to a common type.

**Sorting a simple CASE mixing TIME and decimal literals under
utf8mb4_0900_ai_ci can depend on scan order too.** In 1235 / 19480,
`ORDER BY CASE g WHEN 1 THEN TIME'10:11:12' WHEN 2 THEN 7.00 END, id`
puts the first clock before all the decimals and the remaining identical
clocks after them on MySQL 8.0.45. Skipping the first row changes which
clock comes first. The repair refuses that sort with 1235. Convert both
arms explicitly to text for a text sort. The same query with
utf8mb4_general_ci sorts all three clocks together.

**An explicit tie-breaker cannot make every mixed temporal sort
repeatable.** On the six rows of the
[conditional expression test](../compat/parts/oneof.js), change the
input from `SELECT * FROM oo ORDER BY id LIMIT 100` to the same six
rows in descending ID order. Sort that derived table on the key below,
then by ID. The two columns show the resulting ID sequences on MySQL
8.0.45 under utf8mb4_0900_ai_ci. Each key also changed order under
utf8mb4_general_ci.

| Rounds | Key | Ascending input | Descending input |
|---|---|---|---|
| 1234 / 18087 | `CASE WHEN g=1 THEN DATE'2024-05-06' WHEN id>4 THEN d ELSE b END` | 162345 | 562143 |
| 1234 / 20291 and 1236 / 1651 | `IF(g=1,b,TIMESTAMP'2024-05-06 00:00:00')` | 134562 | 132546 |
| 1235 / 14247 | `CASE g WHEN 1 THEN i WHEN 2 THEN TIMESTAMP'2024-05-06 00:00:00' END` | 563421 | 543261 |
| 1235 / 19580 | `CASE g WHEN 1 THEN y WHEN 2 THEN TIMESTAMP'2024-05-06 00:00:00' END DESC` | 241653 | 612453 |
| 1236 / 2523 | `IF(g=1,DATE'2024-05-06',b)` | 612345 | 652143 |

The second example also changes the DENSE_RANK values in ID order
from 152345 to 132545. The repair returns 1235 for these order keys
and window sorts. This covers IF between a date or timestamp literal
and BIT, a searched CASE starting with such a literal with date or
datetime results and a BIT fallback, and a two-arm simple CASE without
ELSE that returns an integer column of up to 32 bits or YEAR followed
by a timestamp literal. Projection alone remains available. Cast the
arms explicitly to the desired common type before sorting.

### Repairs affecting the release

These faults affect 0.1.0. Check rows already written or deleted. Upgrading cannot undo a write.

- **A numeric column compared with an ENUM in a mixed list could delete extra rows.**
  In `DELETE FROM r WHERE u IN (IFNULL(i,t), e)`, the label `'0'` of
  `e` could match a numeric zero even though its ENUM index is positive.
  The repair uses the index for this comparison. A transaction in
  [mixed comparisons](../compat/fixed/mixed.sql) checks the surviving keys.
- **The type of another result or bound could change a comparison.**
  For example, a range on `IFNULL(y,e)` with a YEAR and an ENUM could
  match a different set of rows after conversion to a common type.
  The same [regression cases](../compat/fixed/mixed.sql) cover the individual
  comparisons in CASE, temporal bounds and the values left after UPDATE.
- **The type of an unselected branch could change which rows matched.** Given `2024-5-6`,
  [IF with a DECIMAL](../compat/receipts/steps.md#prepared-date-text-for-a-decimal) now compares
  the leading numbers of both date texts. [COALESCE with a number and a text](../compat/receipts/steps.md#number-as-a-time)
  yields text even for the numeric alternative, so extracting minutes from an oversized time gives 59, as in MySQL 8;
  MySQL 9.7.4 gives 0, which makes it an open fault again.
- **A prepared range with a text column and a date column could take the wrong rows.**
  In 0.1.0, `DELETE FROM t WHERE NOT (? BETWEEN name AND day)` could take too many or too few rows.
  The repair compares moments or numbers according to the third operand. The tests
  `a_date_and_a_text_column_in_one_range` and `a_range_after_its_table_changed` cover operand
  order, a change to the table, and a parameter given values of different types.
- **Mixed text and numeric branches could take the wrong rows.** In 0.1.0, `DELETE FROM t WHERE IFNULL(name, 0) = 'x'`
  also deletes rows with a NULL name. Use `IFNULL(name, '0')` in that release. The repair gives `IFNULL`,
  `COALESCE`, `IF` and `CASE` one result type for text comparisons. The test
  `one_of_several_values_is_of_the_type_of_all` checks equality, ranges, groups and joins.
- **A date or time in `NULLIF` and a parameter beside a `YEAR` could select extra rows.** In 0.1.0,
  `NULLIF(d, 0) = 2024` could match dates throughout 2024. A prepared `NULLIF(tm, ?) IS NOT NULL` given 5
  could include `00:00:05`. The repair compares the operands as for equality and keeps the numeric or text
  interpretation needed on the next execution. `kept_nullif_comparisons` checks the rows left after each
  DELETE, including a text after a number in `IFNULL(NULLIF(y, 0), ?)`. Invalid inputs remain a risk as described above.

## Fixed in 0.1.0

- **Versions before 0.1.0 can lose confirmed writes: please upgrade,** in the order under "Upgrading". (1) With damaged or
  missing files a node started all the same, as if it had never had what was in them; with another node down or behind,
  confirmed writes were gone without an error (played with real servers: 20 confirmed rows, 3 of 3 runs). It refuses now. (2) When the leading node changed while another node
  copied the whole state, and the new leading node then failed as well, a confirmed write could be lost (3 of 3 clusters whose copy was slowed down on purpose). (3) With three
  data nodes, one of them lost and another in need of a whole copy, a new leading node could refuse to send it. Nothing
  was confirmed for some time (between 4 and 74 s in three tests on real servers; 1 to 2 s now), and no write was lost by it. Found in our tests, not reported from a running cluster.
- **Versions without the read lease (before 29 December 2026, 05:45 UTC) can answer with old data: please upgrade, in the order under "Upgrading".** When the leading node
  (the Peacekeeper) was frozen or cut off and woke up after another node had taken over, it could still answer from
  its old state, `SELECT ... FOR UPDATE`, "0 rows changed" and "duplicate entry" included. Confirmed writes were not
  lost by it. Side by side on one busy machine, a frozen Peacekeeper and 12 reads waiting for it: the version before
  gave old answers in 22 of 60 clusters, this one in 0 of 60, with all 720 reads answered. A node now answers only
  while a majority has promised it not to elect another. That rests on clocks: no node's clock may run twice as
  fast as another's, and **a virtual machine that is paused or moved while its clock stands still is not covered**: stop
  the node first. How it works, what it does not cover and how to repeat each test: [docs/16](16-read-lease.md).
  Not yet run on this version: our full Jepsen set.
- **The read lease of the versions before 0.1.0 had a gap: in a rare moment an old answer was still possible.** A node
  that had just asked whether it may stand for election could hear the old Peacekeeper again, promise it not to elect
  another, and go on with the election all the same when the answer came. The old one, cut off again in that moment, could
  answer from its old state for half an election timeout at most. Found on 29 December 2026 by reading the code and then
  shown in a test of the protocol, at default settings; not seen on running servers. A node started again with less than
  half the `--election-ms` could do so for longer. Fixed: a node that has promised gives no vote, itself included.
- **Versions before 0.1.0 can have run pieces of a dump that `nadb restore` loaded.** Of stored procedures, functions, events
  and some triggers, pieces of the body ran as statements: an `INSERT` put its row in, a `DROP TABLE` took a table away. A plain
  `mysqldump` was enough if a trigger had a `/* comment */` in its body. Whole tables with a text in a `CHECK`, a generated
  column or an expression default were left out (NOT CREATED in the report). `SET sql_mode` in a file was passed over: with
  `NO_BACKSLASH_ESCAPES` a text with a backslash was stored changed, and called identical; what `mysqldump` writes by itself
  is not hit by that. Fixed, but not in what is loaded already: if you loaded such a dump, load it again into an empty cluster.
- **Versions before 0.1.0 can write other rows with a prepared statement.** Four ways, fixed (a fifth, with `IF`, is still open). If any table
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
  how to look for it and put it back is in [doc 10](10-mysql-protocol.md), "ALTER TABLE".
- **Versions before 0.1.0 can delete too much with `TIME IN (SELECT text ...)`:** they compare as times, MySQL
  as texts, and so find rows that are not equal. Fixed.
- **Versions before 0.1.0 read the parameter of `? BETWEEN text AND number` as a text.** MySQL compares all three as numbers; a
  `DELETE` took other rows, too many as well.
- **`ALTER VIEW` in versions before 0.1.0 can let people read what they have no right to.** It forgot
  `SQL SECURITY INVOKER` and the `DEFINER` of the view: from then on everyone who may read the view read with the
  rights of whoever altered it. Fixed: it keeps both, as in MySQL. The upgrade does not repair a view that was altered
  before, for nadb no longer knows what it said. Look at every such view with `SHOW CREATE VIEW`, and say it anew where
  it is wrong: `ALTER DEFINER = ... SQL SECURITY INVOKER VIEW v AS SELECT ...`.
- **Versions before 0.1.0 took a table with the same name twice,** `CREATE TABLE t (a INT, a INT)`, and lost
  the value of the second column: `1, 2` was stored as `1, 1`. Now refused with 1060, as in MySQL. A table made that way
  still opens; make it again.
