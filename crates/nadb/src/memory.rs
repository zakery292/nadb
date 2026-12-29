//! Leave room for the node and its answers before filling the block cache.
//! The size of a log, memtables and open transactions varies with the load,
//! so a startup calculation alone cannot keep a node below its limit.

use nadb_store::cache::global;
use std::sync::Mutex;
use std::time::Duration;

const MIB: u64 = 1 << 20;

/// Allow 256 MiB for the rest of the server (about 215 MiB at rest in
/// the replacement test), the result and answer pools (the latter also
/// covers stream reservations) and an eighth of the cache
/// for its tables, spare buffers and allocator overhead. Small nodes can
/// run without a cache.
fn ceiling(limit: u64, pool: u64) -> u64 {
    limit.saturating_sub(256 * MIB + 2 * pool) / 9 * 8
}

/// Above 7/8, evict enough to aim for 3/4. Base this on what the cache
/// holds now, even when it is still filling. A smaller capacity sticks
/// until restart so that the next reads cannot undo the eviction.
fn pressure(limit: u64, rss: u64, used: u64) -> Option<u64> {
    (rss > limit - limit / 8).then(|| used.saturating_sub(rss - (limit - limit / 4)))
}

fn reduce(bytes: u64) {
    let cache = global();
    let before = cache.capacity();
    if bytes < before {
        cache.set_capacity(bytes);
        eprintln!("nadb: leaving room for the rest of the node, block cache reduced from {} to {} MiB", before >> 20, bytes >> 20);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if cache.evictions.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            extern "C" { fn malloc_trim(pad: usize) -> i32; }
            // Safety: ask the allocator to release free pages after eviction.
            unsafe { malloc_trim(0); }
        }
    }
}

// Walking allocator free lists can take locks in every arena. Sample
// away from the event loop, even when the cache has been turned off.
static ALLOCATOR: Mutex<Option<(usize, usize)>> = Mutex::new(None);

pub fn watch() {
    let Some(limit) = crate::limits::memory().map(|m| m as u64) else { return };
    reduce(ceiling(limit, crate::answer::budget() as u64));
    if let Err(e) = crate::limits::thread("memory", crate::server::SMALL_STACK, move || loop {
        let sample = allocator();
        *ALLOCATOR.lock().unwrap() = sample;
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(250));
            if global().capacity() == 0 { continue; }
            let Some(rss) = crate::sysinfo::resident() else { continue };
            if let Some(next) = pressure(limit, rss, global().bytes()) {
                reduce(next);
            }
        }
    }) {
        eprintln!("nadb: cannot watch memory use: {e}");
        reduce(0);
    }
}

/// glibc 2.33 and later. Older systems can still run the binary and
/// omit the two allocator gauges. Free arena space can include pages
/// already given back to the kernel.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn allocator() -> Option<(usize, usize)> {
    use std::ffi::{c_char, c_void};
    #[repr(C)]
    struct Info {
        arena: usize, ordblks: usize, smblks: usize, hblks: usize, hblkhd: usize,
        usmblks: usize, fsmblks: usize, uordblks: usize, fordblks: usize, keepcost: usize,
    }
    #[link(name = "dl")]
    extern "C" { fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void; }
    type Read = unsafe extern "C" fn() -> Info;
    static READ: std::sync::OnceLock<Option<Read>> = std::sync::OnceLock::new();
    // Safety: RTLD_DEFAULT on glibc, with the C layout and signature
    // of mallinfo2. Only call it when the allocator exports the symbol.
    let read = (*READ.get_or_init(|| unsafe {
        let p = dlsym(std::ptr::null_mut(), c"mallinfo2".as_ptr());
        (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, Read>(p))
    }))?;
    let info = unsafe { read() };
    Some((info.uordblks + info.hblkhd, info.fordblks))
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn allocator() -> Option<(usize, usize)> { None }

pub fn json(transactions: usize, log: usize, answers: usize) -> String {
    let alloc = (*ALLOCATOR.lock().unwrap()).map_or_else(String::new, |(used, free)| {
        format!(r#""allocator_used":{used},"allocator_free":{free},"#)
    });
    let statements = nadb_sql::query::result_bytes();
    format!(r#"{{{alloc}"statements":{statements},"answers":{answers},"transactions":{transactions},"log":{log}}}"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_both_pools_and_shrink_before_the_limit() {
        assert_eq!(ceiling(256 * MIB, 32 * MIB), 0);
        assert!(ceiling(768 * MIB, 96 * MIB) < 285 * MIB);
        assert!(ceiling(4 << 30, 256 * MIB) >= 2 << 30);
        assert!(ceiling(8 << 30, 256 * MIB) >= 6 << 30);
        assert_eq!(pressure(1024, 896, 512), None);
        assert_eq!(pressure(1024, 960, 512), Some(320));
        assert_eq!(pressure(1024, 960, 128), Some(0));
    }
}
