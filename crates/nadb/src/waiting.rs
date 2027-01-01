//! Why no node leads, said to whoever asks: in the log, in STATUS (`nadb
//! status`) and to a new MySQL connection. And that a cluster went on with
//! what was on its disks after a majority had crashed.

use nadb_core::{NodeId, NodeKind};
use nadb_store::disk::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static WHY: Mutex<String> = Mutex::new(String::new());
/// When the cluster went on after a majority had crashed. Every node keeps it,
/// in the file too, until a person says that it was seen: people restart nodes
/// just then. Those that had not crashed, or came later, have it from the
/// others (`heard`), and so that it was seen.
#[derive(Clone)]
struct WentOn {
    /// Unix seconds, all after `seen`.
    times: Vec<u64>,
    seen: u64,
    /// A peer's acknowledgement waiting for disk and the last save error.
    /// Until then STATUS shows the warnings and only the durable 'seen'.
    unsaved: Option<(u64, String)>,
}
static WENT_ON: Mutex<WentOn> = Mutex::new(WentOn { times: Vec::new(), seen: 0, unsaved: None });
/// Two nodes that say so within this time (s) mean the same crash.
const SAME: u64 = 60;
/// Held while that file is written.
static SAVING: Mutex<()> = Mutex::new(());
pub const FILE: &str = "went-on";
/// The node's directory.
pub static DIR: OnceLock<PathBuf> = OnceLock::new();

/// What this node knows of the others.
pub struct Seen<'a> {
    pub me: NodeId,
    pub members: &'a [(NodeId, NodeKind)],
    /// Said something just now.
    pub heard: Vec<NodeId>,
    /// Crashed and not voting yet; this node too, if it is one.
    pub crashed: Vec<NodeId>,
}

pub fn nodes(v: &[NodeId]) -> String {
    let l: Vec<String> = v.iter().map(|i| i.to_string()).collect();
    let (last, first) = l.split_last().map_or((String::new(), &[][..]), |(a, b)| (a.clone(), b));
    let first = if first.is_empty() { String::new() } else { format!("{} and ", first.join(", ")) };
    format!("node{} {first}{last}", if v.len() == 1 { "" } else { "s" })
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

pub const LOST: &str = "a majority of the nodes had crashed, or somebody gave a node up (nadb go-on), and the cluster went on with what was on the disks it had: writes confirmed at `default` or `fast` in the last moment before may be missing, those at `instant` are not";

fn kept() -> MutexGuard<'static, WentOn> {
    WENT_ON.lock().unwrap_or_else(|p| p.into_inner())
}

