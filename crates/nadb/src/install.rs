//! `nadb install` and `nadb uninstall`: this program as a systemd service of
//! this machine. What is to be done is worked out first, as a list of steps;
//! --dry-run prints that list, and without it the same list is carried out.
//! So it can be repeated: a step whose result is there already says so.

use std::fmt::Write as _;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::cluster::Member;

const UNIT: &str = include_str!("../../../packaging/nadb.service");
const UNIT_AT: &str = "/etc/systemd/system/nadb.service";
const OURS: &str = "# Written by nadb install, which writes it anew: put changes into nadb.service.d/ (systemctl edit nadb).\n";
const ETC: &str = "/etc/nadb";
const CONF: &str = "/etc/nadb/nadb.conf";
const KEY: &str = "/etc/nadb/cluster.key";
const DATA: &str = "/var/lib/nadb";
const PROGRAM: &str = "/usr/local/bin/nadb";
/// Where a package puts it: then it is not copied.
const PACKAGED: &str = "/usr/bin/nadb";
const NOLOGIN: &str = "/usr/sbin/nologin";
/// What the settings file of one node has and the others' have not.
const HEAD: &str = "# Of this node, set by nadb install:";
const REST: &str = "# The same on every node:";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Owner {
    Root,
    /// Root's, and the service may read it.
    Group,
    Nadb,
}

enum What {
    Text(String),
    /// Never shown.
    Key(String),
    /// A copy of this program.
    Program(PathBuf),
}

enum Step {
    Folder { at: String, mode: u32, owner: Owner },
    File { at: String, mode: u32, owner: Owner, what: What, there: bool },
    Run(Vec<String>),
    Remove(String),
    /// A folder with all in it.
    RemoveAll(String),
    /// If it is empty by then.
    RemoveFolder(String),
}

fn run_step(c: &str) -> Step {
    Step::Run(c.split(' ').map(String::from).collect())
}

/// The machine. In tests a folder in its place: then no command is run and
/// nobody else is made the owner of a file.
struct Machine {
    root: PathBuf,
    real: bool,
}

