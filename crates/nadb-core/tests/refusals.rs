//! Old refusals that come in at once bring about one probe, not one Append
//! each: else a pair of nodes that fell apart keeps each other busy.

use nadb_core::{mark, Config, Durability, Input, Message, Node, NodeKind, Output};

const MS: u64 = 1_000;

/// Steps a node; its disk is at once. Gives what it sends to node 1.
fn to_1(n: &mut Node, now: u64, input: Input) -> Vec<Message> {
    let (mut todo, mut out) = (vec![input], Vec::new());
    while let Some(input) = todo.pop() {
        for o in n.step(now, input) {
            match o {
                Output::Send { to: 1, msg } => out.push(msg),
                Output::Flush { seq } => todo.push(Input::FlushDone { seq }),
                _ => {}
            }
        }
    }
    out
}

const ET: u64 = 300 * MS;

fn answer(term: u64, success: bool, received: u64, rejected: u64) -> Input {
    Input::Receive { from: 1, msg: Message::AppendResp { term, success, received, flushed: received, rejected: if success { mark(ET) } else { rejected }, echo: None } }
}

/// Node 0 leads, node 1 has its log, and 50 writes are on their way to it,
/// an Append each. Gives the entry before each of them.
fn fifty_on_their_way() -> (Node, u64, Vec<u64>) {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let mut n = Node::new(0, members, Config { max_batch: 1, ..Config::default() }, 0, 7);
    let mut now = 0;
    while !n.is_leader() {
        now += 10 * MS;
        assert!(now < 10_000 * MS, "node 0 does not lead");
        to_1(&mut n, now, Input::Tick);
        let term = n.term();
        to_1(&mut n, now, Input::Receive { from: 1, msg: Message::PreVoteResp { term: term + 1, granted: true, current: term } });
        let term = n.term();
        to_1(&mut n, now, Input::Receive { from: 1, msg: Message::Vote { term, granted: true } });
    }
    let (term, had) = (n.term(), n.last_index());
    to_1(&mut n, now, answer(term, true, had, 0));
    let mut prevs = Vec::new();
    for req in 0..50 {
        for m in to_1(&mut n, now, Input::Write { req, payload: vec![1; 10], level: Durability::Default }) {
            if let Message::Append { prev_index, .. } = m {
                prevs.push(prev_index);
            }
        }
    }
    assert_eq!(prevs, (had..had + 50).collect::<Vec<_>>());
    (n, now, prevs)
}

/// The first of the 50 was lost: node 1 refuses the 49 others, and some come
/// in twice.
#[test]
fn many_old_refusals_bring_about_one_probe() {
    for turned in [false, true] {
        let (mut n, now, prevs) = fifty_on_their_way();
        let (term, had) = (n.term(), prevs[0]);
        let mut old: Vec<u64> = prevs[1..].iter().chain(&prevs[10..20]).copied().collect();
        if turned {
            old.reverse();
        }
        let sent: usize = old.iter().map(|p| to_1(&mut n, now, answer(term, false, had, *p)).len()).sum();
        assert_eq!(sent, 1, "{} old refusals brought about {sent} messages", old.len());
        // And it goes on when the probe is answered.
        assert!(!to_1(&mut n, now, answer(term, true, had + 1, 0)).is_empty());
    }
}
