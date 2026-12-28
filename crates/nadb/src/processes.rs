//! The connections of this node's MySQL port, for SHOW PROCESSLIST and
//! information_schema.PROCESSLIST. Each node knows its own only.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use nadb_sql::lexer::{tokenize, Tok};
use nadb_sql::value::Value;

/// A statement's text is kept up to here (MySQL shows as much).
const MAX_INFO: usize = 65_535;

struct Process {
    user: String,
    /// The account's host part: with the user, who this is.
    account_host: String,
    /// Where the client connects from.
    peer: String,
    db: String,
    command: &'static str,
    since: Instant,
    info: Option<String>,
    reach: Reach,
}

/// What KILL needs of a connection.
#[derive(Clone)]
pub struct Reach {
    /// Its statement is to end.
    pub stop: nadb_store::cpu::Stop,
    /// Its statements' name at the Peacekeeper (`k:<key>` on each frame).
    pub key: u64,
    pub client: Option<Arc<std::net::TcpStream>>,
}

/// A connection as KILL finds it.
pub struct Target {
    pub user: String,
    pub account_host: String,
    /// The statement it runs now.
    pub runs: Option<String>,
    pub reach: Reach,
}

pub fn find(id: u32) -> Option<Target> {
    let p = lock(&ALL).get(&id).cloned()?;
    let p = lock(&p);
    Some(Target { user: p.user.clone(), account_host: p.account_host.clone(), runs: p.info.clone().filter(|_| p.command != "Sleep"), reach: p.reach.clone() })
}

/// How many there are, and how many of them run a statement.
pub fn count() -> (usize, usize) {
    let all: Vec<_> = lock(&ALL).values().cloned().collect();
    (all.len(), all.iter().filter(|p| lock(p).info.is_some()).count())
}

