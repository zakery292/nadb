# 03 — Placement: where data lives, and one address for everything

Status: design, nothing built (one group per cluster today). Status of the work: `ROADMAP.md`. Replaces draft 1's home-region model. The owner's direction:
- Regions are an application decision, not a database one.
- Copying US data to the UK, and the reverse, is wasteful and likely non-compliant.
- Nobody should have to sign in to a database by region.
- US nodes **vote**.

## 1. The database knows no regions

The core has three neutral ideas. An operator or application can build regions out of them, or not.

| Idea | Meaning |
|---|---|
| **Group** | A set of nodes running one buffer and one Peacekeeper (doc 02). |
| **Placement** | Each database (schema) is assigned to one group. Only that group's data nodes hold its rows. |
| **Node role per group** | `data` (holds buffer and rows, can be Peacekeeper), `witness` (votes, holds **positions and checksums only, never row data**, can never be Peacekeeper), or `none`. |

A node can play a different role in different groups. For example, a US node can be a `data` node in group `us` and a `witness` in group `uk`.

## 2. One address for everything (routing)

- Every node knows every group, its members and its current Peacekeeper. That is cluster metadata, kept in a tiny system group that every node votes in and that holds no user data.
- A client connects to **any** node with an ordinary MySQL driver and the same credentials everywhere.
- A query for a database this node does not hold is **forwarded** to a node of the owning group, and the result is streamed back. The data never lands on the forwarding node: not in its buffer, and not on its disk.
- So there is no per-region login. The only cost of being far from your data is latency, and only for the queries that reach the far group.

## 3. Answer to "replicate data across regions or just the write list?"

**The write list contains the data**: each buffer entry holds the row changes. So shipping the write list abroad means shipping the data abroad. The useful split is:

| What crosses the region boundary | Contains user data? | Gives |
|---|---|---|
| Full buffer (data role) | **Yes** | A full copy abroad. Rejected: wasteful, compliance problem |
| **Positions + terms + checksums (witness role)** | **No** | A vote abroad. A region's group keeps a majority when one of its own nodes dies, and the remote vote proves what was committed without holding it |
| Cluster metadata (system group) | No (names, members, leaders) | One address everywhere |
| Forwarded queries and results | Only in transit, never stored | Read or write any database from anywhere |

### Recommendation

- Each region's data lives in its own group.
- The other region joins that group as a **voting witness**.
- Queries route to the owning group from anywhere.

### Example (all nodes vote)

| Group `uk` (UK data) | Role |
|---|---|
| UK node A | data |
| UK node B | data |
| US node | witness (votes, no rows) |

| Group `us` (US partner data) | Role |
|---|---|
| US node A | data |
| US node B | data |
| small box (UK) | witness |

- **Speed.** While both local data nodes are up, a majority (2 of 3) is local, so writes never wait for the Atlantic.
- **One node down.** When a data node is down, the remote witness's vote completes the majority. Writes then pay one transatlantic round trip and run in degraded mode (doc 02 §2): they are flushed on the surviving data node, because the witness holds no row data.
- **Losing a whole region.** That region's data stays unavailable until it returns. Nothing was copied abroad, so there is nothing to promote. This is the honest price of not copying data. Every stored copy is in-region, so backups are in-region too.

## 4. What the application still decides (out of scope for the database)

- Which database a customer's data goes in. That is the application's choice (for example a partner's tree in the `us` database).
- Whether any small, non-personal table (for example a product catalogue) is deliberately placed in a group with data nodes in both regions.

## 5. Open points

- Whether one query may join across two groups (forwarding both halves and joining at the receiving node). It is read-only and slow, so probably allowed, and flagged in the query plan.
- A write transaction across two groups: refused in v1, with a clear error.
