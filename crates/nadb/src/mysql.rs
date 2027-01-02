//! MySQL wire protocol front end (doc 10): lets mysql2, Sequelize and the
//! `mysql` client talk to nadb.
//!
//! Each MySQL connection gets its own connection to the Peacekeeper over
//! the internal client protocol (`SQL <bytes> <db>`), found and followed
//! across leader changes like the CLI does, so this works on any node.
//! Statements are translated one at a time; answers come back as JSON and
//! are turned into OK / ERR packets and result sets (text protocol for
//! COM_QUERY, binary for prepared statements).
//!
//! Handled here, without the cluster: the handshake, SET, USE, transaction
//! markers, and SELECTs with no FROM (they need only the session:
//! LAST_INSERT_ID(), @@variables, DATABASE()...).
//!
//! TLS (tls.rs) starts in the middle of the handshake, when the client asks
//! for it, as in MySQL.

use crate::kept::{Aside, Kept};
use nadb_sql::warn::{Level, Warned, Warning};
use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cluster::Member;
use crate::tokens::Token;
use crate::link::{Gate, Pass, Timed};
use crate::tls::{self, Stream};
#[path = "typed.rs"]
pub(crate) mod typed;
mod infile;
pub use infile::good_folder;
mod rows;
mod columns;
mod cursor;
use columns::{column_types, rows_of};
#[path = "call.rs"]
mod call;
use crate::SqlConn;

// ---------- a small JSON reader (answers come from our own server) ----------

#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    /// Kept as text: big integers and decimals keep every digit.
    Num(String),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    /// Back to text, as it was read.
    pub fn text(&self) -> String {
        let q = |s: &str| format!("\"{}\"", crate::server::esc(s));
        match self {
            J::Null => "null".into(),
            J::Bool(b) => b.to_string(),
            J::Num(n) => n.clone(),
            J::Str(s) => q(s),
            J::Arr(a) => format!("[{}]", a.iter().map(J::text).collect::<Vec<_>>().join(",")),
            J::Obj(o) => format!("{{{}}}", o.iter().map(|(k, v)| format!("{}:{}", q(k), v.text())).collect::<Vec<_>>().join(",")),
        }
    }
    pub fn get(&self, k: &str) -> Option<&J> {
        match self {
            J::Obj(m) => m.iter().find(|(x, _)| x == k).map(|(_, v)| v),
            _ => None,
        }
    }
    pub(crate) fn str(&self) -> Option<&str> {
        match self {
            J::Str(s) | J::Num(s) => Some(s),
            _ => None,
        }
    }
    pub(crate) fn u64(&self) -> u64 {
        self.str().and_then(|s| s.parse().ok()).unwrap_or(0)
    }
}

pub fn parse_json(s: &str) -> Option<J> {
    let b = s.as_bytes();
    let mut i = 0;
    let v = value(b, &mut i)?;
    Some(v)
}

/// What a write with nothing to remark answers (`outcome_json`), read where it
/// stands: affected, matched, last_insert_id, insert_id, and its note ("" for
/// none). None: it says more, or something else, and is read as any answer.
fn plain_write(ans: &str) -> Option<([u64; 4], &str)> {
    fn number<'a>(s: &'a str, name: &str) -> Option<(u64, &'a str)> {
        let s = s.strip_prefix(name)?;
        let (n, rest) = s.split_at(s.bytes().position(|b| !b.is_ascii_digit())?);
        Some((n.parse().ok()?, rest))
    }
    let (affected, s) = number(ans, "{\"ok\":true,\"affected\":")?;
    let (matched, s) = number(s, ",\"matched\":")?;
    let (last, s) = number(s, ",\"last_insert_id\":")?;
    let (own, s) = number(s, ",\"insert_id\":")?;
    let end = match s.strip_prefix(",\"index\":null") {
        Some(end) => end,
        None => number(s, ",\"index\":")?.1,
    };
    let note = match end {
        "}" => "",
        _ => end.strip_prefix(",\"note\":\"")?.strip_suffix("\"}").filter(|n| !n.contains(['"', '\\']))?,
    };
    Some(([affected, matched, last, own], note))
}

fn ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn value(b: &[u8], i: &mut usize) -> Option<J> {
    ws(b, i);
    match *b.get(*i)? {
        b'n' => {
            *i += 4;
            Some(J::Null)
        }
        b't' => {
            *i += 4;
            Some(J::Bool(true))
        }
        b'f' => {
            *i += 5;
            Some(J::Bool(false))
        }
        b'"' => string(b, i).map(J::Str),
        b'[' => {
            *i += 1;
            let mut out = Vec::new();
            loop {
                ws(b, i);
                if b.get(*i) == Some(&b']') {
                    *i += 1;
                    return Some(J::Arr(out));
                }
                out.push(value(b, i)?);
                ws(b, i);
                match b.get(*i)? {
                    b',' => *i += 1,
                    b']' => {
                        *i += 1;
                        return Some(J::Arr(out));
                    }
                    _ => return None,
                }
            }
        }
        b'{' => {
            *i += 1;
            let mut out = Vec::new();
            loop {
                ws(b, i);
                if b.get(*i) == Some(&b'}') {
                    *i += 1;
                    return Some(J::Obj(out));
                }
                let k = string(b, i)?;
                ws(b, i);
                if b.get(*i) != Some(&b':') {
                    return None;
                }
                *i += 1;
                let v = value(b, i)?;
                out.push((k, v));
                ws(b, i);
                match b.get(*i)? {
                    b',' => *i += 1,
                    b'}' => {
                        *i += 1;
                        return Some(J::Obj(out));
                    }
                    _ => return None,
                }
            }
        }
        _ => {
            let st = *i;
            while *i < b.len() && matches!(b[*i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                *i += 1;
            }
            (st < *i).then(|| J::Num(String::from_utf8_lossy(&b[st..*i]).into_owned()))
        }
    }
}

fn string(b: &[u8], i: &mut usize) -> Option<String> {
    if b.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let mut out: Vec<u8> = Vec::new();
    while *i < b.len() {
        // (All up to the next of these two at once: most have none within.)
        let n = memchr::memchr2(b'"', b'\\', &b[*i..])?;
        out.extend_from_slice(&b[*i..*i + n]);
        *i += n;
        let c = b[*i];
        *i += 1;
        match c {
            b'"' => return String::from_utf8(out).ok(),
            b'\\' => {
                let e = *b.get(*i)?;
                *i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'u' => {
                        let h = std::str::from_utf8(b.get(*i..*i + 4)?).ok()?;
                        *i += 4;
                        let mut cp = u32::from_str_radix(h, 16).ok()?;
                        if (0xD800..0xDC00).contains(&cp) && b.get(*i) == Some(&b'\\') && b.get(*i + 1) == Some(&b'u') {
                            let lo = u32::from_str_radix(std::str::from_utf8(b.get(*i + 2..*i + 6)?).ok()?, 16).ok()?;
                            *i += 6;
                            cp = (0x10000 + ((cp - 0xD800) << 10)).wrapping_add(lo.wrapping_sub(0xDC00));
                        }
                        let ch = char::from_u32(cp).unwrap_or('\u{fffd}');
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    None
}

// ---------- packets ----------

struct Io {
    r: BufReader<Stream>,
    w: Stream,
    seq: u8,
    out: Vec<u8>,
    /// Here instead of to the client: a cursor is asked for.
    held: Option<cursor::Held>,
    /// Nobody reads it: an event runs here.
    mute: bool,
}

/// One packet, and the number the next one has.
fn read_packet(r: &mut impl Read, seq: &mut u8, most: usize) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut h = [0u8; 4];
        r.read_exact(&mut h)?;
        let n = h[0] as usize | (h[1] as usize) << 8 | (h[2] as usize) << 16;
        *seq = h[3].wrapping_add(1);
        let st = body.len();
        if st + n > most {
            return Err(std::io::Error::other("packet too large"));
        }
        body.resize(st + n, 0);
        r.read_exact(&mut body[st..])?;
        if n < 0xff_ffff {
            return Ok(body);
        }
    }
}

impl Io {
    fn read(&mut self) -> std::io::Result<Vec<u8>> {
        read_packet(&mut self.r, &mut self.seq, (256 << 20) + 0xff_ffff)
    }

    /// A packet of somebody who has not logged in: a small one, all of it in
    /// time, and nothing read beyond it (TLS may start there).
    fn read_login(&mut self, until: Instant) -> std::io::Result<Vec<u8>> {
        read_packet(&mut Timed { s: &self.w, until }, &mut self.seq, 128 << 10)
    }

    /// The client starts TLS now.
    fn encrypt(&mut self, cfg: &Arc<rustls::ServerConfig>, until: Instant) -> std::io::Result<()> {
        let Stream::Plain(sock) = &self.w else { return Err(std::io::Error::other("TLS twice")) };
        let s = tls::accept(cfg, sock.clone(), until)?;
        s.sock().set_write_timeout(Some(WRITE_TIMEOUT))?;
        self.r = BufReader::with_capacity(1 << 16, s.clone());
        self.w = s;
        Ok(())
    }

    /// Queue a packet (sent by `flush`).
    fn queue(&mut self, p: &[u8]) {
        let mut rest = p;
        loop {
            let n = rest.len().min(0xff_ffff);
            self.out.extend_from_slice(&[n as u8, (n >> 8) as u8, (n >> 16) as u8, self.seq]);
            self.seq = self.seq.wrapping_add(1);
            self.out.extend_from_slice(&rest[..n]);
            rest = &rest[n..];
            if n < 0xff_ffff {
                break;
            }
        }
    }

    fn put(&mut self, p: &[u8]) {
        self.queue(p);
        if self.out.len() > 1 << 20 {
            let _ = self.flush();
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(held) = &mut self.held {
            // (It remembers what it could not keep.)
            let _ = held.add(&self.out);
            self.out.clear();
            return Ok(());
        }
        if self.mute {
            self.out.clear();
            return Ok(());
        }
        self.w.write_all(&self.out)?;
        crate::sysinfo::SENT_CLIENTS.fetch_add(self.out.len() as u64, std::sync::atomic::Ordering::Relaxed);
        self.out.clear();
        Ok(())
    }
}

fn lenenc(out: &mut Vec<u8>, n: u64) {
    if n < 251 {
        out.push(n as u8);
    } else if n < 1 << 16 {
        out.push(0xfc);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else if n < 1 << 24 {
        out.push(0xfd);
        out.extend_from_slice(&(n as u32).to_le_bytes()[..3]);
    } else {
        out.push(0xfe);
        out.extend_from_slice(&n.to_le_bytes());
    }
}

fn lenstr(out: &mut Vec<u8>, s: &[u8]) {
    lenenc(out, s.len() as u64);
    out.extend_from_slice(s);
}

fn read_lenenc(b: &[u8], i: &mut usize) -> Option<u64> {
    let c = *b.get(*i)?;
    *i += 1;
    let take = |i: &mut usize, n: usize| -> Option<u64> {
        let s = b.get(*i..*i + n)?;
        *i += n;
        let mut v = 0u64;
        for (k, x) in s.iter().enumerate() {
            v |= (*x as u64) << (8 * k);
        }
        Some(v)
    };
    match c {
        0xfb => None,
        0xfc => take(i, 2),
        0xfd => take(i, 3),
        0xfe => take(i, 8),
        n => Some(n as u64),
    }
}

const ST_IN_TRANS: u16 = 0x0001;
const ST_AUTOCOMMIT: u16 = 0x0002;
const ST_MORE_RESULTS: u16 = 0x0008;

/// The client wants TLS (offered unless `--tls off`).
const SSL: u32 = 0x0000_0800;
const CAPS: u32 = 0x0000_0001 // LONG_PASSWORD
    | 0x0000_0002 // FOUND_ROWS
    | 0x0000_0004 // LONG_FLAG
    | 0x0000_0008 // CONNECT_WITH_DB
    | infile::LOCAL_FILES
    | 0x0000_0200 // PROTOCOL_41
    | 0x0000_2000 // TRANSACTIONS
    | 0x0000_8000 // SECURE_CONNECTION
    | 0x0001_0000 // MULTI_STATEMENTS
    | 0x0002_0000 // MULTI_RESULTS
    | 0x0004_0000 // PS_MULTI_RESULTS
    | 0x0008_0000 // PLUGIN_AUTH
    | 0x0010_0000 // CONNECT_ATTRS
    | 0x0020_0000 // PLUGIN_AUTH_LENENC_CLIENT_DATA
    // SESSION_TRACK. No change is ever reported (the status never says that
    // there is one), but mysql2 for Node takes the length before the text of an
    // OK answer for a part of the text when it is not offered.
    | 0x0080_0000
    | DEPRECATE_EOF;
/// No packet between the columns and the rows, and an OK packet (its first byte
/// 0xfe) after the rows. Connector/J 9 reads prepared rows only so.
const DEPRECATE_EOF: u32 = 0x0100_0000;

// ---------- column types ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColType {
    pub code: u8,
    pub flags: u16,
    pub decimals: u8,
    pub charset: u16,
    pub len: u32,
}

const BINARY_FLAG: u16 = 128;
const UNSIGNED_FLAG: u16 = 32;
const NUM_FLAG: u16 = 32768;

/// MySQL type of a column from nadb's type name (`int unsigned`,
/// `decimal(6,2)`, `varchar(20)`, ...); None = a computed value.
/// ALTER DATABASE to the character set and collation that nadb gives every
/// table that names none: nothing to do.
fn as_it_is(sql: &str) -> bool {
    use nadb_sql::lexer::Tok;
    let toks = nadb_sql::lexer::tokenize(sql).unwrap_or_default();
    let words: Vec<String> = toks.iter().take_while(|t| !matches!(t.tok, Tok::End | Tok::Sym(";"))).filter(|t| t.tok != Tok::Sym("=")).map(|t| match &t.tok { Tok::Word(w) | Tok::Quoted(w) | Tok::Str(w) => w.to_ascii_lowercase(), _ => "?".into() }).collect();
    let mut w = words.iter().map(|w| w.as_str()).skip(1);
    if !matches!(w.next(), Some("database" | "schema")) {
        return false;
    }
    let mut rest: Vec<&str> = w.collect();
    if !matches!(rest.first(), Some(&("default" | "character" | "charset" | "collate"))) && !rest.is_empty() {
        rest.remove(0);
    }
    rest.retain(|w| *w != "default");
    let rest = rest.join(" ").replace("character set", "charset");
    matches!(rest.as_str(), "charset utf8mb4" | "collate utf8mb4_0900_ai_ci" | "charset utf8mb4 collate utf8mb4_0900_ai_ci")
}

/// A LONGTEXT or LONGBLOB that no table's column gives (REGEXP_REPLACE's
/// result) goes as LONG_BLOB (251), a column of one as BLOB (252), as
/// MySQL (P179).
fn computed_long(t: ColType, table: &str) -> ColType {
    if table.is_empty() && t.code == 252 && t.len == u32::MAX {
        ColType { code: 251, ..t }
    } else {
        t
    }
}

/// `col_type` of what `result_type` names, for the kinds that most columns
/// have: that name was written and read again for each column of each answer.
fn common_type(c: &nadb_sql::query::Column) -> Option<ColType> {
    use nadb_sql::value::Kind;
    let num = |code, len, unsigned: bool| ColType { code, flags: BINARY_FLAG | NUM_FLAG | if unsigned { UNSIGNED_FLAG } else { 0 }, decimals: 0, charset: 63, len };
    Some(match c.kind.as_ref()? {
        Kind::Int { bits, unsigned } => {
            let (code, len) = match bits {
                8 => (1, 4),
                16 => (2, 6),
                24 => (9, 9),
                32 => (3, 11),
                _ => (8, 20),
            };
            num(code, len, *unsigned)
        }
        Kind::Dec { precision, scale, unsigned } => ColType { decimals: *scale as u8, ..num(246, *precision as u32 + 2, *unsigned) },
        Kind::Text { members: None, max_chars: Some(n), fixed, .. } => ColType { code: if *fixed { 254 } else { 253 }, flags: 0, decimals: 0, charset: 255, len: u32::try_from(*n).ok()?.checked_mul(4)? },
        Kind::DateTime { fsp } => ColType { code: 12, flags: BINARY_FLAG, decimals: *fsp as u8, charset: 63, len: 19 + if *fsp > 0 { *fsp as u32 + 1 } else { 0 } },
        Kind::Json => ColType { code: 245, flags: BINARY_FLAG, decimals: 0, charset: 63, len: u32::MAX },
        _ => return None,
    })
}

pub fn col_type(name: Option<&str>, sample: &[&J]) -> ColType {
    let bin = |code, len| ColType { code, flags: BINARY_FLAG, decimals: 0, charset: 63, len };
    let num = |code, len, unsigned: bool| ColType { code, flags: BINARY_FLAG | NUM_FLAG | if unsigned { UNSIGNED_FLAG } else { 0 }, decimals: 0, charset: 63, len };
    let text = |code, len| ColType { code, flags: 0, decimals: 0, charset: 255, len };
    let Some(n) = name else {
        // Computed: integers as BIGINT, other numbers as DOUBLE, else text.
        let all_int = !sample.is_empty() && sample.iter().all(|v| matches!(v, J::Num(s) if !s.contains(['.', 'e', 'E'])));
        let all_num = !sample.is_empty() && sample.iter().all(|v| matches!(v, J::Num(_)));
        let any_bytes = sample.iter().any(|v| matches!(v, J::Obj(_)));
        return if any_bytes {
            bin(251, u32::MAX)
        } else if all_int {
            num(8, 21, false)
        } else if all_num {
            ColType { decimals: 31, ..num(5, 22, false) }
        } else {
            text(253, 1024)
        };
    };
    let unsigned = n.ends_with(" unsigned");
    let base = n.trim_end_matches(" unsigned");
    let arg = |i: usize| -> Option<u32> { base.split_once('(').and_then(|(_, a)| a.trim_end_matches(')').split(',').nth(i)).and_then(|x| x.trim().parse().ok()) };
    let head = base.split('(').next().unwrap_or(base);
    match head {
        "tinyint" => num(1, 4, unsigned),
        "smallint" => num(2, 6, unsigned),
        "mediumint" => num(9, 9, unsigned),
        "int" => num(3, 11, unsigned),
        "bigint" => num(8, 20, unsigned),
        "decimal" => {
            let p = arg(0).unwrap_or(10);
            let s = arg(1).unwrap_or(0);
            ColType { decimals: s as u8, ..num(246, p + 2, unsigned) }
        }
        "float" => ColType { decimals: arg(0).map_or(31, |d| d as u8), ..num(4, 12, false) },
        "double" => ColType { decimals: arg(0).map_or(31, |d| d as u8), ..num(5, 22, false) },
        "varchar" => text(253, arg(0).unwrap_or(255) * 4),
        "char" => text(254, arg(0).unwrap_or(1) * 4),
        "enum" => ColType { flags: 256, ..text(254, 1024) },
        "set" => ColType { flags: 2048, ..text(254, 1024) },
        "tinytext" => text(252, 255),
        "text" => text(252, 65_535),
        "mediumtext" => text(252, 16_777_215),
        "longtext" => text(252, u32::MAX),
        "varbinary" => bin(253, arg(0).unwrap_or(255)),
        // BINARY(n): MySQL's STRING (254), n bytes.
        "binary" => bin(254, arg(0).unwrap_or(1)),
        "blob" => bin(252, 65_535),
        "mediumblob" => bin(252, 16_777_215),
        "longblob" => bin(252, u32::MAX),
        "json" => bin(245, u32::MAX),
        "date" => bin(10, 10),
        "time" => {
            let f = arg(0).unwrap_or(0);
            ColType { decimals: f as u8, ..bin(11, 10 + if f > 0 { f + 1 } else { 0 }) }
        }
        "datetime" => {
            let f = arg(0).unwrap_or(0);
            ColType { decimals: f as u8, ..bin(12, 19 + if f > 0 { f + 1 } else { 0 }) }
        }
        "year" => num(13, 4, true),
        "bit" => ColType { flags: UNSIGNED_FLAG, ..bin(16, arg(0).unwrap_or(1)) },
        _ => text(253, 1024),
    }
}

fn column_def(out: &mut Vec<u8>, db: &str, table: &str, name: &str, t: &ColType) {
    lenstr(out, b"def");
    lenstr(out, db.as_bytes());
    lenstr(out, table.as_bytes());
    lenstr(out, table.as_bytes());
    lenstr(out, name.as_bytes());
    lenstr(out, name.as_bytes());
    out.push(0x0c);
    out.extend_from_slice(&t.charset.to_le_bytes());
    out.extend_from_slice(&t.len.to_le_bytes());
    out.push(t.code);
    out.extend_from_slice(&t.flags.to_le_bytes());
    out.push(t.decimals);
    out.extend_from_slice(&[0, 0]);
}

/// A DOUBLE with as many digits after the point as its type says; a BIT as
/// its bytes, not its number (mysqldump read "21" as two of them).
fn fixed<'a>(b: &'a [u8], t: &ColType) -> std::borrow::Cow<'a, [u8]> {
    use std::borrow::Cow;
    if t.code == 16 {
        let n: u64 = std::str::from_utf8(b).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        return Cow::Owned(n.to_be_bytes()[8 - (t.len as usize).div_ceil(8).clamp(1, 8)..].to_vec());
    }
    // (A YEAR is four digits: 0 is 0000.)
    if t.code == 13 && b.len() < 4 {
        return Cow::Owned(format!("{:0>4}", String::from_utf8_lossy(b)).into_bytes());
    }
    if t.code == 4 || t.code == 5 && t.decimals < 31 {
        if let Some(f) = std::str::from_utf8(b).ok().and_then(|s| s.parse::<f64>().ok()) {
            // (Six digits of a FLOAT, as MySQL. The binary protocol sends all of it.)
            let text = if t.decimals >= 31 { nadb_sql::recast::single_text(f) } else { format!("{:.*}", t.decimals as usize, f) };
            return Cow::Owned(text.into_bytes());
        }
    }
    Cow::Borrowed(b)
}

/// A value's bytes in the text protocol (None = NULL).
fn text_bytes(v: &J) -> Option<Vec<u8>> {
    match v {
        J::Null => None,
        J::Bool(b) => Some(if *b { b"1".to_vec() } else { b"0".to_vec() }),
        J::Num(s) | J::Str(s) => Some(s.as_bytes().to_vec()),
        J::Obj(_) => v.get("hex").and_then(|h| h.str()).map(unhex),
        J::Arr(_) => Some(b"?".to_vec()),
    }
}

fn unhex(h: &str) -> Vec<u8> {
    (0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect()
}

/// `YYYY-MM-DD[ HH:MM:SS[.ffffff]]` → parts.
fn date_parts(s: &str) -> Option<(u16, u8, u8, u8, u8, u8, u32)> {
    let (d, t) = s.split_once([' ', 'T']).unwrap_or((s, ""));
    let mut dp = d.split('-');
    let y = dp.next()?.parse().ok()?;
    let mo = dp.next()?.parse().ok()?;
    let da = dp.next()?.parse().ok()?;
    let (mut h, mut mi, mut se, mut us) = (0, 0, 0, 0);
    if !t.is_empty() {
        let (hms, frac) = t.split_once('.').unwrap_or((t, ""));
        let mut tp = hms.split(':');
        h = tp.next()?.parse().ok()?;
        mi = tp.next().unwrap_or("0").parse().ok()?;
        se = tp.next().unwrap_or("0").parse().ok()?;
        if !frac.is_empty() {
            let f: String = frac.chars().chain(std::iter::repeat('0')).take(6).collect();
            us = f.parse().ok()?;
        }
    }
    Some((y, mo, da, h, mi, se, us))
}

/// A value in the binary protocol for a column of type `t`.
fn binary_value(out: &mut Vec<u8>, v: &J, t: &ColType) {
    binary_bytes(out, &text_bytes(v).unwrap_or_default(), t)
}

fn binary_bytes(out: &mut Vec<u8>, s: &[u8], t: &ColType) {
    let st = String::from_utf8_lossy(s);
    let int = || -> i128 { st.parse::<i128>().or_else(|_| st.parse::<f64>().map(|f| f as i128)).unwrap_or(0) };
    match t.code {
        1 => out.push(int() as u8),
        2 | 13 => out.extend_from_slice(&(int() as u16).to_le_bytes()),
        3 | 9 => out.extend_from_slice(&(int() as u32).to_le_bytes()),
        8 => out.extend_from_slice(&(int() as u64).to_le_bytes()),
        4 => out.extend_from_slice(&st.parse::<f32>().unwrap_or(0.0).to_le_bytes()),
        5 => out.extend_from_slice(&st.parse::<f64>().unwrap_or(0.0).to_le_bytes()),
        10 | 12 => match date_parts(&st) {
            Some((y, mo, d, h, mi, se, us)) => {
                if us > 0 {
                    out.push(11);
                } else if h | mi | se > 0 {
                    out.push(7);
                } else {
                    out.push(4);
                }
                out.extend_from_slice(&y.to_le_bytes());
                out.extend_from_slice(&[mo, d]);
                if us > 0 || h | mi | se > 0 {
                    out.extend_from_slice(&[h, mi, se]);
                }
                if us > 0 {
                    out.extend_from_slice(&us.to_le_bytes());
                }
            }
            None => out.push(0),
        },
        11 => {
            let neg = st.starts_with('-');
            let body = st.trim_start_matches('-');
            let (hms, frac) = body.split_once('.').unwrap_or((body, ""));
            let mut p = hms.split(':');
            let h: u32 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let mi: u8 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let se: u8 = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
            let us: u32 = if frac.is_empty() { 0 } else { frac.chars().chain(std::iter::repeat('0')).take(6).collect::<String>().parse().unwrap_or(0) };
            out.push(if us > 0 { 12 } else { 8 });
            out.push(neg as u8);
            out.extend_from_slice(&(h / 24).to_le_bytes());
            out.extend_from_slice(&[(h % 24) as u8, mi, se]);
            if us > 0 {
                out.extend_from_slice(&us.to_le_bytes());
            }
        }
        _ => lenstr(out, &fixed(s, t)),
    }
}

// ---------- SQL text helpers ----------

/// Byte offsets of `?` placeholders outside quotes, backticks and comments.
pub fn placeholders(sql: &str) -> Vec<usize> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' && q != b'`' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                if let Some(n) = nadb_sql::lexer::executable(&b[i..]) {
                    i += n;
                    continue;
                }
                i += nadb_sql::lexer::skipped(&b[i..]).unwrap_or(b.len() - i);
                continue;
            }
            b'?' => out.push(i),
            _ => {}
        }
        i += 1;
    }
    out
}

/// A string as a quoted SQL literal (X'..' when it is not UTF-8).
pub fn quote(v: &[u8]) -> String {
    match std::str::from_utf8(v) {
        Ok(s) => {
            let mut o = String::with_capacity(s.len() + 2);
            o.push('\'');
            for c in s.chars() {
                match c {
                    '\'' => o.push_str("\\'"),
                    '\\' => o.push_str("\\\\"),
                    '\0' => o.push_str("\\0"),
                    '\n' => o.push_str("\\n"),
                    '\r' => o.push_str("\\r"),
                    '\u{1a}' => o.push_str("\\Z"),
                    c => o.push(c),
                }
            }
            o.push('\'');
            o
        }
        Err(_) => format!("X'{}'", crate::server::hex(v)),
    }
}

/// Decode COM_STMT_EXECUTE parameters into SQL literals.
fn decode_params(b: &[u8], n: usize, types: &mut Vec<(u8, bool)>, long: &HashMap<usize, Vec<u8>>) -> Result<Vec<String>, String> {
    let bad = || "malformed COM_STMT_EXECUTE".to_string();
    let mut i = 0;
    let bitmap = b.get(i..i + n.div_ceil(8)).ok_or_else(bad)?.to_vec();
    i += n.div_ceil(8);
    let bound = *b.get(i).ok_or_else(bad)?;
    i += 1;
    if bound == 1 {
        types.clear();
        for _ in 0..n {
            let t = b.get(i..i + 2).ok_or_else(bad)?;
            types.push((t[0], t[1] & 0x80 != 0));
            i += 2;
        }
    }
    if types.len() != n {
        return Err("parameter types were never sent".into());
    }
    let mut out = Vec::with_capacity(n);
    for (p, &(t, unsigned)) in types.iter().enumerate() {
        if bitmap[p / 8] & (1 << (p % 8)) != 0 {
            out.push("NULL".into());
            continue;
        }
        if let Some(data) = long.get(&p) {
            out.push(quote(data));
            continue;
        }
        let take = |i: &mut usize, k: usize| -> Result<&[u8], String> {
            let s = b.get(*i..*i + k).ok_or_else(bad)?;
            *i += k;
            Ok(s)
        };
        let lit = match t {
            1 => {
                let x = take(&mut i, 1)?[0];
                if unsigned { x.to_string() } else { (x as i8).to_string() }
            }
            2 | 13 => {
                let x = u16::from_le_bytes(take(&mut i, 2)?.try_into().unwrap());
                if unsigned { x.to_string() } else { (x as i16).to_string() }
            }
            3 | 9 => {
                let x = u32::from_le_bytes(take(&mut i, 4)?.try_into().unwrap());
                if unsigned { x.to_string() } else { (x as i32).to_string() }
            }
            8 => {
                let x = u64::from_le_bytes(take(&mut i, 8)?.try_into().unwrap());
                if unsigned { x.to_string() } else { (x as i64).to_string() }
            }
            4 => fmt_float(f32::from_le_bytes(take(&mut i, 4)?.try_into().unwrap()) as f64),
            5 => fmt_float(f64::from_le_bytes(take(&mut i, 8)?.try_into().unwrap())),
            6 => "NULL".into(),
            7 | 10 | 12 => {
                let len = take(&mut i, 1)?[0] as usize;
                if !matches!(len, 0 | 4 | 7 | 11) {
                    return Err(format!("invalid date/time parameter length {}", len));
                }
                let d = take(&mut i, len)?;
                let g = |k: usize| d.get(k).copied().unwrap_or(0) as u32;
                let y = if len >= 2 { u16::from_le_bytes([d[0], d[1]]) } else { 0 };
                let mut s = format!("{:04}-{:02}-{:02}", y, g(2), g(3));
                if t != 10 || len > 4 {
                    s.push_str(&format!(" {:02}:{:02}:{:02}", g(4), g(5), g(6)));
                }
                if len >= 11 {
                    let us = u32::from_le_bytes([d[7], d[8], d[9], d[10]]);
                    s.push_str(&format!(".{:06}", us));
                }
                format!("'{}'", s)
            }
            11 => {
                let len = take(&mut i, 1)?[0] as usize;
                if !matches!(len, 0 | 8 | 12) {
                    return Err(format!("invalid TIME parameter length {}", len));
                }
                let d = take(&mut i, len)?;
                if len == 0 {
                    "'00:00:00'".into()
                } else {
                    let days = u32::from_le_bytes([d[1], d[2], d[3], d[4]]);
                    let mut s = format!("{}{:02}:{:02}:{:02}", if d[0] == 1 { "-" } else { "" }, days * 24 + d[5] as u32, d[6], d[7]);
                    if len >= 12 {
                        s.push_str(&format!(".{:06}", u32::from_le_bytes([d[8], d[9], d[10], d[11]])));
                    }
                    format!("'{}'", s)
                }
            }
            _ => {
                let len = read_lenenc(b, &mut i).ok_or_else(bad)? as usize;
                let d = take(&mut i, len)?;
                // DECIMAL/NEWDECIMAL arrive as text: keep them numbers.
                if matches!(t, 0 | 246) && std::str::from_utf8(d).is_ok_and(|s| nadb_sql::value::float_text(s).is_some()) {
                    String::from_utf8_lossy(d).into_owned()
                } else {
                    // (A BLOB, a Buffer in mysql2, is a text of the
                    // connection too, as MySQL: ? = 'AB' is true for 'ab'.
                    // One that is not UTF-8 stays bytes.)
                    quote(d)
                }
            }
        };
        out.push(lit);
    }
    Ok(out)
}

fn fmt_float(f: f64) -> String {
    if !f.is_finite() {
        // As a text that no column takes (it was NULL, silently), and that
        // compares as the largest number.
        if f.is_nan() { "'nan'".into() } else { format!("'{}1e999'", if f < 0.0 { "-" } else { "" }) }
    } else if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{:?}", f)
    }
}

/// Where a value that takes the place of a variable or a parameter stands.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Place {
    Plain,
    /// A whole item of ORDER BY or GROUP BY: a constant, never the number of
    /// a selected column as a written number is (review of 5dd197f).
    Item,
    /// The count of a LIMIT: a number also when bound as a text.
    Limit,
    /// The value that SET or SELECT ... INTO gives a user variable: a Buffer
    /// stays bytes there.
    Kept,
}

/// What stands before a token, for all tokens in one pass: each `?` that looked
/// back for itself made a statement with thousands of them slow.
#[derive(Clone, Copy)]
struct Before {
    /// The bracket it is within, and the commas of that bracket before it.
    open: Option<usize>,
    commas: usize,
    /// What the last word of its bracket that says so makes of an item.
    item: Place,
    /// Brackets opened less those closed.
    sum: i32,
}

fn before(toks: &[nadb_sql::lexer::Token]) -> Vec<Before> {
    use nadb_sql::lexer::Tok;
    let mut now = Before { open: None, commas: 0, item: Place::Plain, sum: 0 };
    let (mut around, mut all) = (Vec::new(), Vec::with_capacity(toks.len() + 1));
    for (i, t) in toks.iter().enumerate() {
        all.push(now);
        match &t.tok {
            Tok::Sym("(") => {
                around.push(now);
                now = Before { open: Some(i), commas: 0, item: Place::Plain, sum: now.sum + 1 };
            }
            Tok::Sym(")") => {
                // (One too many: nothing before it counts.)
                let out = around.pop().unwrap_or(Before { open: None, commas: 0, item: Place::Plain, sum: 0 });
                now = Before { sum: now.sum - 1, ..out };
            }
            Tok::Sym(",") => now.commas += 1,
            Tok::Word(w) => {
                let is = |of: &[&str]| of.iter().any(|x| w.eq_ignore_ascii_case(x));
                if is(&["BY"]) {
                    now.item = Place::Item;
                } else if is(&["LIMIT", "OFFSET"]) {
                    now.item = Place::Limit;
                } else if is(&["SELECT", "FROM", "WHERE", "SET", "VALUES", "HAVING", "ON"]) {
                    now.item = Place::Plain;
                }
            }
            _ => {}
        }
    }
    all.push(now);
    all
}

/// Is a token with this before it the number of rows of NTILE, LAG, LEAD or
/// NTH_VALUE?
fn counts_rows(toks: &[nadb_sql::lexer::Token], b: &Before) -> bool {
    use nadb_sql::lexer::Tok;
    let Some(k) = b.open.filter(|k| *k > 0) else { return false };
    let is = |w: &str| matches!(&toks[k - 1].tok, Tok::Word(x) if x.eq_ignore_ascii_case(w));
    b.commas == 0 && is("NTILE") || b.commas == 1 && (is("LAG") || is("LEAD") || is("NTH_VALUE"))
}

/// Is token `i` all that a user variable is set to: SET @v = ?, SELECT ? INTO
/// @v, also within brackets, (SELECT ?) and COALESCE(?, ...)?
fn sets_variable(toks: &[nadb_sql::lexer::Token], before: &[Before], i: usize) -> bool {
    use nadb_sql::lexer::Tok;
    let sym = |i: usize, x: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(s)) if *s == x);
    let word = |i: usize, of: &[&str]| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(w)) if of.iter().any(|x| w.eq_ignore_ascii_case(x)));
    let variable = |i: usize| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(w)) if w.starts_with('@') && !w.starts_with("@@"));
    let (mut a, mut b) = (i, i + 1);
    loop {
        if a > 1 && word(a - 1, &["SELECT"]) && sym(a - 2, "(") && sym(b, ")") {
            (a, b) = (a - 2, b + 1);
        } else if a > 1 && sym(a - 1, "(") && word(a - 2, &["COALESCE", "IFNULL"]) && sym(b, ",") {
            let mut depth = 1;
            while depth > 0 {
                depth += i32::from(sym(b, "(")) - i32::from(sym(b, ")"));
                b += 1;
                if b >= toks.len() {
                    return false;
                }
            }
            a -= 2;
        } else if a > 1 && sym(a - 1, "(") && (word(a - 2, &["SELECT"]) || !matches!(toks[a - 2].tok, Tok::Word(_))) && sym(b, ")") {
            (a, b) = (a - 1, b + 1);
        } else {
            break;
        }
    }
    if a == 0 || before[a].sum != 0 {
        return false;
    }
    let ends = b >= toks.len() || matches!(toks[b].tok, Tok::End | Tok::Sym("," | ";"));
    if word(0, &["SET"]) {
        return ends && a > 2 && (sym(a - 1, "=") || sym(a - 1, ":=")) && variable(a - 2) && (a == 3 || sym(a - 3, ","));
    }
    let into = |r: std::ops::Range<usize>| r.into_iter().any(|k| word(k, &["INTO"]) && variable(k + 1));
    word(0, &["SELECT"]) && (a == 1 || sym(a - 1, ",") && !(1..a).any(|k| word(k, &["FROM", "INTO"]))) && (ends || word(b, &["INTO", "FROM", "AS"])) && into(b..toks.len())
}

/// The literals for the `places` of a statement, a Buffer as the bytes it is
/// where a user variable keeps it (elsewhere it is a text, as in MySQL).
fn kept(places: &[Place], sent: &[nadb_sql::query::params::Sent], mut lits: Vec<String>) -> Vec<String> {
    use nadb_sql::lexer::Tok;
    for (i, l) in lits.iter_mut().enumerate() {
        if places.get(i) == Some(&Place::Kept) && sent[i] == nadb_sql::query::params::Sent::Bytes {
            if let Some(Tok::Str(t)) = nadb_sql::lexer::tokenize(l).ok().and_then(|t| t.into_iter().next()).map(|t| t.tok) {
                *l = format!("X'{}'", crate::server::hex(t.as_bytes()));
            }
        }
    }
    lits
}

/// The literal of a user variable as a parameter: bytes (0x61) as a Buffer
/// arrives, as a text if they are one.
fn as_sent(lit: &str) -> String {
    let byte = |i: usize| lit.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
    match lit.starts_with("0x").then(|| (2..lit.len()).step_by(2).map(byte).collect::<Option<Vec<u8>>>()).flatten() {
        Some(b) => quote(&b),
        None => lit.to_string(),
    }
}

/// The place of the token `i`.
fn place(toks: &[nadb_sql::lexer::Token], before: &[Before], i: usize) -> Place {
    use nadb_sql::lexer::Tok;
    let word = |t: &Tok, of: &[&str]| matches!(t, Tok::Word(w) if of.iter().any(|x| w.eq_ignore_ascii_case(x)));
    let (mut a, mut b) = (i, i + 1);
    while a > 0 && toks[a - 1].tok == Tok::Sym("(") && toks.get(b).is_some_and(|t| t.tok == Tok::Sym(")")) && !(a > 1 && matches!(toks[a - 2].tok, Tok::Word(_)) && !word(&toks[a - 2].tok, &["BY"])) {
        (a, b) = (a - 1, b + 1);
    }
    // ROWS ? PRECEDING, NTILE(?), LAG(x, ?): a number too.
    if toks.get(i + 1).is_some_and(|t| word(&t.tok, &["PRECEDING", "FOLLOWING"])) || counts_rows(toks, &before[i]) {
        return Place::Limit;
    }
    if sets_variable(toks, before, i) {
        return Place::Kept;
    }
    let ends = toks.get(b).is_none_or(|t| matches!(t.tok, Tok::End | Tok::Sym("," | ")" | ";")) || word(&t.tok, &["ASC", "DESC", "LIMIT", "HAVING", "WITH", "ORDER", "SEPARATOR", "FOR", "OFFSET", "UNION"]));
    if a == 0 || !ends || !(toks[a - 1].tok == Tok::Sym(",") || word(&toks[a - 1].tok, &["BY", "LIMIT", "OFFSET"])) {
        return Place::Plain;
    }
    before[a].item
}

/// The places of the `?` at the byte offsets `at`.
pub fn places(sql: &str, at: &[usize]) -> Vec<Place> {
    let mut b = sql.as_bytes().to_vec();
    at.iter().for_each(|&i| b[i] = b'0');
    let toks = String::from_utf8(b).ok().and_then(|s| nadb_sql::lexer::tokenize(&s).ok()).unwrap_or_default();
    let before = before(&toks);
    at.iter().map(|&p| toks.binary_search_by_key(&p, |t| t.start).map_or(Place::Plain, |i| place(&toks, &before, i))).collect()
}

/// `lit` as it is written at `place`.
fn fit(lit: &str, place: Place) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    Cow::Borrowed(match place {
        Place::Item => "NULL",
        // ('5' bound as a text, (5) out of a variable.)
        Place::Limit => lit.strip_prefix('\'').and_then(|l| l.strip_suffix('\'')).or_else(|| lit.strip_prefix('(').and_then(|l| l.strip_suffix(')'))).filter(|l| !l.is_empty() && l.bytes().all(|c| c.is_ascii_digit())).unwrap_or(lit),
        Place::Plain | Place::Kept => lit,
    })
}

/// The SQL with each `?` replaced by its literal, and the `titles` of its
/// select items after them (`typed::Typed`).
pub fn bind(sql: &str, at: &[usize], places: &[Place], lits: &[String], titles: &[(usize, String)]) -> String {
    let puts: Vec<_> = at.iter().zip(lits).enumerate().map(|(i, (p, l))| (*p, p + 1, fit(l, places.get(i).copied().unwrap_or(Place::Plain)))).collect();
    put(sql, &puts, titles)
}

/// `sql` with other text at some places (from, to, text), and names for the
/// select items that end at `titles`. (Nothing in the text says that a name
/// was given: what a comment says is the user's, P443.)
fn put<T: AsRef<str>>(sql: &str, puts: &[(usize, usize, T)], titles: &[(usize, String)]) -> String {
    let mut out = String::with_capacity(sql.len() + puts.iter().map(|p| p.2.as_ref().len()).sum::<usize>() + titles.iter().map(|t| t.1.len() + 8).sum::<usize>());
    let (mut last, mut titles) = (0, titles.iter().peekable());
    let upto = |out: &mut String, titles: &mut std::iter::Peekable<std::slice::Iter<(usize, String)>>, mut last: usize, end: usize| {
        while let Some((at, t)) = titles.next_if(|t| t.0 <= end) {
            out.push_str(&sql[last..*at]);
            out.push_str(" AS ");
            out.push_str(&quote(t.as_bytes()));
            last = *at;
        }
        out.push_str(&sql[last..end]);
    };
    for (from, end, text) in puts {
        upto(&mut out, &mut titles, last, *from);
        out.push_str(text.as_ref());
        last = *end;
    }
    upto(&mut out, &mut titles, last, sql.len());
    out
}

/// COMMIT or ROLLBACK, and nothing more that would go on.
fn ends_tx(sql: &str) -> bool {
    use nadb_sql::lexer::{tokenize, Tok};
    let toks = if sql.len() < 200 { tokenize(sql).unwrap_or_default() } else { Vec::new() };
    let words: Vec<String> = toks.iter().map(|t| if let Tok::Word(w) = &t.tok { w.to_ascii_uppercase() } else { String::new() }).filter(|w| w != "WORK").collect();
    matches!(words.first().map(|w| w.as_str()), Some("COMMIT" | "ROLLBACK")) && words[1..].iter().all(|w| w.is_empty())
}

/// With the statements of a client that logged in while no account existed.
pub const UNNAMED: &str = " open";

/// MySQL error code and SQLSTATE for one of nadb's error answers.
/// What an expression worked out on this connection (no table, nothing
/// replicated) runs with: this node's clock and a fresh seed. Ctx::default()
/// has neither: NOW() failed on its empty time, UUID() and RAND() were constant.
fn local_ctx() -> nadb_sql::eval::Ctx {
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
    nadb_sql::eval::Ctx::new(wall, crate::server::random_seed())
}

/// SLEEP and BENCHMARK on a connection's own thread: until the client is
/// gone, or `due` (max_execution_time).
fn patience(s: &Stream, stop: nadb_store::cpu::Stop, due: Option<std::time::Instant>) -> Option<nadb_sql::funcs::PauseFn> {
    use std::time::{Duration, Instant};
    let s = s.clone();
    let looked = std::sync::Mutex::new(Instant::now());
    Some(std::sync::Arc::new(move |d: Duration| {
        if due.is_some_and(|d| Instant::now() >= d) {
            return Err(nadb_store::cpu::TIMED_OUT.into());
        }
        let until = match (Instant::now().checked_add(d), due) {
            (Some(u), Some(d)) => Some(u.min(d)),
            (u, d) => u.or(d),
        };
        loop {
            const STEP: Duration = Duration::from_millis(200);
            let left = until.map_or(STEP, |u| u.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                nadb_store::cpu::rows(64);
            } else {
                nadb_store::cpu::blocking(|| std::thread::sleep(left.min(STEP)));
            }
            if stop.load(Ordering::Relaxed) {
                return Err(nadb_store::cpu::STOPPED.into());
            }
            let mut looked = looked.lock().unwrap_or_else(|e| e.into_inner());
            if looked.elapsed() >= STEP {
                *looked = Instant::now();
                if s.gone() {
                    stop.store(true, Ordering::Relaxed);
                    return Err("Query execution was interrupted".into());
                }
            }
            if left <= STEP && until.is_some() {
                if due.is_some_and(|d| Instant::now() >= d) {
                    return Err(nadb_store::cpu::TIMED_OUT.into());
                }
                return Ok(());
            }
        }
    }))
}

/// The number of what `ansi::read` refuses.
fn unread(e: &str) -> u16 {
    if e == nadb_sql::ansi::UNCLOSED { 1064 } else { 1235 }
}

/// The statement from its first word (or bracket) on: comments before it are
/// passed over, and so is the start of a `/*!40101 ...`, as what is in that is
/// run.
pub(crate) fn past_comments(mut sql: &str) -> &str {
    loop {
        sql = sql.trim_start();
        sql = if let Some(n) = nadb_sql::lexer::executable(sql.as_bytes()) {
            &sql[n..]
        } else if let Some(r) = sql.strip_prefix("*/") {
            r // (the end of such a one: /*!40101 */ SELECT 1)
        } else if sql.starts_with("/*") {
            nadb_sql::lexer::skipped(sql.as_bytes()).map_or("", |n| &sql[n..])
        } else if sql.starts_with('#') || sql.strip_prefix("--").is_some_and(|r| r.is_empty() || r.starts_with(|c: char| c.is_whitespace() || c.is_control())) {
            sql.split_once('\n').map_or("", |(_, r)| r)
        } else {
            return sql;
        }
    }
}

