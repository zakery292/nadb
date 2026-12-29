use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use nadb_power::test_dir;
use nadb_store::{Options, Store};

use super::*;

type Files = BTreeMap<PathBuf, Vec<u8>>;

fn files(d: &Path) -> Files {
    let mut out = Files::new();
    for f in fs::read_dir(d).unwrap() {
        let p = f.unwrap().path();
        if p.is_dir() {
            out.insert(p.clone(), Vec::new());
            out.extend(files(&p));
        } else {
            out.insert(p.clone(), fs::read(&p).unwrap());
        }
    }
    out
}

/// A store with all writes up to `at`, as the files in it.
fn store(at: Index) -> Files {
    let d = test_dir("start-store");
    let _ = fs::remove_dir_all(&d);
    let mut s = Store::open(&d, Options { ..order::options() }).unwrap();
    s.load(b"at".to_vec(), at, at.to_string().into_bytes());
    s.finish_load(at).unwrap();
    drop(s);
    let got = files(&d).into_iter().map(|(p, b)| (p.strip_prefix(&d).unwrap().to_path_buf(), b)).collect();
    fs::remove_dir_all(&d).unwrap();
    got
}

fn put(d: &Path, what: &Files) {
    fs::create_dir_all(d).unwrap();
    what.iter().for_each(|(p, b)| fs::write(d.join(p), b).unwrap());
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Harm {
    None,
    NoTable,
    NoManifest,
    /// Found only by reading all of it.
    Block,
}
use Harm::*;

/// Up to where it goes, and what is wrong with it.
type Is = Option<(Index, Harm)>;

fn make(d: &Path, is: Is, stores: &BTreeMap<Index, Files>) {
    let Some((at, harm)) = is else { return };
    put(d, &stores[&at]);
    let table = d.join("000001.sst");
    match harm {
        None => {}
        NoTable => fs::remove_file(table).unwrap(),
        NoManifest => fs::remove_file(d.join("MANIFEST")).unwrap(),
        Block => {
            let mut b = fs::read(&table).unwrap();
            b[7] ^= 1;
            fs::write(&table, b).unwrap();
        }
    }
}

const TERM: Term = 2;
const BASE: (Index, Term) = (30, 1);
const LAST: Index = 60;

/// Every state of the three stores beside a log of 31..60: what is used is
/// whole and goes with the log, or the start is refused and nothing changed.
#[test]
fn every_state_of_an_install() {
    let d = test_dir("start-all");
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    rebuild::found(&d, 0, NodeKind::Data).unwrap();
    wal::save_hard_state(&d, &HardState { term: TERM, voted_for: Option::None }).unwrap();
    let (mut w, _, _) = Wal::open(&d).unwrap();
    w.append(&(1..=LAST).map(|i| Entry::new(1, i, vec![1; 20])).collect::<Vec<_>>()).unwrap();
    w.sync().unwrap();
    w.set_base(BASE).unwrap();
    w.sync_mark().unwrap();
    drop(w);
    fs::remove_dir_all(d.join("store")).unwrap();
    let node = files(&d);
    let stores: BTreeMap<Index, Files> = [20, 30, 40, 80].into_iter().map(|at| (at, store(at))).collect();
    let harms = [None, NoTable, NoManifest, Block];
    let with = |ats: &[Index]| -> Vec<Is> { std::iter::once(Option::None).chain(ats.iter().flat_map(|a| harms.map(|h| Some((*a, h))))).collect() };
    let marks: [Option<(Index, Term)>; 5] = [Option::None, Some(BASE), Some((80, 2)), Some((30, 9)), Some((80, 3))];
    let (mut used, mut refused, mut back, mut ahead) = (0, 0, 0, 0);
    for live in with(&[20, 40]) {
        for old in with(&[20, 40]) {
            for copy in with(&[30, 80]) {
                for mark in marks {
                    if copy.is_none() && mark.is_some() {
                        continue;
                    }
                    let what = format!("store {live:?}, store.incoming {copy:?} marked {mark:?}, store.old {old:?}");
                    fs::remove_dir_all(&d).unwrap();
                    fs::create_dir_all(&d).unwrap();
                    for (p, b) in &node {
                        if p.file_name().unwrap() == "wal" { fs::create_dir(p).unwrap() } else { fs::write(p, b).unwrap() }
                    }
                    make(&d.join("store"), live, &stores);
                    make(&d.join("store.old"), old, &stores);
                    make(&snapshot::incoming_dir(&d), copy, &stores);
                    if let Some((at, t)) = mark {
                        snapshot::write_marker(&d, at, t).unwrap();
                    }
                    // What must come: (store at, log base, its end).
                    let goes = |is: Is| matches!(is, Some((40, None)));
                    let copy_good = copy.is_some_and(|c| c.1 == None && mark.is_some_and(|m| m.0 == c.0));
                    let own_read = mark.is_some_and(|m| m.0 >= BASE.0) || matches!(old, Some((40, h)) if h != NoManifest);
                    let want = if mark == Some((30, 9)) {
                        Option::None
                    } else if copy_good && mark == Some(BASE) {
                        Some((30, BASE, LAST))
                    } else if copy_good && mark == Some((80, 2)) {
                        ahead += 1;
                        Some((80, (80, 2), 80))
                    } else if goes(live) || live == Some((40, Block)) && !own_read {
                        Some((40, BASE, LAST))
                    } else if goes(old) && !(live.is_some() && copy.is_some()) {
                        back += 1;
                        Some((40, BASE, LAST))
                    } else {
                        Option::None
                    };
                    let before = files(&d);
                    let seen = look(&d, 0, NodeKind::Data);
                    assert!(files(&d) == before, "{what}: looking changed it");
                    let Some((at, base, last)) = want else {
                        let e = seen.err().unwrap_or_else(|| panic!("{what}: not refused")).to_string();
                        assert!(e.contains("Nothing was changed") && e.contains("store"), "{what}: {e}");
                        refused += 1;
                        continue;
                    };
                    used += 1;
                    let mut seen = seen.unwrap_or_else(|e| panic!("{what}: {e}")).unwrap();
                    // (Twice: the second start finds what the first one left.)
                    for _ in 0..2 {
                        let (hard, _, b, es) = open(&d, 0, NodeKind::Data, wal::SEGMENT_BYTES, seen).unwrap_or_else(|e| panic!("{what}: {e}"));
                        assert_eq!((hard.term, b, b.0 + es.len() as Index), (TERM, base, last), "{what}");
                        assert_eq!(nadb_store::checkpoint_of(&d.join("store")).unwrap(), Some(at), "{what}");
                        seen = look(&d, 0, NodeKind::Data).unwrap_or_else(|e| panic!("{what}, second start: {e}")).unwrap();
                        assert_eq!(seen.plan, Plan::Keep, "{what}");
                    }
                    let _ = open(&d, 0, NodeKind::Data, wal::SEGMENT_BYTES, seen).unwrap();
                    assert!(!d.join("store.old").exists() && !d.join("store.incoming").exists() && !d.join("store/SNAPSHOT").exists(), "{what}");
                }
            }
        }
    }
    eprintln!("{used} started ({back} went back, {ahead} took a copy over that was ahead), {refused} refused");
    assert!(back > 0 && ahead > 0 && refused > used / 9);
    let _ = fs::remove_dir_all(&d);
}

/// Who calls it may have looked badly: `swap` alone loses nothing either.
#[test]
fn swap_with_a_broken_copy() {
    let d = test_dir("start-swap");
    for (harm, marked) in [(NoTable, 30), (NoManifest, 30), (None, 31), (None, 0)] {
        let _ = fs::remove_dir_all(&d);
        let stores: BTreeMap<Index, Files> = [20, 30].into_iter().map(|at| (at, store(at))).collect();
        make(&d.join("store"), Some((20, None)), &stores);
        make(&d.join("store.old"), Some((20, None)), &stores);
        make(&snapshot::incoming_dir(&d), Some((30, harm)), &stores);
        if marked > 0 {
            snapshot::write_marker(&d, marked, 1).unwrap();
        }
        let before = files(&d);
        assert!(snapshot::swap(&d).is_err());
        assert!(files(&d) == before, "{harm:?} {marked}");
    }
    let _ = fs::remove_dir_all(&d);
}
