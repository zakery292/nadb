# 09 — Network, encryption and node roles

## 1. Separate the connections

The peer port carries replication. The native client port carries commands
and forwarded work. The MySQL port and the HTTP console serve clients.
Check the settings on every node. See [access control](06-access-control.md)
for the options, certificate trust and the exceptions for health checks.

| Connection | Default with a cluster key |
|---|---|
| Peers and native commands | TLS 1.3 and proof of the shared cluster key. The key identifies a cluster member. It does not identify a particular node. |
| MySQL clients and console | TLS 1.2 or 1.3 is available. The client must request it. Use `--tls require` to require encryption for MySQL and the protected API. |

Without a cluster key, the normal setup listens locally. Disabling TLS
leaves traffic in the clear. A shared key does not encrypt the disks.
See [TLS setup](../crates/nadb/src/tls.rs) and
[link authentication](../crates/nadb/src/link.rs).

## 2. Node roles

| Role | Votes | Can lead | Keeps |
|---|---|---|---|
| Data | Yes | Yes, once eligible | Replicated log and table data |
| Witness | Yes | No | Log positions, terms and checksums |

[Placement](03-placement.md) covers the two-site case. A witness is not a
backup. Use [backup and restore](11-backup.md) for an independent copy.
Membership is fixed. A replacement that recovers an existing member's
state does not change the set of voters.

## 3. Elections and shortages

- `--min-free-mb` sets how much of the disk stays free: a twentieth of it, at
  most 1024 MiB, without the option (0: no limit). With less on the
  disk of any node that is up, statements that make the data grow (INSERT, UPDATE,
  CREATE and ALTER TABLE, CREATE VIEW, a restore) fail with 1021 and an ALTER
  that copies its table waits; reads, DELETE, TRUNCATE and DROP go on. So does
  the COMMIT of what a transaction wrote before: with large ones, leave room
  for them. It ends by itself
  once the reserve plus another tenth of it (at most 128 MiB extra) is free. The error and the console name the node. To
  go on without it, stop that node: what is down does not count (after 10 s).
- A node that is far behind copies the data of another. If that copy does not fit
  on its disk, the part that came is deleted, `nadb status` says so and the metric
  `nadb_copy_no_room` shows the consecutive attempts that did not fit. It asks again after 5 s, 10 s ... up to 5
  minutes, or as soon as there is clearly more room: make room, and do nothing else.
  A copy ends when less than 64 MiB are free before its next part. A node that
  starts without its files says this in its log only: until it has its copy it
  answers no status.
- `--cache-mb` sets how much memory a data node keeps table blocks in
  (the block cache). Without it the node asks for a quarter of the
  available memory, at most 4096 MiB. The node can lower
  either setting at startup. It leaves 256 MiB for other work, room for
  both results under construction and replies awaiting clients (each an
  eighth of memory, at least 16 and at most 256 MiB), and an extra eighth
  of the cache for overhead. With no room left, the cache is off.
  On Linux, when resident memory exceeds seven eighths of the limit, the
  node reduces the cache again to aim for three quarters. After two minutes
  below thirteen sixteenths, it raises the capacity by a thirty-second of the
  startup capacity every 15 seconds, up to that startup capacity or until the
  next step would pass thirteen sixteenths. This
  also works when a burst emptied the cache. Only reads fill the extra
  space. A missing sample or a return to thirteen sixteenths restarts the wait.
  The check runs every quarter second. A burst between
  checks or a workload larger than the limit with the cache off can still
  exhaust memory.
  See `nadb_cache_capacity_bytes` for the current limit and `nadb_cache_bytes`
  for space charged. The gauges for statements, answers, transactions and
  pending log payloads describe parts of the process. Do not add them to
  the allocator totals. `nadb_allocator_free_bytes` is what the allocator
  holds in memory beside what is in use.
- GNU/Linux builds of 0.1.6 use jemalloc unless allocation tracing is enabled. Its initial configuration sets
  four arenas, a background thread and a 1,000 ms dirty page decay time.
  See [memory management](../crates/nadb/src/memory.rs).
- `--election-ms` defaults to 300. The heartbeat interval is a fifth of
  that setting, capped at 100 ms. An election timeout starts a process
  that needs a majority. It is not a deadline for the next successful
  write. Keep election settings the same across nodes. See
  [leases and hand-over](16-read-lease.md).

## 4. How reads get CPU time

The server starts up to 16 regular read workers, two workers for short
reads and two that can try waiting reads. Since 0.1.6 a local
MySQL connection can also try eligible reads on its own thread. It needs an
available slot and an eligible view. The normal read proof still applies.

A trial is limited to 1,024 rows, 4 MiB and 200 ms. Since 0.1.9 it is 8,192
rows on the connection's own thread, for a statement whose like did not fit
1,024. Only statements safe
to try again qualify. A trial that runs out of budget gives up its partial
answer. The server can then run the statement normally. Failed trials
reduce the rate of new attempts. The shared read queue remembers slow query
shapes for up to ten seconds. See [the queue](../crates/nadb/src/quick.rs),
[the view](../crates/nadb/src/own.rs) and
[eligibility](../crates/nadb-sql/src/query/light.rs).

A virtual address-space limit can reduce both worker and connection counts.
Before starting a client thread the server checks for space for its stack
and a margin of one sixteenth or one eighth of the limit, depending on stack
size. Under pressure a client can get a busy response. See
[thread limits](../crates/nadb/src/limits.rs).

## A node that says nothing

A forwarding node passes client statements to the Peacekeeper, which
holds their open transactions, row locks and named locks. If the node dies, its
connections close and all of it is given back at once. If it is cut off, or its
process stands still, nothing closes. So the Peacekeeper closes the links of a
node it has not heard of for 5 s (nodes talk many times a second, also when idle).
The transactions are rolled back, and their clients get 1053 or a lost
connection when the node is back. This identification needs a cluster key.
Without one the fallback on Linux is TCP keepalive after 10 s idle,
with three probes 5 s apart, and a 60 s timeout for unacknowledged data.

If only one direction is cut, the Peacekeeper hears nothing and the node's clients
can still work: their links are closed once, the new ones they make are left alone.
Such a link is given up when the other machine acknowledges nothing on it for 5 s,
asked every second, so that a cut that becomes a full one keeps no rows locked either.
(A node cut off in one direction whose process then stands still is not noticed:
its kernel goes on answering.)

A link for replication that acknowledges nothing for 2 s is made anew. TCP by
itself would wait ever longer between its attempts, also after the network is back.

Test: `node scripts/silent-node-test.js BINARY`.
