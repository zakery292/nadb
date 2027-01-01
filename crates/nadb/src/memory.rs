//! Leave room for the node and its answers before filling the block cache.
//! The size of a log, memtables and open transactions varies with the load,
//! so a startup calculation alone cannot keep a node below its limit.

use nadb_store::cache::global;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;

/// Allow 256 MiB for the rest of the server (about 215 MiB at rest in
/// the replacement test), the result and answer pools (the latter also
/// covers stream reservations) and an eighth of the cache
/// for its tables, spare buffers and allocator overhead. Small nodes can
/// run without a cache.
fn ceiling(limit: u64, pool: u64) -> u64 {
    limit.saturating_sub(256 * MIB + 2 * pool) / 9 * 8
}

/// Above 7/8, evict enough to aim for 3/4. Base this on what the cache
/// holds now, even when it is still filling.
fn pressure(limit: u64, rss: u64, used: u64) -> Option<u64> {
    (rss > limit - limit / 8).then(|| used.saturating_sub(rss - (limit - limit / 4)))
}

// Give repeated bursts time to show up. Even if reads immediately fill a
// step, it is at most a quarter of the gap from 3/4 to the 7/8 trigger.
// Growth raises the limit only. It never fetches blocks in the background.
// It goes on up to half of that gap: a cut aims for 3/4, so a cache that
// grew only below 3/4 stayed small for as long as the node was busy.
const QUIET: Duration = Duration::from_secs(120);
const STEP: Duration = Duration::from_secs(15);

struct Recovery {
    ceiling: u64,
    next: Option<Instant>,
}

impl Recovery {
    fn new(ceiling: u64) -> Self {
        Self { ceiling, next: None }
    }

    fn target(&mut self, now: Instant, limit: u64, rss: Option<u64>, cap: u64, used: impl FnOnce() -> u64) -> u64 {
        let Some(rss) = rss else {
            self.next = None;
            return cap;
        };
        if rss > limit - limit / 8 {
            self.next = None;
            return pressure(limit, rss, used()).unwrap_or(cap);
        }
        let step = self.ceiling.div_ceil(32);
        if rss.saturating_add(step) > limit - limit / 16 * 3 {
            self.next = None;
            return cap;
        }
        if cap >= self.ceiling || now < *self.next.get_or_insert(now + QUIET) {
            return cap;
        }
        // Do not catch up in one jump after a delayed sample.
        self.next = Some(now + STEP);
        cap.saturating_add(step).min(self.ceiling)
    }
}

fn reduce(bytes: u64) {
    let cache = global();
    let before = cache.capacity();
    if bytes < before {
        cache.set_capacity(bytes);
        eprintln!("nadb: leaving room for the rest of the node, block cache reduced from {} to {} MiB", before >> 20, bytes >> 20);
        if cache.evictions.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            hand_back();
        }
    }
}

/// How jemalloc begins: four arenas (each keeps free memory of its own; more
/// of them only held more), free pages go back after about a second, and a
/// thread of its own does that.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[export_name = "_rjem_malloc_conf"]
pub static SETTINGS: Option<&'static std::ffi::c_char> = {
    // Safety: a text that ends with a zero, for as long as the process runs.
    Some(unsafe { &*c"background_thread:true,narenas:4,dirty_decay_ms:1000,muzzy_decay_ms:0".as_ptr() })
};

/// Ask the allocator to give free pages back to the system at once. It keeps
/// what large answers and sorts have freed for about a second, which counts
/// as the node's memory. (jemalloc does it without the lock of the arena.)
fn hand_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::ptr::null_mut;
        // 4096: all arenas (MALLCTL_ARENAS_ALL).
        // Safety: a name that exists, nothing to read or write.
        let no = unsafe { tikv_jemalloc_sys::mallctl(c"arena.4096.purge".as_ptr(), null_mut(), null_mut(), null_mut(), 0) };
        debug_assert_eq!(no, 0);
    }
}

/// When the allocator may be asked again. It costs the system's time for each
/// page, so this stays within a twentieth of the time.
fn ask_again(done: Instant, took: Duration) -> Instant {
    done + (took * 19).max(Duration::from_secs(1))
}

// Adding up the allocator's figures takes locks in every arena. Sample
// away from the event loop, even when the cache has been turned off.
static ALLOCATOR: Mutex<Option<(usize, usize)>> = Mutex::new(None);

