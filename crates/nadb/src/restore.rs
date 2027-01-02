//! `nadb restore`: stream a mysqldump into the cluster, then print the
//! parity report (doc 08 step B): every table with its row count in the dump
//! and in nadb, and what each table uses, in nadb's terms.

use std::collections::BTreeMap;
use std::io::BufReader;
use std::time::Instant;

use nadb_sql::ast::Stmt;
use nadb_sql::split::Statements;

use crate::cluster::Member;
use crate::server::esc;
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
    /// Rows are not sent to this table: its CREATE failed, or it already
    /// existed with a different definition (the dump's keys and types do not
    /// hold there, so writes and retries could go wrong).
    blocked: Option<String>,
    /// Rows may go into it though the dump did not make it.
    into_existing: bool,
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
    /// It has a TIMESTAMP column.
    stamps: bool,
    /// Why the sum cannot be compared, if it cannot.
    broken: Option<String>,
}

impl Content {
    fn create(&mut self, ct: &nadb_sql::ast::CreateTable, name: &str) {
        // (With the index that is added for a foreign key without one.)
        let mut ct = ct.clone();
        let db = name.split_once('.').map_or("", |(db, _)| db);
        for fk in &mut ct.foreign_keys {
            if let Some(table) = fk.ref_table.strip_prefix('\u{2}') {
                fk.ref_table = format!("{}.{}", db, table);
            }
        }
        match nadb_sql::exec::as_made(&ct, 0, name) {
            Ok((t, _)) => {
                self.shape = Some(t.shape());
                self.stamps = t.columns.iter().any(|c| c.stamp);
                // (The columns a dump has: no hidden row id or key column.)
                self.all = t.shown().iter().map(|c| c.name.clone()).collect();
                self.kinds = t.shown().iter().map(|c| (c.name.to_ascii_lowercase(), c.kind.clone())).collect();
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
///
/// `into_existing`: rows go into tables too that this dump does not make.
pub fn run(members: Vec<Member>, file: &str, db: &str, verify_only: bool, into_existing: bool) {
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
    // (As a connection to MySQL begins; then as the dump itself says.)
    let mut reading = crate::dumpset::Reading::default();
    conn.opts = reading.opts();
    let mut tally: BTreeMap<String, TableTally> = BTreeMap::new();
    let mut skipped: BTreeMap<String, u64> = BTreeMap::new();
    let mut other_errors: Vec<String> = Vec::new();
    let t0 = Instant::now();
    let mut last = Instant::now();
    let mut sent = 0u64;
    let mut buf = Vec::new();
    let mut window: std::collections::VecDeque<Pending> = std::collections::VecDeque::new();
    // For the import record (doc: the console's Imports screen).
    let mut stats = RunStats { t0: Some(t0), ..Default::default() };
    if verify_only {
        eprintln!("verify only: {} ({:.1} MB) against database '{}' (nothing is written)", file, total as f64 / 1e6, db);
    } else {
        eprintln!("restore: {} ({:.1} MB) into database '{}'", file, total as f64 / 1e6, db);
    }
    // An empty dump still makes the target. Older dotted targets are
    // addressed through the tables they already have.
    if !verify_only && !db.contains('.') {
        let r = conn.run("main", &format!("CREATE DATABASE IF NOT EXISTS `{}`", db.replace('`', "``")));
        if field(&r, "ok") != Some("true") {
            die(&detail(&r));
        }
    }
    // A verify writes nothing to the cluster, so it keeps no import record.
    let journal = if verify_only { None } else { Journal::start(&members, file, db) };
    let mut triggers = crate::dumptrig::Triggers::default();
    let mut procedures = crate::dumpproc::Procedures::default();
    // What the dump has and nadb has not (routines, events): kind, names.
    let mut left_out: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut databases = std::collections::BTreeSet::new();
    // DROPs that wait for the dump to make the thing again: a dump has one
    // before each CREATE, and any other takes away what it does not know.
    let mut drops: BTreeMap<String, (u64, Vec<&str>)> = BTreeMap::new();
    let mut keys: Vec<Look> = Vec::new();
    // Tables with a TIMESTAMP whose rows came before any SET time_zone.
    let mut zoneless = std::collections::BTreeSet::new();
    // Where and why the file was read no further, and that statement.
    let mut stopped: Option<(u64, String, String)> = None;
    let mut open = Open::default();
    while let Some(piece) = stmts.next() {
        let piece = piece.unwrap_or_else(|e| die(&format!("reading {}: {}", file, e)));
        let (bytes, line) = (&piece.text, piece.line);
        let seen = || excerpt(&String::from_utf8_lossy(bytes));
        if let Some(why) = piece.stop {
            stopped = Some((line, why, seen()));
            break;
        }
        if piece.open {
            stopped = Some((line, "the file ends within this statement: its delimiter does not come".into(), seen()));
            break;
        }
        // (A value of another character set as X'...', no byte lost.)
        let set = reading.foreign_set().filter(|_| !bytes.is_ascii());
        let read = match set {
            Some(cs) => Err(format!("the dump is written in {} (SET NAMES or character_set_client), nadb reads UTF-8, and this has other characters than ASCII. Write it again: mysqldump --default-character-set=utf8mb4", cs)),
            None => reading.text(bytes),
        };
        let (text, bad) = match read {
            Ok(t) => (t, None),
            Err(e) => (String::from_utf8_lossy(bytes).into_owned(), Some(e)),
        };
        // (Not of the rows: they are most of the dump, and none of these.)
        let rows = matches!(bare(&text).split(|c: char| !c.is_ascii_alphabetic()).next(), Some(w) if w.eq_ignore_ascii_case("INSERT") || w.eq_ignore_ascii_case("REPLACE"));
        if !rows {
            let words = crate::cut::words(&text);
            if words.is_empty() {
                continue;
            }
            if let Some(why) = crate::cut::piece(&words) {
                stopped = Some((line, why, seen()));
                break;
            }
            let shape = shape_of(&text);
            match open.saw(&words, line) {
                Ok(true) => {
                    stats.statements += 1;
                    *skipped.entry("ROLLBACK".into()).or_default() += 1;
                    continue;
                }
                Ok(false) => {}
                Err(why) => {
                    stopped = Some((line, why, seen()));
                    break;
                }
            }
            if let Some((kind, name)) = left(&shape) {
                stats.statements += 1;
                if matches!(kind, "trigger" | "procedure" | "function") {
                    let read = match bad {
                        Some(e) => Err(e),
                        None => one(&text),
                    };
                    // (Cut off: what it is cannot be told.)
                    if let (Err(why), true) = (&read, piece.last) {
                        stopped = Some((line, why.clone(), seen()));
                        break;
                    }
                    if kind == "trigger" {
                        triggers.keep(line, name, text, read, &reading);
                    } else {
                        procedures.keep(kind, line, text, name, read, &reading);
                        if kind == "function" && !verify_only {
                            drain(&mut conn, db, &mut tally, &mut other_errors, sent, &mut window);
                            procedures.functions_now(&mut conn, db);
                        }
                    }
                    continue;
                }
                left_out.entry(kind).or_default().push(name);
                continue;
            }
            if shape.verb == "SET" && bad.is_none() {
                stats.statements += 1;
                let before = reading.autocommit();
                if let Err(why) = reading.set(&text) {
                    stopped = Some((line, why, seen()));
                    break;
                }
                if !before && reading.autocommit() {
                    open.commit();
                }
                // (What is in flight may be sent once more: as it was read.)
                drain(&mut conn, db, &mut tally, &mut other_errors, sent, &mut window);
                conn.opts = reading.opts();
                conn.nofk = !reading.foreign_keys();
                let (plain, ansi) = reading.quotes();
                stmts.read_as(plain, ansi);
                *skipped.entry("SET".into()).or_default() += 1;
                continue;
            }
        }
        if let Some(e) = bad {
            stats.statements += 1;
            stats.unreadable += 1;
            let shape = shape_of(&text);
            let told = shape.verb == "CREATE VIEW" || set.is_none() && matches!(shape.verb.as_str(), "INSERT" | "REPLACE" | "CREATE TABLE");
            if !told || e.contains("no end") {
                stats.unreadable -= 1;
                stopped = Some((line, e, seen()));
                break;
            }
            not_sent(&mut tally, &shape, &e);
            other_errors.push(format!("line {}: unreadable statement: {} — {}", line, e, excerpt(&text)));
            continue;
        }
        // Parse here too: to count rows per table, and to skip what nadb ignores without a round trip.
        let read = nadb_sql::Parser::new(&text).and_then(|mut p| {
            let first = p.next_stmt()?;
            Ok((first, !matches!(p.next_stmt(), Ok(None))))
        });
        let parsed = match read {
            Ok((Some(_), true)) => {
                stopped = Some((line, "more than one statement before the delimiter".into(), seen()));
                break;
            }
            Ok((Some(p), false)) => p.stmt,
            Ok((None, _)) => continue,
            Err(e) => {
                let why = crate::refusal::unread(&text, &e.to_string()).unwrap_or_else(|| e.to_string());
                // Not known to be a whole statement: what follows is not either.
                let words = crate::cut::words(&text);
                if piece.last || crate::cut::unknown(&words) || crate::cut::piece(&words).is_some() {
                    stopped = Some((line, why, seen()));
                    break;
                }
                stats.statements += 1;
                stats.unreadable += 1;
                not_sent(&mut tally, &shape_of(&text), &why);
                other_errors.push(format!("line {}: unreadable statement: {} — {}", line, why, excerpt(&text)));
                continue;
            }
        };
        stats.statements += 1;
        // Statements the engine runs but a restore must not: the content
        // check is built from the dump's INSERT rows, so an UPDATE or DELETE
        // applied here would make the proof wrong. USE and transaction
        // markers carry no data (the target database is on the command line).
        let parsed = match parsed {
            Stmt::Use(name) => {
                databases.insert(name);
                Stmt::Other("USE".into())
            }
            Stmt::Begin => Stmt::Other("BEGIN".into()),
            Stmt::Commit => Stmt::Other("COMMIT".into()),
            Stmt::Rollback => Stmt::Other("ROLLBACK".into()),
            Stmt::Savepoint(_) | Stmt::RollbackTo(_) | Stmt::ReleaseSavepoint(_) => Stmt::Other("SAVEPOINT".into()),
            Stmt::Update(_) => Stmt::Other("UPDATE".into()),
            Stmt::Delete(_) => Stmt::Other("DELETE".into()),
            Stmt::Select(_) => Stmt::Other("SELECT".into()),
            Stmt::Show(_) => Stmt::Other("SHOW".into()),
            Stmt::AlterTable(_) | Stmt::AlterDatabase { .. } => Stmt::Other("ALTER".into()),
            // CREATE and DROP DATABASE name the source database: passed over
            // as before (restore loads into --db). TRUNCATE and RENAME would
            // change what the content check is built from.
            Stmt::CreateDatabase { .. } => Stmt::Other("CREATE".into()),
            Stmt::DropDatabase { .. } => Stmt::Other("DROP".into()),
            Stmt::Truncate(_) => Stmt::Other("TRUNCATE".into()),
            Stmt::RenameTable(_) => Stmt::Other("RENAME".into()),
            // (A dump has rows and plain definitions; these read tables, or
            // make one of this connection.)
            Stmt::Insert(i) if i.select.is_some() => Stmt::Other("INSERT ... SELECT".into()),
            Stmt::CreateTable(c) if c.select.is_some() || c.like.is_some() || c.temporary => Stmt::Other("CREATE TABLE ... SELECT, LIKE or TEMPORARY".into()),
            Stmt::DropTable { temporary: true, .. } => Stmt::Other("DROP TEMPORARY TABLE".into()),
            Stmt::CreateTrigger(_) | Stmt::CreateProcedure(_) => Stmt::Other("CREATE".into()), // (kept above)
            Stmt::DropProcedure { name, function, .. } => {
                procedures.drop(function, &name, line);
                Stmt::Other("DROP".into())
            }
            // (Named as not made: docs/22-events.md section 4.)
            Stmt::Event(_) => Stmt::Other("CREATE".into()),
            Stmt::DropEvent { .. } => Stmt::Other("DROP".into()),
            Stmt::DropTrigger { name, .. } => {
                triggers.drop(&name, line);
                Stmt::Other("DROP".into())
            }
            other => other,
        };
        if let Some(why) = reading.refused().filter(|_| !matches!(parsed, Stmt::Other(_))) {
            stopped = Some((line, why, seen()));
            break;
        }
        // Restore loads into --db: a statement naming a database itself
        // would put rows somewhere the checks do not look.
        let named = match &parsed {
            Stmt::CreateTable(ct) => vec![ct.name.as_str()],
            Stmt::Insert(i) => vec![i.table.as_str()],
            Stmt::DropTable { names, .. } | Stmt::DropView { names, .. } => names.iter().map(|n| n.as_str()).collect(),
            Stmt::CreateView(v) => vec![v.name.as_str()],
            _ => Vec::new(),
        };
        if let Some(q) = named.iter().find(|n| names_other_database(n)) {
            stats.unsupported.push(format!("statement names a database itself ({}): restore loads into --db only", q));
            other_errors.push(format!("statement names table {} with its database; restore loads into --db, not applied", q));
            continue;
        }
        let (table, rows) = match &parsed {
            Stmt::Other(w) => {
                // Only statements known to carry no data may be passed over;
                // anything else (UPDATE, DELETE, a real ALTER, ...) would change
                // what MySQL holds, so skipping it breaks parity.
                let shape = shape_of(&text);
                // (There is none of them to drop.)
                let gone = matches!(shape.verb.as_str(), "DROP TRIGGER" | "DROP PROCEDURE" | "DROP FUNCTION" | "DROP EVENT");
                if gone || harmless(w, bare(&text)) {
                    *skipped.entry(w.clone()).or_default() += 1;
                } else {
                    stats.unsupported.push(format!("{} is not supported by restore: {}", w, excerpt(&text)));
                    other_errors.push(format!("line {}: statement not supported by restore, not applied: {}", line, excerpt(&text)));
                }
                continue;
            }
            Stmt::CreateProcedure(_) | Stmt::DropProcedure { .. } | Stmt::Event(_) | Stmt::DropEvent { .. } | Stmt::EventDue(_) | Stmt::Select(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Show(_) | Stmt::Begin | Stmt::Commit | Stmt::Rollback | Stmt::Savepoint(_) | Stmt::RollbackTo(_) | Stmt::ReleaseSavepoint(_) | Stmt::Use(_) | Stmt::AlterTable(_) | Stmt::Truncate(_) | Stmt::RenameTable(_) | Stmt::CreateDatabase { .. } | Stmt::AlterDatabase { .. } | Stmt::DropDatabase { .. } | Stmt::Sweep | Stmt::AlterStep | Stmt::Rules(_) | Stmt::Load(_) | Stmt::CreateTrigger(_) | Stmt::DropTrigger { .. } | Stmt::EndTemporary { .. } => unreachable!("mapped to Other above"),
            // (No rows of its own: created, or told as an error.)
            Stmt::CreateView(v) => {
                // (mysqldump makes a stand-in first: the last one counts.)
                stats.views.insert(v.name.clone(), v.clone());
                (None, 0)
            }
            Stmt::DropView { names, .. } => {
                names.iter().for_each(|n| drops.entry(restore_name(n).to_string()).or_insert((line, Vec::new())).1.push("VIEW"));
                continue;
            }
            Stmt::CreateTable(ct) => (Some(restore_name(&ct.name).to_string()), 0),
            Stmt::Insert(i) => (Some(restore_name(&i.table).to_string()), i.rows.len() as u64),
            Stmt::DropTable { names, .. } => {
                // mysqldump drops each table before creating it; a drop after
                // the CREATE would leave a final state the report cannot check.
                if let Some(n) = names.iter().find(|n| tally.contains_key(restore_name(n))) {
                    stats.unsupported.push(format!("DROP TABLE {} after its CREATE: the final state cannot be checked", n));
                    other_errors.push(format!("the dump drops table {} after creating it: not supported, not applied", n));
                    continue;
                }
                names.iter().for_each(|n| drops.entry(restore_name(n).to_string()).or_insert((line, Vec::new())).1.push("TABLE"));
                continue;
            }
        };
        if let Some(t) = &table {
            let e = tally.entry(t.clone()).or_default();
            e.rows_in_dump += rows;
            e.into_existing = into_existing;
            match &parsed {
                Stmt::CreateTable(ct) => e.content.create(ct, &format!("{}.{}", db, t)),
                Stmt::Insert(i) => {
                    if !reading.zone_said && e.content.stamps {
                        zoneless.insert(t.clone());
                    }
                    e.content.insert(i, &mut buf)
                }
                _ => {}
            }
        }
        if let (Stmt::Insert(_), Some(t)) = (&parsed, &table) {
            let foreign = !verify_only && !into_existing;
            if let Some(why) = tally.get(t).and_then(|e| e.blocked.clone().or((foreign && !e.created).then(|| "this dump does not make the table: its rows were not sent (--into-existing sends them)".into()))) {
                let e = tally.get_mut(t).unwrap();
                e.errors += 1;
                e.first_error.get_or_insert(why);
                continue;
            }
        }
        if let (Stmt::Insert(_), Some(t)) = (&parsed, &table) {
            if open.begun || !reading.autocommit() {
                open.rows(line, stmts.line(), t);
            }
            triggers.rows(t);
        }
        let made = match &parsed {
            Stmt::CreateTable(c) => {
                keys.extend(looks(c));
                Some(restore_name(&c.name))
            }
            Stmt::CreateView(v) => Some(v.name.as_str()),
            _ => None,
        };
        // The file's DROP goes with its CREATE, as one change: the old table
        // stays if the new one is refused.
        let old = made.and_then(|n| drops.remove(n)).map(|(_, kinds)| kinds);
        sent += 1;
        let item = Pending { text, parsed, table, drops: old.is_some() };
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
            let opts = conn.opts.clone();
            if let Some(kinds) = old {
                conn.opts += &format!(" anew:{}", kinds.iter().map(|k| if *k == "VIEW" { 'v' } else { 't' }).collect::<String>());
            }
            let r = conn.run(db, &item.text);
            settle(&mut conn, db, &mut tally, &mut other_errors, sent, item, r);
            conn.opts = opts;
        }
        if last.elapsed().as_secs() >= 2 {
            last = Instant::now();
            let done = stmts.bytes_read as f64;
            let rows: u64 = tally.values().map(|t| t.rows_loaded).sum();
            if let Some(j) = &journal {
                j.update(if total > 0 { done * 100.0 / total as f64 } else { 0.0 }, sent, rows);
            }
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
    if let Some(j) = &journal {
        // Loaded; the parity checks follow (the console shows "checking").
        j.update(100.0, sent, rows);
    }
    let (triggers_wrong, to_know, right) = triggers.finish(&mut conn, db, verify_only, |t| tally.get(t).is_some_and(|t| t.blocked.is_some()));
    stats.remarks.extend(to_know);
    stats.triggers = right;
    let (procedures_wrong, to_know, right) = procedures.finish(&mut conn, db, verify_only);
    stats.remarks.extend(to_know);
    [stats.procedures, stats.functions] = right;
    stats.sent = sent;
    stats.load_s = secs;
    let views_wrong: Vec<String> = stats.views.values().filter_map(|v| view_differs(&mut conn, db, v)).collect();
    if !verify_only {
        // (One whose CREATE could not be read is told of already.)
        for (name, (line, kinds)) in drops.iter().filter(|(n, _)| tally.get(*n).is_none_or(|t| t.blocked.is_none())) {
            let said = format!("line {}: DROP {} {} not run: the dump does not make it again", line, kinds[0], name);
            stats.unsupported.push(said.clone());
            other_errors.push(said);
        }
    }
    // Rows that a check of the keys would have refused: MySQL loads them too
    // while the file has the checks off, and says nothing.
    for l in keys.iter().filter(|l| tally.get(&l.table).is_some_and(|t| t.created)) {
        let ans = conn.run(db, &l.count);
        let n = first_cell(&ans);
        let said = match n.as_deref() {
            Some("0") => continue,
            Some(n) => format!("{} of its rows in {} ({})", n, l.table, l.what),
            None => format!("{} ({}) could not be looked at: {}", l.table, l.what, detail(&ans)),
        };
        if l.foreign && !reading.fk_were_off {
            stats.unsupported.push(said.clone());
            other_errors.push(said);
        } else {
            stats.remarks.push(said);
        }
    }
    if !zoneless.is_empty() {
        stats.remarks.push(format!("the file does not say its time zone (mysqldump --skip-tz-utc): the TIMESTAMP values of {} were taken as UTC. If its server had another zone they are off by as much", zoneless.into_iter().collect::<Vec<_>>().join(", ")));
    }
    if databases.len() > 1 {
        let said = format!("the dump holds {} databases ({}), and all of it went to {}: dump them one by one", databases.len(), databases.into_iter().collect::<Vec<_>>().join(", "), db);
        stats.unsupported.push(said.clone());
        other_errors.insert(0, said);
    }
    // First, and each by its name: they are what an application misses.
    for (kind, names) in left_out.iter().rev() {
        let said = format!("{} {}{} of the dump not loaded{}: {}", names.len(), kind, if names.len() == 1 { "" } else { "s" }, if *kind == "event" { ", as they would change the rows that are compared (make them afterwards: docs/22-events.md)" } else { "" }, names.join(", "));
        stats.unsupported.push(said.clone());
        other_errors.insert(0, said);
    }
    let ended = if stopped.is_some() { "the restore stopped before the file committed these rows" } else { "the file does not commit these rows" };
    open.lose(ended);
    for l in open.lost {
        let said = if verify_only { l } else { format!("{}. They are in nadb now, and not taken out", l) };
        stats.unsupported.push(said.clone());
        other_errors.insert(0, said);
    }
    if stopped.is_none() && stmts.cut_off() {
        stats.remarks.push("the file has no line \"-- Dump completed\", with which mysqldump ends: it may be cut off, look whether all tables are here".into());
    }
    if let Some((line, why, text)) = stopped {
        let end = stmts.to_the_end().unwrap_or(line).max(line);
        let said = format!("STOPPED at line {}: {}. Lines {} to {} of the file were not read, nothing in them was run. There: {}", line, why, line, end, text);
        stats.unsupported.push(said.clone());
        other_errors.insert(0, said);
        stats.stopped = Some(format!("lines {} to {} not read", line, end));
    }
    stats.settle_failed = (other_errors.len() as u64).saturating_sub(stats.unreadable + stats.unsupported.len() as u64);
    other_errors.extend(views_wrong);
    // (First, as the routines: they are what an application misses.)
    other_errors.splice(0..0, triggers_wrong);
    other_errors.splice(0..0, procedures_wrong);
    let (at_parity, json) = report(&members, db, &tally, &skipped, &other_errors, verify_only, &stats);
    if let Some(j) = journal {
        j.finish(if at_parity { "done" } else { "failed" }, &json);
    }
    if !at_parity {
        std::process::exit(1);
    }
}

/// The transaction the file is in, as MySQL would have it: what is not
/// committed when the connection ends is not kept. (Here each statement is
/// kept as it comes; this only tells.)
#[derive(Default)]
struct Open {
    /// BEGIN; with autocommit=0 a statement begins one by itself.
    begun: bool,
    locked: bool,
    /// Rows since the last commit: from and to which line, their tables.
    rows: Option<(u64, u64, std::collections::BTreeSet<String>)>,
    lost: Vec<String>,
}

impl Open {
    fn commit(&mut self) {
        (self.begun, self.rows) = (false, None);
    }

    fn rows(&mut self, from: u64, to: u64, table: &str) {
        let r = self.rows.get_or_insert((from, to, Default::default()));
        r.1 = to;
        if !r.2.contains(table) {
            r.2.insert(table.into());
        }
    }

    fn lose(&mut self, why: &str) {
        if let Some((from, to, tables)) = self.rows.take() {
            self.lost.push(format!("lines {} to {}: {} (tables: {}); MySQL would not keep them", from, to, why, tables.into_iter().collect::<Vec<_>>().join(", ")));
        }
        self.begun = false;
    }

    /// A statement other than rows and SET. Was it a ROLLBACK?
    fn saw(&mut self, w: &[crate::cut::Piece], line: u64) -> Result<bool, String> {
        use crate::cut::word;
        let has = |x: &str| (0..w.len()).any(|i| word(w, i) == x);
        let chain = has("CHAIN") && !has("NO");
        match word(w, 0) {
            "ROLLBACK" if has("TO") => {
                if self.rows.is_some() {
                    return Err("ROLLBACK TO takes back a part of the rows before it, and nadb restore cannot follow that".into());
                }
                return Ok(true);
            }
            "ROLLBACK" => {
                self.lose(&format!("the file takes these rows back in line {}", line));
                self.begun = chain;
                return Ok(true);
            }
            "BEGIN" => {
                self.commit();
                (self.begun, self.locked) = (true, false);
            }
            "START" if word(w, 1) == "TRANSACTION" => {
                self.commit();
                (self.begun, self.locked) = (true, false);
            }
            "COMMIT" => {
                self.commit();
                self.begun = chain;
            }
            "LOCK" if matches!(word(w, 1), "TABLES" | "TABLE") => {
                self.commit();
                self.locked = true;
            }
            "UNLOCK" => {
                if std::mem::take(&mut self.locked) {
                    self.commit();
                }
            }
            // (They commit by themselves, before they do anything: also one
            // that fails. TEMPORARY tables do not.)
            "CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE" | "ANALYZE" | "FLUSH" | "GRANT" | "REVOKE" if word(w, 1) != "TEMPORARY" => self.commit(),
            _ => {}
        }
        Ok(false)
    }
}

/// A CREATE TABLE or INSERT that could not be read: told of at its table
/// too, so that no table is missing from the list or passes without them.
fn not_sent(tally: &mut BTreeMap<String, TableTally>, s: &crate::check::Shape, why: &str) {
    if s.name.is_empty() || !matches!(s.verb.as_str(), "CREATE TABLE" | "INSERT" | "REPLACE") {
        return;
    }
    let t = tally.entry(s.name.clone()).or_default();
    t.errors += 1;
    t.first_error.get_or_insert(why.into());
    if s.verb == "CREATE TABLE" {
        t.blocked = Some(why.into());
        t.content.broken = Some("its CREATE TABLE is not one nadb takes".into());
    }
}

fn shape_of(text: &str) -> crate::check::Shape {
    use nadb_sql::lexer::Tok;
    // (As far as it can be read: a label in its body is nothing to the lexer.)
    let toks = crate::check::words(text.as_bytes());
    let mut s = crate::check::shape(&toks);
    // (Its name as it is written: shape() has it in lower case.)
    let written = toks.iter().find_map(|t| match &t.tok {
        Tok::Word(w) | Tok::Quoted(w) if w.to_lowercase() == s.name => Some(w.clone()),
        _ => None,
    });
    s.name = written.unwrap_or(s.name);
    s
}

/// Is it one of the things nadb does not have at all? Which, and its name.
fn left(s: &crate::check::Shape) -> Option<(&'static str, String)> {
    let kind = match s.verb.as_str() {
        "CREATE TRIGGER" => "trigger",
        "CREATE PROCEDURE" => "procedure",
        "CREATE FUNCTION" => "function",
        "CREATE EVENT" => "event",
        _ => return None,
    };
    Some((kind, if s.on.is_empty() { s.name.clone() } else { format!("{} ({})", s.name, s.on) }))
}

/// A statement without the comments before it.
fn bare(text: &str) -> &str {
    let mut t = text.trim();
    loop {
        t = match t {
            _ if t.starts_with("--") || t.starts_with('#') => t.split_once('\n').map_or("", |x| x.1),
            _ if t.starts_with("/*") && !t.starts_with("/*!") => t.split_once("*/").map_or("", |x| x.1),
            _ => break,
        }
        .trim_start();
    }
    t
}

/// The only statement of `text`.
fn one(text: &str) -> Result<Stmt, String> {
    let mut p = nadb_sql::Parser::new(text).map_err(|e| e.to_string())?;
    let first = p.next_stmt().map_err(|e| e.to_string())?.ok_or("nothing in it")?;
    match p.next_stmt() {
        Ok(None) => Ok(first.stmt),
        _ => Err("more than one statement before the delimiter".into()),
    }
}

/// The start of a statement, to tell which it is.
fn excerpt(text: &str) -> String {
    bare(text).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

pub fn detail(r: &str) -> String {
    field(r, "detail").or(field(r, "error")).unwrap_or(r).to_string()
}

fn num(json: &str, key: &str) -> u64 {
    field(json, key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// How many errors of no table the report prints.
const TOLD: usize = 100;

/// INSERTs in flight at once during a restore.
const WINDOW: usize = 8;

/// A statement sent and not yet settled.
struct Pending {
    text: String,
    parsed: Stmt,
    table: Option<String>,
    /// A CREATE that takes the place of what the file drops.
    drops: bool,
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
    let Pending { text: _, parsed, table, drops } = &item;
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
            // CREATE ... IF NOT EXISTS on a table that exists changes nothing:
            // the keys that make a retry safe are the existing table's, not the
            // dump's. Trust the dump's only if the definitions are the same.
            if ok && field(&r, "note").is_some_and(|n| n.contains("already exists")) {
                if !e.into_existing {
                    e.blocked = Some("the table was there before and the dump does not drop it: its rows were not sent (--into-existing sends them)".into());
                }
                let same = e.content.shape.is_some() && existing_shape(conn, &format!("{}.{}", db, t)) == e.content.shape;
                if !same {
                    e.keys.clear();
                    e.blocked = Some("the table already exists with a different definition; its rows were not sent".into());
                }
            }
            if !ok {
                e.keys.clear();
                e.blocked = Some(format!("CREATE failed ({}); its rows were not sent", detail(&r)));
            }
            if !ok {
                e.errors += 1;
                e.first_error.get_or_insert(refused(&r, *drops));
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
                if e.first_error.is_none() {
                    let mut why = detail(&r);
                    if let (Stmt::Insert(ins), true) = (&parsed, why.contains("Duplicate entry")) {
                        why += &crate::equal_rows::told(conn, &format!("{}.{}", db, t), ins, &e.content.all, &e.content.kinds, &e.keys).unwrap_or_default();
                    }
                    e.first_error = Some(why);
                }
            }
        }
        (None, _) if !ok => other_errors.push(refused(&r, *drops)),
        _ => {}
    }
}

/// Why a CREATE was not done, and what became of what had its name.
fn refused(r: &str, drops: bool) -> String {
    let why = detail(r);
    match field(r, "error") {
        _ if !drops => why,
        Some("indeterminate" | "connection_lost" | "timeout") => format!("CREATE without an answer: if the new one is there, what had its name before is gone ({})", why),
        _ => format!("CREATE refused, what had this name before is left as it was: {}", why),
    }
}

/// TABLES from the Peacekeeper, retried through elections and dropped
/// connections within `wait`.
fn tables_answer(members: &[Member], wait: std::time::Duration) -> Option<String> {
    let until = std::time::Instant::now() + wait;
    loop {
        if let Some(r) = simple_request(members, "TABLES").filter(|r| field(r, "ok") == Some("true")) {
            return Some(r);
        }
        if std::time::Instant::now() >= until {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

/// The definition fingerprint nadb holds for a table (TABLES `shape`).
/// Is the view missing, or not what the dump defines?
fn view_differs(conn: &mut SqlConn, db: &str, want: &nadb_sql::ast::CreateView) -> Option<String> {
    let ans = conn.run(db, &format!("SHOW CREATE VIEW `{}`", want.name.replace('`', "``")));
    let sql = crate::mysql::parse_json(&ans).and_then(|j| match j.get("rows") {
        Some(crate::mysql::J::Arr(rows)) => match rows.first() {
            Some(crate::mysql::J::Arr(r)) => r.get(1).and_then(|v| v.str()).map(String::from),
            _ => None,
        },
        _ => None,
    });
    let Some(sql) = sql else { return Some(format!("view {} is not there: {}", want.name, detail(&ans))) };
    let same = nadb_sql::parse_script(&sql).ok().and_then(|s| s.into_iter().next()).is_some_and(|p| match p.stmt {
        Stmt::CreateView(have) => have.select == want.select && have.columns == want.columns && have.invoker.unwrap_or(false) == want.invoker.unwrap_or(false) && (want.names().is_none() || have.names() == want.names()),
        _ => false,
    });
    (!same).then(|| format!("view {} is not the one the dump defines", want.name))
}

/// A key or CHECK to look at when all is loaded.
struct Look {
    table: String,
    what: String,
    count: String,
    foreign: bool,
}

fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn quoted_table(name: &str) -> String {
    name.strip_prefix('\u{2}').map_or_else(|| nadb_sql::ddl::quoted(name), quoted)
}

pub fn restore_name(name: &str) -> &str {
    name.strip_prefix('\u{2}').unwrap_or(name)
}

pub fn names_other_database(name: &str) -> bool {
    name.contains('.') && !name.starts_with('\u{2}')
}

/// Its foreign keys, and the CHECKs that are not enforced (another is, on
/// every row).
fn looks(ct: &nadb_sql::ast::CreateTable) -> Vec<Look> {
    let t = quoted_table(&ct.name);
    let and = |v: Vec<String>| v.join(" AND ");
    let keys = ct.foreign_keys.iter().map(|k| {
        let own = and(k.columns.iter().map(|c| format!("c.{} IS NOT NULL", quoted(c))).collect());
        let same = and(k.columns.iter().zip(&k.ref_columns).map(|(c, p)| format!("p.{} = c.{}", quoted(p), quoted(c))).collect());
        Look {
            table: restore_name(&ct.name).to_string(),
            what: format!("foreign key {}({}): no such row in {}", k.name.as_ref().map(|n| format!("{} ", n)).unwrap_or_default(), k.columns.join(", "), k.ref_table),
            count: format!("SELECT COUNT(*) FROM {} c WHERE {} AND NOT EXISTS (SELECT 1 FROM {} p WHERE {})", t, own, quoted_table(&k.ref_table), same),
            foreign: true,
        }
    });
    let checks = ct.checks.iter().filter(|c| !c.enforced).map(|c| Look { table: restore_name(&ct.name).to_string(), what: format!("CHECK {}, not enforced: {}", c.name.clone().unwrap_or_default(), c.src), count: format!("SELECT COUNT(*) FROM {} WHERE NOT ({})", t, c.src), foreign: false });
    keys.chain(checks).collect()
}

fn first_cell(ans: &str) -> Option<String> {
    use crate::mysql::J;
    match crate::mysql::parse_json(ans)?.get("rows")? {
        J::Arr(rows) => match rows.first()? {
            J::Arr(r) => match r.first()? {
                J::Num(n) => Some(n.to_string()),
                v => v.str().map(String::from),
            },
            _ => None,
        },
        _ => None,
    }
}

fn existing_shape(conn: &mut SqlConn, full: &str) -> Option<String> {
    let tables = tables_answer(conn.members(), std::time::Duration::from_secs(30))?;
    tables.split("{\"name\":").skip(1).map(|o| format!("{{\"name\":{}", o)).find(|o| field(o, "name") == Some(full)).and_then(|o| field(&o, "shape").map(String::from))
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

/// May a statement nadb does not run be answered with ok? Only where nothing
/// is left undone. A dump's source database is passed over, since restore
/// creates its own target. A client CREATE DATABASE parses as DDL.
pub fn passed_over(word: &str, text: &str) -> bool {
    matches!(word, "SET" | "LOCK" | "UNLOCK" | "FLUSH") || (matches!(word, "ALTER" | "CREATE") && harmless(word, text))
}

/// Dump statements that change no data: session settings, table locks, the
/// key toggles mysqldump wraps around each table's rows, and the database
/// selection (the target database is named on the command line).
pub(crate) fn harmless(word: &str, text: &str) -> bool {
    let words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ';')
        .filter(|w| !w.is_empty() && !w.starts_with("/*") && *w != "*/")
        .take(6)
        .map(|w| w.to_ascii_uppercase())
        .collect();
    match word {
        "SET" | "LOCK" | "UNLOCK" | "USE" | "BEGIN" | "COMMIT" => true,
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
    // A node runs at most four counts and checksums at once and answers
    // "busy" beyond that (a console counting tables during the load is
    // enough). That answer, and a dropped connection, are waited out within
    // `wait`: taking them as final failed the content check of the two
    // largest tables of an 8 M-row restore whose rows were all there.
    let until = std::time::Instant::now() + wait;
    let mut behind = 0;
    while std::time::Instant::now() < until {
        let left = until.saturating_duration_since(std::time::Instant::now());
        match crate::slow_request(members, line, left) {
            Some(r) if field(&r, "ok") == Some("true") => {
                if field(&r, "at").and_then(|a| a.parse::<u64>().ok()).is_some_and(|a| a >= min_at) {
                    return Some(r);
                }
                behind += 1;
                if behind >= 100 {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // Transient for a read: a busy node, a Peacekeeper change between
            // finding it and asking (review of 5b4bd77), a version gone
            // meanwhile; and an empty or unreadable answer.
            Some(r) if matches!(field(&r, "error"), Some("busy" | "not_leader" | "retry" | "timeout" | "too_old")) || field(&r, "ok").is_none() => {
                std::thread::sleep(std::time::Duration::from_millis(500))
            }
            Some(_) => return None,
            None => std::thread::sleep(std::time::Duration::from_millis(500)),
        }
    }
    None
}

/// Prints the parity report; returns whether the restore is at parity and
/// the same report as JSON (for the import record).
fn report(members: &[Member], db: &str, tally: &BTreeMap<String, TableTally>, skipped: &BTreeMap<String, u64>, other: &[String], verify_only: bool, stats: &RunStats) -> (bool, String) {
    // Let what this restore sent settle before checking (a verify writes
    // nothing, not even the barrier). Unsure statements are failed anyway.
    let settled = if verify_only { Some(0) } else { barrier(members) };
    if settled.is_none() {
        eprintln!("restore: could not confirm a commit barrier; the checks may not see the last statements");
    }
    let min_at = settled.unwrap_or(0);
    // The definitions, asked until a Peacekeeper answers: the checks can
    // land in an election, and an empty answer counted every table as
    // "definition differs" although rows and content matched.
    let tables = tables_answer(members, std::time::Duration::from_secs(120)).unwrap_or_default();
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
    let mut per_table: Vec<String> = Vec::new();
    let (mut created, mut shape_matched, mut content_matched, mut rows_nadb) = (0u64, 0u64, 0u64, 0u64);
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
            (None, _) if check.is_none() && c.broken.is_none() && !cols.is_empty() => "could not checksum the content (no answer within the wait)".to_string(),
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
                        let r = read_after(members, &format!("CHECKSUM {} {}", full, col), wait, min_at);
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
            note.chars().take(if !t.created && !verify_only || note.contains(" are equal under ") { 600 } else { 110 }).collect::<String>()
        );
        created += t.created as u64;
        shape_matched += shape_ok as u64;
        content_matched += content_ok as u64;
        rows_nadb += nrows.unwrap_or(0);
        per_table.push(format!(
            "{{\"name\":\"{}\",\"created\":{},\"rows_in_dump\":{},\"rows_in_nadb\":{},\"rows_confirmed\":{},\"content\":\"{}\",\"definition_match\":{},\"matched\":{},\"failed_statements\":{},\"unsure_statements\":{},\"note\":\"{}\"}}",
            esc(name),
            t.created,
            t.rows_in_dump,
            nrows.map(|n| n.to_string()).unwrap_or("null".into()),
            t.rows_loaded,
            if content_ok {
                "same"
            } else if c.broken.is_some() {
                "not comparable"
            } else {
                "differs"
            },
            shape_ok,
            matched,
            t.errors,
            t.unsure,
            esc(&note.chars().take(600).collect::<String>())
        ));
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
    println!("(Identical: nadb holds the rows of this file as nadb read it. The MySQL server it came from was not asked.)");
    for r in &stats.remarks {
        println!("remark: {}", r);
    }
    println!("Feature parity (MySQL → nadb):");
    println!("  {:>5} secondary indexes  → ordered index ranges in the engine", totals[0]);
    println!("  {:>5} unique keys        → enforced on every write (case-insensitive where MySQL was)", totals[1]);
    println!("  {:>5} foreign keys       → enforced on every write", totals[2]);
    if !stats.views.is_empty() {
        println!("  {:>5} views              → read-only, with the columns they were created with", stats.views.len());
    }
    if stats.procedures > 0 {
        println!("  {:>5} procedures         → as in the dump", stats.procedures);
    }
    if stats.functions > 0 {
        println!("  {:>5} stored functions   → as in the dump", stats.functions);
    }
    if stats.triggers > 0 {
        println!("  {:>5} triggers           → as in the dump, and run on every write from now on", stats.triggers);
    }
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
    for e in other.iter().take(TOLD) {
        println!("other error: {}", e);
    }
    if other.len() > TOLD {
        println!("... and {} more like these", other.len() - TOLD);
    }
    // Automated migrations rely on the exit code: anything short of full
    // parity is a failure (the caller exits 1).
    let verdict = if let Some(s) = &stats.stopped {
        Some(format!("{}; {} tables differ, {} errors", s, bad_tables, other.len()))
    } else if ok_tables + bad_tables == 0 {
        // An empty or truncated dump must never pass as a restore.
        Some("the dump defines no tables".to_string())
    } else if bad_tables > 0 || !other.is_empty() {
        Some(format!("{} tables differ, {} other errors", bad_tables, other.len()))
    } else {
        None
    };
    if let Some(v) = &verdict {
        eprintln!("restore: NOT at parity ({})", v);
    }
    let failed: u64 = tally.values().map(|t| t.errors).sum::<u64>() + stats.settle_failed;
    let unsure: u64 = tally.values().map(|t| t.unsure).sum();
    let skipped_n: u64 = skipped.values().sum();
    let rows_dump: u64 = tally.values().map(|t| t.rows_in_dump).sum();
    let rows_confirmed: u64 = tally.values().map(|t| t.rows_loaded).sum();
    let jstr = |v: &[String]| v.iter().map(|e| format!("\"{}\"", esc(e))).collect::<Vec<_>>().join(",");
    let total_s = stats.t0.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
    let json = format!(
        concat!(
            "{{\"mode\":\"{}\",\"database\":\"{}\",\"at_parity\":{},\"verdict\":{},",
            "\"tables\":{{\"total\":{},\"created\":{},\"matched\":{},\"definition_matched\":{},\"content_matched\":{}}},",
            "\"statements\":{{\"total\":{},\"sent\":{},\"applied\":{},\"skipped\":{},\"skipped_by_kind\":{{{}}},\"unsupported\":{},\"unsupported_reasons\":[{}],\"unreadable\":{},\"failed\":{},\"unsure\":{}}},",
            "\"rows\":{{\"in_dump\":{},\"confirmed\":{},\"in_nadb\":{}}},",
            "\"features\":{{\"secondary_indexes\":{},\"unique_keys\":{},\"foreign_keys\":{},\"generated_columns\":{},\"auto_increment\":{},\"auto_timestamps\":{},\"folded_text\":{},\"choice\":{},\"json\":{}}},",
            "\"load_s\":{:.1},\"duration_s\":{:.1},\"rows_per_s\":{:.0},\"other_errors\":[{}],\"remarks\":[{}],\"per_table\":[{}]}}"
        ),
        if verify_only { "verify" } else { "restore" },
        esc(db),
        verdict.is_none(),
        verdict.as_ref().map(|v| format!("\"{}\"", esc(v))).unwrap_or("null".into()),
        ok_tables + bad_tables,
        created,
        ok_tables,
        shape_matched,
        content_matched,
        stats.statements,
        stats.sent,
        stats.sent.saturating_sub(failed + unsure),
        skipped_n,
        skipped.iter().map(|(k, v)| format!("\"{}\":{}", esc(k), v)).collect::<Vec<_>>().join(","),
        stats.unsupported.len(),
        jstr(&stats.unsupported.iter().take(20).cloned().collect::<Vec<_>>()),
        stats.unreadable,
        failed,
        unsure,
        rows_dump,
        rows_confirmed,
        rows_nadb,
        totals[0],
        totals[1],
        totals[2],
        totals[3],
        totals[8],
        totals[7],
        totals[4],
        totals[5],
        totals[6],
        stats.load_s,
        total_s,
        if stats.load_s > 0.0 { rows_confirmed as f64 / stats.load_s } else { 0.0 },
        jstr(&other.iter().take(10).map(|e| e.chars().take(300).collect()).collect::<Vec<_>>()),
        jstr(&stats.remarks.iter().take(100).cloned().collect::<Vec<_>>()),
        per_table.join(",")
    );
    (verdict.is_none(), json)
}

/// Statement counts the parity report does not keep per table.
#[derive(Default)]
struct RunStats {
    /// Views the dump defines.
    views: BTreeMap<String, nadb_sql::ast::CreateView>,
    triggers: usize,
    procedures: usize,
    functions: usize,
    t0: Option<Instant>,
    /// Every statement read from the dump (applied, skipped or not).
    statements: u64,
    /// Sent to the cluster (or, in a verify, checked as if sent).
    sent: u64,
    unreadable: u64,
    /// Why each statement that was not applied was refused.
    unsupported: Vec<String>,
    /// Statements with no table that the cluster refused.
    settle_failed: u64,
    load_s: f64,
    /// The lines that were not read, if the restore stopped.
    stopped: Option<String>,
    /// Told, and no failure.
    remarks: Vec<String>,
}

/// The import record in replicated tables, for the console:
///
/// - `nadb_system.imports`: one row with state `running` when the restore
///   starts, and a second row when it ends, state `done` or `failed`, whose
///   `report` JSON names the first (`"import_id"`) and holds the parity report.
///   (There is no UPDATE yet, so a state change is a new row.)
///
/// Every row carries an id chosen here (`row_id`), so a write whose outcome
/// is unknown (the Peacekeeper died mid-statement) is simply sent again: if
/// the first attempt committed, the retry hits a duplicate key and the row
/// is there exactly once.
/// - `nadb_system.import_progress`: a row about every 5 s while it runs
///   (`import_id` = the first row's id), from a thread of its own, so the
///   rows keep coming while the parity checks run (pct 100).
///
/// A restore killed on the way keeps its `running` row; the console tells
/// it from a live one by the age of its last progress row. Writing the
/// record never fails the restore: on an error it says so once and stops.
struct Journal {
    conn: SqlConn,
    id: u64,
    started: String,
    file: String,
    target: String,
    shared: std::sync::Arc<std::sync::Mutex<Progress>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    beat: Option<std::thread::JoinHandle<()>>,
}

#[derive(Clone, Copy, Default)]
struct Progress {
    pct: f64,
    statements: u64,
    rows: u64,
}

const SYSTEM_DB: &str = "nadb_system";
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

const CREATE_IMPORTS: &str = "CREATE TABLE IF NOT EXISTS imports (id BIGINT NOT NULL AUTO_INCREMENT, started DATETIME, file VARCHAR(255), target VARCHAR(64), state VARCHAR(16), report JSON, PRIMARY KEY (id))";
const CREATE_PROGRESS: &str = "CREATE TABLE IF NOT EXISTS import_progress (id BIGINT NOT NULL AUTO_INCREMENT, import_id BIGINT, at DATETIME, pct DOUBLE, statements BIGINT, rows_confirmed BIGINT, rows_per_s DOUBLE, PRIMARY KEY (id))";

impl Journal {
    fn start(members: &[Member], file: &str, db: &str) -> Option<Journal> {
        let mut conn = SqlConn::new(members.to_vec());
        for ddl in [CREATE_IMPORTS, CREATE_PROGRESS] {
            if let Err(e) = journal_write(&mut conn, ddl) {
                eprintln!("restore: cannot keep an import record ({}); the restore goes on without it", e);
                return None;
            }
        }
        // The file name only: directories may name people or hosts.
        let name = std::path::Path::new(file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let started = utc_now();
        // Even: the outcome row takes id + 1.
        let id = row_id() & !1;
        let sql = format!(
            "INSERT INTO imports (id, started, file, target, state, report) VALUES ({}, '{}', '{}', '{}', 'running', NULL)",
            id,
            started,
            sql_str(&name),
            sql_str(db)
        );
        if let Err(e) = journal_write(&mut conn, &sql) {
            eprintln!("restore: cannot keep an import record ({}); the restore goes on without it", e);
            return None;
        }
        let shared = std::sync::Arc::new(std::sync::Mutex::new(Progress::default()));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let beat = {
            let (shared, stop) = (shared.clone(), stop.clone());
            let mut bconn = SqlConn::new(members.to_vec());
            std::thread::Builder::new()
                .name("import-progress".into())
                .spawn(move || {
                    let mut prev: Option<(Instant, u64)> = Some((Instant::now(), 0));
                    let mut next = Instant::now() + PROGRESS_EVERY;
                    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                        if Instant::now() < next {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            continue;
                        }
                        next = Instant::now() + PROGRESS_EVERY;
                        let p = *shared.lock().unwrap_or_else(|e| e.into_inner());
                        if !progress_row(&mut bconn, id, p, &mut prev) {
                            break;
                        }
                    }
                })
                .ok()
        };
        Some(Journal { conn, id, started, file: name, target: db.to_string(), shared, stop, beat })
    }

    fn update(&self, pct: f64, statements: u64, rows: u64) {
        *self.shared.lock().unwrap_or_else(|e| e.into_inner()) = Progress { pct, statements, rows };
    }

    fn finish(mut self, state: &str, report: &str) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(h) = self.beat.take() {
            let _ = h.join();
        }
        let report = format!("{{\"import_id\":{},{}", self.id, report.strip_prefix('{').unwrap_or(report));
        let r = journal_write(
            &mut self.conn,
            &format!(
                "INSERT INTO imports (id, started, file, target, state, report) VALUES ({}, '{}', '{}', '{}', '{}', '{}')",
                self.id + 1,
                self.started,
                sql_str(&self.file),
                sql_str(&self.target),
                state,
                sql_str(&report)
            ),
        );
        if let Err(e) = r {
            eprintln!("restore: could not record the import's outcome: {}", e);
        }
    }
}

/// A journal row id: milliseconds since 1970 × 1000 plus a random part, so
/// ids grow with time, rows of concurrent imports do not collide, and the
/// value stays below 2^53 (the console reads it as a plain number).
fn row_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(ms);
    ms * 1000 + h.finish() % 1000
}

/// Run one journal statement, sending it again while its outcome is unknown
/// or no Peacekeeper answers (for up to a minute). Each statement is safe to
/// repeat: CREATE ... IF NOT EXISTS, or an INSERT with an explicit id, where
/// a duplicate key on a retry means an earlier attempt committed.
fn journal_write(conn: &mut SqlConn, sql: &str) -> Result<(), String> {
    let mut last = String::new();
    let until = Instant::now() + std::time::Duration::from_secs(60);
    for attempt in 0.. {
        if attempt > 0 && Instant::now() >= until {
            break;
        }
        let r = conn.run(SYSTEM_DB, sql);
        if field(&r, "ok") == Some("true") {
            return Ok(());
        }
        last = detail(&r);
        if attempt > 0 && last.contains("duplicate") {
            return Ok(());
        }
        let again = matches!(
            field(&r, "error"),
            Some("connection_lost") | Some("indeterminate") | Some("timeout") | Some("retry") | Some("not_leader") | Some("no_peacekeeper")
        );
        if !again {
            return Err(last);
        }
        conn.reset();
        std::thread::sleep(std::time::Duration::from_millis(1000));
    }
    Err(last)
}

/// One progress row; the rate is over the interval since the last one.
/// False after a failure (the thread then stops writing).
fn progress_row(conn: &mut SqlConn, id: u64, p: Progress, prev: &mut Option<(Instant, u64)>) -> bool {
    let now = Instant::now();
    let rate = match prev {
        Some((t, rows)) => p.rows.saturating_sub(*rows) as f64 / now.duration_since(*t).as_secs_f64().max(0.001),
        None => 0.0,
    };
    *prev = Some((now, p.rows));
    let r = journal_write(
        conn,
        &format!(
            "INSERT INTO import_progress (id, import_id, at, pct, statements, rows_confirmed, rows_per_s) VALUES ({}, {}, '{}', {:.2}, {}, {}, {:.1})",
            row_id(),
            id,
            utc_now(),
            p.pct,
            p.statements,
            p.rows,
            rate
        ),
    );
    if let Err(e) = r {
        eprintln!("restore: stopped recording import progress: {}", e);
        return false;
    }
    true
}

/// A SQL string literal's body: backslashes and quotes escaped.
pub(crate) fn sql_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "''")
}

/// The current UTC time as 'YYYY-MM-DD HH:MM:SS'.
fn utc_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    utc_text(secs)
}

fn utc_text(secs: u64) -> String {
    let (days, rem) = (secs / 86400, secs % 86400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod dump_tests {
    use super::{bare, excerpt, harmless, left, shape_of};

    #[test]
    fn what_nadb_has_not_is_told_by_its_name() {
        let of = |s: &str| left(&shape_of(s)).map(|(k, n)| format!("{} {}", k, n));
        assert_eq!(of("/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `trg` BEFORE INSERT ON `t` FOR EACH ROW BEGIN SET NEW.v = 1; END */").unwrap(), "trigger trg (BEFORE INSERT on t)");
        assert_eq!(of("-- x\nCREATE DEFINER=`root`@`%` PROCEDURE `pc`(IN a INT)\nBEGIN SELECT a; END").unwrap(), "procedure pc");
        assert_eq!(of("/*!50106 CREATE*/ /*!50117 DEFINER=`root`@`%`*/ /*!50106 EVENT `ev` ON SCHEDULE EVERY 1 DAY DO DELETE FROM t */").unwrap(), "event ev");
        assert_eq!(of("CREATE TABLE t (a INT)"), None);
        assert_eq!(excerpt("--\n-- Of routines\n--\n/* x */ SELECT\n 1"), "SELECT 1");
        let database = "--\n-- Current Database: `a`\n--\n\nCREATE DATABASE /*!32312 IF NOT EXISTS*/ `a` /*!40100 DEFAULT CHARACTER SET utf8mb4 */";
        assert!(harmless("CREATE", bare(database)) && !harmless("CREATE", bare("-- a\nCREATE USER x")));
        assert_eq!(of("CREATE PROCEDURE Lab() BEGIN l: LOOP LEAVE l; END LOOP l; END").unwrap(), "procedure Lab");
    }
}

#[cfg(test)]
mod journal_tests {
    use super::{sql_str, utc_text};

    #[test]
    fn utc_dates() {
        assert_eq!(utc_text(0), "1970-01-01 00:00:00");
        assert_eq!(utc_text(951_782_400), "2000-02-29 00:00:00");
        assert_eq!(utc_text(1_798_761_599), "2026-12-31 23:59:59");
    }

    #[test]
    fn sql_strings_round_trip() {
        let s = r#"{"note":"it's a \"q\" \\ path"}"#;
        let sql = format!("INSERT INTO t VALUES ('{}')", sql_str(s));
        let toks = nadb_sql::lexer::tokenize(&sql).unwrap();
        assert!(toks.iter().any(|t| matches!(&t.tok, nadb_sql::lexer::Tok::Str(x) if x == s)), "{}", sql);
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

    #[test]
    fn quoted_table_keeps_a_literal_dot_for_restore_checks() {
        assert_eq!(quoted_table("users"), "`users`");
        assert_eq!(quoted_table("\u{2}archive.users"), "`archive.users`");
        assert_eq!(quoted_table("app.archive.users"), "`app`.`archive.users`");
        assert!(!super::names_other_database("\u{2}archive.users"));
        assert!(super::names_other_database("app.archive.users"));
        assert_eq!(super::restore_name("\u{2}archive.users"), "archive.users");
    }

    #[test]
    fn a_dumped_dotted_table_and_its_foreign_key_have_a_checkable_shape() {
        let Stmt::CreateTable(ct) = nadb_sql::parse_script("CREATE TABLE `a.b` (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES `a.b`(id))").unwrap().remove(0).stmt else { panic!() };
        assert_eq!(super::restore_name(&ct.name), "a.b");
        let mut content = super::Content::default();
        content.create(&ct, "restored.a.b");
        assert!(content.broken.is_none(), "{:?}", content.broken);
        assert!(content.shape.is_some());
        let looks = super::looks(&ct);
        assert_eq!(looks[0].table, "a.b");
        assert!(looks[0].count.contains("`a.b`"));
    }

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

#[cfg(test)]
mod read_after_tests {
    use super::*;

    /// A fake Peacekeeper that answers busy, not_leader, closes without a
    /// reply and sends an empty line before the sum: read_after must wait
    /// all of them out (it gave up on the first).
    #[test]
    fn busy_answers_are_waited_out() {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            // Each transient answer once, then the sum.
            let mut script = vec!["busy", "not_leader", "close", "", "busy"];
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut line = String::new();
                BufReader::new(s.try_clone().unwrap()).read_line(&mut line).unwrap();
                let r = if line.starts_with("STATUS") {
                    "{\"ok\":true,\"role\":\"peacekeeper\",\"term\":1}".to_string()
                } else if !script.is_empty() {
                    match script.remove(0) {
                        "close" => continue,
                        "" => String::new(),
                        e => format!("{{\"ok\":false,\"error\":\"{}\"}}", e),
                    }
                } else {
                    "{\"ok\":true,\"rows\":5,\"sum\":\"00000000000000ab\",\"at\":9}".to_string()
                };
                let _ = s.write_all(format!("{}\n", r).as_bytes());
            }
        });
        let m = vec![crate::cluster::Member { id: 0, kind: nadb_core::NodeKind::Data, host: "127.0.0.1".into(), peer_port: 1, client_port: port }];
        let r = read_after(&m, "CHECKSUM d.t a", std::time::Duration::from_secs(20), 9).expect("answer after the busy ones");
        assert_eq!(field(&r, "sum"), Some("00000000000000ab"));
    }
}

#[cfg(test)]
mod passed_over_tests {
    use super::passed_over;

    #[test]
    fn a_statement_not_run_is_not_ok() {
        for (w, t) in [("SET", "SET x = 1"), ("CREATE", "create database a"), ("ALTER", "ALTER TABLE t DISABLE KEYS"), ("UNLOCK", "UNLOCK TABLES")] {
            assert!(passed_over(w, t), "{}", t);
        }
        for (w, t) in [("TRUNCATE", "TRUNCATE TABLE a"), ("DROP", "DROP DATABASE a"), ("RENAME", "RENAME TABLE a TO b"), ("CREATE", "CREATE VIEW v AS SELECT 1"), ("ALTER", "ALTER TABLE t ALTER c SET DEFAULT 1"), ("WITH", "WITH a AS (SELECT 1) SELECT * FROM a")] {
            assert!(!passed_over(w, t), "{}", t);
        }
    }
}
