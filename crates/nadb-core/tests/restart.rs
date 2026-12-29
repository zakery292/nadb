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
    /// Node `id` without files asks the Peacekeeper for a state until it gets
    /// one, as rebuild.rs does. (These logs keep all entries: a state is the
    /// log up to there.) False: nobody could give it one.
    fn rebuild(&mut self, id: NodeId, start: u64) -> bool {
        for _ in 0..3_000 {
            if let Some(l) = self.leader() {
                self.step(l, Input::Rebuild { node: id, start });
                let n = &self.nodes[&l];
                if n.rebuild_ready(id, start).is_some_and(|r| r.0) {
                    let (at, term) = (n.durable_index(), n.term());
                    let kind = MEMBERS[id as usize].1;
                    let log = self.disks[&l].log.iter().filter(|e| e.index <= at).map(|e| if kind == NodeKind::Data { e.clone() } else { e.metadata() }).collect();
                    self.disks.insert(id, Disk { hard: HardState { term, voted_for: Some(id) }, log });
                    self.start(id, false);
                    return true;
                }
            }
            self.run(1);
        }
        false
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
            // (Node 0 may be up and only not heard: they ask it for 10 s.)
            net.run(4_000);
            assert_eq!(net.leader(), None, "{first} first, {apart} ms apart");
            net.run(10_000);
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
/// confirmed. `witness`: that one is up too (one whose log is damaged does
/// not start). Who leads then:
/// (node, its log's end), and the entry confirmed.
fn wiped(witness: bool) -> (Option<(NodeId, u64)>, u64) {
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
    net.start(1, true);
    if witness {
        net.start(2, false);
    }
    assert!(!net.rebuild(0, 77));
    (net.leader().map(|l| (l, net.nodes[&l].last_index())), at)
}

#[test]
fn a_wiped_node_does_not_vote_for_one_that_lacks_a_write() {
    let (led, at) = wiped(false);
    assert_eq!(led, None, "a leader (node, end of its log) without entry {at}, which was confirmed");
}

#[test]
fn nor_does_the_witness() {
    let (led, at) = wiped(true);
    assert_eq!(led, None, "a leader (node, end of its log) without entry {at}, which was confirmed");
}

/// Each node in turn comes back without files while the others are up. What
/// it confirmed before counts for nothing: not when it is said again late.
#[test]
fn a_wiped_node_gets_a_state_and_counts_again() {
    for id in 0..3 {
        let mut net = Net { now: 0, nodes: BTreeMap::new(), disks: BTreeMap::new(), wire: Vec::new() };
        for (id, _) in MEMBERS {
            net.nodes.insert(id, Node::new(id, MEMBERS.to_vec(), Config::default(), 0, 3 + id as u64));
        }
        net.run(2_000);
        net.nodes.remove(&id);
        net.disks.remove(&id);
        net.run(2_000);
        let l = net.leader().expect("two of three are up");
        let (term, last) = (net.nodes[&l].term(), net.nodes[&l].last_index());
        net.step(l, Input::Rebuild { node: id, start: 5 });
        assert_eq!(net.nodes[&l].rebuild_ready(id, 5), Some((false, last + 1)));
        assert_eq!(net.nodes[&l].rebuild_ready(id, 6), None);
        let late = Message::AppendResp { term, success: true, received: last, flushed: last, rejected: 0, echo: None };
        net.step(l, Input::Receive { from: id, msg: late });
        assert!(net.nodes[&l].peer_progress().contains(&(id, 0, 0)));
        assert_eq!(net.nodes[&l].rebuild_ready(id, 5), Some((false, last + 1)));
        assert!(net.rebuild(id, 5));
        // The other one goes: the new one is as good as it was.
        net.run(1_000);
        let other = (0..3).find(|o| *o != id && *o != l).unwrap();
        net.nodes.remove(&other);
        net.run(2_000);
        assert_eq!(net.leader(), Some(l));
        net.step(l, Input::Write { req: 1, payload: b"w".to_vec(), level: Durability::Instant });
        net.run(100);
        let n = &net.nodes[&l];
        assert_eq!(n.durable_index(), n.last_index());
        assert!(n.peer_progress().contains(&(id, n.last_index(), n.last_index())));
    }
}

/// Node 2 voted for 0 in term T and lost its files; 1 was a candidate in T
/// too, and asks again.
#[test]
fn a_wiped_node_does_not_vote_twice_in_a_term() {
    let mut net = Net { now: 0, nodes: BTreeMap::new(), disks: BTreeMap::new(), wire: Vec::new() };
    for (id, _) in MEMBERS {
        net.nodes.insert(id, Node::new(id, MEMBERS.to_vec(), Config::default(), 0, 3 + id as u64));
    }
    net.run(2_000);
    let l = net.leader().unwrap();
    let t = net.nodes[&l].term();
    net.nodes.remove(&2);
    net.disks.remove(&2);
    assert!(net.rebuild(2, 9));
    let last = net.nodes[&l].last_index();
    let mut ask = |at, term| {
        let n = net.nodes.get_mut(&2).unwrap();
        let out = n.step(at, Input::Receive { from: 1 - l, msg: Message::RequestVote { term, last_index: last + 9, last_term: t, led: 0 } });
        out.iter().any(|o| matches!(o, Output::Send { msg: Message::Vote { granted: true, .. }, .. }))
    };
    assert!(!ask(net.now, t));
    // It hears the Peacekeeper: promised (docs/16-read-lease.md). Later not.
    assert!(!ask(net.now, t + 1));
    let later = net.now + Config::default().election_timeout + 1;
    assert!(!ask(later, t), "its vote in the term it lost is spent");
    assert!(ask(later, t + 1));
}
