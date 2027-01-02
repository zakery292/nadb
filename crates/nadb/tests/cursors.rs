//! What cursors may take of a node: a client that opens them and goes away
//! for lunch must not stop the writes of others, nor the node.
#![cfg(target_os = "linux")]
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Node(Child, std::path::PathBuf, u16);

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// A node with these options more, and as many open files as `files`.
fn start(files: u32, more: &[String]) -> (Node, Client) {
    let p = common::ports(3);
    let dir = std::env::temp_dir().join(format!("nadb-cursors-{}-{}", std::process::id(), p[2]));
    std::fs::create_dir(&dir).unwrap();
    let node = Command::new("sh")
        .args(["-c", &format!("ulimit -n {files}; exec \"$@\""), "sh", env!("CARGO_BIN_EXE_nadb"), "serve", "--new-cluster", "--id", "0", "--dir"])
        .arg(&dir)
        .args(["--mysql", &format!("127.0.0.1:{}", p[2])])
        .args(more)
        .env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1]))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let node = Node(node, dir, p[2]);
    let c = (0..100).find_map(|_| Client::login(p[2]).or_else(|| { std::thread::sleep(Duration::from_millis(200)); None })).expect("no login");
    (node, c)
}

struct Client(TcpStream);

impl Client {
    fn packet(&mut self) -> Vec<u8> {
        let mut h = [0; 4];
        self.0.read_exact(&mut h).expect("the node is there");
        let mut p = vec![0; u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize];
        self.0.read_exact(&mut p).unwrap();
        p
    }

    fn send(&mut self, seq: u8, body: &[u8]) {
        let mut p = (body.len() as u32).to_le_bytes().to_vec();
        p[3] = seq;
        p.extend_from_slice(body);
        self.0.write_all(&p).unwrap();
    }

    fn login(port: u16) -> Option<Client> {
        let s = TcpStream::connect(("127.0.0.1", port)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut c = Client(s);
        // (A node that starts looks whether the port is free, and closes it
        // again: who comes in that moment is cut off, and comes again.)
        let mut one = [0];
        c.0.peek(&mut one).ok().filter(|n| *n > 0)?;
        c.packet();
        let mut r = 0x0008_8200u32.to_le_bytes().to_vec();
        r.extend_from_slice(&[0, 0, 0, 1, 45]);
        r.extend_from_slice(&[0; 23]);
        r.extend_from_slice(b"root\0\0mysql_native_password\0");
        c.send(1, &r);
        (c.packet()[0] == 0).then_some(c)
    }

    /// Up to the EOF packet; how many came before it, or an error.
    fn to_end(&mut self) -> Result<usize, u16> {
        let mut n = 0;
        loop {
            let p = self.packet();
            match p[0] {
                0xff => return Err(u16::from_le_bytes([p[1], p[2]])),
                0xfe if p.len() < 9 => return Ok(n),
                _ => n += 1,
            }
        }
    }

    /// As text: rows, 0 for an OK.
    fn ask(&mut self, sql: &str) -> Result<usize, u16> {
        self.send(0, &[&[3], sql.as_bytes()].concat());
        let p = self.packet();
        match p[0] {
            0 => Ok(0),
            0xff => Err(u16::from_le_bytes([p[1], p[2]])),
            _ => self.to_end().and_then(|_| self.to_end()),
        }
    }

    /// Prepared: its number and how many columns it says.
    fn prepare(&mut self, sql: &str) -> Result<(u32, u8), u16> {
        self.send(0, &[&[0x16], sql.as_bytes()].concat());
        let p = self.packet();
        if p[0] == 0xff {
            return Err(u16::from_le_bytes([p[1], p[2]]));
        }
        if p[5] > 0 {
            assert_eq!(self.to_end(), Ok(p[5] as usize));
        }
        Ok((u32::from_le_bytes(p[1..5].try_into().unwrap()), p[5]))
    }

    /// Opens a cursor for it.
    fn open(&mut self, id: u32) -> Result<(), u16> {
        self.send(0, &[&[0x17][..], &id.to_le_bytes(), &[1, 1, 0, 0, 0]].concat());
        let p = self.packet();
        if p[0] == 0xff {
            return Err(u16::from_le_bytes([p[1], p[2]]));
        }
        self.to_end().map(|_| ())
    }

    fn cursor(&mut self, sql: &str) -> Result<u32, u16> {
        let id = self.prepare(sql)?.0;
        self.open(id).map(|_| id)
    }

    fn fetch(&mut self, id: u32, n: u32) -> Result<usize, u16> {
        self.send(0, &[&[0x1c][..], &id.to_le_bytes(), &n.to_le_bytes()].concat());
        self.to_end()
    }

    fn close(&mut self, id: u32) {
        self.send(0, &[&[0x19][..], &id.to_le_bytes()].concat());
    }
}

/// `t`: 8 rows of 1 MB, `s`: one of 100 KB, one of 30 KB.
fn tables(c: &mut Client) {
    for q in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, c LONGTEXT)", "CREATE TABLE d.s (id INT PRIMARY KEY, c LONGTEXT)", "INSERT INTO d.s VALUES (1, REPEAT('a', 100000)), (2, REPEAT('b', 30000))"] {
        assert_eq!(c.ask(q), Ok(0), "{q}");
    }
    for i in 0..8 {
        assert_eq!(c.ask(&format!("INSERT INTO d.t VALUES ({i}, REPEAT('x', 1000000))")), Ok(0));
    }
}

