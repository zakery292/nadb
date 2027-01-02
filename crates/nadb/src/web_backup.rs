//! A console backup is owned by one process on one node. The owner is
//! committed before any copy starts. Losing a lease or an HTTP connection
//! is never grounds for handing the job to a second node.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nadb_sql::acl::{Access, PRIVS};

use crate::cluster::Member;
use crate::json::obj;
use crate::login::No;

pub const KEY: &[u8] = b"\0\0\0\0\xffconsole-backup";
const BUSY: No = (409, "busy", "A backup is already running or the node that started it needs to restart.");
const OFF: No = (403, "disabled", "Backups are off on this node. Set console-backup-dir to a private folder and restart the node.");
const UNAVAILABLE: No = (503, "unavailable", "Cannot confirm the backup with the Peacekeeper. Check the cluster before trying again.");
const FOLDER: No = (503, "folder", "The backup folder must exist and be a private directory (mode 0700) of the user nadb runs as, outside the folder of the console.");
const VERSIONS: No = (409, "versions", "Not every data node is known to run this version, so no backup starts here. Finish the upgrade, or run nadb backup --to on a cluster machine.");
const FULL: No = (409, "disk", "The disk of a node is nearly full, so no backup starts now. Free some space first.");
/// The service of a package or of nadb install may write only where its unit says.
const WRITE: &str = "The backup folder is not there or nadb may not write to it, so no backup can start. Run systemctl edit nadb on this machine, add the lines [Service], StateDirectory=nadb-backup and StateDirectoryMode=0700, set console-backup-dir = /var/lib/nadb-backup in the settings, and restart the node. For another folder see docs/11-backup.md.";
const DENIED: No = (403, "denied", "A backup includes every row. This needs ALL on *.* and an authenticator.");

/// Called by the same serial proposal gate as authenticator updates.
/// The log stores only an owner node and random job id. A late completion
/// cannot release a more recent job, even one on the same node.
pub fn proposal(args: &[&str], store: &nadb_store::Store) -> Result<Vec<u8>, String> {
    let err = |word: &str| format!(r#"{{"ok":false,"error":"{word}"}}"#);
    let got = store.get(KEY, store.applied()).map_err(|_| err("store"))?;
    let owner = got.as_ref().map(|r| std::str::from_utf8(&r.1)).transpose().map_err(|_| err("store"))?.unwrap_or("");
    if args == ["status"] {
        return Err(obj([("ok", true.into()), ("owner", owner.into())]).to_string());
    }
    let [what, id] = args else { return Err(err("request")) };
    if split(id).is_none() { return Err(err("request")); }
    let mut b = nadb_sql::exec::Batch::default();
    match *what {
        // (Asked again after a lost answer.)
        "begin" if owner == *id => return Err(r#"{"ok":true}"#.into()),
        "begin" if !owner.is_empty() => return Err(err("occupied")),
        "begin" if crate::room::low() => return Err(err("disk")),
        "begin" => b.put(KEY.to_vec(), id.as_bytes().to_vec()),
        "finish" | "clear" if owner == *id => b.del(KEY.to_vec()),
        "clear" => return Err(err("changed")),
        "finish" => return Err(r#"{"ok":true}"#.into()),
        _ => return Err(err("request")),
    }
    Ok(b.encode())
}

fn split(id: &str) -> Option<(u32, u64)> {
    let (node, rest) = id.split_once('-')?;
    let (since, nonce) = rest.split_once('-')?;
    if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    Some((node.parse().ok()?, since.parse().ok()?))
}

// A partition is not removal. Membership is fixed when the node starts.
// Only the restarted owner or a cluster that no longer contains it can
// release the matching id automatically.
fn interrupted(id: &str, node: u32, members: &[Member]) -> bool {
    split(id).is_some_and(|(owner, _)| owner == node || !members.iter().any(|m| m.id == owner))
}

/// This command is local only. It releases exactly the named reservation,
/// never a replacement. A live worker must be stopped first.
pub fn clear(members: &[Member], id: &str) -> Result<(), &'static str> {
    let uid = crate::login::local_root().ok_or("run nadb backup clear-job as root on a node")?;
    if crate::link::keys().is_empty() || split(id).is_none() { return Err("a cluster key and the exact job id are required"); }
    ask(members, &format!("clear {id}")).map_err(|e| e.2)?;
    let audit = format!("nadb backup clear-job {id} by uid {uid}, holder of the cluster key");
    eprintln!("{audit}");
    let _ = std::process::Command::new("/usr/bin/logger").args(["-t", "nadb", "--", &audit]).status();
    Ok(())
}

/// A hand-over or an election takes a moment: ask again for some seconds.
/// Each request names its job, so asking twice changes nothing.
fn ask(members: &[Member], op: &str) -> Result<String, No> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match ask_once(members, op) {
            Err(UNAVAILABLE) if Instant::now() < until => std::thread::sleep(Duration::from_millis(200)),
            r => return r,
        }
    }
}

