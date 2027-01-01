# 09 — Network, encryption and node roles

Status: design, not built except the cluster key and TLS (§1), §4a, §7 item 3 and "A node that says nothing". Status of the work: `ROADMAP.md`. The owner's question: two local nodes and one on a
VPS (offsite backup and storage), and the same in the cloud: do we build
tunnels between them, is data encrypted in flight?

Answer: **no tunnels.** nadb encrypts and authenticates every connection
itself, so a cluster works the same in a home lab, across a VPS and across
cloud zones with nothing else to set up. With a cluster key that is built
(doc 06 §6): TLS 1.3, and both ends prove the key inside it.

## 1. Encryption in flight: mutual TLS everywhere

Built: TLS on every port, and a shared **cluster key** (doc 06 §6.1, §6.5) in
place of certificates that say who is who. The key says "one of ours", not
"node 2": whoever holds it can claim any node id, and taking it away from one
machine means a new key for all. The rest is the plan; an authority's
certificates can then replace the key.

- `nadb init` creates a **cluster certificate authority** (an Ed25519 key
  and self-signed certificate) and the first node's certificate.
- `nadb join` gives a new node a certificate signed by that authority,
  using a **one-time join token** (§5).
- **Peer port**: TLS 1.3, both sides present certificates; a node accepts
  only certificates signed by its own cluster's authority, and only for a
  node id in the membership. A stranger cannot join, read or inject.
- **Client port**: TLS 1.3; the client checks the server against the
  cluster authority (or a public certificate if the operator provides
  one); logins on top (doc 06).
- Implementation: `rustls` (memory-safe, no OpenSSL). The simulator is
  unaffected: TLS sits below the message layer the core sees.
- `--insecure-lan` (built) lets a node without a key listen on the network, for
  test rigs, and says so loudly at start-up; without it such a node keeps to
  its own machine.
- WireGuard or a cloud VPC still work underneath if an operator wants them;
  nadb does not depend on them.

## 2. Node roles

| Role | Votes | Stores | Can lead | Serves reads | Use |
|---|---|---|---|---|---|
| **data** | yes | everything, readable | yes | yes | normal nodes |
| **witness** (exists) | yes | metadata only (term, index, checksum) | no | no | cheap third vote |
| **vault** (new) | yes | everything, **encrypted with a key it never has** | no | no | offsite copy on hardware you do not trust |

Per node, a **leader preference**: `prefer` / `normal` / `avoid`. An
`avoid` node (e.g. a data node on a VPS) only stands for election when no
healthy `prefer`/`normal` node exists; it is never a reason to be unavailable.

## 3. The vault role (offsite backup the provider cannot read)

- Entries are encrypted **on the Peacekeeper before they leave it** for a
  vault: AES-256-GCM (or ChaCha20-Poly1305) with a **cluster data key**
  that data nodes hold and vaults never receive. Term, index and checksum
  stay readable, so the vault takes part in the protocol like a witness.
- A vault stores the encrypted log and, after log compaction, encrypted
  table files (snapshots, doc 07 stage 2). Disk snapshots, provider staff
  or a stolen VPS see only ciphertext.
- **Commit rules** (doc 02): a vault counts as a voter. It counts toward
  "data nodes that hold the entry" only for the **instant** level's
  "survives the loss of every local node" option (§4), never for reads.
  Like the witness today, it receives entries only once the Peacekeeper
  has flushed them (option E), so it never blocks an election.
- **Restore**: start a new data node, give it the data key, point it at
  the vault: it downloads the encrypted snapshot + log and decrypts locally.
- The data key lives on data nodes (in a file readable only by nadb, or
  from a KMS in the cloud), and in the owner's encrypted backup of secrets.
  Losing every data node *and* the key = the vault is unreadable, by design.

## 4. Example layout: two local + one VPS

```
   local A (data, prefer) ── LAN ── local B (data, prefer)
            \                          /
             ─────── internet, mTLS ───
                        |
                 VPS (vault, or data + avoid)
```

- A write commits when a **majority** holds it; A and B are a majority, so
  everyday commits run at LAN speed and never wait on the internet.
- The VPS receives every write in order, typically tens of milliseconds
  behind: a live offsite copy, not a nightly one.
- One local box dies: the survivor and the VPS are a majority, writes
  continue, each now waiting one internet round trip. Nothing is lost.
- Both local boxes gone (fire, theft): the VPS holds everything committed
  at **instant** level for certain, and nearly all default writes (all but
  the last tens of milliseconds). Instant writes in this layout wait for
  the VPS too if the operator sets `instant_offsite = true`.
- VPS as **vault**: unreadable there, restore needs the key. VPS as
  **data + avoid**: readable there (can serve reads for a remote office),
  but the provider can read it too. The operator chooses.

## 4a. Elections and shortages

- `--min-free-mb` sets how much of the disk stays free: a twentieth of it, at
  most 1024 MiB, without the option (0: no limit). With less on the
  disk of any node that is up, statements that make the data grow (INSERT, UPDATE,
  CREATE and ALTER TABLE, CREATE VIEW, a restore) fail with 1021 and an ALTER
  that copies its table waits; reads, DELETE, TRUNCATE and DROP go on. So does
  the COMMIT of what a transaction wrote before: with large ones, leave room
  for them. It ends by itself
  once a tenth more, at most 128 MiB, is free. The error and the console name the node. To
  go on without it, stop that node: what is down does not count (after 10 s).
