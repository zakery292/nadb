//! `nadb install` and `nadb uninstall`: this program as a systemd service of
//! this machine. What is to be done is worked out first, as a list of steps;
//! --dry-run prints that list, and without it the same list is carried out.
//! So it can be repeated: a step whose result is there already says so.
//!
//! With `--run NAME` (nadb setup) what it makes is written down first, in
//! `/etc/nadb/run-NAME`, and `nadb uninstall --undo NAME` removes that and
//! nothing else. `--json`: one line, for a program that reads it.

use std::fmt::Write as _;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::cluster::Member;
use crate::json::{obj, J};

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
    /// All in it, but not the folder: it was there before.
    Empty(String),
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
    /// Write down what is made, under this name.
    run: Option<String>,
}

/// The files that an install makes, in this order.
const MADE: [&str; 4] = [PROGRAM, CONF, KEY, UNIT_AT];

/// What a run has made here.
#[derive(Debug, PartialEq)]
enum Run {
    None,
    Started,
    /// The cluster is in use: no more undoing.
    Finished,
}

fn record(run: &str) -> String {
    format!("{}/run-{}", ETC, run)
}

/// At the end of a line of the record that was broken off, once another
/// comes after it. (No folder for data has it in its name.)
const BROKEN: char = '~';

/// In the folder for the data: which run put its data there. Its step makes
/// it, and only while nothing else is in there; without it undo leaves the data.
const MARK: &str = ".nadb-run";

/// The lines of a record, and whether each is only the beginning of one: the
/// end of the line says that it is whole, and nothing else does.
fn lines(text: &str) -> Vec<(&str, bool)> {
    let one = |l| match str::strip_suffix(l, '\n') {
        Some(l) => l.strip_suffix(BROKEN).map_or((l, false), |l| (l, true)),
        None => (l.strip_suffix(BROKEN).unwrap_or(l), true),
    };
    text.split_inclusive('\n').map(one).collect()
}

/// What a line is about, without how it was.
fn about(l: &str) -> Vec<&str> {
    l.split(' ').take(2).collect()
}

/// (It is part of a file's name.)
fn good_run(run: &str) -> Result<(), String> {
    let ok = !run.is_empty() && run.len() <= 40 && run.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if ok { Ok(()) } else { Err("--run and --undo take a name of letters, digits and -".into()) }
}

fn here(run: Option<String>) -> Machine {
    Machine { root: "/".into(), real: true, run }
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

    /// No part of the way to a folder may be a link: what root makes, gives
    /// away or deletes there would be somewhere else (P407).
    fn no_link(&self, dir: &str) -> Result<(), String> {
        let mut way = String::new();
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            way = format!("{}/{}", way, part);
            match std::fs::symlink_metadata(self.at(&way)) {
                Ok(m) if m.is_symlink() => {
                    let real = std::fs::canonicalize(self.at(dir)).ok().filter(|_| self.real).map_or(String::new(), |p| format!(" ({})", p.display()));
                    return Err(format!("dir = {}: {} is a link; write the folder it leads to{}", dir, way, real));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(format!("{}: {}", way, e)),
            }
        }
        Ok(())
    }

    /// Is there something in this folder? (What mkfs leaves does not count,
    /// nor the mark of a run or of a new cluster.)
    fn used(&self, dir: &str) -> Result<bool, String> {
        match std::fs::read_dir(self.at(dir)) {
            Ok(l) => Ok(l.flatten().any(|f| !["lost+found", MARK, crate::rebuild::FOUND].iter().any(|n| f.file_name() == *n))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("{}: {}", dir, e)),
        }
    }

    fn run(&self, run: &str) -> Run {
        match self.read(&record(run)) {
            None => Run::None,
            // (The beginning of that word is enough: then the cluster ran. As
            // the first line it would be that of the folder.)
            Some(t) if lines(&t).iter().enumerate().any(|(i, (l, broken))| *l == "finished" || *broken && i > 0 && !l.is_empty() && "finished".starts_with(l)) => Run::Finished,
            Some(_) => Run::Started,
        }
    }

    /// Is what is in this folder from this run?
    fn marked(&self, dir: &str, run: &str) -> bool {
        self.read(&format!("{}/{}", dir, MARK)).is_some_and(|t| t == format!("{}\n", run))
    }

    /// Mark the folder for the data as this run's, on the disk before
    /// anything is put there.
    fn mark(&self, dir: &str) -> Result<(), String> {
        let Some(run) = self.run.as_ref().filter(|r| !self.marked(dir, r)) else { return Ok(()) };
        if self.used(dir)? {
            return Ok(());
        }
        let at = self.at(dir).join(MARK);
        let make = || -> std::io::Result<()> {
            // (Never through a link that somebody put there.)
            let _ = std::fs::remove_file(&at);
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&at)?;
            f.write_all(format!("{}\n", run).as_bytes())?;
            f.sync_all()?;
            std::fs::File::open(self.at(dir))?.sync_all()
        };
        make().map_err(|e| format!("{}: {}", at.display(), e))
    }

    /// Add a line to the record of this run, on the disk before what it says
    /// is done: a run that is broken off can be undone too.
    fn note(&self, line: &str) -> Result<(), String> {
        let Some(run) = &self.run else { return Ok(()) };
        let at = record(run);
        let err = |e: std::io::Error| format!("{}: {}", at, e);
        let new = !self.at(ETC).exists();
        if new {
            std::fs::create_dir_all(self.at(ETC)).and_then(|_| std::fs::set_permissions(self.at(ETC), std::fs::Permissions::from_mode(0o750))).map_err(err)?;
        }
        let first = !self.at(&at).exists();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(self.at(&at)).map_err(err)?;
        let mut add = |l: String| f.write_all(l.as_bytes()).and_then(|_| f.sync_all()).map_err(err);
        if first {
            // The names too: of the record, and of the folder.
            for d in [Some(ETC), Path::new(ETC).parent().and_then(|p| p.to_str()).filter(|_| new)].into_iter().flatten() {
                std::fs::File::open(self.at(d)).and_then(|d| d.sync_all()).map_err(err)?;
            }
        }
        if new {
            add(format!("folder {}\n", ETC))?;
        }
        let had = std::fs::read_to_string(self.at(&at)).map_err(err)?;
        let all = lines(&had);
        // The power went in the middle of a line: this one is not joined to it.
        if !had.is_empty() && !had.ends_with('\n') {
            add(if had.ends_with(BROKEN) { "\n".into() } else { format!("{}\n", BROKEN) })?;
        }
        // (Once: after a second start it would say that it was there before.)
        if !all.iter().any(|(l, broken)| !broken && about(l) == about(line)) {
            add(format!("{}\n", line))?;
        }
        Ok(())
    }

    /// The line for what this step is about to make.
    fn makes(&self, s: &Step) -> Option<String> {
        // (A link that leads nowhere is there too.)
        let new = |at: &str| std::fs::symlink_metadata(self.at(at)).is_err();
        match s {
            Step::Folder { at, owner: Owner::Nadb, .. } => Some(format!("data {} {}", at, if new(at) { "new" } else { "there" })),
            Step::File { at, .. } if new(at) => Some(format!("made {}", at)),
            Step::Run(c) if c[0] == "useradd" => Some("user".into()),
            Step::Run(c) if c[1] == "enable" => Some("service".into()),
            _ => None,
        }
    }

    fn carry_out(&self, steps: &[Step]) -> Result<(), String> {
        for s in steps {
            if let Some(l) = self.makes(s) {
                self.note(&l)?;
            }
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
                self.no_link(at)?;
                std::fs::create_dir_all(&p).and_then(|_| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(*mode))).map_err(|e| err(at, e))?;
                if *owner == Owner::Nadb {
                    self.mark(at)?;
                }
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
                self.no_link(at)?;
                let r = gone(std::fs::remove_dir_all(self.at(at)));
                // (A disk mounted there: empty is all it can be.)
                if r.is_err() && std::fs::read_dir(self.at(at)).is_ok_and(|mut l| l.next().is_none()) { Ok(()) } else { r.map_err(|e| err(at, e)) }
            }
            Step::Empty(at) => {
                // (The mark last: an undo that breaks off goes on.)
                let mut all: Vec<_> = std::fs::read_dir(self.at(at)).map_err(|e| err(at, e))?.flatten().collect();
                all.sort_by_key(|f| f.file_name() == MARK);
                for f in all {
                    if f.file_name() != "lost+found" {
                        let p = f.path();
                        gone(if f.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }).map_err(|e| err(at, e))?;
                    }
                }
                Ok(())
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
        std::os::unix::fs::lchown(p, Some(uid), Some(gid)).map_err(|e| format!("{}: {}", p.display(), e))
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
            Step::Empty(at) => writeln!(o, "remove   ALL in {}", at),
            Step::RemoveFolder(at) => writeln!(o, "remove   {} if it is empty", at),
        };
    }
    o
}

