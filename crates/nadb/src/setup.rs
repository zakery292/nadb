//! `nadb setup`: from machines that ssh reaches to a cluster with an account.
//!
//! The work is apart from how it is shown. What is looked at, planned and done
//! is said as events (JSON), which the terminal below prints as lines, and
//! `--json` as they are, for a page that shows the same.
//!
//! Nothing about the progress is kept here: each machine has a record of what
//! was made on it (install.rs), so the same command, from anywhere, goes on or
//! undoes. The cluster key is in no file but the nodes' own: a run that goes on
//! reads it from a machine that has it.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nadb_core::NodeKind;

use crate::cluster::Member;
use crate::install::{Check, Light};
use crate::json::{obj, J};
use crate::remote::{q, why, Host};

pub const SAVED: &str = "nadb-setup.conf";
pub const CONF: &str = "/etc/nadb/nadb.conf";
pub const KEY: &str = "/etc/nadb/cluster.key";
pub const DATA: &str = "/var/lib/nadb";
const SOON: Duration = Duration::from_secs(60);

pub struct Ask {
    pub plan: Option<String>,
    pub yes: bool,
    /// Look and show the plan, and no more.
    pub check: bool,
    pub undo: bool,
    pub json: bool,
    pub user: Option<String>,
    pub password_file: Option<String>,
    /// As a page, on this port (0: any).
    pub web: Option<u16>,
}

pub type Tell<'a> = &'a (dyn Fn(J) + Sync);

pub fn event(step: &str, node: Option<u32>, rest: J) -> J {
    let J::Obj(rest) = rest else { unreachable!("an object") };
    J::Obj([("step".to_string(), J::from(step)), ("node".to_string(), node.map(|n| n as u64).into())].into_iter().chain(rest).collect())
}

/// Something was looked at.
fn seen(tell: Tell, node: Option<u32>, c: &Check) {
    tell(event("check", node, c.json()));
}

/// Something is being done, or is done.
fn doing(tell: Tell, node: Option<u32>, state: &str, said: impl Into<String>) {
    tell(event("do", node, obj([("state", state.into()), ("said", said.into().into())])));
}

// ---------- the plan ----------

/// What the person asked for.
pub struct Wanted {
    text: String,
    settings: Vec<(String, String)>,
    pub nodes: Vec<Node>,
    /// The name of this run: by its nodes, so the same file goes on with it.
    run: String,
}

pub struct Node {
    pub m: Member,
    pub host: Host,
}

impl Wanted {
    pub fn read(text: String) -> Result<Wanted, String> {
        let settings = crate::conf::parse(&text)?;
        let get = |n: &str| settings.iter().find(|s| s.0 == n).map(|s| s.1.as_str());
        for (n, why) in [("id", "each machine gets its own"), ("key-file", "a setup makes the key"), ("insecure-lan", "a setup makes a key")] {
            if get(n).is_some() {
                return Err(format!("{} does not belong into a setup: {}", n, why));
            }
        }
        let spec = get("cluster").ok_or("it names no nodes: write node.0 = data 10.0.0.1:7100:7200 and ssh.0 = user@10.0.0.1 for each machine")?;
        let members = crate::cluster::parse(spec)?;
        let mut hosts = crate::conf::machines(&text)?;
        let mut nodes = Vec::new();
        for m in &members {
            let at = hosts.iter().position(|h| h.0 == m.id).ok_or_else(|| format!("ssh.{} is missing: how to get to the machine of node.{} (user@host, or local for this one)", m.id, m.id))?;
            nodes.push(Node { m: m.clone(), host: Host::new(&hosts.remove(at).1)? });
        }
        if let Some(h) = hosts.first() {
            return Err(format!("ssh.{} is there, and node.{} is not", h.0, h.0));
        }
        for (i, n) in nodes.iter().enumerate() {
            if nodes[..i].iter().any(|o| o.host == n.host || o.m.host == n.m.host) {
                return Err(format!("node.{} is on the same machine as another: a machine has one node (nadb try puts three on one, to look at)", n.m.id));
            }
            if nodes.len() > 1 && crate::link::is_loopback(&n.m.client_addr()) {
                return Err(format!("node.{}: the other machines cannot reach {}", n.m.id, n.m.host));
            }
        }
        let mut ids: Vec<String> = members.iter().map(|m| format!("{}={:?}@{}:{}:{}", m.id, m.kind, m.host, m.peer_port, m.client_port)).collect();
        ids.sort();
        let run = crate::server::hex(&ring::digest::digest(&ring::digest::SHA256, ids.join(",").as_bytes()).as_ref()[..6]);
        Ok(Wanted { text, settings, nodes, run })
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.settings.iter().find(|s| s.0 == name).map(|s| s.1.as_str())
    }

    /// Where commands about the whole cluster are run.
    fn first(&self) -> usize {
        self.nodes.iter().position(|n| n.m.kind == NodeKind::Data).expect("one has data")
    }
}

/// Is it a good choice? (`boots`: which machines share a kernel.)
fn advice(kinds: &[NodeKind], boots: &[String]) -> Vec<Check> {
    let data = kinds.iter().filter(|k| **k == NodeKind::Data).count();
    let mut v = Vec::new();
    let mut amber = |said: String, fix: &str| v.push(Check::new("choice", Light::Amber, said, fix));
    match (data, kinds.len()) {
        (1, 1) => amber("one node: when this machine is gone, so is the data".into(), "three machines: two for data and a witness"),
        (1, n) => amber(format!("only one of {} nodes has the data", n), "give a second one the data"),
        (2, 2) => amber("two nodes: when one is gone the other stops too, as it cannot know whether it was cut off itself".into(), "add a witness on a third machine; a small one will do"),
        (_, n) if n % 2 == 0 => amber(format!("{} nodes stand the loss of {}, no more than {} do", n, (n - 1) / 2, n - 1), "add a witness, or leave one out"),
        _ => {}
    }
    if boots.len() > 1 && !boots[0].is_empty() && boots.iter().all(|b| *b == boots[0]) {
        amber("all of them are containers on one and the same machine: when it is gone, so is the cluster".into(), "put them on machines of their own");
    }
    if v.is_empty() {
        v.push(Check::new("choice", Light::Green, format!("{} nodes, {} with the data: any one may fail", kinds.len(), data), ""));
    }
    v
}

