# 07 — Storage engine: versioned, log-structured

Status: built, in `crates/nadb-store`; §7 lists what is left. Status of the work: `ROADMAP.md`.

## 1. Choice: LSM, not B-tree

The replicated log (doc 02) is already the write-ahead log: every change is
written, flushed and agreed there first. The engine's job is to turn the
committed log into something fast to read. A log-structured merge tree
(memtable → sorted, immutable files → background merging) fits that:

| | LSM (chosen) | B-tree (InnoDB, Postgres heap) |
|---|---|---|
| Writes | Sequential: memtable, then whole files | Random page writes, plus its own WAL |
| Second WAL | Not needed: the replicated log is the WAL | Needed for torn pages, double-write buffer |
| Versions (MVCC) | Natural: each version is just another key | Undo logs or old tuples plus vacuum |
| Snapshots for a lagging node | Ship the immutable files | Copy pages while they change |
| Reads | May check several files (bloom filters cut this) | One tree walk |
| Cost | Background compaction | Page splits, fragmentation, vacuum |

RocksDB, CockroachDB (Pebble), TiKV and ScyllaDB made the same choice for
the same reasons. Embedded time-series stores are append-only for the same reasons.

## 2. Versions are log indexes

Every change is stored under **(key, commit index)**. The log index is
already a single, global, gap-free order that every node agrees on, so:

- A **snapshot read at index i** sees, for each key, the newest version ≤ i.
  Every replica gives the same answer for the same i: reads are
  deterministic and comparable across nodes (a checker can diff them).
- **Time travel** for free, back to the garbage-collection horizon:
  `GET key --at 41000`.
- **Re-applying** an entry is harmless: the same key at the same index
  with the same value. After a crash the engine replays the log from its
  own checkpoint and ignores anything it already has.
- **Rollback** (doc 02, failures beyond the durability guarantee) means
  "drop every version above index i", with no undo log.

Deletes are tombstones: a version with no value.

## 3. Layout

```
data/store/
  MANIFEST            tables per level + checkpoint index; replaced atomically
  000004.sst          immutable sorted tables
  000007.sst
```

- **Memtable**: an in-memory ordered map of (key, version) → value or
  tombstone. Applied log entries go here. A snapshot holds a reference to
  the sorted page directory. Writers use copy-on-write on the directory
  and changed pages (up to 128 record references each). The records are
  immutable. Reads still filter by snapshot version, including when
  versions of one key span several pages. A long read keeps the memtables
  it started with in memory after they are flushed: up to 16 long reads at once,
  each about the flush limit or more under heavy writes. `mem_bytes` does
  not include them.
- **Flush**: when the memtable passes a size limit, it is written as a new
  table (temp file, fsync, rename, fsync directory). Then the manifest is
  rewritten with the new table and **checkpoint = the highest applied index
  in it**. Everything ≤ checkpoint is now durable in the engine.
- **Table file** (format 2): 16 KB blocks of sorted records (key, version
  descending, value), each LZ4-compressed when that saves space and
  checksummed; then a block index (first key of each block, offset); a bloom
  filter over keys; the table's last key; a footer with offsets, counts,
  min/max version and a checksum. A table is never modified after it is
  written. Format 1 (uncompressed, no key range) is refused with a message:
  that node is wiped and catches up again.
- **Compaction**: see §3b. While merging, versions older than the
  **horizon** are dropped, except the newest one at or below it (so reads at
  the horizon still work). A tombstone at or below the horizon is dropped
  only when no deeper level holds any key of the merge (nothing older can be
  under it).

## 3b. Levels (built 2026-12-27)

The first two compaction schemes failed on a 5 GB dev restore: merging
everything rewrote the store on every flush; size-tiered merging (each run of
similar sizes into one file) grew a 10 GB file that every later merge had to
rewrite, needed twice the space while it ran, and left 300 overlapping files
that every read had to consult. A row count took a minute on a disk doing
20 MB/s. The store is now leveled, as LevelDB and RocksDB are:

- **Level 0** holds flushed memtables, newest first; their key ranges overlap.
- **Levels 1 to 6** each hold tables of about 32 MB with **disjoint key
  ranges**, sorted by key. Level 1 holds about 128 MB, each deeper level ten
  times the one above.
- **Compaction**: when level 0 has more than 4 tables, all of them merge
  with the level-1 tables they overlap. When a deeper level is over its
  size, one of its tables (round the key space in turn) merges with the
  tables it overlaps one level down. A table with nothing to overlap below
  moves down without being rewritten. Outputs are split into ~32 MB files,
  only between two keys, so every version of a key stays in one file.
