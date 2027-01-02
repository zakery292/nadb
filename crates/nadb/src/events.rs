//! When scheduled events run (docs/22-events.md). Only the Peacekeeper asks
//! whether one is due, and first writes into the log that this moment of it
//! is taken (nadb_sql::events::claim). Once a majority has that, a thread
//! runs the body, as a connection of the event's definer would. So a moment
//! runs at most once, whoever leads: one whose claim was confirmed just
//! before this node ended is lost, and never run twice.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex, OnceLock};

use nadb_sql::ast::Stmt;
use nadb_sql::catalog::Catalog;
use nadb_sql::events::{Claim, Due, Event, Events};

use crate::answer::{Answer, Reply};

/// So many bodies run at a time; what is due beyond them waits.
const MOST: usize = 16;

/// What the bodies connect to.
pub static HOME: OnceLock<(Vec<crate::cluster::Member>, nadb_core::NodeId)> = OnceLock::new();

/// The events that run on this node, by `db.name in lower case`.
static RUNNING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn running<T>(f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    f(RUNNING.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_default())
}

#[derive(Default)]
pub struct Timer {
    /// The events that `next` is of.
    seen: Option<Arc<Events>>,
    /// Nothing is due before this second.
    next: i64,
    /// The last moment known to be taken, and of which state of the event.
    taken: HashMap<String, (String, i64)>,
    asking: Option<(Arc<Event>, Claim, std::sync::mpsc::Receiver<Answer>)>,
}

impl Timer {
    /// This node does not lead (any more).
    pub fn stop(&mut self) {
        if let Some((e, Claim { slot: Some(_), .. }, _)) = &self.asking {
            eprintln!("nadb: event {}: this node no longer leads and does not know whether its last moment was taken; if it was, it does not run", e.name);
        }
        *self = Timer::default();
    }

    /// Asked at every turn of the loop while this node leads and its catalog
    /// is that of everything confirmed: the statement to put in line.
    pub fn turn(&mut self, cat: &Catalog, now: i64) -> Option<(Stmt, Reply)> {
        if cat.events.is_empty() && self.asking.is_none() {
            return None;
        }
        if let Some((event, claim, back)) = &self.asking {
            let said = match back.try_recv() {
                Err(TryRecvError::Empty) => return None,
                a => a.ok().filter(|a| a.as_str().starts_with("{\"ok\":true")).map(|a| crate::field(a.as_str(), "affected") == Some("1")),
            };
            self.next = now;
            match said {
                Some(runs) => {
                    let to = claim.slot.unwrap_or(i64::MAX);
                    self.taken.insert(claim.name.clone(), (claim.of.clone(), to));
                    if runs {
                        start(event.clone(), claim.name.clone());
                    }
                }
                // (Not now: again in a second.)
                None => self.next = now + 1,
            }
            self.asking = None;
        }
        if !self.seen.as_ref().is_some_and(|s| Arc::ptr_eq(s, &cat.events)) {
            self.seen = Some(cat.events.clone());
            self.taken.retain(|k, (of, _)| cat.events.get(k).is_some_and(|e| e.altered == *of));
            self.next = now;
        }
        if now < self.next {
            return None;
        }
        let (mut next, full) = (i64::MAX, running(|r| r.len() >= MOST));
        for (name, e) in cat.events.iter() {
            let taken = self.taken.get(name).filter(|t| t.0 == e.altered).map(|t| t.1);
            let (slot, over) = match e.due(now, taken) {
                Due::Wait(t) => {
                    next = next.min(t.unwrap_or(i64::MAX));
                    continue;
                }
                // (One that still runs holds its next moment back.)
                Due::Now(..) if full || running(|r| r.contains(name)) => {
                    next = next.min(now + 1);
                    continue;
                }
                Due::Now(t, over) => (Some(t), over),
                // (Said already, and not yet in this catalog.)
                Due::Over if taken == Some(i64::MAX) => continue,
                Due::Over => (None, true),
            };
            let claim = Claim { name: name.clone(), of: e.altered.clone(), slot, over };
            let (reply, back) = crate::answer::channel();
            self.asking = Some((e.clone(), claim.clone(), back));
            return Some((Stmt::EventDue(Box::new(claim)), reply));
        }
        self.next = next;
        None
    }
}

fn start(event: Arc<Event>, name: String) {
    struct Runs(String);
    impl Drop for Runs {
        fn drop(&mut self) {
            running(|r| r.remove(&self.0));
        }
    }
    running(|r| r.insert(name.clone()));
    let here = Runs(name);
    let said = event.name.clone();
    let work = move || {
        let _here = here;
        crate::prio::background();
        let Some((members, me)) = HOME.get() else { return };
        // (As MySQL's error log: nobody else is told.)
        if let Err((code, e)) = crate::mysql::run_event(&event, members.clone(), *me) {
            eprintln!("nadb: event {} of '{}' failed: {} ({})", event.name, event.runs.definer, e, code);
        }
    };
    if let Err(e) = crate::limits::thread("event", crate::STACK, work) {
        eprintln!("nadb: event {} did not run: no thread for it: {}", said, e);
    }
}
