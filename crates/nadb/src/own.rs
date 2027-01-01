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
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::{Acquire, Release}};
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
    turns: Turns,
    ready: Mutex<Option<Arc<Ready>>>,
    /// The line of reads, for a place among those that run.
    pub line: Arc<Line>,
    /// All reads asked for and not answered yet.
    pub querying: Arc<AtomicUsize>,
}

impl Shelf {
    pub fn new(line: Arc<Line>, querying: Arc<AtomicUsize>) -> Shelf {
        // Allow a successor to wake while a connection finishes its reply.
        // CPU quotas round down, including a share between one and two CPUs.
        // The line's existing limit still applies to the reads themselves.
        let n = 2 * std::thread::available_parallelism().map_or(2, usize::from).max(2);
        Shelf { turns: Turns::new(n), ready: Mutex::new(None), line, querying }
    }

    pub fn turn(&self, due: Option<Instant>) -> Option<Turn<'_>> {
        let limit = crate::quick::TIME;
        let wait = due.map_or(limit, |t| t.saturating_duration_since(Instant::now()).min(limit));
        self.turns.enter(wait)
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

/// Let connections wait their turn before they take a view. Otherwise a
/// hundred runnable connection threads compete with the loop and the
/// workers it just woke. This queue is only for the connection shortcut.
/// The loop and the regular worker pool never wait here.
struct Queue {
    free: usize,
    waiting: VecDeque<Arc<Waiter>>,
}

struct Turns(Mutex<Queue>);

struct Waiter {
    ready: AtomicBool,
    thread: std::thread::Thread,
}

pub struct Turn<'a>(&'a Mutex<Queue>);

impl Turns {
    fn new(free: usize) -> Self {
        Self(Mutex::new(Queue { free, waiting: VecDeque::new() }))
    }

    fn enter(&self, limit: Duration) -> Option<Turn<'_>> {
        let mut q = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if q.free != 0 {
            q.free -= 1;
            return Some(Turn(&self.0));
        }
        let mine = Arc::new(Waiter { ready: AtomicBool::new(false), thread: std::thread::current() });
        q.waiting.push_back(mine.clone());
        drop(q);
        // A hand-off lets the next connection go straight to work without
        // competing for the queue lock a second time. A wake can be spurious.
        let start = Instant::now();
        while !mine.ready.load(Acquire) {
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                let mut q = self.0.lock().unwrap_or_else(|p| p.into_inner());
                if !mine.ready.load(Acquire) {
                    q.waiting.retain(|w| !Arc::ptr_eq(w, &mine));
                    return None;
                }
                break;
            }
            std::thread::park_timeout(left);
        }
        Some(Turn(&self.0))
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut q = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(next) = q.waiting.pop_front() {
            // Set ready under the same lock as timeout and removal. Nobody
            // else can claim the place, even if the recipient wakes late.
            next.ready.store(true, Release);
            drop(q);
            next.thread.unpark();
        } else {
            q.free += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_connections_take_turns_and_a_timeout_leaves_no_hole() {
        let turns = Turns::new(1);
        let first = turns.enter(Duration::ZERO).unwrap();
        let limit = Duration::from_secs(10);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for id in 1..=2 {
                let (tx, turns) = (tx.clone(), &turns);
                scope.spawn(move || {
                    let _turn = turns.enter(limit).unwrap();
                    tx.send(id).unwrap();
                });
                let end = Instant::now() + limit;
                while turns.0.lock().unwrap().waiting.len() != id {
                    assert!(Instant::now() < end);
                    std::thread::yield_now();
                }
                assert!(turns.enter(Duration::ZERO).is_none());
            }
            drop(first);
            assert_eq!(rx.recv_timeout(limit).unwrap(), 1);
            assert_eq!(rx.recv_timeout(limit).unwrap(), 2);
        });
        let _last = turns.enter(Duration::ZERO).unwrap();
        assert!(turns.enter(Duration::ZERO).is_none());
    }
}
