# 17. Sending a SELECT as it is read

Status: built, since 0.1.1 (`nadb/stream.rs`, `nadb-sql/query/stream.rs`). What
follows is the proposal for [R2](ROADMAP.md) at `e9e6f71`, kept as the reasons
for it: "today" and the line numbers are of that commit. The [limits of
buffered results](10-mysql-protocol.md) hold for all other SELECTs. The target was one `mysqldump
--quick --single-transaction` of a table larger than 256 MiB while writes
continue.

## From a snapshot to rows

Paths below are relative to each crate's `src`. Today the read worker calls
`select_limited` (`nadb/server.rs:1484`). In `nadb-sql/query.rs:6664–6681`
each projected row and its sort keys count against the shared result pool
(1105 at exhaustion) and stay in `out_rows`. An ordered scan still sorts and
collects at `query.rs:6863–6887`. `server.rs:1501–1505,3880–3926` builds one
JSON answer. `nadb/answer.rs:91–95` checks a separate budget. The MySQL
connection parses it all, samples types and writes packets
(`nadb/mysql.rs:3925–3930,3985–3989,4039–4096`).

**Choose once before output.** Give the outer SELECT an optional row sink.
Stream one ordinary table, full scan or ranges, with predicates, projection,
OFFSET and explicit or session LIMIT. For ORDER BY, let `ordered_plan` prove
the key order even without LIMIT (`query.rs:2883,6598–6610`). Allow a wider
primary scan with residual filtering when cost alone ruled it out. Keep
direction, prefix and collation checks. Walk bounded pages in either direction
through the same reader, including secondary lookups one at a time. Reuse
Pick, residual tests and projection. Skip OFFSET matches, stop at LIMIT and
count in u64. No speculative restart, parallel collection, final sort or
five-million-row ceiling on this path.

Keep buffering for actual sorts, grouping, aggregates, DISTINCT, windows,
joins, subqueries, views, CTEs, unions, locking reads, assignments, INTO,
SQL_CALC_FOUND_ROWS and types requiring samples. Derive fields and flags
before rows, including empty results. Apply the existing decimal, JSON and
text conversions per row. Keep internal consumers, HTTP and CLI on their
current format.

**One moment.** Keep admission and the proof after taking the view
(`server.rs:1346–1397`, [16.4](16-read-lease.md)). Hold that view, catalog,
transaction overlay and statement context throughout. Keep `reads_from`, the
current ACL and column checks including `same_things` before metadata, and
`policy::enter` around every scan (`server.rs:1453–1484`, `query.rs:5219`).
Keep served node, term and applied index fixed. Charge SERIALIZABLE read
records as they grow against the transaction budget and deliver them before
completion, including on interruption. Preserve the existing rollback on
overflow.

## Delivery and failure

Only a MySQL result consumer requests `stream:1` on the existing SQL header
(`nadb/main.rs:1005–1033`). Preserve rights markers. The base version ignores
the option and returns one JSON line. Without opt-in, always use that line. An
eligible plan opens a stream with a tagged line followed by length-prefixed
frames for fields, typed cells and exactly one End or Error. Validate lengths
before allocation. Flush the first row promptly. Use the same events locally
(`nadb/direct.rs:44`) and through a follower (`server.rs:3536–3564`). Keep
request order and frame heartbeats between batches. The port owns packet
sequence, fragmentation, text and prepared binary encoding, status and
multi-result flags. Apply warnings and last ID as today. Only End with
matching row count sets found rows and permits final EOF.

**Proof at release.** At the Peacekeeper, after dequeue and before releasing
each batch, including fields, data-dependent errors and End, check the
original term, higher terms heard and BOOTTIME lease in one consistent
publication. Invalidate on step-down before Release. Recheck after a write
would block. Forwarders abort on a known leader change. Pause on lease expiry.
Require a renewed same-term lease or one same-term majority round begun after
this batch was ready (`server.rs:1195–1245`). A round covers just that batch.
Never refresh the snapshot. Step-down, lost proof at the read-round deadline
or a higher term aborts. No streaming under `AsBefore`. Bytes already released
can arrive late. Never retry once the stream starts, including via
`ask_within` (`main.rs:1223`).

**Small local answers.** A direct MySQL read of one range with light
expressions can hold the first page until the worker returns its read set.
Limit the field estimate and the row buffer to 32 KiB each. Switch to the
normal stream on overflow, before another page, or when the first page
cannot satisfy the limit. Send a complete answer as one batch through the
same proof and progress checks, including on short writes. Forwarded reads
and expressions that can wait still stream immediately.

