//! A copy of the state is taken over while the log goes on.
use nadb_core::{Config, Entry, HardState, Input, Message, Node, NodeKind, Output};

fn entries(term: u64, from: u64, to: u64) -> Vec<Entry> {
    (from..=to).map(|i| Entry::new(term, i, vec![i as u8])).collect()
}

/// Node 1 has 1 to 10 and copies the state of node 0. Meanwhile node 2 leads
/// and sends it 11 to 25, which it confirms. The copy, at 22, comes too late:
/// node 2 may have told clients that 23 to 25 are safe, because of node 1.
#[test]
fn what_was_confirmed_during_a_copy_stays() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let mut n = Node::restore_clean(1, members, Config::default(), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), entries(1, 1, 10));
    let mut now = 0;
    let mut get = |n: &mut Node, from, msg| {
        now += 1;
        let mut said = 0;
        let mut todo = n.step(now, Input::Receive { from, msg });
        while let Some(o) = todo.pop() {
            match o {
                Output::Flush { seq } => todo.extend(n.step(now, Input::FlushDone { seq })),
                Output::Send { msg: Message::AppendResp { success: true, flushed, .. }, .. } => said = said.max(flushed),
                _ => {}
            }
        }
        said
    };
    get(&mut n, 0, Message::Append { term: 1, prev_index: 10, prev_term: 1, entries: vec![], commit: 10, leader_last: 22, durable: 10, sent: None });
    get(&mut n, 0, Message::Snapshot { term: 1, index: 20, last_term: 1 });
    // (Node 2 does not know yet how far all is confirmed.)
    let mut es = entries(1, 11, 22);
    es.extend(entries(2, 23, 25));
    let said = get(&mut n, 2, Message::Append { term: 2, prev_index: 10, prev_term: 1, entries: es, commit: 10, leader_last: 25, durable: 10, sent: None });
    assert_eq!(said, 25);
    n.step(100, Input::SnapshotInstalled { index: 22, term: 1 });
    assert_eq!(n.last_index(), 25, "entries it had confirmed are gone");
}

/// Of three data nodes one is down, one has to copy the state, and the third
/// has just become Peacekeeper: it can send what it knows to be durable, or
/// the two never confirm anything again.
#[test]
fn a_new_peacekeeper_can_send_its_state() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let mut n = Node::restore_clean(0, members, Config::default(), 0, 7, HardState { term: 1, voted_for: None }, (20, 1), entries(1, 21, 30));
    let mut now = 1;
    n.step(now, Input::Receive { from: 2, msg: Message::Append { term: 1, prev_index: 30, prev_term: 1, entries: vec![], commit: 30, leader_last: 30, durable: 28, sent: None } });
    while !n.is_leader() {
        now += 1_000;
        assert!(now < 10_000_000, "no Peacekeeper");
        let mut todo = n.step(now, Input::Tick);
        while let Some(o) = todo.pop() {
            let msg = match o {
                Output::Send { to: 1, msg: Message::PreVote { term, .. } } => Message::PreVoteResp { term, granted: true, current: 1 },
                Output::Send { to: 1, msg: Message::RequestVote { term, .. } } => Message::Vote { term, granted: true },
                _ => continue,
            };
            todo.extend(n.step(now, Input::Receive { from: 1, msg }));
        }
    }
    assert_eq!(n.durable_index(), 28);
}

/// Node 1 matched node 0's log of term 1 up to 10; 8 to 10 were never
/// confirmed. Node 2 leads term 2 with only 1 to 7 of them, and offers a copy
/// at 7. Node 1 holds 7, but its 8 to 10 are not node 2's: it may say that it
/// matches up to 7 only, or node 2 counts it for entries it does not hold
/// (planted fault 1 of docs/mutants/core-20261229-first.jsonl).
#[test]
fn a_copy_offer_of_a_new_term_is_matched_no_further_than_the_copy() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let mut n = Node::restore_clean(1, members, Config::default(), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), entries(1, 1, 10));
    let mut now = 0;
    let mut said = |n: &mut Node, from, msg| {
        now += 1;
        let mut got = None;
        let mut todo = n.step(now, Input::Receive { from, msg });
        while let Some(o) = todo.pop() {
            match o {
                Output::Flush { seq } => todo.extend(n.step(now, Input::FlushDone { seq })),
                Output::Send { msg: Message::AppendResp { success: true, received, .. }, .. } => got = Some(received),
                _ => {}
            }
        }
        got
    };
    assert_eq!(said(&mut n, 0, Message::Append { term: 1, prev_index: 10, prev_term: 1, entries: vec![], commit: 7, leader_last: 10, durable: 7, sent: None }), Some(10));
    let got = said(&mut n, 2, Message::Snapshot { term: 2, index: 7, last_term: 1 });
    assert!(got.is_some_and(|r| r <= 7), "node 1 says it matches node 2 up to {:?}", got);
}

/// The first word of a Peacekeeper of this term may be the offer of a copy:
/// after it the node knows who leads (where writes go, whose Release frees
/// it). Planted fault 8 of docs/mutants/core-20261229-first.jsonl.
#[test]
fn a_copy_offer_tells_who_leads() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let mut n = Node::restore_clean(1, members, Config::default(), 0, 7, HardState { term: 2, voted_for: None }, (0, 0), entries(1, 1, 3));
    assert_eq!(n.leader_hint(), None);
    n.step(1, Input::Receive { from: 2, msg: Message::Snapshot { term: 2, index: 20, last_term: 2 } });
    assert_eq!(n.leader_hint(), Some(2));
}
