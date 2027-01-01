# 02 — The write path: buffer, Peacekeeper, durability levels

Status: built, the read lease too (doc 16), except reads from followers, voter priority and membership changes. Status of the work: `ROADMAP.md`. Agreed with the owner: the buffer design plus corrections 1–6 (conversation 2026-12-26).

## 1. Shape

- A cluster (we call it a **group**) has one **Peacekeeper** (the leader), which puts every write in order.
- Every write becomes an entry in the **buffer**: an ordered, append-only list. Each entry has a position, the term of the Peacekeeper that wrote it, a checksum, and the **row changes** the write produced (never the SQL text: `NOW()`, `UUID()` and AUTO_INCREMENT are evaluated once, by the Peacekeeper).
- The Peacekeeper streams the buffer to every other node. Each node holds it in memory, writes it to its own disk in the background (that disk copy is the write-ahead log), and applies it to its storage engine.
- Every node reports three positions: **received** (in memory), **flushed** (on disk) and **applied** (in the engine). The Peacekeeper always knows how far every node has got.

The disk thread handles requests in order. An append and the flush immediately
after it travel in one request. An intervening truncate or any other operation
keeps its place. The thread reports the original flush number only after the
append and sync both succeed. A disk error stops the node. The Peacekeeper
still counts flushed positions separately from received positions.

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
- **Degraded mode.** In a group with two data nodes and a witness, one data node can be down or behind while the other and the witness form a majority. The witness stores no rows. Both `default` and `instant` can confirm a write with just **one data copy**. The data node flushes it to disk before confirming it. A power cut leaves that copy on disk. Erasing that disk before the other data node catches up loses the write, even at `instant`. Nothing is blocked and the SQL client is not told, but the operator is: once the second copy has been missing for 5 s, the Peacekeeper's log and `nadb status` say since when there is only one copy, which node is away (or that the leading node's own disk hangs) and what to do, and the metric `nadb_one_copy` is 1. That ends when the other data node has everything on disk and has kept up for 5 s, not when it is merely back. After a change of Peacekeeper the new one finds this out for itself; if it cannot know when it began, it says "or earlier". `nadb_writes_confirmed_one_copy_total` counts the writes. (`crates/nadb/src/copies.rs`)
- For SQL the level is the server's: `nadb serve --durability instant`, the same on every node. (Not built: `SET nadb_durability` for one connection or statement.)

## 3. Peacekeeper election (correction 4)

- Only a majority of voters can elect a Peacekeeper. Each election increases the **term**.
- Every entry and every message carries the term, so a node refuses anything from an older term. An old Peacekeeper cut off by a network split can still *accept* writes into its buffer, but it can never get them acknowledged by a majority, so no client is ever told "success" for them, and they are thrown away when it rejoins.
- **Lease** (built, doc 16). The Peacekeeper holds a time-limited lease, renewed by the answers of a majority. Once it could have expired, a read waits for a round to a majority. Leases use a clock that goes on in a suspend, plus a margin for clock drift (tested in T1 and T3).
- (Not built.) Voters can have a **priority**, so the Peacekeeper role prefers nodes close to the writers. This is placement, not regions: the operator sets it.

### Handing over the lead

