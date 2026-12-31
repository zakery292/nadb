//! Several statements in one query only for a client that asked for them, as
//! MySQL: what an injection puts behind a `;` must not run.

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
                    p[3] & 8 != 0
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

#[test]
fn a_second_statement_runs_only_for_a_client_that_asked_for_several() {
    let dir = std::env::temp_dir().join(format!("nadb-one-statement-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let p = common::ports(3);
    let node = Command::new(env!("CARGO_BIN_EXE_nadb"))
        .args(["serve", "--new-cluster", "--id", "0", "--dir"])
        .arg(&dir)
        .args(["--mysql", &format!("127.0.0.1:{}", p[2])])
        .env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1]))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _node = Node(node, dir);
    let mut one = (0..100).find_map(|_| Client::login(p[2], 0).or_else(|| { std::thread::sleep(Duration::from_millis(200)); None })).expect("no login");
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
    assert_eq!(one.ask("CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END"), ["1235"]);
    // The text of an answer has its length before it (Connector/J reads it so).
    assert_eq!(one.ask("INSERT INTO t VALUES (1)"), ["ok"]);
    one.send(0, b"\x03UPDATE t SET a = 2");
    assert_eq!(one.packet(), b"\0\x01\0\x02\0\0\0\x28Rows matched: 1  Changed: 1  Warnings: 0");
    // Asked for at login, and later (COM_SET_OPTION), and given back.
    let mut several = Client::login(p[2], SEVERAL).unwrap();
    assert_eq!(several.ask("SELECT 1; SELECT 2"), ["1 rows", "1 rows"]);
    assert_eq!(several.ask("SELECT 1; -- x"), ["1 rows", "ok"]);
    one.send(0, &[0x1b, 0, 0]);
    assert_eq!(one.packet()[0], 0xfe);
    assert_eq!(one.ask("SELECT 1; SELECT 2"), ["1 rows", "1 rows"]);
    one.send(0, &[0x1b, 1, 0]);
    assert_eq!(one.packet()[0], 0xfe);
    assert_eq!(one.ask("SELECT 1; SELECT 2"), ["1064"]);
}
