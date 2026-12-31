//! The triggers of a dump, for `nadb restore`. They are kept until every row
//! is in, so that none runs for the rows of the dump: what they did is in it.
//! Then each is made, in the order of the file, and read back.

use crate::SqlConn;
use crate::mysql::J;
use nadb_sql::ast::Stmt;
use nadb_sql::parser::trigger::{CreateTrigger, Event};
use std::collections::{BTreeMap, BTreeSet};

/// How CREATE TRIGGER warns (1449).
const NO_DEFINER: &str = "The user specified as a definer";

struct Kept {
    line: u64,
    text: String,
    made: CreateTrigger,
    /// The mode it was written in, and the words that send it.
    mode: String,
    opts: String,
}

#[derive(Default)]
pub struct Triggers {
    kept: Vec<Kept>,
    /// Those not made, by name, and why.
    refused: Vec<(String, String)>,
    /// DROP TRIGGER: the line.
    dropped: BTreeMap<String, u64>,
    /// Tables with rows after a trigger that MySQL runs for them.
    late: BTreeSet<String>,
}

impl Triggers {
    /// `told`: its name for a person. `read`: the statement, or why not.
    pub fn keep(&mut self, line: u64, told: String, text: String, read: Result<Stmt, String>, reading: &crate::dumpset::Reading) {
        let made = match read {
            Ok(Stmt::CreateTrigger(made)) => made,
            Ok(_) => return self.refused.push((told, "it was read as another statement".into())),
            Err(why) => return self.refused.push((told, why)),
        };
        if [&made.name, &made.table].into_iter().any(|n| crate::restore::names_other_database(n)) {
            return self.refused.push((told, "it names a database itself; restore loads into --db only".into()));
        }
        // (LIKE has no escape character in it when the trigger runs.)
        let plain = reading.quotes().0.then(|| "it is written in sql_mode NO_BACKSLASH_ESCAPES, which nadb does not run".to_string());
        match reading.refused().or(plain) {
            Some(why) => self.refused.push((told, why)),
            None => {
                let mode = reading.mode().to_string();
                let sm: String = mode.bytes().map(|b| format!("{b:02x}")).collect();
                self.kept.push(Kept { line, text, made: *made, opts: format!("{} sm:{sm}", reading.opts()), mode });
            }
        }
    }

    pub fn drop(&mut self, name: &str, line: u64) {
        self.dropped.insert(name.into(), line);
    }

    /// Rows of `table` follow.
    pub fn rows(&mut self, table: &str) {
        if self.kept.iter().any(|k| k.made.event == Event::Insert && k.made.table == table) {
            self.late.insert(table.into());
        }
    }

    /// Makes them, unless this only looks. What is not as in the dump, what
    /// to know of the rest, and how many are right.
    pub fn finish(self, conn: &mut SqlConn, db: &str, look_only: bool) -> (Vec<String>, Vec<String>, usize) {
        let mut said: Vec<String> = self.refused.iter().map(|(name, why)| format!("trigger {} of the dump not made: {}", name, why)).collect();
        let before = conn.opts.clone();
        let (mut why, mut nobody) = (BTreeMap::new(), BTreeMap::<&str, Vec<&str>>::new());
        if !look_only {
            // (All first: one that stays would keep its place before the others.)
            for k in self.kept.iter().filter(|k| self.dropped.contains_key(&k.made.name)) {
                conn.run(db, &format!("DROP TRIGGER IF EXISTS {}", name(&k.made.name)));
            }
            for k in &self.kept {
                conn.opts = k.opts.clone();
                let r = conn.run(db, &k.text);
                if crate::field(&r, "ok") != Some("true") {
                    why.insert(&k.made.name, crate::restore::detail(&r));
                } else if let (Some(Some(d)), true) = (&k.made.definer, r.contains(NO_DEFINER)) {
                    nobody.entry(d).or_default().push(&k.made.name);
                }
            }
            conn.opts = before;
        }
        let mut good = Vec::new();
        for k in &self.kept {
            // (After an answer that was lost, or a second restore, it may be there all the same.)
            match differs(conn, db, k) {
                None => good.push(k),
                Some(d) => said.push(format!("line {}: trigger {} on {}: {}", k.line, k.made.name, k.made.table, why.get(&k.made.name).unwrap_or(&d))),
            }
        }
        said.extend(order_differs(conn, db, &good));
        for (n, line) in self.dropped.iter().filter(|(n, _)| !look_only && !self.kept.iter().any(|k| k.made.name == **n) && shown(conn, db, n).is_ok()) {
            said.push(format!("line {}: DROP TRIGGER {} not run: nothing in the dump takes its place", line, n));
        }
        said.extend(self.late.iter().map(|t| format!("rows of {} come after a trigger of it: MySQL runs it for them, restore did not", t)));
        let of = |(d, names): (&str, Vec<&str>)| format!("there is no account {}, as which {} trigger{} run{} ({}): a write that sets one off is refused (1449) until you make it", d, names.len(), if names.len() == 1 { "" } else { "s" }, if names.len() == 1 { "s" } else { "" }, names.join(", "));
        (said, nobody.into_iter().map(of).collect(), good.len())
    }
}

