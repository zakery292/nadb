//! Answers to clients, and the memory large ones hold.
//!
//! A large answer (64 KB or more) counts against one budget per node from
//! the moment it is built until it is dropped, which is after the client's
//! writer has written it (or the connection has gone). A client that stops
//! reading therefore keeps its answer counted: review of 4d5757d and
//! 15298d4, where 48 clients that sent GET and never read held 8 MiB each
//! (110 -> 632 MiB within seconds, well inside any write timeout). When the
//! budget is spent, new large reads are refused as busy (retryable).

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

/// Bytes of large answers alive on this node.
static ALIVE: AtomicUsize = AtomicUsize::new(0);
pub const LARGE: usize = 64 * 1024;
/// The budget: 256 MiB, or an eighth of the memory this node may use
/// (its cgroup limit, else physical memory) if that is less: a 768 MiB
/// container gets 96 MiB (review of da3d3ca: 256 MiB plus formatting
/// copies and socket buffers was more than such a container holds).
pub fn budget() -> usize {
    static B: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *B.get_or_init(|| {
        let mem = crate::limits::memory().into_iter().chain(crate::limits::space().map(|s| s as usize / 2)).min().unwrap_or(2 << 30);
        (mem / 8).clamp(16 << 20, 256 << 20)
    })
}

pub const BUSY: &str = "{\"ok\":false,\"error\":\"busy\",\"detail\":\"too many large answers in flight (clients not reading them); try again\"}";

/// Room for `bytes` more of large answers?
pub fn room(bytes: usize) -> bool {
    // One answer at a time is always allowed, so a value larger than the
    // budget can still be read.
    let alive = ALIVE.load(Ordering::Acquire);
    alive == 0 || alive + CURSORS.load(Ordering::Acquire) + bytes <= budget()
}

pub struct Answer {
    text: String,
    counted: usize,
    pub stream: Option<crate::stream::Input>,
    /// Not the answer yet: what its receiver is to do to get it.
    pub run: Option<crate::quick::Whole>,
}

impl Answer {
    fn new(text: String) -> Answer {
        let counted = if text.len() >= LARGE { text.len() } else { 0 };
        if counted > 0 {
            ALIVE.fetch_add(counted, Ordering::AcqRel);
        }
        Answer { text, counted, stream: None, run: None }
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
    pub fn into_string(mut self) -> String {
        std::mem::take(&mut self.text)
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if self.counted > 0 {
            ALIVE.fetch_sub(self.counted, Ordering::AcqRel);
        }
    }
}

impl fmt::Display for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<&str> for Answer {
    fn from(s: &str) -> Answer {
        Answer::new(s.to_string())
    }
}
impl From<String> for Answer {
    fn from(s: String) -> Answer {
        Answer::new(s)
    }
}

/// The sending side of one request's answer. `send` takes the text as
/// before; a large text that would go over the budget is replaced by BUSY.
#[derive(Clone)]
pub struct Reply(mpsc::Sender<Answer>, Option<std::sync::Arc<crate::slow::Run>>, bool);

impl Reply {
    /// Only a local MySQL writer can receive a complete result directly.
    pub fn local(&self) -> bool { self.2 }

    /// For one statement: it is over when nobody holds this any more.
    pub fn of(&self, run: crate::slow::Run) -> Reply {
        Reply(self.0.clone(), Some(std::sync::Arc::new(run)), self.2)
    }

    /// The answer has so many rows.
    pub fn gives(&self, rows: u64) {
        if let Some(r) = &self.1 {
            r.tally.rows.store(rows, Ordering::Relaxed);
        }
    }

    pub fn stream(&self, input: crate::stream::Input) -> Result<(), String> {
        let mut a = Answer::new(crate::stream::TAG.into());
        a.stream = Some(input);
        self.0.send(a).map_err(|_| "client disconnected".to_string())
    }

    /// Work for the thread that waits for the answer (a local one). Nobody
    /// waits any more: it is dropped.
    pub fn here(&self, work: crate::quick::Whole) {
        let mut a = Answer::new(String::new());
        a.run = Some(work);
        let _ = self.0.send(a);
    }

    pub fn send(&self, text: String) -> Result<(), mpsc::SendError<String>> {
        let a = if text.len() >= LARGE && !room(text.len()) { Answer::new(BUSY.to_string()) } else { Answer::new(text) };
        self.0.send(a).map_err(|e| mpsc::SendError(e.0.into_string()))
    }
}

pub fn channel() -> (Reply, mpsc::Receiver<Answer>) {
    let (tx, rx) = mpsc::channel();
    (Reply(tx, None, false), rx)
}

pub fn local_channel() -> (Reply, mpsc::Receiver<Answer>) {
    let (mut reply, rx) = channel();
    reply.2 = true;
    (reply, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_answers_count_until_dropped() {
        let (tx, rx) = channel();
        let before = ALIVE.load(Ordering::Acquire);
        tx.send("x".repeat(LARGE)).unwrap();
        assert_eq!(ALIVE.load(Ordering::Acquire), before + LARGE, "counted while waiting to be written");
        let a = rx.recv().unwrap();
        assert_eq!(a.as_str().len(), LARGE);
        drop(a);
        assert_eq!(ALIVE.load(Ordering::Acquire), before, "released once written (dropped)");
        tx.send("small".into()).unwrap();
        assert_eq!(ALIVE.load(Ordering::Acquire), before, "small answers are not counted");
        drop(rx);
        assert!(tx.send("y".repeat(LARGE)).is_err());
        assert_eq!(ALIVE.load(Ordering::Acquire), before, "an answer nobody receives is released");
    }
}

/// Reserve before allocation. Both formatted answers and in-flight stream
/// buffers count against ALIVE on the node that owns them.
pub struct Reservation(usize);
impl Reservation {
    pub fn take(n: usize) -> Result<Self, String> {
        ALIVE.try_update(Ordering::AcqRel, Ordering::Acquire, |live| live.checked_add(n).filter(|&new| new + CURSORS.load(Ordering::Acquire) <= budget()))
            .map(|_| Self(n)).map_err(|_| crate::stream::LARGE.to_string())
    }
}
impl Drop for Reservation {
    fn drop(&mut self) { ALIVE.fetch_sub(self.0, Ordering::AcqRel); }
}

/// Memory of the rows that wait for a cursor (mysql/cursor.rs). They can wait
/// for hours, so all of them together may have a quarter of the budget, and
/// answers that go out at once keep the rest.
static CURSORS: AtomicUsize = AtomicUsize::new(0);
#[derive(Default)]
pub struct Waiting(usize);
impl Waiting {
    /// It holds `n` bytes now; false: there is no room for that.
    pub fn holds(&mut self, n: usize) -> bool {
        let ok = CURSORS.try_update(Ordering::AcqRel, Ordering::Acquire, |all| Some(all - self.0 + n).filter(|&new| n <= self.0 || new <= budget() / 4)).is_ok();
        if ok {
            self.0 = n;
        }
        ok
    }
}
impl Drop for Waiting {
    fn drop(&mut self) { CURSORS.fetch_sub(self.0, Ordering::AcqRel); }
}

pub fn alive() -> usize { ALIVE.load(Ordering::Acquire) + CURSORS.load(Ordering::Acquire) }
