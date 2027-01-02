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

/// Beside a reader the first write into each chunk copies it, and takes hold of
/// every record in it, each somewhere else in memory. With 128 of them that was a
/// sixth of what the loop did while reads and small writes came together.
const CHUNK: usize = 32;
/// Chunks in a node. With one flat list of them a write beside a reader
/// copied it all: 3 us in a small memtable, 400 us in a full one (P253).
const NODE: usize = 32;

type Chunk = Vec<Arc<Rec>>;
type Node = Vec<Arc<Chunk>>;

#[derive(Clone, Default)]
pub struct Mem {
    /// No node and no chunk is empty.
    nodes: Arc<Vec<Arc<Node>>>,
    bytes: usize,
    /// In all nodes: to count them is a wait for memory at each node, and a
    /// plan asks for it several times for each range.
    chunks: usize,
    /// Node and chunk of the last insert.
    finger: Option<(usize, usize)>,
}

/// What a record counts for in a memtable's size.
fn rec_bytes(r: &Rec) -> usize {
    r.key.len() + r.val.as_ref().map_or(0, |v| v.len()) + 48
}

/// Merge a run of distinct keys in order with the existing root. All
/// versions in the old root precede this entry in the log, so on a tie
/// the new key goes first. Only pointers to old records are copied.
pub(crate) struct Merge {
    old: std::iter::Peekable<MemIter>,
    nodes: Vec<Arc<Node>>,
    node: Node,
    chunk: Chunk,
    bytes: usize,
}

impl Merge {
    pub fn new(mem: &Mem) -> Self {
        Self {
            old: mem.iter().peekable(),
            nodes: Vec::new(),
            node: Vec::with_capacity(NODE),
            chunk: Vec::with_capacity(CHUNK),
            bytes: 0,
        }
    }

    fn push(&mut self, r: Arc<Rec>) {
        self.bytes += rec_bytes(&r);
        self.chunk.push(r);
        if self.chunk.len() == CHUNK {
            self.node.push(Arc::new(std::mem::replace(&mut self.chunk, Vec::with_capacity(CHUNK))));
            if self.node.len() == NODE {
                self.nodes.push(Arc::new(std::mem::replace(&mut self.node, Vec::with_capacity(NODE))));
            }
        }
    }

    pub fn write(&mut self, r: Rec) {
        while let Some(old) = self.old.next_if(|old| old.key < r.key) {
            self.push(old);
        }
        let last = self.chunk.last().or_else(|| self.node.last()?.last()).or_else(|| self.nodes.last()?.last()?.last());
        assert!(last.is_none_or(|last| last.key < r.key), "unordered change batch");
        self.push(Arc::new(r));
    }

    pub fn finish(mut self) -> Mem {
        while let Some(old) = self.old.next() {
            self.push(old);
        }
        if !self.chunk.is_empty() {
            self.node.push(Arc::new(self.chunk));
        }
        if !self.node.is_empty() {
            self.nodes.push(Arc::new(self.node));
        }
        let chunks = self.nodes.iter().map(|n| n.len()).sum();
        Mem { nodes: Arc::new(self.nodes), bytes: self.bytes, chunks, finger: None }
    }
}

impl Mem {
    /// About how many bytes are in [start, end): by whole chunks, so a few
    /// steps however many there are.
    pub fn about(&self, start: &[u8], end: &[u8]) -> u64 {
        self.about_less(start, end, 0)
    }

    /// `about`, less so many chunks.
    pub(super) fn about_less(&self, start: &[u8], end: &[u8], less: usize) -> u64 {
        let at = |key: &[u8]| {
            let n = self.nodes.partition_point(|n| n[0][0].key.as_slice() < key).saturating_sub(1);
            let c = self.nodes.get(n).map_or(0, |x| x.partition_point(|c| c[0].key.as_slice() < key).saturating_sub(1));
            (n, c)
        };
        let ((n, c), (m, d)) = (at(start), at(end));
        let chunks = self.nodes.iter().take(m).skip(n).map(|x| x.len()).sum::<usize>() + d;
        let chunks = chunks.saturating_sub(c + less);
        let all = self.chunks.max(1);
        (chunks as u128 * self.bytes as u128 / all as u128) as u64
    }

