//! Read-only HTTP JSON API for consoles and dashboards (`nadb serve --http ADDR`).
//!
//!   GET /api/status                              this node: role, term, log, store, peers
//!   GET /api/tables                              every table and what it uses
//!   GET /api/count?table=db.t                    exact row count (paged on the node, never stalls it)
//!   GET /api/rows?table=db.t&limit=50&after=HEX  one page of rows in key order; `next` continues
//!   GET /api/health                              {"ok":true} while the process answers
//!   GET /...                                     static files from --ui DIR (index.html at /)
//!
//! Every answer allows any origin (CORS), so one console page can poll every
//! node. Nothing here writes. Each request is turned into the same line
//! command the TCP client protocol uses and answered by the event loop.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

use crate::server::Ev;

pub fn listen(l: TcpListener, ev: SyncSender<Ev>, ui: Option<PathBuf>) {
    for stream in l.incoming().flatten() {
        let (ev, ui) = (ev.clone(), ui.clone());
        let spare = stream.try_clone();
        let started = crate::limits::thread("http", crate::server::SMALL_STACK * 2, move || {
            crate::prio::background();
            let _ = handle(stream, &ev, ui.as_deref());
        });
        // No thread (address space short): answer busy instead of dropping
        // the connection silently, as the client and MySQL paths do.
        if let Err(e) = started {
            crate::server::no_thread("http", &e);
            if let Ok(mut s) = spare {
                let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
                let _ = respond(&mut s, 503, "application/json", br#"{"ok":false,"error":"busy","detail":"the server cannot start another thread now; try again"}"#);
            }
        }
    }
}

fn handle(stream: TcpStream, ev: &SyncSender<Ev>, ui: Option<&Path>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(crate::mysql::WRITE_TIMEOUT))?;
    let mut r = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    r.read_line(&mut first)?;
    // Drain the headers (bounded); a GET has no body we need.
    let mut header = String::new();
    for _ in 0..100 {
        header.clear();
        if r.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
    }
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    let mut w = stream;
    if method == "OPTIONS" {
        return respond(&mut w, 204, "text/plain", b"");
    }
    if method != "GET" && method != "HEAD" {
        return respond(&mut w, 405, "application/json", br#"{"ok":false,"error":"read-only API: GET only"}"#);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let q = |name: &str| -> Option<String> {
        query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| unescape(v))
    };
    let line = match path {
        "/api/health" => return respond(&mut w, 200, "application/json", br#"{"ok":true}"#),
        "/api/status" => "STATUS".to_string(),
        "/api/tables" => "TABLES".to_string(),
        "/api/count" => match q("table").filter(|t| valid_name(t)) {
            Some(t) => format!("COUNT {}", t),
            None => return respond(&mut w, 400, "application/json", br#"{"ok":false,"error":"need ?table=database.table"}"#),
        },
        "/api/rows" => match q("table").filter(|t| valid_name(t)) {
            Some(t) => {
                let limit = q("limit").and_then(|n| n.parse::<usize>().ok()).unwrap_or(50);
                let after = q("after").filter(|a| !a.is_empty() && a.bytes().all(|b| b.is_ascii_hexdigit())).unwrap_or("-".into());
                format!("ROWS {} {} {}", t, limit, after)
            }
            None => return respond(&mut w, 400, "application/json", br#"{"ok":false,"error":"need ?table=database.table"}"#),
        },
        p if p.starts_with("/api/") => return respond(&mut w, 404, "application/json", br#"{"ok":false,"error":"no such endpoint"}"#),
        p => return static_file(&mut w, ui, p),
    };
    let (tx, rx) = crate::answer::channel();
    let t0 = Instant::now();
    if ev.send(Ev::Client { line, reply: tx }).is_err() {
        return respond(&mut w, 503, "application/json", br#"{"ok":false,"error":"node is shutting down"}"#);
    }
    // Counts run on their own thread over a frozen view: a big table may take minutes.
    match rx.recv_timeout(Duration::from_secs(600)) {
        Ok(body) => respond(&mut w, 200, "application/json", with_ms(body.as_str(), t0.elapsed().as_millis()).as_bytes()),
        Err(_) => respond(&mut w, 504, "application/json", br#"{"ok":false,"error":"timeout"}"#),
    }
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

fn static_file(w: &mut TcpStream, ui: Option<&Path>, path: &str) -> std::io::Result<()> {
    let Some(root) = ui else {
        return respond(w, 404, "application/json", br#"{"ok":false,"error":"no console here (start with --ui DIR)"}"#);
    };
    let rel = unescape(path.trim_start_matches('/'));
    let rel = if rel.is_empty() { "index.html".to_string() } else { rel };
    let rel_path = Path::new(&rel);
    // Only plain names below the root: no "..", no absolute paths.
    if !rel_path.components().all(|c| matches!(c, Component::Normal(_))) {
        return respond(w, 400, "text/plain", b"bad path");
    }
    let full = root.join(rel_path);
    let mut body = Vec::new();
    match std::fs::File::open(&full).and_then(|mut f| f.read_to_end(&mut body)) {
        Ok(_) => respond(w, 200, content_type(&full), &body),
        Err(_) => respond(w, 404, "text/plain", b"not found"),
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

fn respond(w: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, OPTIONS\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        code,
        reason,
        ctype,
        body.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    w.write_all(&out)?;
    crate::sysinfo::SENT_CLIENTS.fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
    w.flush()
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
    fn unescape_query_values() {
        assert_eq!(unescape("shop.orders"), "shop.orders");
        assert_eq!(unescape("a%2Eb"), "a.b");
        assert_eq!(unescape("x+y"), "x y");
        assert_eq!(unescape("bad%zz"), "bad%zz");
        assert_eq!(unescape("end%4"), "end%4");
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
