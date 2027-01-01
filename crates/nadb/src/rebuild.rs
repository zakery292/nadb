//! A node whose directory is empty (docs/02-write-path.md, 5; parts.rs says
//! when it is).
//!
//! It cannot know whether it is new or has lost what was there, and with it
//! what it had confirmed and whom it had voted for. So it neither votes nor
//! confirms anything, and is not even on the peer port, until it has a state
//! from the others that covers all of that:
//!
//! - It asks every member (`REBUILD id start` on the client port, `start` made
//!   up anew at each start). The Peacekeeper then counts nothing the node
//!   ever said and logs an entry (nadb-core, `on_rebuild`). Once that is
//!   durable by a majority without the node, a state from there on has every
//!   write the node may have helped to confirm.
//! - It takes its vote for spent in every term up to the highest it was told
//!   of. That is enough: who had its vote in term T had T on its disk before
//!   it asked. With up to three members, the entry above was confirmed by all
//!   that can matter, after the files were lost, and nobody confirms an entry
//!   of a term below its own: so no candidate was past the Peacekeeper's term.
//!   With more, one that did not confirm may be, and all have to be heard.
//! - The file `incomplete` is there until all of the new files are on the
//!   disk; a start that finds it begins again.
//!
//! Only a person knows that a cluster is new: `--new-cluster`, or a file
//! `new-cluster` in the directory (`nadb install` makes it), which is gone
//! with the first start.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use nadb_core::{HardState, Index, Node, NodeId, NodeKind, Term};
use nadb_store::disk::{self, File};
use nadb_store::still::Still;

use crate::cluster::Member;
use crate::parts::{self, Dir};
use crate::{snapshot, wal};

const NOTE: &str = "incomplete";
pub const FOUND: &str = "new-cluster";
const TEXT: &[u8] = b"This node has no whole copy of the data yet. It gets one from the others, or starts again if it is stopped before.\n";

