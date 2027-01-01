//! `nadb check`: can this database move? (M6.1)
//!
//! Reads SQL files (a mysqldump, migrations) and, if given, a query log;
//! starts a nadb of its own in a temporary folder, on this machine only;
//! runs every statement there over the MySQL protocol; and says of each what
//! became of it. Nothing leaves the machine, and the folder is removed.
//!
//! What it says is one of: it runs; it runs, but not all of it does what it
//! does in MySQL; it must change (with the reason, and what to do instead);
//! it needs something that must change; or it is not known. "Not known" is
//! never counted as good, and there is no percentage: one trigger that keeps
//! the stock right outweighs ten thousand INSERTs.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nadb_sql::lexer::{tokenize, Tok, Token};

use crate::check_beside::{self as beside, Conn, Place, Reply};
use crate::tls::Stream;
/// SQL in an application's source (`--source`).
#[path = "check_source.rs"]
mod source;

/// One statement of a file.
#[derive(Clone, Debug, PartialEq)]
struct Piece {
    line: usize,
    text: Vec<u8>,
    /// It has a `?` where a value goes.
    marks: bool,
}

/// Splits a file into statements as the mysql client does: by `;` or what
/// DELIMITER says, not within texts, names and comments.
struct Splitter<R: BufRead> {
    from: R,
    line: usize,
    delimiter: Vec<u8>,
    /// What is left of the line read last.
    rest: Vec<u8>,
}

impl<R: BufRead> Splitter<R> {
    fn new(from: R) -> Self {
        Splitter { from, line: 0, delimiter: b";".to_vec(), rest: Vec::new() }
    }

    fn next(&mut self) -> std::io::Result<Option<Piece>> {
        #[derive(Clone, Copy, PartialEq)]
        enum In {
            Sql,
            Text(u8),
            Comment(nadb_sql::lexer::Skipped),
        }
        let mut out = Piece { line: 0, text: Vec::new(), marks: false };
        let mut at = In::Sql;
        loop {
            if self.rest.is_empty() {
                if self.from.read_until(b'\n', &mut self.rest)? == 0 {
                    let end = out.text.iter().rposition(|c| !c.is_ascii_whitespace()).map_or(0, |i| i + 1);
                    out.text.truncate(end);
                    return Ok((end > 0).then_some(out));
                }
                self.line += 1;
            }
            let l = std::mem::take(&mut self.rest);
            let mut i = 0;
            if out.text.is_empty() && at == In::Sql {
                let t = l.trim_ascii();
                if t.len() > 9 && t[..9].eq_ignore_ascii_case(b"DELIMITER") && t[9].is_ascii_whitespace() {
                    self.delimiter = t[9..].trim_ascii().to_vec();
                    continue;
                }
            }
            while i < l.len() {
                let c = l[i];
                let two = l.get(i..i + 2).unwrap_or(&[]);
                match at {
                    In::Text(q) => {
                        out.text.push(c);
                        if c == b'\\' && q != b'`' && i + 1 < l.len() {
                            i += 1;
                            out.text.push(l[i]);
                        } else if c == q {
                            at = In::Sql; // (A doubled quote opens it again.)
                        }
                    }
                    In::Comment(ref mut within) => {
                        if within.ends(c) {
                            at = In::Sql;
                        }
                    }
                    In::Sql => {
                        if l[i..].starts_with(&self.delimiter) {
                            let end = i + self.delimiter.len();
                            if out.text.iter().any(|c| !c.is_ascii_whitespace()) {
                                self.rest = l[end..].to_vec();
                                return Ok(Some(out));
                            }
                            out.text.clear();
                            i = end;
                            continue;
                        }
                        if c == b'#' || two == b"--" && l.get(i + 2).is_none_or(|c| c.is_ascii_whitespace()) {
                            if !out.text.is_empty() {
                                out.text.push(b'\n');
                            }
                            break;
                        }
                        if two == b"/*" && l.get(i + 2) != Some(&b'+') && nadb_sql::lexer::executable(&l[i..]).is_none() {
                            let (within, n) = nadb_sql::lexer::Skipped::open(&l[i..]);
                            at = In::Comment(within);
                            i += n;
                            if !out.text.is_empty() {
                                out.text.push(b' ');
                            }
                            continue;
                        }
                        if out.text.is_empty() {
                            if c.is_ascii_whitespace() {
                                i += 1;
                                continue;
                            }
                            out.line = self.line;
                        }
                        if matches!(c, b'\'' | b'"' | b'`') {
                            at = In::Text(c);
                        }
                        out.marks |= c == b'?';
                        out.text.push(c);
                    }
                }
                i += 1;
            }
        }
    }
}

/// A statement of a query log: whose, and its text.
#[derive(Debug, PartialEq)]
enum Logged {
    Query(u64, Piece),
    /// Prepared: its values come with an Execute, if there is one.
    Prepared(u64, Piece),
    Uses(u64, String),
}

/// The head of an entry of MySQL's general log: time, connection, command.
fn general_head(l: &str) -> Option<(u64, &str, &str)> {
    let mut parts = l.splitn(3, '\t');
    let (time, mid, rest) = (parts.next()?, parts.next()?, parts.next().unwrap_or(""));
    if !(time.is_empty() || time.len() >= 19 && time.as_bytes()[..4].iter().all(u8::is_ascii_digit) && time.contains(':')) {
        return None;
    }
    let (id, command) = mid.trim().split_once(' ')?;
    const COMMANDS: [&str; 13] = ["Query", "Execute", "Connect", "Quit", "Prepare", "Init DB", "Close stmt", "Reset stmt", "Field List", "Statistics", "Ping", "Change user", "Reset Connection"];
    COMMANDS.contains(&command).then_some((id.parse().ok()?, command, rest))
}

/// The queries of a file: MySQL's general log or slow log, or plain SQL.
fn read_log(from: impl BufRead) -> std::io::Result<Vec<Logged>> {
    let mut from = from;
    let mut all = Vec::new();
    from.read_to_end(&mut all)?;
    let text = String::from_utf8_lossy(&all);
    if !text.lines().take(50).any(|l| general_head(l).is_some()) {
        // (The slow log is SQL with comments, and a few lines of its own.)
        const OWN: [&str; 3] = ["Tcp port:", "Time                 Id Command", "Time                 Id Command    Argument"];
        let sql: String = text.split_inclusive('\n').map(|l| if OWN.iter().any(|o| l.starts_with(o)) || l.contains(", Version: ") && l.trim_end().ends_with("started with:") { "\n" } else { l }).collect();
        let mut s = Splitter::new(sql.as_bytes());
        let mut out = Vec::new();
        while let Some(p) = s.next()? {
            let own = p.text.len() > 14 && p.text[..14].eq_ignore_ascii_case(b"SET timestamp=");
            if !own {
                out.push(Logged::Query(0, p));
            }
        }
        return Ok(out);
    }
    let mut out: Vec<Logged> = Vec::new();
    let mut open = false; // the last entry goes on over the next lines
    for (n, l) in text.lines().enumerate() {
        match general_head(l) {
            Some((id, "Query" | "Execute", sql)) => {
                out.push(Logged::Query(id, Piece { line: n + 1, text: sql.as_bytes().to_vec(), marks: false }));
                open = true;
            }
            Some((id, "Prepare", sql)) => {
                out.push(Logged::Prepared(id, Piece { line: n + 1, text: sql.as_bytes().to_vec(), marks: true }));
                open = true;
            }
            Some((id, what @ ("Init DB" | "Connect"), rest)) => {
                open = false;
                let db = if what == "Connect" { rest.split_once(" on ").map_or("", |(_, r)| r.split_once(" using ").map_or("", |(d, _)| d)) } else { rest };
                if !db.trim().is_empty() {
                    out.push(Logged::Uses(id, db.trim().to_string()));
                }
            }
            Some(_) => open = false,
            None => {
                if let (true, Some(Logged::Query(_, p) | Logged::Prepared(_, p))) = (open, out.last_mut()) {
                    p.text.push(b'\n');
                    p.text.extend_from_slice(l.as_bytes());
                }
            }
        }
    }
    Ok(out)
}

/// What nadb answered.
#[derive(Clone, Debug)]
enum Answer {
    Fine,
    Error(u16, String),
    /// No answer: too long, or the connection went.
    Lost(String),
}

/// Just enough of the MySQL protocol to run statements on our own node.
struct Client {
    io: Stream,
    /// The database of names without one.
    db: String,
    /// The same connection on the MySQL beside it, and what nadb said last.
    twin: Option<Box<Conn>>,
    /// Tables whose AUTO_INCREMENT the two may not agree on any more.
    uneven: Vec<String>,
    said: Reply,
    in_tx: bool,
    /// The rows the last statement wrote.
    rows: u64,
}

/// Send `p` as MySQL's packets.
pub(crate) fn packets(io: &mut (impl Write + ?Sized), mut seq: u8, p: &[u8]) -> std::io::Result<()> {
    let mut parts = p.chunks(0xFF_FFFF).collect::<Vec<_>>();
    if p.len() % 0xFF_FFFF == 0 {
        parts.push(&[]);
    }
    for part in parts {
        let n = part.len() as u32;
        io.write_all(&[n as u8, (n >> 8) as u8, (n >> 16) as u8, seq])?;
        io.write_all(part)?;
        seq = seq.wrapping_add(1);
    }
    Ok(())
}

