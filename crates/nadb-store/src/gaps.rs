//! Stretches of keys known to hold no live row.
//!
//! A deleted row stays as a delete marker until a compaction, and an index
//! entry of a row that changed too. A queue asks for its first open job and
//! walks over the markers of every job done so far, each time (P259). A read
//! that has walked over many notes the stretch here; later reads step over it.
//!
//! What is noted is true of every version from the one it was seen at: a put
//! cuts it at its key before the row can be seen. So that a read which began
//! earlier notes nothing that a put has made wrong since, the latest puts are
//! kept while this is in use (`armed`). Until a read has met such a stretch
//! nothing is, and a write costs a look at a flag.

use crate::table::Version;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;

/// Markers in a row that are worth a note.
const RUN: usize = if cfg!(test) { 3 } else { 64 };
/// How often a read looks for a note, in markers.
const LOOK: usize = if cfg!(test) { 2 } else { 16 };
/// Puts that are kept, and notes.
const KEPT: usize = if cfg!(test) { 40 } else { 4096 };
/// Puts without a use of any note, after which this rests again.
const IDLE: usize = 200_000;
/// Two notes side by side become one when both are this much older than the
/// newest: reads that began before that would lose them.
const OLD: Version = if cfg!(test) { 3 } else { 256 };

#[derive(Default)]
pub struct Gaps {
    /// A read met such a stretch.
    wanted: AtomicBool,
    armed: AtomicBool,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    /// Every put above this version is in `puts`.
    floor: Version,
    puts: VecDeque<(Version, Vec<u8>)>,
    /// First key → (end, seen at).
    gaps: BTreeMap<Vec<u8>, (Vec<u8>, Version)>,
    idle: usize,
    #[cfg(test)]
    hops: usize,
    #[cfg(test)]
    put_searches: usize,
}

fn after(k: &[u8]) -> Vec<u8> {
    [k, &[0]].concat()
}

impl Gaps {
    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Start, if a read asked for it; every write so far is at or below
    /// `applied`, and none is under way.
    pub fn arm(&self, applied: Version) {
        if self.wanted.load(Relaxed) && !self.armed.load(Relaxed) {
            *self.known() = Known { floor: applied, ..Default::default() };
            self.armed.store(true, Relaxed);
        }
    }

    /// A row is written at `ver`, which no read sees yet.
    pub fn put(&self, key: &[u8], ver: Version) {
        if !self.armed.load(Relaxed) {
            return;
        }
        let mut k = self.known();
        k.idle += 1;
        if k.idle > IDLE {
            *k = Known::default();
            self.wanted.store(false, Relaxed);
            self.armed.store(false, Relaxed);
            return;
        }
        k.puts.push_back((ver, key.to_vec()));
        if k.puts.len() > KEPT {
            k.floor = k.puts.pop_front().map_or(k.floor, |p| p.0);
        }
        if let Some((lo, (hi, at))) = k.over(key) {
            k.gaps.remove(&lo);
            if lo.as_slice() < key {
                k.gaps.insert(lo, (key.to_vec(), at));
            }
            let rest = after(key);
            if rest < hi {
                k.gaps.insert(rest, (hi, at));
            }
        }
    }

    /// Nothing in [lo, hi) is live at `at`. True if the note was accepted.
    fn note(&self, lo: &[u8], hi: &[u8], at: Version) -> bool {
        if !self.armed.load(Relaxed) {
            self.wanted.store(true, Relaxed);
            return false;
        }
        let mut k = self.known();
        if at < k.floor {
            return false;
        }
        #[cfg(test)]
        {
            k.put_searches += 1;
        }
        if k.puts.iter().any(|(v, p)| *v > at && p.as_slice() >= lo && p.as_slice() < hi) {
            return false;
        }
        k.idle = 0;
        if k.gaps.len() >= KEPT {
            k.gaps.clear();
        }
        // What is noted already stays: older reads can use it.
        let mut from = k.over(lo).map_or(lo.to_vec(), |(_, (end, _))| end);
        let there: Vec<_> = k.gaps.range(lo.to_vec()..hi.to_vec()).map(|(a, (b, _))| (a.clone(), b.clone())).collect();
        for (a, b) in there.into_iter().chain([(hi.to_vec(), hi.to_vec())]) {
            if from < a {
                k.gaps.insert(from.clone(), (a, at));
            }
            from = from.max(b);
        }
        // Make one of old neighbours.
        let near: Vec<_> = k.gaps.range(..hi.to_vec()).rev().take(32).map(|(a, (b, v))| (a.clone(), b.clone(), *v)).collect();
        let mut last: Option<(Vec<u8>, Vec<u8>, Version)> = None;
        for (a, b, v) in near {
            match last.take() {
                Some((c, d, w)) if b == c && v.max(w) + OLD <= at => {
                    k.gaps.remove(&c);
                    k.gaps.insert(a.clone(), (d.clone(), v.max(w)));
                    last = Some((a, d, v.max(w)));
                }
                _ => last = Some((a, b, v)),
            }
        }
        true
    }

