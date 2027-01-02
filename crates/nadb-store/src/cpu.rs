//! The CPU that long queries may use, all of them together: the machine's
//! CPUs less one, which stays free for the event loop, commits and short
//! statements. A thread that opted in (`Share`) takes a slot once its read
//! turns out long, and so does every thread helping it. Slots are given in
//! the order asked for, handed on every few hundred rows while others wait,
//! and never kept while waiting for another thread. Threads that did not opt
//! in (the event loop runs reads too) never wait here.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::Thread;

/// Rows a thread goes through, all its reads together (a join is many short
/// ones), before it counts as long and asks for a slot (an ordinary lookup
/// never does), and between looks at the queue: a few
/// milliseconds, as each hand-over costs a thread switch.
const LONG: usize = 512;
const TURN: usize = 4096;

struct Gate {
    /// Free slots and who waits. A freed slot goes straight to the first
    /// waiter, so slots are free only when nobody waits.
    state: Mutex<(usize, VecDeque<(Thread, Arc<AtomicBool>)>)>,
    waiting: AtomicUsize,
    /// Slots that are given back soon: a try has them (`within`).
    short: AtomicUsize,
}

impl Gate {
    fn new(slots: usize) -> Gate {
        Gate { state: Mutex::new((slots, VecDeque::new())), waiting: AtomicUsize::new(0), short: AtomicUsize::new(0) }
    }
    fn take(&self) {
        self.take_if(|_| true);
    }
    /// For a try: a slot that is free, or one that another try gives back
    /// soon. Else false. (Behind a long read its time would go by in line,
    /// and then the statement would stand there again.)
    fn take_soon(&self) -> bool {
        let got = self.take_if(|waiting| waiting < self.short.load(Relaxed));
        if got {
            self.short.fetch_add(1, Relaxed);
        }
        got
    }
    /// Would `take_soon` have one?
    fn soon(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.0 > 0 || s.1.len() < self.short.load(Relaxed)
    }
    /// `wait`: may it wait behind so many?
    fn take_if(&self, wait: impl FnOnce(usize) -> bool) -> bool {
        let mine = Arc::new(AtomicBool::new(false));
        {
            let mut s = self.state.lock().unwrap();
            if s.0 > 0 {
                s.0 -= 1;
                return true;
            }
            if !wait(s.1.len()) {
                return false;
            }
            s.1.push_back((std::thread::current(), mine.clone()));
            self.waiting.store(s.1.len(), Relaxed);
        }
        while !mine.load(Acquire) {
            std::thread::park();
        }
        true
    }
    fn give(&self) {
        let mut s = self.state.lock().unwrap();
        match s.1.pop_front() {
            Some((t, theirs)) => {
                self.waiting.store(s.1.len(), Relaxed);
                theirs.store(true, Release);
                t.unpark();
            }
            None => s.0 += 1,
        }
    }
}

static N: OnceLock<usize> = OnceLock::new();

/// How many threads may work on long queries at once.
pub fn slots() -> usize {
    *N.get_or_init(cores)
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1).max(1)
}

/// Keep to `n` slots, also where there is CPU for more. Counts only before
/// the first use.
pub fn at_most(n: usize) {
    let _ = N.set(cores().min(n));
}

fn gate() -> &'static Gate {
    static G: OnceLock<Gate> = OnceLock::new();
    G.get_or_init(|| Gate::new(slots()))
}

/// Would a try that needs a slot have one soon?
pub fn soon() -> bool {
    gate().soon()
}

