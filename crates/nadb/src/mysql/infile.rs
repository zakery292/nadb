//! LOAD DATA LOCAL lives on the connection. The cluster sees only ordinary
//! inserts in one transaction. The name and file packets never leave here.
use super::*;
use nadb_sql::lexer::Tok;
use nadb_sql::parser::infile::Infile;

mod input;
pub(super) const LOCAL_FILES: u32 = 0x80;

pub(super) fn is_load(sql: &str) -> bool {
    if !matches!(sql.as_bytes().first(), Some(b'L' | b'l' | b'#' | b'/' | b'-')) {
        return false;
    }
    if !contains_ci(sql, "load") {
        return false;
    }
    nadb_sql::lexer::tokenize(sql).is_ok_and(|t| {
        matches!(&t[0].tok, Tok::Word(w) if w.eq_ignore_ascii_case("LOAD"))
            && matches!(&t[1].tok, Tok::Word(w) if w.eq_ignore_ascii_case("DATA"))
    })
}

enum Error {
    Broken,
    Sql(u16, &'static str, String),
    Answer(String),
}
type Result<T> = std::result::Result<T, Error>;

impl Error {
    fn memory() -> Self {
        Self::Sql(1197, "HY000", format!("Multi-statement transaction required more than {} MiB of storage (open transactions of this node together); use smaller rows or fewer concurrent uploads", crate::answer::budget() >> 20))
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Broken
    }
}

impl From<(u16, &'static str, String)> for Error {
    fn from((code, state, msg): (u16, &'static str, String)) -> Self {
        Self::Sql(code, state, msg)
    }
}

impl From<nadb_sql::ParseError> for Error {
    fn from(e: nadb_sql::ParseError) -> Self {
        Self::Sql(1064, "42000", e.to_string())
    }
}

fn literal(bytes: &[u8], charset: &str) -> Result<String> {
    if bytes.is_ascii() {
        return Ok(quote(bytes));
    }
    let invalid = || Error::Sql(1300, "HY000", format!("Invalid {} character string: ''", charset));
    match charset {
        "binary" => (),
        "latin1" => return Ok(quote(bytes.iter().copied().map(nadb_sql::value::latin1_char).collect::<String>().as_bytes())),
        "ascii" => return Err(invalid()),
        _ => {
            let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
            if charset != "utf8mb4" && text.chars().any(|c| c.len_utf8() > 3) {
                return Err(invalid());
            }
        }
    }
    Ok(quote(bytes))
}

fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

struct Plan {
    file: Infile,
    at: u64,
    db: String,
    insert: String,
    // An input field, or an expression from the SET clause.
    values: Vec<Source>,
    // How each input column handles a short row.
    targets: Vec<Target>,
    // Empty for separated fields. Fixed-width files count bytes.
    widths: Vec<usize>,
}

fn width(kind: &nadb_sql::value::Kind) -> Result<usize> {
    use nadb_sql::value::{Charset, Kind};
    let n = match kind {
        Kind::Text { max_chars: Some(n), cs, members: None, .. } => *n as usize * match cs {
            Charset::Latin1 | Charset::Ascii => 1,
            Charset::Ucs2 => 2,
            Charset::Mb3 => 3,
            _ => 4,
        },
        Kind::Bytes { max: Some(n), .. } if *n <= 255 => *n as usize,
        Kind::Int { .. } | Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } | Kind::Year =>
            col_type(Some(&nadb_sql::value::type_name(kind)), &[]).len as usize,
        _ => 0,
    };
    if n == 0 {
        return Err(Error::Sql(1235, "42000", "This column needs a field separator in LOAD DATA".into()));
    }
    Ok(n)
}

enum Target {
    Variable,
    Generated,
    Column(&'static str),
}

fn target(c: &nadb_sql::catalog::ColDef) -> Target {
    use nadb_sql::ast::{Default, Lit};
    use nadb_sql::value::Kind;
    // MySQL consumes the field even for a generated column. A missing
    // field resets the column, keeping its initial NULL bit. An omitted
    // column (absent from the list) still gets its declared default.
    if c.generated.is_some() {
        return Target::Generated;
    }
    if c.auto_increment || c.nullable && matches!(c.default, None | Some(Default::None | Default::Value(Lit::Null))) {
        return Target::Column("NULL");
    }
    Target::Column(match c.kind {
        Kind::Text { .. } | Kind::Bytes { .. } => "''",
        Kind::Date => "'0000-00-00'",
        Kind::DateTime { .. } => "'0000-00-00 00:00:00'",
        Kind::Time { .. } => "'00:00:00'",
        Kind::Json => "'null'",
        _ => "0",
    })
}

enum Source {
    Field(usize),
    Set(Vec<Part>),
}

enum Part {
    Text(String),
    Field(usize),
}

// Bind the variable tokens once. Never substitute inside a string or run
// the result through another round of variable expansion. A SET on an input
// column may itself read the value in that column, e.g. SET s=UPPER(s).
fn assignment(f: &Infile, target: &str, expr: &str, vars: &HashMap<String, String>) -> Result<Source> {
    let tokens = nadb_sql::lexer::tokenize(expr).map_err(|e| Error::Sql(1064, "42000", e.msg))?;
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, token) in tokens.iter().enumerate() {
        let part = match &token.tok {
            Tok::Word(w) if w.starts_with('@') && !w.starts_with("@@") => {
                if let Some(j) = f.columns.iter().rposition(|c| c.eq_ignore_ascii_case(w)) {
                    Part::Field(j)
                } else {
                    Part::Text(put_vars(w, vars).unwrap_or_else(|| "NULL".into()))
                }
            }
            Tok::Word(w) | Tok::Quoted(w) if w.eq_ignore_ascii_case(target)
                && !matches!(tokens[i + 1].tok, Tok::Sym("(" | "."))
                && (i == 0 || tokens[i - 1].tok != Tok::Sym(".")) => {
                let Some(j) = f.columns.iter().rposition(|c| c.eq_ignore_ascii_case(w)) else { continue };
                Part::Field(j)
            }
            _ => continue,
        };
        parts.push(Part::Text(expr[start..token.start].into()));
        parts.push(part);
        start = token.end;
    }
    parts.push(Part::Text(expr[start..].into()));
    Ok(Source::Set(parts))
}

#[derive(Default)]
struct Counts {
    records: u64,
    affected: u64,
    id: u64,
}

impl Conn {
    fn plan_file(&mut self, sql: &str) -> Result<Plan> {
        let Some(mut file) = nadb_sql::Parser::new(sql)?.in_db(&self.db).infile()? else {
            return Err(Error::Sql(1235, "42000", "Server-side LOAD DATA INFILE is not supported; use LOAD DATA LOCAL INFILE".into()));
        };
        if !self.local_files || !nadb_sql::query::LOCAL_INFILE.load(Ordering::Relaxed) {
            return Err(Error::Sql(3948, "42000", "Loading local data is disabled; this must be enabled on both the client and server sides".into()));
        }
        if self.sql.lost_locks() {
            return Err(Error::Sql(1053, "08S01", crate::LOCKS_LOST.into()));
        }
        let read_only = if self.sql.tx.is_some() { self.tx_read_only } else { self.set.next_read_only() };
        if read_only {
            let (code, state, msg) = crate::settings::READ_ONLY;
            return Err(Error::Sql(code, state, msg.into()));
        }
        if !matches!(file.charset.as_str(), "utf8mb4" | "utf8mb3" | "utf8" | "ascii" | "binary" | "latin1") {
            return Err(Error::Sql(1115, "42000", format!("Unknown character set: '{}'", file.charset)));
        }
        let current = self.db.clone();
        let (schema, table) = file.table.split_once('.').unwrap_or((&current, &file.table));
        if schema.is_empty() {
            return Err(Error::Sql(1046, "3D000", "No database selected".into()));
        }
        let full = format!("{}.{}", schema, table);
        let db = if self.db.is_empty() { "main".into() } else { self.db.clone() };
        // Wait for the catalog, and bind every page to this look. A schema
        // change can refuse the import, never change the meaning of a field.
        let at = self.tables_at()?;
        let behind = || Error::Sql(1205, "HY000", typed::BEHIND.into());
        let (_, home) = crate::direct::HOME.get().ok_or_else(behind)?;
        crate::server::DEFINED.fetch_max(at, Ordering::AcqRel);
        let (_, cat) = home.catalog().filter(|_| home.applied() >= at).ok_or_else(behind)?;
        // Use the view's columns for input only. Keep the view name on
        // the INSERT so its rights, checks and mapping run as usual.
        let def = if self.temps.has(&full) {
            self.temps.table(&full)
        } else {
            cat.get(&full).or_else(|| cat.views.get(&full).map(|v| &v.def))
        }.cloned();
        if let Some(t) = &def {
            if file.columns.is_empty() {
                file.columns.extend(t.shown().iter().map(|c| c.name.clone()));
            }
        }
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut dry = Vec::new();
        // With a repeated input column MySQL keeps the last field.
        let mut last = HashMap::new();
        for (i, name) in file.columns.iter().enumerate() {
            last.insert(name.to_ascii_lowercase(), i);
        }
        for (name, _) in &file.set {
            last.remove(&name.to_ascii_lowercase());
        }
        for (i, name) in file.columns.iter().enumerate() {
            if !name.starts_with('@') && last.get(&name.to_ascii_lowercase()) == Some(&i) {
                names.push(name);
                values.push(Source::Field(i));
                dry.push("NULL");
            }
        }
        for (name, expr) in &file.set {
            names.push(name);
            values.push(assignment(&file, name, expr, &self.vars)?);
            dry.push(expr.as_str());
        }
        let op = if file.replace { "REPLACE" } else { "INSERT IGNORE" };
        let cols = names.iter().map(|n| ident(n)).collect::<Vec<_>>().join(",");
        let insert = format!("{} INTO {}.{} ({}) VALUES ", op, ident(schema), ident(table), cols);
        let dry = dry.join(",");
        let parsed = nadb_sql::parse_in(&format!("{}({})", insert, dry), &db)?;
        if parsed.len() != 1 || !matches!(parsed[0].stmt, nadb_sql::ast::Stmt::Insert(_)) {
            return Err(Error::Sql(1064, "42000", "Invalid LOAD DATA SET clause".into()));
        }
        // Before sending 0xfb, even for an empty file. Each insert will be
        // checked again, including the row policy, where it runs.
        if !self.open_login {
            let acl = self.read_accounts(&mut Vec::new()).map_err(|e| Error::Sql(1105, "HY000", e))?;
            self.still(&acl).map_err(|(c, m)| Error::Sql(c, "28000", m))?;
            nadb_sql::access::check(&parsed[0].stmt, &cat, &acl, &self.session(), &self.my_access(&acl))
                .map_err(|e| Error::Sql(e.code, "42000", e.text))?;
        }
        let t = def.ok_or_else(|| Error::Sql(1146, "42S02", format!("Table '{}' doesn't exist", full)))?;
        let mut seen = std::collections::HashSet::new();
        for name in names {
            let i = t.column(name).ok_or_else(|| Error::Sql(1054, "42S22", format!("Unknown column '{}' in 'field list'", name)))?;
            if !seen.insert(i) {
                return Err(Error::Sql(1110, "42000", format!("Column '{}' specified twice", name)));
            }
        }
        self.wrote_accounts |= schema.eq_ignore_ascii_case(crate::auth::SYSTEM_DB);
        let fixed = file.field.is_empty() && file.enclosure.is_none();
        let mut widths = Vec::new();
        let mut targets = Vec::with_capacity(file.columns.len());
        for name in &file.columns {
            if name.starts_with('@') {
                if fixed {
                    return Err(Error::Sql(1409, "HY000", "Can't load value from file with fixed size rows to variable".into()));
                }
                targets.push(Target::Variable);
            } else {
                let i = t.column(name).ok_or_else(|| Error::Sql(1054, "42S22", format!("Unknown column '{}' in 'field list'", name)))?;
                targets.push(target(&t.columns[i]));
                if fixed {
                    widths.push(width(&t.columns[i].kind)?);
                }
            }
        }
        Ok(Plan { file, at, db, insert, values, targets, widths })
    }