/// The next packet and its number (reads give up now and then, to look
/// whether the check was stopped).
pub(crate) fn packet(io: &mut (impl Read + ?Sized), until: Instant) -> std::io::Result<(u8, Vec<u8>)> {
    let mut fill = |b: &mut [u8]| {
        let mut n = 0;
        while n < b.len() {
            if STOP.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("stopped"));
            }
            match io.read(&mut b[n..]) {
                Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                Ok(k) => n += k,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {
                    if Instant::now() > until {
                        return Err(std::io::ErrorKind::TimedOut.into());
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    };
    let mut out = Vec::new();
    loop {
        let mut head = [0; 4];
        fill(&mut head)?;
        let n = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
        let from = out.len();
        out.resize(from + n, 0);
        fill(&mut out[from..])?;
        if n < 0xFF_FFFF {
            return Ok((head[3], out));
        }
    }
}

/// The person pressed Ctrl-C: stop, and clean up.
static STOP: AtomicBool = AtomicBool::new(false);

impl Client {
    /// As root, with `password` (None: there are no accounts yet).
    fn connect(port: u16, password: Option<&str>) -> std::io::Result<Client> {
        Client::connect_as("root", port, password)
    }

    fn connect_as(user: &str, port: u16, password: Option<&str>) -> std::io::Result<Client> {
        let sock = Arc::new(TcpStream::connect(("127.0.0.1", port))?);
        sock.set_nodelay(true)?;
        sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        let mut c = Client { io: Stream::Plain(sock.clone()), db: String::new(), twin: None, uneven: Vec::new(), said: Reply::default(), in_tx: false, rows: 0 };
        // Its greeting: version and a 0, id (4), salt (8), 19 bytes, salt (12).
        let hello = c.read(Duration::from_secs(10))?;
        let salt = hello.iter().position(|b| *b == 0).and_then(|i| Some([hello.get(i + 5..i + 13)?, hello.get(i + 32..i + 44)?].concat()));
        let salt = salt.ok_or_else(|| std::io::Error::other("not a nadb"))?;
        let offers = hello.iter().position(|b| *b == 0).and_then(|i| hello.get(i + 14..i + 16)).map_or(0, |c| u16::from_le_bytes([c[0], c[1]]));
        // Protocol 4.1, plain passwords' sequel, long passwords, transactions;
        // and TLS if there is any: the node may take nothing else.
        let tls = offers & 0x800 != 0;
        let flags: u32 = 0x1 | 0x200 | 0x2000 | 0x8000 | if tls { 0x800 } else { 0 };
        let mut p = flags.to_le_bytes().to_vec();
        p.extend_from_slice(&(64u32 << 20).to_le_bytes());
        p.push(255);
        p.extend_from_slice(&[0; 23]);
        if tls {
            c.write(1, &p)?;
            c.io = crate::tls::call(sock.clone(), &format!("127.0.0.1:{}", port), Instant::now() + Duration::from_secs(10))?;
            sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        }
        p.extend_from_slice(user.as_bytes());
        p.push(0);
        let answer = password.map_or(Vec::new(), |w| crate::auth::scramble_response(&salt, w));
        p.push(answer.len() as u8);
        p.extend_from_slice(&answer);
        c.write(if tls { 2 } else { 1 }, &p)?;
        match c.read(Duration::from_secs(10))?.first() {
            Some(0) => Ok(c),
            _ => Err(std::io::Error::other("the node did not let us in")),
        }
    }

    fn write(&mut self, seq: u8, p: &[u8]) -> std::io::Result<()> {
        packets(&mut self.io, seq, p)
    }

    fn read(&mut self, wait: Duration) -> std::io::Result<Vec<u8>> {
        packet(&mut self.io, Instant::now() + wait).map(|p| p.1)
    }

    fn ask(&mut self, command: u8, sql: &[u8], wait: Duration) -> std::io::Result<Answer> {
        let mut p = vec![command];
        p.extend_from_slice(sql);
        self.write(0, &p)?;
        if self.twin.is_some() && command == 3 {
            let until = Instant::now() + wait;
            let io = &mut self.io;
            self.said = beside::answer(&mut || packet(io, until).map(|p| p.1), &mut self.in_tx)?;
            self.rows = self.said.changed;
            return Ok(match &self.said.error {
                Some((code, e)) => Answer::Error(*code, e.clone()),
                None => Answer::Fine,
            });
        }
        let first = self.read(wait)?;
        let error = |p: &[u8]| Answer::Error(u16::from_le_bytes([p[1], p[2]]), String::from_utf8_lossy(p.get(9..).unwrap_or(&[])).into_owned());
        let is_eof = |p: &[u8]| p.first() == Some(&0xFE) && p.len() < 9;
        match first.first() {
            Some(0xFF) => Ok(error(&first)),
            Some(0) if command == 0x16 => {
                // Prepared: its parameters and columns are told next.
                let id = &first[1..5];
                for n in [u16::from_le_bytes([first[7], first[8]]), u16::from_le_bytes([first[5], first[6]])] {
                    if n > 0 {
                        while !is_eof(&self.read(wait)?) {}
                    }
                }
                self.write(0, &[&[0x19], id].concat())?;
                Ok(Answer::Fine)
            }
            Some(0) => {
                self.rows = lenenc(&first[1..]);
                Ok(Answer::Fine)
            }
            _ => {
                while !is_eof(&self.read(wait)?) {} // the columns
                loop {
                    let row = self.read(wait)?;
                    if row.first() == Some(&0xFF) {
                        return Ok(error(&row));
                    }
                    if is_eof(&row) {
                        return Ok(Answer::Fine);
                    }
                }
            }
        }
    }
}

/// A number of the protocol, at the start of `b`.
fn lenenc(b: &[u8]) -> u64 {
    let n = match b.first() {
        Some(0xFC) => 2,
        Some(0xFD) => 3,
        Some(0xFE) => 8,
        Some(n) => return *n as u64,
        None => 0,
    };
    b.iter().skip(1).take(n).rev().fold(0, |v, b| v << 8 | *b as u64)
}

/// A nadb of our own, for as long as this lives. Others on this machine can
/// reach its ports too, so it has a key and an account that only we know.
struct Scratch {
    child: std::process::Child,
    dir: PathBuf,
    port: u16,
    password: String,
}

impl Scratch {
    fn start() -> Result<Scratch, String> {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(format!("nadb-check-{}-{:x}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
        let free: Vec<TcpListener> = (0..3).filter_map(|_| TcpListener::bind("127.0.0.1:0").ok()).collect();
        let ports: Vec<u16> = free.iter().filter_map(|l| l.local_addr().ok()).map(|a| a.port()).collect();
        drop(free);
        let [peer, client, port] = ports[..] else { return Err("no free port on 127.0.0.1".into()) };
        let key = dir.join("key");
        crate::link::new_key(&key.to_string_lossy()).map_err(|e| format!("{}: {}", key.display(), e))?;
        let password = crate::link::random::<16>().map(|b| crate::server::hex(&b)).map_err(|e| e.to_string())?;
        let log = std::fs::File::create(dir.join("log")).map_err(|e| e.to_string())?;
        let child = std::env::current_exe()
            .and_then(|exe| {
                std::process::Command::new(exe)
                    .args(["serve", "--new-cluster", "--id", "0", "--cluster", &format!("0=D@127.0.0.1:{}:{}", peer, client), "--mysql", &format!("127.0.0.1:{}", port), "--dir"])
                    .arg(dir.join("data"))
                    .arg("--key-file")
                    .arg(&key)
                    // (Of the person's own cluster.)
                    .env_remove("NADB_KEY_FILE")
                    .env_remove("NADB_TLS")
                    .stdin(std::process::Stdio::null())
                    .stdout(log.try_clone()?)
                    .stderr(log)
                    .spawn()
            })
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&dir);
                format!("cannot start a nadb to check with: {}", e)
            })?;
        let mut s = Scratch { child, dir, port, password };
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if s.make_account() {
                return Ok(s);
            }
            if Instant::now() > until || STOP.load(Ordering::Relaxed) || !matches!(s.child.try_wait(), Ok(None)) {
                let log = std::fs::read_to_string(s.dir.join("log")).unwrap_or_default();
                return Err(format!("the nadb to check with did not start: {}", log.lines().last().unwrap_or("no word from it")));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Scratch {
    fn make_account(&self) -> bool {
        first_account(self.port, &self.password, "CREATE TABLE IF NOT EXISTS nadb_check.ready (id INT PRIMARY KEY)")
    }
}

/// The first account (root) ends that everybody on this machine may log in.
/// Is it there, and did `then` run as it? (If not: ask again.)
pub fn first_account(port: u16, password: &str, then: &str) -> bool {
    named_account(port, "root", password, then).is_ok_and(|a| a.1)
}

/// The same for any name. Whether it was made now, and whether `then` ran;
/// or why there is no telling. Never an account over one that is there.
pub fn named_account(port: u16, user: &str, password: &str, then: &str) -> Result<(bool, bool), String> {
    let text = |t: &str| t.replace('\\', "\\\\").replace('\'', "''");
    let first = format!("CREATE USER '{}' IDENTIFIED BY '{}'", text(user), text(password));
    // (Without accounts everybody on this machine is let in; with one nobody without it.)
    let made = Client::connect(port, None).and_then(|mut c| c.ask(3, first.as_bytes(), Duration::from_secs(10)));
    let mut c = Client::connect_as(user, port, Some(password)).map_err(|e| match &made {
        Ok(Answer::Error(_, why)) => why.clone(),
        _ => e.to_string(),
    })?;
    Ok((matches!(made, Ok(Answer::Fine)), matches!(c.ask(3, then.as_bytes(), Duration::from_secs(5)), Ok(Answer::Fine))))
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Verdict {
    MustChange,
    /// It needs a table, view or routine that must change.
    Follows,
    /// It runs, and part of it has no effect.
    Differs,
    Unknown,
    Runs,
}

impl Verdict {
    fn word(self) -> &'static str {
        match self {
            Verdict::MustChange => "must_change",
            Verdict::Follows => "needs_a_change",
            Verdict::Differs => "differs",
            Verdict::Unknown => "unknown",
            Verdict::Runs => "runs",
        }
    }
}

#[derive(Clone, Debug)]
struct Finding {
    file: usize,
    line: usize,
    verdict: Verdict,
    what: String,
    /// The statement, cut.
    sql: String,
    why: String,
    instead: String,
    /// So often (a query log).
    times: usize,
}

/// What a statement is, from its first words.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Shape {
    /// CREATE TRIGGER, INSERT, SELECT, ...
    pub verb: String,
    /// The object it makes or changes, lower case and without its database.
    pub name: String,
    /// The table of a trigger, and when it acts.
    pub on: String,
    /// The database that `name` (of a trigger: its table) is written with.
    db: Option<String>,
}

pub(crate) fn words(sql: &[u8]) -> Vec<Token> {
    // (Of a long INSERT the start is enough.)
    let head = &sql[..sql.len().min(64 << 10)];
    let cut = |b: &[u8]| tokenize(&String::from_utf8_lossy(b)).ok();
    // (A value to come, `?`, is as good as a number here. Never nothing: a
    // statement must not go by unseen, P247.)
    let marked: Vec<u8> = head.iter().map(|c| if *c == b'?' { b'0' } else { *c }).collect();
    // (As far as it can be read: a label's `:` in a procedure is no word.)
    let as_far = |b: &[u8]| tokenize(&String::from_utf8_lossy(b)).err().and_then(|e| cut(b.get(..e.pos)?));
    cut(head).or_else(|| cut(&marked)).or_else(|| as_far(&marked)).or_else(|| cut(&marked[..head.len().min(200)])).unwrap_or_else(|| {
        let first: Vec<u8> = head.iter().copied().skip_while(|c| !c.is_ascii_alphabetic()).take_while(|c| c.is_ascii_alphabetic()).collect();
        cut(&first).unwrap_or_default()
    })
}

fn word(t: Option<&Token>) -> String {
    match t.map(|t| &t.tok) {
        Some(Tok::Word(w)) => w.to_ascii_uppercase(),
        _ => String::new(),
    }
}

/// A name at `i`, its database, and where it ends.
fn name_at(toks: &[Token], mut i: usize) -> (String, Option<String>, usize) {
    let (mut last, mut db) = (String::new(), None);
    while let Some(Tok::Word(w) | Tok::Quoted(w)) = toks.get(i).map(|t| &t.tok) {
        db = Some(std::mem::replace(&mut last, w.to_lowercase())).filter(|d| !d.is_empty());
        i += 1;
        if !matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym("."))) {
            break;
        }
        i += 1;
    }
    (last, db, i)
}

pub(crate) fn shape(toks: &[Token]) -> Shape {
    let first = word(toks.first());
    let mut s = Shape { verb: first.clone(), ..Default::default() };
    if matches!(first.as_str(), "CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE") {
        const KINDS: [&str; 17] = ["TABLE", "VIEW", "TRIGGER", "PROCEDURE", "FUNCTION", "EVENT", "INDEX", "DATABASE", "SCHEMA", "USER", "ROLE", "SERVER", "TABLESPACE", "LOGFILE", "UNDO", "INSTANCE", "RESOURCE"];
        // (DEFINER=`a`@`b` SQL SECURITY ..., OR REPLACE, UNIQUE, TEMPORARY.)
        let Some(k) = (1..toks.len().min(24)).find(|&i| KINDS.contains(&word(toks.get(i)).as_str())) else { return s };
        let kind = word(toks.get(k));
        s.verb = format!("{} {}{}", first, if toks[1..k].iter().any(|t| word(Some(t)) == "TEMPORARY") { "TEMPORARY " } else { "" }, kind);
        let mut i = k + 1;
        while matches!(word(toks.get(i)).as_str(), "IF" | "NOT" | "EXISTS") {
            i += 1;
        }
        let (name, db, end) = name_at(toks, i);
        (s.name, s.db) = (name, db);
        let on = (end..toks.len().min(end + 6)).find(|&i| word(toks.get(i)) == "ON");
        if let (true, Some(on)) = (matches!(kind.as_str(), "TRIGGER" | "INDEX"), on) {
            let (table, db, _) = name_at(toks, on + 1);
            s.db = db.or(s.db);
            let when: Vec<String> = toks[end..on].iter().map(|t| word(Some(t))).collect();
            s.on = if kind == "TRIGGER" { format!("{} on {}", when.join(" "), table) } else { table };
        }
    } else if matches!(first.as_str(), "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "LOAD" | "CALL") {
        let i = (1..toks.len().min(12)).find(|&i| !matches!(word(toks.get(i)).as_str(), "INTO" | "IGNORE" | "LOW_PRIORITY" | "HIGH_PRIORITY" | "DELAYED" | "QUICK" | "FROM" | "DATA" | "LOCAL" | "INFILE" | "TABLE")).unwrap_or(1);
        (s.name, s.db, _) = name_at(toks, i);
    }
    s
}

/// What writes set off triggers: INSERT, UPDATE, DELETE, and the table (with
/// its database). An upsert may update, REPLACE may delete.
fn sets_off(sql: &[u8], s: &Shape, db: &str) -> Vec<(&'static str, String)> {
    use nadb_sql::ast::Stmt;
    let full = |n: &str| if n.contains('.') { n.to_lowercase() } else { format!("{}.{}", db, n.to_lowercase()) };
    let of = |t: &nadb_sql::ast::TableRef| t.db.as_ref().map_or_else(|| full(&t.name), |d| format!("{}.{}", d, t.name).to_lowercase());
    let sql = String::from_utf8_lossy(sql);
    match nadb_sql::parse_script(&nadb_sql::ansi::read(&sql, None).unwrap_or(sql.as_ref().into())).ok().and_then(|l| l.into_iter().next()).map(|p| p.stmt) {
        Some(Stmt::Insert(i)) => {
            let t = full(&i.table);
            let mut out = vec![("INSERT", t.clone())];
            if !i.on_duplicate.is_empty() {
                out.push(("UPDATE", t.clone()));
            }
            if i.replace {
                out.push(("DELETE", t));
            }
            out
        }
        // (Of a join each table that a SET may mean.)
        Some(Stmt::Update(u)) => std::iter::once(&u.table)
            .chain(u.joins.iter().map(|j| &j.table))
            .filter(|t| t.sub.is_none() && u.sets.iter().any(|(q, _, _)| q.as_ref().is_none_or(|q| q.rsplit('.').next().is_some_and(|q| q.eq_ignore_ascii_case(t.alias.as_ref().unwrap_or(&t.name))))))
            .map(|t| ("UPDATE", of(t)))
            .collect(),
        Some(Stmt::Delete(d)) => nadb_sql::query::tables_deleted(&d, db).into_iter().map(|t| ("DELETE", of(t))).collect(),
        // (Not read: by its first words.)
        _ => ["INSERT", "UPDATE", "DELETE"].into_iter().filter(|v| *v == s.verb).map(|v| (v, s.full(db))).collect(),
    }
}

/// The statement with the definer it names (`DEFINER=a@b`) blanked, so that
/// it is ours: the accounts of the other server are not here.
fn own_definer(sql: &[u8], toks: &[Token]) -> Option<Vec<u8>> {
    if !matches!(word(toks.first()).as_str(), "CREATE" | "ALTER") {
        return None;
    }
    // (Before what it makes: later on it may be a column.)
    let kind = |i: &usize| matches!(word(toks.get(*i)).as_str(), "VIEW" | "TABLE" | "TRIGGER" | "PROCEDURE" | "FUNCTION" | "EVENT");
    let d = (1..toks.len()).take_while(|i| !kind(i)).find(|&i| word(toks.get(i)) == "DEFINER" && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Sym("="))))?;
    // (@localhost comes as one word.)
    let last = match &toks.get(d + 3)?.tok {
        Tok::Word(w) if w == "@" => d + 4,
        Tok::Word(w) if w.starts_with('@') => d + 3,
        _ => d + 2,
    };
    let mut end = toks.get(last)?.end;
    // CURRENT_USER()
    if let [Tok::Sym("("), Tok::Sym(")")] = [&toks.get(d + 3)?.tok, &toks.get(d + 4)?.tok] {
        end = toks[d + 4].end;
    }
    let mut out = sql.to_vec();
    // (The places are those in the text as it was read: not of broken UTF-8.)
    std::str::from_utf8(sql.get(..end)?).ok()?;
    out[toks[d].start..end].fill(b' ');
    Some(out)
}