impl Machine {
    fn at(&self, path: &str) -> PathBuf {
        if self.real { path.into() } else { self.root.join(path.trim_start_matches('/')) }
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.at(path)).ok()
    }

    /// The line of /etc/passwd.
    fn user(&self) -> Option<String> {
        self.read("/etc/passwd")?.lines().find(|l| l.starts_with("nadb:")).map(String::from)
    }

    /// The id and data folder of the node that was installed here.
    fn node(&self) -> Option<(String, String)> {
        let s = crate::conf::parse(&self.read(CONF)?).ok()?;
        let get = |n: &str| s.iter().find(|x| x.0 == n).map(|x| x.1.clone());
        Some((get("id")?, get("dir")?))
    }

    /// Is there something in this folder? (What mkfs leaves does not count.)
    fn used(&self, dir: &str) -> Result<bool, String> {
        match std::fs::read_dir(self.at(dir)) {
            Ok(l) => Ok(l.flatten().any(|f| f.file_name() != "lost+found")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("{}: {}", dir, e)),
        }
    }

    fn carry_out(&self, steps: &[Step]) -> Result<(), String> {
        for s in steps {
            self.step(s).map_err(|e| format!("{}. What was done before this stays; the same command goes on from there", e))?;
        }
        Ok(())
    }

    fn step(&self, s: &Step) -> Result<(), String> {
        let err = |at: &str, e: std::io::Error| format!("{}: {}", at, e);
        let gone = |r: std::io::Result<()>| r.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
        match s {
            Step::Folder { at, mode, owner } => {
                let p = self.at(at);
                std::fs::create_dir_all(&p).and_then(|_| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(*mode))).map_err(|e| err(at, e))?;
                self.give(&p, *owner)
            }
            Step::File { at, mode, owner, what, there } => {
                if *there {
                    // (Its rights may have been changed since.)
                    let p = self.at(at);
                    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(*mode)).map_err(|e| err(at, e))?;
                    return self.give(&p, *owner);
                }
                // Beside it and then in its place: never half a file, and a
                // program that runs can be replaced.
                let (p, new) = (self.at(at), self.at(&format!("{}.new", at)));
                let write = || -> std::io::Result<()> {
                    std::fs::create_dir_all(p.parent().expect("a folder"))?;
                    gone(std::fs::remove_file(&new))?;
                    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
                    match what {
                        What::Text(t) | What::Key(t) => f.write_all(t.as_bytes())?,
                        What::Program(from) => std::io::copy(&mut std::fs::File::open(from)?, &mut f).map(drop)?,
                    }
                    f.set_permissions(std::fs::Permissions::from_mode(*mode))?;
                    f.sync_all()
                };
                write().map_err(|e| err(at, e))?;
                self.give(&new, *owner)?;
                std::fs::rename(&new, &p).map_err(|e| err(at, e))
            }
            Step::Run(c) if self.real => {
                let out = Command::new(&c[0]).args(&c[1..]).output().map_err(|e| format!("{}: {}", c.join(" "), e))?;
                let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if out.status.success() { Ok(()) } else { Err(format!("{} failed: {}", c.join(" "), said)) }
            }
            Step::Run(_) => Ok(()),
            Step::Remove(at) => gone(std::fs::remove_file(self.at(at))).map_err(|e| err(at, e)),
            Step::RemoveAll(at) => {
                let r = gone(std::fs::remove_dir_all(self.at(at)));
                // (A disk mounted there: empty is all it can be.)
                if r.is_err() && std::fs::read_dir(self.at(at)).is_ok_and(|mut l| l.next().is_none()) { Ok(()) } else { r.map_err(|e| err(at, e)) }
            }
            Step::RemoveFolder(at) => {
                let _ = std::fs::remove_dir(self.at(at));
                Ok(())
            }
        }
    }

    fn give(&self, p: &Path, to: Owner) -> Result<(), String> {
        if !self.real {
            return Ok(());
        }
        let id = |flag: &str| -> Result<u32, String> {
            let out = Command::new("id").args([flag, "nadb"]).output().map_err(|e| format!("id: {}", e))?;
            String::from_utf8_lossy(&out.stdout).trim().parse().map_err(|_| "there is no user nadb".to_string())
        };
        let (uid, gid) = match to {
            Owner::Root => (0, 0),
            Owner::Group => (0, id("-g")?),
            Owner::Nadb => (id("-u")?, id("-g")?),
        };
        std::os::unix::fs::chown(p, Some(uid), Some(gid)).map_err(|e| format!("{}: {}", p.display(), e))
    }
}

/// Every step, as a person reads it.
fn told(steps: &[Step]) -> String {
    let mut o = String::new();
    let whose = |w: Owner| match w {
        Owner::Root => "root",
        Owner::Group => "root, group nadb",
        Owner::Nadb => "nadb",
    };
    for s in steps {
        let _ = match s {
            Step::Folder { at, mode, owner } => writeln!(o, "folder   {} (mode {:o}, {})", at, mode, whose(*owner)),
            Step::File { at, mode, owner, what, there } => {
                let _ = writeln!(o, "file     {} (mode {:o}, {}){}", at, mode, whose(*owner), if *there { ": as it is" } else { "" });
                match what {
                    _ if *there => Ok(()),
                    What::Text(t) => t.lines().try_for_each(|l| writeln!(o, "         | {}", l)),
                    What::Key(_) => writeln!(o, "         the cluster key (not shown)"),
                    What::Program(from) => writeln!(o, "         a copy of {}", from.display()),
                }
            }
            Step::Run(c) => writeln!(o, "command  {}", c.join(" ")),
            Step::Remove(at) => writeln!(o, "remove   {}", at),
            Step::RemoveAll(at) => writeln!(o, "remove   {} and ALL in it", at),
            Step::RemoveFolder(at) => writeln!(o, "remove   {} if it is empty", at),
        };
    }
    o
}

/// Where the service cannot look: ProtectHome and PrivateTmp hide them.
fn hidden(path: &str) -> bool {
    ["/home", "/root", "/run/user", "/tmp", "/var/tmp"].iter().any(|h| Path::new(path).starts_with(h))
}

