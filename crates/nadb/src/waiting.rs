//! Why no node leads, said to whoever asks: in the log, in STATUS (`nadb
//! status`) and to a new MySQL connection. And that a cluster went on with
//! what was on its disks after a majority had crashed.

use nadb_core::{NodeId, NodeKind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static WHY: Mutex<String> = Mutex::new(String::new());
static WENT_ON: AtomicU64 = AtomicU64::new(0);

/// What this node knows of the others.
pub struct Seen<'a> {
    pub me: NodeId,
    pub members: &'a [(NodeId, NodeKind)],
    /// Said something just now.
    pub heard: Vec<NodeId>,
    /// Crashed and not voting yet; this node too, if it is one.
    pub crashed: Vec<NodeId>,
}

fn nodes(v: &[NodeId]) -> String {
    let l: Vec<String> = v.iter().map(|i| i.to_string()).collect();
    format!("node{} {}", if v.len() == 1 { "" } else { "s" }, l.join(" and "))
}

/// (An error of MySQL's has room for 511 bytes.)
pub fn why(s: &Seen) -> String {
    let silent: Vec<NodeId> = s.members.iter().map(|m| m.0).filter(|i| *i != s.me && !s.heard.contains(i)).collect();
    let one = |v: &[NodeId], a: &'static str, b: &'static str| if v.len() == 1 { a } else { b };
    let (does, its) = (one(&silent, "does", "do"), one(&silent, "its", "their"));
    if 2 * (s.heard.len() + 1) <= s.members.len() {
        return format!("This node has had no Peacekeeper with a majority for some seconds: {} {does} not answer it; try another node", nodes(&silent));
    }
    if s.crashed.is_empty() || silent.is_empty() {
        return "This node has had no Peacekeeper with a majority for some seconds; try another node".into();
    }
    format!(
        "No node can lead: {} crashed and may have forgotten writes confirmed from memory, and {} {does} not answer (down, cut off, or without {its} files). Start {} with {its} files if they are there. Nothing is thrown away: keep the directory of every node. docs/02-write-path.md, part 5",
        nodes(&s.crashed), nodes(&silent), nodes(&silent),
    )
}

/// Said in the log when it is another one, and once a minute.
#[derive(Default)]
pub struct Told(Option<(Instant, String)>);

impl Told {
    pub fn waits(&mut self, s: &Seen) {
        let w = why(s);
        if self.0.as_ref().is_none_or(|(at, was)| *was != w || at.elapsed() >= Duration::from_secs(60)) {
            eprintln!("nadb: {w}");
            self.0 = Some((Instant::now(), w.clone()));
        }
        *WHY.lock().unwrap_or_else(|p| p.into_inner()) = w;
    }
    pub fn led(&mut self) {
        if self.0.take().is_some() {
            WHY.lock().unwrap_or_else(|p| p.into_inner()).clear();
        }
    }
}

/// Empty: a node leads, or nobody knows of a reason yet.
pub fn now() -> String {
    WHY.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub const LOST: &str = "a majority of the nodes had crashed, and the cluster went on with what was on their disks: writes confirmed at `default` or `fast` in the last moment before may be missing, those at `instant` are not";

pub fn went_on() {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_secs());
    WENT_ON.store(t, Ordering::Relaxed);
    eprintln!("nadb: {LOST}");
}

/// For STATUS: the reason ("": none), and when it went on (0: it did not,
/// since this start).
pub fn json() -> String {
    format!("\"waits\":\"{}\",\"went_on\":{}", crate::server::esc(&now()), WENT_ON.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_nodes_and_fits_into_an_error() {
        let d = NodeKind::Data;
        let three = [(0, d), (1, d), (2, NodeKind::Witness)];
        let say = |me, heard: &[NodeId], crashed: &[NodeId]| why(&Seen { me, members: &three, heard: heard.to_vec(), crashed: crashed.to_vec() });
        for (me, other) in [(0, 2), (2, 0)] {
            let w = say(me, &[other], &[0]);
            assert!(w.starts_with("No node can lead: node 0 crashed") && w.contains("node 1 does not answer") && !w.contains("try another"), "{w}");
        }
        assert!(say(0, &[], &[]).contains("nodes 1 and 2 do not answer it; try another node"));
        assert!(say(0, &[1, 2], &[]).ends_with("try another node"));
        let five: Vec<_> = (0..5).map(|i| (100 + i, d)).collect();
        assert!(why(&Seen { me: 100, members: &five, heard: vec![101, 102], crashed: vec![100, 101, 102] }).len() < 500);
    }
}
