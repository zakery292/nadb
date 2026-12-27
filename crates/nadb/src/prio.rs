//! Thread priority. The event loop, the disk thread and the peer threads
//! keep the normal priority; everything that only serves clients or does
//! background store work lowers its own (no privileges needed), so when
//! CPU is short the loop still runs its turns and heartbeats on time.
//! Under a 1-CPU cap, eight concurrent 10,000-row INSERTs parsed on client
//! threads starved the loop for 232 ms and the cluster changed leader.

/// Lower the calling thread's priority (nice +10). Threads it starts inherit it.
pub fn background() {
    #[cfg(target_os = "linux")]
    {
        extern "C" {
            fn gettid() -> i32;
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        const PRIO_PROCESS: i32 = 0;
        // Safety: plain syscalls on the calling thread; failure is ignored.
        unsafe {
            let tid = gettid();
            let _ = setpriority(PRIO_PROCESS, tid as u32, 10);
        }
    }
}