pub fn watch() {
    let Some(limit) = crate::limits::memory().map(|m| m as u64) else { return };
    reduce(ceiling(limit, crate::answer::budget() as u64));
    let mut recovery = Recovery::new(global().capacity());
    let mut growing = false;
    let mut ask = Instant::now();
    if let Err(e) = crate::limits::thread("memory", crate::server::SMALL_STACK, move || loop {
        let sample = allocator();
        *ALLOCATOR.lock().unwrap() = sample;
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(250));
            if recovery.ceiling == 0 { continue; }
            let cache = global();
            let cap = cache.capacity();
            let rss = crate::sysinfo::resident();
            let mut next = recovery.target(Instant::now(), limit, rss, cap, || cache.bytes());
            // The cache is given up only for memory that is really in use.
            if next < cap {
                let start = Instant::now();
                if start >= ask {
                    hand_back();
                    let (done, now) = (Instant::now(), crate::sysinfo::resident());
                    ask = ask_again(done, done - start);
                    next = recovery.target(done, limit, now, cap, || cache.bytes()).min(cap);
                    let back = rss.zip(now).map_or(0, |(before, now)| before.saturating_sub(now));
                    eprintln!("nadb: memory near its limit, {} MiB of free memory handed back in {} ms", back >> 20, (done - start).as_millis());
                }
            }
            if next < cap {
                reduce(next);
                growing = false;
            } else if next > cap {
                cache.set_capacity(next);
                if next == recovery.ceiling {
                    eprintln!("nadb: block cache restored to {} MiB", next >> 20);
                } else if !growing {
                    eprintln!("nadb: block cache growing from {} towards {} MiB", cap >> 20, recovery.ceiling >> 20);
                }
                growing = true;
            }
        }
    }) {
        eprintln!("nadb: cannot watch memory use: {e}");
        reduce(0);
    }
}

/// Bytes in use, and what the allocator holds in memory beside them.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn allocator() -> Option<(usize, usize)> {
    use std::ptr::{from_mut, null_mut};
    let mut now = 1u64;
    // Its figures are those of the last time this was set.
    // Safety: the name of a number of 64 bits, and its size.
    unsafe { tikv_jemalloc_sys::mallctl(c"epoch".as_ptr(), null_mut(), null_mut(), from_mut(&mut now).cast(), 8) };
    let read = |name: &std::ffi::CStr| {
        let (mut n, mut size) = (0usize, size_of::<usize>());
        // Safety: both names are of a size_t.
        (unsafe { tikv_jemalloc_sys::mallctl(name.as_ptr(), from_mut(&mut n).cast(), &mut size, null_mut(), 0) } == 0).then_some(n)
    };
    let used = read(c"stats.allocated")?;
    Some((used, read(c"stats.resident")?.saturating_sub(used)))
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn allocator() -> Option<(usize, usize)> { None }