- **Invariant**: for one key, upper levels hold newer versions than lower
  ones (level 0 newest table first). A read stops at the first hit; a range
  read merges the memtables, each level-0 table and one stream per level
  (one open table per level, not one per file).
- Cost: each byte is rewritten about ten times per level it passes, but a
  merge touches tens of MB, never the store; space overhead is about 10%
  rather than 2×.

### Memory for a merge

A compaction and a snapshot can both read the same long list of tables.
Each input puts its next key and version into the heap. A table index
already gives the first key in a block. Only the winning input copies a
value. A range starting inside a block may first need to read it to find
its place. An input drops any decoded page larger than 64 KiB before
yielding. If an old block ends with a large value, the little records
before it can share one short page. The last record is read again when
its turn comes. A new table puts values over 64 KiB in their own blocks.
The block format is unchanged.

Statements read such inputs too, but neither wait for this budget nor count in
it. The inputs of compactions and snapshots together use a quarter of the available memory as their
budget, up to 4 GiB, taking the container limit into account. One quarter
of that budget is for keeping pages between turns. If there is no room,
an input keeps its place and reads the block again. The rest pays for
opening blocks, including the packed bytes, expansion and a copy of the
value. A read that needs more runs alone. A thread waiting for space gives
up its CPU slot. It cannot hold a reservation for opening a block while
waiting for another one. No such reservation crosses a return to the
caller. Keys, the ordinary block cache, the value given to the caller and
the sender's queue of output frames have separate lifetimes. This budget
does not cap the size of the whole process.

## 4. Reads

`get(key, at)`: memtables first, then level-0 tables newest to oldest, then
in each deeper level the one table whose range holds the key; the first
version ≤ at wins (a tombstone means "not found"). Bloom filters skip
tables that cannot hold the key.

`scan(start, end, at, limit)`: a merge over the memtable and every table,
yielding the newest version ≤ at per key, skipping tombstones. Ordered by
key, so prefix and range queries (and later, indexes) come from the same code.

The server reads at its applied index. A read at the Peacekeeper's applied
index sees every committed write it has applied; that it still leads is proven
for each read (doc 16).

## 5. Crash safety

- A table is visible only once the manifest names it, and the manifest is
  replaced atomically. A crash mid-flush leaves a stray file, put
  in `store/unnamed` on open and deleted after the next checkpoint (doc 02 §5).
- On open: read the manifest, check every named table's footer checksum,
  rebuild the memtable by replaying log entries **above the checkpoint**.
- The log can therefore be cut below the checkpoint (log compaction, §6).
- **The tables hold only what can never be taken back.** A flush waits until
  all in it is on the disks of a majority (`take_jobs_upto`). A write may be
  confirmed from memory; if every node then loses power, the log may end below
  it and go on differently. What the checkpoint covers is not read from the
  log again, so a table with such a write would keep it, and hide the new one.
- The GC horizon never passes the checkpoint: a store that is behind its own
  horizon could not be read after a cut.
- On open, the directory is synced before a stray file is moved. After a
  killed process the new MANIFEST may be in the kernel's memory only.

## 6. Log compaction and snapshots (stage 2, built)

**What may be dropped.** A node drops log entries up to a point `c` only if
all of these hold:
- `c` is in its engine's durable state, the checkpoint named by a *durable*
  MANIFEST (`durable_checkpoint`, which can trail `checkpoint` while a
  MANIFEST write is in flight);
- `c` is on its own disk;
- `c` is durably committed: flushed on a majority including a data node, so
  no future Peacekeeper can ask for it to be rolled back. The Peacekeeper
  sends this point (its instant-commit index) in every Append.

The core keeps the base `(index, term)` so that elections and the Append
consistency check still work at the cut. A Peacekeeper keeps the newest
~64 MB (at most 50k entries) behind its checkpoint, so a peer that is a
little behind catches up from the log.

### Keeping the log after a snapshot

Three 30 MiB entries cross the usual 64 MiB allowance. With six writers
the base used to pass a snapshot while the receiver was still reading
it. Installing that copy left a hole before the first available entry.
The receiver had to start another copy.

