# Where we are

**0.1.8 is the newest release.** Its tag is `v0.1.8`. 0.1.7 was
published on 2 January 2027. See the [roadmap](ROADMAP.md#next) for
work still open and the [testing charter](00-testing-charter.md) for
what decides a pass. The SQL reference is MySQL 9.7.4.

The measurements below compare particular changes. Each row applies to
the setup in that test. They do not give an overall speed for a release.

## 0.1.8 beside 0.1.7 and MySQL 9.7.4

2 January 2027, published 0.1.7, 0.1.8 (commit `5e224a61`; the release also has the [foreign-key saving](02-write-path.md#what-the-main-loop-leaves-out-of-a-small-statement), which these tables do not touch) and MySQL 9.7.4.
Set up as for the table below; the same table files for both versions, statements as text, medians of three runs of 13 s. Other benchmarks ran on the same machine and disk, so single
figures are uncertain: in all 24 write loads 0.1.8 had the higher median, and in none was it slower by more than the runs differ.

**Writes**, each second (transactions, or single updates by key):

| Load | Connections | 0.1.7 | 0.1.8 | MySQL 9.7.4 |
|---|---:|---:|---:|---:|
| UPDATE of a plain column | 1 | 252 | 349 | 174 |
| UPDATE of a plain column | 16 | 1,837 | 3,299 | 1,499 |
| UPDATE of a plain column | 64 | 7,097 | 10,868 | 3,392 |
| UPDATE of an indexed column | 64 | 6,435 | 9,446 | 2,225 |
| Writes only, 6 in each transaction | 16 | 458 | 818 | 591 |
| Writes only, 6 in each transaction | 100 | 2,190 | 3,138 | 3,653 |
| Reads and writes | 16 | 489 | 777 | 695 |
| Reads and writes | 100 | 1,493 | 1,768 | 2,238 |

MySQL needed less processor time for each statement in all of them.

**Reads**, 0.1.8 beside 0.1.7 only, four runs of 10 s in turns: no difference beyond the spread of the runs. Medians at 16 connections: one row by its key as text 7 % fewer a second, prepared 5 % more;
counts over short ranges 8 and 11 % more; read-only transactions level as text and 7 % more prepared.

## 0.1.7 beside 0.1.6 and MySQL 9.7.4

2 January 2027, published 0.1.6, 0.1.7 (commit `9af2f642`) and MySQL 9.7.4. Three nodes of nadb shared four CPUs and one NVMe disk;
MySQL, one server, had four CPUs of the same kind alone. sysbench 1.0.20, ten tables of 100,000 rows, all in the cache (2 GiB), median of three
rounds of 20 seconds. The load program had CPUs of its own and was never short of them.

**Reads**, each second: statements for rows and counts, transactions of 16 queries for the others.

| Load | Connections | 0.1.6 | 0.1.7 | MySQL 9.7.4 | 0.1.7 beside MySQL |
|---|---:|---:|---:|---:|---:|
| One row by its key | 1 | 27,780 | 40,379 | 40,592 | 99 % |
| One row by its key | 16 | 103,439 | 161,893 | 160,748 | 101 % |
| One row by its key | 100 | 76,776 | 125,334 | 116,939 | 107 % |
| One row by its key, prepared | 1 | 26,840 | 38,261 | 46,738 | 82 % |
| One row by its key, prepared | 16 | 95,071 | 145,437 | 174,146 | 84 % |
| One row by its key, prepared | 100 | 71,642 | 115,101 | 122,944 | 94 % |
| Reads only, 16 queries in each transaction | 1 | 790 | 1,032 | 1,654 | 62 % |
| Reads only, 16 queries in each transaction | 16 | 2,923 | 3,965 | 6,427 | 62 % |
| Reads only, 16 queries in each transaction | 100 | 2,406 | 2,793 | 4,849 | 58 % |
| The same, prepared | 1 | 722 | 1,093 | 1,866 | 59 % |
| The same, prepared | 16 | 2,789 | 3,736 | 6,828 | 55 % |
| The same, prepared | 100 | 2,282 | 2,663 | 5,126 | 52 % |
| Count over ten short ranges | 1 | 110 | 1,514 | 1,619 | 94 % |
| Count over ten short ranges | 16 | 21,728 | 23,925 | 69,782 | 34 % |
| Count over ten short ranges | 100 | 15,564 | 20,844 | 64,391 | 32 % |
| The same, prepared | 1 | 110 | 1,459 | 1,522 | 96 % |
| The same, prepared | 16 | 21,248 | 23,412 | 81,602 | 29 % |
| The same, prepared | 100 | 15,090 | 20,395 | 74,273 | 27 % |

0.1.7 did more than 0.1.6 in all 18, and its slowest 1 % came sooner in all 18. MySQL's slowest 1 % still comes sooner with many connections: one row by
its key with 100 connections 1.4 ms, nadb 2.2 ms.

**Writes.** 0.1.7 waits for the disks of a majority, MySQL for its disk, 0.1.6 waited for memory on two machines. So 0.1.6 is no fair comparison here, and
the last column (`innodb_flush_log_at_trx_commit=2`, `sync_binlog=0`) promises less than 0.1.7 too. The three nodes shared the disk they wait for. Transactions each
second, for TPC-C new orders:

| Load | Connections | 0.1.6, from memory | 0.1.7 | MySQL 9.7.4 | MySQL, log written once a second |
|---|---:|---:|---:|---:|---:|
| Reads and writes, 20 in each transaction | 16 | 1,305 | 333 | 394 | 2,077 |
| Reads and writes, 20 in each transaction | 100 | 920 | 1,048 | 2,078 | 2,492 |
| Writes only, 6 in each transaction | 16 | 4,441 | 551 | 668 | 4,708 |
| Writes only, 6 in each transaction | 100 | 3,225 | 2,179 | 2,095 | 7,507 |
| TPC-C, two warehouses | 16 | 322 | 129 | 138 | 1,108 |
| TPC-C, two warehouses | 64 | 281 | 131 | 144 | 1,086 |

At the same promise nadb did 82 to 104 % of MySQL in five of the six, and half in the other (reads and writes, 100 connections). TPC-C was not checked for its answers.
On disks that confirm a flush at once the wait is small ([upgrading](known-faults.md#upgrading)).

## 0.1.5

The [repairs](known-faults.md#fixed-in-015) include a missed condition
in correlated subqueries, protection for the system database, a faster
restart after an interrupted log write and better key choice. Reads can
use a [smaller copy of a row](07-storage-engine.md#rows-without-their-long-values-beside-the-table)
when they need none of its long values.

The block cache now keeps more than the first block of a range. The
measurement recorded in `ab6ac2ba` counts **blocks read from files per
statement** before and after that change. The cache held 64 MiB. The
first three runs used three times as much data as the cache held.

| Read pattern | Before | After |
|---|---:|---:|
| Lookups and ranges | 0.383 | 0.258 |
| Frequently read rows change over time | 0.897 | 0.723 |
| Full scan alongside short reads | 3.357 | 3.016 |
| All data fits | 0.019 | 0.019 |

These are reads from table files. The operating system may already have
the bytes in memory.

## 0.1.6

It adds [triggers](14-triggers.md), [procedures](20-procedures.md),
[Boolean full-text search](19-fulltext.md), [empty databases](10-mysql-protocol.md#databases)
and [LOAD DATA LOCAL INFILE](10-mysql-protocol.md#load-data-local-infile).
The MySQL greeting and version queries report `9.7.4-nadb`. The console
shows node versions and adds SQL and login codes. Ordinary GNU/Linux builds
use jemalloc. Check [upgrade limits](known-faults.md#upgrading) before
using new definitions in a mixed cluster.

| Experiment | Before | After |
|---|---|---|
| [First confirmed insert after killing the leader](02-write-path.md#the-first-sql-statement-after-an-election), 220 ms per cold block | Two blocks on the main loop, median 2.642 s to confirmation | Zero blocks on the loop in three runs, median 2.048 s |
| [Six 30 MiB writers](16-read-lease.md#concurrent-30-mib-inserts), 1 Gbit/s links, two minutes | 0.1.4 entered 37 new terms. Longest small-write gap 9.488 s | `1a10b62e` entered none in the completed run. Longest gap 3.936 s |

Two other trials of `1a10b62e` with six and twelve writers ended when
the kernel killed the leader for lack of memory. See [the subsequent
snapshot and log replay tests](16-read-lease.md#replaying-the-log-after-a-large-copy).

### 0.1.5, 0.1.6 and MySQL on general loads

1 January 2027, published 0.1.5, 0.1.6 (`6616c532`) and MySQL 9.7.4. Three nodes of
nadb shared four CPUs; MySQL, one server, had four alone. NVMe disk, the tables
smaller than the cache, median of three rounds. sysbench 1.0.20 with ten tables, statements sent as text.

Each second: statements for rows by their key and counts, new orders for TPC-C,
transactions for the others.

| Load | Connections | 0.1.5 | 0.1.6 | MySQL 9.7.4 | MySQL, log written once a second |
|---|---:|---:|---:|---:|---:|
| One row by its key | 16 | 56,444 | 82,135 | 156,645 | – |
| One row by its key | 100 | 33,012 | 59,756 | 123,308 | – |
| Reads only, 16 queries in each transaction | 16 | 1,103 | 1,563 | 6,734 | – |
| Reads only, 16 queries in each transaction | 100 | 1,021 | 1,480 | 4,722 | – |
| Reads and writes, 20 in each transaction | 16 | 682 | 1,078 | 394 | 3,458 |
| Reads and writes, 20 in each transaction | 100 | 651 | 885 | 2,917 | 2,804 |
| Writes only, 6 in each transaction | 16 | 2,784 | 3,480 | 696 | 10,284 |
| Writes only, 6 in each transaction | 100 | 2,225 | 2,868 | 2,103 | 6,786 |
| Count over ten short ranges | 16 | 14,124 | 19,007 | 66,670 | – |
| Count over ten short ranges | 100 | 11,590 | 13,103 | 56,612 | – |
| TPC-C, two warehouses | 16 | 207 | 257 | 162 | 1,473 |
| TPC-C, two warehouses | 64 | 186 | 258 | 120 | 1,082 |

The slowest 1 % of the same took longer than this, in ms:

| Load | Connections | 0.1.5 | 0.1.6 | MySQL 9.7.4 | MySQL, log written once a second |
|---|---:|---:|---:|---:|---:|
| One row by its key | 16 | 0.8 | 0.4 | 0.2 | – |
| One row by its key | 100 | 3.8 | 11.4 | 1.5 | – |
| Reads only, 16 queries in each transaction | 16 | 22.3 | 16.1 | 3.6 | – |
| Reads only, 16 queries in each transaction | 100 | 116.8 | 94.1 | 33.1 | – |
| Reads and writes, 20 in each transaction | 16 | 35.6 | 23.9 | 176.7 | 30.8 |
| Reads and writes, 20 in each transaction | 100 | 207.8 | 170.5 | 92.4 | 132.5 |
| Writes only, 6 in each transaction | 16 | 11.9 | 6.9 | 114.7 | 16.1 |
| Writes only, 6 in each transaction | 100 | 71.8 | 52.9 | 267.4 | 147.6 |
| Count over ten short ranges | 16 | 3.9 | 2.4 | 0.5 | – |
| Count over ten short ranges | 100 | 16.4 | 20.7 | 4.0 | – |
| TPC-C, two warehouses | 16 | 113.2 | 88.1 | 121.6 | 26.2 |
| TPC-C, two warehouses | 64 | 671.1 | 486.5 | 906.0 | 184.5 |

The last column is `innodb_flush_log_at_trx_commit=2` and `sync_binlog=0`. It was
measured only where the load writes. What each setting keeps after a crash is different,
so neither column is the same promise as nadb's `default`.

0.1.6 did more than 0.1.5 in all 46 cells that were compared, with one node and with
three, by 5 to 81 %, and used less CPU for each statement. In six cells the slowest 1 %
came later, in every round: one row by its key with three nodes (64 connections 2.1 to
2.8 ms, 100 connections 3.8 to 11.4 ms), and the count over ranges with 64 and 100
connections, with one node and with three (26 to 41 % later). One row by its key with one node and
64 or 100 connections came 7 and 24 % later in the median, but not in every round.

### Short reads: more of them, and a later slowest 1 %

Since 0.1.6 a short read can run on the
[thread of its own connection](10-mysql-protocol.md#who-runs-a-select).
100 connections on four CPUs, a cache of 512 MiB that held everything, one
node. Statements each second, the median of three rounds:

| Load | Before (`6fea7fb2`) | With it (`93855f02`) | MySQL 9.7.4 |
|---|---:|---:|---:|
| One row by its key | 75,000 | 162,706 | 292,355 |
| A join of few rows | 51,228 | 82,645 | 220,406 |
| A range of 50 rows | 19,398 | 33,190 | 143,710 |
| Reads with 10 % updates | 41,953 | 64,784 | 90,880 |

The price is in the mixed load. The slowest 1 % took longer than this, in ms
(median of three rounds, run by themselves):

| Mixed load | Before (`6fea7fb2`) | With it (`66c401c0`) | MySQL 9.7.4 |
|---|---:|---:|---:|
| Reads, nothing else on the CPUs | 4.6 | 12.2 | 1.1 |
| Writes, nothing else on the CPUs | 4.4 | 6.0 | 39.8 |
| Reads, other programs take 90 % of the CPUs | 69 | 99 | 21 |
| Writes, other programs take 90 % of the CPUs | 70 | 169 | 90 |

The single rounds of the last row were 91 to 212 ms, and 58 to 80 ms before.

### Planned hand-over

In the [50-connection trial](16-read-lease.md#continuous-writes-after-the-repair)
on `17752da3`, 20 explicit `nadb hand-over` requests gave 20 leader
changes. The longest write gap was 30 ms and the longest read gap 41 ms.
There were no uncertain writes or failed reads.

Stopping with SIGTERM gave 18 and 17 changes in two runs of 20 stops.
The longest write gaps were 1,007 and 1,123 ms. The comparison on
`66c401c0` gave 19 changes and a gap of 1,546 ms. A restarted leader can
win again. In all three stop runs some writes had an uncertain outcome.

## Earlier releases

| Version | A measured change | Other results |
|---|---|---|
| [0.1.4](known-faults.md#fixed-in-014) | With a 20 ms delay per disk read, the longest write wait during cleanup of a dropped table fell from 9 s to under 300 ms. | With 32 clients on two CPUs, the 99th percentile of joins of 20 rows rose from 44 to 64 ms. |
| [0.1.3](known-faults.md#fixed-in-013) | With a 25 ms delay per disk read, the longest main loop turn fell from 2,112 ms to under 50 ms. | Five leader changes before, none after. |
| [0.1.2](known-faults.md#fixed-in-012) | On 23,208 prepared comparisons the count of statements that removed rows MySQL kept fell from 730 to 581. | Refusals of statements accepted by MySQL rose from 4,849 to 5,109. |
| [0.1.1](known-faults.md#fixed-in-011) | On 28,830 comparisons with literal values the count fell from 3,387 on `23450f3` to 243. | On a separate set of 26,646 prepared comparisons the count stayed at 1,982. |

The [generated comparisons](../compat/AI-GENERATED-QUERIES.md) are
historical totals. For current checks use [the public SQL suite and
nadb's tests](18-repeat-the-tests.md).
