//! The report of `nadb check` as a page: one file that needs nothing else
//! (`--html`), and a page on this machine where files are dropped (`--page`).
//!
//! What is in a dump is somebody's text: every value goes through `h`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::mysql::{parse_json, J};

const STYLE: &str = concat!(include_str!("../../../ui/style.css"), "\n", include_str!("../../../ui/check.css"));
const FILTER: &str = include_str!("../../../ui/js/check-report.js");

// ---------- the report ----------

/// So many places of one cause are written out, and so many in all.
const OF_A_CAUSE: usize = 500;
const IN_ALL: usize = 10_000;

/// Text for a page: nothing in it is a tag, or turns the text around.
fn h(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            '\n' | '\t' => o.push(c),
            c if c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => o.push('\u{fffd}'),
            c => o.push(c),
        }
    }
    o
}

fn num(n: u64) -> String {
    let d = n.to_string();
    d.char_indices().flat_map(|(i, c)| ((i > 0 && (d.len() - i) % 3 == 0).then_some(',')).into_iter().chain([c])).collect()
}

fn many(n: u64, one: &str, more: &str) -> String {
    format!("{} {}", num(n), if n == 1 { one } else { more })
}

fn text<'a>(j: &'a J, k: &str) -> &'a str {
    j.get(k).and_then(J::str).unwrap_or("")
}

fn list<'a>(j: &'a J, k: &str) -> &'a [J] {
    match j.get(k) {
        Some(J::Arr(l)) => l,
        _ => &[],
    }
}

fn n(j: &J, k: &str) -> u64 {
    j.get(k).map_or(0, J::u64)
}

/// A reason without what is only of one place: 'names' and byte positions.
fn alike(why: &str) -> String {
    let (mut o, mut quote) = (String::new(), false);
    for c in why.chars() {
        if c == '\'' {
            quote = !quote;
            o.push(c);
        } else if !quote && !c.is_ascii_digit() {
            o.push(c);
        }
    }
    // (An apostrophe is no quote.)
    if quote { why.to_string() } else { o }
}

struct Cause<'a> {
    why: &'a str,
    instead: &'a str,
    places: Vec<&'a J>,
}

fn causes<'a>(all: &[&'a J]) -> Vec<Cause<'a>> {
    let mut at = std::collections::HashMap::new();
    let mut out: Vec<Cause> = Vec::new();
    for &f in all {
        let (why, instead) = (text(f, "why"), text(f, "instead"));
        // (A syntax error is told by its place: no two are one cause.)
        let key = if why.contains("(1064)") { why.to_string() } else { alike(why) };
        let i = *at.entry((key, instead)).or_insert_with(|| {
            out.push(Cause { why, instead, places: Vec::new() });
            out.len() - 1
        });
        out[i].places.push(f);
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.places.len()));
    out
}

struct Page {
    o: String,
    left: usize,
}

impl Page {
    /// Where, and the statement.
    fn place(&mut self, f: &J, why: Option<&str>, body: &str) {
        let (file, times) = (h(text(f, "file")), n(f, "times"));
        self.o += &format!("<li class=\"place\" data-file=\"{}\"><p class=\"where\"><span class=\"mono\">{}</span>", file, if n(f, "line") == 0 { "A table".into() } else { format!("{}:{}", file, n(f, "line")) });
        let (what, sql) = (text(f, "what"), text(f, "sql"));
        // (Of a CREATE its name; else `what` is only the statement again.)
        if ["CREATE ", "ALTER ", "DROP "].iter().any(|v| what.starts_with(v)) && what != sql {
            self.o += &format!(" <strong>{}</strong>", h(what));
        }
        if times > 1 {
            self.o += &format!(" <span class=\"muted\">{} times</span>", num(times));
        }
        self.o += "</p>";
        if let Some(w) = why {
            self.o += &format!("<p class=\"small\">{}</p>", h(w));
        }
        self.o += &format!("<pre class=\"sql\">{}</pre>{}</li>", h(if sql.is_empty() { what } else { sql }), body);
    }

