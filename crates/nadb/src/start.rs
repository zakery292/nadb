//! What a start finds in a node's directory, and what it will do with it. All
//! of that is decided before the first change: a start that is refused leaves
//! every byte as it was (docs/02-write-path.md, 5).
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
pub fn look(dir: &Path, id: NodeId, kind: NodeKind) -> io::Result<Option<Look>> {
    order::ours(dir).map_err(|e| io::Error::other(format!("{}: {e}", dir.display())))?;
    if rebuild::needs_copy(dir, id, kind)? {
        return Ok(None);
    }
    let hard = wal::load_hard_state(dir)?.ok_or_else(|| damaged(format!("{} has no vote file", dir.display())))?;
    if dir.join("log").exists() {
        return Ok(Some(Look { log: None, hard, plan: Plan::Keep }));
    }
    let log = wal::read(dir)?;
    wal::check_vote(dir, &Some(hard), log.last())?;
    let plan = decide(dir, kind, log.base(), log.last().0, hard.term)?;
    Ok(Some(Look { log: Some(log), hard, plan }))
}

/// The start itself, with a directory that `look` found good.
#[allow(clippy::type_complexity)]
pub fn open(dir: &Path, id: NodeId, kind: NodeKind, segment: u64, seen: Look) -> io::Result<(HardState, Wal, (Index, Term), Vec<Entry>)> {
    let Look { log, hard, mut plan } = seen;
    let (mut wal, mut base, mut entries) = match log {
        Some(l) => Wal::open_read(dir, segment, l)?,
        None => {
            let (w, base, es) = Wal::open_with(dir, segment)?;
            let last = es.last().map_or(base, |e| (e.index, e.term));
            wal::check_vote(dir, &Some(hard), last)?;
            plan = decide(dir, kind, base, last.0, hard.term)?;
            (w, base, es)
        }
    };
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
    Ok((hard, wal, base, entries))
}

/// `base`, `last`: where the log starts and ends; `term`: the node's own.
/// Changes nothing.
pub fn decide(dir: &Path, kind: NodeKind, base: (Index, Term), last: Index, term: Term) -> io::Result<Plan> {
    let (live, copy, old) = (dir.join("store"), snapshot::incoming_dir(dir), dir.join("store.old"));
    if kind == NodeKind::Witness {
        return Ok(Plan::Keep); // (it has no rows, and never a copy)
    }
    let mut why: Vec<String> = Vec::new();
    let read = |d: &Path, full: bool| {
        if full {
            eprintln!("nadb: reading all of {} to see that it is whole", d.display());
        }
        let name = d.file_name().unwrap_or_default().to_string_lossy();
        match nadb_store::check(d, order::OURS, full) {
            Ok(c) if c < base.0 => Err(format!("{name} has the rows up to {c} only, and the log starts after index {}: what is between is missing", base.0)),
            Ok(c) => Ok(c),
            Err(e) => Err(format!("{name}: {e}")),
        }
    };
    let reaches = |d: &Path| nadb_store::checkpoint_of(d).ok().flatten();
    let mark = snapshot::read_marker(dir);
    if let Some((at, t)) = mark {
        if at == base.0 && t != base.1 {
            return Err(damaged(format!("{}: store.incoming is a copy at index {at} of term {t}, but the log starts after that index of term {}", dir.display(), base.1)));
        }
        let ahead = at > base.0 && at > last && t <= term && reaches(&live).is_none_or(|c| c < at);
        if at == base.0 || ahead {
            match read(&copy, true) {
                Ok(c) if c == at => return Ok(if ahead { Plan::Install(at, t) } else { Plan::Finish }),
                Ok(c) => why.push(format!("store.incoming is marked as a copy at index {at}, and has the rows up to {c}")),
                Err(e) => why.push(e),
            }
        }
    } else if copy.exists() {
        why.push("store.incoming is a copy without a (whole) mark".into());
    }
    if live.exists() {
        // Read it in full if anything goes that could be used in its place.
        let useful = mark.is_some_and(|m| m.0 >= base.0) || reaches(&old).is_some_and(|c| c >= base.0);
        match read(&live, useful || live.join(snapshot::MARK).exists()) {
            Ok(_) => return Ok(Plan::Keep),
            Err(e) => why.push(e),
        }
    } else {
        why.push("store missing".into());
    }
    if old.exists() {
        match read(&old, true) {
            Ok(_) if !(live.exists() && copy.exists()) => return Ok(Plan::Back),
            Ok(_) => why.push("store.old is whole and goes with the log, but both store and store.incoming are there".into()),
            Err(e) => why.push(e),
        }
    }
    Err(damaged(format!("{} has no store that is whole and goes with the log: {}", dir.display(), why.join("; "))))
}

/// Read only, too: may a node with nothing in its directory start at all?
pub fn may_be_empty(dir: &Path, others: usize, new_cluster: bool) -> Result<(), String> {
    if others == 0 && !new_cluster && !dir.join(rebuild::FOUND).exists() {
        return Err(format!("{} is empty, and there is no other node to ask. For a new cluster start it once with --new-cluster", dir.display()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
