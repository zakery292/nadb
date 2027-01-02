# 00 — Testing charter

The public SQL suite and nadb's own tests decide whether a change passes.
The SQL reference is MySQL 9.7.4. The public suite is
`sqllogictest`. Its expected answers come from the suite. Differences
already explained are listed in [the exceptions](../compat/public-suite-known.json).
The [generated comparisons](../compat/AI-GENERATED-QUERIES.md) report a
total. They do not gate a build. We do not tune individual examples.

## What runs

| Workflow | Trigger | Coverage |
|---|---|---|
| [Quick](../.github/workflows/quick.yml) | Push to `check/**` except Markdown-only changes, or manual | Workspace tests, a rotating eighth of the public suite and 100 seeds in each of six simulator setups |
| [SQL and full tests](../.github/workflows/check.yml) | Pull request to `main`, daily or manual | Workspace tests and all eight parts of the public suite. Daily and by hand also comparison reports |
| [Cluster tests](../.github/workflows/tests.yml) | Pull request to `main`, daily or manual | 500 seeds per setup across six setups, three real nodes and comparisons with MySQL |
| [Jepsen](../.github/workflows/jepsen.yml) | By hand, once before a release. Also a pull request that changes the consensus core or the storage engine | Real processes, crashes, pauses and network partitions |

A change goes this way: tried by its author, pushed as `check/NAME` (quick), reviewed
by somebody else, then a pull request. `main` takes it once the full SQL tests and the
cluster tests are green. Pull requests of Markdown alone build nothing. A release also
needs Jepsen, once, on the same program.

These are the jobs defined in this tree. See [how to repeat them](18-repeat-the-tests.md)
for prerequisites and the meaning of the results.

## The layers

| Layer | What we check |
|---|---|
| T1 — Simulation | The consensus core takes events from a driver. A seed controls simulated time, network delivery, failures and recovery. The storage engine also needs real-file tests. |
| T2 — Invariants | [The checker](../crates/nadb-sim/src/checker.rs) tracks leaders by term, applied entries and confirmed writes. It requires every instant write to survive. It also requires default writes to survive in single-fault mode. It counts permitted losses separately. |
| T3 — Processes | [Jepsen](../jepsen/README.md) exercises the live server. Its workloads and fault combinations bound what the results establish. |
| T4 — Storage | The power tests below model which parts of a file or directory can survive a cut. They also inject disk errors. |
| T5 — SQL | [The public suite](../scripts/public-suite.sh) and regression tests cover SQL. Compare diagnostics, row counts and stored values as well as result sets. |
| T10 — Regression | Keep a test that reproduces the failure on the old code. A simulation failure needs the seed, topology and options. |

Continuous fuzzing (T6), a formal protocol model (T7), systematic thread
interleaving tests (T8), branch coverage targets (T9) and a performance
gate (T11) remain open. [Mutation reports](mutants/core-20261230.md)
measure the specific changes caught by those tests.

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
| Triggers | A statement that fires a trigger runs with its body | The server bypasses this shortcut when a trigger fires | Tables with triggers are ineligible |

The server checks its time budget between chunks of 16 rows. Trace in
`crates/nadb-sql/src/exec.rs` from `execute_made`, `insert_beside`, `prepare_insert` and
`prepare_row`. In `crates/nadb/src/server.rs` follow `SqlOpts::check`, `prepare_on_threads`,
the two INSERT branches in the write loop and `refuse_while_copying`.

## Power cuts and disk errors (T4, as built)

`kill -9` keeps the kernel's page cache, so it says nothing about a power
cut. All durable code (log, hard state, log base, tables, MANIFEST, snapshot
installs) changes files through one thin layer, `crates/nadb-store/src/disk.rs`: the
`std::fs` calls after a look at one flag. A test watches a directory there
and records every change of a real run in order. `crates/nadb-power` then
works out what the disk may hold after a cut at any change:

- each unsynced sector (512 bytes), or each 4 KiB page, is old or new
  (whichever state it passed through), on its own
- a file's length is one it had since its last sync; what was not written is zeros
- a write past the kernel's memory (`write_through`) is on its way like any other until it
  returns; then those bytes are on the disk, and nothing else that was written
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
| `power_cut_upgrade`, `power_cut_first_start`, `power_cut_rebuild` | Cut power during changes to the node directory | Startup and recovery checks still hold |
| `power_cut_companions`, `disk_errors_companions` | Interrupt the creation of short row files | The original rows remain readable |
| `power_cut_one_node` | three nodes of the real core, log, store and snapshot code on virtual time; one at a time fails | no confirmed default or instant write is lost |
| `power_cut_all_nodes` | the same, all fail at once (or all but one) | no `instant` write is lost; others only from the end; every node has exactly the rows of the log |
| `scripts/power.sh servers` | three real servers that record their changes, killed and put back as after a cut, or given an I/O error or a full disk | the same, and a node with a disk error stops |

The simulator (T1) models a disk that loses the end of the log. It has no
files and no engine checkpoint, so it could not see any of the faults found
here. `cargo test` runs a selection of seeds, among them those that found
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
