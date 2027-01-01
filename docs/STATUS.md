# Where we are

**0.1.6 is the newest release.** Its tag is `v0.1.6`. 0.1.5 was
published on 1 January 2027. See the [roadmap](ROADMAP.md#next) for
work still open and the [testing charter](00-testing-charter.md) for
what decides a pass. The SQL reference is MySQL 9.7.4.

The measurements below compare particular changes. Each row applies to
the setup in that test. They do not give an overall speed for a release.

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