When a live data peer is below the base and a snapshot starts, the
Peacekeeper keeps the log after the snapshot index. A backup does not
start this protection. The request has no peer id. The first of the
lagging peers to report that index identifies the receiver. Only the
core's accepted replication progress can advance the cut. Sending a
frame counts as activity only. Loss of the term ends protection. The
usual checkpoint, flush and durable commit checks still apply to every
cut. No vote, write acknowledgement or file format changes.

While the tail builds up, the Peacekeeper slows admission of large SQL
writes. It uses the bytes of the statement, transaction or encoded result
available at scheduling time. A short INSERT that computes a large row
can run on a worker and wait before the usual conflict check. Small
writes can go past it within the normal rules for locks and connection
order. Reads, replication and the event loop continue.

A large admission waits for the time the follower took to receive that
many bytes plus about 20%, up to three seconds. Before the first sample
the allowance is three seconds. A request ten seconds old passes this
gate. Its other waits, such as replication itself, can take longer.
In particular, to avoid a burst of CPU work, a computed INSERT can
wait for a running search before it reaches the gate.
The Peacekeeper gives up when the measured rate cannot fit the bounds,
after five seconds without progress, after one minute in all, or if the
protected tail passes 256 MiB or 50,000 entries. The normal policy then
applies and that peer gets no new protection for three minutes. A very
slow peer may still need several snapshots. This bounds what a stalled
peer can cost the other writers.

**On disk.** The log is a directory of 64 MB segments plus a small `logbase`
file (two checksummed slots, one fdatasync). The base is written before any
segment is removed; segments wholly at or below it are deleted, entries at or
below it in the first kept segment are skipped on open. A log from before
segments is adopted as the first segment.

**Snapshot transfer.** When a peer needs entries below the Peacekeeper's
base, the Peacekeeper offers its state instead (`Snapshot` message, at most
once per heartbeat). A data node fetches it over the client port
(`SNAPSHOT`): the sender streams every live key at one durably committed
version, read on its own thread from a frozen *view* of the store (shared
memtable roots and table files; a table deleted by a later compaction
stays readable through the open handle), so its event loop never scans. The
receiver loads the rows into `store.incoming`, makes it durable, reads all of it
back and marks it.
Installing then pauses the core briefly and does, in order:
1. wait until the live store has no background job in flight;
2. empty the log and write the new base durably, which is the commit point;
3. swap the store directories and reopen; only then the marker and the store
   before (`store.old`) go.

A copy is not taken over when the log has reached its index meanwhile (the
Peacekeeper changed and the new one still had the entries): what the log has
past it was confirmed, and must not go with it.

What a start does after a crash is decided in `start.rs`, before anything is
changed: a marked copy that is whole is installed if its index is the log base
or past the end of the log (step 2 empties the log before it writes the base,
and the entries that went were confirmed); else it is dropped. A copy that is
not whole never replaces anything. The copy's directory entry is synced when the
copy is begun, the marker goes only once the swap is on the disk, and a copy that is
thrown away loses its marker first. The core always drops its log tail on an
install, even a matching one, so the driver and the core never need to agree
on whether to keep it. A witness, which holds no data, just moves its base.

**Simulator.** Per seed, compaction is off, rare or frequent; snapshot
fetches take 1–80 ms and sometimes fail. The checker verifies that every
installed snapshot matches what the group applied. The simulator found two
issues on the way:
- the driver installing a snapshot older than what its engine had reached
  in the meantime (the fetch must be skipped);
- a fault model gap: a node that rejoins after a crash counts as impaired
  until its log again reaches the group's commit point and its voting bar
  (doc 02), since compaction made catching up slower.

A tempting fix for a rare stall, refreshing the voting bar while counting
the node's own log as healthy, lost committed writes in the sweep and was
dropped. A second failure while a restarted node still waits for its bar
therefore stalls the group rather than risk it (needs an operator; noted).

**Cluster check (three machines, dev restore data).** The upgrade adopted the
old single-file logs. A follower wiped to an empty disk copied 25.6M store
records (2.1 GB) in 3 minutes and caught up. The transfer caused no
elections, and the sender had one slow loop turn. The first version served
pages from the event loop and caused 62 elections; that is why the sender
now runs on its own thread over a view.

## 6b. Tests (charter doc 00)


- **Model test**: thousands of random puts, deletes, flushes, compactions,
  reopens and rollbacks, checked after every step against a plain
  `BTreeMap<(key, version), value>` reference, for `get` and `scan` at
  random versions above the horizon.
- **Crash test**: stop at every point of a flush and a compaction (files
  half-written, manifest not yet renamed); reopen; the reference must still match.
