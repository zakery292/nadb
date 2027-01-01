//! Statements over the MySQL protocol, on one connection or two.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const SEVERAL: u32 = 0x0001_0000;

struct Node(Child, std::path::PathBuf);

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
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
    fn login(port: u16, more: u32) -> Option<Client> {
        let s = TcpStream::connect(("127.0.0.1", port)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut c = Client(s);
        // (Its greeting says that it sends the length before the text of an
        // answer, SESSION_TRACK: mysql2 for Node reads it only then.)
        let hello = c.packet();
        let salt = 1 + hello[1..].iter().position(|b| *b == 0).unwrap() + 1 + 4;
        assert_ne!(hello[salt + 8 + 1 + 2 + 1 + 2] & 0x80, 0);
        let mut r = (0x0008_8200 | more).to_le_bytes().to_vec();
        r.extend_from_slice(&[0, 0, 0, 1, 45]);
        r.extend_from_slice(&[0; 23]);
        r.extend_from_slice(b"root\0\0mysql_native_password\0");
        c.send(1, &r);
        (c.packet()[0] == 0).then_some(c)
    }

    /// Of each answer: "ok", its error number, or how many rows.
    fn ask(&mut self, sql: &str) -> Vec<String> {
        self.send(0, &[&[3], sql.as_bytes()].concat());
        let mut out = Vec::new();
        loop {
            let p = self.packet();
            let more = match p[0] {
                0xff => {
                    out.push(u16::from_le_bytes([p[1], p[2]]).to_string());
                    false
                }
                0 => {
                    out.push("ok".into());
                    // In an OK packet, affected rows and last insert id
                    // are length-encoded integers before the status flags.
                    // For 12,000 rows byte 3 is part of the count (0x2e).
                    let mut status = 1;
                    for _ in 0..2 {
                        status += match p[status] {
                            0..=250 => 1,
                            252 => 3,
                            253 => 4,
                            254 => 9,
                            _ => panic!("invalid integer in OK packet"),
                        };
                    }
                    p[status] & 8 != 0
                }
                _ => {
                    // (Columns up to one EOF, rows up to the next.)
                    let is_end = |p: &[u8]| p[0] == 0xfe && p.len() < 9;
                    while !is_end(&self.packet()) {}
                    let mut rows = 0;
                    let last = loop {
                        let p = self.packet();
                        if is_end(&p) {
                            break p;
                        }
                        rows += 1;
                    };
                    out.push(format!("{rows} rows"));
                    last[3] & 8 != 0
                }
            };
            if !more {
                return out;
            }
        }
    }
}

fn start() -> (Node, u16, Client) {
    let p = common::ports(3);
    let dir = std::env::temp_dir().join(format!("nadb-one-statement-{}-{}", std::process::id(), p[2]));
    std::fs::create_dir(&dir).unwrap();
    let node = Command::new(env!("CARGO_BIN_EXE_nadb"))
        .args(["serve", "--new-cluster", "--id", "0", "--dir"])
        .arg(&dir)
        .args(["--mysql", &format!("127.0.0.1:{}", p[2])])
        .env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1]))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let node = Node(node, dir);
    let one = (0..100).find_map(|_| Client::login(p[2], 0).or_else(|| { std::thread::sleep(Duration::from_millis(200)); None })).expect("no login");
    (node, p[2], one)
}

/// What an injection puts behind a `;` must not run.
#[test]
fn a_second_statement_runs_only_for_a_client_that_asked_for_several() {
    let (_node, port, mut one) = start();
    assert_eq!(one.ask("CREATE DATABASE d"), ["ok"]);
    assert_eq!(one.ask("USE d"), ["ok"]);
    assert_eq!(one.ask("CREATE TABLE t (a INT PRIMARY KEY)"), ["ok"]);
    // None of it runs, not even the first.
    for sql in ["INSERT INTO t VALUES (1); DROP TABLE t", "INSERT INTO t VALUES (1); /*!50000 DROP TABLE t */", "INSERT INTO t VALUES (1); nonsense", "SELECT 1; SELECT 2"] {
        assert_eq!(one.ask(sql), ["1064"], "{sql}");
    }
    assert_eq!(one.ask("SELECT * FROM t"), ["0 rows"]);
    // (Nor what a comment with a version holds behind a `;`.)
    one.ask("SELECT 1 /*! ; DROP TABLE t */");
    assert_eq!(one.ask("SELECT * FROM t"), ["0 rows"]);
    // One statement with something behind it that is none.
    for sql in ["SELECT 1;", "SELECT 1; ;", "SELECT 1; -- x", "SELECT 1; # x", "SELECT 1; /* x; y */", "SELECT ';'", "/* a; b */ SELECT 1"] {
        assert_eq!(one.ask(sql), ["1 rows"], "{sql}");
    }
    assert_eq!(one.ask("CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END"), ["ok"]);
    // (It reads one answer at a time.)
    assert_eq!(one.ask("CALL p()"), ["1312"]);
    // The text of an answer has its length before it (Connector/J reads it so).
    assert_eq!(one.ask("INSERT INTO t VALUES (1)"), ["ok"]);
    one.send(0, b"\x03UPDATE t SET a = 2");
    assert_eq!(one.packet(), b"\0\x01\0\x02\0\0\0\x28Rows matched: 1  Changed: 1  Warnings: 0");
    // Asked for at login, and later (COM_SET_OPTION), and given back.
    let mut several = Client::login(port, SEVERAL).unwrap();
    assert_eq!(several.ask("SELECT 1; SELECT 2"), ["1 rows", "1 rows"]);
    assert_eq!(several.ask("CALL d.p(); SELECT 1"), ["1 rows", "1 rows", "ok", "1 rows"]);
    assert_eq!(several.ask("SELECT 1; -- x"), ["1 rows", "ok"]);
    one.send(0, &[0x1b, 0, 0]);
    assert_eq!(one.packet()[0], 0xfe);
    assert_eq!(one.ask("SELECT 1; SELECT 2"), ["1 rows", "1 rows"]);
    one.send(0, &[0x1b, 1, 0]);
    assert_eq!(one.packet()[0], 0xfe);
    assert_eq!(one.ask("SELECT 1; SELECT 2"), ["1064"]);
}

