nadb is an experimental replicated database that speaks MySQL's protocol: here
two data nodes and a witness (`2d1w`) or three data nodes (`3d`), one of them
the leader ("Peacekeeper"). MANIFEST says what was run against what.

## What is where

- `runs/<test>/<start>/`: `manifest.edn` (binary, commits, all options, start,
  end), `history.edn` (every operation as invoked and completed, and what the
  nemesis did), `results.edn` (what the checkers said), `jepsen.log`, each
  node's `node.log`, Elle's explanations in `elle/` if it found something,
  `summary.tsv` (the line of the table below).
- `planted/`: the runs against nadb with a fault planted in it, see below.
- `scripts/<case>/`: cases without Jepsen (`harness/bin/scripts.sh`).
- `harness/`: the source: clients, checkers, faults, lists of tests.
- `harness-changes/`, if there: what was changed after the start.
- `DATA-KEPT`: the nodes' data directories of every run that is not valid are kept
  on the machine of the runs; this lists them with their checksums.
- `SHA256SUMS`: of all files here.

Left out, because made from the history: `history.txt`, `timeline.html`, and
Jepsen's binary copy `test.jepsen`. Changed: the user's home directory reads
`/home/user`. All runs of the set are here, valid or not; where one was
repeated, both are here and the reason is given.

`jepsenpw` in the source is the password of a throwaway account that exists
only inside the test network; it is jepsen-io/mysql's.

`:provenance` in a manifest: `:checked-against-github` means that
`harness/bin/release.sh` took the program from a GitHub release and compared it with
the checksums there and with GitHub's record of the run that built it;
`:our-own-word` means that a list in the harness says so and nothing else.

## What was checked

The column "Model checked" is what the checker held the history against, no more:

- `append`, `wr`, `closed-predicate`: Elle, at the level the transactions asked
  for, `serializable` at most. **Serializable allows old reads**: a transaction
  may be answered from an earlier state.
- `linear`: strict-serializable, for operations of one statement on one row.
- `append`, `wr`, `linear`, `set` besides: every confirmed write is followed up
  (below).
- `bank*`: every read has the same sum. Below zero is an error in `bank` at
  serializable and in `bank-lock` and `bank-cond` at any level. In `bank` at
  repeatable-read and read-committed it is allowed, as in MySQL, and counted only.
- `mav`, `nonrepeatable-read`: the second read fits the first.

Every connection is given the isolation level of the run's name and asked for it,
and asked again after every confirmed operation; a run in which one had another
level is not valid (`:level` in `results.edn`).

Elle finds anomalies; that it finds none is no proof that there are none.

## What became of the confirmed writes

After the load, when the faults are healed and nobody writes, one client reads
every row: through the Peacekeeper, through the port of the other data node, again
when that one leads (the first is killed) and so answers from its own copy, and
twice more after all nodes were killed and started. A read counts only if the same
node led in the same term before and after it; before each kill all nodes have to
have everything on disk (`:final` in the histories). Then, for each write that was
confirmed:

- `never-checked-by-the-load`: no read of its key began after it was confirmed as
  long as the load lasted. `never-checked`: nor afterwards.
- `old-at-first`: a read that began after the confirmation did not show it, but it was
  there in the end. The answer was old.
- `absent`: a read after the load did not show it. It is lost.
- `refused-but-there`: the client was told that it was not done, and it was.

Any of the last three makes the run not valid. Of a register (`wr`) only the last
value can be read: there a write counts as missing if what was read had been
confirmed before that write was asked for.

## Who answered

`:peacekeeper` and `:aimed-at` with each fault in a history: who led right before it, by
the nodes' own status, and what it was aimed at. With a kill or pause stands what the
node said of itself just before. If nobody led, there was no fault (`:value {}`).
`:served` with each confirmed operation: the node the client was connected to
(`:through`), the isolation level read back, and, for the reads of `linear` and `set`
if this version of nadb has the variables, what the SELECT itself said
(`@@nadb_node`, `@@nadb_term`, `@@nadb_applied` in its list): the node proven to lead
for it, in which term, and up to which log entry it read. `:null`: nadb said that it
does not know. Everything else is `:not-told`: writes cannot carry them, the other
workloads do not ask. `:told` in `results.edn` compares them with each other and counts answers
of a lower term, or of an earlier log entry, than one that had arrived before they were
asked for, and terms with two nodes. That is recorded and judges nothing (`:fits?`): it
names the node behind an old answer; whether an answer was old is for the workload's
checker, which sees the values. Asking for the level
makes operations end about a millisecond later in the history than they did
(`:asked-ms` where it took over 5 ms).

## Nodes that end by themselves

`fell=` in the summary, `:fell` in `results.edn`: nodes whose process was gone though
nobody here had killed it, with the last lines they wrote. A crash is one way; a nadb
that finds files missing in its directory and refuses to start is another. `kill -9`
takes no files away, so either makes the run invalid. Versions that ask for it are told
`--new-cluster` at the very first start and never again.

## Known limits

- **Isolating the Peacekeeper.** Jepsen cuts links one after the other. If the
  other data node is cut off first, the old Peacekeeper may write one more entry
  with the witness alone. The other data node then lacks it and may not lead:
  no writes until the old one is back. `scripts/isolated-*` shows the log
  positions of the three. Cut at one stroke, there is a successor in about 1 s.
- **Waiting clients.** A client whose statement is under way when the link of its
  node to the Peacekeeper is cut may learn of it very late (`scripts/lock-*-waiting`).
  Such waits are listed apart if they outlast the load (`:after-the-load`).
- **Repeatable read.** At that level nadb, like MySQL, lets lost updates, write
  skew and the like through. The runs against MySQL 8.0 are there to compare; a
  check that fails on both has still failed.
- `--durability default` may lose the last confirmed writes when both data
  nodes die at once (`by-design.txt`); a restarted node that has not caught up
  waits for the other data node.
- Not tested: clocks (never touched), power loss (kill -9 keeps what the kernel
  has), lost or damaged disks, slow networks, nodes on several machines. There is
  no seed; a run cannot be repeated exactly. All nodes share one machine and its disk.
