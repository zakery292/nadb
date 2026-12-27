//! `nadb restore`: stream a mysqldump into the cluster, then print the
//! parity report (doc 08 step B): every table with its row count in the dump
//! and in nadb, and what each table uses, in nadb's terms.

use std::collections::BTreeMap;
use std::io::BufReader;
use std::time::Instant;

use nadb_sql::ast::Stmt;
use nadb_sql::split::Statements;

use crate::cluster::Member;
use crate::{die, field, simple_request, SqlConn};

#[derive(Default)]
struct TableTally {
    rows_in_dump: u64,
    rows_loaded: u64,
    /// Statements that failed for certain.
    errors: u64,
    /// Statements whose fate was unknown (indeterminate, dropped, timed out)
    /// and could not be settled by a retry. Such a table fails parity.
    unsure: u64,
    first_error: Option<String>,
    created: bool,
    /// Column sets (lower case) of the primary key and each unique key,
    /// table-level or inline. An unsure INSERT is retried only when its rows
    /// give every column of one of them (`retry_settles`).
    keys: Vec<Vec<String>>,
    /// The auto-increment column: NULL or 0 there means "generate one".
    autoinc: Option<String>,
    retried: u64,
    /// Content checksum of the dump's rows (doc 08 §8).
    content: Content,
}

/// The dump side of a table's content checksum.
#[derive(Default)]
struct Content {
    /// Column kinds by lower-case name, from the dump's CREATE TABLE.
    kinds: BTreeMap<String, nadb_sql::value::Kind>,
    /// Fingerprint of the table definition the dump creates (keys, indexes,
    /// types, ...), compared with the definition nadb holds.
    shape: Option<String>,
    /// All column names in order (an INSERT without a column list names them all).
    all: Vec<String>,
    /// The column list the sum covers (every INSERT must use the same one).
    cols: Option<Vec<String>>,
    sum: nadb_sql::canon::Sum,
    /// One sum per column of `cols`: on a difference, names the columns.
    per_col: Vec<nadb_sql::canon::Sum>,
    /// Why the sum cannot be compared, if it cannot.
    broken: Option<String>,
}

impl Content {
    fn create(&mut self, ct: &nadb_sql::ast::CreateTable, name: &str) {
        match nadb_sql::catalog::TableDef::new(ct, 0, name) {
            Ok(t) => {
                self.shape = Some(t.shape());
                self.all = t.columns.iter().map(|c| c.name.clone()).collect();
                self.kinds = t.columns.into_iter().map(|c| (c.name.to_ascii_lowercase(), c.kind)).collect();
            }
            Err(e) => self.broken = Some(format!("table definition not usable: {}", e)),
        }
    }

    fn insert(&mut self, ins: &nadb_sql::ast::Insert, buf: &mut Vec<u8>) {
        if self.broken.is_some() {
            return;
        }
        if ins.replace || ins.ignore || !ins.on_duplicate.is_empty() {
            self.broken = Some("REPLACE / INSERT IGNORE / ON DUPLICATE KEY: rows may overwrite each other".into());
            return;
        }
        let cols = ins.columns.clone().unwrap_or_else(|| self.all.clone());
        if cols.iter().any(|c| c.contains([',', ' '])) {
            self.broken = Some("a column name holds a comma or space".into());
            return;
        }
        match &self.cols {
            None => self.cols = Some(cols.clone()),
            Some(c) if c.iter().map(|x| x.to_ascii_lowercase()).eq(cols.iter().map(|x| x.to_ascii_lowercase())) => {}
            Some(_) => {
                self.broken = Some("INSERTs name different column lists".into());
                return;
            }
        }
        let kinds: Option<Vec<&nadb_sql::value::Kind>> = cols.iter().map(|c| self.kinds.get(&c.to_ascii_lowercase())).collect();
        let Some(kinds) = kinds else {
            self.broken = Some("an INSERT names a column the table does not have".into());
            return;
        };
        for row in &ins.rows {
            if row.len() != kinds.len() {
                self.broken = Some("an INSERT row has the wrong number of values".into());
                return;
            }
            // The literal as written, before any column coercion: a coercion
            // that changes a value then shows up as a difference.
            let mut vals = Vec::with_capacity(row.len());
            for (e, k) in row.iter().zip(&kinds) {
                let v = match e {
                    nadb_sql::ast::Expr::Lit(l) => nadb_sql::eval::lit_value(l),
                    _ => {
                        self.broken = Some("an INSERT value is an expression, not a literal".into());
                        return;
                    }
                };
                if matches!(k, nadb_sql::value::Kind::Bytes { .. }) && matches!(&v, nadb_sql::value::Value::Text(t) if t.contains('\u{FFFD}')) {
                    self.broken = Some("binary data written as text that is not UTF-8 (dump with --hex-blob)".into());
                    return;
                }
                vals.push(v);
            }
            self.sum.add(kinds.iter().copied().zip(vals.iter()), buf);
            self.per_col.resize(kinds.len(), Default::default());
            for ((s, k), v) in self.per_col.iter_mut().zip(&kinds).zip(&vals) {
                s.add([(*k, v)], buf);
            }
        }
    }
}

