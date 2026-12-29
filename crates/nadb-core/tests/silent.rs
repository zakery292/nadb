//! Two of three nodes crashed together and go on with what is on their disks.
//! The third one may be up, know more, and only not be heard (docs/02 §5).

use nadb_core::{Config, Entry, HardState, Input, Message, Node, NodeKind, Output};

const MS: u64 = 1_000;

/// Node 1 after a crash, with two entries. `third`: what node 2 answers in a
/// round (recovering, its last index), if anything. Gives when it goes on
/// (ms), and whether it then stands for election in the next 3 s.
fn goes_on(third: &dyn Fn(u64) -> Option<(bool, u64)>, zero_heard: &dyn Fn(u64) -> bool) -> (Option<u64>, bool) {
    goes_on_with(Config::default(), third, zero_heard)
}

fn goes_on_with(cfg: Config, third: &dyn Fn(u64) -> Option<(bool, u64)>, zero_heard: &dyn Fn(u64) -> bool) -> (Option<u64>, bool) {
    let members: Vec<_> = (0..3).map(|i| (i, NodeKind::Data)).collect();
    let log = vec![Entry::new(1, 1, vec![]), Entry::new(1, 2, vec![])];
    let mut n = Node::restore(1, members, cfg, 0, 7, HardState { term: 1, voted_for: None }, (0, 0), log);
    let (mut now, mut on, mut stands) = (0, None, false);
    while now < 60_000 * MS && on.map_or(true, |t| now < (t + 3_000) * MS) {
        now += 10 * MS;
        let mut answers = Vec::new();
        for o in n.step(now, Input::Tick) {
            match o {
                Output::Send { to: 0, msg: Message::RecoveryProbe { nonce, .. } } if zero_heard(now / MS) => {
                    answers.push((0, Message::RecoveryProbe { term: 1, nonce: 9 << 24 | 1 }));
                    answers.push((0, Message::RecoveryResp { term: 1, nonce, recovering: true, last_index: 1, last_term: 1 }));
                }
                Output::Send { to: 2, msg: Message::RecoveryProbe { nonce, .. } } => {
                    let Some((recovering, last_index)) = third(now / MS) else { continue };
                    if recovering {
                        answers.push((2, Message::RecoveryProbe { term: 1, nonce: 8 << 24 | 1 }));
                    }
                    answers.push((2, Message::RecoveryResp { term: 1, nonce, recovering, last_index, last_term: 1 }));
                }
                Output::Send { msg: Message::PreVote { .. }, .. } => stands = true,
                _ => {}
            }
        }
        for (from, msg) in answers {
            n.step(now, Input::Receive { from, msg });
        }
        if on.is_none() && !n.is_recovering() {
            on = Some(now / MS);
            assert!(n.went_on());
        }
    }
    (on, stands)
}

#[test]
fn a_silent_third_node_is_asked_for_a_while() {
    let heard = |_| true;
    // All three crashed: nobody else to ask.
    let (on, stands) = goes_on(&|_| Some((true, 2)), &heard);
    assert!(on.unwrap() < 1_000 && stands, "{on:?}");
    // It is gone for good.
    let (on, stands) = goes_on(&|_| None, &heard);
    assert!((10_000..11_000).contains(&on.unwrap()) && stands, "{on:?}");
    // Time in which node 0 is not heard either does not count.
    let (on, _) = goes_on(&|_| None, &|t| t < 2_000 || t > 20_000);
    assert!((27_500..29_500).contains(&on.unwrap()), "{on:?}");
}