/// 12 idle cursors over 120 MB left no room to write: every INSERT of others
/// was refused (1021) until that client had gone.
#[test]
fn idle_cursors_end_long_before_writes_do() {
    let free = common_free(&std::env::temp_dir());
    // (The limit for writes is some 310 MiB below what is free; cursors end
    // 64 MiB and a tenth above it, and get a quarter of the rest.)
    let least = (free >> 20).saturating_sub(310);
    let (node, mut c) = start(4096, &["--min-free-mb".into(), least.to_string()]);
    tables(&mut c);
    let mut idle = Client::login(node.2).unwrap();
    let mut open = Vec::new();
    let refused = (0..60).find_map(|_| match idle.cursor("SELECT * FROM d.t") {
        Ok(id) => { open.push(id); None }
        Err(e) => Some(e),
    });
    assert_eq!(refused, Some(1021), "{} cursors of 8 MB", open.len());
    std::thread::sleep(Duration::from_millis(2500)); // (The node looks at its disk every second.)
    assert_eq!(c.ask("INSERT INTO d.s VALUES (9, 'new')"), Ok(0), "beside {} cursors", open.len());
    // The connection goes on; what it has can be read; what it closes is free.
    assert_eq!(idle.ask("SELECT 1"), Ok(1));
    if let Some(&id) = open.first() {
        assert_eq!(idle.fetch(id, 100), Ok(8));
        assert!(idle.cursor("SELECT * FROM d.t").is_ok());
    }
    assert!(idle.ask("SELECT * FROM d.t").is_ok(), "without a cursor");
}

/// Free bytes for this user.
fn common_free(dir: &std::path::Path) -> u64 {
    let out = Command::new("df").args(["-B1", "--output=avail"]).arg(dir).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().last().unwrap().trim().parse().unwrap()
}