impl Shape {
    /// `db.name`; `here` is the database in use.
    fn full(&self, here: &str) -> String {
        format!("{}.{}", self.db.as_deref().unwrap_or(here), self.name)
    }

    fn told(&self, sql: &[u8]) -> String {
        let made = matches!(self.verb.split(' ').next(), Some("CREATE" | "ALTER" | "DROP"));
        match (made && !self.name.is_empty(), self.on.is_empty()) {
            (true, true) => format!("{} {}", self.verb, self.name),
            (true, false) => format!("{} {} ({})", self.verb, self.name, self.on),
            _ => {
                let t = String::from_utf8_lossy(&sql[..sql.len().min(400)]).split_whitespace().collect::<Vec<_>>().join(" ");
                if t.chars().count() > 110 { t.chars().take(107).chain("...".chars()).collect() } else { t }
            }
        }
    }
}

/// What a statement that ran did not do as MySQL does.
fn differs(s: &Shape, toks: &[Token], dump: bool) -> Option<(&'static str, &'static str)> {
    let at = |w: &str| toks.iter().position(|t| word(Some(t)) == w);
    match s.verb.as_str() {
        "CREATE TABLE" | "ALTER TABLE" => {
            if toks.windows(4).any(|w| matches!(word(Some(&w[0])).as_str(), "FLOAT" | "DOUBLE" | "REAL" | "PRECISION") && matches!(&[&w[1].tok, &w[2].tok, &w[3].tok], [Tok::Sym("("), Tok::Num(_), Tok::Sym(",")])) {
                return Some(("FLOAT(M,D) and DOUBLE(M,D) keep the value as it is given: MySQL rounds it to D digits.", "Use DECIMAL(M,D) where the digits count, or ROUND() what is written."));
            }
            // (An option, not a column of that name: P249.)
            let mut depth = 0;
            let e = (0..toks.len()).find(|&i| {
                match toks[i].tok {
                    Tok::Sym("(") => depth += 1,
                    Tok::Sym(")") => depth -= 1,
                    _ => {}
                }
                depth == 0 && word(toks.get(i)) == "ENGINE" && !matches!(word(toks.get(i.wrapping_sub(1))).as_str(), "TABLE" | "EXISTS" | "ADD" | "DROP" | "COLUMN" | "MODIFY" | "CHANGE" | "ALTER" | "RENAME" | "TO" | "AFTER" | "KEY" | "INDEX" | "BY" | "LIKE") && i > 0 && toks[i - 1].tok != Tok::Sym(".")
            })?;
            let v = toks[e + 1..].iter().take(2).map(|t| word(Some(t))).find(|w| !w.is_empty())?;
            match v.as_str() {
                "MEMORY" | "HEAP" => Some(("ENGINE=MEMORY is not kept: this is an ordinary table, on disk, and its rows are still there after a restart.", "Empty it at start if the application counts on that.")),
                "INNODB" | "ARIA" => None,
                "MYISAM" => Some(("ENGINE=MyISAM is not kept: a ROLLBACK takes back the rows written to this table too, which MyISAM keeps.", "COMMIT what has to stay.")),
                _ => Some(("The ENGINE is not kept: this is an ordinary table of nadb.", "")),
            }
        }
        // (A dump names them on each table too.)
        "CREATE DATABASE" | "CREATE SCHEMA" if !dump => {
            let i = at("COLLATE").or(at("SET")).or(at("CHARSET"))?;
            let v = toks[i + 1..].iter().take(2).map(|t| word(Some(t))).find(|w| !w.is_empty())?;
            (!matches!(v.as_str(), "UTF8MB4" | "UTF8MB4_0900_AI_CI" | "DEFAULT")).then_some(("The character set and collation of a database are not kept: a table that names none gets utf8mb4_0900_ai_ci.", "Write them on each table (mysqldump does)."))
        }
        "SHOW" if at("CREATE").is_some() && at("TABLE").is_some() => Some(("SHOW CREATE TABLE gives the text of a CHECK, of a DEFAULT and of a generated column as it was written: MySQL writes it its own way.", "Compare what they mean, not the text.")),
        "SHOW" if at("INDEX").or(at("INDEXES")).or(at("KEYS")).is_some() => Some(("SHOW INDEX gives no Cardinality (NULL): nadb keeps no such numbers.", "COUNT(DISTINCT column) says it.")),
        "SHOW" if at("OPEN").is_some() && at("TABLES").is_some() => Some(("SHOW OPEN TABLES gives no row: nadb has no table cache.", "")),
        "OPTIMIZE TABLE" | "OPTIMIZE" => Some(("OPTIMIZE TABLE does nothing, and its answer says so in another note than MySQL's: nadb gives space back by itself.", "Leave it out.")),
        "SHOW" if at("STATUS").is_some() && at("ENGINE").is_none() && at("TABLE").is_none() && at("FUNCTION").is_none() && at("PROCEDURE").is_none() => Some(("SHOW STATUS gives no row: MySQL's counters are not nadb's.", "nadb has its own page of numbers: open its console, or ask GET /status.")),
        // (A dump locks each table around its rows: nothing is lost there.)
        "LOCK" if !dump => Some(("LOCK TABLES is accepted and locks nothing.", "Use a transaction with SELECT ... FOR UPDATE, or GET_LOCK().")),
        "FLUSH" if !dump && at("LOCK").is_some() => Some(("FLUSH TABLES WITH READ LOCK is accepted and locks nothing.", "A backup of one moment is `nadb backup`, or START TRANSACTION WITH CONSISTENT SNAPSHOT.")),
        "SET" => {
            let mut i = 1;
            while i < toks.len() {
                let mut name = match &toks[i].tok {
                    Tok::Word(w) | Tok::Quoted(w) => w.to_ascii_lowercase(),
                    _ => String::new(),
                };
                if matches!(name.as_str(), "session" | "global" | "local" | "persist") {
                    name = match toks.get(i + 1).map(|t| &t.tok) {
                        Some(Tok::Word(w) | Tok::Quoted(w)) => w.to_ascii_lowercase(),
                        _ => String::new(),
                    };
                }
                let n = name.trim_start_matches("@@").trim_start_matches("session.").trim_start_matches("global.").trim_start_matches("local.");
                // What is done, or changes no answer.
                const DONE: [&str; 46] = [
                    "explain_format", "lc_time_names", "default_week_format", "div_precision_increment", "cte_max_recursion_depth",
                    "autocommit", "foreign_key_checks", "sql_mode", "time_zone", "block_encryption_mode", "transaction_read_only", "tx_read_only", "transaction_isolation", "tx_isolation", "timestamp", "insert_id", "last_insert_id", "sql_select_limit", "max_execution_time",
                    "auto_increment_increment", "auto_increment_offset", "sql_auto_is_null", "transaction", "names", "character", "charset", "password", "character_set_client", "character_set_results", "character_set_connection", "collation_connection",
                    "sql_notes", "max_error_count", "group_concat_max_len", "sql_log_bin", "unique_checks", "wait_timeout", "interactive_timeout", "net_write_timeout", "net_read_timeout", "sql_quote_show_create", "gtid_purged", "innodb_stats_auto_recalc", "optimizer_switch", "default_storage_engine", "sort_buffer_size",
                ];
                let value = toks.get(i + 2).map(|t| if let Tok::Word(w) | Tok::Str(w) | Tok::Quoted(w) = &t.tok { w.to_ascii_lowercase() } else { String::new() }).unwrap_or_default();
                if !dump && matches!(n, "character_set_client" | "character_set_results") && !value.is_empty() && !value.starts_with(['@', 'u']) && !matches!(value.as_str(), "binary" | "null" | "default") {
                    return Some(("Accepted, and texts still come and go as utf8mb4.", "Connect with utf8mb4."));
                }
                if !name.is_empty() && !name.starts_with('@') | name.starts_with("@@") && !DONE.contains(&n) {
                    return Some(("This setting is accepted and has no effect.", ""));
                }
                // The next assignment.
                let mut depth = 0;
                while i < toks.len() {
                    match toks[i].tok {
                        Tok::Sym("(") => depth += 1,
                        Tok::Sym(")") => depth -= 1,
                        Tok::Sym(",") if depth == 0 => break,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
            }
            None
        }
        _ => None,
    }
}

/// Is the refusal about the rows (MySQL refuses it too, with the same data)?
fn about_rows(code: u16) -> bool {
    matches!(code, 1022 | 1048 | 1062 | 1169 | 1216 | 1217 | 1264 | 1265 | 1292 | 1364 | 1365 | 1366 | 1406 | 1411 | 1451 | 1452 | 1526 | 1557 | 1586 | 1690 | 3140 | 3819)
}

/// The words of an error that may be names.
fn names_in(msg: &str) -> Vec<String> {
    msg.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// A CREATE TABLE without what nadb has not (FULLTEXT and SPATIAL keys,
/// PARTITION BY; a spatial column as bytes), so that what comes after it
/// can be tried; None: nothing of that in it.
fn without_refused(sql: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(sql);
    let toks = tokenize(&text).ok()?;
    const SPATIAL: [&str; 8] = ["POINT", "GEOMETRY", "LINESTRING", "POLYGON", "MULTIPOINT", "MULTILINESTRING", "MULTIPOLYGON", "GEOMETRYCOLLECTION"];
    let open = toks.iter().position(|t| t.tok == Tok::Sym("("))?;
    let src = |a: usize, b: usize| toks[a..b].iter().map(|t| &text[t.start..t.end]).collect::<Vec<_>>().join(" ");
    let (mut parts, mut depth, mut from, mut i, mut changed) = (Vec::new(), 0, open + 1, open, false);
    let close = loop {
        match toks.get(i)?.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            Tok::End => return None,
            _ => {}
        }
        if depth == 0 || depth == 1 && toks[i].tok == Tok::Sym(",") {
            if matches!(word(toks.get(from)).as_str(), "FULLTEXT" | "SPATIAL") {
                changed = true;
            } else if SPATIAL.contains(&word(toks.get(from + 1)).as_str()) {
                changed = true;
                let srid = (from..i).find(|&k| word(toks.get(k)) == "SRID").unwrap_or(i);
                parts.push(format!("{} LONGBLOB {}", src(from, from + 1), src(from + 2, srid)));
            } else {
                parts.push(src(from, i));
            }
            from = i + 1;
        }
        if depth == 0 {
            break i;
        }
        i += 1;
    };
    let end = toks.len() - matches!(toks.last().map(|t| &t.tok), Some(Tok::End)) as usize;
    let tail = (close + 1..end).find(|&k| word(toks.get(k)) == "PARTITION");
    changed |= tail.is_some();
    changed.then(|| format!("{} {} ) {}", src(0, open + 1), parts.join(", "), src(close + 1, tail.unwrap_or(end))))
}

struct Check {
    node: Scratch,
    files: Vec<String>,
    findings: Vec<Finding>,
    ran: HashMap<String, usize>,
    /// Tables made here without what nadb refused of them.
    made: Vec<String>,
    /// What could not be made or changed: by name, the finding.
    missing: HashMap<String, usize>,
    /// Triggers that do not run: what sets them off, the table, the finding.
    triggers: Vec<(String, String, usize)>,
    /// Shapes of the queries of a log, with their finding (None: it ran).
    seen: HashMap<String, (usize, Option<usize>)>,
    total: usize,
    db: String,
    begins: bool,
    beside: Option<Beside>,
    /// The tables the files made, with the rows they put in.
    tables: BTreeMap<String, u64>,
    source: Option<source::Found>,
    /// Say how far it is (`--progress`): when it last did.
    said: Option<Instant>,
}

fn shown(p: &Path) -> String {
    let p = p.display().to_string();
    p.strip_prefix("./").map_or(p.clone(), String::from)
}

/// The start of a statement, for a person.
fn cut(sql: &[u8], most: usize) -> String {
    let t = String::from_utf8_lossy(&sql[..sql.len().min(most * 4)]);
    let mut out: String = t.chars().take(most).collect();
    if out.len() < sql.len() && (t.chars().nth(most).is_some() || sql.len() > most * 4) {
        out.push_str(" ...");
    }
    out
}


/// The MySQL beside it, and what came of comparing.
struct Beside {
    at: Place,
    version: String,
    /// What both take for NOW(), so that it is one answer.
    clock: u64,
    compared: usize,
    /// Refused by both.
    refused: usize,
    /// Not compared: the answer is the server's own (UUID(), @@version).
    own: usize,
    tables: usize,
    rows: u64,
    differs: Vec<Other>,
    /// Differences told already, by shape.
    told: HashMap<(String, &'static str), usize>,
    /// The databases the check made there; none else is compared or dropped.
    made: RefCell<BTreeSet<String>>,
    /// Somebody else is at work on that MySQL: nothing more is sent to it.
    lost: Option<String>,
}

fn not_ours(db: &str) -> String {
    format!("database {} came to the MySQL beside it while the check ran, and not from the check. Give it a MySQL that nobody else uses", db)
}

struct Other {
    file: usize,
    line: usize,
    what: String,
    of: beside::Differs,
    times: usize,
}

impl Beside {
    fn note(&mut self, file: usize, line: usize, sql: &[u8], of: beside::Differs) {
        let i = self.differs.len();
        let i = *self.told.entry((alike(sql), of.kind)).or_insert(i);
        if let Some(d) = self.differs.get_mut(i) {
            d.times += 1;
            return;
        }
        let text = String::from_utf8_lossy(sql).split_whitespace().collect::<Vec<_>>().join(" ");
        let cut: String = text.chars().take(300).collect();
        let what = if cut.len() < text.len() { cut + " ..." } else { cut };
        self.differs.push(Other { file, line, what, of, times: 1 });
    }
}

const WAIT: Duration = Duration::from_secs(60);
/// So many of one shape of a log are run: more tell nothing new.
const OF_A_SHAPE: usize = 20;

impl Check {
    fn open(&self, db: &str) -> Result<Client, String> {
        let mut c = Client::connect(self.node.port, Some(&self.node.password)).map_err(|e| format!("the nadb to check with is gone: {}", e))?;
        c.db = db.to_lowercase();
        let name = db.replace('`', "``");
        for sql in [format!("CREATE DATABASE IF NOT EXISTS `{}`", name), format!("USE `{}`", name)] {
            match c.ask(3, sql.as_bytes(), WAIT).map_err(|e| e.to_string())? {
                Answer::Fine => {}
                Answer::Error(_, why) | Answer::Lost(why) => return Err(why),
            }
        }
        if let Some(b) = &self.beside {
            let mut twin = b.at.open()?;
            if let Some(e) = &b.lost {
                return Err(e.clone());
            }
            if !beside::may_make(&mut twin, db, &b.made.borrow())? {
                return Err(not_ours(db));
            }
            b.made.borrow_mut().insert(db.to_string());
            for sql in [format!("CREATE DATABASE IF NOT EXISTS `{}`", name), format!("USE `{}`", name), "SET time_zone = '+00:00'".into(), "SET innodb_lock_wait_timeout = 10".into(), "SET lock_wait_timeout = 10".into()] {
                twin.run(3, sql.as_bytes(), WAIT).map_err(|e| format!("the MySQL beside it: {}", e))?;
                if let Some((code, e)) = twin.reply.error.as_ref().filter(|_| !sql.contains("_timeout")) {
                    return Err(format!("the MySQL beside it refused {}: {} ({})", sql, e, code));
                }
            }
            c.twin = Some(Box::new(twin));
            c.ask(3, b"SET time_zone = '+00:00'", WAIT).map_err(|e| e.to_string())?;
        }
        Ok(c)
    }

    /// Give both the same time (`on`), or each its own: then a long INSERT
    /// of a dump is read on several threads.
    fn clock(&self, c: &mut Client, on: bool) {
        if let (Some(b), Some(_)) = (&self.beside, &c.twin) {
            let sql = if on { format!("SET timestamp = {}", b.clock) } else { "SET timestamp = DEFAULT".into() };
            let _ = c.ask(3, sql.as_bytes(), WAIT);
            let _ = c.twin.as_mut().map(|t| t.run(3, sql.as_bytes(), WAIT));
        }
    }

    /// The same statement on the MySQL beside it, after nadb answered:
    /// whether it was asked, and refused. Differences are noted.
    fn ask_beside(&mut self, c: &mut Client, file: usize, p: &Piece, s: &Shape, toks: &[Token], ans: &Answer) -> Option<bool> {
        let b = self.beside.as_mut()?;
        let twin = c.twin.as_mut()?;
        let reads = matches!(s.verb.as_str(), "SELECT" | "WITH" | "TABLE" | "VALUES" | "(");
        let writes = matches!(s.verb.as_str(), "INSERT" | "REPLACE" | "UPDATE" | "DELETE");
        let has = |w: &str| toks.iter().any(|t| word(Some(t)) == w);
        let makes = s.verb.split_once(' ').is_some_and(|(v, k)| matches!(v, "CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE") && matches!(k.trim_start_matches("TEMPORARY "), "TABLE" | "VIEW" | "INDEX" | "DATABASE" | "SCHEMA"));
        let turns = matches!(s.verb.as_str(), "USE" | "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE") || s.verb == "SET" && !["GLOBAL", "PERSIST", "PERSIST_ONLY"].iter().any(|w| has(w)) && !p.text.windows(8).any(|w| w.eq_ignore_ascii_case(b"@@global"));
        if !(reads || writes || makes || turns) || beside::is_off_limits(toks) {
            return None;
        }
        if b.lost.is_some() {
            return None;
        }
        let makes_db = matches!(s.verb.as_str(), "CREATE DATABASE" | "CREATE SCHEMA");
        if makes_db {
            match beside::may_make(twin, &s.name, &b.made.borrow()) {
                Ok(true) => {}
                Ok(false) => {
                    b.lost = Some(not_ours(&s.name));
                    return None;
                }
                Err(_) => return None,
            }
        }
        let refused = match ans {
            Answer::Lost(_) => return None,
            Answer::Fine => false,
            // (What nadb cannot do yet: an INSERT taken back would still use
            // up an AUTO_INCREMENT number there.)
            Answer::Error(code, _) if !(reads || matches!(s.verb.as_str(), "UPDATE" | "DELETE") || writes && !matches!(code, 1235 | 1064)) => return None,
            Answer::Error(..) => true,
        };
        // Refused here: only to see whether MySQL takes it. Then it is
        // taken back, or the two would have different rows from here on.
        let (before, after): (&[u8], &[u8]) = if !(refused && writes) {
            (b"", b"")
        } else if twin.in_tx {
            (b"SAVEPOINT nadb_check", b"ROLLBACK TO nadb_check")
        } else {
            (b"BEGIN", b"ROLLBACK")
        };
        let mut run = |command: u8, sql: &[u8]| if sql.is_empty() { Ok(()) } else { twin.run(command, sql, WAIT * 2) };
        let prepare = if p.marks { 0x16 } else { 3 };
        if let Err(e) = run(3, before).and_then(|_| run(prepare, &p.text)) {
            b.note(file, p.line, &p.text, beside::Differs { kind: "no answer", nadb: if refused { "refused it".into() } else { "answered".into() }, mysql: format!("no answer ({})", e) });
            c.twin = b.at.open().ok().map(Box::new);
            return None;
        }
        let theirs = std::mem::take(&mut twin.reply);
        let _ = if after.is_empty() { Ok(()) } else { twin.run(3, after, WAIT) };
        let took = theirs.error.is_none();
        if took && !refused {
            if makes_db {
                b.made.borrow_mut().insert(s.name.clone());
            } else if matches!(s.verb.as_str(), "DROP DATABASE" | "DROP SCHEMA") {
                b.made.borrow_mut().remove(&s.name);
            }
        }
        if p.marks {
            return Some(!took);
        }
        if refused {
            b.refused += !took as usize;
        } else if (reads || writes) && beside::is_its_own(&p.text) && took {
            b.own += 1;
            return Some(false);
        } else {
            b.compared += (reads || writes) as usize;
        }
        // (That nadb refuses what MySQL takes is told as what must change; a
        // "not supported" beside another refusal says nothing.)
        let ours_only = refused && (took || matches!(ans, Answer::Error(1235 | 1064, _)));
        if !ours_only && (reads || writes || !took) {
            if let Some(d) = beside::compare(&c.said, &theirs) {
                b.note(file, p.line, &p.text, d);
            }
        }
        if matches!(s.verb.as_str(), "INSERT" | "REPLACE") && (!took || refused || s.verb == "REPLACE" || has("IGNORE") || has("DUPLICATE") || has("SELECT")) {
            c.uneven.push(format!("`{}`.`{}`", s.db.as_deref().unwrap_or(&c.db), s.name));
        }
        if !c.uneven.is_empty() && !c.in_tx {
            c.uneven.sort();
            c.uneven.dedup();
            for t in std::mem::take(&mut c.uneven) {
                let said = std::mem::take(&mut c.said);
                let asked = c.ask(3, format!("SHOW CREATE TABLE {}", t).as_bytes(), WAIT).is_ok();
                let ddl = c.said.text(1);
                let next = ddl.rsplit_once("\n) ENGINE=InnoDB").map(|(_, e)| e.strip_prefix(" AUTO_INCREMENT=").map_or("1", |n| n.split(' ').next().unwrap_or("1")).parse().unwrap_or(1));
                if let (true, Some(twin)) = (asked && ddl.contains(" AUTO_INCREMENT"), c.twin.as_mut()) {
                    beside::same_counter(twin, &t, next);
                }
                c.said = said;
            }
        }
        Some(!took)
    }

    /// Compare what the tables hold on both.
    fn tables_beside(&mut self, when: &str, file: usize) -> Result<(), String> {
        let Some(at) = self.beside.as_ref().map(|b| b.at.clone()) else { return Ok(()) };
        let mut c = self.open(&self.db.clone())?;
        let mut other = at.open()?;
        let b = self.beside.as_mut().expect("asked above");
        let all = beside::tables(&mut other, &b.made.borrow())?;
        (b.tables, b.rows) = (0, 0);
        for (db, t) in all {
            let sql = format!("SELECT * FROM `{}`.`{}`", db.replace('`', "``"), t.replace('`', "``"));
            let long = Duration::from_secs(1800);
            c.ask(3, sql.as_bytes(), long).map_err(|e| format!("{}.{}: {}", db, t, e))?;
            if self.missing.contains_key(&format!("{}.{}", db, t).to_lowercase()) && c.said.error.is_some() {
                continue;
            }
            let twin = c.twin.as_mut().ok_or("the MySQL beside it is gone")?;
            twin.run(3, sql.as_bytes(), long).map_err(|e| format!("the MySQL beside it, {}.{}: {}", db, t, e))?;
            b.tables += 1;
            b.rows += twin.reply.count;
            // (Without ORDER BY either may give them in any order.)
            if let Some(mut d) = beside::compare(&c.said, &twin.reply).filter(|d| d.kind != "order") {
                d.kind = match d.kind {
                    "values" | "rows" => "table",
                    k => k,
                };
                b.note(file, 0, format!("{} {}", sql, when).as_bytes(), d);
            }
        }
        Ok(())
    }

    /// A line on stderr now and then, for `nadb check --page`: `at` of `of`
    /// (bytes, or statements) of this file are done.
    fn tick(&mut self, file: usize, at: impl FnOnce() -> (u64, u64)) {
        if self.said.is_none_or(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.said = Some(Instant::now());
        let (at, of) = at();
        eprintln!("{{\"statements\":{},\"rows\":{},\"file\":\"{}\",\"files\":[{},{}],\"at\":[{},{}],\"must_change\":{}}}", self.total, self.tables.values().sum::<u64>(), crate::server::esc(&self.files[file]), file + 1, self.files.len(), at, of, self.of(Verdict::MustChange).len());
    }

    /// Run one statement and judge it: its finding, if there is one to tell.
    fn judge(&mut self, conn: &mut Client, file: usize, p: &Piece, dump: bool, log: bool) -> Option<Finding> {
        let toks = words(&p.text);
        if toks.first().is_none_or(|t| t.tok == Tok::End) && p.text.trim_ascii().is_empty() {
            return None;
        }
        let s = shape(&toks);
        let full = s.full(&conn.db);
        self.total += 1;
        self.begins |= matches!(s.verb.as_str(), "BEGIN" | "START");
        let find = |verdict, why: &str, instead: &str| Some(Finding { file, line: p.line, verdict, what: s.told(&p.text), sql: cut(&p.text, 600), why: why.into(), instead: instead.into(), times: 1 });
        // Accounts would close our own node to us.
        if matches!(s.verb.as_str(), "GRANT" | "REVOKE" | "CREATE USER" | "ALTER USER" | "DROP USER" | "RENAME USER" | "CREATE ROLE" | "DROP ROLE") || s.verb == "SET" && word(toks.get(1)) == "PASSWORD" {
            return find(Verdict::Unknown, "Accounts and rights are not tried here.", "Make the accounts on nadb by hand.");
        }
        let ours = own_definer(&p.text, &toks);
        let ans = conn.ask(if p.marks { 0x16 } else { 3 }, ours.as_ref().unwrap_or(&p.text), WAIT).unwrap_or_else(|e| {
            Answer::Lost(match e.kind() {
                std::io::ErrorKind::TimedOut => format!("no answer in {} s", WAIT.as_secs()),
                _ => format!("the connection was lost ({})", e),
            })
        });
        let other = self.ask_beside(conn, file, p, &s, &toks, &ans);
        let mysql_takes = other == Some(false);
        match ans {
            Answer::Error(code, _) if other == Some(true) && !matches!(code, 1235 | 1064) => None, // as MySQL
            Answer::Fine => {
                if s.verb == "USE" {
                    conn.db = name_at(&toks, 1).0;
                }
                // (How long a statement takes here says nothing of the real
                // place: the limit is read, and does not end what comes after.)
                if s.verb == "SET" && toks.iter().any(|t| matches!(&t.tok, Tok::Word(w) if w.to_ascii_lowercase().ends_with("max_execution_time"))) {
                    let off = b"SET SESSION max_execution_time = 0";
                    let _ = conn.ask(3, off, WAIT);
                    if let Some(twin) = &mut conn.twin {
                        let _ = twin.run(3, off, WAIT);
                    }
                }
                if matches!(s.verb.as_str(), "CREATE TABLE" | "CREATE VIEW") {
                    self.missing.remove(&full);
                }
                match s.verb.as_str() {
                    "CREATE TABLE" if !log => _ = self.tables.entry(full.clone()).or_default(),
                    "DROP TABLE" if !log => _ = self.tables.remove(&full),
                    "INSERT" | "REPLACE" | "LOAD" if !log && !p.marks => *self.tables.entry(full.clone()).or_default() += conn.rows,
                    _ => {}
                }
                if p.marks {
                    return find(Verdict::Unknown, "It has ? for its values: it was read, not run.", "Give a query log, which has the values.");
                }
                if let Some((why, instead)) = differs(&s, &toks, dump) {
                    return find(Verdict::Differs, why, instead);
                }
                let sets_off = if self.triggers.is_empty() { Vec::new() } else { sets_off(&p.text, &s, &conn.db) };
                if let Some((_, _, i)) = self.triggers.iter().find(|(e, t, _)| sets_off.iter().any(|(w, of)| w == e && of == t)) {
                    let f = &self.findings[*i];
                    let why = format!("It runs without {} ({}:{}).", f.what, self.files[f.file], f.line);
                    return find(Verdict::Differs, &why, "Whatever takes the trigger's place belongs here.");
                }
                *self.ran.entry(s.verb.clone()).or_default() += 1;
                None
            }
            Answer::Lost(e) => {
                if let Ok(new) = self.open(&self.db.clone()) {
                    *conn = new;
                }
                find(Verdict::Unknown, &format!("nadb gave {}.", e), "")
            }
            Answer::Error(code, msg) => {
                // Of something that is not there because it was refused?
                let names = names_in(&msg);
                let (said_full, here) = (msg.to_lowercase(), format!("{}.", conn.db));
                // (By its full name; a bare one is of this database.)
                let named = |m: &str| said_full.contains(m) || m.strip_prefix(&here).is_some_and(|bare| names.iter().any(|n| n == bare) && !said_full.contains(&format!(".{}", bare)));
                let cause = self.missing.iter().filter(|(m, _)| named(m) || !s.name.is_empty() && !s.verb.starts_with("CREATE") && **m == full).map(|(_, i)| *i).min();
                if let (Some(i), true) = (cause, matches!(code, 1005 | 1049 | 1051 | 1054 | 1072 | 1091 | 1146 | 1176 | 1215 | 1305 | 1356 | 1360 | 1822 | 1824) || s.verb == "CALL") {
                    let f = &self.findings[i];
                    let why = format!("It needs {} ({}:{}).", f.what, self.files[f.file], f.line);
                    let f = find(Verdict::Follows, &why, "");
                    if s.verb == "CREATE VIEW" {
                        self.missing.insert(full, i);
                    }
                    return f;
                }
                // (The advice that comes with it is told by itself.)
                let msg = msg.split_once(" not supported yet by nadb. ").map_or(msg.clone(), |(w, _)| format!("{} not supported yet", w));
                let said = format!("{} ({})", msg.trim_end_matches('.'), code);
                match code {
                    1046 | 1049 | 1051 | 1054 | 1109 | 1146 | 1176 | 1305 | 1824 if !mysql_takes && (log || matches!(code, 1046 | 1051 | 1109 | 1146 | 1824)) => find(Verdict::Unknown, &said, "MySQL refuses this too, unless what it names was made somewhere that was not given."),
                    1007 | 1050 | 1060 | 1061 | 1068 | 1091 | 3822 if !mysql_takes => find(Verdict::Unknown, &said, "MySQL refuses this too, if the files were run in this order."),
                    1298 => find(Verdict::Unknown, &said, "Load the names of the time zones into nadb first: nadb zones."),
                    3024 => find(Verdict::Unknown, &said, "It has a time limit of its own, and this place may be slower than the real one."),
                    1213 | 1205 => find(Verdict::Unknown, &said, "It met another connection of the log; alone it may run."),
                    c if about_rows(c) && log && !mysql_takes => find(Verdict::Unknown, &said, "It depends on the rows, and these are not the ones it met in MySQL."),
                    c => {
                        let said = match without_refused(&p.text).filter(|_| s.verb == "CREATE TABLE") {
                            Some(t) if matches!(conn.ask(3, t.as_bytes(), WAIT), Ok(Answer::Fine)) => {
                                self.made.push(full.clone());
                                if let Some(twin) = &mut conn.twin {
                                    let _ = twin.run(3, t.as_bytes(), WAIT);
                                }
                                self.tables.entry(full.clone()).or_default();
                                format!("{}. Here it was made without that, to try the rest", said)
                            }
                            _ => said,
                        };
                        // (Of a collation it says itself what to use.)
                        let whole = said.contains("it would order texts in another way");
                        let hint = if about_rows(c) || whole { "" } else { crate::refusal::of(&toks).map_or("", |m| m.instead) };
                        let hint = match (hint, c) {
                            _ if whole => "",
                            ("", _) if mysql_takes => "The MySQL beside it takes this, with the same rows.",
                            ("", c) if about_rows(c) => "nadb refuses this row. If MySQL took it, look at its sql_mode and at the row.",
                            ("", 1064) => "nadb does not read this. If MySQL does, write it another way, or tell us.",
                            (h, _) => h,
                        };
                        find(Verdict::MustChange, &said, hint)
                    }
                }
            }
        }
    }

    /// `db`: what names without a database are of.
    fn add(&mut self, f: Finding, s: &Shape, db: &str) -> usize {
        let i = self.findings.len();
        if f.verdict == Verdict::MustChange && s.verb == "CREATE TRIGGER" {
            if let Some((when, table)) = s.on.split_once(" on ") {
                let table = format!("{}.{}", s.db.as_deref().unwrap_or(db), table);
                self.triggers.push((when.rsplit(' ').next().unwrap_or("").into(), table, i));
            }
        } else if f.verdict == Verdict::MustChange && !s.name.is_empty() && !self.made.contains(&s.full(db)) && matches!(s.verb.split(' ').next(), Some("CREATE" | "ALTER")) {
            self.missing.entry(s.full(db)).or_insert(i);
        }
        self.findings.push(f);
        i
    }

    fn script(&mut self, c: &mut Client, file: usize, path: &Path) -> Result<(), String> {
        let bad = |e: std::io::Error| format!("{}: {}", path.display(), e);
        let open = std::fs::File::open(path).map_err(bad)?;
        // (Another handle on the same place in the file.)
        let (mut place, of) = (open.try_clone().map_err(bad)?, open.metadata().map_or(0, |m| m.len()));
        let mut from = BufReader::with_capacity(1 << 20, open);
        let head = String::from_utf8_lossy(&from.fill_buf().map_err(bad)?[..]).chars().take(200).collect::<String>();
        let dump = head.contains("MySQL dump") || head.contains("MariaDB dump");
        let mut s = Splitter::new(from);
        self.clock(c, !dump);
        while let Some(p) = s.next().map_err(bad)? {
            if STOP.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            self.tick(file, || (place.stream_position().unwrap_or(0), of));
            let toks = words(&p.text);
            if word(toks.first()) == "USE" {
                self.db = match toks.get(1).map(|t| &t.tok) {
                    Some(Tok::Word(w) | Tok::Quoted(w)) => w.clone(),
                    _ => self.db.clone(),
                };
            }
            if let Some(f) = self.judge(c, file, &p, dump, false) {
                self.add(f, &shape(&toks), &c.db.clone());
            }
        }
        Ok(())
    }

    fn log(&mut self, file: usize, path: &Path, own_db: bool) -> Result<usize, String> {
        let bad = |e: std::io::Error| format!("{}: {}", path.display(), e);
        let list = read_log(BufReader::new(std::fs::File::open(path).map_err(bad)?)).map_err(bad)?;
        let (mut conns, mut n): (HashMap<u64, Client>, usize) = (HashMap::new(), 0);
        // (The same statement is in the log again when it is executed.)
        let prepares = list.iter().any(|l| matches!(l, Logged::Prepared(..)));
        let executed: HashSet<String> = list.iter().filter_map(|l| if let Logged::Query(_, p) = l { prepares.then(|| alike(&p.text)) } else { None }).collect();
        let mut told = HashSet::new();
        let of = list.len() as u64;
        for (k, entry) in list.into_iter().enumerate() {
            self.tick(file, || (k as u64, of));
            if STOP.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            let id = match &entry {
                Logged::Query(id, _) | Logged::Prepared(id, _) | Logged::Uses(id, _) => *id,
            };
            if !conns.contains_key(&id) {
                if conns.len() >= 200 {
                    conns.clear();
                }
                let mut c = self.open(&self.db.clone())?;
                self.clock(&mut c, true);
                conns.insert(id, c);
            }
            let c = conns.get_mut(&id).unwrap();
            match entry {
                Logged::Uses(_, db) => {
                    if own_db {
                        let sql = format!("USE `{}`", db.replace('`', "``"));
                        let _ = c.ask(3, sql.as_bytes(), WAIT);
                        let _ = c.twin.as_mut().map(|t| t.run(3, sql.as_bytes(), WAIT));
                        c.db = db.to_lowercase();
                    }
                }
                Logged::Prepared(_, p) => {
                    let key = alike(&p.text);
                    if executed.contains(&key) || !told.insert(key) {
                        continue;
                    }
                    n += 1;
                    let mut c = conns.remove(&id).unwrap();
                    if let Some(f) = self.judge(&mut c, file, &p, false, true) {
                        self.add(f, &Shape::default(), "");
                    }
                    conns.insert(id, c);
                }
                Logged::Query(_, p) => {
                    n += 1;
                    let key = alike(&p.text);
                    let found = self.seen.get(&key).copied();
                    if let Some((times, f)) = found {
                        self.seen.insert(key.clone(), (times + 1, f));
                        if let Some(f) = f {
                            self.findings[f].times += 1;
                        }
                        if times >= OF_A_SHAPE && !matches!(key.split(' ').next(), Some("begin" | "start" | "commit" | "rollback" | "set" | "use" | "savepoint" | "release")) {
                            continue;
                        }
                    }
                    let mut c = conns.remove(&id).unwrap();
                    let f = self.judge(&mut c, file, &p, false, true);
                    conns.insert(id, c);
                    let known = found.and_then(|(_, f)| f);
                    match (f, known) {
                        (None, None) => {
                            self.seen.entry(key).or_insert((1, None));
                        }
                        (None, Some(_)) => {}
                        (Some(f), Some(i)) => {
                            // The graver of the two is told.
                            let rank = |v: Verdict| [Verdict::MustChange, Verdict::Follows, Verdict::Unknown, Verdict::Differs, Verdict::Runs].iter().position(|x| *x == v);
                            if rank(f.verdict) < rank(self.findings[i].verdict) {
                                let times = self.findings[i].times;
                                self.findings[i] = Finding { times, ..f };
                            }
                        }
                        (Some(mut f), None) => {
                            let times = found.map_or(1, |(t, _)| t + 1);
                            f.times = times;
                            let i = self.add(f, &Shape::default(), "");
                            self.seen.insert(key, (times, Some(i)));
                        }
                    }
                }
            }
        }
        Ok(n)
    }
}

/// A statement without its values: those of one shape are one to the reader.
fn alike(sql: &[u8]) -> String {
    let mut out = String::new();
    for t in words(sql) {
        let w = match &t.tok {
            Tok::Word(w) => w.to_lowercase(),
            Tok::Quoted(w) => format!("`{}`", w.to_lowercase()),
            Tok::Str(_) | Tok::Num(_) => "?".into(),
            Tok::Sym(s) => s.to_string(),
            Tok::End => break,
        };
        // (-1 is a value as 1 is.)
        if w == "?" && ["= -", "( -", ", -", "< -", "> -"].iter().any(|s| out.ends_with(s)) {
            out.truncate(out.len() - 2);
        }
        // IN (1, 2, 3), VALUES (1, 2), (3, 4): however many.
        if w == "?" && (out.ends_with("? ,") || out.ends_with("( ? ,")) {
            out.truncate(out.len() - 2);
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&w);
        while out.ends_with("( ? ) , ( ? )") {
            out.truncate(out.len() - " , ( ? )".len());
        }
    }
    out
}

/// The .sql files of a folder, by name (as migrations run), or the file.
fn files_of(path: &str) -> Result<Vec<PathBuf>, String> {
    let p = Path::new(path);
    if !p.is_dir() {
        return if p.is_file() { Ok(vec![p.to_path_buf()]) } else { Err(format!("{}: no such file", path)) };
    }
    let (mut out, mut dirs) = (Vec::new(), vec![p.to_path_buf()]);
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| format!("{}: {}", d.display(), e))?.flatten() {
            let (p, kind) = (e.path(), e.file_type().map_err(|e| e.to_string())?);
            if kind.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("sql")) {
                out.push(p);
            }
        }
    }
    out.sort();
    if out.is_empty() { Err(format!("{}: no .sql file in it", path)) } else { Ok(out) }
}

const USAGE: &str = "usage: nadb check FILE.sql|FOLDER... [--queries LOG] [--source FOLDER] [--db NAME] [--report FILE.json] [--html FILE.html]
                  [--beside mysql://USER@HOST:PORT]
       nadb check --page [PORT]
       nadb check REPORT.json --html FILE.html

  FILE.sql   a mysqldump and migrations, in the order they are run; of a folder all .sql by name
  --queries  what the application asks: MySQL's general log or slow log, or a file of SQL
  --source   the application's source: SQL in its .js .ts .py .php .rb .java .go .cs files is tried too
  --db       the database of statements that name none (default: app)
  --report   write the report to a file too, as JSON
  --beside   an EMPTY MySQL (a container, say), where the same is run and the answers are compared;
             or mysql://USER@/path/of/mysqld.sock. The password in MYSQL_PWD
  --html     the same as one page to pass on, which needs nothing else
  --page     drop the files on a page in your browser instead; only this machine can open it

It runs them on a nadb of its own, in a temporary folder on this machine, and removes it.
Exit code: 0 everything given ran, and as in MySQL as far as nadb knows; 1 something must change;
2 not checked; 3 nothing must change, but something runs differently or is not known: read the report.";

/// The files, then the queries: how many of those there were.
fn run_all(c: &mut Check, files: &[PathBuf], start: &str, queries: Option<&str>, db: Option<&str>, source: Option<source::Found>) -> Result<Option<usize>, String> {
    let mut conn = c.open(start)?;
    for (i, f) in files.iter().enumerate() {
        c.script(&mut conn, i, f)?;
    }
    drop(conn);
    if !files.is_empty() {
        c.tables_beside("(after the files)", files.len() - 1)?;
    }
    let logged = match queries {
        Some(q) => {
            // (Databases by the names of the log only if the files made them.)
            let own = db.is_none() && (files.is_empty() || c.db != start);
            let n = c.log(files.len(), Path::new(q), own)?;
            c.tables_beside("(after the queries)", files.len())?;
            Some(n)
        }
        None => None,
    };
    if let Some(s) = source {
        c.source(s)?;
    }
    Ok(logged)
}

/// What `nadb check` was asked for, beside the files.
#[derive(Default)]
pub struct Ask {
    pub queries: Option<String>,
    pub db: Option<String>,
    pub report: Option<String>,
    pub html: Option<String>,
    pub source: Option<String>,
    pub beside: Option<String>,
    pub progress: bool,
}

/// Returns the exit code.
pub fn run(paths: &[String], ask: &Ask) -> i32 {
    // A report that is there already, to be made into a page.
    let done = match (paths, &ask.html) {
        ([p], Some(to)) if p.to_ascii_lowercase().ends_with(".json") => std::fs::read_to_string(p).map_err(|e| format!("{}: {}", p, e)).and_then(|j| write_page(&j, to)).map(|_| 0),
        _ => check(paths, ask),
    };
    match done {
        Ok(code) => code,
        Err(e) => {
            eprintln!("nadb check: {}", e);
            2
        }
    }
}

fn write_page(json: &str, to: &str) -> Result<(), String> {
    let page = crate::check_page::whole(json).ok_or("this is not a report of nadb check (--report FILE.json)")?;
    std::fs::write(to, page).map_err(|e| format!("{}: {}", to, e))
}

/// Ctrl-C and SIGTERM end it, and what it made is removed.
pub fn on_stop() -> &'static AtomicBool {
    extern "C" fn stop(_: i32) {
        STOP.store(true, Ordering::Relaxed);
    }
    extern "C" {
        fn signal(what: i32, to: extern "C" fn(i32)) -> usize;
    }
    // Safety: the handler only sets a flag. (SIGINT, SIGTERM.)
    unsafe {
        signal(2, stop);
        signal(15, stop);
    }
    &STOP
}

fn check(paths: &[String], ask: &Ask) -> Result<i32, String> {
    let (queries, db) = (ask.queries.as_deref(), ask.db.as_deref());
    if paths.is_empty() && queries.is_none() && ask.source.is_none() {
        return Err(USAGE.into());
    }
    let mut files = Vec::new();
    for p in paths {
        files.extend(files_of(p)?);
    }
    if let Some(q) = queries.filter(|q| !Path::new(q).is_file()) {
        return Err(format!("{}: no such file", q));
    }
    let source = ask.source.as_deref().map(source::read).transpose()?;
    on_stop();
    let t0 = Instant::now();
    let names: Vec<String> = files.iter().map(|f| shown(f)).chain(queries.map(|q| shown(Path::new(q)))).collect();
    let start = db.unwrap_or("app").to_string();
    let mut c = Check { node: Scratch::start()?, files: names, findings: Vec::new(), ran: HashMap::new(), made: Vec::new(), missing: HashMap::new(), triggers: Vec::new(), seen: HashMap::new(), total: 0, db: start.clone(), begins: false, beside: None, tables: BTreeMap::new(), source: None, said: ask.progress.then(Instant::now) };
    if let Some(b) = &ask.beside {
        let at = Place::read(b)?;
        let version = beside::empty(&mut at.open()?)?;
        let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        c.beside = Some(Beside { at, version, clock, compared: 0, refused: 0, own: 0, tables: 0, rows: 0, differs: Vec::new(), told: HashMap::new(), made: RefCell::default(), lost: None });
    }
    let done = run_all(&mut c, &files, &start, queries, db, source);
    if let Some(b) = &c.beside {
        // What was made there goes, also when the check was stopped.
        let stopped = STOP.swap(false, Ordering::Relaxed);
        if let Err(e) = b.at.open().and_then(|mut m| beside::clean(&mut m, &b.made.borrow())) {
            eprintln!("nadb check: the databases made on the MySQL beside it are still there: {}", e);
        }
        STOP.store(stopped, Ordering::Relaxed);
    }
    let logged = done?;
    let text = c.report(logged, t0.elapsed());
    print!("{}", text);
    if let Some(j) = &ask.report {
        std::fs::write(j, c.json(logged)).map_err(|e| format!("{}: {}", j, e))?;
    }
    if let Some(h) = &ask.html {
        write_page(&c.json(logged), h)?;
    }
    Ok(if c.findings.iter().any(|f| matches!(f.verdict, Verdict::MustChange | Verdict::Follows)) { 1 } else if c.findings.is_empty() && c.beside.as_ref().is_none_or(|b| b.differs.is_empty()) { 0 } else { 3 })
}

pub(crate) fn many(n: usize, one: &str, more: &str) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{} {}", out, if n == 1 { one } else { more })
}

