# 00 — Testing charter

Status: in force. T1, T2 and the engine's crash tests run; T4 runs on the real files (below; cutting the power of a virtual machine is still to do); T5 runs (`sqllogictest`, all of it, on every `check/` branch and every night); T3 is run by hand (kills, load, thread shortage); T6, T7, T8, T9 and T11 are not built. Status of the work: `ROADMAP.md`. This charter comes **before** the design, because it changes how the code must be written.

The owner's bar: test the way SQLite does. SQLite is trusted because:
- it has three independent test harnesses, including TH3 with 100% MC/DC branch coverage
- `sqllogictest` runs millions of queries against other engines as the oracle
- it has continuous fuzzing
- it simulates out-of-memory, I/O errors and power loss at every point
- every bug becomes a permanent test

Its test code is hundreds of times bigger than the library.

**Where nadb stands against that bar (28 December 2026): far below it.** About 70,000 lines of product
and 23,000 lines of tests, comments and blank lines not counted: a third of the product, not a multiple.
T6, T7, T8, T9 and T11 below do not exist. The "Gate" column says what is wanted; until today no test ran
by itself (now every night: `.github/workflows/tests.yml`). Branch coverage has never been
measured. The number of lines is not the aim: tests that notice nothing are easy to write. What counts is
how many planted faults are noticed, which branches never run under a test, and what others find.

A replicated database has one more enemy than SQLite: **other machines.** Messages are lost, reordered and delayed, nodes crash, and clocks drift. Most of the bugs live there, and they show up once in millions of runs. So our core tool is deterministic simulation, as used by FoundationDB and TigerBeetle. The other layers sit on top of it.

## The architectural rule this forces (decided now, not later)

**All non-determinism goes through interfaces that the simulator can replace:** time, network, disk, randomness and thread scheduling.

The consensus and storage core never calls `std::time`, `std::net`, `std::fs`, a random source or a thread spawn directly. It runs as a state machine driven by events. Production plugs in real I/O; the simulator plugs in seeded fake I/O.

Retrofitting this later is close to impossible, which is why it is rule zero.

## What may fail a build, and what may not (30 December 2026, the owner's decision)

**Only common SQL compliance suites are failing tests for SQL**, next to nadb's own unit and fault tests. Today that is
`sqllogictest`, the public suite of the SQLite project: 7.2 million queries with their answers, written by others
(`scripts/public-suite.sh`; all of it in `.github/workflows/check.yml`). Nobody measures a database by queries it made up itself.

**The made-up queries are a regression count, not a standard and not a failing test.** `compat/not-worse.txt` holds 26,214
conditions that an AI generated. As strict `DELETE`s nadb answers **2,805** of them otherwise than MySQL 9.7.4 does
(`compat/made-up.json`).

- We should not make that number worse. If it gets better, it gets better. The check prints it and never turns red for it.
- For such queries nadb either refuses or answers as MySQL, as of this date. What still differs is known and left as it is.
- They may run. Nobody chases single entries, and no release waits for them.
- The same holds for the other generated lists in `compat/` (kept statements, ONEOF, column lists, constant functions, refusals).

## The layers