/// 64 files for each connection and no limit for the node: it ended with
/// "Too many open files".
#[test]
fn cursors_leave_the_node_its_files() {
    let (node, mut c) = start(320, &[]);
    tables(&mut c);
    let mut all: Vec<Client> = (0..20).map(|_| Client::login(node.2).unwrap()).collect();
    let (mut open, mut refused) = (0, 0);
    for i in 0..15 {
        for c in &mut all {
            match c.cursor("SELECT * FROM d.s WHERE id = 1") {
                Ok(_) => open += 1,
                Err(e) => { assert_eq!(e, 1041, "round {i}"); refused += 1; }
            }
        }
    }
    assert!((4..=20).contains(&open) && refused > 0, "{open} open, {refused} refused");
    // (It can still open its own.)
    for i in 0..20 {
        assert_eq!(c.ask(&format!("CREATE TABLE d.n{i} (id INT PRIMARY KEY)")), Ok(0));
        assert_eq!(c.ask(&format!("INSERT INTO d.n{i} VALUES (1)")), Ok(0));
    }
    assert!(Client::login(node.2).is_some());
    for c in &mut all {
        assert_eq!(c.ask("SELECT 1"), Ok(1));
    }
    drop(all);
    assert!((0..50).any(|_| { std::thread::sleep(Duration::from_millis(100)); c.cursor("SELECT * FROM d.s WHERE id = 1").is_ok() }), "the files of a connection that ended are free");
}

/// What waits in memory was counted nowhere.
#[test]
fn cursors_in_memory_share_a_part_of_the_budget() {
    let (node, mut c) = start(4096, &[]);
    tables(&mut c);
    let mut all: Vec<Client> = (0..12).map(|_| Client::login(node.2).unwrap()).collect();
    let (mut ids, mut refused) = (Vec::new(), 0);
    for (n, c) in all.iter_mut().enumerate() {
        let id = c.prepare("SELECT * FROM d.s WHERE id = 2").unwrap().0;
        c.open(id).map_or_else(|e| { assert_eq!(e, 1041); refused += 1; }, |_| ids.push((n, id)));
        for _ in 0..250 {
            match c.cursor("SELECT * FROM d.s WHERE id = 2") {
                Ok(id) => ids.push((n, id)),
                Err(e) => { assert_eq!(e, 1041); refused += 1; }
            }
        }
    }
    // (30 KB take 32 KiB; a quarter of the budget, which is 256 MiB at most, holds 2,000.)
    assert!(refused > 0 && ids.len() <= 2048, "{} open, {refused} refused", ids.len());
    // Others are not touched, nor is its own connection; also a large answer goes out.
    assert_eq!(c.ask("SELECT * FROM d.s"), Ok(2));
    assert_eq!(c.ask("SELECT * FROM d.t"), Ok(8));
    let (n, id) = ids[0];
    assert_eq!(all[n].fetch(id, 1), Ok(1));
    all[n].close(id);
    assert!(all[n].cursor("SELECT * FROM d.s WHERE id = 2").is_ok(), "what one closes is free");
    drop(all);
    std::thread::sleep(Duration::from_millis(500));
    assert!(c.cursor("SELECT * FROM d.s WHERE id = 2").is_ok());
}

/// A cursor ends with its statement, a reset, a new run, and after wait_timeout;
/// the connection goes on.
#[test]
fn a_cursor_ends() {
    let (_node, mut c) = start(4096, &[]);
    tables(&mut c);
    const Q: &str = "SELECT id FROM d.t";
    assert_eq!((c.ask("SET SESSION wait_timeout = 1"), c.ask("SELECT 1 FROM (SELECT @@wait_timeout v) x WHERE v = 1")), (Ok(0), Ok(1)));
    let id = c.cursor(Q).unwrap();
    assert_eq!(c.fetch(id, 1), Ok(1));
    std::thread::sleep(Duration::from_millis(1800));
    assert_eq!(c.fetch(id, 1), Err(1421), "after wait_timeout");
    assert_eq!(c.open(id), Ok(()));
    assert_eq!(c.fetch(id, 3), Ok(3));
    c.send(0, &[&[0x1a][..], &id.to_le_bytes()].concat()); // COM_STMT_RESET
    assert_eq!(c.packet()[0], 0);
    assert_eq!(c.fetch(id, 1), Err(1421));
    assert_eq!(c.open(id), Ok(()));
    c.send(0, &[0x1f]); // COM_RESET_CONNECTION
    assert_eq!(c.packet()[0], 0);
    assert_eq!(c.fetch(id, 1), Err(1243));
    assert_eq!(c.ask("SELECT 1 FROM (SELECT @@wait_timeout v) x WHERE v = 28800"), Ok(1));
    assert_eq!(c.ask("SELECT 1"), Ok(1));
}

