//! `nadb check --beside`: the same statements on a MySQL, the answers
//! compared (M6.2).
//!
//! The MySQL must be an empty one: the check runs a whole dump there, and on
//! a server in use that would drop and overwrite tables. It is refused if it
//! has any table, before anything is run, and what the check made is dropped
//! at the end.

use std::collections::BTreeSet;

use nadb_sql::lexer::{tokenize, Tok, Token};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use nadb_sql::hashfn::{sha1, sha256};

/// One connection: a socket, and what MySQL last said on it.
pub struct Conn {
    io: Box<dyn Stream>,
    pub reply: Reply,
    /// A transaction is open there (it says so itself).
    pub in_tx: bool,
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// What a server answered, as far as it is compared.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub error: Option<(u16, String)>,
    pub changed: u64,
    pub columns: Vec<Column>,
    /// The first rows; `count` and `sums` are of all.
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    pub count: u64,
    /// The rows' hashes, added up (whatever their order) and in order.
    pub sums: (u64, u64),
    kept: usize,
    is_rows: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    pub class: Class,
}

/// What a driver makes of a column's values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Class {
    Whole,
    Decimal,
    Double,
    Date,
    Time,
    Json,
    Bytes,
    Text,
}

impl Class {
    fn name(self) -> &'static str {
        match self {
            Class::Whole => "a whole number",
            Class::Decimal => "a decimal",
            Class::Double => "a double",
            Class::Date => "a date",
            Class::Time => "a time",
            Class::Json => "JSON",
            Class::Bytes => "bytes",
            Class::Text => "text",
        }
    }
}

/// Rows held of one answer, to show where they differ.
const ROWS: usize = 5000;
const BYTES: usize = 8 << 20;

fn number(b: &[u8], at: &mut usize) -> Option<u64> {
    let first = *b.get(*at)?;
    *at += 1;
    let n = match first {
        0..=250 => return Some(first as u64),
        0xFC => 2,
        0xFD => 3,
        0xFE => 8,
        _ => return None,
    };
    let v = b.get(*at..*at + n)?.iter().rev().fold(0, |a, x| a << 8 | *x as u64);
    *at += n;
    Some(v)
}

fn text<'a>(b: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let n = number(b, at)? as usize;
    let v = b.get(*at..at.checked_add(n)?)?;
    *at += n;
    Some(v)
}

fn column(p: &[u8]) -> Option<Column> {
    let mut at = 0;
    for _ in 0..4 {
        text(p, &mut at)?;
    }
    let name = String::from_utf8_lossy(text(p, &mut at)?).into_owned();
    text(p, &mut at)?;
    let f = p.get(at + 1..at + 1 + 10)?;
    let (charset, kind) = (u16::from_le_bytes([f[0], f[1]]), f[6]);
    let class = match kind {
        1 | 2 | 3 | 8 | 9 | 13 | 16 => Class::Whole,
        0 | 246 => Class::Decimal,
        4 | 5 => Class::Double,
        7 | 10 | 12 => Class::Date,
        11 => Class::Time,
        245 => Class::Json,
        _ if charset == 63 => Class::Bytes,
        _ => Class::Text,
    };
    Some(Column { name, class })
}

impl Reply {
    /// The first row's value `i` as text.
    pub fn text(&self, i: usize) -> String {
        self.rows.first().and_then(|r| r.get(i)?.as_ref()).map_or(String::new(), |v| String::from_utf8_lossy(v).into_owned())
    }

    /// Take one row in.
    fn row(&mut self, p: &[u8]) -> Option<()> {
        let mut at = 0;
        let mut row = Vec::with_capacity(self.columns.len());
        for _ in 0..self.columns.len() {
            row.push(if p.get(at) == Some(&0xFB) {
                at += 1;
                None
            } else {
                Some(text(p, &mut at)?.to_vec())
            });
        }
        let mut b = Vec::with_capacity(p.len() + row.len());
        for (v, c) in row.iter().zip(&self.columns) {
            match v {
                None => b.push(0),
                Some(v) => {
                    // (A double's last digits are the server's own business.)
                    let v = match (c.class, std::str::from_utf8(v).ok().and_then(|t| t.parse::<f64>().ok())) {
                        (Class::Double, Some(f)) => format!("{:.9e}", f).into_bytes(),
                        _ => v.clone(),
                    };
                    b.push(1);
                    b.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    b.extend_from_slice(&v);
                }
            }
        }
        let h = std::hash::Hasher::finish(&{
            let mut h = std::hash::DefaultHasher::new();
            std::hash::Hasher::write(&mut h, &b);
            h
        });
        self.sums = (self.sums.0.wrapping_add(h.wrapping_mul(h | 1)), (self.sums.1 ^ h).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(23));
        self.count += 1;
        if self.rows.len() < ROWS && self.kept < BYTES {
            self.kept += p.len();
            self.rows.push(row);
        }
        Some(())
    }
}

