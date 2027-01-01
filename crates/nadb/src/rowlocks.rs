//! Row locks of open transactions (M2.6): `SELECT ... FOR UPDATE` makes the
//! next one wait, as InnoDB does, so work done between the read and COMMIT
//! (a call to a payment service) is done once.
//!
//! A transaction holds ranges of keys in the Peacekeeper's memory: what a
//! locking read looked at (rows, and the gaps where a row would be), what
//! its writes looked at (shared) and what they changed (exclusive). They go
//! with the transaction. A statement that clashes is not carried out: it is
//! put aside, and run anew once the transactions in its way have ended.
//! COMMIT still checks everything the transaction read.

use std::collections::BTreeMap;
use std::sync::Arc;

/// Ranges of keys, `[start, end)`, none touching another.
#[derive(Clone, Default, Debug)]
pub struct Ranges(BTreeMap<Vec<u8>, Vec<u8>>);

/// Of so many, a drop holds up a thread: another one does it.
const MANY: usize = 10_000;

/// The store's memory of very many parts is given back on a thread of its own.
pub fn free<T: Send + 'static>(x: T) {
    let _ = nadb_store::threads::detached(std::thread::Builder::new().name("free".into()), move || drop(x));
}

impl Drop for Ranges {
    fn drop(&mut self) {
        if self.0.len() > MANY {
            free(std::mem::take(&mut self.0));
        }
    }
}

impl Ranges {
    /// Returns the bytes it now holds more (at most).
    fn add(&mut self, mut start: Vec<u8>, mut end: Vec<u8>) -> usize {
        if start >= end {
            return 0;
        }
        while let Some((s, e)) = self.0.range(..=end.clone()).next_back().filter(|(_, e)| **e >= start).map(|(s, e)| (s.clone(), e.clone())) {
            if s <= start && e >= end {
                return 0;
            }
            self.0.remove(&s);
            start = start.min(s);
            end = end.max(e);
        }
        let bytes = start.len() + end.len() + 64;
        self.0.insert(start, end);
        bytes
    }

    fn hits(&self, start: &[u8], end: &[u8]) -> bool {
        self.0.range::<[u8], _>((std::ops::Bound::Unbounded, std::ops::Bound::Excluded(end))).next_back().is_some_and(|(_, e)| e.as_slice() > start)
    }

    pub fn has(&self, k: &[u8]) -> bool {
        self.0.range::<[u8], _>((std::ops::Bound::Unbounded, std::ops::Bound::Included(k))).next_back().is_some_and(|(_, e)| e.as_slice() > k)
    }

    /// Adds a range; of very many, only from the first to the last.
    pub fn note(&mut self, start: &[u8], end: &[u8]) {
        if self.0.len() >= 100_000 {
            let (from, to) = (self.0.first_key_value().unwrap().0.clone(), self.0.last_key_value().unwrap().1.clone());
            self.0.clear();
            self.0.insert(from, to);
        }
        // (Only within ONE range: with both ends in two, what lies between
        // was not noted, and a write there not seen: review of 6d3689f.)
        if !self.0.range::<[u8], _>((std::ops::Bound::Unbounded, std::ops::Bound::Included(start))).next_back().is_some_and(|(_, e)| e.as_slice() >= end) {
            self.add(start.to_vec(), end.to_vec());
        }
    }

    fn meets(&self, o: &Ranges) -> bool {
        let (few, many) = if self.0.len() <= o.0.len() { (self, o) } else { (o, self) };
        few.0.iter().any(|(s, e)| many.hits(s, e))
    }
}

/// Ranges that stay as they are, in order, none touching another.
#[derive(Default, Debug, PartialEq)]
struct Sorted(Vec<(Vec<u8>, Vec<u8>)>);

