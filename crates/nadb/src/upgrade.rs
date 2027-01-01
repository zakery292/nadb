//! `nadb upgrade` (and `nadb --upgrade`): the node of this machine on the
//! newest release, or on the one that is named. Its data stays where it is:
//! this command reads names, sizes and times in that folder and writes nothing
//! there. It runs only when a person starts it, and the only one it calls,
//! apart from the cluster's own nodes, is where the releases are.
//!
//! The order of the nodes is the one of `nadb install` (docs/13, section 4),
//! made strict: at any moment it is one node's turn and no other's, so that two
//! people at two machines cannot stop two nodes.
//!
//! If the new program does not come up, the old one is put back. That is done
//! only if the old one can read the data for sure: nothing in the folder was
//! changed, or both programs write the same format (`data_format`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{IsTerminal, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nadb_core::NodeKind;

use crate::cluster::Member;
use crate::fetch::Web;
use crate::install::{alone, kind, upgrade_order, Seen, LOCK, WAIT};
use crate::{conf, field, order};

pub(crate) const RELEASES: &str = "https://github.com/zakery292/nadb/releases";
/// Behind the name of the program: the one before the upgrade.
pub const OLD: &str = ".old";
const MIB: u64 = 1 << 20;
/// A program is 22 MB; twice that and its package, with room to spare.
const ROOM: u64 = 200 * MIB;
const MOST: u64 = 300 * MIB;
/// How long a node may take to start, and to catch up and vote.
const START: Duration = Duration::from_secs(600);
/// So often may the service start the new program anew before that counts as "does not come up".
const TRIES: u64 = 3;

/// What this nadb writes to its disk and its log. RAISE IT with every change
/// after which an older nadb could not read, or would misread, what a newer one
/// wrote: a record of the log, the votes, a value in a table or in the catalog,
/// an entry that goes to the other nodes. (The formats of the tables and of the MANIFEST and
/// the order of texts have marks of their own and are added by themselves.)
/// `nadb upgrade` goes back to an old program on data that the new one has
/// written to only if this is the same in both.
const WRITES: u32 = 1;

pub fn data_format() -> String {
    let [manifest, table] = nadb_store::formats();
    format!("{} {} {} order {}", WRITES, manifest, table, order::OURS)
}

/// What 0.1.2 writes; it cannot say so itself. (Compared in the source, 31 December 2026.)
const OF_0_1_2: &str = "1 NADBMAN3 NADBSST2 order 1";

pub struct Service {
    pub name: String,
    /// Of this user (`systemctl --user`), not of the machine.
    pub user: bool,
}

pub struct Ask {
    pub check: bool,
    /// Nobody looks: no bar at the end.
    pub yes: bool,
    pub version: Option<String>,
    pub file: Option<String>,
    pub from: Option<String>,
    pub service: Service,
}

/// For a person to read as it goes. (A terminal that is gone stops nothing.)
macro_rules! tell {
    ($($t:tt)*) => {{
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, $($t)*).and_then(|_| o.flush());
    }};
}

// ---------- versions ----------

/// `1.2.3`, or `1.2.3-rc.1`, which comes before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    n: [u64; 3],
    pre: String,
}

impl Version {
    /// (It becomes a part of addresses and file names: nothing but this.)
    pub(crate) fn read(s: &str) -> Option<Version> {
        let (n, pre) = s.split_once('-').map_or((s, ""), |(n, p)| (n, p));
        if s.contains('-') && pre.is_empty() || s.len() > 40 || !pre.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') {
            return None;
        }
        let mut it = n.split('.').map(|p| p.parse().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit())));
        let n = [it.next()??, it.next()??, it.next()??];
        it.next().is_none().then(|| Version { n, pre: pre.into() })
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Version) -> std::cmp::Ordering {
        // (Parts that are numbers by their value, and before words.)
        let parts = |p: &str| p.split('.').map(|x| x.parse::<u64>().map_or((1, 0, x.to_string()), |n| (0, n, String::new()))).collect::<Vec<_>>();
        self.n.cmp(&o.n).then_with(|| self.pre.is_empty().cmp(&o.pre.is_empty())).then_with(|| parts(&self.pre).cmp(&parts(&o.pre)))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Version) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let [a, b, c] = self.n;
        write!(f, "{}.{}.{}{}{}", a, b, c, if self.pre.is_empty() { "" } else { "-" }, self.pre)
    }
}

/// Up to this one a node does not say which version it runs.
fn silent(v: &Version) -> bool {
    *v <= Version { n: [0, 1, 2], pre: String::new() }
}

/// What a program says of itself.
#[derive(Debug, PartialEq)]
struct About {
    version: Version,
    arch: String,
    /// None: it is of a version that does not say it.
    data: Option<String>,
}

fn about(said: &str) -> Option<About> {
    let mut l = said.lines();
    let (v, arch) = l.next()?.strip_prefix("nadb ")?.split_once(" (")?;
    let version = Version::read(v)?;
    let own = l.next().and_then(|l| l.strip_prefix("data ")).map(String::from);
    let data = own.or_else(|| (v == "0.1.2").then(|| OF_0_1_2.into()));
    Some(About { version, arch: arch.strip_suffix(')')?.into(), data })
}

fn ask_program(p: &Path) -> Result<About, String> {
    let out = Command::new(p).args(["version", "--data"]).output().map_err(|e| format!("{}: {}", p.display(), e))?;
    let said = String::from_utf8_lossy(&out.stdout);
    about(&said).filter(|_| out.status.success()).ok_or_else(|| format!("{} does not say its version: {}", p.display(), format!("{}{}", said, String::from_utf8_lossy(&out.stderr)).trim()))
}

// ---------- the order ----------

fn runs(n: &Seen) -> Option<Version> {
    Version::read(field(n.status.as_deref()?, "version")?)
}

fn role(n: &Seen) -> &str {
    n.status.as_deref().and_then(|s| field(s, "role")).unwrap_or("DOWN")
}

fn number(n: &Seen, what: &str) -> u64 {
    n.status.as_deref().and_then(|s| field(s, what)?.parse().ok()).unwrap_or(0)
}

/// The nodes that do not run `to` yet, as they are to go: the witnesses, the
/// data nodes, whoever leads last.
fn queue(nodes: &[Seen], to: &Version) -> Vec<u64> {
    order(nodes, Some(to))
}

// Without a release number, show the order for a release newer than
// everything running now. This never looks for or fetches a release.
fn order(nodes: &[Seen], to: Option<&Version>) -> Vec<u64> {
    let mut q: Vec<&Seen> = nodes.iter().filter(|n| to.is_none_or(|t| runs(n).is_none_or(|v| v < *t))).collect();
    q.sort_by_key(|n| (role(n) == "peacekeeper", n.data, n.id));
    q.iter().map(|n| n.id).collect()
}

fn named(n: &Seen) -> String {
    let what = match (n.data, role(n)) {
        (_, "peacekeeper") => ", the Peacekeeper",
        (false, _) => ", the witness",
        _ => "",
    };
    format!("node {}{}", n.id, what)
}

/// Is the whole cluster well, so that one node can be missed for a moment?
fn well(nodes: &[Seen]) -> Result<(), String> {
    if let Some(n) = nodes.iter().find(|n| n.status.is_none()) {
        return Err(format!("node {} does not answer. A node is upgraded only while all are there: start it, and wait until nadb status shows it", n.id));
    }
    for n in nodes {
        if number(n, "votes_in_ms") > 0 {
            return Err(format!("node {} started a moment ago and gives no votes for another {:.0} s. Try again then", n.id, (number(n, "votes_in_ms") as f64 / 1000.0).ceil()));
        }
        if !["peacekeeper", "follower", "witness"].contains(&role(n)) {
            return Err(format!("node {} is not ready ({}). Try again once nadb status shows it as follower or witness", n.id, role(n)));
        }
    }
    let leads: Vec<u64> = nodes.iter().filter(|n| role(n) == "peacekeeper").map(|n| n.id).collect();
    let [lead] = leads[..] else { return Err("no node leads the cluster at this moment, or two say so. Try again in some seconds; if it stays so, look at nadb status".into()) };
    match nodes.iter().find(|n| number(n, "leader") != lead || n.status.as_deref().is_some_and(|s| field(s, "leader") == Some("null"))) {
        Some(n) => Err(format!("node {} does not follow node {}, which leads. Try again in some seconds", n.id, lead)),
        None => Ok(()),
    }
}