    fn causes(&mut self, all: &[&J], open: bool) {
        for c in causes(all) {
            let one = c.places.iter().all(|f| text(f, "why") == c.why);
            self.o += &format!("<details class=\"cause\"{}><summary><span class=\"cause-n\">{}</span> <span>{}</span></summary>", if open { " open" } else { "" }, num(c.places.len() as u64), h(if c.why.is_empty() { "No reason was given" } else { c.why }));
            if !c.instead.is_empty() {
                self.o += &format!("<p class=\"instead\"><strong>What to do:</strong> {}</p>", h(c.instead));
            }
            self.o += "<ul class=\"places\">";
            let shown = c.places.len().min(OF_A_CAUSE).min(self.left);
            for f in &c.places[..shown] {
                self.place(f, (!one).then(|| text(f, "why")), "");
            }
            self.left -= shown;
            self.o += "</ul>";
            if shown < c.places.len() {
                self.o += &format!("<p class=\"more-left\">{} not written out here: the report as JSON (--report) has them all.</p>", many((c.places.len() - shown) as u64, "more place is", "more places are"));
            }
            self.o += "</details>";
        }
    }

    fn section(&mut self, title: &str, all: &[&J], about: &str, open: bool) {
        if all.is_empty() {
            return;
        }
        self.o += &format!("<section class=\"panel part\"><h2>{} <span class=\"muted\">({})</span></h2><p class=\"muted\">{}</p>", h(title), num(all.len() as u64), h(about));
        self.causes(all, open);
        self.o += "</section>";
    }
}

/// How two answers differ (check_beside.rs), for a person.
fn kind_of(kind: &str) -> &str {
    match kind {
        "values" => "Other values",
        "rows" => "Another number of rows",
        "order" => "The same rows in another order",
        "type" => "Another type of a column",
        "table" => "A table holds something else",
        "error code" => "Another error number",
        "no answer" => "One of them gave no answer",
        "" => "Another answer",
        k => k,
    }
}

/// The answer in one sentence, and how it is meant.
fn answer(must: u64, differs: u64, unknown: u64, beside: u64) -> (&'static str, String) {
    if must > 0 {
        return ("bad", format!("{} must change before this database can move", many(must, "thing", "things")));
    }
    let mut but = Vec::new();
    if beside > 0 {
        but.push(format!("{} from your MySQL", many(beside, "answer differs", "answers differ")));
    }
    if differs > 0 {
        but.push(many(differs, "thing runs differently", "things run differently"));
    }
    if unknown > 0 {
        but.push(many(unknown, "is not known", "are not known"));
    }
    match but.split_last() {
        None => ("good", "Nothing that was given must change".into()),
        Some((last, [])) => ("warn", format!("Nothing must change; {}", last)),
        Some((last, more)) => ("warn", format!("Nothing must change; {} and {}", more.join(", "), last)),
    }
}

