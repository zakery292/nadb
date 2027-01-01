//! Correctness checks run during and after every simulated run (charter T2).

use std::collections::BTreeMap;

use nadb_core::{entry_checksum, Durability, Entry, Index, NodeId, Term};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// At most one node is impaired (crashed, or restarted and still
    /// recovering) at any moment. Network faults are unlimited. Default and
    /// instant writes must never be lost.
    SingleFault,
    /// Any number of nodes may crash at once, including all of them. Only
    /// instant writes must survive; fast and default losses are counted.
    Chaos,
}

#[derive(Clone, Debug)]
pub struct Acked {
    pub req: u64,
    pub checksum: u64,
    pub term: Term,
    pub level: Durability,
}

/// One outcome per confirmed request, independent of how many replicas or
/// diagnostics mention it. Kept but unreadable is separate from losses.
#[derive(Default, Debug, Clone)]
pub struct Losses {
    pub overlap: u64,
    pub wiped: u64,
    /// Subset of wiped. One data copy at confirmation for this level.
    pub one_copy: u64,
    pub excess: u64,
    pub unexplained: u64,
    pub kept: u64,
}

impl Losses {
    pub fn total(&self) -> u64 {
        self.overlap + self.wiped + self.excess + self.unexplained
    }

    pub fn add(&mut self, other: &Self) {
        self.overlap += other.overlap;
        self.wiped += other.wiped;
        self.one_copy += other.one_copy;
        self.excess += other.excess;
        self.unexplained += other.unexplained;
        self.kept += other.kept;
    }
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub lost_fast: u64,
    pub default_losses: Losses,
    pub instant_losses: Losses,
    pub acks_fast: u64,
    pub acks_default: u64,
    pub acks_instant: u64,
    pub acks_degraded: u64,
    pub rejects: u64,
    pub crashes: u64,
    pub lost_unflushed_ops: u64,
    pub rollbacks: u64,
    pub overwritten_default: u64,
    pub overwritten_fast: u64,
    pub max_term: Term,
    pub events: u64,
    pub compactions: u64,
    pub snapshots: u64,
    /// Nodes that came back without files and got new ones.
    pub rebuilds: u64,
    /// Historical chaos counter. A crash left a majority impaired at or
    /// after confirmation. This overlaps the causes in default_losses.
    pub gone_default: u64,
    /// Votes given by a data node while it recovered.
    pub votes_again: u64,
    pub hand_over_requests: u64,
    pub hand_overs: u64,
    pub fast_handed: u64,
    pub successions: u64,
    /// Runs that ended without a Peacekeeper though the vote of a node that
    /// recovers would have been right (`Sim::could_go_on`).
    pub stalls: u64,
    /// At the end: nodes that run, have files and know all they confirmed.
    /// Without a majority of them nobody can lead.
    pub sure: u64,
    /// Nodes cut off in the take-over of a copy.
    pub cuts: u64,
    /// Runs that ended waiting for a person: see `Sim::nobody_has_it`.
    pub waits: u64,
    /// Gaps of a second or more during the faults in which no write was
    /// confirmed at `default` or `instant`: how many, their sum, the longest.
    pub quiet_spans: u64,
    pub quiet_us: u64,
    pub quiet_longest: u64,
}

impl Stats {
    pub fn quiet(&mut self, from: u64, to: u64) {
        let gap = to.saturating_sub(from);
        if gap >= 1_000_000 {
            self.quiet_spans += 1;
            self.quiet_us += gap;
            self.quiet_longest = self.quiet_longest.max(gap);
        }
    }
}

pub struct Checker {
    pub mode: Mode,
    pub violations: Vec<String>,
    pub stats: Stats,
    pub leaders: BTreeMap<Term, NodeId>,
    /// First applied entry seen at each index: (term, checksum).
    applied: BTreeMap<Index, (Term, u64)>,
    /// Acked writes by index.
    pub acked: BTreeMap<Index, Acked>,
}

impl Checker {
    pub fn new(mode: Mode) -> Self {
        Checker {
            mode,
            violations: Vec::new(),
            stats: Stats::default(),
            leaders: BTreeMap::new(),
            applied: BTreeMap::new(),
            acked: BTreeMap::new(),
        }
    }

    pub fn fail(&mut self, now: u64, msg: String) {
        if self.violations.len() < 20 {
            self.violations.push(format!("t={}us: {}", now, msg));
        }
    }

    pub fn strict(&self, level: Durability) -> bool {
        match level {
            Durability::Instant => true,
            Durability::Default => self.mode == Mode::SingleFault,
            Durability::Fast => false,
        }
    }

