//! What `SET` changes on a connection of the MySQL port, and is done:
//! autocommit, foreign_key_checks, sql_mode, time_zone and whether its
//! transactions may write. Other settings are passed over, as before.

use nadb_sql::tz::NAMED;
use nadb_sql::lexer::{tokenize, Tok};
use nadb_sql::rare::Rare;
use nadb_sql::session as rules;
use nadb_sql::session::Isolation;
use nadb_sql::value::Value;

/// The settings kept beside autocommit and foreign_key_checks.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub sql_mode: Option<String>,
    /// Name ("" is SYSTEM, which is UTC) and minutes east.
    pub time_zone: (String, i32),
    pub read_only: bool,
    /// SET TRANSACTION READ ONLY | WRITE: of the next transaction only.
    pub next: Option<bool>,
    pub isolation: Isolation,
    pub next_isolation: Option<Isolation>,
    /// The bits of block_encryption_mode in `Session::modes`.
    pub cipher: u8,
    /// SET timestamp, in microseconds; 0: the time it is.
    pub stamp: u64,
    /// group_concat_max_len; 0: the default.
    pub concat_max: u64,
    /// sql_notes = 0.
    pub no_notes: bool,
    pub errors_kept: Option<u64>,
    /// sql_select_limit, sql_safe_updates.
    pub select_limit: Option<u64>,
    pub safe_updates: bool,
    /// max_execution_time, in milliseconds; 0: none.
    pub exec_max: u64,
    pub explain: crate::plan_format::Format,
    pub rare: Rare,
    /// nadb_differences; None: as the node is set.
    pub differences: Option<crate::differences::Ways>,
}

impl Settings {
    /// Words for the frame of every statement: what decides its answer.
    pub fn frame(&self) -> String {
        let modes = self.modes();
        let mut o = String::new();
        if self.time_zone.1 == NAMED {
            o += &format!(" tn:{}", crate::server::hex(self.time_zone.0.as_bytes()));
        } else if self.time_zone.1 != 0 {
            o += &format!(" tz:{}", self.time_zone.1);
        }
        if modes != 0 {
            o += &format!(" mode:{}", modes);
        }
        if self.isolation != Isolation::default() {
            o += &format!(" iso:{}", self.isolation as u8);
        }
        if self.stamp != 0 {
            o += &format!(" ts:{}", self.stamp);
        }
        if self.concat_max != 0 {
            o += &format!(" gc:{}", self.concat_max);
        }
        if let Some(n) = self.select_limit {
            o += &format!(" sl:{}", n);
        }
        if self.safe_updates {
            o += " safe";
        }
        if self.lax() {
            o += " lax";
        }
        if self.exec_max != 0 {
            o += &format!(" mx:{}", self.exec_max);
        }
        if let Some(w) = self.rare.word() {
            o += &format!(" rare:{}", w);
        }
        o
    }
    /// A mode without STRICT_TRANS_TABLES or STRICT_ALL_TABLES.
    pub fn lax(&self) -> bool {
        self.sql_mode.as_deref().is_some_and(|m| !m.split(',').any(|w| matches!(w, "STRICT_TRANS_TABLES" | "STRICT_ALL_TABLES")))
    }
    pub fn modes(&self) -> u8 {
        self.sql_mode.as_deref().map_or(0, rules::mode_bits) | self.cipher
    }
    /// May the transaction about to begin not write?
    pub fn next_read_only(&self) -> bool {
        self.next.unwrap_or(self.read_only)
    }
    pub fn fill(&self, s: &mut nadb_sql::exec::Session) {
        s.modes = self.modes();
        s.sql_mode = self.sql_mode.clone();
        s.lax = self.lax();
        (s.time_zone, s.offset) = self.time_zone.clone();
        s.read_only = self.read_only;
        s.isolation = self.isolation;
        s.stamp = self.stamp;
        s.explain_format = Some(self.explain.name());
        s.rare = self.rare;
        (s.select_limit, s.safe_updates) = (self.select_limit, self.safe_updates);
        (s.concat_max, s.no_notes, s.errors_kept, s.exec_max) = (self.concat_max, self.no_notes, self.errors_kept, self.exec_max);
    }
}

/// The number of the collation a connection gets by SET NAMES.
fn connection(charset: &str, collation: Option<&str>) -> Result<u16, (u16, &'static str, String)> {
    use nadb_sql::value;
    let usual = nadb_sql::catalog::default_collation(charset);
    let c = match collation.filter(|c| *c != "default") {
        None if charset == "default" => return Ok(0),
        None => usual.as_str(),
        Some(c) => c,
    };
    let c = c.strip_prefix("utf8_").map_or(c.to_string(), |x| format!("utf8mb3_{}", x));
    if charset != "default" {
        value::charset_pair(Some(charset), Some(&c)).map_err(|e| if e.starts_with("COLLATION") { (1253, "42000", e) } else if e.starts_with("Unknown character") { (1115, "42000", e) } else if e.starts_with("Unknown") { (1273, "HY000", e) } else { (1235, "42000", e) })?;
    } else if !value::known_collation(&c) {
        return Err((1273, "HY000", format!("Unknown collation: '{}'", c)));
    }
    nadb_sql::rare::connection(&c).map(|n| if n == 255 { 0 } else { n }).ok_or_else(|| (1235, "42000", format!("collation {} of a connection is not supported yet", c)))
}