/// How many milliseconds the client's statement `sql` may run: a SELECT
/// (also FOR UPDATE, WITH, TABLE, a bracketed one), by its own
/// `/*+ MAX_EXECUTION_TIME(n) */` or else the session's max_execution_time
/// (0: as long as it takes). Also: is that hint somewhere else (where MySQL
/// passes it over with a warning)?
fn statement_due(sql: &str, session: u64) -> (Option<u64>, bool) {
    let t = past_comments(sql);
    let first = t.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("").to_ascii_uppercase();
    let query = matches!(first.as_str(), "SELECT" | "WITH" | "TABLE" | "VALUES") || t.starts_with('(');
    let hint = |h: &str| -> Option<u64> {
        let h = h.to_ascii_uppercase();
        // (The hint's whole name: NO_MAX_EXECUTION_TIME is none of it.)
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
        let at = h.match_indices("MAX_EXECUTION_TIME").map(|(i, _)| i).find(|&i| !h[..i].ends_with(word) && !h[i + 18..].starts_with(word))?;
        let r = h[at + 18..].trim_start().strip_prefix('(')?;
        let end = r.find(')')?;
        r[..end].trim().parse().ok()
    };
    let mut top = None;
    let mut elsewhere = false;
    let mut from = 0;
    while let Some(i) = t[from..].find("/*+").map(|i| i + from) {
        let Some(end) = t[i..].find("*/").map(|e| e + i) else { break };
        if let Some(n) = hint(&t[i + 3..end]) {
            let head = first == "SELECT" && t[6..i].trim().is_empty();
            if head && top.is_none() {
                top = Some(n);
            } else {
                elsewhere = true;
            }
        }
        from = end + 2;
    }
    if !query {
        return (None, elsewhere);
    }
    let ms = top.unwrap_or(session);
    ((ms > 0).then_some(ms), elsewhere)
}

pub fn error_code(kind: &str, detail: &str) -> (u16, &'static str) {
    let d = detail.to_ascii_lowercase();
    if d.contains("this use of match is not supported yet") {
        return (1235, "42000");
    }
    if d.starts_with("can't find fulltext index matching the column list") {
        return (1191, "HY000");
    }
    if d.starts_with("multi-statement transaction required more than") {
        return (1197, "HY000");
    }
    if d.contains("identifier name '") && d.contains("is too long") {
        return (1059, "42000");
    }
    if (d.starts_with("procedure ") || d.starts_with("function ")) && d.ends_with(" does not exist") {
        return (1305, "42000");
    }
    if d.starts_with("event '") && d.ends_with("' already exists") {
        return (1537, "HY000");
    }
    if (d.starts_with("procedure ") || d.starts_with("function ")) && d.ends_with(" already exists") {
        return (1304, "42000");
    }
    // Row policies (their texts hold names, which could look like others).
    if d.starts_with("new row violates row policy") || d.starts_with("a row with this key is there, and a row policy") {
        return (1369, "44000");
    }
    if d.starts_with("access denied; table '") {
        return (1227, "42000");
    }
    if d.starts_with("policy '") && d.ends_with("drop or alter the policy first") {
        return (3959, "HY000");
    }
    if d.starts_with("there is no ") && d.contains(" row in on ") {
        return (1363, "HY000");
    }
    // (What names the kind of failure decides, whatever text follows it.)
    for (text, code, state) in [
        ("invalid json text in argument", 3141, "22032"),
        ("invalid json path expression", 3143, "42000"),
        ("missing value for json_table column '", 3665, "22035"),
        ("can't store an array or an object in the scalar json_table column '", 3666, "2203F"),
        ("every table function must have an alias", 3667, "42000"),
        ("value is out of range for json_table's column '", 3669, "22003"),
        ("incorrect arguments to json_table", 1210, "HY000"),
        ("invalid use of group function", 1111, "HY000"),
        ("too-big precision ", 1426, "42000"),
        ("too big scale ", 1425, "42000"),
        ("cannot create a json value from a string with character set 'binary'", 3144, "22032"),
        ("you can't specify target table '", 1093, "HY000"),
        ("referenced trigger '", 3011, "HY000"),
        ("data too long for condition item '", 1648, "HY000"),
        ("auto-increment value in update conflicts", 1869, "HY000"),
        ("failed to read auto-increment value", 1467, "HY000"),
        ("invalid data type for json data in argument", 3146, "22032"),
        ("in this situation, path expressions may not", 3149, "42000"),
        ("the path expression '$' is not allowed", 3153, "42000"),
        ("the oneorall argument to", 3154, "42000"),
        ("invalid json value for cast", 3156, "22018"),
        ("json documents may not contain null member names", 3158, "22032"),
        ("a path expression is not a path to a cell", 3165, "42000"),
        ("incorrect type for argument", 3064, "HY000"),
        ("incorrect parameter count in the call to native function", 1582, "42000"),
        ("incorrect parameters in the call to native function", 1583, "42000"),
        ("unknown collation: '", 1273, "HY000"),
        ("value is out of range in '", 1690, "22003"),
        ("incorrect usage/placement of", 1234, "42000"),
        ("default function cannot be used with default value", 3773, "HY000"),
        ("a primary key index cannot be invisible", 3522, "HY000"),
        ("'changing the stored status'", 3106, "HY000"),
        ("the value specified for generated column '", 3105, "HY000"),
        ("value found during parsing", 1367, "22007"),
        ("references invalid table(s) or column(s)", 1356, "HY000"),
        ("in stored function/trigger because it is already used by", 1442, "HY000"),
        ("result consisted of more than one row", 1172, "42000"),
        ("nadb runs triggers that set each other off at most", 1456, "HY000"),
        ("nadb does not run a trigger yet whose definer", 1235, "42000"),
        ("the user specified as a definer (", 1449, "HY000"),
        ("the 'show procedure|function code' feature", 1289, "HY000"),
        ("in a trigger yet", 1235, "42000"),
        ("implicit commit is not allowed in stored function or trigger", 1422, "HY000"),
        ("flush is not allowed in stored function or trigger", 1336, "0A000"),
        ("unknown system variable '", 1193, "HY000"),
        ("not allowed to return a result set from a trigger", 1415, "0A000"),
        ("updating of new row is not allowed in", 1362, "HY000"),
        ("updating of old row is not allowed in", 1362, "HY000"),
        ("is view or temporary table", 1361, "HY000"),
        ("trigger in wrong schema", 1435, "HY000"),
        ("triggers can not be created on system tables", 1465, "HY000"),
        ("trigger already exists", 1359, "HY000"),
        ("trigger does not exist", 1360, "HY000"),
        ("the 'if not exists' clause is only supported for triggers", 4100, "HY000"),
        ("no trigger can be made now", 1235, "42000"),
        ("no event can be made now", 1235, "42000"),
        ("nadb does not run events in the time zone", 1235, "42000"),
        ("doesn't yet support 'microsecond'", 1235, "42000"),
        ("unknown event '", 1539, "HY000"),
        ("interval is either not positive or too big", 1542, "HY000"),
        ("ends is either invalid or before starts", 1543, "HY000"),
        ("incorrect interval value: '", 1525, "HY000"),
        ("incorrect at value: '", 1525, "HY000"),
        ("incorrect starts value: '", 1525, "HY000"),
        ("incorrect ends value: '", 1525, "HY000"),
        ("recursion of event ddl statements is forbidden", 1576, "HY000"),
        ("same old and new event name", 1551, "HY000"),
        ("event execution time is in the past and on completion not preserve is set. the event was not changed", 1589, "HY000"),
        ("and nadb does not run them yet", 1235, "42000"),
        ("undeclared variable: ", 1327, "42000"),
        ("duplicate variable: ", 1331, "42000"),
        ("bad sqlstate: '", 1407, "42000"),
        ("duplicate condition information item '", 1641, "42000"),
        ("is not allowed in stored procedures", 1314, "0A000"),
        ("from within another stored routine", 1303, "2F003"),
        ("return is only allowed in a function", 1313, "42000"),
        ("with no matching label: ", 1308, "42000"),
        ("redefining label ", 1309, "42000"),
        ("end-label ", 1310, "42000"),
        ("undefined cursor: ", 1324, "42000"),
        ("undefined condition: ", 1319, "42000"),
        ("duplicate parameter: ", 1330, "42000"),
        ("duplicate condition: ", 1332, "42000"),
        ("duplicate cursor: ", 1333, "42000"),
        ("variable or condition declaration after cursor or handler declaration", 1337, "42000"),
        ("cursor declaration after handler declaration", 1338, "42000"),
        ("duplicate handler declared in the same block", 1413, "42000"),
        ("incorrect condition value: '", 3020, "HY000"),
        ("signal/resignal can only use a condition defined with sqlstate", 1646, "HY000"),
        ("in a procedure yet", 1235, "42000"),
        ("in a function yet", 1235, "42000"),
        ("no function can be made now", 1235, "42000"),
        ("nadb does not run a write of several rows yet whose function", 1235, "42000"),
        ("nadb runs functions that call each other at most", 1456, "HY000"),
        ("a function called by a write may run", 3024, "HY000"),
        ("incorrect number of arguments for function ", 1318, "42000"),
        ("no return found in function ", 1320, "42000"),
        ("recursive stored functions and triggers are not allowed", 1424, "HY000"),
        ("not allowed to return a result set from a function", 1415, "0A000"),
        ("dynamic sql is not allowed in stored function", 1336, "0A000"),
        ("no procedure can be made now", 1235, "42000"),
        ("' is not view", 1347, "HY000"),
        ("select contains a variable or parameter", 1351, "HY000"),
        ("select refers to a temporary table '", 1352, "HY000"),
        ("of the insert is not insertable-into", 1471, "HY000"),
        ("' is not updatable", 1348, "HY000"),
        ("is not updatable", 1288, "HY000"),
        ("unknown explain format name", 1791, "HY000"),
        ("lacking privileges for underlying table", 1345, "HY000"),
        ("lock wait timeout exceeded", 1205, "HY000"),
        ("and nowait is set", 3572, "HY000"),
        ("you cannot use the window function '", 3593, "HY000"),
        ("you cannot use the alias '", 3594, "HY000"),
        ("legacy position indication", 3592, "HY000"),
        ("window name '", 3579, "HY000"),
        ("frame end cannot be unbounded preceding", 3585, "HY000"),
        ("frame start or end is negative", 3586, "HY000"),
        ("requires exactly one order by expression", 3587, "HY000"),
        ("only interval bound value allowed", 3588, "HY000"),
        ("interval bound value not allowed", 3589, "HY000"),
        ("cannot be referenced by another window", 3582, "HY000"),
        ("since both contain an order by clause", 3583, "HY000"),
        ("which depends on another cannot define partitioning", 3581, "HY000"),
        ("circularity in the window dependency graph", 3580, "HY000"),
        ("' is defined twice", 3591, "HY000"),
        ("as window function is not supported yet", 1235, "42000"),
        ("histogram is not supported yet", 1235, "42000"),
        ("in locking clause.", 3568, "HY000"),
        ("from one of the selects cannot be used in global order clause", 1250, "42000"),
        ("' in 'field list'", 1054, "42S22"),
        ("of the form database.table.column is not supported yet", 1235, "42000"),
        (" here and one in the query around it, is not supported yet", 1235, "42000"),
        ("to database 'information_schema'", 1044, "42000"),
        ("<window function>(distinct ..)", 1235, "42000"),
        ("groups is not supported yet", 1235, "42000"),
        ("can't group on '", 1056, "42000"),
        ("incorrect arguments to ", 1210, "HY000"),
        ("too many key parts specified", 1070, "42000"),
        ("operand should contain ", 1241, "21000"),
        ("' in 'order clause'", 1054, "42S22"),
        ("doesn't yet support 'limit & in/all/any/some subquery'", 1235, "42000"),
        ("is not supported yet in such a comparison", 1235, "42000"),
        ("incorrect usage of use index and force index", 1221, "HY000"),
        ("doesn't match value count at row", 1136, "21S01"),
        ("each row of a values clause must have", 3942, "HY000"),
        ("a values clause cannot use default values", 3943, "HY000"),
        ("maximum statement execution time exceeded", 3024, "HY000"),
        ("query execution was interrupted", 1317, "70100"),
        ("the initialization vector supplied to ", 1882, "HY000"),
        ("no value was found by 'json_value'", 3966, "22035"),
        ("more than one value was found by 'json_value'", 3967, "22034"),
        ("binary operands of bitwise operators must be", 3513, "HY000"),
        ("aggregate bitwise functions cannot accept", 3514, "HY000"),
        ("unknown character set: '", 1115, "42000"),
        ("of grouping function is not in group by", 3602, "HY000"),
        ("truncated incorrect ", 1292, "22007"),
        ("unknown or incorrect time zone: '", 1298, "HY000"),
    ] {
        if d.contains(text) {
            return (code, state);
        }
    }
    if d.starts_with("incorrect string value: '") && d.contains("' for function ") {
        return (1411, "HY000");
    }
    if d.starts_with("function ") && d.ends_with(" does not exist") {
        return (1305, "42000");
    }
    if d.starts_with("function ") && d.ends_with("() is not supported yet") {
        return (1235, "42000");
    }
    if d.starts_with("you have an error in your sql syntax") {
        return (1064, "42000");
    }
    if d.starts_with("check constraint '") {
        for (text, code) in [("' is violated.", 3819), ("auto-increment column.", 3818), ("cannot be dropped or renamed.", 3959), ("' is not found in the table.", 3821)] {
            if d.ends_with(text) {
                return (code, "HY000");
            }
        }
        if d.contains("' refers to non-existing column '") {
            return (3820, "HY000");
        }
    }
    if d.contains("invalid json text: ") {
        return (3140, "22032");
    }
    if (d.starts_with("column ") || d.contains("' for column '") || d.contains("' at row ")) && ["date", "datetime", "time"].iter().any(|t| d.contains(&format!("incorrect {} value: '", t))) {
        return (1292, "22007");
    }
    if d.starts_with("incorrect ") && (d.contains("' for function str_to_date") || d.contains("'' for function ")) {
        return (1411, "HY000");
    }
    // (Of a column, or cut short in a write; 1525 is a literal's.)
    if ["datetime", "date", "time"].iter().any(|t| d.starts_with(&format!("incorrect {} value: '", t)) && (d.contains("' for column '") || !detail.starts_with(&format!("Incorrect {} ", t.to_uppercase())))) {
        return (1292, "22007");
    }
    if ["datetime", "date", "time"].iter().any(|t| d.contains(&format!("incorrect {} value: '", t))) {
        return (1525, "HY000");
    }
    if d.contains("cannot create a json value from") {
        return (3144, "22032");
    }
    if d.contains("the json document exceeds the maximum depth") {
        return (3157, "22032");
    }
    if d.contains("the statement is nested too deeply") {
        return (1436, "HY000");
    }
    if d.contains("too many tables; a join") {
        return (1116, "HY000");
    }
    match kind {
        _ if d.contains("incorrect usage of update and") => (1221, "HY000"),
        "syntax" => (1064, "42000"),
        "busy" => (1040, "08004"),
        "conflict" | "transaction_lost" => (1213, "40001"),
        "locks_lost" => (1053, "08S01"),
        // Nobody knows whether it ran. (Not 1205: that says it did not, and
        // programs then do it again. For MySQL's clients this is a server
        // that went away in the middle.)
        "timeout" | "indeterminate" | "connection_lost" => (1053, "08S01"),
        "no_peacekeeper" | "retry" => (1205, "HY000"),
        _ if d == "division by 0" => (1365, "22012"),
        _ if d == "invalid argument for logarithm" => (3020, "2201E"),
        _ if d.starts_with("unknown or incorrect time zone") => (1298, "HY000"),
        _ if d.starts_with("duplicate entry '") => (1062, "23000"),
        _ if d.starts_with("savepoint ") && d.ends_with("does not exist") => (1305, "42000"),
        _ if d.contains("subquery returns more than 1 row") => (1242, "21000"),
        _ if d.starts_with("in aggregated query without group by") => (1140, "42000"),
        _ if d.contains("this is incompatible with sql_mode=only_full_group_by") => (1055, "42000"),
        _ if d.contains("this is incompatible with distinct") => (3065, "HY000"),
        // (The definer of a trigger, when its body runs.)
        _ if d.contains(" command denied to user '") && d.contains("' for column '") => (1143, "42000"),
        _ if d.contains(" command denied to user '") => (1142, "42000"),
        _ if d.contains("have a different number of columns") => (1222, "21000"),
        _ if d.contains("column names list have different column counts") => (1353, "HY000"),
        _ if d.starts_with("expression of generated column") && d.contains("disallowed function: ") => (3763, "HY000"),
        _ if d.starts_with("default value expression of column") && d.contains("disallowed function: ") => (3770, "HY000"),
        _ if d.starts_with("expression of generated column") => (3102, "HY000"),
        _ if d.starts_with("default value expression of column") && d.ends_with("cannot refer user or system variables.") => (3772, "HY000"),
        _ if d.starts_with("default value expression of column") => (3769, "HY000"),
        _ if d.starts_with("an expression of a check constraint") && d.ends_with("disallowed function.") => (3815, "HY000"),
        _ if d.starts_with("an expression of a check constraint") && d.ends_with("system variable.") => (3816, "HY000"),
        _ if d.starts_with("an expression of a check constraint") => (3814, "HY000"),
        _ if d.starts_with("an expression of non-boolean type specified to a check") => (3812, "HY000"),
        _ if d.starts_with("column check constraint '") => (3813, "HY000"),
        _ if d.starts_with("constraint '") && d.ends_with("does not exist.") => (3940, "HY000"),
        _ if d.starts_with("duplicate check constraint name") => (3822, "HY000"),
        _ if d.starts_with("column '") && d.contains("cannot be used in a check constraint") => (3823, "HY000"),
        _ if d.starts_with("invalid use of group function") => (1111, "HY000"),
        _ if d.starts_with("variable '") && d.contains("can't be set to the value") => (1231, "42000"),
        _ if d.contains("cannot add or update a child row") => (1452, "23000"),
        _ if d.contains("failed to open the referenced table") => (1824, "HY000"),
        _ if d.starts_with("failed to add the foreign key constraint. missing column") => (3734, "HY000"),
        _ if d.contains("duplicate column name") => (1060, "42S21"),
        _ if d.starts_with("incorrect column name '") => (1166, "42000"),
        _ if d.starts_with("too big scale ") => (1425, "42000"),
        _ if d.starts_with("too-big precision ") => (1426, "42000"),
        _ if d.starts_with("for float(m,d), double(m,d) or decimal(m,d)") => (1427, "42000"),
        _ if d.contains("illegal mix of collations for operation") => (1271, "HY000"),
        _ if d.contains("illegal mix of collations") && d.contains("), (") => (1270, "HY000"),
        _ if d.contains("illegal mix of collations") => (1267, "HY000"),
        _ if d.contains("duplicate key name") => (1061, "42000"),
        _ if d.contains("check that column/key exists") => (1091, "42000"),
        _ if d.contains("multiple primary key defined") => (1068, "42000"),
        _ if d.contains("invalid use of null value") => (1138, "22004"),
        _ if d.starts_with("cannot drop index") && d.contains("needed in a foreign key constraint") => (1553, "HY000"),
        _ if d.starts_with("algorithm=copy is not supported. reason:") => (1846, "0A000"),
        _ if d.contains("needed in a foreign key constraint") && d.contains("' of table '") => (1829, "HY000"),
        _ if d.contains("needed in a foreign key constraint") => (1828, "HY000"),
        _ if d.contains("is not a floating-point number") => (1265, "01000"),
        _ if d.starts_with("column ") && (d.ends_with("is not a number") || d.ends_with(": not a number")) => (1366, "HY000"),
        _ if d.contains("data truncated for column") || d.contains("is not one of the allowed values") => (1265, "01000"),
        _ if d.contains("referenced by a foreign key constraint") => (3730, "HY000"),
        _ if d.contains("cannot delete or update a parent row") => (1451, "23000"),
        _ if d.contains("table") && d.contains("does not exist") => (1146, "42S02"),
        _ if d.contains("already exists") => (1050, "42S01"),
        _ if d.starts_with("cannot truncate a table referenced in a foreign key constraint") => (1701, "42000"),
        _ if d.starts_with("access to system schema '") || d == "access denied for user to database 'mysql'" => (3552, "HY000"),
        _ if d.starts_with("access to system table '") => (3554, "HY000"),
        _ if d.starts_with("access denied for user to database") => (1044, "42000"),
        _ if d.starts_with("invalid default value for '") => (1067, "42000"),
        _ if d.starts_with("illegal argument to a regular expression") => (3685, "HY000"),
        _ if d.starts_with("index out of bounds in regular expression search") => (3686, "HY000"),
        _ if d.starts_with("a capture group has an invalid name") => (3887, "HY000"),
        _ if d.starts_with("incorrect arguments to regexp") => (1210, "HY000"),
        _ if d.starts_with("field of view '") && d.ends_with("underlying table doesn't have a default value") => (1423, "HY000"),
        _ if d.contains("doesn't have a default value") => (1364, "HY000"),
        _ if d.starts_with("statement is unsafe because") => (1674, "HY000"),
        _ if d.starts_with("key '") && d.contains("doesn't exist in table '") => (1176, "42000"),
        _ if d.starts_with("column '") && d.ends_with("' specified twice") => (1110, "42000"),
        _ if d.starts_with("key column '") => (1072, "42000"),
        _ if d.starts_with("you are using safe update mode") => (1175, "HY000"),
        _ if d.starts_with("can't create database '") => (1007, "HY000"),
        _ if d.starts_with("can't drop database '") => (1008, "HY000"),
        _ if d.starts_with("incorrect database name '") => (1102, "42000"),
        _ if d.starts_with("database '") && d.ends_with("' doesn't exist") => (3503, "42Y07"),
        _ if d.starts_with("incorrect argument (should be y or n)") => (1525, "HY000"),
        _ if d.starts_with("cannot create an encrypted table") => (3185, "HY000"),
        _ if d.starts_with("unknown database '") => (1049, "42000"),
        _ if d.contains("unknown column") => (1054, "42S22"),
        _ if d.starts_with("column '") && d.ends_with("is ambiguous") => (1052, "23000"),
        _ if d.starts_with("not unique table/alias") => (1066, "42000"),
        _ if d.starts_with("unknown table '") && (d.ends_with("in multi delete") || d.ends_with("in a table function argument")) => (1109, "42S02"),
        _ if d.starts_with("unknown table '") => (1051, "42S02"),
        _ if d.contains("too many strings for column") => (1097, "HY000"),
        _ if d.starts_with("primary key/partition key update is not allowed") => (1706, "HY000"),
        _ if d.starts_with("the target table") && d.ends_with("is not updatable") => (1288, "HY000"),
        _ if d.contains("cannot be null") => (1048, "23000"),
        _ if d.starts_with("recursive query aborted after") => (3636, "HY000"),
        _ if d.contains("out of range") => (1264, "22003"),
        _ if d.starts_with("column count doesn't match value count") => (1136, "21S01"),
        _ if d.ends_with("' is not base table") => (1347, "HY000"),
        _ if d.starts_with("unknown algorithm '") => (1800, "HY000"),
        _ if ["string", "integer", "decimal", "double", "float"].iter().any(|t| d.starts_with(&format!("incorrect {} value: '", t))) && d.contains("' for column '") => (1366, "HY000"),
        _ if d.starts_with("referencing column '") && d.ends_with("are incompatible.") => (3780, "HY000"),
        _ if d.starts_with("column '") && d.ends_with("' is not updatable") => (1348, "HY000"),
        _ if d.starts_with("check option failed '") => (1369, "HY000"),
        _ if d.starts_with("check option on non-updatable view '") => (1368, "HY000"),
        _ if d.starts_with("can not modify more than one base table through a join view '") => (1393, "HY000"),
        _ if d.starts_with("can not insert into join view '") => (1394, "HY000"),
        _ if d.starts_with("can not delete from join view '") => (1395, "HY000"),
        _ if d.starts_with("functional index on a column is not supported") => (3762, "HY000"),
        _ if d.starts_with("expression of functional index '") => (3758, "HY000"),
        _ if d == "the primary key cannot be a functional index" => (3756, "HY000"),
        _ if d.contains("' has a functional index dependency and cannot be dropped") => (3837, "HY000"),
        _ if d.contains("' has a generated column dependency") => (3108, "HY000"),
        _ if d.starts_with("'defining a virtual generated column as primary key'") => (3106, "HY000"),
        _ if d.starts_with("you can't delete all columns with alter table") => (1090, "42000"),
        _ if d.starts_with("incorrect prefix key;") => (1089, "HY000"),
        _ if d.starts_with("unknown lock type '") => (1801, "HY000"),
        _ if d.starts_with("collation '") && d.contains("' is not valid for character set '") => (1253, "42000"),
        _ if d.contains("too long") => (1406, "22001"),
        _ if d.contains("not supported") || d.contains("not a write statement") => (1235, "42000"),
        _ => (1105, "HY000"),
    }
}