fn json_of(s: &Step) -> J {
    let whose = |w: Owner| J::from(match w {
        Owner::Root => "root",
        Owner::Group => "root:nadb",
        Owner::Nadb => "nadb",
    });
    let one = |what: &str, at: &str| obj([("do", what.into()), ("at", at.into())]);
    match s {
        Step::Folder { at, mode, owner } => obj([("do", "folder".into()), ("at", at.as_str().into()), ("mode", format!("{:o}", mode).into()), ("owner", whose(*owner))]),
        Step::File { at, mode, owner, what, there } => {
            let (kind, text) = match what {
                What::Text(t) => ("text", Some(t.as_str())),
                What::Key(_) => ("key", None),
                What::Program(_) => ("program", None),
            };
            obj([("do", "file".into()), ("at", at.as_str().into()), ("mode", format!("{:o}", mode).into()), ("owner", whose(*owner)), ("kind", kind.into()), ("text", text.into()), ("there", (*there).into())])
        }
        Step::Run(c) => obj([("do", "command".into()), ("command", c.join(" ").into())]),
        Step::Remove(at) => one("remove", at),
        Step::RemoveAll(at) => one("remove-all", at),
        Step::Empty(at) => one("empty", at),
        Step::RemoveFolder(at) => one("remove-if-empty", at),
    }
}

/// Where the service cannot look: ProtectHome and PrivateTmp hide them.
fn hidden(path: &str) -> bool {
    ["/home", "/root", "/run/user", "/tmp", "/var/tmp"].iter().any(|h| Path::new(path).starts_with(h))
}

