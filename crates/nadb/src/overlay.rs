//! Statements proposed but not applied yet: their writes, laid over the
//! store, so the next statement can run without waiting for them. What is
//! decided on them is answered once they are confirmed (server.rs).

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};

use nadb_sql::catalog::{ParWork, Reader};
use nadb_sql::exec::Batch;

use crate::rowlocks::Ranges;

#[derive(Default)]
pub struct Overlay {
    /// Key -> the entry that wrote it last (its value is in that entry's batch).
    top: BTreeMap<Vec<u8>, u64>,
    entries: VecDeque<Entry>,
    bytes: usize,
    /// How many of them no statement may run over: they change the catalog
    /// or are very large.
    closed: usize,
}

struct Entry {
    index: u64,
    /// The term it was proposed in: with the index, the log entry it is.
    term: u64,
    conn: u64,
    /// Its writes, until the store holds them: the leader applies these
    /// and does not decode the log entry again (None once taken).
    batch: Option<Batch>,
    bytes: usize,
    catalog: bool,
    accounts: bool,
    /// Its keys are not in `top`: laying out 100,000 would hold up the loop.
    large: bool,
}

const LARGE: usize = 10_000;

/// A change of the catalog is in the server's overlay: the catalog that
/// connections share is not the newest (typed.rs).
pub static CATALOG_AHEAD: AtomicBool = AtomicBool::new(false);

impl Overlay {
    pub fn push(&mut self, index: u64, term: u64, conn: u64, b: Batch) {
        let (catalog, accounts) = (b.touches_catalog(), b.touches_accounts());
        if catalog {
            CATALOG_AHEAD.store(true, Ordering::Release);
        }
        if b.changes.len() > LARGE {
            self.closed += 1;
            self.entries.push_back(Entry { index, term, conn, batch: Some(b), bytes: 0, catalog, accounts, large: true });
            return;
        }
        let bytes = b.changes.iter().map(|(k, v)| 2 * k.len() + v.as_ref().map_or(0, |v| v.len()) + 96).sum();
        for k in b.changes.keys() {
            self.top.insert(k.clone(), index);
        }
        self.bytes += bytes;
        self.closed += usize::from(catalog);
        self.entries.push_back(Entry { index, term, conn, batch: Some(b), bytes, catalog, accounts, large: false });
    }

    /// The writes of the entry at `index` of `term`, for the store: they
    /// leave the overlay as the store takes them (`applied` must follow).
    /// None when it holds no such entry.
    pub fn take(&mut self, index: u64, term: u64) -> Option<Batch> {
        let e = self.entries.iter_mut().find(|e| e.index == index && e.term == term)?;
        let b = e.batch.take()?;
        if !e.large {
            for k in b.changes.keys() {
                if self.top.get(k) == Some(&index) {
                    self.top.remove(k);
                }
            }
        }
        Some(b)
    }

    /// The store holds everything up to `index` now.
    pub fn applied(&mut self, index: u64) {
        while self.entries.front().is_some_and(|e| e.index <= index) {
            let e = self.entries.pop_front().unwrap();
            if let (Some(b), false) = (&e.batch, e.large) {
                for k in b.changes.keys() {
                    if self.top.get(k) == Some(&e.index) {
                        self.top.remove(k);
                    }
                }
            }
            self.bytes -= e.bytes;
            self.closed -= usize::from(e.catalog || e.large);
            if e.catalog {
                CATALOG_AHEAD.store(self.touches_catalog(), Ordering::Release);
            }
        }
    }

    /// What the entry at `index` wrote to `key`.
    fn value(&self, key: &[u8], index: u64) -> Option<&Vec<u8>> {
        let i = self.entries.partition_point(|e| e.index < index);
        self.entries.get(i).and_then(|e| e.batch.as_ref()).and_then(|b| b.changes.get(key)).and_then(|v| v.as_ref())
    }

