//! Model test (doc 07 §6): random operations against the engine and against a
//! plain BTreeMap holding the full history; every read must agree.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nadb_store::{Job, Options, Store, TooOld};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

type Op = (u64, Option<(Vec<u8>, Option<Vec<u8>>)>); // version, change (None = no-op entry)

struct Model {
    /// Full history: (key, Reverse(version)) -> value or tombstone.
    hist: BTreeMap<(Vec<u8>, Reverse<u64>), Option<Vec<u8>>>,
    ops: Vec<Op>,
}

impl Model {
    fn get(&self, key: &[u8], at: u64) -> Option<(u64, Vec<u8>)> {
        self.hist
            .range((key.to_vec(), Reverse(at))..)
            .next()
            .filter(|(k, _)| k.0 == key)
            .and_then(|(k, v)| v.clone().map(|v| (k.1 .0, v)))
    }
    fn scan(&self, start: &[u8], end: Option<&[u8]>, at: u64, limit: usize) -> Vec<(Vec<u8>, u64, Vec<u8>)> {
        let mut keys: Vec<Vec<u8>> = self.hist.keys().map(|k| k.0.clone()).collect();
        keys.dedup();
        keys.into_iter()
            .filter(|k| k.as_slice() >= start && end.is_none_or(|e| k.as_slice() < e))
            .filter_map(|k| self.get(&k, at).map(|(v, val)| (k, v, val)))
            .take(limit)
            .collect()
    }
    fn rollback(&mut self, to: u64) {
        self.hist.retain(|k, _| k.1 .0 <= to);
        self.ops.retain(|o| o.0 <= to);
    }
}

fn key(r: &mut Rng, nkeys: u64) -> Vec<u8> {
    format!("k{:03}", r.below(nkeys)).into_bytes()
}

fn apply(s: &mut Store, op: &Op) {
    if let Some((k, v)) = &op.1 {
        s.write(k.clone(), op.0, v.clone());
    }
    s.set_applied(op.0);
}

fn check(s: &Store, m: &Model, r: &mut Rng, nkeys: u64, ctx: &str) {
    let applied = s.applied();
    let lo = s.horizon();
    for _ in 0..20 {
        let at = lo + r.below(applied - lo + 1);
        let k = key(r, nkeys);
        assert_eq!(s.get(&k, at).unwrap(), m.get(&k, at), "{}: get {:?} at {}", ctx, String::from_utf8_lossy(&k), at);
    }
    for _ in 0..3 {
        let at = lo + r.below(applied - lo + 1);
        let a = key(r, nkeys);
        let b = key(r, nkeys);
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let end = if r.below(3) == 0 { None } else { Some(end) };
        let limit = 1 + r.below(40) as usize;
        assert_eq!(s.scan(&start, end.as_deref(), at, limit).unwrap(), m.scan(&start, end.as_deref(), at, limit), "{}: scan at {}", ctx, at);
    }
    if lo > 0 {
        assert_eq!(s.get(b"k000", lo - 1), Err(TooOld { horizon: lo }));
    }
}

fn run_seed(seed: u64, steps: usize) {
    let dir: PathBuf = std::env::temp_dir().join(format!("nadb-store-model-{}-{}", std::process::id(), seed));
    let _ = std::fs::remove_dir_all(&dir);
    let mut r = Rng(seed);
    let opts = Options { mem_limit: 200 + r.below(3000) as usize, max_tables: 1 + r.below(4) as usize, history: 5 + r.below(200), table_size: 300 + r.below(4000), level_base: 1000 + r.below(20_000), order: 1 };
    let nkeys = 5 + r.below(120);
    let mut s = Store::open(&dir, opts.clone()).unwrap();
    let mut m = Model { hist: BTreeMap::new(), ops: Vec::new() };
    let mut held: Vec<Job> = Vec::new(); // jobs "running in the background"
    let mut ver = 0u64;
    for step in 0..steps {
        let ctx = format!("seed {} step {}", seed, step);
        match r.below(100) {
            0..=69 => {
                ver += 1;
                let change = match r.below(10) {
                    0 => None,
                    1 | 2 => Some((key(&mut r, nkeys), None)),
                    _ => {
                        let len = r.below(40) as usize;
                        Some((key(&mut r, nkeys), Some(vec![b'a' + (ver % 26) as u8; len])))
                    }
                };
                let op = (ver, change);
                if let Some((k, v)) = &op.1 {
                    m.hist.insert((k.clone(), Reverse(ver)), v.clone());
                }
                apply(&mut s, &op);
                m.ops.push(op);
            }
            70..=79 => {
                // (A quiet moment: level 0 may become one table.)
                (0..r.below(6)).for_each(|_| s.tidy());
                held.extend(s.take_jobs())
            }
            80..=86 => {
                // Background jobs finish, in random order.
                while !held.is_empty() {
                    let j = held.swap_remove(r.below(held.len() as u64) as usize);
                    let d = j.run(s.dir());
                    s.finish(d).unwrap();
                }
            }
            87..=90 => {
                // Crash: in-flight jobs may have written files, nothing was installed.
                for j in held.drain(..) {
                    if r.below(2) == 0 {
                        let _ = j.run(&dir);
                    }
                }
                drop(s);
                s = Store::open(&dir, opts.clone()).unwrap();
                let cp = s.checkpoint();
                for op in m.ops.iter().filter(|o| o.0 > cp) {
                    apply(&mut s, op);
                }
                assert_eq!(s.applied(), ver, "{}: replay after reopen", ctx);
            }
            91..=93 => {
                let lo = s.horizon().max(ver.saturating_sub(30));
                if ver > lo {
                    let to = lo + r.below(ver - lo);
                    s.rollback(to).unwrap();
                    m.rollback(to);
                    ver = to;
                    // Jobs that were running come back stale and must be discarded.
                    while let Some(j) = held.pop() {
                        let d = j.run(s.dir());
                        s.finish(d).unwrap();
                    }
                }
            }
            _ => s.run_jobs_now().unwrap(),
        }
        if ver > 0 {
            check(&s, &m, &mut r, nkeys, &ctx);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn model_many_seeds() {
    let n: u64 = std::env::var("NADB_STORE_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    for seed in 1..=n {
        run_seed(seed, 600);
    }
}

#[test]
fn corrupt_table_is_refused() {
    let dir = std::env::temp_dir().join(format!("nadb-store-corrupt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Store::open(&dir, Options { mem_limit: 1, max_tables: 100, history: 1000, ..Options::default() }).unwrap();
    for i in 1..=50u64 {
        s.write(format!("key{:02}", i).into_bytes(), i, Some(vec![7; 100]));
    }
    s.set_applied(50);
    s.run_jobs_now().unwrap();
    drop(s);
    let sst = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|e| e == "sst")).unwrap();
    let mut b = std::fs::read(&sst).unwrap();
    let n = b.len();
    b[n - 100] ^= 0x55; // inside the index/bloom area
    std::fs::write(&sst, &b).unwrap();
    assert!(Store::open(&dir, Options::default()).is_err(), "a damaged table must not open");
    let _ = std::fs::remove_dir_all(&dir);
}