/// Read an answer to its end from `packet`, which gives the next one.
pub fn answer(packet: &mut dyn FnMut() -> std::io::Result<Vec<u8>>, in_tx: &mut bool) -> std::io::Result<Reply> {
    let broken = || std::io::Error::other("an answer that cannot be read");
    let mut out = Reply::default();
    let error = |p: &[u8]| (u16::from_le_bytes([p[1], p[2]]), String::from_utf8_lossy(p.get(9..).unwrap_or(&[])).into_owned());
    let eof = |p: &[u8]| p.first() == Some(&0xFE) && p.len() < 9;
    let first = packet()?;
    match first.first() {
        None => return Err(broken()),
        Some(0xFF) => out.error = Some(error(&first)),
        Some(0) => {
            let mut at = 1;
            out.changed = number(&first, &mut at).ok_or_else(broken)?;
            number(&first, &mut at).ok_or_else(broken)?;
            *in_tx = first.get(at).is_some_and(|s| s & 1 != 0);
        }
        Some(_) => {
            out.is_rows = true;
            let n = number(&first, &mut 0).ok_or_else(broken)?;
            for _ in 0..n {
                out.columns.push(column(&packet()?).ok_or_else(broken)?);
            }
            packet()?; // the end of the columns
            loop {
                let p = packet()?;
                if p.first() == Some(&0xFF) {
                    out.error = Some(error(&p));
                    break;
                }
                if eof(&p) {
                    *in_tx = p.get(3).is_some_and(|s| s & 1 != 0);
                    break;
                }
                out.row(&p).ok_or_else(broken)?;
            }
        }
    }
    Ok(out)
}

/// Where the MySQL is: `mysql://USER@HOST:PORT` or a socket's path.
#[derive(Clone, Debug)]
pub struct Place {
    user: String,
    at: String,
    password: String,
}

impl Place {
    pub fn read(s: &str) -> Result<Place, String> {
        let usage = "--beside takes mysql://USER@HOST:PORT or mysql://USER@/path/of/mysqld.sock; the password in MYSQL_PWD";
        let rest = s.strip_prefix("mysql://").ok_or(usage)?;
        let (user, at) = rest.split_once('@').ok_or(usage)?;
        if user.contains(':') {
            return Err("a password on a command line can be read by every user of the machine: put it in MYSQL_PWD".into());
        }
        let at = if at.starts_with('/') || at.contains(':') { at.trim_end_matches('/').to_string() } else { format!("{}:3306", at.trim_end_matches('/')) };
        if user.is_empty() || at.is_empty() || user.contains('\0') {
            return Err(usage.into());
        }
        Ok(Place { user: user.into(), at, password: std::env::var("MYSQL_PWD").unwrap_or_default() })
    }

    pub fn open(&self) -> Result<Conn, String> {
        let bad = |e: std::io::Error| format!("the MySQL at {}: {}", self.at, e);
        let wait = Some(Duration::from_millis(200));
        let (io, socket): (Box<dyn Stream>, bool) = if self.at.starts_with('/') {
            let s = std::os::unix::net::UnixStream::connect(&self.at).map_err(bad)?;
            s.set_read_timeout(wait).map_err(bad)?;
            (Box::new(s), true)
        } else {
            let s = std::net::TcpStream::connect(&self.at).map_err(bad)?;
            s.set_read_timeout(wait).map_err(bad)?;
            s.set_nodelay(true).map_err(bad)?;
            (Box::new(s), false)
        };
        let mut c = Conn { io, reply: Reply::default(), in_tx: false };
        c.login(self, socket).map_err(bad)?;
        Ok(c)
    }
}

impl Conn {
    fn write(&mut self, seq: u8, p: &[u8]) -> std::io::Result<()> {
        crate::check::packets(&mut self.io, seq, p)
    }

    /// A packet and its number.
    fn read(&mut self, until: Instant) -> std::io::Result<(u8, Vec<u8>)> {
        crate::check::packet(&mut self.io, until)
    }

