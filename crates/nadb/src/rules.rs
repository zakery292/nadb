//! Which tables hold what their expressions give now (nadb_sql::rules): the
//! Peacekeeper's part. It renews the mark of the whole when it takes over,
//! looks through the tables that are not known to be clean, one after the
//! other beside all other work, tells of what it finds, and marks the clean
//! ones. Every node reads the marks for itself (`judge`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{prefix, Catalog, TableDef};
use nadb_sql::rules::{Look, Step};

use crate::answer::Answer;

/// The terms of the log as this node applied it: of the last entry, and of
/// the last one of another term before it. None: not known.
#[derive(Clone, Copy, Default)]
pub struct Terms {
    pub before: Option<u64>,
    pub last: Option<u64>,
}

impl Terms {
    /// Everything before is not known: a start, a copied state, a rollback.
    pub fn from(last: Option<u64>) -> Terms {
        Terms { before: None, last }
    }

    /// One more entry; is it of another term?
    pub fn apply(&mut self, term: u64) -> bool {
        if self.last == Some(term) {
            return false;
        }
        *self = Terms { before: self.last, last: Some(term) };
        true
    }
}

/// A slice of work, and how much longer the rest after it is: a quarter of
/// one core at most, whatever the size of the table.
const SLICE: Duration = Duration::from_millis(5);
const REST: u32 = 3;
/// Clean tables are marked together (a mark is an entry in the log).
const TOGETHER: Duration = Duration::from_secs(1);
/// A table with other values is looked at again after so long, or a hundred
/// times as long as it took: an UPDATE may have mended it.
const AGAIN: Duration = Duration::from_secs(600);

struct Found {
    told: Vec<String>,
    rows: u64,
    took: Duration,
}

struct Looking {
    id: u32,
    epoch: u64,
    name: String,
    stop: Arc<AtomicBool>,
    found: Receiver<Found>,
}

#[derive(Default)]
pub struct Looker {
    looking: Option<Looking>,
    /// The marks on their way.
    writing: Option<Receiver<Answer>>,
    clean: Vec<(u32, u64)>,
    since: Option<Instant>,
    /// Tables that hold other values: when to look again, and what was told.
    other: HashMap<u32, (Instant, Vec<String>)>,
    /// Not before this (a thread or a mark failed).
    wait: Option<Instant>,
}

impl Looker {
    /// This node does not lead (any more).
    pub fn stop(&mut self) {
        if let Some(l) = &self.looking {
            l.stop.store(true, Ordering::Relaxed);
        }
        if self.looking.is_some() || self.writing.is_some() || !self.other.is_empty() || !self.clean.is_empty() {
            *self = Looker::default();
        }
    }

    /// The Peacekeeper, whose catalog and state are those of now, in `term`:
    /// what it is to run next, and where its answer comes.
    pub fn turn(&mut self, cat: &Catalog, term: u64, before: Option<u64>, view: impl FnOnce() -> Option<nadb_store::View>) -> Option<(Stmt, crate::answer::Reply)> {
        if let Some(w) = &self.writing {
            match w.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Ok(a) if a.as_str().starts_with("{\"ok\":true") => {}
                _ => self.wait = Some(Instant::now() + Duration::from_secs(1)),
            }
            self.writing = None;
        }
        if self.wait.is_some_and(|w| Instant::now() < w) || cat.unfinished.is_some() {
            return None;
        }
        self.wait = None;
        let judged = cat.judged.as_ref()?;
        let Some(epoch) = judged.epoch else {
            // (Should it not help, not at every turn of the loop.)
            self.wait = Some(Instant::now() + Duration::from_millis(50));
            return Some(self.write(term, before, Vec::new()));
        };
        self.found(epoch);
        if self.looking.is_none() {
            let now = Instant::now();
            let due = |t: &&Arc<TableDef>| !self.clean.contains(&(t.id, epoch)) && self.other.get(&t.id).is_none_or(|(at, _)| *at <= now);
            if let Some(t) = judged.open.iter().find(due).cloned() {
                match view() {
                    Some(v) => self.look(t, epoch, v),
                    None => self.wait = Some(now + Duration::from_secs(1)),
                }
            }
        }
        let over = self.looking.is_none() || self.since.is_some_and(|s| s.elapsed() >= TOGETHER);
        if over && !self.clean.is_empty() {
            self.since = None;
            let clean = std::mem::take(&mut self.clean);
            return Some(self.write(term, before, clean));
        }
        None
    }

    fn write(&mut self, term: u64, before: Option<u64>, clean: Vec<(u32, u64)>) -> (Stmt, crate::answer::Reply) {
        let (reply, back) = crate::answer::channel();
        self.writing = Some(back);
        (Stmt::Rules(Step { term, before, clean }), reply)
    }

    /// Is the table that is being looked through done?
    fn found(&mut self, epoch: u64) {
        let Some(l) = &self.looking else { return };
        if l.epoch != epoch {
            l.stop.store(true, Ordering::Relaxed);
        }
        let found = match l.found.try_recv() {
            Err(TryRecvError::Empty) => return,
            f => f,
        };
        let l = self.looking.take().unwrap();
        let Ok(f) = found else {
            // (It stopped, or it failed: then it is not clean.)
            if !l.stop.load(Ordering::Relaxed) {
                self.other.insert(l.id, (Instant::now() + AGAIN, Vec::new()));
            }
            return;
        };
        if f.told.is_empty() {
            if self.other.remove(&l.id).is_some_and(|(_, told)| !told.is_empty()) {
                eprintln!("nadb: {}: all {} rows hold the values this version works out", l.name, f.rows);
            }
            self.since.get_or_insert_with(Instant::now);
            // (Of the epoch it was read in.)
            self.clean.push((l.id, l.epoch));
            return;
        }
        if self.other.get(&l.id).is_none_or(|(_, told)| *told != f.told) {
            f.told.iter().for_each(|t| eprintln!("nadb: {}: {}", l.name, t));
        }
        self.other.insert(l.id, (Instant::now() + AGAIN.max(f.took * 100), f.told));
    }

    fn look(&mut self, t: Arc<TableDef>, epoch: u64, view: nadb_store::View) {
        let (tx, found) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        self.looking = Some(Looking { id: t.id, epoch, name: t.name.clone(), stop: stop.clone(), found });
        // (The stack of a statement: expressions are worked out.)
        let started = nadb_store::threads::detached(thread::Builder::new().name("rules".into()).stack_size(crate::STACK), move || {
            crate::prio::background();
            let began = Instant::now();
            let mut look = Look::new(&t);
            let mut slice = Instant::now();
            for (_, v) in view.range(&prefix(t.id, 0), Some(&prefix(t.id, 1))) {
                look.row(&v);
                let busy = slice.elapsed();
                if busy >= SLICE {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(busy.min(SLICE * 10) * REST);
                    slice = Instant::now();
                }
            }
            let _ = tx.send(Found { told: look.told(), rows: look.rows, took: began.elapsed() });
        });
        if let Err(e) = started {
            // (Then the channel is closed: looked at again later.)
            crate::server::no_thread("rules", &e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Terms;

    #[test]
    fn the_terms_of_a_log() {
        let mut t = Terms::from(Some(3));
        assert!(!t.apply(3));
        assert_eq!((t.before, t.last), (None, Some(3)));
        assert!(t.apply(5));
        assert_eq!((t.before, t.last), (Some(3), Some(5)));
        assert!(!t.apply(5));
        assert_eq!(t.before, Some(3));
        let mut t = Terms::from(None);
        assert!(t.apply(4));
        assert_eq!((t.before, t.last), (None, Some(4)));
    }
}