fn clock_check(off_ms: i64) -> Check {
    let said = format!("{:.1} s {} this machine's", off_ms.abs() as f64 / 1000.0, if off_ms < 0 { "behind" } else { "ahead of" });
    match off_ms.abs() {
        0..2_000 => Check::new("clock", Light::Green, "as this machine's", ""),
        2_000..300_000 => Check::new("clock", Light::Amber, said, "let the machines set their clocks (timedatectl set-ntp true): NOW() and logins go by them"),
        _ => Check::new("clock", Light::Red, said, "set the clocks first (timedatectl set-ntp true)"),
    }
}

// ---------- the machines ----------

/// A machine that was reached, with this program on it for as long as this
/// lives.
pub struct Reached<'a> {
    node: &'a Node,
    temp: String,
    /// What to put before a command that needs root.
    sudo: &'static str,
    facts: J,
}

impl Drop for Reached<'_> {
    fn drop(&mut self) {
        // (Also after Ctrl-C: it gets a moment, unless it is pressed again.)
        let stop = crate::check::on_stop();
        let was = stop.swap(false, Ordering::Relaxed);
        let _ = self.node.host.run(&format!("rm -rf -- {}", q(&self.temp)), Vec::new(), Duration::from_secs(20));
        stop.fetch_or(was, Ordering::Relaxed);
    }
}

impl Reached<'_> {
    fn id(&self) -> u32 {
        self.node.m.id
    }
    /// This program there; `root`: with sudo.
    fn script(&self, root: bool, args: &str) -> String {
        format!("{}{}/nadb {} --json", if root { self.sudo } else { "" }, q(&self.temp), args)
    }
    fn nadb(&self, root: bool, args: &str, input: &str, wait: Duration) -> Result<J, String> {
        // (What it says of the copy of the settings is meant for the person's own.)
        let own = |t: &str| t.replace(&format!("{}/nadb.conf", self.temp), "the settings");
        let j = self.node.host.nadb(&self.script(root, args), input.as_bytes().to_vec(), wait).map_err(|e| own(&e))?;
        Ok(J::parse(&own(&j.to_string())).unwrap_or(j))
    }
    fn conf(&self) -> String {
        format!("{}/nadb.conf", q(&self.temp))
    }
}

/// The same for all machines at once.
fn each<'a, A: Sync, T: Send>(all: &'a [A], work: impl Fn(&'a A) -> T + Sync) -> Vec<T> {
    std::thread::scope(|s| {
        let work = &work;
        let t: Vec<_> = all.iter().map(|a| s.spawn(move || work(a))).collect();
        t.into_iter().map(|t| t.join().expect("a machine's thread")).collect()
    })
}

/// What a machine says of itself before anything of ours is on it.
struct Probe {
    system: String,
    arch: String,
    root: bool,
    user: String,
    addresses: Vec<String>,
}

const PROBE: &str = r#"echo; echo nadb-setup-begins; uname -s; uname -m; id -u; if [ "$(id -u)" = 0 ] || sudo -n true 2>/dev/null; then echo root; else echo no; fi; hostname -I 2>/dev/null || echo"#;

fn probe(h: &Host) -> Result<Probe, String> {
    let o = h.run(PROBE, Vec::new(), SOON)?;
    let l: Vec<&str> = o.out.lines().skip_while(|l| *l != "nadb-setup-begins").skip(1).collect();
    let [system, arch, user, root, ..] = l[..] else { return Err(why(&o)) };
    Ok(Probe { system: system.into(), arch: arch.into(), user: user.into(), root: root == "root", addresses: l.get(4).map_or(Vec::new(), |a| a.split_whitespace().map(String::from).collect()) })
}

/// This program for that processor: itself, or the file of the same release
/// beside it.
fn program(arch: &str) -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if arch == std::env::consts::ARCH {
        return Ok(me);
    }
    let name = format!("nadb-{}-linux-{}", env!("CARGO_PKG_VERSION"), arch);
    let other = me.with_file_name(&name);
    if other.is_file() { Ok(other) } else { Err(format!("its processor is {}: download {} too and put it beside {}", arch, name, me.display())) }
}

/// The programs to copy, with their checksums, each read once.
fn programs() -> impl Fn(&str) -> Result<(Vec<u8>, String), String> + Sync {
    let cache = std::sync::Mutex::new(std::collections::HashMap::<String, (Vec<u8>, String)>::new());
    move |arch: &str| {
        let mut c = cache.lock().unwrap();
        if let Some(p) = c.get(arch) {
            return Ok(p.clone());
        }
        let file = program(arch)?;
        let b = std::fs::read(&file).map_err(|e| format!("{}: {}", file.display(), e))?;
        let sum = crate::server::hex(ring::digest::digest(&ring::digest::SHA256, &b).as_ref());
        Ok(c.entry(arch.to_string()).or_insert((b, sum)).clone())
    }
}