/// A folder for data. (It is written into the unit, and `uninstall --data`
/// deletes it: no surprises.)
pub fn good_dir(dir: &str) -> Result<(), String> {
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
        // (Nor how somebody logs in to the machines.)
        if !matches!(name, "id" | "dir" | "key-file") && !name.starts_with("ssh.") {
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
    /// A new cluster: the node is told so by a file that its first start deletes.
    fn found(&mut self, m: &Machine, dir: &str) {
        let at = format!("{}/{}", dir, crate::rebuild::FOUND);
        let there = m.at(&at).exists();
        let i = self.steps.iter().position(|s| matches!(s, Step::Folder { at, .. } if at == dir)).expect("a folder for the data");
        self.steps.insert(i + 1, Step::File { at, mode: 0o600, owner: Owner::Nadb, what: What::Text(String::new()), there });
        // (It may run already, and wait for a copy.)
        if let Some(s) = self.steps.last_mut() {
            *s = run_step("systemctl restart nadb");
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.settings.iter().find(|s| s.0 == name).map(|s| s.1.as_str())
    }
}

/// Where the cluster key comes from.
enum KeyFrom<'a> {
    /// The file that is named, or the one in the settings.
    File(Option<&'a str>),
    Given(String),
    /// Not known yet, for a look and a plan.
    Later,
}

/// What the node itself would refuse is refused before anything changes.
/// `here`: this is the node's machine; its memory and its names count.
pub fn good_settings(settings: &[(String, String)], file: &str, here: bool) -> Result<(), String> {
    let get = |n: &str| settings.iter().find(|s| s.0 == n).map(|s| s.1.as_str());
    let address = |a: &str| if here { std::net::ToSocketAddrs::to_socket_addrs(a).is_ok() } else { a.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok()) };
    good_dir(get("dir").unwrap_or(DATA))?;
    for n in ["tls-cert", "tls-key", "ui"] {
        if let Some(p) = get(n).filter(|p| !p.starts_with('/') || hidden(p)) {
            return Err(format!("{} = {}: the service cannot see that; put it into {} (readable for the group nadb) and write its path in full", n, p, ETC));
        }
    }

    let own = |n: &str| get(n).map(String::from);
    let values = || -> Result<(), String> {
        crate::durability(own("durability"))?;
        crate::election_ms(own("election-ms"))?;
        crate::min_free(own("min-free-mb"))?;
        crate::slow_us(own("slow-ms"))?;
        get("differences").map(crate::differences::read).transpose().map_err(|e| format!("differences: {}", e))?;
        // (Of the memory that the unit gives it.)
        get("cache-mb").map(|c| crate::cache_bytes(c, crate::limits::memory().filter(|_| here).map(|m| m / 5 * 4))).transpose()?;
        if get("tls").is_some_and(|t| !matches!(t, "on" | "require" | "off")) {
            return Err("--tls takes on, require or off".into());
        }
        if get("tls-cert").is_some() != get("tls-key").is_some() {
            return Err("tls-cert and tls-key go together".into());
        }
        for n in ["http", "mysql"] {
            if get(n).is_some_and(|a| !address(a)) {
                return Err(format!("{} takes ADDRESS:PORT, as 0.0.0.0:3306 (every address of the machine)", n));
            }
        }
        Ok(())
    };
    values().map_err(|e| format!("{}: {}. Nothing was changed", file, e.trim_start_matches("--")))
}

/// What makes this machine node `id`. Nothing is changed here.
fn plan(m: &Machine, id: Option<&str>, file: &str, key: KeyFrom, program: &Path) -> Result<Plan, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("--config {}: {}", file, e))?;
    let settings = crate::conf::parse(&text).map_err(|e| format!("{}: {}", file, e))?;
    let get = |n: &str| settings.iter().find(|s| s.0 == n).map(|s| s.1.as_str());
    let id = id.or(get("id")).ok_or("which node is this machine? Give --id N")?;
    let members = crate::cluster::parse(get("cluster").ok_or_else(|| format!("{} names no nodes: write a line for each, as node.0 = data 10.0.0.1:7100:7200", file))?)?;
    let me = members.iter().find(|n| n.id.to_string() == id).cloned().ok_or_else(|| format!("there is no node.{} in {}", id, file))?;
    let dir = get("dir").unwrap_or(DATA);
    good_settings(&settings, file, true)?;
    m.no_link(dir)?;

    let named: Vec<&str> = settings.iter().filter(|s| s.0 == "key-file").map(|s| s.1.as_str()).collect();
    let key = match key {
        KeyFrom::Given(k) => Some(k),
        KeyFrom::Later => None,
        KeyFrom::File(f) => Some(match f.map_or(named, |f| vec![f])[..] {
            [k] => crate::link::key_text(k)?,
            [] => return Err("a cluster key is needed: make one with nadb key new cluster.key, bring the same file to every machine and give --key-file cluster.key".into()),
            _ => return Err("one cluster key, not two: keys are changed after the installation (docs/06-access-control.md, section 6.1)".into()),
        }),
    };
    let key = key.map(|k| k + "\n");

    if let Some(run) = &m.run {
        match m.run(run) {
            Run::None if m.at(CONF).exists() || m.at(UNIT_AT).exists() => return Err("there is a node on this machine that this setup did not make. Nothing was changed".into()),
            Run::Finished => return Err("this setup is finished, and its cluster in use. Nothing was changed".into()),
            _ => {}
        }
    }
    let had = m.node();
    // The settings of this run may be there and its folder not yet: what is
    // in that folder then is somebody else's. (A record from before there
    // were marks has the line.)
    if let Some(run) = &m.run {
        let line = |how: &str| format!("data {} {}", dir, how);
        let begun = m.read(&record(run)).is_some_and(|t| lines(&t).iter().any(|(l, broken)| !broken && (*l == line("new") || *l == line("there"))));
        if !begun && !m.marked(dir, run) && m.used(dir)? {
            return Err(format!("{} is not empty, and this setup has put nothing there. Nothing was changed. Name another folder (dir = ... in {}) or move away what is there", dir, file));
        }
    }
    match &had {
        Some((was, d)) if was == id && d == dir => {}
        // (Nor the same node with an empty folder beside its data: it would
        // have forgotten what it confirmed.)
        Some((was, d)) if m.used(d)? => return Err(format!("this machine is node {} with its data in {}. Nothing was changed. (To make it node {} in {}: nadb uninstall --data first, which deletes that data)", was, d, id, dir)),
        _ if m.used(dir)? => return Err(format!("{} is not empty, and no nadb was installed there. Nothing was changed. Name another folder (dir = ... in {}) or move away what is there", dir, file)),
        _ => {}
    }
    if key.is_some() && m.read(KEY).is_some_and(|old| Some(old) != key) && m.used(dir)? {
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
        file(KEY, 0o600, Owner::Nadb, What::Key(key.unwrap_or_default())),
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

#[derive(Default)]
pub struct Ask {
    pub id: Option<String>,
    pub file: Option<String>,
    pub key_file: Option<String>,
    pub key_stdin: bool,
    pub dry: bool,
    /// Only look at the machine (`--check`).
    pub check: bool,
    pub run: Option<String>,
    /// The run is over: its cluster is in use.
    pub finish: bool,
    /// This node is one of a new cluster (rebuild.rs). A run always makes one.
    pub new_cluster: bool,
}

/// What to say, and the same for a program.
pub type Said = (String, J);

pub fn install(ask: &Ask) -> Result<Said, String> {
    if let Some(r) = &ask.run {
        good_run(r)?;
    }
    let m = here(ask.run.clone());
    if ask.finish {
        able("install")?;
        finish(&m, LOCK, WAIT)?;
        return Ok((String::new(), obj([("ok", true.into())])));
    }
    let file = ask.file.as_deref().ok_or("usage: nadb install --id N --config FILE [--new-cluster] [--key-file FILE] [--dry-run | --check] (the file: docs/13-setup.md)")?;
    if ask.check {
        return Ok(look(&m, ask, file));
    }
    if !ask.dry {
        able("install")?;
    }
    let key = match (ask.key_stdin, ask.dry) {
        (false, _) => KeyFrom::File(ask.key_file.as_deref()),
        (true, true) => KeyFrom::Later,
        (true, false) => KeyFrom::Given(crate::link::key_from(std::io::stdin().lock()).map_err(|e| format!("--key-stdin: {}", e))?),
    };
    let one = if ask.dry { None } else { Some(alone(LOCK, WAIT)?) };
    let mut p = plan(&m, ask.id.as_deref(), file, key, &program()?)?;
    let dir = p.get("dir").unwrap_or(DATA).to_string();
    let empty = !m.used(&dir)?;
    if empty && (ask.new_cluster || ask.run.is_some()) {
        p.found(&m, &dir);
    }
    if let Some(at) = busy(&p).filter(|_| !p.again) {
        return Err(format!("{} is in use on this machine: choose another for {} in {}, or stop what uses it. Nothing was changed", at.1, at.0, file));
    }
    let far = far(&p.me);
    let mut out = String::new();
    if far {
        let _ = writeln!(out, "Note: {} is no address of this machine as far as it knows. Right behind address translation; otherwise look at --id.\n", p.me.host);
    }
    let node = |more: Vec<(String, J)>| J::Obj([("ok", true.into()), ("id", (p.me.id as u64).into()), ("kind", kind(&p.me).into())].into_iter().map(|(n, v): (&str, J)| (n.to_string(), v)).chain(more).collect());
    if ask.dry {
        let _ = write!(out, "Node {} ({}) of {}. This would be done; nothing was changed:\n\n{}", p.me.id, kind(&p.me), p.members.len(), told(&p.steps));
        return Ok((out, node(vec![("steps".into(), p.steps.iter().map(json_of).collect::<Vec<_>>().into())])));
    }
    // An upgrade (a node there before, to be restarted): only in the order
    // that keeps the cluster readable, and with every node there (docs/13).
    if p.again && p.steps.iter().any(|s| matches!(s, Step::Run(c) if c.get(1).is_some_and(|w| w == "restart"))) {
        crate::link::set_keys(&[KEY.into()])?;
        crate::tls::set_mode(p.get("tls"))?;
        let seen: Vec<Seen> = p.members.iter().map(|m| Seen { id: m.id as u64, data: m.kind == nadb_core::NodeKind::Data, status: crate::request(&m.client_addr(), "STATUS").ok() }).collect();
        upgrade_order(p.me.id as u64, &seen).map_err(|e| format!("{}. Nothing was changed", e))?;
    }
    m.carry_out(&p.steps)?;
    drop(one);
    if empty && !ask.new_cluster && ask.run.is_none() {
        let _ = writeln!(out, "Node {} ({}) runs as the service nadb. It has no data yet and gets a copy from the other nodes; until then it does not vote and does not answer (journalctl -u nadb).\nIs this a NEW cluster? Then run this again on every machine with --new-cluster.", p.me.id, kind(&p.me));
        return Ok((out, node(vec![("role".into(), "incomplete".into())])));
    }
    let role = answers(&p)?;
    let _ = writeln!(out, "Node {} ({}) runs as the service nadb and starts with the machine. It is: {}.", p.me.id, kind(&p.me), role);
    if ask.run.is_none() {
        let up = p.members.iter().filter(|m| crate::request(&m.client_addr(), "STATUS").is_ok()).count();
        let _ = writeln!(out, "{} of {} nodes answer{}.", up, p.members.len(), if up * 2 > p.members.len() { "" } else { ": a cluster works once more than half do. Install the others with the same file and key" });
        let _ = writeln!(out, "\n  Log       journalctl -u nadb\n  Status    sudo nadb status --config {}", CONF);
        let _ = match p.get("mysql").and_then(|a| a.rsplit(':').next()) {
            Some(port) => writeln!(out, "  MySQL     mysql -h 127.0.0.1 -P {} -u root\n\nA new cluster has no accounts and lets in only who is on a node itself. So first, there:\n  CREATE USER 'root'@'%' IDENTIFIED BY '...';", port),
            None => writeln!(out, "\nThere is no mysql = ... in the settings: programs cannot connect to this node."),
        };
    }
    Ok((out, node(vec![("role".into(), role.into())])))
}

/// A node as an upgrade sees it: its STATUS, None if it did not answer.
pub struct Seen {
    pub id: u64,
    pub data: bool,
    pub status: Option<String>,
}

/// May node `me` be restarted with a new program now? Every node must
/// answer and give votes; then the witness first (it echoes reads from then
/// on), the data nodes that do not lead, the Peacekeeper last, so that a
/// Peacekeeper of the new version never has only voters of a version before
/// the read lease (it could prove no read). A version before the lease
/// tells nothing of its promise in STATUS (no votes_in_ms).
pub fn upgrade_order(me: u64, nodes: &[Seen]) -> Result<(), String> {
    for n in nodes {
        let Some(s) = &n.status else {
            return Err(format!("node {} does not answer: upgrade only with every node there (docs/13)", n.id));
        };
        if crate::field(s, "votes_in_ms").is_some_and(|v| v != "0") {
            return Err(format!("node {} gives no votes yet (it started a moment ago): wait until nadb status shows it without \"(votes in ...)\"", n.id));
        }
    }
    let old = |n: &Seen| n.status.as_deref().is_some_and(|s| crate::field(s, "votes_in_ms").is_none());
    let leads = |n: &Seen| n.status.as_deref().and_then(|s| crate::field(s, "role")) == Some("peacekeeper");
    let Some(this) = nodes.iter().find(|n| n.id == me) else { return Ok(()) };
    if let Some(w) = nodes.iter().find(|n| !n.data && old(n) && n.id != me) {
        return Err(format!("node {} (the witness) runs a version before the read lease: upgrade it first, then the data nodes, the Peacekeeper last (docs/13)", w.id));
    }
    if leads(this) {
        if let Some(o) = nodes.iter().find(|n| n.id != me && old(n)) {
            return Err(format!("this node is the Peacekeeper, and node {} still runs a version before the read lease: upgrade the others first, this one last (docs/13)", o.id));
        }
    }
    Ok(())
}

/// One install or uninstall at a time: one whose ssh was cut off still runs,
/// and its undo has to come after it. Until this is dropped.
pub(crate) fn alone(at: &str, wait: Duration) -> Result<std::fs::File, String> {
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(at).map_err(|e| format!("{}: {}", at, e))?;
    let until = Instant::now() + wait;
    while f.try_lock().is_err() {
        if Instant::now() > until {
            return Err("another nadb install or uninstall is still at work on this machine. Nothing was changed; try again".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(f)
}

pub(crate) const LOCK: &str = "/run/nadb-install.lock";
pub(crate) const WAIT: Duration = Duration::from_secs(90);

/// The run's cluster is in use. (An undo is before this or after it, and then
/// it finds nothing or refuses.)
fn finish(m: &Machine, lock: &str, wait: Duration) -> Result<(), String> {
    let _one = alone(lock, wait)?;
    if m.run(m.run.as_deref().ok_or("--finish needs --run NAME")?) == Run::None {
        return Err("there is no such run here".into());
    }
    m.note("finished")
}

fn program() -> Result<PathBuf, String> {
    std::env::current_exe().and_then(|p| p.canonicalize()).map_err(|e| e.to_string())
}

/// Is the node's address none of this machine's?
fn far(me: &Member) -> bool {
    std::net::TcpListener::bind(format!("{}:0", me.host)).is_err()
}

/// The first of its ports that somebody else uses.
fn busy(p: &Plan) -> Option<(&'static str, String)> {
    // (An address that is not here is told apart from this.)
    ports(p).into_iter().find(|(_, at)| std::net::TcpListener::bind(at).is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse))
}

// ---------- a look at the machine ----------

#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
pub enum Light {
    Green,
    Amber,
    Red,
}

impl Light {
    pub fn word(self) -> &'static str {
        match self {
            Light::Green => "green",
            Light::Amber => "amber",
            Light::Red => "red",
        }
    }
    pub fn of(word: &str) -> Light {
        match word {
            "green" => Light::Green,
            "amber" => Light::Amber,
            _ => Light::Red,
        }
    }
}

/// What was looked at, how it is, and what to do about it.
#[derive(Clone, Debug)]
pub struct Check {
    pub what: String,
    pub light: Light,
    pub said: String,
    pub fix: String,
}

impl Check {
    pub fn new(what: &str, light: Light, said: impl Into<String>, fix: impl Into<String>) -> Check {
        Check { what: what.into(), light, said: said.into(), fix: fix.into() }
    }
    pub fn json(&self) -> J {
        obj([("what", self.what.as_str().into()), ("light", self.light.word().into()), ("said", self.said.as_str().into()), ("fix", self.fix.as_str().into())])
    }
    pub fn read(j: &J) -> Check {
        Check::new(j.text("what"), Light::of(j.text("light")), j.text("said"), j.text("fix"))
    }
    pub fn line(&self) -> String {
        format!("{:<5}  {:<9} {}{}", self.light.word(), self.what, self.said, if self.fix.is_empty() { String::new() } else { format!("\n                 -> {}", self.fix) })
    }
}

const GIB: u64 = 1 << 30;

fn disk_check(free: u64, data: bool) -> Check {
    let said = format!("{:.1} GiB free for the data", free as f64 / GIB as f64);
    let (least, good) = if data { (GIB, 10 * GIB) } else { (GIB / 4, GIB) };
    match free {
        f if f < least => Check::new("disk", Light::Red, said, "make room, or choose a folder on a larger disk (dir = ...)"),
        f if f < good => Check::new("disk", Light::Amber, said, "enough to begin; with a nearly full disk a node takes no more rows"),
        _ => Check::new("disk", Light::Green, said, ""),
    }
}

fn memory_check(have: u64, data: bool) -> Check {
    let said = format!("{:.1} GiB of memory", have as f64 / GIB as f64);
    if have < if data { GIB } else { GIB / 4 } {
        Check::new("memory", Light::Amber, said, "enough to try; a data node does better with 2 GiB or more")
    } else {
        Check::new("memory", Light::Green, said, "")
    }
}

/// `--check`: nothing is changed, and nothing but root's rights is needed.
fn look(m: &Machine, ask: &Ask, file: &str) -> Said {
    use Light::*;
    let mut c = Vec::new();
    match able("install") {
        Ok(()) => c.push(Check::new("system", Green, "Linux with systemd, as root", "")),
        Err(e) => c.push(Check::new("system", Red, e, "")),
    }
    let run = ask.run.as_deref().map_or(Run::None, |r| m.run(r));
    let there = m.at(CONF).exists() || m.at(UNIT_AT).exists();
    c.push(match (&run, m.node()) {
        (Run::Finished, _) => Check::new("node", Green, "this setup is finished here", ""),
        (Run::Started, _) => Check::new("node", Green, "begun by this setup before; it goes on", ""),
        (Run::None, Some((id, dir))) => Check::new("node", if ask.run.is_some() { Red } else { Green }, format!("node {} is on this machine, with its data in {}", id, dir), if ask.run.is_some() { "it is left alone: take another machine, or remove that node there yourself (nadb uninstall)" } else { "" }),
        (Run::None, None) if there => Check::new("node", Red, format!("something of nadb is here ({} or {}), and it is not whole", CONF, UNIT_AT), "look at it and remove it yourself"),
        _ => Check::new("node", Green, "no nadb on it yet", ""),
    });
    let p = if run == Run::Finished { None } else { Some(program().and_then(|x| plan(m, ask.id.as_deref(), file, KeyFrom::Later, &x))) };
    let mut data = true;
    match &p {
        Some(Err(e)) if c[1].light != Red => c.push(Check::new("settings", Red, e.as_str(), "")),
        Some(Ok(p)) => {
            data = p.me.kind == nadb_core::NodeKind::Data;
            if run == Run::None {
                c.push(match busy(p) {
                    Some((what, at)) => Check::new("ports", Red, format!("{} is in use", at), format!("choose another for {}, or stop what uses it", what)),
                    None => Check::new("ports", Green, format!("{} are free", ports(p).iter().filter_map(|p| p.1.rsplit(':').next()).collect::<Vec<_>>().join(", ")), ""),
                });
            }
            if far(&p.me) {
                c.push(Check::new("address", Amber, format!("{} is no address of this machine as far as it knows", p.me.host), "right behind address translation; otherwise it is the wrong one"));
            }
            if run == Run::None && m.at(PROGRAM).exists() && program().is_ok_and(|p| p != Path::new(PROGRAM)) {
                c.push(Check::new("program", Amber, format!("{} is there and is replaced", PROGRAM), ""));
            }
            // Of the folder, or the nearest above it that is there.
            let dir = p.steps.iter().find_map(|s| if let Step::Folder { at, owner: Owner::Nadb, .. } = s { Some(PathBuf::from(at)) } else { None });
            let free = dir.and_then(|d| d.ancestors().find(|a| m.at(&a.to_string_lossy()).exists()).and_then(crate::room::room));
            c.push(free.map_or_else(|| Check::new("disk", Amber, "how much is free cannot be seen", ""), |f| disk_check(f.0, data)));
        }
        _ => {}
    }
    if let Some(have) = crate::limits::memory() {
        c.push(memory_check(have as u64, data));
    }
    let worst = c.iter().map(|c| c.light).fold(Green, |a, b| if b > a { b } else { a });
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let id = |f: &str| J::from(std::fs::read_to_string(f).ok().map(|t| t.trim().to_string()));
    let j = obj([
        ("ok", true.into()),
        ("light", worst.word().into()),
        ("run", match run { Run::None => "none", Run::Started => "started", Run::Finished => "finished" }.into()),
        ("key", m.at(KEY).exists().into()),
        ("now", now.into()),
        ("machine", id("/etc/machine-id")),
        ("boot", id("/proc/sys/kernel/random/boot_id")),
        ("name", id("/proc/sys/kernel/hostname")),
        ("checks", c.iter().map(Check::json).collect::<Vec<_>>().into()),
    ]);
    (c.iter().map(|c| c.line() + "\n").collect(), j)
}

pub(crate) fn kind(m: &Member) -> &'static str {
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
            // (What nadb upgrade kept.)
            let old = format!("{}{}", PROGRAM, crate::upgrade::OLD);
            if m.at(&old).exists() {
                steps.push(Step::Remove(old));
            }
        }
    }
    if data {
        let (_, dir) = m.node().ok_or_else(|| format!("{} does not say where the data is. Nothing was changed", CONF))?;
        good_dir(&dir)?;
        m.no_link(&dir)?;
        if !is_data(m, &dir) {
            return Err(format!("{} does not look like the data of a node. Nothing was changed; delete it yourself if you are sure", dir));
        }
        steps.push(Step::RemoveAll(dir.clone()));
        steps.extend([KEY, CONF].map(|f| Step::Remove(f.into())));
        for f in std::fs::read_dir(m.at(ETC)).into_iter().flatten().flatten() {
            if let Some(n) = f.file_name().to_str().filter(|n| n.starts_with("run-")) {
                steps.push(Step::Remove(format!("{}/{}", ETC, n)));
            }
        }
        steps.push(Step::RemoveFolder(ETC.into()));
        // (Only the one that was made here.)
        if m.user().is_some_and(|u| u.ends_with(&format!(":{}:{}", dir, NOLOGIN))) {
            steps.push(run_step("userdel nadb"));
        }
    }
    Ok(steps)
}

