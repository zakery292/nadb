//! A node that may be bound by a promise from before its start (docs/16, b)
//! does not vote for itself either.

use nadb_core::{Config, Entry, HardState, Input, Message, Node, NodeKind, Output, ReadProof};

const MS: u64 = 1_000;

/// Three data nodes. Node 0 leads and node 1 promises it 5 s. Node 1 starts
/// again with an election timeout of 100 ms, node 2 has not heard node 0 for
/// long. The two must not elect another while node 0 reads on that promise.
#[test]
fn a_promise_from_before_the_start_binds_its_own_vote() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let cfg = |ms: u64| Config { election_timeout: ms * MS, heartbeat: ms * MS / 5, ..Config::default() };
    let mut nodes: Vec<Node> = (0..3).map(|i| Node::new(i, members.clone(), cfg(if i == 2 { 100 } else { 5_000 }), 0, 3 + i as u64)).collect();
    let mut disk: Vec<(HardState, Vec<Entry>)> = vec![Default::default(); 3];
    // Steps node `at`, and all that follows from it, in no time.
    fn run(nodes: &mut [Node], disk: &mut [(HardState, Vec<Entry>)], now: u64, at: usize, input: Input, open: &dyn Fn(usize, usize) -> bool) {
        let mut todo = vec![(at, input)];
        while let Some((i, input)) = todo.pop() {
            for o in nodes[i].step(now, input) {
                match o {
                    Output::Send { to, msg } if open(i, to as usize) => todo.insert(0, (to as usize, Input::Receive { from: i as u32, msg })),
                    Output::Flush { seq } => todo.push((i, Input::FlushDone { seq })),
                    Output::SaveHardState(h) => disk[i].0 = h,
                    Output::AppendLog { entries } => disk[i].1.extend(entries),
                    _ => {}
                }
            }
        }
    }
    let mut now = 0;
    while !nodes[0].is_leader() || !matches!(nodes[0].read_proof(now), ReadProof::Lease { .. }) {
        now += 10 * MS;
       assert!(now < 60_000 * MS, "node 0 does not lead");
        // (Only node 0 stands.)
        run(&mut nodes, &mut disk, now, 0, Input::Tick, &|_, _| true);
    }
    // Node 1 crashes and is back at once, with its log.
    let started = now;
    let (hard, log) = disk[1].clone();
    nodes[1] = Node::restore_clean(1, members, cfg(100), now, 9, hard, (0, 0), log);
    nodes[1].promised_before(5_000 * MS, 5_000 * MS);
    while now < started + 2_000 * MS {
        now += 10 * MS;
        for i in [1, 2] {
            run(&mut nodes, &mut disk, now, i, Input::Tick, &|a, b| a != 0 && b != 0);
        }
        let other = (1..3).any(|i| nodes[i].is_leader());
       assert!(!(other && matches!(nodes[0].read_proof(now), ReadProof::Lease { .. })), "another node leads {} ms after the start, and node 0 still reads on its lease", (now - started) / MS);
    }
}

const KINDS: [[NodeKind; 3]; 2] = [[NodeKind::Data; 3], [NodeKind::Data, NodeKind::Data, NodeKind::Witness]];

/// Steps a node; its disk is at once. Gives what it sends.
fn sends(n: &mut Node, now: u64, input: Input) -> Vec<(u32, Message)> {
    let (mut todo, mut out) = (vec![input], Vec::new());
    while let Some(input) = todo.pop() {
        for o in n.step(now, input) {
            match o {
                Output::Send { to, msg } => out.push((to, msg)),
                Output::Flush { seq } => todo.push(Input::FlushDone { seq }),
                _ => {}
            }
        }
    }
    out
}

/// Gives every message on, and what follows from them, until none is left.
/// Those `late` holds back come back.
fn deliver(nodes: &mut [Node], now: u64, from: u32, msgs: Vec<(u32, Message)>, late: &dyn Fn(u32, u32) -> bool) -> Vec<(u32, u32, Message)> {
    let mut todo: std::collections::VecDeque<_> = msgs.into_iter().map(|(to, m)| (from, to, m)).collect();
    let mut held = Vec::new();
    while let Some((from, to, msg)) = todo.pop_front() {
        if late(from, to) {
            held.push((from, to, msg));
            continue;
        }
        todo.extend(sends(&mut nodes[to as usize], now, Input::Receive { from, msg }).into_iter().map(|(t, m)| (to, t, m)));
    }
    held
}

fn leads_with_lease(kinds: [NodeKind; 3]) -> (Vec<Node>, u64) {
    let members: Vec<_> = (0..3).map(|i| (i, kinds[i as usize])).collect();
    let mut nodes: Vec<Node> = (0..3).map(|i| Node::new(i, members.clone(), Config::default(), 0, 3 + i as u64)).collect();
    let mut now = 0;
    while !matches!(nodes[0].read_proof(now), ReadProof::Lease { .. }) {
        now += 10 * MS;
        assert!(now < 60_000 * MS, "node 0 does not lead");
        let m = sends(&mut nodes[0], now, Input::Tick);
        deliver(&mut nodes, now, 0, m, &|_, _| false);
    }
    (nodes, now)
}

