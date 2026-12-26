# 07 — Storage engine: versioned, log-structured

Status: DRAFT 1, 2026-12-26. Stage 1 (this doc's §2–§6) is being built in
`crates/nadb-store`.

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
  MANIFEST            current table list + checkpoint index; replaced atomically
  000004.sst          immutable sorted tables
  000007.sst
```

- **Memtable**: an in-memory ordered map of (key, version) → value or
  tombstone. Applied log entries go here.
- **Flush**: when the memtable passes a size limit, it is written as a new
  table (temp file, fsync, rename, fsync directory). Then the manifest is
  rewritten with the new table and **checkpoint = the highest applied index
  in it**. Everything ≤ checkpoint is now durable in the engine.
- **Table file**: data blocks of sorted records (key, version descending,
  value), each block checksummed; then a block index (first key of each
  block, offset); a bloom filter over keys; a footer with offsets, counts,
  min/max version and a checksum. A table is never modified after it is written.
- **Compaction**: when there are too many tables, merge them into one. While
  merging, versions older than the **horizon** are dropped, except the
  newest one at or below it (so reads at the horizon still work). A
  tombstone at or below the horizon, with nothing older beneath it, is
  dropped too. Stage 1 merges all tables into one (simple and correct);
  levels come when tables get big.

## 4. Reads

`get(key, at)`: memtable first, then tables newest to oldest; the first
version ≤ at wins (a tombstone means "not found"). Bloom filters skip
tables that cannot hold the key.

`scan(start, end, at, limit)`: a merge over the memtable and every table,
yielding the newest version ≤ at per key, skipping tombstones. Ordered by
key, so prefix and range queries (and later, indexes) come from the same code.

The server reads at its applied index. A read at the Peacekeeper's applied
index sees every committed write it has applied (doc 02 §6, reads see the
buffer once leases exist).

## 5. Crash safety

- A table is visible only once the manifest names it, and the manifest is
  replaced atomically. A crash mid-flush leaves a stray file, deleted on open.
- On open: read the manifest, check every named table's footer checksum,
  rebuild the memtable by replaying log entries **above the checkpoint**.
- The log can therefore be cut below the checkpoint later (log compaction).
  That needs snapshot transfer to followers that are further behind than the
  cut: stage 2.

## 6. Tests (charter doc 00)

- **Model test**: thousands of random puts, deletes, flushes, compactions,
  reopens and rollbacks, checked after every step against a plain
  `BTreeMap<(key, version), value>` reference, for `get` and `scan` at
  random versions above the horizon.
- **Crash test**: stop at every point of a flush and a compaction (files
  half-written, manifest not yet renamed); reopen; the reference must still match.
- **Corruption**: flip bytes in tables; open must refuse or report, never
  return wrong data.
- Cluster: after a failover test, every data node returns identical `scan`
  results at the same index.

## 7. Later stages

2. Snapshot transfer (ship tables to a lagging or new node), log compaction.
3. Levelled compaction, block cache, compression (with the encodings embedded time-series stores use
   for time-series tables).
4. Rows and columns on top: table id + primary key encoded so that byte
   order equals key order; secondary indexes as extra keys; then SQL (doc 08).
5. A simulated filesystem behind a trait, so the simulator covers the engine
   with the same crash model as the log (doc 00 rule zero).