**Bound the wait.** Use a one-slot channel with 64 KiB batches. Allow one more
batch at each end. Cap scan pages at 1 MiB plus one row, including overlays.
Reserve actual buffer capacity against each node's answer budget before
growth, including packet buffers, oversized single rows and encoding scratch.
Split large payloads into frames. Fail with 1105 if a row cannot fit. Release
charges on drop. Limit simultaneous stream workers to leave capacity for other
reads. Backpressure stops the scan outside CPU shares and store locks. The
event loop never waits for space. Poll stop and disconnect during scans, queue
waits and writes. Use short timed writes, including over TLS. Propagate flush
failures (`mysql.rs:259–281`). KILL QUERY sends 1317 and preserves the
transaction when the socket can take ERR. Disconnect or KILL CONNECTION
cancels both ends and rolls back. Drop the worker view on every exit.

**Client progress.** A stream has no fixed lifetime. Replace the 120 s
`SQL_WAIT` cutoff for streams in the worker and request waits, including
forwarding (`server.rs:1411–1439,3381–3392`). Keep any effective
`max_execution_time` deadline from statement start. At the MySQL port, time
delivery on a monotonic clock only while output is pending. Exclude the
time spent waiting for a worker or a peer to produce the next batch. Stop after
60 s without a successful client write while output is pending. After 120 s
of delivery, also stop if total result bytes written to the client divided
by accumulated delivery time falls below 64 KiB/s. Check during writes and
while waiting for the client to accept bytes.
Heartbeats and internal transfers do not count. Cancel upstream on either
limit.

**Disk cost.** Compaction can unlink files still open through a view
(`nadb-store/lib.rs:1876–1888`). Report their count and bytes in STATUS on
the node holding the view. Count shared files once until the last reference
closes. Keep accounting for transaction snapshots between statements.
Use the local free-space sample in `nadb/room.rs:96–119`. With a nonzero
write reserve, start cancelling views that retain old files at the reserve
plus the existing recovery margin (10% of the reserve, capped at 128 MiB).
Cancel the oldest affected stream first, before checking whether to refuse
writes. Return a disk space error and release the view. If a transaction
still pins those files, roll it back and report the abort to the client.
Other transactions keep their snapshots until they end or time out after
ten idle minutes.

On failure cancel the producer, discard pending rows, send ERR at a row
boundary and skip remaining statements in the command. Close on partial
packets, blocked writes or lost framing. Never pool an undrained link or treat
a missing End as success.

For text GET/SCAN, reject `bytes > budget()` as nonretryable `too_large`
before charging `ANSWERS_WAITING` (`server.rs:876,891,2819–2834`). Reserve
`busy` for temporary contention or unavailable workers.

## Acceptance tests to add

| Exercise | Required observation |
|---|---|
| Dump over 256 MiB during writes and compaction, restore, scan over 5 M narrow rows | First batch before scan finishes. Exact snapshot counts and checksums, one served version per read, successful dump exit |
| Text and prepared via both nodes, old/new pairs, WHERE, reverse composite ranges with and without LIMIT, NULL, blobs, LIMIT 0 and OFFSET | Compare fields, values, warnings and status with buffered execution. Check fallback and subsequent results |
| Restricted columns and policies, concurrent revoke, own writes and SERIALIZABLE conflict | Denial before fields, only visible rows, next statement rechecks rights, conflict still detected |
| Pause between batches, expire lease, isolate or replace leader and confirm a new write | Same-term proof resumes the original view. Failover or timeout gives error or disconnect, no replay or success EOF |
| Concurrent 30 MiB scans, KILL variants and disconnect | Bounded peak charges and RSS, short reads progress, 1317 keeps prior writes, disconnect rolls back, charges and file references return to baseline |
| Advance a test clock during direct and forwarded dumps | Cancel a stalled write at 60 s. After 120 s cancel a stream averaging below 64 KiB/s. At or above 64 KiB/s a dump continues past 120 s. A shorter `max_execution_time` still wins |
| Compact under two snapshots, inject falling free space | STATUS counts shared old files and bytes once. Disk pressure ends the views with errors before growth writes are refused. Rollback is visible and counts return to baseline |
| Late expression error, dropped frame, short write, oversized row, text budget boundary | Driver and dump fail on incomplete results. GET/SCAN at budget passes alone, one byte over fails immediately, contention retries |
