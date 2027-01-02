#!/bin/bash
# Plant one bug at a time in nadb-store, expect the store tests (model + levels) to fail.
# The "merge tie" mutant is expected to survive: no two sources ever hold the same
# (key, version), so the tie-break is a safety net that the model cannot reach.
cd "$(dirname "$0")/.." && source ~/.cargo/env
# usage: store-mutants.sh [part of a name]
only=${1:-}
F=crates/nadb-store/src/lib.rs
ORIG=$(mktemp); OUT=$(mktemp); cp $F $ORIG; trap 'cp $ORIG $F' EXIT
failed="^test result: FAILED|(---|\.\.\.) FAILED"
bad=0; MAY_SURVIVE="merge tie keeps older source"
# The tests have to pass without a bug first.
NADB_STORE_SEEDS=60 cargo test --release -q -p nadb-store > $OUT 2>&1 || { echo "the tests fail without any bug planted"; tail -5 $OUT; exit 2; }
try() { # name, python replace old, new
  [[ "$1" == *"$only"* ]] || return 0
  if ! python3 - "$2" "$3" "$F" <<'PY'
import sys; o,n,p=sys.argv[1:]; s=open(p).read()
assert o in s, "pattern missing: "+o; open(p,'w').write(s.replace(o,n,1))
PY
  then echo "NOT PLANTED, says nothing: $1"; bad=1; return 0; fi
  if ! cargo test --release -q -p nadb-store --no-run > $OUT 2>&1; then echo "DOES NOT COMPILE, says nothing: $1"; bad=1
  else
    # The model first: with some bugs another test waits for ever or takes all
    # memory. And some tests expect a panic: only a test that failed counts.
    for t in "--test model" ""; do
      NADB_STORE_SEEDS=60 timeout 150 cargo test --release -q -p nadb-store $t -- --nocapture > $OUT 2>&1; rc=$?
      [ $rc = 0 ] || break
    done
    if [ $rc = 124 ] && ! grep -qE "$failed" $OUT; then echo "TIMEOUT, says nothing: $1"; bad=1
    elif [ $rc = 0 ]; then echo "MISSED: $1"; [ "$1" = "$MAY_SURVIVE" ] || bad=1
    elif grep -qE "$failed" $OUT; then echo "caught: $1 ($(grep -a -m1 -A1 "panicked at" $OUT | tail -1 | cut -c1-90))"
    else echo "FAILED WITHOUT A TEST, says nothing: $1"; bad=1; fi
  fi
  cp $ORIG $F
}
try "gc drops newest version at/below horizon" "            self.kept_below = true;
            if r.val.is_some() || !self.bottom {
                return Some(r);
            }" "            self.kept_below = true;"
try "partial merge drops delete markers" "if r.val.is_some() || !self.bottom {" "if r.val.is_some() {"
try "compaction installs a stale result" "if gen != self.gen || input_ids.is_empty() || !input_ids.iter().all(present)" "if input_ids.is_empty()"
try "reads search level 0 oldest first" ".or_else(|| self.l0.iter().find_map(" ".or_else(|| self.l0.iter().rev().find_map("
try "reads search deeper levels first" "                self.levels.iter().find_map(|lv| {" "                self.levels.iter().rev().find_map(|lv| {"
try "every merge counts as the bottom" "let bottom = self.levels[target..].iter().flatten().all(|t| !t.overlaps(&lo, &hi));" "let bottom = true;"
try "trivial move ignores overlap below" "if lower.is_empty() && upper.len() == 1 {" "if upper.len() == 1 {"
try "level 0 merges only its newest table" "                self.l0.to_vec()
            } else {" "                self.l0[..1].to_vec()
            } else {"
try "lower overlap misses the edge tables" "self.levels[target - 1].iter().filter(|t| t.overlaps(&lo, &hi))" "self.levels[target - 1].iter().filter(|t| t.first_key > lo && t.last_key < hi)"
try "merge tie keeps older source" ".then(o.src.cmp(&self.src))" ".then(self.src.cmp(&o.src))"
try "rollback forgets the memtable filter" ".flat_map(|m| m.iter()).filter(|r| r.ver <= to)" ".flat_map(|m| m.iter())"
try "rollback drops the frozen memtable" "imm.iter().chain([&mem]).flat_map" "[&mem].into_iter().flat_map"
try "view get ignores its version in the memtable" "if let Some(r) = m.get(key, self.at) {" "if let Some(r) = m.get(key, Version::MAX) {"
try "view count ignores its version" "if *ver <= self.at && decided" "if decided"
try "flush checkpoint uses current applied" "                self.checkpoint = applied;" "                self.checkpoint = self.applied;"
cp $ORIG $F
# The companions of table files (slim.rs).
in_file() { cp $ORIG $F; F=crates/nadb-store/src/$1; cp $F $ORIG; }
try "slim: a narrow view misses the last table" "v.partition_point(|t| t.first_key < hi)" "v.partition_point(|t| t.last_key < hi)"
try "slim: a narrow view forgets level 0" "let l0 = Arc::new(l0().map(&mut of).collect());" "let l0 = Arc::new(l0().map(&mut of).take(0).collect());"
in_file slim.rs
try "slim: it is read for a column it left out" "any(|(n, need)| *need && *n > 0)" "any(|(n, need)| *need && *n > u64::MAX - 1)"
try "slim: another table's is taken" ".strip_suffix(&foot[..])?.strip_suffix(&id.to_le_bytes())?" ".split_at(len as usize - foot.len() - 8).0"
try "slim: its checksum is not tested" "if fnv64(b).to_le_bytes() != sum {" "if false && fnv64(b).to_le_bytes() != sum {"
try "slim: a block made again has a row too many" "table::order(&r.key, r.ver, k, v) != std::cmp::Ordering::Less" "table::order(&r.key, r.ver, k, v) == std::cmp::Ordering::Greater"
in_file apart.rs
try "slim: it stays when its table goes" "for own in [name(id), crate::slim::name(id)] {" "for own in [name(id)] {"
in_file lib.rs
cargo build --release -q -p nadb-store && cargo test --release -q -p nadb-store --no-run 2>/dev/null; cmp -s $F $ORIG && echo "restored and rebuilt"
exit $bad