impl Check {
    fn of(&self, v: Verdict) -> Vec<&Finding> {
        self.findings.iter().filter(|f| f.verdict == v).collect()
    }

    /// What was not looked at, always said.
    fn unseen(&self, logged: Option<usize>) -> Vec<String> {
        let mut out = Vec::new();
        match logged {
            None => out.push("The application's own queries: none were given. Give a query log with --queries.".into()),
            Some(_) => out.push("Queries that are not in the log: a yearly report, an error path, a job that did not run while it was written.".into()),
        }
        out.push(match &self.beside {
            None => "Whether the answers are the same as MySQL's: a statement that runs is a statement that was not refused. Give an empty MySQL with --beside to compare them.".into(),
            Some(b) => format!("Two connections at the same moment: the log was run one statement after the other. {} not compared, as the answer is each server's own (UUID(), RAND(), @@version, information_schema).", many(b.own, "answer was", "answers were")),
        });
        if self.beside.is_some() {
            out.push("AUTO_INCREMENT numbers left out: after an INSERT that is refused or meets a row that is there, MySQL skips numbers and nadb does not. The two were made equal again, or every later id would differ.".into());
        }
        out.push(match &self.source {
            None => "SQL written in the application's source (--source FOLDER), its driver, its load, and accounts and rights.".into(),
            Some(s) => format!("SQL that is in no file: what the application puts together while it runs, and what query builders and ORMs make. Only a query log has it.{} Also its driver, its load, and accounts and rights.", s.left_out()),
        });
        out
    }

