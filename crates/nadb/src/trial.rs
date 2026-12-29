//! `nadb try`: a cluster of three on this machine, for as long as the command
//! runs. For trying only: one machine, small caches, addresses nobody else
//! can reach. What it keeps is in one folder, which can be thrown away.

use std::io::{Read, Seek, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// For each node a console, a MySQL, a client and a peer port, in a row.
const PORTS: u16 = 12;
const FIRST: u16 = 7500;
const CONF: &str = "nadb.conf";

pub struct Ask {
    pub dir: Option<String>,
    pub port: Option<String>,
    pub stop: bool,
}

pub fn run(ask: Ask) -> Result<(), String> {
    let dir = match ask.dir {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var("HOME").ok().filter(|h| !h.is_empty()).ok_or("there is no $HOME: say where with --dir DIR")?).join("nadb-try"),
    };
    let dir = resolved(&dir)?;
    if ask.stop {
        return stop(&dir);
    }
    let first = match ask.port {
        Some(p) => Some(p.parse().ok().filter(|p| (1024..=u16::MAX - PORTS).contains(p)).ok_or("--port takes the first of 12 ports, 1024 to 65523")?),
        None => None,
    };
    let at = |f: &str| dir.join(f).to_string_lossy().into_owned();
    let conf = dir.join(CONF);
    let new = !conf.exists();
    if new && std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!("{} is not empty and not from nadb try; nothing was changed. Name another folder with --dir", dir.display()));
    }
    folder(&dir)?;
    all_own(&dir)?;
    let mut lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("pid")).map_err(|e| format!("{}: {}", at("pid"), e))?;
    if lock.try_lock().is_err() {
        return Err(format!("it runs already with {} (nadb try --stop --dir {} ends it)", dir.display(), dir.display()));
    }
    lock.set_len(0).and_then(|_| lock.rewind()).and_then(|_| writeln!(lock, "{}", std::process::id())).map_err(|e| e.to_string())?;

    let key = dir.join("cluster.key");
    if !key.exists() {
        crate::link::new_key(&at("cluster.key")).map_err(|e| format!("{}: {}", key.display(), e))?;
    }
    // The ports of the last time, if they are still free.
    let had = std::fs::read_to_string(&conf).ok().and_then(|t| base_of(&t));
    let base = match first {
        Some(p) => free_from(p),
        None => had.filter(|b| free(*b)).or_else(|| free_from(FIRST)),
    };
    let base = base.ok_or("no 12 free ports in a row; name the first with --port")?;
    write(&conf, &conf_text(base, &key))?;
    // The account's password is in a file for the mysql client, not on its
    // command line, where everybody on the machine could read it.
    let client = dir.join("client.cnf");
    let password = match std::fs::read_to_string(&client).ok().and_then(|t| t.lines().find_map(|l| Some(l.strip_prefix("password=")?.to_string()))) {
        Some(p) => p,
        None => crate::link::random::<9>().map(|b| crate::server::hex(&b)).map_err(|e| e.to_string())?,
    };
    write(&client, &format!("[client]\nhost=127.0.0.1\nport={}\nuser=root\npassword={}\n[mysql]\ndatabase=test\n", base + 3, password))?;

    let stop = crate::check::on_stop();
    let mut nodes = Nodes(Vec::new());
    for id in 0..3 {
        nodes.0.push(Some(start(&dir, id, base)?));
    }
    let until = Instant::now() + Duration::from_secs(60);
    while !crate::check::first_account(base + 3, &password, "CREATE DATABASE IF NOT EXISTS test") {
        if stop.load(Ordering::Relaxed) {
            return nodes.end();
        }
        if let Some((id, _)) = nodes.ended().first() {
            return Err(format!("node {} did not start: {}", id, last_line(&dir, *id)));
        }
        if Instant::now() > until {
            return Err(format!("the nodes run and do not answer (60 s); node 0 said last: {} (all of it: {})", last_line(&dir, 0), at("0.log")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let me = std::env::args().next().unwrap_or_else(|| "nadb".into());
    println!("Three nodes run on this machine: two with the data and a witness.

  Console   http://127.0.0.1:{}/   user root, password {}
  MySQL     mysql --defaults-extra-file={}
  Status    {} status --config {}

For trying only: it is one machine, and nobody else can reach it. For real ones see nadb install.
Ctrl-C stops it. The data stays in {}; the same command goes on with it.", base, password, quoted(&at("client.cnf")), quoted(&me), quoted(&at(CONF)), dir.display());
    while !stop.load(Ordering::Relaxed) {
        for (id, how) in nodes.ended() {
            let left = nodes.0.iter().flatten().count();
            println!("Node {} ended ({}); {} left{}. Its log: {}", id, how, left, if left < 2 { ", too few to go on: press Ctrl-C and start again" } else { ": the cluster goes on" }, at(&format!("{}.log", id)));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    nodes.end()
}

/// Where a folder really is: from here on no link on the way to it matters,
/// whoever changes it (P423). What is not there yet comes after what is.
fn resolved(dir: &Path) -> Result<PathBuf, String> {
    let err = |e: std::io::Error| format!("{}: {}", dir.display(), e);
    let whole = std::path::absolute(dir).map_err(err)?;
    let mut there = whole.as_path();
    while let Err(e) = std::fs::symlink_metadata(there) {
        there = there.parent().filter(|_| e.kind() == std::io::ErrorKind::NotFound).ok_or_else(|| err(e))?;
    }
    let rest = whole.strip_prefix(there).expect("a part of it");
    if rest.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(format!("{}: .. after a folder that is not there; write the folder without it", dir.display()));
    }
    let real = there.canonicalize().map_err(|e| format!("{}: {} is a link that leads nowhere, or cannot be read ({})", dir.display(), there.display(), e))?;
    Ok(if rest.as_os_str().is_empty() { real } else { real.join(rest) })
}

/// The folder and what is in it is for its owner only (key, password, data).
fn folder(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let err = |e: std::io::Error| format!("{}: {}", dir.display(), e);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(err)?;
    let me = std::fs::metadata("/proc/self").map_err(err)?.uid();
    let owner = std::fs::metadata(dir).map_err(err)?.uid();
    if owner != me {
        return Err(format!("{} belongs to another user; nothing was changed. Name another folder with --dir", dir.display()));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(err)
}

/// Is what stands there the person's own, and there only? None: nothing is
/// there. Err: why it is not; what is written to it could end up elsewhere.
pub fn own(at: &Path) -> std::io::Result<Option<Result<(), &'static str>>> {
    use std::os::unix::fs::MetadataExt;
    let m = match std::fs::symlink_metadata(at) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        m => m?,
    };
    Ok(Some(if m.is_symlink() {
        Err("is a link")
    } else if m.uid() != std::fs::metadata("/proc/self")?.uid() {
        Err("belongs to another user")
    } else if !m.is_dir() && !m.is_file() {
        Err("is no file")
    } else if m.is_file() && m.nlink() != 1 {
        Err("has a second name (a hard link)")
    } else {
        Ok(())
    }))
}

/// (Asked once others cannot get in.) A link in the folder would carry the
/// password to where somebody else reads it (review of 8b1be8c).
fn all_own(dir: &Path) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {}", dir.display(), e);
    for f in std::fs::read_dir(dir).map_err(err)? {
        let f = f.map_err(err)?;
        if let Some(Err(_)) = own(&f.path()).map_err(err)? {
            return Err(format!("{} is not a file of nadb try's own (a link, or another user's); nothing was started. Remove it or name another folder with --dir", f.path().display()));
        }
    }
    Ok(())
}

/// Always a new file that takes the place of the old one when it is whole:
/// never into one that is there, whoever can read that.
pub fn write(to: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let err = |e: std::io::Error| format!("{}: {}", to.display(), e);
    let name = to.file_name().ok_or_else(|| format!("{} is no file", to.display()))?.to_string_lossy();
    let new = to.with_file_name(format!("{}.{}.new", name, crate::server::hex(&crate::link::random::<6>().map_err(err)?)));
    let mut f = std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&new).map_err(err)?;
    f.write_all(text.as_bytes()).and_then(|_| f.sync_all()).and_then(|_| std::fs::rename(&new, to)).map_err(|e| {
        let _ = std::fs::remove_file(&new);
        err(e)
    })
}

fn conf_text(base: u16, key: &Path) -> String {
    let node = |id: u16, kind: &str| format!("node.{} = {} 127.0.0.1:{}:{}\n", id, kind, base + 9 + id, base + 6 + id);
    // (Three nodes on one machine: small caches, and a disk that is rather full will do.)
    format!("# Written by nadb try at each start: changes here are lost.\n{}{}{}key-file = \"{}\"\ncache-mb = 64\nmin-free-mb = 256\n", node(0, "data"), node(1, "data"), node(2, "witness"), key.display())
}

/// The first port, from the file above.
fn base_of(conf: &str) -> Option<u16> {
    let all = crate::conf::parse(conf).ok()?;
    crate::cluster::parse(&all.iter().find(|s| s.0 == "cluster")?.1).ok()?.first()?.client_port.checked_sub(6)
}

fn free(base: u16) -> bool {
    base <= u16::MAX - PORTS && (base..base + PORTS).all(|p| TcpListener::bind(("127.0.0.1", p)).is_ok())
}

fn free_from(first: u16) -> Option<u16> {
    (first..=u16::MAX - PORTS).step_by(PORTS as usize).take(50).find(|b| free(*b))
}

fn start(dir: &Path, id: u16, base: u16) -> Result<Child, String> {
    use std::os::unix::process::CommandExt;
    let log = dir.join(format!("{}.log", id));
    folder(&dir.join(id.to_string()))?;
    write(&log, "")?;
    let go = || {
        let out = std::fs::OpenOptions::new().append(true).open(&log)?;
        let mut c = Command::new(std::env::current_exe()?);
        c.args(["serve", "--new-cluster", "--id", &id.to_string(), "--http", &format!("127.0.0.1:{}", base + id), "--mysql", &format!("127.0.0.1:{}", base + 3 + id), "--config"]).arg(dir.join(CONF)).arg("--dir").arg(dir.join(id.to_string()));
        // (Of the person's own cluster.)
        c.env_remove("NADB_TLS").stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
        // Should this process be killed, they end too.
        #[cfg(target_os = "linux")]
        {
            extern "C" {
                fn prctl(what: i32, ...) -> i32;
            }
            const PR_SET_PDEATHSIG: i32 = 1;
            // Safety: one plain system call between fork and exec.
            unsafe {
                c.pre_exec(|| {
                    prctl(PR_SET_PDEATHSIG, 15u64);
                    Ok(())
                })
            };
        }
        c.spawn()
    };
    go().map_err(|e: std::io::Error| format!("cannot start node {}: {}", id, e))
}

/// The last thing a node said that is about itself.
fn last_line(dir: &Path, id: usize) -> String {
    let log = std::fs::read_to_string(dir.join(format!("{}.log", id))).unwrap_or_default();
    log.lines().last().unwrap_or("nothing").to_string()
}

/// As a shell takes it.
pub fn quoted(t: &str) -> String {
    if t.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b)) { t.into() } else { format!("'{}'", t.replace('\'', "'\\''")) }
}

