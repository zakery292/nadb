# Jepsen tests for nadb

[Jepsen](https://github.com/jepsen-io/jepsen) runs nadb as three real
processes, each in its own network namespace of one Linux machine, breaks them
while clients work, and checks what the clients saw. The MySQL client and the
workloads `append`, `closed-predicate`, `mav` and `nonrepeatable-read` are
[jepsen-io/mysql](https://github.com/jepsen-io/mysql)'s, unchanged
(`vendor/mysql`, commit d198489). `set`, `bank` and `wr` are in
`src/jepsen/nadb/workloads.clj`.

## Running all of it

One x86_64 Linux machine with sudo that asks for no password, systemd, iproute2,
iptables, curl, git, python3, xz; 5 GB of free memory, 10 GB of disk, about two
and a half hours. For a published release of nadb:

    setsid nohup bin/all.sh v1.2.3 > all.log 2>&1 < /dev/null &

(`LISTS=smoke` before it: a few minutes, to see that it works on the machine.)
That fetches a JDK, Leiningen, MySQL 8.0 and the libraries into this folder
(`bin/setup.sh`: each program against a checksum), takes nadb's program from its
GitHub release (`bin/release.sh`: only if its checksum is the published one, the
tag is a commit of the public repository and GitHub's own run of the release
workflow built that commit), builds a test network out of network namespaces, runs
all lists in `tests/`, and packs `nadb-jepsen-DATE-COMMIT.tar.gz`. Its README says
which model each workload was checked against and what the known limits are
(`tests/READING.md`). `bin/down.sh` stops everything and takes the network away.
Nothing outside this folder is changed: the machine's own addresses, routes,
firewall and clock are not touched.

A commit that is no release: `bin/all.sh COMMIT` builds it here first
(`bin/commit.sh`; Rust is needed; `NADB_REPO=` a checkout or a bundle, if it is not on
GitHub). The manifests then say `:our-own-word`, as they do for the next:

A program of your own: a line in `bin/builds.tsv` (sha256, commit, how it was built)
and `bin/all.sh bin/nadb.NAME`. The manifests then say `:our-own-word`.

The folder has to be committed, for the manifests name a commit of it.

## On GitHub

`.github/workflows/jepsen.yml` runs the ten lists side by side on ten machines. `bin/judge.py` gives one answer for all of them:
red if a confirmed write is gone, a read was old, a run is missing, a lying client was not caught, or a check failed with anything but nadb's known
limits at `REPEATABLE READ` (`KNOWN` in `bin/judge.py`, by check): those are printed with every result and do not count.
Elle says `:unknown` when it runs out of time in its search for an example. At `READ COMMITTED` that counts as good if it was after a kind that this level
allows: that nothing forbidden is there it has checked completely before (`src/jepsen/nadb/settled.clj`; the summary still shows `:cycle-search-timeout`).
It runs once for each release, by hand on `main` before the version is tagged, and for a pull request that changes the consensus core
or the storage engine. Writes are confirmed at `instant` unless a run says `--durability default`.

## Single runs

    bin/setup.sh; bin/up.sh
    bin/use.sh bin/nadb.NAME
    bin/run.sh test -w append -i serializable --nemesis kill --time-limit 120
    bin/matrix.sh tests/healthy.txt      # a list of tests, one after the other

`bin/run.sh build` after a change of `project.clj`.

The nodes run with a key made for these tests (`cluster.key`, `nadb key new`);
the first account is made on a node over loopback (`bin/account.sh`), because
until there is one nadb refuses MySQL clients from other machines. `--no-key`
runs them with `--insecure-lan`.

One line for each run is added to `store/summary.tsv`; everything else (history,
Elle's explanations, the nodes' logs) is in `store/<test>/<time>/`, with
`manifest.edn`: which binary (sha256, commit; `bin/builds.tsv`, `bin/use.sh`),
which commit of this harness, all options, start and end. There is no seed: Jepsen
draws from the system's randomness. `bin/pack.sh` compresses finished runs.
12 clients unless `--concurrency` says otherwise. Runner and nodes together get 2.5 cores and 4 GB (`JN_CPU`, `JN_MEM`).

## Workloads (`-w`)

| | Clients do | Checked |
|---|---|---|
| `append` | transactions that append to lists and read them | Elle, at the level of `-i` or `--expected-consistency-model`; what became of every confirmed append |
| `wr` | transactions that write and read registers | the same |
| `linear` | single statements on one row, autocommit; slow readers keep their connections | Elle, strict-serializable whatever `-i` says; what became of every confirmed append |
| `set` | single inserts | what became of every confirmed insert |
| `closed-predicate` | transactions with predicates, inserts, deletes | Elle |
| `bank` | transfers and reads of all accounts | every read has the same sum; at `serializable` also none below zero (below it two withdrawals may both find enough, in MySQL as well: counted, `:balance`) |
| `bank-lock`, `bank-cond` | the same, withdrawing with SELECT ... FOR UPDATE, or with a condition in the UPDATE | the sum, and no balance below zero at any level |
| `mav`, `nonrepeatable-read` | reads around a write of their own | the second read fits the first |

"What became of": after the load every row is read through the Peacekeeper, the
other data node's port, the other data node when it leads, and again after all nodes
were killed and started (`src/jepsen/nadb/final.clj`). Three figures come of it
(`confirmed.clj`): never checked, old at first, absent. Old or absent makes a run
invalid. The nodes' data directories of a run that is not valid are kept in its
folder (`data-nodes.tar.xz`).

`-i`: `serializable`, `repeatable-read`, `read-committed`. Every connection of every
workload is set to it and asked for it; if one had another level the run is invalid
(`level.clj`). `--db mysql` runs the same against a single MySQL 8.0.
At `repeatable-read` `append`, `wr`, `closed-predicate`, `mav` and
`nonrepeatable-read` fail: nadb does not keep there what Elle calls repeatable read.
Two overlapping transactions can each act on what the other is changing (`G2-item`,
`lost-update`). A program that needs protection from this uses `serializable`, or
`SELECT ... FOR UPDATE`. Each of these checks failed in every full set so far: known limits, listed by name.

## Faults (`--nemesis`, several with commas)

`kill` (kill -9), `pause` (SIGSTOP), `partition` (one node alone, the
Peacekeeper alone, a ring in which each hears one other, one link cut;
`--partitions link,primaries,one,ring` chooses), or `asleep` alone: the Peacekeeper is
frozen until another leads, cut off, and woken. The Peacekeeper is the node that says so in the latest term; if there is none, there is
no fault. Who led, and what a node said of itself right before it was killed or
frozen, stands in the history (`:aims`: how many such faults met the node that led). `--kill-targets all` kills every node
at once: with `--durability default` the last confirmed writes may then be lost,
by design; with `instant` none may. Faults end 20 s before the clients do.
The clock is never touched: the namespaces share it with the machine. kill -9
does not test fsync either, for the kernel keeps what was written.

`--drop-acked 50` makes the client lie: it confirms every 50th pure write
without sending it; `--old-reads 50` makes that of `linear` answer with old values;
`--wrong-level read-committed` gives connections another isolation level than the run
says. Such runs have to be reported as invalid.

`planted/` has patches that build a fault into nadb itself: an answer before a majority
has the write, a log kept after a change of term, reads from a follower, reads without
proof of leading. `bin/plant.sh CHECKOUT` builds them (they fit commits dc39c24 and
da60c8d), `bin/planted.sh` runs each line of `tests/planted.txt` five times against each,
`bin/planted-table.py` says how often it was noticed (`planted/RESULTS.md`).

`tests/aimed.txt` has each fault aimed at the Peacekeeper, `tests/faults-single.txt` each alone at random nodes, `tests/faults-mixed.txt` all
together, `tests/by-design.txt` both data nodes killed at once. `:gap` in
`results.edn` reports the longest stretch without any
confirmed operation and without a confirmed write. Both span the load from start to
end. See `:after-the-load` for later completions. The third clock runs from the moment a majority
with a data node is healthy again to the first confirmed write. It comes
from what the nemesis logged (who runs, is not frozen, hears whom). Whether a
restarted node has caught up is not in there. `:stretches` has the time to the
first confirmed operation after each fault and each healing. What the clients
of `closed-predicate` ask while they wait for their rows (`await-init`) is
counted apart, as `waiting`, and is in none of these figures.
The fourth, `able-to-write`, estimates the wait for that same write starting
when a running data node with a two-way majority covers the highest observed
commit. We retain the status samples already taken before faults. Commit or
applied positions count as evidence. Killing a node caps its evidence at the
sampled disk position. A witness can raise the required position but cannot
supply the data. If coverage disappears before the write, timing starts again
when coverage returns. Recovery and elections count toward this wait.

Samples can miss new commits or catch-up. The maximum excludes interrupted
windows and windows without evidence of a current copy. `able-unknown` counts
the latter. A dash means no measured duration. See `:gap :able-to-write :times`
for individual results and omissions.

The ring breaks every TCP connection between
three nodes, so nothing is confirmed while it lasts.

Without Jepsen: `bin/cut.sh L F 12` cuts one link and writes on;
`IDLE=0 HOW=cut bin/lock-cut.sh L F 40` shows how long a row stays locked when
the node through which the locking transaction came is cut off (HOW=kill, pause; worse = a one-way cut that becomes a full one).

`bin/one-way.sh L F 25` cuts one direction between two data nodes and counts
unknown, lost and doubled writes (F L: the other direction).

`bin/after-cut.sh 5` isolates the Peacekeeper again and again and says when
the next write was confirmed. Cut off at one stroke (`HOW=atomic`) it has a
successor within about a second. If the other data node is cut off some 50 ms
before the witness (`HOW=data`), the old Peacekeeper may confirm a write with the
witness alone meanwhile; the other data node lacks it and may not lead, so
writes wait until the old one is back. That is a limit of two data nodes and a
witness. Jepsen cuts links one after the other too, so it happens there as well.

`BUSY=wait bin/lock-cut.sh L F 40`: a client whose statement is under way when
its node is cut off gets its error late (58 to 132 s after the cut were seen),
though the rows are free for the others after about 5 s.

## Outcomes

`:ok` confirmed; `:fail` certainly not done: 1213 and 1205, as nadb promises
(if it were done after all, the checkers see a failed write that was read);
`:info` unknown, which is everything else, 1053 and lost connections above all.
A 1205 whose text says that the outcome is unknown is counted as unknown and
marked `:UNSURE-1205` in the errors of `results.edn`.

## Licence

This folder, and only this folder, is under the Eclipse Public License 2.0, as Jepsen
is (`LICENSE`); nothing of it is compiled into nadb. `vendor/mysql` is
[jepsen-io/mysql](https://github.com/jepsen-io/mysql) with its own `LICENSE`.
This is the nadb project's own test, not one by Jepsen.