    fn login(&mut self, to: &Place, socket: bool) -> std::io::Result<()> {
        let until = Instant::now() + Duration::from_secs(20);
        let other = |s: &str| std::io::Error::other(s.to_string());
        let (_, hello) = self.read(until)?;
        if hello.first() != Some(&10) {
            return Err(other(&String::from_utf8_lossy(hello.get(3..).unwrap_or(b"no greeting"))));
        }
        let end = hello.iter().skip(1).position(|b| *b == 0).ok_or_else(|| other("no greeting"))? + 1;
        // The scramble comes in two parts, then the name of the method.
        let (a, b) = (hello.get(end + 5..end + 13), hello.get(end + 32..end + 44));
        let (Some(a), Some(b)) = (a, b) else { return Err(other("a greeting too short to be a MySQL's")) };
        let mut salt = [a, b].concat();
        let method = |p: &[u8]| String::from_utf8_lossy(p.split(|b| *b == 0).next().unwrap_or(&[])).into_owned();
        let mut how = method(hello.get(end + 45..).unwrap_or(&[]));
        // Protocol 4.1, long password, found rows not, transactions, plugins.
        let flags: u32 = 0x1 | 0x200 | 0x2000 | 0x8000 | 0x8_0000;
        let mut p = flags.to_le_bytes().to_vec();
        p.extend_from_slice(&(64u32 << 20).to_le_bytes());
        p.push(255); // utf8mb4_0900_ai_ci
        p.extend_from_slice(&[0; 23]);
        p.extend_from_slice(to.user.as_bytes());
        p.push(0);
        let proof = proof(&how, &to.password, &salt).unwrap_or_default();
        p.push(proof.len() as u8);
        p.extend_from_slice(&proof);
        p.extend_from_slice(how.as_bytes());
        p.push(0);
        self.write(1, &p)?;
        loop {
            let (n, p) = self.read(until)?;
            let n = n.wrapping_add(1);
            match (p.first(), p.get(1)) {
                (Some(0), _) => return Ok(()),
                (Some(0xFF), _) => return Err(other(&String::from_utf8_lossy(p.get(9..).unwrap_or(&[])))),
                (Some(0xFE), _) => {
                    how = method(&p[1..]);
                    let rest = p.get(how.len() + 2..).unwrap_or(&[]);
                    salt = rest[..rest.len().min(20)].to_vec();
                    let proof = self::proof(&how, &to.password, &salt).ok_or_else(|| other(&format!("the account logs in by {}, which this does not know", how)))?;
                    self.write(n, &proof)?;
                }
                (Some(1), Some(3)) => {} // its cache knew the password; OK follows
                (Some(1), Some(4)) if socket => self.write(n, &[to.password.as_bytes(), &[0]].concat())?,
                (Some(1), Some(4)) => {
                    self.write(n, &[2])?;
                    let (n, key) = self.read(until)?;
                    let sealed = rsa::seal(key.get(1..).unwrap_or(&[]), &to.password, &salt).ok_or_else(|| other("its public key cannot be read"))?;
                    self.write(n.wrapping_add(1), &sealed)?;
                }
                _ => return Err(other("a login this does not know")),
            }
        }
    }

    pub fn run(&mut self, command: u8, sql: &[u8], wait: Duration) -> std::io::Result<()> {
        self.write(0, &[&[command], sql].concat())?;
        let until = Instant::now() + wait;
        let Conn { io, in_tx, .. } = self;
        let mut next = || crate::check::packet(io, until).map(|p| p.1);
        if command == 0x16 {
            // PREPARE: only whether it can be; then forgotten.
            let first = next()?;
            self.reply = Reply::default();
            if first.first() == Some(&0xFF) {
                self.reply.error = Some((u16::from_le_bytes([first[1], first[2]]), String::from_utf8_lossy(first.get(9..).unwrap_or(&[])).into_owned()));
                return Ok(());
            }
            for n in [u16::from_le_bytes([first[7], first[8]]), u16::from_le_bytes([first[5], first[6]])] {
                for _ in 0..if n > 0 { n as usize + 1 } else { 0 } {
                    next()?;
                }
            }
            return self.write(0, &[&[0x19], &first[1..5]].concat());
        }
        self.reply = answer(&mut next, in_tx)?;
        Ok(())
    }

