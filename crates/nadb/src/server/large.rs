//! Apply at most one large SQL entry on a data node. The log retains
//! later entries until the durable checkpoint passes them. The worker
//! never reads a live store or responds to a client.

use super::{die, needed, Batch, Entry, Index, Message, Node, NodeKind, Output, RejectReason, Store, SMALL_STACK};
use nadb_store::{Prepared, Stage};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

pub(super) fn behind(node: &Node, store: &Store) -> bool {
    node.kind() == NodeKind::Data && store.applied() < node.applied_index()
}

pub(super) fn large(entry: &Entry) -> bool {
    entry.payload.as_deref().is_some_and(|p| {
        p.first() == Some(&Batch::TAG) && (p.len() >= nadb_core::LARGE_PAYLOAD
            || p.get(1..5).is_some_and(|n| u32::from_le_bytes(n.try_into().unwrap()) > 10_000))
    })
}

// Admit up to one peer frame worth of payload and at most 4096 entries
// while publication is stalled. Keep the same budget until caught up,
// even across consecutive large entries. A new leader can still repair a
// divergent prefix. An empty Append conveys only the sender's actual
// prev_index, commit, durable position and timestamp. The core verifies
// that prefix as usual and a dropped suffix is retransmitted.
#[derive(Default)]
pub(super) struct Window {
    bytes: usize,
    entries: usize,
}

impl Window {
    pub(super) fn limit(&mut self, applied: Index, msg: &mut Message) {
        let Message::Append { entries, .. } = msg else { return };
        let keep = entries.iter().take_while(|e| {
            if e.index <= applied {
                return true;
            }
            let len = e.payload.as_ref().map_or(0, |p| p.len());
            if self.entries >= 4096 || self.bytes + len > crate::codec::MAX_PEER_FRAME {
                return false;
            }
            self.bytes += len;
            self.entries += 1;
            true
        }).count();
        entries.truncate(keep);
    }
}

// An Ack is still decided entirely by the core. Hold a non-fast reply
// if that decision precedes publication on this leader. On step-down the
// result is indeterminate, just like a pending request in the core.
#[derive(Default)]
pub(super) struct Confirmations(VecDeque<(Index, Output)>);

impl Confirmations {
    pub(super) fn hold(&mut self, index: Index, ack: Output) {
        self.0.push_back((index, ack));
    }

    pub(super) fn release(&mut self, applied: Index, leader: bool, outs: &mut Vec<Output>) {
        if !self.0.front().is_some_and(|(at, _)| *at <= applied || !leader) {
            return;
        }
        let mut ready = Vec::new();
        while self.0.front().is_some_and(|(at, _)| *at <= applied || !leader) {
            let (_, out) = self.0.pop_front().unwrap();
            ready.push(match out {
                Output::Ack { req, .. } if !leader => Output::Reject { req, reason: RejectReason::Indeterminate },
                out => out,
            });
        }
        ready.append(outs);
        *outs = ready;
    }
}

struct Work {
    entry: Entry,
    root: Stage,
    batch: Option<Batch>,
}

struct Ready {
    entry: Entry,
    root: Prepared,
    notes: Batch,
}

impl Work {
    fn build(self) -> Result<Ready, String> {
        let Self { entry, root, batch } = self;
        let mut notes = Batch::default();
        let root = root.build(|write| {
            let mut change = |k: Vec<u8>, v: Option<Vec<u8>>| {
                // Only the catalog keys and the presence of factor records
                // are needed for invalidation and auditing. No row values.
                if k.starts_with(&[0; 6]) || k.starts_with(crate::factor::PREFIX) {
                    notes.changes.insert(k.clone(), v.as_ref().map(|_| Vec::new()));
                }
                write(k, v);
            };
            if let Some(b) = batch {
                for (k, v) in b.changes {
                    change(k, v);
                }
                Ok(())
            } else {
                Batch::decode_into(entry.payload.as_ref().unwrap(), change)
            }
        })?;
        Ok(Ready { entry, root, notes })
    }
}

impl Ready {
    fn publish(self, store: &mut Store) -> Option<(Entry, Batch)> {
        store.publish(self.root).then_some((self.entry, self.notes))
    }
}

pub(super) struct Worker {
    jobs: SyncSender<Work>,
    results: Receiver<Ready>,
    busy: bool,
}

impl Worker {
    pub(super) fn new() -> Self {
        let (jobs, rx) = mpsc::sync_channel::<Work>(1);
        let (tx, results) = mpsc::sync_channel(1);
        needed("apply".into(), 4 * SMALL_STACK, move || {
            crate::prio::background();
            // Choose once. The normal loop has no test flag or file to check.
            match std::env::var_os("NADB_TEST_PAUSE_LARGE") {
                None => Self::run(rx, tx, |_| {}),
                Some(path) => {
                    let path = std::path::PathBuf::from(path);
                    Self::run(rx, tx, |index| {
                        // scripts/large-entry-test.js arms only the victim.
                        // The log can flush and the event loop can still serve
                        // STATUS and snapshots while the root is private.
                        if path.is_file() {
                            eprintln!("nadb: test holding large entry {index} before publication");
                            while path.is_file() {
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                        }
                    });
                }
            }
        });
        Self { jobs, results, busy: false }
    }

    fn run(rx: Receiver<Work>, tx: SyncSender<Ready>, before_send: impl Fn(Index)) {
        while let Ok(work) = rx.recv() {
            let index = work.entry.index;
            let ready = work.build().unwrap_or_else(|e| die(&format!("log entry {index}: {e}")));
            before_send(index);
            if tx.send(ready).is_err() {
                break;
            }
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.busy
    }

    pub(super) fn start(&mut self, store: &mut Store, entry: Entry, batch: Option<Batch>) {
        assert!(!self.busy);
        self.busy = true;
        let root = store.stage(entry.index);
        if self.jobs.try_send(Work { entry, root, batch }).is_err() {
            die("cannot hand an entry to the apply thread");
        }
    }

    pub(super) fn finish(&mut self, store: &mut Store) -> Option<(Entry, Batch)> {
        if !self.busy {
            return None;
        }
        match self.results.try_recv() {
            Ok(ready) => {
                self.busy = false;
                ready.publish(store)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => die("apply thread stopped"),
        }
    }
}

#[cfg(test)]
mod tests;
