# 17. Sending a SELECT as it is read

Since 0.1.1 a client can read a large table without the server holding
the whole answer in memory. A single row, its metadata and the buffers
needed to send it must still fit. A client that collects all rows in a
list can still exhaust its own memory.

## From a snapshot to rows

The [SQL entry point](../crates/nadb-sql/src/query/stream.rs) offers a
sink to the outer SELECT. It uses the statement's view and the same
filters and expressions as the query engine. A transaction also sees its
own changes. Streaming changes when rows are sent, not the isolation level.

- A single table can stream. With ORDER BY the chosen scan must produce
  the required order. A sort that needs the whole input stays buffered.
- Joins, views, derived tables, subqueries, UNION, DISTINCT, grouping,
  aggregates, HAVING, windows, full-text matches, locking reads and
  SQL_CALC_FOUND_ROWS use the ordinary result path. The planner must also
  know how to describe each output column before the first row.
- For a small local result, the writer can receive the fields, one page
  and the end together. If the result outgrows that page, the producer
  can switch to a stream. Once delivery begins the server cannot restart
  the query as a buffered read.

[The producer](../crates/nadb/src/stream.rs) uses a channel with one slot.
It batches rows in 64 KiB buffers. A wider row gets its own frame.
When the client falls behind, the producer has to wait. Frames count
against the [node's answer budget](../crates/nadb/src/answer.rs).
That pool is separate from the memory used to build a buffered result.

## Delivery and failure

The Peacekeeper checks its term and [read proof](16-read-lease.md) at
release. A batch queued under an earlier lease gets no exemption. A new
majority round can supply the proof. A change of leader or an expired
wait can end the read. Cancellation, a statement deadline and disk
pressure can also interrupt it.

Delivery time excludes the wait for the producer. With data pending,
60 seconds without progress stops delivery. From 120 seconds of delivery
time the average must also reach 64 KiB per second. The server can close
a connection when it cannot finish a packet. Clients must check the end
of the result before treating a dump as complete.

## Between nodes

When a peer opts in, the response tag is `NADB-ROWS-1`.
[Framing](../crates/nadb/src/stream/wire.rs) uses a kind byte and a
four-byte little-endian count of payload bytes remaining. Each fragment
carries up to 64 KiB. A continuation repeats the kind and updated count.

| Kind | Contents |
|---|---|
| F | Column descriptions |
| R | Rows. Each cell has a four-byte length. All bits set denotes NULL. Binary data stays binary. |
| E | End of result, including the row count |
| X | Error |
| H | Empty keepalive |

[The MySQL writer](../crates/nadb/src/mysql/rows.rs) numbers the client's
packets, encodes text or binary rows and checks the terminal count.
An incomplete response cannot end as a successful result.

## Repeat the checks

Use a disposable local cluster and unused ports. Install the driver as
described in [the test guide](18-repeat-the-tests.md).

- `node scripts/stream-test.js SERVER LOOPBACK FIRST_PORT` checks the
  protocol. The script also supports `--tls` and `--timers`. For an older
  peer, add `SECOND_SERVER --mixed` to check buffered fallback.
- `python3 scripts/stream-dump.py SERVER LOOPBACK FIRST_PORT` starts a
  temporary node and tests a dump larger than the buffered result budget.
  The optional `--narrow` case adds 5,000,001 short rows.
