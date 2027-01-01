use std::cmp::Ordering as Cmp;
use std::fs;
use std::path::PathBuf;

use super::*;
use crate::table::{back, open_table, order, write_table, Keys, LevelIter, Rec, Version, Versions};
use crate::{Options, Store};

fn folder(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nadb-apart-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

static GO: AtomicBool = AtomicBool::new(false);

const NONE: Pace = Pace { piece: 40_000, rest: 0, least: Duration::ZERO };

/// (`steps` is one for all: these tests take turns.)
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn all_of(dir: &Path, tables: Vec<Weak<Table>>, say: impl FnMut(&steps::Step)) {
    let sizes = begin(STEP, &tables);
    work_out(dir, tables, sizes, NONE, &GO, say);
}

/// Make table `id` what nadb 0.1.2 would have written: without the bits.
fn as_0_1_2(dir: &Path, id: u64) {
    let p = table_path(dir, id);
    let b = fs::read(&p).unwrap();
    let foot = b.len() - FOOTER as usize;
    let mut w: Vec<u64> = b[foot..].chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let end = (w[0] + w[1]) as usize; // of the index
    let n = u32::from_le_bytes(b[w[0] as usize..][..4].try_into().unwrap()) as usize;
    let extra = 8 + n.div_ceil(64) * 8;
    assert_eq!(&b[end - extra..end - extra + 8], MARK);
    let mut out = b[..end - extra].to_vec();
    out.extend_from_slice(&b[end..foot]);
    w[1] -= extra as u64;
    w[2] -= extra as u64;
    w[8] = fnv64(&out[w[0] as usize..]);
    w.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    fs::write(p, out).unwrap();
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    /// Bytes that do not get smaller.
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.below(256) as u8).collect()
    }
}

fn rec(key: &str, ver: Version, val: Option<Vec<u8>>) -> Rec {
    Rec { key: key.into(), ver, val }
}

/// Every way to read a table, for every key in it and beside it and every
/// version, against the plain list of its records.
fn all_reads(t: &Arc<Table>, list: &[Rec], what: &str) {
    let tables = [t.clone()];
    let mut keys: Vec<Vec<u8>> = list.iter().flat_map(|r| [r.key.clone(), [&r.key[..], b"\0"].concat()]).chain([b"".to_vec(), b"~".to_vec()]).collect();
    keys.sort();
    keys.dedup();
    let mut vers: Vec<Version> = list.iter().flat_map(|r| [r.ver, r.ver - 1, r.ver + 1]).chain([Version::MAX]).collect();
    vers.sort();
    vers.dedup();
    let same = |a: Option<Rec>, b: Option<&Rec>, how: &str, k: &[u8], at: Version| {
        assert!(a.as_ref() == b, "{what}: {how} of {:?} at {at}: version {:?}, not {:?}", String::from_utf8_lossy(k), a.map(|r| r.ver), b.map(|r| r.ver));
    };
    for &at in &vers {
        let mut spot = None;
        for k in &keys {
            let i = list.partition_point(|r| order(&r.key, r.ver, k, at) == Cmp::Less);
            let want = list.get(i).filter(|r| r.key == *k);
            same(t.get(k, at).map(|(ver, val)| Rec { key: k.clone(), ver, val }), want, "get", k, at);
            assert!(t.get_on(k, at, &mut spot) == want.map(|r| r.val.clone()), "{what}: get_on of {:?} at {at}", String::from_utf8_lossy(k));
            same(t.seek(k, at).next(), list.get(i), "seek", k, at);
            let mut it = LevelIter::new(tables.to_vec(), b"");
            it.goto(k, at);
            same(it.next(), list.get(i), "goto", k, at);
        }
    }
    for k in &keys {
        let from = list.partition_point(|r| r.key < *k);
        let mut got = Vec::new();
        t.walk(k, &mut |b, i| {
            got.push((b.key(i).0.to_vec(), b.key(i).1));
            true
        });
        let of = |l: &[Rec]| l.iter().map(|r| (r.key.clone(), r.ver)).collect::<Vec<_>>();
        assert!(got == of(&list[from..]), "{what}: walk from {k:?}");
        let (mut c, mut key, mut got) = (Keys::new(&tables, k), Vec::new(), Vec::new());
        while let Some((v, _)) = c.next(&mut key) {
            if key >= *k {
                got.push((key.clone(), v));
            }
        }
        assert!(got == of(&list[from..]), "{what}: keys from {k:?}");
        let got: Vec<_> = back(tables.to_vec(), k).map(|r| (r.key, r.ver)).collect();
        assert!(got == of(&list[..from]).into_iter().rev().collect::<Vec<_>>(), "{what}: back from {k:?}");
        // On from each record to the versions this key has at the end.
        let mut c = Keys::new(&tables, b"");
        c.next(&mut key);
        c.goto(k, 0);
        let i = list.partition_point(|r| order(&r.key, r.ver, k, 0) == Cmp::Less);
        let mut found = None;
        while let Some((v, _)) = c.next(&mut key) {
            if order(&key, v, k, 0) != Cmp::Less {
                found = Some((key.clone(), v));
                break;
            }
        }
        // (The first record of all is behind it already.)
        assert!(i == 0 || found == list.get(i).map(|r| (r.key.clone(), r.ver)), "{what}: keys on to {k:?}");
    }
}

