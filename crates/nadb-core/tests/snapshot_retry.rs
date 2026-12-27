//! A failed snapshot fetch must not leave the node waiting for a newer offer
//! (review finding): the driver runs one fetch at a time and ignores offers
//! that arrive meanwhile, so after a failure the next offer must start a fetch.

use nadb_core::{Config, Input, Message, Node, NodeKind, Output};

fn fetches(outs: &[Output]) -> Vec<u64> {
    outs.iter().filter_map(|o| match o {
        Output::FetchSnapshot { index, .. } => Some(*index),
        _ => None,
    }).collect()
}

fn offer(n: &mut Node, now: u64, index: u64) -> Vec<Output> {
    n.step(now, Input::Receive { from: 0, msg: Message::Snapshot { term: 1, index, last_term: 1 } })
}

#[test]
fn a_failed_fetch_lets_the_next_offer_through() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)];
    let mut n = Node::new(1, members, Config::default(), 0, 7);
    assert_eq!(fetches(&offer(&mut n, 1_000, 10)), vec![10]);
    // A newer offer while the fetch runs: the core asks again, the driver ignores it.
    assert_eq!(fetches(&offer(&mut n, 2_000, 20)), vec![20]);
    // The running fetch (for 10) fails.
    n.step(3_000, Input::SnapshotFailed { index: 10 });
    // The Peacekeeper keeps offering 20 (it has not compacted further): fetch again.
    assert_eq!(fetches(&offer(&mut n, 4_000, 20)), vec![20], "stuck until the Peacekeeper compacts again");
}

#[test]
fn an_offer_is_not_fetched_twice_while_running() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)];
    let mut n = Node::new(1, members, Config::default(), 0, 7);
    assert_eq!(fetches(&offer(&mut n, 1_000, 10)), vec![10]);
    assert!(fetches(&offer(&mut n, 2_000, 10)).is_empty());
    // Installed: the base moves, a repeat offer is answered, not fetched.
    n.step(3_000, Input::SnapshotInstalled { index: 10, term: 1 });
    assert_eq!(n.snapshot_index(), 10);
    assert!(fetches(&offer(&mut n, 4_000, 10)).is_empty());
}
