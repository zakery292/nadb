//! Host and process figures for STATUS (`"sys"`): CPU, memory, disk I/O and
//! the size of the data directory. Linux `/proc` only; elsewhere, and for
//! anything that cannot be read, the field is `null`.
//!
//! STATUS is answered on the event loop, so this must stay cheap: a handful
//! of small `/proc` reads per call. The data directory walk and the free
//! space check (`df`) run on a background thread at most every 10 s, and
//! the answer carries the last result.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Clock ticks per second for `/proc/self/stat` CPU times. 100 on every
/// mainstream Linux build (USER_HZ); reading it needs sysconf, not in std.
const TICKS_PER_S: f64 = 100.0;
/// Rates are measured over at least this long, so several consoles polling
/// at once do not shrink the interval to noise.
const MIN_INTERVAL: Duration = Duration::from_millis(500);
const DIR_EVERY: Duration = Duration::from_secs(10);

/// Bytes sent since the process started: to other nodes (log, heartbeats),
/// and to everyone else (clients, the console, snapshots to a new node).
/// Cloud providers charge for what leaves a machine. TCP and IP headers and
/// resent packets are not in it.
pub static SENT_PEERS: AtomicU64 = AtomicU64::new(0);
pub static SENT_CLIENTS: AtomicU64 = AtomicU64::new(0);