fn clear(dir: &Path) -> io::Result<()> {
    snapshot::drop_copy(dir)?;
    for d in ["store", "store.old", "wal"] {
        match disk::remove_dir_all(&dir.join(d)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    for f in ["stopped-clean", "node", "node.tmp", "hardstate", "hardstate.tmp", "logbase", "logbase.tmp", "flushed", "flushed.tmp", "promise", "promise.tmp"] {
        match disk::remove_file(&dir.join(f)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    disk::sync_dir(dir)
}

/// From here on the directory is one to be filled, whatever is in it.
pub fn begin(dir: &Path) -> io::Result<()> {
    if !dir.join(NOTE).exists() {
        let mut f = File::create(&dir.join(NOTE))?;
        io::Write::write_all(&mut f, TEXT)?;
        f.sync_all()?;
        disk::sync_dir(dir)?;
    }
    clear(dir)
}

/// Will a start get a copy (or found a cluster, if told so)? An error: it
/// must not start at all.
pub fn needs_copy(dir: &Still, id: NodeId, kind: NodeKind) -> io::Result<bool> {
    if dir.has("log")? {
        // (Until 27 December 2026 the whole log was that file. Nothing takes
        // it over: such data has no number for the order of its texts either.)
        return Err(wal::damaged(format!("{dir} has a file `log`, the log of a very old version, which this one does not read")));
    }
    Ok(dir.has(NOTE)? && filling(dir)? || parts::look(dir, id, kind)? == Dir::Empty)
}

/// Is what lies beside the note not whole yet, and never in use? Only then may
/// it go. The vote file says that all is there as the last step before the
/// note goes (`fill`): from then on the note means nothing.
fn filling(dir: &Still) -> io::Result<bool> {
    if wal::vote_says_whole(dir)? {
        return Ok(false);
    }
    let w = dir.sub("wal");
    for name in w.names()?.unwrap_or_default() {
        if w.read(&name)?.is_some_and(|b| !b.is_empty()) {
            return Err(wal::damaged(format!("{dir} has the file `{NOTE}`, of a node that was never in use, and a log with entries")));
        }
    }
    Ok(true)
}

/// The first node files of a new cluster, all of them.
pub fn found(dir: &Path, id: NodeId, kind: NodeKind) -> io::Result<()> {
    begin(dir)?;
    drop_file(dir, crate::waiting::FILE)?; // (of a cluster before)
    crate::order::claim(dir).map_err(io::Error::other)?;
    wal::save_hard_state(dir, &HardState::default())?;
    fill(dir, id, kind)
}

/// The rest, once vote, base and store are there; only then is it whole.
fn fill(dir: &Path, id: NodeId, kind: NodeKind) -> io::Result<()> {
    drop(wal::Wal::open(dir)?);
    parts::seal(dir, id, kind)?;
    drop_file(dir, NOTE)
}

fn drop_file(dir: &Path, name: &str) -> io::Result<()> {
    if dir.join(name).exists() {
        disk::remove_file(&dir.join(name))?;
        disk::sync_dir(dir)?;
    }
    Ok(())
}

/// The new state is in place (a data node's in `store.incoming`): make the
/// node's other files, and only then is it whole.
pub fn complete(dir: &Path, me: NodeId, kind: NodeKind, base: (Index, Term), spent: Term) -> io::Result<()> {
    wal::save_base(dir, base)?;
    // (Its own vote: nobody else gets one in that term, and it does not stand
    // in it.)
    wal::save_hard_state(dir, &HardState { term: spent, voted_for: Some(me) })?;
    if kind == NodeKind::Data {
        snapshot::swap(dir)?;
        // (Waits: what was there is an empty store, and the start goes on in this
        // process, which looks for store.old and removes it too. With both at it
        // one finds it gone, and the node ends.)
        snapshot::settled(dir, true)?;
    }
    disk::sync_dir(dir)?;
    fill(dir, me, kind)
}

/// What one member says.
struct Said {
    term: Term,
    /// The entry logged for us, once it is durable; the durable end and its term.
    ready: Option<(Index, (Index, Term))>,
}

fn ask(m: &Member, me: NodeId, start: u64) -> Result<Said, String> {
    let r = crate::request_wait(&m.client_addr(), &format!("REBUILD {me} {start}"), Duration::from_secs(3)).map_err(|e| format!("node {} does not answer ({e})", m.id))?;
    let word = |k| crate::field(&r, k).and_then(|v| v.parse::<u64>().ok());
    // (An older version knows no REBUILD.)
    let (Some(term), true) = (word("term"), word("start") == Some(start)) else {
        return Err(format!("node {} says {}", m.id, crate::field(&r, "error").unwrap_or("nothing of use")));
    };
    let ready = (crate::field(&r, "ready") == Some("true")).then(|| Some((word("barrier")?, (word("durable")?, word("durable_term")?)))).flatten();
    Ok(Said { term, ready })
}

/// Before anything of the node is read: see to it that its files are whole.
pub fn prepare(dir: &Path, me: &Member, cluster: &[Member], new_cluster: bool) -> Result<(), String> {
    let err = |e: io::Error| format!("{}: {}", dir.display(), e);
    let others: Vec<&Member> = cluster.iter().filter(|m| m.id != me.id).collect();
    if !needs_copy(&dir.into(), me.id, me.kind).map_err(|e| e.to_string())? {
        return drop_file(dir, NOTE).and_then(|_| drop_file(dir, FOUND)).map_err(err);
    }
    if new_cluster || dir.join(FOUND).exists() {
        // The one mistake this can catch: it is not new.
        let has = |m: &&&Member| {
            let r = crate::request_wait(&m.client_addr(), "STATUS", Duration::from_secs(1)).ok();
            r.and_then(|r| crate::field(&r, "last")?.parse::<u64>().ok()).is_some_and(|n| n > 0)
        };
        match others.iter().find(has) {
            None => {
                found(dir, me.id, me.kind).map_err(err)?;
                eprintln!("nadb: a new cluster, as told");
                return drop_file(dir, FOUND).map_err(err);
            }
            Some(m) => eprintln!("nadb: told that this is a new cluster, but node {} has a log already: getting a copy from the others", m.id),
        }
    }
    crate::start::may_be_empty(&dir.into(), others.len(), new_cluster)?;
    begin(dir).map_err(err)?;
    crate::order::claim(dir)?;
    eprintln!("nadb: {} has no data of this node: it does not vote and confirms nothing until it has a copy from the others. (If this is a NEW cluster, start every node once with --new-cluster. Never do that to a node that has lost its files.)", dir.display());
    let start = u64::from_le_bytes(crate::link::random().map_err(err)?);
    let mut terms: BTreeMap<NodeId, Term> = BTreeMap::new();
    let mut told: Option<(Instant, String)> = None;
    loop {
        let all: Vec<(&Member, Result<Said, String>)> = std::thread::scope(|s| {
            let asked: Vec<_> = others.iter().map(|m| (*m, s.spawn(|| ask(m, me.id, start)))).collect();
            asked.into_iter().map(|(m, t)| (m, t.join().unwrap_or_else(|_| Err("the question failed".into())))).collect()
        });
        let mut why: Vec<String> = Vec::new();
        let mut from = None;
        for (m, r) in all {
            match r {
                Ok(s) => {
                    let t = terms.entry(m.id).or_default();
                    *t = s.term.max(*t);
                    from = from.or(s.ready.map(|r| (m, r)));
                }
                Err(e) => why.push(e),
            }
        }
        let missing: Vec<String> = others.iter().filter(|m| !terms.contains_key(&m.id)).map(|m| m.id.to_string()).collect();
        if from.is_none() {
            why.push("no Peacekeeper that a majority without this node follows (nadb log compare shows how far each one is)".into());
        } else if terms.len() < Node::rebuild_hears(cluster.len()) {
            // One that is down may have had our vote in a later term.
            why.push(format!("with more than three nodes every one has to be heard first; missing: {}", missing.join(", ")));
            from = None;
        }
        if let Some((m, (barrier, durable))) = from {
            let spent = |t: Term| terms.values().copied().max().unwrap_or(0).max(t);
            let got = if me.kind == NodeKind::Data { crate::copyroom::fetch(&m.client_addr(), dir) } else { Ok(durable) };
            match got {
                Ok(base) if base.0 >= barrier => {
                    complete(dir, me.id, me.kind, base, spent(base.1)).map_err(err)?;
                    eprintln!("nadb: this node has all data up to entry {} from node {}, and votes again after term {}", base.0, m.id, spent(base.1));
                    return drop_file(dir, FOUND).map_err(err);
                }
                Ok(base) => why.push(format!("node {} sent its state at entry {}, before {barrier}", m.id, base.0)),
                Err(e) => why.push(format!("copying from node {}: {e}", m.id)),
            }
        }
        let why = why.join("; ");
        if told.as_ref().map_or(true, |(at, w)| at.elapsed() >= Duration::from_secs(if *w == why { 60 } else { 5 })) {
            eprintln!("nadb: still waiting for a copy: {why}");
            told = Some((Instant::now(), why));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