/// A folder for data. (It is written into the unit, and `uninstall --data`
/// deletes it: no surprises.)
fn good_dir(dir: &str) -> Result<(), String> {
    let plain = dir.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b));
    let parts: Vec<&str> = dir.split('/').skip(1).collect();
    if !dir.starts_with('/') || !plain || parts.len() < 2 || parts.iter().any(|p| matches!(*p, "" | "." | "..")) {
        return Err(format!("dir = {}: a folder of its own is needed, written in full (as {}), of letters, digits and . _ -", dir, DATA));
    }
    if hidden(dir) || ["/etc", "/proc", "/sys", "/dev", "/run", "/boot"].iter().any(|h| Path::new(dir).starts_with(h)) {
        return Err(format!("dir = {}: a service cannot keep data there; {} is the usual place", dir, DATA));
    }
    Ok(())
}

/// The person's settings as this node's: `id`, `dir` and `key-file` are set
/// here, all else stays as it is written.
fn node_conf(text: &str, id: &str, dir: &str) -> String {
    let mut o = format!("{}\nid = {}\ndir = {}\nkey-file = {}\n{}\n", HEAD, id, dir, KEY, REST);
    for l in text.lines().filter(|l| *l != HEAD && *l != REST) {
        let name = crate::conf::plain(l).split('=').next().unwrap_or("").trim();
        if !matches!(name, "id" | "dir" | "key-file") {
            o += l;
            o.push('\n');
        }
    }
    o
}

fn unit(program: &str, dir: &str) -> String {
    OURS.to_string() + &UNIT.replace(PACKAGED, program).replace(DATA, dir)
}

struct Plan {
    steps: Vec<Step>,
    me: Member,
    members: Vec<Member>,
    /// Has a node been installed here before?
    again: bool,
    settings: Vec<(String, String)>,
}

impl Plan {
    fn get(&self, name: &str) -> Option<&str> {
        self.settings.iter().find(|s| s.0 == name).map(|s| s.1.as_str())
    }
}