/// The SQLSTATE of an error of accounts and rights.
fn state_of(code: u16) -> &'static str {
    match code {
        1044 | 1049 | 1059 | 1064 | 1305 | 1318 | 1370 | 1141 | 1142 | 1143 | 1144 | 1147 | 1227 | 1231 | 1235 | 1410 => "42000",
        1045 => "28000",
        1046 => "3D000",
        1054 => "42S22",
        1146 => "42S02",
        _ => "HY000",
    }
}

/// What the words of a statement make MySQL warn of (if it can be read).
fn said_by_words(sql: &str) -> Warned {
    if !crate::warnings::may_warn(sql) {
        return Warned::default();
    }
    match nadb_sql::lexer::tokenize(sql) {
        Ok(t) => {
            let mut w = nadb_sql::deprecated::notes(&t);
            // (MySQL says that of VALUES() when a body runs.)
            if nadb_sql::parser::trigger::begins(sql) {
                w.list.retain(|x| !x.text.starts_with("'VALUES function'"));
                w.n = w.list.len() as u64;
            }
            w
        }
        Err(_) => Warned::default(),
    }
}

// ---------- connections ----------

struct Prepared {
    of: Kept,
    typed: typed::Typed,
    at: Vec<usize>,
    places: Vec<Place>,
    types: Vec<(u8, bool)>,
    long: HashMap<usize, Vec<u8>>,
    /// Long data went over MAX_LONG_DATA: the next execute is refused.
    too_long: bool,
    /// Long data arrived but could not be accepted: the next execute is refused.
    long_lost: bool,
    cursor: Option<cursor::Cursor>,
}

/// Per connection (MySQL: max_prepared_stmt_count, max_allowed_packet).
/// First words of MySQL's statements that nadb does not run (all of them).
const KNOWN: &[&str] = &["ALTER", "TRUNCATE", "GRANT", "REVOKE", "CREATE", "DROP", "RENAME", "REPLACE", "CALL", "LOAD", "DO", "HANDLER", "PREPARE", "EXECUTE", "DEALLOCATE", "CHECKSUM", "CHECK", "REPAIR", "OPTIMIZE", "ANALYZE", "WITH", "VALUES", "TABLE", "INSTALL", "UNINSTALL", "XA", "RESET", "PURGE", "CHANGE", "SIGNAL", "RESIGNAL", "GET", "CACHE", "SHUTDOWN", "RESTART", "CLONE", "IMPORT", "HELP", "BINLOG"];
/// The functions of named locks: the connection makes their calls itself.
const LOCK_CALLS: [(&str, &str); 5] = [("GET_LOCK", "get"), ("RELEASE_LOCK", "release"), ("RELEASE_ALL_LOCKS", "all"), ("IS_FREE_LOCK", "free"), ("IS_USED_LOCK", "used")];
const MAX_STMTS: usize = 1024;
const MAX_STMT_TEXT: usize = 64 << 20;
const MAX_LONG_DATA: usize = 64 << 20;

/// Memory the user variables of one connection may take.
pub(crate) const MAX_VARS: usize = 16 << 20;

const NO_ACCOUNT: &str = "Access denied; a token goes with an account, and none was logged in with (there are no accounts yet)";

/// An account that a login may be for.
#[derive(Clone)]
struct Named {
    user: String,
    host: String,
    hash: String,
    born: String,
}

/// Is the account of a connection still the one for its address? (`open`: it
/// came without one, while there was none.)
fn still(acl: &nadb_sql::acl::Acl, open: bool, me: &nadb_sql::acl::Who, born: &str, ip: std::net::IpAddr) -> Result<(), (u16, String)> {
    if open {
        return if acl.closed { Err((1045, if acl.lost { crate::auth::LOST } else { crate::auth::NOW_CLOSED }.into())) } else { Ok(()) };
    }
    crate::hosts::still(acl, me, Some(born), ip).map_err(|e| (1045, e))
}

/// What a connection may do, by `acl`.
fn access(acl: &nadb_sql::acl::Acl, open: bool, me: &nadb_sql::acl::Who, roles: &str) -> Arc<nadb_sql::acl::Access> {
    if open {
        return Arc::new(nadb_sql::acl::Access { who: me.clone(), all: true, ..Default::default() });
    }
    acl.access(me, Some(roles))
}

struct Conn {
    io: Io,
    temps: typed::Own,
    sql: SqlConn,
    db: String,
    // MySQL remembers this on USE, even if a different session drops the name.
    database_collation: Option<String>,
    /// After DROP, an unqualified name must not silently move to main.
    dropped_database: bool,
    user: String,
    /// The account's host part, once logged in ('%' until accounts exist).
    host: String,
    /// Where the client is, as USER() says it.
    from: String,
    ip: std::net::IpAddr,
    /// Logged in while no account existed (re-checked per statement).
    open_login: bool,
    /// When the accounts were last looked at, and accounts::changes then.
    looked: Option<(Instant, u64)>,
    /// Which account of its name it logged in as (acl::born).
    born: String,
    /// The open transaction wrote to the tables of accounts itself.
    wrote_accounts: bool,
    /// Close after answering (the login no longer holds).
    closing: bool,
    /// What SHOW WARNINGS shows: of the last statement that was none of
    /// these questions; and how many there were (all, errors) before it.
    warned: Warned,
    error_state: Option<(usize, String)>,
    warned_before: (u64, u64),
    /// The user variables that the next answer's last row sets: column,
    /// counted from the last one?, name; and whether that row is certain.
    /// SELECT ... INTO @a, @b: the variables its one row sets.
    into: Option<Vec<String>>,
    assigns: Option<(Vec<(usize, bool, String)>, bool)>,
    /// The active roles, as CURRENT_ROLE() says them.
    roles: String,
    id: u32,
    last_insert_id: u64,
    /// Of the last statement (ROW_COUNT(), FOUND_ROWS()).
    row_count: i64,
    rows_found: u64,
    in_tx: bool,
    autocommit: bool,
    /// sql_mode, time_zone, and whether it may write.
    set: crate::settings::Settings,
    /// The open transaction is READ ONLY.
    tx_read_only: bool,
    /// User variables, as SQL literals.
    vars: HashMap<String, String>,
    /// Their share of the result memory.
    vars_held: nadb_sql::query::Charge,
    /// While it holds named locks: its client is shut once the link that
    /// holds them is gone, also while the client says nothing (P505).
    lock_watch: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The client offered CLIENT_LOCAL_FILES in its login.
    local_files: bool,
    /// The client asked for CLIENT_FOUND_ROWS: UPDATE reports rows matched.
    found_rows: bool,
    /// It asked for several statements in one packet (at login, or COM_SET_OPTION).
    several: bool,
    /// It asked for DEPRECATE_EOF.
    no_eof: bool,
    stmts: HashMap<u32, Prepared>,
    next_stmt: u32,
    /// PREPARE name FROM '...', by lower-case name.
    named: HashMap<String, (typed::Typed, Kept)>,
    /// While a prepared statement runs: the session's own database and names.
    aside: Option<Aside>,
    /// The number of the last error sent; 0: none since it was cleared.
    refused: u16,
    /// Where the parameters of the next statement were typed, and what the
    /// Peacekeeper said when a table has changed since (`typed_again`).
    typed_at: Option<u64>,
    /// Its writes, its reads: some met a trigger, a default or a view that
    /// asks who it is (triggers::UNTOLD), so it says that with each.
    tells: (bool, bool),
    moved: Option<u64>,
    moves: u8,
    process: crate::processes::Entry,
    /// Tokens (tokens.rs): of the statement that runs, of the open
    /// transaction (its id with it: it never outlives that), of the session.
    token_here: Option<Token>,
    token_tx: Option<(u64, Token)>,
    token: Option<Token>,
    /// The CALL that runs.
    call: call::State,
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// Transaction ids: unique per process start, connection and count.
/// A client's HandshakeResponse41, read with every length checked (review
/// of 431126e: a length-encoded auth size near u64::MAX overflowed an add
/// and panicked the connection thread before authentication).
pub struct Login {
    pub user: String,
    /// The number of its collation, or the last 8 bits of it.
    pub names: u8,
    pub response: Vec<u8>,
    pub db: Option<String>,
    pub plugin: String,
}

pub fn parse_login(r: &[u8]) -> Result<Login, String> {
    if r.len() < 32 {
        return Err("short handshake response".into());
    }
    let caps = u32::from_le_bytes(r[0..4].try_into().unwrap());
    let mut i = 32usize;
    let nul = |i: &mut usize| -> Result<String, String> {
        let rest = r.get(*i..).ok_or("truncated")?;
        let n = rest.iter().position(|b| *b == 0).ok_or("a name is not terminated")?;
        let s = String::from_utf8_lossy(&rest[..n]).into_owned();
        *i += n + 1;
        Ok(s)
    };
    let user = nul(&mut i)?;
    if user.len() > 80 {
        return Err("user name too long".into());
    }
    let response = if caps & (0x0020_0000 | 0x8000) != 0 {
        let len = if caps & 0x0020_0000 != 0 {
            read_lenenc(r, &mut i).ok_or("truncated auth length")?
        } else {
            let n = *r.get(i).ok_or("truncated auth length")? as u64;
            i += 1;
            n
        };
        if len > 255 {
            return Err("auth response too long".into());
        }
        let end = i.checked_add(len as usize).filter(|e| *e <= r.len()).ok_or("auth response longer than the packet")?;
        let v = r[i..end].to_vec();
        i = end;
        v
    } else {
        // Old clients: the response is NUL-terminated.
        nul(&mut i)?.into_bytes()
    };
    let db = if caps & 0x8 != 0 && i < r.len() { Some(nul(&mut i)?) } else { None };
    let plugin = if caps & 0x0008_0000 != 0 && i < r.len() { nul(&mut i)? } else { "mysql_native_password".to_string() };
    Ok(Login { user, names: r[8], response, db, plugin })
}

pub(crate) fn new_tx_id(conn: u32) -> u64 {
    static N: AtomicU32 = AtomicU32::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    (t ^ ((conn as u64) << 40)).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ N.fetch_add(1, Ordering::Relaxed) as u64
}

/// Open MySQL connections on this node, and the most allowed (MySQL's
/// max_connections). With the write timeout this bounds what slow clients
/// can make the node hold (review of 4d5757d: 48 clients that stopped
/// reading kept their answers in memory, 105 -> 624 MiB).
static OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_CONNECTIONS: usize = 1000;
/// A client that takes longer than this to accept an answer is dropped
/// (MySQL's net_write_timeout).
pub const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a client has to answer the greeting, TLS included (MySQL's
/// connect_timeout).
const LOGIN_TIME: Duration = Duration::from_secs(10);

/// One of the places. A client has one from when its login has arrived;
/// before that it waits at the gate (link.rs), where those of one address
/// push each other out, or whoever opens connections and says nothing would
/// have them all.
struct Open;
impl Open {
    fn take() -> Option<Open> {
        let had = OPEN.fetch_add(1, Ordering::AcqRel);
        let open = Open;
        (had < crate::limits::connections(MAX_CONNECTIONS)).then_some(open)
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::AcqRel);
    }
}

const FULL: (u16, &str) = (1040, "Too many connections");
/// (1053 is MySQL's for a server that is going down: a client or a proxy
/// goes to another one. The reason, once it is known: waiting.rs.)
const ALONE: (u16, &str) = (1053, "This node has had no Peacekeeper with a majority for some seconds; try another node");

/// When this node last led or heard from the one that does.
pub static LED: Led = Led(std::sync::atomic::AtomicU64::new(0));
/// Longer than an election takes: until then a new client waits, as those
/// that are connected do.
pub const ALONE_AFTER: Duration = Duration::from_secs(3);

pub struct Led(std::sync::atomic::AtomicU64);

impl Led {
    fn clock() -> u64 {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
    pub fn now(&self) {
        self.0.store(Self::clock(), Ordering::Relaxed);
    }
    /// How long this node has had no Peacekeeper with a majority (it led
    /// or heard from one within a second).
    pub fn quiet(&self) -> Duration {
        Duration::from_millis(Self::clock().saturating_sub(self.0.load(Ordering::Relaxed)))
    }
    fn alone(&self) -> bool {
        Self::clock().saturating_sub(self.0.load(Ordering::Relaxed)) >= ALONE_AFTER.as_millis() as u64
    }
}

/// An error, sent in place of the greeting.
fn refuse(mut s: &TcpStream, why: (u16, &str)) {
    let mut p = vec![0xff];
    p.extend_from_slice(&why.0.to_le_bytes());
    // (No SQL state: before the handshake a client reads it as text.)
    p.extend_from_slice(why.1.as_bytes());
    let mut f = (p.len() as u32).to_le_bytes()[..3].to_vec();
    f.push(0);
    f.extend_from_slice(&p);
    let _ = s.write_all(&f);
}

/// Tokens of connections with temporary tables: the node (8 bits), when it
/// started (32) and a number, so none is ever used twice, and a node that
/// starts can drop what its last run left behind.
struct Tokens {
    next: std::sync::atomic::AtomicU64,
    ended: std::sync::mpsc::Sender<(u64, u64)>,
}

static TOKENS: std::sync::OnceLock<Tokens> = std::sync::OnceLock::new();

/// Tells the Peacekeeper of connections that ended, for as long as it takes.
fn end_temporary(members: Vec<Member>, me: nadb_core::NodeId) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (node, first) = ((me as u64 & 0xff) << 56, ((me as u64 & 0xff) << 56) | ((secs & 0xffff_ffff) << 24));
    let (ended, rx) = std::sync::mpsc::channel();
    let _ = ended.send((node, first.saturating_sub(1)));
    let _ = TOKENS.set(Tokens { next: std::sync::atomic::AtomicU64::new(first), ended });
    let run = move || {
        let mut sql = SqlConn::of_node(members, me);
        for (from, to) in rx {
            while !sql.line(&format!("TEMPS {} {}", from, to)).contains("\"ok\":true") {
                sql.reset();
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
    };
    if let Err(e) = crate::limits::thread("temp-tables", crate::STACK, run) {
        crate::server::no_thread("temp-tables", &e);
    }
}

/// A statement of this many bytes takes a turn to be parsed.
const LARGE_TEXT: usize = 2048;

/// Once, before the first connection is taken.
pub fn before_listening(members: &[Member], me: nadb_core::NodeId) {
    end_temporary(members.to_vec(), me);
    crate::links::sweep(members.to_vec());
}

pub fn listen(l: &TcpListener, members: &[Member], me: nadb_core::NodeId) {
    let most = crate::limits::connections(MAX_CONNECTIONS);
    // (As many as there are places: a pool of honest clients that all come at
    // once must not push itself out.)
    let gate = Gate::new(crate::limits::unanswered(most));
    LED.now();
    for s in l.incoming().flatten() {
        if LED.alone() {
            let why = crate::waiting::now();
            refuse(&s, (ALONE.0, if why.is_empty() { ALONE.1 } else { &why }));
            continue;
        }
        if OPEN.load(Ordering::Acquire) >= most {
            refuse(&s, FULL);
            continue;
        }
        let members = members.to_vec();
        let s = Arc::new(s);
        let spare = s.clone();
        let pass = gate.enter(&s);
        let gate = gate.clone();
        let spawned = crate::limits::thread("mysql-conn", crate::STACK, move || {
                crate::prio::background();
                crate::locks::keepalive(&s);
                let _ = s.set_nodelay(true);
                let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let reach = crate::processes::Reach { stop: Default::default(), key: new_tx_id(id), client: Some(s.clone()) };
                let key = Some((reach.key, reach.stop.clone()));
                let process = crate::processes::Entry::new(id, s.peer_addr().map(|a| a.to_string()).unwrap_or_default(), reach);
                let s = Stream::Plain(s);
                let client = Some(s.clone());
                let mut c = Conn::new(s, id, process, {
                    let mut sql = SqlConn::of_node(members, me);
                    (sql.client, sql.key) = (client, key);
                    sql
                });
                let place = c.handshake(&gate, pass);
                if place.is_ok() {
                    let _ = c.serve();
                }
                // A client that leaves mid-transaction: roll it back now
                // rather than leaving it open until it expires.
                c.leaves();
            });
        if let Err(e) = spawned {
            crate::server::no_thread("mysql-conn", &e);
            refuse(&spare, FULL);
        }
    }
}

/// Run the body of an event once, as a connection of its definer would: with
/// the rights that account has now, and its roles. What it SELECTs goes
/// nowhere. Err: the error it ended with.
pub fn run_event(event: &nadb_sql::events::Event, members: Vec<Member>, me: nadb_core::NodeId) -> Result<(), (u16, String)> {
    let io = |e: std::io::Error| (1105, format!("no connection for it: {}", e));
    // (Both ends are this thread's: a connection looks whether its client is
    // still there.)
    let l = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(io)?;
    let _client = TcpStream::connect(l.local_addr().map_err(io)?).map_err(io)?;
    let s = Arc::new(l.accept().map_err(io)?.0);
    drop(l);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let reach = crate::processes::Reach { stop: Default::default(), key: new_tx_id(id), client: Some(s.clone()) };
    let key = Some((reach.key, reach.stop.clone()));
    let process = crate::processes::Entry::new(id, "localhost".into(), reach);
    let s = Stream::Plain(s);
    let mut sql = SqlConn::of_node(members, me);
    (sql.client, sql.key) = (Some(s.clone()), key);
    let mut c = Conn::new(s, id, process, sql);
    c.io.mute = true;
    c.set.time_zone = (if event.zone == "SYSTEM" { String::new() } else { event.zone.clone() }, event.offset);
    let (user, host) = event.runs.definer.rsplit_once('@').unwrap_or((&event.runs.definer, "%"));
    (c.user, c.host, c.from) = (user.into(), host.into(), "localhost".into());
    match c.accounts(true)? {
        None => c.open_login = true,
        Some(all) => {
            let none = || (1449, format!("The user specified as a definer ('{}'@'{}') does not exist", user, host));
            let mine = all.iter().find(|a| a.user == user && a.host == host).ok_or_else(none)?;
            // (Its statements are checked as a login's: from an address that
            // is this account's.)
            c.ip = crate::hosts::address_of(host).filter(|ip| crate::hosts::choose(&all, |a| (&a.user, &a.host), user, *ip).is_some_and(|a| a.host == host)).ok_or_else(|| (1105, format!("no address was found that the account '{}'@'{}' logs in from", user, host)))?;
            c.born = mine.born.clone();
        }
    }
    c.start_roles()?;
    c.process.login(&c.user, &c.host);
    c.process.runs("Query", event.name.split_once('.').map_or("", |n| n.0), &format!("event {}", event.name));
    let ran = c.event(&event.runs);
    // (What it leaves open is committed, as in MySQL: also after an error.)
    let open = if c.sql.tx.is_some() { c.sql.run("main", "COMMIT") } else { String::new() };
    c.leaves();
    if open.contains("\"ok\":false") {
        let (code, why) = parse_json(&open).map_or((1105, String::new()), |j| {
            let t = |k: &str| j.get(k).and_then(|d| d.str()).unwrap_or("").to_string();
            (error_code(&t("error"), &t("detail").to_ascii_lowercase()).0, t("detail"))
        });
        return ran.and(Err((code, format!("its transaction was not committed: {}", why))));
    }
    ran
}

impl Conn {
    fn new(s: Stream, id: u32, process: crate::processes::Entry, sql: SqlConn) -> Conn {
        Conn {
            io: Io { r: BufReader::with_capacity(1 << 16, s.clone()), w: s, seq: 0, out: Vec::new(), held: None, mute: false },
            temps: Default::default(),
            sql,
            db: String::new(),
            database_collation: None,
            dropped_database: false,
            user: String::new(),
            host: "%".into(),
            from: String::new(),
            ip: std::net::Ipv4Addr::UNSPECIFIED.into(),
            open_login: false,
            looked: None,
            born: String::new(),
            wrote_accounts: false,
            closing: false,
            assigns: None,
            roles: "NONE".into(),
            into: None,
            id,
            last_insert_id: 0,
            row_count: 0,
            rows_found: 0,
            in_tx: false,
            autocommit: true,
            set: Default::default(),
            warned: Default::default(),
            error_state: None,
            warned_before: (0, 0),
            tx_read_only: false,
            vars: HashMap::new(),
            vars_held: Default::default(),
            lock_watch: None,
            local_files: false,
            found_rows: false,
            no_eof: false,
            several: false,
            stmts: HashMap::new(),
            next_stmt: 1,
            named: HashMap::new(),
            aside: None,
            typed_at: None,
            tells: (false, false),
            moved: None,
            moves: 0,
            refused: 0,
            process,
            token_here: None,
            token_tx: None,
            token: None,
            call: Default::default(),
        }
    }

    fn leaves(&mut self) {
        if self.sql.tx.is_some() {
            let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
            let _ = self.sql.run(&db, "ROLLBACK");
        }
        self.drop_temporary();
    }

    /// The connection ends, or is reset: its temporary tables go.
    fn drop_temporary(&mut self) {
        self.temps.clear();
        if let (Some(t), Some(all)) = (self.sql.temp.take(), TOKENS.get()) {
            let _ = all.ended.send((t, t));
        }
    }

    fn status(&self) -> u16 {
        (if self.autocommit { ST_AUTOCOMMIT } else { 0 }) | if self.in_tx { ST_IN_TRANS } else { 0 } | self.call_status()
    }

    /// Count the user variables' memory: a connection keeps them.
    fn hold_vars(&mut self) -> Result<(), String> {
        let n: usize = self.vars.iter().map(|(k, v)| k.len() + v.len() + 64).sum();
        if n > MAX_VARS {
            return Err(format!("the user variables of a connection can hold {} MiB together", MAX_VARS >> 20));
        }
        self.vars_held = Default::default();
        self.vars_held.add(n)
    }

    /// The value of an expression that reads no table.
    /// `ctx`: one per statement, so every NOW() of it is the same time (as
    /// MySQL; review of 4a7b71c: SET @a = NOW(6), @b = NOW(6) differed).
    fn value_of(&self, text: &str, ctx: &mut nadb_sql::eval::Ctx) -> Result<nadb_sql::value::Value, String> {
        match nadb_sql::parse_script(&format!("SELECT ({})", text)).map(|mut s| s.remove(0).stmt) {
            // (What a token says is known to the Peacekeeper: value_read.)
            Ok(nadb_sql::ast::Stmt::Select(sel)) if self.reads_nothing(&sel) && !(self.token_now().is_some() && contains_ci(text, "SESSION")) => {
                nadb_sql::query::select(&sel, &nadb_sql::catalog::Catalog::default(), &Empty, ctx, &self.session()).map(|r| r.rows[0][0].clone())
            }
            _ => Err("only an expression without a subquery can be set to a user variable yet".into()),
        }
    }

    /// The literal of what `text` gave, with its collation if it is a text's:
    /// a variable keeps it.
    fn collated(&self, text: &str, lit: String) -> String {
        if !lit.starts_with('\'') {
            return lit;
        }
        let of = |t: &str| match self.value_of(&format!("COLLATION({})", t), &mut local_ctx()) {
            // (A date's text is of the server's own, as in MySQL.)
            Ok(nadb_sql::value::Value::Text(c)) => Some(if c == "binary" { "latin1_swedish_ci".to_string() } else { c }),
            _ => None,
        };
        match of(text).or_else(|| of("''")) {
            Some(c) => crate::uservars::tagged(lit, &c),
            None => lit,
        }
    }

    /// `SELECT @a := 1, @a + 1`: each item in order, the variables set as it
    /// goes; what is left to select.
    fn assigned(&mut self, items: Vec<crate::uservars::Item>) -> Result<String, String> {
        let refuse = |code: u16, msg: &str| format!("{{\"ok\":false,\"error\":\"statement\",\"code\":{},\"detail\":\"{}\"}}", code, crate::server::esc(msg));
        let mut ctx = local_ctx();
        let mut out = Vec::new();
        // What a later item reads, and what it cannot.
        let (start, mut view, mut odd) = (self.vars.clone(), self.vars.clone(), std::collections::HashSet::new());
        for i in items {
            if crate::uservars::reads(&i.text, &odd) {
                return Err(refuse(1235, crate::uservars::REFUSED));
            }
            // (A variable's own text would be titled by put_vars.)
            let put = put_vars(&format!("({})", i.text), &view);
            let text = put.clone().unwrap_or_else(|| i.text.clone());
            let Some(name) = i.set else {
                let title = i.alias.or(put.map(|_| i.title));
                out.push(title.map_or(text.clone(), |t| format!("{} AS {}", text, crate::uservars::quoted(&t))));
                continue;
            };
            let v = match self.value_of(&text, &mut ctx) {
                Ok(v) => self.collated(&text, nadb_sql::query::literal_text(&v)),
                Err(e) if e.starts_with("only an expression") => self.value_read(&text)?,
                Err(e) => return Err(refuse(error_code("statement", &e).0, &e)),
            };
            out.push(format!("{} AS {}", crate::uservars::parts(&v).0, crate::uservars::quoted(&i.alias.unwrap_or(i.title))));
            match crate::uservars::seen(start.get(&name), &v) {
                Some(t) => {
                    odd.remove(&name);
                    view.insert(name.clone(), t);
                }
                None => {
                    odd.insert(name.clone());
                }
            }
            let v = crate::uservars::after(self.vars.get(&name), v);
            let was = self.vars.insert(name.clone(), v);
            if let Err(e) = self.hold_vars() {
                match was {
                    Some(w) => self.vars.insert(name, w),
                    None => self.vars.remove(&name),
                };
                let _ = self.hold_vars();
                return Err(refuse(1038, &e));
            }
        }
        Ok(format!("SELECT {}", out.join(", ")))
    }

    /// A SELECT that reads no table, on this thread.
    fn select_here(&self, sel: &nadb_sql::ast::Select) -> Result<String, String> {
        // This node's clock and a fresh seed: Ctx::default() had no
        // time (NOW() failed) and a zero seed (UUID() and RAND() were
        // constant). Errors by kind, as every other path (1690 for a
        // DOUBLE out of range; it said 1105).
        let mut ctx = local_ctx();
        let long = nadb_sql::query::waits(sel);
        let due = self.sql.due.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
        ctx.more.due = due;
        if long {
            ctx.more.pause = patience(self.io.r.get_ref(), self.process.stopper(), due);
        }
        let _cpu = long.then(nadb_store::cpu::Share::join);
        let _due = nadb_store::cpu::due_by(due);
        ctx.more.stop = Some(self.process.stopper());
        let (s, cat) = (self.session(), nadb_sql::catalog::Catalog::default());
        let rs = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nadb_sql::query::select_limited(sel, &cat, &Empty, &mut ctx, &s))).unwrap_or_else(|p| Err(crate::server::panic_detail(p)))?;
        Ok(crate::server::result_json(&rs, 0, 0, &ctx.more))
    }

