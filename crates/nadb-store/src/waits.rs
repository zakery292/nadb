//! How long threads wait for the disk, for `GET /metrics`: how often and how
//! long, how many wait now, and since when the first of those does. Only what
//! goes to a file is timed; a block from the cache comes nowhere near this.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::Instant;

/// Upper ends, in microseconds. (50, 100 and 300 ms are ones the main loop is judged by.)
pub const ENDS: [u64; 15] = [50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 300_000, 1_000_000, 3_000_000, 10_000_000];

pub struct Histogram {
    /// One for each end, and one for what took longer.
    counts: [AtomicU64; ENDS.len() + 1],
    micros: AtomicU64,
}

impl Histogram {
    pub const fn new() -> Histogram {
        Histogram { counts: [const { AtomicU64::new(0) }; ENDS.len() + 1], micros: AtomicU64::new(0) }
    }

    pub fn add(&self, us: u64) {
        self.counts[ENDS.partition_point(|e| *e < us)].fetch_add(1, Relaxed);
        self.micros.fetch_add(us, Relaxed);
    }

    /// The counts, each for its own range, and all microseconds.
    pub fn read(&self) -> ([u64; ENDS.len() + 1], u64) {
        (std::array::from_fn(|i| self.counts[i].load(Relaxed)), self.micros.load(Relaxed))
    }
}

impl Default for Histogram {
    fn default() -> Self {
        Histogram::new()
    }
}

/// Places for those that wait now; past so many at once, some are not seen as waiting.
const PLACES: usize = 256;

pub struct Waits {
    pub took: Histogram,
    /// When each began (`now_us`), 0: free.
    since: [AtomicU64; PLACES],
}

/// Blocks of table files, for a thread that may wait for them.
pub static TABLE_READS: Waits = Waits::new();
/// The log made durable.
pub static LOG_SYNCS: Waits = Waits::new();
/// Table files made durable, a part at a time.
pub static TABLE_SYNCS: Waits = Waits::new();

/// Since the first look, never 0.
fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1
}

/// Where this thread begins to look for a free place.
fn first_place() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local!(static MINE: Cell<usize> = const { Cell::new(usize::MAX) });
    MINE.with(|m| {
        if m.get() == usize::MAX {
            m.set(NEXT.fetch_add(1, Relaxed) % PLACES);
        }
        m.get()
    })
}

struct Waiting<'a> {
    of: &'a Waits,
    place: Option<usize>,
    began: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.place {
            self.of.since[p].store(0, Relaxed);
        }
        self.of.took.add(now_us() - self.began);
    }
}

impl Waits {
    const fn new() -> Waits {
        Waits { took: Histogram::new(), since: [const { AtomicU64::new(0) }; PLACES] }
    }

    pub fn time<T>(&self, work: impl FnOnce() -> T) -> T {
        let (began, first) = (now_us(), first_place());
        let place = (first..first + 8).map(|p| p % PLACES).find(|&p| self.since[p].compare_exchange(0, began, Relaxed, Relaxed).is_ok());
        let _waiting = Waiting { of: self, place, began };
        work()
    }

    /// How many wait now, and for how many microseconds the first of them has.
    pub fn now(&self) -> (usize, u64) {
        let (mut n, mut first) = (0, u64::MAX);
        for s in self.since.iter().map(|s| s.load(Relaxed)).filter(|s| *s != 0) {
            (n, first) = (n + 1, first.min(s));
        }
        (n, if n == 0 { 0 } else { now_us().saturating_sub(first) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn each_goes_to_its_range() {
        let h = Histogram::new();
        for us in [0, 50, 51, 300_000, 300_001, 99_000_000] {
            h.add(us);
        }
        let (n, sum) = h.read();
        assert_eq!((n[0], n[1], n[11], n[12], n[15]), (2, 1, 1, 1, 1));
        assert_eq!((n.iter().sum::<u64>(), sum), (6, 99_600_102));
    }

    #[test]
    fn those_that_wait_are_seen_and_go() {
        static W: Waits = Waits::new();
        let (ready, go) = (std::sync::Barrier::new(4), std::sync::Barrier::new(4));
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| W.time(|| {
                    ready.wait();
                    go.wait();
                }));
            }
            ready.wait();
            std::thread::sleep(Duration::from_millis(20));
            let (n, first) = W.now();
            go.wait();
            assert!(n == 3 && first >= 20_000, "{n} wait, the first for {first} us");
        });
        assert_eq!(W.now(), (0, 0));
        // (One that ends by a panic waits no more either.)
        let _ = std::panic::catch_unwind(|| W.time(|| std::panic::resume_unwind(Box::new(1))));
        assert_eq!((W.now(), W.took.read().0.iter().sum::<u64>()), ((0, 0), 4));
    }
}