/// What makes this machine node `id`. Nothing is changed here.
fn plan(m: &Machine, id: Option<&str>, file: &str, key_file: Option<&str>, program: &Path) -> Result<Plan, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("--config {}: {}", file, e))?;
    let settings = crate::conf::parse(&text).map_err(|e| format!("{}: {}", file, e))?;
    let get = |n: &str| settings.iter().find(|s| s.0 == n).map(|s| s.1.as_str());
    let id = id.or(get("id")).ok_or("which node is this machine? Give --id N")?;
    let members = crate::cluster::parse(get("cluster").ok_or_else(|| format!("{} names no nodes: write a line for each, as node.0 = data 10.0.0.1:7100:7200", file))?)?;
    let me = members.iter().find(|n| n.id.to_string() == id).cloned().ok_or_else(|| format!("there is no node.{} in {}", id, file))?;
    let dir = get("dir").unwrap_or(DATA);
    good_dir(dir)?;
    for n in ["tls-cert", "tls-key", "ui"] {
        if let Some(p) = get(n).filter(|p| !p.starts_with('/') || hidden(p)) {
            return Err(format!("{} = {}: the service cannot see that; put it into {} (readable for the group nadb) and write its path in full", n, p, ETC));
        }
    }

    // What the node itself would refuse is refused before anything changes.
    let own = |n: &str| get(n).map(String::from);
    let values = || -> Result<(), String> {
        crate::durability(own("durability"))?;
        crate::election_ms(own("election-ms"))?;
        crate::min_free(own("min-free-mb"))?;
        // (Of the memory that the unit gives it.)
        get("cache-mb").map(|c| crate::cache_bytes(c, crate::limits::memory().map(|m| m / 5 * 4))).transpose()?;
        if get("tls").is_some_and(|t| !matches!(t, "on" | "require" | "off")) {
            return Err("--tls takes on, require or off".into());
        }
        if get("tls-cert").is_some() != get("tls-key").is_some() {
            return Err("tls-cert and tls-key go together".into());
        }
        for n in ["http", "mysql"] {
            if get(n).is_some_and(|a| std::net::ToSocketAddrs::to_socket_addrs(a).is_err()) {
                return Err(format!("{} takes ADDRESS:PORT, as 0.0.0.0:3306 (every address of the machine)", n));
            }
        }
        Ok(())
    };
    values().map_err(|e| format!("{}: {}. Nothing was changed", file, e.trim_start_matches("--")))?;

    let keys: Vec<&str> = match key_file {
        Some(k) => vec![k],
        None => settings.iter().filter(|s| s.0 == "key-file").map(|s| s.1.as_str()).collect(),
    };
    let key = match keys[..] {
        [k] => crate::link::key_text(k)?,
        [] => return Err("a cluster key is needed: make one with nadb key new cluster.key, bring the same file to every machine and give --key-file cluster.key".into()),
        _ => return Err("one cluster key, not two: keys are changed after the installation (docs/06-access-control.md, section 6.1)".into()),
    } + "\n";

    let had = m.node();
    match &had {
        Some((was, d)) if was == id && d == dir => {}
        // (Nor the same node with an empty folder beside its data: it would
        // have forgotten what it confirmed.)
        Some((was, d)) if m.used(d)? => return Err(format!("this machine is node {} with its data in {}. Nothing was changed. (To make it node {} in {}: nadb uninstall --data first, which deletes that data)", was, d, id, dir)),
        _ if m.used(dir)? => return Err(format!("{} is not empty, and no nadb was installed there. Nothing was changed. Name another folder (dir = ... in {}) or move away what is there", dir, file)),
        _ => {}
    }
    if m.read(KEY).is_some_and(|old| old != key) && m.used(dir)? {
        return Err(format!("this node has another cluster key ({}). Nothing was changed. How to change the key: docs/06-access-control.md, section 6.1", KEY));
    }
    if m.read(UNIT_AT).is_some_and(|u| !u.starts_with(OURS)) {
        return Err(format!("{} is there and was not written by nadb install. Nothing was changed. Move it away first", UNIT_AT));
    }

    let mut steps = Vec::new();
    if m.user().is_none() {
        steps.push(run_step(&format!("useradd --system --user-group --no-create-home --home-dir {} --shell {} nadb", dir, NOLOGIN)));
    }
    let mut changed = false;
    let mut file = |at: &str, mode, owner, what: What| {
        let same = |new: &[u8]| std::fs::read(m.at(at)).is_ok_and(|had| had == new);
        let there = match &what {
            What::Text(t) | What::Key(t) => same(t.as_bytes()),
            What::Program(p) => std::fs::read(p).is_ok_and(|p| same(&p)),
        };
        changed |= !there;
        Step::File { at: at.into(), mode, owner, what, there }
    };
    let packaged = program == Path::new(PACKAGED);
    let program_file = (!packaged).then(|| file(PROGRAM, 0o755, Owner::Root, What::Program(program.into())));
    let rest = [
        file(CONF, 0o640, Owner::Group, What::Text(node_conf(&text, id, dir))),
        file(KEY, 0o600, Owner::Nadb, What::Key(key)),
    ];
    let unit = file(UNIT_AT, 0o644, Owner::Root, What::Text(unit(if packaged { PACKAGED } else { PROGRAM }, dir)));
    steps.extend(program_file);
    steps.push(Step::Folder { at: ETC.into(), mode: 0o750, owner: Owner::Group });
    steps.extend(rest);
    steps.push(Step::Folder { at: dir.into(), mode: 0o700, owner: Owner::Nadb });
    steps.push(unit);
    steps.push(run_step("systemctl daemon-reload"));
    steps.push(run_step("systemctl enable nadb"));
    // (A package has changed the program without our knowing.)
    steps.push(run_step(if changed || packaged { "systemctl restart nadb" } else { "systemctl start nadb" }));
    Ok(Plan { steps, me, members, again: had.is_some(), settings })
}

/// Root and systemd, or why not.
fn able(what: &str) -> Result<(), String> {
    if !cfg!(target_os = "linux") || !Path::new("/run/systemd/system").is_dir() {
        return Err(format!("nadb {} is for Linux with systemd, which does not run here. (nadb serve --config FILE works without)", what));
    }
    if std::fs::metadata("/proc/self").map_or(true, |m| m.uid() != 0) {
        return Err(format!("nadb {} needs root: sudo nadb {} ... (--dry-run shows what it would do, without)", what, what));
    }
    Ok(())
}