    fn list(&mut self, sql: &str) -> Result<Vec<Vec<String>>, String> {
        self.run(3, sql.as_bytes(), Duration::from_secs(60)).map_err(|e| e.to_string())?;
        if let Some((code, e)) = &self.reply.error {
            return Err(format!("{} ({})", e, code));
        }
        Ok(self.reply.rows.iter().map(|r| r.iter().map(|v| v.as_deref().map_or(String::new(), |v| String::from_utf8_lossy(v).into_owned())).collect()).collect())
    }
}

/// What proves the password under a login method; None: not one it knows.
fn proof(how: &str, password: &str, salt: &[u8]) -> Option<Vec<u8>> {
    if !matches!(how, "caching_sha2_password" | "mysql_native_password") {
        return None;
    }
    if password.is_empty() {
        return Some(Vec::new());
    }
    let xor = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a ^ b).collect::<Vec<u8>>();
    Some(if how == "mysql_native_password" {
        let once = sha1(password.as_bytes());
        xor(&once, &sha1(&[salt, &sha1(&once)[..]].concat()))
    } else {
        let once = sha256(password.as_bytes());
        xor(&once, &sha256(&[&sha256(&once)[..], salt].concat()))
    })
}

/// The one use of RSA here: a password sealed with the server's public key,
/// as caching_sha2_password wants it over a connection that is not
/// encrypted. (OAEP with SHA-1; the exponent is small, so plain
/// multiplication does. Nothing secret decides what it does in which order
/// but the message itself, on a machine of our own.)
mod rsa {
    use super::sha1;

    /// Numbers as 32-bit digits, the lowest first.
    type Big = Vec<u32>;

    fn big(b: &[u8]) -> Big {
        b.rchunks(4).map(|c| c.iter().fold(0, |a, x| a << 8 | *x as u32)).collect()
    }

    fn less(a: &[u32], b: &[u32]) -> bool {
        a.iter().rev().cmp(b.iter().rev()) == std::cmp::Ordering::Less
    }

    /// a * b modulo m, all of m's length: a bit of b at a time.
    fn times(a: &Big, b: &Big, m: &Big) -> Big {
        let mut out = vec![0u32; m.len()];
        let twice = |x: &mut Big, add: Option<&Big>| {
            let mut carry = 0u64;
            for i in 0..x.len() {
                let v = match add {
                    Some(a) => x[i] as u64 + a[i] as u64,
                    None => (x[i] as u64) << 1,
                } + carry;
                x[i] = v as u32;
                carry = v >> 32;
            }
            if carry != 0 || !less(x, m) {
                let mut borrow = 0i64;
                for i in 0..x.len() {
                    let v = x[i] as i64 - m[i] as i64 + borrow;
                    x[i] = v as u32;
                    borrow = v >> 32;
                }
            }
        };
        for i in (0..b.len() * 32).rev() {
            twice(&mut out, None);
            if b[i / 32] >> (i % 32) & 1 == 1 {
                twice(&mut out, Some(a));
            }
        }
        out
    }

    /// The modulus and exponent of a public key in PEM.
    fn key(pem: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let text = std::str::from_utf8(pem).ok()?;
        let body: String = text.lines().filter(|l| !l.starts_with("-----")).map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\0')).collect();
        let mut der = Vec::new();
        for c in body.as_bytes().chunks(4) {
            let v = c.iter().map(|b| b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".iter().position(|x| x == b)).collect::<Vec<_>>();
            let n = v.iter().take_while(|x| x.is_some()).count();
            let bits = v.iter().fold(0u32, |a, x| a << 6 | x.unwrap_or(0) as u32) << (6 * (4 - c.len()));
            der.extend_from_slice(&bits.to_be_bytes()[1..].get(..n.checked_sub(1)?)?);
        }
        // SEQUENCE { algorithm, BIT STRING { SEQUENCE { n, e } } }
        fn part<'a>(b: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
            let (t, l, rest) = (*b.first()?, *b.get(1)? as usize, b.get(2..)?);
            let (n, rest) = if l < 128 { (l, rest) } else { (rest.get(..l - 128)?.iter().fold(0usize, |a, x| a << 8 | *x as usize), &rest[l - 128..]) };
            *b = rest.get(n..)?;
            (t == tag).then_some(&rest[..n])
        }
        let mut b = &der[..];
        let mut all = part(&mut b, 0x30)?;
        part(&mut all, 0x30)?;
        let mut bits = part(&mut all, 3)?.get(1..)?;
        let mut two = part(&mut bits, 0x30)?;
        let plain = |v: &[u8]| v.iter().copied().skip_while(|x| *x == 0).collect::<Vec<u8>>();
        Some((plain(part(&mut two, 2)?), plain(part(&mut two, 2)?)))
    }

