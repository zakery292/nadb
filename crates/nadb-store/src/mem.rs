//! The memtable: records in engine order, in small shared chunks.
//!
//! Cloning one is O(1): a reader on another thread holds the chunks as they
//! were, and a write copies only what a reader still holds (the chunk list
//! once, then each chunk it touches). Views used to copy every record, on the
//! caller's loop, for every query: a one-row read went from 1 to 36 ms as the
//! memtable filled, and held up the writers meanwhile.

use crate::table::{order, Rec, Version};
use std::cmp::Ordering;
use std::sync::Arc;

const CHUNK: usize = 128;

#[derive(Clone, Default)]
pub struct Mem {
    /// No chunk is empty.
    chunks: Arc<Vec<Arc<Vec<Arc<Rec>>>>>,
    bytes: usize,
}

/// What a record counts for in a memtable's size.
fn rec_bytes(r: &Rec) -> usize {
    r.key.len() + r.val.as_ref().map_or(0, |v| v.len()) + 48
}

impl Mem {
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn insert(&mut self, rec: Rec) {
        self.bytes += rec_bytes(&rec);
        let rec = Arc::new(rec);
        let chunks = Arc::make_mut(&mut self.chunks);
        let before = |r: &Arc<Rec>| order(&r.key, r.ver, &rec.key, rec.ver);
        let c = chunks.partition_point(|c| before(&c[0]) != Ordering::Greater).saturating_sub(1);
        let last = c + 1 >= chunks.len();
        let Some(chunk) = chunks.get_mut(c) else {
            chunks.push(Arc::new(vec![rec]));
            return;
        };
        let chunk = Arc::make_mut(chunk);
        match chunk.binary_search_by(before) {
            Ok(i) => {
                self.bytes -= rec_bytes(&chunk[i]);
                chunk[i] = rec;
            }
            // Keys arriving in order fill their chunks instead of halving them.
            Err(i) if i == CHUNK && last => chunks.push(Arc::new(vec![rec])),
            Err(i) => {
                chunk.insert(i, rec);
                if chunk.len() > CHUNK {
                    let upper = chunk.split_off(CHUNK / 2);
                    chunks.insert(c + 1, Arc::new(upper));
                }
            }
        }
    }

    /// Records from the first at or after (key, version), in engine order.
    pub fn seek(&self, key: &[u8], ver: Version) -> MemIter {
        let before = |r: &Arc<Rec>| order(&r.key, r.ver, key, ver) == Ordering::Less;
        let c = self.chunks.partition_point(|c| before(&c[0])).saturating_sub(1);
        let i = self.chunks.get(c).map_or(0, |c| c.partition_point(before));
        MemIter { chunks: self.chunks.clone(), c, i }
    }

    /// Records of keys below `end`, last first (key and version reversed).
    pub fn back(&self, end: &[u8]) -> impl Iterator<Item = Arc<Rec>> {
        let chunks = self.chunks.clone();
        let mut c = chunks.partition_point(|c| c[0].key.as_slice() < end);
        let mut i = c.checked_sub(1).map_or(0, |c| chunks[c].partition_point(|r| r.key.as_slice() < end));
        std::iter::from_fn(move || {
            while i == 0 {
                c = c.checked_sub(1).filter(|&c| c > 0)?;
                i = chunks[c - 1].len();
            }
            i -= 1;
            Some(chunks[c - 1][i].clone())
        })
    }

    pub fn iter(&self) -> MemIter {
        MemIter { chunks: self.chunks.clone(), c: 0, i: 0 }
    }

    /// The newest record of `key` at or below version `at`.
    pub fn get(&self, key: &[u8], at: Version) -> Option<Arc<Rec>> {
        self.seek(key, at).next().filter(|r| r.key == key)
    }
}

pub struct MemIter {
    chunks: Arc<Vec<Arc<Vec<Arc<Rec>>>>>,
    c: usize,
    i: usize,
}

impl Iterator for MemIter {
    type Item = Arc<Rec>;
    fn next(&mut self) -> Option<Arc<Rec>> {
        loop {
            let chunk = self.chunks.get(self.c)?;
            if let Some(r) = chunk.get(self.i) {
                self.i += 1;
                return Some(r.clone());
            }
            self.c += 1;
            self.i = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Reverse;
    use std::collections::BTreeMap;

    /// Against a BTreeMap, with clones taken along the way that must not move.
    #[test]
    fn matches_a_btreemap_and_clones_stay_frozen() {
        type Model = BTreeMap<(Vec<u8>, Reverse<u64>), Option<Vec<u8>>>;
        let same = |m: &Mem, model: &Model| {
            assert!(m.chunks.iter().all(|c| !c.is_empty() && c.len() <= CHUNK));
            assert_eq!(m.bytes(), m.iter().map(|r| rec_bytes(&r)).sum::<usize>());
            let got: Vec<_> = m.iter().map(|r| ((r.key.clone(), Reverse(r.ver)), r.val.clone())).collect();
            assert_eq!(got, model.clone().into_iter().collect::<Vec<_>>());
        };
        for in_order in [false, true] {
            let (mut m, mut model, mut kept) = (Mem::default(), Model::new(), Vec::new());
            let mut x = 7u64;
            for n in 0..6000u64 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let key = format!("k{:05}", if in_order { n } else { (x >> 33) % 700 }).into_bytes();
                let ver = n / 3 + 1; // the same (key, version) comes up again
                let val = (x >> 40 & 7 != 0).then(|| vec![n as u8; (x >> 50) as usize % 20]);
                m.insert(Rec { key: key.clone(), ver, val: val.clone() });
                model.insert((key, Reverse(ver)), val);
                if n % 500 == 0 {
                    kept.push((m.clone(), model.clone()));
                }
                let (k, at) = (format!("k{:05}", (x >> 20) % 720).into_bytes(), (x >> 45) % (ver + 2));
                let want = model.range((k.clone(), Reverse(at))..).next().map(|((k, v), _)| (k.clone(), v.0));
                assert_eq!(m.seek(&k, at).next().map(|r| (r.key.clone(), r.ver)), want);
                assert_eq!(m.get(&k, at).map(|r| r.ver), want.filter(|w| w.0 == k).map(|w| w.1));
                if n % 97 == 0 {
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
