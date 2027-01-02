//! Scheduled events on three nodes of which each in turn is killed: every
//! moment of every event runs once (docs/22-events.md).

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Nodes {
    nodes: Vec<Child>,
    ports: Vec<u16>,
    dir: PathBuf,
}

impl Drop for Nodes {
    fn drop(&mut self) {
        for n in &mut self.nodes {
            let _ = n.kill();
            let _ = n.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn packet(s: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut h = [0; 4];
    s.read_exact(&mut h)?;
    let mut p = vec![0; u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize];
    s.read_exact(&mut p)?;
    Ok(p)
}

/// The rows of an answer as text with `|` between its columns; Err: its error.
/// (Values shorter than 251 bytes.)
fn ask(port: u16, sql: &str) -> Result<Vec<String>, String> {
    let lost = |e: std::io::Error| e.to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(lost)?;
    s.set_read_timeout(Some(Duration::from_secs(10))).map_err(lost)?;
    packet(&mut s).map_err(lost)?;
    let send = |seq: u8, body: &[u8], s: &mut TcpStream| {
        let mut p = (body.len() as u32).to_le_bytes().to_vec();
        p[3] = seq;
        p.extend_from_slice(body);
        s.write_all(&p).map_err(lost)
    };
    let mut r = 0x0008_8200u32.to_le_bytes().to_vec();
    r.extend_from_slice(&[0, 0, 0, 1, 45]);
    r.extend_from_slice(&[0; 23]);
    r.extend_from_slice(b"root\0\0mysql_native_password\0");
    send(1, &r, &mut s)?;
    let error = |p: &[u8]| String::from_utf8_lossy(&p[3..]).into_owned();
    let p = packet(&mut s).map_err(lost)?;
    if p[0] != 0 {
        return Err(error(&p));
    }
    send(0, &[&[3], sql.as_bytes()].concat(), &mut s)?;
    let p = packet(&mut s).map_err(lost)?;
    match p[0] {
        0xff => return Err(error(&p)),
        0 => return Ok(Vec::new()),
        _ => {}
    }
    let is_end = |p: &[u8]| p[0] == 0xfe && p.len() < 9;
    while !is_end(&packet(&mut s).map_err(lost)?) {}
    let mut rows = Vec::new();
    loop {
        let p = packet(&mut s).map_err(lost)?;
        if p[0] == 0xff {
            return Err(error(&p));
        }
        if is_end(&p) {
            return Ok(rows);
        }
        let (mut i, mut row) = (0, Vec::new());
        while i < p.len() {
            let n = usize::from(p[i]);
            i += 1;
            if n == 0xfb {
                row.push("NULL".to_string());
                continue;
            }
            row.push(String::from_utf8_lossy(&p[i..i + n]).into_owned());
            i += n;
        }
        rows.push(row.join("|"));
    }
}

impl Nodes {
    fn start() -> Nodes {
        let p = common::ports(9);
        let dir = std::env::temp_dir().join(format!("nadb-events-{}-{}", std::process::id(), p[0]));
        std::fs::create_dir(&dir).unwrap();
        let mut c = Nodes { nodes: Vec::new(), ports: p, dir };
        for i in 0..3 {
            let n = c.node(i, true);
            c.nodes.push(n);
        }
        c
    }

    fn node(&self, i: usize, new: bool) -> Child {
        let p = &self.ports;
        let all: Vec<String> = (0..3).map(|i| format!("{i}=D@127.0.0.1:{}:{}", p[i], p[3 + i])).collect();
        let mut c = Command::new(env!("CARGO_BIN_EXE_nadb"));
        c.arg("serve").args(new.then_some("--new-cluster")).args(["--id", &i.to_string(), "--dir"]).arg(self.dir.join(i.to_string()));
        c.args(["--mysql", &format!("127.0.0.1:{}", p[6 + i])]).env("NADB_CLUSTER", all.join(",")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    /// From whichever node answers.
    fn ask(&self, sql: &str) -> Vec<String> {
        let (until, mut last) = (Instant::now() + Duration::from_secs(40), String::new());
        while Instant::now() < until {
            for p in &self.ports[6..] {
                match ask(*p, sql) {
                    Ok(r) => return r,
                    Err(e) => last = e,
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("{sql}: {last}");
    }
}

/// The body writes down which moment it was started for. A moment that the
/// next Peacekeeper did not know of would stand there twice.
#[test]
fn each_moment_runs_once_whoever_leads() {
    let mut c = Nodes::start();
    c.ask("CREATE DATABASE IF NOT EXISTS d");
    c.ask("CREATE TABLE d.runs (id INT AUTO_INCREMENT PRIMARY KEY, e INT, slot DATETIME)");
    c.ask("CREATE TABLE d.once (e INT)");
    for e in 0..4 {
        c.ask(&format!("CREATE EVENT IF NOT EXISTS d.e{e} ON SCHEDULE EVERY 1 SECOND DO INSERT INTO d.runs (e, slot) SELECT {e}, LAST_EXECUTED FROM information_schema.EVENTS WHERE EVENT_SCHEMA = 'd' AND EVENT_NAME = 'e{e}'"));
    }
    for e in 1..=15 {
        c.ask(&format!("CREATE EVENT IF NOT EXISTS d.o{e} ON SCHEDULE AT CURRENT_TIMESTAMP + INTERVAL {} SECOND DO INSERT INTO d.once VALUES ({e})", e + 2));
    }
    for i in 0..3 {
        std::thread::sleep(Duration::from_secs(2));
        c.nodes[i].kill().unwrap();
        c.nodes[i].wait().unwrap();
        std::thread::sleep(Duration::from_secs(2));
        c.nodes[i] = c.node(i, false);
        // (Two that were killed and do not hear of each other would be one
        // too many.)
        std::thread::sleep(Duration::from_secs(4));
    }
    std::thread::sleep(Duration::from_secs(3));
    for e in 0..4 {
        c.ask(&format!("ALTER EVENT d.e{e} DISABLE"));
    }
    std::thread::sleep(Duration::from_secs(1));
    let none: [String; 0] = [];
    assert_eq!(c.ask("SELECT * FROM d.runs WHERE slot IS NULL"), none);
    assert_eq!(c.ask("SELECT e, slot, COUNT(*) FROM d.runs GROUP BY e, slot HAVING COUNT(*) > 1"), none);
    assert_eq!(c.ask("SELECT e, COUNT(*) FROM d.once GROUP BY e HAVING COUNT(*) > 1"), none);
    // (One whose claim was confirmed just before its node was killed is lost:
    // at most one for each event and kill.)
    let missed: Vec<i64> = c.ask("SELECT TIMESTAMPDIFF(SECOND, MIN(slot), MAX(slot)) + 1 - COUNT(*) FROM d.runs GROUP BY e").iter().map(|n| n.parse().unwrap()).collect();
    assert!(missed.len() == 4 && missed.iter().all(|n| (0..=3).contains(n)), "{missed:?}");
    let (ran, left) = (c.ask("SELECT COUNT(*) FROM d.once"), c.ask("SELECT COUNT(*) FROM information_schema.EVENTS WHERE EVENT_NAME LIKE 'o%'"));
    assert!(ran[0].parse::<i64>().unwrap() >= 12 && left == ["0"], "{ran:?} {left:?}");
}
