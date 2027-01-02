//! A small statement of a transaction, carried out by its own connection
//! before the loop has it, while the loop is busy (docs/02-write-path.md, "A statement tried by its
//! connection").
//!
//! Every write and every locking read ran on the loop, and that was most of
//! its work. Here the connection's thread runs it first, over the last state
//! on the shelf (own.rs) and the writes its transaction has made so far. What
//! comes of it, with everything it read, goes to the loop. The loop runs
//! nothing when all of that is still as it was read: then the statement may
//! as well have run at that moment. Only the loop gives locks, and only it
//! adds to the transaction. In all other cases the statement runs there, as
//! if nobody had tried it.

use super::*;
use std::cell::{Cell, RefCell};

/// What a connection and the loop leave for each other, one statement at a
/// time: the writes of the open transaction as they are between two.
#[derive(Debug, Default)]
pub(crate) struct Desk {
    lies: Mutex<Option<(u64, Arc<Batch>)>>,
    /// The last one tried was of no use: the loop ran it again.
    again: std::sync::atomic::AtomicBool,
}

/// How busy the loop is. A statement tried ahead is run on another thread and
/// then looked through by the loop: more CPU in all, and less on the loop. That
/// is worth it only where the loop is what the others wait for.
#[derive(Default)]
pub(super) struct Load {
    since_ms: u64,
    us: u64,
}

impl Load {
    /// So long is looked at, ...
    const WINDOW_MS: u64 = 20;
    /// ... and it is busy from so many percent of it until it is below so many.
    /// (Far apart: what is tried ahead leaves the loop with less.)
    const FROM: u64 = 70;
    const UNTIL: u64 = 30;

    /// A turn took `us`, and the next begins at `at` ms. Some: how busy it was.
    pub(super) fn turn(&mut self, us: u64, at: u64) -> Option<u64> {
        self.us += us;
        let ms = at.saturating_sub(self.since_ms);
        if ms < Self::WINDOW_MS {
            return None;
        }
        let share = self.us / 10 / ms;
        *self = Load { since_ms: at, us: 0 };
        Some(share)
    }

    pub(super) fn tell(loaded: &std::sync::atomic::AtomicBool, share: u64) {
        let was = loaded.load(Ordering::Relaxed);
        let is = checking() || share >= if was { Self::UNTIL } else { Self::FROM };
        if is != was {
            loaded.store(is, Ordering::Relaxed);
        }
    }
}

/// Writes past this are not left here: a connection that says nothing more
/// would hold them after the transaction is gone.
const LEFT: usize = 1 << 20;

impl Desk {
    /// The writes of `tx`. Nothing of them stays here: the loop adds to them
    /// without a copy only while nobody else has them. (`begins`: it may be
    /// its first statement. If it is not, the loop sees that.)
    fn take(&self, tx: u64, begins: bool) -> Option<Arc<Batch>> {
        match self.lies.lock().unwrap_or_else(|p| p.into_inner()).take() {
            Some((of, batch)) if of == tx => Some(batch),
            _ => begins.then(Arc::default),
        }
    }

    /// (Before the statement is answered.)
    pub(super) fn put(&self, tx: u64, t: &Tx) {
        if t.bytes <= LEFT {
            *self.lies.lock().unwrap_or_else(|p| p.into_inner()) = Some((tx, t.batch.clone()));
        }
    }
}

/// The loop runs it all the same.
pub(super) fn in_vain(opts: &SqlOpts) {
    crate::metrics::TRIED_IN_VAIN.fetch_add(1, Ordering::Relaxed);
    if let Some(d) = &opts.desk {
        d.again.store(true, Ordering::Relaxed);
    }
}

/// A statement that was carried out, and what it is good by.
pub(crate) struct Made {
    /// The term in which that state was the last one. (In another one the
    /// same number may be another entry.)
    term: u64,
    /// The catalog and the session it ran with, as `FewKeys`.
    gen: u64,
    session: Session,
    /// The transaction's writes that it saw.
    own: Arc<Batch>,
    done: (Batch, exec::Outcome, Option<String>),
    /// Its entry in the log, if it is one by itself.
    encoded: Option<Vec<u8>>,
    log: TxLog,
    /// (Of a transaction. Of a single write the loop asks only while any is open.)
    wants: Option<Wants>,
}