    fn verdict(&self) -> String {
        let (must, unknown, differs) = (self.of(Verdict::MustChange).len(), self.of(Verdict::Unknown).len(), self.of(Verdict::Differs).len());
        if must > 0 {
            return format!("It cannot move as it is: {} must change.", many(must, "statement", "statements"));
        }
        let mut but = Vec::new();
        if differs > 0 {
            but.push(format!("{} not do what MySQL does", many(differs, "statement does", "statements do")));
        }
        if let Some(n) = self.beside.as_ref().map(|b| b.differs.len()).filter(|n| *n > 0) {
            but.push(format!("{} differently from the MySQL beside it", many(n, "statement answers", "statements answer")));
        }
        if unknown > 0 {
            but.push(format!("{} not known", many(unknown, "statement is", "statements are")));
        }
        match but.is_empty() {
            true => "Nothing that was given must change.".into(),
            false => format!("Nothing that was given is refused, but {}: read them before you move.", but.join(" and ")),
        }
    }

    fn report(&self, logged: Option<usize>, took: Duration) -> String {
        const SHOWN: usize = 40;
        let mut o = format!("nadb check: {} from {}, run on a nadb of its own in {:.1} s\n\n{}\n", many(self.total, "statement", "statements"), many(self.files.len(), "file", "files"), took.as_secs_f64(), self.verdict());
        for (v, title) in [(Verdict::MustChange, "Must change"), (Verdict::Follows, "Needs one of those"), (Verdict::Differs, "Runs, but not as in MySQL"), (Verdict::Unknown, "Not known")] {
            let list = self.of(v);
            if list.is_empty() {
                continue;
            }
            o += &format!("\n{} ({})\n", title, list.len());
            // One reason, said once.
            let mut told: Vec<(&str, &str, Vec<&Finding>)> = Vec::new();
            for f in &list {
                match told.iter_mut().find(|(w, i, _)| *w == f.why && *i == f.instead) {
                    Some((_, _, l)) => l.push(f),
                    None => told.push((&f.why, &f.instead, vec![f])),
                }
            }
            for (why, instead, l) in told.iter().take(SHOWN) {
                for f in l.iter().take(10) {
                    o += &format!("  {}:{}  {}{}\n", self.files[f.file], f.line, f.what, if f.times > 1 { format!("  ({} times)", f.times) } else { String::new() });
                }
                if l.len() > 10 {
                    o += &format!("  ... and {} more\n", l.len() - 10);
                }
                o += &format!("      {}\n", why);
                if !instead.is_empty() {
                    o += &format!("      -> {}\n", instead);
                }
            }
            if told.len() > SHOWN {
                o += &format!("  ... and {} more reasons; --report FILE.json has them all\n", told.len() - SHOWN);
            }
        }
        if let Some(b) = &self.beside {
            o += &format!("\nBeside MySQL {}\n  {} compared, {} refused by both\n  {} compared whole, {}\n", b.version, many(b.compared, "answer", "answers"), many(b.refused, "statement", "statements"), many(b.tables, "table", "tables"), many(b.rows as usize, "row", "rows"));
            if b.differs.is_empty() {
                o += "  No difference\n";
            } else {
                o += &format!("\nAnswers that differ ({})\n", b.differs.len());
                for d in b.differs.iter().take(SHOWN) {
                    o += &format!("  {}  {}{}\n      {}: nadb {}\n      {}  MySQL {}\n", self.place(d), d.what, if d.times > 1 { format!("  ({} times)", d.times) } else { String::new() }, d.of.kind, d.of.nadb, " ".repeat(d.of.kind.len()), d.of.mysql);
                    if d.of.kind == "order" {
                        o += "      -> Rows that ORDER BY does not tell apart come in any order, in MySQL too: name a unique column last.\n";
                    }
                }
                if b.differs.len() > SHOWN {
                    o += &format!("  ... and {} more; --report FILE.json has them all\n", b.differs.len() - SHOWN);
                }
            }
        }
        let mut ran: Vec<(&String, &usize)> = self.ran.iter().collect();
        ran.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let n: usize = ran.iter().map(|(_, n)| **n).sum();
        o += &format!("\nRan ({})\n", n);
        if n > 0 {
            o += &format!("  {}\n", ran.iter().map(|(v, n)| format!("{} {}", n, v)).collect::<Vec<_>>().join(", "));
        }
        if self.begins {
            o += &format!("\nTransactions\n  The isolation level is {} unless the application sets one, as in MySQL. At SERIALIZABLE a COMMIT can be refused with 1213: run the transaction again.\n", nadb_sql::session::Isolation::default().name());
        }
        if let Some(s) = &self.source {
            o += &format!("\nSource\n  {}\n", s.told());
        }
        o += "\nNot looked at\n";
        for u in self.unseen(logged) {
            o += &format!("  {}\n", u);
        }
        o
    }

