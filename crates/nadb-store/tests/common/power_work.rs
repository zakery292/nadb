// The work of power.rs and slim_power.rs, which say whether it is WIDE.

use std::collections::BTreeMap;
use std::path::Path;

use nadb_core::SmallRng;
use nadb_power::{any_fault, read_image, seeds, test_dir, write_image, Disk, Image, Op, Recorder};
use nadb_store::{Done, Job, Options, Store};

type Row = (Vec<u8>, Option<Vec<u8>>);
/// What each version changed (index 0 = version 1).
type Log = Vec<Vec<Row>>;

/// (key, version, value) of every live key at `at`.
fn state(log: &Log, at: u64) -> Vec<(Vec<u8>, u64, Vec<u8>)> {
    let mut rows = BTreeMap::new();
    for (i, changes) in log.iter().take(at as usize).enumerate() {
        for (k, v) in changes {
            rows.insert(k.clone(), (i as u64 + 1, v.clone()));
        }
    }
    rows.into_iter().filter_map(|(k, (ver, v))| Some((k, ver, v?))).collect()
}

/// One life of the store: its logs (a rollback starts another) with the
/// changes seen when each began, and the checkpoints it promised.
struct Life {
    logs: Vec<(usize, Log)>,
    /// (changes seen, log, checkpoint, not of an earlier log)
    promised: Vec<(usize, usize, u64)>,
}

impl Life {
    fn check(&self, n: usize, s: &Store, rng: &mut SmallRng) -> Result<(), String> {
        let (_, from, least) = *self.promised.iter().rev().find(|p| p.0 <= n).unwrap_or(&self.promised[0]);
        let c = s.checkpoint();
        if c < least {
            return Err(format!("checkpoint {c}, but {least} was on the disk"));
        }
        if s.horizon() > c {
            return Err(format!("nothing below {} can be read, and the checkpoint is {c}", s.horizon()));
        }
        if WIDE {
            narrow_reads_the_same(s)?;
        }
        let mut why = String::new();
        for (i, (_, log)) in self.logs.iter().enumerate().skip(from).filter(|(_, l)| l.0 <= n) {
            why = format!("checkpoint {c}, log {i} ends at {}", log.len());
            if c > log.len() as u64 {
                continue;
            }
            let ats = [u64::MAX, c, s.horizon() + rng.below(c - s.horizon() + 1)];
            let wrong = ats.into_iter().find(|&at| s.scan(b"", None, at, usize::MAX).unwrap() != state(log, at.min(c)));
            let Some(at) = wrong else { return Ok(()) };
            why = format!("checkpoint {c}, log {i}: the state at {at} is wrong: {} rows, not {}", s.scan(b"", None, at, usize::MAX).unwrap().len(), state(log, at.min(c)).len());
        }
        Err(why)
    }
}

/// Was there an error that has to end it? (A companion it goes without. The
/// last error is what is seen, so this is asked when a job has run.)
fn counts(r: &Recorder) -> bool {
    r.failed().is_some() && !r.failed_file().is_some_and(|p| p.to_string_lossy().contains(".slim"))
}

