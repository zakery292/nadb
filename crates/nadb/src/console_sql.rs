//! One read-only, autocommit transaction on the Peacekeeper. There is no
//! persistent SQL session and no SQL text is sent through a command port.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, atomic::Ordering, mpsc::{RecvTimeoutError, SyncSender}};
use std::time::{Duration, Instant};

use nadb_sql::acl::{Access, Who};
use nadb_sql::ast::Stmt;
use nadb_sql::query::{self, ResultSet};
use nadb_sql::value::Value;
use nadb_store::cpu::Stop;
use crate::json::J;
use crate::server::{esc, esc_into, Ev};

const TIME: Duration = Duration::from_secs(10);
const TOGETHER: usize = 3;
pub const ROWS: usize = 1000;
pub const BYTES: usize = 4 << 20;
const LARGE: &str = "The result is larger than 4 MiB. Select fewer rows or smaller columns.";
const LATE: &str = "The query reached the 10 second limit.";

// The slot belongs to the worker until it actually stops, even if the
// request times out or the browser goes away. Two tabs or tokens of one
// account count as one login.
#[derive(Debug)]
pub struct Job {
    pub stop: Stop,
    pub received: Instant,
}

struct Running {
    who: Who,
    id: String,
    stop: Stop,
}

static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());

impl Job {
    fn start(who: &Who, id: &str, received: Instant) -> Result<Arc<Self>, &'static str> {
        let mut jobs = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        if jobs.iter().any(|j| j.who == *who) {
            return Err("This account already has a query running.");
        }
        if jobs.len() >= TOGETHER {
            return Err("Three console queries are running. Try again shortly.");
        }
        let job = Arc::new(Job { stop: Stop::default(), received });
        jobs.push(Running { who: who.clone(), id: id.to_owned(), stop: job.stop.clone() });
        Ok(job)
    }

    fn cancel(who: &Who, id: &str) -> bool {
        let jobs = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        let Some(job) = jobs.iter().find(|j| j.who == *who && j.id == id) else { return false };
        job.stop.store(true, Ordering::Relaxed);
        true
    }

    pub fn remaining(&self) -> Duration {
        TIME.saturating_sub(self.received.elapsed())
    }

    fn check(&self) -> Result<(), &'static str> {
        if self.remaining().is_zero() {
            Err(LATE)
        } else if self.stop.load(Ordering::Relaxed) {
            Err("Query stopped.")
        } else {
            Ok(())
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        RUNNING.lock().unwrap_or_else(|p| p.into_inner()).retain(|j| !Arc::ptr_eq(&self.stop, &j.stop));
    }
}

/// The text as the MySQL port reads it (its guards by version), and its
/// statement: what is judged here is what runs.
fn ready(sent: &str, db: &str) -> Result<(String, Stmt), String> {
    let text = nadb_sql::ansi::read(sent, None)?.into_owned();
    let stmt = parse(&text, db)?;
    Ok((text, stmt))
}

fn parse(text: &str, db: &str) -> Result<Stmt, String> {
    let mut p = nadb_sql::Parser::new(text).map_err(|e| e.to_string())?.in_db(db);
    let one = "Enter one statement at a time.";
    let mut stmt = p.next_stmt().map_err(|e| e.to_string())?.ok_or(one)?.stmt;
    if p.next_stmt().map_err(|e| e.to_string())?.is_some() {
        return Err(one.into());
    }
    query::console::check(&stmt)?;
    // Enforce the same transaction rule as the MySQL port, and admit
    // only statements that go to a read worker, never to the writer.
    if crate::settings::writes(&stmt) || !crate::server::is_read(&stmt) {
        return Err("This transaction is read only.".into());
    }
    if let Stmt::Select(q) = &mut stmt {
        // One extra row distinguishes exactly 1,000 from too many. A set
        // operation has limits on its members, so cap the whole in select_limited.
        if q.union.is_empty() {
            q.limit = Some(q.limit.unwrap_or(u64::MAX).min(ROWS as u64 + 1));
        }
    }
    Ok(stmt)
}

