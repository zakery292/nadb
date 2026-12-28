//! Two data nodes and a witness, and one data node (0) that is gone: which
//! restarts of the others leave a Peacekeeper (P360).

use nadb_core::{Config, Durability, Entry, HardState, Input, Message, Node, NodeId, NodeKind, Output};
use std::collections::BTreeMap;

const MEMBERS: [(NodeId, NodeKind); 3] = [(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)];

#[derive(Default, Clone)]
struct Disk {
    hard: HardState,
    log: Vec<Entry>,
}

struct Net {
    now: u64,
    nodes: BTreeMap<NodeId, Node>,
    disks: BTreeMap<NodeId, Disk>,
    wire: Vec<(NodeId, NodeId, Message)>,
}

impl Net {
    fn step(&mut self, id: NodeId, input: Input) {
        let mut todo = vec![input];
        while let Some(i) = todo.pop() {
            let Some(n) = self.nodes.get_mut(&id) else { return };
            for o in n.step(self.now, i) {
                let d = self.disks.entry(id).or_default();
                match o {
                    Output::Send { to, msg } => self.wire.push((id, to, msg)),
                    Output::SaveHardState(h) => d.hard = h,
                    Output::AppendLog { entries } => d.log.extend(entries),
                    Output::TruncateLog { from } => d.log.retain(|e| e.index < from),
                    Output::Flush { seq } => todo.push(Input::FlushDone { seq }),
                    _ => {}
                }
            }
        }
    }
    fn run(&mut self, ms: u64) {
        for _ in 0..ms {
            self.now += 1_000;
            for id in 0..3 {
                self.step(id, Input::Tick);
            }
            for (from, to, msg) in std::mem::take(&mut self.wire) {
                self.step(to, Input::Receive { from, msg });
            }
        }
    }
    fn start(&mut self, id: NodeId, clean: bool) {
        let d = self.disks.get(&id).cloned().unwrap_or_default();
        let how = if clean { Node::restore_clean } else { Node::restore };
        self.nodes.insert(id, how(id, MEMBERS.to_vec(), Config::default(), self.now, 11 + id as u64 + self.now, d.hard, (0, 0), d.log));
    }
    fn leader(&self) -> Option<NodeId> {
        self.nodes.iter().find(|(_, n)| n.is_leader()).map(|(id, _)| *id)
    }
}

/// All three, then node 0 is gone and 1 leads.
fn without_0() -> Net {
    let mut net = Net { now: 0, nodes: BTreeMap::new(), disks: BTreeMap::new(), wire: Vec::new() };
    for (id, _) in MEMBERS {
        net.nodes.insert(id, Node::new(id, MEMBERS.to_vec(), Config::default(), 0, 3 + id as u64));
    }
    net.run(2_000);
    assert!(net.leader().is_some());
    net.nodes.remove(&0);
    net.run(3_000);
    assert_eq!(net.leader(), Some(1));
    net
}

#[test]
fn the_witness_restarts() {
    let mut net = without_0();
    net.nodes.remove(&2);
    net.run(2_000);
    assert_eq!(net.leader(), None);
    net.start(2, false);
    net.run(3_000);
    assert_eq!(net.leader(), Some(1));
}

#[test]
fn both_crash_and_start_one_after_the_other() {
    for apart in [0, 1, 5, 100, 700, 5_000] {
        for first in [1, 2] {
            let mut net = without_0();
            net.nodes.clear();
            net.start(first, false);
            net.run(apart);
            net.start(3 - first, false);
            net.run(4_000);
            assert_eq!(net.leader(), Some(1), "{first} first, {apart} ms apart");
        }
    }
}

#[test]
fn a_clean_stop_waits_for_nobody_and_a_crash_does() {
    let mut net = without_0();
    assert!(net.nodes[&1].may_stop_clean());
    net.nodes.remove(&1);
    net.run(1_000);
    let crashed = Net { now: net.now, nodes: BTreeMap::new(), disks: net.disks.clone(), wire: Vec::new() };
    net.start(1, true);
    net.run(3_000);
    assert_eq!(net.leader(), Some(1));
    // The witness is in step, and node 0 may know of a write that 1 lost.
    let mut net = Net { now: net.now, nodes: std::mem::take(&mut net.nodes), ..crashed };
    net.start(1, false);
    assert!(!net.nodes[&1].may_stop_clean());
    net.run(5_000);
    assert_eq!(net.leader(), None);
}

/// Node 1 was stopped, 0 and the witness confirmed a write, all went down.
/// Node 0 comes back with an empty directory: it has forgotten what it
/// confirmed. `torn`: and the witness without its last entry. Who leads then:
/// (node, its log's end), and the entry confirmed.
fn wiped(torn: bool) -> (Option<(NodeId, u64)>, u64) {
    let mut net = Net { now: 0, nodes: BTreeMap::new(), disks: BTreeMap::new(), wire: Vec::new() };
    for (id, _) in MEMBERS {
        net.nodes.insert(id, Node::new(id, MEMBERS.to_vec(), Config::default(), 0, 3 + id as u64));
    }
    net.run(2_000);
    assert!(net.nodes[&1].may_stop_clean());
    net.nodes.remove(&1);
    net.run(2_000);
    assert_eq!(net.leader(), Some(0));
    net.step(0, Input::Write { req: 1, payload: b"confirmed".to_vec(), level: Durability::Instant });
    net.run(100);
    let at = net.nodes[&0].durable_index();
    assert!(at > net.disks[&1].log.len() as u64);
    net.nodes.clear();
    net.disks.remove(&0);
    net.nodes.insert(0, Node::new(0, MEMBERS.to_vec(), Config::default(), net.now, 77));
    net.start(1, true);
    if torn {
        let log = &mut net.disks.get_mut(&2).unwrap().log;
        log.retain(|e| e.index < at);
        net.start(2, false);
    }
    net.run(5_000);
    (net.leader().map(|l| (l, net.nodes[&l].last_index())), at)
}

#[test]
#[ignore = "R10: a node with an empty directory votes at once"]
fn a_wiped_node_does_not_vote_for_one_that_lacks_a_write() {
    let (led, at) = wiped(false);
    assert_eq!(led, None, "a leader (node, end of its log) without entry {at}, which was confirmed");
}

#[test]
#[ignore = "R10: a node with an empty directory votes at once"]
fn a_wiped_node_and_one_with_a_torn_end_do_not_go_on() {
    let (led, at) = wiped(true);
    assert_eq!(led, None, "a leader (node, end of its log) without entry {at}, which was confirmed");
}
