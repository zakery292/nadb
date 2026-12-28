//! The memtable: records in engine order, in small shared chunks.
//!
//! Cloning one is O(1): a reader on another thread holds the chunks as they
//! were, and a write copies only what a reader still holds (the list of nodes
//! once, then each node and chunk it touches). Views used to copy every record, on the
//! caller's loop, for every query: a one-row read went from 1 to 36 ms as the
//! memtable filled, and held up the writers meanwhile.

use crate::table::{order, Rec, Version};
use std::cmp::Ordering;
use std::sync::Arc;

const CHUNK: usize = 128;
/// Chunks in a node. With one flat list of them a write beside a reader
/// copied it all: 3 us in a small memtable, 400 us in a full one (P253).
const NODE: usize = 64;

type Chunk = Vec<Arc<Rec>>;
type Node = Vec<Arc<Chunk>>;

#[derive(Clone, Default)]
pub struct Mem {
    /// No node and no chunk is empty.
    nodes: Arc<Vec<Arc<Node>>>,
    bytes: usize,
    /// Node and chunk of the last insert.
    finger: Option<(usize, usize)>,
}

/// What a record counts for in a memtable's size.
fn rec_bytes(r: &Rec) -> usize {
    r.key.len() + r.val.as_ref().map_or(0, |v| v.len()) + 48
}

impl Mem {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn insert(&mut self, rec: Rec) {
        self.bytes += rec_bytes(&rec);
        let rec = Arc::new(rec);
        let nodes = Arc::make_mut(&mut self.nodes);
        let before = |r: &Arc<Rec>| order(&r.key, r.ver, &rec.key, rec.ver);
        // The chunk of the last insert, while the record still belongs there
        // (from its first record on, below the next chunk's first): the
        // records of a batch come in order, and each would else search the
        // nodes, the node and the chunk again, a cache miss at every step.
        let at = self.finger.filter(|&(n, c)| {
            nodes.get(n).and_then(|node| node.get(c)).is_some_and(|chunk| before(&chunk[0]) != Ordering::Greater)
                && nodes[n].get(c + 1).or_else(|| nodes.get(n + 1).map(|x| &x[0])).is_none_or(|next| before(&next[0]) == Ordering::Greater)
        });
        let (n, c) = match at {
            Some(at) => at,
            None => {
                let n = nodes.partition_point(|n| before(&n[0][0]) != Ordering::Greater).saturating_sub(1);
                let Some(node) = nodes.get(n) else {
                    nodes.push(Arc::new(vec![Arc::new(vec![rec])]));
                    self.finger = Some((0, 0));
                    return;
                };
                (n, node.partition_point(|c| before(&c[0]) != Ordering::Greater).saturating_sub(1))
            }
        };
        let last_node = n + 1 >= nodes.len();
        let node = Arc::make_mut(&mut nodes[n]);
        let last = last_node && c + 1 == node.len();
        let chunk = Arc::make_mut(&mut node[c]);
        // (After its last record: no search.)
        let found = if before(chunk.last().unwrap()) == Ordering::Less { Err(chunk.len()) } else { chunk.binary_search_by(before) };
        let mut to = c;
        match found {
            Ok(i) => {
                self.bytes -= rec_bytes(&chunk[i]);
                chunk[i] = rec;
                self.finger = Some((n, c));
                return;
            }
            // Keys arriving in order fill their chunks instead of halving
            // them (a new chunk after a full one; also between two, as the
            // rows of one table among others do), and nodes likewise.
            Err(i) if i == CHUNK => {
                let new = Arc::new(vec![rec]);
                if node.len() == NODE && last {
                    nodes.push(Arc::new(vec![new]));
                    self.finger = Some((n + 1, 0));
                    return;
                }
                node.insert(c + 1, new);
                to = c + 1;
            }
            Err(i) => {
                chunk.insert(i, rec);
                if chunk.len() > CHUNK {
                    let upper = chunk.split_off(CHUNK / 2);
                    node.insert(c + 1, Arc::new(upper));
                    if i >= CHUNK / 2 {
                        to = c + 1;
                    }
                }
            }
        }
        if node.len() > NODE {
            let upper = node.split_off(NODE / 2);
            nodes.insert(n + 1, Arc::new(upper));
            self.finger = Some(if to >= NODE / 2 { (n + 1, to - NODE / 2) } else { (n, to) });
        } else {
            self.finger = Some((n, to));
        }
    }

    /// Records from the first at or after (key, version), in engine order.
    pub fn seek(&self, key: &[u8], ver: Version) -> MemIter {
        let before = |r: &Arc<Rec>| order(&r.key, r.ver, key, ver) == Ordering::Less;
        let n = self.nodes.partition_point(|n| before(&n[0][0])).saturating_sub(1);
        let c = self.nodes.get(n).map_or(0, |n| n.partition_point(|c| before(&c[0])).saturating_sub(1));
        let i = self.nodes.get(n).map_or(0, |n| n[c].partition_point(before));
        MemIter { nodes: self.nodes.clone(), n, c, i }
    }

