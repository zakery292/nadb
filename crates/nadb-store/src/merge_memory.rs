//! A merge can keep a small page per input. All merges on the node share
//! the allowance. Large pages only live while advancing one input, never
//! across a yield to a consumer (which might itself start another merge).
use crate::{cache, cpu};
use std::sync::{Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

thread_local! {
    static MERGES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While this lives, its thread runs a compaction or sends a snapshot: what
/// it opens counts, and it waits for others that do the same.
pub struct Merging(bool);

pub fn merging() -> Merging {
    Merging(MERGES.replace(true))
}

impl Drop for Merging {
    fn drop(&mut self) {
        MERGES.set(self.0);
    }
}

struct Budget {
    kept: AtomicUsize,
    keep_limit: usize,
    working: Mutex<usize>,
    ready: Condvar,
    work_limit: usize,
}

impl Budget {
    fn new(bytes: usize) -> Self {
        Self {
            kept: AtomicUsize::new(0), keep_limit: bytes / 4,
            working: Mutex::new(0), ready: Condvar::new(), work_limit: bytes - bytes / 4,
        }
    }

    fn keep(&self, bytes: usize) -> Option<Kept<'_>> {
        self.kept.try_update(Relaxed, Relaxed, |used| {
            (bytes <= self.keep_limit.saturating_sub(used)).then(|| used + bytes)
        }).ok()?;
        Some(Kept(self, bytes))
    }

    // Independent of retained pages: even if all inputs have a page
    // pinned, the winner can advance. One oversized job runs alone.
    fn work(&self, bytes: usize) -> Working<'_> {
        let fits = |used| used == 0 || bytes <= self.work_limit.saturating_sub(used);
        let mut used = self.working.lock().unwrap();
        if fits(*used) {
            *used += bytes;
        } else {
            drop(used);
            if !cpu::may_wait() {
                cpu::would_wait();
            }
            return cpu::blocking(|| {
                let mut used = self.ready.wait_while(self.working.lock().unwrap(), |n| !fits(*n)).unwrap();
                *used += bytes;
                Working(self, bytes)
            });
        }
        Working(self, bytes)
    }
}

pub(super) struct Kept<'a>(&'a Budget, usize);
impl Drop for Kept<'_> {
    fn drop(&mut self) {
        self.0.kept.fetch_sub(self.1, Relaxed);
    }
}

pub(super) struct Working<'a>(&'a Budget, usize);
impl Drop for Working<'_> {
    fn drop(&mut self) {
        *self.0.working.lock().unwrap() -= self.1;
        self.0.ready.notify_all();
    }
}

fn budget() -> &'static Budget {
    static POOL: OnceLock<Budget> = OnceLock::new();
    POOL.get_or_init(|| Budget::new(cache::default_capacity() as usize))
}

pub(super) fn keep(bytes: usize) -> Option<Kept<'static>> {
    budget().keep(bytes)
}

// LZ4 match runs use at least one length byte per 255 decoded bytes.
// Include a copy of the value, offsets, and the packed input.
pub(super) fn block(disk: usize) -> Option<Working<'static>> {
    // The same iterator also serves SQL and the main loop. They never wait
    // for this, nor do they count.
    if !MERGES.get() {
        return None;
    }
    let decoded = disk.saturating_mul(256).min((64 << 20) + crate::table::BLOCK);
    let bytes = disk + 2 * decoded + 4 * crate::table::BLOCK;
    Some(budget().work(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_never_waits_for_merges() {
        {
            let _merging = merging();
            assert!(block(1 << 20).is_some());
        }
        let _all = budget().work(usize::MAX);
        assert!(block(1 << 20).is_none());
    }

    #[test]
    fn a_full_merge_pool_can_still_advance_and_an_oversize_read_runs_alone() {
        let pool = Budget::new(100);
        let kept = pool.keep(25).unwrap();
        assert!(pool.keep(1).is_none());
        let full = pool.work(75);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let alone = pool.work(200);
                assert_eq!(*pool.working.lock().unwrap(), 200);
                tx.send(()).unwrap();
                drop(alone);
            });
            assert!(rx.try_recv().is_err());
            drop(full);
            rx.recv().unwrap();
        });
        drop(kept);
        assert_eq!(pool.kept.load(Relaxed), 0);
        assert_eq!(*pool.working.lock().unwrap(), 0);
    }
}
