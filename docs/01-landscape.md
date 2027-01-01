# 01 — What a cluster can survive

This guide describes the 0.1.6 development tree. For the published version see
[release status](STATUS.md). A **Peacekeeper** is the elected leader of one
replication group. It orders writes for every database in the cluster.

## Pick a layout for the failure you expect

| Layout | Votes required | What happens if one node stops |
|---|---:|---|
| One data node | 1 | Service stops until it returns. There is no second copy. |
| Two data nodes | 2 | The survivor cannot confirm a write by itself. |
| Two data nodes and a witness | 2 | Both data nodes can continue without the witness. With one data node and the witness, only one machine holds the new rows. |
| Three data nodes | 2 | Two data nodes can continue. They can both hold new rows. |

A witness records log positions, terms and checksums. It can vote.
It cannot lead, supply missing rows or substitute for a backup.
See [placement](03-placement.md) and [node roles](09-network-and-roles.md).

## Follow a write

1. The Peacekeeper works out the changes. A follower receives the result of
   expressions such as `NOW()` and `UUID()` as part of those changes.
2. Voters report progress. The leader counts a witness only up to its
   flushed position. [The write path](02-write-path.md) gives the exact
   rules for `default` and `instant`.
3. If the network splits, a minority cannot confirm a new SQL write.
   A [read lease](16-read-lease.md) bounds how long a leader can use a
   previous majority's answers.
4. A returning node replays missing entries. If the leader has discarded
   them, a data node needs a [snapshot](07-storage-engine.md).
   A snapshot comes from a live copy. It cannot recover data lost on every copy.

For a site-wide power cut, use `instant` and disks that honour flushes.
Even then, losing the only data disk with a change can lose that change.
The [backup guide](11-backup.md) explains how to keep a separate copy.

## Check compatibility

The server has its own SQL parser and MySQL protocol implementation.
Use the [SQL and restore guide](08-sql-and-restore.md), the
[protocol reference](10-mysql-protocol.md) and the [known faults](known-faults.md)
to check a deployment. The [testing charter](00-testing-charter.md) describes
the public SQL suite and the fault tests.