pub fn install(id: Option<String>, file: Option<String>, key_file: Option<String>, dry: bool) -> Result<(), String> {
    let file = file.ok_or("usage: nadb install --id N --config FILE [--key-file FILE] [--dry-run] (the file: docs/11-setup.md)")?;
    if !dry {
        able("install")?;
    }
    let program = std::env::current_exe().and_then(|p| p.canonicalize()).map_err(|e| e.to_string())?;
    let p = plan(&Machine { root: "/".into(), real: true }, id.as_deref(), &file, key_file.as_deref(), &program)?;
    if !p.again {
        for (what, at) in ports(&p) {
            // (An address that is not here is told below.)
            if std::net::TcpListener::bind(&at).is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) {
                return Err(format!("{} is in use on this machine: choose another for {} in {}, or stop what uses it. Nothing was changed", at, what, file));
            }
        }
    }
    if std::net::TcpListener::bind(format!("{}:0", p.me.host)).is_err() {
        eprintln!("nadb: note: {} is no address of this machine as far as it knows. Right behind address translation; otherwise look at --id", p.me.host);
    }
    if dry {
        print!("Node {} ({}) of {}. This would be done; nothing was changed:\n\n{}", p.me.id, kind(&p.me), p.members.len(), told(&p.steps));
        return Ok(());
    }
    Machine { root: "/".into(), real: true }.carry_out(&p.steps)?;
    let role = answers(&p)?;
    println!("Node {} ({}) runs as the service nadb and starts with the machine. It is: {}.", p.me.id, kind(&p.me), role);
    let up = p.members.iter().filter(|m| crate::request(&m.client_addr(), "STATUS").is_ok()).count();
    println!("{} of {} nodes answer{}.", up, p.members.len(), if up * 2 > p.members.len() { "" } else { ": a cluster works once more than half do. Install the others with the same file and key" });
    println!("\n  Log       journalctl -u nadb\n  Status    sudo nadb status --config {}", CONF);
    if let Some(port) = p.get("mysql").and_then(|a| a.rsplit(':').next()) {
        println!("  MySQL     mysql -h 127.0.0.1 -P {} -u root\n\nA new cluster has no accounts and lets in only who is on a node itself. So first, there:\n  CREATE USER 'root'@'%' IDENTIFIED BY '...';", port);
    } else {
        println!("\nThere is no mysql = ... in the settings: programs cannot connect to this node.");
    }
    Ok(())
}

fn kind(m: &Member) -> &'static str {
    if m.kind == nadb_core::NodeKind::Data { "data" } else { "witness" }
}

/// What it will listen on, by setting.
fn ports(p: &Plan) -> Vec<(&'static str, String)> {
    let own = |port| format!("{}:{}", if crate::link::is_loopback(&p.me.client_addr()) { &p.me.host } else { "0.0.0.0" }, port);
    let mut v = vec![("the node", own(p.me.peer_port)), ("the node", own(p.me.client_port))];
    v.extend(["http", "mysql"].into_iter().filter_map(|n| Some((n, p.get(n)?.to_string()))));
    v
}

