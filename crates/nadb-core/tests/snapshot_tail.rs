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
    get(&mut n, 0, Message::Append { term: 1, prev_index: 10, prev_term: 1, entries: vec![], commit: 10, leader_last: 22, durable: 10 });
    get(&mut n, 0, Message::Snapshot { term: 1, index: 20, last_term: 1 });
    // (Node 2 does not know yet how far all is confirmed.)
    let mut es = entries(1, 11, 22);
    es.extend(entries(2, 23, 25));
    let said = get(&mut n, 2, Message::Append { term: 2, prev_index: 10, prev_term: 1, entries: es, commit: 10, leader_last: 25, durable: 10 });
    assert_eq!(said, 25);
    n.step(100, Input::SnapshotInstalled { index: 22, term: 1 });
    assert_eq!(n.last_index(), 25, "entries it had confirmed are gone");
}
