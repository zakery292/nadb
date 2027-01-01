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
    let d = test_dir(&format!("start-store-{:?}", std::thread::current().id()));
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
    w.set_base(BASE, 0).unwrap();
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
                    let seen = look(&Still::from(&d), 0, NodeKind::Data);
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
                        seen = look(&Still::from(&d), 0, NodeKind::Data).unwrap_or_else(|e| panic!("{what}, second start: {e}")).unwrap();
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

/// A node's life, and its directory at some moments of it: then one file of
/// an earlier moment in the place of the one there is at the end. The start is
/// refused, with nothing changed, or that file made no difference.
fn older_file(seed: u64, d: &Path, count: &mut BTreeMap<String, [u32; 2]>) {
    let mut rng = nadb_core::SmallRng::new(seed);
    let opts = Options { mem_limit: 300, max_tables: 2, history: 30, table_size: 500, level_base: 1500, order: order::OURS };
    let _ = fs::remove_dir_all(d);
    fs::create_dir_all(d).unwrap();
    let kind = NodeKind::Data;
    rebuild::found(d, 0, kind).unwrap();
    let key = |e: &Entry| format!("k{}", e.index % 9).into_bytes();
    let val = |e: &Entry| e.payload.as_ref().unwrap().to_vec();
    let (mut w, ..) = Wal::open_with(d, 700).unwrap();
    let mut s = Store::open(&d.join("store"), opts.clone()).unwrap();
    let mut log: Vec<Entry> = Vec::new();
    let mut vote = HardState::default();
    let mut then: Vec<Files> = Vec::new();
    let mut base = 0;
    let mut promised = 0;
    let save = |v: HardState, w: &mut Wal| w.voted(wal::save_hard_state(d, &v).unwrap()).unwrap();
    for _ in 0..70 {
        if rng.below(8) == 0 {
            promised = [150_000, 500_000, 1_000_000][rng.below(3) as usize];
            if let Some(n) = wal::save_promise(d, promised).unwrap() {
                w.voted(n).unwrap();
            }
        }
        match rng.below(10) {
            0..4 => {
                if vote.term == 0 {
                    vote.term = 1;
                    save(vote, &mut w);
                }
                // (Some write no row, as a new Peacekeeper's first one: when
                // such entries go again no table changes, and only its number
                // tells the MANIFEST that counts them from the new one.)
                let quiet = rng.below(3) == 0;
                let new: Vec<Entry> = (0..1 + rng.below(6)).map(|i| Entry::new(vote.term, log.len() as u64 + 1 + i, if quiet { Vec::new() } else { format!("{} {}", vote.term, rng.next_u64()).into_bytes() })).collect();
                w.append(&new).unwrap();
                w.sync().unwrap();
                log.extend(new);
            }
            4 => {
                vote = if rng.below(2) == 0 && vote.voted_for.is_none() { HardState { voted_for: Some(1), ..vote } } else { HardState { term: vote.term + 1, voted_for: Option::None } };
                save(vote, &mut w);
            }
            5 => {
                // Another leader: the end of the log goes, now and then with
                // rows that were in the store.
                let to = log.len() as u64 - rng.below((log.len() as u64 - base).min(9) + 1);
                if to >= s.applied() || to >= s.checkpoint().saturating_sub(5).max(base) && s.rollback(to).is_ok() {
                    w.store_is(s.durable_number()).unwrap();
                    vote = HardState { term: vote.term + 1, voted_for: Option::None };
                    save(vote, &mut w);
                    w.truncate(to + 1).unwrap();
                    log.truncate(to as usize);
                }
            }
            6..8 => {
                for e in &log[s.applied() as usize..] {
                    if !val(e).is_empty() {
                        s.write(key(e), e.index, Some(val(e)));
                    }
                    s.set_applied(e.index);
                    s.run_jobs_now().unwrap();
                }
            }
            8 => {
                let to = s.durable_checkpoint().saturating_sub(rng.below(4));
                if to > base {
                    base = to;
                    w.set_base((to, log[to as usize - 1].term), s.durable_number()).unwrap();
                }
            }
            _ => {
                w.sync_mark().unwrap();
                then.push(files(d));
            }
        }
    }
    w.sync().unwrap();
    w.sync_mark().unwrap();
    (drop(w), drop(s));
    let end = files(d);
    let want: BTreeMap<Vec<u8>, Vec<u8>> = log.iter().filter(|e| !val(e).is_empty()).map(|e| (key(e), val(e))).collect();
    for (path, old) in then.iter().flatten() {
        if end.get(path).is_none_or(|b| b == old) {
            continue;
        }
        fs::remove_dir_all(d).unwrap();
        for (p, b) in &end {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            if p.extension().is_none() && b.is_empty() && (p.ends_with("wal") || p.ends_with("store")) { fs::create_dir_all(p).unwrap() } else { fs::write(p, b).unwrap() }
        }
        fs::write(path, old).unwrap();
        let name = path.strip_prefix(d).unwrap().to_str().unwrap();
        let name = if name.starts_with("wal/") { "a segment" } else { name }.to_string();
        let before = files(d);
        let seen = look(&Still::from(d), 0, kind);
        assert!(files(d) == before, "seed {seed}: an older {name}: looking changed something");
        let n = count.entry(name.clone()).or_default();
        let Ok(seen) = seen else {
            n[0] += 1;
            continue;
        };
        n[1] += 1;
        // An older promise, or an older vote file that knows of another one.
        let waits = wal::promise_at_start(d, false).0;
        assert!(waits == promised || waits == nadb_core::MAX_ELECTION_TIMEOUT, "seed {seed}: an older {name}: it waits {waits} us, and had promised {promised}");
        if name == "promise" {
            assert_eq!(waits, nadb_core::MAX_ELECTION_TIMEOUT, "seed {seed}: an older promise");
        }
        let (hard, _, b, es) = open(d, 0, kind, 700, seen.unwrap()).unwrap();
        assert_eq!(hard, vote, "seed {seed}: an older {name}");
        // (An older segment may still have an end that was cut off, as after a
        // power cut before the cut: never less than there was, or other.)
        let more = log.len().saturating_sub(b.0 as usize);
        assert!(es.len() >= more && es[..more] == log[b.0 as usize..], "seed {seed}: an older {name}: another log, base {b:?}, {} entries for {more}", es.len());
        assert!(es.len() == more || name == "a segment" && es[more..].iter().all(|e| e.term < vote.term), "seed {seed}: an older {name}: {} entries for {more}", es.len());
        let s = Store::open(&d.join("store"), opts.clone()).unwrap();
        let mut got: BTreeMap<Vec<u8>, Vec<u8>> = s.scan(b"", Option::None, u64::MAX, usize::MAX).unwrap_or_else(|_| panic!("too old")).into_iter().map(|(k, _, v)| (k, v)).collect();
        got.extend(log[(s.checkpoint() as usize).min(log.len())..].iter().filter(|e| !val(e).is_empty()).map(|e| (key(e), val(e))));
        assert!(got == want, "seed {seed}: an older {name}: other rows, store at {}, log {}..{}", s.checkpoint(), b.0, log.len());
    }
}

