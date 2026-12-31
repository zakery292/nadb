//! An address-space limit (`ulimit -v`, RLIMIT_AS) counts what is reserved,
//! not what is used: a thread's stack here is 32 MiB and glibc sets aside
//! 64 MiB for each of up to 8 malloc arenas per CPU. Past the limit no thread
//! starts and then an allocation fails, which ends the process (seen with
//! twelve readers under 3 GiB). So under such a limit the server keeps to
//! what fits. The memory of the machine or container only sets the number of
//! arenas (`keep`): fewer make scans on several threads 1.3 to 4 times slower.

use std::io::{Error, ErrorKind};
use std::sync::OnceLock;
use std::thread::{Builder, JoinHandle};

const GIB: u64 = 1 << 30;

/// The address space this process may reserve, if that is limited.
pub fn space() -> Option<u64> {
    static S: OnceLock<Option<u64>> = OnceLock::new();
    *S.get_or_init(|| {
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        {
            extern "C" {
                fn getrlimit(what: i32, to: *mut [u64; 2]) -> i32;
            }
            const RLIMIT_AS: i32 = 9;
            let mut r = [u64::MAX; 2];
            // Safety: a plain call that fills in the two numbers.
            if unsafe { getrlimit(RLIMIT_AS, &mut r) } == 0 && r[0] < 1 << 40 {
                return Some(r[0]);
            }
        }
        None
    })
}

/// The memory this process may use: its container's limit or the machine's.
pub fn memory() -> Option<usize> {
    let physical = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| m.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<usize>().ok()).map(|k| k * 1024));
    nadb_store::cache::cgroup_limit().into_iter().chain(physical).min()
}

/// A share of the space, `each` bytes a piece, between `least` and `most`.
fn share(space: Option<u64>, each: u64, least: usize, most: usize) -> usize {
    space.map_or(most, |s| ((s / each) as usize).clamp(least, most))
}

/// Threads that run reads: one for 96 MiB of memory, 16 at least; fewer
/// where the address space is limited.
pub fn query_threads(most: usize) -> usize {
    let most = share(memory().map(|m| m as u64), 96 << 20, most.min(16), most);
    share(space(), GIB / 4, 2, most.min(if space().is_some() { 16 } else { most }))
}

/// MySQL connections: a third of the space, at two threads each.
pub fn connections(most: usize) -> usize {
    share(space().map(|s| s / 3), 66 << 20, 2, most)
}

/// Connections per port that have not proven who they are (link.rs): each
/// holds a file descriptor and a small thread.
pub fn unproven() -> usize {
    (files().max(1024) as usize / 16).clamp(8, share(space(), 8 << 20, 8, 256))
}

/// Connections to the MySQL port that have not logged in yet, beside `most`
/// that have: as many, if there are files (and address space) for them.
pub fn unanswered(most: usize) -> usize {
    let n = most.min(files().max(1024) as usize / 8);
    if space().is_some() { (n / 2).max(1) } else { n }
}

/// What must stay free beside a new thread's stack: its signal stack, the
/// allocator's next piece, and room for the threads already at work.
fn spare(space: u64, stack: usize) -> u64 {
    (if stack > crate::server::SMALL_STACK { space / 8 } else { space / 16 }) + stack as u64
}

/// Start a thread for a client, unless what is left of a limited address
/// space is short: then an error, as when the system starts none. Asking the
/// system until it says no is too late: a thread whose signal stack does not
/// fit ends the process (review of 80e1ed8: twenty requests under 1 GiB).
pub fn thread(name: &str, stack: usize, work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    fits(stack)?;
    nadb_store::threads::detached(Builder::new().name(name.into()).stack_size(stack), work)
}

/// The same for one that the caller joins. (Else `thread`: see
/// nadb_store::threads.)
pub fn joined(name: &str, stack: usize, work: impl FnOnce() + Send + 'static) -> std::io::Result<JoinHandle<()>> {
    fits(stack)?;
    Builder::new().name(name.into()).stack_size(stack).spawn(work)
}

fn fits(stack: usize) -> std::io::Result<()> {
    if let Some(s) = space() {
        let used = std::fs::read_to_string("/proc/self/status").ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("VmSize:"))?.trim().trim_end_matches("kB").trim().parse::<u64>().ok()).unwrap_or(0) << 10;
        if used + spare(s, stack) > s {
            return Err(Error::new(ErrorKind::OutOfMemory, format!("{} MiB of the address space limit of {} MiB are in use", used >> 20, s >> 20)));
        }
    }
    Ok(())
}

/// As many open files as the system lets this process have; how many that is.
/// (Often 1,024 unless asked for more: that many connections, and the node
/// could not open its own files.)
pub fn files() -> u64 {
    #[cfg(target_os = "linux")]
    {
        extern "C" {
            fn getrlimit(what: i32, to: *mut [u64; 2]) -> i32;
            fn setrlimit(what: i32, to: *const [u64; 2]) -> i32;
        }
        const RLIMIT_NOFILE: i32 = 7;
        let mut r = [0; 2];
        // Safety: plain calls that fill in and read the two numbers.
        unsafe {
            if getrlimit(RLIMIT_NOFILE, &mut r) == 0 && r[0] < r[1] && setrlimit(RLIMIT_NOFILE, &[r[1]; 2]) == 0 {
                r[0] = r[1];
            }
        }
        return r[0];
    }
    #[cfg(not(target_os = "linux"))]
    0
}

/// First thing in a server, before it starts threads.
pub fn keep() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    extern "C" {
        fn mallopt(what: i32, value: i32) -> i32;
    }
    // The allocator keeps freed memory per arena, up to 8 arenas per CPU, and
    // what it keeps grows with the largest value it has seen: 689 of 768 MiB
    // after two reads of 4 MiB values (P187). So an arena per 384 MiB, and
    // 16 MiB of free memory kept in each. (To hand every large block back at
    // once took four times as long.)
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const M_TRIM_THRESHOLD: i32 = -1;
        const M_MMAP_THRESHOLD: i32 = -3;
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        // Safety: settings of the allocator, made before other threads run.
        unsafe {
            mallopt(M_MMAP_THRESHOLD, 32 << 20);
            mallopt(M_TRIM_THRESHOLD, 16 << 20);
            mallopt(-8, share(memory().map(|m| m as u64), 384 << 20, 2, (8 * cpus).max(2)) as i32); // M_ARENA_MAX
        }
    }
    let Some(s) = space() else { return };
    nadb_store::cpu::at_most(share(Some(s), 3 * GIB / 2, 1, usize::MAX));
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const M_ARENA_MAX: i32 = -8;
        // Safety: a setting of the allocator, made before other threads run.
        unsafe { mallopt(M_ARENA_MAX, share(Some(s), GIB, 1, 64) as i32) };
    }
    eprintln!("nadb: address space limited to {} MiB: {} query threads, {} MySQL connections", s >> 20, query_threads(16), connections(1000));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_of_a_limit() {
        assert_eq!(share(None, GIB, 2, 16), 16);
        assert_eq!(share(Some(3 * GIB), GIB / 4, 2, 16), 12);
        assert_eq!(share(Some(GIB / 8), GIB / 4, 2, 16), 2);
        assert_eq!(share(Some(1 << 39), GIB / 4, 2, 16), 16);
        assert_eq!(spare(GIB, 32 << 20), (128 + 32) << 20);
        assert_eq!(spare(GIB, crate::server::SMALL_STACK), (64 + 1) << 20);
    }
}