/// The first that lacks something of what was confirmed up to `commit`.
fn behind(nodes: &[Seen], commit: u64) -> Option<&Seen> {
    nodes.iter().find(|n| number(n, "flushed") < commit || n.data && number(n, "applied") < commit)
}

/// Is it node `me`'s turn?
fn turn(me: u64, nodes: &[Seen], to: &Version) -> Result<(), String> {
    check_turn(me, nodes, &queue(nodes, to))
}

fn check_turn(me: u64, nodes: &[Seen], pending: &[u64]) -> Result<(), String> {
    well(nodes)?;
    upgrade_order(me, nodes)?;
    match pending.first() {
        Some(first) if *first != me => {
            let n = nodes.iter().find(|n| n.id == *first).expect("one of them");
            Err(format!("it is not this node's turn: first {}. Run the same command on its machine, then come back", named(n)))
        }
        _ => Ok(()),
    }
}

fn confirmed(nodes: &[Seen]) -> u64 {
    nodes.iter().map(|n| number(n, "commit")).max().unwrap_or(0)
}

fn data_reserve(least: u64) -> u64 {
    least.max(64 * MIB)
}

/// Snapshot only. The command may wait for catch-up and must re-check
/// everything, including local files, before making any change.
pub(crate) fn checklist(nodes: &[Seen], target: Option<&str>) -> crate::json::J {
    use crate::json::obj;
    let to = target.and_then(Version::read);
    let pending = order(nodes, to.as_ref());
    let check = |n: &Seen| -> Result<(), String> {
        if let Some(to) = &to {
            if silent(to) {
                return Err("Choose a newer release that can report its version.".into());
            }
        }
        check_turn(n.id, nodes, &pending)?;
        if let Some(slow) = behind(nodes, confirmed(nodes)) {
            return Err(format!("Wait for node {} to catch up with confirmed changes.", slow.id));
        }
        let least = data_reserve(number(n, "disk_least_bytes"));
        if let Some(free) = field(n.status.as_deref().unwrap_or_default(), "fs_free_bytes").and_then(|s| s.parse::<u64>().ok()) {
            if free < least {
                return Err(format!("Make room on the data disk. {} MiB free, {} MiB needed.", free / MIB, least / MIB));
            }
        }
        Ok(())
    };
    let mut sorted: Vec<_> = nodes.iter().collect();
    sorted.sort_by_key(|n| pending.iter().position(|id| *id == n.id).unwrap_or(usize::MAX));
    let rows: Vec<_> = sorted.into_iter().map(|n| {
        let (state, reason) = match pending.iter().position(|id| *id == n.id) {
            None => ("done", "Already running this version or newer.".into()),
            Some(0) => match check(n) {
                Ok(()) => ("now", "First in line.".into()),
                Err(why) => ("blocked", why),
            },
            Some(_) if role(n) == "peacekeeper" => ("wait", "Last, because it leads.".into()),
            Some(i) => ("wait", format!("After node {}.", pending[i - 1])),
        };
        obj([("node", n.id.into()), ("role", role(n).into()),
             ("ready", (state == "now").into()), ("state", state.into()), ("reason", reason.into())])
    }).collect();
    obj([("target", to.map(|v| v.to_string()).into()), ("nodes", rows.into())])
}

// ---------- files ----------

/// The name of a release's file for this processor.
fn asset(v: &Version, package: bool) -> String {
    let arch = std::env::consts::ARCH;
    if package {
        format!("nadb_{}_{}.deb", v, match arch { "x86_64" => "amd64", "aarch64" => "arm64", a => a })
    } else {
        format!("nadb-{}-linux-{}", v, arch)
    }
}

/// The name in SHA256SUMS of a file with this sum, and the sum of a file with this name.
fn sums(text: &str) -> BTreeMap<&str, &str> {
    text.lines().filter_map(|l| l.split_once(char::is_whitespace)).map(|(sum, name)| (name.trim_start().trim_start_matches('*'), sum)).filter(|(_, s)| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).collect()
}

fn sha256(p: &Path) -> Result<String, String> {
    let err = |e| format!("{}: {}", p.display(), e);
    let mut f = std::fs::File::open(p).map_err(err)?;
    let (mut c, mut b) = (ring::digest::Context::new(&ring::digest::SHA256), vec![0; 64 << 10]);
    loop {
        match f.read(&mut b).map_err(err)? {
            0 => return Ok(crate::server::hex(c.finish().as_ref())),
            n => c.update(&b[..n]),
        }
    }
}

/// A folder that only this user can look into, gone at the end.
struct Stage(PathBuf);

impl Stage {
    fn new() -> Result<Stage, String> {
        // (Not /tmp: it may be memory, or closed to programs.)
        let p = PathBuf::from(format!("/var/tmp/nadb-upgrade-{}", crate::server::hex(&crate::link::random::<8>().map_err(|e| e.to_string())?)));
        std::fs::DirBuilder::new().mode(0o700).create(&p).map_err(|e| format!("{}: {}", p.display(), e))?;
        Ok(Stage(p))
    }
    fn file(&self, name: &str) -> Result<(PathBuf, std::fs::File), String> {
        let p = self.0.join(name);
        let f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).map_err(|e| format!("{}: {}", p.display(), e))?;
        Ok((p, f))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `from` in the place of `to`, in one step: whoever starts `to` gets the
/// one or the other, whole.
fn put(from: &Path, to: &Path) -> Result<(), String> {
    let mut new = to.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    let work = || -> std::io::Result<()> {
        let _ = std::fs::remove_file(&new);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        std::io::copy(&mut std::fs::File::open(from)?, &mut f)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        f.sync_all()?;
        std::fs::rename(&new, to)?;
        std::fs::File::open(to.parent().unwrap_or(Path::new("/")))?.sync_all()
    };
    work().map_err(|e| {
        let _ = std::fs::remove_file(&new);
        format!("{}: {}", to.display(), e)
    })
}

/// Everything in a node's folder: which file it is, how long, and when it was
/// last written or changed. Two that are equal: nothing was written between.
type Print = BTreeMap<PathBuf, Vec<i64>>;

/// Links are followed, also out of the folder: a node writes through them. An
/// error for what cannot be read or judged; that counts as changed.
fn print_of(dir: &Path) -> std::io::Result<Print> {
    let what = |m: &std::fs::Metadata| vec![m.dev() as i64, m.ino() as i64, m.len() as i64, m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()];
    let (mut out, mut todo, mut been) = (Print::new(), vec![dir.to_path_buf()], std::collections::BTreeSet::new());
    while let Some(p) = todo.pop() {
        // (The link itself, and what it leads to.)
        let (own, m) = (std::fs::symlink_metadata(&p)?, std::fs::metadata(&p)?);
        out.insert(p.clone(), [what(&own), what(&m)].concat());
        if m.is_dir() {
            // (A folder that is reached twice is looked at once.)
            if been.insert((m.dev(), m.ino())) {
                for f in std::fs::read_dir(&p)? {
                    todo.push(f?.path());
                }
            }
        } else if !m.is_file() {
            return Err(std::io::Error::other(format!("{} is neither a file nor a folder", p.display())));
        }
    }
    Ok(out)
}

/// May the old program go on with this data? Why, or why not.
fn may_go_back(untouched: bool, old: Option<&str>, new: Option<&str>) -> Result<&'static str, &'static str> {
    match (untouched, old, new) {
        (true, ..) => Ok("the new program changed nothing in the data folder"),
        (_, Some(o), Some(n)) if o == n => Ok("the new program wrote to the data folder, in the same format as the old one"),
        (_, Some(_), Some(_)) => Err("the new program has already written to the data folder, in a format that the old one does not know"),
        _ => Err("the new program has already written to the data folder, and one of the two does not say in which format it writes"),
    }
}

// ---------- the service ----------

/// What `systemctl show` says.
struct Shown(BTreeMap<String, String>);

impl Shown {
    fn read(text: &str) -> Shown {
        Shown(text.lines().filter_map(|l| l.split_once('=')).map(|(n, v)| (n.into(), v.into())).collect())
    }
    fn get(&self, n: &str) -> &str {
        self.0.get(n).map_or("", String::as_str)
    }
    fn num(&self, n: &str) -> u64 {
        self.get(n).parse().unwrap_or(0)
    }
    /// The program it starts.
    fn program(&self) -> Option<PathBuf> {
        let p = self.get("ExecStart").split_once("path=")?.1.split(" ;").next()?;
        p.starts_with('/').then(|| p.into())
    }
}

impl Service {
    fn ctl(&self, args: &[&str]) -> Result<String, String> {
        let mut c = Command::new("systemctl");
        if self.user {
            c.arg("--user");
        }
        let out = c.args(args).output().map_err(|e| format!("systemctl: {}", e))?;
        if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(format!("systemctl {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())) }
    }
    fn shown(&self) -> Result<Shown, String> {
        self.ctl(&["show", &self.name, "-p", "LoadState,ActiveState,MainPID,NRestarts,ExecStart"]).map(|t| Shown::read(&t))
    }
    fn does(&self, what: &str) -> Result<(), String> {
        self.ctl(&[what, &self.name]).map(drop)
    }
    /// As a person types it.
    fn typed(&self, what: &str) -> String {
        format!("{} {} {}", if self.user { "systemctl --user" } else { "sudo systemctl" }, what, self.name)
    }
    /// What names it to this command.
    fn option(&self) -> String {
        match (self.user, self.name.as_str()) {
            (false, "nadb") => String::new(),
            (user, n) => format!(" --{}service {}", if user { "user-" } else { "" }, n),
        }
    }
    fn log(&self) -> String {
        format!("journalctl {}-u {}", if self.user { "--user " } else { "" }, self.name)
    }
    fn last_words(&self) -> String {
        let mut c = Command::new("journalctl");
        if self.user {
            c.arg("--user");
        }
        let out = c.args(["-u", &self.name, "-n", "6", "-o", "cat", "--no-pager"]).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).trim().lines().map(|l| format!("  | {}\n", l)).collect()).unwrap_or_default()
    }
}

/// The program that a process runs, opened once. A process can become another
/// one at any moment, so /proc/PID/exe is not asked again: what is checked, run
/// and kept is this one file.
struct Running(std::fs::File);

impl Running {
    fn open(pid: u64) -> std::io::Result<Running> {
        std::fs::File::open(format!("/proc/{}/exe", pid)).map(Running)
    }
    /// To run it or to copy it, by this process and those it starts: always
    /// the open file, whatever has its name by now.
    fn path(&self) -> PathBuf {
        format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&self.0)).into()
    }
}