/// `verify_only`: write nothing; read the dump and check the database already
/// holds exactly what it describes (same report, same exit code).
pub fn run(members: Vec<Member>, file: &str, db: &str, verify_only: bool) {
    let f = std::fs::File::open(file).unwrap_or_else(|e| die(&format!("{}: {}", file, e)));
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut stmts = Statements::new(BufReader::with_capacity(4 << 20, f));
    // Allow for an election in progress (normally ~300 ms) before giving up.
    let wait = Instant::now();
    while crate::find_leader(&members).is_none() {
        if wait.elapsed().as_secs() >= 10 {
            die("no Peacekeeper reachable for 10 s: is the cluster running? (nadb status)");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let mut conn = SqlConn::new(members.clone());
    let mut tally: BTreeMap<String, TableTally> = BTreeMap::new();
    let mut skipped: BTreeMap<String, u64> = BTreeMap::new();
    let mut other_errors: Vec<String> = Vec::new();
    let t0 = Instant::now();
    let mut last = Instant::now();
    let mut sent = 0u64;
    let mut buf = Vec::new();
    let mut window: std::collections::VecDeque<Pending> = std::collections::VecDeque::new();
    if verify_only {
        eprintln!("verify only: {} ({:.1} MB) against database '{}' (nothing is written)", file, total as f64 / 1e6, db);
    } else {
        eprintln!("restore: {} ({:.1} MB) into database '{}'", file, total as f64 / 1e6, db);
    }
    while let Some(stmt) = stmts.next() {
        let text = stmt.unwrap_or_else(|e| die(&format!("reading {}: {}", file, e)));
        // Parse here too: to count rows per table, and to skip what nadb ignores without a round trip.
        let parsed = match nadb_sql::Parser::new(&text).and_then(|mut p| p.next_stmt()) {
            Ok(Some(p)) => p.stmt,
            Ok(None) => continue,
            Err(e) => {
                other_errors.push(format!("unreadable statement: {} — {}", e, text.chars().take(80).collect::<String>()));
                continue;
            }
        };
        let (table, rows) = match &parsed {
            Stmt::Other(w) => {
                // Only statements known to carry no data may be passed over;
                // anything else (UPDATE, DELETE, a real ALTER, ...) would change
                // what MySQL holds, so skipping it breaks parity.
                if harmless(w, &text) {
                    *skipped.entry(w.clone()).or_default() += 1;
                } else {
                    other_errors.push(format!("statement not supported by restore, not applied: {}", text.trim().chars().take(80).collect::<String>()));
                }
                continue;
            }
            Stmt::CreateTable(ct) => (Some(ct.name.clone()), 0),
            Stmt::Insert(i) => (Some(i.table.clone()), i.rows.len() as u64),
            Stmt::DropTable { names, .. } => {
                // mysqldump drops each table before creating it; a drop after
                // the CREATE would leave a final state the report cannot check.
                if let Some(n) = names.iter().find(|n| tally.contains_key(n.rsplit('.').next().unwrap_or(n))) {
                    other_errors.push(format!("the dump drops table {} after creating it: not supported, not applied", n));
                    continue;
                }
                (None, 0)
            }
        };
        if let Some(t) = &table {
            let e = tally.entry(t.clone()).or_default();
            e.rows_in_dump += rows;
            match &parsed {
                Stmt::CreateTable(ct) => e.content.create(ct, &format!("{}.{}", db, t)),
                Stmt::Insert(i) => e.content.insert(i, &mut buf),
                _ => {}
            }
        }
        sent += 1;
        let item = Pending { text, parsed, table };
        if verify_only {
            // As if every statement succeeded: the checksums decide.
            let r = match &item.parsed {
                Stmt::Insert(i) => format!("{{\"ok\":true,\"affected\":{}}}", i.rows.len()),
                _ => "{\"ok\":true}".to_string(),
            };
            settle(&mut conn, db, &mut tally, &mut other_errors, sent, item, r);
            continue;
        }
        if matches!(item.parsed, Stmt::Insert(_)) {
            // INSERTs are pipelined: up to WINDOW in flight, answers in order.
            if conn.send(db, &item.text).is_ok() {
                window.push_back(item);
                if window.len() >= WINDOW {
                    take_oldest(&mut conn, db, &mut tally, &mut other_errors, sent, &mut window);
                }
            } else {
                conn.reset();
                drain(&mut conn, db, &mut tally, &mut other_errors, sent, &mut window);
                let r = conn.run(db, &item.text);
                settle(&mut conn, db, &mut tally, &mut other_errors, sent, item, r);
            }
        } else {
            // Anything else waits for every earlier statement's answer.
            drain(&mut conn, db, &mut tally, &mut other_errors, sent, &mut window);
            let r = conn.run(db, &item.text);
            settle(&mut conn, db, &mut tally, &mut other_errors, sent, item, r);
        }
        if last.elapsed().as_secs() >= 2 {
            last = Instant::now();
            let done = stmts.bytes_read as f64;
            let rows: u64 = tally.values().map(|t| t.rows_loaded).sum();
            eprintln!(
                "  {:5.1}%  {:.1} MB  {} statements sent  {} rows confirmed  {:.0} rows/s",
                if total > 0 { done * 100.0 / total as f64 } else { 0.0 },
                done / 1e6,
                sent,
                rows,
                rows as f64 / t0.elapsed().as_secs_f64()
            );
        }
    }
    drain(&mut conn, db, &mut tally, &mut other_errors, sent, &mut window);
    let secs = t0.elapsed().as_secs_f64();
    let rows: u64 = tally.values().map(|t| t.rows_loaded).sum();
    eprintln!("restore: {} statements, {} rows in {:.1} s ({:.0} rows/s)", sent, rows, secs, rows as f64 / secs);
    report(&members, db, &tally, &skipped, &other_errors, verify_only);
}

fn detail(r: &str) -> String {
    field(r, "detail").or(field(r, "error")).unwrap_or(r).to_string()
}

fn num(json: &str, key: &str) -> u64 {
    field(json, key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// INSERTs in flight at once during a restore.
const WINDOW: usize = 8;

/// A statement sent and not yet settled.
struct Pending {
    text: String,
    parsed: Stmt,
    table: Option<String>,
}

/// The answer says the statement must be settled with nothing else in
/// flight: it did not run (not the Peacekeeper), or may not have.
fn needs_sync(r: &str) -> bool {
    matches!(
        field(r, "error"),
        Some("not_leader") | Some("retry") | Some("indeterminate") | Some("connection_lost") | Some("timeout") | Some("no_peacekeeper")
    )
}

fn lost() -> String {
    "{\"ok\":false,\"error\":\"connection_lost\",\"detail\":\"connection to the Peacekeeper dropped; the statement may or may not have run\"}".into()
}

/// Settle the oldest statement in flight; if its answer needs a retry,
/// first collect every later answer so the retry runs alone.
fn take_oldest(conn: &mut SqlConn, db: &str, tally: &mut BTreeMap<String, TableTally>, other_errors: &mut Vec<String>, sent: u64, window: &mut std::collections::VecDeque<Pending>) {
    let Some(item) = window.pop_front() else {
        return;
    };
    let r = conn.recv().unwrap_or_else(|_| {
        conn.reset();
        lost()
    });
    if needs_sync(&r) {
        let rest = collect(conn, window);
        settle(conn, db, tally, other_errors, sent, item, r);
        for (it, r) in rest {
            settle(conn, db, tally, other_errors, sent, it, r);
        }
    } else {
        settle(conn, db, tally, other_errors, sent, item, r);
    }
}

/// Answers for everything in flight, in order (after a broken connection,
/// the rest count as lost).
fn collect(conn: &mut SqlConn, window: &mut std::collections::VecDeque<Pending>) -> Vec<(Pending, String)> {
    let mut out = Vec::new();
    let mut broken = false;
    while let Some(it) = window.pop_front() {
        let r = if broken {
            lost()
        } else {
            conn.recv().unwrap_or_else(|_| {
                broken = true;
                conn.reset();
                lost()
            })
        };
        out.push((it, r));
    }
    out
}

fn drain(conn: &mut SqlConn, db: &str, tally: &mut BTreeMap<String, TableTally>, other_errors: &mut Vec<String>, sent: u64, window: &mut std::collections::VecDeque<Pending>) {
    for (it, r) in collect(conn, window) {
        settle(conn, db, tally, other_errors, sent, it, r);
    }
}

/// Record one statement's answer, retrying it first when it certainly did
/// not run (re-send) or may not have (retry on a keyed table: success, or a
/// duplicate on its first row, which proves the first attempt committed).
/// Runs with nothing else in flight whenever it has to retry.
fn settle(conn: &mut SqlConn, db: &str, tally: &mut BTreeMap<String, TableTally>, other_errors: &mut Vec<String>, sent: u64, item: Pending, r: String) {
    let Pending { text: _, parsed, table } = &item;
    let (parsed, table) = (parsed, table);
    let mut r = r;
    // Sent to a node that is not the Peacekeeper, or answered "retry" (it read
    // a statement that was not confirmed): it certainly wrote nothing.
    if matches!(field(&r, "error"), Some("not_leader") | Some("retry")) {
        r = conn.run(db, &item.text);
    }
    // "Indeterminate" (leadership changed mid-statement) or a dropped
    // connection: the statement may or may not have committed. Statements
    // are atomic, so on a keyed table a retry settles it: it succeeds
    // (the first did not commit) or hits a duplicate key on its first row
    // (it did). Either way the rows are then there exactly once.
    if let (Stmt::Insert(ins), Some(t)) = (&parsed, &table) {
        let unsure = |r: &str| matches!(field(r, "error"), Some("indeterminate") | Some("connection_lost") | Some("timeout"));
        let keyed = tally.get(t).is_some_and(|e| retry_settles(e, ins));
        let mut tries = 0;
        while unsure(&r) && keyed && tries < 5 {
            tries += 1;
            let again = conn.run(db, &item.text);
            if field(&again, "ok") != Some("true") && detail(&again).contains("duplicate") {
                r = format!("{{\"ok\":true,\"affected\":{}}}", ins.rows.len());
            } else {
                r = again;
            }
            tally.get_mut(t).unwrap().retried += 1;
        }
    }
    if field(&r, "error") == Some("no_peacekeeper") {
        die(&format!("lost the cluster after {} statements (no Peacekeeper for 10 s); the dump is only partly loaded", sent));
    }
    let ok = field(&r, "ok") == Some("true");
    match (&table, &parsed) {
        (Some(t), Stmt::CreateTable(ct)) => {
            let e = tally.get_mut(t).unwrap();
            e.created = ok;
            (e.keys, e.autoinc) = key_columns(ct);
            if !ok {
                e.errors += 1;
                e.first_error.get_or_insert(detail(&r));
            }
        }
        (Some(t), _) => {
            let e = tally.get_mut(t).unwrap();
            if ok {
                e.rows_loaded += field(&r, "affected").and_then(|a| a.parse().ok()).unwrap_or(0);
            } else if matches!(field(&r, "error"), Some("indeterminate") | Some("connection_lost") | Some("timeout")) {
                e.unsure += 1;
            } else {
                e.errors += 1;
                e.first_error.get_or_insert(detail(&r));
            }
        }
        (None, _) if !ok => other_errors.push(detail(&r)),
        _ => {}
    }
}

/// The primary key and unique keys of a table as lower-case column sets
/// (keys with a functional part are left out), and its auto-increment column.
fn key_columns(ct: &nadb_sql::ast::CreateTable) -> (Vec<Vec<String>>, Option<String>) {
    use nadb_sql::ast::IndexKind;
    let mut keys: Vec<Vec<String>> = ct
        .indexes
        .iter()
        .filter(|i| matches!(i.kind, IndexKind::Primary | IndexKind::Unique))
        .filter_map(|i| i.parts.iter().map(|p| p.column.as_ref().map(|c| c.to_ascii_lowercase())).collect())
        .collect();
    for c in &ct.columns {
        if c.inline_primary || c.inline_unique {
            keys.push(vec![c.name.to_ascii_lowercase()]);
        }
    }
    let autoinc = ct.columns.iter().find(|c| c.auto_increment).map(|c| c.name.to_ascii_lowercase());
    (keys, autoinc)
}

/// A retry proves what happened to an unsure INSERT only if every row
/// carries a whole key of its own: then the retry either succeeds (the first
/// attempt did not commit) or hits a duplicate (it did). Rows whose key is
/// generated (auto-increment left out, NULL or 0) would be inserted again.
fn retry_settles(e: &TableTally, ins: &nadb_sql::ast::Insert) -> bool {
    use nadb_sql::ast::{Expr, Lit};
    let cols: Vec<String> = ins.columns.clone().unwrap_or_else(|| e.content.all.clone()).iter().map(|c| c.to_ascii_lowercase()).collect();
    e.keys.iter().any(|key| {
        let Some(at): Option<Vec<usize>> = key.iter().map(|k| cols.iter().position(|c| c == k)).collect() else {
            return false;
        };
        ins.rows.iter().all(|row| {
            at.iter().all(|&i| match row.get(i) {
                Some(Expr::Lit(Lit::Null)) | None => false,
                // The executor generates an id for any value that coerces to
                // NULL or <= 0 in the column's type (0.1 → 0, '-1' → -1).
                Some(Expr::Lit(l)) if e.autoinc.as_deref() == Some(cols[i].as_str()) => e
                    .content
                    .kinds
                    .get(&cols[i])
                    .and_then(|k| nadb_sql::eval::lit_value(l).coerce(k).ok())
                    .and_then(|v| v.as_i128())
                    .is_some_and(|n| n > 0),
                Some(Expr::Lit(_)) => true,
                Some(_) => false,
            })
        })
    })
}

/// Dump statements that change no data: session settings, table locks, the
/// key toggles mysqldump wraps around each table's rows, and the database
/// selection (the target database is named on the command line).
fn harmless(word: &str, text: &str) -> bool {
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ';')
        .filter(|w| !w.is_empty() && !w.starts_with("/*") && *w != "*/")
        .take(6)
        .map(|w| w.to_ascii_uppercase())
        .collect();
    match word {
        "SET" | "LOCK" | "UNLOCK" | "USE" => true,
        "ALTER" => words.len() == 5 && words[1] == "TABLE" && (words[3] == "DISABLE" || words[3] == "ENABLE") && words[4] == "KEYS",
        "CREATE" | "DROP" => words.get(1).map_or(false, |w| w == "DATABASE" || w == "SCHEMA"),
        _ => false,
    }
}

/// A commit barrier: once confirmed, every statement sent before it is
/// settled for good (committed, or lost with an old term), so later reads
/// see the final state. Its log index, or None if it could not be confirmed.
fn barrier(members: &[Member]) -> Option<u64> {
    for _ in 0..5 {
        if let Some(r) = crate::slow_request(members, "BARRIER", std::time::Duration::from_secs(60)) {
            if field(&r, "ok") == Some("true") {
                return field(&r, "index").and_then(|i| i.parse().ok());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    None
}

/// A read (COUNT / CHECKSUM) answered at or after log index `min_at`.
fn read_after(members: &[Member], line: &str, wait: std::time::Duration, min_at: u64) -> Option<String> {
    for _ in 0..100 {
        let r = crate::slow_request(members, line, wait).filter(|r| field(r, "ok") == Some("true"))?;
        if field(&r, "at").and_then(|a| a.parse::<u64>().ok()).is_some_and(|a| a >= min_at) {
            return Some(r);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

fn report(members: &[Member], db: &str, tally: &BTreeMap<String, TableTally>, skipped: &BTreeMap<String, u64>, other: &[String], verify_only: bool) {
    // Let what this restore sent settle before checking (a verify writes
    // nothing, not even the barrier). Unsure statements are failed anyway.
    let settled = if verify_only { Some(0) } else { barrier(members) };
    if settled.is_none() {
        eprintln!("restore: could not confirm a commit barrier; the checks may not see the last statements");
    }
    let min_at = settled.unwrap_or(0);
    let tables = simple_request(members, "TABLES").unwrap_or_default();
    // Split the TABLES reply into one JSON object per table.
    let mut info: BTreeMap<String, String> = BTreeMap::new();
    for obj in tables.split("{\"name\":").skip(1) {
        let obj = format!("{{\"name\":{}", obj);
        if let Some(n) = field(&obj, "name") {
            info.insert(n.to_string(), obj.clone());
        }
    }
    println!();
    println!("PARITY REPORT — database '{}'", db);
    println!(
        "{:<44} {:>10} {:>10}  {:<7} {:<6} {:>4} {:>4} {:>3} {:>3} {:>3}  notes",
        "table", "dump rows", "nadb rows", "content", "match", "idx", "uniq", "fk", "gen", "ai"
    );
    let (mut ok_tables, mut bad_tables) = (0, 0);
    let mut totals = [0u64; 9];
    for (name, t) in tally {
        let full = format!("{}.{}", db, name);
        let i = info.get(&full).cloned().unwrap_or_default();
        let wait = std::time::Duration::from_secs(1800);
        // Content checksum over the columns the dump wrote; its row count
        // doubles as the count. A table with no rows in the dump has no column
        // list: an empty table has the empty sum.
        let c = &t.content;
        let cols = c.cols.clone().unwrap_or_else(|| c.all.clone());
        let check = if c.broken.is_none() && !cols.is_empty() {
            read_after(members, &format!("CHECKSUM {} {}", full, cols.join(",")), wait, min_at)
        } else {
            None
        };
        let count = match &check {
            Some(r) => Some(r.clone()),
            None => read_after(members, &format!("COUNT {}", full), wait, min_at),
        };
        let nrows = count.as_ref().map(|r| num(r, "rows"));
        let want_sum = format!("{:016x}", c.sum.sum);
        let got_sum = check.as_ref().and_then(|r| field(r, "sum")).map(String::from);
        let content_ok = c.broken.is_none() && got_sum.as_deref() == Some(want_sum.as_str());
        // The definition too: a key or index the dump has and nadb lacks (or
        // the reverse) is a difference even when the rows agree.
        let shape_ok = c.shape.is_some() && field(&i, "shape") == c.shape.as_deref();
        // Unsure statements are decided by the checks, but only after the
        // barrier: before it they could still commit.
        // An unsure statement that no retry settled fails the table: it may
        // still be queued on the Peacekeeper (a barrier can overtake it) and
        // commit after these checks, so no later read can prove it.
        let matched = t.created && nrows == Some(t.rows_in_dump) && content_ok && shape_ok && t.errors == 0 && t.unsure == 0;
        let nrows_s = nrows.map(|n| n.to_string()).unwrap_or_else(|| "unknown".into());
        if matched {
            ok_tables += 1;
        } else {
            bad_tables += 1;
        }
        for (k, key) in ["indexes", "unique", "foreign_keys", "generated", "folded_text", "choice", "json", "auto_timestamps"]
            .iter()
            .enumerate()
        {
            totals[k] += num(&i, key);
        }
        totals[8] += (field(&i, "auto_increment") == Some("true")) as u64;
        let note = match (&t.first_error, t.created) {
            (_, false) if i.is_empty() => {
                format!("NOT CREATED: {}", t.first_error.clone().unwrap_or_default())
            }
            (Some(e), _) if t.unsure > 0 => format!("{} failed statement(s): {}; and {} unsure", t.errors, e, t.unsure),
            (Some(e), _) => format!("{} failed statement(s): {}", t.errors, e),
            (None, _) if t.unsure > 0 => format!(
                "{} statement(s) of unknown outcome that a retry cannot settle (rows without their own key); they may still commit: check again later with --verify-only",
                t.unsure
            ),
            (None, _) if nrows.is_none() => "could not count rows".to_string(),
            (None, _) if matched && t.retried > 0 => {
                format!("{} unsure statement(s) retried and settled", t.retried)
            }
            (None, _) if nrows != Some(t.rows_in_dump) => "row count differs".to_string(),
            (None, _) if !shape_ok => "table definition differs (columns, types, keys or indexes)".to_string(),
            (None, _) if c.broken.is_some() => format!("content not comparable: {}", c.broken.clone().unwrap_or_default()),
            (None, _) if got_sum.is_none() => "could not checksum the content".to_string(),
            (None, _) if !matched => {
                // Narrow it down: which columns differ.
                let bad: Vec<String> = cols
                    .iter()
                    .zip(&c.per_col)
                    .filter(|(col, want)| {
                        let r = crate::slow_request(members, &format!("CHECKSUM {} {}", full, col), wait);
                        r.as_deref().and_then(|r| field(r, "sum")) != Some(format!("{:016x}", want.sum).as_str())
                    })
                    .map(|(col, _)| col.clone())
                    .collect();
                format!(
                    "CONTENT DIFFERS in column(s) {}: dump sum {} nadb sum {}",
                    bad.join(", "),
                    want_sum,
                    got_sum.clone().unwrap_or_default()
                )
            }
            _ => String::new(),
        };
        println!(
            "{:<44} {:>10} {:>10}  {:<7} {:<6} {:>4} {:>4} {:>3} {:>3} {:>3}  {}",
            name.chars().take(44).collect::<String>(),
            t.rows_in_dump,
            nrows_s,
            if content_ok {
                "same"
            } else if c.broken.is_some() {
                "n/a"
            } else {
                "DIFF"
            },
            if matched { "yes" } else { "NO" },
            num(&i, "indexes"),
            num(&i, "unique"),
            num(&i, "foreign_keys"),
            num(&i, "generated"),
            if field(&i, "auto_increment") == Some("true") { "yes" } else { "" },
            note.chars().take(110).collect::<String>()
        );
    }
    println!();
    println!(
        "{} of {} tables restored with identical row counts and content{}",
        ok_tables,
        ok_tables + bad_tables,
        if bad_tables > 0 {
            format!(", {} with differences (see notes)", bad_tables)
        } else {
            String::new()
        }
    );
    println!("Feature parity (MySQL → nadb):");
    println!("  {:>5} secondary indexes  → ordered index ranges in the engine", totals[0]);
    println!("  {:>5} unique keys        → enforced on every write (case-insensitive where MySQL was)", totals[1]);
    println!("  {:>5} foreign keys       → stored with their rules; enforcement on writes not built yet", totals[2]);
    println!("  {:>5} generated columns  → computed on the Peacekeeper, identical on every node", totals[3]);
    println!("  {:>5} auto-increment     → counters in the catalog, decided by the Peacekeeper", totals[8]);
    println!("  {:>5} auto timestamps    → time decided once per statement, shipped in the log", totals[7]);
    println!("  {:>5} *_ci text columns  → 'folded' text (case and accent blind)", totals[4]);
    println!("  {:>5} ENUM/SET columns   → 'choice' columns, members checked", totals[5]);
    println!("  {:>5} JSON columns       → json text (path queries come with the query layer)", totals[6]);
    if !skipped.is_empty() {
        let s: Vec<String> = skipped.iter().map(|(k, v)| format!("{} ×{}", k, v)).collect();
        println!("Dump statements not needed by nadb (session settings, locks): {}", s.join(", "));
    }
    for e in other.iter().take(10) {
        println!("other error: {}", e);
    }
    // Automated migrations rely on the exit code: anything short of full
    // parity is a failure.
    if ok_tables + bad_tables == 0 {
        // An empty or truncated dump must never pass as a restore.
        eprintln!("restore: NOT at parity (the dump defines no tables)");
        std::process::exit(1);
    }
    if bad_tables > 0 || !other.is_empty() {
        eprintln!("restore: NOT at parity ({} tables differ, {} other errors)", bad_tables, other.len());
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::harmless;

    #[test]
    fn only_dataless_statements_are_skipped() {
        assert!(harmless("SET", "SET NAMES utf8mb4"));
        assert!(harmless("LOCK", "LOCK TABLES `t` WRITE"));
        assert!(harmless("UNLOCK", "UNLOCK TABLES"));
        assert!(harmless("ALTER", "/*!40000 ALTER TABLE `t` DISABLE KEYS */"));
        assert!(harmless("ALTER", "ALTER TABLE `t` ENABLE KEYS"));
        assert!(harmless("CREATE", "CREATE DATABASE /*!32312 IF NOT EXISTS*/ `d`"));
        assert!(harmless("USE", "USE `d`"));
        assert!(!harmless("UPDATE", "UPDATE t SET a = 1"));
        assert!(!harmless("DELETE", "DELETE FROM t"));
        assert!(!harmless("ALTER", "ALTER TABLE `t` ADD COLUMN b INT"));
        assert!(!harmless("ALTER", "ALTER TABLE `t` DISABLE KEYS, ADD COLUMN b INT"));
        assert!(!harmless("CREATE", "CREATE VIEW v AS SELECT 1"));
        assert!(!harmless("TRUNCATE", "TRUNCATE t"));
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    fn table(ddl: &str) -> TableTally {
        let Stmt::CreateTable(ct) = nadb_sql::parse_script(ddl).unwrap().remove(0).stmt else { panic!() };
        let mut t = TableTally::default();
        t.content.create(&ct, "db.t");
        (t.keys, t.autoinc) = key_columns(&ct);
        t
    }

    fn settles(t: &TableTally, insert: &str) -> bool {
        let Stmt::Insert(ins) = nadb_sql::parse_script(insert).unwrap().remove(0).stmt else { panic!() };
        retry_settles(t, &ins)
    }

    /// Review probes (genpk, inline): a retry proves the outcome only when
    /// every row carries a whole key of its own.
    #[test]
    fn a_retry_settles_only_rows_that_carry_their_key() {
        let gen = table("CREATE TABLE t (id INT AUTO_INCREMENT, v INT, PRIMARY KEY(id))");
        assert!(!settles(&gen, "INSERT INTO t (v) VALUES (1),(2)"), "generated ids");
        assert!(!settles(&gen, "INSERT INTO t VALUES (NULL,1)"), "NULL id is generated");
        assert!(!settles(&gen, "INSERT INTO t VALUES (0,1)"), "0 id is generated");
        assert!(!settles(&gen, "INSERT INTO t VALUES (5,1),(0,2)"), "one generated row is enough to refuse");
        assert!(settles(&gen, "INSERT INTO t VALUES (5,1),(6,2)"), "explicit ids");
        // Review finding: judged after coercion, as the executor does.
        assert!(!settles(&gen, "INSERT INTO t VALUES (0.1,44)"), "0.1 coerces to 0: generated");
        assert!(!settles(&gen, "INSERT INTO t VALUES ('-1',44)"), "'-1' is not positive: generated");
        assert!(!settles(&gen, "INSERT INTO t VALUES (8,44),(0.1,45)"), "one generated row");
        assert!(!settles(&gen, "INSERT INTO t VALUES ('x',44)"), "does not coerce: refuse");
        assert!(settles(&gen, "INSERT INTO t VALUES ('7',44),(8.4,45)"), "coerce to positive ids");
        let inline = table("CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        assert!(settles(&inline, "INSERT INTO t VALUES (1,1)"), "inline primary key");
        let uniq = table("CREATE TABLE t (id INT AUTO_INCREMENT, sn VARCHAR(9), ts INT, PRIMARY KEY(id), UNIQUE KEY u (sn, ts))");
        assert!(settles(&uniq, "INSERT INTO t (sn, ts) VALUES ('a',1)"), "a whole unique key");
        assert!(!settles(&uniq, "INSERT INTO t (sn) VALUES ('a')"), "part of a unique key");
        assert!(!settles(&uniq, "INSERT INTO t (sn, ts) VALUES ('a',NULL)"), "NULL never collides");
    }
}