    /// The value of an expression that reads tables, as a literal; or the
    /// answer that says why not.
    fn value_read(&mut self, text: &str) -> Result<String, String> {
        let refuse = |code: u16, msg: &str| format!("{{\"ok\":false,\"error\":\"statement\",\"code\":{},\"detail\":\"{}\"}}", code, crate::server::esc(msg));
        let sql = format!("SELECT ({})", text);
        if let Err(e) = nadb_sql::parse_in(&sql, &self.db) {
            return Err(refuse(1064, &e.to_string()));
        }
        let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
        self.sql.who = self.asks(&sql);
        let ans = self.run_checked(&db, &sql, None);
        self.sql.who.clear();
        let j = parse_json(&ans).filter(|j| j.get("ok") == Some(&J::Bool(true)));
        let row = j.as_ref().and_then(|j| if let Some(J::Arr(r)) = j.get("rows") { r.first() } else { None });
        let Some(J::Arr(row)) = row else { return Err(ans) };
        let kind = j.as_ref().and_then(|j| if let Some(J::Arr(c)) = j.get("columns") { c.first()?.get("type")?.str().map(String::from) } else { None }).unwrap_or_default();
        let col = j.as_ref().and_then(|j| if let Some(J::Arr(c)) = j.get("columns") { c.first() } else { None });
        Ok(self.kept(literal(row.first(), &kind), col))
    }

    /// The literal of a value of an answer, with the collation of its column.
    fn kept(&self, lit: String, col: Option<&J>) -> String {
        if !lit.starts_with('\'') {
            return lit;
        }
        let kind = col.and_then(|c| c.get("type")).and_then(|c| c.str()).unwrap_or_default();
        if ["date", "time"].iter().any(|k| kind.starts_with(k)) {
            return crate::uservars::tagged(lit, "latin1_swedish_ci");
        }
        if kind == "json" {
            return crate::uservars::tagged(lit, "utf8mb4_bin");
        }
        match col.and_then(|c| c.get("collation")).and_then(|c| c.str()) {
            Some(c) => crate::uservars::tagged(lit, c),
            None if col.and_then(|c| c.get("table")).and_then(|t| t.str()).is_some_and(|t| !t.is_empty()) => crate::uservars::tagged(lit, "utf8mb4_0900_ai_ci"),
            None => self.collated("''", lit),
        }
    }

    /// PREPARE name FROM 'text' | @v, EXECUTE name [USING @a, ...] and
    /// DEALLOCATE | DROP PREPARE name. Some(text): run this. None: not one.
    fn named_stmt(&mut self, w: &str, sql: &str) -> Result<Option<Option<(String, Kept, String)>>, (u16, &'static str, String)> {
        use nadb_sql::lexer::Tok;
        let syntax = || (1064, "42000", format!("You have an error in your SQL syntax: {} name{}", if w == "DROP" { "DROP PREPARE" } else if w == "DEALLOCATE" { "DEALLOCATE PREPARE" } else { w }, match w { "PREPARE" => " FROM 'statement' | @variable", "EXECUTE" => " [USING @variable, ...]", _ => "" }));
        let toks = nadb_sql::lexer::tokenize(sql).map_err(|_| syntax())?;
        let mut t = toks.iter().map(|t| &t.tok).filter(|t| !matches!(t, Tok::End | Tok::Sym(";")));
        let is = |t: Option<&Tok>, k: &str| matches!(t, Some(Tok::Word(x)) if x.eq_ignore_ascii_case(k));
        t.next();
        if matches!(w, "DROP" | "DEALLOCATE") && !is(t.next(), "PREPARE") {
            return if w == "DROP" { Ok(None) } else { Err(syntax()) };
        }
        let name = match t.next() {
            Some(Tok::Word(n) | Tok::Quoted(n)) if !n.starts_with('@') => n.clone(),
            _ => return Err(syntax()),
        };
        let key = name.to_lowercase();
        let unknown = |to: &str| (1243, "HY000", format!("Unknown prepared statement handler ({}) given to {}", name, to));
        let var = |t: Option<&Tok>| match t {
            Some(Tok::Word(v)) if v.starts_with('@') && !v.starts_with("@@") => Ok(self.vars.get(&v.to_ascii_lowercase()).map_or("NULL", |v| crate::uservars::parts(v).0).to_string()),
            _ => Err(syntax()),
        };
        match w {
            "PREPARE" => {
                if !is(t.next(), "FROM") {
                    return Err(syntax());
                }
                let text = match t.next() {
                    Some(Tok::Str(s)) => s.clone(),
                    v => match nadb_sql::lexer::tokenize(&as_sent(&var(v)?)).ok().and_then(|l| l.into_iter().find(|t| !matches!(t.tok, Tok::Sym(_)))).map(|t| t.tok) {
                        Some(Tok::Str(s) | Tok::Num(s) | Tok::Word(s)) => s,
                        _ => return Err(syntax()),
                    },
                };
                if t.next().is_some() {
                    return Err(syntax());
                }
                // The name is free from here on, also if the new text is refused.
                self.named.remove(&key);
                let (of, _, _, typed, _) = self.prepare(&text, true)?;
                self.named.insert(key, (typed, of));
                Ok(Some(None))
            }
            "EXECUTE" => {
                let mut vals = Vec::new();
                match t.next() {
                    None => {}
                    u if is(u, "USING") => loop {
                        vals.push(var(t.next())?);
                        match t.next() {
                            None => break,
                            Some(Tok::Sym(",")) => {}
                            _ => return Err(syntax()),
                        }
                    },
                    _ => return Err(syntax()),
                }
                let (typed, of) = self.named.get_mut(&key).ok_or_else(|| unknown("EXECUTE"))?;
                let text = of.text();
                let at = placeholders(text);
                if at.len() != vals.len() {
                    return Err((1210, "HY000", "Incorrect arguments to EXECUTE".into()));
                }
                let places = places(text, &at);
                if !at.is_empty() {
                    let sent: Vec<_> = vals.iter().map(|v| typed::sent_variable(v)).collect();
                    let lits = vals.iter().map(|v| as_sent(v)).collect();
                    vals = kept(&places, &sent, typed.literals(text, &at, &places, of.db(), &self.temps, &sent, lits, self.set.sql_mode.as_deref())?);
                    self.typed_at = typed.at;
                }
                Ok(Some(Some((bind(text, &at, &places, &vals, &typed.titles), of.clone(), key))))
            }
            _ => {
                if t.next().is_some() {
                    return Err(syntax());
                }
                self.named.remove(&key).map(|_| Some(None)).ok_or_else(|| unknown("DEALLOCATE PREPARE"))
            }
        }
    }

    /// A client prepares `sent`: the only place where what a statement keeps of
    /// the session is read from it. Then where its parameters stand, and their
    /// types. Like MySQL it refuses what could not run now, so a program
    /// that tries again prepares it again. `named`: with PREPARE. Last: its
    /// columns (columns.rs).
    fn prepare(&mut self, sent: &str, named: bool) -> Result<(Kept, Vec<usize>, Vec<Place>, typed::Typed, Option<J>), (u16, &'static str, String)> {
        let text = nadb_sql::ansi::read(sent, self.set.sql_mode.as_deref()).map_err(|e| (unread(&e), "42000", e))?.into_owned();
        // (Kept for later EXECUTEs, it would give them its token.)
        let plain = match crate::rowsec::take_hint(&text) {
            Ok((_, Some(_))) | Err(_) if named => return Err((1295, "HY000", "PREPARE takes no NADB_TOKEN hint: give it with each EXECUTE".into())),
            Ok((t, _)) => t.into_owned(),
            Err(_) => text.clone(),
        };
        // Read with a value in each place, as EXECUTE will send it.
        let filled = |text: &str| { let at = placeholders(text); bind(text, &at, &[], &vec!["1".to_string(); at.len()], &[]) };
        let filled = filled(&plain);
        let first = filled.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("").to_ascii_uppercase();
        if crate::kept::never(&plain) {
            return Err((1295, "HY000", "This command is not supported in the prepared statement protocol yet".into()));
        }
        // (Run as a query on information_schema.)
        if self.db.is_empty() && nadb_sql::showstatus::TableStatus::of(&filled).is_some_and(|t| t.db.is_none()) {
            return Err((1046, "3D000", "No database selected".into()));
        }
        let filled = match crate::uservars::plan(&filled) {
            Some(Err(())) => return Err((1235, "42000", crate::uservars::REFUSED.into())),
            Some(Ok(p)) => p.text(),
            None => filled,
        };
        use nadb_sql::ast::Stmt;
        // (Does it answer rows of a table? Then its columns are that table's.)
        let (mut reads, mut answers) = (false, false);
        let asks = match nadb_store::cpu::in_turn(filled.len() >= LARGE_TEXT, || nadb_sql::parse_in(&filled, &self.db)) {
            // (Those of a SET and a DO are read where they run.)
            Ok(mut s) if s.len() == 1 => match s.remove(0).stmt {
                Stmt::Other(w) if w == "SET" => var_sets(&filled).into_iter().map(|(_, t)| format!("SELECT ({})", t)).collect(),
                Stmt::Other(w) if w == "DO" => vec![format!("SELECT {}", filled.trim_start().get(2..).unwrap_or(""))],
                Stmt::Other(w) if !KNOWN.contains(&w.as_str()) && !matches!(w.as_str(), "FLUSH" | "KILL" | "START" | "STOP") => return Err((1064, "42000", format!("You have an error in your SQL syntax near '{}'", text.chars().take(60).collect::<String>()))),
                st => {
                    self.all_there(&st)?;
                    answers = columns::told(&st);
                    reads = answers && !nadb_sql::placed::read_by(&st, &self.db).is_empty();
                    Vec::new()
                }
            },
            Ok(s) if s.is_empty() => return Err((1065, "42000", "Query was empty".into())),
            Ok(_) => return Err((1064, "42000", "You have an error in your SQL syntax: PREPARE takes one statement".into())),
            // (An account statement is read elsewhere, and more of those that
            // come with the protocol's own command.)
            Err(_) if crate::auth::parse(&filled).or_else(|| crate::auth::parse_grant(&filled)).is_some() => Vec::new(),
            Err(_) if !named && !matches!(first.as_str(), "SELECT" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "WITH") => Vec::new(),
            Err(e) if e.msg.starts_with(nadb_sql::fulltext::UNSUPPORTED) => return Err((1235, "42000", e.to_string())),
            Err(e) => return Err((1064, "42000", format!("You have an error in your SQL syntax: {}", e))),
        };
        for q in asks {
            if let Some(p) = nadb_sql::parse_in(&q, &self.db).ok().and_then(|mut l| l.pop()) {
                self.all_there(&p.stmt)?;
            }
        }
        if self.stmts.len() + self.named.len() >= MAX_STMTS || self.prepared_bytes().0 + text.len() > MAX_STMT_TEXT {
            return Err((1461, "42000", format!("Can't create more than max_prepared_stmt_count statements (current value: {})", MAX_STMTS)));
        }
        let at = placeholders(&text);
        let places = places(&text, &at);
        // (Both typed by the same tables, those of now.)
        let index = if at.is_empty() && !reads { None } else { Some(self.tables_at()?) };
        let typed = self.typed_now(index, &text, &at, &places)?;
        let columns = if answers { self.columns_now(index.filter(|_| reads), &text, &at, &places, &typed)? } else { None };
        Ok((Kept::at_prepare(&self.db, self.set.rare.names, text), at, places, typed, columns))
    }

    /// Are the tables there that a statement needs when it is prepared? One
    /// that this node does not have may have been made a moment ago through
    /// another: then the Peacekeeper is asked.
    fn all_there(&mut self, st: &nadb_sql::ast::Stmt) -> Result<(), (u16, &'static str, String)> {
        use nadb_sql::ast::{Show, Stmt};
        // (SHOW CREATE says it when it runs.)
        if self.db.is_empty() && !matches!(st, Stmt::Show(Show::CreateTable(_) | Show::CreateView(_))) && nadb_sql::placed::needs_database(st) {
            return Err((1046, "3D000", "No database selected".into()));
        }
        let Some((_, home)) = crate::direct::HOME.get() else { return Ok(()) };
        let names = nadb_sql::placed::must_be_there(st, &self.db);
        let names: Vec<_> = names.into_iter().filter(|(d, _)| !["mysql", "sys", "performance_schema", crate::auth::SYSTEM_DB].iter().any(|s| d.eq_ignore_ascii_case(s))).map(|(d, t)| format!("{}.{}", d, t)).filter(|n| !self.temps.has(n)).collect();
        let missing = |cat: &nadb_sql::catalog::Catalog| names.iter().find(|n| !cat.tables.contains_key(*n) && !cat.views.contains_key(*n));
        if names.is_empty() || home.catalog().is_some_and(|(_, cat)| missing(&cat).is_none()) {
            return Ok(());
        }
        let index = self.tables_at()?;
        crate::server::DEFINED.fetch_max(index, Ordering::AcqRel);
        let Some((_, cat)) = home.catalog() else { return Err((1205, "HY000", typed::BEHIND.into())) };
        let Some(gone) = missing(&cat) else { return Ok(()) };
        // (Who has no right to it is told that when it runs, as for a table
        // that is there: never whether it is.)
        if !self.open_login {
            let acl = self.read_accounts(&mut Vec::new()).map_err(|e| (1105, "HY000", format!("accounts cannot be read now ({}); try again", e)))?;
            if nadb_sql::access::check(st, &cat, &acl, &self.session(), &self.my_access(&acl)).is_err() {
                return Ok(());
            }
        }
        let text = cat.missing(gone);
        let (code, state) = error_code("statement", &text);
        Err((code, state, if code == 1146 { format!("Table '{}' doesn't exist", gone) } else { text }))
    }

    /// The log entry that last changed a table, by the Peacekeeper.
    fn tables_at(&mut self) -> Result<u64, (u16, &'static str, String)> {
        // (Nothing was to run: another try does no harm.)
        // (Nor do its words fit: "may or may not have run" is of a statement.)
        self.sql.tables_at().map_err(|ans| {
            let why = match crate::field(&ans, "error") {
                Some("no_peacekeeper") => crate::field(&ans, "detail").unwrap_or(""),
                _ => "the Peacekeeper did not answer in time",
            };
            (1205, "HY000", format!("nothing was done, try again: the last change to a table is not known ({})", why))
        })
    }