    /// The waiting writes from `start` on (None: deleted), in key order.
    fn waiting<'a>(&'a self, range: impl std::ops::RangeBounds<Vec<u8>>) -> impl Iterator<Item = (&'a Vec<u8>, Option<&'a Vec<u8>>)> + 'a {
        self.top.range(range).map(move |(k, &i)| (k, self.value(k, i)))
    }

    pub fn clear(&mut self) {
        let old = std::mem::take(self);
        if old.entries.iter().any(|e| e.large && e.batch.is_some()) {
            let _ = nadb_store::threads::detached(std::thread::Builder::new().name("free".into()), move || drop(old));
        }
        CATALOG_AHEAD.store(false, Ordering::Release);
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
        self.entries.iter().any(|e| e.catalog)
    }

    pub fn touches_accounts(&self) -> bool {
        self.entries.iter().any(|e| e.accounts)
    }

    /// Is every entry from `from` to `to` one of them, and does none of
    /// them change accounts? (False for what this node does not know: an
    /// entry of an earlier Peacekeeper, say.)
    pub fn leaves_accounts(&self, from: u64, to: u64) -> bool {
        let i = self.entries.partition_point(|e| e.index < from);
        (from..=to).zip(self.entries.iter().skip(i).map(Some).chain(std::iter::repeat(None)))
            .all(|(at, e)| e.is_some_and(|e| e.index == at && !e.accounts))
    }

    /// May a statement run over them?
    pub fn open(&self) -> bool {
        self.closed == 0
    }

    /// What each entry past `at` wrote (None: not kept).
    pub fn since(&self, at: u64) -> impl Iterator<Item = (u64, Option<Vec<&[u8]>>)> {
        self.entries.iter().filter(move |e| e.index > at).map(|e| (e.index, e.batch.as_ref().filter(|_| !e.large).map(|b| b.changes.keys().map(|k| k.as_slice()).collect())))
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
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.base.rough(start, end)
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.base.inside(start, end)
    }
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.overlay.top.get(key) {
            Some(&i) => self.overlay.value(key, i).cloned(),
            None => self.base.get(key),
        }
    }

    fn unwritten(&self, start: &[u8], end: Option<&[u8]>, since: u64) -> bool {
        use std::ops::Bound::{Excluded, Included};
        let waits = |i: &u64| *i > since;
        // (A large entry's keys are not in `top`.)
        self.overlay.open()
            && !match end {
                None => self.overlay.top.get(start).is_some_and(waits),
                Some(end) => start < end && self.overlay.top.range::<[u8], _>((Included(start), Excluded(end))).any(|(_, i)| waits(i)),
            }
            && self.base.unwritten(start, end, since)
    }

    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.overlay.top.is_empty() || start >= end {
            return self.base.scan(start, end, limit);
        }
        self.over(start, end, limit, false).0
    }

    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        if self.overlay.top.is_empty() || start >= end {
            return self.base.scan_page(start, end, limit, back);
        }
        if back {
            let page = self.scan_rev(start, end, limit.min(16));
            let more = page.len() == limit.min(16);
            return (page, more);
        }
        self.over(start, end, limit, true)
    }

    /// Row by row from the store where no write waits in the range.
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if start >= end || self.overlay.top.range::<[u8], _>((std::ops::Bound::Included(start), std::ops::Bound::Excluded(end))).next().is_none() {
            return self.base.visit(start, end, f);
        }
        let waiting = self.overlay.top.range::<[u8], _>((std::ops::Bound::Included(start), std::ops::Bound::Excluded(end)));
        visit_over(self.base, waiting.map(|(k, &i)| (k.as_slice(), self.overlay.value(k, i).map(|v| v.as_slice()))), start, end, &mut |_, _| (), f);
    }
    /// (Where it stopped for the time, `f` has seen the waiting writes after
    /// that key too, but not what the store holds there.)
    fn visit_until(&self, start: &[u8], end: &[u8], until: std::time::Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        let base = Paused { base: self.base, until, at: Default::default() };
        OverlayReader { base: &base, overlay: self.overlay }.visit(start, end, f);
        base.at.into_inner()
    }
}

