//! What the block cache finds, and what statements read from files, for
//! unlike mixed loads on data about three times its size (doc 07):
//! `cargo run --release -p nadb-store --example cachebench -- LOAD MIB [OPS]`.
//! LOAD: readings, shop, drift; shop+slim: with companions; walk, fits,
//! tiny: the worst cases.
use nadb_store::{cache, slim, Options, Store, View, BLOCKS_READ, BLOCK_BYTES_READ};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

// ---------- the loads ----------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 20) % n
    }
    /// Small numbers far more often: half of all are in the first
    /// 1/2^`skew` part.
    fn skewed(&mut self, n: u64, skew: i32) -> u64 {
        let u = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        ((u.powi(skew) * n as f64) as u64).min(n - 1)
    }
}

/// Table, index (0: the rows), and the parts of the key.
fn key(table: u32, index: u16, parts: &[u64]) -> Vec<u8> {
    let mut k = table.to_be_bytes().to_vec();
    k.extend_from_slice(&index.to_be_bytes());
    parts.iter().for_each(|p| k.extend_from_slice(&p.to_be_bytes()));
    k
}

/// Packs to about a half, as rows do.
fn value(r: &mut Rng, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len + 32);
    while v.len() < len {
        v.extend_from_slice(format!("field={:016x};state=ok;", r.next()).as_bytes());
    }
    v.truncate(len);
    v
}

const LONG: usize = 2000;
fn short(_: &[u8], v: &[u8], left_out: &mut dyn FnMut(usize)) -> Option<Vec<u8>> {
    (v.len() > LONG).then(|| {
        left_out(1);
        v[..100].to_vec()
    })
}

struct Db {
    s: Store,
    r: Rng,
    ver: u64,
    next: u64,
    narrow: bool,
    /// Blocks and bytes read by flushes and compactions, and their CPU.
    jobs: (u64, u64, f64),
}

fn cpu() -> f64 {
    let s = std::fs::read_to_string("/proc/self/schedstat").unwrap_or_default();
    s.split(' ').next().and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0) / 1e9
}

const SITES: u64 = 300;
const TIMES: u64 = 1600;
const EVENTS: u64 = 150_000;
const BUYERS: u64 = 60_000;
const ORDERS: u64 = 300_000;
const DOCS: u64 = 12_000;
const ROWS: u64 = 450_000;

/// The same row number each time for a rank, but neighbours are not alike.
fn spread(rank: u64, n: u64) -> u64 {
    (rank * 7_368_787) % n
}

impl Db {
    fn write(&mut self, rows: Vec<(Vec<u8>, Option<Vec<u8>>)>) {
        self.ver += 1;
        rows.into_iter().collect::<BTreeMap<_, _>>().into_iter().for_each(|(k, v)| self.s.write(k, self.ver, v));
        self.s.set_applied(self.ver);
        let (n, b, t) = (BLOCKS_READ.load(Relaxed), BLOCK_BYTES_READ.load(Relaxed), cpu());
        self.s.run_jobs_now().unwrap();
        self.jobs.0 += BLOCKS_READ.load(Relaxed) - n;
        self.jobs.1 += BLOCK_BYTES_READ.load(Relaxed) - b;
        self.jobs.2 += cpu() - t;
    }
    fn view(&self) -> View {
        self.s.view(self.ver).unwrap()
    }
    fn get(&self, k: Vec<u8>) -> Option<Vec<u8>> {
        self.view().get(&k)
    }
    /// The last 50 of an index, and their rows.
    fn list(&self, table: u32, of: u64) {
        let v = self.view();
        let found = v.scan_rev_page(&key(table, 1, &[of]), &key(table, 1, &[of + 1]), 50, 1 << 20).0;
        let mut rows: Vec<Vec<u8>> = found.iter().map(|(k, _)| [&key(table, 0, &[])[..], &k[k.len() - 8..]].concat()).collect();
        rows.sort();
        v.get_sorted(&rows.iter().map(|k| &k[..]).collect::<Vec<_>>(), 1 << 20);
    }