    /// `sql` with its calls of the lock functions (GET_LOCK ...) made, and
    /// their values in their place. They run once, before the statement.
    fn with_locks(&mut self, sql: &str) -> Result<Option<String>, (u16, &'static str, String)> {
        use nadb_sql::lexer::Tok;
        if !contains_ci(sql, "_LOCK") {
            return Ok(None);
        }
        let Ok(toks) = nadb_sql::lexer::tokenize(sql) else { return Ok(None) };
        let word = |i: usize, x: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case(x));
        let sym = |i: usize, x: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(s)) if *s == x);
        // (A definition holds the call, not what it gives now: refused there.)
        if (word(0, "CREATE") && !word(1, "TEMPORARY")) || word(0, "ALTER") {
            return Ok(None);
        }
        let once = LOCK_CALLS.iter().take(3).map(|c| c.0).collect::<Vec<_>>();
        if (0..toks.len()).any(|i| once.iter().any(|c| word(i, c)) && sym(i + 1, "(")) {
            if !runs_once(&toks, &once) {
                return Err((1235, "42000", "GET_LOCK and RELEASE_LOCK are only supported yet in a SELECT, DO or SET that reads no table, outside CASE, AND, OR and WHERE".into()));
            }
            // Does the rest of the statement work? (A lock taken by one that
            // then fails would stay.)
            let dry = fill(sql, &toks, &LOCK_CALLS.map(|c| c.0));
            let texts = if word(0, "SET") { var_sets(&dry).into_iter().map(|v| put_vars(&v.1, &self.vars).unwrap_or(v.1)).collect() } else { vec![format!("SELECT {}", dry[toks[0].end..].trim_end_matches(';'))] };
            for t in texts {
                let t = if word(0, "SET") { format!("SELECT ({})", t) } else { t };
                let r = nadb_sql::parse_script(&t).map_err(|e| e.to_string()).and_then(|mut s| match s.pop().map(|s| s.stmt) {
                    Some(nadb_sql::ast::Stmt::Select(sel)) => {
                        nadb_sql::query::select(&sel, &nadb_sql::catalog::Catalog::default(), &Empty, &mut local_ctx(), &self.session()).map(|_| ())
                    }
                    _ => Ok(()),
                });
                if let Err(e) = r {
                    let (code, state) = error_code("statement", &e);
                    return Err((code, state, e));
                }
            }
        }
        let (mut out, mut at, mut i, mut depth) = (String::new(), 0, 0, 0i32);
        while i < toks.len() {
            let Some((name, op)) = LOCK_CALLS.into_iter().find(|c| word(i, c.0) && sym(i + 1, "(")) else {
                depth += i32::from(sym(i, "(")) - i32::from(sym(i, ")"));
                i += 1;
                continue;
            };
            // Its arguments, up to the bracket that ends them.
            let (mut j, mut d, mut from, mut args) = (i + 2, 0, i + 2, Vec::new());
            loop {
                if d == 0 && (sym(j, ",") || sym(j, ")")) {
                    if j > from {
                        args.push(&sql[toks[from].start..toks[j - 1].end]);
                    }
                    from = j + 1;
                    if sym(j, ")") {
                        break;
                    }
                }
                d += i32::from(sym(j, "(")) - i32::from(sym(j, ")"));
                j += 1;
                if j >= toks.len() {
                    return Ok(None); // (The parser says what is wrong.)
                }
            }
            if args.len() != match op { "get" => 2, "all" => 0, _ => 1 } {
                return Err((1582, "42000", format!("Incorrect parameter count in the call to native function '{}'", name)));
            }
            let mut vals = Vec::new();
            let mut ctx = local_ctx();
            for a in args {
                vals.push(self.value_of(a, &mut ctx).map_err(|e| (1235, "42000", format!("{}: {}", name, e)))?);
            }
            let v = self.lock(op, vals.first().and_then(|v| v.to_text()), vals.get(1).and_then(|v| v.as_f64()))?;
            // (A selected call keeps its text as the column's title.)
            let item = depth == 0 && word(0, "SELECT") && (i == 1 || sym(i - 1, ",")) && !(0..i).any(|k| word(k, "FROM"));
            let last = matches!(toks.get(j + 1).map(|t| &t.tok), None | Some(Tok::End | Tok::Sym("," | ";"))) || word(j + 1, "FROM");
            out.push_str(&sql[at..toks[i].start]);
            // (NULL too is a number here.)
            let ty = match (op, v.as_str()) {
                ("all" | "used", _) => Some("UNSIGNED"),
                (_, "null") => Some("SIGNED"),
                _ => None,
            };
            out.push_str(&ty.map_or(v.clone(), |ty| format!("CAST({} AS {})", v, ty)));
            if item && last {
                out.push_str(&format!(" AS `{}`", sql[toks[i].start..toks[j].end].replace('`', "``")));
            }
            at = toks[j].end;
            i = j + 1;
        }
        Ok((at > 0).then(|| out + &sql[at..]))
    }

    /// One lock function: its value as a literal.
    fn lock(&mut self, op: &str, name: Option<String>, secs: Option<f64>) -> Result<String, (u16, &'static str, String)> {
        let name = name.unwrap_or_default().to_lowercase();
        if name.chars().count() > 64 {
            return Err((4163, "42000", format!("User-level lock name '{}' should not exceed 64 characters.", name)));
        }
        if op != "all" && name.is_empty() {
            return Err((3057, "42000", format!("Incorrect user-level lock name '{}'.", name)));
        }
        let hex: String = if op == "all" { "-".into() } else { crate::server::hex(name.as_bytes()) };
        // A negative time waits without an end. In steps of a second, to
        // notice a client that went away.
        let secs = secs.unwrap_or(0.0);
        let end = (secs >= 0.0).then(|| std::time::Instant::now() + std::time::Duration::from_secs_f64(secs.round().min(1e8)));
        loop {
            let left = end.map_or(1000, |e| e.saturating_duration_since(std::time::Instant::now()).as_millis().min(1000));
            let ans = self.sql.line(&format!("LOCK {} {} {} {}", op, hex, left, self.id));
            let f = |k: &str| crate::field(&ans, k);
            if f("ok") != Some("true") {
                return Err(match f("error") {
                    Some("lock_deadlock") => (3058, "HY000", "Deadlock found when trying to get user-level lock; try rolling back transaction/releasing locks and restarting lock acquisition.".into()),
                    e => {
                        let (c, s) = error_code(e.unwrap_or(""), f("detail").unwrap_or(""));
                        (c, s, f("detail").or(e).unwrap_or("no answer").to_string())
                    }
                });
            }
            self.sql.pinned = f("held") != Some("0");
            if self.sql.pinned && self.lock_watch.is_none() {
                if let (Some(gone), Ok(client)) = (self.sql.link_lost(), self.io.w.tcp().try_clone()) {
                    let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
                    let alive = on.clone();
                    crate::locks::watch(client, Box::new(move || alive.load(std::sync::atomic::Ordering::Relaxed) && gone()));
                    self.lock_watch = Some(on);
                }
            } else if !self.sql.pinned {
                if let Some(w) = self.lock_watch.take() {
                    w.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let v = f("value").unwrap_or("null").to_string();
            if op != "get" || v == "1" || end.is_some_and(|e| e <= std::time::Instant::now()) {
                return Ok(v);
            }
            let gone = self.io.r.get_ref().gone();
            if gone || self.process.stopper().load(Ordering::Relaxed) {
                self.closing |= gone;
                return Err((1317, "70100", "Query execution was interrupted".into()));
            }
        }
    }

    /// The name of a time zone as the cluster's tables have it.
    fn zone_named(&mut self, name: &str) -> Result<String, (u16, &'static str, String)> {
        let unknown = || (1298, "HY000", format!("Unknown or incorrect time zone: '{}'", name));
        // (Not in the connection's transaction, which may be of before.)
        let (tx, due) = (self.sql.tx.take(), self.sql.due.take());
        let ans = self.sql.run("mysql", &format!("SELECT Name FROM time_zone_name WHERE Name = {}", crate::auth::lit(name)));
        (self.sql.tx, self.sql.due) = (tx, due);
        let j = parse_json(&ans);
        if let Some(J::Arr(rows)) = j.as_ref().and_then(|j| j.get("rows")) {
            let first = if let Some(J::Arr(r)) = rows.first() { r.first().and_then(|n| n.str()) } else { None };
            return first.map(String::from).ok_or_else(unknown);
        }
        if ans.contains("does not exist") {
            return Err(unknown());
        }
        Err((1105, "HY000", j.and_then(|j| j.get("detail").and_then(|d| d.str()).map(String::from)).unwrap_or(ans)))
    }

    /// Can a SELECT without a table be answered here? (Named time zones are
    /// in tables, too.)
    fn reads_nothing(&self, sel: &nadb_sql::ast::Select) -> bool {
        !nadb_sql::query::uses_subquery(sel) && !nadb_sql::tz::reads(sel, self.set.time_zone.1)
    }

    /// (What is run here does not ask the time: `reads_nothing`.)
    fn session(&self) -> nadb_sql::exec::Session {
        let mut s = nadb_sql::exec::Session { database: self.db.clone(), last_insert_id: self.last_insert_id, row_count: self.row_count, found_rows: self.rows_found, connection_id: self.id as u64, user: self.user.clone(), host: self.host.clone(), from: self.from.clone(), roles: Some(self.roles.clone()), no_fk_checks: self.sql.nofk, manual_commit: !self.autocommit, ..Default::default() };
        self.set.fill(&mut s);
        s.warnings = self.warned_before;
        s.database_collation = self.database_collation.clone();
        self.call.fill(&mut s);
        s.tls = self.tls().map(Arc::new);
        if s.offset == nadb_sql::tz::NAMED {
            s.offset = 0;
        }
        s
    }

    /// What this connection may say of TLS; None: the node has none.
    fn tls(&self) -> Option<nadb_sql::session::Tls> {
        let (cert, key) = tls::server()?.files.clone();
        let (version, cipher) = self.io.w.speaks().map(|(v, c)| (v.to_string(), c)).unwrap_or_default();
        Some(nadb_sql::session::Tls { required: tls::mode() == tls::Mode::Require, cert, key, version, cipher })
    }

    /// What the Peacekeeper needs to know of this connection to run `sql`:
    /// nothing, unless it asks (LAST_INSERT_ID(), USER(), @@autocommit).
    fn asks(&self, sql: &str) -> String {
        // (A view, a trigger and a procedure are their creator's.)
        const OF: [&str; 11] = ["variables", "view", "trigger", "procedure", "last_insert_id", "row_count", "found_rows", "connection_id", "user", "@@", "schema"];
        let low = sql.as_bytes();
        let has = |w: &str| crate::words::has(low, w.as_bytes());
        // (All of them in one pass: a bulk INSERT is long.)
        static OF_ME: std::sync::LazyLock<crate::words::Words> = std::sync::LazyLock::new(|| crate::words::Words::new(&OF));
        // (USER() and CURRENT_USER, and the table: not `user_id`, which half
        // of all statements have. In a database of the server's own many
        // tables begin so.)
        let own = ["information_schema", "performance_schema", "mysql", "sys"].iter().any(|d| self.db.eq_ignore_ascii_case(d));
        let named = || OF_ME.any_but(low, |w, next| !own && w == "user" && next.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 0x80..)));
        let show = sql.trim_start().get(..4).is_some_and(|w| w.eq_ignore_ascii_case("show"));
        // (Not one of those above: every text is full of its letters.)
        let event = || matches!(low.trim_ascii_start(), [b'c' | b'C' | b'a' | b'A' | b'/', ..]) && has("event");
        if !(show || named() || event()) {
            return String::new();
        }
        self.of_me(show || has("ssl") || has("tls") || has("secure_transport"))
    }

    /// ... and all of it.
    fn of_me(&self, tls: bool) -> String {
        let hex = |s: &str| crate::server::hex(s.as_bytes());
        let user = hex(&self.user);
        format!(" id:{} rc:{} fr:{} cid:{} user:{} host:{} from:{}{}{}{}{}{}", self.last_insert_id, self.row_count, self.rows_found, self.id, user, hex(&self.host), hex(&self.from), if self.autocommit { "" } else { " manual" }, if self.set.read_only { " ro" } else { "" }, if self.set.time_zone.0.is_empty() { String::new() } else { format!(" zone:{}", self.set.time_zone.0) }, self.set.sql_mode.as_ref().map(|m| format!(" sm:{}", hex(m))).unwrap_or_default(), if tls { self.tls().map(|t| format!(" tls:{}", hex(&t.text()))).unwrap_or_default() } else { String::new() })
            + &format!(" wc:{},{},{},{}", self.warned_before.0, self.warned_before.1, !self.set.no_notes as u8, self.set.errors_kept.unwrap_or(crate::warnings::SHOWN))
    }

    fn ok(&mut self, affected: u64, insert_id: u64, more: bool, info: &str) {
        self.row_count = affected as i64;
        // (A CALL has one OK, at its end.)
        if self.call.runs() {
            return;
        }
        let mut p = vec![0u8];
        lenenc(&mut p, affected);
        lenenc(&mut p, insert_id);
        p.extend_from_slice(&(self.status() | if more { ST_MORE_RESULTS } else { 0 }).to_le_bytes());
        p.extend_from_slice(&self.warnings().to_le_bytes());
        // (With its length, whatever the manual says of string<EOF>: MySQL sends
        // it so to every client, and Connector/J fails at an UPDATE without.)
        if !info.is_empty() {
            lenenc(&mut p, info.len() as u64);
            p.extend_from_slice(info.as_bytes());
        }
        self.io.put(&p);
    }

    /// The number the protocol has room for.
    fn warnings(&self) -> u16 {
        self.warned.n.min(u16::MAX as u64) as u16
    }

    /// The warnings an answer carries: the statement's, with what MySQL
    /// calls them.
    fn hear(&mut self, w: Warned) {
        let (mut left, mut n) = (Warned::default(), w.n);
        for x in w.list {
            if x.level == Level::Note && self.set.no_notes {
                n -= 1;
                continue;
            }
            let code = if x.code == 0 { error_code("statement", &x.text).0 } else { x.code };
            left.add(x.level, code, x.text);
        }
        left.n = n;
        self.warned.append(left);
    }

    fn hear_json(&mut self, j: &J) {
        let Some(w) = j.get("warned") else { return };
        let mut heard = Warned { n: w.get("n").map_or(0, |n| n.u64()), errors: w.get("errors").map_or(0, |n| n.u64()), list: Vec::new() };
        if let Some(J::Arr(list)) = w.get("list") {
            for x in list {
                if let J::Arr(x) = x {
                    if let [level, code, text] = &x[..] {
                        let level = level.str().and_then(Level::read).unwrap_or(Level::Warning);
                        heard.list.push(Warning { level, code: code.u64() as u16, text: text.str().unwrap_or("").into() });
                    }
                }
            }
        }
        self.hear(heard);
    }

    fn err(&mut self, code: u16, state: &str, msg: &str) {
        self.row_count = -1;
        self.refused = code;
        let mine = (code == 1146).then(|| msg.strip_prefix("table ")?.strip_suffix(" does not exist")).flatten().map(|t| format!("Table '{}' doesn't exist", t));
        let msg = mine.as_deref().unwrap_or(msg);
        if self.call.runs() {
            return self.call.caught(code, state, msg);
        }
        self.error_state = Some((self.warned.list.len(), state.into()));
        self.warned.add(Level::Error, code, msg);
        crate::metrics::failed(code);
        let mut p = vec![0xff];
        p.extend_from_slice(&code.to_le_bytes());
        p.push(b'#');
        p.extend_from_slice(state.as_bytes());
        p.extend_from_slice(msg.as_bytes());
        self.io.put(&p);
    }

    /// The end of the rows (and the answer to COM_SET_OPTION).
    fn end_packet(&self, more: bool) -> Vec<u8> {
        self.end_with(if more { ST_MORE_RESULTS } else { 0 })
    }

    fn end_with(&self, status: u16) -> Vec<u8> {
        let [a, b] = self.warnings().to_le_bytes();
        let [c, d] = (self.status() | status).to_le_bytes();
        // (As an OK packet: no rows changed, no id, then these in the other order.)
        if self.no_eof { vec![0xfe, 0, 0, c, d, a, b] } else { vec![0xfe, a, b, c, d] }
    }

    /// The end of a list of columns, for a client that waits for one.
    fn end_columns(&mut self) {
        if !self.no_eof {
            let p = self.end_packet(false);
            self.io.put(&p);
        }
    }

    /// The client's login has arrived: a place for it.
    fn place(&mut self) -> std::io::Result<Open> {
        if let Some(p) = Open::take() {
            return Ok(p);
        }
        self.err(FULL.0, "08004", FULL.1);
        self.io.flush()?;
        Err(std::io::Error::other("no place"))
    }

    fn handshake(&mut self, gate: &Arc<Gate>, pass: Pass) -> std::io::Result<Open> {
        // From the kernel: a guessable scramble would let a recorded login
        // be replayed.
        let salt = crate::auth::salt();
        let offered = CAPS | if tls::server().is_some() { SSL } else { 0 };
        let mut p = vec![10u8];
        p.extend_from_slice(nadb_sql::query::SERVER_VERSION.as_bytes());
        p.push(0);
        p.extend_from_slice(&self.id.to_le_bytes());
        p.extend_from_slice(&salt[..8]);
        p.push(0);
        p.extend_from_slice(&(offered as u16).to_le_bytes());
        p.push(255); // utf8mb4_0900_ai_ci
        p.extend_from_slice(&ST_AUTOCOMMIT.to_le_bytes());
        p.extend_from_slice(&((offered >> 16) as u16).to_le_bytes());
        p.push(21);
        p.extend_from_slice(&[0; 10]);
        p.extend_from_slice(&salt[8..]);
        p.push(0);
        p.extend_from_slice(b"mysql_native_password\0");
        self.io.seq = 0;
        self.io.put(&p);
        self.io.flush()?;
        let until = Instant::now() + LOGIN_TIME;
        let mut r = self.io.read_login(until)?;
        let caps = |r: &[u8]| r.get(..4).filter(|_| r.len() >= 32).map(|c| u32::from_le_bytes(c.try_into().unwrap())).ok_or_else(|| std::io::Error::other("short handshake response"));
        if caps(&r)? & SSL != 0 {
            let Some(t) = tls::server() else {
                self.err(1045, "28000", "this node runs with --tls off: connect without SSL");
                self.io.flush()?;
                return Err(std::io::Error::other("client wanted TLS"));
            };
            self.io.encrypt(&t.others, until)?;
            self.sql.client = Some(self.io.w.clone());
            // Now the same again, with the user name.
            r = self.io.read_login(until)?;
        } else if tls::mode() == tls::Mode::Require {
            self.err(3159, "HY000", "Connections using insecure transport are prohibited while --require_secure_transport=ON.");
            self.io.flush()?;
            return Err(std::io::Error::other("client without TLS"));
        }
        self.local_files = caps(&r)? & infile::LOCAL_FILES != 0;
        self.found_rows = caps(&r)? & 0x2 != 0;
        self.several = caps(&r)? & 0x0001_0000 != 0;
        self.no_eof = caps(&r)? & DEPRECATE_EOF != 0;
        self.call.client(caps(&r)?);
        // (Not at the gate from here on: with no Peacekeeper the accounts
        // take a while to read, and a whole pool of honest clients waits.)
        let mut place = self.place()?;
        drop(pass);
        let login = match parse_login(&r) {
            Ok(l) => l,
            Err(e) => {
                self.err(1043, "08S01", &format!("Bad handshake: {}", e));
                self.io.flush()?;
                return Err(std::io::Error::other("bad handshake"));
            }
        };
        self.user = login.user;
        self.ip = crate::link::ip_of(self.io.w.sock());
        self.from = crate::hosts::name(self.ip);
        // (latin1's, which old clients send, is none here.)
        if let Some(c) = nadb_sql::rare::CONNECTION.iter().find(|c| c.0 != 255 && c.0 == u16::from(login.names)) {
            self.set.rare.names = c.0;
        }
        if let Some(db) = login.db {
            self.db = db;
        }
        let plugin = login.plugin;
        let mut response = login.response;
        // Accounts (auth.rs): none defined = open, as before.
        let accounts = match self.accounts(true) {
            Ok(a) => a,
            Err((1045, e)) => {
                self.err(1045, "28000", &e);
                self.io.flush()?;
                return Err(std::io::Error::other("accounts lost"));
            }
            Err((_, e)) => {
                // Not "access denied": the password was never checked, and a
                // client would report wrong credentials for a leader change.
                self.err(1105, "HY000", &format!("accounts cannot be read now ({}); try again", e));
                self.io.flush()?;
                return Err(std::io::Error::other("accounts unreadable"));
            }
        };
        if let Some(accounts) = accounts {
            let found = crate::hosts::choose(&accounts, |a| (&a.user, &a.host), &self.user, self.ip).cloned();
            // (Also for a name that is not there: that is not to be told.)
            if plugin != "mysql_native_password" {
                // The client answered for another plugin (MySQL 8 clients
                // default to caching_sha2_password): ask for native.
                let mut sw = vec![0xfe];
                sw.extend_from_slice(b"mysql_native_password\0");
                sw.extend_from_slice(&salt);
                sw.push(0);
                self.io.put(&sw);
                self.io.flush()?;
                drop(place);
                let pass = gate.enter(self.io.w.tcp());
                response = self.io.read_login(Instant::now() + LOGIN_TIME)?;
                place = self.place()?;
                drop(pass);
            }
            if found.as_ref().is_some_and(|a| a.hash == crate::auth::LOCKED) {
                self.err(3118, "HY000", &format!("Access denied for user '{}'@'{}'. Account is locked.", self.user, self.from));
                self.io.flush()?;
                return Err(std::io::Error::other("account locked"));
            }
            let ok = found.as_ref().is_some_and(|a| crate::auth::verify(&salt, &response, &a.hash));
            if !ok {
                let using = if response.is_empty() { "NO" } else { "YES" };
                self.err(1045, "28000", &format!("Access denied for user '{}'@'{}' (using password: {})", self.user, self.from, using));
                self.io.flush()?;
                return Err(std::io::Error::other("access denied"));
            }
            (self.host, self.born) = found.map(|a| (a.host, a.born)).unwrap_or_else(|| ("%".into(), String::new()));
        } else if !crate::link::open_lan() && !crate::link::ip_of(self.io.w.sock()).is_loopback() {
            self.err(1045, "28000", "Access denied: there are no accounts yet, and until then only this node's own machine may connect. Create the first account there (or start the nodes with --insecure-lan)");
            self.io.flush()?;
            return Err(std::io::Error::other("no accounts yet"));
        } else {
            self.open_login = true;
        }
        let db = self.db.clone();
        if let Err((code, msg)) = self.start_roles().and_then(|_| if db.is_empty() { Ok(()) } else { self.select_db(db) }) {
            self.err(code, state_of(code), &msg);
            self.io.flush()?;
            return Err(std::io::Error::other("database unavailable"));
        }
        self.io.w.sock().set_read_timeout(None)?;
        self.process.login(&self.user, &self.host);
        self.process.sleeps(&self.db);
        self.ok(0, 0, false, "");
        self.io.flush()?;
        Ok(place)
    }

    /// The accounts, or None when there are none (the port is then open).
    /// A read: transient answers (an election, a dropped connection) are
    /// retried for up to 10 s, so a login during a leader change waits
    /// rather than being refused. (Not `wait`: asked once.)
    /// Err: what it says, and its code as a statement's error.
    fn accounts(&mut self, wait: bool) -> Result<Option<Vec<Named>>, (u16, String)> {
        // (One statement's limit in all, not one per try: a login with no
        // majority waited 10 s plus a round.)
        let until = if wait { crate::look::until().unwrap_or_else(|| Instant::now() + crate::look::limit()) } else { Instant::now() };
        // Not in the connection's transaction, nor within the time its last
        // SELECT had (max_execution_time): one lost with its leader made
        // every later look fail, and COMMIT never said so (review of d7be548).
        let (tx, due) = (self.sql.tx.take(), self.sql.due.take());
        let ans = loop {
            let mut ans = self.sql.read(crate::auth::SYSTEM_DB, "SELECT user, host, auth_string, created, id FROM users");
            if ans.contains("nknown column") {
                // (A table from before there were ids: auth::ADD_ID.)
                ans = self.sql.read(crate::auth::SYSTEM_DB, "SELECT user, host, auth_string, created, '' FROM users");
            }
            let err = parse_json(&ans).and_then(|j| j.get("error").and_then(|e| e.str()).map(String::from));
            let transient = matches!(err.as_deref(), Some("connection_lost" | "no_peacekeeper" | "not_leader" | "retry" | "busy" | "timeout"));
            if !transient || std::time::Instant::now() >= until {
                break ans;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };
        (self.sql.tx, self.sql.due) = (tx, due);
        let j = parse_json(&ans).ok_or((1105, "unreadable answer".to_string()))?;
        if j.get("ok") != Some(&J::Bool(true)) {
            let detail = j.get("detail").and_then(|d| d.str()).or_else(|| j.get("error").and_then(|d| d.str())).unwrap_or("").to_string();
            if detail.contains("does not exist") || detail.contains("no_table") {
                let (tx, due) = (self.sql.tx.take(), self.sql.due.take());
                let lost = crate::auth::lost(&mut self.sql);
                (self.sql.tx, self.sql.due) = (tx, due);
                return lost.map(|()| None);
            }
            let kind = j.get("error").and_then(|e| e.str()).unwrap_or("");
            return Err((error_code(kind, &detail.to_ascii_lowercase()).0, detail));
        }
        let mut out = Vec::new();
        if let Some(J::Arr(rows)) = j.get("rows") {
            for r in rows {
                if let J::Arr(c) = r {
                    let t = |k: usize| c.get(k).and_then(|v| v.str()).unwrap_or("").to_string();
                    out.push(Named { user: t(0), host: t(1), hash: t(2), born: nadb_sql::acl::born(&t(3), &t(4)) });
                }
            }
        }
        // (Roles alone do not close the port: nobody could log in.)
        Ok(if out.iter().all(|a| a.hash == crate::auth::LOCKED) { None } else { Some(out) })
    }

    /// The account and its active roles, for each statement it sends: the
    /// Peacekeeper checks what they may do (access.rs), and runs what this
    /// port asks for itself without. (Nothing while no account exists.)
    fn acts_as(&self) -> String {
        if self.open_login {
            return UNNAMED.into();
        }
        let hex = |s: &str| crate::server::hex(s.as_bytes());
        format!(" as:{}@{} ip:{} born:{} roles:{}{}", hex(&self.user), hex(&self.host), self.ip, hex(&self.born), hex(&self.roles), self.token_now().map(|t| format!(" token:{}", t.text())).unwrap_or_default()) + &self.call.acts()
    }

    /// The token that counts now: the statement's, else the open
    /// transaction's, else the session's.
    fn token_now(&self) -> Option<&Token> {
        let of_tx = self.token_tx.as_ref().filter(|t| self.sql.tx == Some(t.0)).map(|t| &t.1);
        self.token_here.as_ref().or(of_tx).or(self.token.as_ref())
    }

    /// SET LOCAL | SESSION nadb.token: looked at now, so one that is not
    /// good is refused here. Then none is left, not the one before.
    fn set_token(&mut self, st: Result<crate::rowsec::SetToken, String>, more: bool) -> bool {
        use crate::rowsec::SetToken;
        let st = match st {
            Ok(s) => s,
            Err(e) => {
                // (As good as one that was refused.)
                (self.token, self.token_tx) = (None, None);
                self.err(1231, "42000", &e);
                return false;
            }
        };
        let session = matches!(st, SetToken::Session(_));
        self.token_here = None;
        let some = match st {
            SetToken::Session(t) => {
                self.token = t;
                self.token.is_some()
            }
            SetToken::Local(t) => {
                self.token_tx = None;
                if self.sql.tx.is_none() && (self.autocommit || !self.begin_tx(more, false, false)) {
                    if self.autocommit {
                        self.err(1231, "42000", "SET LOCAL nadb.token holds for a transaction, and none is open: BEGIN first, or send the token with the statement");
                    }
                    return false;
                }
                self.token_tx = self.sql.tx.zip(t);
                self.token_tx.is_some()
            }
        };
        if some {
            if self.open_login {
                (self.token, self.token_tx) = (None, None);
                self.err(1227, "42000", NO_ACCOUNT);
                return false;
            }
            // (One of the transaction would hide a new one of the session.)
            let other = if session { self.token_tx.take() } else { None };
            let ans = self.run_checked("main", "SELECT 1", None);
            if session {
                self.token_tx = other;
            }
            if crate::field(&ans, "ok") != Some("true") {
                (self.token, self.token_tx) = (None, None);
                self.lost_tx(&ans);
                return self.answer(&ans, false, more, false);
            }
        }
        self.ok(0, 0, more, "");
        true
    }

    /// Is the open transaction gone by this answer?
    fn lost_tx(&mut self, ans: &str) {
        if self.sql.tx.is_some() && (ans.contains("\"error\":\"transaction_lost\"") || ans.contains("\"error\":\"conflict\"")) {
            self.sql.tx = None;
            self.in_tx = false;
        }
    }

    /// Run a statement of the client's, with its account's rights. `given`:
    /// what `sql` says, if it was parsed already. (Its rights are asked of
    /// that where it runs, as of one parsed there.)
    fn run_checked(&mut self, db: &str, sql: &str, given: Option<nadb_sql::ast::Stmt>) -> String {
        let silent = self.sql.who.is_empty();
        let reads = sql.trim_start().get(..6).is_some_and(|w| w.eq_ignore_ascii_case("select"));
        let known = if reads { self.tells.1 } else { self.tells.0 };
        if silent && known {
            self.sql.who = self.of_me(false);
        }
        // (The Peacekeeper says who it is then: the definer.)
        if silent && self.sql.who.is_empty() && self.call.acting() {
            self.sql.who = self.of_me(false);
        }
        let mut ans = self.run_as_asked(db, sql, given);
        // (Nothing was written. From now on this connection says it at once.)
        if silent && !known && ans.starts_with("{\"ok\":false") && ans.contains(nadb_sql::triggers::UNTOLD) {
            *(if reads { &mut self.tells.1 } else { &mut self.tells.0 }) = true;
            self.sql.who = self.of_me(false);
            ans = self.run_as_asked(db, sql, None);
        }
        if silent {
            self.sql.who.clear();
        }
        // MySQL always has the tables of the time zones; here they come with
        // the first statement that names one (mysql_tzinfo_to_sql | mysql).
        // (Empty ones, and it is asked for its rights again.)
        if self.sql.tx.is_none() && ans.starts_with("{\"ok\":false") && ans.contains("mysql.time_zone") && ans.contains("exist") {
            if nadb_sql::tz::TABLES.iter().all(|t| self.sql.run("mysql", t).contains("\"ok\":true")) {
                return self.run_as_asked(db, sql, None);
            }
        }
        ans
    }

    fn run_as_asked(&mut self, db: &str, sql: &str, given: Option<nadb_sql::ast::Stmt>) -> String {
        self.sql.access = self.acts_as() + self.call.asks();
        // (`db` is one of the server's then: DATABASE() is NULL.)
        const NONE: &str = " nodb";
        if self.db.is_empty() {
            self.sql.opts.push_str(NONE);
        }
        let ans = self.sql.run_given(db, sql, given);
        if self.sql.opts.ends_with(NONE) {
            self.sql.opts.truncate(self.sql.opts.len() - NONE.len());
        }
        self.sql.access.clear();
        self.closing |= self.open_login && ans.contains("\"code\":1045");
        // (Written by hand, not with CREATE USER: seen as this node's own
        // change at the latest when its client has the answer.)
        if self.wrote_accounts && self.sql.tx.is_none() {
            self.wrote_accounts = false;
            crate::accounts::changed();
        }
        ans
    }

    /// The roles a session starts with.
    fn start_roles(&mut self) -> Result<(), (u16, String)> {
        self.roles = "NONE".into();
        if !self.open_login {
            let acl = self.read_accounts(&mut Vec::new()).map_err(|e| (1105, format!("accounts cannot be read now ({}); try again", e)))?;
            let me = (self.user.clone(), self.host.clone());
            if acl.account(&me).is_some_and(|a| a.locked()) {
                return Err((3118, format!("Access denied for user '{}'@'{}'. Account is locked.", self.user, self.from)));
            }
            self.roles = nadb_sql::acl::role_list(&acl.at_login(&me));
        }
        Ok(())
    }

    fn select_db(&mut self, db: String) -> Result<(), (u16, String)> {
        let collation = self.may_use(&db)?;
        self.use_db(db);
        self.database_collation = Some(collation);
        Ok(())
    }

    /// Check without changing the session (also for SHOW TABLE STATUS).
    fn may_use(&mut self, db: &str) -> Result<String, (u16, String)> {
        if db.chars().count() > 64 {
            return Err((1059, format!("Identifier name '{}' is too long", db)));
        }
        // The Peacekeeper checks rights and existence together. This node
        // can be behind a CREATE or DROP just acknowledged on another one.
        let ans = self.run_checked("main", &format!("USE `{}`", db.replace('`', "``")), Some(nadb_sql::ast::Stmt::Use(db.into())));
        if ans.starts_with("{\"ok\":true") {
            if let Some(co) = parse_json(&ans).and_then(|j| j.get("database_collation")?.str().map(String::from)) {
                return Ok(co);
            }
            // (A Peacekeeper of up to 0.1.5 keeps no names: none is refused.)
            return Ok(nadb_sql::catalog::Database::default().collation);
        }
        // A timeout or a leader change is not evidence that the name exists.
        let j = parse_json(&ans);
        let code = j.as_ref().and_then(|j| j.get("code")).map_or(1105, |c| c.u64() as u16);
        let msg = j.as_ref().and_then(|j| j.get("detail")).and_then(|d| d.str()).unwrap_or("Cannot check the database now, try again");
        Err((code, msg.to_string()))
    }

    /// Accounts, roles and grants as they are (in the open transaction, if
    /// there is one). `missing`: the tables that are not there yet.
    fn read_accounts(&mut self, missing: &mut Vec<&'static str>) -> Result<nadb_sql::acl::Acl, String> {
        crate::accounts::read(&mut self.sql, missing)
    }

    /// Statements about accounts, roles and grants (auth.rs reads them,
    /// accounts.rs says what they do). An open transaction is committed
    /// first, as MySQL does.
    fn account_stmt(&mut self, st: Result<crate::auth::UserStmt, String>, more: bool) -> bool {
        use crate::auth::UserStmt;
        let st = match st.map(|s| s.for_me(&(self.user.clone(), self.host.clone()))) {
            Ok(s) => s,
            Err(e) => {
                let code = if e.starts_with("nadb does not run") { 1235 } else if e.starts_with("Illegal GRANT/REVOKE") { 1144 } else if e.starts_with("Variable '") { 1231 } else { 1064 };
                self.err(code, "42000", &e);
                return false;
            }
        };
        let asks = matches!(st, UserStmt::ShowGrants(..) | UserStmt::ShowCreateUser(_) | UserStmt::SetRole(_)) || matches!(&st, UserStmt::Row(r) if r.asks());
        // MySQL commits an open transaction before an account statement
        // (review of 1104ecb: it was set aside, then lost when the session
        // was cut off by the first account it had created).
        if !asks && self.sql.tx.is_some() && !self.end_tx("COMMIT", more) {
            return false;
        }
        // Read now, not in the transaction that is open.
        let (tx, due) = (self.sql.tx.take(), self.sql.due.take());
        let res = if asks { self.ask_accounts(&st) } else { self.change_accounts(&st).map(|_| None) };
        (self.sql.tx, self.sql.due) = (tx, due);
        match res {
            Ok(Some(json)) => self.answer(&json, false, more, false),
            Ok(None) => {
                if let UserStmt::Create { host, .. } = &st {
                    if crate::hosts::never(host) {
                        self.warned.add(Level::Warning, 1105, format!("nobody can log in as this account: no address fits the host '{}' (nadb looks up no host names)", host));
                    }
                }
                self.ok(0, 0, more, "");
                true
            }
            Err((code, msg)) => {
                self.closing |= self.open_login && code == 1045;
                self.err(code, state_of(code), &msg);
                false
            }
        }
    }

    /// Is its account still the one for its address?
    fn still(&self, acl: &nadb_sql::acl::Acl) -> Result<(), (u16, String)> {
        still(acl, self.open_login, &(self.user.clone(), self.host.clone()), &self.born, self.ip)
    }

    /// What this connection may do, by `acl`.
    fn my_access(&self, acl: &nadb_sql::acl::Acl) -> std::sync::Arc<nadb_sql::acl::Access> {
        access(acl, self.open_login, &(self.user.clone(), self.host.clone()), &self.roles)
    }

    /// SHOW GRANTS and SET ROLE.
    fn ask_accounts(&mut self, st: &crate::auth::UserStmt) -> Result<Option<String>, (u16, String)> {
        use crate::auth::UserStmt;
        let acl = self.read_accounts(&mut Vec::new()).map_err(|e| (1105, format!("accounts cannot be read now ({}); try again", e)))?;
        self.still(&acl)?;
        let me = self.my_access(&acl);
        let plan = crate::accounts::Plan { acl: &acl, me: &me, db: &self.db, before_grants: false, columns: None, table: None };
        let no = |d: nadb_sql::access::Denied| (d.code, d.text);
        match st {
            UserStmt::SetRole(which) => {
                self.roles = plan.set_role(which).map_err(no)?;
                Ok(None)
            }
            UserStmt::ShowCreateUser(w) => {
                let definition = plan.show_create_user(w).map_err(no)?;
                let rs = nadb_sql::query::ResultSet {
                    columns: vec![nadb_sql::query::Column::computed(format!("CREATE USER for {}@{}", w.0, w.1))],
                    rows: vec![vec![nadb_sql::value::Value::Text(definition)]],
                    ..Default::default()
                };
                Ok(Some(crate::server::result_json(&rs, 0, 0, &Default::default())))
            }
            UserStmt::ShowGrants(who, using) => {
                let (w, lines) = plan.show_grants(who, using).map_err(no)?;
                let esc = crate::server::esc;
                Ok(Some(format!(
                    "{{\"ok\":true,\"columns\":[{{\"name\":\"Grants for {}@{}\",\"table\":\"\",\"type\":null}}],\"rows\":[{}],\"count\":{}}}",
                    esc(&w.0), esc(&w.1),
                    lines.iter().map(|l| format!("[\"{}\"]", esc(l))).collect::<Vec<_>>().join(","),
                    lines.len()
                )))
            }
            UserStmt::Row(r) => {
                plan.admin("CREATE USER").map_err(no)?;
                let (names, rows) = crate::rowsec::show(r, &acl, &self.db);
                let list = |v: Vec<String>| format!("[{}]", v.iter().map(|x| format!("\"{}\"", crate::server::esc(x))).collect::<Vec<_>>().join(","));
                let cols: Vec<String> = names.iter().map(|n| format!("{{\"name\":\"{}\",\"table\":\"\",\"type\":null}}", n)).collect();
                let n = rows.len();
                Ok(Some(format!("{{\"ok\":true,\"columns\":[{}],\"rows\":[{}],\"count\":{}}}", cols.join(","), rows.into_iter().map(list).collect::<Vec<_>>().join(","), n)))
            }
            _ => Ok(None),
        }
    }

    /// The statements that change accounts.
    fn change_accounts(&mut self, st: &crate::auth::UserStmt) -> Result<(), (u16, String)> {
        let (user, host, born, roles) = (self.user.clone(), self.host.clone(), self.born.clone(), self.roles.clone());
        let me = (user, host);
        let (open, ip) = (self.open_login, self.ip);
        let who = |acl: &nadb_sql::acl::Acl| {
            still(acl, open, &me, &born, ip)?;
            Ok(access(acl, open, &me, &roles))
        };
        crate::accounts::change(&mut self.sql, self.id, &self.db, st, &who, false)
    }

    fn serve(&mut self) -> std::io::Result<()> {
        loop {
            self.wait_with_cursors()?;
            let p = self.io.read()?;
            let Some((&cmd, body)) = p.split_first() else { continue };
            crate::look::begin();
            // (Statements are asked for themselves (`one`), long data below;
            // to close one needs no account.)
            if !matches!(cmd, 0x01 | 0x03 | 0x17 | 0x18 | 0x19) && !self.still_in(false, true) {
                self.io.flush()?;
                if self.closing {
                    return Ok(());
                }
                continue;
            }
            match cmd {
                0x01 => return Ok(()),
                0x0e => self.ok(0, 0, false, ""),
                0x1f => {
                    // COM_RESET_CONNECTION: as a new session (pools reset a
                    // connection before handing it on). An open transaction
                    // is rolled back, never carried to the next user.
                    if self.sql.tx.is_some() {
                        let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
                        let _ = self.sql.run(&db, "ROLLBACK");
                    }
                    if self.sql.pinned {
                        let _ = self.lock("all", None, None);
                    }
                    self.sql.tx = None;
                    self.drop_temporary();
                    (self.token, self.token_tx, self.token_here) = (None, None, None);
                    self.sql.nofk = false;
                    self.in_tx = false;
                    self.autocommit = true;
                    self.set = Default::default();
                    self.error_state = None;
                    self.warned = Default::default();
                    self.sql.opts.clear();
                    self.vars.clear();
                    self.vars_held = Default::default();
                    self.last_insert_id = 0;
                    self.stmts.clear();
                    self.named.clear();
                    match self.start_roles() {
                        Ok(()) => self.ok(0, 0, false, ""),
                        Err((code, msg)) => self.err(code, state_of(code), &msg),
                    }
                }
                0x02 => {
                    let db = String::from_utf8_lossy(body).into_owned();
                    match self.select_db(db) {
                        Ok(()) => self.ok(0, 0, false, ""),
                        Err((code, msg)) => self.err(code, state_of(code), &msg),
                    }
                }
                0x03 => {
                    match crate::rawtext::text(body) {
                        Ok(text) => self.query(&text, None),
                        Err(e) => self.err(1300, "HY000", &e),
                    };
                }
                0x16 => {
                    // Limits per connection (review of 2e9d8d7: prepared text
                    // and long data grew without bound, also on a stale open
                    // login after accounts existed).
                    if self.stmts.len() + self.named.len() >= MAX_STMTS {
                        self.err(1461, "42000", &format!("Can't create more than max_prepared_stmt_count statements (current value: {})", MAX_STMTS));
                    } else if self.prepared_bytes().0 + body.len() > MAX_STMT_TEXT {
                        self.err(1153, "08S01", "Got a packet bigger than 'max_allowed_packet' bytes (prepared statements on this connection)");
                    } else if let Err(e) = crate::rawtext::text(body) {
                        self.err(1300, "HY000", &e);
                    } else {
                    let sent = crate::rawtext::text(body).unwrap_or_default();
                    match self.prepare(&sent, false) {
                    Err((code, state, msg)) => self.err(code, state, &msg),
                    Ok((of, at, places, typed, columns)) => {
                    self.error_state = None;
                    self.warned = said_by_words(of.text());
                    let n = at.len();
                    let id = self.next_stmt;
                    self.next_stmt += 1;
                    self.stmts.insert(id, Prepared { of, typed, places, at, types: Vec::new(), long: HashMap::new(), too_long: false, long_lost: false, cursor: None });
                    let mut r = vec![0u8];
                    r.extend_from_slice(&id.to_le_bytes());
                    let cols = match columns.as_ref().and_then(|j| j.get("columns")) {
                        Some(J::Arr(c)) => c.as_slice(),
                        _ => &[],
                    };
                    r.extend_from_slice(&(cols.len() as u16).to_le_bytes());
                    r.extend_from_slice(&(n as u16).to_le_bytes());
                    r.push(0);
                    r.extend_from_slice(&self.warnings().to_le_bytes());
                    self.io.put(&r);
                    if n > 0 {
                        let t = col_type(None, &[]);
                        for _ in 0..n {
                            let mut d = Vec::new();
                            column_def(&mut d, "", "", "?", &t);
                            self.io.put(&d);
                        }
                        self.end_columns();
                    }
                    if let Some(j) = columns.as_ref().filter(|_| !cols.is_empty()) {
                        self.column_defs(cols, &column_types(cols, &rows_of(j), &[]));
                        self.end_columns();
                    }
                    }
                    }
                    }
                }
                0x17 => {
                    if body.len() < 9 {
                        self.err(1210, "HY000", "malformed COM_STMT_EXECUTE");
                    } else {
                        let id = u32::from_le_bytes(body[0..4].try_into().unwrap());
                        match self.stmts.get_mut(&id) {
                            None => self.err(1243, "HY000", "unknown prepared statement"),
                            Some(st) if st.long_lost => {
                                st.long_lost = false;
                                st.long.clear();
                                self.err(1105, "HY000", "long data for this statement was not kept (accounts could not be read when it arrived); send it again");
                            }
                            Some(st) if st.too_long => {
                                st.too_long = false;
                                st.long.clear();
                                self.err(1153, "08S01", &format!("Got a packet bigger than 'max_allowed_packet' bytes (long data over {} MiB on this connection)", MAX_LONG_DATA >> 20));
                            }
                            Some(st) => {
                                let n = st.at.len();
                                let lits = if n == 0 { Ok(Vec::new()) } else { decode_params(&body[9..], n, &mut st.types, &st.long) };
                                st.long.clear();
                                st.cursor = None;
                                match lits {
                                    Ok(l) => {
                                        let seq = self.io.seq;
                                        let sent: Vec<_> = st.types.iter().zip(&l).map(|(t, l)| typed::sent(t.0, l)).collect();
                                        st.typed.unsigned = st.types.iter().map(|t| t.1).collect();
                                        self.hold_answer(body[4]);
                                        while let Some(st) = self.stmts.get_mut(&id) {
                                            let l = if n == 0 { Vec::new() } else {
                                                match st.typed.literals(st.of.text(), &st.at, &st.places, st.of.db(), &self.temps, &sent, l.clone(), self.set.sql_mode.as_deref()) {
                                                    Ok(l) => kept(&st.places, &sent, l),
                                                    Err((code, state, e)) => {
                                                        // (As one_here does for a statement that runs.)
                                                        self.warned_before = (self.warned.n, self.warned.errors);
                                                        self.error_state = None;
                                                        self.warned = Warned::default();
                                                        self.err(code, state, &e);
                                                        break;
                                                    }
                                                }
                                            };
                                            self.typed_at = st.typed.at;
                                            let sql = bind(st.of.text(), &st.at, &st.places, &l, &st.typed.titles);
                                            let of = st.of.clone();
                                            self.refused = 0;
                                            let at = st.at.clone();
                                            let text = of.clone();
                                            self.with_marks(text.text(), &at, |c| c.as_prepared(of, |c| c.query(&sql, Some(()))));
                                            let (again, undo) = self.ran_with();
                                            if let (Some(unknown), Some(st)) = (undo, self.stmts.get_mut(&id)) {
                                                st.typed.undo(unknown);
                                            }
                                            if !again {
                                                break;
                                            }
                                        }
                                        self.open_cursor(id, seq);
                                    }
                                    Err(e) => self.err(1210, "HY000", &e),
                                }
                            }
                        }
                    }
                }
                0x18 => {
                    // COM_STMT_SEND_LONG_DATA: no answer.
                    if body.len() >= 6 {
                        let id = u32::from_le_bytes(body[0..4].try_into().unwrap());
                        let p = u16::from_le_bytes([body[4], body[5]]) as usize;
                        // No answer to this packet, so a refusal shows at execute.
                        // If the accounts cannot be looked at when they changed (they are
                        // unreadable) the chunk is not kept, and the statement
                        // must not run without it: the next execute is refused
                        // (review of 9eae8b2: it ran with the plain parameter).
                        if !self.still_in(false, false) {
                            if self.closing {
                                return Ok(());
                            }
                            if let Some(st) = self.stmts.get_mut(&id) {
                                st.long.clear();
                                st.long_lost = true;
                            }
                        } else if self.prepared_bytes().1 + body.len() - 6 > MAX_LONG_DATA {
                            if let Some(st) = self.stmts.get_mut(&id) {
                                st.long.clear();
                                st.too_long = true;
                            }
                        } else if let Some(st) = self.stmts.get_mut(&id) {
                            st.long.entry(p).or_default().extend_from_slice(&body[6..]);
                        }
                    }
                    continue;
                }
                0x19 => {
                    if body.len() >= 4 {
                        self.stmts.remove(&u32::from_le_bytes(body[0..4].try_into().unwrap()));
                    }
                    continue; // COM_STMT_CLOSE: no answer
                }
                0x1a => {
                    if body.len() >= 4 {
                        if let Some(st) = self.stmts.get_mut(&u32::from_le_bytes(body[0..4].try_into().unwrap())) {
                            st.long.clear();
                            st.too_long = false;
                            st.long_lost = false;
                            st.cursor = None;
                        }
                    }
                    self.ok(0, 0, false, "");
                }
                0x1c => self.fetch(body),
                // COM_SET_OPTION: several statements in one packet, on or off.
                0x1b => match body {
                    [on @ (0 | 1), 0] => {
                        self.several = *on == 0;
                        let p = self.end_packet(false);
                        self.io.put(&p);
                    }
                    _ => self.err(1047, "08S01", "Unknown command"),
                },
                0x11 => self.err(1047, "08S01", "COM_CHANGE_USER is not supported yet"),
                other => self.err(1047, "08S01", &format!("command 0x{:02x} is not supported", other)),
            }
            // (Before its answer is sent: a client that has it finds it so.)
            self.process.sleeps(&self.db);
            self.io.flush()?;
            // (Its locks are gone with the Peacekeeper that gave them.)
            self.closing |= self.sql.dropped;
            if self.closing {
                return Ok(());
            }
        }
    }

    /// Run a COM_QUERY text (possibly several statements). `binary` = answer
    /// result sets in the prepared-statement row format.
    fn query(&mut self, text: &str, binary: Option<()>) {
        let mut stmts: Vec<&str> = nadb_sql::split::split_str(text);
        if stmts.is_empty() {
            self.err(1065, "42000", "Query was empty");
            return;
        }
        // (A comment after the last `;` is an answer of its own only to a
        // client that may get several, and never of a prepared statement.)
        while stmts.len() > 1 && (binary.is_some() || !self.several) && nadb_sql::parse_script(stmts[stmts.len() - 1]).is_ok_and(|s| s.is_empty()) {
            stmts.pop();
        }
        // (As MySQL, before the first one runs: what is put into a query by an
        // injection must not become a statement of its own.)
        if let (false, Some(second)) = (self.several, stmts.get(1)) {
            // (A routine's body is no second statement: say that there are none.)
            if let Some(e) = crate::refusal::told(stmts[0]) {
                return self.err(1235, "42000", &e);
            }
            let near: String = second.trim_start().chars().take(80).collect();
            return self.err(1064, "42000", &format!("You have an error in your SQL syntax near '{near}': this connection did not ask for several statements in one query (CLIENT_MULTI_STATEMENTS)"));
        }
        let n = stmts.len();
        for (k, s) in stmts.iter().enumerate() {
            let more = k + 1 < n;
            // (A prepared one was read at the prepare, with the sql_mode of then.)
            let mode = self.set.sql_mode.as_deref().filter(|_| binary.is_none());
            let s = match nadb_sql::ansi::read(s.trim().trim_end_matches(';'), mode) {
                Ok(s) => s,
                Err(e) => return self.err(unread(&e), "42000", &e),
            };
            // (The first goes on with the packet's look, which its accounts
            // were looked at in: one limit, not one and a tenth.)
            if k > 0 {
                crate::look::begin();
            }
            // This is the only path that may request a client file. No
            // prepared execution, routine, expanded variable or second
            // statement can supply its name.
            if binary.is_none() && n == 1 && !self.call.runs() && infile::is_load(&s) {
                self.local_file(&s);
                return;
            }
            if !self.one(&s, binary.is_some(), more) {
                return; // an error ends a multi-statement batch
            }
        }
    }

    /// Is this still the connection of the account it logged in as (or are
    /// there still none)? Asked before everything it does, also what never
    /// reaches the Peacekeeper, which asks the same where a statement runs.
    /// Looks at the accounts when `due`, or when they changed since the last
    /// look (accounts::changes; a node that is not told looks again after a
    /// second). `answer` false for packets MySQL never answers (long data).
    fn still_in(&mut self, due: bool, answer: bool) -> bool {
        let changes = crate::accounts::changes();
        let same = self.looked.is_some_and(|l| l.1 == changes);
        if same && !due && (crate::accounts::in_step() || self.looked.is_some_and(|l| l.0.elapsed() < Duration::from_secs(1))) {
            return true;
        }
        // (With an account, what was so when this node was last told holds
        // on while there is no Peacekeeper: it can still ask for the time.)
        let holds = same && !self.open_login;
        // (Then a short look: the statement has its own limit to find a
        // Peacekeeper in, and one statement waits one limit, not two.)
        if holds {
            self.sql.short = Some(Duration::from_millis(crate::STATEMENT_LIMIT_MS.load(Ordering::Relaxed) / 10));
        }
        let (code, text) = match self.accounts(!holds) {
            Ok(None) if self.open_login => {
                self.looked = Some((Instant::now(), changes));
                return true;
            }
            Ok(Some(_)) if self.open_login => {
                self.closing = true;
                (1045, crate::auth::NOW_CLOSED.to_string())
            }
            Ok(all) => {
                let all = all.unwrap_or_default();
                if crate::hosts::choose(&all, |a| (&a.user, &a.host), &self.user, self.ip).is_some_and(|a| a.host == self.host && a.born == self.born) {
                    self.looked = Some((Instant::now(), changes));
                    return true;
                }
                // (Others may wait for what it holds.)
                if self.sql.pinned {
                    let _ = self.lock("all", None, None);
                }
                (1045, crate::hosts::ended(&(self.user.clone(), self.host.clone()), self.ip))
            }
            Err(_) if holds => {
                self.looked = Some((Instant::now(), changes));
                return true;
            }
            // (Before the statement was sent: it did not run, whatever
            // happened to the look. 1205 says so, and that it may be tried
            // again.)
            Err((code, e)) if matches!(code, 1053 | 1205) => (1205, format!("the statement did not run: no Peacekeeper with a majority to read the accounts from ({})", e)),
            Err((_, e)) => (1105, format!("accounts cannot be read now ({}); try again", e)),
        };
        if answer {
            self.err(code, state_of(code), &text);
        }
        false
    }

    /// Run a prepared statement with what it keeps of the session. Only what
    /// is put in for it is taken out again: what the statement itself changes
    /// in the session (`use_db`, `use_names`) goes to `aside`, and stays.
    fn as_prepared<R>(&mut self, of: Kept, run: impl FnOnce(&mut Self) -> R) -> R {
        // (No prepared statement runs another one.)
        let own = Aside { db: std::mem::replace(&mut self.db, of.db().to_string()), names: std::mem::replace(&mut self.set.rare.names, of.names()) };
        let other = own.names != of.names();
        self.set.rare.shown = other.then_some(own.names);
        self.aside = Some(own);
        // (What the Peacekeeper is told of the settings.)
        if other {
            self.sql.opts = self.set.frame();
        }
        let ran = run(self);
        self.set.rare.shown = None;
        if let Some(own) = self.aside.take() {
            (self.db, self.set.rare.names) = (own.db, own.names);
        }
        // (Anew: an INSERT may have used up SET insert_id.)
        if other || self.set.rare.names != of.names() {
            self.sql.opts = self.set.frame();
        }
        ran
    }

    /// The session's database from now on.
    fn use_db(&mut self, db: String) {
        self.dropped_database = db.is_empty();
        match &mut self.aside {
            Some(own) => own.db = db,
            None => self.db = db,
        }
    }

    /// The session's collation_connection from now on.
    fn use_names(&mut self, names: u16) {
        match &mut self.aside {
            Some(own) => own.names = names,
            None => self.set.rare.names = names,
        }
    }

    /// Bytes this connection holds in prepared statements (text and long data).
    fn prepared_bytes(&self) -> (usize, usize) {
        let text = self.stmts.values().map(|p| &p.of).chain(self.named.values().map(|t| &t.1)).map(|k| k.text().len()).sum();
        let long = self.stmts.values().flat_map(|p| p.long.values()).map(|v| v.len()).sum();
        (text, long)
    }

    /// SHOW TABLE STATUS: of a database this account has a right in. (It is
    /// run as a query on information_schema, which shows none of others.)
    fn table_status(&mut self, sql: &str) -> Result<(), (u16, String)> {
        let Some(ask) = nadb_sql::showstatus::TableStatus::of(sql) else { return Ok(()) };
        match ask.db.unwrap_or_else(|| self.db.clone()) {
            db if db.is_empty() => Err((1046, "No database selected".into())),
            db => self.may_use(&db).map(|_| ()),
        }
    }

    /// (nadb has no PROCESS and no CONNECTION_ADMIN: this stands for both.)
    fn manages_accounts(&mut self) -> bool {
        self.read_accounts(&mut Vec::new()).is_ok_and(|acl| self.still(&acl).is_ok() && self.my_access(&acl).allows("CREATE USER", "*", None))
    }

    /// SHOW PROCESSLIST, or a query on information_schema.PROCESSLIST: from
    /// this node's connections, here. An account sees its own; one that may
    /// manage accounts (CREATE USER on *.*: nadb has no PROCESS) sees all.
    /// None if `st` is something else.
    fn processlist(&mut self, st: &nadb_sql::ast::Stmt) -> Option<Result<nadb_sql::query::ResultSet, String>> {
        use nadb_sql::ast::{Show, Stmt};
        use nadb_sql::infoschema::{is_info_schema, with_processes, PROCESSLIST};
        let text;
        let of = match st {
            Stmt::Show(Show::Processlist { full }) => {
                // (Without FULL: the first 100 characters.)
                text = format!("SELECT ID AS Id, USER AS User, HOST AS Host, DB AS db, COMMAND AS Command, TIME AS Time, IF(ID = CONNECTION_ID(), 'init', STATE) AS State, {} AS Info FROM information_schema.PROCESSLIST ORDER BY ID", if *full { "INFO" } else { "LEFT(INFO, 100)" });
                &nadb_sql::parse_script(&text).ok()?.pop()?.stmt
            }
            st => {
                let inner = if let Stmt::Show(Show::Explain { stmt, .. }) = st { &**stmt } else { st };
                let tables = nadb_sql::query::tables_of_stmt(inner);
                let (mine, others): (Vec<_>, Vec<_>) = tables.into_iter().partition(|t| is_info_schema(t.db.as_deref().unwrap_or(&self.db)) && t.name.eq_ignore_ascii_case(PROCESSLIST));
                if mine.is_empty() {
                    return None;
                }
                if !others.is_empty() || !matches!(inner, Stmt::Select(_)) {
                    return Some(Err("information_schema.PROCESSLIST together with other tables is not supported yet: it is each node's own".into()));
                }
                st
            }
        };
        let who = (self.user.clone(), self.host.clone());
        let all = self.manages_accounts();
        let rows = crate::processes::rows((!all).then_some((&who.0, &who.1)));
        let (cat, s, mut ctx) = (nadb_sql::catalog::Catalog::default(), self.session(), local_ctx());
        let run = || match of {
            Stmt::Select(sel) => nadb_sql::query::select_limited(sel, &cat, &Empty, &mut ctx, &s),
            Stmt::Show(Show::Explain { stmt, refused }) => nadb_sql::query::explain::explain(stmt, refused.as_deref(), &cat, &Empty, &mut ctx, &s),
            _ => Err("not a query".into()),
        };
        let mut res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| with_processes(rows, run))).unwrap_or_else(|p| Err(crate::server::panic_detail(p)));
        if let (Ok(rs), Stmt::Show(Show::Processlist { .. })) = (&mut res, st) {
            // The types drivers get from MySQL.
            use nadb_sql::value::{Kind, TextMode};
            for (c, chars) in rs.columns.iter_mut().zip([0, 32, 255, 64, 16, 0, 30, if matches!(st, Stmt::Show(Show::Processlist { full: true })) { 65_535 } else { 100 }]) {
                c.kind = Some(match c.name.as_str() {
                    "Id" => Kind::Int { bits: 64, unsigned: true },
                    "Time" => Kind::Int { bits: 32, unsigned: false },
                    _ => Kind::Text { max_chars: Some(chars), max_bytes: None, mode: TextMode::default(), members: None, cs: nadb_sql::value::Charset::Full, fixed: false },
                });
            }
        }
        Some(res)
    }

    /// One statement; false if it answered with an error.
    fn one(&mut self, sql: &str, binary: bool, more: bool) -> bool {
        // (What is done may be ended also by who is no longer the one.)
        if !(self.in_tx && ends_tx(sql)) && !self.still_in(false, true) {
            return false;
        }
        self.with_token(sql, binary, more, false)
    }

    /// A statement that another one became: what was said so far stays.
    /// The parameters of a statement that is prepared now, typed.
    fn typed_now(&mut self, index: Option<u64>, sql: &str, at: &[usize], places: &[Place]) -> Result<typed::Typed, (u16, &'static str, String)> {
        let mut typed = typed::Typed::default();
        if let Some(index) = index.filter(|_| !at.is_empty()) {
            typed.first(index, sql, at, places, &self.db, &self.temps).map_err(|e| (1205, "HY000", e.to_string()))?;
        }
        Ok(typed)
    }

    /// After an execution: is it sent again, and do its values leave nothing
    /// behind (`Typed::undo`)?
    fn ran_with(&mut self) -> (bool, Option<bool>) {
        let (again, unknown) = (self.typed_again(), matches!(self.refused, 1049 | 1054 | 1146 | 1222 | 1271 | 1356));
        (again, (again || unknown || self.refused == 1525).then_some(unknown))
    }

    /// Was its statement sent back because a table changed since its
    /// parameters were typed? (It was prepared before the change, so they
    /// keep the types they have, as in MySQL.) Then this node waits for that
    /// change at the next look (`Home::catalog`), and it is sent again.
    fn typed_again(&mut self) -> bool {
        self.typed_at = None;
        let Some(index) = self.moved.take() else {
            self.moves = 0;
            return false;
        };
        self.moves += 1;
        if self.moves > 20 {
            self.moves = 0;
            self.err(1205, "HY000", typed::BEHIND);
            return false;
        }
        crate::server::DEFINED.fetch_max(index, Ordering::AcqRel);
        true
    }

    fn one_inner(&mut self, sql: &str, binary: bool, more: bool) -> bool {
        self.with_token(sql, binary, more, true)
    }

    fn with_token(&mut self, sql: &str, binary: bool, more: bool, told: bool) -> bool {
        let command = if binary { "Execute" } else { "Query" };
        // The token first: it is in no text from here on.
        let (sql, token) = match crate::rowsec::take_hint(sql) {
            Ok(x) => x,
            Err(e) => {
                self.process.runs(command, &self.db, "<a token hint that cannot be read>");
                self.err(1064, "42000", &format!("You have an error in your SQL syntax: {}", e));
                return false;
            }
        };
        if self.call.runs() {
            self.process.runs(command, &self.db, &nadb_sql::parser::procedure::as_written(&sql));
        } else {
            self.process.runs(command, &self.db, &sql);
        }
        if token.is_some() && self.open_login {
            self.err(1227, "42000", NO_ACCOUNT);
            return false;
        }
        // (EXECUTE runs another statement: with the token it came with.)
        let new = token.is_some();
        let before = if new { std::mem::replace(&mut self.token_here, token) } else { None };
        let done = if told { self.one_told(&sql, binary, more) } else { self.one_here(&sql, binary, more) };
        if new {
            self.token_here = before;
        }
        done
    }

    fn one_here(&mut self, sql: &str, binary: bool, more: bool) -> bool {
        if let Some(answer) = crate::diagnostics::asked(sql, &self.vars, &self.warned, self.set.errors_kept.unwrap_or(crate::warnings::SHOWN), self.row_count, self.error_state.as_ref()) {
            use crate::diagnostics::Answer;
            let mut rows = self.row_count;
            match answer {
                Answer::Set(changes) => {
                    let before = self.vars.clone();
                    self.vars.extend(changes);
                    if let Err(e) = self.hold_vars() {
                        self.vars = before;
                        let _ = self.hold_vars();
                        self.err(1038, "HY001", &e);
                        return false;
                    }
                }
                Answer::Invalid => {
                    self.warned.add(Level::Error, 1758, "Invalid condition number");
                    rows = -1;
                }
                Answer::Syntax | Answer::Stacked | Answer::TooBig => {
                    self.warned = Warned::default();
                    let (code, state, text) = match answer {
                        Answer::Stacked => (3004, "0Z002", "GET STACKED DIAGNOSTICS when handler not active"),
                        Answer::TooBig => (1038, "HY001", "Too much data for user variables"),
                        _ => (1064, "42000", "You have an error in your GET DIAGNOSTICS syntax"),
                    };
                    self.err(code, state, text);
                    return false;
                }
            }
            self.ok(0, 0, more, "");
            self.row_count = rows;
            return true;
        }
        if let Some(ask) = crate::warnings::asked(sql) {
            let ask = match ask {
                _ if binary => {
                    self.err(1295, "HY000", "This command is not supported in the prepared statement protocol yet");
                    return false;
                }
                Err(e) => {
                    self.err(1064, "42000", &e);
                    return false;
                }
                Ok(ask) => ask,
            };
            let rs = crate::warnings::answer(&ask, &self.warned, self.set.errors_kept.unwrap_or(crate::warnings::SHOWN));
            // (The list stays; the packets of this answer say 0.)
            let kept = std::mem::take(&mut self.warned);
            let done = self.answer(&crate::server::result_json(&rs, 0, 0, &Default::default()), false, more, false);
            self.warned = kept;
            return done;
        }
        self.error_state = None;
        self.warned_before = (self.warned.n, self.warned.errors);
        self.warned = Warned::default();
        // (Of a prepared statement, PREPARE said it.)
        if !binary {
            self.warned = said_by_words(sql);
        }
        self.one_told(sql, binary, more)
    }

    /// Does it run? Not if it does not act as in MySQL and that is refused
    /// (`differences`); or it does, with a warning.
    fn as_in_mysql(&mut self, sql: &str, ways: crate::differences::Ways) -> bool {
        use crate::differences::{told, Way};
        let found = told(sql, ways);
        if let Some((d, _)) = found.iter().find(|(_, way)| *way == Way::Refuse) {
            self.err(1235, "42000", &d.text());
            return false;
        }
        for (d, _) in found {
            self.warned.add(Level::Warning, 1235, d.text());
        }
        true
    }

    /// The user variables, and nadb_differences if `sql` names it.
    fn vars_for(&self, sql: &str) -> std::borrow::Cow<'_, HashMap<String, String>> {
        if !sql.contains("@@") || !contains_ci(sql, "nadb_differences") {
            return std::borrow::Cow::Borrowed(&self.vars);
        }
        let mut vars = self.vars.clone();
        let node = crate::differences::node();
        for scope in ["", "session.", "local.", "global."] {
            let ways = if scope == "global." { node } else { self.set.differences.unwrap_or(node) };
            vars.insert(format!("@@{}nadb_differences", scope), quote(ways.to_string().as_bytes()));
        }
        std::borrow::Cow::Owned(vars)
    }

    /// `sql` with the values of its variables. None: as it is.
    fn with_variables(&self, sql: &str) -> Result<Option<String>, (u16, &'static str, String)> {
        // Resolve this connection's EXPLAIN setting and this node's file
        // switch before sending a query to another node.
        if !(sql.contains("@@") && (contains_ci(sql, "explain_format") || contains_ci(sql, "local_infile") || contains_ci(sql, "secure_file_priv"))) {
            return Ok(put_named(sql, &self.vars_for(sql), true));
        }
        if nadb_sql::lexer::tokenize(sql).is_ok_and(|ts| ts.iter().any(|t| matches!(&t.tok, nadb_sql::lexer::Tok::Word(w) if w.eq_ignore_ascii_case("@@session.local_infile") || w.eq_ignore_ascii_case("@@local.local_infile")))) {
            return Err((1238, "HY000", "Variable 'local_infile' is a GLOBAL variable".into()));
        }
        let mut vars = self.vars_for(sql).into_owned();
        let enabled = nadb_sql::query::LOCAL_INFILE.load(Ordering::Relaxed) as u8;
        for name in ["@@local_infile", "@@global.local_infile"] {
            vars.insert(name.into(), enabled.to_string());
        }
        for name in ["@@secure_file_priv", "@@global.secure_file_priv"] {
            vars.insert(name.into(), nadb_sql::query::SECURE_FILE_PRIV.get().map_or("NULL".into(), |d| quote(format!("{}/", d).as_bytes())));
        }
        for scope in ["", "session.", "local.", "global."] {
            let name = if scope == "global." { "TREE" } else { self.set.explain.name() };
            vars.insert(format!("@@{}explain_format", scope), quote(name.as_bytes()));
        }
        Ok(put_named(sql, &vars, true))
    }

    fn one_told(&mut self, sql: &str, binary: bool, more: bool) -> bool {
        let began = Instant::now();
        let acct = crate::auth::parse(sql).or_else(|| crate::auth::parse_grant(sql));
        // Logged in while no account existed: always a fresh look before account and grant statements, and what
        // names the system database: a stale session could DELETE the first
        // account directly (review of 9b5ea9c) or read the password hashes.
        // (For the others the Peacekeeper looks too, where they run.)
        let first = sql.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("").to_ascii_uppercase();
        let plain_read = matches!(first.as_str(), "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN");
        let system = self.db.eq_ignore_ascii_case(crate::auth::SYSTEM_DB) || contains_ci(sql, crate::auth::SYSTEM_DB);
        self.wrote_accounts |= system && !plain_read;
        if self.open_login && (acct.is_some() || system) && !self.still_in(true, true) {
            return false;
        }
        if let Some(st) = crate::rowsec::set_token(sql) {
            return self.set_token(st, more);
        }
        let (due, misplaced) = statement_due(sql, self.set.exec_max);
        self.sql.due = due;
        if misplaced {
            self.warned.add(Level::Warning, 3125, "MAX_EXECUTION_TIME hint is supported by top-level standalone SELECT statements only");
        }
        if let Some(w) = ["PREPARE", "EXECUTE", "DEALLOCATE", "DROP"].into_iter().find(|w| first == *w) {
            match self.named_stmt(w, sql) {
                Ok(None) => {}
                Ok(Some(None)) => {
                    self.ok(0, 0, more, "");
                    return true;
                }
                Ok(Some(Some((text, of, key)))) => {
                    self.refused = 0;
                    let ok = self.as_prepared(of, |c| c.one_inner(&text, binary, more));
                    let (again, undo) = self.ran_with();
                    if let (Some(unknown), Some((typed, _))) = (undo, self.named.get_mut(&key)) {
                        typed.undo(unknown);
                    }
                    return if again { self.one_inner(sql, binary, more) } else { ok };
                }
                Err((code, state, msg)) => {
                    self.err(code, state, &msg);
                    return false;
                }
            }
        }
        if first == "CALL" {
            return self.call(sql, binary, more);
        }
        if first == "KILL" {
            return match self.kill(sql) {
                Ok(()) => {
                    self.ok(0, 0, more, "");
                    true
                }
                Err((code, state, msg)) => {
                    self.err(code, state, &msg);
                    false
                }
            };
        }
        // (A body keeps its @variables: they are what they are when it runs.)
        let body = first == "CREATE" && nadb_sql::parser::trigger::begins(sql);
        if acct.is_none() && !body {
            match crate::uservars::plan(sql) {
                None => {}
                Some(Err(())) => {
                    self.err(1235, "42000", crate::uservars::REFUSED);
                    return false;
                }
                Some(Ok(crate::uservars::Plan::Items(items))) => {
                    return match self.assigned(items) {
                        Ok(text) => self.one_inner(&text, binary, more),
                        Err(ans) => self.answer(&ans, false, more, false),
                    };
                }
                Some(Ok(crate::uservars::Plan::Into { sql, names })) => {
                    self.into = Some(names);
                    let done = self.one_inner(&sql, binary, more);
                    self.into = None;
                    return done;
                }
                Some(Ok(crate::uservars::Plan::Reads { sql, sets, many })) => {
                    self.assigns = Some((sets, many));
                    let done = self.one_inner(&sql, binary, more);
                    self.assigns = None;
                    return done;
                }
            }
        }
        // (Here each statement comes by once, however it was sent.)
        let ways = self.set.differences.unwrap_or_else(crate::differences::node);
        if ways.any() && acct.is_none() && !self.as_in_mysql(sql, ways) {
            return false;
        }
        let with_vars = if acct.is_some() || body { Ok(None) } else { self.with_variables(sql) };
        let with_vars = match with_vars {
            Ok(v) => v,
            Err((code, state, msg)) => {
                self.err(code, state, &msg);
                return false;
            }
        };
        let sql = with_vars.as_deref().unwrap_or(sql);
        if self.sql.lost_locks() {
            self.err(1053, "08S01", crate::LOCKS_LOST);
            return false;
        }
        let with_locks = match self.with_locks(sql) {
            Ok(s) => s,
            Err((code, state, msg)) => {
                self.err(code, state, &msg);
                return false;
            }
        };
        let sql = with_locks.as_deref().unwrap_or(sql);
        // DO: a SELECT whose answer is not sent.
        if let Some(rest) = sql.trim_start().get(..3).filter(|w| w.get(..2).is_some_and(|d| d.eq_ignore_ascii_case("DO")) && w.ends_with(char::is_whitespace)).map(|_| &sql.trim_start()[3..]) {
            let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
            let text = format!("SELECT {}", rest);
            // (With a token it is the Peacekeeper that knows what it says.)
            let local = match nadb_sql::Parser::new(&text).and_then(|p| p.in_db(&db).next_stmt()).map(|o| o.map(|p| p.stmt)) {
                Ok(Some(nadb_sql::ast::Stmt::Select(sel))) if sel.from.is_none() && self.token_now().is_none() && self.reads_nothing(&sel) => Some(self.select_here(&sel)),
                _ => None,
            };
            let ans = match local {
                Some(Ok(ans)) => ans,
                Some(Err(e)) => crate::server::statement_error(&e),
                None => self.run_checked(&db, &text, None),
            };
            if crate::field(&ans, "ok") == Some("true") {
                if let Some(j) = parse_json(&ans).filter(|_| ans.contains("\"warned\"")) {
                    self.hear_json(&j);
                }
                if let Some(n) = crate::field(&ans, "said_id").and_then(|n| n.parse().ok()) {
                    self.last_insert_id = n;
                }
                self.ok(0, 0, more, "");
                return true;
            }
            return self.answer(&ans, false, more, false);
        }
        if let Some(st) = acct {
            self.looked = None; // it may create the first account
            if self.set.read_only && !sql.trim_start().get(..4).is_some_and(|w| w.eq_ignore_ascii_case("SHOW")) {
                let (code, state, text) = crate::settings::READ_ONLY;
                self.err(code, state, text);
                return false;
            }
            return self.account_stmt(st, more);
        }
        let (format, traditional) = crate::plan_format::request(sql, self.set.explain);
        let sql = traditional.as_deref().unwrap_or(sql);
        let mut parsed = nadb_store::cpu::in_turn(sql.len() >= LARGE_TEXT, || nadb_sql::template::parse(sql, &self.db));
        let parsed_text = sql;
        use nadb_sql::ast::Stmt;
        if matches!(&parsed, Ok(Some(Stmt::Select(_)))) && contains_ci(sql, "STATUS") && contains_ci(sql, "SHOW") {
            if let Err((code, msg)) = self.table_status(sql) {
                self.err(code, state_of(code), &msg);
                return false;
            }
        }
        if let Ok(Some(st)) = &parsed {
            if let Stmt::Show(sh @ nadb_sql::ast::Show::Variables { .. }) = st {
                let s = self.session();
                if let Ok(mut rs) = nadb_sql::query::show_stmt(sh, &Default::default(), &Empty, &s) {
                    rs.rows.truncate(s.select_limit.unwrap_or(u64::MAX) as usize);
                    return self.answer(&crate::server::result_json(&rs, 0, 0, &Default::default()), binary, more, false);
                }
            }
            let may = !matches!(st, Stmt::Insert(i) if i.select.is_none());
            match if may && contains_ci(sql, "PROCESSLIST") { self.processlist(st) } else { None } {
                None => {}
                Some(Ok(rs)) => {
                    let ans = crate::server::result_json(&rs, 0, 0, &Default::default());
                    let shown = crate::plan_format::present(st, format, &ans);
                    return self.answer(shown.as_deref().unwrap_or(&ans), binary, more, false);
                }
                Some(Err(e)) => {
                    let (code, state) = error_code("statement", &e);
                    self.err(code, state, &e);
                    return false;
                }
            }
        }
        let schema = match &parsed {
            Ok(Some(Stmt::CreateDatabase { name, .. } | Stmt::AlterDatabase { name: Some(name), .. } | Stmt::DropDatabase { name, .. } | Stmt::Show(nadb_sql::ast::Show::CreateDatabase { name, .. }))) => Some(name),
            _ => None,
        };
        if let Some(name) = schema.filter(|n| n.chars().count() > 64) {
            self.err(1059, "42000", &format!("Identifier name '{}' is too long", name));
            return false;
        }
        // (Here too: a Peacekeeper of up to 0.1.5 does not look.)
        if let Ok(Some(st @ (Stmt::CreateDatabase { .. } | Stmt::AlterDatabase { .. } | Stmt::DropDatabase { .. }))) = &parsed {
            let may = || crate::direct::HOME.get().and_then(|h| h.1.catalog()).is_none_or(|c| nadb_sql::access::check(st, &c.1, &c.1.acl, &self.session(), &self.my_access(&c.1.acl)).is_ok());
            if let Some(d) = nadb_sql::guard::statement(st, &self.session()).filter(|_| may()) {
                self.err(d.code, state_of(d.code), &d.text);
                return false;
            }
        }
        // (Prepared while no database was chosen: it never takes a later one.)
        // An unnamed ALTER DATABASE must never target the internal
        // fallback database that a connection without a selection uses.
        if self.db.is_empty() && matches!(&parsed, Ok(Some(st)) if (self.dropped_database || self.aside.is_some() || matches!(st, Stmt::AlterDatabase { .. })) && nadb_sql::placed::needs_database(st)) {
            self.err(1046, "3D000", "No database selected");
            return false;
        }
        match &parsed {
            Ok(Some(Stmt::Use(db))) => {
                if let Err((code, msg)) = self.select_db(db.clone()) {
                    self.err(code, state_of(code), &msg);
                    return false;
                }
                self.ok(0, 0, more, "");
                return true;
            }
            Ok(Some(Stmt::Begin)) => {
                let access = match crate::settings::begins(sql) {
                    Ok(a) => a,
                    Err(e) => {
                        self.err(1064, "42000", &e);
                        return false;
                    }
                };
                // MySQL commits an open transaction when a new one begins.
                if self.sql.tx.is_some() && !self.end_tx("COMMIT", more) {
                    return false;
                }
                self.set.next = access.or(self.set.next);
                return self.begin_tx(more, true, crate::settings::with_snapshot(sql));
            }
            Ok(Some(Stmt::Commit | Stmt::Rollback)) if crate::settings::ends(sql) != crate::settings::End::Plain => {
                let what = if matches!(&parsed, Ok(Some(Stmt::Commit))) { "COMMIT" } else { "ROLLBACK" };
                let read_only = self.tx_read_only;
                let end = crate::settings::ends(sql);
                if end == crate::settings::End::Unknown {
                    self.err(1064, "42000", &format!("You have an error in your SQL syntax: {} takes WORK, AND [NO] CHAIN and [NO] RELEASE", what));
                    return false;
                }
                let was = self.sql.tx.is_some();
                if was && !self.end_tx(what, more) {
                    return false;
                }
                self.closing |= end == crate::settings::End::Release;
                // (AND CHAIN: the next begins at once, as this one was.)
                if end == crate::settings::End::Chain && was {
                    self.set.next = Some(read_only);
                    return self.begin_tx(more, true, false);
                }
                return self.ok_after(more);
            }
            Ok(Some(Stmt::Commit | Stmt::Rollback)) if self.sql.tx.is_none() => {
                (self.set.next, self.set.next_isolation) = (None, None);
                self.ok(0, 0, more, "");
                return true;
            }
            Ok(Some(Stmt::Commit)) => {
                if !self.autocommit {
                    // autocommit=0: the next statement opens the next transaction.
                    let ok = self.sql.tx.is_none() || self.end_tx("COMMIT", true);
                    if ok {
                        self.ok(0, 0, more, "");
                    }
                    return ok;
                }
                if self.sql.tx.is_none() {
                    self.ok(0, 0, more, "");
                    return true;
                }
                return self.end_tx("COMMIT", more) && self.ok_after(more);
            }
            Ok(Some(Stmt::Rollback)) => {
                if self.sql.tx.is_none() {
                    self.ok(0, 0, more, "");
                    return true;
                }
                return self.end_tx("ROLLBACK", more) && self.ok_after(more);
            }
            Ok(Some(Stmt::Other(w))) if w == "SET" => {
                // The user variables first: each is worked out from the values
                // before the statement, and if one fails nothing is set.
                let mut set = Vec::new();
                let mut ctx = local_ctx();
                for (name, text) in var_sets(sql) {
                    let text = put_vars(&text, &self.vars_for(&text)).unwrap_or(text);
                    let local = match self.value_of(&text, &mut ctx) {
                        Err(e) if e.starts_with("only an expression") => match self.value_read(&text) {
                            Ok(v) => Ok(v),
                            Err(ans) => return self.answer(&ans, false, more, false),
                        },
                        v => v.map(|v| self.collated(&text, nadb_sql::query::literal_text(&v))),
                    };
                    match local {
                        Ok(v) => set.push((name, v)),
                        // (A dump saves settings nadb may not have.)
                        Err(e) if e.starts_with("unknown column @@") => set.push((name, "NULL".into())),
                        Err(e) => {
                            // By kind, as every other path (review of 3c371ac: POW(-2,0.5)
                            // said 1235, MySQL 1690); what nadb cannot set yet stays 1235.
                            let (code, state) = if e.starts_with("only an expression") { (1235, "42000") } else { error_code("statement", &e) };
                            self.err(code, state, &e);
                            return false;
                        }
                    }
                }
                // Assignments read token by token (review of dee7926: a
                // substring test let SET @note='autocommit=1' commit).
                let changes = match crate::settings::changes(sql, &mut |t| self.value_of(&put_vars(t, &self.vars_for(t)).unwrap_or_else(|| t.to_string()), &mut ctx)) {
                    Ok(c) => c,
                    Err((code, state, e)) => {
                        self.err(code, state, &e);
                        return false;
                    }
                };
                use crate::settings::Change;
                if changes.iter().any(|c| matches!(c, Change::LocalInfile(_))) && (self.call.runs() || !self.manages_accounts()) {
                    self.err(1227, "42000", "Access denied; you need the CREATE USER privilege to change local_infile");
                    return false;
                }
                let mut changes = changes;
                for c in &mut changes {
                    if let Change::TimeZone(n, nadb_sql::tz::NAMED) = c {
                        match self.zone_named(n) {
                            Ok(name) => *n = name,
                            Err((code, state, e)) => {
                                self.err(code, state, &e);
                                return false;
                            }
                        }
                    }
                }
                if self.sql.tx.is_some() && changes.iter().any(|c| matches!(c, Change::ReadOnly { next: true, .. } | Change::Isolation { next: true, .. })) {
                    self.err(1568, "25001", "Transaction characteristics can't be changed while a transaction is in progress");
                    return false;
                }
                if !set.is_empty() {
                    let before = self.vars.clone();
                    for (name, v) in set {
                        let v = crate::uservars::after(self.vars.get(&name), v);
                        self.vars.insert(name, v);
                    }
                    if let Err(e) = self.hold_vars() {
                        self.vars = before;
                        let _ = self.hold_vars();
                        self.err(1038, "HY001", &e);
                        return false;
                    }
                }
                for c in changes {
                    match c {
                        Change::LocalInfile(on) => nadb_sql::query::LOCAL_INFILE.store(on, Ordering::Relaxed),
                        Change::ForeignKeys(on) => self.sql.nofk = !on,
                        Change::SqlMode(m) => {
                            let has = |n: &str| m.split(',').any(|w| w == n);
                            let parts = ["NO_ZERO_DATE", "NO_ZERO_IN_DATE", "ERROR_FOR_DIVISION_BY_ZERO"].into_iter().filter(|n| has(n)).count();
                            if parts != if has("STRICT_TRANS_TABLES") || has("STRICT_ALL_TABLES") { 3 } else { 0 } {
                                self.warned.add(Level::Warning, 3135, "'NO_ZERO_DATE', 'NO_ZERO_IN_DATE' and 'ERROR_FOR_DIVISION_BY_ZERO' sql modes should be used with strict mode. They will be merged with strict mode in a future release.");
                            }
                            self.set.sql_mode = Some(m)
                        }
                        Change::Cipher(m) => self.set.cipher = m,
                        Change::ConcatMax(n) => self.set.concat_max = if n == nadb_sql::session::CONCAT_MAX { 0 } else { n },
                        Change::SelectLimit(n) => self.set.select_limit = (n < u64::MAX).then_some(n),
                        Change::SafeUpdates(on) => self.set.safe_updates = on,
                        Change::Stamp(n) => self.set.stamp = n,
                        Change::Explain(format) => self.set.explain = format,
                        Change::Rare("names", n) => self.use_names(n as u16),
                        Change::Rare(name, n) => crate::settings::set_rare(&mut self.set.rare, name, n),
                        Change::ExecMax(n) => self.set.exec_max = n,
                        Change::Notes(on) => self.set.no_notes = !on,
                        Change::Differences(ways) => self.set.differences = ways,
                        Change::ErrorsKept(n) => self.set.errors_kept = Some(n),
                        Change::Adjusted(name, v) => self.warned.add(Level::Warning, 1292, format!("Truncated incorrect {} value: '{}'", name, v)),
                        Change::TimeZone(n, off) => self.set.time_zone = (n, off),
                        Change::ReadOnly { next: true, on } => self.set.next = Some(on),
                        Change::ReadOnly { on, .. } => (self.set.read_only, self.set.next) = (on, None),
                        Change::Isolation { next: true, level } => self.set.next_isolation = Some(level),
                        Change::Isolation { level, .. } => (self.set.isolation, self.set.next_isolation) = (level, None),
                        Change::Autocommit(false) => self.autocommit = false,
                        Change::Autocommit(true) if !self.autocommit => {
                            // Turning autocommit back on commits the open transaction.
                            self.autocommit = true;
                            if self.sql.tx.is_some() && !self.end_tx("COMMIT", more) {
                                return false;
                            }
                        }
                        Change::Autocommit(true) => {}
                    }
                }
                self.sql.opts = self.set.frame();
                self.hear(ctx.more.warned());
                self.ok(0, 0, more, "");
                return true;
            }
            Ok(Some(Stmt::Savepoint(_) | Stmt::RollbackTo(_) | Stmt::ReleaseSavepoint(_))) => {
                if !self.autocommit && self.sql.tx.is_none() && !self.begin_tx(more, false, false) {
                    return false;
                }
                if self.sql.tx.is_none() {
                    // Outside a transaction a savepoint holds nothing (as MySQL).
                    if let Ok(Some(Stmt::RollbackTo(n) | Stmt::ReleaseSavepoint(n))) = &parsed {
                        self.err(1305, "42000", &format!("SAVEPOINT {} does not exist", n));
                        return false;
                    }
                    self.ok(0, 0, more, "");
                    return true;
                }
                let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
                let ans = self.sql.run(&db, sql);
                if ans.contains("\"ok\":true") {
                    self.ok(0, 0, more, "");
                    return true;
                }
                if ans.contains("transaction_lost") {
                    self.sql.tx = None;
                    self.in_tx = false;
                }
                return self.answer(&ans, false, more, false);
            }
            // (With a token it is the Peacekeeper that knows what it says.)
            Ok(Some(Stmt::Select(sel))) if sel.from.is_none() && self.token_now().is_none() && self.reads_nothing(sel) => {
                // Session-only: answer here, with this connection's session.
                match self.select_here(sel) {
                    Ok(json) => return self.answer(&json, binary, more, false),
                    Err(e) => {
                        let (code, state) = error_code("statement", &e);
                        self.err(code, state, &e);
                        return false;
                    }
                }
            }
            Ok(Some(Stmt::Other(w))) => {
                let w = w.as_str();
                // (ALTER TABLE t DISABLE | ENABLE KEYS: around the rows of
                // every table in a mysqldump file.)
                if matches!(w, "LOCK" | "UNLOCK" | "SAVEPOINT" | "RELEASE" | "FLUSH") || (w == "ALTER" && (crate::restore::harmless(w, sql) || as_it_is(sql))) {
                    self.ok(0, 0, more, "");
                    return true;
                }
                let verb = crate::check::shape(&crate::check::words(sql.as_bytes())).verb;
                if w == "DROP" && matches!(verb.as_str(), "DROP TRIGGER" | "DROP EVENT") && contains_ci(sql, "IF EXISTS") {
                    // There are none (mysqldump writes it before each CREATE).
                    self.ok(0, 0, more, "");
                    return true;
                }
                if KNOWN.contains(&w) {
                    let told = crate::refusal::told(sql).unwrap_or_else(|| format!("nadb does not run {} statements yet", if verb.is_empty() { w } else { &verb }));
                    self.err(1235, "42000", &told);
                } else {
                    self.err(1064, "42000", &format!("You have an error in your SQL syntax near '{}'", sql.chars().take(60).collect::<String>()));
                }
                return false;
            }
            _ => {}
        }
        // Not read, and known not to be here: no syntax error.
        if let Some(told) = parsed.as_ref().err().and_then(|e| crate::refusal::unread(sql, &e.to_string())) {
            self.err(1235, "42000", &told);
            return false;
        }
        // DDL commits what is open first (as MySQL).
        // (And CHECK TABLE and its like.)
        if self.sql.tx.is_some() && matches!(&parsed, Ok(Some(st)) if st.is_ddl() || matches!(st, Stmt::Show(nadb_sql::ast::Show::Upkeep(op, _)) if !op.checksum())) && !self.end_tx("COMMIT", more) {
            return false;
        }
        let ddl = matches!(&parsed, Ok(Some(st)) if st.is_ddl());
        // READ ONLY: the open transaction's, or the one this statement would
        // be. (SET TRANSACTION does not stop a CREATE: it commits first.)
        let read_only = if self.sql.tx.is_some() { self.tx_read_only } else if ddl { self.set.read_only } else { self.set.next_read_only() };
        if read_only && matches!(&parsed, Ok(Some(st)) if crate::settings::writes(st)) {
            let (code, state, text) = crate::settings::READ_ONLY;
            self.err(code, state, text);
            return false;
        }
        let delete = matches!(parsed, Ok(Some(Stmt::Delete(_))));
        // autocommit=0: every statement is in a transaction until COMMIT.
        if !self.autocommit && !ddl && self.sql.tx.is_none() && !self.begin_tx(more, false, false) {
            return false;
        }
        let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
        self.sql.who = self.asks(sql);
        if let Ok(Some(Stmt::CreateTable(ct))) = &parsed {
            if ct.temporary && self.sql.temp.is_none() {
                self.sql.temp = TOKENS.get().map(|t| t.next.fetch_add(1, Ordering::Relaxed));
            }
        }
        // (Not looked at below, and so not parsed again. Some statements run
        // as another text than was parsed.)
        let same = std::ptr::eq(sql, parsed_text);
        let given = if same && matches!(parsed, Ok(Some(Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Select(_)))) { std::mem::replace(&mut parsed, Ok(None)).ok().flatten() } else { None };
        // (Not one whose named locks were taken: it would take them again.)
        self.sql.typed_at = self.typed_at.take().filter(|_| !contains_ci(sql, "_LOCK"));
        self.sql.stream = self.assigns.is_none() && self.into.is_none() && self.call.streams(binary) && matches!(&given, Some(Stmt::Select(_)));
        if self.sql.stream {
            if let Some(ms) = self.sql.due {
                self.sql.due = Some(ms.saturating_sub(began.elapsed().as_millis() as u64));
            }
        }
        let mut ans = self.run_checked(&db, sql, given);
        self.sql.stream = false;
        self.sql.typed_at = None;
        self.sql.who.clear();
        // (A Peacekeeper of up to 0.1.5 passes it over.)
        if let (Ok(Some(Stmt::CreateDatabase { name, .. })), Some("CREATE")) = (&parsed, crate::field(&ans, "ignored")) {
            let mut w = Warned::default();
            if crate::direct::HOME.get().and_then(|h| h.1.catalog()).is_none_or(|c| !c.1.database_exists(name)) {
                w.add(Level::Warning, 1105, nadb_sql::ddl::not_kept(name));
            }
            ans = format!(r#"{{"ok":true,"affected":1,"index":null{}}}"#, crate::warnings::json(&w));
        }
        // (Its own port answered this one.)
        if let Ok(Some(Stmt::AlterDatabase { options, .. })) = &parsed {
            if options.is_default() && crate::field(&ans, "detail").is_some_and(|d| d.starts_with("ALTER is not supported yet")) {
                ans = r#"{"ok":true,"affected":0,"index":null}"#.into();
            }
        }
        if ans.starts_with("{\"ok\":false") && crate::field(&ans, "error") == Some(crate::server::MOVED) {
            // (Nothing ran, nothing is answered yet: `typed_again`.)
            self.moved = crate::field(&ans, "index").and_then(|i| i.parse().ok());
            return false;
        }
        let ok = || ans.contains("\"ok\":true");
        if ddl {
            let at = ans.split_once("\"index\":").and_then(|(_, r)| r.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
            crate::server::DEFINED.fetch_max(at.unwrap_or(0), Ordering::AcqRel);
        }
        let full = |t: &str| if t.contains('.') { t.to_string() } else { format!("{}.{}", db, t) };
        match &parsed {
            Ok(Some(Stmt::CreateTable(ct))) if ct.temporary && ok() => self.temps.made(full(&ct.name), ct),
            Ok(Some(Stmt::DropTable { names, .. })) if !self.temps.is_empty() => {
                for n in names {
                    self.temps.gone(&full(n), ok());
                }
            }
            Ok(Some(Stmt::AlterTable(a))) if !self.temps.is_empty() => self.temps.altered(&full(&a.name), a, full),
            _ => {}
        }
        // (The whole transaction may be gone, as after a MySQL deadlock.)
        self.lost_tx(&ans);
        let done = if ans == crate::stream::TAG {
            let input = self.sql.here.as_mut().and_then(|d| d.stream.take());
            self.deliver(input, binary, more)
        } else {
            let shown = parsed.as_ref().ok().and_then(Option::as_ref).and_then(|st| crate::plan_format::present(st, format, &ans));
            self.answer(shown.as_deref().unwrap_or(&ans), binary, more, delete)
        };
        if done && matches!(&parsed, Ok(Some(Stmt::DropDatabase { name, .. })) if name == self.aside.as_ref().map_or(&self.db, |a| &a.db)) {
            self.use_db(String::new());
            self.database_collation = None;
        }
        if done && matches!(&parsed, Ok(Some(Stmt::AlterDatabase { name, .. })) if name.as_ref().unwrap_or(&self.db) == self.aside.as_ref().map_or(&self.db, |a| &a.db)) {
            self.database_collation = parse_json(&ans).and_then(|j| j.get("database_collation")?.str().map(String::from));
        }
        if done && self.sql.tx.is_none() {
            (self.set.next, self.set.next_isolation) = (None, None); // it was a transaction of its own
        }
        done
    }

    /// KILL [CONNECTION | QUERY] id: of this node's connections (their ids
    /// are the node's own). An account may end its own; one that may manage
    /// accounts (CREATE USER on *.*: nadb has no CONNECTION_ADMIN) all.
    fn kill(&mut self, sql: &str) -> Result<(), (u16, &'static str, String)> {
        let toks = nadb_sql::lexer::tokenize(sql).map_err(|e| (1064, "42000", e.msg))?;
        let word = |i: usize| match toks.get(i).map(|t| &t.tok) {
            Some(nadb_sql::lexer::Tok::Word(w)) => w.to_ascii_uppercase(),
            _ => String::new(),
        };
        let query = word(1) == "QUERY";
        let text = sql[toks[if query || word(1) == "CONNECTION" { 1 } else { 0 }].end..].trim();
        if text.is_empty() {
            return Err((1064, "42000", "You have an error in your SQL syntax near '': KILL needs a connection's id".into()));
        }
        let text = put_vars(text, &self.vars).unwrap_or_else(|| text.to_string());
        let v = self.value_of(&text, &mut local_ctx()).map_err(|e| if e.starts_with("only an expression") { (1235, "42000", "KILL takes an expression without a subquery".to_string()) } else { let (c, s) = error_code("statement", &e); (c, s, e) })?;
        let id = nadb_sql::eval::as_float(&v).unwrap_or(0.0) as i64 as u32;
        let interrupted = || (1317, "70100", nadb_store::cpu::STOPPED.to_string());
        if id == self.id {
            self.closing |= !query;
            return Err(interrupted());
        }
        let none = || (1094, "HY000", format!("Unknown thread id: {}", id));
        let t = crate::processes::find(id).ok_or_else(none)?;
        if (t.user != self.user || t.account_host != self.host) && !self.manages_accounts() {
            return Err((1095, "HY000", format!("You are not owner of thread {}", id)));
        }
        if let Some(sql) = &t.runs {
            // (Accounts and SET are done at once.)
            let ddl = nadb_sql::Parser::new(sql).and_then(|mut p| p.next_stmt()).is_ok_and(|s| s.is_some_and(|s| s.stmt.is_ddl()));
            if ddl {
                return Err((1235, "42000", format!("connection {} changes a table: that cannot be stopped yet, and goes on also without its connection", id)));
            }
            if crate::processes::stop(id) {
                self.sql.line(&format!("STOP {:x}", t.reach.key));
            }
        }
        if let Some(c) = t.reach.client.filter(|_| !query) {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
        Ok(())
    }

    /// Open a transaction on the Peacekeeper. `reply`: answer OK here.
    fn begin_tx(&mut self, more: bool, reply: bool, snapshot: bool) -> bool {
        let id = new_tx_id(self.id);
        self.tx_read_only = self.set.next_read_only();
        self.set.next = None;
        // (The next transaction's level is said with its first statements only.)
        let level = self.set.next_isolation.take().unwrap_or(self.set.isolation);
        (self.sql.tx, self.sql.begin, self.sql.begun) = (Some(id), Some(level.name()), false);
        self.in_tx = true;
        if snapshot && level == nadb_sql::session::Isolation::RepeatableRead {
            // (The first read sets the moment that all of them see.)
            let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
            let ans = self.sql.run(&db, "SELECT 1");
            if !ans.contains("\"ok\":true") {
                let _ = self.sql.run(&db, "ROLLBACK");
                (self.sql.tx, self.in_tx) = (None, false);
                return self.answer(&ans, false, more, false);
            }
        }
        if reply {
            self.ok(0, 0, more, "");
        }
        true
    }

    /// COMMIT or ROLLBACK the open transaction; on an error, answer it.
    fn end_tx(&mut self, what: &str, more: bool) -> bool {
        match self.finish_tx(what) {
            Ok(()) => true,
            Err(ans) => self.answer(&ans, false, more, false),
        }
    }

    // LOAD must finish reading file packets before it can send an error.
    fn finish_tx(&mut self, what: &str) -> Result<(), String> {
        if self.sql.begin.is_some() && !self.sql.begun {
            // Nothing was asked in it.
            (self.sql.tx, self.sql.begin, self.in_tx) = (None, None, false);
            return Ok(());
        }
        let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
        if self.open_login {
            self.sql.access = UNNAMED.into();
        }
        let ans = self.sql.run(&db, what);
        self.sql.access.clear();
        self.sql.tx = None;
        self.in_tx = false;
        if std::mem::take(&mut self.wrote_accounts) {
            crate::accounts::changed();
        }
        if ans.contains("\"ok\":true") {
            return Ok(());
        }
        if what == "ROLLBACK" && ans.contains("transaction_lost") {
            return Ok(()); // gone already: rolled back either way
        }
        Err(ans)
    }

    /// SET insert_id is of one INSERT that makes a value.
    fn insert_id_used(&mut self) {
        if self.set.rare.insert_id != 0 {
            self.set.rare.insert_id = 0;
            self.sql.opts = self.set.frame();
        }
    }

    fn ok_after(&mut self, more: bool) -> bool {
        self.ok(0, 0, more, "");
        true
    }

    /// What the OK packet says of a write with this note.
    fn info(&self, note: &str) -> String {
        // (Other notes are nadb's own: they are not for the packet.)
        let mut info = note.strip_suffix("Warnings: 0").map(|i| format!("{}Warnings: {}", i, self.warned.n)).unwrap_or_default();
        // (Rows left as they are, "+n", count as duplicates with
        // CLIENT_FOUND_ROWS only.)
        if let Some((head, tail)) = info.split_once("Duplicates: ") {
            let (n, rest) = tail.split_once(' ').unwrap_or((tail, ""));
            if let Some((changed, same)) = n.split_once('+').and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))) {
                info = format!("{}Duplicates: {} {}", head, changed + if self.found_rows { same } else { 0 }, rest);
            }
        }
        info
    }

    /// Turn a JSON answer into packets.
    fn answer(&mut self, ans: &str, binary: bool, more: bool, delete: bool) -> bool {
        if let Some(([affected, matched, id, own], note)) = plain_write(ans) {
            if id > 0 {
                self.last_insert_id = id;
                self.insert_id_used();
            }
            let affected = if self.found_rows { matched.max(affected) } else { affected };
            let info = self.info(note);
            self.ok(affected, if delete { 0 } else if id > 0 { id } else { own }, more, &info);
            return true;
        }
        let Some(j) = parse_json(ans) else {
            self.err(1105, "HY000", &format!("unreadable answer from the cluster: {}", ans.chars().take(200).collect::<String>()));
            return false;
        };
        if j.get("ok") != Some(&J::Bool(true)) {
            let kind = j.get("error").and_then(|e| e.str()).unwrap_or("error").to_string();
            let detail = j.get("detail").and_then(|e| e.str()).unwrap_or(&kind).to_string();
            let (code, state) = match j.get("code").map(|c| c.u64()) {
                Some(c) if c > 0 => (c as u16, state_of(c as u16)),
                _ => error_code(&kind, &detail),
            };
            // (Of a SIGNAL.)
            let own = j.get("state").and_then(|s| s.str());
            let state = own.unwrap_or(state);
            if own.is_none() && matches!(code, 1062 | 1452 | 3819) {
                self.insert_id_used();
            }
            if let Some(n) = j.get("said_id") {
                self.last_insert_id = n.u64();
            }
            // (The warnings before it, then the error.)
            self.hear_json(&j);
            self.err(code, state, &detail);
            return false;
        }
        self.hear_json(&j);
        let Some(J::Arr(cols)) = j.get("columns") else {
            let mut affected = j.get("affected").map(|v| v.u64()).unwrap_or(0);
            if self.found_rows {
                affected = j.get("matched").map(|v| v.u64()).unwrap_or(affected).max(affected);
            }
            let id = j.get("last_insert_id").map(|v| v.u64()).unwrap_or(0);
            // (An id generated goes before what LAST_INSERT_ID(n) said.)
            let said = j.get("said_id").map(|v| v.u64()).filter(|_| id == 0);
            if let Some(n) = said.or(Some(id).filter(|n| *n > 0)) {
                self.last_insert_id = n;
            }
            if id > 0 {
                self.insert_id_used();
            }
            // No id generated: the packet carries the last row's own
            // AUTO_INCREMENT value, as MySQL; LAST_INSERT_ID() does not change.
            let packet_id = if id > 0 { id } else { said.unwrap_or_else(|| j.get("insert_id").map(|v| v.u64()).unwrap_or(0)) };
            // (A DELETE's has none, whatever its WHERE said.)
            let packet_id = if delete { 0 } else { packet_id };
            let info = self.info(j.get("note").and_then(|n| n.str()).unwrap_or(""));
            self.ok(affected, packet_id, more, &info);
            return true;
        };
        if let Some(n) = j.get("said_id") {
            self.last_insert_id = n.u64();
        }
        let rows = rows_of(&j);
        (self.row_count, self.rows_found) = (-1, j.get("found").map_or(rows.len() as u64, |n| n.u64()));
        let assigned: Vec<usize> = self.assigns.iter().flat_map(|a| &a.0).map(|(i, back, _)| if *back { cols.len().saturating_sub(i + 1) } else { *i }).collect();
        if let Some((sets, many)) = self.assigns.take() {
            if !many && rows.len() > 1 {
                self.err(1235, "42000", crate::uservars::REFUSED);
                return false;
            }
            if let Some(last) = rows.last() {
                let before = self.vars.clone();
                for ((_, _, name), &i) in sets.into_iter().zip(&assigned) {
                    let kind = cols.get(i).and_then(|c| c.get("type")?.str().map(String::from)).unwrap_or_default();
                    let v = crate::uservars::after(self.vars.get(&name), self.kept(literal(last.get(i), &kind), cols.get(i)));
                    self.vars.insert(name, v);
                }
                if let Err(e) = self.hold_vars() {
                    self.vars = before;
                    let _ = self.hold_vars();
                    self.err(1038, "HY001", &e);
                    return false;
                }
            }
        }
        if let Some(names) = self.into.take() {
            if names.len() != cols.len() {
                self.err(1222, "21000", "The used SELECT statements have a different number of columns");
                return false;
            }
            if let Some(row) = rows.first() {
                let before = self.vars.clone();
                for (i, name) in names.into_iter().enumerate() {
                    let kind = cols[i].get("type").and_then(|t| t.str()).unwrap_or_default();
                    let v = crate::uservars::after(self.vars.get(&name), self.kept(literal(row.get(i), kind), cols.get(i)));
                    self.vars.insert(name, v);
                }
                if let Err(e) = self.hold_vars() {
                    self.vars = before;
                    let _ = self.hold_vars();
                    self.err(1038, "HY001", &e);
                    return false;
                }
            } else {
                self.warned.add(Level::Warning, 1329, "No data - zero rows fetched, selected, or processed");
            }
            if rows.len() > 1 {
                self.err(1172, "42000", "Result consisted of more than one row");
                return false;
            }
            self.ok(rows.len() as u64, 0, more, "");
            return true;
        }
        if self.call.grabs() {
            let kind = |c: &J| c.get("type").and_then(|t| t.str()).unwrap_or_default().to_string();
            let kept = rows.iter().map(|r| r.iter().zip(cols).map(|(v, c)| self.kept(literal(Some(v), &kind(c)), Some(c))).collect()).collect();
            if let Err(e) = self.call.grabbed(cols.len(), kept) {
                self.err(1038, "HY001", &e);
                return false;
            }
            return true;
        }
        if let Err((code, state, msg)) = self.call.may_answer(binary) {
            self.err(code, state, &msg);
            return false;
        }
        let types = column_types(cols, &rows, &assigned);
        let mut p = Vec::new();
        lenenc(&mut p, cols.len() as u64);
        self.io.put(&p);
        self.column_defs(cols, &types);
        self.end_columns();
        for r in rows {
            let mut p = Vec::new();
            if binary {
                p.push(0);
                let mut bitmap = vec![0u8; (cols.len() + 7 + 2) / 8];
                for (ci, v) in r.iter().enumerate() {
                    if *v == J::Null {
                        bitmap[(ci + 2) / 8] |= 1 << ((ci + 2) % 8);
                    }
                }
                p.extend_from_slice(&bitmap);
                for (ci, v) in r.iter().enumerate() {
                    if *v != J::Null {
                        binary_value(&mut p, v, &types[ci]);
                    }
                }
            } else {
                for (v, t) in r.iter().zip(&types) {
                    match text_bytes(v) {
                        None => p.push(0xfb),
                        Some(b) => lenstr(&mut p, &fixed(&b, t)),
                    }
                }
            }
            self.io.put(&p);
        }
        let p = self.end_packet(more);
        self.io.put(&p);
        true
    }
}

