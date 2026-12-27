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
        let cgroup = cgroup_limit();
        let physical = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| {
            m.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|k| k.parse::<usize>().ok()).map(|k| k * 1024)
        });
        let mem = cgroup.into_iter().chain(physical).chain(crate::limits::space().map(|s| s as usize / 2)).min().unwrap_or(2 << 30);
        (mem / 8).clamp(16 << 20, 256 << 20)
    })
}

pub const BUSY: &str = "{\"ok\":false,\"error\":\"busy\",\"detail\":\"too many large answers in flight (clients not reading them); try again\"}";

/// The smallest memory.max on the path from this process's cgroup (v2) up
/// to the root: a container sees its own limit at the top, a systemd scope
/// sees it on its own directory.
fn cgroup_limit() -> Option<usize> {
    let line = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = line.lines().find_map(|l| l.strip_prefix("0::"))?.trim().to_string();
    let mut dir = std::path::PathBuf::from("/sys/fs/cgroup");
    dir.push(rel.trim_start_matches('/'));
    let mut best: Option<usize> = None;
    loop {
        if let Some(v) = std::fs::read_to_string(dir.join("memory.max")).ok().and_then(|s| s.trim().parse::<usize>().ok()) {
            best = Some(best.map_or(v, |b| b.min(v)));
        }
        if dir == std::path::Path::new("/sys/fs/cgroup") || !dir.pop() {
            return best;
        }
    }
}

/// Room for `bytes` more of large answers?
pub fn room(bytes: usize) -> bool {
    // One answer at a time is always allowed, so a value larger than the
    // budget can still be read.
    let alive = ALIVE.load(Ordering::Acquire);
    alive == 0 || alive + bytes <= budget()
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