pub fn json(transactions: usize, log: usize, answers: usize) -> String {
    let alloc = (*ALLOCATOR.lock().unwrap()).map_or_else(String::new, |(used, free)| {
        format!(r#""allocator_used":{used},"allocator_free":{free},"#)
    });
    let statements = nadb_sql::query::result_bytes();
    format!(r#"{{{alloc}"statements":{statements},"answers":{answers},"transactions":{transactions},"log":{log}}}"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_both_pools_and_shrink_before_the_limit() {
        assert_eq!(ceiling(256 * MIB, 32 * MIB), 0);
        assert!(ceiling(768 * MIB, 96 * MIB) < 285 * MIB);
        assert!(ceiling(4 << 30, 256 * MIB) >= 2 << 30);
        assert!(ceiling(8 << 30, 256 * MIB) >= 6 << 30);
        assert_eq!(pressure(1024, 896, 512), None);
        assert_eq!(pressure(1024, 960, 512), Some(320));
        assert_eq!(pressure(1024, 960, 128), Some(0));
    }

    #[test]
    fn free_memory_is_handed_back_before_the_cache_is_cut() {
        // The figures of the node that gave up its cache: 4 GiB, 3.5 in
        // use, 2 of them free but kept.
        let (limit, cap, start) = (4096 * MIB, 498 * MIB, Instant::now());
        let mut recovery = Recovery::new(2048 * MIB);
        assert!(recovery.target(start, limit, Some(3700 * MIB), cap, || cap) < cap);
        // Asked first, 1.7 are left, and the cache stays as it is.
        assert_eq!(recovery.target(start, limit, Some(1700 * MIB), cap, || cap), cap);
        // Really in use: the cache makes room.
        assert!(recovery.target(start, limit, Some(3650 * MIB), cap, || cap) < cap);
        // A slow answer of the allocator is asked for less often.
        assert_eq!(ask_again(start, Duration::from_millis(3)), start + Duration::from_secs(1));
        assert_eq!(ask_again(start, Duration::from_millis(400)), start + Duration::from_millis(7600));
    }

    #[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "alloc-trace")))]
    #[test]
    fn the_allocator_has_our_settings_and_counts() {
        let (mut n, mut size) = (0u32, 4);
        // Safety: a number of 32 bits, and its size.
        assert_eq!(unsafe { tikv_jemalloc_sys::mallctl(c"opt.narenas".as_ptr(), std::ptr::from_mut(&mut n).cast(), &mut size, std::ptr::null_mut(), 0) }, 0);
        assert_eq!(n, 4);
        let kept = vec![1u8; 200 << 20];
        assert!(allocator().unwrap().0 > kept.len());
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn the_allocator_gives_freed_pages_back() {
        // Small blocks on another thread's arena, every hundredth kept, so
        // that nothing at the top of the arena can be returned by itself.
        // (Looked at while all are there: the allocator gives back by itself
        // too, after a second, which a busy machine can take to free them.)
        let (kept, before) = std::thread::spawn(|| {
            let all: Vec<Vec<u8>> = (0..120_000).map(|_| vec![1u8; 2000]).collect();
            let before = crate::sysinfo::resident().unwrap();
            (all.into_iter().enumerate().filter(|(i, _)| i % 100 == 0).map(|(_, v)| v).collect::<Vec<_>>(), before)
        }).join().unwrap();
        hand_back();
        let after = crate::sysinfo::resident().unwrap();
        assert!(before > after + 100 * MIB, "{} MiB, then {}", before / MIB, after / MIB);
        assert_eq!(kept.len(), 1200);
    }

    #[test]
    fn restore_the_startup_capacity_after_one_burst() {
        let start = Instant::now();
        let max = 285 * MIB;
        let mut recovery = Recovery::new(max);
        let mut cap = recovery.target(start, 768 * MIB, Some(700 * MIB), max, || max);
        assert_eq!(cap, max - 124 * MIB);
        let mut changes = 0;
        for sec in 1..=900 {
            let next = recovery.target(start + Duration::from_secs(sec), 768 * MIB, Some(530 * MIB), cap, || cap);
            assert!((cap..=max).contains(&next));
            if next > cap {
                assert!(sec >= 120);
                assert!(next - cap <= max.div_ceil(32));
                changes += 1;
            }
            cap = next;
        }
        assert_eq!(cap, max);
        assert_eq!(changes, 14);
    }

    #[test]
    fn bursts_and_missing_samples_interrupt_recovery() {
        let start = Instant::now();
        let mut recovery = Recovery::new(320);
        let mut sample = |sec, rss, cap| recovery.target(start + Duration::from_secs(sec), 1024, rss, cap, || cap);
        assert_eq!(sample(0, Some(960), 128), 0);
        for sec in 1..=900 {
            let rss = if sec % 100 == 0 { Some(832) } else { Some(640) };
            assert_eq!(sample(sec, rss, 0), 0);
        }
        assert_eq!(sample(901, Some(640), 0), 0);
        assert_eq!(sample(1020, None, 0), 0);
        assert_eq!(sample(1021, Some(640), 0), 0);
        assert_eq!(sample(1140, Some(640), 0), 0);
        assert_eq!(sample(1141, Some(640), 0), 10);
        assert_eq!(sample(1155, Some(640), 10), 10);
        assert_eq!(sample(1156, Some(640), 10), 20);
        assert_eq!(sample(1600, Some(640), 20), 30);
        assert_eq!(sample(1601, Some(960), 30), 0);
        assert_eq!(sample(1616, Some(640), 0), 0);
    }

    #[test]
    fn a_cache_cut_to_three_quarters_grows_again() {
        // A busy node of 4 GiB: 1,200 MiB beside the cache. One burst.
        let (limit, max, start) = (4096 * MIB, 2048 * MIB, Instant::now());
        let mut recovery = Recovery::new(max);
        let mut cap = recovery.target(start, limit, Some(3700 * MIB), max, || max);
        assert_eq!(cap, max - 628 * MIB);
        // What is beside it then leaves it at 3/4, and it stayed there.
        let rest = 3072 * MIB - cap;
        for sec in 1..=3600 {
            let next = recovery.target(start + Duration::from_secs(sec), limit, Some(cap + rest), cap, || cap);
            assert!(next >= cap && next - cap <= 64 * MIB, "{} then {} MiB", cap / MIB, next / MIB);
            cap = next;
            // Half of the way to the next cut stays free for a burst.
            assert!(cap + rest <= limit / 16 * 13);
        }
        assert!(cap + rest > limit / 16 * 13 - 64 * MIB, "{} MiB", cap / MIB);
    }

    #[test]
    fn disabled_cache_stays_disabled() {
        let mut recovery = Recovery::new(0);
        let start = Instant::now();
        for sec in [0, 300, 600] {
            assert_eq!(recovery.target(start + Duration::from_secs(sec), 1024, Some(0), 0, || 0), 0);
        }
    }
}
