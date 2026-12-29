//! What a start finds in a node's directory, and what it will do with it. All
//! of that is decided before the first change, in two phases: `look`, with a
//! `Still`, a directory that can only be read, and then `open`, which gets
//! what `look` found and is the first to write. So a start that is refused
//! leaves every byte as it was (docs/02-write-path.md, 5).
//!
//! Taking over a copy of the state (snapshot.rs) may have been cut off at any
//! step. Up to three stores are there then: `store`, the copy in
//! `store.incoming` (its file SNAPSHOT says that it was whole and synced, and
//! of which entry it is), and the one before in `store.old`. The rule: none
//! of them goes, and none is used, before what stays was opened and read in
//! full and goes with the log; what cannot help any more may go without that.

use std::io;
use std::path::Path;

use nadb_core::{Entry, HardState, Index, NodeId, NodeKind, Term};
use nadb_store::disk;
use nadb_store::still::Still;

use crate::parts;
use crate::wal::{self, damaged, Wal};
use crate::{order, rebuild, snapshot};

/// Which store it is to be.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Plan {
    /// The one in place. Copies beside it go.
    Keep,
    /// The log starts after the copy: put that in place.
    Finish,
    /// The copy is ahead of the log, which may have been emptied for it
    /// already: the log base first, then as `Finish`. (Dropping the copy then
    /// was to forget entries that this node had confirmed.)
    Install(Index, Term),
    /// Back to the one before: the newer one is not whole.
    Back,
}

/// A directory that a node can start with, as it was found.
pub struct Look {
    /// (None: a log in one file, of a very old version.)
    log: Option<wal::Found>,
    hard: HardState,
    plan: Plan,
}

/// None: it is empty, or was never filled, and gets a copy (rebuild.rs). An
/// error: the node must not start. Changes nothing.
pub fn look(dir: &Still, id: NodeId, kind: NodeKind) -> io::Result<Option<Look>> {
    order::ours(dir).map_err(|e| if e.contains("Nothing was changed") { io::Error::other(e) } else { damaged(e) })?;
    if rebuild::needs_copy(dir, id, kind)? {
        return Ok(None);
    }
    let hard = wal::read_vote(dir)?.ok_or_else(|| damaged(format!("{dir} has no vote file")))?;
    if dir.has("log")? {
        return Ok(Some(Look { log: None, hard, plan: Plan::Keep }));
    }
    let log = wal::read(dir)?;
    wal::check_vote(dir, &Some(hard), log.last())?;
    log.check_vote_file(dir)?;
    let plan = decide(dir, kind, &log, hard.term)?;
    Ok(Some(Look { log: Some(log), hard, plan }))
}

/// The start itself, with a directory that `look` found good.
#[allow(clippy::type_complexity)]
pub fn open(dir: &Path, id: NodeId, kind: NodeKind, segment: u64, seen: Look) -> io::Result<(HardState, Wal, (Index, Term), Vec<Entry>)> {
    let Look { log, hard, mut plan } = seen;
    let still = Still::from(dir);
    let log = match log {
        Some(l) => l,
        None => {
            drop(Wal::open_with(dir, segment)?);
            let l = wal::read(&still)?;
            wal::check_vote(&still, &Some(hard), l.last())?;
            plan = decide(&still, kind, &l, hard.term)?;
            l
        }
    };
    // (After a kill the vote may be in the kernel's memory only.)
    if wal::load_hard_state(dir)? != Some(hard) {
        return Err(io::Error::other("the vote file changed while this node started"));
    }
    let (mut wal, mut base, mut entries) = Wal::open_read(dir, segment, log)?;
    match plan {
        Plan::Keep if kind == NodeKind::Witness => {}
        Plan::Keep => {
            snapshot::drop_copy(dir)?;
            snapshot::settled(dir, true)?;
        }
        Plan::Finish | Plan::Install(..) => {
            if let Plan::Install(at, term) = plan {
                eprintln!("nadb: the copy of the state at index {at} was not in use yet, and the log ends before it: taking it over now");
                wal.install_base((at, term))?;
                (base, entries) = ((at, term), Vec::new());
            } else {
                eprintln!("nadb: finishing the install of a snapshot at index {}", base.0);
            }
            wal.store_is(0)?;
            snapshot::swap(dir)?;
            snapshot::settled(dir, true)?;
        }
        Plan::Back => {
            let live = dir.join("store");
            eprintln!("nadb: the store that was to replace store.old is not whole; the log goes on from store.old, so that is used again");
            // (The other one stays until the next start has read this one.)
            if live.exists() {
                disk::rename(&live, &snapshot::incoming_dir(dir))?;
            }
            disk::rename(&dir.join("store.old"), &live)?;
            disk::sync_dir(dir)?;
        }
    }
    parts::seal(dir, id, kind)?;
    wal.voted(wal::vote_counter(&still)?)?;
    Ok((hard, wal, base, entries))
}