fn error(status: u16, detail: &str) -> (u16, String) {
    (status, format!(r#"{{"ok":false,"error":"query","detail":"{}"}}"#, esc(detail)))
}

pub fn request(stream: &crate::tls::Stream, ev: &SyncSender<Ev>, access: &Access, born: String, ip: IpAddr, received: Instant, body: &str, stop: bool) -> (u16, String) {
    let Some(j) = J::parse(body) else { return error(400, "Expected a JSON object.") };
    let id = j.text("id");
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return error(400, "Supply a query id.");
    }
    if stop {
        let found = Job::cancel(&access.who, id);
        return (200, format!(r#"{{"ok":true,"found":{found}}}"#));
    }
    let db = match j.text("db") {
        "" => "main",
        d if d.len() <= 256 && !d.contains(['.', '\0']) => d,
        _ => return error(400, "Enter a database name."),
    }.to_owned();
    let job = match Job::start(&access.who, id, received) {
        Ok(j) => j,
        Err(why) => return error(429, why),
    };
    let (reply, rx) = crate::answer::channel();
    let (send, worker, who, text) = (ev.clone(), job.clone(), access.who.clone(), j.text("sql").to_owned());
    // SQL parsing needs the SQL stack. The HTTP thread stays small and
    // enforces the deadline even while a read waits for a majority.
    let started = crate::limits::thread("console-query", crate::STACK, move || {
        let run = || -> Result<(), String> {
            worker.check()?;
            let (text, stmt) = ready(&text, &db)?;
            worker.check()?;
            let tx = crate::server::SqlOpts::console(worker, who, born, ip);
            send.try_send(Ev::Sql { db, stmt: Ok(Some(stmt)), text, prep: None, reply: reply.clone(), tx })
                .map_err(|_| "The node is busy. Try again.".to_string())
        };
        if let Err(why) = run() {
            let _ = reply.send(error(400, &why).1);
        }
    });
    if started.is_err() {
        return error(503, "The node is busy. Try again.");
    }
    // An HTTP answer that nobody will read must release its worker as
    // well. Do not wait for the next block read to notice a closed tab.
    let answer = loop {
        match rx.recv_timeout(job.remaining().min(Duration::from_millis(100))) {
            Err(RecvTimeoutError::Timeout) if !job.remaining().is_zero() => {
                if stream.gone() {
                    job.stop.store(true, Ordering::Relaxed);
                    return error(409, "Query stopped.");
                }
            }
            result => break result,
        }
    };
    match answer {
        Err(RecvTimeoutError::Timeout) => {
            job.stop.store(true, Ordering::Relaxed);
            error(504, LATE)
        }
        Err(RecvTimeoutError::Disconnected) => error(503, "The query could not finish."),
        Ok(answer) => match job.check() {
            Err(why) => error(409, why),
            Ok(()) if answer.as_str().len() > BYTES => error(400, LARGE),
            Ok(()) => (200, answer.into_string()),
        },
    }
}

fn quoted(out: &mut String, s: &str) -> Result<(), &'static str> {
    if s.len() > BYTES.saturating_sub(out.len()) {
        return Err(LARGE);
    }
    // Do not build a many-times larger escaped string before checking.
    out.push('"');
    let extra: usize = s.bytes().map(|b| match b {
        b'"' | b'\\' | b'\n' => 1,
        0..=31 => 5,
        _ => 0,
    }).sum();
    if out.len() + s.len() + extra + 1 > BYTES {
        return Err(LARGE);
    }
    esc_into(out, s);
    out.push('"');
    Ok(())
}

// Preserve large integers and decimals in the browser. SQL NULL is
// distinct from the string "NULL". Binary columns are shown as hex.
pub fn result(job: &Job, rs: &ResultSet, ms: u128) -> Result<String, &'static str> {
    if rs.rows.len() > ROWS {
        return Err("More than 1,000 rows. Narrow the search or add LIMIT 1000.");
    }
    let mut out = format!(r#"{{"ok":true,"ms":{ms},"columns":["#);
    for (i, c) in rs.columns.iter().enumerate() {
        if i > 0 { out.push(','); }
        quoted(&mut out, &c.name)?;
    }
    out.push_str("],\"rows\":[");
    for (i, row) in rs.rows.iter().enumerate() {
        job.check()?;
        if i > 0 { out.push(','); }
        out.push('[');
        for (k, cell) in row.iter().enumerate() {
            if k > 0 { out.push(','); }
            if out.len() >= BYTES { return Err(LARGE); }
            match cell {
                Value::Null => out.push_str("null"),
                Value::Text(t) | Value::Json(t) => quoted(&mut out, t)?,
                Value::Bytes(b) if b.len() > BYTES / 2 => return Err(LARGE),
                Value::Bytes(b) => quoted(&mut out, &format!("0x{}", crate::server::hex(b)))?,
                v => quoted(&mut out, &v.to_text().unwrap_or_default())?,
            }
        }
        out.push(']');
    }
    out.push_str("]}");
    if out.len() > BYTES { return Err(LARGE); }
    job.check()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_read_only_transaction() {
        let read = |sql| parse(sql, "main").is_ok();
        assert!(read("SELECT 'a;b';"));
        assert!(read("SHOW TABLES"));
        assert!(read("EXPLAIN SELECT * FROM t"));
        assert!(read("DESCRIBE t"));
        assert!(!read("SELECT 1; SELECT 2"));
        assert!(!read("SET sql_select_limit = 1"));
        assert!(!read("DELETE FROM t"));
        assert!(!read("EXPLAIN DELETE FROM t"));
        assert!(!read("OPTIMIZE TABLE t")); // also parsed as Show
        assert!(!read("SELECT id FROM t FOR UPDATE"));
        assert!(!read("SELECT * FROM (SELECT id FROM t FOR SHARE) AS s"));
    }

    #[test]
    fn even_an_unused_expression_cannot_ask_for_locks_or_waits() {
        let read = |sql| parse(sql, "main").is_ok();
        assert!(read("SELECT 'SLEEP(1)'"));
        assert!(!read("SELECT id FROM k ORDER BY SLEEP(id) LIMIT 0"));
        assert!(!read("SELECT (SELECT GET_LOCK('held', 0))"));
        assert!(!read("SELECT 1 UNION ALL SELECT BENCHMARK(1, 1)"));
        assert!(!read("EXPLAIN SELECT sleep(1)"));
        assert!(!read("SHOW TABLES WHERE SLEEP(1)"));
    }

    #[test]
    fn cancel_and_timeout_keep_the_slot_until_the_worker_ends() {
        let account = |i: usize| (i.to_string(), "%".into());
        let first = Job::start(&account(0), "a", Instant::now()).unwrap();
        let others: Vec<_> = (1..TOGETHER).map(|i| Job::start(&account(i), "b", Instant::now()).unwrap()).collect();
        assert!(Job::start(&account(TOGETHER), "c", Instant::now()).is_err());
        drop(others);
        assert!(!Job::cancel(&account(1), "a"));
        assert!(!Job::cancel(&account(0), "b"));
        assert!(first.check().is_ok());
        let worker = first.clone();
        drop(first);
        assert!(Job::cancel(&account(0), "a"));
        assert!(worker.check().is_err());
        assert!(Job::start(&account(0), "again", Instant::now()).is_err());
        drop(worker);
        let late = Job::start(&account(0), "late", Instant::now() - TIME).unwrap();
        assert_eq!(late.check(), Err(LATE));
        assert!(result(&late, &ResultSet::default(), 0).is_err());
    }

    #[test]
    fn cap_even_explicit_limits_and_count_the_encoded_bytes() {
        let Stmt::Select(sel) = parse("SELECT id FROM t LIMIT 2000", "main").unwrap() else { panic!() };
        assert_eq!(sel.limit, Some(ROWS as u64 + 1));
        let job = Job { stop: Stop::default(), received: Instant::now() };
        let mut rs = ResultSet { rows: vec![vec![Value::Null]; ROWS], ..Default::default() };
        assert!(result(&job, &rs, 0).is_ok());
        rs.rows.push(vec![]);
        assert!(result(&job, &rs, 0).is_err());
        rs.rows = vec![vec![Value::Text("\n".repeat(BYTES / 2))]];
        assert_eq!(result(&job, &rs, 0), Err(LARGE));
        rs.rows = vec![vec![Value::Text("<b>".into()), Value::Int(i64::MAX), Value::Null]];
        let answer = J::parse(&result(&job, &rs, 0).unwrap()).unwrap();
        assert_eq!(answer.list("rows")[0], J::List(vec!["<b>".into(), i64::MAX.to_string().into(), J::Null]));
    }

    #[test]
    fn guards_by_version_are_read_as_on_the_mysql_port() {
        let (text, stmt) = ready("SELECT COUNT(*) FROM t /*!90705 WHERE a = 1 */", "main").unwrap();
        let Stmt::Select(sel) = stmt else { panic!() };
        assert!(sel.filter.is_none());
        // What runs is what was judged.
        assert!(!text.contains("/*!"), "{text}");
        assert!(ready("SELECT 1 /*!90705 /* x */ ; DELETE FROM t # */\n", "main").is_ok());
        assert!(ready("SELECT 1 /*!90704 ; DELETE FROM t */", "main").is_err());
        assert!(ready("/*!90705 SELECT 1 */ DELETE FROM t", "main").is_err());
        assert!(ready("SELECT id FROM t /*!90704 FOR UPDATE */", "main").is_err());
    }
}
