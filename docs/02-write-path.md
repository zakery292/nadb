# 02 — The write path: buffer, Peacekeeper, durability levels

The [consensus core](../crates/nadb-core/src/node.rs) decides when a
write can be confirmed. The [server](../crates/nadb/src/server.rs)
orders the disk requests and applies the committed entries.

## 1. Shape

- A cluster (we call it a **group**) has one **Peacekeeper** (the leader), which puts every write in order.
- A log entry carries an index, the leader's term, a checksum and a payload. The server can batch changes. Data nodes apply the resulting changes. They do not repeat the original client statement to decide which rows to write.
- A witness receives metadata for entries the leader has flushed. It never applies user rows.
- The leader tracks each peer's reported progress. A received position can be ahead of a flushed position. A data node must also apply committed entries to its store.

The disk thread handles requests in order. An append and the flush immediately
after it travel in one request. An intervening truncate or any other operation
keeps its place. The thread reports the original flush number only after the
append and sync both succeed. A disk error stops the node. The Peacekeeper
still counts flushed positions separately from received positions.

**A small batch needs no flush.** A flush (`fdatasync`) empties the whole cache
of the disk, so it waits for what other programs, or other nodes, have written
there. The log file is filled with zeros ahead of its records. A batch of up to
128 KiB that fits in them is written in blocks of 4 KiB with `O_DIRECT` and
`O_DSYNC`: on the disk when the write returns, and nothing else with it. A disk
that says it has no such write (FUA) gets a flush from the kernel, as before.
**The disk must keep its word:** one that says it has FUA and ignores it, but
obeys flushes, was safe with the flushes and is not with this. A larger batch, a
new segment and a cut are written and flushed. After a start so is every batch
until the records pass the next multiple of 4 KiB in the file (what the block
holds before them is not known until then). So is everything where the file system refuses `O_DIRECT`, and on
systems other than Linux on x86-64 and ARM64. In `crates/nadb/src/wal.rs` see
`Out::through`.

Measured on one NVMe disk (ext4, `instant`), writes a second beside the same
program with flushes:

| On the disk | 1 writer | 4 to 64 writers |
|---|---|---|
| three nodes | 75 to 89 % more | 58 to 62 % more |
| one node and a program that flushes all the time | 2 to 25 % more | 35 to 65 % more |
| one node alone | 2 % fewer to 19 % more | 2 % fewer to 7 % more |

Beside the flushing program the figures vary most, and with 1 and 4 writers the
slowest one in a hundred took longer (4 writers: 7.0 ms, before 5.6 ms).

## 2. Durability levels

| Level | When the leader can confirm a write |
|---|---|
| `fast` | It has appended the entry in memory. A single crash can lose it. This option is available for key-value commands. |
| `default` | A majority has received the entry. At least two data nodes must have received it, or all data nodes if there is only one, or one data node must have flushed it. In a group of three data nodes: all three have received it, or a majority has flushed it. A witness counts only up to its flushed position. |
| `instant` | A majority has flushed the entry, including at least one data node. |

The leader advances commitment through an entry in its own term.
A flush covers the entries before it in log order. Several clients can
therefore share one sync. See `advance_commit` in the consensus core.

**With a node missing, memory is not enough.** A copy in memory goes with its
node. In a group of three data nodes two such copies used to do. With one node
down, a crash of the second lost a confirmed write if the Peacekeeper was then
cut off and the two went on without it. So all three must have it in memory, or a
majority on disk. Nobody has to notice that a node is gone, which takes time,
and it counts again once it has caught up. With all three up a write waits for
no disk. With one down it waits for two, as at `instant`. In a group with a
witness the rule is as before: with one of two data nodes down it always waited
for the disks.

What is left: two nodes crash within the moment between the confirmation and
their flush, and the third cannot be reached when they are back. In a group of
two data nodes and a witness one crash and a Peacekeeper that is cut off do. This
exceeds the one failure that `default` is for; `instant` covers it.

If a majority cannot be reached, nadb keeps the requested durability
level. A client may get an error or lose the reply. A lost reply can
leave the outcome unknown.

