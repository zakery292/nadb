//! A node that may be bound by a promise from before its start (docs/16, b)
//! does not vote for itself either.

use nadb_core::{Config, Entry, HardState, Input, Node, NodeKind, Output, ReadProof};

const MS: u64 = 1_000;

/// Three data nodes. Node 0 leads and node 1 promises it 5 s. Node 1 starts
/// again with an election timeout of 100 ms, node 2 has not heard node 0 for
/// long. The two must not elect another while node 0 reads on that promise.
#[test]
fn a_promise_from_before_the_start_binds_its_own_vote() {
    let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Data)];
    let cfg = |ms: u64| Config { election_timeout: ms * MS, heartbeat: ms * MS / 5, ..Config::default() };
    let mut nodes: Vec<Node> = (0..3).map(|i| Node::new(i, members.clone(), cfg(if i == 2 { 100 } else { 5_000 }), 0, 3 + i as u64)).collect();
    let mut disk: Vec<(HardState, Vec<Entry>)> = vec![Default::default(); 3];
    // Steps node `at`, and all that follows from it, in no time.
    fn run(nodes: &mut [Node], disk: &mut [(HardState, Vec<Entry>)], now: u64, at: usize, input: Input, open: &dyn Fn(usize, usize) -> bool) {
        let mut todo = vec![(at, input)];
        while let Some((i, input)) = todo.pop() {
            for o in nodes[i].step(now, input) {
                match o {
                    Output::Send { to, msg } if open(i, to as usize) => todo.insert(0, (to as usize, Input::Receive { from: i as u32, msg })),
                    Output::Flush { seq } => todo.push((i, Input::FlushDone { seq })),
                    Output::SaveHardState(h) => disk[i].0 = h,
                    Output::AppendLog { entries } => disk[i].1.extend(entries),
                    _ => {}
                }
            }
        }
    }
    let mut now = 0;
    while !nodes[0].is_leader() || !matches!(nodes[0].read_proof(now), ReadProof::Lease { .. }) {
        now += 10 * MS;
       assert!(now < 60_000 * MS, "node 0 does not lead");
        // (Only node 0 stands.)
        run(&mut nodes, &mut disk, now, 0, Input::Tick, &|_, _| true);
    }
    // Node 1 crashes and is back at once, with its log.
    let started = now;
    let (hard, log) = disk[1].clone();
    nodes[1] = Node::restore_clean(1, members, cfg(100), now, 9, hard, (0, 0), log);
    nodes[1].promised_before(5_000 * MS, 5_000 * MS);
    while now < started + 2_000 * MS {
        now += 10 * MS;
        for i in [1, 2] {
            run(&mut nodes, &mut disk, now, i, Input::Tick, &|a, b| a != 0 && b != 0);
        }
        let other = (1..3).any(|i| nodes[i].is_leader());
       assert!(!(other && matches!(nodes[0].read_proof(now), ReadProof::Lease { .. })), "another node leads {} ms after the start, and node 0 still reads on its lease", (now - started) / MS);
    }
}