struct Empty;
impl nadb_sql::catalog::Reader for Empty {
    fn get(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        Vec::new()
    }
}

#[cfg(test)]
mod places_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_writes_answer_says_the_same_read_either_way() {
        use nadb_sql::exec::Outcome;
        let long = |ans: &str| {
            let j = parse_json(ans).unwrap();
            ["affected", "matched", "last_insert_id", "insert_id"].map(|k| j.get(k).unwrap().u64())
        };
        let some = [0, 1, 7, u32::MAX as u64, u64::MAX];
        for (i, affected) in some.into_iter().enumerate() {
            for index in [None, Some(0), Some(u64::MAX)] {
                for note in [None, Some("Rows matched: 1  Changed: 1  Warnings: 0"), Some("Größe, { } [ ]: ,")] {
                    let o = Outcome { affected, matched: some[(i + 1) % 5], last_insert_id: some[(i + 2) % 5], insert_id: some[(i + 3) % 5], note: note.map(String::from), ..Default::default() };
                    let ans = crate::server::outcome_json(&o, index);
                    assert_eq!(plain_write(&ans), Some((long(&ans), note.unwrap_or(""))), "{ans}");
                }
            }
        }
        // What says more is not for the short way.
        let mut warned = Warned::default();
        warned.add(Level::Warning, 1265, "x");
        for o in [
            Outcome { said_id: Some(3), ..Default::default() },
            Outcome { note: Some("a \"word\"".into()), ..Default::default() },
            Outcome { note: Some("a\\b".into()), ..Default::default() },
            Outcome { note: Some("x".into()), warned: warned.clone(), ..Default::default() },
            Outcome { database_collation: Some("utf8mb4_bin".into()), ..Default::default() },
            Outcome { warned, ..Default::default() },
        ] {
            let ans = crate::server::outcome_json(&o, Some(1));
            assert!(parse_json(&ans).is_some() && plain_write(&ans).is_none(), "{ans}");
        }
        let plain = crate::server::outcome_json(&Outcome::default(), None);
        for other in [
            "", "{", "{\"ok\":true}", "{\"ok\":false,\"error\":\"statement\"}", &plain[..plain.len() - 1],
            &format!("{plain} "), &plain.replace("null", ""), &plain.replace("\"matched\":0", "\"matched\":"),
            &plain.replace("\"affected\":0", "\"affected\":18446744073709551616"), &plain.replace("null", "null,\"columns\":[]"),
        ] {
            assert_eq!(plain_write(other), None, "{other}");
        }
    }

    #[test]
    fn ordinary_cells_borrow_the_frame_and_special_formats_keep_their_bytes() {
        use std::borrow::Cow;
        let format = |kind| col_type(Some(kind), &[]);
        let blob = [0, 255, 42];
        assert!(matches!(fixed(&blob, &format("blob")), Cow::Borrowed(b) if std::ptr::eq(b, &blob[..])));
        assert_eq!(&*fixed(b"0", &format("year")), b"0000");
        assert_eq!(&*fixed(b"21", &format("bit(8)")), &[21]);
        assert_eq!(&*fixed(b"1.5", &format("double(3)")), b"1.500");
    }

    #[test]
    fn what_only_ends_a_transaction() {
        for q in ["COMMIT", "rollback", "Commit Work", "/* x */ ROLLBACK", "ROLLBACK -- bye"] {
            assert!(ends_tx(q), "{}", q);
        }
        for q in ["COMMIT AND CHAIN", "ROLLBACK TO SAVEPOINT a", "ROLLBACK AND NO CHAIN RELEASE", "COMMIT; SELECT 1", "SELECT 1", "", "BEGIN", "'COMMIT'"] {
            assert!(!ends_tx(q), "{}", q);
        }
    }

    #[test]
    fn a_select_runs_as_long_as_its_hint_or_the_session_says() {
        assert_eq!(statement_due("SELECT 1", 0), (None, false));
        assert_eq!(statement_due("  select * FROM t", 300), (Some(300), false));
        for q in ["WITH x AS (SELECT 1) SELECT * FROM x", "(SELECT 1) UNION SELECT 2", "TABLE t", "SELECT 1 FOR UPDATE"] {
            assert_eq!(statement_due(q, 300), (Some(300), false), "{}", q);
        }
        for q in ["SET @x = (SELECT 1)", "DO (SELECT 1)", "INSERT INTO t SELECT 1", "CREATE TABLE u AS SELECT 1", "UPDATE t SET a = 1"] {
            assert_eq!(statement_due(q, 300), (None, false), "{}", q);
        }
        assert_eq!(statement_due("SELECT /*+ MAX_EXECUTION_TIME(200) */ 1", 0), (Some(200), false));
        assert_eq!(statement_due("SELECT /*+ BKA(t) max_execution_time ( 50 ) */ 1", 300), (Some(50), false));
        assert_eq!(statement_due("SELECT /*+ MAX_EXECUTION_TIME(0) */ 1", 300), (None, false));
        assert_eq!(statement_due("INSERT /*+ MAX_EXECUTION_TIME(200) */ INTO t SELECT 1", 0), (None, true));
        assert_eq!(statement_due("SELECT * FROM (SELECT /*+ MAX_EXECUTION_TIME(200) */ 1) d", 0), (None, true));
        assert_eq!(statement_due("SELECT /*+ NO_ICP(t) */ 1", 0), (None, false));
        // (P329: a comment before it does not free it.)
        for q in ["/*+ BKA(b) */ SELECT 1", "/* a */ /*b*/ select 1", "-- x\n# y\n SELECT 1", "/**/(SELECT 1)", "--\nWITH q AS (SELECT 1) TABLE q", "/*!40101 SELECT 1 */", "/*! SELECT 1 */", "/* a *//*!80000 */ SELECT 1", "/*!40101 (*/ SELECT 1)"] {
            assert_eq!(statement_due(q, 300), (Some(300), false), "{}", q);
        }
        assert_eq!(statement_due("/* a */ SELECT /*+ MAX_EXECUTION_TIME(5) */ 1", 300), (Some(5), false));
        for q in ["/* SELECT */ INSERT INTO t SELECT 1", "/* never ends SELECT", "-- SELECT 1", "#", "--1"] {
            assert_eq!(statement_due(q, 300), (None, false), "{}", q);
        }
        // (P306: another hint's name that holds it is not it.)
        assert_eq!(statement_due("SELECT /*+ NO_MAX_EXECUTION_TIME(1) */ SLEEP(0.03)", 0), (None, false));
        assert_eq!(statement_due("SELECT /*+ MAX_EXECUTION_TIME_X(1) */ 1", 300), (Some(300), false));
        assert_eq!(statement_due("SELECT /*+ NO_MAX_EXECUTION_TIME(1) MAX_EXECUTION_TIME(5) */ 1", 0), (Some(5), false));
    }

    #[test]
    fn a_lock_call_that_may_be_skipped_is_refused() {
        let names = ["GET_LOCK", "RELEASE_LOCK"];
        let ok = |q: &str| runs_once(&nadb_sql::lexer::tokenize(q).unwrap(), &names);
        for q in ["SELECT GET_LOCK('a', 1) AS ok", "SELECT IF(GET_LOCK('a', 0) = 1, 'y', 'n')", "DO RELEASE_LOCK('a')", "SELECT GET_LOCK('a', 0) FROM DUAL", "SET @a = GET_LOCK('a', 0)", "SELECT GET_LOCK(CONCAT('a', DATABASE()), 0), 2;", "SELECT (GET_LOCK('a', 0)) + 1"] {
            assert!(ok(q), "{}", q);
        }
        for q in ["SELECT id, GET_LOCK('a', 0) FROM t", "SELECT GET_LOCK('a', 0) WHERE 0", "SELECT CASE WHEN 0 THEN GET_LOCK('a', 0) ELSE 1 END", "SELECT IF(0, GET_LOCK('a', 0), 1)", "SELECT 0 AND GET_LOCK('a', 0)", "SELECT 1 || GET_LOCK('a', 0)", "SELECT COALESCE(1, GET_LOCK('a', 0))", "INSERT INTO t VALUES (GET_LOCK('a', 0))", "SELECT (SELECT GET_LOCK('a', 0))", "SELECT GET_LOCK('a', 0) LIMIT 0", "SELECT ELT(1, 2, GET_LOCK('a', 0))"] {
            assert!(!ok(q), "{}", q);
        }
        let q = "SELECT GET_LOCK(CONCAT('a', 'b'), 0), nosuch";
        assert_eq!(fill(q, &nadb_sql::lexer::tokenize(q).unwrap(), &names), "SELECT 1, nosuch");
    }

    #[test]
    fn user_variables() {
        let vars: HashMap<String, String> = [("@a".into(), "(5)".into()), ("@b".into(), "'x'".into())].into();
        let put = |s: &str| put_vars(s, &vars);
        assert_eq!(put("SELECT @a, id FROM t WHERE n = @A AND s = '@a'").unwrap(), "SELECT (5) AS '@a', id FROM t WHERE n = (5) AND s = '@a'");
        assert_eq!(put("DELETE FROM t WHERE dt = @a").unwrap(), "DELETE FROM t WHERE dt = CAST((5) AS nadb variable numeric)");
        assert_eq!(put("SELECT @a + 1, f(@b)").unwrap(), "SELECT (5) + 1, f('x')");
        assert_eq!(put("SELECT @other"), None);
        assert_eq!(put("/*!40014 SET FOREIGN_KEY_CHECKS=@a */"), None);
        assert_eq!(var_sets("SET @a = 1 + 2, autocommit = 0, @B := CONCAT('x', 'y');"), vec![("@a".to_string(), "1 + 2".to_string()), ("@b".to_string(), "CONCAT('x', 'y')".to_string())]);
        assert!(var_sets("SET @@session.autocommit = 1").is_empty());
    }

    #[test]
    fn json_reads_our_answers() {
        let j = parse_json(r#"{"ok":true,"columns":[{"name":"a\"b","table":"t","type":"int"}],"rows":[[1,"x\u00e9",null,{"hex":"00ff"}]],"n":-1.5e3}"#).unwrap();
        assert_eq!(j.get("ok"), Some(&J::Bool(true)));
        let J::Arr(rows) = j.get("rows").unwrap() else { panic!() };
        let J::Arr(r) = &rows[0] else { panic!() };
        assert_eq!(r[1], J::Str("xé".into()));
        assert_eq!(text_bytes(&r[3]), Some(vec![0, 255]));
        assert_eq!(j.get("n"), Some(&J::Num("-1.5e3".into())));
    }

    #[test]
    fn a_value_in_order_by_is_no_column_number() {
        let vars: HashMap<String, String> = [("@s".to_string(), "1".to_string())].into();
        let put = |q: &str| put_vars(q, &vars).unwrap();
        assert_eq!(put("SELECT x FROM t ORDER BY @s, id"), "SELECT x FROM t ORDER BY NULL, id");
        assert_eq!(put("SELECT x FROM t ORDER BY id, (@s) DESC LIMIT 2"), "SELECT x FROM t ORDER BY id, (NULL) DESC LIMIT 2");
        assert_eq!(put("SELECT COUNT(*) FROM t GROUP BY @s"), "SELECT COUNT(*) FROM t GROUP BY NULL");
        assert_eq!(put("SELECT x FROM t ORDER BY x + @s, ABS(@s), f(x, @s)"), "SELECT x FROM t ORDER BY x + 1, ABS(1), f(x, 1)");
        assert_eq!(put("SELECT x FROM t WHERE x IN (@s, 2) ORDER BY id"), "SELECT x FROM t WHERE x IN (1, 2) ORDER BY id");
        let q = "SELECT ? FROM t WHERE a = ? ORDER BY ?, b LIMIT ?, ?";
        let at = placeholders(q);
        let lits: Vec<String> = ["1", "2", "3", "'4'", "5"].iter().map(|x| x.to_string()).collect();
        assert_eq!(bind(q, &at, &places(q, &at), &lits, &[]), "SELECT 1 FROM t WHERE a = 2 ORDER BY NULL, b LIMIT 4, 5");
    }

    #[test]
    fn a_variable_keeps_its_collation() {
        // The value of a user variable: a Buffer is bytes there (P415).
        for (q, want) in [("SET @v = ?", true), ("SET @a = 1, @v := (?)", true), ("SET @v = (SELECT ?)", true), ("SET @v = COALESCE(?, f(1), 'b')", true), ("SELECT ? INTO @v", true), ("SELECT (?) INTO @v", true), ("SELECT s, ? AS x INTO @a, @v FROM t", true),
            ("SET @v = ? + 1", false), ("SET @v = CONCAT(?, 'x')", false), ("SET @v = @w = ?", false), ("SET @v = COALESCE('a', ?)", false), ("SET NAMES ?", false), ("SELECT ?", false), ("SELECT @v = ?", false), ("SELECT s INTO @v FROM t WHERE s = ?", false), ("SELECT s INTO @v FROM t WHERE i = 1 AND f(i, ?)", false), ("INSERT INTO t VALUES (?)", false)] {
            assert_eq!(places(q, &placeholders(q)) == [Place::Kept], want, "{}", q);
        }
        let a = J::Str("a".into());
        assert_eq!((literal(Some(&a), "varbinary(9)"), literal(Some(&a), "blob"), literal(Some(&a), "varchar(9)")), ("0x61".into(), "0x61".into(), "'a'".into()));
        use nadb_sql::query::params::Sent;
        assert_eq!(kept(&[Place::Kept, Place::Kept, Place::Plain], &[Sent::Bytes, Sent::Text, Sent::Bytes], vec!["'a\\0'".into(), "'a'".into(), "'a'".into()]), ["X'6100'", "'a'", "'a'"]);
        assert_eq!((as_sent("0x6100"), as_sent("0xff"), as_sent("(1)"), as_sent("0x")), ("'a\\0'".into(), "X'ff'".into(), "(1)".into(), "''".into()));
        let vars = HashMap::from([("@x".to_string(), "'a'".to_string()), ("@n".to_string(), "(1)".to_string())]);
        assert_eq!(put_vars("SELECT COLLATION(@x) a, CHARSET(@n) b, @n + 1 c", &vars).unwrap(), "SELECT COLLATION(CAST('a' AS CHAR)) a, CHARSET(CAST((1) AS BINARY)) b, (1) + 1 c");
        assert_eq!(put_vars("SELECT @n IN (d, @n), s IN (@n, ABS(@n))", &vars).unwrap(),
            "SELECT (1) IN (d, CAST((1) AS nadb variable numeric)), s IN (CAST((1) AS nadb variable numeric), ABS((1)))");
        let null = HashMap::from([("@b".to_string(), crate::uservars::after(Some(&"0x61".to_string()), "NULL".into()))]);
        assert_eq!(put_vars("SELECT s IN (@b, 'b')", &null).unwrap(), "SELECT s IN (CAST(NULL AS BINARY), 'b')");
        assert_eq!(put_vars("SELECT @b", &HashMap::from([("@b".to_string(), "0x".to_string())])).unwrap(), "SELECT CAST('' AS BINARY) AS '@b'");
        assert_eq!(put_vars("SELECT COLLATION(@none)", &vars).unwrap(), "SELECT COLLATION(CAST(NULL AS BINARY))");
        let vars = HashMap::from([("@b".to_string(), crate::uservars::tagged("'a'".into(), "utf8mb4_bin"))]);
        assert_eq!(put_vars("SELECT 'A' = @b", &vars).unwrap(), "SELECT 'A' = CAST('a' AS nadb variable utf8mb4_bin)");
        assert_eq!(put_named("SELECT UPPER(@B)", &vars, true).unwrap(), "SELECT UPPER(CAST('a' AS nadb variable utf8mb4_bin)) AS 'UPPER(@B)'");
    }

    #[test]
    fn placeholders_skip_quotes_and_comments() {
        let guarded = "SELECT /*!90000 ? + */ 1 /*!90705 + ? */";
        assert_eq!(placeholders(guarded), [guarded.find('?').unwrap()]);
        assert_eq!(past_comments("/*!90705 SET x=2 */ SELECT 1"), "SELECT 1");
        let nested = "SELECT /*!90705 /* ? */ ? */ 1 + ?";
        assert_eq!(placeholders(nested), [nested.len() - 1]);
        assert_eq!(past_comments("/*!90705 /* x */ DELETE */ SELECT 1"), "SELECT 1");
        let sql = "SELECT '?', `a?`, \"?\" -- ?\n, ? /* ? */ FROM t WHERE x = ? AND y = 'it\\'s ?'";
        let at = placeholders(sql);
        assert_eq!(at.len(), 2);
        assert_eq!(bind(sql, &at, &places(sql, &at), &["1".into(), quote(b"o'k")], &[]), "SELECT '?', `a?`, \"?\" -- ?\n, 1 /* ? */ FROM t WHERE x = 'o\\'k' AND y = 'it\\'s ?'");
        assert_eq!(quote(&[0xff, 0]), "X'ff00'");
    }

    #[test]
    fn the_type_of_a_common_column_is_that_of_its_name() {
        use nadb_sql::value::{Charset, Kind, TextMode};
        let text = |max_chars, fixed| Kind::Text { max_chars, max_bytes: None, mode: TextMode::Exact { pad: false }, members: None, cs: Charset::Full, fixed };
        let mut kinds = vec![Kind::Json, text(None, false), Kind::Date, Kind::Year];
        for unsigned in [false, true] {
            kinds.extend([8, 16, 24, 32, 64].map(|bits| Kind::Int { bits, unsigned }));
            kinds.extend([(1, 0), (10, 2), (65, 30)].map(|(precision, scale)| Kind::Dec { precision, scale, unsigned }));
        }
        kinds.extend((0..7).map(|fsp| Kind::DateTime { fsp }));
        kinds.extend([0, 1, 190, 16383, 65535].into_iter().flat_map(|n| [text(Some(n), true), text(Some(n), false)]));
        let mut common = 0;
        for k in kinds {
            let c = nadb_sql::query::Column { kind: Some(k.clone()), ..nadb_sql::query::Column::computed("a".into()) };
            let named = col_type(crate::server::result_type(&c).as_deref(), &[]);
            if let Some(t) = common_type(&c) {
                common += 1;
                assert_eq!((t.code, t.flags, t.decimals, t.charset, t.len), (named.code, named.flags, named.decimals, named.charset, named.len), "{k:?}");
            }
        }
        assert_eq!(common, 34);
    }

    #[test]
    fn execute_params_decode() {
        // 3 params: LONGLONG 7, VAR_STRING "hi", NULL; then a DATETIME.
        let mut b = vec![0b0000_0100, 1];
        b.extend_from_slice(&[8, 0, 253, 0, 6, 0, 12, 0]);
        b.extend_from_slice(&7i64.to_le_bytes());
        b.extend_from_slice(&[2, b'h', b'i']);
        b.extend_from_slice(&[7, 0xea, 0x07, 1, 2, 3, 4, 5]);
        let mut types = Vec::new();
        let lits = decode_params(&b, 4, &mut types, &HashMap::new()).unwrap();
        assert_eq!(lits, vec!["7", "'hi'", "NULL", "'2026-01-02 03:04:05'"]);
        // Types are kept for the next execute (new_params_bound = 0).
        let mut b2 = vec![0, 0];
        b2.extend_from_slice(&(-3i64).to_le_bytes());
        b2.extend_from_slice(&[1, b'x']);
        b2.extend_from_slice(&[4, 0xea, 0x07, 1, 2]);
        assert_eq!(decode_params(&b2, 4, &mut types, &HashMap::new()).unwrap(), vec!["-3", "'x'", "NULL", "'2026-01-02 00:00:00'"]);
    }

    /// Review finding (75d5edb): a short temporal parameter panicked the
    /// connection thread. Every length is now checked; no input panics.
    #[test]
    fn login_packets_never_panic() {
        // A good one.
        let mut p = Vec::new();
        p.extend_from_slice(&(0x0020_0000u32 | 0x8000 | 0x8 | 0x0008_0000 | 0x200).to_le_bytes());
        p.extend_from_slice(&[0; 28]);
        p.extend_from_slice(b"app\0");
        p.push(20);
        p.extend_from_slice(&[7; 20]);
        p.extend_from_slice(b"db1\0mysql_native_password\0");
        let l = parse_login(&p).unwrap();
        assert_eq!((l.user.as_str(), l.response.len(), l.db.as_deref(), l.plugin.as_str()), ("app", 20, Some("db1"), "mysql_native_password"));
        // The review case: length-encoded size 0xfe + eight 0xff, no body.
        let mut bad = p[..36].to_vec();
        bad.push(0xfe);
        bad.extend_from_slice(&[0xff; 8]);
        assert!(parse_login(&bad).is_err());
        // Every truncation of the good packet, and random packets.
        for n in 0..p.len() {
            let _ = parse_login(&p[..n]);
        }
        let mut x = 0x9e3779b97f4a7c15u64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 90) as usize;
            let mut b: Vec<u8> = (0..len).map(|k| (x.rotate_left(k as u32 % 64) >> 3) as u8).collect();
            if b.len() >= 4 && x & 1 == 0 {
                b[0..4].copy_from_slice(&(0x0020_0000u32 | 0x8000 | 0x8 | 0x0008_0000).to_le_bytes());
            }
            let _ = parse_login(&b);
        }
    }

    #[test]
    fn malformed_params_are_errors() {
        for t in [7u8, 10, 11, 12] {
            for len in 0u8..14 {
                let mut b = vec![0, 1, t, 0, len];
                b.extend(std::iter::repeat_n(1u8, len as usize));
                let _ = decode_params(&b, 1, &mut Vec::new(), &HashMap::new());
                let _ = decode_params(&b[..b.len().saturating_sub(1)], 1, &mut Vec::new(), &HashMap::new());
            }
        }
        assert!(decode_params(&[0, 1, 11, 0, 1, 0], 1, &mut Vec::new(), &HashMap::new()).is_err());
        // Random bytes for every type: errors, never a panic.
        let mut x = 0x9e3779b97f4a7c15u64;
        for _ in 0..20000 {
            let n = (x % 4) as usize + 1;
            let mut b = Vec::new();
            for _ in 0..(x % 40) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                b.push(x as u8);
            }
            let _ = decode_params(&b, n, &mut Vec::new(), &HashMap::new());
        }
    }

    #[test]
    fn types_and_errors_map() {
        assert_eq!(col_type(Some("int unsigned"), &[]).code, 3);
        assert_eq!((col_type(Some("binary(3)"), &[]).code, col_type(Some("binary(3)"), &[]).len), (254, 3));
        assert_eq!(col_type(Some("int unsigned"), &[]).flags & UNSIGNED_FLAG, UNSIGNED_FLAG);
        assert_eq!(col_type(Some("decimal(6,2)"), &[]).decimals, 2);
        assert_eq!(col_type(Some("datetime(3)"), &[]).decimals, 3);
        assert_eq!(col_type(None, &[&J::Num("3".into())]).code, 8);
        assert_eq!(col_type(None, &[&J::Str("3".into())]).code, 253);
        assert_eq!(computed_long(col_type(Some("longtext"), &[]), "").code, 251);
        assert_eq!(computed_long(col_type(Some("longtext"), &[]), "t").code, 252);
        assert_eq!(computed_long(col_type(Some("text"), &[]), "").code, 252);
        assert_eq!(error_code("statement", "Duplicate entry 'a' for key 't.ue'").0, 1062);
        for (e, code) in [
            ("Explicit or implicit commit is not allowed in stored function or trigger.", 1422),
            ("FLUSH is not allowed in stored function or trigger", 1336),
            ("LOCK is not allowed in stored procedures", 1314),
            ("Not allowed to return a result set from a trigger", 1415),
            ("Updating of NEW row is not allowed in after trigger", 1362),
            ("Updating of OLD row is not allowed in trigger", 1362),
            ("There is no NEW row in on DELETE trigger", 1363),
            ("Unknown column 'x' in 'NEW'", 1054),
            ("Trigger's 't' is view or temporary table", 1361),
            ("'d.v' is not BASE TABLE", 1347),
            ("Trigger in wrong schema", 1435),
            ("Triggers can not be created on system tables", 1465),
            ("Undeclared variable: v", 1327),
            ("Duplicate variable: v", 1331),
            ("Unknown system variable 'v'", 1193),
            ("Bad SQLSTATE: '00000'", 1407),
            ("Duplicate condition information item 'MYSQL_ERRNO'", 1641),
            ("nadb does not run CALL in a trigger yet", 1235),
            ("Can't update table 't' in stored function/trigger because it is already used by statement which invoked this stored function/trigger.", 1442),
            ("Result consisted of more than one row", 1172),
            ("The used SELECT statements have a different number of columns", 1222),
            ("The user specified as a definer ('a'@'%') does not exist", 1449),
            ("TRIGGER command denied to user 'a'@'%' for table 't'", 1142),
            ("UPDATE command denied to user 'a'@'%' for column 'c' in table 't'", 1143),
        ] {
            assert_eq!(error_code("statement", e).0, code, "{}", e);
        }
        // (Of a trigger these come from its reading.)
        for (e, code) in [("There is no OLD row in on INSERT trigger", 1363), ("Bad SQLSTATE: '4500'", 1407), ("nadb does not run CALL in a trigger yet", 1235), ("x", 1064)] {
            assert_eq!(error_code("syntax", e).0, code, "{}", e);
        }
        let mut out = Vec::new();
        binary_value(&mut out, &J::Str("2026-01-02 03:04:05.5".into()), &col_type(Some("datetime(1)"), &[]));
        assert_eq!(out, vec![11, 0xea, 0x07, 1, 2, 3, 4, 5, 0x20, 0xa1, 0x07, 0]);
    }
}