    fn file_page(&mut self, plan: &Plan, sql: &str, counts: &mut Counts) -> Result<()> {
        crate::look::begin();
        self.sql.typed_at = Some(plan.at);
        self.sql.who = self.of_me(false);
        let ans = self.run_checked(&plan.db, sql, None);
        self.sql.who.clear();
        self.sql.typed_at = None;
        let Some(j) = parse_json(&ans).filter(|j| j.get("ok") == Some(&J::Bool(true))) else {
            self.lost_tx(&ans);
            if crate::field(&ans, "error") == Some(crate::server::MOVED) {
                return Err(Error::Sql(1205, "HY000", "Table definitions changed during LOAD DATA; try again".into()));
            }
            return Err(Error::Answer(ans));
        };
        self.hear_json(&j);
        if let Some(bytes) = j.get("transaction_bytes") {
            return Err(Error::Answer(crate::server::entry_too_large(bytes.u64() as usize)));
        }
        counts.affected += j.get("affected").map_or(0, J::u64);
        if counts.id == 0 {
            counts.id = j.get("last_insert_id").map_or(0, J::u64);
            if counts.id != 0 {
                self.insert_id_used();
            }
        }
        Ok(())
    }

    fn read_file(&mut self, plan: &Plan, input: &mut input::Input) -> Result<Counts> {
        let f = &plan.file;
        self.io.put(&[&[0xfb], f.path.as_bytes()].concat());
        self.io.flush()?;
        input.skip(&mut self.io, f, &plan.widths)?;
        let strict = f.replace && !self.set.lax();
        let mut counts = Counts::default();
        let mut sql = plan.insert.clone();
        let mut vars = HashMap::new();
        while let Some(row) = input.row(&mut self.io, f, &plan.widths)? {
            counts.records += 1;
            let mut fields = Vec::with_capacity(f.columns.len());
            for (i, target) in plan.targets.iter().enumerate() {
                let value = match row.get(i) {
                    None if matches!(target, Target::Variable) => "NULL".into(),
                    None => {
                        let message = format!("Row {} doesn't contain data for all columns", counts.records);
                        if strict {
                            return Err(Error::Sql(1261, "01000", message));
                        }
                        self.warned.add(Level::Warning, 1261, message);
                        match target {
                            Target::Column(reset) => (*reset).into(),
                            _ => "DEFAULT".into(),
                        }
                    }
                    Some(_) if matches!(target, Target::Generated) => "DEFAULT".into(),
                    Some(None) => "NULL".into(),
                    Some(Some(bytes)) => literal(bytes, &f.charset)?,
                };
                fields.push(value);
            }
            if row.len() > f.columns.len() {
                let message = format!("Row {} was truncated; it contained more data than there were input columns", counts.records);
                if strict {
                    return Err(Error::Sql(1262, "01000", message));
                }
                self.warned.add(Level::Warning, 1262, message);
            }
            drop(row);
            if sql.len() != plan.insert.len() {
                sql.push(',');
            }
            sql.push('(');
            for (i, from) in plan.values.iter().enumerate() {
                if i != 0 {
                    sql.push(',');
                }
                match from {
                    Source::Field(j) => sql.push_str(&fields[*j]),
                    Source::Set(parts) => {
                        for part in parts {
                            let text = match part {
                                Part::Text(s) => s,
                                Part::Field(j) => &fields[*j],
                            };
                            if sql.len() + text.len() > crate::answer::budget() {
                                return Err(Error::memory());
                            }
                            sql.push_str(text);
                        }
                    }
                }
            }
            for (name, value) in f.columns.iter().zip(fields) {
                if name.starts_with('@') {
                    vars.insert(name.to_ascii_lowercase(), value);
                }
            }
            sql.push(')');
            let held = vars.values().map(String::capacity).sum::<usize>();
            // Work units only. No commit between pages.
            if sql.len() >= 256 * 1024 || counts.records % 512 == 0 {
                input.check()?;
                input.keep(held + sql.capacity())?;
                self.file_page(plan, &sql, &mut counts)?;
                // Avoid holding an unusually large page while waiting for
                // the next packet, after the row has been charged as writes.
                if sql.capacity() > 512 * 1024 {
                    sql = plan.insert.clone();
                } else {
                    sql.truncate(plan.insert.len());
                }
            }
            input.keep(held + sql.capacity())?;
        }
        input.check()?;
        if sql.len() > plan.insert.len() {
            self.file_page(plan, &sql, &mut counts)?;
            input.check()?;
        }
        if !vars.is_empty() {
            let old = self.vars.clone();
            self.vars.extend(vars);
            if let Err(msg) = self.hold_vars() {
                self.vars = old;
                let _ = self.hold_vars();
                return Err(Error::Sql(1105, "HY000", msg));
            }
        }
        Ok(counts)
    }

