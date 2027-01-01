//! Read-only HTTP JSON API for consoles and dashboards (`nadb serve --http ADDR`).
//!
//!   POST /api/login  {"user":..,"password":..,"code":..}   a token (login.rs), and the origins that may be sent it
//!   GET /api/status                              this node: role, term, log, store, peers
//!   GET /api/backup                             files on this node and current job, no file contents
//!   POST /api/backup                            one approved backup to the configured directory
//!   POST /api/updates                           ask for the latest release once (logged-in accounts only)
//!   GET /api/cluster                             warnings and upgrade order (logged-in accounts only)
//!   GET /api/tables                              every table the account may read, and what it uses
//!   GET /api/count?table=db.t                    exact row count (paged on the node, never stalls it)
//!   GET /api/rows?table=db.t&limit=50&after=HEX  one page of rows in key order; `next` continues
//!   GET /api/access                              who the account is, what it may do; accounts, roles, policies as far as it may see them (console.rs)
//!   POST /api/sql    {"sql":..,"id":..,"db":..} a single read-only transaction, on the Peacekeeper
//!   POST /api/sql/stop {"id":..}                stop this account's query on this node
//!   POST /api/access {"sql":..,"password":..}    one statement about accounts, roles, grants or policies, as the account
//!   GET /api/health                              {"ok":true} while the process answers
//!   GET /...                                     the console (index.html at /), or the files in --ui DIR
//!
//! All but health, login and the files take `Authorization: Bearer <token>`
//! (never a cookie, so no other page can use a login), unless the cluster is
//! open (login.rs, `Who::Open`). HTTPS and HTTP come in on the same port, told
//! apart by the first byte; with `--tls require` only health is answered over
//! HTTP. A console served by one node may read the
//! others (CORS). Access changes and one-time codes write through the Peacekeeper. SQL reads use the same query workers as MySQL.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::link::{ip_of, Gate, Pass, Timed};
use crate::login::{Door, Who, TOKEN_SECS};
use crate::mysql::{parse_json, J};
use crate::server::{esc, Ev};
use crate::tls::{self, Stream};

/// The request line and headers, and a login's body.
const MAX_HEAD: u64 = 16 << 10;
const MAX_BODY: usize = 1 << 10;
/// A statement about accounts or policies.
const MAX_STATEMENT: usize = 32 << 10;
/// A body refused unread is still taken in up to this size.
const MAX_LEFT: usize = 64 << 10;
/// Requests being answered at once (a count may take minutes).
const MOST: usize = 256;
static BUSY: AtomicUsize = AtomicUsize::new(0);

pub fn listen(l: &TcpListener, ev: &SyncSender<Ev>, ui: Option<&PathBuf>, door: &Arc<Door>) {
    let gate = Gate::new(crate::limits::unproven());
    for stream in l.incoming().flatten() {
        let (ev, ui, door) = (ev.clone(), ui.cloned(), door.clone());
        let stream = Arc::new(stream);
        let pass = gate.enter(&stream);
        let spare = stream.clone();
        let started = crate::limits::thread("http", crate::server::SMALL_STACK * 2, move || {
            crate::prio::background();
            let _ = secured(stream).and_then(|s| handle(&s, pass, &ev, ui.as_deref(), &door));
        });
        // No thread (address space short): answer busy instead of dropping
        // the connection silently, as the client and MySQL paths do.
        if let Err(e) = started {
            crate::server::no_thread("http", &e);
            let _ = spare.set_write_timeout(Some(Duration::from_secs(2)));
            let _ = Out { s: &Stream::Plain(spare), origin: None }.json(503, r#"{"ok":false,"error":"busy","detail":"the server cannot start another thread now; try again"}"#);
        }
    }
}

/// The connection, with TLS if it starts with that.
fn secured(sock: Arc<std::net::TcpStream>) -> std::io::Result<Stream> {
    let until = Instant::now() + Duration::from_secs(10);
    let s = Stream::Plain(sock.clone());
    match tls::server() {
        Some(t) if (Timed { s: &s, until }).first()? == tls::HELLO => tls::accept(&t.others, sock, until),
        _ => Ok(s),
    }
}

struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a request says of itself.
#[derive(Default)]
struct Head {
    method: String,
    target: String,
    host: String,
    origin: Option<String>,
    bearer: Option<String>,
    /// `Authorization: Basic`, as it was sent (for /metrics only).
    basic: Option<String>,
    length: usize,
    json: bool,
}

fn read_head(r: &mut impl BufRead) -> std::io::Result<Head> {
    let mut r = r.take(MAX_HEAD);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let mut h = Head { method: parts.next().unwrap_or("").into(), target: parts.next().unwrap_or("/").into(), ..Head::default() };
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Err(std::io::ErrorKind::InvalidData.into()); // cut off, or too long
        }
        if line.trim().is_empty() {
            return Ok(h);
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        match k.to_ascii_lowercase().as_str() {
            "host" => h.host = v.into(),
            "origin" => h.origin = Some(v.into()),
            "authorization" => match v.split_once(' ') {
                Some((k, t)) if k.eq_ignore_ascii_case("bearer") => h.bearer = Some(t.trim().into()),
                Some((k, t)) if k.eq_ignore_ascii_case("basic") => h.basic = Some(t.trim().into()),
                _ => {}
            },
            "content-length" => h.length = v.parse().unwrap_or(usize::MAX),
            "content-type" => h.json = v.to_ascii_lowercase().starts_with("application/json"),
            _ => {}
        }
    }
}