#[test]
fn what_it_said_once_is_the_bar() {
    let heard = |_| true;
    // It is up, has more than node 1, and answers in one round only: nodes 0
    // and 1 may go on, but neither stands.
    for at in [0..301, 5_000..5_301] {
        let (on, stands) = goes_on(&|t| at.contains(&t).then_some((false, 3)), &heard);
        assert!(on.unwrap() < at.end + 1_000 && !stands, "{on:?} {stands}");
    }
    // Also if that round was over before node 0 was heard.
    let (on, stands) = goes_on(&|t| (t < 301).then_some((false, 3)), &|t| t > 900);
    assert!(on.unwrap() < 2_000 && !stands, "{on:?} {stands}");
    // It has no more than node 1.
    let (on, stands) = goes_on(&|t| (t < 301).then_some((false, 2)), &heard);
    assert!(on.unwrap() < 1_300 && stands, "{on:?}");
    // It crashed too, after that answer: what it had is what it says now.
    let (_, stands) = goes_on(&|t| if t < 301 { Some((false, 3)) } else { (t > 900).then_some((true, 1)) }, &|t| t > 900);
    assert!(stands);
}

#[test]
fn never_without_it_if_so_wished() {
    let cfg = Config { ask_silent: u64::MAX, ..Config::default() };
    assert_eq!(goes_on_with(cfg.clone(), &|_| None, &|_| true), (None, false));
    let (on, stands) = goes_on_with(cfg, &|t| (t > 40_000).then_some((true, 1)), &|_| true);
    assert!((40_000..41_000).contains(&on.unwrap()) && stands, "{on:?}");
}

#[test]
fn a_late_reply_cannot_lower_the_voting_bar() {
    let members = (0..3).map(|i| (i, NodeKind::Data)).collect();
    let log = vec![Entry::new(1, 1, vec![]), Entry::new(1, 2, vec![])];
    let cfg = Config::default();
    let round = cfg.election_timeout;
    let mut n = Node::restore(1, members, cfg, 0, 7, HardState { term: 1, voted_for: None }, (0, 0), log);
    let probe = |n: &mut Node, now| n.step(now, Input::Tick).into_iter().find_map(|o| match o {
        Output::Send { to: 2, msg: Message::RecoveryProbe { nonce, .. } } => Some(nonce),
        _ => None,
    }).unwrap();
    let reply = |from, nonce, last_index| Input::Receive {
        from, msg: Message::RecoveryResp { term: 1, nonce, recovering: from == 0, last_index, last_term: 1 },
    };
    let old = probe(&mut n, 1);
    let current = probe(&mut n, round + 1);
    n.step(round + 2, reply(2, current, 20));
    n.step(round + 3, reply(2, old, 1));
    // Only node 0 answers the next round. The bar now depends on what
    // node 1 remembers of node 2, not on the current round's answers.
    let next = probe(&mut n, 2 * round + 1);
    n.step(2 * round + 2, Input::Receive { from: 0, msg: Message::RecoveryProbe { term: 1, nonce: 9 << 24 | 1 } });
    n.step(2 * round + 3, reply(0, next, 1));
    n.step(3 * round + 1, Input::Tick);
    assert!(n.went_on());
    assert!(n.below_vote_bar(), "late index 1 erased index 20");
}

/// The crashed node hears one healthy peer. A request for a copy from
/// the third tells it nothing about what that peer may have confirmed.
#[test]
fn a_rebuild_request_is_not_a_healthy_reply() {
    let members = (0..3).map(|i| (i, NodeKind::Data)).collect();
    let mut n = Node::restore(1, members, Config::default(), 0, 7, HardState::default(), (0, 0), vec![]);
    let probes = n.step(1, Input::Tick);
    let nonce = probes.into_iter().find_map(|o| match o {
        Output::Send { to: 0, msg: Message::RecoveryProbe { nonce, .. } } => Some(nonce),
        _ => None,
    }).unwrap();
    let healthy = |from| Input::Receive { from, msg: Message::RecoveryResp {
        term: 0, nonce, recovering: false, last_index: 0, last_term: 0,
    }};
    n.step(2, healthy(0));
    n.step(3, Input::Rebuild { node: 2, start: 9 });
    assert!(n.is_recovering(), "a wiped node counted as healthy");
    // A healthy response in the same round would be enough.
    n.step(4, healthy(2));
    assert!(!n.is_recovering());
}