    /// Of each key below `end` its newest record at or below `at`, last key
    /// first.
    pub fn back_visible(&self, end: &[u8], at: Version) -> impl Iterator<Item = Arc<Rec>> {
        let mem = self.clone();
        let mut end = end.to_vec();
        // (`before`: a record of the last key below `end`, the oldest one.)
        std::iter::from_fn(move || loop {
            let last = mem.back(&end).next()?;
            end.clone_from(&last.key);
            if last.ver <= at {
                return mem.get(&end, at);
            }
        })
    }

    /// Records of keys below `end`, last first (key and version reversed).
    fn back(&self, end: &[u8]) -> impl Iterator<Item = Arc<Rec>> {
        let nodes = self.nodes.clone();
        let below = |r: &Arc<Rec>| r.key.as_slice() < end;
        // Past the last of them: node and chunk counted from one.
        let mut n = nodes.partition_point(|n| below(&n[0][0]));
        let mut c = n.checked_sub(1).map_or(0, |n| nodes[n].partition_point(|c| below(&c[0])));
        let mut i = c.checked_sub(1).map_or(0, |c| nodes[n - 1][c].partition_point(below));
        std::iter::from_fn(move || {
            while i == 0 {
                if c > 1 {
                    c -= 1;
                } else {
                    n = n.checked_sub(1).filter(|&n| n > 0)?;
                    c = nodes[n - 1].len();
                }
                i = nodes[n - 1][c - 1].len();
            }
            i -= 1;
            Some(nodes[n - 1][c - 1][i].clone())
        })
    }

    pub fn iter(&self) -> MemIter {
        MemIter { nodes: self.nodes.clone(), n: 0, c: 0, i: 0 }
    }

    /// The newest record of `key` at or below version `at`.
    pub fn get(&self, key: &[u8], at: Version) -> Option<Arc<Rec>> {
        self.seek(key, at).next().filter(|r| r.key == key)
    }
}

pub struct MemIter {
    nodes: Arc<Vec<Arc<Node>>>,
    n: usize,
    c: usize,
    i: usize,
}

impl crate::table::Versions for MemIter {
    fn goto(&mut self, key: &[u8], ver: Version) {
        *self = Mem { nodes: self.nodes.clone(), bytes: 0, finger: None }.seek(key, ver);
    }
}

