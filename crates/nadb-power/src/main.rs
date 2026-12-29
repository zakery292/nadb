//! Power cuts and disk errors under real servers.
//!
//!   nadb-power NADB DIR PORT FROM TO
//!
//! NADB is a server built with the feature `power`. For each seed three of
//! them (two data nodes, a witness) take writes; then one or all are killed
//! and their files put back as a power cut at that moment could have left
//! them (from what each wrote down of its changes), or one gets a disk error.
//! They start again, and every confirmed write is looked for.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nadb_core::SmallRng;
use nadb_power::{trace, write_image, Disk, Image};

struct Server {
    id: usize,
    child: Option<Child>,
    disk: Disk,
}

struct Cluster {
    nadb: PathBuf,
    dir: PathBuf,
    port: usize,
    servers: Vec<Server>,
    /// What a sync takes.
    sync_ms: u64,
}

type Conn = BufReader<TcpStream>;

fn connect(port: usize) -> Option<Conn> {
    let s = TcpStream::connect(("127.0.0.1", port as u16)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(12))).ok()?;
    s.set_nodelay(true).ok()?;
    Some(BufReader::new(s))
}

fn ask(c: &mut Conn, line: &str) -> Option<String> {
    c.get_mut().write_all(format!("{line}\n").as_bytes()).ok()?;
    let mut o = String::new();
    c.read_line(&mut o).ok().filter(|n| *n > 0)?;
    Some(o)
}