impl Sorted {
    /// As `Ranges::add` of each of them.
    fn of(mut all: Vec<(Vec<u8>, Vec<u8>)>) -> Sorted {
        all.retain(|(s, e)| s < e);
        all.sort_unstable();
        let mut joined: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(all.len());
        for (s, e) in all {
            match joined.last_mut() {
                Some(last) if last.1 >= s => if e > last.1 { last.1 = e },
                _ => joined.push((s, e)),
            }
        }
        Sorted(joined)
    }

    /// All of these in one. (Each is in order: a stable sort takes them as
    /// the runs they are.)
    fn joined<'a>(all: impl Iterator<Item = &'a Sorted>) -> Sorted {
        let mut refs: Vec<(&[u8], &[u8])> = all.flat_map(|x| x.0.iter().map(|(s, e)| (s.as_slice(), e.as_slice()))).collect();
        refs.sort();
        let mut n = 0;
        for i in 0..refs.len() {
            if n > 0 && refs[n - 1].1 >= refs[i].0 {
                refs[n - 1].1 = refs[n - 1].1.max(refs[i].1);
            } else {
                refs[n] = refs[i];
                n += 1;
            }
        }
        Sorted(refs[..n].iter().map(|(s, e)| (s.to_vec(), e.to_vec())).collect())
    }

    fn bytes(&self) -> usize {
        self.0.iter().map(|(s, e)| s.len() + e.len() + 64).sum()
    }

    /// From `at` on, the first that ends after `k`: looked for in steps that
    /// double, so that what is near costs little and what is far not much.
    fn past(&self, at: usize, k: &[u8]) -> usize {
        let (mut lo, mut step) = (at, 1);
        while lo + step <= self.0.len() && self.0[lo + step - 1].1.as_slice() <= k {
            lo += step;
            step *= 2;
        }
        let hi = (lo + step).min(self.0.len());
        lo + self.0[lo..hi].partition_point(|(_, e)| e.as_slice() <= k)
    }

    fn has(&self, k: &[u8]) -> bool {
        self.0.get(self.past(0, k)).is_some_and(|(s, _)| s.as_slice() <= k)
    }

    /// In turns, each from where the other is: what lies apart (another
    /// table) is passed in one step, however much it is.
    fn meets(&self, o: &Sorted) -> bool {
        let (mut a, mut b, mut i, mut j) = (self, o, 0, 0);
        while let Some((s, e)) = a.0.get(i) {
            j = b.past(j, s);
            match b.0.get(j) {
                None => return false,
                Some((t, _)) if t < e => return true,
                // (It begins where this one ends or after: on with that.)
                Some(_) => (a, b, i, j) = (b, a, j, i),
            }
        }
        false
    }

    fn meets_few(&self, o: &Ranges) -> bool {
        if self.0.len() < o.0.len() {
            return self.0.iter().any(|(s, e)| o.hits(s, e));
        }
        let mut at = 0;
        o.0.iter().any(|(s, e)| {
            at = self.past(at, s);
            self.0.get(at).is_some_and(|(t, _)| t < e)
        })
    }
}

/// More locks than this of one statement are kept as a part.
const PART: usize = 1_000;

/// The locks of statements with very many, in order. It never changes, so a
/// thread can join several to one while the loop looks at them.
#[derive(Default, Debug)]
pub struct Part {
    exclusive: Sorted,
    shared: Sorted,
    bytes: usize,
}

impl Part {
    /// (A row it holds alone it need not hold with others as well: every
    /// INSERT looks at the rows it makes, and all was compared three times.)
    fn of(exclusive: Sorted, mut shared: Sorted) -> Part {
        let mut at = 0;
        shared.0.retain(|(s, e)| {
            at = exclusive.past(at, s);
            exclusive.0.get(at).is_none_or(|(t, f)| t > s || f < e)
        });
        Part { bytes: exclusive.bytes() + shared.bytes(), exclusive, shared }
    }

    pub fn join(parts: &[Arc<Part>]) -> Part {
        Part::of(Sorted::joined(parts.iter().map(|p| &p.exclusive)), Sorted::joined(parts.iter().map(|p| &p.shared)))
    }