- A node that is far behind copies the data of another. If that copy does not fit
  on its disk, the part that came is deleted, `nadb status` says so and the metric
  `nadb_copy_no_room` counts the tries. It asks again after 5 s, 10 s ... up to 5
  minutes, or as soon as there is clearly more room: make room, and do nothing else.
  A copy ends when less than 64 MiB are free before its next part. A node that
  starts without its files says this in its log only: until it has its copy it
  answers no status.
- `--cache-mb` sets how much memory a data node keeps table blocks in
  (InnoDB's buffer pool). Without it the node asks for a quarter of the
  machine's or container's memory, at most 4096 MiB. The node can lower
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
- On Linux nadb uses jemalloc (linked in, version fixed), not the allocator of glibc. That one frees, copies
  and hands back under the lock of an arena, and the main loop stood in line for it. One node, 800 MiB, 1.3 CPUs, the same load of
  key reads, sorts and small writes, two runs each: with glibc the loop slept on such a lock in 14 and 20 % of looks at it, and 319 and 222
  turns took 20 ms or more; with jemalloc 132 and 37. Four arenas; free pages go back to the system after about a second, at once when
  memory is short. Page faults were three to six times as many, CPU time about the same.
- The others elect a new Peacekeeper after hearing nothing for
  `--election-ms` (default 300; the real wait is between one and two times
  that). Give every node the same value. Measured on one machine, killing the
  Peacekeeper: writes went on after about 0.6 s with 150, 1 s with 300, 1.5 s
  with 500 and 3 s with 1000. With the cluster inside a CPU quota that kept
  running out, 150 changed leader five times in 20 s and 300 not once. Nodes
  far apart need more.
- Reads run on 16 threads that start with the server; up to 1,000 more wait
  their turn. Two further threads serve reads by key and of nadb's own tables
  when all 16 are busy, so an insert does not wait for a long scan. Two more
  try the other `SELECT`s that stand in line then: up to 1,024 rows, 4 MiB
  and 200 ms. What ends within that is answered; the rest is given up and
  keeps its place in the line. Not tried: what clearly reads more (known from
  the index in memory), anything for a while after tries that came to nothing
  (they may take 1 % of one CPU's time, more
  only if each computes for more than 20 ms: no such pause is longer than 2 s), what must not run twice or can take
  long for few rows (`nadb-sql/src/query/light.rs` has the list), subqueries,
  `UNION`, views, tables with row policies for the one who asks, and in a transaction what follows
  a write of its own or reads as `SERIALIZABLE`.
- Under an address-space limit (`ulimit -v`) a node starts fewer threads,
  takes fewer MySQL connections and gives the allocator fewer arenas, so that
  they fit: under 3 GiB, 12 reads at once and 15 connections. It used to
  refuse reads, change leader or stop. With twelve scans running under that
  limit, inserts took 3 ms (95th percentile). Before a thread is started for
  a client, its stack and an eighth of the space must be free; otherwise the
  request is answered `busy` and nothing is done. Under 1 GiB and one CPU, 40
  joins at once gave 29 right answers and 11 `busy`; without the check both
  data nodes stopped.

## 5. Joining and membership

- Membership changes go through the log (joint consensus or one-at-a-time
  changes; to be decided with simulator coverage before code).
- `nadb join <address> --token <t>`: the token is single-use, short-lived
  and names the role; the new node gets a certificate, then a snapshot,
  then follows the log as a non-voter until it has caught up, then becomes
  a voter. A half-synced node never counts toward a majority.
- Removing a node revokes its certificate (the authority keeps a revoked list).

## 6. Cloud

Three availability zones: one data node per zone, mutual TLS between them.
Nothing is trusted for being on the same network. A two-region setup uses
doc 03 placement (each database lives in one group; another region holds a
vault or witness, not a readable copy, where compliance needs that).

## 7. Order of work

1. Leader preference (`avoid`): small, core + simulator.
2. (The cluster key, TLS and logins are built: doc 06 §6.) `nadb init` / certificates that name a node.
3. ~~Log compaction and snapshot transfer~~ (built, doc 07).
4. Vault role: encryption on the Peacekeeper, commit-rule changes,
   simulator scenarios (lose both local nodes; restore from the vault).
5. Membership changes and `nadb join`.

## A node that says nothing

A data node passes the statements of its clients on to the Peacekeeper, which
holds their open transactions, row locks and named locks. If the node dies, its
connections close and all of it is given back at once. If it is cut off, or its
process stands still, nothing closes. So the Peacekeeper closes the links of a
node it has not heard of for 5 s (nodes talk many times a second, also when idle).
The transactions are rolled back, and their clients get 1053 or a lost
connection when the node is back. This needs a cluster key: without one a caller
does not prove which node it is, and only TCP's own limits help (25 s for an idle
connection, 60 s for one with an answer under way).

If only one direction is cut, the Peacekeeper hears nothing and the node's clients
can still work: their links are closed once, the new ones they make are left alone.
Such a link is given up when the other machine acknowledges nothing on it for 5 s,
asked every second, so that a cut that becomes a full one keeps no rows locked either.
(A node cut off in one direction whose process then stands still is not noticed:
its kernel goes on answering.)

A link for replication that acknowledges nothing for 2 s is made anew. TCP by
itself would wait ever longer between its attempts, also after the network is back.

Test: `node scripts/silent-node-test.js BINARY`.
