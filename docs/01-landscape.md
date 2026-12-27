# 01 — What goes wrong with existing HA databases

Status: research, finished 2026-12-26. Research document; it decides nothing on its own. The replication design (doc 02) builds on it.

Facts about other products come from their public documentation and behaviour as known in mid-2026. Before we rely on any one of them in a decision, check it against the vendor's current docs.

## 1. What we need (the yardstick)

| # | Requirement | What it means in practice |
|---|---|---|
| R1 | **True quorum** | A write is confirmed to the client only once a majority of voters have it on disk. Losing any one node loses no confirmed write. |
| R2 | **One writer at a time, enforced** | At most one node accepts writes at any moment, even during a network split. A node that has been replaced cannot keep writing. |
| R3 | **Automatic failover inside the database** | No Patroni, Orchestrator or Sentinel next to it. The database knows who leads, so there is one source of truth. |
| R4 | **Works with two servers** | Two data nodes plus a small witness voter (log only, no data). |
| R5 | **Fast** | Commit latency close to one LAN round trip plus one fsync, and batched so throughput does not drop to one write per fsync. A slow follower must not slow the leader. |
| R6 | **Small and simple** | One binary and one config file. Hundreds of MB of RAM, not tens of GB. Adding a node is one command. |
| R7 | **MySQL compatible where the reference application uses it** | The MySQL wire protocol, so `mysql2`, Sequelize and `go-sql-driver/mysql` connect unchanged, plus the SQL dialect subset the reference application really uses (section 5). |
| R8 | **Fast recovery** | A node that comes back catches up from where it stopped, not by a full copy. |

## 2. The landscape

| System | How it replicates | True quorum (R1+R2)? | Footprint | MySQL compatible | Main problems |
|---|---|---|---|---|---|
| **MySQL async + Orchestrator/MHA** | Binlog shipped after commit | **No** | Small | Yes | Failover loses the writes the replica had not received. Failover is an outside tool, so two primaries are possible. Errant GTIDs after a failover. |
| **MySQL semi-sync (AFTER_SYNC)** | Commit waits for one replica to receive the binlog | **Not reliably** | Small | Yes | When the replica is slow it silently falls back to async after `rpl_semi_sync_source_timeout` (default 10 s), so the guarantee goes away exactly when it matters. Failover is still an outside tool. |
| **MySQL Group Replication / InnoDB Cluster** | Paxos-based group messaging (XCom) plus certification | **Yes**, single-primary mode | Medium. Needs MySQL Router and MySQL Shell | Yes | Needs 3 **full** members, because it has no arbitrator or witness. Two-node clusters lose majority when one node goes. Flow control throttles the primary to the slowest member. Transaction size limit. Every table needs a primary key. Members get expelled on network blips. Rejoin often means a clone (full copy). |
| **Galera (MariaDB Cluster, Percona XtraDB)** | Virtually synchronous certification on every node | **Yes** (primary component) | Medium | Mostly (InnoDB only) | The whole cluster runs at the speed of the slowest node (flow control). DDL in TOI mode locks the whole cluster. Write conflicts show up as deadlock errors at COMMIT. A rejoin past the gcache is an SST (full copy). Two nodes need `garbd` as an arbitrator. |
| **PostgreSQL streaming + Patroni + etcd** | WAL streaming; sync with `synchronous_standby_names` | Yes, with sync mode **and** an outside consensus store | Large: Postgres + Patroni + a 3-node etcd + HAProxy/PgBouncer | **No** (different wire protocol and dialect) | Four moving parts to set up and keep in step. With one sync standby, losing the standby blocks all writes, and Patroni's relaxed mode gives the guarantee back up. Not MySQL. Vacuum tuning. Major upgrades are painful. |
| **TiDB** | Multi-Raft (TiKV) + Percolator 2PC + timestamp oracle (PD) | **Yes** | **Heavy**: 3 PD + 3 TiKV + TiDB servers, and the docs recommend large machines | **Yes** (high, not complete) | Built for hundreds of nodes. Every transaction takes extra round trips for the 2PC plus timestamp fetch. Gaps: no stored procedures or triggers, and AUTO_INCREMENT values are not sequential across servers. Too heavy for 2 servers. |
| **CockroachDB** | Multi-Raft per range | **Yes** | Heavy | No (Postgres wire) | Since 2024 it is not open source (enterprise licence with a free tier and telemetry). Serializable retries (`40001`) push retry logic into every app. High memory use. |
| **YugabyteDB** | Multi-Raft (DocDB) | **Yes** | Heavy (master + tserver processes) | No (Postgres; its MySQL-style API is Cassandra-like) | Same weight and multi-Raft latency as Cockroach. |
| **Vitess / PlanetScale** | Sharding and routing over MySQL | No by itself (it relies on semi-sync + VTOrc) | Heavy | Yes | Fixes scale, not quorum. Many components. |
| **rqlite / dqlite** | SQLite + one Raft group | **Yes** | **Small** | No (SQLite dialect; rqlite has an HTTP API, not a wire driver) | One writer and SQLite's write throughput. Statement replication means non-deterministic SQL (`RANDOM()`, time) has to be rewritten. This is the closest to what we want in spirit. |
| **LiteFS** | SQLite page shipping, lease in Consul | No (async) | Small | No | Leader lease outside the database; it can lose writes on failover. |
| **etcd** | One Raft group | **Yes** | Small | No (KV only) | Size limit (2 GB by default, about 8 GB practical). Proves a single Raft group is fast and stable. |
| **Valkey/Redis Sentinel** (for reference) | Async | No | Small | n/a | Loses acknowledged writes on failover. Sentinel is the outside-tool pattern. |

