//! An Append that was sent before a node crashed and arrives after its restart
//! does not say that the node has everything: it may have confirmed more from
//! memory in between (simulator: seed 17240, `--topology 3d`).

use nadb_core::{Config, Entry, HardState, Input, Message, Node, NodeId, NodeKind, Output};

const MEMBERS: [(NodeId, NodeKind); 3] = [(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];

fn append(prev: u64, entries: Vec<Entry>, last: u64) -> Message {
    Message::Append { term: 1, prev_index: prev, prev_term: u64::from(prev > 0), entries, commit: prev, leader_last: last, durable: 0, sent: None }
}

#[test]
fn an_append_from_before_the_crash_does_not_end_the_recovery() {
    // Node 1 leads and has 1 to 5. Node 2 confirmed 5 from memory, crashed, and has 1 to 4 on disk.
    let log: Vec<Entry> = (1..=5).map(|i| Entry::new(1, i, vec![i as u8])).collect();
    let mut n = Node::restore(2, MEMBERS.to_vec(), Config::default(), 0, 7, HardState { term: 1, voted_for: Some(1) }, (0, 0), log[..4].to_vec());
    let mut now = 0;
    let mut nonce = None;
    while nonce.is_none() {
        now += 1_000;
        for o in n.step(now, Input::Tick) {
            if let Output::Send { to: 1, msg: Message::RecoveryProbe { nonce: x, .. } } = o {
                nonce = Some(x);
            }
        }
    }
    // Sent when the leader's log ended at 4.
    n.step(now, Input::Receive { from: 1, msg: append(4, Vec::new(), 4) });
    assert!(n.is_recovering(), "it lacks entry 5, which it confirmed");
    // The leader answers: its log ends at 5.
    n.step(now, Input::Receive { from: 1, msg: Message::RecoveryResp { term: 1, nonce: nonce.unwrap(), recovering: false, last_index: 5, last_term: 1 } });
    n.step(now, Input::Receive { from: 1, msg: append(4, Vec::new(), 4) });
    assert!(n.is_recovering(), "still without entry 5");
    n.step(now, Input::Receive { from: 1, msg: append(4, log[4..].to_vec(), 5) });
    assert!(!n.is_recovering(), "it has all the leader has");
}