/// The node of this machine, from the program that runs now.
struct Node {
    me: Member,
    members: Vec<Member>,
    dir: PathBuf,
    min_free: Option<u64>,
    /// What the service starts, links followed.
    program: PathBuf,
    /// The program that runs, also if its file was replaced since.
    running: Running,
    /// From a package: then its manager puts the file there.
    package: bool,
}

/// A path of the command line of a program that was started in `cwd`.
fn from(cwd: &Path, p: &str) -> String {
    cwd.join(p).to_string_lossy().into_owned()
}

/// Is what the service starts nadb itself? A script or another program that
/// starts nadb must not be replaced by it. `running`: `Running::path`.
fn its_own(named: &Path, program: &Path, running: &Path) -> Result<(), String> {
    let err = |p: &Path, e: std::io::Error| format!("{}: {}", p.display(), e);
    let (a, b) = (std::fs::metadata(program).map_err(|e| err(program, e))?, std::fs::metadata(running).map_err(|e| err(running, e))?);
    if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
        return Ok(());
    }
    // Its file was replaced while it ran (by a package, say): then the system
    // says so behind the name, and what is there now has to be a program too.
    let is = std::fs::read_link(running).map_err(|e| err(running, e))?;
    let mut gone = program.as_os_str().to_owned();
    gone.push(" (deleted)");
    let mut head = [0; 4];
    if is.as_os_str() == gone && std::fs::File::open(program).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == *b"\x7fELF" {
        return Ok(());
    }
    Err(format!("the service starts {}, and that is not the program that runs now ({}). A script or another program that starts nadb is not replaced by this command. By hand: put the new nadb in the place of the old one and restart the service, one node at a time, in the order of docs/13-setup.md, section 4a. Nothing was changed", named.display(), is.display()))
}

/// Could somebody other than root have written this file?
fn only_roots_file(p: &Path, m: &std::fs::Metadata) -> Result<(), String> {
    if m.uid() == 0 && m.mode() & 0o002 == 0 && (m.gid() == 0 || m.mode() & 0o020 == 0) {
        return Ok(());
    }
    Err(format!("{} belongs to, or can be written by, somebody other than root, so root does not run what is there. If you know it to be right: chown root {} and chmod go-w {}, then again. Nothing was changed", p.display(), p.display(), p.display()))
}

/// The same for a path without links: the file and every folder on the way.
fn only_roots(p: &Path) -> Result<(), String> {
    p.ancestors().try_for_each(|a| only_roots_file(a, &std::fs::metadata(a).map_err(|e| format!("{}: {}", a.display(), e))?))
}

/// What the node takes from its environment (`/proc/PID/environ`) where neither
/// its command line nor its settings file says it, as `main` does.
fn from_environment(args: &mut Vec<String>, environ: &[u8]) {
    for (name, option) in [("NADB_CLUSTER", "--cluster"), ("NADB_KEY_FILE", "--key-file"), ("NADB_TLS", "--tls")] {
        let value = environ.split(|b| *b == 0).find_map(|v| v.strip_prefix(name.as_bytes())?.strip_prefix(b"="));
        let Some(value) = value.filter(|_| !args.iter().any(|a| a == option)) else { continue };
        let value = String::from_utf8_lossy(value);
        let several = option == "--key-file";
        for one in value.split(|c| several && c == ',').map(|v| if several { v.trim() } else { v }).filter(|v| !v.is_empty()) {
            args.extend([option.to_string(), one.to_string()]);
        }
    }
}

fn node(s: &Service) -> Result<Node, String> {
    let shown = s.shown().map_err(|e| format!("{}. This command is for a node that runs as a systemd service. Anything else (nadb try, a container, a script of your own): replace the program and restart the nodes one by one, docs/13-setup.md, section 4a", e))?;
    if shown.get("LoadState") != "loaded" {
        return Err(format!("there is no service {} on this machine. (Of another name: --service NAME. Not a systemd service: replace the program and restart the nodes one by one, docs/13-setup.md, section 4a)", s.name));
    }
    let pid = shown.num("MainPID");
    if pid == 0 {
        return Err(format!("the service {} does not run. Start it first ({}), and wait until nadb status shows every node", s.name, s.typed("start")));
    }
    let err = |e: std::io::Error| if e.kind() == std::io::ErrorKind::PermissionDenied { "this needs root: sudo nadb upgrade (also with --check: the cluster key is readable for the service only)".into() } else { format!("process {}: {}", pid, e) };
    let running = Running::open(pid).map_err(err)?;
    let cwd = std::fs::read_link(format!("/proc/{}/cwd", pid)).map_err(err)?;
    let line = std::fs::read(format!("/proc/{}/cmdline", pid)).map_err(err)?;
    let mut args: Vec<String> = line.split(|b| *b == 0).filter(|a| !a.is_empty()).skip(1).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    if args.first().is_none_or(|a| a != "serve") {
        return Err(format!("the service {} does not run nadb serve", s.name));
    }
    if let Some(i) = args.iter().position(|a| a == "--config").filter(|i| i + 1 < args.len()) {
        args[i + 1] = from(&cwd, &args[i + 1]);
    }
    conf::into_args(&mut args).map_err(|e| if e.contains("ermission denied") { format!("{} (this needs root: sudo nadb upgrade)", e) } else { e })?;
    from_environment(&mut args, &std::fs::read(format!("/proc/{}/environ", pid)).map_err(err)?);
    let all = |n: &str| args.iter().zip(args.iter().skip(1)).filter(|x| x.0 == n).map(|x| x.1.clone()).collect::<Vec<_>>();
    let get = |n: &str| all(n).into_iter().next();
    let members = crate::cluster::parse(&get("--cluster").ok_or("the service names its nodes neither in a settings file, nor with --cluster, nor in $NADB_CLUSTER")?)?;
    let id = get("--id").unwrap_or_default();
    let me = members.iter().find(|m| m.id.to_string() == id).cloned().ok_or_else(|| format!("there is no node '{}' in its settings", id))?;
    let keys: Vec<String> = all("--key-file").iter().map(|k| from(&cwd, k)).collect();
    crate::link::set_keys(&keys)?;
    crate::link::set_members(&members);
    crate::tls::set_mode(get("--tls").as_deref())?;
    let file = shown.program().ok_or("systemctl does not say which program the service starts")?;
    let program = file.canonicalize().map_err(|e| format!("{}: {}", file.display(), e))?;
    its_own(&file, &program, &running.path())?;
    // (Both are started by this command.)
    if std::fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid() == 0 {
        only_roots(&program)?;
        only_roots_file(&program, &running.0.metadata().map_err(err)?)?;
    }
    let package = Command::new("dpkg").arg("-S").arg(&program).output().is_ok_and(|o| o.status.success());
    let dir = get("--dir").ok_or("the service names no --dir")?;
    Ok(Node { me, members, dir: from(&cwd, &dir).into(), min_free: crate::min_free(get("--min-free-mb"))?, program, running, package })
}

