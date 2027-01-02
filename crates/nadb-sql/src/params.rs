//! The parameters of a prepared statement have types, as in MySQL 8: each
//! gets one from where it stands (`price + ?` beside a DECIMAL is a DECIMAL),
//! and the value sent is made one of that type. A value of another kind (a
//! DOUBLE for that DECIMAL) has the statement prepared again: then every
//! parameter has the type of its value, and keeps it. (Drivers send what
//! they like: mysql2 a number as DOUBLE, a text as it is.)
//!
//! `infer` runs on a connection's node, once for a statement (and again
//! when the tables change); `write` gives the literal of a value, so the
//! Peacekeeper runs plain SQL.

use super::*;
use crate::adjust::leading_number;
use crate::ast::Insert;
use std::borrow::Cow;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ty {
    Int,
    Dec,
    Double,
    Text,
    /// What bits are taken of.
    Bytes,
    Date,
    DateTime,
    Time,
    Json,
}

/// Where a parameter stands, as far as its literal goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    Value,
    /// In arithmetic.
    Sum,
    /// ... that is a division: also with a date, with its fraction.
    Ratio,
    /// Compared: a bare literal, so that an index is found.
    Compare,
    /// Second operand of NULLIF with a date or time on its left.
    NullIfMoment,
    /// Bound text compared against the result of a temporal NULLIF.
    MomentComparison,
    /// A direct list value beside a DATE and a number, or a TIME and bytes.
    TemporalList,
    /// A direct marker borrowing TIME from NULLIF in a calendar list.
    ReturnedClock,
    /// An integer marker compared to a returned YEAR and a clock.
    ReturnedYear,
    /// A TIME range with a binary literal for the other endpoint.
    BinaryClock,
    /// A range without a numeric operand can acquire a temporal type.
    Range,
    /// A direct bound beside a day and a clock or a missing endpoint.
    DayBound,
    /// One of COALESCE's or GREATEST's: of their common type.
    Among,
    /// A marker compared with DATE arguments of LEAST or GREATEST.
    DateExtremum,
    /// A result of CASE or IF: with its own digits.
    Branch,
    /// Of an INTERVAL.
    Seconds,
    /// The time of day is taken of it (HOUR): of a text that is no date
    /// the time that it is.
    Clock,
    /// What ADDTIME adds to: of a date and time the time.
    Start,
    /// A time that is added, or one of TIMEDIFF: with a date it is none.
    Apart,
    /// The seconds of SEC_TO_TIME.
    Elapsed,
    /// Into a column as it is.
    Column,
}

/// Who asks for the IF or CASE that a parameter is a value of. Beside a number
/// it is one, but a text that was sent is still seen by some.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Asked {
    #[default]
    Number,
    /// Compared with a text: as a DOUBLE, also beside a YEAR.
    Double,
    /// A direct list marker alongside a clock from the current row.
    RowClock,
    /// Numeric CASE or IF on the right of a floating-point IN probe.
    FloatList,
    /// A direct result marker compared as part of a JSON value.
    JsonComparison { numeric: bool },
    /// CONCAT, LIKE, LENGTH: the text as it was sent.
    Text,
    /// An item of a SELECT: beside a DECIMAL it is shown as sent.
    Shown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Param {
    pub ty: Ty,
    pub at: At,
    /// Beside an unsigned one.
    pub unsigned: bool,
    /// Beside a YEAR: a text is read as a whole number, '9.5' as 9, and a
    /// DOUBLE makes it one for all that follow.
    pub year: bool,
    pub asked: Asked,
    /// Of the type of what stands beside it or of a function's argument, and
    /// stays one: a number sent for a text is not what the next value is.
    pub beside: bool,
    /// Beside a column that was of this type, a date or a time, when the
    /// statement was prepared, and is no longer: what can be read as one stays one.
    pub dated: Option<Ty>,
    /// What comes of it is written, not answered.
    pub stored: bool,
    /// By itself for a column, or compared with one, that reads a number in a
    /// way of its own.
    pub column: Option<Reads>,
    /// The statement is a SELECT: no value is refused for what it reads.
    pub reads: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reads {
    /// Stored in a YEAR, or compared with one in this way.
    Year(Side),
    /// A BIT, ENUM or SET: a number is its bits or its member.
    Bits,
    /// Compared with a BIT (`true`: by `=`, and an index begins with it).
    BesideBits(bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Stored,
    /// `=` and `<=>`.
    Same,
    Not,
    /// year < ? and year <= ?
    Below,
    /// year > ? and year >= ?
    Above,
    /// One of a list: IN, CASE.
    Listed,
    Between,
}

impl Param {
    /// Stored by itself in a BIT column.
    pub fn is_bits(&self) -> bool {
        self.column == Some(Reads::Bits) && self.ty == Ty::Bytes
    }

    fn day_bound(&self) -> bool {
        self.at == At::DayBound || self.at == At::Range && matches!(self.ty, Ty::Date | Ty::DateTime)
    }
}

/// What a value was sent as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sent {
    Null,
    Int,
    Dec,
    Double,
    Text,
    Bytes,
    Date,
    DateTime,
    Time,
}

pub(super) fn result_arms(e: &Expr) -> Option<Vec<&Expr>> {
    match e {
        Expr::Case { arms, otherwise, .. } => Some(arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect()),
        Expr::Func(n, a) if n == "if" => Some(a.iter().skip(1).collect()),
        _ => None,
    }
}

fn marked(e: &Expr) -> Option<usize> {
    if let Expr::Lit(Lit::Param(i)) = e { Some(*i) } else { None }
}

/// Written where a parameter stands, for `parse_marked`.
pub const MARK: &str = "'?'";

const ANY_TEXT: Kind = Kind::Text { max_chars: None, max_bytes: None, mode: TextMode::Folded(crate::collate::Coll::Ai), members: None, cs: crate::value::Charset::Full, fixed: false };

/// The connection's temporary tables (`db.table`). None: its columns are
/// not known here (made from a SELECT or another table, or altered).
pub type Temps = HashMap<String, Option<Arc<TableDef>>>;

struct Infer<'a> {
    cat: Cow<'a, Catalog>,
    s: &'a Session,
    temps: &'a Temps,
    ctx: Ctx,
    out: Vec<Param>,
    told: Vec<bool>,
    unsigned: bool,
    year: bool,
    asked: Asked,
    beside: bool,
    /// What bound.rs looks at.
    bound: Vec<super::bound::Bound>,
}

/// The tables and views that `st` names, `db.table`.
pub(crate) fn names_of(st: &Stmt, db: &str) -> Vec<String> {
    // (One quoted name with a dot in it: exec::qualify.)
    let full = |n: &str| match n.strip_prefix('\u{2}') {
        None if n.contains('.') => n.to_string(),
        one => format!("{}.{}", db, one.unwrap_or(n)),
    };
    let mut out: Vec<String> = super::tables_of_stmt(st).into_iter().map(|t| format!("{}.{}", t.db.as_deref().unwrap_or(db), t.name)).collect();
    if let Stmt::Insert(i) = st {
        out.push(full(&i.table));
    }
    out
}

/// A number for the tables that `st` uses, as they are now: another once one
/// of them is altered or made again, or one below a view. (Only then MySQL
/// prepares a statement again, not for a change of any other table.) `last`:
/// what changed each last.
pub fn stands_on(st: &Stmt, cat: &Catalog, s: &Session, temps: &Temps, last: impl Fn(&str) -> u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let (mut left, mut seen) = (names_of(st, &s.database), std::collections::HashSet::new());
    while let Some(name) = left.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        (&name, last(&name)).hash(&mut h);
        if let Some(t) = temps.get(&name) {
            format!("{:?}", t).hash(&mut h);
        } else if let Some(t) = cat.tables.get(&name) {
            format!("{:?}", t).hash(&mut h);
        } else if let Some(v) = cat.views.get(&name) {
            v.text.hash(&mut h);
            let db = v.name.split('.').next().unwrap_or("");
            left.extend(crate::parse_in(&v.text, db).unwrap_or_default().iter().flat_map(|p| names_of(&p.stmt, db)));
        }
    }
    h.finish()
}

/// The parameters of `st`, which has `n` of them, read by `parse_marked`.
/// None: they cannot be told (a table that is not there).
pub fn infer(st: &Stmt, n: usize, cat: &Catalog, s: &Session, temps: &Temps) -> Option<(Vec<Param>, Vec<super::bound::Bound>)> {
    let none = Temps::new();
    let mut i = Infer { cat: Cow::Borrowed(cat), s, temps, ctx: Ctx::new(0, 1), out: vec![Param { ty: Ty::Text, at: At::Column, unsigned: false, year: false, asked: Asked::Number, beside: false, dated: None, stored: false, column: None, reads: false }; n], told: vec![false; n], unsigned: false, year: false, asked: Asked::Number, beside: false, bound: Vec::new() };
    // (A view is a table of its columns here. It reads no temporary table.)
    if !cat.views.is_empty() {
        i.temps = &none;
        for name in names_of(st, &s.database) {
            i.see_view(&name, 0)?;
        }
        i.temps = temps;
    }
    for (name, def) in temps {
        if let Some(def) = def {
            i.cat.to_mut().temporary.insert(name.clone(), def.clone());
        }
    }
    i.stmt(st)?;
    if matches!(st, Stmt::Update(_)) || matches!(st, Stmt::Insert(ins) if ins.select.is_none()) {
        i.out.iter_mut().for_each(|p| p.stored = true);
    }
    i.out.iter_mut().for_each(|p| p.reads = matches!(st, Stmt::Select(_)));
    Some((i.out, i.bound))
}

fn column_ty(k: &Kind) -> Ty {
    match k {
        Kind::Int { .. } | Kind::Year | Kind::Bit { .. } => Ty::Int,
        Kind::Dec { .. } => Ty::Dec,
        Kind::Float { .. } => Ty::Double,
        Kind::Date => Ty::Date,
        Kind::DateTime { .. } => Ty::DateTime,
        Kind::Time { .. } => Ty::Time,
        Kind::Json => Ty::Json,
        _ => Ty::Text,
    }
}

/// ... of what goes into it. (A BIT takes the bytes of a text.)
fn into_ty(k: &Kind) -> Ty {
    if matches!(k, Kind::Bit { .. }) { Ty::Bytes } else { column_ty(k) }
}

/// A NULL of the type: what follows from a parameter's type follows from it.
fn null_of(ty: Ty) -> Expr {
    Expr::Cast { e: Box::new(Expr::Lit(Lit::Null)), ty: type_name(ty).into() }
}

fn type_name(ty: Ty) -> &'static str {
    match ty {
        Ty::Int => "signed",
        Ty::Dec => "decimal(65,30)",
        Ty::Double => "double",
        Ty::Text => "char",
        Ty::Bytes => "binary",
        Ty::Date => "date",
        Ty::DateTime => "datetime(6)",
        Ty::Time => "time(6)",
        Ty::Json => "json",
    }
}

fn sums(o: &str) -> bool {
    matches!(o, "+" | "-" | "*" | "/" | "%" | "mod" | "div")
}

/// Those whose parameters take the type of the first other argument (from
/// the argument given on).
fn alike(name: &str) -> Option<usize> {
    match name {
        "coalesce" | "ifnull" | "nullif" | "greatest" | "least" | "field" | "timediff" | "json_overlaps" | "mod" => Some(0),
        "if" => Some(1),
        _ => None,
    }
}

/// ... and what is done with it.
fn argument_at(name: &str, i: usize, a: &[Expr]) -> At {
    match (name, i) {
        // A NULL string in a computed expression can be written as IF(0,'',NULL).
        // AGAINST accepts a literal and needs the bare comparison value.
        (m, 0) if crate::fulltext::mode(m).is_some() => At::Compare,
        ("hour" | "minute" | "second" | "microsecond" | "time" | "time_format", 0) => At::Clock,
        ("extract", _) if a.iter().any(|u| matches!(u, Expr::Lit(Lit::Str(u)) if ["hour", "minute", "second", "microsecond"].iter().any(|w| u.to_ascii_lowercase().starts_with(w)))) => At::Clock,
        ("addtime" | "subtime", 0) => At::Start,
        ("addtime" | "subtime" | "timestamp", 1) => At::Apart,
        ("sec_to_time", 0) => At::Elapsed,
        _ => At::Value,
    }
}

/// The type of a parameter that is argument `i` of `n` (measured: MySQL
/// 8.0.45 says it of each function at PREPARE).
fn argument(name: &str, i: usize, n: usize) -> Ty {
    use Ty::*;
    let first = |a: Ty, b: Ty| if i == 0 { a } else { b };
    match name {
        "abs" | "acos" | "asin" | "atan" | "atan2" | "avg" | "ceil" | "ceiling" | "cos" | "cot" | "degrees" | "exp" | "floor" | "ln" | "log" | "log10" | "log2" | "point" | "pow" | "power" | "radians" | "rand" | "sign" | "sin" | "sqrt" | "sum" | "tan" | "mod" => Double,
        "round" | "truncate" => first(Dec, Int),
        "format" => [Dec, Int, Text][i.min(2)],
        "maketime" => [Int, Int, Dec][i.min(2)],
        "from_unixtime" => first(Dec, Text),
        "sec_to_time" | "std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp" => Dec,
        "bin" | "oct" | "char" | "conv" | "inet_ntoa" | "interval" | "makedate" | "period_add" | "period_diff" | "random_bytes" | "space" | "from_days" | "last_insert_id" | "ntile" | "sleep" => Int,
        "elt" | "export_set" | "make_set" => first(Int, Text),
        "left" | "right" | "repeat" | "substr" | "substring" | "mid" | "bin_to_uuid" | "uuid_to_bin" | "sha2" | "nth_value" => first(Text, Int),
        "lpad" | "rpad" => [Text, Int, Text][i.min(2)],
        "insert" => [Text, Int, Int, Text][i.min(3)],
        "locate" | "substring_index" | "regexp_instr" | "regexp_substr" if i >= 2 && i < 5 => Int,
        "regexp_replace" if i == 3 || i == 4 => Int,
        "datediff" | "day" | "dayname" | "dayofmonth" | "dayofweek" | "dayofyear" | "hour" | "last_day" | "microsecond" | "minute" | "month" | "monthname" | "quarter" | "second" | "time" | "to_days" | "to_seconds" | "unix_timestamp" | "weekday" | "weekofyear" | "year" | "timestampdiff" | "extract" => DateTime,
        "week" | "yearweek" => first(DateTime, Int),
        "date_format" | "time_format" | "convert_tz" => first(DateTime, Text),
        "timestamp" => first(DateTime, Time),
        "date" => Date,
        "addtime" | "subtime" | "time_to_sec" => Time,
        "json_array_append" | "json_array_insert" | "json_insert" | "json_replace" | "json_set" if i.is_multiple_of(2) => Json,
        "json_contains" | "json_contains_path" | "json_extract" | "json_keys" | "json_length" | "json_remove" | "json_search" => first(Json, Text),
        crate::ast::JSON_COLUMN | "json_depth" | "json_merge" | "json_merge_patch" | "json_merge_preserve" | "json_pretty" | "json_storage_free" | "json_storage_size" | "json_type" | "json_valid" => Json,
        "bit_count" | "bit_and" | "bit_or" | "bit_xor" => Bytes,
        crate::funcs::CHAR_USING if i > 0 && n > 1 => Int,
        _ => Text,
    }
}

/// Those that answer an integer.
fn counts(name: &str) -> bool {
    matches!(
        name,
        "strcmp" | "field" | "locate" | "instr" | "position" | "ascii" | "ord" | "length" | "octet_length" | "char_length" | "character_length" | "bit_length" | "bit_count" | "find_in_set" | "interval" | "json_length" | "json_depth" | "json_storage_size" | "json_storage_free"
            | "year" | "quarter" | "month" | "week" | "weekofyear" | "weekday" | "yearweek" | "day" | "dayofmonth" | "dayofweek" | "dayofyear" | "hour" | "minute" | "second" | "microsecond" | "extract" | "datediff" | "to_days" | "to_seconds" | "time_to_sec" | "timestampdiff" | "unix_timestamp" | "period_add" | "period_diff"
            | "regexp_instr" | "regexp_like" | "crc32" | "inet_aton" | "uncompressed_length" | "sign" | "count" | "row_number" | "rank" | "dense_rank" | "ntile" | "bit_and" | "bit_or" | "bit_xor" | "is_uuid" | "is_ipv4" | "is_ipv6" | "json_contains" | "json_overlaps" | "last_insert_id" | "row_count" | "found_rows" | "connection_id" | "uuid_short"
    )
}

/// The type of several values of which one is taken.
fn one_of(of: &[Ty]) -> Ty {
    match of {
        [] => Ty::Bytes,
        [first, rest @ ..] if rest.iter().all(|t| t == first) => *first,
        _ if of.iter().all(|t| matches!(t, Ty::Date | Ty::DateTime | Ty::Time)) => Ty::DateTime,
        _ if of.iter().all(|t| matches!(t, Ty::Int | Ty::Dec)) => Ty::Dec,
        _ if of.iter().all(|t| matches!(t, Ty::Int | Ty::Dec | Ty::Double)) => Ty::Double,
        _ => Ty::Text,
    }
}

