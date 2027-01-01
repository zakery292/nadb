//! Room on the disk. A node stops when a write to its disk fails; long before
//! that the Peacekeeper takes no more statements that make the data grow
//! (MySQL's 1021), so reads, DELETE and DROP go on and merges still have room.
//! Every node that is up counts: one that would stop for want of room leaves
//! the cluster with a copy less, and nobody chose that. (Who wants to go on
//! without it stops that node.)

use std::path::{Path, PathBuf};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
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

/// Where this node's data is.
static DATA: OnceLock<PathBuf> = OnceLock::new();

/// Names the file system of `dir` among those of all machines, for as long
/// as this one runs.
fn disk(dir: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(format!("{:016x}", crate::codec::fnv64(format!("{} {}", boot.trim(), dir.metadata().ok()?.dev()).as_bytes())))
    }
    #[cfg(not(unix))]
    None
}

/// The file system of this node's data, for its STATUS.
pub fn mine() -> Option<&'static str> {
    static MINE: OnceLock<Option<String>> = OnceLock::new();
    let data = DATA.get()?;
    MINE.get_or_init(|| disk(data)).as_deref()
}

/// A disk and how full it is: its name, free and total bytes.
type Seen = (Option<String>, u64, u64);

/// Do two of these share their room? By name; or (volumes of a pool, a
/// container's own files beside a volume) by figures that are the same. An
/// older node gives no name, and its figures are some seconds old.
fn shared(a: &Seen, b: &Seen) -> bool {
    let near = if a.0.is_some() && b.0.is_some() { 4 << 20 } else { 64 << 20 };
    (a.0.is_some() && a.0 == b.0) || (a.2 == b.2 && a.1.abs_diff(b.1) <= near)
}

/// Above the limit at which writes stop, for what is not data and may wait:
/// that limit ends a tenth higher, and the data grows meanwhile.
fn margin(least: u64) -> u64 {
    (least / 10).min(128 << 20) + (64 << 20)
}

fn seen(dir: &Path) -> Option<Seen> {
    room(dir).map(|(free, total)| (disk(dir), free, total))
}

/// The bytes a backup into `dir` has to leave free for the data of this node,
/// if that is on the same disk.
fn kept_here(dir: &Path) -> Option<u64> {
    let (to, data) = (seen(dir)?, seen(DATA.get()?)?);
    shared(&to, &data).then(|| LEAST.load(Relaxed)).map(|l| l + margin(l))
}

/// ... and for that of every node that answers: several can be on one
/// machine, and the command is none of them.
pub fn kept(dir: &Path, members: &[crate::cluster::Member]) -> u64 {
    let Some(to) = seen(dir) else { return 0 };
    let (tx, rx) = std::sync::mpsc::channel();
    for m in members {
        let (tx, addr) = (tx.clone(), m.client_addr());
        let _ = nadb_store::threads::detached(std::thread::Builder::new().stack_size(crate::server::SMALL_STACK), move || {
            let _ = tx.send(crate::request_wait(&addr, "STATUS", Duration::from_secs(2)).unwrap_or_default());
        });
    }
    drop(tx);
    rx.iter().filter_map(|s| kept_for(&to, &s)).chain(kept_here(dir)).max().unwrap_or(0)
}

fn kept_for(to: &Seen, status: &str) -> Option<u64> {
    let n = |k| crate::field(status, k).and_then(|v| v.parse::<u64>().ok());
    let total = n("fs_total_bytes")?;
    let data = (crate::field(status, "disk").map(String::from), n("fs_free_bytes")?, total);
    shared(to, &data).then(|| n("disk_least_bytes").unwrap_or_else(|| usual(total))).map(|l| l + margin(l))
}

/// Why `more` bytes may not go into `dir` with `keep` to stay free there.
pub fn too_full(dir: &Path, keep: u64, more: u64) -> Option<String> {
    let (free, _) = room(dir).filter(|_| keep > 0)?;
    (free < keep.saturating_add(more)).then(|| format!("the data of a node is on the same disk, which has {} MiB free; {} MiB stay free there, so that the cluster goes on taking writes. Free some space, or use a folder on another disk", free >> 20, keep >> 20))
}

/// The same before one begins, for the data of this node alone.
pub fn no_room(dir: &Path) -> Option<String> {
    too_full(dir, kept_here(dir)?, 0)
}

/// May files that only wait to be read (mysql/cursor.rs) have `more` bytes
/// beside the data, when they have `had` already? They end where a backup does, above
/// the limit for writes, and get a quarter of what is free above that: so
/// the data still has most of it, also while `free` is some seconds old.
pub fn for_waiting(had: u64, more: u64) -> bool {
    let Some((free, _)) = DATA.get().and_then(|d| room(d)) else { return had + more <= 1 << 30 };
    let least = LEAST.load(Relaxed);
    quarter(free, least + margin(least), had, more)
}

fn quarter(free: u64, keep: u64, had: u64, more: u64) -> bool {
    had + more <= (free + had).saturating_sub(keep) / 4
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
    let _ = DATA.set(dir.clone());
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
    fn a_backup_keeps_room_for_data_on_its_own_disk_only() {
        const M: u64 = 1 << 20;
        let to = |name: &str, free| (Some(name.to_string()), free * M, 1000 * M);
        let says = |disk: &str, free: u64, least: &str| format!(r#"{{"ok":true,"sys":{{{disk}"fs_free_bytes":{},"fs_total_bytes":{},"disk_least_bytes":{least}}}}}"#, free * M, 1000 * M);
        let at = r#""disk":"a","#;
        assert_eq!(kept_for(&to("a", 500), &says(at, 300, "20971520")), Some(20 * M + 2 * M + 64 * M));
        assert_eq!(kept_for(&to("b", 500), &says(at, 300, "20971520")), None, "another disk");
        assert!(kept_for(&to("b", 302), &says(at, 300, "0")).is_some(), "another volume with the same room");
        // (0.1.5 has no name for it, and may not have measured yet.)
        assert_eq!(kept_for(&to("b", 330), &says("", 300, "null")), Some(50 * M + 5 * M + 64 * M));
        assert_eq!(kept_for(&to("b", 500), &says("", 300, "null")), None);
        assert_eq!(kept_for(&to("a", 500), ""), None);
        assert!(too_full(Path::new("/"), u64::MAX, 1).unwrap().contains("stay free"));
        assert_eq!(too_full(Path::new("/"), 0, u64::MAX), None);
        assert_eq!(disk(Path::new("/")), disk(Path::new("/")));
    }

    #[test]
    fn rows_that_wait_leave_most_of_the_room_to_the_data() {
        // (100 MiB and more above the limit for writes, never at it.)
        assert!(quarter(500, 100, 0, 100) && !quarter(500, 100, 0, 101));
        assert!(quarter(400, 100, 100, 0) && !quarter(400, 100, 100, 1), "what they have counts as theirs");
        assert!(!quarter(99, 100, 0, 1) && !quarter(100, 100, 0, 1));
        assert!(margin(1 << 30) > 1 << 26);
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
