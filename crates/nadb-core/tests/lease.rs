//! The read lease (docs/16-read-lease.md, P428): a Peacekeeper may read on
//! its own only while a majority is bound to it by echoed promises.

use nadb_core::{mark, Config, FEATURE_LEASE, FEATURE_TRIGGERS, MARK, Input, Message, Node, NodeKind, Output, ReadProof, Role};

const ET: u64 = 300_000;

fn cfg() -> Config {
    Config { election_timeout: ET, heartbeat: ET / 5, ..Config::default() }
}

fn members() -> Vec<(u32, NodeKind)> {
    vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)]
}

/// Flushes as the driver would, and gives the outputs back.
fn drive(n: &mut Node, now: u64, input: Input) -> Vec<Output> {
    let mut outs = n.step(now, input);
    let mut i = 0;
    while i < outs.len() {
        if let Output::Flush { seq } = outs[i] {
            let more = n.step(now, Input::FlushDone { seq });
            outs.extend(more);
        }
        i += 1;
    }
    outs
}

/// Node 0 elected by node 1, at about `ET * 2`.
fn leader() -> (Node, u64) {
    let mut n = Node::new(0, members(), cfg(), 0, 7);
    let mut now = 0;
    while n.role() != Role::Leader {
        now += 10_000;
        assert!(now < 10 * ET, "no election");
        let mut outs = drive(&mut n, now, Input::Tick);
        while let Some(o) = outs.pop() {
            if let Output::Send { to: 1, msg } = o {
                let answer = match msg {
                    Message::PreVote { term, .. } => Message::PreVoteResp { term, granted: true, current: term - 1 },
                    Message::RequestVote { term, .. } => Message::Vote { term, granted: true },
                    _ => continue,
                };
                outs.extend(drive(&mut n, now, Input::Receive { from: 1, msg: answer }));
            }
        }
    }
    (n, now)
}

/// A successful answer of `from` to an Append sent at `sent`.
fn answer(n: &mut Node, now: u64, from: u32, marked: bool, sent: Option<u64>) -> Vec<Output> {
    let (term, last) = (n.term(), n.last_index());
    let rejected = if marked { mark(ET) } else { 0 };
    drive(n, now, Input::Receive { from, msg: Message::AppendResp { term, success: true, received: last, flushed: last, rejected, echo: sent } })
}

#[test]
fn no_lease_without_an_echo_and_none_after_it_runs_out() {
    let (mut n, t) = leader();
    assert_eq!(n.read_proof(t), ReadProof::Round, "nobody echoed yet: closed");
    // Marked, but its Append carried no `sent` (an unproven link): nothing.
    answer(&mut n, t + 1_000, 1, true, None);
    assert_eq!(n.read_proof(t + 1_000), ReadProof::Round);
    // Echo of an Append sent at t: bound until t + ET/2.
    answer(&mut n, t + 2_000, 2, true, Some(t));
    assert_eq!(n.read_proof(t + 2_000), ReadProof::Lease { until: t + ET / 2 });
    assert_eq!(n.read_proof(t + ET / 2 - 1), ReadProof::Lease { until: t + ET / 2 });
    assert_eq!(n.read_proof(t + ET / 2), ReadProof::Round, "the lease is over at its end");
}

#[test]
fn no_lease_before_its_own_entry_is_committed() {
    let (mut n, t) = leader();
    // An echo, but the answer says nothing is on that voter yet.
    let term = n.term();
    drive(&mut n, t + 1_000, Input::Receive { from: 2, msg: Message::AppendResp { term, success: true, received: 0, flushed: 0, rejected: mark(ET), echo: Some(t) } });
    assert!(n.commit_index() < n.last_index());
    assert_eq!(n.read_proof(t + 1_000), ReadProof::Round);
}

#[test]
fn only_proven_old_voters_read_as_before_and_silence_never_does() {
    let (mut n, t) = leader();
    // One answered without the mark, the other is silent: closed.
    answer(&mut n, t + 1_000, 1, false, None);
    assert_eq!(n.read_proof(t + 1_000), ReadProof::Round);
    // Both proven old: no lease can exist, reads are as before.
    answer(&mut n, t + 2_000, 2, false, None);
    assert_eq!(n.read_proof(t + 2_000), ReadProof::AsBefore);
    // One of them answers marked after all (upgraded): it echoes, a lease.
    answer(&mut n, t + 3_000, 2, true, Some(t + 2_500));
    assert_eq!(n.read_proof(t + 3_000), ReadProof::Lease { until: t + 2_500 + ET / 2 });
}

