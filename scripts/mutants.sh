#!/bin/bash
# Plants one bug at a time in the consensus code: the simulator or a named core test must notice each.
cd "$(dirname "$0")/.."; source ~/.cargo/env 2>/dev/null || true
# N seeds for each bug (default 300), J at a time. Exits 1 if a bug was missed, did not compile, or its place in the
# source is gone: each of these says nothing about the tests. `same`: a change that breaks no promise, 0 expected.
N=${N:-300}; J=${J:-3}; bad=0
F=crates/nadb-core/src/node.rs
work=$(mktemp -d) || exit 1
GOOD=$work/original
cp "$F" "$GOOD" || exit 1
trap 'cp "$GOOD" "$F"; rm -f "$GOOD" "$GOOD.out"; rmdir "$work"' EXIT

# Only the named test failing counts. A missing test, compile error or a
# test already failing on the original source is a failure of the check.
core_test() {
  local suite=${1%:*} test=${1#*:} expected=$2 rc=0
  cargo test -p nadb-core --test "$suite" -- "$test" --exact --color never > "$GOOD.out" 2>&1 || rc=$?
  if [ "$expected" = ok ]; then
    [ "$rc" = 0 ] && grep -Fxq "test $test ... ok" "$GOOD.out"
  else
    [ "$rc" = 101 ] && grep -Fxq "test $test ... FAILED" "$GOOD.out"
  fi
}

# CHECK names an additional core test. With no simulator flags and ONLY_CORE,
# the fault is checked by that test alone.
CHECK= ONLY_CORE=

try() {
  local name=$1 want=caught; shift; [ "$name" = same ] && { want=same; name=$1; shift; }
  if [ -n "$CHECK" ] && ! core_test "$CHECK" ok; then
    echo "BASELINE FAILED: $CHECK for $name"; tail -20 "$GOOD.out"; bad=1; return
  fi
  python3 -c "import sys;p='$F';s=open(p).read();sys.exit(1) if sys.argv[1] not in s else open(p,'w').write(s.replace(sys.argv[1],sys.argv[2],1))" "$1" "$2" || { echo "NOT PLANTED, its place in the source is gone: $name"; bad=1; return; }
  if [ -n "$CHECK" ]; then
    if core_test "$CHECK" FAILED; then
      echo "caught by $CHECK: $name"
    else
      echo "NOT CAUGHT by $CHECK: $name"; tail -20 "$GOOD.out"; bad=1
    fi
    if [ -n "$ONLY_CORE" ]; then cp "$GOOD" "$F" || exit 1; return; fi
  fi
  if ! cargo build --release -q -p nadb-sim > "$GOOD.out" 2>&1; then echo "DOES NOT COMPILE, says nothing: $name"; bad=1; cp "$GOOD" "$F" || exit 1; return; fi
  export SAYS
  local hit; hit=$(for s in $(seq 1 $N); do echo $s; done | xargs -P $J -I{} sh -c 's=$1; shift; timeout 15 ./target/release/nadb-sim --seed $s "$@" 2>/dev/null | grep -q "${SAYS:-FAILED}" && echo $s; true' _ {} "${@:3}" | sort -n)
  local c=$(echo -n "$hit" | grep -c .)
  if [ $want = same ]; then echo "no promise broken, $c of $N seeds: $name"; [ $c = 0 ] || bad=1
  elif [ "$c" = 0 ] && [ -n "$CHECK" ]; then echo "0 of $N seeds, see core test above: $name"
  elif [ $c = 0 ]; then echo "MISSED in $N seeds: $name"; bad=1
  else echo "caught in $c of $N seeds, first $(echo "$hit" | head -1): $name"; fi
  cp "$GOOD" "$F" || exit 1
}
try "default acks after leader memory only" "count(&received, i, false) >= copies" "count(&received, i, false) >= 1"
CHECK=refused_votes:with_one_node_missing_a_default_write_waits_for_the_disks try "default acks from two memories of three (3d)" "maj.max(self.n_data().min(3))" "maj" --mode chaos --topology 3d
try "witness gets unflushed entries" "            self.flushed
        } else {
            self.last_index()" "            self.last_index()
        } else {
            self.last_index()"
try "instant ignores disk" "count(&flushed, i, false) >= maj && count(&flushed, i, true) >= 1" "count(&received, i, false) >= maj" --mode chaos
try "instant ignores disk (3d)" "count(&flushed, i, false) >= maj && count(&flushed, i, true) >= 1" "count(&received, i, false) >= maj" --mode chaos --topology 3d
try "vote ignores log freshness" "
            && self.up_to_date(last_term, last_index)" ""
can_vote="(self.recovery.is_none() || self.kind == NodeKind::Witness || led != 0 && led + 1 == term)
            && self.up_to_date"
CHECK=vote_again:only_for_the_one_that_led_the_term_before try "recovering node may vote (3d)" "$can_vote" "self.up_to_date" --topology 3d
CHECK=vote_again:recovery_refuses_a_candidate_that_never_led_in_4d1w N=$((N > 140 ? N : 140)) try "recovering node may vote (4d1w)" "$can_vote" "self.up_to_date" --topology 4d1w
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
CHECK=vote_again:a_crash_ends_it SAYS="VOTE OF A" try "it led, kept over a crash" "            led: 0,
" "            led: if hard.voted_for == Some(id) { hard.term } else { 0 },
" --again --mode chaos --topology 3d
# (Since a write in memory has to be with all three, this one loses nothing the simulator sees: 61 of 1,500 seeds before, 0 now.)
CHECK=vote_again:only_for_the_one_that_led_the_term_before SAYS="VOTE OF A" try "it led, in whatever term" "led != 0 && led + 1 == term)" "led != 0)" --again --mode chaos --topology 3d
# (Given though its own vote file says no: pinned by crates/nadb-core/tests/vote_again.rs. Here the candidate has heard of the later term by the
# probe that told it to ask.)
# Delayed and missing messages in specific rounds. Exercise these directly
# even when the simulator never reorders messages across two rounds.
ONLY_CORE=1 CHECK=silent:a_late_reply_cannot_lower_the_voting_bar try "accept a reply from an earlier round" \
  "if nonce != rec.nonce {" "if nonce >> NONCE_BITS != rec.nonce >> NONCE_BITS {"
ONLY_CORE=1 CHECK=late_append:an_append_from_before_the_crash_does_not_end_the_recovery try "an Append sent before the crash ends the recovery" \
  "rec.answered.get(&from).is_some_and(|&then| self.verified.1 >= target.max(then))" "self.verified.1 >= target"
ONLY_CORE=1 CHECK=silent:what_it_said_once_is_the_bar try "lower the remembered voting bar by one" \
  "rec.known.values().copied()" "rec.known.values().map(|&(t, i)| (t, i.saturating_sub(1)))"
ONLY_CORE=1 CHECK=silent:a_silent_third_node_is_asked_for_a_while try "overlook one silent peer" \
  "others.iter().all(|p| rec.replies.contains_key(p) || rec.known.contains_key(p))" \
  "others.iter().filter(|p| !rec.replies.contains_key(*p) && !rec.known.contains_key(*p)).count() <= 1"
ONLY_CORE=1 CHECK=silent:a_rebuild_request_is_not_a_healthy_reply try "count a wiped node as healthy" \
  "Input::Rebuild { node, start } => self.on_rebuild(node, start)," \
  "Input::Rebuild { node, start } => {
                if let Some(rec) = &self.recovery {
                    self.on_recovery_resp(node, rec.nonce, false, 0, 0);
                }
                self.on_rebuild(node, start);
            }"
ONLY_CORE=1 CHECK=restart:a_wiped_node_gets_a_state_and_counts_again try "count an answer sent before a wipe" \
  "if success && received < p.floor {" "if success && received + 1 < p.floor {"
# What a data node has shown it can do (docs/14-triggers.md section 5).
ONLY_CORE=1 CHECK=lease:a_feature_counts_only_when_every_data_node_shows_it try "a feature outlives the link it was shown over" \
  "                    p.features = 0;" ""
ONLY_CORE=1 CHECK=lease:a_feature_counts_only_when_every_data_node_shows_it try "a node of 0.1.3 counts as one with triggers" \
  "p.features & feature == 0" "p.features == 0"
# Equivalent (0 expected): rebuild_hears asking for one member only, also with --spent --wipes. A majority without the node confirms the entry
# logged for it; whoever got its forgotten vote in a later term needs one of those too, who would have to go back a term.
# (A failed fetch keeping a newer offer pending is pinned by crates/nadb-core/tests/snapshot_retry.rs: the simulator rarely reaches it.)
cp "$GOOD" "$F" && cargo build --release -q -p nadb-sim || exit 1
exit $bad
