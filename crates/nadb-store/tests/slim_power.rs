//! As power.rs, with long values, so that tables have companions (`slim.rs`):
//! cuts aimed at the moments between a table and its companion, and disk
//! errors under either. Whatever is there afterwards, a read by companions
//! gives the same rows as one of the tables.

use std::sync::atomic::{AtomicUsize, Ordering};

const WIDE: bool = true;
include!("common/power_work.rs");

/// Rows of table 7.
const ROWS: &[u8] = &[0, 0, 0, 7, 0, 0];
static CAME_SHORT: AtomicUsize = AtomicUsize::new(0);
static AIMED: AtomicUsize = AtomicUsize::new(0);

/// (Random bytes: the first twelve and the length tell a value.)
fn short(k: &[u8], v: &[u8], cut: &mut dyn FnMut(usize)) -> Option<Vec<u8>> {
    if !k.starts_with(ROWS) || v.len() < 200 {
        return None;
    }
    cut(1);
    Some([b"short", &(v.len() as u32).to_le_bytes()[..], &v[..12]].concat())
}

fn narrow_reads_the_same(s: &Store) -> Result<(), String> {
    let v = s.view(s.applied()).map_err(|_| "no view")?;
    let Some(n) = v.narrow(7, &[true, false]) else { return Ok(()) };
    let (lo, hi) = (ROWS, [0, 0, 0, 7, 0, 1]);
    let same = |(k, v): (Vec<u8>, Vec<u8>)| {
        let v = short(&k, &v, &mut |_| ()).unwrap_or(v);
        (k, v)
    };
    let got = n.scan(lo, &hi, usize::MAX);
    CAME_SHORT.fetch_add(got.iter().filter(|(_, v)| v.starts_with(b"short")).count(), Ordering::Relaxed);
    let got: Vec<_> = got.into_iter().map(same).collect();
    let want: Vec<_> = v.scan(lo, &hi, usize::MAX).into_iter().map(same).collect();
    if got != want {
        return Err(format!("by companions {} rows, of the tables {}, or others", got.len(), want.len()));
    }
    Ok(())
}

/// Up to six moments at which a companion was being made or got its name.
fn beside(ops: &[Op], rng: &mut SmallRng) -> Vec<usize> {
    let slim = |p: &Path| p.to_string_lossy().contains(".slim");
    let mut of = std::collections::HashSet::new();
    let mut at: Vec<usize> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let hit = match op {
            Op::Open { file, path, .. } if slim(path) => of.insert(*file),
            Op::Write { file, .. } | Op::Sync { file } | Op::SyncFailed { file } => of.contains(file),
            Op::Rename { to, .. } => slim(to),
            Op::Remove { path } => slim(path),
            _ => false,
        };
        if hit {
            at.extend([i, i + 1]);
        }
    }
    AIMED.fetch_add(at.len().min(6), Ordering::Relaxed);
    (0..at.len().min(6)).map(|_| at[rng.below(at.len() as u64) as usize]).collect()
}

fn wide(name: &str, n: u64, errors: bool) {
    nadb_store::slim::shorten_with(short);
    run(name, &[], n, errors);
    let (short, aimed) = (CAME_SHORT.load(Ordering::Relaxed), AIMED.load(Ordering::Relaxed));
    eprintln!("{name}: {short} rows came short, {aimed} cuts at a companion");
    assert!(short > 100 && aimed > 100, "{short} rows came short, {aimed} cuts at a companion: this tests nothing");
}

#[test]
fn power_cut_companions() {
    wide("slim", 100, false);
}

#[test]
fn disk_errors_companions() {
    wide("slim-errors", 80, true);
}