/// A line that was broken off: it is on the disk before its step begins, so
/// nothing was made for it. What stands in such a place now is not known to be
/// ours, whatever the settings say today: it is left, and named (P447).
fn cut_off(m: &Machine, all: &[(&str, bool)], i: usize) -> Result<Option<String>, String> {
    let l = all[i].0;
    let whole = |w: &str| all.iter().any(|(a, broken)| !broken && *a == w);
    if l.is_empty() {
        return Ok(None);
    }
    let begins = |word: &str| word.starts_with(l);
    let data = match l.split(' ').collect::<Vec<_>>()[..] {
        ["data", dir] => dir.is_empty() || dir.starts_with('/'),
        ["data", dir, how] => dir.starts_with('/') && ["new", "there"].iter().any(|h| h.starts_with(how)),
        _ => begins("data"),
    };
    let files: Vec<&str> = MADE.into_iter().filter(|at| begins(&format!("made {}", at))).collect();
    let there: Vec<&str> = if begins("user") {
        m.user().filter(|_| !whole("user")).map(|_| "the user nadb").into_iter().collect()
    } else if begins("service") {
        // (Its unit goes with a line of its own.)
        Some("the service nadb").filter(|_| m.at(UNIT_AT).exists() && !whole(&format!("made {}", UNIT_AT))).into_iter().collect()
    } else if data {
        // (The same command went on, and wrote it again.)
        if all[i + 1..].iter().any(|(a, broken)| !broken && a.starts_with(l)) {
            return Ok(None);
        }
        return Ok(Some(format!("The record breaks off in the middle of '{}'. Nothing had been put into that folder yet, so none was emptied; look whether an empty one that begins so is left", l)));
    } else if !files.is_empty() {
        files.into_iter().filter(|at| m.at(at).exists() && !whole(&format!("made {}", at))).collect()
    } else {
        return Err(format!("the line '{}' was broken off and is not understood. Nothing was changed", l));
    };
    Ok(Some(there.join(", ")).filter(|t| !t.is_empty()).map(|t| format!("The record breaks off in the middle of '{}'. This was left, as it does not say that the setup made it: {}. Look at it, and remove it if nobody needs it", l, t)))
}

