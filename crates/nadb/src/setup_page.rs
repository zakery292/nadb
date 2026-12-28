//! `nadb setup --web`: the same setup as in the terminal (setup.rs), led by a
//! page in a browser.
//!
//! On 127.0.0.1 only. Every request needs the token of the address (in its
//! path), and all but the page's own files a key too, which the address gives
//! away once. Host and Origin are looked at, so no other site can ask. What is
//! seen and done goes to the page as events; the cluster key is in none of
//! them.
//!
//! One thread does the work, one thing at a time; the page only asks for it.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::check_page::{each_caller, error, read_request, same, secret, send};
use crate::json::{obj, J};
use crate::remote::Host;
use crate::setup::{self, Answer, Stand, Wanted};

const STYLE: &str = concat!(include_str!("../../../ui/style.css"), "\n", include_str!("../../../ui/setup.css"));
/// So long without a click, and it ends.
const IDLE: Duration = Duration::from_secs(30 * 60);
const BODY: u64 = 64 << 10;

struct Shared {
    port: u16,
    ticket: String,
    /// The plan was given (`--plan`): it is the person's file, and stays as it is.
    given: Option<String>,
    user: String,
    state: Mutex<State>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// The questions.
    Ask,
    Looking,
    /// Something is in the way.
    Red,
    /// The plan is there and waits for a yes.
    Plan,
    Doing,
    Failed,
    Undoing,
    Undone,
    Already,
    Done,
}

impl Phase {
    fn word(self) -> &'static str {
        match self {
            Phase::Ask => "ask",
            Phase::Looking => "looking",
            Phase::Red => "red",
            Phase::Plan => "plan",
            Phase::Doing => "doing",
            Phase::Failed => "failed",
            Phase::Undoing => "undoing",
            Phase::Undone => "undone",
            Phase::Already => "already",
            Phase::Done => "done",
        }
    }
    fn works(self) -> bool {
        matches!(self, Phase::Looking | Phase::Doing | Phase::Undoing)
    }
}

/// The answer to the plan: the account, or no.
type Yes = Option<(String, String)>;

struct State {
    key: Option<String>,
    phase: Phase,
    /// A thread is at it; also while the plan waits.
    busy: bool,
    events: Vec<J>,
    error: Option<String>,
    /// The machines of the plan that is worked on.
    nodes: J,
    account: bool,
    answer: Option<Yes>,
    end: Option<J>,
    /// One that was made up: only until the page says that it has shown it, and
    /// only in an answer of its own.
    password: Option<String>,
    /// Stopped from the page: what was asked to stop is the work, not nadb.
    halting: bool,
    clicked: Instant,
    /// The page has shown the end, or was told to close.
    over: bool,
}

impl State {
    /// `stop`: Ctrl-C, or the page's Stop. (That the page looks how it goes is no click.)
    fn ends(&self, stop: bool) -> bool {
        self.over || stop && !self.halting || !self.phase.works() && self.clicked.elapsed() > IDLE
    }
}

