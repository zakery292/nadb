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

#[derive(Default, Debug)]
pub struct Locks {
    exclusive: Ranges,
    shared: Ranges,
    pub bytes: usize,
}

impl Locks {
    /// (The catalog and the counters, table 0, are not rows.)
    pub fn add(&mut self, start: &[u8], end: &[u8], exclusive: bool) {
        if !start.starts_with(&[0, 0, 0, 0]) {
            self.bytes += if exclusive { &mut self.exclusive } else { &mut self.shared }.add(start.to_vec(), end.to_vec());
        }
    }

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
        [Some(&self.exclusive), exclusive.then_some(&self.shared)].into_iter().flatten().filter(|r| !r.0.is_empty()).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.exclusive.0.is_empty() && self.shared.0.is_empty()
    }

    pub fn clash(&self, o: &Locks) -> bool {
        self.exclusive.meets(&o.exclusive) || self.exclusive.meets(&o.shared) || self.shared.meets(&o.exclusive)
    }

    pub fn absorb(&mut self, o: Locks) {
        for (from, exclusive) in [(o.exclusive, true), (o.shared, false)] {
            for (s, e) in from.0 {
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
