//! The columns of a prepared statement, for the answer to its prepare. A
//! program of the C client library decides by their number whether it fetches
//! rows: told 0, it leaves the rows of a SELECT where they are, and its next
//! command finds them in its way (2014, "Commands out of sync").
use super::*;
use nadb_sql::ast::{Show, Stmt};

type Refused = (u16, &'static str, String);

/// Does MySQL name the columns of `st` at its prepare? Of a query, and of a
/// SHOW that it reads as one. Of the others that answer rows (EXPLAIN, SHOW
/// CREATE, SHOW GRANTS, ANALYZE, CALL) it says 0, and a client finds them
/// with the execute (asked of 9.7.4: compat/prepare-columns.js).
pub(super) fn told(st: &Stmt) -> bool {
    match st {
        Stmt::Select(_) => true,
        Stmt::Show(Show::Only { show, .. }) => told(&Stmt::Show((**show).clone())),
        Stmt::Show(Show::Other(w)) => matches!(w.as_str(), "STATUS" | "COLLATION" | "CHARACTER" | "CHARSET" | "EVENTS" | "OPEN" | "FUNCTION"),
        Stmt::Show(s) => matches!(s, Show::Databases | Show::Tables { .. } | Show::Columns { .. } | Show::Index(_) | Show::Variables { .. } | Show::Triggers { .. } | Show::Procedures { .. }),
        _ => false,
    }
}

/// The rows of an answer.
pub(super) fn rows_of(j: &J) -> Vec<&Vec<J>> {
    match j.get("rows") {
        Some(J::Arr(r)) => r.iter().filter_map(|x| if let J::Arr(v) = x { Some(v) } else { None }).collect(),
        _ => Vec::new(),
    }
}

/// The types of an answer's columns, as both protocols send them.
/// `assigned`: those that set a user variable.
pub(super) fn column_types(cols: &[J], rows: &[&Vec<J>], assigned: &[usize]) -> Vec<ColType> {
    cols.iter()
        .enumerate()
        .map(|(ci, c)| {
            let sample: Vec<&J> = rows.iter().filter_map(|r| r.get(ci)).filter(|v| **v != J::Null).take(64).collect();
            // (An assigned date or JSON is a text, as every variable.)
            let kind = c.get("type").and_then(|t| t.str()).map(|t| if assigned.contains(&ci) && (t.starts_with("date") || t.starts_with("time") || t.starts_with("json")) { "text" } else { t });
            let t = computed_long(col_type(kind, &sample), c.get("table").and_then(|v| v.str()).unwrap_or(""));
            // The flags MySQL gives the column (keys, NOT NULL, ...: P250);
            // without them, its type's but NUM, which MySQL never sends.
            match c.get("flags").map(|f| f.u64()) {
                // (Unsigned is the type's to say, of a computed column
                // too: a driver reads 2^63 and up as negative without.)
                Some(f) => ColType { flags: f as u16 | t.flags & UNSIGNED_FLAG, ..t },
                None => ColType { flags: t.flags & !NUM_FLAG, ..t },
            }
        })
        .collect()
}

/// Columns of which only the names are known: texts, until rows come.
fn named_only(names: Vec<String>) -> String {
    let columns = names.into_iter().map(nadb_sql::query::Column::computed).collect();
    crate::server::result_json(&nadb_sql::query::ResultSet { columns, ..Default::default() }, 0, 0, &Default::default())
}

impl Conn {
    /// A packet for each column. Their number, or the prepare's answer, went
    /// before them.
    pub(super) fn column_defs(&mut self, cols: &[J], types: &[ColType]) {
        for (c, t) in cols.iter().zip(types) {
            let mut d = Vec::new();
            let name = nadb_sql::parser::procedure::titled(c.get("name").and_then(|v| v.str()).unwrap_or(""));
            let table = c.get("table").and_then(|v| v.str()).unwrap_or("");
            let db = if table.is_empty() { "" } else { &self.db };
            column_def(&mut d, db, table, &name, t);
            self.io.put(&d);
        }
    }

    /// The columns of a statement that is `told`, as an answer without its rows. None:
    /// it answers none, or they cannot be told before it runs (0 in the
    /// protocol: they come with the execute). An
    /// error: of a name that no value and no row can make right.
    /// `index`: it reads tables, and this log entry last changed one.
    pub(super) fn columns_now(&mut self, index: Option<u64>, sql: &str, at: &[usize], places: &[Place], typed: &typed::Typed) -> Result<Option<J>, Refused> {
        // A NULL of each parameter's type makes no value wrong. What takes no
        // NULL gets a value.
        let mut last = None;
        for some in [false, true] {
            if some && at.is_empty() {
                break;
            }
            let text = bind(sql, at, places, &typed.examples(at.len(), places, some), &typed.titles);
            match self.columns_of(index, &text)? {
                Ok(ans) => return Ok(ans.and_then(|a| parse_json(&a))),
                Err(names) => last = names.or(last),
            }
        }
        // (Its names were read, so their number is right.)
        Ok(last.and_then(|n| parse_json(&named_only(n))))
    }

    /// ... with values in the places of its parameters. Inside, an error: it
    /// cannot be worked out with these, but so its columns are called.
    fn columns_of(&mut self, index: Option<u64>, sql: &str) -> Result<Result<Option<String>, Option<Vec<String>>>, Refused> {
        let Ok((sql, _)) = crate::rowsec::take_hint(sql) else { return Ok(Ok(None)) };
        let plain = match crate::uservars::plan(&sql) {
            // (SELECT ... INTO @a answers no row.)
            Some(Ok(crate::uservars::Plan::Into { .. }) | Err(())) => return Ok(Ok(None)),
            Some(Ok(p)) => Some(p.text()),
            None => None,
        };
        let sql = plain.as_deref().unwrap_or(&sql);
        let Ok(put) = self.with_variables(sql) else { return Ok(Ok(None)) };
        let sql = put.as_deref().unwrap_or(sql);
        let free = self.locks_named(sql);
        let sql = free.as_deref().unwrap_or(sql);
        let Ok(Some(st)) = nadb_sql::Parser::new(sql).and_then(|p| p.in_db(&self.db).next_stmt()).map(|o| o.map(|p| p.stmt)) else { return Ok(Ok(None)) };
        if !told(&st) {
            return Ok(Ok(None));
        }
        let json = |rs: &nadb_sql::query::ResultSet| crate::server::result_json(rs, 0, 0, &Default::default());
        if contains_ci(sql, "PROCESSLIST") {
            if let Some(rs) = self.processlist(&st) {
                return Ok(rs.map(|rs| Some(json(&rs))).map_err(|_| None));
            }
        }
        let names = match &st {
            Stmt::Select(sel) => nadb_sql::query::titles(sel),
            _ => None,
        };
        let cat = match (crate::direct::HOME.get(), index) {
            (Some((_, home)), Some(index)) => match self.catalog_from(home, index) {
                Some(c) => c,
                None => return Err((1205, "HY000", typed::BEHIND.into())),
            },
            // (It names no table that somebody made: a witness has none, and
            // what a SHOW answers has the same columns there.)
            (Some((_, home)), None) => home.catalog_here().unwrap_or_default(),
            (None, _) => Default::default(),
        };
        let tables: Vec<String> = nadb_sql::placed::must_be_there(&st, &self.db).into_iter().map(|(d, t)| format!("{}.{}", d, t)).collect();
        let mut beside = std::borrow::Cow::Borrowed(&*cat);
        for name in &tables {
            if !self.temps.has(name) {
                continue;
            }
            let def = match self.temps.table(name) {
                Some(def) => Some(def.clone()),
                None => self.made_as(name),
            };
            let Some(def) = def else { return Ok(Err(names)) };
            beside.to_mut().temporary.insert(name.clone(), def);
        }
        let s = self.session();
        // (Who has no right to it is told that when it runs, and nothing here.)
        if !self.open_login && nadb_sql::access::check(&st, &beside, &cat.acl, &s, &self.my_access(&cat.acl)).is_err() {
            return Ok(Ok(None));
        }
        let mut ctx = local_ctx();
        let rs = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nadb_sql::query::shape(&st, &beside, &mut ctx, &s))).unwrap_or_else(|p| Err(crate::server::panic_detail(p)));
        match rs {
            Ok(rs) => Ok(Ok(Some(json(&rs)))),
            // A name that is not there, or stands for two: as MySQL, now.
            Err(e) => match error_code("statement", &e) {
                (code @ (1052 | 1054 | 1060 | 1066 | 1222), state) => Err((code, state, e)),
                _ => Ok(Err(names)),
            },
        }
    }

    /// A temporary table of this connection whose columns are not known here
    /// (`typed::Own`): asked for, where it is.
    fn made_as(&mut self, name: &str) -> Option<Arc<nadb_sql::catalog::TableDef>> {
        let (db, table) = name.split_once('.')?;
        let quoted = |n: &str| format!("`{}`", n.replace('`', "``"));
        let ans = self.run_checked(db, &format!("SHOW CREATE TABLE {}.{}", quoted(db), quoted(table)), None);
        let j = parse_json(&ans)?;
        let text = rows_of(&j).first()?.get(1)?.str()?.to_string();
        let Stmt::CreateTable(ct) = nadb_sql::parse_in(&text, db).ok()?.pop()?.stmt else { return None };
        let def = nadb_sql::catalog::TableDef::new(&ct, 1, name).ok()?;
        Some(Arc::new(nadb_sql::catalog::TableDef { temporary: true, ..def }))
    }

    /// This node's catalog with everything up to the log entry `index`.
    fn catalog_from(&self, home: &crate::server::Home, index: u64) -> Option<Arc<nadb_sql::catalog::Catalog>> {
        // (As `Typed::first`: another statement that waited in vain takes the
        // mark away.)
        for _ in 0..20 {
            crate::server::DEFINED.fetch_max(index, Ordering::AcqRel);
            let (number, cat) = home.catalog()?;
            if home.applied() >= index && home.still(number) {
                return Some(cat);
            }
        }
        None
    }

    /// `sql` with a number for each call of a lock function: none is taken.
    fn locks_named(&self, sql: &str) -> Option<String> {
        use nadb_sql::lexer::Tok;
        if !contains_ci(sql, "_LOCK") {
            return None;
        }
        let toks = nadb_sql::lexer::tokenize(sql).ok()?;
        let sym = |i: usize, x: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(s)) if *s == x);
        let (mut out, mut last, mut i, mut depth) = (String::new(), 0, 0, 0i32);
        while i < toks.len() {
            let call = matches!(&toks[i].tok, Tok::Word(w) if LOCK_CALLS.iter().any(|c| w.eq_ignore_ascii_case(c.0))) && sym(i + 1, "(");
            if !call {
                depth += i32::from(sym(i, "(")) - i32::from(sym(i, ")"));
                i += 1;
                continue;
            }
            let (mut j, mut d) = (i + 2, 1);
            while j < toks.len() && d > 0 {
                d += i32::from(sym(j, "(")) - i32::from(sym(j, ")"));
                j += 1;
            }
            let unsigned = matches!(&toks[i].tok, Tok::Word(w) if w.eq_ignore_ascii_case("RELEASE_ALL_LOCKS") || w.eq_ignore_ascii_case("IS_USED_LOCK"));
            out.push_str(&sql[last..toks[i].start]);
            out.push_str(if unsigned { "CAST(NULL AS UNSIGNED)" } else { "CAST(NULL AS SIGNED)" });
            last = toks[j - 1].end;
            // (A selected call keeps its text as the column's title.)
            let item = depth == 0 && (i == 1 || sym(i - 1, ","));
            if item && matches!(toks.get(j).map(|t| &t.tok), None | Some(Tok::End | Tok::Sym("," | ";"))) {
                out.push_str(&format!(" AS `{}`", sql[toks[i].start..last].replace('`', "``")));
            }
            i = j;
        }
        (last > 0).then(|| out + &sql[last..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_prepare_names_the_columns_of() {
        let of = |q: &str| told(&nadb_sql::parse_script(q).unwrap().remove(0).stmt);
        for q in ["SELECT 1", "(SELECT 1)", "TABLE t", "VALUES ROW(1)", "WITH q AS (SELECT 1) SELECT * FROM q", "SELECT 1 UNION SELECT 2", "SHOW TABLES", "SHOW COLUMNS FROM t", "DESCRIBE t", "SHOW INDEX FROM t", "SHOW DATABASES LIKE 'a%'", "SHOW VARIABLES", "SHOW COLLATION"] {
            assert!(of(q), "{}", q);
        }
        for q in ["INSERT INTO t VALUES (1)", "UPDATE t SET a = 1", "DELETE FROM t", "SET @a = 1", "COMMIT", "EXPLAIN SELECT 1", "SHOW CREATE TABLE t", "SHOW ENGINES", "SHOW PROCESSLIST", "ANALYZE TABLE t", "CHECKSUM TABLE t", "CREATE TABLE t (a INT)"] {
            assert!(!of(q), "{}", q);
        }
    }

    #[test]
    fn a_column_without_a_type_is_a_text_and_keeps_its_name() {
        let j = parse_json(&named_only(vec!["a".into(), "b \"c\"".into()])).unwrap();
        let Some(J::Arr(cols)) = j.get("columns") else { panic!() };
        assert_eq!(cols.iter().map(|c| c.get("name").and_then(|n| n.str()).unwrap()).collect::<Vec<_>>(), ["a", "b \"c\""]);
        assert!(column_types(cols, &rows_of(&j), &[]).iter().all(|t| t.code == 253));
    }
}