impl Shared {
    fn new(port: u16, given: Option<String>, user: String) -> std::io::Result<Shared> {
        let state = State { key: None, phase: Phase::Ask, busy: false, events: Vec::new(), error: None, nodes: J::Null, account: true, answer: None, end: None, password: None, halting: false, clicked: Instant::now(), over: false };
        Ok(Shared { port, ticket: secret()?, given, user, state: Mutex::new(state) })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn file(&self) -> &str {
        self.given.as_deref().unwrap_or(setup::SAVED)
    }

    fn goes(&self, phase: Phase, error: Option<String>) {
        let mut st = self.state();
        (st.phase, st.error, st.clicked) = (phase, error.map(hidden), Instant::now());
    }

    fn tell(&self, j: J) {
        self.state().events.push(clean(j));
    }
}

/// Nothing as long as a key leaves here, whatever said it. (None does; this is
/// for the day one would.)
fn hidden(t: String) -> String {
    let mut o = String::with_capacity(t.len());
    let mut run = String::new();
    for c in t.chars().map(Some).chain([None]) {
        match c {
            Some(c) if c.is_ascii_hexdigit() => run.push(c),
            c => {
                o += if run.len() >= 64 { "(hidden)" } else { &run };
                run.clear();
                o.extend(c);
            }
        }
    }
    o
}

fn clean(j: J) -> J {
    match j {
        J::Str(s) => J::Str(hidden(s)),
        J::List(l) => J::List(l.into_iter().map(clean).collect()),
        J::Obj(o) => J::Obj(o.into_iter().map(|(k, v)| (k, clean(v))).collect()),
        j => j,
    }
}

pub fn serve(port: u16, plan: Option<String>, user: Option<String>) -> Result<(), String> {
    match &plan {
        Some(f) => drop(read_plan(f)?),
        // (A link in its place is told now, not after all the answers.)
        None => drop(setup::saved(setup::SAVED)?),
    }
    let l = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("port {}: {}", port, e))?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    let stop = crate::check::on_stop();
    let s = Arc::new(Shared::new(port, plan, user.unwrap_or_else(|| "root".into())).map_err(|e| e.to_string())?);
    println!("Open this address in a browser on this machine:\n\n  http://127.0.0.1:{0}/{1}/\n\nIt opens once, and from this machine only. If the browser is on another one, run this there\nfirst, and open the address there:\n\n  ssh -L {0}:127.0.0.1:{0} {2}\n\nIt ends when the setup is done, or after {3} minutes without a click. Ctrl-C ends it now;\nthe same command goes on from there.", port, s.ticket, here(), IDLE.as_secs() / 60);
    let _ = std::io::stdout().flush();
    let (t, u) = (s.clone(), s.clone());
    each_caller(&l, move |c| answer_one(&t, c), || u.state().ends(stop.load(Ordering::Relaxed)));
    drop(l);
    // What is at work stops, and takes its folders on the machines with it.
    let over = s.state().over;
    if s.state().busy {
        stop.store(true, Ordering::Relaxed);
    }
    let until = Instant::now() + Duration::from_secs(60);
    while s.state().busy && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let st = s.state();
    match &st.end {
        // (The page has shown it: not twice.)
        Some(_) if over => println!("\nThe cluster runs. The page has shown its address and its account."),
        Some(e) => println!("\n{}", setup::summary(e, st.password.as_deref())),
        None if st.phase == Phase::Failed || st.phase == Phase::Doing => println!("\nIt is not finished. What is done stays; the same command goes on or undoes it."),
        None => println!("\nEnded."),
    }
    Ok(())
}

/// This machine for `ssh -L`, as far as it knows itself.
fn here() -> String {
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| "user".into());
    // (What the person's own ssh came to.)
    let at = std::env::var("SSH_CONNECTION").ok().and_then(|c| c.split_whitespace().nth(2).map(String::from));
    let name = || std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|n| n.trim().to_string());
    format!("{}@{}", user, at.or_else(name).unwrap_or_else(|| "this-machine".into()))
}

fn read_plan(file: &str) -> Result<Wanted, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {}", file, e))?;
    Wanted::read(text).map_err(|e| format!("{}: {}", file, e))
}

/// The plan there is, if one is.
fn plan_of(s: &Shared) -> Result<Option<Wanted>, String> {
    if let Some(f) = &s.given {
        return read_plan(f).map(Some);
    }
    let Some((text, _)) = setup::saved(s.file())? else { return Ok(None) };
    Wanted::read(text).map(Some).map_err(|e| format!("{}: {}", s.file(), e))
}

/// The machines as the page shows them.
fn nodes_of(w: &Wanted) -> J {
    let one = |n: &setup::Node| {
        let kind = if n.m.kind == nadb_core::NodeKind::Data { "data" } else { "witness" };
        obj([("node", (n.m.id as u64).into()), ("to", n.host.0.as_str().into()), ("address", n.m.host.as_str().into()), ("kind", kind.into()), ("ports", format!("{}:{}", n.m.peer_port, n.m.client_port).into())])
    };
    J::List(w.nodes.iter().map(one).collect())
}