impl Node {
    fn id(&self) -> u64 {
        self.me.id.into()
    }

    fn look(&self) -> Vec<Seen> {
        crate::glance(&self.members, Duration::from_secs(3)).into_iter().map(|(m, r)| Seen { id: m.id.into(), data: m.kind == NodeKind::Data, status: r.ok() }).collect()
    }

    /// As `turn`, and every node has all that was confirmed when the look began.
    fn turn(&self, to: &Version) -> Result<Vec<Seen>, String> {
        let mut seen = self.look();
        turn(self.id(), &seen, to)?;
        let commit = confirmed(&seen);
        let until = Instant::now() + Duration::from_secs(20);
        while let Some(n) = behind(&seen, commit) {
            if Instant::now() > until {
                return Err(format!("node {} has not caught up (it is at {} of {}). Try again once nadb status shows it without \"behind by\"", n.id, number(n, if n.data { "applied" } else { "flushed" }), commit));
            }
            std::thread::sleep(Duration::from_millis(200));
            seen = self.look();
            well(&seen)?;
        }
        Ok(seen)
    }

    fn room(&self) -> Result<(), String> {
        for d in [self.program.parent().unwrap_or(Path::new("/")), Path::new("/var/tmp")] {
            if let Some((free, _)) = crate::room::room(d).filter(|r| r.0 < ROOM) {
                return Err(format!("{} has {} MiB free, and {} are needed for the programs. Make room first", d.display(), free / MIB, ROOM / MIB));
            }
        }
        if let Some((free, total)) = crate::room::room(&self.dir) {
            // (Where the node itself would take no more rows.)
            let least = data_reserve(self.min_free.unwrap_or((total / 20).min(1 << 30)));
            if free < least {
                return Err(format!("the disk of the data ({}) is nearly full: {} MiB free, {} are to stay free. Make room first", self.dir.display(), free / MIB, least / MIB));
            }
        }
        Ok(())
    }
}

fn host(node: &Node, id: u64) -> &str {
    node.members.iter().find(|m| u64::from(m.id) == id).map_or("?", |m| &m.host)
}

/// `mine`: what runs on this machine, as an old node does not say it.
fn table(node: &Node, seen: &[Seen], to: &Version, mine: &Version) -> String {
    let mut o = String::new();
    let q = queue(seen, to);
    for n in seen {
        let turn = match q.iter().position(|i| *i == n.id) {
            _ if silent(to) => String::new(),
            Some(i) => format!("goes {} of {}", i + 1, q.len()),
            None => "done".into(),
        };
        let runs = match (runs(n), n.status.is_some()) {
            (Some(v), _) => v.to_string(),
            _ if n.id == node.id() => mine.to_string(),
            (None, true) => "0.1.2 or older".into(),
            _ => "?".into(),
        };
        let _ = writeln!(o, "  node {:<3} {:<12} {:<15} {:<12} {}{}", n.id, role(n), runs, turn, host(node, n.id), if n.id == node.id() { "  (this machine)" } else { "" });
    }
    o
}

// ---------- the new program ----------

/// What is to be put in, looked at and tried.
struct New {
    about: About,
    /// The program itself.
    program: PathBuf,
    /// The package it is from.
    deb: Option<PathBuf>,
}

/// Is the staged file as it left the release?
fn compare(file: &Path, list: &str, name: Option<&str>, whose: &str) -> Result<String, String> {
    let is = sha256(file)?;
    let list = sums(list);
    match name {
        Some(n) => match list.get(n) {
            None => Err(format!("SHA256SUMS of that release does not name {}. Nothing was changed", n)),
            Some(s) if s.eq_ignore_ascii_case(&is) => Ok(n.into()),
            Some(s) => Err(format!("{} is damaged: its SHA-256 is {} and should be {}. Nothing was changed. Try again; if it stays so, do not use that file", n, is, s)),
        },
        // (By its sum: it may have another name by now.)
        None => list.iter().find(|(_, s)| s.eq_ignore_ascii_case(&is)).map(|(n, _)| n.to_string()).ok_or_else(|| format!("{} is damaged, or of another release than the SHA256SUMS beside it: its SHA-256 ({}) is not in there. Nothing was changed", whose, is)),
    }
}

