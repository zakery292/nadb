//! Room on the disk. A node stops when a write to its disk fails; long before
//! that the Peacekeeper takes no more statements that make the data grow
//! (MySQL's 1021), so reads, DELETE and DROP go on and merges still have room.
//! Every node that is up counts: one that would stop for want of room leaves
//! the cluster with a copy less, and nobody chose that. (Who wants to go on
//! without it stops that node.)

use std::path::Path;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nadb_core::NodeId;
use nadb_sql::ast::Stmt;

/// This node's disk.
static LOW: AtomicBool = AtomicBool::new(false);
static FREE: AtomicU64 = AtomicU64::new(u64::MAX);
static LEAST: AtomicU64 = AtomicU64::new(0);

/// The nodes that are low, with their free bytes and when that was seen.
static NODES: Mutex<BTreeMap<NodeId, (u64, Instant)>> = Mutex::new(BTreeMap::new());
static ANY: AtomicBool = AtomicBool::new(false);

/// What another node said counts for so long without a word from it: one that
/// is only slow stays low, one that is down does not hold the others up.
const HOLDS: Duration = Duration::from_secs(10);

/// Is a node low?
pub fn low() -> bool {
    ANY.load(Relaxed)
}

/// Free bytes here, how many are to stay free, and is it low; None: not measured.
pub fn here() -> Option<(u64, u64, bool)> {
    Some((FREE.load(Relaxed), LEAST.load(Relaxed), LOW.load(Relaxed))).filter(|h| h.0 != u64::MAX)
}

/// `free`: Some if the node is low, None if it has room.
fn said(node: NodeId, free: Option<u64>) {
    let mut n = NODES.lock().unwrap_or_else(|p| p.into_inner());
    let had = match free {
        Some(f) => n.insert(node, (f, Instant::now())).is_some(),
        None => n.remove(&node).is_some(),
    };
    ANY.store(!n.is_empty(), Relaxed);
    if had != free.is_some() {
        match free {
            Some(f) => eprintln!("nadb: the disk of node {} is nearly full ({} MiB free): statements that make the data grow are refused (1021)", node, f >> 20),
            None => eprintln!("nadb: the disk of node {} has room again, or the node is down", node),
        }
    }
}

/// A message of node `id` came, of whatever kind: what it said last stays.
/// (Its STATUS can be out of reach while it copies the log as ever.)
pub fn heard(id: NodeId) {
    if low() {
        if let Some(n) = NODES.lock().unwrap_or_else(|p| p.into_inner()).get_mut(&id) {
            n.1 = Instant::now();
        }
    }
}

/// Forgets what is older than `HOLDS`.
fn expire(now: Instant) {
    let old: Vec<NodeId> = NODES.lock().unwrap_or_else(|p| p.into_inner()).iter().filter(|(_, (_, at))| now.duration_since(*at) > HOLDS).map(|(id, _)| *id).collect();
    old.into_iter().for_each(|id| said(id, None));
}

/// Free and total bytes for this user where `dir` is.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn room(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn statvfs(path: *const std::ffi::c_char, to: *mut [u64; 32]) -> i32;
    }
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s = [0u64; 32];
    // Safety: it fills in a struct of 112 bytes (all of its first five fields
    // are 64 bits wide: block size, fragment size, blocks, free, available).
    (unsafe { statvfs(path.as_ptr(), &mut s) } == 0).then(|| (s[4].saturating_mul(s[1]), s[2].saturating_mul(s[1])))
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
pub fn room(_: &Path) -> Option<(u64, u64)> {
    None
}

/// What stays free without `--min-free-mb`: a twentieth of the disk, at most 1 GiB.
fn usual(total: u64) -> u64 {
    (total / 20).min(1 << 30)
}

/// Is it low now, with `least` to stay free? (It ends a tenth above that, at most 128 MiB, so
/// that it does not come and go with every merge.)
fn is_low(was: bool, free: u64, least: u64) -> bool {
    free < if was { least + (least / 10).min(128 << 20) } else { least }
}