    fn place(&self, d: &Other) -> String {
        if d.line == 0 { "A table:".into() } else { format!("{}:{}", self.files[d.file], d.line) }
    }

    fn json(&self, logged: Option<usize>) -> String {
        let q = |s: &str| format!("\"{}\"", crate::server::esc(s));
        let count = |v| self.of(v).len();
        let items: Vec<String> = self
            .findings
            .iter()
            .map(|f| format!("{{\"file\":{},\"line\":{},\"verdict\":\"{}\",\"what\":{},\"why\":{},\"instead\":{},\"times\":{},\"sql\":{}}}", q(&self.files[f.file]), f.line, f.verdict.word(), q(&f.what), q(&f.why), q(&f.instead), f.times, q(&f.sql)))
            .collect();
        let beside = self.beside.as_ref().map_or(String::new(), |b| {
            let list: Vec<String> = b.differs.iter().map(|d| format!("{{\"file\":{},\"line\":{},\"sql\":{},\"kind\":{},\"nadb\":{},\"mysql\":{},\"times\":{}}}", q(&self.files[d.file]), d.line, q(&d.what), q(d.of.kind), q(&d.of.nadb), q(&d.of.mysql), d.times)).collect();
            format!("\"beside\":{{\"version\":{},\"compared\":{},\"refused_by_both\":{},\"not_compared\":{},\"tables\":{},\"rows\":{},\"differs\":[{}]}},", q(&b.version), b.compared, b.refused, b.own, b.tables, b.rows, list.join(","))
        });
        let mut ran: Vec<String> = self.ran.iter().map(|(v, n)| format!("{}:{}", q(v), n)).collect();
        ran.sort();
        format!(
            "{{\"nadb\":{},{}\"statements\":{},\"verdict\":{},\"must_change\":{},\"needs_a_change\":{},\"differs\":{},\"unknown\":{},\"ran\":{{{}}},\"tables\":[{}],{}\"findings\":[{}],\"not_looked_at\":[{}]}}\n",
            q(env!("CARGO_PKG_VERSION")),
            beside,
            self.total,
            q(&self.verdict()),
            count(Verdict::MustChange),
            count(Verdict::Follows),
            count(Verdict::Differs),
            count(Verdict::Unknown),
            ran.join(","),
            self.tables.iter().map(|(t, n)| format!("{{\"name\":{},\"rows\":{}}}", q(t), n)).collect::<Vec<_>>().join(","),
            self.source.as_ref().map_or(String::new(), |s| s.json()),
            items.join(","),
            self.unseen(logged).iter().map(|u| q(u)).collect::<Vec<_>>().join(",")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(sql: &str) -> Vec<(usize, String)> {
        let mut s = Splitter::new(sql.as_bytes());
        std::iter::from_fn(|| s.next().unwrap()).map(|p| (p.line, String::from_utf8(p.text).unwrap())).collect()
    }

    #[test]
    fn a_definer_from_elsewhere_is_left_out() {
        let own = |sql: &str| own_definer(sql.as_bytes(), &words(sql.as_bytes())).map(|t| String::from_utf8(t).unwrap().split_whitespace().collect::<Vec<_>>().join(" "));
        assert_eq!(own("/*!50001 CREATE ALGORITHM=UNDEFINED */ /*!50013 DEFINER=`a`@`%` SQL SECURITY DEFINER */ /*!50001 VIEW `v` AS select 1 */").unwrap(), "/*!50001 CREATE ALGORITHM=UNDEFINED */ /*!50013 SQL SECURITY DEFINER */ /*!50001 VIEW `v` AS select 1 */");
        assert_eq!(own("CREATE DEFINER = 'a'@localhost VIEW v AS SELECT 1").unwrap(), "CREATE VIEW v AS SELECT 1");
        assert_eq!(own("CREATE DEFINER=a VIEW v AS SELECT 1").unwrap(), "CREATE VIEW v AS SELECT 1");
        assert_eq!(own("CREATE DEFINER=CURRENT_USER() VIEW v AS SELECT 1").unwrap(), "CREATE VIEW v AS SELECT 1");
        assert_eq!(own("CREATE VIEW v AS SELECT definer = a FROM t"), None);
        assert_eq!(own("INSERT INTO t VALUES ('DEFINER=a')"), None);
    }

    #[test]
    fn statements_of_a_file() {
        let sql = "-- MySQL dump; no\n/* a; b */ CREATE TABLE t (a INT, -- it's; one\n b TEXT);\nINSERT INTO t VALUES ('a;''b\\';', \"#x\");  # end; \nSELECT 1; SELECT `a;b`\n;\nDELIMITER ;;\n/*!50003 CREATE*/ /*!50003 TRIGGER x BEFORE INSERT ON t FOR EACH ROW BEGIN SET @a=1; SET @b=2; END */;;\nDELIMITER ;\n;;SELECT 2-- 3\n;SELECT 5--6;SELECT 'end'";
        let got = split(sql);
        assert_eq!(got[0], (2, "CREATE TABLE t (a INT, \n b TEXT)".into()));
        assert_eq!(got[1], (4, "INSERT INTO t VALUES ('a;''b\\';', \"#x\")".into()));
        assert_eq!(got[2], (5, "SELECT 1".into()));
        assert_eq!(got[3].1.trim(), "SELECT `a;b`");
        assert_eq!(got[4], (8, "/*!50003 CREATE*/ /*!50003 TRIGGER x BEFORE INSERT ON t FOR EACH ROW BEGIN SET @a=1; SET @b=2; END */".into()));
        assert_eq!(got[5].0, 10);
        assert_eq!(got[6].1, "SELECT 5--6");
        assert_eq!(got[7], (11, "SELECT 'end'".into()));
        assert_eq!(got.len(), 8);
        // A text over several lines, and a last statement without its end.
        assert_eq!(split("INSERT INTO t VALUES ('a\n;\nb');\n\nSELECT 3\n"), vec![(1, "INSERT INTO t VALUES ('a\n;\nb')".into()), (5, "SELECT 3".into())]);
        let mut s = Splitter::new("SELECT '?'; SELECT ?".as_bytes());
        assert_eq!((s.next().unwrap().unwrap().marks, s.next().unwrap().unwrap().marks), (false, true));
    }

    #[test]
    fn a_guard_for_a_later_version_is_passed_over() {
        let sql = "SELECT 1 /*!90705 /* c */ ; DELETE FROM t WHERE b = ?;\n # */ + 2;\nSELECT /*!80000 3; */";
        let mut s = Splitter::new(sql.as_bytes());
        let mut got = Vec::new();
        while let Some(p) = s.next().unwrap() {
            got.push((String::from_utf8(p.text).unwrap(), p.marks));
        }
        assert_eq!(got[0], ("SELECT 1   + 2".into(), false));
        assert_eq!(got[1].0, "SELECT /*!80000 3");
    }

    #[test]
    fn queries_of_a_log() {
        let q = |id, line, t: &str| Logged::Query(id, Piece { line, text: t.into(), marks: false });
        let general = "/usr/sbin/mysqld, Version: 8.0.45 (MySQL). started with:\nTcp port: 3306  Unix socket: /x\nTime                 Id Command    Argument\n2026-12-28T01:02:03.123456Z\t   12 Connect\tweb@host on shop using TCP/IP\n2026-12-28T01:02:03.123456Z\t   12 Query\tSELECT 1,\n  2\n2026-12-28T01:02:04.123456Z\t   13 Init DB\tother\n2026-12-28T01:02:04.123456Z\t   13 Execute\tUPDATE t SET a=1\n2026-12-28T01:02:05.123456Z\t   12 Quit\t\n";
        assert_eq!(read_log(general.as_bytes()).unwrap(), vec![Logged::Uses(12, "shop".into()), q(12, 5, "SELECT 1,\n  2"), Logged::Uses(13, "other".into()), q(13, 8, "UPDATE t SET a=1")]);
        let slow = "/usr/sbin/mysqld, Version: 8.0.45 (MySQL). started with:\nTcp port: 3306  Unix socket: /x\nTime                 Id Command    Argument\n# Time: 2026-12-28T01:02:03Z\n# User@Host: a[a] @ h []  Id: 5\n# Query_time: 1.5  Lock_time: 0\nuse shop;\nSET timestamp=1798329600;\nSELECT 5;\n";
        assert_eq!(read_log(slow.as_bytes()).unwrap(), vec![q(0, 7, "use shop"), q(0, 9, "SELECT 5")]);
    }

    #[test]
    fn no_stale_advice_for_engine_status_or_explain_format() {
        let advice = |sql: &str| {
            let tokens = words(sql.as_bytes());
            differs(&shape(&tokens), &tokens, false)
        };
        assert_eq!(advice("SET SESSION explain_format='TRADITIONAL'"), None);
        assert_eq!(advice("SET explain_format=DEFAULT"), None);
        assert_eq!(advice("SHOW ENGINE INNODB STATUS"), None);
        assert!(advice("SHOW STATUS").is_some());
    }

    #[test]
    fn what_a_statement_is() {
        let s = |sql: &str| shape(&words(sql.as_bytes()));
        let t = s("/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`%`*/ /*!50003 TRIGGER `Stock` AFTER INSERT ON `shop`.`orders` FOR EACH ROW SET @a=1 */");
        assert_eq!((t.verb.as_str(), t.name.as_str(), t.on.as_str()), ("CREATE TRIGGER", "stock", "AFTER INSERT on orders"));
        assert_eq!(t.told(b""), "CREATE TRIGGER stock (AFTER INSERT on orders)");
        assert_eq!(s("CREATE TEMPORARY TABLE IF NOT EXISTS a.B (id INT)"), Shape { verb: "CREATE TEMPORARY TABLE".into(), name: "b".into(), on: String::new(), db: Some("a".into()) });
        assert_eq!(t.db.as_deref(), Some("shop"));
        assert_eq!(s("UPDATE t SET v = v + ? WHERE id = ?").name, "t");
        assert_eq!(alike(b"UPDATE t SET v = ? WHERE id = ?"), alike(b"UPDATE t SET v = -5 WHERE id = 7"));
        let off = |sql: &str| sets_off(sql.as_bytes(), &s(sql), "d").into_iter().map(|(v, t)| format!("{} {}", v, t)).collect::<Vec<_>>().join(", ");
        assert_eq!(off("INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = 2"), "INSERT d.t, UPDATE d.t");
        assert_eq!(off("REPLACE INTO E.T VALUES (1)"), "INSERT e.t, DELETE e.t");
        assert_eq!(off("UPDATE a JOIN x.b c ON c.id = a.id SET c.v = 1"), "UPDATE x.b");
        assert_eq!(off("DELETE FROM a WHERE id = 1"), "DELETE d.a");
        assert_eq!(s("INSERT IGNORE INTO `t` VALUES (1)").name, "t");
        assert_eq!(alike(b"SELECT a FROM t WHERE id IN (1, 2, 3) AND b = 'x'"), alike(b"select a from t where id in (4) and b = 'y'"));
        assert_eq!(alike(b"INSERT INTO t VALUES (1,'a'),(2,'b')"), alike(b"INSERT INTO t VALUES (3,'c')"));
        let w = without_refused(b"CREATE TABLE `t` (`id` int, n text, `at` point NOT NULL /*!80003 SRID 0 */, PRIMARY KEY (`id`), FULLTEXT KEY `f` (`n`), SPATIAL KEY (`at`)) ENGINE=InnoDB /*!50100 PARTITION BY HASH (id) PARTITIONS 4 */").unwrap();
        assert_eq!(w, "CREATE TABLE `t` ( `id` int, n text, `at` LONGBLOB NOT NULL, PRIMARY KEY ( `id` ) ) ENGINE = InnoDB");
        assert_eq!(without_refused(b"CREATE TABLE t (id INT)"), None);
        let d = |sql: &str| differs(&s(sql), &words(sql.as_bytes()), false).is_some();
        assert!(d("SET SESSION tmp_table_size = 9") && d("SET a_b=1") && d("LOCK TABLES t WRITE") && d("CREATE TABLE t (id INT) ENGINE=MEMORY"));
        assert!(!d("CREATE TABLE t (id INT, engine INT) ENGINE=InnoDB") && !d("ALTER TABLE t ADD engine INT") && !d("CREATE TABLE engine (id INT)") && d("CREATE TABLE t (engine INT) ENGINE MEMORY"));
        assert!(!d("SET max_execution_time = 9") && !d("SET SESSION group_concat_max_len = 9") && !d("SET NAMES utf8mb4") && !d("SET @x = 1, time_zone = '+00:00'") && !d("SET @@session.sql_mode = ''") && !d("CREATE TABLE t (id INT) ENGINE=InnoDB") && !d("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED"));
    }
}