/// Work on a large text that a client sent, with no wait in it: so many
/// threads at once. With one for each of 128 connections on four CPUs, a
/// short statement's thread waited up to 100 ms among them for its turn.
pub fn in_turn<T>(large: bool, work: impl FnOnce() -> T) -> T {
    static G: OnceLock<Gate> = OnceLock::new();
    struct Back(&'static Gate);
    impl Drop for Back {
        fn drop(&mut self) {
            self.0.give();
        }
    }
    let _back = large.then(|| {
        let g = G.get_or_init(|| Gate::new(slots()));
        g.take();
        Back(g)
    });
    work()
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Exempt,
    Idle,
    Running,
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::Exempt) };
    /// Its slot is one of a try.
    static SHORT: Cell<bool> = const { Cell::new(false) };
    /// Rows read since it joined.
    static ROWS: Cell<usize> = const { Cell::new(0) };
    /// Set by another thread: nobody waits for this one's work any more.
    static STOP: RefCell<Option<Stop>> = const { RefCell::new(None) };
    /// Rows this thread may still read (`within`).
    static LEFT: Cell<usize> = const { Cell::new(usize::MAX) };
    /// And bytes, of blocks and of values.
    static BYTES: Cell<usize> = const { Cell::new(usize::MAX) };
    /// The statement this thread works for.
    static TALLY: RefCell<Option<Arc<Tally>>> = const { RefCell::new(None) };
    /// This thread may not wait for the disk now (`no_wait`).
    static NO_WAIT: Cell<bool> = const { Cell::new(false) };
    /// Microseconds this thread waited for blocks of table files.
    static READ: Cell<u64> = const { Cell::new(0) };
    /// When the statement's reads must end (max_execution_time).
    static DUE: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

pub type Stop = Arc<AtomicBool>;

/// What a stopped read unwinds with, up to whoever caught the statement.
pub const STOPPED: &str = "Query execution was interrupted";

/// While this lives, the reads of this thread end once `stop` is set.
pub struct Stoppable(Option<Stop>);

pub fn stop_by(stop: Option<Stop>) -> Stoppable {
    Stoppable(STOP.replace(stop))
}

impl Drop for Stoppable {
    fn drop(&mut self) {
        STOP.set(self.0.take());
    }
}

/// For a thread that helps this one.
pub(crate) fn stopper() -> Option<Stop> {
    STOP.with_borrow(Clone::clone)
}

/// What one statement's reads took, all its threads together.
#[derive(Default, Debug)]
pub struct Tally {
    /// Blocks of table files it looked into, from the cache or not.
    pub visited: AtomicU64,
    /// Of these, read from files (the system may have had them in memory).
    pub read: AtomicU64,
    /// How long it waited for those.
    pub wait_us: AtomicU64,
    /// How long it stood in line, for a thread to run on and for a slot.
    pub line_us: AtomicU64,
    /// Rows of its answer (its runner sets it).
    pub rows: AtomicU64,
}

impl Tally {
    /// What another one counted too (not its rows).
    pub fn add(&self, o: &Tally) {
        for (to, n) in [(&self.visited, &o.visited), (&self.read, &o.read), (&self.wait_us, &o.wait_us), (&self.line_us, &o.line_us)] {
            to.fetch_add(n.load(Relaxed), Relaxed);
        }
    }
}

/// While this lives, what this thread reads counts for `tally`.
pub struct Tallied(Option<Arc<Tally>>);

pub fn tally_by(tally: Option<Arc<Tally>>) -> Tallied {
    Tallied(TALLY.replace(tally))
}

impl Drop for Tallied {
    fn drop(&mut self) {
        TALLY.set(self.0.take());
    }
}

/// For a thread that helps this one.
pub(crate) fn tally() -> Option<Arc<Tally>> {
    TALLY.with_borrow(Clone::clone)
}

pub(crate) fn visited() {
    TALLY.with_borrow(|t| t.as_ref().map(|t| t.visited.fetch_add(1, Relaxed)));
}

pub(crate) fn has_read(blocks: usize) {
    TALLY.with_borrow(|t| t.as_ref().map(|t| t.read.fetch_add(blocks as u64, Relaxed)));
}

/// How many blocks this thread's statement has looked into.
pub(crate) fn looked() -> Option<u64> {
    TALLY.with_borrow(|t| t.as_ref().map(|t| t.visited.load(Relaxed)))
}

/// What a read past its statement's time unwinds with (MySQL's 3024).
pub const TIMED_OUT: &str = "Query execution was interrupted, maximum statement execution time exceeded";

/// While this lives, the reads of this thread end at `due`.
pub struct Due(Option<std::time::Instant>);

pub fn due_by(due: Option<std::time::Instant>) -> Due {
    Due(DUE.replace(due))
}

impl Drop for Due {
    fn drop(&mut self) {
        DUE.set(self.0.take());
    }
}

/// For a thread that helps this one.
pub(crate) fn due() -> Option<std::time::Instant> {
    DUE.get()
}

/// While this lives the thread keeps to the shared CPU.
pub struct Share(());

