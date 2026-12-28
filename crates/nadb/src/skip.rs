//! SELECT ... FOR UPDATE | SHARE SKIP LOCKED: rows that other transactions
//! hold are not there for it, and it holds the rows it was given, each by
//! itself: not the stretches it looked at, or the next one to ask would
//! find nothing left. It never waits.

use std::cell::RefCell;
use std::collections::HashSet;

use nadb_sql::catalog::Reader;

use crate::rowlocks::{Locks, Ranges};

/// What a statement is to pass over.
pub struct Skip {
    /// The tables whose rows it locks.
    pub tables: HashSet<u32>,
    pub held: Vec<Ranges>,
}

impl Skip {
    pub fn new<'a>(tables: HashSet<u32>, others: impl Iterator<Item = &'a Locks>, exclusive: bool) -> Skip {
        Skip { tables, held: others.flat_map(|l| l.in_the_way(exclusive)).collect() }
    }

    /// Is `k` a row (not an index entry) of one of its tables?
    fn locks(&self, k: &[u8]) -> bool {
        k.len() > 6 && k[4..6] == [0, 0] && self.table(k)
    }

    fn table(&self, k: &[u8]) -> bool {
        k.get(..4).is_some_and(|t| self.tables.contains(&u32::from_be_bytes(t.try_into().unwrap())))
    }
}

/// The reader of such a statement. `plain` keeps no record of what is read
/// of those tables (they are the rows of one moment, by design), `noted`
/// does for all others.
pub struct SkipReader<'a> {
    pub skip: &'a Skip,
    pub plain: &'a dyn Reader,
    pub noted: &'a dyn Reader,
    pub took: RefCell<Vec<Vec<u8>>>,
}

impl SkipReader<'_> {
    fn free(&self, k: &[u8]) -> bool {
        !self.skip.locks(k) || !self.skip.held.iter().any(|r| r.has(k))
    }
    fn take(&self, k: &[u8]) {
        if self.skip.locks(k) {
            self.took.borrow_mut().push(k.to_vec());
        }
    }
    fn of(&self, k: &[u8]) -> &dyn Reader {
        if self.skip.table(k) { self.plain } else { self.noted }
    }
    /// The free rows of a range, given out as they are read: up to `limit`.
    fn pages(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> Vec<(Vec<u8>, Vec<u8>)> {
        let (mut lo, mut hi) = (start.to_vec(), end.to_vec());
        let mut out = Vec::new();
        while lo < hi && out.len() < limit {
            let (page, more) = self.of(start).scan_page(&lo, &hi, (limit - out.len()).min(256), back);
            if let Some((last, _)) = page.last() {
                if back {
                    hi = last.clone();
                } else {
                    lo = [last.as_slice(), &[0]].concat();
                }
            }
            out.extend(page.into_iter().filter(|(k, _)| self.free(k)));
            if !more {
                break;
            }
        }
        out.iter().for_each(|(k, _)| self.take(k));
        out
    }
}

impl Reader for SkipReader<'_> {
    fn takes(&self) -> bool {
        true
    }
    fn refused(&self, k: &[u8]) {
        let mut took = self.took.borrow_mut();
        if took.last().is_some_and(|l| l == k) {
            took.pop();
        }
    }
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        if !self.free(k) {
            return None;
        }
        let v = self.of(k).get(k)?;
        self.take(k);
        Some(v)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.skip.table(start) { self.pages(start, end, limit, false) } else { self.noted.scan(start, end, limit) }
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.skip.table(start) { self.pages(start, end, limit, true) } else { self.noted.scan_rev(start, end, limit) }
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        if !self.skip.table(start) {
            return self.noted.scan_page(start, end, limit, back);
        }
        // Rows one at a time: what is read ahead of a LIMIT must stay free.
        let limit = if start.get(4..6) == Some(&[0, 0]) { 1 } else { limit.min(256) };
        let page = self.pages(start, end, limit, back);
        let more = page.len() == limit;
        (page, more)
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.visit_where(start, end, &|_| true, f)
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if !self.skip.table(start) {
            return self.noted.visit_where(start, end, keep, f);
        }
        self.plain.visit(start, end, &mut |k, v| {
            if !keep(v) || !self.free(k) {
                return true;
            }
            self.take(k);
            f(k, v)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Map(BTreeMap<Vec<u8>, Vec<u8>>);
    impl Reader for Map {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k).cloned()
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
        fn scan_rev(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.range(s.to_vec()..e.to_vec()).rev().take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    }

    #[test]
    fn held_rows_are_not_there() {
        let key = |table: u8, index: u8, n: u8| vec![0, 0, 0, table, 0, index, n];
        let map = Map((1..=5).flat_map(|n| [(key(7, 0, n), vec![n]), (key(7, 1, n), vec![]), (key(8, 0, n), vec![n])]).collect());
        let mut others = Locks::default();
        others.key(&key(7, 0, 1), true);
        others.key(&key(7, 0, 3), false);
        others.key(&key(8, 0, 1), true);
        let skip = Skip::new([7].into(), [&others].into_iter(), true);
        let new = || SkipReader { skip: &skip, plain: &map, noted: &map, took: Default::default() };
        let took = |r: SkipReader| r.took.into_inner().iter().map(|k| k[6]).collect::<Vec<_>>();
        let r = new();
        assert_eq!((r.get(&key(7, 0, 1)), r.get(&key(7, 0, 2)), r.get(&key(7, 0, 3))), (None, Some(vec![2]), None));
        r.refused(&key(7, 0, 2)); // the WHERE did not want it
        assert_eq!(r.get(&key(8, 0, 1)), Some(vec![1])); // another table: read as ever
        assert_eq!(took(r), []);
        // Page by page: what comes after a LIMIT is not taken.
        let r = new();
        let (page, more) = r.scan_page(&key(7, 0, 0), &key(7, 0, 9), 100, false);
        assert_eq!((page.len(), more), (1, true));
        assert_eq!(took(r), [2]);
        let r = new();
        assert_eq!(r.scan_rev(&key(7, 0, 0), &key(7, 0, 9), 2).len(), 2);
        assert_eq!(took(r), [5, 4]);
        // An index is read whole: its entries are no rows.
        let r = new();
        assert_eq!(r.scan(&key(7, 1, 0), &key(7, 1, 9), 100).len(), 5);
        assert_eq!(took(r), []);
        // FOR SHARE passes over what is held for writing only.
        let skip = Skip::new([7].into(), [&others].into_iter(), false);
        let r = SkipReader { skip: &skip, plain: &map, noted: &map, took: Default::default() };
        let mut n = 0;
        r.visit(&key(7, 0, 0), &key(7, 0, 9), &mut |_, _| {
            n += 1;
            true
        });
        assert_eq!(n, 4);
    }
}