/// The state the loop puts it to.
pub(super) struct Present<'a> {
    pub own: &'a Arc<Batch>,
    pub term: u64,
    pub gen: u64,
    pub session: &'a Session,
    pub rd: &'a dyn Reader,
    /// The entry `rd` goes up to.
    pub at: u64,
}

impl Made {
    /// As if it had run now; None: it has to.
    pub(super) fn stands(self, now: Present) -> Option<Written> {
        let Made { term, gen, session, own, done, encoded, mut log, wants } = self;
        let same = Arc::ptr_eq(&own, now.own) || own.is_empty() && now.own.is_empty();
        drop(own);
        if !same || term != now.term || gen != now.gen || log.stale || !session.same(now.session) {
            return None;
        }
        // (If that fails or waits for the disk: not known.)
        let as_read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nadb_store::cpu::no_wait(|| log.changed(now.rd).is_none())));
        if !as_read.unwrap_or(false) {
            return None;
        }
        log.since = now.at;
        Some((Ok(done), log, ReadRanges::default(), encoded, wants))
    }
}

/// What goes to the loop with a statement that its connection worked on.
pub(crate) enum Ahead {
    /// The rows of an INSERT, prepared against the catalog of this number.
    Rows(u64, exec::Prepared),
    Made(Box<Made>),
}

/// An INSERT of more rows is not for a short turn.
const ROWS: usize = 16;

/// A longer entry is made on the loop: until its turn comes, a write would be
/// held twice.
const ENTRY: usize = 64 << 10;

/// The connection's side.
#[derive(Default)]
pub(super) struct Trying {
    desk: Arc<Desk>,
    /// The shape of the last one tried, until it is known how it went.
    last: Cell<Option<u64>>,
}

impl Trying {
    /// For every statement that goes to the loop.
    pub(super) fn run(&self, home: &Home, db: &str, text: &str, stmt: &Stmt, opts: &mut SqlOpts) -> Option<Box<Made>> {
        let single = opts.tx.is_none();
        // (A single INSERT leaves the loop with almost as much to do: 30 % more
        // CPU for a tenth more of them.)
        if single && (!matches!(stmt, Stmt::Update(_) | Stmt::Delete(_)) || opts.begin.is_some() || opts.last || opts.console.is_some()) {
            return None;
        }
        let shelf = &home.shelf;
        if let Some(shape) = self.last.take() {
            shelf.clashes.note(shape, self.desk.again.swap(false, Ordering::Relaxed), Instant::now());
        }
        if is_read(stmt) {
            return None; // (It changes nothing of them.)
        }
        let own = opts.tx.map_or_else(|| Some(Arc::default()), |id| self.desk.take(id, opts.begin.is_some()));
        if !shelf.loaded.load(Ordering::Relaxed) {
            return None; // (Nor are the later ones of this transaction.)
        }
        opts.desk = Some(self.desk.clone());
        let own = own?;
        if opts.temp().is_some() || opts.definer.is_some() || opts.old_port || opts.needs_functions || opts.stores_functions {
            return None;
        }
        let small = match stmt {
            Stmt::Select(_) | Stmt::Update(_) | Stmt::Delete(_) => opts.few.as_ref().is_some_and(|f| f.few),
            // (With a loop that sleeps it is done as fast there: `FewKeys`.)
            Stmt::Insert(i) => i.rows.len() <= ROWS && i.select.is_none() && !i.subqueries && (checking() || !home.keep.asleep.load(Ordering::Relaxed)),
            _ => false,
        };
        if !small {
            return None;
        }
        let r = shelf.near()?;
        // (From a client that has no account yet nobody asked that before.)
        if opts.unchecked(r.gen) || opts.checked.as_ref().is_some_and(|c| c.1.is_err()) {
            opts.check(stmt, &r.cat, &r.cat.acl, Some(r.gen), db).ok()?;
        }
        let session = opts.session(db);
        if opts.few.as_ref().is_some_and(|f| f.gen != r.gen) || !plain(stmt, &r.cat, &session) {
            return None;
        }
        let shape = crate::quick::shape(text);
        if shelf.clashes.hot(shape, Instant::now()) && !checking() {
            return None;
        }
        // No turn is free: to the loop, at once.
        let inside = shelf.line.enter(text)?;
        let made = carry(stmt, text, &r, (own, single), session, &opts.stop, opts.tally.as_deref());
        drop(inside);
        crate::metrics::TRIED_AHEAD.fetch_add(1, Ordering::Relaxed);
        match made {
            Some(_) => self.last.set(Some(shape)),
            None => {
                crate::metrics::TRIED_IN_VAIN.fetch_add(1, Ordering::Relaxed);
                shelf.clashes.note(shape, true, Instant::now());
            }
        }
        if checking() {
            std::thread::sleep(Duration::from_micros(random_seed() % 2_000));
        }
        made.map(Box::new)
    }
}