/// The report as a part of a page; None: this is no report.
pub fn part(json: &str) -> Option<String> {
    let j = parse_json(json)?;
    j.get("statements")?;
    let Some(J::Arr(findings)) = j.get("findings") else { return None };
    let of = |v: &str| findings.iter().filter(|f| text(f, "verdict") == v).collect::<Vec<_>>();
    let (must, follows, differs, unknown) = (of("must_change"), of("needs_a_change"), of("differs"), of("unknown"));
    let compared = j.get("beside").filter(|b| matches!(b, J::Obj(_)));
    let beside = compared.map_or(&[][..], |b| list(b, "differs"));
    let (state, said) = answer(must.len() as u64, differs.len() as u64, unknown.len() as u64, beside.len() as u64);
    let mut p = Page { o: String::new(), left: IN_ALL };
    p.o += &format!("<section class=\"panel answer\" data-state=\"{}\"><h1>{}.</h1>", state, h(&said));
    p.o += &format!("<p>{} run on a nadb made for this check.</p>", many(n(&j, "statements"), "statement was", "statements were"));
    if let Some(s) = j.get("source") {
        p.o += &format!("<p>{} found in {} of source; {} put together while the program runs and not tried.</p>", many(n(s, "statements"), "SQL statement was", "SQL statements were"), many(n(s, "files"), "file", "files"), many(n(s, "not_put_together"), "of them is", "of them are"));
    }
    if let Some(b) = compared {
        p.o += &format!("<p>The same was run on MySQL {}: {} compared, and {} whole. {}</p>", h(text(b, "version")), many(n(b, "compared"), "answer was", "answers were"), many(n(b, "tables"), "table", "tables"), if beside.is_empty() { "No answer differs.".into() } else { format!("{}.", many(beside.len() as u64, "answer differs", "answers differ")) });
    }
    p.o += "<p class=\"muted\">There is no score here: one trigger that keeps the stock right weighs more than ten thousand INSERTs. Read what is below.</p></section>";

    let mut files: Vec<&str> = findings.iter().chain(beside).map(|f| text(f, "file")).collect();
    files.sort_unstable();
    files.dedup();
    if !files.is_empty() {
        // (The script shows it: without one it does nothing.)
        p.o += "<form class=\"toolbar filter\" role=\"search\" hidden><label for=\"f-text\">Find</label><input id=\"f-text\" type=\"search\" placeholder=\"a table, a word, a reason\"><label for=\"f-file\">File</label><select id=\"f-file\"><option value=\"\">All files</option>";
        for f in files.iter().take(5000) {
            p.o += &format!("<option value=\"{0}\">{0}</option>", h(f));
        }
        p.o += "</select><span id=\"f-said\" class=\"muted\" role=\"status\"></span></form>";
    }

    p.section("Must change", &must, "nadb refused these. The largest cause comes first.", true);
    p.section("Waits for one of those", &follows, "These name something that must change first. They may be fine after that.", false);
    if !beside.is_empty() {
        p.o += &format!("<section class=\"panel part\"><h2>Answers that differ from your MySQL <span class=\"muted\">({})</span></h2><p class=\"muted\">Both ran the same statement on the same rows.</p>", num(beside.len() as u64));
        // By kind, as causes are.
        let mut kinds: Vec<(&str, Vec<&J>)> = Vec::new();
        for b in beside {
            match kinds.iter_mut().find(|(k, _)| *k == text(b, "kind")) {
                Some((_, l)) => l.push(b),
                None => kinds.push((text(b, "kind"), vec![b])),
            }
        }
        for (kind, l) in kinds {
            p.o += &format!("<details class=\"cause\" open><summary><span class=\"cause-n\">{}</span> <span>{}</span></summary><ul class=\"places\">", num(l.len() as u64), h(kind_of(kind)));
            if kind == "order" {
                p.o += "<p class=\"instead\"><strong>What to do:</strong> Rows that ORDER BY does not tell apart come in any order, in MySQL too: name a unique column last.</p>";
            }
            let shown = l.len().min(OF_A_CAUSE).min(p.left);
            for b in &l[..shown] {
                let known = match b.get("known") {
                    Some(J::Bool(true)) => "<p class=\"small\">This difference is known: docs/10-mysql-protocol.md.</p>".into(),
                    Some(J::Str(s)) if !s.is_empty() => format!("<p class=\"small\">Known: {}</p>", h(s)),
                    _ => String::new(),
                };
                let body = format!("<dl class=\"two\"><div><dt>nadb</dt><dd><pre class=\"sql\">{}</pre></dd></div><div><dt>MySQL</dt><dd><pre class=\"sql\">{}</pre></dd></div></dl>{}", h(text(b, "nadb")), h(text(b, "mysql")), known);
                p.place(b, None, &body);
            }
            p.left -= shown;
            p.o += "</ul>";
            if shown < l.len() {
                p.o += &format!("<p class=\"more-left\">{} not written out here: the report as JSON (--report) has them all.</p>", many((l.len() - shown) as u64, "more is", "more are"));
            }
            p.o += "</details>";
        }
        p.o += "</section>";
    }
    p.section("Runs, but not as in MySQL", &differs, "nadb takes these, and a part of them has no effect.", must.is_empty());
    p.section("Not known", &unknown, "Not tried, or refused for a reason MySQL would have too. Never counted as good.", false);

    p.o += "<section class=\"panel\"><h2>Not looked at</h2><ul class=\"reasons\">";
    for u in list(&j, "not_looked_at") {
        p.o += &format!("<li>{}</li>", h(u.str().unwrap_or("")));
    }
    p.o += "</ul></section><section class=\"panel\"><h2>Ran</h2><p class=\"muted\">These were not refused. That is all it means.</p>";
    if let Some(J::Obj(ran)) = j.get("ran") {
        let mut ran: Vec<(&String, u64)> = ran.iter().map(|(k, v)| (k, v.u64())).collect();
        ran.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        p.o += &match ran.is_empty() {
            true => "<p>Nothing.</p>".into(),
            false => format!("<p>{}.</p>", ran.iter().map(|(v, n)| format!("{} {}", num(*n), h(v))).collect::<Vec<_>>().join(", ")),
        };
    }
    let tables = list(&j, "tables");
    if !tables.is_empty() {
        const SHOWN: usize = 5000;
        p.o += &format!("<details{}><summary>{} made, {} put in</summary><table class=\"tables\"><thead><tr><th scope=\"col\">Table</th><th scope=\"col\" class=\"num\">Rows put in</th></tr></thead><tbody>", if tables.len() <= 30 { " open" } else { "" }, many(tables.len() as u64, "table", "tables"), many(tables.iter().map(|t| n(t, "rows")).sum(), "row", "rows"));
        for t in tables.iter().take(SHOWN) {
            p.o += &format!("<tr><td class=\"mono\">{}</td><td class=\"num\">{}</td></tr>", h(text(t, "name")), num(n(t, "rows")));
        }
        p.o += "</tbody></table>";
        if tables.len() > SHOWN {
            p.o += &format!("<p class=\"more-left\">{} more tables are in the report as JSON.</p>", num((tables.len() - SHOWN) as u64));
        }
        p.o += "</details>";
    }
    p.o += &format!("</section><p class=\"muted small\">Made by nadb check {}. It holds statements from your files, with their values: read it before you pass it on.</p>", h(text(&j, "nadb")));
    Some(p.o)
}

