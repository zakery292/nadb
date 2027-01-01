# 04 — How concurrent transactions interact

The Peacekeeper orders commits. Several clients can have work in progress
at once. Each open transaction keeps a private batch. Its statements can
see its own changes. Other clients cannot read that batch.

## Which rows a read sees

| Isolation level | Plain SELECT |
|---|---|
| READ UNCOMMITTED or READ COMMITTED | Each statement gets a new committed view. Neither reads another transaction's unfinished changes. |
| REPEATABLE READ (default) | The first consistent read fixes a view. WITH CONSISTENT SNAPSHOT takes it at the start. |
| SERIALIZABLE | One view until the transaction writes, then the current view. COMMIT checks the reads again. |

Writes and locking reads use the current state. If one client reads a value,
computes a new one and writes it back, another client can change the row
between those steps. Use one UPDATE that computes the new value, or read
the row FOR UPDATE in the same transaction.

## Where a statement can wait

The leader tracks shared and exclusive key ranges in
[`rowlocks.rs`](../crates/nadb/src/rowlocks.rs). A scan can cover gaps as
well as rows. The server can put a conflicting statement aside and run it
again when the holder finishes. Two statements that change different rows
can still conflict if they read overlapping ranges.

At SERIALIZABLE the server records values and checksums of scanned pages.
If validation at COMMIT fails, the transaction rolls back with 1213.
A change of leader also ends open transactions. Retry a rolled-back
transaction from the start. A lost connection during COMMIT can leave the
outcome unknown. Check the outcome before repeating a non-idempotent write.

See [transactions](10-mysql-protocol.md#transactions) for savepoints,
limits and retry rules, [storage](07-storage-engine.md) for the lifetime of
a view and [the read lease](16-read-lease.md) for the proof that a node can
answer.
