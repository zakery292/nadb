//! What has to be in a node's directory (docs/02-write-path.md, 5): all of a
//! node's files, or none. With some of them gone a node could start as if it
//! had never logged, confirmed or voted what was in them, so it does not start.
//!
//! The file `node` says that a directory was made whole by a version that
//! knows this rule: from then on every part is there, also an empty log or a
//! base of 0. The vote file says it too (wal.rs), so that `node` cannot go
//! without being missed. A directory of an older version is told by its vote
//! file, which does not say so; it may lack `node`, `flushed` and `logbase`,
//! and gets them at its first start (`seal`).

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use nadb_core::{Index, NodeId, NodeKind};
use nadb_store::disk::{self, File};

use crate::codec::fnv64;
use crate::{snapshot, wal};

pub const NODE: &str = "node";

#[derive(Debug, PartialEq)]
pub enum Dir {
    Empty,
    Whole,
    /// Of an older version, with all that it has to have.
    Older,
}

fn text(id: NodeId, kind: NodeKind) -> String {
    let t = format!("nadb node 1\nid {id}\nkind {}\n", if kind == NodeKind::Data { "data" } else { "witness" });
    format!("{t}sum {:016x}\n", fnv64(t.as_bytes()))
}

/// The files of the log in `wal/`: the entries they start with.
fn segments(dir: &Path) -> io::Result<Vec<Index>> {
    let mut v = Vec::new();
    match fs::read_dir(dir.join("wal")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        l => {
            for f in l? {
                v.extend(f?.file_name().to_string_lossy().strip_prefix("seg-").and_then(|n| n.parse::<Index>().ok()));
            }
        }
    }
    v.sort_unstable();
    Ok(v)
}

/// What is known of a directory that is not empty. Reads only.
pub struct Parts {
    /// Made whole by a version that knows this rule.
    marked: bool,
    /// Names of the parts that have to be there and are not.
    pub gone: Vec<String>,
}

/// None: nothing of a node is there.
pub fn parts(dir: &Path) -> io::Result<Option<Parts>> {
    let there = |f: &str| dir.join(f).try_exists();
    let store = dir.join("store");
    let parts = ["hardstate", "wal", "store", "flushed", "logbase", NODE];
    let traces = ["log", "store.incoming", "store.old", "stopped-clean"];
    let mut any = false;
    for f in parts.iter().chain(&traces) {
        any |= there(f)?;
    }
    if !any {
        return Ok(None);
    }
    let marked = there(NODE)? || wal::vote_says_whole(dir)?;
    // (An install that was cut off between its two renames: `settle` ends it.)
    let base = wal::load_base(dir)?;
    let moving = !there("store")? && base.is_some() && snapshot::read_marker(dir) == base;
    let mut gone: Vec<String> = Vec::new();
    for f in parts {
        let need = marked || ["hardstate", "wal", "store"].contains(&f);
        if need && !there(f)? && !(f == "store" && moving) && !(f == "wal" && !marked && there("log")?) {
            gone.push(f.into());
        }
    }
    let first = base.unwrap_or_default().0 + 1;
    if there("wal")? {
        // (The one with the first entry after the base is always there, if
        // only empty.)
        if segments(dir)?.first().is_none_or(|s| *s > first) {
            gone.push(format!("wal/ from entry {first} on"));
        }
    }
    if there("store")? {
        if !store.join("MANIFEST").try_exists()? {
            gone.push("store/MANIFEST".into());
        } else {
            gone.extend(nadb_store::missing_tables(&store)?.into_iter().map(|t| format!("store/{t}")));
        }
    }
    Ok(Some(Parts { marked, gone }))
}

/// Reads only. An error: the node must not start with it.
pub fn look(dir: &Path, id: NodeId, kind: NodeKind) -> io::Result<Dir> {
    let Some(Parts { marked, gone }) = parts(dir)? else { return Ok(Dir::Empty) };
    if !gone.is_empty() {
        let older = if !marked && gone.iter().any(|g| g.starts_with("store")) { format!(" (Or it is of a version from before the order of texts had a number: then {}.)", crate::order::WAY) } else { String::new() };
        return Err(wal::damaged(format!("{} has files of a node, but not all: {} missing{older}", dir.display(), gone.join(", "))));
    }
    let said = if marked { String::from_utf8_lossy(&fs::read(dir.join(NODE))?).into_owned() } else { text(id, kind) };
    if said != text(id, kind) {
        let word = |k: &str| said.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("?").to_string();
        let (i, k) = (word("id "), word("kind "));
        let whose = i.parse().ok().zip(Some(if k == "data" { NodeKind::Data } else { NodeKind::Witness })).is_some_and(|(i, k)| said == text(i, k));
        return Err(wal::damaged(if whose { format!("{} is the directory of node {i} ({k}), and not of node {id} as it is in the settings", dir.display()) } else { format!("{} is damaged", dir.join(NODE).display()) }));
    }
    Ok(if marked { Dir::Whole } else { Dir::Older })
}

