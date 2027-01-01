# 16. Read lease: answers only from a Peacekeeper that still leads

A Peacekeeper that is frozen, paused or cut off still thinks it leads. While
it is away the others elect a new one, which confirms new writes. When the old
one runs again, it must not answer from its old state. This page says what
nadb promises about that, how, under which assumptions, and what it does not
cover. The letters (a) to (h) are the ones the code cites.

The problem, as it was found: a read sent to a frozen Peacekeeper waited in
its socket and was answered after SIGCONT from the old state, although the next
Peacekeeper had already confirmed a newer write (`scripts/stale-read-test.js`
on an older version). Reads then needed only `role == Leader`.

## 16.1 What is promised

Every answer that leaves a Peacekeeper:

- has a committed log entry of its own (a write), or
- leaves with proof that this node still led after the answer was worked out
  (a lease that holds when it leaves, or a round to a majority begun after),
  or
- describes no data (an error such as a parse error, busy or a lock wait
  timeout).

Without such proof, a client gets an error, never the old value: after the
limit the statement has (16.6), or `not_leader` when the node steps down, and
the port then asks the new Peacekeeper.

## 16.2 The promise (each voter)

- A voter that took an Append or Snapshot of term T from P at its time r
  promises: no pre-vote and no real vote for anyone else, and no higher term
  taken from a RequestVote, until r + promise. The promise is its own election
  timeout. Its clock is CLOCK_BOOTTIME.
- A higher term heard from any other message is taken. The promise stays, as it
  goes by time alone, and an Append of the old term is refused and gets no echo.
- Why this is enough, for any number of voters: a lease rests on a majority
  that is promised (the Peacekeeper is one of them: it gives no vote while it
  leads), a new Peacekeeper needs the votes of a majority, and two majorities
  share a voter.
- (a) While the promise runs, a RequestVote is answered "no" in the voter's
  current term, and its term is not taken. Otherwise a pre-vote at t, an echo,
  then the real vote would break the lease. The same for a request of just the
  term the voter is in: it may have heard of that term since the promise.
- Its own vote is a vote too: a promised voter does not stand for election,
  whatever answers to an earlier pre-vote come in (`may_stand`, asked where
  the vote is given). Until 29 December 2026 it did.
- (b) After any start (clean or not), the witness included, a voter grants no
  vote or pre-vote, and takes no term from a RequestVote, until every promise
  it may have given before has run out. So a voter that promised 1000 ms and
  restarts with `--election-ms 100` still waits 1000 ms, before it stands for
  election itself as well. This goes by time only: hearing the Peacekeeper
  again does not end it, nor does a Release. `nadb status` shows such a node
  with `(votes in N s)`.
- On disk: the file `promise` in the data folder holds the longest promise
  that may still run (8 bytes and a checksum, replaced whole: written to a new
  file, synced, renamed, folder synced). It is written before the first
  answer that makes a larger promise. While the promise from before the start
  may still run, the file holds the larger of that and the present one; after
  it, every node writes its present promise on a tick.
- A node with data and no readable promise (the file lost or damaged, or
  written by a version before it) waits the longest promise allowed, 30 s. A
  new node with no data waits nothing.
- The vote file (`hardstate`) says the promise as well, and is written right
  after it. If the two differ, one of them is an older file (or the power went
  between the two writes): 30 s too.
- A node that lost its files and got a copy has forgotten its promise like its
  vote: it waits 30 s, and cannot lead before that either. `--new-cluster` is not believed while another node has a
  log ([docs/02](02-write-path.md), part 5).
- Clean stop: once its lease is given up, the Peacekeeper sends `Release`
  (term). A voter frees itself from its promise to that term on it, so a clean
  stop costs no wait. A Release of an older term than the voter's does nothing.

## 16.3 The lease (the Peacekeeper)

- An Append carries `sent`, the Peacekeeper's CLOCK_BOOTTIME when it was
  queued. A voter's answer echoes `sent` back unchanged, with its promise.
- (c) For each voter v other than itself: best_v = the largest
  (sent + promise_v × 50 %) over its answers in this term. The lease runs until
  the k-th largest best_v, k = majority − 1 (with two data nodes and a
  witness: the better of the other two).