fn signal(pid: u32, what: i32) {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    // Safety: a plain system call.
    unsafe { kill(pid as i32, what) };
}

struct Nodes(Vec<Option<Child>>);

impl Nodes {
    /// Those that ended since the last look.
    fn ended(&mut self) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        for (id, n) in self.0.iter_mut().enumerate() {
            if let Some(Ok(Some(how))) = n.as_mut().map(|c| c.try_wait()) {
                *n = None;
                out.push((id, how.to_string()));
            }
        }
        out
    }

    fn end(&mut self) -> Result<(), String> {
        self.0.iter().flatten().for_each(|c| signal(c.id(), 15));
        let until = Instant::now() + Duration::from_secs(20);
        while self.0.iter().flatten().count() > 0 && Instant::now() < until {
            self.ended();
            std::thread::sleep(Duration::from_millis(20));
        }
        for c in self.0.iter_mut().flatten() {
            let _ = c.kill();
            let _ = c.wait();
        }
        println!("Stopped.");
        Ok(())
    }
}

/// (After an error: nothing is left running.)
impl Drop for Nodes {
    fn drop(&mut self) {
        for c in self.0.iter_mut().flatten() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// End the one that runs with `dir`. Who holds the lock is alive, so the
/// number in the file is that one's and not another program's.
fn stop(dir: &Path) -> Result<(), String> {
    let none = || format!("no nadb try runs with {} (another folder: --dir DIR)", dir.display());
    let mut f = std::fs::File::open(dir.join("pid")).map_err(|_| none())?;
    if f.try_lock().is_ok() {
        return Err(none());
    }
    let mut pid = String::new();
    f.read_to_string(&mut pid).map_err(|e| e.to_string())?;
    signal(pid.trim().parse().ok().filter(|p| *p > 1 && *p <= i32::MAX as u32).ok_or("it is just starting: try again")?, 15);
    let until = Instant::now() + Duration::from_secs(30);
    while f.try_lock().is_err() {
        if Instant::now() > until {
            return Err(format!("process {} does not end (30 s)", pid.trim()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("Stopped. The data stays in {}.", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ports_are_found_again() {
        let c = conf_text(7500, Path::new("/a b/#1/cluster.key"));
        assert_eq!(base_of(&c), Some(7500));
        let s = crate::conf::parse(&c).unwrap();
        assert!(s.contains(&("key-file".into(), "/a b/#1/cluster.key".into())));
        let m = crate::cluster::parse(&s.iter().find(|s| s.0 == "cluster").unwrap().1).unwrap();
        assert!(m.iter().all(|m| crate::link::is_loopback(&m.client_addr())));
        assert_eq!((m[2].client_port, m[2].peer_port), (7508, 7511));
    }

    #[test]
    fn ports_in_use_are_left_out() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port().min(u16::MAX - PORTS);
        assert!(!free(p));
        assert_ne!(free_from(p), Some(p));
        assert!(!free(u16::MAX));
    }

    #[test]
    fn the_folder_is_resolved_once() {
        use std::os::unix::fs::symlink;
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("nadb-try-way-{}", std::process::id()));
        std::fs::create_dir_all(d.join("real/in")).unwrap();
        symlink(d.join("real"), d.join("link")).unwrap();
        symlink(d.join("nowhere"), d.join("dead")).unwrap();
        for (given, want) in [("real", "real"), ("link", "real"), ("link/in", "real/in"), ("link/new", "real/new"), ("link/new/er", "real/new/er"), ("link/in/..", "real"), ("new", "new")] {
            assert_eq!(resolved(&d.join(given)).unwrap(), d.join(want), "{}", given);
        }
        assert!(resolved(&d.join("dead")).unwrap_err().contains("leads nowhere"));
        assert!(resolved(&d.join("new/../link")).unwrap_err().contains(".."));
        // What it says is where it is.
        let e = run(Ask { dir: Some(d.join("link").to_str().unwrap().into()), port: None, stop: true }).unwrap_err();
        assert!(e.contains(d.join("real").to_str().unwrap()) && !e.contains("link"), "{}", e);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_link_in_the_folder_carries_nothing_out() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = std::env::temp_dir().join(format!("nadb-try-link-{}", std::process::id()));
        let out = d.with_extension("public");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&out, "mine").unwrap();
        std::fs::write(d.join(CONF), "").unwrap();
        for name in ["client.cnf", "cluster.key", "pid", CONF, "0.log", "1"] {
            let at = d.join(name);
            for hard in [false, true] {
                let _ = std::fs::remove_file(&at);
                if hard { std::fs::hard_link(&out, &at).unwrap() } else { symlink(&out, &at).unwrap() }
                let e = run(Ask { dir: Some(d.to_str().unwrap().into()), port: None, stop: false }).unwrap_err();
                assert!(e.contains("not a file of nadb try's own"), "{}", e);
                assert_eq!(std::fs::read_to_string(&out).unwrap(), "mine");
            }
            std::fs::remove_file(&at).unwrap();
            if name == CONF {
                break;
            }
        }
        // `write` by itself: the file that is there, whatever its mode, goes.
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&out, d.join("client.cnf")).unwrap();
        write(&d.join("client.cnf"), "secret").unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "mine");
        assert_eq!(std::fs::symlink_metadata(d.join("client.cnf")).unwrap().permissions().mode() & 0o7777, 0o600);
        // One that breaks off leaves the old one, and nothing beside it.
        std::fs::remove_file(d.join("client.cnf")).unwrap();
        std::fs::create_dir_all(d.join("client.cnf/x")).unwrap();
        assert!(write(&d.join("client.cnf"), "new").is_err());
        assert!(d.join("client.cnf/x").exists() && !std::fs::read_dir(&d).unwrap().flatten().any(|f| f.path().extension().is_some_and(|e| e == "new")));
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_file(&out).unwrap();
    }

    #[test]
    fn a_folder_of_something_else_is_left_alone() {
        let d = std::env::temp_dir().join(format!("nadb-try-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("x"), "").unwrap();
        let ask = |stop| Ask { dir: Some(d.to_str().unwrap().into()), port: None, stop };
        assert!(run(ask(false)).unwrap_err().contains("not empty"));
        assert!(run(ask(true)).unwrap_err().contains("no nadb try runs"));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!((quoted("/a/b"), quoted("a'b c")), ("/a/b".into(), "'a'\\''b c'".into()));
    }
}