/// All parts are there and on the disk: say so. (The vote file last: once it
/// does, `node` must be there.)
pub fn seal(dir: &Path, id: NodeId, kind: NodeKind) -> io::Result<()> {
    if wal::load_base(dir)?.is_none() {
        wal::save_base(dir, (0, 0))?;
    }
    if !dir.join(NODE).try_exists()? {
        let tmp = dir.join("node.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(text(id, kind).as_bytes())?;
        f.sync_all()?;
        disk::rename(&tmp, &dir.join(NODE))?;
        disk::sync_dir(dir)?;
    }
    if !wal::vote_says_whole(dir)? {
        let vote = wal::load_hard_state(dir)?.ok_or_else(|| io::Error::other("no vote file to seal"))?;
        wal::save_hard_state(dir, &vote)?;
    }
    Ok(())
}

/// As the version before `node` leaves a directory, with this log.
#[cfg(test)]
pub fn as_older(dir: &Path, vote: &nadb_core::HardState, log: &[nadb_core::Entry]) {
    fs::write(dir.join(format!("wal/seg-{:020}", 1)), wal::older_records(log)).unwrap();
    for f in [NODE, "flushed", "logbase", "hardstate"] {
        fs::remove_file(dir.join(f)).unwrap();
    }
    wal::save_hard_state(dir, vote).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rebuild::{self, needs_copy};
    use crate::wal::Wal;
    use nadb_core::{Entry, HardState};
    use nadb_store::{Options, Store};
    use std::path::PathBuf;
    use NodeKind::{Data, Witness};

    /// A node that has run: a log that starts later, and tables.
    fn node(name: &str, kind: NodeKind, older: bool) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nadb-parts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        rebuild::found(&d, 0, kind).unwrap();
        if kind == Data {
            let mut s = Store::open(&d.join("store"), Options { mem_limit: 1 << 10, ..crate::order::options() }).unwrap();
            for v in 1..=60u64 {
                s.write(format!("k{v}").into_bytes(), v, Some(vec![1; 100]));
                s.set_applied(v);
                s.run_jobs_now().unwrap();
            }
        }
        let log = (1..=60).map(|i| Entry::new(1, i, vec![1; 100])).collect::<Vec<_>>();
        if older {
            as_older(&d, &HardState { term: 1, voted_for: Some(1) }, &log);
        } else {
            let (mut w, _, _) = Wal::open_with(&d, 1000).unwrap();
            w.append(&log).unwrap();
            w.sync().unwrap();
            w.set_base((30, 1)).unwrap();
        }
        d
    }

    fn files(d: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for f in fs::read_dir(d).unwrap() {
            let p = f.unwrap().path();
            if p.is_dir() { files(&p, out) } else { out.push((p.clone(), fs::read(&p).unwrap())) }
        }
        out.sort();
    }

    const PARTS: [&str; 9] = ["node", "hardstate", "logbase", "flushed", "wal", "segment", "store", "MANIFEST", "table"];

    fn part(p: &Path, d: &Path) -> &'static str {
        let rel = p.strip_prefix(d).unwrap().to_str().unwrap();
        match rel {
            _ if rel.starts_with("wal/") => "segment",
            "store/MANIFEST" => "MANIFEST",
            _ if rel.ends_with(".sst") => "table",
            _ => PARTS.iter().find(|x| **x == rel).unwrap_or_else(|| panic!("{rel} belongs to no part")),
        }
    }

    /// Every subset of the parts: all is whole, none is empty, and anything
    /// else is refused, says what is missing, and is left alone.
    #[test]
    fn every_subset() {
        for (kind, older) in [(Data, false), (Witness, false), (Data, true), (Witness, true)] {
            let d = node(&format!("sub-{kind:?}-{older}"), kind, older);
            let mut all = Vec::new();
            files(&d, &mut all);
            let had: Vec<&str> = PARTS.into_iter().filter(|p| ["wal", "store"].contains(p) || all.iter().any(|(f, _)| part(f, &d) == *p)).collect();
            assert_eq!(had.len(), 9 - (kind == Witness) as usize - 3 * older as usize, "{had:?}");
            let (mut whole, mut empty, mut refused) = (0, 0, 0);
            for bits in 0..1u32 << had.len() {
                let left = |p: &str| had.iter().position(|x| *x == p).is_some_and(|i| bits >> i & 1 == 1);
                // (What is in a directory goes with it.)
                if !left("wal") && left("segment") || !left("store") && (left("MANIFEST") || left("table")) {
                    continue;
                }
                fs::remove_dir_all(&d).unwrap();
                fs::create_dir_all(&d).unwrap();
                ["wal", "store"].iter().filter(|p| left(p)).for_each(|p| fs::create_dir(d.join(p)).unwrap());
                all.iter().filter(|(f, _)| left(part(f, &d))).for_each(|(f, b)| fs::write(f, b).unwrap());
                let (mut before, mut after) = (Vec::new(), Vec::new());
                files(&d, &mut before);
                let got = look(&d, 0, kind);
                files(&d, &mut after);
                assert!(before == after);
                let what: Vec<&&str> = had.iter().filter(|p| left(p)).collect();
                if bits == 0 {
                    assert_eq!(got.unwrap(), Dir::Empty);
                    assert!(needs_copy(&d, 0, kind).unwrap());
                    empty += 1;
                } else if what.len() == had.len() {
                    assert_eq!(got.unwrap(), if older { Dir::Older } else { Dir::Whole });
                    whole += 1;
                } else {
                    let e = got.expect_err(&format!("{kind:?}, older {older}, only {what:?}")).to_string();
                    let word = |p: &str| match p { "segment" => "wal/ from entry", "MANIFEST" => "store/MANIFEST", "table" => ".sst", p => p }.to_string();
                    assert!(had.iter().any(|p| !left(p) && e.contains(&word(p))), "{e}, but it has {what:?}");
                    assert!(needs_copy(&d, 0, kind).is_err());
                    refused += 1;
                }
            }
            assert_eq!((whole, empty), (1, 1));
            // (A lone file is there or not; wal/ is gone, empty or full;
            // store/ is gone, or there with any of what it had.)
            let files = if older { 1 } else { 4 };
            assert_eq!(refused, (1 << files) * 3 * if kind == Data { 5 } else { 3 } - 2);
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// Not only all of the log: any file of it, but for what a torn end is.
    #[test]
    fn log_that_starts_too_late() {
        let d = node("late", Witness, false);
        let first = segments(&d).unwrap()[0];
        fs::remove_file(d.join(format!("wal/seg-{first:020}"))).unwrap();
        assert!(look(&d, 0, Witness).unwrap_err().to_string().contains("wal/ from entry 31 on"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn of_another_node() {
        let d = node("other", Data, false);
        assert!(look(&d, 1, Data).unwrap_err().to_string().contains("the directory of node 0 (data), and not of node 1"));
        assert!(look(&d, 0, Witness).unwrap_err().to_string().contains("node 0 (data)"));
        fs::write(d.join(NODE), "nadb").unwrap();
        assert!(look(&d, 0, Data).unwrap_err().to_string().contains("node is damaged"));
        let _ = fs::remove_dir_all(&d);
    }

    /// An older directory is made whole by its first start; the vote stays.
    #[test]
    fn older_is_sealed() {
        for kind in [Data, Witness] {
            let d = node("seal", kind, true);
            assert_eq!(look(&d, 0, kind).unwrap(), Dir::Older);
            drop(Wal::open(&d).unwrap());
            seal(&d, 0, kind).unwrap();
            assert_eq!(look(&d, 0, kind).unwrap(), Dir::Whole);
            assert_eq!(wal::load_hard_state(&d).unwrap(), Some(HardState { term: 1, voted_for: Some(1) }));
            // From now on none of it may go.
            for f in [NODE, "flushed", "logbase"] {
                let b = fs::read(d.join(f)).unwrap();
                fs::remove_file(d.join(f)).unwrap();
                assert!(look(&d, 0, kind).unwrap_err().to_string().contains(f));
                fs::write(d.join(f), b).unwrap();
            }
            let _ = fs::remove_dir_all(&d);
        }
    }
}