impl Infer<'_> {
    fn stmt(&mut self, st: &Stmt) -> Option<()> {
        let table = |t: &TableRef| Select { from: Some(t.clone()), ..Select::nothing() };
        match st {
            Stmt::Select(sel) => self.select(sel, &[], &[], None).map(|_| ()),
            Stmt::Show(Show::Explain { stmt, .. }) => self.stmt(stmt),
            Stmt::Insert(i) => self.insert(i),
            Stmt::Update(u) => {
                let sel = Select { joins: u.joins.clone(), ..table(&u.table) };
                let of = self.sources(&sel, &[])?.0;
                for (t, c, e) in &u.sets {
                    let ty = locate(&of, t.as_deref(), c).map(|(si, ci)| into_ty(&of[si].def.columns[ci].kind));
                    self.settle(e, ty, At::Column, &of);
                    self.for_column(e, locate(&of, t.as_deref(), c).map(|(si, ci)| &of[si].def.columns[ci].kind));
                }
                if !u.ignore { self.bound = super::bound::places(&u.filter, &u.joins, &of); }
                self.clauses(&u.filter, &u.order_by, &u.joins, &of)
            }
            Stmt::Delete(d) => {
                let sel = Select { joins: d.joins.clone(), ..table(&d.table) };
                let of = self.sources(&sel, &[])?.0;
                if !d.ignore { self.bound = super::bound::places(&d.filter, &d.joins, &of); }
                self.clauses(&d.filter, &d.order_by, &d.joins, &of)
            }
            _ => None,
        }
    }

    fn clauses(&mut self, filter: &Option<Expr>, order: &[(Expr, bool)], joins: &[Join], of: &Sources) -> Option<()> {
        for e in filter.iter().chain(joins.iter().flat_map(|j| j.ons())) {
            self.settle(e, Some(Ty::Int), At::Value, of);
        }
        for (e, _) in order {
            self.settle(e, None, At::Value, of);
        }
        Some(())
    }

    fn insert(&mut self, i: &Insert) -> Option<()> {
        let name = if i.table.contains('.') { i.table.clone() } else { format!("{}.{}", self.s.database, i.table) };
        if self.temps.get(&name).is_some_and(Option::is_none) {
            return None;
        }
        let def = self.cat.get(&name)?.clone();
        let mut of = one_source(&def);
        if let Some((a, None)) = &i.row_alias {
            let new = Source { binding: a.to_ascii_lowercase(), ..of.list[0].clone() };
            of.list.push(new);
        }
        let ty = |k: usize| match &i.columns {
            Some(c) => c.get(k).and_then(|c| def.column(c)).map(|c| into_ty(&def.columns[c].kind)),
            None => def.columns.iter().filter(|c| !hidden(&c.name)).nth(k).map(|c| into_ty(&c.kind)),
        };
        let kind = |k: usize| match &i.columns {
            Some(c) => c.get(k).and_then(|c| def.column(c)).map(|c| &def.columns[c].kind),
            None => def.columns.iter().filter(|c| !hidden(&c.name)).nth(k).map(|c| &c.kind),
        };
        for row in &i.rows {
            for (k, e) in row.iter().enumerate() {
                self.settle(e, ty(k), At::Column, &of);
                self.for_column(e, kind(k));
            }
        }
        if let Some(sel) = &i.select {
            let exact = sel.items.iter().all(|i| matches!(i, SelItem::Expr(..)));
            let want: Vec<Option<Ty>> = (0..sel.items.len()).map(|k| ty(k).filter(|_| exact)).collect();
            self.select(sel, &[], &want, None)?;
        }
        for (c, e) in &i.on_duplicate {
            let ty = def.column(c).map(|c| into_ty(&def.columns[c].kind));
            self.settle(e, ty, At::Column, &of);
            self.for_column(e, def.column(c).map(|c| &def.columns[c].kind));
        }
        Some(())
    }

    /// A parameter by itself that is compared with a YEAR.
    fn beside_year(&mut self, e: &Expr, side: Side) {
        if let Some(p) = marked(e).and_then(|i| self.out.get_mut(i)) {
            p.column = Some(Reads::Year(side));
        }
    }

    /// `a o b`: how a parameter on one side reads for the column on the other.
    fn for_side(&mut self, a: &Expr, o: &str, b: &Expr, of: &Sources) {
        for (x, other, left) in [(a, b, true), (b, a, false)] {
            let Some(i) = marked(x).filter(|&i| i < self.out.len()) else { continue };
            if matches!(self.out[i].column, Some(Reads::Year(_))) {
                let side = match (o, left) {
                    ("<" | "<=", false) | (">" | ">=", true) => Side::Below,
                    (">" | ">=", false) | ("<" | "<=", true) => Side::Above,
                    ("<>" | "!=", _) => Side::Not,
                    _ => Side::Same,
                };
                self.out[i].column = Some(Reads::Year(side));
            } else {
                let Expr::Col(q, c) = other else { continue };
                let Some((si, ci)) = locate(of, q.as_deref(), c) else { continue };
                let def = &of[si].def;
                let leads = def.pk.first().is_some_and(|k| k.col == ci) || def.indexes.iter().any(|x| !x.invisible && x.parts.first().is_some_and(|k| k.col == ci));
                if matches!(def.columns[ci].kind, Kind::Bit { .. }) {
                    self.out[i].column = Some(Reads::BesideBits(o == "=" && leads));
                }
            }
        }
    }

    /// A parameter by itself for a column of this kind.
    fn for_column(&mut self, e: &Expr, kind: Option<&Kind>) {
        if let Some(p) = marked(e).and_then(|i| self.out.get_mut(i)) {
            p.column = match kind {
                Some(Kind::Year) => Some(Reads::Year(Side::Stored)),
                Some(Kind::Bit { .. } | Kind::Text { members: Some(_), .. }) => Some(Reads::Bits),
                _ => None,
            };
        }
    }

    /// The tables of `sel`, after them those around it, and `sel` with its
    /// derived tables settled. (Those are not run: only their columns count.)
    fn sources(&mut self, sel: &Select, around: &[&Sources]) -> Option<(Sources, Select)> {
        let mut out = sel.clone();
        // (As they are read: a derived table by its name.)
        let mut read = Select { from: sel.from.clone(), joins: sel.joins.clone(), ..Select::nothing() };
        for at in 0..out.from.iter().count() + out.joins.len() {
            let t = if at == 0 { out.from.as_mut()? } else { &mut out.joins[at - 1].table };
            let Some(sub) = t.sub.take() else {
                let full = format!("{}.{}", t.db.as_ref().unwrap_or(&self.s.database), t.name);
                if self.temps.get(&full).is_some_and(Option::is_none) {
                    return None;
                }
                continue;
            };
            let before = if t.lateral && at > 0 { Some(resolve_sources(read.from.as_ref()?, &read.joins[..at.checked_sub(1)?], &self.cat, self.s).ok()?) } else { None };
            let seen: Vec<&Sources> = before.iter().chain(around.iter().copied()).collect();
            let (sub, columns) = self.select(&sub, &seen, &[], t.cols.as_deref())?;
            t.sub = Some(Box::new(sub));
            self.hold(&t.name, columns);
            let r = if at == 0 { read.from.as_mut()? } else { &mut read.joins[at - 1].table };
            (r.sub, r.cols, r.lateral, r.db) = (None, None, false, Some(DERIVED_DB.to_string()));
        }
        let mut of = match &read.from {
            None => Sources::default(),
            Some(f) => resolve_sources(f, &read.joins, &self.cat, self.s).ok()?,
        };
        for a in around {
            of.list.extend(a.list.iter().cloned());
        }
        Some((of, out))
    }

    /// A view's columns, of the types that its tables have now. (Its own
    /// definition has those of when it was made: `v = ?` was still compared
    /// as with an INT after the column had become a VARCHAR.) None: they
    /// cannot be told, and then no parameter is typed by them.
    fn see_view(&mut self, name: &str, depth: usize) -> Option<()> {
        let Some(v) = self.cat.views.get(name).cloned() else { return Some(()) };
        if self.cat.tables.contains_key(name) {
            return Some(());
        }
        if depth > crate::views::DEEPEST {
            return None;
        }
        for t in super::tables_read(&v.select) {
            self.see_view(&format!("{}.{}", t.db.as_ref().unwrap_or(&self.s.database), t.name), depth + 1)?;
        }
        let (_, columns) = self.select(&v.select, &[], &[], None)?;
        let mut def = (*v.def).clone();
        if def.columns.len() != columns.len() {
            return None;
        }
        def.columns.iter_mut().zip(columns).for_each(|(c, now)| c.kind = now.kind);
        Arc::make_mut(&mut self.cat.to_mut().tables).insert(name.to_string(), Arc::new(def));
        Some(())
    }

    fn hold(&mut self, name: &str, columns: Vec<ColDef>) {
        let name = format!("{}.{}", DERIVED_DB, name);
        let def = TableDef { id: DERIVED_BASE, name: name.clone(), columns, pk: Vec::new(), indexes: Vec::new(), foreign_keys: Vec::new(), temporary: false, trusted: false, numbered: false, checks: Vec::new(), comment: None, auto_increment_start: None };
        Arc::make_mut(&mut self.cat.to_mut().tables).insert(name, Arc::new(def));
    }

    /// `sel` with typed NULLs for its parameters, and its columns (called
    /// `names`). `want`: the types its items go into.
    fn select(&mut self, sel: &Select, around: &[&Sources], want: &[Option<Ty>], names: Option<&[String]>) -> Option<(Select, Vec<ColDef>)> {
        let (of, mut out) = self.sources(sel, around)?;
        let mut columns = Vec::new();
        let made = |name: String, kind: Kind| ColDef { stamp: false, shown: crate::recast::Shown::default(), name, kind, nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false };
        for (k, it) in out.items.iter_mut().enumerate() {
            match it {
                SelItem::Expr(e, alias) => {
                    self.asked = if sel.union.is_empty() && !sel.distinct && around.is_empty() { Asked::Shown } else { Asked::Number };
                    *e = self.settle(e, want.get(k).copied().flatten(), if want.is_empty() { At::Value } else { At::Column }, &of);
                    let name = alias.clone().unwrap_or_else(|| if let Expr::Col(_, n) = &*e { n.clone() } else { expr_text(e) });
                    let kind = match &*e {
                        _ if sel.table.is_some() => sel.table.as_ref().and_then(|t| t.kinds().into_iter().nth(k)),
                        Expr::Col(q, n) if !n.starts_with('@') => locate(&of, q.as_deref(), n).map(|(s, c)| of[s].def.columns[c].kind.clone()),
                        e => computed_column(e, &of, &self.ctx, String::new()).kind.or_else(|| crate::eval::cast_kind(type_name(self.ty(e, &of)))).or(Some(ANY_TEXT)),
                    };
                    columns.push(made(name, kind?));
                }
                SelItem::Wild(t) => {
                    let own = of.list.len() - around.iter().map(|a| a.list.len()).sum::<usize>();
                    let of_it = of.iter().take(own).filter(|s| t.as_ref().is_none_or(|t| called(&s.binding, &t.to_ascii_lowercase())));
                    columns.extend(of_it.flat_map(|s| s.def.columns.iter().filter(|c| !hidden(&c.name)).cloned()));
                }
                // (`*` over USING: each name once is enough here.)
                SelItem::Joined(_) => columns.extend(of.iter().flat_map(|s| s.def.columns.iter().filter(|c| !hidden(&c.name)).cloned())),
            }
        }
        for (c, n) in columns.iter_mut().zip(names.into_iter().flatten()) {
            c.name = n.clone();
        }
        for j in &mut out.joins {
            for e in j.ons_mut() {
                *e = self.settle(e, Some(Ty::Int), At::Value, &of);
            }
        }
        for e in out.filter.iter_mut().chain(out.having.iter_mut()) {
            *e = self.settle(e, Some(Ty::Int), At::Value, &of);
        }
        for e in out.group_by.iter_mut().chain(out.order_by.iter_mut().map(|x| &mut x.0)) {
            *e = self.settle(e, None, At::Value, &of);
        }
        // (A recursive member reads the first ones' columns by this name.)
        if let Some(own) = recursive_self(sel) {
            self.hold(&own, columns.clone());
        }
        for (_, m) in &mut out.union {
            let (member, more) = self.select(m, around, want, None)?;
            for (c, m) in columns.iter_mut().zip(more) {
                let ty = one_of(&[column_ty(&c.kind), column_ty(&m.kind)]);
                c.kind = crate::commontype::unite(&[c.kind.clone(), m.kind]).or_else(|| crate::eval::cast_kind(type_name(ty))).unwrap_or(ANY_TEXT);
            }
            *m = member;
        }
        Some((out, columns))
    }

    /// Does its type hang on parameters only?
    fn open(e: &Expr) -> bool {
        match e {
            Expr::Unary("-", a) => Self::open(a),
            Expr::Binary(o, a, b) if sums(o) || matches!(o.as_str(), "|" | "&" | "^") => Self::open(a) && Self::open(b),
            Expr::Func(n, a) if n == "nullif" => a.first().is_some_and(Self::open) && a.iter().all(Self::open),
            Expr::Func(n, a) if !matches!(n.as_str(), "field" | "timediff" | "json_overlaps") => alike(n).is_some_and(|k| a.len() > k && a[k..].iter().all(Self::open)),
            Expr::Case { arms, otherwise, .. } => arms.iter().map(|x| &x.1).chain(otherwise.as_deref()).all(Self::open),
            e => marked(e).is_some(),
        }
    }

    fn ty(&self, e: &Expr, of: &Sources) -> Ty {
        if let Expr::Subquery(sub) = e {
            let mut i = Infer { cat: Cow::Borrowed(&self.cat), s: self.s, temps: self.temps, ctx: Ctx::new(0, 1), out: Vec::new(), told: Vec::new(), unsigned: false, year: false, asked: Asked::Number, beside: false, bound: Vec::new() };
            return i.select(sub, &[of], &[], None).and_then(|(_, c)| Some(column_ty(&c.first()?.kind))).unwrap_or(Ty::Text);
        }
        if let Expr::Lit(Lit::Null) = e {
            return Ty::Bytes;
        }
        // A computed temporal NULLIF supplies text when deriving
        // a parameter type. Direct DATETIME list markers are handled
        // by the list once its other members are known.
        if !matches!(e, Expr::Func(n, _) if n == "nullif") {
            if let Some(k) = date_kind(e, of) { return column_ty(&k); }
        }
        if is_json(e, of) {
            return Ty::Json;
        }
        // NULLIF of a YEAR supplies text to an enclosing branch even
        // though its own result column is an integer.
        if matches!(e, Expr::Func(n, a) if n == "nullif" && a.first().is_some_and(|a| crate::query::whole::is_year(a, of))) {
            return Ty::Text;
        }
        if let Some(k) = num_kind(e, of) {
            return column_ty(&k);
        }
        // What `num_kind` leaves open, since it says how a value is shown.
        let parts = |es: &mut dyn Iterator<Item = &Expr>| es.filter(|e| !matches!(e, Expr::Lit(Lit::Null))).map(|e| self.ty(e, of)).collect::<Vec<_>>();
        match e {
            _ if is_bool(e) => Ty::Int,
            Expr::Unary("~", _) => Ty::Int,
            Expr::Unary("-", a) => self.sum(&[self.ty(a, of)], ""),
            Expr::Binary(o, a, b) if sums(o) => self.sum(&[self.ty(a, of), self.ty(b, of)], o),
            Expr::Binary(..) => Ty::Int,
            Expr::Func(n, a) if n == "mod" && a.len() == 2 => self.sum(&[self.ty(&a[0], of), self.ty(&a[1], of)], "%"),
            Expr::Func(n, a) if n == "sum" || n == "avg" => match a.last().map(|a| self.ty(a, of)) {
                Some(Ty::Text | Ty::Double | Ty::Bytes | Ty::Json) => Ty::Double,
                _ => Ty::Dec,
            },
            // (As MySQL: NULLIF of a date is a text.)
            Expr::Func(n, a) if n == "nullif" => match a.first().map(|a| self.ty(a, of)) {
                Some(t @ (Ty::Int | Ty::Dec | Ty::Double)) => t,
                _ => Ty::Text,
            },
            Expr::Func(n, a) if n == "values" || n == window::OVER || n == "lag" || n == "lead" || n == "first_value" || n == "last_value" || n == "nth_value" => a.first().map_or(Ty::Text, |a| self.ty(a, of)),
            Expr::Func(n, _) if counts(n) => Ty::Int,
            Expr::Func(n, a) if alike(n).is_some_and(|k| a.len() > k) => one_of(&parts(&mut a[alike(n).unwrap_or(0)..].iter())),
            Expr::Func(n, a) => match n.as_str() {
                "floor" | "ceil" | "ceiling" | "percent_rank" | "cume_dist" => Ty::Double,
                "str_to_date" | "timestamp" => Ty::DateTime,
                "date_add" | "date_sub" | "adddate" | "subdate" if a.first().is_some_and(|a| self.ty(a, of) == Ty::Time) => Ty::Time,
                _ => Ty::Text,
            },
            Expr::Case { arms, otherwise, .. } => one_of(&parts(&mut arms.iter().map(|x| &x.1).chain(otherwise.as_deref()))),
            _ => Ty::Text,
        }
    }

    /// The type of arithmetic. (A date or a time counts as an integer.)
    fn sum(&self, of: &[Ty], o: &str) -> Ty {
        if of.iter().any(|t| matches!(t, Ty::Text | Ty::Bytes | Ty::Double | Ty::Json)) {
            if o == "div" { Ty::Int } else { Ty::Double }
        } else if o == "/" || o != "div" && of.contains(&Ty::Dec) {
            Ty::Dec
        } else {
            Ty::Int
        }
    }

    // In a document-valued IF or CASE, only a marker that is itself
    // a result arm takes the document type. Nested calls bind their own
    // arguments. A number sent later replaces that type.
    fn json_comparison(&mut self, branch: &Expr, of: &Sources, numeric: bool) {
        let Some(values) = result_arms(branch) else { return };
        if !values.iter().all(|v| marked(v).is_some() || matches!(v, Expr::Lit(Lit::Null)) || is_json(v, of)) {
            return;
        }
        for i in values.into_iter().filter_map(marked) {
            if let Some(p) = self.out.get_mut(i).filter(|p| p.at == At::Branch && p.ty == Ty::Json && p.beside) {
                p.asked = Asked::JsonComparison { numeric };
            }
        }
    }

    /// Several that take the type of the first that has one; else `none`.
    fn together(&mut self, es: &[&Expr], none: Ty, at: At, of: &Sources) -> Vec<Expr> {
        let mut ty = None;
        let mut unsigned = false;
        let (mut year, mut whole) = (false, true);
        let asked = match at {
            At::Compare if es.iter().any(|e| !Self::open(e) && self.ty(e, of) == Ty::Text) => Asked::Double,
            At::Branch => std::mem::take(&mut self.asked),
            // (GREATEST(n, 'x') is a text.)
            At::Among if es.iter().any(|e| matches!(e, Expr::Lit(Lit::Str(_)))) => Asked::Text,
            _ => Asked::Number,
        };
        let mut out: Vec<Option<Expr>> = es
            .iter()
            .map(|e| {
                if Self::open(e) {
                    return None;
                }
                self.asked = asked;
                let x = self.settle(e, None, at, of);
                if x != Expr::Lit(Lit::Null) {
                    year |= ty.is_none() && crate::query::whole::is_year(&x, of);
                    whole &= self.ty(&x, of) == Ty::Int;
                }
                // (A NULL says nothing.)
                if ty.is_none() && x != Expr::Lit(Lit::Null) {
                    ty = Some(self.ty(&x, of));
                    unsigned = unsigned_bits(&x, of).is_some();
                }
                Some(x)
            })
            .collect();
        // (A text among texts is shown as it is.)
        let at = if at == At::Among && ty == Some(Ty::Text) { At::Branch } else { at };
        let before = (std::mem::replace(&mut self.unsigned, unsigned), std::mem::replace(&mut self.year, year && whole && !matches!(at, At::Range | At::Compare)), (self.beside, self.beside = ty.is_some() || self.beside && none == Ty::Text).0);
        for (e, x) in es.iter().zip(&mut out) {
            if x.is_none() {
                self.asked = if at == At::Branch { asked } else { Asked::Number };
                *x = Some(self.settle(e, Some(ty.unwrap_or(none)), at, of));
                if year && at == At::Compare { self.beside_year(e, Side::Listed); }
            }
        }
        (self.unsigned, self.year, self.beside) = before;
        out.into_iter().flatten().collect()
    }

    /// `e` where a function takes a `ty`, whatever has been sent.
    fn stays(&mut self, e: &Expr, ty: Ty, at: At, of: &Sources) -> Expr {
        let before = std::mem::replace(&mut self.beside, true);
        if ty == Ty::Text {
            self.asked = Asked::Text;
        }
        let e = self.settle(e, Some(ty), at, of);
        self.beside = before;
        e
    }

    /// `e` with its parameters typed: `want` is the type it goes into, for
    /// one that has none of its own.
    fn settle(&mut self, e: &Expr, want: Option<Ty>, at: At, of: &Sources) -> Expr {
        let asked = std::mem::take(&mut self.asked);
        if let Some(i) = marked(e) {
            let ty = want.unwrap_or(Ty::Text);
            // (Written once, read twice: `(?, 1) IN ((a, b), (c, d))` is two
            // comparisons here. The first says it.)
            if let Some(p) = self.out.get_mut(i).filter(|_| !std::mem::replace(&mut self.told[i], true)) {
                *p = Param { ty, at, unsigned: self.unsigned && ty == Ty::Int, year: self.year && ty == Ty::Int, asked, beside: self.beside, dated: None, stored: false, column: None, reads: false };
            }
            return null_of(ty);
        }
        // (Nothing in it: as it is.)
        let mut any = false;
        walk(e, &mut |x| any |= marked(x).is_some() || matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
        if !any {
            return e.clone();
        }
        if matches!(e, Expr::Case { .. }) || matches!(e, Expr::Func(n, _) if n == "if" || n == "nullif") {
            self.asked = asked;
        }
        let bx = Box::new;
        let row = |e: &Expr| if let Expr::Func(n, a) = e { (n == "row").then(|| a.clone()) } else { None };
        match e {
            Expr::Unary("-", a) => Expr::Unary("-", bx(self.settle(a, Some(want.filter(|_| Self::open(a)).unwrap_or(Ty::Double)), At::Sum, of))),
            Expr::Unary("~", a) => Expr::Unary("~", bx(self.settle(a, Some(Ty::Bytes), At::Value, of))),
            Expr::Unary(o, a) => Expr::Unary(o, bx(self.settle(a, Some(Ty::Int), At::Value, of))),
            Expr::Binary(o, a, b) => {
                let (none, at) = match o.as_str() {
                    "and" | "or" | "xor" | "&&" | "||" => {
                        return Expr::Binary(o.clone(), bx(self.settle(a, Some(Ty::Int), At::Value, of)), bx(self.settle(b, Some(Ty::Int), At::Value, of)));
                    }
                    "<<" | ">>" => {
                        return Expr::Binary(o.clone(), bx(self.settle(a, Some(Ty::Bytes), At::Value, of)), bx(self.settle(b, Some(Ty::Int), At::Value, of)));
                    }
                    "div" => (want.unwrap_or(Ty::Int), At::Sum),
                    "/" => (want.unwrap_or(Ty::Double), At::Ratio),
                    "|" | "&" | "^" => (want.unwrap_or(Ty::Bytes), At::Value),
                    o if sums(o) => (want.unwrap_or(Ty::Double), At::Sum),
                    _ => (Ty::Text, At::Compare),
                };
                if let (At::Compare, Some(x), Some(y)) = (at, row(a), row(b)) {
                    let both: Vec<Vec<Expr>> = x.iter().zip(&y).map(|(a, b)| self.together(&[a, b], Ty::Text, at, of)).collect();
                    let side = |k: usize| bx(Expr::Func("row".into(), both.iter().map(|p| p[k].clone()).collect()));
                    return Expr::Binary(o.clone(), side(0), side(1));
                }
                let mut x = self.together(&[a, b], none, at, of);
                if at == At::Compare && matches!(o.as_str(), "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=") {
                    self.for_side(a, o, b, of);
                    for (branch, other) in [(a, b), (b, a)] {
                        if matches!(&**other, Expr::Func(n, _) if n == "nullif") && matches!(date_kind(other, of), Some(Kind::Date | Kind::DateTime { .. })) {
                            if let Some(p) = marked(branch).and_then(|i| self.out.get_mut(i)) { p.at = At::MomentComparison; }
                        }
                        if date_kind(other, of).is_none() {
                            self.json_comparison(branch, of, super::json_number(other, of));
                        }
                    }
                }
                let b = x.pop().unwrap_or(Expr::Lit(Lit::Null));
                Expr::Binary(o.clone(), bx(x.pop().unwrap_or(Expr::Lit(Lit::Null))), bx(b))
            }
            Expr::In { e, list, not } => {
                if let [Expr::Subquery(_)] = list.as_slice() {
                    return Expr::In { e: bx(self.settle(e, Some(Ty::Text), At::Compare, of)), list: vec![self.settle(&list[0], None, At::Value, of)], not: *not };
                }
                if let Some(x) = row(e) {
                    for (k, x) in x.iter().enumerate() {
                        let rows: Vec<Vec<Expr>> = list.iter().filter_map(row).collect();
                        let all: Vec<&Expr> = std::iter::once(x).chain(rows.iter().filter_map(|r| r.get(k))).collect();
                        self.together(&all, Ty::Text, At::Compare, of);
                    }
                    return Expr::In { e: e.clone(), list: Vec::new(), not: *not };
                }
                let mut x = self.together(&std::iter::once(&**e).chain(list).collect::<Vec<_>>(), Ty::Text, At::Compare, of);
                // The initial prepare borrows the column's temporal type.
                // A reprepare with an invalid value can release it.
                if list.len() > 1 && matches!(e.as_ref(), Expr::Col(..)) {
                    let ty = self.ty(e, of);
                    if ty == Ty::Time && list.iter().any(|v| !super::is_steady(v) && self.ty(v, of) == Ty::Time)
                        && list.iter().all(|v| matches!(v, Expr::Lit(_)) || self.ty(v, of) == Ty::Time) {
                        for i in list.iter().filter_map(marked) {
                            if let Some(p) = self.out.get_mut(i) { p.asked = Asked::RowClock; }
                        }
                    }
                    let mixed = match ty {
                        Ty::Date => list.iter().any(|v| num_kind(v, of).is_some() || matches!(v, Expr::Unary("-", _) | Expr::Lit(Lit::Bool(_)))),
                        Ty::Time => list.iter().any(crate::binfn::is_hex),
                        _ => false,
                    };
                    if mixed {
                        for item in list {
                            let values = result_arms(item).unwrap_or_else(|| vec![item]);
                            if values.iter().all(|x| marked(x).is_some()) {
                                for i in values.into_iter().filter_map(marked) {
                                    if let Some(p) = self.out.get_mut(i) {
                                        // IF and CASE read each arm as a TIME. A failed
                                        // conversion is NULL before the list is searched.
                                        // Only a direct clock marker shares the list's
                                        // treatment of invalid text as midnight.
                                        p.at = if ty == Ty::Time && marked(item).is_none() {
                                            At::Compare
                                        } else { At::TemporalList };
                                        p.ty = ty;
                                    }
                                }
                            }
                        }
                    }
                }
                // A marker compared with a TIME returned by NULLIF
                // acquires that type even alongside a calendar member.
                // A quoted literal retains its independent string type.
                let operands = || std::iter::once(&**e).chain(list);
                if operands().find(|x| marked(x).is_none()).is_some_and(|x| matches!(x, Expr::Func(n, a) if n == "nullif" && a.len() == 2
                    && !Self::open(&a[0]) && self.ty(&a[0], of) == Ty::Time))
                    && operands().any(|x| matches!(date_kind(x, of), Some(Kind::Date | Kind::DateTime { .. }))) {
                    for i in operands().filter_map(marked) {
                        if let Some(p) = self.out.get_mut(i) { p.ty = Ty::Time; p.at = At::ReturnedClock; }
                    }
                }
                if let Some(i) = marked(e) {
                    if list.first().is_some_and(|v| matches!(v, Expr::Func(n, a) if n == "nullif"
                        && a.first().is_some_and(|x| whole::is_year(x, of))))
                        && list.iter().any(|v| matches!(date_kind(v, of), Some(Kind::Time { .. }))) {
                        if let Some(p) = self.out.get_mut(i) { p.ty = Ty::Int; p.at = At::ReturnedYear; }
                    }
                }
                // A DATETIME NULLIF gives a direct list marker its
                // DATETIME type. Invalid text casts to NULL in a permissive
                // statement and warns in a strict write. DATE differs.
                if matches!(e.as_ref(), Expr::Func(n, a) if n == "nullif" && a.len() == 2
                    && !Self::open(&a[0]) && self.ty(&a[0], of) == Ty::DateTime) {
                    for i in list.iter().filter_map(marked) {
                        if let Some(p) = self.out.get_mut(i) { p.ty = Ty::DateTime; }
                    }
                }
                // A direct marker beside a JSON arm is a document even
                // in a list with more than one comparison type. After a
                // numeric bind, a mixed list reads each operand in order.
                if list.iter().any(|x| super::json_number(x, of) || matches!(x, Expr::Lit(Lit::Str(_))) || is_json(x, of)) {
                    self.json_comparison(e, of, list.iter().all(|x| super::json_number(x, of)));
                }
                // A floating-point probe reads every numeric branch as
                // DOUBLE. Only direct result markers inherit this request.
                // The arguments of a nested function have their own type.
                if !Self::open(e) && self.ty(e, of) == Ty::Double {
                    for item in list {
                        let Some(values) = result_arms(item) else { continue };
                        if values.iter().all(|v| marked(v).is_some() || matches!(v, Expr::Lit(Lit::Null)) || num_kind(v, of).is_some()) {
                            for i in values.into_iter().filter_map(marked) {
                                if let Some(p) = self.out.get_mut(i).filter(|p| p.at == At::Branch && matches!(p.ty, Ty::Int | Ty::Dec | Ty::Double)) {
                                    p.asked = Asked::FloatList;
                                }
                            }
                        }
                    }
                }
                let list = x.split_off(1);
                Expr::In { e: bx(x.remove(0)), list, not: *not }
            }
            Expr::Between { e, lo, hi, not } => {
                // (A text and a number: all three are compared as numbers, so the
                // number says what the parameter is, wherever it stands.)
                let (es, mut at) = ([&**e, &**lo, &**hi], [0, 1, 2]);
                let known: Vec<(usize, Ty)> = (0..3).filter(|&i| !Self::open(es[i])).map(|i| (i, self.ty(es[i], of))).collect();
                if let [(a, Ty::Text), (b, Ty::Int | Ty::Dec | Ty::Double)] = known[..] {
                    at.swap(a, b);
                }
                // With a numeric operand a later text is still compared as
                // a number, even if an earlier value was a timestamp.
                // Only two known columns can establish the range context.
                // Parameters inside a function take their type there.
                let columns = known.iter().filter(|(i, _)| matches!(es[*i], Expr::Col(..))).count();
                // A range with a day and a clock or a missing endpoint
                // gives its parameter a temporal comparison type.
                let place = match known.as_slice() {
                    [(_, Ty::Date | Ty::DateTime), (i, ty)] | [(i, ty), (_, Ty::Date | Ty::DateTime)]
                        if *ty == Ty::Time || matches!(es[*i], Expr::Lit(Lit::Null)) => At::DayBound,
                    _ if columns == 2 && known.iter().all(|(_, t)| matches!(t, Ty::Text | Ty::Date | Ty::DateTime | Ty::Time)) => At::Range,
                    _ => At::Compare,
                };
                let x = self.together(&at.map(|i| es[i]), Ty::Text, place, of);
                for e in es {
                    if marked(e).and_then(|i| self.out.get(i)).is_some_and(|p| matches!(p.column, Some(Reads::Year(_)))) {
                        self.beside_year(e, Side::Between);
                    }
                }
                if matches!(&**e, Expr::Func(n, _) if n == "nullif") && matches!(date_kind(e, of), Some(Kind::Date | Kind::DateTime { .. })) {
                    for (bound, other) in [(lo, hi), (hi, lo)] {
                        if matches!(date_kind(other, of), Some(Kind::Date | Kind::DateTime { .. })) {
                            if let Some(p) = marked(bound).and_then(|i| self.out.get_mut(i)) { p.at = At::MomentComparison; }
                        }
                    }
                }
                if matches!(**e, Expr::Col(..)) && self.ty(e, of) == Ty::Time {
                    for (bound, other) in [(lo, hi), (hi, lo)] {
                        if crate::binfn::is_hex(other) {
                            if let Some(p) = marked(bound).and_then(|i| self.out.get_mut(i)) { p.at = At::BinaryClock; }
                        }
                    }
                }
                let x = at.map(|i| bx(x[i].clone()));
                let [e, lo, hi] = x;
                Expr::Between { e, lo, hi, not: *not }
            }
            Expr::Like { e, pat, not } => Expr::Like { e: bx(self.stays(e, Ty::Text, At::Value, of)), pat: bx(self.stays(pat, Ty::Text, At::Value, of)), not: *not },
            Expr::Is { e, what, not } => Expr::Is { e: bx(self.settle(e, Some(if *what == Lit::Null { Ty::Text } else { Ty::Int }), At::Value, of)), what: what.clone(), not: *not },
            Expr::Case { operand, arms, otherwise } => {
                let asked = std::mem::take(&mut self.asked);
                let whens: Vec<Expr> = match operand {
                    Some(o) => self.together(&std::iter::once(&**o).chain(arms.iter().map(|x| &x.0)).collect::<Vec<_>>(), Ty::Text, At::Compare, of),
                    None => arms.iter().map(|x| self.settle(&x.0, Some(Ty::Text), At::Value, of)).collect(),
                };
                // In a simple CASE a marker in WHEN follows a typed
                // numeric WHEN. A literal text WHEN keeps its own type.
                if operand.as_deref().is_some_and(|x| crate::query::whole::number_as_text(x, of))
                    && arms.iter().any(|(x, _)| !Self::open(x) && matches!(self.ty(x, of), Ty::Int | Ty::Dec | Ty::Double)) {
                    for (w, _) in arms {
                        if let Some(p) = marked(w).and_then(|i| self.out.get_mut(i)) {
                            if p.ty == Ty::Text { p.ty = Ty::Double; }
                        }
                    }
                }
                self.asked = asked;
                let mut vals = self.together(&arms.iter().map(|x| &x.1).chain(otherwise.as_deref()).collect::<Vec<_>>(), want.unwrap_or(Ty::Text), At::Branch, of);
                let last = otherwise.as_ref().and_then(|_| vals.pop());
                let skip = usize::from(operand.is_some());
                Expr::Case { operand: operand.as_ref().map(|_| bx(whens[0].clone())), arms: whens.iter().skip(skip).cloned().zip(vals).collect(), otherwise: last.map(bx) }
            }
            Expr::Cast { e, ty } => {
                let to = match crate::eval::cast_kind(ty) {
                    Some(Kind::Time { .. }) => Ty::DateTime,
                    Some(Kind::Text { .. }) | None if ty.starts_with("binary") => Ty::Bytes,
                    Some(k) => column_ty(&k),
                    None => Ty::Text,
                };
                Expr::Cast { e: bx(self.stays(e, to, At::Value, of)), ty: ty.clone() }
            }
            Expr::Json { e, path, unquote } => Expr::Json { e: bx(self.settle(e, Some(Ty::Json), At::Value, of)), path: path.clone(), unquote: *unquote },
            Expr::Subquery(sub) => self.select(sub, &[of], &[], None).map_or(Expr::Lit(Lit::Null), |s| Expr::Subquery(Box::new(s.0))),
            Expr::Exists(sub) => self.select(sub, &[of], &[], None).map_or(Expr::Lit(Lit::Null), |s| Expr::Exists(Box::new(s.0))),
            Expr::Func(n, a) => Expr::Func(n.clone(), self.arguments(n, a, want, at, of)),
            e => e.clone(),
        }
    }

    fn arguments(&mut self, n: &str, a: &[Expr], want: Option<Ty>, at: At, of: &Sources) -> Vec<Expr> {
        let settle = |me: &mut Self, e: &Expr, ty: Ty| me.stays(e, ty, At::Value, of);
        if let Some(k) = alike(n).filter(|k| a.len() > *k) {
            let (none, at) = match n {
                "mod" => (want.unwrap_or(Ty::Double), At::Sum),
                "if" => (want.unwrap_or(Ty::Text), At::Branch),
                "timediff" => (Ty::Text, At::Apart),
                "field" | "json_overlaps" => (Ty::Text, At::Compare),
                "nullif" => (want.unwrap_or(Ty::Text), At::Branch),
                _ => (want.unwrap_or(Ty::Text), At::Among),
            };
            // (Its second one is only compared with the first: NULLIF(t, ?) given
            // 5 is t = 5.)
            if n == "nullif" && a.len() == 2 && marked(&a[0]).is_none() && marked(&a[1]).is_some() {
                let first = self.ty(&a[0], of);
                let place = if matches!(first, Ty::Date | Ty::DateTime | Ty::Time) { At::NullIfMoment } else { At::Compare };
                let args = vec![self.settle(&a[0], want, At::Branch, of), self.stays(&a[1], first, place, of)];
                if crate::query::whole::is_year(&a[0], of) {
                    if let Some(p) = marked(&a[1]).and_then(|i| self.out.get_mut(i)) { p.year = true; }
                }
                return args;
            }
            let asked = std::mem::take(&mut self.asked);
            let mut out: Vec<Expr> = a[..k].iter().map(|e| settle(self, e, Ty::Int)).collect();
            self.asked = asked;
            // A text column after a COALESCE marker contributes to
            // its type even if the first column was numeric.
            if n == "coalesce" && a.iter().any(|x| matches!(x, Expr::Col(..)) && self.ty(x, of) == Ty::Text) {
                out.extend(a[k..].iter().map(|x| if marked(x).is_some() {
                    self.stays(x, Ty::Text, At::Branch, of)
                } else { self.settle(x, None, at, of) }));
            } else {
                out.extend(self.together(&a[k..].iter().collect::<Vec<_>>(), none, at, of));
            }
            if matches!(n, "least" | "greatest") {
                for x in a {
                    if let Some(p) = marked(x).and_then(|i| self.out.get_mut(i)) {
                        if p.at == At::Among && p.ty == Ty::Date { p.at = At::DateExtremum; }
                    }
                }
            }
            // (Its answer is the first one, whatever the other is.)
            if let Some(p) = marked(&a[0]).filter(|_| n == "nullif").and_then(|i| self.out.get_mut(i)) {
                p.beside = false;
                if matches!(p.ty, Ty::Int | Ty::Dec | Ty::Double) { p.asked = Asked::Number; }
            }
            return out;
        }
        match (n, a) {
            // (date, number, unit), however it was written.
            ("date_add" | "date_sub" | "adddate" | "subdate", [d, x, Expr::Lit(Lit::Str(u))]) => {
                let (d, x) = (settle(self, d, of_date(u)), self.settle(x, Some(of_count(u)), count_at(u), of));
                vec![d, x, a[2].clone()]
            }
            ("adddate" | "subdate", [d, x]) => vec![settle(self, d, Ty::Date), settle(self, x, Ty::Int)],
            ("timestampadd", [Expr::Lit(Lit::Str(u)), x, d]) => {
                let (x, d) = (self.settle(x, Some(of_count(u)), count_at(u), of), settle(self, d, of_date(u)));
                vec![a[0].clone(), x, d]
            }
            ("lag" | "lead", [x, rest @ ..]) => {
                let x = self.settle(x, None, at, of);
                let ty = self.ty(&x, of);
                std::iter::once(x).chain(rest.iter().enumerate().map(|(i, e)| settle(self, e, if i == 0 { Ty::Int } else { ty }))).collect()
            }
            // (What the parser puts round another keeps its type.)
            ("max" | "min", _) if at == At::Value => a.iter().map(|e| self.settle(e, want, At::Among, of)).collect(),
            (window::OVER | crate::eval::SCALE | "any_value" | "max" | "min", _) => a.iter().map(|e| self.settle(e, want, at, of)).collect(),
            ("count" | window::PART | window::ORDER | window::SPEC, _) => a.iter().map(|e| self.settle(e, None, At::Value, of)).collect(),
            ("collate", [e, rest @ ..]) => std::iter::once(self.stays(e, Ty::Text, At::Value, of)).chain(rest.iter().cloned()).collect(),
            // (These look at what the value is.)
            ("hex" | "json_quote" | "json_array" | "json_object", _) => a.iter().map(|e| self.settle(e, Some(Ty::Text), At::Among, of)).collect(),
            // (Of a value that is one of several it takes the number.)
            ("group_concat", _) if !a.iter().any(Self::open) => a.iter().map(|e| self.settle(e, Some(Ty::Text), At::Value, of)).collect(),
            _ => a.iter().enumerate().map(|(i, e)| self.stays(e, argument(n, i, a.len()), argument_at(n, i, a), of)).collect(),
        }
    }
}

