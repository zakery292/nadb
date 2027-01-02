//! The procedures and stored functions of a dump, for `nadb restore`
//! (docs/20-procedures.md section 5), each made in the mode it was written in,
//! and read back. Procedures are made last. A function is made where the dump
//! has it: the views after it may call it.

use crate::dumptrig::{cells, name, NO_DEFINER};
use crate::restore::{detail, restore_name as plain};
use crate::SqlConn;
use nadb_sql::ast::Stmt;
use nadb_sql::parser::procedure::CreateProcedure;
use std::collections::BTreeMap;

struct Kept {
    line: u64,
    text: String,
    made: CreateProcedure,
    mode: String,
    opts: String,
    /// It was sent: and why it was refused, if it was.
    sent: bool,
    why: Option<String>,
}

#[derive(Default)]
pub struct Procedures {
    kept: Vec<Kept>,
    /// Those not made, by name, and why.
    refused: Vec<(&'static str, String, String)>,
    /// DROP PROCEDURE, DROP FUNCTION: the line.
    dropped: BTreeMap<(&'static str, String), u64>,
    nobody: Vec<String>,
}

impl Procedures {
    pub fn keep(&mut self, kind: &'static str, line: u64, text: String, told: String, read: Result<Stmt, String>, reading: &crate::dumpset::Reading) {
        let made = match read {
            Ok(Stmt::CreateProcedure(made)) => made,
            Ok(_) => return self.refused.push((kind, told, "it was read as another statement".into())),
            Err(why) => return self.refused.push((kind, told, why)),
        };
        if crate::restore::names_other_database(&made.name) {
            return self.refused.push((kind, told, "it names a database itself; restore loads into --db only".into()));
        }
        let escapes = reading.quotes().0.then(|| "it is written in sql_mode NO_BACKSLASH_ESCAPES, which nadb does not run".to_string());
        if let Some(why) = reading.refused().or(escapes) {
            return self.refused.push((kind, told, why));
        }
        let mode = reading.mode().to_string();
        let sm: String = mode.bytes().map(|b| format!("{b:02x}")).collect();
        self.kept.push(Kept { line, text, made: *made, opts: format!("{} sm:{sm}", reading.opts()), mode, sent: false, why: None });
    }

    /// Make the functions that were kept since the last time.
    pub fn functions_now(&mut self, conn: &mut SqlConn, db: &str) {
        for i in 0..self.kept.len() {
            if self.kept[i].made.returns.is_some() {
                self.make(i, conn, db);
            }
        }
    }

    fn make(&mut self, i: usize, conn: &mut SqlConn, db: &str) {
        let k = &mut self.kept[i];
        if std::mem::replace(&mut k.sent, true) {
            return;
        }
        let (n, kind) = (plain(&k.made.name), word(&k.made));
        let before = conn.opts.clone();
        if self.dropped.contains_key(&(kind, k.made.name.to_lowercase())) {
            conn.run(db, &format!("DROP {} IF EXISTS {}", kind, name(n)));
        }
        conn.opts = k.opts.clone();
        let r = conn.run(db, &k.text);
        conn.opts = before;
        if crate::field(&r, "ok") != Some("true") {
            k.why = Some(detail(&r));
        } else if let (Some(Some(d)), true) = (&k.made.definer, r.contains(NO_DEFINER)) {
            self.nobody.push(format!("there is no account {}, as which {} {} runs: {} of it is refused (1449) until you make it", d, kind.to_lowercase(), n, if kind == "FUNCTION" { "a use" } else { "a CALL" }));
        }
    }

    pub fn drop(&mut self, function: bool, n: &str, line: u64) {
        let kind = if function { "FUNCTION" } else { "PROCEDURE" };
        self.kept.retain(|k| word(&k.made) != kind || !k.made.name.eq_ignore_ascii_case(n));
        self.dropped.insert((kind, n.to_lowercase()), line);
    }

    /// What is not as in the dump, what to know of the rest, and how many
    /// procedures and functions are right.
    pub fn finish(mut self, conn: &mut SqlConn, db: &str, look_only: bool) -> (Vec<String>, Vec<String>, [usize; 2]) {
        let mut said: Vec<String> = self.refused.iter().map(|(kind, n, why)| format!("{} {} of the dump not made: {}", kind, n, why)).collect();
        let mut right = [0; 2];
        for i in 0..self.kept.len() {
            if !look_only {
                self.make(i, conn, db);
            }
            let k = &self.kept[i];
            match differs(conn, db, k) {
                None => right[usize::from(k.made.returns.is_some())] += 1,
                Some(d) => said.push(format!("line {}: {} {}: {}", k.line, word(&k.made).to_lowercase(), plain(&k.made.name), k.why.clone().unwrap_or(d))),
            }
        }
        for ((kind, n), line) in self.dropped.iter().filter(|((kind, n), _)| !look_only && !self.kept.iter().any(|k| word(&k.made) == *kind && k.made.name.to_lowercase() == *n) && shown(conn, db, kind, n).is_ok()) {
            said.push(format!("line {}: DROP {} {} not run: nothing in the dump takes its place", line, kind, plain(n)));
        }
        (said, self.nobody, right)
    }
}

fn word(c: &CreateProcedure) -> &'static str {
    if c.returns.is_some() { "FUNCTION" } else { "PROCEDURE" }
}

/// Its mode and its CREATE, as nadb has it.
fn shown(conn: &mut SqlConn, db: &str, kind: &str, n: &str) -> Result<(String, String), String> {
    let ans = conn.run(db, &format!("SHOW CREATE {} {}", kind, name(n)));
    match cells(&ans).into_iter().next().map(|r| (r.get(1).cloned(), r.get(2).cloned())) {
        Some((Some(mode), Some(sql))) => Ok((mode, sql)),
        _ => Err(detail(&ans)),
    }
}

fn differs(conn: &mut SqlConn, db: &str, k: &Kept) -> Option<String> {
    let (mode, sql) = match shown(conn, db, word(&k.made), &k.made.name) {
        Ok(s) => s,
        Err(e) => return Some(format!("it is not there: {}", e)),
    };
    let read = nadb_sql::ansi::read(&sql, Some(&mode)).unwrap_or(sql.as_str().into());
    let Ok(have) = nadb_sql::parser::procedure::read(&read, db) else { return Some("what nadb has of it cannot be read".into()) };
    let runs_as = !matches!(k.made.definer, Some(Some(_))) || have.definer == k.made.definer;
    let modes = |m: &str| m.split(',').filter(|m| !m.is_empty()).map(|m| m.to_ascii_uppercase()).collect::<std::collections::BTreeSet<_>>();
    (!have.same(&k.made) || !runs_as || modes(&mode) != modes(&k.mode)).then(|| "it is not the one the dump defines".into())
}