/// KILL QUERY: tell the statement it runs, if it runs one.
pub fn stop(id: u32) -> bool {
    let Some(p) = lock(&ALL).get(&id).cloned() else { return false };
    let p = lock(&p);
    let busy = p.info.is_some();
    if busy {
        p.reach.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    busy
}

static ALL: Mutex<BTreeMap<u32, Arc<Mutex<Process>>>> = Mutex::new(BTreeMap::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// One connection's entry; gone when dropped.
pub struct Entry(u32, Arc<Mutex<Process>>);

impl Drop for Entry {
    fn drop(&mut self) {
        lock(&ALL).remove(&self.0);
    }
}

impl Entry {
    pub fn new(id: u32, peer: String, reach: Reach) -> Entry {
        let p = Arc::new(Mutex::new(Process { user: "unauthenticated user".into(), account_host: String::new(), peer, db: String::new(), command: "Connect", since: Instant::now(), info: None, reach }));
        lock(&ALL).insert(id, p.clone());
        Entry(id, p)
    }

    /// Set by KILL: the statement it runs is to end.
    pub fn stopper(&self) -> nadb_store::cpu::Stop {
        lock(&self.1).reach.stop.clone()
    }

    /// Logged in.
    pub fn login(&self, user: &str, account_host: &str) {
        let mut p = lock(&self.1);
        (p.user, p.account_host) = (user.into(), account_host.into());
    }

    /// Busy with a statement.
    pub fn runs(&self, command: &'static str, db: &str, sql: &str) {
        let mut end = sql.len().min(MAX_INFO);
        while !sql.is_char_boundary(end) {
            end -= 1;
        }
        self.set(command, db, Some(sql[..end].to_string()));
    }

    /// Waiting for its client.
    pub fn sleeps(&self, db: &str) {
        self.set("Sleep", db, None);
    }

    fn set(&self, command: &'static str, db: &str, info: Option<String>) {
        let mut p = lock(&self.1);
        if p.db != db {
            p.db = db.into();
        }
        if p.info.is_none() {
            // (A KILL QUERY was for the statement before.)
            p.reach.stop.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        let now = Instant::now();
        if let Some(sql) = &p.info {
            crate::metrics::ran(sql, now - p.since);
        }
        (p.command, p.since, p.info) = (command, now, info);
    }
}

/// The rows of information_schema.PROCESSLIST: all connections, or those of
/// one account (user, host).
pub fn rows(only: Option<(&str, &str)>) -> Vec<Vec<Value>> {
    let all: Vec<_> = lock(&ALL).iter().map(|(id, p)| (*id, p.clone())).collect();
    let text = |s: &str| Value::Text(s.into());
    let mut out = Vec::new();
    for (id, p) in all {
        let p = lock(&p);
        if only.is_some_and(|(u, h)| p.command == "Connect" || p.user != u || p.account_host != h) {
            continue;
        }
        let state = match p.command {
            "Sleep" => "",
            "Connect" => "login",
            _ => "executing",
        };
        out.push(vec![
            Value::UInt(id.into()), text(&p.user), text(&p.peer), if p.db.is_empty() { Value::Null } else { text(&p.db) }, text(p.command), Value::Int(p.since.elapsed().as_secs() as i64), text(state),
            p.info.as_ref().map_or(Value::Null, |i| Value::Text(without_secrets(i))),
        ]);
    }
    out
}

/// A statement's text without the passwords in it. After IDENTIFIED, and
/// after SET PASSWORD, nothing is shown at all: a password there may be
/// written in more ways than one, also as a bare word (review of 9695700).
/// After PASSWORD elsewhere (a column, say) texts are left out.
fn without_secrets(sql: &str) -> String {
    let low = sql.to_ascii_uppercase();
    if let Some(at) = crate::rowsec::secret_from(&low) {
        return format!("{}<secret>", &sql[..at]);
    }
    let Some(first) = ["IDENTIFIED", "PASSWORD"].iter().filter_map(|k| low.find(k)).min() else { return sql.into() };
    let cut = |at: usize| format!("{}<secret>", &sql[..at]);
    // (Cut off in the middle, or no SQL at all.)
    let Ok(toks) = tokenize(sql) else { return cut(first) };
    let is = |t: &Tok, k: &str| matches!(t, Tok::Word(w) if w.eq_ignore_ascii_case(k));
    let (mut out, mut at, mut after) = (String::new(), 0, false);
    for (i, t) in toks.iter().enumerate() {
        let password = is(&t.tok, "PASSWORD");
        if is(&t.tok, "IDENTIFIED") || password && i > 0 && is(&toks[i - 1].tok, "SET") {
            return format!("{}{}<secret>", out, &sql[at..t.end]);
        }
        after |= password;
        // (Also a whole statement in a text: PREPARE, SET @a = '...'.)
        let holds = |s: &str| ["IDENTIFIED", "PASSWORD"].iter().any(|k| s.to_ascii_uppercase().contains(k));
        if matches!(&t.tok, Tok::Str(s) if after || holds(s)) {
            out.push_str(&sql[at..t.start]);
            out.push_str("<secret>");
            at = t.end;
        }
    }
    out + &sql[at..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_not_shown() {
        for (sql, shown) in [
            ("CREATE USER 'a'@'%' IDENTIFIED BY 'pw'", "CREATE USER 'a'@'%' IDENTIFIED<secret>"),
            ("CREATE USER a IDENTIFIED BY pw", "CREATE USER a IDENTIFIED<secret>"),
            ("CREATE USER a IDENTIFIED BY `pw`, b identified/**/by \"pw\"", "CREATE USER a IDENTIFIED<secret>"),
            ("SELECT 1; alter user a identified with mysql_native_password by 'it''s' REPLACE old", "SELECT 1; alter user a identified<secret>"),
            ("SET PASSWORD FOR 'a' = pw", "SET PASSWORD<secret>"),
            ("set /* x */ password = 'pw'", "set /* x */ password<secret>"),
            ("UPDATE u SET a = 1, password = 'pw' WHERE id = 2", "UPDATE u SET a = 1, password = <secret> WHERE id = 2"),
            ("PREPARE s FROM 'CREATE USER a IDENTIFIED BY \"pw\"'", "PREPARE s FROM <secret>"),
            ("UPDATE u SET password = 'pw'", "UPDATE u SET password<secret>"),
            ("CREATE USER a IDENTIFIED BY 'cut of", "CREATE USER a <secret>"),
            ("SELECT 'x'", "SELECT 'x'"),
            ("SET SESSION nadb.token = 'a.b.c'", "SET SESSION <secret>"),
            ("PREPARE s FROM '/*+ NADB_TOKEN(\"a.b.c\") */ SELECT 1'", "PREPARE s FROM '/*+ <secret>"),
            ("ALTER TOKEN MAPPING m KEY 'secret'", "ALTER <secret>"),
        ] {
            assert_eq!(without_secrets(sql), shown);
        }
    }

    #[test]
    fn an_account_sees_its_own_connections() {
        let reach = || Reach { stop: Default::default(), key: 1, client: None };
        let (a, b) = (Entry::new(4_000_000_001, "h:1".into(), reach()), Entry::new(4_000_000_002, "h:2".into(), reach()));
        a.login("pl_a", "%");
        a.runs("Query", "d", &"é".repeat(MAX_INFO));
        let of = |u: Option<(&str, &str)>| rows(u).into_iter().filter(|r| matches!(r[0], Value::UInt(i) if i > 4_000_000_000)).collect::<Vec<_>>();
        assert_eq!(of(None).len(), 2);
        // (Not one that has not logged in, whatever it is called.)
        assert_eq!(of(Some(("unauthenticated user", ""))).len(), 0);
        b.login("pl_b", "%");
        b.sleeps("");
        let one = of(Some(("pl_a", "%")));
        assert_eq!((one.len(), &one[0][0]), (1, &Value::UInt(4_000_000_001)));
        assert!(of(Some(("pl_a", "10.%"))).is_empty());
        assert_eq!(of(Some(("pl_b", "%")))[0][3..], [Value::Null, Value::Text("Sleep".into()), Value::Int(0), Value::Text("".into()), Value::Null]);
        // KILL QUERY reaches the statement that runs, not the one after it.
        let told = |e: &Entry| e.stopper().load(std::sync::atomic::Ordering::Relaxed);
        assert!(!stop(4_000_000_002) && !told(&b));
        assert!(stop(4_000_000_001) && told(&a));
        a.sleeps("d");
        a.runs("Query", "d", "SELECT 1");
        assert!(!told(&a));
        assert_eq!(find(4_000_000_001).unwrap().runs.as_deref(), Some("SELECT 1"));
        drop(a);
        assert!(find(4_000_000_001).is_none() && !stop(4_000_000_001));
        assert_eq!(of(None).len(), 1);
    }
}