impl Share {
    pub fn join() -> Share {
        STATE.set(State::Idle);
        ROWS.set(0);
        Share(())
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        pause();
        STATE.set(State::Exempt);
    }
}

pub(crate) fn shares() -> bool {
    STATE.get() != State::Exempt
}

/// This thread has a slot now, which others may be waiting for.
pub(crate) fn has_slot() -> bool {
    STATE.get() == State::Running
}

/// Wait for a slot, unless this thread has one or needs none.
pub(crate) fn run() {
    if STATE.get() == State::Idle {
        let began = std::time::Instant::now();
        gate().take();
        TALLY.with_borrow(|t| t.as_ref().map(|t| t.line_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed)));
        STATE.set(State::Running);
    }
}

/// Give the slot back: before waiting for anything.
pub(crate) fn pause() {
    if STATE.get() == State::Running {
        STATE.set(State::Idle);
        if SHORT.take() {
            gate().short.fetch_sub(1, Relaxed);
        }
        gate().give();
    }
}

/// This thread read `n` more rows. Once it has read many, and now and then
/// from there on: have a slot, and let the next in line go first.
pub fn rows(n: usize) {
    let left = LEFT.get();
    if left != usize::MAX {
        if left < n {
            too_long();
        }
        LEFT.set(left - n);
    }
    if STOP.with_borrow(|s| s.as_ref().is_some_and(|s| s.load(Relaxed))) {
        std::panic::resume_unwind(Box::new(STOPPED));
    }
    // (Only a statement with a limit looks at the clock.)
    if DUE.get().is_some_and(|d| std::time::Instant::now() >= d) {
        DUE.set(None);
        std::panic::resume_unwind(Box::new(TIMED_OUT));
    }
    if STATE.get() == State::Exempt {
        return;
    }
    let (had, has) = (ROWS.get(), ROWS.get() + n);
    ROWS.set(has);
    if (had < LONG && has >= LONG) || had / TURN != has / TURN {
        turn();
    }
}

/// What `within` stops a read with.
pub const TOO_LONG: &str = "it reads more rows than it may here";

/// This thread is about to read or copy a value or a block of `n` bytes.
pub(crate) fn bytes(n: usize) {
    let left = BYTES.get();
    if left != usize::MAX {
        if left < n {
            too_long();
        }
        BYTES.set(left - n);
    }
}

fn too_long() -> ! {
    LEFT.set(usize::MAX);
    BYTES.set(usize::MAX);
    std::panic::resume_unwind(Box::new(TOO_LONG))
}

/// `work`, which may read about `n` rows and `most` bytes: at more it unwinds
/// with TOO_LONG, before a value too large for that is read or copied.
pub fn within<T>(n: usize, most: usize, work: impl FnOnce() -> T) -> T {
    struct Whole;
    impl Drop for Whole {
        fn drop(&mut self) {
            LEFT.set(usize::MAX);
            BYTES.set(usize::MAX);
        }
    }
    let _whole = Whole;
    LEFT.set(n);
    BYTES.set(most);
    work()
}

/// What `no_wait` stops a read with.
pub const WOULD_WAIT: &str = "it has to wait for the disk";

/// `work`, which may not wait for the disk: where a block is neither in the
/// cache nor in the system's memory it unwinds with WOULD_WAIT.
pub fn no_wait<T>(work: impl FnOnce() -> T) -> T {
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            NO_WAIT.set(self.0);
        }
    }
    let _before = Before(NO_WAIT.replace(true));
    work()
}

pub(crate) fn may_wait() -> bool {
    !NO_WAIT.get()
}

pub(crate) fn would_wait() -> ! {
    std::panic::resume_unwind(Box::new(WOULD_WAIT))
}

/// How long this thread waited for blocks of table files since it asked
/// last, in microseconds.
pub fn read_us() -> u64 {
    READ.take()
}

/// `read`, one read of a table's file: its time counts for `read_us`.
pub(crate) fn reading<T>(read: impl FnOnce() -> T) -> T {
    let began = std::time::Instant::now();
    let r = read();
    let us = began.elapsed().as_micros() as u64;
    READ.set(READ.get() + us);
    TALLY.with_borrow(|t| t.as_ref().map(|t| t.wait_us.fetch_add(us, Relaxed)));
    r
}

