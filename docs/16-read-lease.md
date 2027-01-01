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
- A higher term in an Append or Snapshot is taken. The promise stays
  until expiry or release. An Append of the old term is refused and gets
  no echo. Hand-over messages outside the current term are ignored.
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
  (term) if it cannot hand over. A voter frees itself from its promise to
  that term and a data node shortens its random wait for an election.
  A Release of an older term than the voter's does nothing.

### Handing over the lead

Run `nadb hand-over --config FILE` to move the lead without stopping
the node. With `NADB_CLUSTER` or `--cluster SPEC` the same command works
without a settings file. The command uses the cluster client port with
its usual access rules. A node logs the request and its outcome,
including refusals, with the client's address or the forwarding node.
For a stop it logs the signal and whether it invited a successor.

Keep the [order of upgrades](13-setup.md#4a-upgrading-nadb-upgrade).
All voters, including the witness, must have advertised bit 58 in this
term on their current links. A broken link clears that evidence. With
a 0.1.4 or 0.1.5 voter the command refuses and a stop uses the ordinary
release.

#### On request

1. While query workers or stream writers are busy, the Peacekeeper
   keeps accepting proposals. After five seconds without a quiet moment
   it refuses the command. A stream needs proof through its last batch.
2. Once quiet it holds new SQL and proposals while earlier work drains.
   This and the readiness check have 500 ms between them. The loop still
   handles heartbeats, disk replies and read rounds. It checks again for
   active readers. Even a `fast` write at the end must now be on the
   Peacekeeper's disk and a majority of disks. This changes no rule for
   confirming a write.
3. The Peacekeeper sends `CanLead` to other data nodes whose reported
   flush reaches its last index. Retries keep the same probe number so
   that a reply can take longer than one heartbeat. The first matching
   `Ready` wins. Only a follower of this sender in this term with exactly
   this last index verified and flushed can reply. Recovery, fetching a
   snapshot, a promise from before startup or a voting bar can prevent
   that. A frozen node cannot reply. Neither message frees a voter.
4. The Peacekeeper steps down and revokes published proofs, including
   those for streams and short reads, before sending `HandOver` to the
   voters. A voter releases only its promise to that sender in that
   term. A late heartbeat cannot bind it again. Promises from before
   startup stand.
5. The command allows another 500 ms to hear the chosen node lead in a
   higher term. The waiting requests have never been proposed. A MySQL
   port on a surviving node can forward them to the new leader. Nothing
   of uncertain outcome is retried.

What is known beforehand is refused before a write is held, at the command
and again when the reads are done: an `ALTER TABLE` is running, no other data
node has answered within four heartbeats, or all that did still copy the
state. After an attempt that held writes and then failed, the command is
refused for five seconds. A long statement that changes rows can still use up
the 500 ms.

A node that forwards a SELECT passes on every row that has come, also once
it has heard of the next leader: the old one proved each frame as it sent it.
It gives the read up when nothing more comes.

Before release a timeout lets the node resume work if it still leads.
It claims to be leading only under a current lease. **After release it
cannot resume its old term.** If the command could not confirm who won,
check `nadb status`. Open transactions and named locks do not move.

#### On SIGTERM

The Peacekeeper gives up its lease and clears published read proofs
immediately. It spends none of the command's time waiting for readers,
a flush, a probe or an election. Clients on this process must reconnect.
If the log is already drained and flushed locally and on a majority, it
can send one data node `HandOver` in place of `Release`. That node must
have reported the last index flushed, with an answer in the last two
heartbeat intervals. With several possible successors the observed round
trip must also be at most half a heartbeat, to reduce competing elections.
Everyone else gets the ordinary release and starts the usual short
election timer. Without a suitable target all get that release. When
sending an invitation the node can answer votes and redirects in the
usual 50 ms allowed for sending before the clean stop.

In either case the invited node checks its eligibility on receipt.
Only then does it start a pre-vote immediately. An idle connection to a
restarted voter may lose the first frame. The invited candidate repeats
missing requests after a quarter heartbeat and then once per heartbeat,
within that campaign only. This neither adds votes nor extends the
election timer. It still needs the usual majority, its own vote saved on
disk before asking others, and the first entry committed and applied in
its own term before it can use a read lease. Normal elections take over
on failure.

#### The original local trial at `11f52cca`, before the stop changed

We kept 50 MySQL connections on the witness, forwarding to one of two
data nodes. Each connection aimed for one insert followed by a read of
that key every 125 ms, about 400 writes and 400 reads a second in all.
We used release builds, the default timeouts and durability, and a shared
limit of 1.5 CPUs and 3 GiB for the three nodes and the driver together.
After SIGTERM the stopped node restarted immediately. Gaps are the longest
intervals between successful replies throughout a run, including startup
of the workload. Every confirmed insert was present with its expected
value in the final scan.

| Action repeated 20 times | Changes of leader | Confirmed writes | Write gap (ms) | Read gap (ms) | Failed writes / reads |
|---|---:|---:|---:|---:|---:|
| SIGTERM on `6fea7fb2`, first run | 17 | 13,284 | 999.5 | 1,012.2 | 673 / 8 |
| SIGTERM on `6fea7fb2`, repeat | 18 | 15,212 | 1,362.5 | 1,366.4 | 700 / 5 |
| `nadb hand-over` | 20 | 8,599 | 18.9 | 20.6 | 0 / 0 |
| SIGTERM with hand-over | 20 | 13,075 | 51.0 | 52.2 | 0 / 0 |

The old build sometimes elected the same node again after restart.
Both baseline runs failed the check for 20 changes. The first shared
the host with a build. Some writes with an uncertain outcome did reach
the table, 14 in the first run and 8 in the repeat. The client never
resent one of them. These numbers depend on the machine and load.
A client connected to the process being stopped loses its connection.

To repeat, use `node scripts/hand-over-test.js BIN PORT MODE` with
`plain` on the old build and `command` and `stop` on the new build.
Mode `check` freezes the only possible successor, checks fallback, and
requests a transfer during a streamed SELECT. It checks a write of each
durability level. Mode `three` freezes one of three data nodes. For
`mixed` and `mixed-data` add the older binary as the last argument.
Both 0.1.4 and 0.1.5 as either a witness or a data node caused a refusal
on request and the ordinary stop on SIGTERM.

The simulator's `--hand-overs` flag requests changes during faults.
In single-fault mode we ran seeds 1 through 500 with
`--topology 2d1w --clock-skew 20 --short-restarts --lose-promise`
and 501 through 1,000 with `--topology 3d --copies --cut finish --wipes`.
The chosen node won the next term in 2,566 of 2,647 releases. No default
or instant confirmation was lost. All 96,682 fast confirmations from
voluntarily released terms survived. Faults in other terms lost 1,370
fast writes, as their durability level permits.

Another 100 seeds from 1,001 with
`--topology 4d1w --mixed-timeouts --clock-skew 20 --doubles` passed.
The chosen successor won the next term in 70 of 80 releases. All 1,960
fast confirmations in released terms survived.

#### Stops after the repair

`node scripts/hand-over-links.js BIN PORT TOPOLOGY RTT_MS 20 MODE`
runs the trial with TCP relays between peers and a direct client. The
figures below are **median/maximum milliseconds** from signalling the
Peacekeeper to a successful `default` write on another node. They include
polling for the new leader every 5 ms and the write itself. The final
leader returned every test value. We used development builds without
debug information, comparing `66c401c0` with the repair at `17752da3`.

D means data node and W means witness. The two modes are `stop` and
`read`. The latter starts a two-second SELECT on the leader 50 ms before
the signal. The driver restarts one data follower before the first stop,
then restarts each outgoing leader before the next stop. It waits for
agreement on the leader and for all logs to be flushed. With more than
two data nodes the leader may choose another follower.

| Nodes | RTT ms | Main | Repair | Main with SELECT | Repair with SELECT |
|---|---:|---:|---:|---:|---:|
| 2D1W | 1 | 914/1156 | 14/31 | 931/1156 | 16/30 |
| 2D1W | 20 | 1007/1280 | 96/1057 | 1092/1253 | 96/262 |
| 2D1W | 65 | 1220/1519 | 1266/1403 | 1195/1440 | 369/379 |
| 2D1W | 120 | 1391/1665 | 1374/1717 | 1377/1530 | 1527/2001 |
| 3D | 1 | 449/569 | 16/526 | 429/630 | 33/534 |
| 3D | 20 | 481/956 | 528/687 | 460/1000 | 460/646 |
| 3D | 65 | 697/1846 | 684/1570 | 675/1305 | 669/1789 |
| 3D | 120 | 680/2017 | 526/1429 | 922/2804 | 815/1626 |
| 4D1W | 1 | 59/530 | 46/463 | 209/520 | 42/443 |
| 4D1W | 20 | 127/543 | 137/514 | 133/508 | 110/544 |
| 4D1W | 65 | 326/776 | 333/386 | 328/766 | 317/353 |
| 4D1W | 120 | 505/1077 | 532/1058 | 517/1685 | 519/995 |

On five nodes at 1 ms the invitation went to the most recently
restarted node seven times across the two modes. Six of those stops took
22–43 ms, one took 424 ms. Removing the probe and reader waits puts
no extra deadline on shutdown. It cannot bound the election. Even the
ordinary release can be slower in another run. For example, in the
2D1W 120 ms trial with a SELECT, 19 of 20 stops used ordinary release,
including the 2,001 ms stop.

In `command` mode all eight attempts at each of 65 and 120 ms RTT on
2D1W succeeded. Median/maximum times through the first confirmed write
were 365/404 and 667/668 ms. Run `drain` and `freeze` on 2D1W at 1 ms
for the long reader, a write while it runs, refusal logs and the answer
when a frozen node resumes after another node has won.

We repeated the multi-candidate cases with `RESTART_ALL=1`. The driver
restarts all data followers one at a time before each stop, waiting for
agreement and flush after each restart. Thus every possible successor
has just restarted. Units and sample sizes are the same as above.

| Nodes | RTT ms | Main | Repair | Main with SELECT | Repair with SELECT |
|---|---:|---:|---:|---:|---:|
| 3D | 1 | 480/581 | 378/993 | 447/557 | 16/537 |
| 3D | 20 | 475/740 | 431/1031 | 495/649 | 463/1024 |
| 3D | 65 | 708/1855 | 737/1693 | 726/1732 | 816/1427 |
| 3D | 120 | 978/2729 | 1457/3587 | 912/1981 | 1006/2926 |
| 4D1W | 1 | 450/583 | 376/548 | 429/621 | 380/538 |
| 4D1W | 20 | 473/1017 | 181/610 | 493/675 | 171/883 |
| 4D1W | 65 | 721/1339 | 715/1340 | 700/1128 | 699/784 |
| 4D1W | 120 | 938/1546 | 885/2068 | 888/1378 | 911/1895 |

The 3D trial at 120 ms had both a higher median and a longer worst
gap on the repair. All 40 stops there used ordinary release. These
trials measure the gap a client saw, including random election timeouts.
They do not establish that a stop always costs less than before.

#### Continuous writes after the repair

We repeated the 50-connection trial above on release builds with the
same limits. The driver restarts the stopped node immediately. It can
win again, unlike in the relay trial where the driver waits for a write
on another node first. Each run verified every confirmed row.

| Action 20 times | Leader changes | Confirmed writes | Longest write / read gaps (ms) | Uncertain writes / failed reads |
|---|---:|---:|---:|---:|
| SIGTERM on `66c401c0` | 19 | 15,832 | 1546 / 1492 | 757 / 20 |
| SIGTERM on `17752da3` | 18 | 12,799 | 1007 / 1011 | 457 / 6 |
| SIGTERM on `17752da3`, repeat | 17 | 13,055 | 1123 / 1128 | 509 / 5 |
| `nadb hand-over` on `17752da3` | 20 | 8,576 | 30 / 41 | 0 / 0 |

All three SIGTERM runs failed the test for 20 changes. Under load,
stopping immediately gives up the chance to wait for pending writes
that the original trial relied on. A stop logs only whether it sent an
invitation. It cannot count that as a completed hand-over. In the two
runs on the repair, 10 and 17 of the uncertain writes were in the final
table. Do not blindly repeat a write after a lost reply. For a planned
restart under load, run `nadb hand-over` first and check the new leader
with `nadb status`.

#### Overlapping crashes

With `--hand-overs` in single-fault mode, seeds 1–500 on each of 2D1W,
3D and 4D1W passed. Of 1,996 releases, the target won the next term
1,967 times. No `default` or `instant` confirmation was lost.

The simulator reports a failure for `--seed 20563 --mode chaos
--topology 2d1w --clock-skew 20 --short-restarts --hand-overs`.
Five of 2,355 `default` writes were lost and all 760 `instant` writes
survived. The same happened before this repair. For request 6463 the
witness went down at 6.424 s. The data follower reported receipt through
index 630, flushed through 616, at 6.843 s. It crashed at 6.845 s.
The leader got the reply and confirmed 630 at 6.867 s. The leader was
then cut off and the two restarted nodes elected a leader without 630.
This is the [two-failure limit of default](known-faults.md).

The first hand-over release was at 9.698 s. With `--fault-ms 9400` there
were no releases and the same five losses. Removing `--hand-overs`
changes random draws and thus the failures. That run lost 0 of 2,107
`default` writes on 0.1.4, main and both versions of the hand-over code.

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
after enough voters are free of their promises. They wait for expiry or
a release sent after the old lease was given up. An old holder and a new
one cannot both have a valid lock generation.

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

### Concurrent 30 MiB inserts

In a two-minute test a small write could wait several seconds with the
same Peacekeeper throughout. The table counts changes of term and changes
of the observed leader's node separately. A node can stand down and win
again, and a term can end without a winner. The gap is the longest time
without a successful reply to the small writer, including either end of
the test. The last column is the longest logged turn on any node and
the **last step** in it. Several steps can share one turn.

| Release build | Writers | Peer links | New terms | Leader changes | Large / small OK | Errors | Gap (s) | Longest turn (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | --- |
| v0.1.4 | 6 | direct | 0 | 0 | 178 / 28 | 0 | 12.328 | 327 SQL |
| `1a10b62e` | 6 | direct | 0 | 0 | 205 / 35 | 6 | 9.645 | 115 SQL |
| v0.1.4 | 12 | direct | 0 | 0 | 269 / 23 | 0 | 7.118 | 282 SQL |
| `1a10b62e` | 12 | direct | 0 | 0 | 276 / 24 | 0 | 6.894 | 117 SQL |
| v0.1.4 | 6 | 1 Gbit/s | 37 | 26 | 146 / 33 | 93 | 9.488 | 686 SQL |
| `1a10b62e` | 6 | 1 Gbit/s | 0 | 0 | 297 / 52 | 0 | 3.936 | 124 SQL |
| v0.1.4 | 12 | 1 Gbit/s | 23 | 5 | 211 / 16 | 76 | ≥34.135 | 983 SQL |
| `1a10b62e` | 12 | 1 Gbit/s | 0 | 0 | 251 / 22 | 0 | 7.390 | 194 client command |

The 34.135 s gap ran to the end of the test. Errors include timeouts
and statements whose outcome the server could no longer confirm. Clients
used a new key after each attempt. We did not check the rows afterwards.
These are individual runs on a shared host with variable disk contention.

On direct links the longest INSERT within the slowest turn took 96 and
131 ms on v0.1.4, 87 and 113 ms on the newer build (six then twelve
writers). With relays the old build spent 544 of 686 ms reading table
files in one trial and 923 of 983 ms on CPU in the other. On the newer
build the 124 ms turn included a 78 ms INSERT. The log attributed none
of the 194 ms client command to CPU or table reads.

**Two additional trials ended early.** At 1 Gbit/s on `1a10b62e` the
kernel killed the leader for lack of memory after 67.4 s (6 writers)
and 94.7 s (12). The systemd journal confirmed both. Neither changed
term before the kill. The longest turns ended in SQL at 202 and 178 ms.
The two completed relay runs of this build are repeats with unchanged limits.

In each failure, a follower fell behind the retained log and the leader
was sending a snapshot. With six writers the follower installed snapshots
at 42, 73 and 128, each already behind the new log base. The leader was
sending 220 when it died. In a separate 60 s diagnostic run we slowed
traffic to one follower to 25 MB/s to provoke catch-up. A snapshot merge
began with 33 inputs and 660 MiB of values in its heap. Its table iterators
had read 930 MiB of decoded blocks. A compaction still running had started
with 21 inputs, 450 MiB of values and 630 MiB of blocks. We measured each
merge at its start. Blocks may be shared. The leader reached 4,077 MiB
RSS with the block cache target reduced to zero. `View::recs` opens one
iterator per level-zero table. `Merge::new` takes a record from each, and
`TableIter` keeps its block while the record owns a copy of its value.
This also happens during compaction. Limiting only the snapshot output
queue would leave those copies in place.

**Heartbeat timing.** With six writers in v0.1.4 the median 30 MiB
frame took 271 ms through the relay. A successful receipt for the same
index followed the last bytes by a median 56 ms. The ordinary heartbeats
queued behind the data. With `1a10b62e` the corresponding medians were
259 ms and 1 ms. The peer reader checksums the row as it arrives.
There were 3,284 return heartbeats with six writers and 2,749 with twelve.

In another 120 s run of `1a10b62e` with twelve writers, using one
30 MiB `REPEAT`, the relay saw no Append reply from either follower
from 23.882 to 24.374 s. Five return heartbeats per link arrived together
at 24.262 s. The leader stepped down and won the next term itself.
Two writes got an uncertain answer. The frames in progress took 783 and
823 ms. Both transfers were within the two-second deadline. The slowest
loop turn (326 ms ending in SQL) came four seconds later. We cannot
separate relay scheduling from socket and node delays in that pause.

**Small writes.** The scheduler counts a one-row INSERT as small
regardless of size. In the completed twelve-writer relay run on `1a10b62e`, the
longest gap spanned twelve large entries. Between entries 36 and 37,
both peers had reported receipt and the next transfer started about
two seconds later. It happened again between 43 and 44. Heartbeats
continued while flushes caught up. Default writes need majority receipt,
but a backlog of unpublished entries or store flushes can hold up new
SQL. The leader spent 12.9 s of the whole run in checksum turns and
8.8 s in turns ending in SQL. The longest of those turns took 52 and
113 ms respectively. The lease can still lapse within one term. The two
completed relay runs on the newer build counted 22 and 14 such lapses.
A lapse ends the [named lock generation](#167-named-locks).

To repeat, use Linux with user systemd scopes, cgroup v2, and the
`mysql2` dependency in `compat`. Build each revision with
`cargo build --release --locked -p nadb` in a separate target directory.
From an empty directory per run, invoke
`node PATH_TO_SCRIPT BINARY WRITERS MODE` with
[`scripts/large-rows.js`](../scripts/large-rows.js), 6 or 12 writers and
`direct` or `relay`. Each data node gets two CPUs of quota, 4 GiB of
memory and no swap. Allow space for three logs and snapshots. The
cluster uses default durability and a 300 ms election timeout. The
relay limits each direction of each peer link to 1 Gbit/s. SQL and
snapshot traffic use the direct client ports. The writer makes the
value on the server from two 15 MiB strings because a single 30 MiB
`REPEAT` gives NULL in v0.1.4. The script checks the byte count first.

The script saves node logs, `result.json` and, with relays,
`frames.json`. Compare term transitions in the logs with the leader
reported by each node about every 200 ms. Relay timestamps mark when
it read the first and last bytes, before forwarding. A return heartbeat
is an empty Append on the opposite socket. Only header fields are kept.

### Replaying the log after a large copy

Set `CATCHUP=1` and use `BINARY 6 relay 30` for a slow receiving link.
The relay allows 25 MB/s into one data follower, shared by the replication
connections in that direction. The snapshot itself still uses the direct
client connection. The test requires that follower to replay the first
snapshot's tail during the load. It then compares the row count, index
and checksum of both tables across the three nodes.

Six 30-second runs used the same release build settings and quotas as
above. Each also ran a small writer. Time is from the start of the load
until all three reported the same committed and applied index, including
any pending writes. Peak RSS is the highest on any one node through the
final comparison. The leader stayed up and kept its term in all six.

| Build and run | Snapshots installed | Large rows | Small rows | Common index after | Peak MiB |
|---|---:|---:|---:|---:|---:|
| Before 1 | 6 | 116 | 22 | 70.5 s | 3,724 |
| Before 2 | 4 | 48 | 8 | 53.7 s | 2,129 |
| Before 3 | 4 | 97 | 18 | 51.2 s | 3,659 |
| Paced 1 | 1 | 34 | 33,638 | 39.4 s | 2,339 |
| Paced 2 | 1 | 34 | 34,711 | 38.1 s | 2,425 |
| Paced 3 | 4 | 62 | 17,740 | 53.3 s | 2,726 |

Three more runs of the same test after this was merged into newer code needed 3, 3 and 1 copies, and the code before the merge 5. In
the two with 3 the leader gave up pacing after 23 to 25 s, because the follower took less than it needed (`cannot catch up at this
rate`). Rows were equal and the leader stayed in all of them. 29 to 42 large and about 35,000 to 39,000 small rows were written,
103 and 18 before the merge.

Before the change each copy already needed another until writes ended.
All three [paced runs](07-storage-engine.md#keeping-the-log-after-a-snapshot)
made progress from the first copy. In run 3 the relay saw the 30 MiB
entry after index 4,328 four times. The measured rate fell below what
the three-second allowance could cover. The leader stopped pacing at
18.65 s. The follower installed another copy during the load and two
more while the writers drained. All six sets of checksums matched.
Pacing trades some large-write throughput for replay and much shorter
queues for small writes. It cannot guarantee catch-up under any load.

With a nine-second freeze or a link limited to 2 MB/s, the leader gave
up after five seconds without progress. The oldest large request seen
waiting for pacing was 5.39 s or 6.74 s old respectively. Small writes
had no pacing delay. Their longest gaps between confirmations were
3.57 s and 3.42 s over the entire runs, including time outside the
protected interval.

With literal 30 MiB SQL packets, two data nodes and a witness, the
Peacekeeper stepped down and won again before pacing began. The slow
data node installed one copy. Both data nodes agreed on 30 large and
22,543 small rows after 38.26 s. Peak RSS was 1,835 MiB. The witness
holds no rows. In an earlier run the other data node won the election,
so it was then the leader whose incoming link was limited.

A separate small-row measurement used 240,000 keys of eight bytes with
120-byte values. For compaction the eight input files held interleaved
keys. For the snapshot a client read the complete stream over the local
connection. Median throughput in 14 runs per build went from 225.7 to
228.2 MB/s for compaction and from 242.1 to 245.3 MB/s for the snapshot.
These are measurements on a shared machine.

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
