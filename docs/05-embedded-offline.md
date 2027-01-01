# 05 — Embedded and offline use

nadb runs as a server. A one-node cluster can run on a disconnected
machine. It has its own storage and membership. When the network comes
back, it remains a separate cluster.

## Reconnecting a member

A returning member of the same cluster can catch up from the elected
leader. If too much of the log has gone, a data node needs a snapshot.
A disconnected minority cannot independently confirm SQL writes and
merge them into the majority's history later. See
[recovery](02-write-path.md#5-recovery).

## Reconnecting a client

A client that needs to accept edits offline must keep its own durable
queue, identify retries and decide what to do if the server's rows
have changed. A connection can break after a write takes effect and
before its reply arrives. Reconnecting alone cannot tell the client
whether to repeat the write.

There is no embedded SQL server API, per-user change feed or automatic
replay and conflict resolution for disconnected clients. These are
outside the current [roadmap](ROADMAP.md#later-not-planned).
