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
    Options { mem_limit: 4 << 10, max_tables: 3, history: 10 }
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
