//! Statements proposed but not applied yet: their writes, laid over the
//! store, so the next statement can run without waiting for them. What is
//! decided on them is answered once they are confirmed (server.rs).

use std::collections::{BTreeMap, VecDeque};

use nadb_sql::catalog::Reader;
use nadb_sql::exec::Batch;

#[derive(Default)]
pub struct Overlay {
    /// Key -> the entry that wrote it last, and what.
    top: BTreeMap<Vec<u8>, (u64, Option<Vec<u8>>)>,
    entries: VecDeque<Entry>,
    bytes: usize,
    catalogs: usize,
}

struct Entry {
    index: u64,
    conn: u64,
    keys: Vec<Vec<u8>>,
    bytes: usize,
    catalog: bool,
}

impl Overlay {
    pub fn push(&mut self, index: u64, conn: u64, b: Batch) {
        let catalog = b.touches_catalog();
        let bytes = b.changes.iter().map(|(k, v)| 2 * k.len() + v.as_ref().map_or(0, |v| v.len()) + 96).sum();
        let keys = b.changes.keys().cloned().collect();
        b.changes.into_iter().for_each(|(k, v)| drop(self.top.insert(k, (index, v))));
        self.bytes += bytes;
        self.catalogs += usize::from(catalog);
        self.entries.push_back(Entry { index, conn, keys, bytes, catalog });
    }

    /// The store holds everything up to `index` now.
    pub fn applied(&mut self, index: u64) {
        while self.entries.front().is_some_and(|e| e.index <= index) {
            let e = self.entries.pop_front().unwrap();
            for k in e.keys {
                if self.top.get(&k).is_some_and(|t| t.0 == e.index) {
                    self.top.remove(&k);
                }
            }
            self.bytes -= e.bytes;
            self.catalogs -= usize::from(e.catalog);
        }
    }

    pub fn clear(&mut self) {
        *self = Overlay::default();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn last(&self) -> Option<u64> {
        self.entries.back().map(|e| e.index)
    }

    pub fn touches_catalog(&self) -> bool {
        self.catalogs > 0
    }

    /// Did connection `conn` send one of them?
    pub fn of(&self, conn: u64) -> bool {
        self.entries.iter().any(|e| e.conn == conn)
    }
}

pub struct OverlayReader<'a> {
    pub base: &'a dyn Reader,
    pub overlay: &'a Overlay,
}

impl Reader for OverlayReader<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.overlay.top.get(key) {
            Some((_, v)) => v.clone(),
            None => self.base.get(key),
        }
    }

    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.overlay.top.is_empty() || start >= end {
            return self.base.scan(start, end, limit);
        }
        let mut out = Vec::new();
        let mut from = start.to_vec();
        while out.len() < limit {
            let page = self.base.scan(&from, end, limit);
            let full = page.len() == limit;
            // As far as the page tells what the store holds.
            let to = match page.last() {
                Some((k, _)) if full => [k.as_slice(), &[0]].concat(),
                _ => end.to_vec(),
            };
            let mut over = self.overlay.top.range(from..to.clone()).peekable();
            for (k, v) in page {
                while let Some((ok, (_, ov))) = over.next_if(|o| *o.0 < k) {
                    out.extend(ov.clone().map(|v| (ok.clone(), v)));
                }
                match over.next_if(|o| *o.0 == k) {
                    Some((ok, (_, ov))) => out.extend(ov.clone().map(|v| (ok.clone(), v))),
                    None => out.push((k, v)),
                }
            }
            over.for_each(|(ok, (_, ov))| out.extend(ov.clone().map(|v| (ok.clone(), v))));
            if !full {
                break;
            }
            from = to;
        }
        out.truncate(limit);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Plain(BTreeMap<Vec<u8>, Vec<u8>>);
    impl Reader for Plain {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k).cloned()
        }
        fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.range(s.to_vec()..e.to_vec()).take(n).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    }

    /// Reads through it are those of a store that has applied everything,
    /// whatever part of it the store has applied.
    #[test]
    fn reads_as_if_applied() {
        let mut seed = 7u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..300 {
            let (mut store, mut all, mut over) = (Plain(BTreeMap::new()), Plain(BTreeMap::new()), Overlay::default());
            for k in 0..rnd(12) {
                store.0.insert(vec![1, k as u8 * 2], vec![0]);
            }
            all.0.clone_from(&store.0);
            let mut waiting = VecDeque::new();
            for i in 1..30u64 {
                let mut b = Batch::default();
                for _ in 0..1 + rnd(3) {
                    let k = vec![1, rnd(24) as u8];
                    let v = (rnd(3) > 0).then(|| vec![i as u8]);
                    b.changes.insert(k, v);
                }
                let put = |to: &mut Plain, b: &Batch| {
                    for (k, v) in &b.changes {
                        match v {
                            Some(v) => drop(to.0.insert(k.clone(), v.clone())),
                            None => drop(to.0.remove(k)),
                        }
                    }
                };
                put(&mut all, &b);
                waiting.push_back((i, b.clone()));
                over.push(i, i, b);
                while !waiting.is_empty() && rnd(3) == 0 {
                    let (i, b) = waiting.pop_front().unwrap();
                    put(&mut store, &b);
                    over.applied(i);
                }
                let r = OverlayReader { base: &store, overlay: &over };
                let (s, e, n) = (vec![1, rnd(24) as u8], vec![1, rnd(26) as u8], 1 + rnd(6) as usize);
                if s < e {
                    assert_eq!(r.scan(&s, &e, n), all.scan(&s, &e, n));
                    assert_eq!(r.scan_rev(&s, &e, n), all.scan_rev(&s, &e, n));
                }
                assert_eq!(r.get(&s), all.get(&s));
            }
            over.applied(99);
            assert!(over.is_empty() && over.top.is_empty() && over.bytes == 0);
        }
    }
}