/// `term`: the node's own.
fn decide(dir: &Still, kind: NodeKind, log: &wal::Found, term: Term) -> io::Result<Plan> {
    let (base, last) = (log.base(), log.last().0);
    let (live, copy, old) = (dir.sub("store"), dir.sub("store.incoming"), dir.sub("store.old"));
    if kind == NodeKind::Witness {
        return Ok(Plan::Keep); // (it has no rows, and never a copy)
    }
    let mut why: Vec<String> = Vec::new();
    let read = |name: &str, full: bool| {
        let d = dir.sub(name);
        if full {
            eprintln!("nadb: reading all of {d} to see that it is whole");
        }
        match nadb_store::check(&d, order::OURS, full) {
            Ok(is) if is.checkpoint < base.0 => Err(format!("{name} has the rows up to {} only, and the log starts after index {}: what is between is missing, or its MANIFEST is an old one", is.checkpoint, base.0)),
            Ok(is) if is.number < log.number() && name != "store.incoming" => Err(format!("the MANIFEST of {name} is an old one: it counts {} files, and there were {} when the log base was written", is.number, log.number())),
            Ok(is) => Ok(is.checkpoint),
            Err(e) => Err(format!("{name}: {e}")),
        }
    };
    let reaches = |d: &Still| nadb_store::checkpoint_of(d.clone()).ok().flatten();
    let mark = snapshot::read_marker(dir);
    if let Some((at, t)) = mark {
        if at == base.0 && t != base.1 {
            return Err(damaged(format!("{}: store.incoming is a copy at index {at} of term {t}, but the log starts after that index of term {}", dir, base.1)));
        }
        let ahead = at > base.0 && at > last && t <= term && reaches(&live).is_none_or(|c| c < at);
        if at == base.0 || ahead {
            match read("store.incoming", true) {
                Ok(c) if c == at => return Ok(if ahead { Plan::Install(at, t) } else { Plan::Finish }),
                Ok(c) => why.push(format!("store.incoming is marked as a copy at index {at}, and has the rows up to {c}")),
                Err(e) => why.push(e),
            }
        }
    } else if copy.exists()? {
        why.push("store.incoming is a copy without a (whole) mark".into());
    }
    if live.exists()? {
        // Read it in full if anything goes that could be used in its place.
        let useful = mark.is_some_and(|m| m.0 >= base.0) || reaches(&old).is_some_and(|c| c >= base.0);
        match read("store", useful || live.has(snapshot::MARK)?) {
            Ok(_) => return Ok(Plan::Keep),
            Err(e) => why.push(e),
        }
    } else {
        why.push("store missing".into());
    }
    if old.exists()? {
        match read("store.old", true) {
            Ok(_) if !(live.exists()? && copy.exists()?) => return Ok(Plan::Back),
            Ok(_) => why.push("store.old is whole and goes with the log, but both store and store.incoming are there".into()),
            Err(e) => why.push(e),
        }
    }
    Err(damaged(format!("{} has no store that is whole and goes with the log: {}", dir, why.join("; "))))
}

/// May a node with nothing in its directory start at all?
pub fn may_be_empty(dir: &Still, others: usize, new_cluster: bool) -> Result<(), String> {
    if others == 0 && !new_cluster && !dir.has(rebuild::FOUND).unwrap_or(true) {
        return Err(format!("{} is empty, and there is no other node to ask. For a new cluster start it once with --new-cluster", dir));
    }
    Ok(())
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