/// Get to a machine and put this program there, in a folder that is removed
/// at the end. Err: what stands in the way.
fn reach<'a>(w: &'a Wanted, n: &'a Node, programs: &dyn Fn(&str) -> Result<(Vec<u8>, String), String>) -> Result<Reached<'a>, Check> {
    let red = |what: &str, said: String, fix: String| Check::new(what, Light::Red, said, fix);
    let p = probe(&n.host).map_err(|e| red("ssh", e, String::new()))?;
    if p.system != "Linux" {
        return Err(red("system", format!("{}: nodes run on Linux", p.system), String::new()));
    }
    if !p.root {
        return Err(red("sudo", "sudo asks for a password there, and nadb takes none".into(), format!("log in as root, or as somebody whose sudo asks for none; or do it by hand, on each machine with the same two files:\n                      nadb key new cluster.key        (once)\n                      sudo ./nadb install --new-cluster --id {} --config PLAN --key-file cluster.key        (PLAN: your {})", n.m.id, SAVED)));
    }
    let (bytes, sum) = programs(&p.arch).map_err(|e| red("program", e, String::new()))?;
    let go = |script: &str, input: Vec<u8>| n.host.run(script, input, Duration::from_secs(900));
    let copy = r#"umask 077; echo; d=$(mktemp -d "$HOME/.nadb-setup.XXXXXX") && echo "temp $d" && cat > "$d/nadb" && chmod 700 "$d/nadb" && echo "sum $(sha256sum < "$d/nadb")""#;
    let o = go(copy, bytes).map_err(|e| red("program", e, String::new()))?;
    let line = |name: &str| o.out.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("").to_string();
    let temp = line("temp ");
    if !(temp.starts_with('/') && temp.contains("/.nadb-setup.")) {
        return Err(red("program", format!("it cannot be copied there: {}", why(&o)), String::new()));
    }
    let r = Reached { node: n, temp, sudo: if p.user == "0" { "" } else { "sudo -n " }, facts: J::Null };
    if line("sum ").split(' ').next() != Some(&sum) {
        return Err(red("program", format!("it did not arrive whole: {}", why(&o)), "is there room in the home folder?".into()));
    }
    let o = go(&format!("cat > {} && {}/nadb version", r.conf(), q(&r.temp)), w.text.clone().into_bytes()).map_err(|e| red("program", e, String::new()))?;
    if o.code != 0 {
        let old = o.err.contains("GLIBC_");
        return Err(red("program", format!("it does not run there: {}", why(&o)), if old { "the system is too old: it takes glibc 2.35 or newer (Ubuntu 22.04, Debian 12)".into() } else { String::new() }));
    }
    Ok(r)
}

pub struct Look<'a> {
    found: Vec<Reached<'a>>,
    worst: Light,
}

/// What a look leads to.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stand {
    /// Something is in the way.
    Red,
    /// It is set up already.
    Already,
    /// The plan is told, and waits for a yes.
    Planned,
}

/// Look at everything. It changes nothing but the folder that goes again.
pub fn look<'a>(w: &'a Wanted, tell: Tell) -> Look<'a> {
    let programs = programs();
    let worst = std::sync::Mutex::new(Light::Green);
    let show = |node: Option<u32>, c: &Check| {
        let mut w = worst.lock().unwrap();
        if c.light > *w {
            *w = c.light;
        }
        drop(w);
        seen(tell, node, c);
    };
    let found: Vec<Option<Reached>> = each(&w.nodes, |n| {
        let id = Some(n.m.id);
        doing(tell, id, "doing", format!("looking at {}", n.host.0));
        let mut r = reach(w, n, &programs).map_err(|c| show(id, &c)).ok()?;
        let asked = Instant::now();
        let j = r.nadb(true, &format!("install --check --id {} --config {} --run {}", n.m.id, r.conf(), w.run), "", SOON);
        r.facts = match j {
            Ok(j) => j,
            Err(e) => {
                show(id, &Check::new("look", Light::Red, e, ""));
                return Some(r);
            }
        };
        r.facts.list("checks").iter().for_each(|c| show(id, &Check::read(c)));
        // Its clock when it answered: between then and now.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let late = asked.elapsed().as_millis() as i64;
        let ahead = r.facts.num("now").unwrap_or(0.0) as i64 - now;
        // (`ahead` is too small by up to `late`: only what is surely off counts.)
        show(id, &clock_check(if ahead >= 0 { ahead } else { (ahead + late).min(0) }));
        Some(r)
    });
    let found: Vec<Reached> = found.into_iter().flatten().collect();
    let fact = |n: &str| found.iter().map(|r| r.facts.text(n).to_string()).collect::<Vec<_>>();
    let (machines, boots, names) = (fact("machine"), fact("boot"), fact("name"));
    for i in 1..found.len() {
        if let Some(j) = (0..i).find(|j| !boots[i].is_empty() && machines[i] == machines[*j] && boots[i] == boots[*j] && names[i] == names[*j]) {
            show(Some(found[i].id()), &Check::new("machine", Light::Red, format!("this is the same machine as node {}", found[j].id()), "a machine has one node"));
        }
    }
    let kinds: Vec<NodeKind> = w.nodes.iter().map(|n| n.m.kind).collect();
    advice(&kinds, &boots).iter().for_each(|c| show(None, c));
    if w.get("mysql").is_none() {
        show(None, &Check::new("mysql", Light::Amber, "there is no mysql = ... in the settings: programs cannot connect, and no account is made", "add mysql = 0.0.0.0:3306"));
    }
    if found.len() == w.nodes.len() && *worst.lock().unwrap() < Light::Red && found.len() > 1 {
        paths(w, &found, &show);
    }
    let worst = *worst.lock().unwrap();
    Look { found, worst }
}

/// Can the nodes reach each other? Each opens its ports for a moment, and all
/// others try them.
fn paths(w: &Wanted, found: &[Reached], show: &(impl Fn(Option<u32>, &Check) + Sync)) {
    let args = |r: &Reached, how: &str| format!("reach {} --id {} --config {} --run {}", how, r.id(), r.conf(), w.run);
    let open: Vec<_> = each(found, |r| {
        let runs = r.facts.text("run") != "none";
        match r.node.host.keep(&r.script(false, &args(r, "--listen")), SOON) {
            Ok((t, j)) if j.yes("ok") && (runs || j.list("busy").is_empty()) => Some(t),
            Ok((_, j)) => {
                let said = if let Some(J::Str(s)) = j.list("busy").first() { s.clone() } else { j.text("error").to_string() };
                show(Some(r.id()), &Check::new("ports", Light::Red, format!("cannot be opened: {}", said), ""));
                None
            }
            Err(e) => {
                show(Some(r.id()), &Check::new("ports", Light::Red, format!("cannot be opened: {}", e), ""));
                None
            }
        }
    });
    if open.iter().any(|o| o.is_none()) {
        return;
    }
    each(found, |r| {
        let c = match r.nadb(false, &args(r, ""), "", SOON) {
            Err(e) => Check::new("network", Light::Red, e, ""),
            Ok(j) => {
                // (A node that this setup has started answers in its own way.)
                let runs = |p: &J| found.iter().any(|f| Some(f.id() as f64) == p.num("node") && f.facts.text("run") != "none");
                let bad: Vec<String> = j.list("ports").iter().filter(|p| !p.yes("ours") && !(p.yes("open") && runs(p))).map(|p| format!("node {} port {}: {}", p.num("node").unwrap_or(-1.0), p.num("port").unwrap_or(0.0), p.text("said"))).collect();
                match bad.len() {
                    0 => Check::new("network", Light::Green, "reaches the ports of all others", ""),
                    _ => Check::new("network", Light::Red, format!("cannot reach {}", bad.join("; ")), "open both ports of each node between the machines"),
                }
            }
        };
        show(Some(r.id()), &c);
    });
}

