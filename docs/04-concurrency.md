# 04 — Concurrency: why nadb does not inherit SQLite's write lock

Status: built in a different form: transactions have MySQL's isolation levels, REPEATABLE READ unless one asks for another; SERIALIZABLE is optimistic, checked at COMMIT (doc 10), and since M2.6 locking reads and writes also hold row locks others wait for (`rowlocks.rs`), with deadlock detection. Status of the work: `ROADMAP.md`. It answers The owner's question: can nadb replace SQLite and do away with its single read/write lock and foreign key problems?

## 1. Two different problems

| Problem | What fixes it | Where it lives in nadb |
|---|---|---|
| **Availability**: a node dies, leaves or restarts | Replication: the log is copied to other nodes, a node catches up from the log, and the Peacekeeper fails over | The replication core (docs 02, 03). Built and simulated. |
| **Concurrency**: many clients writing at once on one node | The storage engine's locking design | The engine (this doc). Built, see the status above. |

Catching up on the log solves the first problem, not the second. A database could replicate perfectly and still allow only one writer at a time. To beat SQLite on concurrency we must build the engine differently, not only replicate it.

## 2. What SQLite actually does

- **One writer per database file.** A write transaction holds the database-wide lock from its first write until COMMIT, including any time the application spends thinking in the middle of the transaction. Every other writer waits or gets `SQLITE_BUSY`.
- In WAL mode readers do not block the writer, which helps, but writes are still one at a time, each commit is its own fsync, and the WAL is local to one machine.
- **Foreign keys are off by default.** They have to be switched on with `PRAGMA foreign_keys = ON` on every connection, so one forgotten connection silently skips them. Column types are loose (type affinity).

## 3. What nadb does instead

**One ordered log does not mean one writer.** The Peacekeeper orders *results*, not *work*:

1. **Transactions run concurrently** on the Peacekeeper with row-level locks and MVCC (multi-version rows). Readers never block writers, and writers block each other only when they touch the same rows. This is the InnoDB/Postgres model.
2. **At COMMIT**, a transaction's row changes become one log entry. Ordering is just taking the next position, which costs microseconds and involves no lock held across the transaction.
3. **Group commit**: one replication round trip and one fsync cover every transaction that committed in that window, so throughput grows with load instead of being capped at one write per fsync.
4. **Replicas apply the log in order.** Each entry is already the result of a resolved transaction, so applying it is mechanical. No conflict is possible there.

**Foreign keys are on by default.** They are checked at write time on the Peacekeeper, as InnoDB does. As in MySQL, `SET FOREIGN_KEY_CHECKS = 0` turns them off for one connection (doc 10). Types are strict unless `sql_mode` says otherwise.

**The trade we keep:** all writes for one group go through its Peacekeeper. On one machine that is the same limit as any single-primary database (MySQL, Postgres), and it removes multi-writer conflicts entirely. Read capacity is to scale with replicas (doc 02 §4, not built: reads go to the Peacekeeper too). Write capacity scales by placing different databases in different groups (doc 03).

## 4. Where SQLite still wins

SQLite is a library inside the app: no network, microsecond reads, one file. nadb is a server. For the phone app's offline store or an embedded device, SQLite (or an embedded time-series store) remains the right tool.

**An option for later: an embedded mode.** The core is sans-IO (doc 00), so nadb can run as a library inside a process, with the same engine, the same file format and no network. Starting like SQLite and then adding replicas for HA without changing application code would be a strong reason for anyone to switch. Not planned yet; it does not affect the current design except that it must stay possible.

## 5. What this asks of the engine (input to the engine design)

- MVCC row versions, with garbage collection of old versions once no reader needs them
- row locks and deadlock detection (MySQL returns error 1213; we match it)
- a commit pipeline: assign log position → replicate per durability level → make the result visible → ack
- foreign key, unique and check constraints enforced on the Peacekeeper before the entry is built
- simulator support for concurrent transactions: Elle-style isolation checking (charter T2)
