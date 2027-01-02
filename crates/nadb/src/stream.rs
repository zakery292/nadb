//! A proof is published by the node loop. A client writer can wait for a
//! newer proof without keeping either the loop or a CPU slot occupied.
use std::time::{Duration, Instant};
use std::sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU64, Ordering}};
use nadb_store::cpu::{self, Stop};
use crate::server::boot_us;

#[derive(Default)]
pub struct Progress { bytes: u64, last: Duration }
impl Progress {
    pub fn allowed(&self, elapsed: Duration, pending: bool) -> bool {
        (!pending || elapsed.saturating_sub(self.last) < Duration::from_secs(60))
            && (elapsed < Duration::from_secs(120) || self.bytes as u128 * 1_000_000_000 >= elapsed.as_nanos() * 65536)
    }
    pub fn wrote(&mut self, elapsed: Duration, bytes: usize) {
        self.last = elapsed;
        self.bytes = self.bytes.saturating_add(bytes as u64);
    }
    pub fn pending(&mut self, elapsed: Duration) {
        self.last = elapsed;
    }
}
#[derive(Default)]
struct Proof { term: u64, until: u64, round: u64 }
impl Proof {
    fn permits(&self, term: u64, heard: u64, now: u64, ready: u64) -> Option<bool> {
        (term != 0 && term == self.term && heard <= term).then_some(now < self.until || self.round > ready)
    }
}
fn pressure(free: u64, reserve: u64) -> bool {
    reserve > 0 && free <= reserve.saturating_add((reserve / 10).min(128 << 20))
}
#[cfg(test)]
mod tests;
pub mod wire;

#[derive(Default)]
pub struct Gate {
    proof: Mutex<Proof>,
    pub heard: AtomicU64,
    request: AtomicU64,
}

impl Gate {
    pub fn publish(&self, term: u64, until: u64) {
        let mut p = self.proof.lock().unwrap();
        if term != p.term {
            p.round = 0;
            self.request.store(0, Ordering::Release);
        }
        p.term = term;
        p.until = until;
    }
    /// Does this node lead in `term` under a lease at this moment?
    pub fn leased(&self, term: u64) -> bool {
        let p = self.proof.lock().unwrap();
        // (`ready` at the end of time: no round counts.)
        p.permits(term, self.heard.load(Ordering::Acquire), boot_us(), u64::MAX) == Some(true)
    }
    pub fn requested(&self) -> bool {
        self.request.load(Ordering::Acquire) > 0
    }
    pub fn confirmed(&self, term: u64, began: u64) {
        let mut p = self.proof.lock().unwrap();
        if p.term == term {
            p.round = began;
            if self.request.load(Ordering::Acquire) < began {
                self.request.store(0, Ordering::Release);
            }
        }
    }
}

pub const DISK: &str = "Disk full. The read was stopped to release old files";
pub const LOST: &str = "The Peacekeeper changed or could not confirm the read";
pub const LARGE: &str = "A row is too large for this node's answer budget";

/// A registry of weak handles in admission order, including blocked writers.
static ACTIVE: Mutex<Vec<Weak<Control>>> = Mutex::new(Vec::new());
pub struct Control {
    gate: Arc<Gate>,
    term: u64,
    timeout: u64,
    tx: Option<u64>,
    due: Option<Instant>,
    pins: nadb_store::Pins,
    pub stop: Stop,
    pub disk: AtomicBool,
}

/// The producer may have given its query slot back while the writer
/// still needs this term's proof for a queued batch. Only the node loop
/// admits a new stream, and during hand-over it has closed admission.
pub fn drained() -> bool {
    ACTIVE.try_lock().is_ok_and(|all| all.iter().all(|c| c.strong_count() == 0))
}

pub fn active(tx: u64) -> bool {
    ACTIVE.lock().unwrap().iter().filter_map(Weak::upgrade).any(|c| c.tx == Some(tx))
}

/// At most one cancellation per local sample. An idle transaction that is
/// unrelated to the affected stream keeps its snapshot.
pub fn relieve(free: u64, reserve: u64) -> Option<u64> {
    if pressure(free, reserve) {
        for c in ACTIVE.lock().unwrap().iter().filter_map(Weak::upgrade) {
            if c.pins.retains() && !c.disk.swap(true, Ordering::AcqRel) {
                c.stop.store(true, Ordering::Release);
                return c.tx;
            }
        }
    }
    None
}

