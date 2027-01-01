//! Which of the other data nodes keep databases by name and defaults
//! (FEATURE_DATABASES). A statement that makes such a record asks each of
//! them at that moment; while one has it not, databases are as in 0.1.5. One
//! that cannot be reached or is silent counts by what it said last, as long
//! as it made no new link since and the cluster has the same members; that
//! is kept in a file of this node, so that it holds after a restart too. One
//! that says something else, or is just joining, does not have it.
//! Names accepted meanwhile are kept in a second file here, and are made as
//! soon as all have it.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use nadb_core::{NodeId, NodeKind};

use crate::cluster::Member;
use crate::server::{hex, unhex};
use nadb_sql::{ast::DatabaseOptions, catalog::Database};
use nadb_store::disk::{self, File};

const FILE: &str = "databases-known";
const PROMISED: &str = "databases-promised";

struct Voters {
    others: Vec<Member>,
    /// What every member has to say: the ids and kinds it knows.
    set: String,
    /// The first line of the file: the members with their addresses.
    line: String,
    file: PathBuf,
    /// How many links each has made, and during which it said it last.
    said: Mutex<BTreeMap<NodeId, (u64, Option<u64>)>>,
    kept: Mutex<String>,
    asker: OnceLock<std::thread::Thread>,
}

static HERE: OnceLock<Voters> = OnceLock::new();

impl Voters {
    fn new(me: NodeId, members: &[Member], dir: &Path) -> Voters {
        let set = members.iter().map(|m| format!("{}{}", m.id, if m.kind == NodeKind::Data { 'D' } else { 'W' })).collect();
        let line = members.iter().map(|m| format!("{}:{:?}@{} ", m.id, m.kind, m.peer_addr())).collect::<String>();
        let file = dir.join(FILE);
        let kept = std::fs::read_to_string(&file).unwrap_or_default();
        let ids: Vec<NodeId> = kept.strip_prefix(&line).and_then(|r| r.strip_prefix('\n')?.strip_suffix('\n')).map(|r| r.split(' ').filter_map(|i| i.parse().ok()).collect()).unwrap_or_default();
        let others: Vec<Member> = members.iter().filter(|m| m.id != me && m.kind == NodeKind::Data).cloned().collect();
        let said = others.iter().map(|m| (m.id, (0, ids.contains(&m.id).then_some(0)))).collect();
        Voters { others, set, line, file, said: Mutex::new(said), kept: Mutex::new(kept), asker: OnceLock::new() }
    }

    fn said(&self, id: NodeId) -> (u64, Option<u64>) {
        self.said.lock().unwrap_or_else(|p| p.into_inner()).get(&id).copied().unwrap_or_default()
    }

    fn known(&self, id: NodeId) -> bool {
        matches!(self.said(id), (n, Some(at)) if n == at)
    }

    /// Does it have it, by its own word now or, without one, its last one?
    fn has(&self, m: &Member) -> bool {
        let link = self.said(m.id).0;
        let up = m.client_addr().to_socket_addrs().is_ok_and(|mut a| a.any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(1)).is_ok()));
        let until = Instant::now() + Duration::from_secs(2);
        let word = if up { loop {
            match crate::request_wait(&m.client_addr(), "STATUS", Duration::from_secs(2)) {
                Ok(s) => break Some(self.says(m.id, &s)),
                Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break None,
            }
        } } else { None };
        if let Some(now) = word {
            if let Some(s) = self.said.lock().unwrap_or_else(|p| p.into_inner()).get_mut(&m.id) {
                s.1 = now.then_some(link);
            }
        }
        self.tell();
        self.keep().unwrap_or_else(|e| crate::link::say(FILE, &format!("cannot write {}: {e}", self.file.display())));
        word.unwrap_or_else(|| self.known(m.id))
    }

    fn tell(&self) {
        if HERE.get().is_some_and(|h| std::ptr::eq(h, self)) {
            nadb_sql::ddl::keep_databases(self.others.iter().all(|m| self.known(m.id)));
        }
    }

    fn says(&self, id: NodeId, status: &str) -> bool {
        crate::field(status, "node").and_then(|n| n.parse().ok()) == Some(id) && crate::field(status, "databases") == Some(&self.set)
    }

    fn keep(&self) -> io::Result<()> {
        let mut kept = self.kept.lock().unwrap_or_else(|p| p.into_inner());
        let ids: Vec<String> = self.others.iter().filter(|m| self.known(m.id)).map(|m| m.id.to_string()).collect();
        let text = format!("{}\n{}\n", self.line, ids.join(" "));
        if *kept != text {
            write(&self.file, &text)?;
            *kept = text;
        }
        Ok(())
    }
}

