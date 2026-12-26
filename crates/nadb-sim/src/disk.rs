//! Simulated disk for one node.
//!
//! Log writes are kept as an ordered list of operations. A flush makes every
//! operation issued before it durable. On a crash, the durable prefix
//! survives, plus a random number of the later operations *in order*: a real
//! disk may have persisted some of them, and a checksummed log reads up to the
//! first bad record, so what survives is always a prefix. The hard state (term,
//! vote) is written synchronously, as a small fsync'd file would be.

use nadb_core::{Entry, HardState, Index, SmallRng};

#[derive(Clone, Debug)]
enum Op {
    Append(Entry),
    Truncate(Index),
}

#[derive(Default)]
pub struct SimDisk {
    ops: Vec<Op>,
    durable: usize,
    pub hard: HardState,
}

impl SimDisk {
    pub fn append(&mut self, entries: &[Entry]) {
        for e in entries {
            self.ops.push(Op::Append(e.clone()));
        }
    }

    pub fn truncate(&mut self, from: Index) {
        self.ops.push(Op::Truncate(from));
    }

    /// Mark for a flush issued now.
    pub fn flush_mark(&self) -> usize {
        self.ops.len()
    }

    pub fn complete_flush(&mut self, mark: usize) {
        self.durable = self.durable.max(mark.min(self.ops.len()));
    }

    /// Power loss. Returns what a restarting node finds, and rewrites the disk
    /// to exactly that state.
    pub fn crash(&mut self, rng: &mut SmallRng) -> (HardState, Vec<Entry>, usize) {
        let pending = self.ops.len() - self.durable;
        let extra = rng.below(pending as u64 + 1) as usize;
        let survive = self.durable + extra;
        let log = replay(&self.ops[..survive]);
        let lost = self.ops.len() - survive;
        self.ops = log.iter().cloned().map(Op::Append).collect();
        self.durable = self.ops.len();
        (self.hard, log, lost)
    }
}

fn replay(ops: &[Op]) -> Vec<Entry> {
    let mut log: Vec<Entry> = Vec::new();
    for op in ops {
        match op {
            Op::Append(e) => {
                if (e.index as usize) <= log.len() {
                    log.truncate(e.index as usize - 1);
                }
                assert_eq!(e.index as usize, log.len() + 1, "log write with a gap");
                log.push(e.clone());
            }
            Op::Truncate(from) => log.truncate((*from as usize).saturating_sub(1)),
        }
    }
    log
}