fn of_date(unit: &str) -> Ty {
    if crate::dates::whole_days(unit) { Ty::Date } else { Ty::DateTime }
}

fn count_at(unit: &str) -> At {
    if unit == "second" { At::Seconds } else { At::Value }
}

fn of_count(unit: &str) -> Ty {
    match unit {
        "second" => Ty::Dec,
        u if u.contains('_') => Ty::Text,
        _ => Ty::Int,
    }
}

/// What a value of the type would be sent as.
fn natural(sent: Sent, was: Ty) -> Ty {
    match sent {
        Sent::Null => was,
        Sent::Int => Ty::Int,
        Sent::Dec => Ty::Dec,
        Sent::Double => Ty::Double,
        Sent::Text | Sent::Bytes => Ty::Text,
        Sent::Date => Ty::Date,
        Sent::DateTime => Ty::DateTime,
        Sent::Time => Ty::Time,
    }
}

/// The type a value has once it is made one of `ty`: another than `ty` if it
/// cannot be.
fn becomes(ty: Ty, sent: Sent, v: &str) -> Ty {
    let text = matches!(sent, Sent::Text | Sent::Bytes);
    match (ty, sent) {
        (_, Sent::Null) => ty,
        (Ty::Int, Sent::Double) => {
            if v.parse::<f64>().is_ok_and(|f| f.fract() == 0.0 && f.abs() < 9.2e18) { Ty::Int } else { Ty::Double }
        }
        (Ty::Int, _) if text => match leading_number(v).0 {
            Some(n) if n.starts_with('-') || n.contains(['.', 'e', 'E']) || n.trim_start_matches('+').parse::<u64>().is_err() => Ty::Dec,
            _ => Ty::Int,
        },
        (Ty::Int, _) => natural(sent, ty),
        (Ty::Dec, Sent::Int | Sent::Dec) => Ty::Dec,
        (Ty::Dec, _) if !text => natural(sent, ty),
        (Ty::Text | Ty::Bytes, _) if !text => natural(sent, ty),
        (Ty::Date, _) if text => {
            let v = crate::dates::cast_date(&Value::Text(v.into()), Some(6));
            if v.to_text().is_some_and(|t| !t.ends_with(" 00:00:00.000000")) { Ty::DateTime } else { Ty::Date }
        }
        (Ty::Date, Sent::Time) => Ty::Time,
        (Ty::Date, Sent::DateTime | Sent::Int | Sent::Dec | Sent::Double) => Ty::DateTime,
        _ => ty,
    }
}

/// The value without its quotes.
pub(super) fn bare(sent: Sent, lit: &str) -> std::borrow::Cow<'_, str> {
    if !matches!(sent, Sent::Text | Sent::Bytes | Sent::Date | Sent::DateTime | Sent::Time) {
        return lit.trim_start_matches('(').trim_end_matches(')').into();
    }
    if let Some(h) = lit.strip_prefix("X'").and_then(|h| h.strip_suffix('\'')) {
        return String::from_utf8_lossy(&unhex(h).unwrap_or_default()).into_owned().into();
    }
    match crate::lexer::tokenize(lit).ok().and_then(|t| t.into_iter().next()).map(|t| t.tok) {
        Some(crate::lexer::Tok::Str(s)) => s.into(),
        _ => lit.into(),
    }
}

/// The literals of the values (`lits`, sent as `sent`) of one execution.
/// `held`: the types the parameters have since a value was of another kind;
/// `again`: a table has changed since, too.
pub fn write(params: &[Param], held: &mut Option<Vec<Ty>>, sent: &[Sent], lits: &[String], again: bool) -> Vec<String> {
    write_in_mode(params, held, sent, lits, again, crate::session::DEFAULT_SQL_MODE)
}

/// A bound that acquired a temporal type uses the execution's date modes.
pub fn write_in_mode(params: &[Param], held: &mut Option<Vec<Ty>>, sent: &[Sent], lits: &[String], again: bool, mode: &str) -> Vec<String> {
    let types: Vec<Ty> = params.iter().enumerate().map(|(i, p)| held.as_ref().and_then(|h| h.get(i).copied()).unwrap_or(p.ty)).collect();
    // (A long text that stays one is not looked at.)
    let vals: Vec<std::borrow::Cow<str>> = lits.iter().enumerate().map(|(i, l)| if params[i].at == At::Column && matches!(sent[i], Sent::Text | Sent::Int | Sent::Bytes) && !(matches!(types[i], Ty::Int | Ty::Dec | Ty::Double) && (sent[i] == Sent::Text || params[i].column == Some(Reads::Bits) && sent[i] == Sent::Bytes)) || !matches!(params[i].at, At::Column | At::Sum | At::Ratio | At::Apart | At::NullIfMoment) && matches!((types[i], sent[i]), (Ty::Text | Ty::Bytes | Ty::Json, Sent::Text | Sent::Bytes)) { "".into() } else { bare(sent[i], l) }).collect();
    // An inferred DATE reads the calendar fields, including a zero
    // month or an impossible day. Zero and a number containing a clock
    // instead establish DATETIME(6) for subsequent executions.
    let numeric_day = |i: usize| {
        if params[i].at != At::DateExtremum || !matches!(sent[i], Sent::Int | Sent::Dec | Sent::Double) {
            return None;
        }
        let n = vals[i].parse::<f64>().ok()?;
        let digits = n.trunc().to_string();
        if (0.0..1.0).contains(&n) || n >= 100_000_000.0 && crate::dates::comparison_date(&digits, &Kind::Date).is_some() {
            return None;
        }
        Some(crate::dates::list_date(&digits, &Kind::Date, false))
    };
    let mut now: Vec<Ty> = (0..lits.len()).map(|i| if params[i].at == At::Column {
        // (A YEAR's stays what a DOUBLE or DECIMAL made of it, that of a BIT,
        // ENUM or SET what any number did.)
        match sent[i] {
            Sent::Double if params[i].column.is_some() => Ty::Double,
            Sent::Dec if params[i].column.is_some() => Ty::Dec,
            Sent::Int if params[i].column == Some(Reads::Bits) && !matches!(types[i], Ty::Dec | Ty::Double) => Ty::Int,
            _ if again => params[i].ty,
            _ => types[i],
        }
    } else { match (types[i], sent[i], params[i].at) {
                // (Beside a YEAR 1.0 is a DOUBLE from then on, no integer.)
                (_, Sent::Double, At::Compare) if matches!(params[i].column, Some(Reads::Year(_))) => Ty::Double,
                (_, Sent::Text | Sent::Bytes, At::Compare) if !again && matches!(params[i].column, Some(Reads::Year(_))) => types[i],
                (Ty::Int, Sent::Dec, At::Compare) if matches!(params[i].column, Some(Reads::Year(_))) => Ty::Dec,
                // Repreparing after a table change starts from the field
                // again. A failed temporal binding then compares as text.
                (_, Sent::Double | Sent::Dec | Sent::Int, At::DateExtremum) if again => match numeric_day(i) {
                    Some(Some(_)) if vals[i].parse::<f64>().is_ok_and(|n| n >= 101.0) => Ty::Date,
                    Some(_) => Ty::Text,
                    None => Ty::DateTime,
                },
                (Ty::Text, _, At::DateExtremum) => Ty::Text,
                (Ty::Date, _, At::DateExtremum) if numeric_day(i).is_some() => Ty::Date,
                // After reprepare with a value that was no date the
                // comparison reads a text, even after another number.
                (Ty::Text, _, At::NullIfMoment) if params[i].ty == Ty::Date => Ty::Text,
                // A temporal value sent to a range supersedes an earlier number.
                (_, Sent::Date | Sent::DateTime | Sent::Time, At::Range) if matches!(params[i].ty, Ty::Text | Ty::Date | Ty::DateTime) => natural(sent[i], types[i]),
                // (A date in place of a DOUBLE result is a text.)
                (Ty::Double, Sent::Date | Sent::DateTime | Sent::Time, At::Among | At::Branch) => natural(sent[i], types[i]),
                // (Where a text or a date is taken, that is what the next one is.)
                (Ty::Text | Ty::Date, Sent::Int | Sent::Dec | Sent::Double, At::Among | At::Branch | At::Value) if params[i].beside && types[i] == params[i].ty => types[i],
                // (COALESCE(date, ?): a number before does not make the text after it one.)
                (Ty::Int | Ty::Dec | Ty::Double, Sent::Text, At::Among | At::Branch) if params[i].beside && matches!(params[i].ty, Ty::Date | Ty::DateTime | Ty::Time) => if params[i].ty == Ty::Date { Ty::Text } else { params[i].ty },
                // A number sent in place of the inferred JSON branch
                // changes the type kept for later text and NULL values.
                (Ty::Json, Sent::Int | Sent::Dec | Sent::Double, At::Branch) if matches!(params[i].asked, Asked::JsonComparison { .. }) => natural(sent[i], types[i]),
                (Ty::Int | Ty::Dec, Sent::Double, _) if params[i].year => Ty::Double,
                // (A number with a point has been one of an INT's kind before.)
                (Ty::Dec, Sent::Double, _) if params[i].ty == Ty::Int && becomes(Ty::Int, sent[i], &vals[i]) == Ty::Int => Ty::Dec,
                (Ty::Int, Sent::Text | Sent::Bytes, at) if params[i].year && at != At::Ratio => Ty::Int,
                _ => becomes(types[i], sent[i], &vals[i]),
            } }).collect();
    let kept = !again && now == types;
    if !kept {
        // (Prepared again, a text is what it looks like: a number, a date, or a text.)
        for (i, ty) in now.iter_mut().enumerate() {
            // When the table changes, a text timestamp with a clock
            // leaves a DATETIME. A date alone leaves a text comparison.
            if again && params[i].at == At::DayBound && params[i].ty == Ty::Time && sent[i] == Sent::Text {
                let v = vals[i].trim();
                if !v.contains('T') && crate::dates::has_clock(v) {
                    *ty = Ty::DateTime;
                    continue;
                }
                if v.len() >= 8 && (v.contains('-') || v.bytes().all(|b| b.is_ascii_digit()))
                    && !no_moment(Ty::DateTime, sent[i], v) {
                    *ty = Ty::Text;
                    continue;
                }
            }
            // On a table change retain the temporal comparison when
            // the value still supplies complete date parts. It need
            // not be a day that can be stored on the calendar.
            if params[i].at == At::DayBound && again && matches!(params[i].ty, Ty::Date | Ty::DateTime)
                && crate::dates::range_parameter(&vals[i]).is_some() {
                *ty = params[i].ty;
                continue;
            }
            if params[i].at == At::TemporalList && again {
                let v = &vals[i];
                // A numeric zero still denotes a zero DATE. Releasing its
                // type here would also change the next execution.
                let zero = params[i].ty == Ty::Date && matches!(sent[i], Sent::Int | Sent::Dec | Sent::Double)
                    && v.parse::<f64>() == Ok(0.0);
                if zero {
                    *ty = Ty::DateTime;
                    continue;
                }
                // With a binary member the initial TIME binding drops
                // the day. A reprepare with a timestamp keeps it.
                if params[i].ty == Ty::Time && matches!(sent[i], Sent::Text | Sent::Bytes) && crate::dates::has_clock(v) {
                    *ty = Ty::DateTime;
                    continue;
                }
                if no_moment(params[i].ty, sent[i], v) {
                    *ty = natural(sent[i], params[i].ty);
                    continue;
                }
            }
            if params[i].at == At::DayBound && again && no_moment(params[i].ty, sent[i], &vals[i]) {
                // A date with a zero day or month still fits DATE.
                // Otherwise a non-date can leave a text or a number.
                *ty = if matches!(params[i].ty, Ty::Date | Ty::DateTime) && sent[i] == Sent::Text && partial_day(&vals[i]) {
                    Ty::Date
                } else { natural(sent[i], params[i].ty) };
                continue;
            }
            // (After a change of its table a NULL lets go of the type it had.)
            if sent[i] == Sent::Null && (again || matches!(params[i].at, At::Among | At::Branch)) {
                *ty = params[i].ty;
            }
            // (A type of a day is of the table before: '1.50' and 1.5 are none.)
            let moment = |t: Ty| matches!(t, Ty::Date | Ty::DateTime | Ty::Time);
            if again && matches!(params[i].at, At::Among | At::Branch) && moment(*ty) && !moment(params[i].ty) && no_moment(*ty, sent[i], &vals[i]) {
                *ty = becomes(params[i].ty, sent[i], &vals[i]);
            }
            if again && (params[i].dated.is_some() || params[i].at == At::Range && params[i].ty == Ty::Text) && no_moment(*ty, sent[i], &vals[i]) {
                *ty = params[i].ty;
                continue;
            }
            if again && params[i].at == At::DateExtremum && sent[i] == Sent::Text {
                *ty = if crate::dates::range_parameter(&vals[i]).is_some() || !no_moment(Ty::Date, sent[i], &vals[i]) {
                    becomes(Ty::Date, sent[i], &vals[i])
                } else { Ty::Text };
                continue;
            }
            if again && params[i].at == At::NullIfMoment && params[i].ty == Ty::Date && sent[i] != Sent::Null {
                let v = &vals[i];
                let number = matches!(sent[i], Sent::Int | Sent::Dec | Sent::Double);
                let zero = number && v.parse::<f64>() == Ok(0.0);
                let date = zero || crate::dates::range_parameter(v).is_some() || !no_moment(Ty::Date, sent[i], v);
                *ty = if date { becomes(Ty::Date, sent[i], v) } else { Ty::Text };
            }
            // On reprepare a full timestamp string keeps its day.
            // A number outside TIME keeps its numeric type instead
            // of being clipped to the largest representable clock.
            if again && params[i].at == At::BinaryClock && sent[i] != Sent::Null {
                let v = &vals[i];
                *ty = if matches!(sent[i], Sent::Text | Sent::Bytes) && crate::dates::has_clock(v) {
                    Ty::DateTime
                } else if no_moment(Ty::Time, sent[i], v) {
                    natural(sent[i], Ty::Time)
                } else { Ty::Time };
            }
            // A timestamp sent as the table is prepared again leaves a
            // DATETIME beside a TIME. Later values keep that comparison.
            if again && params[i].at == At::NullIfMoment && params[i].ty == Ty::Time && sent[i] != Sent::Null {
                let v = &vals[i];
                if crate::dates::has_clock(v) {
                    *ty = Ty::DateTime;
                } else if no_moment(Ty::Time, sent[i], v) || v.contains('-') && !v.contains(':') && crate::dates::cast_date(&Value::Text(v.to_string()), None) != Value::Null {
                    // Reprepare with a value outside TIME leaves the value's
                    // own type for subsequent executions, including text.
                    *ty = natural(sent[i], *ty);
                }
            }
            if sent[i] != Sent::Text {
                // (COALESCE(date, 8) is a text.)
                if matches!((params[i].at, params[i].ty, sent[i]), (At::Among | At::Branch, Ty::Date | Ty::DateTime | Ty::Time, Sent::Int | Sent::Dec | Sent::Double)) {
                    // (After a change 20240506 is still a day.)
                    let day = again && params[i].ty != Ty::Time && crate::dates::cast_date(&crate::value::parse_number(&vals[i]).unwrap_or(Value::Null), Some(6)) != Value::Null;
                    *ty = if day { Ty::Date } else { natural(sent[i], *ty) };
                }
                continue;
            }
            let v = &*vals[i];
            let day = v.len() >= 10 && v.as_bytes()[4] == b'-';
            match (params[i].at, params[i].ty) {
                // Beside YEAR the first preparation takes a text as an
                // integer. When the table has changed the bound value
                // supplies its own type, even for a string of digits.
                (At::Among | At::Branch, Ty::Int) if again && params[i].year && *ty == Ty::Int => *ty = Ty::Text,
                // (Then a text that is no number is one from there on, also
                // where the column was a number before.)
                // A partial day fits DATE even if it does not fit DATETIME.
                (At::Range, Ty::Date | Ty::DateTime) if again && partial_day(v) => *ty = Ty::Date,
                (At::Range, Ty::Date | Ty::DateTime) if again && no_moment(*ty, sent[i], v) => *ty = Ty::Text,
                (At::Compare | At::Range, _) if again && matches!(*ty, Ty::Int | Ty::Dec | Ty::Double) && !matches!(leading_number(v), (Some(_), false)) => *ty = Ty::Text,
                (At::Start | At::Apart, Ty::Time) => {
                    let time = !day && crate::dates::cast_time(&Value::Text(v.into()), 6) != Value::Null;
                    *ty = if day && v.len() > 10 { Ty::DateTime } else if time { Ty::Time } else { Ty::Text };
                }
                (At::Branch | At::Value, Ty::Text) if !matches!(leading_number(v), (Some(_), false)) => *ty = Ty::Text,
                // (After a change so is '2024-5-6': as sent only what is no date.)
                (At::Among | At::Branch, Ty::Date | Ty::DateTime) if again && !day && crate::dates::cast_date(&Value::Text(v.into()), Some(6)) != Value::Null => {
                    *ty = if v.trim().contains([' ', 'T']) { Ty::DateTime } else { Ty::Date };
                }
                (At::Among | At::Branch | At::Clock, Ty::DateTime) if day && v.len() == 10 => *ty = Ty::Date,
                (At::Among | At::Branch, Ty::Date) if again && *ty == Ty::DateTime && day && v.len() == 10 => *ty = Ty::Date,
                (At::Among | At::Branch, Ty::Date | Ty::DateTime | Ty::Time) if match params[i].ty {
                    Ty::Time => day && v.len() == 10 || crate::dates::cast_time(&Value::Text(v.into()), 6) == Value::Null,
                    _ => !day || crate::dates::cast_date(&Value::Text(v.into()), Some(6)) == Value::Null,
                } => *ty = Ty::Text,
                (At::Among | At::Branch | At::Sum | At::Ratio, Ty::Int | Ty::Dec | Ty::Double) if !matches!(leading_number(v), (Some(_), false)) => {
                    *ty = if matches!(params[i].at, At::Sum | At::Ratio) { Ty::Double } else { Ty::Text };
                }
                _ => {}
            }
        }
    }
    let types = if kept { types } else { held.insert(now).clone() };
    (0..lits.len())
        .map(|i| {
            // (A text by an earlier value, beside a number: read as one all the
            // same. `? BETWEEN y AND d` given 'x' found nothing after a change.)
            let p = &params[i];
            // Bytes that are no text are no number either: not the one that
            // their hexadecimal literal is. (A BIT finds them by its index.)
            let strict = !p.reads && mode.contains("STRICT");
            if p.at == At::Compare && matches!(sent[i], Sent::Text | Sent::Bytes) && matches!((p.ty, types[i]), (Ty::Int | Ty::Dec | Ty::Double, Ty::Int | Ty::Dec | Ty::Double))
                && as_text(&lits[i]).starts_with("X'") && p.column != Some(Reads::Year(Side::Listed)) && (p.column != Some(Reads::BesideBits(true)) || strict && types[i] != Ty::Dec) {
                return literal(types[i], &Param { column: None, ..p.clone() }, sent[i], "'\u{fffd}'", "\u{fffd}");
            }
            // (A strict write refuses a text that is not the number asked for.)
            if p.at == At::Compare && strict && matches!(sent[i], Sent::Text | Sent::Bytes) {
                let v = bare(sent[i], &lits[i]);
                match p.column {
                    Some(Reads::Year(side)) if side != Side::Between && types[i] == Ty::Int && matches!(leading_number(&v), (Some(n), false) if n.parse::<f64>().is_ok_and(|f| f.fract() != 0.0)) => {
                        return format!("CAST({} AS SIGNED)", as_text(&lits[i]));
                    }
                    Some(Reads::BesideBits(true)) if leading_number(&v).0.is_none() => {
                        return literal(types[i], &Param { column: None, ..p.clone() }, sent[i], &lits[i], &v);
                    }
                    _ => {}
                }
            }
            let number = types[i] == Ty::Text && matches!(p.at, At::Compare | At::Range) && p.dated.is_none() && matches!(sent[i], Sent::Text | Sent::Bytes) && matches!(p.ty, Ty::Int | Ty::Dec | Ty::Double);
            if number {
                let v = bare(sent[i], &lits[i]);
                return literal(becomes(p.ty, sent[i], &v), p, sent[i], &lits[i], &v);
            }
            // Even when the previous execution left the parameter
            // as text, a partial day beside DATE is still a DATE.
            if p.at == At::Range && p.ty == Ty::Date && types[i] == Ty::Text && sent[i] == Sent::Text {
                let v = bare(sent[i], &lits[i]);
                if partial_day(&v) {
                    return literal(Ty::Date, p, sent[i], &lits[i], &v);
                }
            }
            if p.at == At::TemporalList && p.ty == Ty::Date && matches!(types[i], Ty::Date | Ty::DateTime)
                && matches!(sent[i], Sent::Int | Sent::Double | Sent::Dec) {
                if vals[i].parse::<f64>() == Ok(0.0) {
                    return "CAST('0000-00-00' AS DATE)".into();
                }
                // A partial calendar date retains its components in DATE.
                // A DATETIME cast would discard the whole value.
                if vals[i].len() <= 8 && partial_day(&vals[i]) {
                    return format!("CAST({} AS DATE)", lits[i]);
                }
            }
            if p.day_bound() && matches!(types[i], Ty::Time | Ty::Date | Ty::DateTime)
                && matches!(sent[i], Sent::Double | Sent::Dec | Sent::Int) {
                // Beyond the TIME range MySQL can read the number as
                // YYYYMMDD, even with a three-digit year. A missing
                // month or day depends on NO_ZERO_IN_DATE at execution.
                if let Ok(n @ 8385960..=99991231) = vals[i].parse::<u32>() {
                    let day = format!("{:08}", n);
                    if (types[i] != Ty::Time || !mode.split(',').any(|m| m == "NO_ZERO_IN_DATE")) && partial_day(&day) {
                        return format!("CAST('{}' AS DATE)", day);
                    }
                }
            }
            if p.at == At::DateExtremum && matches!(sent[i], Sent::Int | Sent::Dec | Sent::Double) {
                if types[i] == Ty::Text {
                    // A text result still compares packed days. Convert
                    // from the numeric value before formatting as text.
                    if let Ok(n) = vals[i].parse::<f64>() {
                        let digits = n.trunc().to_string();
                        let day = crate::dates::list_date(&digits, &Kind::Date, false).unwrap_or(digits);
                        return format!("'{day}'");
                    }
                } else if types[i] == Ty::Date {
                    if let Some(day) = numeric_day(i) {
                        return match day {
                            Some(d) if crate::dates::range_parameter(&d).is_some() =>
                                format!("CAST('{d}' AS {})", crate::dates::RANGE_PARAMETER),
                            Some(d) => format!("DATE'{d}'"),
                            None => format!("CAST({} AS {INVALID_DAY})", lits[i]),
                        };
                    }
                } else if types[i] == Ty::DateTime {
                    let key = if vals[i].parse::<f64>() == Ok(0.0) { Some(crate::dates::zero_date(Some(6))) }
                        else { crate::dates::range_parameter(&vals[i]) };
                    if let Some(key) = key {
                        return format!("CAST('{key}' AS {})", crate::dates::RANGE_PARAMETER);
                    }
                }
            }
            if p.at == At::MomentComparison && sent[i] == Sent::Text {
                // A failed conversion at execution yields an unknown
                // comparison. A literal can fail during preparation.
                let v = bare(sent[i], &lits[i]);
                if no_moment(Ty::DateTime, sent[i], &v) || v == "0" {
                    return "NULL".into();
                }
            }
            if matches!(p.at, At::DateExtremum | At::NullIfMoment) && p.ty == Ty::Date && sent[i] == Sent::Text {
                let v = &vals[i];
                if matches!(types[i], Ty::Date | Ty::DateTime) {
                    if let Some(day) = crate::dates::range_parameter(v) {
                        // An impossible day can participate in the ordering,
                        // but can never equal a stored DATE.
                        if p.at == At::DateExtremum {
                            let key = if v.contains(':') { &day[..] } else { &day[..10] };
                            return format!("CAST('{key}' AS {})", crate::dates::RANGE_PARAMETER);
                        }
                        if !partial_day(v) { return "CAST(NULL AS DATE)".into(); }
                    }
                }
                if p.at == At::NullIfMoment && partial_day(v) {
                    return literal(Ty::Date, p, sent[i], &lits[i], v);
                }
            }
            if p.at == At::NullIfMoment && p.ty == Ty::Date {
                let v = &vals[i];
                let text = matches!(sent[i], Sent::Text | Sent::Bytes);
                if types[i] == Ty::Text {
                    // A text read as a date after reprepare compares as
                    // the zero date if invalid. The cast still warns, so a
                    // strict write stops. A partial day fits no DATETIME.
                    if text && !partial_day(v) && no_moment(Ty::Date, sent[i], v) {
                        return format!("IFNULL(CAST({} AS DATE), 0)", lits[i]);
                    }
                    return literal(Ty::DateTime, p, sent[i], &lits[i], v);
                }
                if types[i] == Ty::DateTime && text && partial_day(v) {
                    return literal(Ty::Date, p, sent[i], &lits[i], v);
                }
            }
            literal(types[i], p, sent[i], &lits[i], &vals[i])
        })
        .collect()
}