/// Run it over `r` and the writes of its transaction. None: it was long, it
/// failed, or it asked what only the loop knows. It runs there, or on a
/// thread, as if it came now.
fn carry(stmt: &Stmt, text: &str, r: &crate::own::Ready, (own, single): (Arc<Batch>, bool), session: Session, stop: &nadb_store::cpu::Stop, tally: Option<&nadb_store::cpu::Tally>) -> Option<Made> {
    let log = RefCell::new(TxLog { since: r.view.at, ..TxLog::default() });
    let mut ctx = Ctx::new(wall_us(), random_seed());
    // (The loop asks that of what it writes.)
    ctx.more.no_copies = true;
    let (done, wants) = crate::quick::tried(crate::quick::ROWS, Instant::now(), None, stop, tally, &mut ctx, |ctx| {
        let (vr, none) = (ViewReader::new(r.view.clone()), HashMap::new());
        let rd = TxReader { base: &vr, batch: &own, reserved: &none, log: Some(&log) };
        let done = carry_out(stmt, text, &r.cat, &rd, ctx, &session, r.view.at).ok()?;
        let wants = (!single).then(|| Wants { locks: wanted(stmt, &done.0, &log.borrow(), None), bytes: batch_bytes(&done.0) });
        Some((done, wants))
    })?;
    let (log, mut done) = (log.into_inner(), done);
    // (A single write of accounts is marked in its entry, and the loop has more
    // to do for it: `factor::protect`. Of a transaction COMMIT does that.)
    if single {
        nadb_sql::acl::mark(&mut done.0, &r.cat.acl);
    }
    // (Ids are given out on the loop, and the catalog is its own.)
    let shared = done.0.changes.first_key_value().is_some_and(|(k, _)| k.starts_with(&[0; 4]));
    (!shared && !log.counters && !log.long()).then(|| {
        let encoded = (single && !done.0.is_empty() && done.0.encoded_len() <= ENTRY).then(|| done.0.encode());
        Made { term: r.term, gen: r.gen, session, own, done, encoded, log, wants }
    })
}

/// Nothing that another statement or the loop has a part in.
fn plain(stmt: &Stmt, cat: &Catalog, session: &Session) -> bool {
    if cat.acl.security.values().any(|s| s.enabled) || nadb_sql::triggers::sets_off(stmt, cat, session) {
        return false;
    }
    match stmt {
        Stmt::Select(sel) => matches!(nadb_sql::query::skips(sel, cat, session), Ok(None)),
        Stmt::Insert(i) => cat.get(&exec::qualify(session, &i.table)).is_some_and(|t| !t.columns.iter().any(|c| c.auto_increment) && !t.indexes.iter().any(|ix| ix.fulltext)),
        _ => true,
    }
}

/// `NADB_AHEAD=check`, for tests: everything that may be tried is, also while
/// the loop sleeps and whatever it came to before, and others have a moment
/// to change what it read before the loop looks.
pub(crate) fn checking() -> bool {
    static MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| std::env::var("NADB_AHEAD").is_ok_and(|v| v == "check"))
}

#[cfg(test)]
mod tests;