// ---------- doing it ----------

pub fn stopped() -> bool {
    crate::check::on_stop().load(Ordering::Relaxed)
}

/// From the look to the plan, as each machine works it out for itself. `may`:
/// if only the marks of the machines are missing, they are made.
pub fn planned(w: &Wanted, l: &Look, may: bool, tell: Tell) -> Result<Stand, String> {
    if l.worst == Light::Red || l.found.len() < w.nodes.len() {
        return Ok(Stand::Red);
    }
    match far(&l.found.iter().map(|r| r.facts.text("run")).collect::<Vec<_>>())? {
        Far::Open => {}
        Far::Finished => return Ok(Stand::Already),
        Far::Marks => {
            if may {
                mark(w, &l.found, tell).map_err(|e| format!("{}. Once it runs, the same setup goes on from here", e))?;
            }
            return Ok(Stand::Already);
        }
    }
    for (r, j) in l.found.iter().zip(each(&l.found, |r| r.nadb(true, &format!("install --dry-run --key-stdin --id {} --config {} --run {}", r.id(), r.conf(), w.run), "", SOON))) {
        let j = j.map_err(|e| format!("node {}: {}", r.id(), e))?;
        let mut p = format!("{} and {} between the nodes", r.node.m.peer_port, r.node.m.client_port);
        for (n, what) in [("mysql", "MySQL"), ("http", "console")] {
            if let Some(at) = w.get(n) {
                p += &format!(", {} {}", at, what);
            }
        }
        tell(event("plan", Some(r.id()), obj([("kind", j.text("kind").into()), ("machine", r.node.host.0.as_str().into()), ("steps", j.get("steps").clone()), ("ports", p.into())])));
    }
    Ok(Stand::Planned)
}

/// A password for the first account.
pub fn made_up() -> Result<String, String> {
    crate::link::random::<12>().map(|b| crate::server::hex(&b)).map_err(|e| e.to_string())
}

/// The last word: where the cluster is. (No password: this may end up in a log.)
pub fn end(w: &Wanted, secs: f64, user: &str) -> J {
    let first = &w.nodes[w.first()].m;
    let port = |n: &str| w.get(n).and_then(|a| a.rsplit(':').next());
    let scheme = if w.get("tls") == Some("require") { "https" } else { "http" };
    let console = port("http").map(|p| format!("{}://{}:{}/", scheme, first.host, p));
    let mysql = port("mysql").map(|p| format!("mysql -h {} -P {} -u {} -p", first.host, p, user));
    let user = mysql.is_some().then_some(user);
    event("end", None, obj([("ok", true.into()), ("seconds", J::Num(secs)), ("console", console.into()), ("mysql", mysql.into()), ("user", user.into())]))
}

/// The same for a terminal. `password`: one that was made up.
pub fn summary(end: &J, password: Option<&str>) -> String {
    let mut o = format!("The cluster runs, after {:.0} s.\n\n", end.num("seconds").unwrap_or(0.0));
    let password = password.map(|p| format!("{}   (shown this once)", p));
    for (n, v) in [("Console", end.text("console")), ("MySQL", end.text("mysql")), ("Password", password.as_deref().unwrap_or("")), ("Status", &format!("sudo nadb status --config {}   on any of its machines", CONF))] {
        if !v.is_empty() {
            o += &format!("  {:<9} {}\n", n, v);
        }
    }
    o + &format!("\nAny of the machines will do for programs. The cluster key is on them, in {}: keep a copy somewhere safe.\nNext: can a MySQL database move here?  nadb check dump.sql   And a backup:  nadb backup --to DIR", KEY)
}

/// Everything after the yes. `password`: for the account, if one is made.
pub fn carry_out(w: &Wanted, l: &Look, account: Option<(&str, &str)>, tell: Tell) -> Result<(), String> {
    let found = &l.found[..];
    // A run that goes on has its key on a machine already.
    let key = match found.iter().find(|r| r.facts.yes("key")) {
        Some(r) => {
            let o = r.node.host.run(&format!("{}cat {}", r.sudo, KEY), Vec::new(), SOON)?;
            crate::link::key_from(o.out.as_bytes()).map_err(|e| format!("the key on node {}: {}", r.id(), e))?
        }
        None => crate::link::fresh_key().map_err(|e| e.to_string())?,
    };
    let done = each(found, |r| {
        let id = Some(r.id());
        doing(tell, id, "doing", "installing");
        let j = r.nadb(true, &format!("install --id {} --config {} --key-stdin --run {}", r.id(), r.conf(), w.run), &key, Duration::from_secs(120));
        match &j {
            Ok(_) => doing(tell, id, "done", "installed, and the service runs"),
            Err(e) => doing(tell, id, "failed", e.as_str()),
        }
        j.map(drop).map_err(|e| format!("node {} ({}): {}", r.id(), r.node.host.0, e))
    });
    let bad: Vec<String> = done.into_iter().filter_map(|d| d.err()).collect();
    if !bad.is_empty() {
        return Err(bad.join("\n"));
    }
    if stopped() {
        return Err("stopped".into());
    }
    doing(tell, None, "doing", "waiting until all nodes answer and one leads");
    let first = &found[w.first()];
    let j = first.nadb(true, &format!("wait --config {} --secs 60 --write", CONF), "", Duration::from_secs(90))?;
    doing(tell, None, "done", format!("node {} leads; a first write was read back from every node with data", j.num("leader").unwrap_or(-1.0)));
    if let Some((user, password)) = account {
        let j = first.nadb(true, &format!("account new --user {} --password-stdin --config {}", q(user), CONF), password, SOON)?;
        doing(tell, None, "done", if j.yes("made") { format!("the account {} is made", user) } else { format!("the account {} was there already", user) });
    }
    for r in each(found, |r| r.nadb(true, &format!("install --finish --run {}", w.run), "", Duration::from_secs(120))) {
        r?;
    }
    Ok(())
}

