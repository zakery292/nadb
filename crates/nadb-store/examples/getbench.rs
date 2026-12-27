//! Point-read cost: `cargo run --release -p nadb-store --example getbench [dir]`.
//! Loads 2M keys in batches (as a restore does), then times reads of keys
//! that exist and keys that do not (what every duplicate check does).
use nadb_store::{Options, Store};
use std::time::Instant;

fn main() {
    let dir = std::env::args().nth(1).map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("nadb-getbench"));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Store::open(&dir, Options::default()).unwrap();
    let n: u64 = 2_000_000;
    let t = Instant::now();
    let mut ver = 0;
    for chunk in 0..(n / 2000) {
        ver += 1;
        for i in 0..2000u64 {
            let k = chunk * 2000 + i;
            // A row key and an index key (scattered), as an INSERT writes.
            s.write(format!("\0\0\0\x07\0\0row{:012}", k).into_bytes(), ver, Some(vec![7u8; 120]));
            s.write(format!("\0\0\0\x07\0\x01ix{:012}", (k * 7919) % n).into_bytes(), ver, Some(Vec::new()));
        }
        s.set_applied(ver);
        s.run_jobs_now().unwrap();
    }
    println!("loaded {} keys in {:.1} s; levels {:?}", 2 * n, t.elapsed().as_secs_f64(), s.stats().level_tables);
    for (what, f) in [("absent row keys", 0u8), ("absent index keys", 1), ("present row keys", 2)] {
        let t = Instant::now();
        let m = 200_000u64;
        let mut hits = 0;
        for i in 0..m {
            let k = match f {
                0 => format!("\0\0\0\x07\0\0row{:012}", n + i),
                1 => format!("\0\0\0\x07\0\x01ix{:012}x", (i * 104729) % n),
                _ => format!("\0\0\0\x07\0\0row{:012}", (i * 104729) % n),
            };
            if s.get(k.as_bytes(), ver).unwrap().is_some() {
                hits += 1;
            }
        }
        println!("{:18} {:6.2} µs per get ({} hits)", what, t.elapsed().as_secs_f64() * 1e6 / m as f64, hits);
    }
}