/// The report as one file that loads nothing.
pub fn whole(json: &str) -> Option<String> {
    let body = part(json)?;
    let hash = nadb_sql::hashfn::to_base64(&nadb_sql::hashfn::sha256(FILTER.as_bytes()));
    Some(format!(
        "<!DOCTYPE html>\n<html lang=\"en-GB\">\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'sha256-{}'; base-uri 'none'; form-action 'none'\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"color-scheme\" content=\"light dark\">\n<title>nadb check</title>\n<style>{}</style>\n</head>\n<body>\n<header class=\"top plain\"><div class=\"brand\"><span class=\"wordmark\">nadb</span> <span class=\"muted\">check</span></div></header>\n<main id=\"main\" class=\"check\">{}</main>\n<script>{}</script>\n</body>\n</html>\n",
        hash.trim(),
        STYLE,
        body,
        FILTER
    ))
}

// ---------- the page on this machine ----------

struct Shared {
    port: u16,
    dir: PathBuf,
    /// In the address that was printed: good for one page, once.
    ticket: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Files on their way: until they are all here nothing is checked.
    coming: usize,
    /// What the page that came with the ticket says with every request.
    key: Option<String>,
    /// The check that runs.
    child: Option<u32>,
    since: Option<Instant>,
    took: Duration,
    /// Its last word on how far it is.
    progress: String,
    report: Option<String>,
    error: Option<String>,
    stopped: bool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    /// What was dropped goes, and a new folder for the next.
    fn clear(&self) -> std::io::Result<()> {
        match std::fs::remove_dir_all(self.files()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::fs::DirBuilder::new().mode(0o700).create(self.files())
    }
}

pub fn secret() -> std::io::Result<String> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(crate::server::hex(&b))
}

pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// `nadb check --page [PORT]`: until Ctrl-C. Returns the exit code.
pub fn serve(port: u16) -> i32 {
    match serving(port) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("nadb check: {}", e);
            2
        }
    }
}

fn serving(port: u16) -> Result<(), String> {
    let l = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("port {}: {}", port, e))?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    let stop = crate::check::on_stop();
    let dir = std::env::temp_dir().join(format!("nadb-check-page-{}-{}", std::process::id(), port));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    let s = Arc::new(Shared { port, dir: dir.clone(), ticket: secret().map_err(|e| e.to_string())?, state: Mutex::default() });
    s.clear().map_err(|e| format!("{}: {}", dir.display(), e))?;
    println!("Open this page in a browser on this machine:\n\n  http://127.0.0.1:{}/#{}\n\nThe address works once, and from this machine only. What you drop there is kept in\n{} until the check is done.\nCtrl-C ends it.", port, s.ticket, dir.display());
    let _ = std::io::stdout().flush();
    let t = s.clone();
    each_caller(&l, move |c| answer_one(&t, c), || stop.load(Ordering::Relaxed));
    // The check removes its own nadb.
    halt(&s);
    let until = Instant::now() + Duration::from_secs(15);
    while s.state().child.is_some() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("{} is still there: {}", dir.display(), e))
}