    fn len(&self) -> usize {
        self.exclusive.0.len() + self.shared.0.len()
    }

    fn clash(&self, o: &Part) -> bool {
        self.exclusive.meets(&o.exclusive) || self.exclusive.meets(&o.shared) || self.shared.meets(&o.exclusive)
    }

    fn clash_few(&self, o: &Locks) -> bool {
        self.exclusive.meets_few(&o.exclusive) || self.exclusive.meets_few(&o.shared) || self.shared.meets_few(&o.exclusive)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if self.len() > MANY {
            free((std::mem::take(&mut self.exclusive), std::mem::take(&mut self.shared)));
        }
    }
}

/// What others hold, as SKIP LOCKED passes over it.
pub enum Held {
    Few(Ranges),
    /// (The shared ones too?)
    Part(Arc<Part>, bool),
}

impl Held {
    pub fn has(&self, k: &[u8]) -> bool {
        match self {
            Held::Few(r) => r.has(k),
            Held::Part(p, shared) => p.exclusive.has(k) || *shared && p.shared.has(k),
        }
    }
}

/// The first 32 bytes of a range's ends, as numbers. Two ranges that meet
/// meet here too; that two meet here says nothing when the keys are longer.
#[derive(Clone, Copy, Debug)]
struct Line {
    from: [u128; 2],
    to: [u128; 2],
    exclusive: bool,
}

impl Line {
    fn of(start: &[u8], end: &[u8], exclusive: bool) -> Line {
        let head = |k: &[u8]| {
            let mut b = [0; 32];
            let n = k.len().min(32);
            b[..n].copy_from_slice(&k[..n]);
            [0, 16].map(|i| u128::from_be_bytes(b[i..i + 16].try_into().unwrap()))
        };
        Line { from: head(start), to: head(end), exclusive }
    }
}

/// The ranges of `Locks` in one short list, for a first look: every statement
/// is put to every open transaction, and nearly all of them want other rows.
#[derive(Default, Debug)]
struct Outline {
    lines: Vec<Line>,
    /// More than `LINES` were added: it is not kept.
    past: bool,
}

const LINES: usize = 128;

impl Outline {
    fn add(&mut self, start: &[u8], end: &[u8], exclusive: bool) {
        if self.past {
            return;
        }
        if self.lines.len() == LINES {
            *self = Outline { lines: Vec::new(), past: true };
            return;
        }
        self.lines.push(Line::of(start, end, exclusive));
    }

    /// Surely no clash?
    fn apart(&self, o: &Outline) -> bool {
        !self.past && !o.past && self.lines.len() * o.lines.len() <= 1024
            && !self.lines.iter().any(|a| o.lines.iter().any(|b| (a.exclusive || b.exclusive) && a.from <= b.to && b.from <= a.to))
    }
}

#[derive(Default, Debug)]
pub struct Locks {
    exclusive: Ranges,
    shared: Ranges,
    /// Of these two, whatever was added (not of the parts).
    outline: Outline,
    pub bytes: usize,
    /// Those of statements that changed or read very many rows: put to the
    /// others one by one they held up the loop for half a second. A thread
    /// joins them (`to_join`), so there are few however many statements ran;
    /// the bool: one is at it.
    parts: Vec<(Arc<Part>, bool)>,
}

