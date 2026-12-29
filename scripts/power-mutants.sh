#!/bin/bash
# Plant one bug at a time in the code that keeps files safe; the power cut and
# disk error tests must fail (docs/00, T4). SEEDS=n (default 300) per test.
# usage: power-mutants.sh [part of a name]
cd "$(dirname "$0")/.."; source ~/.cargo/env 2>/dev/null || true
only=${1:-}; out=$(mktemp); keep=$(mktemp -d); missed=0
W=crates/nadb/src/wal.rs; S=crates/nadb/src/snapshot.rs; L=crates/nadb-store/src/lib.rs; B=crates/nadb-store/src/table.rs; T=crates/nadb/src/power_tests.rs
try() { # name, package, test, file, old, new
  [[ "$1" == *"$only"* ]] || return 0
  cp "$4" "$keep/f"
  python3 - "$4" "$5" "$6" <<'PY' || { echo "$1: PATTERN MISSING"; missed=$((missed+1)); return; }
import sys; p,o,n=sys.argv[1:]; s=open(p).read()
assert s.count(o)>=1, "pattern missing: "+o; open(p,'w').write(s.replace(o,n,1))
PY
  NADB_POWER_SEEDS=${SEEDS:-300} timeout 900 cargo test --release -q -j "${JOBS:-2}" -p "$2" "$3" -- --nocapture >"$out" 2>&1
  local n; n=$(grep -c ': seed [0-9]*: ' "$out")
  if [ "$n" -gt 0 ]; then echo "caught: $1 ($3, $n seeds, first$(grep -m1 -o ' seed [0-9]*: .*' "$out" | cut -c1-150))"
  elif grep -q "^error" "$out" && ! grep -q "test result" "$out"; then echo "DOES NOT BUILD: $1"; grep -m1 -A6 "^error" "$out"; missed=$((missed+1))
  else echo "MISSED: $1"; missed=$((missed+1)); fi
  cp "$keep/f" "$4"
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
try "mark: the base's name is not synced at a start" nadb power_cut_log $W "        // middle of its first save and then a power cut there was neither.)
        disk::sync_dir(dir)?;" ""
try "log: a sync does not sync the segment" nadb power_cut_log $W "        self.file.get_ref().sync_data()?;
" ""
try "log: a sync forgets the segments before" nadb power_cut_log $W "        for f in self.unsynced.drain(..) {
            f.sync_data()?;
        }" "        self.unsynced.clear();"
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
try "log: a new log's directory is not synced" nadb power_cut_log $W "        disk::sync_dir(dir)?;
        let active" "        let active"
try "log: segments go before the base is written" nadb power_cut_log $W "        save_base(&self.dir, base)?;
        self.base = base;" "        for s in self.segs.iter().filter(|s| s.last() <= base.0) {
            let _ = disk::remove_file(&s.path);
        }
        disk::sync_dir(&self.wdir())?;
        save_base(&self.dir, base)?;
        self.base = base;"
try "log: an install writes the base before it empties the log" nadb power_cut_log $W "        self.truncate(self.base.0 + 1)?;
        self.set_base(base)" "        self.set_base(base)?;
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
try "log: an error of a sync is ignored" nadb disk_errors_log $W "        self.file.get_ref().sync_data()?;
" "        let _ = self.file.get_ref().sync_data();
"
# The store.
try "store: a table is renamed before its sync" nadb-store power_cut_store $B "        self.w.get_ref().sync_all()?;
" ""
try "store: a table's name is not synced" nadb-store power_cut_store $B "        disk::sync_dir(&self.dir)?;
" ""
try "store: the MANIFEST is not synced" nadb-store power_cut_store $L "                f.sync_all()?;
" ""
try "store: the MANIFEST's name is not synced" nadb-store power_cut_store $L "            disk::sync_dir(dir)?;
            *w = seq;" "            *w = seq;"
try "store: replaced tables go before the MANIFEST" nadb-store power_cut_store $L "    {
        let mut w = written" "    for id in delete {
        let _ = disk::remove_file(&table_path(dir, *id));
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
try "store: the horizon passes the checkpoint" nadb-store power_cut_store $L ".min(self.checkpoint);
            if let" ";
            if let"
try "store: an error of a table's sync is ignored" nadb-store disk_errors_store $B "        self.w.get_ref().sync_all()?;
" "        let _ = self.w.get_ref().sync_all();
"
# Snapshots.
try "snapshot: the copy's name is not synced" nadb power_cut_install $L "        disk::sync_parent(dir)?;
" ""
try "snapshot: a dropped copy keeps its marker" nadb power_cut_install $S "    if marker_path(dir).exists() {" "    if false {"
try "snapshot: the marker goes before the swap is synced" nadb power_cut_install $S "    disk::sync_dir(dir)?;
    // (Not before: without it the copy would be thrown away on a start.)
    let _ = disk::remove_file(&live.join(\"SNAPSHOT\"));" "    let _ = disk::remove_file(&live.join(\"SNAPSHOT\"));
    disk::sync_dir(dir)?;"
try "snapshot: any marked copy is taken" nadb power_cut_install $S "Some(m) if m == base => {" "Some(m) if m.0 > 0 => {"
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
try "parts: the vote file says it before node is synced" nadb power_cut_first_start $P "        disk::rename(&tmp, &dir.join(NODE))?;
        disk::sync_dir(dir)?;" "        disk::rename(&tmp, &dir.join(NODE))?;"
try "parts: a new directory counts before it is whole" nadb power_cut_first_start $B2 "    begin(dir)?;
    crate::order::claim(dir).map_err(io::Error::other)?;" "    clear(dir)?;
    crate::order::claim(dir).map_err(io::Error::other)?;"
try "nodes: the store runs ahead of what a majority has" nadb power_cut_all_nodes $L "if *applied > durable)" "if *applied == 0 && durable == 0)"
try "nodes: jobs go on while the store is swapped" nadb power_cut_all_nodes $T "matches!(up.install, Some(Install::Committing))" "false"
try "nodes: the log is cut at a checkpoint not yet on the disk" nadb power_cut_one_node $L "    pub fn durable_checkpoint(&self) -> Version {
        self.durable_ckpt" "    pub fn durable_checkpoint(&self) -> Version {
        self.applied"
rm -rf "$keep" "$out"
echo "$missed missed"; [ "$missed" -eq 0 ]