#[test]
fn a_round_is_confirmed_by_a_majority_echo_since_it_began() {
    let (mut n, t) = leader();
    let since = t + 10_000;
    let sent: Vec<u64> = n.round(since).into_iter().filter_map(|o| match o {
        Output::Send { msg: Message::Append { sent, .. }, .. } => sent,
        _ => None,
    }).collect();
    assert_eq!(sent, vec![since, since], "one heartbeat to each, sent now");
    assert!(!n.confirmed(since));
    answer(&mut n, since + 500, 1, true, Some(since - 1));
    assert!(!n.confirmed(since), "an echo of an older Append does not count");
    answer(&mut n, since + 600, 2, true, Some(since));
    assert!(n.confirmed(since));
}

#[test]
fn resign_frees_the_voters_and_a_late_release_does_nothing() {
    let (mut n, t) = leader();
    let outs = n.resign(t + 1_000);
    assert_eq!(n.role(), Role::Follower);
    let releases: Vec<u32> = outs.iter().filter_map(|o| match o {
        Output::Send { to, msg: Message::Release { .. } } => Some(*to),
        _ => None,
    }).collect();
    assert_eq!(releases, vec![1, 2]);

    // A voter promised to 0 of term 1 is free on its Release at once.
    let mut v = Node::new(2, members(), cfg(), 0, 9);
    let hb = |term| Message::Append { term, prev_index: 0, prev_term: 0, entries: vec![], commit: 0, leader_last: 0, durable: 0, sent: Some(ET) };
    drive(&mut v, ET + 1_000, Input::Receive { from: 0, msg: hb(1) });
    let pre = |v: &mut Node, now| drive(v, now, Input::Receive { from: 1, msg: Message::PreVote { term: 2, last_index: 9, last_term: 9, led: 0 } }).into_iter().any(|o| matches!(o, Output::Send { msg: Message::PreVoteResp { granted: true, .. }, .. }));
    assert!(!pre(&mut v, ET + 2_000), "promised");
    // A Release of another term does nothing.
    drive(&mut v, ET + 3_000, Input::Receive { from: 0, msg: Message::Release { term: 0 } });
    assert!(!pre(&mut v, ET + 4_000));
    drive(&mut v, ET + 5_000, Input::Receive { from: 0, msg: Message::Release { term: 1 } });
    assert!(pre(&mut v, ET + 6_000), "freed by its Peacekeeper's Release");
    // A heartbeat of that term repeated after the Release makes no new promise.
    drive(&mut v, ET + 7_000, Input::Receive { from: 0, msg: hb(1) });
    assert!(pre(&mut v, ET + 8_000), "a released term binds no more");
}

#[test]
fn what_a_link_proved_goes_with_it() {
    let (mut n, t) = leader();
    answer(&mut n, t + 1_000, 1, false, None);
    answer(&mut n, t + 2_000, 2, false, None);
    assert_eq!(n.read_proof(t + 2_000), ReadProof::AsBefore);
    // Voter 1's link ends (it restarts, perhaps as a new version, and is silent).
    drive(&mut n, t + 3_000, Input::LinkReset { peer: 1 });
    assert_eq!(n.read_proof(t + 3_000), ReadProof::Round, "an unknown voter is never taken as old");
    answer(&mut n, t + 4_000, 1, false, None);
    assert_eq!(n.read_proof(t + 4_000), ReadProof::AsBefore, "proven old again over its new link");
}

#[test]
fn a_round_confirms_nothing_before_its_own_entry_is_committed() {
    let (mut n, t) = leader();
    let since = t + 10_000;
    n.round(since);
    let term = n.term();
    for from in [1, 2] {
        drive(&mut n, since + 500, Input::Receive { from, msg: Message::AppendResp { term, success: true, received: 0, flushed: 0, rejected: mark(ET), echo: Some(since) } });
    }
    assert!(n.commit_index() < n.last_index());
    assert!(!n.confirmed(since), "a predecessor's commit may be unknown yet");
    answer(&mut n, since + 600, 1, true, Some(since));
    assert!(n.confirmed(since));
}

