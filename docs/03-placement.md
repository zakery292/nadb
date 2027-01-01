# 03 — Where the data lives

A cluster has one membership list and one Peacekeeper. Every database
in the cluster uses that same group. Creating a database or selecting one
with `USE` does not choose a site.

## What crosses a link

| Destination | What the replication link carries |
|---|---|
| Data node | Log entries with row changes. If the missing log has been compacted, the node can receive a full snapshot. |
| Witness | Log metadata including the index, term and checksum. It can vote but cannot supply a row or become Peacekeeper. |

The distinction is about replication. A client connection can still carry
SQL, values and results through a node that forwards requests. Consider
client traffic, backups and logs separately when deciding where to put nodes.
See [network and roles](09-network-and-roles.md).

## Example with two sites

Put two data nodes at one site and a witness at another. Two votes form
a majority. When both data nodes are available, they can confirm a write
without waiting for the remote vote.

If one data node goes away, the remaining data node can still lead with
the witness. The write now depends on the remote link. The data node must
flush the change and the witness must flush its metadata. Until the other
data node catches up, losing that one data disk can lose a confirmed write.
If the site with both data nodes goes away, the witness cannot serve the
database. See [durability and recovery](02-write-path.md).

## Separate copies

For different membership or placement, use separate clusters and route
connections to the right cluster. There is no shared catalog, automatic
routing between clusters, cross-cluster join or distributed transaction.
Membership changes while a cluster runs are [open work](ROADMAP.md#next).