SQL writes are confirmed at `instant` unless `nadb serve --durability default`
says otherwise (up to 0.1.6 it was `default`). Set it the same on each
node. Three nodes on one machine, whose disk takes 0.1 ms to flush: one writer
waits some 60 microseconds longer for each write at `instant`, and with 16 or 64
writers, who share a flush, no difference could be measured. On a disk that is
slow to flush the writers wait for it, as they do in MySQL: there 16 of them did
an eighth of what 0.1.6 did from memory ([figures](STATUS.md#017-beside-016-and-mysql-974)). (`nadb put` and the key-value
commands keep `default` as theirs.)

### One remaining copy

With two data nodes and a witness, one data node and the witness can
confirm a write at either SQL level after both flush. The witness has
only metadata. If the only disk with those rows is lost before the other
data node catches up, even an `instant` write can be lost.

[The monitor](../crates/nadb/src/copies.rs) uses the longer of five
seconds and four election timeouts to detect a missing second copy.
It also waits for sustained progress before clearing the warning.
Check the Peacekeeper's log, `nadb status`, `nadb_one_copy` and
`nadb_writes_confirmed_one_copy_total`. The warning goes to the operator.
It does not change the SQL reply.

## 3. Peacekeeper election

- Only a majority of voters can elect a Peacekeeper. Each election increases the **term**.
- A candidate needs votes in its term. A leader cut off from a majority cannot confirm a new SQL write on its own. A new leader can replace an uncommitted suffix of the log.
- The [lease](16-read-lease.md) lets the leader prove it can answer a read. Without that proof it needs a fresh majority.

### Handing over the lead

On `nadb hand-over` the Peacekeeper drains its proposals and waits for
the whole log to be flushed locally, on a majority and on a successor.
It then gives up its lease and asks that data node to stand at once.
SIGTERM spends no time on these checks. It can invite a successor if
the log is already drained and flushed, otherwise it uses the ordinary
release. The ordinary voting and confirmation rules still apply.
See [the steps, fallback and measurements](16-read-lease.md#handing-over-the-lead).

### A statement that changes very many rows

An `UPDATE` or `DELETE` looks for its rows on a thread. In a transaction
the main loop then had to take note of every key: the locks it wants, the
writes of the transaction, and what COMMIT must check again. From 2,048
keys on, threads do that too:

1. The thread that found the rows also lists the locks they need.
2. The loop compares them with those of the open transactions. Ranges of
   other tables are passed in one step. If it may go on, the locks count
   from then on. More than 1,000 of one statement are kept as a part of their
   own, and a thread joins every three parts of about one size. So a look at
   them costs about the same however many statements the transaction ran. A
   part never changes: the old ones count until the joined one takes their place.
3. A second thread adds the writes and the reads to the transaction. Its
   connection waits for that, and others do not. What stays in the list of
   open transactions meanwhile holds the locks and the memory budget.
4. COMMIT compares what was read and encodes the log entry on a thread.
   Counters that others raised meanwhile are put into the entry when it is
   proposed.

Memory of that size is given back on a thread as well. `scripts/bulk-loop-test.js`
measures the main loop's share of the CPU, and checks locks, undoing,
duplicates, foreign keys, triggers, counters and what a second session
sees. What still runs on the loop is in the
[known faults](known-faults.md#open-the-cluster).

### What the main loop leaves out of a small statement

Every write goes through one thread, so what is done there without need
holds up all connections.

- **Which thread?** Whether an `UPDATE`, a `DELETE` or a locking read finds
  its rows by a few unique keys is found out by its connection's thread,
  before the statement goes to the loop. The answer goes with it, together with
  the number of the catalog and the session (database, rights, settings) that
  it was found with. The loop believes it only if both are still the same when
  the statement starts, also after it waited for a row. Otherwise, and with
  temporary tables, the loop asks for itself. So it does while it sleeps when
  the statement comes: with one connection that is the faster way. The answer
  decides only where a statement runs, never what it does, and it does not
  leave the node: one that is sent on to another node is asked about there.
- **Is a table being copied?** The store is read for the state of a copying
  `ALTER` only while there may be one. What a statement or a COMMIT writes is
  held against it again before it is proposed.
- **Which keys refer to this table?** An `UPDATE` or `DELETE` asks that up to
  three times, and it was worked out from every foreign key of every table.
  Beside 300 tables with two foreign keys each, none to the table that was
  written, an `UPDATE` by key took 765 us of CPU, and 150 without them. Now a
  key that names another table is passed over by its name: 165 us. (One node,
  one connection.)
- **Who holds these rows?** The locks of a transaction also keep the first 32
  bytes of their ends in a short list. Where those do not meet there is no
  clash. Where they do, the ranges themselves are compared.
- **COMMIT looks at its reads again**, but reads only what may have changed.
  The record of reads has the version at which the first was made. All that
  was written later is in the memtable or waits in the overlay, which one
  search for each key or range tells. After a flush since that first read, or
  for a long COMMIT on a thread, everything is read again.
- **A read of a few rows** is made where they lie, without a view: a view
  takes hold of every table file and lets go of it again.

### A statement tried by its connection

The small statements of a transaction, and single writes, were most of what the
main loop did. Their connection's thread now carries them out first
(`server/ahead.rs`), and the loop only looks whether that still holds:

1. The thread takes the last state from the shelf ([read lease](16-read-lease.md),
   "A short SELECT on its connection's own thread") and lays the writes of
   its transaction over it. There it runs the statement, in one of the turns
   that short reads have too. Everything it reads is noted: each key with a
   hash of what was there, also when nothing was, and each range with its rows.
2. The statement goes to the loop with what came of it, the locks it wants, and
   those notes.
3. The loop compares. The term, the catalog, the session and the transaction's
   own writes must be the same as in step 1. Nothing of what was read may have
   been written since, neither in the store nor in an entry that is still on its
   way. Then it is as if the statement had run at this moment.
4. From here it is any other statement: the loop asks who holds the rows,
   gives the locks or lets it wait, adds the writes to the transaction, and
   answers with the same [proof of leadership](16-read-lease.md).

A single write (autocommit, outside a transaction) has no writes of its own to
lay over the state. Its thread also makes its entry for the log, and the loop
proposes that. It is answered when the entry is confirmed, as before.

If anything in step 3 is different, the loop runs the statement itself, as if
nobody had tried. It also does so after a wait for a lock, and for every error:
only the loop says that a key is a duplicate. So a state that is a little old
costs a second run, and never gives a wrong answer. That is why the thread may
take one that lay on the shelf up to 4 ms ago: each new view makes the writes
after it dearer.

What is tried:

- `SELECT ... FOR UPDATE` and `FOR SHARE`, `UPDATE` and `DELETE` whose rows are
  found by whole unique keys;
- `INSERT` and `REPLACE` of up to 16 rows of values, also with `ON DUPLICATE KEY
  UPDATE`, into a table without `AUTO_INCREMENT` (ids are given out on the loop)
  and without a full-text index. Not with a subquery.

Not tried, and run on the loop as before:

- with triggers, row policies, temporary tables, `SKIP LOCKED`, or while a
  table is being copied;
- outside a transaction, all but `UPDATE` and `DELETE`. A single `INSERT` of one
  row cost about 30 % more CPU when it was tried ahead, for 6 to 17 % more of
  them a second with 64 connections;
- a statement that another node sends on for its client;
- unless the loop is busy. To run a statement elsewhere and look through what it
  read costs more CPU in all, and spares only the loop. So nothing is tried
  until the loop has work for 70 % of its time (looked at every 20 ms), and
  then until that is below 30 %;
- an `INSERT` for which the loop sleeps when it comes: it is done there as fast;
- when no turn is free, or when it comes to more than a short read may take;
- a statement whose kind (its text without the values) came to nothing more
  than once in five times, as one on a row that everybody changes. It rests
  for 50 ms. Then one statement shows whether that is still so. If it is, the
  next rest is twice as long, up to 1.6 s.

`nadb_statements_tried_ahead_total` and `nadb_statements_tried_in_vain_total`
count them. `NADB_AHEAD=check`, for tests, tries all that may be tried, also
while the loop sleeps and where a statement would rest, and leaves others a
moment to change what was read.

Beside a view that is held, the first write into each part of the memtable
copies that part. With parts of 128 records that was a sixth of the loop's
work, so they have 32.

### The first SQL statement after an election

After an election the first call to `renew` could load the whole catalog
on the main loop. Even the scan for table definitions could wait for
unrelated rows. `Store::scan` seeks into table files before checking
the end of the range. With two data nodes, a witness and a restarted
follower in a 14 MB sample of the upgrade rehearsal, two cold blocks
at 220 ms each held up the loop for 440 ms. With the change and the
same simulated delay, the loop read zero blocks from the election to
the first confirmed insert in all three runs. From killing the old
Peacekeeper to that confirmation the median went from 2.642 s to
2.048 s. Election time varies. The regression test counts blocks on
each thread.

A follower that has caught up prepares its catalog on a dedicated thread.
At most one such job per node reads table definitions, views, triggers,
accounts and rule marks from a frozen view at the applied index. The
main loop can still handle votes, heartbeats and log entries. A long
SELECT cannot keep the job waiting in either query queue. This also
matters after DDL or GRANT, when SQL needs the new catalog.

If a job fails or panics, or the thread cannot start, a follower stops
preparing ahead. When SQL needs the catalog, the main loop falls back
to the original synchronous read at its current applied index and term.
This can delay the loop on a cold disk. A failure of that read has the
same consequences as before.

Only the loop can use the result. It checks the catalog generation it
gave the job. Applying a change to the schema, accounts or marks, or
applying the first entry of a different term, changes that generation.
So does installing a snapshot or rolling back. The loop discards a
result from an older generation and asks again. Ordinary row changes
can go on while the job runs because the catalog does not supply the
rows of a statement.

The new Peacekeeper still waits for the log it inherited to be applied.
The catalog must include the latest grants and the marks must have been
checked against the term of the last entry applied. Until then SQL waits.
A proposed catalog change still holds up statements that depend on it.
The new term's mark reads the previous marks on a write thread, alone
among writes. It goes through the normal log. A read still takes its
own view and needs the proof in [doc 16](16-read-lease.md). A write
still needs the confirmations in section 2.

## 4. Reads

A new read of shared state goes to the Peacekeeper. It needs a current
proof of leadership and an applied view. An existing transaction may
still read its earlier [snapshot](04-concurrency.md). A node using its own
catalog for parameter types must check the catalog revision.

Visibility can precede the reply to the writer. At `default`, a power
cut across the cluster can undo a recent change that was already visible.
Even at `instant`, a plain SELECT can see a row before the majority
flushes it. If the cluster loses power then, a reader can have seen an
unconfirmed row that disappears. The [known limitation](known-faults.md#limits)
concerns what readers can see before confirmation.

## 5. Recovery

- A node that starts makes durable what it finds before it speaks for it: after a killed process the end of the log may be in the kernel's memory only.
- A cut of the log is synced before anything is written in its place. Sectors reach the disk in any order, and an old entry behind a new one of the same length would read as part of the log.
- A node that restarts replays its flushed log, then asks the Peacekeeper for everything after its last flushed position.
- If the Peacekeeper has compacted that part of the log, it sends a snapshot. A data node gets a full copy of the live records at a fixed index. It then replays the tail. See [the snapshot sender](../crates/nadb/src/snapshot.rs).
- A data node that crashed may have confirmed writes it held only in memory. It does not vote until it has caught up with a Peacekeeper that answered it since the restart (an older message does not know what was confirmed later), or f+1 healthy nodes have told it how far they are, or a majority crashed at the same time (then those go on with the logs on their disks; see "When a majority has crashed" below). With one data node gone for good, a crash of the other one therefore waits for the first: only that one may know the last writes. When a majority had crashed, the nodes that go on so say it in the log and in `nadb status`, with the time: writes confirmed at `default` or `fast` in the last moment before may be missing. Every node keeps it in the file `went-on` in its directory, over restarts too, also one that came later and has it from the others, until somebody says that it was seen: `nadb status --seen`. A node that is down then hears of that when it is back.
- One vote it gives earlier: to the node that led the term just before and has run since. See "The vote of a node that recovers" below.
- A witness needs no data recovery wait. It counts for a write only after its metadata reaches disk. The [voting promise](16-read-lease.md#162-the-promise-each-voter) still applies after restart.
- A node that is stopped (SIGTERM, Ctrl-C) makes its log durable, leaves a mark and, at its next start, skips the crash recovery wait. It still honours outstanding promises. The mark counts once, for exactly that log. Never put an older copy of a data directory back in the place of a running node's: it would vote without knowing what it had confirmed since. Copy the old directory first. Then start it empty, or restore a backup.
- **With two data nodes and a witness a damaged disk can cost confirmed rows.** A write may be confirmed by the Peacekeeper's flushed copy and the witness, and the witness keeps no row data. If the disk with that one copy is damaged before the other data node has the write, no node can give it back. Three data nodes do not have this gap.
- **A node whose log is damaged does not start**, and changes nothing. A write that was cut short by a crash is no damage; it can only be above what the log was last synced to. Every record therefore says how far the log was synced when it was written, and the file `flushed` says it for the last ones. That file is written after each sync of the log, before anybody is told of it, and is itself synced only once no writes have come for 100 ms: writes wait for no second sync. Before synced entries are cut off the log (another Peacekeeper's take their place) it is lowered and synced first.
- **What this covers, and what not.** After a clean stop or a killed process: any damage to what was synced. After a power cut: all but the last batch, for which the file may be one step behind. Not seen is a power cut AND a disk that loses or damages what it had confirmed as synced, in that last batch, also when the log then simply ends one record earlier. Such a node may vote after a restart of the whole site without knowing what it had confirmed. Closing that would mean that after every site-wide power cut all nodes have to be back before the cluster goes on, not a majority; we do not pay that. `scripts/damage-test.py` plays all of this, the last as `known-miss`.
- **A directory is whole, or empty, or its node does not start.** With some of its files gone a node could start as if it had never confirmed what was in them. So at the first start it makes all of them, also those that say nothing yet: `node` (which node it is), `hardstate` (its vote), `logbase`, `flushed`, `wal/` with a file from the first entry it needs on, and `store/` with its MANIFEST. If any of these is missing later, or a table the MANIFEST names, the node says which, changes nothing and does not start, with `--new-cluster` too. A directory counts as empty only if those parts and the other traces checked by [parts.rs](../crates/nadb/src/parts.rs) are absent. These include `promise`, `stopped-clean`, `store.incoming` and `store.old`. The certificate and its key are no data: the node makes new ones. A directory from a version before this rule has no `node`, `flushed` or `logbase`; its vote file tells it from one that lost them, and its first start adds them. What cannot be seen there: that the last file of such an older log is gone. `scripts/parts-test.py` takes every part away, from one node, two and all.
- **A start looks first and writes after.** All of the above is decided with a view of the directory that can only read (`Still`, in nadb-store), so a refused start leaves every byte as it was. Only then is anything cut, renamed or removed. A store goes only after the one that replaces it was read in full and goes with the log. A node that was stopped in the middle of taking over a copy finishes that if the copy is whole, goes back to the store before it if the log still continues that one, and is refused otherwise, with both kept. Tables that the MANIFEST does not name are what a crash leaves between the two writes; they are put in `store/unnamed` until the next checkpoint is on the disk.
- **One file from an older copy of the directory** is seen as such: `flushed` counts how often `hardstate` was written, `logbase` holds the store's file number, every log record the term of the one before it and how often the log was cut. An older one either makes no difference (`flushed` may lag) or the node does not start. What is not seen:
  - A vote file put back that lacks only the last votes, if the power went within 100 ms of them. The vote itself is synced before the answer is sent, always; no power cut takes it back. `flushed` only notes how often the vote file was written, and is synced with the next write of the log or after 100 ms of quiet. In between nothing could tell that somebody (or a disk that says "synced" and lies) put an older `hardstate` in its place. That node could then vote twice in one term.
  - A whole directory put back, from a backup or a snapshot of the machine: its files go together. The node has then forgotten votes and entries it confirmed.
- **A node whose directory is empty** cannot know whether it is new or has lost what it confirmed and whom it voted for. It does neither until it has a copy, and is not on the peer port. The copy comes from the Peacekeeper, which first resets all it knew of that node and logs an entry. Once a majority WITHOUT the node has that entry on disk, a state from there on holds all that the node can have helped to confirm. A file `incomplete` stays in the directory until every new file is synced; a start that finds it begins again, unless the vote file says that all is there already. If the others cannot give a copy, the node waits and says why.
- **Its vote counts as spent in every term up to the highest it was told of**, so its first vote is in a later one. No new election is needed for that. A candidate had its term on disk before it asked for the vote that is now forgotten. With three members, the entry above was confirmed by the one member that is neither the Peacekeeper nor the empty node, after the files were lost, and a node does not confirm entries of a term below its own: so no candidate was in a later term than the Peacekeeper's. With more than three, a member that did not confirm the entry may have been. There the node must have heard from ALL other members since this start; while one is missing it stays without a vote. Time plays no part in this.
- **Only a person knows that a cluster is new**, and says so with `--new-cluster` at the first start of each node. If another node answers that it has a log, the flag is ignored. If none answers, it is believed: used on a node that lost its data while the others are down, it can lose confirmed writes.
- **A damaged vote file, log base or half-swapped store copy** is refused as a damaged log is: nothing is changed, the node does not start. The first two have two slots, both valid from the start; a power cut leaves the old slot or the new one, so one that cannot be read is damage.
- **What to do with a refused node.** When all other nodes are up, copy the old directory first. Then move it aside and start the node with an empty one (without `--new-cluster`). It gets a copy. While another data node is down, bring that one back first.
- **`nadb log`** helps to decide. `nadb log --dir DIR` says what is in a stopped node's log and whether it is whole. `nadb log compare` asks every member how far its log goes and which have rows; a witness only knows that entries exist, and a node that does not answer is "unknown". When it is certain that nobody has some entries any more, a person can give them up: `nadb log cut --dir DIR --drop FROM..TO`, on the stopped node that waits for them (often the witness). The range has to be typed in and has to be exactly what goes; the old files stay beside the new ones. Nothing in nadb does that by itself.
- With three members, a crashed node and one stopped cleanly can wait
  for the third. The stopped node may have missed a write that the
  crashed one lost from memory. If the third node cannot return, inspect
  the logs and read [the recovery options](#when-a-person-gives-a-node-up-nadb-go-on).
- `scripts/restart-test.py` exercises restarts with real processes. The
  simulator varies message order and loss.
- A node whose log has entries from a dead term that never committed truncates them back to the point where its log agrees with the Peacekeeper's.

### The vote of a node that recovers

One node is down, another one loses its files, and the Peacekeeper loses its majority. When both are back, three rules wait for each other: the empty node needs a Peacekeeper to copy from, the Peacekeeper of before needs a vote, and the node that crashed gives none before it has caught up with a Peacekeeper. Nothing is lost, and nothing goes on.

So a data node that recovers votes for one candidate: **C stands in term T+1, C led term T, and C has not started again since.** C says so in its request (`led` = T), the voter checks that it is the term just before. In that one term C asks again if an answer gets lost. After that term, or for any other candidate, all is as before.

Why C has every write that was confirmed (at `instant` and `default` alike):

- What was confirmed in terms before T was in C's log when it was elected in T, as for every Peacekeeper. What was confirmed in T, C confirmed itself. It has cut nothing off since: only a Peacekeeper of a later term makes a node do that, and then C would be in that later term. It did not start again, so it has forgotten nothing. `led` is in memory only for that reason.
- What was confirmed in a term after T, C would not know of. So nobody may have led one. **If C wins T+1, nobody did:** that other one had the votes of a majority, and C has those of one, so some node X is in both. If the other one led T+1, X voted twice in one term. If it led a later term, X was in that term already and does not vote in T+1. Both rest on X remembering, and it does:
  - X's vote and term are on its disk before the answer leaves it (`SaveHardState` is carried out, synced, before any later output). That holds for an Append of a later term just the same: a node that helped to confirm something in that term has the term on its disk.
  - If X lost its files, it has no vote until it got a copy, and then it counts as having voted in every term up to the highest it was told of. With three members that is the term of the Peacekeeper it copied from; with more it has asked all others, the other leader among them.

What could go wrong, one by one:

- **The empty node led a later term with the vote of the one that recovers, confirmed something, and then lost its disk.** The voter's own vote file says so: it is in that term, or voted for another in T+1, and refuses C. The group waits, and must.
- **Such a later Peacekeeper confirmed at `default`, from the memory of two.** The other of the two is the voter. It lost the write in its crash, not the term it was in.
- **A read lease that still runs.** The promise is asked before any of the vote rules, and a start waits out the longest promise given before it. A lease of an earlier term ended before C was elected in T.
- **C was cut off and its term has moved on.** Then T is not the term just before the one it stands in, and the vote is refused.
- **Four and five members.** The argument counts majorities, not nodes. The rule changes only whose vote counts, not how many are needed.
- **A witness.** It votes while it recovers anyway (it counts only for what is on its disk), and it cannot lead, so it is never C.

Not covered, on purpose: C crashed too, or was stopped; C only followed in T; C's one try in T+1 ended with a later term somewhere. There a person decides.

An older version refuses a request with a field it does not know. So the field is sent only to a node that said in its probe that it reads it, and only while that link lasts. With an older node on either side all is as before.

### When a majority has crashed

After a power cut nobody is up who knows more than the disks, so the nodes that are back go on with those once they are a majority and have heard from each other that they all crashed. What was confirmed at `default` from memory alone may be missing then.

But a third node may be up, have such a write, and only not be heard: its answers got lost, or its link is down. So the nodes that crashed do two things before they go on (until 29 December 2026 they did neither, and the simulator's seed 1220 with `--copies --cut finish` lost a confirmed write by it):

- **What a node that did not crash said is kept**, not only for the round of questions it answered. It is the bar for their votes: a node whose log ends before it does not stand, and votes for no log shorter than it. If that node crashes later and says so, the bar goes.
- **A node that has said nothing yet is asked for 10 s** (`ask_silent`), once every election timeout. Only rounds count in which the majority heard each other, so a network that is down for all does not use the time up. If all have answered, nobody waits.

Why 10 s: a node that is up answers at the first question, and its link is made again within a second of the network's return, so this can cover lost messages, a brief freeze or a short cut. It does not cover a longer one: then the two go on without what only the third one has. No bound can cover that, and without one a site with one broken node would not come back from a power cut before a person says so.

What it costs: after a power cut with one node gone for good (or a crash of both others while it is down) the first write comes 10 s later than before. If all nodes come back, nothing. And if a healthy node with a longer log answered and was lost for good after that, the others wait for a person; before, they went on without its last writes.

Together with the vote above: that one adds no new way to lose a write, since its Peacekeeper has all that was confirmed up to its own election and after it. Going on after the 10 s can lose `default` writes that were on the silent node, or in the memory of those that crashed; `instant` ones not, provided a voting majority can recover and a data copy of the confirmed entries survives. A witness cannot recover lost rows.

### When a person gives a node up: `nadb go-on`

Some states wait for a node that never comes back with its files. Example with three data nodes: one crashed and is back, one is healthy but did not lead before the crash, one has lost its files. The healthy one lacks nothing it could know of, but that cannot be shown, so nobody leads. Only a person knows that the files are gone.

- **`nadb go-on` alone only looks.** It shows what every node says of its log and what can be lost. If the missing nodes still have their files, start them with those files. That saves the most. Recent `default` writes can still be missing if the nodes that held them crashed before flushing them. A `fast` write can be lost if the Peacekeeper alone crashed. A majority flushed each `instant` write before confirming it. When a person can help, the last part shows the command to go on, with a code.
- **The code is made from this state:** the members, the nodes that answer, and for each its start (a number made up anew each time), term, last entry and whether it crashed. Every node that answers checks its own part, and that it hears none of the nodes to be given up and had no Peacekeeper for 3 s. If one says no, nothing is done. So a code from yesterday, or one in a script, does nothing.
- **What a node then does** (`Input::GoOn`): one that recovers stops waiting and votes, with the best log among the nodes that answer as its bar. Nobody with a shorter log can lead. This is in memory; if the node crashes again before anybody leads, it waits again.
- **It needs a majority that answers with files.** With fewer it says so and does nothing: the others have forgotten their votes too, and could elect an empty node.
- **It does not give up what a witness knows of.** If a witness has a later entry than every data node that answers, that entry was confirmed or may have been, and only a silent node can have its rows. For that there is `nadb log cut`.
- **What giving up a node means.** Any `default` or `fast` writes that survive only on the nodes given up are lost. Make sure those nodes are stopped. A slow or disconnected node may still hold the only copy.
- **Before starting with an empty directory**, copy the old directory first if it still exists. With five nodes and two empty directories, the three survivors can go on, but neither empty node can rebuild until it hears from all the others.
- **Every node says so in `nadb status`** until somebody has seen it (`nadb status --seen`), as after a crash of a majority.

## 6. Open work

Membership changes while the cluster is running, voter priority and
local reads of replicated rows on followers remain open. See the
[roadmap](ROADMAP.md).
