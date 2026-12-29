# 02 — The write path: buffer, Peacekeeper, durability levels

Status: built, except leases, reads from followers, voter priority and membership changes. Status of the work: `ROADMAP.md`. Agreed with the owner: the buffer design plus corrections 1–6 (conversation 2026-12-26).

## 1. Shape

- A cluster (we call it a **group**) has one **Peacekeeper** (the leader), which puts every write in order.
- Every write becomes an entry in the **buffer**: an ordered, append-only list. Each entry has a position, the term of the Peacekeeper that wrote it, a checksum, and the **row changes** the write produced (never the SQL text: `NOW()`, `UUID()` and AUTO_INCREMENT are evaluated once, by the Peacekeeper).
- The Peacekeeper streams the buffer to every other node. Each node holds it in memory, writes it to its own disk in the background (that disk copy is the write-ahead log), and applies it to its storage engine.
- Every node reports three positions: **received** (in memory), **flushed** (on disk) and **applied** (in the engine). The Peacekeeper always knows how far every node has got.

## 2. Durability levels (chosen per write)

| Level | The client is told "success" when | Survives | Rough cost on a LAN |
|---|---|---|---|
| `fast` | The Peacekeeper has it in memory | Nothing. If the Peacekeeper dies, the write may be gone | ~0.05 ms |
| **default** | A majority of voters have **received** it (in memory) | Any one node dying | ~0.3 ms (one round trip) |
| `--instant` | A majority of voters have **flushed** it to disk | A power cut across the whole site | ~1–5 ms (round trip + one shared fsync) |

Rules:

- **The order never changes.** `--instant` skips the *wait*, not the queue: it waits until everything up to and including its position is flushed on a majority. One fsync covers every entry queued behind it (group commit), so this stays cheap under load.
- **No silent downgrade.** If a majority cannot be reached, default and `--instant` writes stall and then fail with a clear error. They never quietly become `fast` (flaw L1 in doc 01).
- **Degraded mode.** When an ack counts on a node that holds no data (a witness, doc 03), only one data node really holds the write. In that state the default level is automatically raised to `flushed` on the remaining data node, so a confirmed write is never in only one machine's memory. Every write reports which state it committed in.
- For SQL the level is the server's: `nadb serve --durability instant`, the same on every node. (Not built: `SET nadb_durability` for one connection or statement.)

## 3. Peacekeeper election (correction 4)

- Only a majority of voters can elect a Peacekeeper. Each election increases the **term**.
- Every entry and every message carries the term, so a node refuses anything from an older term. An old Peacekeeper cut off by a network split can still *accept* writes into its buffer, but it can never get them acknowledged by a majority, so no client is ever told "success" for them, and they are thrown away when it rejoins.
- **Lease.** The Peacekeeper holds a time-limited lease, renewed by majority heartbeats. It stops serving fresh reads the moment the lease could have expired. Leases use monotonic clocks plus a margin for clock drift (tested in T1 and T3).
- Voters can have a **priority**, so the Peacekeeper role prefers nodes close to the writers. This is placement, not regions: the operator sets it.

## 4. Reads (correction 6)

- A read on the Peacekeeper sees everything confirmed: the engine plus any confirmed buffer entries not yet applied.
- A read on another node can ask for **fresh** (forwarded to the Peacekeeper, or a read-index check), **at-least-position** (wait until this node has applied the position the session last wrote; read-your-writes), or **bounded-stale** (local, at most N ms behind).
- Each commit returns its position to the session, so read-your-writes works across nodes with no extra setup.

## 5. Recovery

- A node that starts makes durable what it finds before it speaks for it: after a killed process the end of the log may be in the kernel's memory only.
- A cut of the log is synced before anything is written in its place. Sectors reach the disk in any order, and an old entry behind a new one of the same length would read as part of the log.
- A node that restarts replays its flushed log, then asks the Peacekeeper for everything after its last flushed position.
- If the Peacekeeper has compacted that part of the log, it sends a snapshot. Snapshots are made of immutable segment files, so only the segments the node lacks are sent (L5: no full copy).
- A data node that crashed may have confirmed writes it held only in memory. It does not vote until it has caught up with a Peacekeeper, or f+1 healthy nodes have told it how far they are, or a majority restarted at the same time (then the logs on disk are all there is). With one data node gone for good, a crash of the other one therefore waits for the first: only that one may know the last writes.
- A witness votes at once. It counts for a write only when the write is on its disk, so a restart takes nothing back.
- A node that is stopped (SIGTERM, Ctrl-C) makes its log durable, leaves a mark and, at its next start, votes at once. The mark counts once, for exactly that log. Never put an older copy of a data directory back in the place of a running node's: it would vote without knowing what it had confirmed since. Start it empty, or restore a backup.
- **With two data nodes and a witness a damaged disk can cost confirmed rows.** A write may be confirmed by the Peacekeeper's flushed copy and the witness, and the witness keeps no row data. If the disk with that one copy is damaged before the other data node has the write, no node can give it back. Three data nodes do not have this gap.
- **A node whose log is damaged does not start**, and changes nothing. A write that was cut short by a crash is no damage; it can only be above what the log was last synced to. Every record therefore says how far the log was synced when it was written, and the file `flushed` says it for the last ones. That file is written after each sync of the log, before anybody is told of it, and is itself synced only once no writes have come for 100 ms: writes wait for no second sync. Before synced entries are cut off the log (another Peacekeeper's take their place) it is lowered and synced first.
- **What this covers, and what not.** After a clean stop or a killed process: any damage to what was synced. After a power cut: all but the last batch, for which the file may be one step behind. Not seen is a power cut AND a disk that loses or damages what it had confirmed as synced, in that last batch, also when the log then simply ends one record earlier. Such a node may vote after a restart of the whole site without knowing what it had confirmed. Closing that would mean that after every site-wide power cut all nodes have to be back before the cluster goes on, not a majority; we do not pay that. `scripts/damage-test.py` plays all of this, the last as `known-miss`.
- **A damaged vote file, log base or half-swapped store copy** is refused as a damaged log is: nothing is changed, the node does not start. The first two have two slots, both valid from the start; a power cut leaves the old slot or the new one, so one that cannot be read is damage.
- `scripts/restart-test.py` plays these cases with real processes, the simulator with every order and loss of messages.
- A node whose log has entries from a dead term that never committed truncates them back to the point where its log agrees with the Peacekeeper's.

## 6. Still to design

- Membership changes (adding and removing nodes with joint consensus or one-at-a-time)
- More batching and pipelining (back-pressure is built)
- The TLA+ spec of all of the above (T7)
