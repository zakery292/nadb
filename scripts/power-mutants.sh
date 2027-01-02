#!/bin/bash
# Plant one bug at a time in the code that keeps files safe; the power cut and
# disk error tests must fail (docs/00, T4). SEEDS=n (default 300) per test.
# usage: power-mutants.sh [part of a name]
cd "$(dirname "$0")/.."; source ~/.cargo/env 2>/dev/null || true
only=${1:-}; out=$(mktemp); keep=$(mktemp -d); missed=0
W=crates/nadb/src/wal.rs; S=crates/nadb/src/snapshot.rs; L=crates/nadb-store/src/lib.rs; B=crates/nadb-store/src/table.rs; T=crates/nadb/src/power_tests.rs; N=crates/nadb-core/src/node.rs
try() { # name, package, test, file, old, new [, old, new ...]
  [[ "$1" == *"$only"* ]] || return 0
  cp "$4" "$keep/f"
  python3 - "${@:4}" <<'PY' || { echo "$1: PATTERN MISSING"; missed=$((missed+1)); return; }
import sys; p,*rest=sys.argv[1:]; s=open(p).read()
for o,n in zip(rest[::2],rest[1::2]):
    assert s.count(o)>=1, "pattern missing: "+o; s=s.replace(o,n,1)
open(p,'w').write(s)
PY
  NADB_POWER_SEEDS=${SEEDS:-300} timeout 900 cargo test --release -q -j "${JOBS:-2}" -p "$2" "$3" -- --nocapture >"$out" 2>&1
  local n; n=$(grep -c ': seed [0-9]*: ' "$out")
  if [ "$n" -gt 0 ]; then echo "caught: $1 ($3, $n seeds, first$(grep -m1 -o ' seed [0-9]*: .*' "$out" | cut -c1-150))"
  elif grep -q "^test result: FAILED" "$out"; then echo "caught: $1 ($3: $(grep -m1 -A1 "panicked at" "$out" | tail -1 | cut -c1-150))"
  elif grep -q "^error" "$out" && ! grep -q "test result" "$out"; then echo "DOES NOT BUILD: $1"; grep -m1 -A6 "^error" "$out"; missed=$((missed+1))
  else echo "MISSED: $1"; missed=$((missed+1)); fi
  cp "$keep/f" "$4"
}
# One that the tests cannot notice, and why. Planted all the same: once it is
# caught, the reason is no longer true.
spared=0
spare() { # why, then as for try
  local why="$1" before=$missed said; shift
  [[ "$1" == *"$only"* ]] || return 0
  try "$@" >"$keep/said"; said=$(cat "$keep/said")
  case "$said" in
    MISSED:*) missed=$before; spared=$((spared+1)); echo "expected to be missed: $1 ($why)";;
    *) echo "$said"; [ "$missed" -gt "$before" ] || { missed=$((missed+1)); echo "NO LONGER MISSED: $1. Said until now: $why"; };;
  esac
}
# The log, the hard state and the log base.
try "mark: the mark is raised before the log is synced" nadb power_cut_log $W "        self.file.flush()?;
        self.make_room();" "        self.file.flush()?;
        self.flushed = self.last_index();
        self.write_mark()?;
        self.make_room();"
try "mark: a cut does not lower the mark" nadb power_cut_log $W "        if self.flushed >= from {" "        if false {"
try "mark: a lowered mark is not synced" nadb power_cut_log $W "            self.write_mark()?;
            self.sync_mark()?;" "            self.write_mark()?;"
try "mark: records from before a cut count" nadb power_cut_log $W "if c < cuts { 0 } else { i }" "{ let _ = c; i }"
spare "reading the vote file, just before in start.rs, syncs the same directory" "mark: the base's name is not synced at a start" nadb power_cut_upgrade $W "        // middle of its first save and then a power cut there was neither.)
        disk::sync_dir(dir)?;" ""
# (Only an older version's directory can be without that name.)
try "mark: nor by the reading of the vote file" nadb power_cut_upgrade $W "        // middle of its first save and then a power cut there was neither.)
        disk::sync_dir(dir)?;" "" "        sync_if_there(&hard_state_path(dir))?;
        disk::sync_dir(dir)?;" "        sync_if_there(&hard_state_path(dir))?;"
try "log: a sync does not sync the segment" nadb power_cut_log $W "            self.file.f.sync_data()
" "            io::Result::Ok(())
"
try "log: a sync forgets the segments before" nadb power_cut_log $W "            for f in self.unsynced.drain(..) {
                f.sync_data()?;
            }" "            self.unsynced.clear();"
try "log: a new segment's name is not synced" nadb power_cut_log $W "        if self.dir_dirty {" "        if false {"
try "log: a record's checksum is not tested" nadb power_cut_log $W "if fnv64(body) != sum {" "if false {"
try "log: a cut is not synced before the next write" nadb power_cut_log $W "        // would be read as part of the log.
        self.sync()" "        Ok(())"
try "log: a cut forgets the segments before" nadb power_cut_log $W "        // would be read as part of the log.
        self.sync()" "        self.unsynced.clear();
        self.sync()"