/// Looks every second, and asks the others every two. `least`: bytes to stay
/// free (0: never low).
pub fn watch(me: NodeId, dir: &Path, least: Option<u64>, others: Vec<(NodeId, String)>) {
    let dir = dir.to_path_buf();
    let look = move || {
        let Some((_, total)) = room(&dir) else { return };
        let least = least.unwrap_or_else(|| usual(total));
        // What is not needed goes before anything is refused.
        nadb_store::slim::keep(least);
        let (files, bytes) = nadb_store::slim::make_room(&dir);
        if files > 0 {
            eprintln!("nadb: little room on the disk here: {files} files of rows without long values ({} MiB) were deleted, reads go on without them; they are made again when there is room", bytes >> 20);
        }
        let Some((free, _)) = room(&dir) else { return };
        FREE.store(free, Relaxed);
        LEAST.store(least, Relaxed);
        let was = LOW.load(Relaxed);
        let now = is_low(was, free, least);
        if was != now {
            LOW.store(now, Relaxed);
            eprintln!("nadb: {} MiB free on the disk here, {} are to stay free (--min-free-mb)", free >> 20, least >> 20);
        }
        if was || now {
            said(me, now.then_some(free));
        }
    };
    look();
    let _ = std::thread::Builder::new().name("room".into()).stack_size(crate::server::SMALL_STACK).spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        look();
        expire(Instant::now());
    });
    for (id, addr) in others {
        let _ = std::thread::Builder::new().name("room".into()).stack_size(crate::server::SMALL_STACK).spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            // An empty poll still retries a warning we could not save.
            let s = crate::request_wait(&addr, "STATUS", Duration::from_secs(2)).unwrap_or_default();
            crate::waiting::heard(&s);
            // (A node of before this says nothing of it.)
            match crate::field(&s, "disk_low") {
                Some("true") => said(id, Some(crate::field(&s, "fs_free_bytes").and_then(|f| f.parse().ok()).unwrap_or(0))),
                Some(_) => said(id, None),
                None => {}
            }
        });
    }
}

/// Why `st` cannot be taken now, if it would make the data grow.
pub fn refuses(st: &Stmt) -> Option<String> {
    (low() && matches!(st, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Load(_) | Stmt::AlterTable(_) | Stmt::CreateTable(_) | Stmt::CreateView(_))).then(full)
}

pub fn full() -> String {
    let n: Vec<String> = NODES.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|(id, (free, _))| format!("node {} has {} MiB free", id, free >> 20)).collect();
    format!("Disk full ({}); free some space, DELETE and DROP are still taken (errno: 28 - No space left on device)", n.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_node_counts_until_it_says_otherwise_or_is_gone() {
        assert!(!low());
        said(1, Some(5 << 20));
        said(2, Some(7 << 20));
        assert!(low() && full().contains("node 1 has 5 MiB free, node 2 has 7 MiB free"));
        said(1, None);
        assert!(low());
        expire(Instant::now());
        assert!(low());
        let said_at = NODES.lock().unwrap()[&2].1;
        std::thread::sleep(Duration::from_millis(20));
        heard(2);
        heard(3);
        expire(said_at + HOLDS + Duration::from_millis(10));
        assert!(low(), "it was heard from since");
        expire(Instant::now() + HOLDS + Duration::from_secs(1));
        assert!(!low());
    }

    #[test]
    fn it_is_low_until_a_tenth_more_is_free() {
        assert!(!is_low(false, 100, 100));
        assert!(is_low(false, 99, 100));
        assert!(is_low(true, 109, 100));
        assert!(!is_low(true, 110, 100));
        assert!(!is_low(false, 0, 0));
        assert_eq!((usual(1 << 30), usual(1 << 40)), ((1 << 30) / 20, 1 << 30));
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn the_room_is_what_df_says() {
        let (free, total) = room(Path::new("/")).unwrap();
        let out = std::process::Command::new("df").args(["-B1", "--output=avail,size", "/"]).output().unwrap();
        let n: Vec<u64> = String::from_utf8_lossy(&out.stdout).lines().nth(1).unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();
        assert_eq!(total, n[1]);
        assert!(free.abs_diff(n[0]) < 1 << 30);
    }
}