    fn mask(seed: &[u8], n: usize) -> Vec<u8> {
        (0u32..).flat_map(|i| sha1(&[seed, &i.to_be_bytes()].concat())).take(n).collect()
    }

    pub fn seal(pem: &[u8], password: &str, salt: &[u8]) -> Option<Vec<u8>> {
        let (n, e) = key(pem)?;
        let msg: Vec<u8> = password.bytes().chain([0]).enumerate().map(|(i, b)| b ^ salt[i % salt.len()]).collect();
        let mut seed = [0u8; 20];
        std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").ok()?, &mut seed).ok()?;
        // 0, seed, and in its block: the hash of nothing, zeros, 1, the message.
        let len = n.len().checked_sub(21)?;
        let zeros = len.checked_sub(20 + 1 + msg.len())?;
        let mut block = [&sha1(b"")[..], &vec![0; zeros], &[1], &msg].concat();
        block.iter_mut().zip(mask(&seed, len)).for_each(|(b, m)| *b ^= m);
        seed.iter_mut().zip(mask(&block, 20)).for_each(|(b, m)| *b ^= m);
        let m = big(&n);
        let mut x = big(&[&[0], &seed[..], &block].concat());
        x.resize(m.len(), 0);
        let e = big(&e);
        let mut r = vec![0u32; m.len()];
        r[0] = 1;
        for i in (0..e.len() * 32).rev() {
            r = times(&r.clone(), &r, &m);
            if e[i / 32] >> (i % 32) & 1 == 1 {
                r = times(&r, &x, &m);
            }
        }
        let bytes: Vec<u8> = r.iter().rev().flat_map(|d| d.to_be_bytes()).collect();
        Some(bytes[bytes.len() - n.len()..].to_vec())
    }

    #[cfg(test)]
    #[test]
    fn multiplies_by_hand() {
        // 2^64 - 59 is a prime; 3^(p-1) = 1 there.
        let m = big(&(u64::MAX - 58).to_be_bytes());
        let (mut r, mut x, mut e) = (vec![1, 0], vec![3, 0], u64::MAX - 59);
        while e > 0 {
            if e & 1 == 1 {
                r = times(&r, &x, &m);
            }
            x = times(&x.clone(), &x, &m);
            e >>= 1;
        }
        assert_eq!(r, [1, 0]);
    }
}

/// An answer that is not MySQL's.
#[derive(Clone, Debug, PartialEq)]
pub struct Differs {
    pub kind: &'static str,
    pub nadb: String,
    pub mysql: String,
}

/// How a value is shown.
fn shown(v: &Option<Vec<u8>>, class: Class) -> String {
    let Some(v) = v else { return "NULL".into() };
    let t = match std::str::from_utf8(v) {
        Ok(t) if class != Class::Bytes => t.to_string(),
        _ => format!("0x{}", v.iter().take(40).map(|b| format!("{:02X}", b)).collect::<String>()),
    };
    let cut: String = t.chars().take(60).collect();
    let cut = if cut.len() < t.len() { cut + "..." } else { cut };
    if matches!(class, Class::Whole | Class::Decimal | Class::Double) { cut } else { format!("'{}'", cut) }
}

fn same_value(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>, class: Class) -> bool {
    if a == b {
        return true;
    }
    let f = |v: &Option<Vec<u8>>| v.as_ref().and_then(|v| std::str::from_utf8(v).ok()).and_then(|t| t.parse::<f64>().ok());
    match (class, f(a), f(b)) {
        (Class::Double, Some(x), Some(y)) => (x - y).abs() <= 1e-9 * x.abs().max(y.abs()),
        _ => false,
    }
}

