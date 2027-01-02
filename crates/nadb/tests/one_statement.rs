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
        self.answers()
    }

    /// A statement with one `?`, which is the number 1, prepared and run.
    fn run_prepared(&mut self, sql: &str) -> Vec<String> {
        self.send(0, &[&[0x16], sql.as_bytes()].concat());
        let p = self.packet();
        assert_eq!((p[0], p[7]), (0, 1), "{sql}: {}", String::from_utf8_lossy(&p));
        while self.packet()[0] != 0xfe {}
        // (And its columns, if it has any.)
        while p[5] > 0 && self.packet()[0] != 0xfe {}
        self.send(0, &[&[0x17][..], &p[1..5], &[0, 1, 0, 0, 0, 0, 1, 8, 0], &1i64.to_le_bytes()].concat());
        self.answers()
    }

    fn answers(&mut self) -> Vec<String> {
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
                        // (Broken off.)
                        if p[0] == 0xff {
                            out.push(u16::from_le_bytes([p[1], p[2]]).to_string());
                            return out;
                        }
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
    start_with(&[])
}

fn start_with(more: &[&str]) -> (Node, u16, Client) {
    let p = common::ports(3);
    let dir = std::env::temp_dir().join(format!("nadb-one-statement-{}-{}", std::process::id(), p[2]));
    std::fs::create_dir(&dir).unwrap();
    let node = Command::new(env!("CARGO_BIN_EXE_nadb"))
        .args(["serve", "--new-cluster", "--id", "0", "--dir"])
        .arg(&dir)
        .args(["--mysql", &format!("127.0.0.1:{}", p[2])])
        .args(more)
        .env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1]))
        .env_remove("NADB_DIFFERENCES")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let node = Node(node, dir);
    let one = (0..100).find_map(|_| Client::login(p[2], 0).or_else(|| { std::thread::sleep(Duration::from_millis(200)); None })).expect("no login");
    (node, p[2], one)
}

/// `--differences` is what a session starts with, and has again after
/// COM_RESET_CONNECTION (compat/differences.js has the rest).
#[test]
fn a_session_begins_with_the_differences_of_its_node() {
    let (_node, port, mut one) = start_with(&["--differences", "locks=refuse, shows=warn"]);
    assert_eq!(one.ask("SHOW OPEN TABLES"), ["0 rows"]);
    assert_eq!(one.ask("SHOW WARNINGS"), ["1 rows"]);
    assert_eq!(one.ask("/*!40000 LOCK TABLES t WRITE */"), ["1235"]);
    assert_eq!(one.ask("SET nadb_differences = 'accept'"), ["ok"]);
    assert_eq!(one.ask("LOCK TABLES t WRITE"), ["ok"]);
    assert_eq!(Client::login(port, 0).unwrap().ask("LOCK TABLES t WRITE"), ["1235"]);
    one.send(0, &[0x1f]);
    assert_eq!(one.answers(), ["ok"]);
    assert_eq!(one.ask("LOCK TABLES t WRITE"), ["1235"]);
    assert_eq!(one.ask("UNLOCK TABLES"), ["ok"]);
}

/// A letter of several bytes where DO could stand: an error, and the
/// connection goes on.
#[test]
fn a_statement_may_begin_with_any_letter() {
    let (_node, _, mut c) = start();
    for sql in ["\u{feff}LOCK TABLES t WRITE", "\u{feff}", "\u{4e00} 1", "d\u{e9} 1"] {
        assert_eq!(c.ask(sql), ["1064"], "{sql:?}");
    }
    assert_eq!(c.ask("DO 1"), ["ok"]);
}