    /// The empty interval containing `key` at `at`, extended in the read direction.
    fn past(&self, key: &[u8], at: Version, back: bool) -> Option<(Vec<u8>, Vec<u8>)> {
        if !self.armed.load(Relaxed) {
            return None;
        }
        let mut k = self.known();
        let (mut lo, (mut hi, _)) = k.over(key).filter(|g| g.1 .1 <= at)?;
        if back {
            while let Some((a, _)) = k.gaps.range(..lo.clone()).next_back().filter(|(_, (b, v))| *b == lo && *v <= at) {
                lo = a.clone();
            }
        } else {
            while let Some((b, _)) = k.gaps.get(&hi).filter(|g| g.1 <= at) {
                hi = b.clone();
            }
        }
        k.idle = 0;
        #[cfg(test)]
        {
            k.hops += 1;
        }
        Some((lo, hi))
    }

    #[cfg(test)]
    pub fn put_searches(&self) -> usize {
        self.known().put_searches
    }

    #[cfg(test)]
    pub fn hops(&self) -> usize {
        self.known().hops
    }
}

impl Known {
    /// The note that `key` is in.
    fn over(&self, key: &[u8]) -> Option<(Vec<u8>, (Vec<u8>, Version))> {
        self.gaps.range::<[u8], _>((std::ops::Bound::Unbounded, std::ops::Bound::Included(key))).next_back().filter(|(_, (hi, _))| hi.as_slice() > key).map(|(a, b)| (a.clone(), b.clone()))
    }
}

/// One read's way through the keys, up or (`back`) down.
pub struct Walk {
    gaps: std::sync::Arc<Gaps>,
    at: Version,
    back: bool,
    /// Nothing is live from here to the key the read is at.
    from: Option<Vec<u8>>,
    dead: usize,
    /// After a refusal, keep jumping but stop searching recent puts
    /// under the lock at every gap a newer write cut in two.
    may_note: bool,
}

impl Walk {
    /// `from`: where the read starts (going back: the key it stays below).
    pub fn new(gaps: &std::sync::Arc<Gaps>, at: Version, from: &[u8], back: bool) -> Walk {
        Walk { gaps: gaps.clone(), at, back, from: Some(from.to_vec()), dead: 0, may_note: true }
    }

    fn note(&mut self, to: &[u8]) {
        let Some(from) = self.from.as_deref() else { return };
        let (lo, hi) = if self.back { (to, from) } else { (from, to) };
        if self.may_note && lo < hi {
            self.may_note = self.gaps.note(lo, hi, self.at);
        }
    }

    /// The read is at a live row.
    #[inline]
    pub fn live(&mut self, key: &[u8]) {
        if self.from.is_some() {
            if self.dead >= RUN {
                self.note(&if self.back { after(key) } else { key.to_vec() });
            }
            (self.from, self.dead) = (None, 0);
        }
    }

    /// The read is at a delete marker. Some: go on from there (going back:
    /// below it).
    pub fn dead(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        if self.from.is_none() {
            self.from = Some(if self.back { after(key) } else { key.to_vec() });
        }
        self.dead += 1;
        if self.dead % LOOK != 0 {
            return None;
        }
        let (lo, hi) = self.gaps.past(key, self.at, self.back)?;
        // A few deletes can join two long gaps. If we forget them at
        // each jump because we saw fewer than RUN, every later read
        // has to seek all its sources again for each separate gap.
        let (near, to) = if self.back { (hi, lo) } else { (lo, hi) };
        self.note(&near);
        (self.from, self.dead) = (Some(to.clone()), 0);
        Some(to)
    }

    /// The read came to its end: no live row before `end`.
    pub fn end(&mut self, end: &[u8]) {
        if self.dead >= RUN {
            self.note(end);
        }
        (self.from, self.dead) = (None, 0);
    }
}