/// The table with its bits in the file, without any, and with the ones that
/// were worked out, before and after it is opened again.
fn in_every_form(dir: &Path, id: u64, list: &[Rec]) {
    let t = Arc::new(write_table(dir, id, list.iter().cloned()).unwrap().unwrap());
    let own = t.bits();
    assert!(own.is_some());
    all_reads(&t, list, "new file");
    as_0_1_2(dir, id);
    let t = Arc::new(open_table(&dir.into(), id).unwrap());
    assert!(!t.parts_known());
    all_reads(&t, list, "old file");
    assert!(one(dir, &t, NONE, &GO, &mut |_| ()).ok().unwrap());
    assert_eq!(t.bits(), own, "worked out as they were written");
    all_reads(&t, list, "old file, worked out");
    let t = Arc::new(open_table(&dir.into(), id).unwrap());
    assert_eq!(t.bits(), own, "read from beside");
}

#[test]
fn the_newest_version_wherever_the_border_is() {
    let d = folder("border");
    let mut r = Rng(5);
    let mut big = |n: usize| Some(r.bytes(n));
    // One key in both blocks; deletes on either side; the first key of the
    // file over four blocks; the last one too; rows with a block each.
    let list = vec![
        rec("a", 90, big(20_000)), rec("a", 80, big(20_000)), rec("a", 70, None), rec("a", 60, big(20_000)), rec("a", 50, big(20_000)),
        rec("b", 40, big(20_000)),
        rec("c", 95, big(20_000)), rec("c", 30, big(9)), rec("d", 99, None), rec("d", 98, big(20_000)), rec("d", 97, big(20_000)),
        rec("e", 20, big(9)), rec("e", 19, big(20_000)), rec("e", 18, None), rec("e", 17, big(17_000)),
        rec("f", 3, big(65_000)), rec("g", 3, big(65_000)), rec("h", 3, big(65_000)),
        rec("i", 9, big(20_000)), rec("i", 8, big(20_000)), rec("i", 7, big(20_000)),
    ];
    in_every_form(&d, 1, &list);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn any_keys_versions_and_borders() {
    let d = folder("any");
    for seed in 1..=60 {
        let mut r = Rng(seed);
        let (keys, most, size) = (1 + r.below(12), 1 + r.below(6), [40, 6_000, 17_000, 30_000][r.below(4) as usize]);
        let mut list = Vec::new();
        for k in 0..keys {
            let mut ver = 40;
            for _ in 0..1 + r.below(most) {
                ver -= 1 + r.below(5);
                let n = r.below(size) as usize;
                list.push(rec(&format!("k{k:02}"), ver, (r.below(5) > 0).then(|| r.bytes(n))));
            }
        }
        in_every_form(&d, seed, &list);
    }
    fs::remove_dir_all(d).unwrap();
}

/// How many blocks `work` asks for, on this thread.
fn blocks(work: impl FnOnce()) -> u64 {
    let n = Arc::new(crate::cpu::Tally::default());
    let had = crate::cpu::tally_by(Some(n.clone()));
    work();
    drop(had);
    n.visited.load(std::sync::atomic::Ordering::Relaxed)
}

#[test]
fn a_row_with_a_block_of_its_own_is_one_read() {
    let d = folder("one");
    let mut r = Rng(9);
    let list: Vec<Rec> = (0..200).map(|i| rec(&format!("{i:04}"), 5, Some(r.bytes(17_000)))).collect();
    let n = |t: &Arc<Table>| {
        let get = blocks(|| list.iter().for_each(|x| assert!(t.get(&x.key, 9).is_some())));
        let mut spot = None;
        let on = blocks(|| list.iter().step_by(3).for_each(|x| assert!(t.get_on(&x.key, 9, &mut spot).is_some())));
        let seek = blocks(|| list.iter().for_each(|x| assert!(t.seek(&x.key, 9).next().unwrap().key == x.key)));
        (get, on, seek)
    };
    let t = Arc::new(write_table(&d, 1, list.iter().cloned()).unwrap().unwrap());
    assert_eq!(n(&t), (200, 67, 200));
    as_0_1_2(&d, 1);
    let t = Arc::new(open_table(&d.as_path().into(), 1).unwrap());
    assert_eq!(n(&t), (399, 133, 399));
    one(&d, &t, NONE, &GO, &mut |_| ()).ok().unwrap();
    assert_eq!(n(&t), (200, 67, 200));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn what_does_not_fit_the_table_is_as_none() {
    let d = folder("fit");
    let mut r = Rng(3);
    let list: Vec<Rec> = (0..30).flat_map(|i| [2, 1].map(|v| (i, v))).map(|(i, v)| rec(&format!("{i:04}"), v, Some(r.bytes(17_000)))).collect();
    let table = |id: u64, l: &[Rec]| {
        write_table(&d, id, l.iter().cloned()).unwrap();
        as_0_1_2(&d, id);
        Arc::new(open_table(&d.as_path().into(), id).unwrap())
    };
    let known = |id: u64| open_table(&d.as_path().into(), id).unwrap().parts_known();
    let t = table(1, &list);
    one(&d, &t, NONE, &GO, &mut |_| ()).ok().unwrap();
    let own = d.join(name(1));
    let good = fs::read(&own).unwrap();
    assert!(known(1));
    // Any byte changed, any part of it only, more than it.
    for i in 0..good.len() {
        let mut b = good.clone();
        b[i] ^= 1 << (i % 8);
        fs::write(&own, b).unwrap();
        assert!(!known(1), "byte {i}");
        fs::write(&own, &good[..i]).unwrap();
        assert!(!known(1), "the first {i} bytes");
    }
    fs::write(&own, [&good[..], b"\0"].concat()).unwrap();
    assert!(!known(1));
    // Of another table with this number: other rows, or the same keys with
    // one version less, in as many blocks.
    fs::write(&own, &good).unwrap();
    assert!(known(1));
    let mut other = list.clone();
    other.last_mut().unwrap().ver = 0;
    table(1, &other);
    assert!(!known(1), "left from an older table");
    // Of this table under another number.
    table(2, &list);
    fs::write(d.join(name(2)), &good).unwrap();
    assert!(!known(2), "of another number");
    // In a table's own index: another length, or something else.
    assert_eq!(take(&[], 60), None);
    assert_eq!(take(b"NADBAPT2\0\0\0\0\0\0\0\0", 60), None);
    assert_eq!(take(b"NADBAPT1\0\0\0\0\0\0\0\0", 65), None);
    assert_eq!(take(b"NADBAPT1\x05\0\0\0\0\0\0\0", 64), Some(vec![5]));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn it_goes_with_its_table() {
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let d = folder("goes");
    let opts = || Options { mem_limit: 1, history: 0, ..Default::default() };
    let mut s = Store::open(&d, opts()).unwrap();
    let write = |s: &mut Store, v: u64| {
        s.write(b"k".to_vec(), v, Some(vec![v as u8; 30_000]));
        s.set_applied(v);
        s.run_jobs_now().unwrap();
    };
    (1..=3).for_each(|v| write(&mut s, v));
    drop(s);
    let ids: Vec<u64> = fs::read_dir(&d).unwrap().filter_map(|f| f.unwrap().file_name().to_str()?.strip_suffix(".sst")?.parse().ok()).collect();
    ids.iter().for_each(|id| as_0_1_2(&d, *id));
    let beside = || {
        let mut l: Vec<String> = fs::read_dir(&d).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| n.contains(ENDING)).collect();
        l.sort();
        l
    };
    // Of a table that is gone, and one written halfway: away at the start.
    fs::write(d.join("000777.apart"), "x").unwrap();
    fs::write(d.join("000001.apart.tmp"), "x").unwrap();
    let mut s = Store::open(&d, opts()).unwrap();
    assert!(beside().is_empty());
    let todo = s.without_parts();
    assert_eq!(todo.len(), ids.len());
    let mut last = None;
    all_of(&d, todo, |st| last = Some(st.clone()));
    let st = last.unwrap();
    assert!(st.over && st.failed.is_none() && st.files == ids.len() as u64 && st.bytes == st.of_bytes && st.part() == 1000, "{st:?}");
    assert_eq!(beside().len(), ids.len());
    assert!(s.without_parts().is_empty());
    drop(s);
    s = Store::open(&d, opts()).unwrap();
    assert!(s.without_parts().is_empty(), "known at the next start");
    assert_eq!(beside().len(), ids.len());
    // Merged into new ones, which have their own.
    (4..=12).for_each(|v| write(&mut s, v));
    assert!(ids.iter().all(|id| !table_path(&d, *id).exists()));
    assert!(beside().is_empty(), "{:?}", beside());
    // A table removed while its bits are worked out leaves nothing behind.
    let t = s.all_tables().next().unwrap().clone();
    remove_table(&d, t.id).unwrap();
    keep(&d, t.id, t.foot(), &[1]).unwrap();
    assert!(beside().is_empty());
    drop(s);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_damaged_block_is_told_and_the_rest_goes_on() {
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let d = folder("bad");
    let mut r = Rng(4);
    let list: Vec<Rec> = (0..9).map(|i| rec(&format!("{i}"), 1, Some(r.bytes(17_000)))).collect();
    let tables: Vec<Arc<Table>> = (1..=3).map(|id| {
        write_table(&d, id, list.iter().cloned()).unwrap();
        as_0_1_2(&d, id);
        Arc::new(open_table(&d.as_path().into(), id).unwrap())
    }).collect();
    let p = table_path(&d, 2);
    let mut b = fs::read(&p).unwrap();
    b[60_000] ^= 1;
    fs::write(&p, b).unwrap();
    let mut last = None;
    all_of(&d, tables.iter().map(Arc::downgrade).collect(), |s| last = Some(s.clone()));
    let s = last.unwrap();
    assert!(s.over && s.files == 2 && s.of_files == 3 && s.bytes < s.of_bytes, "{s:?}");
    assert!(s.failed.as_ref().unwrap().starts_with("000002.sst: block 3: "), "{s:?}");
    assert!(s.failed.unwrap().contains("DAMAGED") && s.serious && s.errors == 1);
    assert_eq!(tables.iter().map(|t| t.parts_known()).collect::<Vec<_>>(), [true, false, true]);
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_table_that_cannot_be_read_is_not_as_a_note_that_cannot_be_written() {
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let d = folder("kinds");
    let mut r = Rng(6);
    let list: Vec<Rec> = (0..9).map(|i| rec(&format!("{i}"), 1, Some(r.bytes(17_000)))).collect();
    let table = |id: u64| {
        write_table(&d, id, list.iter().cloned()).unwrap();
        as_0_1_2(&d, id);
        Arc::new(open_table(&d.as_path().into(), id).unwrap())
    };
    let (no_note, cut) = (table(1), table(2));
    let run = |t: &Arc<Table>| {
        let mut last = None;
        all_of(&d, vec![Arc::downgrade(t)], |s| last = Some(s.clone()));
        last.unwrap()
    };
    // Its name is taken by a folder: the note cannot be written.
    fs::create_dir(d.join("000001.apart.tmp")).unwrap();
    let s = run(&no_note);
    let said = s.failed.unwrap();
    assert!(!s.serious && said.contains("could not be written") && said.contains("works as before"), "{said}");
    assert!(no_note.parts_known(), "known all the same");
    // The end of the file is not there: an error of the read, not damage.
    fs::OpenOptions::new().write(true).open(table_path(&d, 2)).unwrap().set_len(50_000).unwrap();
    let s = run(&cut);
    let said = s.failed.unwrap();
    assert!(s.serious && said.contains("could not READ") && said.contains("stops the node") && !said.contains("works as before"), "{said}");
    fs::remove_dir_all(d).unwrap();
}

/// A folder with a store whose tables are all as from 0.1.2.
fn old_store(d: &Path) {
    let mut s = Store::open(d, Options { mem_limit: 1, history: 1 << 40, max_tables: 100, ..Default::default() }).unwrap();
    for v in 1..=6u64 {
        for k in 0..4u8 {
            s.write(vec![k], v, Some(vec![v as u8; 17_000]));
        }
        s.set_applied(v);
        s.run_jobs_now().unwrap();
    }
    let ids: Vec<u64> = s.all_tables().map(|t| t.id).collect();
    drop(s);
    ids.iter().for_each(|id| as_0_1_2(d, *id));
}

#[test]
fn a_store_that_goes_while_it_is_worked_on() {
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let d = folder("swap");
    let (live, old, next) = (d.join("store"), d.join("store.old"), d.join("store.incoming"));
    old_store(&d.join("one"));
    let copy = |to: &Path| {
        fs::create_dir(to).unwrap();
        fs::read_dir(d.join("one")).unwrap().for_each(|f| { fs::copy(f.as_ref().unwrap().path(), to.join(f.unwrap().file_name())).unwrap(); });
    };
    let pace = Pace { piece: 1, rest: 1, least: Duration::from_micros(50) };
    copy(&live);
    let mut s = Store::open(&live, Options::default()).unwrap();
    let (mut early, said) = (0, Arc::new(std::sync::Mutex::new(Vec::new())));
    for round in 0..400u64 {
        copy(&next);
        let todo = s.without_parts();
        assert!(!todo.is_empty());
        let to = said.clone();
        let work = start(&live, todo, pace, || (), move |s| to.lock().unwrap().extend(s.failed.clone())).unwrap();
        std::thread::sleep(Duration::from_micros(round * 37 % 4_000));
        work.stop();
        let until = Instant::now() + Duration::from_secs(5);
        while !work.ended() {
            assert!(Instant::now() < until, "it does not stop");
            std::thread::yield_now();
        }
        early += usize::from(steps::list().iter().all(|s| s.name != STEP));
        fs::rename(&live, &old).unwrap();
        fs::rename(&next, &live).unwrap();
        s = Store::open(&live, Options::default()).unwrap_or_else(|e| panic!("round {round}: {e}"));
        let left: Vec<_> = fs::read_dir(&live).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| n.contains(ENDING)).collect();
        assert!(left.is_empty(), "round {round}: {left:?}");
        fs::remove_dir_all(&old).unwrap();
    }
    assert!(early > 100, "{early} times before it was done");
    assert!(said.lock().unwrap().is_empty(), "{:?}", said.lock().unwrap());
    // A store without old files: what was said of the one before goes.
    begin(STEP, &s.without_parts());
    assert!(start(&live, Vec::new(), pace, || (), |_| ()).unwrap().ended() && steps::list().iter().all(|s| s.name != STEP));
    fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_long_rest_ends_when_it_is_stopped() {
    let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let d = folder("rest");
    old_store(&d);
    let s = Store::open(&d, Options::default()).unwrap();
    let told = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let to = told.clone();
    let work = start(&d, s.without_parts(), Pace { piece: 1, rest: 1, least: Duration::from_secs(5) }, || (), move |_| { to.fetch_add(1, Ordering::Relaxed); }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!work.ended());
    let t = Instant::now();
    work.stop();
    while !work.ended() {
        assert!(t.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(told.load(Ordering::Relaxed), 2, "its beginning and one piece, none after the stop");
    fs::remove_dir_all(d).unwrap();
}

/// Names that another takes away while the store is opened.
#[test]
fn a_leftover_that_goes_by_itself_is_no_error() {
    let d = folder("race");
    drop(Store::open(&d, Options::default()).unwrap());
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                for i in 0..20 {
                    let (tmp, to) = (d.join(format!("0009{i:02}.apart.tmp")), d.join(format!("0009{i:02}.apart")));
                    let _ = fs::write(&tmp, "x");
                    let _ = fs::rename(&tmp, &to);
                    let _ = fs::remove_file(&to);
                }
            }
        });
        let bad = (0..1500).find_map(|n| Store::open(&d, Options::default()).err().map(|e| format!("open {n}: {e}")));
        stop.store(true, Ordering::Relaxed);
        assert_eq!(bad, None);
    });
    fs::remove_dir_all(d).unwrap();
}
