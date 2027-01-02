//! What a node must refuse, and must not confirm. Four faults planted here by an independent reviewer went
//! past `cargo test` on 28 December 2026 (two of them past 2,500 simulated clusters as well).
use nadb_core::{Config, Durability, Entry, HardState, Input, Message, Node, NodeKind, Output};

fn members() -> Vec<(u32, NodeKind)> {
    vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)]
}

#[test]
fn stale_candidate_one_entry_behind_gets_no_vote() {
    let mut n = Node::restore_clean(
        1, members(), Config::default(), 0, 7,
        HardState { term: 1, voted_for: None }, (0, 0),
        vec![Entry::new(1, 1, vec![1]), Entry::new(1, 2, vec![2])],
    );
    let out = n.step(1, Input::Receive { from: 0, msg: Message::RequestVote { term: 2, last_index: 1, last_term: 1, led: 0 } });
    let vote = out.iter().find_map(|o| match o { Output::Send { msg: Message::Vote { granted, .. }, .. } => Some(*granted), _ => None });
    assert_eq!(vote, Some(false), "a candidate missing the last entry received a vote");
}

#[test]
fn recently_heard_leader_blocks_prevote() {
    let mut n = Node::new(1, members(), Config::default(), 0, 7);
    n.step(0, Input::Receive { from: 0, msg: Message::Append {
        term: 1, prev_index: 0, prev_term: 0, entries: vec![], commit: 0, leader_last: 0, durable: 0, sent: None,
    } });
    let out = n.step(1, Input::Receive { from: 2, msg: Message::PreVote { term: 2, last_index: 0, last_term: 0, led: 0 } });
    let granted = out.iter().find_map(|o| match o { Output::Send { msg: Message::PreVoteResp { granted, .. }, .. } => Some(*granted), _ => None });
    assert_eq!(granted, Some(false), "a node that just heard its leader granted a pre-vote");
}

#[test]
fn recovering_node_behind_vote_bar_does_not_prevote() {
    let mut n = Node::restore(
        1, members(), Config::default(), 0, 7,
        HardState { term: 1, voted_for: None }, (0, 0),
        vec![Entry::new(1, 1, vec![1])],
    );
    let probes = n.step(1, Input::Tick);
    let nonce = probes.iter().find_map(|o| match o { Output::Send { msg: Message::RecoveryProbe { nonce, .. }, .. } => Some(*nonce), _ => None }).expect("recovery probe");
    for from in [0, 2] {
        n.step(2, Input::Receive { from, msg: Message::RecoveryResp {
            term: 1, nonce, recovering: false, last_index: 2, last_term: 1,
        } });
    }
    assert!(!n.is_recovering());
    let out = n.step(1_000_000, Input::Tick);
    assert!(!out.iter().any(|o| matches!(o, Output::Send { msg: Message::PreVote { .. }, .. })), "node behind recovery vote bar started a pre-vote");
}

fn flush(n: &mut Node, out: &[Output], now: u64) -> Vec<Output> {
    let mut all = Vec::new();
    for o in out {
        if let Output::Flush { seq } = o {
            let more = n.step(now, Input::FlushDone { seq: *seq });
            all.extend(flush(n, &more, now));
            all.extend(more);
        }
    }
    all
}

/// Node 0 leads the group with the vote of node 1.
fn leads() -> (Node, u64) {
    let mut n = Node::new(0, members(), Config::default(), 0, 7);
    let mut now = 0;
    let pre = loop {
        now += 1_000;
        let out = n.step(now, Input::Tick);
        if let Some(term) = out.iter().find_map(|o| match o { Output::Send { msg: Message::PreVote { term, .. }, .. } => Some(*term), _ => None }) {
            break term;
        }
        assert!(now < 1_000_000, "election did not start");
    };
    n.step(now, Input::Receive { from: 1, msg: Message::PreVoteResp { term: pre, granted: true, current: 0 } });
    let term = n.term();
    let out = n.step(now, Input::Receive { from: 1, msg: Message::Vote { term, granted: true } });
    assert!(n.is_leader());
    flush(&mut n, &out, now);
    (n, now)
}

fn write(n: &mut Node, now: u64, level: Durability) -> Vec<Output> {
    n.step(now, Input::Write { req: 7, payload: vec![9], level })
}

/// `from` has all of the log in memory, and up to `flushed` on disk.
fn has_it(n: &mut Node, now: u64, from: u32, flushed: u64) -> Vec<Output> {
    let (term, received) = (n.term(), n.last_index());
    n.step(now, Input::Receive { from, msg: Message::AppendResp { term, success: true, received, flushed, rejected: 0, echo: None } })
}

fn told(out: &[Output]) -> bool {
    out.iter().any(|o| matches!(o, Output::Ack { req: 7, .. }))
}

#[test]
fn instant_write_waits_for_a_second_disk() {
    let (mut n, now) = leads();
    let out = write(&mut n, now, Durability::Instant);
    let mut seen = flush(&mut n, &out, now);
    seen.extend(out);
    seen.extend(has_it(&mut n, now, 1, 0));
    seen.extend(has_it(&mut n, now, 2, 0));
    assert_eq!(n.commit_index(), n.last_index(), "the write was not received by all");
    assert!(!told(&seen), "Instant write was acknowledged with only one flushed disk");
    let last = n.last_index();
    assert!(told(&has_it(&mut n, now, 1, last)));
}

/// Node 2 is down. Node 1 has the write in memory only: if it crashes now, it
/// and node 2 could go on without the write. (Simulator seeds 50157023 and
/// 1243: confirmed writes were lost.)
#[test]
fn with_one_node_missing_a_default_write_waits_for_the_disks() {
    let (mut n, now) = leads();
    let out = write(&mut n, now, Durability::Default);
    let mut seen = flush(&mut n, &out, now);
    seen.extend(out);
    seen.extend(has_it(&mut n, now, 1, 0));
    assert!(!told(&seen), "confirmed from two memories while the third node is missing");
    let last = n.last_index();
    assert!(told(&has_it(&mut n, now, 1, last)), "two disks are enough");
}

/// All three have it in memory: nobody waits for a disk, not the leader's own.
#[test]
fn with_all_three_up_a_default_write_waits_for_no_disk() {
    let (mut n, now) = leads();
    let mut seen = write(&mut n, now, Durability::Default);
    seen.extend(has_it(&mut n, now, 1, 0));
    assert!(!told(&seen));
    assert!(told(&has_it(&mut n, now, 2, 0)));
}