/// Back to before the run: what it wrote down, in reverse; and what is left
/// because a line does not say it whole. Only a whole line takes anything away.
fn unrun(m: &Machine, run: &str) -> Result<(Vec<Step>, Vec<String>), String> {
    let Some(text) = m.read(&record(run)) else { return Ok(Default::default()) };
    if m.run(run) == Run::Finished {
        return Err("this setup is finished, and there may be data in its cluster. Nothing was changed. nadb uninstall --data deletes the node with its data".into());
    }
    let folder = format!("folder {}", ETC);
    let all = lines(&text);
    let (mut steps, mut left) = (Vec::new(), Vec::new());
    for (i, (l, broken)) in all.iter().enumerate().rev() {
        // (Of its own folder the first line is enough: it goes only if it is empty.)
        if *broken && !(i == 0 && folder.starts_with(l)) {
            left.extend(cut_off(m, &all, i).map_err(|e| format!("{}: {}", record(run), e))?);
            continue;
        }
        match l.split(' ').collect::<Vec<_>>()[..] {
            // (Its unit is taken away after it: without one, that is done, and
            // systemctl would fail.)
            ["service"] if m.at(UNIT_AT).exists() => steps.push(run_step("systemctl disable --now nadb")),
            ["service"] => {}
            ["made", at] if MADE.contains(&at) => {
                steps.push(Step::Remove(at.into()));
                if at == UNIT_AT {
                    steps.push(run_step("systemctl daemon-reload"));
                }
            }
            ["data", dir, how @ ("new" | "there")] => {
                good_dir(dir)?;
                m.no_link(dir)?;
                // (The line is there before the folder is: alone it does not
                // say that the data is ours. With the mark it is, also what an
                // undo that broke off has left of it.)
                if m.marked(dir, run) {
                    steps.push(Step::Empty(dir.into()));
                    if how == "new" {
                        steps.push(Step::RemoveAll(dir.into()));
                    }
                } else if !is_data(m, dir) {
                    return Err(format!("{} does not look like the data of a node any more. Nothing was changed", dir));
                } else if m.used(dir)? {
                    left.push(format!("{} was left with what is in it: it has no mark of this setup ({}). Look at it, and remove it if nobody needs it", dir, MARK));
                } else if how == "new" {
                    steps.push(Step::RemoveFolder(dir.into()));
                }
            }
            ["user"] if m.user().is_some() => steps.push(run_step("userdel nadb")),
            ["user"] | ["folder", ETC] => {}
            _ if *broken => {}
            _ => return Err(format!("{}: '{}' is not understood. Nothing was changed", record(run), l)),
        }
    }
    steps.push(Step::Remove(record(run)));
    if all.first().is_some_and(|(l, broken)| *l == folder || *broken && !l.is_empty() && folder.starts_with(l)) {
        steps.push(Step::RemoveFolder(ETC.into()));
    }
    Ok((steps, left))
}