## 3. The failure patterns (the lessons)

These patterns repeat across the table. Each one becomes a rule for our design.

| Id | Pattern | Seen in | Our rule |
|---|---|---|---|
| L1 | **"HA" is async underneath.** The client was told "committed", then failover throws the write away. | MySQL async, semi-sync fallback, LiteFS, Sentinel | Commit = majority fsync, always. There is no silent fallback: if a majority is not there, writes stop and say why. |
| L2 | **Failover lives outside the database.** The DB and the failover tool can disagree, so you get split brain or a stale primary still taking writes. | Orchestrator, MHA, Patroni, Sentinel, Vitess | Leader election is part of the replication protocol (Raft terms). Every write carries the leader's term, and a deposed leader's writes cannot commit. |
| L3 | **Everyone waits for the slowest node.** | Galera, Group Replication flow control | Commit waits for a **majority**, not for all nodes. A slow follower falls behind and catches up; it never throttles the leader. |
| L4 | **Correct but sharded.** Multi-Raft, 2PC and a timestamp oracle add round trips and processes that only pay off at hundreds of nodes. | TiDB, CockroachDB, Yugabyte | One Raft group for the whole database. No 2PC, no timestamp oracle. Scale up before scaling out. The reference application uses 1.6 cores today. |
| L5 | **Rejoin = full copy.** | Galera SST, Group Replication clone | A returning node replays the log from its last index. A snapshot is sent only if the log it needs has been compacted, and snapshots are incremental by file/segment. |
| L6 | **Non-deterministic statements replicated.** The same SQL gives different results on each node. | Statement-based binlog, rqlite | Replicate the **result** (row changes), not the SQL. The leader evaluates `NOW()`, `UUID()` and AUTO_INCREMENT once. This matters for the reference application: section 5 shows about 900 `NOW()` and 81 `UUID()` uses. |
| L7 | **Compatibility gaps found at runtime**: missing functions, forced retry loops, odd AUTO_INCREMENT. | TiDB, CockroachDB | Measure what the reference application uses (section 5), and refuse anything unsupported **loudly** at parse time, never with different behaviour. Single leader + row locks = no forced serialization retries. |
| L8 | **Two nodes have no majority.** | Group Replication (no arbitrator), Postgres sync standby | The witness is a first-class voter: it stores and votes on the log, holds no table data, and can never become leader. |
| L9 | **Too many parts to set up.** | Patroni stack, InnoDB Cluster, TiDB | One binary. `nadb init`, then `nadb join <addr>`. |

## 4. The gap we fill

No product in the table meets R1 to R8 together:

- **Correct and MySQL-compatible** means Group Replication or Galera. Both run at the speed of their slowest node (L3), and Group Replication cannot use a witness (L8).
- **Correct and small** means rqlite or etcd. Neither is MySQL.
- **Correct, MySQL-compatible and HA by design** means TiDB, which is far too heavy for two servers (L4).

So the niche is: **one Raft group over a proven single-node storage engine, with consensus and failover inside the server, a built-in witness, row-change replication, log-based catch-up, and the MySQL wire protocol with a measured dialect subset.**

One honest note: the cheapest way to meet R1 to R3 **today** is MySQL Group Replication in single-primary mode with three full members, which means adding a third full MySQL node. If this project stalls, that is the fallback, and it fits the current HA plan (`the reference application-Services/docs/ha-multi-node-plan.md`).

## 5. What the reference application actually uses (measured 2026-12-26)

Drivers: `mysql2` in 10 services and Sequelize in 9 (Node), plus `go-sql-driver/mysql` in mqtt-go. Both drivers use the MySQL wire protocol and prepared statements, and Sequelize also runs `SHOW` and `information_schema` queries for migrations (to be confirmed).

These are rough grep counts over `services/*` (`.js`, `.ts` and `.go`, excluding tests). A count is an upper bound and needs a per-query audit before we design anything on it.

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

## 6. Next

- **Doc 02, replication design:** log format, batching and group commit, pipelining, leader leases and read paths, the witness, snapshots and catch-up, membership changes, and the failure cases (partition, slow disk, a node returning with a divergent log, clock skew).
- **Prototype 0:** a Rust Raft core plus a deterministic simulation harness (seeded network drops, reordering, crashes, disk stalls), with a linearizability checker on the history. No SQL yet.
- **Decided 2026-12-26:** the witness runs on a separate small box. Testing bar = SQLite-grade (doc 00). Regions in scope (doc 03).
- **Open questions:**
  - What write load must we carry? We can measure peak writes per second on prod MySQL read-only before setting R5's numbers.