#[test]
fn a_witness_base_past_its_commit_keeps_what_it_confirmed() {
    // (Found by the simulator with nodes of different election times: the
    // tail went with the new base, but `verified` stayed past it, and the
    // next Append raised commit past the log's end. Since "a copy taken over
    // does not remove what the node confirmed past it" the tail stays: 3 was
    // confirmed to this Peacekeeper.)
    use nadb_core::Entry;
    let mut w = Node::new(2, members(), cfg(), 0, 3);
    let ap = |prev: u64, entries: Vec<Entry>, commit: u64| Message::Append { term: 1, prev_index: prev, prev_term: if prev == 0 { 0 } else { 1 }, entries, commit, leader_last: 3, durable: commit, sent: Some(ET) };
    let e = |i: u64| Entry::new(1, i, vec![i as u8]).metadata();
    drive(&mut w, ET, Input::Receive { from: 0, msg: ap(0, vec![e(1), e(2), e(3)], 1) });
    assert_eq!((w.last_index(), w.commit_index()), (3, 1));
    drive(&mut w, ET + 1, Input::Receive { from: 0, msg: Message::Snapshot { term: 1, index: 2, last_term: 1 } });
    assert_eq!((w.last_index(), w.commit_index()), (3, 1), "it has the entry at 2 and what follows");
    // A late Append from before the base, that says 3 is committed.
    drive(&mut w, ET + 2, Input::Receive { from: 0, msg: ap(0, vec![e(1)], 3) });
    assert!(w.commit_index() <= w.last_index());
}

/// No trigger is made before every other data node has shown, to this leader
/// and over the link there is now, that it runs them (docs/14-triggers.md).
#[test]
fn a_feature_counts_only_when_every_data_node_shows_it() {
    let (mut n, now) = leader();
    let lacks = |n: &Node| n.lacking(FEATURE_TRIGGERS);
    let says = |n: &mut Node, from: u32, success: bool, rejected: u64| {
        let (term, last) = (n.term(), n.last_index());
        drive(n, now, Input::Receive { from, msg: Message::AppendResp { term, success, received: last, flushed: last, rejected, echo: None } });
    };
    assert_eq!(lacks(&n), [1], "silent: not the witness, it never leads");
    // 0.1.2 marks nothing, 0.1.3 the lease only, 0.1.4 that it knows of them.
    for older in [0, MARK | FEATURE_LEASE | ET, MARK | FEATURE_LEASE | 1 << 49 | ET] {
        says(&mut n, 1, true, older);
        assert_eq!(lacks(&n), [1]);
    }
    // A refusal carries an index there, whatever its bits.
    says(&mut n, 1, false, u64::MAX);
    assert_eq!(lacks(&n), [1]);
    says(&mut n, 2, true, mark(ET));
    assert_eq!(lacks(&n), [1], "the witness's word is not the data node's");
    says(&mut n, 1, true, mark(ET));
    assert!(lacks(&n).is_empty() && n.lacking(1 << 56) == [1]);
    let words = nadb_core::FEATURE_FULLTEXT;
    assert!(n.lacking(words).is_empty());
    says(&mut n, 1, true, mark(ET) & !words);
    assert_eq!(n.lacking(words), [1]);
    says(&mut n, 1, true, mark(ET));
    // (0.1.7 has full-text indexes and procedures, and nothing of 0.1.8.)
    let new = nadb_core::FEATURE_0_1_8;
    assert!(n.lacking(new).is_empty());
    says(&mut n, 1, true, mark(ET) & !new);
    assert!(n.lacking(words).is_empty());
    assert_eq!((n.lacking(new), n.lacking(nadb_core::FEATURE_PROCEDURES)), (vec![1], vec![]));
    says(&mut n, 1, true, mark(ET));
    // Another program may come up under its name.
    drive(&mut n, now, Input::LinkReset { peer: 1 });
    assert_eq!(n.lacking(words), [1]);
    assert_eq!(lacks(&n), [1]);
    says(&mut n, 1, true, mark(ET));
    says(&mut n, 1, true, MARK | FEATURE_LEASE | ET);
    assert_eq!(lacks(&n), [1]);
    // A leader from before knows nothing of the term that comes after.
    says(&mut n, 1, true, mark(ET));
    let term = n.term() + 1;
    drive(&mut n, now, Input::Receive { from: 1, msg: Message::Vote { term, granted: false } });
    let mut at = now;
    while n.role() != Role::Leader && at < now + 40 * ET {
        at += 10_000;
        let mut outs = drive(&mut n, at, Input::Tick);
        while let Some(o) = outs.pop() {
            if let Output::Send { to: 2, msg } = o {
                let answer = match msg {
                    Message::PreVote { term, .. } => Message::PreVoteResp { term, granted: true, current: term - 1 },
                    Message::RequestVote { term, .. } => Message::Vote { term, granted: true },
                    _ => continue,
                };
                outs.extend(drive(&mut n, at, Input::Receive { from: 2, msg: answer }));
            }
        }
    }
    assert_eq!((n.role(), n.term() >= term, lacks(&n)), (Role::Leader, true, vec![1]));
}

