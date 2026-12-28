//! Threads nobody waits for.
//!
//! Dropping a `JoinHandle` calls pthread_detach. glibc's marks the thread as
//! detached and then reads the thread's own memory once more; a thread that
//! ends between the two frees that memory, and the process dies of SIGSEGV,
//! without a word in its log (seen once in glibc 2.39, a short read's helper
//! on a busy machine). So a thread started here does not end before its
//! handle is gone. Use these for every thread that may end while the node
//! runs, unless it is joined.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{Builder, Scope};

/// Made on the new thread itself: closures of threads that could not be
/// started are dropped by the starter, who must not wait for itself.
struct Stay(Arc<AtomicBool>);

impl Drop for Stay {
    fn drop(&mut self) {
        // (Two instructions of the starter, unless it lost its CPU there.)
        for n in 0u32.. {
            if self.0.load(Ordering::Acquire) {
                return;
            }
            match n {
                0..100 => std::hint::spin_loop(),
                100..200 => std::thread::yield_now(),
                _ => std::thread::sleep(std::time::Duration::from_micros(100)),
            }
        }
    }
}

/// Start `work` on a thread of its own and let go of it.
pub fn detached(b: Builder, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let gone = Arc::new(AtomicBool::new(false));
    let stay = gone.clone();
    let h = b.spawn(move || {
        let _stay = Stay(stay);
        work()
    })?;
    drop(h);
    gone.store(true, Ordering::Release);
    Ok(())
}

/// The same for a helper within a scope, which waits for its work.
pub fn helper<'s>(s: &'s Scope<'s, '_>, work: impl FnOnce() + Send + 's) -> io::Result<()> {
    let gone = Arc::new(AtomicBool::new(false));
    let stay = gone.clone();
    let h = Builder::new().spawn_scoped(s, move || {
        let _stay = Stay(stay);
        work()
    })?;
    drop(h);
    gone.store(true, Ordering::Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn many_short_ones_all_run() {
        static N: AtomicUsize = AtomicUsize::new(0);
        for _ in 0..500 {
            detached(Builder::new().stack_size(64 << 10), || {
                N.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        }
        let m = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..200 {
                helper(s, || {
                    m.fetch_add(1, Ordering::SeqCst);
                })
                .unwrap();
            }
        });
        assert_eq!(m.into_inner(), 200);
        while N.load(Ordering::SeqCst) < 500 {
            std::thread::yield_now();
        }
    }

    /// Neither one that cannot be started nor one that panics hangs anybody.
    #[test]
    fn not_started_or_panicking() {
        assert!(detached(Builder::new().stack_size(1 << 60), || ()).is_err());
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        detached(Builder::new(), move || {
            let _tx = tx;
            std::panic::resume_unwind(Box::new(1));
        })
        .unwrap();
        assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).is_err_and(|e| e == std::sync::mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    fn one_that_is_done_stays_until_its_handle_is_gone() {
        let gone = Arc::new(AtomicBool::new(false));
        let stay = gone.clone();
        let t = std::thread::spawn(move || drop(Stay(stay)));
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!t.is_finished());
        gone.store(true, Ordering::Release);
        t.join().unwrap();
    }
}