fn write(file: &Path, text: &str) -> io::Result<()> {
    let tmp = file.with_extension("tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    disk::rename(&tmp, file)?;
    disk::sync_dir(file.parent().unwrap_or(Path::new(".")))
}

/// The databases CREATE DATABASE was answered for without a record.
struct Promised {
    file: PathBuf,
    names: Mutex<BTreeMap<String, Database>>,
    /// Held while one is made: a DROP comes before that or after it.
    making: Mutex<()>,
}

impl Promised {
    fn new(dir: &Path) -> Promised {
        let file = dir.join(PROMISED);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let names = text.lines().filter_map(|l| {
            let [name, collation, encrypted] = l.split(' ').collect::<Vec<_>>()[..] else { return None };
            Some((String::from_utf8(unhex(name)?).ok()?, Database { collation: collation.into(), encrypted: encrypted == "Y" }))
        });
        Promised { names: Mutex::new(names.collect()), file, making: Mutex::new(()) }
    }

    fn change(&self, f: impl FnOnce(&mut BTreeMap<String, Database>)) {
        let mut n = self.names.lock().unwrap_or_else(|p| p.into_inner());
        let was = n.clone();
        f(&mut n);
        if *n != was {
            let text: String = n.iter().map(|(n, d)| format!("{} {} {}\n", hex(n.as_bytes()), d.collation, if d.encrypted { 'Y' } else { 'N' })).collect();
            write(&self.file, &text).unwrap_or_else(|e| crate::link::say(PROMISED, &format!("cannot write {}: {e}", self.file.display())));
        }
    }

    fn forget(&self, name: &str) {
        let _one = self.making.lock().unwrap_or_else(|p| p.into_inner());
        self.change(|n| _ = n.remove(name));
    }

    /// `run`: the answer to a statement.
    fn make(&self, mut run: impl FnMut(&str) -> String) {
        let all = self.names.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for name in all.keys() {
            let _one = self.making.lock().unwrap_or_else(|p| p.into_inner());
            let Some(d) = self.names.lock().unwrap_or_else(|p| p.into_inner()).get(name).cloned() else { continue };
            let ans = run(&format!("CREATE DATABASE IF NOT EXISTS `{}` COLLATE {} ENCRYPTION '{}'", name.replace('`', "``"), d.collation, if d.encrypted { 'Y' } else { 'N' }));
            // (Or the Peacekeeper does not know yet that all have it.)
            let made = crate::field(&ans, "ok") == Some("true") && crate::field(&ans, "ignored").is_none() && !ans.contains("1105");
            if made || crate::field(&ans, "error") == Some("statement") {
                self.change(|n| _ = n.remove(name));
            }
        }
    }
}

static LATER: OnceLock<Promised> = OnceLock::new();

/// CREATE DATABASE is answered without a record: it is made later.
pub fn promise(name: &str, o: &DatabaseOptions) {
    if let Some(p) = LATER.get() {
        p.change(|n| _ = n.entry(name.into()).or_insert_with(|| Database::default().changed(o).unwrap_or_default()));
    }
}

/// ALTER DATABASE meanwhile.
pub fn altered(name: &str, o: &DatabaseOptions) {
    if let Some(p) = LATER.get() {
        p.change(|n| if let Some(d) = n.get_mut(name) { *d = d.clone().changed(o).unwrap_or_default() });
    }
}

/// DROP DATABASE (not on the loop).
pub fn forget(name: &str) {
    LATER.get().inspect(|p| p.forget(name));
}

pub fn promised(name: &str) -> bool {
    LATER.get().is_some_and(|p| p.names.lock().unwrap_or_else(|p| p.into_inner()).contains_key(name))
}

/// Asks who has not said it yet, as soon as there is a link and every second.
pub fn watch(me: NodeId, members: &[Member], dir: &Path) {
    let v = HERE.get_or_init(|| Voters::new(me, members, dir));
    v.tell();
    let later = LATER.get_or_init(|| Promised::new(dir));
    let members = members.to_vec();
    if members.iter().any(|m| m.id == me && m.kind == NodeKind::Data) && !v.others.is_empty() {
        crate::server::kept("voters", crate::STACK, move || loop {
            let _ = v.asker.set(std::thread::current());
            v.others.iter().filter(|m| !v.known(m.id)).for_each(|m| _ = v.has(m));
            if nadb_sql::ddl::databases_kept() && !later.names.lock().unwrap_or_else(|p| p.into_inner()).is_empty() {
                let mut sql = crate::SqlConn::of_node(members.clone(), me);
                later.make(|q| sql.run("main", q));
            }
            std::thread::park_timeout(Duration::from_secs(1));
        });
    }
}

/// A new link of `id`: whatever runs there now has said nothing yet.
pub fn joins(id: NodeId) {
    let Some(v) = HERE.get() else { return };
    if let Some(s) = v.said.lock().unwrap_or_else(|p| p.into_inner()).get_mut(&id) {
        s.0 += 1;
    }
    v.tell();
    v.asker.get().inspect(|t| t.unpark());
}

/// For this node's STATUS.
pub fn mine() -> &'static str {
    HERE.get().map_or("", |v| &v.set)
}