#[test]
fn large_write_slices_before_appending_and_sends_a_round_first() {
    use nadb_core::{Draft, Durability, Entry};

    let (mut n, t) = leader();
    answer(&mut n, t + 1, 1, true, Some(t));
    let next = n.last_index() + 1;
    let payload = vec![71; (4 << 20) + 1];
    let expected = Entry::new(n.term(), next, payload.clone());
    let mut draft = Draft::new(n.term(), next, payload);
    for turn in 1..=2 {
        assert!(!draft.advance());
        drive(&mut n, t + 1 + turn, Input::Tick);
        assert_eq!(n.last_index(), next - 1);
    }
    assert!(draft.advance());
    let out = n.write_draft(t + 4, 7, draft, Durability::Instant);
    assert_eq!(n.entry(next), Some(&expected));
    let frames: Vec<_> = out.iter().filter_map(|o| match o {
        Output::Send { to: 1, msg: Message::Append { entries, prev_index, sent, .. } } => {
            Some((*prev_index, entries.len(), *sent))
        }
        _ => None,
    }).collect();
    assert_eq!(frames, [(next - 1, 0, Some(t + 4)), (next - 1, 1, Some(t + 4))]);
    assert!(!out.iter().any(|o| matches!(o, Output::Ack { req: 7, .. })));
    let confirmed = answer(&mut n, t + 5, 1, true, Some(t + 4));
    assert!(!confirmed.iter().any(|o| matches!(o, Output::Ack { req: 7, .. })));
    let seq = out.iter().find_map(|o| if let Output::Flush { seq } = o { Some(*seq) } else { None }).unwrap();
    assert!(drive(&mut n, t + 6, Input::FlushDone { seq }).iter().any(|o| {
        matches!(o, Output::Ack { req: 7, index, level: Durability::Instant, .. } if *index == next)
    }));
}

#[test]
fn ordinary_append_sends_an_extra_round_only_for_large_payloads() {
    use nadb_core::{Durability, LARGE_PAYLOAD};
    for len in [LARGE_PAYLOAD - 1, LARGE_PAYLOAD] {
        let (mut n, t) = leader();
        answer(&mut n, t + 1, 1, true, Some(t));
        let out = n.step(t + 2, Input::Write { req: 1, level: Durability::Default, payload: vec![0; len] });
        let frames: Vec<_> = out.iter().filter_map(|o| match o {
            Output::Send { to: 1, msg: Message::Append { entries, .. } } => Some(entries.len()),
            _ => None,
        }).collect();
        assert_eq!(frames, if len == LARGE_PAYLOAD { vec![0, 1] } else { vec![1] });
    }
}

