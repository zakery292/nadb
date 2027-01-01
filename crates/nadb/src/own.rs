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
//! The read has the bounds of every try (quick.rs): rows, bytes, time. What
//! does not fit them goes to the loop, as if it had not been tried.

use crate::quick::Line;
use nadb_sql::catalog::Catalog;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a view lies on the shelf at most.
const KEPT: Duration = Duration::from_secs(1);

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
    /// The line of reads, for a place among those that run.
    pub line: Arc<Line>,
    /// All reads asked for and not answered yet.
    pub querying: Arc<AtomicUsize>,
}

impl Shelf {
    pub fn new(line: Arc<Line>, querying: Arc<AtomicUsize>) -> Shelf {
        Shelf { ready: Mutex::new(None), line, querying }
    }

    pub fn take(&self) -> Option<Arc<Ready>> {
        self.ready.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// (Only the loop puts and clears.)
    pub fn put(&self, r: Ready) {
        let old = self.ready.lock().unwrap_or_else(|p| p.into_inner()).replace(Arc::new(r));
        drop(old);
    }

    /// A node where nothing is written does not keep the files and memory of
    /// one moment for ever: the next read puts a new view here.
    pub fn expire(&self) {
        if self.take().is_some_and(|r| r.since.elapsed() >= KEPT) {
            self.clear();
        }
    }

    /// The state goes on: nobody takes the old one from now on.
    pub fn clear(&self) {
        let old = self.ready.lock().unwrap_or_else(|p| p.into_inner()).take();
        drop(old);
    }
}