/// A stored DATE can have a zero month or day. Adding a clock to
/// such a value during comparison would turn it into an invalid DATETIME.
fn partial_day(v: &str) -> bool {
    !v.contains(':') && v.contains('0') && crate::dates::cast_date(&Value::Text(v.into()), None).to_text().is_some_and(|d| d.contains("-00"))
}

/// Is it none of the dates or times that `ty` holds?
fn no_moment(ty: Ty, sent: Sent, v: &str) -> bool {
    let v = if matches!(sent, Sent::Int | Sent::Dec | Sent::Double) { crate::value::parse_number(v).unwrap_or(Value::Null) } else { Value::Text(v.into()) };
    match ty {
        _ if sent == Sent::Null => false,
        Ty::Date | Ty::DateTime => crate::dates::cast_date(&v, Some(6)) == Value::Null,
        Ty::Time => crate::dates::cast_time(&v, 6) == Value::Null,
        _ => false,
    }
}

/// A number which failed to supply a packed day in a DATE extremum.
pub(super) const INVALID_DAY: &str = "nadb invalid day";

/// A reprepare can leave a DATETIME parameter next to a TIME column.
/// Unlike a typed literal, it retains its day in this comparison.
pub(super) const BOUND_TIMESTAMP: &str = "nadb bound timestamp";
/// A re-prepared text parameter must not be folded as a SQL constant.
pub(super) const BOUND_TEXT: &str = "nadb bound text";

fn literal(ty: Ty, p: &Param, sent: Sent, lit: &str, v: &str) -> String {
    let at = if matches!(p.at, At::NullIfMoment | At::Range | At::DayBound | At::BinaryClock | At::TemporalList | At::ReturnedClock | At::ReturnedYear) { At::Compare } else { p.at };
    let text = matches!(sent, Sent::Text | Sent::Bytes);
    let temporal = |t: Ty| matches!(t, Ty::Date | Ty::DateTime | Ty::Time);
    let cast = |n: &str, digits: u8| format!("CAST({} AS DECIMAL(65,{}))", n, digits);
    // Preserve the spelling so a failed read stays distinct from
    // SQL NULL and a prior match can avoid the conversion entirely.
    if p.asked == Asked::RowClock && text {
        return as_text(lit);
    }
    if p.at == At::ReturnedYear && text {
        return format!("CAST({lit} AS SIGNED)");
    }
    if p.at == At::ReturnedClock && text && v.contains('-') && crate::dates::fit(&Value::Text(v.into()), None).is_some() {
        return format!("CAST({} AS DATETIME(6))", lit);
    }
    // A direct comparison reads a marker inferred as JSON as a
    // document. LIKE, ranges and projection still read the bound text.
    if ty == Ty::Json && at == At::Branch && p.beside && sent == Sent::Text {
        let kind = if matches!(p.asked, Asked::JsonComparison { .. }) { "JSON" } else { "CHAR" };
        return format!("CAST({} AS {})", lit, kind);
    }
    // After a numeric bind the mixed result compares as text
    // against a string or document. There is no numeric read of
    // the next string in this context.
    if matches!(p.asked, Asked::JsonComparison { numeric: false }) && text && matches!(ty, Ty::Int | Ty::Dec | Ty::Double) {
        return as_text(lit);
    }
    if at == At::Column {
        // As it is sent. (A date in a number is its digits, a Buffer its text.)
        if matches!(ty, Ty::Int | Ty::Dec | Ty::Double) && matches!(sent, Sent::Date | Sent::DateTime | Sent::Time) {
            return digits_of(v);
        }
        // After a number a text that is all one is a number for them too.
        if p.column == Some(Reads::Bits) && text && matches!(ty, Ty::Int | Ty::Dec | Ty::Double) {
            return match leading_number(v) {
                (Some(n), false) if ty == Ty::Double => n.parse::<f64>().map_or(lit.into(), |f| (f as i64).to_string()),
                (Some(n), false) => plain_decimal(n),
                _ => lit.into(),
            };
        }
        if sent == Sent::Bytes && !matches!(ty, Ty::Text | Ty::Bytes | Ty::Json) {
            // (Bytes that are no text are no number.)
            return if lit.starts_with("X'") { "'\u{fffd}'".into() } else { lit.into() };
        }
        // A text that is all a number is one before it is stored: for a column
        // of whole numbers any space may be around it. So is one that begins
        // with a number past any DOUBLE. What is no number stays the text, and
        // is read as one written in the statement. For a YEAR only a number
        // that is none of its years is, and space after another is too much.
        // Where a DOUBLE or DECIMAL came before, it is a number like those.
        if sent == Sent::Text && matches!(p.column, Some(Reads::Year(_))) && matches!(ty, Ty::Dec | Ty::Double) {
            return match leading_number(v) {
                (Some(n), false) if ty == Ty::Dec && !n.contains(['e', 'E']) => plain_decimal(n),
                (Some(n), false) if n.parse::<f64>().is_ok_and(|f| f.is_finite()) => format!("{:e}", n.parse::<f64>().unwrap_or(0.0)),
                _ => lit.into(),
            };
        }
        if sent == Sent::Double && p.column == Some(Reads::Bits) && !lit.starts_with('\'') {
            // (Cut, not rounded, and no more than a BIGINT.)
            return v.parse::<f64>().map_or(lit.into(), |f| (f as i64).to_string());
        }
        if sent == Sent::Text && ty == Ty::Int {
            let bare = v.trim_matches(crate::adjust::blank);
            let (Some(digits), more) = leading_number(bare) else { return lit.into() };
            let (n, whole) = (digits.parse::<f64>().unwrap_or(0.0), !more);
            let taken = n.is_infinite() || whole && (!matches!(p.column, Some(Reads::Year(_))) || n <= -0.5 || n.abs() >= 1e19);
            return match () {
                // (Of one past any DOUBLE only that is told, not what follows.)
                _ if bare.len() < v.len() && taken => format!("'{}'", digits),
                _ if matches!(p.column, Some(Reads::Year(_))) && whole && !v.ends_with(bare) => format!("'{} .'", v.trim_end_matches(crate::adjust::blank)),
                _ => lit.into(),
            };
        }
        // (A DOUBLE is rounded another way than a decimal, and has its own text.)
        if sent == Sent::Double && matches!(ty, Ty::Text | Ty::Bytes) {
            return v.parse().ok().and_then(|f| Value::Float(f).to_text()).map_or(lit.into(), |t| format!("'{}'", t));
        }
        return if sent == Sent::Double && lit.contains('.') && !lit.contains(['e', 'E']) { format!("{}e0", lit) } else { lit.into() };
    }
    if sent == Sent::Null {
        return match (at, ty) {
            (At::Value, Ty::Text) if p.beside => "IF(0,'',NULL)".into(),
            // (Alone in the list of a SELECT it is what the last one was.)
            (At::Value, Ty::Int | Ty::Dec | Ty::Double) if p.ty == Ty::Text && !p.beside => format!("CAST(NULL AS {})", type_name(ty)),
            (_, Ty::Text | Ty::Bytes) | (At::Value | At::Compare, _) => lit.into(),
            (_, Ty::Int) if p.unsigned => "CAST(NULL AS UNSIGNED)".into(),
            _ => format!("CAST(NULL AS {})", type_name(ty)),
        };
    }
    if p.at == At::Compare && matches!(sent, Sent::Int | Sent::Dec | Sent::Double) {
        // The number 0 is the zero date.
        if matches!(ty, Ty::Date | Ty::DateTime) && v.parse::<f64>() == Ok(0.0) {
            return "0".into();
        }
    }
    if let (At::Compare, Some(Reads::Year(side)), true) = (p.at, p.column, text || matches!(sent, Sent::Int | Sent::Dec | Sent::Double)) {
        if let (Some(n), false) = leading_number(v) {
            return beside_year(side, n, ty, text).unwrap_or_else(|| lit.into());
        }
    }
    // (By the index MySQL finds the bits a program has read as bytes before,
    // where the same bytes are no number for a comparison of each row.)
    if p.at == At::Compare && p.column == Some(Reads::BesideBits(true)) && text && ty != Ty::Dec && !v.is_empty() && leading_number(v).0.is_none() {
        let hex = match lit.strip_prefix("X'") {
            Some(h) => h.trim_end_matches('\'').to_string(),
            None => v.bytes().map(|b| format!("{:02X}", b)).collect(),
        };
        let bits = hex.trim_start_matches("00");
        // (A write finds them so and then finds them unequal: only 0 is both.)
        if !p.reads && !bits.is_empty() {
            return "CAST(-1 AS SIGNED)".into();
        }
        if bits.len() <= 16 {
            return format!("X'{}'", if bits.is_empty() { "00" } else { bits });
        }
    }
    // With a date and a time, as ADDTIME and TIMEDIFF look at it.
    let dated = sent == Sent::DateTime || text && v.len() > 10 && v.as_bytes()[4] == b'-';
    let time = |v: &str| crate::dates::cast_time(&Value::Text(v.into()), 6).to_text().map_or("CAST(NULL AS TIME(6))".to_string(), |t| format!("TIME'{}'", t));
    match (at, ty) {
        // (A date and time since the statement was prepared again.)
        (At::Apart, Ty::DateTime) if p.ty == Ty::Time => return if dated || !text { "CAST(NULL AS TIME(6))".into() } else { time(v) },
        (At::Apart, Ty::Time) if dated => return "CAST(NULL AS TIME(6))".into(),
        (At::Apart, Ty::DateTime) if text && !dated => return "CAST(NULL AS DATETIME(6))".into(),
        (At::Apart, Ty::Text) if text && !dated => return time(v),
        (At::Start, Ty::Time) if dated => return time(v.get(11..).unwrap_or("")),
        (At::Clock, Ty::DateTime) if !matches!(sent, Sent::Date | Sent::DateTime | Sent::Time) => {
            let as_date = crate::dates::cast_date(&if text { Value::Text(v.into()) } else { crate::value::parse_number(v).unwrap_or(Value::Null) }, Some(6));
            if as_date == Value::Null {
                return time(clock(v));
            }
        }
        _ => {}
    }
    // A TIME bound in a range with a day uses the statement date,
    // just like a TIME column. A supplied calendar date stays attached.
    if p.day_bound() && temporal(ty) {
        let given = if text || matches!(sent, Sent::Date | Sent::DateTime | Sent::Time) {
            Value::Text(v.into())
        } else { crate::value::parse_number(v).unwrap_or(Value::Null) };
        if ty == Ty::Time {
            // An integer or a text spelling YYYYMMDDhhmmss supplies
            // the whole moment. A DOUBLE supplies only the clock from
            // those digits. Short values such as 240101 fit TIME first.
            let digits = v.trim_start().bytes().take_while(u8::is_ascii_digit).count();
            let clock = !v.is_empty() && !given.is_null() && (sent == Sent::Double || digits < 8 && !v.contains(' ') && !v.trim_start_matches('-').contains(['-', '/']));
            if clock {
                if let Ok(t) = crate::dates::store_time(&given, 6) {
                    return format!("TIME'{}'", t);
                }
            }
        }
        if p.at == At::DayBound {
            if let Some(key) = crate::dates::range_parameter(v) {
                if ty == Ty::Time && !v.contains(':') {
                    // A date without a clock must itself be a calendar
                    // date to supply a TIME. Reject even the zero date.
                    return format!("CAST({} AS {})", as_text(lit), crate::dates::RANGE_PARAMETER);
                }
                return format!("CAST('{}' AS {})", key, crate::dates::RANGE_PARAMETER);
            }
        }
        if ty == Ty::Date && text && crate::dates::cast_date(&given, None).is_null() {
            // Keep an invalid bound nullable. The other end can
            // independently exclude the row in a temporal range.
            return format!("CAST({} AS DATETIME(6))", as_text(lit));
        }
        if ty != Ty::Time && matches!(sent, Sent::Int | Sent::Double | Sent::Dec) && given.as_f64() == Some(0.0) {
            return "CAST('0000-00-00 00:00:00' AS DATETIME(6))".into();
        }
        if ty == Ty::Time {
            if let Some(d) = crate::dates::cast_date(&given, Some(6)).to_text().filter(|d| !d.contains("-00")) {
                return format!("TIMESTAMP'{}'", d);
            }
            // Keep the failed conversion. It warns on SELECT and
            // stops a strict DELETE before a row can be changed.
            let arg = if text { as_text(lit) } else { lit.into() };
            return format!("CAST({} AS DATETIME(6))", arg);
        }
    }
    if temporal(ty) || at == At::Apart && dated {
        let ty = if temporal(ty) { ty } else { Ty::DateTime };
        // (MySQL reads no time from '1e1', and all of a date and time.)
        let odd = text && ty == Ty::Time && v.contains(['e', 'E']);
        let whole = text && ty == Ty::Time && v.contains(':') && v.get(1..).is_some_and(|v| v.contains('-'));
        let given = if odd { Value::Null } else if text || matches!(sent, Sent::Date | Sent::DateTime | Sent::Time) { Value::Text(v.into()) } else { crate::value::parse_number(v).unwrap_or(Value::Null) };
        let made = match ty {
            Ty::Date => crate::dates::cast_date(&given, None),
            Ty::DateTime => crate::dates::cast_date(&given, Some(6)),
            _ if sent == Sent::DateTime && at == At::Compare => Value::Text(v.get(11..).unwrap_or("").into()),
            // (The day counts as one of an interval.)
            _ if sent == Sent::DateTime => crate::dates::cast_time(&Value::Text(v.get(8..).unwrap_or("").into()), 6),
            _ => crate::dates::cast_time(&given, 6),
        }
        .to_text();
        if p.at == At::TemporalList && ty == Ty::DateTime && made.is_none() {
            // A clock-only string in a DATETIME slot has no calendar
            // part. Numeric slots take a packed day, including zero.
            if text && v.contains(':') && !v.contains('-') {
                if let Ok(t) = crate::dates::store_time(&given, 6) {
                    return format!("CAST('0000-00-00 {t}' AS DATETIME(6))");
                }
            }
            if matches!(sent, Sent::Int | Sent::Dec | Sent::Double) {
                if let Some(t) = crate::dates::comparison_date(v, &Kind::DateTime { fsp: 6 }) {
                    return format!("CAST('{t}' AS DATETIME(6))");
                }
            }
        }
        // A failed clock read in a constant list contributes midnight,
        // while an actual NULL remains NULL. Keep the literal so that
        // strict writes can still report a conversion error.
        if p.at == At::TemporalList && ty == Ty::Time && made.is_none() {
            if text { return as_text(lit); }
            if matches!(sent, Sent::Int | Sent::Dec | Sent::Double) { return format!("'{v}'"); }
        }
        if p.at == At::NullIfMoment {
            // A numeric zero is the zero date. Retain a zero day of a
            // numeric DATE too, without adding a time that changes equality.
            if matches!(sent, Sent::Double | Sent::Int | Sent::Dec) {
                if matches!(p.ty, Ty::Date | Ty::DateTime) && given.as_f64() == Some(0.0) {
                    return "0".into();
                }
                if matches!(p.ty, Ty::Date | Ty::DateTime) && v.len() <= 8 {
                    if let Some(day) = crate::dates::cast_date(&given, None).to_text().filter(|t| t.contains("-00")) {
                        // Supply the full width of the cast. Rounding a
                        // partial calendar day would lose the value.
                        return if p.ty == Ty::Date { format!("CAST({} AS DATE)", lit) } else { format!("CAST('{} 00:00:00.000000' AS DATETIME(6))", day) };
                    }
                }
                // Quoting an out-of-range number would clip it to 838:59:59.
                if ty == Ty::Time && made.is_none() {
                    return format!("CAST({} AS TIME(6))", lit);
                }
            }
            // A date without a clock, read as a time, supplies just
            // the leading integer (2024 means 00:20:24). Cast it here
            // so a strict write sees the truncation and stops.
            if ty == Ty::Time && text && v.contains('-') && !v.contains(':') && crate::dates::cast_date(&given, None) != Value::Null {
                return format!("CAST(CAST({} AS SIGNED) AS TIME(6))", as_text(lit));
            }
            if p.ty == Ty::Time && ty == Ty::DateTime && made.is_none() && (!text || crate::dates::store_time(&given, 6).is_ok()) {
                // A time without a date cannot equal today at that time.
                return "CAST(NULL AS DATETIME(6))".into();
            }
        }
        if matches!(at, At::Sum | At::Ratio) || at == At::Value && matches!(p.ty, Ty::Int | Ty::Dec | Ty::Double) {
            // As the number it is, or begins with.
            let n = match made {
                Some(_) if sent == Sent::Date || sent == Sent::DateTime || whole => digits_of(v),
                // (A date alone is 20240301.)
                Some(t) if text && ty == Ty::DateTime && !v.contains(':') && v.contains('-') => digits_of(t.get(..10).unwrap_or(&t)),
                Some(t) if text || sent == Sent::Time => digits_of(&t),
                _ => plain_decimal(leading_number(v).0.unwrap_or("0")),
            };
            return if ty == Ty::Date && at == At::Sum { n.split('.').next().unwrap_or("0").into() } else { cast(&n, 6) };
        }
        let word = match ty {
            Ty::Date => "DATE",
            Ty::DateTime => "TIMESTAMP",
            _ => "TIME",
        };
        return match made {
            // (A text and a TIME are compared as texts, with all its digits.)
            Some(t) if p.dated.is_some() && ty == Ty::Time && p.ty == Ty::Text => format!("'{}{}'", t, if t.contains('.') { &"000000"[..(6 - (t.len() - t.find('.').unwrap_or(0) - 1).min(6))] } else { ".000000" }),
            // (A number: 20240506, or 20240506000000 if a time was given.)
            Some(t) if p.dated.is_some() && matches!(p.ty, Ty::Int | Ty::Dec | Ty::Double) => {
                let day = ty == Ty::DateTime && !v.contains(':') && t.get(11..19) == Some("00:00:00");
                digits_of(if day { &t[..10] } else if ty == Ty::Date && v.contains(':') { return format!("{}000000", digits_of(&t)) } else { &t })
            }
            Some(t) if matches!(p.at, At::NullIfMoment | At::BinaryClock) && p.ty == Ty::Time && ty == Ty::DateTime => format!("CAST(TIMESTAMP'{t}' AS {BOUND_TIMESTAMP})"),
            Some(t) if p.dated.is_some() => format!("{}'{}'", word, t),
            // (Of this type by an earlier value: a text is a text here.)
            _ if text && !temporal(p.ty) && !matches!(p.at, At::Apart | At::Range) && p.dated.is_none() => as_text(lit),
            Some(t) if t.contains("-00") && ty != Ty::Time => format!("CAST({} AS {})", lit, type_name(ty)),
            Some(t) => format!("{}'{}'", word, t),
            // (Its type still counts.)
            None if odd => format!("CAST(NULL AS {})", type_name(ty)),
            // (... and a write is refused for it.)
            None => format!("CAST({} AS {})", if text { as_text(lit) } else { format!("'{}'", v) }, type_name(ty)),
        };
    }
    if at == At::Value && p.beside && ty == Ty::Text && matches!(sent, Sent::Int | Sent::Dec | Sent::Double) {
        let float = (sent == Sent::Double).then(|| v.parse().ok().and_then(|f| Value::Float(f).to_text())).flatten();
        return format!("'{}'", float.unwrap_or(v.into()));
    }
    // Reprepare on an invalid numeric day can leave a numeric
    // slot. A later complete calendar string still supplies its day.
    if p.at == At::TemporalList && p.ty == Ty::Date && text && matches!(ty, Ty::Int | Ty::Dec | Ty::Double)
        && crate::dates::fit(&Value::Text(v.into()), Some(6)).is_some() {
        return format!("CAST({} AS DATETIME(6))", as_text(lit));
    }
    // Repreparing NULLIF(time_column, ?) with a value outside TIME
    // leaves a number or a text. Preserve that type when writing the
    // argument back into SQL. A bare constant would instead be checked
    // against the column as a TIME and could stop a strict DELETE.
    if p.at == At::NullIfMoment && p.ty == Ty::Time {
        if text && matches!(ty, Ty::Text | Ty::Bytes) && crate::dates::store_time(&Value::Text(v.into()), 6).is_err() {
            return format!("CAST({} AS {BOUND_TEXT})", as_text(lit));
        }
        if matches!(sent, Sent::Double | Sent::Dec | Sent::Int) && no_moment(Ty::Time, sent, v) {
            return format!("CAST({} AS DOUBLE)", lit);
        }
    }
    // A day range that acquired a DOUBLE on reprepare keeps that
    // comparison for later text too, including a string of digits.
    if p.at == At::DayBound && ty == Ty::Double && text {
        return format!("CAST({} AS {})", as_text(lit), crate::dates::RANGE_DOUBLE);
    }
    // (Compared as it is, so that an index is found.)
    if at == At::Compare && sent == Sent::Double {
        // A sent number is already typed. A date column can convert a
        // numeric SQL constant to its packed form, but not this parameter.
        if p.at == At::DayBound {
            return format!("CAST({} AS {})", lit, crate::dates::RANGE_DOUBLE);
        }
        if p.at == At::Range && matches!(p.ty, Ty::Text | Ty::Date | Ty::DateTime) {
            return format!("CAST({} AS DOUBLE)", lit);
        }
        return lit.into();
    }
    // In this context MySQL reads a blank bound string as zero
    // without the truncation warning of an exact-number conversion.
    if p.asked == Asked::FloatList && sent == Sent::Text && v.bytes().all(|b| matches!(b, b' ' | 9..=13)) {
        return "0e0".into();
    }
    // A text that is no number, or goes on after one: the statement warns of
    // it, and a write is refused.
    if text && matches!(ty, Ty::Int | Ty::Dec | Ty::Double | Ty::Text | Ty::Bytes) && (matches!(ty, Ty::Int | Ty::Dec | Ty::Double) || matches!(at, At::Sum | At::Ratio)) {
        let (n, more) = leading_number(v);
        if at == At::Branch && (p.asked == Asked::Text || p.asked == Asked::Shown && ty == Ty::Dec && (n.is_none() || more)) {
            // (A number is one: ' 7' is shown as 7.)
            return if n.is_some() && !more { format!("'{}'", v.trim()) } else { as_text(lit) };
        }
        if p.year && !(at == At::Branch && p.asked == Asked::Double) && ty == Ty::Int && at != At::Ratio && !v.bytes().all(|b| b.is_ascii_digit()) {
            return format!("CAST({} AS SIGNED)", as_text(lit));
        }
        if n.is_none() || more {
            let lit = as_text(lit);
            return match ty {
                // (CASE and IF show it, as MySQL: 'n/a' in place of a price.)
                Ty::Dec if at == At::Value && p.ty == Ty::Text => lit,
                Ty::Int if p.unsigned => format!("CAST({} AS UNSIGNED)", lit),
                Ty::Int => format!("CAST({} AS SIGNED)", lit),
                // Keep the conversion (and its warning), but do not
                // invent fractional digits. A text UNION distinguishes
                // 0 from 0.00 and must see 2.50 for a bound '2.50x'.
                Ty::Dec if at == At::Branch => {
                    let digits = plain_decimal(n.unwrap_or("0"));
                    let scale = digits.trim_end_matches(')').split_once('.').map_or(0, |(_, f)| f.len().min(30));
                    format!("CAST({} AS DECIMAL(65,{}))", lit, scale)
                }
                Ty::Dec => format!("CAST({} AS DECIMAL(65,30))", lit),
                _ => format!("CAST({} AS DOUBLE)", lit),
            };
        }
    }
    let number = || plain_decimal(leading_number(v).0.unwrap_or("0"));
    let double = || match sent {
        Sent::Date | Sent::DateTime | Sent::Time => format!("{}e0", digits_of(v)),
        _ => {
            let n = leading_number(v).0.unwrap_or("0").trim_start_matches('+');
            let n = if n.contains(['e', 'E']) { n.to_string() } else { format!("{}e0", n) };
            if n.starts_with('-') { format!("({})", n) } else { n }
        }
    };
    match ty {
        Ty::Int => {
            let n = if text { number() } else if sent == Sent::Double { v.parse::<f64>().map_or("0".into(), |f| format!("{}", f as i64)) } else { lit.into() };
            if p.unsigned && matches!(at, At::Among | At::Branch) && !n.starts_with(['(', '-']) { format!("CAST({} AS UNSIGNED)", n) } else { n }
        }
        // (Where a text is wanted it is written with its own digits.)
        Ty::Dec if matches!(at, At::Compare | At::Branch) || at != At::Among && matches!(p.ty, Ty::Text | Ty::Bytes) => number(),
        Ty::Dec | Ty::Double if at == At::Seconds => match number() {
            n if n.contains('.') => cast(&n, 6),
            n => n,
        },
        Ty::Double if at == At::Elapsed => cast(&number(), 30),
        // (A DECIMAL answered has 30 digits after the point, as MySQL's. One that is
        // stored has those of the value: 7.50 + '1.50' goes into a text as 9.00.)
        Ty::Dec => match number() {
            n if p.stored && n.split_once('.').is_none_or(|(_, f)| f.trim_end_matches(')').len() <= 30) => n,
            n => cast(&n, 30),
        },
        Ty::Double => double(),
        _ if matches!(at, At::Sum | At::Ratio) => double(),
        // A Buffer of text is a text. (Compared with bytes it is bytes.)
        _ if sent == Sent::Bytes && at != At::Compare => as_text(lit),
        _ => lit.into(),
    }
}