/// Sets one of `Rare`.
pub fn set_rare(r: &mut Rare, name: &str, n: u64) {
    match name {
        "lc_time_names" => r.locale = n as u8,
        "names" => r.names = n as u16,
        "default_week_format" => r.week = n as u8,
        "div_precision_increment" => r.div = (n != 4).then_some(n as u8),
        "innodb_lock_wait_timeout" => r.row_wait = (n != 50).then_some(n as u32),
        "lock_wait_timeout" => r.table_wait = (n != 31_536_000).then_some(n as u32),
        "wait_timeout" => r.idle = (n != 28_800).then_some(n as u32),
        "cte_max_recursion_depth" => r.depth = (n != 1000).then_some(n as u32),
        _ => r.insert_id = n,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    LocalInfile(bool),
    Autocommit(bool),
    ForeignKeys(bool),
    Explain(crate::plan_format::Format),
    SqlMode(String),
    Cipher(u8),
    TimeZone(String, i32),
    ConcatMax(u64),
    SelectLimit(u64),
    SafeUpdates(bool),
    /// max_execution_time, in milliseconds.
    ExecMax(u64),
    /// One of `Rare`, by its name.
    Rare(&'static str, u64),
    Stamp(u64),
    Notes(bool),
    Differences(Option<crate::differences::Ways>),
    ErrorsKept(u64),
    /// A value was taken for the nearest that can be.
    Adjusted(&'static str, String),
    /// Of the session, or of the next transaction only.
    ReadOnly { next: bool, on: bool },
    Isolation { next: bool, level: Isolation },
}

/// Settings that would change answers, and do not: only their default is
/// taken.
const UNCHANGING: &[(&str, &str)] = &[
    ("last_insert_id", "0"),
    ("auto_increment_increment", "1"),
    ("auto_increment_offset", "1"),
    ("sql_auto_is_null", "0"),
    ("max_sp_recursion_depth", "0"),
];

/// Those of `Rare` that are a number: the most, and the usual.
const RARE: &[(&str, u64, u64)] = &[("innodb_lock_wait_timeout", 1 << 30, 50), ("lock_wait_timeout", 31_536_000, 31_536_000), ("wait_timeout", 31_536_000, 28_800), ("insert_id", u64::MAX, 0), ("default_week_format", 7, 0), ("div_precision_increment", 30, 4), ("cte_max_recursion_depth", 0xffff_ffff, 1000)];

/// An error as the port answers it.
pub type Refused = (u16, &'static str, String);

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    None,
    Session,
    Global,
}

/// The settings a SET statement changes, in order. `value` works out the
/// text of an expression. Nothing is changed when one of them is refused.
pub fn changes(sql: &str, value: &mut dyn FnMut(&str) -> Result<Value, String>) -> Result<Vec<Change>, Refused> {
    let syntax = |e: String| (1064, "42000", e);
    let toks = tokenize(sql).map_err(|e| syntax(e.msg))?;
    let mut parts: Vec<Vec<usize>> = vec![Vec::new()];
    let mut depth = 0;
    for (i, t) in toks.iter().enumerate().skip(1) {
        match &t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            Tok::Sym(",") if depth == 0 => {
                parts.push(Vec::new());
                continue;
            }
            Tok::Sym(";") | Tok::End if depth == 0 => break,
            _ => {}
        }
        parts.last_mut().unwrap().push(i);
    }
    let word = |i: Option<&usize>| match i.map(|&i| &toks[i].tok) {
        Some(Tok::Word(w)) => w.to_ascii_uppercase(),
        _ => String::new(),
    };
    let mut out = Vec::new();
    let mut transaction = None; // SET TRANSACTION a, b: the scope of both
    for p in &parts {
        let mut p = &p[..];
        let mut scope = match word(p.first()).as_str() {
            "SESSION" | "LOCAL" => Scope::Session,
            "GLOBAL" | "PERSIST" | "PERSIST_ONLY" => Scope::Global,
            _ => Scope::None,
        };
        if scope != Scope::None {
            p = &p[1..];
        }
        if word(p.first()) == "TRANSACTION" {
            transaction = Some(scope);
            p = &p[1..];
        }
        if let Some(scope) = transaction {
            if word(p.first()) == "READ" {
                let on = word(p.get(1)) == "ONLY";
                if !on && word(p.get(1)) != "WRITE" || p.len() > 2 {
                    return Err(syntax("SET TRANSACTION takes READ ONLY or READ WRITE".into()));
                }
                if scope == Scope::Global {
                    global("transaction_read_only", on)?;
                } else {
                    out.push(Change::ReadOnly { next: scope == Scope::None, on });
                }
            }
            if word(p.first()) == "ISOLATION" {
                let words: Vec<String> = p[1..].iter().map(|i| word(Some(i))).collect();
                let level = words.split_first().filter(|(l, _)| *l == "LEVEL").and_then(|(_, w)| Isolation::ALL.into_iter().find(|i| i.name() == w.join("-")));
                let Some(level) = level else { return Err(syntax("SET TRANSACTION ISOLATION LEVEL takes READ UNCOMMITTED, READ COMMITTED, REPEATABLE READ or SERIALIZABLE".into())) };
                if scope == Scope::Global {
                    global("transaction_isolation", level != Isolation::default())?;
                } else {
                    out.push(Change::Isolation { next: scope == Scope::None, level });
                }
            }
            continue;
        }
        // SET NAMES x, SET CHARACTER SET x: nadb speaks UTF-8 only.
        let set = match (word(p.first()).as_str(), word(p.get(1)).as_str()) {
            ("NAMES" | "CHARSET", _) => p.get(1),
            ("CHARACTER", "SET") => p.get(2),
            _ => None,
        };
        if let Some(&i) = set {
            if let Tok::Word(c) | Tok::Quoted(c) | Tok::Str(c) = &toks[i].tok {
                let c = c.to_ascii_lowercase();
                match c.as_str() {
                    // (SET CHARACTER SET: the connection's is the database's.)
                    _ if set == p.get(2) && matches!(c.as_str(), "utf8" | "utf8mb3" | "utf8mb4" | "binary" | "ascii" | "default") => out.push(Change::Rare("names", 0)),
                    "utf8" | "utf8mb3" | "utf8mb4" | "binary" | "ascii" | "default" => {
                        let given = (word(p.get(2)) == "COLLATE").then(|| p.get(3)).flatten().map(|&i| match &toks[i].tok {
                            Tok::Word(c) | Tok::Quoted(c) | Tok::Str(c) => c.to_ascii_lowercase(),
                            _ => String::new(),
                        });
                        out.push(Change::Rare("names", connection(&c, given.as_deref())?.into()));
                    }
                    c if nadb_sql::value::known_charset(c) => return Err((1235, "42000", format!("SET NAMES {} is not supported yet: connect with utf8mb4", c))),
                    _ => return Err((1115, "42000", format!("Unknown character set: '{}'", c))),
                }
            }
            continue;
        }
        let mut name = word(p.first()).to_ascii_lowercase();
        if let Some(n) = name.strip_prefix("@@") {
            let (s, n) = n.split_once('.').unwrap_or(("next", n));
            scope = match s {
                "global" | "persist" | "persist_only" => Scope::Global,
                "next" => Scope::None,
                _ => Scope::Session,
            };
            // (@@transaction_read_only = ...: the next transaction only.)
            if s == "next" && matches!(n, "transaction_read_only" | "tx_read_only") {
                name = "next".into();
            } else if s == "next" && matches!(n, "transaction_isolation" | "tx_isolation") {
                name = "next_isolation".into();
            } else {
                name = n.to_string();
            }
        }
        let unchanging = UNCHANGING.iter().find(|(n, _)| *n == name);
        let rare = RARE.iter().find(|(n, ..)| *n == name && (name != "wait_timeout" || scope != Scope::Global));
        if unchanging.is_none() && rare.is_none() && !matches!(name.as_str(), "local_infile" | "nadb_differences" | "event_scheduler" | "secure_file_priv" | "collation_connection" | "character_set_connection" | "lc_time_names" | "explain_format" | "timestamp" | "autocommit" | "foreign_key_checks" | "sql_mode" | "time_zone" | "block_encryption_mode" | "group_concat_max_len" | "sql_select_limit" | "sql_safe_updates" | "sql_notes" | "max_error_count" | "max_execution_time" | "transaction_read_only" | "tx_read_only" | "next" | "transaction_isolation" | "tx_isolation" | "next_isolation") {
            continue;
        }
        if p.len() < 3 || !matches!(toks[p[1]].tok, Tok::Sym("=" | ":=")) {
            return Err(syntax(format!("SET {} needs a value", name)));
        }
        let shown = match name.as_str() {
            "next" => "transaction_read_only".to_string(),
            "next_isolation" => "transaction_isolation".to_string(),
            n => n.to_string(),
        };
        if name == "secure_file_priv" {
            return Err((1238, "HY000", "Variable 'secure_file_priv' is a read only variable".into()));
        }
        let bad = |v: &str| (1231, "42000", format!("Variable '{}' can't be set to the value of '{}'", shown, v));
        // The value: a word, or an expression.
        let mut text = &sql[toks[p[2]].start..toks[p[p.len() - 1]].end];
        let default = p.len() == 3 && word(p.get(2)) == "DEFAULT";
        let v = match &toks[p[2]].tok {
            _ if default => Value::Null,
            Tok::Word(w) if p.len() == 3 && !w.starts_with('@') && !w.eq_ignore_ascii_case("NULL") => Value::Text(w.clone()),
            // ("x" in the mode ANSI_QUOTES)
            Tok::Quoted(w) if p.len() == 3 => Value::Text(w.clone()),
            _ => {
                // (SELECT expression): without the SELECT.
                if p.len() > 5 && matches!(toks[p[2]].tok, Tok::Sym("(")) && word(p.get(3)) == "SELECT" && !p.iter().any(|&i| matches!(&toks[i].tok, Tok::Word(w) if w.eq_ignore_ascii_case("FROM"))) {
                    text = &sql[toks[p[4]].start..toks[p[p.len() - 2]].end];
                }
                value(text).map_err(|e| (1231, "42000", format!("Variable '{}' can't be set: {}", shown, e)))?
            }
        };
        if let Some((n, usual)) = unchanging {
            let off = *usual == "0" && matches!(&v, Value::Text(t) if t.eq_ignore_ascii_case("OFF") || t.eq_ignore_ascii_case("FALSE"));
            if !default && !off && !v.to_text().is_some_and(|t| t.eq_ignore_ascii_case(usual)) {
                return Err((1235, "42000", format!("SET {} is not supported yet", n)));
            }
            continue;
        }
        let shown_value = v.to_text().unwrap_or_else(|| "NULL".into());
        let counts = match name.as_str() {
            "group_concat_max_len" => Some(("group_concat_max_len", 4, u64::MAX, rules::CONCAT_MAX)),
            "sql_select_limit" => Some(("sql_select_limit", 0, u64::MAX, u64::MAX)),
            "max_error_count" => Some(("max_error_count", 0, 65_535, crate::warnings::SHOWN)),
            "max_execution_time" => Some(("max_execution_time", 0, u64::MAX, 0)),
            _ => rare.map(|(n, most, usual)| (*n, u64::from(n.ends_with("wait_timeout")), *most, *usual)),
        };
        if v.is_null() && !default && counts.is_none() {
            return Err(bad("NULL"));
        }
        let on = || match (&v, shown_value.to_ascii_uppercase().as_str()) {
            (Value::Int(1) | Value::UInt(1), _) | (Value::Text(_), "ON" | "TRUE") => Ok(true),
            (Value::Int(0) | Value::UInt(0), _) | (Value::Text(_), "OFF" | "FALSE") => Ok(false),
            _ => Err(bad(&shown_value)),
        };
        let change = match name.as_str() {
            "local_infile" => {
                if scope != Scope::Global {
                    return Err((1229, "HY000", "Variable 'local_infile' is a GLOBAL variable and should be set with SET GLOBAL".into()));
                }
                out.push(Change::LocalInfile(!default && on()?));
                continue;
            }
            // (Who sets it OFF would count on it: docs/22-events.md.)
            "event_scheduler" => {
                if scope != Scope::Global {
                    return Err((1229, "HY000", "Variable 'event_scheduler' is a GLOBAL variable and should be set with SET GLOBAL".into()));
                }
                if !default && !on()? {
                    return Err((1235, "42000", "SET GLOBAL event_scheduler = OFF is not supported: events always run. To stop one: ALTER EVENT name DISABLE".into()));
                }
                continue;
            }
            _ if counts.is_some() => {
                let (n, least, most, usual) = counts.unwrap();
                let asked = match &v {
                    _ if default => usual as i128,
                    Value::Int(i) => *i as i128,
                    Value::UInt(u) => *u as i128,
                    Value::Dec(d, 0) => *d,
                    _ => return Err((1232, "42000", format!("Incorrect argument type to variable '{}'", n))),
                };
                // (A number past an unsigned BIGINT is no number to it.)
                if (n == "max_execution_time" || n.ends_with("lock_wait_timeout")) && asked > u64::MAX as i128 {
                    return Err((1232, "42000", format!("Incorrect argument type to variable '{}'", n)));
                }
                let taken = asked.clamp(least as i128, most as i128) as u64;
                if n == "max_error_count" && taken > crate::warnings::SHOWN {
                    return Err((1235, "42000", format!("max_error_count over {} is not supported yet", crate::warnings::SHOWN)));
                }
                if taken as i128 != asked && scope != Scope::Global {
                    out.push(Change::Adjusted(n, shown_value.clone()));
                }
                match n {
                    "max_error_count" => Change::ErrorsKept(taken),
                    "sql_select_limit" => Change::SelectLimit(taken),
                    "max_execution_time" => Change::ExecMax(taken),
                    _ if rare.is_some() => Change::Rare(n, taken),
                    _ => Change::ConcatMax(taken),
                }
            }
            "timestamp" => {
                let secs = match &v {
                    _ if default => 0.0,
                    Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_) => v.as_f64().unwrap_or(0.0),
                    _ => return Err((1232, "42000", "Incorrect argument type to variable 'timestamp'".into())),
                };
                if secs < 0.0 && scope != Scope::Global {
                    out.push(Change::Adjusted("timestamp", shown_value.clone()));
                }
                let secs = secs.max(0.0);
                // (MySQL's last: the end of the year 3000.)
                if !(0.0..32_536_771_200.0).contains(&secs) {
                    return Err(bad(&shown_value));
                }
                Change::Stamp((secs * 1e6).round() as u64)
            }
            "nadb_differences" => Change::Differences(if default { None } else { Some(crate::differences::read(&shown_value).map_err(|e| (1231, "42000", format!("Variable 'nadb_differences' can't be set: {}", e)))?) }),
            "explain_format" => Change::Explain(if default { Default::default() } else { crate::plan_format::Format::setting(&v).ok_or_else(|| bad(&shown_value))? }),
            "lc_time_names" => Change::Rare("lc_time_names", if default { 0 } else { nadb_sql::rare::locale(&v).map_err(|e| (1649, "HY000", e))?.into() }),
            "collation_connection" => Change::Rare("names", if default { 0 } else { connection("default", Some(&shown_value.to_ascii_lowercase()))?.into() }),
            "character_set_connection" => Change::Rare("names", if default { 0 } else { connection(&shown_value.to_ascii_lowercase(), None)?.into() }),
            "sql_safe_updates" => Change::SafeUpdates(if default { false } else { on()? }),
            "sql_notes" => Change::Notes(if default { true } else { on()? }),
            "autocommit" => Change::Autocommit(if default { true } else { on()? }),
            "foreign_key_checks" => Change::ForeignKeys(if default { true } else { on()? }),
            "transaction_read_only" | "tx_read_only" | "next" => Change::ReadOnly { next: name == "next", on: if default { false } else { on()? } },
            "transaction_isolation" | "tx_isolation" | "next_isolation" => {
                Change::Isolation { next: name == "next_isolation", level: if default { Isolation::default() } else { Isolation::read(&shown_value).ok_or_else(|| bad(&shown_value))? } }
            }
            "block_encryption_mode" => Change::Cipher(rules::cipher_bits(if default { nadb_sql::aes::MODES[0] } else { &shown_value }).map_err(|e| if e.contains("not supported") { (1235, "42000", e) } else { (1231, "42000", e) })?),
            "sql_mode" => {
                if !matches!(v, Value::Text(_)) && !default {
                    return Err((1235, "42000", "sql_mode as a number is not supported: write the names".into()));
                }
                Change::SqlMode(rules::sql_mode(if default { rules::DEFAULT_SQL_MODE } else { &shown_value }).map_err(|e| if e.contains("not supported") { (1235, "42000", e) } else { (1231, "42000", e) })?)
            }
            _ => {
                if !matches!(v, Value::Text(_)) && !default {
                    return Err((1232, "42000", "Incorrect argument type to variable 'time_zone'".into()));
                }
                let zone = if default { "SYSTEM" } else { &shown_value };
                // (A name: whether there is one is seen by who sets it.)
                let (n, off) = match rules::time_zone(zone) {
                    Err(_) if zone.starts_with(|c: char| c.is_ascii_alphabetic()) => (zone.to_string(), NAMED),
                    z => z.map_err(|e| (1298, "HY000", e))?,
                };
                Change::TimeZone(n, off)
            }
        };
        if scope == Scope::Global {
            // Every node starts with the defaults: to set one to that is
            // done already, anything else would be forgotten.
            let is_default = match &change {
                Change::LocalInfile(_) => unreachable!(),
                Change::Autocommit(on) | Change::ForeignKeys(on) => *on,
                Change::ReadOnly { on, .. } => !on,
                Change::Isolation { level, .. } => *level == Isolation::default(),
                Change::Explain(f) => *f == Default::default(),
                Change::SqlMode(m) => m == rules::DEFAULT_SQL_MODE,
                Change::TimeZone(_, off) => *off == 0,
                Change::Cipher(m) => *m == 0,
                Change::ConcatMax(n) => *n == rules::CONCAT_MAX,
                Change::ExecMax(n) => *n == 0,
                Change::Notes(on) => *on,
                Change::Differences(_) => false,
                Change::Rare("insert_id", _) => return Err((1228, "HY000", "Variable 'insert_id' is a SESSION variable and can't be used with SET GLOBAL".into())),
                Change::Rare(n, v) => *v == RARE.iter().find(|(x, ..)| x == n).map_or(0, |x| x.2),
                Change::SelectLimit(n) => *n == u64::MAX,
                Change::SafeUpdates(on) => !on,
                Change::Stamp(_) => return Err((1228, "HY000", "Variable 'timestamp' is a SESSION variable and can't be used with SET GLOBAL".into())),
                Change::ErrorsKept(n) => *n == crate::warnings::SHOWN,
                Change::Adjusted(..) => true,
            };
            global(&shown, !is_default)?;
            continue;
        }
        out.push(change);
    }
    Ok(out)
}

fn global(name: &str, changes: bool) -> Result<(), Refused> {
    if changes {
        return Err((1235, "42000", format!("SET GLOBAL {} is not supported yet: set it on each connection", name)));
    }
    Ok(())
}

/// What START TRANSACTION says of writing: READ ONLY, READ WRITE, neither.
pub fn begins(sql: &str) -> Result<Option<bool>, String> {
    let toks = tokenize(sql).map_err(|e| e.msg)?;
    let words: Vec<String> = toks
        .iter()
        .take_while(|t| !matches!(t.tok, Tok::Sym(";") | Tok::End))
        .map(|t| match &t.tok {
            Tok::Word(w) => w.to_ascii_uppercase(),
            Tok::Sym(s) => s.to_string(),
            _ => "?".into(),
        })
        .collect();
    let line = words.join(" ");
    let near = |s: &str| Err(format!("You have an error in your SQL syntax near '{}'", s));
    if let Some(rest) = line.strip_prefix("BEGIN") {
        return if matches!(rest, "" | " WORK") { Ok(None) } else { near(rest.trim()) };
    }
    let rest = line.strip_prefix("START TRANSACTION").unwrap_or("").trim();
    let mut access = None;
    for (i, part) in rest.split(',').map(|p| p.trim()).enumerate() {
        match part {
            "" if i == 0 && rest.is_empty() => {}
            "WITH CONSISTENT SNAPSHOT" => {}
            "READ ONLY" if access.is_none() => access = Some(true),
            "READ WRITE" if access.is_none() => access = Some(false),
            p => return near(p),
        }
    }
    Ok(access)
}

/// How a COMMIT or ROLLBACK goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Plain,
    /// AND CHAIN: the next transaction begins.
    Chain,
    /// RELEASE: the connection ends.
    Release,
    Unknown,
}

