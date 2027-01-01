use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use super::*;
use crate::{Options, Store, View};

thread_local! {
    /// Tables of this thread get theirs later, as files from before.
    pub static NOT_AT_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Rows of these tests: 1, eight bytes (column 0), then column 1.
fn short(k: &[u8], v: &[u8], cut: &mut dyn FnMut(usize)) -> Option<Vec<u8>> {
    if k.get(4..6) != Some(&[0, 0]) || v.first() != Some(&1) || v.len() < 1024 {
        return None;
    }
    cut(1);
    Some([&[2], &v[1..9], &fnv64(v).to_le_bytes()].concat())
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn row(&mut self, long: usize) -> Vec<u8> {
        let mut v = vec![1];
        v.extend((0..8 + long).map(|_| self.below(256) as u8));
        v
    }
}

// (One at a time: `set_making` is for all. Held until the test's thread ends.)
static ONE: Mutex<()> = Mutex::new(());
thread_local!(static MINE: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> = const { std::cell::RefCell::new(None) });

fn folder(name: &str) -> PathBuf {
    MINE.with_borrow_mut(|m| { m.get_or_insert_with(|| ONE.lock().unwrap_or_else(|p| p.into_inner())); });
    set_making(Making::Usual);
    NOT_AT_ONCE.set(true);
    shorten_with(short);
    let d = std::env::temp_dir().join(format!("nadb-slim-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    d
}

const T: u32 = 7;
fn key(table: u32, index: u8, n: u64) -> Vec<u8> {
    [&table.to_be_bytes()[..], &[0, index], format!("{n:05}").as_bytes()].concat()
}
fn opts() -> Options {
    Options { mem_limit: 300 << 10, history: 1000, table_size: 400 << 10, level_base: 2 << 20, ..Default::default() }
}

/// 3 tables of rows, the middle one wide, with an index; `gone` in 100 deleted.
fn filled(dir: &Path, r: &mut Rng, vers: u64) -> Store {
    let mut s = Store::open(dir, opts()).unwrap();
    for ver in 1..=vers {
        for _ in 0..30 {
            let n = r.below(300);
            let gone = r.below(100) < 15;
            let long = [0, 900, 5_000, 20_000][r.below(4) as usize];
            s.write(key(T, 0, n), ver, (!gone).then(|| r.row(long)));
            s.write(key(T, 1, n), ver, (!gone).then(|| r.row(2_000)));
            s.write(key(T - 1, 0, n), ver, Some(r.row(3)));
            s.write(key(T + 1, 0, n), ver, Some(r.row(3)));
        }
        s.set_applied(ver);
        if ver + 2 < vers {
            s.run_jobs_now().unwrap(); // (the last ones stay in memory)
        }
    }
    s
}

fn tables(s: &Store) -> Vec<Arc<Table>> {
    s.without_slim().iter().filter_map(Weak::upgrade).collect()
}

type Kv = (Vec<u8>, Vec<u8>);
/// Whole or short, a row is the same row.
fn same((k, v): Kv) -> Kv {
    let v = short(&k, &v, &mut |_| ()).unwrap_or(v);
    (k, v)
}

/// Every way of reading rows of T, and how many came short.
fn compare(v: &View, r: &mut Rng, what: &str) -> usize {
    let n = v.narrow(T, &[true, false]).unwrap_or_else(|| panic!("{what}: no companion is used"));
    let (lo, hi) = (key(T, 0, 0), key(T, 1, 0));
    let list = |x: Vec<Kv>| x.into_iter().map(same).collect::<Vec<_>>();
    let all = v.scan(&lo, &hi, usize::MAX);
    let got = n.scan(&lo, &hi, usize::MAX);
    let came = got.iter().filter(|(_, v)| v[0] == 2).count();
    assert!(list(got) == list(all.clone()), "{what}: scan");
    let keys: Vec<Vec<u8>> = (0..300).flat_map(|i| [key(T, 0, i), [key(T, 0, i), vec![0]].concat()]).collect();
    for k in &keys {
        assert!(n.get(k).map(|v| same((k.clone(), v))) == v.get(k).map(|v| same((k.clone(), v))), "{what}: get");
    }
    let refs: Vec<&[u8]> = keys.iter().map(|k| &k[..]).collect();
    let sorted = |v: &View| v.get_sorted(&refs, usize::MAX).into_iter().zip(&keys).map(|(f, k)| f.unwrap().map(|v| same((k.clone(), v)))).collect::<Vec<_>>();
    assert!(sorted(&n) == sorted(v), "{what}: get_sorted");
    let whole = list(all);
    for _ in 0..40 {
        let (a, b) = (r.below(300), r.below(330));
        let (a, b) = (key(T, 0, a.min(b)), key(T, 0, a.max(b)).min(hi.clone()));
        let part: Vec<Kv> = whole.iter().filter(|(k, _)| *k >= a && *k < b).cloned().collect();
        let lim = 1 + r.below(50) as usize;
        assert!(list(n.scan_page(&a, &b, lim, usize::MAX).0) == part[..lim.min(part.len())], "{what}: scan_page");
        assert!(list(n.scan_rev(&a, &b, lim)).iter().eq(part.iter().rev().take(lim)), "{what}: backwards");
        let mut seen = Vec::new();
        n.visit(&a, &b, |k, v| { seen.push((k.to_vec(), v.to_vec())); true });
        assert!(list(seen) == part, "{what}: visit");
        assert!(list(n.clone().range(&a, Some(&b)).collect()) == part, "{what}: range");
        assert_eq!(n.count_range(&a, &b), part.len(), "{what}: count");
    }
    let mut seen = Vec::new();
    n.visit_with(&lo, &hi, &|_| true, |k, v| { seen.push((k.to_vec(), v.to_vec())); true }, 3, 2);
    assert!(list(seen) == whole, "{what}: on threads");
    came
}

#[test]
fn reads_by_companions_give_the_same_rows() {
    let mut mixed = false;
    for seed in 1..=6 {
        let (dir, mut r) = (folder("same"), Rng(seed));
        let s = filled(&dir, &mut r, 40);
        assert!(s.view(40).unwrap().narrow(T, &[true, false]).is_none());
        let all = tables(&s);
        // (Not of every file, and rows in memory: whole and short ones together.)
        for t in all.iter().filter(|_| r.below(4) > 0) {
            assert!(now(&dir, t).unwrap());
        }
        for at in [40, 38, 21, 5] {
            let v = s.view(at).unwrap();
            let came = compare(&v, &mut r, &format!("seed {seed} at {at}"));
            assert!(came > 0, "seed {seed} at {at}: none came short");
            mixed |= came < 100;
            // Wanted, the long column is read from the file; so are other tables.
            assert!(v.narrow(T, &[true, true]).is_none() && v.narrow(T, &[false, true]).is_none());
            assert!(v.narrow(T - 1, &[true, false]).is_none() && v.narrow(T + 1, &[]).is_none());
        }
        // After a start they are there, and only what had none is asked for.
        let left = tables(&s).len();
        assert!(left < all.len());
        let mut s = { drop(s); Store::open(&dir, opts()).unwrap() };
        assert_eq!(tables(&s).len(), left);
        let at = s.applied();
        compare(&s.view(at).unwrap(), &mut r, "after a start");
        // Compactions write whole rows, and take the companions along.
        let before = s.view(at).unwrap().scan(b"", &[255], usize::MAX);
        for ver in at + 1..at + 30 {
            s.write(key(T, 0, 999), ver, Some(r.row(60_000)));
            s.set_applied(ver);
            s.run_jobs_now().unwrap();
        }
        assert!(s.view(at).unwrap().scan(b"", &[255], usize::MAX) == before);
        let ids: Vec<u64> = s.all_tables().map(|t| t.id).collect();
        for f in fs::read_dir(&dir).unwrap() {
            let f = f.unwrap().file_name().into_string().unwrap();
            assert!(!f.contains(".slim") || ids.iter().any(|i| f == name(*i)), "{f} is left behind");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
    assert!(mixed);
}

/// Flushes and compactions write it with the table: the same file as the
/// thread would make later.
#[test]
fn a_new_table_has_it_at_once() {
    for seed in 1..=4 {
        let (dir, mut r) = (folder("once"), Rng(seed));
        NOT_AT_ONCE.set(false);
        let s = filled(&dir, &mut r, 40);
        let with: Vec<Arc<Table>> = s.all_tables().filter(|t| t.slim().is_some()).cloned().collect();
        assert!(with.len() * 2 > s.all_tables().count(), "{} of {}", with.len(), s.all_tables().count());
        for at in [40, 21] {
            assert!(compare(&s.view(at).unwrap(), &mut r, "at once") > 0);
        }
        for t in with {
            let p = dir.join(name(t.id));
            let first = fs::read(&p).unwrap();
            assert!(now(&dir, &t).unwrap() && fs::read(&p).unwrap() == first, "seed {seed}, table {}", t.id);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A companion that is damaged anywhere, cut off, or another file's: every
/// read is right, and nothing ends.
#[test]
fn a_bad_companion_is_as_none() {
    let (dir, mut r) = (folder("bad"), Rng(99));
    let s = filled(&dir, &mut r, 30);
    tables(&s).iter().for_each(|t| assert!(now(&dir, t).unwrap()));
    let at = 27;
    drop(s);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).filter(|f| f.to_string_lossy().contains(".slim")).collect();
    files.sort_by_key(|f| std::cmp::Reverse(fs::metadata(f).unwrap().len()));
    let (big, other) = (files[0].clone(), files[1].clone());
    let good = fs::read(&big).unwrap();
    let right = |r: &mut Rng, what: &str, used: bool| {
        let s = Store::open(&dir, opts()).unwrap();
        let v = s.view(at.min(s.applied())).unwrap();
        let known = s.without_slim().is_empty();
        compare(&v, r, what);
        assert_eq!(known, used, "{what}");
        // (What was found bad while reading is not used again.)
        compare(&v, r, what);
        known
    };
    right(&mut r, "good", true);
    // Not whole: at any length it is as none, and is made again.
    for len in [0, 1, 19, 20, good.len() / 2, good.len() - 1] {
        fs::write(&big, &good[..len]).unwrap();
        right(&mut r, &format!("the first {len} bytes"), false);
    }
    fs::write(&big, fs::read(&other).unwrap()).unwrap();
    right(&mut r, "another file's", false);
    fs::remove_file(&big).unwrap();
    right(&mut r, "missing", false);
    // Damaged: its end is noticed at the start, a block of rows on reading.
    let mut on_reading = 0;
    for i in 0..24 {
        let mut b = good.clone();
        let p = b.len() * i / 24;
        b[p] ^= 0x40;
        fs::write(&big, &b).unwrap();
        let s = Store::open(&dir, opts()).unwrap();
        on_reading += usize::from(s.without_slim().is_empty());
        compare(&s.view(at.min(s.applied())).unwrap(), &mut r, &format!("byte {p} of {}", good.len()));
    }
    assert!(on_reading > 5, "{on_reading}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_where_it_is_worth_it() {
    let dir = folder("worth");
    fs::create_dir_all(&dir).unwrap();
    let mut r = Rng(5);
    let mut made = |id: u64, long: &dyn Fn(u64) -> usize, n: u64| {
        let recs: Vec<Rec> = (0..n).map(|i| Rec { key: key(T, 0, i), ver: 3, val: Some(r.row(long(i))) }).collect();
        let t = Arc::new(table::write_table(&dir, id, recs.into_iter()).unwrap().unwrap());
        assert!(now(&dir, &t).unwrap() && t.slim_known());
        let len = fs::metadata(dir.join(name(id))).unwrap().len();
        let again = table::open_table(&(&dir).into(), id).unwrap();
        assert!(again.slim_known() && again.slim().is_some() == t.slim().is_some());
        (t.slim().is_some(), len, t.size)
    };
    let (yes, len, size) = made(1, &|_| 20_000, 200);
    assert!(yes && len < size / 50, "{len} of {size}");
    assert!(made(2, &|i| if i % 100 == 77 { 65_000 } else { 100 }, 1000).0, "one row in a hundred");
    // Without long values, or with too few to matter: a note of some bytes.
    for (id, long) in [(3, &(|_| 100usize) as &dyn Fn(u64) -> usize), (4, &|i| if i == 500 { 30_000 } else { 400 })] {
        let (yes, len, _) = made(id, long, 1000);
        assert!(!yes && len < 200, "{id}: {len} bytes");
    }
    let left: Vec<_> = fs::read_dir(&dir).unwrap().filter(|f| f.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).collect();
    assert!(left.is_empty(), "{left:?}");
    fs::remove_dir_all(&dir).unwrap();
}

/// The thread: makes them all, tells nothing, and ends when it is told to.
#[test]
fn made_beside_the_use_of_the_store() {
    let (dir, mut r) = (folder("beside"), Rng(3));
    let s = filled(&dir, &mut r, 30);
    let told = Arc::new(Mutex::new(Vec::new()));
    let run = |pace: Pace| {
        let told = told.clone();
        start(&dir, s.without_slim(), pace, || (), true, move |s| told.lock().unwrap().push(s.clone()), |e| panic!("{e}")).unwrap()
    };
    let w = run(Pace { piece: 1, rest: 0, least: std::time::Duration::from_secs(60) });
    w.stop();
    let ended = |w: &Work| (0..2000).any(|_| { std::thread::sleep(std::time::Duration::from_millis(5)); w.ended() });
    assert!(ended(&w) && !s.without_slim().is_empty());
    let w = run(Pace { piece: 256 << 10, rest: 0, least: std::time::Duration::ZERO });
    assert!(ended(&w) && s.without_slim().is_empty());
    let last = told.lock().unwrap().last().unwrap().clone();
    assert!(last.over && last.errors == 0 && last.bytes == last.of_bytes && last.files == s.all_tables().count() as u64, "{last:?}");
    compare(&s.view(30).unwrap(), &mut r, "made by the thread");
    drop(s);
    fs::remove_dir_all(&dir).unwrap();
}

/// Any byte of its end turned: it is as none. (What was left out of which
/// column stands there: a read would take a wrong value for right.) And each
/// block made again from the table is the block that was there, to the byte.
#[test]
fn its_end_is_whole_or_it_is_none_and_blocks_are_made_again_the_same() {
    let (dir, mut r) = (folder("end"), Rng(7));
    fs::create_dir_all(&dir).unwrap();
    // (Several versions of a key, across blocks too.)
    let recs: Vec<Rec> = (0..600u64).flat_map(|i| (1..=1 + i % 5).rev().map(move |ver| (i, ver))).map(|(i, ver)| Rec { key: key(T, 0, i), ver, val: (i % 7 > 0).then(|| r.row(if i % 3 == 0 { 9_000 } else { 200 })) }).collect();
    let t = Arc::new(table::write_table(&dir, 1, recs.into_iter()).unwrap().unwrap());
    assert!(now(&dir, &t).unwrap());
    let s = t.slim().unwrap().clone();
    s.rows.whole.get_or_init(|| Arc::downgrade(&t));
    assert!(s.rows.blocks() > 5);
    let (mut buf, mut data) = (Vec::new(), Vec::new());
    for i in 0..s.rows.blocks() {
        s.rows.piece(i, 0, &mut buf).unwrap();
        table::unpack(&buf, &mut data).unwrap();
        assert!(again(&s.rows, i).unwrap() == data, "block {i}");
    }
    let p = dir.join(name(1));
    let good = fs::read(&p).unwrap();
    let known = || table::open_table(&(&dir).into(), 1).unwrap().slim_known();
    assert!(known());
    for at in s.rows.size as usize..good.len() {
        for bit in [1, 0x80] {
            let mut b = good.clone();
            b[at] ^= bit;
            fs::write(&p, &b).unwrap();
            assert!(!known(), "byte {at} of {}", good.len());
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// What is free where, for these tests: each look takes the next of the
/// figures, the last one stays. (A disk of 10 GiB: a margin of 1 GiB.)
static FREE: Mutex<Vec<(PathBuf, Vec<u64>)>> = Mutex::new(Vec::new());
fn free(dir: &Path, mib: &[u64]) {
    room_by(|dir| {
        let mut all = FREE.lock().unwrap();
        let (_, f) = all.iter_mut().find(|(d, _)| d == dir)?;
        Some((if f.len() > 1 { f.remove(0) } else { f[0] } << 20, 10 << 30))
    });
    let mut all = FREE.lock().unwrap();
    all.retain(|(d, _)| d != dir);
    all.push((dir.to_path_buf(), mib.to_vec()));
}

fn files(dir: &Path) -> Vec<String> {
    let mut f: Vec<String> = fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|f| f.contains(".slim") || f.ends_with(".tmp")).collect();
    f.sort();
    f
}

fn made_by_thread(dir: &Path, s: &Store) {
    let w = start(dir, s.without_slim(), Pace { piece: 256 << 10, rest: 0, least: std::time::Duration::ZERO }, || (), false, |_| (), |_| ()).unwrap();
    assert!((0..2000).any(|_| { std::thread::sleep(std::time::Duration::from_millis(5)); w.ended() }));
}

/// None is made without two margins of room, by a flush, a compaction or the
/// thread; with less than one all go, and reads in the middle of it go on;
/// between the two nothing changes; with room again they are back.
#[test]
fn never_what_fills_the_disk() {
    let (dir, mut r) = (folder("room"), Rng(11));
    NOT_AT_ONCE.set(false);
    free(&dir, &[2047]);
    let s = filled(&dir, &mut r, 30);
    made_by_thread(&dir, &s);
    assert!(files(&dir).is_empty() && s.without_slim().len() == s.all_tables().count(), "{:?}", files(&dir));
    free(&dir, &[2048]);
    made_by_thread(&dir, &s);
    let all = files(&dir);
    assert!(s.without_slim().is_empty() && all.len() == s.all_tables().count());
    // Between: all stay, and a store that goes on gets no new ones.
    free(&dir, &[1024]);
    assert_eq!(make_room(&dir), (0, 0));
    assert_eq!(files(&dir), all);
    let v = s.view(30).unwrap();
    let n = v.narrow(T, &[true, false]).unwrap();
    let mut rows = n.clone().rows();
    let mut half: Vec<_> = rows.by_ref().take(40).collect();
    free(&dir, &[1023]);
    let (went, bytes) = make_room(&dir);
    assert!(went > 0 && bytes > 0 && s.all_tables().all(|t| t.slim().is_none()));
    assert!(files(&dir).iter().all(|f| fs::metadata(dir.join(f)).unwrap().len() < 200), "only notes are left");
    half.extend(rows);
    let list = |x: Vec<Kv>| x.into_iter().map(same).collect::<Vec<_>>();
    assert!(list(half) == list(n.rows().collect()));
    assert!(v.narrow(T, &[true, false]).is_none());
    assert_eq!(make_room(&dir), (0, 0));
    made_by_thread(&dir, &s);
    assert!(s.all_tables().all(|t| t.slim().is_none()));
    free(&dir, &[4000]);
    made_by_thread(&dir, &s);
    assert!(s.without_slim().is_empty() && files(&dir) == all);
    compare(&s.view(30).unwrap(), &mut r, "after there was room again");
    fs::remove_dir_all(&dir).unwrap();
}

/// Room that ends while one is made, as the disk tells or as a write finds
/// it: nothing of it is left, nothing is noted, and later it is made.
#[test]
fn no_room_while_it_is_made_is_no_verdict() {
    /// For writes of more bytes than this. (A note of some bytes may still go.)
    struct Full(usize);
    impl crate::disk::Watch for Full {
        fn change(&self, what: crate::disk::Change, act: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
            thread_local!(static SLIM: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
            match what {
                crate::disk::Change::Open { file, path, .. } if path.to_string_lossy().contains(".slim") => SLIM.set(file),
                crate::disk::Change::Write { file, data, .. } if file == SLIM.get() && data.len() > self.0 => return Err(io::Error::from_raw_os_error(28)),
                _ => {}
            }
            act()
        }
    }
    let dir = folder("full");
    fs::create_dir_all(&dir).unwrap();
    let mut r = Rng(5);
    // (16 MB: on the way the disk is looked at again.)
    let recs: Vec<Rec> = (0..800).map(|i| Rec { key: key(T, 0, i), ver: 3, val: Some(r.row(20_000)) }).collect();
    let small: Vec<Rec> = (0..800).map(|i| Rec { key: key(T, 0, i), ver: 3, val: Some(r.row(3)) }).collect();
    let none = |t: &Table, what: &str| assert!(!t.slim_known() && files(&dir).is_empty(), "{what}: {:?}", files(&dir));
    for at_once in [true, false] {
        for (what, looks) in [("before", &[100][..]), ("on the way", &[9000, 100, 9000]), ("at the end", &[9000, 9000, 100, 9000]), ("a write", &[9000])] {
            free(&dir, looks);
            if what == "a write" {
                crate::disk::watch(&dir, Some(Arc::new(Full(1000))));
            }
            NOT_AT_ONCE.set(!at_once);
            let t = Arc::new(table::write_table(&dir, 1, recs.iter().cloned()).unwrap().unwrap());
            if !at_once {
                none(&t, "before");
                let e = now(&dir, &t).unwrap_err();
                assert!(is_full(&e), "{what}: {e}");
            }
            none(&t, what);
            crate::disk::watch(&dir, None);
            free(&dir, &[9000]);
            assert!(now(&dir, &t).unwrap() && t.slim().is_some(), "{what}: later");
            fs::remove_file(dir.join(name(1))).unwrap();
        }
    }
    // The note of a table without long values is a file, too.
    NOT_AT_ONCE.set(true);
    let t = Arc::new(table::write_table(&dir, 1, small.into_iter()).unwrap().unwrap());
    crate::disk::watch(&dir, Some(Arc::new(Full(0))));
    assert!(is_full(&now(&dir, &t).unwrap_err()));
    none(&t, "a note");
    crate::disk::watch(&dir, None);
    fs::remove_dir_all(&dir).unwrap();
}

/// Stopped: neither the thread nor a flush makes one, also in the middle of
/// one; those there are serve; let go on, the rest is made.
#[test]
fn the_making_can_be_stopped_and_goes_on() {
    let dir = folder("stopped");
    NOT_AT_ONCE.set(false);
    fs::create_dir_all(&dir).unwrap();
    let mut r = Rng(8);
    let mut table = |id| {
        let recs: Vec<Rec> = (0..300).map(|i| Rec { key: key(T, 0, i), ver: 3, val: Some(r.row(20_000)) }).collect();
        Arc::new(table::write_table(&dir, id, recs.into_iter()).unwrap().unwrap())
    };
    let t = [table(1), table(2)];
    assert!(t[0].slim().is_some(), "with a flush");
    set_making(Making::Stopped);
    let u = table(3);
    let run = |t: &Arc<Table>| start(&dir, vec![Arc::downgrade(t)], Pace { piece: 256 << 10, rest: 9, least: std::time::Duration::from_millis(50) }, || (), true, |_| (), |_| ()).unwrap();
    let w = run(&u);
    assert!(w.ended() && u.slim().is_none() && !u.slim_known() && t[0].slim().is_some());
    set_making(Making::Usual);
    let w = run(&u);
    std::thread::sleep(std::time::Duration::from_millis(120));
    set_making(Making::Stopped);
    let ends = |w: &Work| (0..400).any(|_| { std::thread::sleep(std::time::Duration::from_millis(5)); w.ended() });
    assert!(ends(&w) && u.slim().is_none() && !u.slim_known() && files(&dir) == [name(1), name(2)]);
    set_making(Making::Faster);
    let w = run(&u);
    assert!(ends(&w) && u.slim().is_some());
    set_making(Making::Usual);
    fs::remove_dir_all(&dir).unwrap();
}