#[test]
fn overtaking_heartbeat_proves_only_its_matched_prefix_and_real_round() {
    use nadb_core::{Durability, LARGE_PAYLOAD};
    let (mut n, t) = leader();
    let mut f = Node::new(1, members(), cfg(), 0, 19);
    let prefix = n.last_index();
    let term = n.term();
    let first = Message::Append {
        term, prev_index: 0, prev_term: 0, entries: (1..=prefix).map(|i| n.entry(i).unwrap().clone()).collect(),
        commit: prefix, leader_last: prefix, durable: prefix, sent: Some(t),
    };
    let out = drive(&mut f, t, Input::Receive { from: 0, msg: first });
    for o in out {
        if let Output::Send { to: 0, msg } = o {
            drive(&mut n, t + 1, Input::Receive { from: 1, msg });
        }
    }
    let write = drive(&mut n, t + 2, Input::Write { req: 79, level: Durability::Instant, payload: vec![7; LARGE_PAYLOAD] });
    let data = write.into_iter().find_map(|o| match o {
        Output::Send { to: 1, msg: m @ Message::Append { .. } } if matches!(&m, Message::Append { entries, .. } if !entries.is_empty()) => Some(m),
        _ => None,
    }).unwrap();
    let at = t + ET / 2 + 1;
    let beat = n.round(at).into_iter().find_map(|o| match o {
        Output::ReturnHeartbeat { to: 1, msg } => Some(msg),
        _ => None,
    }).unwrap();
    assert_eq!(beat, Message::Append {
        term, prev_index: prefix, prev_term: n.term_of(prefix).unwrap(), entries: vec![],
        commit: prefix, durable: prefix, leader_last: prefix + 1, sent: Some(at),
    });
    assert_eq!(n.read_proof(at), ReadProof::Round);
    assert!(!n.confirmed(at));
    let out = drive(&mut f, at + 1, Input::Receive { from: 0, msg: beat.clone() });
    assert_eq!((f.last_index(), f.commit_index()), (prefix, prefix));
    assert!(!out.iter().any(|o| matches!(o, Output::TruncateLog { .. } | Output::AppendLog { .. })));
    let reply = out.into_iter().find_map(|o| match o {
        Output::Send { to: 0, msg } => Some(msg),
        _ => None,
    }).unwrap();
    assert!(matches!(reply, Message::AppendResp { success: true, received, flushed, echo: Some(s), .. }
        if received == prefix && flushed == prefix && s == at));
    assert!(!n.confirmed(at));
    let out = drive(&mut n, at + 2, Input::Receive { from: 1, msg: reply });
    assert!(!out.iter().any(|o| matches!(o, Output::Ack { .. })));
    assert_eq!((n.commit_index(), n.durable_index()), (prefix, prefix));
    assert_eq!(n.read_proof(at + 2), ReadProof::Lease { until: at + ET / 2 });
    assert!(n.confirmed(at) && !n.confirmed(at + 1));
    let vote = Message::RequestVote { term: term + 1, last_index: prefix + 1, last_term: term, led: 0 };
    let out = drive(&mut f, at + 3, Input::Receive { from: 2, msg: vote });
    assert!(!out.iter().any(|o| matches!(o, Output::Send { msg: Message::Vote { granted: true, .. }, .. })));
    // A delayed repeat of the short prefix cannot cut a later, real entry.
    drive(&mut f, at + 4, Input::Receive { from: 0, msg: data });
    let out = drive(&mut f, at + 5, Input::Receive { from: 0, msg: beat });
    assert!(!out.iter().any(|o| matches!(o, Output::TruncateLog { .. })));
    assert_eq!(f.last_index(), prefix + 1);
}

#[test]
fn return_path_requires_a_current_feature_and_caps_commit_at_the_prefix() {
    use nadb_core::{Durability, LARGE_PAYLOAD, FEATURE_RETURN_HEARTBEAT};
    for advertised in [false, true] {
        let (mut n, t) = leader();
        let term = n.term();
        let matched = n.last_index();
        let rejected = if advertised { mark(ET) } else { mark(ET) & !FEATURE_RETURN_HEARTBEAT };
        let msg = Message::AppendResp { term, success: true, received: matched, flushed: matched, rejected, echo: Some(t) };
        drive(&mut n, t + 1, Input::Receive { from: 1, msg });
        drive(&mut n, t + 2, Input::Write { req: 71, level: Durability::Instant, payload: vec![9; LARGE_PAYLOAD] });
        answer(&mut n, t + 3, 2, true, Some(t + 2));
        assert_eq!(n.durable_index(), matched + 1);
        let path = |n: &mut Node, now| n.round(now).into_iter().any(|o| matches!(o,
            Output::ReturnHeartbeat { to: 1, msg: Message::Append { prev_index, commit, durable, .. } }
            if (prev_index, commit, durable) == (matched, matched, matched)));
        assert_eq!(path(&mut n, t + 4), advertised);
        drive(&mut n, t + 5, Input::LinkReset { peer: 1 });
        assert!(!path(&mut n, t + 6));
    }
}

