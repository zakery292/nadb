//! Room on the disk. A node stops when a write to its disk fails; long before
//! that the Peacekeeper takes no more statements that make the data grow
//! (MySQL's 1021), so reads, DELETE and DROP go on and merges still have room.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use nadb_sql::ast::Stmt;

static LOW: AtomicBool = AtomicBool::new(false);
static FREE: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn low() -> bool {
    LOW.load(Relaxed)
}

/// Free and total bytes for this user where `dir` is.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn room(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn statvfs(path: *const std::ffi::c_char, to: *mut [u64; 32]) -> i32;
    }
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s = [0u64; 32];
    // Safety: it fills in a struct of 112 bytes (all of its first five fields
    // are 64 bits wide: block size, fragment size, blocks, free, available).
    (unsafe { statvfs(path.as_ptr(), &mut s) } == 0).then(|| (s[4].saturating_mul(s[1]), s[2].saturating_mul(s[1])))
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn room(_: &Path) -> Option<(u64, u64)> {
    None
}

/// What stays free without `--min-free-mb`: a twentieth of the disk, at most 1 GiB.
fn usual(total: u64) -> u64 {
    (total / 20).min(1 << 30)
}

/// Is it low now, with `least` to stay free? (It ends a tenth above that, at most 128 MiB, so
/// that it does not come and go with every merge.)
fn is_low(was: bool, free: u64, least: u64) -> bool {
    free < if was { least + (least / 10).min(128 << 20) } else { least }
}

/// Looks every second. `least`: bytes to stay free (0: never low).
pub fn watch(dir: &Path, least: Option<u64>) {
    let dir = dir.to_path_buf();
    let look = move || {
        let Some((free, total)) = room(&dir) else { return };
        let least = least.unwrap_or_else(|| usual(total));
        FREE.store(free, Relaxed);
        let (was, now) = (low(), is_low(low(), free, least));
        if was != now {
            LOW.store(now, Relaxed);
            let mb = |n: u64| n >> 20;
            if now {
                eprintln!("nadb: the disk is nearly full: {} MiB free, {} are to stay free (--min-free-mb). Statements that make the data grow are refused (1021)", mb(free), mb(least));
            } else {
                eprintln!("nadb: {} MiB free again: every statement is taken", mb(free));
            }
        }
    };
    look();
    let _ = std::thread::Builder::new().name("room".into()).stack_size(crate::server::SMALL_STACK).spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        look();
    });
}

/// Why `st` cannot be taken now, if it would make the data grow.
pub fn refuses(st: &Stmt) -> Option<String> {
    (low() && matches!(st, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Load(_) | Stmt::AlterTable(_) | Stmt::CreateTable(_))).then(full)
}

pub fn full() -> String {
    format!("Disk full (the Peacekeeper's, {} MiB free); free some space, DELETE and DROP are still taken (errno: 28 - No space left on device)", FREE.load(Relaxed) >> 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_low_until_a_tenth_more_is_free() {
        assert!(!is_low(false, 100, 100));
        assert!(is_low(false, 99, 100));
        assert!(is_low(true, 109, 100));
        assert!(!is_low(true, 110, 100));
        assert!(!is_low(false, 0, 0));
        assert_eq!((usual(1 << 30), usual(1 << 40)), ((1 << 30) / 20, 1 << 30));
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn the_room_is_what_df_says() {
        let (free, total) = room(Path::new("/")).unwrap();
        let out = std::process::Command::new("df").args(["-B1", "--output=avail,size", "/"]).output().unwrap();
        let n: Vec<u64> = String::from_utf8_lossy(&out.stdout).lines().nth(1).unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();
        assert_eq!(total, n[1]);
        assert!(free.abs_diff(n[0]) < 1 << 30);
    }
}
