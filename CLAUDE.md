# nadb — guide for AI assistants

nadb (Not Another Database) is an experimental replicated SQL database in Rust:
a Raft-style log (the leader is called the **Peacekeeper**, plus optional witness
voters), a leveled LSM store, and a MySQL-flavoured SQL layer that can restore a
`mysqldump` and prove parity (row counts **and** content checksums).

Machine-specific notes (hosts, paths, data) live in `CLAUDE.local.md`, which is
git-ignored. Read it if it exists.

## How we work (read this first)

1. **Only the public SQL suite and nadb's own tests decide.** Never write lists of made-up queries, and never work on
   single entries of the ones there are (`compat/AI-GENERATED-QUERIES.md`): they are one number, which should not get worse.
2. **Do the task you were given.** Anything else you find gets one line in `docs/known-faults.md`, not a repair. The
   exception is a confirmed write that is lost, or a way in without a login: tell the leader at once.
3. **Two failed attempts at the same fault: stop and report** what you tried and what you saw. No third patch on top.
4. **One review for each change,** by somebody who did not write it, about 30 minutes, only on what the change touches.
   It stops a merge only for one of these, shown with steps that repeat it in normal use or a realistic failure: a lost
   confirmed write, wrong rows changed, an old answer, a crash or hang, a security hole, or the change not doing what it
   says. The rest is a line in known faults, or dropped. A second look covers only the repair; if that is not right
   either, the owner decides. Changes to documents or tests alone need no reviewer.
5. **Work on your own branch, in your own worktree.** The order is commit, test, review, merge. Only the leader merges to `main`.
6. **Say what you tested and what you did not,** with the result before and after. Green means that the command ended
   with exit code 0, not that a search of its output found nothing.

## Layout

```
crates/nadb-core   consensus: node state machine (pure, no I/O), elections, log, snapshots
crates/nadb-sim    deterministic simulator: seeds × topologies, fault injection, invariant checks
crates/nadb-store  storage: memtable → L0 → L1..L6 tables (LZ4 blocks, bloom filters), checkpoint, history
crates/nadb-sql    parser, catalog, executor (INSERT/CREATE/…), canonical checksum
crates/nadb-power  what a power cut or disk error leaves of the files (tests)
crates/nadb        the server and CLI: event loop, WAL, client/HTTP API, restore, status/top
ui/                web console (plain JS modules, served by `--ui ui`)
viewer/            simulator trace viewer
docs/ROADMAP.md    what is done and what is next: update its row in the same commit
docs/00-10         design docs: read the relevant one before changing an area
scripts/           break-in.py (run it after touching link.rs, tls.rs, login.rs or http.rs), console-test.js (after ui/js/login.js, cluster.js or util.js), local-cluster.sh, hosts-cluster.sh, reload.sh, seeds.sh, mutants.sh, store-mutants.sh, power.sh, power-mutants.sh
```

## Rules

- **The event loop must never block.** An election can start after 150 ms of
  silence. Long work runs on a thread or in slices of about 5 ms; STATUS
  `"loop"` shows time per step, and the log prints "slow loop turn".
- **Correctness is tested, not assumed.** A consensus change needs simulator
  seeds (`scripts/seeds.sh`) and, if it fixes a bug, a unit test that fails
  without the fix. Store changes run `scripts/store-mutants.sh`, consensus
  changes `scripts/mutants.sh`. Durable files change only through
  `nadb_store::disk`; a change to what is synced when runs
  `scripts/power-mutants.sh`.
- **Restores must prove parity:** row counts and content checksums identical,
  and a non-zero exit on any difference, skipped statement or error.
- **Public repo:** no secrets, LAN addresses, hostnames, personal or company
  names, real data or screenshots, in files or in commit messages. The
  application whose dumps we test with is "the reference application". Grep
  the diff before every push.
- Heavy builds, simulator runs and benchmarks go on the build box (see
  `CLAUDE.local.md`), not the shared dev machine.
- Wipe-and-reload (`scripts/reload.sh --wipe`) is only for the test cluster,
  never for anything that can't be replaced.

## Commands

```bash
cargo build --release -p nadb
cargo test --release -p nadb -p nadb-sql -p nadb-store -p nadb-core
scripts/seeds.sh                    # simulator sweep
scripts/local-cluster.sh start      # 3 nodes on localhost (NADB_DATA, NADB_CLUSTER)
nadb status | nadb top | nadb restore dump.sql --db name | nadb sql "..."
```
