//! The line of reads for a thread, and a read tried beside the long ones.
//! When all query threads are busy, a SELECT that comes then would wait for
//! one of them to end, even if it needs a millisecond. Two more threads try
//! what stands in line, within a few rows, bytes and milliseconds. If it ends
//! in those, that is its answer; else nothing of the try is left, and it has
//! its place in the line again. (Only what a second run cannot tell from a
//! first: nadb_sql's `light`.)

use nadb_sql::catalog::{Catalog, Reader};
use nadb_sql::eval::Ctx;
use nadb_sql::query::{stream, ResultSet};
use nadb_sql::exec::Session;
use nadb_sql::value::Value;
use nadb_store::cpu;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// One page of a table (1,000 rows): some reads take a whole one also for
/// `LIMIT 5`.
pub const ROWS: usize = 1024;
/// A few such reads fit into any node's memory.
const BYTES: usize = 4 << 20;
/// Longer than any CPU it needs for so many rows: with a slow disk it may
/// wait for a few blocks.
pub const TIME: Duration = Duration::from_millis(200);
/// Of the time gone by, one part in so many may go to tries that came to
/// nothing (CPU and waits for the disk): after one, there is none for so many
/// times what it took.
const WASTE: u32 = 100;
/// The same for tries on the connections' own threads, all together: there a
/// statement that did not fit is known again (`Longs`), so few come to nothing.
const WASTE_HERE: u32 = 4;
/// One that did not fit is not tried there again for so many times what the
/// try took, whatever its numbers and texts are.
const AGAIN: u32 = 500;
const LONGEST: Duration = Duration::from_secs(10);
const MOST_LONGS: usize = 256;
/// What was not used of that is kept for so long.
const SAVED: Duration = Duration::from_secs(2);
/// ... and no pause is longer, whatever one try took: short reads that come
/// in it wait for their turn.
const PAUSE: Duration = Duration::from_secs(2);

pub type Whole = Box<dyn FnOnce() + Send>;
/// What is left to do after a try, and what the try took for nothing.
pub type Left = (Whole, Duration);
/// Run it (false), or only try it: Some, if that was not all.
pub type Fresh = Box<dyn FnOnce(bool) -> Option<Left> + Send>;

/// First come, first served, by number; `fresh` was not tried yet.
#[derive(Default)]
struct Waiting {
    came: u64,
    whole: BTreeMap<u64, Whole>,
    fresh: BTreeMap<u64, Fresh>,
    /// No try before this moment.
    from: Option<Instant>,
    /// The same for tries on the connections' own threads.
    here: Option<Instant>,
    /// How many of these reads run now, on any thread but those of `try_next`.
    running: usize,
}

impl Waiting {
    /// A try came to nothing after `took`.
    fn wasted(&mut self, now: Instant, took: Duration) {
        let least = now.checked_sub(SAVED);
        self.from = Some((self.from.max(least).unwrap_or(now) + took * WASTE).min(now + PAUSE));
    }
}

#[derive(Default)]
pub struct Line {
    /// So many run at once (0: as many as threads come for them).
    most: usize,
    waiting: Mutex<Waiting>,
    any: Condvar,
    fresh: Condvar,
    longs: Longs,
}

/// A statement without its numbers and quoted texts, as a number. (What
/// slow.rs writes to the log is made of tokens: too slow for every read.)
fn shape(sql: &str) -> u64 {
    use std::hash::Hasher;
    let (mut h, b, mut i) = (std::collections::hash_map::DefaultHasher::new(), sql.as_bytes(), 0);
    let mut word = false;
    while i < b.len() {
        let c = b[i];
        i += 1;
        if c == b'\'' || c == b'"' {
            while i < b.len() && b[i] != c {
                i += 1 + (b[i] == b'\\') as usize;
            }
            i += 1;
        } else if !word && c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
        } else {
            word = c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
            h.write_u8(c);
            continue;
        }
        word = false;
        h.write_u8(b'?');
    }
    h.finish()
}

/// Shapes of statements that did not fit a try, and until when they are not
/// tried on their connections' threads.
#[derive(Default)]
struct Longs {
    any: std::sync::atomic::AtomicBool,
    until: Mutex<HashMap<u64, Instant>>,
}

impl Longs {
    fn has(&self, sql: &str) -> bool {
        if !self.any.load(Relaxed) {
            return false;
        }
        let (shape, now) = (shape(sql), Instant::now());
        self.until.lock().unwrap_or_else(|p| p.into_inner()).get(&shape).is_some_and(|t| *t > now)
    }