fn hand_over_pair() -> (Node, Node, u64) {
    let (mut l, t) = leader();
    let mut v = Node::new(1, members(), cfg(), 0, 5);
    let first = l.entry(1).unwrap().clone();
    let append = Message::Append {
        term: l.term(), prev_index: 0, prev_term: 0, entries: vec![first], commit: 0,
        leader_last: 1, durable: 0, sent: Some(t),
    };
    for out in drive(&mut v, t + 1, Input::Receive { from: 0, msg: append }) {
        if let Output::Send { to: 0, msg } = out {
            drive(&mut l, t + 2, Input::Receive { from: 1, msg });
        }
    }
    answer(&mut l, t + 3, 2, true, Some(t));
    assert!(l.can_hand_over());
    (l, v, t + 4)
}

fn check_lead(l: &mut Node, t: u64) -> Message {
    drive(l, t, Input::HandOver { until: t + 100 }).into_iter().find_map(|o| match o {
        Output::Send { to: 1, msg: m @ Message::CanLead { .. } } => Some(m),
        _ => None,
    }).expect("probe the data node")
}

#[test]
fn hand_over_releases_before_prevote_and_still_needs_votes_and_a_committed_entry() {
    let (mut l, mut v, t) = hand_over_pair();
    let probe = check_lead(&mut l, t);
    let term = l.term();
    let ready = drive(&mut v, t + 1, Input::Receive { from: 0, msg: probe });
    let [Output::Send { to: 0, msg: m @ Message::Ready { .. } }] = ready.as_slice() else { panic!() };
    assert!(matches!(l.read_proof(t + 2), ReadProof::Lease { .. }));
    // Merely answering does not release the promise.
    let pre = Message::PreVote { term: term + 1, last_index: 1, last_term: term, led: 0 };
    assert!(matches!(drive(&mut v, t + 2, Input::Receive { from: 2, msg: pre }).as_slice(),
        [Output::Send { msg: Message::PreVoteResp { granted: false, .. }, .. }]));
    let sent = drive(&mut l, t + 3, Input::Receive { from: 1, msg: m.clone() });
    assert!(!l.is_leader());
    assert_eq!(l.read_proof(t + 3), ReadProof::Round);
    assert!(!l.confirmed(t));
    let msg = sent.into_iter().find_map(|o| match o {
        Output::Send { to: 1, msg: m @ Message::HandOver { target: 1, .. } } => Some(m),
        _ => None,
    }).unwrap();
    let pre = drive(&mut v, t + 4, Input::Receive { from: 0, msg: msg.clone() });
    assert!(pre.iter().any(|o| matches!(o, Output::Send { to: 0, msg: Message::PreVote { .. } })));
    assert_eq!(v.term(), term);
    assert!(drive(&mut v, t + 5, Input::Receive { from: 0, msg: msg.clone() }).is_empty());
    let vote = drive(&mut v, t + 6, Input::Receive {
        from: 0, msg: Message::PreVoteResp { term: term + 1, granted: true, current: term },
    });
    assert!(matches!(vote.first(), Some(Output::SaveHardState(h)) if h.voted_for == Some(1) && h.term == term + 1));
    assert_eq!(v.role(), Role::Candidate);
    drive(&mut v, t + 7, Input::Receive { from: 0, msg: Message::Vote { term: term + 1, granted: true } });
    assert!(v.is_leader());
    assert_eq!(v.read_proof(t + 7), ReadProof::Round);
    assert!(drive(&mut v, t + 8, Input::Receive { from: 0, msg }).is_empty());
    answer(&mut v, t + 9, 0, true, Some(t + 7));
    assert!(matches!(v.read_proof(t + 9), ReadProof::Lease { .. }));
}

