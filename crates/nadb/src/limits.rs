//! An address-space limit (`ulimit -v`, RLIMIT_AS) counts what is reserved,
//! not what is used: a thread's stack here is 32 MiB and glibc sets aside
//! 64 MiB for each of up to 8 malloc arenas per CPU. Past the limit no thread
//! starts and then an allocation fails, which ends the process (seen with
//! twelve readers under 3 GiB). So under such a limit the server keeps to
//! what fits; without one nothing here applies: fewer arenas make scans on
//! several threads 1.3 to 4 times slower. (A container's memory limit counts
//! memory in use and is not meant.)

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

/// A share of the space, `each` bytes a piece, between `least` and `most`.
fn share(space: Option<u64>, each: u64, least: usize, most: usize) -> usize {
    space.map_or(most, |s| ((s / each) as usize).clamp(least, most))
}

/// Threads that run reads.
pub fn query_threads(most: usize) -> usize {
    share(space(), GIB / 4, 2, most)
}

/// MySQL connections: a third of the space, at two threads each.
pub fn connections(most: usize) -> usize {
    share(space().map(|s| s / 3), 66 << 20, 2, most)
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
pub fn thread<T: Send + 'static>(name: &str, stack: usize, work: impl FnOnce() -> T + Send + 'static) -> std::io::Result<JoinHandle<T>> {
    if let Some(s) = space() {
        let used = std::fs::read_to_string("/proc/self/status").ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("VmSize:"))?.trim().trim_end_matches("kB").trim().parse::<u64>().ok()).unwrap_or(0) << 10;
        if used + spare(s, stack) > s {
            return Err(Error::new(ErrorKind::OutOfMemory, format!("{} MiB of the address space limit of {} MiB are in use", used >> 20, s >> 20)));
        }
    }
    Builder::new().name(name.into()).stack_size(stack).spawn(work)
}

/// First thing in a server, before it starts threads.
pub fn keep() {
    let Some(s) = space() else { return };
    nadb_store::cpu::at_most(share(Some(s), 3 * GIB / 2, 1, usize::MAX));
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn mallopt(what: i32, value: i32) -> i32;
        }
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