/// A thread for each connection (64 at most), until `end` says so. `l` does not block.
pub fn each_caller(l: &TcpListener, answer: impl Fn(TcpStream) -> std::io::Result<()> + Send + Sync + 'static, end: impl Fn() -> bool) {
    let answer = Arc::new(answer);
    while !end() {
        match l.accept() {
            // (Each thread has one of these.)
            Ok(_) if Arc::strong_count(&answer) > 64 => {}
            Ok((c, _)) => {
                let answer = answer.clone();
                nadb_store::threads::detached(std::thread::Builder::new(), move || drop(c.set_nonblocking(false).and_then(|_| answer(c)))).expect("start a thread");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Ctrl-C for the check that runs.
fn halt(s: &Shared) {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let mut st = s.state();
    if let Some(p) = st.child {
        st.stopped = true;
        // Safety: a plain system call. The process is still ours: it is
        // waited for with this lock held.
        unsafe { kill(p as i32, 2) };
    }
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    host: String,
    origin: Option<String>,
    site: Option<String>,
    pub key: String,
    length: Option<u64>,
}

impl Request {
    /// Not from another name for this machine (DNS rebinding), nor from another
    /// site's page.
    pub fn is_ours(&self, port: u16) -> bool {
        let here = self.host == format!("127.0.0.1:{}", port) || self.host == format!("localhost:{}", port);
        here && self.origin.as_ref().is_none_or(|o| o.strip_prefix("http://") == Some(&self.host)) && matches!(self.site.as_deref(), None | Some("same-origin" | "none"))
    }

    /// Its body, if it came whole and is not too long.
    pub fn body(&self, from: &mut impl Read, most: u64) -> Option<String> {
        let n = self.length.filter(|n| *n <= most)?;
        let mut b = String::new();
        from.take(n).read_to_string(&mut b).ok().filter(|g| *g as u64 == n)?;
        Some(b)
    }
}

pub fn read_request(r: &mut impl BufRead) -> Option<Request> {
    let mut head = r.take(32 << 10);
    let mut line = String::new();
    head.read_line(&mut line).ok()?;
    let mut w = line.split_whitespace();
    let (method, target) = (w.next()?.to_string(), w.next()?.to_string());
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut q = Request { method, path: path.into(), query: query.into(), host: String::new(), origin: None, site: None, key: String::new(), length: None };
    loop {
        let mut l = String::new();
        if head.read_line(&mut l).ok()? == 0 {
            return None;
        }
        let l = l.trim_end();
        if l.is_empty() {
            return Some(q);
        }
        let (k, v) = l.split_once(':')?;
        let v = v.trim().to_string();
        match k.to_ascii_lowercase().as_str() {
            "host" => q.host = v,
            "origin" => q.origin = Some(v),
            "sec-fetch-site" => q.site = Some(v),
            "x-nadb-check" | "x-nadb-setup" => q.key = v,
            "content-length" => q.length = Some(v.parse().ok()?),
            "transfer-encoding" => return None,
            _ => {}
        }
    }
}

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn send(c: &mut TcpStream, status: &str, kind: &str, body: &str) -> std::io::Result<()> {
    write!(c, "HTTP/1.1 {}\r\nContent-Type: {}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Security-Policy: {}\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\nCross-Origin-Opener-Policy: same-origin\r\n\r\n", status, kind, body.len(), POLICY)?;
    c.write_all(body.as_bytes())?;
    c.flush()
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", crate::server::esc(s))
}

pub fn error(c: &mut TcpStream, status: &str, said: &str) -> std::io::Result<()> {
    send(c, status, "application/json", &format!("{{\"ok\":false,\"error\":{}}}", quoted(said)))
}

fn answer_one(s: &Arc<Shared>, mut c: TcpStream) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(60)))?;
    c.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut r = BufReader::with_capacity(64 << 10, c.try_clone()?);
    let Some(q) = read_request(&mut r) else { return error(&mut c, "400 Bad Request", "not a request this page makes") };
    if !q.is_ours(s.port) {
        return error(&mut c, "403 Forbidden", "only the page itself may ask");
    }
    if q.method == "GET" {
        if let Some((kind, body)) = page(&q.path) {
            return send(&mut c, "200 OK", kind, body);
        }
    }
    if (q.method.as_str(), q.path.as_str()) == ("POST", "/open") {
        let given = q.body(&mut r, 200).unwrap_or_default();
        let mut st = s.state();
        if st.key.is_some() || !same(&given, &s.ticket) {
            drop(st);
            return error(&mut c, "403 Forbidden", "This address was used already, or is not whole. Start nadb check --page again for a new one.");
        }
        let key = secret()?;
        st.key = Some(key.clone());
        drop(st);
        return send(&mut c, "200 OK", "application/json", &format!("{{\"ok\":true,\"key\":\"{}\"}}", key));
    }
    if !s.state().key.as_ref().is_some_and(|k| same(k, &q.key)) {
        return error(&mut c, "403 Forbidden", "Open the page with the address that nadb check --page printed.");
    }
    let ok = "{\"ok\":true}";
    match (q.method.as_str(), q.path.as_str()) {
        ("GET", "/state") => {
            let st = s.state();
            let state = if st.child.is_some() { "running" } else if st.report.is_some() { "done" } else if st.error.is_some() { "failed" } else { "idle" };
            let took = if st.child.is_some() { st.since.map_or(Duration::ZERO, |t| t.elapsed()) } else { st.took };
            let o = format!("{{\"ok\":true,\"state\":\"{}\",\"ms\":{},\"stopped\":{},\"progress\":{},\"error\":{}}}", state, took.as_millis(), st.stopped, if st.progress.is_empty() { "null" } else { &st.progress }, st.error.as_deref().map_or("null".into(), quoted));
            drop(st);
            send(&mut c, "200 OK", "application/json", &o)
        }
        ("GET", "/report" | "/report.html" | "/report.json") => {
            let Some(j) = s.state().report.clone() else { return error(&mut c, "404 Not Found", "there is no report yet") };
            let (kind, page) = match q.path.as_str() {
                "/report" => ("text/html", part(&j)),
                "/report.html" => ("text/html", whole(&j)),
                _ => ("application/json", Some(j)),
            };
            match page {
                Some(p) => send(&mut c, "200 OK", kind, &p),
                None => error(&mut c, "500 Internal Server Error", "the report cannot be read"),
            }
        }
        ("POST", "/new") => {
            let mut st = s.state();
            if st.child.is_some() || st.coming > 0 {
                let why = if st.coming > 0 { "a file is still on its way" } else { "a check is running" };
                drop(st);
                return error(&mut c, "409 Conflict", why);
            }
            let done = s.clear();
            *st = State { key: st.key.take(), ..State::default() };
            drop(st);
            match done {
                Ok(()) => send(&mut c, "200 OK", "application/json", ok),
                Err(e) => error(&mut c, "500 Internal Server Error", &e.to_string()),
            }
        }
        ("PUT", "/file") => match q.length.ok_or("no length".to_string()).and_then(|n| keep(s, &q.query, &mut r, n)) {
            Ok(()) => send(&mut c, "200 OK", "application/json", ok),
            Err(e) => error(&mut c, "409 Conflict", &e),
        },
        ("POST", "/start") => match q.body(&mut r, 1 << 20).ok_or("too long".to_string()).and_then(|b| start(s, &b)) {
            Ok(()) => send(&mut c, "200 OK", "application/json", ok),
            Err(e) => error(&mut c, "409 Conflict", &e),
        },
        ("POST", "/stop") => {
            halt(s);
            send(&mut c, "200 OK", "application/json", ok)
        }
        _ => error(&mut c, "404 Not Found", "there is nothing here"),
    }
}

/// The page's own files. (There is nothing of anybody's in these.)
fn page(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "/" => ("text/html", include_str!("../../../ui/check.html")),
        "/style.css" => ("text/css", STYLE),
        "/js/check.js" => ("text/javascript", include_str!("../../../ui/js/check.js")),
        "/js/util.js" => ("text/javascript", include_str!("../../../ui/js/util.js")),
        "/js/login.js" => ("text/javascript", include_str!("../../../ui/js/login.js")),
        "/js/check-report.js" => ("text/javascript", FILTER),
        _ => return None,
    })
}

