use super::*;
use crate::overlay::{Overlay, ReadRanges, Recent};
use nadb_core::{Durability, NodeId, LARGE_PAYLOAD};
use nadb_sim::{checker::Mode, Engine, Sim, SimConfig};
use nadb_store::Options;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

fn dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nadb-publication-{name}-{}", std::process::id()))
}

fn batch(n: u32) -> Batch {
    let mut batch = Batch::default();
    for i in 0..n {
        batch.put(i.to_be_bytes().to_vec(), vec![1]);
    }
    batch
}

#[test]
fn only_large_sql_uses_a_worker() {
    assert!(!large(&Entry::new(1, 1, batch(10_000).encode())));
    assert!(large(&Entry::new(1, 1, batch(10_001).encode())));
    assert!(!large(&Entry::new(1, 1, vec![1; LARGE_PAYLOAD])));
    let mut b = Batch::default();
    b.put(vec![1], vec![2; LARGE_PAYLOAD]);
    assert!(large(&Entry::new(1, 1, b.encode())));
}

#[test]
fn publication_preserves_catalog_effects_and_forces_a_concurrent_search_to_retry() {
    let path = dir("catalog");
    let mut store = Store::open(&path, Options::default()).unwrap();
    let mut recent = Recent::default();
    let mut overlay = Overlay::default();
    let key = nadb_sql::catalog::catalog_table_key("db.t");
    let mut changes = batch(10_001);
    changes.put(key.clone(), vec![8]);
    changes.del(crate::factor::PREFIX.to_vec());
    let entry = Entry::new(2, 1, changes.encode());
    let moved = changes.moved_tables();
    assert_eq!(moved, ["db.t"]);
    overlay.push(1, 2, 1, changes);
    overlay.since(0).for_each(|(i, keys)| recent.note(i, keys));
    let old = store.view(0).unwrap();
    let ready = Work { entry, root: store.stage(1), batch: overlay.take(1, 2) }.build().unwrap();
    assert!(!overlay.open());
    assert!(overlay.touches_catalog());
    assert!(store.view(1).is_err());
    assert!(old.get(&key).is_none());
    let (entry, notes) = ready.publish(&mut store).unwrap();
    assert!(notes.touches_catalog());
    assert_eq!(notes.moved_tables(), moved);
    assert_eq!(notes.changes.get(crate::factor::PREFIX), Some(&None));
    assert_eq!(notes.changes.len(), 2);
    assert_eq!(store.applied(), entry.index);
    assert_eq!(store.view(1).unwrap().get(&key), Some(vec![8]));
    assert!(old.get(&key).is_none());
    overlay.applied(entry.index);
    assert!(overlay.open());
    assert!(!overlay.touches_catalog());
    let mut reads = ReadRanges::default();
    reads.rows.note(&[0], &[1]);
    assert!(recent.changed(0, &reads, &Batch::default()));
    assert!(!recent.changed(1, &reads, &Batch::default()));
    drop(store);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn the_ack_waits_for_publication_and_cannot_survive_step_down() {
    for level in [Durability::Default, Durability::Instant] {
        for leader in [true, false] {
            let mut held = Confirmations::default();
            let mut out = Vec::new();
            held.hold(8, Output::Ack { req: 9, index: 8, level, degraded: false });
            held.release(7, true, &mut out);
            assert!(out.is_empty());
            held.release(8, leader, &mut out);
            assert_eq!(out.len(), 1);
            if leader {
                assert!(matches!(out[0], Output::Ack { req: 9, level: l, .. } if l == level));
            } else {
                assert!(matches!(out[0], Output::Reject { req: 9, reason: RejectReason::Indeterminate }));
            }
        }
    }
}

#[test]
fn lag_accepts_only_a_bounded_prefix_and_preserves_heartbeats() {
    let append = |entries| Message::Append {
        term: 2, prev_index: 1, prev_term: 2, entries, commit: 1, leader_last: 3, durable: 1, sent: Some(99),
    };
    let mut window = Window::default();
    let large = Entry::new(2, 2, vec![1; LARGE_PAYLOAD]);
    for _ in 0..63 {
        window.limit(1, &mut append(vec![large.clone()]));
    }
    let last = Entry::new(2, 3, vec![1]);
    let mut msg = append(vec![large.clone(), last.clone()]);
    window.limit(1, &mut msg);
    assert_eq!(msg, append(vec![large]));
    assert_eq!(window.bytes, 64 << 20);
    for _ in 0..100 {
        let mut msg = append(vec![last.clone()]);
        window.limit(1, &mut msg);
        assert_eq!(msg, append(vec![]));
    }
    // An entry that does not fit must also stop a smaller one behind it.
    window.bytes -= 1;
    let mut msg = append(vec![Entry::new(2, 2, vec![0; 2]), last]);
    window.limit(1, &mut msg);
    assert_eq!(msg, append(vec![]));
    let mut window = Window::default();
    let mut msg = append(vec![Entry::new(2, 2, Vec::new()); 5000]);
    window.limit(1, &mut msg);
    assert_eq!(window.entries, 4096);
}

// Run the production decoder, merge and publication under the simulator's
// virtual clock. The checker owns the checkpoint contents. This adapter
// starts a fresh active memtable at each simulated checkpoint, then checks
// each new entry against the old and new views.
struct Engines {
    path: PathBuf,
    seq: u64,
    copies: u64,
    nodes: Vec<(Store, Option<Ready>)>,
    published: Rc<Cell<usize>>,
}

impl Engines {
    fn new(path: PathBuf, published: Rc<Cell<usize>>) -> Self {
        let mut e = Self { path, seq: 0, copies: 0, nodes: Vec::new(), published };
        for _ in 0..3 {
            let store = e.empty(0);
            e.nodes.push((store, None));
        }
        e
    }

    fn empty(&mut self, at: Index) -> Store {
        self.copies += 1;
        let mut store = Store::open(&self.path.join(self.copies.to_string()), Options::default()).unwrap();
        store.set_applied(at);
        store
    }
}

impl Engine for Engines {
    fn encode(&mut self, value: Vec<u8>) -> Vec<u8> {
        self.seq += 1;
        let mut b = Batch::default();
        let len = if self.seq % 251 == 0 { LARGE_PAYLOAD } else { 1 };
        b.put(value, vec![7; len]);
        b.encode()
    }

    fn start(&mut self, id: NodeId, entry: &Entry) {
        if large(entry) {
            let (store, waiting) = &mut self.nodes[id as usize];
            if entry.index <= store.applied() {
                return;
            }
            assert!(waiting.is_none());
            let root = store.stage(entry.index);
            *waiting = Some(Work { entry: entry.clone(), root, batch: None }.build().unwrap());
            assert!(store.view(entry.index).is_err());
        }
    }

    fn apply(&mut self, id: NodeId, entry: &Entry) {
        if large(entry) && self.nodes[id as usize].1.is_none() {
            self.start(id, entry);
        }
        let (store, waiting) = &mut self.nodes[id as usize];
        assert_eq!(entry.index, store.applied() + 1);
        if let Some(ready) = waiting.take() {
            assert_eq!(&ready.entry, entry);
            let old = store.view(store.applied()).unwrap();
            let batch = Batch::decode(entry.payload.as_ref().unwrap()).unwrap();
            assert!(ready.publish(store).is_some());
            for (key, value) in batch.changes {
                assert!(old.get(&key).is_none());
                assert_eq!(store.view(entry.index).unwrap().get(&key), value);
            }
            self.published.set(self.published.get() + 1);
        } else {
            if let Some(payload) = entry.payload.as_ref().filter(|p| !p.is_empty()) {
                store.write_batch(entry.index, Batch::decode(payload).unwrap().changes);
            }
            store.set_applied(entry.index);
        }
        assert_eq!(store.applied(), entry.index);
    }

    fn replace(&mut self, id: NodeId, at: Index) {
        let mut fresh = self.empty(at);
        if let Some(stale) = self.nodes[id as usize].1.take() {
            assert!(stale.publish(&mut fresh).is_none());
        }
        self.nodes[id as usize].0 = fresh;
    }

    fn ack(&mut self, id: NodeId, at: Index, level: Durability) {
        if level != Durability::Fast {
            assert!(self.nodes[id as usize].0.applied() >= at);
        }
    }
}

#[test]
fn simulator_runs_the_private_merge_on_real_log_payloads() {
    let published = Rc::new(Cell::new(0));
    for seed in 1..=8 {
        let path = dir(&format!("sim-{seed}"));
        let mut cfg = SimConfig::new(seed, Mode::SingleFault, vec![NodeKind::Data; 3]);
        cfg.copies = seed % 2 == 0;
        cfg.cut = (seed % 4 == 0).then_some(true);
        let engine = Engines::new(path.clone(), published.clone());
        let report = Sim::new(cfg).with_engine(engine).run();
        assert!(report.ok(), "seed {seed} {:?}", report.violations);
        std::fs::remove_dir_all(path).unwrap();
    }
    assert!(published.get() > 0);
}