/// What differs between the two answers, if anything does.
pub fn compare(ours: &Reply, theirs: &Reply) -> Option<Differs> {
    let d = |kind, nadb: String, mysql: String| Some(Differs { kind, nadb, mysql });
    let said = |r: &Reply| match &r.error {
        Some((code, e)) => format!("refused: {} ({})", e, code),
        None if r.is_rows => crate::check::many(r.count as usize, "row", "rows"),
        None => format!("{} changed", crate::check::many(r.changed as usize, "row", "rows")),
    };
    match (&ours.error, &theirs.error) {
        (Some(a), Some(b)) if a.0 == b.0 => return None,
        (Some(_), Some(_)) => return d("error code", said(ours), said(theirs)),
        (None, Some(_)) => return d("MySQL refuses it", said(ours), said(theirs)),
        (Some(_), None) => return d("refused", said(ours), said(theirs)),
        _ => {}
    }
    if ours.is_rows != theirs.is_rows || ours.columns.len() != theirs.columns.len() {
        return d("columns", many_columns(ours), many_columns(theirs));
    }
    if !ours.is_rows {
        return if ours.changed == theirs.changed { None } else { d("rows changed", said(ours), said(theirs)) };
    }
    if ours.count != theirs.count {
        return d("rows", said(ours), said(theirs));
    }
    let same = |a: &[Option<Vec<u8>>], b: &[Option<Vec<u8>>]| a.iter().zip(b).zip(&theirs.columns).all(|((x, y), c)| same_value(x, y, c.class));
    let row = |r: &[Option<Vec<u8>>], of: &Reply| {
        let cells: Vec<String> = r.iter().zip(&of.columns).take(12).map(|(v, c)| shown(v, c.class)).collect();
        format!("({}{})", cells.join(", "), if r.len() > 12 { ", ..." } else { "" })
    };
    let whole = ours.rows.len() as u64 == ours.count && theirs.rows.len() as u64 == theirs.count;
    if whole {
        if let Some(i) = (0..ours.rows.len()).find(|&i| !same(&ours.rows[i], &theirs.rows[i])) {
            // The same rows in another order? (Doubles by their first digits.)
            if ours.sums.0 == theirs.sums.0 {
                return d("order", format!("row {} is {}", i + 1, row(&ours.rows[i], ours)), format!("row {} is {}", i + 1, row(&theirs.rows[i], theirs)));
            }
            // A row that the other does not have says more than row i.
            let mut count: HashMap<&Vec<Option<Vec<u8>>>, i64> = HashMap::new();
            ours.rows.iter().for_each(|r| *count.entry(r).or_default() += 1);
            theirs.rows.iter().for_each(|r| *count.entry(r).or_default() -= 1);
            let a = ours.rows.iter().find(|r| count[r] > 0).unwrap_or(&ours.rows[i]);
            let b = theirs.rows.iter().find(|r| count[r] < 0).unwrap_or(&theirs.rows[i]);
            return d("values", format!("has the row {}", row(a, ours)), format!("has the row {}", row(b, theirs)));
        }
    } else if ours.sums.1 != theirs.sums.1 {
        let kind = if ours.sums.0 == theirs.sums.0 { "order" } else { "values" };
        let first = ours.rows.iter().zip(&theirs.rows).position(|(a, b)| !same(a, b));
        let at = |r: &Reply| first.map_or(format!("{}; they differ after the first {}", said(r), r.rows.len()), |i| format!("row {} is {}", i + 1, row(&r.rows[i], r)));
        return d(kind, at(ours), at(theirs));
    }
    for (a, b) in ours.columns.iter().zip(&theirs.columns) {
        if a.class != b.class {
            return d("type", format!("column {} is {}", a.name, a.class.name()), format!("column {} is {}", b.name, b.class.name()));
        }
        if a.name != b.name {
            return d("column name", a.name.clone(), b.name.clone());
        }
    }
    None
}

fn many_columns(r: &Reply) -> String {
    if r.is_rows { crate::check::many(r.columns.len(), "column", "columns") } else { "no rows, a change".into() }
}

/// The databases that are there before anything is run: none but its own.
pub fn empty(c: &mut Conn) -> Result<String, String> {
    let own = "('mysql', 'information_schema', 'performance_schema', 'sys')";
    let tables = c.list(&format!("SELECT TABLE_SCHEMA, COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA NOT IN {} GROUP BY 1 ORDER BY 1 LIMIT 5", own))?;
    if let Some(t) = tables.first() {
        return Err(format!(
            "that MySQL is not empty: it has {} in database {}. The check runs your files there, and they may drop or change what they name. Give it a MySQL of its own, for example a container, and nothing else",
            crate::check::many(t[1].parse().unwrap_or(1), "table", "tables"),
            t[0]
        ));
    }
    let dbs = c.list(&format!("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME NOT IN {} LIMIT 1", own))?;
    if let Some(d) = dbs.first() {
        return Err(format!("that MySQL has a database already ({}, without a table): drop it, or give a new MySQL. The check drops the databases it made, and must not take another's", d[0]));
    }
    Ok(c.list("SELECT VERSION()")?.first().map_or(String::new(), |r| r[0].clone()))
}