/// The part of `v`, which is no date, that MySQL reads a time from. (In
/// '12:05:00' it sees a date first, with no day: its time is 0.)
fn clock(v: &str) -> &str {
    let (mut rest, mut zero) = (v, false);
    for most in [u32::MAX, 12, 31] {
        let (group, after) = rest.split_at(rest.bytes().take_while(u8::is_ascii_digit).count());
        let Some(n) = group.parse::<u32>().ok().filter(|n| *n <= most) else { return v };
        zero |= n == 0 && most != u32::MAX;
        if most == 31 {
            return match after.trim_start_matches([' ', 'T']) {
                "" if zero => "0",
                t if zero && t.len() < after.len() => t,
                _ => v,
            };
        }
        match after.as_bytes().first() {
            Some(c) if c.is_ascii_punctuation() => rest = &after[1..],
            _ => return v,
        }
    }
    v
}

/// The literal of bytes as that of a text, if they are one.
fn as_text(lit: &str) -> String {
    match lit.strip_prefix("X'").and_then(|h| unhex(h.strip_suffix('\'')?)).and_then(|b| String::from_utf8(b).ok()) {
        Some(t) => format!("'{}'", t.replace('\\', "\\\\").replace('\'', "\\'").replace('\0', "\\0")),
        None => lit.into(),
    }
}

fn unhex(h: &str) -> Option<Vec<u8>> {
    (0..h.len() / 2).map(|i| u8::from_str_radix(h.get(i * 2..i * 2 + 2)?, 16).ok()).collect()
}

/// A date or time as the number of its digits.
fn digits_of(v: &str) -> String {
    let n: String = v.chars().filter(|c| c.is_ascii_digit() || *c == '.').collect();
    if v.starts_with('-') { format!("(-{})", n) } else { n }
}

/// The number `n` compared with a YEAR. MySQL reads a year of the column's
/// range from it, without its fraction. Any other number it compares as it is,
/// but 1 to 99 are the years 2001 to 1999 too: for `=`, unless the parameter is
/// a DOUBLE or DECIMAL, and for `>` where it finds its rows by an
/// index. Those are fewer, and are taken here with and without an index.
fn beside_year(side: Side, n: &str, ty: Ty, text: bool) -> Option<String> {
    let real = matches!(ty, Ty::Dec | Ty::Double);
    let f = n.parse::<f64>().ok().filter(|f| f.is_finite())?;
    let cut = if real || !text { f.trunc() } else { f.round() };
    let (is_year, short) = ((1901.0..=2155.0).contains(&cut), (1.0..=99.0).contains(&cut));
    let raw = || if f == cut && (is_year || f == 0.0) { format!("{}", cut.abs()) } else { format!("CAST({} AS DOUBLE)", plain_decimal(n)) };
    Some(match side {
        // (A DOUBLE 0 in a list is found nowhere.)
        Side::Listed if ty == Ty::Double && f == 0.0 => "CAST(-1 AS DOUBLE)".into(),
        Side::Listed | Side::Between => raw(),
        _ if is_year => format!("{}", cut),
        Side::Below | Side::Above if f > 0.0 && cut == 0.0 => "0".into(),
        Side::Same if text && !real && f == 0.0 => "2000".into(),
        Side::Same | Side::Not if !real && short => format!("{}", cut),
        Side::Above if short => format!("{}", cut),
        _ => raw(),
    })
}

