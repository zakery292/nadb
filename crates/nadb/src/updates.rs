//! Release notices for logged-in consoles. Only an account reading HTTP
//! status can start a check. The request never waits for disk or the network.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::fetch::Web;
use crate::upgrade::{newest, Version, RELEASES};
use nadb_store::disk;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
static FILE: OnceLock<PathBuf> = OnceLock::new();
static NOTICE: Mutex<Notice> = Mutex::new(Notice { next: None, newer: None });

struct Notice {
    next: Option<Instant>,
    newer: Option<Version>,
}

pub fn enable(dir: &Path) {
    let _ = FILE.set(dir.join("release-check"));
}

/// Reserve the next check before starting it, even when many pages poll at once.
pub fn available() -> Option<Version> {
    let path = FILE.get()?;
    let mut n = NOTICE.lock().ok()?;
    let now = Instant::now();
    if n.next.is_none_or(|t| now >= t) {
        *n = Notice { next: Some(now + DAY), newer: None };
        let _ = crate::limits::thread("release-check", crate::server::SMALL_STACK * 2, move || {
            crate::prio::background();
            let result = check(path, || {
                let until = Instant::now() + Duration::from_secs(5);
                newest(&Web::new().ok()?.until(until), RELEASES).ok()
            });
            if let (Ok(result), Ok(mut n)) = (result, NOTICE.lock()) {
                *n = result;
            }
        });
    }
    n.newer.clone()
}

/// Keep the time of the attempt across restarts. An empty file means no
/// answer. If we cannot record the attempt, do not make the request.
fn check(path: &Path, ask: impl FnOnce() -> Option<Version>) -> std::io::Result<Notice> {
    let running = Version::read(env!("CARGO_PKG_VERSION"));
    let notice = |v: Option<Version>, after| Notice {
        next: Some(Instant::now() + after),
        newer: v.filter(|v| running.as_ref().is_some_and(|ours| v > ours)),
    };
    match path.symlink_metadata() {
        Ok(m) => {
            if !m.is_file() || m.len() > 40 {
                return Ok(notice(None, DAY));
            }
            let age = m.modified()?.elapsed().unwrap_or_default();
            if age < DAY {
                let v = Version::read(&std::fs::read_to_string(path)?);
                return Ok(notice(v, DAY - age));
            }
            disk::remove_file(path)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let record = disk::File::create(path)?;
    record.sync_all()?;
    disk::sync_parent(path)?;
    let release = ask();
    if let Some(v) = &release {
        record.write_all_at(v.to_string().as_bytes(), 0)?;
    }
    Ok(notice(release, DAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_does_not_ask_again_even_after_a_failure() {
        let dir = std::env::temp_dir().join(format!("nadb-notice-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("check");
        let again = || panic!("asked twice");
        assert!(check(&path, || None).unwrap().newer.is_none());
        assert!(check(&path, again).unwrap().newer.is_none());
        let expire = || std::fs::File::options().write(true).open(&path).unwrap()
            .set_modified(std::time::SystemTime::now() - DAY).unwrap();
        for version in ["0.0.1", env!("CARGO_PKG_VERSION"), "987.1.2"] {
            expire();
            let expected = (version == "987.1.2").then(|| Version::read(version).unwrap());
            assert_eq!(check(&path, || Version::read(version)).unwrap().newer, expected);
            assert_eq!(check(&path, again).unwrap().newer, expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