- The 50 % is the margin for clocks that run at different rates.
- (f) No lease before an entry of its own term is committed and applied.
- (d) Given up first, before the event goes on: at a stop, a step-down, on
  becoming follower or candidate, and when the reader threads hear a higher
  term. Reads check the lease at their own time, so none starts under it
  after that.
- (e) A machine that is suspended: BOOTTIME goes on, so the lease is over
  at resume.

## 16.4 A read

1. Take the view (and catalog) first.
2. Then check: the clock is before the lease's end, and the term is the
   view's. Both are published by the loop. A frozen loop leaves the lease's
   end as it was, and the clock runs past it.
3. Inside the lease: answer from the view.
4. (h) Outside it, the read-index way: note the commit index C, start a round
   to all voters in this term, wait until a majority echoes a `sent` at or
   after the round's start and applied ≥ C, then read. Reads that wait share
   one round. No majority within max(10 × election timeout, 3 s): an error,
   never the old value.

**A short SELECT on its connection's own thread** (`own.rs`) takes the same
steps in the same order. The loop puts the view it has just read from on a
shelf, with its catalog and term. A connection takes it (1), then looks at the
published lease, its term and the highest term heard (2), and reads (3).
Without a lease it goes to the loop. The loop empties the shelf before it
applies an entry, before it confirms a write, at a rollback and when it stops
leading. So a view on the shelf is always the last applied state, with every
write in it that a client has been told of, and two reads one after the other
never go back in time. A view lies there for one second at most, so an idle node
keeps no old files.

Every door goes through the same check on the Peacekeeper: reads sent on by a
follower's MySQL port or client port, a follower's console, the direct point
read, SHOW and information_schema, reads in a transaction, locking reads. A
MySQL port answers itself only SELECTs that read no table and no named time
zone. The witness holds no data and sends everything on. `nadb sql --node N`
is the one local read by request, and says that it may be stale. The COUNT
and STATUS lines of the client port show counts, not rows, and are not
checked.

## 16.5 The answers

| Answer | Leaves with | Test |
|---|---|---|
| SELECT, SHOW, EXPLAIN, USE; text and prepared | the read proof after the view | stale-read-test.js |
| console and HTTP reads | the read proof; local answers are marked local | stale-read-test.js |
| SELECT ... FOR UPDATE / FOR SHARE, autocommit or in a transaction | the answer gate: proof after it was worked out | stale-answer-test.js |
| UPDATE / DELETE that match nothing | the answer gate | stale-answer-test.js |
| INSERT IGNORE that inserts nothing; a duplicate key and any other error worked out from rows | the answer gate | stale-answer-test.js |
| INSERT ... SELECT from an empty source | the answer gate | stale-answer-test.js |
| REPLACE, INSERT ... ON DUPLICATE KEY UPDATE | they write an entry: the committed entry | stale-answer-test.js |
| reads in a transaction | the read proof | stale-answer-test.js |
| writes in a transaction, a read-only COMMIT | the answer gate at each answer; a COMMIT with writes: its entry | stale-answer-test.js |
| a refusal at a write's admission from the catalog or the accounts (no such table, denied) | the answer gate | stale-answer-test.js |
| a prepare's parameter types | the read path; or 1205 within the statement's limit | stale-answer-test.js, no-majority-test.js |
| a write | its committed entry | all of them |
| login (the account read) | the read path | not separately |
| `nadb backup` | the Peacekeeper's commit index only with proof (`STATUS` says proven); else it waits, then refuses | stale-answer-test.js |
| GET_LOCK and its kin | only in a lock generation, under a lease (16.7) | lock-holder-test.js, stale-answer-test.js |
| busy, lock wait timeout, NOWAIT, deadlock, too large, parse errors, not_leader | no data in them | - |

Answers held for proof when the node stops leading are answered `not_leader`:
nothing of theirs was proposed, and the port asks the new Peacekeeper, which
gives the true answer.

## 16.6 With no majority