/// Try the staged file: does it run here, and what is it?
fn try_it(stage: &Stage, file: PathBuf, deb: bool) -> Result<New, String> {
    let (program, deb) = if deb {
        let to = stage.0.join("in");
        let out = Command::new("dpkg-deb").arg("-x").arg(&file).arg(&to).output().map_err(|e| format!("dpkg-deb: {}", e))?;
        if !out.status.success() {
            return Err(format!("that is no package that dpkg can read: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        (to.join("usr/bin/nadb"), Some(file))
    } else {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        (file, None)
    };
    let about = ask_program(&program).map_err(|e| format!("the new program does not run on this machine: {}. Nothing was changed", e))?;
    if about.arch != std::env::consts::ARCH {
        return Err(format!("the new program is for {}. Nothing was changed", about.arch));
    }
    Ok(New { about, program, deb })
}

/// The file that a person brought.
fn brought(stage: &Stage, node: &Node, path: &str) -> Result<New, String> {
    let deb = path.ends_with(".deb");
    if node.package != deb {
        return Err(format!("this node's program is {} a package, so give {} with --file", if node.package { "from" } else { "not from" }, if node.package { "the .deb of the new version" } else { "the program itself, not a .deb" }));
    }
    let err = |e| format!("--file {}: {}", path, e);
    let (at, mut f) = stage.file(if deb { "nadb.deb" } else { "nadb" })?;
    std::io::copy(&mut std::fs::File::open(path).map_err(err)?, &mut f).map_err(err)?;
    drop(f);
    let beside = Path::new(path).with_file_name("SHA256SUMS");
    match std::fs::read_to_string(&beside) {
        Ok(list) => {
            let name = compare(&at, &list, None, path)?;
            tell!("{} is as in {} ({}).", path, beside.display(), name);
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{} is there and cannot be read: {}. Nothing was changed", beside.display(), e)),
        Err(_) => tell!("There is no SHA256SUMS beside {}: whether the file is whole was NOT compared.", path),
    }
    try_it(stage, at, deb)
}

/// The file of a release.
fn fetched(stage: &Stage, node: &Node, web: &Web, base: &str, v: &Version) -> Result<New, String> {
    let name = asset(v, node.package);
    let (at, mut f) = stage.file(if node.package { "nadb.deb" } else { "nadb" })?;
    let mut list = Vec::new();
    web.get(&format!("{}/download/v{}/SHA256SUMS", base, v), MIB, &mut list)?;
    let size = web.get(&format!("{}/download/v{}/{}", base, v, name), MOST, &mut f)?;
    drop(f);
    compare(&at, &String::from_utf8_lossy(&list), Some(&name), "")?;
    let new = try_it(stage, at, node.package)?;
    if new.about.version != *v {
        return Err(format!("the file of release {} says that it is {}. Nothing was changed", v, new.about.version));
    }
    tell!("Fetched {} ({:.1} MB). It is as in SHA256SUMS of that release, and runs on this machine.", name, size as f64 / 1e6);
    Ok(new)
}

pub(crate) fn newest(web: &Web, base: &str) -> Result<Version, String> {
    let to = web.leads_to(&format!("{}/latest", base)).map_err(|e| format!("which release is the newest cannot be seen: {}. (Without internet: fetch the file elsewhere and give it with --file)", e))?;
    to.rsplit_once("/tag/v").and_then(|(_, v)| Version::read(v)).ok_or_else(|| format!("{}/latest leads to {}, which names no version", base, to))
}

// ---------- the work ----------

pub fn run(ask: &Ask) -> Result<(), String> {
    if let Some(node) = upgrade(ask)? {
        // (The lock is free and the fetched file gone: the upgrade is over.)
        beside(ask, &node);
    }
    Ok(())
}

/// What the new version still does with the files of the old one: said, and
/// shown to a person at a terminal. No outcome of it is one of the upgrade.
fn beside(ask: &Ask, node: &Node) {
    let addr = node.me.client_addr();
    let Ok(s) = crate::request_wait(&addr, "STATUS", Duration::from_secs(5)) else { return };
    let lines: Vec<String> = crate::steps::read(&s).iter().flatten().filter_map(|s| s.line()).collect();
    if lines.is_empty() {
        return;
    }
    tell!("\nThis node is upgraded, and the database is in use. Beside that, the node now reads its older files once, to be faster with them. It changes no data, gives way to queries, and goes on after a restart.");
    if ask.yes || !std::io::stdout().is_terminal() {
        tell!("{}. nadb status shows how far it is.", lines.join(". "));
        return;
    }
    tell!("Nothing has to wait for it: go on with the next node, or stop this display with Ctrl+C. That stops only the display, not the work.\n");
    let end = crate::steps::show(&addr, crate::check::on_stop(), &mut std::io::stdout());
    tell!("{}", end);
}

/// The node, once it runs what was asked for.
fn upgrade(ask: &Ask) -> Result<Option<Node>, String> {
    if ask.file.is_some() && (ask.version.is_some() || ask.from.is_some()) {
        return Err("--file is the new program itself: without --version and --from".into());
    }
    let wanted = ask.version.as_ref().map(|v| Version::read(v.trim_start_matches('v')).ok_or_else(|| format!("--version {}: a version looks like 0.1.3", v))).transpose()?;
    let base = ask.from.as_deref().unwrap_or(RELEASES).trim_end_matches('/');
    let s = &ask.service;
    let node = node(s)?;
    let _one = match (ask.check, s.user) {
        (true, _) => None,
        (_, false) => Some(alone(LOCK, WAIT)?),
        (_, true) => Some(alone(&format!("{}/nadb-upgrade.lock", std::env::var("XDG_RUNTIME_DIR").map_err(|_| "$XDG_RUNTIME_DIR is not set")?), WAIT)?),
    };
    let old = ask_program(&node.running.path())?;
    tell!("This machine is node {} ({}) and runs nadb {}. Its data is in {} and stays there.", node.me.id, kind(&node.me), old.version, node.dir.display());

    let stage = if ask.check && ask.file.is_none() { None } else { Some(Stage::new()?) };
    let web = if ask.file.is_none() { Some(Web::new()?) } else { None };
    let mut new = ask.file.as_ref().zip(stage.as_ref()).map(|(f, s)| brought(s, &node, f)).transpose()?;
    let to = match (&new, wanted, &web) {
        (Some(n), ..) => n.about.version.clone(),
        (_, Some(v), _) => v,
        (_, _, Some(w)) => newest(w, base)?,
        _ => unreachable!("a file or the web"),
    };
    tell!("{} is nadb {}.\n", if ask.file.is_some() { "That file" } else if ask.version.is_some() { "Asked for" } else { "The newest release" }, to);

    let seen = node.look();
    tell!("{}", table(&node, &seen, &to, &old.version));
    if to < old.version {
        return Err(format!("this node already runs {}, which is newer. nadb does not go back to an older version: that may not be able to read what a newer one has written. Nothing was changed", old.version));
    }
    if to == old.version {
        tell!("This node runs {} already: nothing to do here.{}", to, if silent(&to) { String::new() } else { next(&node, &seen, &to) });
        return Ok((!ask.check).then_some(node));
    }
    if silent(&to) {
        return Err(format!("nadb {} does not tell the other nodes which version it is, so whose turn it is could not be seen. Upgrade to a later one. Nothing was changed", to));
    }
    let nothing = |e: String| format!("{}. Nothing was changed", e);
    node.turn(&to).map_err(nothing)?;
    node.room().map_err(nothing)?;
    if ask.check {
        let what = [("--version", &ask.version), ("--file", &ask.file), ("--from", &ask.from)].into_iter().filter_map(|(n, v)| Some(format!(" {} {}", n, v.as_ref()?))).collect::<String>();
        tell!("An upgrade of this node is possible now: {} upgrade{}{}", if s.user { "nadb" } else { "sudo nadb" }, s.option(), what);
        return Ok(None);
    }
    let new = match (new.take(), &web, &stage) {
        (Some(n), ..) => n,
        (None, Some(w), Some(s)) => fetched(s, &node, w, base, &to)?,
        _ => unreachable!("a file or the web"),
    };
    // Texts in another order: such a cluster cannot be changed node by node.
    if let (Some(n), Ok(Some(had))) = (&new.about.data, nadb_store::order_of(node.dir.join("store").as_path())) {
        if n.rsplit_once(" order ").is_some_and(|(_, o)| o != had.to_string()) {
            return Err(format!("nadb {} keeps texts in another order than the data of this cluster, so it cannot be put in node by node: {}. Nothing was changed", to, order::WAY));
        }
    }
    // (Fetching takes a while, and others may have been at work.)
    let seen = node.turn(&to).map_err(nothing)?;
    change(s, &node, &old, &new, &seen)?;
    let seen = node.look();
    tell!("\n{}All is well: node {} runs nadb {}, has caught up and votes.{}", table(&node, &seen, &to, &to), node.me.id, to, next(&node, &seen, &to));
    Ok(Some(node))
}

/// Who is to go now.
fn next(node: &Node, seen: &[Seen], to: &Version) -> String {
    match queue(seen, to).iter().find_map(|i| seen.iter().find(|n| n.id == *i)) {
        Some(n) => format!("\nNext: {}, on its machine ({}). Until all nodes run the same version, change no tables (ALTER, CREATE INDEX).", named(n), host(node, n.id)),
        None => format!("\nEvery node runs {} now. The upgrade is complete.", to),
    }
}

/// 0: as the system does it; 1: as if it had not come.
#[allow(clashing_extern_declarations)] // (check.rs gives it a function)
fn signals(to: usize, which: &[i32]) {
    extern "C" {
        fn signal(what: i32, to: usize) -> usize;
    }
    // Safety: SIG_DFL and SIG_IGN, no code of ours.
    which.iter().for_each(|s| unsafe {
        signal(*s, to);
    });
}

/// Who leads, and since when after now, once this node has begun to stop.
/// It counts itself only once it is `back`.
fn watch(node: &Node, back: Arc<AtomicBool>, end: Arc<AtomicBool>) -> std::thread::JoinHandle<Option<(u64, Duration)>> {
    let (me, data): (u64, Vec<Member>) = (node.id(), node.members.iter().filter(|m| m.kind == NodeKind::Data).cloned().collect());
    let t0 = Instant::now();
    std::thread::spawn(move || {
        while !end.load(Ordering::Relaxed) {
            let here = back.load(Ordering::Relaxed);
            for m in data.iter().filter(|m| here || u64::from(m.id) != me) {
                if crate::request_wait(&m.client_addr(), "STATUS", Duration::from_secs(1)).is_ok_and(|s| field(&s, "role") == Some("peacekeeper")) {
                    return Some((m.id.into(), t0.elapsed()));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    })
}

fn change(s: &Service, node: &Node, old: &About, new: &New, seen: &[Seen]) -> Result<(), String> {
    let mut kept = node.program.as_os_str().to_owned();
    kept.push(OLD);
    let kept = PathBuf::from(kept);
    put(&node.running.path(), &kept).map_err(|e| format!("{}. Nothing was changed", e))?;
    tell!("The old program is kept as {}.", kept.display());
    let leads = seen.iter().any(|n| n.id == node.id() && role(n) == "peacekeeper");
    if leads {
        if node.members.iter().filter(|m| m.kind == NodeKind::Data).count() > 1 {
            tell!("This node leads. It gives that up as it stops, and writes wait until another one leads.");
        } else {
            tell!("This is the only node with the data: reads and writes wait until it is back.");
        }
    }
    // From here to the first answer of the new program nothing stops this
    // command half-way: no Ctrl-C, no ssh that is cut off.
    signals(1, &[1, 2, 15]);
    let (before, why) = swap(s, node, new, &kept, leads)?;
    if let Some(why) = why {
        return Err(undo(s, node, old, new, &kept, before, &why));
    }
    signals(0, &[2, 15]);
    let to = &new.about.version;
    let e = match settled(s, node, to) {
        Ok(()) => return Ok(()),
        Err(Not::Dead(why)) => {
            signals(1, &[2, 15]);
            return Err(undo(s, node, old, new, &kept, before, &why));
        }
        Err(Not::Yet(e)) => e,
    };
    Err(format!("node {} runs nadb {}, but {}. Its log: {}. The old program was not put back: this one runs. Go on to the next node only once nadb status shows every node up, without \"behind by\" and \"votes in\"", node.me.id, to, e, s.log()))
}

/// Why a node that was started is not well.
enum Not {
    Yet(String),
    /// It ends again and again.
    Dead(String),
}

/// The new program in its place, and the node restarted: what was in the data
/// folder in between, and why it does not come up if it does not. An error:
/// the node runs as before.
#[allow(clippy::type_complexity)]
fn swap(s: &Service, node: &Node, new: &New, kept: &Path, leads: bool) -> Result<(Option<Print>, Option<String>), String> {
    let back = |why: String| match put(kept, &node.program) {
        Ok(()) => format!("{}. The old program is in its place again; the node was not stopped", why),
        Err(e) => format!("{}. And the old program could not be put back ({}): copy {} to {} before this node is restarted", why, e, kept.display(), node.program.display()),
    };
    match &new.deb {
        Some(deb) => {
            let out = Command::new("dpkg").arg("-i").arg(deb).env("DEBIAN_FRONTEND", "noninteractive").output();
            let bad = match out {
                Ok(o) if o.status.success() => None,
                Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(b) = bad {
                return Err(back(format!("dpkg did not install the package: {}", b)));
            }
            tell!("dpkg installed the package of nadb {}.", new.about.version);
        }
        None => {
            put(&new.program, &node.program).map_err(|e| format!("{}. The node was not stopped and runs as before", e))?;
        }
    }

    let stopping = Instant::now();
    let (is_back, end) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let lead = leads.then(|| watch(node, is_back.clone(), end.clone()));
    if let Err(e) = s.does("stop") {
        end.store(true, Ordering::Relaxed);
        return Err(back(e));
    }
    let before = print_of(&node.dir).ok();
    let restarts = s.shown().map_or(0, |x| x.num("NRestarts"));
    let started = s.does("start").and_then(|_| up(s, node, restarts));
    let took = stopping.elapsed();
    if let Some(l) = lead {
        is_back.store(started.is_ok(), Ordering::Relaxed);
        let until = Instant::now() + Duration::from_secs(10);
        while !l.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        end.store(true, Ordering::Relaxed);
        match l.join().ok().flatten() {
            Some((n, t)) => tell!("Node {} leads since {:.1} s after this one began to stop: writes had to wait about that long.", n, t.as_secs_f64()),
            None => tell!("No node leads yet, {:.0} s after this one began to stop: writes wait.", stopping.elapsed().as_secs_f64()),
        }
    }
    if started.is_ok() {
        tell!("Restarted with nadb {}: the node answers again after {:.1} s.", new.about.version, took.as_secs_f64());
    }
    Ok((before, started.err()))
}

/// The new program does not come up: back to the old one, if that is safe.
/// What to say at the end.
fn undo(s: &Service, node: &Node, old: &About, new: &New, kept: &Path, before: Option<Print>, why: &str) -> String {
    let to = &new.about.version;
    tell!("nadb {} does not come up: {}. The end of its log:\n{}", to, why, s.last_words());
    let stopped = s.does("stop");
    let _ = s.does("reset-failed");
    let untouched = before.is_some_and(|b| print_of(&node.dir).is_ok_and(|now| now == b));
    let may = stopped.map_err(|_| "the new program could not be stopped").and_then(|_| may_go_back(untouched, old.data.as_deref(), new.about.data.as_deref()));
    let why = match may {
        Ok(why) => why,
        Err(why) => {
            return format!("nadb {} does not come up on this node, and going back is NOT safe: {}. So the old program was not put back, and the node is stopped. The other nodes go on without it. Nothing was deleted: keep {} as it is, and do not start {} on it. What to do now: docs/13-setup.md, section 4a, \"If the new version does not start\"", to, why, node.dir.display(), kept.display());
        }
    };
    tell!("Going back to nadb {}. That is safe: {}.", old.version, why);
    if let Err(e) = put(kept, &node.program) {
        return format!("the old program could not be put back: {}. Copy {} to {} and start the service ({})", e, kept.display(), node.program.display(), s.typed("start"));
    }
    let restarts = s.shown().map_or(0, |x| x.num("NRestarts"));
    if let Err(e) = s.does("start").and_then(|_| up(s, node, restarts)) {
        return format!("nadb {} did not come up, and neither does {} now: {}. Its log: {}. The data is as it was left, in {}", to, old.version, e, s.log(), node.dir.display());
    }
    let well = match settled(s, node, &old.version) {
        Ok(()) => "It has caught up and votes".into(),
        Err(Not::Yet(e) | Not::Dead(e)) => format!("It answers, but {}", e),
    };
    let deb = if new.deb.is_some() { format!(" (dpkg still lists {}: install the package of {} again to put that right.)", to, old.version) } else { String::new() };
    format!("this node was NOT upgraded: nadb {} did not come up. It runs nadb {} again, with all its data. {}. Upgrade no other node to {} before it is known why.{}", to, old.version, well, to, deb)
}

/// Until the node answers; or why it will not.
fn up(s: &Service, node: &Node, restarts: u64) -> Result<(), String> {
    let until = Instant::now() + START;
    let mut said = Instant::now();
    loop {
        if crate::request_wait(&node.me.client_addr(), "STATUS", Duration::from_secs(2)).is_ok() {
            return Ok(());
        }
        dead(s, restarts)?;
        if Instant::now() > until {
            return Err(format!("it runs, but did not answer within {} minutes", START.as_secs() / 60));
        }
        if said.elapsed() > Duration::from_secs(30) {
            said = Instant::now();
            tell!("It is still starting ...");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Has systemd given up on it, or is it started again and again?
fn dead(s: &Service, before: u64) -> Result<(), String> {
    let x = s.shown()?;
    if matches!(x.get("ActiveState"), "failed" | "inactive") {
        return Err("it ended soon after its start".into());
    }
    // (A start by hand may set the count back to 0.)
    let n = x.num("NRestarts");
    if n.checked_sub(before).unwrap_or(n) >= TRIES {
        return Err(format!("it ended {} times soon after its start", TRIES));
    }
    Ok(())
}

/// So long a node has to stay well before it counts: one that ends some
/// moments after its start is not up.
const STAYS: Duration = Duration::from_secs(3);

/// Until the whole cluster is well again and this node has all that is confirmed.
fn settled(s: &Service, node: &Node, to: &Version) -> Result<(), Not> {
    let until = Instant::now() + START;
    let restarts = s.shown().map_or(0, |x| x.num("NRestarts"));
    let mut commit = 0;
    let mut said = Instant::now();
    // Well since then, as this process.
    let mut good: Option<(Instant, u64)> = None;
    loop {
        let seen = node.look();
        if commit == 0 {
            commit = seen.iter().map(|n| number(n, "commit")).max().unwrap_or(0);
        }
        let me = seen.iter().find(|n| n.id == node.id()).expect("one of them");
        // (0.1.2 and before do not say which they are.)
        let other = runs(me).filter(|v| v != to);
        let missing = match (well(&seen), behind(&seen, commit), other) {
            (_, _, Some(v)) => return Err(Not::Yet(format!("it says that it is {}", v))),
            (Err(e), ..) => e,
            (_, Some(n), _) => format!("node {} has not caught up", n.id),
            _ => {
                dead(s, restarts).map_err(Not::Dead)?;
                let pid = s.shown().map_or(0, |x| x.num("MainPID"));
                match good.filter(|g| g.1 == pid) {
                    Some((since, _)) if since.elapsed() > STAYS => return Ok(()),
                    Some(_) => {}
                    None => good = Some((Instant::now(), pid)),
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        good = None;
        dead(s, restarts).map_err(Not::Dead)?;
        if Instant::now() > until {
            return Err(Not::Yet(format!("after {} minutes: {}", START.as_secs() / 60, missing)));
        }
        if said.elapsed() > Duration::from_secs(10) {
            said = Instant::now();
            tell!("Waiting: {}.", missing);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::read(s).unwrap()
    }

    #[test]
    fn versions_have_an_order() {
        let up = ["0.1.2", "0.1.3-rc.1", "0.1.3-rc.2", "0.1.3-rc.10", "0.1.3", "0.1.10", "0.2.0", "1.0.0"];
        for w in up.windows(2) {
            assert!(v(w[0]) < v(w[1]), "{:?}", w);
        }
        assert_eq!(v("0.1.3-rc.1").to_string(), "0.1.3-rc.1");
        assert!(silent(&v("0.1.2")) && !silent(&v("0.1.3-rc.1")) && !silent(&v("0.1.3")));
        for bad in ["", "1.2", "1.2.3.4", "1.2.x", "+1.2.3", "1.2.3-", "1.2.3-a/b", "1.2.3/../..", "1.2.3 "] {
            assert!(Version::read(bad).is_none(), "{:?}", bad);
        }
    }

    #[test]
    fn a_program_says_what_it_is() {
        let a = about("nadb 0.1.3 (x86_64)\ndata 1 A B order 1\n").unwrap();
        assert_eq!((a.version, a.arch.as_str(), a.data.as_deref()), (v("0.1.3"), "x86_64", Some("1 A B order 1")));
        assert_eq!(about("nadb 0.1.2 (x86_64)\n").unwrap().data.as_deref(), Some(OF_0_1_2));
        assert_eq!(about("nadb 0.1.1 (x86_64)\n").unwrap().data, None);
        assert!(about("bash: no such thing").is_none());
    }

    #[test]
    fn a_service_can_have_its_settings_in_the_environment() {
        let read = |line: &[&str], environ: &[u8]| {
            let mut args: Vec<String> = line.iter().map(|a| a.to_string()).collect();
            from_environment(&mut args, environ);
            args.join(" ")
        };
        let environ = b"PATH=/bin\0NADB_CLUSTER=0=D@h:1:2,1=W@h:3:4\0NADB_KEY_FILE=/k/new, /k/old\0NADB_TLS=require\0NADB_CLUSTERS=x\0";
        assert_eq!(read(&["serve", "--id", "0"], environ), "serve --id 0 --cluster 0=D@h:1:2,1=W@h:3:4 --key-file /k/new --key-file /k/old --tls require");
        // What the command line or the settings file says stays.
        let line = ["serve", "--cluster", "a", "--key-file", "b", "--tls", "off"];
        assert_eq!(read(&line, environ), line.join(" "));
        assert_eq!(read(&["serve"], b"NADB_CLUSTERS=x\0NADB_KEY_FILE=\0"), "serve");
    }

    /// If this fails, a format changed: `WRITES` and its comment. (The line
    /// for 0.1.2 stays as it is for ever.)
    #[test]
    fn what_is_written_is_what_0_1_2_wrote() {
        assert_eq!(data_format(), OF_0_1_2);
    }

    /// Nodes 0 (leads), 1 and the witness 2, with their versions.
    fn three(runs: [Option<&str>; 3]) -> Vec<Seen> {
        let role = ["peacekeeper", "follower", "witness"];
        (0..3).map(|i| Seen { id: i as u64, data: i != 2, status: Some(format!("{{\"ok\":true,{}\"role\":\"{}\",\"votes_in_ms\":0,\"leader\":0,\"flushed\":9,\"applied\":{},\"commit\":9}}", runs[i].map_or(String::new(), |v| format!("\"version\":\"{}\",", v)), role[i], if i == 2 { 0 } else { 9 })) }).collect()
    }

    #[test]
    fn checklist_uses_the_commands_turn_and_catch_up_checks() {
        let mut nodes = three([Some("0.1.3"); 3]);
        let plan = checklist(&nodes, None);
        let order: Vec<_> = plan.list("nodes").iter().map(|n| (n.num("node").unwrap() as u64, n.yes("ready"))).collect();
        assert_eq!(order, [(2, true), (1, false), (0, false)]);
        assert_eq!(plan.list("nodes").iter().map(|n| n.text("state")).collect::<Vec<_>>(), ["now", "wait", "wait"]);
        assert_eq!(plan.list("nodes")[1].text("reason"), "After node 2.");
        assert_eq!(plan.list("nodes")[2].text("reason"), "Last, because it leads.");
        nodes[2] = three([Some("0.1.4"); 3]).remove(2);
        let next = |nodes: &[Seen]| checklist(nodes, Some("0.1.4")).list("nodes")[0].clone();
        assert_eq!(next(&nodes).num("node"), Some(1.0));
        assert!(next(&nodes).yes("ready"));
        for (old, new, message) in [
            ("flushed\":9", "flushed\":8", "catch up"),
            ("votes_in_ms\":0", "votes_in_ms\":10", "votes"),
            ("leader\":0", "leader\":2", "follow"),
            ("commit\":9", "commit\":9,\"fs_free_bytes\":100", "Make room"),
        ] {
            let original = nodes[1].status.take().unwrap();
            nodes[1].status = Some(original.replace(old, new));
            assert_eq!(next(&nodes).text("state"), "blocked");
            assert!(next(&nodes).text("reason").contains(message));
            assert!(!next(&nodes).yes("ready"));
            nodes[1].status = Some(original);
        }
        nodes[0].status = None;
        assert!(next(&nodes).text("reason").contains("does not answer"));
        assert!(checklist(&three([Some("0.1.5"); 3]), Some("0.1.4")).list("nodes").iter().all(|n| !n.yes("ready") && n.text("state") == "done"));
    }

    #[test]
    fn at_any_moment_it_is_one_nodes_turn() {
        let to = v("0.1.3");
        for (runs, q) in [([None, None, None], vec![2, 1, 0]), ([None, None, Some("0.1.3")], vec![1, 0]), ([None, Some("0.1.3"), Some("0.1.4")], vec![0]), ([Some("0.1.3"), Some("0.1.2"), Some("0.1.3")], vec![1]), ([Some("0.1.3"); 3], vec![])] {
            let n = three(runs);
            assert_eq!(queue(&n, &to), q);
            let may: Vec<u64> = (0..3).filter(|i| turn(*i, &n, &to).is_ok() && q.contains(i)).collect();
            assert_eq!(may, q.first().copied().into_iter().collect::<Vec<_>>());
        }
        let e = turn(0, &three([None; 3]), &to).unwrap_err();
        assert!(e.contains("first node 2, the witness"), "{}", e);
    }

    #[test]
    fn only_while_all_are_well() {
        let to = v("0.1.3");
        let but = |i: usize, from: &str, with: &str| {
            let mut n = three([None; 3]);
            let s = n[i].status.take().unwrap();
            assert!(s.contains(from));
            n[i].status = Some(s.replace(from, with));
            turn(2, &n, &to).unwrap_err()
        };
        let mut gone = three([None; 3]);
        gone[1].status = None;
        assert!(turn(2, &gone, &to).unwrap_err().contains("node 1 does not answer"));
        assert!(but(1, "votes_in_ms\":0", "votes_in_ms\":21000").contains("another 21 s"));
        assert!(but(1, "follower", "recovering").contains("not ready"));
        assert!(but(0, "peacekeeper", "follower").contains("no node leads"));
        assert!(but(1, "\"leader\":0", "\"leader\":null").contains("does not follow"));
        assert!(but(1, "\"leader\":0", "\"leader\":1").contains("does not follow"));
        let n = three([None; 3]);
        assert!(behind(&n, 9).is_none(), "a witness applies nothing");
        assert_eq!(behind(&n, 10).unwrap().id, 0);
    }

    #[test]
    fn a_damaged_file_is_told() {
        let d = std::env::temp_dir().join(format!("nadb-upgrade-sums-{}", std::process::id()));
        std::fs::write(&d, "abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let list = format!("{}  nadb-1.2.3-linux-x86_64\n{}  other\n", abc, "0".repeat(64));
        assert_eq!(compare(&d, &list, Some("nadb-1.2.3-linux-x86_64"), "").unwrap(), "nadb-1.2.3-linux-x86_64");
        assert_eq!(compare(&d, &list, None, "f").unwrap(), "nadb-1.2.3-linux-x86_64");
        assert!(compare(&d, &list, Some("other"), "").unwrap_err().contains("is damaged"));
        assert!(compare(&d, &list, Some("nadb"), "").unwrap_err().contains("does not name"));
        std::fs::write(&d, "abd").unwrap();
        assert!(compare(&d, &list, None, "f").unwrap_err().contains("f is damaged"));
        std::fs::remove_file(d).unwrap();
        assert!(sums("no sums\nabc  x\n").is_empty());
    }

    #[test]
    fn going_back_only_if_the_old_one_can_read_it() {
        let (a, b) = (Some("1 M T order 1"), Some("2 M T order 1"));
        for (untouched, old, new, ok) in [(true, a, b, true), (true, None, None, true), (false, a, a, true), (false, a, b, false), (false, None, a, false), (false, a, None, false), (false, None, None, false)] {
            assert_eq!(may_go_back(untouched, old, new).is_ok(), ok, "{} {:?} {:?}", untouched, old, new);
        }
    }

    #[test]
    fn a_change_in_the_folder_is_seen() {
        let d = std::env::temp_dir().join(format!("nadb-upgrade-print-{}", std::process::id()));
        std::fs::create_dir_all(d.join("wal")).unwrap();
        std::fs::write(d.join("wal/a"), "x").unwrap();
        let had = print_of(&d).unwrap();
        assert_eq!(print_of(&d).unwrap(), had);
        std::fs::read(d.join("wal/a")).unwrap();
        assert_eq!(print_of(&d).unwrap(), had, "reading is no change");
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(d.join("wal/a"), "y").unwrap();
        assert_ne!(print_of(&d).unwrap(), had, "as long as before");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_change_behind_a_link_is_seen() {
        use std::os::unix::fs::symlink;
        let d = std::env::temp_dir().join(format!("nadb-upgrade-links-{}", std::process::id()));
        for x in ["data", "far", "file"] {
            std::fs::create_dir_all(d.join(x)).unwrap();
        }
        let data = d.join("data");
        std::fs::write(d.join("far/a"), "x").unwrap();
        std::fs::write(d.join("file/b"), "x").unwrap();
        symlink(d.join("far"), data.join("store")).unwrap();
        symlink(d.join("file/b"), data.join("vote")).unwrap();
        symlink(&data, data.join("round")).unwrap();
        for f in ["far/a", "file/b"] {
            let had = print_of(&data).unwrap();
            assert_eq!(print_of(&data).unwrap(), had);
            std::thread::sleep(Duration::from_millis(20));
            std::fs::write(d.join(f), "y").unwrap();
            assert_ne!(print_of(&data).unwrap(), had, "{}", f);
        }
        // What cannot be judged is no "nothing was changed".
        symlink(d.join("nowhere"), data.join("lost")).unwrap();
        assert!(print_of(&data).is_err());
        std::fs::remove_file(data.join("lost")).unwrap();
        let _s = std::os::unix::net::UnixListener::bind(data.join("s")).unwrap();
        assert!(print_of(&data).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// For a moment a new process can still be this test program.
    fn started(exe: &Path) {
        let own = std::fs::canonicalize("/proc/self/exe").unwrap();
        while std::fs::read_link(exe).unwrap() == own {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A copy that can be started at once. `fs::copy` has it open for writing,
    /// and a process that another test starts at that moment keeps it so:
    /// "Text file busy".
    fn copied(from: &str, to: &Path) {
        assert!(Command::new("cp").arg(from).arg(to).status().unwrap().success());
    }

    #[test]
    fn only_nadb_itself_is_replaced() {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("nadb-upgrade-own-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (p, script) = (d.join("nadb"), d.join("start-nadb"));
        copied("/bin/sleep", &p);
        std::fs::write(&script, "#!/bin/sh\nexec nadb").unwrap();
        let mut runs = Command::new(&p).arg("30").spawn().unwrap();
        let exe = PathBuf::from(format!("/proc/{}/exe", runs.id()));
        started(&exe);
        its_own(&p, &p, &exe).unwrap();
        for other in [script.as_path(), Path::new("/bin/sh")] {
            let e = its_own(other, &other.canonicalize().unwrap(), &exe).unwrap_err();
            assert!(e.contains(other.to_str().unwrap()) && e.contains("By hand"), "{}", e);
        }
        // Replaced while it runs: by a program, and by a script.
        put(Path::new("/bin/ls"), &p).unwrap();
        its_own(&p, &p, &exe).unwrap();
        assert!(its_own(&script, &script, &exe).is_err());
        put(&script, &p).unwrap();
        assert!(its_own(&p, &p, &exe).is_err());
        runs.kill().unwrap();
        runs.wait().unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A process that becomes another program after it was looked at: the first
    /// one is run and kept, not what it is by then.
    #[test]
    fn a_process_that_changes_itself_changes_nothing() {
        let d = std::env::temp_dir().join(format!("nadb-upgrade-swap-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut p = Command::new("/bin/bash").args(["-c", "read x; exec /bin/sleep 30"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let exe = PathBuf::from(format!("/proc/{}/exe", p.id()));
        let (bash, sleep) = (std::fs::metadata("/bin/bash").unwrap(), std::fs::metadata("/bin/sleep").unwrap());
        let is = |m: &std::fs::Metadata| std::fs::metadata(&exe).is_ok_and(|e| (e.dev(), e.ino()) == (m.dev(), m.ino()));
        let until = |m| while !is(m) { std::thread::sleep(Duration::from_millis(5)) };
        until(&bash);
        let r = Running::open(p.id().into()).unwrap();
        p.stdin.take().unwrap().write_all(b"now\n").unwrap();
        until(&sleep);
        let out = Command::new(r.path()).args(["-c", "echo $BASH_VERSION"]).output().unwrap();
        assert!(out.status.success() && out.stdout.len() > 2, "{:?}", out);
        put(&r.path(), &d.join("kept")).unwrap();
        assert_eq!(std::fs::read(d.join("kept")).unwrap(), std::fs::read("/bin/bash").unwrap());
        p.kill().unwrap();
        p.wait().unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn root_runs_only_what_root_alone_could_write() {
        only_roots(&Path::new("/bin/sleep").canonicalize().unwrap()).unwrap();
        // (/tmp can be written by all, whoever owns what is in it.)
        let f = std::env::temp_dir().join(format!("nadb-upgrade-root-{}", std::process::id()));
        std::fs::write(&f, "").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(only_roots_file(&f, &f.metadata().unwrap()).is_err());
        assert!(only_roots(&f).is_err());
        assert!(only_roots_file(Path::new("/tmp"), &std::fs::metadata("/tmp").unwrap()).is_err());
        std::fs::remove_file(f).unwrap();
    }

    #[test]
    fn a_program_is_replaced_in_one_step_while_it_runs() {
        let d = std::env::temp_dir().join(format!("nadb-upgrade-put-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("sleep");
        copied("/bin/sleep", &p);
        let mut runs = Command::new(&p).arg("30").spawn().unwrap();
        let exe = PathBuf::from(format!("/proc/{}/exe", runs.id()));
        started(&exe);
        std::fs::write(d.join("new"), "new").unwrap();
        put(&d.join("new"), &p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        // The one that runs can still be kept.
        put(&exe, &d.join("sleep.old")).unwrap();
        assert_eq!(std::fs::read(d.join("sleep.old")).unwrap(), std::fs::read("/bin/sleep").unwrap());
        runs.kill().unwrap();
        runs.wait().unwrap();
        assert!(!d.join("sleep.new").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn what_systemctl_says() {
        let s = Shown::read("MainPID=12\nNRestarts=1\nExecStart={ path=/usr/local/bin/nadb ; argv[]=/usr/local/bin/nadb serve --config /etc/nadb/nadb.conf ; ignore_errors=no ; start_time=[n/a] }\nLoadState=loaded\n");
        assert_eq!((s.num("MainPID"), s.get("LoadState"), s.num("none")), (12, "loaded", 0));
        assert_eq!(s.program().unwrap(), Path::new("/usr/local/bin/nadb"));
        assert!(Shown::read("LoadState=not-found\n").program().is_none());
    }
}