    fn add(&self, sql: &str, took: Duration) {
        let (shape, now) = (shape(sql), Instant::now());
        let mut all = self.until.lock().unwrap_or_else(|p| p.into_inner());
        if all.len() >= MOST_LONGS {
            all.retain(|_, t| *t > now);
            if all.len() >= MOST_LONGS {
                all.clear();
            }
        }
        all.insert(shape, now + (took * AGAIN).min(LONGEST));
        self.any.store(true, Relaxed);
    }
}

/// One of those that run: over when this is dropped.
pub struct Inside(Arc<Line>);

impl Inside {
    /// The wall deadline still ends a try. If the thread spent most of
    /// that interval off CPU, the failure says little about this shape.
    /// Charge the actual CPU and disk cost to the shared budget either way.
    pub fn failed(self, sql: &str, began: Instant, took: Duration) {
        if began.elapsed() >= TIME && took < TIME / 2 {
            self.0.pause_here(took);
        } else {
            self.0.wasted_here(sql, took);
        }
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        let waits = {
            let mut w = self.0.waiting.lock().unwrap_or_else(|p| p.into_inner());
            w.running -= 1;
            !w.whole.is_empty() || !w.fresh.is_empty()
        };
        if waits {
            self.0.any.notify_one();
        }
    }
}

impl Line {
    pub fn of(most: usize) -> Line {
        Line { most, ..Line::default() }
    }

    /// May a read run now on a thread that is none of the line's? Not before
    /// one that waits, nor beside as many as may run.
    pub fn enter(self: &Arc<Self>, sql: &str) -> Option<Inside> {
        if self.longs.has(sql) {
            return None;
        }
        let mut w = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        if w.running >= self.most || !w.whole.is_empty() || !w.fresh.is_empty() || w.here.is_some_and(|t| t > Instant::now()) {
            return None;
        }
        w.running += 1;
        Some(Inside(self.clone()))
    }

    /// A connection's own try of `sql` came to nothing after `took`.
    fn wasted_here(&self, sql: &str, took: Duration) {
        self.longs.add(sql, took);
        self.pause_here(took);
    }

    fn pause_here(&self, took: Duration) {
        let mut w = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        w.here = w.here.max(Some(Instant::now() + (took * WASTE_HERE).min(PAUSE)));
    }

    /// Wait for the next in line and run it. (Its end wakes nobody: this
    /// thread comes back for what waits.)
    pub fn work(&self) {
        struct Over<'a>(&'a Line);
        impl Drop for Over<'_> {
            fn drop(&mut self) {
                self.0.waiting.lock().unwrap_or_else(|p| p.into_inner()).running -= 1;
            }
        }
        let work = self.next();
        let _over = Over(self);
        work();
    }

    fn change(&self, f: impl FnOnce(&mut Waiting)) {
        f(&mut self.waiting.lock().unwrap_or_else(|p| p.into_inner()));
        self.any.notify_one();
    }

    pub fn put(&self, work: Whole) {
        self.change(|w| {
            w.came += 1;
            w.whole.insert(w.came, work);
        });
    }

    /// The same for one that may be tried before its turn.
    pub fn put_fresh(&self, work: Fresh) {
        let mut paused = false;
        self.change(|w| {
            w.came += 1;
            w.fresh.insert(w.came, work);
            paused = w.from.is_some_and(|t| t > Instant::now());
        });
        // (In a pause nobody looks; who made it wakes up at its end.)
        if !paused {
            self.fresh.notify_one();
        }
    }

    /// Wait for the next in line; it counts as running.
    fn next(&self) -> Whole {
        let mut w = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if self.most > 0 && w.running >= self.most {
                w = self.any.wait(w).unwrap_or_else(|p| p.into_inner());
                continue;
            }
            let (a, b) = (w.whole.keys().next(), w.fresh.keys().next());
            if b.is_some_and(|b| a.is_none_or(|a| b < a)) {
                let work = w.fresh.pop_first().unwrap().1;
                w.running += 1;
                return Box::new(move || drop(work(false)));
            }
            if let Some((_, work)) = w.whole.pop_first() {
                w.running += 1;
                return work;
            }
            w = self.any.wait(w).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Wait for the next that was not tried, and try it.
    pub fn try_next(&self) {
        let mut w = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        let (came, work) = loop {
            let pause = w.from.map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()));
            if !pause.is_zero() {
                w = self.fresh.wait_timeout(w, pause).unwrap_or_else(|p| p.into_inner()).0;
            } else if let Some(x) = w.fresh.pop_first() {
                break x;
            } else {
                w = self.fresh.wait(w).unwrap_or_else(|p| p.into_inner());
            }
        };
        drop(w);
        if let Some((left, took)) = work(true) {
            self.change(|w| {
                w.wasted(Instant::now(), took);
                w.whole.insert(came, left);
            });
        }
    }
}