A statement on a MySQL port looks for a Peacekeeper for one limit in all,
max(10 × election timeout, 3 s): the search, the retries, the connect, the
account read, the catalog. The limit is counted from the statement's start
and starts again whenever a Peacekeeper answers. So the time a statement runs
on a Peacekeeper that answers (a long SELECT, an ALTER, a row lock, GET_LOCK
with a wait, SLEEP, a dump, an import, a slow disk) is not counted. Then
1205 when it did not run, 1053 when it may have. A node that has had no
Peacekeeper with a majority for 3 s answers a new login with 1053 at once, and
says why, as far as it knows: which node crashed and which one is missing.
The log and `nadb status` say the same.

## 16.7 Named locks

GET_LOCK and its kin are kept in the Peacekeeper's memory. They are given
and kept only in a lock generation, which exists only under a lease. The
generation ends when the lease ends without a new one, or the term changes:
all its locks go, and every connection that holds one is closed at once,
also an idle one. Such a connection is never moved to the new Peacekeeper.
Its next statement, of any kind, fails. A new Peacekeeper can be elected only
after the promises given to the old one have run out, which is after its
lease. So by the nodes' clocks an old holder and a new one do not overlap.

What stays, as with MySQL: a client that works outside the database while its
connection is gone is not stopped by this. Its work must check the
connection, or carry its own fencing value.

## 16.8 Old and new versions together

A node of a version before the lease neither sends nor reads the new fields:
it would drop the link at an unknown one. So:

1. A new voter marks each successful answer (a field old versions do not read
   on success).
2. A new Peacekeeper adds `sent` to Appends, and sends Release, only on a link
   where such a marked answer arrived after the link was made.
3. A new voter echoes only to an Append that carried `sent`.

A voter is proven old once it has answered an Append of this term on its
present link without the mark. It is proven new once marked. Otherwise it is
unknown: fail closed. With fewer than majority − 1 voters that are not proven
old, reads go on as before the lease. They are as safe as before, no more:
one log line per term says so. Only during a
rolling upgrade.

- A new Peacekeeper whose only reachable voters run an older version can
  prove no read: reads fail, and the error names the older node. So an upgrade
  goes witness first, then the data node that does not lead, the Peacekeeper
  last, never while a node is down (docs/13). `nadb install` refuses a restart
  out of that order.
- A new Peacekeeper with older voters refuses named locks. An older
  Peacekeeper gives them as before.

### Heartbeats during a large transfer

Between two nodes there is already a connection in each direction. Each
one normally has a single writer. A large Append can occupy that writer
and its reader for longer than an election timeout. For a peer that sets
bit 54 of the successful answer, the Peacekeeper can also send an ordinary
empty Append on the return direction of the other connection. The answer
travels as usual. No part of an incomplete frame goes to the core.

Both connection generations belong to each queued heartbeat. A replacement
clears the pair's permission. The sender needs a marked answer echoing a
time later than both opens, in the term it still leads. The writer checks
the pair and term again before sending. The reader checks both generations
across the read and the loop checks them at delivery. It accepts only a
fresh timestamp from the leader already followed in that term, after an
Append on the regular connection. Old peers use just the regular path.

The core constructs the extra Append at the time of a real round. It uses
the last index the follower reported matching and the leader's term at
that index, even when the next regular heartbeat already points beyond
the entry in flight. It skips a probing peer or a prefix already compacted
away. The following properties hold even when the messages trade places.

* An empty Append contains no entry that can conflict and cut the log.
  The receiver checks the prefix as usual. Commit and durability in this
  heartbeat are capped at that prefix. The receiver also limits them by
  its verified log. Its answer reports only verified receipt and the part
  of it actually flushed. A later reply can report more only if the
  ordinary replication path has verified it.
* Receiving the Append makes the ordinary voting promise. Saving that
  promise still precedes sending a successful reply. Only the actual
  echo can prove a round. The lease is still measured from the original
  send time and the leader must have committed and applied its own entry.
  An old echo cannot move the deadline forward from a newer one.
* A heartbeat does not move the send cursor or cancel a transfer timeout.
  If receipt through the large entry has not been confirmed in two
  seconds, the sender closes the data socket. Normal replication probes
  the prefix again and resends missing entries. A prefix reply alone
  cannot make the follower count as caught up.
  The two seconds run even while bytes still arrive, and the second try
  has neither this deadline nor the extra heartbeats. So the help ends
  where a link needs longer than that for one entry: with a 49 MB UPDATE
  and both followers at 12 MB/s the leader still changed (1053 for the
  client), at 40 MB/s it stayed in three of three runs. One slow follower
  alone does no harm.

