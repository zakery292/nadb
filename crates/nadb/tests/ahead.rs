//! Transactions of many connections at once, whose statements are all tried
//! by their connection first (`NADB_AHEAD=check`), with a moment for others
//! to change what was read before the loop looks at it.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Node(Child, std::path::PathBuf);

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

#[derive(Clone, Copy)]
struct Ports {
    mysql: u16,
    http: u16,
}

fn start() -> (Node, Ports) {
    let p = common::ports(4);
    let dir = std::env::temp_dir().join(format!("nadb-ahead-{}-{}", std::process::id(), p[2]));
    std::fs::create_dir(&dir).unwrap();
    let node = Command::new(env!("CARGO_BIN_EXE_nadb"))
        .args(["serve", "--new-cluster", "--id", "0", "--dir"])
        .arg(&dir)
        .args(["--mysql", &format!("127.0.0.1:{}", p[2]), "--http", &format!("127.0.0.1:{}", p[3])])
        .env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1]))
        .env("NADB_AHEAD", "check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let node = Node(node, dir);
    let up = (0..100).any(|_| Client::login(p[2]).is_some() || { std::thread::sleep(Duration::from_millis(200)); false });
    assert!(up, "no login");
    (node, Ports { mysql: p[2], http: p[3] })
}

struct Client(TcpStream);

