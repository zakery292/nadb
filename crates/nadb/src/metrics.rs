//! `GET /metrics`: this node's figures in the text form that Prometheus reads.
//! What the node knows of itself is what `/api/status` says; statements,
//! their errors and how long they took are counted here, for the connections
//! of this node's MySQL port. No figure names a table, an account or a value.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

use nadb_store::waits::{self, Histogram, Waits};

use crate::mysql::J;

const KINDS: [&str; 5] = ["select", "insert", "update", "delete", "other"];
/// Upper ends of the histogram, in microseconds.
const ENDS: [u64; 14] = [250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000, 1_000_000, 5_000_000, 30_000_000];

struct Took {
    /// One for each end, and one for what took longer.
    counts: [AtomicU64; ENDS.len() + 1],
    micros: AtomicU64,
}

static TOOK: [Took; KINDS.len()] = [const { Took { counts: [const { AtomicU64::new(0) }; ENDS.len() + 1], micros: AtomicU64::new(0) } }; KINDS.len()];
static ERRORS: Mutex<BTreeMap<u16, u64>> = Mutex::new(BTreeMap::new());

/// What a statement is, by its first word.
fn kind(sql: &str) -> usize {
    let mut sql = crate::mysql::past_comments(sql);
    while let Some(r) = sql.strip_prefix('(') {
        sql = crate::mysql::past_comments(r);
    }
    let word = &sql[..sql.bytes().position(|b| !b.is_ascii_alphabetic()).unwrap_or(sql.len())];
    let is = |list: &[&str]| list.iter().any(|w| w.eq_ignore_ascii_case(word));
    match () {
        _ if is(&["SELECT", "WITH", "TABLE", "VALUES"]) => 0,
        _ if is(&["INSERT", "REPLACE"]) => 1,
        _ if is(&["UPDATE"]) => 2,
        _ if is(&["DELETE"]) => 3,
        _ => 4,
    }
}

/// A statement has ended, with an error or without.
pub fn ran(sql: &str, took: Duration) {
    let (t, us) = (&TOOK[kind(sql)], took.as_micros() as u64);
    t.counts[ENDS.iter().position(|e| us <= *e).unwrap_or(ENDS.len())].fetch_add(1, Relaxed);
    t.micros.fetch_add(us, Relaxed);
}

/// A client was sent this error.
pub fn failed(code: u16) {
    *ERRORS.lock().unwrap_or_else(|p| p.into_inner()).entry(code).or_default() += 1;
}

/// Turns of the main loop that did something.
static TURNS: Histogram = Histogram::new();
/// The longest turn in each of the last quarter minutes: (which one, microseconds).
/// Only the loop writes. (Not since the last look: two may look.)
static LONGEST: [(AtomicU64, AtomicU64); 4] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 4];
const PART_MS: u64 = 15_000;
static NOW_MS: AtomicU64 = AtomicU64::new(0);
/// Statements that began on the main loop and needed a block that was not in memory.
pub static LEFT_LOOP: AtomicU64 = AtomicU64::new(0);
/// Statements of transactions that their connections carried out first, and
/// those of them that the loop had to run all the same.
pub static TRIED_AHEAD: AtomicU64 = AtomicU64::new(0);
pub static TRIED_IN_VAIN: AtomicU64 = AtomicU64::new(0);
// What only the loop knows, as of the STATUS that a page begins with.
/// Sent to a write thread and not begun there.
pub static SENT_OFF_WAITING: AtomicU64 = AtomicU64::new(0);
pub static ON_THREADS: AtomicU64 = AtomicU64::new(0);
static ELECTIONS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Writes confirmed with one data copy: at `default`, at `instant`.
static ONE_COPY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When it last began to lead, ms since 1970; 0: it has not.
static LEAD_BEGAN: AtomicU64 = AtomicU64::new(0);

/// A turn of the main loop is over, `at` ms after the start.
pub fn turn(us: u64, at: u64) {
    TURNS.add(us);
    longest_add(&LONGEST, us, at);
    NOW_MS.store(at, Relaxed);
}