impl Iterator for MemIter {
    type Item = Arc<Rec>;
    fn next(&mut self) -> Option<Arc<Rec>> {
        loop {
            let node = self.nodes.get(self.n)?;
            match node.get(self.c) {
                Some(chunk) => {
                    if let Some(r) = chunk.get(self.i) {
                        self.i += 1;
                        return Some(r.clone());
                    }
                    self.c += 1;
                }
                None => (self.n, self.c) = (self.n + 1, 0),
            }
            self.i = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Reverse;
    use std::collections::BTreeMap;

    /// What a write costs while a reader holds the memtable, by its size.
    #[test]
    #[ignore]
    fn cost_of_a_write_beside_a_reader() {
        for hot in [true, false] {
            let mut m = Mem::default();
            let mut n = 0u64;
            for size in [10_000u64, 100_000, 400_000] {
                let rec = |n: u64| Rec { key: if hot { format!("k{}", n % 8) } else { format!("k{:09}", n) }.into_bytes(), ver: n, val: Some(vec![0; 40]) };
                while n < size {
                    n += 1;
                    m.insert(rec(n));
                }
                let t = std::time::Instant::now();
                for _ in 0..2000 {
                    let held = m.clone();
                    n += 1;
                    m.insert(rec(n));
                    drop(held);
                }
                println!("hot {} size {}: {:.1} us a write", hot, size, t.elapsed().as_secs_f64() * 1e6 / 2000.0);
            }
        }
    }

    /// Against a BTreeMap, with clones taken along the way that must not move.
    #[test]
    fn matches_a_btreemap_and_clones_stay_frozen() {
        type Model = BTreeMap<(Vec<u8>, Reverse<u64>), Option<Vec<u8>>>;
        let same = |m: &Mem, model: &Model| {
            assert!(m.nodes.iter().all(|n| !n.is_empty() && n.len() <= NODE && n.iter().all(|c| !c.is_empty() && c.len() <= CHUNK)));
            assert_eq!(m.bytes(), m.iter().map(|r| rec_bytes(&r)).sum::<usize>());
            let got: Vec<_> = m.iter().map(|r| ((r.key.clone(), Reverse(r.ver)), r.val.clone())).collect();
            assert_eq!(got, model.clone().into_iter().collect::<Vec<_>>());
        };
        // (Last: tables written in turn, in batches, each in order.)
        for (in_order, streams) in [(false, false), (true, false), (true, true)] {
            let (mut m, mut model, mut kept) = (Mem::default(), Model::new(), Vec::new());
            let mut x = 7u64;
            for n in 0..20_000u64 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let key = if streams { format!("k{}{:05}", (n / 40) % 5, n) } else { format!("k{:05}", if in_order { n } else { (x >> 33) % if n % 3 == 0 { 7000 } else { 9 } }) }.into_bytes();
                let ver = n / 3 + 1; // the same (key, version) comes up again
                let val = (x >> 40 & 7 != 0).then(|| vec![n as u8; (x >> 50) as usize % 20]);
                m.insert(Rec { key: key.clone(), ver, val: val.clone() });
                model.insert((key, Reverse(ver)), val);
                if n % 1500 == 0 {
                    kept.push((m.clone(), model.clone()));
                }
                let (k, at) = (format!("k{:05}", (x >> 20) % 7200).into_bytes(), (x >> 45) % (ver + 2));
                let want = model.range((k.clone(), Reverse(at))..).next().map(|((k, v), _)| (k.clone(), v.0));
                assert_eq!(m.seek(&k, at).next().map(|r| (r.key.clone(), r.ver)), want);
                assert_eq!(m.get(&k, at).map(|r| r.ver), want.filter(|w| w.0 == k).map(|w| w.1));
                if n % 97 == 0 {
                    // What a reader at `at` sees, both ways, however many versions.
                    let mut seen: Vec<(Vec<u8>, u64)> = Vec::new();
                    model.keys().filter(|(_, v)| v.0 <= at).for_each(|(k, v)| if seen.last().is_none_or(|l| l.0 != *k) { seen.push((k.clone(), v.0)) });
                    let got: Vec<_> = crate::table::Visible::new(m.seek(&k, u64::MAX), at).map(|r| (r.key.clone(), r.ver)).collect();
                    assert_eq!(got, seen.iter().filter(|s| s.0 >= k).cloned().collect::<Vec<_>>());
                    let got: Vec<_> = m.back_visible(&k, at).map(|r| (r.key.clone(), r.ver)).collect();
                    assert_eq!(got, seen.iter().rev().filter(|s| s.0 < k).cloned().collect::<Vec<_>>());
                    let got: Vec<_> = m.back(&k).map(|r| (r.key.clone(), Reverse(r.ver))).collect();
                    assert_eq!(got, model.range(..(k.clone(), Reverse(u64::MAX))).rev().map(|(k, _)| k.clone()).collect::<Vec<_>>());
                }
            }
            same(&m, &model);
            for (m, model) in &kept {
                same(m, model);
            }
        }
    }
}

#[cfg(test)]
mod bench_apply {
    use super::*;
    use std::time::Instant;

    /// (Measuring only: cargo test --release -p nadb-store bench_streams -- --ignored --nocapture)
    #[test]
    #[ignore]
    fn bench_streams() {
        let t = Instant::now();
        let mut keep = Vec::with_capacity(1000);
        for i in 0..1_600_000u64 {
            let mut key = vec![0, 0, 1, 3, 0, 0];
            key.extend_from_slice(&i.to_be_bytes());
            keep.push(Arc::new(Rec { key, ver: i, val: Some(vec![7u8; 24]) }));
            if keep.len() == 1000 { keep.clear(); }
        }
        eprintln!("BENCH allocations alone: {:.0} ns a row", t.elapsed().as_nanos() as f64 / 1_600_000.0);
        for (streams, label) in [(1usize, "1 table"), (16, "16 tables"), (64, "64 tables")] {
            let mut m = Mem::default();
            let per = 1_600_000 / streams;
            let t = Instant::now();
            let mut ver = 0u64;
            let mut next = vec![0u64; streams];
            // Batches of 1000 rows, round robin over the tables.
            while next.iter().any(|&n| (n as usize) < per) {
                for s in 0..streams {
                    if next[s] as usize >= per {
                        continue;
                    }
                    ver += 1;
                    for _ in 0..1000.min(per - next[s] as usize) {
                        let mut key = vec![0, 0, 1, s as u8, 0, 0];
                        key.extend_from_slice(&next[s].to_be_bytes());
                        m.insert(Rec { key, ver, val: Some(vec![7u8; 24]) });
                        next[s] += 1;
                    }
                }
            }
            let chunks: usize = m.nodes.iter().map(|n| n.len()).sum();
            eprintln!("BENCH {label}: {:.0} ns a row, {} nodes, {} chunks ({:.0} rows a chunk)", t.elapsed().as_nanos() as f64 / 1_600_000.0, m.nodes.len(), chunks, 1_600_000.0 / chunks as f64);
        }
    }
}