    pub fn on_leader(&mut self, now: u64, node: NodeId, term: Term) {
        self.stats.max_term = self.stats.max_term.max(term);
        match self.leaders.get(&term) {
            Some(&other) if other != node => {
                self.fail(now, format!("ELECTION SAFETY: nodes {} and {} both lead term {}", other, node, term))
            }
            Some(_) => {}
            None => {
                self.leaders.insert(term, node);
            }
        }
    }

    /// `entry` is the Peacekeeper's log entry at the acked index.
    pub fn on_ack(
        &mut self,
        now: u64,
        req: u64,
        index: Index,
        level: Durability,
        degraded: bool,
        payload: &[u8],
        entry: Option<&Entry>,
    ) {
        match level {
            Durability::Fast => self.stats.acks_fast += 1,
            Durability::Default => self.stats.acks_default += 1,
            Durability::Instant => self.stats.acks_instant += 1,
        }
        if degraded {
            self.stats.acks_degraded += 1;
        }
        let Some(e) = entry else {
            self.fail(now, format!("ACK req {} at index {} but the Peacekeeper has no such entry", req, index));
            return;
        };
        if e.payload.as_deref().map(|p| &p[..]) != Some(payload) || e.checksum != entry_checksum(e.term, e.index, payload) {
            self.fail(now, format!("ACK req {} at index {} points at a different entry", req, index));
            return;
        }
        if let Some(&(t, c)) = self.applied.get(&index) {
            if (t, c) != (e.term, e.checksum) && self.strict(level) {
                self.fail(now, format!("ACK {:?} req {} at index {} after another entry was applied there", level, req, index));
            }
        }
        // Two acks at one index with different entries is only wrong when both
        // promised durability. A cut-off old Peacekeeper may still ack `fast`
        // writes at positions the new one has already confirmed: those fast
        // writes are lost, as their level allows.
        let new_strict = self.strict(level);
        if let Some(prev) = self.acked.get(&index).cloned() {
            if prev.checksum != e.checksum {
                if self.strict(prev.level) && new_strict {
                    self.fail(now, format!("index {} acked twice with different entries ({:?} req {} then {:?} req {})", index, prev.level, prev.req, level, req));
                }
                if self.strict(prev.level) && !new_strict {
                    return; // keep the guaranteed one on record
                }
            }
        }
        self.acked.insert(index, Acked { req, checksum: e.checksum, term: e.term, level });
    }

    pub fn on_apply(&mut self, now: u64, node: NodeId, e: &Entry) {
        let key = (e.term, e.checksum);
        match self.applied.get(&e.index).copied() {
            None => {
                self.applied.insert(e.index, key);
            }
            Some(prev) if prev == key => {}
            Some(prev) => {
                if let Some(a) = self.acked.get(&e.index).cloned() {
                    if a.checksum != e.checksum {
                        if self.strict(a.level) {
                            self.fail(now, format!(
                                "LOST {:?} WRITE: req {} at index {} replaced on node {} (term {} -> {})",
                                a.level, a.req, e.index, node, a.term, e.term));
                        } else if a.level == Durability::Default {
                            self.stats.overwritten_default += 1;
                        } else {
                            self.stats.overwritten_fast += 1;
                        }
                    }
                }
                if self.mode == Mode::SingleFault {
                    self.fail(now, format!(
                        "STATE MACHINE SAFETY: node {} applied {:?} at index {} where {:?} was applied before",
                        node, key, e.index, prev));
                }
                self.applied.insert(e.index, key);
            }
        }
    }

    /// A node installed a snapshot: every entry in it must be what the group applied.
    pub fn on_install(&mut self, now: u64, node: NodeId, state: &[(Term, u64)]) {
        for (i, key) in state.iter().enumerate() {
            let index = i as Index + 1;
            match self.applied.get(&index) {
                // Under chaos an unsafe write may have been applied first and later replaced.
                Some(prev) if prev != key && self.mode == Mode::SingleFault => {
                    self.fail(now, format!("SNAPSHOT on node {} has entry {} {:?}, group applied {:?}", node, index, key, prev));
                    return;
                }
                None => {
                    self.fail(now, format!("SNAPSHOT on node {} has entry {} nobody applied", node, index));
                    return;
                }
                _ => {}
            }
        }
    }

    pub fn on_rollback(&mut self, now: u64, node: NodeId, to: Index) {
        self.stats.rollbacks += 1;
        if self.mode == Mode::SingleFault {
            self.fail(now, format!("ROLLBACK of applied entries on node {} back to {} under single fault", node, to));
        }
    }
}