    fn file_control(&mut self, db: &str, text: &str) -> Result<()> {
        crate::look::begin();
        let ans = self.sql.run(db, text);
        if !ans.starts_with("{\"ok\":true") {
            self.lost_tx(&ans);
            return Err(Error::Answer(ans));
        }
        Ok(())
    }

    fn import_file(&mut self, sql: &str) -> Result<()> {
        let plan = self.plan_file(sql)?;
        let own = self.autocommit && self.sql.tx.is_none();
        if self.sql.tx.is_none() {
            self.begin_tx(false, false, false);
        }
        let mark = format!("nadb_load_{:016x}", new_tx_id(self.id));
        if !own {
            self.file_control(&plan.db, &format!("SAVEPOINT {}", mark))?;
        }
        let mut input = input::Input::new(self.process.stopper());
        let mut result = self.read_file(&plan, &mut input);
        input.release();
        crate::look::begin();
        // A KILL of the upload must not cancel its rollback. Keep any
        // transaction error here until the last packet sets the reply number.
        let key = self.sql.key.take();
        let cleanup = if self.sql.tx.is_none() {
            // file_page already returned the loss of the transaction.
            Ok(())
        } else if own {
            self.finish_tx(if result.is_ok() { "COMMIT" } else { "ROLLBACK" }).map_err(Error::Answer)
        } else {
            let undo = if result.is_err() { self.file_control(&plan.db, &format!("ROLLBACK TO SAVEPOINT {}", mark)) } else { Ok(()) };
            undo.and_then(|_| self.file_control(&plan.db, &format!("RELEASE SAVEPOINT {}", mark))).map_err(|_| {
                // Even a successful fallback rollback discards the caller's
                // earlier writes. Report the loss now, before a later COMMIT
                // can succeed with no transaction open.
                if self.sql.tx.is_some() {
                    let _ = self.finish_tx("ROLLBACK");
                }
                Error::Sql(1213, "40001", "LOAD DATA could not restore its savepoint. The whole transaction was abandoned. Retry the transaction".into())
            })
        };
        self.sql.key = key;
        if let Err(e) = cleanup {
            if !matches!(result, Err(Error::Broken)) {
                result = Err(e);
            }
        }
        // Drop the buffers and release the writes before draining a rejected
        // upload. If framing is lost, do not interpret any bytes as commands.
        if matches!(result, Err(Error::Broken)) {
            return Err(Error::Broken);
        }
        input.drain(&mut self.io)?;
        let c = result?;
        if c.id > 0 {
            self.last_insert_id = c.id;
        }
        let info = format!("Records: {}  Deleted: {}  Skipped: {}  Warnings: {}", c.records, c.affected.saturating_sub(c.records), c.records.saturating_sub(c.affected), self.warned.n);
        // MySQL 9.7.4 updates LAST_INSERT_ID(), but sends zero in
        // the LOAD DATA OK packet even for an auto-increment column.
        self.ok(c.affected, 0, false, &info);
        Ok(())
    }