The core lease tests cover overtaking both ways and loss of capability.
The simulator delays the regular link, loses a round on both links and
checks that a pending write waits for real data. The local test in
`scripts/heartbeat-transfer.js` pauses both copies of a large UPDATE and
kills the leader while the followers have only part of each frame. Run
`node scripts/heartbeat-transfer.js BIN PORT retry` to hold just one copy
and check that the sender reconnects, resends it and all three copies
of the table agree. The relays use three data nodes on local sockets
without a cluster key so they can check the actual frames.

## 16.9 Assumptions

- **Clock rates.** The two clocks (Peacekeeper and voter) may run at
  different rates up to a factor of 2. The 50 % margin covers that. A voter
  starts its timer at r ≥ sent, because it receives the Append after it was
  queued.
- **CLOCK_BOOTTIME goes on in a suspend.** A machine that sleeps comes back
  with its lease over. A VM that is paused, or moved live, with a clock that
  stands still while the others run, is NOT covered: a lease taken before the
  pause would seem to hold after it. This is the limit of every lease design.
  On such hosts, give the guest a clock that keeps running, or stop the node
  before a pause.
- **The disk keeps the promise file.** A synced write survives a crash or a
  power cut. A missing, damaged or older promise file is covered: the node
  waits the longest promise, 30 s. A whole data folder put back from a copy is
  not covered, nor is a promise file put back together with the vote file of
  the same time: nothing in the folder shows it. Start such a node with an
  empty folder.
- **Membership is static,** from the cluster string. A change is a restart of
  every node, which (b) covers. The witness counts as a voter.

## 16.10 Not covered

- A paused or live-moved VM whose clock stands still (16.9).
- A whole data folder put back from a copy, or the promise and the vote file
  together (16.9).
- Reads while the versions are mixed: as safe as before the lease, no more
  (16.8).
- The COUNT and STATUS lines of the client port.
- A client working outside the database after its connection holding a lock
  is gone (16.7).
- The simulator does not model losing the promise file at the moment that
  matters. `scripts/promise-lost-test.js` checks that case.

## 16.11 How to repeat the tests

Each script starts its own three nodes (0 and 1 data, 2 the witness) on this
machine and removes them. Some need `compat/node_modules` (mysql2). PORT is
the first of the ports it uses. Each must fail on a version before the fix
before it is trusted on the fix. Where that was so, it is said in the commit
that added the test.

| Script | What it checks |
|---|---|
| `node scripts/stale-read-test.js BIN [PORT]` | reads on kept connections, text, prepared and an aggregate, after a freeze, a full cut, a cut in, a cut out (a proxy per direction) |
| `node scripts/stale-answer-test.js BIN [PORT] [CASE...]` | each row of 16.5: a statement queued on a frozen, cut-off Peacekeeper after the new one confirmed a change |
| `node scripts/promise-lost-test.js BIN [PORT]` | a witness that lost its promise file must not vote early |
| `node scripts/held-lock-test.js BIN [PORT [FREEZE_MS]]` | a transaction holding a row lock across a freeze |
| `node scripts/lock-holder-test.js BIN [PORT [OLD_BIN]]` | 16.7: the holder is closed (also idle, via the follower, in BEGIN), its UPDATE fails, the row is unchanged; with OLD_BIN, GET_LOCK is refused |
| `node scripts/no-majority-test.js BIN [PORT]` | 16.6: the time to the error with no majority |
| `node scripts/limit-cases-test.js BIN [PORT] [PART...]` | 16.6: long statements, a slow disk, Peacekeeper kills (each failed write compared with the table), run-twice-test while nodes are paused |
| `node scripts/mixed-version-test.js NEW OLD [PORT]` | 16.8: both directions of leadership while clients read and write |
| `node scripts/upgrade-order-test.js NEW OLD [PORT]` | 16.8: the upgrade order, each data node killed after each step |
| `cargo test -p nadb-core --test promise --test lease` | (a), (b), (c), (d) and the promise on disk |
| nadb-sim | a checker for stale reads, clocks ±20 %, freezes, partitions, restarts during the promise |
