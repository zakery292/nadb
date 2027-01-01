//! What a compaction and reads hold in memory of large values. Counted, by
//! an allocator of this test: each kind of work beside the largest value.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use nadb_store::cpu::Tally;
use nadb_store::{Job, Options, Store};

struct Count;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static COUNT: Count = Count;

/// The most that was in use during `work`, beyond what was before.
fn peak<T>(work: impl FnOnce() -> T) -> (usize, T) {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let t = work();
    (PEAK.load(Relaxed) - before, t)
}

const VALUE: usize = 1 << 20;

/// A value nothing can pack.
fn value(seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..VALUE / 8).flat_map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x.to_le_bytes()
    }).collect()
}

fn key(k: u64) -> Vec<u8> {
    format!("k{k:04}").into_bytes()
}

#[test]
fn many_tables_of_large_values_are_not_held_at_once() {
    nadb_store::cache::global().set_capacity(0);
    let dir = std::env::temp_dir().join(format!("nadb-large-values-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // 20 tables of level 0 that overlap: four keys each, over and over.
    let mut s = Store::open(&dir, Options { mem_limit: 1, max_tables: 1000, history: 1_000_000, ..Options::default() }).unwrap();
    for ver in 1..=20 {
        for k in 0..4 {
            s.write(key(k), ver, Some(value(ver * 10 + k)));
        }
        s.write(b"small".to_vec(), ver, Some(ver.to_le_bytes().to_vec()));
        s.set_applied(ver);
        s.run_jobs_now().unwrap();
    }
    assert_eq!(s.stats().level_tables[0], 20);
    let v = s.view(20).unwrap();
    let want = |k| value(200 + k);

    // One row by its key, as a SELECT reads it.
    let (held, (page, more)) = peak(|| v.scan_page(&key(1), &key(2), 500, 1 << 20));
    assert!(page == [(key(1), want(1))] && more, "{} rows", page.len());
    assert!(held < 5 * VALUE, "a row by its key: {} KiB", held >> 10);

    // And no value is read from a file but the one that is wanted: none for
    // a small row between them.
    let reads = |from: &[u8], to: &[u8]| {
        let tally = std::sync::Arc::new(Tally::default());
        let _by = nadb_store::cpu::tally_by(Some(tally.clone()));
        let (held, (page, _)) = peak(|| v.scan_page(from, to, 500, 1 << 20));
        (page.len(), tally.read.load(Relaxed), held)
    };
    let (rows, blocks, _) = reads(&key(1), &key(2));
    assert!(rows == 1 && blocks <= 2, "{rows} rows, {blocks} blocks read");
    let (rows, blocks, held) = reads(b"small", b"smalm");
    assert!(rows == 1 && blocks <= 20 && held < VALUE, "{rows} rows, {blocks} blocks read, {} KiB", held >> 10);

    // All of them, page after page, and an older state.
    let (held, n) = peak(|| {
        let (mut from, mut n) = (key(0), 0);
        loop {
            let (page, more) = v.scan_page(&from, b"z", 500, 1 << 20);
            for (k, x) in &page {
                assert!(if n < 4 { *k == key(n) && *x == want(n) } else { k == b"small" && *x == 20u64.to_le_bytes() });
                n += 1;
            }
            let Some((k, _)) = page.into_iter().last().filter(|_| more) else { return n };
            from = [&k[..], &[0]].concat();
        }
    });
    assert_eq!(n, 5);
    assert!(held < 5 * VALUE, "all, by pages: {} KiB", held >> 10);
    let old = s.view(7).unwrap();
    let (held, n) = peak(|| {
        let mut n = 0;
        old.visit(b"", b"z", |k, x| {
            assert!(if n < 4 { k == key(n) && x == value(70 + n) } else { k == b"small" && x == 7u64.to_le_bytes() });
            n += 1;
            true
        });
        n
    });
    assert_eq!(n, 5);
    assert!(held < 5 * VALUE, "an older state: {} KiB", held >> 10);
    // Snapshot sender. Even with every table open, only the input
    // whose key wins may bring a large value into memory.
    let (held, ()) = peak(|| {
        let mut rows = 0;
        for (i, (k, x)) in old.clone().rows().enumerate() {
            rows += 1;
            let i = i as u64;
            assert!(if i < 4 { k == key(i) && x == value(70 + i) } else { k == b"small" && x == 7u64.to_le_bytes() });
        }
        assert_eq!(rows, 5);
    });
    assert!(held < 5 * VALUE, "snapshot of an older state: {} KiB", held >> 10);
    drop((v, old));

    // All tables into one run.
    drop(s);
    let mut s = Store::open(&dir, Options { mem_limit: 1, max_tables: 4, history: 1_000_000, ..Options::default() }).unwrap();
    s.write(b"zz".to_vec(), 21, Some(b"last".to_vec()));
    s.set_applied(21);
    let mut merged = 0;
    loop {
        let jobs = s.take_jobs();
        if jobs.is_empty() {
            break;
        }
        for j in jobs {
            let inputs = if let Job::Compact { inputs, .. } = &j { inputs.len() } else { 0 };
            let (held, done) = peak(|| j.run(&dir));
            if inputs > 2 {
                merged = merged.max(inputs);
                // (The value, its block, packed, and as it goes to the disk; buffers of 1 MiB.)
                assert!(held < 12 * VALUE, "a merge of {inputs} tables: {} KiB", held >> 10);
            }
            s.finish(done).unwrap();
        }
    }
    assert!(merged >= 20, "merged {merged} tables");
    for ver in [3, 20, 21] {
        let v = s.view(ver).unwrap();
        for k in 0..4 {
            assert!(v.get(&key(k)) == Some(value(ver.min(20) * 10 + k)), "{k} at {ver}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
