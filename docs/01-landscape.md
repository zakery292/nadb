# 01 — What we need, and the failures we design against

Status: research, finished 2026-12-26. Research document; it decides nothing on its own. The replication design (doc 02) builds on it.

What was built differs from this page in some places; the other documents are right then:

- **R1 and L1 hold for `instant` only.** At `default` a write is confirmed once a majority has it in memory, not on disk (doc 02, section 2).
- **L5:** a node that needs a copy gets all of it, not only what changed (`snapshot.rs`).
- **L9:** a cluster is made with `nadb setup` (doc 13). There is no `nadb init` or `nadb join`, and adding a node to a running cluster is not built.
- **Section 4:** the parser is our own, and window functions, `WITH RECURSIVE`, `REPLACE INTO` and `SKIP LOCKED` are built (doc 10).

## 1. What we need (the yardstick)

| # | Requirement | What it means in practice |
|---|---|---|
| R1 | **True quorum** | A write is confirmed to the client only once a majority of voters have it on disk. Losing any one node loses no confirmed write. |
| R2 | **One writer at a time, enforced** | At most one node accepts writes at any moment, even during a network split. A node that has been replaced cannot keep writing. |
| R3 | **Automatic failover inside the database** | No failover tool next to it. The database knows who leads, so there is one source of truth. |
| R4 | **Works with two servers** | Two data nodes plus a small witness voter (log only, no data). |
| R5 | **Fast** | Commit latency close to one LAN round trip plus one fsync, and batched so throughput does not drop to one write per fsync. A slow follower must not slow the leader. |
| R6 | **Small and simple** | One binary and one config file. Hundreds of MB of RAM, not tens of GB. Adding a node is one command. |
| R7 | **MySQL compatible where the reference application uses it** | The MySQL wire protocol, so `mysql2`, Sequelize and `go-sql-driver/mysql` connect unchanged, plus the SQL dialect subset the reference application really uses (section 4). |
| R8 | **Fast recovery** | A node that comes back catches up from where it stopped, not by a full copy. |

## 2. The failure patterns we design against

Each one is a rule for our design. They come from how replication can be built in general, and say nothing about any product.

| Id | Pattern | Our rule |
|---|---|---|
| L1 | **Copies are made after the answer.** The client was told "committed", then failover throws the write away. | Commit = majority fsync, always. There is no silent fallback: if a majority is not there, writes stop and say why. |
| L2 | **Failover lives outside the database.** The DB and the failover tool can disagree, so you get split brain or a stale primary still taking writes. | Leader election is part of the replication protocol (Raft terms). Every write carries the leader's term, and a deposed leader's writes cannot commit. |
| L3 | **Everyone waits for the slowest node.** | Commit waits for a **majority**, not for all nodes. A slow follower falls behind and catches up; it never throttles the leader. |
| L4 | **Correct but sharded.** Multi-Raft, 2PC and a timestamp oracle add round trips and processes that only pay off at hundreds of nodes. | One Raft group for the whole database. No 2PC, no timestamp oracle. Scale up before scaling out. The reference application uses 1.6 cores today. |
| L5 | **Rejoin = full copy.** | A returning node replays the log from its last index. A snapshot is sent only if the log it needs has been compacted, and snapshots are incremental by file/segment. |
| L6 | **Non-deterministic statements replicated.** The same SQL gives different results on each node. | Replicate the **result** (row changes), not the SQL. The leader evaluates `NOW()`, `UUID()` and AUTO_INCREMENT once. This matters for the reference application: section 4 shows about 900 `NOW()` and 81 `UUID()` uses. |
| L7 | **Compatibility gaps found at runtime**: missing functions, forced retry loops, odd AUTO_INCREMENT. | Measure what the reference application uses (section 4), and refuse anything unsupported **loudly** at parse time, never with different behaviour. Single leader + row locks = no forced serialization retries. |
| L8 | **Two nodes have no majority.** | The witness is a first-class voter: it stores and votes on the log, holds no table data, and can never become leader. |
| L9 | **Too many parts to set up.** | One binary. `nadb init`, then `nadb join <addr>`. |

## 3. What we build

One Raft group over a single-node storage engine, with consensus and failover inside the server, a built-in witness, row-change
replication, log-based catch-up, and the MySQL wire protocol with a measured dialect subset.

## 4. What the reference application actually uses (measured 2026-12-26)

Drivers: `mysql2` in 10 services and Sequelize in 9 (Node), plus `go-sql-driver/mysql` in mqtt-go. Both drivers use the MySQL wire protocol and prepared statements, and Sequelize also runs `SHOW` and `information_schema` queries for migrations (to be confirmed).

These are rough grep counts over `services/*` (`.js`, `.ts` and `.go`, excluding tests). A count is an upper bound and needs a per-query audit before we design anything on it. "Out of scope" is what this first survey said; what is built since and what comes when is in the [roadmap](ROADMAP.md#next).

| Feature | Approx. uses | Design impact |
|---|---|---|
| `NOW()` / `UTC_TIMESTAMP` | ~940 | Evaluated on the leader and replicated as a value (L6). |
| Date maths (`DATE_SUB`, `DATE_ADD`, `INTERVAL`, `DATE_FORMAT`) | ~210 | Function library, deterministic. |
| `UUID()` | ~80 | Leader-evaluated (L6). |
| `ON DUPLICATE KEY UPDATE` | ~30 | Must support: upsert semantics. |
| `INSERT IGNORE` | ~25 | Must support. |
| JSON functions / `->>` | ~20 | Must support a subset. |
| `FOR UPDATE` row locks | ~16 | Locks are held only on the leader; a failover aborts open transactions (the client sees a connection error and retries). |
| Explicit transactions | ~16 + Sequelize | Interactive transactions run on the leader only. |
| Window functions `OVER (...)` | ~10 | Phase 2. |
| `GROUP_CONCAT` | 2 | Easy. |
| `GET_LOCK` | 1 (a migration) | A leader-held named lock tied to the session. Cheap to add. |
| FULLTEXT / `MATCH ... AGAINST` | 0–2 (needs checking) | Probably out of scope. |
| Triggers, stored procedures, `WITH RECURSIVE`, `REPLACE INTO`, `SKIP LOCKED` | 0 | Out of scope. |
| Migrations | 137 files | They are the conformance test suite: every one must apply cleanly. |

**The real cost of R7.** Replication (R1 to R5) is the novel, high-value part, but MySQL compatibility is the **largest** amount of work: the wire protocol, parser, planner, function library and `information_schema`. To keep that bounded:

- Use an existing Rust SQL parser (`sqlparser-rs` has a MySQL dialect) rather than writing one.
- Treat the reference application's own queries and migrations as the conformance suite: capture real traffic on dev (for example the general log on the dev MySQL) and replay it against both engines, comparing results.
- Build replication against a simple storage engine first, so doc 02's guarantees can be proved before any SQL exists.

## 5. Next

- **Doc 02, replication design:** log format, batching and group commit, pipelining, leader leases and read paths, the witness, snapshots and catch-up, membership changes, and the failure cases (partition, slow disk, a node returning with a divergent log, clock skew).
- **Prototype 0:** a Rust Raft core plus a deterministic simulation harness (seeded network drops, reordering, crashes, disk stalls), with a linearizability checker on the history. No SQL yet.
- **Decided 2026-12-26:** the witness runs on a separate small box. Testing bar = SQLite-grade (doc 00). Regions in scope (doc 03).
- **Open questions:**
  - What write load must we carry? We can measure peak writes per second on prod MySQL read-only before setting R5's numbers.