#[test]
fn for_update_does_not_lock_the_session_time_zone_exclusively() {
    let (_node, port, mut a) = start();
    let mut b = Client::login(port, 0).unwrap();
    assert_eq!(a.ask("USE mysql"), ["ok"]);
    for sql in nadb_sql::tz::TABLES {
        assert_eq!(a.ask(sql), ["ok"], "{sql}");
    }
    assert_eq!(a.ask("INSERT INTO time_zone VALUES (1, 'N')"), ["ok"]);
    assert_eq!(a.ask("INSERT INTO time_zone_name VALUES ('Etc/UTC', 1)"), ["ok"]);
    assert_eq!(a.ask("INSERT INTO time_zone_transition_type VALUES (1, 0, 0, 0, 'UTC')"), ["ok"]);
    for (c, db) in [(&mut a, "a"), (&mut b, "b")] {
        assert_eq!(c.ask(&format!("CREATE DATABASE {db}")), ["ok"]);
        assert_eq!(c.ask(&format!("USE {db}")), ["ok"]);
        assert_eq!(c.ask("CREATE TABLE t (id INT PRIMARY KEY)"), ["ok"]);
        assert_eq!(c.ask("SET time_zone='Etc/UTC'"), ["ok"]);
    }
    assert_eq!(b.ask("SET innodb_lock_wait_timeout=1"), ["ok"]);
    assert_eq!(a.ask("BEGIN"), ["ok"]);
    assert_eq!(a.ask("SELECT * FROM t FOR UPDATE"), ["0 rows"]);
    assert_eq!(b.ask("INSERT INTO t VALUES (1)"), ["ok"]);
    assert_eq!(b.ask("SELECT * FROM t FOR UPDATE NOWAIT"), ["1 rows"]);
    assert_eq!(b.ask("SELECT * FROM a.t FOR UPDATE NOWAIT"), ["3572"]);
    // The lookup still holds a shared lock against a change of the rules.
    assert_eq!(b.ask("SELECT * FROM mysql.time_zone_name FOR SHARE NOWAIT"), ["1 rows"]);
    assert_eq!(b.ask("SELECT * FROM mysql.time_zone_name FOR UPDATE NOWAIT"), ["3572"]);
    assert_eq!(a.ask("COMMIT"), ["ok"]);

    // The same row named explicitly still takes an exclusive lock.
    assert_eq!(a.ask("BEGIN"), ["ok"]);
    assert_eq!(a.ask("SELECT * FROM mysql.time_zone_name WHERE Name='Etc/UTC' FOR UPDATE"), ["1 rows"]);
    assert_eq!(b.ask("SELECT * FROM mysql.time_zone_name FOR SHARE NOWAIT"), ["3572"]);
    assert_eq!(a.ask("COMMIT"), ["ok"]);
}

#[test]
fn a_large_commit_and_delete_are_visible_together_on_another_connection() {
    let (_node, port, mut a) = start();
    let mut b = Client::login(port, 0).unwrap();
    assert_eq!(a.ask("CREATE DATABASE ft"), ["ok"]);
    assert_eq!(a.ask("CREATE TABLE ft.d (id INT PRIMARY KEY, c INT, b TEXT, KEY ix(c))"), ["ok"]);
    let rows = (1..=12_000).map(|i| format!("({i},1,'text')")).collect::<Vec<_>>().join(",");
    assert_eq!(a.ask("BEGIN"), ["ok"]);
    assert_eq!(a.ask(&format!("INSERT INTO ft.d VALUES {rows}")), ["ok"]);
    assert_eq!(b.ask("SELECT id FROM ft.d LIMIT 1"), ["0 rows"]);
    assert_eq!(a.ask("COMMIT"), ["ok"]);
    assert_eq!(b.ask("SELECT id FROM ft.d WHERE c=1"), ["12000 rows"]);
    assert_eq!(a.ask("BEGIN"), ["ok"]);
    assert_eq!(a.ask("DELETE FROM ft.d"), ["ok"]);
    assert_eq!(b.ask("SELECT id FROM ft.d WHERE c=1"), ["12000 rows"]);
    assert_eq!(a.ask("ROLLBACK"), ["ok"]);
    assert_eq!(b.ask("SELECT id FROM ft.d WHERE c=1"), ["12000 rows"]);
    assert_eq!(a.ask("BEGIN"), ["ok"]);
    assert_eq!(a.ask("DELETE FROM ft.d"), ["ok"]);
    assert_eq!(a.ask("COMMIT"), ["ok"]);
    assert_eq!(b.ask("SELECT id FROM ft.d WHERE c=1"), ["0 rows"]);
}