    fn fill(&mut self, load: &str) {
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let r = &mut self.r;
        match load {
            "readings" | "walk" | "tiny" => {
                for i in 0..5000 {
                    rows.push((key(1, 0, &[i]), value(r, 400)));
                }
                for t in 0..TIMES {
                    for s in 0..SITES {
                        rows.push((key(2, 0, &[s, t]), value(r, 200)));
                        rows.push((key(2, 1, &[t, s]), Vec::new()));
                    }
                }
                for i in 0..EVENTS {
                    rows.push((key(4, 0, &[i]), value(r, 300)));
                    rows.push((key(4, 1, &[r.skewed(SITES, 2), i]), Vec::new()));
                }
                self.next = EVENTS;
            }
            "shop" => {
                for i in 0..BUYERS {
                    rows.push((key(1, 0, &[i]), value(r, 300)));
                }
                for i in 0..ORDERS {
                    rows.push((key(2, 0, &[i]), value(r, 220)));
                    rows.push((key(2, 1, &[spread(r.skewed(BUYERS, 3), BUYERS), i]), Vec::new()));
                }
                for i in 0..DOCS {
                    let n = 3000 + r.below(6000) as usize;
                    rows.push((key(3, 0, &[i]), value(r, n)));
                }
                self.next = ORDERS;
            }
            "fits" => (0..40_000).for_each(|i| rows.push((key(1, 0, &[i]), value(r, 400)))),
            _ => (0..ROWS).for_each(|i| rows.push((key(1, 0, &[i]), value(r, 380)))),
        }
        rows.sort();
        for c in rows.chunks(2000) {
            self.write(c.iter().cloned().map(|(k, v)| (k, Some(v))).collect());
        }
    }

    fn op(&mut self, load: &str, n: u64, of: u64) {
        let what = self.r.below(100);
        let _tally = nadb_store::cpu::tally_by(Some(Default::default()));
        match load {
            "readings" | "tiny" | "walk" => self.readings(what, n, load == "walk"),
            "shop" => self.shop(what),
            "fits" => {
                let i = self.r.below(40_000);
                if what < 90 {
                    self.get(key(1, 0, &[i]));
                } else {
                    let v = value(&mut self.r, 400);
                    self.write(vec![(key(1, 0, &[i]), Some(v))]);
                }
            }
            _ => self.drift(what, n, of),
        }
    }

    fn readings(&mut self, what: u64, n: u64, walks: bool) {
        let site = self.r.skewed(SITES, 2);
        let now = TIMES + n / 4 / SITES;
        if walks && n % 2000 == 0 {
            let (v, mut from, mut rows) = (self.view(), key(2, 0, &[]), 0);
            loop {
                let (page, more) = v.scan_page(&from, &key(2, 1, &[]), 1000, 1 << 20);
                rows += page.len();
                let Some((k, _)) = page.last().filter(|_| more) else { break };
                from = [&k[..], &[0]].concat();
            }
            assert!(rows > 400_000);
        }
        match what {
            0..=34 => {
                let i = spread(site * 16 + self.r.below(2), 5000);
                self.get(key(1, 0, &[i]));
            }
            35..=49 => drop(self.view().scan_rev_page(&key(2, 0, &[site]), &key(2, 0, &[site + 1]), 1, 1 << 20)),
            50..=64 => self.list(4, site),
            // A day to the year, pages of 1000; or all sites for a while.
            65..=67 => {
                let days = 1 + self.r.skewed(365, 2);
                let from = now.saturating_sub(days * TIMES / 365 + 5);
                self.view().scan_page(&key(2, 0, &[site, from]), &key(2, 0, &[site + 1]), 2000, 1 << 20);
            }
            68..=70 => {
                let days = 1 + self.r.skewed(365, 2);
                let from = now.saturating_sub(days * TIMES / 365 + 5);
                self.view().visit(&key(2, 0, &[site, from]), &key(2, 0, &[site + 1]), |_, _| true);
            }
            71..=82 => {
                let (k, v) = (self.r.skewed(5000, 3), value(&mut self.r, 400));
                self.write(vec![(key(1, 0, &[spread(k, 5000)]), Some(v))]);
            }
            _ => {
                let (site, t) = (n / 4 % SITES, now);
                let v = value(&mut self.r, 200);
                let e = value(&mut self.r, 300);
                let id = self.next;
                self.next += 1;
                let of = self.r.skewed(SITES, 2);
                self.write(vec![(key(2, 0, &[site, t]), Some(v)), (key(2, 1, &[t, site]), Some(vec![])), (key(4, 0, &[id]), Some(e)), (key(4, 1, &[of, id]), Some(vec![]))]);
            }
        }
    }