/// The tables there now, as `database`, `table`.
pub fn tables(c: &mut Conn, made: &BTreeSet<String>) -> Result<Vec<(String, String)>, String> {
    let l = c.list("SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE' AND TABLE_SCHEMA NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys') ORDER BY 1, 2")?;
    Ok(l.into_iter().map(|r| (r[0].clone(), r[1].clone())).filter(|t| made.contains(&t.0)).collect())
}

/// May the check make database `name` there? One that is there and that it
/// did not make came from somebody else since it began.
pub fn may_make(c: &mut Conn, name: &str, made: &BTreeSet<String>) -> Result<bool, String> {
    let there = c.list("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA")?;
    Ok(made.contains(name) || !there.iter().any(|d| d[0].eq_ignore_ascii_case(name)))
}

/// Drop the databases the check made, and only those.
pub fn clean(c: &mut Conn, made: &BTreeSet<String>) -> Result<(), String> {
    c.list("SET FOREIGN_KEY_CHECKS = 0")?;
    for d in made {
        c.list(&format!("DROP DATABASE IF EXISTS `{}`", d.replace('`', "``")))?;
    }
    Ok(())
}

/// After an INSERT that was refused, or met a row that was there, MySQL has
/// used up numbers and nadb has not: every id from there on would differ.
/// Take nadb's next number for MySQL's too. (Not during a transaction: an
/// ALTER would end it.)
pub fn same_counter(c: &mut Conn, table: &str, next: Option<u64>) {
    if let (Some(n), false) = (next, c.in_tx) {
        let _ = c.run(3, format!("ALTER TABLE {} AUTO_INCREMENT = {}", table, n).as_bytes(), Duration::from_secs(20));
    }
}

/// The statement with its strings and comments blanked: 'RAND()' asks for
/// nothing.
fn bare(sql: &str) -> Option<String> {
    let mut out = vec![b' '; sql.len()];
    for t in tokenize(sql).ok()? {
        if !matches!(t.tok, Tok::Str(_) | Tok::End) {
            out.get_mut(t.start..t.end)?.copy_from_slice(sql.as_bytes().get(t.start..t.end)?);
        }
    }
    String::from_utf8(out).ok()
}

/// What never goes to the MySQL beside it, whatever the statement: its files,
/// other servers, and its own databases.
pub fn is_off_limits(toks: &[Token]) -> bool {
    let name = |t: Option<&Token>| match t.map(|t| &t.tok) {
        Some(Tok::Word(w) | Tok::Quoted(w)) => w.to_ascii_uppercase(),
        _ => String::new(),
    };
    toks.iter().enumerate().any(|(i, t)| match name(Some(t)).as_str() {
        "OUTFILE" | "DUMPFILE" | "INFILE" | "LOAD_FILE" | "FEDERATED" | "DIRECTORY" | "TABLESPACE" | "CONNECTION" => matches!(t.tok, Tok::Word(_)),
        "MYSQL" | "SYS" | "PERFORMANCE_SCHEMA" => matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Sym("."))) || i > 0 && matches!(name(toks.get(i - 1)).as_str(), "USE" | "DATABASE" | "SCHEMA" | "EXISTS"),
        _ => false,
    })
}