/// What this thread has computed and waited for the disk since then. (Not the
/// time by the clock: with many threads on few CPUs that is many times what
/// the others lose.)
pub struct Spent(u64);

impl Spent {
    pub fn from_now() -> Spent {
        cpu::read_us();
        Spent(crate::server::thread_us())
    }
    pub fn so_far(&self) -> Duration {
        Duration::from_micros(crate::server::thread_us() - self.0 + cpu::read_us())
    }
}

/// `work`, a try of a statement that came at `asked`. None: it did not end
/// within the bounds, or with an error (which the run in its turn gives).
pub fn tried(asked: Instant, due: Option<Instant>, stop: &cpu::Stop, tally: Option<&cpu::Tally>, ctx: &mut Ctx, work: impl FnOnce(&mut Ctx) -> Option<ResultSet>) -> Option<ResultSet> {
    let began = Instant::now();
    let end = due.map_or(began + TIME, |d| d.min(began + TIME));
    (ctx.more.due, ctx.more.stop) = (Some(end), Some(stop.clone()));
    let own = Arc::new(cpu::Tally::default());
    let found = {
        let _stop = cpu::stop_by(Some(stop.clone()));
        let _tally = cpu::tally_by(Some(own.clone()));
        let _due = cpu::due_by(Some(end));
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cpu::within(ROWS, BYTES, || work(ctx)))).ok()??
    };
    if let Some(t) = tally {
        own.line_us.fetch_add((began - asked).as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        t.add(&own);
    }
    Some(found)
}

/// The rows of a read that would be streamed: it stops at its LIMIT, where
/// the others read pages of 1,000 rows.
#[derive(Default)]
struct Kept(Option<Vec<Vec<Value>>>);

impl stream::Sink for Kept {
    fn fields(&mut self, _: &ResultSet) -> Result<(), String> {
        self.0 = Some(Vec::new());
        Ok(())
    }
    fn row(&mut self, cells: Vec<Value>) -> Result<(), String> {
        self.0.get_or_insert_default().push(cells);
        Ok(())
    }
}