/// The columns of SHOW for a temporary table: 0 before.
#[test]
fn a_prepare_of_show_knows_temporary_tables() {
    let (_node, mut c) = start(4096, &[]);
    for q in ["CREATE DATABASE d", "USE d", "CREATE TEMPORARY TABLE own (id INT PRIMARY KEY, c INT, KEY (c))", "CREATE TEMPORARY TABLE other AS SELECT 1 x"] {
        assert_eq!(c.ask(q), Ok(0), "{q}");
    }
    for t in ["own", "other"] {
        for (q, n) in [("SHOW COLUMNS FROM", 6), ("DESCRIBE", 6), ("SHOW FULL COLUMNS FROM", 9), ("SHOW INDEX FROM", 15)] {
            assert_eq!(c.prepare(&format!("{q} {t}")).map(|p| p.1), Ok(n), "{q} {t}");
        }
    }
}

/// On the node that is not the Peacekeeper a refused cursor cut the link its
/// transaction ran on: it was rolled back, and the next statement got 1213.
#[test]
fn a_refused_cursor_leaves_the_transaction_on_either_node() {
    let p = common::ports(8);
    let spec = format!("0=D@127.0.0.1:{}:{},1=D@127.0.0.1:{}:{},2=W@127.0.0.1:{}:{}", p[0], p[1], p[2], p[3], p[4], p[5]);
    let _nodes: Vec<Node> = (0..3)
        .map(|id| {
            let dir = std::env::temp_dir().join(format!("nadb-cursors-{}-{}-{id}", std::process::id(), p[0]));
            std::fs::create_dir(&dir).unwrap();
            // (320 files: a connection has 5 cursors with a file.)
            let mut c = Command::new("sh");
            c.args(["-c", "ulimit -n 320; exec \"$@\"", "sh", env!("CARGO_BIN_EXE_nadb"), "serve", "--new-cluster", "--id", &id.to_string(), "--dir"]).arg(&dir);
            if id < 2 {
                c.args(["--mysql", &format!("127.0.0.1:{}", p[6 + id])]);
            }
            Node(c.env("NADB_CLUSTER", &spec).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap(), dir, 0)
        })
        .collect();
    let mut both: Vec<Client> = (0..2).map(|n| (0..100).find_map(|_| Client::login(p[6 + n]).or_else(|| { std::thread::sleep(Duration::from_millis(200)); None })).expect("no login")).collect();
    assert!((0..100).any(|_| both[0].ask("CREATE DATABASE IF NOT EXISTS ready").map_err(|_| std::thread::sleep(Duration::from_millis(200))).is_ok()));
    tables(&mut both[0]);
    for (n, c) in both.iter_mut().enumerate() {
        assert_eq!(c.ask("BEGIN"), Ok(0));
        assert_eq!(c.ask(&format!("INSERT INTO d.s VALUES ({}, 'first')", 10 + n)), Ok(0));
        let refused = (0..10).find_map(|_| c.cursor("SELECT * FROM d.t").err());
        assert_eq!(refused, Some(1041), "node {n}");
        assert_eq!(c.ask(&format!("INSERT INTO d.s VALUES ({}, 'second')", 20 + n)), Ok(0), "node {n}");
        assert_eq!(c.ask(&format!("SELECT id FROM d.s WHERE id IN ({}, {})", 10 + n, 20 + n)), Ok(2), "node {n}");
        assert_eq!(c.ask("COMMIT"), Ok(0), "node {n}");
    }
    for c in &mut both {
        assert_eq!(c.ask("SELECT id FROM d.s WHERE id >= 10"), Ok(4));
    }
}