/// Words that ask what differs between any two servers, or two moments.
pub fn is_its_own(sql: &[u8]) -> bool {
    let t = String::from_utf8_lossy(&sql[..sql.len().min(64 << 10)]);
    let t = bare(&t).unwrap_or(t.into_owned()).to_ascii_lowercase();
    let call = ["rand", "uuid", "uuid_short", "connection_id", "version", "user", "current_user", "session_user", "system_user", "sysdate", "random_bytes", "sleep", "benchmark"];
    t.contains("@@")
        || ["information_schema", "performance_schema", "mysql.", "sys."].iter().any(|w| t.match_indices(w).any(|(i, _)| i == 0 || !t.as_bytes()[i - 1].is_ascii_alphanumeric() && t.as_bytes()[i - 1] != b'_'))
        || call.iter().any(|w| {
            t.match_indices(w).any(|(i, _)| {
                let before = i == 0 || !(t.as_bytes()[i - 1].is_ascii_alphanumeric() || b"_`.@".contains(&t.as_bytes()[i - 1]));
                before && t[i + w.len()..].trim_start().starts_with('(')
            })
        })
        || t.contains("current_user")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(class: Class, vals: &[&str]) -> Reply {
        let mut r = Reply { columns: vec![Column { name: "a".into(), class }], is_rows: true, ..Reply::default() };
        for v in vals {
            r.row(&[&[v.len() as u8], v.as_bytes()].concat()).unwrap();
        }
        r
    }

    #[test]
    fn what_differs() {
        let kind = |a: &Reply, b: &Reply| compare(a, b).map(|d| d.kind);
        let (one, two) = (rows(Class::Whole, &["1", "2"]), rows(Class::Whole, &["2", "1"]));
        assert_eq!(kind(&one, &one), None);
        assert_eq!(kind(&one, &two), Some("order"));
        assert_eq!(kind(&one, &rows(Class::Whole, &["1"])), Some("rows"));
        let d = compare(&rows(Class::Whole, &["1", "2", "3"]), &rows(Class::Whole, &["3", "1", "4"])).unwrap();
        assert_eq!((d.kind, d.nadb.as_str(), d.mysql.as_str()), ("values", "has the row (2)", "has the row (4)"));
        assert_eq!(kind(&rows(Class::Text, &["1", "2"]), &one), Some("type"));
        assert_eq!(kind(&rows(Class::Double, &["0.30000000000000004"]), &rows(Class::Double, &["0.3"])), None);
        assert_eq!(kind(&rows(Class::Decimal, &["0.30"]), &rows(Class::Decimal, &["0.3"])), Some("values"));
        // One row twice is not two rows once, in whatever order.
        assert_eq!(kind(&rows(Class::Whole, &["1", "1", "2"]), &rows(Class::Whole, &["1", "2", "2"])), Some("values"));
        let no = |code| Reply { error: Some((code, "no".into())), ..Reply::default() };
        assert_eq!((kind(&no(1062), &no(1062)), kind(&no(1062), &no(1048)), kind(&one, &no(1055))), (None, Some("error code"), Some("MySQL refuses it")));
    }

    #[test]
    fn a_place_and_what_is_a_servers_own() {
        assert!(Place::read("mysql://root:secret@h:1").unwrap_err().contains("MYSQL_PWD"));
        assert!(Place::read("root@h").is_err() && Place::read("mysql://root@h").is_ok_and(|p| p.at == "h:3306"));
        assert!(Place::read("mysql://root@/run/m.sock").is_ok_and(|p| p.at == "/run/m.sock"));
        let own = |s: &str| is_its_own(s.as_bytes());
        assert!(own("SELECT UUID ()") && own("select a from b order by rand()") && own("SELECT @@version") && own("SELECT * FROM information_schema.tables"));
        assert!(!own("SELECT brand(1), user, my_user FROM strand") && !own("SELECT `user` FROM t WHERE uuid = 'x'") && !own("SELECT sys_name FROM mysqlx"));
    }

    #[test]
    fn what_is_the_servers_own() {
        for q in ["SELECT RAND()", "SELECT rand ( )", "SELECT @@version", "SELECT 'a', UUID()", "SELECT * FROM information_schema.TABLES", "SELECT CURRENT_USER"] {
            assert!(is_its_own(q.as_bytes()), "{}", q);
        }
        for q in ["SELECT 'RAND()'", "SELECT 1 -- UUID()\n", "SELECT \"@@version\"", "SELECT brand (1)", "SELECT 'it''s mysql.user'", "SELECT 1 /* sleep(1) */"] {
            assert!(!is_its_own(q.as_bytes()), "{}", q);
        }
        let off = |q: &str| is_off_limits(&tokenize(q).unwrap());
        for q in ["SELECT LOAD_FILE('/x')", "SELECT load_file ('/x')", "/*!50000 SELECT LOAD_FILE('/x') */", "SELECT 1 INTO OUTFILE '/x'", "INSERT INTO mysql.user VALUES (1)", "SELECT * FROM `mysql`.`user`", "USE mysql", "DROP DATABASE IF EXISTS sys", "CREATE TABLE t (a INT) DATA DIRECTORY='/x'", "CREATE TABLE t (a INT) ENGINE=FEDERATED"] {
            assert!(off(q), "{}", q);
        }
        for q in ["SELECT 'LOAD_FILE(1)'", "SELECT mysql FROM t", "SELECT `directory` FROM t"] {
            assert!(!off(q), "{}", q);
        }
    }
}
