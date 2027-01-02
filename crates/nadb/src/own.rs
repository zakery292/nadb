//! A short SELECT that its own connection runs: no other thread is woken.
//!
//! A statement on this node's MySQL port went to the loop, from there to a
//! query thread and back to its connection: three threads woken for one
//! answer. With other programs on the same CPUs each of them waits for its
//! turn to run, and a SELECT of 0.1 ms of work took milliseconds.
//!
//! The loop leaves what such a read needs in a `Shelf`: a view of the last
//! applied state, its catalog and the term. A connection takes it, and then
//! looks whether this node still leads under a lease: the order of
//! docs/16-read-lease.md, 16.4. What is on the shelf is always the state that
//! the loop itself would read: it is taken away before an entry is applied,
//! before a client hears that its write is confirmed, and when files or the
//! catalog change. So a read that starts after an answer sees what the answer
//! told of.
//!
//! While reads come, the loop puts the new state there as soon as it has
//! applied a write, and does not wait for a read to ask for it.
//!
//! The read has the bounds of every try (quick.rs): rows, bytes, time. What
//! does not fit them goes to the loop, as if it had not been tried.

use crate::quick::Line;
use nadb_sql::catalog::Catalog;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a view lies on the shelf at most.
const KEPT: Duration = Duration::from_secs(1);

/// So old may be one whose reads the loop looks at again.
const NEAR: Duration = Duration::from_millis(4);

/// ... and for so long it is kept for the next one. With few connections it
/// would only make their writes dearer.
const LEFT: Duration = Duration::from_millis(8);

pub struct Ready {
    pub since: Instant,
    pub view: nadb_store::View,
    pub cat: Arc<Catalog>,
    /// The number of that catalog.
    pub gen: u64,
    /// The last entry that changed a table.
    pub tables_at: u64,
    /// The term this node led in when the view was the last state.
    pub term: u64,
    /// For how long a read may wait for a proof of that (microseconds).
    pub limit: u64,
}

pub struct Shelf {
    ready: Mutex<Option<Arc<Ready>>>,
    /// The last one that lay here, for who has what it read checked by the
    /// loop (server/ahead.rs): it need not be the newest.
    last: Mutex<Option<Arc<Ready>>>,
    /// The loop is busy enough for that (`ahead::Load`).
    pub loaded: AtomicBool,
    pub clashes: crate::quick::Clashes,
    /// A read came for it since the last one was put here.
    asked: AtomicBool,
    /// The line of reads, for a place among those that run.
    pub line: Arc<Line>,
    /// All reads asked for and not answered yet.
    pub querying: Arc<AtomicUsize>,
}

impl Shelf {
    pub fn new(line: Arc<Line>, querying: Arc<AtomicUsize>) -> Shelf {
        Shelf { ready: Mutex::new(None), last: Mutex::new(None), loaded: AtomicBool::new(crate::server::ahead::checking()), clashes: Default::default(), asked: AtomicBool::new(false), line, querying }
    }

    pub fn take(&self) -> Option<Arc<Ready>> {
        self.ready.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// For a read: what is here, if anything is.
    pub fn ask(&self) -> Option<Arc<Ready>> {
        if !self.asked.load(Ordering::Relaxed) {
            self.asked.store(true, Ordering::Relaxed);
        }
        self.take()
    }

    /// ... or what was here last. Never to answer from it as it is.
    ///
    /// A new one is asked for only when this one is not so new any more: what
    /// is written while a view is held is written beside it, and with a view
    /// for each write that was a sixth of the loop's work.
    pub fn near(&self) -> Option<Arc<Ready>> {
        let last = self.last.lock().unwrap_or_else(|p| p.into_inner()).clone();
        match &last {
            Some(r) if r.since.elapsed() < NEAR => last,
            _ => self.ask().or(last),
        }
    }

    /// Nothing is here and reads come: the loop puts the state it has just
    /// made. One that nobody asked for is the last until a read comes again.
    pub fn wants(&self) -> bool {
        self.asked.load(Ordering::Relaxed) && self.take().is_none()
    }

    /// (Only the loop puts and clears.)
    pub fn put(&self, r: Ready) {
        self.asked.store(false, Ordering::Relaxed);
        let r = Arc::new(r);
        let kept = self.loaded.load(Ordering::Relaxed).then(|| r.clone());
        let old = self.ready.lock().unwrap_or_else(|p| p.into_inner()).replace(r);
        let last = std::mem::replace(&mut *self.last.lock().unwrap_or_else(|p| p.into_inner()), kept);
        drop((old, last));
    }

    /// A node where nothing is written does not keep the files and memory of
    /// one moment for ever: the next read puts a new view here.
    pub fn expire(&self) {
        if self.take().is_some_and(|r| r.since.elapsed() >= KEPT) {
            self.clear();
        }
        drop(self.last.lock().unwrap_or_else(|p| p.into_inner()).take_if(|r| r.since.elapsed() >= KEPT));
    }

    /// The state goes on: nobody takes the old one from now on.
    pub fn clear(&self) {
        let old = self.ready.lock().unwrap_or_else(|p| p.into_inner()).take();
        let last = self.last.lock().unwrap_or_else(|p| p.into_inner()).take_if(|r| r.since.elapsed() >= LEFT);
        drop((old, last));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new state is put here for reads that come, and not for none.
    #[test]
    fn a_state_nobody_asked_for_is_the_last() {
        let dir = std::env::temp_dir().join(format!("nadb-shelf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = nadb_store::Store::open(&dir, nadb_store::Options::default()).unwrap();
        let ready = || Ready { since: Instant::now(), view: store.view(0).unwrap(), cat: Default::default(), gen: 0, tables_at: 0, term: 1, limit: 0 };
        let shelf = Shelf::new(Arc::default(), Arc::default());
        assert!(!shelf.wants());
        assert!(shelf.ask().is_none() && shelf.wants());
        shelf.put(ready());
        assert!(!shelf.wants());
        // Taken: the next state goes here too. Not taken: that was the last.
        assert!(shelf.ask().is_some() && !shelf.wants());
        shelf.clear();
        assert!(shelf.wants());
        shelf.put(ready());
        shelf.clear();
        assert!(!shelf.wants());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
