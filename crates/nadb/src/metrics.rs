//! `GET /metrics`: this node's figures in the text form that Prometheus reads.
//! What the node knows of itself is what `/api/status` says; statements,
//! their errors and how long they took are counted here, for the connections
//! of this node's MySQL port. No figure names a table, an account or a value.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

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
    fn a_page_is_one_that_prometheus_reads() {
        ran("SELECT 1", Duration::from_micros(300));
        ran("SELECT 1", Duration::from_secs(60));
        failed(1062);
        let j = crate::mysql::parse_json(r#"{"node":1,"kind":"data","role":"peacekeeper","leader":1,"term":7,"peers":[{"id":0,"received":5,"flushed":4}],"loop":{"flush done":{"ms":1500,"turns":2}},"sys":{"cpu_seconds":2.5,"load1":null}}"#).unwrap();
        let p = page(&j, (3, 1));
        for line in ["nadb_info{node=\"1\",kind=\"data\",role=\"peacekeeper\"} 1", "nadb_peacekeeper 1", "nadb_term 7", "nadb_peer_flushed{peer=\"0\"} 4", "nadb_loop_seconds_total{step=\"flush done\"} 1.5", "nadb_cpu_seconds_total 2.5", "nadb_connections 3", "nadb_connections_running 1"] {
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