- **Power cuts and disk errors** (`tests/power.rs`): doc 00, T4.
- **Corruption**: flip bytes in tables; open must refuse or report, never
  return wrong data.
- **Levels**: three shuffled passes of overwrites and deletes over 3,000
  keys with tiny limits (several levels form), every key checked, then
  reopened with the log replayed above the checkpoint and checked again;
  compression shrinks repetitive rows at least 3×.
- **Mutants** (`scripts/store-mutants.sh`, every store test): GC, stale
  compaction results, level search order, the bottom-level rule for
  tombstones, trivial moves over overlapping tables, partial level-0 merges,
  missed edge overlaps, rollback and checkpoint bugs are each planted and
  must be caught.
- Cluster: after a failover test, every data node returns identical `scan`
  results at the same index.

## 7. Later stages

2. ~~Snapshot transfer, log compaction~~ (built, §6). Still to do: send
   table files instead of rows, resume an interrupted transfer, and throttle
   the sender.
3. ~~Levelled compaction, compression, a block cache~~ (built). Still to do:
   compact row encoding (varints), bulk ingest of sorted files for
   restores, more than one compaction at a time, and the encodings embedded
   time-series stores use for time-series tables.
4. ~~Rows, columns and secondary indexes on top~~ (built, doc 08).
5. ~~A simulated filesystem, so that crashes in the engine are covered~~ (done
   otherwise: real files, recorded and cut, doc 00 T4).

## The block cache

Blocks are kept unpacked, in 16 parts with a lock each. In each part (this is
S3-FIFO):

- A block read for a statement begins in the small part, a tenth of the room.
- When room is needed and the small part is full, its oldest block goes. If it
  was used again since it came, it moves to the main part instead.
- In the main part the oldest goes, unless it was used since it was last
  looked at: then it stays for up to three more rounds.
- The names of blocks that went from the small part are kept for a while. One
  that is read again in that time begins in the main part.

A range uses the cache the same way, until its statement has looked into as
many blocks as fill half the small part. After that it only borrows what is
there: a block it finds is not "used again", one it reads does not stay. So
the same month asked for again and again stays in memory, and one long walk
takes little from others. (Before 0.1.5 a range kept its first block only.)
A compaction borrows too, and what it asks for is not counted.

A compaction writes the same rows into new files, and the blocks of the old
ones go. So a block of which at least half came from blocks in the cache is
put there while it is written, in the main part if those were used again. (Before, each
compaction was followed by a dip: all that it had moved was read anew.) If the
file does not come to be, its blocks are forgotten.

InnoDB counts more than this cache: each page on the way from the root of the
index, and pages it read ahead are not counted as read for the statement. Measured on
9.7.4, 300,000 rows: 3.4 pages asked for by a read by key and 247 by a list of
50 rows through an index, where nadb asks for about one block for each row. So
90 % found here are about 97 % there. To compare the two, take blocks or bytes
read per statement.

What was tried on recorded accesses, data three times the cache (found in
memory, a load of readings / a shop): CLOCK without ranges 96.2 / 55.5 %, LRU
with a midpoint 97.0 / 69.3 with ranges, 2Q 96.6 / 68.3, S3-FIFO 97.0 / 70.1, W-TinyLFU
97.1 / 70.9. Blocks kept over a compaction add 0.6 and 0.8 to S3-FIFO. Who goes
matters little, then, and that ranges stay matters most. A part for packed blocks (60 %
of the room) found 98.6 / 72.6 % but each block found there has to be unpacked,
which by our estimate costs more CPU than it saves as long as the system has the file in memory.

## Reading long ranges cheaply

A range visitor first looks for an already verified block in the node's
cache. It holds that page while reading the records, even if another thread
evicts the page.

On a miss, the visitor reads up to 256 KiB of neighbouring blocks per
system call, stopping before the next cached block. It starts with one
block, then requests twice the number just read, reuses one buffer for
blocks that do not stay, and checks each block with a checksum of 64-bit words. The first format's
byte-at-a-time FNV took as long as LZ4: over 1.9 GB of blocks (13.8 GB
unpacked), read 1.1 s, checksum 2.6 s, unpack 4.2 s; the new sum takes
0.16 s and one reused buffer brings unpacking to 3.3 s. A filter over
2.55 M rows of 39 columns went from 1.6 to 1.1-1.2 CPU seconds. Blocks
written before keep their codec byte and sum and are read as they are; a
merge rewrites them. An older binary cannot read the new blocks.

