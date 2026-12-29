//! `nadb log`: look at a node's log, compare those of a cluster, and give up
//! entries that nobody has any more (docs/02-write-path.md, 5).

use std::path::Path;
use std::time::{Duration, Instant};

use nadb_core::{Index, NodeKind};
use nadb_store::disk;

use crate::cluster::Member;
use crate::{field, parts, request_wait, wal};

pub const RUNNING: &str = "running.lock";

/// Held as long as a node or this tool works on `dir`.
pub fn alone(dir: &Path, wait: Duration) -> Result<std::fs::File, String> {
    let at = dir.join(RUNNING);
    let start = Instant::now();
    let mut told = false;
    loop {
        // A refused start can remove a lock file it made. Reopen by name
        // after sleeping so we do not take a lock on a file that is gone.
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&at).map_err(|e| format!("{}: {}", at.display(), e))?;
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("{}: {}", at.display(), e)),
            Err(std::fs::TryLockError::WouldBlock) => {}
        }
        let left = wait.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(format!("a node is running with {}", dir.display()));
        }
        if !told {
            eprintln!("nadb: waiting for the lock on {} (up to {} s)", dir.display(), wait.as_secs());
            told = true;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// `nadb log --dir DIR`.
pub fn show(dir: &Path) -> Result<String, String> {
    let err = |e: std::io::Error| format!("{}: {}", dir.display(), e);
    let gone = parts::parts(&dir.into()).map_err(err)?.ok_or_else(|| format!("{} has no files of a node", dir.display()))?.gone;
    let l = wal::look(&dir.into()).map_err(err)?;
    let mut out = String::new();
    if !gone.is_empty() {
        out += &format!("MISSING     {} (the node does not start; what follows is only what the rest says)\n", gone.join(", "));
    }
    for d in ["store", "store.incoming", "store.old"].iter().filter(|d| **d != "store" && dir.join(d).exists() || **d == "store" && !gone.iter().any(|g| g.starts_with("store"))) {
        let is = nadb_store::check(&dir.join(d).into(), crate::order::OURS, false).map_or_else(|e| format!("not whole: {e}"), |c| format!("rows up to entry {}", c.checkpoint));
        if *d != "store" || !is.starts_with("rows") {
            out += &format!("{d:<11} {is}\n");
        }
    }
    out += &format!("log base    {} (term {})\nlast entry  {} (term {})\nsynced to   {}\n", l.base.0, l.base.1, l.last.0, l.last.1, l.synced.max(l.last.0));
    match l.damage {
        None if gone.iter().any(|g| g.starts_with("wal")) => out += "of the log itself nothing can be said",
        None => out += "the log is whole",
        Some(d) => {
            out += &d;
            if l.synced > l.last.0 {
                out += &format!("\nEntries {}..{} are lost here. Whether another node has them: nadb log compare", l.last.0 + 1, l.synced);
            }
        }
    }
    Ok(out)
}

/// `nadb log cut --dir DIR --drop FROM..TO`: the node gives those up. The
/// range has to be exactly what goes, so that nobody gives up more than he
/// has read about.
pub fn cut(dir: &Path, range: &str) -> Result<String, String> {
    let (from, to) = range.split_once("..").and_then(|(a, b)| Some((a.parse::<Index>().ok()?, b.parse::<Index>().ok()?))).ok_or("--drop FROM..TO: the first and the last entry to give up")?;
    let err = |e: std::io::Error| format!("{}: {}", dir.display(), e);
    if !dir.join("hardstate").exists() {
        return Err(format!("{} is no node's directory", dir.display()));
    }
    // (New files of root's, say, the node could not open.)
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = |p: &Path| std::fs::metadata(p).map(|m| m.uid()).map_err(err);
        if uid(dir)? != uid(Path::new("/proc/self"))? {
            return Err(format!("run this as the user whose {} is (for the service: sudo -u nadb nadb log cut ...)", dir.display()));
        }
    }
    let _one = alone(dir, Duration::ZERO)?;
    // (A log that is gone can be given up; without the rest there is no node.)
    let gone = parts::parts(&dir.into()).map_err(err)?.map_or(Vec::new(), |p| p.gone);
    let mut rest: Vec<String> = gone.into_iter().filter(|g| !g.starts_with("wal")).collect();
    let good = |d: &str| nadb_store::check(&dir.join(d).into(), crate::order::OURS, false).is_ok();
    if rest.is_empty() && !["store", "store.incoming", "store.old"].into_iter().any(good) {
        rest.push("a store that can be opened".into());
    }
    if !rest.is_empty() {
        return Err(format!("{}: {} missing: giving up entries does not mend that. Nothing was changed", dir.display(), rest.join(", ")));
    }
    let l = wal::look(&dir.into()).map_err(err)?;
    let end = l.synced.max(l.last.0);
    if from == 0 || from > to || to != end {
        return Err(format!("this log knows of entries up to {end}, so what goes is FROM..{end}. Nothing was changed"));
    }
    let keep = from - 1;
    if keep < l.base.0 || keep > l.last.0 {
        return Err(format!("this log can end anywhere from {} to {}. Nothing was changed", l.base.0, l.last.0));
    }
    let store = nadb_store::checkpoint_of(&dir.join("store")).map_err(err)?.unwrap_or(0);
    if store > keep {
        return Err(format!("this node's tables hold the rows up to entry {store} already. Nothing was changed"));
    }
    // The old files stay, beside the new ones.
    let old = dir.join(format!("log-before-cut-{from}-{to}"));
    std::fs::create_dir(&old).map_err(|e| format!("{}: {}. Nothing was changed", old.display(), e))?;
    std::fs::create_dir(old.join("wal")).map_err(err)?;
    let mut files: Vec<_> = [parts::NODE, "flushed", "stopped-clean", "logbase", "hardstate"].iter().map(|f| Path::new(f).to_path_buf()).filter(|f| dir.join(f).exists()).collect();
    match std::fs::read_dir(dir.join("wal")) {
        Ok(l) => files.extend(l.flatten().map(|f| Path::new("wal").join(f.file_name()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(err(e)),
    }
    for f in files {
        std::fs::copy(dir.join(&f), old.join(&f)).and_then(|_| std::fs::File::open(old.join(&f))?.sync_all()).map_err(err)?;
    }
    [&old.join("wal"), &old, dir].into_iter().try_for_each(|d| disk::sync_dir(d)).map_err(err)?;
    wal::give_up_after(dir, keep).map_err(err)?;
    let said = format!("entries {from}..{to} given up; the log ends at entry {keep}. The files as they were: {}", old.display());
    let log = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(old.join("why"))?;
        writeln!(f, "{said}")?;
        f.sync_all()
    };
    log().map_err(err)?;
    Ok(said)
}

/// `nadb log compare`: what every member says of its log. Asks only.
pub fn compare(c: &[Member]) -> String {
    let said: Vec<_> = std::thread::scope(|s| {
        let asked: Vec<_> = c.iter().map(|m| (m, s.spawn(|| request_wait(&m.client_addr(), "STATUS", Duration::from_secs(5)).map_err(|e| e.to_string())))).collect();
        asked.into_iter().map(|(m, t)| (m, t.join().unwrap_or_else(|_| Err("asking failed".into())))).collect()
    });
    let mut out = format!("{:<5} {:<8} {:>10} {:>10} {:>10}  {}\n", "node", "kind", "base", "last", "its term", "rows");
    let (mut rows, mut known, mut down) = (0, 0, Vec::new());
    for (m, r) in said {
        let kind = if m.kind == NodeKind::Data { "data" } else { "witness" };
        match r {
            Ok(r) => {
                let n = |k| field(&r, k).and_then(|v| v.parse::<Index>().ok());
                let show = |v: Option<u64>| v.map_or("?".into(), |v| v.to_string());
                let last = n("last").unwrap_or(0);
                known = known.max(last);
                let has = if m.kind == NodeKind::Data {
                    rows = rows.max(last);
                    format!("up to {last}")
                } else {
                    "none: it only knows that the entries exist".into()
                };
                out += &format!("{:<5} {:<8} {:>10} {:>10} {:>10}  {}\n", m.id, kind, show(n("log_base")), last, show(n("last_term")), has);
            }
            Err(e) => {
                down.push(m.id.to_string());
                out += &format!("{:<5} {:<8} {:>10} {:>10} {:>10}  unknown ({e})\n", m.id, kind, "?", "?", "?");
            }
        }
    }
    if known > rows {
        out += &format!("\nA witness knows of entries {}..{known}, and no data node that answers has their rows.\n", rows + 1);
    }
    if !down.is_empty() {
        out += &format!("\nNot reached: node {}. What it has is unknown; on its machine, stopped: nadb log --dir DIR\n", down.join(", "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nadb_core::{Entry, HardState};

    #[test]
    fn looks_and_cuts() {
        let d = std::env::temp_dir().join(format!("nadb-logtool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(show(&d).unwrap_err().contains("no files of a node"));
        crate::rebuild::found(&d, 0, NodeKind::Data).unwrap();
        wal::save_hard_state(&d, &HardState { term: 2, voted_for: None }).unwrap();
        let (mut w, _, _) = wal::Wal::open(&d).unwrap();
        for i in 1..=9 {
            w.append(&[Entry::new(1 + i / 6, i, vec![i as u8; 40])]).unwrap();
            w.sync().unwrap();
        }
        drop(w);
        let whole = show(&d).unwrap();
        assert!(whole.contains("last entry  9 (term 2)") && whole.contains("is whole"), "{whole}");
        // Damaged in the middle: 6 and 7 are there, and what follows is not.
        let seg = d.join("wal").join(format!("seg-{:020}", 1));
        let mut b = std::fs::read(&seg).unwrap();
        let at = b.windows(40).position(|w| w == [8; 40]).unwrap();
        b[at] ^= 1;
        std::fs::write(&seg, &b).unwrap();
        assert!(wal::Wal::open(&d).is_err());
        let said = show(&d).unwrap();
        assert!(said.contains("last entry  7") && said.contains("Entries 8..9 are lost here"), "{said}");
        for no in ["8..8", "9..9", "8..10", "0..9", "x", "9..8"] {
            assert!(cut(&d, no).is_err(), "{no}");
            assert_eq!(std::fs::read(&seg).unwrap(), b);
        }
        let running = alone(&d, Duration::ZERO).unwrap();
        assert!(cut(&d, "8..9").unwrap_err().contains("running"));
        drop(running);
        cut(&d, "8..9").unwrap();
        assert_eq!(std::fs::read(d.join("log-before-cut-8-9/wal").join(seg.file_name().unwrap())).unwrap(), b);
        // More than was damaged, and it opens and goes on.
        cut(&d, "6..7").unwrap();
        let (mut w, _, es) = wal::Wal::open(&d).unwrap();
        assert_eq!(es.len(), 5);
        w.append(&[Entry::new(3, 6, vec![1; 40])]).unwrap();
        w.sync().unwrap();
        drop(w);
        assert!(show(&d).unwrap().contains("last entry  6 (term 3)"));
        // Parts that are gone are named; without its log it knows how far it went.
        std::fs::remove_dir_all(d.join("wal")).unwrap();
        let said = show(&d).unwrap();
        assert!(said.contains("MISSING     wal (") && said.contains("Entries 1..6 are lost here"), "{said}");
        std::fs::remove_file(d.join("flushed")).unwrap();
        let said = show(&d).unwrap();
        assert!(said.contains("MISSING     wal, flushed (") && said.contains("nothing can be said"), "{said}");
        assert!(cut(&d, "1..6").unwrap_err().contains("flushed missing"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