/// Default settings. Node 0 stands still, node 1 asks for a pre-vote. Before
/// the answer is there node 0 runs again, and node 1 takes its Append: a new
/// promise, on which node 0 reads. The late answer must not make node 1 stand.
#[test]
fn a_late_pre_vote_answer_does_not_end_a_new_promise() {
    let mut bad = Vec::new();
    for kinds in KINDS {
        let (mut nodes, mut now) = leads_with_lease(kinds);
        let ask = loop {
            now += 10 * MS;
            let m = sends(&mut nodes[1], now, Input::Tick);
            if !m.is_empty() {
                break m;
            }
        };
        let answers = deliver(&mut nodes, now, 1, ask, &|_, to| to == 1);
        assert!(answers.iter().any(|(from, _, m)| *from == 2 && matches!(m, Message::PreVoteResp { granted: true, .. })));
        // (Its Append to node 2 is late.)
        let beat = sends(&mut nodes[0], now, Input::Tick);
        deliver(&mut nodes, now, 0, beat, &|_, to| to == 2);
        assert!(matches!(nodes[0].read_proof(now), ReadProof::Lease { .. }), "node 1's promise gives a lease");
        for (from, to, msg) in answers {
            // (What node 1 now sends to node 0 is late too.)
            deliver(&mut nodes, now, from, vec![(to, msg)], &|_, to| to == 0);
        }
        let lease = matches!(nodes[0].read_proof(now), ReadProof::Lease { .. });
        if nodes[1].is_leader() && lease {
            bad.push(kinds);
            continue;
        }
        // Node 0 is gone for good: when the promise has run out, node 1 leads.
        let end = now + 3_000 * MS;
        while !nodes[1].is_leader() {
            now += 10 * MS;
            assert!(now < end, "{kinds:?}: node 1 never leads");
            let m = sends(&mut nodes[1], now, Input::Tick);
            deliver(&mut nodes, now, 1, m, &|_, to| to == 0);
        }
    }
    assert!(bad.is_empty(), "node 1 leads, and node 0 still reads on its lease: {bad:?}");
}

fn follower(kind: NodeKind) -> Node {
    let members = (0..5).map(|i| (i, if i == 1 { kind } else { NodeKind::Data })).collect();
    let mut n = Node::new(1, members, Config::default(), 0, 5);
    append(&mut n, 1_000 * MS);
    n
}

fn append(n: &mut Node, now: u64) {
    let m = Message::Append { term: 1, prev_index: 0, prev_term: 0, entries: vec![], commit: 0, leader_last: 0, durable: 0, sent: Some(now) };
    let out = sends(n, now, Input::Receive { from: 0, msg: m });
    assert!(out.iter().any(|(_, m)| matches!(m, Message::AppendResp { success: true, echo: Some(_), .. })));
}

/// The same with the offer of a copy in place of the Append.
#[test]
fn nor_after_the_offer_of_a_copy() {
    let mut n = follower(NodeKind::Data);
    let mut now = 1_000 * MS;
    while sends(&mut n, now, Input::Tick).is_empty() {
        now += 10 * MS;
    }
    sends(&mut n, now, Input::Receive { from: 0, msg: Message::Snapshot { term: 1, index: 50, last_term: 1 } });
    for from in 2..5 {
        let out = sends(&mut n, now, Input::Receive { from, msg: Message::PreVoteResp { term: 2, granted: true, current: 1 } });
        assert!(!out.iter().any(|(_, m)| matches!(m, Message::RequestVote { .. })), "it stands for election while promised");
    }
}

/// A promised node may hear of a higher term. A vote asked for in just that
/// term is one more vote for another: no, while the promise runs.
#[test]
fn a_term_heard_of_does_not_end_a_promise() {
    for kind in [NodeKind::Data, NodeKind::Witness] {
        let mut n = follower(kind);
        let now = 1_010 * MS;
        sends(&mut n, now, Input::Receive { from: 3, msg: Message::PreVoteResp { term: 2, granted: false, current: 2 } });
        assert_eq!(n.term(), 2);
        let ask = |n: &mut Node, now| sends(n, now, Input::Receive { from: 4, msg: Message::RequestVote { term: 2, last_index: 9, last_term: 1, led: 0 } });
        assert!(matches!(ask(&mut n, now)[..], [(4, Message::Vote { granted: false, .. })]), "{kind:?}: voted while promised");
        assert!(matches!(ask(&mut n, now + 300 * MS)[..], [(4, Message::Vote { granted: true, .. })]), "{kind:?}: no vote after it");
    }
}

/// The same for a promise from before a start.
#[test]
fn nor_a_term_on_disk_one_from_before_the_start() {
    let members = (0..3).map(|i| (i, NodeKind::Data)).collect();
    let mut n = Node::restore_clean(1, members, Config::default(), 0, 9, HardState { term: 2, voted_for: None }, (0, 0), vec![]);
    n.promised_before(5_000 * MS, 5_000 * MS);
    let mut ask = |now| sends(&mut n, now, Input::Receive { from: 2, msg: Message::RequestVote { term: 2, last_index: 9, last_term: 1, led: 0 } });
    assert!(matches!(ask(4_990 * MS)[..], [(2, Message::Vote { granted: false, .. })]), "voted while promised");
    assert!(matches!(ask(5_000 * MS)[..], [(2, Message::Vote { granted: true, .. })]));
}

/// A node in a later term than the Peacekeeper that offers it a copy says so,
/// and that one asks for votes anew. (Else it was offered copies for ever.)
#[test]
fn the_offer_of_a_copy_from_a_term_gone_by_is_answered() {
    let mut n = follower(NodeKind::Data);
    let now = 1_010 * MS;
    sends(&mut n, now, Input::Receive { from: 3, msg: Message::PreVoteResp { term: 2, granted: false, current: 2 } });
    let out = sends(&mut n, now, Input::Receive { from: 0, msg: Message::Snapshot { term: 1, index: 50, last_term: 1 } });
    assert!(matches!(out[..], [(0, Message::AppendResp { term: 2, success: false, echo: None, .. })]), "{out:?}");
}