/// `hay` contains `needle` (ASCII case ignored), without a lowercased copy.
fn contains_ci(hay: &str, needle: &str) -> bool {
    crate::words::has(hay.as_bytes(), needle.as_bytes())
}

/// Do the calls of `names` run exactly once each, whatever the data? Asked
/// with what is certain: a statement without a table or a condition, the call
/// in no part that may be skipped (review of 3173d53: a lock was taken by a
/// call in an untaken CASE branch, under WHERE 0, and by a failed statement).
fn runs_once(toks: &[nadb_sql::lexer::Token], names: &[&str]) -> bool {
    use nadb_sql::lexer::Tok;
    let word = |i: usize| match toks.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w)) => w.to_ascii_uppercase(),
        _ => String::new(),
    };
    if !matches!(word(0).as_str(), "SELECT" | "DO" | "SET") {
        return false;
    }
    // What each open bracket belongs to, and the argument we are in.
    let mut open: Vec<(String, usize)> = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        match &t.tok {
            Tok::Sym("(") => {
                let of = if i > 0 { word(i - 1) } else { String::new() };
                open.push((if matches!(of.as_str(), "SELECT" | "DO") { String::new() } else { of }, 0));
            }
            Tok::Sym(")") => {
                open.pop();
            }
            Tok::Sym(",") => {
                if let Some(o) = open.last_mut() {
                    o.1 += 1;
                }
            }
            Tok::Sym("&&" | "||") => return false,
            Tok::Word(_) => {
                let w = word(i);
                if w == "FROM" && word(i + 1) != "DUAL" {
                    return false;
                }
                if matches!(w.as_str(), "WHERE" | "HAVING" | "LIMIT" | "UNION" | "GROUP" | "ORDER" | "CASE" | "AND" | "OR" | "XOR" | "IN" | "BETWEEN" | "EXISTS") || (i > 0 && w == "SELECT") {
                    return false;
                }
                let call = names.contains(&w.as_str()) && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Sym("(")));
                if call && !open.iter().all(|(f, arg)| f.is_empty() || (*arg == 0 && matches!(f.as_str(), "IF" | "IFNULL" | "COALESCE"))) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// `sql` with 1 in place of each call of `names`.