pub fn ends(sql: &str) -> End {
    let words: Vec<String> = tokenize(sql)
        .unwrap_or_default()
        .iter()
        .skip(1)
        .take_while(|t| !matches!(t.tok, Tok::Sym(";") | Tok::End))
        .map(|t| if let Tok::Word(w) = &t.tok { w.to_ascii_uppercase() } else { "?".into() })
        .collect();
    let line = words.join(" ");
    match line.strip_prefix("WORK").unwrap_or(&line).trim() {
        "" | "AND NO CHAIN" | "NO RELEASE" | "AND NO CHAIN NO RELEASE" => End::Plain,
        "AND CHAIN" | "AND CHAIN NO RELEASE" => End::Chain,
        "RELEASE" | "AND NO CHAIN RELEASE" => End::Release,
        _ => End::Unknown,
    }
}

pub const READ_ONLY: (u16, &str, &str) = (1792, "25006", "Cannot execute statement in a READ ONLY transaction.");

/// Would this statement write (or lock for writing)?
pub fn writes(st: &nadb_sql::ast::Stmt) -> bool {
    use nadb_sql::ast::Stmt;
    match st {
        Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) => true,
        Stmt::Select(s) => nadb_sql::query::strongest_lock(s).is_some_and(|l| !l.share),
        s => s.is_ddl(),
    }
}

