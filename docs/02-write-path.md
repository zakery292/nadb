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
- **Two crashes can precede the confirmation.** In a group of three, one node can be down when a second receives the write in memory and sends its reply. If the second crashes before flushing it, the reply can still reach the Peacekeeper. The client can then hear success with only one copy left. If the two restart and elect a Peacekeeper without that copy, the write can be lost. This exceeds the one-failure guarantee of `default`. Use `instant` to wait for a majority on disk.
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
- A node that executes statements itself must have applied every CREATE, ALTER, DROP and RENAME that was confirmed anywhere, not only those made through its own port. (Statements run on the Peacekeeper today; where a node uses its own copy of the tables, to type the parameters of a prepared statement, it asks for the index first: `10-mysql-protocol.md`, "Parameters".)
- **What was read can be taken back as little, or as much, as what was written.** At `default` a read sees what a majority has in memory. If the power of all nodes goes at once, the last of it can be gone, and it may have been read, confirmed or not. At `instant` that must not happen, but today a plain `SELECT` can see a row a moment before a majority has it on disk, and before its writer is told; writes and `SELECT ... FOR UPDATE` wait. (MySQL does the same without its binary log.) `docs/ROADMAP.md`, R10.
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
- **A directory is whole, or empty, or its node does not start.** With some of its files gone a node could start as if it had never confirmed what was in them. So at the first start it makes all of them, also those that say nothing yet: `node` (which node it is), `hardstate` (its vote), `logbase`, `flushed`, `wal/` with a file from the first entry it needs on, and `store/` with its MANIFEST. If any of these is missing later, or a table the MANIFEST names, the node says which, changes nothing and does not start, with `--new-cluster` too. A directory with none of them is empty. The certificate and its key are no data: the node makes new ones. A directory from a version before this rule has no `node`, `flushed` or `logbase`; its vote file tells it from one that lost them, and its first start adds them. What cannot be seen there: that the last file of such an older log is gone. `scripts/parts-test.py` takes every part away, from one node, two and all.
- **A start looks first and writes after.** All of the above is decided with a view of the directory that can only read (`Still`, in nadb-store), so a refused start leaves every byte as it was. Only then is anything cut, renamed or removed. A store goes only after the one that replaces it was read in full and goes with the log. A node that was stopped in the middle of taking over a copy finishes that if the copy is whole, goes back to the store before it if the log still continues that one, and is refused otherwise, with both kept. Tables that the MANIFEST does not name are what a crash leaves between the two writes; they are put in `store/unnamed` until the next checkpoint is on the disk.
- **One file from an older copy of the directory** is seen as such: `flushed` counts how often `hardstate` was written, `logbase` holds the store's file number, every log record the term of the one before it and how often the log was cut. An older one either makes no difference (`flushed` may lag) or the node does not start. What is not seen:
  - A vote file put back that lacks only the last votes, if the power went within 100 ms of them. The vote itself is synced before the answer is sent, always; no power cut takes it back. `flushed` only notes how often the vote file was written, and is synced with the next write of the log or after 100 ms of quiet. In between nothing could tell that somebody (or a disk that says "synced" and lies) put an older `hardstate` in its place. That node could then vote twice in one term.
  - A whole directory put back, from a backup or a snapshot of the machine: its files go together. The node has then forgotten votes and entries it confirmed.
- **A node whose directory is empty** cannot know whether it is new or has lost what it confirmed and whom it voted for. It does neither until it has a copy, and is not on the peer port. The copy comes from the Peacekeeper, which first resets all it knew of that node and logs an entry. Once a majority WITHOUT the node has that entry on disk, a state from there on holds all that the node can have helped to confirm. A file `incomplete` stays in the directory until every new file is synced; a start that finds it begins again, unless the vote file says that all is there already. If the others cannot give a copy, the node waits and says why.
- **Its vote counts as spent in every term up to the highest it was told of**, so its first vote is in a later one. No new election is needed for that. A candidate had its term on disk before it asked for the vote that is now forgotten. With three members, the entry above was confirmed by the one member that is neither the Peacekeeper nor the empty node, after the files were lost, and a node does not confirm entries of a term below its own: so no candidate was in a later term than the Peacekeeper's. With more than three, a member that did not confirm the entry may have been. There the node must have heard from ALL other members since this start; while one is missing it stays without a vote. Time plays no part in this.
- **Only a person knows that a cluster is new**, and says so with `--new-cluster` at the first start of each node. If another node answers that it has a log, the flag is ignored. If none answers, it is believed: used on a node that lost its data while the others are down, it can lose confirmed writes.
- **A damaged vote file, log base or half-swapped store copy** is refused as a damaged log is: nothing is changed, the node does not start. The first two have two slots, both valid from the start; a power cut leaves the old slot or the new one, so one that cannot be read is damage.
- **What to do with a refused node.** While all other nodes are up: move its directory away, and start it with an empty one (without `--new-cluster`). It gets a copy. While another data node is down, bring that one back first.
- **`nadb log`** helps to decide. `nadb log --dir DIR` says what is in a stopped node's log and whether it is whole. `nadb log compare` asks every member how far its log goes and which have rows; a witness only knows that entries exist, and a node that does not answer is "unknown". When it is certain that nobody has some entries any more, a person can give them up: `nadb log cut --dir DIR --drop FROM..TO`, on the stopped node that waits for them (often the witness). The range has to be typed in and has to be exactly what goes; the old files stay beside the new ones. Nothing in nadb does that by itself.
- **One killed node and one that was stopped cleanly wait for the third.** The killed one may have forgotten what it had confirmed from memory, and the other one was not there. If the third is gone for good, a person decides: killing the one that was stopped cleanly and starting it again lets the two go on with what is on their disks.
- `scripts/restart-test.py` plays these cases with real processes, the simulator with every order and loss of messages.
- A node whose log has entries from a dead term that never committed truncates them back to the point where its log agrees with the Peacekeeper's.

## 6. Still to design

- Membership changes (adding and removing nodes with joint consensus or one-at-a-time)
- More batching and pipelining (back-pressure is built)
- The TLA+ spec of all of the above (T7)