    /// How many records are in [start, end); counted up to about `most`.
    pub fn at_least(&self, start: &[u8], end: &[u8], most: usize) -> usize {
        let first = self.nodes.partition_point(|n| n[0][0].key.as_slice() < start).saturating_sub(1);
        let mut n = 0;
        for c in self.nodes.iter().skip(first).flat_map(|x| x.iter()) {
            if c[0].key.as_slice() >= end || n > most {
                break;
            }
            let from = c.partition_point(|r| r.key.as_slice() < start);
            n += c.partition_point(|r| r.key.as_slice() < end).saturating_sub(from);
        }
        n
    }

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
                    self.chunks += 1;
                    self.finger = Some((0, 0));
                    return;
                };
                (n, node.partition_point(|c| before(&c[0]) != Ordering::Greater).saturating_sub(1))
            }
        };
        let last_node = n + 1 >= nodes.len();
        let node = Arc::make_mut(&mut nodes[n]);
        let last = last_node && c + 1 == node.len();
        let room_after = node.get(c + 1).is_some_and(|x| x.len() < CHUNK);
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
            // The chunk after it is taken first while it has room: keys that
            // come in falling order would each have a chunk of their own.
            Err(i) if i == CHUNK && room_after => {
                Arc::make_mut(&mut node[c + 1]).insert(0, rec);
                self.finger = Some((n, c + 1));
                return;
            }
            Err(i) if i == CHUNK => {
                let new = Arc::new(vec![rec]);
                self.chunks += 1;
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
                    self.chunks += 1;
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
        let (n, c, i) = self.place(key, ver);
        MemIter { nodes: self.nodes.clone(), n, c, i }
    }

    /// Where `seek` starts: node, chunk and record.
    fn place(&self, key: &[u8], ver: Version) -> (usize, usize, usize) {
        let before = |r: &Arc<Rec>| order(&r.key, r.ver, key, ver) == Ordering::Less;
        let n = self.nodes.partition_point(|n| before(&n[0][0])).saturating_sub(1);
        let c = self.nodes.get(n).map_or(0, |n| n.partition_point(|c| before(&c[0])).saturating_sub(1));
        let i = self.nodes.get(n).map_or(0, |n| n[c].partition_point(before));
        (n, c, i)
    }

    /// Show `f` the records from `start` on, in engine order, until it says
    /// false.
    pub fn walk<'a>(&'a self, start: &[u8], mut f: impl FnMut(&'a Rec) -> bool) {
        let (n, mut c, mut i) = self.place(start, Version::MAX);
        for node in self.nodes.iter().skip(n) {
            for chunk in &node[c..] {
                if !chunk[i..].iter().all(|r| f(r)) {
                    return;
                }
                i = 0;
            }
            c = 0;
        }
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
                return mem.get(&end, at).cloned();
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
    pub fn get(&self, key: &[u8], at: Version) -> Option<&Arc<Rec>> {
        let (n, c, i) = self.place(key, at);
        let node = self.nodes.get(n)?;
        // (Past the end of its chunk it is the first of the next one.)
        let next = || node.get(c + 1).or_else(|| self.nodes.get(n + 1)?.first())?.first();
        let r = node[c].get(i).or_else(next).filter(|r| r.key == key)?;
        crate::cpu::bytes(r.val.as_ref().map_or(0, |v| v.len()));
        Some(r)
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
        *self = Mem { nodes: self.nodes.clone(), bytes: 0, chunks: 0, finger: None }.seek(key, ver);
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
                        crate::cpu::bytes(r.val.as_ref().map_or(0, |v| v.len()));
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
            assert_eq!(m.chunks, m.nodes.iter().map(|n| n.len()).sum::<usize>());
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

    /// Keys in falling order after a full chunk fill chunks, too.
    #[test]
    fn falling_keys_share_their_chunks() {
        for gap in [0u64, 100_000] {
            let mut m = Mem::default();
            let up = (0..CHUNK as u64 * 3).chain((0..20_000).rev().map(|i| gap + 1_000_000 + i));
            for k in up {
                m.insert(Rec { key: k.to_be_bytes().to_vec(), ver: 1, val: None });
            }
            let chunks: usize = m.nodes.iter().map(|n| n.len()).sum();
            assert!(chunks <= 3 * 20_000 / CHUNK + 10, "{} chunks", chunks);
            let keys: Vec<_> = m.iter().map(|r| r.key.clone()).collect();
            assert!(keys.windows(2).all(|w| w[0] < w[1]) && keys.len() == 20_000 + CHUNK * 3);
        }
    }
}