/// How far this setup is, by the records of its machines.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Far {
    /// There is something to install.
    Open,
    /// The first machine is marked as finished once the cluster runs and has its
    /// account; it broke off before the last one was.
    Marks,
    Finished,
}

fn far(runs: &[&str]) -> Result<Far, String> {
    match runs.iter().filter(|r| **r == "finished").count() {
        0 => Ok(Far::Open),
        n if n == runs.len() => Ok(Far::Finished),
        _ if runs.iter().all(|r| matches!(*r, "finished" | "started")) => Ok(Far::Marks),
        _ => Err("part of this cluster is set up and in use, and a machine of it is empty. Adding or replacing a node is not built yet. Nothing was changed".into()),
    }
}

/// Only the marks are missing: nothing is installed or started again.
fn mark(w: &Wanted, found: &[Reached], tell: Tell) -> Result<(), String> {
    doing(tell, None, "doing", "this setup broke off at its last step: looking whether the cluster runs");
    let j = found[w.first()].nadb(true, &format!("wait --config {} --secs 30 --write", CONF), "", SOON).map_err(|e| format!("part of this setup is finished, and its cluster does not run as it should: {}. Nothing was changed", e))?;
    let left: Vec<&Reached> = found.iter().filter(|r| r.facts.text("run") != "finished").collect();
    for (r, j) in left.iter().zip(each(&left, |r| r.nadb(true, &format!("install --finish --run {}", w.run), "", Duration::from_secs(120)))) {
        j.map_err(|e| format!("node {}: {}", r.id(), e))?;
    }
    doing(tell, None, "done", format!("node {} leads; the setup is finished on all machines", j.num("leader").unwrap_or(-1.0)));
    Ok(())
}

fn undo(w: &Wanted, found: &[Reached], tell: Tell) -> Result<(), String> {
    // All or none: one that is finished means a cluster that may be in use.
    for (r, j) in found.iter().zip(each(found, |r| r.nadb(true, &format!("uninstall --undo {} --dry-run", w.run), "", SOON))) {
        j.map_err(|e| format!("node {}: {}", r.id(), e))?;
    }
    let done = each(found, |r| {
        let j = r.nadb(true, &format!("uninstall --undo {} --yes", w.run), "", Duration::from_secs(120));
        match &j {
            Ok(j) if j.list("steps").is_empty() => doing(tell, Some(r.id()), "done", "nothing of this setup was there"),
            // (What a broken line of the record leaves open is for the person.)
            Ok(j) if !j.list("left").is_empty() => doing(tell, Some(r.id()), "done", j.list("left").iter().filter_map(|l| if let J::Str(l) = l { Some(l.as_str()) } else { None }).collect::<Vec<_>>().join(". ")),
            Ok(_) => doing(tell, Some(r.id()), "done", "as it was before"),
            Err(e) => doing(tell, Some(r.id()), "failed", e.as_str()),
        }
        j.is_ok()
    });
    if done.iter().all(|d| *d) { Ok(()) } else { Err("not everything is undone (see above); the same command tries again".into()) }
}

// ---------- the terminal ----------

/// An event as a line; None: not for people.
fn line(j: &J) -> Option<String> {
    let who = j.num("node").map_or("all    ".into(), |n| format!("node {} ", n));
    match j.text("step") {
        "check" => Some(format!("{} {}", who, Check::read(j).line())),
        "do" => Some(format!("{} {:<6} {}", who, match j.text("state") { "doing" => "...", "done" => "ok", s => s }, j.text("said"))),
        "plan" => {
            let mut o = format!("\nnode {}, {} on {}\n", j.num("node").unwrap_or(-1.0), j.text("kind"), j.text("machine"));
            for s in j.list("steps") {
                let at = s.text("at");
                o += &match s.text("do") {
                    "command" => format!("  command  {}\n", s.text("command")),
                    what => format!("  {:<8} {}  ({}, {}{}{})\n", what, at, s.text("mode"), s.text("owner"), match s.text("kind") { "key" => ", the cluster key", "program" => ", this program", _ => "" }, if s.yes("there") { ", there already" } else { "" }),
                };
            }
            o += &format!("  ports    {}", j.text("ports"));
            Some(o)
        }
        _ => None,
    }
}

fn ask(question: &str, usual: &str) -> Result<String, String> {
    print!("{}{}: ", question, if usual.is_empty() { String::new() } else { format!(" [{}]", usual) });
    let _ = std::io::stdout().flush();
    let mut l = String::new();
    if std::io::stdin().lock().read_line(&mut l).map_err(|e| e.to_string())? == 0 || stopped() {
        return Err("stopped; nothing was changed".into());
    }
    let l = l.trim();
    Ok(if l.is_empty() { usual.into() } else { l.into() })
}

/// Until the answer is good.
fn ask_for<T>(question: &str, usual: &str, good: impl Fn(&str) -> Result<T, String>) -> Result<T, String> {
    loop {
        match good(&ask(question, usual)?) {
            Ok(v) => return Ok(v),
            Err(e) => println!("  {}", e),
        }
    }
}

fn ask_password(user: &str) -> Result<String, String> {
    let echo = |on: &str| drop(std::process::Command::new("stty").arg(on).status());
    echo("-echo");
    let said = ask(&format!("Password for the account {} (it is not shown; empty: one is made up)", user), "");
    echo("echo");
    println!();
    said
}

/// A machine as the person named it: is it there, and what are its addresses?
pub fn machine(to: &str) -> Result<(Host, Vec<String>), String> {
    let h = Host::new(to)?;
    let p = probe(&h)?;
    let own = addresses(&h, &p);
    Ok((h, own))
}