fn store_seed(seed: u64, dir: &Path, errors: bool) -> Result<(), String> {
    let mut rng = SmallRng::new(seed);
    let much = if WIDE { 32 } else { 1 };
    let opts = Options { mem_limit: much << (8 + rng.below(4)), max_tables: 1 + rng.below(3) as usize, history: rng.below(3) * 20, table_size: much as u64 * (1 << (9 + rng.below(3))), level_base: much as u64 * (2 << 10), order: 1 };
    let mut disk = Disk::new(&Image::new());
    write_image(dir, &Image::new());
    let at = dir.join("store");
    let mut log: Log = Vec::new();
    let mut before: Option<(usize, Life)> = None;
    let keys = 5 + rng.below(60);
    for life in 0..5 {
        let r = Recorder::start(dir);
        let mut s = Store::open(&at, opts.clone()).map_err(|e| format!("life {life}: does not open: {e}"))?;
        let opened = r.count();
        let mut all = Life { logs: vec![(0, log.clone())], promised: vec![(0, 0, s.checkpoint())] };
        // The replicated log gives back what is above the checkpoint.
        for v in s.checkpoint() + 1..=log.len() as u64 {
            log[v as usize - 1].iter().for_each(|(k, x)| s.write(k.clone(), v, x.clone()));
            s.set_applied(v);
        }
        if errors {
            r.inject(Some(any_fault(&mut rng, 60)), Some(seed));
        }
        // Each kind of job has its own thread and is done in order.
        let mut jobs: [Vec<(usize, Job)>; 3] = Default::default();
        let mut done: Vec<(usize, bool, Done)> = Vec::new();
        for _ in 0..rng.below(250) {
            if rng.below(4) == 0 {
                (0..3).for_each(|_| s.tidy());
            }
            // (Not every time: the server does more than one thing in a turn.)
            for j in if rng.below(4) > 0 { s.take_jobs() } else { Vec::new() } {
                let kind = match j {
                    Job::Flush { .. } => 0,
                    Job::Compact { .. } => 1,
                    Job::Manifest { .. } => 2,
                };
                jobs[kind].push((all.logs.len(), j));
            }
            match rng.below(100) {
                0..50 => {
                    let rows: Vec<Row> = (0..rng.below(4))
                        .map(|_| {
                            let k = [if WIDE { ROWS } else { &[] }, format!("k{:03}", rng.below(keys)).as_bytes()].concat();
                            let v = (rng.below(5) > 0).then(|| (0..rng.below(120) * much as u64).map(|_| rng.next_u64() as u8).collect());
                            (k, v)
                        })
                        .collect::<BTreeMap<_, _>>()
                        .into_iter()
                        .collect();
                    log.push(rows.clone());
                    all.logs.last_mut().unwrap().1 = log.clone();
                    let v = log.len() as u64;
                    rows.into_iter().for_each(|(k, x)| s.write(k, v, x));
                    s.set_applied(v);
                }
                50..75 => {
                    let some: Vec<usize> = (0..3).filter(|&k| !jobs[k].is_empty()).collect();
                    if !some.is_empty() {
                        let (of, j) = jobs[some[rng.below(some.len() as u64) as usize]].remove(0);
                        let ok = !counts(&r);
                        let d = j.run(&at);
                        done.push((of, ok && counts(&r), d));
                    }
                }
                75..98 if !done.is_empty() => {
                    let (of, bad, d) = done.remove(0);
                    let was = s.durable_checkpoint();
                    match s.finish(d) {
                        Err(_) if r.failed().is_some() => break,
                        Err(e) => return Err(format!("life {life}: {e}")),
                        // (What a rollback made useless may fail.)
                        Ok(()) if bad && of == all.logs.len() => return Err(format!("life {life}: went on after an error at {:.80?}", r.failed())),
                        Ok(()) => {}
                    }
                    if s.durable_checkpoint() != was {
                        all.promised.push((r.count(), all.logs.len() - 1, s.durable_checkpoint()));
                    }
                }
                98 if s.applied() > s.horizon() => {
                    let to = s.applied() - rng.below(s.applied() - s.horizon());
                    let n = r.count();
                    log.truncate(to as usize);
                    let least = s.durable_checkpoint().min(to);
                    all.promised.push((n, all.logs.len() - 1, least));
                    all.logs.push((n, log.clone()));
                    let ok = !counts(&r);
                    match s.rollback(to) {
                        Err(_) if r.failed().is_some() => break,
                        Err(e) => return Err(format!("life {life}: rollback to {to}: {e}")),
                        Ok(()) if ok && counts(&r) => return Err(format!("life {life}: rolled back in spite of an error")),
                        Ok(()) => {}
                    }
                    all.promised.push((r.count(), all.logs.len() - 1, least));
                }
                _ => {}
            }
        }
        if !errors && rng.below(2) == 0 {
            // Nothing may be left waiting for a job that is not there.
            for (_, _, d) in done {
                s.finish(d).unwrap();
            }
            for (_, j) in jobs.into_iter().flatten() {
                let d = j.run(&at);
                s.finish(d).unwrap();
            }
            s.run_jobs_now().unwrap();
            if s.busy() {
                return Err(format!("life {life}: busy with nothing to do"));
            }
        }
        drop(s);
        let ops = r.stop();
        let killed = read_image(dir);
        let end = ops.len();
        let kill = rng.below(4) == 0 && !ops.iter().any(|op| matches!(op, Op::SyncFailed { .. }));
        // (A kill at the end is compared with the real files; others come in the
        // middle of a save or a job.)
        let on = if kill && rng.below(2) == 0 { end } else { rng.below(end as u64 + 1) as usize };
        let mut cuts: Vec<(usize, bool)> = (0..10).map(|_| (rng.below(end as u64 + 1) as usize, false)).collect();
        cuts.extend(beside(&ops, &mut rng).into_iter().map(|n| (n, false)));
        cuts.push((on, true));
        cuts.sort();
        let mut now = disk.clone();
        let mut applied = 0;
        let mut left = None;
        for (n, go_on) in cuts {
            ops[applied..n].iter().for_each(|op| now.apply(op));
            applied = n;
            if go_on && kill && n == end {
                assert!(now.now() == killed, "a change went past the file layer");
            }
            let image = if go_on && kill { now.now() } else { now.cut(&mut rng) };
            write_image(dir, &image);
            let s = Store::open(&at, opts.clone()).map_err(|e| format!("life {life}, cut at {n} of {end} (kill {}): does not open: {e}", go_on && kill))?;
            let ok = match &before {
                Some((end, l)) if n < opened => l.check(*end, &s, &mut rng),
                _ => all.check(n, &s, &mut rng),
            };
            ok.map_err(|e| format!("life {life}, cut at {n} of {end} (kill {}): {e}", go_on && kill))?;
            if go_on {
                // The replicated log goes on from the state that was left.
                let c = s.checkpoint();
                let same = |l: &&(usize, Log)| c <= l.1.len() as u64 && s.scan(b"", None, u64::MAX, usize::MAX).unwrap() == state(&l.1, c);
                let logs = if n < opened { &before.as_ref().map_or(&all, |b| &b.1).logs } else { &all.logs };
                log = logs.iter().rev().filter(|l| n < opened || l.0 <= n).find(same).expect("checked").1.clone();
                left = Some(if kill { now.clone() } else { Disk::new(&image) });
            }
        }
        disk = left.unwrap();
        write_image(dir, &disk.now());
        before = match before {
            // Ended while it opened: what the life before promised still counts.
            Some(b) if kill && on < opened => Some(b),
            _ => kill.then_some((on, all)),
        };
    }
    Ok(())
}

/// The seeds that found something, and `n` more.
fn run(name: &str, found: &[u64], n: u64, errors: bool) {
    let dir = test_dir(name);
    let mut bad = Vec::new();
    for seed in found.iter().copied().chain(seeds(n)) {
        let r = std::panic::catch_unwind(|| store_seed(seed, &dir, errors)).unwrap_or_else(|p| {
            let text = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
            Err(format!("panic: {}", text.unwrap_or_default()))
        });
        if let Err(e) = r {
            eprintln!("{name}: seed {seed}: {e}");
            bad.push(seed);
        }
        nadb_store::disk::watch(&dir, None);
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(bad.is_empty(), "{name}: {} seeds failed: {:?}", bad.len(), &bad[..bad.len().min(20)]);
}
