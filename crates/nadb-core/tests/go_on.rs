//! A person gives up the nodes that do not answer (`Input::GoOn`, docs/02 §5).

use nadb_core::{Config, Entry, HardState, Input, Message, Node, NodeKind, Output};

const MS: u64 = 1_000;

fn crashed(last: u64) -> Node {
    let members: Vec<_> = (0..3).map(|i| (i, NodeKind::Data)).collect();
    let log = (1..=last).map(|i| Entry::new(1, i, vec![])).collect();
    Node::restore(0, members, Config::default(), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), log)
}

fn vote(n: &mut Node, now: u64, term: u64, last_index: u64) -> bool {
    let msg = Message::RequestVote { term, last_index, last_term: 1, led: 0 };
    n.step(now, Input::Receive { from: 1, msg }).iter().any(|o| matches!(o, Output::Send { msg: Message::Vote { granted: true, .. }, .. }))
}

#[test]
fn it_votes_and_only_for_the_best_log() {
    let mut n = crashed(2);
    let mut now = 0;
    while now < 30_000 * MS {
        now += 10 * MS;
        n.step(now, Input::Tick);
    }
    assert!(n.is_recovering() && !vote(&mut n, now, 2, 9), "it waits");
    n.step(now, Input::GoOn { best: (1, 5) });
    assert!(!n.is_recovering() && n.went_on());
    assert!(!vote(&mut n, now, 3, 4), "its log is longer than ours, and not the best");
    assert!(vote(&mut n, now, 4, 5));
}

#[test]
fn one_with_a_shorter_log_does_not_stand() {
    for (best, stands) in [((1, 5), false), ((1, 2), true)] {
        let mut n = crashed(2);
        n.step(MS, Input::GoOn { best });
        let mut asked = false;
        for i in 1..300 {
            asked |= n.step((1 + 10 * i) * MS, Input::Tick).iter().any(|o| matches!(o, Output::Send { msg: Message::PreVote { .. }, .. }));
        }
        assert_eq!(asked, stands, "{best:?}");
    }
}

#[test]
fn to_a_node_that_does_not_wait_it_says_nothing() {
    let members: Vec<_> = (0..3).map(|i| (i, NodeKind::Data)).collect();
    let mut n = Node::new(0, members, Config::default(), 0, 7);
    assert!(n.step(MS, Input::GoOn { best: (9, 9) }).is_empty());
    assert!(!n.went_on() && !n.below_vote_bar());
}

// Two standstills from chaos. Rebuild the voting state with a common prefix
// and synthetic entries. The third member has lost its files and cannot vote.
#[test]
fn the_recovering_node_with_the_only_full_copy_can_lead_after_permission() {
    use nadb_core::Durability;
    use std::collections::{BTreeMap, VecDeque};

    for (seed, third, r, term, short, full, led) in [
        (50, NodeKind::Witness, 0, 6, 4143, 4402, 5),
        (113, NodeKind::Data, 2, 5, 4493, 4739, 0),
    ] {
        let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, third)];
        let tail: Vec<_> = (short + 1..=full).map(|i| Entry::new(term, i, vec![i as u8])).collect();
        let recovering = Node::restore(r, members.clone(), Config::default(), 0, seed + r as u64,
            HardState { term, voted_for: Some(0) }, (short, term - 1), tail.clone());
        // In seed 50 node 1 had led in term 5. Its election no-op is entry
        // 4143. It has since learnt of term 6 without voting in it.
        let other = if led != 0 {
            let mut n = Node::restore_clean(1, members, Config::default(), 0, seed + 1,
                HardState { term: led - 1, voted_for: None }, (short - 1, led - 1), vec![]);
            let now = 60_000 * MS;
            n.step(now, Input::Tick);
            for msg in [
                Message::PreVoteResp { term: led, granted: true, current: led - 1 },
                Message::Vote { term: led, granted: true },
                Message::Vote { term, granted: false },
            ] {
                for out in n.step(now, Input::Receive { from: r, msg }) {
                    if let Output::Flush { seq } = out {
                        n.step(now, Input::FlushDone { seq });
                    }
                }
            }
            n
        } else {
            Node::restore_clean(1, members, Config::default(), 0, seed + 1,
                HardState { term, voted_for: None }, (short, term - 1), vec![])
        };
        assert_eq!(other.flushed_index(), short);
        assert_eq!((other.term(), other.led(), other.last_term(), other.last_index()), (term, led, term - 1, short));
        let mut nodes = BTreeMap::from([(r, recovering), (1, other)]);
        let (mut refused, mut answered, mut ack) = (false, false, None);
        for ms in (0..60_000).step_by(10) {
            let now = (60_000 + ms) * MS;
            let mut q = VecDeque::from([(r, Input::Tick), (1, Input::Tick)]);
            if ms == 45_000 {
                assert!(refused && answered && nodes[&r].is_recovering());
                q.push_back((r, Input::GoOn { best: (term, full) }));
            }
            if ms == 55_000 {
                assert!(nodes[&r].went_on() && nodes[&r].is_leader(), "seed {seed}");
                q.push_back((r, Input::Write { req: 1, payload: vec![42], level: Durability::Instant }));
            }
            while let Some((from, input)) = q.pop_front() {
                for output in nodes.get_mut(&from).unwrap().step(now, input) {
                    match output {
                        Output::Send { to, msg } if nodes.contains_key(&to) => {
                            if ms < 45_000 {
                                match &msg {
                                    Message::PreVoteResp { granted, .. } => {
                                        assert!(from == r && !granted);
                                        refused = true;
                                    }
                                    Message::RecoveryResp { recovering, .. } => {
                                        assert!(from == 1 && !recovering);
                                        answered = true;
                                    }
                                    Message::RequestVote { .. } => panic!("early election in seed {seed}"),
                                    _ => {}
                                }
                            }
                            q.push_back((to, Input::Receive { from, msg }));
                        }
                        Output::Flush { seq } => q.push_back((from, Input::FlushDone { seq })),
                        Output::Ack { req: 1, index, level: Durability::Instant, .. } => ack = Some(index),
                        _ => {}
                    }
                }
            }
            assert!(!nodes[&1].is_leader());
            if ms < 45_000 {
                assert!(nodes[&r].is_recovering() && nodes.values().all(|n| n.term() == term));
            }
        }
        let last = ack.expect("the new write was never confirmed");
        assert!(last > full);
        for n in nodes.values() {
            assert!(n.commit_index() >= last && n.flushed_index() >= last);
            for e in &tail {
                assert_eq!(n.entry(e.index), Some(e));
            }
        }
    }
}
