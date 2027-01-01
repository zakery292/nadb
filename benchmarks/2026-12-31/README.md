# Interim test results from the 48-hour test

**15 of 48 hours.** 31 December 2026 20:43 to 1 January 2027 11:50 UTC, 1,816 readings. The test ends on 2 January at 21:00 UTC; this page then gets the whole run.

nadb and MySQL get the same load at the same time. Both kept up with it. **MySQL answered faster and needed about a third of the processor time.** nadb wrote everything to three machines, MySQL to one.

![Statements per second, latency, disk reads and blocks found in memory, nadb and MySQL over 15 hours](overview.svg)

[The readings](samples.csv) · [the sums](summarize.py) · [the chart](chart.py)

## After the upgrade to 0.1.5

1 January, 05:09 to 11:50 UTC, 804 readings 30 seconds apart. Each number is their mean; a percentile is the mean of the percentiles of the single readings, not one over all statements.

| | MySQL 8.0.46 | nadb 0.1.5 |
|---|---:|---:|
| Statements per second | 404.8 | 400.2 |
| Half of the statements answered within (p50) | 0.41 ms | 3.32 ms |
| 95 % within (p95) | 5.0 ms | 24.8 ms |
| 99 % within (p99) | 42.1 ms | 99.0 ms |
| Statements over one second, of 10,000 | 0.77 | 1.38 |
| **Processors used by the database itself** (2 allowed) | **about 0.4** | **about 1.1** |
| Whole machine busy, application included | 75.7 % | 87.3 % |
| Blocks found in memory | 99.6 % | 96.4 % |
| Read from disk, whole machine | 3.71 MB/s | 2.84 MB/s |
| Written to disk, whole machine | 6.10 MB/s | 2.46 MB/s |

The processors of the database are hourly figures from its own counters. nadb's are those of the leading node; its two other nodes are on other machines and are not in the table.

Whole page requests of the application, 10:55 to 11:55 UTC, in the middle and at 95 %:

| | MySQL | nadb |
|---|---:|---:|
| List | 80 / 390 ms | 213 / 804 ms |
| One item | 44 / 202 ms | 116 / 412 ms |
| Live data | 26 / 127 ms | 63 / 248 ms |
| History of a day | 40 / 231 ms | 105 / 414 ms |
| History of a month | 133 / 764 ms | 201 / 765 ms |
| History of a year | 167 / 808 ms | 231 / 881 ms |

## Before and after

The same load was sent before and after. Between 00:00 and 04:00 UTC both databases had more statements, so two stretches of 0.1.4 stand here. Two things changed besides the version: nadb's data was older and larger after the upgrade, and MySQL's cache was made smaller at 01:26.

| nadb | 0.1.4, 22:00–24:00 | 0.1.4, 01:30–04:38 | 0.1.5, 05:09–11:50 |
|---|---:|---:|---:|
| Statements per second | 413.7 | 437.0 | 400.2 |
| p50 | 9.1 ms | 17.3 ms | 3.3 ms |
| p95 | 85.9 ms | 167.9 ms | 24.8 ms |
| p99 | 428 ms | 627 ms | 99 ms |
| Statements over one second, of 10,000 | 44.4 | 55.0 | 1.4 |
| Blocks found in memory | 88.5 % | 85.1 % | 96.4 % |
| Read from disk, whole machine | 9.26 MB/s | 8.53 MB/s | 2.84 MB/s |

## Load

Each database serves its own full copy of one web application that takes in device messages. Both copies get the same, at the same time:

- **Messages:** about 1,030 a second from 729 simulated devices. None was missed on either side.
- **People:** 400 at once, from 1,367 accounts: signing in, lists, single items, live data, history by day, month and year, some writes. About 125,000 page requests an hour for each side.
- **In the background:** a calculation for each of about 510 customers every 10 minutes, hourly forecasts, model training at night.
- **Connections:** 45 to 80 to each database.

It is the load of ONE application. It does not show how many statements either database can do at most, and says little about other programs. Public benchmarks will stand beside it.

## Machines

| | MySQL | nadb, leading node |
|---|---|---|
| Machine | virtual (KVM), on the same physical host as the other | the same |
| Processor | 8 of Intel Xeon E5-2690 v3, 2.60 GHz | the same |
| Memory | 16 GB, no swap | the same |
| Disk | 150 GB, ext4, on one RAID 1 pair of spinning disks that both share (PERC H730) | the same |
| System | Ubuntu 24.04.5, kernel 6.8 | the same |
| The database may use | 2 processors, 4 GiB | 2 processors, 4 GiB |
| Cache | 2 GB (2.5 GB until 01:26) | 2 GB |
| Also on the machine | the whole application with its message broker and its own cache | the same |

nadb's second data node: Intel Core i5-13500, 10 GB of memory, NVMe disk, nadb limited to 2 processors and 4 GiB. Its witness, which keeps no rows: Xeon E5-2690 v3, 2 GB, nadb limited to 1 processor and 512 MiB. Both are containers on hosts of their own. The load comes from a further machine.

**MySQL 8.0.46:** one server without a replica, each commit flushed to disk (`innodb_flush_log_at_trx_commit=1`, `sync_binlog=1`, binary log on), `innodb_io_capacity=200`, redo log 100 MB. Apart from the cache these are nearly the standard values; somebody who knows MySQL well could probably get more out of it.

**nadb:** three nodes, safety of writes at [`default`](../../docs/02-write-path.md): a write survives the loss of one machine, and two failures within moments can cost the last ones. MySQL as set up here keeps its writes through a power cut, but stands still, or loses them, when its one machine or disk is lost. The two are not equally safe in the same way.

## Read this before you compare

- This is MySQL **8.0.46**, the version the application uses. nadb is otherwise compared with MySQL 9.7.4.
- nadb 0.1.5 here is the build of the night of 1 January (commit `33061757`, SHA-256 `659b3454…`). The [published 0.1.5](https://github.com/zakery292/nadb/releases/tag/v0.1.5) has two more repairs; they have not been measured here. Before it ran a release candidate of 0.1.4.
- From 04:38 to 05:08 nadb was upgraded node by node, and another node led until 05:08. The tables leave this time out, the chart shows it in grey.
- MySQL's times and its statements over one second were only recorded from 00:15 on.
- The physical host carries other virtual machines too. One outside job at 03:46 slowed both sides.
- The two databases may count some commands differently.

## Check the numbers

`python3 benchmarks/2026-12-31/summarize.py` works out the means from the readings, `python3 benchmarks/2026-12-31/chart.py` draws the chart. Both need nothing but Python. The times of the pages and the processors of the databases come from other records of the test and are not in the readings.

[Back to the project](../../README.md)
