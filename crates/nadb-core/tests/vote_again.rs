//! A data node that recovers votes for the one that led the term just before
//! and runs since (docs/02 §5, "The vote of a node that recovers"), and for
//! nobody else.

use nadb_core::{Config, Entry, HardState, Input, Message, Node, NodeKind, Output, Role, READS_LED};

const T: u64 = 3;
/// Past every promise from before the start.
const LATER: u64 = 60_000_000;

fn data(n: u32) -> Vec<(u32, NodeKind)> {
    (0..n).map(|i| (i, NodeKind::Data)).collect()
}

/// Node 1 after a crash, with this vote file and one entry.
fn crashed(hard: HardState) -> Node {
    Node::restore(1, data(3), Config::default(), 0, 7, hard, (0, 0), vec![Entry::new(1, 1, vec![])])
}

fn sent(out: Vec<Output>) -> Vec<(u32, Message)> {
    out.into_iter().filter_map(|o| if let Output::Send { to, msg } = o { Some((to, msg)) } else { None }).collect()
}

/// What it answers to a request, real and before, of node 0 for `term`.
fn votes(n: &mut Node, term: u64, led: u64) -> (bool, bool) {
    let mut ask = |msg| {
        sent(n.step(LATER, Input::Receive { from: 0, msg })).iter().any(|(_, m)| matches!(m, Message::Vote { granted: true, .. } | Message::PreVoteResp { granted: true, .. }))
    };
    (ask(Message::PreVote { term, last_index: 9, last_term: T, led }), ask(Message::RequestVote { term, last_index: 9, last_term: T, led }))
}

#[test]
fn only_for_the_one_that_led_the_term_before() {
    let hard = |term, voted_for| HardState { term, voted_for };
    assert_eq!(votes(&mut crashed(hard(T, Some(0))), T + 1, T), (true, true));
    assert_eq!(votes(&mut crashed(hard(T - 1, None)), T + 1, T), (true, true), "it had not heard of that term");
    assert_eq!(votes(&mut crashed(hard(T, Some(0))), T + 1, 0), (false, false), "it did not lead, or is of an older version");
    assert_eq!(votes(&mut crashed(hard(T, Some(0))), T + 2, T), (false, false), "somebody may have led T + 1");
    assert_eq!(votes(&mut crashed(hard(T + 1, Some(2))), T + 1, T), (false, false), "its vote in that term is on its disk");
    assert_eq!(votes(&mut crashed(hard(T + 1, Some(1))), T + 1, T), (false, false));
    assert_eq!(votes(&mut crashed(hard(T + 2, None)), T + 1, T), (false, false), "it knows a later term");
    // Its vote is on the disk before the answer goes.
    let out = crashed(hard(T, None)).step(LATER, Input::Receive { from: 0, msg: Message::RequestVote { term: T + 1, last_index: 9, last_term: T, led: T } });
    let at = |f: &dyn Fn(&Output) -> bool| out.iter().rposition(f).unwrap();
    assert!(at(&|o| *o == Output::SaveHardState(hard(T + 1, Some(0)))) < at(&|o| matches!(o, Output::Send { msg: Message::Vote { granted: true, .. }, .. })));
    // The promise to a Peacekeeper comes first.
    let mut n = crashed(hard(T, None));
    n.promised_before(LATER * 2, LATER * 2);
    assert_eq!(votes(&mut n, T + 1, T), (false, false));
}

/// Node 0 led term 1 and hears nobody any more. Ticks it until it asks, and
/// gives whom it told that it led.
fn asks(n: &mut Node, now: &mut u64) -> Vec<(u32, u64)> {
    let until = *now + 5_000_000;
    let mut told = Vec::new();
    while *now < until {
        *now += 10_000;
        told.extend(sent(n.step(*now, Input::Tick)).into_iter().filter_map(|(to, m)| match m {
            Message::PreVote { led, .. } | Message::RequestVote { led, .. } => Some((to, led)),
            _ => None,
        }));
    }
    told.sort_unstable();
    told.dedup();
    told
}

