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