## One block for a row, not two

The index of a table has the first key and version of each block. A read
wants the newest version it may see; where a block begins with the wanted
key, a newer version may be the last record of the block before, so both were
read. Rows of 20 to 64 KB have a block each: every read of one was two.

One bit for each block now says that the block before it ends with ANOTHER
key (`apart.rs`). Only then the read goes straight to the block. A bit that is
not set, or not there, says nothing, and both are read: a guess would give an
old row.

- **New files** have the bits behind the last entry of the index, under the
  table's checksum. nadb 0.1.2 reads as many entries as the index says and
  steps over the rest, so the format has the same number and going back works.
- **Files from before** may stay for months. After a start the node reads each
  of them once, one after the other, on a thread of low priority, and writes
  the bits into `000123.apart` beside `000123.sst`: with the table's number, a
  copy of its footer (which has the checksum of its index, filter and last
  key) and a checksum. A file that does not fit or is damaged is as none.
  0.1.2 looks at no such name. It is removed with its table, and at a start if
  the table is gone.
- It gives way: 256 KB, then a rest of nine times as long as that took, and
  three times that while others read. On a disk that takes 25 ms for each read
  the slowest small read got about 15 ms slower (it may wait for one such
  piece), the 99th percentile and writes did not change; 467 MB took 12 s on
  a quick disk, and would take about 40 minutes on that slow and busy one.
- A copy for another node and a backup are rows, not files: the bits never
  travel.

The log, `nadb status` and `nadb_step_*` in the metrics say how far it is.

## Rows without their long values, beside the table

A row lies in one piece, so who wanted a number of it read the 64 KB beside
that number too. A table file that is mostly long values now has a companion,
`000123.slim.apart` (`slim.rs`): the same keys and versions, each value of
1 KB or more left out (its place says how long it was, and nothing may be decided on that). A SELECT that wants
none of the columns left out in a file reads the companion of that file
(`View::narrow`, `Reader::narrow`); all else reads the table.

- **Written with the table** by a flush or a compaction, if it is at most a
  quarter of it. For files from before, one thread makes them after a start,
  one after the other: it uses the CPU and the disk a tenth of the time, but
  that also when the node is busy (waiting for a CPU counts as rest). 617 MB
  took about 25 s on 2 CPUs under full load; reads lost nothing that could be
  measured, small writes 6 to 10 %, about as much as two runs differ. The log
  and `nadb_step_*` say how far it is.
- `nadb short-rows stop` ends the making on running nodes, `faster` gives it half of the time, `go` the tenth again. Those there
  are stay in use. It holds until the node's next start; `nadb status` and `nadb_step_share` show it.
- **Never what fills the disk.** None is made unless two margins stay free
  above `--min-free-mb`; with less than one margin all are deleted, before a
  write is refused (looked at each second). A margin is a fiftieth of the
  disk, at least 1 GiB and at most 16. For want of room nothing is noted: it
  is tried again, and the log has a line.
- **Never needed.** It ends with the footer of its table and a checksum: one
  that is missing, cut off or another table's is as none. A block of it that
  cannot be read is made again from the table while reading, with a line in
  the log. It is no part of the MANIFEST, of a copy for another node or of a
  backup, and goes with its table.
- **0.1.4 and before** remove it at the start (they know the ending, not the
  name). After going back up it is made again.
- **A value that was left out is an error if it is asked for**, never NULL,
  and a short row cannot be written (`Batch::put`).
- **Whole rows are read** in a transaction that notes what it reads for its
  COMMIT, for UPDATE and DELETE, under a row policy, by a SELECT with a
  subquery, and where a wanted column is long in some row of the file. Not
  built; transactions would need another way to tell that a row is unchanged.
- **What is left.** 20,000 rows of 65 KB, a cache of 200 MB, 32 connections, 2
  CPUs, one run: the newest row by an index 3.2 -> 628 per second (MySQL 9.7.4:
  258), a list of 50 rows 7.5 -> 1956 (2783), a filter over all rows 2.1 -> 116
  (242). In the middle the list takes 3.1 times as long as in MySQL, and 3.9
  times on the same table without the long column: that is what nadb needs for
  a row, not the long values. The same goes for the filter.

## Stretches without a live row