fn led_once() -> (Node, u64) {
    let mut n = Node::new(0, data(3), Config::default(), 0, 3);
    let mut now = 0;
    while !n.is_leader() {
        now += 10_000;
        assert!(now < LATER, "it does not lead");
        let mut todo = sent(n.step(now, Input::Tick));
        while let Some((to, m)) = todo.pop() {
            let msg = match m {
                Message::PreVote { term, .. } => Message::PreVoteResp { term, granted: true, current: 0 },
                Message::RequestVote { term, .. } => Message::Vote { term, granted: true },
                _ => continue,
            };
            todo.extend(sent(n.step(now, Input::Receive { from: to, msg })));
        }
    }
    while n.role() == Role::Leader {
        now += 10_000;
        n.step(now, Input::Tick);
    }
    (n, now)
}

/// Older versions drop the link at a field they do not know: only a node that
/// said in its probe that it reads it is told, and only on that link.
#[test]
fn an_older_version_is_never_sent_it() {
    let (mut n, mut now) = led_once();
    assert_eq!(asks(&mut n, &mut now), [(1, 0), (2, 0)]);
    let probe = |bits: u64| Input::Receive { from: 1, msg: Message::RecoveryProbe { term: 1, nonce: 5 << 24 | bits | 1 } };
    n.step(now, probe(READS_LED));
    assert_eq!(asks(&mut n, &mut now), [(1, 1), (2, 0)]);
    n.step(now, Input::LinkReset { peer: 1 });
    assert_eq!(asks(&mut n, &mut now), [(1, 0), (2, 0)], "it may be back with another version");
    n.step(now, probe(READS_LED));
    n.step(now, probe(0));
    assert_eq!(asks(&mut n, &mut now), [(1, 0), (2, 0)], "it is");
    // And a node that recovers does say it.
    let out = sent(crashed(HardState::default()).step(1, Input::Tick));
    assert!(matches!(out[0].1, Message::RecoveryProbe { nonce, .. } if nonce & READS_LED != 0));
}

/// The request or its answer gets lost: it asks again in that same term, the
/// only one in which it is given the vote.
#[test]
fn a_lost_vote_is_asked_for_again() {
    let (mut n, mut now) = led_once();
    n.step(now, Input::Receive { from: 1, msg: Message::RecoveryProbe { term: 1, nonce: 5 << 24 | READS_LED | 1 } });
    let mut asked = 0;
    for _ in 0..1_000 {
        now += 10_000;
        for (to, m) in sent(n.step(now, Input::Tick)) {
            match m {
                Message::PreVote { term: 2, .. } if to == 1 => drop(n.step(now, Input::Receive { from: 1, msg: Message::PreVoteResp { term: 2, granted: true, current: 1 } })),
                Message::RequestVote { term, led, .. } => {
                    assert_eq!((to, term, led), (1, 2, 1));
                    asked += 1;
                }
                _ => {}
            }
        }
    }
    assert!(asked > 3, "asked {asked} times");
    n.step(now, Input::Receive { from: 1, msg: Message::Vote { term: 2, granted: true } });
    assert!(n.is_leader() && n.term() == 2);
}

/// That it led is forgotten with the process: its log may lack what it
/// confirmed then.
#[test]
fn a_crash_ends_it() {
    let hard = HardState { term: T, voted_for: Some(1) };
    let n = crashed(hard);
    assert_eq!(n.led(), 0);
    let n = Node::restore_clean(1, data(3), Config::default(), 0, 7, hard, (0, 0), vec![Entry::new(1, 1, vec![])]);
    assert_eq!(n.led(), 0);
}

#[test]
fn recovery_refuses_a_candidate_that_never_led_in_4d1w() {
    let mut members = data(4);
    members.push((4, NodeKind::Witness));
    let hard = HardState { term: T, voted_for: None };
    let mut n = Node::restore(1, members, Config::default(), 0, 7, hard, (0, 0), vec![]);
    assert_eq!(votes(&mut n, T + 1, 0), (false, false));
}
