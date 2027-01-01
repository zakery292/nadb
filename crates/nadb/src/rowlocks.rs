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
    /// The same as `add` of each: sorted and joined first, which for very
    /// many is ten times as quick.
    fn of(mut all: Vec<(Vec<u8>, Vec<u8>)>) -> Ranges {
        all.retain(|(s, e)| s < e);
        all.sort_unstable();
        let mut joined: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(all.len());
        for (s, e) in all {
            match joined.last_mut() {
                Some(last) if last.1 >= s => if e > last.1 { last.1 = e },
                _ => joined.push((s, e)),
            }
        }
        Ranges(joined.into_iter().collect())
    }

    fn bytes(&self) -> usize {
        self.0.iter().map(|(s, e)| s.len() + e.len() + 64).sum()
    }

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
        // In turns: each from where the other is, so that what lies apart
        // (other tables) is passed in one step, however much it is.
        let (mut a, mut b) = (self, o);
        let Some((mut s, mut e)) = a.0.first_key_value() else { return false };
        loop {
            if b.hits(s, e) {
                return true;
            }
            // (None of b meets [s, e): its next one begins at e or after.)
            let Some(next) = b.0.range::<[u8], _>((std::ops::Bound::Included(e.as_slice()), std::ops::Bound::Unbounded)).next() else { return false };
            (a, b) = (b, a);
            (s, e) = next;
        }
    }
}

#[derive(Default, Debug)]
pub struct Locks {
    exclusive: Ranges,
    shared: Ranges,
    pub bytes: usize,
    /// Those of statements that changed or read very many rows, as they
    /// came: one joined to the others held up the loop for half a second.
    large: Vec<Locks>,
}

impl Locks {
    /// As `add` of each of them. (key range, exclusive?)
    pub fn of(all: impl Iterator<Item = (Vec<u8>, Vec<u8>, bool)>) -> Locks {
        let (exclusive, shared): (Vec<_>, Vec<_>) = all.filter(|(s, ..)| !s.starts_with(&[0, 0, 0, 0])).partition(|x| x.2);
        let of = |v: Vec<(Vec<u8>, Vec<u8>, bool)>| Ranges::of(v.into_iter().map(|(s, e, _)| (s, e)).collect());
        let (exclusive, shared) = (of(exclusive), of(shared));
        Locks { bytes: exclusive.bytes() + shared.bytes(), exclusive, shared, large: Vec::new() }
    }

    fn all(&self) -> impl Iterator<Item = &Locks> {
        std::iter::once(self).chain(&self.large)
    }

    /// (The catalog and the counters, table 0, are not rows.)
    pub fn add(&mut self, start: &[u8], end: &[u8], exclusive: bool) {
        if !start.starts_with(&[0, 0, 0, 0]) {
            self.bytes += if exclusive { &mut self.exclusive } else { &mut self.shared }.add(start.to_vec(), end.to_vec());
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
    pub fn in_the_way(&self, exclusive: bool) -> impl Iterator<Item = Ranges> + '_ {
        self.all().flat_map(move |l| [Some(&l.exclusive), exclusive.then_some(&l.shared)]).flatten().filter(|r| !r.0.is_empty()).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.all().all(|l| l.exclusive.0.is_empty() && l.shared.0.is_empty())
    }

    pub fn clash(&self, o: &Locks) -> bool {
        self.all().any(|a| o.all().any(|b| a.exclusive.meets(&b.exclusive) || a.exclusive.meets(&b.shared) || a.shared.meets(&b.exclusive)))
    }

    pub fn absorb(&mut self, mut o: Locks) {
        for l in std::mem::take(&mut o.large) {
            self.absorb(l);
        }
        if o.exclusive.0.len() + o.shared.0.len() > 1_000 {
            self.bytes += o.bytes;
            return self.large.push(o);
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
                assert_eq!((&one.exclusive.0, &one.shared.0), (&at_once.exclusive.0, &at_once.shared.0), "round {round}");
                assert!(at_once.bytes <= one.bytes);
                (one, at_once)
            };
            let ((a, mut a1), (b, b1), (c, c1)) = (make(6, 4), make(12, 4), make(3, 4));
            let slow = |a: &Ranges, b: &Ranges| a.0.iter().any(|(s, e)| b.0.iter().any(|(t, f)| s < f && t < e));
            let clash = |a: &Locks, b: &Locks| slow(&a.exclusive, &b.exclusive) || slow(&a.exclusive, &b.shared) || slow(&a.shared, &b.exclusive);
            assert_eq!((a1.clash(&b1), b1.clash(&a1)), (clash(&a, &b), clash(&a, &b)), "round {round}: {a:?} {b:?}");
            a1.large.push(c1);
            assert_eq!((a1.clash(&b1), b1.clash(&a1)), (clash(&a, &b) || clash(&c, &b), clash(&a, &b) || clash(&c, &b)), "round {round}");
            assert_eq!(a1.is_empty(), a.is_empty() && c.is_empty());
            met += usize::from(clash(&a, &b));
        }
        assert!(met > 300 && met < 2_700, "{met}");
        // Many are kept as they came; few are joined.
        let mut l = Locks::default();
        l.absorb(Locks::of((0..5_000u32).map(|i| ([&[1][..], &i.to_be_bytes()].concat(), [&[1][..], &i.to_be_bytes(), &[0]].concat(), true))));
        l.absorb(Locks::of([(vec![9], vec![9, 0], true)].into_iter()));
        assert_eq!((l.large.len(), l.exclusive.0.len()), (1, 1));
        assert!(l.bytes > 5_000 * 64);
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