#[test]
fn hand_over_does_not_accept_a_witness_a_stale_answer_or_a_replaced_link() {
    for reset in [false, true] {
        let (mut l, _, t) = hand_over_pair();
        let Message::CanLead { term, last, sent } = check_lead(&mut l, t) else { panic!() };
        let ready = |from, sent| Input::Receive { from, msg: Message::Ready { term, last, sent } };
        drive(&mut l, t + 1, ready(2, sent));
        drive(&mut l, t + 2, ready(1, sent - 1));
        assert!(l.handing_over() && l.is_leader());
        if reset {
            drive(&mut l, t + 3, Input::LinkReset { peer: 1 });
            answer(&mut l, t + 4, 1, true, Some(t));
        }
        drive(&mut l, t + if reset { 5 } else { 100 }, ready(1, sent));
        assert!(!l.handing_over() && l.is_leader());
    }
    for old in [1, 2] {
        let (mut l, _, t) = hand_over_pair();
        let term = l.term();
        let rejected = mark(ET) & !nadb_core::FEATURE_HAND_OVER;
        assert_eq!(mark(ET) ^ rejected, 1 << 58);
        drive(&mut l, t, Input::Receive { from: old, msg: Message::AppendResp {
            term, success: true, received: 1, flushed: 1, rejected, echo: Some(t),
        } });
        assert!(drive(&mut l, t + 1, Input::HandOver { until: t + 100 }).is_empty());
        assert!(l.is_leader() && !l.handing_over());
    }
}

#[test]
fn hand_over_waits_for_local_and_target_flush_even_after_fast_ack() {
    use nadb_core::Durability;
    for level in [Durability::Fast, Durability::Default, Durability::Instant] {
        let (mut l, _, t) = hand_over_pair();
        let term = l.term();
        let out = l.step(t, Input::Write { req: 51, payload: vec![1], level });
        let seq = out.iter().find_map(|o| match o { Output::Flush { seq } => Some(*seq), _ => None }).unwrap();
        let resp = |from, flushed| Input::Receive { from, msg: Message::AppendResp {
            term, success: true, received: 2, flushed, rejected: mark(ET), echo: Some(t),
        } };
        let probe = |o: &Output| matches!(o, Output::Send { msg: Message::CanLead { .. }, .. });
        assert!(!l.step(t + 1, Input::HandOver { until: t + 100 }).iter().any(probe));
        assert!(!l.step(t + 2, resp(1, 1)).iter().any(probe));
        assert!(!l.step(t + 3, Input::FlushDone { seq }).iter().any(probe));
        assert!(!l.step(t + 4, resp(2, 2)).iter().any(probe));
        assert_eq!(l.durable_index(), 2);
        let refused = l.step(t + 5, Input::Write { req: 52, payload: vec![], level });
        assert!(matches!(refused.as_slice(), [Output::Reject { req: 52, .. }]));
        assert!(l.step(t + 6, resp(1, 2)).iter().any(probe));
        assert_eq!(l.last_index(), 2);
    }
}

#[test]
fn hand_over_never_bypasses_recovery_or_the_promise_from_before_start() {
    use nadb_core::HardState;
    for recovering in [false, true] {
        let start = if recovering { Node::restore } else { Node::restore_clean };
        let mut v = start(1, members(), cfg(), 0, 7, HardState::default(), (0, 0), vec![]);
        let t = if recovering { ET + 1 } else { 1 };
        let append = Message::Append {
            term: 1, prev_index: 0, prev_term: 0, entries: vec![nadb_core::Entry::new(1, 1, vec![])],
            commit: 1, leader_last: 1, durable: 1, sent: Some(t),
        };
        drive(&mut v, t, Input::Receive { from: 0, msg: append });
        assert_eq!(v.is_recovering(), recovering);
        for msg in [Message::CanLead { term: 1, last: 1, sent: t }, Message::HandOver { term: 1, last: 1, target: 1 }] {
            assert!(drive(&mut v, t + 1, Input::Receive { from: 0, msg }).is_empty());
        }
        assert_eq!(v.role(), Role::Follower);
    }
}

#[test]
fn hand_over_accepts_a_round_trip_longer_than_one_heartbeat() {
    let (mut l, _, t) = hand_over_pair();
    let begin = drive(&mut l, t, Input::HandOver { until: t + ET });
    let probe = |out: &Output| match out {
        Output::Send { to: 1, msg: Message::CanLead { term, last, sent } } => Some((*term, *last, *sent)),
        _ => None,
    };
    let (term, last, sent) = begin.iter().find_map(probe).unwrap();
    let again = drive(&mut l, t + cfg().heartbeat, Input::Tick);
    assert!(again.iter().any(|o| probe(o).is_some()));
    drive(&mut l, t + 120_000, Input::Receive { from: 1, msg: Message::Ready { term, last, sent } });
    assert!(!l.is_leader(), "a retry must not invalidate a reply already in flight");
}