    pub(super) fn local_file(&mut self, sql: &str) {
        if !self.still_in(true, true) {
            return;
        }
        self.error_state = None;
        self.warned_before = (self.warned.n, self.warned.errors);
        self.warned = Warned::default();
        self.sql.due = None;
        self.sql.stream = false;
        let (text, token) = match crate::rowsec::take_hint(sql) {
            Ok(x) => x,
            Err(e) => return self.err(1064, "42000", &e),
        };
        self.process.runs("Query", &self.db, &text);
        if token.is_some() && self.open_login {
            return self.err(1227, "42000", NO_ACCOUNT);
        }
        let old = std::mem::replace(&mut self.token_here, token);
        // Only the file transfer has a read timeout. A silent client
        // between packets must not keep an open transaction indefinitely.
        let timeout = Duration::from_secs(nadb_sql::query::NET_READ_TIMEOUT);
        let result = match self.io.w.sock().set_read_timeout(Some(timeout)) {
            Ok(()) => self.import_file(&text),
            Err(_) => Err(Error::Broken),
        };
        self.closing |= self.io.w.sock().set_read_timeout(None).is_err();
        self.token_here = old;
        match result {
            Ok(()) => (),
            Err(Error::Broken) => self.closing = true,
            Err(Error::Sql(code, state, msg)) => self.err(code, state, &msg),
            Err(Error::Answer(ans)) => {
                self.answer(&ans, false, false, false);
            }
        }
    }
}