/// START TRANSACTION WITH CONSISTENT SNAPSHOT (among its parts).
pub fn with_snapshot(sql: &str) -> bool {
    let toks = tokenize(sql).unwrap_or_default();
    toks.iter().any(|t| matches!(&t.tok, Tok::Word(w) if w.eq_ignore_ascii_case("SNAPSHOT")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nadb_sql::session::Isolation as Level;
    use nadb_sql::ast::Stmt;

    /// Values here are constants only; `@v` is the variable v.
    fn set(sql: &str) -> Result<Vec<Change>, u16> {
        changes(sql, &mut |t| {
            let t = t.replace("@v", "'+00:00'").replace("@one", "1").replace("@none", "NULL").replace("@@sql_mode", &format!("'{}'", rules::DEFAULT_SQL_MODE));
            let Stmt::Select(sel) = nadb_sql::parse_script(&format!("SELECT ({})", t)).map_err(|e| e.msg)?.remove(0).stmt else { return Err("?".into()) };
            struct No;
            impl nadb_sql::catalog::Reader for No {
                fn get(&self, _: &[u8]) -> Option<Vec<u8>> {
                    None
                }
                fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                    Vec::new()
                }
            }
            nadb_sql::query::select(&sel, &Default::default(), &No, &mut Default::default(), &Default::default()).map(|r| r.rows[0][0].clone())
        })
        .map_err(|e| e.0)
    }

    #[test]
    fn how_a_commit_goes_on() {
        for (sql, end) in [("COMMIT", End::Plain), ("commit work;", End::Plain), ("ROLLBACK AND NO CHAIN", End::Plain), ("COMMIT WORK AND CHAIN", End::Chain), ("COMMIT RELEASE", End::Release), ("COMMIT AND CHAIN RELEASE", End::Unknown), ("ROLLBACK 5", End::Unknown)] {
            assert_eq!(ends(sql), end, "{}", sql);
        }
    }

    #[test]
    fn select_limit_and_safe_updates() {
        assert_eq!(set("SET lc_time_names = 'de_DE', default_week_format = 9"), Ok(vec![Change::Rare("lc_time_names", 4), Change::Adjusted("default_week_format", "9".into()), Change::Rare("default_week_format", 7)]));
        assert_eq!((set("SET lc_time_names = 'de'"), set("SET GLOBAL insert_id = 5"), set("SET insert_id = 'x'")), (Err(1649), Err(1228), Err(1232)));
        assert_eq!(set("SET sql_select_limit = 5, sql_safe_updates = ON"), Ok(vec![Change::SelectLimit(5), Change::SafeUpdates(true)]));
        assert_eq!(set("SET sql_select_limit = -1"), Ok(vec![Change::Adjusted("sql_select_limit", "-1".into()), Change::SelectLimit(0)]));
        assert_eq!(set("SET sql_select_limit = DEFAULT"), Ok(vec![Change::SelectLimit(u64::MAX)]));
        assert_eq!(set("SET GLOBAL sql_select_limit = 5"), Err(1235));
        assert_eq!((set("SET GLOBAL event_scheduler = ON"), set("SET GLOBAL event_scheduler = 0"), set("SET event_scheduler = ON"), set("SET GLOBAL event_scheduler = 'x'")), (Ok(vec![]), Err(1235), Err(1229), Err(1231)));
        assert_eq!(Settings { select_limit: Some(5), safe_updates: true, ..Default::default() }.frame(), " sl:5 safe");
    }

    #[test]
    fn what_would_change_answers_is_refused() {
        for (sql, code) in [("SET sql_select_limit = 'x'", 1232), ("SET sql_auto_is_null = 1", 1235), ("SET NAMES latin1", 1235), ("SET CHARACTER SET 'gbk'", 1235), ("SET NAMES nope", 1115)] {
            assert_eq!(set(sql), Err(code), "{}", sql);
        }
        for sql in ["SET sql_auto_is_null = 0", "SET sql_auto_is_null = OFF"] {
            assert_eq!(set(sql), Ok(vec![]), "{}", sql);
        }
        // The connection's collation, by MySQL's number (0: utf8mb4_0900_ai_ci).
        for (sql, n) in [("SET NAMES utf8mb4 COLLATE utf8mb4_unicode_ci", 224), ("SET NAMES 'utf8'", 33), ("SET names DEFAULT", 0), ("SET NAMES utf8mb4", 0)] {
            assert_eq!(set(sql), Ok(vec![Change::Rare("names", n)]), "{}", sql);
        }
    }

    #[test]
    fn set_reads_assignments_not_substrings() {
        use Change::*;
        // (max_execution_time: below.)
        assert_eq!(set("SET innodb_lock_wait_timeout = 5, SESSION lock_wait_timeout = 6"), Ok(vec![Rare("innodb_lock_wait_timeout", 5), Rare("lock_wait_timeout", 6)]));
        assert_eq!(set("SET @@innodb_lock_wait_timeout = 0"), Ok(vec![Adjusted("innodb_lock_wait_timeout", "0".into()), Rare("innodb_lock_wait_timeout", 1)]));
        assert_eq!(set("SET lock_wait_timeout = 31536001"), Ok(vec![Adjusted("lock_wait_timeout", "31536001".into()), Rare("lock_wait_timeout", 31_536_000)]));
        assert_eq!(set("SET innodb_lock_wait_timeout = DEFAULT"), Ok(vec![Rare("innodb_lock_wait_timeout", 50)]));
        assert_eq!(set("SET lock_wait_timeout = 1.5"), Err(1232));
        assert_eq!((set("SET GLOBAL lock_wait_timeout = 31536000"), set("SET GLOBAL innodb_lock_wait_timeout = 9")), (Ok(vec![]), Err(1235)));
        assert_eq!(set("SET max_execution_time = 300"), Ok(vec![ExecMax(300)]));
        assert_eq!(set("SET @@session.max_execution_time = DEFAULT"), Ok(vec![ExecMax(0)]));
        assert_eq!(set("SET max_execution_time = -1"), Ok(vec![Adjusted("max_execution_time", "-1".into()), ExecMax(0)]));
        assert_eq!(set("SET max_execution_time = 18446744073709551615"), Ok(vec![ExecMax(u64::MAX)]));
        for bad in ["SET max_execution_time = 18446744073709551616", "SET max_execution_time = '300'", "SET max_execution_time = ON", "SET max_execution_time = 1.5", "SET max_execution_time = 1e3", "SET max_execution_time = @none"] {
            assert_eq!(set(bad), Err(1232), "{}", bad);
        }
        assert_eq!(set("SET GLOBAL max_execution_time = 0"), Ok(vec![]));
        assert_eq!(set("SET GLOBAL max_execution_time = 5"), Err(1235));
        assert_eq!(set("SET autocommit=FALSE"), Ok(vec![Autocommit(false)]));
        assert_eq!(set("SET autocommit = 0, foreign_key_checks = OFF"), Ok(vec![Autocommit(false), ForeignKeys(false)]));
        assert_eq!(set("SET @@session.autocommit=1;"), Ok(vec![Autocommit(true)]));
        assert_eq!(set("SET SESSION foreign_key_checks='ON'"), Ok(vec![ForeignKeys(true)]));
        assert_eq!(set("/*!40014 SET FOREIGN_KEY_CHECKS=@one */"), Ok(vec![ForeignKeys(true)]));
        assert_eq!(set("SET @note='autocommit=1'"), Ok(vec![]));
        assert_eq!(set("SET @note='foreign_key_checks=0', NAMES utf8mb4"), Ok(vec![Rare("names", 0)]));
        assert_eq!(set("SET GLOBAL autocommit=1"), Ok(vec![]));
        assert_eq!(set("SET GLOBAL autocommit=0"), Err(1235));
        for bad in ["SET autocommit=2", "SET autocommit='maybe'", "SET foreign_key_checks=@none", "SET foreign_key_checks='x'"] {
            assert_eq!(set(bad), Err(1231), "{}", bad);
        }
    }

    #[test]
    fn modes_zones_and_access() {
        use Change::*;
        let mode = |m: &str| Ok(vec![SqlMode(m.into())]);
        assert_eq!(set("SET sql_mode=(SELECT REPLACE(@@sql_mode,'ONLY_FULL_GROUP_BY,',''))"), mode("STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION"));
        assert_eq!(set("SET SQL_MODE=@OLD, @@session.sql_mode=NO_ENGINE_SUBSTITUTION").is_err(), true);
        assert_eq!(set("SET @O=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO'"), mode("NO_AUTO_VALUE_ON_ZERO"));
        assert_eq!(set("SET sql_mode='HIGH_NOT_PRECEDENCE'"), Err(1235));
        assert_eq!(set("SET sql_mode='bogus'"), Err(1231));
        assert_eq!(set("SET GLOBAL sql_mode=''"), Err(1235));
        assert_eq!(set("SET timestamp=1767225600"), Ok(vec![Stamp(1_767_225_600_000_000)]));
        assert_eq!(set("SET timestamp='x'").is_err(), true);
        assert_eq!(set("SET sql_select_limit=DEFAULT, timestamp=DEFAULT, unique_checks=0"), Ok(vec![SelectLimit(u64::MAX), Stamp(0)]));
        assert_eq!(set("SET time_zone='+2:00'"), Ok(vec![TimeZone("+02:00".into(), 120)]));
        assert_eq!(set("/*!40103 SET TIME_ZONE=@v */"), Ok(vec![TimeZone("+00:00".into(), 0)]));
        assert_eq!(set("SET time_zone='Europe/Paris'"), Ok(vec![TimeZone("Europe/Paris".into(), NAMED)]));
        assert_eq!(set("SET time_zone='2:00'"), Err(1298));
        assert_eq!(set("SET time_zone=5"), Err(1232));
        assert_eq!(set("SET TRANSACTION READ ONLY"), Ok(vec![ReadOnly { next: true, on: true }]));
        assert_eq!(set("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE"), Ok(vec![Isolation { next: false, level: Level::ReadCommitted }, ReadOnly { next: false, on: false }]));
        assert_eq!(set("SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED"), Ok(vec![Isolation { next: true, level: Level::ReadUncommitted }]));
        assert_eq!(set("SET @@transaction_isolation='read-committed'"), Ok(vec![Isolation { next: true, level: Level::ReadCommitted }]));
        assert_eq!(set("SET transaction_isolation=2"), Ok(vec![Isolation { next: false, level: Level::RepeatableRead }]));
        assert_eq!(set("SET SESSION transaction_isolation='READ COMMITTED'").unwrap_err(), 1231);
        assert_eq!(set("SET SESSION TRANSACTION ISOLATION LEVEL NOPE").unwrap_err(), 1064);
        assert_eq!(set("SET group_concat_max_len=99, sql_notes=0"), Ok(vec![ConcatMax(99), Notes(false)]));
        assert_eq!(set("SET group_concat_max_len=1"), Ok(vec![Adjusted("group_concat_max_len", "1".into()), ConcatMax(4)]));
        assert_eq!(set("SET group_concat_max_len=DEFAULT, max_error_count=5"), Ok(vec![ConcatMax(1024), ErrorsKept(5)]));
        for (bad, code) in [("SET group_concat_max_len='9'", 1232), ("SET group_concat_max_len=@none", 1232), ("SET GLOBAL group_concat_max_len=9", 1235), ("SET max_error_count=5000", 1235)] {
            assert_eq!(set(bad), Err(code), "{}", bad);
        }
        assert_eq!(set("SET @@transaction_read_only=1"), Ok(vec![ReadOnly { next: true, on: true }]));
        assert_eq!(set("SET transaction_read_only=ON"), Ok(vec![ReadOnly { next: false, on: true }]));
        assert_eq!(begins("start transaction with consistent snapshot, read only;"), Ok(Some(true)));
        assert_eq!(begins("START TRANSACTION READ WRITE"), Ok(Some(false)));
        assert_eq!((begins("BEGIN WORK"), begins("START TRANSACTION")), (Ok(None), Ok(None)));
        for bad in ["BEGIN READ ONLY", "START TRANSACTION READ ONLY, READ WRITE", "START TRANSACTION READ"] {
            assert!(begins(bad).is_err(), "{}", bad);
        }
    }
}