/// A read of a range so long that threads share it.
pub(crate) fn long() {
    // (This thread would wait for the others, and they for the disk.)
    if NO_WAIT.get() {
        would_wait();
    }
    if LEFT.get() != usize::MAX {
        too_long();
    }
}

fn turn() {
    // (A try keeps its slot: it ends before others would have their turn.)
    if LEFT.get() != usize::MAX {
        if STATE.get() == State::Idle {
            if !gate().take_soon() {
                too_long();
            }
            SHORT.set(true);
            STATE.set(State::Running);
        }
        return;
    }
    if STATE.get() == State::Running && gate().waiting.load(Relaxed) > 0 {
        pause();
    }
    run();
}

/// `wait` blocks on another thread: without the slot, then with it again.
pub fn blocking<T>(wait: impl FnOnce() -> T) -> T {
    let had = STATE.get() == State::Running;
    pause();
    let r = wait();
    if had {
        run();
    }
    r
}

/// Reads in a row that the system would not do without waiting, and then did
/// at once: a file system that cannot tell what it has in memory.
static AT_ONCE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn cannot_tell() -> bool {
    // (One in 64 is tried all the same: a slow one ends it.)
    AT_ONCE.load(Relaxed) >= 256 && AT_ONCE.fetch_add(1, Relaxed) % 64 != 0
}

/// `read` waits for the disk: without the slot. It does not stand in line
/// again behind it, but as at its start after `LONG` more rows: a statement
/// that fetches a block for each row needs little CPU, and one place in the
/// line for each of them made 20 s of 0.5 s (review of af14b53).
pub(crate) fn from_disk<T>(read: impl FnOnce() -> T) -> T {
    pause();
    let began = std::time::Instant::now();
    let r = read();
    if began.elapsed().as_micros() < 20 {
        AT_ONCE.fetch_add(1, Relaxed);
    } else {
        AT_ONCE.store(0, Relaxed);
    }
    ROWS.set(0);
    r
}

/// Gives the slot back when dropped, also when unwinding.
pub(crate) struct PauseOnDrop;

impl Drop for PauseOnDrop {
    fn drop(&mut self) {
        pause();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gate_admits_so_many_and_in_order() {
        let g = Gate::new(2);
        let (now, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..2000 {
                        g.take();
                        peak.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                        now.fetch_sub(1, SeqCst);
                        g.give();
                    }
                });
            }
        });
        assert!(peak.into_inner() <= 2);
        assert_eq!(g.state.lock().unwrap().0, 2, "every slot came back");
        // First come, first served.
        g.take();
        g.take();
        let order = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for i in 0..5 {
                let (g, order) = (&g, &order);
                s.spawn(move || {
                    g.take();
                    order.lock().unwrap().push(i);
                    g.give();
                });
                while g.waiting.load(SeqCst) != i + 1 {
                    std::thread::yield_now();
                }
            }
            g.give();
        });
        assert_eq!(*order.lock().unwrap(), [0, 1, 2, 3, 4]);
    }

    /// A try does not stand in line behind a long read, and does behind
    /// another try.
    #[test]
    fn a_try_has_a_slot_soon_or_not_at_all() {
        let g = Gate::new(1);
        g.take();
        assert!(!g.soon() && !g.take_soon(), "a long read has it");
        g.give();
        assert!(g.soon() && g.take_soon());
        assert!(g.soon(), "behind a try");
        std::thread::scope(|s| {
            let next = s.spawn(|| g.take_soon());
            while g.waiting.load(SeqCst) != 1 {
                std::thread::yield_now();
            }
            assert!(!g.soon() && !g.take_soon(), "one waits already");
            g.short.fetch_sub(1, Relaxed);
            g.give();
            assert!(next.join().unwrap());
        });
        assert_eq!(g.short.load(Relaxed), 1);
    }

    /// ... and with no slot for it, it is given up before it has read much.
    #[test]
    fn a_try_beside_long_reads_is_given_up_at_once() {
        (0..slots()).for_each(|_| gate().take());
        let ended = std::panic::catch_unwind(|| {
            let _cpu = Share::join();
            within(8 * LONG, usize::MAX - 1, || rows(LONG));
        });
        (0..slots()).for_each(|_| gate().give());
        assert_eq!(*ended.unwrap_err().downcast::<&str>().unwrap(), TOO_LONG);
    }
}