#[test]
fn hand_over_repeats_lost_election_frames_in_the_same_campaign() {
    let (l, mut v, t) = hand_over_pair();
    let term = l.term();
    let turn = Message::HandOver { term, last: 1, target: 1 };
    drive(&mut v, t, Input::Receive { from: 0, msg: turn });
    // A stale connection to the restarted voter lost the first pre-vote.
    let again = drive(&mut v, t + 30_000, Input::Tick);
    assert!(again.iter().any(|o| matches!(o, Output::Send { to: 2, msg: Message::PreVote { .. } })));
    assert_eq!(v.term(), term);
    drive(&mut v, t + 31_000, Input::Receive { from: 2,
        msg: Message::PreVoteResp { term: term + 1, granted: true, current: term } });
    assert_eq!(v.term(), term + 1);
    let again = drive(&mut v, t + 60_000, Input::Tick);
    assert!(again.iter().any(|o| matches!(o, Output::Send { to: 2, msg: Message::RequestVote { term: n, .. } } if *n == term + 1)));
    assert_eq!(v.role(), Role::Candidate);
    drive(&mut v, t + 61_000, Input::Receive { from: 2, msg: Message::Vote { term: term + 1, granted: true } });
    assert!(v.is_leader());
    let after = drive(&mut v, t + 95_000, Input::Tick);
    assert!(!after.iter().any(|o| matches!(o, Output::Send { msg: Message::RequestVote { .. } | Message::PreVote { .. }, .. })));
}

#[test]
fn stop_spends_no_round_trip_and_keeps_the_normal_fallback() {
    for stale in [true, false] {
        let (mut l, mut v, t) = hand_over_pair();
        let now = t + if stale { ET } else { 1 };
        let outs = l.resign(now);
        assert!(!l.is_leader());
        assert_eq!(l.read_proof(now), ReadProof::Round);
        assert!(outs.iter().any(|o| matches!(o, Output::Send { to: 2, msg: Message::Release { .. } })));
        let msg = outs.into_iter().find_map(|o| match o { Output::Send { to: 1, msg } => Some(msg), _ => None }).unwrap();
        assert_eq!(matches!(msg, Message::HandOver { target: 1, .. }), !stale);
        let next = drive(&mut v, now + 1, Input::Receive { from: 0, msg });
        assert_eq!(next.iter().any(|o| matches!(o, Output::Send { msg: Message::PreVote { .. }, .. })), !stale);
    }
    let (mut l, _, t) = hand_over_pair();
    l.step(t, Input::Write { req: 7, payload: vec![1], level: nadb_core::Durability::Fast });
    let outs = l.resign(t + 1);
    assert_eq!(outs.iter().filter(|o| matches!(o, Output::Send { msg: Message::Release { .. }, .. })).count(), 2);
}

/// A node that needs what the log no longer has copies the state first: no
/// write is held to hand over to it.
#[test]
fn a_node_that_copies_the_state_is_no_successor() {
    let (mut l, _, t) = hand_over_pair();
    assert_eq!(l.no_successor(t), None);
    assert!(l.no_successor(t + ET * 10).unwrap().contains("answered"));
    let term = l.term();
    drive(&mut l, t, Input::Receive { from: 1, msg: Message::AppendResp {
        term, success: true, received: 1, flushed: 1, rejected: mark(ET), echo: Some(t),
    } });
    drive(&mut l, t, Input::Compact { upto: 1 });
    assert_eq!(l.no_successor(t), None);
    // It lost its files and has nothing.
    drive(&mut l, t, Input::Rebuild { node: 1, start: 9 });
    let (term, last) = (l.term(), l.last_index());
    drive(&mut l, t, Input::Receive { from: 1, msg: Message::AppendResp {
        term, success: false, received: 0, flushed: 0, rejected: last - 1, echo: None,
    } });
    assert!(l.no_successor(t).unwrap().contains("copying"), "{:?}", l.no_successor(t));
}
