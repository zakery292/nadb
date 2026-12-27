//! Time paged scans over a copied store directory:
//!   cargo run --release -p nadb-store --example scanbench -- DIR START_HEX END_HEX
use std::time::Instant;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let t0 = Instant::now();
    let s = nadb_store::Store::open(std::path::Path::new(&a[1]), Default::default()).unwrap();
    println!("open {:?}  {:?}", t0.elapsed(), s.stats());
    let (start, end) = (hex(&a[2]), hex(&a[3]));
    let at = s.applied();
    let mut from = start.clone();
    let (mut n, mut pages) = (0u64, 0);
    let t = Instant::now();
    loop {
        let tp = Instant::now();
        let page = s.scan(&from, Some(&end), at, 10_000).unwrap();
        if pages < 3 || pages % 50 == 0 {
            println!("page {} {} rows {:?}", pages, page.len(), tp.elapsed());
        }
        pages += 1;
        n += page.len() as u64;
        match page.last() {
            Some((k, _, _)) if page.len() == 10_000 => {
                from = k.clone();
                from.push(0);
            }
            _ => break,
        }
    }
    println!("{} rows in {} pages, {:?}", n, pages, t.elapsed());
    let v = s.view(at).unwrap();
    for _ in 0..2 {
        let t = Instant::now();
        println!("count {} {:?}", v.count_range(&start, &end), t.elapsed());
        let (t, mut bytes, mut sum) = (Instant::now(), 0usize, 0u64);
        v.visit(&start, &end, |_, val| {
            bytes += val.len();
            sum += val.iter().step_by(64).map(|b| *b as u64).sum::<u64>();
            true
        });
        println!("visit, touching values: {} MB {:?} ({})", bytes >> 20, t.elapsed(), sum);
    }
}
