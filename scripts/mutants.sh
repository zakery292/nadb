#!/bin/bash
# Mutation check: each planted bug must be caught by some seed.
cd "$(dirname "$0")/.."; source ~/.cargo/env 2>/dev/null || true
N=${N:-30}
GOOD=$(mktemp)
cp crates/nadb-core/src/node.rs $GOOD
try() {
  python3 -c "import sys;p='crates/nadb-core/src/node.rs';s=open(p).read();assert sys.argv[1] in s;open(p,'w').write(s.replace(sys.argv[1],sys.argv[2],1))" "$2" "$3" || { echo "$1: PATTERN MISSING"; return; }
  cargo build --release -q 2>&1 | grep -E "^error" -A5
  caught=0; first=""; for s in $(seq 1 $N); do if timeout 15 ./target/release/nadb-sim --seed $s "${@:4}" 2>/dev/null | grep -q FAILED; then caught=$((caught+1)); [ -z "$first" ] && first=$s; fi; done
  echo "MUTANT [$1]: caught in $caught/$N seeds (first $first)"
  cp $GOOD crates/nadb-core/src/node.rs
}
try "default acks after leader memory only" "count(&received, i, false) >= maj" "count(&received, i, false) >= 1"
try "witness gets unflushed entries" "            self.flushed
        } else {
            self.last_index()" "            self.last_index()
        } else {
            self.last_index()"
try "instant ignores disk" "count(&flushed, i, false) >= maj && count(&flushed, i, true) >= 1" "count(&received, i, false) >= maj" --mode chaos
try "vote ignores log freshness" "
            && self.up_to_date(last_term, last_index)" ""
try "recovering node may vote (3d)" "(self.recovery.is_none() || self.kind == NodeKind::Witness)
            && self.up_to_date" "self.up_to_date" --topology 3d
# (Rare: 1 of 1000 seeds, the 137th.)
N=$((N > 140 ? N : 140)) try "recovering node may vote (4d1w)" "(self.recovery.is_none() || self.kind == NodeKind::Witness)
            && self.up_to_date" "self.up_to_date" --topology 4d1w
try "recovering node may stand for election" "                } else if self.kind == NodeKind::Data && self.now >= self.election_due {" "                }
                if self.kind == NodeKind::Data && self.now >= self.election_due {"
try "no current-term commit rule (3d)" "if self.term_at(i) == Some(self.term) && default_ok(i)" "if default_ok(i)" --topology 3d
try "no current-term commit rule (4d1w)" "if self.term_at(i) == Some(self.term) && default_ok(i)" "if default_ok(i)" --topology 4d1w
try "compaction ignores durable commit" ".min(self.flushed).min(self.durable_index())" ".min(self.flushed)" --mode chaos
# Equivalent (0 expected): compaction is also capped at the applied index, which only ever covers committed, matching entries.
try "follower trusts durable past its matched log" "self.durable_known.max(durable.min(self.verified.1))" "self.durable_known.max(durable)"
# Equivalent for safety (0 expected): the follower then rejects the Append and the Peacekeeper resends from its base; only slower.
try "old entries before the base not skipped" "            entries.retain(|e| e.index > self.snap_index);
" ""
try "snapshot install keeps no base" "        self.snap_index = index;
        self.snap_term = term;
        self.out.push(Output::LogBase { index, term });
        self.flushed = self.flushed.max(index);" "        self.out.push(Output::LogBase { index, term });
        self.flushed = self.flushed.max(index);"
try "leader durable = commit (not instant)" "            self.instant_commit
        } else {
            self.durable_known" "            self.commit
        } else {
            self.durable_known" --mode chaos
# Nodes that come back without files (docs/02 5). "Old acks count" and a kept vote need late messages: crates/nadb-core/tests/restart.rs.
try "a node without files gets a state too early" "(self.instant_commit >= r.1, r.1)" "(true, r.1)" --wipes
try "a node without files gets a state too early (five members)" "(self.instant_commit >= r.1, r.1)" "(true, r.1)" --spent --topology 5d
# Equivalent (0 expected): rebuild_hears asking for one member only, also with --spent --wipes. A majority without the node confirms the entry
# logged for it; whoever got its forgotten vote in a later term needs one of those too, who would have to go back a term.
# (A failed fetch keeping a newer offer pending is pinned by crates/nadb-core/tests/snapshot_retry.rs: the simulator rarely reaches it.)
cargo build --release -q; diff -q crates/nadb-core/src/node.rs $GOOD && echo restored
