//! Rules that the simulator does not see broken: it looks for lost writes, not
//! for a wrong word to a client or a wait without need.

use nadb_core::{Config, Durability, Input, Message, Node, NodeId, NodeKind, Output};

/// `fast` promises the Peacekeeper's memory and no more, so no copy is missing:
/// its answer never says `degraded`, also when nobody else is there.
#[test]
fn a_fast_write_is_never_called_degraded() {
    let members: Vec<(NodeId, NodeKind)> = vec![(0, NodeKind::Data)];
    let mut n = Node::new(0, members, Config::default(), 0, 3);
    let mut now = 0;
    while !n.is_leader() {
        now += 1_000;
        assert!(now < 5_000_000, "a group of one leads itself");
        for o in n.step(now, Input::Tick) {
            if let Output::Flush { seq } = o {
                n.step(now, Input::FlushDone { seq });
            }
        }
    }
    let out = n.step(now, Input::Write { req: 1, payload: vec![1], level: Durability::Fast });
    let said: Vec<_> = out.iter().filter_map(|o| match o {
        Output::Ack { req, level, degraded, .. } => Some((*req, *level, *degraded)),
        _ => None,
    }).collect();
    assert_eq!(said, [(1, Durability::Fast, false)]);
}

/// Who leads knows what the other data node has on disk, and leaves the witness out.
#[test]
fn what_the_other_data_node_has() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)];
    let mut n = Node::new(0, members, Config::default(), 0, 3);
    assert!(n.data_copies().is_empty());
    let mut now = 0;
    while !n.is_leader() {
        now += 1_000;
        assert!(now < 5_000_000, "the witness votes for it");
        let mut out = n.step(now, Input::Tick);
        while let Some(o) = out.pop() {
            let msg = match o {
                Output::Send { to: 2, msg: Message::PreVote { term, .. } } => Message::PreVoteResp { term, granted: true, current: 0 },
                Output::Send { to: 2, msg: Message::RequestVote { term, .. } } => Message::Vote { term, granted: true },
                _ => continue,
            };
            out.extend(n.step(now, Input::Receive { from: 2, msg }));
        }
    }
    assert_eq!(n.data_copies(), [(1, 0, now)]);
    let (term, last, later) = (n.term(), n.last_index(), now + 5_000);
    n.step(later, Input::Receive { from: 1, msg: Message::AppendResp { term, success: true, received: last, flushed: last, rejected: 0, echo: None } });
    assert_eq!(n.data_copies(), [(1, last, later)]);
    // It comes without its files: nothing it had counts.
    n.step(later, Input::Rebuild { node: 1, start: 9 });
    assert_eq!(n.data_copies(), [(1, 0, 0)]);
}

/// Up to three members: one answer is enough, or a node without files waits for
/// ever for one that cannot be asked. With more, all: one that is not heard may
/// have its forgotten vote in a later term.
#[test]
fn how_many_a_node_without_files_must_hear() {
    let hears: Vec<usize> = (2..=7).map(Node::rebuild_hears).collect();
    assert_eq!(hears, [1, 1, 3, 4, 5, 6]);
}

/// An Append of an older term is refused, whatever it holds. Its sender may
/// just have won this term: a yes would count for entries that are not here,
/// and a confirmed write could be lost (planted fault 9 of the second set).
#[test]
fn an_append_of_an_older_term_is_refused() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let mut n = Node::new(0, members, Config::default(), 0, 3);
    let append = |term| Message::Append { term, prev_index: 0, prev_term: 0, entries: vec![], commit: 0, leader_last: 0, durable: 0, sent: None };
    n.step(1_000, Input::Receive { from: 2, msg: append(5) });
    assert_eq!(n.term(), 5);
    let out = n.step(2_000, Input::Receive { from: 1, msg: append(4) });
    let said: Vec<_> = out.iter().filter_map(|o| match o {
        Output::Send { to: 1, msg: Message::AppendResp { term, success, flushed, .. } } => Some((*term, *success, *flushed)),
        _ => None,
    }).collect();
    assert_eq!(said, [(5, false, 0)]);
}
