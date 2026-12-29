#!/bin/bash
# Plants one bug at a time in the consensus code: the simulator must notice each.
cd "$(dirname "$0")/.."; source ~/.cargo/env 2>/dev/null || true
# N seeds for each bug (default 300), J at a time. Exits 1 if a bug was missed, did not compile, or its place in the
# source is gone: each of these says nothing about the tests. `same`: a change that breaks no promise, 0 expected.
N=${N:-300}; J=${J:-3}; bad=0
F=crates/nadb-core/src/node.rs
GOOD=$(mktemp); cp $F $GOOD; trap 'cp $GOOD $F' EXIT
try() {
  local name=$1 want=caught; shift; [ "$name" = same ] && { want=same; name=$1; shift; }
  python3 -c "import sys;p='$F';s=open(p).read();sys.exit(1) if sys.argv[1] not in s else open(p,'w').write(s.replace(sys.argv[1],sys.argv[2],1))" "$1" "$2" || { echo "NOT PLANTED, its place in the source is gone: $name"; bad=1; return; }
  if ! cargo build --release -q -p nadb-sim > $GOOD.out 2>&1; then echo "DOES NOT COMPILE, says nothing: $name"; bad=1; cp $GOOD $F; return; fi
  export SAYS
  local hit; hit=$(for s in $(seq 1 $N); do echo $s; done | xargs -P $J -I{} sh -c 's=$1; shift; timeout 15 ./target/release/nadb-sim --seed $s "$@" 2>/dev/null | grep -q "${SAYS:-FAILED}" && echo $s; true' _ {} "${@:3}" | sort -n)
  local c=$(echo -n "$hit" | grep -c .)
  if [ $want = same ]; then echo "no promise broken, $c of $N seeds: $name"; [ $c = 0 ] || bad=1
  elif [ $c = 0 ]; then echo "MISSED in $N seeds: $name"; bad=1
  else echo "caught in $c of $N seeds, first $(echo "$hit" | head -1): $name"; fi
  cp $GOOD $F
}
try "default acks after leader memory only" "count(&received, i, false) >= maj" "count(&received, i, false) >= 1"
try "witness gets unflushed entries" "            self.flushed
        } else {
            self.last_index()" "            self.last_index()
        } else {
            self.last_index()"
try "instant ignores disk" "count(&flushed, i, false) >= maj && count(&flushed, i, true) >= 1" "count(&received, i, false) >= maj" --mode chaos
try "instant ignores disk (3d)" "count(&flushed, i, false) >= maj && count(&flushed, i, true) >= 1" "count(&received, i, false) >= maj" --mode chaos --topology 3d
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
# Rare in this shape: 4 of 3000 seeds, the first is 504.
N=$((N * 4)) try "no current-term commit rule (4d1w)" "if self.term_at(i) == Some(self.term) && default_ok(i)" "if default_ok(i)" --topology 4d1w
try "compaction ignores durable commit" ".min(self.flushed).min(self.durable_index())" ".min(self.flushed)" --mode chaos
# Equivalent (0 expected): compaction is also capped at the applied index, which only ever covers committed, matching entries.
try same "follower trusts durable past its matched log" "self.durable_known.max(durable.min(self.verified.1))" "self.durable_known.max(durable)"
# Equivalent for safety (0 expected): the follower then rejects the Append and the Peacekeeper resends from its base; only slower.
try same "old entries before the base not skipped" "            entries.retain(|e| e.index > self.snap_index);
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
# The vote of a node that recovers (docs/02 5). Many of these runs rightly stand still at the end, so it is looked for what they say.
SAYS="VOTE OF A" try "it led, kept over a crash" "            led: 0,
" "            led: if hard.voted_for == Some(id) { hard.term } else { 0 },
" --again --mode chaos --topology 3d
SAYS="VOTE OF A" try "it led, in whatever term" "led != 0 && led + 1 == term)" "led != 0)" --again --mode chaos --topology 3d
# (Given though its own vote file says no: pinned by crates/nadb-core/tests/vote_again.rs. Here the candidate has heard of the later term by the
# probe that told it to ask.)
# (What a majority that crashed asks of a third node that is up is pinned by crates/nadb-core/tests/silent.rs: 1 of 2000 seeds here.)
# Equivalent (0 expected): rebuild_hears asking for one member only, also with --spent --wipes. A majority without the node confirms the entry
# logged for it; whoever got its forgotten vote in a later term needs one of those too, who would have to go back a term.
# (A failed fetch keeping a newer offer pending is pinned by crates/nadb-core/tests/snapshot_retry.rs: the simulator rarely reaches it.)
cp $GOOD $F; cargo build --release -q -p nadb-sim
exit $bad
