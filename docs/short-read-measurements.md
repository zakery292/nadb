# Short reads under load

[Giving connections turns](10-mysql-protocol.md#many-short-reads-at-once)
reduced some of the longest waits. It did **not** keep all the gains
for point reads or bring every p95 and p99 back to where it was before
connections started doing their own reads.

The [number of turns now follows the loop's waiting](#order-and-number-of-turns),
which got more of both. The sections between here and there are about the
fixed number that came before.

## Where the time went

Both reads and writes waited. In the mixed workload with 150% of a CPU,
the biggest rise in p99 was for point reads. The loop was often ready
to run and waiting for a CPU. For reads sent to the loop, the longer
wait on average was **after** it dispatched the work.

A separate run with counters in `93855f02` gave the following figures.

- Of 17,481 direct read attempts, 64.8% got a place, 26.0% found the shelf
  empty and 9.2% could not enter the read queue directly. A write takes
  the old view off the shelf. Most refusals at the queue were due to
  earlier work waiting. There were 86 failed tries including those
  handed back by the loop. Few reads had to start over.
- The loop spent 67% of elapsed time waiting for a CPU according to
  Linux `schedstat`, the counter used for
  `nadb_loop_cpu_wait_seconds_total`. Reads reaching the loop took
  1.03 ms on average to get there, updates 0.88 ms. Dispatched reads
  waited 14.5 ms on average to start. At 40% these three figures were
  5.28, 5.22 and 56.1 ms.
- There were no block cache lookups in this sample. Six of 26,530
  attempts to lock the shelf had to wait, for 2 µs in all. On the read
  queue (`Line`), 45 of 41,221 had to wait, for 255 ms in all.
- With only 50-row ranges, 99.5% of attempts got a place directly and
  none failed. Yet 161 of 41,440 locks on the read queue accumulated
  8.42 seconds of waiting in about 3.5 seconds. Waits overlap and
  include time off CPU. These totals measure elapsed
  time from the caller’s point of view.

## How to read the figures

One data node per release build and round, 3 GiB memory limit, 512 MiB
cache. The client used mysql2 on separate logical CPUs. Each connection
issued one statement at a time against 20,000 items and 250 owners.
Each sample had 850 ms to warm up, then four seconds of statement
starts. The client waited for all replies and checked row counts. The
mix was 50% lookups by primary key, 20% ranges of 50 rows, 20% joins
to one owner and 10% updates of one item.

The columns are **Before** (`6fea7fb2`), **Short** (`66c401c0`, reads
on the connection thread), **Main** (`93855f02`, includes the allocator
change) and **Turns** (`57391ea2`, includes the change to how stalled
reads are counted). Each number is the median of three rounds. Build
order was Before, Turns, Main, Short in rounds one and three, reversed
in round two. The single-CPU and lighter runs omitted Short.

- **150%** and **40%** used four logical CPUs with aggregate systemd
  quotas and periods of 2 and 10 ms respectively. These measure the
  effects of a shared CPU allowance. The host had other work running.
  No run here had four dedicated cores.
- **One** used one logical CPU. **Busy** added a process on that CPU
  with its own 90% quota and a 10 ms period. The two loads ran in the
  opposite order in round two.

The competing process used a median 89.8% of the CPU. CPU cost uses
the server's cgroup CPU time in the four-second interval divided by the
number of starts. This is an estimate, particularly for Busy, where
some requests ran well past the end of the interval.

## 100 connections

The three latency numbers in each cell are p50/p95/p99 in milliseconds.
The last column gives CPU time in microseconds per statement in build
order from left to right.

| CPU | Test | Before | Short | Main | Turns | CPU µs per statement |
|---|---|---:|---:|---:|---:|---:|
| 150% | Point | 12.8/21.2/29.6 | 12.7/31.8/50.3 | 6.6/26.2/59.9 | 15.1/24.3/28.2 | 192/167/143/167 |
| 150% | Range | 25.0/54.7/80.8 | 20.9/54.7/107.2 | 9.1/46.5/86.6 | 21.6/29.7/36.8 | 424/312/222/252 |
| 150% | Join | 16.4/38.4/58.0 | 18.0/50.1/82.9 | 15.1/35.0/52.7 | 19.5/26.0/29.7 | 275/266/215/240 |
| 150% | Mix | 17.6/36.8/50.6 | 8.7/77.4/105.0 | 7.9/59.7/84.0 | 18.7/35.1/50.8 | 265/243/209/235 |
| 40% | Point | 56.3/99.8/129.5 | 21.1/159.8/277.3 | 18.9/139.9/376.1 | 51.7/78.2/97.9 | 230/179/168/194 |
| 40% | Range | 100.7/240.4/394.6 | 56.0/299.8/480.9 | 46.2/208.9/334.5 | 80.2/108.2/129.5 | 476/361/273/299 |
| 40% | Join | 60.4/178.2/307.7 | 43.7/242.3/416.7 | 41.3/186.3/268.7 | 78.6/106.4/130.4 | 298/289/251/296 |
| 40% | Mix | 71.4/157.3/214.0 | 26.1/263.6/378.9 | 24.6/225.0/329.0 | 62.0/173.4/249.8 | 308/260/230/263 |
| One | Point | 19.1/26.2/33.1 | — | 14.3/22.0/37.2 | 13.2/18.7/28.8 | 197/—/137/138 |
| One | Range | 31.2/89.1/135.8 | — | 21.1/30.6/39.0 | 21.5/28.6/44.6 | 389/—/210/223 |
| One | Join | 18.9/56.0/99.0 | — | 19.8/33.7/57.2 | 19.4/26.1/34.4 | 236/—/209/203 |
| One | Mix | 28.0/50.7/64.2 | — | 6.8/103.4/132.8 | 7.5/89.6/116.4 | 248/—/202/190 |
| Busy | Point | 241.6/299.6/320.2 | — | 158.2/340.1/499.2 | 139.9/219.7/290.4 | 241/—/180/148 |
| Busy | Range | 369.7/960.0/1310.7 | — | 230.2/419.2/560.3 | 229.7/348.8/539.7 | 466/—/274/236 |
| Busy | Join | 280.0/674.1/991.2 | — | 233.5/469.9/689.6 | 239.0/309.9/379.9 | 336/—/263/245 |
| Busy | Mix | 410.2/649.8/1020.3 | — | 100.0/1069.7/1329.0 | 89.8/930.4/1190.7 | 331/—/276/247 |

At 150% the three mixed p99s were 47.6, 50.6 and 58.3 ms for Before
and 50.8, 49.5 and 110.4 ms for Turns. The last round of Turns used
only 85% of one CPU in the mix. On point reads the median CPU use
across rounds was 141% for Before, 146% for Main and 105% for Turns.
Median throughput was 7,443, 10,206 and 6,314 lookups per second
respectively. The lower CPU cost per lookup than Before did not make
up for the loss of parallel work. Three rounds on this host cannot
separate the cost of waiting for a turn from variation in CPU supply.

## Which statements waited in the mix

At 150%, p50/p95/p99 in milliseconds by statement kind were as follows.

| In the mix | Before | Short | Main | Turns |
|---|---:|---:|---:|---:|
| Point | 22.1/39.4/51.6 | 10.2/89.6/111.4 | 9.0/70.4/91.3 | 19.7/38.6/55.5 |
| Range | 12.7/33.6/47.7 | 7.4/31.4/54.8 | 6.4/25.9/50.0 | 18.8/30.9/47.0 |
| Join | 12.5/32.1/49.1 | 7.2/30.6/55.1 | 6.3/25.2/48.8 | 18.7/30.9/45.6 |
| Update | 14.5/35.0/46.9 | 14.9/59.6/83.7 | 11.6/39.5/63.1 | 5.3/29.7/45.8 |

The other runs also show the difference between a workload of just
point reads and a point read competing with updates. These are p99
in milliseconds within the mix.

| CPU | Build | Point | Range | Join | Update |
|---|---|---:|---:|---:|---:|
| 40% | Before | 209.1 | 220.2 | 212.1 | 199.6 |
| 40% | Main | 360.4 | 256.0 | 218.4 | 314.9 |
| 40% | Turns | 250.0 | 230.5 | 220.6 | 229.1 |
| One | Before | 77.7 | 47.5 | 49.2 | 46.3 |
| One | Main | 139.0 | 69.2 | 68.2 | 67.7 |
| One | Turns | 123.5 | 66.0 | 62.6 | 62.7 |
| Busy | Before | 1060.7 | 589.5 | 619.0 | 609.4 |
| Busy | Main | 1389.8 | 1079.9 | 981.1 | 1129.5 |
| Busy | Turns | 1311.1 | 1088.1 | 939.8 | 984.0 |

## Fewer connections

Point reads at 150%. Each cell gives p50/p95/p99 in milliseconds,
then server CPU time in microseconds per lookup.

| Connections | Before | Main | Turns |
|---|---:|---:|---:|
| 1 | 0.280/1.196/3.344, 208 µs | 0.202/0.588/2.747, 133 µs | 0.196/0.495/2.506, 129 µs |
| 8 | 1.003/4.080/5.816, 192 µs | 0.607/2.995/5.305, 129 µs | 0.575/2.825/5.867, 126 µs |
| 32 | 4.233/11.032/18.646, 180 µs | 1.960/9.115/18.084, 130 µs | 3.227/7.631/13.123, 142 µs |

At one and eight connections, Turns kept the lower median and CPU
cost seen on Main. At 32 connections it lost part of both gains.

## Checks on the read path

The test of a stalled read failed before the change and passed after
it. It sleeps past the 200 ms deadline and checks that the shape stays
eligible for later attempts. The queue test checks order and removal
on timeout. The existing wake-up test passed under ordinary load and
[failed with a competitor on the same CPU](known-faults.md#open-sql-and-restore).

In the stale-read test, three rounds each of freezing the leader,
cutting its links and cutting each direction separately gave 732 reads
on connections to the former leader after a confirmed write. None
returned stale data. There were 44 errors or missing replies.

## Order and number of turns

A second series, on another machine than the one above. It was fully loaded
by other programs all the time, so only figures of one table can be compared
with each other. Before, Main and Turns are as above; **Now** has up to 16
turns, fewer the longer the loop waits for a CPU, and runs lookups by key that
come back from the loop on their connection's thread. All builds ran at once
and took the load by turns, 2 to 2.5 s each, in another order every round;
the medians of three or four rounds are shown. Two servers of the same build
(Before) differed by up to 8% in p50, 17% in p95 and 24% in p99 of a whole
load, and by up to a third for one kind of statement in it.

Two loads are new. **Writes**: half updates and inserts, the rest lookups and
joins. **Sums**: one statement in five groups 600 rows, the others are lookups.
150% of a CPU, 100 connections, p50/p95/p99 in milliseconds and CPU in
microseconds per statement:

| Test | Before | Main | Turns | Now | CPU µs |
|---|---:|---:|---:|---:|---:|
| Point | 14.0/23.3/30.9 | 7.3/26.8/48.6 | 13.0/19.2/22.8 | 12.0/21.0/27.9 | 203/143/169/167 |
| Range | 27.8/55.1/76.3 | 11.9/40.9/74.0 | 20.8/27.9/32.8 | 18.7/28.9/36.9 | 449/232/260/262 |
| Join | 16.4/37.3/56.7 | 10.3/39.9/73.3 | 18.0/24.7/28.0 | 16.4/27.2/35.5 | 270/213/241/242 |
| Mix | 18.9/37.8/49.4 | 9.4/46.9/69.4 | 17.3/31.5/42.9 | 17.5/31.7/44.4 | 278/213/233/237 |
| – its lookups | 24.2/40.1/51.9 | 9.9/54.8/75.3 | 18.1/33.2/46.4 | 17.9/31.0/43.2 | |
| – its updates | 15.5/39.1/48.7 | 16.2/45.8/61.2 | 4.7/31.0/42.0 | 7.0/31.1/44.1 | |
| Writes | 14.8/29.1/36.8 | 11.7/27.0/36.1 | 12.3/29.1/41.3 | 12.1/27.9/38.2 | 214/177/182/180 |
| – its joins | 10.0/21.8/28.9 | 6.8/19.2/30.1 | 7.1/21.9/35.2 | 7.4/24.1/36.5 | |
| Sums, lookups | 6.2/20.6/30.1 | 1.0/5.4/8.1 | 27.9/36.0/40.3 | 27.4/41.1/51.4 | |
| Sums, groups | 123/206/216 | 149/166/176 | 30.1/39.1/43.9 | 32.5/50.9/61.0 | |

Fewer connections, lookups only. (Measured one commit earlier: reads that came
back from the loop waited for a turn too.)

| Connections | Before | Main | Turns | Now | CPU µs |
|---|---:|---:|---:|---:|---:|
| 1 | 0.3/1.6/3.9 | 0.2/1.1/2.9 | 0.2/1.0/2.9 | 0.2/1.1/3.0 | 226/145/144/138 |
| 8 | 1.2/3.9/6.4 | 0.6/3.3/5.9 | 0.6/3.0/5.1 | 0.6/2.9/5.0 | 196/129/129/132 |
| 32 | 5.3/12.9/21.6 | 2.7/7.8/12.5 | 3.9/8.7/13.8 | 2.7/8.7/14.3 | 194/136/143/135 |

Less CPU, 100 connections:

| CPU | Test | Before | Turns | Now |
|---|---|---:|---:|---:|
| 40% | Point | 45.2/91.2/120.7 | 54.1/64.3/69.7 | 49.9/63.9/74.7 |
| 40% | Mix | 64.9/141.1/194.8 | 70.5/119.7/151.2 | 70.6/115.8/150.3 |
| 40% | Writes | 50.6/104.9/134.8 | 49.1/109.8/148.3 | 49.0/105.0/149.7 |
| One, 90% | Point | 21.6/25.3/26.9 | 16.1/18.5/19.9 | 16.4/18.7/20.7 |
| One, 90% | Mix | 34.2/58.2/66.6 | 23.4/38.6/105.5 | 24.1/33.7/43.9 |
| One, 90% | Writes | 5.7/62.3/72.1 | 4.6/76.0/83.8 | 17.4/33.7/39.7 |
| One, 90% | – its updates | 2.9/11.4/46.5 | 4.4/14.8/52.2 | 26.8/34.8/40.0 |

What it says:

- **The tail of the mix was mostly not about turns.** While 16 reads were
  running, a lookup by key that had to ask the loop stood in a line for two
  threads. Those two got a CPU as seldom as each of the hundred connections.
  In an early trial on Main, letting the connection run it took p95 of these
  lookups from 65 to 36 ms, with any number of turns.
- **Few turns leave CPU unused on a busy machine.** With four of them the
  server used 125% of its 150% for lookups, Main 147%. That, and a wake for
  each wait, is what a lookup lost.
- **The order gives no more.** Each connection waits for its answer, so the
  mean is the number of connections through the throughput, whatever the
  order. Newest first with an age limit of 2.2 times the mean wait gave a p50
  of 5 to 7 ms for lookups in two trials of two rounds, and a p95 of 43 to 52 ms where Before had 32 to
  37. Cheapest first, by the CPU its shape took lately and with an age limit,
  made no difference in the mix; among the sums it made the tails of both
  kinds longer than first come, first served.

What is not reached: with 100 connections a lookup has neither the p50 nor the
CPU of Main. And lookups beside dear statements wait as long as those do;
Before they waited less, and the dear ones four times as long.