impl Control {
    /// For an answer of one page: it is not one of those admitted, and holds
    /// no file while it is written.
    pub fn alone(gate: Arc<Gate>, term: u64, timeout: u64, due: Option<Instant>, stop: Stop) -> Arc<Self> {
        Arc::new(Self { gate, term, timeout, tx: None, due, pins: nadb_store::Pins::none(), stop, disk: AtomicBool::new(false) })
    }

    pub fn admit(gate: Arc<Gate>, term: u64, timeout: u64, tx: Option<u64>, due: Option<Instant>,
                 pins: nadb_store::Pins, stop: Stop, slots: usize) -> Option<Arc<Self>> {
        let mut current = ACTIVE.lock().unwrap();
        current.retain(|c| c.strong_count() > 0);
        if current.len() >= slots { return None; }
        let c = Arc::new(Self { gate, term, timeout, tx, due, pins, stop, disk: AtomicBool::new(false) });
        current.push(Arc::downgrade(&c));
        Some(c)
    }
    pub fn check(&self) -> Result<(), &'static str> {
        if self.disk.load(Ordering::Acquire) { return Err(DISK); }
        if self.stop.load(Ordering::Acquire) { return Err(cpu::STOPPED); }
        if self.due.is_some_and(|d| Instant::now() >= d) { return Err(cpu::TIMED_OUT); }
        Ok(())
    }

    /// A long gap between rows must still notice a change of leadership.
    /// Lease renewal and majority rounds are checked at release as usual.
    pub fn waiting(&self) -> Result<(), &'static str> {
        self.check()?;
        if self.gate.proof.lock().unwrap().term != self.term || self.gate.heard.load(Ordering::Acquire) > self.term {
            return Err(LOST);
        }
        Ok(())
    }
    /// Called by the consumer after it dequeues a batch. An expired lease
    /// never authorises an old batch merely because it was once queued.
    pub fn release(&self, ready: u64) -> Result<(), &'static str> {
        loop {
            self.check()?;
            {
                let p = self.gate.proof.lock().unwrap();
                let now = boot_us();
                match p.permits(self.term, self.gate.heard.load(Ordering::Acquire), now, ready) {
                    None => return Err(LOST),
                    Some(true) => return Ok(()),
                    Some(false) if now.saturating_sub(ready) >= self.timeout => return Err(LOST),
                    Some(false) => self.gate.request.fetch_max(ready, Ordering::Release),
                };
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

use crate::answer::{Reply, Reservation};
use nadb_sql::{query::{ResultSet, stream::Sink}, value::{Kind, Value}};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};

pub static STARTED: AtomicU64 = AtomicU64::new(0);
const MORE: &str = "more than one page";
pub const TAG: &str = "NADB-ROWS-1";
pub const BATCH: usize = 64 << 10;
/// What the columns of an answer may take, as `begin` counts them, to go with
/// its first page. (It counts them as JSON at its worst: half a batch was the
/// end at some forty columns, and a try that had read its row began anew on
/// another thread.)
const FIELDS: usize = 8 * BATCH;
pub const POLL: Duration = Duration::from_millis(100);

/// The row payload has one length per cell, or u32::MAX for NULL.
/// Numeric cells are rendered exactly as for buffered results. Blobs
/// stay bytes, even when they happen to contain valid UTF-8.
pub struct Frame {
    pub kind: u8,
    pub bytes: Vec<u8>,
    /// The columns of an answer (b'F') as they are, and `bytes` empty: for the
    /// connection of this process, which wrote them as JSON and read that.
    pub columns: Option<Box<ResultSet>>,
    _memory: Reservation,
}

impl Frame {
    pub fn new(kind: u8, n: usize) -> Result<Self, String> {
        let memory = Reservation::take(n)?;
        Ok(Self { kind, bytes: Vec::with_capacity(n), columns: None, _memory: memory })
    }
    fn text(kind: u8, s: String) -> Result<Self, String> {
        let memory = Reservation::take(s.capacity())?;
        Ok(Self { kind, bytes: s.into_bytes(), columns: None, _memory: memory })
    }
}

/// Fields and terminal state stay typed when the writer is local.
pub struct Complete {
    pub fields: ResultSet,
    pub rows: Option<Frame>,
    pub count: u64,
    pub warned: nadb_sql::warn::Warned,
    pub last_id: Option<u64>,
    pub bytes: usize,
    _fields: Reservation,
    _warnings: Reservation,
}

enum Source {
    Pipe { rx: Receiver<Frame>, producer: std::thread::Thread },
    Complete(Box<Complete>),
}

pub struct Input {
    source: Source,
    pub control: Arc<Control>,
}

impl Input {
    pub fn complete(&self) -> Option<&Complete> {
        match &self.source {
            Source::Complete(result) => Some(result),
            Source::Pipe { .. } => None,
        }
    }

    /// The next frame. A producer that waits for the slot goes on at once:
    /// even a single row is three frames, and it slept 1 ms after the first.
    pub fn next(&self, wait: Duration) -> Result<Frame, mpsc::RecvTimeoutError> {
        let Source::Pipe { rx, producer } = &self.source else { return Err(mpsc::RecvTimeoutError::Disconnected) };
        let f = rx.recv_timeout(wait);
        if f.is_ok() { producer.unpark(); }
        f
    }

    /// On interruption a transaction can issue COMMIT immediately on the
    /// very same link. Wait for the worker to report the reads it made
    /// before that is possible. Never wait from Drop or the node loop.
    pub fn interrupted(&self) {
        if self.control.tx.is_some() {
            self.control.stop.store(true, Ordering::Release);
            if let Source::Pipe { rx, .. } = &self.source { while rx.recv().is_ok() {} }
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Release);
    }
}

pub struct Output {
    reply: Reply,
    control: Arc<Control>,
    // Until the first page overflows, a local answer can travel with
    // the reply itself. Never keep a second page waiting for the client.
    header: Option<(ResultSet, Reservation, usize)>,
    send: Option<SyncSender<Frame>>,
    pending: Option<Frame>,
    kinds: Vec<Option<Kind>>,
    count: u64,
    at: u64,
    /// A try on the thread that waits for the answer: one page or nothing,
    /// as nobody would take a second one from it.
    page: bool,
}

impl Output {
    pub fn new(reply: Reply, control: Arc<Control>, at: u64) -> Self {
        Self { reply, control, at, pending: None, header: None, send: None, kinds: Vec::new(), count: 0, page: false }
    }

    pub fn page(reply: Reply, control: Arc<Control>, at: u64) -> Self {
        Self { page: true, ..Self::new(reply, control, at) }
    }

    fn put(&self, mut f: Frame) -> Result<(), String> {
        let tx = self.send.as_ref().unwrap();
        loop {
            self.control.check()?;
            match tx.try_send(f) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Disconnected(_)) => return Err(cpu::STOPPED.into()),
                Err(TrySendError::Full(back)) => {
                    f = back;
                    // Until `Input::next` took one. (Not without an end: a
                    // stop, a deadline and a full disk wake nobody.)
                    cpu::blocking(|| std::thread::park_timeout(Duration::from_millis(1)));
                }
            }
        }
    }
    fn flush(&mut self) -> Result<(), String> {
        if let Some(f) = self.pending.take() { self.put(f)?; }
        Ok(())
    }
    fn begin(&mut self, rs: &ResultSet, local: bool) -> Result<(), String> {
        self.control.check()?;
        let estimate = rs.columns.iter().try_fold(512usize, |n, c|
            n.checked_add(512 + (c.name.len() + c.table.len()).saturating_mul(12)
                + c.db.len() + c.org_name.len() + c.org_table.len())).ok_or(LARGE)?;
        // (A try has no other way for these: their names count.)
        let names = rs.columns.iter().map(|c| match &c.kind {
            Some(Kind::Text { members: Some(m), .. }) => m.names.iter().map(|n| n.len() + 64).sum(),
            _ => 0usize,
        }).sum::<usize>();
        let estimate = if self.page { estimate.checked_add(names).ok_or(LARGE)? } else { estimate };
        let metadata = Reservation::take(estimate)?;
        self.kinds = rs.columns.iter().map(|c| c.kind.clone()).collect();
        // Enum and set definitions can contain large lists of names.
        let bounded = local && estimate <= FIELDS && (self.page || names == 0);
        if bounded {
            self.header = Some((rs.clone(), metadata, estimate));
            Ok(())
        } else if self.page {
            Err(MORE.into())
        } else {
            let header = self.columns(ResultSet { columns: rs.columns.clone(), flags: rs.flags.clone(), ..Default::default() }, metadata)?;
            self.open()?;
            self.put(header)
        }
    }

    fn columns(&self, rs: ResultSet, memory: Reservation) -> Result<Frame, String> {
        if self.reply.local() {
            return Ok(Frame { kind: b'F', bytes: Vec::new(), columns: Some(Box::new(rs)), _memory: memory });
        }
        Frame::text(b'F', crate::server::result_json(&rs, self.at, 0, &Default::default()))
    }

    fn open(&mut self) -> Result<(), String> {
        let (tx, rx) = mpsc::sync_channel(1);
        let source = Source::Pipe { rx, producer: std::thread::current() };
        self.reply.stream(Input { source, control: self.control.clone() })?;
        self.send = Some(tx);
        STARTED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn abort(mut self, reason: String) {
        if self.more().is_err() { return; }
        self.pending = None;
        if let Ok(f) = Frame::text(b'X', reason) { let _ = self.put(f); }
    }
    pub fn started(&self) -> bool { self.header.is_some() || self.send.is_some() }

    /// A try's answer that was made as a whole (a join, a sum): its rows go the
    /// same way, not by JSON. Ok with `started` unset: they do not fit, or
    /// JSON tells more of them (a column without a type, FOUND_ROWS), and `rs` is as it
    /// was. An error: nothing is sent, and nothing is left of the answer.
    pub fn whole(&mut self, rs: &mut ResultSet) -> Result<(), String> {
        let typed = |c: &nadb_sql::query::Column| c.kind.is_some() || c.whole.is_some();
        if !self.page || self.started() || rs.found.is_some() || rs.columns.is_empty() || rs.columns.len() != rs.flags.len() || !rs.columns.iter().all(typed) {
            return Ok(());
        }
        let mut size = 0;
        for row in &rs.rows {
            size += width(row).ok_or(LARGE)?;
            // (Of a whole number without a type of its own only such are known.)
            let known = row.iter().zip(&rs.columns).all(|(v, c)| c.kind.is_some() || matches!(v, Value::Null | Value::Int(_) | Value::UInt(_)));
            if size > BATCH / 2 || row.len() != rs.columns.len() || !known { return Ok(()); }
        }
        let rows = std::mem::take(&mut rs.rows);
        if self.begin(rs, true).is_err() {
            rs.rows = rows;
            return Ok(());
        }
        rows.into_iter().try_for_each(|row| self.row(row))
    }

    /// The producer calls this only after it handed back the transaction's
    /// read set. A missing terminal event is a failed statement.
    pub fn finish(mut self, result: Result<ResultSet, String>, extra: &nadb_sql::funcs::Extra) {
        self.reply.gives(self.count);
        let terminal = match result {
            Ok(mut rs) => {
                if let Some((fields, memory, bytes)) = self.header.take() {
                    let warned = extra.warned();
                    let size = warned.list.capacity() * std::mem::size_of::<nadb_sql::warn::Warning>()
                        + warned.list.iter().map(|w| w.text.capacity()).sum::<usize>();
                    let Ok(warnings) = Reservation::take(size) else {
                        // As with a failed End frame, close without success.
                        let _ = self.open();
                        return;
                    };
                    let source = Source::Complete(Box::new(Complete {
                        fields, rows: self.pending, count: self.count, warned, last_id: extra.last_id(),
                        bytes: bytes + size, _fields: memory, _warnings: warnings,
                    }));
                    STARTED.fetch_add(1, Ordering::Relaxed);
                    let _ = self.reply.stream(Input { source, control: self.control });
                    return;
                }
                if self.flush().is_err() { return; }
                rs.columns.clear();
                rs.flags.clear();
                rs.found = Some(self.count);
                Frame::text(b'E', crate::server::result_json(&rs, self.at, 0, extra))
            }
            Err(e) => {
                if self.more().is_err() { return; }
                self.pending = None;
                Frame::text(b'X', format!(r#"{{"ok":false,"error":"statement","detail":"{}"{}}}"#, crate::server::esc(&e), crate::warnings::json(&extra.warned())))
            }
        };
        if let Ok(end) = terminal { let _ = self.put(end); }
    }
}

/// The bytes that the cells of a row may take.
fn width(cells: &[Value]) -> Option<usize> {
    cells.iter().try_fold(0usize, |n, v| n.checked_add(4 + match v {
        Value::Text(s) | Value::Json(s) => s.capacity(),
        Value::Bytes(b) => b.capacity(),
        _ => 128,
    }))
}

impl Sink for Output {
    fn fields(&mut self, rs: &ResultSet) -> Result<(), String> {
        self.begin(rs, self.page)
    }

    fn page_fields(&mut self, rs: &ResultSet) -> Result<(), String> {
        self.begin(rs, self.reply.local())
    }

    fn more(&mut self) -> Result<(), String> {
        // (Called between ranges too: all of them may fit.)
        if self.page { return Ok(()); }
        if let Some((fields, memory, _)) = self.header.take() {
            self.open()?;
            self.put(self.columns(fields, memory)?)?;
            self.flush()?;
        }
        Ok(())
    }

    fn row(&mut self, cells: Vec<Value>) -> Result<(), String> {
        self.control.check()?;
        let width = width(&cells).ok_or(LARGE)?;
        let _scratch = Reservation::take(width)?;
        let need = self.pending.as_ref().map_or(0, |f| f.bytes.len()).checked_add(width).ok_or(LARGE)?;
        if need > BATCH / 2 {
            if self.page { return Err(MORE.into()); }
            self.more()?;
        }
        if self.header.is_some() {
            if let Some(f) = &mut self.pending {
                if need > f.bytes.capacity() {
                    let capacity = need.max(f.bytes.capacity() * 2).min(BATCH / 2);
                    // Keep both reservations during a possible move.
                    let memory = Reservation::take(capacity)?;
                    f.bytes.reserve_exact(capacity - f.bytes.len());
                    f._memory = memory;
                }
            } else {
                self.pending = Some(Frame::new(b'R', width)?);
            }
        } else {
            if need > BATCH { self.flush()?; }
            if self.pending.is_none() { self.pending = Some(Frame::new(b'R', BATCH.max(width))?); }
        }
        let out = &mut self.pending.as_mut().unwrap().bytes;
        // Render numbers straight into the row. The length precedes
        // the digits, so fill it in once the last digit has been written.
        fn number(out: &mut Vec<u8>, n: i128, s: u8) {
            let start = out.len();
            out.extend_from_slice(&[0; 4]);
            nadb_sql::value::push_number(out, n, s);
            let len = (out.len() - start - 4) as u32;
            out[start..start + 4].copy_from_slice(&len.to_le_bytes());
        }
        for (v, kind) in cells.into_iter().zip(&self.kinds) {
            let bytes = match v {
                Value::Int(n) => { number(out, n.into(), 0); continue; }
                Value::UInt(n) => { number(out, n.into(), 0); continue; }
                Value::Dec(n, s) => { number(out, n, s); continue; }
                Value::Null => None,
                Value::Text(s) | Value::Json(s) => Some(s.into_bytes()),
                Value::Bytes(b) => Some(b),
                Value::Float(f) if !f.is_finite() => None,
                Value::Float(_) if kind.is_some() => Some(crate::server::value_json(&v, kind.as_ref().unwrap()).into_bytes()),
                v => v.to_text().map(String::into_bytes),
            };
            let n = bytes.as_ref().map_or(u32::MAX, |b| b.len() as u32);
            out.extend_from_slice(&n.to_le_bytes());
            if let Some(b) = bytes { out.extend_from_slice(&b); }
        }
        self.count += 1;
        if self.send.is_some() && (self.count == 1 || out.len() >= BATCH) { self.flush()?; }
        Ok(())
    }
}
