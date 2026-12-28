#!/bin/bash
# Plant one bug at a time in nadb-store, expect the store tests (model + levels) to fail.
# The "merge tie" mutant is expected to survive: no two sources ever hold the same
# (key, version), so the tie-break is a safety net that the model cannot reach.
cd "$(dirname "$0")/.." && source ~/.cargo/env
F=crates/nadb-store/src/lib.rs
ORIG=$(mktemp); OUT=$(mktemp); cp $F $ORIG; trap 'cp $ORIG $F' EXIT
bad=0; MAY_SURVIVE="merge tie keeps older source"
# The tests have to pass without a bug first.
NADB_STORE_SEEDS=60 cargo test --release -q -p nadb-store > $OUT 2>&1 || { echo "the tests fail without any bug planted"; tail -5 $OUT; exit 2; }
try() { # name, python replace old, new
  python3 - "$2" "$3" <<'PY'
import sys; p='crates/nadb-store/src/lib.rs'; s=open(p).read(); o,n=sys.argv[1],sys.argv[2]
assert o in s, "pattern missing: "+o; open(p,'w').write(s.replace(o,n,1))
PY
  if ! cargo test --release -q -p nadb-store --no-run > $OUT 2>&1; then echo "DOES NOT COMPILE, says nothing: $1"; bad=1
  else
    NADB_STORE_SEEDS=60 timeout 150 cargo test --release -q -p nadb-store -- --nocapture > $OUT 2>&1; rc=$?
    if [ $rc = 124 ] && ! grep -q "panicked at" $OUT; then echo "TIMEOUT, says nothing: $1"; bad=1
    elif [ $rc = 0 ]; then echo "MISSED: $1"; [ "$1" = "$MAY_SURVIVE" ] || bad=1
    elif grep -qE "^test result: FAILED|panicked at" $OUT; then echo "caught: $1 ($(grep -a -m1 -A1 "panicked at" $OUT | tail -1 | cut -c1-90))"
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
try "level 0 merges only its newest table" "                self.l0.clone()
            } else {" "                vec![self.l0[0].clone()]
            } else {"
try "lower overlap misses the edge tables" "self.levels[target - 1].iter().filter(|t| t.overlaps(&lo, &hi))" "self.levels[target - 1].iter().filter(|t| t.first_key > lo && t.last_key < hi)"
try "merge tie keeps older source" ".then(o.src.cmp(&self.src))" ".then(self.src.cmp(&o.src))"
try "rollback forgets the memtable filter" ".flat_map(|m| m.iter()).filter(|r| r.ver <= to)" ".flat_map(|m| m.iter())"
try "rollback drops the frozen memtable" "imm.iter().chain([&mem]).flat_map" "[&mem].into_iter().flat_map"
try "view get ignores its version in the memtable" "if let Some(r) = m.get(key, self.at) {" "if let Some(r) = m.get(key, Version::MAX) {"
try "view count ignores its version" "if *ver <= self.at && decided" "if decided"
try "flush checkpoint uses current applied" "                self.checkpoint = applied;" "                self.checkpoint = self.applied;"
cp $ORIG $F
cargo build --release -q -p nadb-store && cargo test --release -q -p nadb-store --no-run 2>/dev/null; cmp -s $F $ORIG && echo "restored and rebuilt"
exit $bad