pub fn uninstall(data: bool, undo: Option<&str>, dry: bool, sure: bool) -> Result<Said, String> {
    if !dry {
        able("uninstall")?;
    }
    let _one = if dry { None } else { Some(alone(LOCK, WAIT)?) };
    let m = here(None);
    let (steps, left) = match undo {
        Some(run) => {
            good_run(run)?;
            unrun(&m, run)?
        }
        None => (unplan(&m, data)?, Vec::new()),
    };
    let done = |text: String| {
        let text = left.iter().fold(text, |t, l| t + l + ".\n");
        Ok((text, obj([("ok", true.into()), ("steps", steps.iter().map(json_of).collect::<Vec<_>>().into()), ("left", left.iter().map(|l| J::from(l.as_str())).collect::<Vec<_>>().into())])))
    };
    if dry {
        return done(format!("This would be done; nothing was changed:\n\n{}", told(&steps)));
    }
    if steps.is_empty() {
        return done("Nothing of that setup is on this machine.\n".into());
    }
    if (data || undo.is_some()) && !sure {
        println!("This deletes {} of this machine for good:\n\n{}\n{}Type yes to go on:", m.node().map_or("what is left".into(), |n| format!("node {}", n.0)), told(&steps), if data { "The other nodes keep their copies. If there are none, back up first (nadb backup --to DIR).\n" } else { "" });
        let mut said = String::new();
        std::io::stdin().read_line(&mut said).map_err(|e| e.to_string())?;
        if said.trim() != "yes" {
            return Err("nothing was changed".into());
        }
    }
    m.carry_out(&steps)?;
    done(match m.node() {
        Some((id, dir)) => format!("The service is gone. The data of node {} stays in {}, its settings and the cluster key in {}: nadb install goes on with them, nadb uninstall --data deletes them.\n", id, dir, ETC),
        None if !left.is_empty() => "What the record says this setup made is gone.\n".into(),
        None => "Nothing of nadb is left on this machine.\n".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_at_a_time() {
        let at = std::env::temp_dir().join(format!("nadb-install-lock-{}", std::process::id()));
        let at = at.to_str().unwrap();
        let one = alone(at, Duration::ZERO).unwrap();
        assert!(alone(at, Duration::from_millis(60)).unwrap_err().contains("still at work"));
        drop(one);
        assert!(alone(at, Duration::ZERO).is_ok());
        std::fs::remove_file(at).unwrap();
    }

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
            let b = Box_ { m: Machine { root: dir.join("root"), real: false, run: None }, dir };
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
            plan(&self.m, Some(id), &self.p("shared.conf"), KeyFrom::File(Some(&self.p(key))), &self.dir.join("nadb"))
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
    fn an_upgrade_goes_witness_first_peacekeeper_last_and_with_all_there() {
        let st = |role: &str, new: bool| Some(format!("{{\"ok\":true,\"role\":\"{}\"{}}}", role, if new { ",\"votes_in_ms\":0" } else { "" }));
        let c = |a: Option<String>, b: Option<String>, w: Option<String>| vec![Seen { id: 0, data: true, status: a }, Seen { id: 1, data: true, status: b }, Seen { id: 2, data: false, status: w }];
        let all_old = c(st("peacekeeper", false), st("follower", false), st("witness", false));
        assert!(upgrade_order(2, &all_old).is_ok());
        assert!(upgrade_order(1, &all_old).unwrap_err().contains("witness"));
        assert!(upgrade_order(0, &all_old).unwrap_err().contains("witness"));
        let w_new = c(st("peacekeeper", false), st("follower", false), st("witness", true));
        assert!(upgrade_order(1, &w_new).is_ok());
        assert!(upgrade_order(0, &w_new).unwrap_err().contains("Peacekeeper"));
        let last = c(st("peacekeeper", false), st("follower", true), st("witness", true));
        assert!(upgrade_order(0, &last).is_ok());
        assert!(upgrade_order(0, &c(st("peacekeeper", true), None, st("witness", true))).unwrap_err().contains("node 1 does not answer"));
        let waiting = c(st("peacekeeper", true), Some("{\"ok\":true,\"role\":\"follower\",\"votes_in_ms\":21000}".into()), st("witness", true));
        assert!(upgrade_order(2, &waiting).unwrap_err().contains("node 1 gives no votes"));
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
        let p = plan(&b.m, Some("1"), &b.p("shared.conf"), KeyFrom::File(Some(&b.p("k"))), Path::new(PACKAGED)).unwrap();
        assert!(told(&p.steps).contains("ExecStart=/usr/bin/nadb") && !told(&p.steps).contains("a copy of"));
    }

    #[test]
    fn a_new_cluster_is_said_by_a_file() {
        let b = Box_::new("found");
        let mut p = b.plan("1", "k").unwrap();
        p.found(&b.m, DATA);
        b.m.carry_out(&p.steps).unwrap();
        let at = b.m.at(DATA).join(crate::rebuild::FOUND);
        assert!(at.exists());
        // Until the first start the folder counts as empty.
        assert!(!b.m.used(DATA).unwrap());
        let mut p = b.plan("1", "k").unwrap();
        p.found(&b.m, DATA);
        assert!(p.steps.iter().all(|s| !matches!(s, Step::File { there: false, .. })), "{}", told(&p.steps));
        std::fs::write(b.m.at(DATA).join("hardstate"), "x").unwrap();
        assert!(b.m.used(DATA).unwrap());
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
        let own = |b: &Box_| plan(&b.m, None, b.m.at(CONF).to_str().unwrap(), KeyFrom::File(Some(&b.p("k"))), &b.dir.join("nadb")).unwrap();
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
    fn a_link_on_the_way_to_the_data_is_refused() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let b = Box_::new("link");
        let theirs = b.dir.join("theirs");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(b.m.at("/srv")).unwrap();
        symlink(&theirs, b.m.at("/srv/nadb")).unwrap();
        for dir in ["/srv/nadb", "/srv/nadb/data"] {
            b.conf(&format!("dir = {}\n", dir));
            assert!(no(b.plan("0", "k")).contains("/srv/nadb is a link"));
        }
        // Made between the look and the work.
        std::fs::remove_file(b.m.at("/srv/nadb")).unwrap();
        b.conf("dir = /srv/nadb\n");
        let p = b.plan("0", "k").unwrap();
        symlink(&theirs, b.m.at("/srv/nadb")).unwrap();
        assert!(b.m.carry_out(&p.steps).unwrap_err().contains("is a link"));
        assert_eq!(theirs.metadata().unwrap().permissions().mode() & 0o777, 0o755);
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
        assert!(no(plan(&b.m, Some("0"), &b.p("shared.conf"), KeyFrom::File(None), &b.dir)).contains("nadb key new"));
        assert!(no(plan(&b.m, None, &b.p("shared.conf"), KeyFrom::File(None), &b.dir)).contains("--id"));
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

    #[test]
    fn a_run_is_undone_and_nothing_else() {
        let mut b = Box_::new("run");
        b.m.run = Some("r1".into());
        // A disk was mounted there already.
        std::fs::create_dir_all(b.m.at("/var/lib/nadb/lost+found")).unwrap();
        let steps = b.plan("0", "k").unwrap().steps;
        assert_eq!(b.m.run("r1"), Run::None);
        // Broken off at every step: undone, and carried on.
        for n in 0..=steps.len() {
            b.m.carry_out(&steps[..n]).unwrap();
            let undo = unrun(&b.m, "r1").unwrap().0;
            b.m.carry_out(&undo).unwrap();
            for f in [ETC, UNIT_AT, PROGRAM] {
                assert!(!b.m.at(f).exists(), "{} after {} steps", f, n);
            }
            assert!(b.m.at("/var/lib/nadb/lost+found").exists());
        }
        b.m.carry_out(&steps).unwrap();
        std::fs::create_dir_all(b.m.at("/var/lib/nadb/wal")).unwrap();
        // The same run goes on; the record does not change its mind.
        let was = b.m.read(&record("r1")).unwrap();
        b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
        assert_eq!(b.m.read(&record("r1")).unwrap(), was);
        assert!(was.contains("data /var/lib/nadb there") && was.starts_with("folder /etc/nadb\nuser\n"), "{}", was);
        // Another run leaves the machine alone.
        b.m.run = Some("r2".into());
        assert!(no(b.plan("0", "k")).contains("did not make"));
        assert!(unrun(&b.m, "r2").unwrap().0.is_empty());
        // Once in use it is not undone.
        b.m.run = Some("r1".into());
        b.m.note("finished").unwrap();
        assert!(unrun(&b.m, "r1").err().unwrap().contains("finished"));
        assert!(no(b.plan("0", "k")).contains("finished"));
        b.m.carry_out(&unplan(&b.m, true).unwrap()).unwrap();
        assert!(!b.m.at(ETC).exists());
        for bad in ["", "../x", "a b", "a/b"] {
            assert!(good_run(bad).is_err());
        }
    }

    /// The line of a step cut at every place, with the step done and not, and
    /// then undone at once or after the same command has gone on.
    #[test]
    fn a_line_that_was_broken_off_is_not_forgotten() {
        const USER: &str = "nadb:x:990:990::/var/lib/nadb:/usr/sbin/nologin\n";
        let mut b = Box_::new("cut");
        b.m.run = Some("r".into());
        let steps = b.plan("0", "k").unwrap().steps;
        let at = b.m.at(&record("r"));
        let made = |b: &Box_, s: &[Step]| {
            b.m.carry_out(s).unwrap();
            if !s.is_empty() {
                std::fs::write(b.m.at("/etc/passwd"), USER).unwrap();
            }
            if b.m.at(DATA).exists() {
                std::fs::create_dir_all(b.m.at("/var/lib/nadb/wal")).unwrap();
            }
        };
        // Another node's folder that begins alike, and settings that name it by then.
        const OTHER: &str = "/var/lib/nadb-other";
        let mut cuts = 0;
        for n in 1..=steps.len() {
            let fresh = |upto: usize| {
                let _ = std::fs::remove_dir_all(b.m.at("/"));
                std::fs::create_dir_all(b.m.at("/etc")).unwrap();
                std::fs::write(b.m.at("/etc/passwd"), "").unwrap();
                std::fs::create_dir_all(b.m.at(OTHER).join("store")).unwrap();
                std::fs::write(b.m.at(OTHER).join("wal"), "theirs").unwrap();
                made(&b, &steps[..upto]);
                b.m.read(&record("r")).unwrap_or_default()
            };
            let before = fresh(n - 1);
            let whole = fresh(n);
            for cut in before.len() + 1..whole.len() {
                if whole.as_bytes()[cut - 1] == b'\n' {
                    continue;
                }
                for way in 0..8 {
                    let (done, on, changed) = (way & 1 > 0, way & 2 > 0, way & 4 > 0);
                    // (In the folder's line: the step has none yet, so it is not done.)
                    if done && !whole[..cut].contains('\n') {
                        continue;
                    }
                    if fresh(if done { n } else { n - 1 }).is_empty() {
                        std::fs::create_dir_all(b.m.at(ETC)).unwrap();
                    }
                    std::fs::write(&at, &whole[..cut]).unwrap();
                    if on {
                        made(&b, &steps);
                    }
                    if changed && b.m.at(CONF).exists() {
                        std::fs::write(b.m.at(CONF), format!("{}\nid = 0\ndir = {}\n", HEAD, OTHER)).unwrap();
                    }
                    let what = format!("{:?} step {} done {} went on {} changed {}", &whole[..cut], n, done, on, changed);
                    cuts += 1;
                    let (undo, left) = unrun(&b.m, "r").unwrap_or_else(|e| panic!("{}: {}", what, e));
                    let left = left.join("\n");
                    b.m.carry_out(&undo).unwrap();
                    assert_eq!(std::fs::read_to_string(b.m.at(OTHER).join("wal")).unwrap(), "theirs", "{}", what);
                    assert!(b.m.at(OTHER).join("store").exists() && !at.exists(), "{}", what);
                    // All is gone; but a thing without a whole line stays and is named.
                    // (That takes a disk that lost what it had confirmed.)
                    for f in MADE {
                        let there = b.m.at(f).exists();
                        assert!(!there || done && left.contains(f), "{}: {} {}", what, f, left);
                    }
                    let c = commands(&undo);
                    let count = |w: &str| c.iter().filter(|c| c.contains(w)).count();
                    let user = b.m.user().is_some();
                    assert_eq!(count("userdel") + left.contains("the user nadb") as usize, user as usize, "{}: {}", what, left);
                    assert!(done || !left.contains("the user nadb"), "{}", what);
                    if b.m.used(DATA).unwrap() {
                        assert!(done && !on && left.contains("in the middle of 'd"), "{}: {}", what, left);
                    }
                    assert!(!on || count("disable") == 1, "{}: {:?}", what, c);
                }
            }
        }
        assert!(cuts > 1200, "{}", cuts);
        // The beginning of "finished": its cluster ran.
        let whole = {
            std::fs::create_dir_all(b.m.at(ETC)).unwrap();
            let _ = std::fs::remove_file(&at);
            b.m.note("user").unwrap();
            b.m.read(&record("r")).unwrap()
        };
        for word in ["f", "finis", "finished"] {
            std::fs::write(&at, format!("{}{}", whole, word)).unwrap();
            assert_eq!(b.m.run("r"), Run::Finished);
            b.m.note("finished").unwrap();
            assert_eq!(b.m.read(&record("r")).unwrap(), format!("{}{}~\nfinished\n", whole, word));
            assert!(unrun(&b.m, "r").is_err());
        }
        std::fs::write(&at, "user\nwhat").unwrap();
        assert!(unrun(&b.m, "r").err().unwrap().contains("not understood"));
    }

    /// The reviewer's order: the record cut within the folder's name, and the
    /// settings changed to another one that begins alike.
    #[test]
    fn a_broken_line_empties_no_folder() {
        let mut b = Box_::new("like");
        b.m.run = Some("r".into());
        b.conf("dir = /var/lib/nadb-one\n");
        let steps = b.plan("0", "k").unwrap().steps;
        b.m.carry_out(&steps).unwrap();
        let (at, two) = (b.m.at(&record("r")), b.m.at("/var/lib/nadb-two"));
        let text = b.m.read(&record("r")).unwrap();
        let cut = text.find("data /var/lib/nadb-").unwrap() + "data /var/lib/nadb-".len();
        std::fs::write(&at, &text[..cut]).unwrap();
        for f in ["wal", "store"] {
            std::fs::create_dir_all(two.join(f)).unwrap();
            std::fs::write(two.join(f).join("x"), "theirs").unwrap();
        }
        std::fs::write(b.m.at(CONF), format!("{}\nid = 0\ndir = /var/lib/nadb-two\n", HEAD)).unwrap();
        let (undo, left) = unrun(&b.m, "r").unwrap();
        assert!(!undo.iter().any(|s| matches!(s, Step::Empty(_) | Step::RemoveAll(_))));
        assert!(left.len() == 1 && left[0].contains("'data /var/lib/nadb-'") && left[0].contains("none was emptied"), "{:?}", left);
        b.m.carry_out(&undo).unwrap();
        for f in ["wal", "store"] {
            assert_eq!(std::fs::read_to_string(two.join(f).join("x")).unwrap(), "theirs");
        }
        assert!(!at.exists() && !b.m.at(CONF).exists());
    }

    /// The line is cut at its last character, before its end and after it, and
    /// its step never ran: what is in the folder was there before.
    #[test]
    fn a_line_without_its_step_empties_no_folder() {
        for (new, name) in [(true, "new"), (false, "there")] {
            let mut b = Box_::new(&format!("gap-{}", name));
            b.m.run = Some("r".into());
            let theirs = b.m.at(DATA);
            if !new {
                std::fs::create_dir_all(&theirs).unwrap();
            }
            let steps = b.plan("0", "k").unwrap().steps;
            let n = steps.iter().position(|s| matches!(s, Step::Folder { owner: Owner::Nadb, .. })).unwrap();
            for (cut, whole) in [(2, false), (1, false), (0, true)] {
                let _ = std::fs::remove_dir_all(b.m.at(ETC));
                b.m.carry_out(&steps[..n]).unwrap();
                let at = b.m.at(&record("r"));
                b.m.note(&b.m.makes(&steps[n]).unwrap()).unwrap();
                let text = b.m.read(&record("r")).unwrap();
                assert!(text.ends_with(&format!("data {} {}\n", DATA, name)), "{}", text);
                std::fs::write(&at, &text[..text.len() - cut]).unwrap();
                for f in ["wal", "store"] {
                    std::fs::create_dir_all(theirs.join(f)).unwrap();
                    std::fs::write(theirs.join(f).join("x"), "theirs").unwrap();
                }
                let safe = || ["wal", "store"].iter().all(|f| std::fs::read_to_string(theirs.join(f).join("x")).is_ok_and(|t| t == "theirs"));
                // Going on: refused, or (the line is whole) without a mark.
                assert_eq!(b.plan("0", "k").is_ok(), whole);
                if whole {
                    b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
                    assert!(!b.m.marked(DATA, "r"));
                }
                let (undo, left) = unrun(&b.m, "r").unwrap();
                b.m.carry_out(&undo).unwrap();
                assert!(safe() && !at.exists() && !b.m.at(CONF).exists(), "{} {}", name, cut);
                assert!(left.len() == 1 && left[0].contains(if whole { "no mark" } else { "breaks off" }), "{:?}", left);
                std::fs::remove_dir_all(&theirs).unwrap();
                if !new {
                    std::fs::create_dir_all(&theirs).unwrap();
                }
            }
        }
    }

    /// An undo is killed after each of its steps, and at several places while
    /// it empties the folder: the next one ends it.
    #[test]
    fn an_undo_that_was_killed_goes_on() {
        for new in [true, false] {
            let mut b = Box_::new(if new { "kill-new" } else { "kill-there" });
            b.m.run = Some("r".into());
            let data = b.m.at(DATA);
            let next = b.m.at("/var/lib/nadb-other");
            std::fs::create_dir_all(next.join("wal")).unwrap();
            std::fs::write(next.join("wal/x"), "theirs").unwrap();
            const IN: [&str; 4] = ["wal", "store", "hardstate", "more"];
            // How many steps were done, and how much of the folder was emptied then.
            for (upto, emptied) in (0..12).map(|n| (Some(n), 0)).chain((0..=IN.len()).map(|e| (None, e))) {
                if !new {
                    std::fs::create_dir_all(&data).unwrap();
                }
                b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
                for f in IN {
                    std::fs::create_dir_all(data.join(f)).unwrap();
                    std::fs::write(data.join(f).join("x"), "ours").unwrap();
                }
                let first = unrun(&b.m, "r").unwrap().0;
                let empty = first.iter().position(|s| matches!(s, Step::Empty(_))).unwrap();
                let m = Machine { root: b.m.root.clone(), real: false, run: None };
                m.carry_out(&first[..upto.unwrap_or(empty).min(first.len())]).unwrap();
                IN[..emptied].iter().for_each(|f| std::fs::remove_dir_all(data.join(f)).unwrap());
                let what = format!("new {} after {:?} steps, {} emptied", new, upto, emptied);
                let (unit, recorded) = (b.m.at(UNIT_AT).exists(), b.m.at(&record("r")).exists());
                let (undo, left) = unrun(&b.m, "r").unwrap_or_else(|e| panic!("{}: {}", what, e));
                assert!(left.is_empty(), "{}: {:?}", what, left);
                assert_eq!(commands(&undo).iter().any(|c| c.contains("disable")), unit, "{}", what);
                m.carry_out(&undo).unwrap();
                assert!(MADE.iter().all(|f| !b.m.at(f).exists()) && !b.m.at(&record("r")).exists(), "{}", what);
                // (Killed between the record and its folder: that one stays, empty.)
                assert!(!b.m.at(ETC).exists() || !recorded && std::fs::remove_dir(b.m.at(ETC)).is_ok(), "{}", what);
                assert_eq!(data.exists(), !new, "{}", what);
                assert!(new || std::fs::read_dir(&data).unwrap().next().is_none(), "{}", what);
                assert_eq!(std::fs::read_to_string(next.join("wal/x")).unwrap(), "theirs");
            }
        }
    }

    #[test]
    fn the_mark_of_a_run() {
        use std::os::unix::fs::symlink;
        let mut b = Box_::new("marked");
        let steps = b.plan("0", "k").unwrap().steps;
        b.m.carry_out(&steps).unwrap();
        assert!(!b.m.at(DATA).join(MARK).exists());
        b = Box_::new("marked-run");
        b.m.run = Some("r".into());
        // Not through a link, and one of another run is replaced.
        std::fs::create_dir_all(b.m.at(DATA)).unwrap();
        std::fs::write(b.dir.join("other"), "mine").unwrap();
        symlink(b.dir.join("other"), b.m.at(DATA).join(MARK)).unwrap();
        b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
        assert_eq!(std::fs::read_to_string(b.dir.join("other")).unwrap(), "mine");
        assert!(b.m.marked(DATA, "r") && !b.m.marked(DATA, "q") && !b.m.used(DATA).unwrap());
        // It stays when the run goes on, and undo takes it too.
        std::fs::create_dir_all(b.m.at(DATA).join("wal")).unwrap();
        b.m.carry_out(&b.plan("0", "k").unwrap().steps).unwrap();
        assert!(b.m.marked(DATA, "r"));
        let (undo, left) = unrun(&b.m, "r").unwrap();
        b.m.carry_out(&undo).unwrap();
        assert!(left.is_empty() && std::fs::read_dir(b.m.at(DATA)).unwrap().next().is_none());
        // Files: no line for one that is there, not even for a link to nowhere.
        symlink("nowhere", b.m.at(UNIT_AT)).unwrap();
        for f in [PROGRAM, CONF, KEY] {
            std::fs::create_dir_all(b.m.at(f).parent().unwrap()).unwrap();
            std::fs::write(b.m.at(f), "theirs").unwrap();
        }
        assert!(steps.iter().filter(|s| matches!(s, Step::File { .. })).all(|s| b.m.makes(s).is_none()));
    }

    /// The line comes before the folder: without it nothing is touched.
    #[test]
    fn no_folder_without_its_line() {
        let mut b = Box_::new("line-first");
        b.m.run = Some("r".into());
        let steps = b.plan("0", "k").unwrap().steps;
        std::fs::create_dir_all(b.m.at(&record("r"))).unwrap();
        for s in &steps {
            assert!(b.m.makes(s).is_none() || b.m.carry_out(std::slice::from_ref(s)).is_err());
        }
        assert!(!b.m.at(DATA).exists() && MADE.iter().all(|f| !b.m.at(f).exists()));
    }

    #[test]
    fn the_mark_waits_for_its_turn() {
        let mut b = Box_::new("mark");
        let lock = b.p("lock");
        assert!(finish(&b.m, &lock, Duration::ZERO).is_err());
        b.m.run = Some("r".into());
        b.m.note("user").unwrap();
        // An undo is at work: not marked, and said.
        let one = alone(&lock, Duration::ZERO).unwrap();
        assert!(finish(&b.m, &lock, Duration::from_millis(60)).unwrap_err().contains("still at work"));
        assert_eq!(b.m.run("r"), Run::Started);
        // It ends in time, and has taken the run away.
        let undo = std::thread::spawn({
            let at = b.m.at(&record("r"));
            move || {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::remove_file(at).unwrap();
                drop(one);
            }
        });
        assert!(finish(&b.m, &lock, Duration::from_secs(20)).unwrap_err().contains("no such run"));
        undo.join().unwrap();
        assert!(!b.m.at(&record("r")).exists());
        b.m.note("user").unwrap();
        finish(&b.m, &lock, Duration::ZERO).unwrap();
        assert_eq!(b.m.run("r"), Run::Finished);
    }

    #[test]
    fn a_record_that_was_tampered_with_deletes_nothing() {
        let mut b = Box_::new("rec");
        b.m.run = Some("r".into());
        for l in ["made /etc/passwd", "data /home/a new", "data /etc/x new", "rm all"] {
            let _ = std::fs::remove_dir_all(b.m.at(ETC));
            b.m.note(l).unwrap();
            assert!(unrun(&b.m, "r").is_err(), "{}", l);
        }
    }

    #[test]
    fn a_plan_without_the_key_and_as_json() {
        let b = Box_::new("json");
        b.conf("ssh.0 = root@db1\n");
        let p = plan(&b.m, Some("0"), &b.p("shared.conf"), KeyFrom::Later, &b.dir.join("nadb")).unwrap();
        let j = J::from(p.steps.iter().map(json_of).collect::<Vec<_>>());
        assert_eq!(J::parse(&j.to_string()), Some(j.clone()));
        let J::List(l) = &j else { unreachable!() };
        let conf = l.iter().find(|s| s.text("at") == CONF).unwrap();
        assert!(conf.text("text").contains("node.2 = witness") && !conf.text("text").contains("db1"));
        let with = J::from(b.plan("0", "k").unwrap().steps.iter().map(json_of).collect::<Vec<_>>()).to_string();
        assert!(!with.contains("abab"));
    }

    #[test]
    fn lights() {
        assert_eq!([GIB / 2, 5 * GIB, 50 * GIB].map(|f| disk_check(f, true).light), [Light::Red, Light::Amber, Light::Green]);
        assert_eq!(disk_check(2 * GIB, false).light, Light::Green);
        assert_eq!(memory_check(GIB / 2, true).light, Light::Amber);
        let c = disk_check(GIB, true);
        assert_eq!(Check::read(&c.json()).line(), c.line());
    }
}