pub fn good_address(a: &str) -> Result<String, String> {
    if a.is_empty() || a.contains([',', '=', '@', '#', '"']) || a.contains(|c: char| c.is_whitespace() || c.is_control()) { Err("an address or a name".into()) } else { Ok(a.into()) }
}

pub fn good_kind(k: &str) -> Result<String, String> {
    if matches!(k, "data" | "witness") { Ok(k.into()) } else { Err("data or witness".into()) }
}

pub fn good_port(p: &str) -> Result<String, String> {
    p.parse::<u16>().ok().filter(|p| *p >= 1024).map(|p| p.to_string()).ok_or("a port from 1024 on".into())
}

/// What was answered for one machine; `ports` between the nodes.
pub struct Answer {
    pub to: Host,
    pub address: String,
    pub kind: String,
    pub ports: String,
}

/// The first line of a file with answers.
pub const MADE: &str = "# Written by nadb setup.";

/// What is in the file for the answers, and whether setup made it. A link or
/// another user's is refused: nobody said that it is meant.
pub fn saved(file: &str) -> Result<Option<(String, bool)>, String> {
    let err = |e: std::io::Error| format!("{}: {}", file, e);
    match crate::trial::own(Path::new(file)).map_err(err)? {
        None => Ok(None),
        Some(Err(why)) => Err(format!("{} {}: nadb setup keeps its answers in a file of its own there. Nothing was changed. Move it away, or if it is your plan, name the file: --plan FILE", file, why)),
        Some(Ok(())) => std::fs::read_to_string(file).map(|t| Some((t.clone(), t.starts_with(MADE)))).map_err(err),
    }
}

/// The answers into their file, if they make a plan. `had`: what was in it
/// when they were given. Only what setup made is replaced.
pub fn keep(file: &str, had: Option<&str>, text: &str) -> Result<(), String> {
    crate::install::good_settings(&Wanted::read(text.into())?.settings, file, false)?;
    let there = saved(file)?;
    if there.as_ref().map(|t| t.0.as_str()) != had {
        return Err(format!("{} was changed in the meantime, and is left as it is. Start again to go on with it", file));
    }
    match there {
        Some((t, _)) if t == text => Ok(()),
        Some((_, false)) => Err(format!("{} was not written by nadb setup, and is left as it is. Move it away, or go on with what is in it", file)),
        _ => crate::trial::write(Path::new(file), text),
    }
}

/// The answers as a settings file, as one could write it.
pub fn written(nodes: &[Answer], mysql: &str, http: &str, dir: &str) -> String {
    let nodes: String = nodes.iter().enumerate().map(|(n, a)| format!("node.{} = {} {}:{}\nssh.{} = {}\n", n, a.kind, a.address, a.ports, n, a.to.0)).collect();
    format!("{} The same again: nadb setup --plan {}\n{}mysql = {}\nhttp = {}\n{}", MADE, SAVED, nodes, mysql, http, if dir == DATA { String::new() } else { format!("dir = {}\n", dir) })
}

pub const PORTS: &str = "7100:7200";

/// The addresses of a machine, the likeliest first: the one ssh goes to, if it
/// is its own.
fn addresses(h: &Host, p: &Probe) -> Vec<String> {
    let v4: Vec<String> = p.addresses.iter().filter(|a| a.parse::<std::net::Ipv4Addr>().is_ok()).cloned().collect();
    let goes = std::process::Command::new("ssh").args(["-G", "--", &h.0]).output().ok().filter(|_| !h.is_local());
    let name = goes.and_then(|o| String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("hostname ").map(String::from)));
    let to = name.and_then(|n| std::net::ToSocketAddrs::to_socket_addrs(&(n.as_str(), 22)).ok()).into_iter().flatten().map(|a| a.ip().to_string()).find(|a| v4.contains(a));
    to.iter().cloned().chain(v4.iter().filter(|a| Some(*a) != to.as_ref()).cloned()).collect()
}

/// The questions. The answers become a settings file, as one could write it.
fn guide() -> Result<String, String> {
    println!("This makes a cluster of nadb on machines that you reach with ssh.\nA cluster is three machines: two for the data and a witness (a small one that only votes), or three for the data.\nEach one is looked at first, and nothing is changed before you have seen the plan and said yes.\n");
    let mut nodes = Vec::new();
    loop {
        let n = nodes.len();
        let to = ask(&format!("Machine {}, as ssh takes it (user@10.0.0.{}, or local for this one{})", n + 1, n + 1, if n > 0 { "; empty: that is all" } else { "" }), "")?;
        if to.is_empty() && n > 0 {
            break;
        }
        let (to, own) = match machine(&to) {
            Ok(x) => x,
            Err(e) => {
                println!("  {}", e);
                continue;
            }
        };
        if own.len() > 1 {
            println!("  Its addresses: {}", own.join(", "));
        }
        let address = ask_for("  Its address for the other nodes", own.first().map_or("", |a| a), good_address)?;
        let kind = ask_for("  data or witness", "data", good_kind)?;
        nodes.push(Answer { to, address, kind, ports: PORTS.into() });
    }
    let mysql = ask_for("Port for MySQL clients", "3306", good_port)?;
    let http = ask_for("Port of the web console", "7300", good_port)?;
    let dir = ask_for("Folder for the data", DATA, |d| crate::install::good_dir(d).map(|_| d.to_string()))?;
    Ok(written(&nodes, &format!("0.0.0.0:{}", mysql), &format!("0.0.0.0:{}", http), &dir))
}