try "log: a start does not sync what it read" nadb power_cut_log $W "            File::open(&s.path)?.sync_data()?;
" ""
try "log: a start does not sync its directory" nadb power_cut_log $W "        disk::sync_dir(&wdir)?;
        disk::sync_dir(dir)?;
        let active" "        disk::sync_dir(dir)?;
        let active"
spare "the mark file of a new log is made next, and that syncs the same directory" "log: a new log's directory is not synced" nadb power_cut_log $W "        disk::sync_dir(dir)?;
        let active" "        let active"
try "log: segments go before the base is written" nadb power_cut_log $W "        save_base_and(&self.dir, base, number)?;
        self.number = number;" "        for s in self.segs.iter().filter(|s| s.last() <= base.0) {
            let _ = disk::remove_file(&s.path);
        }
        disk::sync_dir(&self.wdir())?;
        save_base_and(&self.dir, base, number)?;
        self.number = number;"
try "log: an install writes the base before it empties the log" nadb power_cut_log $W "        self.truncate(self.base.0 + 1)?;
        self.set_base(base, 0)" "        self.set_base(base, 0)?;
        self.truncate(self.base.0 + 1)"
try "two slots: a save is not synced" nadb power_cut_log $W "* SLOT)?;
        return f.sync_data();" "* SLOT)?;
        return Ok(());"
try "two slots: the first file is renamed before its sync" nadb power_cut_log $W "    f.write_all(&whole)?;
    f.sync_all()?;
    disk::rename(&tmp, path)?;" "    f.write_all(&whole)?;
    disk::rename(&tmp, path)?;"
try "vote: a start does not sync what it read" nadb power_cut_log $W "        sync_if_there(&hard_state_path(dir))?;
" ""
try "log: an error of a sync is ignored" nadb disk_errors_log $W "            self.file.f.sync_data()
" "            self.file.f.sync_data().or(io::Result::Ok(()))
"
D=crates/nadb-store/src/disk.rs
try "through: it is not on the disk when it says so" nadb power_cut_log $D "            self.change(Change::SyncPart { file: self.id, at, len: data.len() as u64 }, || self.f.sync_data())?;
" ""
try "through: what was written before it is forgotten" nadb power_cut_log $W "        self.clean && self.tail.is_some()" "        self.tail.is_some()"
spare "its first sync lays the zeros, and without those nothing goes through" "through: a file just made is taken for synced" nadb power_cut_log $W "tail, clean: false, blocks" "tail, clean: true, blocks"
try "through: the records before in its block are lost" nadb power_cut_log $W "        old.copy_from_slice(tail);" "        old.fill(0);"
try "through: the mark is raised before it" nadb power_cut_log $W "        if inside && self.file.can()" "        if inside && self.file.can() {
            self.flushed = self.last_index();
            self.write_mark()?;
        }
        if inside && self.file.can()"
try "through: refused halfway, and taken for written" nadb power_cut_log $W "        if !self.f.write_through(&self.path, b, from)? {
            return Ok(false);
        }" "        self.f.write_through(&self.path, b, from)?;"
try "through: it does not look for zeros" nadb written_through $W "        let inside = end.next" "        let inside = true || end.next"
spare "what was refused is still held, and the flush that follows writes it all" "through: a refused one leaves the file clean" nadb power_cut_log $W "        self.clean = false; // (should it fail)" ""
try "through: an error is ignored" nadb disk_errors_log $W "if !self.f.write_through(&self.path, b, from)? {" "if !self.f.write_through(&self.path, b, from).unwrap_or(true) {"
# The store.
try "store: a table is renamed before its sync" nadb-store power_cut_store $B "        crate::waits::TABLE_SYNCS.time(|| self.w.get_ref().sync_all())?;
" ""
try "store: a table's name is not synced" nadb-store power_cut_store $B "        disk::sync_dir(&self.dir)?;
" ""
try "store: the MANIFEST is not synced" nadb-store power_cut_store $L "                f.sync_all()?;
" ""
try "store: the MANIFEST's name is not synced" nadb-store power_cut_store $L "            disk::sync_dir(dir)?;
            *w = seq;" "            *w = seq;"