impl OverlayReader<'_> {
    /// The waiting writes over what the store holds; `paged`: no more than a
    /// page of it, and may there be more?
    fn over(&self, start: &[u8], end: &[u8], limit: usize, paged: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let mut out = Vec::new();
        let mut from = start.to_vec();
        let mut more = true;
        while out.len() < limit {
            let (page, full) = if paged {
                self.base.scan_page(&from, end, limit, false)
            } else {
                let page = self.base.scan(&from, end, limit);
                let full = page.len() == limit;
                (page, full)
            };
            // As far as the page tells what the store holds.
            let to = match page.last() {
                Some((k, _)) if full => [k.as_slice(), &[0]].concat(),
                _ => end.to_vec(),
            };
            let mut over = self.overlay.waiting(from..to.clone()).peekable();
            for (k, v) in page {
                while let Some((ok, ov)) = over.next_if(|o| *o.0 < k) {
                    out.extend(ov.cloned().map(|v| (ok.clone(), v)));
                }
                match over.next_if(|o| *o.0 == k) {
                    Some((ok, ov)) => out.extend(ov.cloned().map(|v| (ok.clone(), v))),
                    None => out.push((k, v)),
                }
            }
            over.for_each(|(ok, ov)| out.extend(ov.cloned().map(|v| (ok.clone(), v))));
            if !full {
                more = out.len() > limit;
                break;
            }
            if paged && !out.is_empty() {
                break;
            }
            from = to;
        }
        out.truncate(limit);
        (out, more)
    }
}

/// What was written while a statement looked for its rows on a thread, to
/// tell whether they are still what it found.
#[derive(Default)]
pub struct Recent {
    entries: VecDeque<(u64, Vec<Vec<u8>>)>,
    keys: usize,
    /// Not kept up to this entry.
    lost: u64,
}

impl Recent {
    const KEYS: usize = 50_000;

    pub fn note(&mut self, index: u64, keys: Option<Vec<&[u8]>>) {
        if self.lost >= index || self.entries.back().is_some_and(|e| e.0 >= index) {
            return;
        }
        let Some(keys) = keys.filter(|k| self.keys + k.len() <= Self::KEYS) else {
            *self = Recent { lost: index, ..Recent::default() };
            return;
        };
        self.keys += keys.len();
        self.entries.push_back((index, keys.into_iter().map(|k| k.to_vec()).collect()));
    }

    pub fn clear(&mut self) {
        *self = Recent::default();
    }

    /// Did an entry past `at` write a key in `seen`, or one of `own`?
    pub fn changed(&self, at: u64, seen: &ReadRanges, own: &Batch) -> bool {
        self.lost > at || self.entries.iter().filter(|e| e.0 > at).any(|e| e.1.iter().any(|k| seen.rows.has(k) || seen.zones.has(k) || own.changes.contains_key(k)))
    }
}

/// Show `f` the rows of [start, end) in `base` with `own` changes over them,
/// in order; `shared` sees each row of `base` first. The key at which `f`
/// had enough, if it had.
pub fn visit_over<'a>(base: &dyn Reader, own: impl Iterator<Item = (&'a [u8], Option<&'a [u8]>)>, start: &[u8], end: &[u8], shared: &mut dyn FnMut(&[u8], &[u8]), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
    let mut own = own.peekable();
    let mut stop = None;
    base.visit(start, end, &mut |k, v| {
        while let Some((ok, ov)) = own.next_if(|(ok, _)| *ok < k) {
            if ov.is_some_and(|ov| !f(ok, ov)) {
                stop = Some(ok.to_vec());
                return false;
            }
        }
        shared(k, v);
        let row = match own.next_if(|(ok, _)| *ok == k) {
            Some((_, ov)) => ov,
            None => Some(v),
        };
        if row.is_some_and(|v| !f(k, v)) {
            stop = Some(k.to_vec());
            return false;
        }
        true
    });
    if stop.is_none() {
        stop = own.find(|(ok, ov)| ov.is_some_and(|ov| !f(ok, ov))).map(|(ok, _)| ok.to_vec());
    }
    stop
}

/// `base`, whose `visit` ends at `until`; `at`: where it did.
struct Paused<'a> {
    base: &'a dyn Reader,
    until: std::time::Instant,
    at: std::cell::RefCell<Option<Vec<u8>>>,
}

impl Reader for Paused<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.base.get(key)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.base.scan(start, end, limit)
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        *self.at.borrow_mut() = self.base.visit_until(start, end, self.until, f);
    }
}

/// Both count when checking for changes. Only the first can be locked
/// exclusively by a SELECT in autocommit.
#[derive(Default)]
pub struct ReadRanges {
    pub rows: Ranges,
    pub zones: Ranges,
}