impl Client {
    fn packet(&mut self) -> Vec<u8> {
        let mut h = [0; 4];
        self.0.read_exact(&mut h).unwrap();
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

    /// PROTOCOL_41, SECURE_CONNECTION, PLUGIN_AUTH; root without a password.
    fn login(port: u16) -> Option<Client> {
        let s = TcpStream::connect(("127.0.0.1", port)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        s.set_nodelay(true).unwrap();
        let mut c = Client(s);
        c.packet();
        let mut r = 0x0008_8200u32.to_le_bytes().to_vec();
        r.extend_from_slice(&[0, 0, 0, 1, 45]);
        r.extend_from_slice(&[0; 23]);
        r.extend_from_slice(b"root\0\0mysql_native_password\0");
        c.send(1, &r);
        (c.packet()[0] == 0).then_some(c)
    }

    /// Its rows, or the number of its error.
    fn rows(&mut self, sql: &str) -> Result<Vec<Vec<String>>, String> {
        self.send(0, &[&[3], sql.as_bytes()].concat());
        let fault = |p: &[u8]| u16::from_le_bytes([p[1], p[2]]).to_string();
        let end = |p: &[u8]| p[0] == 0xfe && p.len() < 9;
        match self.packet() {
            p if p[0] == 0 => return Ok(Vec::new()),
            p if p[0] == 0xff => return Err(fault(&p)),
            _ => {}
        }
        while !end(&self.packet()) {}
        let mut rows = Vec::new();
        loop {
            let p = self.packet();
            if p[0] == 0xff {
                return Err(fault(&p));
            }
            if end(&p) {
                return Ok(rows);
            }
            let (mut row, mut at) = (Vec::new(), 0);
            while at < p.len() {
                // (All cells here are short, or NULL.)
                let n = if p[at] == 0xfb { 0 } else { p[at] as usize };
                row.push(String::from_utf8(p[at + 1..at + 1 + n].to_vec()).unwrap());
                at += 1 + n;
            }
            rows.push(row);
        }
    }
}

/// How many statements were tried, and how many of them in vain.
fn tried(http: u16) -> (u64, u64) {
    let mut s = TcpStream::connect(("127.0.0.1", http)).unwrap();
    s.write_all(b"GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    let of = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_else(|| panic!("{text}")).trim().parse().unwrap();
    (of("nadb_statements_tried_ahead_total "), of("nadb_statements_tried_in_vain_total "))
}

fn all(c: &mut Client, of: &[&str]) {
    for sql in of {
        c.rows(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

struct Roll(u64);

impl Roll {
    fn n(&mut self, k: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % k
    }
}

/// One transaction until it is committed. False: another one's lock or write
/// was in its way, and it is rolled back.
fn through(c: &mut Client, level: &str, work: impl Fn(&mut Client) -> Result<(), String>) -> bool {
    all(c, &[&format!("SET TRANSACTION ISOLATION LEVEL {level}"), "BEGIN"]);
    let end = work(c).and_then(|_| c.rows("COMMIT").map(|_| ()));
    match end {
        Ok(()) => true,
        Err(e) if ["1213", "1205"].contains(&&*e) => {
            all(c, &["ROLLBACK"]);
            false
        }
        Err(e) => panic!("{e}"),
    }
}

/// Counters that all raise, one written from what was read FOR UPDATE and
/// one in place, with a row for each raise: nothing is lost, and each number
/// was given once. At every level, though some are refused and try again.
#[test]
fn no_update_is_lost() {
    let (_node, p) = start();
    let mut one = Client::login(p.mysql).unwrap();
    all(&mut one, &["CREATE DATABASE d", "USE d", "CREATE TABLE n (id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY (b))", "INSERT INTO n VALUES (0, 0, 0), (1, 0, 1000000), (2, 0, 2000000)", "CREATE TABLE took (id INT, a INT, by_ INT, PRIMARY KEY (id, a))"]);
    std::thread::scope(|s| {
        for t in 0..8u64 {
            s.spawn(move || {
                let mut c = Client::login(p.mysql).unwrap();
                all(&mut c, &["USE d"]);
                let mut roll = Roll(t + 1);
                for i in 0..60 {
                    let level = ["READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"][roll.n(3) as usize];
                    let id = roll.n(3);
                    while !through(&mut c, level, |c| {
                        let a: u64 = c.rows(&format!("SELECT a FROM n WHERE id = {id} FOR UPDATE"))?[0][0].parse().unwrap();
                        c.rows(&format!("UPDATE n SET a = {} WHERE id = {id}", a + 1))?;
                        c.rows(&format!("UPDATE n SET b = b + 1 WHERE id = {id}"))?;
                        c.rows(&format!("INSERT INTO took VALUES ({id}, {a}, {t})"))?;
                        // It sees what it wrote.
                        assert_eq!(c.rows(&format!("SELECT a FROM n WHERE id = {id} FOR UPDATE"))?, [[(a + 1).to_string()]]);
                        if i % 7 == 0 {
                            c.rows(&format!("DELETE FROM took WHERE id = {id} AND a = {a}"))?;
                            assert!(c.rows(&format!("SELECT * FROM took WHERE id = {id} AND a = {a} FOR UPDATE"))?.is_empty());
                            c.rows(&format!("INSERT INTO took VALUES ({id}, {a}, {t})"))?;
                        }
                        Ok(())
                    }) {}
                }
            });
        }
    });
    let n = |c: &mut Client, sql: &str| c.rows(sql).unwrap()[0][0].clone();
    assert_eq!(n(&mut one, "SELECT SUM(a) FROM n"), "480");
    assert_eq!(n(&mut one, "SELECT SUM(b) FROM n"), "3000480");
    assert_eq!(n(&mut one, "SELECT COUNT(*) FROM took"), "480");
    assert_eq!(n(&mut one, "SELECT COUNT(*) FROM n WHERE b <> id * 1000000 + a"), "0");
    let (ahead, vain) = tried(p.http);
    assert!(ahead > 2_000 && vain > 0 && vain < ahead, "{ahead} {vain}");
}

/// SERIALIZABLE: of two doctors on call one may go, if the other stays; and
/// of a name that is free one may take it. What one only read counts too.
#[test]
fn serializable_transactions_are_as_if_one_came_after_the_other() {
    let (_node, p) = start();
    let mut one = Client::login(p.mysql).unwrap();
    all(&mut one, &["CREATE DATABASE d", "USE d", "CREATE TABLE doc (id INT PRIMARY KEY, on_call INT)", "CREATE TABLE name (id INT PRIMARY KEY, other INT)"]);
    for pair in 0..40 {
        all(&mut one, &[&format!("INSERT INTO doc VALUES ({}, 1), ({}, 1)", pair * 2, pair * 2 + 1)]);
    }
    let meet = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        for t in 0..2u64 {
            let meet = &meet;
            s.spawn(move || {
                let mut c = Client::login(p.mysql).unwrap();
                all(&mut c, &["USE d"]);
                for pair in 0..40u64 {
                    let (me, other) = (pair * 2 + t, pair * 2 + 1 - t);
                    meet.wait();
                    through(&mut c, "SERIALIZABLE", |c| {
                        if c.rows(&format!("SELECT on_call FROM doc WHERE id = {other}"))? == [["1"]] {
                            c.rows(&format!("UPDATE doc SET on_call = 0 WHERE id = {me}"))?;
                        }
                        // (A key that is missing was read as well.)
                        if c.rows(&format!("SELECT * FROM name WHERE id = {other}"))?.is_empty() {
                            c.rows(&format!("INSERT INTO name VALUES ({me}, {other})"))?;
                        }
                        Ok(())
                    });
                }
            });
        }
    });
    assert!(one.rows("SELECT a.id FROM doc a JOIN doc b ON b.id = a.id + 1 WHERE a.id % 2 = 0 AND a.on_call + b.on_call = 0").unwrap().is_empty());
    assert!(one.rows("SELECT a.id FROM name a JOIN name b ON b.id = a.other").unwrap().is_empty());
}

/// Parents and children: no child without its parent, no name given twice.
#[test]
fn keys_hold_whoever_comes_between() {
    let (_node, p) = start();
    let mut one = Client::login(p.mysql).unwrap();
    all(&mut one, &["CREATE DATABASE d", "USE d", "CREATE TABLE p (id INT PRIMARY KEY)", "CREATE TABLE c (id INT PRIMARY KEY, u INT, p INT, UNIQUE KEY (u), FOREIGN KEY (p) REFERENCES p (id))"]);
    std::thread::scope(|s| {
        for t in 0..6u64 {
            s.spawn(move || {
                let mut c = Client::login(p.mysql).unwrap();
                all(&mut c, &["USE d"]);
                let mut roll = Roll(t + 100);
                for _ in 0..150 {
                    let (id, u, of, kind) = (roll.n(10), roll.n(6), roll.n(4), roll.n(6));
                    through(&mut c, "READ COMMITTED", |c| {
                        let sql = match kind {
                            0 => format!("INSERT INTO p VALUES ({of})"),
                            1 => format!("DELETE FROM p WHERE id = {of}"),
                            2 => format!("DELETE FROM c WHERE id = {id}"),
                            3 => format!("UPDATE c SET u = {u}, p = {of} WHERE id = {id}"),
                            _ => format!("INSERT INTO c VALUES ({id}, {u}, {of})"),
                        };
                        // (A key that is taken, a parent that is missing or has children.)
                        match c.rows(&sql) {
                            Err(e) if ["1062", "1451", "1452"].contains(&&*e) => Ok(()),
                            r => r.map(|_| ()),
                        }
                    });
                }
            });
        }
    });
    assert!(one.rows("SELECT c.id FROM c LEFT JOIN p ON p.id = c.p WHERE p.id IS NULL").unwrap().is_empty());
    assert!(one.rows("SELECT u FROM c GROUP BY u HAVING COUNT(*) > 1").unwrap().is_empty());
    // (And each index says what the rows say.)
    let n = one.rows("SELECT COUNT(*) FROM c").unwrap();
    assert_eq!(one.rows("SELECT COUNT(*) FROM c FORCE INDEX (u) WHERE u >= 0").unwrap(), n);
}

/// A row that others hold: who came first gets it first, each sees what the
/// one before it wrote, a circle is one deadlock, and NOWAIT says so at once.
#[test]
fn locks_are_given_in_their_order() {
    let (_node, p) = start();
    let mut a = Client::login(p.mysql).unwrap();
    all(&mut a, &["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT PRIMARY KEY, n INT)", "INSERT INTO t VALUES (1, 0), (2, 0)", "CREATE TABLE came (at INT PRIMARY KEY, who INT)"]);
    all(&mut a, &["BEGIN", "UPDATE t SET n = 100 WHERE id = 1"]);
    let mut b = Client::login(p.mysql).unwrap();
    all(&mut b, &["USE d", "SET innodb_lock_wait_timeout = 1", "BEGIN"]);
    assert_eq!(b.rows("SELECT n FROM t WHERE id = 1 FOR UPDATE NOWAIT"), Err("3572".into()));
    for sql in ["SELECT n FROM t WHERE id = 1 FOR UPDATE", "UPDATE t SET n = 5 WHERE id = 1", "DELETE FROM t WHERE id = 1"] {
        let from = Instant::now();
        assert_eq!(b.rows(sql), Err("1205".into()), "{sql}");
        assert!(from.elapsed() > Duration::from_millis(800));
    }
    all(&mut b, &["ROLLBACK"]);
    std::thread::scope(|s| {
        for who in 0..5u64 {
            s.spawn(move || {
                let mut c = Client::login(p.mysql).unwrap();
                all(&mut c, &["USE d", "BEGIN"]);
                std::thread::sleep(Duration::from_millis(150 * who));
                let n: u64 = c.rows("SELECT n FROM t WHERE id = 1 FOR UPDATE").unwrap()[0][0].parse().unwrap();
                all(&mut c, &[&format!("INSERT INTO came VALUES ({n}, {who})"), "UPDATE t SET n = n + 1 WHERE id = 1", "COMMIT"]);
            });
        }
        std::thread::sleep(Duration::from_millis(1_200));
        all(&mut a, &["COMMIT"]);
    });
    assert_eq!(a.rows("SELECT at, who FROM came ORDER BY at").unwrap(), (0..5).map(|i| vec![(100 + i).to_string(), i.to_string()]).collect::<Vec<_>>());

    all(&mut a, &["BEGIN", "UPDATE t SET n = 1 WHERE id = 1"]);
    all(&mut b, &["SET innodb_lock_wait_timeout = 15", "BEGIN", "UPDATE t SET n = 2 WHERE id = 2"]);
    let (x, y) = std::thread::scope(|s| {
        let x = s.spawn(|| a.rows("UPDATE t SET n = 1 WHERE id = 2"));
        std::thread::sleep(Duration::from_millis(300));
        let y = b.rows("SELECT * FROM t WHERE id = 1 FOR UPDATE");
        if y.is_err() {
            all(&mut b, &["ROLLBACK"]);
        }
        (x.join().unwrap(), y)
    });
    let of: Vec<_> = [x.err(), y.err()].into_iter().flatten().collect();
    assert_eq!(of, ["1213"]);
}

/// Single writes, beside transactions that write the same rows: none is lost,
/// a number is taken once, and one that wants a row which a transaction holds
/// waits for it and sees what it wrote.
#[test]
fn single_writes_are_as_if_one_came_after_the_other() {
    let (_node, p) = start();
    let mut one = Client::login(p.mysql).unwrap();
    all(&mut one, &["CREATE DATABASE d", "USE d", "CREATE TABLE n (id INT PRIMARY KEY, a INT, b INT, KEY (b))", "INSERT INTO n VALUES (0, 0, 0), (1, 0, 0), (2, 0, 0)", "CREATE TABLE took (id INT PRIMARY KEY, by_ INT)", "CREATE TABLE up (id INT PRIMARY KEY, n INT)"]);
    let got = std::thread::scope(|s| {
        let all_of: Vec<_> = (0..8u64).map(|t| s.spawn(move || {
            let mut c = Client::login(p.mysql).unwrap();
            all(&mut c, &["USE d"]);
            let (mut roll, mut got) = (Roll(t + 1), 0u64);
            for i in 0..150 {
                let id = roll.n(3);
                let raise = format!("UPDATE n SET a = a + 1, b = b + 1 WHERE id = {id}");
                if t < 2 {
                    while !through(&mut c, "READ COMMITTED", |c| {
                        c.rows(&raise)?;
                        c.rows(&format!("SELECT a FROM n WHERE id = {id} FOR UPDATE")).map(|_| ())
                    }) {}
                } else {
                    all(&mut c, &[&raise]);
                }
                all(&mut c, &[&format!("INSERT INTO up VALUES ({}, 1) ON DUPLICATE KEY UPDATE n = n + 1", roll.n(5))]);
                // All of them want the same numbers.
                match c.rows(&format!("INSERT INTO took VALUES ({i}, {t})")) {
                    Ok(_) => got += 1,
                    Err(e) => assert_eq!(e, "1062"),
                }
                // (Its own write is there for it.)
                assert_eq!(c.rows(&format!("SELECT COUNT(*) FROM took WHERE id = {i}")).unwrap(), [["1"]]);
                let mine = 1_000 + t;
                all(&mut c, &[&format!("INSERT INTO took VALUES ({mine}, 0)"), &format!("UPDATE took SET by_ = {i} WHERE id = {mine}")]);
                assert_eq!(c.rows(&format!("SELECT by_ FROM took WHERE id = {mine}")).unwrap(), [[i.to_string()]]);
                all(&mut c, &[&format!("DELETE FROM took WHERE id = {mine}")]);
                assert!(c.rows(&format!("SELECT by_ FROM took WHERE id = {mine}")).unwrap().is_empty());
            }
            got
        })).collect();
        all_of.into_iter().map(|t| t.join().unwrap()).sum::<u64>()
    });
    assert_eq!(got, 150);
    assert_eq!(one.rows("SELECT SUM(a), SUM(b) FROM n").unwrap(), [["1200", "1200"]]);
    assert_eq!(one.rows("SELECT COUNT(*) FROM n FORCE INDEX (b) WHERE b > 0").unwrap(), [["3"]]);
    assert_eq!(one.rows("SELECT SUM(n) FROM up").unwrap(), [["1200"]]);
    let (ahead, vain) = tried(p.http);
    assert!(ahead > 1_000 && vain > 0 && vain < ahead, "{ahead} {vain}");

    all(&mut one, &["UPDATE n SET a = 0", "BEGIN", "UPDATE n SET a = 10 WHERE id = 1"]);
    std::thread::scope(|s| {
        let w = s.spawn(move || {
            let mut c = Client::login(p.mysql).unwrap();
            let from = Instant::now();
            all(&mut c, &["USE d", "UPDATE n SET a = a + 1 WHERE id = 1"]);
            from.elapsed()
        });
        std::thread::sleep(Duration::from_millis(600));
        all(&mut one, &["COMMIT"]);
        assert!(w.join().unwrap() > Duration::from_millis(300));
    });
    assert_eq!(one.rows("SELECT a FROM n WHERE id = 1").unwrap(), [["11"]]);
}

/// A column comes and goes while others write: every row has what its
/// statement gave it, and no statement is answered from another table.
#[test]
fn a_table_changes_in_between() {
    let (_node, p) = start();
    let mut one = Client::login(p.mysql).unwrap();
    all(&mut one, &["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT PRIMARY KEY, n INT, z INT NOT NULL DEFAULT 7)", "INSERT INTO t (id, n) VALUES (1, 0), (2, 0), (3, 0), (4, 0)", "CREATE TABLE alone LIKE t", "INSERT INTO alone SELECT * FROM t"]);
    let end = std::sync::atomic::AtomicBool::new(false);
    let (did, alone) = std::thread::scope(|s| {
        let all_of: Vec<_> = (0..4u64)
            .map(|t| {
                let end = &end;
                s.spawn(move || {
                    let mut c = Client::login(p.mysql).unwrap();
                    all(&mut c, &["USE d"]);
                    let (mut did, mut alone, mut at) = (0u64, 0u64, 0);
                    while !end.load(std::sync::atomic::Ordering::Relaxed) {
                        at += 1;
                        // A single write, and one in a transaction.
                        match c.rows(&format!("UPDATE alone SET n = n + 1 WHERE id = {}", t + 1)) {
                            Ok(_) => alone += 1,
                            Err(e) => assert!(["1205", "1412"].contains(&&*e), "{e}"),
                        }
                        let r = c.rows("BEGIN").and_then(|_| {
                            c.rows(&format!("UPDATE t SET n = n + 1 WHERE id = {}", t + 1))?;
                            c.rows(&format!("INSERT INTO t (id, n) VALUES ({}, 1)", 1_000_000 * (t + 1) + at))?;
                            c.rows("COMMIT")
                        });
                        match r {
                            Ok(_) => did += 1,
                            // (Refused for the change, and told so.)
                            Err(e) => {
                                assert!(["1213", "1205", "1412"].contains(&&*e), "{e}");
                                all(&mut c, &["ROLLBACK"]);
                            }
                        }
                    }
                    (did, alone)
                })
            })
            .collect();
        for i in 0..12 {
            std::thread::sleep(Duration::from_millis(120));
            one.rows(&format!("ALTER TABLE t ADD COLUMN x{i} INT NOT NULL DEFAULT {i}")).unwrap();
            one.rows(&format!("ALTER TABLE alone ADD COLUMN x{i} INT NOT NULL DEFAULT {i}")).unwrap();
        }
        end.store(true, std::sync::atomic::Ordering::Relaxed);
        all_of.into_iter().map(|h| h.join().unwrap()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    });
    let n = |c: &mut Client, sql: &str| c.rows(sql).unwrap()[0][0].clone();
    assert!(did > 50 && alone > 50, "{did} {alone}");
    assert_eq!(n(&mut one, "SELECT SUM(n) FROM alone"), alone.to_string());
    assert_eq!(n(&mut one, "SELECT COUNT(*) FROM alone WHERE z <> 7 OR x0 <> 0 OR x5 <> 5 OR x11 <> 11"), "0");
    assert_eq!(n(&mut one, "SELECT SUM(n) FROM t WHERE id < 5"), did.to_string());
    assert_eq!(n(&mut one, "SELECT COUNT(*) FROM t WHERE id > 5"), did.to_string());
    assert_eq!(n(&mut one, "SELECT COUNT(*) FROM t WHERE z <> 7 OR x0 <> 0 OR x5 <> 5 OR x11 <> 11"), "0");
}