pub fn run(a: Ask) -> Result<(), String> {
    if let Some(port) = a.web {
        if a.yes || a.check || a.undo || a.json || a.password_file.is_some() {
            return Err("--web takes --plan and --user: the rest is asked on the page".into());
        }
        if let Some(u) = &a.user {
            crate::reach::good_user(u)?;
        }
        return crate::setup_page::serve(port, a.plan, a.user);
    }
    let person = std::io::stdin().is_terminal() && !a.yes && !a.json;
    if !person && !a.yes && !a.check {
        return Err("there is nobody to ask: give --plan FILE and --yes (or --check, to look only)".into());
    }
    if let Some(u) = &a.user {
        crate::reach::good_user(u)?;
    }
    crate::check::on_stop();
    let had = if a.plan.is_none() { saved(SAVED)? } else { None };
    let file = match &a.plan {
        Some(f) => f.clone(),
        None if had.is_some() => {
            if person && !a.undo && ask(&format!("There is a {} in this folder. Go on with it? (yes, or no and move it away)", SAVED), "yes")? != "yes" {
                return Err("nothing was changed".into());
            }
            SAVED.into()
        }
        None if person && !a.undo => {
            let text = guide()?;
            keep(SAVED, None, &text)?;
            println!("\nYour answers are in {}.", SAVED);
            SAVED.into()
        }
        None => return Err("which machines? Give --plan FILE (docs/13-setup.md)".into()),
    };
    let text = std::fs::read_to_string(&file).map_err(|e| format!("--plan {}: {}", file, e))?;
    let w = Wanted::read(text).map_err(|e| format!("{}: {}", file, e))?;
    let since = Instant::now();
    let out = std::sync::Mutex::new(());
    let tell = |j: J| {
        let _one = out.lock();
        if a.json {
            println!("{}", j);
        } else if let Some(l) = line(&j) {
            println!("{}", l);
        }
    };

    if !a.json {
        println!("\nLooking at the machines. (For that nadb is copied into a folder there, which is removed at the end.)\n");
    }
    if a.undo {
        return undo_all(&w, &|| Ok(a.yes || ask("This takes away what this setup made on these machines, and nothing else. Do it? (yes or no)", "")? == "yes"), &tell);
    }
    let l = look(&w, &tell);
    if stopped() {
        return Err("stopped; nothing was changed".into());
    }
    let again = format!("nadb setup --plan {}", crate::trial::quoted(&file));
    match planned(&w, &l, !a.check, &tell)? {
        Stand::Red => return Err(format!("what is red stands in the way. Nothing was changed. Put it right and run it again: {}", again)),
        Stand::Already => {
            tell(event("end", None, obj([("ok", true.into()), ("already", true.into())])));
            if !a.json {
                println!("\nThis cluster is set up already. Its state, on any of its machines: sudo nadb status --config {}", CONF);
            }
            return Ok(());
        }
        Stand::Planned => {}
    }
    if a.check {
        tell(event("end", None, obj([("ok", true.into()), ("light", l.worst.word().into())])));
        if !a.json {
            println!("\nNothing was changed. To do it: {}", again);
        }
        return Ok(());
    }
    if a.json && w.get("mysql").is_some() && a.password_file.is_none() {
        return Err("--json needs --password-file FILE for the account it makes: a password in the output would end up in logs. Nothing was changed".into());
    }
    let user = a.user.as_deref().unwrap_or("root");
    let mut shown = None;
    let mut fresh = || made_up().inspect(|p| shown = Some(p.clone()));
    if person {
        println!("\nThen the nodes are started, and the account {} is made. No firewall is changed.", user);
        if l.worst == Light::Amber {
            println!("Something above is amber: it works, and could be better.");
        }
        if ask("Do it? (yes or no)", "")? != "yes" {
            println!("Nothing was changed. Your answers are in {}.", file);
            return Ok(());
        }
    }
    let password = match (w.get("mysql").is_some(), &a.password_file) {
        (false, _) => String::new(),
        (true, Some(f)) => std::fs::read_to_string(f).map_err(|e| format!("--password-file {}: {}", f, e))?.lines().next().unwrap_or("").to_string(),
        (true, None) if person => match ask_password(user)? {
            p if p.is_empty() => fresh()?,
            p => p,
        },
        (true, None) => fresh()?,
    };
    let account = w.get("mysql").map(|_| (user, password.as_str()));
    if let Err(e) = carry_out(&w, &l, account, &tell) {
        if person && !stopped() {
            println!("\n{}\n", e);
            if ask("Type undo to take away what was made, or press Enter to keep it (the same command goes on from there)", "keep").is_ok_and(|a| a == "undo") {
                undo(&w, &l.found, &tell)?;
                return Err("undone; the machines are as they were".into());
            }
        }
        return Err(format!("{}\nWhat is done stays. To go on: {}   To undo: {} --undo", e, again, again));
    }
    let secs = since.elapsed().as_secs_f64();
    drop(l);
    let e = end(&w, secs, user);
    if !a.json {
        println!("\n{}", summary(&e, shown.as_deref()));
    }
    tell(e);
    Ok(())
}