On `nadb hand-over` the Peacekeeper drains its proposals and waits for
the whole log to be flushed locally, on a majority and on a successor.
It then gives up its lease and asks that data node to stand at once.
SIGTERM spends no time on these checks. It can invite a successor if
the log is already drained and flushed, otherwise it uses the ordinary
release. The ordinary voting and confirmation rules still apply.
See [the steps, fallback and measurements](16-read-lease.md#handing-over-the-lead).

### A statement that changes very many rows

An `UPDATE` or `DELETE` looks for its rows on a thread. In a transaction
the main loop then had to take note of every key: the locks it wants, the
writes of the transaction, and what COMMIT must check again. From 2,048
keys on, threads do that too:

1. The thread that found the rows also lists the locks they need.
2. The loop compares them with those of the open transactions. Ranges of
   other tables are passed in one step. If it may go on, the locks count
   from then on, kept as one part of their own.
3. A second thread adds the writes and the reads to the transaction. Its
   connection waits for that, and others do not. What stays in the list of
   open transactions meanwhile holds the locks and the memory budget.
4. COMMIT compares what was read and encodes the log entry on a thread.
   Counters that others raised meanwhile are put into the entry when it is
   proposed.

Memory of that size is given back on a thread as well. `scripts/bulk-loop-test.js`
measures the main loop's share of the CPU, and checks locks, undoing,
duplicates, foreign keys, triggers, counters and what a second session
sees. What still runs on the loop is in the
[known faults](known-faults.md#open-the-cluster).

### The first SQL statement after an election

After an election the first call to `renew` could load the whole catalog
on the main loop. Even the scan for table definitions could wait for
unrelated rows. `Store::scan` seeks into table files before checking
the end of the range. With two data nodes, a witness and a restarted
follower in a 14 MB sample of the upgrade rehearsal, two cold blocks
at 220 ms each held up the loop for 440 ms. With the change and the
same simulated delay, the loop read zero blocks from the election to
the first confirmed insert in all three runs. From killing the old
Peacekeeper to that confirmation the median went from 2.642 s to
2.048 s. Election time varies. The regression test counts blocks on
each thread.

A follower that has caught up prepares its catalog on a dedicated thread.
At most one such job per node reads table definitions, views, triggers,
accounts and rule marks from a frozen view at the applied index. The
main loop can still handle votes, heartbeats and log entries. A long
SELECT cannot keep the job waiting in either query queue. This also
matters after DDL or GRANT, when SQL needs the new catalog.

If a job fails or panics, or the thread cannot start, a follower stops
preparing ahead. When SQL needs the catalog, the main loop falls back
to the original synchronous read at its current applied index and term.
This can delay the loop on a cold disk. A failure of that read has the
same consequences as before.

Only the loop can use the result. It checks the catalog generation it
gave the job. Applying a change to the schema, accounts or marks, or
applying the first entry of a different term, changes that generation.
So does installing a snapshot or rolling back. The loop discards a
result from an older generation and asks again. Ordinary row changes
can go on while the job runs because the catalog does not supply the
rows of a statement.

The new Peacekeeper still waits for the log it inherited to be applied.
The catalog must include the latest grants and the marks must have been
checked against the term of the last entry applied. Until then SQL waits.
A proposed catalog change still holds up statements that depend on it.
The new term's mark reads the previous marks on a write thread, alone
among writes. It goes through the normal log. A read still takes its
own view and needs the proof in [doc 16](16-read-lease.md). A write
still needs the confirmations in section 2.

## 4. Reads (correction 6)

- A read on the Peacekeeper sees everything confirmed: the engine plus any confirmed buffer entries not yet applied.
- (Not built: today every read goes to the Peacekeeper.) A read on another node can ask for **fresh** (forwarded to the Peacekeeper, or a read-index check), **at-least-position** (wait until this node has applied the position the session last wrote; read-your-writes), or **bounded-stale** (local, at most N ms behind).
- A node that executes statements itself must have applied every CREATE, ALTER, DROP and RENAME that was confirmed anywhere, not only those made through its own port. (Statements run on the Peacekeeper today; where a node uses its own copy of the tables, to type the parameters of a prepared statement, it asks for the index first: `10-mysql-protocol.md`, "Parameters".)
- **What was read can be taken back as little, or as much, as what was written.** At `default` a read sees what a majority has in memory. If the power of all nodes goes at once, the last of it can be gone, and it may have been read, confirmed or not. At `instant` that must not happen, but today a plain `SELECT` can see a row a moment before a majority has it on disk, and before its writer is told; writes and `SELECT ... FOR UPDATE` wait. (MySQL does the same without its binary log.) `docs/ROADMAP.md`, R10.
- (Not built, as reads on other nodes.) Each commit returns its position to the session, so read-your-writes works across nodes with no extra setup.

## 5. Recovery

- A node that starts makes durable what it finds before it speaks for it: after a killed process the end of the log may be in the kernel's memory only.
- A cut of the log is synced before anything is written in its place. Sectors reach the disk in any order, and an old entry behind a new one of the same length would read as part of the log.
- A node that restarts replays its flushed log, then asks the Peacekeeper for everything after its last flushed position.
- If the Peacekeeper has compacted that part of the log, it sends a snapshot. Snapshots are made of immutable segment files, so only the segments the node lacks are sent (L5: no full copy).
- A data node that crashed may have confirmed writes it held only in memory. It does not vote until it has caught up with a Peacekeeper that answered it since the restart (an older message does not know what was confirmed later), or f+1 healthy nodes have told it how far they are, or a majority crashed at the same time (then those go on with the logs on their disks; see "When a majority has crashed" below). With one data node gone for good, a crash of the other one therefore waits for the first: only that one may know the last writes. When a majority had crashed, the nodes that go on so say it in the log and in `nadb status`, with the time: writes confirmed at `default` or `fast` in the last moment before may be missing. Every node keeps it in the file `went-on` in its directory, over restarts too, also one that came later and has it from the others, until somebody says that it was seen: `nadb status --seen`. A node that is down then hears of that when it is back.
- One vote it gives earlier: to the node that led the term just before and has run since. See "The vote of a node that recovers" below.
- A witness votes at once. It counts for a write only when the write is on its disk, so a restart takes nothing back.
- A node that is stopped (SIGTERM, Ctrl-C) makes its log durable, leaves a mark and, at its next start, votes at once. The mark counts once, for exactly that log. Never put an older copy of a data directory back in the place of a running node's: it would vote without knowing what it had confirmed since. Copy the old directory first. Then start it empty, or restore a backup.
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
- **What to do with a refused node.** When all other nodes are up, copy the old directory first. Then move it aside and start the node with an empty one (without `--new-cluster`). It gets a copy. While another data node is down, bring that one back first.
- **`nadb log`** helps to decide. `nadb log --dir DIR` says what is in a stopped node's log and whether it is whole. `nadb log compare` asks every member how far its log goes and which have rows; a witness only knows that entries exist, and a node that does not answer is "unknown". When it is certain that nobody has some entries any more, a person can give them up: `nadb log cut --dir DIR --drop FROM..TO`, on the stopped node that waits for them (often the witness). The range has to be typed in and has to be exactly what goes; the old files stay beside the new ones. Nothing in nadb does that by itself.
- **One killed node and one that was stopped cleanly wait for the third.** The killed one may have forgotten what it had confirmed from memory, and the other one was not there. If the third is gone for good, a person decides: killing the one that was stopped cleanly and starting it again lets the two go on with what is on their disks.
- `scripts/restart-test.py` plays these cases with real processes, the simulator with every order and loss of messages.
- A node whose log has entries from a dead term that never committed truncates them back to the point where its log agrees with the Peacekeeper's.

### The vote of a node that recovers

One node is down, another one loses its files, and the Peacekeeper loses its majority. When both are back, three rules wait for each other: the empty node needs a Peacekeeper to copy from, the Peacekeeper of before needs a vote, and the node that crashed gives none before it has caught up with a Peacekeeper. Nothing is lost, and nothing goes on.

So a data node that recovers votes for one candidate: **C stands in term T+1, C led term T, and C has not started again since.** C says so in its request (`led` = T), the voter checks that it is the term just before. In that one term C asks again if an answer gets lost. After that term, or for any other candidate, all is as before.

Why C has every write that was confirmed (at `instant` and `default` alike):

- What was confirmed in terms before T was in C's log when it was elected in T, as for every Peacekeeper. What was confirmed in T, C confirmed itself. It has cut nothing off since: only a Peacekeeper of a later term makes a node do that, and then C would be in that later term. It did not start again, so it has forgotten nothing. `led` is in memory only for that reason.
- What was confirmed in a term after T, C would not know of. So nobody may have led one. **If C wins T+1, nobody did:** that other one had the votes of a majority, and C has those of one, so some node X is in both. If the other one led T+1, X voted twice in one term. If it led a later term, X was in that term already and does not vote in T+1. Both rest on X remembering, and it does:
  - X's vote and term are on its disk before the answer leaves it (`SaveHardState` is carried out, synced, before any later output). That holds for an Append of a later term just the same: a node that helped to confirm something in that term has the term on its disk.
  - If X lost its files, it has no vote until it got a copy, and then it counts as having voted in every term up to the highest it was told of. With three members that is the term of the Peacekeeper it copied from; with more it has asked all others, the other leader among them.

What could go wrong, one by one:

- **The empty node led a later term with the vote of the one that recovers, confirmed something, and then lost its disk.** The voter's own vote file says so: it is in that term, or voted for another in T+1, and refuses C. The group waits, and must.
- **Such a later Peacekeeper confirmed at `default`, from the memory of two.** The other of the two is the voter. It lost the write in its crash, not the term it was in.
- **A read lease that still runs.** The promise is asked before any of the vote rules, and a start waits out the longest promise given before it. A lease of an earlier term ended before C was elected in T.
- **C was cut off and its term has moved on.** Then T is not the term just before the one it stands in, and the vote is refused.
- **Four and five members.** The argument counts majorities, not nodes. The rule changes only whose vote counts, not how many are needed.
- **A witness.** It votes while it recovers anyway (it counts only for what is on its disk), and it cannot lead, so it is never C.

Not covered, on purpose: C crashed too, or was stopped; C only followed in T; C's one try in T+1 ended with a later term somewhere. There a person decides.

An older version refuses a request with a field it does not know. So the field is sent only to a node that said in its probe that it reads it, and only while that link lasts. With an older node on either side all is as before.

### When a majority has crashed

After a power cut nobody is up who knows more than the disks, so the nodes that are back go on with those once they are a majority and have heard from each other that they all crashed. What was confirmed at `default` from memory alone may be missing then.

But a third node may be up, have such a write, and only not be heard: its answers got lost, or its link is down. So the nodes that crashed do two things before they go on (until 29 December 2026 they did neither, and the simulator's seed 1220 with `--copies --cut finish` lost a confirmed write by it):

- **What a node that did not crash said is kept**, not only for the round of questions it answered. It is the bar for their votes: a node whose log ends before it does not stand, and votes for no log shorter than it. If that node crashes later and says so, the bar goes.
- **A node that has said nothing yet is asked for 10 s** (`ask_silent`), once every election timeout. Only rounds count in which the majority heard each other, so a network that is down for all does not use the time up. If all have answered, nobody waits.

Why 10 s: a node that is up answers at the first question, and its link is made again within a second of the network's return, so this covers lost messages, a frozen process and a short cut. It does not cover a longer one: then the two go on without what only the third one has. No bound can cover that, and without one a site with one broken node would not come back from a power cut before a person says so.

What it costs: after a power cut with one node gone for good (or a crash of both others while it is down) the first write comes 10 s later than before. If all nodes come back, nothing. And if a healthy node with a longer log answered and was lost for good after that, the others wait for a person; before, they went on without its last writes.

Together with the vote above: that one adds no new way to lose a write, since its Peacekeeper has all that was confirmed up to its own election and after it. Going on after the 10 s can lose `default` writes that were on the silent node, or in the memory of those that crashed; `instant` ones not, as long as at most f disks are lost (one of three): one of the majority has it on disk, and the longest log leads.

### When a person gives a node up: `nadb go-on`

Some states wait for a node that never comes back with its files. Example with three data nodes: one crashed and is back, one is healthy but did not lead before the crash, one has lost its files. The healthy one lacks nothing it could know of, but that cannot be shown, so nobody leads. Only a person knows that the files are gone.

- **`nadb go-on` alone only looks.** It shows what every node says of its log and what can be lost. If the missing nodes still have their files, start them with those files. That saves the most. Recent `default` writes can still be missing if the nodes that held them crashed before flushing them. A `fast` write can be lost if the Peacekeeper alone crashed. A majority flushed each `instant` write before confirming it. When a person can help, the last part shows the command to go on, with a code.
- **The code is made from this state:** the members, the nodes that answer, and for each its start (a number made up anew each time), term, last entry and whether it crashed. Every node that answers checks its own part, and that it hears none of the nodes to be given up and had no Peacekeeper for 3 s. If one says no, nothing is done. So a code from yesterday, or one in a script, does nothing.
- **What a node then does** (`Input::GoOn`): one that recovers stops waiting and votes, with the best log among the nodes that answer as its bar. Nobody with a shorter log can lead. This is in memory; if the node crashes again before anybody leads, it waits again.
- **It needs a majority that answers with files.** With fewer it says so and does nothing: the others have forgotten their votes too, and could elect an empty node.
- **It does not give up what a witness knows of.** If a witness has a later entry than every data node that answers, that entry was confirmed or may have been, and only a silent node can have its rows. For that there is `nadb log cut`.
- **What giving up a node means.** Any `default` or `fast` writes that survive only on the nodes given up are lost. Make sure those nodes are stopped. A slow or disconnected node may still hold the only copy.
- **Before starting with an empty directory**, copy the old directory first if it still exists. With five nodes and two empty directories, the three survivors can go on, but neither empty node can rebuild until it hears from all the others.
- **Every node says so in `nadb status`** until somebody has seen it (`nadb status --seen`), as after a crash of a majority.

## 6. Still to design

- Membership changes (adding and removing nodes with joint consensus or one-at-a-time)
- More batching and pipelining (back-pressure is built)
- The TLA+ spec of all of the above (T7)