fn name(n: &str) -> String {
    format!("`{}`", n.trim_start_matches('\u{2}').replace('`', "``"))
}

fn text(t: &str) -> String {
    format!("'{}'", t.replace('\\', "\\\\").replace('\'', "''"))
}

fn cells(ans: &str) -> Vec<Vec<String>> {
    let Some(J::Arr(rows)) = crate::mysql::parse_json(ans).and_then(|j| j.get("rows").cloned()) else { return Vec::new() };
    let cell = |v: &J| match v {
        J::Num(n) => n.to_string(),
        v => v.str().unwrap_or_default().to_string(),
    };
    rows.iter().filter_map(|r| if let J::Arr(r) = r { Some(r.iter().map(cell).collect()) } else { None }).collect()
}

/// Its mode and its CREATE, as nadb has it.
fn shown(conn: &mut SqlConn, db: &str, n: &str) -> Result<(String, String), String> {
    let ans = conn.run(db, &format!("SHOW CREATE TRIGGER {}", name(n)));
    match cells(&ans).into_iter().next().map(|r| (r.get(1).cloned(), r.get(2).cloned())) {
        Some((Some(mode), Some(sql))) => Ok((mode, sql)),
        _ => Err(crate::restore::detail(&ans)),
    }
}

fn differs(conn: &mut SqlConn, db: &str, k: &Kept) -> Option<String> {
    let (mode, sql) = match shown(conn, db, &k.made.name) {
        Ok(s) => s,
        Err(e) => return Some(format!("it is not there: {}", e)),
    };
    let have = nadb_sql::parse_script(&sql).ok().and_then(|s| s.into_iter().next()).map(|p| p.stmt);
    let Some(Stmt::CreateTrigger(have)) = have else { return Some("what nadb has of it cannot be read".into()) };
    let want = &k.made;
    let same = (&have.table, have.before, have.event, &have.body) == (&want.table, want.before, want.event, &want.body);
    let runs_as = !matches!(want.definer, Some(Some(_))) || have.definer == want.definer;
    let modes = |m: &str| m.split(',').filter(|m| !m.is_empty()).map(|m| m.to_ascii_uppercase()).collect::<BTreeSet<_>>();
    (!same || !runs_as || modes(&mode) != modes(&k.mode)).then(|| "it is not the one the dump defines".into())
}

/// Several for one time and event run in the order they were made.
fn order_differs(conn: &mut SqlConn, db: &str, all: &[&Kept]) -> Vec<String> {
    let mut groups: BTreeMap<(String, bool, u8), Vec<String>> = BTreeMap::new();
    for k in all {
        let names = groups.entry((k.made.table.clone(), k.made.before, k.made.event as u8)).or_default();
        let at = k.made.order.as_ref().and_then(|(follows, other)| names.iter().position(|n| n.eq_ignore_ascii_case(other)).map(|i| i + usize::from(*follows)));
        names.insert(at.unwrap_or(names.len()), k.made.name.clone());
    }
    groups.retain(|_, names| names.len() > 1);
    if groups.is_empty() {
        return Vec::new();
    }
    let ans = conn.run(db, &format!("SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {} ORDER BY EVENT_OBJECT_TABLE, ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORDER", text(db)));
    let have: Vec<String> = cells(&ans).into_iter().flatten().collect();
    let wrong = |names: &Vec<String>| have.iter().filter(|n| names.contains(n)).ne(names.iter());
    groups.into_iter().filter(|(_, names)| wrong(names)).map(|((table, ..), names)| format!("triggers on {} run in another order than in the dump: {}", table, names.join(", "))).collect()
}