fn longest_add(parts: &[(AtomicU64, AtomicU64); 4], us: u64, at: u64) {
    let part = at / PART_MS + 1;
    let (which, most) = &parts[part as usize % parts.len()];
    if which.load(Relaxed) != part {
        most.store(us, Relaxed);
        which.store(part, Relaxed);
    } else if us > most.load(Relaxed) {
        most.store(us, Relaxed);
    }
}

/// In this quarter minute and the three before it.
fn longest(parts: &[(AtomicU64, AtomicU64); 4], at: u64) -> u64 {
    let part = at / PART_MS + 1;
    parts.iter().filter(|(which, _)| which.load(Relaxed) + 4 > part).map(|(_, most)| most.load(Relaxed)).max().unwrap_or(0)
}

/// `ago`: microseconds since it last began to lead, if it has.
pub fn elections(e: nadb_core::Elections, ago: u64) {
    // (Once for each lead: the same at every look, or a page shows many.)
    if e.won != ELECTIONS[1].load(Relaxed) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        LEAD_BEGAN.store((now.as_millis() as u64).saturating_sub(ago / 1000), Relaxed);
    }
    for (at, n) in ELECTIONS.iter().zip([e.stood, e.won, e.ended]) {
        at.store(n, Relaxed);
    }
}

/// A write was confirmed; `degraded`: a second data node should have had it.
pub fn confirmed(level: nadb_core::Durability, degraded: bool) {
    if degraded {
        ONE_COPY[(level == nadb_core::Durability::Instant) as usize].fetch_add(1, Relaxed);
    }
}

struct Page(String);

impl Page {
    fn head(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}\n# TYPE {name} {kind}");
    }
    fn one(&mut self, name: &str, kind: &str, help: &str, v: Option<&str>) {
        // (Only numbers: a figure that is not known yet is left out.)
        if let Some(v) = v.filter(|v| v.parse::<f64>().is_ok()) {
            self.head(name, kind, help);
            let _ = writeln!(self.0, "{name} {v}");
        }
    }
    fn histogram(&mut self, name: &str, help: &str, h: &Histogram) {
        self.head(name, "histogram", help);
        let (counts, micros) = h.read();
        let mut n = 0;
        for (i, c) in counts.iter().enumerate() {
            n += c;
            let end = waits::ENDS.get(i).map_or("+Inf".into(), |e| (*e as f64 / 1e6).to_string());
            let _ = writeln!(self.0, "{name}_bucket{{le=\"{end}\"}} {n}");
        }
        let _ = writeln!(self.0, "{name}_sum {}\n{name}_count {n}", micros as f64 / 1e6);
    }
    /// `name` without its unit: how long they took, how many wait, since when.
    fn waits(&mut self, name: &str, what: &str, w: &Waits) {
        self.histogram(&format!("{name}_seconds"), &format!("{what}: how long each took."), &w.took);
        let (n, first) = w.now();
        self.one(&format!("{name}_waiting"), "gauge", &format!("{what}: threads that wait for one now."), Some(&n.to_string()));
        self.one(&format!("{name}_oldest_wait_seconds"), "gauge", &format!("{what}: how long the first of those has waited, 0: none waits."), Some(&(first as f64 / 1e6).to_string()));
    }
}