    fn shop(&mut self, what: u64) {
        let buyer = spread(self.r.skewed(BUYERS, 4), BUYERS);
        match what {
            0..=34 => drop(self.get(key(1, 0, &[buyer]))),
            35..=54 => self.list(2, buyer),
            55..=64 => {
                let i = spread(self.r.skewed(DOCS, 3), DOCS);
                self.get(key(3, 0, &[i]));
            }
            // A page of documents, without their text.
            65..=69 => {
                let from = self.r.skewed(DOCS, 2);
                let v = self.view();
                let v = if self.narrow { v.narrow(3, &[true, false]).unwrap_or(v) } else { v };
                v.scan_page(&key(3, 0, &[from]), &key(3, 1, &[]), 50, 1 << 20);
            }
            70..=84 => {
                let (i, v) = (self.next - 1 - self.r.skewed(self.next, 4), value(&mut self.r, 220));
                self.write(vec![(key(2, 0, &[i]), Some(v))]);
            }
            85..=87 => {
                let n = 3000 + self.r.below(6000) as usize;
                let (i, v) = (self.r.below(DOCS), value(&mut self.r, n));
                self.write(vec![(key(3, 0, &[i]), Some(v))]);
            }
            _ => {
                let (i, v) = (self.next, value(&mut self.r, 220));
                self.next += 1;
                self.write(vec![(key(2, 0, &[i]), Some(v)), (key(2, 1, &[buyer, i]), Some(vec![]))]);
            }
        }
    }

    /// What is used often moves on all the time.
    fn drift(&mut self, what: u64, n: u64, of: u64) {
        let hot = (ROWS * 3 / 4 * n / of + self.r.skewed(ROWS / 10, 2)) % ROWS;
        let any = self.r.below(ROWS);
        let i = if what % 8 == 0 { any } else { hot };
        match what {
            0..=54 => drop(self.get(key(1, 0, &[spread(i, ROWS)]))),
            55..=69 => {
                let (at, n) = (spread(hot / 64, ROWS / 64) * 64, 20 + self.r.below(180) as usize);
                let v = self.view();
                if what % 2 == 0 {
                    v.scan_rev_page(&key(1, 0, &[]), &key(1, 0, &[at]), n, 1 << 20);
                } else {
                    v.scan_page(&key(1, 0, &[at]), &key(1, 1, &[]), n, 1 << 20);
                }
            }
            70..=74 => self.write(vec![(key(1, 0, &[any]), None)]),
            _ => {
                let v = value(&mut self.r, 380);
                self.write(vec![(key(1, 0, &[spread(i, ROWS)]), Some(v))]);
            }
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (load, mib) = (&a[1], a[2].parse::<u64>().unwrap());
    let ops: u64 = a.get(3).map_or(200_000, |n| n.parse().unwrap());
    let (load, narrow) = (load.trim_end_matches("+slim"), load.ends_with("+slim"));
    if narrow {
        slim::shorten_with(short);
    }
    let dir = std::env::temp_dir().join(format!("nadb-cachebench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Everything 1/32 of a server with 2 GiB for the cache.
    let opts = Options { mem_limit: 256 << 10, table_size: 1 << 20, level_base: 4 << 20, history: 1000, ..Options::default() };
    let c = cache::global();
    c.set_capacity(mib << 20);
    let mut db = Db { s: Store::open(&dir, opts).unwrap(), r: Rng(0x9E37_79B9), ver: 0, next: 0, narrow, jobs: (0, 0, 0.0) };
    db.fill(load);
    std::thread::sleep(Duration::from_millis(300));
    println!("{load}: {:.0} MiB in files, tables per level {:?}", db.s.stats().table_bytes as f64 / (1 << 20) as f64, db.s.stats().level_tables);
    let (warm, mut last, mut most) = (ops / 3, 0, 0);
    let now = || (c.hits.load(Relaxed), c.misses.load(Relaxed), BLOCKS_READ.load(Relaxed), BLOCK_BYTES_READ.load(Relaxed), cpu());
    let (mut at, mut jobs) = (now(), db.jobs);
    for n in 0..ops {
        if n == warm {
            (at, jobs) = (now(), db.jobs);
        }
        if n > warm && n % 1000 == 0 {
            let all = BLOCKS_READ.load(Relaxed) - db.jobs.0;
            most = most.max(all - last);
            last = all;
        } else if n == warm {
            last = BLOCKS_READ.load(Relaxed) - db.jobs.0;
        }
        db.op(load, n, ops);
    }
    {
        let (h, m, b, by, t) = now();
        let n = (ops - warm) as f64;
        let (h, m) = (h - at.0, m - at.1);
        let j = (db.jobs.0 - jobs.0, db.jobs.1 - jobs.1, db.jobs.2 - jobs.2);
        println!("worst 1000 statements: {most} blocks; counted: {:.2} % found of {}", 100.0 * h as f64 / (h + m).max(1) as f64, h + m);
        println!("statements read {} blocks, {:.1} MiB, {:.3} a statement, {:.1} us CPU; jobs {} blocks, {:.1} us a statement; cache {} of {} MiB", b - at.2 - j.0, (by - at.3 - j.1) as f64 / (1 << 20) as f64, (b - at.2 - j.0) as f64 / n, (t - at.4 - j.2) * 1e6 / n, j.0, j.2 * 1e6 / n, c.bytes() >> 20, c.capacity() >> 20);
    }
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