pub fn run(sel: &nadb_sql::ast::Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Option<ResultSet> {
    let mut kept = Kept::default();
    let mut rs = stream::select_to(sel, cat, rd, ctx, s, &mut kept).ok()?;
    if let Some(rows) = kept.0 {
        rs.rows = rows;
    }
    Some(rs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_try_does_not_mark_the_statement_long() {
        let line = Arc::new(Line::of(1));
        let text = "SELECT a FROM t WHERE b = 1";
        let inside = line.enter(text).unwrap();
        let mut ctx = Ctx::new(0, 0);
        let spent = Spent::from_now();
        let began = Instant::now();
        let result = tried(began, None, &cpu::Stop::default(), None, &mut ctx, |_| {
            // Descheduled until after the wall deadline, with one row to read.
            std::thread::sleep(TIME + Duration::from_millis(10));
            cpu::rows(1);
            Some(ResultSet::default())
        });
        assert!(result.is_none(), "the wall deadline still applies");
        inside.failed(text, began, spent.so_far());
        assert!(!line.longs.has(text), "waiting for a CPU is not a long query");
    }

    /// One that computed long does not keep the others from being tried for long.
    #[test]
    fn a_pause_has_an_end_soon() {
        let (now, mut w) = (Instant::now(), Waiting::default());
        for _ in 0..3 {
            w.wasted(now, TIME);
            assert_eq!(w.from, Some(now + PAUSE));
        }
        let mut w = Waiting::default();
        w.wasted(now, Duration::from_millis(5));
        assert!(w.from.unwrap() <= now + Duration::from_millis(500));
    }

    /// However many are given up, they take one part in a hundred of the time and
    /// what was saved before; then others are tried again.
    #[test]
    fn what_is_given_up_does_not_add_up() {
        let line = Arc::new(Line::default());
        let (tries, took) = (Arc::new(std::sync::atomic::AtomicU32::new(0)), Duration::from_millis(5));
        for _ in 0..1000 {
            let tries = tries.clone();
            line.put_fresh(Box::new(move |_| {
                tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some((Box::new(|| ()), took))
            }));
        }
        let began = Instant::now();
        for _ in 0..2 {
            let line = line.clone();
            std::thread::spawn(move || loop {
                line.try_next();
            });
        }
        std::thread::sleep(Duration::from_millis(1800));
        let n = tries.load(std::sync::atomic::Ordering::Relaxed);
        // (One more for each thread: they may have begun together.)
        let most = (began.elapsed() + SAVED).as_millis() / (took * WASTE).as_millis() + 3;
        assert!(n >= 4 && n as u128 <= most, "{n} tries, at most {most}");
    }

    #[test]
    fn a_shape_has_no_numbers_and_no_texts() {
        let same = ["SELECT a1 FROM t WHERE b = 1 AND c = 'x'", "SELECT a1 FROM t WHERE b = 2.5e3 AND c = 'it\\'s 7'", "SELECT a1 FROM t WHERE b = 0x1F AND c = \"y\""];
        assert!(same.iter().all(|s| shape(s) == shape(same[0])));
        for other in ["SELECT a2 FROM t WHERE b = 1 AND c = 'x'", "SELECT a1 FROM t WHERE b = 1 OR c = 'x'", "SELECT a1 FROM t WHERE b = 1 AND c = 'x' LIMIT 5"] {
            assert!(shape(other) != shape(same[0]), "{other}");
        }
        // (Not closed: to its end, and no further.)
        shape("SELECT 'a\\");
        // However many there are.
        let l = Longs::default();
        (0..1000).for_each(|i| l.add(&format!("SELECT a{i}"), Duration::from_secs(1)));
        assert!(l.has("SELECT a999") && l.until.lock().unwrap().len() <= MOST_LONGS);
    }

    /// Reads on their connections' threads and on those of the line are
    /// together as many as may run, and nobody passes one that waits.
    #[test]
    fn reads_on_other_threads_count_with_those_of_the_line() {
        let line = Arc::new(Line::of(2));
        let (a, b) = (line.enter("q").unwrap(), line.enter("q").unwrap());
        assert!(line.enter("q").is_none(), "a third beside two");
        let (ran, runs) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        for _ in 0..2 {
            let line = line.clone();
            std::thread::spawn(move || loop {
                line.work();
            });
        }
        line.put(Box::new(move || {
            ran.send(()).unwrap();
            let _ = wait.recv();
        }));
        assert!(runs.recv_timeout(Duration::from_millis(200)).is_err(), "it ran beside two others");
        drop(a);
        runs.recv_timeout(Duration::from_secs(10)).expect("a place that is free wakes who waits for it");
        assert!(line.enter("q").is_none(), "b and the one of the line");
        drop(b);
        let c = line.enter("q").expect("one place is free");
        drop(c);
        go.send(()).unwrap();
        // A try that came to nothing: none for a while.
        line.wasted_here("SELECT a FROM t WHERE b = 1", Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(5));
        assert!(line.enter("SELECT a FROM t WHERE b = 22").is_none(), "the same but for its number");
        assert!(line.enter("SELECT a FROM t2 WHERE b = 1").is_some(), "another one goes on");
        line.wasted_here("SELECT b", Duration::from_secs(1));
        assert!(line.enter("SELECT a FROM t2 WHERE b = 1").is_none(), "what came to nothing took too much of the time");
    }

    #[test]
    fn what_is_given_up_has_its_place_again() {
        let (line, ran) = (Line::default(), Arc::new(Mutex::new(Vec::new())));
        let say = |s: &'static str| {
            let ran = ran.clone();
            move || ran.lock().unwrap().push(s)
        };
        line.put(Box::new(say("a")));
        for (long, tried, run) in [(true, "b tried", "b"), (false, "c tried", "c"), (true, "d tried", "d")] {
            let (tried, run) = (say(tried), say(run));
            line.put_fresh(Box::new(move |only| {
                if only {
                    tried();
                    return long.then(|| (Box::new(run) as Whole, Duration::ZERO));
                }
                run();
                None
            }));
        }
        line.put(Box::new(say("e")));
        line.try_next();
        line.try_next();
        for _ in 0..4 {
            line.next()();
        }
        assert_eq!(*ran.lock().unwrap(), ["b tried", "c tried", "a", "b", "d", "e"]);
    }
}