/// The number after `"name":`.
fn number(json: &str, name: &str) -> Option<u64> {
    let rest = json.split(&format!("\"{name}\":")).nth(1)?;
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

impl Cluster {
    fn data(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn trace(&self, i: usize) -> PathBuf {
        self.dir.join(format!("{i}.trace"))
    }

    fn client_port(&self, i: usize) -> usize {
        self.port + 100 + i
    }

    fn start(&mut self, i: usize, fault: Option<&str>) {
        let p = self.port;
        let spec = format!("0=D@127.0.0.1:{}:{},1=D@127.0.0.1:{}:{},2=W@127.0.0.1:{}:{}", p, p + 100, p + 1, p + 101, p + 2, p + 102);
        let log = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join(format!("{i}.log"))).unwrap();
        let mut c = Command::new(&self.nadb);
        c.args(["serve", "--new-cluster", "--id", &i.to_string(), "--cluster", &spec, "--dir"]).arg(self.data(i));
        c.env("NADB_POWER_TRACE", self.trace(i)).env_remove("NADB_POWER_FAULT").stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
        c.env("NADB_POWER_SYNC_MS", self.sync_ms.to_string());
        if let Some(f) = fault {
            c.env("NADB_POWER_FAULT", f);
        }
        self.servers[i].child = Some(c.spawn().expect("start the server"));
    }

    fn kill(&mut self, i: usize) {
        if let Some(mut c) = self.servers[i].child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Its files as the cut (or the kill alone) leaves them.
    fn leave(&mut self, i: usize, cut: Option<&mut SmallRng>) -> Result<(), String> {
        let (dir, trace) = (self.data(i), self.trace(i));
        let disk = &mut self.servers[i].disk;
        for op in trace::read(&trace).map_err(|e| e.to_string())? {
            disk.apply(&op);
        }
        if let Some(rng) = cut {
            let image = disk.cut(rng);
            *disk = Disk::new(&image);
            write_image(&dir, &image);
        } else {
            // (The kill may have come between a change and its line in the
            // trace: then it has not been made. Nobody was told of it yet.)
            write_image(&dir, &disk.now());
        }
        std::fs::remove_file(&trace).map_err(|e| e.to_string())
    }

    /// The node that takes writes, once there is one.
    fn leader(&mut self) -> Result<usize, String> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            // (The witness too: without it the others go on, and nothing is tested.)
            for i in 0..3 {
                if let Some(Ok(Some(how))) = self.servers[i].child.as_mut().map(|c| c.try_wait()) {
                    return Err(format!("node {i} is not running: {how}"));
                }
                if i < 2 && connect(self.client_port(i)).and_then(|mut c| ask(&mut c, "PUT instant probe x")).is_some_and(|a| a.contains("\"ok\":true")) {
                    return Ok(i);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err("no node takes writes after 30 s".into())
    }

    /// Every row of node `i` once it has applied what `upto` counts.
    fn keys(&self, i: usize, upto: u64, round: usize) -> Result<Vec<String>, String> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            if let Some(mut c) = connect(self.client_port(i)) {
                if ask(&mut c, "STATUS").and_then(|s| number(&s, "applied")).is_some_and(|a| a >= upto) {
                    let mut keys = Vec::new();
                    // (An answer has 10,000 rows at most: a writer's at a time.)
                    for name in (0..=round).flat_map(|r| (0..4).map(move |w| format!("w{r}-{w}-"))) {
                        let a = loop {
                            let a = ask(&mut c, &format!("SCAN {name} LIMIT 10000 AT {upto}")).ok_or("no answer to SCAN")?;
                            if !a.contains("\"error\":\"busy\"") {
                                break a;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        };
                        if !a.contains("\"ok\":true") {
                            return Err(format!("node {i}: SCAN: {a:.200}"));
                        }
                        keys.extend(a.split("[\"").skip(1).map(|k| k.split('"').next().unwrap().to_string()));
                    }
                    return Ok(keys);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(format!("node {i} does not get to {upto} in 30 s"))
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        (0..self.servers.len()).for_each(|i| self.kill(i));
    }
}

/// A confirmed write.
#[derive(Clone)]
struct Acked {
    key: String,
    index: u64,
    instant: bool,
}

fn write_for(port: usize, name: String, size: usize, stop: Arc<AtomicBool>, acked: Arc<Mutex<Vec<Acked>>>) {
    let mut n = 0;
    let Some(mut c) = connect(port) else { return };
    while !stop.load(Ordering::Relaxed) {
        n += 1;
        let (key, instant) = (format!("w{name}-{n:05}"), n % 3 == 0);
        let Some(a) = ask(&mut c, &format!("PUT {} {key} {}", if instant { "instant" } else { "default" }, "v".repeat(size))) else { return };
        if !a.contains("\"ok\":true") {
            return;
        }
        acked.lock().unwrap().push(Acked { key, index: number(&a, "index").unwrap(), instant });
    }
}

fn seed(nadb: &Path, dir: &Path, port: usize, seed: u64) -> Result<String, String> {
    let mut rng = SmallRng::new(seed);
    let _ = std::fs::remove_dir_all(dir);
    (0..3).for_each(|i| std::fs::create_dir_all(dir.join(i.to_string())).unwrap());
    let servers = (0..3).map(|id| Server { id, child: None, disk: Disk::new(&Image::new()) }).collect();
    let mut c = Cluster { nadb: nadb.to_path_buf(), dir: dir.to_path_buf(), port, servers, sync_ms: [0, 4, 25][rng.below(3) as usize] };
    (0..3).for_each(|i| c.start(i, None));
    let mut all: Vec<Acked> = Vec::new();
    let (mut lost, mut errors) = (0, 0);
    // Small rows, or big ones that fill the memtable every few hundred.
    let size = [100, 5_000, 60_000][rng.below(3) as usize];
    for round in 0..5 {
        let l = c.leader().map_err(|e| format!("round {round}: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let acked = Arc::new(Mutex::new(Vec::new()));
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let (p, s, a) = (c.client_port(l), stop.clone(), acked.clone());
                std::thread::spawn(move || write_for(p, format!("{round}-{w}"), size, s, a))
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50 + rng.below(700)));
        let one = rng.below(3) as usize;
        let how = rng.below(5);
        match how {
            0 | 1 => {
                // Everything at once.
                (0..3).for_each(|i| c.kill(i));
                for i in 0..3 {
                    c.leave(i, Some(&mut rng))?;
                }
            }
            2 | 3 => {
                c.kill(one);
                c.leave(one, if how == 2 { Some(&mut rng) } else { None })?;
            }
            _ => {
                // It comes back with a disk that fails soon: it must stop by itself.
                c.kill(one);
                c.leave(one, None)?;
                let fault = format!("{}:{}", ["sync", "write", "full"][rng.below(3) as usize], 5 + rng.below(30));
                c.start(one, Some(&fault));
                let t = Instant::now();
                let child = c.servers[one].child.as_mut().unwrap();
                while child.try_wait().unwrap().is_none() {
                    if t.elapsed() > Duration::from_secs(10) {
                        return Err(format!("round {round}: node {one} runs on after a disk error ({fault}), or never met it"));
                    }
                    // (Writes go on, so that it has something to do.)
                    for i in 0..2 {
                        connect(port + 100 + i).and_then(|mut c| ask(&mut c, "PUT default probe y"));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                errors += 1;
                c.kill(one);
                c.leave(one, Some(&mut rng))?;
            }
        }
        stop.store(true, Ordering::Relaxed);
        writers.into_iter().for_each(|w| w.join().unwrap());
        all.extend(acked.lock().unwrap().iter().cloned());
        for i in 0..3 {
            if c.servers[i].child.is_none() {
                c.start(i, None);
            }
        }
        let l = c.leader().map_err(|e| format!("round {round} (fall {how}): {e}"))?;
        let mut conn = connect(c.client_port(l)).ok_or("the leader is gone")?;
        let at = ask(&mut conn, "PUT instant probe z").and_then(|a| number(&a, "index")).ok_or("no index")?;
        let keys = [c.keys(0, at, round)?, c.keys(1, at, round)?];
        if keys[0] != keys[1] {
            return Err(format!("round {round} (fall {how}): the data nodes differ: {} and {} rows", keys[0].len(), keys[1].len()));
        }
        let have: std::collections::HashSet<&String> = keys[0].iter().collect();
        let gone: Vec<&Acked> = all.iter().filter(|a| !have.contains(&a.key)).collect();
        if let Some(a) = gone.iter().find(|a| a.instant || how > 1) {
            return Err(format!("round {round} (fall {how}): {} (index {}, instant: {}) was confirmed and is gone, one of {}", a.key, a.index, a.instant, gone.len()));
        }
        // Lost from the end, or not at all.
        if let Some(first) = gone.iter().map(|a| a.index).min() {
            if let Some(a) = all.iter().find(|a| a.index > first && have.contains(&a.key)) {
                return Err(format!("round {round}: a hole: the write at {first} is gone, {} at {} is there", a.key, a.index));
            }
        }
        lost += gone.len();
        all.retain(|a| have.contains(&a.key));
        debug_assert!(c.servers.iter().enumerate().all(|(i, s)| s.id == i));
    }
    Ok(format!("{} confirmed writes of {size} bytes, {lost} lost from the end when all failed, {errors} disk errors", all.len() + lost))
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [nadb, dir, port, from, to] = &a[..] else {
        eprintln!("usage: nadb-power NADB DIR PORT FROM TO   (NADB built with --features power)");
        std::process::exit(2)
    };
    let mut bad = 0;
    for n in from.parse().unwrap()..to.parse().unwrap() {
        match seed(Path::new(nadb), Path::new(dir), port.parse().unwrap(), n) {
            Ok(s) => println!("seed {n}: {s}"),
            Err(e) => {
                println!("seed {n}: FAILED: {e}");
                let _ = std::fs::rename(dir, format!("{dir}-failed-{n}")); // to look at
                bad += 1;
            }
        }
    }
    println!("{bad} failed");
    std::process::exit((bad > 0) as i32);
}