#[test]
fn one_older_file() {
    let (d, mut count) = (test_dir("start-older"), BTreeMap::new());
    for seed in nadb_power::seeds(150) {
        older_file(seed, &d, &mut count);
    }
    eprintln!("an older file: [refused, no difference] {count:?}");
    for f in ["hardstate", "logbase", "flushed", "a segment", "store/MANIFEST"] {
        assert!(count.get(f).is_some_and(|n| n[0] > 0), "{f} was never refused: {count:?}");
    }
    let _ = fs::remove_dir_all(&d);
}

/// A node that lost its files may have promised a Peacekeeper, before that, not
/// to elect another (docs/16-read-lease.md). An old promise is not kept, and the
/// node gives no vote until the longest one is over: also not after one more
/// start, when it has made a new, shorter one meanwhile.
#[test]
fn a_rebuilt_node_waits_out_the_longest_promise() {
    let d = test_dir("start-rebuilt-promise");
    let most = nadb_core::MAX_ELECTION_TIMEOUT;
    for kind in [NodeKind::Witness, NodeKind::Data] {
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        rebuild::found(&d, 0, kind).unwrap();
        assert_eq!(wal::promise_at_start(&d, true), (0, 0), "a new one has promised nothing");
        wal::save_promise(&d, 200_000).unwrap();
        rebuild::begin(&d).unwrap();
        assert!(!d.join("promise").exists());
        order::claim(&d).unwrap();
        if kind == NodeKind::Data {
            make(&snapshot::incoming_dir(&d), Some((20, None)), &[(20, store(20))].into_iter().collect());
            snapshot::write_marker(&d, 20, 1).unwrap();
        }
        rebuild::complete(&d, 0, kind, (20, 1), 4).unwrap();
        let start = || {
            let (hard, _, base, log) = open(&d, 0, kind, 700, look(&Still::from(&*d), 0, kind).unwrap().unwrap()).unwrap();
            assert_eq!((hard, base, log.len()), (HardState { term: 4, voted_for: Some(0) }, (20, 1), 0));
            let (before, on_disk) = wal::promise_at_start(&d, false);
            let members = vec![(0, kind), (1, NodeKind::Data), (2, NodeKind::Data)];
            let mut n = nadb_core::Node::restore(0, members, nadb_core::Config::default(), 0, 1, hard, base, log);
            n.promised_before(before, on_disk);
            n
        };
        // It takes an Append, which makes a promise.
        let mut n = start();
        let append = nadb_core::Message::Append { term: 5, prev_index: 20, prev_term: 1, entries: vec![], commit: 20, leader_last: 20, durable: 20, sent: Some(1) };
        let kept: Vec<u64> = n.step(1_000, nadb_core::Input::Receive { from: 1, msg: append }).into_iter().filter_map(|o| if let nadb_core::Output::SavePromise(us) = o { Some(us) } else { Option::None }).collect();
        assert_eq!(kept, [most], "{kind:?}");
        wal::save_promise(&d, most).unwrap();
        let mut n = start();
        let mut asks = |at, term| {
            let msg = nadb_core::Message::RequestVote { term, last_index: 30, last_term: 5, led: 0 };
            n.step(at, nadb_core::Input::Receive { from: 2, msg }).iter().any(|o| matches!(o, nadb_core::Output::Send { msg: nadb_core::Message::Vote { granted: true, .. }, .. }))
        };
        assert!(!asks(most - 1, 6), "{kind:?}: too early");
        assert!(!asks(most + 1, 4), "{kind:?}: its vote in term 4 is spent");
        if kind == NodeKind::Witness {
            assert!(asks(most + 1, 6));
        }
    }
    let _ = fs::remove_dir_all(&d);
}