/// Notes the ranges read through it, whatever was found there.
pub struct Watched<'a> {
    pub base: &'a dyn Reader,
    pub seen: std::cell::RefCell<ReadRanges>,
}

impl Watched<'_> {
    fn note(&self, start: &[u8], end: &[u8]) {
        let mut seen = self.seen.borrow_mut();
        let ranges = if nadb_sql::tz::looking_up() { &mut seen.zones } else { &mut seen.rows };
        ranges.note(start, end);
    }
}

impl Reader for Watched<'_> {
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.base.rough(start, end)
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.base.inside(start, end)
    }
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.note(key, &[key, &[0]].concat());
        self.base.get(key)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let page = self.base.scan(start, end, limit);
        match page.last() {
            Some((k, _)) if page.len() == limit => self.note(start, &[k.as_slice(), &[0]].concat()),
            _ => self.note(start, end),
        }
        page
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let page = self.base.scan_rev(start, end, limit);
        match page.last() {
            Some((k, _)) if page.len() == limit => self.note(k, end),
            _ => self.note(start, end),
        }
        page
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let (page, more) = self.base.scan_page(start, end, limit, back);
        match page.last() {
            Some((k, _)) if more && back => self.note(k, end),
            Some((k, _)) if more => self.note(start, &[k.as_slice(), &[0]].concat()),
            _ => self.note(start, end),
        }
        (page, more)
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.note(start, end);
        self.base.visit(start, end, f)
    }
    fn visit_until(&self, start: &[u8], end: &[u8], until: std::time::Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        self.note(start, end);
        self.base.visit_until(start, end, until, f)
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.note(start, end);
        self.base.visit_where(start, end, keep, f)
    }
    fn parallel(&self, start: &[u8], end: &[u8], work: &ParWork) -> bool {
        // (Asked only whether it can be: nothing is read.)
        let read = std::sync::atomic::AtomicBool::new(false);
        let done = self.base.parallel(start, end, &|rows| {
            work(&mut |f| {
                read.store(true, std::sync::atomic::Ordering::Relaxed);
                rows(f)
            })
        });
        if read.into_inner() {
            self.note(start, end);
        }
        done
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        self.note(start, end);
        self.base.count(start, end)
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

    /// While a large entry waits, a Peacekeeper knows the accounts unless
    /// one of those that wait changes them, or is not its own.
    #[test]
    fn who_changes_accounts_among_those_that_wait() {
        let with = |k: Vec<u8>, n: usize| {
            let mut b = Batch::default();
            b.changes.insert(k, Some(vec![1]));
            (1..n).for_each(|i| drop(b.changes.insert(format!("k{i}").into_bytes(), None)));
            b
        };
        let account = || [nadb_sql::catalog::prefix(0, 0), b"Tnadb_system.users".to_vec()].concat();
        assert!(with(account(), 1).touches_accounts());
        let mut o = Overlay::default();
        o.push(5, 2, 1, with(b"k".to_vec(), LARGE + 1));
        o.push(6, 2, 1, with(b"k".to_vec(), 1));
        assert!(o.leaves_accounts(5, 6) && o.leaves_accounts(6, 6));
        assert!(!o.leaves_accounts(4, 6) && !o.leaves_accounts(5, 7), "one it does not hold");
        // (Also once the store's thread has its rows.)
        o.take(5, 2);
        assert!(o.leaves_accounts(5, 6));
        o.push(7, 2, 1, with(account(), LARGE + 1));
        o.push(8, 2, 1, with(b"k".to_vec(), 1));
        assert!(o.leaves_accounts(5, 6) && !o.leaves_accounts(5, 7) && !o.leaves_accounts(5, 8));
        o.take(7, 2);
        assert!(!o.leaves_accounts(7, 7));
        o.applied(7);
        assert!(o.leaves_accounts(8, 8));
        o.clear();
        assert!(!o.leaves_accounts(8, 8));
    }

    /// Its store stops for the time after two keys, also where the last sweep
    /// is not applied yet: the rows of a dropped table all go, none is left.
    #[test]
    fn a_sweep_that_is_stopped_for_the_time_leaves_nothing() {
        struct Slow(Plain, std::cell::Cell<usize>);
        impl Reader for Slow {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
                self.0.get(k)
            }
            fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                self.0.scan(s, e, n)
            }
            fn visit_until(&self, s: &[u8], e: &[u8], _: std::time::Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
                let mut rows = self.0.scan(s, e, 3).into_iter();
                for (k, v) in rows.by_ref().take(2) {
                    if !f(&k, &v) {
                        return None;
                    }
                }
                self.1.set(self.1.get() + 1);
                rows.next().map(|(k, _)| k)
            }
        }
        let note = [&[0u8; 6][..], b"G", &9u32.to_be_bytes()].concat();
        let row = |i: u8| [&9u32.to_be_bytes()[..], &[0, 0, i]].concat();
        let other = [&10u32.to_be_bytes()[..], &[0, 0, 1]].concat();
        let mut store = Slow(Plain((0..40).map(|i| (row(i), vec![i])).chain([(note, vec![]), (other.clone(), vec![1])]).collect()), Default::default());
        // Rows written just before the DROP, not in the store yet.
        let (mut over, mut waiting, mut n) = (Overlay::default(), VecDeque::new(), 1);
        let mut late = Batch::default();
        late.put(row(33), vec![9]);
        late.put(row(200), vec![9]);
        over.push(n, 1, n, late.clone());
        waiting.push_back(late);
        loop {
            let rd = OverlayReader { base: &store, overlay: &over };
            let seen = Watched { base: &rd, seen: Default::default() };
            let (b, o) = nadb_sql::ddl::sweep(&seen);
            if o.affected == 0 && b.changes.is_empty() {
                break;
            }
            n += 1;
            over.push(n, 1, n, b.clone());
            waiting.push_back(b);
            if waiting.len() > 3 {
                let b = over.take(n - 3, 1).unwrap();
                waiting.pop_front();
                for (k, v) in b.changes {
                    match v {
                        Some(v) => drop(store.0 .0.insert(k, v)),
                        None => drop(store.0 .0.remove(&k)),
                    }
                }
            }
            assert!(n < 200, "it does not end");
        }
        let rd = OverlayReader { base: &store, overlay: &over };
        assert_eq!(rd.scan(&[], &[255; 8], 99), [(other, vec![1])]);
        assert!(store.1.get() > 10, "it was not stopped");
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
                over.push(i, 1, i, b);
                while !waiting.is_empty() && rnd(3) == 0 {
                    let (i, b) = waiting.pop_front().unwrap();
                    // (Taken by the leader, or applied from the log.)
                    assert!(over.take(i, 2).is_none(), "another term's entry");
                    let b = if rnd(2) == 0 { over.take(i, 1).inspect(|t| assert_eq!(t.changes, b.changes)).expect("its writes") } else { b };
                    put(&mut store, &b);
                    let (s, e) = (vec![1, rnd(24) as u8], vec![1, 30]);
                    let r = OverlayReader { base: &store, overlay: &over };
                    assert_eq!(r.scan(&s, &e, 30), all.scan(&s, &e, 30), "taken, not yet applied");
                    assert_eq!(r.get(&s), all.get(&s));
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
            // What is noted of a read covers every write that would change it.
            let w = Watched { base: &all, seen: Default::default() };
            let (s, e, n) = (vec![1, rnd(24) as u8], vec![1, rnd(26) as u8], 1 + rnd(6) as usize);
            if s < e {
                let read = |r: &dyn Reader, how: u64| match how {
                    0 => r.scan(&s, &e, n),
                    1 => r.scan_rev(&s, &e, n),
                    _ => r.get(&s).map(|v| (s.clone(), v)).into_iter().collect(),
                };
                let how = rnd(3);
                let before = read(&w, how);
                let (k, v) = (vec![1, rnd(24) as u8], (rnd(2) > 0).then(|| vec![200]));
                let mut recent = Recent::default();
                recent.note(100, Some(vec![k.as_slice()]));
                let clash = recent.changed(99, &w.seen.borrow(), &Batch::default());
                assert!(!recent.changed(100, &w.seen.borrow(), &Batch::default()));
                match v {
                    Some(v) => drop(all.0.insert(k, v)),
                    None => drop(all.0.remove(&k)),
                }
                assert!(clash || read(&all, how) == before);
            }
            over.applied(99);
            assert!(over.is_empty() && over.top.is_empty() && over.bytes == 0);
        }
    }
}