impl Locks {
    /// As `add` of each of them. (key range, exclusive?)
    pub fn of(all: impl Iterator<Item = (Vec<u8>, Vec<u8>, bool)>) -> Locks {
        let (exclusive, shared): (Vec<_>, Vec<_>) = all.filter(|(s, ..)| !s.starts_with(&[0, 0, 0, 0])).partition(|x| x.2);
        let of = |v: Vec<(Vec<u8>, Vec<u8>, bool)>| Sorted::of(v.into_iter().map(|(s, e, _)| (s, e)).collect());
        let mut p = Part::of(of(exclusive), of(shared));
        if p.len() > PART {
            return Locks { bytes: p.bytes, parts: vec![(Arc::new(p), false)], ..Default::default() };
        }
        let few = |s: &mut Sorted| Ranges(std::mem::take(&mut s.0).into_iter().collect());
        let mut outline = Outline::default();
        for (ranges, exclusive) in [(&p.exclusive, true), (&p.shared, false)] {
            ranges.0.iter().for_each(|(s, e)| outline.add(s, e, exclusive));
        }
        Locks { bytes: p.bytes, outline, exclusive: few(&mut p.exclusive), shared: few(&mut p.shared), parts: Vec::new() }
    }

    /// Three parts or more of about one size, for a thread to join: each lock
    /// is moved once for every time the whole has become three times as much.
    pub fn to_join(&mut self) -> Option<Vec<Arc<Part>>> {
        let size = |p: &Part| p.len().max(1).ilog2();
        let free = |x: &&mut (Arc<Part>, bool)| !x.1;
        let of = self.parts.iter().filter(|x| !x.1).map(|x| size(&x.0)).find(|&n| self.parts.iter().filter(|x| !x.1 && size(&x.0) == n).count() >= 3)?;
        Some(self.parts.iter_mut().filter(free).filter(|x| size(&x.0) == of).map(|x| {
            x.1 = true;
            x.0.clone()
        }).collect())
    }

    /// The thread is done with them (`new` None: it failed, they stay).
    pub fn joined(&mut self, old: &[Arc<Part>], new: Option<Arc<Part>>) {
        let of = |p: &Arc<Part>| old.iter().any(|o| Arc::ptr_eq(o, p));
        match new {
            None => self.parts.iter_mut().filter(|x| of(&x.0)).for_each(|x| x.1 = false),
            // (All or none: a transaction keeps its parts until it ends.)
            Some(new) if old.iter().all(|o| self.parts.iter().any(|x| Arc::ptr_eq(o, &x.0))) => {
                self.parts.retain(|x| !of(&x.0));
                self.bytes = (self.bytes + new.bytes).saturating_sub(old.iter().map(|p| p.bytes).sum());
                self.parts.push((new, false));
            }
            Some(_) => {}
        }
    }

    /// (The catalog and the counters, table 0, are not rows.)
    pub fn add(&mut self, start: &[u8], end: &[u8], exclusive: bool) {
        if !start.starts_with(&[0, 0, 0, 0]) {
            let more = if exclusive { &mut self.exclusive } else { &mut self.shared }.add(start.to_vec(), end.to_vec());
            if more > 0 {
                self.bytes += more;
                self.outline.add(start, end, exclusive);
            }
        }
    }

    #[cfg(test)]
    pub fn key(&mut self, k: &[u8], exclusive: bool) {
        let mut end = k.to_vec();
        end.push(0);
        self.add(k, &end, exclusive);
    }

    pub fn read(&mut self, seen: &Ranges, exclusive: bool) {
        seen.0.iter().for_each(|(s, e)| self.add(s, e, exclusive));
    }

    /// What another who wants a row (exclusively?) cannot have.
    pub fn in_the_way(&self, exclusive: bool) -> impl Iterator<Item = Held> + '_ {
        [Some(&self.exclusive), exclusive.then_some(&self.shared)].into_iter().flatten().filter(|r| !r.0.is_empty()).map(|r| Held::Few(r.clone()))
            .chain(self.parts.iter().map(move |(p, _)| Held::Part(p.clone(), exclusive)))
    }

    pub fn is_empty(&self) -> bool {
        self.exclusive.0.is_empty() && self.shared.0.is_empty() && self.parts.is_empty()
    }

    pub fn clash(&self, o: &Locks) -> bool {
        if self.parts.is_empty() && o.parts.is_empty() && self.outline.apart(&o.outline) {
            return false;
        }
        self.exclusive.meets(&o.exclusive) || self.exclusive.meets(&o.shared) || self.shared.meets(&o.exclusive)
            || self.parts.iter().any(|(p, _)| p.clash_few(o) || o.parts.iter().any(|(q, _)| p.clash(q)))
            || o.parts.iter().any(|(q, _)| q.clash_few(self))
    }

    pub fn absorb(&mut self, mut o: Locks) {
        for (p, _) in std::mem::take(&mut o.parts) {
            self.bytes += p.bytes;
            self.parts.push((p, false));
        }
        for (mut from, exclusive) in [(o.exclusive, true), (o.shared, false)] {
            for (s, e) in std::mem::take(&mut from.0) {
                self.add(&s, &e, exclusive);
            }
        }
    }
}

