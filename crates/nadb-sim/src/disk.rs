//! Simulated disk for one node.
//!
//! Log writes are kept as an ordered list of operations. A flush makes every
//! operation issued before it durable. On a crash, the durable prefix
//! survives, plus a random number of the later operations *in order*: a real
//! disk may have persisted some of them, and a checksummed log reads up to the
//! first bad record, so what survives is always a prefix. The hard state (term,
//! vote) is written synchronously, as a small fsync'd file would be.
//!
//! Log compaction and snapshots: the log has a base (index, term) plus the
//! state machine as of that index. Moving the base rewrites the log to
//! exactly the entries after it, durably and at once (the real server
//! rewrites its WAL the same way). Flush marks carry the rewrite epoch, so a
//! flush issued before a rewrite never makes later writes durable.

use nadb_core::{Entry, HardState, Index, SmallRng, Term};

#[derive(Clone, Debug)]
enum Op {
    Append(Entry),
    Truncate(Index),
}

/// What survives on disk for a restart.
pub struct Recovered {
    pub hard: HardState,
    pub base: (Index, Term),
    /// The state machine as of the base: (term, checksum) of entries 1..=base.
    pub state: Vec<(Term, u64)>,
    pub log: Vec<Entry>,
    pub lost: usize,
}

#[derive(Default)]
pub struct SimDisk {
    ops: Vec<Op>,
    durable: usize,
    epoch: usize,
    pub hard: HardState,
    /// The longest promise made (Output::SavePromise), durable at once.
    pub promise: u64,
    base: (Index, Term),
    state: Vec<(Term, u64)>,
}

const EPOCH_SHIFT: u32 = 40;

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
        (self.epoch << EPOCH_SHIFT) | self.ops.len()
    }

    pub fn complete_flush(&mut self, mark: usize) {
        if mark >> EPOCH_SHIFT != self.epoch {
            return; // issued before a rewrite: the rewrite already made it durable
        }
        let len = mark & ((1 << EPOCH_SHIFT) - 1);
        self.durable = self.durable.max(len.min(self.ops.len()));
    }

    /// Move the log base: `tail` is every entry after `base` (the core's log
    /// now), `state` the state machine as of `base` (empty on a witness). Durable at once.
    pub fn set_base(&mut self, base: (Index, Term), state: Vec<(Term, u64)>, tail: Vec<Entry>) {
        // A data node's state covers the base; a witness keeps none.
        assert!(state.is_empty() || state.len() == base.0 as usize, "state must cover the base");
        for (i, e) in tail.iter().enumerate() {
            assert_eq!(e.index, base.0 + 1 + i as Index, "tail must follow the base");
        }
        self.base = base;
        self.state = state;
        self.ops = tail.into_iter().map(Op::Append).collect();
        self.durable = self.ops.len();
        self.epoch += 1;
    }

    /// The log is emptied for a copy of the state, whose base is not written
    /// yet. Durable at once.
    pub fn empty(&mut self) {
        self.ops.clear();
        self.durable = 0;
        self.epoch += 1;
    }

    /// Is this entry there for good, whatever happens but the loss of the disk?
    pub fn keeps(&self, index: Index, checksum: u64) -> bool {
        if index <= self.base.0 {
            return self.state.get(index as usize - 1).is_some_and(|s| s.1 == checksum);
        }
        replay(self.base.0, &self.ops[..self.durable]).get((index - self.base.0) as usize - 1).is_some_and(|e| e.checksum == checksum)
    }

    /// The last entry of the log as written.
    pub fn last(&self) -> Index {
        match self.ops.last() {
            Some(Op::Append(e)) => e.index,
            Some(Op::Truncate(from)) => from - 1,
            None => self.base.0,
        }
    }

    /// Power loss. Returns what a restarting node finds, and rewrites the disk
    /// to exactly that state.
    pub fn crash(&mut self, rng: &mut SmallRng) -> Recovered {
        let pending = self.ops.len() - self.durable;
        let extra = rng.below(pending as u64 + 1) as usize;
        let survive = self.durable + extra;
        let log = replay(self.base.0, &self.ops[..survive]);
        let lost = self.ops.len() - survive;
        self.ops = log.iter().cloned().map(Op::Append).collect();
        self.durable = self.ops.len();
        self.epoch += 1;
        Recovered { hard: self.hard, base: self.base, state: self.state.clone(), log, lost }
    }
}

/// Entries after `base`, from the surviving operations.
fn replay(base: Index, ops: &[Op]) -> Vec<Entry> {
    let mut log: Vec<Entry> = Vec::new();
    for op in ops {
        match op {
            Op::Append(e) => {
                assert!(e.index > base, "log write at {} at or below the base {}", e.index, base);
                let pos = (e.index - base) as usize; // 1-based position after the base
                if pos <= log.len() {
                    log.truncate(pos - 1);
                }
                assert_eq!(pos, log.len() + 1, "log write with a gap");
                log.push(e.clone());
            }
            Op::Truncate(from) => {
                assert!(*from > base, "truncate at {} at or below the base {}", from, base);
                log.truncate((*from - base) as usize - 1);
            }
        }
    }
    log
}
