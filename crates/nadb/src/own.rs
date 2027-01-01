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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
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
        let few = 2 * std::thread::available_parallelism().map_or(2, usize::from).max(2);
        Shelf { turns: Turns::new(few, few.max(MANY)), ready: Mutex::new(None), line, querying }
    }

    /// Wait for a turn to run a statement that came at `came`. None: not in
    /// time.
    pub fn turn(&self, came: Instant, due: Option<Instant>) -> Option<Turn<'_>> {
        let limit = crate::quick::TIME;
        let wait = due.map_or(limit, |t| t.saturating_duration_since(Instant::now()).min(limit));
        self.turns.enter(came, wait)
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

/// So many turns at once while the loop gets a CPU when it needs one. (With
/// few, a machine where other programs run too gives this one less CPU.)
const MANY: usize = 16;
/// The fewest, when the loop waits for a CPU so many parts of 1,000.
const WAITS: usize = 500;

/// Connections that read take turns. Otherwise a hundred runnable threads
/// compete with the loop and the workers it just woke. The statement that
/// came first goes first, also one that the loop gave back to its
/// connection: it waited before. The loop and the workers never wait here.
#[derive(Default)]
struct Queue {
    running: usize,
    /// By the time they came.
    waiting: VecDeque<Arc<Waiter>>,
}

impl Queue {
    /// The next one, if one may run; it counts as running from now on.
    fn next(&mut self, most: usize) -> Option<Arc<Waiter>> {
        if self.running >= most {
            return None;
        }
        let next = self.waiting.pop_front()?;
        self.running += 1;
        // Under the same lock as timeout and removal. Nobody else can claim
        // the place, even if the recipient wakes late.
        next.ready.store(true, Release);
        Some(next)
    }
}

struct Turns {
    few: usize,
    many: usize,
    queue: Mutex<Queue>,
}

struct Waiter {
    came: Instant,
    ready: AtomicBool,
    thread: std::thread::Thread,
}

pub struct Turn<'a>(&'a Turns);

impl Turns {
    fn new(few: usize, many: usize) -> Self {
        Self { few, many, queue: Mutex::default() }
    }

    /// How many may run now: fewer, the longer the loop waits for a CPU.
    fn most(&self, waits: usize) -> usize {
        self.many - (self.many - self.few) * waits.min(WAITS) / WAITS
    }

    fn now(&self) -> usize {
        self.most(crate::sysinfo::LOOP_WAITS.load(Relaxed) as usize)
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn enter(&self, came: Instant, limit: Duration) -> Option<Turn<'_>> {
        let most = self.now();
        let mut q = self.queue();
        if q.running < most && q.waiting.is_empty() {
            q.running += 1;
            return Some(Turn(self));
        }
        let mine = Arc::new(Waiter { came, ready: AtomicBool::new(false), thread: std::thread::current() });
        let at = q.waiting.iter().rposition(|w| w.came <= came).map_or(0, |i| i + 1);
        q.waiting.insert(at, mine.clone());
        // (More may run than when the last one ended.)
        let next = q.next(most);
        drop(q);
        if let Some(next) = next {
            next.thread.unpark();
        }
        // A hand-off lets the next connection go straight to work without
        // competing for the queue lock a second time. A wake can be spurious.
        let start = Instant::now();
        while !mine.ready.load(Acquire) {
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                let mut q = self.queue();
                if !mine.ready.load(Acquire) {
                    q.waiting.retain(|w| !Arc::ptr_eq(w, &mine));
                    return None;
                }
                break;
            }
            std::thread::park_timeout(left);
        }
        Some(Turn(self))
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let most = self.0.now();
        let mut q = self.0.queue();
        q.running -= 1;
        let next = [q.next(most), q.next(most)];
        drop(q);
        for w in next.into_iter().flatten() {
            w.thread.unpark();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(10);

    fn until(f: impl Fn() -> bool) {
        let end = Instant::now() + LONG;
        while !f() {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
    }

    /// Whatever the order in which they ask: the oldest statement first, so
    /// none waits for one that came after it.
    #[test]
    fn the_statement_that_came_first_goes_first() {
        let turns = Turns::new(1, 1);
        let first = turns.enter(Instant::now(), Duration::ZERO).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let t0 = Instant::now();
        std::thread::scope(|scope| {
            for (n, id) in [2, 4, 1, 3].into_iter().enumerate() {
                let (tx, turns) = (tx.clone(), &turns);
                scope.spawn(move || {
                    let _turn = turns.enter(t0 + Duration::from_micros(id), LONG).unwrap();
                    tx.send(id).unwrap();
                });
                until(|| turns.queue().waiting.len() == n + 1);
            }
            drop(first);
            let order: Vec<_> = (0..4).map(|_| rx.recv_timeout(LONG).unwrap()).collect();
            assert_eq!(order, [1, 2, 3, 4]);
        });
    }

    /// One that gave up leaves no hole and keeps no place.
    #[test]
    fn a_timeout_leaves_the_others_their_turns() {
        let turns = Turns::new(1, 1);
        let first = turns.enter(Instant::now(), Duration::ZERO).unwrap();
        std::thread::scope(|scope| {
            let next = scope.spawn(|| turns.enter(Instant::now(), LONG).is_some());
            until(|| turns.queue().waiting.len() == 1);
            // (Older than the one that waits: it stood before it.)
            let began = Instant::now();
            assert!(turns.enter(began - LONG, Duration::from_millis(20)).is_none());
            assert!(began.elapsed() >= Duration::from_millis(20));
            assert_eq!(turns.queue().waiting.len(), 1);
            drop(first);
            assert!(next.join().unwrap());
        });
        assert_eq!(turns.queue().running, 0);
        let _last = turns.enter(Instant::now(), Duration::ZERO).unwrap();
        assert!(turns.enter(Instant::now(), Duration::ZERO).is_none());
    }

    #[test]
    fn fewer_run_while_the_loop_waits_for_a_cpu() {
        let turns = Turns::new(4, 16);
        assert_eq!([0, 250, 500, 1000].map(|w| turns.most(w)), [16, 10, 4, 4]);
        let same = Turns::new(24, 24);
        assert_eq!([0, 1000].map(|w| same.most(w)), [24, 24]);
        // More than may run: who ends makes room for nobody. Then for two.
        let now = Instant::now();
        let waiter = || Arc::new(Waiter { came: now, ready: AtomicBool::new(false), thread: std::thread::current() });
        let mut q = Queue { running: 4, waiting: (0..3).map(|_| waiter()).collect() };
        assert!(q.next(4).is_none() && q.waiting.len() == 3);
        assert!(q.next(6).is_some() && q.next(6).is_some() && q.next(6).is_none());
        assert_eq!((q.running, q.waiting.len()), (6, 1));
    }
}
