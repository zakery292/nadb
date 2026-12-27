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
pub const BUDGET: usize = 256 << 20;

pub const BUSY: &str = "{\"ok\":false,\"error\":\"busy\",\"detail\":\"too many large answers in flight (clients not reading them); try again\"}";

/// Room for `bytes` more of large answers?
pub fn room(bytes: usize) -> bool {
    ALIVE.load(Ordering::Acquire) + bytes <= BUDGET
}

pub struct Answer {
    text: String,
    counted: usize,
}

impl Answer {
    fn new(text: String) -> Answer {
        let counted = if text.len() >= LARGE { text.len() } else { 0 };
        if counted > 0 {
            ALIVE.fetch_add(counted, Ordering::AcqRel);
        }
        Answer { text, counted }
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
pub struct Reply(mpsc::Sender<Answer>);

impl Reply {
    pub fn send(&self, text: String) -> Result<(), mpsc::SendError<String>> {
        let a = if text.len() >= LARGE && !room(text.len()) { Answer::new(BUSY.to_string()) } else { Answer::new(text) };
        self.0.send(a).map_err(|e| mpsc::SendError(e.0.into_string()))
    }
}

pub fn channel() -> (Reply, mpsc::Receiver<Answer>) {
    let (tx, rx) = mpsc::channel();
    (Reply(tx), rx)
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