fn ask_once(members: &[Member], op: &str) -> Result<String, No> {
    let addr = crate::links::leader(members).or_else(|| crate::find_leader(members).map(|m| m.client_addr())).ok_or(UNAVAILABLE)?;
    let r = crate::request_wait(&addr, &format!("WEBLOGIN backup {op}"), Duration::from_secs(4)).map_err(|_| UNAVAILABLE)?;
    match crate::field(&r, "error") {
        Some("changed") => return Err((409, "changed", "That job is no longer current.")),
        Some("occupied") => return Err(BUSY),
        Some("disk") => return Err(FULL),
        // What a Peacekeeper of 0.1.5 and one of 0.1.4 say to this.
        Some(e) if e == "request" || e.starts_with("unknown command") => return Err(VERSIONS),
        _ => {}
    }
    if crate::field(&r, "ok") != Some("true") { return Err(UNAVAILABLE); }
    Ok(r)
}

fn owner(members: &[Member]) -> Result<String, No> {
    let r = ask(members, "status")?;
    Ok(crate::field(&r, "owner").unwrap_or("").to_string())
}

fn finish(members: &[Member], id: &str) {
    while ask(members, &format!("finish {id}")).is_err() {
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn permitted(a: &Access) -> bool {
    // (FILE says nothing about what is in a backup.)
    PRIVS.iter().filter(|p| !["GRANT OPTION", nadb_sql::acl::FILE].contains(p)).all(|p| a.allows(p, "*", None))
}

// File identity is cached only for files that passed the same full read
// as nadb backup verify. A replaced file must never inherit that result.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileId(u64, u64, u64, i64, i64);

#[cfg(unix)]
fn identity(m: &std::fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    FileId(m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())
}

#[cfg(not(unix))]
fn identity(m: &std::fs::Metadata) -> FileId {
    let time = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    FileId(0, 0, m.len(), time.as_secs() as i64, time.subsec_nanos() as i64)
}

/// `ui`: what stands in there goes to anybody who asks for it (http.rs).
fn directory(path: &Path, ui: Option<&Path>) -> Result<(), No> {
    if let Some(ui) = ui {
        let (at, ui) = (path.canonicalize().map_err(|_| (503, "folder", WRITE))?, ui.canonicalize().map_err(|_| FOLDER)?);
        if at.starts_with(ui) { return Err(FOLDER); }
    }
    let m = path.symlink_metadata().map_err(|_| (503, "folder", WRITE))?;
    if !path.is_absolute() || !m.is_dir() { return Err(FOLDER); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if m.permissions().mode() & 0o077 != 0 { return Err(FOLDER); }
    }
    Ok(())
}

/// May this process write there? (Not by the mode alone: a service sees
/// most of the machine read-only.)
fn writable(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        extern "C" {
            fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
        }
        const WRITE_AND_SEARCH: i32 = 2 | 1;
        // Safety: it reads a string that ends with a zero.
        std::ffi::CString::new(dir.as_os_str().as_bytes()).is_ok_and(|p| unsafe { access(p.as_ptr(), WRITE_AND_SEARCH) } == 0)
    }
    #[cfg(not(unix))]
    dir.metadata().is_ok_and(|m| !m.permissions().readonly())
}

#[derive(Default)]
struct Local {
    busy: bool,
    message: String,
    verified: std::collections::HashMap<String, FileId>,
}

pub struct Backups {
    node: u32,
    dir: Option<PathBuf>,
    ui: Option<PathBuf>,
    members: Vec<Member>,
    local: Mutex<Local>,
}

impl Backups {
    pub fn new(node: u32, dir: Option<PathBuf>, ui: Option<PathBuf>, members: Vec<Member>) -> Arc<Self> {
        let this = Arc::new(Self { node, dir, ui, members, local: Mutex::default() });
        if !crate::link::keys().is_empty() {
            // The server holds its data directory lock. No work can start
            // here until the previous process's reservation is resolved.
            this.local().busy = true;
            let worker = this.clone();
            if std::thread::Builder::new().name("backup-recovery".into()).spawn(move || {
                loop {
                    if let Ok(id) = owner(&worker.members) {
                        if interrupted(&id, node, &worker.members) {
                            // (Of this job alone; the file has its id.)
                            if let Some(dir) = worker.dir.as_ref().filter(|_| split(&id).is_some_and(|j| j.0 == node)) {
                                let _ = std::fs::remove_file(dir.join(crate::backup::part_name("nadb", &id)));
                            }
                            finish(&worker.members, &id);
                            worker.local().message = "A backup was interrupted. Check the files before using them.".into();
                            eprintln!("nadb: console: backup {id} ended: node {node} or its process stopped");
                        }
                        worker.local().busy = false;
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            }).is_err() {
                this.local().message = "Cannot check for an interrupted backup. Restart the node.".into();
            }
        }
        this
    }

    fn local(&self) -> std::sync::MutexGuard<'_, Local> {
        self.local.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn allowed(&self, a: &Access) -> Result<&Path, No> {
        let dir = self.dir.as_deref().ok_or(OFF)?;
        if !permitted(a) { return Err(DENIED); }
        directory(dir, self.ui.as_deref())?;
        Ok(dir)
    }

    /// What is in the way of a backup now, said before one starts.
    pub fn hindrance(&self) -> Option<String> {
        let dir = self.dir.as_deref()?;
        if !writable(dir) { return Some(WRITE.into()); }
        crate::room::no_room(dir).map(|e| format!("No backup can start now: {e}."))
    }

    /// The job of the cluster. One of this node that no worker here has is
    /// the late end of a start whose answer was lost: nobody else clears it.
    fn active(&self) -> Result<String, No> {
        let id = owner(&self.members)?;
        if split(&id).is_some_and(|j| j.0 == self.node) && !self.local().busy {
            ask(&self.members, &format!("finish {id}"))?;
            return owner(&self.members);
        }
        Ok(id)
    }

    pub fn list(&self, a: &Access) -> Result<String, No> {
        let dir = self.allowed(a)?;
        let active = self.active()?;
        let mut files = Vec::new();
        for item in dir.read_dir().map_err(|_| FOLDER)? {
            let item = item.map_err(|_| FOLDER)?;
            let Ok(name) = item.file_name().into_string() else { continue };
            if !name.ends_with(".backup") { continue; }
            let Ok(m) = item.metadata() else { continue };
            if !m.is_file() { continue; } // DirEntry::metadata does not follow links.
            if files.len() == 4096 {
                return Err((503, "many", "More than 4096 backups. Check the folder on this node."));
            }
            let verified = self.local().verified.get(&name) == Some(&identity(&m));
            let secs = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
            files.push(obj([("name", name.into()), ("time", secs.into()), ("size", m.len().into()), ("verified", verified.into())]));
        }
        let hindrance = self.hindrance();
        let local = self.local();
        let job = split(&active);
        Ok(obj([("ok", true.into()), ("node", u64::from(self.node).into()), ("busy", (local.busy || !active.is_empty()).into()),
            ("owner", job.map(|j| u64::from(j.0)).into()), ("since", job.map(|j| j.1).into()), ("id", active.into()), ("message", local.message.as_str().into()), ("hindrance", hindrance.into()), ("files", files.into())]).to_string())
    }

    /// `ip`: where the request came from, for the log.
    pub fn start(self: &Arc<Self>, a: &Access, ip: std::net::IpAddr) -> Result<String, No> {
        let dir = self.allowed(a)?.to_owned();
        self.active()?;
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let id = format!("{}-{since}-{}", self.node, crate::server::hex(&crate::link::random::<16>().map_err(|_| UNAVAILABLE)?));
        {
            let mut local = self.local();
            if local.busy { return Err(BUSY); }
            local.busy = true;
            local.message.clear();
        }
        let by = format!("{} from {ip}", nadb_sql::acl::quoted(&a.who));
        let worker = self.clone();
        // Create the worker before claiming the job. Even an ambiguous
        // result must be cleaned up by the owner, off the HTTP thread.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if std::thread::Builder::new().name("console-backup".into()).spawn(move || {
            // An older data node that came to lead would not know how to end
            // the job. (Databases by name came in the same release.)
            let claim = if crate::voters::all() { ask(&worker.members, &format!("begin {id}")) } else { Err(VERSIONS) };
            let _ = tx.send(claim.as_ref().map(|_| ()).map_err(|e| *e));
            if claim.is_ok() {
                eprintln!("nadb: console: {by}: backup {id} started on node {}", worker.node);
            }
            let message = match claim {
                Ok(_) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.copy(&dir, &id))).unwrap_or_else(|_| "The backup stopped. Check the node log.".into()),
                Err(BUSY) => String::new(),
                Err(e @ (VERSIONS | FULL)) => e.2.into(),
                Err(_) => "Could not start the backup. Check the cluster and free space.".into(),
            };
            match claim {
                Ok(_) => eprintln!("nadb: console: {by}: backup {id} on node {} ended: {message}", worker.node),
                Err(e) => eprintln!("nadb: console: {by}: backup {id} on node {} did not start: {}", worker.node, e.2),
            }
            if !matches!(claim, Err(BUSY | VERSIONS | FULL)) {
                worker.local().message = format!("{message} Waiting for the cluster to confirm the end of the job.");
                finish(&worker.members, &id);
            }
            let mut local = worker.local();
            local.message = message;
            local.busy = false;
        }).is_err() {
            self.local().busy = false;
            return Err(UNAVAILABLE);
        }
        rx.recv_timeout(Duration::from_secs(15)).map_err(|_| UNAVAILABLE)??;
        Ok(r#"{"ok":true}"#.into())
    }

    fn copy(&self, dir: &Path, id: &str) -> String {
        if directory(dir, self.ui.as_deref()).is_err() { return FOLDER.2.into(); }
        let path = match crate::backup::write(&self.members, dir, None, true, id) {
            Ok(path) => path,
            Err(e) => return format!("The backup failed: {e}."),
        };
        self.local().message = "Checking the completed backup.".into();
        let checked = (|| {
            let file = std::fs::File::open(&path).ok()?;
            let before = identity(&file.metadata().ok()?);
            crate::backup::check_file(file).ok()?;
            if before != identity(&path.symlink_metadata().ok()?) { return None; }
            self.local().verified.insert(path.file_name()?.to_str()?.to_string(), before);
            Some(())
        })();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if checked.is_some() { format!("Backup made and verified: {name}.") } else { format!("The file {name} could not be verified. Do not use it.") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recover_on_owner_restart_or_removal_but_never_on_timeout() {
        let members: Vec<_> = (0..3).map(|id| Member {
            id, kind: nadb_core::NodeKind::Data, host: String::new(), peer_port: 0, client_port: 0,
        }).collect();
        let job = format!("2-1-{}", "a".repeat(32));
        assert!(!interrupted(&job, 1, &members));
        assert!(interrupted(&job, 2, &members));
        assert!(interrupted(&job, 1, &members[..2]));
        assert!(!interrupted("", 1, &members));
        assert!(!interrupted("2-1-short", 2, &members));
    }

    #[test]
    fn asked_twice_it_is_one_job_and_a_late_end_ends_no_other() {
        let d = std::env::temp_dir().join(format!("nadb-web-backup-{}", std::process::id()));
        let mut store = nadb_store::Store::open(&d, crate::order::options()).unwrap();
        let (one, two) = (format!("1-5-{}", "a".repeat(32)), format!("1-6-{}", "b".repeat(32)));
        let ok = Err(r#"{"ok":true}"#.to_string());
        assert!(proposal(&["begin", &one], &store).is_ok());
        assert_eq!(proposal(&["finish", &one], &store), ok);
        store.write(KEY.to_vec(), 1, Some(one.clone().into_bytes()));
        store.set_applied(1);
        assert_eq!(proposal(&["begin", &one], &store), ok);
        assert!(proposal(&["begin", &two], &store).unwrap_err().contains("occupied"));
        assert_eq!(proposal(&["finish", &two], &store), ok);
        assert!(proposal(&["clear", &two], &store).unwrap_err().contains("changed"));
        assert!(proposal(&["finish", &one], &store).is_ok());
        drop(store);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn never_where_the_console_gives_files_to_anybody() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = std::env::temp_dir().join(format!("nadb-web-backup-ui-{}", std::process::id()));
        for name in ["ui/inside", "ui-beside"] {
            std::fs::create_dir_all(d.join(name)).unwrap();
            std::fs::set_permissions(d.join(name), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        symlink(d.join("ui"), d.join("link")).unwrap();
        let ui = d.join("ui");
        assert!(directory(&d.join("ui-beside"), Some(&ui)).is_ok());
        assert!(directory(&d.join("ui/inside"), None).is_ok());
        for at in ["ui/inside", "link/inside"] {
            assert_eq!(directory(&d.join(at), Some(&ui)).unwrap_err().1, "folder", "{at}");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn all_global_privileges_except_the_right_to_grant_are_needed() {
        let mut a = Access::default();
        let privileges: Vec<_> = PRIVS.iter().filter(|p| **p != "GRANT OPTION").map(|p| p.to_string()).collect();
        a.grants.push(("one".into(), "*".into(), privileges));
        assert!(!permitted(&a));
        a.grants[0].0 = "*".into();
        assert!(permitted(&a));
        a.grants[0].2.retain(|p| p != nadb_sql::acl::FILE);
        assert!(permitted(&a));
        a.grants[0].2.retain(|p| p != "SELECT");
        assert!(!permitted(&a));
    }
}