fn handle(stream: &Stream, pass: Pass, ev: &SyncSender<Ev>, ui: Option<&Path>, door: &Door) -> std::io::Result<()> {
    let mut r = BufReader::new(Timed { s: stream, until: Instant::now() + Duration::from_secs(10) });
    let h = read_head(&mut r)?;
    stream.sock().set_write_timeout(Some(crate::mysql::WRITE_TIMEOUT))?;
    let (mut pass, mut left) = (Some(pass), h.length);
    let out = answer(stream, &mut r, &h, &mut left, &mut pass, ev, ui, door);
    // Closing with a body unread resets the connection, and the answer is lost
    // with it: read what is left of a small one.
    if out.is_ok() && (1..=MAX_LEFT).contains(&left) {
        r.get_mut().until = Instant::now() + Duration::from_secs(1);
        let _ = std::io::copy(&mut r.by_ref().take(left as u64), &mut std::io::sink());
    }
    out
}

/// `left`: how much of the body was not read. `pass` is given back once it is known who asks.
#[allow(clippy::too_many_arguments)]
fn answer(stream: &Stream, r: &mut impl Read, h: &Head, left: &mut usize, pass: &mut Option<Pass>, ev: &SyncSender<Ev>, ui: Option<&Path>, door: &Door) -> std::io::Result<()> {
    let ours = h.origin.as_deref().filter(|o| door.origin_ok(o, &h.host));
    let mut w = Out { s: stream, origin: ours };
    let (path, query) = h.target.split_once('?').unwrap_or((&h.target, ""));
    if tls::mode() == tls::Mode::Require && !stream.is_tls() && path != "/api/health" {
        if path.starts_with("/api/") || h.host.is_empty() || !h.host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)) || h.target.contains(char::is_control) {
            return w.json(403, r#"{"ok":false,"error":"tls","detail":"this node answers only over HTTPS"}"#);
        }
        return w.elsewhere(&format!("https://{}{}", h.host, h.target));
    }
    match (h.method.as_str(), path) {
        ("OPTIONS", _) => return w.send(204, "text/plain", b""),
        ("POST", "/api/login") if h.origin.is_some() && ours.is_none() => return w.json(403, r#"{"ok":false,"error":"origin","detail":"this page may not log in here (--http-origin)"}"#),
        ("POST", "/api/login") => {
            if !h.json || h.length > MAX_BODY {
                return w.json(400, r#"{"ok":false,"error":"need a small JSON body: {\"user\":...,\"password\":...}"}"#);
            }
            let mut body = vec![0u8; h.length];
            r.read_exact(&mut body)?;
            *left = 0;
            let j = parse_json(&String::from_utf8_lossy(&body));
            let text = |k: &str| match j.as_ref().and_then(|j| j.get(k)) {
                Some(J::Str(s)) => Some(s.clone()),
                _ => None,
            };
            let (Some(user), Some(password)) = (text("user"), text("password")) else {
                return w.json(400, r#"{"ok":false,"error":"need a small JSON body: {\"user\":...,\"password\":...}"}"#);
            };
            return match door.login(ip_of(stream.sock()), &user, &password, text("code").as_deref().unwrap_or(""), stream.is_tls()) {
                Ok((t, previous)) => {
                    door.ask_consoles(true);
                    let scheme = if stream.is_tls() { "https" } else { "http" };
                    let at = door.consoles().iter().map(|(h, p)| format!("\"{}://{}:{}\"", scheme, esc(h), p)).collect::<Vec<_>>().join(",");
                    w.json(200, &format!("{{\"ok\":true,\"token\":\"{}\",\"user\":\"{}\",\"wrong_codes\":{previous},\"expires_in\":{},\"consoles\":[{}]}}", t, esc(&user), TOKEN_SECS, at))
                }
                Err(no) => w.no(no),
            };
        }
        ("POST", "/api/backup" | "/api/updates" | "/api/factor" | "/api/access" | "/api/sql" | "/api/sql/stop") if h.origin.is_some() && ours.is_none() => return w.json(403, r#"{"ok":false,"error":"origin","detail":"this page may not change anything here (--http-origin)"}"#),
        ("POST", "/api/backup" | "/api/updates" | "/api/factor" | "/api/access" | "/api/sql" | "/api/sql/stop") => {
            let received = Instant::now();
            // (Nothing of it is read before the login was looked at.)
            let ip = ip_of(stream.sock());
            let (who, born) = match door.who_now(ip, h.bearer.as_deref()) {
                Ok(w) => w,
                Err(no) => return w.no(no),
            };
            *pass = None;
            let slot = Slot;
            if BUSY.fetch_add(1, Ordering::AcqRel) >= MOST {
                return w.json(503, r#"{"ok":false,"error":"busy","detail":"too many requests at once; try again"}"#);
            }
            let _slot = slot;
            if !h.json || !query.is_empty() || h.length > MAX_STATEMENT {
                if path != "/api/access" {
                    return w.json(400, r#"{"ok":false,"error":"Use a JSON body of at most 32 KiB and leave the address unchanged."}"#);
                }
                return w.json(400, r#"{"ok":false,"error":"statement","detail":"need a JSON body of at most 32 KiB: {\"sql\":\"...\",\"password\":\"...\"}, and nothing in the address"}"#);
            }
            let mut body = vec![0u8; h.length];
            r.read_exact(&mut body)?;
            *left = 0;
            let Ok(body) = String::from_utf8(body) else { return w.json(400, r#"{"ok":false,"error":"statement","detail":"the body is not UTF-8"}"#) };
            if path == "/api/factor" {
                if !stream.is_tls() {
                    return w.no(crate::factor::HTTPS);
                }
                return match door.enrol(ip, h.bearer.as_deref().unwrap_or(""), &body) {
                    Ok(data) => w.json(200, &data),
                    Err(no) => w.no(no),
                };
            }
            if path == "/api/updates" {
                let (status, result) = crate::updates::check();
                return w.json(status, &result);
            }
            if matches!(path, "/api/sql" | "/api/sql/stop") {
                let (status, result) = crate::console_sql::request(stream, ev, &who, born, ip, received, &body, path == "/api/sql/stop");
                return w.json(status, &result);
            }
            if !stream.is_tls() {
                return w.no(crate::factor::HTTPS);
            }
            let bearer = h.bearer.as_deref().unwrap_or("");
            if path == "/api/backup" {
                if let Err(no) = door.backup_access(ip, bearer) { return w.no(no); }
                if parse_json(&body).as_ref().and_then(|j| j.get("action")).and_then(J::str) != Some("backup") {
                    return w.json(400, r#"{"ok":false,"error":"action","detail":"Only a backup to the configured folder is allowed."}"#);
                }
                // (Before a code is spent on it.)
                if let Some(why) = door.backups.hindrance() {
                    return w.json(409, &format!(r#"{{"ok":false,"error":"hindrance","detail":"{}"}}"#, esc(&why)));
                }
            }
            let action = match door.approve(ip, h.bearer.as_deref().unwrap_or(""), path, &body) {
                Ok(crate::login::Action::Review(answer)) => return w.json(200, &answer),
                Ok(crate::login::Action::Approved(data)) => data,
                Err(no) => return w.no(no),
            };
            if path == "/api/backup" {
                return match door.backup_access(ip, bearer).and_then(|a| door.backups.start(&a, ip)) {
                    Ok(data) => w.json(202, &data),
                    Err(no) => w.no(no),
                };
            }
            return match crate::console::run(door, &who.who, &born, ip, &action) {
                Ok(note) => w.json(200, &format!("{{\"ok\":true,\"note\":{}}}", note.map_or("null".into(), |n| format!("\"{}\"", esc(&n))))),
                Err((status, word, code, why)) => w.json(status, &format!("{{\"ok\":false,\"error\":\"{}\",\"mysql\":{},\"detail\":\"{}\"}}", word, code, esc(&why))),
            };
        }
        ("GET" | "HEAD", _) => {}
        _ => return w.json(405, r#"{"ok":false,"error":"read-only API: GET only"}"#),
    }
    if path == "/api/health" {
        return w.json(200, r#"{"ok":true}"#);
    }
    if !path.starts_with("/api/") && path != "/metrics" {
        return static_file(&mut w, ui, path);
    }
    // (Prometheus knows no logins that end; a browser sends Basic by itself,
    // so nothing else takes it.)
    let who = match h.basic.as_deref().filter(|_| path == "/metrics") {
        Some(b) => door.basic(ip_of(stream.sock()), b),
        None => door.who(ip_of(stream.sock()), h.bearer.as_deref()),
    };
    let who = match who {
        Ok(w) => w,
        Err(no) => return w.no(no),
    };
    if matches!(who, Who::Open(_)) && !door.host_ok(&h.host) {
        return w.json(403, r#"{"ok":false,"error":"host","detail":"this cluster takes no login yet, so it answers only to its address, not to another name (--http-origin)"}"#);
    }
    // Known by now: it no longer waits among those who are not.
    *pass = None;
    let slot = Slot;
    if BUSY.fetch_add(1, Ordering::AcqRel) >= MOST {
        return w.json(503, r#"{"ok":false,"error":"busy","detail":"too many requests at once; try again"}"#);
    }
    let _slot = slot;
    let q = |name: &str| -> Option<String> {
        query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| unescape(v))
    };
    let need = r#"{"ok":false,"error":"need ?table=database.table"}"#;
    let table = q("table").filter(|t| valid_name(t));
    if let Some(t) = table.as_ref().filter(|t| matches!(path, "/api/count" | "/api/rows") && !matches!(who, Who::StatusOnly) && !who.may_read(t)) {
        // (The same for a table that does not exist.)
        return w.json(403, &format!("{{\"ok\":false,\"error\":\"denied\",\"detail\":\"this account has no SELECT on {}\"}}", esc(t)));
    }
    let line = match path {
        "/api/status" | "/metrics" => "STATUS".to_string(),
        _ if matches!(who, Who::StatusOnly) => return w.json(503, r#"{"ok":false,"error":"accounts","detail":"the accounts cannot be read now (no Peacekeeper to ask), and until then this node shows only its status"}"#),
        "/api/cluster" if !matches!(who, Who::Account(_)) => return w.json(403, r#"{"ok":false,"error":"denied","detail":"cluster checks need a login"}"#),
        "/api/cluster" => return w.json(200, &crate::cluster_status::page(door.members(), q("to").as_deref())),
        // Which statements read most: names of any table are in it.
        "/api/statements" if !who.may_read_all() => return w.json(403, r#"{"ok":false,"error":"denied","detail":"this takes an account with SELECT on *.*"}"#),
        "/api/statements" => return w.json(200, &crate::slow::most()),
        "/api/backup" => {
            if !stream.is_tls() { return w.no(crate::factor::HTTPS); }
            let Some(bearer) = h.bearer.as_deref() else { return w.no((401, "login", "Log in first.")) };
            return match door.backup_access(ip_of(stream.sock()), bearer).and_then(|a| door.backups.list(&a)) {
                Ok(data) => w.json(200, &data),
                Err(no) => w.no(no),
            };
        }
        "/api/access" => {
            let Some((acl, made)) = door.all() else { return w.no(crate::login::UNKNOWN) };
            let me = match &who {
                Who::Account(a) => Some(&**a),
                _ => None,
            };
            return w.json(200, &crate::console::page(me, &made, &acl, &door.nodes()));
        }
        "/api/tables" => "TABLES".to_string(),
        "/api/count" => match table {
            Some(t) => format!("COUNT {}", t),
            None => return w.json(400, need),
        },
        "/api/rows" => match table {
            Some(t) => {
                let limit = q("limit").and_then(|n| n.parse::<usize>().ok()).unwrap_or(50);
                let after = q("after").filter(|a| !a.is_empty() && a.bytes().all(|b| b.is_ascii_hexdigit())).unwrap_or("-".into());
                format!("ROWS {} {} {}", t, limit, after)
            }
            None => return w.json(400, need),
        },
        _ => return w.json(404, r#"{"ok":false,"error":"no such endpoint"}"#),
    };
    let (tx, rx) = crate::answer::channel();
    let t0 = Instant::now();
    // `local=1`: this node's own state, said to be so (a follower may be
    // behind); else the present, from the Peacekeeper only.
    let local = q("local").as_deref() == Some("1");
    if ev.send(Ev::Client { line, reply: tx, who: who.account(), current: !local }).is_err() {
        return w.json(503, r#"{"ok":false,"error":"node is shutting down"}"#);
    }
    // Counts run on their own thread over a frozen view: a big table may take minutes.
    match rx.recv_timeout(Duration::from_secs(600)) {
        Ok(body) if path == "/metrics" => match parse_json(body.as_str()) {
            Some(j) => w.send(200, "text/plain; version=0.0.4; charset=utf-8", crate::metrics::page(&j, crate::processes::count()).as_bytes()),
            None => w.json(503, r#"{"ok":false,"error":"status"}"#),
        },
        Ok(body) => {
            let body = match path {
                "/api/status" => with_access(body.as_str(), &who),
                "/api/tables" => only_readable(body.as_str(), &who),
                _ => None,
            }
            .map_or(body, |b| b.into());
            let body = with_ms(body.as_str(), t0.elapsed().as_millis());
            match body.strip_prefix('{') {
                Some(rest) if local && matches!(path, "/api/tables" | "/api/count" | "/api/rows") => w.json(200, &format!("{{\"local\":true,{}", rest)),
                _ => w.json(200, &body),
            }
        }
        Err(_) => w.json(504, r#"{"ok":false,"error":"timeout"}"#),
    }
}

/// STATUS says how one got to see it: "open" (and why), or the account.
fn with_access(body: &str, who: &Who) -> Option<String> {
    let what = match who {
        Who::Open(why) => format!("\"open\":\"{}\"", why),
        Who::Account(a) => format!(r#""user":"{}","cluster_checks":true,"read_sql":true,"check_updates":true"#, esc(&a.who.0)),
        Who::StatusOnly => return None,
    };
    body.strip_prefix('{').map(|rest| format!("{{{},{}", what, rest))
}

/// TABLES without those the account may not read.
fn only_readable(body: &str, who: &Who) -> Option<String> {
    if matches!(who, Who::Open(_)) {
        return None;
    }
    // (Fails closed: an answer that cannot be read is not passed on.)
    let mut j = parse_json(body).unwrap_or(J::Obj(vec![("ok".into(), J::Bool(false)), ("error".into(), J::Str("unreadable answer".into()))]));
    if let J::Obj(o) = &mut j {
        for (_, v) in o.iter_mut().filter(|(k, _)| k == "tables") {
            if let J::Arr(t) = v {
                t.retain(|t| matches!(t.get("name"), Some(J::Str(n)) if who.may_read(n)));
            }
        }
    }
    Some(j.text())
}

/// Every answer says how long the node took ("ms"), as a SQL client shows
/// the time per query. An answer that timed itself keeps its own figure.
fn with_ms(body: &str, ms: u128) -> String {
    match body.strip_prefix('{') {
        Some(rest) if !body.contains("\"ms\":") => format!("{{\"ms\":{},{}", ms, rest),
        _ => body.to_string(),
    }
}

fn valid_name(t: &str) -> bool {
    !t.is_empty() && t.len() <= 200 && !t.contains(char::is_whitespace)
}

/// The console, for a node without --ui: the program is all one has to copy.
macro_rules! console {
    ($($f:literal)*) => { &[$(($f, include_str!(concat!("../../../ui/", $f)))),*] };
}
const CONSOLE: &[(&str, &str)] = console!("index.html" "style.css" "js/access.js" "js/app.js" "js/backups.js" "js/cluster.js" "js/health.js" "js/imports.js" "js/login.js" "js/overview.js" "js/sql.js" "js/statement.js" "js/tables.js" "js/util.js");

fn static_file(w: &mut Out, ui: Option<&Path>, path: &str) -> std::io::Result<()> {
    let rel = unescape(path.trim_start_matches('/'));
    let rel = if rel.is_empty() { "index.html".to_string() } else { rel };
    let Some(root) = ui else {
        return match CONSOLE.iter().find(|f| f.0 == rel) {
            Some((name, text)) => w.send(200, content_type(Path::new(name)), text.as_bytes()),
            None => w.send(404, "text/plain", b"not found"),
        };
    };
    let rel_path = Path::new(&rel);
    // Only plain names below the root: no "..", no absolute paths.
    if !rel_path.components().all(|c| matches!(c, Component::Normal(_))) {
        return w.send(400, "text/plain", b"bad path");
    }
    let full = root.join(rel_path);
    let mut body = Vec::new();
    match std::fs::File::open(&full).and_then(|mut f| f.read_to_end(&mut body)) {
        Ok(_) => w.send(200, content_type(&full), &body),
        Err(_) => w.send(404, "text/plain", b"not found"),
    }
}

fn content_type(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// Where a request's answer goes, and the page of another place that may
/// read it.
struct Out<'a> {
    s: &'a Stream,
    origin: Option<&'a str>,
}

impl Out<'_> {
    fn json(&mut self, code: u16, body: &str) -> std::io::Result<()> {
        self.send(code, "application/json", body.as_bytes())
    }

    fn no(&mut self, (code, error, detail): crate::login::No) -> std::io::Result<()> {
        self.json(code, &format!("{{\"ok\":false,\"error\":\"{}\",\"detail\":\"{}\"}}", error, detail))
    }

    fn elsewhere(&mut self, url: &str) -> std::io::Result<()> {
        let mut s = self.s;
        s.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", url).as_bytes())
    }

    fn send(&mut self, code: u16, ctype: &str, body: &[u8]) -> std::io::Result<()> {
        let reason = match code {
            200 => "OK",
            202 => "Accepted",
            204 => "No Content",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            429 => "Too Many Requests",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "Error",
        };
        let mut head = format!("HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nVary: Origin\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n", code, reason, ctype, body.len());
        if let Some(o) = self.origin {
            head += &format!("Access-Control-Allow-Origin: {}\r\nAccess-Control-Allow-Methods: GET, POST\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nAccess-Control-Max-Age: 600\r\n", o);
        }
        if ctype.starts_with("text/html") {
            // The page holds a login: no script but its own runs in it, and
            // no other page can frame it.
            head += "Content-Security-Policy: default-src 'self'; img-src 'self' data:; connect-src http: https:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n";
        }
        head += "\r\n";
        let mut out = head.into_bytes();
        out.extend_from_slice(body);
        let mut s = self.s;
        s.write_all(&out)?;
        crate::sysinfo::SENT_CLIENTS.fetch_add(out.len() as u64, Ordering::Relaxed);
        Ok(())
    }
}

/// %XX and '+' decoding for query values and paths.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_answer_carries_its_time() {
        assert_eq!(with_ms(r#"{"ok":true}"#, 12), r#"{"ms":12,"ok":true}"#);
        assert_eq!(with_ms(r#"{"ok":true,"ms":5}"#, 12), r#"{"ok":true,"ms":5}"#);
        assert_eq!(with_ms("not json", 12), "not json");
    }

    #[test]
    fn heads_are_bounded() {
        let read = |t: &str| read_head(&mut BufReader::new(t.as_bytes()));
        let h = read("POST /api/login HTTP/1.1\r\nHost: a:1\r\nORIGIN: http://b\r\nauthorization: bearer  abc \r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 12\r\n\r\nbody").unwrap();
        assert_eq!((h.method.as_str(), h.target.as_str(), h.host.as_str(), h.origin.as_deref(), h.bearer.as_deref(), h.length, h.json), ("POST", "/api/login", "a:1", Some("http://b"), Some("abc"), 12, true));
        assert_eq!(read("GET / HTTP/1.1\r\nAuthorization: Basic abc\r\nContent-Length: x\r\n\r\n").map(|h| (h.bearer, h.basic.as_deref() == Some("abc"), h.length)).unwrap(), (None, true, usize::MAX));
        assert!(read("GET / HTTP/1.1\r\nHost: a").is_err() && read(&"x".repeat(1 << 20)).is_err() && read(&format!("GET / HTTP/1.1\r\n{}\r\n", "A: b\r\n".repeat(9999))).is_err());
    }

    #[test]
    fn tables_an_account_may_read() {
        let body = r#"{"ok":true,"tables":[{"name":"a.t","id":3,"json":0,"x":true},{"name":"b.\"t","id":4}]}"#;
        let who = |g: &[&str]| {
            let grants = g.iter().map(|d| (d.to_string(), "*".into(), vec!["SELECT".into()])).collect();
            Who::Account(Arc::new(nadb_sql::acl::Access { who: ("u".into(), "%".into()), grants, ..Default::default() }))
        };
        assert_eq!(only_readable(body, &Who::Open("no_key")), None);
        assert_eq!(only_readable(body, &who(&["a"])).unwrap(), r#"{"ok":true,"tables":[{"name":"a.t","id":3,"json":0,"x":true}]}"#);
        assert_eq!(only_readable(body, &who(&["*"])).unwrap(), body);
        assert_eq!(only_readable(body, &who(&[])).unwrap(), r#"{"ok":true,"tables":[]}"#);
        assert_eq!(with_access(r#"{"ok":true}"#, &Who::Open("no_key")).unwrap(), r#"{"open":"no_key","ok":true}"#);
        assert_eq!(with_access(body, &Who::StatusOnly), None);
        let status = with_access(body, &who(&[])).unwrap();
        let j = parse_json(&status).unwrap();
        assert_eq!(j.get("check_updates"), Some(&J::Bool(true)));
        assert!(j.get("update").is_none());
    }

    #[test]
    fn unescape_query_values() {
        assert_eq!(unescape("shop.orders"), "shop.orders");
        assert_eq!(unescape("a%2Eb"), "a.b");
        assert_eq!(unescape("x+y"), "x y");
        assert_eq!(unescape("bad%zz"), "bad%zz");
        assert_eq!(unescape("end%4"), "end%4");
    }

    /// What the page loads is in the program.
    #[test]
    fn the_console_is_whole() {
        for (name, text) in CONSOLE {
            for l in text.lines().filter(|l| l.starts_with("import ")) {
                let from = l.split("'./").nth(1).unwrap().split('\'').next().unwrap();
                assert!(CONSOLE.iter().any(|f| f.0 == format!("js/{}", from)), "{}: {}", name, from);
            }
        }
        assert!(CONSOLE[0].1.contains(r#"src="js/app.js""#) && CONSOLE[0].1.contains(r#"href="style.css""#));
    }

    #[test]
    fn static_paths_stay_under_the_root() {
        let ok = |p: &str| Path::new(p).components().all(|c| matches!(c, Component::Normal(_)));
        assert!(ok("index.html"));
        assert!(ok("assets/app.js"));
        assert!(!ok("../etc/passwd"));
        assert!(!ok("/etc/passwd"));
        assert!(!ok("a/../../b"));
    }
}