fn fill(sql: &str, toks: &[nadb_sql::lexer::Token], names: &[&str]) -> String {
    use nadb_sql::lexer::Tok;
    let sym = |i: usize, x: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(s)) if *s == x);
    let (mut out, mut at, mut i) = (String::new(), 0, 0);
    while i < toks.len() {
        if matches!(&toks[i].tok, Tok::Word(w) if names.iter().any(|n| w.eq_ignore_ascii_case(n))) && sym(i + 1, "(") {
            let (mut j, mut d) = (i + 1, 0);
            while j < toks.len() {
                d += i32::from(sym(j, "(")) - i32::from(sym(j, ")"));
                if d == 0 {
                    break;
                }
                j += 1;
            }
            let Some(end) = toks.get(j) else { break };
            out.push_str(&sql[at..toks[i].start]);
            out.push('1');
            at = end.end;
            i = j;
        }
        i += 1;
    }
    out + &sql[at..]
}

/// A value of an answer as an SQL literal.
fn literal(v: Option<&J>, kind: &str) -> String {
    match v {
        None | Some(J::Null) => "NULL".into(),
        Some(J::Bool(b)) => (*b as u8).to_string(),
        // (With an exponent, so that it stays a float.)
        Some(J::Num(n)) if (kind.starts_with("double") || kind.starts_with("float")) && !n.contains(['e', 'E']) => format!("({}e0)", n),
        Some(J::Num(n)) => format!("({})", n),
        Some(J::Str(n)) if kind.starts_with("decimal") => format!("({})", n),
        // (Bytes also where they are a text.)
        Some(J::Str(t)) if ["binary", "varbinary", "tinyblob", "blob", "mediumblob", "longblob"].iter().any(|b| kind.split(['(', ' ']).next() == Some(b)) => format!("0x{}", crate::server::hex(t.as_bytes())),
        Some(v @ J::Obj(_)) => format!("0x{}", v.get("hex").and_then(|h| h.str()).unwrap_or("")),
        Some(v) => quote(&text_bytes(v).unwrap_or_default()),
    }
}

/// `sql` with the user variables that are set put in as literals. One that
/// is selected keeps its name as the column's title.
fn put_vars(sql: &str, vars: &HashMap<String, String>) -> Option<String> {
    put_named(sql, vars, false)
}

/// `titles`: with the names beside the values, for the titles of an answer.
fn put_named(sql: &str, vars: &HashMap<String, String>, titles: bool) -> Option<String> {
    use nadb_sql::lexer::Tok;
    if !sql.contains('@') || vars.is_empty() && !["CHARSET", "COLLATION", "COERCIBILITY"].iter().any(|f| contains_ci(sql, f)) {
        return None;
    }
    let toks = nadb_sql::lexer::tokenize(sql).ok()?;
    // (SET names the variables themselves, also in a dump's /*!40014 SET ...*/.)
    if matches!(&toks[0].tok, Tok::Word(w) if w.eq_ignore_ascii_case("SET")) {
        return None;
    }
    let write = matches!(&toks[0].tok, Tok::Word(w) if ["UPDATE", "DELETE", "WITH"].iter().any(|op| w.eq_ignore_ascii_case(op)));
    let before = before(&toks);
    let (mut puts, mut names, mut lists) = (Vec::new(), Vec::new(), Vec::new());
    for (i, t) in toks.iter().enumerate() {
        match &t.tok {
            Tok::Sym("(") => lists.push(i > 0 && matches!(&toks[i - 1].tok, Tok::Word(w) if w.eq_ignore_ascii_case("IN"))),
            Tok::Sym(")") => { lists.pop(); }
            Tok::Word(w) => {
                let about = w.starts_with('@') && i > 1 && toks[i - 1].tok == Tok::Sym("(") && matches!(&toks[i - 2].tok, Tok::Word(f) if ["CHARSET", "COLLATION", "COERCIBILITY"].iter().any(|x| f.eq_ignore_ascii_case(x)));
                let Some(v) = vars.get(&w.to_ascii_lowercase()).map(String::as_str).or((about && !w.starts_with("@@")).then_some("NULL")) else { continue };
                let (v, coll) = crate::uservars::parts(v);
                let word = |t: &Tok, x: &str| matches!(t, Tok::Word(w) if w.eq_ignore_ascii_case(x));
                let first = i > 0 && word(&toks[i - 1].tok, "SELECT");
                let item = lists.is_empty() && word(&toks[0].tok, "SELECT") && !toks[..i].iter().any(|t| word(&t.tok, "FROM")) && (first || i > 0 && matches!(toks[i - 1].tok, Tok::Sym(",")));
                let last = toks.get(i + 1).is_none_or(|t| matches!(t.tok, Tok::End | Tok::Sym("," | ";")) || word(&t.tok, "FROM"));
                // (Not a LIMIT: MySQL takes no variable there.)
                let comparison = |t: &nadb_sql::lexer::Token| matches!(t.tok, Tok::Sym("=" | "<" | ">" | "<=" | ">=" | "<>" | "!=" | "<=>"));
                let own = w.starts_with(nadb_sql::parser::procedure::VAR);
                let value = match place(&toks, &before, i) {
                    Place::Item => "NULL".into(),
                    // (A procedure's has a type, and may be a LIMIT.)
                    Place::Limit if own => v.trim_matches(['(', ')']).to_string(),
                    _ if own && !v.starts_with("0x") && (coll.is_none() || coll != Some("binary") && !v.starts_with('\'') && v != "NULL") => v.to_string(),
                    // (Its own collation: not that of a constant.)
                    // (NULL since it was bytes.)
                    _ if coll == Some("binary") => format!("CAST({} AS BINARY)", v),
                    _ if coll.is_some() => format!("CAST({} AS {}{})", v, nadb_sql::query::VARIABLE, coll.unwrap_or_default()),
                    _ if about => format!("CAST({} AS {})", v, if v.starts_with('\'') { "CHAR" } else { "BINARY" }),
                    // (Bytes, not the number that 0x41 is in a sum.)
                    _ if v == "0x" => "CAST('' AS BINARY)".into(),
                    _ if v.starts_with("0x") => format!("CAST({} AS BINARY)", v),
                    // A numeric variable need not compare as a literal.
                    _ if write && v.starts_with('(') && (i > 0 && comparison(&toks[i - 1]) || toks.get(i + 1).is_some_and(comparison)) =>
                        format!("CAST({} AS {}numeric)", v, nadb_sql::query::VARIABLE),
                    _ if v.starts_with('(') && lists.last() == Some(&true)
                        && matches!(toks[i - 1].tok, Tok::Sym("(" | ","))
                        && toks.get(i + 1).is_some_and(|t| matches!(t.tok, Tok::Sym(")" | ","))) =>
                        format!("CAST({} AS {}numeric)", v, nadb_sql::query::VARIABLE),
                    _ => v.to_string(),
                };
                if item && last {
                    names.push((t.end, w.clone()));
                }
                puts.push((t.start, t.end, value));
            }
            _ => {}
        }
    }
    if puts.is_empty() {
        return None;
    }
    if titles && contains_ci(sql, "SELECT") {
        // (Where it cannot be read, the variables that stand alone at least.)
        let all = nadb_sql::parser::titles(sql, &puts.iter().map(|p| p.0).collect::<Vec<_>>());
        names = if all.is_empty() { names } else { all };
    }
    Some(put(sql, &puts, &names))
}

/// `SET @a = <text>, ...`: the user variables and what each is set to.
fn var_sets(sql: &str) -> Vec<(String, String)> {
    use nadb_sql::lexer::Tok;
    let Ok(toks) = nadb_sql::lexer::tokenize(sql) else { return Vec::new() };
    let (mut out, mut i) = (Vec::new(), 1);
    while i < toks.len() {
        let (mut j, mut depth) = (i, 0i32);
        while !matches!(toks[j].tok, Tok::End) && !(depth == 0 && matches!(toks[j].tok, Tok::Sym("," | ";"))) {
            match toks[j].tok {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        if let (Tok::Word(w), Some(Tok::Sym("=" | ":="))) = (&toks[i].tok, toks.get(i + 1).map(|t| &t.tok)) {
            if w.starts_with('@') && !w.starts_with("@@") && j > i + 2 {
                out.push((w.to_ascii_lowercase(), sql[toks[i + 2].start..toks[j - 1].end].to_string()));
            }
        }
        i = j + 1;
    }
    out
}