/// The plan that is there already, if one is.
fn form(s: &Shared) -> J {
    let (w, wrong) = match plan_of(s) {
        Ok(w) => (w, None),
        Err(e) => (None, Some(e)),
    };
    // The person's own file goes as it is, as in the terminal.
    let own = s.given.is_none() && matches!(setup::saved(s.file()), Err(_) | Ok(Some((_, false))));
    let get = |n: &str| w.as_ref().and_then(|w| w.get(n)).map(String::from);
    obj([
        ("file", s.file().into()),
        ("given", s.given.is_some().into()),
        ("own", own.into()),
        ("wrong", wrong.into()),
        ("nodes", w.as_ref().map(nodes_of).into()),
        ("mysql", get("mysql").into()),
        ("http", get("http").into()),
        ("dir", get("dir").unwrap_or_else(|| setup::DATA.into()).into()),
        ("user", s.user.as_str().into()),
    ])
}

// ---------- the work ----------

/// The answers of the page become the file, as in the terminal. What else
/// somebody wrote into it stays.
fn save(file: &str, j: &J) -> Result<(), String> {
    let mut nodes = Vec::new();
    for (i, n) in j.list("nodes").iter().enumerate() {
        let of = |e: String| format!("machine {}: {}", i + 1, e);
        let ports = Some(n.text("ports")).filter(|p| !p.is_empty()).unwrap_or(setup::PORTS);
        if !ports.split(':').all(|p| p.parse::<u16>().is_ok()) {
            return Err(of("two ports".into()));
        }
        nodes.push(Answer { to: Host::new(n.text("to")).map_err(of)?, address: setup::good_address(n.text("address")).map_err(of)?, kind: setup::good_kind(n.text("kind")).map_err(of)?, ports: ports.into() });
    }
    if nodes.is_empty() {
        return Err("name a machine first".into());
    }
    // A port alone is one on all addresses.
    let at = |name: &str, what: &str| -> Result<String, String> {
        let (host, port) = j.text(name).rsplit_once(':').unwrap_or(("0.0.0.0", j.text(name)));
        let port = setup::good_port(port).map_err(|e| format!("{}: {}", what, e))?;
        Ok(format!("{}:{}", setup::good_address(host).map_err(|e| format!("{}: {}", what, e))?, port))
    };
    let dir = j.text("dir");
    if !dir.starts_with('/') || dir.contains(['"', '#']) || dir.contains(char::is_control) {
        return Err(format!("the folder for the data: written in full, as {}", setup::DATA));
    }
    let mut text = setup::written(&nodes, &at("mysql", "the port for MySQL clients")?, &at("http", "the port of the web console")?, dir);
    let had = setup::saved(file)?.map(|h| h.0);
    for l in had.iter().flat_map(|h| h.lines()).filter(|l| !l.starts_with(setup::MADE)) {
        let name = crate::conf::plain(l).split('=').next().unwrap_or("").trim();
        let asked = name.starts_with("node.") || name.starts_with("ssh.") || matches!(name, "cluster" | "mysql" | "http" | "dir") || l.trim().is_empty();
        if !asked {
            text += &format!("{}\n", l);
        }
    }
    setup::keep(file, had.as_deref(), &text)
}

/// Start `work` on the plan, unless something is at work.
fn start(s: &Arc<Shared>, phase: Phase, work: fn(&Shared, &Wanted) -> (Phase, Option<String>)) -> Result<(), String> {
    let w = plan_of(s)?.ok_or("name a machine first")?;
    let mut st = s.state();
    if st.busy {
        return Err("something is at work already".into());
    }
    if st.end.is_some() {
        return Err("this cluster is set up".into());
    }
    let key = st.key.take();
    *st = State { key, phase, busy: true, events: Vec::new(), error: None, nodes: nodes_of(&w), account: w.get("mysql").is_some(), answer: None, end: None, password: None, halting: false, clicked: Instant::now(), over: false };
    drop(st);
    let s = s.clone();
    let started = nadb_store::threads::detached(std::thread::Builder::new(), move || {
        // (Whatever becomes of it, the page must not wait for ever.)
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&s, &w)));
        let (phase, error) = done.unwrap_or_else(|_| (Phase::Failed, Some("nadb setup broke off; the terminal says where".into())));
        let mut st = s.state();
        if st.halting {
            crate::check::on_stop().store(false, Ordering::Relaxed);
        }
        (st.halting, st.busy) = (false, false);
        (st.phase, st.error, st.clicked) = (phase, error.map(hidden), Instant::now());
    });
    started.map(drop).map_err(|e| e.to_string())
}