try "store: replaced tables go before the MANIFEST" nadb-store power_cut_store $L "    {
        let mut w = written" "    for (id, _) in delete {
        let _ = apart::remove_table(dir, *id);
    }
    {
        let mut w = written"
try "store: a checkpoint counts before its MANIFEST" nadb-store power_cut_store $L "    pub fn durable_checkpoint(&self) -> Version {
        self.durable_ckpt" "    pub fn durable_checkpoint(&self) -> Version {
        self.checkpoint"
try "store: its directory's name is not synced" nadb-store power_cut_store $L "        disk::sync_parent(dir)?;
" ""
try "store: a start does not sync the names it read" nadb-store power_cut_store $L "        disk::sync_dir(dir)?;
        let mut s = Store {" "        let mut s = Store {"
try "store: a rollback forgets a MANIFEST job" nadb-store power_cut_store $L "        self.pending.retain(|j| matches!(j, Job::Manifest { .. }));" "        self.pending.clear();"
try "store: the horizon passes the checkpoint" nadb-store power_cut_store $L "saturating_sub(self.opts.history).min(self.checkpoint);" "saturating_sub(self.opts.history);"
try "store: an error of a table's sync is ignored" nadb-store disk_errors_store $B "        crate::waits::TABLE_SYNCS.time(|| self.w.get_ref().sync_all())?;
" "        let _ = self.w.get_ref().sync_all();
"
# Snapshots.
try "snapshot: the copy's name is not synced" nadb power_cut_install $L "        disk::sync_parent(dir)?;
" ""
try "snapshot: a dropped copy keeps its marker" nadb power_cut_install $S "    if marker_path(dir).exists() {" "    if false {"
try "core: a copy removes what was confirmed past it" nadb-core what_was $N "|| index <= have || self.term_at(index) == Some(term) {" "|| index <= have {"
try "core: a new Peacekeeper forgets what is durable" nadb-core a_new_peacekeeper $N "self.instant_commit.max(self.durable_known).min(self.commit)" "self.instant_commit.min(self.commit)"
try "core: every old refusal is answered" nadb-core refusals $N "        if !current {" "        if false && !current {"
try "core: a promised node stands for election" nadb-core promise $N "if self.promised() && self.majority() > 1 {" "if false && self.promised() {"
try "core: a promised node votes in its own term" nadb-core promise $N "            if self.promised() {" "            if msg.term() > self.term && self.promised() {"
try "core: a copy is wanted that the log has passed" nadb-sim a_copy_while $N "at > self.snap_index && self.term_at(at) != Some(term)" "at > self.snap_index && term > 0"
Z=crates/nadb/src/start.rs
try "snapshot: a swap is not synced" nadb power_cut_install $S "    disk::rename(&copy, &live)?;
    disk::sync_dir(dir)" "    disk::rename(&copy, &live)"
try "snapshot: a swap does not look at the copy" nadb start::tests::swap $S "    if has != marked {" "    if false {"
try "start: any marked copy is taken" nadb power_cut_install $Z "Plan::Install(at, t) } else" "Plan::Finish } else"
try "start: a copy that is ahead is dropped" nadb power_cut_install $Z "let ahead = at > base.0" "let ahead = false && at > base.0"
try "start: a copy is not read in full" nadb start::tests::every $Z 'read("store.incoming", true)' 'read("store.incoming", false)'
try "start: the store before is not read in full" nadb start::tests::every $Z 'read("store.old", true)' 'read("store.old", false)'
try "start: one goes without a look at the other" nadb start::tests::every $Z 'match read("store", useful ||' 'match read("store", false && useful ||'
try "older: the MANIFEST" nadb start::tests::one $Z "is.number < log.number()" "false"
try "older: the vote file" nadb start::tests::one $W "        if now < seen {" "        if false {"
try "older: a segment" nadb start::tests::one $W "after.zip(g.term).is_some_and(|(a, t)| a != t)" "after.is_some_and(|_| false)"
try "store: tables without a name are removed" nadb-store unnamed $L "                disk::rename(&dir.join(name), &to)?;" "                let _ = &to; disk::remove_file(&dir.join(name))?;"
# An empty directory.
B2=crates/nadb/src/rebuild.rs
try "rebuild: it is called whole before its files are there" nadb power_cut_rebuild $B2 "    wal::save_base(dir, base)?;
" "    drop_file(dir, NOTE)?;
    wal::save_base(dir, base)?;
"
try "rebuild: the vote is free in the term it was told of" nadb power_cut_rebuild $B2 "voted_for: Some(me) }" "voted_for: None }"
# Whole nodes.
P=crates/nadb/src/parts.rs
try "parts: the old log goes before the new one is there" nadb power_cut_install $W "            let f = File::create(&path)?;
            disk::sync_dir(&self.wdir())?;" "            let f = File::create(&path)?;"
# (Equivalent: "the vote file says it before the name of node is synced": reading the vote file, just before, syncs the directory too.)
try "parts: a new directory counts before it is whole" nadb power_cut_first_start $B2 "    begin(dir)?;
    drop_file(dir, crate::waiting::FILE)?; // (of a cluster before)
    crate::order::claim(dir).map_err(io::Error::other)?;" "    clear(dir)?;
    drop_file(dir, crate::waiting::FILE)?;
    crate::order::claim(dir).map_err(io::Error::other)?;"
try "nodes: the store runs ahead of what a majority has" nadb power_cut_all_nodes $L "if *applied > durable)" "if *applied == 0 && durable == 0)"
try "nodes: jobs go on while the store is swapped" nadb power_cut_all_nodes $T "matches!(up.install, Some(Install::Committing))" "false"
try "nodes: the log is cut at a checkpoint not yet on the disk" nadb power_cut_one_node $L "    pub fn durable_checkpoint(&self) -> Version {
        self.durable_ckpt" "    pub fn durable_checkpoint(&self) -> Version {
        self.applied"
rm -rf "$keep" "$out"
echo "$missed missed, $spared expected to be"; [ "$missed" -eq 0 ]