/// All that a page's scripts import is served too: without one of them none runs.
#[cfg(test)]
pub fn whole_page(page: impl Fn(&str) -> Option<(&'static str, &'static str)>, first: &str) {
    let mut look = vec![first.to_string()];
    let mut seen = 0;
    while seen < look.len() {
        let js = page(&look[seen]).unwrap_or_else(|| panic!("{} is not served", look[seen])).1;
        for l in js.lines().filter(|l| l.starts_with("import ")) {
            let name = format!("js/{}", l.split("'./").nth(1).and_then(|n| n.split('\'').next()).unwrap());
            let name = if first.starts_with('/') { format!("/{}", name) } else { name };
            if !look.contains(&name) {
                look.push(name);
            }
        }
        seen += 1;
    }
    assert!(seen > 1);
}

/// A path as the page gives it, within our folder.
fn within(p: &str) -> Option<PathBuf> {
    let fine = !p.is_empty() && p.len() < 3000 && !p.contains('\0') && p.split('/').all(|c| !matches!(c, "" | "." | ".."));
    fine.then(|| PathBuf::from(p))
}

fn decoded(s: &str) -> Option<String> {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A dropped file goes to our folder as it comes: it may be larger than memory.
fn keep(s: &Shared, query: &str, from: &mut impl Read, length: u64) -> Result<(), String> {
    let p = query.strip_prefix("path=").and_then(decoded).and_then(|p| within(&p)).ok_or("not a name for a file")?;
    {
        let mut st = s.state();
        if st.child.is_some() {
            return Err("a check is running".into());
        }
        st.coming += 1;
    }
    struct Came<'a>(&'a Shared);
    impl Drop for Came<'_> {
        fn drop(&mut self) {
            self.0.state().coming -= 1;
        }
    }
    let _came = Came(s);
    let to = s.files().join(&p);
    let bad = |e: std::io::Error| format!("{}: {}", p.display(), if e.kind() == std::io::ErrorKind::AlreadyExists { "there are two files of this name".into() } else { e.to_string() });
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(to.parent().unwrap()).map_err(bad)?;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&to).map_err(bad)?;
    let got = std::io::copy(&mut from.take(length), &mut f).and_then(|n| if n == length { Ok(()) } else { Err(std::io::Error::other("it did not come whole")) });
    got.map_err(|e| {
        let _ = std::fs::remove_file(&to);
        bad(e)
    })
}

