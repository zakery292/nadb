//! The promise a voter gives its Peacekeeper (docs/16-read-lease.md, P428):
//! no vote for anyone else while it runs, also after a restart.

use nadb_core::{Config, HardState, Input, Message, Node, NodeKind, Output};

const ET: u64 = 300_000;

fn members() -> Vec<(u32, NodeKind)> {
    vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)]
}

fn cfg(et: u64) -> Config {
    Config { election_timeout: et, heartbeat: et / 5, ..Config::default() }
}

fn heartbeat(n: &mut Node, now: u64, term: u64) -> Vec<Output> {
    n.step(now, Input::Receive { from: 0, msg: Message::Append { term, prev_index: 0, prev_term: 0, entries: vec![], commit: 0, leader_last: 0, durable: 0, sent: Some(now) } })
}

fn vote(n: &mut Node, now: u64, term: u64) -> Option<(u64, bool)> {
    n.step(now, Input::Receive { from: 1, msg: Message::RequestVote { term, last_index: 99, last_term: 99, led: 0 } }).into_iter().find_map(|o| match o {
        Output::Send { to: 1, msg: Message::Vote { term, granted } } => Some((term, granted)),
        _ => None,
    })
}

fn prevote(n: &mut Node, now: u64, term: u64) -> Option<bool> {
    n.step(now, Input::Receive { from: 1, msg: Message::PreVote { term, last_index: 99, last_term: 99, led: 0 } }).into_iter().find_map(|o| match o {
        Output::Send { to: 1, msg: Message::PreVoteResp { granted, .. } } => Some(granted),
        _ => None,
    })
}

fn saved(outs: &[Output]) -> Option<u64> {
    outs.iter().find_map(|o| match o {
        Output::SavePromise(us) => Some(*us),
        _ => None,
    })
}

#[test]
fn a_real_vote_is_refused_while_promised_and_its_term_not_taken() {
    // The witness (2) heard Peacekeeper 0 of term 1 a moment ago.
    let mut n = Node::new(2, members(), cfg(ET), 0, 7);
    heartbeat(&mut n, ET + 1_000, 1);
    // (A pre-vote granted before that heartbeat is not enough: the real
    // vote that follows it is refused as well.)
    assert_eq!(vote(&mut n, ET + 2_000, 2), Some((1, false)));
    assert_eq!(n.term(), 1, "the candidate's term is not taken");
    assert_eq!(prevote(&mut n, ET + 3_000, 2), Some(false));
    // Once the promise has run out it votes.
    assert_eq!(vote(&mut n, 2 * ET + 2_000, 2), Some((2, true)));
}