/// `sure`: asked once it is known that all machines can be reached.
pub fn undo_all(w: &Wanted, sure: &dyn Fn() -> Result<bool, String>, tell: Tell) -> Result<(), String> {
    let programs = programs();
    let found: Vec<Reached> = each(&w.nodes, |n| reach(w, n, &programs).map_err(|c| seen(tell, Some(n.m.id), &c)).ok()).into_iter().flatten().collect();
    // One that does not answer may be set up already, and in use: the others
    // are its cluster (P410).
    if found.len() < w.nodes.len() {
        let gone: Vec<String> = w.nodes.iter().filter(|n| found.iter().all(|r| r.id() != n.m.id)).map(|n| format!("node {} ({})", n.m.id, n.host.0)).collect();
        return Err(format!("not reached: {}. It may be in use already, so nothing was changed on any machine. If it is gone for good, undo each of the others by itself, on that machine: sudo nadb uninstall --undo {}", gone.join(", "), w.run));
    }
    if !sure()? {
        return Err("nothing was changed".into());
    }
    undo(w, &found, tell)?;
    tell(event("end", None, obj([("ok", true.into())])));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE: &str = "node.0 = data 10.0.0.1:7100:7200\nssh.0 = root@10.0.0.1\nnode.1 = data 10.0.0.2:7100:7200\nssh.1 = db2\nnode.2 = witness 10.0.0.3:7100:7200\nssh.2 = local\nmysql = 0.0.0.0:3306\n";

    #[test]
    fn reads_a_plan() {
        let w = Wanted::read(THREE.into()).unwrap();
        assert_eq!((w.nodes.len(), w.nodes[1].host.0.as_str(), w.first()), (3, "db2", 0));
        // The run is that of these nodes, whatever else is changed.
        let run = |t: String| Wanted::read(t).unwrap().run;
        assert_eq!(run(THREE.replace("3306", "3307").replace("db2", "db2.example.com")), w.run);
        assert_ne!(run(THREE.replace("10.0.0.2", "10.0.0.4")), w.run);
        for (from, to, says) in [("ssh.1 = db2\n", "", "ssh.1 is missing"), ("db2", "-oX=y", "no machine"), ("db2", "local", "same machine"), ("10.0.0.2", "127.0.0.1", "cannot reach"), ("mysql", "id = 1\nmysql", "id does not"), ("mysql", "key-file = k\nmysql", "makes the key"), ("mysql", "ssh.7 = x\nmysql", "node.7 is not"), ("mysql", "mysqll", "line 7")] {
            let e = Wanted::read(THREE.replace(from, to)).err().unwrap();
            assert!(e.contains(says), "{}: {}", to, e);
        }
    }

    /// Reviewer's finding P447: the answers went through a link into another file.
    #[test]
    fn the_answers_go_into_a_file_of_their_own() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = std::env::temp_dir().join(format!("nadb-setup-keep-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (at, other) = (d.join(SAVED), d.join("other"));
        let file = at.to_str().unwrap();
        let read = |f: &Path| std::fs::read_to_string(f).unwrap();
        let made = |port: &str| format!("{} x\n{}", MADE, THREE.replace("3306", port));
        std::fs::write(&other, "tls = require\n").unwrap();
        // A link, one that leads nowhere, a second name.
        for how in 0..3 {
            match how {
                0 => symlink(&other, &at).unwrap(),
                1 => symlink(d.join("nowhere"), &at).unwrap(),
                _ => std::fs::hard_link(&other, &at).unwrap(),
            }
            for e in [saved(file).unwrap_err(), keep(file, None, &made("3306")).unwrap_err(), keep(file, Some("tls = require\n"), &made("3306")).unwrap_err()] {
                assert!(e.contains(if how < 2 { "is a link" } else { "second name" }) && e.contains("--plan"), "{}", e);
            }
            assert_eq!(read(&other), "tls = require\n");
            assert!(!d.join("nowhere").exists());
            std::fs::remove_file(&at).unwrap();
        }
        // What makes no plan is not written.
        for (from, to, says) in [("ssh.1 = db2\n", "", "ssh.1"), ("mysql", "cache-mb = 1\nmysql", "cache-mb"), ("mysql", "tls = maybe\nmysql", "tls takes"), ("mysql", "dir = /etc/x\nmysql", "/etc/x"), ("0.0.0.0:3306", "3306", "ADDRESS:PORT")] {
            let e = keep(file, None, &THREE.replace(from, to)).unwrap_err();
            assert!(e.contains(says) && !at.exists(), "{}: {}", to, e);
        }
        // Its own: written, for the owner only, and replaced.
        keep(file, None, &made("3306")).unwrap();
        assert_eq!(std::fs::metadata(&at).unwrap().permissions().mode() & 0o7777, 0o600);
        assert!(keep(file, None, &made("3307")).unwrap_err().contains("in the meantime"));
        keep(file, Some(&made("3306")), &made("3307")).unwrap();
        assert_eq!(saved(file).unwrap(), Some((made("3307"), true)));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        // The person's own stays, and may be gone on with.
        std::fs::write(&at, THREE).unwrap();
        assert!(keep(file, Some(THREE), &made("3307")).unwrap_err().contains("not written by nadb setup"));
        keep(file, Some(THREE), THREE).unwrap();
        assert_eq!(saved(file).unwrap(), Some((THREE.into(), false)));
        // Another user's. (Not to be had if this runs as root.)
        if std::fs::metadata("/etc/hostname").is_ok() && crate::trial::own(Path::new("/etc")).unwrap().is_some_and(|o| o.is_err()) {
            assert!(saved("/etc/hostname").unwrap_err().contains("another user"));
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn advises() {
        use NodeKind::{Data as D, Witness as W};
        let say = |k: &[NodeKind], b: &[&str]| advice(k, &b.iter().map(|b| b.to_string()).collect::<Vec<_>>()).iter().map(|c| format!("{} {}", c.light.word(), c.said)).collect::<Vec<_>>().join("|");
        assert!(say(&[D, D, W], &["a", "b", "c"]).starts_with("green"));
        assert!(say(&[D, D], &["a", "b"]).starts_with("amber two nodes"));
        assert!(say(&[D], &["a"]).starts_with("amber one node"));
        assert!(say(&[D, W, W], &["a", "b", "c"]).contains("only one of 3"));
        assert!(say(&[D, D, D, D], &["a", "b", "c", "d"]).contains("4 nodes stand the loss of 1"));
        assert!(say(&[D, D, D], &["a", "a", "a"]).contains("one and the same machine"));
        assert_eq!([0, -1500, 5000, -400_000].map(|ms| clock_check(ms).light), [Light::Green, Light::Green, Light::Amber, Light::Red]);
    }

    #[test]
    fn how_far_it_is() {
        const F: &str = "finished";
        const S: &str = "started";
        for (runs, want) in [
            ([S, S, S], Far::Open),
            ([S, "none", "none"], Far::Open),
            ([F, S, S], Far::Marks),
            ([S, F, S], Far::Marks),
            ([S, S, F], Far::Marks),
            ([F, F, S], Far::Marks),
            ([F, S, F], Far::Marks),
            ([S, F, F], Far::Marks),
            ([F, F, F], Far::Finished),
        ] {
            assert_eq!(far(&runs), Ok(want), "{:?}", runs);
        }
        // (An empty machine, or one that says nothing.)
        for runs in [[F, "none", S], [F, F, "none"], [F, F, ""]] {
            assert!(far(&runs).unwrap_err().contains("not built yet"), "{:?}", runs);
        }
    }

    #[test]
    fn events_are_lines() {
        let c = event("check", Some(1), Check::new("disk", Light::Amber, "little", "more").json());
        let l = line(&J::parse(&c.to_string()).unwrap()).unwrap();
        assert!(l.starts_with("node 1") && l.contains("amber") && l.contains("-> more"), "{}", l);
        assert!(line(&event("end", None, obj([]))).is_none());
    }
}