/// `status`: the answer of STATUS. `(open, busy)`: this node's connections.
pub fn page(status: &J, (open, busy): (usize, usize)) -> String {
    let mut p = Page(String::with_capacity(8 << 10));
    let at = |path: &str| path.split('.').try_fold(status, |j, k| j.get(k));
    let text = |path: &str| at(path).and_then(J::str);
    p.head("nadb_info", "gauge", "What this node is.");
    let _ = writeln!(p.0, "nadb_info{{node=\"{}\",kind=\"{}\",role=\"{}\"}} 1", text("node").unwrap_or(""), text("kind").unwrap_or(""), text("role").unwrap_or(""));
    p.one("nadb_peacekeeper", "gauge", "1 on the node that leads.", Some(if text("role") == Some("peacekeeper") { "1" } else { "0" }));
    p.one("nadb_sees_peacekeeper", "gauge", "1 if this node knows who leads.", Some(if text("leader").is_some() { "1" } else { "0" }));
    for (path, name, kind, help) in [
        ("term", "nadb_term", "gauge", "Goes up with every election."),
        ("last", "nadb_log_last", "gauge", "Newest log entry this node has in memory."),
        ("flushed", "nadb_log_flushed", "gauge", "Newest log entry on this node's disk."),
        ("commit", "nadb_log_commit", "gauge", "Newest log entry known to be committed."),
        ("applied", "nadb_log_applied", "gauge", "Newest log entry in this node's tables."),
        ("one_copy", "nadb_one_copy", "gauge", "1 while new data has been on the disk of only one data node for 5 s or longer and should be on two: one is away, behind, or its disk hangs. 0: on two, or one data node by design. Only on the node that leads, and not there while that node does not know."),
        ("copy_no_room", "nadb_copy_no_room", "gauge", "How often in a row a copy of the other nodes' data did not fit on this disk. 0: none waits for room. The node tries again by itself."),
        ("tables", "nadb_tables", "gauge", "Tables."),
        ("table_bytes", "nadb_table_bytes", "gauge", "Bytes of table files."),
        ("mem_bytes", "nadb_memtable_bytes", "gauge", "Bytes of rows not yet in a table file."),
        ("memory.allocator_used", "nadb_allocator_used_bytes", "gauge", "Live allocations including mapped blocks, across all arenas."),
        ("memory.allocator_free", "nadb_allocator_free_bytes", "gauge", "Free bytes held in allocator arenas, including any pages returned to the kernel."),
        ("memory.statements", "nadb_statement_bytes", "gauge", "Bytes charged for results of open statements."),
        ("memory.answers", "nadb_answer_bytes", "gauge", "Large replies and in-flight stream buffers held for clients."),
        ("memory.transactions", "nadb_transaction_bytes", "gauge", "Bytes charged to open transactions."),
        ("memory.log", "nadb_log_pending_bytes", "gauge", "Log payload bytes beyond the durable table checkpoint."),
        ("reads.gets", "nadb_store_gets_total", "counter", "Rows looked up by key."),
        ("reads.blocks_read", "nadb_store_blocks_read_total", "counter", "Blocks read from files."),
        ("reads.block_bytes_read", "nadb_store_block_bytes_read_total", "counter", "Bytes of blocks read from files."),
        ("reads.cache.bytes", "nadb_cache_bytes", "gauge", "Bytes in the block cache."),
        ("reads.cache.capacity", "nadb_cache_capacity_bytes", "gauge", "Room of the block cache."),
        ("reads.cache.hits", "nadb_cache_hits_total", "counter", "Blocks found in the cache."),
        ("reads.cache.misses", "nadb_cache_misses_total", "counter", "Blocks not found in the cache."),
        ("reads.cache.evictions", "nadb_cache_evictions_total", "counter", "Blocks that made room."),
        ("sys.cpu_seconds", "nadb_cpu_seconds_total", "counter", "CPU time of this process."),
        ("sys.rss_bytes", "nadb_resident_bytes", "gauge", "Memory of this process."),
        ("sys.threads", "nadb_threads", "gauge", "Threads of this process."),
        ("sys.up_seconds", "nadb_up_seconds", "gauge", "Seconds since this process started."),
        ("sys.disk_written_bytes", "nadb_disk_written_bytes_total", "counter", "Bytes this process wrote to disk."),
        ("sys.data_dir_bytes", "nadb_data_dir_bytes", "gauge", "Bytes in the data directory."),
        ("sys.sent_peers_bytes", "nadb_sent_peers_bytes_total", "counter", "Bytes sent to other nodes."),
        ("sys.sent_clients_bytes", "nadb_sent_clients_bytes_total", "counter", "Bytes sent to clients of the cluster port."),
        ("sys.cores", "nadb_machine_cores", "gauge", "Cores of the machine."),
        ("sys.load1", "nadb_machine_load1", "gauge", "Load of the machine, one minute."),
        ("sys.sys_mem_total_bytes", "nadb_machine_memory_bytes", "gauge", "Memory of the machine."),
        ("sys.sys_mem_available_bytes", "nadb_machine_memory_available_bytes", "gauge", "Memory still to be had."),
        ("sys.fs_total_bytes", "nadb_filesystem_bytes", "gauge", "Size of the file system with the data."),
        ("sys.fs_free_bytes", "nadb_filesystem_free_bytes", "gauge", "Free room there."),
        ("sys.disk_least_bytes", "nadb_filesystem_least_free_bytes", "gauge", "With less free there, no node takes statements that make the data grow."),
    ] {
        p.one(name, kind, help, text(path));
    }
    // (Only the Peacekeeper knows how far the others are.)
    if let Some(J::Arr(peers)) = at("peers").filter(|j| matches!(j, J::Arr(a) if !a.is_empty())) {
        for (field, name, help) in [("received", "nadb_peer_received", "Newest log entry another node has, as the Peacekeeper knows."), ("flushed", "nadb_peer_flushed", "Newest log entry on another node's disk, as the Peacekeeper knows.")] {
            p.head(name, "gauge", help);
            for x in peers {
                if let (Some(id), Some(v)) = (x.get("id").and_then(J::str), x.get(field).and_then(J::str)) {
                    let _ = writeln!(p.0, "{name}{{peer=\"{id}\"}} {v}");
                }
            }
        }
    }
    if let Some(J::Obj(steps)) = at("loop") {
        p.head("nadb_loop_seconds_total", "counter", "Time the node's main loop spent, by step.");
        for (step, x) in steps {
            let ms = x.get("ms").and_then(J::str).and_then(|m| m.parse::<f64>().ok()).unwrap_or(0.0);
            let _ = writeln!(p.0, "nadb_loop_seconds_total{{step=\"{}\"}} {}", crate::server::esc(step), ms / 1000.0);
        }
    }
    if let Some(how) = at("short_rows").and_then(J::str) {
        p.head("nadb_step_share", "gauge", "The part of the time this work may take; 0: stopped (nadb short-rows).");
        let _ = writeln!(p.0, "nadb_step_share{{step=\"{}\"}} {}", nadb_store::slim::STEP, match how { "stop" => "0", "faster" => "0.5", _ => "0.1" });
    }
    if let Some(J::Arr(steps)) = at("steps").filter(|j| matches!(j, J::Arr(a) if !a.is_empty())) {
        for (field, name, help) in [
            ("files", "nadb_step_files_done", "Work beside normal use, such as after an upgrade: files done since this node started."),
            ("of_files", "nadb_step_files", "Files that this work had to do at the start."),
            ("bytes", "nadb_step_bytes_done", "Bytes of these files done."),
            ("of_bytes", "nadb_step_bytes", "Bytes of these files."),
            ("over", "nadb_step_over", "1 once this work has ended."),
            ("failed", "nadb_step_failed", "1 if a part of it could not be done: the log and nadb status say why."),
        ] {
            p.head(name, "gauge", help);
            for x in steps {
                let v = match (field, x.get(field).and_then(J::str)) {
                    ("over", _) => if matches!(x.get(field), Some(J::Bool(true))) { "1" } else { "0" },
                    ("failed", v) => if v.is_some() { "1" } else { "0" },
                    (_, v) => v.unwrap_or("0"),
                };
                let _ = writeln!(p.0, "{name}{{step=\"{}\"}} {v}", crate::server::esc(x.get("name").and_then(J::str).unwrap_or("")));
            }
        }
    }
    p.histogram("nadb_loop_turn_seconds", "Turns of the main loop that did something, and how long they took.", &TURNS);
    p.one("nadb_loop_longest_turn_seconds", "gauge", "The longest of them in the last 45 to 60 seconds.", Some(&(longest(&LONGEST, NOW_MS.load(Relaxed)) as f64 / 1e6).to_string()));
    let ns = |i: usize| (crate::sysinfo::LOOP_NS[i].load(Relaxed) as f64 / 1e9).to_string();
    p.one("nadb_loop_cpu_seconds_total", "counter", "Time the main loop ran on a processor.", Some(&ns(0)));
    p.one("nadb_loop_cpu_wait_seconds_total", "counter", "Time the main loop was ready to run and had no processor.", Some(&ns(1)));
    p.waits("nadb_table_read", "Reads of blocks of table files, from the disk or the system's memory", &waits::TABLE_READS);
    p.waits("nadb_log_sync", "Making the log durable", &waits::LOG_SYNCS);
    p.waits("nadb_table_sync", "Making parts of table files durable", &waits::TABLE_SYNCS);
    for (name, kind, help, v) in [
        ("nadb_statements_left_loop_total", "counter", "Statements that began on the main loop, needed a block that was not in memory, and went to a write thread.", &LEFT_LOOP),
        ("nadb_statements_tried_ahead_total", "counter", "Statements of transactions that the thread of their connection carried out before the main loop had them.", &TRIED_AHEAD),
        ("nadb_statements_tried_in_vain_total", "counter", "Those of them that had to be run again: a row was changed meanwhile, say.", &TRIED_IN_VAIN),
        ("nadb_statements_waiting_for_thread", "gauge", "Statements sent from the main loop to a write thread that have not begun there.", &SENT_OFF_WAITING),
        ("nadb_statements_on_write_threads", "gauge", "Statements on write threads.", &ON_THREADS),
        ("nadb_elections_stood_total", "counter", "Elections this node stood in.", &ELECTIONS[0]),
        ("nadb_leads_won_total", "counter", "Elections this node won.", &ELECTIONS[1]),
        ("nadb_leads_ended_total", "counter", "Times this node stopped leading, also by a clean stop.", &ELECTIONS[2]),
    ] {
        p.one(name, kind, help, Some(&v.load(Relaxed).to_string()));
    }
    p.head("nadb_writes_confirmed_one_copy_total", "counter", "Writes confirmed when one data node had them and two should, by level: at default in memory, at instant on disk. Some are normal, the second copy is then milliseconds late. Not all writes of the time in which nadb_one_copy is 1: that one looks at disks only. Not counted: fast, which waits for no copy, and groups with one data node.");
    for (level, n) in ["default", "instant"].iter().zip(&ONE_COPY) {
        let _ = writeln!(p.0, "nadb_writes_confirmed_one_copy_total{{level=\"{level}\"}} {}", n.load(Relaxed));
    }
    let began = LEAD_BEGAN.load(Relaxed);
    p.one("nadb_lead_began_timestamp_seconds", "gauge", "When this node last began to lead, in seconds since 1970; not there if it has not since its start.", (began > 0).then(|| (began as f64 / 1e3).to_string()).as_deref());
    p.one("nadb_memory_limit_bytes", "gauge", "Memory this process may use: its group's limit or the machine's.", crate::limits::memory().map(|b| b.to_string()).as_deref());
    p.one("nadb_connections", "gauge", "Connections on the MySQL port.", Some(&open.to_string()));
    p.one("nadb_connections_running", "gauge", "Of these, running a statement.", Some(&busy.to_string()));
    p.head("nadb_statement_seconds", "histogram", "Statements on the MySQL port and how long they took, with sending the answer.");
    for (kind, t) in KINDS.iter().zip(&TOOK) {
        let mut n = 0;
        for (i, c) in t.counts.iter().enumerate() {
            n += c.load(Relaxed);
            let end = ENDS.get(i).map_or("+Inf".into(), |e| (*e as f64 / 1e6).to_string());
            let _ = writeln!(p.0, "nadb_statement_seconds_bucket{{kind=\"{kind}\",le=\"{end}\"}} {n}");
        }
        let _ = writeln!(p.0, "nadb_statement_seconds_sum{{kind=\"{kind}\"}} {}\nnadb_statement_seconds_count{{kind=\"{kind}\"}} {n}", t.micros.load(Relaxed) as f64 / 1e6);
    }
    p.head("nadb_differences_total", "counter", "Statements that do not act as in MySQL, by kind, which the setting `differences` refused or answered with a warning. Accepted ones are not counted.");
    for (kind, did, n) in crate::differences::counts() {
        let _ = writeln!(p.0, "nadb_differences_total{{kind=\"{kind}\",did=\"{did}\"}} {n}");
    }
    p.head("nadb_errors_total", "counter", "Errors sent to clients of the MySQL port, by MySQL's number.");
    for (code, n) in ERRORS.lock().unwrap_or_else(|p| p.into_inner()).iter() {
        let _ = writeln!(p.0, "nadb_errors_total{{code=\"{code}\"}} {n}");
    }
    p.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_the_first_word() {
        for (sql, k) in [("select 1", 0), (" /* a */ (SELECT 1)", 0), ("WITH q AS (SELECT 1) SELECT 1", 0), ("REPLACE INTO t VALUES (1)", 1), ("update t set a=1", 2), ("DELETE FROM t", 3), ("COMMIT", 4), ("", 4), ("/* never ends", 4), ("é", 4)] {
            assert_eq!(kind(sql), k, "{sql}");
        }
    }

    #[test]
    fn each_part_of_memory_has_its_own_gauge() {
        let j = crate::mysql::parse_json(r#"{"memory":{"allocator_used":11,"allocator_free":12,"statements":13,"answers":14,"transactions":15,"log":16}}"#).unwrap();
        let text = page(&j, (0, 0));
        for (i, name) in ["allocator_used", "allocator_free", "statement", "answer", "transaction", "log_pending"].iter().enumerate() {
            let line = format!("nadb_{name}_bytes {}", 11 + i);
            assert!(text.lines().any(|l| l == line), "{line}");
        }
    }

    #[test]
    fn the_longest_turn_is_forgotten_after_a_minute() {
        let parts = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 4];
        assert_eq!(longest(&parts, 0), 0);
        longest_add(&parts, 700_000, 14_000);
        longest_add(&parts, 900, 14_500);
        longest_add(&parts, 40, 31_000);
        assert_eq!((longest(&parts, 31_000), longest(&parts, 59_999)), (700_000, 700_000));
        assert_eq!((longest(&parts, 60_000), longest(&parts, 90_000)), (40, 0));
        longest_add(&parts, 30, 61_000); // in the place of the first
        assert_eq!(longest(&parts, 61_000), 40);
    }

    #[test]
    fn why_it_was_slow() {
        turn(120_000, 1_000);
        waits::TABLE_READS.time(|| std::thread::sleep(Duration::from_millis(12)));
        assert!(!page(&crate::mysql::parse_json("{}").unwrap(), (0, 0)).contains("nadb_lead_began"));
        elections(nadb_core::Elections { stood: 3, won: 2, ended: 1 }, 5_000_000);
        let began = LEAD_BEGAN.load(Relaxed);
        elections(nadb_core::Elections { stood: 3, won: 2, ended: 1 }, 9_000_000);
        assert!(began > 1_700_000_000_000 && LEAD_BEGAN.load(Relaxed) == began);
        let p = page(&crate::mysql::parse_json("{}").unwrap(), (0, 0));
        let value = |s: &str| p.lines().find_map(|l| l.strip_prefix(s)?.trim().parse::<f64>().ok()).unwrap_or_else(|| panic!("{s}\n{p}"));
        assert!(value("nadb_loop_longest_turn_seconds") >= 0.12);
        assert!(value("nadb_loop_turn_seconds_bucket{le=\"0.3\"}") > value("nadb_loop_turn_seconds_bucket{le=\"0.1\"}"));
        assert!(value("nadb_table_read_seconds_sum") >= 0.012 && value("nadb_table_read_seconds_bucket{le=\"+Inf\"}") == value("nadb_table_read_seconds_count"));
        assert_eq!([value("nadb_elections_stood_total"), value("nadb_leads_won_total"), value("nadb_leads_ended_total")], [3.0, 2.0, 1.0]);
        assert!(value("nadb_memory_limit_bytes") > 1e6 && p.contains("# TYPE nadb_log_sync_seconds histogram"));
    }

    #[test]
    fn writes_with_one_copy() {
        use nadb_core::Durability::*;
        for (level, degraded) in [(Default, true), (Instant, true), (Instant, true), (Instant, false), (Fast, false)] {
            confirmed(level, degraded);
        }
        let on = page(&crate::mysql::parse_json(r#"{"one_copy":1}"#).unwrap(), (0, 0));
        for l in ["nadb_one_copy 1", "nadb_writes_confirmed_one_copy_total{level=\"default\"} 1", "nadb_writes_confirmed_one_copy_total{level=\"instant\"} 2"] {
            assert!(on.lines().any(|x| x == l), "{l}");
        }
        assert!(!page(&crate::mysql::parse_json(r#"{"one_copy":null}"#).unwrap(), (0, 0)).contains("# TYPE nadb_one_copy "));
    }

    #[test]
    fn a_page_is_one_that_prometheus_reads() {
        ran("SELECT 1", Duration::from_micros(300));
        ran("SELECT 1", Duration::from_secs(60));
        failed(1062);
        let j = crate::mysql::parse_json(r#"{"node":1,"kind":"data","role":"peacekeeper","leader":1,"term":7,"short_rows":"stop","peers":[{"id":0,"received":5,"flushed":4}],"loop":{"flush done":{"ms":1500,"turns":2}},"sys":{"cpu_seconds":2.5,"load1":null},"steps":[{"name":"old: files","files":3,"of_files":9,"bytes":5,"of_bytes":8,"over":false,"failed":null},{"name":"b","over":true,"failed":"x"}]}"#).unwrap();
        let p = page(&j, (3, 1));
        for line in ["nadb_info{node=\"1\",kind=\"data\",role=\"peacekeeper\"} 1", "nadb_peacekeeper 1", "nadb_term 7", "nadb_peer_flushed{peer=\"0\"} 4", "nadb_loop_seconds_total{step=\"flush done\"} 1.5", "nadb_cpu_seconds_total 2.5", "nadb_connections 3", "nadb_step_files_done{step=\"old: files\"} 3", "nadb_step_bytes{step=\"old: files\"} 8", "nadb_step_over{step=\"old: files\"} 0", "nadb_step_failed{step=\"old: files\"} 0", "nadb_step_over{step=\"b\"} 1", "nadb_step_share{step=\"rows without long values\"} 0", "nadb_step_failed{step=\"b\"} 1", "nadb_connections_running 1", "# TYPE nadb_differences_total counter"] {
            assert!(p.lines().any(|l| l == line), "{line}\n{p}");
        }
        assert!(!p.contains("load1") && p.contains("nadb_errors_total{code=\"1062\"}"));
        let count = |s: &str| p.lines().find(|l| l.starts_with(s)).and_then(|l| l.rsplit(' ').next()?.parse::<u64>().ok()).unwrap();
        let (all, some) = (count("nadb_statement_seconds_count{kind=\"select\"}"), count("nadb_statement_seconds_bucket{kind=\"select\",le=\"0.0005\"}"));
        assert!(some >= 1 && all > some && count("nadb_statement_seconds_bucket{kind=\"select\",le=\"+Inf\"}") == all);
        // Each name has its TYPE once, before its values.
        for l in p.lines().filter(|l| l.starts_with("# TYPE")) {
            assert_eq!(p.matches(&format!("{l}\n")).count(), 1, "{l}");
        }
    }
}
