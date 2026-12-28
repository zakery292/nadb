//! Snapshot support: bulk load at one version, the durable checkpoint, and
//! pins that hold the GC horizon back while a snapshot is being read.

use std::path::PathBuf;

use nadb_store::{Options, Store};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nadb-snap-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn small() -> Options {
    Options { mem_limit: 4 << 10, max_tables: 3, history: 10, table_size: 8 << 10, level_base: 32 << 10, order: 1 }
}

#[test]
fn bulk_load_is_durable_at_its_version() {
    let dir = tmp("load");
    {
        let mut s = Store::open(&dir, small()).unwrap();
        for i in 0..5_000u32 {
            s.load(format!("k{:06}", i).into_bytes(), 777, i.to_le_bytes().to_vec());
            s.run_jobs_now().unwrap();
        }
        s.finish_load(777).unwrap();
        assert_eq!(s.checkpoint(), 777);
        assert_eq!(s.durable_checkpoint(), 777);
        assert_eq!(s.applied(), 777);
    }
    let s = Store::open(&dir, small()).unwrap();
    assert_eq!(s.checkpoint(), 777);
    assert_eq!(s.durable_checkpoint(), 777);
    let rows = s.scan(b"", None, 777, usize::MAX).unwrap();
    assert_eq!(rows.len(), 5_000);
    assert_eq!(s.get(b"k004321", 777).unwrap().unwrap().1, 4321u32.to_le_bytes().to_vec());
    // Reads before the snapshot's version: history unavailable, never "missing".
    assert!(s.get(b"k004321", 776).is_err(), "a read before the snapshot must be refused");
    assert!(s.scan(b"", None, 100, 10).is_err(), "a scan before the snapshot must be refused");
    assert_eq!(s.horizon(), 777);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_snapshot_still_records_its_checkpoint() {
    let dir = tmp("empty");
    {
        let mut s = Store::open(&dir, small()).unwrap();
        s.finish_load(42).unwrap();
    }
    let s = Store::open(&dir, small()).unwrap();
    assert_eq!(s.checkpoint(), 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn durable_checkpoint_waits_for_the_manifest() {
    let dir = tmp("durable");
    let mut s = Store::open(&dir, small()).unwrap();
    let mut v = 0;
    while s.checkpoint() == 0 {
        v += 1;
        s.write(format!("key{}", v).into_bytes(), v, Some(vec![7; 100]));
        s.set_applied(v);
        // Run flushes but hold MANIFEST jobs back.
        for j in s.take_jobs() {
            match j {
                nadb_store::Job::Manifest { .. } => {
                    assert!(s.checkpoint() > 0);
                    assert_eq!(s.durable_checkpoint(), 0, "checkpoint reported durable before its MANIFEST");
                    let d = j.run(s.dir());
                    s.finish(d).unwrap();
                }
                j => {
                    let d = j.run(s.dir());
                    s.finish(d).unwrap();
                }
            }
        }
    }
    s.run_jobs_now().unwrap();
    assert_eq!(s.durable_checkpoint(), s.checkpoint());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pin_holds_the_horizon() {
    let dir = tmp("pin");
    let mut s = Store::open(&dir, small()).unwrap();
    let key = b"same".to_vec();
    s.write(key.clone(), 1, Some(b"one".to_vec()));
    s.set_applied(1);
    s.pin(1).unwrap();
    for v in 2..3_000u64 {
        s.write(key.clone(), v, Some(vec![v as u8; 64]));
        s.set_applied(v);
        s.run_jobs_now().unwrap();
    }
    assert!(s.horizon() <= 1, "horizon {} passed the pin", s.horizon());
    assert_eq!(s.get(&key, 1).unwrap().unwrap().1, b"one".to_vec());
    s.unpin(1);
    for v in 3_000..6_000u64 {
        s.write(key.clone(), v, Some(vec![v as u8; 64]));
        s.set_applied(v);
        s.run_jobs_now().unwrap();
    }
    assert!(s.horizon() > 1, "horizon stuck after unpin");
    assert!(s.pin(1).is_err(), "pinning below the horizon must fail");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_view_survives_compaction_and_later_writes() {
    let dir = tmp("view");
    let mut s = Store::open(&dir, small()).unwrap();
    for v in 1..=2_000u64 {
        s.write(format!("k{:05}", v % 700).into_bytes(), v, Some(v.to_le_bytes().to_vec()));
        if v % 9 == 0 {
            s.write(format!("k{:05}", (v * 7) % 700).into_bytes(), v, None);
        }
        s.set_applied(v);
        s.run_jobs_now().unwrap();
    }
    let at = s.applied();
    let expect = s.scan(b"", None, at, usize::MAX).unwrap();
    let view = s.view(at).unwrap();
    // The store moves on: overwrite everything, compact, delete old table files.
    for v in at + 1..=at + 3_000 {
        s.write(format!("k{:05}", v % 700).into_bytes(), v, Some(b"later".to_vec()));
        s.set_applied(v);
        s.run_jobs_now().unwrap();
    }
    let got: Vec<(Vec<u8>, Vec<u8>)> = view.rows().collect();
    let want: Vec<(Vec<u8>, Vec<u8>)> = expect.into_iter().map(|(k, _, v)| (k, v)).collect();
    assert_eq!(got.len(), want.len());
    assert!(got == want, "view rows differ from the scan at its version");
    let part: Vec<(Vec<u8>, Vec<u8>)> = s.view(s.applied()).unwrap().range(b"k00100", Some(b"k00200")).collect();
    let part_want = s.scan(b"k00100", Some(b"k00200"), s.applied(), usize::MAX).unwrap();
    assert_eq!(part.len(), part_want.len());
    assert!(part.iter().zip(&part_want).all(|(a, b)| a.0 == b.0 && a.1 == b.2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn levels_form_and_stay_disjoint_through_reopen() {
    let dir = tmp("levels");
    let opts = Options { mem_limit: 2 << 10, max_tables: 2, history: 5, table_size: 4 << 10, level_base: 16 << 10, order: 1 };
    // Three passes over a key space in shuffled order: overwrites and
    // deletes reach every level. `from`: replay only above a checkpoint, as
    // a node replays its log after a restart.
    let feed = |s: &mut Store, from: u64| {
        let mut ver = 0u64;
        for pass in 0..3u64 {
            for i in 0..3000u64 {
                let k = (i * 7919 + pass * 13) % 3000;
                ver += 1;
                if ver <= from {
                    continue;
                }
                let val = if pass == 2 && k % 5 == 0 { None } else { Some(format!("v{}-{}", pass, k).into_bytes()) };
                s.write(format!("k{:05}", k).into_bytes(), ver, val);
                s.set_applied(ver);
                s.run_jobs_now().unwrap();
            }
        }
    };
    let mut s = Store::open(&dir, opts.clone()).unwrap();
    feed(&mut s, 0);
    let st = s.stats();
    assert!(st.level_tables.len() >= 3, "expected several levels, got {:?}", st.level_tables);
    let check = |s: &Store| {
        for k in 0..3000u64 {
            let got = s.get(format!("k{:05}", k).as_bytes(), s.applied()).unwrap().map(|x| x.1);
            let want = if k % 5 == 0 { None } else { Some(format!("v2-{}", k).into_bytes()) };
            assert_eq!(got, want, "key {}", k);
        }
        let all = s.scan(b"", None, s.applied(), usize::MAX).unwrap();
        assert_eq!(all.len(), 2400);
        assert!(all.windows(2).all(|w| w[0].0 < w[1].0));
    };
    check(&s);
    drop(s);
    let mut s = Store::open(&dir, opts).unwrap();
    let ck = s.checkpoint();
    assert!(ck > 0);
    feed(&mut s, ck);
    check(&s);
    // The view reads the same rows level by level.
    let v: Vec<_> = s.view(s.applied()).unwrap().rows().collect();
    assert_eq!(v.len(), 2400);
}

#[test]
fn compression_shrinks_repetitive_rows() {
    let dir = tmp("compress");
    let mut s = Store::open(&dir, small()).unwrap();
    for i in 0..20_000u64 {
        let mut row = vec![0u8; 100];
        row[..8].copy_from_slice(&i.to_le_bytes());
        s.load(format!("t1/{:08}", i).into_bytes(), 9, row);
    }
    s.finish_load(9).unwrap();
    let st = s.stats();
    let raw = 20_000u64 * (12 + 8 + 1 + 4 + 100 + 4);
    assert!(st.table_bytes * 3 < raw, "{} bytes stored for {} raw", st.table_bytes, raw);
}

#[test]
fn one_manifest_job_at_a_time_and_busy_until_it_is_back() {
    // Review of a493cb1: queued manifest jobs (each a full state copy) must
    // not pile up behind a slow manifest thread, and the store must stay
    // busy (no snapshot install may swap the directory) until the last one,
    // with its deletes, is back.
    let dir = tmp("busy");
    let mut s = Store::open(&dir, small()).unwrap();
    let mut held = None;
    let mut v = 0u64;
    let mut after = 0;
    // Hold the first manifest job; keep writing well past it (more flushes
    // and compactions, each of which would have queued its own manifest).
    while held.is_none() || after < 3_000 {
        v += 1;
        s.write(format!("key{:05}", v % 4_000).into_bytes(), v, Some(vec![7; 200]));
        s.set_applied(v);
        if held.is_some() {
            after += 1;
        }
        for j in s.take_jobs() {
            match j {
                nadb_store::Job::Manifest { .. } => {
                    assert!(held.is_none(), "a second manifest job was handed out while one was out");
                    held = Some(j);
                }
                j => {
                    let d = j.run(s.dir());
                    s.finish(d).unwrap();
                }
            }
        }
        assert!(v < 200_000, "no manifest queued");
    }
    assert!(s.busy(), "busy while a manifest job is out");
    let d = held.take().unwrap().run(s.dir());
    s.finish(d).unwrap();
    assert!(s.busy(), "busy until the coalesced manifest is written");
    let jobs = s.take_jobs();
    assert_eq!(jobs.iter().filter(|j| matches!(j, nadb_store::Job::Manifest { .. })).count(), 1, "one coalesced manifest job");
    for j in jobs {
        let d = j.run(s.dir());
        s.finish(d).unwrap();
    }
    s.run_jobs_now().unwrap();
    assert!(!s.busy(), "every job is back");
    let want = s.scan(b"", None, v, usize::MAX).unwrap().len();
    drop(s);
    let s = Store::open(&dir, small()).unwrap();
    let ck = s.checkpoint();
    let got = s.scan(b"", None, ck, usize::MAX).unwrap().len();
    assert!(got > 0 && got <= want, "reopened store reads its tables ({} of {})", got, want);
}

#[test]
fn key_counts_match_visible_rows_across_flushes_and_compactions() {
    let dir = tmp("count");
    let mut s = Store::open(&dir, Options { history: 5_000, ..small() }).unwrap();
    for v in 1..=3_000u64 {
        let key = format!("k{:03}", (v * 37) % 257).into_bytes();
        let val = (v % 5 != 0).then(|| vec![v as u8; 100]);
        s.write(key, v, val);
        // Many versions of one key span block boundaries.
        s.write(b"k".to_vec(), v, (v % 2 == 0).then(|| vec![1; 128]));
        s.set_applied(v);
        s.run_jobs_now().unwrap();
        if matches!(v, 1 | 50 | 501 | 3000) {
            for at in [0, v / 2, v - 1, v] {
                let view = s.view(at).unwrap();
                for (lo, hi) in [("", "z"), ("k", "k0"), ("k030", "k150"), ("k200", "k200"), ("k256", "z"), ("z", "zz")] {
                    let (lo, hi) = (lo.as_bytes(), hi.as_bytes());
                    let expected = view.clone().range(lo, Some(hi)).count();
                    assert_eq!(view.count_range(lo, hi), expected, "v={v} at={at} {lo:?}..{hi:?}");
                    // Lent rows: the same keys and values, and it stops.
                    let all = view.scan(lo, hi, usize::MAX);
                    for stop in [usize::MAX, 1, 3] {
                        let mut seen = Vec::new();
                        view.visit(lo, hi, |k, v| {
                            seen.push((k.to_vec(), v.to_vec()));
                            seen.len() < stop
                        });
                        assert_eq!(seen, all[..all.len().min(stop)], "v={v} at={at} {lo:?}..{hi:?}");
                    }
                    let mut rows: Vec<_> = view.clone().range(lo, Some(hi)).collect();
                    rows.reverse();
                    assert_eq!(view.scan_rev(lo, hi, usize::MAX), rows, "v={v} at={at} {lo:?}..{hi:?}");
                    rows.truncate(7);
                    assert_eq!(view.scan_rev(lo, hi, 7), rows);
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn historical_views_keep_versions_across_page_splits_and_rollback() {
    let dir = tmp("shared");
    let mut s = Store::open(&dir, Options::default()).unwrap();
    for v in 1..=800u64 {
        s.write(b"k".to_vec(), v, (v % 3 != 0).then(|| v.to_le_bytes().to_vec()));
        s.set_applied(v);
    }
    let before = s.view(800).unwrap();
    for at in 0..=800u64 {
        let v = s.view(at).unwrap();
        let expected = (at % 3 != 0).then(|| at.to_le_bytes().to_vec());
        assert_eq!(v.get(b"k"), expected);
        assert_eq!(v.count_range(b"k", b"l"), usize::from(expected.is_some()));
        assert_eq!(v.rows().collect::<Vec<_>>(), expected.map(|x| (b"k".to_vec(), x)).into_iter().collect::<Vec<_>>());
    }
    s.rollback(400).unwrap();
    s.write(b"k".to_vec(), 800, None);
    s.set_applied(800);
    assert_eq!(s.view(800).unwrap().get(b"k"), None);
    assert_eq!(before.get(b"k"), Some(800u64.to_le_bytes().to_vec()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn view_keeps_frozen_and_active_roots_when_versions_are_reused() {
    let dir = tmp("roots");
    let mut s = Store::open(&dir, small()).unwrap();
    s.write(b"a".to_vec(), 1, Some(vec![1]));
    s.set_applied(1);
    s.write(b"b".to_vec(), 2, Some(vec![2; 5000]));
    s.set_applied(2); // Flush pending.
    s.write(b"a".to_vec(), 3, None);
    s.set_applied(3);
    let v = s.view(3).unwrap();
    assert_eq!(s.view(2).unwrap().get(b"a"), Some(vec![1]));
    s.rollback(1).unwrap();
    s.write(b"c".to_vec(), 2, Some(vec![3]));
    s.set_applied(2);
    assert_eq!(s.view(2).unwrap().get(b"b"), None);
    assert_eq!(s.view(2).unwrap().count_range(b"a", b"d"), 2);
    assert_eq!(v.get(b"a"), None);
    assert_eq!(v.count_range(b"a", b"d"), 1);
    assert_eq!(v.rows().collect::<Vec<_>>(), vec![(b"b".to_vec(), vec![2; 5000])]);
    let _ = std::fs::remove_dir_all(&dir);
}