/// At the start: what was not seen yet.
pub fn load(dir: &Path) {
    let _ = DIR.set(dir.to_path_buf());
    match std::fs::read_to_string(dir.join(FILE)) {
        Ok(t) => {
            let number = |w: Option<&str>| w.and_then(|w| w.parse::<u64>().ok());
            let mut k = kept();
            k.seen = t.lines().filter_map(|l| number(l.strip_prefix("seen ")?.split(' ').next())).max().unwrap_or(0);
            k.times = t.lines().filter_map(|l| number(l.split(' ').next())).filter(|t| *t > k.seen).collect();
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => eprintln!("nadb: {}: {e}", dir.join(FILE).display()),
    }
    if let Some(at) = kept().times.last() {
        eprintln!("nadb: not seen by anybody yet (nadb status --seen): at {} UTC {LOST}", when(*at));
    }
}

enum Change {
    Recovered,
    Seen,
    Heard { last: u64, seen: u64 },
}

/// Serialize writers without holding up STATUS during I/O. Retry pending
/// peer updates even if the next poll has nothing new to report.
fn update(dir: &Path, change: Change) -> io::Result<()> {
    let _one = SAVING.lock().unwrap_or_else(|p| p.into_inner());
    let mut next = kept().clone();
    let pending = next.unsaved.take();
    if let Some((seen, _)) = pending {
        take_over(&mut next, 0, seen);
    }
    let changed = match change {
        Change::Recovered => {
            // Whatever the clock says, it is after what was seen.
            next.times.push(unix_now().max(next.seen + 1));
            true
        }
        Change::Seen => {
            let to = unix_now().max(next.times.last().copied().unwrap_or(0));
            take_over(&mut next, 0, to)
        }
        Change::Heard { last, seen } => take_over(&mut next, last, seen),
    };
    if !changed && pending.is_none() {
        return Ok(());
    }
    if let Err(e) = save(dir, &next) {
        if let Change::Heard { last, .. } = change {
            // Show a new warning even if we cannot keep it yet. Never
            // remove an earlier warning on the strength of a failed save.
            let mut k = kept();
            if next.times.contains(&last) && !k.times.contains(&last) {
                k.times.push(last);
                k.times.sort_unstable();
            }
            k.unsaved = Some((next.seen, e.to_string()));
        }
        return Err(e);
    }
    *kept() = next;
    Ok(())
}

fn save(dir: &Path, k: &WentOn) -> io::Result<()> {
    let seen = if k.seen > 0 { format!("seen {} {} UTC\n", k.seen, when(k.seen)) } else { String::new() };
    let text = k.times.iter().fold(seen, |s, t| s + &format!("{t} {} UTC: {LOST}\n", when(*t)));
    let tmp = dir.join("went-on.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    disk::rename(&tmp, &dir.join(FILE))?;
    disk::sync_dir(dir)
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_secs())
}

/// The loop must record the warning before going on with the recovered log.
pub fn went_on(dir: &Path) {
    update(dir, Change::Recovered).unwrap_or_else(|e| crate::die(&format!("cannot record recovery in {}: {e}", dir.join(FILE).display())));
    eprintln!("nadb: {LOST}");
}

/// What another node's STATUS says of it (room.rs asks every two seconds).
pub fn heard(status: &str) {
    let Some(dir) = DIR.get() else { return };
    let n = |k| crate::field(status, k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    if let Err(e) = update(dir, Change::Heard { last: n("went_on"), seen: n("went_on_seen") }) {
        eprintln!("nadb: {}: {e}. Will try again on the next status", dir.join(FILE).display());
    }
}

/// True if that was new.
fn take_over(k: &mut WentOn, last: u64, seen: u64) -> bool {
    let mut new = seen > k.seen;
    if new {
        k.seen = seen;
        k.times.retain(|t| *t > seen);
    }
    if last > k.seen && k.times.iter().all(|t| t.abs_diff(last) > SAME) {
        k.times.push(last);
        k.times.sort_unstable();
        new = true;
    }
    new
}

/// `nadb status --seen`: all up to now. The others hear of it.
pub fn seen(dir: &Path) -> io::Result<()> {
    update(dir, Change::Seen)
}

pub fn when(secs: u64) -> String {
    nadb_sql::eval::format_utc(secs * 1_000_000)[..19].to_string()
}

/// For STATUS: the reason ("": none); when the cluster last went on (0: never,
/// or it was seen), how often, and up to when it was seen.
pub fn json() -> String {
    let k = kept();
    let error = k.unsaved.as_ref().map_or_else(String::new, |(_, e)| {
        format!("\"went_on_error\":\"not saved on this node: {}\",", crate::server::esc(e))
    });
    format!("{},\"waits\":\"{}\",{error}\"went_on\":{},\"went_on_times\":{},\"went_on_seen\":{}", crate::copyroom::json(), crate::server::esc(&now()), k.times.last().unwrap_or(&0), k.times.len(), k.seen)
}

/// One sentence for all nodes that say so: (node, last time, how often).
pub fn told_by(nodes_: &[(NodeId, u64, u64)]) -> Option<String> {
    let last = nodes_.iter().map(|n| n.1).max()?;
    let often = match nodes_.iter().map(|n| n.2).max() {
        Some(n) if n > 1 => format!(", {n} times"),
        _ => String::new(),
    };
    let ids: Vec<NodeId> = nodes_.iter().map(|n| n.0).collect();
    let (who, last) = (nodes(&ids), when(last));
    Some(format!("{}{} say{}{often}, last at {last} UTC: {LOST}. This stays until somebody has seen it: nadb status --seen", who[..1].to_uppercase(), &who[1..], if ids.len() == 1 { "s" } else { "" }))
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
        assert_eq!(nodes(&[0, 1, 2]), "nodes 0, 1 and 2");
        assert!(why(&Seen { me: 100, members: &five, heard: vec![101, 102], crashed: vec![100, 101, 102] }).len() < 500);
    }

    #[test]
    fn it_stays_until_it_was_seen() {
        let d = std::env::temp_dir().join(format!("nadb-went-on-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let at = 1_766_998_800;
        *kept() = WentOn { times: vec![at - 3_600, at], seen: 5, unsaved: None };
        save(&d, &kept()).unwrap();
        *kept() = WentOn { times: vec![], seen: 0, unsaved: None };
        load(&d); // the next start
        assert!(json().ends_with("\"went_on\":1766998800,\"went_on_times\":2,\"went_on_seen\":5"), "{}", json());
        let said = told_by(&[(0, at, 2), (2, at - 1, 1)]).unwrap();
        assert!(said.starts_with("Nodes 0 and 2 say, 2 times, last at 2025-12-29 09:00:00 UTC: a majority"), "{said}");
        // A failed acknowledgement must not hide the warning in STATUS.
        assert!(seen(&d.join("missing")).is_err());
        assert_eq!(kept().times, [at - 3_600, at]);
        seen(&d).unwrap();
        *kept() = WentOn { times: vec![], seen: 0, unsaved: None };
        load(&d);
        assert!(kept().seen > at && kept().times.is_empty() && told_by(&[]).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Stop a separate process at the file sync and just after the recovery
    /// callback returns. It must never return with a warning still waiting for disk.
    #[test]
    fn a_second_crash_cannot_erase_a_reported_recovery() {
        use std::{env, fs, process::Command, sync::Arc, thread};

        const CHILD: &str = "NADB_TEST_RECOVERY_CHILD";
        struct Gate(PathBuf);
        impl disk::Watch for Gate {
            fn takes(&self, n: usize) -> usize { n }
            fn change(&self, change: disk::Change<'_>, act: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
                if matches!(change, disk::Change::Sync { .. }) {
                    fs::write(self.0.join("syncing"), "")?;
                    while !self.0.join("allow").exists() {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
                act()?;
                if matches!(change, disk::Change::SyncDir { .. }) {
                    fs::write(self.0.join("synced"), "")?;
                }
                Ok(())
            }
        }

        if let Some(dir) = env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            disk::watch(&dir, Some(Arc::new(Gate(dir.clone()))));
            went_on(&dir);
            fs::write(dir.join("returned"), json()).unwrap();
            loop { thread::park(); }
        }

        for allow in [false, true] {
            let dir = env::temp_dir().join(format!("nadb-recovery-{}-{allow}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            if allow {
                fs::write(dir.join("allow"), "").unwrap();
            }
            let mut child = Command::new(env::current_exe().unwrap())
                .args(["--exact", "waiting::tests::a_second_crash_cannot_erase_a_reported_recovery"])
                .env(CHILD, &dir).spawn().unwrap();
            let at = Instant::now();
            while at.elapsed() < Duration::from_secs(10) && !dir.join("returned").exists() {
                if !allow && dir.join("syncing").exists() {
                    thread::sleep(Duration::from_millis(100));
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            child.kill().unwrap();
            child.wait().unwrap();
            let returned = dir.join("returned").exists();
            let syncing = dir.join("syncing").exists();
            let synced = dir.join("synced").exists();
            let saved = fs::read_to_string(dir.join(FILE)).is_ok_and(|s| s.contains(LOST));
            fs::remove_dir_all(dir).unwrap();
            assert!(!returned || (synced && saved), "recovery was reported before the warning was durable");
            assert!(syncing && returned == allow && saved == allow);
        }
    }

    #[test]
    fn the_others_have_it_and_that_it_was_seen() {
        let mut k = WentOn { times: vec![], seen: 0, unsaved: None };
        assert!(take_over(&mut k, 1_000, 0) && k.times == [1_000]);
        assert!(!take_over(&mut k, 1_001, 0) && k.times == [1_000], "the same crash");
        assert!(take_over(&mut k, 2_000, 0) && k.times == [1_000, 2_000]);
        // It was down while somebody saw it: what it has does not come back.
        assert!(take_over(&mut k, 0, 1_500) && k.times == [2_000]);
        assert!(take_over(&mut k, 3_000, 2_500) && k.times == [3_000]);
        assert!(!take_over(&mut k, 2_000, 0) && k.times == [3_000], "it was seen");
    }
}