/// A number written out, without an exponent; a negative one in brackets.
fn plain_decimal(n: &str) -> String {
    let n = n.trim_start_matches('+');
    let (minus, n) = n.strip_prefix('-').map_or((false, n), |n| (true, n));
    let made = match n.split_once(['e', 'E']) {
        None => n.to_string(),
        Some((m, e)) => {
            let (whole, frac) = m.split_once('.').unwrap_or((m, ""));
            let digits = format!("{}{}", whole, frac);
            let point = whole.len() as i64 + e.parse::<i64>().unwrap_or(if e.starts_with('-') { -200 } else { 200 }).clamp(-200, 200);
            if digits.bytes().all(|c| c == b'0') {
                "0".into()
            } else if point <= 0 {
                format!("0.{}{}", "0".repeat(-point as usize), digits)
            } else if point as usize >= digits.len() {
                format!("{}{}", digits, "0".repeat(point as usize - digits.len()))
            } else {
                format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
            }
        }
    };
    if minus { format!("(-{})", made) } else { made }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::testkit::Db;

    fn db() -> Db {
        let db = Db::new();
        db.ok("CREATE TABLE pt (id INT PRIMARY KEY, i INT, u BIGINT UNSIGNED, d DECIMAL(10,2), f DOUBLE, dt DATE, ts DATETIME, tm TIME, s VARCHAR(30), j JSON)");
        db
    }

    pub(crate) fn marked_text(sql: &str) -> (String, Vec<usize>) {
        let mut at = Vec::new();
        let mut parts = sql.split('?');
        let mut text = parts.next().unwrap().to_string();
        for p in parts {
            at.push(text.len());
            text += MARK;
            text += p;
        }
        (text, at)
    }

    /// P443: a text of the user's was taken for the mark of a parameter,
    /// which then had the type of the text's place (`OR v = '...'`: an INT,
    /// so 'a' was 0 and every row was found and written).
    #[test]
    fn a_text_is_no_parameter() {
        let db = db();
        let cat = Catalog::load(&db).unwrap();
        for t in ["\u{1}?0", "?0", "?", "\u{1}?1", "\u{1}0"] {
            for (sql, want) in [("SELECT 1 FROM pt WHERE (1 = 1 OR i = '~') AND s = ?", vec![Ty::Text]), ("SELECT '~', i + '~' FROM pt WHERE d = ? OR s = '~' OR dt = ?", vec![Ty::Dec, Ty::Date]), ("UPDATE pt SET i = 1 WHERE (1 = 1 OR i = '~') AND s = ?", vec![Ty::Text])] {
                // (`marked_text` cuts at each `?`.)
                let (mut text, mut at) = marked_text(&sql.replace('~', "\u{7}"));
                while let Some(p) = text.find('\u{7}') {
                    text.replace_range(p..p + 1, t);
                    at.iter_mut().filter(|a| **a > p).for_each(|a| *a += t.len() - 1);
                }
                let st = crate::parser::parse_marked(&text, "", &at).unwrap().0.pop().unwrap().stmt;
                let got: Vec<Ty> = infer(&st, at.len(), &cat, &Db::new().s, &Temps::new()).unwrap().0.iter().map(|p| p.ty).collect();
                assert_eq!(got, want, "{:?}", text);
            }
        }
    }

    // A kept DELETE on MySQL 8.0.45. Compare the survivors as well as the
    // count, including a value of a different type on the next execution.
    #[test]
    fn kept_nullif_comparisons() {
        let mut db = Db::new();
        db.s.lax = true;
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.ok("CREATE TABLE t (id INT PRIMARY KEY, d DATE, tm TIME, y YEAR)");
        let insert = "INSERT INTO t VALUES (1,'0000-00-00','838:59:59',0),(2,'2024-01-01','00:00:05',NULL),(3,'2024-05-00','10:00:00',2024),(4,NULL,NULL,2000)";
        let mut failures = Vec::new();
        for (condition, vals) in [
            ("NULLIF(d, ?) IS NULL", [(Sent::Double, "20240101", "1, 3"), (Sent::Double, "0", "2, 3"), (Sent::Double, "20240500", "1, 2")]),
            ("NULLIF(d, ?) IS NOT NULL", [(Sent::Double, "0", "1, 4"), (Sent::Text, "'2024-05-00'", "3, 4"), (Sent::Text, "'0'", "4")]),
            ("NULLIF(tm, ?) IS NULL", [(Sent::Double, "5", "1, 3"), (Sent::Double, "8400000", "1, 2, 3"), (Sent::Double, "100000", "1, 2")]),
            ("IFNULL(NULLIF(y,0), ?) = '2024'", [(Sent::Double, "5", "1, 2, 4"), (Sent::Text, "'2024-1-1'", "1, 2, 4"), (Sent::Text, "'2024'", "4")]),
        ] {
            let sql = format!("DELETE FROM t WHERE {condition}");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            for (sent, value, want) in vals {
                db.ok(insert);
                let arg = write(&params, &mut held, &[sent], &[value.into()], false).remove(0);
                db.ok(&sql.replace('?', &arg));
                let got = db.q("SELECT id FROM t ORDER BY id");
                if got != want {
                    failures.push(format!("{condition} given {value} ({arg}) left {got}, expected {want}"));
                }
                db.ok("DELETE FROM t");
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn the_known_end_of_a_time_range_can_rule_out_a_row() {
        let db = db();
        db.ok("INSERT INTO pt (id, tm) VALUES (1,'00:05:00'),(2,'10:00:00'),(3,NULL),(4,'-01:00:00'),(5,'11:00:00')");
        let condition = [(Sent::Double, "1"), (Sent::Text, "'x'"), (Sent::Text, "'10:00'")];
        let bound = (Sent::Text, "'10:00'");
        let [g, a, b] = condition;
        assert_eq!(run(&db, "SELECT tm BETWEEN ? AND IF(?, ?, ?) FROM pt ORDER BY id", &mut None, &[bound, g, a, b]), "0, NULL, NULL, 0, NULL");
        assert_eq!(run(&db, "SELECT tm NOT BETWEEN IF(?, ?, ?) AND ? FROM pt ORDER BY id", &mut None, &[g, a, b, bound]), "NULL, NULL, NULL, NULL, 1");
        assert_eq!(run(&db, "SELECT tm BETWEEN 0x05 AND IF(?, ?, ?) FROM pt ORDER BY id", &mut None, &condition), "NULL, NULL, NULL, NULL, NULL");
        for value in ["8400000", "1e30", "1000000000000000000000000000000"] {
            let number = (Sent::Double, value);
            assert_eq!(run(&db, "SELECT tm BETWEEN ? AND IF(?, ?, ?) FROM pt ORDER BY id", &mut None, &[number, g, a, b]), "NULL, NULL, NULL, NULL, NULL", "{value}");
            assert_eq!(run(&db, "SELECT tm NOT BETWEEN IF(?, ?, ?) AND ? FROM pt ORDER BY id", &mut None, &[g, a, b, number]), "NULL, NULL, NULL, NULL, NULL", "{value}");
        }
    }

    #[test]
    fn a_non_date_on_reprepare_keeps_the_text_comparison() {
        let db = db();
        let lax = Session { lax: true, modes: crate::session::mode_bits(""), sql_mode: Some(String::new()), ..db.s.clone() };
        let sql = "DELETE FROM pt WHERE NULLIF(dt, ?) IS NOT NULL";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        write(&params, &mut held, &[Sent::Double], &["0".into()], false);
        for (again, sent, value) in [(true, Sent::Text, "''"), (false, Sent::Text, "'0'"), (false, Sent::Double, "0"), (false, Sent::Text, "'x'")] {
            db.run_as("INSERT INTO pt (id, dt) VALUES (1, '0000-00-00'), (2, '2024-01-01'), (3, NULL)", &lax).unwrap();
            let arg = write(&params, &mut held, &[sent], &[value.into()], again).remove(0);
            let delete = sql.replace('?', &arg);
            if sent == Sent::Text {
                assert!(db.err(&delete).contains("datetime"), "{delete}");
                assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 2, 3");
            }
            db.run_as(&delete, &lax).unwrap();
            assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 3", "{delete}");
            db.ok("DELETE FROM pt");
        }
    }

    #[test]
    fn a_numeric_time_outside_the_range_at_reprepare() {
        let db = db();
        db.ok("INSERT INTO pt (id, tm) VALUES (1, '00:05:00'), (2, '10:00:00'), (3, NULL)");
        let sql = "SELECT id FROM pt WHERE NULLIF(tm, ?) IS NULL ORDER BY id";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        for again in [false, true] {
            let mut ask = |again, sent, value: &str| {
                let arg = write(&params, &mut held, &[sent], &[value.into()], again).remove(0);
                db.q(&sql.replace('?', &arg))
            };
            assert_eq!(ask(again, Sent::Double, "8400000"), "3");
            assert_eq!(ask(false, Sent::Text, "'2024-01-01 10:00:00'"), if again { "3" } else { "2, 3" });
        }
    }

    #[test]
    fn nullif_keeps_a_reprepared_nonclock_parameter_distinct_from_a_literal() {
        let db = db();
        db.ok("INSERT INTO pt (id, tm) VALUES (1, '10:00:00'), (2, '00:00:00'), (3, NULL)");
        let sql = "DELETE FROM pt WHERE NULLIF(tm, ?) IS NULL";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        for (sent, lit) in [(Sent::Double, "8400000"), (Sent::Text, "'x'"), (Sent::Text, "'2024-01-01'")] {
            let mut held = None;
            for again in [true, false] {
                let arg = write(&params, &mut held, &[sent], &[lit.into()], again).remove(0);
                assert_eq!(db.ok(&sql.replace('?', &arg)).affected, 1, "{arg}");
                assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 2");
                db.ok("INSERT INTO pt (id, tm) VALUES (3, NULL)");
            }
            assert!(db.err(&sql.replace('?', lit)).contains("time value"));
        }
    }

    #[test]
    fn a_timestamp_on_reprepare_changes_the_next_time_comparison() {
        let db = db();
        db.ok("INSERT INTO pt (id, tm) VALUES (1, '10:00:00'), (2, '00:00:00')");
        let sql = "DELETE FROM pt WHERE NULLIF(tm, ?) IS NULL";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        for (again, sent, lit) in [(true, Sent::Text, "'2024-01-01 10:00:00'"), (false, Sent::Double, "0")] {
            let arg = write(&params, &mut held, &[sent], &[lit.into()], again).remove(0);
            assert_eq!(db.ok(&sql.replace('?', &arg)).affected, 0, "{arg}");
        }
        let arg = write(&params, &mut None, &[Sent::Text], &["'2024-01-01'".into()], false).remove(0);
        assert!(db.err(&format!("DELETE FROM pt WHERE NULLIF(tm, {arg}) > 10")).contains("Truncated"));
        assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 2");
    }

    #[test]
    fn coalesce_widens_a_stored_date_without_losing_its_zero_day() {
        let db = Db::new();
        db.ok("CREATE TABLE t (d DATE, tm TIME)");
        let lax = Session { lax: true, modes: crate::session::mode_bits(""), sql_mode: Some(String::new()), ..db.s.clone() };
        db.run_as("INSERT INTO t VALUES ('2024-05-00','00:00:05'),('0000-00-00','00:00:00')", &lax).unwrap();
        assert_eq!(db.q("SELECT COALESCE(d, tm) FROM t ORDER BY d"), "0000-00-00 00:00:00, 2024-05-00 00:00:00");
        assert_eq!(db.ok("DELETE FROM t WHERE COALESCE(d, tm)").affected, 1);
        assert_eq!(db.q("SELECT d FROM t"), "0000-00-00");
    }

    /// Measured: with a text and a number beside it a parameter of a BETWEEN is
    /// a number, in whatever order they stand. As a text it took other rows.
    #[test]
    fn between_a_text_and_a_number_it_is_a_number() {
        let db = db();
        let cat = Catalog::load(&db).unwrap();
        for (sql, want) in [
            ("? BETWEEN s AND i", Ty::Int),
            ("? BETWEEN i AND s", Ty::Int),
            ("? NOT BETWEEN s AND 5", Ty::Int),
            ("s BETWEEN ? AND d", Ty::Dec),
            ("s BETWEEN f AND ?", Ty::Double),
            ("i BETWEEN s AND ?", Ty::Int),
            ("? BETWEEN s AND s", Ty::Text),
            ("? BETWEEN s AND NULL", Ty::Text),
            ("s BETWEEN ? AND ?", Ty::Text),
        ] {
            let (text, at) = marked_text(&format!("SELECT 1 FROM pt WHERE {sql}"));
            let st = crate::parser::parse_marked(&text, "", &at).unwrap().0.pop().unwrap().stmt;
            let got: Vec<Ty> = infer(&st, at.len(), &cat, &Db::new().s, &Temps::new()).unwrap().0.iter().map(|p| p.ty).collect();
            assert_eq!(got, vec![want; at.len()], "{sql}");
        }
    }

    /// Measured: what comes after a number where a text is taken is a text
    /// again; where nothing else says what it is, it is a number still.
    #[test]
    fn a_text_after_a_number() {
        let db = db();
        db.ok("INSERT INTO pt (id, i, d) VALUES (1, 5, 2.5)");
        let of = [
            ("SELECT COALESCE(s, ?) FROM pt", "2026-03-04"),
            ("SELECT IF(i > 0, ?, s) FROM pt", "2026-03-04"),
            ("SELECT COALESCE(dt, ?) FROM pt", "2026-03-04"),
            ("SELECT UPPER(?)", "2026-03-04"),
            ("SELECT CONCAT(?, '')", "2026-03-04"),
            ("SELECT UPPER(IF(1, ?, NULL))", "2026-03-04"),
            ("SELECT UPPER((SELECT ?))", "2026-03-04"),
            ("SELECT LEFT(?, 99)", "2026-03-04"),
            ("SELECT CAST(? AS CHAR)", "2026-03-04"),
            ("SELECT ?", "2026"),
            ("SELECT CASE WHEN i > 0 THEN ? END FROM pt", "2026"),
            ("SELECT NULLIF(?, 'x')", "2026"),
            ("SELECT HEX(?)", "7EA"),
        ];
        for (sql, want) in of {
            let mut held = None;
            for (kind, lit) in [(Sent::Int, "5"), (Sent::Null, "NULL")] {
                run(&db, sql, &mut held, &[(kind, lit)]);
            }
            assert_eq!(run(&db, sql, &mut held, &[(Sent::Text, "'2026-03-04'")]), want, "{}", sql);
        }
        // (The other one, a DOUBLE for an INT, has the statement prepared again.)
        let mut held = None;
        let sql = "SELECT COALESCE(dt, ?) FROM pt WHERE i <> ?";
        run(&db, sql, &mut held, &[(Sent::Double, "8"), (Sent::Double, "1.5")]);
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Text, "'2026-03-04'"), (Sent::Double, "1.5")]), "2026-03-04");
    }

    pub(in crate::query) fn told(cat: &Catalog, sql: &str, temps: &Temps) -> Option<Vec<Param>> {
        let (text, at) = marked_text(sql);
        let st = crate::parser::parse_marked(&text, "", &at).unwrap().0.pop().unwrap().stmt;
        infer(&st, at.len(), cat, &Db::new().s, temps).map(|p| p.0)
    }

    /// Measured: the types MySQL 8.0.45 gives them at PREPARE.
    #[test]
    fn a_parameter_has_the_type_of_its_place() {
        use Ty::*;
        let db = db();
        let cat = Catalog::load(&db).unwrap();
        let of: &[(&str, &[Ty])] = &[
            ("SELECT d + ? FROM pt", &[Dec]),
            ("SELECT i * ?, f / ?, s - ? FROM pt", &[Int, Double, Text]),
            ("SELECT ?, ? + 1, ? + ?", &[Text, Int, Double, Double]),
            ("SELECT 1 FROM pt WHERE d > ? AND i IN (?, 3) AND ts BETWEEN ? AND ? AND s = ?", &[Dec, Int, DateTime, DateTime, Text]),
            ("SELECT 1 FROM pt WHERE ? AND ? = ? OR (i, d) = (?, ?)", &[Int, Text, Text, Int, Dec]),
            ("SELECT 1 FROM pt WHERE (i, dt) IN ((?, ?), (?, ?))", &[Int, Date, Int, Date]),
            ("SELECT COALESCE(d, ?), IF(?, ?, i), NULLIF(?, f), CASE i WHEN ? THEN ? ELSE d END FROM pt", &[Dec, Int, Int, Double, Int, Dec]),
            ("SELECT ROUND(?, ?), LEFT(?, ?), YEAR(?), CONCAT(?, 1), SQRT(?)", &[Dec, Int, Text, Int, DateTime, Text, Double]),
            ("SELECT DATE_ADD(?, INTERVAL ? DAY), ? + INTERVAL ? SECOND", &[Date, Int, DateTime, Dec]),
            ("SELECT CAST(? AS SIGNED), CAST(? AS CHAR), JSON_EXTRACT(?, ?)", &[Int, Text, Json, Text]),
            ("SELECT q.t + ? FROM (SELECT SUM(d) t, ? z FROM pt WHERE i > ?) q", &[Dec, Text, Int]),
            ("WITH w AS (SELECT d + ? p FROM pt) SELECT p FROM w WHERE p > ?", &[Dec, Dec]),
            ("SELECT 1 FROM pt WHERE d > (SELECT MAX(x.d) * ? FROM pt x WHERE x.id = pt.id AND x.ts < ?)", &[Dec, DateTime]),
            ("SELECT i FROM pt UNION SELECT ? HAVING ? > 1", &[Text, Int]),
            ("INSERT INTO pt (d, ts, s) VALUES (?, ?, ?), (? + 1, NOW(), ?)", &[Dec, DateTime, Text, Int, Text]),
            ("INSERT INTO pt (id, d) SELECT ?, d * ? FROM pt WHERE s = ? ON DUPLICATE KEY UPDATE d = VALUES(d) + ?", &[Int, Dec, Text, Dec]),
            ("UPDATE pt SET d = d * ?, dt = ? WHERE i > ? LIMIT 3", &[Dec, Date, Int]),
            ("DELETE FROM pt WHERE tm < ?", &[Time]),
        ];
        for (sql, want) in of {
            let got: Vec<Ty> = told(&cat, sql, &Temps::new()).unwrap_or_default().iter().map(|p| p.ty).collect();
            assert_eq!(got, *want, "{}", sql);
        }
        assert!(told(&cat, "SELECT x + ? FROM nope", &Temps::new()).is_none());
        // A temporary table hides the table, also one whose columns are not known.
        let Stmt::CreateTable(ct) = crate::parse_script("CREATE TEMPORARY TABLE pt (d DATE)").unwrap().pop().unwrap().stmt else { panic!() };
        let name = format!("{}.pt", Db::new().s.database);
        let def = TableDef { temporary: true, ..TableDef::new(&ct, 9, &name).unwrap() };
        let with = |d| told(&cat, "SELECT 1 FROM pt WHERE d = ?", &Temps::from([(name.clone(), d)])).map(|p| p[0].ty);
        assert_eq!(with(Some(Arc::new(def))), Some(Date));
        assert_eq!(with(None), None);
    }

    #[test]
    fn a_bound_number_is_read_as_its_column_reads_one() {
        let db = Db::new();
        db.ok("CREATE TABLE n (id INT PRIMARY KEY, b BIT(8), e ENUM('a','b','1'), s SET('a','b'), y YEAR, d DATE, dt DATETIME)");
        let cat = Catalog::load(&db).unwrap();
        for (sql, sent, v, want) in [
            ("INSERT INTO n (b) VALUES (?)", Sent::Double, "0", "0"), ("UPDATE n SET b = ?", Sent::Double, "1", "1"), ("UPDATE n SET b = ?", Sent::Double, "2.5", "2"),
            ("INSERT INTO n (id) VALUES (1) ON DUPLICATE KEY UPDATE b = ?", Sent::Double, "48", "48"), ("INSERT INTO n (b) VALUES (?)", Sent::Text, "'0'", "'0'"),
            ("INSERT INTO n (e) VALUES (?)", Sent::Double, "1", "1"), ("INSERT INTO n (e) VALUES (?)", Sent::Text, "'1'", "'1'"), ("UPDATE n SET s = ?", Sent::Double, "1.5", "1"),
            ("SELECT 1 FROM n WHERE d = ?", Sent::Double, "0", "0"), ("DELETE FROM n WHERE dt = ?", Sent::Int, "0", "0"),
            ("DELETE FROM n WHERE y = ?", Sent::Double, "1", "CAST(1 AS DOUBLE)"), ("DELETE FROM n WHERE y = ?", Sent::Int, "1", "1"),
        ] {
            let p = told(&cat, sql, &Temps::new()).unwrap();
            assert_eq!(write(&p, &mut None, &[sent], &[v.to_string()], false), [want], "{} {}", sql, v);
        }
        // A DOUBLE or DECIMAL makes the parameter of a YEAR one, an integer does not.
        let p = told(&cat, "INSERT INTO n (y) VALUES (?)", &Temps::new()).unwrap();
        for (before, v, kept, want) in [(Sent::Double, "2024", "'\n2031'", "2.031e3"), (Sent::Dec, "2024", "'31 '", "31"), (Sent::Int, "2024", "'\n2031'", "'\n2031'"), (Sent::Double, "2024", "'31x'", "'31x'")] {
            let mut held = None;
            write(&p, &mut held, &[before], &[v.to_string()], false);
            assert_eq!(write(&p, &mut held, &[Sent::Text], &[kept.to_string()], false), [want], "{:?} {}", before, kept);
        }
    }

    #[test]
    fn a_number_beside_a_year_deletes_no_more_than_in_mysql() {
        let db = Db::new();
        db.ok("CREATE TABLE n (id INT PRIMARY KEY, y YEAR, KEY (y))");
        let cat = Catalog::load(&db).unwrap();
        // (A DOUBLE, an integer and a text for each.)
        for (place, v, want) in [
            ("y = ?", "2000.5", ["2000", "2000", "CAST('2000.5' AS SIGNED)"]), ("? = y", "1", ["CAST(1 AS DOUBLE)", "1", "1"]), ("y = ?", "0", ["0", "0", "2000"]),
            ("y <> ?", "2001.5", ["2001", "2001", "CAST('2001.5' AS SIGNED)"]), ("y <> ?", "0", ["0", "0", "0"]),
            ("y < ?", "2000.4", ["2000", "2000", "CAST('2000.4' AS SIGNED)"]), ("y <= ?", "1", ["CAST(1 AS DOUBLE)"; 3]), ("? > y", "48", ["CAST(48 AS DOUBLE)"; 3]), ("y < ?", "0.5", ["0", "0", "CAST('0.5' AS SIGNED)"]),
            ("y > ?", "1", ["1"; 3]), ("y >= ?", "2.5", ["2", "2", "CAST('2.5' AS SIGNED)"]), ("? <= y", "48", ["48"; 3]), ("y > ?", "255", ["CAST(255 AS DOUBLE)"; 3]),
            ("y IN (?)", "2000.5", ["CAST(2000.5 AS DOUBLE)", "CAST(2000.5 AS DOUBLE)", "CAST('2000.5' AS SIGNED)"]), ("y IN (?)", "0", ["CAST(-1 AS DOUBLE)", "0", "0"]), ("y IN (?)", "2024", ["2024"; 3]),
            ("y BETWEEN ? AND 2024", "1", ["CAST(1 AS DOUBLE)"; 3]), ("y BETWEEN ? AND 2024", "2001", ["2001"; 3]),
        ] {
            let p = told(&cat, &format!("DELETE FROM n WHERE {}", place), &Temps::new()).unwrap();
            for ((sent, lit), want) in [(Sent::Double, v.to_string()), (Sent::Int, v.to_string()), (Sent::Text, format!("'{}'", v))].into_iter().zip(want) {
                assert_eq!(write(&p, &mut None, &[sent], &[lit], false), [want], "{} {:?} {}", place, sent, v);
            }
        }
    }

    #[test]
    fn the_bits_read_as_bytes_find_their_row_by_an_index() {
        let db = Db::new();
        db.ok("CREATE TABLE n (id INT PRIMARY KEY, k BIT(1), b BIT(1), KEY (k))");
        let cat = Catalog::load(&db).unwrap();
        let one = |sql: &str, lit: &str, mode: &str| {
            let p = told(&cat, sql, &Temps::new()).unwrap();
            write_in_mode(&p, &mut None, &[if lit.starts_with('X') { Sent::Bytes } else { Sent::Text }], &[lit.to_string()], false, mode).remove(0)
        };
        let strict = "STRICT_TRANS_TABLES";
        assert_eq!(one("SELECT 1 FROM n WHERE k = ?", "'\u{1}'", strict), "X'01'");
        assert_eq!(one("SELECT 1 FROM n WHERE ? = k", "X'00FF'", strict), "X'FF'");
        assert_eq!(one("DELETE FROM n WHERE k = ?", "'\u{1}'", ""), "CAST(-1 AS SIGNED)");
        assert_eq!(one("DELETE FROM n WHERE k = ?", "'\u{0}'", ""), "X'00'");
        // MySQL reads 0 from them without the index, and a strict write refuses them.
        assert_eq!(one("SELECT 1 FROM n WHERE b = ?", "'\u{1}'", strict), "CAST('\u{1}' AS UNSIGNED)");
        assert_eq!(one("DELETE FROM n WHERE k = ?", "'\u{1}'", strict), "CAST('\u{1}' AS UNSIGNED)");
        assert_eq!(one("DELETE FROM n WHERE b = ?", "X'FF'", strict), "CAST('\u{fffd}' AS UNSIGNED)");
        assert_eq!(one("SELECT 1 FROM n WHERE k = ?", "'1'", strict), "1");
    }

    #[test]
    fn a_text_after_a_number_is_one_for_a_bit_or_enum() {
        let db = Db::new();
        db.ok("CREATE TABLE n (id INT PRIMARY KEY, b BIT(8), e ENUM('a','b','1'))");
        let cat = Catalog::load(&db).unwrap();
        for sql in ["INSERT INTO n (b) VALUES (?)", "UPDATE n SET e = ?"] {
            let p = told(&cat, sql, &Temps::new()).unwrap();
            let mut held = None;
            let mut next = |sent, v: &str| write(&p, &mut held, &[sent], &[v.to_string()], false).remove(0);
            assert_eq!(next(Sent::Text, "'1'"), "'1'");
            assert_eq!(next(Sent::Int, "1"), "1");
            assert_eq!(next(Sent::Text, "'1'"), "1");
            assert_eq!(next(Sent::Text, "'2.5'"), "2.5");
            assert_eq!(next(Sent::Text, "'a'"), "'a'");
            assert_eq!(next(Sent::Double, "1"), "1");
            assert_eq!(next(Sent::Text, "'2.5'"), "2");
            assert_eq!(next(Sent::Text, "'\u{1}'"), "'\u{1}'");
        }
    }

    #[test]
    fn a_bound_text_is_a_number_before_a_whole_number_column_takes_it() {
        let cat = Catalog::load(&db()).unwrap();
        for sql in ["INSERT INTO pt (i) VALUES (?)", "UPDATE pt SET i = ?"] {
            let p = told(&cat, sql, &Temps::new()).unwrap();
            for (v, want) in [("\n9", "'9'"), (" \x0b-9.5\r\n", "'-9.5'"), ("9", "'9'"), ("\n9x", "'\n9x'"), ("\n", "'\n'"), ("\n1e400", "'1e400'"), ("\n1e400x", "'1e400'")] {
                assert_eq!(write(&p, &mut None, &[Sent::Text], &[format!("'{}'", v)], false), [want], "{} {:?}", sql, v);
            }
        }
    }

    #[test]
    fn a_returned_year_gives_a_numeric_probe_to_a_clock_member() {
        let db = db();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,h TIME,f DOUBLE,y YEAR)");
        db.ok("INSERT INTO r VALUES(1,'00:00:00',0,2024),(2,'00:00:07',-3.25,2007)");
        let sql = "SELECT id FROM r WHERE ? IN (NULLIF(y,f),h) ORDER BY id";
        assert_eq!(db.q(&sql.replace('?', "'7.0'")), "");
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        for (sent, expected) in [("'7.0'", "2"), ("''", "1"), ("'2024-05-06'", "1")] {
            let arg = write(&params, &mut None, &[Sent::Text], &[sent.into()], false).remove(0);
            assert_eq!(db.q(&sql.replace('?', &arg)), expected, "{sent}: {arg}");
        }
    }

    #[test]
    fn a_time_nullif_gives_a_list_marker_a_clock_but_not_a_literal() {
        let db = db();
        db.ok("CREATE TABLE clocks(id INT PRIMARY KEY,h TIME,f DOUBLE)");
        db.ok("INSERT INTO clocks VALUES(1,'00:00:07',-3.25),(2,'10:11:12',7)");
        let sql = "SELECT id FROM clocks WHERE NULLIF(h,f) IN (?,DATE'2024-05-06') ORDER BY id";
        assert_eq!(db.q(&sql.replace('?', "'7.0'")), "");
        for sql in [sql, "SELECT id FROM clocks WHERE ? IN (NULLIF(h,f),DATE'2024-05-06') ORDER BY id"] {
            let params = told(&db.cat(), sql, &Temps::new()).unwrap();
            let arg = write(&params, &mut None, &[Sent::Text], &["'7.0'".into()], false).remove(0);
            assert_eq!(db.q(&sql.replace('?', &arg)), "1", "{sql}: {arg}");
        }
    }

    #[test]
    fn a_statement_stands_on_its_own_tables() {
        let db = db();
        for sql in ["CREATE TABLE other (id INT PRIMARY KEY)", "CREATE VIEW vp AS SELECT id, d FROM pt", "CREATE VIEW vv AS SELECT d FROM vp"] {
            db.ok(sql);
        }
        let on = || ["SELECT 1 FROM pt WHERE d = 1", "SELECT 1 FROM vv", "INSERT INTO pt (id) VALUES (1)", "SELECT (SELECT MAX(id) FROM pt)", "UPDATE pt SET d = 1", "SELECT 1 FROM other"].map(|sql| {
            let st = crate::parse_script(sql).unwrap().pop().unwrap().stmt;
            stands_on(&st, &Catalog::load(&db).unwrap(), &db.s, &Temps::new(), |_| 0)
        });
        let was = on();
        assert_eq!(on(), was);
        db.ok("CREATE TABLE more (id INT PRIMARY KEY)");
        db.ok("INSERT INTO pt (id) VALUES (77)");
        assert_eq!(on(), was);
        db.ok("ALTER TABLE pt ADD COLUMN extra INT");
        let now = on();
        assert_eq!((0..6).filter(|i| now[*i] == was[*i]).collect::<Vec<_>>(), [5]);
    }

    fn run(db: &Db, sql: &str, held: &mut Option<Vec<Ty>>, vals: &[(Sent, &str)]) -> String {
        let cat = Catalog::load(db).unwrap();
        let params = told(&cat, sql, &Temps::new()).unwrap();
        let (sent, lits): (Vec<Sent>, Vec<String>) = vals.iter().map(|(s, l)| (*s, l.to_string())).unzip();
        let mut lits = write(&params, held, &sent, &lits, false).into_iter();
        let text: String = sql.split('?').enumerate().map(|(i, p)| if i == 0 { p.to_string() } else { lits.next().unwrap() + p }).collect();
        db.q(&text)
    }

    /// MySQL 9.7.4: what is stored has the digits of the value, what is answered 30;
    /// and after a change to the table a number is no day because the last value was one.
    #[test]
    fn digits_stored_and_types_of_the_table_before() {
        let db = db();
        for (sql, want) in [("UPDATE pt SET i = i + ?", "(1.50)"), ("SELECT i + ? FROM pt", "CAST(1.50 AS DECIMAL(65,30))")] {
            let mut p = told(&db.cat(), sql, &Temps::new()).unwrap();
            p[0].ty = Ty::Dec;
            let got = write(&p, &mut None, &[Sent::Text], &["'1.50'".into()], false).remove(0);
            assert_eq!(got.trim_matches(['(', ')']).trim_end_matches(')'), want.trim_matches(['(', ')']).trim_end_matches(')'), "{sql}");
        }
        let p = told(&db.cat(), "SELECT IF(0, i, ?) FROM pt", &Temps::new()).unwrap();
        for (again, want) in [(true, "1.5"), (false, "NULL")] {
            let mut held = Some(vec![Ty::DateTime]);
            let got = write(&p, &mut held, &[Sent::Double], &["1.5".into()], again).remove(0);
            assert_eq!(db.q(&format!("SELECT {got}")) == want, again || db.q(&format!("SELECT {got}")) == "NULL", "{got}");
        }
    }

    #[test]
    fn an_invalid_document_aborts_before_another_arm_can_update() {
        let db = db();
        db.ok("INSERT INTO pt (id,i,j,u) VALUES (1,1,'0',0),(4,2,'7',0)");
        let sql = "UPDATE pt SET u=1 WHERE CASE i WHEN 1 THEN ? ELSE j END=7e0";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let arg = write(&params, &mut None, &[Sent::Text], &["'x'".into()], false).remove(0);
        assert!(db.err(&sql.replace('?', &arg)).contains("Invalid JSON text in argument"));
        assert_eq!(db.q("SELECT id FROM pt WHERE u=0 ORDER BY id"), "1, 4");
    }

    #[test]
    fn a_bound_clock_branch_can_be_null_beside_a_binary_member() {
        let db = Db::new();
        db.ok("CREATE TABLE clocks (id INT PRIMARY KEY, tm TIME)");
        db.ok("INSERT INTO clocks VALUES (1,'00:00:00'),(2,'00:00:05'),(3,'10:00:00'),(4,NULL)");
        for arm in ["IF(?, ?, ?)", "CASE WHEN ? THEN ? ELSE ? END", "CASE ? WHEN 1 THEN ? ELSE ? END"] {
            for list in [format!("0x05, {arm}"), format!("{arm}, 0x05")] {
                for (op, missing, found) in [
                    ("IN", "1, NULL, NULL, NULL", "1, 0, 1, NULL"),
                    ("NOT IN", "0, NULL, NULL, NULL", "0, 1, 0, NULL"),
                ] {
                    let sql = format!("SELECT tm {op} ({list}) FROM clocks ORDER BY id");
                    let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
                    let mut held = None;
                    for again in [false, true] {
                        for (value, want) in [("'x'", missing), ("''", missing), ("'10:00'", found)] {
                            let args = write(&params, &mut held, &[Sent::Double, Sent::Text, Sent::Text],
                                &["1".into(), value.into(), "'10:00'".into()], again && value == "'x'");
                            let stmt = args.iter().fold(sql.clone(), |s, a| s.replacen('?', a, 1));
                            assert_eq!(db.q(&stmt), want, "{stmt}");
                        }
                    }
                }
            }
        }
        let sql = "SELECT tm IN (0x05, ?) FROM clocks ORDER BY id";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let arg = write(&params, &mut None, &[Sent::Text], &["'x'".into()], false).remove(0);
        assert_eq!(db.q(&sql.replace('?', &arg)), "1, 0, 0, NULL");
    }

    #[test]
    fn a_clock_list_keeps_the_day_after_reprepare_and_zero_remains_a_date() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, d DATE, tm TIME)");
        db.ok("INSERT INTO t VALUES(1,'0000-00-00','00:00:00'),(2,'2024-05-00','10:00:00'),(3,'2024-01-01','00:00:05'),(4,NULL,NULL)");
        let mut wrong = Vec::new();
        for (col, member, cases) in [
            ("d", "TRUE", vec![(Sent::Double, "0", false, "1, 0, 0, NULL"),
                (Sent::Double, "0", true, "1, 0, 0, NULL"),
                (Sent::Double, "1", false, "NULL, NULL, NULL, NULL"),
                (Sent::Double, "20240500", false, "0, 1, 0, NULL")]),
            ("tm", "0x05", vec![(Sent::Text, "'2024-01-01 10:00:00'", false, "1, 1, 0, NULL"),
                (Sent::Double, "6000", false, "1, 0, 0, NULL"),
                (Sent::Text, "'2024-01-01 10:00:00'", true, "0, 0, 0, NULL"),
                (Sent::Double, "6000", false, "NULL, NULL, NULL, NULL"),
                (Sent::Text, "'10:00:00'", false, "0, 0, 0, NULL"),
                (Sent::Double, "0", false, "0, 0, 0, NULL"),
                (Sent::Double, "100000", false, "0, 0, 0, NULL")]),
            ("d", "TRUE", vec![(Sent::Double, "6000", false, "NULL, NULL, NULL, NULL"),
                (Sent::Double, "6000", true, "0, 0, 0, NULL"),
                (Sent::Text, "'2024-01-01 10:00:00'", false, "0, 0, 0, NULL"),
                (Sent::Text, "'2024-01-01'", false, "0, 0, 1, NULL")]),
            ("tm", "0x35", vec![(Sent::Text, "'2024-01-01 10:00:00'", false, "0, 1, 1, NULL"),
                (Sent::Text, "'2024-01-01 10:00:00'", true, "0, 0, 0, NULL")]),
        ] {
            for list in [format!("?, {member}"), format!("{member}, ?")] {
                let sql = format!("SELECT {col} IN ({list}) FROM t ORDER BY id");
                let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
                let mut held = None;
                for &(sent, lit, again, want) in &cases {
                    let value = write_in_mode(&params, &mut held, &[sent], &[lit.into()], again, "").remove(0);
                    let got = db.q(&sql.replace('?', &value));
                    if got != want { wrong.push(format!("{sql} {lit} after reprepare={again} -> {value} got {got}, want {want}")); }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn a_datetime_nullif_gives_a_list_marker_its_type() {
        let mut db = db();
        db.ok("INSERT INTO pt(id,ts,j,s) VALUES (1,'2024-05-06','0','abc'),(2,'2024-05-07','7','x')");
        let sql = "DELETE FROM pt WHERE NULLIF(ts,j) NOT IN (?,s)";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let arg = write(&params, &mut None, &[Sent::Text], &["''".into()], false).remove(0);
        let stmt = sql.replace('?', &arg);
        assert!(db.run(&stmt).is_err());
        db.s.lax = true;
        db.s.modes = crate::session::mode_bits("");
        assert_eq!(db.ok(&stmt).affected, 0);
        assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 2");
    }

    #[test]
    fn a_mixed_range_converts_the_selected_result_before_comparing() {
        let db = db();
        db.ok("INSERT INTO pt (id,i,j,u) VALUES (1,1,'0',0),(4,2,'7',0)");
        for bounds in ["5 AND '10'", "'5' AND 10", "5 AND CAST('10' AS JSON)"] {
            let sql = format!("UPDATE pt SET u=1 WHERE IF(i=1,?,j) BETWEEN {bounds}");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            let arg = write(&params, &mut held, &[Sent::Text], &["'x'".into()], false).remove(0);
            assert!(db.err(&sql.replace('?', &arg)).contains("Truncated incorrect DOUBLE"));
            assert_eq!(db.q("SELECT id FROM pt WHERE u=0 ORDER BY id"), "1, 4");
            let arg = write(&params, &mut held, &[Sent::Text], &["'7'".into()], false).remove(0);
            db.ok(&sql.replace('?', &arg));
            assert_eq!(db.q("SELECT id FROM pt WHERE u=1 ORDER BY id"), "1, 4");
            db.ok("UPDATE pt SET u=0");
        }
    }

    #[test]
    fn a_mixed_list_reads_the_selected_document_in_member_order() {
        let db = db();
        db.ok("INSERT INTO pt (id,i,j,u) VALUES (1,1,'0',0),(4,2,'7',0)");
        for probe in ["IF(i=1,?,j)", "CASE i WHEN 1 THEN ? ELSE j END"] {
            for (items, first_number) in [("7e0,'x'", true), ("'x',7e0", false)] {
                let sql = format!("UPDATE pt SET u=1 WHERE {probe} IN ({items})");
                let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
                let mut held = None;
                let mut bind = |sent, lit: &str| {
                    let arg = write(&params, &mut held, &[sent], &[lit.into()], false).remove(0);
                    sql.replace('?', &arg)
                };
                assert!(db.err(&bind(Sent::Text, "'x'")).contains("Invalid JSON text in argument"));
                assert_eq!(db.q("SELECT id FROM pt WHERE u=0 ORDER BY id"), "1, 4");
                db.ok(&bind(Sent::Double, "7"));
                db.ok("UPDATE pt SET u=0");
                let stmt = bind(Sent::Text, "'x'");
                if first_number {
                    assert!(db.err(&stmt).contains("Truncated incorrect DOUBLE"));
                } else {
                    db.ok(&stmt);
                    assert_eq!(db.q("SELECT id FROM pt WHERE u=1 ORDER BY id"), "1, 4");
                    db.ok("UPDATE pt SET u=0");
                }
            }
        }
    }

    #[test]
    fn binary_clock_range_after_reprepare() {
        let db = db();
        db.ok("INSERT INTO pt (id,tm) VALUES (1,'00:05:00'),(2,'10:00:00'),(3,NULL),(4,'-01:00:00'),(5,'838:59:59'),(6,'00:00:05'),(7,'00:00:00')");
        let sql = "SELECT id FROM pt WHERE tm BETWEEN 0x05 AND ? ORDER BY id";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        for (sent, lit, want) in [
            (Sent::Double, "8400000", "1, 2, 5, 6"),
            (Sent::Double, "1e30", "1, 2, 5, 6"),
            (Sent::Double, "20240101101112", "1, 2, 4, 6, 7"),
            (Sent::Text, "'2000-01-01 10:00:00'", ""),
            (Sent::Text, "'2099-01-01 10:00:00'", "1, 2, 4, 5, 6, 7"),
        ] {
            let mut held = None;
            for again in [true, false] {
                let arg = write(&params, &mut held, &[sent], &[lit.into()], again).remove(0);
                assert_eq!(db.q(&sql.replace('?', &arg)), want, "{arg}");
            }
        }
    }

    #[test]
    fn a_bound_clock_and_a_number_do_not_give_the_same_binary_range() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.ok("CREATE TABLE w (id INT PRIMARY KEY, tm TIME)");
        let insert = "INSERT INTO w VALUES (1,'00:05:00'),(2,'10:00:00'),(3,NULL),(4,'-01:00:00'),(5,'838:59:59'),(6,'00:00:05'),(7,'00:00:00')";
        let n = "20240101101112";
        for (op, literal, bound, left_literal, left_bound) in [
            ("BETWEEN", "1, 2, 6", "1, 2, 4, 6, 7", "3, 4, 5, 7", "3, 5"),
            ("NOT BETWEEN", "4, 5, 7", "5", "1, 2, 3, 6", "1, 2, 3, 4, 6, 7"),
        ] {
            for write_rows in [false, true] {
                let sql = if write_rows { "DELETE FROM w" } else { "SELECT id FROM w" };
                let sql = format!("{sql} WHERE tm {op} 0x05 AND ?{}", if write_rows { "" } else { " ORDER BY id" });
                let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
                let mut held = None;
                for prepared in [false, true, true] {
                    db.ok("DELETE FROM w");
                    db.ok(insert);
                    let hi = if prepared { write(&params, &mut held, &[Sent::Double], &[n.into()], false).remove(0) } else { n.into() };
                    let query = sql.replace('?', &hi);
                    if write_rows {
                        db.ok(&query);
                        assert_eq!(db.q("SELECT id FROM w ORDER BY id"), if prepared { left_bound } else { left_literal }, "{query}");
                    } else {
                        assert_eq!(db.q(&query), if prepared { bound } else { literal }, "{query}");
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_list_markers_after_the_table_changes() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, d DATE, i INT, tm TIME)");
        db.ok("INSERT INTO t VALUES(1,'0000-00-00',7,'00:00:00'),(2,'2024-05-00',7,'10:00:00'),(3,NULL,NULL,NULL)");
        let mut wrong = Vec::new();
        for (cond, cases) in [
            ("d IN (?, i)", vec![(Sent::Text, "'x'", false, "NULL, NULL, NULL"),
                (Sent::Double, "0", false, "1, 0, NULL"), (Sent::Text, "''", true, "1, 0, NULL"),
                (Sent::Text, "'2024-05-00'", false, "0, 1, NULL"), (Sent::Text, "'x'", false, "1, 0, NULL")]),
            ("d IN (?, TRUE)", vec![(Sent::Text, "'x'", false, "NULL, NULL, NULL"),
                (Sent::Text, "''", true, "1, 0, NULL"), (Sent::Double, "20240500", false, "0, 1, NULL")]),
            ("tm IN (0x05, ?)", vec![(Sent::Double, "100000", false, "1, 1, NULL"),
                (Sent::Text, "''", true, "1, 0, NULL"), (Sent::Text, "'10:00'", false, "1, 1, NULL"),
                (Sent::Double, "100000", false, "0, 1, NULL"), (Sent::Double, "8400000", false, "0, 0, NULL")]),
        ] {
            let sql = format!("SELECT {cond} FROM t ORDER BY id");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            for (sent, value, again, expected) in cases {
                let arg = write_in_mode(&params, &mut held, &[sent], &[value.to_string()], again, "").remove(0);
                let got = db.q(&sql.replace('?', &arg));
                if got != expected { wrong.push(format!("{cond} {value} -> {arg} {got} expected {expected}")); }
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn a_bound_text_branch_in_a_date_list_can_change_type() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("CREATE TABLE t(d DATE)");
        db.ok("INSERT INTO t VALUES('0000-00-00')");
        let sql = "SELECT d IN (IF(?,?,?), -?) FROM t";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        for (again, want) in [(false, "NULL"), (true, "1")] {
            let args = write_in_mode(&params, &mut held, &[Sent::Double, Sent::Text, Sent::Text, Sent::Double],
                &["1".into(), "'x'".into(), "'2024-01-01'".into(), "5".into()], again, "");
            let stmt = args.iter().fold(sql.to_string(), |s, a| s.replacen('?', a, 1));
            assert_eq!(db.q(&stmt), want, "{stmt}");
        }
    }

    #[test]
    fn a_bound_text_with_a_clock_column_is_read_when_reached() {
        let mut db = Db::new();
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, tm TIME, t3 TIME(3))");
        db.ok("INSERT INTO t VALUES(1,'00:00','09:00'),(2,'09:30','09:30'),(3,NULL,'09:30')");
        let sql = "DELETE FROM t WHERE tm NOT IN (t3, ?)";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        for again in [false, true] {
            let v = write(&params, &mut held, &[Sent::Text], &["'nope'".into()], again).remove(0);
            assert!(db.err(&sql.replace('?', &v)).to_lowercase().contains("time"));
            assert_eq!(db.q(&format!("SELECT tm NOT IN (t3,{v}) FROM t ORDER BY id")), "1, 0, NULL");
        }
        db.s.modes = crate::session::mode_bits("");
        db.s.lax = true;
        let v = write(&params, &mut held, &[Sent::Text], &["'nope'".into()], false).remove(0);
        assert_eq!(db.ok(&sql.replace('?', &v)).affected, 1);
        assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "2, 3");
    }

    #[test]
    fn bound_members_of_a_clock_list() {
        let db = Db::new();
        let values = [(Sent::Text, "'10:11:12'"), (Sent::Text, "'20:00:00'")];
        for fsp in [0, 3, 6] {
            let name = format!("clocks{fsp}");
            db.ok(&format!("CREATE TABLE {name} (id INT PRIMARY KEY, tm TIME({fsp}), hit INT DEFAULT 0, KEY(tm))"));
            db.ok(&format!("INSERT INTO {name} (id,tm) VALUES (1,'10:11:12'),(2,'20:00:00'),(3,'-01:00:00'),(4,NULL)"));
            for (list, count, want) in [
                ("?", 1, "1"),
                ("?,?", 2, "1, 2"),
                ("?,200000", 1, "1, 2"),
                ("?,'20:00:00'", 1, "1, 2"),
                ("'10:11:12','20:00:00'", 0, "1, 2"),
                ("'10:11:12',NULL", 0, "1"),
            ] {
                let sql = format!("UPDATE {name} SET hit=1 WHERE tm IN ({list})");
                let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
                let (sent, lits): (Vec<_>, Vec<_>) = values[..count].iter().map(|(s, t)| (*s, t.to_string())).unzip();
                let mut text = sql;
                for value in write(&params, &mut None, &sent, &lits, false) {
                    text = text.replacen('?', &value, 1);
                }
                db.ok(&text);
                assert_eq!(db.q(&format!("SELECT id FROM {name} WHERE hit=1 ORDER BY id")), want, "{text}");
                db.ok(&format!("UPDATE {name} SET hit=0"));
            }
        }
    }

    #[test]
    fn a_numeric_comparison_reads_json_markers_as_documents() {
        let db = db();
        db.ok(r#"INSERT INTO pt (id,i,j) VALUES (1,1,'0'),(2,2,'"x"'),(3,1,'[1]'),(4,2,'7'),(5,1,NULL),(6,2,'"7"')"#);
        for value in ["CASE i WHEN 1 THEN ? WHEN 2 THEN j END", "IF(i=1,?,j)"] {
            let sql = format!("UPDATE pt SET u=1 WHERE {value}=7e0");
            assert!(db.err(&sql.replace('?', "'0'")).contains("Invalid JSON value for CAST to DOUBLE"));
            assert_eq!(db.q("SELECT COUNT(*) FROM pt WHERE u=1"), "0");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            for (lit, ids) in [("'0'", "4"), ("'7'", "1, 3, 4, 5"), (r#"'"7"'"#, "4")] {
                let arg = write(&params, &mut held, &[Sent::Text], &[lit.into()], false).remove(0);
                db.ok(&sql.replace('?', &arg));
                assert_eq!(db.q("SELECT id FROM pt WHERE u=1 ORDER BY id"), ids);
                db.ok("UPDATE pt SET u=NULL");
            }
            let arg = write(&params, &mut held, &[Sent::Text], &["'x'".into()], false).remove(0);
            assert!(db.err(&sql.replace('?', &arg)).contains("Invalid JSON text in argument"));
            for (sent, lit) in [(Sent::Double, "7"), (Sent::Null, "NULL"), (Sent::Text, "'0'")] {
                let arg = write(&params, &mut held, &[sent], &[lit.into()], false).remove(0);
                assert!(db.err(&sql.replace('?', &arg)).contains("Invalid JSON value for CAST to DOUBLE"));
            }
            let arg = write(&params, &mut held, &[Sent::Text], &["'x'".into()], false).remove(0);
            assert!(db.err(&sql.replace('?', &arg)).contains("Truncated incorrect DOUBLE"));
            assert_eq!(db.q("SELECT COUNT(*) FROM pt WHERE u=1"), "0");
            let sql = format!("SELECT id FROM pt WHERE {value} NOT LIKE 'x%' ORDER BY id");
            assert_eq!(run(&db, &sql, &mut None, &[(Sent::Text, "'x'")]), "2, 4, 6");
        }
    }

    #[test]
    fn a_json_arm_takes_the_comparison_type_across_bindings() {
        let db = db();
        db.ok(r#"INSERT INTO pt (id,i,j) VALUES (1,1,'0'),(2,2,'"x"'),(3,2,'7'),(4,2,'"7"')"#);
        for value in ["CASE WHEN i=1 THEN ? ELSE j END", "IF(i=1,?,j)"] {
            for (op, ids) in [("='7'", "4"), ("=CAST('7' AS JSON)", "3"), (" IN (7e0,5e0)", "3")] {
                let sql = format!("SELECT id FROM pt WHERE {value}{op} ORDER BY id");
                assert_eq!(run(&db, &sql, &mut None, &[(Sent::Text, "'0'")]), ids);
            }
            let sql = format!("UPDATE pt SET u=1 WHERE {value} BETWEEN 5 AND 10");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            for (sent, lit, error) in [
                (Sent::Null, "NULL", "Invalid JSON value"),
                (Sent::Text, "'x'", "Truncated incorrect DOUBLE"),
                (Sent::Double, "7", "Invalid JSON value"),
                (Sent::Null, "NULL", "Invalid JSON value"),
            ] {
                let arg = write(&params, &mut held, &[sent], &[lit.into()], false).remove(0);
                assert!(db.err(&sql.replace('?', &arg)).contains(error));
            }
        }
        assert_eq!(db.q("SELECT COUNT(*) FROM pt WHERE u=1"), "0");
    }

    #[test]
    fn reprepare_year_fallback_keeps_the_new_text() {
        let db = db();
        db.ok("CREATE TABLE years (id INT PRIMARY KEY, y YEAR)");
        db.ok("INSERT INTO years VALUES (1,2024),(2,NULL)");
        let sql = "SELECT COALESCE(y, ?) FROM years ORDER BY id";
        let params = told(&Catalog::load(&db).unwrap(), sql, &Temps::new()).unwrap();
        let mut held = None;
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Text, "'9.5'")]), "2024, 9");
        // The same statement after replacing the table. The first send
        // at reprepare determines the type for later executions too.
        let arg = write(&params, &mut held, &[Sent::Text], &["'9.5'".into()], true).remove(0);
        assert_eq!(db.q(&sql.replace('?', &arg)), "2024, 9.5");
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Text, "'007'")]), "2024, 007");
    }

    #[test]
    fn range_day_missing_or_invalid_bound_keeps_the_other_comparison() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,tm) VALUES (1,'2023-05-06','00:05:00'),(2,'2024-02-29','-01:00:00'),(3,NULL,NULL)");
        let sql = "SELECT tm BETWEEN ? AND dt FROM pt ORDER BY id";
        assert_eq!(run(&db, sql, &mut None, &[(Sent::Double, "1e30")]), "0, 0, NULL");
        let sql = "DELETE FROM pt WHERE tm NOT BETWEEN ? AND dt";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        for (sent, value) in [(Sent::Double, "1e30"), (Sent::Text, "'x'"), (Sent::Double, "8400000")] {
            let bound = write(&params, &mut None, &[sent], &[value.into()], false);
            assert!(db.err(&sql.replace('?', &bound[0])).contains("Incorrect datetime value"));
            assert_eq!(db.q("SELECT COUNT(*) FROM pt"), "3");
        }
        let sql = "SELECT tm BETWEEN dt AND ? FROM pt ORDER BY id";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        for (mode, expected) in [("NO_ZERO_IN_DATE", "NULL, NULL, NULL"), ("", "0, 0, NULL")] {
            let bound = write_in_mode(&params, &mut None, &[Sent::Double], &["8400000".into()], false, mode);
            assert_eq!(db.q(&sql.replace('?', &bound[0])), expected);
        }
        // Without a day operand the same number stays a clock.
        let params = told(&db.cat(), "SELECT tm BETWEEN s AND ? FROM pt", &Temps::new()).unwrap();
        let as_clock = |mode| write_in_mode(&params, &mut None, &[Sent::Double], &["8400000".into()], false, mode);
        assert_eq!(as_clock(""), as_clock("NO_ZERO_IN_DATE"));
        // With a missing endpoint a dynamic number still compares with
        // the column's digits. A temporal value instead reads YYMMDD.
        let sql = "SELECT dt BETWEEN ? AND NULL FROM pt ORDER BY id";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Double, "240101")]), "0, NULL, NULL");
        write(&params, &mut held, &[Sent::Text], &["''".into()], true);
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Double, "240101")]), "NULL, NULL, NULL");
    }

    #[test]
    fn a_reprepared_day_retains_its_comparison_parts() {
        let db = db();
        db.ok("INSERT INTO pt (id,dt,ts) VALUES (1,'2024-01-01','2024-01-01'),(2,'2024-05-13','2024-05-13'),(3,NULL,NULL)");
        for sql in ["SELECT ts BETWEEN NULL AND ? FROM pt ORDER BY id", "SELECT dt BETWEEN NULL AND ? FROM pt ORDER BY id"] {
            let params = told(&db.cat(), sql, &Temps::new()).unwrap();
            for (sent, lit) in [(Sent::Text, "'2024-02-31'"), (Sent::Text, "'2024-02-30 10:00:00'"), (Sent::Double, "20240231")] {
                let mut held = None;
                for again in [false, true, false] {
                    let bound = write_in_mode(&params, &mut held, &[sent], &[lit.into()], again, "");
                    let q = sql.replace('?', &bound[0]);
                    assert_eq!(db.q(&q), "NULL, 0, NULL", "{q}, reprepare {again}");
                }
            }
        }
    }

    #[test]
    fn date_extrema_and_nullif_keep_calendar_parts_after_a_table_change() {
        let mut db = db();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("INSERT INTO pt(id,dt) VALUES (1,'2024-01-01'),(2,'2024-05-13'),(3,'0000-00-00'),(4,'2024-05-00')");
        for (op, bad, partial) in [
            ("LEAST", "2024-01-01, 2024-02-31, 0000-00-00, 2024-02-31", "2024-01-01, 2024-05-00, 0000-00-00, 2024-05-00"),
            ("NULLIF", "2024-01-01, 2024-05-13, 0000-00-00, 2024-05-00", "2024-01-01, 2024-05-13, 0000-00-00, NULL"),
        ] {
            let sql = format!("SELECT {op}(dt, ?) FROM pt ORDER BY id");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            for (again, v, want) in [(true, "'2024-02-31'", bad), (false, "'2024-05-00'", partial)] {
                let lit = write_in_mode(&params, &mut held, &[Sent::Text], &[v.into()], again, "");
                let q = sql.replace('?', &lit[0]);
                assert_eq!(db.q(&q), want, "{q}");
            }
            if op == "LEAST" {
                let lit = write_in_mode(&params, &mut held, &[Sent::Text], &["'2024-02-30 10:00:00'".into()], false, "");
                let q = sql.replace('?', &lit[0]);
                assert_eq!(db.q(&q), "2024-01-01 00:00:00.000000, 2024-02-30 10:00:00.000000, 0000-00-00 00:00:00.000000, 2024-02-30 10:00:00.000000", "{q}");
            }
        }
    }

    #[test]
    fn numeric_date_extrema_retain_the_day_until_a_clock_is_bound() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,ts) VALUES (1,'2024-05-06','2024-05-06 10:00:00'),(2,'1999-12-31','1999-12-31'),(3,NULL,NULL)");
        for field in ["dt", "DATE(ts)"] {
            for args in [format!("{field}, ?"), format!("?, {field}")] {
                for op in ["LEAST", "GREATEST"] {
                    let sql = format!("SELECT {op}({args}) FROM pt ORDER BY id");
                    let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
                    let mut held = None;
                    for (num, day) in [
                        ("20240101", "2024-01-01"), ("20240231", "2024-02-31"),
                        ("20240500", "2024-05-00"), ("99999999", "16383-15-31"), ("1e30", "16383-15-31"),
                        ("20240101101112", "2024-01-01 10:11:12.000000"), ("20240101", "2024-01-01 00:00:00.000000"),
                    ] {
                        let lit = write(&params, &mut held, &[Sent::Double], &[num.into()], false);
                        let q = sql.replace('?', &lit[0]);
                        let Stmt::Select(sel) = Db::stmt(&q) else { panic!("{q}") };
                        let result = select(&sel, &db.cat(), &db, &mut Ctx::default(), &db.s).unwrap();
                        let timed = day.contains(':');
                        let kind = if timed { Kind::DateTime { fsp: 6 } } else { Kind::Date };
                        assert_eq!(result.columns[0].kind, Some(kind), "{q}");
                        let clock = if timed { " 00:00:00.000000" } else { "" };
                        let later = format!("2024-05-06{clock}");
                        let earlier = format!("1999-12-31{clock}");
                        let high = day == "16383-15-31";
                        let want = match (op, high) {
                            ("LEAST", true) => format!("{later}, {earlier}, NULL"),
                            ("LEAST", false) => format!("{day}, {earlier}, NULL"),
                            (_, true) => format!("{day}, {day}, NULL"),
                            (_, false) => format!("{later}, {day}, NULL"),
                        };
                        assert_eq!(db.q(&q), want, "{q}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_date_extremum_reinfers_the_type_after_a_table_change() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt) VALUES (1,'2024-05-06')");
        let sql = "SELECT LEAST(dt, ?) FROM pt";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        for (num, again, kind, want) in [
            ("0", false, Kind::DateTime { fsp: 6 }, "0000-00-00 00:00:00.000000"),
            ("20240231", false, Kind::DateTime { fsp: 6 }, "2024-02-31 00:00:00.000000"),
            ("20240101", true, Kind::Date, "2024-01-01"),
            ("20240500", false, Kind::Date, "2024-05-00"),
        ] {
            let lit = write(&params, &mut held, &[Sent::Double], &[num.into()], again);
            let q = sql.replace('?', &lit[0]);
            let Stmt::Select(sel) = Db::stmt(&q) else { panic!("{q}") };
            let result = select(&sel, &db.cat(), &db, &mut Ctx::default(), &db.s).unwrap();
            assert_eq!(result.columns[0].kind, Some(kind), "{q}");
            assert_eq!(db.q(&q), want, "{q}");
        }
    }

    #[test]
    fn a_failed_numeric_day_after_reprepare_compares_as_a_day_with_a_text_result() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt) VALUES (1,'2024-05-06'),(2,'1999-12-31')");
        for (op, want) in [("LEAST", "2024-05-06, 1999-12-31"), ("GREATEST", "16383-15-31, 16383-15-31")] {
            let sql = format!("SELECT {op}(dt, ?) FROM pt ORDER BY id");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            for value in ["1e30", "99999999"] {
                let mut held = None;
                let lit = write(&params, &mut held, &[Sent::Double], &[value.into()], true);
                let q = sql.replace('?', &lit[0]);
                assert_eq!(held.as_deref(), Some([Ty::Text].as_slice()));
                assert_eq!(db.q(&q), want, "{q}");
            }
        }
    }

    #[test]
    fn a_short_number_in_a_date_extremum_depends_on_the_held_type() {
        let mut db = db();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("INSERT INTO pt(id,dt) VALUES(1,'2024-05-06'),(2,'1999-12-31'),(3,NULL)");
        let sql = "SELECT MIN(LEAST(dt, ?)), MAX(LEAST(dt, ?)) FROM pt";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        for (v, want) in [
            ("7", "1999-12-31|2000-00-07"), ("31", "1999-12-31|2000-00-31"),
            ("101", "1999-12-31|2000-01-01"), ("0", "0000-00-00 00:00:00.000000|0000-00-00 00:00:00.000000"),
            ("7", "NULL|NULL"),
        ] {
            let lit = write_in_mode(&params, &mut held, &[Sent::Double; 2], &[v.into(), v.into()], false, "");
            let q = sql.replace('?', &lit[0]);
            assert_eq!(db.q(&q), want, "{q}");
        }
    }

    #[test]
    fn a_mixed_range_binds_an_invalid_endpoint_as_unknown() {
        let db = db();
        db.ok("INSERT INTO pt(id,ts,i) VALUES(1,'2024-05-06',7),(2,'2024-05-06 10:11:12',0),(3,NULL,1)");
        for (condition, value, expected) in [
            ("NULLIF(ts,i) <= ?", "''", ""),
            ("NULLIF(ts,i) <= ?", "'2024-05-06'", "1"),
            ("NULLIF(DATE'2024-05-06',5e-1) NOT BETWEEN ts AND ?", "'7.0'", "2"),
        ] {
            let sql = format!("SELECT id FROM pt WHERE {condition} ORDER BY id");
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let marker = write(&params, &mut None, &[Sent::Text], &[value.into()], false);
            assert_eq!(db.q(&sql.replace('?', &marker[0])), expected, "{condition}");
        }
    }

    #[test]
    fn range_day_compares_bound_parts_without_storing_an_impossible_date() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,tm) VALUES (1,'2024-02-29','10:00:00'),(2,'2024-03-01','20:00:00'),(3,NULL,NULL),(4,'2030-01-01','01:00:00')");
        let sql = "SELECT dt BETWEEN ? AND tm FROM pt ORDER BY id";
        let bad = [(Sent::Text, "'2024-02-31'")];
        assert_eq!(run(&db, sql, &mut None, &bad), "0, 1, NULL, 0");
        assert_eq!(run(&db, "SELECT dt BETWEEN NULL AND ? FROM pt ORDER BY id", &mut None, &bad), "NULL, 0, NULL, 0");
        assert_eq!(run(&db, "SELECT ? BETWEEN dt AND tm FROM pt ORDER BY id", &mut None, &bad), "1, 0, NULL, 0");
        assert_eq!(run(&db, sql, &mut None, &[(Sent::Text, "'2024-01-32'")]), "NULL, NULL, NULL, 0");
        let sql = "DELETE FROM pt WHERE dt NOT BETWEEN ? AND tm";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let bound = |value: &str| sql.replace('?', &write(&params, &mut None, &[Sent::Text], &[value.into()], false)[0]);
        assert!(db.run(&bound("'2024-13-01'")).is_err());
        assert!(db.run("INSERT INTO pt(id,dt) VALUES (5,'2024-02-31')").is_err());
        assert_eq!(db.ok(&bound("'2024-02-31'")).affected, 2);
        assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "2, 3");
    }

    #[test]
    fn range_clock_constant_converted_before_a_reprepared_number() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,ts) VALUES (1,'2024-01-01','2024-01-01 10:11:12'),(2,'9999-12-31','9999-12-31 23:59:59')");
        for (field, small, large) in [("dt", "1, 0", "0, 0"), ("ts", "1, 1", "0, 1")] {
            let sql = format!("SELECT {} BETWEEN ? AND TIME '10:00:00' FROM pt ORDER BY id", field);
            let params = told(&db.cat(), &sql, &Temps::new()).unwrap();
            let mut held = None;
            write(&params, &mut held, &[Sent::Text], &["''".into()], true);
            for (v, expected) in [("0", small), ("20240101101113", large), ("1e30", small), ("20240101.1", small)] {
                assert_eq!(run(&db, &sql, &mut held, &[(Sent::Double, v)]), expected, "{} {}", field, v);
            }
            for v in ["'x'", "'2024-01-01'", "'0'"] {
                assert_eq!(run(&db, &sql, &mut held, &[(Sent::Text, v)]), small, "{} {}", field, v);
            }
        }
    }

    #[test]
    fn range_day_clock_uses_the_wire_type_of_a_numeric_bound() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,tm) VALUES (1,'2024-01-01','10:11:12'),(2,'2024-01-01','20:00:00'),(3,'2024-05-05','00:00:00')");
        let sql = "SELECT tm BETWEEN dt AND ? FROM pt ORDER BY id";
        for (sent, value, expected) in [
            (Sent::Time, "'20:00:00'", "1, 1, 1"),
            (Sent::Text, "'00:00:00'", "0, 0, 1"),
            (Sent::Text, "'0000-00-00'", "NULL, NULL, NULL"),
            (Sent::Int, "0", "0, 0, 1"),
            (Sent::Double, "100000", "0, 0, 1"),
            (Sent::Double, "240101", "1, 1, 1"),
            (Sent::Double, "20240101101112", "1, 0, 1"),
            (Sent::Int, "20240101101112", "0, 0, 0"),
            (Sent::Text, "'20300101101112'", "1, 1, 1"),
        ] {
            assert_eq!(run(&db, sql, &mut None, &[(sent, value)]), expected, "{:?} {}", sent, value);
        }
    }

    #[test]
    fn range_clock_after_table_change_keeps_a_supplied_datetime() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,tm) VALUES (1,'2024-01-01','00:00:00')");
        let sql = "SELECT tm BETWEEN dt AND ? FROM pt";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        for (first, expected) in [("'2024-01-01 10:00:00'", "0"), ("'2024-01-01'", "0"), ("'10:00:00'", "1")] {
            let mut held = None;
            write(&params, &mut held, &[Sent::Text], &[first.into()], true);
            assert_eq!(run(&db, sql, &mut held, &[(Sent::Double, "0")]), expected);
            assert_eq!(run(&db, sql, &mut held, &[(Sent::Double, "20240101101112")]), expected);
        }
    }

    #[test]
    fn range_day_bound_preserves_the_date_supplied_with_a_clock() {
        let db = db();
        db.ok("INSERT INTO pt(id,dt,tm) VALUES (1,'2024-01-01','00:05:00'),(2,'2024-02-29','-01:00:00'),(3,NULL,NULL)");
        let sql = "SELECT tm BETWEEN dt AND ? FROM pt ORDER BY id";
        let mut held = None;
        for (sent, value, expected) in [
            (Sent::Double, "0", "0, 1, NULL"),
            (Sent::Text, "'10:00'", "1, 1, NULL"),
            (Sent::Text, "'2024-01-01 10:00:00'", "0, 0, NULL"),
            (Sent::Text, "'2030-01-01 10:00:00'", "1, 1, NULL"),
            (Sent::Date, "'2030-01-01'", "1, 1, NULL"),
        ] {
            assert_eq!(run(&db, sql, &mut held, &[(sent, value)]), expected, "{}", value);
        }
        // After the table changes, a non-date can leave a numeric
        // bound numeric even if its digits spell a datetime.
        let sql = "SELECT dt BETWEEN ? AND TIME '10:00:00' FROM pt ORDER BY id";
        assert_eq!(run(&db, sql, &mut None, &[(Sent::Int, "0")]), "1, 1, NULL");
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Double, "20240101000000")]), "1, 1, NULL");
        write(&params, &mut held, &[Sent::Text], &["''".into()], true);
        assert_eq!(run(&db, sql, &mut held, &[(Sent::Double, "20240101000000")]), "0, 0, NULL");
    }

    #[test]
    fn a_date_and_a_text_column_in_one_range() {
        let db = db();
        db.ok("INSERT INTO pt (id, dt, s) VALUES (1,'2024-02-10','2024-2-3'), (2,'2024-02-10','20240211'), (3,'2024-02-10','2024-02-10 00:00:01'), (4,'2024-02-10','x'), (5,'2024-02-10',NULL)");
        for (expr, want) in [
            ("? BETWEEN s AND dt", "1, 0, 0, 1, NULL"),
            ("dt BETWEEN s AND ?", "1, 0, 0, 1, NULL"),
            ("s BETWEEN dt AND ?", "0, 0, 0, 0, NULL"),
            ("dt BETWEEN ? AND s", "0, 1, 1, 0, NULL"),
            ("s BETWEEN ? AND dt", "0, 0, 0, 0, NULL"),
            ("? BETWEEN dt AND s", "0, 1, 1, 0, NULL"),
        ] {
            let sql = format!("SELECT {} FROM pt ORDER BY id", expr);
            assert_eq!(run(&db, &sql, &mut None, &[(Sent::Text, "'2024-02-10'")]), want, "{}", expr);
        }
        assert!(db.err("DELETE FROM pt WHERE '2024-02-10' BETWEEN s AND dt").contains("Incorrect datetime value"));
        assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 2, 3, 4, 5");
    }

    #[test]
    fn a_timestamp_does_not_turn_a_numeric_range_into_a_date_range() {
        let db = db();
        db.ok("INSERT INTO pt (id, d) VALUES (1, 0), (2, 10)");
        let sql = "DELETE FROM pt WHERE NOT (? BETWEEN d AND 5)";
        let params = told(&db.cat(), sql, &Temps::new()).unwrap();
        let mut held = None;
        write(&params, &mut held, &[Sent::DateTime], &["'2024-01-01 00:00:00'".into()], false);
        let arg = write(&params, &mut held, &[Sent::Text], &["'2024-01-01'".into()], true).remove(0);
        assert!(!db.err(&sql.replace('?', &arg)).is_empty());
        assert_eq!(db.q("SELECT id FROM pt ORDER BY id"), "1, 2");
    }

    #[test]
    fn a_range_after_its_table_changed() {
        let db = db();
        db.ok("INSERT INTO pt (id, dt, s) VALUES (1,'2024-02-10','2024-02-10'), (2,'2024-02-10',NULL)");
        let sql = "SELECT NOT (? BETWEEN dt AND s) FROM pt ORDER BY id";
        let p = told(&Catalog::load(&db).unwrap(), sql, &Temps::new()).unwrap();
        let mut held = None;
        let mut ask = |again, sent, lit: &str| {
            let values = write(&p, &mut held, &[sent], &[lit.into()], again);
            db.q(&sql.replace('?', &values[0]))
        };
        assert_eq!(ask(true, Sent::Text, "'x'"), "1, 1");
        assert_eq!(ask(false, Sent::Double, "1.5"), "1, 1");
        assert_eq!(ask(false, Sent::DateTime, "'2024-02-10 00:00:00'"), "0, NULL");
        assert_eq!(ask(false, Sent::Text, "'9007199254740993'"), "NULL, NULL");
    }

    #[test]
    fn a_text_beside_a_decimal_is_one() {
        use Sent::{Double, Text};
        let db = db();
        db.ok("INSERT INTO pt (id, i, d, s, dt) VALUES (1, 3, 0.10, 'a', '2024-03-01')");
        let q = |sql: &str, vals: &[(Sent, &str)]| run(&db, sql, &mut None, vals);
        assert_eq!(q("SELECT d + ? = 0.3 FROM pt", &[(Text, "'0.2'")]), "1");
        assert_eq!(q("SELECT i * ? FROM pt", &[(Text, "'2'")]), "6");
        assert_eq!(q("SELECT id FROM pt WHERE d = ? AND i IN (?, ?)", &[(Text, "'0.1'"), (Text, "'9'"), (Text, "'3'")]), "1");
        assert_eq!(q("SELECT IF(i > ?, ?, d) FROM pt", &[(Text, "'1'"), (Text, "'n/a'")]), "n/a");
        assert_eq!(q("SELECT DATE_ADD(?, INTERVAL ? DAY)", &[(Text, "'2024-02-28'"), (Text, "'2'")]), "2024-03-01");
        assert_eq!(q("SELECT i + ? FROM pt", &[(Double, "0.5")]), "3.5");
        assert_eq!(q("SELECT i + ? FROM pt", &[(Sent::Null, "NULL")]), "NULL");
        // The value is never read as SQL.
        assert_eq!(q("SELECT CONCAT(s, ?) FROM pt", &[(Text, "'/*;*/ b\\'c'")]), "a/*;*/ b'c");
    }

    /// MySQL prepares again for a value of another kind, and that stays.
    #[test]
    fn a_value_of_another_kind_changes_the_type() {
        let db = db();
        let mut held = None;
        run(&db, "SELECT 1 FROM pt WHERE i = ?", &mut held, &[(Sent::Text, "'7'")]);
        assert_eq!(held, None);
        run(&db, "SELECT 1 FROM pt WHERE i = ?", &mut held, &[(Sent::Text, "'1.5'")]);
        assert_eq!(held, Some(vec![Ty::Dec]));
        run(&db, "SELECT 1 FROM pt WHERE i = ?", &mut held, &[(Sent::Text, "'7'")]);
        assert_eq!(held, Some(vec![Ty::Dec]));
    }

    #[test]
    fn a_select_item_is_titled_as_written() {
        let title = |item: &str| {
            let Stmt::Select(s) = crate::parse_script(&format!("SELECT {} FROM pt", item)).unwrap().pop().unwrap().stmt else { panic!() };
            let SelItem::Expr(_, t) = s.items[0].clone() else { panic!() };
            t
        };
        for (item, want) in [
            // Comments and texts of the user's, also those that were nadb's.
            ("/*?*/ 1", None),
            ("/*?*/1/*;*/", None),
            ("/*nadb @x*/1/*nadb*/", None),
            ("/*?*/ i + 1", Some("i + 1")),
            ("/*?*/i/*;*/ + 1", Some("i/*;*/ + 1")),
            ("/*nadb @x*/i/*nadb*/ + 1", Some("i/*nadb*/ + 1")),
            ("CONCAT(/*?*/'a'/*;*/, 'b')", Some("CONCAT(/*?*/'a'/*;*/, 'b')")),
            ("CONCAT('/*?*/x/*;*/', 'b')", Some("CONCAT('/*?*/x/*;*/', 'b')")),
            ("CONCAT('/*nadb ', '*/')", Some("CONCAT('/*nadb ', '*/')")),
            ("CONCAT('|\u{1}', a |\u{1} b)", Some("CONCAT('|\u{1}', a || b)")),
            // The front of what is not printed is not in a name (as MySQL).
            ("'\u{1} \n a\u{1}b '", Some("a\u{1}b ")),
            ("1 AS '\\0row'", Some("row")),
            ("1 '\u{1}'", Some("")),
            ("1 ` a`", Some("a")),
        ] {
            assert_eq!(title(item).as_deref(), want, "{}", item);
        }
    }

    /// What goes after an item that a value is put into, and where.
    #[test]
    fn items_with_a_parameter_or_a_variable_are_named() {
        let named = |sql: &str| {
            let (text, at) = marked_text(sql);
            let (_, mut titles) = crate::parser::parse_marked(&text, "", &at).unwrap();
            let mut out = text;
            while let Some((at, t)) = titles.pop() {
                out.insert_str(at, &format!(" AS <{}>", t));
            }
            out
        };
        for (sql, want) in [
            ("SELECT ?, ? x, i, /*?*/ 1, /*?*/ ? /*;*/ FROM pt", "SELECT '?' AS <?>, '?' x, i, /*?*/ 1, /*?*/ '?' AS <?> /*;*/ FROM pt"),
            ("SELECT CONCAT(?, '?1', /*?*/ 'a'), ? + 1", "SELECT CONCAT('?', '?1', /*?*/ 'a') AS <CONCAT(?, '?1', /*?*/ 'a')>, '?' + 1 AS <? + 1>"),
            ("SELECT * FROM (SELECT ? UNION SELECT ?) q WHERE i IN (SELECT ? + 1)", "SELECT * FROM (SELECT '?' AS <?> UNION SELECT '?' AS <?>) q WHERE i IN (SELECT '?' + 1 AS <? + 1>)"),
            ("SELECT (SELECT ?), EXISTS(SELECT ?)", "SELECT (SELECT '?' AS <?>) AS <(SELECT ?)>, EXISTS(SELECT '?' AS <?>) AS <EXISTS(SELECT ?)>"),
            ("INSERT INTO pt (id, s) SELECT ?, s FROM pt WHERE id = ?", "INSERT INTO pt (id, s) SELECT '?' AS <?>, s FROM pt WHERE id = '?'"),
            ("UPDATE pt SET s = ? WHERE id = ?", "UPDATE pt SET s = '?' WHERE id = '?'"),
        ] {
            // (`marked_text` takes the ? of a text and a comment too: not told apart there.)
            let hidden = |t: &str| t.replace("/*?*/", "/*\u{5}*/").replace("'?1'", "'\u{5}1'");
            let shown = named(&hidden(sql));
            assert_eq!(shown.replace('\u{5}', "?"), want, "{}", sql);
        }
        let sql = "SELECT UPPER(@a), @a, /*nadb @a*/ @a = 1 x, @b FROM (SELECT @a) q";
        let at: Vec<usize> = sql.match_indices("@a").map(|x| x.0).filter(|i| !sql[..*i].ends_with("nadb ")).collect();
        let titles = crate::parser::titles(sql, &at);
        assert_eq!(titles.iter().map(|t| (&sql[..t.0], &*t.1)).collect::<Vec<_>>(), [
            ("SELECT UPPER(@a)", "UPPER(@a)"),
            ("SELECT UPPER(@a), @a", "@a"),
            ("SELECT UPPER(@a), @a, /*nadb @a*/ @a = 1 x, @b FROM (SELECT @a", "@a"),
        ]);
    }

    #[test]
    fn a_time_is_read_from_what_is_no_date() {
        for (v, want) in [("10:20:30.5", "10:20:30.5"), ("12:05:00", "0"), ("08:00:00", "0"), ("100:00:00", "0"), ("2026-00-00 05:06:07", "05:06:07"), ("1 10:00:00", "1 10:00:00"), ("-01:00:00", "-01:00:00"), ("10:20", "10:20"), ("", ""), ("é:0:0", "é:0:0")] {
            assert_eq!(clock(v), want, "{}", v);
        }
    }

    #[test]
    fn a_view_has_the_types_its_tables_have_now() {
        let db = db();
        for sql in ["CREATE TABLE nb (id INT PRIMARY KEY, v INT)", "CREATE VIEW n1 AS SELECT id, v, v + 1 w FROM nb", "CREATE VIEW n2 AS SELECT * FROM n1", "CREATE VIEW n3 AS SELECT id, v FROM nb UNION SELECT id, v FROM n2"] {
            db.ok(sql);
        }
        let ty = |sql: &str| {
            let at = sql.find('?').unwrap();
            let (p, _) = crate::parser::parse_marked(&sql.replace('?', MARK), &db.s.database, &[at]).unwrap();
            infer(&p[0].stmt, 1, &Catalog::load(&db).unwrap(), &db.s, &Temps::new()).map(|p| p.0[0].ty)
        };
        let all = ["SELECT 1 FROM nb WHERE v = ?", "SELECT 1 FROM n1 WHERE v = ?", "SELECT 1 FROM n2 WHERE v = ?", "SELECT 1 FROM n3 WHERE v = ?", "UPDATE n1 SET v = ?", "DELETE FROM n1 WHERE v = ?", "INSERT INTO n1 (v) VALUES (?)",
            "SELECT (SELECT 1 FROM n2 WHERE v = ?)", "SELECT 1 FROM (SELECT v FROM n2) q WHERE v = ?"];
        for sql in all {
            assert_eq!(ty(sql), Some(Ty::Int), "{}", sql);
        }
        db.ok("ALTER TABLE nb MODIFY v VARCHAR(9)");
        for sql in all {
            assert_eq!(ty(sql), Some(Ty::Text), "{}", sql);
        }
        // What cannot be told is not guessed.
        db.ok("DROP TABLE nb");
        assert_eq!(ty("SELECT 1 FROM n2 WHERE v = ?"), None);
    }

    #[test]
    fn what_a_kept_type_becomes_when_its_table_changed() {
        let p = |ty| Param { ty, at: At::Compare, unsigned: false, year: false, asked: Asked::Number, beside: false, dated: None, stored: false, column: None, reads: false };
        // (Prepared beside an INT; the column is a VARCHAR now.)
        let after = |vals: &[(Sent, &str)]| {
            let mut held = Some(vec![Ty::Int]);
            vals.iter().enumerate().map(|(i, (sent, lit))| write(&[p(Ty::Text)], &mut held, &[*sent], &[lit.to_string()], i == 0).remove(0)).collect::<Vec<_>>()
        };
        let (seven, a) = ((Sent::Text, "'007'"), (Sent::Text, "'a'"));
        assert_eq!(after(&[seven, seven]), ["007", "007"]);
        // A text that is no number, or a NULL, right after the change: a text again.
        assert_eq!(after(&[a, seven]), ["'a'", "'007'"]);
        assert_eq!(after(&[(Sent::Null, "NULL"), seven]), ["NULL", "'007'"]);
        // ... but not later.
        assert_eq!(after(&[seven, a, seven])[2], after(&[seven])[0]);
        assert_ne!(after(&[seven])[0], "'007'");
        // Where the column is a number still, it is read as one: `? BETWEEN y AND d`
        // given 'x' after the table was made again found nothing. But a text it
        // stays, for a column that is a text later.
        for ty in [Ty::Int, Ty::Dec, Ty::Double] {
            let (x, mut held) = ([(Sent::Text, "'x'")], Some(vec![ty]));
            let once = |p: Param, held: &mut Option<Vec<Ty>>, v: (Sent, &str), again| write(&[p], held, &[v.0], &[v.1.to_string()], again).remove(0);
            assert_eq!(once(p(ty), &mut held, x[0], true), once(p(ty), &mut Some(vec![ty]), x[0], false));
            assert_eq!(once(p(ty), &mut held, x[0], false), once(p(ty), &mut Some(vec![ty]), x[0], false));
            // So are bytes, as a driver sends a Buffer.
            for v in ["X'78'", "X'31'"] {
                assert_eq!(once(p(ty), &mut held, (Sent::Bytes, v), false), once(p(ty), &mut Some(vec![ty]), (Sent::Bytes, v), false), "{v}");
            }
            assert_eq!(once(p(Ty::Text), &mut held, seven, true), "'007'");
        }
    }

    #[test]
    fn a_kept_date_beside_a_column_of_another_type() {
        // (Prepared beside a date or a time; the column is a `now`.)
        let after = |was: Ty, now: Ty, v: &str| {
            let p = Param { ty: now, at: At::Compare, unsigned: false, year: false, asked: Asked::Number, beside: false, dated: Some(was), stored: false, column: None, reads: false };
            write(&[p], &mut Some(vec![was]), &[if v.starts_with('\'') { Sent::Text } else { Sent::Int }], &[v.to_string()], true).remove(0)
        };
        for v in ["'2024-5-6'", "'20240506'", "20240506"] {
            assert!(["DATE'2024-05-06'", "TIMESTAMP'2024-05-06 00:00:00.000000'"].contains(&&*after(Ty::Date, Ty::Text, v)), "{}", v);
            assert_eq!(after(Ty::DateTime, Ty::Int, v), "20240506", "{}", v);
        }
        // A time that was given counts in the number; beside a text a TIME is a text.
        assert_eq!(after(Ty::Date, Ty::Int, "'2024-5-6 0:00'"), "20240506000000");
        assert_eq!(after(Ty::Time, Ty::Text, "'1:2:3'"), "'01:02:03.000000'");
        // What is none goes in as it is sent.
        for was in [Ty::Date, Ty::DateTime, Ty::Time] {
            assert_eq!(after(was, Ty::Text, "'abc'"), "'abc'");
        }
    }

    #[test]
    fn numbers_without_an_exponent() {
        for (n, want) in [("1e3", "1000"), ("1.25e1", "12.5"), ("-5e-3", "(-0.005)"), ("+7", "7"), ("0e99", "0")] {
            assert_eq!(plain_decimal(n), want);
        }
    }
}
