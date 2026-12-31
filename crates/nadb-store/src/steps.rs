//! Long work that goes on beside the use of a store, such as what a newer
//! nadb works out about old files. Each step has a name and says how far it
//! is: for the log, `nadb status`, `nadb upgrade` and the metrics.

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Step {
    pub name: &'static str,
    pub files: u64,
    pub of_files: u64,
    pub bytes: u64,
    pub of_bytes: u64,
    pub began: Instant,
    /// When it last came further.
    pub moved: Instant,
    pub over: bool,
    /// What went wrong first, but anything serious before all else; it may go
    /// on with the rest.
    pub failed: Option<String>,
    /// `failed` is more than work not done: the node itself is in danger.
    pub serious: bool,
    /// How many things went wrong, and the last of them.
    pub errors: u64,
    pub last: Option<String>,
}

static STEPS: Mutex<Vec<Step>> = Mutex::new(Vec::new());

fn all() -> std::sync::MutexGuard<'static, Vec<Step>> {
    STEPS.lock().unwrap_or_else(|p| p.into_inner())
}

/// A step begins (one of the same name before it is forgotten).
pub fn begin(name: &'static str, of_files: u64, of_bytes: u64) {
    let now = Instant::now();
    let mut s = all();
    s.retain(|s| s.name != name);
    s.push(Step { name, files: 0, of_files, bytes: 0, of_bytes, began: now, moved: now, over: false, failed: None, serious: false, errors: 0, last: None });
}

/// It is of no use any more.
pub fn forget(name: &str) {
    all().retain(|s| s.name != name);
}

pub fn change(name: &str, f: impl FnOnce(&mut Step)) {
    if let Some(s) = all().iter_mut().find(|s| s.name == name) {
        f(s);
        s.moved = Instant::now();
    }
}

pub fn list() -> Vec<Step> {
    all().clone()
}

impl Step {
    pub fn fail(&mut self, serious: bool, what: String) {
        self.errors += 1;
        if self.failed.is_none() || serious && !self.serious {
            (self.failed, self.serious) = (Some(what.clone()), serious);
        }
        self.last = Some(what);
    }

    /// Per thousand.
    pub fn part(&self) -> u64 {
        if self.of_bytes == 0 { 1000 } else { (self.bytes.min(self.of_bytes) as u128 * 1000 / self.of_bytes as u128) as u64 }
    }

    /// How long the rest takes at the pace so far; None while that says little.
    pub fn left(&self) -> Option<Duration> {
        let took = self.moved.duration_since(self.began).as_secs_f64();
        if self.over || took < 10.0 || self.part() < 10 {
            return None;
        }
        Some(Duration::from_secs_f64(took / self.bytes as f64 * self.of_bytes.saturating_sub(self.bytes) as f64))
    }
}