/// Its role, once it answers; or what its log says.
fn answers(p: &Plan) -> Result<String, String> {
    crate::link::set_keys(&[KEY.into()])?;
    crate::tls::set_mode(p.get("tls"))?;
    let at = if crate::link::is_loopback(&p.me.client_addr()) { p.me.client_addr() } else { format!("127.0.0.1:{}", p.me.client_port) };
    let until = Instant::now() + Duration::from_secs(20);
    let mut role = None;
    while Instant::now() < until {
        if let Ok(s) = crate::request(&at, "STATUS") {
            let r = crate::field(&s, "role").unwrap_or("up").to_string();
            // (A moment for the vote, if the others are there.)
            let settled = matches!(r.as_str(), "peacekeeper" | "witness") || crate::field(&s, "leader").is_some_and(|l| l != "null");
            role = Some(r);
            if settled || until - Instant::now() < Duration::from_secs(17) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    role.ok_or_else(|| {
        let log = Command::new("journalctl").args(["-u", "nadb", "-n", "5", "-o", "cat", "--no-pager"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        format!("everything is in place, but the node does not answer. Its log (journalctl -u nadb) ends with:\n{}\nPut that right and run the same command again", log)
    })
}

/// Nothing of nadb's in it but nadb's: may it be deleted?
fn is_data(m: &Machine, dir: &str) -> bool {
    m.used(dir).is_ok_and(|u| !u) || ["hardstate", "wal", "store"].iter().any(|f| m.at(dir).join(f).exists())
}

fn unplan(m: &Machine, data: bool) -> Result<Vec<Step>, String> {
    let unit = m.read(UNIT_AT);
    if unit.as_ref().is_some_and(|u| !u.starts_with(OURS)) {
        return Err(format!("{} was not written by nadb install. Nothing was changed", UNIT_AT));
    }
    if unit.is_none() && !(data && m.at(CONF).exists()) {
        return Err(format!("no nadb is installed here{}", if m.at(CONF).exists() { ". Its settings and data are: nadb uninstall --data deletes them" } else { "" }));
    }
    let mut steps = Vec::new();
    if let Some(u) = unit {
        steps.push(run_step("systemctl disable --now nadb"));
        steps.push(Step::Remove(UNIT_AT.into()));
        steps.push(run_step("systemctl daemon-reload"));
        if u.contains(&format!("ExecStart={} ", PROGRAM)) {
            steps.push(Step::Remove(PROGRAM.into()));
        }
    }
    if data {
        let (_, dir) = m.node().ok_or_else(|| format!("{} does not say where the data is. Nothing was changed", CONF))?;
        good_dir(&dir)?;
        if !is_data(m, &dir) {
            return Err(format!("{} does not look like the data of a node. Nothing was changed; delete it yourself if you are sure", dir));
        }
        steps.push(Step::RemoveAll(dir.clone()));
        steps.extend([KEY, CONF].map(|f| Step::Remove(f.into())));
        steps.push(Step::RemoveFolder(ETC.into()));
        // (Only the one that was made here.)
        if m.user().is_some_and(|u| u.ends_with(&format!(":{}:{}", dir, NOLOGIN))) {
            steps.push(run_step("userdel nadb"));
        }
    }
    Ok(steps)
}

pub fn uninstall(data: bool, dry: bool) -> Result<(), String> {
    if !dry {
        able("uninstall")?;
    }
    let m = Machine { root: "/".into(), real: true };
    let steps = unplan(&m, data)?;
    if dry {
        print!("This would be done; nothing was changed:\n\n{}", told(&steps));
        return Ok(());
    }
    if data {
        let (id, dir) = m.node().ok_or("no node here")?;
        println!("This deletes node {} of this machine for good:\n\n{}\nThe other nodes keep their copies. If there are none, back up first (nadb backup --to DIR).\nType yes to go on:", id, told(&steps));
        let mut said = String::new();
        std::io::stdin().read_line(&mut said).map_err(|e| e.to_string())?;
        if said.trim() != "yes" {
            return Err(format!("nothing was changed ({} and all else is as it was)", dir));
        }
    }
    m.carry_out(&steps)?;
    match m.node() {
        Some((id, dir)) => println!("The service is gone. The data of node {} stays in {}, its settings and the cluster key in {}: nadb install goes on with them, nadb uninstall --data deletes them.", id, dir, ETC),
        None => println!("Nothing of nadb is left on this machine."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARED: &str = "# Our cluster\nnode.0 = data 10.0.0.1:7100:7200\nnode.1 = data 10.0.0.2:7100:7200\nnode.2 = witness 10.0.0.3:7100:7200\nmysql = 0.0.0.0:3306  # for the shop\n";

    struct Box_ {
        m: Machine,
        dir: PathBuf,
    }

    impl Box_ {
        fn new(name: &str) -> Box_ {
            let dir = std::env::temp_dir().join(format!("nadb-install-{}-{}", name, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("root/etc")).unwrap();
            std::fs::write(dir.join("root/etc/passwd"), "root:x:0:0::/root:/bin/sh\n").unwrap();
            std::fs::write(dir.join("shared.conf"), SHARED).unwrap();
            std::fs::write(dir.join("nadb"), "the program").unwrap();
            let b = Box_ { m: Machine { root: dir.join("root"), real: false }, dir };
            b.key("k", "ab");
            b
        }
        fn key(&self, name: &str, b: &str) {
            let _ = std::fs::remove_file(self.dir.join(name));
            write!(std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(self.dir.join(name)).unwrap(), "{}", b.repeat(32)).unwrap();
        }
        fn p(&self, f: &str) -> String {
            self.dir.join(f).to_str().unwrap().into()
        }
        fn plan(&self, id: &str, key: &str) -> Result<Plan, String> {
            plan(&self.m, Some(id), &self.p("shared.conf"), Some(&self.p(key)), &self.dir.join("nadb"))
        }
        fn conf(&self, more: &str) {
            std::fs::write(self.dir.join("shared.conf"), SHARED.to_string() + more).unwrap();
        }
    }

    impl Drop for Box_ {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn no(r: Result<Plan, String>) -> String {
        r.err().expect("refused")
    }

    fn commands(s: &[Step]) -> Vec<String> {
        s.iter().filter_map(|s| if let Step::Run(c) = s { Some(c.join(" ")) } else { None }).collect()
    }

    #[test]
    fn installs_and_says_so_first() {
        let b = Box_::new("first");
        let p = b.plan("1", "k").unwrap();
        let said = told(&p.steps);
        assert!(!b.dir.join("root/etc/nadb").exists(), "planning changes nothing");
        assert!(!said.contains(&"ab".repeat(32)) && said.contains("(not shown)"), "{}", said);
        assert!(commands(&p.steps)[0].starts_with("useradd --system"));
        assert_eq!(commands(&p.steps)[1..], ["systemctl daemon-reload", "systemctl enable nadb", "systemctl restart nadb"]);
        b.m.carry_out(&p.steps).unwrap();
        let mode = |f: &str| b.m.at(f).metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!([CONF, KEY, ETC, DATA, PROGRAM, UNIT_AT].map(mode), [0o640, 0o600, 0o750, 0o700, 0o755, 0o644]);
        let s = crate::conf::parse(&b.m.read(CONF).unwrap()).unwrap();
        assert_eq!(s[..3], [("id", "1"), ("dir", DATA), ("key-file", KEY)].map(|(n, v)| (n.to_string(), v.to_string())));
        assert!(b.m.read(CONF).unwrap().contains("# for the shop"));
        let u = b.m.read(UNIT_AT).unwrap();
        for l in ["ExecStart=/usr/local/bin/nadb serve --config /etc/nadb/nadb.conf", "ReadWritePaths=/var/lib/nadb", "ProtectSystem=strict", "User=nadb", "NoNewPrivileges=yes"] {
            assert!(u.lines().any(|x| x == l), "{}", l);
        }
        // From a package: the program stays where it is.
        let p = plan(&b.m, Some("1"), &b.p("shared.conf"), Some(&b.p("k")), Path::new(PACKAGED)).unwrap();
        assert!(told(&p.steps).contains("ExecStart=/usr/bin/nadb") && !told(&p.steps).contains("a copy of"));
    }

    #[test]
    fn again_changes_nothing() {
        let b = Box_::new("again");
        b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
        std::fs::create_dir_all(b.m.at("/var/lib/nadb/wal")).unwrap();
        let again = b.plan("0", "k").unwrap();
        assert!(again.again && again.steps.iter().all(|s| !matches!(s, Step::File { there: false, .. })), "{}", told(&again.steps));
        assert_eq!(commands(&again.steps).last().unwrap(), "systemctl start nadb");
        // Its own settings, and a change in them.
        let own = |b: &Box_| plan(&b.m, None, b.m.at(CONF).to_str().unwrap(), Some(&b.p("k")), &b.dir.join("nadb")).unwrap();
        assert_eq!(commands(&own(&b).steps).last().unwrap(), "systemctl start nadb");
        b.conf("cache-mb = 512\n");
        assert_eq!(commands(&b.plan("0", "k").unwrap().steps).last().unwrap(), "systemctl restart nadb");
        // Another node, another key, another folder: not over this data.
        assert!(no(b.plan("1", "k")).contains("this machine is node 0"));
        b.conf("dir = /srv/empty\n");
        assert!(no(b.plan("0", "k")).contains("this machine is node 0"));
        b.conf("");
        b.key("k2", "cd");
        let e = no(b.plan("0", "k2"));
        assert!(e.contains("another cluster key") && !e.contains("cdcd") && !e.contains("abab"));
    }

    #[test]
    fn data_that_is_there_is_left_alone() {
        let b = Box_::new("data");
        std::fs::create_dir_all(b.m.at("/var/lib/nadb/lost+found")).unwrap();
        b.plan("0", "k").unwrap();
        std::fs::write(b.m.at("/var/lib/nadb/x"), "").unwrap();
        assert!(no(b.plan("0", "k")).contains("not empty"));
        std::fs::create_dir_all(b.m.at("/etc/systemd/system")).unwrap();
        std::fs::write(b.m.at(UNIT_AT), "[Unit]\n").unwrap();
        b.conf("dir = /srv/nadb\n");
        assert!(no(b.plan("0", "k")).contains("not written by nadb install"));
        assert!(unplan(&b.m, true).err().unwrap().contains("not written by"));
    }

    #[test]
    fn refuses_what_cannot_work() {
        let b = Box_::new("not");
        assert!(no(b.plan("7", "k")).contains("no node.7"));
        assert!(no(b.plan("0", "none")).contains("none"));
        for (more, says) in [("dir = /home/a/data\n", "usual place"), ("dir = data\n", "in full"), ("dir = /var/../x/y\n", "in full"), ("dir = /data\n", "of its own"), ("dir = \"/var/a b\"\n", "letters"), ("tls-cert = /home/a/c.pem\n", "cannot see"), ("ui = ui\n", "cannot see"), ("nonsense = 1\n", "line 6: unknown"), ("cache-mb = 7\n", "cache-mb takes 16"), ("election-ms = 1\n", "election-ms takes"), ("min-free-mb = x\n", "min-free-mb takes"), ("durability = no\n", "durability takes"), ("tls = no\n", "tls takes"), ("tls-cert = /etc/nadb/c\n", "go together"), ("http = 7300\n", "ADDRESS:PORT")] {
            b.conf(more);
            let e = no(b.plan("0", "k"));
            assert!(e.contains(says), "{}: {}", more, e);
        }
        b.conf("");
        assert!(no(plan(&b.m, Some("0"), &b.p("shared.conf"), None, &b.dir)).contains("nadb key new"));
        assert!(no(plan(&b.m, None, &b.p("shared.conf"), None, &b.dir)).contains("--id"));
    }

    #[test]
    fn uninstall_keeps_the_data_unless_told() {
        let b = Box_::new("un");
        assert!(unplan(&b.m, false).err().unwrap().contains("no nadb is installed"));
        b.conf("dir = /srv/nadb\n");
        b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
        std::fs::write(b.m.at("/etc/passwd"), "nadb:x:990:990::/srv/nadb:/usr/sbin/nologin\n").unwrap();
        std::fs::create_dir_all(b.m.at("/srv/nadb/store")).unwrap();
        b.m.carry_out(&unplan(&b.m, false).unwrap()).unwrap();
        assert!(!b.m.at(UNIT_AT).exists() && !b.m.at(PROGRAM).exists());
        assert!(b.m.at("/srv/nadb/store").exists() && b.m.at(KEY).exists());
        // It goes on with them, and only as the same node.
        assert!(b.plan("0", "k").is_ok() && b.plan("2", "k").is_err());
        assert!(unplan(&b.m, false).err().unwrap().contains("uninstall --data"));
        let s = unplan(&b.m, true).unwrap();
        assert_eq!(commands(&s), ["userdel nadb"]);
        b.m.carry_out(&s).unwrap();
        assert!(!b.m.at("/srv/nadb").exists() && !b.m.at(ETC).exists());
        // Data that is none, and a user that was there before.
        b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
        std::fs::write(b.m.at("/srv/nadb/photos"), "").unwrap();
        assert!(unplan(&b.m, true).err().unwrap().contains("does not look like"));
        std::fs::remove_file(b.m.at("/srv/nadb/photos")).unwrap();
        std::fs::write(b.m.at("/etc/passwd"), "nadb:x:1000:1000::/home/nadb:/bin/bash\n").unwrap();
        assert!(!commands(&unplan(&b.m, true).unwrap()).iter().any(|c| c.contains("userdel")));
    }
}