/// A writer that adds what it writes to a counter.
pub struct Counted<W>(pub W, pub &'static AtomicU64);

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(b)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// A client connection's writer: its answers go to a client (0), to another
/// node, whose MySQL port asked for one of its clients (1), or stay on this
/// machine (2: this node's own MySQL port), and are counted as that.
pub struct Routed<W>(pub W, pub std::sync::Arc<std::sync::atomic::AtomicU8>);

impl<W> Routed<W> {
    pub fn count(&self, n: usize) {
        match self.1.load(Ordering::Relaxed) {
            0 => SENT_CLIENTS.fetch_add(n as u64, Ordering::Relaxed),
            1 => SENT_PEERS.fetch_add(n as u64, Ordering::Relaxed),
            _ => 0,
        };
    }
}

impl<W: Write> Write for Routed<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(b)?;
        self.count(n);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

struct Prev {
    at: Instant,
    cpu_ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    /// The rates last worked out: (cpu %, read B/s, write B/s).
    rates: (Option<f64>, Option<f64>, Option<f64>),
}

static PREV: Mutex<Option<Prev>> = Mutex::new(None);

struct DirInfo {
    at: Option<Instant>,
    busy: bool,
    dir_bytes: Option<u64>,
    fs_free: Option<u64>,
    fs_total: Option<u64>,
}

static DIR: Mutex<DirInfo> = Mutex::new(DirInfo { at: None, busy: false, dir_bytes: None, fs_free: None, fs_total: None });

pub fn resident() -> Option<u64> {
    kib_field(&read("/proc/self/status")?, "VmRSS:")
}

pub fn snapshot(data_dir: &Path) -> String {
    let now = Instant::now();
    let stat = read("/proc/self/stat").and_then(|s| parse_stat(&s));
    let status = read("/proc/self/status");
    let mem = read("/proc/meminfo").map(|s| parse_meminfo(&s)).unwrap_or_default();
    let io = read("/proc/self/io").and_then(|s| parse_io(&s));
    let load1 = read("/proc/loadavg").and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()));
    let rss = status.as_deref().and_then(|s| kib_field(s, "VmRSS:"));
    let threads = stat.map(|s| s.threads).or_else(|| status.as_deref().and_then(|s| plain_field(s, "Threads:")));
    let cores = std::thread::available_parallelism().ok().map(|n| n.get() as u64);

    let (cpu, rd, wr) = {
        let mut prev = PREV.lock().unwrap_or_else(|e| e.into_inner());
        let ticks = stat.map(|s| s.cpu_ticks);
        let (rb, wb) = io.unwrap_or((0, 0));
        match prev.as_mut() {
            Some(p) if now.duration_since(p.at) >= MIN_INTERVAL => {
                let dt = now.duration_since(p.at).as_secs_f64();
                let cpu = ticks.map(|t| t.saturating_sub(p.cpu_ticks) as f64 / TICKS_PER_S / dt * 100.0);
                let (rd, wr) = match io {
                    Some(_) => (Some(rb.saturating_sub(p.read_bytes) as f64 / dt), Some(wb.saturating_sub(p.write_bytes) as f64 / dt)),
                    None => (None, None),
                };
                *p = Prev { at: now, cpu_ticks: ticks.unwrap_or(0), read_bytes: rb, write_bytes: wb, rates: (cpu, rd, wr) };
                (cpu, rd, wr)
            }
            Some(p) => p.rates,
            None => {
                *prev = Some(Prev { at: now, cpu_ticks: ticks.unwrap_or(0), read_bytes: rb, write_bytes: wb, rates: (None, None, None) });
                (None, None, None)
            }
        }
    };

    let (dir_bytes, fs_free, fs_total) = {
        let mut d = DIR.lock().unwrap_or_else(|e| e.into_inner());
        if !d.busy && d.at.is_none_or(|t| now.duration_since(t) >= DIR_EVERY) {
            d.busy = true;
            let dir = data_dir.to_path_buf();
            if nadb_store::threads::detached(std::thread::Builder::new().name("sysinfo".into()).stack_size(crate::server::SMALL_STACK), move || measure_dir(dir)).is_err() {
                d.busy = false;
            }
        }
        (d.dir_bytes, d.fs_free, d.fs_total)
    };

    let room = crate::room::here();
    format!(
        "{{\"cpu_pct\":{},\"rss_bytes\":{},\"threads\":{},\"sys_mem_total_bytes\":{},\"sys_mem_available_bytes\":{},\"swap_used_bytes\":{},\"load1\":{},\"cores\":{},\"disk_read_bytes_per_s\":{},\"disk_write_bytes_per_s\":{},\"fs_free_bytes\":{},\"fs_total_bytes\":{},\"disk_least_bytes\":{},\"disk_low\":{},\"data_dir_bytes\":{},\"cpu_seconds\":{},\"up_seconds\":{},\"disk_written_bytes\":{},\"sent_peers_bytes\":{},\"sent_clients_bytes\":{}}}",
        f1(cpu),
        u(rss),
        u(threads),
        u(mem.total),
        u(mem.available),
        u(mem.swap_used()),
        load1.map(|v| format!("{:.2}", v)).unwrap_or("null".into()),
        u(cores),
        f0(rd),
        f0(wr),
        u(room.map(|r| r.0).or(fs_free)),
        u(fs_total),
        u(room.map(|r| r.1)),
        room.is_some_and(|r| r.2),
        u(dir_bytes),
        // Totals since the process started, for costing.
        stat.map(|s| format!("{:.2}", s.cpu_ticks as f64 / TICKS_PER_S)).unwrap_or("null".into()),
        f0(Some(started().elapsed().as_secs_f64())),
        u(io.map(|i| i.1)),
        SENT_PEERS.load(Ordering::Relaxed),
        SENT_CLIENTS.load(Ordering::Relaxed),
    )
}

/// When this process started: the server calls it first thing. (Not from
/// /proc: in a container the uptime is the container's and the process's
/// start time the host's.)
pub fn started() -> Instant {
    static AT: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *AT.get_or_init(Instant::now)
}

fn measure_dir(dir: PathBuf) {
    let bytes = dir_size(&dir);
    let fs = std::process::Command::new("df")
        .arg("-Pk")
        .arg(&dir)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .and_then(|o| parse_df(&String::from_utf8_lossy(&o.stdout)));
    let mut d = DIR.lock().unwrap_or_else(|e| e.into_inner());
    d.busy = false;
    d.at = Some(Instant::now());
    d.dir_bytes = bytes;
    (d.fs_free, d.fs_total) = match fs {
        Some((free, total)) => (Some(free), Some(total)),
        None => (None, None),
    };
}