/// The start goes on in the same process once the copy is in place: nothing may
/// still be at work on the directory then. (A thread that removed `store.old`
/// met the removal in `open`, and the node ended with "No such file".)
#[test]
fn a_rebuilt_node_leaves_nobody_at_its_files() {
    let d = test_dir("start-rebuilt-alone");
    rebuild::begin(&d).unwrap();
    order::claim(&d).unwrap();
    // So many that a thread would still be busy with them.
    for i in 0..3_000 {
        fs::write(d.join(format!("store/{i}.tmp")), b"").unwrap();
    }
    make(&snapshot::incoming_dir(&d), Some((20, None)), &[(20, store(20))].into_iter().collect());
    snapshot::write_marker(&d, 20, 1).unwrap();
    rebuild::complete(&d, 0, NodeKind::Data, (20, 1), 4).unwrap();
    assert!(!d.join("store.old").exists(), "somebody still removes it");
    let seen = look(&Still::from(&*d), 0, NodeKind::Data).unwrap().unwrap();
    open(&d, 0, NodeKind::Data, 700, seen).unwrap();
    let _ = fs::remove_dir_all(&d);
}

/// Snapshots soon after each other on a running node: the store before the
/// last may still be on its way out when the next needs its place. (Many: the
/// moment in which that ended the node, or took the wrong store, is short.)
#[test]
fn the_next_snapshot_waits_for_the_store_that_still_goes() {
    let d = test_dir("start-many-snapshots");
    let _ = fs::remove_dir_all(&d);
    let files = store(20);
    put(&d.join("store"), &files);
    for round in 0..1_000 {
        put(&snapshot::incoming_dir(&d), &files);
        snapshot::write_marker(&d, 20, 1).unwrap();
        snapshot::swap(&d).unwrap_or_else(|e| panic!("round {round}: {e}"));
        // The one before stays until the new one was opened.
        for _ in 0..20 {
            assert!(d.join("store.old/MANIFEST").exists(), "round {round}: gone too early");
        }
        snapshot::settled(&d, false).unwrap();
    }
    let _ = fs::remove_dir_all(&d);
}