A delete leaves a marker until a compaction, and so does an index entry of a
row that changed. A job queue (`WHERE done = 0 ORDER BY id LIMIT 1`) walked
over the markers of every job done so far: 12 times slower at the end of
50,000 jobs. A read that meets 64 markers in a row notes the stretch in
memory (`gaps.rs`), and later reads step over it, up and down, in memtables
and tables alike. A put into a stretch cuts it before the row can be seen; a
read that began before a put notes nothing about that key; a rollback forgets
all. What is noted holds from the version it was seen at, so an older
snapshot does not use it. Until a read meets such a stretch a write pays for
one look at a flag. The first read after a large delete still walks it once
(about 0.1 s for 900,000 rows), and the first after a restart.

If jobs finish out of order, one open job can separate two long stretches.
Once it closes, a read crosses its marker and reaches the next known
stretch. The read records the part it just crossed even if it saw fewer
than 64 markers. Later reads can then cross both stretches in one jump.
Each part keeps its own version until the usual merging of old notes.
The same check for intervening puts applies in either direction.
If a newer put prevents a scan from recording a stretch, the scan keeps
using the stretches it already knows but records no more. Otherwise an
old snapshot could search thousands of recent puts under the lock at
every jump. The next scan can record stretches again.

A key written many times is not walked through either: after 8 versions of no
use a read jumps to the one it wants, by the index of blocks in a table.

## Large log entries

An ordinary INSERT, UPDATE, DELETE or COMMIT with at least 1 MiB of encoded
changes can spend several turns preparing its log checksum. Each turn
consumes at most 2 MiB. After validation the leader holds the next log
slot for that statement, including its term and index in the checksum.
Other proposals wait, including rebuild barriers. Peer traffic and ticks
continue. Losing leadership discards the draft without appending anything.
Account protection, restore and ALTER keep their original proposal path.

Before proposing an entry of at least 1 MiB the leader sends a round to its
peers. A caught-up peer gets a heartbeat before it reads the frame. A peer
catching up follows the ordinary replication limits. For one large entry
the sender writes the frame header, the log's shared bytes and any trailing
timestamp. The receiver checks the checksum in 256 KiB pieces while
reading into the final buffer. Only a complete valid frame goes to the loop.
Both ends use the existing wire format.

For a sorted batch of more than 10,000 distinct keys, the store can merge
the batch with the active memtable in one pass. The new version goes
before any old version of the same key. The new chunks share old records,
and old views retain their own gap notes. For a repeated version or a
small change beside a large memtable, the store inserts key by key.
On a data node, an SQL entry of at least 1 MiB or more than 10,000
changes takes a separate path once committed. One worker builds a private
root from the active memtable and the sorted changes. The leader can hand
over its batch. A follower decodes straight into the merge. The old root
stays readable. An older flush can finish, but the active root cannot
freeze until the merge finishes. Smaller entries still apply on the loop.

The loop publishes the root, new gap cache, catalog invalidations and
applied index together. A rollback past the entry or a snapshot swap
invalidates its ticket even if the index is reused. A snapshot can go
only as far as both publication and durability allow. New SQL work waits
for publication. The leader holds default and instant confirmations until
then and reports an indeterminate result if it steps down in between.
Fast keeps its earlier acknowledgement.

The wait for publication, or for a flush that is behind, does not count
towards the limit a read has for [its proof of leadership](16-read-lease.md):
no proof is asked for in that time. A Peacekeeper knows which entries wait.
While they are all its own and none changes an account, its connections go
on with the accounts they know. Otherwise they look again, and that look
waits for publication. `scripts/in-step-test.js` checks both, and how soon an
account that is dropped beside a large entry is refused on each node.

`scripts/large-entry-test.js` stops publication on one test node. It sets
`NADB_TEST_PAUSE_LARGE` to the name of a file in the test directory and
creates that file on the chosen node before the insert. After building a
private root the apply worker logs its index and waits while the file
exists. The event loop and log writer continue. The test checks that the
same entry is committed and flushed but still private, then kills the node
or removes the file to let publication continue. Restarts and mixed-version
runs have no pause. Without the setting the worker starts its ordinary
loop, with no file or setting to check per entry.

Later committed entries stay in the log. While publication or flushing
holds up a follower, it admits at most another 64 MiB of payload or
4,096 entries, whichever comes first, until it catches up. This bounds
the additional suffix. It excludes the current merge, log already held,
peer buffers, older views and table caches. The follower checks the
usual prefix and accepts only whole entries. The leader resends the rest.
A large frame can still delay the next heartbeat on its connection.
Peers with [return heartbeats](16-read-lease.md#heartbeats-during-a-large-transfer)
can also receive an empty Append on the opposite connection.