/// Runs `nadb check` on what was dropped, as a process of its own.
fn start(s: &Arc<Shared>, ask: &str) -> Result<(), String> {
    let j = parse_json(ask).ok_or("not a request this page makes")?;
    let given = |p: &str| within(p).filter(|p| s.files().join(p).exists()).map(|p| Path::new(".").join(p)).ok_or(format!("{} did not arrive", p));
    let mut st = s.state();
    if st.child.is_some() {
        return Err("a check is running".into());
    }
    if st.coming > 0 {
        return Err("a file is still on its way".into());
    }
    let mut c = std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    c.arg("check");
    for p in list(&j, "sql") {
        c.arg(given(p.str().unwrap_or(""))?);
    }
    if !text(&j, "log").is_empty() {
        c.arg("--queries").arg(given(text(&j, "log"))?);
    }
    if j.get("source") == Some(&J::Bool(true)) {
        c.args(["--source", "."]);
    }
    let db = text(&j, "db").trim();
    if !db.is_empty() {
        if db.starts_with('-') {
            return Err("a database name does not start with -".into());
        }
        c.args(["--db", db]);
    }
    let report = s.dir.join("report.json");
    let _ = std::fs::remove_file(&report);
    let mut child = c
        .args(["--progress", "--report"])
        .arg(&report)
        .current_dir(s.files())
        .env("TMPDIR", &s.dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    *st = State { key: st.key.take(), child: Some(child.id()), since: Some(Instant::now()), ..State::default() };
    drop(st);
    let s = s.clone();
    nadb_store::threads::detached(std::thread::Builder::new(), move || {
        let mut last = String::new();
        for l in BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok) {
            if l.starts_with('{') {
                s.state().progress = l;
            } else if !l.trim().is_empty() {
                last = l.trim_start_matches("nadb check: ").to_string();
            }
        }
        let mut st = s.state();
        let code = child.wait().ok().and_then(|c| c.code());
        st.child = None;
        st.took = st.since.map_or(Duration::ZERO, |t| t.elapsed());
        match (code, std::fs::read_to_string(&report)) {
            (Some(0 | 1 | 3), Ok(r)) => st.report = Some(r),
            _ if st.stopped => st.error = Some("The check was stopped.".into()),
            _ => st.error = Some(if last.is_empty() { "The check ended without a report.".into() } else { last }),
        }
        // What was dropped has done its work.
        let _ = std::fs::remove_file(&report);
        let _ = s.clear();
    })
    .expect("start a thread");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVIL: &str = "</pre><script>alert(1)</script><img src=x onerror='a'>\\u202e\\u0000";

    fn finding(v: &str, why: &str, line: usize) -> String {
        format!("{{\"file\":\"a{EVIL}.sql\",\"line\":{line},\"verdict\":\"{v}\",\"what\":\"{EVIL}\",\"why\":\"{why}{EVIL}\",\"instead\":\"{EVIL}\",\"times\":2,\"sql\":\"{EVIL}\"}}")
    }

    #[test]
    fn nothing_of_a_dump_is_a_tag() {
        let j = format!("{{\"nadb\":\"{EVIL}\",\"statements\":3,\"ran\":{{\"{EVIL}\":1}},\"tables\":[{{\"name\":\"{EVIL}\",\"rows\":1234567}}],\"findings\":[{},{},{}],\"beside\":{{\"version\":\"{EVIL}\",\"compared\":1,\"tables\":1,\"differs\":[{{\"file\":\"{EVIL}\",\"line\":1,\"sql\":\"{EVIL}\",\"nadb\":\"{EVIL}\",\"mysql\":\"{EVIL}\",\"kind\":\"{EVIL}\",\"known\":\"{EVIL}\"}}]}},\"not_looked_at\":[\"{EVIL}\"]}}", finding("must_change", "x", 1), finding("unknown", "y", 2), finding("differs", "z", 3));
        let p = whole(&j).unwrap();
        assert!(!p.contains("<script>alert") && !p.contains("<img") && !p.contains('\u{202e}') && !p.contains('\0'));
        assert_eq!(p.matches("<script").count(), 1);
        assert!(p.contains("1 thing must change before this database can move") && p.contains("Answers that differ from your MySQL") && p.contains("1,234,567"));
        // Nothing is loaded from elsewhere, and there is no percentage.
        assert!(!p.contains("http://") && !p.contains("https://") && !p.contains(" src=\""));
        assert!(part("{}").is_none() && part("[1").is_none() && part("").is_none());
    }

    #[test]
    fn one_cause_is_told_once() {
        let f = |why: &str, line| format!("{{\"file\":\"a\",\"line\":{line},\"verdict\":\"must_change\",\"what\":\"w\",\"why\":\"{why}\",\"instead\":\"i\",\"times\":1}}");
        let j = format!("{{\"statements\":3,\"findings\":[{},{},{}]}}", f("Data too long for column 'a' at row 1 (1406)", 1), f("Data too long for column 'b' at row 7 (1406)", 2), f("other", 3));
        let p = part(&j).unwrap();
        assert_eq!(p.matches("<details class=\"cause\"").count(), 2);
        assert!(p.contains("3 things must change") && p.contains("column &#39;b&#39; at row 7"));
    }

    #[test]
    fn the_page_is_whole() {
        whole_page(page, "/js/check.js");
    }

    #[test]
    fn the_sentence() {
        assert_eq!(answer(6, 1, 1, 0).1, "6 things must change before this database can move");
        assert_eq!(answer(0, 3, 0, 0).1, "Nothing must change; 3 things run differently");
        assert_eq!(answer(0, 1, 2, 4).1, "Nothing must change; 4 answers differ from your MySQL, 1 thing runs differently and 2 are not known");
        assert_eq!(answer(0, 0, 0, 0).0, "good");
    }

    #[test]
    fn a_name_stays_in_the_folder() {
        for bad in ["", "/etc/passwd", "../a", "a/../b", "a//b", "a/./b", "a\0b", "a/"] {
            assert_eq!(within(bad), None, "{:?}", bad);
        }
        assert_eq!(within("a b/ü.sql"), Some("a b/ü.sql".into()));
        assert_eq!((decoded("a%20b%2Fc"), decoded("%zz"), decoded("%2")), (Some("a b/c".into()), None, None));
    }
}