#[test]
fn nothing_is_granted_for_an_election_timeout_after_a_start() {
    for clean in [false, true] {
        let start = if clean { Node::restore_clean } else { Node::restore };
        let mut n = start(2, members(), cfg(ET), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
        assert_eq!(prevote(&mut n, 1_000, 2), Some(false));
        assert_eq!(vote(&mut n, ET - 1_000, 2), Some((1, false)));
        assert_eq!(vote(&mut n, ET + 1_000, 2), Some((2, true)), "clean {}", clean);
    }
}

#[test]
fn a_longer_promise_from_before_a_restart_is_waited_out() {
    // Promised 1000 ms before the stop, now runs with 100 ms.
    let mut n = Node::restore(2, members(), cfg(100_000), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
    n.promised_before(1_000_000, 1_000_000);
    assert_eq!(vote(&mut n, 200_000, 2), Some((1, false)));
    assert_eq!(vote(&mut n, 999_000, 2), Some((1, false)));
    assert_eq!(vote(&mut n, 1_001_000, 2), Some((2, true)));
}

#[test]
fn the_promise_is_on_disk_before_the_answer_and_is_lowered_only_after_the_old_one() {
    let mut n = Node::new(2, members(), cfg(ET), 0, 7);
    let outs = heartbeat(&mut n, 1_000, 1);
    let save = outs.iter().position(|o| matches!(o, Output::SavePromise(ET))).expect("saved");
    let answer = outs.iter().position(|o| matches!(o, Output::Send { msg: Message::AppendResp { .. }, .. })).expect("answered");
    assert!(save < answer, "durable before the answer that makes the promise");
    assert_eq!(saved(&heartbeat(&mut n, 2_000, 1)), None, "written once");

    // A start with 1000 ms on disk and 300 ms now: the smaller value is
    // written only once 1000 ms from the start have passed (a time on disk
    // would be of another boot's clock).
    let mut n = Node::restore(2, members(), cfg(ET), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
    n.promised_before(1_000_000, 1_000_000);
    assert_eq!(saved(&heartbeat(&mut n, 500_000, 1)), None);
    assert_eq!(saved(&heartbeat(&mut n, 999_000, 1)), None);
    assert_eq!(saved(&heartbeat(&mut n, 1_000_000, 1)), Some(ET));
}

#[test]
fn without_a_promise_on_disk_the_longest_is_waited_out_and_written_before_the_first_answer() {
    // (The reviewer's replay: a witness promised 5 s, its file was lost, and
    // it came back with 100 ms. The start finds no promise: it waits the
    // longest one allowed, whatever its election timeout is now.)
    let most = nadb_core::MAX_ELECTION_TIMEOUT;
    let mut n = Node::restore(2, members(), cfg(100_000), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
    n.promised_before(most, 0);
    assert_eq!(vote(&mut n, 1_126_000, 2), Some((1, false)), "not at +1126 ms, when the new Peacekeeper wrote");
    assert_eq!(vote(&mut n, 5_000_000, 2), Some((1, false)));
    // Its first promise: the longest goes to disk first, so that a crash
    // now and a start with the file waits it out again, not only 100 ms.
    let outs = heartbeat(&mut n, 6_000_000, 1);
    let save = outs.iter().position(|o| matches!(o, Output::SavePromise(p) if *p == most)).expect("the longest saved");
    let answer = outs.iter().position(|o| matches!(o, Output::Send { msg: Message::AppendResp { .. }, .. })).expect("answered");
    assert!(save < answer);
    assert_eq!(saved(&heartbeat(&mut n, most - 1, 1)), None);
    assert_eq!(saved(&heartbeat(&mut n, most, 1)), Some(100_000), "lowered once the longest has run out");
    // A start after an upgrade: the same rule, no exception.
    let mut u = Node::restore(2, members(), cfg(ET), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
    u.promised_before(most, 0);
    assert_eq!(saved(&heartbeat(&mut u, 1_000, 1)), Some(most), "the file is there before the first echo");
}

#[test]
fn every_node_writes_its_present_promise_once_the_one_from_before_has_run_out() {
    // (A Peacekeeper takes no Append and promised nothing: without this its
    // file stayed missing and each of its starts waited the longest.)
    let most = nadb_core::MAX_ELECTION_TIMEOUT;
    let tick = |n: &mut Node, now| saved(&n.step(now, Input::Tick));
    let mut n = Node::restore(0, members(), cfg(ET), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
    n.promised_before(most, 0);
    assert_eq!(tick(&mut n, 1_000), None, "nothing written while the longest may run");
    assert_eq!(tick(&mut n, most - 1), None);
    assert_eq!(tick(&mut n, most), Some(ET), "its own once that has run out");
    assert_eq!(tick(&mut n, most + ET), None, "written once");
    // A fresh node: at its first tick.
    let mut f = Node::new(1, members(), cfg(ET), 0, 7);
    f.promised_before(0, 0);
    assert_eq!(tick(&mut f, 1_000), Some(ET));
    // A file that holds ours already: nothing.
    let mut k = Node::restore(2, members(), cfg(ET), 0, 7, HardState { term: 1, voted_for: None }, (0, 0), vec![]);
    k.promised_before(ET, ET);
    assert_eq!(tick(&mut k, ET), None);
}