/// Total size of the regular files below `dir` (symlinks are not followed).
fn dir_size(dir: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    let mut first = true;
    while let Some(d) = stack.pop() {
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(_) if first => return None,
            Err(_) => continue, // removed while walking (a compaction)
        };
        first = false;
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    Some(total)
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn u(v: Option<u64>) -> String {
    v.map(|v| v.to_string()).unwrap_or("null".into())
}
fn f0(v: Option<f64>) -> String {
    v.filter(|v| v.is_finite()).map(|v| format!("{:.0}", v)).unwrap_or("null".into())
}
fn f1(v: Option<f64>) -> String {
    v.filter(|v| v.is_finite()).map(|v| format!("{:.1}", v)).unwrap_or("null".into())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stat {
    cpu_ticks: u64,
    threads: u64,
}

/// `/proc/self/stat`: utime + stime (fields 14, 15) and num_threads (20).
/// The command name (field 2) is in parentheses and may hold spaces.
fn parse_stat(s: &str) -> Option<Stat> {
    let rest = &s[s.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // f[0] is field 3 (state), so field n is f[n - 3].
    let utime: u64 = f.get(11)?.parse().ok()?;
    let stime: u64 = f.get(12)?.parse().ok()?;
    let threads: u64 = f.get(17)?.parse().ok()?;
    Some(Stat { cpu_ticks: utime + stime, threads })
}

#[derive(Default, Debug, PartialEq)]
struct Mem {
    total: Option<u64>,
    available: Option<u64>,
    swap_total: Option<u64>,
    swap_free: Option<u64>,
}

impl Mem {
    fn swap_used(&self) -> Option<u64> {
        Some(self.swap_total?.saturating_sub(self.swap_free?))
    }
}

fn parse_meminfo(s: &str) -> Mem {
    Mem {
        total: kib_field(s, "MemTotal:"),
        available: kib_field(s, "MemAvailable:"),
        swap_total: kib_field(s, "SwapTotal:"),
        swap_free: kib_field(s, "SwapFree:"),
    }
}

/// A "Name:   1234 kB" line, in bytes.
fn kib_field(s: &str, name: &str) -> Option<u64> {
    plain_field(s, name).map(|k| k * 1024)
}

fn plain_field(s: &str, name: &str) -> Option<u64> {
    s.lines().find_map(|l| l.strip_prefix(name)).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse().ok())
}

/// `/proc/self/io`: bytes this process caused to be read from and written
/// to storage (not cache hits).
fn parse_io(s: &str) -> Option<(u64, u64)> {
    Some((plain_field(s, "read_bytes:")?, plain_field(s, "write_bytes:")?))
}

/// `df -Pk DIR`: (available, total) bytes of the file system holding DIR.
fn parse_df(s: &str) -> Option<(u64, u64)> {
    let line = s.lines().nth(1)?;
    let f: Vec<&str> = line.split_whitespace().collect();
    // Filesystem 1024-blocks Used Available Capacity Mounted-on; the device
    // name may hold spaces, so count from the right.
    if f.len() < 6 {
        return None;
    }
    let n = f.len();
    let total: u64 = f[n - 5].parse().ok()?;
    let avail: u64 = f[n - 3].parse().ok()?;
    Some((avail * 1024, total * 1024))
}

/// Nanoseconds the main loop ran on a processor and waited for one (`publish`).
pub static LOOP_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// How much of its time of late the main loop was ready to run and had no
/// processor, in parts of 1,000 (`mark`; 0 where the system does not count it).
pub static LOOP_WAITS: AtomicU64 = AtomicU64::new(0);

/// What the thread that made it did with its time, as Linux counts it: on a
/// processor, and ready to run without one (other programs had it, or the
/// group's quota was used up).
pub struct Sched {
    file: Option<std::fs::File>,
    at: std::time::Instant,
    then: Option<[u64; 2]>,
}

impl Sched {
    pub fn new() -> Sched {
        let file = std::fs::File::open("/proc/thread-self/schedstat").ok();
        let mut s = Sched { file, at: std::time::Instant::now(), then: None };
        s.then = s.now();
        s
    }

    fn now(&self) -> Option<[u64; 2]> {
        let mut b = [0; 80];
        let n = std::os::unix::fs::FileExt::read_at(self.file.as_ref()?, &mut b, 0).ok()?;
        let mut of = std::str::from_utf8(&b[..n]).ok()?.split_whitespace().map(|x| x.parse().ok());
        Some([of.next()??, of.next()??])
    }

    /// Count from here. (Each look costs about a microsecond: one in 5 ms, so
    /// `since` may tell of up to 5 ms more.)
    pub fn mark(&mut self) {
        if self.at.elapsed() >= std::time::Duration::from_millis(5) {
            let (at, now) = (std::time::Instant::now(), self.now());
            if let (Some([_, a]), Some([_, b])) = (self.then, now) {
                let part = (b.saturating_sub(a) * 1000 / (at - self.at).as_nanos().max(1) as u64).min(1000);
                LOOP_WAITS.store((LOOP_WAITS.load(Ordering::Relaxed) * 7 + part) / 8, Ordering::Relaxed);
            }
            (self.at, self.then) = (at, now);
        }
    }

    /// All of this thread so far, for the figures: only the thread itself can ask.
    pub fn publish(&self) {
        if let Some([ran, waited]) = self.now() {
            LOOP_NS[0].store(ran, Ordering::Relaxed);
            LOOP_NS[1].store(waited, Ordering::Relaxed);
        }
    }

    /// For the log; nothing where the system does not count it.
    pub fn since(&self) -> String {
        let (Some(a), Some(b)) = (self.then, self.now()) else { return String::new() };
        let ms = |i: usize| b[i].saturating_sub(a[i]) / 1_000_000;
        format!("{} ms of it on a processor, {} ms waiting for one, ", ms(0), ms(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_fields_after_a_name_with_spaces_and_parens() {
        let s = "4242 (nadb (x) y) S 1 4242 4242 0 -1 4194560 1234 0 0 0 750 250 0 0 20 0 17 0 123456 987654321 2048 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n";
        assert_eq!(parse_stat(s), Some(Stat { cpu_ticks: 1000, threads: 17 }));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat("1 (x) S 1 2"), None);
    }

    #[test]
    fn meminfo_and_status() {
        let m = "MemTotal:       16303428 kB\nMemFree:         1013400 kB\nMemAvailable:    9876544 kB\nBuffers:          123 kB\nSwapTotal:       2097148 kB\nSwapFree:        2000000 kB\n";
        let p = parse_meminfo(m);
        assert_eq!(p.total, Some(16303428 * 1024));
        assert_eq!(p.available, Some(9876544 * 1024));
        assert_eq!(p.swap_used(), Some(97148 * 1024));
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n").swap_used(), None);
        let st = "Name:\tnadb\nVmPeak:\t  200000 kB\nVmRSS:\t   51200 kB\nThreads:\t9\n";
        assert_eq!(kib_field(st, "VmRSS:"), Some(51200 * 1024));
        assert_eq!(plain_field(st, "Threads:"), Some(9));
        assert_eq!(kib_field(st, "VmSwap:"), None);
    }

    #[test]
    fn io_counters() {
        let s = "rchar: 323934931\nwchar: 323929600\nsyscr: 632687\nsyscw: 632675\nread_bytes: 4096\nwrite_bytes: 323932160\ncancelled_write_bytes: 0\n";
        assert_eq!(parse_io(s), Some((4096, 323932160)));
        assert_eq!(parse_io("rchar: 1\n"), None);
    }

    #[test]
    fn df_portable_output() {
        let s = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n/dev/sda1        102400000  40000000  62400000      40% /\n";
        assert_eq!(parse_df(s), Some((62400000 * 1024, 102400000 * 1024)));
        let spaced = "Filesystem 1024-blocks Used Available Capacity Mounted on\nmy disk 1000 400 600 40% /mnt/data\n";
        assert_eq!(parse_df(spaced), Some((600 * 1024, 1000 * 1024)));
        assert_eq!(parse_df("Filesystem\n"), None);
    }

    #[test]
    fn snapshot_is_one_json_object() {
        let dir = std::env::temp_dir();
        let a = snapshot(&dir);
        assert!(a.starts_with("{\"cpu_pct\":") && a.ends_with('}'), "{}", a);
        assert!(a.contains("\"data_dir_bytes\":"));
        if cfg!(target_os = "linux") {
            assert!(!a.contains("\"rss_bytes\":null"), "{}", a);
            assert!(!a.contains("\"sys_mem_total_bytes\":null"), "{}", a);
            assert!(!a.contains("\"cpu_seconds\":null") && !a.contains("\"up_seconds\":null"), "{}", a);
        }
    }
}