/// Would transaction `me` wait for itself, waiting for `want`? `blockers`:
/// the transactions in the way of a wish of another; `waits`: who waits,
/// and for what.
pub fn deadlock<'a>(me: u64, want: &'a Locks, waits: &[(u64, &'a Locks)], blockers: &dyn Fn(&Locks, u64) -> Vec<u64>) -> bool {
    let mut seen = vec![];
    let mut next = blockers(want, me);
    while let Some(b) = next.pop() {
        if b == me {
            return true;
        }
        if !seen.contains(&b) {
            seen.push(b);
            waits.iter().filter(|w| w.0 == b).for_each(|w| next.extend(blockers(w.1, b)));
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_join_and_meet() {
        let mut r = Ranges::default();
        for (s, e) in [("b", "d"), ("f", "h"), ("j", "k"), ("c", "g"), ("x", "x")] {
            r.add(s.into(), e.into());
        }
        assert_eq!(r.0.len(), 2);
        assert!(r.hits(b"a", b"c") && r.hits(b"e", b"f") && r.hits(b"g", b"z") && r.hits(b"j", b"jj"));
        assert!(!r.hits(b"a", b"b") && !r.hits(b"h", b"j") && !r.hits(b"k", b"z"));
    }

    /// A range noted between two others, touching both, is kept (review of
    /// 6d3689f); and any order of notes covers what a plain set does.
    #[test]
    fn a_noted_range_has_no_gap() {
        let mut r = Ranges::default();
        for (s, e) in [("a", "b"), ("z", "zz"), ("a", "z")] {
            r.note(s.as_bytes(), e.as_bytes());
        }
        assert!(r.has(b"m"));
        let mut x = 7u64;
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        for _ in 0..2_000 {
            let (mut r, mut plain) = (Ranges::default(), [false; 40]);
            for _ in 0..12 {
                let s = next(40);
                let e = (s + next(9)).min(40);
                r.note(&[s as u8], &[e as u8]);
                (s..e).for_each(|i| plain[i as usize] = true);
            }
            (0..40u8).for_each(|i| assert_eq!(r.has(&[i]), plain[i as usize], "{} in {:?}", i, r));
        }
    }

    /// The first look never misses a clash: keys that differ in their first
    /// bytes, after 32, and by their length; few and too many of them.
    #[test]
    fn a_first_look_misses_no_clash() {
        let mut x = 5u64;
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let (mut met, mut spared) = (0, 0);
        for round in 0..20_000 {
            let long = [0, 14, 30, 31, 40][next(5) as usize];
            let mut key = || {
                let mut k = vec![1, next(3) as u8];
                k.extend(std::iter::repeat_n(next(2) as u8 * 255, long));
                k.extend((0..next(3)).map(|_| next(3) as u8 * 127));
                k
            };
            let keys: Vec<Vec<u8>> = (0..24).map(|_| key()).collect();
            let mut make = |most: u64| {
                let mut l = Locks::default();
                for _ in 0..next(most) {
                    let (a, b) = (&keys[next(24) as usize], &keys[next(24) as usize]);
                    if next(3) == 0 { l.add(a.min(b), a.max(b), next(2) == 0) } else { l.key(a, next(2) == 0) }
                }
                l
            };
            let (a, b) = (make(if round % 50 == 0 { 300 } else { 6 }), make(4));
            let slow = |a: &Ranges, b: &Ranges| a.0.iter().any(|(s, e)| b.0.iter().any(|(t, f)| s < f && t < e));
            let clash = slow(&a.exclusive, &b.exclusive) || slow(&a.exclusive, &b.shared) || slow(&a.shared, &b.exclusive);
            assert_eq!((a.clash(&b), b.clash(&a)), (clash, clash), "round {round}: {a:?} {b:?}");
            assert!(!(clash && a.outline.apart(&b.outline)));
            let mut all = Locks::default();
            all.absorb(a);
            assert_eq!(all.clash(&b), clash, "round {round}");
            (met, spared) = (met + usize::from(clash), spared + usize::from(!clash && all.outline.apart(&b.outline)));
        }
        assert!(met > 1_000 && spared > 1_000, "{met} {spared}");
    }

    /// Made at once, kept in parts and compared in turns: the same as one by
    /// one and each with each.
    #[test]
    fn many_at_once_are_as_one_by_one() {
        let mut x = 11u64;
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let mut met = 0;
        for round in 0..3_000 {
            let mut make = |most: u64, len: u64| {
                let all: Vec<_> = (0..next(most)).map(|_| {
                    let s = next(60) as u8;
                    (vec![1, s], vec![1, s + next(len) as u8], next(2) == 0)
                }).collect();
                let mut one = Locks::default();
                all.iter().for_each(|(s, e, x)| one.add(s, e, *x));
                let at_once = Locks::of(all.into_iter());
                let alone = |(s, e): &(&Vec<u8>, &Vec<u8>)| !one.exclusive.0.iter().any(|(t, f)| t <= *s && e <= &f);
                assert_eq!((&one.exclusive.0, one.shared.0.iter().filter(alone).collect()), (&at_once.exclusive.0, at_once.shared.0.iter().collect::<Vec<_>>()), "round {round}");
                assert!(at_once.bytes <= one.bytes);
                (one, at_once)
            };
            let sets = [make(6, 4), make(12, 4), make(3, 4)];
            let part = |l: &Locks| {
                let of = |r: &Ranges| Sorted(r.0.iter().map(|(s, e)| (s.clone(), e.clone())).collect());
                Arc::new(Part::of(of(&l.exclusive), of(&l.shared)))
            };
            let slow = |a: &Ranges, b: &Ranges| a.0.iter().any(|(s, e)| b.0.iter().any(|(t, f)| s < f && t < e));
            let clash = |a: &Locks, b: &Locks| slow(&a.exclusive, &b.exclusive) || slow(&a.exclusive, &b.shared) || slow(&a.shared, &b.exclusive);
            let [(a, _), (b, b1), (c, _)] = &sets;
            let want = clash(a, b);
            // Each as few, as a part, or as both.
            let of_part = |l: &Locks| Locks { parts: vec![(part(l), false)], ..Default::default() };
            for (x, y) in [(a, b1), (a, &of_part(b)), (&of_part(a), b), (&of_part(a), &of_part(b))] {
                assert_eq!((x.clash(y), y.clash(x)), (want, want), "round {round}: {a:?} {b:?}");
            }
            // Joined by a thread or not yet: the same, and as one by one.
            let mut all = Locks { parts: [a, b, c].map(|l| (part(l), false)).into(), ..Default::default() };
            let old: Vec<_> = all.parts.iter().map(|x| x.0.clone()).collect();
            let mut one = Locks::default();
            for l in [a, b, c] {
                l.exclusive.0.iter().for_each(|(s, e)| one.add(s, e, true));
                l.shared.0.iter().for_each(|(s, e)| one.add(s, e, false));
            }
            let (d, _) = make(4, 4);
            assert_eq!(all.clash(&d), clash(&one, &d), "round {round}");
            all.joined(&old, Some(Arc::new(Part::join(&old))));
            assert_eq!(all.parts.len(), 1);
            let p = &all.parts[0].0;
            // (Of a shared one, what is held alone as well may be left out: every
            // key is asked for below.)
            assert_eq!(&p.exclusive, &part(&one).exclusive, "round {round}");
            assert_eq!(all.clash(&d), clash(&one, &d), "round {round}");
            for k in 0..64u8 {
                let has = |l: &Locks, x| l.in_the_way(x).any(|h| h.has(&[1, k]));
                assert_eq!((has(&all, true), has(&all, false)), (one.exclusive.has(&[1, k]) || one.shared.has(&[1, k]), one.exclusive.has(&[1, k])), "round {round} {k}");
            }
            met += usize::from(want);
        }
        assert!(met > 300 && met < 2_700, "{met}");
    }

    /// However many statements ran, few parts: each lock moved a few times,
    /// and all still held while threads are at it or fail.
    #[test]
    fn the_parts_stay_few() {
        let (mut l, mut moved, mut most, mut away) = (Locks::default(), 0, 0, Vec::new());
        let of = |i: u32| Locks::of((0..2_000u32).map(move |k| {
            let s = [&[1][..], &(k.wrapping_mul(2_654_435_761).wrapping_add(i.wrapping_mul(40_503)) >> 4).to_be_bytes(), &i.to_be_bytes()].concat();
            (s.clone(), [&s[..], &[0]].concat(), k % 2 == 0)
        }));
        for i in 0..400 {
            l.absorb(of(i));
            while let Some(old) = l.to_join() {
                away.push((i, old));
            }
            // (Each comes back after two more statements; the first fails once.)
            while away.first().is_some_and(|a| a.0 + 2 <= i) {
                let (at, old) = away.remove(0);
                let new = (at != 2).then(|| Arc::new(Part::join(&old)));
                moved += new.as_ref().map_or(0, |p| p.len());
                l.joined(&old, new);
            }
            most = most.max(l.parts.len());
            assert!(l.clash(&of(i)) && l.clash(&of(i / 2)) && !l.clash(&of(i + 1)), "{i}");
        }
        assert!(most <= 20, "{most} parts");
        assert!(moved <= 400 * 2_000 * 6, "{moved} moved");
        assert_eq!(l.parts.iter().map(|p| p.0.len()).sum::<usize>(), 800_000);
        assert_eq!(l.bytes, l.parts.iter().map(|p| p.0.bytes).sum());
        // One that ended meanwhile: what comes back is for nobody.
        let old = vec![Arc::new(Part::default())];
        l.joined(&old, Some(Arc::new(Part::default())));
        assert_eq!(l.parts.iter().map(|p| p.0.len()).sum::<usize>(), 800_000);
    }

    #[test]
    fn who_waits_for_whom() {
        let lock = |k: &str, x: bool| {
            let mut l = Locks::default();
            l.key(k.as_bytes(), x);
            l
        };
        assert!(!lock("a", false).clash(&lock("a", false)));
        assert!(lock("a", true).clash(&lock("a", false)) && lock("a", false).clash(&lock("a", true)));
        assert!(!lock("a", true).clash(&lock("ab", true)));
        assert!(lock("\0\0\0\0A", true).is_empty());
        // 1 holds a and wants b; 2 holds b and wants c; 3 holds c.
        let held = [(1u64, lock("a", true)), (2, lock("b", true)), (3, lock("c", true))];
        let blockers = |w: &Locks, me: u64| held.iter().filter(|h| h.0 != me && h.1.clash(w)).map(|h| h.0).collect::<Vec<_>>();
        let (b, c, a) = (lock("b", true), lock("c", true), lock("a", true));
        assert!(!deadlock(3, &lock("z", true), &[(1, &b), (2, &c)], &blockers));
        assert!(deadlock(3, &a, &[(1, &b), (2, &c)], &blockers));
    }
}
