//! The order of texts in keys has a number (nadb_sql::collate::VERSION), one
//! for a whole cluster: keys of another order would be read wrongly without
//! an error. It is in the MANIFEST of a data directory, in the handshake
//! between nodes, before a copy of a state, and in a backup's format.

use std::io;
use std::path::Path;

use nadb_core::NodeId;
use nadb_store::still::Still;
use nadb_store::{order_of, Options, Store, NO_ORDER};

pub const OURS: u32 = nadb_sql::collate::VERSION;

/// What to do about data of another order.
pub const WAY: &str = "take the data over with mysqldump, into a new cluster (docs/11-backup.md, section 7)";
pub const ANOTHER: &str = "it has its texts in another order (another version of nadb); all nodes of a cluster, and their tools, must have the same (docs/11-backup.md, section 7)";

pub fn options() -> Options {
    Options { order: OURS, ..Options::default() }
}

/// A node's directory at the start: data of another order is refused, with
/// nothing changed; an empty one is marked as ours before anything is
/// written to it. So one that has a log and no number is an old one.
pub fn claim(dir: &Path) -> Result<(), String> {
    if ours(&dir.into())? {
        return Ok(());
    }
    if used(dir).map_err(|e| e.to_string())? {
        return Err(refusal(NO_ORDER));
    }
    Store::open(&dir.join("store"), options()).map(drop).map_err(|e| format!("store: {}", e))
}

/// Is there a store with our order? One with another is refused. Reads only.
pub fn ours(dir: &Still) -> Result<bool, String> {
    let mut known = false;
    // (A copy of a state may be about to take the store's place. A damaged
    // one says nothing here; start.rs finds that out if it is needed.)
    for (d, copy) in [("store", false), ("store.incoming", true), ("store.old", true)] {
        let d = dir.sub(d);
        match order_of(d.clone()) {
            Ok(Some(OURS)) => known = true,
            Ok(Some(other)) => return Err(refusal(other)),
            Err(e) if !copy => return Err(format!("{}: {}", d, e)),
            _ => {}
        }
    }
    Ok(known)
}

fn refusal(other: u32) -> String {
    let theirs = if other == NO_ORDER { "from before they had a number".to_string() } else { format!("number {}", other) };
    format!("the texts in this data are in another order ({}; this nadb has number {}). Nothing was changed. Start it with the nadb that wrote it, and {}", theirs, OURS, WAY)
}

/// Has a node ever run here? (Without a MANIFEST: one that was stopped
/// before its first tables were written has a log only.)
fn used(dir: &Path) -> io::Result<bool> {
    if ["hardstate", "logbase", "log"].iter().any(|f| dir.join(f).exists()) {
        return Ok(true);
    }
    for (d, start, end) in [("wal", "seg-", ""), ("store", "", ".sst")] {
        let list = match std::fs::read_dir(dir.join(d)) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for f in list {
            let n = f?.file_name().to_string_lossy().into_owned();
            if n.starts_with(start) && n.ends_with(end) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The first frame on a connection between nodes. (With a cluster key the
/// handshake has said the order already; without one this does.)
pub fn greeting(me: NodeId) -> [u8; 8] {
    let mut b = [0; 8];
    b[..4].copy_from_slice(&me.to_le_bytes());
    b[4..].copy_from_slice(&OURS.to_le_bytes());
    b
}

pub fn greeted(b: &[u8]) -> Option<NodeId> {
    let (from, order) = (b.get(..4)?, b.get(4..)?);
    (order == OURS.to_le_bytes()).then(|| NodeId::from_le_bytes(from.try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nadb-order-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Every file and what is in it.
    fn all(d: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.push((p.clone(), Vec::new()));
                out.extend(all(&p));
            } else {
                out.push((p.clone(), fs::read(&p).unwrap()));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_new_directory_is_marked_and_opens_again() {
        let d = dir("new");
        fs::write(d.join("tls-cert.pem"), "x").unwrap();
        fs::create_dir_all(d.join("wal")).unwrap();
        claim(&d).unwrap();
        assert_eq!(order_of(&d.join("store")).unwrap(), Some(OURS));
        fs::write(d.join("hardstate"), "x").unwrap();
        claim(&d).unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn data_of_a_later_format_is_told_apart_from_damage() {
        let d = dir("later");
        claim(&d).unwrap();
        let file = d.join("store/MANIFEST");
        let ours = fs::read(&file).unwrap();
        for (first, says) in [("NADBMAN4", "is in format 4, newer than this nadb can read"), ("NADBMANA", "format A, newer"), ("NADBMAN0", "corrupt"), ("XADBMAN4", "corrupt")] {
            let mut b = ours.clone();
            b[..8].copy_from_slice(first.as_bytes());
            fs::write(&file, &b).unwrap();
            let before = all(&d);
            let e = claim(&d).unwrap_err();
            assert!(e.contains(says), "{}: {}", first, e);
            let e = Store::open(&d.join("store"), options()).map(drop).unwrap_err().to_string();
            assert!(e.contains(says), "{}: {}", first, e);
            assert_eq!(all(&d), before);
        }
        // Damage behind our own mark stays damage.
        let mut b = ours;
        *b.last_mut().unwrap() ^= 1;
        fs::write(&file, &b).unwrap();
        assert!(claim(&d).unwrap_err().contains("MANIFEST is corrupt"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn data_of_another_order_is_refused_and_not_touched() {
        let mut old = b"NADBMAN2".to_vec();
        old.extend_from_slice(&[0; 40]);
        type Make<'a> = &'a dyn Fn(&Path);
        let cases: [(&str, Make); 7] = [
            ("log", &|d| { fs::create_dir_all(d.join("wal")).unwrap(); fs::write(d.join("wal/seg-00000000000000000001"), "x").unwrap() }),
            ("vote", &|d| fs::write(d.join("hardstate"), "x").unwrap()),
            ("legacy", &|d| fs::write(d.join("log"), "x").unwrap()),
            ("tables", &|d| { fs::create_dir_all(d.join("store")).unwrap(); fs::write(d.join("store/000001.sst"), "x").unwrap() }),
            ("manifest", &|d| { fs::create_dir_all(d.join("store")).unwrap(); fs::write(d.join("store/MANIFEST"), &old).unwrap() }),
            ("copy", &|d| { fs::create_dir_all(d.join("store.incoming")).unwrap(); fs::write(d.join("store.incoming/MANIFEST"), &old).unwrap() }),
            ("other", &|d| drop(Store::open(&d.join("store"), Options { order: OURS + 1, ..Options::default() }).unwrap())),
        ];
        for (name, make) in cases {
            let d = dir(name);
            make(&d);
            let before = all(&d);
            let e = claim(&d).unwrap_err();
            assert!(e.contains("another order") && e.contains("section 7"), "{}: {}", name, e);
            assert_eq!(all(&d), before, "{}", name);
            let _ = fs::remove_dir_all(&d);
        }
        let d = dir("store");
        drop(Store::open(&d, Options { order: OURS + 1, ..Options::default() }).unwrap());
        assert!(Store::open(&d, options()).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_greeting_of_another_order_is_refused() {
        assert_eq!(greeted(&greeting(7)), Some(7));
        assert_eq!(greeted(&7u32.to_le_bytes()), None);
        let mut b = greeting(7);
        b[4] += 1;
        assert_eq!(greeted(&b), None);
    }
}