/// Do all of them have it? (Up to three seconds: not on the loop.)
pub fn all() -> bool {
    HERE.get().is_none_or(|v| v.others.iter().all(|m| v.has(m)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    /// A node that answers STATUS with `says`, until it is dropped.
    fn node(l: std::net::TcpListener, says: String) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            for s in l.incoming().take(2) {
                let mut line = String::new();
                let mut s = s.unwrap();
                if BufReader::new(s.try_clone().unwrap()).read_line(&mut line).unwrap_or(0) > 0 {
                    s.write_all(format!("{says}\n").as_bytes()).unwrap();
                }
            }
        })
    }

    #[test]
    fn away_counts_by_its_last_word_and_there_by_this_one() {
        let d = std::env::temp_dir().join(format!("nadb-voters-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // An address of its own and a port the system gives to nobody: a test
        // beside this one that listens on port 0 must not take the place of
        // the node that is away.
        let pid = std::process::id();
        let (host, port) = (format!("127.{}.{}.7", 1 + (pid >> 8) % 250, pid % 256), 20_001);
        let first = std::net::TcpListener::bind((host.as_str(), port)).unwrap();
        let m = |id, kind, client_port| Member { id, kind, host: host.clone(), peer_port: 1, client_port };
        let members = [m(0, NodeKind::Data, 1), m(1, NodeKind::Data, port), m(2, NodeKind::Witness, 1)];
        let new = || Voters::new(0, &members, &d);
        let v = new();
        let at = || std::net::TcpListener::bind((host.as_str(), port)).unwrap();
        let yes = r#"{"node":1,"databases":"0D1D2W"}"#;
        let run = |v: &Voters, l, says: &str| { let t = node(l, says.into()); let h = v.has(&members[1]); t.join().unwrap(); h };

        assert!(run(&v, first, yes));
        assert!(v.has(&members[1]), "away: its last word");
        assert!(new().has(&members[1]), "also after a restart of this one");
        let mut other = members.clone();
        other[2].peer_port = 9;
        assert!(!Voters::new(0, &other, &d).has(&members[1]), "not in another cluster");
        // Joining: a link, and not a word yet.
        v.said.lock().unwrap().get_mut(&1).unwrap().0 += 1;
        assert!(!v.has(&members[1]) && !new().has(&members[1]));
        assert!(!{ let _silent = at(); v.has(&members[1]) }, "silent, and nothing said over this link");
        assert!(run(&v, at(), yes) && v.has(&members[1]));
        assert!({ let _silent = at(); v.has(&members[1]) }, "silence is no word");
        assert!(v.has(&members[1]) && new().has(&members[1]), "nor afterwards");
        for old in [r#"{"node":1}"#, r#"{"node":3,"databases":"0D1D2W"}"#, r#"{"node":1,"databases":"0D1D"}"#] {
            assert!(!run(&v, at(), old), "{old}");
            assert!(!v.has(&members[1]) && !new().has(&members[1]), "gone again, and it was an old one");
            assert!(run(&v, at(), yes));
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_name_accepted_meanwhile_is_made_later_unless_dropped() {
        let d = std::env::temp_dir().join(format!("nadb-promised-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = Promised::new(&d);
        let latin = Database { collation: "latin1_bin".into(), encrypted: true };
        p.change(|n| n.extend([("a `b\n".to_string(), latin), ("gone".into(), Database::default()), ("no".into(), Database::default())]));
        p.forget("gone");
        let p = Promised::new(&d);
        let mut seen = Vec::new();
        for ans in [r#"{"ok":true,"warnings":[["Warning",1105,"x"]]}"#, r#"{"ok":true,"ignored":"CREATE"}"#, r#"{"ok":false,"error":"busy"}"#] {
            p.make(|_| ans.into());
            assert_eq!(p.names.lock().unwrap().len(), 2, "{ans}");
        }
        p.make(|q| { seen.push(q.to_string()); if q.contains("`no`") { r#"{"ok":false,"error":"statement"}"# } else { r#"{"ok":true}"# }.into() });
        assert_eq!(seen[0], "CREATE DATABASE IF NOT EXISTS `a ``b\n` COLLATE latin1_bin ENCRYPTION 'Y'");
        assert!(p.names.lock().unwrap().is_empty() && Promised::new(&d).names.lock().unwrap().is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }
}
