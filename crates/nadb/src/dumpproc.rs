//! The procedures of a dump, for `nadb restore` (docs/20-procedures.md section
//! 5). They are made last, in the mode each was written in, and read back.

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
}

#[derive(Default)]
pub struct Procedures {
    kept: Vec<Kept>,
    /// Those not made, by name, and why.
    refused: Vec<(String, String)>,
    /// DROP PROCEDURE: the line.
    dropped: BTreeMap<String, u64>,
}

impl Procedures {
    pub fn keep(&mut self, line: u64, text: String, told: String, read: Result<Stmt, String>, reading: &crate::dumpset::Reading) {
        let made = match read {
            Ok(Stmt::CreateProcedure(made)) => made,
            Ok(_) => return self.refused.push((told, "it was read as another statement".into())),
            Err(why) => return self.refused.push((told, why)),
        };
        if crate::restore::names_other_database(&made.name) {
            return self.refused.push((told, "it names a database itself; restore loads into --db only".into()));
        }
        let escapes = reading.quotes().0.then(|| "it is written in sql_mode NO_BACKSLASH_ESCAPES, which nadb does not run".to_string());
        if let Some(why) = reading.refused().or(escapes) {
            return self.refused.push((told, why));
        }
        let mode = reading.mode().to_string();
        let sm: String = mode.bytes().map(|b| format!("{b:02x}")).collect();
        self.kept.push(Kept { line, text, made: *made, opts: format!("{} sm:{sm}", reading.opts()), mode });
    }

    pub fn drop(&mut self, n: &str, line: u64) {
        self.kept.retain(|k| !k.made.name.eq_ignore_ascii_case(n));
        self.dropped.insert(n.to_lowercase(), line);
    }

    /// What is not as in the dump, what to know of the rest, and how many
    /// are right.
    pub fn finish(self, conn: &mut SqlConn, db: &str, look_only: bool) -> (Vec<String>, Vec<String>, usize) {
        let mut said: Vec<String> = self.refused.iter().map(|(n, why)| format!("procedure {} of the dump not made: {}", n, why)).collect();
        let (mut nobody, mut right) = (Vec::new(), 0);
        let before = conn.opts.clone();
        for k in &self.kept {
            let n = plain(&k.made.name);
            let mut why = None;
            if !look_only {
                if self.dropped.contains_key(&k.made.name.to_lowercase()) {
                    conn.run(db, &format!("DROP PROCEDURE IF EXISTS {}", name(n)));
                }
                conn.opts = k.opts.clone();
                let r = conn.run(db, &k.text);
                conn.opts = before.clone();
                if crate::field(&r, "ok") != Some("true") {
                    why = Some(detail(&r));
                } else if let (Some(Some(d)), true) = (&k.made.definer, r.contains(NO_DEFINER)) {
                    nobody.push(format!("there is no account {}, as which procedure {} runs: a CALL of it is refused (1449) until you make it", d, n));
                }
            }
            match differs(conn, db, k) {
                None => right += 1,
                Some(d) => said.push(format!("line {}: procedure {}: {}", k.line, n, why.unwrap_or(d))),
            }
        }
        for (n, line) in self.dropped.iter().filter(|(n, _)| !look_only && !self.kept.iter().any(|k| k.made.name.to_lowercase() == **n) && shown(conn, db, n).is_ok()) {
            said.push(format!("line {}: DROP PROCEDURE {} not run: nothing in the dump takes its place", line, plain(n)));
        }
        (said, nobody, right)
    }
}

/// Its mode and its CREATE, as nadb has it.
fn shown(conn: &mut SqlConn, db: &str, n: &str) -> Result<(String, String), String> {
    let ans = conn.run(db, &format!("SHOW CREATE PROCEDURE {}", name(n)));
    match cells(&ans).into_iter().next().map(|r| (r.get(1).cloned(), r.get(2).cloned())) {
        Some((Some(mode), Some(sql))) => Ok((mode, sql)),
        _ => Err(detail(&ans)),
    }
}

fn differs(conn: &mut SqlConn, db: &str, k: &Kept) -> Option<String> {
    let (mode, sql) = match shown(conn, db, &k.made.name) {
        Ok(s) => s,
        Err(e) => return Some(format!("it is not there: {}", e)),
    };
    let read = nadb_sql::ansi::read(&sql, Some(&mode)).unwrap_or(sql.as_str().into());
    let Ok(have) = nadb_sql::parser::procedure::read(&read, db) else { return Some("what nadb has of it cannot be read".into()) };
    let runs_as = !matches!(k.made.definer, Some(Some(_))) || have.definer == k.made.definer;
    let modes = |m: &str| m.split(',').filter(|m| !m.is_empty()).map(|m| m.to_ascii_uppercase()).collect::<std::collections::BTreeSet<_>>();
    (!have.same(&k.made) || !runs_as || modes(&mode) != modes(&k.mode)).then(|| "it is not the one the dump defines".into())
}