| Id | Layer | What it catches | How | Gate |
|---|---|---|---|---|
| T1 | **Deterministic simulation** | Consensus and recovery bugs that need rare timing | The whole cluster runs in one process with a seeded scheduler. Simulated network: drop, delay, reorder, duplicate, partition, asymmetric links. Simulated disk: latency, stalls, torn writes, lost unsynced writes on crash. Simulated clocks: drift and jumps. Crash and restart any node at any step. Every failure reproduces from its seed. | Every PR: 10k seeds. Nightly: millions. |
| T2 | **Correctness checkers** | Wrong answers that do not crash anything | Every simulated run records the client history and checks it: linearizability for single keys (Porcupine-style), transaction isolation anomalies (Elle-style: G0, G1, G2 cycles), and "no confirmed write lost". Invariants are asserted after every step: one leader per term, logs agree up to the commit index, the commit index never goes back. | Runs inside every T1 and T3 run. |
| T3 | **Real-cluster fault tests** (Jepsen-style) | Bugs in the real I/O layer that the simulator abstracts away | Real processes in containers. `tc netem` delay and loss, iptables partitions, `kill -9`, `SIGSTOP` pauses, libfaketime clock skew, disk filled to ENOSPC, cgroup I/O throttling. Includes a UK–USA latency profile (75–140 ms RTT). | Nightly, and before every release. |
| T4 | **Storage fault injection** | Silent corruption, fsync that lies, disk-full handling | A checksum on every log entry and every page; a bit flip anywhere must be detected, never applied. Fault-injecting file layer: EIO, ENOSPC, short writes, torn sectors, fsync failure. Crash at every write point, then a recovery check (SQLite's crash test, made systematic). | Every PR (simulated), nightly (real files). |
| T5 | **SQL conformance against MySQL as the oracle** | Different answers from MySQL | `sqllogictest` runs against nadb, and every answer must be the one in the suite (26 statements that only SQLite takes are named in `compat/public-suite-known.json`). Also: all the reference application migrations apply cleanly, and recorded dev query traffic is replayed and diffed. | Every PR. |
| T6 | **Fuzzing** | Crashes and panics on hostile or odd input | `cargo-fuzz` targets: MySQL wire packets, SQL parser, log entry decode, snapshot decode, network message decode. Differential SQL fuzzing against MySQL (SQLancer-style: generated queries, compare results). | Continuous on a separate build box; the corpus is kept in the repo. |
| T7 | **Protocol model** | Design errors, before code | A TLA+ spec of our Raft variant: witness, leases, membership change, region groups. Checked with TLC. The Rust state machine mirrors the spec's actions, and the simulator checks the same invariants. | Before any protocol change merges. |
| T8 | **Concurrency** | Data races and lock bugs inside one node | `loom` on every lock-free or multi-threaded structure; Miri on `unsafe` code (target: no `unsafe` in core). | Every PR. |
| T9 | **Coverage** | Untested code | Branch coverage with `cargo-llvm-cov`. Target 100% branches in consensus, log and storage core, measured under T1+T4. MC/DC where the toolchain supports it. Uncovered branches are listed in CI, never hidden. | Every PR; coverage may not drop. |
| T10 | **Regression** | The same bug twice | Every bug found gets a permanent test: the seed for T1 bugs, the input for T6 bugs. | Always. |
| T11 | **Performance regression** | Slow creep | A fixed benchmark (commit latency p50/p99, throughput, failover time, catch-up time) on a separate build box, compared against the last release. | Nightly; a drop of more than 10% fails. |

A block that cannot be read any more stops the node, whoever meets it: a query,
a compaction or a snapshot (`scripts/damaged-block.py` does it to a running
Peacekeeper; the other data node leads with every row). Started again, such a
node follows, and stops again when it meets the block: it wants its directory
emptied, to be filled from the others.

## Rules

1. Nothing merges in consensus, log or storage without T1 coverage of the new paths.
2. Asserts stay on in production for safety invariants: a node that detects a broken invariant stops, it does not continue. Cheap checks only on hot paths.
3. A failing seed is never "flaky". It is a bug until proven otherwise.
4. Test code lives beside the code it tests, and the simulator is part of the product, not an add-on.
5. A separate build box runs the long jobs: nightly simulation, fuzzing, Jepsen-style runs, benchmarks.

## INSERT checks at the server boundary

A test calling `exec::execute` alone cannot establish what happens on the MySQL port.
For `INSERT ... VALUES`, exercise the port with a small insert and again with at least
256 literal rows. Verify which path actually ran. The server discards preparation on
a catalog change or in a transaction. An error in preparation can also send the
statement down the serial path. `INSERT ... SELECT` uses the statement path.

| Rule | Statement through `execute` | Server chunks through `insert_rows` | Parallel `prepare_insert` and commit |
|---|---|---|---|
| Locking subqueries | `refuse_lock_in_write` checks the entire statement | No such check in this entry point | Checks before preparing, but the server may fall back to chunks |
| Statement context | `begin` resets saved state and clears the comparison column separately | Fresh server context. Resets the comparison column for each chunk and keeps session state across chunks | Private worker contexts. No statement-wide reset of the comparison column |
| Strict comparisons, zero dates and division by zero | Sets strictness and session modes. Maps strict comparison errors to write errors | Sets the same strict comparison guard and error mapping on direct entry | Worker sets strictness, digits and time zone. Division by zero requires serial evaluation |
| Warnings and last insert ID | Collects context warnings and ID after the statement | Server accumulates row outcomes and drains context warnings once after the last chunk | Preparation can decline rows with warnings or an unresolved auto increment. Commit resolves duplicates against live data |
| Generated columns, CHECK and foreign keys | VALUES uses the row writer | Generates and checks each row, including foreign keys when enabled | Generates and checks rows. Falls back for checked foreign keys and ignored CHECK violations |
| Grants and row policies | Caller checks privileges. Policy entry wraps execution, and `follow` handles schema changes | Server checks privileges before dispatch. The row writer enters policy context and checks inserted rows | Same server admission. Uses the planning catalog and checks new rows through the policy gate |
| ALTER copying the table | Checks the finished batch | Server checks the batch before proposing it | Same server check |
| Triggers | No SQL trigger support | Same | Same |

Trace in `nadb-sql/src/exec.rs` from `execute_made`, `insert_beside`, `prepare_insert` and
`prepare_row`. In `nadb/src/server.rs` follow `SqlOpts::check`, `prepare_on_threads`,
the two INSERT branches in the write loop and `refuse_while_copying`.

## Power cuts and disk errors (T4, as built)

`kill -9` keeps the kernel's page cache, so it says nothing about a power
cut. All durable code (log, hard state, log base, tables, MANIFEST, snapshot
installs) changes files through one thin layer, `nadb-store/src/disk.rs`: the
`std::fs` calls after a look at one flag. A test watches a directory there
and records every change of a real run in order. `crates/nadb-power` then
works out what the disk may hold after a cut at any change:

- each unsynced sector (512 bytes), or each 4 KiB page, is old or new
  (whichever state it passed through), on its own
- a file's length is one it had since its last sync; what was not written is zeros
- a name made, renamed or removed without a sync of its directory may be
  lost; changes to one name keep their order, others have none
- after a failed sync, what it was to write is lost even if a later one succeeds.

Recording and replaying costs one run for many cuts, and the code under test
does its normal calls. A simulated file system would have needed its own
reads, listing and renames, and could be wrong where the kernel is not.

| Test | What runs | What must hold |
|---|---|---|
| `power_cut_log`, `disk_errors_log` | append, sync, cut, roll, base, install, term and vote; six lives each, ended by a cut or a kill | nothing synced is missing or changed, nothing cut off comes back, term and vote never go back |
| `power_cut_store`, `disk_errors_store` | writes, flushes, compactions, rollbacks, jobs in any order | the store opens, at or past the checkpoint it promised, in a state it had |
| `power_cut_install` | a snapshot copied and installed, or dropped; cut at every change | the node's own state or the other's, whole |
| `power_cut_one_node` | three nodes of the real core, log, store and snapshot code on virtual time; one at a time fails | nothing confirmed is lost at any level |
| `power_cut_all_nodes` | the same, all fail at once (or all but one) | no `instant` write is lost; others only from the end; every node has exactly the rows of the log |
| `scripts/power.sh servers` | three real servers that record their changes, killed and put back as after a cut, or given an I/O error or a full disk | the same, and a node with a disk error stops |

The simulator (T1) models a disk that loses the end of the log. It has no
files and no engine checkpoint, so it could not see any of the faults found
here. `cargo test` runs about a minute of seeds, among them those that found
something; `scripts/power.sh FROM TO` runs more. `scripts/power-mutants.sh`
plants bugs (a sync left out, a checksum not tested, two steps swapped, an
error ignored) and expects each to be caught.

Not covered: a whole directory put back from a copy, an older vote file that
lacks only votes from the last 100 ms before a power cut (docs/02, part 5),
a disk that says "synced" and lies, a sector torn inside its 512
bytes (or a 4 KiB drive that loses both slots of the hard state in one
write), and a start after a failed sync without a restart of the machine:
the kernel then shows data that is not on the disk, and no program can tell.
After a disk error, restart the machine or replace the disk.
