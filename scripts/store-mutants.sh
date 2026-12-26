#!/bin/bash
# Plant one bug at a time in nadb-store, expect the model test to fail.
# The "merge tie" mutant is expected to survive: no two sources ever hold the same
# (key, version), so the tie-break is a safety net that the model cannot reach.
cd "$(dirname "$0")/.." && source ~/.cargo/env
F=crates/nadb-store/src/lib.rs
ORIG=$(mktemp); cp $F $ORIG
try() { # name, python replace old, new
  python3 - "$2" "$3" <<'PY'
import sys; p='crates/nadb-store/src/lib.rs'; s=open(p).read(); o,n=sys.argv[1],sys.argv[2]
assert o in s, "pattern missing: "+o; open(p,'w').write(s.replace(o,n,1))
PY
  if NADB_STORE_SEEDS=60 timeout 300 cargo test --release -q -p nadb-store --test model model_many 2>&1 | grep -q "test result: ok"; then echo "MISSED: $1"; else echo "caught: $1"; fi
  cp $ORIG $F
}
try "gc drops newest version at/below horizon" "            self.kept_below = true;
            if r.val.is_some() || !self.bottom {
                return Some(r);
            }" "            self.kept_below = true;"
try "partial merge drops delete markers" "if r.val.is_some() || !self.bottom {" "if r.val.is_some() {"
try "compaction installs a stale run" "let Some(at) = at.filter(|_| gen == self.gen && n > 0) else {" "let Some(at) = at.or(Some(0)).filter(|_| n > 0) else {"
try "reads search tables oldest first" ".or_else(|| self.tables.iter().find_map(" ".or_else(|| self.tables.iter().rev().find_map("
try "merge tie keeps older source" ".then(o.src.cmp(&self.src))" ".then(self.src.cmp(&o.src))"
try "rollback forgets frozen memtable filter" "                if k.1 .0 <= to {
                    self.mem.insert(k.clone(), v.clone());" "                if true {
                    self.mem.insert(k.clone(), v.clone());"
try "flush checkpoint uses current applied" "                self.checkpoint = applied;" "                self.checkpoint = self.applied;"
cp $ORIG $F
cargo build --release -q -p nadb-store && cargo test --release -q -p nadb-store --no-run 2>/dev/null; cmp -s $F $ORIG && echo "restored and rebuilt"