/// Look, plan, wait for the yes, do it: setup::run with a page to ask.
fn set_up(s: &Shared, w: &Wanted) -> (Phase, Option<String>) {
    let tell = |j: J| s.tell(j);
    let l = setup::look(w, &tell);
    if setup::stopped() {
        return (Phase::Ask, Some("stopped; nothing was changed".into()));
    }
    match setup::planned(w, &l, true, &tell) {
        Err(e) => return (Phase::Red, Some(e)),
        Ok(Stand::Red) => return (Phase::Red, None),
        Ok(Stand::Already) => return (Phase::Already, None),
        Ok(Stand::Planned) => s.goes(Phase::Plan, None),
    }
    let answer = loop {
        if setup::stopped() {
            return (Phase::Ask, Some("stopped; nothing was changed".into()));
        }
        if let Some(a) = s.state().answer.take() {
            break a;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let Some((user, password)) = answer else { return (Phase::Ask, None) };
    let since = Instant::now();
    let account = w.get("mysql").is_some();
    let made = if account && password.is_empty() {
        match setup::made_up() {
            Ok(p) => Some(p),
            Err(e) => return (Phase::Red, Some(e)),
        }
    } else {
        None
    };
    let account = account.then(|| (user.as_str(), made.as_deref().unwrap_or(&password)));
    if let Err(e) = setup::carry_out(w, &l, account, &tell) {
        return (Phase::Failed, Some(e));
    }
    drop(l);
    let mut st = s.state();
    (st.end, st.password) = (Some(setup::end(w, since.elapsed().as_secs_f64(), &user)), made);
    (Phase::Done, None)
}

fn undo(s: &Shared, w: &Wanted) -> (Phase, Option<String>) {
    match setup::undo_all(w, &|| Ok(true), &|j| s.tell(j)) {
        Ok(()) => (Phase::Undone, None),
        // (Refused, or half done?)
        Err(e) if s.state().events.iter().any(|j| j.text("state") == "failed") => (Phase::Failed, Some(e)),
        Err(e) => (Phase::Red, Some(e)),
    }
}

// ---------- the page ----------

fn state(s: &Shared) -> J {
    // (Files are read without the lock.)
    let form = if s.state().phase == Phase::Ask { form(s) } else { J::Null };
    let st = s.state();
    obj([
        ("ok", true.into()),
        ("phase", st.phase.word().into()),
        ("error", st.error.clone().into()),
        ("form", form),
        ("nodes", st.nodes.clone()),
        ("account", st.account.into()),
        ("user", s.user.as_str().into()),
        ("events", st.events.clone().into()),
        ("end", st.end.clone().into()),
        ("stopping", st.halting.into()),
    ])
}

/// What a button of the page does.
fn act(s: &Arc<Shared>, what: &str, j: &J) -> Result<J, String> {
    let fine = Ok(obj([("ok", true.into())]));
    s.state().clicked = Instant::now();
    match what {
        "machine" => {
            let (_, own) = setup::machine(j.text("to")).map_err(hidden)?;
            Ok(obj([("ok", true.into()), ("addresses", own.into_iter().map(J::from).collect::<Vec<_>>().into())]))
        }
        "look" => {
            if s.state().busy {
                return Err("something is at work already".into());
            }
            if !j.list("nodes").is_empty() {
                if s.given.is_some() {
                    return Err(format!("the plan is your file {}: change it there", s.file()));
                }
                save(s.file(), j)?;
            }
            start(s, Phase::Looking, set_up)?;
            fine
        }
        "undo" => {
            start(s, Phase::Undoing, undo)?;
            fine
        }
        "yes" => {
            let mut st = s.state();
            if st.phase != Phase::Plan || st.answer.is_some() {
                return Err("there is no plan that waits for an answer".into());
            }
            let user = if j.text("user").is_empty() { s.user.as_str() } else { j.text("user") };
            if st.account {
                crate::reach::good_user(user)?;
                if j.text("password").chars().any(char::is_control) {
                    return Err("a password is one line".into());
                }
            }
            st.phase = Phase::Doing;
            st.answer = Some(Some((user.into(), j.text("password").into())));
            fine
        }
        "no" => {
            let mut st = s.state();
            if st.phase == Phase::Plan && st.answer.is_none() {
                st.answer = Some(None);
            } else if !st.busy && st.end.is_none() {
                (st.phase, st.error) = (Phase::Ask, None);
            }
            fine
        }
        "stop" => {
            let mut st = s.state();
            if st.phase.works() && st.busy {
                st.halting = true;
                crate::check::on_stop().store(true, Ordering::Relaxed);
            }
            fine
        }
        // One that was made up; again if the page was loaded anew before it said "end".
        "password" => {
            let st = s.state();
            if st.phase != Phase::Done {
                return Err("there is none yet".into());
            }
            Ok(obj([("ok", true.into()), ("password", st.password.clone().into())]))
        }
        "end" => {
            if s.state().phase.works() {
                return Err("something is at work: stop it first".into());
            }
            fine
        }
        _ => Err("there is nothing here".into()),
    }
}

/// The page's own files. (There is nothing of anybody's in these.)
fn page(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "" => ("text/html", include_str!("../../../ui/setup.html")),
        "style.css" => ("text/css", STYLE),
        "js/setup.js" => ("text/javascript", include_str!("../../../ui/js/setup.js")),
        "js/util.js" => ("text/javascript", include_str!("../../../ui/js/util.js")),
        "js/login.js" => ("text/javascript", include_str!("../../../ui/js/login.js")),
        _ => return None,
    })
}

