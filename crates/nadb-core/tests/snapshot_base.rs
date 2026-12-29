//! A new log base drops the tail: nothing past it may count as matching
//! the Peacekeeper's log afterwards.

use nadb_core::{Config, Entry, Input, Message, Node, NodeKind, Output};

const ET: u64 = 300_000;

fn drive(n: &mut Node, now: u64, input: Input) {
    let outs = n.step(now, input);
    for o in outs {
        if let Output::Flush { seq } = o {
            n.step(now, Input::FlushDone { seq });
        }
    }
}

#[test]
fn a_witness_base_past_its_commit_drops_what_it_had_verified() {
    // (Found by the simulator with nodes of different election times: the
    // tail went with the new base, but `verified` stayed past it, and the
    // next Append raised commit past the log's end: an assert, the node
    // stopped.)
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)];
    let mut w = Node::new(2, members, Config { election_timeout: ET, heartbeat: ET / 5, ..Config::default() }, 0, 3);
    let ap = |prev: u64, entries: Vec<Entry>, commit: u64| Message::Append { term: 1, prev_index: prev, prev_term: if prev == 0 { 0 } else { 1 }, entries, commit, leader_last: 3, durable: commit, sent: None };
    let e = |i: u64| Entry::new(1, i, vec![i as u8]).metadata();
    drive(&mut w, ET, Input::Receive { from: 0, msg: ap(0, vec![e(1), e(2), e(3)], 1) });
    assert_eq!((w.last_index(), w.commit_index()), (3, 1));
    drive(&mut w, ET + 1, Input::Receive { from: 0, msg: Message::Snapshot { term: 1, index: 2, last_term: 1 } });
    assert_eq!((w.last_index(), w.commit_index()), (2, 2), "the base at 2, its tail gone");
    // A late Append from before the base, that says 3 is committed.
    drive(&mut w, ET + 2, Input::Receive { from: 0, msg: ap(0, vec![e(1)], 3) });
    assert!(w.commit_index() <= w.last_index());
}