/// From the command line, the environment and the file.
#[test]
fn a_node_does_not_start_with_differences_that_cannot_be_read() {
    let dir = std::env::temp_dir().join(format!("nadb-differences-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let conf = dir.join("nadb.conf");
    std::fs::write(&conf, "differences = lock=refuse\n").unwrap();
    for (args, env, says) in [(vec!["--differences", "refused"], "", "'refused' is not known"), (vec![], "locks", "'locks' is not known"), (vec!["--config", conf.to_str().unwrap()], "", "'lock' is not a kind")] {
        let out = Command::new(env!("CARGO_BIN_EXE_nadb")).args(["serve", "--id", "0", "--dir"]).arg(dir.join("data")).args(args)
            .env("NADB_CLUSTER", "0=D@127.0.0.1:1:2").env("NADB_DIFFERENCES", env).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.code() == Some(1) && said.contains(says), "{said}");
        assert!(!dir.join("data").exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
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

/// 40,000 rows of 200 bytes, of which the one before the last cannot be read,
/// and a procedure for each thing that is asked below.
fn with_rows(one: &mut Client) {
    for sql in [
        "CREATE DATABASE d",
        "USE d",
        "CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(200))",
        "CREATE TABLE done (a INT PRIMARY KEY)",
        "INSERT INTO t WITH RECURSIVE n (i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 199) SELECT a.i * 200 + b.i, REPEAT('x', 200) FROM n a, n b",
        "CREATE PROCEDURE breaks() SELECT IF(id = 39998, 9223372036854775807 + id, 1), s FROM t",
        "CREATE PROCEDURE outside() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN END; CALL breaks(); INSERT INTO done VALUES (1); END",
        "CREATE PROCEDURE long_() BEGIN SELECT s, s, s, s, s, s, s, s, s, s FROM t; END",
        "CREATE PROCEDURE twice() BEGIN DECLARE CONTINUE HANDLER FOR 1062 BEGIN END; INSERT INTO done VALUES (7); INSERT INTO done VALUES (7); INSERT INTO done VALUES (8); END",
        "CREATE PROCEDURE one(IN a INT) SELECT a",
        "CREATE PROCEDURE gives(OUT a INT) SET a = 5",
    ] {
        assert_eq!(one.ask(sql), ["ok"], "{sql}");
    }
}

/// Rows went to the client and then the error: it is the last that it gets, in
/// however many procedures the handlers stand.
#[test]
fn no_handler_around_an_inner_call_hides_a_broken_answer() {
    let (_node, port, mut one) = start();
    with_rows(&mut one);
    let mut c = Client::login(port, SEVERAL).unwrap();
    assert_eq!(c.ask("USE d"), ["ok"]);
    assert_eq!(c.ask("CALL outside()"), ["1690"]);
    assert_eq!(c.ask("SELECT * FROM done"), ["0 rows"]);
    assert_eq!(c.ask("CALL twice()"), ["ok"]);
    assert_eq!(c.ask("SELECT * FROM done"), ["2 rows"]);
}

/// What one CALL leaves does not reach the next.
#[test]
fn a_call_that_was_stopped_leaves_nothing_to_the_next() {
    let (_node, port, mut one) = start();
    with_rows(&mut one);
    let mut c = Client::login(port, SEVERAL).unwrap();
    assert_eq!(c.ask("USE d"), ["ok"]);
    c.send(0, b"\x03SELECT CONNECTION_ID()");
    c.packet();
    c.packet();
    c.packet();
    let row = c.packet();
    c.packet();
    let id = String::from_utf8(row[1..].to_vec()).unwrap();
    // (More than fits between the two: it runs until somebody reads all or stops it.)
    c.send(0, b"\x03CALL long_()");
    let first = c.packet();
    assert_eq!(first, [10]);
    assert_eq!(one.ask(&format!("KILL QUERY {id}")), ["ok"]);
    let end = loop {
        let p = c.packet();
        if p[0] == 0xff {
            break u16::from_le_bytes([p[1], p[2]]);
        }
    };
    assert_eq!(end, 1317);
    assert_eq!(c.ask("CALL twice()"), ["ok"]);
    assert_eq!(c.ask("SELECT * FROM done"), ["2 rows"]);
}

/// A prepared CALL that is refused before it begins: the OK of the next
/// statement does not say that another answer follows, which nobody sends.
#[test]
fn a_prepared_call_that_did_not_begin_leaves_nothing() {
    let (_node, port, mut one) = start();
    with_rows(&mut one);
    let mut c = Client::login(port, SEVERAL | 0x0004_0000).unwrap();
    assert_eq!(c.ask("USE d"), ["ok"]);
    assert_eq!(c.run_prepared("CALL one(?)"), ["1 rows", "ok"]);
    // (No account exists, so a token is refused.)
    assert_eq!(c.run_prepared("CALL /*+ NADB_TOKEN('a.b.c') */ one(?)"), ["1227"]);
    assert_eq!(c.ask("SET @a = 1"), ["ok"]);
    assert_eq!(c.ask("SELECT 1"), ["1 rows"]);
    // (The parameter that comes back is a row, and only that says so.)
    assert_eq!(c.run_prepared("CALL gives(?)"), ["1 rows", "ok"]);
    assert_eq!(c.ask("SET @a = 1"), ["ok"]);
}

/// What the port asks to run a CALL gives the whole text: no client gets it,
/// however it writes that.
#[test]
fn the_text_of_a_procedure_is_not_for_who_may_only_run_it() {
    let (_node, port, mut one) = start();
    with_rows(&mut one);
    let mut c = Client::login(port, SEVERAL).unwrap();
    assert_eq!(c.ask("USE d"), ["ok"]);
    let far = format!("SHOW PROCEDURE{}CODE one", " ".repeat(1100));
    for sql in ["SHOW PROCEDURE CODE one", "/* x */ SHOW PROCEDURE CODE one", "/*! SHOW */ PROCEDURE CODE one", "-- x\nSHOW PROCEDURE CODE d.one", &far] {
        assert_eq!(c.ask(sql), ["1289"], "{sql}");
        assert_eq!(c.ask(&format!("PREPARE s FROM '{sql}'")), ["ok"]);
        assert_eq!(c.ask("EXECUTE s"), ["1289"], "{sql}");
    }
    assert_eq!(c.ask("CREATE PROCEDURE shows() SHOW PROCEDURE CODE one"), ["ok"]);
    assert_eq!(c.ask("CALL shows()"), ["1289"]);
    assert_eq!(c.ask("CALL one(1)"), ["1 rows", "ok"]);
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

/// What a SERIALIZABLE transaction read is looked at again at COMMIT only if it
/// was written since: the server must say from when. (What a statement that
/// writes has read is locked, and nobody else can write it.)
#[test]
fn commit_sees_a_row_written_since_it_was_read() {
    let (_node, port, mut a) = start();
    let mut b = Client::login(port, 0).unwrap();
    assert_eq!(a.ask("CREATE DATABASE cs"), ["ok"]);
    assert_eq!(a.ask("CREATE TABLE cs.s (id INT PRIMARY KEY, v INT)"), ["ok"]);
    assert_eq!(a.ask("CREATE TABLE cs.t (id INT PRIMARY KEY, v INT)"), ["ok"]);
    assert_eq!(a.ask("INSERT INTO cs.s VALUES (1,1),(2,2),(5,5)"), ["ok"]);
    assert_eq!(a.ask("INSERT INTO cs.t VALUES (1,0)"), ["ok"]);
    assert_eq!(a.ask("SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE"), ["ok"]);
    for (read, written, end) in [
        ("SELECT v FROM cs.s WHERE id = 1", "UPDATE cs.s SET v = v + 1 WHERE id = 1", "1213"),
        ("SELECT v FROM cs.s WHERE id = 1", "UPDATE cs.s SET v = v + 1 WHERE id = 2", "ok"),
        // (A range, and a row that was not there.)
        ("SELECT COUNT(*) FROM cs.s WHERE id < 4", "INSERT INTO cs.s VALUES (3,3)", "1213"),
        ("SELECT COUNT(*) FROM cs.s WHERE id < 4", "INSERT INTO cs.s VALUES (9,9)", "ok"),
    ] {
        assert_eq!(a.ask("BEGIN"), ["ok"]);
        assert_eq!(a.ask(read), ["1 rows"]);
        // (Before the next statement, which notes a later version.)
        assert_eq!(b.ask(written), ["ok"]);
        assert_eq!(a.ask("UPDATE cs.t SET v = v + 1 WHERE id = 1"), ["ok"]);
        assert_eq!(a.ask("COMMIT"), [end], "{read}; {written}");
    }
}

/// The answer to a prepare names the columns that an execute sends: a program
/// of the C library told 0 fetches no row, and its next command was out of step.
#[test]
fn a_prepare_says_what_columns_come() {
    let (_node, _, mut c) = start();
    for q in ["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT PRIMARY KEY, c VARCHAR(9))", "INSERT INTO t VALUES (1, 'a')"] {
        assert_eq!(c.ask(q), ["ok"], "{q}");
    }
    let mut columns = |q: &str| {
        c.send(0, &[&[0x16], q.as_bytes()].concat());
        let p = c.packet();
        if p[0] == 0xff {
            return Err(u16::from_le_bytes([p[1], p[2]]));
        }
        while p[7] > 0 && c.packet()[0] != 0xfe {}
        let mut n = 0;
        while p[5] > 0 && c.packet()[0] != 0xfe {
            n += 1;
        }
        assert_eq!(n, p[5], "{q}: as many definitions as it says");
        Ok(n)
    };
    for (q, n) in [("SELECT c FROM t WHERE id = ?", 1), ("SELECT * FROM t", 2), ("SELECT id, c, ? FROM t UNION SELECT 1, 2, 3", 3), ("WITH q AS (SELECT * FROM t) SELECT * FROM q", 2), ("VALUES ROW(1, 2)", 2), ("SHOW COLUMNS FROM t", 6), ("SELECT id INTO @a FROM t", 0), ("UPDATE t SET c = ?", 0), ("EXPLAIN SELECT 1", 0), ("SHOW CREATE TABLE t", 0)] {
        assert_eq!(columns(q), Ok(n), "{q}");
    }
    assert_eq!(columns("SELECT nope FROM t"), Err(1054));
    // (A table of which the connection knows only that it made it.)
    assert_eq!(c.ask("CREATE TEMPORARY TABLE own AS SELECT id, c, 1 x FROM t"), ["ok"]);
    c.send(0, b"\x16SELECT * FROM own");
    assert_eq!(c.packet()[5], 3);
}

/// A client that asks for CLIENT_DEPRECATE_EOF gets no packet between columns
/// and rows, and an OK packet with 0xfe after them: Connector/J 9 saw no row of
/// a prepared SELECT without it. One that does not ask gets the old form.
#[test]
fn an_end_of_rows_has_the_form_the_client_asked_for() {
    let (_node, port, mut old) = start();
    for q in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, c VARCHAR(9))", "INSERT INTO d.t VALUES (1, 'a'), (2, NULL)"] {
        assert_eq!(old.ask(q), ["ok"], "{q}");
    }
    let mut new = Client::login(port, 0x0101_0000).unwrap();
    // Of an answer: how long each packet is, 0xfe alone where it ends something.
    let packets = |c: &mut Client, n: usize| (0..n).map(|_| c.packet()).map(|p| if p[0] == 0xfe { p } else { vec![p[0]] }).collect::<Vec<_>>();
    // (From a table, from none, and what a node puts together as text.)
    for (q, rows) in [("SELECT id, c FROM d.t", 2), ("SELECT 1, 2", 1), ("SELECT id, c FROM d.t WHERE id = 9", 0), ("SHOW WARNINGS LIMIT 0", 0)] {
        let columns = if q.starts_with("SHOW") { 3 } else { 2 };
        old.send(0, &[&[3], q.as_bytes()].concat());
        let p = packets(&mut old, 1 + columns + 1 + rows + 1);
        assert_eq!((&p[1 + columns], p.last().unwrap()), (&vec![0xfe, 0, 0, 2, 0], &vec![0xfe, 0, 0, 2, 0]), "{q}");
        new.send(0, &[&[3], q.as_bytes()].concat());
        let p = packets(&mut new, 1 + columns + rows + 1);
        assert_eq!(p.iter().filter(|p| p[0] == 0xfe).collect::<Vec<_>>(), [&vec![0xfe, 0, 0, 2, 0, 0, 0]], "{q}");
        assert_eq!(p.last().unwrap().len(), 7, "{q}");
    }
    // Several answers, the first of which says that more come.
    new.send(0, b"\x03SELECT 1; SELECT 2");
    let p = packets(&mut new, 8);
    assert_eq!((&p[3], &p[7]), (&vec![0xfe, 0, 0, 10, 0, 0, 0], &vec![0xfe, 0, 0, 2, 0, 0, 0]));
    // The prepare: one parameter, two columns, nothing behind them; its rows.
    new.send(0, b"\x16SELECT id, c FROM d.t WHERE id > ?");
    let p = new.packet();
    assert_eq!((p[0], p[5], p[7]), (0, 2, 1));
    assert_eq!(packets(&mut new, 3), [[3], [3], [3]]);
    let run = |cursor: u8| [&[0x17][..], &p[1..5], &[cursor, 1, 0, 0, 0, 0, 1, 8, 0], &0i64.to_le_bytes()].concat();
    new.send(0, &run(0));
    assert_eq!(packets(&mut new, 6), [vec![2], vec![3], vec![3], vec![0], vec![0], vec![0xfe, 0, 0, 2, 0, 0, 0]]);
    // With a cursor the columns alone, and the status says so (0x40); then as
    // many rows as it asks for, and 0x80 once there are no more.
    let fetch = |n: u32| [&[0x1c][..], &p[1..5], &n.to_le_bytes()].concat();
    new.send(0, &run(1));
    assert_eq!(packets(&mut new, 4), [vec![2], vec![3], vec![3], vec![0xfe, 0, 0, 0x42, 0, 0, 0]]);
    new.send(0, &fetch(1));
    assert_eq!(packets(&mut new, 2), [vec![0], vec![0xfe, 0, 0, 0x42, 0, 0, 0]]);
    assert_eq!(new.ask("UPDATE d.t SET c = 'z' WHERE id = 2"), ["ok"]);
    new.send(0, &fetch(5));
    assert_eq!(packets(&mut new, 2), [vec![0], vec![0xfe, 0, 0, 0x82, 0, 0, 0]]);
    new.send(0, &fetch(1));
    assert_eq!(new.packet()[..3], [0xff, 0x8d, 0x05]);
    // A write, which is an OK as ever, and COM_SET_OPTION. (The refused fetch
    // left an error to SHOW WARNINGS, which the write clears.)
    assert_eq!(new.ask("UPDATE d.t SET c = 'b' WHERE id = 2"), ["ok"]);
    new.send(0, &[0x1b, 1, 0]);
    assert_eq!(new.packet(), [0xfe, 0, 0, 2, 0, 0, 0]);
    new.send(0, &[0x0e]);
    assert_eq!(new.packet()[0], 0);
}

/// How often the node's threads of that name went to sleep so far.
#[cfg(target_os = "linux")]
fn sleeps(node: &Node, name: &str) -> u64 {
    let tasks = std::fs::read_dir(format!("/proc/{}/task", node.0.id())).unwrap();
    tasks
        .filter_map(|t| {
            let at = t.ok()?.path();
            (std::fs::read_to_string(at.join("comm")).ok()?.trim() == name).then_some(())?;
            std::fs::read_to_string(at.join("status")).ok()?.lines().find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))?.trim().parse::<u64>().ok()
        })
        .sum()
}

/// A short SELECT went from its connection to the loop, to a query thread and
/// back: each of them waits for a CPU when other programs use them.
#[cfg(target_os = "linux")]
#[test]
fn a_short_read_wakes_no_other_thread() {
    let (node, _, mut c) = start();
    for q in ["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT PRIMARY KEY, n INT, e ENUM('a','b'))", "INSERT INTO t VALUES (1,1,'a'),(2,2,'b'),(3,3,'a')", "CREATE TABLE u (id INT PRIMARY KEY, t INT)", "INSERT INTO u VALUES (1,1),(2,1)"] {
        assert_eq!(c.ask(q), ["ok"], "{q}");
    }
    for (q, rows) in [("SELECT e FROM t WHERE id = 1", "1 rows"), ("SELECT * FROM t WHERE id IN (1, 3)", "2 rows"), ("SELECT id FROM t WHERE id BETWEEN 1 AND 3", "3 rows"), ("SELECT u.id FROM t JOIN u ON u.t = t.id WHERE t.n = 1 ORDER BY u.id DESC", "2 rows"), ("SELECT COUNT(*), MAX(n) FROM t GROUP BY e", "2 rows")] {
        let before = sleeps(&node, "query");
        for _ in 0..300 {
            assert_eq!(c.ask(q), [rows], "{q}");
        }
        let n = sleeps(&node, "query") - before;
        assert!(n < 100, "{n} sleeps of query threads for 300 of {q}");
    }
    // A long one now and then takes its own way and leaves the others theirs.
    assert_eq!(c.ask("CREATE TABLE l (id INT PRIMARY KEY, n INT)"), ["ok"]);
    let rows: Vec<_> = (0..20_000).map(|i| format!("({i}, 1)")).collect();
    assert_eq!(c.ask(&format!("INSERT INTO l VALUES {}", rows.join(","))), ["ok"]);
    let before = sleeps(&node, "query");
    for i in 0..300 {
        if i % 10 == 0 {
            assert_eq!(c.ask(&format!("SELECT SUM(n) FROM l WHERE n + 0 < {}", i + 2)), ["1 rows"]);
        }
        assert_eq!(c.ask("SELECT n FROM t WHERE id = 2"), ["1 rows"]);
    }
    let n = sleeps(&node, "query") - before;
    assert!(n < 200, "{n} sleeps of query threads for 30 long reads and 300 short ones");
    // Nor does one of some thousand rows, once it is known that it needs more
    // than a short try.
    let before = sleeps(&node, "query");
    for i in 0..300 {
        assert_eq!(c.ask(&format!("SELECT SUM(n) FROM l WHERE id BETWEEN {i} AND {}", i + 5000)), ["1 rows"]);
    }
    let n = sleeps(&node, "query") - before;
    assert!(n < 100, "{n} sleeps of query threads for 300 reads of 5,000 rows");
    let before = sleeps(&node, "query");
    for _ in 0..300 {
        assert_eq!(c.run_prepared("SELECT n FROM t WHERE id = ?"), ["1 rows"]);
    }
    assert!(sleeps(&node, "query") - before < 100);
}

/// What an answer told of is there for the next read of any connection.
#[test]
fn a_read_on_its_own_thread_sees_what_was_confirmed() {
    let (_node, port, mut a) = start();
    for q in ["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT PRIMARY KEY, n INT)", "INSERT INTO t VALUES (1,0)"] {
        assert_eq!(a.ask(q), ["ok"], "{q}");
    }
    let mut b = Client::login(port, 0).unwrap();
    assert_eq!(b.ask("USE d"), ["ok"]);
    for i in 1..=400 {
        // (Something on the shelf first, which the write makes old.)
        assert_eq!(b.ask(&format!("SELECT id FROM t WHERE n = {}", i - 1)), ["1 rows"]);
        assert_eq!(a.ask(&format!("UPDATE t SET n = {i} WHERE id = 1")), ["ok"]);
        assert_eq!(b.ask(&format!("SELECT id FROM t WHERE n = {i}")), ["1 rows"], "after write {i}");
        assert_eq!(a.ask(&format!("SELECT id FROM t WHERE n = {i}")), ["1 rows"]);
    }
    // The tables, as they are now.
    for i in 0..20 {
        assert_eq!(b.ask("SELECT id FROM t"), ["1 rows"]);
        assert_eq!(a.ask(&format!("ALTER TABLE t ADD COLUMN c{i} INT")), ["ok"]);
        assert_eq!(b.ask(&format!("SELECT c{i} FROM t")), ["1 rows"]);
    }
    assert_eq!(a.ask("DROP TABLE t"), ["ok"]);
    assert_eq!(b.ask("SELECT id FROM t"), ["1146"]);
    // What does not fit in a try has the usual answer.
    assert_eq!(a.ask("CREATE TABLE big (id INT PRIMARY KEY, v TEXT)"), ["ok"]);
    let rows: Vec<_> = (0..3000).map(|i| format!("({i}, REPEAT('x', {}))", if i < 9 { 20_000 } else { 9 })).collect();
    assert_eq!(a.ask(&format!("INSERT INTO big VALUES {}", rows.join(","))), ["ok"]);
    for (q, n) in [("SELECT * FROM big", "3000 rows"), ("SELECT v FROM big WHERE id < 9", "9 rows"), ("SELECT v FROM big WHERE id = 1", "1 rows"), ("SELECT id FROM big WHERE v = 'y'", "0 rows"), ("SELECT nothing FROM big", "1054")] {
        for _ in 0..3 {
            assert_eq!(a.ask(q), [n], "{q}");
        }
    }
}

/// A statement whose like runs on its connection's thread ends at its time,
/// and by KILL, as before.
#[test]
fn a_longer_try_ends_by_its_limit_and_by_kill() {
    let (_node, port, mut a) = start();
    for q in ["CREATE DATABASE d", "USE d", "CREATE TABLE l (id INT PRIMARY KEY, n INT)"] {
        assert_eq!(a.ask(q), ["ok"], "{q}");
    }
    let rows: Vec<_> = (0..20_000).map(|i| format!("({i}, 1)")).collect();
    assert_eq!(a.ask(&format!("INSERT INTO l VALUES {}", rows.join(","))), ["ok"]);
    let q = |n: u32| format!("SELECT SUM(a.n * b.id) FROM l a JOIN l b ON b.id > a.id - {n} WHERE a.id < {n} AND b.id < {n}");
    for _ in 0..5 {
        assert_eq!(a.ask(&q(50)), ["1 rows"]);
    }
    assert_eq!(a.ask("SET max_execution_time = 100"), ["ok"]);
    assert_eq!(a.ask(&q(20_000)), ["3024"]);
    assert_eq!(a.ask("SET max_execution_time = 0"), ["ok"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(a.ask(&q(50)), ["1 rows"]);
    // (The first id of this node: a's login may not have been its first try.)
    let mut b = Client::login(port, 0).unwrap();
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        for id in 1..100 {
            b.ask(&format!("KILL QUERY {id}"));
        }
        b
    });
    assert_eq!(a.ask(&q(20_000)), ["1317"]);
    let _b = killer.join().unwrap();
    assert_eq!(a.ask(&q(50)), ["1 rows"]);
}