fn answer_one(s: &Arc<Shared>, mut c: TcpStream) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(20)))?;
    c.set_write_timeout(Some(Duration::from_secs(20)))?;
    let mut r = BufReader::new(c.try_clone()?);
    respond(s, &mut r, &mut c)
}

fn respond(s: &Arc<Shared>, r: &mut impl BufRead, c: &mut TcpStream) -> std::io::Result<()> {
    let Some(q) = read_request(r) else { return error(c, "400 Bad Request", "not a request this page makes") };
    if !q.is_ours(s.port) {
        return error(c, "403 Forbidden", "only the page itself may ask");
    }
    let (ticket, path) = q.path.strip_prefix('/').and_then(|p| p.split_once('/')).unwrap_or(("", ""));
    if !same(ticket, &s.ticket) || !q.query.is_empty() {
        return error(c, "403 Forbidden", "Open the address that nadb setup --web printed, the whole of it.");
    }
    if let Some((kind, body)) = page(path).filter(|_| q.method == "GET") {
        return send(c, "200 OK", kind, body);
    }
    let json = |c: &mut TcpStream, j: J| send(c, "200 OK", "application/json", &j.to_string());
    if (q.method.as_str(), path) == ("POST", "open") {
        let mut st = s.state();
        if st.key.is_some() {
            drop(st);
            return error(c, "403 Forbidden", "This address was opened already. Go on in that window, or end nadb setup --web with Ctrl-C and start it again: it goes on from there.");
        }
        let key = secret()?;
        (st.key, st.clicked) = (Some(key.clone()), Instant::now());
        drop(st);
        return json(c, obj([("ok", true.into()), ("key", key.into())]));
    }
    if !s.state().key.as_ref().is_some_and(|k| same(k, &q.key)) {
        return error(c, "403 Forbidden", "This window is not the one that opened the address. Go on in that one, or start nadb setup --web again.");
    }
    match q.method.as_str() {
        "GET" if path == "state" => json(c, state(s)),
        "POST" => {
            let j = match q.body(&mut r.by_ref(), BODY).map(|b| if b.is_empty() { Some(J::Null) } else { J::parse(&b) }) {
                Some(Some(j)) => j,
                _ => return error(c, "400 Bad Request", "not a request this page makes"),
            };
            match act(s, path, &j) {
                Ok(j) => {
                    let sent = json(c, j);
                    if path == "end" {
                        s.state().over = true;
                    }
                    sent
                }
                Err(e) => error(c, "409 Conflict", &e),
            }
        }
        _ => error(c, "404 Not Found", "there is nothing here"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn page_of(given: Option<String>) -> (Arc<Shared>, impl Fn(&str, &str, &[(&str, &str)], &str) -> (u16, String)) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let s = Arc::new(Shared::new(port, given, "root".into()).unwrap());
        let t = s.clone();
        nadb_store::threads::detached(std::thread::Builder::new(), move || l.incoming().flatten().for_each(|c| drop(answer_one(&t, c)))).unwrap();
        let ask = move |method: &str, path: &str, head: &[(&str, &str)], body: &str| {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let host = if head.iter().any(|h| h.0 == "Host") { String::new() } else { format!("Host: 127.0.0.1:{}\r\n", port) };
            let more: String = head.iter().map(|(k, v)| format!("{}: {}\r\n", k, v)).collect();
            write!(c, "{} {} HTTP/1.1\r\n{}{}Content-Length: {}\r\n\r\n{}", method, path, host, more, body.len(), body).unwrap();
            let mut o = String::new();
            let _ = c.read_to_string(&mut o);
            (o.split(' ').nth(1).unwrap_or("0").parse().unwrap(), o.split_once("\r\n\r\n").map_or(String::new(), |b| b.1.into()))
        };
        (s, ask)
    }

    #[test]
    fn only_the_page_gets_in() {
        let (s, ask) = page_of(Some("/nowhere/plan.conf".into()));
        let at = |p: &str| format!("/{}/{}", s.ticket, p);
        // Not a file of it without the token.
        for p in ["/", "/style.css", "/state", "//", "/0/", &format!("/{}/", "0".repeat(64)), &format!("/{}", s.ticket)] {
            assert_eq!(ask("GET", p, &[], "").0, 403, "{}", p);
        }
        assert!(ask("GET", &at(""), &[], "").1.contains("<title>nadb setup"));
        assert_eq!(ask("GET", &at("js/setup.js"), &[], "").0, 200);
        // Nor from another name, site or window, with it.
        let here = format!("127.0.0.1:{}", s.port);
        for h in [("Host", "evil.example.com"), ("Host", "127.0.0.1"), ("Origin", "http://evil.example.com"), ("Origin", "null"), ("Origin", &format!("https://{}", here)), ("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Site", "same-site")] {
            assert_eq!(ask("GET", &at(""), &[h], "").0, 403, "{:?}", h);
            assert_eq!(ask("POST", &at("open"), &[h], "").0, 403, "{:?}", h);
        }
        assert_eq!(ask("GET", &at("state"), &[], "").0, 403);
        // The key is given away once.
        let key = J::parse(&ask("POST", &at("open"), &[("Origin", &format!("http://{}", here))], "").1).unwrap().text("key").to_string();
        assert_eq!((key.len(), ask("POST", &at("open"), &[], "").0), (64, 403));
        assert_eq!(ask("GET", &at("state"), &[("X-Nadb-Setup", &s.ticket)], "").0, 403);
        let k = [("X-Nadb-Setup", key.as_str())];
        let (code, said) = ask("GET", &at("state"), &k, "");
        assert_eq!((code, J::parse(&said).unwrap().text("phase")), (200, "ask"));
        assert_eq!(ask("GET", "/state", &k, "").0, 403);
        // What makes no sense now is refused.
        assert_eq!(ask("POST", &at("yes"), &k, "{}").0, 409);
        assert_eq!(ask("POST", &at("yes"), &k, "{").0, 400);
        assert_eq!(ask("POST", &at("look"), &k, "{\"nodes\":[{}]}").0, 409);
        assert_eq!(ask("GET", &at("end"), &k, "").0, 404);
        assert!(!s.state().over);
        assert_eq!(ask("POST", &at("end"), &k, "").0, 200);
        assert!(s.state().over || { std::thread::sleep(Duration::from_millis(200)); s.state().over });
    }

    #[test]
    fn the_page_is_whole() {
        crate::check_page::whole_page(page, "js/setup.js");
    }

    #[test]
    fn ends_by_itself() {
        let s = Shared::new(1, None, "root".into()).unwrap();
        let mut st = s.state();
        assert!(!st.ends(false) && st.ends(true));
        st.halting = true;
        assert!(!st.ends(true));
        let Some(long_ago) = Instant::now().checked_sub(IDLE + Duration::from_secs(1)) else { return };
        st.clicked = long_ago;
        st.phase = Phase::Doing;
        assert!(!st.ends(false));
        for p in [Phase::Ask, Phase::Plan, Phase::Failed, Phase::Done] {
            st.phase = p;
            assert!(st.ends(false), "{:?}", p);
        }
    }

    #[test]
    fn a_password_has_its_own_answer() {
        let s = Arc::new(Shared::new(1, None, "root".into()).unwrap());
        s.state().password = Some("made-up".into());
        assert!(act(&s, "password", &J::Null).is_err());
        s.goes(Phase::Done, None);
        assert!(!state(&s).to_string().contains("made-up"));
        assert_eq!(act(&s, "password", &J::Null).unwrap().text("password"), "made-up");
    }

    #[test]
    fn no_key_gets_out() {
        let key = crate::link::fresh_key().unwrap();
        let (s, _) = page_of(None);
        s.tell(obj([("said", format!("x {} y", key).into()), ("steps", vec![obj([("text", key.as_str().into())])].into())]));
        s.goes(Phase::Red, Some(format!("k={}", key)));
        let said = state(&s).to_string();
        assert!(!said.contains(&key) && said.contains("x (hidden) y") && said.contains("k=(hidden)"), "{}", said);
        assert_eq!(hidden("run 7821bd9c4753, é".into()), "run 7821bd9c4753, é");
    }

    #[test]
    fn the_answers_become_the_file() {
        let dir = std::env::temp_dir().join(format!("nadb-setup-page-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("plan.conf").to_string_lossy().into_owned();
        let save_as = |j: &str| save(&file, &J::parse(j).unwrap());
        let ok = r#"{"nodes":[{"to":"root@db1","address":"10.0.0.1","kind":"data"},{"to":"local","address":"10.0.0.2","kind":"witness","ports":"7101:7201"}],"mysql":"3306","http":"10.0.0.1:7300","dir":"/var/lib/nadb"}"#;
        std::fs::write(&file, "# mine\ntls = require\nnode.7 = data 10.0.0.9:1:2\nmysql = 0.0.0.0:1\n").unwrap();
        // The person's own is not replaced; what setup made is, and what was added stays.
        assert!(save_as(ok).unwrap_err().contains("not written by nadb setup"));
        let mine = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{} x\n{}", setup::MADE, mine)).unwrap();
        save_as(ok).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.ends_with("node.0 = data 10.0.0.1:7100:7200\nssh.0 = root@db1\nnode.1 = witness 10.0.0.2:7101:7201\nssh.1 = local\nmysql = 0.0.0.0:3306\nhttp = 10.0.0.1:7300\n# mine\ntls = require\n"), "{}", text);
        save_as(ok).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        for (from, to, says) in [("root@db1", "-oX=y", "machine 1"), ("10.0.0.1\"", "10.0.0.1\\nid = 3\"", "machine 1"), ("3306", "80", "MySQL"), ("/var/lib/nadb", "/a\\nui = /", "folder"), ("7101:7201", "7101:x", "machine 2"), ("\"local\"", "\"root@db1\"", "same machine")] {
            let e = save_as(&ok.replacen(from, to, 1)).unwrap_err();
            assert!(e.contains(says), "{}: {}", to, e);
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        // Nor does it go through a link, before anybody said yes (P447).
        let link = dir.join("link.conf");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(save(link.to_str().unwrap(), &J::parse(ok).unwrap()).unwrap_err().contains("is a link"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
