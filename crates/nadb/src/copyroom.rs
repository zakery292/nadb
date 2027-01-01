//! A copy of another node's state that does not fit on this disk. What came of
//! it is deleted at once, so the disk is not left full, and the node asks again
//! only after a pause, or as soon as there is clearly more room. Until then it
//! says so in STATUS, in `nadb status` and in the metrics.

use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use nadb_core::{Index, Term};

/// The log goes on beside the copy, and the merges of the copy need some: with less
/// free than this before a page, the copy ends.
const KEEPS: u64 = 64 << 20;
const FIRST: Duration = Duration::from_secs(5);
const LONGEST: Duration = Duration::from_secs(300);
const LOOKS: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
struct Full {
    /// Copies that did not fit, one after another.
    tries: u32,
    /// Free bytes, without the copy.
    free: u64,
}

static FULL: Mutex<Option<Full>> = Mutex::new(None);

fn full() -> std::sync::MutexGuard<'static, Option<Full>> {
    FULL.lock().unwrap_or_else(|p| p.into_inner())
}

fn no_room(free: u64) -> io::Error {
    io::Error::new(io::ErrorKind::StorageFull, format!("{} MiB free, the copy needs more", free >> 20))
}

/// An error once the disk of `dir` is nearly full: before each page of a copy.
pub fn look(dir: &Path) -> io::Result<()> {
    match crate::room::room(dir) {
        Some((free, _)) if free < KEEPS => Err(no_room(free)),
        _ => Ok(()),
    }
}

/// How long to wait after so many copies that did not fit.
fn pause(tries: u32) -> Duration {
    (FIRST * (1 << tries.saturating_sub(1).min(10))).min(LONGEST)
}

/// Is `free` so much more than `had` that it is worth asking before the pause is over?
fn grown(had: u64, free: u64) -> bool {
    free >= had.saturating_add((had / 8).max(64 << 20))
}

/// `snapshot::fetch`, and the wait after one that did not fit. Runs on the
/// thread that copies: the node asks nobody until it returns.
pub fn fetch(addr: &str, dir: &Path) -> io::Result<(Index, Term)> {
    after(crate::snapshot::fetch(addr, dir), dir, || crate::room::room(dir).map_or(0, |r| r.0), std::thread::sleep)
}

fn after(got: io::Result<(Index, Term)>, dir: &Path, free: impl Fn() -> u64, sleep: impl Fn(Duration)) -> io::Result<(Index, Term)> {
    let Err(e) = got else {
        *full() = None;
        return got;
    };
    // (Another error, as a sender that went away, says nothing about the room.)
    if e.kind() != io::ErrorKind::StorageFull && e.kind() != io::ErrorKind::QuotaExceeded {
        return Err(e);
    }
    crate::snapshot::drop_copy(dir)?;
    let had = free();
    let tries = full().as_ref().map_or(1, |f| f.tries.saturating_add(1));
    *full() = Some(Full { tries, free: had });
    let wait = pause(tries);
    eprintln!("nadb: no room on the disk here for a copy of the other nodes' data ({e}): its part is deleted, {} MiB are free; asking again in {} s, or when there is more room", had >> 20, wait.as_secs());
    let mut waited = Duration::ZERO;
    while waited < wait && !grown(had, free()) {
        sleep(LOOKS);
        waited += LOOKS;
    }
    Err(e)
}

/// For STATUS: what the operator is to do, and how many tries did not fit.
pub fn json() -> String {
    let f = full().clone();
    let says = f.as_ref().map_or(String::new(), |f| format!("No room for a copy of the data of the other nodes ({} MiB free). This node cannot catch up until there is more. It tries again by itself ({} so far).", f.free >> 20, if f.tries == 1 { "1 try".into() } else { format!("{} tries", f.tries) }));
    format!("\"copy_no_room\":{},\"copy_no_room_says\":\"{}\"", f.map_or(0, |f| f.tries), says)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_copy_that_does_not_fit_waits_says_so_and_goes_on() {
        let dir = std::env::temp_dir().join(format!("nadb-copyroom-{}", std::process::id()));
        let inc = crate::snapshot::incoming_dir(&dir);
        let slept = Cell::new(0u64);
        let sleep = |d: Duration| slept.set(slept.get() + d.as_secs());
        for (tries, secs) in [(1, 5), (2, 10), (3, 20)] {
            std::fs::create_dir_all(&inc).unwrap();
            slept.set(0);
            assert_eq!(after(Err(no_room(0)), &dir, || 100 << 20, sleep).unwrap_err().kind(), io::ErrorKind::StorageFull);
            assert!(!inc.exists(), "what came of it is gone");
            assert_eq!(slept.get(), secs);
            assert!(json().starts_with(&format!("\"copy_no_room\":{tries},\"copy_no_room_says\":\"No room")), "{}", json());
        }
        // (A sender that is away: no wait here, and the disk is still too small.)
        slept.set(0);
        assert!(after(Err(io::ErrorKind::ConnectionRefused.into()), &dir, || 0, sleep).is_err());
        assert!(slept.get() == 0 && json().contains(":3,"));
        // There is room after two seconds: it does not wait for the rest.
        let free = || if slept.get() < 2 { 100 << 20 } else { 200 << 20 };
        assert!(after(Err(no_room(0)), &dir, free, sleep).is_err());
        assert_eq!(slept.get(), 2);
        assert!(after(Ok((7, 1)), &dir, || 0, sleep).is_ok());
        assert_eq!(json(), "\"copy_no_room\":0,\"copy_no_room_says\":\"\"");
        assert_eq!((pause(7), pause(u32::MAX)), (LONGEST, LONGEST));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
