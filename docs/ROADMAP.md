# Roadmap

**The newest release is 0.1.8.** This page covers the source of it, of
2 January 2027. [Status](STATUS.md) gives measured results.
[Known faults](known-faults.md) lists limitations and workarounds.

A **Done** row names the release that first included that part.
**In 0.1.6** or **in 0.1.8, more to do** means a part is released and the rest is open.
**In work** includes changes under test for an unreleased version.
**Open** means there is work left with no completed implementation in
this tree. Update the affected row when changing the feature.

## Next

The first priorities for 0.1.9 apply across the engine. Measure both CPU
cost and waiting time. Check short and long statements together and alone.

| Priority | State | Work |
|---|---|---|
| 1 | In work | Find which reads miss the [block cache](07-storage-engine.md) under a heavy mixed load, and keep what is used in it. Since 0.1.8 it holds about twice as much. |
| 1 | In work | Reduce the work every statement pays for, including dispatch and preparing its answer. The main loop [no longer does some of it](02-write-path.md#what-the-main-loop-leaves-out-of-a-small-statement). Since 0.1.8 a [locking read, UPDATE or DELETE by key, or a small INSERT](02-write-path.md#a-statement-tried-by-its-connection) in a transaction runs on its connection's thread. |
| 2 | Open | Size the [memtable](07-storage-engine.md) according to the node's memory budget. |
| 3 | Open | Choose how many reads run at once from the CPUs available. Leave time for the main loop and for writes. |
| 4 | Open | Choose a join plan for `ORDER BY … LIMIT` by the bytes it will read as well as the number of rows. |
| 5 | Open | Let one atomic change exceed today's 63 MiB entry limit. Preserve confirmation and recovery guarantees. |
| 6 | In work | [Join orders and subqueries](08-sql-and-restore.md#joins-and-grouping) over tables that do not fit in memory. Open: hold them with less memory, and share such a join across threads. |

These priorities do not set a release date. Changing membership while a
cluster runs and serving ordinary SQL reads locally on followers remain
open. See R3 and R9 below.

### New in 0.1.8

| Id | State | What is in it |
|---|---|---|
| M5.5 | In 0.1.8, more to do | [Full-text search](19-fulltext.md) in natural language mode with its score, the operators of the Boolean mode, and one index over several columns. Open: query expansion, other collations. |
| M5.4 | In 0.1.8, more to do | [Stored functions](21-functions.md) that read, in any statement, and from a dump. Open: functions that write, and a faster loop in a body. |
| M5.4 | In 0.1.8 | [Scheduled events](22-events.md): each moment runs at most once, whichever node leads. |
| P14 | In 0.1.8 | In a transaction, a [locking read, UPDATE or DELETE by key, or a small INSERT](02-write-path.md#a-statement-tried-by-its-connection) is worked out by its connection's thread. So is a single UPDATE or DELETE by key, once the loop is busy. |
| P14 | In 0.1.8 | A SELECT of [up to 8,192 rows](10-mysql-protocol.md#who-runs-a-select) runs on its connection's thread, once one like it did not fit 1,024. |
| P14 | In 0.1.8 | A short range of an index [searches its first block](07-storage-engine.md#where-a-range-begins) and no longer walks it. A COUNT over ten such ranges took 17 to 22 % less CPU on one node with one connection. |
| M6.1 | In 0.1.8 | What `nadb check` calls "runs, but not as in MySQL", such as `LOCK TABLES`, can be [refused or warned of](12-check.md#refuse-it-when-it-is-sent) on the MySQL port. Without the setting nothing changes. |
| P14 | In 0.1.8 | [Dropping an index](10-mysql-protocol.md) writes no row of the table. |
| P14 | In 0.1.8 | A short read costs less CPU: what was made again for every statement or column of an answer is made once. |
| P14 | In 0.1.8 | A small batch of the log [goes to the disk without a flush](02-write-path.md). |
| P14 | In 0.1.8 | An UPDATE of whole numbers skips the steps that leave it as it is. |
| P12 | In 0.1.8 | The [block cache](07-storage-engine.md) keeps most blocks packed: about twice as much fits into its room. |
| R4 | In 0.1.8 | A node that starts opens its table files eight at a time. |
| P14 | In 0.1.8 | Preparing a statement with many `?` looks through its text once, not once for each of them. (Still for each in a select list without `FROM`.) |

### New in 0.1.7

| Id | State | What is in it |
|---|---|---|
| B1 | In 0.1.7 | SQL writes are confirmed at [`instant`](02-write-path.md#2-durability-levels) unless the node is told otherwise. With one of three data nodes down `default` waits for the disks too. |
| P14 | In 0.1.7, more to do | A small statement is [made ready once](10-mysql-protocol.md) and kept by its shape. Short reads find the newest state without the main loop. |
| P4 | In 0.1.7, more to do | [Join orders and subqueries](08-sql-and-restore.md#joins-and-grouping) that read far less than the written order. |
| R11 | In 0.1.7, more to do | Check [when client replies leave](mutants/answer-20261231.md) over all permitted histories of up to six events in the model. Check two writes in flight and reads behind their own inserts separately. |

### New in 0.1.6

| Id | State | What is in it |
|---|---|---|
| B8 | In 0.1.6, more to do | The [console](console-security.md) shows versions and upgrade progress, runs SQL, supports authenticator codes and makes [backups](11-backup.md#console-backups) in a folder of the node. |
| M3.5 | In 0.1.6, more to do | [Database names and defaults](10-mysql-protocol.md#databases) survive without tables. Check database selection at login and on `USE`. |
| M3.6 | In 0.1.6, more to do | TREE and JSON plans, session plan format and [EXPLAIN](10-mysql-protocol.md#explain) on the MySQL port. |
| M5.4 | In 0.1.6, more to do | [Triggers](14-triggers.md) and [stored procedures](20-procedures.md), including dump restore. |
| M5.5 | In 0.1.6, more to do | [Boolean full-text search](19-fulltext.md) on one TEXT or VARCHAR column for each index. |
| M5.5 | In 0.1.6, more to do | [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile) from the client in one transaction. |
| M5.8 | In 0.1.6, more to do | Engine, plugin and privilege information, redacted account definitions and `CHECKSUM TABLE`. |
| M5.10 | In 0.1.6, more to do | `COMPRESS`, `UNCOMPRESS` and `VALIDATE_PASSWORD_STRENGTH`. See [compatibility limits](10-mysql-protocol.md#compression-and-password-validation). |
| M5.10 | In 0.1.6, more to do | MySQL greeting and version queries report `9.7.4-nadb`. Follow version guards in SQL comments. |
| A5 | In 0.1.6, more to do | Require a fresh code for sensitive console changes. |
| R4 | In 0.1.6, more to do | [Prepare the catalog off the main loop](02-write-path.md#the-first-sql-statement-after-an-election) for an election. |
| H3 | In 0.1.6, more to do | [Hand over leadership](16-read-lease.md#handing-over-the-lead) on request. Try a quick transfer at an orderly stop. |
| P2.1 | In 0.1.6, more to do | [Skip stretches of deleted keys](07-storage-engine.md#stretches-without-a-live-row) during range reads. |
| P3 | In 0.1.6, more to do | Share a single log payload with peer writers and send an append and its adjacent flush to the disk thread together. |
| P11 | In 0.1.6, more to do | Key ranges for an OR on one column after equality, `IS NULL` lookups and ordered writes that stop at a limit. |
| P12 | In 0.1.6, more to do | [Share merge memory](07-storage-engine.md#memory-for-a-merge), [pace catch-up](07-storage-engine.md#keeping-the-log-after-a-snapshot) and allow [return heartbeats](16-read-lease.md#heartbeats-during-a-large-transfer) during long transfers. |
| P14 | In 0.1.6, more to do | Eligible short reads run on the [leader's MySQL connection thread](10-mysql-protocol.md#who-runs-a-select). |
| P15 | In 0.1.6, more to do | Use jemalloc on GNU/Linux builds without allocation tracing. |

## Built

The following tables track the parts already shipped and related open
work. A version applies only to the scope named on its row.

| Id | State | Foundation |
|---|---|---|
| B1 | Done in 0.1.0 | [Elections, witnesses, durability levels and snapshots](02-write-path.md). |
| B2 | Done in 0.1.0 | [Versioned storage](07-storage-engine.md), levels, compression, Bloom filters and block cache. |
| B3 | Done in 0.1.0 | [Restore a mysqldump](08-sql-and-restore.md#7-bulk-load) and compare row counts and content. |
| B4 | Done in 0.1.0 | Tables, joins, subqueries, derived tables, grouping, unions and foreign keys. |
| B4a | Done in 0.1.0 | Collation weights for comparison and text keys. |
| B4b | Done in 0.1.0 | Writes with strict mode off. |
| B4c | Done in 0.1.0 | Restart and voting rules for clean stops, crashed data nodes and witnesses. |
| B5 | Done in 0.1.0 | [MySQL protocol](10-mysql-protocol.md), prepared statements and [transactions](04-concurrency.md). |
| B6 | Done in 0.1.0 | Accounts, password login and table grants. |
| B7 | Done in 0.1.0 | Shared CPU and memory budgets for reads and their helpers. |
| B8 | Done in 0.1.0 | Web console, `nadb top` and driver checks. |
| B9 | Done in 0.1.5 | [Companion files](07-storage-engine.md#rows-without-their-long-values-beside-the-table) for reads that leave out large values. |

## M — MySQL compatibility

See the [protocol guide](10-mysql-protocol.md) for accepted syntax and
differences from MySQL. [Comparison tools](../compat/README.md) show
how individual features were checked.

| Id | State | Scope |
|---|---|---|
| M1.1 | Done in 0.1.0 | `HAVING` without `GROUP BY`. |
| M1.2 | Done in 0.1.0 | Compare and order `TIME` values by time. |
| M1.3 | Done in 0.1.0 | `COLLATE` on an expression. |
| M1.4 | Done in 0.1.0 | Decimal results for exact arithmetic, rounding and averages. |
| M1.5 | Done in 0.1.0 | Casts to DATE, DATETIME and JSON. |
| M1.6 | Done in 0.1.0 | Session variables named with `@`. |
| M2.1 | Done in 0.1.0 | JSON paths, extraction and modification. |
| M2.2 | Done in 0.1.0 | Joined updates and deletes. |
| M2.3 | Done in 0.1.0 | Ranking, offsets and aggregates over windows. |
| M2.4 | Done in 0.1.0 | Named locks and `DO`. |
| M2.5 | Done in 0.1.0 | Views, definitions and restore. |
| M2.6 | Done in 0.1.0 | Locking reads, `NOWAIT` and `SKIP LOCKED`. |
| M3.1 | Done in 0.1.0 | Insert or create a table from a query. |
| M3.2 | Done in 0.1.0 | Common table expressions, including recursion. |
| M3.3 | Done in 0.1.0 | Right joins and regular expressions. |
| M3.4 | Done in 0.1.0 | Numeric, text, encoding and aggregate functions. |
| M3.5 | Done in 0.1.0 | Truncate and rename tables. |
| M3.6 | Done in 0.1.0 | Traditional tabular query plans. |
| M3.7 | Done in 0.1.0 | Empty insert lists, default checks, foreign key indexes and copying ALTER in parts. |
| M3.7 | Open | Infer recursive text widths from table columns and support possessive quantifiers in regular expressions. |
| M3.8 | Done in 0.1.0 | Enforced checks, read-only transactions and session SQL modes. |
| M4.1 | Done in 0.1.0 | Compare generated statements with MySQL. |
| M4.2 | Done in 0.1.0 | Driver and feature checks in `compat/check.js`. |
| M4.3 | Done in 0.1.0 | Run migrations from an empty database in comparison tests. |
| M4.4 | Done in 0.1.0 | Compare schema metadata for columns, indexes and constraints. |
| M4.5 | Done in 0.1.1 | Compare totals for two builds in `scripts/not-worse.sh`. |
| M4.6 | Done in 0.1.2 | Make the public `sqllogictest` suite a build check. |
| M5.1 | Done in 0.1.0 | Bit aggregates, trigonometry and seeded random values. |
| M5.2 | Done in 0.1.0 | Row comparisons, `ANY`, `ALL`, `USING`, natural joins and `LATERAL`. |
| M5.2 | Done in 0.1.4 | Apply index hints when choosing keys. |
| M5.3 | Done in 0.1.0 | Temporary tables, hidden row IDs, expression indexes and `CREATE TABLE … LIKE`. |
| M5.3 | Open | Multi-valued keys and table partitioning. |
| M5.5 | In 0.1.8 | [`JSON_TABLE`](10-mysql-protocol.md#json_table). |
| M5.5 | In 0.1.8 | [`LOAD DATA INFILE`](10-mysql-protocol.md#load-data-infile) of the server's own files, from one folder. |
| M5.5 | Open | `LOAD XML` and spatial types. |
| M5.4 | Open | Stored functions that write. |
| M5.6 | Done in 0.1.0 | Named time zones and decimals up to 65 digits. |
| M5.7 | Done in 0.1.0 | Reuse subquery results where possible, query cancellation and warnings. |
| M5.7 | Done in 0.1.5 | Preserve constant conditions when reusing a keyed correlated subquery. |
| M5.8 | Done in 0.1.0 | Table maintenance statements and reporting the auto-increment counter. |
| M5.8 | Open | `EXPLAIN ANALYZE` and histograms. |
| M5.9 | Done in 0.1.0 | Feature inventory in `compat/features.js`. |
| M5.10 | Done in 0.1.0 | Invisible indexes, `DEFAULT(column)` and `SELECT … INTO @variable`. |
| M5.10 | Open | Global time zone changes and remaining differences in bound parameter types. |
| M6.1 | Done in 0.1.0 | [nadb check](12-check.md) for dumps, migrations and query logs. |
| M6.2 | Done in 0.1.0 | Run the same check beside a disposable MySQL server. |
| M6.3 | Done in 0.1.4 | [Sequelize integration tests](sequelize-v6-integration.md) beside MySQL. |
| M6.3 | Open | Run the upstream Prisma, Django, Laravel and Hibernate tests. |
| M6.4 | Open | Identify ambiguous conversions in writes and explain them in `nadb check`. |

## A — Access and encryption

See [access control](06-access-control.md) and [network roles](09-network-and-roles.md).

| Id | State | Scope |
|---|---|---|
| A1 | Done in 0.1.0 | Cluster key for peer and internal client ports. |
| A2 | Done in 0.1.0 | TLS for peers, commands, MySQL clients and the console. |
| A3 | Done in 0.1.0 | Restrict visible metadata according to grants. |
| A4 | Done in 0.1.0 | Row policies and signed tokens. |
| A5 | Done in 0.1.0 | Manage accounts, roles, grants and policies in the console. |
| A5 | Done in 0.1.5 | Protect the system database and refuse access after loss of the accounts. |
| A6 | Done in 0.1.0 | Prometheus metrics and a [Grafana dashboard](../monitoring/README.md). |
| A7 | Done in 0.1.3 | Report slow statements by shape, disk waits and main loop delays. |

## R — Recovery and reliability

| Id | State | Scope |
|---|---|---|
| R1 | Done in 0.1.0 | [Power cuts and disk errors](00-testing-charter.md) simulated from recorded file operations. |
| R1 | Open | Cut power to a running virtual machine. |
| R2 | Done in 0.1.0 | [Online backup](11-backup.md), verification and restore into an empty cluster. |
| R3 | Open | Add, remove or replace members without stopping the cluster. |
| R4 | Done in 0.1.3 | [Rolling upgrade](13-setup.md) with version and download checks. |
| R4 | Open | Make every incompatible stored definition detectable before a downgrade. |
| R5 | Open | Combine disk exhaustion, slow storage and packet loss on separate machines. |
| R6 | Done in 0.1.0 | Limit query workers and handle thread creation failures. |
| R7 | Done in 0.1.0 | Release transaction locks when a forwarding node loses its connection. |
| R8 | Done in 0.1.2 | Include the [Jepsen tests](../jepsen/README.md) in the repository. |
| R8 | Open | Multi-host runs with clock faults and a final check of all touched rows after recovery. |
| R9 | Done in 0.1.0 | [Leader read leases and majority proofs](16-read-lease.md). |
| R9 | Open | Serve current SQL reads on data followers without forwarding to the leader. |
| R10 | Done in 0.1.0 | Detect log damage below the recorded sync boundary. The final batch can be ambiguous if the mark did not reach disk. |
| R10 | Done in 0.1.5 | Reduce restart work after a torn large log record. |
| R11 | Done in 0.1.3 | Publish [first](mutants/core-20261229.md), [second](mutants/core-20261230.md) and [client answer](mutants/answer-20261231.md) fault trials. |
| R11 | Open | Measure test coverage, fuzz file and network parsers and extend fault tests to SQL. |
| R12 | Done in 0.1.0 | Report the serving node, term and applied index where known. |
| R13 | Open | Separate replication, transaction and reply handling in the main loop. |
| R14 | Open | Regular checks of disk health and reporting of damaged blocks. |

## G — Getting started

| Id | State | Scope |
|---|---|---|
| G1 | Done in 0.1.0 | `nadb try` for a local cluster and `nadb install` for systemd. |
| G2 | Done in 0.1.0 | `nadb setup` over SSH. |
| G3 | Done in 0.1.0 | Browser setup with `nadb setup --web`. |
| G4 | Open | Repeat a full installation on fresh virtual machines. |

## S — Migration

| Id | State | Scope |
|---|---|---|
| S3 | Open | Start from a MySQL backup and replay its binary log up to cutover. |

## H — Sites and maintenance

| Id | State | Scope |
|---|---|---|
| H1 | Done in 0.1.0 | Show CPU and network costs per node. |
| H2 | Open | Copy data to a non-voting member. Requires R3. |
| H4 | Open | Switch voter sets for maintenance and restore them afterwards. Requires R3. |
| H5 | Open | Compress replication traffic over slow links. |
| H6 | Open | Test loss and return of a whole site while clients keep writing. |

## P — Speed

| Id | State | Scope |
|---|---|---|
| P1 | Done in 0.1.0 | Parallel filtering and grouping. |
| P2 | Done in 0.1.5 | Reuse blocks and read ahead on ranges. Reduce allocations for integer group keys. |
| P2 | Open | Reduce CPU per scanned row on narrow tables. |
| P3 | Done in 0.1.0 | Overlap writes by key while earlier changes wait for confirmation. |
| P3 | Open | Reduce repeated scans when concurrent writes search the same table. |
| P4 | Done in 0.1.0 | Parallel joins and choosing the starting table. |
| P5 | Done in 0.1.0 | Seek to group boundaries for eligible minima and maxima. |
| P6 | Open | Parallel reads within transactions. |
| P7 | In work | Lower the CPU cost of a small statement. [Less is prepared again](10-mysql-protocol.md#what-is-not-prepared-again) for each one. In a transaction an `UPDATE` by key [runs on its connection's thread](02-write-path.md#a-statement-tried-by-its-connection), outside one too while the main loop is busy. Foreign keys of other tables [no longer cost a write much](02-write-path.md#what-the-main-loop-leaves-out-of-a-small-statement). Next: index choice, and rows listed by a secondary index. |
| P8 | Open | Reduce the longest waits for heavily contested rows. |
| P9 | Open | Attribute stalls to checkpoints, compaction and log cleaning in metrics. |
| P10 | Open | Allow writes throughout a table rewrite. Today a copying ALTER holds back writes to that table. |
| P11 | Done in 0.1.2 | Read the arms of an OR using different keys. |
| P11 | Done in 0.1.5 | Use keys for null-safe equality and compare keys serving the same ordering. |
| P11 | In work | [Covering ranges](08-sql-and-restore.md#planner) for projections and aggregates on one table, including overlapping ranges and primary key columns. EXPLAIN accounts for transaction tracking and the memory estimate for OR ranges. |
| P12 | In work | Reduce long main loop turns during table copies and large inserts. An `UPDATE` or `DELETE` of very many rows [no longer does its work there](02-write-path.md#a-statement-that-changes-very-many-rows). |
| P13 | Open | Resolve more uncertain restore replies where the stored rows already match. |
| P14 | Open | Extend the short read path to transactions and forwarded reads. |
| P15 | Open | Verify allocator behaviour on ARM and under tight address-space limits. |

## Later, not planned

Automatic placement across sites, offline synchronization, a separate
vault role, splitting a table across consensus groups and a formal model
have no scheduled release.
