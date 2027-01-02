//! Queries: SELECT, UPDATE, DELETE and SHOW over the catalog and a Reader
//! (doc 08 §9).
//!
//! How a table is read: the WHERE (and a join's ON) is split into ANDed
//! conditions; a condition `col <op> value` whose value does not depend on
//! the table being read can narrow the read to a range of the primary key or
//! of an index (equalities on a leading run of key columns, then at most one
//! range). Every candidate row is still checked against the whole condition,
//! so a narrowing that is too wide is only slower, never wrong. A narrowing
//! is used only when the value converts to the column's type without loss.
//!
//! Joins are nested loops; each inner table is read with the outer rows'
//! values bound, so `ON b.a_id = a.id` uses b's index. Other orders, tables
//! held in memory and several threads: join.rs.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use crate::jsonfn;
use crate::ast::*;
use crate::commontype::{as_conditions, as_numbers, as_united, shown_digits, unite, Sort};
use crate::catalog::*;
use crate::adjust::At;
use crate::recast::{Origin, Way};
use crate::eval::{arith, compare, eval, lit_value, Ctx};
use crate::fullname::{called, shown};
use crate::fire::Rows;
use crate::parser::trigger::Event;
use crate::exec::{default_value, index_entry, pk_bytes, remove_row, row_key, Batch, Layered, Outcome, Session};
use crate::value::*;

#[path = "window.rs"]
pub(crate) mod window;
#[path = "explain.rs"]
pub mod explain;
mod arms;
mod order;
mod search;
mod cover;
#[cfg(test)]
mod cover_tests;
pub mod light;
pub mod stream;
pub mod console;
#[path = "join.rs"]
mod join;
#[path = "lateral.rs"]
mod lateral;
#[path = "moments.rs"]
mod moments;
#[path = "strict.rs"]
mod strict;
#[path = "valid.rs"]
mod valid;
#[path = "subkinds.rs"]
mod subkinds;
#[path = "params.rs"]
pub mod params;
#[path = "bound.rs"]
pub mod bound;
#[path = "whole.rs"]
pub(crate) mod whole;
#[path = "years.rs"]
mod years;
#[path = "behind.rs"]
mod behind;
#[path = "settled.rs"]
mod settled;
#[path = "plain.rs"]
mod plain;
#[path = "about.rs"]
pub(crate) mod about;
pub use about::{named, VARIABLE};
#[path = "upsert.rs"]
pub(crate) mod upsert;
#[path = "members.rs"]
pub(crate) mod members;
use members::Answer;
pub(crate) use join::may_fail;
pub(crate) use lateral::{Values as LateralValues, VALUE as LATERAL_VALUE};
#[path = "policy.rs"]
pub mod policy;
#[path = "anyof.rs"]
mod anyof;
#[path = "nullor.rs"]
mod nullor;
use join::{cell, cell_of, join_rows, value_at, Cells};

/// One column of a result.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    /// Table alias (or name) it came from; empty for computed values.
    pub table: String,
    pub org_table: String,
    pub db: String,
    pub org_name: String,
    /// Its type when it is a table column.
    pub kind: Option<Kind>,
    pub nullable: bool,
    /// The collation of a computed text.
    pub mode: Option<TextMode>,
    /// A computed integer (which has no `kind`): is it unsigned?
    pub whole: Option<bool>,
    /// A computed one: is it known to be a text, or NULL?
    pub sort: Sort,
}

impl Column {
    /// Its type as a view's column.
    pub(crate) fn shown_kind(&self) -> Kind {
        self.kind.clone().unwrap_or_else(|| match self.whole {
            Some(unsigned) => Kind::Int { bits: 64, unsigned },
            None => Kind::Text { max_chars: None, max_bytes: Some(65_535), mode: self.mode.unwrap_or(TextMode::default()), members: None, cs: crate::value::Charset::Full, fixed: false },
        })
    }

    pub fn computed(name: String) -> Column {
        Column { name, table: String::new(), org_table: String::new(), db: String::new(), org_name: String::new(), kind: None, nullable: true, mode: None, whole: None, sort: Sort::Unknown }
    }
}
impl Column {
    /// The collation of its texts, if they are a table's or are known to have
    /// one that is not the connection's.
    pub fn collation(&self) -> Option<String> {
        match (&self.kind, self.mode) {
            (Some(Kind::Text { mode, cs, .. }), _) => named(*mode, *cs),
            (None, Some(mode)) => Some(mode.collation().into()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResultSet {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    /// The bytes this result holds against the node's result pool,
    /// released when the last copy is dropped.
    pub charge: Option<std::sync::Arc<Charge>>,
    /// SQL_CALC_FOUND_ROWS: the rows there are without LIMIT.
    pub found: Option<u64>,
    /// MySQL's flags of each column (field_flags); empty: not worked out.
    pub flags: Vec<u16>,
}

/// Bytes of results being built or held, all queries of this node
/// together (review of c6b2afb: one JOIN over 8 MiB values built ~128 MiB
/// of rows before any answer budget was consulted, and OOM-killed a 768 MiB
/// node). A statement whose rows would go over the limit is refused.
static RESULT_LIVE: AtomicUsize = AtomicUsize::new(0);
static RESULT_LIMIT: AtomicUsize = AtomicUsize::new(256 << 20);

/// Bytes currently charged to the node-wide result pool.
pub fn result_bytes() -> usize {
    RESULT_LIVE.load(Ordering::Acquire)
}

/// Set the node-wide result pool (the server sizes it to its memory).
pub fn set_result_limit(bytes: usize) {
    RESULT_LIMIT.store(bytes, Ordering::Release);
}

/// Bytes charged to the result pool; given back on drop.
#[derive(Debug)]
pub struct Charge(AtomicUsize, usize);

impl std::default::Default for Charge {
    fn default() -> Self {
        // The same cap follows this buffer onto parallel join threads.
        Charge(AtomicUsize::new(0), console::BUFFER_LIMIT.get())
    }
}

impl PartialEq for Charge {
    fn eq(&self, _: &Charge) -> bool {
        true
    }
}

impl Charge {
    /// Keep up to 4 MiB inside the pool for short results. Test the
    /// accumulated size, not the size of the next row. A two MiB result
    /// made of small rows must respect the same ceiling as one large row.
    pub fn add(&self, n: usize) -> Result<(), String> {
        let limit = RESULT_LIMIT.load(Ordering::Acquire);
        let reserve = (limit / 32).min(4 << 20);
        // Waiting while holding a partial result can block every
        // worker. Refuse before returning any buffered rows.
        let refused = || format!("the result is too large for this node's available memory ({} MiB shared pool, {} KiB reserved for short results, waited 0 ms). Select fewer or smaller columns, or add a LIMIT", limit >> 20, reserve >> 10);
        if n > limit { return Err(refused()); }
        // Parallel join workers can charge the same result. Claim our
        // place in it first, but never publish refused bytes to other
        // queries, even while the failed statement is unwinding.
        let held = self.0.fetch_add(n, Ordering::AcqRel);
        if held.saturating_add(n) > self.1 {
            self.0.fetch_sub(n, Ordering::AcqRel);
            return Err("Too much data to hold for the console. Select fewer rows or smaller columns.".into());
        }
        let cap = if held.saturating_add(n) <= 16 << 10 { limit } else { limit - reserve };
        if RESULT_LIVE.try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            used.checked_add(n).filter(|&next| next <= cap)
        }).is_err() {
            self.0.fetch_sub(n, Ordering::AcqRel);
            return Err(refused());
        }
        Ok(())
    }

    /// A top-k sort may have kept the new row in place of larger ones.
    /// If the first charge failed, only the old rows were ever counted.
    fn after_cut(&self, uncharged: usize, dropped: usize) -> Result<(), String> {
        if uncharged > dropped {
            self.add(uncharged - dropped)
        } else {
            self.sub(dropped - uncharged);
            Ok(())
        }
    }

    /// Take over what another holds.
    fn take(&self, other: Charge) {
        self.0.fetch_add(other.0.swap(0, Ordering::AcqRel), Ordering::AcqRel);
    }

    /// The same for who stands outside the queries (jsontable.rs).
    pub(crate) fn give_back(&self, n: usize) {
        self.sub(n)
    }

    /// Give `n` bytes back: rows that were dropped again.
    fn sub(&self, n: usize) {
        self.0.fetch_sub(n, Ordering::AcqRel);
        RESULT_LIVE.fetch_sub(n, Ordering::AcqRel);
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        RESULT_LIVE.fetch_sub(*self.0.get_mut(), Ordering::AcqRel);
    }
}

thread_local! {
    static CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PASSING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Around one function call and its arguments. Large values on the way
/// through nested calls count against the result pool until the outermost
/// call is done (P229: eight LENGTH(UNCOMPRESS(?)) of 64 KiB held 64 MiB
/// each, in no budget, and a 768 MiB node was killed).
pub struct Passing(());

impl Passing {
    /// Values from here on are counted.
    const LARGE: usize = 1 << 20;

    pub fn new() -> Passing {
        CALLS.set(CALLS.get() + 1);
        Passing(())
    }

    pub fn keep(&self, v: &Value) -> Result<(), String> {
        let n = match v {
            Value::Text(t) | Value::Json(t) => t.len(),
            Value::Bytes(b) => b.len(),
            _ => 0,
        };
        if n < Passing::LARGE {
            return Ok(());
        }
        let c = Charge::default();
        c.add(n)?;
        // (Given back in drop.)
        PASSING.set(PASSING.get() + n);
        std::mem::forget(c);
        Ok(())
    }
}

impl std::default::Default for Passing {
    fn default() -> Passing {
        Passing::new()
    }
}

impl Drop for Passing {
    fn drop(&mut self) {
        CALLS.set(CALLS.get() - 1);
        if CALLS.get() == 0 && PASSING.get() > 0 {
            RESULT_LIVE.fetch_sub(PASSING.take(), Ordering::AcqRel);
        }
    }
}

/// Memory one value holds, roughly.
pub fn value_bytes(v: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match v {
            Value::Text(t) | Value::Json(t) => t.len(),
            Value::Bytes(b) => b.len(),
            Value::Big(_) => std::mem::size_of::<crate::big::Num>(),
            _ => 0,
        }
}

fn row_bytes(vals: &[Value]) -> usize {
    vals.iter().map(value_bytes).sum::<usize>() + 24
}

/// Rows a single SELECT may return before it is refused (a guard against
/// building an unbounded result in memory).
pub const MAX_RESULT_ROWS: usize = 5_000_000;

#[derive(Clone)]
pub(crate) struct Source {
    def: Arc<TableDef>,
    hints: [HintRule; 3],
    /// Alias or table name, lower case.
    binding: String,
    db: String,
    short: String,
    left: bool,
    on: Option<Expr>,
    /// Joins in brackets that start here, outermost first.
    groups: Vec<JoinGroup>,
    /// It may come back as NULLs: LEFT JOINed, itself or in a group.
    outer: bool,
    /// The ON conditions of the groups it is in that all its rows must meet:
    /// they narrow the read (and are checked when the group is complete).
    narrow: Vec<Expr>,
    /// Columns it was joined on by USING: named without a table, one of the
    /// joined tables answers for all.
    using: Vec<String>,
    /// The columns the statement reads, when known: the rest of a row is
    /// not decoded (and reads as NULL).
    need: Option<Vec<bool>>,
    /// A single, non-locking SELECT with all required columns known.
    cover: Option<cover::Order>,
    /// It is under row policies: what they ask of its columns.
    policy: Option<Vec<Expr>>,
}

#[derive(Clone)]
struct HintRule {
    /// None means all keys, without allocating a set for an unhinted table.
    allowed: Option<HashSet<Option<usize>>>,
    force: bool,
    hinted: bool,
}

impl HintRule {
    fn allows(&self, index: Option<usize>) -> bool {
        self.allowed.as_ref().is_none_or(|allowed| allowed.contains(&index))
    }
}

fn scope_slot(scope: IndexHintScope) -> usize {
    match scope {
        IndexHintScope::Join => 0,
        IndexHintScope::Order => 1,
        IndexHintScope::Group => 2,
    }
}

fn all_indexes(def: &TableDef) -> HashSet<Option<usize>> {
    std::iter::once(None).chain(def.indexes.iter().enumerate().filter(|(_, ix)| !ix.invisible).map(|(i, _)| Some(i))).collect()
}

fn unrestricted(_def: &TableDef) -> [HintRule; 3] {
    std::array::from_fn(|_| HintRule { allowed: None, force: false, hinted: false })
}

/// The tables of a FROM, remembering where each name was found: a scan asks
/// for the same few names on every row, a table may have 40 columns.
#[derive(Default)]
pub(crate) struct Sources {
    list: Vec<Source>,
    found: std::cell::RefCell<Vec<(Option<String>, String, (usize, usize))>>,
    /// No row can make a condition of the statement an error (`nullor::heed`).
    /// Until that is known, a strict write reads all that it did without ORs.
    calm: std::cell::Cell<bool>,
}

impl std::ops::Deref for Sources {
    type Target = Vec<Source>;
    fn deref(&self) -> &Vec<Source> {
        &self.list
    }
}

type Row<'b> = Vec<Option<Cells<'b>>>;

/// The name a table goes by in its statement.
fn binding(t: &TableRef) -> &str {
    t.alias.as_deref().unwrap_or(&t.name)
}

/// Every column an expression names exists, in one table only (`clause`:
/// how MySQL calls the place).
fn check_names(e: &Expr, sources: &Sources, clause: &str) -> Result<(), String> {
    let mut err = None;
    walk(e, &mut |x| if let Expr::Col(q, n) = x {
        if err.is_none() && !n.starts_with('@') {
            if ambiguous(sources, q.as_deref(), n) {
                err = Some(format!("Column '{}' in {} is ambiguous", told(q.as_deref(), n), clause));
            } else if locate(sources, q.as_deref(), n).is_none() {
                err = Some(unknown_column(q.as_deref(), n, clause));
            }
        }
    });
    err.map_or(Ok(()), Err)
}

/// (`q` as fullname.rs may have made it.)
fn told(q: Option<&str>, n: &str) -> String {
    upsert::told(q.map(shown), n)
}

/// Are two items of a SELECT the same, or the same column?
fn same_item(sources: &Sources, a: &Expr, b: &Expr) -> bool {
    let at = |e: &Expr| if let Expr::Col(q, n) = e { locate(sources, q.as_deref(), n) } else { None };
    a == b || at(a).is_some_and(|x| at(b) == Some(x))
}

/// The item with the title `n` (with a table before it: that column), as
/// MySQL looks for it: the first of several that are one column, or the
/// first that is no column at all. Some(None): two columns that differ
/// (ORDER BY n is refused then).
fn titled(sources: &Sources, cols: &[Column], exprs: &[Expr], q: Option<&str>, n: &str) -> Option<Option<usize>> {
    let mut found = None;
    for (i, (c, e)) in cols.iter().zip(exprs).enumerate() {
        let column = !c.org_name.is_empty();
        match q {
            Some(q) if !(column && c.org_name.eq_ignore_ascii_case(n) && called(&c.table, q)) => continue,
            None if !c.name.eq_ignore_ascii_case(n) => continue,
            None if !column => return Some(Some(i)),
            _ => {}
        }
        match found {
            Some(f) if !same_item(sources, &exprs[f], e) => return Some(None),
            _ => found = found.or(Some(i)),
        }
    }
    found.map(Some)
}

pub(crate) const OUTER_AGGREGATE: &str = "an aggregate in a subquery over columns of the query around it is not supported yet";

/// An aggregate in a subquery's own list, HAVING or ORDER BY over columns of
/// the query around it only: MySQL makes it an aggregate of that query.
/// (`outer_aggs` marked those that are read so.)
fn outer_aggregate(e: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> bool {
    let mut subs = Vec::new();
    walk(e, &mut |x| if let Expr::Subquery(q) | Expr::Exists(q) = x {
        subs.push(q);
    });
    subs.iter().flat_map(|q| std::iter::once(&***q).chain(q.union.iter().map(|m| &m.1))).any(|q| {
        let tables: Vec<TableRef> = q.from.iter().chain(q.joins.iter().map(|j| &j.table)).cloned().collect();
        let items = q.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
        let (mut found, mut over) = (false, Vec::new());
        items.chain(&q.having).chain(q.order_by.iter().map(|(e, _)| e)).for_each(|e| walk(e, &mut |x| match x {
            Expr::Func(n, a) if n == window::OVER || n == OUTER_AGG => over.extend(a.first().map(std::ptr::from_ref)),
            x if is_agg(x) && !over.contains(&std::ptr::from_ref(x)) => {
                let (mut out, mut own) = (false, false);
                walk(x, &mut |c| if let Expr::Col(q, n) = c {
                    let q = q.as_deref();
                    let inside = lateral::sibling(&tables, q, n, cat, s);
                    own |= inside;
                    out |= !inside && locate(sources, q, n).is_some();
                });
                found |= out && !own;
            }
            _ => {}
        }));
        found
    })
}

pub(crate) fn unknown_column(q: Option<&str>, n: &str, clause: &str) -> String {
    format!("Unknown column '{}' in '{}'", told(q, n), clause)
}

/// Do several tables have this column (other than by USING it)? With a
/// table before it: two of that name, in two databases.
fn ambiguous(sources: &Sources, q: Option<&str>, n: &str) -> bool {
    if let Some(q) = q {
        return sources.len() > 1 && locate(sources, Some(q), n).is_none() && sources.iter().filter(|x| called(&x.binding, q) && x.def.column(n).is_some()).count() > 1;
    }
    sources.len() > 1 && sources.iter().filter(|x| x.def.column(n).is_some() && !x.using.iter().any(|u| u.eq_ignore_ascii_case(n))).count() > 1
}

fn resolve_sources(sel_from: &TableRef, joins: &[Join], cat: &Catalog, s: &Session) -> Result<Sources, String> {
    let mut out: Vec<Source> = Vec::new();
    let mut add = |t: &TableRef, left: bool, on: Option<Expr>| -> Result<(), String> {
        let db = t.db.clone().unwrap_or_else(|| s.database.clone());
        let (db, full) = if crate::infoschema::is_info_schema(&db) {
            ("information_schema".to_string(), crate::infoschema::table_name(&t.name))
        } else {
            let full = format!("{}.{}", db, t.name);
            (db, full)
        };
        let def = cat.get(&full).cloned().ok_or_else(|| cat.missing(&full))?;
        let binding = binding(t).to_ascii_lowercase();
        if out.iter().any(|x| x.binding == binding && x.db.eq_ignore_ascii_case(&db)) {
            return Err(format!("Not unique table/alias: '{}'", shown(self::binding(t))));
        }
        let hints = hinted(t, &def)?;
        let real = def.clone();
        out.push(Source { def, hints, binding, using: Vec::new(), db, short: t.name.clone(), left, on, groups: Vec::new(), outer: left, narrow: Vec::new(), need: None, cover: None, policy: None });
        let src = out.last_mut().unwrap();
        policy::narrow(src, policy::Use::Read, cat, s)?;
        // (One under policies has them from `narrow`.)
        if Arc::ptr_eq(&src.def, &real) {
            src.def = crate::zone::with_seconds(real);
        }
        Ok(())
    };
    add(sel_from, false, None)?;
    for j in joins {
        add(&j.table, j.kind == JoinKind::Left, j.on.clone())?;
    }
    for (at, g) in joins.iter().enumerate().flat_map(|(i, j)| j.groups.iter().map(move |g| (i + 1, g))) {
        out[at].groups.push(g.clone());
    }
    shared_columns(&mut out)?;
    in_brackets(&mut out);
    Ok(Sources { list: out, found: Vec::new().into(), calm: false.into() })
}

/// The tables of a SELECT. (Rows it locks are those it could UPDATE.)
fn sources_of(sel: &Select, cat: &Catalog, s: &Session) -> Result<Sources, String> {
    let Some(f) = &sel.from else { return Ok(Sources::default()) };
    let mut out = resolve_sources(f, &sel.joins, cat, s)?;
    if sel.lock.is_some() {
        out.list.iter_mut().try_for_each(|x| policy::narrow(x, policy::Use::Update, cat, s))?;
    }
    Ok(out)
}

/// What the joins in brackets, and LEFT JOINs, say of each table.
fn in_brackets(list: &mut [Source]) {
    for x in list.iter_mut() {
        x.outer = x.left;
        x.narrow.clear();
    }
    for at in 0..list.len() {
        for g in list[at].groups.clone() {
            let mut on = Vec::new();
            g.on.iter().for_each(|e| conjuncts(e, &mut on));
            for x in &mut list[at..at + g.len] {
                if g.left {
                    // (Outer groups come first: what they asked of this table
                    // no longer holds for all its rows.)
                    x.outer = true;
                    x.narrow.clear();
                }
                if !x.left {
                    x.narrow.extend(on.iter().cloned());
                }
            }
        }
    }
}

/// USING and NATURAL, now that the tables are known: each column they share
/// is given to the table on either side that has it.
fn shared_columns(list: &mut [Source]) -> Result<(), String> {
    use crate::parser::{NATURAL, USING_LEFT};
    // In the order the joins are made: the one that ends first, and of
    // those that end at one table the smallest.
    let mut joins: Vec<(usize, usize, usize, Option<usize>)> = Vec::new();
    for (at, x) in list.iter().enumerate() {
        joins.push((at + 1, 1, at, None));
        joins.extend(x.groups.iter().enumerate().map(|(i, g)| (at + g.len, g.len, at, Some(i))));
    }
    joins.sort_by_key(|j| (j.0, j.1));
    for (_, _, at, g) in joins {
        let on = match g {
            None => list[at].on.clone(),
            Some(g) => list[at].groups[g].on.clone(),
        };
        let Some(on) = on else { continue };
        // (LATERAL's own condition may stand beside.)
        let (mut before, mut here, mut names, mut parts, mut all) = (0, 0, Vec::new(), Vec::new(), Vec::new());
        conjuncts(&on, &mut all);
        for on in all {
            match &on {
                Expr::Func(n, a) if n == NATURAL => {
                    let [Expr::Lit(Lit::Num(b)), Expr::Lit(Lit::Num(h))] = a.as_slice() else { continue };
                    (before, here) = (b.parse().unwrap_or(0), h.parse().unwrap_or(0));
                    let has = |l: &[Source], n: &str| l.iter().any(|s| s.def.column(n).is_some());
                    for c in list[at..at + here].iter().flat_map(|s| &s.def.columns) {
                        if !hidden(&c.name) && has(&list[at - before..at], &c.name) && !names.iter().any(|n: &String| n.eq_ignore_ascii_case(&c.name)) {
                            names.push(c.name.clone());
                        }
                    }
                }
                Expr::Binary(_, l, r) => match (&**l, &**r) {
                    (Expr::Col(Some(l), n), Expr::Col(Some(r), _)) if l.starts_with(USING_LEFT) => {
                        before = l[USING_LEFT.len()..].parse().unwrap_or(0);
                        here = r[USING_LEFT.len() + 1..].parse().unwrap_or(0);
                        names.push(n.clone());
                    }
                    _ => parts.push(on),
                },
                _ => parts.push(on),
            }
        }
        if here == 0 {
            continue;
        }
        for n in &names {
            let side = |from: usize, to: usize| -> Result<usize, String> {
                // (One joined USING this column already equals an earlier one.)
                let mut has = (from..to).filter(|&i| list[i].def.column(n).is_some() && !list[i].using.iter().any(|u| u.eq_ignore_ascii_case(n)));
                match (has.next(), has.next()) {
                    (Some(i), None) => Ok(i),
                    (None, _) => Err(format!("Unknown column '{}' in 'from clause'", n)),
                    _ => Err(format!("Column '{}' in from clause is ambiguous", n)),
                }
            };
            let (l, r) = (side(at - before, at)?, side(at, at + here)?);
            let col = |i: usize| Box::new(Expr::Col(Some(list[i].binding.clone()), n.clone()));
            parts.push(Expr::Binary("=".into(), col(l), col(r)));
            list[r].using.push(n.to_ascii_lowercase());
        }
        let on = parts.into_iter().reduce(|a, b| Expr::Binary("and".into(), Box::new(a), Box::new(b)));
        match g {
            None => list[at].on = on,
            Some(g) => list[at].groups[g].on = on,
        }
    }
    Ok(())
}

/// Does an index of the table go by this name, or by one that begins so?
fn hinted(t: &TableRef, def: &TableDef) -> Result<[HintRule; 3], String> {
    if t.hints.is_empty() { return Ok(unrestricted(def)); }
    let names: Vec<(Option<usize>, &str)> = def.indexes.iter().enumerate().filter(|(_, ix)| !ix.invisible).map(|(i, ix)| (Some(i), ix.name.as_str()))
        .chain((!def.pk.is_empty() && !def.hidden_key()).then_some((None, "PRIMARY"))).collect();
    let resolved: Vec<Vec<Option<usize>>> = t.hints.iter().map(|hint| hint.names.iter().map(|h| {
        let found = names.iter().find(|(_, n)| n.eq_ignore_ascii_case(h)).copied().or_else(|| {
            let mut matches = names.iter().filter(|(_, n)| n.get(..h.len()).is_some_and(|b| b.eq_ignore_ascii_case(h)));
            let first = matches.next().copied();
            first.filter(|_| matches.next().is_none())
        });
        found.map(|(i, _)| i).ok_or_else(|| format!("Key '{}' doesn't exist in table '{}'", h, shown(binding(t))))
    }).collect::<Result<_, _>>()).collect::<Result<_, _>>()?;
    let mut rules = unrestricted(def);
    for scope in [IndexHintScope::Join, IndexHintScope::Order, IndexHintScope::Group] {
        let rule = &mut rules[scope_slot(scope)];
        let applies = |h: &IndexHint| h.scope.is_none() || h.scope == Some(scope);
        rule.hinted = t.hints.iter().any(applies);
        if t.hints.iter().any(|h| applies(h) && h.kind != IndexHintKind::Ignore) {
            rule.allowed = Some(HashSet::new());
            for (hint, names) in t.hints.iter().zip(&resolved) {
                if applies(hint) && hint.kind != IndexHintKind::Ignore {
                    rule.allowed.as_mut().expect("set for USE or FORCE").extend(names);
                    rule.force |= hint.kind == IndexHintKind::Force;
                }
            }
        }
        for (hint, names) in t.hints.iter().zip(&resolved) {
            if applies(hint) && hint.kind == IndexHintKind::Ignore {
                let allowed = rule.allowed.get_or_insert_with(|| all_indexes(def));
                for name in names { allowed.remove(name); }
            }
        }
    }
    Ok(rules)
}

/// A column no query names: a hidden row id, the key of a held LATERAL.
fn hidden(name: &str) -> bool {
    name.starts_with('\0')
}

/// `*` over USING and NATURAL, as the columns it stands for.
fn unjoined(items: &[SelItem], sources: &[Source]) -> Vec<SelItem> {
    let of = |t: &str| sources.iter().find(|s| s.binding.eq_ignore_ascii_case(t)).map(|s| s.def.columns.iter().filter(|c| !hidden(&c.name)).map(|c| c.name.clone()).collect()).unwrap_or_default();
    items
        .iter()
        .flat_map(|i| match i {
            SelItem::Joined(j) => j.columns(&of).into_iter().map(|(t, c)| SelItem::Expr(Expr::Col(Some(t), c), None)).collect(),
            i => vec![i.clone()],
        })
        .collect()
}

/// Which source and column a reference names.
fn locate(sources: &Sources, q: Option<&str>, n: &str) -> Option<(usize, usize)> {
    if let Some(hit) = sources.found.borrow().iter().find(|(fq, f, _)| f == n && fq.as_deref() == q) {
        return Some(hit.2);
    }
    let at = locate_in(sources, q, n)?;
    let mut found = sources.found.borrow_mut();
    if found.len() < 64 {
        found.push((q.map(str::to_string), n.to_string(), at));
    }
    Some(at)
}

/// The type of a column.
pub(crate) fn kind_of<'a>(sources: &'a Sources, q: Option<&str>, n: &str) -> Option<&'a Kind> {
    locate(sources, q, n).map(|(s, c)| &sources[s].def.columns[c].kind)
}

fn locate_in(sources: &[Source], q: Option<&str>, n: &str) -> Option<(usize, usize)> {
    match q {
        Some(q) => {
            let q = q.to_ascii_lowercase();
            if let Some(si) = sources.iter().position(|s| s.binding == q) {
                return sources[si].def.column(n).map(|c| (si, c));
            }
            // (One of two of that name: the one that has the column. If both
            // have it the last one, joined with USING, else none: as MySQL.)
            let of: Vec<_> = sources.iter().enumerate().filter(|(_, s)| called(&s.binding, &q)).filter_map(|(si, s)| s.def.column(n).map(|c| (si, c))).collect();
            of.last().copied().filter(|x| of.len() == 1 || !sources[x.0].using.is_empty())
        }
        None => sources.iter().enumerate().find_map(|(si, s)| s.def.column(n).map(|c| (si, c))),
    }
}

/// Each column's collation, for comparisons (eval::Ctx::modes), resolved
/// as `locate` resolves names.
fn modes_for(sources: &[Source]) -> crate::eval::Modes {
    let t: Arc<[(String, Arc<TableDef>)]> = sources.iter().map(|s| (s.binding.clone(), s.def.clone())).collect();
    let mode = |d: &TableDef, n: &str| d.column(n).and_then(|c| match &d.columns[c].kind {
        Kind::Text { mode, .. } => Some(*mode),
        // (JSON's text is exact.)
        Kind::Json => Some(TextMode::Exact { pad: false }),
        // BINARY and VARBINARY compare their bytes (leader, after d9a81b0:
        // vb = 'a' matched 'A' at every level).
        Kind::Bytes { .. } => Some(TextMode::Exact { pad: false }),
        _ => None,
    });
    let t2 = t.clone();
    let find = move |t: &[(String, Arc<TableDef>)], q: Option<&str>, n: &str| -> Option<Arc<TableDef>> {
        match q {
            Some(q) => {
                let q = q.to_ascii_lowercase();
                let of = t.iter().find(|(b, _)| *b == q).or_else(|| t.iter().rev().find(|(b, d)| called(b, &q) && d.column(n).is_some()));
                of.map(|(_, d)| d.clone())
            }
            None => t.iter().find(|(_, d)| d.column(n).is_some()).map(|(_, d)| d.clone()),
        }
    };
    let t3 = t2.clone();
    let any_explicit = t2.iter().any(|(_, d)| explicit(d).is_some());
    crate::eval::Modes(
        Some(Arc::new(move |q: Option<&str>, n: &str| find(&t, q, n).and_then(|d| mode(&d, n)))),
        Some(Arc::new(move |q: Option<&str>, n: &str| find(&t2, q, n).and_then(|d| d.column(n).map(|c| d.columns[c].kind.clone())))),
        any_explicit.then(|| -> crate::eval::ExplicitFn {
            Arc::new(move |q: Option<&str>, n: &str| {
                find(&t3, q, n).is_some_and(|d| explicit(&d).is_some_and(|l| l.split(',').any(|x| x.eq_ignore_ascii_case(n))))
            })
        }),
    )
}

fn value_in(sources: &Sources, row: &Row, q: Option<&str>, n: &str) -> Option<Value> {
    let (si, c) = locate(sources, q, n)?;
    Some(cell(row, (si, c)).clone())
}

// ---------- expression helpers ----------

pub(crate) fn walk<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    f(e);
    match e {
        Expr::Unary(_, a) | Expr::Cast { e: a, .. } | Expr::Json { e: a, .. } => walk(a, f),
        Expr::Binary(_, a, b) => {
            walk(a, f);
            walk(b, f);
        }
        Expr::Func(_, args) => args.iter().for_each(|a| walk(a, f)),
        Expr::In { e, list, .. } => {
            walk(e, f);
            list.iter().for_each(|a| walk(a, f));
        }
        Expr::Between { e, lo, hi, .. } => {
            walk(e, f);
            walk(lo, f);
            walk(hi, f);
        }
        Expr::Like { e, pat, .. } => {
            walk(e, f);
            walk(pat, f);
        }
        Expr::Is { e, .. } => walk(e, f),
        Expr::Case { operand, arms, otherwise } => {
            if let Some(o) = operand {
                walk(o, f);
            }
            for (a, b) in arms {
                walk(a, f);
                walk(b, f);
            }
            if let Some(o) = otherwise {
                walk(o, f);
            }
        }
        Expr::Lit(_) | Expr::Col(..) | Expr::Keyword(..) | Expr::Star | Expr::Subquery(_) | Expr::Exists(_) => {}
    }
}

/// Source indexes an expression reads; None if it names something unknown
/// (then it is only checked at the end, where the error surfaces).
fn refs(e: &Expr, sources: &Sources) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    let mut ok = true;
    let mut sub = false;
    walk(e, &mut |x| {
        if matches!(x, Expr::Subquery(_) | Expr::Exists(_)) {
            sub = true;
        }
        if let Expr::Col(q, n) = x {
            if n.starts_with('@') {
                return;
            }
            match locate(sources, q.as_deref(), n) {
                Some((si, _)) => out.push(si),
                None => ok = false,
            }
        }
    });
    // A subquery may read any outer source (correlated): evaluated only
    // once every source is bound.
    if sub {
        out.extend(0..sources.len());
    }
    ok.then_some(out)
}

fn conjuncts(e: &Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::Binary(op, a, b) if op == "and" => {
            conjuncts(a, out);
            conjuncts(b, out);
        }
        other => out.push(other.clone()),
    }
}

const AGGS: &[&str] = &["count", "sum", "avg", "min", "max", "group_concat", "json_arrayagg", "json_objectagg", "bit_and", "bit_or", "bit_xor", "std", "stddev", "variance", "stddev_pop", "stddev_samp", "var_pop", "var_samp"];

pub(crate) fn is_agg(e: &Expr) -> bool {
    matches!(e, Expr::Func(n, _) if AGGS.contains(&n.as_str()))
}

pub(crate) fn has_agg(e: &Expr) -> bool {
    let mut found = false;
    walk(e, &mut |x| found |= is_agg(x));
    found
}

/// Replace aggregate calls by references to computed slots (also those of
/// this query in its subqueries, marked OUTER_AGG by outer_aggs).
fn lift_aggs(e: &Expr, aggs: &mut Vec<Expr>) -> Expr {
    window::replace(e, &mut |x| match x {
        _ if is_agg(x) => {
            aggs.push(x.clone());
            Some(Expr::Col(Some("\u{1}agg".into()), (aggs.len() - 1).to_string()))
        }
        Expr::Subquery(sub) if has_outer_agg(x) => Some(Expr::Subquery(Box::new(map_select(sub, &mut |e| {
            window::replace(e, &mut |y| match y {
                Expr::Func(f, a) if f == OUTER_AGG && a.len() == 1 => {
                    aggs.push(a[0].clone());
                    Some(Expr::Col(Some("\u{1}agg".into()), (aggs.len() - 1).to_string()))
                }
                _ => None,
            })
        })))),
        _ => None,
    })
}

/// ONLY_FULL_GROUP_BY (in the default sql_mode) and DISTINCT with ORDER BY,
/// checked as MySQL 8.0: in a query that groups, what the select list and
/// ORDER BY show must be grouped, aggregated, or fixed by the groups (a
/// column of GROUP BY, one WHERE sets to a constant or makes equal to
/// one, all columns of a table whose primary key, or unique key of NOT
/// NULL columns, is fixed; through a LEFT JOIN's ON only towards its inner
/// table): 1140 without GROUP BY, 1055 with it; HAVING names nothing else
/// (1054). A subquery's columns of this query count, but for an aggregate
/// of this query in it (outer_aggs). Where it cannot tell (window
/// functions, deeper subqueries) it lets the query run.
fn full_group_by(sel: &Select, cat: &Catalog, s: &Session) -> Result<(), String> {
    let Some(from) = &sel.from else { return Ok(()) };
    if s.modes & crate::session::LOOSE_GROUP_BY != 0 {
        return Ok(());
    }
    // Without DISTINCT or grouping there is nothing to check. A scalar
    // subquery can still introduce an aggregate of the outer query.
    let simple = |e: &Expr| !has_subquery(e) && !has_agg(e);
    if !sel.distinct && sel.group_by.is_empty()
        && sel.items.iter().all(|i| match i { SelItem::Expr(e, _) => simple(e), _ => true })
        && sel.having.iter().chain(sel.order_by.iter().map(|(e, _)| e)).all(simple)
    {
        return Ok(());
    }
    let Ok(sources) = resolve_sources(from, &sel.joins, cat, s) else { return Ok(()) };
    let marked = outer_aggs(sel, &sources, cat, s);
    let sel = marked.as_ref().unwrap_or(sel);
    let mut items: Vec<Expr> = Vec::new();
    let mut aliases: Vec<Option<String>> = Vec::new();
    for it in unjoined(&sel.items, &sources) {
        match it {
            SelItem::Expr(e, a) => {
                items.push(e);
                aliases.push(a);
            }
            SelItem::Wild(q) => {
                for src in sources.iter().filter(|x| q.as_ref().is_none_or(|q| x.binding.eq_ignore_ascii_case(q))) {
                    for c in src.def.columns.iter().filter(|c| !hidden(&c.name)) {
                        items.push(Expr::Col(Some(src.binding.clone()), c.name.clone()));
                        aliases.push(None);
                    }
                }
            }
            SelItem::Joined(_) => return Ok(()),
        }
    }
    // (What an item is titled: its alias, or its column.)
    let is_titled = |i: usize, n: &str| match (&aliases[i], &items[i]) {
        (Some(a), _) => a.eq_ignore_ascii_case(n),
        (None, Expr::Col(_, m)) => m.eq_ignore_ascii_case(n),
        _ => false,
    };
    let named = |e: &Expr| -> Option<String> {
        let Expr::Col(q, n) = e else { return None };
        let (si, ci) = locate(&sources, q.as_deref(), n)?;
        let src = &sources[si];
        let c = &src.def.columns[ci].name;
        Some(if src.db == DERIVED_DB { format!("{}.{}", src.binding, c) } else { format!("{}.{}.{}", src.db, src.binding, c) })
    };
    // An ORDER BY item that is a select item (by number, alias or as written).
    let of_select = |e: &Expr| -> bool {
        match e {
            Expr::Lit(Lit::Num(_)) => true,
            // (ORDER BY reads a select alias before a column: MySQL.)
            Expr::Col(None, n) if (0..items.len()).any(|i| is_titled(i, n)) => true,
            _ => items.contains(e),
        }
    };
    // DISTINCT: what ORDER BY names must be selected (3065). Without the mode
    // the first row of the doubles decides the order; in MySQL it depends on
    // the plan. (WordPress reads its terms so, and switches the mode off:
    // benchmark B, 31 December 2026.)
    if sel.distinct {
        let shown: Vec<(usize, usize)> = items.iter().filter_map(|e| if let Expr::Col(q, n) = e { locate(&sources, q.as_deref(), n) } else { None }).collect();
        for (k, (e, _)) in sel.order_by.iter().enumerate() {
            if of_select(e) || has_agg(e) {
                continue;
            }
            let mut bad = None;
            walk(e, &mut |x| {
                if let Expr::Col(q, n) = x {
                    if locate(&sources, q.as_deref(), n).is_some_and(|c| !shown.contains(&c)) {
                        bad = bad.take().or_else(|| named(x));
                    }
                }
            });
            if let Some(c) = bad {
                return Err(format!("Expression #{} of ORDER BY clause is not in SELECT list, references column '{}' which is not in SELECT list; this is incompatible with DISTINCT", k + 1, c));
            }
        }
    }
    // (COUNT(*) OVER () is a window, not an aggregate of the query.)
    let aggs = |e: &Expr| {
        let e = window::replace(e, &mut |x| matches!(x, Expr::Func(f, _) if f == window::OVER).then(|| Expr::Lit(Lit::Null)));
        has_agg(&e) || has_outer_agg(&e)
    };
    let aggregated = !sel.group_by.is_empty() || items.iter().any(aggs) || sel.having.iter().chain(sel.order_by.iter().map(|(e, _)| e)).any(aggs);
    if !aggregated {
        return Ok(());
    }
    // (A name GROUP BY does not know is its own error, first: 1054.)
    let mut unknown = false;
    for g in &sel.group_by {
        walk(g, &mut |x| {
            if let Expr::Col(q, n) = x {
                unknown |= !n.starts_with('@') && locate(&sources, q.as_deref(), n).is_none() && !(q.is_none() && aliases.iter().any(|a| a.as_ref().is_some_and(|a| a.eq_ignore_ascii_case(n))));
            }
        });
    }
    if unknown {
        return Ok(());
    }
    // GROUP BY's expressions: by number, a column, or a select alias.
    let groups: Vec<Expr> = sel
        .group_by
        .iter()
        .map(|g| match g {
            Expr::Lit(Lit::Num(n)) => n.parse::<usize>().ok().and_then(|i| items.get(i.wrapping_sub(1)).cloned()).unwrap_or_else(|| g.clone()),
            // (A column first, but for one that two tables have: the alias.)
            Expr::Col(None, n) if sources.iter().filter(|x| x.def.column(n).is_some()).count() != 1 => {
                // (As `titled`: one that is no column goes first.)
                (0..items.len()).filter(|&i| is_titled(i, n)).min_by_key(|&i| matches!(items[i], Expr::Col(..)))
            }.map_or_else(|| g.clone(), |i| items[i].clone()),
            _ => g.clone(),
        })
        .collect();
    // What the groups fix.
    let mut fixed: Vec<(usize, usize)> = groups.iter().filter_map(|g| if let Expr::Col(q, n) = g { locate(&sources, q.as_deref(), n) } else { None }).collect();
    let col = |e: &Expr| if let Expr::Col(q, n) = e { if n.starts_with('@') { None } else { locate(&sources, q.as_deref(), n) } } else { None };
    let constant = |e: &Expr| matches!(e, Expr::Lit(l) if !matches!(l, Lit::Null)) || matches!(e, Expr::Unary("-", x) if matches!(**x, Expr::Lit(Lit::Num(_))));
    // (a, b, both ways)
    let mut equal: Vec<((usize, usize), (usize, usize), bool)> = Vec::new();
    // Columns an equality of WHERE or ON fixes: never NULL in a row that
    // passes (a nullable unique key fixed so fixes its row: WHERE u = 10).
    let mut sure: Vec<(usize, usize)> = Vec::new();
    let take = |e: &Expr, inner: Option<usize>, fixed: &mut Vec<(usize, usize)>, equal: &mut Vec<_>, sure: &mut Vec<(usize, usize)>| {
        let mut parts = Vec::new();
        conjuncts(e, &mut parts);
        for p in parts {
            let Expr::Binary(o, a, b) = &p else { continue };
            if o != "=" {
                continue;
            }
            match (col(a), col(b)) {
                (Some(x), None) if constant(b) => {
                    sure.push(x);
                    if inner.is_none_or(|i| x.0 == i) {
                        fixed.push(x);
                    }
                }
                (None, Some(y)) if constant(a) => {
                    sure.push(y);
                    if inner.is_none_or(|i| y.0 == i) {
                        fixed.push(y);
                    }
                }
                (Some(x), Some(y)) if { sure.extend([x, y]); false } => {}
                (Some(x), None) if constant(b) && inner.is_none_or(|i| x.0 == i) => fixed.push(x),
                (None, Some(y)) if constant(a) && inner.is_none_or(|i| y.0 == i) => fixed.push(y),
                (Some(x), Some(y)) => match inner {
                    None => equal.push((x, y, true)),
                    // (Into the LEFT JOIN's own table only.)
                    Some(i) if y.0 == i && x.0 != i => equal.push((x, y, false)),
                    Some(i) if x.0 == i && y.0 != i => equal.push((y, x, false)),
                    _ => {}
                },
                _ => {}
            }
        }
    };
    if let Some(w) = &sel.filter {
        take(w, None, &mut fixed, &mut equal, &mut sure);
    }
    for (i, src) in sources.iter().enumerate() {
        if let Some(o) = &src.on {
            take(o, if src.left { Some(i) } else { None }, &mut fixed, &mut equal, &mut sure);
        }
    }
    loop {
        let before = fixed.len();
        for (a, b, both) in &equal {
            if fixed.contains(a) && !fixed.contains(b) {
                fixed.push(*b);
            }
            if *both && fixed.contains(b) && !fixed.contains(a) {
                fixed.push(*a);
            }
        }
        for (si, src) in sources.iter().enumerate() {
            let all = |cols: Vec<usize>| cols.iter().all(|c| fixed.contains(&(si, *c)));
            let keyed = if src.db == DERIVED_DB {
                // (A merged derived table keeps its table's keys: MySQL.)
                DERIVED_FLAGS.with(|d| d.borrow().get(&src.short).is_some_and(|f| f.iter().any(|(n, fl)| fl & (2 | 4) != 0 && src.def.column(n).is_some_and(|c| fixed.contains(&(si, c))))))
            } else {
                (!src.def.hidden_key() && !src.def.pk.is_empty() && all(src.def.pk.iter().map(|p| p.col).collect()))
                    || src.def.indexes.iter().any(|ix| (ix.unique || ix.twice) && !ix.parts.is_empty() && ix.parts.iter().all(|p| p.prefix.is_none() && src.def.columns.get(p.col).is_some_and(|c| !c.nullable || sure.contains(&(si, p.col)))) && all(ix.parts.iter().map(|p| p.col).collect()))
            };
            if keyed {
                for c in 0..src.def.columns.len() {
                    if !fixed.contains(&(si, c)) {
                        fixed.push((si, c));
                    }
                }
            }
        }
        if fixed.len() == before {
            break;
        }
    }
    // The first column of `e` that is neither grouped nor fixed.
    fn loose(e: &Expr, groups: &[Expr], ours: &Sources, fixed: &[(usize, usize)], cat: &Catalog, s: &Session) -> Option<Expr> {
        if groups.contains(e) {
            return None;
        }
        match e {
            _ if is_agg(e) => None,
            // (GROUPING() of what is not grouped is its own error: 3602.)
            Expr::Func(f, _) if f == "any_value" || f == "grouping" || f == OUTER_AGG => None,
            // A window function: what it reads must be grouped (SUM(id)
            // OVER (): 1055), SUM(SUM(id)) OVER () may be; its PARTITION BY
            // and ORDER BY are checked apart (their own message).
            Expr::Func(f, a) if f == window::OVER => match a.first() {
                Some(Expr::Func(_, args)) => args.iter().find_map(|x| loose(x, groups, ours, fixed, cat, s)),
                _ => None,
            },
            Expr::Col(q, n) if !n.starts_with('@') => locate(ours, q.as_deref(), n).filter(|c| !fixed.contains(c)).map(|_| e.clone()),
            Expr::Subquery(sub) | Expr::Exists(sub) => {
                let inner = match &sub.from {
                    Some(f) => resolve_sources(f, &sub.joins, cat, s).ok()?,
                    None => Sources::default(),
                };
                let mut bad = None;
                let mut look = |x: &Expr| {
                    walk(x, &mut |y| {
                        if bad.is_none() {
                            if let Expr::Col(q, n) = y {
                                if !n.starts_with('@') && locate(&inner, q.as_deref(), n).is_none() && locate(ours, q.as_deref(), n).is_some_and(|c| !fixed.contains(&c)) {
                                    bad = Some(y.clone());
                                }
                            }
                        }
                    })
                };
                // (Without what is marked as this query's aggregate.)
                let plain = map_select(sub, &mut |x| window::replace(x, &mut |y| matches!(y, Expr::Func(f, _) if f == OUTER_AGG).then(|| Expr::Lit(Lit::Null))));
                plain.items.iter().for_each(|i| if let SelItem::Expr(x, _) = i { look(x) });
                plain.filter.iter().chain(plain.having.iter()).chain(plain.order_by.iter().map(|(x, _)| x)).for_each(&mut look);
                plain.joins.iter().filter_map(|j| j.on.as_ref()).for_each(&mut look);
                bad
            }
            _ => {
                let mut found = None;
                window::replace(e, &mut |x| {
                    if std::ptr::eq(x, e) || found.is_some() {
                        return None;
                    }
                    found = loose(x, groups, ours, fixed, cat, s);
                    Some(x.clone())
                });
                found
            }
        }
    }
    let message = |at: &str, k: usize, c: &str| {
        if sel.group_by.is_empty() {
            format!("In aggregated query without GROUP BY, expression #{} of {} contains nonaggregated column '{}'; this is incompatible with sql_mode=only_full_group_by", k + 1, at, c)
        } else {
            format!("Expression #{} of {} is not in GROUP BY clause and contains nonaggregated column '{}' which is not functionally dependent on columns in GROUP BY clause; this is incompatible with sql_mode=only_full_group_by", k + 1, at, c)
        }
    };
    let text = |x: &Expr| named(x).unwrap_or_else(|| expr_text(x));
    // Windows' PARTITION BY and ORDER BY.
    for e in items.iter().chain(sel.order_by.iter().map(|(e, _)| e)) {
        let mut bad = None;
        walk(e, &mut |x| {
            let Expr::Func(f, a) = x else { return };
            let (true, Some(Expr::Func(sp, parts))) = (f == window::OVER && bad.is_none(), a.get(1)) else { return };
            if sp != window::SPEC || !matches!(parts.first(), Some(Expr::Lit(Lit::Null)) | None) {
                return;
            }
            let mut k = 0;
            for p in parts.iter().skip(1) {
                let Expr::Func(w, xs) = p else { continue };
                let keys: Vec<&Expr> = if w == window::PART { xs.iter().collect() } else if w == window::ORDER { xs.iter().step_by(2).collect() } else { continue };
                for key in keys {
                    k += 1;
                    if bad.is_none() {
                        bad = loose(key, &groups, &sources, &fixed, cat, s).map(|c| (k, c));
                    }
                }
            }
        });
        if let Some((k, c)) = bad {
            return Err(message("PARTITION BY or ORDER BY clause of window '<unnamed window>'", k - 1, &text(&c)));
        }
    }
    for (k, e) in items.iter().enumerate() {
        if let Some(x) = loose(e, &groups, &sources, &fixed, cat, s) {
            return Err(message("SELECT list", k, &text(&x)));
        }
    }
    // HAVING: a select item's name, or what is grouped or fixed.
    if let Some(h) = &sel.having {
        let mut bad = None;
        let named_item = |n: &str| aliases.iter().any(|a| a.as_ref().is_some_and(|a| a.eq_ignore_ascii_case(n))) || items.iter().any(|i| matches!(i, Expr::Col(_, m) if m.eq_ignore_ascii_case(n)));
        let h = window::replace(h, &mut |x| match x {
            Expr::Col(None, n) if named_item(n) => Some(Expr::Lit(Lit::Null)),
            _ => None,
        });
        if let Some(Expr::Col(_, n)) = loose(&h, &groups, &sources, &fixed, cat, s) {
            bad = Some(n);
        }
        if let Some(n) = bad {
            return Err(format!("Unknown column '{}' in 'having clause'", n));
        }
    }
    // (Without GROUP BY, one row: MySQL leaves ORDER BY be.)
    if !sel.group_by.is_empty() {
        for (k, (e, _)) in sel.order_by.iter().enumerate() {
            if of_select(e) {
                continue;
            }
            if let Some(x) = loose(e, &groups, &sources, &fixed, cat, s) {
                return Err(message("ORDER BY clause", k, &text(&x)));
            }
        }
    }
    Ok(())
}

/// An aggregate of the outer query, inside a subquery (outer_aggs).
const OUTER_AGG: &str = "\u{1}outer_agg";

/// Does `e` hold a subquery with an aggregate of this query?
fn has_outer_agg(e: &Expr) -> bool {
    let mut found = false;
    walk(e, &mut |x| {
        if let Expr::Subquery(sub) = x {
            let mut look = |e: &Expr| walk(e, &mut |y| found |= matches!(y, Expr::Func(f, _) if f == OUTER_AGG));
            sub.items.iter().for_each(|i| if let SelItem::Expr(e, _) = i { look(e) });
            sub.filter.iter().chain(sub.having.iter()).chain(sub.order_by.iter().map(|(e, _)| e)).for_each(&mut look);
        }
    });
    found
}

/// `sel` with `f` applied to each expression of its own (not of its
/// derived tables).
fn map_select(sel: &Select, f: &mut dyn FnMut(&Expr) -> Expr) -> Select {
    let mut b = sel.clone();
    for it in b.items.iter_mut() {
        if let SelItem::Expr(e, _) = it {
            *e = f(e);
        }
    }
    for j in b.joins.iter_mut() {
        j.ons_mut().for_each(|e| *e = f(e));
    }
    b.filter = b.filter.as_ref().map(&mut *f);
    b.having = b.having.as_ref().map(&mut *f);
    b.order_by = b.order_by.iter().map(|(e, d)| (f(e), *d)).collect();
    b
}

/// `sel` with each aggregate in a subquery of its select list, HAVING or
/// ORDER BY that names columns of `ours` only (none of the subquery's own)
/// marked OUTER_AGG: it is this query's, as MySQL's. None: there is none.
fn outer_aggs(sel: &Select, ours: &Sources, cat: &Catalog, s: &Session) -> Option<Select> {
    if ours.is_empty() || !uses_subquery(sel) {
        return None;
    }
    let mut any = false;
    let mut mark = |e: &Expr| -> Expr {
        window::replace(e, &mut |x| {
            let Expr::Subquery(sub) = x else { return None };
            let inner = match &sub.from {
                Some(f) => resolve_sources(f, &sub.joins, cat, s).ok()?,
                None => Sources::default(),
            };
            let mut here = false;
            let done = map_select(sub, &mut |e| {
                window::replace(e, &mut |y| {
                    // (With OVER it is the subquery's own.)
                    if matches!(y, Expr::Func(n, _) if n == window::OVER) {
                        return Some(y.clone());
                    }
                    if !is_agg(y) {
                        return None;
                    }
                    let (mut cols, mut mine) = (0, true);
                    walk(y, &mut |z| {
                        if let Expr::Col(q, n) = z {
                            if !n.starts_with('@') {
                                cols += 1;
                                mine &= locate(&inner, q.as_deref(), n).is_none() && locate(ours, q.as_deref(), n).is_some();
                            }
                        }
                        mine &= !matches!(z, Expr::Subquery(_) | Expr::Exists(_));
                    });
                    (cols > 0 && mine).then(|| {
                        here = true;
                        Expr::Func(OUTER_AGG.into(), vec![y.clone()])
                    })
                })
            });
            any |= here;
            here.then(|| Expr::Subquery(Box::new(done)))
        })
    };
    let mut b = sel.clone();
    for it in b.items.iter_mut() {
        if let SelItem::Expr(e, _) = it {
            *e = mark(e);
        }
    }
    b.having = b.having.as_ref().map(&mut mark);
    b.order_by = b.order_by.iter().map(|(e, d)| (mark(e), *d)).collect();
    any.then_some(b)
}

/// What a sort compares for `x`: times as times, not as their texts, and
/// ENUM and SET by number.
fn sort_form(x: &Expr, sources: &Sources) -> Expr {
    match date_kind(x, sources) {
        Some(Kind::Time { .. }) => time_us(x.clone()),
        _ if members_of(x, sources).is_some() => by_number(x, sources),
        _ if matches!(x, Expr::Col(..)) && is_json(x, sources) => Expr::Func(jsonfn::AS_JSON.into(), vec![x.clone()]),
        _ => x.clone(),
    }
}

/// Session functions and literals evaluated here (DATABASE(), USER(), ...).
fn session_value(name: &str, args: &[Expr], s: &Session) -> Option<Value> {
    if s.untold && s.caller.is_some() && args.is_empty() && matches!(name, "last_insert_id" | "connection_id" | "user" | "session_user" | "system_user" | "found_rows" | "row_count") {
        crate::fire::asked();
    }
    match (name, args.len()) {
        ("database" | "schema", 0) => Some(if s.database.is_empty() || s.no_database { Value::Null } else { Value::Text(s.database.clone()) }),
        ("last_insert_id", 0) => Some(Value::UInt(s.last_insert_id)),
        ("connection_id", 0) => Some(Value::UInt(s.connection_id)),
        // (The account, which may be of many hosts; and who is there.)
        ("user" | "session_user" | "system_user", 0) if s.caller.is_some() => s.caller.clone().map(Value::Text),
        ("user" | "current_user" | "session_user" | "system_user", 0) => {
            let at = if name == "current_user" || s.from.is_empty() { &s.host } else { &s.from };
            Some(Value::Text(format!("{}@{}", if s.user.is_empty() { "root" } else { &s.user }, if at.is_empty() { "%" } else { at })))
        }
        ("current_role", 0) => Some(Value::Text(s.roles.clone().unwrap_or_else(|| "NONE".into()))),
        ("version", 0) => Some(Value::Text(SERVER_VERSION.into())),
        ("row_count", 0) => Some(Value::Int(s.row_count)),
        // (nadb's own: what the token says, as row policies see it.)
        ("session", 1) => match &args[0] {
            Expr::Lit(Lit::Str(n)) => Some(s.claims.as_ref().and_then(|c| c.values.get(n)).filter(|v| !v.is_empty()).map_or(Value::Null, |v| Value::Text(v.clone()))),
            _ => None,
        },
        ("found_rows", 0) => Some(Value::UInt(s.found_rows)),
        _ => None,
    }
}

pub(crate) fn with_session(e: &Expr, s: &Session) -> Expr {
    map_funcs(e, &|n, args| {
        // (COLLATION(USER()) is asked of the function.)
        if about::of_text(n) {
            return Some(Expr::Func(n.into(), args.to_vec()));
        }
        session_value(n, args, s).map(|v| match v {
            // (So that its type is still known.)
            Value::UInt(_) if n != "found_rows" => Expr::Cast { e: Box::new(value_lit(&v)), ty: "unsigned".into() },
            v => value_lit(&v),
        })
    })
}

/// A copy of `e` with every function call `f` answers replaced by its answer.
pub(crate) fn map_funcs(e: &Expr, f: &dyn Fn(&str, &[Expr]) -> Option<Expr>) -> Expr {
    if let Expr::Func(n, args) = e {
        if let Some(x) = f(n, args) {
            return x;
        }
    }
    map_parts(e, &|x| map_funcs(x, f))
}

/// `e` with every expression in it, the inner ones first, as `f` makes it
/// (None: as it is).
pub(crate) fn map_all(e: &Expr, f: &dyn Fn(&Expr) -> Option<Expr>) -> Expr {
    let e = map_parts(e, &|x| map_all(x, f));
    f(&e).unwrap_or(e)
}

/// `e` with each expression directly in it as `f` makes it.
fn map_parts(e: &Expr, f: &dyn Fn(&Expr) -> Expr) -> Expr {
    let m = |x: &Expr| Box::new(f(x));
    match e {
        Expr::Func(n, args) => Expr::Func(n.clone(), args.iter().map(f).collect()),
        Expr::Unary(o, a) => Expr::Unary(o, m(a)),
        Expr::Binary(o, a, b) => Expr::Binary(o.clone(), m(a), m(b)),
        Expr::In { e, list, not } => Expr::In { e: m(e), list: list.iter().map(f).collect(), not: *not },
        Expr::Between { e, lo, hi, not } => Expr::Between { e: m(e), lo: m(lo), hi: m(hi), not: *not },
        Expr::Like { e, pat, not } => Expr::Like { e: m(e), pat: m(pat), not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: m(e), what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| m(o)),
            arms: arms.iter().map(|(a, b)| (f(a), f(b))).collect(),
            otherwise: otherwise.as_ref().map(|o| m(o)),
        },
        Expr::Cast { e, ty } => Expr::Cast { e: m(e), ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: m(e), path: path.clone(), unquote: *unquote },
        other => other.clone(),
    }
}

pub(crate) fn value_lit(v: &Value) -> Expr {
    Expr::Lit(match v {
        Value::Null => Lit::Null,
        // As 0x...: bytes that are not UTF-8 survive (subquery results).
        Value::Bytes(b) => Lit::Num(format!("0x{}", b.iter().map(|x| format!("{:02x}", x)).collect::<String>())),
        Value::Text(t) => Lit::Str(t.clone()),
        Value::Json(t) => return Expr::Func(jsonfn::AS_JSON.into(), vec![Expr::Lit(Lit::Str(t.clone()))]),
        // (With its exponent, so that it stays a DOUBLE: -0.5 written out is
        // a DECIMAL, which a BIT takes otherwise.)
        Value::Float(f) if f.is_finite() => Lit::Num(format!("{:e}", f)),
        other => match other.to_text() {
            Some(t) => Lit::Num(t),
            None => Lit::Null,
        },
    })
}

/// A value as an SQL literal.
pub fn literal_text(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bytes(b) => format!("0x{}", b.iter().map(|x| format!("{:02x}", x)).collect::<String>()),
        Value::Text(t) | Value::Json(t) => format!("'{}'", t.replace('\\', "\\\\").replace('\'', "''")),
        // (With an exponent, so that it stays a float.)
        Value::Float(f) => format!("({:e})", f),
        n => format!("({})", n.to_text().unwrap_or_default()),
    }
}

pub const SERVER_VERSION: &str = "9.7.4-nadb";

pub const NET_READ_TIMEOUT: u64 = 30;

/// Whether direct MySQL clients of this node may send a local file.
pub static LOCAL_INFILE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The folder whose files LOAD DATA INFILE may read, its real path; not set: none.
pub static SECURE_FILE_PRIV: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Resolve schema defaults from the same catalog as the query.
fn session_variable(name: &str, s: &Session, cat: &Catalog) -> Option<Value> {
    let variable = name.strip_prefix("@@")?.to_ascii_lowercase();
    if !s.no_database {
        let n = variable.strip_prefix("session.").or_else(|| variable.strip_prefix("local.")).unwrap_or(&variable);
        if matches!(n, "character_set_database" | "collation_database") {
            let co = s.database_collation.clone().unwrap_or_else(|| cat.database(&s.database).collation);
            return Some(Value::Text(if n == "character_set_database" { co.split('_').next().unwrap().into() } else { co }));
        }
    }
    crate::session::variable(name, s)
}

/// Server variables drivers read (`SELECT @@x`, SHOW VARIABLES).
pub fn system_variable(name: &str) -> Option<Value> {
    let n = name.trim_start_matches('@').to_ascii_lowercase();
    let n = n.strip_prefix("session.").or_else(|| n.strip_prefix("global.")).or_else(|| n.strip_prefix("local.")).unwrap_or(&n).to_string();
    let t = |s: &str| Some(Value::Text(s.into()));
    let i = |v: i64| Some(Value::Int(v));
    let u = |v: u64| Some(Value::UInt(v));
    match n.as_str() {
        "version" => t(SERVER_VERSION),
        "version_comment" => t("nadb"),
        "version_compile_os" => t("Linux"),
        "sql_mode" => t(crate::session::DEFAULT_SQL_MODE),
        "character_set_client" | "character_set_connection" | "character_set_results" | "character_set_server" | "character_set_database" => t("utf8mb4"),
        "character_set_system" => t("utf8mb3"),
        "collation_connection" | "collation_server" | "collation_database" | "default_collation_for_utf8mb4" => t("utf8mb4_0900_ai_ci"),
        "autocommit" => i(1),
        "local_infile" => i(LOCAL_INFILE.load(std::sync::atomic::Ordering::Relaxed) as i64),
        "secure_file_priv" => Some(SECURE_FILE_PRIV.get().map_or(Value::Null, |d| Value::Text(format!("{}/", d)))),
        "max_allowed_packet" => u(crate::packet::MAX as u64),
        "transaction_isolation" | "tx_isolation" => t(crate::session::Isolation::default().name()),
        "transaction_read_only" | "tx_read_only" | "read_only" | "super_read_only" => i(0),
        "time_zone" => t("SYSTEM"),
        "system_time_zone" => t("UTC"),
        "lower_case_table_names" => i(0),
        "auto_increment_increment" | "auto_increment_offset" => u(1),
        "wait_timeout" | "interactive_timeout" => u(28800),
        "net_write_timeout" => u(60),
        "net_read_timeout" => u(NET_READ_TIMEOUT),
        "license" => t("Apache-2.0"),
        "init_connect" => t(""),
        "performance_schema" => i(0),
        "query_cache_size" | "query_cache_type" => i(0),
        "default_storage_engine" | "storage_engine" => t("nadb"),
        "max_connections" => u(1000),
        "event_scheduler" => t("ON"),
        "explicit_defaults_for_timestamp" => i(1),
        "sql_auto_is_null" | "sql_safe_updates" => i(0),
        "group_concat_max_len" => Some(Value::UInt(crate::session::CONCAT_MAX)),
        "max_execution_time" => Some(Value::UInt(0)),
        "block_encryption_mode" => t(crate::aes::MODES[0]),
        "port" => u(3306),
        "hostname" => t("nadb"),
        "server_id" => u(1),
        // (Known in the list of a SELECT that a node read: session::variable.)
        "nadb_node" | "nadb_term" | "nadb_applied" => Some(Value::Null),
        "foreign_key_checks" | "unique_checks" => i(1),
        "sql_select_limit" => Some(Value::UInt(u64::MAX)),
        "warning_count" | "error_count" => Some(Value::UInt(0)),
        "sql_notes" => i(1),
        "max_error_count" => Some(Value::UInt(crate::warn::SHOWN as u64)),
        "identity" | "last_insert_id" => i(0),
        // (Where there is no connection to ask about.)
        n => crate::session::tls_variable(n, None).or_else(|| crate::rare::variable(n, &crate::rare::Rare::default())),
    }
}

/// Text of an expression, for an unnamed result column (MySQL shows the
/// expression as written; this is close enough for drivers and people).
pub fn expr_text(e: &Expr) -> String {
    match e {
        Expr::Lit(Lit::Null) => "NULL".into(),
        Expr::Lit(Lit::Bool(b)) => if *b { "TRUE" } else { "FALSE" }.into(),
        Expr::Lit(Lit::Num(n)) => n.clone(),
        Expr::Lit(Lit::Str(s)) => s.clone(),
        Expr::Col(Some(q), n) => format!("{}.{}", q, n),
        Expr::Col(None, n) => n.clone(),
        Expr::Unary(o, a) => format!("{}{}", if *o == "not" { "NOT " } else { o }, expr_text(a)),
        Expr::Binary(o, a, b) => format!("{} {} {}", expr_text(a), if o == "and" || o == "or" || o == "xor" { o.to_uppercase() } else { o.clone() }, expr_text(b)),
        Expr::Func(n, args) if n == "collate" => match args.as_slice() {
            [e, Expr::Lit(Lit::Str(c))] => format!("{} COLLATE {}", expr_text(e), c),
            _ => "?column?".into(),
        },
        Expr::Func(n, args) if args.len() == 3 && matches!(n.as_str(), "date_add" | "date_sub") => {
            format!("{}({}, INTERVAL {} {})", n.to_uppercase(), expr_text(&args[0]), expr_text(&args[1]), expr_text(&args[2]).to_uppercase())
        }
        Expr::Func(n, _) if n.starts_with('\u{1}') && crate::functions::called(e).is_some() => {
            let (name, args) = crate::functions::called(e).expect("just asked");
            format!("{}({})", name.rsplit('.').next().unwrap_or(name), args.iter().map(expr_text).collect::<Vec<_>>().join(","))
        }
        Expr::Func(n, args) if n == crate::eval::INTRODUCED => args.first().map_or(String::new(), expr_text),
        Expr::Func(n, args) if crate::fulltext::mode(n).is_some() => format!("MATCH({}) AGAINST({}{})", args[1..].iter().map(expr_text).collect::<Vec<_>>().join(","),
            match &args[0] { Expr::Lit(Lit::Str(s)) => format!("'{s}'"), e => expr_text(e) }, if crate::fulltext::mode(n) == Some(crate::fulltext::Mode::Boolean) { " IN BOOLEAN MODE" } else { "" }),
        // (Its second argument is the parser's.)
        Expr::Func(n, args) => format!("{}({})", n.to_uppercase(), args.iter().take(if n == "rand" { 1 } else { usize::MAX }).map(expr_text).collect::<Vec<_>>().join(",")),
        Expr::Json { e, path, unquote } => format!("{}{}'{}'", expr_text(e), if *unquote { "->>" } else { "->" }, path),
        Expr::Star => "*".into(),
        Expr::Keyword(k, _) => k.clone(),
        _ => "?column?".into(),
    }
}

/// The date type of a computed value, None for any other: a client turns
/// a DATETIME into its own dates, and must not get a text for one.
pub(crate) fn date_kind(e: &Expr, sources: &Sources) -> Option<Kind> {
    let e = about::column(e);
    let of = |e: &Expr| date_kind(e, sources);
    let digits = |e: Option<&Expr>| match e {
        Some(Expr::Lit(Lit::Num(n))) => n.parse().unwrap_or(0u8).min(6),
        _ => 0,
    };
    let stamp = |k: Kind| match k {
        Kind::DateTime { fsp } => Some(Kind::DateTime { fsp }),
        Kind::Date => Some(Kind::DateTime { fsp: 0 }),
        _ => None,
    };
    // All dates (NULLs aside): DATE and DATETIME together make a DATETIME.
    let same = |es: &[&Expr]| {
        let mut es = es.iter().filter(|e| !matches!(e, Expr::Lit(Lit::Null)));
        let first = of(es.next()?)?;
        es.try_fold(first, |k, e| match (k, of(e)?) {
            (a, b) if a == b => Some(a),
            (Kind::Time { fsp: a }, Kind::Time { fsp: b }) => Some(Kind::Time { fsp: a.max(b) }),
            (Kind::Time { .. }, _) | (_, Kind::Time { .. }) => None,
            (a, b) => {
                let digits = |k: &Kind| if let Kind::DateTime { fsp } = k { *fsp } else { 0 };
                Some(Kind::DateTime { fsp: digits(&a).max(digits(&b)) })
            }
        })
    };
    // The digits of a second that an argument brings.
    let part = |e: &Expr| match (of(e), e) {
        (Some(Kind::DateTime { fsp } | Kind::Time { fsp }), _) => fsp,
        (Some(_), _) => 0,
        (_, Expr::Lit(Lit::Num(t))) if t.contains(['e', 'E']) => 6,
        (_, Expr::Lit(Lit::Str(t) | Lit::Num(t))) => t.rsplit_once('.').map_or(0, |(_, f)| f.len().min(6) as u8),
        _ => num_kind(e, sources).map_or(if matches!(e, Expr::Lit(_)) { 0 } else { 6 }, |k| match k {
            Kind::Dec { scale, .. } => scale.min(6),
            Kind::Float { .. } => 6,
            _ => 0,
        }),
    };
    match e {
        Expr::Func(n, _) if n == subkinds::OF_QUERY => subkinds::told(e).filter(|k| matches!(k, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. })),
        Expr::Col(q, n) if !n.starts_with('@') => {
            let (si, ci) = locate(sources, q.as_deref(), n)?;
            Some(sources[si].def.columns[ci].kind.clone()).filter(|k| matches!(k, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. }))
        }
        Expr::Keyword(k, _) => match k.as_str() {
            "CURRENT_DATE" => Some(Kind::Date),
            "CURRENT_TIME" => Some(Kind::Time { fsp: 0 }),
            "CURRENT_TIMESTAMP" | "LOCALTIME" | "LOCALTIMESTAMP" | "UTC_TIMESTAMP" => Some(Kind::DateTime { fsp: 0 }),
            _ => None,
        },
        Expr::Cast { ty, .. } if ty == params::INVALID_DAY => Some(Kind::Date),
        // A date-only calendar key retains its field type for MIN and MAX.
        Expr::Cast { ty, e } if ty == crate::dates::RANGE_PARAMETER
            && matches!(&**e, Expr::Lit(Lit::Str(t)) if t.len() == 10 && crate::dates::range_parameter(t).is_some()) => Some(Kind::Date),
        Expr::Cast { ty, .. } => crate::eval::cast_kind(ty).filter(|k| matches!(k, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. })),
        // (The proposed value of a column, in ON DUPLICATE KEY UPDATE.)
        Expr::Func(n, a) if n == crate::eval::AS_COLUMN || n == crate::eval::OF_COLLATION || n == "values" => a.first().and_then(of),
        Expr::Case { arms, otherwise, .. } => same(&arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect::<Vec<_>>()),
        Expr::Func(n, a) => match (n.as_str(), a.as_slice()) {
            (crate::zone::MOMENT, [x]) => of(x),
            ("date" | "last_day" | "from_days" | "makedate" | "curdate" | "current_date" | "utc_date", _) => Some(Kind::Date),
            (crate::dates::MIDNIGHT, [_, d]) => Some(Kind::DateTime { fsp: digits(Some(d)) }),
            (crate::dates::TIME_BACK, [_, d]) => Some(Kind::Time { fsp: digits(Some(d)) }),
            ("curtime" | "current_time" | "utc_time", a) => Some(Kind::Time { fsp: digits(a.first()) }),
            ("timediff", [x, y, ..]) => Some(Kind::Time { fsp: part(x).max(part(y)) }),
            ("maketime", [_, _, s]) => of(&Expr::Func("time".into(), vec![s.clone()])),
            ("time" | "sec_to_time" | "maketime", a) => Some(Kind::Time {
                fsp: a.iter().map(|x| match (of(x), x) {
                    (Some(Kind::Time { fsp } | Kind::DateTime { fsp }), _) => fsp,
                    (Some(_), _) => 0,
                    (_, Expr::Lit(Lit::Str(_))) if n == "sec_to_time" => 6,
                    (_, Expr::Lit(Lit::Str(t) | Lit::Num(t))) => t.rsplit_once('.').map_or(0, |(_, f)| f.len().min(6) as u8),
                    (_, Expr::Col(q, n)) => match locate(sources, q.as_deref(), n).map(|(s, c)| &sources[s].def.columns[c].kind) {
                        Some(Kind::Int { .. } | Kind::Year | Kind::Bit { .. }) => 0,
                        Some(Kind::Dec { scale, .. }) => (*scale).min(6),
                        _ => 6,
                    },
                    _ => 6,
                }).max().unwrap_or(0),
            }),
            ("now" | "current_timestamp" | "localtime" | "localtimestamp" | "sysdate" | "utc_timestamp", a) => Some(Kind::DateTime { fsp: digits(a.first()) }),
            (crate::dates::FIT, [_, k, ..]) => Some(if matches!(k, Expr::Lit(Lit::Null)) { Kind::Date } else { Kind::DateTime { fsp: digits(Some(k)) } }),
            ("timestamp", [x, y]) => {
                Some(Kind::DateTime { fsp: part(x).max(part(y)) })
            }
            // (As dates_in left it, with its digits beside it.)
            ("timestamp", [_, _, d, ..]) => Some(Kind::DateTime { fsp: if matches!(d, Expr::Lit(Lit::Null)) { 6 } else { digits(Some(d)) } }),
            ("timestamp", [x]) => Some(of(x).and_then(stamp).unwrap_or(Kind::DateTime {
                fsp: match x {
                    Expr::Lit(Lit::Str(t)) => t.rsplit_once('.').map_or(0, |(_, f)| f.len().min(6) as u8),
                    Expr::Lit(_) => 0,
                    _ => 6,
                },
            })),
            ("convert_tz", [x, ..]) => Some(of(x).and_then(stamp).unwrap_or(Kind::DateTime {
                fsp: match x {
                    Expr::Lit(Lit::Str(t)) => t.rsplit_once('.').map_or(0, |(_, f)| f.len().min(6) as u8),
                    Expr::Lit(_) => 0,
                    _ => 6,
                },
            })),
            ("from_unixtime", [x]) => Some(Kind::DateTime {
                fsp: match x {
                    Expr::Lit(Lit::Num(n)) if !n.contains(['e', 'E']) => n.split_once('.').map_or(0, |(_, f)| f.len().min(6) as u8),
                    Expr::Func(n, a) if n == crate::dates::TIME_NUM => digits(a.get(1)),
                    x => match of(x) {
                        Some(Kind::Time { fsp } | Kind::DateTime { fsp }) => fsp,
                        _ => 0,
                    },
                },
            }),
            ("date_add" | "date_sub" | "adddate" | "subdate", [x, iv, rest @ ..]) => {
                let unit = match rest {
                    [Expr::Lit(Lit::Str(u))] => u.as_str(),
                    _ => "day",
                };
                let more = match (unit, iv) {
                    ("second", Expr::Lit(Lit::Num(n))) => n.split_once('.').map_or(0, |(_, f)| f.len().min(6) as u8),
                    ("second", Expr::Lit(Lit::Str(_))) => 6,
                    (u, _) if u.ends_with("microsecond") => 6,
                    _ => 0,
                };
                match of(x)? {
                    Kind::Date if crate::dates::whole_days(unit) => Some(Kind::Date),
                    k => stamp(k).map(|k| match k {
                        Kind::DateTime { fsp } => Kind::DateTime { fsp: fsp.max(more) },
                        k => k,
                    }),
                }
            }
            ("str_to_date", [_, Expr::Lit(Lit::Str(f))]) => Some(match crate::dates::format_makes(f) {
                (true, false, _) => Kind::Date,
                (false, true, d) => Kind::Time { fsp: d as u8 },
                (_, _, d) => Kind::DateTime { fsp: d as u8 },
            }),
            ("addtime" | "subtime", [x, y, ..]) => {
                let fsp = part(x).max(part(y));
                Some(if matches!(of(x)?, Kind::Time { .. }) { Kind::Time { fsp } } else { Kind::DateTime { fsp } })
            }
            ("timestampadd", [Expr::Lit(Lit::Str(u)), _, x]) => match of(x)? {
                Kind::Date if crate::dates::whole_days(u) => Some(Kind::Date),
                k => stamp(k),
            },
            ("nullif", a) => whole::literal_clock(a, sources).map(|(_, fsp)| Kind::Time { fsp }).or_else(|| of(a.first()?)),
            ("min" | "max" | "any_value", a) => of(a.last()?),
            // Calendar parameters may contain a day that cannot be stored.
            // Their clock still determines the result precision.
            ("greatest" | "least", a) if a.iter().any(|x| matches!(x,
                Expr::Cast { ty, e } if ty == crate::dates::RANGE_PARAMETER &&
                    matches!(&**e, Expr::Lit(Lit::Str(t)) if t.len() == 26 && crate::dates::range_parameter(t).as_ref() == Some(t))
            )) => Some(Kind::DateTime { fsp: 6 }),
            ("coalesce" | "ifnull" | "greatest" | "least", a) => same(&a.iter().collect::<Vec<_>>()),
            ("if", [_, x, y]) => same(&[x, y]),
            _ => None,
        },
        _ => None,
    }
}

/// The type of a computed column where its values do not tell: dates, and
/// what CAST names.
fn made_kind(e: &Expr, sources: &Sources) -> Option<Kind> {
    let e = about::column(e);
    if is_json(e, sources) {
        return Some(Kind::Json);
    }
    match e {
        // LONGTEXT, as MySQL (P170: it was VAR_STRING).
        Expr::Func(n, _) if n == "regexp_replace" => Some(Kind::Text { max_chars: None, max_bytes: None, mode: TextMode::default(), members: None, cs: crate::value::Charset::Full, fixed: false }),
        Expr::Func(n, a) if n == "json_value" => match a.get(2) {
            Some(Expr::Lit(Lit::Str(ty))) => crate::eval::cast_kind(ty),
            _ => None,
        },
        _ if is_bool(e) => Some(Kind::Int { bits: 64, unsigned: false }),
        // X'41': as long as it is.
        Expr::Lit(Lit::Num(n)) if crate::binfn::is_hex(e) => Some(Kind::Bytes { max: Some((n.len() as u64 - 1) / 2), fixed: false }),
        Expr::Func(n, _) if crate::funcs::bytes_kind(n).is_some() => crate::funcs::bytes_kind(n),
        Expr::Func(n, a) if matches!(n.as_str(), "bit_and" | "bit_or" | "bit_xor") && a.len() == 2 => Some(Kind::Bytes { max: Some(255), fixed: false }),
        Expr::Func(n, _) if matches!(n.as_str(), "json_length" | "json_depth" | crate::eval::ENUM_NUMBER | crate::eval::SET_NUMBER) => Some(Kind::Int { bits: 64, unsigned: false }),
        Expr::Cast { ty, .. } => crate::eval::cast_kind(ty),
        // The first or last of a column is of its type.
        Expr::Func(n, a) if matches!(n.as_str(), "min" | "max" | "any_value") => match a.last() {
            Some(Expr::Col(q, n)) if !n.starts_with('@') => {
                let (s, c) = locate(sources, q.as_deref(), n)?;
                Some(sources[s].def.columns[c].kind.clone()).filter(|k| !matches!(k, Kind::Text { .. }))
            }
            _ => date_kind(e, sources).or_else(|| num_kind(e, sources)),
        },
        _ => date_kind(e, sources).or_else(|| num_kind(e, sources)).filter(|k| !matches!(k, Kind::Int { .. })),
    }
}

/// The size of an integer that is unsigned.
fn unsigned_bits(e: &Expr, sources: &Sources) -> Option<u8> {
    let e = about::column(e);
    let all = |es: &[&Expr]| es.iter().filter(|e| !matches!(e, Expr::Lit(Lit::Null))).map(|e| unsigned_bits(e, sources)).collect::<Option<Vec<_>>>()?.into_iter().max();
    match e {
        Expr::Col(q, n) if !n.starts_with('@') => match locate(sources, q.as_deref(), n).map(|(s, c)| &sources[s].def.columns[c].kind) {
            Some(Kind::Int { bits, unsigned: true }) => Some(*bits),
            Some(Kind::Bit { .. }) => Some(64),
            _ => None,
        },
        Expr::Cast { ty, .. } => matches!(crate::eval::cast_kind(ty), Some(Kind::Int { unsigned: true, .. })).then_some(64),
        Expr::Col(None, n) if n.starts_with("@@") => matches!(system_variable(n), Some(Value::UInt(_))).then_some(64),
        Expr::Binary(o, ..) if matches!(o.as_str(), "|" | "&" | "^" | "<<" | ">>") => num_kind(e, sources).map(|_| 64),
        Expr::Unary("~", _) => num_kind(e, sources).map(|_| 64),
        Expr::Func(n, _) if crate::funcs::unsigned(n) => num_kind(e, sources).map(|_| 64),
        Expr::Lit(Lit::Num(n)) => (n.parse::<i64>().is_err() && n.parse::<u64>().is_ok()).then_some(64),
        // (What is left of it has the sign of the left side.)
        Expr::Binary(o, a, _) if matches!(o.as_str(), "%" | "mod") => (crate::binfn::is_hex(a) || unsigned_bits(a, sources).is_some()).then_some(64),
        Expr::Binary(o, a, b) if matches!(o.as_str(), "+" | "-" | "*" | "div") => [a, b].iter().any(|x| crate::binfn::is_hex(x) || unsigned_bits(x, sources).is_some()).then_some(64),
        Expr::Case { arms, otherwise, .. } => all(&arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect::<Vec<_>>()),
        Expr::Func(n, a) => match (n.as_str(), a.as_slice()) {
            ("coalesce" | "ifnull" | "greatest" | "least", a) => all(&a.iter().collect::<Vec<_>>()),
            ("if", [_, x, y]) => all(&[x, y]),
            ("min" | "max" | "any_value" | "nullif" | "abs" | "floor" | "ceil" | "ceiling" | "round" | "truncate" | "mod", [x, ..]) => unsigned_bits(x, sources),
            _ => None,
        },
        _ => None,
    }
}

/// The type of a number as MySQL works it out from its parts: how many
/// digits a decimal has does not depend on the values. None for what is not
/// known to be a number.
pub(crate) fn num_kind(e: &Expr, sources: &Sources) -> Option<Kind> {
    if whole::text_of_year(e, sources) {
        return None;
    }
    let e = about::column(e);
    const INT: Kind = Kind::Int { bits: 64, unsigned: false };
    const FLOAT: Kind = Kind::Float { single: false, unsigned: false };
    let of = |e: &Expr| num_kind(e, sources);
    let dec = |scale: u8| Kind::Dec { precision: 65, scale: scale.min(30), unsigned: false };
    let scale = |k: &Kind| if let Kind::Dec { scale, .. } = k { *scale } else { 0 };
    // Together: a float, else a decimal of the most digits, else an integer.
    let all = |es: &[&Expr]| -> Option<Kind> {
        let ks = es.iter().filter(|e| !matches!(e, Expr::Lit(Lit::Null))).map(|e| of(e)).collect::<Option<Vec<_>>>()?;
        if ks.contains(&FLOAT) {
            return Some(FLOAT);
        }
        let s = ks.iter().map(scale).max()?;
        if ks.iter().any(|k| matches!(k, Kind::Dec { .. })) {
            return Some(dec(s));
        }
        // (No integer holds a BIGINT UNSIGNED and a signed one.)
        let signs: Vec<_> = es.iter().filter(|e| !matches!(e, Expr::Lit(Lit::Null))).map(|e| unsigned_bits(e, sources)).collect();
        Some(if signs.contains(&Some(64)) && signs.contains(&None) { dec(0) } else { INT })
    };
    // In arithmetic a text is a float, and a date or time the number of its digits.
    fn moment(e: &Expr, sources: &Sources) -> Option<Kind> {
        let of = |x: &Expr| num_kind(x, sources).or_else(|| moment(x, sources));
        let each: Vec<&Expr> = match e {
            Expr::Func(n, a) if n == "nullif" && whole::literal_clock(a, sources).is_none() =>
                return moment(a.first()?, sources).map(|_| FLOAT),
            Expr::Func(n, a) if n == "if" => a.iter().skip(1).collect(),
            Expr::Case { arms, otherwise, .. } => arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect(),
            e => {
                return match date_kind(e, sources)? {
                    Kind::Date | Kind::DateTime { fsp: 0 } | Kind::Time { fsp: 0 } => Some(INT),
                    Kind::DateTime { fsp } | Kind::Time { fsp } => Some(Kind::Dec { precision: 65, scale: fsp, unsigned: false }),
                    _ => None,
                }
            }
        };
        let ks = each.into_iter().filter(|e| !matches!(e, Expr::Lit(Lit::Null))).map(of).collect::<Option<Vec<_>>>()?;
        ks.into_iter().reduce(|a, b| match (a, b) {
            (Kind::Dec { scale: x, .. }, Kind::Dec { scale: y, .. }) => Kind::Dec { precision: 65, scale: x.max(y), unsigned: false },
            (FLOAT, _) | (_, FLOAT) => FLOAT,
            (d @ Kind::Dec { .. }, _) | (_, d @ Kind::Dec { .. }) => d,
            (a, _) => a,
        })
    }
    let moment = |e: &Expr| moment(e, sources);
    let part = |e: &Expr| match e {
        Expr::Lit(Lit::Str(_)) => Some(FLOAT),
        // The score of a full-text search.
        e if crate::fulltext::is_match(e) => Some(FLOAT),
        e if crate::binfn::is_hex(e) => Some(INT),
        e if is_json(e, sources) => Some(FLOAT),
        Expr::Col(q, n) if !n.starts_with('@') => match locate(sources, q.as_deref(), n).map(|(s, c)| &sources[s].def.columns[c].kind) {
            Some(Kind::Text { .. }) => Some(FLOAT),
            _ => of(e).or_else(|| moment(e)),
        },
        _ => of(e).or_else(|| moment(e)),
    };
    // (Not in ~b and b << 1: those are bytes.)
    let sum = |e: &Expr| match e {
        Expr::Col(q, n) if !n.starts_with('@') && matches!(locate(sources, q.as_deref(), n).map(|(s, c)| &sources[s].def.columns[c].kind), Some(Kind::Bytes { .. })) => Some(FLOAT),
        Expr::Func(n, _) if n == "concat" => Some(FLOAT),
        e => part(e),
    };
    // (A function takes X'41' and a date for a text that is a number.)
    let of_arg = |e: &Expr| match e {
        Expr::Func(n, _) if n == crate::dates::TIME_NUM => Some(FLOAT),
        e if crate::binfn::is_hex(e) || date_kind(e, sources).is_some() => Some(FLOAT),
        e => sum(e),
    };
    match e {
        Expr::Lit(Lit::Num(n)) if !n.starts_with("0x") && !n.starts_with("0X") => Some(match n.split_once('.') {
            _ if n.contains(['e', 'E']) => FLOAT,
            Some((_, f)) => dec(f.len().min(30) as u8),
            None if n.parse::<i64>().is_err() && n.parse::<u64>().is_err() => dec(0),
            None => INT,
        }),
        Expr::Lit(Lit::Bool(_)) => Some(INT),
        Expr::Col(None, n) if n.starts_with("@@") => matches!(system_variable(n), Some(Value::UInt(_) | Value::Int(_))).then_some(INT),
        Expr::Col(q, n) if !n.starts_with('@') => {
            let (s, c) = locate(sources, q.as_deref(), n)?;
            match sources[s].def.columns[c].kind {
                Kind::Int { .. } | Kind::Year | Kind::Bit { .. } => Some(INT),
                Kind::Dec { scale, .. } => Some(dec(scale)),
                Kind::Float { .. } => Some(FLOAT),
                _ => None,
            }
        }
        Expr::Unary("-", a) if crate::binfn::is_hex(a) => Some(FLOAT),
        Expr::Unary("-", a) => sum(a),
        Expr::Unary("~", a) if part(a).is_some() || matches!(**a, Expr::Lit(_)) => Some(INT),
        Expr::Cast { ty, .. } => match crate::eval::cast_kind(ty)? {
            Kind::Int { .. } => Some(INT),
            Kind::Dec { scale, .. } => Some(dec(scale)),
            Kind::Float { .. } => Some(FLOAT),
            _ => None,
        },
        Expr::Case { arms, otherwise, .. } => all(&arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect::<Vec<_>>()),
        Expr::Binary(o, a, b) => {
            if o == "div" {
                return Some(INT);
            }
            // (Bytes on the left, or on both sides, give bytes: X'01' is what
            // stands beside it, and a number if that is X'02'.)
            if matches!(o.as_str(), "|" | "&" | "^" | "<<" | ">>") {
                let (x, y) = (crate::binfn::is_hex(a), crate::binfn::is_hex(b));
                let left = !x && (part(a).is_some() || matches!(**a, Expr::Lit(_)));
                let whole = if matches!(o.as_str(), "<<" | ">>") { left || x } else { left || !y && part(b).is_some() || x && y };
                return whole.then_some(INT);
            }
            if !matches!(o.as_str(), "+" | "-" | "*" | "/" | "%" | "mod") {
                return None;
            }
            let (a, b) = (sum(a)?, sum(b)?);
            if a == FLOAT || b == FLOAT {
                return Some(FLOAT);
            }
            let (x, y) = (scale(&a), scale(&b));
            match o.as_str() {
                "/" => Some(dec(x + crate::rare::div())),
                _ if a == INT && b == INT => Some(INT),
                "*" => Some(dec(x + y)),
                _ => Some(dec(x.max(y))),
            }
        }
        Expr::Func(n, a) => match (n.as_str(), a.as_slice()) {
            ("year", [_]) => Some(INT),
            // (Of bytes they give bytes: `bits_of`.)
            ("bit_and" | "bit_or" | "bit_xor", a) if a.len() != 1 || !matches!(bit_width(&a[0], sources), Ok(None)) => None,
            (n, _) if crate::funcs::kind(n).is_some() => crate::funcs::kind(n).map(|k| if matches!(k, Kind::Int { .. }) { INT } else { k }),
            ("name_const", [_, x]) => of(x),
            ("count", _) => Some(INT),
            ("sum" | "avg", a) => Some(match a.last().and_then(|x| if reads_text(x, sources) { Some(FLOAT) } else { part(x) })? {
                k if k == FLOAT => FLOAT,
                k => dec(scale(&k) + if n == "avg" { crate::rare::div() } else { 0 }),
            }),
            ("min" | "max" | "any_value", a) => of(a.last()?),
            ("abs", [x]) => of_arg(x),
            (crate::eval::SCALE, [_, Expr::Lit(Lit::Num(d))]) => Some(dec(d.parse().ok()?)),
            ("coalesce" | "ifnull" | "greatest" | "least", a) => all(&a.iter().collect::<Vec<_>>()),
            ("if", [_, x, y]) => all(&[x, y]),
            ("nullif", [x, _]) => of(x),
            ("mod", [x, y]) => of(&Expr::Binary("mod".into(), Box::new(x.clone()), Box::new(y.clone()))),
            ("pow" | "power" | "exp" | "sqrt" | "ln" | "log" | "log2" | "log10" | "pi" | "rand", _) => Some(FLOAT),
            ("std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp", _) => Some(FLOAT),
            ("sign" | "field" | "find_in_set" | "regexp_like" | "regexp_instr", _) => Some(INT),
            ("unix_timestamp", [x]) => match (date_kind(x, sources), x) {
                (Some(Kind::DateTime { fsp }), _) if fsp > 0 => Some(Kind::Dec { precision: 11 + fsp, scale: fsp, unsigned: false }),
                (None, Expr::Lit(Lit::Str(t))) => t.rsplit_once('.').map(|(_, f)| f.len().min(6) as u8).filter(|f| *f > 0).map(|f| Kind::Dec { precision: 11 + f, scale: f, unsigned: false }),
                _ => None,
            },
            // (A BIGINT if that certainly holds it.)
            ("floor" | "ceil" | "ceiling", [x]) => of_arg(x).map(|k| match k {
                Kind::Dec { scale, .. } => if crate::commontype::whole_digits(x, sources) + u32::from(scale > 0) < 19 { INT } else { dec(0) },
                k => k,
            }),
            ("truncate", [x]) => of_arg(x),
            ("truncate", [x, d]) => match (of_arg(x)?, d) {
                (Kind::Dec { scale: s, .. }, Expr::Lit(Lit::Num(d))) => Some(dec(d.parse::<u8>().unwrap_or(0).min(s))),
                (Kind::Dec { .. }, Expr::Unary("-", _)) => Some(dec(0)),
                (k, _) => Some(k),
            },
            ("round", [x]) => of_arg(x).map(|k| if matches!(k, Kind::Dec { .. }) { dec(0) } else { k }),
            ("round", [x, d]) => match (of_arg(x)?, d) {
                (Kind::Dec { scale: s, .. }, Expr::Lit(Lit::Num(d))) => Some(dec(d.parse::<u8>().unwrap_or(0).min(s))),
                (Kind::Dec { .. }, Expr::Unary("-", _)) => Some(dec(0)),
                (k, _) => Some(k),
            },
            _ => None,
        },
        _ => None,
    }
}

/// One of several values, a text among them: then all are texts
/// (COALESCE(name, 0)).
fn or_text(e: &Expr, sources: &Sources) -> bool {
    let any = |mut es: &mut dyn Iterator<Item = &Expr>| Iterator::any(&mut es, |x| is_text(x, sources));
    match e {
        Expr::Func(n, a) if matches!(n.as_str(), "coalesce" | "ifnull") => any(&mut a.iter()),
        Expr::Func(n, a) if n == "if" => any(&mut a.iter().skip(1)),
        Expr::Case { arms, otherwise, .. } => any(&mut arms.iter().map(|(_, v)| v).chain(otherwise.as_deref())),
        _ => false,
    }
}

/// Is it, in any row, a text or bytes (no date)? SUM and AVG of it are DOUBLEs.
fn reads_text(e: &Expr, sources: &Sources) -> bool {
    let e = about::column(e);
    let of = |e: &Expr| reads_text(e, sources);
    match e {
        Expr::Lit(Lit::Str(_)) => true,
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Text { .. } | Kind::Bytes { .. })),
        Expr::Func(n, a) if n == "if" => a.iter().skip(1).any(of),
        Expr::Func(n, a) if matches!(n.as_str(), "ifnull" | "coalesce" | "min" | "max" | "any_value") => a.iter().any(of),
        Expr::Func(n, a) if n == "nullif" => a.first().is_some_and(of),
        Expr::Func(n, _) => !matches!(n.as_str(), "greatest" | "least") && crate::eval::OF_ARGS.contains(&n.as_str()) || n == "hex" || crate::funcs::bytes_kind(n).is_some(),
        Expr::Case { arms, otherwise, .. } => arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).any(of),
        Expr::Cast { ty, .. } => matches!(crate::eval::cast_kind(ty), None | Some(Kind::Bytes { .. })) && !ty.starts_with(about::VARIABLE),
        _ => false,
    }
}

/// Is it certainly a text (or a date, which is shown as one)?
pub(crate) fn is_text(e: &Expr, sources: &Sources) -> bool {
    let e = about::column(e);
    match e {
        Expr::Lit(Lit::Str(_)) => true,
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Text { .. } | Kind::Date | Kind::Time { .. } | Kind::DateTime { .. })),
        Expr::Func(n, a) if matches!(n.as_str(), "min" | "max" | "any_value" | "nullif") => a.first().is_some_and(|x| is_text(x, sources)),
        Expr::Func(n, a) if !matches!(n.as_str(), "greatest" | "least") && crate::eval::OF_ARGS.contains(&n.as_str()) && !matches!(n.as_str(), "coalesce" | "ifnull") => !a.is_empty(),
        e => whole::text_of_year(e, sources) || or_text(e, sources) || date_kind(e, sources).is_some(),
    }
}

fn as_text(v: &mut Value) {
    if matches!(v, Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_)) {
        *v = v.to_text().map_or(Value::Null, Value::Text);
    }
}

/// A computed decimal with the digits of its type: a quotient is worked out
/// with more, COALESCE(price, 0) with fewer. (What IF, CASE and ROUND give
/// keeps its own, as in MySQL.)
pub(crate) fn fit_scale(v: &mut Value, k: &Kind, e: &Expr) {
    let pad = !matches!(e, Expr::Case { .. } | Expr::Lit(_)) && !matches!(e, Expr::Func(n, _) if matches!(n.as_str(), "if" | "round" | "nullif"));
    if let Kind::Dec { scale, .. } = k {
        let s = match v {
            Value::Dec(_, s) => *s,
            Value::Big(n) => n.places(),
            Value::Int(_) | Value::UInt(_) => 0,
            _ => return,
        };
        if let Some(x) = if s >= *scale || pad { crate::value::with_places(v, *scale) } else { None } {
            *v = x;
        }
    }
}

/// Is the value JSON (MySQL's type of it)?
pub(crate) fn is_json(e: &Expr, sources: &Sources) -> bool {
    let e = about::column(e);
    let of = |e: &Expr| is_json(e, sources);
    // All of them, NULLs aside.
    let all = |es: &[&Expr]| es.iter().any(|e| of(e)) && es.iter().all(|e| of(e) || matches!(e, Expr::Lit(Lit::Null)));
    match e {
        Expr::Json { unquote, .. } => !unquote,
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).is_some_and(|(s, c)| sources[s].def.columns[c].kind == Kind::Json),
        Expr::Cast { ty, .. } => ty == "json",
        Expr::Case { arms, otherwise, .. } => all(&arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect::<Vec<_>>()),
        Expr::Func(n, a) => match (n.as_str(), a.as_slice()) {
            ("coalesce" | "ifnull", a) => all(&a.iter().collect::<Vec<_>>()),
            ("if", [_, x, y]) => all(&[x, y]),
            ("nullif", [x, _]) => of(x),
            ("min" | "max" | "any_value", a) => a.last().is_some_and(of),
            // (The proposed value of a column, in ON DUPLICATE KEY UPDATE.)
            ("values", [x]) => of(x),
            (jsonfn::AS_JSON | jsonfn::JSON_BOOL | jsonfn::JSON_DATE, _) => true,
            ("json_extract" | "json_set" | "json_insert" | "json_replace" | "json_remove" | "json_array_append" | "json_array_insert" | "json_object" | "json_array" | "json_merge" | "json_merge_preserve" | "json_merge_patch" | "json_search" | "json_keys" | "json_arrayagg" | "json_objectagg", _) => true,
            _ => false,
        },
        _ => false,
    }
}

/// Does MySQL call this true or false, not 1 or 0?
fn is_bool(e: &Expr) -> bool {
    match e {
        Expr::Lit(Lit::Bool(_)) | Expr::In { .. } | Expr::Between { .. } | Expr::Like { .. } | Expr::Is { .. } | Expr::Exists(_) | Expr::Unary("not", _) => true,
        Expr::Binary(o, ..) => matches!(o.as_str(), "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=" | "and" | "or" | "xor"),
        Expr::Func(n, _) => matches!(n.as_str(), "isnull" | "json_contains" | "json_contains_path" | "json_valid" | "json_overlaps" | jsonfn::MEMBER_OF | crate::parser::rows::ROWS),
        _ => false,
    }
}

/// `e` with its JSON made plain: a column's text becomes JSON where an
/// expression uses it as such, and what meets JSON (a comparison, a value
/// put into a document) says whether it is a truth value or a date.
fn as_json(e: Expr, sources: &Sources) -> Expr {
    let mut any = false;
    walk(&e, &mut |x| any |= matches!(x, Expr::Json { .. } | Expr::Col(..) | Expr::Cast { .. } | Expr::Func(..)) && (is_json(x, sources) || matches!(x, Expr::Func(n, _) if n.starts_with("json_") || n == jsonfn::MEMBER_OF)));
    if any { json_in(&as_conditions(&e, false, sources), sources) } else { e }
}

/// The members of the ENUM or SET column this is.
fn members_of(e: &Expr, sources: &Sources) -> Option<crate::value::Members> {
    if let Expr::Func(f, a) = e {
        if f == crate::eval::OF_MEMBERS {
            let set = matches!(a.get(1), Some(Expr::Lit(Lit::Str(k))) if k == "set");
            return Some(crate::value::Members { set, names: a.iter().skip(2).filter_map(|x| if let Expr::Lit(Lit::Str(m)) = x { Some(m.clone()) } else { None }).collect() });
        }
    }
    let Expr::Col(q, n) = about::column(e) else { return None };
    match &sources[locate(sources, q.as_deref(), n)?.0].def.columns[locate(sources, q.as_deref(), n)?.1].kind {
        Kind::Text { members, .. } => members.clone(),
        _ => None,
    }
}

/// Is it an ENUM or SET column, or an IF or CASE that may give one?
fn is_member(e: &Expr, sources: &Sources) -> bool {
    let of = |x: &Expr| is_member(x, sources);
    members_of(e, sources).is_some() || match e {
        Expr::Func(n, _) if n == whole::BOTH => true,
        Expr::Func(n, a) if n == "if" && a.len() == 3 => a[1..].iter().any(of),
        Expr::Case { arms, otherwise, .. } => arms.iter().any(|(_, v)| of(v)) || otherwise.as_deref().is_some_and(of),
        _ => false,
    }
}

/// An ENUM or SET as the number it stands for; anything else as it is.
fn by_number(e: &Expr, sources: &Sources) -> Expr {
    let on = |x: &Expr| by_number(x, sources);
    if let Some(x) = whole::by_itself(e, &on) {
        return x;
    }
    match e {
        // (IF and CASE ask the value they take for its number.)
        Expr::Func(n, a) if n == "if" && a.len() == 3 => return Expr::Func(n.clone(), vec![a[0].clone(), on(&a[1]), on(&a[2])]),
        Expr::Case { operand, arms, otherwise } => {
            return Expr::Case { operand: operand.clone(), arms: arms.iter().map(|(w, v)| (w.clone(), on(v))).collect(), otherwise: otherwise.as_ref().map(|v| Box::new(on(v))) };
        }
        _ => {}
    }
    let Some(m) = members_of(e, sources) else { return e.clone() };
    let name = if m.set { crate::eval::SET_NUMBER } else { crate::eval::ENUM_NUMBER };
    Expr::Func(name.into(), std::iter::once(e.clone()).chain(m.iter().map(|x| Expr::Lit(Lit::Str(x.clone())))).collect())
}

/// A value assigned to a column of this kind: an ENUM goes into a number as
/// its number, and X'41' as 65.
pub(crate) fn into_kind(e: &Expr, kind: &Kind, sources: &Sources) -> Expr {
    if hex_number(e, kind) {
        return Expr::Binary("+".into(), Box::new(e.clone()), Box::new(Expr::Lit(Lit::Num("0".into()))));
    }
    // (Not one of several: IF(g = 1, e, 'x') goes in as the text it is.)
    if members_of(e, sources).is_some() && matches!(kind, Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Bit { .. }) { by_number(e, sources) } else { e.clone() }
}

fn hex_number(e: &Expr, kind: &Kind) -> bool {
    crate::binfn::is_hex(e) && matches!(kind, Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year)
}

/// `e` with its ENUMs and SETs as numbers wherever a number is wanted: next
/// to one, in arithmetic, summed.
fn as_members(e: Expr, sources: &Sources) -> Expr {
    let mut any = false;
    let mut both = false;
    walk(&e, &mut |x| {
        any |= members_of(x, sources).is_some();
        both |= matches!(x, Expr::Func(n, _) if n == whole::BOTH);
    });
    let years = years::as_years(&e, sources);
    if both { whole::settled(&members_in(&years, sources)) } else if any { members_in(&years, sources) } else {
        match years {
            std::borrow::Cow::Borrowed(_) => e,
            std::borrow::Cow::Owned(changed) => changed,
        }
    }
}

fn members_in(e: &Expr, sources: &Sources) -> Expr {
    let on = |x: &Expr| members_in(x, sources);
    let bx = |x: &Expr| Box::new(on(x));
    let num = |x: &Expr| match x {
        x if members_of(x, sources).is_some() => by_number(x, sources),
        Expr::Func(n, _) if n == "if" || n == whole::BOTH => by_number(&on(x), sources),
        Expr::Case { .. } => by_number(&on(x), sources),
        x => on(x),
    };
    // Bit operations need a whole second. Leave the temporal NULLIF
    // visible to moment_number so rounding can carry into the next day.
    let integer = |x: &Expr| match x {
        Expr::Func(n, a) if n == whole::BOTH && matches!(&a[0], Expr::Func(f, _) if f == "nullif") => on(&a[0]),
        x => num(x),
    };
    let is_num = |x: &Expr| members_of(x, sources).is_none() && (num_kind(x, sources).is_some() || subkinds::is_number(x));
    // In a numeric range or mixed numeric list the temporal NULLIF
    // and every date it meets supply their own digits. Comparing one
    // side as text would reduce a day to its year.
    let temporal_nullif = |x: &Expr| matches!(x, Expr::Func(n, a) if n == whole::BOTH && matches!(&a[0], Expr::Func(f, _) if f == "nullif"));
    let digits = |x: &Expr| moment_number(num(x), sources, crate::dates::TIME_NUM);
    let mixed_member = |x: &Expr| {
        if !is_member(x, sources) || !whole::any(x) { return false; }
        let mut member = false;
        walk(x, &mut |v| member |= members_of(v, sources).is_some());
        member
    };
    match e {
        Expr::Binary(o, a, b) if matches!(o.as_str(), "|" | "&" | "^" | "<<" | ">>") => Expr::Binary(o.clone(), Box::new(integer(a)), Box::new(integer(b))),
        Expr::Unary("~", a) => Expr::Unary("~", Box::new(integer(a))),
        Expr::Binary(o, a, b) => {
            let wanted = match o.as_str() {
                "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=" => is_num(a) || is_num(b),
                _ => true,
            };
            if wanted { Expr::Binary(o.clone(), Box::new(num(a)), Box::new(num(b))) } else { Expr::Binary(o.clone(), bx(a), bx(b)) }
        }
        Expr::Unary(o, a) => Expr::Unary(o, Box::new(num(a))),
        Expr::In { e, list, not } if temporal_nullif(e) && list.iter().any(is_num) && list.iter().any(|x| date_kind(x, sources).is_some()) => {
            Expr::In { e: Box::new(digits(e)), list: list.iter().map(digits).collect(), not: *not }
        }
        Expr::Between { e, lo, hi, not } if [lo, hi].iter().any(|x| is_num(x))
            && [lo, hi].iter().any(|x| matches!(&***x, Expr::Func(n, a) if n == "nullif" && a.first().is_some_and(|v| members_of(v, sources).is_some()))) => {
            // Test NULLIF with the original label. Its result contributes
            // the member index in a numeric range.
            let bound = |x: &Expr| match x {
                Expr::Func(n, a) if n == "nullif" && a.len() == 2 && members_of(&a[0], sources).is_some() => {
                    let same = on(&Expr::Binary("=".into(), Box::new(a[0].clone()), Box::new(a[1].clone())));
                    Box::new(Expr::Func("if".into(), vec![same, Expr::Lit(Lit::Null), num(&a[0])]))
                }
                _ => bx(x),
            };
            Expr::Between { e: bx(e), lo: bound(lo), hi: bound(hi), not: *not }
        }
        Expr::Between { e, lo, hi, not } if is_num(e) && (temporal_nullif(lo) || temporal_nullif(hi)) => {
            Expr::Between { e: Box::new(digits(e)), lo: Box::new(digits(lo)), hi: Box::new(digits(hi)), not: *not }
        }
        // Against a numeric column an ENUM supplies its index even
        // when another list item has a text result. Keep one probe.
        Expr::In { e: x, list, not } if matches!(**x, Expr::Col(..)) && is_num(x)
            && list.iter().any(|v| members_of(v, sources).is_some()) => {
            Expr::In { e: bx(x), list: list.iter().map(num).collect(), not: *not }
        }
        // For a number against mixed branches, ask the selected value
        // for its number. A nonnumeric text still has to warn or fail.
        Expr::In { e: x, list, not } if matches!(**x, Expr::Lit(Lit::Num(_))) && list.iter().any(mixed_member)
            && !list.iter().any(|v| date_kind(v, sources).is_some() || is_json(v, sources)) => {
            let numeric = |v: &Expr| if mixed_member(v) {
                Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![digits(v)])
            } else { num(v) };
            Expr::In { e: bx(x), list: list.iter().map(numeric).collect(), not: *not }
        }
        // Splitting this list into equalities loses IN's choice across
        // the list. A date in an otherwise numeric list does not turn
        // the other comparison into a date comparison. Likewise JSON
        // must see the original branches, not the member indexes.
        Expr::In { e: x, list, not } if std::iter::once(x.as_ref()).chain(list).any(mixed_member)
            && std::iter::once(x.as_ref()).chain(list).any(|v| is_json(v, sources) || matches!(date_kind(v, sources), Some(Kind::Date | Kind::DateTime { .. }))) => {
            Expr::In { e: bx(x), list: list.iter().map(on).collect(), not: *not }
        }
        // Each of a list is compared by itself.
        Expr::In { e: x, list, not } if is_member(x, sources) && list.iter().any(is_num)
            && !(temporal_nullif(x) && list.iter().any(|v| whole::is_year(v, sources)) && !list.iter().any(|v| is_num(v) && !whole::is_year(v, sources)))
            || is_num(x) && list.iter().any(|v| is_member(v, sources) && (whole::any(x) || members_of(v, sources).is_none())) => {
            let mut parts = list.iter().map(|v| {
                // NULLIF exposes its printed value to text members and
                // its digits to numeric ones. Splitting the list must not
                // turn the former into a strict date equality.
                let probe = if temporal_nullif(x) && reads_text(v, sources) {
                    Box::new(Expr::Cast { e: x.clone(), ty: "char".into() })
                } else { x.clone() };
                on(&Expr::Binary("=".into(), probe, Box::new(v.clone())))
            });
            let first = parts.next().unwrap();
            let any = parts.fold(first, |a, b| Expr::Binary("or".into(), Box::new(a), Box::new(b)));
            if *not { Expr::Unary("not", Box::new(any)) } else { any }
        }
        Expr::In { e, list, not } => Expr::In { e: bx(e), list: list.iter().map(on).collect(), not: *not },
        Expr::Between { e, lo, hi, not } if is_num(e) || is_num(lo) && is_num(hi) => Expr::Between { e: Box::new(num(e)), lo: Box::new(num(lo)), hi: Box::new(num(hi)), not: *not },
        Expr::Between { e, lo, hi, not } => Expr::Between { e: bx(e), lo: bx(lo), hi: bx(hi), not: *not },
        Expr::Like { e, pat, not } => Expr::Like { e: bx(e), pat: bx(pat), not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: if *what == Lit::Null { bx(e) } else { Box::new(num(e)) }, what: what.clone(), not: *not },
        // (And of a CASE x WHEN y.)
        Expr::Case { operand: Some(x), arms, otherwise } if is_member(x, sources) && arms.iter().any(|(w, _)| is_num(w))
            // A date-valued NULLIF is a computed CASE operand. A
            // non-date WHEN value cannot become a field comparison.
            && !(temporal_nullif(x) && (matches!(date_kind(x, sources), Some(Kind::Date | Kind::DateTime { .. }))
                || arms.iter().any(|(w, _)| date_kind(w, sources).is_some())))
            || is_num(x) && arms.iter().any(|(w, _)| is_member(w, sources)) => Expr::Case {
            operand: None,
            arms: arms.iter().map(|(w, v)| (on(&Expr::Binary("=".into(), x.clone(), Box::new(w.clone()))), on(v))).collect(),
            otherwise: otherwise.as_ref().map(|v| bx(v)),
        },
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| bx(o)),
            arms: arms.iter().map(|(w, v)| (if operand.is_none() { num(w) } else { on(w) }, on(v))).collect(),
            otherwise: otherwise.as_ref().map(|v| bx(v)),
        },
        // (A whole number is read from the text of IF and CASE, not a DECIMAL.)
        Expr::Cast { e, ty } if (ty.starts_with("signed") || ty.starts_with("unsigned")) && members_of(e, sources).is_none() => Expr::Cast { e: bx(e), ty: ty.clone() },
        Expr::Cast { e, ty } => Expr::Cast { e: if matches!(crate::eval::cast_kind(ty), Some(Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. })) || ty.starts_with("signed") || ty.starts_with("unsigned") { Box::new(num(e)) } else { bx(e) }, ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: bx(e), path: path.clone(), unquote: *unquote },
        // NULLIF compares a numeric first argument with the member number.
        Expr::Func(n, a) if n == "nullif" && a.len() == 2 && is_num(&a[0]) && members_of(&a[1], sources).is_some() => {
            Expr::Func(n.clone(), vec![on(&a[0]), num(&a[1])])
        }
        // FIND_IN_SET of a SET's value: the member's place among the SET's
        // members, as MySQL (it was the place in the value: 'y' in 'x,y'
        // was 2, MySQL 3).
        Expr::Func(n, a) if n == "find_in_set" && a.len() == 2 && members_of(&a[1], sources).is_some_and(|m| m.set) => {
            let m = members_of(&a[1], sources).expect("a set");
            let all = Expr::Lit(Lit::Str(m.names.join(",")));
            Expr::Func("if".into(), vec![
                Expr::Binary(">".into(), Box::new(Expr::Func(n.clone(), vec![on(&a[0]), on(&a[1])])), Box::new(Expr::Lit(Lit::Num("0".into())))),
                Expr::Func(n.clone(), vec![on(&a[0]), all]),
                Expr::Func(n.clone(), vec![on(&a[0]), on(&a[1])]),
            ])
        }
        Expr::Func(n, a) => Expr::Func(
            n.clone(),
            a.iter()
                .enumerate()
                .map(|(i, x)| match n.as_str() {
                    "sum" | "avg" | "abs" | "round" | "floor" | "ceil" | "ceiling" | "mod" | "pow" | "power" | "exp" | "sqrt" | "ln" | "log" | "log2" | "log10" | "sign" | "std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp" => num(x),
                    "truncate" if i == 0 => num(x),
                    "if" if i == 0 => num(x),
                    crate::eval::ENUM_NUMBER | crate::eval::SET_NUMBER => x.clone(),
                    _ => on(x),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

// A numeric operand of a mixed JSON comparison. Binary strings and
// temporal values use their own comparison rules.
fn json_number(e: &Expr, sources: &Sources) -> bool {
    !crate::binfn::is_hex(e) && date_kind(e, sources).is_none()
        && !is_json(e, sources) && num_kind(e, sources).is_some()
}

fn json_in(e: &Expr, sources: &Sources) -> Expr {
    let wrap = |f: &str, e: Expr| Expr::Func(f.into(), vec![e]);
    let json = |e: &Expr| is_json(e, sources);
    let column = |e: &Expr| matches!(e, Expr::Col(..)) || matches!(e, Expr::Func(n, _) if n == "values");
    // An operand: a JSON column as JSON.
    let col = |e: &Expr| if column(e) && json(e) { wrap(jsonfn::AS_JSON, e.clone()) } else { json_in(e, sources) };
    // A value that becomes JSON.
    let val = |e: &Expr| {
        if is_bool(e) {
            wrap(jsonfn::JSON_BOOL, json_in(e, sources))
        } else if date_kind(e, sources).is_some() {
            wrap(jsonfn::JSON_DATE, json_in(e, sources))
        } else {
            col(e)
        }
    };
    let bx = |e: &Expr| Box::new(json_in(e, sources));
    let list = |es: &[&Expr]| es.iter().any(|e| json(e));
    // In numeric context a selected JSON arm is converted directly.
    // Converting it to text first loses strict error 3156.
    let text_arm = |v: &Expr| matches!(v, Expr::Lit(Lit::Str(_))) || matches!(v, Expr::Cast { ty, .. } if ty == "char");
    let numeric_read = |v: &Expr| text_arm(v) || json_number(v, sources);
    // A branch with a temporal or ENUM column has its own
    // comparison digits, even under the CHAR cast of the whole.
    let branch_json = |x: &Expr| params::result_arms(x).is_some_and(|arms| {
        arms.iter().any(|v| json(v)) && arms.iter().all(|v| {
            let raw = match v {
                Expr::Cast { e, ty } if ty == "char" => e.as_ref(),
                _ => *v,
            };
            date_kind(raw, sources).is_none() && members_of(raw, sources).is_none()
        })
    });
    let numeric_branch = |x: &Expr, comparison: bool| {
        let value = |v: &Expr| if json(v) { wrap(crate::eval::JSON_DOUBLE, col(v)) }
            else if comparison && text_arm(v) && STRICT_WRITE.get() { wrap(crate::eval::READ_AS_DOUBLE, col(v)) }
            else if date_kind(v, sources).is_some() { moment_number(col(v), sources, crate::dates::TIME_NUM) }
            else { col(v) };
        match x {
            Expr::Case { operand, arms, otherwise } if
                comparison && arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).any(numeric_read)
                    && arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).any(json)
                || arms.iter().any(|(_, v)| json(v)) && arms.iter().any(|(_, v)| date_kind(v, sources).is_some()) => Expr::Case {
                operand: operand.as_ref().map(|o| bx(o)),
                arms: arms.iter().map(|(w, v)| (col(w), value(v))).collect(),
                otherwise: otherwise.as_ref().map(|v| Box::new(value(v))),
            },
            Expr::Func(n, a) if n == "if" && a.len() == 3 && a[1..].iter().any(json) && (comparison && a[1..].iter().any(numeric_read)
                || a[1..].iter().any(|v| matches!(v, Expr::Func(f, _) if f == crate::eval::SET_NUMBER || f == crate::eval::ENUM_NUMBER))) =>
                Expr::Func(n.clone(), vec![col(&a[0]), value(&a[1]), value(&a[2])]),
            _ => json_in(x, sources),
        }
    };
    // One of several, not all JSON: JSON's text.
    let one = |all: bool, some: bool, x: &Expr| if all { col(x) } else if some { wrap(jsonfn::JSON_TEXT, col(x)) } else { json_in(x, sources) };
    match e {
        Expr::Binary(o, a, b) => {
            let (a, b) = match o.as_str() {
                "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=" if json(a) || json(b) => {
                    let operand = |x: &Expr| if whole::nullif_of_year(x, sources) {
                        Expr::Func("lpad".into(), vec![json_in(x, sources), Expr::Lit(Lit::Num("4".into())), Expr::Lit(Lit::Str("0".into()))])
                    } else { val(x) };
                    (operand(a), operand(b))
                }
                "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=" => {
                    // With text literals or numeric arms beside JSON,
                    // request the selected branch's number directly.
                    let read = |x, other| if json_number(other, sources) {
                        numeric_branch(x, true)
                    } else { col(x) };
                    (read(a, b), read(b, a))
                }
                _ => (col(a), col(b)),
            };
            Expr::Binary(o.clone(), Box::new(a), Box::new(b))
        }
        Expr::Unary(o, a) => Expr::Unary(o, Box::new(col(a))),
        // A document member requests JSON comparison throughout
        // the list. A mixed branch has a string result after rebinding.
        Expr::In { e, list: l, not } if !json(e) && branch_json(e) && l.iter().any(json) => {
            let probe = wrap(crate::eval::JSON_AS_STRING, col(e));
            Expr::In { e: Box::new(probe), list: l.iter().map(val).collect(), not: *not }
        }
        // A varying text before the first JSON document selects TIME
        // comparisons. A document first selects JSON comparisons instead.
        Expr::In { e, list: l, not } if matches!(date_kind(e, sources), Some(Kind::Time { .. }))
            && l.iter().any(json) && l.iter().find(|x| json(x) || !strict::constant(x)).is_some_and(|x| reads_text(x, sources))
            && l.iter().all(|x| reads_text(x, sources) || json(x)) => {
            Expr::In { e: bx(e), list: l.iter().map(col).collect(), not: *not }
        }
        Expr::In { e, list: l, not } if json(e) || list(&l.iter().collect::<Vec<_>>()) => Expr::In { e: Box::new(val(e)), list: l.iter().map(val).collect(), not: *not },
        Expr::In { e, list, not } if num_kind(e, sources).is_some() && date_kind(e, sources).is_none() && list.iter().any(|x| matches!(x, Expr::Func(n, _) if n == crate::eval::ENUM_NUMBER || n == crate::eval::SET_NUMBER)) =>
            Expr::In { e: bx(e), list: list.iter().map(|x| numeric_branch(x, false)).collect(), not: *not },
        Expr::In { e, list, not } if list.iter().all(|x| json_number(x, sources)) =>
            Expr::In { e: Box::new(numeric_branch(e, true)), list: list.iter().map(col).collect(), not: *not },
        Expr::In { e, list, not } if branch_json(e) && list.iter().any(|v| json_number(v, sources)) => {
            // Preserve the selected JSON value until a numeric member
            // actually requests its number. Earlier text may match.
            let mixed = match e.as_ref() {
                Expr::Case { operand, arms, otherwise } => Expr::Case {
                    operand: operand.as_ref().map(|x| bx(x)),
                    arms: arms.iter().map(|(w, v)| (col(w), col(v))).collect(),
                    otherwise: otherwise.as_ref().map(|v| Box::new(col(v))),
                },
                Expr::Func(n, a) => Expr::Func(n.clone(), a.iter().map(col).collect()),
                _ => unreachable!(),
            };
            let probe = wrap(crate::eval::JSON_IN_LIST, mixed);
            Expr::In { e: Box::new(probe), list: list.iter().map(col).collect(), not: *not }
        }
        // A JSON-valued coalescing function contributes its serialized
        // value in a numeric range. A quoted digit begins with a quote.
        Expr::Between { e, lo, hi, not } if json(e) && matches!(&**e, Expr::Func(n, _) if matches!(n.as_str(), "ifnull" | "coalesce"))
            && [lo, hi].iter().any(|x| strict::number(x, sources)) && !json(lo) && !json(hi) => {
            let value = wrap(crate::eval::READ_AS_DOUBLE, wrap(jsonfn::JSON_TEXT, col(e)));
            let bound = |x: &Expr| Box::new(moment_number(col(x), sources, crate::dates::TIME_NUM));
            Expr::Between { e: Box::new(value), lo: bound(lo), hi: bound(hi), not: *not }
        }
        Expr::Between { e, lo, hi, not } if json_number(lo, sources) && json_number(hi, sources)
            && (matches!(e.as_ref(), Expr::Case { .. }) || matches!(e.as_ref(), Expr::Func(n, _) if n == "if")) => {
            let value = if json(e) { wrap(crate::eval::JSON_DOUBLE, col(e)) } else { numeric_branch(e, true) };
            Expr::Between { e: Box::new(value), lo: bx(lo), hi: bx(hi), not: *not }
        }
        Expr::Between { e, lo, hi, not } if (json_number(lo, sources) || json_number(hi, sources))
            && date_kind(lo, sources).is_none() && date_kind(hi, sources).is_none() && branch_json(e) => {
            // BETWEEN takes the selected value as a number even if
            // a bound NULL left the whole expression typed as JSON.
            let value = if json(e) { wrap(crate::eval::JSON_DOUBLE, col(e)) } else { numeric_branch(e, true) };
            let value = Expr::Cast { e: Box::new(value), ty: "double".into() };
            let bound = |x: &Expr| if json(x) { Box::new(wrap(crate::eval::JSON_DOUBLE, col(x))) } else { bx(x) };
            Expr::Between { e: Box::new(value), lo: bound(lo), hi: bound(hi), not: *not }
        }
        Expr::Between { e, lo, hi, not } if json(e) && branch_json(e) && text_arm(lo) && text_arm(hi) =>
            Expr::Between { e: Box::new(wrap(jsonfn::JSON_TEXT, col(e))), lo: bx(lo), hi: bx(hi), not: *not },
        Expr::In { e, list, not } => Expr::In { e: bx(e), list: list.iter().map(|x| json_in(x, sources)).collect(), not: *not },
        Expr::Between { e, lo, hi, not } if date_kind(e, sources).is_some() && list(&[lo, hi])
            && [lo, hi].iter().any(|x| matches!(x.as_ref(), Expr::Func(n, a) if n == "greatest" && a.iter().any(json) && a.iter().any(|v| date_kind(v, sources).is_some()))) => {
            let bound = |x: &Expr| Box::new(if json(x) { wrap(jsonfn::JSON_TEXT, col(x)) } else { col(x) });
            Expr::Between { e: bx(e), lo: bound(lo), hi: bound(hi), not: *not }
        }
        Expr::Between { e, lo, hi, not } if num_kind(e, sources).is_some() && date_kind(e, sources).is_none()
            && !list(&[e, lo, hi]) && [lo, hi].iter().any(|x| date_kind(x, sources).is_some()) =>
            Expr::Between { e: bx(e), lo: Box::new(numeric_branch(lo, false)), hi: Box::new(numeric_branch(hi, false)), not: *not },
        Expr::Between { e, lo, hi, not } if list(&[e, lo, hi])
            && [e, lo, hi].iter().any(|x| date_kind(x, sources).is_some())
            && [e, lo, hi].iter().any(|x| !json(x) && num_kind(x, sources).is_some()) => {
            // A date, a number and a document compare by number. In a
            // strict write a document with no number is an error.
            let numeric = |x: &Expr| Box::new(if json(x) {
                wrap(crate::eval::JSON_DOUBLE, col(x))
            } else if matches!(date_kind(x, sources), Some(Kind::Time { .. })) {
                // The upper bound 10:11:12 is 101112, not 10.
                moment_number(col(x), sources, crate::dates::TIME_NUM)
            } else { col(x) });
            Expr::Between { e: numeric(e), lo: numeric(lo), hi: numeric(hi), not: *not }
        }
        Expr::Between { e, lo, hi, not } if list(&[e, lo, hi]) => Expr::Between { e: Box::new(val(e)), lo: Box::new(val(lo)), hi: Box::new(val(hi)), not: *not },
        Expr::Between { e, lo, hi, not } => Expr::Between { e: bx(e), lo: bx(lo), hi: bx(hi), not: *not },
        Expr::Like { e, pat, not } => Expr::Like { e: bx(e), pat: bx(pat), not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: Box::new(col(e)), what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => {
            let whole = json(e);
            let some = arms.iter().any(|(_, v)| json(v)) || otherwise.as_deref().is_some_and(json);
            let on = operand.as_ref().is_some_and(|o| json(o) || arms.iter().any(|(w, _)| json(w)));
            Expr::Case {
                operand: operand.as_ref().map(|o| Box::new(if on { val(o) } else { json_in(o, sources) })),
                arms: arms.iter().map(|(w, v)| (if on { val(w) } else { col(w) }, one(whole, some, v))).collect(),
                otherwise: otherwise.as_ref().map(|v| Box::new(one(whole, some, v))),
            }
        }
        Expr::Cast { e, ty } => Expr::Cast { e: Box::new(if ty == "json" { val(e) } else { col(e) }), ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: Box::new(col(e)), path: path.clone(), unquote: *unquote },
        Expr::Func(n, a) => {
            // Which arguments are values to put into a document.
            let value = |i: usize| match n.as_str() {
                "json_object" | "json_objectagg" => i % 2 == 1,
                "json_array" | "json_arrayagg" => true,
                "json_set" | "json_insert" | "json_replace" | "json_array_append" | "json_array_insert" => i > 0 && i.is_multiple_of(2),
                jsonfn::MEMBER_OF => i == 0,
                "nullif" => a.iter().any(json),
                _ => false,
            };
            let whole = json(e);
            let some = a.iter().skip(usize::from(n == "if")).any(json);
            let args = a.iter().enumerate().map(|(i, x)| match n.as_str() {
                _ if value(i) => val(x),
                "coalesce" | "ifnull" | "greatest" | "least" => one(whole, some, x),
                "if" if i > 0 => one(whole, some, x),
                _ if n.starts_with("json_") || matches!(n.as_str(), jsonfn::MEMBER_OF | crate::eval::JSON_DOUBLE) => col(x),
                "if" | "sum" | "avg" | "min" | "max" | "any_value" | "count" | "abs" | "round" | "floor" | "ceil" | "ceiling" => col(x),
                _ => json_in(x, sources),
            });
            Expr::Func(n.clone(), args.collect())
        }
        other => other.clone(),
    }
}

/// The ON conditions of a join, ready to be evaluated.
fn typed_ons(sources: &mut Sources, cat: &Catalog, s: &Session) -> Result<(), String> {
    let dated = |e: &Expr| typed(&moments::condition(e, sources, cat, s), sources, true);
    let ons = sources.iter().map(|x| Ok((x.on.as_ref().map(dated).transpose()?, x.groups.iter().map(|g| g.on.as_ref().map(dated).transpose()).collect::<Result<Vec<_>, _>>()?, x.narrow.iter().map(dated).collect::<Result<Vec<_>, _>>()?))).collect::<Result<Vec<_>, String>>()?;
    for (x, (on, groups, narrow)) in sources.list.iter_mut().zip(ons) {
        (x.on, x.narrow) = (on, narrow);
        x.groups.iter_mut().zip(groups).for_each(|(g, on)| g.on = on);
    }
    Ok(())
}

/// An expression of a write to `t`, ready to be evaluated.
pub(crate) fn for_table(e: &Expr, t: &Arc<TableDef>) -> Result<Expr, String> {
    to_write(e, &one_source(t))
}

/// As `typed`, of a value that is written. (Without its dates d + 0 stored
/// 2020 for 2020-01-02, and d = '2020-1-2' was 0.)
pub(crate) fn to_write(e: &Expr, sources: &Sources) -> Result<Expr, String> {
    if settled::sum(e, sources) {
        if crate::template::checking() {
            let full = to_write_fully(e, sources);
            assert!(full.as_ref() == Ok(e), "settled: {e:?}\n  written: {full:?}");
        }
        return Ok(e.clone());
    }
    to_write_fully(e, sources)
}

fn to_write_fully(e: &Expr, sources: &Sources) -> Result<Expr, String> {
    let e = whole::one_type(e, sources);
    as_dates(&as_numbers(as_json(as_members(e.into_owned(), sources), sources), sources), sources)
}

/// A generated column's expression with its dates made plain, if it has any, and
/// its FLOAT and ZEROFILL columns as texts where a function takes them so.
pub(crate) fn generated_value<'a>(e: &'a Expr, t: &TableDef) -> Result<std::borrow::Cow<'a, Expr>, String> {
    let none = Sources::default();
    let text_of_its_own = |x: &Expr| matches!(x, Expr::Col(_, n) if t.column(n).is_some_and(|c| t.columns[c].shown.zeros > 0 || matches!(t.columns[c].kind, Kind::Float { .. })));
    let mut any = false;
    walk(e, &mut |x| any |= match x {
        Expr::Col(_, n) => t.column(n).is_some_and(|c| matches!(t.columns[c].kind, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. })),
        Expr::Func(_, a) if a.iter().any(text_of_its_own) => true,
        Expr::Cast { e, .. } if text_of_its_own(e) => true,
        x => crate::binfn::is_hex(x) || date_kind(x, &none).is_some(),
    });
    Ok(if any { std::borrow::Cow::Owned(ready(e, &one_source(&Arc::new(t.clone())), DateUse::Generated)?) } else { std::borrow::Cow::Borrowed(e) })
}

/// The value of generated column `c` of `t` in a row with the values
/// `vals`: its texts compare as when it was made, whatever the collation of
/// the connection. (`row` and `ignore` as in `adjust::generated`.)
pub(crate) fn generate(e: &Expr, c: &crate::catalog::ColDef, t: &TableDef, vals: &[Value], (row, w): (usize, crate::eval::Writes), ctx: &mut Ctx) -> Result<Value, String> {
    let _usual = crate::rare::Digits::usual();
    let mut texts = false;
    walk(e, &mut |x| texts |= matches!(x, Expr::Binary(..) | Expr::In { .. } | Expr::Between { .. } | Expr::Like { .. } | Expr::Case { .. } | Expr::Func(..)));
    let before = texts.then(|| std::mem::replace(&mut ctx.modes, modes_for(&one_source(&Arc::new(t.clone())))));
    let look = |_: Option<&str>, n: &str| t.column(n).map(|i| vals[i].clone());
    let v = generated_value(e, t).and_then(|e| eval(&e, &look, ctx)).map_err(|e| {
        // A delayed invalid date bound is encountered when the row
        // is written, even though the expression belongs to the table.
        let e = if STRICT_WRITE.get() && (e.starts_with("Incorrect DATE value:") || e.starts_with("Incorrect DATETIME value:")) {
            format!("{} at row {}", e, row)
        } else { e };
        crate::value::generated_error(&c.name, e)
    });
    if let Some(m) = before {
        ctx.modes = m;
    }
    crate::adjust::generated(v?, c, row, w, ctx).map_err(|err| match copied_varying(e_col(e).and_then(|n| t.column(n)).map(|i| &t.columns[i].kind), &c.kind) {
        // (MySQL copies a VARCHAR column into a VARCHAR of the same set, or
        // a VARBINARY into a VARBINARY, field to field: too long, that is
        // 1265 and not 1406, strictly too.)
        true => err.replacen("Data too long for column", "Data truncated for column", 1),
        false => err,
    })
}

/// The column `e` names, if it is no more than that, `(s)` too.
fn e_col(e: &Expr) -> Option<&str> {
    match e {
        Expr::Col(_, n) => Some(n),
        _ => None,
    }
}

/// From a VARCHAR to a VARCHAR of the same character set, or from a
/// VARBINARY to a VARBINARY: MySQL's field to field copy.
fn copied_varying(from: Option<&Kind>, to: &Kind) -> bool {
    let Some(from) = from else { return false };
    let (a, b) = (crate::value::type_name(from), crate::value::type_name(to));
    match (from, to) {
        (Kind::Text { cs: x, members: None, .. }, Kind::Text { cs: y, members: None, .. }) => x == y && a.starts_with("varchar") && b.starts_with("varchar"),
        (Kind::Bytes { .. }, Kind::Bytes { .. }) => a.starts_with("varbinary") && b.starts_with("varbinary"),
        _ => false,
    }
}

/// A CHECK's condition ready to be asked of a row of `t`, and the
/// collations it compares under.
pub(crate) fn for_check(e: &Expr, t: &Arc<TableDef>) -> Result<(Expr, crate::eval::Modes), String> {
    let sources = one_source(t);
    Ok((typed_for(e, &sources, true, DateUse::Check)?, modes_for(&sources)))
}

/// A value of INSERT ... VALUES for a column of this kind, ready to be
/// evaluated.
pub(crate) fn for_values<'a>(e: &'a Expr, kind: &Kind, s: &Session) -> Result<std::borrow::Cow<'a, Expr>, String> {
    if matches!(e, Expr::Lit(_)) && !hex_number(e, kind) {
        return Ok(std::borrow::Cow::Borrowed(e));
    }
    let none = Sources::default();
    to_write(&into_kind(&with_session(e, s), kind, &none), &none).map(std::borrow::Cow::Owned)
}

fn one_source(t: &Arc<TableDef>) -> Sources {
    let (db, short) = t.name.split_once('.').unwrap_or(("", &t.name));
    let src = Source { def: t.clone(), hints: unrestricted(t), binding: short.to_ascii_lowercase(), db: db.into(), short: short.into(), left: false, on: None, groups: Vec::new(), outer: false, narrow: Vec::new(), using: Vec::new(), need: None, cover: None, policy: None };
    Sources { list: vec![src], found: Vec::new().into(), calm: false.into() }
}

/// An expression with its dates and its JSON made plain.
fn typed(e: &Expr, sources: &Sources, condition: bool) -> Result<Expr, String> {
    typed_for(e, sources, condition, DateUse::Expression)
}

fn typed_for(e: &Expr, sources: &Sources, condition: bool, usage: DateUse) -> Result<Expr, String> {
    if settled::settled(e, sources, condition) {
        if crate::template::checking() {
            let full = typed_fully(e, sources, condition, usage);
            assert!(full.as_ref() == Ok(e), "settled: {e:?}\n  passes: {full:?}");
        }
        return Ok(e.clone());
    }
    typed_fully(e, sources, condition, usage)
}

fn typed_fully(e: &Expr, sources: &Sources, condition: bool, usage: DateUse) -> Result<Expr, String> {
    // Keep the guard for unresolved clock and timestamp combinations.
    let mut unstable = false;
    walk(e, &mut |x| {
        if let Expr::Binary(op, a, b) = x {
            let literal = |v: &Expr| matches!(v, Expr::Lit(Lit::Str(_)));
            unstable |= matches!(op.as_str(), "<" | "<=" | ">" | ">=")
                && (literal(b) && whole::unstable_comparison(a, sources) || literal(a) && whole::unstable_comparison(b, sources));
        }
    });
    if unstable {
        return Err("CASE mixing BIT with a temporal constant is not supported yet in such a comparison".into());
    }
    // (WHERE j: is the document other than 0?)
    let mut json = false;
    if condition {
        walk(e, &mut |x| json |= is_json(x, sources));
    }
    let e = &*whole::one_type(e, sources);
    let e = if json { as_conditions(&by_number(e, sources), true, sources) } else if condition { by_number(e, sources) } else { e.clone() };
    let e = bits_of(e, sources)?;
    // (WHERE tm: a condition is a number that is not 0.)
    let e = if condition { moment_number(e, sources, crate::dates::TIME_NUM) } else { e };
    let e = as_numbers(as_json(as_members(e, sources), sources), sources);
    let e = if condition && STRICT_WRITE.get() { strict::truth(e, sources) } else { e };
    Ok(texts_compared(&ready(&e, sources, usage)?, sources))
}

/// Digits, perhaps with a point. (Beside an INT or DECIMAL column MySQL makes
/// such a constant one of the column's type, however long it is.)
fn plain_number(t: &str) -> bool {
    let (whole, part) = t.split_once('.').unwrap_or((t, "0"));
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit());
    t.len() <= 60 && digits(whole) && digits(part)
}

/// A text compared with a number is read as a DOUBLE, and a text column
/// compared with a date as a date: MySQL says 1292 of one that is none
/// (WHERE s = 0, s IN (1, 2), s < NOW()), and a strict write fails with it.
/// The value stays as it is.
fn texts_compared(e: &Expr, sources: &Sources) -> Expr {
    let mut any = false;
    walk(e, &mut |x| any |= matches!(x, Expr::Binary(o, ..) if matches!(o.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>")) || matches!(x, Expr::In { .. } | Expr::Between { .. }) || matches!(x, Expr::Func(n, _) if n == crate::dates::FIT));
    if !any {
        return e.clone();
    }
    let column_text = |x: &Expr| matches!(x, Expr::Col(q, n) if !n.starts_with('@') && locate(sources, q.as_deref(), n).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Text { members: None, .. } | Kind::Bytes { .. })));
    // (MySQL says nothing of id = USER() when id is a key; nadb does.)
    let text = |x: &Expr| column_text(x) || matches!(x, Expr::Lit(Lit::Str(_))) || !crate::binfn::is_hex(x) && !is_json(x, sources) && matches!(made_kind(x, sources), Some(Kind::Text { members: None, .. }));
    let number = |x: &Expr| !matches!(x, Expr::Lit(Lit::Null)) && !crate::binfn::is_hex(x) && date_kind(x, sources).is_none() && num_kind(x, sources).is_some();
    let dated = |x: &Expr| date_kind(x, sources).is_some_and(|k| matches!(k, Kind::Date | Kind::DateTime { .. }));
    let on = |x: &Expr| texts_compared(x, sources);
    // (The side that is a text, against what it is compared with.)
    let numeric = |x: &Expr| matches!(x, Expr::Col(q, n) if !n.starts_with('@') && locate(sources, q.as_deref(), n).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Int { .. } | Kind::Dec { .. })));
    let read = |x: &Expr, others: &[&Expr]| {
        // (id = '5' is id = 5: with the number a key of id is found.)
        if let Expr::Lit(Lit::Str(t)) = x {
            if others.iter().all(|o| numeric(o)) && plain_number(t) {
                return Expr::Lit(Lit::Num(t.clone()));
            }
        }
        let x2 = on(x);
        if !strict::silent(x, sources) && (text(x) || STRICT_WRITE.get() && strict::text(x, sources) && !others.iter().any(|o| strict::year_bound(x, o, sources)))
            && others.iter().any(|o| number(o) || STRICT_WRITE.get() && strict::number(o, sources)) {
            // (A constant says it once for the statement, not once a row.)
            let mut fixed = true;
            walk(x, &mut |y| fixed &= !matches!(y, Expr::Col(..) | Expr::Subquery(_) | Expr::Star));
            Expr::Func(crate::eval::READ_AS_DOUBLE.into(), if fixed { vec![x2, Expr::Lit(Lit::Bool(true))] } else { vec![x2] })
        } else if column_text(x) && others.iter().any(|o| dated(o)) {
            Expr::Func(crate::eval::READ_AS_MOMENT.into(), vec![x2])
        } else {
            x2
        }
    };
    match e {
        Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>") => Expr::Binary(o.clone(), Box::new(read(a, &[b])), Box::new(read(b, &[a]))),
        Expr::In { e: x, list, not } => {
            let all: Vec<&Expr> = list.iter().collect();
            // A leading temporal equality can finish before a later
            // numeric member asks a computed text for a number.
            let first = if STRICT_WRITE.get() && !column_text(x) && strict::text(x, sources) && all.iter().any(|v| dated(v))
                && all.iter().any(|v| strict::number(v, sources)) {
                Expr::Func(crate::eval::READ_IN_LIST.into(), vec![on(x)])
            } else { read(x, &all) };
            Expr::In { e: Box::new(first), list: list.iter().map(|l| read(l, &[x])).collect(), not: *not }
        }
        Expr::Between { e: x, lo, hi, not } => Expr::Between { e: Box::new(read(x, &[lo, hi])), lo: Box::new(read(lo, &[x])), hi: Box::new(read(hi, &[x])), not: *not },
        // A text column that as_dates made a date of (s < NOW()).
        Expr::Func(n, a) if n == crate::dates::FIT && a.first().is_some_and(column_text) => {
            let mut a = a.clone();
            a[0] = Expr::Func(crate::eval::READ_AS_MOMENT.into(), vec![a[0].clone()]);
            Expr::Func(n.clone(), a)
        }
        e => crate::commontype::children(e, &on),
    }
}

/// How many bytes a BIT_AND of this gives, if it is a binary string (a
/// literal, 0x0F, is a number).
fn bit_width(e: &Expr, sources: &Sources) -> Result<Option<usize>, String> {
    match e {
        Expr::Col(q, n) if !n.starts_with('@') => match locate(sources, q.as_deref(), n).map(|(s, c)| &sources[s].def.columns[c].kind) {
            Some(Kind::Bytes { max, .. }) => match max {
                Some(n) if *n <= 511 => Ok(Some(*n as usize)),
                _ => Err("Aggregate bitwise functions cannot accept arguments longer than 511 bytes; consider using the SUBSTRING() function".into()),
            },
            _ => Ok(None),
        },
        Expr::Lit(_) => Ok(None),
        _ => {
            let bytes = matches!(made_kind(e, sources), Some(Kind::Bytes { .. }));
            if bytes { Err("BIT_AND, BIT_OR and BIT_XOR of a computed binary string are not supported yet".into()) } else { Ok(None) }
        }
    }
}

/// BIT_AND, BIT_OR and BIT_XOR of a binary column with its length as a
/// second argument: that long is their answer for no rows.
fn bits_of(e: Expr, sources: &Sources) -> Result<Expr, String> {
    let is = |n: &str| matches!(n, "bit_and" | "bit_or" | "bit_xor");
    let (mut any, mut why) = (false, None);
    walk(&e, &mut |x| {
        if let Expr::Func(n, a) = x {
            if is(n) && a.len() == 1 {
                match bit_width(&a[0], sources) {
                    Ok(w) => any |= w.is_some(),
                    Err(e) => why = Some(e),
                }
            }
        }
    });
    if let Some(e) = why {
        return Err(e);
    }
    if !any {
        return Ok(e);
    }
    Ok(map_funcs(&e, &|n, a| {
        let w = if is(n) && a.len() == 1 { bit_width(&a[0], sources).ok()?? } else { return None };
        Some(Expr::Func(n.into(), vec![a[0].clone(), Expr::Lit(Lit::Num(w.to_string()))]))
    }))
}

/// GROUPING(a, b) in a row that rolls up the last `rolled` keys: a bit for
/// each argument that is rolled up, the first the highest.
fn grouping_as(e: &Expr, by: &[Expr], rolled: usize) -> Expr {
    map_funcs(e, &|n, a| {
        (n == "grouping").then(|| {
            let of = |x: &Expr| u64::from(by.iter().position(|g| g == x).is_some_and(|i| i >= by.len() - rolled));
            Expr::Lit(Lit::Num(a.iter().fold(0, |n, x| n << 1 | of(x)).to_string()))
        })
    })
}

thread_local! {
    /// The column whose comparison with a text that is no date failed: a
    /// write names it in its error (exec::compared_in_write).
    pub(crate) static COMPARED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Reading rows for an INSERT ... SELECT.
    pub(crate) static INSERT_SELECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A strict write is running: there what is only a warning in a query
    /// (a text that is no date, in a list or a range) is an error too.
    pub(crate) static STRICT_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `e`, the error of comparing column `x` with a text that is no date.
fn compared_with(x: &Expr, e: String) -> String {
    if let Expr::Col(_, n) = x {
        COMPARED.with(|c| *c.borrow_mut() = Some(n.clone()));
    }
    e
}

/// What is compared with a date is compared as one: a constant becomes the
/// date's own text ('2026-1-5', '2026-01-05T10:00', 20260105), so that an
/// index still serves it; anything else is converted row by row.
fn as_dates(e: &Expr, sources: &Sources) -> Result<Expr, String> {
    ready(e, sources, DateUse::Expression)
}

fn ready(e: &Expr, sources: &Sources, usage: DateUse) -> Result<Expr, String> {
    // (Before a number or 0x05 becomes a time: the mark of both_ends.)
    // (A bound number beyond the times is CAST('8400000' AS TIME) here.)
    let beyond = |x: &Expr| matches!(x, Expr::Cast { e, ty } if ty.starts_with("time(") && matches!(&**e, Expr::Lit(Lit::Str(s)) if crate::dates::store_time(&Value::Text(s.clone()), 6).is_err()));
    let number = |x: &Expr| crate::binfn::is_hex(x) || beyond(x) || num_kind(x, sources).is_some() && date_kind(x, sources).is_none();
    let mixed = |x: &Expr| matches!(x, Expr::Between { e, lo, hi, .. } if (number(lo) || number(hi)) && matches!(date_kind(e, sources), Some(Kind::Time { .. }))
        && [lo, hi].iter().any(|x| !matches!(&***x, Expr::Lit(l) if !matches!(l, Lit::Null))));
    let mut any = false;
    walk(e, &mut |x| any |= mixed(x));
    let marked = any.then(|| map_all(e, &|x| mixed(x).then(|| Expr::Func(crate::eval::BOTH_ENDS.into(), vec![x.clone()]))));
    dates_in(marked.as_ref().unwrap_or(e), sources, usage).map(subkinds::bare).map(|e| both_ends(e, sources))
}

/// Marks each BETWEEN that compares a TIME with another type, if an end can be
/// NULL (eval::BOTH_ENDS).
fn both_ends(e: Expr, sources: &Sources) -> Expr {
    let mut any = false;
    walk(&e, &mut |x| any |= matches!(x, Expr::Between { .. }));
    if !any {
        return e;
    }
    let value = |x: &Expr| matches!(x, Expr::Lit(l) if !matches!(l, Lit::Null));
    map_all(&e, &|x| {
        let Expr::Between { e, lo, hi, .. } = x else { return None };
        let all = [e.as_ref(), lo.as_ref(), hi.as_ref()];
        let time = |x: &Expr| matches!(date_kind(x, sources), Some(Kind::Time { .. })) && !matches!(x, Expr::Func(n, _) if n == crate::dates::TIME_US);
        let other = |x: &Expr| !matches!(x, Expr::Lit(Lit::Null)) && !matches!(date_kind(x, sources), Some(Kind::Time { .. }));
        (all.into_iter().any(time) && all.into_iter().any(other) && !(value(lo) && value(hi))).then(|| Expr::Func(crate::eval::BOTH_ENDS.into(), vec![x.clone()]))
    })
}

fn number_of(e: Expr, k: &Kind, how: &str) -> Expr {
    let digits = if let Kind::DateTime { fsp } | Kind::Time { fsp } = k { Some(Expr::Lit(Lit::Num(fsp.to_string()))) } else { None };
    Expr::Func(how.into(), std::iter::once(e).chain(digits).collect())
}

/// The same of what is a date or time as a whole, for CAST and the windows:
/// there MySQL has made it a value of its type before.
pub(crate) fn number_of_moment(e: Expr, sources: &Sources, how: &str) -> Expr {
    match date_kind(&e, sources) {
        Some(k) => number_of(e, &k, how),
        None => e,
    }
}

/// A date or time as the number `how` (TIME_NUM, TIME_WHOLE) makes of it. (Of
/// an IF or CASE each branch by its own type, as MySQL: IF(a, d, dt) + 0 is
/// 20240101 for the DATE, though as a text it has a time.)
pub(crate) fn moment_number(e: Expr, sources: &Sources, how: &str) -> Expr {
    let on = |x: Expr| moment_number(x, sources, how);
    let e = match e {
        // (As dates_in left a branch: a DATE made a DATETIME.)
        Expr::Func(n, mut a) if n == crate::dates::FIT && a.first().is_some_and(|x| date_kind(x, sources).is_some()) => a.swap_remove(0),
        e => e,
    };
    // The calendar maximum for a failed conversion has five year
    // digits. It cannot be parsed back as a stored four-digit DATE.
    if matches!(&e, Expr::Func(n, _) if matches!(n.as_str(), crate::dates::LEAST_DAY | crate::dates::GREATEST_DAY)) {
        let digits = Expr::Func("replace".into(), vec![e, Expr::Lit(Lit::Str("-".into())), Expr::Lit(Lit::Str(String::new()))]);
        return Expr::Cast { e: Box::new(digits), ty: "unsigned".into() };
    }
    if calendar_extremum(&e) {
        return Expr::Func(how.into(), vec![e]);
    }
    // In a numeric context LEAST and GREATEST compare the digits
    // of a clock with the unsigned value of a hex literal. Their
    // displayed result still compares the original byte strings.
    if let Expr::Func(n, args) = &e {
        // The numeric value of a fractional zero datetime includes
        // its fraction, even though the displayed year is zero.
        if matches!(n.as_str(), "least" | "greatest") && fractional_extremum(args, sources) {
            return Expr::Func(how.into(), vec![e]);
        }
        if matches!(n.as_str(), "least" | "greatest") && args.iter().any(crate::binfn::is_hex)
            && args.iter().any(|x| matches!(date_kind(x, sources), Some(Kind::Time { .. })))
            && args.iter().all(|x| crate::binfn::is_hex(x) || matches!(date_kind(x, sources), Some(Kind::Time { .. })))
        {
            return Expr::Func(n.clone(), args.iter().map(|x| if crate::binfn::is_hex(x) {
                Expr::Binary("+".into(), Box::new(x.clone()), Box::new(Expr::Lit(Lit::Num("0".into()))))
            } else { on(x.clone()) }).collect());
        }
    }
    // (NULLIF(d, x) is a text, and as a number that of d.)
    let kind = match &e {
        Expr::Func(n, _) if n == "if" => None,
        Expr::Case { .. } => None,
        Expr::Func(n, a) if n == "nullif" => a.first().and_then(|x| date_kind(x, sources)),
        e => date_kind(e, sources),
    };
    // (MySQL takes that of a subquery for a DECIMAL, which rounds as such.)
    let how = if matches!(&e, Expr::Func(n, _) if n == subkinds::OF_QUERY) { crate::dates::TIME_NUM } else { how };
    match (kind, e) {
        (Some(k), e) => {
            let double = matches!(&e, Expr::Func(n, _) if n == "nullif");
            let x = number_of(e, &k, how);
            if double { Expr::Cast { e: Box::new(x), ty: "double".into() } } else { x }
        }
        (_, Expr::Func(n, mut a)) if n == "if" && a.len() == 3 => {
            let rest = a.split_off(1);
            a.extend(rest.into_iter().map(on));
            Expr::Func(n, a)
        }
        (_, Expr::Case { operand, arms, otherwise }) => Expr::Case { operand, arms: arms.into_iter().map(|(w, v)| (w, on(v))).collect(), otherwise: otherwise.map(|x| Box::new(on(*x))) },
        (_, e) => e,
    }
}

// In a date comparison a hex literal supplies its bytes as text. A
// constant IF of text literals must also be checked before the first row.
// Keep the expression intact if it can read a row or produce a warning.
fn date_literal(e: Expr) -> Expr {
    // A mixed collation can mark the first operand as binary. The
    // comparison reads a date in either operand order.
    let literal = match &e {
        Expr::Func(n, a) if n == crate::eval::OF_COLLATION && a.len() == 2 => &a[0],
        _ => &e,
    };
    match literal {
        Expr::Lit(l) if crate::binfn::is_hex(literal) => Expr::Lit(Lit::Str(lit_value(l).to_text().unwrap_or_default())),
        Expr::Func(n, a) if n == "if" => {
            if let [Expr::Lit(test @ (Lit::Bool(_) | Lit::Num(_) | Lit::Null)), yes, no] = &a[..] {
                let text = |x: &Expr| matches!(x, Expr::Lit(Lit::Str(_) | Lit::Null));
                if text(yes) && text(no) && !crate::binfn::is_hex(&a[0]) {
                    return if crate::eval::truth(&lit_value(test)) == Some(true) { yes.clone() } else { no.clone() };
                }
            }
            e
        }
        _ => e,
    }
}

// Calendar extrema keep their numeric value after conversion of the
// arguments. This includes a fractional time on the zero date.
fn calendar_extremum(e: &Expr) -> bool {
    matches!(e, Expr::Func(n, _) if matches!(n.as_str(), crate::dates::LEAST_DAY | crate::dates::GREATEST_DAY))
        || matches!(e, Expr::Func(n, a) if matches!(n.as_str(), "least" | "greatest")
            && a.iter().any(|x| matches!(x, Expr::Lit(Lit::Str(t)) if t.starts_with("0000-00-00 00:00:00."))))
}

fn fractional_extremum(args: &[Expr], sources: &Sources) -> bool {
    let stamp = |x: &Expr| matches!(date_kind(x, sources), Some(Kind::DateTime { .. }));
    args.iter().any(stamp) && args.iter().all(|x| stamp(x) || matches!(x, Expr::Lit(Lit::Num(_) | Lit::Null)))
        && args.iter().any(|x| matches!(x, Expr::Lit(Lit::Num(n)) if crate::dates::fractional_moment(n).is_some()))
}

#[derive(Clone, Copy, PartialEq)]
enum DateUse { Expression, Generated, Check, WriteFilter }

// A calendar field compared with a conditional temporal column and
// number reads the chosen arm as a date. In a write filter the same
// conditional supplies text, including the original spelling of a TIME.
fn calendar_choice(field: &Expr, choice: &Expr, sources: &Sources, usage: DateUse, first: bool) -> Option<Expr> {
    if !matches!(field, Expr::Col(..)) { return None; }
    let kind = date_kind(field, sources)?;
    let precision = match kind {
        Kind::Date => Lit::Null,
        Kind::DateTime { fsp } => Lit::Num(fsp.to_string()),
        _ => return None,
    };
    fn value(x: &Expr) -> &Expr {
        if let Expr::Cast { e, ty } = x {
            if ty == "char" { return e; }
        }
        x
    }
    let (x, y) = match choice {
        Expr::Func(n, a) if n == "if" && a.len() == 3 => (&a[1], &a[2]),
        Expr::Case { arms, otherwise: Some(y), .. } if arms.len() == 1 => (&arms[0].1, y.as_ref()),
        _ => return None,
    };
    let (field_arm, number) = match (value(x), value(y)) {
        (a @ Expr::Col(..), Expr::Lit(Lit::Num(n))) | (Expr::Lit(Lit::Num(n)), a @ Expr::Col(..)) => (a, n),
        _ => return None,
    };
    let clock = matches!(date_kind(field_arm, sources)?, Kind::Time { .. });
    let write = usage == DateUse::WriteFilter;
    let mut result = choice.clone();
    let convert = |a: &mut Expr| {
        if matches!(value(a), Expr::Col(..)) {
            if clock && !write {
                *a = Expr::Func(crate::dates::TIME_TODAY.into(), vec![field_arm.clone()]);
            }
        } else if write {
            // Compact date text consumes year and month first. In a
            // five-digit value, only the day lacks a leading zero.
            let mut text = number.clone();
            if text.len() == 5 && text.bytes().all(|b| b.is_ascii_digit()) {
                text.insert(4, '0');
            }
            *a = Expr::Lit(Lit::Str(text));
        } else {
            let d = if number == "0" { crate::dates::comparison_date(number, &kind) }
                else { crate::dates::list_date(number, &kind, false) };
            *a = Expr::Lit(d.map_or(Lit::Null, Lit::Str));
        }
    };
    match &mut result {
        Expr::Func(_, a) => { convert(&mut a[1]); convert(&mut a[2]); }
        Expr::Case { arms, otherwise: Some(y), .. } => { convert(&mut arms[0].1); convert(y); }
        _ => unreachable!(),
    }
    let policy = if write { Lit::Str(crate::dates::CHOICE_WRITE.into()) }
        else { Lit::Str(crate::dates::CHOICE_READ.into()) };
    let mut args = vec![result, Expr::Lit(precision), Expr::Lit(policy)];
    // A NULL on the left suppresses conversion of the other operand.
    if first && write { args.push(field.clone()); }
    Some(Expr::Func(crate::dates::FIT.into(), args))
}

fn dates_in(e: &Expr, sources: &Sources, usage: DateUse) -> Result<Expr, String> {
    let generated = usage == DateUse::Generated;
    let kind = |e: &Expr| date_kind(e, sources).filter(|k| !matches!(k, Kind::Time { .. }));
    // `strict`: a text that is no date is an error (=, <, ...); elsewhere,
    // and as a number, it is the zero date.
    let convert = |e: Expr, k: &Kind, strict: bool, other: Option<&Expr>| -> Result<Expr, String> {
        let fsp = if let Kind::DateTime { fsp } = k { Some(*fsp) } else { None };
        let e = if strict { date_literal(e) } else { e };
        match &e {
            Expr::Lit(Lit::Null) => Ok(e),
            Expr::Lit(Lit::Str(t) | Lit::Num(t)) => match crate::dates::fit(&Value::Text(t.clone()), fsp).filter(|d| !strict || crate::rare::zero_dates() && t.len() >= 6 || !d.starts_with("0000-00-00") || matches!(e, Expr::Lit(Lit::Num(_)))) {
                Some(t) => Ok(Expr::Lit(Lit::Str(t))),
                None if !strict || matches!(e, Expr::Lit(Lit::Num(_))) => Ok(Expr::Lit(Lit::Str(crate::dates::zero_date(fsp)))),
                None => Err(format!("Incorrect {} value: '{}'", if fsp.is_some() { "DATETIME" } else { "DATE" }, t)),
            },
            _ if kind(&e).as_ref() == Some(k) => Ok(e),
            _ => {
                let (mut as_clock, mut zero) = (false, Lit::Bool(true));
                let mut mixed_day = false;
                if let Expr::Func(n, a) = &e {
                    let clock = |x: &Expr| matches!(date_kind(x, sources), Some(Kind::Time { .. }));
                    let year = |x: &Expr| whole::is_year(x, sources) || matches!(x, Expr::Func(f, a) if f == "lpad" && a.first().is_some_and(|v| whole::is_year(v, sources)));
                    if n == "if" {
                        // A mixed numeric and text IF is compared as a
                        // string. An invalid day becomes the zero date.
                        let parts = a.get(1..).unwrap_or_default();
                        let number = |x: &Expr| matches!(x, Expr::Cast { ty, e } if ty == "char" && num_kind(e, sources).is_some());
                        let literal = |x: &Expr| matches!(x, Expr::Cast { ty, e } if ty == "char" && matches!(**e, Expr::Lit(Lit::Num(_))));
                        // A varying day and a numeric literal give IF a
                        // text result. A DATE column reads that text as a
                        // day. A DATE literal retains the time of day.
                        let temporal = |x: &Expr| matches!(x, Expr::Cast { ty, e } if ty == "char" && matches!(**e, Expr::Col(..)) && kind(e).is_some())
                            || matches!(x, Expr::Col(..)) && kind(x).is_some();
                        mixed_day = other.is_some() && fsp.is_none() && parts.iter().any(literal) && parts.iter().any(temporal);
                        if !parts.iter().any(year) && !parts.iter().any(literal) && !(parts.iter().any(number) && !parts.iter().any(|v| date_kind(v, sources).is_some())) {
                            zero = Lit::Null;
                        }
                        as_clock = parts.iter().any(clock) && parts.iter().any(year);
                        if zero != Lit::Null && STRICT_WRITE.get() {
                            zero = Lit::Str(crate::dates::STRICT.into());
                            as_clock = false;
                        }
                    }
                    if n == "nullif" && matches!(a.first(), Some(x @ Expr::Col(..)) if clock(x)) {
                        as_clock = true;
                    }
                }
                // A returned clock can give a partial day (00:00:07
                // gives 2000-00-07) even when it cannot be stored.
                if as_clock && fsp.is_some() {
                    zero = Lit::Str(crate::dates::RANGE_MOMENT.into());
                }
                // A DATE meets a text that differs from row to row by its day
                // alone, a constant one with its time; the constant must be a date.
                let (mut varies, mut asks) = (false, false);
                walk(&e, &mut |x| {
                    // (Or a column of a row further out: bind_outer.)
                    varies |= matches!(x, Expr::Col(..)) || matches!(x, Expr::Func(n, a) if n == crate::eval::OF_MEMBERS || n == crate::eval::OF_ROW || n == crate::eval::OF_COLLATION && a.len() == 3);
                    asks |= matches!(x, Expr::Subquery(_) | Expr::Star);
                });
                let selected_text = strict && STRICT_WRITE.get() && usage == DateUse::WriteFilter && strict::text_fallback(&e);
                let zero = if selected_text {
                    Lit::Str(crate::dates::STRICT.into())
                } else if mixed_day && matches!(other, Some(Expr::Col(..))) {
                    // Truncation must not discard a strict write error.
                    Lit::Str(if STRICT_WRITE.get() { crate::dates::STRICT_DAY } else { crate::dates::DAY_OR_NULL }.into())
                } else if !mixed_day && strict && !asks && varies && fsp.is_none() && kind(&e).is_none() && usage != DateUse::WriteFilter {
                    // A read can discard a varying text's clock here.
                    // UPDATE and DELETE compare the full value.
                    Lit::Str(if zero == Lit::Null { crate::dates::DAY_OR_NULL } else { crate::dates::DAY_ONLY }.into())
                } else if strict && !asks && !varies && zero != Lit::Null && kind(&e).is_none() {
                    Lit::Str(crate::dates::STRICT.into())
                } else {
                    zero
                };
                Ok(Expr::Func(crate::dates::FIT.into(), vec![e, Expr::Lit(fsp.map_or(Lit::Null, |f| Lit::Num(f.to_string()))), Expr::Lit(zero)]))
            }
        }
    };
    let fit_as = |e, k: &Kind, strict| convert(e, k, strict, None);
    let compared = |e, k: &Kind, other: &Expr| convert(e, k, true, Some(other)).map_err(|err| compared_with(other, err));
    // A generated value evaluates its range and IN operands only as
    // needed. An invalid constant after a match or beside a NULL probe
    // must not reject the INSERT while the expression is being prepared.
    let bound = |x: Expr, k: &Kind, strict: bool| {
        let check = strict && matches!(x, Expr::Lit(Lit::Str(_)));
        if generated && check && fit_as(x.clone(), k, true).is_err() {
            let fsp = match k { Kind::DateTime { fsp } => Lit::Num(fsp.to_string()), _ => Lit::Null };
            return Ok(Expr::Func(crate::dates::FIT.into(), vec![x, Expr::Lit(fsp), Expr::Lit(Lit::Str(crate::dates::STRICT.into()))]));
        }
        fit_as(x, k, check)
    };
    let fit = |e: Expr, k: &Kind| fit_as(e, k, false);
    let go = |e: &Expr| dates_in(e, sources, usage);
    let all = |es: &[Expr]| es.iter().map(go).collect::<Result<Vec<_>, _>>();
    let bx = |e: &Expr| go(e).map(Box::new);
    // Keep the declared precision when reading a temporal number.
    let number = |e: Expr| moment_number(e, sources, crate::dates::TIME_NUM);
    // Only a field can coerce a numeric constant to the field's
    // temporal type. A numeric column or a computed date instead
    // compares by the digits supplied in arithmetic.
    let day_pair = |day: Expr, k: &Kind, rhs: Expr| -> Result<(Expr, Expr), String> {
        let field = matches!(day, Expr::Col(..)) || subkinds::told(&day).is_some();
        // User variables in a write retain their numeric type.
        if let Expr::Func(n, a) = &rhs {
            if n == crate::eval::AS_COLUMN && a.len() == 1 && num_kind(&a[0], sources).is_some() {
                if usage == DateUse::WriteFilter { return Ok((number(day), a[0].clone())); }
                let b = compared(a[0].clone(), k, &day)?;
                return Ok((day, b));
            }
        }
        if num_kind(&rhs, sources).is_some() || subkinds::is_number(&rhs) {
            if field {
                if let Expr::Lit(Lit::Num(n)) = &rhs {
                    // TIMESTAMP cannot discard a fractional part of a
                    // day-only number as DATETIME can.
                    let fraction = n.split_once('.').is_some_and(|(day, f)| day.len() <= 8 && f.bytes().any(|c| c != b'0'));
                    let strict = usage == DateUse::WriteFilter && STRICT_WRITE.get() && matches!(day, Expr::Col(..));
                    let stamp = cell_of(&day, sources).is_some_and(|(i, j)| sources[i].def.columns[j].stamp);
                    if fraction && stamp {
                        return Ok((number(day), rhs));
                    }
                    let packed = crate::dates::comparison_date(n, k);
                    let bad = || compared_with(&day, format!("Incorrect {} value: '{n}'", if *k == Kind::Date { "DATE" } else { "DATETIME" }));
                    if let Some(t) = packed {
                        // A TIMESTAMP needs a real calendar day. A DATETIME
                        // permits a zero part only if the mode allows it.
                        let partial = t.contains("-00") && n != "0";
                        let impossible = stamp && crate::dates::fit(&Value::Text(t.clone()), Some(6)).is_none();
                        let no_partial = crate::rare::zeros() & crate::session::ZERO_IN_DATE == 0;
                        if strict && (partial && no_partial || impossible) { return Err(bad()); }
                        let t = if impossible || partial && no_partial && *k != Kind::Date {
                            crate::dates::zero_date(if let Kind::DateTime { fsp } = k { Some(*fsp) } else { None })
                        } else { t };
                        return Ok((day, Expr::Lit(Lit::Str(t))));
                    }
                    if strict && !crate::binfn::is_hex(&rhs) { return Err(bad()); }
                } else if is_steady(&rhs) || subkinds::is_number(&rhs) {
                    if let Expr::Unary("-", x) = &rhs {
                        if let Expr::Lit(Lit::Num(n)) = &**x {
                            if usage == DateUse::WriteFilter && STRICT_WRITE.get() && matches!(day, Expr::Col(..)) {
                                let name = if *k == Kind::Date { "DATE" } else { "DATETIME" };
                                return Err(compared_with(&day, format!("Incorrect {name} value: '-{n}'")));
                            }
                            return Ok((number(day), rhs));
                        }
                    }
                    let b = compared(rhs, k, &day)?;
                    return Ok((day, b));
                }
            }
            return Ok((number(day), rhs));
        }
        // A computed comparison converts the selected text per row.
        // Failure gives an unknown result, including for an ENUM label.
        if matches!(&day, Expr::Func(n, _) if n == "nullif")
            && matches!(&rhs, Expr::Func(n, _) if matches!(n.as_str(), "if" | "nullif")) && date_kind(&rhs, sources).is_none() {
            let precision = match k { Kind::DateTime { fsp } => Lit::Num(fsp.to_string()), _ => Lit::Null };
            // A write collects conversion warnings from a selected JSON
            // branch. In loose mode it continues with the zero day.
            let mut document = false;
            walk(&rhs, &mut |v| document |= matches!(v, Expr::Func(n, _) if n == jsonfn::JSON_TEXT));
            let policy = if document && usage == DateUse::WriteFilter { Lit::Str(crate::dates::RANGE_TEXT.into()) } else { Lit::Null };
            let value = Expr::Func(crate::dates::FIT.into(), vec![rhs, Expr::Lit(precision), Expr::Lit(policy)]);
            return Ok((day, value));
        }
        let b = compared(rhs, k, &day)?;
        Ok((day, b))
    };
    // The two sides of a comparison (`eq`: = <=> <>).
    let pair = |eq: bool, a: Expr, b: Expr| -> Result<(Expr, Expr), String> {
        // A YEAR field takes the year of a constant day. Against
        // another field it denotes the start of its year (month and
        // day zero). A clock used as a date belongs to today.
        let year_pair = |year: Expr, x: Expr, k: Kind| {
            let clock = matches!(k, Kind::Time { .. });
            let constant = temporal_constant(&x);
            if clock && !constant { return (year, number(x)); }
            let x = if clock { Expr::Func(crate::dates::TIME_TODAY.into(), vec![x]) } else { x };
            if constant && !clock {
                (year, Expr::Func("year".into(), vec![x]))
            } else {
                let scale = if k == Kind::Date { "10000" } else { "10000000000" };
                let other = if clock { Expr::Func(crate::dates::TIME_NUM.into(), vec![x]) } else { number(x) };
                (Expr::Binary("*".into(), Box::new(year), Box::new(Expr::Lit(Lit::Num(scale.into())))), other)
            }
        };
        match (date_kind(&a, sources), date_kind(&b, sources)) {
            (Some(k), None) if matches!(b, Expr::Col(..)) && whole::is_year(&b, sources) => {
                let (b, a) = year_pair(b, a, k);
                return Ok((a, b));
            }
            (None, Some(k)) if matches!(a, Expr::Col(..)) && whole::is_year(&a, sources) => return Ok(year_pair(a, b, k)),
            (Some(Kind::Time { fsp }), kb) => {
                if usage == DateUse::WriteFilter { check_clock_bytes(&a, &b)?; }
                return time_pair(eq, a, fsp, b, kb, sources, &fit);
            }
            (ka, Some(Kind::Time { fsp })) => {
                if usage == DateUse::WriteFilter { check_clock_bytes(&b, &a)?; }
                return time_pair(eq, b, fsp, a, ka, sources, &fit).map(|(b, a)| (a, b));
            }
            _ => {}
        }
        Ok(match (kind(&a), kind(&b)) {
            // A column stays itself where it can: it may be indexed.
            (Some(_), Some(k)) if !matches!(a, Expr::Col(..)) => (fit(a, &k)?, b),
            (Some(k), None) => day_pair(a, &k, b)?,
            (None, Some(k)) => {
                let (b, a) = day_pair(b, &k, a)?;
                (a, b)
            }
            (Some(k), Some(_)) => {
                let b = compared(b, &k, &a)?;
                (a, b)
            }
            _ => (a, b),
        })
    };
    // The date type of what is to be compared with a list, and each of it.
    let is_time = |e: &Expr| matches!(date_kind(e, sources), Some(Kind::Time { .. }));
    // Where an integer is wanted.
    let whole = |e: Expr| moment_number(e, sources, crate::dates::TIME_WHOLE);
    // Where only a number will do: a date as above, X'41' as 65.
    let plain = |e: Expr| if crate::binfn::is_hex(&e) { Expr::Binary("+".into(), Box::new(e), Box::new(Expr::Lit(Lit::Num("0".into())))) } else { number(e) };
    Ok(match e {
        Expr::Binary(o, a, b) => {
            // (A long list of ANDs is a balanced tree, so this is not deep.)
            let (mut a, mut b) = (go(a)?, go(b)?);
            if matches!(o.as_str(), "=" | "<=>" | "!=" | "<>" | "<" | "<=" | ">" | ">=") {
                if usage == DateUse::WriteFilter && STRICT_WRITE.get() {
                    // The left calendar column is read first. A text
                    // fallback cannot be NULL, even for a null-safe
                    // comparison. A calendar extremum can be NULL.
                    if matches!(a, Expr::Col(..)) && kind(&a).is_some()
                        && (strict::text_fallback(&b) || o != "<=>" && calendar_extremum(&b)) {
                        let missing = Expr::Is { e: Box::new(a.clone()), what: Lit::Null, not: false };
                        let skipped = if o == "<=>" { Lit::Bool(false) } else { Lit::Null };
                        let (x, y) = pair(matches!(o.as_str(), "=" | "<=>" | "!=" | "<>"), a, b)?;
                        let compare = Expr::Binary(o.clone(), Box::new(x), Box::new(y));
                        return Ok(Expr::Func("if".into(), vec![missing, Expr::Lit(skipped), compare]));
                    }
                    if let Some(v) = strict::datetime_extremum(&a, &b, sources, o != "<=>") {
                        return Ok(Expr::Binary(o.clone(), Box::new(v.0), Box::new(v.1)));
                    }
                    if let Some(v) = strict::datetime_extremum(&b, &a, sources, false) {
                        return Ok(Expr::Binary(o.clone(), Box::new(v.1), Box::new(v.0)));
                    }
                }
                if let Some(v) = calendar_choice(&a, &b, sources, usage, true) {
                    return Ok(Expr::Binary(o.clone(), Box::new(a), Box::new(v)));
                }
                if let Some(v) = calendar_choice(&b, &a, sources, usage, false) {
                    return Ok(Expr::Binary(o.clone(), Box::new(v), Box::new(b)));
                }
                let numeric = |x: &Expr| date_kind(x, sources).is_none() && num_kind(x, sources).is_some();
                let branch = |x: &Expr, other: &Expr| match x {
                    Expr::Case { .. } => !matches!(num_kind(other, sources), Some(Kind::Dec { .. })),
                    // Use the common type, including the midnight
                    // supplied for a DATE in a DATETIME result.
                    Expr::Func(n, _) => matches!(n.as_str(), "if" | "coalesce" | "ifnull"),
                    _ => false,
                };
                // A YEAR column takes the year of a constant date.
                // A calendar winner chosen per row supplies all digits.
                let digits = |other: &Expr, x: Expr| {
                    if whole::is_year(other, sources) && strict::constant(&x) {
                        Expr::Func("year".into(), vec![x])
                    } else { number(x) }
                };
                if numeric(&a) && calendar_extremum(&b) { b = digits(&a, b); }
                if numeric(&b) && calendar_extremum(&a) { a = digits(&b, a); }
                if numeric(&a) && branch(&b, &a) { b = number(b); }
                if numeric(&b) && branch(&a, &b) { a = number(a); }
            }
            match o.as_str() {
                "=" | "<=>" | "<>" | "!=" => (a, b) = pair(true, a, b)?,
                "<" | "<=" | ">" | ">=" => (a, b) = pair(false, a, b)?,
                // In sums a date is the number yyyymmdd, a time hhmmss.
                "+" | "-" | "*" | "/" | "%" | "div" | "mod" => (a, b) = (number(a), number(b)),
                "|" | "&" | "^" | "<<" | ">>" => (a, b) = (whole(a), whole(b)),
                // (Is it 0? The text 00:05:00 begins with one.)
                "and" | "or" | "xor" => (a, b) = (number(a), number(b)),
                _ => {}
            }
            Expr::Binary(o.clone(), Box::new(a), Box::new(b))
        }
        Expr::Between { e, lo, hi, not } => {
            let (mut e, mut lo, mut hi) = (go(e)?, go(lo)?, go(hi)?);
            // Keep the wire type distinct from a user-written CAST.
            let mut bound_double = false;
            for x in [&mut e, &mut lo, &mut hi] {
                if let Expr::Cast { ty, .. } = x {
                    if ty == crate::dates::RANGE_DOUBLE {
                        *ty = "double".into();
                        bound_double = true;
                    }
                }
            }
            // A text column beside a DATE or DATETIME calls for a comparison
            // of moments, even if the date is a bound. Parse each row separately.
            let text = |x: &Expr| match x {
                Expr::Lit(Lit::Str(_)) => true,
                Expr::Col(..) => cell_of(x, sources).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Text { members: None, .. })),
                Expr::Func(n, a) if n == "if" => a.iter().skip(1).all(|x| matches!(x, Expr::Lit(Lit::Str(_) | Lit::Null))),
                _ => false,
            };
            if usage == DateUse::WriteFilter && STRICT_WRITE.get() && crate::binfn::is_hex(&e)
                && [&lo, &hi].iter().all(|x| !strict::number(x, sources)) {
                if let Some(Expr::Col(_, name)) = [&lo, &hi].into_iter().find(|x| kind(x) == Some(Kind::Date) && matches!(x, Expr::Col(..))) {
                    let raw = date_literal(e.clone());
                    if let Expr::Lit(Lit::Str(t)) = raw {
                        if crate::dates::fit(&Value::Text(t.clone()), None).is_none() {
                            return Err(format!("Incorrect date value: '{}' for column '{}' at row 1", crate::warn::shown(&t), name));
                        }
                    }
                }
            }
            let operands = [&e, &lo, &hi];
            let text_and_date = operands.iter().any(|x| matches!(x, Expr::Col(..)) && text(x)) && operands.iter().any(|x| kind(x).is_some());
            // The text-column rule below already checks the conversion
            // and must still see the original column to pack a day.
            if !generated && STRICT_WRITE.get() && !text_and_date {
                strict::range(&mut e, &mut lo, &mut hi, sources);
            }
            let operands = [&e, &lo, &hi];
            let day = operands.iter().any(|x| kind(x).is_some());
            let clock = operands.iter().any(|x| is_time(x));
            let missing = [&lo, &hi].iter().any(|x| matches!(x, Expr::Lit(Lit::Null)));
            let winner = |x: &Expr| matches!(x, Expr::Func(n, _) if n == crate::dates::GREATEST_DATE);
            let numeric = operands.iter().any(|x| !winner(x) && kind(x).is_none() && num_kind(x, sources).is_some());
            // GREATEST(date, JSON) exposes text in a text range. A numeric
            // range needs the winner's date digits for BOTH comparisons.
            // With a typed day instead, compare all three as moments.
            if day && matches!(&e, Expr::Func(n, a) if matches!(n.as_str(), "ifnull" | "coalesce") && a.iter().any(crate::binfn::is_hex)) {
                // A coalesced binary value is read as the selected byte
                // string, even when its alternative is a number.
                if [&lo, &hi].iter().any(|x| strict::number(x, sources)) {
                    e = Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![e]);
                    (lo, hi) = (number(lo), number(hi));
                } else {
                    let k = Kind::DateTime { fsp: 6 };
                    (e, lo, hi) = (fit(e, &k)?, fit(lo, &k)?, fit(hi, &k)?);
                }
            } else if crate::binfn::is_hex(&e) && [&lo, &hi].iter().any(|x| strict::number(x, sources)) {
                // The numeric endpoint selects the unsigned interpretation
                // of a binary constant for both comparisons.
                (e, lo, hi) = (plain(e), number(lo), number(hi));
            } else if operands.iter().any(|x| calendar_extremum(x)) && operands.iter().any(|x| strict::number(x, sources)) {
                let digits = |x: Expr| if text(&x) {
                    Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x])
                } else { number(x) };
                (e, lo, hi) = (digits(e), digits(lo), digits(hi));
            } else if operands.iter().any(|x| calendar_extremum(x)) && matches!(e, Expr::Case { .. }) && text(&lo) {
                // A mixed CASE against text and a calendar string
                // compares its selected value in the same text order.
                e = Expr::Cast { e: Box::new(e), ty: "char".into() };
            } else if operands.iter().any(|x| winner(x)) && numeric {
                let digits = |x: Expr| if winner(&x) {
                    Expr::Func(crate::dates::TIME_NUM.into(), vec![x])
                } else if text(&x) {
                    Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x])
                } else { number(x) };
                (e, lo, hi) = (digits(e), digits(lo), digits(hi));
            } else if operands.iter().any(|x| winner(x)) && operands.iter().any(|x| kind(x).is_some()) {
                let k = Kind::DateTime { fsp: 6 };
                let moment = |x: Expr| fit(clock_on_day(x, sources), &k);
                (e, lo, hi) = (moment(e)?, moment(lo)?, moment(hi)?);
            } else if numeric && matches!(&e, Expr::Func(n, _) if n == "nullif" && kind(&e).is_some()) {
                // A computed day has no field to absorb a numeric
                // endpoint. Compare YYYYMMDD and HHMMSS as numbers.
                (e, lo, hi) = (number(e), number(lo), number(hi));
            } else if day && (clock || missing) && operands.iter().any(|x| matches!(x, Expr::Cast { ty, .. } if ty == "double")) {
                // After reprepare a DOUBLE usually compares with temporal
                // digits. A constant clock converted by a column selects
                // integer comparison, with a packed bound for DATETIME.
                let column = matches!(e, Expr::Col(..)).then(|| kind(&e)).flatten();
                let constant_clock = |x: &Expr| is_time(x) && matches!(x, Expr::Cast { e, .. } if matches!(**e, Expr::Lit(_)));
                let integer = bound_double && column.is_some() && (constant_clock(&lo) || constant_clock(&hi));
                let digits = |x: Expr| {
                    if matches!(x, Expr::Lit(Lit::Null)) {
                        return Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x]);
                    }
                    if !bound_double && column == Some(Kind::Date) && constant_clock(&x) {
                        return Expr::Func(crate::dates::TIME_NUM.into(), vec![clock_on_day(x, sources)]);
                    }
                    if integer && constant_clock(&x) {
                        let today = clock_on_day(x, sources);
                        return if column == Some(Kind::Date) {
                            Expr::Func(crate::dates::TIME_NUM.into(), vec![Expr::Func("date".into(), vec![today])])
                        } else {
                            Expr::Func(crate::dates::PACKED_MOMENT.into(), vec![today])
                        };
                    }
                    if integer {
                        if let Some(n) = double_as_integer(&x) { return Expr::Lit(Lit::Num(n.to_string())); }
                    }
                    number(x)
                };
                (e, lo, hi) = (digits(e), digits(lo), digits(hi));
            } else if text_and_date && numeric {
                // When the third operand is numeric, compare the date's digits
                // with the number at the start of the text.
                let column = matches!(e, Expr::Col(..)).then(|| kind(&e)).flatten();
                let stamp = cell_of(&e, sources).is_some_and(|(i, c)| sources[i].def.columns[c].stamp);
                let numeric = |x: Expr| {
                    if text(&x) {
                        return Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x]);
                    }
                    if let (Some(k), Expr::Lit(Lit::Num(n))) = (&column, &x) {
                        if let Some(v) = crate::dates::numeric_bound(n, k, stamp) {
                            return Expr::Lit(Lit::Num(v.to_string()));
                        }
                    }
                    number(x)
                };
                (e, lo, hi) = (numeric(e), numeric(lo), numeric(hi));
            } else if (day && (clock || missing) && !numeric && !operands.iter().any(|x| is_json(x, sources)))
                || text_and_date && operands.iter().all(|x| kind(x).is_some() || text(x) || matches!(x, Expr::Lit(Lit::Null))) {
                // Choose one comparison for the whole range. A TIME is
                // relative to the statement date, even on the other
                // side of the probe from the DATE or DATETIME.
                // A TIME combined with text already has a string result.
                // Its TIME endpoint also supplies its displayed text.
                let clock_text = matches!(&e, Expr::Func(n, a) if matches!(n.as_str(), "ifnull" | "coalesce")
                    && a.iter().any(is_time) && a.iter().any(text));
                let moment = |x: Expr| {
                    // A bound day can have no calendar equivalent.
                    // Compare its fixed-width parts without storing it.
                    if let Expr::Cast { ty, e } = &x {
                        if ty == crate::dates::RANGE_PARAMETER {
                            return Expr::Func(crate::dates::RANGE_PARAMETER.into(), vec![*e.clone()]);
                        }
                    }
                    let x = if clock_text { x } else { clock_on_day(x, sources) };
                    // A CHECK may be prepared once and evaluated in several
                    // sessions. Read strictness and zero modes at evaluation.
                    let computed = matches!(&x, Expr::Func(n, a) if matches!(n.as_str(), "least" | "greatest") && a.iter().any(|v| reads_text(v, sources)));
                    let as_text = text(&x) || computed || (clock || missing) && (reads_text(&x, sources) || crate::binfn::is_hex(&x));
                    let how = Lit::Str(if as_text { crate::dates::RANGE_TEXT } else { crate::dates::RANGE_MOMENT }.into());
                    Expr::Func(crate::dates::FIT.into(), vec![x, Expr::Lit(Lit::Num("6".into())), Expr::Lit(how)])
                };
                (e, lo, hi) = (moment(e), moment(lo), moment(hi));
            } else if matches!(&e, Expr::Func(n, a) if n == "nullif" && a.first().is_some_and(is_time))
                && kind(&lo).is_some() != kind(&hi).is_some()
                && [&lo, &hi].iter().any(|x| match x {
                    Expr::Func(n, a) if matches!(n.as_str(), "greatest" | "least") => a.iter().any(|x| reads_text(x, sources)),
                    _ => reads_text(x, sources),
                }) {
                // TIME against a day and text: today at that time, and
                // read the other endpoint as a datetime on each row.
                let k = Kind::DateTime { fsp: 6 };
                let end = |x: Expr| {
                    let x = if kind(&x).is_some() { x } else { Expr::Func(crate::eval::READ_AS_MOMENT.into(), vec![x]) };
                    fit(x, &k)
                };
                e = fit(Expr::Func(crate::dates::TIME_TODAY.into(), vec![e]), &k)?;
                (lo, hi) = (end(lo)?, end(hi)?);
            } else if is_time(&e) && ((subkinds::told(&lo) == Some(Kind::Date) && strict::number(&hi, sources))
                || (subkinds::told(&hi) == Some(Kind::Date) && strict::number(&lo, sources))) {
                // A scalar DATE is midnight when the opposite bound is
                // numeric. Preserve NULL for an empty scalar result.
                let clock = |x| if subkinds::told(&x) == Some(Kind::Date) {
                    time_us(Expr::Func(crate::dates::MIDNIGHT.into(), vec![x]))
                } else { time_us(x) };
                (e, lo, hi) = (time_us(e), clock(lo), clock(hi));
            } else if is_time(&e) && matches!(e, Expr::Col(..)) && (crate::binfn::is_hex(&lo) || crate::binfn::is_hex(&hi)) {
                if usage == DateUse::WriteFilter {
                    check_clock_bytes(&e, &lo)?;
                    check_clock_bytes(&e, &hi)?;
                }
                // A bound TIME is already a clock when the comparison
                // is resolved. With a binary endpoint the values remain
                // byte strings. A numeric literal instead asks for HHMMSS.
                // Only a literal which converts to TIME takes the
                // numeric path. Text from a row, or a failed conversion,
                // keeps byte order with the binary endpoint.
                let binary = |x: &Expr| crate::binfn::is_hex(x)
                    || (text(x) || reads_text(x, sources)) && time_lit(x, 6).is_none()
                    || matches!(x, Expr::Cast { ty, e } if ty.starts_with("time(") && matches!(**e, Expr::Lit(Lit::Str(_))));
                let timestamp = |x: &Expr| matches!(x, Expr::Func(f, _) if f == crate::eval::AS_COLUMN) && kind(x).is_some();
                if timestamp(&lo) || timestamp(&hi) {
                    // The parameter was reprepared as a DATETIME.
                    // Its day is compared with today's clock.
                    let k = Kind::DateTime { fsp: 6 };
                    e = fit(Expr::Func(crate::dates::TIME_TODAY.into(), vec![e]), &k)?;
                    (lo, hi) = (fit(lo, &k)?, fit(hi, &k)?);
                } else if !(binary(&lo) && binary(&hi)) {
                    let endpoint = |x: Expr| match time_lit(&x, 6) {
                        Some(t) => Expr::Func(crate::dates::TIME_NUM.into(), vec![t]),
                        None => number(x),
                    };
                    (e, lo, hi) = (number(e), endpoint(lo), endpoint(hi));
                }
            } else if is_time(&e) || is_time(&lo) && is_time(&hi) {
                if let Some(all) = as_times([&e, &lo, &hi].into_iter(), sources) {
                    [e, lo, hi] = all.try_into().expect("three");
                }
            } else if let Some(k) = kind(&e) {
                // (Of one text to the same it is =, as in MySQL.)
                let numeric = generated && [&lo, &hi].iter().any(|x| kind(x).is_none() && num_kind(x, sources).is_some());
                let strict = !*not && lo == hi || !numeric && matches!(e, Expr::Col(..)) && STRICT_WRITE.get();
                let go = |x: Expr| bound(x, &k, strict).map_err(|m| compared_with(&e, m));
                (lo, hi) = (go(lo)?, go(hi)?);
            } else if let (Some(k), Some(_)) = (kind(&lo), kind(&hi)) {
                (e, hi) = (fit(e, &k)?, fit(hi, &k)?);
            }
            Expr::Between { e: Box::new(e), lo: Box::new(lo), hi: Box::new(hi), not: *not }
        }
        Expr::In { e, list, not } => {
            // NULLIF supplies its selected value in a multi-member list.
            // It does not impose its first argument's temporal conversion
            // on the other comparisons.
            let returned = |x: &Expr| matches!(x, Expr::Func(f, _) if f == "nullif");
            let kind = |x: &Expr| kind(x).filter(|_| !returned(x));
            let original = list;
            let (mut e, mut list) = (go(e)?, all(list)?);
            let variable_number = |x: &Expr| matches!(x, Expr::Func(n, a) if n == crate::eval::AS_COLUMN && a.first().is_some_and(|v| num_kind(v, sources).is_some()));
            let is_number = |x: &Expr| date_kind(x, sources).is_none() && (num_kind(x, sources).is_some() || subkinds::is_number(x) || variable_number(x));
            // A numeric probe asks LEAST for its numeric minimum. With
            // a day among the arguments an invalid day contributes zero,
            // even when the text form of LEAST would have kept a date.
            // This is the mixed list converted by members_in. Keep the
            // ordinary evaluation of string functions outside that context.
            if is_number(&e) && list.iter().any(|v| matches!(v, Expr::Func(f, _) if matches!(f.as_str(), crate::eval::SET_NUMBER | crate::eval::ENUM_NUMBER))) {
                for x in &mut list {
                    let Expr::Func(n, args) = x else { continue };
                    if n == "concat" {
                        for v in args { *v = whole::string_arg(v, sources); }
                        *x = Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x.clone()]);
                        continue;
                    }
                    if n != "least" { continue; }
                    if let Some(k) = args.iter().filter_map(kind).next() {
                        for v in args {
                            *v = Expr::Func(crate::dates::TIME_NUM.into(), vec![fit(v.clone(), &k)?]);
                        }
                    } else if args.iter().any(|v| whole::is_year(v, sources)) {
                        for v in args {
                            *v = Expr::Cast { e: Box::new(v.clone()), ty: "double".into() };
                        }
                    }
                }
            }
            // With a numeric member the list compares individual
            // values. The text of GREATEST(datetime, JSON) includes
            // six fractional places, even at a whole second.
            if matches!(&e, Expr::Func(n, _) if n == crate::dates::GREATEST_DATE)
                && list.iter().any(is_number) && list.iter().any(|x| matches!(kind(x), Some(Kind::DateTime { .. }))) {
                e = fit(e, &Kind::DateTime { fsp: 6 })?;
                return Ok(Expr::In { e: Box::new(e), list, not: *not });
            }
            // A constant NULLIF can fold to NULL. It then supplies
            // no numeric comparison for the other list members.
            if list.len() > 1 && date_kind(&e, sources).is_some() {
                for x in &mut list { fold_list_number(x); }
            }
            let clocks = is_time(&e) && list.iter().all(|x| matches!(x, Expr::Lit(_)) || is_time(x) && !returned(x));
            // A clock depending on this row makes the list a series
            // of comparisons. A match skips conversion of later text.
            let row_clocks = clocks && list.iter().any(|x| !is_steady(x))
                && !list.iter().any(|x| is_number(x) && !crate::binfn::is_hex(x));
            // A numeric member calls for individual comparisons. Otherwise
            // the temporal members determine how to compare the list.
            // In a write, check the text in the domain selected by
            // the temporal member. NULLIF can instead require a number.
            if usage == DateUse::WriteFilter && STRICT_WRITE.get() && list.len() > 1 {
                let operands = || std::iter::once(&e).chain(list.iter());
                let has_date = operands().any(|v| kind(v).is_some());
                let numeric = operands().any(|v| strict::number(v, sources) || matches!(v, Expr::Func(n, a)
                    if n == "nullif" && a.first().is_some_and(|x| strict::number(x, sources))));
                let year = operands().any(|v| matches!(v, Expr::Func(n, a) if n == "nullif"
                    && a.first().is_some_and(|x| whole::is_year(x, sources))));
                let mixed = operands().any(|v| matches!(v, Expr::Func(n, _) if matches!(n.as_str(), "coalesce" | "if" | "nullif" | "least" | "greatest")) || matches!(v, Expr::Case { .. }));
                if mixed && !row_clocks && (has_date || operands().any(is_time)) {
                    for v in operands() {
                        if let Expr::Lit(Lit::Num(t)) = v {
                            if operands().any(|x| matches!(x, Expr::Func(f, a) if matches!(f.as_str(), "least" | "greatest") && a.iter().all(|x| whole::is_year(x, sources)))) && t.contains('.') {
                                return Err(format!("Truncated incorrect INTEGER value: '{t}'"));
                            }
                        }
                        let Expr::Lit(Lit::Str(t)) = v else { continue };
                        if crate::binfn::is_hex(v) { continue; }
                        if numeric {
                            if year && t.is_empty() || crate::warn::not_a_number(&Value::Text(t.clone()), false).is_some() {
                                return Err(format!("Truncated incorrect DOUBLE value: '{}'", crate::warn::shown(t)));
                            }
                        } else if has_date {
                            if t == "0" || crate::dates::fit(&Value::Text(t.clone()), Some(6)).is_none() {
                                return Err(format!("Truncated incorrect datetime value: '{}'", crate::warn::shown(t)));
                            }
                        } else if time_lit(v, 6).is_none() && crate::dates::fit(&Value::Text(t.clone()), None).is_none() {
                            return Err(format!("Truncated incorrect time value: '{}'", crate::warn::shown(t)));
                        }
                    }
                }
            }
            let arm = |x: &Expr, test: &dyn Fn(&Expr) -> bool| match x {
                Expr::Func(n, a) if n == "if" => a.iter().skip(1).any(test),
                Expr::Case { arms, otherwise, .. } => arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).any(test),
                _ => false,
            };
            let clock_arm = |x: &Expr| arm(x, &is_time);
            let day_arm = |x: &Expr| arm(x, &|v| date_kind(v, sources).is_some_and(|k| !matches!(k, Kind::Time { .. })));
            let returned_year = |v: &Expr| matches!(v, Expr::Func(f, a) if f == "nullif" && a.first().is_some_and(|x| whole::is_year(x, sources)));
            let year_arm = |x: &Expr| arm(x, &|v| whole::is_year(v, sources)
                || matches!(v, Expr::Func(f, a) if f == "lpad" && a.first().is_some_and(|x| whole::is_year(x, sources))));
            let moments_in = |list: &[Expr]| list.iter().any(|x| kind(x).is_some()) && !list.iter().any(is_number);
            if is_time(&e) && !row_clocks && usage == DateUse::WriteFilter {
                for x in &list { check_clock_bytes(&e, x)?; }
            }
            if let ([x], false) = (list.as_slice(), matches!(list.as_slice(), [Expr::Subquery(_)])) {
                let (a, b) = pair(true, e, x.clone())?;
                (e, list) = (a, vec![b]);
            } else if matches!(&e, Expr::Func(n, _) if matches!(n.as_str(), crate::dates::GREATEST_DAY | crate::dates::LEAST_DAY))
                && list.iter().any(|x| is_time(x) && matches!(x, Expr::Col(..)))
                && list.iter().all(|x| is_time(x) || matches!(x, Expr::Lit(Lit::Str(s)) if crate::dates::fit(&Value::Text(s.clone()), Some(6)).is_none())) {
                // A day extremum contributes its clock to a TIME list,
                // including the failed day conversion of GREATEST.
                e = list_clock(e, sources);
                list = list.into_iter().map(|x| list_clock(x, sources)).collect();
            } else if is_number(&e) && list.iter().any(returned_year) && list.iter().any(is_time) {
                list = list.into_iter().map(number).collect();
            } else if (matches!(e, Expr::Lit(Lit::Str(_))) || is_member(&e, sources))
                && (members_of(&e, sources).is_some()
                    || list.iter().any(|x| kind(x) == Some(Kind::Date)) && (!list.iter().any(returned) || time_lit(&e, 6).is_some())
                    || list.iter().any(|v| year_arm(v) && !day_arm(v))
                    || time_lit(&e, 6).is_none() && matches!(&e, Expr::Lit(Lit::Str(t)) if crate::dates::fit(&Value::Text(t.clone()), None).is_none())
                        && list.iter().any(|v| arm(v, &|x| members_of(x, sources).is_some()) && !day_arm(v) && !is_number(v))
                        && !list.iter().any(|v| kind(v).is_some())
                    || time_lit(&e, 6).is_some()
                    && !matches!(&e, Expr::Lit(Lit::Str(t)) if t.contains('-') && !t.starts_with('-'))
                    && list.iter().all(|v| is_time(v) || clock_arm(v)
                        || returned(v) && date_kind(v, sources).is_none()
                        || reads_text(v, sources) && !is_json(v, sources)
                            && !matches!(v, Expr::Func(n, _) if n == "least" || n == "greatest")))
                && !list.iter().any(|x| matches!(kind(x), Some(Kind::DateTime { .. })) || day_arm(x) && clock_arm(x) || is_number(x))
                && list.iter().rev().find(|x| date_kind(x, sources).is_some()).is_some_and(is_time) {
                // TIME last selects clocks for a clock literal, even
                // alongside a CASE returning times and numbers as text.
                // DATE last selects moments instead.
                let year_text = list.iter().any(year_arm);
                let clock = |x: Expr| if kind(&x) == Some(Kind::Date) {
                    time_us(Expr::Func(crate::dates::MIDNIGHT.into(), vec![x]))
                } else {
                    let mut x = x;
                    let pack = |v: &mut Expr| {
                        let raw = match v { Expr::Cast { ty, e } if ty == "char" => &**e, _ => &*v };
                        let packed = whole::string_arg(raw, sources);
                        if packed != *raw { *v = packed; }
                    };
                    match &mut x {
                        Expr::Func(n, a) if n == "if" || n == "coalesce" =>
                            a.iter_mut().skip(usize::from(n == "if")).for_each(pack),
                        Expr::Case { arms, otherwise, .. } =>
                            arms.iter_mut().map(|(_, v)| v).chain(otherwise.as_deref_mut()).for_each(pack),
                        _ => {}
                    }
                    if let Expr::Func(n, a) = &x {
                        if n == "nullif" && a.len() == 2 && members_of(&a[0], sources).is_some() && strict::number(&a[1], sources) {
                            let test = Expr::Binary("=".into(), Box::new(by_number(&a[0], sources)), Box::new(a[1].clone()));
                            x = Expr::Func("if".into(), vec![test, Expr::Lit(Lit::Null), a[0].clone()]);
                        }
                    }
                    if STRICT_WRITE.get() && arm(&x, &|v| date_kind(v, sources) == Some(Kind::Date)) {
                        return Expr::Func(crate::dates::TIME_US.into(), vec![x, Expr::Lit(Lit::Str(crate::dates::STRICT_CLOCK.into()))]);
                    }
                    if year_text && matches!(&x, Expr::Lit(Lit::Str(t)) if t.contains('-') && !t.starts_with('-')) {
                        x = Expr::Cast { e: Box::new(x), ty: "signed".into() };
                    }
                    list_clock(x, sources)
                };
                e = clock(e);
                list = list.into_iter().map(clock).collect();
            } else if is_number(&e) && list.iter().any(|x| date_kind(x, sources).is_some()) {
                let year = whole::is_year(&e, sources);
                list = list.into_iter().map(|x| {
                    if year && date_kind(&x, sources).is_none() && !is_number(&x) && !crate::binfn::is_hex(&x) {
                        // A YEAR reads a text member numerically. Preserve the
                        // warning for a strict generated column or write.
                        Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x])
                    } else { number(x) }
                }).collect();
            } else if is_time(&e) || kind(&e).is_none() && num_kind(&e, sources).is_none() && moments_in(&list) {
                // A constant list compares clocks at their supplied precision.
                // Rounding a member to the field width can create a false hit.
                let strict = STRICT_WRITE.get() && usage == DateUse::WriteFilter;
                if strict && !row_clocks {
                    for x in &list {
                        if let Expr::Lit(Lit::Str(t)) = x {
                            if time_lit(x, 6).is_none() && (!moments_in(&list) || crate::dates::fit(&Value::Text(t.clone()), Some(6)).is_none()) {
                                return Err(compared_with(&e, format!("Incorrect time value: '{t}'")));
                            }
                        }
                    }
                }
                let numeric = list.iter().any(|x| is_number(x) && !crate::binfn::is_hex(x));
                let numbers = list.iter().all(|x| matches!(x, Expr::Lit(Lit::Num(_) | Lit::Null)) && !crate::binfn::is_hex(x));
                if numeric && !numbers {
                    // A numeric member in a mixed list sees HHMMSS.
                    // A datetime member contributes its time of day.
                    e = number(e);
                    for x in &mut list {
                        if is_number(x) && !crate::binfn::is_hex(x) || matches!(x, Expr::Lit(Lit::Null)) { continue; }
                        let us = if let Some(t) = time_lit(x, 6) {
                            time_us(t)
                        } else if date_kind(x, sources).is_some() {
                            time_us(x.clone())
                        } else { time_only(x.clone()) };
                        *x = Expr::Func(crate::dates::CLOCK_DIGITS.into(), vec![us]);
                    }
                } else if clocks {
                    for x in &mut list {
                        if let Some(t) = time_lit(x, 6) {
                            *x = time_us(t);
                        } else if let Expr::Lit(Lit::Num(n) | Lit::Str(n)) = x {
                            *x = if row_clocks {
                                // A failed read is unequal even to midnight.
                                // A real NULL still propagates on a miss.
                                if strict {
                                    Expr::Func(crate::dates::TIME_US.into(), vec![x.clone(), Expr::Lit(Lit::Str(crate::dates::STRICT_CLOCK.into()))])
                                } else { time_only(x.clone()) }
                            } else if strict {
                                return Err(compared_with(&e, format!("Incorrect time value: '{n}'")));
                            } else if numeric && !n.contains(['e', 'E']) {
                                time_only(x.clone())
                            } else {
                                // An invalid text in a list of clock literals
                                // converts to zero, distinct from a NULL member.
                                Expr::Func("ifnull".into(), vec![time_us(x.clone()), Expr::Lit(Lit::Num("0".into()))])
                            };
                        } else {
                            *x = time_us(x.clone());
                        }
                    }
                    e = time_us(e);
                } else if moments_in(&list) {
                    // With a date in it: all as moments, a time as today's.
                    let k = Kind::DateTime { fsp: 6 };
                    let day = |x: Expr| clock_on_day(x, sources);
                    // A mixed IF or CASE can return a clock as text.
                    // Compare partial dates too. 00:00:07 differs from 7.0.
                    let calendar = !list.iter().any(|x| matches!(date_kind(x, sources), Some(Kind::DateTime { .. } | Kind::Time { .. })));
                    // A constant DATE list packs its members once. An
                    // invalid day cannot match another failed conversion.
                    // A date column or a DATETIME still compares moments.
                    let fixed_days = calendar && list.iter().all(|x| matches!(x, Expr::Lit(_)) || temporal_constant(x));
                    let mixed_clock = !is_time(&e) && clock_arm(&e);
                    let has_day = day_arm(&e);
                    let moment = |x| if mixed_clock && date_kind(&x, sources).is_none() {
                        // A strict write must still stop on invalid text.
                        // CASE may be holding the number in its native type.
                        let text = Expr::Cast { e: Box::new(x), ty: "char".into() };
                        let how = if STRICT_WRITE.get() { crate::dates::STRICT }
                            else if crate::rare::zero_dates() { crate::dates::RANGE_MOMENT }
                            else { crate::dates::RANGE_TEXT };
                        Ok(Expr::Func(crate::dates::FIT.into(), vec![text, Expr::Lit(Lit::Num("6".into())), Expr::Lit(Lit::Str(how.into()))]))
                    } else { fit(day(x), &k) };
                    let clock_probe = is_time(&e);
                    // A stored expression may predate validation at CREATE.
                    // Keep its evaluation when the day list cannot be created.
                    let stored = matches!(usage, DateUse::Generated | DateUse::Check);
                    let invalid = list.iter().any(|x| matches!(x, Expr::Lit(Lit::Str(t))
                        if crate::dates::fit(&Value::Text(t.clone()), Some(6)).is_none()));
                    e = if (fixed_days && !clock_probe || mixed_clock && has_day) && !(stored && invalid) {
                        match fixed_day_probe(&e, sources, fixed_days && !(mixed_clock && has_day)) {
                            Some(probe) => probe,
                            None => moment(e)?,
                        }
                    } else { moment(e)? };
                    list = list.into_iter().map(|x| {
                        if clock_arm(&x) && year_arm(&x) && !crate::rare::zero_dates() && !strict {
                            return Ok(Expr::Func(crate::dates::FIT.into(), vec![x, Expr::Lit(Lit::Num("6".into())), Expr::Lit(Lit::Bool(true))]));
                        }
                        if !calendar { return moment(x); }
                        // When the probe is text, convert both sides as
                        // moments. A failed read compares as the zero date.
                        // A TIME probe keeps its own clock comparison.
                        if let Expr::Lit(Lit::Str(s)) = &x {
                            if crate::dates::fit(&Value::Text(s.clone()), Some(6)).is_none() || s == "0" {
                                if STRICT_WRITE.get() {
                                    let how = Expr::Lit(Lit::Str(crate::dates::STRICT.into()));
                                    return Ok(Expr::Func(crate::dates::FIT.into(), vec![x, Expr::Lit(Lit::Num("6".into())), how]));
                                }
                                // Preserve the stored expression's day check.
                                // A failed constant there is never a match.
                                if fixed_days || clock_probe || matches!(usage, DateUse::Generated | DateUse::Check) {
                                    return Ok(Expr::Lit(Lit::Str(crate::dates::partial_day(s, Some(6)).unwrap_or_default())));
                                }
                            }
                        }
                        moment(x)
                    }).collect::<Result<_, _>>()?;
                } else {
                    // Else each as a time, whatever its type (`tm = s`
                    // compares texts): what is none is not equal.
                    e = time_us(e);
                    list = list.into_iter().map(|x| list_clock(x, sources)).collect();
                }
            } else if let Some(k) = kind(&e) {
                let field = matches!(e, Expr::Col(..)) || subkinds::told(&e).is_some();
                if STRICT_WRITE.get() && usage == DateUse::WriteFilter {
                    for x in list.iter().filter(|v| crate::binfn::is_hex(v)) {
                        if let Expr::Lit(l) = x {
                            let t = lit_value(l).to_text().unwrap_or_default();
                            bound(Expr::Lit(Lit::Str(t)), &k, true).map_err(|m| compared_with(&e, m))?;
                        }
                    }
                }
                let numeric = list.iter().any(is_number);
                // Numeric constants are converted one at a time. A NULL
                // still matters on a miss, but cannot hide a match.
                let constants = list.iter().all(|x| matches!(x, Expr::Lit(Lit::Null)) ||
                    is_number(x) && (is_steady(x) || variable_number(x) || subkinds::is_number(x)));
                if numeric && constants {
                    for (x, source) in list.iter_mut().zip(original) {
                        if let Expr::Lit(Lit::Num(n)) = x {
                            let strict = STRICT_WRITE.get() && usage == DateUse::WriteFilter;
                            let date = crate::dates::list_date(n, &k, strict);
                            if date.is_none() && strict {
                                let name = if k == Kind::Date { "DATE" } else { "DATETIME" };
                                return Err(compared_with(&e, format!("Incorrect {name} value: '{n}'")));
                            }
                            // Folding NULLIF can leave an ordinary number.
                            // Its failed conversion still yields NULL.
                            *x = match date {
                                Some(t) => Expr::Lit(Lit::Str(t)),
                                None if matches!(source, Expr::Func(n, _) if n == "nullif") => Expr::Lit(Lit::Null),
                                None => Expr::Lit(Lit::Str(String::new())),
                            };
                        } else {
                            *x = fit(x.clone(), &k)?;
                        }
                    }
                } else if numeric {
                    // Numeric members compare the probe's digits. Convert
                    // temporal or text members to the same width first.
                    // DATE(datetime) has already been lowered to a cast.
                    let strict = (field || matches!(&e, Expr::Cast { ty, .. } if ty == "date")) && STRICT_WRITE.get();
                    let probe = &e;
                    list = list.into_iter().map(|x| {
                        if is_number(&x) || matches!(x, Expr::Lit(Lit::Null)) { return Ok(x); }
                        let x = if is_time(&x) { Expr::Func(crate::dates::TIME_TODAY.into(), vec![x]) } else { x };
                        // Stored moments keep partial days. Text is parsed in
                        // the session mode, including a function's result.
                        // Generated expressions check a member only on a miss
                        // of the preceding members.
                        let moment = if strict && !generated && matches!(x, Expr::Lit(Lit::Str(_))) {
                            bound(x, &Kind::DateTime { fsp: 6 }, true).map_err(|m| compared_with(probe, m))?
                        } else {
                            let how = if kind(&x).is_some() { crate::dates::RANGE_MOMENT } else { crate::dates::RANGE_TEXT };
                            Expr::Func(crate::dates::FIT.into(), vec![x, Expr::Lit(Lit::Num("6".into())),
                                Expr::Lit(Lit::Str(how.into()))])
                        };
                        Ok(Expr::Func(crate::eval::IN_MOMENT.into(), vec![moment]))
                    }).collect::<Result<_, String>>()?;
                    e = number(e);
                } else {
                    let strict = (field || matches!(&e, Expr::Func(n, _) if n == "nullif")) && STRICT_WRITE.get();
                    // A DATE field can convert a whole list of constant days
                    // directly to dates. Other lists parse text as a moment
                    // under the current session's zero-component rules.
                    let days = field && k == Kind::Date && original.iter().all(|x| match x {
                        Expr::Lit(Lit::Null) => true,
                        Expr::Lit(Lit::Str(t)) => !crate::dates::has_time(&Value::Text(t.clone())),
                        Expr::Cast { e, ty } if ty == "date" =>
                            matches!(&**e, Expr::Lit(l) if crate::dates::fit(&lit_value(l), None).is_some()),
                        _ => false,
                    });
                    // A list of literals can be packed before reading rows.
                    // A typed or varying member requires runtime comparison.
                    let literals = original.iter().all(|x| matches!(x, Expr::Lit(_)));
                    let partial = days || crate::rare::zeros() & crate::session::ZERO_IN_DATE != 0;
                    let per_row = strict && usage == DateUse::WriteFilter && list.iter().any(|v| matches!(v, Expr::Col(..)) && kind(v).is_some());
                    list = list.into_iter().map(|x| {
                        // Binary literals supply bytes. An invalid packed day
                        // cannot equal any stored DATE, including zero.
                        if literals && k == Kind::Date && crate::binfn::is_hex(&x) {
                            if let Expr::Lit(l) = &x {
                                return Ok(Expr::Lit(Lit::Str(crate::dates::fit(&lit_value(l), None).unwrap_or_default())));
                            }
                        }
                        if let Expr::Lit(Lit::Str(s)) = &x {
                            let fsp = if let Kind::DateTime { fsp } = k { Some(fsp) } else { None };
                            if let Some(t) = crate::dates::partial_day(s, fsp).filter(|_| partial) {
                                return Ok(Expr::Lit(Lit::Str(t)));
                            }
                        }
                        // A partial calendar literal keeps the field's
                        // preparation-time zero-component checks.
                        if per_row && matches!(&x, Expr::Lit(Lit::Str(s)) if crate::dates::partial_day(s, None).is_none())
                            && fit_as(x.clone(), &k, true).is_err() {
                            let how = Expr::Lit(Lit::Str(crate::dates::RANGE_TEXT.into()));
                            return Ok(Expr::Func(crate::dates::FIT.into(), vec![x, Expr::Lit(Lit::Num("6".into())), how]));
                        }
                        bound(x, &k, strict).map_err(|m| compared_with(&e, m))
                    }).collect::<Result<_, _>>()?;
                }
            }
            Expr::In { e: Box::new(e), list, not: *not }
        }
        Expr::Func(n, args) => {
            let mut args = all(args)?;
            // MySQL converts a constant text beside a TIME in NULLIF
            // when the comparison is prepared, even on an empty table.
            if n == crate::eval::READ_AS_CLOCK && usage == DateUse::WriteFilter && STRICT_WRITE.get() {
                if let [Expr::Lit(Lit::Str(text)), Expr::Lit(Lit::Num(fsp)), Expr::Lit(Lit::Str(name))] = args.as_slice() {
                    if crate::dates::store_time(&Value::Text(text.clone()), fsp.parse().unwrap_or(0)).is_err() {
                        return Err(format!("Incorrect time value: '{}' for column '{}'", crate::warn::shown(text), name));
                    }
                }
            }
            // A DATE has the time 0:00 (a text "2026-03-01" would not).
            if matches!(n.as_str(), "hour" | "minute" | "second" | "microsecond" | "time" | "time_to_sec" | "extract") {
                let moved = |x: &Expr| matches!(x, Expr::Func(n, _) if matches!(n.as_str(), crate::dates::SIX | "date_add" | "date_sub" | "adddate" | "subdate" | "timestampadd"));
                if let Some(x) = args.last_mut().filter(|x| kind(x) == Some(Kind::Date) || kind(x).is_none() && moved(x)) {
                    *x = fit(x.clone(), &Kind::DateTime { fsp: 0 })?;
                }
                // (Also where IF gives it, next to a text.)
                if let Some(Expr::Func(_, b)) = args.last_mut().filter(|x| matches!(x, Expr::Func(f, _) if f == "if")) {
                    for x in b.iter_mut().skip(1).filter(|x| kind(x) == Some(Kind::Date)) {
                        *x = fit(x.clone(), &Kind::DateTime { fsp: 0 })?;
                    }
                }
            }
            if matches!((n.as_str(), args.len()), ("addtime" | "subtime" | "timediff" | "timestamp", 2)) {
                let whole = date_kind(&Expr::Func(n.clone(), args.clone()), sources);
                // (A constant that is worked out has the digits of its value.)
                let by_value = args.iter().any(|x| {
                    let mut constant = matches!(x, Expr::Func(..));
                    walk(x, &mut |y| constant &= !matches!(y, Expr::Col(..) | Expr::Subquery(_) | Expr::Exists(_)));
                    constant && date_kind(x, sources).is_none() && num_kind(x, sources).is_none()
                });
                let kinds = [date_kind(&args[0], sources), date_kind(&args[1], sources)];
                if !moments::times_added(n, &mut args, &kinds, &mut |x| fit(x, &Kind::DateTime { fsp: 0 }))? {
                    return Ok(Expr::Func(n.clone(), vec![Expr::Lit(Lit::Null), Expr::Lit(Lit::Null)]));
                }
                if let (Some(Kind::Time { fsp } | Kind::DateTime { fsp }), true) = (whole, args.len() == 2) {
                    args.push(Expr::Lit(if by_value { Lit::Null } else { Lit::Num(fsp.to_string()) }));
                }
                // (Said by a fourth argument, which nobody can write: a mark in
                // the text was one that a text can have.)
                if let Some(Expr::Func(_, x)) = args.get_mut(1).filter(|x| matches!(x, Expr::Func(f, _) if f == crate::dates::DAYS_ADDED)) {
                    let x = std::mem::take(x);
                    args.splice(1..2, x);
                    if args.len() == 2 {
                        args.push(Expr::Lit(Lit::Str(String::new())));
                    }
                    args.push(Expr::Lit(Lit::Null));
                }
            }
            // (Of a DATETIME, not of a text, DAY_MINUTE has no day.)
            // (But of a column, and of what reckons with dates.)
            fn keeps_day(x: &Expr) -> bool {
                match x {
                    Expr::Col(..) => true,
                    Expr::Func(n, a) if n == crate::dates::FIT => a.first().is_some_and(keeps_day),
                    Expr::Func(n, _) => matches!(n.as_str(), crate::dates::SIX | "date_add" | "date_sub" | "adddate" | "subdate" | "timestampadd" | "str_to_date" | "addtime" | "subtime" | "convert_tz"),
                    _ => false,
                }
            }
            if n == "extract" && matches!(args.as_slice(), [Expr::Lit(Lit::Str(u)), x] if u.starts_with("day_") && !keeps_day(x) && matches!(date_kind(x, sources), Some(Kind::DateTime { .. }))) {
                let x = args.pop().expect("two");
                args.push(Expr::Func("time".into(), vec![x]));
            }
            if n == "nullif" && args.len() == 2 {
                if let Some(t) = date_kind(&args[0], sources).and_then(|k| if let Kind::Time { fsp } = k { time_lit(&args[1], fsp) } else { None }) {
                    args[1] = t;
                }
                // (It compares, as = does: a text that is no date is an
                // error, P335.)
                if let Some(k) = kind(&args[0]) {
                    args[1] = fit_as(args[1].clone(), &k, true).map_err(|e| compared_with(&args[0], e))?;
                }
            }
            // A bound calendar key is already normalized. Compare its
            // components directly and widen the other days if it has
            // a clock. No storage conversion can represent February 31.
            if matches!(n.as_str(), "least" | "greatest") {
                // A failed numeric conversion in a DATE extremum compares
                // as the maximum packed day, while retaining DATE metadata.
                if args.iter().any(|x| matches!(x, Expr::Cast { ty, .. } if ty == params::INVALID_DAY)) {
                    for x in &mut args {
                        if let Expr::Cast { ty, e } = x {
                            if ty == params::INVALID_DAY { *x = *e.clone(); }
                        }
                    }
                    let op = if n == "greatest" { crate::dates::GREATEST_DAY } else { crate::dates::LEAST_DAY };
                    return Ok(Expr::Func(op.into(), args));
                }
                let key = |x: &Expr| match x {
                    Expr::Cast { ty, e } if ty == crate::dates::RANGE_PARAMETER => match &**e {
                        Expr::Lit(Lit::Str(t)) if crate::dates::range_parameter(t).is_some() => Some(t.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                if args.iter().any(|x| key(x).is_some()) {
                    let timed = args.iter().any(|x| key(x).is_some_and(|t| t.contains(':')));
                    for x in &mut args {
                        if let Some(t) = key(x) { *x = Expr::Lit(Lit::Str(t)); }
                        else if timed && kind(x) == Some(Kind::Date) {
                            // A stored zero day must survive widening.
                            *x = Expr::Func("concat".into(), vec![x.clone(), Expr::Lit(Lit::Str(" 00:00:00.000000".into()))]);
                        }
                    }
                    return Ok(Expr::Func(n.clone(), args));
                }
            }
            // Text, binary and JSON constants beside a DATE compare
            // as days. A JSON column keeps its per-row comparison type.
            if matches!(n.as_str(), "greatest" | "least") {
                let text_column = |x: &Expr, sources: &Sources| matches!(x, Expr::Col(..))
                    && cell_of(x, sources).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Text { .. }));
                let raw = |x: &Expr| match x {
                    Expr::Func(f, a) if f == jsonfn::JSON_TEXT => a.first().and_then(kind),
                    _ => kind(x),
                };
                if args.iter().any(|x| raw(x) == Some(Kind::Date))
                    && args.iter().any(|x| raw(x).is_none())
                    && args.iter().all(|x| raw(x) == Some(Kind::Date) || crate::binfn::is_hex(x) || text_column(x, sources)
                        || matches!(x, Expr::Lit(Lit::Str(_)))
                        || matches!(x, Expr::Func(f, _) if f == crate::eval::OF_MEMBERS || f == crate::eval::OF_COLLATION)
                        || matches!(x, Expr::Func(f, _) if f == jsonfn::JSON_TEXT && strict::constant(x))) {
                    let binary = args.iter().any(crate::binfn::is_hex);
                    for x in &mut args {
                        if let Expr::Func(f, a) = x {
                            if f == jsonfn::JSON_TEXT { *x = a.remove(0); }
                        }
                    }
                    let op = if n == "greatest" { crate::dates::GREATEST_DAY } else { crate::dates::LEAST_DAY };
                    let best = Expr::Func(op.into(), args);
                    return Ok(if binary { Expr::Cast { e: Box::new(best), ty: "binary".into() } } else { best });
                }
            }
            // A fractional number below one supplies microseconds
            // on the zero date in a DATETIME extremum.
            if matches!(n.as_str(), "greatest" | "least") && fractional_extremum(&args, sources) {
                for x in &mut args {
                    if let Expr::Lit(Lit::Num(num)) = x {
                        if let Some(t) = crate::dates::fractional_moment(num) {
                            *x = Expr::Lit(Lit::Str(t));
                        }
                    }
                }
            }
            // One of several: each as the type of the whole.
            if matches!(n.as_str(), "coalesce" | "ifnull" | "greatest" | "least" | "if") {
                if let Some(k) = kind(&Expr::Func(n.clone(), args.clone())) {
                    let from = usize::from(n == "if");
                    let rest = args.split_off(from);
                    args.extend(rest.into_iter().map(|x| fit(x, &k)).collect::<Result<Vec<_>, _>>()?);
                }
            }
            // (Of a date it is a date, 0000-00-00 too.)
            if let ("date" | "timestamp", [x]) = (n.as_str(), args.as_slice()) {
                match date_kind(x, sources) {
                    Some(Kind::Date | Kind::DateTime { .. }) if n == "date" => return Ok(Expr::Cast { e: Box::new(x.clone()), ty: "date".into() }),
                    Some(Kind::DateTime { .. }) => return Ok(x.clone()),
                    _ => {}
                }
            }
            // The first, last or largest time is not that of the texts.
            let back = |f: Expr, fsp: u8| Expr::Func(crate::dates::TIME_BACK.into(), vec![f, Expr::Lit(Lit::Num(fsp.to_string()))]);
            let texts = match n.as_str() {
                "concat" | "concat_ws" | "group_concat" => args.len(),
                "length" | "char_length" | "character_length" | "octet_length" | "lower" | "upper" | "lcase" | "ucase" | "left" | "right" | "substr" | "substring" | "mid" | "trim" | "ltrim" | "rtrim" | "replace" | "lpad" | "rpad" | "reverse" => 1,
                _ => 0,
            };
            args.iter_mut().take(texts).for_each(|x| as_shown(x, sources));
            match n.as_str() {
                "min" | "max" => {
                    if let Some(Kind::Time { fsp }) = args.last().and_then(|x| date_kind(x, sources)) {
                        let x = args.pop().expect("one");
                        args.push(Expr::Func(crate::dates::TIME_US.into(), vec![x]));
                        return Ok(back(Expr::Func(n.clone(), args), fsp));
                    }
                }
                "greatest" | "least" => {
                    // With a date and a JSON argument the comparison is
                    // temporal, but the function returns the original text.
                    if n == "greatest" && !generated && (args.iter().any(|x| matches!(x, Expr::Func(f, a) if f == jsonfn::JSON_TEXT && a.first().and_then(kind).is_some()))
                        || args.iter().any(|x| kind(x).is_some()) && args.iter().any(|x| matches!(x, Expr::Func(n, _) if n == crate::eval::OF_MEMBERS))) {
                        return Ok(Expr::Func(crate::dates::GREATEST_DATE.into(), args));
                    }
                    if let Some(Kind::Time { fsp }) = date_kind(&Expr::Func(n.clone(), args.clone()), sources) {
                        if let Some(l) = as_times(args.iter(), sources) {
                            return Ok(back(Expr::Func(n.clone(), l), fsp));
                        }
                    }
                }
                // A quotient holds more digits than it shows.
                "concat" | "concat_ws" | "group_concat" | "length" | "char_length" => {
                    for x in &mut args {
                        if matches!(x, Expr::Func(n, _) if matches!(n.as_str(), "if" | "round" | "truncate" | "nullif")) {
                            continue;
                        }
                        if let (Expr::Binary(..) | Expr::Func(..), Some(Kind::Dec { scale, .. })) = (&*x, num_kind(x, sources)) {
                            *x = Expr::Func(crate::eval::SCALE.into(), vec![x.clone(), Expr::Lit(Lit::Num(scale.to_string()))]);
                        }
                    }
                }
                "sum" | "avg" | "std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp" => {
                    if let Some(x) = args.pop() {
                        args.push(plain(x));
                    }
                }
                // (These make a DOUBLE of it: ROUND of 100000.5 is 100000.)
                "round" | "floor" | "ceil" | "ceiling" | "truncate" if fraction(args.first(), sources) => {
                    let x = Box::new(number(std::mem::replace(&mut args[0], Expr::Star)));
                    args[0] = Expr::Cast { e: x, ty: "double".into() };
                }
                // (FIELD(d, 20240101): with a number in it, all are numbers.)
                "field" if args.iter().any(|x| date_kind(x, sources).is_none() && num_kind(x, sources).is_some()) => args = args.into_iter().map(number).collect(),
                "abs" | "round" | "floor" | "ceil" | "ceiling" | "truncate" | "mod" | "pow" | "power" | "exp" | "sqrt" | "ln" | "log" | "log2" | "log10" | "sign" | "sec_to_time" => args = args.into_iter().map(plain).collect(),
                "if" if args.len() == 3 => args[0] = number(std::mem::replace(&mut args[0], Expr::Star)),
                _ => {
                    // (INTERVAL tm SECOND; that of DAY_HOUR is a text.)
                    let added = match args.get(2) {
                        _ if !matches!(n.as_str(), "date_add" | "date_sub" | "adddate" | "subdate") => None,
                        Some(Expr::Lit(Lit::Str(u))) if u.contains('_') => None,
                        Some(Expr::Lit(Lit::Str(u))) => Some(u != "second"),
                        _ => Some(true),
                    };
                    args = args.into_iter().enumerate().map(|(i, x)| match if i == 1 && added.is_some() { added } else { crate::funcs::number_wanted(n, i) } {
                        Some(true) => whole(x),
                        Some(false) => number(x),
                        None => x,
                    }).collect();
                    if added.is_some() && date_kind(e, sources).is_none() || n == "timestampadd" && date_kind(e, sources).is_none() {
                        return Ok(Expr::Func(crate::dates::SIX.into(), vec![Expr::Func(n.clone(), args)]));
                    }
                }
            }
            Expr::Func(n.clone(), args)
        }
        Expr::Unary(o, a) => {
            let a = go(a)?;
            Expr::Unary(o, Box::new(match *o {
                "-" | "not" => number(a),
                "~" => whole(a),
                _ => a,
            }))
        }
        Expr::Like { e, pat, not } => Expr::Like { e: bx(e)?, pat: bx(pat)?, not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: if let Lit::Bool(_) = what { Box::new(number(go(e)?)) } else { bx(e)? }, what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => {
            let k = kind(e);
            if let Some(o) = operand {
                let probe = go(o)?;
                if calendar_extremum(&probe) && arms.iter().any(|(w, _)| strict::number(w, sources) || whole::is_year(w, sources)) {
                    // A simple CASE reads the same winner as a number
                    // for numeric WHEN arms and as text for text arms.
                    let arm = |(w, v): &(Expr, Expr)| -> Result<_, String> {
                        let x = if strict::number(w, sources) || whole::is_year(w, sources) { number(probe.clone()) } else { probe.clone() };
                        Ok((Expr::Binary("=".into(), Box::new(x), bx(w)?), go(v)?))
                    };
                    return Ok(Expr::Case { operand: None, arms: arms.iter().map(arm).collect::<Result<_, _>>()?, otherwise: otherwise.as_ref().map(|x| bx(x)).transpose()? });
                }
            }
            // CASE tm WHEN '9:30': all as times (tm IN has the rule).
            if let Some(o) = operand.as_ref().filter(|o| is_time(o)) {
                let whens = arms.iter().map(|(a, _)| go(a)).collect::<Result<Vec<_>, _>>()?;
                let o = go(o)?;
                let (o, all) = (time_us(o), whens.into_iter().map(time_only));
                return Ok(Expr::Case {
                    operand: Some(Box::new(o)),
                    arms: all.zip(arms).map(|(w, (_, v))| Ok((w, go(v)?))).collect::<Result<_, String>>()?,
                    otherwise: otherwise.as_ref().map(|o| bx(o)).transpose()?,
                });
            }
            // CASE d WHEN '2026-3-1': compared as dates too.
            let on = operand.as_ref().and_then(|o| kind(o));
            let when = |x: &Expr| go(x).and_then(|x| {
                if let Some(k) = &on { fit(x, k) }
                else if operand.is_none() { Ok(number(x)) }
                else if matches!(&x, Expr::Func(n, _) if n == crate::dates::GREATEST_DATE) && operand.as_ref().is_some_and(|o| num_kind(o, sources).is_some()) {
                    Ok(Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x]))
                } else { Ok(x) }
            });
            let one = |x: &Expr| go(x).and_then(|x| if let Some(k) = &k { fit(x, k) } else { Ok(x) });
            Expr::Case {
                operand: operand.as_ref().map(|o| bx(o)).transpose()?,
                arms: arms.iter().map(|(a, b)| Ok((when(a)?, one(b)?))).collect::<Result<_, String>>()?,
                otherwise: otherwise.as_ref().map(|o| one(o).map(Box::new)).transpose()?,
            }
        }
        Expr::Cast { e, ty } if ty == params::BOUND_TEXT => Expr::Cast { e: bx(e)?, ty: "char".into() },
        Expr::Cast { e: x, ty } if (ty.starts_with("char") || ty.starts_with("binary")) && matches!(&**x, Expr::Col(..)) => {
            let mut x = go(x)?;
            as_shown(&mut x, sources);
            Expr::Cast { e: Box::new(x), ty: ty.clone() }
        }
        Expr::Cast { e, ty } if ty == params::BOUND_TIMESTAMP => Expr::Func(crate::eval::AS_COLUMN.into(), vec![go(e)?]),
        Expr::Cast { e, ty } => {
            let k = crate::eval::cast_kind(ty);
            let numeric = matches!(k, Some(Kind::Dec { .. } | Kind::Float { .. }));
            // (MySQL reads NULLIF(d, x) and IF(a, d, 5) as texts here, for
            // an integer only: 2024. Of dates alone each has its own number.)
            let as_int = |x: Expr| if crate::binfn::is_hex(&x) { plain(x) } else if branches_are_moments(&x, sources) { moment_number(x, sources, crate::dates::TIME_WHOLE) } else { x };
            Expr::Cast { e: if let Some(Kind::Int { .. }) = k { Box::new(as_int(go(e)?)) } else if numeric { Box::new(plain(go(e)?)) } else { bx(e)? }, ty: ty.clone() }
        }
        other => other.clone(),
    })
}

/// Is it a date or time, on each branch of an IF or CASE?
fn branches_are_moments(e: &Expr, sources: &Sources) -> bool {
    let all = |x: &[&Expr]| x.iter().all(|x| matches!(x, Expr::Lit(Lit::Null)) || branches_are_moments(x, sources));
    match e {
        Expr::Func(n, _) if n == "nullif" => false,
        Expr::Func(n, a) if n == "if" && a.len() == 3 => all(&[&a[1], &a[2]]),
        Expr::Case { arms, otherwise, .. } => all(&arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect::<Vec<_>>()),
        e => date_kind(e, sources).is_some(),
    }
}

/// Is it a date or time with digits after the second?
fn fraction(e: Option<&Expr>, sources: &Sources) -> bool {
    matches!(e.and_then(|e| date_kind(e, sources)), Some(Kind::Time { fsp } | Kind::DateTime { fsp }) if fsp > 0)
}

/// Only literal operands and operations that cannot read a row, session
/// state or a clock. Preserve the original expression if evaluation fails.
fn fold_list_number(x: &mut Expr) {
    let literal = |v: &Expr| matches!(v, Expr::Lit(Lit::Num(_) | Lit::Null)) && !crate::binfn::is_hex(v);
    let fold = match &*x {
        Expr::Lit(Lit::Bool(_)) => true,
        Expr::Func(n, a) => n == "nullif" && a.len() == 2 && a.iter().all(literal),
        Expr::Binary(op, a, b) if matches!(op.as_str(), "+" | "-") => literal(a) && literal(b),
        Expr::Unary("-", a) => literal(a),
        _ => false,
    };
    if fold {
        if let Ok(v) = eval(x, &|_, _| None, &mut Ctx::default()) { *x = value_lit(&v); }
    }
}

// In a constant DATE list, IF and CASE read the chosen branch as a
// calendar value before conversion to their common string type. A failed
// branch is NULL, so it cannot satisfy NOT IN either.
fn fixed_day_probe(e: &Expr, sources: &Sources, day_only: bool) -> Option<Expr> {
    let branch = |x: &Expr| {
        let x = match x {
            Expr::Cast { e, ty } if ty == "char" && num_kind(e, sources).is_some() => &**e,
            Expr::Func(n, a) if n == jsonfn::JSON_TEXT && a.len() == 1 && num_kind(&a[0], sources).is_some() => &a[0],
            _ => x,
        };
        let arg = if whole::is_year(x, sources) {
            Expr::Func("makedate".into(), vec![x.clone(), Expr::Lit(Lit::Num("1".into()))])
        } else if cell_of(x, sources).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Bit { .. })) {
            Expr::Cast { e: Box::new(x.clone()), ty: "binary".into() }
        } else { clock_on_day(x.clone(), sources) };
        Expr::Func(crate::dates::FIT.into(), vec![arg, Expr::Lit(Lit::Num("6".into())),
            Expr::Lit(Lit::Str(crate::dates::LIST_BRANCH.into())), Expr::Lit(Lit::Bool(day_only))])
    };
    match e {
        Expr::Func(n, a) if n == "nullif" && a.first().is_some_and(|x| date_kind(x, sources).is_none()) => Some(branch(e)),
        Expr::Func(n, _) if n == crate::dates::GREATEST_DATE => Some(branch(e)),
        Expr::Func(n, a) if matches!(n.as_str(), "coalesce" | "ifnull") && a.first().is_some_and(|x| {
            let raw = match x { Expr::Cast { ty, e } if ty == "char" => &**e, _ => x };
            matches!(date_kind(raw, sources), Some(Kind::DateTime { .. }))
        }) => {
            let values = a.iter().map(|x| clock_on_day(x.clone(), sources)).collect();
            let value = Expr::Func(n.clone(), values);
            if a.iter().any(|x| matches!(date_kind(x, sources), Some(Kind::Time { .. }))) {
                Some(Expr::Func(crate::dates::FIT.into(), vec![value, Expr::Lit(Lit::Num("6".into())), Expr::Lit(Lit::Bool(true))]))
            } else {
                let how = if STRICT_WRITE.get() { Lit::Str(crate::dates::STRICT.into()) } else { Lit::Bool(true) };
                let stamp = Expr::Func(crate::dates::FIT.into(), vec![value, Expr::Lit(Lit::Num("6".into())), Expr::Lit(how)]);
                Some(branch(&stamp))
            }
        }
        Expr::Func(n, a) if n == "if" && a.len() == 3 => Some(Expr::Func(n.clone(),
            vec![a[0].clone(), branch(&a[1]), branch(&a[2])])),
        Expr::Case { operand, arms, otherwise } => Some(Expr::Case {
            operand: operand.clone(),
            arms: arms.iter().map(|(test, value)| (test.clone(), branch(value))).collect(),
            otherwise: otherwise.as_deref().map(|x| Box::new(branch(x))),
        }),
        Expr::Func(n, a) if matches!(n.as_str(), "least" | "greatest") && a.iter().any(|x| date_kind(x, sources).is_some()) => {
            let day = a.iter().any(|x| date_kind(x, sources) == Some(Kind::Date));
            let when = |x: &Expr| Expr::Func(crate::dates::FIT.into(), vec![x.clone(), Expr::Lit(Lit::Num("6".into())),
                Expr::Lit(if STRICT_WRITE.get() { Lit::Str(crate::dates::STRICT.into()) } else { Lit::Bool(true) })]);
            if day && a.iter().all(|x| date_kind(x, sources) == Some(Kind::Date)
                || n == "least" && num_kind(x, sources).is_some() || cell_of(x, sources).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Bit { .. }))) {
                let op = if n == "greatest" { crate::dates::GREATEST_DAY } else { crate::dates::LEAST_DAY };
                return Some(when(&Expr::Func(op.into(), a.clone())));
            }
            if a.iter().any(|x| matches!(date_kind(x, sources), Some(Kind::DateTime { .. })))
                && !a.iter().any(|x| matches!(date_kind(x, sources), Some(Kind::Time { .. }))) {
                let values = a.iter().map(|x| {
                    if whole::is_year(x, sources) { return branch(x); }
                    if n == "least" { return whole::string_arg(x, sources); }
                    when(&Expr::Cast { e: Box::new(x.clone()), ty: "char".into() })
                }).collect();
                return Some(branch(&when(&Expr::Func(n.clone(), values))));
            }
            None
        }
        _ => None,
    }
}

/// A constant as a TIME(fsp) column stores it; None for what is no time (the
/// two then compare as texts, as in MySQL).
fn time_lit(e: &Expr, fsp: u8) -> Option<Expr> {
    match e {
        Expr::Lit(Lit::Null) => Some(e.clone()),
        Expr::Lit(Lit::Str(t) | Lit::Num(t)) if !t.is_empty() && !crate::binfn::is_hex(e) => {
            let v = if matches!(e, Expr::Lit(Lit::Num(_))) { parse_number(t)? } else { Value::Text(t.clone()) };
            crate::dates::store_time(&v, fsp).ok().map(|t| Expr::Lit(Lit::Str(t)))
        }
        _ => None,
    }
}

fn time_us(e: Expr) -> Expr {
    Expr::Func(crate::dates::TIME_US.into(), vec![e])
}

/// The same of a text or number that is a time and no more; anything else that
/// is not NULL is a value that no time has.
fn time_only(e: Expr) -> Expr {
    Expr::Func(crate::dates::TIME_US.into(), vec![e, Expr::Lit(Lit::Bool(true))])
}

fn list_clock(e: Expr, sources: &Sources) -> Expr {
    if STRICT_WRITE.get() && reads_text(&e, sources) {
        Expr::Func(crate::dates::TIME_US.into(), vec![e, Expr::Lit(Lit::Str(crate::dates::STRICT.into()))])
    } else {
        time_only(e)
    }
}

/// All of them in microseconds, None if one is neither a time nor a constant
/// that is one.
fn as_times<'a>(all: impl Iterator<Item = &'a Expr>, sources: &Sources) -> Option<Vec<Expr>> {
    all.map(|e| match date_kind(e, sources) {
        Some(Kind::Time { .. }) => Some(time_us(e.clone())),
        _ if matches!(e, Expr::Subquery(q) if matches!(q.items.as_slice(), [SelItem::Expr(x @ Expr::Lit(Lit::Str(_)), _)] if time_lit(x, 6).is_none())) => None,
        _ if matches!(e, Expr::Subquery(_)) => Some(time_us(e.clone())),
        _ => time_lit(e, 6).map(time_us),
    })
    .collect()
}

/// A constant DOUBLE in an integer comparison rounds to nearest,
/// with the signed minimum on overflow.
fn double_as_integer(x: &Expr) -> Option<i64> {
    let Expr::Cast { ty, e } = x else { return None };
    if ty != "double" { return None; }
    let Expr::Lit(Lit::Num(n)) = &**e else { return None };
    let v = n.parse::<f64>().ok()?;
    Some(if v >= -(i64::MIN as f64) { i64::MIN } else { v.round_ties_even() as i64 })
}

/// A TIME compared as a DATETIME uses the session date at statement start.
/// Keep it in the expression so a prepared statement reads the execution date.
fn clock_on_day(x: Expr, sources: &Sources) -> Expr {
    if matches!(date_kind(&x, sources), Some(Kind::Time { .. })) {
        Expr::Func(crate::dates::TIME_TODAY.into(), vec![x])
    } else {
        x
    }
}

/// A binary constant supplies bytes to a TIME column. The conversion
/// happens before matching rows, including for an empty strict write.
fn check_clock_bytes(clock: &Expr, x: &Expr) -> Result<(), String> {
    if STRICT_WRITE.get() && crate::binfn::is_hex(x) {
        if let (Expr::Col(_, name), Expr::Lit(l)) = (clock, x) {
            let v = lit_value(l);
            if crate::dates::store_time(&v, 6).is_err() {
                let shown = crate::warn::shown(&v.to_text().unwrap_or_default());
                return Err(format!("Incorrect time value: '{shown}' for column '{name}' at row 1"));
            }
        }
    }
    Ok(())
}

/// A correlated column has been replaced by its value, but a
/// comparison must still distinguish it from a typed SQL literal.
fn temporal_constant(e: &Expr) -> bool {
    match e {
        Expr::Cast { e, .. } => matches!(**e, Expr::Lit(_)),
        Expr::Func(n, a) if matches!(n.as_str(), "date" | "timestamp" | "time") => a.iter().all(|x| matches!(x, Expr::Lit(_))),
        _ => false,
    }
}

/// A TIME (`a`) and what it is compared with: with a time or a constant that
/// is one, as times; with a date, as today at that time; with a number, as
/// the number hhmmss; with any other text, as text.
#[allow(clippy::type_complexity)]
fn time_pair(eq: bool, a: Expr, fsp: u8, b: Expr, kb: Option<Kind>, sources: &Sources, fit: &dyn Fn(Expr, &Kind) -> Result<Expr, String>) -> Result<(Expr, Expr), String> {
    let col = matches!(a, Expr::Col(..)) || matches!(&a, Expr::Func(n, _) if n == crate::eval::AS_COLUMN);
    // A temporal NULLIF retains the first argument's kind here.
    // Compare a date with today's clock just as for a date column.
    let kb = kb.or_else(|| match &b {
        Expr::Func(n, args) if n == "nullif" => args.first().and_then(|x| date_kind(x, sources)),
        _ => None,
    });
    match kb {
        Some(Kind::Time { fsp: f }) if eq && f == fsp && col && matches!(b, Expr::Col(..)) => return Ok((a, b)),
        Some(Kind::Time { .. }) => return Ok((time_us(a), time_us(b))),
        Some(_) => {
            let k = Kind::DateTime { fsp: 6 };
            if col && temporal_constant(&b) {
                return Ok((time_us(a), time_us(fit(b, &k)?)));
            }
            return Ok((fit(clock_on_day(a, sources), &k)?, fit(b, &k)?));
        }
        None => {}
    }
    if let (true, true, Some(t)) = (eq, col, time_lit(&b, fsp)) {
        return Ok((a, t));
    }
    if col && matches!(&b, Expr::Lit(Lit::Num(_))) && time_lit(&b, 6).is_some() {
        return Ok((time_us(a), time_us(b)));
    }
    let number = match &b {
        Expr::Lit(Lit::Num(_)) => !crate::binfn::is_hex(&b),
        Expr::Lit(Lit::Bool(_)) => true,
        Expr::Cast { ty, .. } => matches!(crate::eval::cast_kind(ty), Some(Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. })),
        // An IN list with an ENUM is expanded into equalities. A
        // numeric NULLIF still compares the full HHMMSS in each one.
        Expr::Func(n, args) if n == "nullif" => args.first().is_some_and(|x| date_kind(x, sources).is_none() && num_kind(x, sources).is_some()),
        b if subkinds::is_number(b) || num_kind(b, sources).is_some() => true,
        Expr::Binary(o, ..) => matches!(o.as_str(), "+" | "-" | "*" | "/" | "%" | "div" | "mod"),
        Expr::Unary(o, _) => *o == "-",
        Expr::Col(q, n) => locate(sources, q.as_deref(), n).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year | Kind::Bit { .. })),
        _ => false,
    };
    if number {
        return Ok((Expr::Func(crate::dates::TIME_NUM.into(), vec![a]), b));
    }
    // (Only a column reads a text as a time: TIME(x) < '9:30' compares texts.)
    if !col && subkinds::told(&a).is_none() && matches!(b, Expr::Lit(Lit::Str(_))) || subkinds::is_text(&b) {
        return Ok((a, b));
    }
    Ok(match as_times([&a, &b].into_iter(), sources) {
        Some(mut l) => {
            let b = l.pop().expect("two");
            (l.pop().expect("two"), b)
        }
        None => (a, b),
    })
}

// ---------- reading a table ----------

/// A narrowed read: byte ranges of the primary key (index None) or of one
/// index. Unnarrowed = the whole primary key range.
#[derive(Clone)]
struct Plan {
    index: Option<usize>,
    ranges: Vec<(Vec<u8>, Vec<u8>)>,
    /// How well it narrows: leading key parts given by equality, then
    /// whether a range follows, and whether it is one unique row.
    score: (usize, bool, bool),
    /// A part of the key is asked for its NULLs: they may be most of it.
    nulls: bool,
    /// An OR gives the ranges (nullor.rs): another way in the order asked for
    /// may be shorter.
    any: bool,
}

/// A condition on one column of the table being read.
enum Cond {
    Eq(Vec<Value>),
    /// IS NULL, or `<=>` with a NULL: the entries that hold one.
    Null,
    Range { lo: Option<(Value, bool)>, hi: Option<(Value, bool)> },
    /// Text keys that begin with these bytes.
    Begins(Vec<u8>),
    /// An OR: one of these holds, each with all of its own.
    Any(Vec<Vec<Cond>>),
    /// The whole condition is never true (of whatever column it is given).
    Never,
}

/// How the key of a text-like column stands to the values looked for.
#[derive(PartialEq)]
enum TextKey {
    /// Not text: numbers etc. go through `exact`.
    No,
    /// Keys are ordered differently from `compare` (JSON): never narrow.
    Never,
    /// The key is the value's bytes (BINARY and VARBINARY): an equality
    /// narrows, as for numbers; a range does not.
    Exact,
    /// The key is the text's form under the column's collation
    /// (TextMode::form): the same for equal texts, and in their order.
    Same,
    /// Dates and times: the text itself.
    Spaces,
}

fn has_members(kind: &Kind) -> bool {
    matches!(kind, Kind::Text { members: Some(_), .. })
}

fn text_key(kind: &Kind) -> TextKey {
    match kind {
        Kind::Text { .. } => TextKey::Same,
        Kind::Bytes { .. } => TextKey::Exact,
        Kind::Json => TextKey::Never,
        Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } => TextKey::Spaces,
        _ => TextKey::No,
    }
}

/// Key bytes (non-null marker, escaped form, no terminator) of a text looked
/// for in a column of `kind`; None when it cannot narrow.
fn text_form(v: &Value, kind: &Kind, prefix: Option<u32>) -> Option<Vec<u8>> {
    let Value::Text(t) = v else { return None };
    if let Kind::Text { mode, .. } = kind {
        let cut = prefix.and_then(|p| t.char_indices().nth(p as usize)).map_or(t.len(), |x| x.0);
        return Some(form_bytes(&mode.form(&t[..cut])));
    }
    let t = t.trim_end_matches(' ');
    // (The mark of the later of two hours is one of a time's own.)
    if t.bytes().any(|c| c < 0x20) && !(crate::zone::named() && crate::zone::is_later(v)) {
        return None;
    }
    Some(form_bytes(t))
}

fn form_bytes(f: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(f.len() + 3);
    out.push(1);
    for &b in f.as_bytes() {
        out.push(b);
        if b == 0 {
            out.push(0xff);
        }
    }
    out
}

/// The bytes of a key part in the order of the key: a descending one has
/// the complement of each.
fn turned(mut k: Vec<u8>, desc: bool) -> Vec<u8> {
    if desc {
        k.iter_mut().for_each(|b| *b = !*b);
    }
    k
}

/// A range of text forms (from `lo` on, below `hi`; None: open, without
/// NULLs) as the bytes of a key part. `hi` is never the start of a key.
fn text_range(lo: Option<Vec<u8>>, hi: Option<Vec<u8>>, desc: bool) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let lo = lo.unwrap_or(vec![1]);
    if !desc {
        return (Some(lo), hi);
    }
    (Some(hi.map_or(vec![0xFE], |h| prefix_end(&turned(h, true)))), Some(prefix_end(&turned(lo, true))))
}

/// What follows a text whose key may go on with spaces: a byte below '!'.
fn space_range(desc: bool) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    if desc { (Some(vec![0xDF]), None) } else { (Some(Vec::new()), Some(vec![0x21])) }
}

/// The value converted to the column's type, if that loses nothing (else
/// the column cannot be narrowed by it: compare semantics would differ).
fn exact(v: &Value, kind: &Kind) -> Option<Value> {
    if v.is_null() {
        return None;
    }
    if matches!(v, Value::Json(_)) {
        return None; // compared by JSON's rules, not the column's
    }
    let text_col = matches!(kind, Kind::Text { .. } | Kind::Json | Kind::Bytes { .. });
    if text_col != matches!(v, Value::Text(_) | Value::Bytes(_)) {
        return None;
    }
    let c = v.clone().sought(kind).ok()?;
    (compare(&c, v) == Some(std::cmp::Ordering::Equal)).then_some(c)
}

/// Conditions per column of table `si`, from `col op value` with the value
/// known now.
/// Is `e` (a query's) the expression `g` (a key's, its columns unqualified)?
/// `col(qualifier, name of e, name of g)` says whether two columns are one.
fn same_expr(e: &Expr, g: &Expr, col: &dyn Fn(Option<&str>, &str, &str) -> bool) -> bool {
    let s = |a: &Expr, b: &Expr| same_expr(a, b, col);
    let all = |a: &[Expr], b: &[Expr]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| s(x, y));
    match (e, g) {
        (Expr::Col(q, n), Expr::Col(_, m)) => col(q.as_deref(), n, m),
        (Expr::Unary(o, a), Expr::Unary(p, b)) => o == p && s(a, b),
        (Expr::Binary(o, a1, a2), Expr::Binary(p, b1, b2)) => o.eq_ignore_ascii_case(p) && s(a1, b1) && s(a2, b2),
        (Expr::Func(f, a), Expr::Func(h, b)) => f.eq_ignore_ascii_case(h) && all(a, b),
        (Expr::Cast { e: a, ty: t }, Expr::Cast { e: b, ty: u }) => t.eq_ignore_ascii_case(u) && s(a, b),
        (Expr::Json { e: a, path: p, unquote: u }, Expr::Json { e: b, path: q, unquote: v }) => p == q && u == v && s(a, b),
        (a, b) => a == b,
    }
}

fn conditions(si: usize, conds: &[Expr], sources: &Sources, bound: &Row, ctx: &mut Ctx) -> HashMap<usize, Vec<Cond>> {
    conditions_of(si, conds.iter().chain(sources[si].policy.iter().flatten()), sources, bound, false, ctx)
}

/// `arm`: they are of an arm of an OR. There two TIMESTAMPs are equal by the
/// clock (moments.rs tells the hours apart only where all must be true), so
/// a key looks for both moments of a time that is there twice.
fn conditions_of<'e>(si: usize, conds: impl Iterator<Item = &'e Expr>, sources: &Sources, bound: &Row, arm: bool, ctx: &mut Ctx) -> HashMap<usize, Vec<Cond>> {
    conditions_with(si, conds, sources, bound, arm, ctx, &|_| None)
}

fn conditions_with<'e, 'v>(si: usize, conds: impl Iterator<Item = &'e Expr>, sources: &Sources, bound: &Row, arm: bool, ctx: &mut Ctx, scalar: &dyn Fn(&Expr) -> Option<&'v Value>) -> HashMap<usize, Vec<Cond>> {
    let mut by_col: HashMap<usize, Vec<Cond>> = HashMap::new();
    // (RAND() and UUID() have another value for each row: no key.)
    let known = |e: &Expr| scalar(e).is_some() || join::pure(e) && refs(e, sources).is_some_and(|r| r.iter().all(|&x| x < si));
    // A column, or the expression a key on an expression holds
    // (WHERE LOWER(v) = 'a' reads KEY ((LOWER(v)))).
    let colof = |e: &Expr| match e {
        Expr::Col(q, n) => locate(sources, q.as_deref(), n).filter(|(s, _)| *s == si).map(|(_, c)| c),
        _ => sources[si].def.columns.iter().position(|c| {
            sources[si].def.trusted && c.name.starts_with(crate::catalog::HIDDEN_EXPR) && c.generated.as_ref().is_some_and(|(g, _)| same_expr(e, g, &|q, n, m| n.eq_ignore_ascii_case(m) && locate(sources, q, n).is_some_and(|(s, _)| s == si)))
        }),
    };
    let look = |q: Option<&str>, n: &str| value_in(sources, bound, q, n);
    let val = |e: &Expr, ctx: &mut Ctx| {
        if let Some(v) = scalar(e) {
            return Some(v.clone());
        }
        let of = |ctx: &mut Ctx| eval(e, &|q, n| value_in(sources, bound, q, n).or_else(|| n.starts_with("@@").then(|| system_variable(n)).flatten()), ctx);
        // (Of no row: said once, as the scan's tests say it. Of an outer
        // row: for each.)
        let mut of_row = false;
        walk(e, &mut |x| of_row |= matches!(x, Expr::Col(..)));
        if of_row { of(ctx) } else { ahead(ctx, of) }.ok()
    };
    // (Nor may a strict write pass a row that must refuse it.)
    let heed = sources.calm.get() || !STRICT_WRITE.get() && ctx.div0.is_none();
    for c in conds {
        match c {
            // (What a constant in it warns of is said where rows are read.)
            Expr::Unary("not", _) | Expr::Binary(..) if heed && (matches!(c, Expr::Unary(..)) || matches!(c, Expr::Binary(op, ..) if op == "or")) => {
                let leaf = |e: &Expr, ctx: &mut Ctx| nullor::trial(ctx, |ctx| conditions_with(si, std::iter::once(e), sources, bound, true, ctx, scalar)).0;
                for (col, said) in nullor::said(c, si, sources, ctx, &leaf) {
                    by_col.entry(col).or_default().extend(said);
                }
            }
            // (A date of zeros is NULL to MySQL where this is all that is asked.)
            Expr::Is { e, what: Lit::Null, not: false } if heed && matches!(**e, Expr::Col(..)) && colof(e).is_some_and(|c| nullor::never_null(&sources[si], c) && (arm || !matches!(sources[si].def.columns[c].kind, Kind::Date | Kind::DateTime { .. }))) => {
                by_col.entry(0).or_default().push(Cond::Never);
            }
            // Only an ordering constraint. A deleted_at IS NULL slot
            // between org and created_at is constant for every hit.
            Expr::Is { e, what: Lit::Null, not: false } if si == 0 && ctx.more.searches.is_some() => {
                if let Some(col) = colof(e).filter(|&c| sources[si].def.columns[c].nullable) {
                    by_col.entry(col).or_default().push(Cond::Eq(vec![Value::Null]));
                }
            }
            // (Of a column that may hold one: a date of zeros IS NULL too,
            // where there is none.)
            Expr::Is { e, what: Lit::Null, not: false } => {
                if let Some(col) = colof(e).filter(|&c| sources[si].def.columns[c].nullable) {
                    by_col.entry(col).or_default().push(Cond::Null);
                }
            }
            Expr::Binary(op, a, b) if matches!(op.as_str(), "=" | "<=>" | "<" | "<=" | ">" | ">=") => {
                let equal = matches!(op.as_str(), "=" | "<=>");
                let (col, other, flip) = match (colof(a), colof(b)) {
                    (Some(c), _) if known(b) => (c, b, false),
                    (_, Some(c)) if known(a) => (c, a, true),
                    _ => continue,
                };
                // A key of the bytes serves only a comparison of the bytes
                // (bin_col = 'a' COLLATE utf8mb4_0900_ai_ci matches 'A').
                if !crate::eval::serves(&sources[si].def.columns[col].kind, &[a, b], equal, ctx) {
                    continue;
                }
                // (In a key a TIMESTAMP finds its own moment.)
                let own = if equal && !arm && sources[si].def.columns[col].stamp { crate::zone::sought(other, &look) } else { None };
                // (One that is there twice, found by what is no TIMESTAMP,
                // is both; a range goes to the later: P286, P302.)
                let twice = own.is_none() && sources[si].def.columns[col].stamp && crate::zone::named();
                let Some(v) = own.or_else(|| val(other, ctx).map(|v| if twice { crate::zone::clock(v) } else { v })) else { continue };
                let (later, end) = if twice { (crate::zone::later(&v), crate::zone::range_end(&v)) } else { (None, None) };
                if v.is_null() && op == "<=>" {
                    // (Of the row of a table before it: the NULLs may be most
                    // of this one, for each such row. They are held once.)
                    if si > 0 && refs(other, sources).is_some_and(|r| !r.is_empty()) {
                        continue;
                    }
                    by_col.entry(col).or_default().push(Cond::Null);
                    continue;
                }
                if v.is_null() {
                    // col = NULL / col < NULL is never true.
                    by_col.entry(col).or_default().push(Cond::Eq(Vec::new()));
                    continue;
                }
                let op = if flip {
                    match op.as_str() {
                        "<" => ">",
                        "<=" => ">=",
                        ">" => "<",
                        ">=" => "<=",
                        o => o,
                    }
                } else {
                    op.as_str()
                };
                let cond = match op {
                    "=" | "<=>" => Cond::Eq(std::iter::once(v).chain(later).collect()),
                    "<" => Cond::Range { lo: None, hi: Some((end.unwrap_or(v), false)) },
                    "<=" => Cond::Range { lo: None, hi: Some((end.unwrap_or(v), true)) },
                    ">" => Cond::Range { lo: Some((v, false)), hi: None },
                    _ => Cond::Range { lo: Some((v, true)), hi: None },
                };
                by_col.entry(col).or_default().push(cond);
            }
            Expr::In { e, list, not: false } => {
                let Some(col) = colof(e) else { continue };
                if !list.iter().all(&known) {
                    continue;
                }
                if !crate::eval::serves(&sources[si].def.columns[col].kind, &std::iter::once(e.as_ref()).chain(list).collect::<Vec<_>>(), true, ctx) {
                    continue;
                }
                let vals: Option<Vec<Value>> = list.iter().map(|x| val(x, ctx)).collect();
                let Some(mut vals) = vals else { continue };
                if sources[si].def.columns[col].stamp && crate::zone::named() {
                    vals = vals.into_iter().map(crate::zone::clock).collect();
                    vals.extend(vals.clone().iter().filter_map(crate::zone::later));
                }
                by_col.entry(col).or_default().push(Cond::Eq(vals.into_iter().filter(|v| !v.is_null()).collect()));
            }
            Expr::Between { e, lo, hi, not: false } => {
                let Some(col) = colof(e) else { continue };
                if !(known(lo) && known(hi)) {
                    continue;
                }
                // (Under another collation it is not one range of the key's.)
                if !crate::eval::serves(&sources[si].def.columns[col].kind, &[e, lo, hi], false, ctx) {
                    continue;
                }
                let (Some(mut l), Some(mut h)) = (val(lo, ctx), val(hi, ctx)) else { continue };
                if sources[si].def.columns[col].stamp && crate::zone::named() {
                    (l, h) = (crate::zone::clock(l), crate::zone::clock(h));
                    h = crate::zone::range_end(&h).unwrap_or(h);
                }
                by_col.entry(col).or_default().push(Cond::Range { lo: Some((l, true)), hi: Some((h, true)) });
            }
            // s LIKE 'dev%': every match begins with 'dev' in the form the key
            // holds, and so does every key of a range from 'dev' to 'dev'.
            Expr::Like { e, pat, not: false } => {
                let Some(col) = colof(e).filter(|c| matches!(&sources[si].def.columns[*c].kind, Kind::Text { members: None, .. })) else { continue };
                let kind = &sources[si].def.columns[col].kind;
                let (Kind::Text { mode, .. }, true) = (kind, crate::eval::serves(kind, &[e, pat], false, ctx)) else { continue };
                let Some(Value::Text(p)) = Some(pat).filter(|p| known(p)).and_then(|p| val(p, ctx)) else { continue };
                let start: String = p.chars().take_while(|c| !matches!(c, '%' | '_' | '\\')).collect();
                let start = mode.form_start(&start);
                if !start.is_empty() {
                    by_col.entry(col).or_default().push(Cond::Begins(form_bytes(&start)));
                }
            }
            _ => {}
        }
    }
    by_col
}

/// Can keys of this kind stand in for ORDER BY? Not ENUM and SET, bytes, JSON,
/// or TIME (negative and three-digit hours).
fn orders(kind: &Kind) -> bool {
    matches!(kind, Kind::Text { members: None, .. } | Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year | Kind::Bit { .. } | Kind::Date | Kind::DateTime { .. })
}

/// A key whose entries are already in the order asked for (columns and
/// whether descending), so a LIMIT can stop reading: its leading parts fixed
/// by equality, then the ORDER BY columns. Returns the plan, reading
/// backwards if true. `conds`: how many conditions there are (0: what they
/// refuse is not to be thought of). `want`: so many rows are enough.
#[allow(clippy::too_many_arguments)]
fn ordered_plan(t: &TableDef, by_col: &HashMap<usize, Vec<Cond>>, order: &[(usize, bool)], conds: usize, want: u64, usual: Option<&Plan>, rd: &dyn Reader, rule: &HintRule) -> Option<(Plan, bool)> {
    let filtered = conds > 0;
    let mut best: Option<(Plan, bool)> = None;
    'keys: for which in std::iter::once(None).chain(t.seen().map(|(i, _)| Some(i))) {
        if !rule.allows(which) { continue; }
        let (mut pre, mut parts) = match which {
            None => (prefix(t.id, 0), t.pk.clone()),
            Some(i) => (prefix(t.id, t.indexes[i].id), t.indexes[i].parts.clone()),
        };
        // Other index entries end with the primary key.
        if which.is_some_and(|i| t.indexes[i].then_by_pk()) {
            parts.extend(t.pk.iter().cloned());
        }
        let mut fixed: Vec<usize> = Vec::new();
        let mut nulls = false;
        for p in &parts {
            let kind = &t.columns[p.col].kind;
            let Some(v) = by_col.get(&p.col).and_then(|cs| cs.iter().find_map(|c| match c {
                Cond::Eq(v) if v.len() == 1 => Some(&v[0]),
                Cond::Null => Some(&Value::Null),
                _ => None,
            })) else { break };
            if p.prefix.is_some() {
                break;
            }
            if v.is_null() {
                key_encode(&mut pre, v, kind, None, p.desc);
                fixed.push(p.col);
                nulls = true;
                continue;
            }
            match text_key(kind) {
                TextKey::Never => break,
                TextKey::No | TextKey::Exact => {
                    let Some(v) = exact(v, kind) else { break };
                    key_encode(&mut pre, &v, kind, None, p.desc);
                }
                tk => {
                    let Some(f) = text_form(v, kind, None) else { break };
                    pre.extend(turned(f, p.desc));
                    // Values that differ in trailing spaces only are other keys.
                    let (mut s, mut e) = (pre.clone(), pre.clone());
                    if p.desc {
                        s.push(0xDF);
                        e.extend_from_slice(&[0xFF, 0xFE]);
                    } else {
                        s.extend_from_slice(&[0, 2]);
                        e.push(0x21);
                    }
                    if tk == TextKey::Spaces && !rd.scan(&s, &e, 1).is_empty() {
                        continue 'keys;
                    }
                    pre.extend(turned(vec![0, 1], p.desc));
                }
            }
            fixed.push(p.col);
        }
        // The rest of ORDER BY must be the next parts, all in one direction.
        let mut next = parts[fixed.len()..].iter();
        let mut back = None;
        let mut first: Option<&Part> = None;
        for (col, desc) in order.iter().filter(|(c, _)| !fixed.contains(c)) {
            let Some(p) = next.next().filter(|p| p.col == *col && p.prefix.is_none() && orders(&t.columns[p.col].kind)) else { continue 'keys };
            if *back.get_or_insert(*desc != p.desc) != (*desc != p.desc) {
                continue 'keys;
            }
            first = first.or(Some(p));
        }
        // Bounds on the first of them. Wider is fine: rows are checked again.
        let (mut lo, mut hi) = (pre.clone(), prefix_end(&pre));
        let mut range = false;
        if let Some(p) = first {
            let kind = &t.columns[p.col].kind;
            let key = |v: &Value| -> Option<Vec<u8>> {
                if text_key(kind) != TextKey::No {
                    return text_form(v, kind, None);
                }
                let mut k = Vec::new();
                key_encode(&mut k, &exact(v, kind)?, kind, None, false);
                Some(k)
            };
            let (mut low, mut high): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
            for c in by_col.get(&p.col).into_iter().flatten() {
                if let Cond::Begins(k) = c {
                    low = low.max(Some(k.clone()));
                    high = Some(high.map_or(prefix_end(k), |h: Vec<u8>| h.min(prefix_end(k))));
                }
                let Cond::Range { lo: l, hi: h } = c else { continue };
                if let Some(k) = l.as_ref().and_then(|(v, _)| key(v)) {
                    low = low.max(Some(k));
                }
                if let Some(k) = h.as_ref().and_then(|(v, _)| key(v)).map(|k| prefix_end(&k)) {
                    high = Some(high.map_or(k.clone(), |h| h.min(k)));
                }
            }
            if low.is_some() || high.is_some() {
                range = true;
                let (from, to) = text_range(low, high, p.desc);
                lo = [&pre[..], &from.unwrap_or_default()].concat();
                hi = to.map_or(hi, |to| [&pre[..], &to].concat());
            }
        }
        let score = (fixed.len(), range, false);
        let good = match usual {
            // Nothing narrows: walking the rows themselves costs no more than
            // the full read; walking an index does if most rows are refused.
            // (By NULLs that are too many to narrow: if no row is refused.)
            None => which.is_none() || !filtered || nulls && conds == fixed.len(),
            // (Beside ranges of an OR: if that is not sooner sorted, below.)
            Some(u) => !u.score.2 && (score.0, score.1 || u.any) >= (u.score.0, u.score.1),
        };
        let plan = Plan { index: which, ranges: vec![(lo, hi)], score, nulls, any: false };
        let better = |b: &Plan| match usual {
            // The rows themselves, unless most are passed for nothing.
            None if nulls && b.index.is_none() && score.0 > 0 => want <= PAGE as u64 && part_of(t, &plan, rd).is_some_and(|x| x < 0.5),
            // As many conditions: the key that holds fewer rows for them.
            _ => score > b.score || score == b.score && score.0 > 0 && !within(t, &plan, b) && part_of(t, &plan, rd).zip(part_of(t, b, rd)).is_some_and(|(x, y)| x < y),
        };
        if good && best.as_ref().is_none_or(|(b, _)| better(b)) {
            best = Some((plan, back.unwrap_or(false)));
        }
    }
    best.filter(|(p, _)| usual.is_none_or(|u| u.index == p.index && !u.any || !sorts_sooner(t, u, p, want, rd)))
}

/// About how many bytes an entry of an index takes.
const ENTRY: f64 = 24.0;

/// Does the plan find so few rows that they are read and sorted before
/// `want` of them are met on the way along another key? (As often there as
/// anywhere; a doubt is for the way in order.)
fn sorts_sooner(t: &TableDef, u: &Plan, along: &Plan, want: u64, rd: &dyn Reader) -> bool {
    let Some(i) = u.index.filter(|_| u.any || !within(t, u, along)) else { return false };
    let (Some(part), Some(way), Some(all)) = (part_of(t, u, rd), part_of(t, along, rd), rough_all(t, Some(i), rd)) else { return false };
    let entries = all as f64 / ENTRY;
    let found = (part * entries).max(1.0);
    let walked = (want as f64 * entries / found).min(way * entries);
    walked > 2.0 * found && finds_few(t, u, rd)
}

/// Does `q` look for all that `p` looks for, in no more pieces? Then `p` finds
/// every row that `q` finds, and where the store says less of its key, in whole
/// blocks, that is chance. (The rows themselves can be read for less than an
/// index that finds fewer: they count only when both look for the same.)
fn within(t: &TableDef, p: &Plan, q: &Plan) -> bool {
    let by = |p: &Plan| -> Option<(Vec<usize>, Option<usize>)> {
        // (The primary key ends every entry of an index.)
        let own = p.index.map_or(&[][..], |i| &t.indexes[i].parts[..]);
        let parts: Vec<&Part> = own.iter().chain(t.pk.iter().filter(|k| own.iter().all(|x| x.col != k.col))).collect();
        let used = parts.get(..p.score.0 + usize::from(p.score.1))?;
        if used.iter().any(|x| x.prefix.is_some()) { return None; }
        let (eq, range) = used.split_at(p.score.0);
        Some((eq.iter().map(|x| x.col).collect(), range.first().map(|x| x.col)))
    };
    let (Some((a, x)), Some((b, y))) = (by(p), by(q)) else { return false };
    let all = a.iter().all(|c| b.contains(c)) && x.is_none_or(|c| y == Some(c) || b.contains(&c));
    let same = a.len() == b.len() && x == y;
    (!a.is_empty() || x.is_some()) && all && (same || p.index.is_some() && q.ranges.len() <= p.ranges.len())
}

fn rough_all(t: &TableDef, index: Option<usize>, rd: &dyn Reader) -> Option<u64> {
    let base = prefix(t.id, index.map_or(0, |i| t.indexes[i].id));
    rd.rough(&base, &prefix_end(&base)).filter(|&n| n > 0)
}

/// What part of its key a plan reads, from the store's block index in memory.
/// None: not known.
fn part_of(t: &TableDef, p: &Plan, rd: &dyn Reader) -> Option<f64> {
    let total = rough_all(t, p.index, rd)?;
    let read = if let [(a, b)] = &p.ranges[..] { rd.rough(a, b)? } else {
        merge_ranges(&p.ranges).iter().try_fold(0u64, |sum, (a, b)| rd.rough(a, b).map(|n| sum.saturating_add(n)))?
    };
    Some(read as f64 / total as f64)
}

/// Do the NULLs a plan asks for make it read so much of its key that they
/// narrow nothing? Counted are the blocks that surely lie within the range. Of
/// a key of a few blocks those that it only begins or ends in say most: half.
fn mostly_null(t: &TableDef, p: &Plan, rd: &dyn Reader) -> bool {
    let Some(most) = part_of(t, p, rd) else { return false };
    let inside = merge_ranges(&p.ranges).iter().map(|(a, b)| rd.inside(a, b)).sum::<Option<u64>>();
    let least = inside.zip(rough_all(t, p.index, rd)).map_or(most, |(n, all)| n as f64 / all as f64);
    (if most - least > 0.25 { (most + least) / 2.0 } else { least }) * 12.0 > 1.0
}

/// The key that serves these conditions best, by what the store says of the
/// keys where there is a choice. NULLs that are much of a key narrow nothing:
/// then it is the plan of the other conditions.
fn chosen(src: &Source, by_col: &HashMap<usize, Vec<Cond>>, rd: &dyn Reader) -> Option<Plan> {
    let hint = &src.hints[0];
    let pick = |nulls: bool| plan_from_allowed_with(&src.def, by_col, |i| hint.allows(i), nulls, false, Some(rd).filter(|_| !hint.hinted));
    let p = pick(true)?;
    // (Of a table under policies the store says nothing: as before.)
    if p.nulls && !hint.force && (src.policy.is_some() || mostly_null(&src.def, &p, rd)) { pick(false) } else { Some(p) }
}

fn plan_for(src: &Source, si: usize, conds: &[Expr], sources: &Sources, bound: &Row, ctx: &mut Ctx) -> Option<Plan> {
    if let Some(p) = settled::by_id(src, si, conds, sources) {
        if crate::template::checking() {
            settled::same_plan(&p, plan_from_allowed(&src.def, &conditions(si, conds, sources, bound, ctx), |i| src.hints[0].allows(i)), conds);
        }
        return Some(p);
    }
    plan_from_allowed(&src.def, &conditions(si, conds, sources, bound, ctx), |i| src.hints[0].allows(i))
}

fn plan_for_cost(src: &Source, si: usize, conds: &[Expr], sources: &Sources, bound: &Row, rd: &dyn Reader, ctx: &mut Ctx) -> Option<Plan> {
    if let Some(p) = settled::by_id(src, si, conds, sources).filter(|_| ctx.more.searches.is_none()) {
        if crate::template::checking() {
            settled::same_plan(&p, chosen(src, &conditions(si, conds, sources, bound, ctx), rd), conds);
        }
        return Some(p);
    }
    let by_col = conditions(si, conds, sources, bound, ctx);
    let usual = chosen(src, &by_col, rd);
    if ctx.more.searches.is_some() {
        search::choose(src, si, conds, sources, rd, ctx, usual)
    } else {
        usual
    }
}

/// `plan_for`, but None where the plan would read so much of an index that
/// reading the rows as they lie costs less: each entry leads to a row
/// elsewhere, some four times the work of a row read in passing.
fn plan_worth(src: &Source, si: usize, conds: &[Expr], sources: &Sources, bound: &Row, rd: &dyn Reader, ctx: &mut Ctx) -> Option<Plan> {
    plan_for_cost(src, si, conds, sources, bound, rd, ctx).filter(|p| worth_range(src, p, conds, sources, rd))
}

fn worth_range(src: &Source, p: &Plan, conds: &[Expr], sources: &Sources, rd: &dyn Reader) -> bool {
    src.hints[0].force || !too_wide(&src.def, p, rd) || cover::worth(src, p, conds, sources, rd)
}

/// An index of fewer bytes is read either way in no time (some 20,000
/// entries on disk, 4,000 in memory).
const WIDE_FROM: u64 = 300_000;

/// Rows of up to this many bytes are sorted in memory at once.
const FEW: u64 = 4 << 20;

/// Does the plan find so few rows that sorting them costs less than walking
/// the table in the order asked for? (A size that is not known: as if few,
/// the plan is by a key.)
fn finds_few(t: &TableDef, p: &Plan, rd: &dyn Reader) -> bool {
    let all = |id| rd.about(&prefix(t.id, id), &prefix_end(&prefix(t.id, id)));
    let read: Option<u64> = merge_ranges(&p.ranges).iter().map(|(a, b)| rd.about(a, b)).sum();
    let (Some(read), Some(rows)) = (read, all(0)) else { return true };
    let part = match p.index.map(|i| all(t.indexes[i].id)) {
        None => read as f64,
        Some(index) => read as f64 / index.unwrap_or(0).max(1) as f64 * rows as f64,
    };
    part <= FEW as f64
}

/// Does the plan read so much of an index that the table is read sooner?
fn too_wide(t: &TableDef, p: &Plan, rd: &dyn Reader) -> bool {
    let Some(ix) = p.index.map(|i| &t.indexes[i]) else { return false };
    if ix.fulltext { return false; } // costed against ordinary plans in search::choose
    let all = |id| {
        let start = prefix(t.id, id);
        rd.about(&start, &prefix_end(&start))
    };
    let Some(index) = all(ix.id).filter(|&n| n >= WIDE_FROM) else { return false };
    let read: u64 = merge_ranges(&p.ranges).iter().filter_map(|(a, b)| rd.about(a, b)).sum();
    // Measured: a row by the index costs as much as some 20 on the way
    // through the table when that has all threads for itself, 8 when it has
    // one (MySQL turns at 10 to 15 %): in between, so that a plan does not
    // depend on who else is there. A text is folded to be compared, which
    // makes that way dearer (P307), and so do large rows: more than 40 times
    // their index entry, some 600 bytes (P310); over a third of the table it is
    // read whole at any width (P320).
    let texts = ix.parts.first().is_some_and(|x| matches!(t.columns[x.col].kind, Kind::Text { mode: TextMode::Folded(_), .. }));
    let worth = if texts { 8.0 } else { 12.0 };
    let part = read as f64 / index as f64;
    part * worth > 1.0 && (part * 3.0 > 1.0 || part * worth > all(0).map_or(0.0, |rows| rows as f64 / index as f64 / 40.0))
}

/// From where to where in one part of a key the values lie that the ranges
/// among `conds` allow (None: open), without NULLs. Of numbers the bounds as
/// given; of texts and dates from the low form (inclusive whatever was asked)
/// to past every key starting with the high form: rows are checked again.
#[allow(clippy::type_complexity)]
fn part_range<'c>(conds: impl Iterator<Item = &'c Cond>, kind: &Kind, desc: bool) -> Option<(Option<Vec<u8>>, Option<Vec<u8>>)> {
    let tk = text_key(kind);
    if matches!(tk, TextKey::Never | TextKey::Exact) {
        return None;
    }
    if tk != TextKey::No {
        let (mut lo, mut hi): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
        for c in conds {
            if let Cond::Begins(k) = c {
                lo = lo.max(Some(k.clone()));
                hi = Some(hi.map_or(prefix_end(k), |h| h.min(prefix_end(k))));
            }
            if let Cond::Range { lo: l, hi: h } = c {
                if let Some((v, _)) = l {
                    lo = lo.max(Some(text_form(v, kind, None)?));
                }
                if let Some((v, _)) = h {
                    let e = prefix_end(&text_form(v, kind, None)?);
                    hi = Some(hi.map_or(e.clone(), |h| h.min(e)));
                }
            }
        }
        return (lo.is_some() || hi.is_some()).then(|| text_range(lo, hi, desc));
    }
    // The tightest bounds given.
    let (mut lo, mut hi): (Option<(Value, bool)>, Option<(Value, bool)>) = (None, None);
    for c in conds {
        if let Cond::Range { lo: l, hi: h } = c {
            if let Some(l) = l {
                lo = match lo {
                    Some(x) if compare(&x.0, &l.0) != Some(std::cmp::Ordering::Less) => Some(x),
                    _ => Some(l.clone()),
                };
            }
            if let Some(h) = h {
                hi = match hi {
                    Some(x) if compare(&x.0, &h.0) != Some(std::cmp::Ordering::Greater) => Some(x),
                    _ => Some(h.clone()),
                };
            }
        }
    }
    if lo.is_none() && hi.is_none() {
        return None;
    }
    let enc = |b: Option<(Value, bool)>| -> Option<Option<(Vec<u8>, bool)>> {
        let Some((v, incl)) = b else { return Some(None) };
        let mut k = Vec::new();
        key_encode(&mut k, &exact(&v, kind)?, kind, None, desc);
        Some(Some((k, incl)))
    };
    let (l, h) = (enc(lo)?, enc(hi)?);
    Some(if desc {
        // Every byte is the complement: the greatest comes first, from 0xFE
        // on, and NULLs (0xFF) last.
        (Some(h.map_or(vec![0xFE], |(k, incl)| if incl { k } else { prefix_end(&k) })),
         Some(l.map_or(vec![0xFF], |(k, incl)| if incl { prefix_end(&k) } else { k })))
    } else {
        // No lower bound: skip NULLs (they compare false), which encode as 0.
        (Some(l.map_or(vec![1], |(k, incl)| if incl { k } else { prefix_end(&k) })),
         h.map(|(k, incl)| if incl { prefix_end(&k) } else { k }))
    })
}

fn plan_from(t: &TableDef, by_col: &HashMap<usize, Vec<Cond>>) -> Option<Plan> {
    plan_from_allowed(t, by_col, |_| true)
}

fn plan_from_allowed(t: &TableDef, by_col: &HashMap<usize, Vec<Cond>>, allows: impl Fn(Option<usize>) -> bool) -> Option<Plan> {
    plan_from_allowed_with(t, by_col, allows, true, false, None)
}

/// `by_nulls`: a key may be read for its NULLs. `by_or`: also where an OR is all
/// that the key is asked for.
fn plan_from_allowed_with(t: &TableDef, by_col: &HashMap<usize, Vec<Cond>>, allows: impl Fn(Option<usize>) -> bool, by_nulls: bool, by_or: bool, rd: Option<&dyn Reader>) -> Option<Plan> {
    if by_col.is_empty() {
        return None;
    }
    // Candidate keys: primary key (None), then each index.
    let mut best: Option<(usize, bool, bool, Plan)> = None; // (eq parts, range, unique full, plan)
    let mut choices = Vec::new();
    if by_col.values().flatten().any(|c| matches!(c, Cond::Never)) {
        return Some(Plan { index: None, ranges: Vec::new(), score: (usize::MAX, false, true), nulls: false, any: false });
    }
    let keys: Vec<(Option<usize>, &[Part], bool)> = std::iter::once((None, t.pk.as_slice(), true)).chain(t.seen().map(|(i, ix)| (Some(i), ix.parts.as_slice(), ix.unique))).collect();
    'keys: for (which, parts, unique) in keys {
        if !allows(which) { continue; }
        let base = match which {
            None => prefix(t.id, 0),
            Some(i) => prefix(t.id, t.indexes[i].id),
        };
        let mut prefixes: Vec<Vec<u8>> = vec![base];
        let mut eqs = 0;
        // (A unique key holds as many NULLs as there are.)
        let mut nulls = false;
        let mut range: Option<(Option<Vec<u8>>, Option<Vec<u8>>)> = None;
        // The range only allows for trailing spaces: an equality, really.
        let mut spaces = false;
        // Those of an OR: one or more.
        let mut several: Option<Vec<(Vec<u8>, Option<Vec<u8>>)>> = None;
        let (mut any, mut alone) = (false, false);
        for p in parts {
            let kind = &t.columns[p.col].kind;
            let conds = by_col.get(&p.col);
            let eq = conds.and_then(|cs| cs.iter().find_map(|c| if let Cond::Eq(v) = c { Some(v) } else { None }));
            let tk = text_key(kind);
            if let Some(vals) = eq.filter(|v| v.is_empty()) {
                let _ = vals;
                // Never true: an empty read.
                let plan = Plan { index: which, ranges: Vec::new(), score: (usize::MAX, false, true), nulls: false, any: false };
                best = Some((usize::MAX, false, true, plan));
                break 'keys;
            }
            if tk == TextKey::Never {
                break;
            }
            if by_nulls && eq.is_none() && conds.is_some_and(|cs| cs.iter().any(|c| matches!(c, Cond::Null))) {
                // One byte, whatever the type, its prefix and its spaces.
                prefixes.iter_mut().for_each(|k| key_encode(k, &Value::Null, kind, None, p.desc));
                (eqs, nulls) = (eqs + 1, true);
                continue;
            }
            if let Some(cs) = conds.filter(|cs| eq.is_none() && p.prefix.is_none() && cs.iter().any(|c| matches!(c, Cond::Any(_)))) {
                let Some((pieces, points)) = nullor::pieces(cs, &t.columns[p.col], p.desc).filter(|x| prefixes.len() * x.0.len() <= 1000) else { break };
                // (With nothing before it or beside it that is for anyof.rs,
                // unless there is another key to be compared with.)
                (any, alone) = (true, alone || eqs == 0 && !cs.iter().any(|c| matches!(c, Cond::Range { .. } | Cond::Begins(_))));
                if points {
                    prefixes = prefixes.iter().flat_map(|pre| pieces.iter().map(move |(k, _)| [&pre[..], k].concat())).collect();
                    eqs += 1;
                    continue;
                }
                several = Some(pieces);
                break;
            }
            if tk == TextKey::Exact && (p.prefix.is_some() || eq.is_none()) {
                break;
            }
            if !matches!(tk, TextKey::No | TextKey::Exact) {
                // Text: equal under its collation = the same form. Of a time
                // read every key that starts with it followed by a byte below
                // '!' (spaces, the terminator); rows are re-checked anyway.
                if let Some(vals) = eq {
                    let forms: Option<Vec<Vec<u8>>> = vals.iter().map(|v| text_form(v, kind, p.prefix)).collect();
                    let Some(forms) = forms else { break };
                    if prefixes.len() * forms.len() > 1000 {
                        break;
                    }
                    let whole = tk == TextKey::Same;
                    prefixes = prefixes.iter().flat_map(|pre| forms.iter().map(move |f| {
                        let mut k = pre.clone();
                        let mut f = f.clone();
                        if whole {
                            f.extend_from_slice(&[0, 1]);
                        }
                        k.extend(turned(f, p.desc));
                        k
                    })).collect();
                    eqs += 1;
                    if whole {
                        if p.prefix.is_some() {
                            break; // (as below)
                        }
                        continue;
                    }
                    range = Some(space_range(p.desc));
                    spaces = true;
                    break;
                }
                if p.prefix.is_none() {
                    range = part_range(conds.into_iter().flatten(), kind, p.desc);
                }
                break;
            }
            if let Some(vals) = eq {
                let exacts: Option<Vec<Value>> = vals.iter().map(|v| exact(v, kind)).collect();
                let Some(exacts) = exacts else { break };
                if prefixes.len() * exacts.len() > 1000 {
                    break;
                }
                let mut next = Vec::new();
                for pre in &prefixes {
                    for v in &exacts {
                        let mut k = pre.clone();
                        key_encode(&mut k, v, kind, p.prefix, p.desc);
                        next.push(k);
                    }
                }
                prefixes = next;
                eqs += 1;
                if p.prefix.is_some() {
                    break; // a prefix part narrows but nothing after it does
                }
                continue;
            }
            if p.prefix.is_some() {
                break;
            }
            range = part_range(conds.into_iter().flatten(), kind, p.desc);
            break;
        }
        if eqs == 0 && range.is_none() && several.is_none() {
            continue;
        }
        let full_unique = unique && eqs == parts.len() && !nulls && !any;
        let ranged = range.is_some() || several.is_some();
        let several = several.unwrap_or_else(|| vec![range.map_or((Vec::new(), None), |(lo, hi)| (lo.unwrap_or_default(), hi))]);
        let mut ranges = Vec::with_capacity(prefixes.len() * several.len());
        for pre in &prefixes {
            for (lo, hi) in &several {
                let end = hi.as_ref().map_or_else(|| prefix_end(pre), |h| [&pre[..], h].concat());
                ranges.push(([&pre[..], lo].concat(), end));
            }
        }
        let score = (eqs, ranged, full_unique);
        let better = match &best {
            None => true,
            Some((e, r, u, _)) => (score.2 && !*u) || (score.2 == *u && (score.0, score.1) > (*e, *r)),
        };
        let plan = Plan { index: which, ranges, score: (eqs, ranged && !spaces, full_unique), nulls, any };
        if rd.is_some() { choices.push(plan.clone()); }
        if better && (by_or || !alone) { best = Some((eqs, ranged, full_unique, plan)); }
    }
    let old = best.map(|b| b.3)?;
    let Some(rd) = rd.filter(|_| !old.score.2 && choices.len() > 1) else { return Some(old) };
    // Only in-memory block indexes are consulted here. A missing estimate
    // keeps the old choice. What a transaction wrote itself is not in it.
    let cost = |p: &Plan| -> Option<f64> {
        // Secondary entries require a separate row lookup. Fractions make
        // different key widths comparable; the table bytes cancel out. (The
        // same for every reader, or EXPLAIN would name another key than a write takes.)
        Some(part_of(t, p, rd)? * if p.index.is_some() { 12.0 } else { 1.0 })
    };
    let Some(old_cost) = cost(&old) else { return Some(old) };
    let mut winner = (old_cost, old.clone());
    for p in choices {
        if p.index == old.index || within(t, &p, &old) || within(t, &p, &winner.1) { continue; }
        let Some(c) = cost(&p) else { return Some(old) };
        if c < winner.0 { winner = (c, p); }
    }
    Some(winner.1)
}

/// The primary key bytes inside an index entry.
fn pk_of_entry(t: &TableDef, ix: &IdxDef, k: &[u8], v: &[u8]) -> Option<Vec<u8>> {
    if !v.is_empty() {
        return Some(v.to_vec());
    }
    let mut at = 6;
    for p in ix.stored() {
        at += key_part_len(&k[at..], &t.columns[p.col].kind, p.desc)?;
    }
    Some(k[at..].to_vec())
}

/// Ranges sorted and merged where they overlap or repeat, so each entry is
/// visited once (review of dfbd0c0: under a folded collation IN ('A', 'a ')
/// planned the same range twice and every row came back twice, which also
/// let UPDATE/DELETE ... ORDER BY ... LIMIT pick one row for two slots).
fn merge_ranges(ranges: &[(Vec<u8>, Vec<u8>)]) -> Vec<(Vec<u8>, Vec<u8>)> {
    merge_owned(ranges.iter().filter(|(s, e)| s < e).cloned().collect())
}

fn merge_owned(mut v: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<(Vec<u8>, Vec<u8>)> {
    if v.len() <= 1 { return v; }
    v.sort();
    let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(v.len());
    for (s, e) in v {
        match out.last_mut() {
            Some((_, le)) if s <= *le => {
                if e > *le {
                    *le = e;
                }
            }
            _ => out.push((s, e)),
        }
    }
    out
}

/// A condition `column op constant`, tested on the stored row: a row that
/// fails is never decoded. Decides exactly as `eval` does.
struct Test {
    col: usize,
    op: TestOp,
    mode: Option<TextMode>,
    /// An IN of whole numbers, sorted.
    ints: Option<Vec<i64>>,
}

enum TestOp {
    Match(Arc<crate::fulltext::Search>),
    /// Which of less, equal, greater pass.
    Cmp([bool; 3], Value),
    Between(Value, Value, bool),
    Intervals(Vec<(i128, i128)>),
    In(Vec<Value>, bool),
    Null(bool),
}

impl Test {
    /// `c` as a test on table `si`; None if it is anything less simple.
    fn new(c: &Expr, si: usize, sources: &Sources, ctx: &mut Ctx) -> Option<Test> {
        let col = |e: &Expr| match e {
            Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).filter(|(s, _)| *s == si).map(|(_, c)| c),
            _ => None,
        };
        let mut val = |e: &Expr, c: usize| match e {
            // (A number or a text, as the column is.)
            e if crate::binfn::is_hex(e) => None,
            Expr::Lit(l) => Some(lit_value(l)),
            Expr::Unary("-", x) if matches!(**x, Expr::Lit(_)) => eval(e, &|_, _| None, ctx).ok(),
            // (Also a NULL makes the others compare as bytes.)
            Expr::Cast { ty, .. } if ty == "binary" => None,
            // (Worked out once for the statement.)
            e => fixed(e, &sources[si].def.columns[c].kind, sources, ctx),
        };
        let (col, op) = match c {
            Expr::Func(n, a) if crate::fulltext::mode(n).is_some() && a.len() == 2 => (col(&a[1])?, TestOp::Match(crate::fulltext::ready(n, ctx)?.clone())),
            Expr::Binary(op, a, b) => {
                let mut pass = match op.as_str() {
                    "=" => [false, true, false],
                    "<>" => [true, false, true],
                    "<" => [true, false, false],
                    "<=" => [true, true, false],
                    ">" => [false, false, true],
                    ">=" => [false, true, true],
                    _ => return None,
                };
                match (col(a), col(b)) {
                    (Some(c), _) => (c, TestOp::Cmp(pass, val(b, c)?)),
                    (_, Some(c)) => {
                        pass.reverse();
                        (c, TestOp::Cmp(pass, val(a, c)?))
                    }
                    _ => return None,
                }
            }
            Expr::Between { e, lo, hi, not } => {
                let c = col(e)?;
                (c, TestOp::Between(val(lo, c)?, val(hi, c)?, *not))
            }
            Expr::In { e, list, not } => {
                let c = col(e)?;
                (c, TestOp::In(list.iter().map(|x| val(x, c)).collect::<Option<_>>()?, *not))
            }
            Expr::Is { e, what: Lit::Null, not } => (col(e)?, TestOp::Null(!not)),
            _ => return None,
        };
        let mode = match &sources[si].def.columns[col].kind {
            Kind::Text { mode, .. } => Some(*mode),
            // (Bytes compare as bytes: modes_for.)
            Kind::Bytes { .. } => Some(TextMode::Exact { pad: false }),
            _ => None,
        };
        // (A list of whole numbers: looked up in its sorted copy.)
        let ints = match &op {
            TestOp::In(vals, _) if vals.len() > 4 => vals.iter().map(|v| if let Value::Int(i) = v { Some(*i) } else { None }).collect::<Option<Vec<i64>>>().map(|mut v| {
                v.sort_unstable();
                v
            }),
            _ => None,
        };
        Some(Test { col, op, mode, ints })
    }

    /// Is the condition true for this value (None: NULL)?
    fn passes(&self, cell: Option<Raw>) -> Result<bool, String> {
        use std::cmp::Ordering as O;
        let Some(cell) = cell else { return Ok(matches!(self.op, TestOp::Null(true))) };
        // (The commonest, without building a value: P208.)
        if let (Raw::Int(a), TestOp::Cmp(pass, Value::Int(b))) = (&cell, &self.op) {
            return Ok(pass[(a.cmp(b) as i8 + 1) as usize]);
        }
        if let (Raw::Int(a), Some(ints), TestOp::In(_, not)) = (&cell, &self.ints, &self.op) {
            return Ok(ints.binary_search(a).is_ok() != *not);
        }
        let mut whole = None; // the value, once a comparison needs it
        let mut cmp = |to: &Value| -> Result<Option<O>, String> {
            // BETWEEN, short lists and mixed signedness use the same
            // integer order as eval::compare, without materialising the cell.
            match (cell, to) {
                (Raw::Int(x), Value::Int(y)) => return Ok(Some(x.cmp(y))),
                (Raw::UInt(x), Value::UInt(y)) => return Ok(Some(x.cmp(y))),
                (Raw::Int(x), Value::UInt(y)) => return Ok(Some(i128::from(x).cmp(&i128::from(*y)))),
                (Raw::UInt(x), Value::Int(y)) => return Ok(Some(i128::from(x).cmp(&i128::from(*y)))),
                // A binary column compares the original bytes, including
                // trailing spaces. Text columns keep their own collation.
                (Raw::Bytes(x), Value::Bytes(y)) => return Ok(Some(x.cmp(y))),
                (Raw::Bytes(x), Value::Text(y)) if self.mode == Some(TextMode::Exact { pad: false }) => {
                    return Ok(Some(x.cmp(y.as_bytes())));
                }
                _ => {}
            }
            if let (Raw::Text(a), Value::Text(b)) = (cell, to) {
                if let Some(mode) = self.mode {
                    return Ok(Some(mode.compare(std::str::from_utf8(a).map_err(|_| "corrupt row")?, b)));
                }
                // A temporal value can carry a mark, zone.rs.
                let clock = crate::zone::clock_text(a);
                let a = clock.as_deref().unwrap_or(a);
                if a.is_ascii() && b.is_ascii() {
                    return Ok(Some(compare_ascii(a, b.as_bytes(), self.mode)));
                }
            }
            if whole.is_none() {
                let v = cell.value()?;
                whole = Some(if self.mode.is_none() { crate::zone::clock(v) } else { v });
            }
            Ok(crate::eval::compare_in(whole.as_ref().unwrap(), to, self.mode))
        };
        Ok(match &self.op {
            TestOp::Match(q) => match cell {
                Raw::Text(t) => q.matches(&[Some(std::str::from_utf8(t).map_err(|_| "corrupt row")?)]),
                _ => return Err("corrupt full-text column".into()),
            },
            TestOp::Null(want) => !want,
            TestOp::Intervals(ranges) => {
                let x = match cell {
                    Raw::Int(i) => i128::from(i),
                    Raw::UInt(i) => i128::from(i),
                    _ => return Err("corrupt integer column".into()),
                };
                let at = ranges.partition_point(|&(_, hi)| hi < x);
                ranges.get(at).is_some_and(|&(lo, _)| lo <= x)
            }
            TestOp::Cmp(pass, v) => match cmp(v)? {
                Some(o) => pass[(o as i8 + 1) as usize],
                None => false,
            },
            TestOp::Between(lo, hi, not) => match (cmp(lo)?, cmp(hi)?) {
                (Some(l), Some(h)) => (l != O::Less && h != O::Greater) != *not,
                // (One known end can rule the value out, as in eval.)
                (Some(O::Less), None) | (None, Some(O::Greater)) => *not,
                _ => false,
            },
            TestOp::In(vals, not) => {
                let mut unknown = false;
                for v in vals {
                    match cmp(v)? {
                        Some(O::Equal) => return Ok(!not),
                        None => unknown = true,
                        _ => {}
                    }
                }
                *not && !unknown
            }
        })
    }
}

/// Functions whose value is not the same all through a statement, or that
/// do something: never worked out ahead.
const UNSTEADY: &[&str] = &[
    "rand", "uuid", "uuid_short", "random_bytes", "sysdate", "sleep", "benchmark", "get_lock", "release_lock", "release_all_locks", "is_free_lock", "is_used_lock",
    "last_insert_id", "found_rows", "row_count", "values", "name_const", "load_file", "nextval", "master_pos_wait", "source_pos_wait", "wait_for_executed_gtid_set", "grouping",
];

/// Functions of text that give a text as a literal would be: the same
/// collation and coercibility.
const PLAIN_TEXT: &[&str] = &[
    "concat", "concat_ws", "lower", "lcase", "upper", "ucase", "substring", "substr", "mid", "left", "right", "trim", "ltrim", "rtrim", "replace", "lpad", "rpad", "repeat", "reverse", "space",
];

/// The value of `e`, a condition's other side that reads no column, worked
/// out once for the statement: what a literal of it would be against a
/// column of `kind`. None where it would compare otherwise than that
/// literal (a date against text, a COLLATE), where it may change from row
/// to row, where working it out fails (then it fails for a row, as
/// before: not for an empty table) and where a write's is NULL (1/0, an
/// error for each row in strict mode). Its warnings are said once, as
/// MySQL's for a condition.
/// Does `e` read no row and give the same all through a statement?
pub(crate) fn is_steady(e: &Expr) -> bool {
    let mut steady = true;
    walk(e, &mut |x| match x {
        Expr::Col(..) | Expr::Subquery(_) | Expr::Exists(_) | Expr::Star => steady = false,
        // (Also nadb's own, whose names begin with a control character.)
        Expr::Func(n, _) => steady &= !UNSTEADY.contains(&n.as_str()) && !is_agg(x) && !n.starts_with(|c: char| c.is_control()),
        _ => {}
    });
    steady
}

fn fixed(e: &Expr, kind: &Kind, sources: &Sources, ctx: &mut Ctx) -> Option<Value> {
    let mut plain = true;
    walk(e, &mut |x| match x {
        Expr::Func(n, _) => plain &= PLAIN_TEXT.contains(&n.as_str()),
        Expr::Lit(_) | Expr::Binary(..) | Expr::Unary(..) => {}
        _ => plain = false,
    });
    if !is_steady(e) || crate::binfn::is_hex(e) {
        return None;
    }
    // (A division by 0 that a write would refuse goes with it.)
    let divided = ctx.div0.as_ref().map(|d| d.load(std::sync::atomic::Ordering::Relaxed));
    let mut said = Vec::new();
    let v = ahead_quietly(ctx, &mut said, |ctx| eval(e, &|_, _| None, ctx));
    if let (Some(d), Some(was)) = (&ctx.div0, divided) {
        d.store(was, std::sync::atomic::Ordering::Relaxed);
    }
    // (In a write a NULL of 1/0 may be an error of each row.)
    let v = v.ok().filter(|v| !v.is_null() || ctx.div0.is_none())?;
    let dated = date_kind(e, sources);
    let v = match (&v, kind) {
        (_, Kind::Json) => None,
        (Value::Null, _) => Some(v),
        (Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_), _) => dated.is_none().then_some(v),
        (Value::Text(_), Kind::Text { .. } | Kind::Bytes { .. }) => (dated.is_none() && plain).then_some(v),
        // (A TIME against a day, or a day against a TIME: not as a text.)
        (Value::Text(_), Kind::Time { .. }) => matches!(dated, None | Some(Kind::Time { .. })).then_some(v),
        (Value::Text(_), Kind::Date | Kind::DateTime { .. }) => matches!(dated, None | Some(Kind::Date | Kind::DateTime { .. })).then_some(v),
        (Value::Text(_), Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. }) => (dated.is_none() && plain).then_some(v),
        _ => None,
    };
    if v.is_some() {
        for w in said {
            ctx.more.warn_ahead(w);
        }
    }
    v
}

/// `f`, which works out a constant ahead of the rows: its warnings are
/// said once for the statement, however often it is worked out (by each
/// thread of a scan, by the plan and the scan). A division by 0 is no
/// error of a write here: a row's is (an UPDATE of an empty table that
/// divides by 0 changes nothing and says nothing, as MySQL's).
fn ahead<T>(ctx: &mut Ctx, f: impl FnOnce(&mut Ctx) -> T) -> T {
    let mut said = Vec::new();
    let divided = ctx.div0.as_ref().map(|d| d.load(std::sync::atomic::Ordering::Relaxed));
    let v = ahead_quietly(ctx, &mut said, f);
    if let (Some(d), Some(was)) = (&ctx.div0, divided) {
        d.store(was, std::sync::atomic::Ordering::Relaxed);
    }
    for w in said {
        ctx.more.warn_ahead(w);
    }
    v
}

/// `f`, its warnings put in `said` and not said.
fn ahead_quietly<T>(ctx: &mut Ctx, said: &mut Vec<crate::warn::Warning>, f: impl FnOnce(&mut Ctx) -> T) -> T {
    let before = ctx.more.warned();
    let hushed = ctx.more.hushed();
    let v = f(ctx);
    said.extend(ctx.more.warned().list);
    ctx.more.put_warned(before);
    // (What it said is said again only if it is kept: warn_ahead.)
    ctx.more.unhush(hushed);
    v
}

/// `compare_in` of two ASCII texts.
fn compare_ascii(a: &[u8], b: &[u8], mode: Option<TextMode>) -> std::cmp::Ordering {
    let s = |x| std::str::from_utf8(x).expect("ASCII");
    mode.unwrap_or_else(crate::rare::texts).compare(s(a), s(b))
}

/// What a scan does with each stored row before giving it out.
#[derive(Default)]
struct Pick {
    cover: bool,
    need: Option<Vec<bool>>,
    /// zone::unmark; empty but in a named zone.
    seconds: Vec<(usize, usize)>,
    /// By column, ascending.
    tests: Vec<Test>,
    /// Rows it may still look at (None: any number); the next is an error.
    most: Option<AtomicUsize>,
    /// The row that the last one was read into, for the next: one of a wide
    /// table took longer to make than to fill.
    spare: std::sync::Mutex<Vec<Value>>,
}

/// A row that was lent goes into `slot` for what looks at it there ...
fn lend_to<'b>(slot: &mut Option<Cells<'b>>, vals: &mut Vec<Value>) {
    *slot = Some(Cells::Own(std::mem::take(vals)));
}

/// ... and back, to be read over, unless somebody has kept it.
fn take_back(slot: &mut Option<Cells>, vals: &mut Vec<Value>) {
    if let Some(Cells::Own(v)) = slot.take() {
        *vals = v;
    }
}

impl Pick {
    /// The leading simple ones of `conds` as tests, and how many that is
    /// (they are ANDed in order, so none after an unsimple one: that one may
    /// be an error the row must still raise).
    fn new<'e>(si: usize, conds: impl Iterator<Item = &'e Expr>, sources: &Sources, ctx: &mut Ctx) -> (Pick, usize) {
        let mut tests = Vec::new();
        for c in conds {
            if let Some(test) = Test::new(c, si, sources, ctx) {
                tests.push(test);
            } else {
                // Don't move any later condition ahead of the original OR.
                if sources[si].cover.is_some() {
                    tests.extend(cover::intervals(c, sources));
                }
                break;
            }
        }
        let n = tests.len();
        tests.sort_by_key(|t| t.col);
        (Pick { cover: sources[si].cover.is_some(), need: sources[si].need.clone(), tests, most: None, spare: std::sync::Mutex::new(Vec::new()), seconds: crate::zone::seconds_in(&sources[si].def) }, n)
    }

    /// `work` with the row to read into. What it is shown to may take it, to
    /// keep it; the next is a new one then.
    fn lend<T>(&self, work: impl FnOnce(&mut Vec<Value>) -> T) -> T {
        // (Read again within this read, it finds none, and makes its own.)
        let mut row = self.spare.try_lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        let done = work(&mut row);
        if let Ok(mut r) = self.spare.try_lock() {
            *r = row;
        }
        done
    }

    /// Into the row that another was read into (or an empty one).
    #[inline(always)]
    fn decode_into(&self, b: &[u8], ncols: usize, row: &mut Vec<Value>) -> Result<(), String> {
        crate::value::row_decode_into(b, ncols, self.need.as_deref(), row)?;
        crate::zone::unmark(&self.seconds, row);
        Ok(())
    }

    fn passes(&self, b: &[u8]) -> Result<bool, String> {
        if let Some(n) = &self.most {
            if n.fetch_sub(1, Ordering::Relaxed) as isize <= 0 {
                return Err("more rows than asked for".into());
            }
        }
        if self.tests.is_empty() {
            return Ok(true);
        }
        let mut i = 0; // the next test
        let mut ok = true;
        row_cells(b, &mut |c, v| {
            while ok && i < self.tests.len() && self.tests[i].col <= c {
                ok = self.tests[i].passes((self.tests[i].col == c).then_some(v))?;
                i += 1;
            }
            Ok(ok && i < self.tests.len())
        })?;
        // Columns after the last stored one are NULL.
        while ok && i < self.tests.len() {
            ok = self.tests[i].passes(None)?;
            i += 1;
        }
        Ok(ok)
    }
}

/// Entries per page of a scan.
const PAGE: usize = 1000;
/// And of a long read of an index: the more rows are looked up in one go,
/// the nearer they are to each other.
const WIDEST: usize = 32_000;
/// Fewer are far from each other: one by one (P308).
const TOGETHER: usize = 200;

/// The first condition after the simple tests. Earlier tests cannot
/// raise a deferred subquery error. Later conditions stay in place.
struct Late<'a> {
    sources: &'a Sources,
    comparison: &'a Expr,
    operands: Vec<&'a Expr>,
    column: usize,
    ctx: Ctx,
}

impl<'a> Late<'a> {
    fn new(sources: &'a Sources, comparison: Option<&'a Expr>, ctx: &Ctx) -> Option<Self> {
        let [src] = &sources[..] else { return None };
        let comparison = comparison?;
        let mut operands = Vec::new();
        let mut side = |e: &'a Expr| match e {
            Expr::Subquery(q) if select_exprs(q).into_iter().all(join::pure) || crate::functions::once(q) => { operands.push(e); true }
            Expr::Lit(_) => true,
            _ => false,
        };
        let col = match comparison {
            Expr::Binary(op, a, b) if matches!(op.as_str(), "=" | "<" | "<=" | ">" | ">=") => {
                if matches!(**a, Expr::Subquery(_)) && side(a) { b } else if side(b) { a } else { return None }
            }
            Expr::Between { e, lo, hi, not: false } if side(lo) && side(hi) => e,
            _ => return None,
        };
        let (_, c) = cell_of(col, sources)?;
        let t = &src.def;
        let mut keys = std::iter::once(&t.pk).chain(t.seen().map(|(_, i)| &i.parts));
        if operands.is_empty() || explain::on() || t.columns[c].stamp && crate::zone::offset() != 0 || crate::zone::named() && crate::zone::has_stamp(t)
            || !matches!(t.columns[c].kind, Kind::Int { .. } | Kind::Date | Kind::DateTime { .. })
            || !keys.any(|p| p.first().is_some_and(|k| k.col == c && k.prefix.is_none())) {
            return None;
        }
        Some(Self { sources, comparison, operands, column: c, ctx: ctx.clone() })
    }

    // A key can exclude rows only when it orders the comparison itself.
    // DOUBLE can equate distinct BIGINTs. TIME and untyped strings can
    // compare as clocks even when their bytes have a different order.
    fn plan(mut self, values: Vec<(Value, Option<Kind>)>) -> Option<Plan> {
        let kind = &self.sources[0].def.columns[self.column].kind;
        let safe = |v: &Value, ty: Option<&Kind>| match (kind, v) {
            (Kind::Int { .. }, Value::Int(_) | Value::UInt(_)) => true,
            (Kind::Date | Kind::DateTime { .. }, Value::Text(_)) => ty == Some(kind),
            _ => false,
        };
        if !values.iter().all(|(v, ty)| safe(v, ty.as_ref())) {
            return None;
        }
        if let Expr::Between { lo, hi, .. } = self.comparison {
            for side in [lo, hi] {
                if let Expr::Lit(l) = side.as_ref() {
                    if !safe(&crate::eval::lit_value(l), None) { return None }
                }
            }
        }
        let known = |e: &Expr| self.operands.iter().position(|&x| std::ptr::eq(e, x)).map(|i| &values[i].0);
        let by_col = conditions_with(0, std::iter::once(self.comparison), self.sources, &vec![None], false, &mut self.ctx, &known);
        plan_from_allowed(&self.sources[0].def, &by_col, |i| self.sources[0].hints[0].allows(i))
    }
}

/// Visit the first candidate in the original order. A kept value can
/// move the lower or upper end of the unread interval, never widen it.
#[allow(clippy::too_many_arguments)]
fn scan_bound(t: &TableDef, plan: Option<&Plan>, found: Option<&anyof::Found>, order: Option<(bool, u64)>, late: Option<Late>, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
    let read = |plan: Option<&Plan>, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>| match (plan, order) {
        (Some(p), Some((back, want))) => scan_ordered(t, p, back, want, pick, rd, f),
        _ => anyof::read(t, plan, found, pick, rd, f),
    };
    if plan.and_then(|p| p.index).is_some_and(|i| t.indexes[i].fulltext) {
        return read(plan, f);
    }
    let Some(late) = late.filter(|_| found.is_none() && plan.is_none_or(|p| p.ranges.len() == 1 && !p.score.2)) else { return read(plan, f) };
    let index = plan.and_then(|p| p.index);
    let (mut lo, mut hi) = plan.map_or_else(|| (prefix(t.id, 0), prefix(t.id, 1)), |p| p.ranges[0].clone());
    let back = order.is_some_and(|o| o.0);
    let (mut size, mut ahead) = (1, 0);
    let by = RowsBy::new(t, pick.need.as_deref(), rd);
    let pages = if index.is_none() { by.rd() } else { rd };
    while lo < hi {
        let (page, more) = pages.scan_page(&lo, &hi, size, back);
        let mut reached = false;
        let (go, values) = crate::eval::observe(&late.operands, || {
            visit_page(t, index, &page, pick, by.rd(), &mut ahead, &mut |pk, row| {
                // BETWEEN with a NULL probe never evaluates either bound.
                reached |= !matches!(late.comparison, Expr::Between { .. }) || !row[late.column].is_null();
                f(pk, row)
            })
        });
        if !go? || !more { return Ok(()) }
        let Some((last, _)) = page.last() else { return Ok(()) };
        if back {
            hi.clone_from(last);
        } else {
            lo.clone_from(last);
            lo.push(0);
        }
        // If the simple tests keep refusing rows, let scan_rows stream
        // the remainder with visit_where instead of copying every page.
        if !reached && size < 16 {
            size *= 4;
            continue;
        }
        if let Some(p) = values.and_then(|v| late.plan(v)) {
            if p.ranges.is_empty() { return Ok(()) }
            if let [(a, b)] = &p.ranges[..] {
                if a >= b { return Ok(()) }
                if p.index == index {
                    lo = lo.max(a.clone());
                    hi = hi.min(b.clone());
                } else if plan.is_some_and(|old| old.score.0 != 0) || !finds_few(t, &p, rd) {
                    // Keep a selective lookup and avoid probing wide ranges.
                } else if let (Some(i), None) = (index.filter(|&i| !t.indexes[i].twice), p.index) {
                    // An earlier condition chose an index. A short run of
                    // primary rows can be put in that same index order. (Not if
                    // an entry is not what its row alone says: `twice`.)
                    let (rows, more) = rd.scan_page(a, b, PAGE, false);
                    if !more {
                        let mut page = Vec::new();
                        for (key, v) in rows {
                            let vals = row_decode(&v, t.columns.len())?;
                            let (k, v, _) = index_entry(t, &t.indexes[i], &vals, &key[6..]);
                            if k >= lo && k < hi { page.push((k, v)); }
                        }
                        page.sort_unstable();
                        if back { page.reverse(); }
                        visit_page(t, index, &page, pick, by.rd(), &mut ahead, f)?;
                        return Ok(());
                    }
                } else if let (None, None, Some(i)) = (plan, order, p.index) {
                    // A short secondary range in primary order, excluding
                    // the part already visited. A wide one is no saving.
                    let (entries, more) = rd.scan_page(a, b, PAGE, false);
                    if !more {
                        let mut keys = Vec::new();
                        for (k, v) in entries {
                            let key = row_key(t, &pk_of_entry(t, &t.indexes[i], &k, &v).ok_or("index entry is unreadable")?);
                            if key >= lo { keys.push(key); }
                        }
                        keys.sort_unstable();
                        return anyof::Found::Keys(keys, Charge::default()).rows(t, pick, rd, f);
                    }
                }
            }
        }
        if lo >= hi { return Ok(()) }
        return read(Some(&Plan { index, ranges: vec![(lo, hi)], score: (0, true, false), nulls: false, any: false }), f);
    }
    Ok(())
}

/// Visit the rows of a table in the order of an `ordered_plan`, reading
/// about `want` entries first and more only as rows are refused.
fn scan_ordered(t: &TableDef, plan: &Plan, back: bool, want: u64, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
    let (mut lo, mut hi) = plan.ranges[0].clone();
    let mut size = want.clamp(1, PAGE as u64) as usize;
    let mut ahead = size / 4;
    if lo >= hi {
        return Ok(());
    }
    let by = RowsBy::new(t, pick.need.as_deref(), rd);
    let pages = if plan.index.is_none() { by.rd() } else { rd };
    // (As long as there is more: the key of a time in the later of two equal
    // hours may be below `lo` by its bytes, and rows were left out.)
    loop {
        let (page, more) = pages.scan_page(&lo, &hi, size, back);
        if !visit_page(t, plan.index, &page, pick, by.rd(), &mut ahead, f)? || !more {
            return Ok(());
        }
        let Some((last, _)) = page.last().cloned() else { return Ok(()) };
        if back {
            hi = last;
        } else {
            lo = last;
            lo.push(0);
        }
        size = (size * 4).min(PAGE);
    }
}

/// Give `f` the row of each entry (of the primary key or of an index).
/// (`rd` reads rows only, none of an index: `RowsBy`.)
/// `ahead`: how many rows of an index to look up in one go, more each time
/// (0 at the start of a read): few are for nothing when `f` stops early.
fn visit_page(t: &TableDef, index: Option<usize>, page: &[(Vec<u8>, Vec<u8>)], pick: &Pick, rd: &dyn Reader, ahead: &mut usize, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<bool, String> {
    pick.lend(|row| visit_into(t, index, page, pick, rd, ahead, row, f))
}

fn visit_into(t: &TableDef, index: Option<usize>, page: &[(Vec<u8>, Vec<u8>)], pick: &Pick, rd: &dyn Reader, ahead: &mut usize, row: &mut Vec<Value>, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<bool, String> {
    if let Some(i) = index.filter(|&i| cover::picked(t, i, pick)) {
        for (k, v) in page {
            if !cover::give(t, i, pick, rd, k, v, row, f)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let ncols = t.columns.len();
    let mut show = |key: &[u8], pk: &[u8], bytes: &[u8]| {
        if !pick.passes(bytes)? {
            rd.refused(key);
            return Ok(true);
        }
        pick.decode_into(bytes, ncols, row)?;
        f(pk, row)
    };
    let Some(i) = index else {
        for (k, v) in page {
            if !show(k, &k[6..], v)? {
                return Ok(false);
            }
        }
        return Ok(true);
    };
    let mut left = page;
    while !left.is_empty() {
        *ahead = (*ahead * 4).clamp(16, WIDEST);
        let (now, rest) = left.split_at(left.len().min(*ahead));
        left = rest;
        let mut keys = Vec::with_capacity(now.len());
        for (k, v) in now {
            let pk = pk_of_entry(t, &t.indexes[i], k, v).ok_or("index entry is unreadable")?;
            keys.push((row_key(t, &pk), pk));
        }
        let mut found: Vec<Option<Option<Vec<u8>>>> = Vec::new();
        if now.len() < TOGETHER {
            found.resize(now.len(), None);
        } else {
            // Looked up in the order of the rows, where one is near the last,
            // and given in the order of the index.
            let mut order: Vec<usize> = (0..keys.len()).collect();
            order.sort_unstable_by(|&a, &b| keys[a].0.cmp(&keys[b].0));
            let sorted: Vec<&[u8]> = order.iter().map(|&n| keys[n].0.as_slice()).collect();
            found.resize(keys.len(), None);
            if let Some(rows) = rd.get_sorted(&sorted) {
                for (n, row) in order.into_iter().zip(rows) {
                    found[n] = row;
                }
            } else {
                *ahead = (*ahead).min(PAGE / 4); // nothing is gained by more
            }
        }
        for ((key, pk), found) in keys.iter().zip(found) {
            let Some(bytes) = found.unwrap_or_else(|| rd.get(key)) else { continue };
            if !show(key, pk, &bytes)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Visit the rows of a table (optionally narrowed); `f` returns false to stop.
fn scan_rows(t: &TableDef, plan: Option<&Plan>, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
    let (index, ranges) = match plan {
        Some(p) => (p.index, merge_ranges(&p.ranges)),
        None => (None, vec![(prefix(t.id, 0), prefix(t.id, 1))]),
    };
    if let Some(i) = index.filter(|&i| t.indexes[i].fulltext) {
        return search::read(t, i, &ranges, pick, rd, f);
    }
    if let Some(i) = index.filter(|&i| cover::picked(t, i, pick)) {
        return cover::scan(t, i, pick, &ranges, rd, f);
    }
    let mut ahead = 0;
    let by = RowsBy::new(t, pick.need.as_deref(), rd);
    let pages = if index.is_none() { by.rd() } else { rd };
    for (start, end) in &ranges {
        let mut from = start.clone();
        loop {
            let (page, more) = pages.scan_page(&from, end, PAGE.max(ahead * 4).min(WIDEST), false);
            if !visit_page(t, index, &page, pick, by.rd(), &mut ahead, f)? {
                return Ok(());
            }
            match page.last() {
                Some((k, _)) if more => {
                    from = k.clone();
                    from.push(0);
                }
                _ => break,
            }
            if index.is_none() {
                // A long read of rows: the rest where they lie, not in pages
                // of copies.
                let mut go = Ok(true);
                let bad = std::sync::atomic::AtomicBool::new(false);
                let keep = |v: &[u8]| {
                    pick.passes(v).unwrap_or_else(|_| {
                        bad.store(true, Ordering::Release);
                        true // its error is raised below, in its turn
                    })
                };
                pick.lend(|row| by.rd().visit_where(&from, end, &keep, &mut |k, v| {
                    let passes = !bad.load(Ordering::Acquire) || match pick.passes(v) {
                        Ok(p) => p,
                        Err(e) => {
                            go = Err(e);
                            return false;
                        }
                    };
                    if passes {
                        go = pick.decode_into(v, t.columns.len(), row).and_then(|()| f(&k[6..], row));
                    }
                    matches!(go, Ok(true))
                }));
                if !go? {
                    return Ok(());
                }
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Int(i) => *i != 0,
        Value::UInt(u) => *u != 0,
        Value::Dec(d, _) => *d != 0,
        Value::Big(n) => !n.is_zero(),
        Value::Float(f) => *f != 0.0,
        Value::Text(_) | Value::Bytes(_) => crate::eval::as_float(v).is_some_and(|f| f != 0.0),
        // (MySQL asks whether the value is JSON's 0.)
        Value::Json(_) => jsonfn::compare(v, &Value::Int(0)) != Some(std::cmp::Ordering::Equal),
    }
}

/// How rows are grouped and what is computed of each group.
struct Grouping<'a> {
    by: &'a [Expr],
    modes: &'a [Option<TextMode>],
    aggs: &'a [Expr],
    /// The collation MIN and MAX compare under.
    agg_modes: Vec<Option<TextMode>>,
    /// The scale of a SUM's or AVG's argument (AggState::Sum).
    agg_scales: Vec<Option<u8>>,
    /// MySQL would group through a temporary table.
    temporary: bool,
    /// With one table: the column an aggregate's only argument is, read
    /// without looking its name up on every row.
    agg_col: Vec<Option<usize>>,
    /// The same with any number of tables: table and column.
    by_at: Vec<Option<(usize, usize)>>,
    agg_at: Vec<Option<(usize, usize)>>,
    /// How many leading columns of each table a group's first row keeps
    /// (None: all), as far as they are asked for once the groups are made.
    shows: Option<Vec<usize>>,
}

impl<'a> Grouping<'a> {
    fn new(by: &'a [Expr], modes: &'a [Option<TextMode>], aggs: &'a [Expr], sources: &Sources, ctx: &Ctx) -> Grouping<'a> {
        let arg = |e: &Expr| match e {
            Expr::Func(f, args) if f != "group_concat" && !f.starts_with("json_") && args.len() == 1 => cell_of(&args[0], sources),
            _ => None,
        };
        let by_at: Vec<_> = by.iter().map(|e| cell_of(e, sources)).collect();
        let agg_at: Vec<_> = aggs.iter().map(arg).collect();
        let alone = |at: &Vec<Option<(usize, usize)>>| at.iter().map(|a| a.filter(|_| sources.len() == 1).map(|(_, c)| c)).collect();
        let mode = |e: &Expr| if matches!(e, Expr::Func(f, _) if f == "min" || f == "max") { crate::eval::expr_mode(e, ctx) } else { None };
        let scale = |e: &Expr| match e {
            Expr::Func(f, args) if f == "avg" || f == "sum" => match args.last().and_then(|x| num_kind(x, sources)) {
                Some(Kind::Dec { scale, .. }) => Some(scale),
                _ => None,
            },
            _ => None,
        };
        // MySQL groups through a temporary table unless an index of the one
        // table starts with the GROUP BY's columns (EXPLAIN: Using temporary).
        let cells: Option<Vec<(usize, usize)>> = by_at.iter().copied().collect();
        let indexed = match (&cells, sources.first()) {
            (Some(c), Some(src)) if sources.len() == 1 && !c.is_empty() => {
                let want: std::collections::HashSet<usize> = c.iter().map(|(_, col)| *col).collect();
                std::iter::once(&src.def.pk).chain(src.def.seen().map(|(_, ix)| &ix.parts)).any(|parts| parts.len() >= want.len() && parts[..want.len()].iter().all(|p| want.contains(&p.col) && p.prefix.is_none()))
            }
            _ => false,
        };
        let temporary = !by.is_empty() && !indexed;
        Grouping { by, modes, aggs, temporary, agg_modes: aggs.iter().map(mode).collect(), agg_scales: aggs.iter().map(scale).collect(), agg_col: alone(&agg_at), by_at, agg_at, shows: None }
    }

    /// Of a group's first row only what `read` reads is kept: with many groups
    /// of wide rows that is most of what they take.
    fn showing<'e>(mut self, read: impl Iterator<Item = &'e Expr>, sources: &Sources) -> Self {
        let (mut shows, mut plain) = (vec![0; sources.len()], !crate::zone::named());
        for e in read {
            walk(e, &mut |x| match x {
                Expr::Col(q, n) => if let Some((si, c)) = locate(sources, q.as_deref(), n) {
                    shows[si] = shows[si].max(c + 1);
                },
                Expr::Subquery(_) | Expr::Exists(_) => plain = false,
                _ => {}
            });
        }
        self.shows = plain.then_some(shows);
        self
    }

    fn kept(&self, row: &Row) -> Row<'static> {
        match &self.shows {
            None => join::kept(row),
            Some(w) => row.iter().zip(w).map(|(r, &w)| r.as_ref().filter(|_| w > 0).map(|r| r[..w.min(r.len())].to_vec().into())).collect(),
        }
    }

    /// What a new group takes.
    fn takes(&self, kept: &Row, key: &str, whole: &Row) -> usize {
        let of = |row: &Row| row.iter().map(|r| r.as_deref().map_or(8, row_bytes)).sum::<usize>() + key.len() + 64;
        match self.shows {
            None => of(whole),
            // (No more than was ever counted for the whole row.)
            Some(_) => of(whole).min(of(kept) + key.len() + std::mem::size_of::<Group>() + self.aggs.len() * std::mem::size_of::<AggState>()),
        }
    }

    fn states(&self) -> Result<Vec<AggState>, String> {
        self.aggs.iter().zip(&self.agg_modes).zip(&self.agg_scales).map(|((e, m), d)| AggState::new(e, *m).map(|a| a.with_scale(*d).held(self.temporary))).collect()
    }

    /// Its parts can be computed apart and put together: no value depends on
    /// the order of the rows other than through their places.
    fn splits(&self) -> bool {
        let distinct = |args: &[Expr]| matches!(args.first(), Some(Expr::Keyword(k, _)) if k == "DISTINCT");
        let pure = |e: &Expr| {
            let mut ok = true;
            walk(e, &mut |x| ok &= !matches!(x, Expr::Subquery(_) | Expr::Exists(_)) && !matches!(x, Expr::Func(f, _) if crate::funcs::varies(f)));
            ok
        };
        self.by.iter().chain(self.aggs).all(pure)
            && self.aggs.iter().all(|a| match a {
                Expr::Func(f, args) => matches!(f.as_str(), "count" | "min" | "max" | "bit_and" | "bit_or" | "bit_xor") || matches!(f.as_str(), "sum" | "avg") && !distinct(args),
                _ => false,
            })
    }
}

/// The groups met so far, in the order first met. Each keeps its first row
/// (for columns that are neither grouped nor aggregated, as MySQL without
/// ONLY_FULL_GROUP_BY) and its aggregate states.
#[derive(Default)]
struct Groups {
    list: Vec<Group>,
    index: HashMap<String, usize>,
    /// Reused for each row's key.
    key: String,
    /// Rows fed.
    fed: u64,
}

struct Group {
    /// The place of its first row, and how many rows its thread had had
    /// (rows joined to one row have one place).
    at: (u64, u64),
    row: Row<'static>,
    states: Vec<AggState>,
}

impl Groups {
    fn feed(&mut self, how: &Grouping, sources: &Sources, row: &Row, at: u64, ctx: &mut Ctx, charge: &Charge) -> Result<(), String> {
        self.fed += 1;
        let gi = if how.by.is_empty() && !self.list.is_empty() {
            0
        } else {
            self.key.clear();
            for ((g, at), mode) in how.by.iter().zip(&how.by_at).zip(how.modes) {
                match at {
                    Some(at) => key_part(&mut self.key, cell(row, *at), *mode),
                    _ => key_part(&mut self.key, &eval(g, &|q, n| lookup(sources, row, q, n), ctx)?, *mode),
                }
            }
            match self.index.get(&self.key) {
                Some(&i) => {
                    // (Rows of a join may come in another order than their places.)
                    if at < self.list[i].at.0 {
                        (self.list[i].at, self.list[i].row) = ((at, self.fed), how.kept(row));
                    }
                    i
                }
                None => {
                    let kept = how.kept(row);
                    charge.add(how.takes(&kept, &self.key, row))?;
                    self.list.push(Group { at: (at, self.fed), row: kept, states: how.states()? });
                    self.index.insert(self.key.clone(), self.list.len() - 1);
                    if self.list.len() > MAX_RESULT_ROWS {
                        return Err(format!("more than {} groups", MAX_RESULT_ROWS));
                    }
                    self.list.len() - 1
                }
            }
        };
        for ((st, a), c) in self.list[gi].states.iter_mut().zip(how.aggs).zip(&how.agg_at) {
            match c {
                Some(c) => {
                    let v = cell(row, *c);
                    if !v.is_null() {
                        st.take(v, at, charge)?;
                    }
                }
                _ => st.add(a, &|q, n| lookup(sources, row, q, n), at, ctx, charge)?,
            }
        }
        Ok(())
    }

    /// Put another thread's groups in.
    fn merge(&mut self, other: Groups, charge: &Charge) -> Result<(), String> {
        let mut theirs: Vec<Option<Group>> = other.list.into_iter().map(Some).collect();
        for (k, i) in other.index {
            let g = theirs[i].take().ok_or("a group met twice")?;
            match self.index.get(&k) {
                None => {
                    self.index.insert(k, self.list.len());
                    self.list.push(g);
                }
                Some(&mine) => {
                    let mine = &mut self.list[mine];
                    for (a, b) in mine.states.iter_mut().zip(g.states) {
                        a.merge(b, charge)?;
                    }
                    if g.at < mine.at {
                        (mine.at, mine.row) = (g.at, g.row);
                    }
                }
            }
        }
        if self.list.len() > MAX_RESULT_ROWS {
            return Err("too many groups".into());
        }
        Ok(())
    }
}

/// Can the start of a key tell groups of this column apart? Of a text, equal
/// keys are equal texts; two keys that are one group, with and without
/// trailing spaces, meet in `Groups::feed`. Float keys normalise -0.0 to
/// +0.0, and the first row's must be shown.
fn heads_key(t: &TableDef, p: &Part) -> bool {
    p.prefix.is_none() && (orders(&t.columns[p.col].kind) && !matches!(t.columns[p.col].kind, Kind::Float { .. }) || matches!(t.columns[p.col].kind, Kind::Text { .. }))
}

/// SELECT DISTINCT a, b FROM t as SELECT a, b FROM t GROUP BY a, b, where
/// `group_extrema` may then go from one to the next.
fn distinct_as_groups(sel: &Select, sources: &Sources) -> Option<Select> {
    let ([src], true, true, true) = (&sources[..], sel.distinct, sel.group_by.is_empty(), sel.having.is_none()) else { return None };
    if sel.order_by.iter().any(|(e, _)| has_agg(e) || has_outer_agg(e)) {
        return None;
    }
    let at: Vec<usize> = sel.items.iter().map(|i| match i {
        SelItem::Expr(Expr::Col(q, n), _) => locate(sources, q.as_deref(), n).map(|(_, c)| c),
        _ => None,
    }).collect::<Option<_>>()?;
    let t = &src.def;
    let mut one = at.clone();
    one.sort_unstable();
    one.dedup();
    let starts = |parts: &[Part]| parts.len() > one.len() && one.iter().all(|c| parts[..one.len()].iter().any(|p| p.col == *c && heads_key(t, p)));
    if !starts(&t.pk) && !t.seen().any(|(_, ix)| starts(&ix.parts) || ix.then_by_pk() && ix.parts.len() == one.len() && starts(&[&ix.parts[..], &t.pk[..1]].concat())) {
        return None;
    }
    let group_by = one.iter().map(|&c| Expr::Col(Some(src.binding.clone()), t.columns[c].name.clone())).collect();
    Some(Select { distinct: false, group_by, ..sel.clone() })
}

/// GROUP BY g1,...,gn with MIN(v), MAX(v), both or neither, or with
/// aggregates of DISTINCT columns, over a key that starts with these columns:
/// from one group to the next, not through all of their rows. Of a group the
/// first and the last row that `filter` lets through are read, going inward
/// from its ends; None if too many are refused, or groups are tiny. (Without
/// ORDER BY the groups come in the key's order, as MySQL's.)
#[allow(clippy::too_many_arguments)]
fn group_extrema(how: &Grouping, sources: &Sources, shown: &[&Expr], filter: &[Expr], enough: Option<u64>, rd: &dyn Reader, ctx: &mut Ctx, charge: &Charge) -> Option<Groups> {
    let [src] = &sources[..] else { return None };
    let t = &src.def;
    if src.on.is_some() || !src.groups.is_empty() || !filter.iter().all(join::pure) {
        return None;
    }
    let column = |e: &Expr| match e {
        Expr::Col(q, name) => locate(sources, q.as_deref(), name).map(|(_, c)| c),
        _ => None,
    };
    let mut heads: Vec<usize> = how.by.iter().map(column).collect::<Option<_>>()?;
    heads.sort_unstable();
    heads.dedup();
    // A column that is neither grouped nor aggregated comes from the first
    // row of the table, which need not be at an end.
    let safe = |e: &Expr| {
        let mut ok = true;
        walk(e, &mut |x| ok &= match x {
            Expr::Col(Some(q), _) if q == "\u{1}agg" => true,
            Expr::Col(_, n) if n.starts_with('@') => false,
            Expr::Col(..) => column(x).is_some_and(|c| heads.binary_search(&c).is_ok()),
            Expr::Subquery(_) | Expr::Exists(_) => false,
            _ => true,
        });
        ok
    };
    if !shown.iter().all(|e| safe(e)) {
        return None;
    }
    let (mut min, mut max) = (false, false);
    let mut value = None;
    let mut each: Option<Vec<usize>> = None;
    for (agg, col) in how.aggs.iter().zip(&how.agg_col) {
        let Expr::Func(f, args) = agg else { return None };
        if let Some(Expr::Keyword(k, _)) = args.first() {
            if k != "DISTINCT" || !matches!(f.as_str(), "count" | "sum" | "avg") {
                return None;
            }
            let mut cols: Vec<usize> = args[1..].iter().map(column).collect::<Option<_>>()?;
            cols.sort_unstable();
            if each.get_or_insert_with(|| cols.clone()) != &cols {
                return None;
            }
            continue;
        }
        if col.is_none() || *value.get_or_insert(*col) != *col {
            return None;
        }
        match f.as_str() {
            "min" => min = true,
            "max" => max = true,
            _ => return None,
        }
    }
    let value = value.flatten();
    if let Some(cols) = each {
        if value.is_some() {
            return None;
        }
        heads.extend(cols);
        heads.sort_unstable();
        heads.dedup();
    }
    let single = heads.is_empty();
    // A list of points already has a cheap scan. Avoid even constructing
    // its ranges a second time, let alone seeking both ends of each.
    if single && (value.is_none() || filter.iter().any(|e| matches!(e, Expr::In { .. }) || Test::new(e, 0, sources, ctx).is_none())) {
        return None;
    }
    let exact = |p: &Part| {
        let kind = &t.columns[p.col].kind;
        p.prefix.is_none() && orders(kind) && !matches!(kind, Kind::Float { .. } | Kind::Text { .. })
    };
    // (What an OR or a NOT says to a key may be less than all it asks.)
    if single && filter.iter().any(|e| matches!(e, Expr::Unary("not", _)) || matches!(e, Expr::Binary(op, ..) if op == "or")) {
        return None;
    }
    let by_col = conditions(0, filter, sources, &vec![None], ctx);
    // Only call the table optimized away if the key covers the entire
    // filter. A residual test (NOT BETWEEN, for example) can reject every
    // candidate. plan_from uses one equality or one lower and upper bound.
    if single && (src.policy.is_some() || by_col.values().map(Vec::len).sum::<usize>() != filter.len()
        || !by_col.values().all(|cs| match cs.as_slice() {
            [_] => true,
            [Cond::Range { lo: a, hi: b }, Cond::Range { lo: c, hi: d }] =>
                (a.is_none() || c.is_none()) && (b.is_none() || d.is_none()),
            _ => false,
        })) {
        return None;
    }
    let (which, mut ranges, fixed) = match chosen(src, &by_col, rd) {
        Some(plan) => {
            let (eqs, range, unique) = plan.score;
            if single && (unique || plan.ranges.len() != 1 || eqs + usize::from(range) != by_col.len()) {
                return None;
            }
            (Some(plan.index), plan.ranges, eqs)
        }
        None if single && !filter.is_empty() => return None,
        None => (None, Vec::new(), 0),
    };
    let fits = |parts: &[Part]| {
        // With no GROUP BY each range is a single group. Parts before
        // the value must be fixed by equality throughout that range.
        let n = if single { parts.iter().position(|p| Some(p.col) == value)? } else { heads.len() };
        if single && (n > fixed || !parts[..n].iter().all(|p| exact(p) && text_key(&t.columns[p.col].kind) == TextKey::No)) {
            return None;
        }
        (parts.len() >= n + value.iter().len()
            && heads.iter().all(|c| parts[..n].iter().any(|p| p.col == *c))
            && parts[..n].iter().all(|p| heads_key(t, p))
            && value.is_none_or(|v| parts[n].col == v && exact(&parts[n]))).then_some(n)
    };
    let keys = std::iter::once((None, &t.pk)).chain(t.seen().map(|(i, ix)| (Some(i), &ix.parts)));
    let (index, parts, n) = keys.filter(|(i, _)| src.hints[if single { 0 } else { 2 }].allows(*i) && which.is_none_or(|w| w == *i)).find_map(|(i, parts)| Some((i, parts, fits(parts)?)))?;
    if single && filter.iter().any(|e| {
        let mut outside = false;
        walk(e, &mut |x| outside |= column(x).is_some_and(|c| !parts[..=n].iter().any(|p| p.col == c)));
        outside
    }) {
        return None;
    }
    let index = index.map(|i| &t.indexes[i]);
    let id = index.map_or(0, |ix| ix.id);
    let mut lo = prefix(t.id, id);
    let base = lo.len();
    if which.is_none() {
        let hi = prefix_end(&lo);
        ranges.push((std::mem::take(&mut lo), hi));
    }
    ranges.sort();
    let mut groups = Groups::default();
    let covering = index.is_some() && filter.is_empty() && parts[..n + value.iter().len()].iter().all(|p| matches!(t.columns[p.col].kind, Kind::Int { .. }));
    if explain::on() {
        if single {
            explain::nothing("Select tables optimized away");
        } else {
            explain::seeks(sources, id, n + value.iter().len(), index.is_some() && !covering);
        }
        return Some(groups);
    }
    // What is asked of the groups' columns alone holds for a whole group.
    let (of_group, of_row): (Vec<&Expr>, Vec<&Expr>) = filter.iter().partition(|e| {
        let mut own = true;
        walk(e, &mut |x| if matches!(x, Expr::Col(..)) {
            own &= column(x).is_some_and(|c| heads.binary_search(&c).is_ok() && exact(parts.iter().find(|p| p.col == c).unwrap()));
        });
        own
    });
    let ctx2 = std::cell::RefCell::new(ctx);
    let passes = |row: &Row, conds: &[&Expr]| conds.iter().try_fold(true, |ok, c| Some(ok && truthy(&eval(c, &|q, n| lookup(sources, row, q, n), &mut ctx2.borrow_mut()).ok()?)));
    // (One row for all: whoever is done with it puts it back.)
    let spare = std::cell::Cell::new(Vec::new());
    let seconds = crate::zone::seconds_in(t);
    let row_of = |key: &[u8], bytes: Vec<u8>| -> Option<Row> {
        if covering {
            let mut at = base;
            // (All that is ever set in it is set again.)
            let mut vals: Vec<Value> = spare.take();
            vals.resize(t.columns.len(), Value::Null);
            for p in &parts[..n + value.iter().len()] {
                let unsigned = matches!(t.columns[p.col].kind, Kind::Int { unsigned: true, .. });
                let (v, len) = key_integer(key.get(at..)?, p.desc, unsigned)?;
                vals[p.col] = v;
                at += len;
            }
            return Some(vec![Some(vals.into())]);
        }
        let b = match index {
            Some(ix) => rd.get(&row_key(t, &pk_of_entry(t, ix, key, &bytes)?))?,
            None => bytes,
        };
        let mut row = spare.take();
        crate::value::row_decode_into(&b, t.columns.len(), src.need.as_deref(), &mut row).ok()?;
        crate::zone::unmark(&seconds, &mut row);
        Some(vec![Some(row.into())])
    };
    let done = |mut row: Row| {
        let mut vals = Vec::new();
        take_back(&mut row[0], &mut vals);
        spare.set(vals);
    };
    // A range on the column after the groups' (`v`, if there is one) narrows
    // inside each group: its bounds are the same in all.
    let after = value.or_else(|| parts.get(n).filter(|p| exact(p)).map(|p| p.col));
    let within = after.filter(|_| !single).and_then(|v| Some((v, by_col.get(&v)?))).and_then(|(v, _)| {
        let mut one = TableDef::clone(t);
        one.pk = vec![Part { ..parts[n].clone() }];
        one.indexes.clear();
        let only: HashMap<usize, Vec<Cond>> = conditions(0, filter, sources, &vec![None], &mut ctx2.borrow_mut()).into_iter().filter(|(c, _)| *c == v).collect();
        // (Both of two equal hours: no one range.)
        if only.values().flatten().any(|c| matches!(c, Cond::Eq(v) if v.iter().any(crate::zone::is_later))) {
            return None;
        }
        let plan = plan_from(&one, &only)?;
        let of = prefix(t.id, 0);
        let lo = plan.ranges.iter().map(|r| &r.0).min()?.strip_prefix(&of[..])?.to_vec();
        // (None: open, up to the end of the group.)
        let hi = plan.ranges.iter().map(|r| &r.1).max()?.strip_prefix(&of[..]).map(<[u8]>::to_vec);
        Some((lo, hi))
    });
    let (mut walked, mut refused) = (0, 0);
    // In a named zone the bytes of two keys do not tell which time is later
    // (with KEY (ts DESC) groups were left out): the reader knows.
    let odd = crate::zone::named() && crate::zone::has_stamp(t);
    // The first row (from the back: the last) of a range that passes.
    // `had`: the first of the group, which was read to find it.
    let find = |lo: &[u8], hi: &[u8], back: bool, had: Option<&(Vec<u8>, Vec<u8>)>, refused: &mut usize, kept: usize| -> Option<Option<Row>> {
        let (mut lo, mut hi, mut page) = (lo.to_vec(), hi.to_vec(), 1);
        let mut had = had.filter(|h| !back && !odd && h.0 >= lo);
        while odd || lo < hi {
            let (rows, more) = match had.take() {
                Some(h) if h.0 < hi => (vec![h.clone()], true),
                Some(_) => break,
                None => rd.scan_page(&lo, &hi, page, back),
            };
            for (k, v) in rows {
                let row = row_of(&k, v)?;
                // (Where an hour is there twice the first and the last
                // moment need not have the smallest and the largest time.)
                if value.is_some_and(|v| t.columns[v].stamp && crate::zone::twice(cell(&row, (0, v)))) {
                    return None;
                }
                if passes(&row, &of_row)? {
                    return Some(Some(row));
                }
                done(row);
                *refused += 1;
                if *refused > 64 + 16 * kept {
                    return None;
                }
                if back {
                    hi = k;
                } else {
                    lo = k;
                    lo.push(0);
                }
            }
            if !more {
                break;
            }
            page = 8;
        }
        Some(None)
    };
    for (mut lo, hi) in ranges.into_iter().filter(|(lo, hi)| lo < hi) {
        if single {
            // The prefix is already known. Skip NULLs without walking them,
            // and do not read the opposite end merely to discover the group.
            let mut at = base;
            for p in &parts[..n] {
                at += key_part_len(lo.get(at..)?, &t.columns[p.col].kind, p.desc)?;
            }
            let down = parts[n].desc;
            let mut start = lo.get(..at)?.to_vec();
            start.push(if down { 0xfe } else { 1 });
            let end = hi.min(prefix_end(&start));
            let start = lo.max(start);
            for (wanted, back) in [(min, down), (max, !down)] {
                if wanted {
                    if let Some(row) = find(&start, &end, back, None, &mut refused, 0)? {
                        groups.feed(how, sources, &row, 0, &mut ctx2.borrow_mut(), charge).ok()?;
                        done(row);
                    }
                }
            }
            continue;
        }
        while odd || lo < hi {
            // Avoid a seek per row on high-cardinality keys. Occasionally
            // sample a short page and abandon this plan if groups are tiny.
            let sample = walked % 64 == 32;
            let limit = if sample { 16 } else { 1 };
            walked += 1;
            if enough.is_some_and(|w| groups.list.len() as u64 > w) {
                return Some(groups);
            }
            let mut page = rd.scan(&lo, &hi, limit);
            let Some((key, _)) = page.first() else { break };
            let mut len = base;
            for p in &parts[..n] {
                len += key_part_len(key.get(len..)?, &t.columns[p.col].kind, p.desc)?;
            }
            let group = key.get(..len)?.to_vec();
            if sample && page.len() == limit && !page.last()?.0.starts_with(&group) {
                return None;
            }
            let end = prefix_end(&group);
            // (What is left of the range in this group. Their bytes alone do
            // not tell where a time of the later of two equal hours is.)
            let to = if hi.starts_with(&group) { hi.clone() } else { end.clone() };
            let from = Some(std::mem::replace(&mut lo, end)).filter(|l| l.starts_with(&group)).unwrap_or_else(|| group.clone());
            let kept = groups.list.len();
            let had = page.swap_remove(0);
            if !of_group.is_empty() && !row_of(&had.0, had.1.clone()).and_then(|row| { let ok = passes(&row, &of_group); done(row); ok })? {
                refused += 1;
                if refused > 256 + 16 * kept {
                    return None;
                }
                continue;
            }
            let mut feed = |row: Row| {
                let fed = groups.feed(how, sources, &row, 0, &mut ctx2.borrow_mut(), charge).ok();
                done(row);
                fed
            };
            if value.is_none() {
                let (mut from, mut to) = (from, to);
                if let Some((l, h)) = &within {
                    from = from.max([&group[..], l].concat());
                    if let Some(h) = h {
                        to = to.min([&group[..], h].concat());
                    }
                }
                if let Some(row) = find(&from, &to, false, Some(&had), &mut refused, kept)? {
                    feed(row)?;
                }
                continue;
            }
            // key_encode puts a 0/1 tag before each part and complements
            // the complete part for descending keys.
            let desc = parts[n].desc;
            let (front, last) = if desc { (max, min) } else { (min, max) };
            let mask = if desc { 0xff } else { 0 };
            let join = |tail: &[u8]| [&group[..], tail].concat();
            let nonnull = join(&[1 ^ mask]);
            let (mut a, mut b) = (nonnull.clone(), prefix_end(&nonnull));
            if let Some((l, h)) = &within {
                a = a.max(join(l));
                if let Some(h) = h {
                    b = b.min(join(h));
                }
            }
            let (a, b) = (a.max(from.clone()), b.min(to.clone()));
            // (Of texts that are equal the first is shown.)
            let texts = parts[..n].iter().any(|p| !exact(p));
            let mut found = false;
            if front || texts {
                if let Some(row) = find(&a, &b, false, Some(&had), &mut refused, kept)? {
                    found = true;
                    feed(row)?;
                }
            }
            if last && (found || !(front || texts)) {
                if let Some(row) = find(&a, &b, true, Some(&had), &mut refused, kept)? {
                    found = true;
                    feed(row)?;
                }
            }
            let nulls = within.as_ref().is_none_or(|(l, h)| l[..] <= [mask][..] && h.as_ref().is_none_or(|h| h[..] > [mask][..]));
            if !found && nulls {
                // All NULL: this group must still appear exactly once.
                let null = join(&[mask]);
                if let Some(row) = find(&null.clone().max(from), &prefix_end(&null).min(to), false, Some(&had), &mut refused, kept)? {
                    feed(row)?;
                }
            }
        }
    }
    Some(groups)
}

/// Group the rows of one long table on several threads, each with groups of
/// its own, put together at the end: the same groups, in the same order, as
/// one thread gives. None if the statement or the range is not for that, or
/// if anything went wrong: read by one thread, the first error in row order
/// is the one reported, and there is one set of groups to hold.
fn group_parallel(how: &Grouping, sources: &Sources, filter: &[Expr], subquery: bool, rd: &dyn Reader, ctx: &mut Ctx, charge: &Charge) -> Option<Groups> {
    let [src] = &sources[..] else { return None };
    let pure = |e: &Expr| {
        let mut ok = true;
        walk(e, &mut |x| ok &= !matches!(x, Expr::Func(f, _) if crate::funcs::varies(f)));
        ok
    };
    if subquery || !how.splits() || !filter.iter().all(pure) {
        return None;
    }
    let (start, end) = match plan_worth(src, 0, filter, sources, &vec![None], rd, ctx) {
        None if anyof::serves(sources, filter, rd, ctx) => return None,
        None => (prefix(src.def.id, 0), prefix(src.def.id, 1)),
        Some(p) if p.index.is_none() => match &merge_ranges(&p.ranges)[..] {
            [(a, b)] => (a.clone(), b.clone()),
            _ => return None,
        },
        Some(_) => return None,
    };
    let parts = std::sync::Mutex::new(Some(Vec::new()));
    let (list, base) = (&sources.list, &*ctx);
    let zone = crate::zone::here();
    let work = |rows: &mut crate::catalog::ParRows| {
        let _zone = zone.enter();
        let sources = Sources { list: list.clone(), found: Vec::new().into(), calm: false.into() };
        let src = &sources[0];
        let mut ctx = Ctx { rng: 0, ..base.clone() };
        let (pick, tested) = Pick::new(0, filter.iter(), &sources, &mut ctx);
        let mut groups = Groups::default();
        let mut row: Row = vec![Some(Vec::new().into())];
        let mut one = |at: u64, v: &[u8]| -> Result<(), String> {
            ctx.more.go_on()?;
            if !pick.passes(v)? {
                return Ok(());
            }
            pick.decode_into(v, src.def.columns.len(), row[0].as_mut().unwrap().own())?;
            for c in &filter[tested..] {
                if !truthy(&eval(c, &|q, n| lookup(&sources, &row, q, n), &mut ctx)?) {
                    return Ok(());
                }
            }
            groups.feed(how, &sources, &row, at, &mut ctx, charge)
        };
        let mut ok = true;
        rows(&mut |at, _, v| {
            ok = one(at, v).is_ok();
            ok
        });
        let mut parts = parts.lock().unwrap();
        match &mut *parts {
            Some(p) if ok => p.push(groups),
            _ => *parts = None,
        }
    };
    if !RowsBy::new(&src.def, src.need.as_deref(), rd).rd().parallel(&start, &end, &work) {
        return None;
    }
    put_together(parts.into_inner().unwrap()?, charge)
}

/// The groups of several threads as one thread would have given them.
fn put_together(mut parts: Vec<Groups>, charge: &Charge) -> Option<Groups> {
    // The largest first: the others go into it.
    parts.sort_by_key(|g| std::cmp::Reverse(g.list.len()));
    let mut parts = parts.into_iter();
    let mut all = parts.next()?;
    for p in parts {
        all.merge(p, charge).ok()?;
    }
    all.list.sort_by_key(|g| g.at);
    Some(all)
}

fn lookup(sources: &Sources, row: &Row, q: Option<&str>, n: &str) -> Option<Value> {
    if n.starts_with("@@") {
        return system_variable(n);
    }
    if n.starts_with('@') {
        return Some(Value::Null); // user variables are not kept yet
    }
    let v = value_in(sources, row, q, n);
    #[cfg(test)]
    COPIED.set(COPIED.get() + v.as_ref().map_or(0, value_bytes));
    v
}

#[cfg(test)]
thread_local! {
    /// Bytes of the values that expressions asked for.
    pub(crate) static COPIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// ---------- SELECT ----------

/// Run a SELECT. Reads only; `rd` should be one consistent state.
/// Runs subqueries for one statement (installed around select, update and
/// delete). Columns the subquery's own tables do not have come from the
/// outer row; a subquery that takes none is run once per statement.
fn subquery_runner<'a>(cat: &'a Catalog, rd: &'a dyn Reader, s: &'a Session) -> impl Fn(&Select, &dyn Fn(Option<&str>, &str) -> Option<Value>, bool, &mut Ctx) -> Result<Rc<Answer>, String> + 'a {
    subquery_runner_with(cat, rd, s, None)
}

/// `heads`: where the columns of the last one run go.
fn subquery_runner_with<'a>(cat: &'a Catalog, rd: &'a dyn Reader, s: &'a Session, heads: Option<&'a std::cell::RefCell<Vec<Column>>>) -> impl Fn(&Select, &dyn Fn(Option<&str>, &str) -> Option<Value>, bool, &mut Ctx) -> Result<Rc<Answer>, String> + 'a {
    let cache: std::cell::RefCell<HashMap<String, Rc<Answer>>> = std::cell::RefCell::new(HashMap::new());
    // The same without working out its text: by where the subquery stands,
    // and that it is still the one there. (One that is kept reads no outer
    // column wherever it stands: all its names are its own tables'.)
    #[allow(clippy::type_complexity)]
    let known: std::cell::RefCell<HashMap<(*const Select, bool), (Select, Rc<Answer>)>> = std::cell::RefCell::new(HashMap::new());
    let linked: std::cell::RefCell<Vec<((*const Select, bool), members::Linked)>> = std::cell::RefCell::new(Vec::new());
    move |sel, near, exists, ctx| {
        if let Some((cols, rows)) = explain::evaluates() {
            return Ok(Rc::new(Answer::new(cols, rows)));
        }
        // (Not a subquery, but the call of a stored function.)
        if let Some(name) = crate::functions::marker(sel) {
            let args = (0..).map_while(|i: usize| near(None, &i.to_string())).collect();
            return crate::functions::run(name, args, cat, rd, s, ctx).map(|v| Rc::new(Answer::new(1, vec![vec![v]])));
        }
        let place: (*const Select, bool) = (sel, exists);
        if let Some((_, hit)) = known.borrow().get(&place).filter(|k| k.0 == *sel) {
            return Ok(hit.clone());
        }
        let asked = sel;
        let keep = |a: &Rc<Answer>| {
            let mut known = known.borrow_mut();
            if known.len() >= 64 {
                known.clear();
            }
            known.insert(place, (asked.clone(), a.clone()));
        };
        // The row around it first, then the rows further out (a subquery
        // two levels in may name the outermost row, as MySQL).
        let far = |q: Option<&str>, n: &str| OUTER_ROWS.with(|o| o.borrow().iter().rev().find_map(|m| m.get(&(q.map(str::to_ascii_lowercase), n.to_ascii_lowercase())).cloned()));
        let chained = |q: Option<&str>, n: &str| near(q, n).or_else(|| far(q, n).map(|(v, _, _)| v));
        let outer: &dyn Fn(Option<&str>, &str) -> Option<Value> = &chained;
        // The collations of the rows further out come down with their
        // values (review of 5acb9e9: (SELECT (SELECT b.v = 'a') ...) with
        // v _bin compared folded two levels in).
        let near_modes = ctx.modes.clone();
        let mode_of = |q: Option<&str>, n: &str| -> (Option<TextMode>, Option<Kind>) {
            if near(q, n).is_some() {
                (near_modes.0.as_ref().and_then(|f| f(q, n)), near_modes.1.as_ref().and_then(|f| f(q, n)))
            } else {
                far(q, n).map(|(_, m, k)| (m, k)).unwrap_or((None, None))
            }
        };
        let outer_modes = {
            let mut far_modes: HashMap<(Option<String>, String), (Option<TextMode>, Option<Kind>)> = HashMap::new();
            OUTER_ROWS.with(|o| {
                for m in o.borrow().iter() {
                    for (k, (_, md, kd)) in m {
                        far_modes.insert(k.clone(), (*md, kd.clone()));
                    }
                }
            });
            if far_modes.is_empty() {
                near_modes.clone()
            } else {
                let far_modes = std::sync::Arc::new(far_modes);
                let (base, base_k, fm, fk) = (near_modes.0.clone(), near_modes.1.clone(), far_modes.clone(), far_modes);
                let key = |q: Option<&str>, n: &str| (q.map(str::to_ascii_lowercase), n.to_ascii_lowercase());
                crate::eval::Modes(
                    Some(std::sync::Arc::new(move |q: Option<&str>, n: &str| base.as_ref().and_then(|f| f(q, n)).or_else(|| fm.get(&key(q, n)).and_then(|x| x.0)))),
                    Some(std::sync::Arc::new(move |q: Option<&str>, n: &str| base_k.as_ref().and_then(|f| f(q, n)).or_else(|| fk.get(&key(q, n)).and_then(|x| x.1.clone())))),
                    near_modes.2.clone(),
                )
            }
        };
        if heads.is_none() && !explain::on() {
            let mut linked = linked.borrow_mut();
            let l = match linked.iter().position(|l| l.0 == place && l.1.of == *sel) {
                Some(i) => &mut linked[i].1,
                None => {
                    linked.retain(|l| l.0 != place);
                    if linked.len() >= 64 {
                        linked.clear();
                    }
                    linked.push((place, members::Linked::new(sel)));
                    &mut linked.last_mut().expect("just put").1
                }
            };
            if let Some(a) = l.answer(near, &mode_of, exists, cat, rd, s, ctx) {
                return Ok(Rc::new(a));
            }
        }
        let block = explain::number();
        // (A write's subqueries still name views.)
        let expanded;
        let sel = if crate::views::named(sel, cat, s) {
            ctx.more.through_views(s);
            let e = crate::views::expand(sel, cat, s)?;
            expanded = crate::functions::select(&e, cat, s)?.unwrap_or(e);
            &expanded
        } else {
            sel
        };
        // A derived table (a WITH name's too) may read the outer row, as
        // MySQL 8.0.14+ (review of 62b5950: (WITH c AS (SELECT t.id) ...)
        // was 1054): bound before it is run.
        let outer_bound;
        // This row's WITH results, let go when it is done.
        let mut row_ctes: HashMap<u64, u64> = HashMap::new();
        let (sel, derived_outer) = if has_derived(sel) {
            let (b, c) = bind_derived(sel, cat, rd, s, outer, &outer_modes, &mut row_ctes)?;
            outer_bound = b;
            (&outer_bound, c)
        } else {
            (sel, false)
        };
        // What the subqueries in `q` name of the rows outside it.
        let passed_to = |q: &Select| -> HashMap<(Option<String>, String), (Value, Option<TextMode>, Option<Kind>)> {
            let mut deeper: Vec<(Option<String>, String)> = Vec::new();
            nested_cols(q, &mut deeper);
            if crate::zone::named() {
                // (And which of two equal hours a TIMESTAMP is of.)
                deeper.extend(deeper.clone().into_iter().map(|(q, n)| (q, crate::zone::second_of(&n))));
            }
            deeper
                .into_iter()
                .filter_map(|(q, n)| {
                    let v = outer(q.as_deref(), &n)?;
                    let (m, k) = mode_of(q.as_deref(), &n);
                    Some(((q.as_ref().map(|q| q.to_ascii_lowercase()), n.to_ascii_lowercase()), (v, m, k)))
                })
                .collect()
        };
        let deeper;
        let (sel, derived_outer) = if crate::parser::ANY_DEEPER.load(std::sync::atomic::Ordering::Relaxed) {
            let mut b = sel.clone();
            let c = bind_deeper(&mut b, 0, &mut row_ctes, &mut |t, ids| bind_derived(&Select { from: Some(t.clone()), ..Select::nothing() }, cat, rd, s, outer, &outer_modes, ids), &|q| {
                let mut names = Vec::new();
                nested_cols(q, &mut names);
                if !names.iter().any(|(q, n)| outer(q.as_deref(), n).is_some()) || !crate::views::looks_out(q, recursive_self(q).is_some(), cat, s) {
                    return None;
                }
                let mut rows = OUTER_ROWS.with(|o| o.borrow().clone());
                rows.push(passed_to(q));
                Some(rows)
            })?;
            deeper = b;
            (&deeper, derived_outer || c)
        } else {
            (sel, derived_outer)
        };
        struct Forget(Vec<u64>);
        impl Drop for Forget {
            fn drop(&mut self) {
                CTES.with(|c| {
                    let mut c = c.borrow_mut();
                    for id in &self.0 {
                        c.1.remove(id);
                    }
                });
                AROUND.with(|a| a.borrow_mut().retain(|id, _| !self.0.contains(id)))
            }
        }
        let _forget = Forget(row_ctes.into_values().collect());
        // Held for them while it runs, for those in its derived tables too.
        struct Passed(bool);
        impl Passed {
            fn new(rows: HashMap<(Option<String>, String), (Value, Option<TextMode>, Option<Kind>)>) -> Passed {
                let any = !rows.is_empty();
                if any {
                    OUTER_ROWS.with(|o| o.borrow_mut().push(rows));
                }
                Passed(any)
            }
        }
        impl Drop for Passed {
            fn drop(&mut self) {
                if self.0 {
                    OUTER_ROWS.with(|o| o.borrow_mut().pop());
                }
            }
        }
        let _passed_first = Passed::new(if derived_outer { passed_to(sel) } else { HashMap::new() });
        // Derived tables first, so binding sees their columns.
        let held;
        let (sel, cat, rd): (&Select, &Catalog, &dyn Reader) = if has_derived(sel) {
            let saved = ctx.modes.clone();
            let d = derive(sel, cat, rd, ctx, s);
            ctx.modes = saved;
            held = d?;
            (&held.0, &held.1.cat, &held.1)
        } else {
            (sel, cat, rd)
        };
        // information_schema is built for it too, so binding sees its
        // tables (EXISTS (SELECT ... FROM information_schema.TABLES) was 1146).
        let info;
        let (cat, rd): (&Catalog, &dyn Reader) = if sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).any(|t| t.sub.is_none() && crate::infoschema::is_info_schema(t.db.as_deref().unwrap_or(&s.database))) {
            info = crate::infoschema::build(cat, rd, s.access.as_deref());
            (&info.cat, &info)
        } else {
            (cat, rd)
        };
        let (mut bound, correlated) = bind_outer(sel, cat, s, outer, &outer_modes)?;
        let passed = passed_to(&bound);
        let correlated = correlated || derived_outer || !passed.is_empty();
        let _passed = Passed::new(passed);
        explain::subquery(correlated, block);
        if exists && bound.limit.is_none() && bound.order_by.is_empty() && bound.union.is_empty() {
            bound.limit = Some(1);
        }
        // (As it was asked: two derived tables of one name are not the same
        // table, and `bound` knows only the name.)
        // (What differs from call to call is asked for each row, as MySQL.
        // A derived table is made once.)
        let text = format!("{:?}", bound);
        let varying = ["rand", "uuid", "uuid_short", "random_bytes", "sleep"].iter().any(|f| text.contains(&format!("Func(\"{}\"", f))) || crate::functions::varied(&text);
        let once = !correlated && !varying;
        let key = once.then(|| format!("{}{:?}", exists, asked));
        if let Some(hit) = key.as_ref().and_then(|k| cache.borrow().get(k).cloned()) {
            keep(&hit);
            return Ok(hit);
        }
        // The subquery's collations are its own; the outer ones come back after.
        let saved = ctx.modes.clone();
        let rs = select(&bound, cat, rd, ctx, s);
        ctx.modes = saved;
        let rs = rs?;
        if let Some(h) = heads {
            *h.borrow_mut() = rs.columns.clone();
        }
        if key.is_some() {
            if let [Column { kind: Some(kind @ (Kind::Date | Kind::DateTime { .. })), .. }] = rs.columns.as_slice() {
                crate::eval::scalar_kind(asked, kind);
            }
        }
        let out = Rc::new(members::answer_of(rs, key.is_some()));
        if let Some(k) = key {
            cache.borrow_mut().insert(k, out.clone());
            keep(&out);
        }
        Ok(out)
    }
}

thread_local! {
    /// Values of rows further out that running subqueries hand to theirs.
    static OUTER_ROWS: std::cell::RefCell<OuterRows> = std::cell::RefCell::new(Vec::new());
}

/// The columns named in the subqueries inside `sel` (at any depth, derived
/// tables' queries too), not in `sel`'s own expressions.
fn nested_cols(sel: &Select, out: &mut Vec<(Option<String>, String)>) {
    fn of_select(sel: &Select, out: &mut Vec<(Option<String>, String)>) {
        for e in select_exprs(sel) {
            walk(e, &mut |x| match x {
                Expr::Col(q, n) if !n.starts_with('@') => out.push((q.clone(), n.clone())),
                Expr::Subquery(s) | Expr::Exists(s) => of_select(s, out),
                _ => {}
            });
        }
        for t in sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)) {
            if let Some(s) = &t.sub {
                of_select(s, out);
            }
        }
        for (_, m) in &sel.union {
            of_select(m, out);
        }
    }
    for e in select_exprs(sel) {
        walk(e, &mut |x| {
            if let Expr::Subquery(s) | Expr::Exists(s) = x {
                of_select(s, out);
            }
        });
    }
    for t in sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)) {
        if let Some(s) = &t.sub {
            of_select(s, out);
        }
    }
    for (_, m) in &sel.union {
        nested_cols(m, out);
    }
}

/// A SELECT's own expressions (list, joins, WHERE, GROUP BY, HAVING, ORDER BY).
pub(crate) fn select_exprs(sel: &Select) -> Vec<&Expr> {
    let mut v: Vec<&Expr> = sel.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None }).collect();
    v.extend(sel.filter.iter().chain(sel.having.iter()).chain(sel.group_by.iter()).chain(sel.order_by.iter().map(|(e, _)| e)).chain(sel.joins.iter().flat_map(|j| j.ons())));
    v
}

thread_local! {
    /// The rows around WITH queries that are read further in (bind_deeper).
    static AROUND: std::cell::RefCell<HashMap<u64, OuterRows>> = std::cell::RefCell::new(HashMap::new());
}

/// While it lives no row is around what is read (`parser::CTE_CLOSED`).
struct Alone(OuterRows);

impl Alone {
    /// But those that are kept for the WITH query `id`.
    fn new(id: u64) -> Alone {
        let kept = AROUND.with(|a| a.borrow().get(&crate::parser::cte_id(id)).cloned()).unwrap_or_default();
        Alone(OUTER_ROWS.with(|o| o.replace(kept)))
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        OUTER_ROWS.with(|o| *o.borrow_mut() = std::mem::take(&mut self.0));
    }
}

/// While it lives, nothing of the statement that runs on this thread is seen by
/// what is run in its midst (the body of a stored function), and is there
/// again after that.
pub(crate) struct Aside {
    _alone: Alone,
    ctes: (usize, HashMap<u64, Rc<HeldCte>>),
    around: HashMap<u64, OuterRows>,
    flags: HashMap<String, Vec<(String, u16)>>,
    compared: Option<String>,
    _strict: crate::exec::StrictWrite,
}

impl Aside {
    pub(crate) fn new() -> Aside {
        Aside {
            ctes: CTES.take(),
            _alone: Alone(OUTER_ROWS.take()),
            around: AROUND.take(),
            flags: DERIVED_FLAGS.take(),
            compared: COMPARED.take(),
            _strict: crate::exec::StrictWrite::set(false),
        }
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        CTES.set(std::mem::take(&mut self.ctes));
        AROUND.set(std::mem::take(&mut self.around));
        DERIVED_FLAGS.set(std::mem::take(&mut self.flags));
        COMPARED.set(self.compared.take());
    }
}

type OuterRows = Vec<HashMap<(Option<String>, String), (Value, Option<TextMode>, Option<Kind>)>>;

/// `sel` with the outer row's columns put in its derived tables' queries
/// (innermost first; a query with derived tables of its own is bound only
/// in those); true if any was. Such a table is not shared with the other
/// places its WITH name stands (it is this row's).
fn bind_derived(sel: &Select, cat: &Catalog, rd: &dyn Reader, s: &Session, outer: &dyn Fn(Option<&str>, &str) -> Option<Value>, modes: &crate::eval::Modes, ids: &mut HashMap<u64, u64>) -> Result<(Select, bool), String> {
    let mut b = sel.clone();
    let mut any = false;
    let tables: Vec<TableRef> = if sel.joins.iter().any(|j| j.table.lateral) { sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).cloned().collect() } else { Vec::new() };
    for (at, t) in b.from.iter_mut().chain(b.joins.iter_mut().map(|j| &mut j.table)).enumerate() {
        let lateral = t.lateral;
        let Some(sub) = t.sub.as_mut() else { continue };
        let closed = t.shared.is_some_and(|id| id & crate::parser::CTE_CLOSED != 0);
        let further = |q: Option<&str>, n: &str| if closed || lateral && lateral::sibling(&tables[..at], q, n, cat, s) { None } else { outer(q, n) };
        let outer: &dyn Fn(Option<&str>, &str) -> Option<Value> = &further;
        let (mut q, mut c) = bind_derived(sub, cat, rd, s, outer, modes, ids)?;
        if let Some(own) = recursive_self(&q) {
            let (q2, c2) = bind_recursive(&q, &own, t.cols.as_deref(), cat, rd, s, outer, modes)?;
            q = q2;
            c |= c2;
        } else if !has_derived(&q) {
            let (q2, c2) = bind_outer(&q, cat, s, outer, modes)?;
            q = q2;
            c |= c2;
        }
        // (What a subquery in it names of the outer row is found when that
        // runs, but it is this row's all the same.)
        if c || !closed && crate::views::looks_out(&q, recursive_self(&q).is_some(), cat, s) {
            **sub = q;
            // This row's own result: shared by the places that name it in
            // this row (review of 2be1523: UUID() differed), made anew
            // for the next row.
            t.shared = t.shared.map(|id| *ids.entry(crate::parser::cte_id(id)).or_insert_with(crate::parser::next_cte_id) | id & !crate::parser::cte_id(id));
            any = true;
        }
    }
    // A union's members have derived tables of their own (review of
    // e873cbe: b AS (SELECT .. FROM a UNION ALL SELECT .. FROM a)).
    for (_, m) in b.union.iter_mut() {
        let (mb, c) = bind_derived(m, cat, rd, s, outer, modes, ids)?;
        if c {
            *m = mb;
            any = true;
        }
    }
    Ok((b, any))
}

/// The WITH queries of `sel` that its subqueries read, bound (by `bind`) to
/// the row around `sel`, whose rows alone they may name: not those of `sel` or
/// of a query between. (`by`: how far in `sel` is from the one that is run.)
/// `named`: the rows around it, if a subquery in it may name them. True if any
/// named that row.
fn bind_deeper(sel: &mut Select, by: usize, ids: &mut HashMap<u64, u64>, bind: &mut dyn FnMut(&TableRef, &mut HashMap<u64, u64>) -> Result<(Select, bool), String>, named: &dyn Fn(&Select) -> Option<OuterRows>) -> Result<bool, String> {
    let (mut any, mut bad) = (false, None);
    let mut inside = |e: &mut Expr| {
        let mut asks = false;
        walk(e, &mut |x| asks |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
        if !asks {
            return;
        }
        *e = window::replace(e, &mut |x| {
            let mut sub = |q: &Select| {
                let mut q = q.clone();
                match bind_deeper(&mut q, by + 1, ids, bind, named) {
                    Ok(c) => any |= c,
                    Err(e) => bad = Some(e),
                }
                Box::new(q)
            };
            match x {
                Expr::Subquery(q) => Some(Expr::Subquery(sub(q))),
                Expr::Exists(q) => Some(Expr::Exists(sub(q))),
                _ => None,
            }
        });
    };
    for i in sel.items.iter_mut() {
        if let SelItem::Expr(e, _) = i {
            inside(e);
        }
    }
    for e in sel.joins.iter_mut().flat_map(|j| j.ons_mut()).chain(sel.filter.iter_mut()).chain(sel.group_by.iter_mut()).chain(sel.having.iter_mut()).chain(sel.order_by.iter_mut().map(|o| &mut o.0)) {
        inside(e);
    }
    if let Some(e) = bad {
        return Err(e);
    }
    for t in sel.from.iter_mut().chain(sel.joins.iter_mut().map(|j| &mut j.table)) {
        let depth = match t.shared {
            Some(id) if id & crate::parser::CTE_CLOSED != 0 => continue,
            Some(id) => crate::parser::cte_depth(id),
            None => 0,
        };
        let own = depth == by && by > 0 && t.shared.is_some();
        if own {
            let (mut one, c) = bind(t, ids)?;
            if let Some(bound) = one.from.take() {
                *t = bound;
            }
            any |= c;
        }
        let Some(sub) = t.sub.as_mut() else { continue };
        let Some(by) = (by + usize::from(t.lateral)).checked_sub(depth) else { continue };
        let c = bind_deeper(sub, by, ids, bind, named)?;
        any |= c;
        if c && !own {
            // (It reads what is this row's, so it is so as well.)
            t.shared = t.shared.map(|id| *ids.entry(crate::parser::cte_id(id)).or_insert_with(crate::parser::next_cte_id) | id & !crate::parser::cte_id(id));
        }
        if own {
            // (What a subquery in it names of the rows around it is found
            // there: kept for when it is run, among the rows between.)
            let rows = named(sub);
            t.shared = t.shared.map(|id| crate::parser::cte_id(id) | crate::parser::CTE_CLOSED);
            if let (Some(rows), Some(id)) = (rows, t.shared) {
                AROUND.with(|a| a.borrow_mut().insert(crate::parser::cte_id(id), rows));
            }
        }
    }
    for (_, m) in sel.union.iter_mut() {
        any |= bind_deeper(m, by, ids, bind, named)?;
    }
    Ok(any)
}

/// A recursive WITH query bound to the outer row: its first members as any
/// query, the others against a stand-in for the name itself (its column
/// names, from the WITH list or the first member).
fn bind_recursive(q: &Select, own: &str, names: Option<&[String]>, cat: &Catalog, rd: &dyn Reader, s: &Session, outer: &dyn Fn(Option<&str>, &str) -> Option<Value>, modes: &crate::eval::Modes) -> Result<(Select, bool), String> {
    let reads = |m: &Select| recursive_self(&Select { union: Vec::new(), ..m.clone() }).is_some();
    let mut head = q.clone();
    let members = std::mem::take(&mut head.union);
    let k = members.iter().position(|(_, m)| reads(m)).unwrap_or(members.len());
    head.union = members[..k].to_vec();
    let (mut out, mut any) = bind_outer(&head, cat, s, outer, modes)?;
    let cols: Vec<String> = match names {
        Some(n) => n.to_vec(),
        None => head
            .items
            .iter()
            .map(|i| match i {
                SelItem::Expr(_, Some(a)) => Some(a.clone()),
                SelItem::Expr(Expr::Col(_, n), None) => Some(n.clone()),
                SelItem::Expr(e, None) => Some(expr_text(e)),
                _ => None,
            })
            .collect::<Option<_>>()
            .ok_or_else(|| "a recursive WITH query reading the outer row needs its columns named (not *) yet".to_string())?,
    };
    let mut ov = Derived { cat: cat.clone(), rows: std::collections::BTreeMap::new(), base: rd, _charges: Vec::new(), numbered: false, ids: Vec::new(), values: Vec::new() };
    let defs = cols.iter().map(|n| ColDef { stamp: false, shown: crate::recast::Shown::default(), name: n.clone(), kind: Kind::Text { max_chars: None, max_bytes: None, mode: TextMode::default(), members: None, cs: crate::value::Charset::Full, fixed: false }, nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false }).collect();
    ov.hold(own, defs, std::iter::empty::<Vec<Value>>());
    for (op, m) in &members[k..] {
        let (mb, c) = bind_outer(m, &ov.cat, s, outer, modes)?;
        out.union.push((*op, mb));
        any |= c;
    }
    Ok((out, any))
}

/// A value of a row further out (or of a trigger's row, fire.rs) as an
/// expression that goes on as the column it is of. `several`: it stands in an
/// expression whose arguments decide a type together; `moment`: the moment a
/// TIMESTAMP is, with so many digits.
pub(crate) fn of_outer(v: &Value, mode: Option<TextMode>, kind: Option<Kind>, several: bool, greatest: bool, moment: &dyn Fn(u8) -> Option<Expr>) -> Expr {
    // (Its collation decides inside too.)
    let lit = match mode {
        // (A column's collation, not an explicit COLLATE: P192.)
        Some(m) if matches!(v, Value::Text(_)) => Expr::Func(crate::eval::OF_COLLATION.into(), vec![value_lit(v), Expr::Lit(Lit::Str(m.collation().into())), Expr::Lit(Lit::Bool(true))]),
        _ => value_lit(v),
    };
    // Its type too: a date stays a date (+ 0, comparisons), an ENUM
    // keeps its members' numbers.
    if v.is_null() {
        // (Beside a number too: IFNULL(o.s, 0) is a text.)
        return kind.filter(|_| several).and_then(|k| whole::null_of(&k)).unwrap_or(lit);
    }
    // A binary string compares as bytes (its literal, 0x..., would not).
    if matches!(v, Value::Bytes(_)) {
        return Expr::Cast { e: Box::new(lit), ty: "binary".into() };
    }
    match kind {
        Some(Kind::Json) if greatest => Expr::Cast { e: Box::new(lit), ty: "json".into() },
        Some(Kind::Date) => Expr::Func(crate::eval::AS_COLUMN.into(), vec![Expr::Cast { e: Box::new(lit), ty: "date".into() }]),
        // (A TIMESTAMP of the later of two equal hours: zone::sought.)
        Some(Kind::DateTime { fsp }) => moment(fsp).unwrap_or_else(|| {
            let x = Expr::Cast { e: Box::new(lit), ty: format!("datetime({})", fsp) };
            Expr::Func(crate::eval::AS_COLUMN.into(), vec![x])
        }),
        // (Leader, after d9a81b0: (SELECT b.t < '5:0:0') read the
        // text as a text, not as a time as next to the column.)
        Some(Kind::Time { fsp }) => Expr::Func(crate::eval::AS_COLUMN.into(), vec![Expr::Cast { e: Box::new(lit), ty: format!("time({})", fsp) }]),
        Some(Kind::Text { members: Some(m), .. }) => Expr::Func(
            crate::eval::OF_MEMBERS.into(),
            [lit, Expr::Lit(Lit::Str(if m.set { "set" } else { "enum" }.into()))].into_iter().chain(m.names.iter().map(|x| Expr::Lit(Lit::Str(x.clone())))).collect(),
        ),
        _ if several && matches!(lit, Expr::Lit(Lit::Num(_)) | Expr::Unary(..)) => Expr::Func(crate::eval::OF_ROW.into(), vec![lit]),
        _ => lit,
    }
}

/// The value of an expression that reads no row but those of its subqueries,
/// as one of `kind` takes it.
pub(crate) fn value_of(e: &Expr, kind: Option<&Kind>, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<Value, String> {
    let e = kind.map_or_else(|| e.clone(), |k| into_kind(e, k, &Sources::default()));
    let sel = Select { items: vec![SelItem::Expr(e, None)], ..Select::nothing() };
    Ok(select(&sel, cat, rd, ctx, s)?.rows.pop().and_then(|mut r| r.pop()).unwrap_or(Value::Null))
}


/// `sel` with every column its own tables do not have replaced by the outer
/// row's value; true if any was (a correlated subquery).
fn bind_outer(sel: &Select, cat: &Catalog, s: &Session, outer: &dyn Fn(Option<&str>, &str) -> Option<Value>, modes: &crate::eval::Modes) -> Result<(Select, bool), String> {
    let inner = match &sel.from {
        Some(f) => resolve_sources(f, &sel.joins, cat, s)?,
        None => Sources::default(),
    };
    // (A JSON_TABLE's document names none of its columns.)
    let aliases: Vec<String> = sel.items.iter().filter(|_| sel.table.is_none()).filter_map(|i| if let SelItem::Expr(_, Some(a)) = i { Some(a.to_ascii_lowercase()) } else { None }).collect();
    let mut correlated = false;
    let mut fix = |e: &Expr| -> Expr {
        let several = whole::any(e);
        let mut greatest = false;
        walk(e, &mut |x| greatest |= matches!(x, Expr::Func(n, _) if n == "greatest"));
        map_cols(e, &mut |q, n| {
            if n.starts_with('@') || q.is_some_and(|q| q.starts_with(crate::parser::USING_LEFT)) || locate(&inner, q, n).is_some() || (q.is_none() && aliases.contains(&n.to_ascii_lowercase())) {
                return None;
            }
            let v = outer(q, n)?;
            correlated = true;
            let (mode, kind) = (modes.0.as_ref().and_then(|f| f(q, n)), modes.1.as_ref().and_then(|f| f(q, n)));
            Some(of_outer(&v, mode, kind, several, greatest, &|fsp| crate::zone::moment_lit(q, n, fsp, outer)))
        })
    };
    let mut b = sel.clone();
    for it in b.items.iter_mut() {
        if let SelItem::Expr(e, _) = it {
            *e = fix(e);
        }
    }
    for j in b.joins.iter_mut() {
        j.ons_mut().for_each(|e| *e = fix(e));
    }
    b.filter = b.filter.as_ref().map(&mut fix);
    b.group_by = b.group_by.iter().map(&mut fix).collect();
    b.having = b.having.as_ref().map(&mut fix);
    b.order_by = b.order_by.iter().map(|(e, d)| (fix(e), *d)).collect();
    // Union members bind against their own tables.
    for (_, m) in b.union.iter_mut() {
        let (mb, c) = bind_outer(m, cat, s, outer, modes)?;
        *m = mb;
        correlated |= c;
    }
    Ok((b, correlated))
}

/// A copy of `e` with columns replaced where `f` answers (nested subqueries
/// are left to their own binding).
/// `e` with table qualifiers dropped from its columns (a union's ORDER BY
/// names result columns).
pub(crate) fn unqualify(e: &Expr) -> Expr {
    map_cols(e, &mut |q, n| q.map(|_| Expr::Col(None, n.to_string())))
}

pub(crate) fn map_cols(e: &Expr, f: &mut dyn FnMut(Option<&str>, &str) -> Option<Expr>) -> Expr {
    macro_rules! m {
        ($x:expr) => {
            Box::new(map_cols($x, f))
        };
    }
    match e {
        Expr::Col(q, n) => f(q.as_deref(), n).unwrap_or_else(|| e.clone()),
        Expr::Func(n, args) => Expr::Func(n.clone(), args.iter().map(|a| map_cols(a, f)).collect()),
        Expr::Unary(o, a) => Expr::Unary(o, m!(a)),
        Expr::Binary(o, a, b) => {
            let a = m!(a);
            Expr::Binary(o.clone(), a, m!(b))
        }
        Expr::In { e, list, not } => {
            let e2 = m!(e);
            Expr::In { e: e2, list: list.iter().map(|a| map_cols(a, f)).collect(), not: *not }
        }
        Expr::Between { e, lo, hi, not } => {
            let (e2, lo2) = (m!(e), m!(lo));
            Expr::Between { e: e2, lo: lo2, hi: m!(hi), not: *not }
        }
        Expr::Like { e, pat, not } => {
            let e2 = m!(e);
            Expr::Like { e: e2, pat: m!(pat), not: *not }
        }
        Expr::Is { e, what, not } => Expr::Is { e: m!(e), what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => {
            let operand = operand.as_ref().map(|o| m!(o));
            let arms = arms.iter().map(|(a, b)| (map_cols(a, f), map_cols(b, f))).collect();
            Expr::Case { operand, arms, otherwise: otherwise.as_ref().map(|o| m!(o)) }
        }
        Expr::Cast { e, ty } => Expr::Cast { e: m!(e), ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: m!(e), path: path.clone(), unquote: *unquote },
        other => other.clone(),
    }
}

/// A scalar subquery compared with something, whose column has a binary
/// collation, marked with it (eval::OF_COLLATION), as MySQL compares it
/// under its column's collation (P186: ci = (SELECT MAX(z.vb) ...) and
/// ci = (SELECT MAX(z.ub) ...) compared folded).
pub(crate) fn mark_subqueries(e: &Expr, cat: &Catalog, s: &Session) -> Expr {
    let of = |sub: &Select| -> Option<TextMode> {
        let at = crate::parser::rows::place(sub).map(|p| p.1);
        let item = match (sub.items.as_slice(), at) {
            ([SelItem::Expr(item, _)], _) => item,
            (l, Some(at)) if at < l.len() => if let SelItem::Expr(item, _) = &l[at] { item } else { return None },
            _ => return None,
        };
        let from = sub.from.as_ref()?;
        let sources = resolve_sources(from, &sub.joins, cat, s).ok()?;
        let ctx = Ctx { modes: modes_for(&sources), ..Ctx::default() };
        crate::eval::expr_mode(item, &ctx)
    };
    let mark = |x: &Expr| -> Expr {
        let x = mark_subqueries(x, cat, s);
        match &x {
            Expr::Subquery(sub) => match of(sub) {
                Some(m) => Expr::Func(crate::eval::OF_COLLATION.into(), vec![x.clone(), Expr::Lit(Lit::Str(m.collation().into()))]),
                None => x,
            },
            _ => x,
        }
    };
    match e {
        Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<>" | "!=" | "<" | "<=" | ">" | ">=" | "<=>") => Expr::Binary(o.clone(), Box::new(mark(a)), Box::new(mark(b))),
        Expr::Binary(o, a, b) => Expr::Binary(o.clone(), Box::new(mark_subqueries(a, cat, s)), Box::new(mark_subqueries(b, cat, s))),
        Expr::Unary(o, a) => Expr::Unary(o, Box::new(mark_subqueries(a, cat, s))),
        Expr::Func(n, a) if n != crate::eval::OF_COLLATION => Expr::Func(n.clone(), a.iter().map(|x| mark_subqueries(x, cat, s)).collect()),
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| Box::new(mark_subqueries(o, cat, s))),
            arms: arms.iter().map(|(w, v)| (mark_subqueries(w, cat, s), mark_subqueries(v, cat, s))).collect(),
            otherwise: otherwise.as_ref().map(|o| Box::new(mark_subqueries(o, cat, s))),
        },
        other => other.clone(),
    }
}

fn mark_select(sel: &Select, cat: &Catalog, s: &Session) -> Select {
    let mut b = sel.clone();
    for it in b.items.iter_mut() {
        if let SelItem::Expr(e, _) = it {
            *e = mark_subqueries(e, cat, s);
        }
    }
    b.filter = b.filter.as_ref().map(|e| mark_subqueries(e, cat, s));
    b.having = b.having.as_ref().map(|e| mark_subqueries(e, cat, s));
    for j in b.joins.iter_mut() {
        j.ons_mut().for_each(|e| *e = mark_subqueries(e, cat, s));
    }
    b
}

/// Does the expression hold a subquery?
pub fn has_subquery(e: &Expr) -> bool {
    let mut found = false;
    walk(e, &mut |x| found |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
    found
}

/// Does the statement hold a subquery (then it reads tables even without
/// FROM)?
pub fn uses_subquery(sel: &Select) -> bool {
    if !sel.union.is_empty() {
        return true;
    }
    let mut found = false;
    let mut look = |e: &Expr| walk(e, &mut |x| found |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
    for it in &sel.items {
        if let SelItem::Expr(e, _) = it {
            look(e);
        }
    }
    sel.filter.iter().chain(sel.having.iter()).chain(sel.group_by.iter()).chain(sel.order_by.iter().map(|(e, _)| e)).chain(sel.joins.iter().flat_map(|j| j.ons())).for_each(&mut look);
    found
}

/// The column a computed item gives.
fn computed_column(e: &Expr, sources: &Sources, ctx: &Ctx, title: String) -> Column {
    Column {
        nullable: maybe_null(e, sources),
        kind: crate::functions::gives(e).or_else(|| whole::moment(e, sources)).or_else(|| made_kind(e, sources)),
        mode: crate::eval::expr_mode(e, ctx),
        sort: if matches!(e, Expr::Lit(Lit::Null)) { Sort::Null } else if date_kind(e, sources).is_none() && is_text(e, sources) { Sort::Text } else { shown_digits(e, sources).map_or(Sort::Unknown, Sort::Digits) },
        whole: matches!(num_kind(e, sources), Some(Kind::Int { .. })).then(|| unsigned_bits(e, sources).is_some()),
        ..Column::computed(title)
    }
}

/// `sub` with its derived tables as tables of the catalog that goes with it,
/// by the types of their items (not run). Some(None): it has none. None: a
/// type that is not known here.
fn held_tables(sub: &Select, cat: &Catalog, s: &Session, ctx: &Ctx, outer: &Sources) -> Option<Option<(Catalog, Select)>> {
    if !sub.from.iter().chain(sub.joins.iter().map(|j| &j.table)).any(|t| t.sub.is_some()) {
        return Some(None);
    }
    let mut c = cat.clone();
    let mut out = sub.clone();
    for t in out.from.iter_mut().chain(out.joins.iter_mut().map(|j| &mut j.table)) {
        let Some(inner) = t.sub.take() else { continue };
        let inner = starless(&inner, &c, s, ctx, outer)?;
        let mut columns = Vec::new();
        for (i, it) in inner.items.iter().enumerate() {
            let SelItem::Expr(e, alias) = it else { return None };
            let name = t.cols.as_ref().and_then(|n| n.get(i).cloned()).or_else(|| alias.clone()).unwrap_or_else(|| match e {
                Expr::Col(_, n) => n.clone(),
                _ => expr_text(e),
            });
            let one = Select { items: vec![SelItem::Expr(e.clone(), None)], union: Vec::new(), ..inner.clone() };
            let col = sub_column(&one, &c, s, ctx, outer)?;
            columns.push(ColDef { stamp: false, shown: crate::recast::Shown::default(), name, kind: col.shown_kind(), nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false });
        }
        let name = format!("{}.{}", DERIVED_DB, t.name);
        Arc::make_mut(&mut c.tables).insert(name.clone(), Arc::new(TableDef { id: DERIVED_BASE, name, columns, pk: Vec::new(), indexes: Vec::new(), foreign_keys: Vec::new(), checks: Vec::new(), comment: None, auto_increment_start: None, temporary: false, trusted: false, numbered: false }));
        t.db = Some(DERIVED_DB.to_string());
        t.cols = None;
    }
    Some(Some((c, out)))
}

/// `sub` with the columns that its `*` stands for.
fn starless(sub: &Select, cat: &Catalog, s: &Session, ctx: &Ctx, outer: &Sources) -> Option<Select> {
    if sub.items.iter().all(|i| matches!(i, SelItem::Expr(..))) {
        return Some(sub.clone());
    }
    let held = held_tables(sub, cat, s, ctx, outer)?;
    let (cat, from) = held.as_ref().map_or((cat, sub), |h| (&h.0, &h.1));
    let sources = resolve_sources(from.from.as_ref()?, &from.joins, cat, s).ok()?;
    let mut items = Vec::new();
    for it in unjoined(&sub.items, &sources) {
        match it {
            SelItem::Wild(q) => {
                for src in sources.iter().filter(|x| q.as_ref().is_none_or(|q| called(&x.binding, q))) {
                    items.extend(src.def.columns.iter().filter(|c| !hidden(&c.name)).map(|c| SelItem::Expr(Expr::Col(Some(src.binding.clone()), c.name.clone()), Some(c.name.clone()))));
                }
            }
            SelItem::Joined(_) => return None,
            it => items.push(it),
        }
    }
    Some(Select { items, ..sub.clone() })
}

/// The column of a scalar subquery's one item, worked out without running
/// it (a value of the outer query it names is of no known type: as any
/// other computed one). None: a UNION, a star, or tables not found.
fn sub_column(sub: &Select, cat: &Catalog, s: &Session, ctx: &Ctx, outer: &Sources) -> Option<Column> {
    let [SelItem::Expr(item, _)] = sub.items.as_slice() else { return None };
    if !sub.union.is_empty() {
        return None;
    }
    if sub.table.is_some() {
        return Some(Column { kind: Some(lateral::json_kind(sub)?), ..Column::computed(String::new()) });
    }
    let held = held_tables(sub, cat, s, ctx, outer)?;
    let (cat, sub) = held.as_ref().map_or((cat, sub), |h| (&h.0, &h.1));
    let sources = match &sub.from {
        Some(f) => resolve_sources(f, &sub.joins, cat, s).ok()?,
        None => Sources { list: Vec::new(), found: Vec::new().into(), calm: false.into() },
    };
    let item = with_session(item, s);
    Some(match &item {
        Expr::Col(q, n) if !n.starts_with('@') => {
            let (si, ci) = locate(&sources, q.as_deref(), n)?;
            let c = &sources[si].def.columns[ci];
            Column { kind: Some(c.kind.clone()), ..Column::computed(String::new()) }
        }
        Expr::Subquery(inner) => sub_column(inner, cat, s, ctx, outer)?,
        // (An aggregate of the outer query: of its columns.)
        Expr::Func(f, a) if f == OUTER_AGG && a.len() == 1 => computed_column(&a[0], outer, ctx, String::new()),
        _ => computed_column(&item, &sources, ctx, String::new()),
    })
}

/// Can a computed value be NULL, as MySQL tells (NOT_NULL_FLAG)? Literals,
/// arithmetic of values that cannot, COUNT, NOW() and the like cannot; a
/// division can (by zero), and so can any function not known here.
pub(crate) fn maybe_null(e: &Expr, sources: &Sources) -> bool {
    let e = about::column(e);
    let on = |x: &Expr| maybe_null(x, sources);
    match e {
        Expr::Lit(Lit::Null) => true,
        Expr::Lit(_) => false,
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).is_none_or(|(s, c)| sources[s].def.columns[c].nullable || sources[s].outer),
        Expr::Unary("-" | "~", a) => on(a),
        Expr::Binary(o, a, b) => match o.as_str() {
            "<=>" => false,
            "+" | "-" | "*" | "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" | "and" | "or" | "xor" | "&" | "|" | "^" | "<<" | ">>" => on(a) || on(b),
            _ => true,
        },
        Expr::Cast { e: x, ty } => !matches!(crate::eval::cast_kind(ty), Some(Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. })) || on(x),
        Expr::Case { arms, otherwise, .. } => otherwise.as_deref().is_none_or(on) || arms.iter().any(|(_, v)| on(v)),
        Expr::Keyword(..) => false,
        Expr::Func(n, a) => match n.as_str() {
            n if n == window::OVER => !matches!(a.first(), Some(Expr::Func(f, _)) if matches!(f.as_str(), "count" | "row_number" | "rank" | "dense_rank" | "ntile" | "percent_rank" | "cume_dist")),
            "count" => false,
            "now" | "current_timestamp" | "localtime" | "localtimestamp" | "sysdate" | "utc_timestamp" | "curdate" | "current_date" | "utc_date" | "curtime" | "current_time" | "utc_time" | "pi" | "rand" | "uuid" | "version" | "connection_id" | "user" | "current_user" | "session_user" | "system_user" => false,
            "abs" | "sign" | "floor" | "ceil" | "ceiling" | "round" | "truncate" | "greatest" | "least" => a.iter().any(on),
            "if" => a.iter().skip(1).any(on),
            "ifnull" => a.get(1).is_none_or(on),
            "coalesce" => a.iter().all(on),
            _ => true,
        },
        _ => true,
    }
}

/// MySQL's flags of a result's column (the column definition of both
/// protocols, P250), as MySQL 8.0 sends them: of a table's column (also
/// through an alias, a view or a derived table) its keys (PRI_KEY,
/// UNIQUE_KEY for a key of it alone, MULTIPLE_KEY for the first of another,
/// PART_KEY for all of a key), AUTO_INCREMENT, NO_DEFAULT_VALUE, TIMESTAMP
/// and ON_UPDATE_NOW, and its type's (BLOB, BINARY, ENUM, SET, UNSIGNED,
/// ZEROFILL of YEAR); of a computed one its type's only (BINARY for numbers,
/// dates and bytes). NOT_NULL as the result has it (the columns of a LEFT
/// JOIN's other side can be NULL). Never NUM_FLAG: MySQL does not send it.
pub fn fields_flags(columns: &[Column], cat: &Catalog) -> Vec<u16> {
    // (The next one is mostly of the same table, and its next column.)
    let mut before: Option<(&Column, Option<&TableDef>, usize)> = None;
    columns
        .iter()
        .map(|c| {
            let (def, guess) = match before {
                Some((b, def, i)) if b.org_table == c.org_table && b.db == c.db => (def, i + 1),
                _ => ((!c.org_table.is_empty()).then(|| cat.get(&format!("{}.{}", c.db, c.org_table))).flatten().map(|t| &**t), 0),
            };
            let at = def.filter(|_| !c.org_name.is_empty()).and_then(|t| match t.columns.get(guess) {
                Some(d) if d.name == c.org_name => Some((t, guess)).filter(|_| !hidden(&c.org_name)),
                _ => t.column(&c.org_name).map(|i| (t, i)),
            });
            before = Some((c, def, at.map_or(guess, |a| a.1)));
            field_flags(c, at)
        })
        .collect()
}

/// `at`: the table and the column there that it comes from.
fn field_flags(c: &Column, at: Option<(&TableDef, usize)>) -> u16 {
    use crate::ast::Default as D;
    const NOT_NULL: u16 = 1;
    const PRI_KEY: u16 = 2;
    const UNIQUE_KEY: u16 = 4;
    const MULTIPLE_KEY: u16 = 8;
    const BLOB: u16 = 16;
    const UNSIGNED: u16 = 32;
    const ZEROFILL: u16 = 64;
    const BINARY: u16 = 128;
    const ENUM: u16 = 256;
    const AUTO_INCREMENT: u16 = 512;
    const TIMESTAMP: u16 = 1024;
    const SET: u16 = 2048;
    const NO_DEFAULT: u16 = 4096;
    const ON_UPDATE_NOW: u16 = 8192;
    const PART_KEY: u16 = 16384;
    let mut f = if c.nullable { 0 } else { NOT_NULL };
    if c.db == DERIVED_DB {
        if let Some(held) = DERIVED_FLAGS.with(|d| d.borrow().get(&c.org_table).and_then(|v| v.iter().find(|(n, _)| n.eq_ignore_ascii_case(&c.org_name)).map(|(_, f)| *f))) {
            return held & !NOT_NULL | f;
        }
    }
    let Some((t, i)) = at else {
        // Computed.
        return f | match c.kind.as_ref() {
            Some(Kind::Text { .. }) => 0,
            None if c.whole.is_none() && c.sort != crate::commontype::Sort::Null => 0,
            _ => BINARY,
        };
    };
    let col = &t.columns[i];
    // These are the BLOB and TEXT families in value::type_name. Avoid
    // building a DDL definition (including collation or enum members).
    let blob = matches!(col.kind, Kind::Json | Kind::Text { members: None, max_chars: None, .. }
        | Kind::Bytes { max: None, .. } | Kind::Bytes { max: Some(256..), fixed: false });
    f |= match &col.kind {
        Kind::Int { unsigned: true, .. } | Kind::Dec { unsigned: true, .. } | Kind::Float { unsigned: true, .. } | Kind::Bit { .. } => UNSIGNED,
        Kind::Year => UNSIGNED | ZEROFILL,
        Kind::Bytes { .. } | Kind::Json | Kind::Date | Kind::Time { .. } | Kind::DateTime { .. } => BINARY,
        Kind::Text { members: Some(m), .. } => if m.set { SET } else { ENUM },
        Kind::Text { mode, .. } if mode.is_bin() => BINARY,
        _ => 0,
    };
    if blob {
        f |= BLOB;
    }
    if col.auto_increment {
        f |= AUTO_INCREMENT;
    }
    if col.stamp && (col.on_update_now || matches!(col.default, Some(D::Keyword(..)))) {
        f |= TIMESTAMP;
    }
    if col.on_update_now {
        f |= ON_UPDATE_NOW;
    }
    if !col.nullable && !col.auto_increment && col.generated.is_none() && matches!(col.default, None | Some(D::None)) {
        f |= NO_DEFAULT;
    }
    // Keys: the primary key (not nadb's own of a table without one), then
    // the others.
    let pk = (!t.hidden_key()).then_some(&t.pk);
    for (parts, primary, unique) in pk.into_iter().map(|p| (p, true, true)).chain(t.indexes.iter().map(|ix| (&ix.parts, false, ix.unique))) {
        let Some(at) = parts.iter().position(|p| p.col == i) else { continue };
        f |= PART_KEY;
        if primary {
            f |= PRI_KEY;
        } else if at == 0 {
            f |= if unique && parts.len() == 1 { UNIQUE_KEY } else { MULTIPLE_KEY };
        }
    }
    if crate::describe::stand_in(t).is_some_and(|ix| ix.parts.iter().any(|p| p.col == i)) {
        f |= PRI_KEY;
    }
    f
}

/// A statement's SELECT under sql_select_limit: its own LIMIT decides over
/// it. (Not for INSERT ... SELECT, nor for what is in brackets.)
pub fn select_limited(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    match s.select_limit {
        // (Of a UNION the whole.)
        Some(l) if !sel.union.is_empty() => select(sel, cat, rd, ctx, s).map(|mut r| {
            r.rows.truncate(l as usize);
            r
        }),
        Some(_) if sel.limit.is_none() => select(&Select { limit: s.select_limit, ..sel.clone() }, cat, rd, ctx, s),
        _ => select(sel, cat, rd, ctx, s),
    }
}

/// What its columns are called, without looking at a table. None: that
/// depends on one (`*`).
pub fn titles(sel: &Select) -> Option<Vec<String>> {
    sel.items.iter().map(|i| matches!(i, SelItem::Expr(..)).then(|| crate::views::title(i))).collect()
}

/// The columns of a statement's answer, as the tables are now: a run that
/// finds no row, waits for nothing and changes nothing. `cat` has the
/// connection's temporary tables. Rights and policies are not looked at.
pub fn shape(st: &Stmt, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    ctx.more.shape = true;
    match st {
        // (Without a table its one row says of what kind a computed value is.)
        Stmt::Select(sel) if sel.from.is_some() && sel.union.is_empty() && sel.limit != Some(0) => select(&Select { limit: Some(0), ..sel.clone() }, cat, &Nothing, ctx, s),
        Stmt::Select(sel) => select(sel, cat, &Nothing, ctx, s),
        Stmt::Show(sh) => show_with_context(sh, cat, &Nothing, s, ctx),
        _ => Err("it answers no rows".into()),
    }
}

struct Nothing;
impl Reader for Nothing {
    fn get(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        Vec::new()
    }
}

pub fn select(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    select_to(sel, cat, rd, ctx, s, None)
}

fn select_to(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, sink: Option<&mut dyn stream::Sink>) -> Result<ResultSet, String> {
    ctx.more.session(s);
    let _digits = crate::rare::Digits::of(s);
    // A statement's WITH results live while its outermost SELECT runs.
    let _scope = CteScope::enter();
    let top = CTES.with(|c| c.borrow().0 == 1);
    if top {
        DERIVED_FLAGS.with(|d| d.borrow_mut().clear());
    }
    let mut r = policy::enter(cat, rd, s, |cat, rd| crate::zone::read(cat, rd, ctx, s, |rd, ctx| {
        if !sel.calc {
            return select_here(sel, cat, rd, ctx, s, sink);
        }
        let mut r = select_here(&Select { calc: false, limit: None, offset: 0, ..sel.clone() }, cat, rd, ctx, s, None)?;
        r.found = Some(r.rows.len() as u64);
        r.rows.drain(..r.rows.len().min(sel.offset as usize));
        r.rows.truncate(sel.limit.map_or(usize::MAX, |l| l as usize));
        Ok(r)
    }))?;
    // (A UNION's columns are NOT NULL or nothing, as MySQL's.)
    r.flags = if sel.union.is_empty() { fields_flags(&r.columns, cat) } else { r.columns.iter().map(|c| u16::from(!c.nullable)).collect() };
    // A window function's query goes through MySQL's temporary table: a
    // table's column keeps NOT_NULL and NO_DEFAULT_VALUE, anything else
    // read from a row NOT_NULL; a constant keeps its own.
    let over = |e: &Expr| {
        let mut found = false;
        walk(e, &mut |x| found |= matches!(x, Expr::Func(f, _) if f == window::OVER));
        found
    };
    if sel.union.is_empty() && sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if over(e))) {
        let items: Vec<Option<&Expr>> = if sel.items.iter().all(|i| matches!(i, SelItem::Expr(..))) { sel.items.iter().map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None }).collect() } else { vec![None; r.columns.len()] };
        for ((f, c), e) in r.flags.iter_mut().zip(&r.columns).zip(items) {
            let constant = e.is_some_and(|e| {
                let mut row = false;
                walk(e, &mut |x| row |= matches!(x, Expr::Col(_, n) if !n.starts_with('@')) || matches!(x, Expr::Func(g, _) if g == window::OVER));
                !row
            });
            if !constant {
                // (Keys, AUTO_INCREMENT and the TIMESTAMP flags are gone;
                // a computed one keeps NOT_NULL and UNSIGNED.)
                *f &= if c.org_name.is_empty() { 1 } else { !(2 | 4 | 8 | 512 | 1024 | 8192 | 16384) };
                if c.org_name.is_empty() && (c.whole == Some(true) || matches!(c.kind, Some(Kind::Int { unsigned: true, .. }))) {
                    *f |= 32;
                }
            }
        }
    }
    if top {
        DERIVED_FLAGS.with(|d| d.borrow_mut().clear());
    }
    Ok(r)
}

fn select_here(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, sink: Option<&mut dyn stream::Sink>) -> Result<ResultSet, String> {
    if let Some(t) = &sel.table {
        return lateral::alone(sel, t, cat, rd, ctx, s);
    }
    let runner = subquery_runner(cat, rd, s);
    let called;
    let sel = match crate::functions::select(sel, cat, s)? {
        Some(q) => {
            called = q;
            &called
        }
        None => sel,
    };
    let marked;
    let sel = if uses_subquery(sel) {
        marked = mark_select(sel, cat, s);
        &marked
    } else {
        sel
    };
    let expanded;
    let sel = if crate::views::named(sel, cat, s) {
        ctx.more.through_views(s);
        let e = crate::views::expand(sel, cat, s)?;
        expanded = crate::functions::select(&e, cat, s)?.unwrap_or(e);
        &expanded
    } else {
        sel
    };
    let _block = explain::enter(sel);
    crate::eval::with_subqueries(&runner, || {
        if let Some(r) = count_whole_table(sel, cat, rd, s) {
            return r;
        }
        if !sel.union.is_empty() {
            return select_union(sel, cat, rd, ctx, s);
        }
        if !has_derived(sel) {
            let Some(sink) = sink else { return select_top_to(sel, cat, rd, ctx, s, None) };
            let Some(r) = plain::ready(sel, cat, rd, ctx, s) else { return select_top_to(sel, cat, rd, ctx, s, Some(sink)) };
            if crate::template::checking() {
                return plain::compared(r, || select_top_to(sel, cat, rd, ctx, s, Some(sink)));
            }
            return stream::walk(sink, sel, cat, rd, ctx, &r.sources, r.cols, &r.exprs, &r.filter, r.ordered);
        }
        let (sel, ov) = derive(sel, cat, rd, ctx, s)?;
        select_top(&sel, &ov.cat, &ov, ctx, s)
    })
}

// ---------- COUNT(*) of a whole table ----------

/// `SELECT COUNT(*) FROM t` (no WHERE, JOIN, GROUP BY, DISTINCT): counted
/// by walking the narrowest index's keys, not by reading rows (5x faster on
/// a 2.5 M row table: 0.8 s against 4.2 s).
fn count_whole_table(sel: &Select, cat: &Catalog, rd: &dyn Reader, s: &Session) -> Option<Result<ResultSet, String>> {
    let f = sel.from.as_ref()?;
    // (SKIP LOCKED counts the rows no one holds.)
    if sel.lock.is_some_and(|l| l.skip) {
        return None;
    }
    if f.sub.is_some() || !sel.joins.is_empty() || sel.filter.is_some() || !sel.group_by.is_empty() || sel.having.is_some() || sel.distinct || !sel.union.is_empty() {
        return None;
    }
    if crate::infoschema::is_info_schema(f.db.as_deref().unwrap_or(&s.database)) {
        return None;
    }
    let [SelItem::Expr(e @ Expr::Func(name, args), alias)] = &sel.items[..] else { return None };
    let counts_rows = name.eq_ignore_ascii_case("COUNT") && matches!(&args[..], [Expr::Star] | [Expr::Lit(Lit::Num(_))]);
    if !counts_rows {
        return None;
    }
    let src = match sources_of(sel, cat, s) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let mut col = Column::computed(expr_text(e));
    (col.nullable, col.whole) = (false, Some(false));
    if let Some(a) = alias {
        col.name = a.clone();
    }
    let rows = if sel.offset > 0 || sel.limit == Some(0) {
        Vec::new()
    } else {
        let (from, end) = count_range(&src[0].def, |i| src[0].hints[0].allows(i), src[0].hints[0].force);
        explain::counts(&src, &from);
        vec![vec![Value::Int(rd.count(&from, &end) as i64)]]
    };
    Some(Ok(ResultSet { columns: vec![col], rows, charge: None, found: None, flags: Vec::new() }))
}

// ---------- UNION ----------

/// Members run one after another; their rows follow each other. A DISTINCT
/// member removes duplicates from everything up to it (as MySQL). Names
/// come from the first member; a column whose type differs between members
/// is typed by its values.
fn select_union(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    let mut head = sel.clone();
    let members = std::mem::take(&mut head.union);
    let saved = ctx.modes.clone();
    let mut of: Vec<u32> = explain::member(&[]).into_iter().collect();
    let first = select(&head, cat, rd, ctx, s);
    ctx.modes = saved.clone();
    let first = first?;
    let n = first.columns.len();
    let mut met: Vec<Option<Met>> = first.columns.iter().enumerate().map(|(i, c)| met_by(c, &head, i, n)).collect();
    let mut columns = first.columns;
    let mut rows = first.rows;
    let charge = Arc::new(Charge::default());
    charge.add(rows.iter().map(|r| row_bytes(r)).sum())?;
    drop(first.charge);
    // Rows up to here are told apart: once every member's types are known, as
    // `1` and '1' are one row where a later member makes the column text.
    let mut distinct = 0;
    let mut distinct_members = false;
    // (Its values tell where nothing else does; a date's are texts too.)
    let text = |c: &Column, i: usize, rows: &[Vec<Value>]| {
        text_mode(c).is_some() || c.sort == Sort::Text || c.kind.is_none() && rows.iter().any(|r| matches!(r[i], Value::Text(_)))
    };
    let mut texts: Vec<bool> = columns.iter().enumerate().map(|(i, c)| text(c, i, &rows)).collect();
    // (None: only its values tell; a NULL is left out.)
    let known_kind = |c: &Column| (c.sort != Sort::Null).then(|| c.kind.clone().or(c.whole.map(|unsigned| Kind::Int { bits: 64, unsigned })));
    let mut known: Vec<Vec<Option<Kind>>> = columns.iter().map(|c| known_kind(c).into_iter().collect()).collect();
    // The types a column has in its members.
    let mut kinds: Vec<Vec<Option<Kind>>> = columns.iter().map(|c| vec![c.kind.clone()]).collect();
    for (op, m) in members {
        let all = op.all;
        of.extend(explain::member(&of));
        let r = select(&m, cat, rd, ctx, s);
        ctx.modes = saved.clone();
        let r = r?;
        if r.columns.len() != n {
            return Err("The used SELECT statements have a different number of columns".into());
        }
        for (i, (c, o)) in columns.iter_mut().zip(&r.columns).enumerate() {
            texts[i] |= text(o, i, &r.rows);
            met[i] = meet_in_union(met[i], met_by(o, &m, i, n))?;
            if o.sort == Sort::Null || c.sort == Sort::Null {
                // NULL is of the other's type.
                if c.sort == Sort::Null {
                    (c.kind, c.whole, c.mode, c.sort) = (o.kind.clone(), o.whole, o.mode, o.sort);
                }
                known[i].extend(known_kind(o));
                c.nullable |= o.nullable;
                continue;
            }
            known[i].extend(known_kind(o));
            if !kinds[i].contains(&o.kind) {
                kinds[i].push(o.kind.clone());
            }
            c.mode = met[i].map(|m| m.mode).or(text_mode(c)).or(text_mode(o));
            if c.kind != o.kind {
                // (A computed integer has no kind.)
                let int = |rows: &[Vec<Value>]| rows.iter().any(|r| !r[i].is_null()).then(|| rows.iter().all(|r| matches!(r[i], Value::Int(_) | Value::Null))).unwrap_or(false).then_some(Kind::Int { bits: 64, unsigned: false });
                c.kind = with_signs(&c.kind.take().or_else(|| int(&rows)), &o.kind.clone().or_else(|| int(&r.rows)));
            }
            c.whole = c.whole.zip(o.whole).map(|(a, b)| a && b);
            c.nullable |= o.nullable;
        }
        if op.kind != SetKind::Union {
            // EXCEPT / INTERSECT: what came before (its DISTINCT UNIONs
            // applied first), set against this member, row by row under the
            // columns' collations. ALL counts each row's copies; DISTINCT
            // (the default) leaves one of each.
            let modes: Vec<_> = columns.iter().map(text_mode).collect();
            // A column that is text in a member compares as text: 1 and
            // '1' are one row (review of 668479a: 1 EXCEPT '1' kept 1).
            let text_at: Vec<bool> = (0..n).map(|i| texts[i] || rows.iter().chain(&r.rows).any(|row| matches!(row[i], Value::Text(_)))).collect();
            let key = |row: &Vec<Value>| {
                if text_at.iter().any(|t| *t) && row.iter().enumerate().any(|(i, v)| text_at[i] && matches!(v, Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_))) {
                    let mut row = row.clone();
                    row.iter_mut().zip(&text_at).filter(|(_, t)| **t).for_each(|(v, _)| as_text(v));
                    distinct_key_in(&row, &modes)
                } else {
                    distinct_key_in(row, &modes)
                }
            };
            if distinct > 0 {
                let mut seen = std::collections::HashSet::new();
                let mut at = 0;
                rows.retain(|r| {
                    at += 1;
                    at > distinct || seen.insert(key(r))
                });
                distinct = 0;
            }
            let mut have: HashMap<_, usize> = HashMap::new();
            for row in &r.rows {
                *have.entry(key(row)).or_default() += 1;
            }
            let except = op.kind == SetKind::Except;
            // INTERSECT keeps this member's row where the value it gives is
            // text (1 INTERSECT '1' is '1').
            let theirs: HashMap<String, Vec<Value>> = if except { HashMap::new() } else { r.rows.iter().map(|row| (key(row), row.clone())).collect() };
            rows.retain(|row| match have.get_mut(&key(row)) {
                Some(n) if all && *n > 0 => {
                    *n -= 1;
                    !except
                }
                Some(_) if all => except,
                Some(_) => !except,
                None => except,
            });
            if !all {
                let mut seen = std::collections::HashSet::new();
                rows.retain(|r| seen.insert(key(r)));
            }
            if !except {
                for row in rows.iter_mut() {
                    if let Some(t) = theirs.get(&key(row)) {
                        for (i, v) in row.iter_mut().enumerate() {
                            if matches!(t[i], Value::Text(_)) && !matches!(v, Value::Text(_)) {
                                *v = t[i].clone();
                            }
                        }
                    }
                }
            }
            continue;
        }
        charge.add(r.rows.iter().map(|r| row_bytes(r)).sum())?;
        rows.extend(r.rows);
        if !all {
            distinct = rows.len();
            distinct_members = true;
        }
    }
    explain::united(of, distinct_members);
    for (i, c) in columns.iter_mut().enumerate() {
        let types: Option<Vec<Kind>> = known[i].iter().cloned().collect();
        // A date next to a number: a text.
        let date = |k: &Kind| matches!(k, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. });
        let number = |k: &Kind| matches!(k, Kind::Int { .. } | Kind::Year | Kind::Dec { .. } | Kind::Float { .. });
        // A mixed temporal expression may be marked as text. Align
        // each value before eliminating duplicates, including a TIME
        // that has to be put on today's date.
        if let Some(t) = types.as_ref().filter(|t| t.iter().all(date) && t.iter().any(|k| matches!(k, Kind::DateTime { .. }))) {
            let fsp = t.iter().filter_map(|k| match k { Kind::Time { fsp } | Kind::DateTime { fsp } => Some(*fsp), _ => None }).max().unwrap_or(0);
            let k = Kind::DateTime { fsp };
            for r in &mut rows {
                if matches!(&r[i], Value::Text(v) if v.as_bytes().get(4) != Some(&b'-')) {
                    r[i] = crate::dates::func(crate::dates::TIME_TODAY, &r[i..=i], &ctx.now, &ctx.more.rare).expect("time today")?;
                }
                as_united(&mut r[i], &k);
            }
            c.kind = Some(k);
            continue;
        }
        if types.as_ref().is_some_and(|t| t.iter().any(date) && t.iter().any(number)) {
            texts[i] = true;
        }
        // A number column next to a text one is text, also where only
        // numbers are left (review of cfa5e0f: 1.50 EXCEPT '1.5' was a
        // DECIMAL 1.50, MySQL's is the text '1.50').
        if texts[i] && !matches!(c.kind, Some(Kind::Text { .. } | Kind::Bytes { .. })) {
            c.kind = None;
        }
        c.sort = if texts[i] { Sort::Text } else { c.sort };
        if let Some(k) = types.filter(|_| !texts[i]).and_then(|t| unite(&t)) {
            rows.iter_mut().for_each(|r| as_united(&mut r[i], &k));
            c.kind = Some(k);
            continue;
        }
        // Numbers of several types: all as a float if there is one, else as
        // decimals of the most digits (1 and 1.50: 1.00 and 1.50).
        let number = |k: &Option<Kind>| matches!(k, None | Some(Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year));
        if !texts[i] && (c.kind.is_none() || kinds[i].len() > 1) && kinds[i].iter().all(number) && !rows.iter().any(|r| matches!(r[i], Value::Text(_) | Value::Bytes(_) | Value::Json(_))) {
            let float = kinds[i].iter().any(|k| matches!(k, Some(Kind::Float { .. }))) || rows.iter().any(|r| matches!(r[i], Value::Float(_)));
            let declared = kinds[i].iter().filter_map(|k| if let Some(Kind::Dec { scale, .. }) = k { Some(*scale) } else { None });
            let scale = declared.chain(rows.iter().filter(|r| matches!(r[i], Value::Dec(..) | Value::Big(_))).map(|r| places_of(&r[i]))).max();
            if float {
                c.kind = Some(Kind::Float { single: false, unsigned: false });
                rows.iter_mut().filter(|r| !r[i].is_null()).for_each(|r| r[i] = r[i].as_f64().map_or(Value::Null, Value::Float));
            } else if let Some(scale) = scale {
                let k = Kind::Dec { precision: 65, scale, unsigned: false };
                rows.iter_mut().for_each(|r| fit_scale(&mut r[i], &k, &Expr::Star));
                c.kind = Some(k);
            }
        } else if let Some(k @ Kind::Dec { scale: 0, .. }) = &c.kind {
            rows.iter_mut().for_each(|r| fit_scale(&mut r[i], k, &Expr::Star));
        }
        // All members of a binary string union use the same bytes for
        // duplicate removal, including numeric and JSON members.
        if texts[i] && kinds[i].iter().any(|k| matches!(k, Some(k) if !matches!(k, Kind::Text { members: None, .. } | Kind::Bytes { .. }))) && rows.iter().any(|row| matches!(row[i], Value::Bytes(_))) {
            for row in &mut rows {
                if !matches!(row[i], Value::Null | Value::Bytes(_)) {
                    if let Some(t) = row[i].to_text() { row[i] = Value::Bytes(t.into_bytes()); }
                }
            }
        }
        if texts[i] {
            c.whole = None;
        }
        // (A number next to a text is one.)
        if c.kind.is_none() && (texts[i] || rows.iter().any(|r| matches!(r[i], Value::Text(_)))) {
            rows.iter_mut().for_each(|r| as_text(&mut r[i]));
        }
    }
    if distinct > 0 {
        let mut seen = std::collections::HashSet::new();
        let modes: Vec<_> = columns.iter().map(text_mode).collect();
        let mut at = 0;
        rows.retain(|r| {
            at += 1;
            at > distinct || seen.insert(distinct_key_in(r, &modes))
        });
    }
    Ok(ResultSet { columns, rows, charge: Some(charge), found: None, flags: Vec::new() })
}

/// The collation of a UNION's column, of texts of columns; none of
/// constants, which take what the others have.
#[derive(Clone, Copy)]
struct Met {
    cs: Charset,
    mode: TextMode,
    /// By COLLATE.
    named: bool,
}

fn met_by(c: &Column, sel: &Select, i: usize, n: usize) -> Option<Met> {
    let cs = if let Some(Kind::Text { cs, .. }) = c.kind { cs } else { Charset::Full };
    // (With `*` among them, which is which is not looked at.)
    let named = sel.items.len() == n && matches!(&sel.items[i], SelItem::Expr(Expr::Func(f, _), _) if f == "collate");
    text_mode(c).map(|mode| Met { cs, mode, named })
}

fn meet_in_union(a: Option<Met>, b: Option<Met>) -> Result<Option<Met>, String> {
    let (Some(x), Some(y)) = (a, b) else { return Ok(a.or(b)) };
    let width = |c: Charset| match c {
        Charset::Ascii => 0,
        Charset::Latin1 => 1,
        Charset::Mb3 | Charset::Ucs2 => 2,
        _ => 3,
    };
    Ok(Some(match (x.mode, y.mode) {
        (p, q) if p == q && x.named == y.named => if width(y.cs) > width(x.cs) { y } else { x },
        _ if x.named != y.named => if x.named { x } else { y },
        _ if !x.named && width(x.cs) != width(y.cs) => if width(x.cs) > width(y.cs) { x } else { y },
        (p, q) if !x.named && p.is_bin() != q.is_bin() => if p.is_bin() { x } else { y },
        _ => return Err("Illegal mix of collations for operation 'UNION'".into()),
    }))
}

fn text_mode(c: &Column) -> Option<TextMode> {
    match &c.kind {
        Some(Kind::Text { mode, .. }) => Some(*mode),
        _ => c.mode,
    }
}

/// BIGINT UNSIGNED next to a signed integer: a decimal holds both.
fn with_signs(a: &Option<Kind>, b: &Option<Kind>) -> Option<Kind> {
    let big = |k: &Option<Kind>| matches!(k, Some(Kind::Int { bits: 64, unsigned: true }));
    let signed = |k: &Option<Kind>| matches!(k, Some(Kind::Int { unsigned: false, .. }));
    (big(a) && signed(b) || signed(a) && big(b)).then_some(Kind::Dec { precision: 20, scale: 0, unsigned: false })
}

// ---------- derived tables ----------

/// Ids of materialized derived tables (below information_schema's).
const DERIVED_BASE: u32 = 0xFFE0_0000;
const DERIVED_END: u32 = 0xFFF0_0000;
static DERIVED_NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The database name derived tables are put under (cannot be typed).
pub(crate) const DERIVED_DB: &str = "\u{0}derived";

fn has_derived(sel: &Select) -> bool {
    sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).any(|t| t.sub.is_some())
}

/// The rows of a statement's derived tables, held in memory for it (as
/// information_schema is): a reader over `base` that also answers them.
struct Derived<'a> {
    cat: Catalog,
    rows: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    base: &'a dyn Reader,
    /// The results' bytes stay charged to the node's pool while held.
    _charges: Vec<Arc<Charge>>,
    /// Its rows get a number each: something LATERAL may ask for it.
    numbered: bool,
    /// The tables held here.
    ids: Vec<u32>,
    /// What `lateral::VALUE` looks up for them, let go with them.
    values: Vec<(crate::funcs::Extra, u64)>,
}

impl Drop for Derived<'_> {
    fn drop(&mut self) {
        self.values.iter().for_each(|(at, id)| at.drop_values(*id));
    }
}

/// The columns that `Derived::mark_explicit` named. (Of a held table: another
/// one's comment is its user's.)
fn explicit(d: &TableDef) -> Option<&str> {
    d.comment.as_deref()?.strip_prefix(crate::eval::EXPLICIT_COLUMNS).filter(|_| d.name.strip_prefix(DERIVED_DB).is_some_and(|n| n.starts_with('.')))
}

impl Derived<'_> {
    /// Hold a result as the table `name`.
    fn hold<R: std::borrow::Borrow<Vec<Value>>>(&mut self, name: &str, columns: Vec<ColDef>, rows: impl Iterator<Item = R>) {
        let id = DERIVED_BASE + DERIVED_NEXT.fetch_add(1, Ordering::Relaxed) % (DERIVED_END - DERIVED_BASE);
        let name = format!("{}.{}", DERIVED_DB, name);
        let mut columns = columns;
        if self.numbered {
            columns.push(ColDef { stamp: false, shown: crate::recast::Shown::default(), name: crate::catalog::NUMBER.into(), kind: Kind::Int { bits: 64, unsigned: false }, nullable: false, default: None, generated: None, on_update_now: false, auto_increment: false });
        }
        let def = TableDef { id, name: name.clone(), columns, pk: Vec::new(), indexes: Vec::new(), foreign_keys: Vec::new(), checks: Vec::new(), comment: None, auto_increment_start: None, temporary: false, trusted: false, numbered: false };
        for (ri, r) in rows.enumerate() {
            let mut r = std::borrow::Cow::Borrowed(r.borrow());
            if self.numbered {
                r.to_mut().push(Value::Int(ri as i64));
            }
            for (c, col) in def.columns.iter().enumerate() {
                if matches!(col.kind, Kind::Text { .. }) && !matches!(r[c], Value::Text(_) | Value::Null) {
                    as_text(&mut r.to_mut()[c]);
                }
            }
            let mut k = prefix(id, 0);
            k.extend_from_slice(&(ri as u64).to_be_bytes());
            self.rows.insert(k, row_encode(&r));
        }
        self.ids.push(id);
        Arc::make_mut(&mut self.cat.tables).insert(name, Arc::new(def));
    }

    /// Is a key of a table held here? (Else of one that a query around this
    /// one holds: a recursive WITH's own, beside a derived table.)
    fn holds(&self, k: &[u8]) -> bool {
        derived_key(k) && self.ids.iter().any(|id| k[..4] == id.to_be_bytes())
    }
}

impl Derived<'_> {
    /// The held table's columns whose collation the query gives explicitly
    /// (`x COLLATE c` as the item), as MySQL's derived columns keep it
    /// (P192: b.v = x.v with x.v 'a' COLLATE utf8mb4_general_ci compared
    /// under b.v's _bin).
    fn mark_explicit(&mut self, name: &str, sub: &Select, names: &[String]) {
        let explicit: Vec<&str> = sub.items.iter().zip(names).filter(|(i, _)| matches!(i, SelItem::Expr(Expr::Func(f, _), _) if f == "collate")).map(|(_, n)| n.as_str()).collect();
        if explicit.is_empty() {
            return;
        }
        let key = format!("{}.{}", DERIVED_DB, name);
        if let Some(d) = Arc::make_mut(&mut self.cat.tables).get_mut(&key) {
            Arc::make_mut(d).comment = Some(format!("{}{}", crate::eval::EXPLICIT_COLUMNS, explicit.join(",")));
        }
    }
}

fn derived_key(k: &[u8]) -> bool {
    k.len() >= 4 && (DERIVED_BASE..DERIVED_END).contains(&u32::from_be_bytes([k[0], k[1], k[2], k[3]]))
}

impl Reader for Derived<'_> {
    fn index_only(&self, table: u32) -> bool {
        !derived_key(&table.to_be_bytes()) && self.base.index_only(table)
    }
    fn recorded(&self) -> bool {
        self.base.recorded()
    }
    fn refused(&self, k: &[u8]) {
        self.base.refused(k)
    }
    fn takes(&self) -> bool {
        self.base.takes()
    }

    fn narrow<'b>(&'b self, table: u32, need: &[bool]) -> Option<Box<dyn Reader + 'b>> {
        if derived_key(&table.to_be_bytes()) { None } else { self.base.narrow(table, need) }
    }
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        if self.holds(k) {
            self.rows.get(k).cloned()
        } else {
            self.base.get(k)
        }
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.holds(s) {
            self.rows.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        } else {
            self.base.scan(s, e, limit)
        }
    }
    fn scan_page(&self, s: &[u8], e: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        if self.holds(s) {
            let page = if back { self.scan_rev(s, e, limit) } else { self.scan(s, e, limit) };
            let more = page.len() == limit;
            (page, more)
        } else {
            self.base.scan_page(s, e, limit, back)
        }
    }
    fn scan_rev(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.holds(s) {
            self.rows.range(s.to_vec()..e.to_vec()).rev().take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        } else {
            self.base.scan_rev(s, e, limit)
        }
    }
    fn visit(&self, s: &[u8], e: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if self.holds(s) {
            let _ = self.rows.range(s.to_vec()..e.to_vec()).all(|(k, v)| f(k, v));
        } else {
            self.base.visit(s, e, f)
        }
    }
    fn parallel(&self, s: &[u8], e: &[u8], work: &crate::catalog::ParWork) -> bool {
        !derived_key(s) && self.base.parallel(s, e, work)
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        if keys.iter().any(|k| derived_key(k)) { None } else { self.base.get_sorted(keys) }
    }
    fn about(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        if derived_key(s) { None } else { self.base.about(s, e) }
    }
    fn tally(&self, s: &[u8], e: &[u8]) -> usize {
        if derived_key(s) { self.count(s, e) } else { self.base.tally(s, e) }
    }
    fn rough(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        if derived_key(s) { None } else { self.base.rough(s, e) }
    }
    fn inside(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        if derived_key(s) { None } else { self.base.inside(s, e) }
    }
    fn visit_where(&self, s: &[u8], e: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if self.holds(s) {
            self.visit(s, e, &mut |k, v| !keep(v) || f(k, v))
        } else {
            self.base.visit_where(s, e, keep, f)
        }
    }
}

/// A WITH query's result, for the statement's other places that name it.
type HeldCte = (Vec<ColDef>, Vec<Vec<Value>>, Option<Arc<Charge>>);

thread_local! {
    /// The flags (field_flags) of the columns of each derived table held,
    /// by its name: the outer query's columns read from it show them, as
    /// MySQL's. (A nested table of the same name is held first and
    /// replaced when the outer one is.)
    static DERIVED_FLAGS: std::cell::RefCell<HashMap<String, Vec<(String, u16)>>> = std::cell::RefCell::new(HashMap::new());
    static CTES: std::cell::RefCell<(usize, HashMap<u64, Rc<HeldCte>>)> = std::cell::RefCell::new((0, HashMap::new()));
}

/// While one is held, WITH results are kept; the outermost lets them go.
struct CteScope;

impl CteScope {
    fn enter() -> CteScope {
        CTES.with(|c| c.borrow_mut().0 += 1);
        CteScope
    }
}

impl Drop for CteScope {
    fn drop(&mut self) {
        CTES.with(|c| {
            let mut c = c.borrow_mut();
            c.0 -= 1;
            if c.0 == 0 {
                c.1.clear();
            }
        });
    }
}

/// Run each derived table of `sel` once and give back `sel` reading them
/// as tables, with the reader that holds their rows. A derived table sees
/// no columns of its neighbours, but with LATERAL (lateral.rs).
fn derive<'a>(sel: &Select, cat: &Catalog, rd: &'a dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Select, Derived<'a>), String> {
    let mut ov = Derived { cat: cat.clone(), rows: std::collections::BTreeMap::new(), base: rd, _charges: Vec::new(), numbered: sel.joins.iter().any(|j| j.table.lateral), ids: Vec::new(), values: Vec::new() };
    let mut out = sel.clone();
    for at in 0..out.from.iter().count() + out.joins.len() {
        let mut runs = None;
        if let Some(t) = at.checked_sub(1).map(|i| &out.joins[i].table).filter(|t| t.lateral) {
            if let Some(sub) = &t.sub {
                let told = |e| if sub.table.is_some() { lateral::argument(e, &out, at) } else { e };
                runs = lateral::run(&out, at, sub, &mut ov, ctx, s).map_err(told)?;
            }
        }
        let whole = (runs.is_none() && out.from.iter().chain(out.joins.iter().map(|j| &j.table)).nth(at).is_some_and(|t| t.sub.as_ref().is_some_and(|q| q.table.is_some()))).then(|| out.clone());
        let t = if at == 0 { out.from.as_mut().expect("counted") } else { &mut out.joins[at - 1].table };
        let Some(sub) = t.sub.take() else { continue };
        if let Some(held) = t.shared.and_then(|id| CTES.with(|c| c.borrow().1.get(&crate::parser::cte_id(id)).cloned())) {
            let block = explain::derived(t);
            t.cols = None;
            ov.hold(&t.name, held.0.clone(), held.1.iter());
            ov.mark_explicit(&t.name, &sub, &held.0.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
            explain::holds(&ov.cat, &t.name, block);
            t.db = Some(DERIVED_DB.to_string());
            continue;
        }
        let saved = ctx.modes.clone();
        let block = if sub.table.is_some() { None } else { explain::derived(t) };
        let names = t.cols.take();
        let (keys, on) = runs.as_mut().map(|r| ((std::mem::take(&mut r.keys), std::mem::take(&mut r.kinds)), r.on.clone())).unzip();
        let alone = t.shared.filter(|id| id & crate::parser::CTE_CLOSED != 0).map(Alone::new);
        let rs = match (runs, recursive_self(&sub)) {
            (Some(r), _) => Ok(r.rs),
            (_, Some(own)) => recursive(&sub, &own, names.as_deref(), cat, rd, ctx, s),
            _ => select(&sub, cat, rd, ctx, s),
        };
        ctx.modes = saved;
        drop(alone);
        let mut rs = rs.map_err(|e| whole.map_or(e.clone(), |w| lateral::argument(e, &w, at)))?;
        if ctx.more.shape {
            rs.rows.truncate(1);
        }
        if names.as_ref().is_some_and(|n| n.len() != rs.columns.len()) {
            return Err("In definition of view, derived table or common table expression, SELECT list and column names list have different column counts".into());
        }
        for (c, n) in rs.columns.iter_mut().zip(names.into_iter().flatten()) {
            c.name = n;
        }
        let mut seen: Vec<String> = Vec::new();
        for c in &rs.columns {
            let l = c.name.to_ascii_lowercase();
            if seen.contains(&l) {
                return Err(format!("Duplicate column name '{}'", c.name));
            }
            seen.push(l);
        }
        // MySQL merges a plain derived table (its columns keep the table's
        // flags); one it must work out first keeps only NOT_NULL and
        // NO_DEFAULT_VALUE (LIMIT, GROUP BY, DISTINCT, UNION).
        let worked = sub.limit.is_some() || !sub.group_by.is_empty() || sub.distinct || !sub.union.is_empty();
        let flags = rs.columns.iter().zip(rs.flags.iter().chain(std::iter::repeat(&0))).map(|(c, f)| (c.name.to_ascii_lowercase(), if worked { f & (1 | 4096) } else { *f })).collect();
        DERIVED_FLAGS.with(|d| d.borrow_mut().insert(t.name.clone(), flags));
        let mut columns = held_columns(&rs.columns, &rs.rows);
        if let Some(t) = &sub.table {
            columns.iter_mut().zip(t.defs()).for_each(|(c, d)| c.shown = d.shown.clone());
        }
        if let Some((keys, kinds)) = keys {
            for (i, kind) in kinds.into_iter().enumerate() {
                let kind = kind.unwrap_or_else(|| guess_kind(keys.iter().map(|k| &k[i]), Some(TextMode::Exact { pad: false })));
                columns.push(ColDef { stamp: false, shown: crate::recast::Shown::default(), name: lateral::key_name(i), kind, nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false });
            }
            rs.rows.iter_mut().zip(keys).for_each(|(r, k)| r.extend(k));
        }
        if let Some(id) = t.shared {
            // Named again later in the statement: kept (and charged) for it.
            if let Some(c) = &rs.charge {
                c.add(rs.rows.iter().map(|r| row_bytes(r)).sum())?;
            }
            CTES.with(|c| c.borrow_mut().1.insert(crate::parser::cte_id(id), Rc::new((columns.clone(), rs.rows.clone(), rs.charge.clone()))));
        }
        // (Each row is let go as it is held: never both in full.)
        ov._charges.extend(rs.charge);
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        ov.hold(&t.name, columns, rs.rows.into_iter());
        ov.mark_explicit(&t.name, &sub, &names);
        explain::holds(&ov.cat, &t.name, block);
        if sub.table.is_some() {
            explain::function(&ov.cat, &t.name);
        }
        t.db = Some(DERIVED_DB.to_string());
        if let (Some(on), Some(j)) = (on, at.checked_sub(1).map(|i| &mut out.joins[i])) {
            j.on = Some(match j.on.take() {
                Some(own) => Expr::Binary("and".into(), Box::new(on), Box::new(own)),
                None => on,
            });
        }
    }
    Ok((out, ov))
}

/// The columns of a held result: a computed one's type from its values.
fn held_columns(cols: &[Column], rows: &[Vec<Value>]) -> Vec<ColDef> {
    cols.iter()
        .enumerate()
        .map(|(ci, c)| ColDef {
            stamp: false,
            shown: crate::recast::Shown::default(),
            name: c.name.clone(),
            kind: match (c.kind.clone(), c.mode) {
                // A computed text's collation is its column's (REGEXP_REPLACE
                // of a _bin column stays _bin when held).
                (Some(Kind::Text { max_chars, max_bytes, members, cs, fixed, .. }), Some(m)) if c.table.is_empty() => Kind::Text { max_chars, max_bytes, mode: m, members, cs, fixed },
                (Some(k), _) => k,
                (None, _) => if rows.is_empty() { c.shown_kind() } else { guess_kind(rows.iter().map(|r| &r[ci]), c.mode) },
            },
            nullable: c.nullable,
            default: None,
            generated: None,
            on_update_now: false,
            auto_increment: false,
        })
        .collect()
}

/// The held name a recursive WITH query reads itself by, if it does.
fn recursive_self(sel: &Select) -> Option<String> {
    let own = |m: &Select| m.from.iter().chain(m.joins.iter().map(|j| &j.table)).find(|t| t.sub.is_none() && t.db.as_deref() == Some(DERIVED_DB) && t.name.starts_with(crate::parser::CTE_SELF)).map(|t| t.name.clone());
    std::iter::once(sel).chain(sel.union.iter().map(|(_, m)| m)).find_map(own)
}

/// The width MySQL gives a text made of constants, CASTs and the text
/// functions over them (CONCAT adds, REPEAT multiplies, LPAD is its length,
/// UPPER keeps its argument's); None when it is not known here (a column).
/// A recursive WITH query's columns are as wide as its first members.
fn text_width(e: &Expr) -> Option<usize> {
    let lit_n = |e: Option<&Expr>| match e {
        Some(Expr::Lit(Lit::Num(n))) => n.parse::<usize>().ok(),
        _ => None,
    };
    match e {
        Expr::Cast { ty, .. } => {
            let (h, a) = ty.split_once('(').unwrap_or((ty, ""));
            matches!(h.trim(), "char" | "nchar" | "varchar").then(|| a.trim_end_matches(')').trim().parse().ok()).flatten()
        }
        Expr::Lit(Lit::Str(t)) => Some(t.chars().count()),
        // (NULL adds no width: review of e97c4fb.)
        Expr::Lit(Lit::Null) => Some(0),
        Expr::Lit(Lit::Num(n)) => Some(n.chars().count()),
        Expr::Func(n, a) => match n.as_str() {
            "concat" => a.iter().map(text_width).sum(),
            "concat_ws" => {
                let sep = text_width(a.first()?)?;
                let rest: usize = a[1..].iter().map(text_width).sum::<Option<usize>>()?;
                Some(rest + sep * a.len().saturating_sub(2))
            }
            "repeat" => Some(text_width(a.first()?)? * lit_n(a.get(1))?),
            "lpad" | "rpad" => lit_n(a.get(1)),
            "left" | "right" => Some(text_width(a.first()?)?.min(lit_n(a.get(1))?)),
            "upper" | "lower" | "ucase" | "lcase" | "trim" | "ltrim" | "rtrim" | "reverse" | "substring" | "substr" | "mid" => text_width(a.first()?),
            "coalesce" | "ifnull" => a.iter().map(text_width).try_fold(0, |m, w| w.map(|w| m.max(w))),
            "if" => a.iter().skip(1).map(text_width).try_fold(0, |m, w| w.map(|w| m.max(w))),
            _ => None,
        },
        _ => None,
    }
}

/// WITH RECURSIVE: the members that do not read the query itself first
/// (they give the first rows), then the ones that do, run again on the
/// rows the last round gave until a round gives none.
fn recursive(sel: &Select, own: &str, names: Option<&[String]>, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    let shown = own.trim_start_matches(crate::parser::CTE_SELF).to_string();
    let reads = |m: &Select| recursive_self(&Select { union: Vec::new(), ..m.clone() }).is_some();
    let mut head = sel.clone();
    let members = std::mem::take(&mut head.union);
    if reads(&head) {
        return Err(format!("Recursive Common Table Expression '{}' should have one or more non-recursive query blocks followed by one or more recursive ones", shown));
    }
    let k = members.iter().position(|(_, m)| reads(m)).unwrap_or(members.len());
    if members[k..].iter().any(|(op, m)| op.kind != SetKind::Union || !reads(m)) {
        return Err(format!("Recursive Common Table Expression '{}' should have one or more non-recursive query blocks followed by one or more recursive ones", shown));
    }
    if sel.order_by.len() + sel.limit.iter().count() > 0 || members[k..].iter().any(|(_, m)| !m.order_by.is_empty() || m.limit.is_some() || m.group_by.len() + m.having.iter().count() > 0 || m.distinct) {
        return Err(format!("ORDER BY / LIMIT / GROUP BY / DISTINCT in the recursive part of '{}' is not supported yet", shown));
    }
    let distinct = members[k..].iter().any(|(op, _)| !op.all);
    head.union = members[..k].to_vec();
    let saved = ctx.modes.clone();
    let first = select(&head, cat, rd, ctx, s);
    ctx.modes = saved.clone();
    let mut first = first?;
    for (c, n) in first.columns.iter_mut().zip(names.into_iter().flatten()) {
        c.name = n.clone();
    }
    let n = first.columns.len();
    let defs = held_columns(&first.columns, &first.rows);
    // A text column's width, as MySQL takes it from the first member:
    // CAST(... AS CHAR(n)) is n, a string literal its length.
    let width_of = |m: &Select| -> Vec<Option<usize>> {
        if m.items.iter().any(|i| !matches!(i, SelItem::Expr(..))) || m.items.len() != n {
            return vec![None; n];
        }
        m.items.iter().map(|i| if let SelItem::Expr(e, _) = i { text_width(e) } else { None }).collect()
    };
    // The widest of the first members (review of 06912ca: 'a' UNION ALL
    // 'long' is 4 wide); one of unknown width leaves it unknown.
    let mut width: Vec<Option<usize>> = std::iter::once(&head).chain(head.union.iter().map(|(_, m)| m)).map(width_of).reduce(|a, b| a.into_iter().zip(b).map(|(x, y)| x.zip(y).map(|(x, y)| x.max(y))).collect()).unwrap_or_else(|| vec![None; n]);
    // (Numbers have a width among texts, not by themselves: SELECT 1 made a
    // text column, so 10 came before 2: P211.)
    let empty = first.rows.is_empty();
    for (i, w) in width.iter_mut().enumerate() {
        let number = |m: &Select| matches!(m.items.get(i), Some(SelItem::Expr(Expr::Lit(Lit::Num(_)), _)));
        if first.rows.iter().any(|r| !matches!(r[i], Value::Text(_) | Value::Null)) || empty && number(&head) && head.union.iter().all(|(_, m)| number(m)) {
            *w = None;
        }
    }
    // A text column of known width is a VARCHAR of it (P170: it was sent
    // as a BLOB); its rows are checked against it below.
    for (c, w) in first.columns.iter_mut().zip(width.iter_mut()) {
        if let (None, Some(n @ 1..)) = (&c.kind, *w) {
            c.kind = Some(Kind::Text { max_chars: Some(n as u32), max_bytes: None, mode: c.mode.unwrap_or(TextMode::default()), members: None, cs: crate::value::Charset::Full, fixed: false });
        }
    }
    let modes: Vec<_> = first.columns.iter().map(text_mode).collect();
    let charge = first.charge.take().unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut rows = std::mem::take(&mut first.rows);
    if distinct {
        rows.retain(|r| seen.insert(distinct_key_in(r, &modes)));
    }
    let mut last = 0;
    let mut round = 0;
    while last < rows.len() && !(ctx.more.shape && round > 0) {
        round += 1;
        if round > s.rare.depth.unwrap_or(1000) {
            return Err(format!("Recursive query aborted after {} iterations. Try increasing @@cte_max_recursion_depth to a larger value.", round));
        }
        let mut ov = Derived { cat: cat.clone(), rows: std::collections::BTreeMap::new(), base: rd, _charges: Vec::new(), numbered: members[k..].iter().any(|(_, m)| m.joins.iter().any(|j| j.table.lateral)), ids: Vec::new(), values: Vec::new() };
        ov.hold(own, defs.clone(), rows[last..].iter());
        last = rows.len();
        for (_, m) in &members[k..] {
            let r = select(m, &ov.cat, &ov, ctx, s);
            ctx.modes = saved.clone();
            let r = r?;
            if r.columns.len() != n {
                return Err("The used SELECT statements have a different number of columns".into());
            }
            // (MySQL names every row written into a WITH result row 1:
            // review of d21c65d, the second row of a round said row 2.)
            for mut row in r.rows {
                // Into the first members' column types, as MySQL (strict:
                // a CHAR(1) column refuses 'ab', 1406).
                // (A computed column too: 1 then n + 0.5 is 1, 2, 3, as MySQL.)
                for (((v, c), w), d) in row.iter_mut().zip(&first.columns).zip(&width).zip(&defs) {
                    if let (Some(w), Value::Text(t)) = (w, &*v) {
                        if t.chars().count() > *w {
                            return Err(format!("Data too long for column '{}' at row 1", c.name));
                        }
                    }
                    {
                        let k = &d.kind;
                        *v = std::mem::replace(v, Value::Null).coerce(k).map_err(|e| if e.contains("out of range") { format!("Out of range value for column '{}' at row 1", c.name) } else if e.contains("too long") { format!("Data too long for column '{}' at row 1", c.name) } else { format!("column {}: {}", c.name, e) })?;
                    }
                }
                if distinct && !seen.insert(distinct_key_in(&row, &modes)) {
                    continue;
                }
                charge.add(row_bytes(&row))?;
                rows.push(row);
            }
            if rows.len() > MAX_RESULT_ROWS {
                return Err(format!("the result has more than {} rows; add a LIMIT", MAX_RESULT_ROWS));
            }
        }
    }
    Ok(ResultSet { columns: first.columns, rows, charge: Some(charge), found: None, flags: Vec::new() })
}

/// A column type for a computed derived-table column, from its values.
fn guess_kind<'v>(vals: impl Iterator<Item = &'v Value>, mode: Option<TextMode>) -> Kind {
    let text = Kind::Text { max_chars: None, max_bytes: None, mode: mode.unwrap_or(TextMode::default()), members: None, cs: crate::value::Charset::Full, fixed: false };
    let mut vals = vals.into_iter().filter(|v| !v.is_null());
    let first = vals.next();
    // (Numbers and texts together are held as texts.)
    match first.filter(|f| !matches!(f, Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_)) || !vals.any(|v| matches!(v, Value::Text(_)))) {
        Some(Value::Int(_)) => Kind::Int { bits: 64, unsigned: false },
        Some(Value::UInt(_)) => Kind::Int { bits: 64, unsigned: true },
        Some(Value::Dec(_, sc)) => Kind::Dec { precision: 65, scale: *sc, unsigned: false },
        Some(Value::Big(n)) => Kind::Dec { precision: 65, scale: n.places().min(crate::big::PLACES), unsigned: false },
        Some(Value::Float(_)) => Kind::Float { single: false, unsigned: false },
        Some(Value::Bytes(_)) => Kind::Bytes { max: None, fixed: false },
        _ => text,
    }
}

/// Every table a SELECT reads: its sources, those of its derived tables
/// and of every subquery in it (privileges are checked on all of them).
pub fn tables_read(sel: &Select) -> Vec<&TableRef> {
    let mut out = Vec::new();
    tables_of_select(sel, &mut out);
    out
}

/// The strongest row lock asked anywhere in a SELECT: its own, or a
/// subquery's, a derived table's, a WITH query's or a UNION member's
/// (review of 404b922: SELECT ... WHERE id IN (SELECT id FROM t FOR
/// UPDATE) locked nothing). The statement takes it for every row it reads,
/// which is at least what MySQL locks.
pub fn strongest_lock(sel: &Select) -> Option<RowLock> {
    let mut got: Option<RowLock> = None;
    let mut add = |l: RowLock| {
        got = Some(match got {
            None => l,
            Some(g) => RowLock { share: g.share && l.share, nowait: g.nowait || l.nowait, skip: g.skip || l.skip },
        })
    };
    each_select_in(sel, &mut |s| {
        if let Some(l) = s.lock {
            add(l)
        }
    });
    got
}

/// SKIP LOCKED anywhere in it: the tables (by id) whose rows it passes over
/// if another holds them. Refused where a table would have to be read both
/// ways, or some parts wait and others do not.
pub fn skips(sel: &Select, cat: &Catalog, s: &Session) -> Result<Option<std::collections::HashSet<u32>>, String> {
    let mut unknown = None;
    each_select_in(sel, &mut |q| {
        for n in &q.lock_of {
            if !q.from.iter().chain(q.joins.iter().map(|j| &j.table)).any(|t| n.eq_ignore_ascii_case(t.alias.as_deref().unwrap_or(&t.name))) {
                unknown.get_or_insert_with(|| format!("Unresolved table name `{}` in locking clause.", n));
            }
        }
    });
    if let Some(e) = unknown {
        return Err(e);
    }
    if !strongest_lock(sel).is_some_and(|l| l.skip) {
        return Ok(None);
    }
    let (mut over, mut all) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let mut wrong = None;
    each_select_in(sel, &mut |q| {
        if q.lock.is_some_and(|l| !l.skip) {
            wrong = Some("SKIP LOCKED in a statement that also has a locking clause without it is not supported yet".to_string());
        }
        let skip = q.lock.is_some_and(|l| l.skip);
        for t in q.from.iter().chain(q.joins.iter().map(|j| &j.table)) {
            let of = q.lock_of.iter().any(|n| n.eq_ignore_ascii_case(t.alias.as_deref().unwrap_or(&t.name)));
            if t.sub.is_some() || t.shared.is_some() {
                continue;
            }
            let name = crate::exec::qualify(s, &t.db.as_ref().map_or(t.name.clone(), |d| format!("{}.{}", d, t.name)));
            match cat.get(&name) {
                Some(d) if skip && (q.lock_of.is_empty() || of) => {
                    over.insert(d.id);
                }
                Some(d) => {
                    all.insert(d.id);
                }
                None if skip && cat.views.contains_key(&name) => wrong = Some("SKIP LOCKED on a view is not supported yet".into()),
                None => {}
            }
        }
    });
    if over.intersection(&all).next().is_some() {
        wrong = Some("a table read both with SKIP LOCKED and without it is not supported yet".into());
    }
    wrong.map_or(Ok(Some(over)), Err)
}

/// The tables a SELECT reads in the parts that lock for writing (FOR
/// UPDATE): what the privilege to lock is checked on.
pub fn tables_locked(sel: &Select) -> Vec<&TableRef> {
    let mut out = Vec::new();
    each_select_in(sel, &mut |s| {
        if s.lock.is_some_and(|l| !l.share) {
            out.extend(s.from.iter().chain(s.joins.iter().map(|j| &j.table)).filter(|t| t.sub.is_none() && t.db.as_deref() != Some(DERIVED_DB)));
        }
    });
    out
}

/// A lock asked in a subquery of a write (INSERT ... SELECT, UPDATE,
/// DELETE, CREATE TABLE ... SELECT), whose reads take shared locks only:
/// refused rather than ignored.
pub fn refuse_lock_in_write(st: &Stmt) -> Result<(), String> {
    let mut any = false;
    let mut look = |sel: &Select| any |= strongest_lock(sel).is_some();
    let exprs: Vec<&Expr> = match st {
        Stmt::Insert(i) => {
            i.select.iter().for_each(|s| look(s));
            i.rows.iter().flatten().chain(i.on_duplicate.iter().map(|(_, e)| e)).collect()
        }
        Stmt::CreateTable(ct) => {
            ct.select.iter().for_each(|s| look(s));
            vec![]
        }
        Stmt::Update(u) => {
            tables_joined_subs(&u.table, &u.joins).into_iter().for_each(&mut look);
            u.sets.iter().map(|(_, _, e)| e).chain(u.filter.iter()).chain(u.order_by.iter().map(|(e, _)| e)).chain(u.joins.iter().flat_map(|j| j.ons())).collect()
        }
        Stmt::Delete(x) => {
            tables_joined_subs(&x.table, &x.joins).into_iter().for_each(&mut look);
            x.filter.iter().chain(x.order_by.iter().map(|(e, _)| e)).chain(x.joins.iter().flat_map(|j| j.ons())).collect()
        }
        _ => return Ok(()),
    };
    for e in exprs {
        walk(e, &mut |x| {
            if let Expr::Subquery(s) | Expr::Exists(s) = x {
                look(s)
            }
        });
    }
    if any {
        return Err("FOR UPDATE or FOR SHARE in a subquery of INSERT, UPDATE, DELETE or CREATE TABLE ... SELECT is not supported yet: their reads take shared locks; lock the rows with a SELECT ... FOR UPDATE first".into());
    }
    Ok(())
}

fn tables_joined_subs<'a>(t: &'a TableRef, joins: &'a [Join]) -> Vec<&'a Select> {
    std::iter::once(t).chain(joins.iter().map(|j| &j.table)).filter_map(|t| t.sub.as_deref()).collect()
}

/// `f` on a SELECT and on every SELECT in it.
fn each_select_in<'a>(sel: &'a Select, f: &mut dyn FnMut(&'a Select)) {
    f(sel);
    for t in sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)) {
        if let Some(s) = &t.sub {
            each_select_in(s, f);
        }
    }
    let mut subs: Vec<&'a Select> = Vec::new();
    let exprs = sel.items.iter().filter_map(|it| if let SelItem::Expr(e, _) = it { Some(e) } else { None });
    for e in exprs.chain(sel.filter.iter()).chain(sel.having.iter()).chain(sel.group_by.iter()).chain(sel.order_by.iter().map(|(e, _)| e)).chain(sel.joins.iter().flat_map(|j| j.ons())) {
        walk(e, &mut |x| {
            if let Expr::Subquery(s) | Expr::Exists(s) = x {
                subs.push(s)
            }
        });
    }
    for s in subs {
        each_select_in(s, f);
    }
    for (_, m) in &sel.union {
        each_select_in(m, f);
    }
}

/// Every table a statement reads (what an UPDATE or DELETE changes, and
/// what stands in its FROM, is read too).
pub fn tables_of_stmt(st: &Stmt) -> Vec<&TableRef> {
    match st {
        Stmt::Select(sel) => tables_read(sel),
        Stmt::Insert(i) => {
            let mut out = tables_in_exprs(i.rows.iter().flatten().chain(i.on_duplicate.iter().map(|(_, e)| e)));
            out.extend(i.select.iter().flat_map(|s| tables_read(s)));
            out
        }
        Stmt::CreateTable(ct) => ct.select.iter().flat_map(|s| tables_read(s)).collect(),
        Stmt::CreateView(v) => tables_read(&v.select),
        Stmt::Update(u) => {
            let mut out = tables_in_exprs(u.sets.iter().map(|(_, _, e)| e).chain(u.filter.iter()).chain(u.order_by.iter().map(|(e, _)| e)));
            out.extend(tables_joined(&u.table, &u.joins));
            out
        }
        Stmt::Delete(x) => {
            let mut out = tables_in_exprs(x.filter.iter().chain(x.order_by.iter().map(|(e, _)| e)));
            out.extend(tables_joined(&x.table, &x.joins));
            out
        }
        _ => Vec::new(),
    }
}

/// Tables read by subqueries in these expressions.
pub fn tables_in_exprs<'a>(es: impl IntoIterator<Item = &'a Expr>) -> Vec<&'a TableRef> {
    let mut out = Vec::new();
    for e in es {
        tables_of_expr(e, &mut out);
    }
    out
}

fn tables_of_expr<'a>(e: &'a Expr, out: &mut Vec<&'a TableRef>) {
    walk(e, &mut |x| {
        if let Expr::Subquery(s) | Expr::Exists(s) = x {
            tables_of_select(s, out);
        }
    });
}

fn tables_of_select<'a>(sel: &'a Select, out: &mut Vec<&'a TableRef>) {
    for t in sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)) {
        match &t.sub {
            Some(s) => tables_of_select(s, out),
            // (A recursive WITH query reading itself.)
            None if t.db.as_deref() == Some(DERIVED_DB) => {}
            None => out.push(t),
        }
    }
    for it in &sel.items {
        if let SelItem::Expr(e, _) = it {
            tables_of_expr(e, out);
        }
    }
    for e in sel.filter.iter().chain(sel.having.iter()).chain(sel.group_by.iter()).chain(sel.order_by.iter().map(|(e, _)| e)).chain(sel.joins.iter().flat_map(|j| j.ons())) {
        tables_of_expr(e, out);
    }
    for (_, m) in &sel.union {
        tables_of_select(m, out);
    }
}

/// The column `c` of `src` in an answer.
fn column_of(src: &Source, c: &ColDef) -> Column {
    Column { name: c.name.clone(), table: src.binding.clone(), org_table: src.short.clone(), db: src.db.clone(), org_name: c.name.clone(), kind: Some(c.kind.clone()), nullable: c.nullable || src.outer, mode: None, whole: None, sort: digits_shown(c) }
}

fn select_top(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    select_top_to(sel, cat, rd, ctx, s, None)
}

fn select_top_to(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, sink: Option<&mut dyn stream::Sink>) -> Result<ResultSet, String> {
    // (A name that will not do is told of before what is not grouped.)
    let renamed = behind::select(sel, cat, s).map_err(|e| behind::told_first(sel, false, cat, s).unwrap_or(e))?;
    let sel = renamed.as_ref().unwrap_or(sel);
    full_group_by(sel, cat, s).map_err(|e| behind::told_first(sel, true, cat, s).unwrap_or(e))?;
    // Session settings read the connection's values (review of dee7926:
    // @@autocommit was always 1).
    let owned;
    let sel = if settled::asks_settings(&sel.items) {
        let mut b = sel.clone();
        for it in b.items.iter_mut().filter(|i| settled::asks_setting(i)) {
            if let SelItem::Expr(e, name) = it {
                // (Headed by what is written, not by its value.)
                name.get_or_insert_with(|| expr_text(e));
                *e = map_cols(&about::of_settings(e, s), &mut |_, n| session_variable(n, s, cat).map(|v| match v {
                    v @ Value::UInt(_) => Expr::Cast { e: Box::new(value_lit(&v)), ty: "unsigned".into() },
                    v => value_lit(&v),
                }));
            }
        }
        owned = b;
        &owned
    } else {
        sel
    };
    let names_info = sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).any(|t| crate::infoschema::is_info_schema(t.db.as_deref().unwrap_or(&s.database)));
    if names_info {
        let is = if ctx.more.shape { crate::infoschema::empty(cat, rd) } else { crate::infoschema::build(cat, rd, s.access.as_deref()) };
        return select_from(sel, &is.cat, &is, ctx, s);
    }
    select_from_to(sel, cat, rd, ctx, s, sink)
}

fn select_from(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    select_from_to(sel, cat, rd, ctx, s, None)
}

fn select_from_to(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, sink: Option<&mut dyn stream::Sink>) -> Result<ResultSet, String> {
    let rollup = sel.group_by.last().is_some_and(is_rollup);
    let unrolled;
    let sel = if rollup {
        unrolled = Select { group_by: sel.group_by[..sel.group_by.len() - 1].to_vec(), ..sel.clone() };
        if sel.distinct {
            return Err("SELECT DISTINCT with WITH ROLLUP is not supported yet".into());
        }
        &unrolled
    } else {
        sel
    };
    if rollup && window::used(sel)? {
        return Err("WITH ROLLUP and window functions together are not supported yet".into());
    }
    if window::used(sel)? {
        return window::select(sel, cat, rd, ctx, s);
    }
    let orig = sel;
    // One working copy for all rewrites. Keep the original spelling for
    // the column titles, and only rebuild expressions with function calls.
    let mut plan = sel.clone();
    let set = |e: &mut Expr| {
        let mut calls = false;
        walk(e, &mut |x| calls |= matches!(x, Expr::Func(..)));
        if calls { *e = with_session(e, s); }
    };
    for item in &mut plan.items {
        if let SelItem::Expr(e, _) = item { set(e); }
    }
    plan.filter.iter_mut().chain(&mut plan.having).for_each(set);
    if let Some(score) = search::by_score(&plan) { plan.order_by.push((score, true)); }
    let mut sources = sources_of(&plan, cat, s)?;
    if plan.from.is_some() {
        ctx.modes = modes_for(&sources);
    }
    about::ons(&mut sources, cat, ctx, s)?;
    if let Some(plain) = about::select(&plan, &sources, cat, ctx, s)? { plan = plain; }
    // A subquery can contain an aggregate of this query.
    if let Some(marked) = outer_aggs(&plan, &sources, cat, s) { plan = marked; }
    if let Some(groups) = distinct_as_groups(&plan, &sources) { plan = groups; }
    let sel = &plan;
    // Output columns.
    let mut cols: Vec<Column> = Vec::new();
    let mut exprs: Vec<Expr> = Vec::new();
    fn expanded<'a>(items: &'a [SelItem], sources: &[Source]) -> std::borrow::Cow<'a, [SelItem]> {
        if items.iter().any(|i| matches!(i, SelItem::Joined(_))) {
            std::borrow::Cow::Owned(unjoined(items, sources))
        } else {
            std::borrow::Cow::Borrowed(items)
        }
    }
    for (item, written) in expanded(&sel.items, &sources).iter().zip(expanded(&orig.items, &sources).iter()) {
        match item {
            SelItem::Joined(_) => {}
            SelItem::Wild(q) => {
                if sources.is_empty() {
                    return Err("SELECT * needs a FROM".into());
                }
                let mut any = false;
                for src in sources.iter() {
                    if let Some(q) = q {
                        if !called(&src.binding, q) {
                            continue;
                        }
                    }
                    any = true;
                    for c in src.def.columns.iter().filter(|c| !hidden(&c.name)) {
                        cols.push(column_of(src, c));
                        exprs.push(Expr::Col(Some(src.binding.clone()), c.name.clone()));
                    }
                }
                if !any {
                    return Err(format!("Unknown table '{}'", q.as_ref().map(|q| q.replace(upsert::OF_DB, ".")).unwrap_or_default()));
                }
            }
            SelItem::Expr(e, alias) => {
                let mut col = match e {
                    Expr::Col(q, n) if !n.starts_with('@') => {
                        let (si, ci) = locate(&sources, q.as_deref(), n).ok_or_else(|| {
                            // (An item before it may be the one that is told.)
                            let first = sel.items.iter().find_map(|i| if let SelItem::Expr(e, _) = i { check_names(e, &sources, "field list").err() } else { None });
                            first.unwrap_or_else(|| unknown_column(q.as_deref(), n, "field list"))
                        })?;
                        let src = &sources[si];
                        let c = &src.def.columns[ci];
                        column_of(src, c)
                    }
                    // Titled as written, before session values were put in.
                    _ => {
                        let title = match written {
                            SelItem::Expr(w, _) => expr_text(w),
                            _ => expr_text(e),
                        };
                        match e {
                            // A scalar subquery is of its column's type (MIN(id)
                            // an INT, NOW() a DATETIME), as MySQL: it was sent
                            // as a text or a BIGINT.
                            Expr::Subquery(sub) => sub_column(sub, cat, s, ctx, &sources).map(|c| Column { name: title.clone(), nullable: true, ..c }).unwrap_or_else(|| computed_column(e, &sources, ctx, title)),
                            _ => computed_column(e, &sources, ctx, title),
                        }
                    }
                };
                if let Some(a) = alias {
                    col.name = a.clone();
                }
                cols.push(col);
                exprs.push(e.clone());
            }
        }
    }
    // HAVING may name select aliases; without groups it filters rows, and
    // names nothing but what is selected.
    let grouped = !sel.group_by.is_empty() || exprs.iter().any(|e| has_agg(e) || has_outer_agg(e)) || sel.having.as_ref().is_some_and(has_outer_agg) || sel.order_by.iter().any(|(e, _)| has_outer_agg(e)) || sel.having.as_ref().is_some_and(has_agg) || sel.order_by.iter().any(|(e, _)| has_agg(e));
    let (mut unknown, mut twice) = (None, None);
    let having = sel.having.as_ref().map(|h| {
        map_cols(h, &mut |q, n| {
            let found = titled(&sources, &cols, &exprs, q, n);
            if found == Some(None) {
                twice = twice.take().or(Some(format!("Column '{}' in having clause is ambiguous", told(q, n))));
            }
            let found = found.flatten();
            // (A column selected under another name.)
            let found = found.or_else(|| locate(&sources, q, n).and_then(|_| exprs.iter().position(|e| same_item(&sources, e, &Expr::Col(q.map(str::to_string), n.to_string())))));
            if found.is_none() && !n.starts_with('@') {
                unknown = unknown.take().or(Some(unknown_column(q, n, "having clause")));
            }
            // (With its table it is the column itself.)
            found.filter(|_| q.is_none()).map(|i| exprs[i].clone())
        })
    });
    let having = having.map(|h| if grouped { behind::whole(&h, &sources) } else { h });
    if let Some(e) = twice.or(unknown.filter(|_| !grouped)) {
        return Err(behind::told_first(sel, false, cat, s).unwrap_or(e));
    }
    if sel.having.as_ref().is_some_and(|h| outer_aggregate(h, &sources, cat, s)) {
        return Err(OUTER_AGGREGATE.into());
    }
    let and = |a: Option<Expr>, b: Option<Expr>| match (a, b) {
        (Some(a), Some(b)) => Some(Expr::Binary("and".into(), Box::new(a), Box::new(b))),
        (a, b) => a.or(b),
    };
    if grouped {
        plan.having = having;
    } else {
        plan.filter = and(plan.filter.take(), having);
        plan.having = None;
    }
    // Keep the original order expressions for the stability checks below.
    let dated = |e: &Expr| typed(&moments::value(e, &sources, cat, s), &sources, false);
    let test = |e: &Expr| typed(&moments::value(e, &sources, cat, s), &sources, true);
    let order = std::mem::take(&mut plan.order_by);
    let original = (&exprs, &order);
    let mut exprs: Vec<Expr> = exprs.iter().map(dated).collect::<Result<_, _>>()?;
    plan.filter = plan.filter.as_ref().map(|e| typed(&moments::condition_ref(e, &sources, cat, s), &sources, true)).transpose()?;
    plan.having = plan.having.as_ref().map(test).transpose()?;
    plan.group_by = plan.group_by.iter().map(dated).collect::<Result<_, _>>()?;
    plan.order_by = order.iter().map(|(e, d)| Ok((dated(e)?, *d))).collect::<Result<_, String>>()?;
    let sel = &plan;
    typed_ons(&mut sources, cat, s)?;
    // Every name is checked before anything is read (an empty table or
    // LIMIT 0 hides none), and what the statement reads is noted.
    let mut need: Vec<Vec<bool>> = sources.iter().map(|x| vec![false; x.def.columns.len()]).collect();
    let mut plain = true; // columns, values, operators and aggregates only
    let mut subquery = false;
    // (In the order MySQL looks: which error is told goes by it.)
    let clauses = exprs.iter().map(|e| (e, false, "field list")).chain(sel.filter.iter().map(|e| (e, false, "where clause")));
    let clauses = clauses.chain(sources.iter().flat_map(|x| x.on.iter().chain(x.groups.iter().filter_map(|g| g.on.as_ref()))).map(|e| (e, false, "on clause")));
    let clauses = clauses.chain(sel.group_by.iter().map(|e| (e, true, "group statement")));
    let clauses = clauses.chain(sel.having.iter().map(|e| (e, true, "having clause"))).chain(sel.order_by.iter().map(|(e, _)| (e, true, "order clause")));
    for (e, aliases, clause) in clauses {
        // The first name that will not do, and whether two tables have it.
        let mut bad = None;
        let mut summed = false;
        walk(e, &mut |x| match x {
            Expr::Col(_, n) if n.starts_with('@') => {}
            Expr::Col(q, n) => match locate(&sources, q.as_deref(), n) {
                Some((si, c)) => {
                    need[si][c] = true;
                    if aliases && std::ptr::eq(x, e) && titled(&sources, &cols, &exprs, q.as_deref(), n) == Some(None) {
                        bad = bad.or(Some((q, n, true)));
                    }
                    if q.is_none() && bad.is_none() && ambiguous(&sources, None, n) && !(aliases && (std::ptr::eq(x, e) || clause == "having clause") && cols.iter().any(|c| c.name.eq_ignore_ascii_case(n))) {
                        bad = Some((q, n, true));
                    }
                }
                None if aliases && q.is_none() && cols.iter().any(|c| c.name.eq_ignore_ascii_case(n)) => {
                    if !sources.is_empty() && titled(&sources, &cols, &exprs, q.as_deref(), n) == Some(None) {
                        bad = bad.or(Some((q, n, true)));
                    }
                }
                None if ambiguous(&sources, q.as_deref(), n) => bad = bad.or(Some((q, n, true))),
                None => bad = bad.or(Some((q, n, false))),
            },
            Expr::Subquery(_) | Expr::Exists(_) => {
                (plain, subquery) = (false, true);
                summed |= !matches!(clause, "where clause" | "on clause" | "group statement") && outer_aggregate(x, &sources, cat, s);
            }
            Expr::Func(..) if !is_agg(x) => plain = false,
            _ => {}
        });
        if let Some((q, n, twice)) = bad {
            return Err(if twice { format!("Column '{}' in {} is ambiguous", told(q.as_deref(), n), clause) } else { unknown_column(q.as_deref(), n, clause) });
        }
        if summed {
            return Err(OUTER_AGGREGATE.into());
        }
    }
    if !subquery {
        // (A subquery may read any column of the outer row.)
        for (src, n) in sources.list.iter_mut().zip(need) {
            src.need = Some(n);
        }
        if let [src] = &sources[..] {
            if sel.lock.is_none() && src.policy.is_none() && !src.def.indexes.is_empty()
                && !rd.takes() && !rd.recorded() && rd.index_only(src.def.id) {
                sources.list[0].cover = Some(cover::order(sel, &exprs, &sources));
            }
        }
    }
    let matching = !plain && search::bind(&mut plan, &mut exprs, &mut sources, rd, ctx)?;
    let sel = &plan;
    let expressions = select_exprs(sel);
    expressions.iter().copied().for_each(crate::tz::prepare);
    let calm_write = !expressions.into_iter().any(|e| join::may_fail(e, ctx));
    if sel.lock.is_none() && calm_write {
        if let Some(f) = sel.filter.as_ref().and_then(|f| arms::widened(f, &sources, ctx)) {
            plan.filter = Some(f);
        }
        arms::widened_ons(&mut sources, ctx);
        join::tighten(&mut sources, plan.filter.as_ref(), ctx);
    }
    let sel = &plan;
    let sources = sources;
    // ORDER BY n / alias / expression, and GROUP BY the same.
    let alias_of = |e: &Expr| -> Option<usize> {
        match e {
            Expr::Lit(Lit::Num(n)) => n.parse::<usize>().ok().filter(|&i| i >= 1 && i <= exprs.len()).map(|i| i - 1),
            Expr::Col(None, n) => titled(&sources, &cols, &exprs, None, n).flatten().filter(|&i| !matches!(&exprs[i], Expr::Col(None, m) if m.eq_ignore_ascii_case(n)) || locate(&sources, None, n).is_none()),
            _ => None,
        }
    };
    // Resolve aliases and positions, but check the original arms
    // before a decimal has been cast to the common text type.
    if original.1.iter().any(|(e, _)| whole::unstable_order(alias_of(e).map_or(e, |i| &original.0[i]), &sources)) {
        return Err("ordering IF or CASE with an unstable temporal constant is not supported yet".into());
    }
    if crate::rare::names() == "utf8mb4_0900_ai_ci" && original.1.iter().any(|(e, _)| {
        whole::unstable_clock_order(alias_of(e).map_or(e, |i| &original.0[i]), &sources)
    }) {
        return Err("ordering CASE mixing TIME and decimal constants is not supported yet under utf8mb4_0900_ai_ci".into());
    }
    // Times are ordered as times, not as their texts.
    let timed: Vec<(Expr, bool)> = sel
        .order_by
        .iter()
        .map(|(e, d)| {
            // An alias inside an expression (ORDER BY HEX(k), k an alias)
            // stands for what it names, where no table's column has that
            // name (P186 sent back: it was 1054).
            let inside;
            let e = if alias_of(e).is_none() {
                inside = map_cols(e, &mut |q, n| if q.is_none() && locate(&sources, None, n).is_none() { titled(&sources, &cols, &exprs, None, n).flatten().map(|i| exprs[i].clone()) } else { None });
                &inside
            } else {
                e
            };
            let x = alias_of(e).map_or(e, |i| &exprs[i]);
            let y = sort_form(x, &sources);
            (if y == *x { e.clone() } else { y }, *d)
        })
        .collect();
    plan.order_by = timed;
    let sel = &plan;
    let group_exprs: Vec<Expr> = sel
        .group_by
        .iter()
        .map(|g| match g {
            // (A column goes before an alias here, but for one that two
            // tables have.)
            Expr::Col(None, n) if sources.iter().filter(|x| x.def.column(n).is_some()).count() == 1 => g.clone(),
            g => alias_of(g).map_or_else(|| g.clone(), |i| exprs[i].clone()),
        })
        .collect();
    // A single condition already lives in the plan. Split only AND.
    let filter = match &sel.filter {
        Some(f @ Expr::Binary(op, ..)) if op == "and" => {
            let mut parts = Vec::new();
            conjuncts(f, &mut parts);
            std::borrow::Cow::Owned(parts)
        }
        other => std::borrow::Cow::Borrowed(other.as_slice()),
    };
    nullor::heed(&sources, &filter, ctx);
    // Stop early when nothing needs every row.
    let want = sel.limit.map(|l| l.saturating_add(sel.offset));
    let early = !grouped && sel.order_by.is_empty() && !sel.distinct;

    let charge = std::sync::Arc::new(Charge::default());
    let sink = sink.filter(|_| !matching && !grouped && !subquery && sources.len() == 1
        && cols.iter().all(|c| c.kind.is_some() || c.whole.is_some()));
    if sel.limit == Some(0) && plain && sink.is_none() {
        // Nothing to read, and nothing for a transaction to depend on.
        // (A function or subquery is evaluated all the same: it may be an
        // error. Review of 0f28e78.)
        explain::nothing("Zero limit");
        return Ok(ResultSet { columns: cols, rows: Vec::new(), charge: Some(charge), found: None, flags: Vec::new() });
    }
    let mut out_rows: Vec<(Vec<Value>, Vec<Value>)> = Vec::new(); // (output, order keys)
    let mut seen = std::collections::HashSet::new();
    // Each output column's and each ORDER BY key's collation.
    let out_modes: Vec<_> = exprs.iter().map(|e| crate::eval::expr_mode(e, ctx)).collect();
    let order_modes: Vec<_> = sel.order_by.iter().map(|(e, _)| match alias_of(e) { Some(i) => out_modes.get(i).copied().flatten(), None => crate::eval::expr_mode(e, ctx) }).collect();
    let by_order = |a: &(Vec<Value>, Vec<Value>), b: &(Vec<Value>, Vec<Value>)| {
        for (i, (_, d)) in sel.order_by.iter().enumerate() {
            // NULLs first ascending, last descending (as MySQL).
            let o = match (a.1[i].is_null(), b.1[i].is_null()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => crate::eval::compare_in(&a.1[i], &b.1[i], order_modes[i]).unwrap_or(std::cmp::Ordering::Equal),
            };
            let o = if *d { o.reverse() } else { o };
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    };
    // ORDER BY ... LIMIT on one table, by columns only: read a key that is in
    // that order and stop, instead of reading and sorting every match.
    let mut ordered = None;
    let walk_limit = want.or_else(|| sink.as_ref().map(|_| u64::MAX));
    if let (false, false, [src], Some(w), false) = (grouped, sel.distinct, &sources[..], walk_limit, sel.order_by.is_empty()) {
        let order: Option<Vec<(usize, bool)>> = sel
            .order_by
            .iter()
            .map(|(e, d)| match alias_of(e).map_or(e, |i| &exprs[i]) {
                Expr::Col(q, n) if !n.starts_with('@') => locate(&sources, q.as_deref(), n).map(|(_, c)| (c, *d)),
                _ => None,
            })
            .collect();
        if let Some(order) = order {
            let mut by_col = conditions(0, &filter, &sources, &vec![None], ctx);
            let usual = chosen(src, &by_col, rd);
            let given = filter.len() + src.policy.as_ref().map_or(0, |p| p.len());
            // A wider primary scan can replace a sort only if the plans
            // differ in cost alone. A truncated text key can select a
            // different set of matches under the column collation.
            let prefix = usual.as_ref().and_then(|p| p.index)
                .is_some_and(|i| src.def.indexes[i].parts.iter().any(|p| p.prefix.is_some()));
            ordered = ordered_plan(&src.def, &by_col, &order, filter.len().min(1) * given, w, usual.as_ref(), rd, &src.hints[1])
                .or_else(|| sink.as_ref().filter(|_| !prefix && !usual.as_ref().is_some_and(|p| finds_few(&src.def, p, rd))).and_then(|_| ordered_plan(&src.def, &by_col, &order, given.max(1), w, None, rd, &src.hints[1])))
                .map(|(p, back)| (p, back, w));
            // (With what the arms of an OR bound together, if that is better.)
            let hull = if prefix { Vec::new() } else { anyof::hull(&filter, &sources, ctx) };
            if !hull.is_empty() {
                hull.into_iter().for_each(|(c, x)| by_col.entry(c).or_default().push(x));
                let usual = chosen(src, &by_col, rd);
                ordered = ordered_plan(&src.def, &by_col, &order, usize::MAX, w, usual.as_ref(), rd, &src.hints[1])
                    .filter(|(p, _)| p.score.1 && (p.score.0 > 0 || w <= PAGE as u64) && ordered.as_ref().is_none_or(|(o, ..)| p.score > o.score))
                    .map(|(p, back)| (p, back, w))
                    .or(ordered);
            }
            // (A walk along the rows themselves, past those no arm finds.)
            if ordered.as_ref().is_some_and(|(p, ..)| p.index.is_none() && p.score == (0, false, false)) && anyof::sooner(src, &filter, &sources, w, rd, ctx) {
                ordered = None;
            }
        }
    }
    if let (false, false, [src], Some(w), true) = (grouped, sel.distinct, &sources[..], want, sel.order_by.is_empty()) {
        ordered = anyof::along(src, &filter, &sources, w, rd, ctx).filter(|_| plan_worth(src, 0, &filter, &sources, &vec![None], rd, ctx).is_none()).map(|p| (p, false, w));
    }
    if matching && ordered.is_some() && search::prefer_sort(&sources, &filter, rd, ctx, want.unwrap_or(u64::MAX)) {
        ordered = None;
    }
    if let Some(sink) = sink.filter(|_| sel.order_by.is_empty() || ordered.is_some()) {
        plain::compare(&sources, &cols, &exprs, &filter, &ordered);
        return stream::walk(sink, sel, cat, rd, ctx, &sources, cols, &exprs, &filter, ordered);
    }
    if sel.limit == Some(0) && plain {
        return Ok(ResultSet { columns: cols, ..ResultSet::default() });
    }
    let early = early || ordered.is_some();
    // What a join may do in another order, or on several threads.
    let wish = join::Wish {
        order: want.filter(|_| !grouped && !sel.distinct && !sel.order_by.is_empty()).and_then(|w| Some((sel.order_by.iter().map(|(e, d)| Some((cell_of(alias_of(e).map_or(e, |i| &exprs[i]), &sources)?, *d))).collect::<Option<Vec<_>>>()?, w))),
        sources: &sources,
        filter: &filter,
    };
    let calm_read = sel.lock.is_none() && calm_write;
    let reorder = !subquery && calm_read;
    if explain::block(sel, &sources, &exprs, &filter, ordered.as_ref().map(|(p, back, _)| (p, *back)), grouped, ctx)? {
        return Ok(ResultSet { columns: cols, rows: Vec::new(), charge: Some(charge), found: None, flags: Vec::new() });
    }
    if !grouped {
        // (By a TIMESTAMP: by its moment.)
        let stamp = |e: &Expr| !sel.distinct && cell_of(e, &sources).is_some_and(|(si, c)| sources[si].def.columns[c].stamp);
        let order_exprs: Vec<Result<usize, Expr>> = sel.order_by.iter().map(|(e, _)| match alias_of(e) {
            Some(i) if crate::zone::named() && stamp(&exprs[i]) => Err(crate::zone::moment(&exprs[i], true)),
            Some(i) => Ok(i),
            None => Err(crate::zone::moment(e, stamp(e))),
        }).collect();
        let out_at: Vec<_> = exprs.iter().map(|e| cell_of(e, &sources)).collect();
        let key_at: Vec<_> = order_exprs.iter().map(|o| o.as_ref().err().and_then(|e| cell_of(e, &sources))).collect();
        let make = |sources: &Sources, row: &Row, ctx: &mut Ctx| -> Result<Vec<Value>, String> { crate::packet::row(exprs.iter().zip(&out_at).map(|(e, at)| value_at(e, *at, sources, row, ctx))) };
        let make_keys = |vals: &[Value], sources: &Sources, row: &Row, ctx: &mut Ctx| -> Result<Vec<Value>, String> {
            order_exprs
                .iter()
                .zip(&key_at)
                .map(|(o, at)| match o {
                    Ok(i) => Ok(vals[*i].clone()),
                    Err(e) => value_at(e, *at, sources, row, ctx),
                })
                .collect()
        };
        let mut fresh = 0; // bytes added since the last cut
        // (`stop`: LIMIT rows are enough. No row: start again.)
        let mut emit = |row: Option<&Row>, stop: bool, ctx: &mut Ctx| -> Result<bool, String> {
            let Some(row) = row else {
                out_rows.clear();
                seen.clear();
                charge.sub(charge.0.load(Ordering::Acquire));
                fresh = 0;
                return Ok(true);
            };
            let vals = make(&sources, row, ctx)?;
            if sel.distinct {
                let k = distinct_key_in(&vals, &out_modes);
                let n = k.len();
                if !seen.insert(k) {
                    return Ok(true);
                }
                charge.add(n + 32)?;
            }
            let keys = make_keys(&vals, &sources, row, ctx)?;
            let n = row_bytes(&vals) + row_bytes(&keys);
            let mut room = charge.add(n);
            out_rows.push((vals, keys));
            // Sorting for a LIMIT holds the best rows so far, not every match
            // (the latest 20 of 950,000 rows ran out of result memory).
            fresh += n;
            if let Some(w) = want.map(|w| w as usize).filter(|&w| !sel.order_by.is_empty() && out_rows.len() > w && (room.is_err() || fresh > 16 << 20 || out_rows.len() > w.saturating_mul(2).saturating_add(100))) {
                out_rows.sort_by(by_order);
                let dropped = out_rows.drain(w..).map(|(v, k)| row_bytes(&v) + row_bytes(&k)).sum();
                fresh = 0;
                // Out of room only if what is kept does not fit (review of
                // 899db0f: refused two 12 MiB rows in 20 MiB for a LIMIT 1).
                room = charge.after_cut(if room.is_err() { n } else { 0 }, dropped);
            }
            room?;
            if out_rows.len() > MAX_RESULT_ROWS {
                return Err(format!("the result has more than {} rows; add a LIMIT", MAX_RESULT_ROWS));
            }
            Ok(!(stop && want.is_some_and(|w| out_rows.len() as u64 >= w)))
        };
        if sources.is_empty() {
            let row: Row = Vec::new();
            let pass = filter.iter().map(|c| eval(c, &|q, n| lookup(&sources, &row, q, n), ctx).map(|v| truthy(&v))).collect::<Result<Vec<_>, _>>()?.into_iter().all(|b| b);
            if pass {
                emit(Some(&row), early, ctx)?;
            }
        } else {
            let mut c2 = ctx.clone();
            if let Some((plan, back, w)) = &ordered {
                let mut row: Row = vec![None];
                let (pick, tested) = Pick::new(0, filter.iter(), &sources, ctx);
                scan_bound(&sources[0].def, Some(plan), None, Some((*back, *w)), Late::new(&sources, filter.get(tested), ctx), &pick, rd, &mut |_, vals| {
                    lend_to(&mut row[0], vals);
                    let mut look = || {
                        for c in &filter[tested..] {
                            if !truthy(&eval(c, &|q, n| lookup(&sources, &row, q, n), ctx)?) {
                                return Ok(true);
                            }
                        }
                        emit(Some(&row), early, &mut c2)
                    };
                    let go = look();
                    take_back(&mut row[0], vals);
                    go
                })?;
            } else {
                let calm = exprs.iter().chain(sel.order_by.iter().map(|(e, _)| e)).all(join::pure);
                if !(reorder && calm && join::first(&wish, rd, ctx, &mut |row, in_order| emit(row, early || in_order, &mut c2))) {
                    let make = |sources: &Sources, row: &Row, ctx: &mut Ctx| {
                        let vals = make(sources, row, ctx)?;
                        let keys = make_keys(&vals, sources, row, ctx)?;
                        Ok((vals, keys))
                    };
                    let top = want.filter(|_| !sel.order_by.is_empty()).map(|w| (&by_order as &(dyn Fn(&_, &_) -> _ + Sync), w as usize));
                    let part_charge = Charge::default();
                    let all = if reorder && calm && !(early && want.is_some()) && !sel.distinct { join::rows_spread(&sources, &filter, sel.limit.is_some(), top, &make, rd, ctx, &part_charge) } else { None };
                    match all {
                        Some(rows) => {
                            charge.take(part_charge);
                            out_rows = rows;
                        }
                        None if calm_read && calm && !(early && want.is_some()) => {
                            drop(part_charge);
                            order::join(&sources, &filter, sel.limit.is_some(), true, rd, ctx, &mut |row| emit(row, early, &mut c2))?;
                        }
                        None => {
                            drop(part_charge);
                            join_rows(&sources, &filter, sel.limit.is_some(), rd, ctx, &mut |row| emit(Some(row), early, &mut c2))?;
                        }
                    }
                }
            }
        }
    } else {
        // Groups in first-seen order; each keeps its first row (for columns
        // that are neither grouped nor aggregated, as MySQL without
        // ONLY_FULL_GROUP_BY) and its aggregate states.
        let mut aggs: Vec<Expr> = Vec::new();
        let lifted: Vec<Expr> = exprs.iter().map(|e| lift_aggs(e, &mut aggs)).collect();
        let having = sel.having.as_ref().map(|h| lift_aggs(h, &mut aggs));
        let order: Vec<(Result<usize, Expr>, bool)> = sel.order_by.iter().map(|(e, d)| (alias_of(e).ok_or_else(|| lift_aggs(e, &mut aggs)), *d)).collect();
        let group_modes: Vec<_> = group_exprs.iter().map(|g| crate::eval::expr_mode(g, ctx)).collect();
        let read = lifted.iter().chain(&having).chain(order.iter().filter_map(|(o, _)| o.as_ref().err())).chain(&group_exprs);
        let how = Grouping::new(&group_exprs, &group_modes, &aggs, &sources, ctx).showing(read, &sources);
        let mut groups = Groups::default();
        // Charge speculative plans separately so a fallback can release their memory.
        let part_charge = Charge::default();
        if sources.is_empty() {
            groups.feed(&how, &sources, &Vec::new(), 0, ctx, &charge)?;
        } else {
            // (FOR UPDATE locks the rows of the groups, so it reads them: P288.)
            let endpoints = if !subquery && sel.lock.is_none() {
                let shown: Vec<&Expr> = lifted.iter().chain(&having).chain(order.iter().filter_map(|(o, _)| o.as_ref().err())).collect();
                // (The last group may not be whole: one more than asked for.)
                let whole = having.is_none() && !rollup && sel.order_by.is_empty() && !aggs.iter().any(|a| matches!(a, Expr::Func(_, x) if matches!(x.first(), Some(Expr::Keyword(..)))));
                let before = ctx.more.warned_yet();
                let found = group_extrema(&how, &sources, &shown, &filter, want.filter(|_| whole), rd, ctx, &part_charge);
                if found.is_none() {
                    ctx.more.go_back(before);
                }
                found
            } else {
                None
            };
            match endpoints.or_else(|| {
                part_charge.sub(part_charge.0.load(Ordering::Acquire));
                group_parallel(&how, &sources, &filter, subquery, rd, ctx, &part_charge)
            }).or_else(|| {
                part_charge.sub(part_charge.0.load(Ordering::Acquire));
                if !reorder || !group_exprs.iter().chain(&aggs).all(join::pure) {
                    return None;
                }
                let mut groups = Groups::default();
                let mut c2 = ctx.clone();
                let few = join::first(&wish, rd, ctx, &mut |row, _| match row {
                    Some(row) => groups.feed(&how, &sources, row, 0, &mut c2, &part_charge).map(|()| true),
                    None => {
                        groups = Groups::default();
                        part_charge.sub(part_charge.0.load(Ordering::Acquire));
                        Ok(true)
                    }
                });
                if few { Some(groups) } else { join::group_spread(&how, &sources, &filter, sel.limit.is_some(), rd, ctx, &part_charge) }
            }) {
                Some(g) => groups = g,
                None => {
                    part_charge.sub(part_charge.0.load(Ordering::Acquire));
                    let mut c2 = ctx.clone();
                    // (What depends on which row comes first needs the order.)
                    let steady = how.splits() && lifted.iter().chain(&having).chain(order.iter().filter_map(|(o, _)| o.as_ref().err())).all(|e| {
                        let mut ok = true;
                        walk(e, &mut |x| ok &= !matches!(x, Expr::Col(q, _) if q.as_deref() != Some("\u{1}agg")) || group_exprs.contains(x));
                        ok || group_exprs.contains(e)
                    });
                    if calm_read && group_exprs.iter().chain(&aggs).all(join::pure) {
                        order::join(&sources, &filter, sel.limit.is_some(), steady, rd, ctx, &mut |row| match row {
                        Some(row) => groups.feed(&how, &sources, row, 0, &mut c2, &part_charge).map(|()| true),
                        None => {
                            groups = Groups::default();
                            part_charge.sub(part_charge.0.load(Ordering::Acquire));
                            Ok(true)
                        }
                        })?;
                    } else {
                        join_rows(&sources, &filter, sel.limit.is_some(), rd, ctx, &mut |row| groups.feed(&how, &sources, row, 0, &mut c2, &charge).map(|()| true))?;
                    }
                }
            }
        }
        let mut groups: Vec<(Row, Vec<AggState>, usize)> = groups.list.into_iter().map(|g| (g.row, g.states, 0)).collect();
        if groups.is_empty() && sel.group_by.is_empty() {
            // Aggregates over no rows: one row (COUNT 0, SUM NULL, ...).
            groups.push((vec![None; sources.len()], how.states()?, 0));
        }
        if rollup {
            groups = rollup_rows(groups, &group_exprs, &group_modes, &sources, ctx, &charge)?;
        }
        // (GROUPING() is a number in each kind of row.)
        let mut asked = Vec::new();
        lifted.iter().chain(&having).chain(order.iter().filter_map(|(o, _)| o.as_ref().err())).for_each(|e| {
            walk(e, &mut |x| {
                if let Expr::Func(n, a) = x {
                    if n == "grouping" {
                        asked.extend(a.iter().cloned());
                    }
                }
            })
        });
        if !asked.is_empty() && !rollup {
            return Err("Invalid use of group function".into());
        }
        if let Some(i) = asked.iter().position(|a| !group_exprs.contains(a)) {
            return Err(format!("Argument #{} of GROUPING function is not in GROUP BY", i + 1));
        }
        let plain = (lifted, having, order);
        let by_level: Vec<_> = (0..if asked.is_empty() { 0 } else { group_exprs.len() + 1 })
            .map(|n| {
                let of = |e: &Expr| grouping_as(e, &group_exprs, n);
                (plain.0.iter().map(of).collect::<Vec<_>>(), plain.1.as_ref().map(of), plain.2.iter().map(|(o, d)| (o.as_ref().map(|i| *i).map_err(of), *d)).collect::<Vec<_>>())
            })
            .collect();
        // Rows each GROUP_CONCAT has put together (its warning tells which).
        let mut cut_at: Vec<u64> = Vec::new();
        for (row, states, rolled) in groups {
            let (lifted, having, order) = by_level.get(rolled).unwrap_or(&plain);
            cut_at.resize(states.len(), 0);
            let done: Vec<Value> = states.into_iter().zip(&mut cut_at).map(|(s, at)| s.finish(at, ctx)).collect::<Result<_, _>>()?;
            // In a ROLLUP row, the rolled-up GROUP BY columns are NULL.
            let gone = &group_exprs[group_exprs.len() - rolled..];
            let gone_cols: Vec<(usize, usize)> = gone.iter().filter_map(|g| if let Expr::Col(q, n) = g { locate(&sources, q.as_deref(), n) } else { None }).collect();
            let look = |q: Option<&str>, n: &str| -> Option<Value> {
                if q == Some("\u{1}agg") {
                    return n.parse::<usize>().ok().and_then(|i| done.get(i).cloned());
                }
                if !gone_cols.is_empty() && locate(&sources, q, n).is_some_and(|c| gone_cols.contains(&c)) {
                    return Some(Value::Null);
                }
                lookup(&sources, &row, q, n)
            };
            let vals = crate::packet::row(lifted.iter().map(|e| if gone.contains(e) { Ok(Value::Null) } else { eval(e, &look, ctx) }))?;
            if let Some(h) = &having {
                // HAVING may name select aliases.
                let hv = eval(h, &|q, n| if q.is_none() { cols.iter().position(|c| c.name.eq_ignore_ascii_case(n)).map(|i| vals[i].clone()).or_else(|| look(q, n)) } else { look(q, n) }, ctx)?;
                if !truthy(&hv) {
                    continue;
                }
            }
            if sel.distinct {
                let k = distinct_key_in(&vals, &out_modes);
                let n = k.len();
                if !seen.insert(k) {
                    continue;
                }
                charge.add(n + 32)?;
            }
            let keys: Vec<Value> = order
                .iter()
                .map(|(o, _)| match o {
                    Ok(i) => Ok(vals[*i].clone()),
                    Err(e) => eval(e, &look, ctx),
                })
                .collect::<Result<_, _>>()?;
            charge.add(row_bytes(&vals) + row_bytes(&keys))?;
            out_rows.push((vals, keys));
        }
    }
    if !sel.order_by.is_empty() {
        out_rows.sort_by(by_order);
    }
    let mut rows: Vec<Vec<Value>> = out_rows.into_iter().map(|(v, _)| v).skip(sel.offset as usize).take(sel.limit.map(|l| l as usize).unwrap_or(usize::MAX)).collect();
    for (i, c) in cols.iter_mut().enumerate() {
        if c.table.is_empty() {
            // (What a subquery gives is known by its values.)
            if c.kind.is_none() && rows.iter().any(|r| matches!(r[i], Value::Json(_))) && rows.iter().all(|r| matches!(r[i], Value::Json(_) | Value::Null)) {
                c.kind = Some(Kind::Json);
            }
            for r in &mut rows {
                if let Value::Json(t) = &mut r[i] {
                    r[i] = Value::Text(std::mem::take(t));
                }
            }
        }
        if let (true, Some(k @ Kind::Dec { .. })) = (c.table.is_empty(), &c.kind) {
            rows.iter_mut().for_each(|r| fit_scale(&mut r[i], k, &exprs[i]));
        }
        if c.kind.is_none() && or_text(&exprs[i], &sources) {
            rows.iter_mut().for_each(|r| as_text(&mut r[i]));
        }
    }
    Ok(ResultSet { columns: cols, rows, charge: Some(charge), found: None, flags: Vec::new() })
}

/// GROUP BY ... WITH ROLLUP: the groups sorted by their keys, each prefix
/// of keys followed by its super-aggregate row (its states merged; how
/// many trailing keys it rolls up is the third part), the grand total last.
fn rollup_rows(groups: Vec<(Row<'static>, Vec<AggState>, usize)>, by: &[Expr], modes: &[Option<TextMode>], sources: &Sources, ctx: &mut Ctx, charge: &Charge) -> Result<Vec<(Row<'static>, Vec<AggState>, usize)>, String> {
    let n = by.len();
    let mut keyed: Vec<(Vec<Value>, Row<'static>, Vec<AggState>)> = Vec::with_capacity(groups.len());
    for (row, st, _) in groups {
        let mut k = Vec::with_capacity(n);
        for g in by {
            k.push(eval(g, &|q, c| lookup(sources, &row, q, c), ctx)?);
        }
        keyed.push((k, row, st));
    }
    let cmp = |a: &Value, b: &Value, m: Option<TextMode>| match (a.is_null(), b.is_null()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => crate::eval::compare_in(a, b, m).unwrap_or(std::cmp::Ordering::Equal),
    };
    keyed.sort_by(|a, b| (0..n).map(|i| cmp(&a.0[i], &b.0[i], modes.get(i).copied().flatten())).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal));
    let keys: Vec<Vec<Value>> = keyed.iter().map(|k| k.0.clone()).collect();
    let mut acc: Vec<Option<(Row<'static>, Vec<AggState>)>> = vec![None; n];
    let mut out = Vec::with_capacity(keyed.len() * 2);
    let last = keyed.len().saturating_sub(1);
    for (i, (_, row, st)) in keyed.into_iter().enumerate() {
        for a in acc.iter_mut() {
            match a {
                None => *a = Some((row.clone(), st.clone())),
                Some((_, sum)) => {
                    for (x, y) in sum.iter_mut().zip(st.iter().cloned()) {
                        x.merge(y, charge)?;
                    }
                }
            }
        }
        charge.add(row.iter().map(|r| r.as_deref().map_or(8, row_bytes)).sum::<usize>() * n + 64)?;
        out.push((row, st, 0));
        // The prefixes that end here: from the first key the next group differs in.
        let from = if i == last {
            0
        } else {
            (0..n).find(|&j| cmp(&keys[i][j], &keys[i + 1][j], modes.get(j).copied().flatten()).is_ne()).map_or(n, |d| d + 1)
        };
        for l in (from..n).rev() {
            if let Some((r, a)) = acc[l].take() {
                out.push((r, a, n - l));
            }
        }
    }
    Ok(out)
}

/// `modes[i]` is the collation of `vals[i]` (missing: folded).
fn distinct_key_in(vals: &[Value], modes: &[Option<crate::value::TextMode>]) -> String {
    // Every part is a type letter, its length and its text, so no value can
    // run into the next (review of dfbd0c0: 'a','b\0Tc' and 'a\0Tb','c'
    // were one key).
    let mut k = String::new();
    for (i, v) in vals.iter().enumerate() {
        key_part(&mut k, v, modes.get(i).copied().flatten());
    }
    k
}

fn key_part(k: &mut String, v: &Value, mode: Option<TextMode>) {
    let mut part = |tag: char, body: &str| {
        k.push(tag);
        k.push_str(itoa::Buffer::new().format(body.len()));
        k.push(':');
        k.push_str(body);
    };
    match v {
        // Match number_key exactly, but avoid an owned String per row.
        Value::Int(i) => part('V', itoa::Buffer::new().format(*i)),
        Value::UInt(u) => part('V', itoa::Buffer::new().format(*u)),
        Value::Null => part('N', ""),
        Value::Text(t) => part('T', &crate::eval::text_key(t, mode)),
        Value::Json(t) => part('J', &jsonfn::key(t)),
        Value::Bytes(b) => part('B', &b.iter().map(|x| format!("{:02x}", x)).collect::<String>()),
        n => part('V', &number_key(n)),
    }
}

#[cfg(test)]
thread_local!(static OWNED_NUMBER_KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

/// A number as the same text for every equal value: 1, 1.0, 1.00 and 1e0
/// agree, and integers stay exact (review of dfbd0c0: through f64,
/// 9007199254740992 and ...993 were one group).
pub(crate) fn number_key(v: &Value) -> String {
    #[cfg(test)]
    OWNED_NUMBER_KEYS.set(OWNED_NUMBER_KEYS.get() + 1);
    // A decimal from integer digits and a scale, trailing zeros dropped.
    fn dec(mut x: i128, mut scale: u8) -> String {
        while scale > 0 && x % 10 == 0 {
            x /= 10;
            scale -= 1;
        }
        if scale == 0 {
            return x.to_string();
        }
        let neg = x < 0;
        let digits = x.unsigned_abs().to_string();
        let s = scale as usize;
        let padded = if digits.len() <= s { format!("{}{}", "0".repeat(s - digits.len() + 1), digits) } else { digits };
        let (int, frac) = padded.split_at(padded.len() - s);
        format!("{}{}.{}", if neg { "-" } else { "" }, int, frac)
    }
    match v {
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::Dec(x, s) => dec(*x, *s),
        Value::Float(f) if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e38 => (*f as i128).to_string(),
        // Shortest text that reads back as the same float: 0.1 -> "0.1",
        // as the decimal 0.1 is written.
        Value::Float(f) if f.is_finite() => format!("{}", f),
        Value::Float(f) => format!("{:?}", f),
        other => format!("{:?}", other),
    }
}

/// One aggregate being computed over a group.
#[derive(Clone)]
enum AggState {
    Count { n: u64, distinct: Option<Box<Taken>> },
    /// Whole and decimal numbers in `acc`, floating-point ones in `float`
    /// (exactly: the sum does not depend on the order of the rows).
    /// `kept`: with DISTINCT, each value taken and its key, so another
    /// part's can be put in (ROLLUP subtotals, threads).
    /// `scale`: the digits after the point the argument's type has (AVG
    /// divides with 4 more of them, as MySQL, whatever the values have).
    /// `held`: the running sum is rounded to these digits after each row,
    /// as MySQL's in the field of its temporary table (Grouping::new).
    Sum { acc: Option<Value>, float: Option<crate::fsum::FSum>, n: u64, avg: bool, distinct: Option<Box<Taken>>, kept: Vec<(String, Value)>, scale: Option<u8>, held: Option<u8> },
    /// `at`: the place of the row it is from (of equals, the first is kept).
    MinMax { best: Option<Value>, at: u64, max: bool, mode: Option<TextMode> },
    /// Parts with their ORDER BY keys; the keys' directions; the separator.
    /// JSON_ARRAYAGG and JSON_OBJECTAGG: (name, value's text).
    Json { parts: Vec<(Option<String>, String)> },
    /// `keys`: with DISTINCT, each part's key (for merging).
    Concat(Box<Concat>),
    /// STD/STDDEV/VARIANCE and their _POP/_SAMP forms (Welford: count,
    /// mean, sum of squared differences; parts merge with Chan's formula).
    Var { n: u64, mean: f64, m2: f64, sample: bool, root: bool },
    /// BIT_AND, BIT_OR and BIT_XOR; `bytes`: of binary strings, how long
    /// the answer is without a value, and what they make so far.
    Bits { op: &'static str, n: u64, bytes: Option<(usize, Option<Vec<u8>>)> },
}

/// The keys of the values that a DISTINCT has met.
type Taken = std::collections::HashSet<String>;

/// Of a GROUP_CONCAT (on the heap: a group of many holds no room for it).
#[derive(Clone)]
struct Concat {
    overflow: bool,
    parts: Vec<(Vec<Value>, Value)>,
    distinct: Option<Box<Taken>>,
    keys: Vec<String>,
    desc: Vec<bool>,
    sep: String,
    modes: Vec<Option<TextMode>>,
}

/// GROUP_CONCAT's arguments: the values, the ORDER BY keys (with DESC),
/// the separator (parser marks them with keywords).
fn concat_args(args: &[Expr]) -> (Vec<&Expr>, Vec<(&Expr, bool)>, Option<String>) {
    let (vals, order, sep) = concat_args_raw(args);
    // ORDER BY n names the n-th value (review of 56dc6bc: it sorted by the constant).
    let order = order
        .into_iter()
        .map(|(e, d)| match e {
            Expr::Lit(Lit::Num(n)) => match n.parse::<usize>().ok().and_then(|i| i.checked_sub(1)).and_then(|i| vals.iter().filter(|v| !matches!(v, Expr::Keyword(..))).nth(i)) {
                Some(v) => (*v, d),
                None => (e, d),
            },
            e => (e, d),
        })
        .collect();
    (vals, order, sep)
}

/// An ORDER BY position of GROUP_CONCAT past its values (1054, as MySQL).
fn concat_order_error(args: &[Expr]) -> Option<String> {
    let (vals, order, _) = concat_args_raw(args);
    let n = vals.iter().filter(|v| !matches!(v, Expr::Keyword(..))).count();
    order.iter().find_map(|(e, _)| match e {
        Expr::Lit(Lit::Num(k)) if k.parse::<usize>().map_or(true, |i| i == 0 || i > n) => Some(format!("Unknown column '{}' in 'order clause'", k)),
        _ => None,
    })
}

fn concat_args_raw(args: &[Expr]) -> (Vec<&Expr>, Vec<(&Expr, bool)>, Option<String>) {
    let mut vals = Vec::new();
    let mut order = Vec::new();
    let mut sep = None;
    let mut i = 0;
    let mut part = 0; // 0 values, 1 order keys, 2 separator
    while i < args.len() {
        match &args[i] {
            Expr::Keyword(k, _) if k == "ORDER BY" => part = 1,
            Expr::Keyword(k, _) if k == "SEPARATOR" => part = 2,
            e if part == 0 => vals.push(e),
            e if part == 1 => {
                let desc = matches!(args.get(i + 1), Some(Expr::Lit(Lit::Bool(true))));
                order.push((e, desc));
                i += 1;
            }
            Expr::Lit(Lit::Str(s)) => sep = Some(s.clone()),
            _ => {}
        }
        i += 1;
    }
    (vals, order, sep)
}

impl AggState {
    pub(crate) fn with_scale(mut self, d: Option<u8>) -> AggState {
        if let AggState::Sum { scale, .. } = &mut self {
            *scale = d;
        }
        self
    }

    /// The running sum held at the argument's digits (a temporary table's).
    fn held(mut self, on: bool) -> AggState {
        if let AggState::Sum { scale, held, distinct: None, .. } = &mut self {
            *held = scale.filter(|_| on);
        }
        self
    }

    /// `mode`: the collation MIN and MAX compare under.
    fn new(e: &Expr, mode: Option<TextMode>) -> Result<AggState, String> {
        let Expr::Func(name, args) = e else { return Err("not an aggregate".into()) };
        let distinct = matches!(args.first(), Some(Expr::Keyword(k, _)) if k == "DISTINCT");
        let set = || distinct.then(Box::<Taken>::default);
        Ok(match name.as_str() {
            "count" => AggState::Count { n: 0, distinct: set() },
            "sum" => AggState::Sum { acc: None, float: None, n: 0, avg: false, distinct: set(), kept: Vec::new(), scale: None, held: None },
            "avg" => AggState::Sum { acc: None, float: None, n: 0, avg: true, distinct: set(), kept: Vec::new(), scale: None, held: None },
            "min" => AggState::MinMax { best: None, at: 0, max: false, mode },
            "max" => AggState::MinMax { best: None, at: 0, max: true, mode },
            "json_arrayagg" | "json_objectagg" => {
                if args.len() != if name == "json_arrayagg" { 1 } else { 2 } {
                    return Err(format!("Incorrect parameter count in the call to native function '{}'", name.to_uppercase()));
                }
                AggState::Json { parts: Vec::new() }
            }
            "group_concat" => {
                if let Some(e) = concat_order_error(args) {
                    return Err(e);
                }
                let (_, order, sep) = concat_args(args);
                AggState::Concat(Box::new(Concat { overflow: false, parts: Vec::new(), modes: Vec::new(), distinct: set(), keys: Vec::new(), desc: order.iter().map(|(_, d)| *d).collect(), sep: sep.unwrap_or_else(|| ",".into()) }))
            }
            "std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp" => {
                if distinct {
                    // MySQL accepts no DISTINCT here either.
                    return Err(format!("You have an error in your SQL syntax: {}(DISTINCT ...) is not allowed", name.to_uppercase()));
                }
                AggState::Var { n: 0, mean: 0.0, m2: 0.0, sample: name.ends_with("_samp"), root: name.starts_with("std") }
            }
            "bit_and" | "bit_or" | "bit_xor" => {
                let bytes = if let Some(Expr::Lit(Lit::Num(w))) = args.get(1) { Some((w.parse().unwrap_or(0), None)) } else { None };
                let (op, n) = match name.as_str() {
                    "bit_and" => ("&", u64::MAX),
                    "bit_or" => ("|", 0),
                    _ => ("^", 0),
                };
                AggState::Bits { op, n, bytes }
            }
            other => return Err(format!("aggregate {} is not supported yet", other.to_uppercase())),
        })
    }

    /// `charge`: the result pool (review of 2ec0891: GROUP_CONCAT over a
    /// join of 8 MiB values grew one aggregate past any limit, uncharged).
    fn add(&mut self, e: &Expr, row: &dyn Fn(Option<&str>, &str) -> Option<Value>, at: u64, ctx: &mut Ctx, charge: &Charge) -> Result<(), String> {
        let Expr::Func(fname, args) = e else { return Ok(()) };
        // One argument, every value counted: nothing to collect.
        if let ([arg], AggState::Count { distinct: None, .. } | AggState::Sum { distinct: None, .. } | AggState::MinMax { .. }) = (&args[..], &*self) {
            if matches!(arg, Expr::Star) {
                if let AggState::Count { n, .. } = self {
                    *n += 1;
                }
                return Ok(());
            }
            let v = eval(arg, row, ctx)?;
            return if v.is_null() { Ok(()) } else { self.take(&v, at, charge) };
        }
        let (args, order) = if fname == "group_concat" {
            let (v, o, _) = concat_args(args);
            (v, o)
        } else {
            (args.iter().collect(), Vec::new())
        };
        let args: Vec<&Expr> = args.into_iter().filter(|a| !matches!(a, Expr::Keyword(k, _) if k == "DISTINCT")).collect();
        let mut vals: Vec<Value> = args.iter().filter(|a| !matches!(a, Expr::Star)).map(|a| eval(a, row, ctx)).collect::<Result<_, _>>()?;
        // (MySQL gathers the different ones with the digits of their type.)
        if let (AggState::Sum { distinct: Some(_), scale: Some(d), .. }, Some(v)) = (&*self, vals.first_mut()) {
            if places_of(v) > *d {
                *v = crate::value::with_places(v, *d).unwrap_or(Value::Null);
            }
        }
        let any_null = vals.iter().any(|v| v.is_null());
        let modes: Vec<_> = args.iter().filter(|a| !matches!(a, Expr::Star)).map(|a| crate::eval::expr_mode(a, ctx)).collect();
        let sums = matches!(self, AggState::Sum { .. });
        // A DISTINCT key that is kept is charged (review of 2ec0891:
        // COUNT(DISTINCT CONCAT(a.v, b.v)) kept 16 MiB keys uncharged).
        // None: met before; Some(key): first met (no key without DISTINCT).
        let first_seen = |set: &mut Option<Box<Taken>>| -> Result<Option<Option<String>>, String> {
            let Some(s) = set.as_mut() else { return Ok(Some(None)) };
            let k = match (sums, vals.first()) {
                // (SUM(DISTINCT s) of '2' and '2.0': the same number. 0 and -0 are
                // two, as in MySQL.)
                (true, Some(v @ (Value::Text(_) | Value::Bytes(_)))) => {
                    let f = crate::eval::as_float(v).unwrap_or(0.0);
                    let low = f == 0.0 && v.to_text().is_some_and(|t| t.trim_start().starts_with("-0"));
                    distinct_key_in(&[Value::UInt(if low { -0.0 } else { f }.to_bits())], &[])
                }
                _ => distinct_key_in(&vals, &modes),
            };
            let n = k.len();
            if !s.insert(k.clone()) {
                return Ok(None);
            }
            charge.add(n * 2 + 32)?;
            Ok(Some(Some(k)))
        };
        match self {
            AggState::Count { n, distinct } => {
                if !any_null && first_seen(distinct)?.is_some() {
                    *n += 1;
                }
            }
            AggState::Sum { acc, float, n, distinct, kept, .. } => {
                if let Some(v) = vals.first().filter(|v| !v.is_null()) {
                    if let Some(k) = first_seen(distinct)? {
                        add_to(acc, float, n, v, charge)?;
                        if let Some(k) = k {
                            charge.add(row_bytes(std::slice::from_ref(v)) + 16)?;
                            kept.push((k, v.clone()));
                        }
                    }
                }
            }
            AggState::MinMax { .. } => {
                if let Some(v) = vals.first().filter(|v| !v.is_null()) {
                    self.take(v, at, charge)?;
                }
            }
            AggState::Json { parts } => {
                let name = if let [k, _] = &vals[..] { Some(jsonfn::member_name(k)?) } else { None };
                let v = jsonfn::json_of(&vals[vals.len() - 1])?;
                jsonfn::fits_inside(&v)?;
                charge.add((v.len() + name.as_ref().map_or(0, |n| n.len())) * 2 + 64)?;
                parts.push((name, v));
            }
            AggState::Var { .. } | AggState::Bits { .. } => {
                if let Some(v) = vals.first().filter(|v| !v.is_null()) {
                    self.take(v, at, charge)?;
                }
            }
            AggState::Concat(c) => {
                let Concat { overflow, parts, distinct, keys: part_keys, modes, .. } = &mut **c;
                if *overflow { return Ok(()); }
                if modes.is_empty() {
                    *modes = order.iter().map(|(k, _)| crate::eval::expr_mode(k, ctx)).collect();
                }
                if let Some(k) = if any_null { None } else { first_seen(distinct)? } {
                    part_keys.extend(k);
                    if crate::packet::joined(vals.iter(), 0, false) > crate::packet::MAX {
                        *overflow = true;
                        return Ok(());
                    }
                    let part = crate::binfn::joined(vals.iter(), "");
                    let keys: Vec<Value> = order.iter().map(|(k, _)| eval(k, row, ctx)).collect::<Result<_, _>>()?;
                    // The part and its copy in the joined result (a DISTINCT key
                    // is charged by first_seen), and its sort keys.
                    charge.add(row_bytes(std::slice::from_ref(&part)) * 2 + 32 + row_bytes(&keys))?;
                    parts.push((keys, part));
                }
            }
        }
        Ok(())
    }

    /// One more value, not NULL (count, sum and avg not DISTINCT, min, max).
    /// One more value (not NULL).
    fn take(&mut self, v: &Value, at: u64, charge: &Charge) -> Result<(), String> {
        match self {
            AggState::Count { n, .. } => *n += 1,
            AggState::Sum { acc, float, n, held, .. } => {
                add_to(acc, float, n, v, charge)?;
                match (*held, acc.as_mut()) {
                    (Some(d), Some(Value::Dec(m, s))) if *s > d => (*m, *s) = (crate::value::rescale(*m, *s, d), d),
                    (Some(d), Some(a @ Value::Big(_))) if places_of(a) > d => *a = crate::value::with_places(a, d).unwrap_or(Value::Null),
                    _ => {}
                }
            }
            AggState::MinMax { best, at: from, max, mode } => {
                let better = if *max { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
                let o = best.as_ref().map(|b| crate::eval::compare_in(v, b, *mode));
                if o.map_or(true, |o| o == Some(better) || (at < *from && o == Some(std::cmp::Ordering::Equal))) {
                    (*best, *from) = (Some(v.clone()), at);
                }
            }
            AggState::Var { n, mean, m2, .. } => {
                let x = crate::eval::as_float(v).unwrap_or(0.0);
                *n += 1;
                let d = x - *mean;
                *mean += d / *n as f64;
                *m2 += d * (x - *mean);
            }
            AggState::Bits { op, bytes: Some((_, so_far)), .. } => {
                let Value::Bytes(b) = v else { return Err("not a binary string".into()) };
                *so_far = Some(match so_far.take() {
                    Some(a) => crate::funcs::bytewise(op, &a, b)?,
                    None => b.clone(),
                });
            }
            AggState::Bits { .. } if matches!(v, Value::Bytes(b) if b.len() > 8) => return Err("BIT_AND, BIT_OR and BIT_XOR of a computed binary string are not supported yet".into()),
            AggState::Bits { op, n, .. } => {
                let v = crate::funcs::bits(v).unwrap_or(0);
                *n = match *op {
                    "&" => *n & v,
                    "|" => *n | v,
                    _ => *n ^ v,
                };
            }
            AggState::Concat(_) | AggState::Json { .. } => {}
        }
        Ok(())
    }

    /// Add what another thread computed from other rows of the group.
    fn merge(&mut self, other: AggState, charge: &Charge) -> Result<(), String> {
        match (self, other) {
            (AggState::Count { n, distinct: Some(mine) }, AggState::Count { distinct: Some(theirs), .. }) => {
                mine.extend(*theirs);
                *n = mine.len() as u64;
            }
            (AggState::Count { n, .. }, AggState::Count { n: m, .. }) => *n += m,
            (AggState::Sum { acc, float, n, distinct: None, .. }, AggState::Sum { acc: a, float: f, n: m, distinct: None, .. }) => {
                if let Some(a) = a {
                    add_to(acc, float, n, &a, charge)?;
                    *n -= 1;
                }
                match (&mut *float, f) {
                    (Some(x), Some(y)) => x.merge(&y),
                    (None, y) => *float = y,
                    _ => {}
                }
                *n += m;
            }
            (AggState::MinMax { best, at, max, mode }, AggState::MinMax { best: Some(b), at: from, .. }) => {
                let better = if *max { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
                let o = best.as_ref().map(|a| crate::eval::compare_in(&b, a, *mode));
                if o.map_or(true, |o| o == Some(better) || (o == Some(std::cmp::Ordering::Equal) && from < *at)) {
                    (*best, *at) = (Some(b), from);
                }
            }
            (AggState::MinMax { .. }, AggState::MinMax { .. }) => {}
            (AggState::Var { n, mean, m2, .. }, AggState::Var { n: m, mean: mb, m2: m2b, .. }) => {
                if m > 0 {
                    let total = *n + m;
                    let d = mb - *mean;
                    *m2 += m2b + d * d * (*n as f64) * (m as f64) / total as f64;
                    *mean += d * m as f64 / total as f64;
                    *n = total;
                }
            }
            (AggState::Sum { acc, float, n, distinct: Some(mine), kept, .. }, AggState::Sum { distinct: Some(_), kept: theirs, .. }) => {
                for (k, v) in theirs {
                    if mine.insert(k.clone()) {
                        charge.add(k.len() * 2 + row_bytes(std::slice::from_ref(&v)) + 48)?;
                        add_to(acc, float, n, &v, charge)?;
                        kept.push((k, v));
                    }
                }
            }
            (AggState::Concat(c), AggState::Concat(o)) => {
                let Concat { overflow, parts, distinct, keys, modes, .. } = &mut **c;
                let Concat { overflow: other, parts: more, keys: more_keys, modes: by, .. } = *o;
                *overflow |= other;
                if *overflow { return Ok(()); }
                if modes.is_empty() {
                    *modes = by;
                }
                charge.add(more.iter().map(|(k, p)| row_bytes(k) + row_bytes(std::slice::from_ref(p)) * 2 + 32).sum())?;
                match distinct {
                    None => parts.extend(more),
                    Some(mine) => {
                        for (p, k) in more.into_iter().zip(more_keys) {
                            if mine.insert(k.clone()) {
                                parts.push(p);
                                keys.push(k);
                            }
                        }
                    }
                }
            }
            (this @ AggState::Bits { .. }, AggState::Bits { n, bytes, .. }) => match bytes {
                None => this.take(&Value::UInt(n), 0, charge)?,
                Some((_, Some(b))) => this.take(&Value::Bytes(b), 0, charge)?,
                Some(_) => {}
            },
            (AggState::Json { parts }, AggState::Json { parts: more }) => {
                charge.add(more.iter().map(|(k, v)| k.as_ref().map_or(0, |k| k.len()) + v.len() + 48).sum())?;
                parts.extend(more);
            }
            _ => return Err("these parts cannot be put together".into()),
        }
        Ok(())
    }

    fn finish(self, rows: &mut u64, ctx: &Ctx) -> Result<Value, String> {
        let what = match &self {
            AggState::Sum { avg: true, .. } => "avg",
            AggState::Var { root: true, .. } => "std",
            AggState::Var { .. } => "variance",
            _ => "sum",
        };
        match self.value(rows, ctx) {
            // (Answered as NULL, it would look like no rows.)
            Value::Float(f) if !f.is_finite() => Err(format!("DOUBLE value is out of range in '{}()'", what)),
            v => Ok(v),
        }
    }

    fn value(self, rows: &mut u64, ctx: &Ctx) -> Value {
        match self {
            AggState::Sum { acc, float: Some(mut f), n, avg, .. } => {
                if let Some(a) = acc {
                    f.add(a.as_f64().unwrap_or(0.0));
                }
                Value::Float(if avg { f.value() / n as f64 } else { f.value() })
            }
            AggState::Count { n, .. } => Value::Int(n as i64),
            AggState::Sum { acc: None, .. } => Value::Null,
            AggState::Sum { acc: Some(a), avg: false, .. } => match a {
                // SUM of integers is a DECIMAL in MySQL; keep whole numbers exact.
                Value::Int(i) => Value::Dec(i as i128, 0),
                Value::UInt(u) => Value::Dec(u as i128, 0),
                other => other,
            },
            AggState::Sum { acc: Some(a), n, avg: true, scale, .. } => {
                // The sum with the digits its type has: 1.5 of a DECIMAL(12,4)
                // is divided as 1.5000 (review: AVG(k * 2.33) lost its last
                // digits where the values had fewer than the type).
                let a = match (a, scale) {
                    (a @ (Value::Int(_) | Value::Dec(..) | Value::Big(_)), Some(d)) if d > places_of(&a) && d <= 30 => crate::value::with_places(&a, d).unwrap_or(a),
                    (a, _) => a,
                };
                arith("/", a, Value::Int(n as i64)).unwrap_or(Value::Null)
            }
            AggState::MinMax { best, .. } => best.unwrap_or(Value::Null),
            AggState::Var { n, m2, sample, root, .. } => {
                let div = if sample { n.saturating_sub(1) } else { n };
                if div == 0 {
                    Value::Null
                } else {
                    let var = m2 / div as f64;
                    // (Rounding may leave a little below 0; an overflow, which
                    // may be minus infinity, must stay one.)
                    let var = if var.is_finite() { var.max(0.0) } else { f64::NAN };
                    Value::Float(if root { var.sqrt() } else { var })
                }
            }
            AggState::Json { parts } => jsonfn::gathered(parts, ctx),
            AggState::Bits { op, bytes: Some((w, b)), .. } => Value::Bytes(b.unwrap_or_else(|| vec![if op == "&" { 255 } else { 0 }; w])),
            AggState::Bits { n, .. } => Value::UInt(n),
            AggState::Concat(c) if c.overflow => crate::packet::overflow(ctx, "group_concat"),
            AggState::Concat(c) => {
                let Concat { mut parts, desc, sep, modes, .. } = *c;
                if parts.is_empty() {
                    Value::Null
                } else {
                    // (Among numbers a NULL is a 0 here, as MySQL.)
                    for i in 0..desc.len() {
                        if parts.iter().any(|p| matches!(p.0[i], Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_))) {
                            parts.iter_mut().filter(|p| p.0[i].is_null()).for_each(|p| p.0[i] = Value::Int(0));
                        }
                    }
                    if !desc.is_empty() {
                        parts.sort_by(|a, b| {
                            for (i, d) in desc.iter().enumerate() {
                                // NULLs first ascending, as MySQL.
                                let o = match (a.0[i].is_null(), b.0[i].is_null()) {
                                    (true, true) => std::cmp::Ordering::Equal,
                                    (true, false) => std::cmp::Ordering::Less,
                                    (false, true) => std::cmp::Ordering::Greater,
                                    _ => crate::eval::compare_in(&a.0[i], &b.0[i], modes.get(i).copied().flatten()).unwrap_or(std::cmp::Ordering::Equal),
                                };
                                let o = if *d { o.reverse() } else { o };
                                if o != std::cmp::Ordering::Equal {
                                    return o;
                                }
                            }
                            std::cmp::Ordering::Equal
                        });
                    }
                    let vals = parts.iter().map(|(_, p)| p);
                    if crate::packet::joined(vals.clone(), sep.len(), false) > crate::packet::MAX {
                        return crate::packet::overflow(ctx, "group_concat");
                    }
                    cut(crate::binfn::joined(vals.clone(), &sep), vals, sep.len(), rows, ctx)
                }
            }
        }
    }
}

/// What group_concat_max_len leaves of a GROUP_CONCAT. `rows`: those put
/// together so far, of all groups (MySQL names the row it cut).
fn cut<'a>(v: Value, parts: impl Iterator<Item = &'a Value>, sep: usize, rows: &mut u64, ctx: &Ctx) -> Value {
    let max = if ctx.more.concat_max == 0 { crate::session::CONCAT_MAX } else { ctx.more.concat_max };
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    let len = match &v {
        Value::Text(t) => t.len(),
        Value::Bytes(b) => b.len(),
        _ => 0,
    };
    let before = *rows;
    let mut end = 0;
    for (i, p) in parts.enumerate() {
        end += if i > 0 { sep } else { 0 };
        end += match p {
            Value::Text(t) => t.len(),
            Value::Bytes(b) => b.len(),
            p => p.to_text().map_or(0, |t| t.len()),
        };
        *rows = before + i as u64 + 1;
        if end > max {
            break;
        }
    }
    if len <= max {
        return v;
    }
    ctx.more.warn(1260, format!("Row {} was cut by GROUP_CONCAT()", rows));
    match v {
        Value::Text(mut t) => {
            t.truncate((0..=max).rev().find(|&i| t.is_char_boundary(i)).unwrap_or(0));
            Value::Text(t)
        }
        Value::Bytes(mut b) => {
            b.truncate(max);
            Value::Bytes(b)
        }
        v => v,
    }
}

/// SUM's running total and count.
fn add_to(acc: &mut Option<Value>, float: &mut Option<crate::fsum::FSum>, n: &mut u64, v: &Value, charge: &Charge) -> Result<(), String> {
    *n += 1;
    let text;
    let v = match v {
        Value::Text(t) => {
            text = Value::Float(crate::eval::leading_number(t).as_f64().unwrap_or(0.0));
            &text
        }
        // (SUM of a VARBINARY 'a' alone was 'a'.)
        Value::Bytes(_) => {
            text = Value::Float(crate::eval::as_float(v).unwrap_or(0.0));
            &text
        }
        Value::Json(_) => {
            text = Value::Float(v.as_f64().unwrap_or(0.0));
            &text
        }
        other => other,
    };
    match (v, &mut *acc) {
        (Value::Float(x), _) => match float {
            Some(f) => {
                let had = f.extra();
                f.add(*x);
                if f.extra() > had {
                    charge.add(f.extra())?;
                }
            }
            None => {
                // (An infinity takes the big form at once.)
                let f = float.insert(crate::fsum::FSum::new(*x));
                if f.extra() > 0 {
                    charge.add(f.extra())?;
                }
            }
        },
        // (A sum of integers is a decimal: it does not overflow at 64 bits.)
        (Value::UInt(u), None) => *acc = Some(Value::Dec(i128::from(*u), 0)),
        (v, None) => *acc = Some(v.clone()),
        (Value::Int(b), Some(Value::Int(a))) if a.checked_add(*b).is_some() => *a += b,
        (v, Some(_)) => {
            let wide = |v: Value| match v {
                Value::Int(i) => Value::Dec(i128::from(i), 0),
                Value::UInt(u) => Value::Dec(u.into(), 0),
                v => v,
            };
            *acc = Some(arith("+", wide(acc.take().unwrap_or(Value::Null)), wide(v.clone()))?);
        }
    }
    Ok(())
}

/// The digits after the point.
fn places_of(v: &Value) -> u8 {
    match v {
        Value::Dec(_, s) => *s,
        Value::Big(n) => n.places(),
        _ => 0,
    }
}

// ---------- UPDATE / DELETE ----------

/// sql_safe_updates = 1 (1175).
pub const UNSAFE: &str = "You are using safe update mode and you tried to update a table without a WHERE that uses a KEY column. ";
const UNSAFE_JOINED: &str = "an UPDATE or DELETE of joined tables with sql_safe_updates = 1 is not supported yet";

/// The key along which UPDATE and DELETE find the first `limit` rows in the
/// order asked for, as SELECT does: what lies behind is not read, not locked
/// and in no conflict.
#[allow(clippy::too_many_arguments)]
fn ordered_write(src: &Source, conds: &[Expr], order_by: &[(Expr, bool)], limit: Option<u64>, sources: &Sources, usual: Option<&Plan>, rd: &dyn Reader, ctx: &mut Ctx) -> Option<(Plan, bool)> {
    let want = limit.filter(|_| !order_by.is_empty())?;
    let order: Vec<(usize, bool)> = order_by.iter().map(|(e, d)| match e {
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).map(|(_, c)| (c, *d)),
        _ => None,
    }).collect::<Option<_>>()?;
    let by_col = conditions(0, conds, sources, &vec![None], ctx);
    let given = conds.len() + src.policy.as_ref().map_or(0, |p| p.len());
    let found = ordered_plan(&src.def, &by_col, &order, given, want, usual, rd, &src.hints[1])?;
    // (Past rows that no arm of an OR finds.)
    if found.0.index.is_none() && found.0.score == (0, false, false) && anyof::sooner(src, conds, sources, want, rd, ctx) {
        return None;
    }
    Some(found)
}

/// Rows of one table matching a WHERE, in ORDER BY order, up to LIMIT.
fn matching(t: &TableRef, for_: policy::Use, filter: &Option<Expr>, order_by: &[(Expr, bool)], limit: Option<u64>, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Arc<TableDef>, Vec<(Vec<u8>, Vec<Value>)>), String> {
    let mut sources = resolve_sources(t, &[], cat, s)?;
    policy::narrow(&mut sources.list[0], for_, cat, s)?;
    ctx.modes = modes_for(&sources);
    let mut conds = Vec::new();
    if let Some(f) = filter {
        let full = |ctx: &mut Ctx| -> Result<Expr, String> {
            let f = about::answered(&with_session(f, s), &sources, cat, ctx, s)?;
            check_names(&f, &sources, "where clause")?;
            let f = valid::condition(f, &sources)?;
            let f = strict::temporal_texts(moments::condition(&f, &sources, cat, s), &sources, ctx);
            typed_for(&f, &sources, true, DateUse::WriteFilter)
        };
        if settled::whole_numbers(f, &sources) {
            settled::same(f, || full(ctx));
            conjuncts(f, &mut conds);
        } else {
            conjuncts(&full(ctx)?, &mut conds);
        }
    }
    nullor::heed(&sources, &conds, ctx);
    order_by.iter().try_for_each(|(e, _)| check_names(e, &sources, "order clause"))?;
    let order_by: &[(Expr, bool)] = &order_by.iter().map(|(e, d)| (as_json(as_members(by_number(e, &sources), &sources), &sources), *d)).collect::<Vec<_>>();
    let order_by = &order_by.iter().map(|(e, d)| (crate::zone::moment(e, cell_of(e, &sources).is_some_and(|(_, c)| sources[0].def.columns[c].stamp)), *d)).collect::<Vec<_>>();
    let def = crate::zone::without_seconds(&sources[0].def);
    if explain::on() {
        let plan = plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], rd, ctx);
        let ordered = ordered_write(&sources[0], &conds, order_by, limit, &sources, plan.as_ref(), rd, ctx);
        explain::written(&sources, &conds, order_by, ordered, rd, ctx)?;
        return Ok((def, Vec::new()));
    }
    let plan = plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], rd, ctx);
    let ordered = ordered_write(&sources[0], &conds, order_by, limit, &sources, plan.as_ref(), rd, ctx);
    let any = if plan.is_none() && ordered.is_none() { anyof::plan(&sources[0], 0, &conds, &sources, &vec![None], rd, ctx) } else { None };
    if s.safe_updates && limit.is_none() && plan.is_none() && !any.as_ref().is_some_and(|a| a.arms.len() == 1) {
        return Err(UNSAFE.into());
    }
    let mut out: Vec<(Vec<u8>, Vec<Value>, Vec<Value>)> = Vec::new();
    let mut err = None;
    // (In the order of a key: the first ones are all.)
    let early = order_by.is_empty() || ordered.is_some();
    let (pick, tested) = Pick::new(0, conds.iter(), &sources, ctx);
    let found = any.map(|a| a.find(&sources[0].def, rd, ctx)).transpose()?.flatten();
    let mut row: Row = vec![None];
    let (way, back) = ordered.map_or((plan, None), |(p, back)| (Some(p), limit.map(|n| (back, n))));
    scan_bound(&sources[0].def, way.as_ref(), found.as_ref(), back, Late::new(&sources, conds.get(tested), ctx), &pick, rd, &mut |pk, vals| {
        lend_to(&mut row[0], vals);
        let r = (|| -> Result<Option<Vec<Value>>, String> {
            for c in &conds[tested..] {
                if !truthy(&eval(c, &|q, n| lookup(&sources, &row, q, n), ctx)?) {
                    return Ok(None);
                }
            }
            Ok(Some(order_by.iter().map(|(e, _)| eval(e, &|q, n| lookup(&sources, &row, q, n), ctx)).collect::<Result<_, _>>()?))
        })();
        match r {
            Ok(Some(keys)) => {
                out.push((pk.to_vec(), crate::zone::mark(&sources[0].def, row[0].take().unwrap().into_own(), &[]), keys));
                Ok(!(early && limit.is_some_and(|l| out.len() as u64 >= l)))
            }
            Ok(None) => {
                take_back(&mut row[0], vals);
                Ok(true)
            }
            Err(e) => {
                err = Some(e);
                Ok(false)
            }
        }
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    if !order_by.is_empty() {
        let modes: Vec<_> = order_by.iter().map(|(e, _)| crate::eval::expr_mode(e, ctx)).collect();
        out.sort_by(|a, b| {
            for (i, (_, d)) in order_by.iter().enumerate() {
                let o = crate::eval::compare_in(&a.2[i], &b.2[i], modes[i]).unwrap_or_else(|| a.2[i].is_null().cmp(&b.2[i].is_null()).reverse());
                let o = if *d { o.reverse() } else { o };
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            std::cmp::Ordering::Equal
        });
    }
    let n = limit.map(|l| l as usize).unwrap_or(usize::MAX);
    Ok((def, out.into_iter().take(n).map(|(pk, v, _)| (pk, v)).collect()))
}

pub fn update(u: &Update, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let was = std::mem::replace(&mut ctx.writes, crate::eval::Writes::of(s, u.ignore));
    let r = update_here(u, cat, rd, ctx, s);
    ctx.writes = was;
    r
}

fn update_here(u: &Update, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    // Through a view: the same UPDATE of its table, its rows checked.
    if let Some((u, checks)) = crate::views::update_through(u, cat, s)? {
        ctx.more.through_views(s);
        return crate::checks::with_view_checks(cat, checks, || update(&u, cat, rd, ctx, s));
    }
    crate::views::refuse_write(std::iter::once(&u.table).chain(u.joins.iter().map(|j| &j.table)), "UPDATE", cat, s)?;
    let runner = subquery_runner(cat, rd, s);
    let marked;
    let u = if u.filter.as_ref().is_some_and(has_subquery) {
        marked = Update { filter: u.filter.as_ref().map(|e| mark_subqueries(e, cat, s)), ..u.clone() };
        &marked
    } else {
        u
    };
    crate::eval::with_subqueries(&runner, || update_inner(u, cat, rd, ctx, s))
}

fn update_inner(u: &Update, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut w = Rewrites { cat, rd, s, batch: Batch::default(), out: Outcome::default(), ai: Vec::new(), ignore: u.ignore, fires: None };
    if !u.joins.is_empty() || u.table.sub.is_some() {
        return update_joined(u, &mut w, ctx).map(|()| w.finish());
    }
    let (t, rows) = matching(&u.table, policy::Use::Update, &u.filter, &u.order_by, u.limit, cat, rd, ctx, s)?;
    let t = crate::zone::without_seconds(&policy::whole(cat, &t));
    let named = |q: &str| q.eq_ignore_ascii_case(binding(&u.table));
    let mut targets: Vec<(usize, Expr, Option<Origin>)> = Vec::new();
    let alone = one_source(&t);
    for (q, c, e) in &u.sets {
        let i = t.column(c).filter(|_| q.as_deref().is_none_or(named)).ok_or_else(|| unknown_column(q.as_deref(), c, "field list"))?;
        if u.table.alias.is_none() && settled::given(e, &t.columns[i], &alone) {
            settled::same(e, || {
                check_names(e, &alone, "field list")?;
                let e = subkinds::marked(&about::answered(&with_session(e, s), &alone, cat, ctx, s)?, &alone, cat, s);
                for_table(&into_kind(&e, &t.columns[i].kind, &alone), &t)
            });
            targets.push((i, e.clone(), None));
            continue;
        }
        if !matches!(e, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")) {
            let mut own = one_source(&t);
            own.list[0].binding = binding(&u.table).to_ascii_lowercase();
            check_names(e, &own, "field list")?;
        }
        if let Some(from) = plain_column(e, &one_source(&t)).filter(|o| o.kind != t.columns[i].kind || o.shown != t.columns[i].shown) {
            targets.push((i, e.clone(), Some(from)));
            continue;
        }
        let e = &about::answered(&with_session(e, s), &one_source(&t), cat, ctx, s)?;
        let e = subkinds::marked(e, &one_source(&t), cat, s);
        targets.push((i, for_table(&into_kind(&e, &t.columns[i].kind, &one_source(&t)), &t)?, None));
    }
    // (After the names: an unknown one is told first.)
    for ((_, _, e), (i, ..)) in u.sets.iter().zip(&targets) {
        settable(&t, *i, e)?;
    }
    let set: Vec<usize> = targets.iter().map(|(c, ..)| *c).collect();
    // (A row a CHECK refuses under IGNORE is not counted, as MySQL.)
    let mut unseen = 0;
    w.batch.collect_words(&t, cat, u.ignore);
    for (n, (old_pk, old)) in rows.into_iter().enumerate() {
        let n = n - unseen;
        let mut vals = old.clone();
        for (ci, e, from) in targets.iter().filter(|x| t.columns[x.0].generated.is_none()) {
            // Later assignments see earlier ones (MySQL's single-table rule).
            let look = |q: Option<&str>, n: &str| -> Option<Value> {
                if n.starts_with("@@") {
                    return system_variable(n);
                }
                if q.is_some_and(|q| !named(q)) {
                    return None;
                }
                t.column(n).map(|i| vals[i].clone())
            };
            let v = assigned(&t, *ci, (e, from.as_ref()), &look, ctx, s, At { row: n + 1, ignore: u.ignore, insert: false, single: false, mend: crate::fire::mends(&t, cat) })?;
            vals[*ci] = v;
        }
        ctx.writes.row = n + 1;
        let (affected, told) = (w.out.affected, ctx.more.told());
        w.row(&t, &set, &old_pk, old, vals, ctx)?;
        if w.ignore && w.out.affected == affected && ctx.more.told() > told && ctx.more.last_refused_by_check() {
            unseen += 1;
        }
    }
    Ok(w.finish())
}

/// May `e` be given to column `ci`? To a generated one only DEFAULT, which
/// leaves it as it is worked out.
pub(crate) fn settable(t: &TableDef, ci: usize, e: &Expr) -> Result<(), String> {
    if t.columns[ci].generated.is_none() {
        return Ok(());
    }
    let of = match e {
        Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT") => return Ok(()),
        Expr::Func(n, a) if n == about::DEFAULT => a.first(),
        _ => return Err(not_allowed(t, ci)),
    };
    // (DEFAULT(c) of another column is let through; a generated one has none.)
    match of {
        Some(Expr::Col(_, c)) if t.column(c).is_some_and(|c| t.columns[c].generated.is_some()) => Err(format!("Field '{}' doesn't have a default value", c)),
        _ => Ok(()),
    }
}

pub(crate) fn not_allowed(t: &TableDef, ci: usize) -> String {
    format!("The value specified for generated column '{}' in table '{}' is not allowed.", t.columns[ci].name, t.name.rsplit('.').next().unwrap_or(&t.name))
}

/// The digits a FLOAT(7,3) or DOUBLE(7,3) shows behind the point.
fn digits_shown(c: &ColDef) -> Sort {
    match c.shown.digits {
        Some((_, d)) if d < 31 && matches!(c.kind, Kind::Float { .. }) => Sort::Digits(d),
        _ => Sort::Unknown,
    }
}

/// The same of an expression that is a column.
pub(crate) fn column_digits(e: &Expr, sources: &Sources) -> Option<u8> {
    let Expr::Col(q, n) = e else { return None };
    let (s, c) = locate(sources, q.as_deref(), n).filter(|_| !n.starts_with('@'))?;
    match digits_shown(&sources[s].def.columns[c]) {
        Sort::Digits(d) => Some(d),
        _ => None,
    }
}

/// A FLOAT column, one with digits of its own (DOUBLE(7,3)) or a ZEROFILL, where a text is
/// wanted: as it is shown, not all that the number has.
fn as_shown(x: &mut Expr, sources: &Sources) {
    let Expr::Col(q, n) = &*x else { return };
    if n.starts_with('@') {
        return;
    }
    let Some(c) = locate(sources, q.as_deref(), n).map(|(s, c)| &sources[s].def.columns[c]) else { return };
    let digits = match digits_shown(c) {
        _ if c.shown.zeros > 0 => 31,
        Sort::Digits(d) => d,
        _ if matches!(c.kind, Kind::Float { single: true, .. }) => 31,
        _ => return,
    };
    let zeros = c.shown.zeros;
    *x = Expr::Func(crate::eval::SHOWN_TEXT.into(), vec![std::mem::replace(x, Expr::Star), Expr::Lit(Lit::Num(digits.to_string())), Expr::Lit(Lit::Num(zeros.to_string()))]);
}

/// The column that `e` is, and nothing else.
pub(crate) fn plain_column(e: &Expr, sources: &Sources) -> Option<Origin> {
    let Expr::Col(q, n) = e else { return None };
    if n.starts_with('@') || q.is_none() && n.eq_ignore_ascii_case("DEFAULT") {
        return None;
    }
    let (s, c) = locate(sources, q.as_deref(), n)?;
    Some(Origin::of(&sources[s].def.columns[c]))
}

/// The value `SET column = e` gives.
fn assigned(t: &TableDef, ci: usize, (e, from): (&Expr, Option<&Origin>), look: &dyn Fn(Option<&str>, &str) -> Option<Value>, ctx: &mut Ctx, s: &Session, at: At) -> Result<Value, String> {
    let v = match e {
        Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT") => {
            if !at.ignore && !s.lax {
                crate::exec::omitted_required(&t.columns[ci])?;
            }
            default_value(&t.columns[ci], ctx, s)?
        }
        // (A TIMESTAMP set to itself stays the moment it is.)
        Expr::Col(q, n) if t.columns[ci].stamp && crate::zone::named() && t.column(n) == Some(ci) && crate::zone::is_second(q.as_deref(), n, look) => {
            return Ok(look(q.as_deref(), n).filter(crate::zone::is_later).or_else(|| look(q.as_deref(), &crate::zone::second_of(n))).unwrap_or(Value::Null));
        }
        _ => eval(e, &look, ctx)?,
    };
    let v = match from {
        Some(from) => crate::recast::given(v, from, &t.columns[ci].kind, Way::of(s), &ctx.now).map_err(|e| crate::value::column_error(&t.columns[ci].name, e, at.row))?,
        None => v,
    };
    crate::adjust::written(v, &t.columns[ci], at, ctx, s)
}

/// The writes of an UPDATE, row by row.
struct Rewrites<'a> {
    cat: &'a Catalog,
    rd: &'a dyn Reader,
    s: &'a Session,
    batch: Batch,
    out: Outcome,
    /// Largest value given to an AUTO_INCREMENT column, by table id.
    ai: Vec<(u32, u64)>,
    ignore: bool,
    /// The triggers of the table (its id) last written to.
    fires: Option<(u32, Option<crate::fire::Fires>)>,
}

impl Rewrites<'_> {
    /// The row under `old_pk`, `old` when it was read, gets the columns
    /// `set` from `vals`.
    fn row(&mut self, t: &Arc<TableDef>, set: &[usize], old_pk: &[u8], mut old: Vec<Value>, mut vals: Vec<Value>, ctx: &mut Ctx) -> Result<(), String> {
        self.out.matched += 1;
        // This statement wrote it already: a cascade, or the same table
        // under another alias. Only what is set here changes.
        match self.batch.changes.get(&row_key(t, old_pk)) {
            None => {}
            Some(None) => {
                self.out.matched -= 1;
                return Ok(());
            }
            Some(Some(now)) => {
                old = row_decode(now, t.columns.len())?;
                let mut v = old.clone();
                set.iter().for_each(|&c| v[c] = std::mem::replace(&mut vals[c], Value::Null));
                vals = v;
            }
        }
        if !self.cat.triggers.is_empty() && self.fires.as_ref().is_none_or(|(id, _)| *id != t.id) {
            self.fires = Some((t.id, crate::fire::Fires::of(t, &[Event::Update], self.cat, self.s)?));
        }
        let (fires, row) = (self.fires.as_ref().and_then(|f| f.1.as_ref()), ctx.writes.row.max(1));
        let all;
        let set = match fires {
            None => set,
            Some(f) => {
                all = f.before_update(&old, &mut vals, set, (row, self.ignore, None), self.rd, &mut self.batch, ctx, self.s)?;
                &all
            }
        };
        let gate = policy::Gate::new(t, policy::Use::Updated, self.cat, self.s)?;
        let (cat, checked) = (self.cat, !self.s.no_fk_checks);
        let written = crate::adjust::attempt(self.ignore, self.rd, &mut self.batch, ctx, |rd, batch, ctx| {
            let keyed = checked && set.iter().any(|c| t.pk.iter().any(|p| p.col == *c));
            let asked = keyed.then(|| vals.clone());
            let written = rewrite_row(t, old_pk, &old, vals, set, &gate, rd, batch, ctx).map_err(|e| {
                // That others point at the row is told first, as in MySQL.
                let Some(vals) = asked.filter(|_| e.starts_with("Duplicate entry '")) else { return e };
                crate::fk::parent_changes(cat, t, &old, Some(&vals), rd, &mut Batch::default(), ctx, 0).err().unwrap_or(e)
            })?;
            if let Some(vals) = written.as_ref().filter(|_| checked) {
                // (Of the two errors MySQL tells that of the children first.)
                let parent = crate::fk::check_child(cat, t, vals, Some(&old), rd, batch);
                crate::fk::parent_changes(cat, t, &old, Some(vals), rd, batch, ctx, 0)?;
                parent?;
            }
            Ok(written)
        })?;
        let Some(written) = written else { return Ok(()) };
        if let Some(f) = fires {
            // (For a row that stays as it is too.)
            let mut new = written.clone().unwrap_or_else(|| old.clone());
            f.run(Event::Update, false, &mut Rows { old: Some(&old), new: Some(&mut new), set: Vec::new() }, row, self.rd, &mut self.batch, ctx)?;
        }
        let Some(vals) = written else { return Ok(()) };
        if let Some(i) = t.auto_inc_column().and_then(|ai| vals[ai].as_i128()).filter(|&i| i > 0) {
            match self.ai.iter_mut().find(|(id, _)| *id == t.id) {
                Some((_, max)) => *max = (*max).max(i as u64),
                None => self.ai.push((t.id, i as u64)),
            }
        }
        self.out.affected += 1;
        Ok(())
    }

    fn finish(mut self) -> (Batch, Outcome) {
        self.batch.finish_words();
        for (id, max) in self.ai {
            let key = catalog_autoinc_key(id);
            let cur = (Layered { base: self.rd, batch: &self.batch }).get(&key).map(|v| u64::from_le_bytes(v[..8].try_into().unwrap())).unwrap_or(0);
            if max > cur {
                self.batch.put(key, max.to_le_bytes().to_vec());
            }
        }
        self.out.note = Some(format!("Rows matched: {}  Changed: {}  Warnings: 0", self.out.matched, self.out.affected));
        (self.batch, self.out)
    }
}

// ---------- UPDATE / DELETE over several tables ----------

fn all_tables<'a>(table: &'a TableRef, joins: &'a [Join]) -> impl Iterator<Item = &'a TableRef> {
    std::iter::once(table).chain(joins.iter().map(|j| &j.table))
}

/// The table each assignment of an UPDATE names (None: named without one,
/// or by a name that two have).
fn set_table(u: &Update, q: Option<&str>) -> Result<Option<usize>, String> {
    let Some(q) = q else { return Ok(None) };
    let at = all_tables(&u.table, &u.joins).position(|t| binding(t).eq_ignore_ascii_case(q));
    if at.is_none() && all_tables(&u.table, &u.joins).any(|t| called(binding(t), q)) {
        return Ok(None);
    }
    at.map(Some).ok_or_else(|| unknown_column(Some(q), "*", "field list"))
}

/// The tables a DELETE over several takes rows from (two of one name in two
/// databases: only without aliases): an aliased one by its
/// alias only (as MySQL).
fn delete_tables(d: &Delete, database: &str) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for (db, n) in &d.targets {
        let two = db.is_none() && all_tables(&d.table, &d.joins).filter(|t| called(binding(t), n)).count() > 1;
        let is = |t: &TableRef| match db {
            // (Of two of that name the default database's.)
            None => called(binding(t), n) && (!two || t.sub.is_none() && t.name.eq_ignore_ascii_case(n) && t.db.as_deref().unwrap_or(database) == database),
            Some(db) => t.alias.as_ref().is_none_or(|a| shown(a).eq_ignore_ascii_case(&t.name)) && t.name.eq_ignore_ascii_case(n) && t.db.as_deref().unwrap_or(database).eq_ignore_ascii_case(db),
        };
        if two && all_tables(&d.table, &d.joins).any(|t| called(binding(t), n) && !t.name.eq_ignore_ascii_case(n)) {
            return Err(format!("Not unique table/alias: '{}'", n));
        }
        let at = all_tables(&d.table, &d.joins).position(is).ok_or_else(|| format!("Unknown table '{}' in MULTI DELETE", n))?;
        if out.contains(&at) {
            return Err(format!("Not unique table/alias: '{}'", n));
        }
        out.push(at);
    }
    Ok(out)
}

/// The tables an UPDATE writes, for its privileges: every table joined if a
/// column is named without one.
pub fn tables_updated(u: &Update) -> Vec<&TableRef> {
    let all: Vec<&TableRef> = all_tables(&u.table, &u.joins).collect();
    let mut out: Vec<usize> = Vec::new();
    for (q, _, _) in &u.sets {
        match set_table(u, q.as_deref()) {
            Ok(Some(i)) => out.push(i),
            _ => out.extend(0..all.len()),
        }
    }
    out.sort_unstable();
    out.dedup();
    out.into_iter().map(|i| all[i]).filter(|t| t.sub.is_none()).collect()
}

/// The tables a DELETE takes rows from, for its privileges.
pub fn tables_deleted<'a>(d: &'a Delete, database: &str) -> Vec<&'a TableRef> {
    let all: Vec<&TableRef> = all_tables(&d.table, &d.joins).collect();
    let of = if d.targets.is_empty() { vec![0] } else { delete_tables(d, database).unwrap_or_else(|_| (0..all.len()).collect()) };
    of.into_iter().map(|i| all[i]).filter(|t| t.sub.is_none()).collect()
}

/// The tables a joined UPDATE or DELETE reads, in subqueries of its FROM too.
pub fn tables_joined<'a>(table: &'a TableRef, joins: &'a [Join]) -> Vec<&'a TableRef> {
    let mut out = Vec::new();
    for t in all_tables(table, joins) {
        match &t.sub {
            Some(s) => tables_of_select(s, &mut out),
            None => out.push(t),
        }
    }
    joins.iter().flat_map(|j| j.ons()).for_each(|e| tables_of_expr(e, &mut out));
    out
}

/// Run `then` with a join's derived tables built.
fn with_derived<T>(table: &TableRef, joins: &[Join], cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, then: &mut dyn FnMut(&TableRef, &[Join], &Catalog, &dyn Reader, &mut Ctx) -> Result<T, String>) -> Result<T, String> {
    if all_tables(table, joins).all(|t| t.sub.is_none()) {
        return then(table, joins, cat, rd, ctx);
    }
    let head = Select { distinct: false, items: Vec::new(), from: Some(table.clone()), joins: joins.to_vec(), filter: None, group_by: Vec::new(), having: None, order_by: Vec::new(), limit: None, offset: 0, union: Vec::new(), lock: None, lock_of: Vec::new(), calc: false, table: None };
    let (head, ov) = derive(&head, cat, rd, ctx, s)?;
    then(head.from.as_ref().unwrap(), &head.joins, &ov.cat, &ov, ctx)
}

/// The joined tables and the WHERE of a write over them.
fn open_join(table: &TableRef, joins: &[Join], filter: &Option<Expr>, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<(Sources, Vec<Expr>), String> {
    let mut sources = resolve_sources(table, joins, cat, s)?;
    ctx.modes = modes_for(&sources);
    about::ons(&mut sources, cat, ctx, s)?;
    for on in joins.iter().flat_map(|j| j.ons()) {
        valid::decimals(on, &sources)?;
    }
    typed_ons(&mut sources, cat, s)?;
    for x in sources.iter().flat_map(|x| x.on.iter().chain(x.groups.iter().filter_map(|g| g.on.as_ref()))) {
        check_names(x, &sources, "on clause")?;
    }
    arms::widened_ons(&mut sources, ctx);
    let mut conds = Vec::new();
    if let Some(f) = filter {
        let f = about::answered(&with_session(f, s), &sources, cat, ctx, s)?;
        let f = valid::condition(f, &sources)?;
        let f = strict::temporal_texts(moments::condition(&f, &sources, cat, s), &sources, ctx);
        let f = typed_for(&f, &sources, true, DateUse::WriteFilter)?;
        check_names(&f, &sources, "where clause")?;
        conjuncts(arms::widened(&f, &sources, ctx).as_ref().unwrap_or(&f), &mut conds);
    }
    nullor::heed(&sources, &conds, ctx);
    Ok((sources, conds))
}

/// The primary key of a row that was read.
fn read_key(t: &TableDef, row: &[Value]) -> Vec<u8> {
    if crate::zone::named() && crate::zone::has_stamp(t) { pk_bytes(t, &crate::zone::mark(t, row.to_vec(), &[])) } else { pk_bytes(t, row) }
}

fn updatable(src: &Source, verb: &str) -> Result<(), String> {
    if src.db == DERIVED_DB || src.db == "information_schema" {
        return Err(format!("The target table {} of the {} is not updatable", src.short, verb));
    }
    Ok(())
}

/// The rows of one table that a joined write found: each once, however many
/// combinations it is in.
struct Found {
    si: usize,
    set: Vec<usize>,
    at: HashMap<Vec<u8>, usize>,
    /// Key, the row as read, and as it will be.
    rows: Vec<(Vec<u8>, Vec<Value>, Vec<Value>)>,
}

/// `UPDATE a JOIN b ON ... SET a.x = b.y`: all rows are found first, then
/// written. A row takes its values from the first combination it is in.
/// MySQL leaves the order of the assignments open; here, as it mostly does,
/// they go table by table in the order of the join, and see those before.
fn update_joined(u: &Update, w: &mut Rewrites, ctx: &mut Ctx) -> Result<(), String> {
    let (cat, rd, s) = (w.cat, w.rd, w.s);
    if s.safe_updates {
        return Err(UNSAFE_JOINED.into());
    }
    let charge = Charge::default();
    let (sources, found) = with_derived(&u.table, &u.joins, cat, rd, ctx, s, &mut |table, joins, cat, rd, ctx| {
        let (mut sources, conds) = open_join(table, joins, &u.filter, cat, ctx, s)?;
        let mut sets: Vec<(usize, usize, Expr, Option<Origin>)> = Vec::new();
        for (q, c, e) in &u.sets {
            let q = q.as_deref();
            let si = match set_table(u, q).map_err(|_| unknown_column(q, c, "field list"))? {
                Some(si) => si,
                None if ambiguous(&sources, q, c) => return Err(format!("Column '{}' in field list is ambiguous", told(q, c))),
                None => locate(&sources, q, c).ok_or_else(|| unknown_column(q, c, "field list"))?.0,
            };
            updatable(&sources[si], "UPDATE")?;
            let t = &sources[si].def;
            let ci = t.column(c).ok_or_else(|| unknown_column(q, c, "field list"))?;
            settable(t, ci, e)?;
            if let Some(from) = plain_column(e, &sources).filter(|o| o.kind != t.columns[ci].kind || o.shown != t.columns[ci].shown) {
                check_names(e, &sources, "field list")?;
                sets.push((si, ci, e.clone(), Some(from)));
                continue;
            }
            let e = into_kind(&about::answered(&with_session(e, s), &sources, w.cat, ctx, s)?, &t.columns[ci].kind, &sources);
            if !matches!(&e, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")) {
                check_names(&e, &sources, "field list")?;
            }
            let e = to_write(&subkinds::marked(&e, &sources, w.cat, s), &sources)?;
            sets.push((si, ci, e, None));
        }
        sets.sort_by_key(|x| x.0);
        for (si, ..) in &sets {
            policy::narrow(&mut sources.list[*si], policy::Use::Update, cat, s)?;
        }
        let mut found: Vec<Found> = Vec::new();
        for (si, ci, ..) in &sets {
            match found.last_mut().filter(|f| f.si == *si) {
                Some(f) => f.set.push(*ci),
                None => found.push(Found { si: *si, set: vec![*ci], at: HashMap::new(), rows: Vec::new() }),
            }
        }
        // One name moving a row away under the other would lose the other's
        // assignment (review of 80e1ed8): refused, as in MySQL.
        for (i, a) in found.iter().enumerate() {
            for b in &found[i + 1..] {
                let (x, y) = (&sources[a.si], &sources[b.si]);
                if x.def.name == y.def.name && a.set.iter().chain(&b.set).any(|c| x.def.pk.iter().any(|p| p.col == *c)) {
                    return Err(format!("Primary key/partition key update is not allowed since the table is updated both as '{}' and '{}'", shown(&x.binding), shown(&y.binding)));
                }
            }
        }
        let mut c2 = ctx.clone();
        let mut n = 0;
        join_rows(&sources, &conds, true, rd, ctx, &mut |row| {
            n += 1;
            // The row to write, by table: its key if it is new here.
            let mut fresh: Vec<Option<Vec<u8>>> = Vec::with_capacity(found.len());
            let mut work: Option<Row> = None;
            for f in &found {
                let pk = row[f.si].as_ref().map(|r| read_key(&sources[f.si].def, r));
                fresh.push(pk.filter(|pk| match f.at.get(pk) {
                    // (The first table's row is read as changed from then on,
                    // the others' as they were: what MySQL does.)
                    Some(&i) => {
                        if f.si == 0 {
                            work.get_or_insert_with(|| row.clone())[0] = Some(f.rows[i].2.clone().into());
                        }
                        false
                    }
                    None => true,
                }));
            }
            if fresh.iter().all(|f| f.is_none()) {
                return Ok(true);
            }
            let mut work = work.unwrap_or_else(|| row.clone());
            for (si, ci, e, from) in sets.iter().filter(|x| sources[x.0].def.columns[x.1].generated.is_none()) {
                if found.iter().zip(&fresh).any(|(f, new)| f.si == *si && new.is_some()) {
                    let v = assigned(&sources[*si].def, *ci, (e, from.as_ref()), &|q, n| lookup(&sources, &work, q, n), &mut c2, s, At { row: n, ignore: u.ignore, insert: false, single: false, mend: crate::fire::mends(&sources[*si].def, cat) })?;
                    let r = work[*si].as_mut().unwrap().own();
                    r[*ci] = v;
                    if let Some((_, h)) = crate::zone::seconds_in(&sources[*si].def).iter().find(|(c, _)| c == ci) {
                        r[*h] = Value::Null;
                    }
                }
            }
            for (f, pk) in found.iter_mut().zip(fresh) {
                let (Some(pk), Some(old), Some(new)) = (pk, &row[f.si], work[f.si].take()) else { continue };
                charge.add(row_bytes(old) + row_bytes(&new) + 2 * pk.len() + 96)?;
                f.at.insert(pk.clone(), f.rows.len());
                f.rows.push((pk, old.to_vec(), new.into_own()));
            }
            Ok(true)
        })?;
        *ctx = c2;
        Ok((sources, found))
    })?;
    for f in found {
        let read = &sources[f.si].def;
        let def = crate::zone::without_seconds(&policy::whole(cat, read));
        for (pk, old, new) in f.rows {
            let (old, new) = (crate::zone::mark(read, old, &[]), crate::zone::mark(read, new, &f.set));
            w.row(&def, &f.set, &pk, old, new, ctx)?;
        }
    }
    Ok(())
}

/// `DELETE a, b FROM a JOIN b ON ...`: all rows are found first, then they
/// go, those of a child table before those of its parent.
fn delete_joined(d: &Delete, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    if s.safe_updates {
        return Err(UNSAFE_JOINED.into());
    }
    let charge = Charge::default();
    let of = delete_tables(d, &s.database)?;
    let (sources, mut found) = with_derived(&d.table, &d.joins, cat, rd, ctx, s, &mut |table, joins, cat, rd, ctx| {
        let (mut sources, conds) = open_join(table, joins, &d.filter, cat, ctx, s)?;
        let mut found = Vec::new();
        for &si in &of {
            updatable(&sources[si], "DELETE")?;
            policy::narrow(&mut sources.list[si], policy::Use::Delete, cat, s)?;
            found.push(Found { si, set: Vec::new(), at: HashMap::new(), rows: Vec::new() });
        }
        join_rows(&sources, &conds, true, rd, ctx, &mut |row| {
            for f in &mut found {
                let Some(r) = &row[f.si] else { continue };
                let pk = read_key(&sources[f.si].def, r);
                if !f.at.contains_key(&pk) {
                    charge.add(row_bytes(r) + 2 * pk.len() + 96)?;
                    f.at.insert(pk.clone(), f.rows.len());
                    f.rows.push((pk, r.to_vec(), Vec::new()));
                }
            }
            Ok(true)
        })?;
        Ok((sources, found))
    })?;
    let whole: HashMap<usize, Arc<TableDef>> = found.iter().map(|f| (f.si, crate::zone::without_seconds(&policy::whole(cat, &sources[f.si].def)))).collect();
    let mut batch = Batch::default();
    let mut out = Outcome::default();
    while !found.is_empty() {
        // (With IGNORE the order shows: MySQL takes the tables as they are
        // joined, so the rows of a parent stay.)
        let is_parent = |f: &Found| {
            if d.ignore {
                return found.iter().any(|o| o.si < f.si);
            }
            let children = crate::fk::children(cat, &whole[&f.si]);
            found.iter().any(|o| o.si != f.si && children.contains(&whole[&o.si].id))
        };
        let next = found.iter().position(|f| !is_parent(f)).unwrap_or(0);
        let f = found.remove(next);
        let read = &sources[f.si].def;
        let fires = if cat.triggers.is_empty() { None } else { crate::fire::Fires::of(&whole[&f.si], &[Event::Delete], cat, s)? };
        for (pk, vals, _) in f.rows {
            let vals = crate::zone::mark(read, vals, &[]);
            out.affected += delete_row(cat, &whole[&f.si], fires.as_ref(), &pk, &vals, rd, &mut batch, ctx, s, d.ignore)?;
        }
    }
    Ok((batch, out))
}

/// Is this a read of a few rows by unique keys, of one table, or of nadb's
/// own small tables?
pub fn is_point_read(sel: &Select, cat: &Catalog, s: &Session) -> bool {
    let cat = &*policy::planning(cat, s);
    if crate::views::named(sel, cat, s) {
        return crate::views::expand(sel, cat, s).is_ok_and(|e| is_point_read(&e, cat, s));
    }
    let Some(from) = &sel.from else { return true };
    let everything = Expr::Lit(Lit::Bool(true));
    let f = sel.filter.as_ref().unwrap_or(&everything);
    if !sel.joins.is_empty() || !sel.union.is_empty() || from.sub.is_some() || uses_subquery(sel) || waits(sel) {
        return false;
    }
    let Ok(sources) = resolve_sources(from, &[], cat, s) else { return true };
    if sources[0].db == "nadb_system" {
        return true;
    }
    let Ok(f) = typed(&with_session(f, s), &sources, true) else { return true };
    few_keys(&f, &sources)
}

/// Does it call SLEEP or BENCHMARK?
pub fn waits(sel: &Select) -> bool {
    let mut any = false;
    let items = sel.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
    items.chain(&sel.filter).chain(&sel.group_by).chain(&sel.having).chain(sel.order_by.iter().map(|(e, _)| e)).for_each(|e| walk(e, &mut |x| any |= matches!(x, Expr::Func(n, _) if n == "sleep" || n == "benchmark")));
    any
}

/// Does the condition name a few unique keys of the one source?
fn few_keys(f: &Expr, sources: &Sources) -> bool {
    let mut conds = Vec::new();
    conjuncts(f, &mut conds);
    let mut ctx = Ctx::looking(modes_for(sources));
    plan_for(&sources[0], 0, &conds, sources, &vec![None], &mut ctx).is_some_and(|p| p.score.2 && p.ranges.len() <= 64)
}

/// A write, or a read that locks, of one table and nothing else: how much it
/// reads is not known. What waits (SLEEP) is none, nor what is long to plan
/// and to check on each row (anyof.rs): it is not for the event loop.
pub fn is_plain_write(st: &Stmt, cat: &Catalog, s: &Session) -> bool {
    let filter = match st {
        Stmt::Select(sel) => &sel.filter,
        Stmt::Update(u) => &u.filter,
        Stmt::Delete(d) => &d.filter,
        _ => &None,
    };
    if filter.as_ref().is_some_and(anyof::long) {
        return false;
    }
    let (table, exprs) = match st {
        Stmt::Select(sel) => {
            let Some(from) = &sel.from else { return false };
            return sel.joins.is_empty() && sel.union.is_empty() && from.sub.is_none() && !uses_subquery(sel) && !waits(sel) && !crate::views::named(sel, cat, s);
        }
        Stmt::Update(u) if u.joins.is_empty() => (&u.table, u.sets.iter().map(|x| &x.2).chain(&u.filter).collect::<Vec<_>>()),
        Stmt::Delete(d) if d.targets.is_empty() => (&d.table, d.filter.iter().collect()),
        _ => return false,
    };
    let cat = &*policy::planning(cat, s);
    let mut other = table.sub.is_some();
    exprs.into_iter().for_each(|e| walk(e, &mut |x| other |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)) || matches!(x, Expr::Func(n, _) if n == "sleep" || n == "benchmark")));
    !other && resolve_sources(table, &[], cat, s).is_ok_and(|t| crate::fk::children(cat, &policy::whole(cat, &t[0].def)).is_empty())
}

/// Does this write find its rows by a few unique keys, with nothing else to
/// read? (The others take their time on a thread of their own.)
pub fn is_point_write(st: &Stmt, cat: &Catalog, s: &Session) -> bool {
    let cat = &*policy::planning(cat, s);
    if let Stmt::Select(sel) = st {
        return is_point_read(sel, cat, s);
    }
    let (table, filter, exprs) = match st {
        Stmt::Update(u) if u.joins.is_empty() => (&u.table, &u.filter, u.sets.iter().map(|x| &x.2).collect()),
        Stmt::Delete(d) if d.targets.is_empty() => (&d.table, &d.filter, Vec::new()),
        _ => return false,
    };
    let Some(f) = filter.as_ref().filter(|_| table.sub.is_none()) else { return false };
    let mut sub = false;
    exprs.into_iter().chain([f]).for_each(|e| walk(e, &mut |x| sub |= matches!(x, Expr::Subquery(_) | Expr::Exists(_))));
    let Ok(sources) = resolve_sources(table, &[], cat, s) else { return true };
    if sub || !crate::fk::children(cat, &policy::whole(cat, &sources[0].def)).is_empty() {
        return false;
    }
    if settled::by_id(&sources[0], 0, std::slice::from_ref(f), &sources).is_some() {
        if crate::template::checking() {
            assert!(typed(&with_session(f, s), &sources, true).is_ok_and(|f| few_keys(&f, &sources)), "settled: {f:?} is not a few keys");
        }
        return true;
    }
    // (An error in it is found, and told, when it runs.)
    let Ok(f) = typed(&with_session(f, s), &sources, true) else { return true };
    few_keys(&f, &sources)
}

/// Replace one row (`old`, under `old_pk`) by `vals` after an assignment to
/// the columns `set`: generated and ON UPDATE columns follow, NOT NULL and
/// key checks run, the old index entries go and the new ones come. None if
/// nothing changed (nothing is written then). Used by UPDATE and by
/// INSERT ... ON DUPLICATE KEY UPDATE.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rewrite_row(t: &TableDef, old_pk: &[u8], old: &[Value], mut vals: Vec<Value>, set: &[usize], gate: &policy::Gate, rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx) -> Result<Option<Vec<Value>>, String> {
    // (MySQL works the VIRTUAL values of the row it read out first, their
    // warnings with them; P389.)
    // (Not the hidden column of a key on an expression.)
    for c in t.columns.iter().filter(|c| !c.name.starts_with(crate::catalog::HIDDEN_EXPR)) {
        if let Some((e, false)) = &c.generated {
            crate::query::generate(e, c, t, old, (ctx.writes.row.max(1), ctx.writes), ctx)?;
        }
    }
    for (ci, c) in t.columns.iter().enumerate() {
        if let Some((e, _)) = &c.generated {
            vals[ci] = crate::query::generate(e, c, t, &vals, (ctx.writes.row.max(1), ctx.writes), ctx)?;
        }
    }
    let changed = vals.iter().zip(old).any(|(a, b)| row_encode(std::slice::from_ref(a)) != row_encode(std::slice::from_ref(b)));
    if !changed {
        return Ok(None);
    }
    // ON UPDATE CURRENT_TIMESTAMP columns not set explicitly.
    for (ci, c) in t.columns.iter().enumerate() {
        if c.on_update_now && !set.contains(&ci) {
            vals[ci] = Value::Text(ctx.now.clone()).coerce(&c.kind)?;
            if c.stamp {
                vals[ci] = crate::zone::present(std::mem::replace(&mut vals[ci], Value::Null));
            }
        }
    }
    for (ci, c) in t.columns.iter().enumerate() {
        if !c.nullable && vals[ci].is_null() {
            return Err(format!("Column '{}' cannot be null", c.name));
        }
    }
    crate::checks::check_row(t, &vals, ctx)?;
    gate.new_row(&vals)?; // (before a duplicate is told of)
    let new_pk = pk_bytes(t, &vals);
    let new_rk = row_key(t, &new_pk);
    let old_rk = row_key(t, old_pk);
    // Old entries out, then check the new keys, then write.
    crate::exec::remove_before_update(t, &old_rk, rd, batch, &vals, &new_pk)?;
    let l = Layered { base: rd, batch };
    if new_pk != old_pk && l.get(&new_rk).is_some() {
        return Err(crate::exec::duplicate(t, None, &vals));
    }
    let entries: Vec<(Vec<u8>, Vec<u8>, bool, usize)> = t
        .indexes
        .iter()
        .enumerate()
        .filter(|(_, ix)| !ix.fulltext)
        .map(|(i, ix)| {
            let (k, v, u) = index_entry(t, ix, &vals, &new_pk);
            (k, v, u, i)
        })
        .collect();
    if let Some((_, _, _, i)) = entries.iter().find(|(k, _, u, _)| *u && l.get(k).is_some()) {
        return Err(crate::exec::duplicate(t, Some(&t.indexes[*i]), &vals));
    }
    batch.put(new_rk, row_encode(&vals));
    for (k, v, _, _) in entries {
        batch.put(k, v);
    }
    Ok(Some(vals))
}

pub fn delete(d: &Delete, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    if let Some(d) = crate::views::delete_through(d, cat, s)? {
        ctx.more.through_views(s);
        return delete(&d, cat, rd, ctx, s);
    }
    crate::views::refuse_write(std::iter::once(&d.table).chain(d.joins.iter().map(|j| &j.table)), "DELETE", cat, s)?;
    let runner = subquery_runner(cat, rd, s);
    let marked;
    let d = if d.filter.as_ref().is_some_and(has_subquery) {
        marked = Delete { filter: d.filter.as_ref().map(|e| mark_subqueries(e, cat, s)), ..d.clone() };
        &marked
    } else {
        d
    };
    crate::eval::with_subqueries(&runner, || delete_inner(d, cat, rd, ctx, s))
}

/// Delete one row unless it is gone already (a cascade from an earlier row
/// of this statement); how many went.
#[allow(clippy::too_many_arguments)]
fn delete_row(cat: &Catalog, t: &TableDef, fires: Option<&crate::fire::Fires>, pk: &[u8], vals: &[Value], rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx, s: &Session, ignore: bool) -> Result<u64, String> {
    let rk = row_key(t, pk);
    if (Layered { base: rd, batch }).get(&rk).is_none() {
        return Ok(0);
    }
    // (A cascade that a trigger set off for an earlier row may have changed it.)
    let now = match batch.changes.get(&rk) {
        Some(Some(b)) if fires.is_some() => Some(row_decode(b, t.columns.len())?),
        _ => None,
    };
    let vals = now.as_deref().unwrap_or(vals);
    let mut seen = Rows { old: Some(vals), new: None, set: Vec::new() };
    if let Some(f) = fires {
        f.run(Event::Delete, true, &mut seen, 1, rd, batch, ctx)?;
    }
    let gone = crate::adjust::attempt(ignore, rd, batch, ctx, |rd, batch, ctx| {
        if !s.no_fk_checks {
            crate::fk::parent_changes(cat, t, vals, None, rd, batch, ctx, 0)?;
        }
        remove_row(t, &rk, rd, batch)
    })?;
    if let Some(f) = fires.filter(|_| gone.is_some()) {
        f.run(Event::Delete, false, &mut seen, 1, rd, batch, ctx)?;
    }
    Ok(gone.is_some() as u64)
}

fn delete_inner(d: &Delete, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    if !d.targets.is_empty() {
        return delete_joined(d, cat, rd, ctx, s);
    }
    let (t, rows) = matching(&d.table, policy::Use::Delete, &d.filter, &d.order_by, d.limit, cat, rd, ctx, s)?;
    let t = crate::zone::without_seconds(&policy::whole(cat, &t));
    let mut batch = Batch::default();
    let mut out = Outcome::default();
    let fires = if cat.triggers.is_empty() { None } else { crate::fire::Fires::of(&t, &[Event::Delete], cat, s)? };
    batch.collect_words(&t, cat, d.ignore);
    for (pk, vals) in rows {
        out.affected += delete_row(cat, &t, fires.as_ref(), &pk, &vals, rd, &mut batch, ctx, s, d.ignore)?;
    }
    batch.finish_words();
    Ok((batch, out))
}

// ---------- SHOW ----------

fn text(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

pub(crate) fn simple(names: &[&str], rows: Vec<Vec<Value>>) -> ResultSet {
    ResultSet { columns: names.iter().map(|n| Column::computed(n.to_string())).collect(), rows, charge: None, found: None, flags: Vec::new() }
}

/// These columns are unsigned integers.
fn counts(mut r: ResultSet, names: &[&str]) -> ResultSet {
    r.columns.iter_mut().filter(|c| names.contains(&c.name.as_str())).for_each(|c| c.whole = Some(true));
    r
}

pub(crate) fn like_match(pat: &Option<String>, name: &str) -> bool {
    let Some(p) = pat else { return true };
    let e = Expr::Like { e: Box::new(Expr::Lit(Lit::Str(name.into()))), pat: Box::new(Expr::Lit(Lit::Str(p.clone()))), not: false };
    eval(&e, &|_, _| None, &mut Ctx::default()).map(|v| truthy(&v)).unwrap_or(false)
}

/// The table that a SHOW ... WHERE names as the one it reads.
fn answers(show: &Show) -> Option<&'static str> {
    Some(match show {
        Show::Databases => "SCHEMATA",
        Show::Tables { .. } => "TABLES",
        Show::Triggers { .. } => "TRIGGERS",
        Show::Procedures { .. } => "PROCEDURE STATUS",
        Show::Functions { .. } => "FUNCTION STATUS",
        Show::Events { .. } => "EVENTS",
        Show::Columns { .. } => "COLUMNS",
        Show::Index(_) => "SHOW_STATISTICS",
        Show::Variables { global: true, .. } => "global_variables",
        Show::Variables { .. } => "session_variables",
        _ => return None,
    })
}

pub fn show_stmt(sh: &Show, cat: &Catalog, rd: &dyn Reader, s: &Session) -> Result<ResultSet, String> {
    show_with_context(sh, cat, rd, s, &mut Ctx::default())
}

/// SHOW WHERE is an expression too. Keep the request's stop and deadline.
pub fn show_with_context(sh: &Show, cat: &Catalog, rd: &dyn Reader, s: &Session, ctx: &mut Ctx) -> Result<ResultSet, String> {
    // (That it may ask was checked: access.rs. What is listed is what it may see.)
    let sees = |full: &str| s.access.as_ref().is_none_or(|a| full.split_once('.').is_some_and(|(d, t)| a.sees(d, t)));
    let rights = |t: &TableDef, c: &str| match (&s.access, t.name.split_once('.')) {
        _ if t.temporary => crate::acl::COLUMN_PRIVS.map(str::to_ascii_lowercase).join(","),
        (Some(a), Some((d, n))) => a.on_column(d, n, c),
        _ => crate::infoschema::ALL.into(),
    };
    let table_of = |t: &TableRef| -> Result<Arc<TableDef>, String> {
        let db = t.db.clone().unwrap_or_else(|| s.database.clone());
        let full = format!("{}.{}", db, t.name);
        cat.get(&full).cloned().or_else(|| cat.views.get(&full).map(|v| v.def.clone())).ok_or_else(|| if crate::infoschema::is_info_schema(&db) {
            "SHOW and DESCRIBE of a table of information_schema are not supported yet".into()
        } else if s.access.as_ref().is_some_and(|a| !a.sees_db(&db)) {
            // (Whether the database is there is not for this account.)
            format!("table {} does not exist", full)
        } else {
            cat.missing(&full)
        })
    };
    Ok(match sh {
        Show::CreateDatabase { name, if_not_exists } => {
            if !cat.database_exists(name) {
                return Err(format!("Unknown database '{}'", name));
            }
            let not = if *if_not_exists { "/*!32312 IF NOT EXISTS*/ " } else { "" };
            let db = cat.database(name);
            let cs = db.charset();
            let co = if cs == "utf8mb4" || db.collation != crate::catalog::default_collation(cs) { format!(" COLLATE {}", db.collation) } else { String::new() };
            let flag = if db.encrypted { "Y" } else { "N" };
            let sql = format!("CREATE DATABASE {}`{}` /*!40100 DEFAULT CHARACTER SET {}{} */ /*!80016 DEFAULT ENCRYPTION='{}' */", not, name.replace('`', "``"), cs, co, flag);
            simple(&["Database", "Create Database"], vec![vec![text(name.clone()), text(sql)]])
        }
        Show::Databases => {
            let dbs = cat.visible_databases(s.access.as_deref());
            simple(&["Database"], dbs.into_iter().map(|d| vec![text(d)]).collect())
        }
        Show::Tables { db, like, full } => {
            let cat = &*crate::temporary::without(cat);
            let db = db.clone().unwrap_or_else(|| s.database.clone());
            let head = format!("Tables_in_{}{}", db, like.as_ref().map(|l| format!(" ({})", l)).unwrap_or_default());
            let mut names: Vec<String> = cat.tables.keys().chain(cat.views.keys()).filter(|k| sees(k)).filter_map(|k| k.strip_prefix(&format!("{}.", db)).map(String::from)).filter(|n| like_match(like, n)).collect();
            names.sort();
            if *full {
                let kind = |n: &str| text(if cat.views.contains_key(&format!("{}.{}", db, n)) { "VIEW" } else { "BASE TABLE" });
                ResultSet { columns: vec![Column::computed(head), Column::computed("Table_type".into())], rows: names.into_iter().map(|n| vec![text(n.clone()), kind(&n)]).collect(), charge: None, found: None, flags: Vec::new() }
            } else {
                ResultSet { columns: vec![Column::computed(head)], rows: names.into_iter().map(|n| vec![text(n)]).collect(), charge: None, found: None, flags: Vec::new() }
            }
        }
        Show::Columns { table, full } => {
            let t = table_of(table)?;
            if let Some(e) = cat.views.get(&format!("{}.{}", table.db.as_ref().unwrap_or(&s.database), table.name)).and_then(|v| crate::views::trouble(v, cat, s)) {
                return Err(e);
            }
            let shown = crate::describe::columns(cat, &t).0;
            let rows = t
                .columns
                .iter()
                .zip(&shown)
                .enumerate()
                .filter(|(_, (c, _))| !rights(&t, &c.name).is_empty())
                .map(|(ci, (c, sh))| {
                    let mut r = vec![text(c.name.clone()), text(sh.full.clone())];
                    if *full {
                        r.push(sh.collation.clone().map(text).unwrap_or(Value::Null));
                    }
                    r.extend([text(if c.nullable { "YES" } else { "NO" }), text(crate::describe::key(&t, ci)), sh.default.clone().map(text).unwrap_or(Value::Null), text(sh.extra.clone())]);
                    if *full {
                        r.extend([text(rights(&t, &c.name)), text(sh.comment.clone())]);
                    }
                    r
                })
                .collect();
            if *full {
                simple(&["Field", "Type", "Collation", "Null", "Key", "Default", "Extra", "Privileges", "Comment"], rows)
            } else {
                simple(&["Field", "Type", "Null", "Key", "Default", "Extra"], rows)
            }
        }
        Show::CreateTable(tr) | Show::CreateView(tr) => {
            let t = table_of(tr)?;
            if let Some(v) = cat.views.get(&t.name) {
                return Ok(simple(&["View", "Create View", "character_set_client", "collation_connection"], vec![vec![text(tr.name.clone()), text(v.create_sql()), text("utf8mb4"), text("utf8mb4_0900_ai_ci")]]));
            }
            if matches!(sh, Show::CreateView(_)) {
                return Err(format!("'{}' is not VIEW", t.name));
            }
            // (The counter counts rows that a policy hides.)
            let sql = if policy::held(&t, cat, s) { crate::describe::create_table(cat, &t) } else { crate::describe::create_table_now(cat, &t, rd) };
            simple(&["Table", "Create Table"], vec![vec![text(tr.name.clone()), text(sql)]])
        }
        Show::Triggers { db, like } => simple(crate::triggers::COLUMNS, crate::triggers::show(db.as_deref().unwrap_or(&s.database), like, cat, s)),
        Show::Procedures { like } => simple(crate::procs::COLUMNS, crate::procs::show(like, false, cat, s)),
        Show::Functions { like } => simple(crate::procs::COLUMNS, crate::procs::show(like, true, cat, s)),
        Show::CreateProcedure(n) => simple(crate::procs::CREATE_COLUMNS, vec![crate::procs::show_create(n, false, cat, s)?]),
        Show::CreateFunction(n) => simple(crate::procs::CREATE_FUNCTION_COLUMNS, vec![crate::procs::show_create(n, true, cat, s)?]),
        Show::ProcedureCode(n) => simple(crate::procs::CODE_COLUMNS, vec![crate::procs::show_code(n, cat, s)?]),
        Show::CreateEvent(n) => simple(crate::events::CREATE_COLUMNS, vec![crate::events::show_create(n, cat, s)?]),
        Show::Events { db, like } => simple(crate::names::nothing_of("EVENTS").unwrap_or_default(), crate::events::show(db, like, cat, s)?),
        Show::CreateTrigger(n) => simple(crate::triggers::CREATE_COLUMNS, vec![crate::triggers::show_create(n, cat, s)?]),
        Show::Index(tr) => {
            let t = table_of(tr)?;
            let mut rows = Vec::new();
            let short = tr.name.clone();
            let mut push = |name: &str, unique: bool, parts: &[Part], comment: Option<&str>, seen: bool, fulltext: bool| {
                for (i, p) in parts.iter().enumerate() {
                    let c = &t.columns[p.col];
                    let fx = t.key_expr(p.col);
                    rows.push(vec![
                        text(short.clone()),
                        Value::Int(if unique { 0 } else { 1 }),
                        text(name),
                        Value::Int(i as i64 + 1),
                        if fx.is_some() { Value::Null } else { text(c.name.clone()) },
                        if fulltext { Value::Null } else { text(if p.desc { "D" } else { "A" }) },
                        Value::Null, // (Not counted: 0 would say that it is empty.)
                        p.prefix.map(|x| Value::Int(x as i64)).unwrap_or(Value::Null),
                        Value::Null,
                        text(if c.nullable { "YES" } else { "" }),
                        text(if fulltext { "FULLTEXT" } else { "BTREE" }),
                        text(""),
                        text(comment.unwrap_or("")),
                        text(if seen { "YES" } else { "NO" }),
                        fx.map(text).unwrap_or(Value::Null),
                    ]);
                }
            };
            // (A hidden row id is no key to show.)
            if !t.hidden_key() {
                push("PRIMARY", true, &t.pk, None, true, false);
            }
            for ix in &t.indexes {
                push(&ix.name, ix.unique, &ix.parts, ix.comment.as_deref(), !ix.invisible, ix.fulltext);
            }
            // As MySQL: the primary key, the unique ones (those that hold no
            // NULL first), the others.
            let rank = |r: &Vec<Value>| match r[2].to_text().as_deref() {
                Some("PRIMARY") => 0,
                Some(n) if r[1] == Value::Int(0) => 1 + t.indexes.iter().any(|ix| ix.name == n && ix.parts.iter().any(|p| t.columns[p.col].nullable)) as u8,
                _ => 3,
            };
            rows.sort_by_key(rank);
            let mut rs = simple(&["Table", "Non_unique", "Key_name", "Seq_in_index", "Column_name", "Collation", "Cardinality", "Sub_part", "Packed", "Null", "Index_type", "Comment", "Index_comment", "Visible", "Expression"], rows);
            for (i, bits) in [(1, 32), (3, 32), (6, 64), (7, 64)] {
                rs.columns[i].kind = Some(Kind::Int { bits, unsigned: i == 3 });
            }
            rs
        }
        Show::Variables { like, global } => {
            const NAMES: &[&str] = &[
                "autocommit", "explain_format", "group_concat_max_len", "max_error_count", "max_execution_time", "sql_notes", "character_set_client", "character_set_connection", "character_set_database", "character_set_results", "character_set_server", "collation_connection", "collation_database", "collation_server", "innodb_lock_wait_timeout", "lock_wait_timeout",
                "event_scheduler", "interactive_timeout", "license", "local_infile", "lower_case_table_names", "max_allowed_packet", "net_write_timeout", "secure_file_priv", "sql_mode", "system_time_zone", "time_zone", "transaction_isolation", "transaction_read_only", "version", "version_comment", "wait_timeout",
            ];
            let mut names: Vec<&str> = NAMES.iter().chain(&crate::session::TLS_VARIABLES).copied().collect();
            names.sort_unstable();
            let on = |on: bool| if on { "ON".to_string() } else { "OFF".into() };
            let rows = names.iter().filter(|n| like_match(like, n)).filter_map(|n| (if *global && *n == "explain_format" { Some(text("TREE")) } else if *global && !crate::session::TLS_VARIABLES.contains(n) { None } else { session_variable(&format!("@@{}", n), s, cat) }).or_else(|| system_variable(n)).map(|v| vec![text(*n), text(if *n == "autocommit" { on(*global || !s.manual_commit) } else if *n == "sql_notes" { on(*global || !s.no_notes) } else if matches!(*n, "require_secure_transport" | "local_infile") { on(v == Value::Int(1)) } else { v.to_text().unwrap_or_default() })])).collect();
            simple(&["Variable_name", "Value"], rows)
        }
        Show::Only { show, keep } => {
            let mut rs = show_with_context(show, cat, rd, s, ctx)?;
            let names: Vec<String> = rs.columns.iter().map(|c| c.name.clone()).collect();
            // With no row, the condition is still looked at: an unknown column
            // is an error then too.
            let none = vec![Value::Null; names.len()];
            if let Keep::Where(e) = keep {
                let mut bad = None;
                walk(e, &mut |x| if let Expr::Col(q, n) = x {
                    // (MySQL doesn't look at the database.)
                    let of = q.as_deref().map(|q| q.rsplit(upsert::OF_DB).next().unwrap_or(q));
                    if !n.starts_with('@') && (!names.iter().any(|c| c.eq_ignore_ascii_case(n)) || of.is_some_and(|t| answers(show).is_some_and(|a| a != t))) {
                        bad.get_or_insert_with(|| unknown_column(q.as_deref(), n, "where clause"));
                    }
                });
                bad.map_or(Ok(()), Err)?;
            }
            let databases = matches!(show.as_ref(), Show::Databases);
            let exact = TextMode::Exact { pad: true };
            let mode = databases.then(|| std::sync::Arc::new(move |_: Option<&str>, _: &str| Some(exact)) as crate::eval::ModeFn);
            let mut test = |r: &[Value]| -> Result<bool, String> {
                ctx.more.go_on()?;
                match keep {
                    Keep::Like(p) if databases => Ok(r[0].to_text().is_some_and(|n| crate::eval::like(&n, p, exact))),
                    Keep::Like(p) => Ok(r[0].to_text().is_some_and(|n| like_match(&Some(p.clone()), &n))),
                    Keep::Where(e) => {
                        let saved = mode.as_ref().map(|m| ctx.modes.0.replace(m.clone()));
                        let result = eval(e, &|_, n| names.iter().position(|x| x.eq_ignore_ascii_case(n)).map(|i| r[i].clone()), ctx).map(|v| truthy(&v));
                        if let Some(previous) = saved {
                            ctx.modes.0 = previous;
                        }
                        result
                    }
                }
            };
            if rs.rows.is_empty() {
                test(&none)?;
            }
            let mut kept = Vec::new();
            for r in std::mem::take(&mut rs.rows) {
                if test(&r)? {
                    kept.push(r);
                }
            }
            rs.rows = kept;
            if let (Show::Databases, Keep::Like(p)) = (show.as_ref(), keep) {
                rs.columns[0].name = format!("Database ({})", p);
            }
            rs
        }
        Show::Processlist { .. } => return Err("SHOW PROCESSLIST is not supported here: a node's MySQL port answers it, for its own connections".into()),
        Show::Upkeep(..) => return Err("CHECK TABLE runs by upkeep::run".into()),
        Show::Explain { .. } => return Err("EXPLAIN runs by query::explain::explain".into()),
        Show::Other(w) => match w.as_str() {
            "WARNINGS" | "ERRORS" => simple(&["Level", "Code", "Message"], Vec::new()),
            "ENGINE STATUS" => {
                let mut status = String::from("nadb replicated LSM store");
                if let Some((node, term)) = s.served.proven {
                    status.push_str(&format!("\nNode {}\nTerm {}", node, term));
                }
                if let Some(index) = s.served.applied {
                    status.push_str(&format!("\nApplied index {}", index));
                }
                simple(&["Type", "Name", "Status"], vec![vec![text("nadb"), text(""), text(status)]])
            }
            "PLUGINS" => simple(&["Name", "Status", "Type", "Library", "License"], crate::infoschema::PLUGINS.iter().map(|&(name, kind, _)| {
                vec![text(name), text("ACTIVE"), text(kind), Value::Null, Value::Null]
            }).collect()),
            "PRIVILEGES" => simple(&["Privilege", "Context", "Comment"], [
                ["Alter", "Tables", "Change table definitions"],
                ["Create", "Databases,Tables", "Create tables and views"],
                ["Create temporary tables", "Databases", "Create temporary tables"],
                ["Create user", "Server Admin", "Manage accounts and roles"],
                ["Delete", "Tables", "Delete rows"],
                ["Drop", "Databases,Tables", "Drop tables, views and databases"],
                ["File", "File access on server", "Read a file with LOAD DATA INFILE"],
                ["Grant option", "Databases,Tables", "Grant privileges held by this account"],
                ["Index", "Tables", "Create and drop indexes"],
                ["Insert", "Tables", "Insert rows"],
                ["References", "Databases,Tables", "Reference columns in foreign keys"],
                ["Select", "Tables", "Read rows"],
                ["Trigger", "Tables", "Manage triggers"],
                ["Update", "Tables", "Change rows"],
            ].into_iter().map(|r| r.map(text).to_vec()).collect()),
            "ENGINES" | "STORAGE" => simple(&["Engine", "Support", "Comment", "Transactions", "XA", "Savepoints"], vec![vec![text("nadb"), text("DEFAULT"), text("replicated LSM store"), text("YES"), text("NO"), text("YES")]]),
            "COLLATION" => counts(simple(&["Collation", "Charset", "Id", "Default", "Compiled", "Sortlen", "Pad_attribute"], crate::names::show_collation()), &["Id", "Sortlen"]),
            "CHARACTER" | "CHARSET" => counts(simple(&["Charset", "Description", "Default collation", "Maxlen"], crate::names::character_sets()), &["Maxlen"]),
            "STATUS" => simple(&["Variable_name", "Value"], crate::session::status(s).into_iter().map(|(n, v)| vec![text(n), text(v)]).collect()),
            w => match crate::names::nothing_of(w) {
                Some(names) => simple(names, Vec::new()),
                None => return Err(format!("SHOW {} is not supported yet", w)),
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::execute;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Mem(RefCell<BTreeMap<Vec<u8>, Vec<u8>>>);

    impl Reader for Mem {
        fn narrow<'a>(&'a self, _: u32, need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
            crate::testkit::Cut::narrow(self, need)
        }
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.borrow().get(k).cloned()
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    }

    #[test]
    fn integer_group_keys_reuse_the_output_and_match_other_numbers() {
        let mut values = vec![Value::Int(i64::MIN), Value::Int(i64::MAX), Value::UInt(u64::MAX)];
        for e in 0..=19 {
            let n = 10u64.pow(e);
            for x in [n - 1, n, n + 1] {
                values.push(Value::UInt(x));
                if let Ok(i) = i64::try_from(x) {
                    values.extend([Value::Int(i), Value::Int(-i)]);
                }
            }
        }
        let mut want = String::new();
        for v in &values {
            let body = number_key(v);
            want.push_str(&format!("V{}:{}", body.len(), body));
        }
        let mut key = String::with_capacity(want.len());
        OWNED_NUMBER_KEYS.set(0);
        for v in &values {
            key_part(&mut key, v, None);
        }
        assert_eq!(key, want);
        assert_eq!(OWNED_NUMBER_KEYS.get(), 0);
        let one = distinct_key_in(&[Value::Int(1)], &[]);
        for v in [Value::UInt(1), Value::Dec(100, 2), Value::Float(1.0)] {
            assert_eq!(distinct_key_in(&[v], &[]), one);
        }
    }

    /// @@nadb_node, @@nadb_term and @@nadb_applied: what the node says of this
    /// statement, and NULL wherever it says nothing or the place is another.
    #[test]
    fn who_served() {
        use crate::session::Served;
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, v INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1, 7)").unwrap();
        let ask = |sql: &str, served: Served| {
            let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
            let Stmt::Select(sel) = &stmt else { panic!() };
            let rs = select_limited(sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &Session { served, ..sess() }).unwrap();
            rs.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("; ")
        };
        let all = Served { proven: Some((1, 9)), applied: Some(1234) };
        let q = "SELECT v, @@nadb_node, @@NADB_TERM, @@session.nadb_applied FROM t";
        assert_eq!(ask(q, all), "7 1 9 1234");
        assert_eq!(ask(q, Served { applied: None, ..all }), "7 1 9 NULL");
        assert_eq!(ask(q, Served { proven: None, ..all }), "7 NULL NULL 1234");
        assert_eq!(ask(q, Served::default()), "7 NULL NULL NULL");
        // (Not in the list of the SELECT: not known.)
        assert_eq!(ask("SELECT v FROM t WHERE @@nadb_node IS NULL", all), "7");
    }

    fn sess() -> Session {
        // (Without ONLY_FULL_GROUP_BY: the tests read columns that are not
        // grouped, as MySQL does in that mode.)
        Session { database: "app".into(), modes: crate::session::LOOSE_GROUP_BY, ..std::default::Default::default() }
    }

    fn run(db: &Mem, sql: &str) -> Result<Outcome, String> {
        let stmt = crate::parse_script(sql).map_err(|e| e.to_string())?.remove(0).stmt;
        let cat = Catalog::load(db)?;
        let mut ctx = Ctx { now: "2026-01-01 00:00:00".into(), rng: 1, ..Ctx::default() };
        let (b, o) = execute(&stmt, sql, &cat, db, &mut ctx, &sess())?;
        for (k, v) in b.changes {
            match v {
                Some(v) => db.0.borrow_mut().insert(k, v),
                None => db.0.borrow_mut().remove(&k),
            };
        }
        Ok(o)
    }

    /// Counts reads so a test can see an index was used.
    struct Counting<'a>(&'a Mem, std::cell::Cell<usize>);
    impl Reader for Counting<'_> {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.1.set(self.1.get() + 1);
            self.0.get(k)
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            let r = self.0.scan(s, e, limit);
            self.1.set(self.1.get() + r.len());
            r
        }
        fn scan_rev(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            let r = self.0.scan_rev(s, e, limit);
            self.1.set(self.1.get() + r.len());
            r
        }
    }

    /// Exact in-memory range sizes for a small planner test. Production uses
    /// the store's coarser block-index estimate, without opening a block.
    struct Costing<'a>(&'a Mem, std::cell::Cell<usize>, std::cell::Cell<usize>);
    impl Reader for Costing<'_> {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            let rows = self.0.scan(s, e, limit);
            self.2.set(self.2.get() + rows.len());
            rows
        }
        fn scan_rev(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            let rows = self.0.scan_rev(s, e, limit);
            self.2.set(self.2.get() + rows.len());
            rows
        }
        fn about(&self, s: &[u8], e: &[u8]) -> Option<u64> {
            self.1.set(self.1.get() + 1);
            Some(self.0.0.borrow().range(s.to_vec()..e.to_vec()).map(|(k, v)| (k.len() + v.len()) as u64).sum())
        }
    }

    #[test]
    fn chooses_narrow_owner_range_over_common_status() {
        let db = Mem::default();
        run(&db, "CREATE TABLE cost_rows (id INT PRIMARY KEY, owner_id INT, status VARCHAR(12), KEY ks(status), KEY ko(owner_id))").unwrap();
        for first in (1..=500).step_by(100) {
            let values = (first..first + 100).map(|id| format!("({id},{id},'{}')", if id <= 400 { "active" } else { "idle" })).collect::<Vec<_>>().join(",");
            run(&db, &format!("INSERT INTO cost_rows VALUES {values}")).unwrap();
        }
        let ids = (1..=60).map(|id| id.to_string()).collect::<Vec<_>>().join(",");
        let sql = format!("SELECT id FROM cost_rows WHERE owner_id IN ({ids}) AND status='active'");
        let Stmt::Select(sel) = crate::parse_script(&sql).unwrap().remove(0).stmt else { panic!() };
        let cat = Catalog::load(&db).unwrap();
        let costing = Costing(&db, 0.into(), 0.into());
        let mut rows = select(&sel, &cat, &costing, &mut Ctx::default(), &sess()).unwrap().rows;
        let forced = format!("SELECT id FROM cost_rows FORCE INDEX (ko) WHERE owner_id IN ({ids}) AND status='active'");
        let Stmt::Select(sel) = crate::parse_script(&forced).unwrap().remove(0).stmt else { panic!() };
        let mut expected = select(&sel, &cat, &db, &mut Ctx::default(), &sess()).unwrap().rows;
        rows.sort_by_key(|r| format!("{:?}", r));
        expected.sort_by_key(|r| format!("{:?}", r));
        assert_eq!(rows, expected);
        assert!(costing.2.get() < 100, "read {} entries", costing.2.get());
        for key in ["ks", "ko", "PRIMARY"] {
            let mut forced = q(&db, &format!("SELECT id FROM cost_rows FORCE INDEX ({key}) WHERE owner_id IN ({ids}) AND status='active'"));
            forced.sort();
            let mut chosen = q(&db, &sql);
            chosen.sort();
            assert_eq!(chosen, forced, "{key}");
        }
        let stmt = crate::parse_script(&sql).unwrap().remove(0).stmt;
        let plan = explain::explain(&stmt, None, &cat, &costing, &mut Ctx::default(), &sess()).unwrap();
        let key = plan.columns.iter().position(|c| c.name == "key").unwrap();
        assert_eq!(plan.rows[0][key].to_text().as_deref(), Some("ko"));
        assert!(costing.1.get() > 0);

        // A whole unique key and an explicit hint do no costing lookups.
        for one in ["SELECT id FROM cost_rows WHERE id=10", "SELECT id FROM cost_rows FORCE INDEX (ko) WHERE owner_id=10"] {
            costing.1.set(0);
            let Stmt::Select(sel) = crate::parse_script(one).unwrap().remove(0).stmt else { panic!() };
            let _ = select(&sel, &cat, &costing, &mut Ctx::default(), &sess()).unwrap();
            assert_eq!(costing.1.get(), 0, "{one}");
        }
        let one = "SELECT id FROM cost_rows WHERE owner_id BETWEEN 10 AND 20";
        let Stmt::Select(sel) = crate::parse_script(one).unwrap().remove(0).stmt else { panic!() };
        let sources = resolve_sources(sel.from.as_ref().unwrap(), &sel.joins, &cat, &sess()).unwrap();
        let mut conds = Vec::new();
        conjuncts(sel.filter.as_ref().unwrap(), &mut conds);
        costing.1.set(0);
        assert!(plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], &costing, &mut Ctx::default()).is_some());
        assert_eq!(costing.1.get(), 0, "one candidate needs no estimate");

        // A write, whose reader records what it reads, chooses the same key.
        struct Recording<'a>(Costing<'a>);
        impl Reader for Recording<'_> {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
            fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> { self.0.scan(s, e, limit) }
            fn rough(&self, s: &[u8], e: &[u8]) -> Option<u64> { self.0.about(s, e) }
        }
        let rec = Recording(Costing(&db, 0.into(), 0.into()));
        let Stmt::Update(u) = crate::parse_script("UPDATE cost_rows SET status='x' WHERE owner_id=77 AND status='active'").unwrap().remove(0).stmt else { panic!() };
        let (_, found) = matching(&u.table, policy::Use::Update, &u.filter, &[], None, &cat, &rec, &mut Ctx::default(), &sess()).unwrap();
        assert_eq!(found.len(), 1);
        assert!(rec.0.2.get() < 10, "read {} entries", rec.0.2.get());

        // A fifth of the primary key beside a seventh of a key that needs a
        // lookup for each entry: the primary key, for a write as for a read.
        run(&db, "CREATE TABLE tenants (tenant INT, id INT, k INT, PRIMARY KEY(tenant,id), KEY kk(k))").unwrap();
        let values = (1..=490).map(|id| format!("({},{id},{})", id % 5, id % 7)).collect::<Vec<_>>().join(",");
        run(&db, &format!("INSERT INTO tenants VALUES {values}")).unwrap();
        let cat = Catalog::load(&db).unwrap();
        let Stmt::Select(sel) = crate::parse_script("SELECT id FROM tenants WHERE tenant=3 AND k=2").unwrap().remove(0).stmt else { panic!() };
        let sources = resolve_sources(sel.from.as_ref().unwrap(), &sel.joins, &cat, &sess()).unwrap();
        let mut conds = Vec::new();
        conjuncts(sel.filter.as_ref().unwrap(), &mut conds);
        for rd in [&rec as &dyn Reader, &costing] {
            let p = plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], rd, &mut Ctx::default()).unwrap();
            assert_eq!(p.index, None);
        }
    }

    /// An index hint counts for the ends of a key and for a range found late.
    #[test]
    fn hints_count_for_tail_reads() {
        let db = Mem::default();
        run(&db, "CREATE TABLE tail (id INT PRIMARY KEY, a INT, KEY ka(a))").unwrap();
        let values = (1..=500).map(|i| format!("({i},{})", i % 97)).collect::<Vec<_>>().join(",");
        run(&db, &format!("INSERT INTO tail VALUES {values}")).unwrap();
        let cat = Catalog::load(&db).unwrap();
        let ask = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let c = Costing(&db, 0.into(), 0.into());
            let rows = select(&sel, &cat, &c, &mut Ctx::default(), &sess()).unwrap().rows;
            (rows.len(), format!("{rows:?}"), c.2.get())
        };
        for q in ["SELECT MAX(a) FROM tail HINT", "SELECT id FROM tail HINT WHERE a >= (SELECT MAX(a) FROM tail) ORDER BY id"] {
            let (free, not) = (ask(&q.replace("HINT", "")), ask(&q.replace("HINT", "IGNORE INDEX (ka)")));
            assert_eq!(free.1, not.1, "{q}");
            assert!(free.2 < 100, "{q}: read {}", free.2);
            assert!(not.2 >= 500, "{q}: the hint was not kept, read {}", not.2);
        }
    }

    fn q_err(db: &Mem, sql: &str) -> String {
        let mut p = match crate::parse_script(sql) {
            Ok(p) => p,
            Err(e) => return e.msg,
        };
        let Stmt::Select(sel) = p.remove(0).stmt else { panic!("not a SELECT: {}", sql) };
        match select(&sel, &Catalog::load(db).unwrap(), db, &mut Ctx::default(), &sess()) {
            Err(e) => e,
            Ok(r) => panic!("{} gave {:?}", sql, r.rows),
        }
    }

    fn q(db: &Mem, sql: &str) -> Vec<Vec<String>> {
        let cat = Catalog::load(db).unwrap();
        let rs = match crate::parse_script(sql).unwrap().remove(0).stmt {
            Stmt::Select(sel) => select(&sel, &cat, db, &mut Ctx::default(), &sess()),
            Stmt::Show(sh) => show_stmt(&sh, &cat, db, &sess()),
            _ => panic!("not a select: {}", sql),
        }
        .unwrap_or_else(|e| panic!("{}: {}", sql, e));
        rs.rows.into_iter().map(|r| r.into_iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect()).collect()
    }

    #[test]
    fn index_hints_preserve_rows_counts_groups_joins_and_writes() {
        let db = Mem::default();
        run(&db, "CREATE TABLE hint_rows (id INT PRIMARY KEY, owner_id INT, beneficiary_id INT, status VARCHAR(12), name VARCHAR(30), country CHAR(2), op INT, KEY ko(owner_id), KEY kb(beneficiary_id), KEY ks(status), KEY ksn(status,name), KEY ksop(status,op,name))").unwrap();
        run(&db, "INSERT INTO hint_rows VALUES (1,10,NULL,'active','c','US',1),(2,20,9,'active','b','GB',1),(3,30,8,'active','a','GB',2),(4,99,NULL,'active','d','US',2),(5,10,NULL,'inactive','e','US',1),(6,77,NULL,'active','f','GB',1)").unwrap();
        let where_clause = "(p.owner_id=10 OR (p.owner_id IN (20,30) AND p.beneficiary_id=9) OR p.id IN (6)) AND p.status='active'";
        let forms = ["", "USE INDEX (ko,kb,PRIMARY)", "FORCE INDEX (ko,kb,PRIMARY)", "IGNORE INDEX (ks,ksn,ksop)", "USE INDEX ()", "FORCE INDEX FOR JOIN (ko,kb,PRIMARY) IGNORE INDEX FOR ORDER BY (ksn)"];
        let cases = ["SELECT p.id FROM hint_rows p {hint} WHERE {where_clause} ORDER BY p.name,p.id LIMIT 20", "SELECT COUNT(*) FROM hint_rows p {hint} WHERE {where_clause}", "SELECT p.country,p.op,COUNT(*) FROM hint_rows p {hint} WHERE {where_clause} GROUP BY p.country,p.op ORDER BY p.country,p.op"];
        for case in cases {
            let baseline = q(&db, &case.replace("{hint}", "").replace("{where_clause}", where_clause));
            for hint in forms {
                let sql = case.replace("{hint}", hint).replace("{where_clause}", where_clause);
                assert_eq!(q(&db, &sql), baseline, "{sql}");
            }
        }
        assert_eq!(q(&db, "SELECT p.id FROM hint_rows p FORCE INDEX (ko,kb,PRIMARY) WHERE (p.owner_id=10 OR (p.owner_id IN (20,30) AND p.beneficiary_id=9) OR p.id IN (6)) AND p.status='active' ORDER BY p.name,p.id LIMIT 20"), vec![vec!["2".to_string()], vec!["1".to_string()], vec!["6".to_string()]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM hint_rows p FORCE INDEX (ko,kb,PRIMARY) WHERE (p.owner_id=10 OR (p.owner_id IN (20,30) AND p.beneficiary_id=9) OR p.id IN (6)) AND p.status='active'"), vec![vec!["3".to_string()]]);
        assert_eq!(q(&db, "SELECT p.country,p.op,COUNT(*) FROM hint_rows p FORCE INDEX (ko,kb,PRIMARY) WHERE (p.owner_id=10 OR (p.owner_id IN (20,30) AND p.beneficiary_id=9) OR p.id IN (6)) AND p.status='active' GROUP BY p.country,p.op ORDER BY p.country,p.op"), vec![vec!["GB".to_string(), "1".to_string(), "2".to_string()], vec!["US".to_string(), "1".to_string(), "1".to_string()]]);
        run(&db, "CREATE TABLE hint_match (id INT PRIMARY KEY, v INT, KEY kv(v))").unwrap();
        run(&db, "INSERT INTO hint_match VALUES (1,10),(2,20),(3,30)").unwrap();
        let base_join = q(&db, "SELECT p.id FROM hint_rows p JOIN hint_match m ON m.v=p.owner_id WHERE p.status='active' ORDER BY p.id");
        assert_eq!(q(&db, "SELECT p.id FROM hint_rows p FORCE INDEX (ko) JOIN hint_match m FORCE INDEX (kv) ON m.v=p.owner_id WHERE p.status='active' ORDER BY p.id"), base_join);
        run(&db, "UPDATE hint_rows FORCE INDEX (ko) SET name='z' WHERE owner_id=99").unwrap();
        assert_eq!(q(&db, "SELECT name FROM hint_rows WHERE id=4"), vec![vec!["z".to_string()]]);
        run(&db, "DELETE p FROM hint_rows p FORCE INDEX (kb) WHERE p.beneficiary_id=8").unwrap();
        assert!(q(&db, "SELECT id FROM hint_rows WHERE id=3").is_empty());
    }

    #[test]
    fn unhinted_tables_keep_no_allowed_key_sets() {
        let db = Mem::default();
        let keys = (0..30).map(|i| format!("c{i} INT, KEY k{i}(c{i})")).collect::<Vec<_>>().join(",");
        run(&db, &format!("CREATE TABLE many_keys (id INT PRIMARY KEY,{keys})")).unwrap();
        let cat = Catalog::load(&db).unwrap();
        let source = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            sources_of(&sel, &cat, &sess()).unwrap()
        };
        let plain = source("SELECT id FROM many_keys");
        assert!(plain[0].hints.iter().all(|rule| rule.allowed.is_none()));
        let forced = source("SELECT id FROM many_keys FORCE INDEX (k1)");
        assert!(forced[0].hints[0].allowed.as_ref().is_some_and(|keys| keys.len() == 1));
    }

    #[test]
    fn forced_join_key_keeps_fast_lookup_path() {
        let db = Mem::default();
        run(&db, "CREATE TABLE f (id INT PRIMARY KEY, tid INT)").unwrap();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, x INT, y INT, KEY kxy(x,y))").unwrap();
        run(&db, "INSERT INTO f VALUES (1,1),(2,2),(3,3)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,4),(2,2,5),(3,3,6)").unwrap();
        let cat = Catalog::load(&db).unwrap();
        let sql = "SELECT f.id FROM f JOIN t FORCE INDEX (kxy) ON t.id=f.tid AND t.x=f.tid%2000";
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
        let mut sources = sources_of(&sel, &cat, &sess()).unwrap();
        typed_ons(&mut sources, &cat, &sess()).unwrap();
        let kxy = sources[1].def.indexes.iter().position(|ix| ix.name == "kxy").unwrap();
        let steps = join::steps(&sources, &[], &mut Ctx::default());
        assert_eq!(steps[1].fast_index(), Some(Some(kxy)));
        let mut rows = q(&db, sql);
        let mut full = q(&db, "SELECT f.id FROM f JOIN t USE INDEX () ON t.id=f.tid AND t.x=f.tid%2000");
        rows.sort();
        full.sort();
        assert_eq!(rows, full);
    }

    /// Run explicitly to compare the planner's work on the 8,900-row case.
    #[test]
    #[ignore]
    fn index_hints_8900_row_read_cost() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id CHAR(36) PRIMARY KEY, owner_id CHAR(36), beneficiary_id CHAR(36), status VARCHAR(12), name VARCHAR(30), country CHAR(2), op INT, wide VARCHAR(220), KEY ks(status), KEY ksn(status,name), KEY ksop(status,op,name), KEY ko(owner_id), KEY kb(beneficiary_id))").unwrap();
        for first in (1..=8900).step_by(100) {
            let values = (first..=(first + 99).min(8900)).map(|id| {
                let owner = format!("{id:036}");
                let beneficiary = if id == 2 { "'000000000000000000000000000000000009'" } else { "NULL" };
                let status = if id <= 691 { "active" } else { "idle" };
                format!("('{owner}','{owner}',{beneficiary},'{status}','n{id:05}','GB',1,'{}')", "w".repeat(180))
            }).collect::<Vec<_>>().join(",");
            run(&db, &format!("INSERT INTO t VALUES {values}")).unwrap();
        }
        let ids = (2..=61).map(|i| format!("'{i:036}'")).collect::<Vec<_>>().join(",");
        let where_clause = format!("(p.owner_id='{one:036}' OR (p.owner_id IN ({ids}) AND p.beneficiary_id='{nine:036}') OR p.id IN ('{three:036}')) AND p.status='active'", one = 1, nine = 9, three = 3);
        let cases = [
            format!("SELECT p.id FROM t p {{hint}} WHERE {where_clause} ORDER BY p.name,p.id LIMIT 20"),
            format!("SELECT COUNT(*) FROM t p {{hint}} WHERE {where_clause}"),
            format!("SELECT p.country,p.op,COUNT(*) FROM t p {{hint}} WHERE {where_clause} GROUP BY p.country,p.op"),
        ];
        let cat = Catalog::load(&db).unwrap();
        for sql in cases {
            let mut baseline = None;
            for hint in ["", "FORCE INDEX (ko,kb,PRIMARY)"] {
                let stmt = crate::parse_script(&sql.replace("{hint}", hint)).unwrap().remove(0).stmt;
                let Stmt::Select(sel) = stmt else { panic!() };
                let counted = Counting(&db, std::cell::Cell::new(0));
                let start = std::time::Instant::now();
                let rows = select(&sel, &cat, &counted, &mut Ctx::default(), &sess()).unwrap().rows;
                eprintln!("{} {}: {} reads, {} us", sql.split_whitespace().take(2).collect::<Vec<_>>().join(" "), if hint.is_empty() { "unhinted" } else { "forced" }, counted.1.get(), start.elapsed().as_micros());
                if let Some(ref expected) = baseline { assert_eq!(&rows, expected); } else { baseline = Some(rows); }
            }
        }
    }

    /// Reads long ranges on three threads, a few rows at a time.
    pub(super) struct Split<'a, R: Reader>(pub &'a R, pub std::cell::Cell<bool>);
    impl<R: Reader> Reader for Split<'_, R> {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k)
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.scan(s, e, limit)
        }
        fn parallel(&self, s: &[u8], e: &[u8], work: &crate::catalog::ParWork) -> bool {
            self.1.set(true);
            let rows = self.0.scan(s, e, usize::MAX);
            let next = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|sc| {
                for _ in 0..3 {
                    sc.spawn(|| {
                        work(&mut |f| loop {
                            let i = next.fetch_add(7, Ordering::SeqCst);
                            if i >= rows.len() {
                                return;
                            }
                            std::thread::yield_now();
                            for (j, (k, v)) in rows[i..].iter().take(7).enumerate() {
                                if !f((i + j) as u64, k, v) {
                                    return;
                                }
                            }
                        })
                    });
                }
            });
            true
        }
    }

    #[test]
    fn groups_on_several_threads_are_those_of_one() {
        let db = Mem::default();
        run(&db, "CREATE TABLE g (id INT PRIMARY KEY, a INT, t VARCHAR(20) COLLATE utf8mb4_unicode_ci, f FLOAT, d DOUBLE, m DECIMAL(12,3), dt DATETIME)").unwrap();
        let mut x = 3u64;
        let mut r = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        for i in 0..1500 {
            let or_null = |s: String, n: u64| if n == 0 { "NULL".to_string() } else { s };
            let t = ["'Ann'", "'ann'", "'ANN'", "'bob'", "'Bob'", "'12abc'", "''", "'é'"][r(8) as usize].to_string();
            let sql = format!(
                "INSERT INTO g VALUES ({}, {}, {}, {}.{}, {}, {}, '2026-01-{:02} {:02}:00:00')",
                i, or_null((r(7) as i64 - 3).to_string(), r(6)), or_null(t, r(9)), r(90), r(1000), or_null(format!("{}e{}", r(100000) as f64 / 7.0 - 5000.0, r(30) as i64 - 15), r(8)), or_null(format!("-{}.{:03}", r(5000), r(1000)), r(5)), r(28) + 1, r(24)
            );
            run(&db, &sql).unwrap();
        }
        let cat = Catalog::load(&db).unwrap();
        let mut split = 0;
        for sql in [
            "SELECT COUNT(*), COUNT(a), SUM(a), AVG(a), MIN(a), MAX(a) FROM g",
            "SELECT SUM(f), AVG(f), SUM(d), AVG(d), MIN(d), MAX(d), SUM(m), AVG(m), MIN(m), MAX(m) FROM g",
            "SELECT t, COUNT(*), SUM(d), AVG(f), MIN(t), MAX(t) FROM g GROUP BY t",
            "SELECT a, t, id, d, COUNT(*) FROM g GROUP BY a, t",
            "SELECT a, AVG(d) x FROM g WHERE f < 60 AND t LIKE 'a%' GROUP BY a HAVING COUNT(*) > 3 ORDER BY x DESC LIMIT 4",
            "SELECT LEFT(dt, 10) day, SUM(m), MAX(f) FROM g WHERE id BETWEEN 100 AND 1300 GROUP BY LEFT(dt, 10)",
            "SELECT COUNT(DISTINCT t), COUNT(DISTINCT a), COUNT(DISTINCT a, t), MIN(id) FROM g WHERE a IS NOT NULL",
            "SELECT id, COUNT(*) FROM g GROUP BY id",
            "SELECT SUM(a + d), SUM(t), SUM(CASE WHEN a > 0 THEN 1 ELSE f END), COUNT(*) + 1 FROM g",
            "SELECT DISTINCT COUNT(*) FROM g GROUP BY t",
            "SELECT COUNT(*), SUM(d), MIN(t) FROM g WHERE id > 5000",
            "SELECT a, SUM(d) FROM g WHERE id > 5000 GROUP BY a",
            "SELECT MAX(dt), MIN(dt), MAX(CONCAT(t, a)) FROM g GROUP BY CHAR_LENGTH(t) % 3",
            // Read by one thread: parts of these cannot be put together.
            "SELECT GROUP_CONCAT(id) FROM g GROUP BY a",
            "SELECT SUM(DISTINCT a) FROM g",
            "SELECT COUNT(*) FROM g WHERE a = (SELECT MAX(a) FROM g)",
            "SELECT COUNT(*) FROM g x JOIN g y ON x.id = y.id",
        ] {
            let stmt = |rd: &dyn Reader| match crate::parse_script(sql).unwrap().remove(0).stmt {
                Stmt::Select(sel) => select(&sel, &cat, rd, &mut Ctx::default(), &sess()).map(|r| format!("{:?}", r.rows)),
                _ => unreachable!(),
            };
            let one = stmt(&db);
            for _ in 0..4 {
                let s = Split(&db, false.into());
                assert_eq!(stmt(&s), one, "{}", sql);
                split += usize::from(s.1.get());
            }
            assert!(one.is_ok(), "{} {:?}", sql, one);
        }
        assert_eq!(split, 15 * 4, "statements that were split"); // 13, the subquery of one, and a join
        // The first error in row order, however the rows are shared out.
        run(&db, "CREATE TABLE big (id INT PRIMARY KEY, n BIGINT)").unwrap();
        for i in 0..100 {
            run(&db, &format!("INSERT INTO big VALUES ({}, 9223372036854775807)", i)).unwrap();
        }
        let sql = "SELECT SUM(n * id) FROM big";
        let cat = Catalog::load(&db).unwrap();
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { unreachable!() };
        let go = |rd: &dyn Reader| select(&sel, &cat, rd, &mut Ctx::default(), &sess()).map(|r| format!("{:?}", r.rows));
        assert_eq!(go(&db), go(&Split(&db, false.into())));
    }

    /// Threads work in the time zone of the connection, and a division by
    /// zero is an error of a write only for rows nested loops meet.
    #[test]
    fn joins_keep_the_zone_and_the_divisor() {
        let db = Mem::default();
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY, x INT)").unwrap();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, x INT, d DATETIME, KEY (x))").unwrap();
        run(&db, "CREATE TABLE o (id INT PRIMARY KEY AUTO_INCREMENT, a INT)").unwrap();
        run(&db, &format!("INSERT INTO p VALUES {}", (0..20).map(|i| format!("({}, {})", i, i)).collect::<Vec<_>>().join(","))).unwrap();
        run(&db, &format!("INSERT INTO c VALUES {}", (0..400).map(|i| format!("({}, {}, '2026-01-02 {:02}:00:00')", i, i % 25, i % 24)).collect::<Vec<_>>().join(","))).unwrap();
        let split = Split(&db, false.into());
        let cat = Catalog::load(&db).unwrap();
        let east = Session { offset: 120, ..sess() };
        let one = |sql: &str, rd: &dyn Reader, s: &Session| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            select(&sel, &cat, rd, &mut Ctx::new(1, 7), s).unwrap().rows
        };
        for sql in [
            "SELECT COUNT(*), SUM(UNIX_TIMESTAMP(c.d)) FROM c JOIN p ON p.id = c.x WHERE UNIX_TIMESTAMP(c.d) < 1767348000",
            "SELECT c.id, UNIX_TIMESTAMP(c.d) FROM c JOIN p ON p.id = c.x ORDER BY 2, 1 LIMIT 9",
        ] {
            assert_eq!(one(sql, &split, &east), one(sql, &db, &east), "{}", sql);
            assert_ne!(one(sql, &split, &east), one(sql, &split, &sess()), "{}", sql);
        }
        // c.x - 22 is 0 only in rows of c that no row of p meets.
        let write = |sql: &str| {
            let st = crate::parse_script(sql).unwrap().remove(0).stmt;
            crate::exec::execute(&st, sql, &cat, &split, &mut Ctx::new(1, 7), &sess()).map(|(_, o)| o.affected)
        };
        for q in [
            "SELECT p.id FROM p JOIN c ON c.x = p.id AND 1 / (c.x - 22) < 0",
            "SELECT p.id FROM p JOIN c ON c.x = p.id AND c.x DIV (c.x - 22) < 5",
            "SELECT p.id FROM p JOIN c ON c.x = p.id AND MOD(c.x, c.x - 22) > -99",
        ] {
            assert_eq!(write(&format!("INSERT INTO o (a) {}", q)), Ok(320), "{}", q);
        }
        assert!(write("INSERT INTO o (a) SELECT p.id FROM p JOIN c ON c.x = p.id AND 1 / (c.x - 12) < 9").unwrap_err().contains("Division by 0"));
    }

    /// RAND() and UUID() in a condition have a value for each row, and a WITH
    /// query named twice has one result.
    #[test]
    fn joins_with_values_of_their_own() {
        let db = Mem::default();
        run(&db, "CREATE TABLE p (id INT PRIMARY KEY, x INT)").unwrap();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, x INT, KEY (x))").unwrap();
        let list = |n: usize, m: usize| (0..n).map(|i| format!("({}, {})", i, i % m)).collect::<Vec<_>>().join(",");
        run(&db, &format!("INSERT INTO p VALUES {}", list(20, 20))).unwrap();
        run(&db, &format!("INSERT INTO c VALUES {}", list(400, 20))).unwrap();
        let split = Split(&db, false.into());
        let cat = Catalog::load(&db).unwrap();
        let mut ctx = Ctx::new(1, 7);
        let mut one = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            select(&sel, &cat, &split, &mut ctx, &sess()).unwrap().rows[0][0].to_text().unwrap().parse::<f64>().unwrap()
        };
        // Each of 400 rows has a chance of 1 in 20 by itself.
        for sql in [
            "SELECT COUNT(*) FROM c WHERE x = FLOOR(RAND() * 20)",
            "SELECT COUNT(*) FROM p JOIN c ON c.x = p.id WHERE c.x = FLOOR(RAND() * 20)",
            "SELECT COUNT(*) FROM p JOIN c ON c.x = p.id AND p.id = FLOOR(RAND() * 20)",
            "SELECT COUNT(*) FROM c JOIN p ON c.x = p.id AND RAND() < 0.05",
        ] {
            let got: Vec<f64> = (0..60).map(|_| one(sql)).collect();
            let mean = got.iter().sum::<f64>() / 60.0;
            assert!((17.0..23.0).contains(&mean) && got.iter().all(|n| *n < 60.0), "{}: {:?}", sql, got);
        }
        // One result, whichever way it is joined to itself.
        assert_eq!(one("WITH u AS (SELECT id, x, UUID() u, RAND() r FROM c) SELECT COUNT(*) FROM u a JOIN u b ON a.id = b.id WHERE a.u = b.u AND a.r = b.r"), 400.0);
        assert_eq!(one("WITH u AS (SELECT id, UUID() u FROM c) SELECT COUNT(*) FROM u a JOIN c ON c.id = a.id JOIN u b ON b.u = a.u"), 400.0);
        assert_eq!(one("WITH u AS (SELECT id, UUID() u FROM p) SELECT COUNT(DISTINCT a.u) + COUNT(b.u) FROM u a RIGHT JOIN c ON c.x = a.id LEFT JOIN u b ON b.u = a.u AND b.id = c.x"), 420.0);
    }

    /// Twenty tables written so that neighbours have nothing to do with each
    /// other: tried in that order it never ends (sqllogictest, select5.test).
    #[test]
    fn a_join_of_many_tables_follows_what_ties_them() {
        let db = Mem::default();
        let n = 20;
        for t in 0..n {
            run(&db, &format!("CREATE TABLE t{t} (a INT PRIMARY KEY, b INT)")).unwrap();
            let rows: Vec<String> = (0..10).map(|i| format!("({i}, {})", (i * 3 + t) % 10)).collect();
            run(&db, &format!("INSERT INTO t{t} VALUES {}", rows.join(", "))).unwrap();
        }
        // (The even ones, then the odd ones: no table is tied to the one before it.)
        let written: Vec<String> = (0..n).step_by(2).chain((1..n).step_by(2)).map(|i| format!("t{i}")).collect();
        let ties: Vec<String> = (1..n).map(|t| format!("t{}.b = t{t}.a", t - 1)).collect();
        let last = (0..n - 1).fold(4, |a, t| (a * 3 + t) % 10);
        // Fixed in the first table; and in the last, from where no key leads back.
        for fixed in ["t0.a = 4".to_string(), format!("t{}.a = {last}", n - 1)] {
            let got = q(&db, &format!("SELECT t0.a, t{}.a FROM {} WHERE {} AND {fixed}", n - 1, written.join(", "), ties.join(" AND ")));
            assert_eq!(got, vec![vec!["4".to_string(), last.to_string()]], "{fixed}");
        }
    }

    /// Joins in another order or on several threads give the rows that
    /// nested loops give (what a locking read does).
    #[test]
    fn joins_in_any_order_and_on_several_threads_agree() {
        let db = Mem::default();
        let mut x = 11u64;
        let mut r = |n: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % n
        };
        let texts = ["'a'", "'A'", "'b '", "'B'", "'é'", "'e'", "'12'", "'c'", "''", "NULL"];
        // (Of different widths, so that no column has the same number in two.)
        for (t, n, wide) in [("a", 13, 0), ("b", 90, 4), ("c", 250, 12), ("e", 0, 20)] {
            let more: String = (0..wide).map(|i| format!("w{} INT, ", i)).collect();
            run(&db, &format!("CREATE TABLE {} (id INT PRIMARY KEY, {more}x INT, y BIGINT UNSIGNED, m DECIMAL(8,2), f DOUBLE, z VARCHAR(9) COLLATE utf8mb4_0900_ai_ci, s VARCHAR(9) COLLATE utf8mb4_unicode_ci, k VARCHAR(9) COLLATE utf8mb4_bin, d DATE{})", t, ["", ", KEY kx (x)", ", KEY kx (x), KEY ks (s), KEY kxy (y, x), KEY kz (z), UNIQUE KEY u (f, id)"][(n / 80).min(2)])).unwrap();
            for i in 0..n {
                let mut or_null = |s: String, one_in: usize| if r(one_in) == 0 { "NULL".to_string() } else { s };
                let (a, b, c, d) = (or_null((i * 7 % 23).to_string(), 6), or_null((i * 5 % 17).to_string(), 7), or_null(format!("{}.{}0", i % 9, i % 2 * 5), 5), or_null(format!("{}.5", i % 6), 5));
                let (z, s, k) = (texts[r(10)], texts[r(10)], texts[r(10)]);
                run(&db, &format!("INSERT INTO {} (id, x, y, m, f, z, s, k, d) VALUES ({}, {}, {}, {}, {}, {}, {}, {}, '2026-01-{:02}')", t, i, a, b, c, d, z, s, k, i % 9 + 1)).unwrap();
            }
        }
        let cat = Catalog::load(&db).unwrap();
        let (mut split, mut some) = (0, 0);
        for n in 0..500 {
            let kinds = ["id", "x", "y", "m", "f", "s", "k", "d", "x", "z"];
            let count = 2 + r(5) / 2;
            let names: Vec<String> = (0..count).map(|i| format!("t{}", i)).collect();
            // (A WITH query may be named several times.)
            let mut sql = format!("FROM {} t0", ["a", "b", "c", "c", "b", "e", "q"][r(7)]);
            for i in 1..count {
                let (l, c) = (r(i), kinds[r(10)]);
                // (Mostly the same kind of column on both sides.)
                let o = if r(4) == 0 { ["id", "x", "y", "m", "f"][r(5)] } else { c };
                let c = if o != c && ["s", "k", "d", "z"].contains(&c) { "x" } else { c };
                let more = match r(6) {
                    0 => format!(" AND t{}.id > {}", i, r(9)),
                    1 => format!(" AND t{}.x < t{}.id", l, i),
                    2 => format!(" AND t{}.x < 9", l),
                    _ => String::new(),
                };
                // (Two RIGHT JOINs: nested loops would take minutes.)
                let kinds = ["JOIN", "LEFT JOIN", "JOIN", "JOIN", "LEFT JOIN", "RIGHT JOIN"];
                let join = kinds[r(if sql.contains("RIGHT") { 5 } else { 6 })];
                sql += &format!(" {} {} t{} ON t{}.{} = t{}.{}{}", join, ["a", "b", "c", "c", "b", "q"][r(6)], i, l, c, i, o, more);
            }
            let any = |r: &mut dyn FnMut(usize) -> usize| format!("{}.{}", names[r(count)], kinds[r(10)]);
            match r(7) {
                0 => sql += &format!(" WHERE t{}.id = {}", r(count), r(20)),
                1 => sql += &format!(" WHERE t{}.x = {} AND {} IS NOT NULL", r(count), r(20), any(&mut r)),
                2 => sql += &format!(" WHERE t{}.id IS NULL", r(count)),
                3 => sql += &format!(" WHERE t{}.s = 'A' OR t{}.y = 3", r(count), r(count)),
                4 => sql += &format!(" WHERE t{}.id BETWEEN 5 AND 200", r(count)),
                _ => {}
            }
            let ids = names.iter().map(|n| format!("{}.id", n)).collect::<Vec<_>>().join(", ");
            // The rows of a LIMIT that follows no whole order are only the
            // same each time.
            let (sql, full) = match r(8) {
                0 | 1 => (format!("SELECT {}, {} {}", ids, any(&mut r), sql), true),
                2 => (format!("SELECT {}, {} {} ORDER BY {} DESC, {} LIMIT {}", ids, any(&mut r), sql, any(&mut r), ids, 1 + r(30)), true),
                3 => (format!("SELECT {} {} ORDER BY {} LIMIT {}", ids, sql, any(&mut r), 1 + r(30)), false),
                4 => (format!("SELECT {} {} LIMIT {}", ids, sql, 1 + r(30)), false),
                5 => (format!("SELECT {} g, COUNT(*), COUNT({}), SUM({}), MAX({}) {} GROUP BY g ORDER BY g", ["t0.id", "t1.x", "t1.d"][r(3)], any(&mut r), ["t0.m", "t1.m", "t1.f"][r(3)], ["t0.id", "t1.d", "t1.m"][r(3)], sql), true),
                6 => (format!("SELECT COUNT(*), COUNT(DISTINCT {}), MIN({}) {}", any(&mut r), ["t0.id", "t1.d"][r(2)], sql), true),
                _ => (format!("SELECT t1.x g, MIN(t1.s), COUNT(*) n {} GROUP BY g ORDER BY n DESC LIMIT 3", sql), false),
            };
            let sql = if sql.contains(" q t") { format!("WITH q AS (SELECT * FROM b WHERE x < 9) {}", sql) } else { sql };
            let stmt = |rd: &dyn Reader, lock: &str| match crate::parse_script(&(sql.clone() + lock)).unwrap().remove(0).stmt {
                Stmt::Select(sel) => select(&sel, &cat, rd, &mut Ctx::default(), &sess()).map(|r| r.rows.iter().map(|r| format!("{:?}", r)).collect::<Vec<_>>()),
                _ => unreachable!(),
            };
            let sorted = |r: &Result<Vec<String>, String>| r.clone().map(|mut r| {
                r.sort();
                r
            });
            let nested = stmt(&db, " FOR UPDATE");
            let one = stmt(&db, "");
            let s = Split(&db, false.into());
            let several = stmt(&s, "");
            split += usize::from(s.1.get());
            some += usize::from(nested.as_ref().is_ok_and(|r| r.len() > 1));
            for got in [&one, &several] {
                assert_eq!(got.is_ok(), nested.is_ok(), "{}: {:?} {:?}", sql, got, nested);
                if full {
                    assert_eq!(sorted(got), sorted(&nested), "{} ({})", sql, n);
                } else {
                    assert_eq!(got.as_ref().map(|r| r.len()), nested.as_ref().map(|r| r.len()), "{}", sql);
                }
            }
            if sql.contains("LIMIT") {
                // (Whether a table is long enough for threads changes with
                // where the store holds it: not a reason for other rows.)
                assert_eq!(several, one, "{} ({})", sql, n);
            }
            for _ in 0..2 {
                let again = stmt(&Split(&db, false.into()), "");
                if sql.contains("LIMIT") || sql.contains("ORDER") {
                    assert_eq!(again, several, "{}", sql);
                } else {
                    assert_eq!(sorted(&again), sorted(&several), "{}", sql);
                }
            }
        }
        assert!(split > 200 && some > 200, "{} split, {} with rows", split, some);
    }

    /// MySQL 8.0.46's answers. `tm = s` compares texts, and so does
    /// tm IN (SELECT s ...): it found, and deleted, what is not equal. In a
    /// list each is read as a time: '10:0' beside a column was lost.
    #[test]
    fn clock_list_with_a_column_does_not_match_invalid_text_to_midnight() {
        let mut db = crate::testkit::Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.lax = true;
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, tm TIME, t3 TIME(3))");
        db.ok("INSERT INTO t VALUES(1,'00:00','09:00'),(2,'09:30','09:30'),(3,NULL,'09:30'),(4,'09:30',NULL)");
        for invalid in ["'nope'", "''", "0x05"] {
            for members in [format!("t3,{invalid}"), format!("{invalid},t3")] {
                let sql = format!("SELECT tm IN ({members}),tm NOT IN ({members}) FROM t ORDER BY id");
                assert_eq!(db.q(&sql), "0|1, 1|0, NULL|NULL, NULL|NULL", "{sql}");
            }
        }
        assert_eq!(db.ok("DELETE FROM t WHERE tm IN (t3, 'nope')").affected, 1);
        assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "1, 3, 4");
    }

    #[test]
    fn a_clock_match_precedes_a_later_conversion_in_a_strict_write() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, tm TIME, t3 TIME(3), hit INT)");
        db.ok("INSERT INTO t VALUES(1,'00:00','00:00',0),(2,'09:30','09:30',0)");
        for invalid in ["'nope'", "''", "0x05", "'2024-05-06'"] {
            assert_eq!(db.ok(&format!("DELETE FROM t WHERE tm NOT IN (t3,{invalid})")).affected, 0);
            assert!(db.err(&format!("UPDATE t SET hit=1 WHERE tm IN ({invalid},t3)")).to_lowercase().contains("time"));
        }
        assert_eq!(db.ok("UPDATE t SET hit=1 WHERE tm IN (t3,'nope')").affected, 2);
    }

    #[test]
    fn a_null_clock_cannot_skip_validation_by_matching_a_list_member() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE t(id INT PRIMARY KEY,h TIME,b TIME)");
        db.ok("INSERT INTO t VALUES(1,NULL,'00:00'),(2,'00:00','00:00')");
        for probe in ["h", "NULLIF(h,h)", "IF(1,h,b)", "ADDTIME(h,0)"] {
            for lit in ["'x'", "'2024-05-06'", "0x05"] {
                let sql = format!("DELETE FROM t WHERE {probe} IN (b,{lit})");
                assert!(db.err(&sql).to_lowercase().contains("time"), "{sql}");
                assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "1, 2");
            }
        }
    }

    #[test]
    fn times_in_lists_and_subqueries() {
        let d = crate::testkit::Db::new();
        for (t, keys) in [("q", ""), ("k", ", KEY (tm), KEY (s), KEY (i)")] {
            d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, tm TIME, t3 TIME(3), dt DATETIME, d DATE, s VARCHAR(30), i INT{})", t, keys));
            d.ok(&format!("INSERT INTO {} VALUES (1,'10:00:00','10:00:00','2024-01-01 10:00:00','2024-01-01','10:0',100000),(2,'09:30:00','09:30:00.5','2024-01-02 09:30:00','2024-01-02','09:30:00',93000),(3,'11:00:00','11:00:00','2024-01-03 11:00:00','2024-01-03','nope',11),(4,NULL,NULL,NULL,NULL,NULL,NULL),(5,'-01:02:03','-01:02:03','2024-01-05','2024-01-05','-1:2:3',-10203),(6,'00:00:00','00:00:00','2024-01-06','2024-01-06','',0),(7,'09:30:00','09:30:00','2024-01-07 09:30:00','2024-01-07','9:30',93000)", t));
        }
        d.ok("CREATE VIEW v AS SELECT s AS x, i AS n FROM q");
        for (cond, want) in [
            // A subquery's column, by its type.
            ("tm IN (SELECT s FROM q)", "2, 7"),
            ("tm IN (SELECT s FROM k)", "2, 7"),
            ("tm = ANY (SELECT CONCAT(s, '') FROM q)", "2, 7"),
            ("tm NOT IN (SELECT s FROM q WHERE id <> 4)", "1, 3, 5, 6"),
            ("tm <> ALL (SELECT s FROM q WHERE id <> 4)", "1, 3, 5, 6"),
            ("tm IN (SELECT s FROM q x WHERE x.id = o.id)", "2"),
            ("tm = (SELECT s FROM q x WHERE x.id = o.id)", "2"),
            ("(id, tm) IN (SELECT id, s FROM q)", "2"),
            ("tm IN (SELECT * FROM (SELECT s FROM q) x)", "2, 7"),
            ("tm IN (SELECT s FROM (SELECT * FROM q) x)", "2, 7"),
            ("tm IN (SELECT x FROM v)", "2, 7"),
            ("tm IN (SELECT o.s FROM q)", "2"),
            ("tm IN (SELECT i FROM q)", "1, 2, 5, 6, 7"),
            ("tm IN (SELECT n FROM v)", "1, 2, 5, 6, 7"),
            ("tm IN (SELECT i FROM q UNION SELECT '9:30')", "1, 2, 5, 6, 7"),
            ("tm IN (SELECT s FROM q UNION SELECT '9:30')", "2, 7"),
            ("tm IN (SELECT t3 FROM q)", "1, 2, 3, 5, 6, 7"),
            ("t3 IN (SELECT tm FROM q)", "1, 3, 5, 6, 7"),
            ("t3 IN (SELECT CAST(tm AS CHAR) FROM q)", ""),
            ("tm IN (SELECT dt FROM q)", ""),
            ("tm NOT IN (SELECT dt FROM q WHERE id <> 4)", "1, 2, 3, 5, 6, 7"),
            ("tm IN (SELECT '10:0')", "1"),
            ("tm IN (SELECT s FROM q WHERE 1 = 0)", ""),
            ("i IN (SELECT tm FROM q)", "1, 2, 5, 6, 7"),
            ("i = (SELECT tm FROM q WHERE id = 1)", "1"),
            ("s IN (SELECT tm FROM q)", "2"),
            ("'10:0' IN (SELECT tm FROM q)", "1, 2, 3, 4, 5, 6, 7"),
            // A list.
            ("tm IN (s, '10:0')", "1, 2, 5, 7"),
            ("tm IN ('10:0', s)", "1, 2, 5, 7"),
            ("tm NOT IN (s, '10:0')", "3, 6"),
            ("tm IN (s)", "2"),
            ("tm IN (s, 100000)", "1, 2, 5, 7"),
            ("tm IN (s, t3)", "1, 2, 3, 5, 6, 7"),
            ("tm IN (i, '11:00')", "1, 2, 3, 5, 6, 7"),
            ("tm IN (s, dt)", ""),
            ("tm NOT IN (s, dt)", "1, 2, 3, 5, 6, 7"),
            ("tm IN (s, 5, dt)", "1, 2, 3, 5, 6, 7"),
            ("i IN (s, tm)", "1, 2, 5, 6, 7"),
            ("'2024-1-1' IN (d, dt)", "1"),
            ("CASE tm WHEN s THEN 1 WHEN '10:0' THEN 2 END > 0", "1, 2, 5, 7"),
            ("tm IN ('10:0', 'no')", "1, 6"),
            ("tm NOT IN ('10:0', 'no')", "2, 3, 5, 7"),
            ("tm IN (NULL, '10:0')", "1"),
            ("tm NOT IN (NULL, '10:0')", ""),
            ("tm IN ('10:0', '09:30:00')", "1, 2, 7"),
        ] {
            for t in ["q", "k"] {
                assert_eq!(d.q(&format!("SELECT id FROM {} o WHERE {} ORDER BY id", t, cond)), want, "{} of {}", cond, t);
            }
        }
        d.ok("UPDATE q SET i = tm IN (SELECT s FROM k)");
        assert_eq!(d.q("SELECT id FROM q WHERE i = 1 ORDER BY id"), "2, 7");
        d.ok("DELETE FROM k WHERE tm IN (SELECT s FROM q)");
        assert_eq!(d.q("SELECT id FROM k ORDER BY id"), "1, 3, 4, 5, 6");
    }

    #[test]
    fn range_day_checks_text_and_binary_before_changing_rows() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, tm TIME)");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01','00:05:00')");
        let day = "Incorrect date value: '0' for column 'd' at row 1";
        for (pred, want) in [("d BETWEEN '0' AND tm", day), ("d BETWEEN 0x05 AND tm", "Incorrect datetime value"), ("d NOT BETWEEN NULL AND '0'", day), ("tm NOT BETWEEN 0x05 AND d", "Incorrect datetime value")] {
            let err = db.err(&format!("DELETE FROM r WHERE {}", pred));
            assert!(err.contains(want), "{}: {}", pred, err);
            assert_eq!(db.q("SELECT id FROM r"), "1");
            db.ok(&format!("CREATE TABLE ck(id INT PRIMARY KEY, d DATE, tm TIME, CHECK ({}))", pred));
            assert!(db.err("INSERT INTO ck VALUES(1,'2024-01-01','00:05:00')").contains("Check constraint"));
            db.ok("DROP TABLE ck");
        }
    }

    #[test]
    fn a_binary_time_range_keeps_a_text_endpoint_in_byte_order() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, tm TIME, s VARCHAR(20))");
        db.ok("INSERT INTO r VALUES(1,'00:05:00','2x'),(2,'10:00:00','2024-01-02'),(3,NULL,NULL),(4,'-01:00:00','abc'),(5,'838:59:59',''),(6,'00:00:05','2024-05-00'),(7,'00:00:00','x')");
        for (x, want) in [("'x'", "1, 2, 4, 5, 6, 7"), ("'25:61:00'", "1, 2, 4, 6, 7"), ("s", "1, 2, 4, 6, 7"), ("IF(1, 'x', '10:00')", "1, 2, 4, 5, 6, 7")] {
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE tm BETWEEN 0x05 AND {x} ORDER BY id")), want);
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE tm BETWEEN {x} AND 0x05 ORDER BY id")), "");
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE tm NOT BETWEEN {x} AND 0x05 ORDER BY id")), "1, 2, 4, 5, 6, 7");
        }
        assert_eq!(db.q("SELECT id FROM r WHERE tm BETWEEN '' AND 0x05 ORDER BY id"), "");
    }

    #[test]
    fn a_case_on_a_temporal_nullif_compares_each_value() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, m DATETIME, f DOUBLE, b BIT(8))");
        db.ok("INSERT INTO r VALUES(1,'2024-05-06',0,0),(2,'2024-05-06 10:11:12',7,55),(3,NULL,0.5,7)");
        assert_eq!(db.q("SELECT CASE NULLIF(m,f) WHEN '7.0' THEN 1 WHEN b THEN 2 ELSE 3 END FROM r ORDER BY id"), "3, 3, 3");
    }

    #[test]
    fn a_mixed_range_reads_binary_constants_by_the_comparison_type() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, i INT, d DATE, h TIME)");
        db.ok("INSERT INTO r VALUES(1,7,'2024-05-06','10:00:00'),(2,55,'2024-05-07','00:00:55'),(3,NULL,NULL,NULL)");
        assert_eq!(db.q("SELECT id FROM r WHERE b'110111' BETWEEN '7.0' AND i"), "2");
        assert_eq!(db.q("SELECT id FROM r WHERE b'110111' BETWEEN i AND h ORDER BY id"), "1, 2");
        assert!(db.run("DELETE FROM r WHERE b'110111' NOT BETWEEN d AND '0'").err().unwrap().contains("date value"));
        assert_eq!(db.q("SELECT COUNT(*) FROM r"), "3");
    }

    #[test]
    fn a_mixed_range_reads_the_digits_of_a_computed_date() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, f DOUBLE)");
        db.ok("INSERT INTO r VALUES(1,'2024-05-06',1e20),(2,'2024-05-07',0),(3,NULL,7)");
        assert_eq!(db.q("SELECT id FROM r WHERE NULLIF(d,0.5) NOT BETWEEN TIME'10:11:12' AND f"), "2");
    }

    #[test]
    fn a_mixed_range_uses_numeric_calendar_extrema() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, m DATETIME, s VARCHAR(8), y YEAR, b BIT(8))");
        db.ok("INSERT INTO r VALUES(1,'2024-05-06','2024-05-06','x',2024,0),(2,NULL,NULL,'0',0,55)");
        assert_eq!(db.q("SELECT id FROM r WHERE LEAST(d,s)=y"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE NOT LEAST(m,5e-1)"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE LEAST(d,s) BETWEEN 7.00 AND 'x'"), "");
        assert_eq!(db.q("SELECT CASE LEAST(m,5e-1) WHEN s THEN 1 WHEN b THEN 2 ELSE 3 END FROM r ORDER BY id"), "3, 3");
    }

    #[test]
    fn a_mixed_range_distinguishes_a_computed_text_from_a_zero_date() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, m DATETIME, t VARCHAR(8))");
        db.ok("INSERT INTO r VALUES(1,'2024-05-06','x'),(2,'2024-05-07','20200101')");
        assert_eq!(db.q("SELECT NULLIF(m,0)>=IF(id=1,t,-3) FROM r ORDER BY id"), "NULL, NULL");
    }

    #[test]
    fn a_mixed_range_takes_a_cached_date_as_an_integer() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, u BIGINT UNSIGNED)");
        db.ok("INSERT INTO r VALUES(1,7),(2,20240506),(3,NULL)");
        assert_eq!(db.q("SELECT NULLIF(DATE'2024-05-06',u) FROM r ORDER BY id"), "20240506, NULL, 20240506");
    }

    #[test]
    fn a_mixed_range_reads_an_enum_index_after_nullif() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, e ENUM('x','0','abc'), y YEAR)");
        db.ok("INSERT INTO r VALUES(1,'x',2020),(2,'0',2020),(3,NULL,2020)");
        assert_eq!(db.q("SELECT id FROM r WHERE 0 NOT BETWEEN NULLIF(e,'abc') AND y ORDER BY id"), "1, 2");
    }

    #[test]
    fn a_mixed_range_keeps_a_json_string_distinct_from_a_number() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, j JSON, h TIME, n DECIMAL(8,2))");
        db.ok(r#"INSERT INTO r VALUES(1,'7','00:00:07',10),(2,'"7"','00:00:07',10)"#);
        assert_eq!(db.q("SELECT id FROM r WHERE IFNULL(j,j) NOT BETWEEN NULLIF(h,n) AND n ORDER BY id"), "2");
    }

    #[test]
    fn a_year_uses_only_the_year_of_a_constant_calendar_extremum() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, y YEAR, d DATE, s VARCHAR(8))");
        db.ok("INSERT INTO r VALUES(1,2024,'2024-05-06','x'),(2,2020,'2020-01-01','x')");
        assert_eq!(db.q("SELECT id FROM r WHERE y=LEAST(DATE'2024-05-06','')"), "1");
        assert_eq!(db.q("SELECT id FROM r WHERE LEAST(DATE'2024-05-06','2020-01-01')=y"), "2");
        assert_eq!(db.q("SELECT id FROM r WHERE y=LEAST(d,s)"), "");
    }

    #[test]
    fn a_mixed_range_preserves_all_digits_of_a_calendar_maximum() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, e ENUM('x','0'), u BIGINT UNSIGNED)");
        db.ok("INSERT INTO r VALUES(1,'2024-05-06','x',7),(2,'2024-05-07','0',9),(3,NULL,NULL,0)");
        assert_eq!(db.q("SELECT id FROM r WHERE GREATEST(e,d) BETWEEN u AND 200000000 ORDER BY id"), "1, 2");
    }

    #[test]
    fn a_mixed_range_reads_the_selected_bytes_of_ifnull() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, f DOUBLE)");
        db.ok("INSERT INTO r VALUES(1,7),(2,8)");
        assert_eq!(db.q("SELECT id FROM r WHERE IFNULL(b'110111',f) BETWEEN f AND DATE'2024-05-06'"), "1");
        assert_eq!(db.q("SELECT IFNULL(TIME'10:11:12','7.0') BETWEEN TIME'10:11:12' AND TIMESTAMP'2024-05-06 00:00:00'"), "1");
    }

    #[test]
    fn a_mixed_range_validates_the_selected_extremum_before_writing() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, h TIME, t VARCHAR(10), b BIT(8))");
        db.ok("INSERT INTO r VALUES(1,'10:11:12','0',7)");
        assert!(db.run("DELETE FROM r WHERE NULLIF(TIME'10:11:12',b) NOT BETWEEN DATE'2024-05-06' AND LEAST(t,h)").is_err());
        assert_eq!(db.q("SELECT id FROM r"), "1");
    }

    #[test]
    fn range_day_places_the_clock_on_the_statement_date() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, tm TIME, hit INT, KEY(d))");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01','10:11:12',0),(2,'2030-12-31','-01:00:00',0),(3,NULL,NULL,0)");
        assert_eq!(db.q("SELECT d BETWEEN tm AND d, d BETWEEN d AND tm FROM r ORDER BY id"), "0|1, 1|0, NULL|NULL");
        assert_eq!(db.ok("UPDATE r SET hit=1 WHERE d BETWEEN DATE '2024-01-01' AND TIME '10:11:12'").affected, 1);
        assert_eq!(db.q("SELECT id FROM r WHERE hit=1"), "1");
        assert_eq!(db.ok("DELETE FROM r WHERE d BETWEEN tm AND d").affected, 1);
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 3");
    }

    #[test]
    fn range_day_nullif_keeps_its_date_between_clocks() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, k DATE, tm TIME)");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01','2024-01-01','10:11:12'),(2,'2024-01-01','2024-05-13','20:00:00'),(3,'2024-05-05','2001-03-02','00:00:00')");
        let predicate = "NULLIF(d,k) NOT BETWEEN TIME '10:11:12' AND tm";
        assert_eq!(db.q(&format!("SELECT {} FROM r ORDER BY id", predicate)), "NULL, 1, 1");
        assert_eq!(db.ok(&format!("DELETE FROM r WHERE {}", predicate)).affected, 2);
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1");
    }

    #[test]
    fn range_day_rejects_invalid_computed_text_in_a_strict_write() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE)");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01')");
        assert!(db.run("DELETE FROM r WHERE d BETWEEN CONCAT('x','') AND TIME '10:00:00'").is_err());
        assert_eq!(db.q("SELECT id FROM r"), "1");
    }

    #[test]
    fn range_day_known_endpoint_can_exclude_a_row() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, KEY(d))");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01'),(2,'2024-05-05'),(3,NULL)");
        assert_eq!(db.q("SELECT d BETWEEN NULL AND DATE '2024-01-01', d NOT BETWEEN DATE '2024-05-05' AND NULL FROM r ORDER BY id"), "NULL|1, 0|NULL, NULL|NULL");
        assert_eq!(db.ok("DELETE FROM r WHERE d NOT BETWEEN NULL AND DATE '2024-01-01'").affected, 1);
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 3");
    }

    #[test]
    fn nullif_of_a_day_keeps_its_digits_in_a_numeric_range_or_list() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, k DATE, dt DATETIME)");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01','2024-05-13','2024-01-01'), (2,'2024-05-05','2001-03-02','2024-05-05 01:02:03')");
        assert_eq!(db.q("SELECT id FROM r WHERE 20240101 BETWEEN d AND NULLIF(d,k)"), "1");
        assert_eq!(db.q("SELECT id FROM r WHERE NULLIF(d,k) IN (dt, 20240505)"), "2");
        assert_eq!(db.ok("DELETE FROM r WHERE NULLIF(d,k) IN (5,dt)").affected, 0);
    }

    #[test]
    fn a_stored_comparison_validates_only_the_dates_it_uses() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, g INT AS (d IN (20240101, 'x')) STORED, KEY ((CAST((d BETWEEN '' AND '2024-02-01') AS SIGNED))))");
        db.ok("INSERT INTO r(id,d) VALUES (1,NULL)");
        assert_eq!(db.q("SELECT g FROM r"), "NULL");
        db.ok("CREATE TABLE u(id INT PRIMARY KEY, d DATE, g INT AS (d IN (20240101, 'x')) STORED)");
        db.ok("INSERT INTO u(id,d) VALUES (1,'2024-01-01')");
        assert_eq!(db.q("SELECT g FROM u"), "1");
        assert!(!db.err("INSERT INTO u(id,d) VALUES (2,'2024-01-02')").is_empty());
        assert_eq!(db.q("SELECT id FROM u ORDER BY id"), "1");
    }

    #[test]
    fn a_partial_day_in_a_text_range_follows_the_session() {
        let mut db = crate::testkit::Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.lax = true;
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, s VARCHAR(20))");
        db.ok("INSERT INTO r VALUES(1,'2024-01-02','2024-01-02'), (2,'2024-05-00','2024-05-00')");
        let q = "SELECT id FROM r WHERE d BETWEEN s AND '2024-05-00' ORDER BY id";
        assert_eq!(db.q(q), "1, 2");
        db.s.modes = crate::session::mode_bits(crate::session::DEFAULT_SQL_MODE);
        db.s.lax = false;
        assert_eq!(db.err("DELETE FROM r WHERE d BETWEEN s AND '2024-05-00'"), "Incorrect date value: '2024-05-00' for column 'd' at row 1");
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 2");
    }

    #[test]
    fn a_date_extreme_distinguishes_a_document_constant_from_a_column() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, j JSON)");
        db.ok("INSERT INTO r VALUES(1,'2024-01-02','7'),(2,NULL,'7')");
        assert_eq!(db.q("SELECT GREATEST(d,CAST('7' AS JSON)), GREATEST(d,j) FROM r ORDER BY id"),
            "16383-15-31|2024-01-02, NULL|NULL");
        assert_eq!(db.q("SELECT HEX(LEAST(d,0x05)) FROM r ORDER BY id"), "323032342D30312D3032, NULL");
        assert!(db.err("DELETE FROM r WHERE LEAST(d,0x05)").contains("incorrect date"));
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 2");
    }

    #[test]
    fn calendar_compared_to_a_conditional_clock_or_number() {
        let mut db = crate::testkit::Db::new();
        db.s.modes = crate::session::mode_bits("STRICT_TRANS_TABLES");
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, dt DATETIME, a TIME, n INT, e DATE)");
        db.ok("INSERT INTO r VALUES(3,'2024-01-01','2024-01-01','100:00:00',0,NULL),\
            (4,'2024-05-06','2024-05-06','00:00:00',7,'2024-05-07'),\
            (5,'2024-05-06','2024-05-06','09:30:00',9,'2024-05-06'),(6,NULL,NULL,NULL,1,'2024-01-01')");
        for branch in ["IF(n,a,0)", "CASE WHEN n THEN a ELSE 0 END"] {
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE d >= {branch} ORDER BY id")), "3");
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE {branch} > dt ORDER BY id")), "4, 5");
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE dt <=> {branch} ORDER BY id")), "6");
        }
        assert_eq!(db.q("SELECT id FROM r WHERE dt >= IF(n,a,7) ORDER BY id"), "");
        assert!(db.run("DELETE FROM r WHERE IF(n,d,7) <= e").is_err());
        assert_eq!(db.ok("UPDATE r SET n = 2 WHERE d < CASE WHEN n THEN dt ELSE 93000 END").affected, 0);
        assert_eq!(db.ok("DELETE FROM r WHERE e >= IF(n,d,7)").affected, 2);
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "3, 6");
    }

    #[test]
    fn a_numeric_date_bound_beside_text_keeps_only_the_date_digits() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, s VARCHAR(20))");
        db.ok("INSERT INTO r VALUES(1,'2023-12-31','0'),(2,'2024-01-01','0'),(3,'2024-01-02','0')");
        for n in ["240101", "20240101", "20240101000000", "20240101101112"] {
            let expr = format!("d BETWEEN s AND {}", n);
            assert_eq!(db.q(&format!("SELECT {} FROM r ORDER BY id", expr)), "1, 1, 0");
        }
        assert_eq!(db.ok("DELETE FROM r WHERE d NOT BETWEEN s AND 20240101101112").affected, 1);
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 2");
    }

    #[test]
    fn strings_in_a_year_list_do_not_take_a_numeric_prefix() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, s VARCHAR(20))");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01','2024-01-01')");
        assert_eq!(db.ok("DELETE FROM r WHERE YEAR(d) IN ('2024-01-01','2024-05-05')").affected, 0);
        assert!(db.err("DELETE FROM r WHERE YEAR(d) IN (s,'2024-05-05')").contains("Truncated incorrect DOUBLE"));
        assert_eq!(db.ok("DELETE FROM r WHERE YEAR(d) IN ('2024','2023')").affected, 1);
    }

    #[test]
    fn a_partial_day_in_a_list_is_distinct_from_the_zero_date() {
        let mut db = crate::testkit::Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.lax = true;
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, s VARCHAR(20))");
        db.ok("INSERT INTO r VALUES(1,'2024-01-02','2024-01-02'),(2,'2024-05-00','2024-05-00'),(3,'0000-00-00','')");
        for n in ["240101", "20240101", "20240101000000", "20240101101112"] {
            assert_eq!(db.q(&format!("SELECT id FROM r WHERE d BETWEEN s AND {n} ORDER BY id")), "3");
        }
        db.s.modes = crate::session::mode_bits(crate::session::DEFAULT_SQL_MODE);
        db.s.lax = false;
        assert_eq!(db.ok("DELETE FROM r WHERE d IN ('2024-05-00','2024-00-31')").affected, 1);
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 3");
    }

    #[test]
    fn a_scalar_day_is_midnight_in_a_numeric_time_range() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, tm TIME)");
        db.ok("CREATE TABLE o(d DATE)");
        db.ok("INSERT INTO r VALUES(1,'00:00:00'),(2,'10:11:12')");
        let sql = "DELETE FROM r WHERE tm BETWEEN (SELECT d FROM o) AND 5";
        assert_eq!(db.ok(sql).affected, 0);
        db.ok("INSERT INTO o VALUES('2024-01-01')");
        assert_eq!(db.ok("DELETE FROM r WHERE tm BETWEEN 5 AND (SELECT d FROM o)").affected, 0);
        assert_eq!(db.ok(sql).affected, 1);
        assert_eq!(db.q("SELECT id FROM r"), "2");
    }

    #[test]
    fn a_text_and_a_numeric_bound_use_the_digits_of_the_selected_day() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY, d DATE, dt DATETIME, s VARCHAR(20), n INT)");
        db.ok("INSERT INTO r VALUES(1,'2024-01-01','2024-01-01 10:11:12','2024-01-01',20240101)");
        assert_eq!(db.q("SELECT dt BETWEEN s AND 20240101, COALESCE(d,dt) BETWEEN s AND n FROM r"), "1|0");
        // Strict writes reject the numeric truncation of the text.
        assert!(db.err("DELETE FROM r WHERE dt NOT BETWEEN s AND 20240101").contains("Truncated incorrect DOUBLE"));
        db.ok("UPDATE r SET s='2024'");
        assert_eq!(db.ok("DELETE FROM r WHERE dt NOT BETWEEN s AND 20240101").affected, 0);
    }

    #[test]
    fn dates_are_compared_as_dates() {
        let db = Mem::default();
        run(&db, "CREATE TABLE ev (id INT PRIMARY KEY, d DATE, dt DATETIME, d3 DATETIME(3), s VARCHAR(30), KEY(dt))").unwrap();
        run(&db, "INSERT INTO ev VALUES (1,'2026-03-01','2026-03-01 00:00:00','2026-03-01 00:00:00.000','2026-3-1'),(2,'2026-03-02','2026-03-02 10:00:00','2026-03-02 10:00:00.500','nope'),(3,'2026-10-02','2026-10-02 23:59:59','2026-10-02 23:59:59.999',NULL)").unwrap();
        let ask = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { unreachable!() };
            select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess())
        };
        for (cond, want) in [
            ("dt = '2026-03-01'", "1"),
            ("d3 = '2026-3-1'", "1"),
            ("dt >= '2026-03-02T10:00:00'", "2,3"),
            ("dt > '2026-03-02T10:00:00'", "3"),
            ("d < '2026/8/2'", "1,2"),
            ("d <= '2026-03-02 00:00:00'", "1,2"),
            ("dt BETWEEN 20260301 AND '2026-03-02 10:00'", "1,2"),
            ("d IN ('2026-3-2', '2026-10-2')", "2,3"),
            ("d = DATE(dt)", "1,2,3"),
            ("dt = d", "1"),
            ("dt = s", "1"),
            ("dt > s", "2"),
            ("dt < DATE_SUB('2026-03-03', INTERVAL 1 DAY)", "1"),
            ("dt >= d + INTERVAL 10 HOUR", "2,3"),
            ("HOUR(dt) = 10", "2"),
        ] {
            let got = ask(&format!("SELECT id FROM ev WHERE {} ORDER BY id", cond)).unwrap();
            assert_eq!(got.rows.iter().map(|r| r[0].to_text().unwrap()).collect::<Vec<_>>().join(","), want, "{}", cond);
        }
        let r = ask("SELECT DATE(dt), DATE_ADD(d, INTERVAL 1 DAY), DATE_ADD(d, INTERVAL 1 HOUR), COALESCE(d, d3), MAX(dt), CONCAT(d, '') FROM ev WHERE id = 1").unwrap();
        assert_eq!(r.columns.iter().map(|c| c.kind.clone()).collect::<Vec<_>>(), [Some(Kind::Date), Some(Kind::Date), Some(Kind::DateTime { fsp: 0 }), Some(Kind::DateTime { fsp: 3 }), Some(Kind::DateTime { fsp: 0 }), None]);
        assert_eq!(r.rows[0][3], Value::Text("2026-03-01 00:00:00.000".into()));
        assert_eq!(ask("SELECT COUNT(*) FROM ev WHERE dt > 5 AND dt NOT IN ('nope', 'x') AND d BETWEEN 'a' AND 20270101").unwrap().rows[0][0], Value::Int(3));
        let e = ask("SELECT id FROM ev WHERE dt > 'nope'").unwrap_err();
        assert!(e.contains("Incorrect DATETIME value: 'nope'"), "{}", e);
        assert!(run(&db, "DELETE FROM ev WHERE d < 'nope'").is_err());
        assert!(ask("SELECT id FROM ev WHERE d IN ('nope')").is_err(), "one value is =");
    }

    #[test]
    fn times_are_compared_as_times() {
        let db = Mem::default();
        run(&db, "CREATE TABLE w (id INT PRIMARY KEY, tm TIME, s VARCHAR(30), n INT, t3 TIME(3), d DATE, KEY(tm))").unwrap();
        run(&db, "INSERT INTO w VALUES (1,'10:0','9:30',93000,'10:00:00.5','2026-03-01'),(2,'-5:0:0','10:0',0,'-5:0:0','2026-03-01'),(3,'100:00:00','nope',5,0,'2026-03-01'),(4,'','',100000,'9:0:0','2026-03-01'),(5,93000,'09:30:00',93000,'9:30:0','2026-03-01'),(6,NULL,NULL,NULL,NULL,NULL)").unwrap();
        let ask = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { unreachable!() };
            let r = select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess()).unwrap();
            r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(",")
        };
        // Every answer is MySQL 8.0's.
        for (cond, want) in [
            ("tm = '10:0'", "1"),
            ("tm > '9:30'", "1,3"),
            ("tm < '-4:0'", "2"),
            ("tm <> '10:0'", "2,3,4,5"),
            ("tm <=> NULL", "6"),
            ("tm = 'nope'", ""),
            ("tm = s", "5"),
            ("tm = n", "5"),
            ("tm > 90000", "1,3,5"),
            ("tm = t3", "2,5"),
            ("tm BETWEEN '9:00' AND '10:30'", "1,5"),
            ("tm IN ('9:30', 0)", "4,5"),
            ("t3 = '10:00:00.500'", "1"),
            ("tm = '2026-01-01 10:00:00'", "1"),
            ("tm = (SELECT '10:0')", "1"),
            ("tm IN (SELECT tm FROM w)", "1,2,3,4,5"),
            ("tm + 0 > 93000", "1,3"),
            ("NULLIF(tm, '10:0') IS NULL", "1,6"),
            ("CASE tm WHEN '10:0' THEN 1 ELSE 0 END", "1"),
            ("tm = CAST('10:0' AS TIME)", "1"),
        ] {
            assert_eq!(ask(&format!("SELECT id FROM w WHERE {} ORDER BY id", cond)), want, "{}", cond);
        }
        assert_eq!(ask("SELECT tm FROM w ORDER BY tm"), "NULL,-05:00:00,00:00:00,09:30:00,10:00:00,100:00:00");
        assert_eq!(ask("SELECT MIN(tm), MAX(tm), SUM(tm), MAX(GREATEST(tm, t3)) FROM w"), "-05:00:00 100:00:00 1143000 100:00:00.000");
        for bad in ["'nope'", "'839:00:00'", "'999999999 00:00'", "'999999999:00:00'", "'10:61'", "'2026-01-05'", "20260105", "'10:00:00abc'"] {
            assert!(run(&db, &format!("INSERT INTO w (id, tm) VALUES (9, {})", bad)).unwrap_err().contains("Incorrect time value"), "{}", bad);
        }
    }

    #[test]
    fn dates_are_stored_as_mysql_stores_them() {
        let db = Mem::default();
        run(&db, "CREATE TABLE s (id INT PRIMARY KEY, d DATE, dt DATETIME, d3 DATETIME(3))").unwrap();
        let put = |v: &str| -> Result<String, String> {
            run(&db, &format!("REPLACE INTO s VALUES (1, {0}, {0}, {0})", v))?;
            Ok(q(&db, "SELECT CONCAT_WS('|', d, dt, d3) FROM s")[0][0].clone())
        };
        for (v, want) in [
            ("'2026-12-31 23:59:59.9996'", "2027-01-01|2027-01-01 00:00:00|2027-01-01 00:00:00.000"),
            ("'2026-01-05 10:00:00.789'", "2026-01-05|2026-01-05 10:00:01|2026-01-05 10:00:00.789"),
            ("'2026/1/5'", "2026-01-05|2026-01-05 00:00:00|2026-01-05 00:00:00.000"),
            ("20260105101112", "2026-01-05|2026-01-05 10:11:12|2026-01-05 10:11:12.000"),
            ("'26-01-05'", "2026-01-05|2026-01-05 00:00:00|2026-01-05 00:00:00.000"),
            ("'2026-01-05 23:59:59.9999999+02:00'", "2026-01-05|2026-01-05 22:00:00|2026-01-05 22:00:00.000"),
            ("'2026-01-05 10:00:00+02:00'", "2026-01-05|2026-01-05 08:00:00|2026-01-05 08:00:00.000"),
        ] {
            assert_eq!(put(v).unwrap(), want, "{}", v);
        }
        for bad in ["'2026-02-30'", "'2026-01-05 garbage'", "'2026-01-05 25:00:00'", "'2026-01-05T10:00:00Z'", "''", "5", "'0000-00-00'"] {
            assert!(put(bad).unwrap_err().contains("Incorrect date value"), "{}", bad);
        }
    }

    #[test]
    fn having_without_groups_filters_rows() {
        let db = setup();
        assert_eq!(q(&db, "SELECT id FROM users HAVING id = 2"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT id + 1 AS n FROM users WHERE id < 3 HAVING n = 3 LIMIT 1"), vec![vec!["3"]]);
        assert_eq!(q(&db, "SELECT u.id FROM users u HAVING u.id > 3"), vec![vec!["4"]]);
        assert!(q(&db, "SELECT id FROM users HAVING 0").is_empty());
        assert!(q(&db, "SELECT 1 AS k HAVING k = 2").is_empty());
        let Stmt::Select(sel) = crate::parse_script("SELECT id FROM users HAVING age = 30").unwrap().remove(0).stmt else { unreachable!() };
        assert!(select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess()).unwrap_err().contains("Unknown column 'age' in 'having clause'"));
    }

    /// The answers are MySQL 8.0's.
    #[test]
    fn decimals_of_65_digits() {
        let db = Mem::default();
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, w DECIMAL(65,30), b DECIMAL(65,0), KEY kw (w), UNIQUE KEY kb (b DESC))").unwrap();
        let most = "9".repeat(65);
        run(&db, &format!("INSERT INTO d VALUES (1, '-12345678901234567890123456789012345.123456789012345678901234567895', 1), (2, 99999999999999999999999999999999999.999999999999999999999999999999, {0}), (3, 0.5, -{0}), (4, NULL, 170141183460469231731687303715884105727), (5, -0.5, -170141183460469231731687303715884105728)", most)).unwrap();
        for (sql, want) in [
            ("SELECT (SELECT GROUP_CONCAT(id ORDER BY w) FROM d WHERE id <> 4), GROUP_CONCAT(id ORDER BY b) FROM d", "1,5,3,2|3,5,1,4,2"),
            ("SELECT GROUP_CONCAT(id ORDER BY id) FROM d WHERE w < 0", "1,5"),
            ("SELECT GROUP_CONCAT(id ORDER BY id) FROM d FORCE INDEX (kb) WHERE b >= 170141183460469231731687303715884105727", "2,4"),
            ("SELECT id FROM d WHERE b = -170141183460469231731687303715884105728", "5"),
            ("SELECT p.id FROM d p JOIN d q ON p.b = q.b + 0.00 WHERE q.id = 2", "2"),
            ("SELECT AVG(((2.61 / id) / (1.5 / id))), SUM(b), MAX(w), COUNT(DISTINCT w) FROM d", "1.74000000000000|0|99999999999999999999999999999999999.999999999999999999999999999999|4"),
            ("SELECT b * 0.1, b DIV 100000000000000000000000000000000000000000000000000000, b % 7 FROM d WHERE id = 2", "9999999999999999999999999999999999999999999999999999999999999999.9|999999999999|4"),
            // (P: CEIL of a wide decimal is a decimal, MySQL 8.0.45.)
            ("SELECT CEIL(w) * 9223372036854775807, FLOOR(w) * 54 FROM d WHERE id = 1", "-113868789553634907000073863000007380038242075930337415|-666666660666666666066666666606666684"),
            ("SELECT CEIL(w / 100000000000000000) * 100, FLOOR(w / 100000000000000000) * 9223372036854775807 FROM d WHERE id = 1", "-12345678901234567800|-1138687895536349070911688954730187953"),
            ("SELECT FLOOR(w), CEIL(w), ROUND(w, 2), ABS(w), SIGN(w), -w, TRUNCATE(b, -3) FROM d WHERE id = 1", "-12345678901234567890123456789012346|-12345678901234567890123456789012345|-12345678901234567890123456789012345.12|12345678901234567890123456789012345.123456789012345678901234567895|-1|12345678901234567890123456789012345.123456789012345678901234567895|0"),
            ("SELECT HEX(1.5), HEX(-2.5), HEX(18446744073709551615.0), HEX(2.5e0), HEX('1.5')", "2|FFFFFFFFFFFFFFFD|7FFFFFFFFFFFFFFF|2|312E35"),
            ("SELECT CAST(CAST(b AS JSON) AS DECIMAL(65,0)) = b, JSON_ARRAY(b) = CAST(CONCAT('[', b, ']') AS JSON) FROM d WHERE id = 2", "1|1"),
        ] {
            assert_eq!(q(&db, sql)[0].join("|"), want, "{}", sql);
        }
        for (sql, want) in [
            ("INSERT INTO d VALUES (6, 100000000000000000000000000000000000, 0)".to_string(), "Out of range value for column 'w' at row 1"),
            (format!("INSERT INTO d VALUES (6, 0, {}.5)", most), "Out of range value for column 'b' at row 1"),
            (format!("INSERT INTO d VALUES (6, 0, {})", most), "Duplicate entry"),
            ("CREATE TABLE e (a DECIMAL(66,1))".into(), "Too-big precision 66 specified for 'a'. Maximum is 65."),
            ("CREATE TABLE e (a DECIMAL(65,31))".into(), "Too big scale 31 specified for column 'a'. Maximum is 30."),
            ("CREATE TABLE e (a DECIMAL(3,4))".into(), "M must be >= D (column 'a')."),
            ("ALTER TABLE d ADD q DECIMAL(70,2)".into(), "Too-big precision 70"),
            ("INSERT INTO d VALUES (6, CAST(1 AS DECIMAL(66,0)), 0)".into(), "Too-big precision 66"),
        ] {
            assert!(run(&db, &sql).as_ref().is_err_and(|e| e.contains(want)), "{}", sql);
        }
        run(&db, "INSERT IGNORE INTO d VALUES (6, -100000000000000000000000000000000000, 5)").unwrap();
        assert_eq!(q(&db, "SELECT w FROM d WHERE id = 6")[0][0], "-99999999999999999999999999999999999.999999999999999999999999999999");
        run(&db, "CREATE TABLE f AS SELECT id, b, w / 2 AS t FROM d").unwrap();
        assert_eq!(q(&db, "SELECT b, t FROM f WHERE id = 2")[0].join("|"), format!("{}|50000000000000000000000000000000000.000000000000000000000000000000", most));
        run(&db, "DELETE FROM d WHERE w < -1").unwrap();
        run(&db, "UPDATE d SET b = b - 1 WHERE b > 0").unwrap();
        assert_eq!(q(&db, "SELECT id FROM d FORCE INDEX (kb) WHERE b > 1 ORDER BY b"), vec![vec!["4"], vec!["2"]]);
    }

    #[test]
    fn what_does_not_fit_is_an_error() {
        let db = Mem::default();
        run(&db, "CREATE TABLE n (id INT PRIMARY KEY, u BIGINT UNSIGNED, s INT)").unwrap();
        for e in [
            "9223372036854775807 * 9223372036854775807",
            "9223372036854775807 + 1",
            "18446744073709551615 + 1",
            "-9223372036854775808 DIV -1",
            "CAST(1 AS UNSIGNED) - 2",
            "1e308 * 10",
            "99999999999999999999999999999999999999999999999999999999999999999 * 1000000000000000000",
        ] {
            let r = run(&db, &format!("INSERT INTO n VALUES (1, {}, 0)", e));
            assert!(r.as_ref().is_err_and(|m| m.contains("value is out of range in '")), "{}: {:?}", e, r);
        }
        for (e, want) in [
            ("CAST('12345678901234567890.1234567890' AS DECIMAL(30,10)) / CAST('3.0000000000' AS DECIMAL(11,10))", "4115226300411522630.04115226300000"),
            ("9223372036854775807 * 2.0", "18446744073709551614.0"),
            ("CAST('12345678901234567890.1234567890' AS DECIMAL(30,10)) * CAST('3.0000000000' AS DECIMAL(11,10))", "37037036703703703670.37037036700000000000"),
            ("(1/3) * (1/3) * (1/3) * (1/3)", "0.0123456789629630"),
            ("-CAST(3 AS UNSIGNED)", "-3"),
            ("-(-1.5) + 0", "1.5"),
            ("-(-(-2))", "-2"),
            ("FROM_UNIXTIME(99999999999999999999999999999999999999)", "NULL"),
            ("SEC_TO_TIME(-99999999999999999999999)", "-838:59:59"),
        ] {
            assert_eq!(q(&db, &format!("SELECT {}", e)), vec![vec![want]], "{}", e);
        }
        run(&db, "INSERT INTO n VALUES (1, 18446744073709551615, 5), (2, 18446744073709551615, 5)").unwrap();
        assert_eq!(q(&db, "SELECT SUM(u) FROM n"), vec![vec!["36893488147419103230"]]);
        assert!(q_err(&db, "SELECT 'a' COLLATE utf8mb4_no_such_ci = 'A'").contains("Unknown collation: 'utf8mb4_no_such_ci'"));
        // IN, LIKE and BETWEEN bind tighter than =.
        assert_eq!(q(&db, "SELECT 1 = 2 IN (1, 2), 3 = 1 LIKE '1', 5 = 5 BETWEEN 0 AND 1"), vec![vec!["1", "0", "0"]]);
    }

    /// What each leaves behind was compared with MySQL 8.0.
    #[test]
    fn updates_and_deletes_over_joins() {
        let db = Mem::default();
        run(&db, "CREATE TABLE a (id INT PRIMARY KEY, x INT, y INT, k INT)").unwrap();
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY, x INT, y INT, k INT)").unwrap();
        run(&db, "INSERT INTO a VALUES (1,1,1,1),(2,2,2,1),(3,3,3,9)").unwrap();
        run(&db, "INSERT INTO b VALUES (1,10,10,1),(2,20,20,1),(3,30,30,2)").unwrap();
        let all = |t: &str| q(&db, &format!("SELECT * FROM {} ORDER BY id", t)).iter().map(|r| r.join(",")).collect::<Vec<_>>().join(" ");
        let does = |sql: &str, matched: u64, changed: u64| {
            let o = run(&db, sql).unwrap();
            assert_eq!((o.matched, o.affected), (matched, changed), "{}", sql);
        };
        does("UPDATE a JOIN b ON a.id = b.id SET a.x = a.x + 1, a.y = a.x", 3, 3);
        assert_eq!(all("a"), "1,2,2,1 2,3,3,1 3,4,4,9");
        does("UPDATE a JOIN b ON a.id = b.id SET a.x = 100, b.x = a.x", 6, 6);
        assert_eq!(all("b"), "1,100,10,1 2,100,20,1 3,100,30,2");
        does("UPDATE a, b SET b.y = 77, a.y = b.y WHERE a.id = b.id", 6, 6);
        assert_eq!(all("a"), "1,100,10,1 2,100,20,1 3,100,30,9");
        // A row in several combinations is written once.
        does("UPDATE a JOIN b USING (k) SET a.x = b.id", 2, 2);
        // No match: that table's row is left alone.
        does("UPDATE a LEFT JOIN b ON a.k = b.k SET a.x = b.x, b.y = 5", 5, 5);
        assert_eq!((all("a"), all("b")), ("1,100,10,1 2,100,20,1 3,NULL,30,9".into(), "1,100,5,1 2,100,5,1 3,100,77,2".into()));
        // Two rows share one that changes: both read what it was.
        does("UPDATE a JOIN b ON b.id = a.k SET a.y = b.y, b.y = 6 WHERE a.id < 3", 3, 3);
        assert_eq!((all("a"), all("b")), ("1,100,5,1 2,100,5,1 3,NULL,30,9".into(), "1,100,6,1 2,100,5,1 3,100,77,2".into()));
        run(&db, "UPDATE a SET y = 20 WHERE id = 2").unwrap();
        // One table under two names: what each sets stays.
        does("UPDATE a p JOIN a q ON q.id = p.id + 1 SET p.y = q.y, q.k = p.k + 5", 4, 4);
        assert_eq!(all("a"), "1,100,20,1 2,100,30,6 3,NULL,30,6");
        does("UPDATE a JOIN (SELECT k, COUNT(*) c FROM b GROUP BY k) n ON n.k = a.id SET a.x = n.c", 2, 2);
        assert_eq!(all("a"), "1,2,20,1 2,1,30,6 3,NULL,30,6");
        for (sql, e) in [
            ("UPDATE a JOIN b ON a.id = b.id SET a.x = 1, k = 3", "Column 'k' in field list is ambiguous"),
            ("UPDATE a JOIN b ON a.id = b.id SET a.x = k", "Column 'k' in field list is ambiguous"),
            ("UPDATE a JOIN b ON a.id = b.id SET a.x = 1 WHERE k = 1", "Column 'k' in where clause is ambiguous"),
            ("UPDATE a JOIN b ON a.id = b.id SET zz = 3", "Unknown column 'zz' in 'field list'"),
            ("UPDATE a SET b.x = 3", "Unknown column 'b.x' in 'field list'"),
            ("UPDATE a t SET a.x = 3", "Unknown column 'a.x' in 'field list'"),
            ("UPDATE a JOIN a ON 1 SET a.x = 3", "Not unique table/alias: 'a'"),
            ("UPDATE a JOIN (SELECT 1 id) d ON d.id = a.id SET d.id = 1", "The target table d of the UPDATE is not updatable"),
            ("DELETE a FROM a t", "Unknown table 'a' in MULTI DELETE"),
            ("DELETE a, a FROM a", "Not unique table/alias: 'a'"),
        ] {
            assert!(run(&db, sql).is_err_and(|m| m.contains(e)), "{}", sql);
        }
        assert!(crate::parse_script("UPDATE a JOIN b ON 1 SET a.x = 1 LIMIT 1").is_err());
        does("DELETE a FROM a JOIN b ON a.id = b.id WHERE b.id = 3", 0, 1);
        does("DELETE FROM a.*, b USING a JOIN b ON b.k = a.id WHERE a.id = 1", 0, 3);
        assert_eq!((all("a"), all("b")), ("2,1,30,6".into(), "3,100,77,2".into()));
        does("DELETE x FROM a AS x LEFT JOIN b ON b.id = x.id WHERE b.id IS NULL", 0, 1);
        // The rows of the child go first.
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, aid INT, FOREIGN KEY (aid) REFERENCES a (id))").unwrap();
        run(&db, "INSERT INTO a VALUES (1,1,1,1),(2,1,1,1)").unwrap();
        run(&db, "INSERT INTO c VALUES (1,1),(2,2)").unwrap();
        assert!(run(&db, "DELETE a FROM a JOIN c ON c.aid = a.id").unwrap_err().contains("foreign key"));
        does("DELETE a, c FROM a JOIN c ON c.aid = a.id", 0, 4);
        // An alias hides the table's own name.
        run(&db, "INSERT INTO a VALUES (1,5,0,0),(2,6,0,0)").unwrap();
        assert_eq!(q(&db, "SELECT a.x FROM a p JOIN a ON a.id = p.id + 1"), vec![vec!["6"]]);
        assert!(q_err(&db, "SELECT a.x FROM a p").contains("Unknown column"));
        assert!(q_err(&db, "SELECT id FROM a JOIN c ON c.aid = a.id").contains("ambiguous"));
    }

    /// Every answer is MySQL 8.0's (thousands more are compared by script).
    #[test]
    fn json_in_queries() {
        let db = Mem::default();
        run(&db, "CREATE TABLE j (id INT PRIMARY KEY, d JSON, t DATETIME, s VARCHAR(20) COLLATE utf8mb4_0900_ai_ci, KEY(s))").unwrap();
        run(&db, r#"INSERT INTO j VALUES (1, '{"a":1,"n":"Hi","l":[1,"x",{"k":null}],"f":false}', '2026-01-02 03:04:05', 'hi'), (2, JSON_ARRAY(1, true, 1.50, NULL), NULL, 'B'), (3, NULL, NULL, NULL)"#).unwrap();
        let one = |e: &str| q(&db, &format!("SELECT {} FROM j WHERE id = 1", e)).remove(0).remove(0);
        for (e, want) in [
            ("d->'$.a'", "1"),
            ("d->>'$.n'", "Hi"),
            ("d->'$.n'", "\"Hi\""),
            ("d->'$.l[last].k'", "null"),
            ("d->'$.zz'", "NULL"),
            ("JSON_EXTRACT(d, '$.a', '$.l[0 to 1]')", "[1, 1, \"x\"]"),
            ("JSON_EXTRACT(d, '$**.k')", "[null]"),
            ("d->'$.a' = 1", "1"),
            ("d->'$.a' = '1'", "0"),
            ("d->'$.f' = false", "1"),
            ("d->>'$.n' = 'hi'", "0"),
            ("d->>'$.n' = s", "1"),
            ("d->'$.a' + 1", "2"),
            ("JSON_SET(d->'$.l', '$[1]', JSON_OBJECT('b', id = 1, 'at', t), '$[9]', d->'$.f')", "[1, {\"b\": true, \"at\": \"2026-01-02 03:04:05.000000\"}, {\"k\": null}, false]"),
            ("JSON_REMOVE(d, '$.l', '$.n')", "{\"a\": 1, \"f\": false}"),
            ("JSON_CONTAINS(d, '\"x\"', '$.l')", "1"),
            ("JSON_SEARCH(d, 'one', 'x')", "\"$.l[1]\""),
            ("JSON_ARRAY_APPEND('{\"q\":[1]}', '$.q', 'z')", "{\"q\": [1, \"z\"]}"),
            ("1 MEMBER OF(d->'$.l')", "1"),
            ("COALESCE(d->'$.zz', 'none')", "none"),
            ("CONCAT(d->'$.n', '!')", "\"Hi\"!"),
            ("(SELECT JSON_ARRAYAGG(id) FROM j)", "[1, 2, 3]"),
            ("(SELECT JSON_OBJECTAGG(id, s) FROM j)", "{\"1\": \"hi\", \"2\": \"B\", \"3\": null}"),
            ("JSON_VALUE(d, '$.a' RETURNING SIGNED) + 1", "2"),
            ("JSON_VALUE(d, '$.n') = 'hi'", "0"),
            ("JSON_VALUE(d, '$.n') = s", "1"),
            ("JSON_VALUE('{\"a\":\"Ab \"}', '$.a') = 'Ab'", "0"),
            ("JSON_VALUE(d, '$.l[*]')", "NULL"),
            ("JSON_VALUE('{\"a\":[5]}', '$.a[*]')", "5"),
            ("LENGTH(JSON_VALUE(JSON_ARRAY(REPEAT('x', 512)), '$[0]'))", "512"),
            ("JSON_VALUE(JSON_ARRAY(REPEAT('x', 513)), '$[0]')", "NULL"),
        ] {
            assert_eq!(one(e), want, "{}", e);
        }
        assert_eq!(q(&db, "SELECT d FROM j WHERE id = 2"), vec![vec!["[1, true, 1.50, null]"]]);
        assert_eq!(q(&db, "SELECT id FROM j WHERE d"), vec![vec!["1"], vec!["2"]]);
        assert_eq!(q(&db, "SELECT x.v->'$.a' FROM (SELECT d v FROM j) x WHERE x.v->'$.a' IN (1, 2)"), vec![vec!["1"]]);
        run(&db, "UPDATE j SET d = JSON_SET(d, '$.a', d->'$.a' + 1.5, '$.copy', d) WHERE JSON_EXTRACT(d, '$.n') = 'Hi'").unwrap();
        assert_eq!(one("d->'$.copy.l[0]'"), "1");
        run(&db, "INSERT INTO j (id, d) VALUES (3, '[7]') ON DUPLICATE KEY UPDATE d = JSON_OBJECT('new', VALUES(d))").unwrap();
        assert_eq!(q(&db, "SELECT d FROM j WHERE id = 3"), vec![vec!["{\"new\": [7]}"]]);
        for (e, want) in [("JSON_EXTRACT(d, 'a')", "Invalid JSON path expression"), ("JSON_EXTRACT('{', '$')", "Invalid JSON text in argument 1 to function json_extract"), ("JSON_OBJECT(NULL, 1)", "NULL member names"), ("JSON_OBJECT('a')", "Incorrect parameter count"), ("JSON_REMOVE(d, '$')", "not allowed")] {
            assert!(q_err(&db, &format!("SELECT {} FROM j", e)).contains(want), "{}", e);
        }
        assert!(run(&db, "UPDATE j SET id = d->'$.n' WHERE id = 1").unwrap_err().contains("Invalid JSON value for CAST to INTEGER"));
    }

    #[test]
    fn decimals_stay_decimals() {
        let db = Mem::default();
        run(&db, "CREATE TABLE n (id INT PRIMARY KEY, i INT, m DECIMAL(10,2), f DOUBLE, s VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO n VALUES (1,7,1.50,2.5,'3.5x'),(2,2,2.25,0.5,'abc'),(3,NULL,NULL,NULL,NULL)").unwrap();
        // Every answer is MySQL 8.0's.
        for (e, want) in [
            ("AVG(i)", "4.5000"),
            ("AVG(m)", "1.875000"),
            ("SUM(i)", "9"),
            ("SUM(m) / COUNT(*)", "1.250000"),
            ("AVG(f)", "1.5"),
            ("SUM(s)", "3.5"),
            ("MAX(COALESCE(m, 0)) * 2", "4.50"),
            ("(1/3)*3", "1.0000"),
            ("7/2", "3.5000"),
            ("1/0", "NULL"),
            ("CONCAT(1/3)", "0.3333"),
            ("ROUND(2.5)", "3"),
            ("ROUND(2.5e0)", "2"),
            ("ROUND(1.255, 2)", "1.26"),
            ("ROUND(1251, -2)", "1300"),
            ("5.5 % 2", "1.5"),
            ("COALESCE(NULL, 9, 1.25)", "9.00"),
            ("'3.5x' + 1", "4.5"),
            ("0.1 + 0.2 = 0.3", "1"),
        ] {
            let got = q(&db, &format!("SELECT {} FROM n", e));
            assert_eq!(got[0], vec![want], "{}", e);
        }
        let Stmt::Select(sel) = crate::parse_script("SELECT AVG(i), SUM(m), MAX(m), MIN(i), SUM(f), i / 2 FROM n GROUP BY i LIMIT 0").unwrap().remove(0).stmt else { unreachable!() };
        let r = select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess()).unwrap();
        let types: Vec<String> = r.columns.iter().map(|c| c.kind.as_ref().map(crate::value::type_name).unwrap_or_default()).collect();
        assert_eq!(types, ["decimal(65,4)", "decimal(65,2)", "decimal(10,2)", "int", "double", "decimal(65,4)"]);
    }

    #[test]
    fn collate_in_a_query() {
        let db = Mem::default();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, t VARCHAR(10) COLLATE utf8mb4_0900_ai_ci, b VARCHAR(10) COLLATE utf8mb4_bin, KEY(t))").unwrap();
        run(&db, "INSERT INTO c VALUES (1,'a','a'),(2,'B','B'),(3,'b','b')").unwrap();
        assert_eq!(q(&db, "SELECT id FROM c WHERE t COLLATE utf8mb4_bin = 'b'"), vec![vec!["3"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM c WHERE b COLLATE utf8mb4_0900_ai_ci = 'b'"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM c WHERE t = b COLLATE utf8mb4_bin"), vec![vec!["3"]], "no mix: the named one decides");
        assert_eq!(q(&db, "SELECT id FROM c ORDER BY t COLLATE utf8mb4_bin"), vec![vec!["2"], vec!["1"], vec!["3"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM c WHERE t COLLATE utf8mb4_bin LIKE 'b%'"), vec![vec!["1"]]);
    }

    #[test]
    fn casts() {
        let db = setup();
        for (e, want) in [
            ("CAST('12.7' AS SIGNED)", "12"),
            ("CAST(12.7 AS SIGNED)", "13"),
            ("CAST('3x' AS SIGNED)", "3"),
            ("CAST(-5 AS UNSIGNED)", "18446744073709551611"),
            ("CAST(2.675 AS DECIMAL(6,2))", "2.68"),
            ("CAST(-99999 AS DECIMAL(4,1))", "-999.9"),
            ("CAST('2026-1-5 10:00:00.7' AS DATETIME)", "2026-01-05 10:00:01"),
            ("CAST('2026-1-5 23:00' AS DATE)", "2026-01-05"),
            ("CAST('9:5' AS TIME)", "09:05:00"),
            ("COALESCE(CAST('nope' AS DATE), 'none')", "none"),
            ("CAST('abcdef' AS CHAR(3))", "abc"),
        ] {
            assert_eq!(q(&db, &format!("SELECT {}", e)), vec![vec![want]], "{}", e);
        }
    }

    #[test]
    fn derived_tables() {
        let db = Mem::default();
        for sql in [
            "CREATE TABLE m (id BINARY(2) PRIMARY KEY, t INT, seq INT)",
            "CREATE TABLE a (id INT PRIMARY KEY, mid BINARY(2), f VARCHAR(10))",
            "INSERT INTO m VALUES (X'0001',1,1),(X'0002',1,2),(X'0003',1,3),(X'0004',2,1)",
            "INSERT INTO a VALUES (1,X'0003','c1'),(2,X'0003','c2'),(3,X'0001','a1')",
        ] {
            run(&db, sql).unwrap();
        }
        // The ORM shape: limited rows first, then joined (2 messages, 3 rows).
        assert_eq!(
            q(&db, "SELECT `M`.seq, `a`.f FROM (SELECT `M`.id, `M`.seq FROM m AS `M` WHERE `M`.t = 1 ORDER BY `M`.seq DESC LIMIT 2) AS `M` LEFT OUTER JOIN a AS `a` ON `M`.id = `a`.mid ORDER BY `M`.seq DESC, `a`.f"),
            vec![vec!["3", "c1"], vec!["3", "c2"], vec!["2", "NULL"]]
        );
        // Aggregates, nesting, a derived table inside a subquery, two joined.
        assert_eq!(q(&db, "SELECT t, n FROM (SELECT t, COUNT(*) n FROM m GROUP BY t) c WHERE n > 1"), vec![vec!["1", "3"]]);
        assert_eq!(q(&db, "SELECT MAX(n) FROM (SELECT n FROM (SELECT t, COUNT(*) n FROM m GROUP BY t) x) y"), vec![vec!["3"]]);
        assert_eq!(q(&db, "SELECT seq FROM m WHERE id IN (SELECT mid FROM (SELECT mid FROM a WHERE f LIKE 'c%') z)"), vec![vec!["3"]]);
        assert_eq!(q(&db, "SELECT x.t, y.n FROM (SELECT DISTINCT t FROM m) x JOIN (SELECT t, COUNT(*) n FROM m GROUP BY t) y ON y.t = x.t ORDER BY x.t"), vec![vec!["1", "3"], vec!["2", "1"]]);
        // A correlated subquery over a derived table's row.
        assert_eq!(q(&db, "SELECT d.seq, (SELECT COUNT(*) FROM a WHERE a.mid = d.id) FROM (SELECT id, seq FROM m WHERE t = 1) d ORDER BY d.seq"), vec![vec!["1", "1"], vec!["2", "0"], vec!["3", "2"]]);
        assert!(run(&db, "SELECT * FROM (SELECT 1 c, 2 c) d").is_err());
        assert!(crate::parser::parse_script("SELECT * FROM (SELECT 1 c)").is_err());
        // Every table read, for privilege checks.
        let st = crate::parser::parse_script("SELECT (SELECT 1 FROM o.p) FROM (SELECT * FROM x.y WHERE EXISTS (SELECT 1 FROM u.v)) d JOIN w ON 1 WHERE d.c IN (SELECT c FROM q.r)").unwrap().remove(0).stmt;
        let Stmt::Select(sel) = st else { panic!() };
        let mut names: Vec<String> = tables_read(&sel).iter().map(|t| format!("{}.{}", t.db.clone().unwrap_or_default(), t.name)).collect();
        names.sort();
        assert_eq!(names, vec![".w", "o.p", "q.r", "u.v", "x.y"]);
    }

    #[test]
    fn string_functions_and_group_concat_order() {
        let db = Mem::default();
        run(&db, "CREATE TABLE g (id INT PRIMARY KEY, k INT, x VARCHAR(10))").unwrap();
        run(&db, "INSERT INTO g VALUES (1,1,'b'),(2,1,'a'),(3,2,'c'),(4,1,NULL),(5,2,'a')").unwrap();
        assert_eq!(q(&db, "SELECT k, GROUP_CONCAT(x ORDER BY x DESC SEPARATOR '|') FROM g GROUP BY k ORDER BY k"), vec![vec!["1", "b|a"], vec!["2", "c|a"]]);
        assert_eq!(q(&db, "SELECT GROUP_CONCAT(id ORDER BY x, id DESC) FROM g"), vec![vec!["4,5,2,1,3"]]);
        // Values checked against MySQL 8.0 (same expressions, same answers).
        assert_eq!(q(&db, "SELECT SUBSTRING('Sakila', -5, 3), SUBSTRING('Sakila' FROM -4 FOR 2), LEFT('foobarbar', 5), RIGHT('foobarbar', 4)"), vec![vec!["aki", "ki", "fooba", "rbar"]]);
        assert_eq!(q(&db, "SELECT LPAD('hi', 4, '??'), LOCATE('bar', 'foobarbar', 5), INSERT('Quadratic', 3, 4, 'What'), TRIM(TRAILING 'xyz' FROM 'barxxyzxyz')"), vec![vec!["??hi", "7", "QuWhattic", "barx"]]);
        assert_eq!(q(&db, "SELECT CONCAT_WS(',', 'a', NULL, 'b'), LEFT(NULL, 2), STRCMP('B', 'a')"), vec![vec!["a,b", "NULL", "1"]]);
        // Review of 56dc6bc, each checked against MySQL 8.0.
        assert_eq!(q(&db, "SELECT GROUP_CONCAT(x ORDER BY 1) FROM g WHERE k = 1"), vec![vec!["a,b"]]);
        let cat = Catalog::load(&db).unwrap();
        let Stmt::Select(sel) = crate::parse_script("SELECT GROUP_CONCAT(x ORDER BY 2) FROM g").unwrap().remove(0).stmt else { panic!() };
        assert!(select(&sel, &cat, &db, &mut Ctx::default(), &sess()).unwrap_err().contains("Unknown column '2'"));
        assert_eq!(q(&db, "SELECT POSITION('a' IN 'banana'), POSITION('n', 'banana'), POSITION('z' IN CONCAT('a', 'z'))"), vec![vec!["2", "3", "2"]]);
        assert_eq!(q(&db, "SELECT SUBSTRING('abc', 2, 9223372036854775807), INSERT('abc', 2, 9223372036854775807, 'x')"), vec![vec!["bc", "ax"]]);
        assert_eq!(q(&db, "SELECT STRCMP('é', 'e'), LOCATE('e', 'café'), LOCATE('É', 'xcafé'), RPAD('ab', 3, '')"), vec![vec!["0", "0", "5", ""]]);
        // The old 16 MiB test disagreed with @@max_allowed_packet.
        // Count UTF-8 bytes, including the extra byte of the second case.
        for pad in ["LPAD", "RPAD"] {
            let n = crate::packet::MAX / 4;
            let sql = format!("SELECT LENGTH({pad}('', {n}, '🙂')), {pad}('x', {}, '🙂') IS NULL", n + 1);
            let Stmt::Select(sel) = crate::parse_script(&sql).unwrap().remove(0).stmt else { panic!() };
            let mut ctx = Ctx::default();
            let result = select(&sel, &cat, &db, &mut ctx, &sess()).unwrap();
            assert_eq!(result.rows[0][0].as_i128(), Some(crate::packet::MAX as i128));
            assert_eq!(result.rows[0][1].as_i128(), Some(1));
            assert!(ctx.more.warned().list.iter().any(|w| w.code == 1301));
        }
    }

    #[test]
    fn scalar_bounds_must_keep_the_comparisons_order() {
        let db = Mem::default();
        run(&db, "CREATE TABLE shifts (id INT PRIMARY KEY, m TIME, KEY(m))").unwrap();
        run(&db, "INSERT INTO shifts VALUES (1,'-300:00:00'),(2,'-20:00:00'),(3,'-03:00:00'),(4,'00:00:00'),(5,'03:00:00'),(6,'10:00:00'),(7,'20:00:00'),(8,'99:00:00'),(9,'100:00:00'),(10,'250:00:00'),(11,NULL),(12,'10:00:00')").unwrap();
        run(&db, "CREATE TABLE plain (id INT PRIMARY KEY, m TIME)").unwrap();
        run(&db, "INSERT INTO plain SELECT * FROM shifts").unwrap();
        for filter in ["m < (SELECT '20260615')", "m >= (SELECT MAX('9:00:00'))"] {
            let ids = |t: &str| q(&db, &format!("SELECT id FROM {t} WHERE {filter} ORDER BY id"));
            assert_eq!(ids("shifts"), ids("plain"), "{filter}");
        }
        let remove = |t: &str| run(&db, &format!("DELETE FROM {t} WHERE m < (SELECT '20260615')")).unwrap().affected;
        assert_eq!(remove("shifts"), remove("plain"));
        assert_eq!(q(&db, "SELECT id FROM shifts ORDER BY id"), q(&db, "SELECT id FROM plain ORDER BY id"));
    }

    #[test]
    fn scalar_double_can_equal_two_bigints() {
        let db = Mem::default();
        run(&db, "CREATE TABLE ids (id BIGINT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO ids VALUES (1),(9007199254740992),(9007199254740993)").unwrap();
        assert_eq!(q(&db, "SELECT id FROM ids WHERE id=(SELECT 9007199254740992e0)"), [["9007199254740992"], ["9007199254740993"]]);
    }

    #[test]
    fn scalar_key_types_match_a_scan() {
        // MySQL 9.7.4 returns just 24 with and without IGNORE INDEX.
        // The index is removed for the scan: no hint is needed then.
        for (ty, a, b, narrowed) in [
            ("INT", "1", "2", true),
            ("BIGINT UNSIGNED", "1", "2", true),
            ("DATE", "'2026-06-14'", "'2026-06-15'", true),
            ("DATETIME(3)", "'2026-06-15 01:00:00.001'", "'2026-06-15 01:00:00.002'", true),
            ("TIMESTAMP", "'2026-06-14 08:00:00'", "'2026-06-15 08:00:00'", true),
            ("TIME", "'-03:00:00'", "'100:00:00'", false),
            ("DOUBLE", "1.25", "2.75", false),
            ("FLOAT", "1.25", "2.75", false),
            ("DECIMAL(9,2)", "1.25", "2.75", false),
            ("VARCHAR(20)", "'a'", "'B'", false),
            ("VARBINARY(20)", "'a'", "'B'", false),
            ("YEAR", "2025", "2026", false),
            ("BIT(2)", "1", "2", false),
            ("ENUM('a','b')", "'a'", "'b'", false),
            ("SET('a','b')", "'a'", "'b'", false),
        ] {
            let db = Mem::default();
            run(&db, &format!("CREATE TABLE ledger (id INT PRIMARY KEY, k {ty}, KEY by_k(k))")).unwrap();
            let rows = (1..=24).map(|i| format!("({i},{})", if i == 24 { b } else { a })).collect::<Vec<_>>();
            run(&db, &format!("INSERT INTO ledger VALUES {}", rows.join(","))).unwrap();
            let sql = "SELECT id FROM ledger WHERE k=(SELECT k FROM ledger WHERE id=24)";
            let indexed = q(&db, sql);
            let count = reads(&db, sql);
            run(&db, "DROP INDEX by_k ON ledger").unwrap();
            assert_eq!(indexed, [["24"]], "{ty}");
            assert_eq!(indexed, q(&db, sql), "{ty}");
            let scan = reads(&db, sql);
            eprintln!("{ty}: {count} reads with key, {scan} without");
            assert_eq!(count < scan, narrowed, "{ty}");
        }
        // MySQL does not allow a JSON key. Test JSON as the scalar instead.
        let db = Mem::default();
        run(&db, "CREATE TABLE ledger (id INT PRIMARY KEY, k INT, doc JSON, KEY by_k(k))").unwrap();
        run(&db, "INSERT INTO ledger VALUES (1,1,'1'),(2,2,'2')").unwrap();
        let sql = "SELECT id FROM ledger WHERE k=(SELECT doc FROM ledger WHERE id=2)";
        assert_eq!(q(&db, sql), [["2"]]);
        run(&db, "DROP INDEX by_k ON ledger").unwrap();
        assert_eq!(q(&db, sql), [["2"]]);
    }

    #[test]
    fn scalar_bounds_on_amounts_dates_and_text() {
        let db = Mem::default();
        run(&db, "CREATE TABLE invoices (id INT PRIMARY KEY, amount DECIMAL(9,2), dt DATETIME, label VARCHAR(20), KEY(amount), KEY(dt), KEY(label))").unwrap();
        run(&db, "INSERT INTO invoices VALUES (1,1,'2026-06-14','a'),(2,2.25,'2026-06-15','B'),(3,3,'2026-06-16','b')").unwrap();
        assert_eq!(q(&db, "SELECT id FROM invoices WHERE amount BETWEEN (SELECT 2.25) AND (SELECT 3)"), [["2"], ["3"]]);
        assert_eq!(q(&db, "SELECT id FROM invoices WHERE dt >= (SELECT MAX(dt) FROM invoices)"), [["3"]]);
        assert_eq!(q(&db, "SELECT id FROM invoices WHERE label=(SELECT label FROM invoices WHERE id=2)"), [["2"], ["3"]]);
        assert_eq!(q(&db, "SELECT id FROM invoices WHERE label=(SELECT 'b')"), [["2"], ["3"]]);
    }

    #[test]
    fn scalar_bound_unreached_returns_to_the_streaming_scan() {
        #[derive(Default)]
        struct Pages(Mem, std::cell::Cell<usize>, std::cell::Cell<usize>);
        impl Reader for Pages {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
            fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                let p = self.0.scan(s, e, n);
                self.1.set(self.1.get() + p.len());
                p
            }
            fn visit_where(&self, s: &[u8], e: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
                self.0.visit(s, e, &mut |k,v| {
                    self.2.set(self.2.get() + 1);
                    !keep(v) || f(k, v)
                });
            }
        }
        let db = Pages::default();
        run(&db.0, "CREATE TABLE b (id INT PRIMARY KEY, w INT)").unwrap();
        let rows = (0..5000).map(|i| format!("({i},0)")).collect::<Vec<_>>();
        run(&db.0, &format!("INSERT INTO b VALUES {}", rows.join(","))).unwrap();
        let cat = Catalog::load(&db.0).unwrap();
        let Stmt::Select(sel) = crate::parse_script("SELECT id FROM b WHERE w=-1 AND id>=(SELECT id FROM b)").unwrap().remove(0).stmt else { panic!() };
        assert!(select(&sel, &cat, &db, &mut Ctx::default(), &sess()).unwrap().rows.is_empty());
        let (copied, streamed) = (db.1.get(), db.2.get());
        eprintln!("{copied} rows copied, {streamed} streamed");
        assert_eq!(copied + streamed, 5000);
        assert!(copied < 2 * PAGE);
    }

    #[test]
    fn scalar_bounds_follow_the_first_row() {
        let db = Mem::default();
        run(&db, "CREATE TABLE events (id INT PRIMARY KEY, k INT, KEY k(k DESC))").unwrap();
        run(&db, "CREATE TABLE empty_events (id INT PRIMARY KEY)").unwrap();
        let rows = (0..5000).map(|i| if i == 0 { "(0,NULL)".into() } else { format!("({i},{i})") }).collect::<Vec<_>>();
        run(&db, &format!("INSERT INTO events VALUES {}", rows.join(","))).unwrap();
        let tail = "SELECT id FROM events WHERE id > (SELECT MAX(id)-3 FROM events) AND k>0 ORDER BY id";
        let desc = "SELECT id FROM events WHERE id > (SELECT MAX(id)-3 FROM events) ORDER BY id DESC LIMIT 10";
        let asc = "SELECT id FROM events WHERE id > (SELECT MAX(id)-3 FROM events) ORDER BY id LIMIT 10";
        let range = "SELECT id FROM events WHERE k BETWEEN (SELECT MAX(k)-2 FROM events) AND (SELECT MAX(k) FROM events) ORDER BY id";
        let counts = [tail, asc, desc, range].map(|sql| reads(&db, sql));
        eprintln!("scalar bounds, plain, ascending, descending, secondary: {counts:?}");
        for sql in [tail, asc, range] {
            assert_eq!(q(&db, sql), [["4997"], ["4998"], ["4999"]]);
        }
        assert_eq!(q(&db, desc), [["4999"], ["4998"], ["4997"]]);
        assert_eq!(reads(&db, "SELECT id FROM events WHERE id=(SELECT MAX(id) FROM events)"), 3);
        assert!(q_err(&db, "SELECT id FROM events WHERE id=(SELECT id FROM events)").contains("more than 1 row"));
        assert!(q_err(&db, "SELECT id FROM events WHERE id=(SELECT id FROM events) LIMIT 0").contains("more than 1 row"));
        assert_eq!(reads(&db, "SELECT id FROM empty_events WHERE id=(SELECT id FROM events)"), 0);
        assert!(q(&db, "SELECT id FROM events WHERE FALSE AND id=(SELECT id FROM events)").is_empty());
        assert!(q(&db, "SELECT id FROM events WHERE id=(SELECT MAX(id) FROM empty_events)").is_empty());
        assert_eq!(q(&db, "SELECT id FROM events e WHERE id=(SELECT MAX(id) FROM events WHERE id<=e.id) LIMIT 2"), [["0"], ["1"]]);
        run(&db, "UPDATE events SET k=0 WHERE id >= (SELECT MAX(k)-2 FROM events)").unwrap();
        assert_eq!(q(&db, "SELECT MAX(k) FROM events"), [["4996"]]);
        run(&db, "DELETE FROM events WHERE (SELECT MIN(id)+3 FROM events) > id").unwrap();
        assert_eq!(q(&db, "SELECT MIN(id) FROM events"), [["3"]]);
        assert!(counts.iter().all(|n| *n < 20));
    }

    #[test]
    fn endpoint_seeks_do_not_multiply_for_in_lists() {
        #[derive(Default)]
        struct Seeks(Mem, std::cell::Cell<usize>, std::cell::Cell<usize>);
        impl Reader for Seeks {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
            fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                self.1.set(self.1.get() + 1);
                self.0.scan(s, e, n)
            }
            fn scan_rev(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                self.2.set(self.2.get() + 1);
                self.0.0.borrow().range(s.to_vec()..e.to_vec()).rev().take(n).map(|(k,v)| (k.clone(), v.clone())).collect()
            }
        }
        let db = Seeks::default();
        run(&db.0, "CREATE TABLE b (id INT PRIMARY KEY, g INT, v INT, KEY gv(g,v))").unwrap();
        let rows = (0..2700).map(|i| format!("({i},{},{i})", i % 900)).collect::<Vec<_>>();
        run(&db.0, &format!("INSERT INTO b VALUES {}", rows.join(","))).unwrap();
        let cat = Catalog::load(&db.0).unwrap();
        let count = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            select(&sel, &cat, &db, &mut Ctx::default(), &sess()).unwrap();
            (db.1.replace(0), db.2.replace(0))
        };
        let list = (0..900).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let ids = count(&format!("SELECT MIN(id),MAX(id) FROM b WHERE id IN ({list})"));
        let groups = count(&format!("SELECT MIN(v),MAX(v) FROM b WHERE g IN ({list})"));
        let point = count("SELECT MIN(id),MAX(id) FROM b WHERE id=42");
        eprintln!("(forward, backward) seeks for ids {ids:?}, groups {groups:?}, point {point:?}");
        assert!(ids.0 + ids.1 <= 900 && groups.0 + groups.1 <= 900 && point.0 + point.1 <= 1);
    }

    #[test]
    fn ungrouped_endpoints_skip_interior_rows() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (id INT PRIMARY KEY, v INT, g INT, KEY v(v DESC), KEY gi(g,id DESC))").unwrap();
        assert_eq!(q(&db, "SELECT MIN(id),MAX(v) FROM x"), [["NULL", "NULL"]]);
        run(&db, "INSERT INTO x VALUES (0,NULL,0)").unwrap();
        assert_eq!(q(&db, "SELECT MIN(v), MAX(v) FROM x"), [["NULL", "NULL"]]);
        let counts = |size| {
            let max = reads(&db, "SELECT MAX(id) FROM x");
            let pair = reads(&db, "SELECT MIN(v),MAX(v) FROM x");
            let range = reads(&db, "SELECT MAX(id) FROM x WHERE id < 120");
            let fixed = reads(&db, "SELECT MIN(id),MAX(id) FROM x WHERE g=1");
            eprintln!("{size} rows: MAX {max}, MIN/MAX {pair}, bounded {range}, fixed prefix {fixed}");
            (max, pair, range, fixed)
        };
        let mut measured = Vec::new();
        for (start, end) in [(1, 500), (500, 5000)] {
            let rows = (start..end).map(|i| format!("({},{},{})", i, if i % 4 == 1 { i.to_string() } else { "NULL".into() }, i % 2)).collect::<Vec<_>>();
            run(&db, &format!("INSERT INTO x VALUES {}", rows.join(","))).unwrap();
            measured.push(counts(end));
            assert_eq!(q(&db, "SELECT MAX(id)-10 FROM x"), [[(end - 11).to_string()]]);
            assert_eq!(q(&db, "SELECT MIN(v), MAX(v) FROM x"), [["1".to_string(), (end - 3).to_string()]]);
            assert_eq!(q(&db, "SELECT MIN(id), MAX(id) FROM x WHERE g=1"), [["1".to_string(), (end - 1).to_string()]]);
            assert_eq!(q(&db, "SELECT MAX(id) FROM x WHERE id < 120"), [["119"]]);
            assert_eq!(q(&db, "SELECT MIN(v), MAX(v) FROM x WHERE v BETWEEN 12 AND 100"), [["13", "97"]]);
            assert_eq!(q(&db, "SELECT MAX(v) FROM x WHERE v < 0"), [["NULL"]]);
        }
        assert_eq!(measured[0], measured[1]);
        let (max, pair, range, fixed) = measured[0];
        assert!(max == 1 && pair <= 4 && range <= 2 && fixed <= 4);
    }

    #[test]
    fn grouped_endpoints_match_full_scan() {
        for index in ["KEY ix (g, v)", "KEY ix (g DESC, v DESC)", "UNIQUE KEY ix (g, v, id)"] {
            let db = Mem::default();
            run(&db, &format!("CREATE TABLE x (id INT PRIMARY KEY, g BIGINT UNSIGNED, v BIGINT, {})", index)).unwrap();
            assert!(q(&db, "SELECT g, MAX(v) FROM x GROUP BY g ORDER BY g").is_empty());
            run(&db, "INSERT INTO x VALUES (1,3,8),(2,3,-4),(3,NULL,3),(4,1,NULL),(5,2,NULL),(6,1,9),(7,3,8),(8,NULL,-7),(9,2,NULL),(10,18446744073709551615,99)").unwrap();
            for change in ["", "DELETE FROM x WHERE id IN (2,5,6)", "UPDATE x SET g=1,v=23 WHERE id=8"] {
                if !change.is_empty() {
                    run(&db, change).unwrap();
                }
                for cols in ["MIN(v)", "MAX(v)", "MIN(v), MAX(v)", "MAX(v), MAX(v), MIN(v)"] {
                    for tail in ["ORDER BY k", "ORDER BY 1 DESC LIMIT 2 OFFSET 1", "ORDER BY MAX(v), g"] {
                        let sql = format!("SELECT g AS k, {} FROM x GROUP BY g {}", cols, tail);
                        assert_eq!(q(&db, &sql), q(&db, &sql.replace(" GROUP", " WHERE RAND() < 2 GROUP")), "{}: {}", index, sql);
                    }
                }
            }
        }
    }

    #[test]
    fn grouped_endpoints_skip_interior_rows() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (id INT PRIMARY KEY, g INT, v INT, KEY ix(g,v))").unwrap();
        let rows = (0..1000).map(|i| format!("({},{},{})", i, 9 - i % 10, i - 500)).collect::<Vec<_>>();
        run(&db, &format!("INSERT INTO x VALUES {}", rows.join(","))).unwrap();
        for cols in ["MIN(v)", "MAX(v)", "MIN(v), MAX(v)"] {
            let sql = format!("SELECT g, {} FROM x GROUP BY g ORDER BY g", cols);
            assert_eq!(q(&db, &sql), q(&db, &sql.replace(" GROUP", " WHERE RAND() < 2 GROUP")));
            assert!(reads(&db, &sql) <= 20, "ten groups need at most two index entries each");
        }
        for sql in [
            "SELECT g, id, MAX(v) FROM x GROUP BY g ORDER BY g",
            "SELECT g, MAX(v) FROM x GROUP BY g ORDER BY id, g",
            "SELECT g, MAX(v), COUNT(*) FROM x GROUP BY g ORDER BY g",
            "SELECT g, MAX(v), MIN(id) FROM x GROUP BY g ORDER BY g",
            "SELECT g, MAX(v+1) FROM x GROUP BY g ORDER BY g",
            "SELECT g, MAX(v) FROM x WHERE id < 2000 AND id % 97 = 5 GROUP BY g ORDER BY g",
        ] {
            assert!(reads(&db, sql) >= 1000, "must scan: {}", sql);
        }
    }

    #[test]
    fn ranges_of_a_descending_key() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (id INT PRIMARY KEY, g INT, v INT, n DECIMAL(6,2), KEY v(v DESC), KEY gn(g, n DESC))").unwrap();
        let rows = (0..500).map(|i| format!("({},{},{},{})", i, i % 5, if i % 50 == 0 { "NULL".into() } else { (i - 250).to_string() }, if i % 40 == 0 { "NULL".into() } else { format!("{}.5", i - 250) })).collect::<Vec<_>>();
        run(&db, &format!("INSERT INTO x VALUES {}", rows.join(","))).unwrap();
        for c in ["v > 240", "v >= 240", "v < -240", "v <= -240", "v > 10 AND v <= 20", "v BETWEEN -3 AND 3", "g = 2 AND n > 230", "g = 2 AND n <= -230.5", "g = 3 AND n >= 0 AND n < 20", "v > 900", "v < 5 AND v > 7"] {
            let sql = format!("SELECT id, v, n FROM x WHERE {} ORDER BY id", c);
            assert_eq!(q(&db, &sql), q(&db, &sql.replace(" ORDER", " AND RAND() < 2 ORDER").replace("WHERE ", "WHERE id + 0 >= 0 AND ").replace("v ", "v + 0 ").replace("n ", "n + 0 ").replace("SELECT id, v + 0", "SELECT id, v")), "{}", c);
            assert!(reads(&db, &sql) < 60, "{}: {}", c, reads(&db, &sql));
        }
    }

    #[test]
    fn ranges_of_a_binary_text_key() {
        let db = Mem::default();
        for (n, coll) in ["utf8mb4_bin", "utf8mb4_0900_bin"].iter().enumerate() {
            for (m, desc) in ["", " DESC"].iter().enumerate() {
                let t = format!("t{}{}", n, m);
                let cols = format!("(id INT PRIMARY KEY, b VARCHAR(12) COLLATE {}", coll);
                run(&db, &format!("CREATE TABLE {} {}, KEY b(b{}))", t, cols, desc)).unwrap();
                run(&db, &format!("CREATE TABLE {}p {})", t, cols)).unwrap();
                let texts = ["dev", "DEV", "dev ", "dev1", "de", "", "zz", "d\u{e9}v", "a b", "a", "a\\t", "a\\tb", "d", "Z", "\u{1F600}x", "de\\0v"];
                let rows = (0..320).map(|i| format!("({},'{}')", i, texts[i % 16])).collect::<Vec<_>>().join(",");
                for x in [t.clone(), format!("{}p", t)] {
                    run(&db, &format!("INSERT INTO {} VALUES {}", x, rows)).unwrap();
                }
                for (c, most) in [
                    ("b LIKE 'dev%'", 130), ("b LIKE 'zz%'", 45), ("b LIKE 'DE%'", 45), ("b LIKE 'q%'", 5), ("b LIKE 'd_v'", 300), ("b LIKE 'a %'", 170), ("b > 'dev'", 330), ("b >= 'zz'", 90), ("b < 'Z'", 250), ("b <= 'a'", 330),
                    ("b < 'a '", 330), ("b > 'a'", 700), ("b BETWEEN 'dev' AND 'dev1'", 130), ("b BETWEEN 'DEV' AND 'dev'", 700), ("b > 'a\\t'", 700), ("b < ''", 700), ("b >= 'd' AND b < 'e'", 330), ("b LIKE 'Z%' COLLATE utf8mb4_0900_ai_ci", 330),
                ] {
                    let sql = format!("SELECT id FROM {} WHERE {} ORDER BY id", t, c);
                    assert_eq!(q(&db, &sql), q(&db, &sql.replace(&t, &format!("{}p", t))), "{} {} {}", c, coll, desc);
                    assert!(reads(&db, &sql) <= most, "{}: {}", c, reads(&db, &sql));
                }
            }
        }
    }

    #[test]
    fn texts_and_dates_in_a_descending_key() {
        let db = Mem::default();
        let cols = "id INT PRIMARY KEY, g INT, d DATE, m DATETIME(3), s VARCHAR(12), n VARCHAR(12) COLLATE utf8mb4_0900_ai_ci, e ENUM('x','b','a')";
        run(&db, &format!("CREATE TABLE a ({}, KEY d(d DESC), KEY gm(g, m DESC), KEY s(s DESC, id), KEY n(n DESC), KEY e(e DESC, id DESC), KEY gs(g, s(3) DESC))", cols)).unwrap();
        run(&db, &format!("CREATE TABLE b ({})", cols)).unwrap();
        let rows = (0..600).map(|i| {
            let t = ["dev", "DEV", "dev ", "dev1", "de", "", "zz", "d\u{e9}v", "a b", "a"][i * 7 % 10];
            let null = |c: bool, v: String| if c { "NULL".into() } else { v };
            format!("({},{},{},{},{},{},{})", i, i % 5, null(i % 31 == 0, format!("'2026-0{}-{:02}'", 1 + i % 9, 1 + i % 28)), null(i % 29 == 0, format!("'2026-01-{:02} 10:00:{:02}.5'", 1 + i % 28, i % 60)), null(i % 37 == 0, format!("'{}'", t)), format!("'{}'", t), null(i % 23 == 0, format!("{}", 1 + i % 3)))
        }).collect::<Vec<_>>().join(",");
        for t in ["a", "b"] {
            run(&db, &format!("INSERT INTO {} VALUES {}", t, rows)).unwrap();
        }
        for (c, most) in [
            ("d = '2026-03-03'", 60), ("d > '2026-09-20'", 200), ("d >= '2026-09-20'", 200), ("d < '2026-01-05'", 200), ("d <= '2026-01-01'", 200),
            ("d BETWEEN '2026-02-01' AND '2026-02-04'", 200), ("d IN ('2026-03-03','2026-04-04')", 100), ("d > '2027-01-01'", 5),
            ("g = 2 AND m >= '2026-01-27'", 60), ("g = 2 AND m < '2026-01-03 00:00:00'", 60), ("g = 2 AND m = '2026-01-08 10:00:07.500'", 20), ("g IN (1,3) AND m > '2026-01-26'", 80),
            ("s = 'dev'", 1500), ("s = 'zz'", 200), ("s > 'dev1'", 300), ("s >= 'dev1'", 400), ("s < 'a b'", 500), ("s <= ''", 1300), ("s LIKE 'z%'", 200), ("s LIKE 'DE_1'", 900), ("s LIKE 'z'", 200), ("n LIKE 'z%'", 200), ("s LIKE 'a \\_%'", 400), ("s LIKE '%z'", 600), ("s LIKE '_z%'", 600), ("s LIKE 'dé%'", 900), ("s LIKE 'a %'", 400), ("n LIKE 'dev %'", 900), ("s NOT LIKE 'd%'", 600), ("s LIKE NULL", 600), ("s = 'zz' AND id < 100", 200),
            ("n = 'dev'", 1500), ("n = 'zz'", 200), ("n > 'dev1'", 300), ("n < 'a '", 500), ("n = 'dev '", 1500), ("n = ''", 200),
            ("e = 'b'", 500), ("e = 'b' AND id > 550", 60), ("g = 1 AND s = 'zz'", 100), ("g = 1 AND s = 'dev1'", 400),
        ] {
            let sql = format!("SELECT id FROM a WHERE {} ORDER BY id", c);
            assert_eq!(q(&db, &sql), q(&db, &sql.replace("FROM a", "FROM b")), "{}", c);
            assert!(reads(&db, &sql) <= most, "{}: {}", c, reads(&db, &sql));
        }
        for (sql, most) in [
            ("SELECT m FROM a WHERE g = 2 ORDER BY m DESC LIMIT 3", 20),
            ("SELECT m FROM a WHERE g = 2 ORDER BY m LIMIT 9", 40),
            ("SELECT m FROM a WHERE g = 2 AND m < '2026-01-20' ORDER BY m DESC LIMIT 3", 20),
            ("SELECT m FROM a WHERE g = 2 AND m > '2026-01-20' ORDER BY m LIMIT 3", 20),
            ("SELECT m FROM a WHERE g = 2 AND m >= '2026-01-20 10:00:00' AND m <= '2026-01-22' ORDER BY m DESC", 60),
            ("SELECT d FROM a WHERE d > '2026-04-01' ORDER BY d LIMIT 3", 30),
            ("SELECT d FROM a WHERE d <= '2026-04-01' ORDER BY d DESC LIMIT 3", 20),
            ("SELECT d FROM a WHERE d < '2026-01-02' ORDER BY d DESC", 99),
            ("SELECT id FROM a WHERE s = 'zz' ORDER BY id LIMIT 3", 20),
            ("SELECT id FROM a WHERE e = 'x' ORDER BY id DESC LIMIT 3", 20),
            ("SELECT x.id, y.id FROM b x JOIN a y ON y.d = x.d WHERE x.id < 9 ORDER BY 1, 2", 900),
            ("SELECT x.id, y.id FROM b x JOIN a y ON y.g = x.g AND y.m = x.m WHERE x.id < 9 ORDER BY 1, 2", 700),
            ("SELECT x.id, y.id FROM b x JOIN a y ON y.s = x.s AND y.id = x.id WHERE x.id < 90 ORDER BY 1, 2", 900),
            ("SELECT x.id, y.id FROM b x JOIN a y ON y.n = x.n WHERE x.id < 9 ORDER BY 1, 2", 4000),
            ("SELECT g, MAX(m), MIN(m) FROM a WHERE m < '2026-01-20' GROUP BY g ORDER BY g", 100),
        ] {
            assert_eq!(q(&db, sql), q(&db, &sql.replace("FROM a", "FROM b").replace("JOIN a", "JOIN b")), "{}", sql);
            assert!(reads(&db, sql) <= most, "{}: {}", sql, reads(&db, sql));
        }
    }

    #[test]
    fn groups_are_walked_with_conditions_texts_and_distinct() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (id INT PRIMARY KEY, g INT, s VARCHAR(20), v INT, w INT, KEY gv(g,v), KEY sv(s,v DESC), KEY gs(g,s,v))").unwrap();
        let rows = (0..3000).map(|i| format!("({},{},'{}',{},{})", i, i % 7, ["dev", "DEV", "dev ", "b", "a c", "a"][i % 6], if i % 11 == 0 { "NULL".to_string() } else { (i * 37 % 1000).to_string() }, i % 5)).collect::<Vec<_>>();
        run(&db, &format!("INSERT INTO x VALUES {}", rows.join(","))).unwrap();
        let sorted = |sql: &str| {
            let mut r = q(&db, sql);
            r.sort();
            r
        };
        for (sql, most) in [
            ("SELECT g, MAX(v) FROM x GROUP BY g", 40),
            ("SELECT MAX(v) m FROM x GROUP BY g HAVING m > 5 ORDER BY m DESC", 40),
            ("SELECT g + 1, MIN(v), MAX(v) FROM x WHERE v < 500 GROUP BY g", 80),
            ("SELECT g, MIN(v), MAX(v) FROM x WHERE v >= 500 GROUP BY g", 80),
            ("SELECT s, MIN(v), MAX(v) FROM x WHERE v > 500 GROUP BY s", 80),
            ("SELECT s, MIN(v), MAX(v) FROM x WHERE v < 500 GROUP BY s", 80),
            ("SELECT g, MAX(v) FROM x WHERE v > 5000 GROUP BY g", 80),
            ("SELECT DISTINCT g FROM x WHERE v >= 500 AND v < 900", 80),
            ("SELECT COUNT(DISTINCT g) FROM x WHERE v > 500", 80),
            ("SELECT s FROM x WHERE v BETWEEN 500 AND 600 GROUP BY s", 80),
            ("SELECT g, MAX(v) FROM x WHERE v BETWEEN 100 AND 300 AND g IN (1, 3, 99) GROUP BY g", 40),
            ("SELECT g, MAX(v) FROM x WHERE g > 3 AND w <> 2 GROUP BY g", 200),
            ("SELECT g, MIN(v) FROM x WHERE v IS NULL GROUP BY g", 9999),
            ("SELECT g, MAX(v) FROM x WHERE v <=> 37 OR v IS NULL GROUP BY g", 9999),
            ("SELECT HEX(s), COUNT(DISTINCT s) FROM x GROUP BY s", 60),
            ("SELECT DISTINCT s FROM x", 60),
            ("SELECT DISTINCT g FROM x ORDER BY g DESC", 40),
            ("SELECT DISTINCT s, g FROM x", 300),
            ("SELECT DISTINCT g a, s g FROM x", 300),
            ("SELECT COUNT(DISTINCT g), SUM(DISTINCT g) FROM x", 40),
            ("SELECT g, COUNT(DISTINCT s) FROM x GROUP BY g", 300),
            ("SELECT s, MAX(v), MIN(v) FROM x GROUP BY s", 80),
            ("SELECT DISTINCT v FROM x", 9999),
        ] {
            let slow = match sql.find(" WHERE ") {
                Some(at) => format!("{} WHERE RAND() < 2 AND {}", &sql[..at], &sql[at + 7..]),
                None => sql.replacen(" FROM x", " FROM x WHERE RAND() < 2", 1),
            };
            // (Which of equal texts is shown is not said.)
            let fold = |r: Vec<Vec<String>>| r.into_iter().map(|r| r.into_iter().map(|c| c.to_lowercase()).collect::<Vec<_>>()).collect::<std::collections::BTreeSet<_>>();
            let sql_ = sql.replace("HEX(s)", "s");
            assert_eq!(fold(sorted(&sql_)), fold(sorted(&slow.replace("HEX(s)", "s"))), "{}", sql);
            assert_eq!(sorted(&sql_).len(), sorted(&slow).len(), "{}", sql);
            let n = reads(&db, sql);
            assert!(n <= most, "{} read {}", sql, n);
        }
        assert_eq!(q(&db, "SELECT g, MAX(v) FROM x GROUP BY g LIMIT 2 OFFSET 1").len(), 2);
        assert!(reads(&db, "SELECT DISTINCT g FROM x LIMIT 1") < 10);
        // The whole last row of each: the few groups lead to them.
        let last = "SELECT x.id FROM x JOIN (SELECT g, MAX(v) m FROM x GROUP BY g HAVING g < 4) y ON y.g = x.g AND y.m = x.v ORDER BY 1";
        assert_eq!(q(&db, last), q(&db, &last.replace(" GROUP", " WHERE RAND() < 2 GROUP")));
        assert!(reads(&db, last) < 150, "{}", reads(&db, last));
    }

    #[test]
    fn grouped_endpoints_fetch_non_integer_values() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (id INT PRIMARY KEY, g INT, v DECIMAL(20,2), UNIQUE KEY ix(g,v DESC))").unwrap();
        run(&db, "INSERT INTO x VALUES (1,1,9007199254740992.00),(2,1,NULL),(3,1,9007199254740992.01),(4,2,NULL),(5,NULL,-1.25)").unwrap();
        let sql = "SELECT g, MIN(v), MAX(v) FROM x GROUP BY g ORDER BY g";
        assert_eq!(q(&db, sql), q(&db, &sql.replace(" GROUP", " WHERE RAND() < 2 GROUP")));
    }

    #[test]
    fn grouped_endpoints_composite_keys_and_sparse_groups() {
        let db = Mem::default();
        run(&db, "CREATE TABLE x (g INT, h INT, v DATETIME, PRIMARY KEY (g DESC, h, v))").unwrap();
        run(&db, "INSERT INTO x VALUES (1,1,'2025-06-02'),(1,1,'2024-01-02'),(1,2,'2023-03-01'),(2,1,'2022-01-01')").unwrap();
        let sql = "SELECT g,h,MIN(v),MAX(v) FROM x GROUP BY g,h";
        assert_eq!(q(&db, sql), q(&db, &sql.replace(" GROUP", " WHERE RAND() < 2 GROUP")));
        let rows = (10..110).map(|i| format!("({},1,'2023-03-01')", i)).collect::<Vec<_>>();
        run(&db, &format!("INSERT INTO x VALUES {}", rows.join(","))).unwrap();
        assert_eq!(q(&db, sql), q(&db, &sql.replace(" GROUP", " WHERE RAND() < 2 GROUP")));
        assert!(reads(&db, sql) < 210, "sparse groups should revert to a scan");
    }

    #[test]
    fn count_star_by_index() {
        let db = Mem::default();
        run(&db, "CREATE TABLE c (id INT PRIMARY KEY, k INT, v VARCHAR(200), INDEX(k))").unwrap();
        for i in 0..5000 {
            run(&db, &format!("INSERT INTO c VALUES ({}, {}, 'some longer value {}')", i, i % 7, i)).unwrap();
        }
        run(&db, "DELETE FROM c WHERE id % 3 = 0").unwrap();
        let slow = q(&db, "SELECT COUNT(*) FROM c WHERE 1 = 1");
        assert_eq!(slow, vec![vec!["3333"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM c"), slow);
        assert_eq!(q(&db, "SELECT COUNT(1) AS n FROM c"), slow);
        assert!(q(&db, "SELECT COUNT(*) FROM c LIMIT 0").is_empty());
        assert!(run(&db, "SELECT COUNT(*) FROM nope").is_err());
    }

    #[test]
    fn unions() {
        let db = Mem::default();
        for sql in [
            "CREATE TABLE m (id INT PRIMARY KEY, t INT, seq INT, body VARCHAR(10))",
            "CREATE TABLE n (id INT PRIMARY KEY, body VARCHAR(10))",
            "INSERT INTO m VALUES (1,1,1,'a'),(2,1,2,'b'),(3,2,1,'c'),(4,2,2,'d')",
            "INSERT INTO n VALUES (1,'b'),(2,'x')",
        ] {
            run(&db, sql).unwrap();
        }
        // The ORM shape: the newest row of each parent, one member each.
        assert_eq!(
            q(&db, "SELECT `M`.* FROM (SELECT * FROM (SELECT id, body FROM m AS `M` WHERE `M`.t = 1 ORDER BY `M`.seq DESC LIMIT 1) AS sub UNION ALL SELECT * FROM (SELECT id, body FROM m AS `M` WHERE `M`.t = 2 ORDER BY `M`.seq DESC LIMIT 1) AS sub) AS `M`"),
            vec![vec!["2", "b"], vec!["4", "d"]]
        );
        assert_eq!(q(&db, "SELECT body FROM m WHERE t = 1 UNION ALL SELECT body FROM n").len(), 4);
        assert_eq!(q(&db, "SELECT body FROM m WHERE t = 1 UNION SELECT body FROM n ORDER BY body"), vec![vec!["a"], vec!["b"], vec!["x"]]);
        assert_eq!(q(&db, "SELECT body FROM m UNION ALL SELECT body FROM n ORDER BY body DESC LIMIT 2"), vec![vec!["x"], vec!["d"]]);
        assert_eq!(q_err(&db, "SELECT body FROM m UNION ALL SELECT body FROM n ORDER BY m.body DESC LIMIT 2"), "Table 'm' from one of the SELECTs cannot be used in global ORDER clause");
        assert_eq!(q(&db, "(SELECT body FROM m ORDER BY seq DESC LIMIT 1) UNION ALL (SELECT body FROM n ORDER BY id LIMIT 1) ORDER BY 1"), vec![vec!["b"], vec!["b"]]);
        // Numbers of either sign type are the same value; mixed column types.
        assert_eq!(q(&db, "SELECT 1 UNION SELECT CAST(1 AS UNSIGNED)"), vec![vec!["1"]]);
        assert_eq!(q(&db, "SELECT id FROM n UNION ALL SELECT body FROM n ORDER BY 1").len(), 4);
        // Told apart as what the column becomes (review of 2eb4b74).
        assert_eq!(q(&db, "SELECT 1 UNION SELECT '1'"), vec![vec!["1"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM (SELECT 1.0 a UNION SELECT '1.0' UNION ALL SELECT 1) u"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT 1 UNION ALL SELECT 1.50 UNION SELECT 1.0"), vec![vec!["1.00"], vec!["1.50"]]);
        assert_eq!(q(&db, "SELECT 1 UNION SELECT 1.0 UNION SELECT body FROM n WHERE id > 9"), vec![vec!["1"], vec!["1.0"]]);
        // In subqueries, EXISTS, derived tables; correlated members.
        assert_eq!(q(&db, "SELECT id FROM m WHERE body IN (SELECT body FROM n UNION SELECT 'c') ORDER BY id"), vec![vec!["2"], vec!["3"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM m WHERE EXISTS (SELECT 1 FROM n WHERE n.body = m.body UNION ALL SELECT 1 FROM n WHERE m.body = 'd')"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM (SELECT body FROM m UNION SELECT body FROM n) u"), vec![vec!["5"]]);
        assert!(run(&db, "SELECT 1, 2 UNION SELECT 3").is_err());
        let st = crate::parser::parse_script("SELECT 1 FROM a.b UNION SELECT 1 FROM c.d").unwrap().remove(0).stmt;
        let Stmt::Select(sel) = st else { panic!() };
        assert_eq!(tables_read(&sel).len(), 2);
    }

    // Answers measured on MySQL 8.0.45: IF, CASE, COALESCE and IFNULL of a text
    // and a number are texts in every row (0 = 'x' was true).
    #[test]
    fn one_of_several_values_is_of_the_type_of_all() {
        let db = Mem::default();
        run(&db, "CREATE TABLE w (id INT PRIMARY KEY, g INT, i INT, s VARCHAR(9), d DATE, e ENUM('x','y'))").unwrap();
        run(&db, "INSERT INTO w VALUES (1, 1, 7, 'x', '2024-05-06', 'x'), (2, 2, 0, NULL, NULL, 'y'), (3, 1, -7, 'abc', '2020-01-01', NULL), (4, 2, 10, '0', '2024-05-06', 'x')").unwrap();
        let ids = |w: &str| q(&db, &format!("SELECT id FROM w WHERE {} ORDER BY id", w)).into_iter().map(|r| r[0].clone()).collect::<Vec<_>>().join(",");
        for (w, want) in [
            ("IFNULL(s, 0) = 'x'", "1"),
            ("COALESCE(s, 0) IN ('x', 'y')", "1"),
            ("IFNULL(s, 0) <> 'x'", "2,3,4"),
            ("IF(g = 1, 'b-7', i) = 'b-7'", "1,3"),
            ("IF(g = 1, 'b-7', i) BETWEEN 'a' AND 'x'", "1,3"),
            ("CASE WHEN g = 1 THEN s ELSE i END = 'x'", "1"),
            ("IF(g = 1, 'z', i) = 0", "1,2,3"),
            ("IFNULL(d, i) = '0'", "2"),
            ("IF(g = 1, e, i)", "1,4"),
            // (The same in a subquery that takes the row's values.)
            ("EXISTS (SELECT 1 FROM w p WHERE p.id = 1 AND p.s = IFNULL(w.s, 0))", "1"),
            ("EXISTS (SELECT 1 FROM w p WHERE p.id = 1 AND p.d = IFNULL(w.d, w.i))", "1,4"),
        ] {
            assert_eq!(ids(w), want, "{}", w);
        }
        assert_eq!(q(&db, "SELECT MIN(IFNULL(s, i)), MAX(IFNULL(s, i)), COUNT(DISTINCT IFNULL(s, i)) FROM w"), vec![vec!["0", "x", "3"]]);
        assert_eq!(q(&db, "SELECT id FROM w ORDER BY IF(g = 2, i, s), id"), vec![vec!["2"], vec!["4"], vec!["3"], vec!["1"]]);
        assert_eq!(q(&db, "SELECT a.id, b.id FROM w a JOIN w b ON IFNULL(a.s, a.i) = b.s ORDER BY 1"), vec![vec!["1", "1"], vec!["2", "4"], vec!["3", "3"], vec!["4", "4"]]);
    }

    // Answers measured on MySQL 8.0.45: a strict write that reads a text as
    // a number or a date it is not fails (1292); without STRICT, and with
    // IGNORE, it warns.
    #[test]
    fn a_strict_write_refuses_a_text_that_is_no_number() {
        let db = Mem::default();
        let lax = Session { lax: true, sql_mode: Some(String::new()), ..sess() };
        let run_as = |sql: &str, s: &Session| {
            let stmt = crate::parse_script(sql).map_err(|e| e.to_string())?.remove(0).stmt;
            let cat = Catalog::load(&db)?;
            let mut ctx = Ctx { now: "2026-01-01 00:00:00".into(), rng: 1, ..Ctx::default() };
            let (b, o) = execute(&stmt, sql, &cat, &db, &mut ctx, s)?;
            for (k, v) in b.changes {
                match v {
                    Some(v) => db.0.borrow_mut().insert(k, v),
                    None => db.0.borrow_mut().remove(&k),
                };
            }
            Ok::<_, String>((o.affected, o.warned.list.iter().map(|w| format!("{} {}", w.code, w.text)).collect::<Vec<_>>().join("; ")))
        };
        for sql in ["CREATE TABLE t (id BIGINT PRIMARY KEY, s VARCHAR(40), n INT, UNIQUE KEY (s))", "INSERT INTO t VALUES (1, 'a', 0), (2, '5', 0), (3, '7x', 0)", "CREATE TABLE u (id BIGINT)"] {
            run(&db, sql).unwrap();
        }
        let strict = sess();
        let fails = |sql: &str, e: &str| assert_eq!(run_as(sql, &strict).err().as_deref(), Some(e), "{}", sql);
        let a = "Truncated incorrect DOUBLE value: 'a'";
        fails("UPDATE t SET n = n + 1 WHERE s = 0", a);
        fails("UPDATE t SET n = n + 1 WHERE s IN (0, 1)", a);
        fails("UPDATE t SET n = n + 1 WHERE s BETWEEN 0 AND 1", a);
        fails("UPDATE t SET n = n + 1 WHERE s + 0 > 1", a);
        fails("UPDATE t SET n = n + 1 WHERE s < NOW()", "Truncated incorrect datetime value: 'a'");
        fails("UPDATE t SET n = n + 1 WHERE id = 'q'", "Truncated incorrect DOUBLE value: 'q'");
        fails("DELETE FROM t WHERE s = 0 AND n < 0", a);
        fails("UPDATE t SET n = s + 0 WHERE id = 1", a);
        fails("INSERT INTO u SELECT id FROM t WHERE s = 0", a);
        // (Rows it does not read say nothing; nor does LIKE.)
        assert_eq!(run_as("UPDATE t SET n = n + 1 WHERE id = 2 AND s = 0", &strict), Ok((0, String::new())));
        assert_eq!(run_as("UPDATE t SET n = IF(s = 0, 1, 2) WHERE id = 2", &strict).map(|o| o.0), Ok(1));
        assert_eq!(run_as("UPDATE t SET n = n + 1 WHERE s LIKE 0", &strict), Ok((0, String::new())));
        let two = "1292 Truncated incorrect DOUBLE value: 'a'; 1292 Truncated incorrect DOUBLE value: '7x'";
        assert_eq!(run_as("UPDATE IGNORE t SET n = n + 1 WHERE s = 0", &strict), Ok((1, two.into())));
        assert_eq!(run_as("UPDATE t SET n = n + 1 WHERE s = 0", &lax), Ok((1, two.into())));
        assert_eq!(q(&db, "SELECT id, n FROM t ORDER BY id"), vec![vec!["1", "2"], vec!["2", "2"], vec!["3", "0"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM t WHERE s = 0"), vec![vec!["1"]]);
        // NULLIF compares as = does (P335).
        run(&db, "CREATE TABLE d (id INT PRIMARY KEY, d DATE, a VARCHAR(9))").unwrap();
        run(&db, "INSERT INTO d VALUES (1, '2026-01-01', 'a')").unwrap();
        assert_eq!(q_err(&db, "SELECT NULLIF(d, 'x') FROM d"), "Incorrect DATE value: 'x'");
        fails("UPDATE d SET a = 'z' WHERE NULLIF(d, 'x') IS NOT NULL", "Incorrect date value: 'x' for column 'd' at row 1");
        assert_eq!(q(&db, "SELECT a, NULLIF(d, '2026-01-01'), NULLIF(d, '2026-1-2') FROM d"), vec![vec!["a", "NULL", "2026-01-01"]]);
    }

    // Answers measured on MySQL 8.0.45.
    #[test]
    fn a_constant_side_is_worked_out_once_and_answers_as_its_literal() {
        let db = Mem::default();
        for sql in [
            "CREATE TABLE c (id INT PRIMARY KEY, v INT, d DECIMAL(10,3), s VARCHAR(20), ts DATETIME, tm TIME)",
            "INSERT INTO c VALUES (1,5,0.333,'abc','2026-01-01 10:00:00','10:00:00'),(2,-3,0.1,'S5','2026-03-01 00:00:00','23:59:59'),(3,NULL,NULL,NULL,NULL,NULL),(4,100,1.5,'2026-01-01','2026-01-01 00:00:00','00:00:01')",
        ] {
            run(&db, sql).unwrap();
        }
        let r = |sql: &str| q(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>().join(" ");
        let ids = |w: &str| r(&format!("SELECT id FROM c WHERE {} ORDER BY id", w));
        assert_eq!(ids("v < 1000+3000"), "1 2 4");
        assert_eq!(ids("v BETWEEN 10-20 AND 2*3"), "1 2");
        assert_eq!(ids("v IN (5, 1+1, 100, -3*1, 9, NULL)"), "1 2 4");
        assert_eq!(ids("v NOT IN (5, 1+1, 7, 4, 9, 10)"), "2 4");
        assert_eq!(ids("d < 1e0/3"), "1 2");
        assert_eq!(ids("d = 0.1+0"), "2");
        assert_eq!(ids("ts < TIMESTAMP '2026-01-01 10:00:00' + INTERVAL 1 SECOND"), "1 4");
        assert_eq!(ids("ts > DATE '2026-01-01'"), "1 2");
        assert_eq!(ids("s = LOWER('S5')"), "2");
        assert_eq!(ids("s = CONCAT('s5' COLLATE utf8mb4_bin)"), "");
        // (A date against a text column compares as dates, not as texts.)
        assert_eq!(ids("s = DATE '2026-01-01'"), "4");
        assert_eq!(ids("v < RAND() * 0 + 6"), "1 2");
        // Its warning once for the statement, as MySQL's, not one a row.
        let cat = Catalog::load(&db).unwrap();
        for w in ["v < '4x' + 0", "v < 1/0"] {
            let Stmt::Select(sel) = crate::parse_script(&format!("SELECT id FROM c WHERE {}", w)).unwrap().remove(0).stmt else { panic!() };
            let mut ctx = Ctx::default();
            select(&sel, &cat, &db, &mut ctx, &sess()).unwrap();
            assert_eq!(ctx.more.warned().n, 1, "{}", w);
        }
    }

    #[test]
    fn steady_parts_are_worked_out_once_and_answer_the_same() {
        let db = Mem::default();
        for sql in [
            "CREATE TABLE c (id INT PRIMARY KEY, v INT, ts DATETIME, s VARCHAR(10))",
            "INSERT INTO c VALUES (1,5,'2026-01-01 10:00:00','a'),(2,-3,'2026-03-01 00:00:00','b'),(3,NULL,NULL,NULL),(4,100,'2026-01-01 00:00:00','c')",
        ] {
            run(&db, sql).unwrap();
        }
        let cat = Catalog::load(&db).unwrap();
        // (A statement's own number, as a node's: what eval remembers.)
        let run_q = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let mut ctx = Ctx::new(1_767_225_600_000_000, 7);
            let rs = select(&sel, &cat, &db, &mut ctx, &sess()).unwrap();
            let rows = rs.rows.into_iter().map(|r| r.into_iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join(" ");
            (rows, ctx.more.warned().n)
        };
        for (sql, want) in [
            ("SELECT id, v + (2*3), CASE WHEN ts < TIMESTAMP '2026-01-01 00:00:00' + INTERVAL 1 DAY THEN 'y' ELSE 'n' END, CONCAT(s, LOWER('X')) FROM c ORDER BY id", "1,11,y,ax 2,3,n,bx 3,NULL,n,NULL 4,106,y,cx"),
            ("SELECT id FROM c WHERE v + 0 < 1000 + 3000 AND ts + INTERVAL 0 SECOND < TIMESTAMP '2026-01-02 00:00:00' ORDER BY id", "1 4"),
            ("SELECT SUM(v < 10 * 10), MAX(s = UPPER('b') COLLATE utf8mb4_bin) FROM c", "2,0"),
            ("SELECT id, RAND() < 2, v + (SELECT 1) FROM c WHERE id < 3 ORDER BY id", "1,1,6 2,1,-2"),
        ] {
            assert_eq!(run_q(sql).0, want, "{}", sql);
        }
        // (P309) Without ERROR_FOR_DIVISION_BY_ZERO 1/0 is NULL, no warning.
        let quiet = Session { modes: crate::session::mode_bits("STRICT_TRANS_TABLES"), ..sess() };
        for sql in ["SELECT 1/0, v/0, v % 0 FROM c", "SELECT id FROM c WHERE v = 1/0", "SELECT id FROM c WHERE v + 0 = 1/0", "SELECT LN(0) IS NULL"] {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let mut ctx = Ctx::new(1_767_225_600_000_000, 7);
            select(&sel, &cat, &db, &mut ctx, &quiet).unwrap();
            assert_eq!(ctx.more.warned().n, (sql == "SELECT LN(0) IS NULL") as u64, "{}", sql);
        }
        // A long IN list of literals: as each item compared in turn.
        for (sql, want) in [
            ("SELECT id, v * 1 IN (1,2,3,4,5,100) FROM c ORDER BY id", "1,1 2,0 3,NULL 4,1"),
            ("SELECT id, v * 1 NOT IN (1,2,3,4,5,NULL) FROM c ORDER BY id", "1,0 2,NULL 3,NULL 4,NULL"),
            ("SELECT id, v + 0.0 IN (1,2,3,4,5.0,100) FROM c ORDER BY id", "1,1 2,0 3,NULL 4,1"),
            ("SELECT id, CONCAT(s, '') IN ('A','x','y','z','w') FROM c ORDER BY id", "1,1 2,0 3,NULL 4,0"),
            ("SELECT id, v * 1 IN ('5','x','y','z','100') FROM c ORDER BY id", "1,1 2,0 3,NULL 4,1"),
        ] {
            assert_eq!(run_q(sql).0, want, "{}", sql);
        }
        // A part that warns says it for each row, as MySQL's select list.
        assert_eq!(run_q("SELECT v + ('4x' + 0) FROM c"), ("9 1 NULL 104".into(), 4));
        assert_eq!(run_q("SELECT v + 1/0 FROM c"), ("NULL NULL NULL NULL".into(), 4));
    }

    #[test]
    fn rows_quantifiers_joined_columns_and_lateral() {
        let db = Mem::default();
        for sql in [
            "CREATE TABLE a (id INT PRIMARY KEY, x INT, s VARCHAR(10), KEY kx (x))",
            "CREATE TABLE b (id INT PRIMARY KEY, x INT, y INT)",
            "INSERT INTO a VALUES (1,10,'p%q'),(2,20,'b_c'),(3,NULL,NULL),(4,40,'d')",
            "INSERT INTO b SET id = 1, x = 10, y = 7",
            "INSERT INTO b VALUES ROW(2,21,8), ROW(5,50,9)",
        ] {
            run(&db, sql).unwrap();
        }
        let r = |sql: &str| q(&db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>().join(" ");
        let err = |sql: &str| match crate::parse_script(sql).map(|mut s| s.remove(0).stmt) {
            Ok(Stmt::Select(sel)) => select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess()).unwrap_err(),
            Ok(_) => panic!("not a select"),
            Err(e) => e.to_string(),
        };
        assert_eq!(r("SELECT (1,2)=(1,2), (1,NULL)=(1,2), (1,NULL)=(2,2), (NULL,1)<=>(NULL,1), (1,2)<(1,3), (1,NULL)<(2,1), (NULL,1)<(2,1)"), "1,NULL,0,1,1,1,NULL");
        assert_eq!(r("SELECT (1,2) IN ((1,2),(3,4)), (1,NULL) IN ((1,2)), (1,NULL) IN ((2,2)), (1,2) NOT IN ((3,4))"), "1,NULL,0,1");
        assert_eq!(r("SELECT id FROM a WHERE (id,x) IN (SELECT id,x FROM b)"), "1");
        assert_eq!(r("SELECT id FROM a WHERE (id,x) = (SELECT id,x FROM b WHERE id=1)"), "1");
        // Without rows ALL is true and ANY false, also for a NULL.
        assert_eq!(r("SELECT NULL > ALL (SELECT x FROM a WHERE id=9), NULL > ANY (SELECT x FROM a WHERE id=9), NULL > ALL (SELECT id FROM a)"), "1,0,NULL");
        assert_eq!(r("SELECT 1 = ANY (SELECT x FROM a), 11 > SOME (SELECT x FROM a), 100 > ALL (SELECT x FROM a), 1 > ALL (SELECT x FROM a)"), "NULL,1,NULL,0");
        // LIMIT in a subquery of IN, ANY, SOME or ALL is MySQL 8.0's 1235,
        // through a UNION and in the brackets of a list of one too; a
        // scalar subquery and a derived table may have one.
        for sql in [
            "SELECT id FROM a WHERE x IN (SELECT x FROM b LIMIT 1)",
            "SELECT id FROM a WHERE x NOT IN (SELECT x FROM b ORDER BY x LIMIT 0)",
            "SELECT id FROM a WHERE x = ANY (SELECT x FROM b LIMIT 1)",
            "SELECT id FROM a WHERE x <> ALL (SELECT x FROM b LIMIT 1 OFFSET 1)",
            "SELECT x IN (SELECT x FROM b UNION SELECT 5 LIMIT 1) FROM a",
            "SELECT id FROM a WHERE x IN ((SELECT x FROM b LIMIT 1))",
            "SELECT id FROM a WHERE x > ALL (SELECT x FROM b LIMIT 1)",
        ] {
            assert!(err(sql).contains("doesn't yet support 'LIMIT & IN/ALL/ANY/SOME subquery'"), "{}: {}", sql, err(sql));
        }
        assert_eq!(r("SELECT id FROM a WHERE x IN (SELECT x FROM (SELECT x FROM b ORDER BY id LIMIT 1) t)"), "1");
        assert_eq!(r("SELECT id FROM a WHERE x IN ((SELECT x FROM b ORDER BY id LIMIT 1), 40) ORDER BY id"), "1 4");
        // A subquery whose first member is in brackets.
        assert_eq!(r("SELECT id FROM a WHERE x IN ((SELECT x FROM b WHERE id = 1) UNION SELECT 40) ORDER BY id"), "1 4");
        assert_eq!(r("SELECT id FROM a WHERE x = ANY ((SELECT x FROM b WHERE id = 1) UNION (SELECT 40)) ORDER BY id"), "1 4");
        assert_eq!(r("SELECT COUNT(*) FROM a WHERE EXISTS ((SELECT 1 FROM b WHERE id = 9) UNION SELECT 1)"), "4");
        assert_eq!(r("SELECT ((SELECT x FROM b WHERE id = 1) UNION SELECT 3 LIMIT 1), ((SELECT 7)), ((SELECT 7) + 1)"), "10,7,8");
        assert!(err("SELECT id FROM a WHERE x IN ((SELECT x FROM b WHERE id = 1) LIMIT 1)").contains("LIMIT & IN/ALL/ANY/SOME"));
        assert_eq!(r("SELECT 'a%c' LIKE 'a|%c' ESCAPE '|', 'abc' LIKE 'a|%c' ESCAPE '|', 'a|' LIKE 'a||' ESCAPE '|'"), "1,0,1");
        assert_eq!(r("SELECT * FROM a JOIN b USING (id) ORDER BY id"), "1,10,p%q,10,7 2,20,b_c,21,8");
        assert_eq!(r("SELECT * FROM a NATURAL RIGHT JOIN b ORDER BY id"), "1,10,7,p%q 2,21,8,NULL 5,50,9,NULL");
        assert_eq!(r("SELECT a.id, t.m FROM a LEFT JOIN LATERAL (SELECT b.y m FROM b WHERE b.x >= a.x ORDER BY b.y LIMIT 1) t ON TRUE ORDER BY 1"), "1,7 2,8 3,NULL 4,9");
        assert_eq!(r("SELECT a.id, t.n FROM a, LATERAL (SELECT COUNT(*) n FROM b WHERE b.id > a.id) t WHERE t.n > 1 ORDER BY 1"), "1,2");
        assert_eq!(r("TABLE b ORDER BY id DESC LIMIT 1"), "5,50,9");
        assert_eq!(r("SELECT q FROM (VALUES ROW(1,2),ROW(3,4)) t (p,q) WHERE p > 1"), "4");
        assert_eq!(r("SELECT id FROM a USE INDEX (KX) IGNORE INDEX FOR ORDER BY (PRIMARY) WHERE x = 10"), "1");
        assert_eq!(err("SELECT id FROM a USE INDEX (nope)"), "Key 'nope' doesn't exist in table 'a'");
        assert_eq!(err("SELECT (1,2) = (1,2,3)"), "Operand should contain 2 column(s)");
        assert_eq!(err("SELECT 1 > ANY (SELECT id, x FROM a)"), "Operand should contain 1 column(s)");
    }

    #[test]
    fn subqueries_scalar_exists_and_in() {
        let db = Mem::default();
        for sql in [
            "CREATE TABLE r (id INT PRIMARY KEY, dev VARCHAR(20), read_at DATETIME NULL, bid BINARY(4))",
            "CREATE TABLE m (id INT PRIMARY KEY, rid INT, kind VARCHAR(10), created_at DATETIME, INDEX(rid))",
            "INSERT INTO r VALUES (1,'d1',NULL,X'00ff0001'),(2,'d1','2026-01-02 00:00:00',X'00ff0002'),(3,'d2',NULL,X'00ff0003')",
            "INSERT INTO m VALUES (1,1,'platform','2026-01-01 00:00:00'),(2,1,'user','2026-01-01 00:00:00'),(3,2,'platform','2026-01-01 00:00:00'),(4,2,'platform','2026-01-03 00:00:00')",
        ] {
            run(&db, sql).unwrap();
        }
        // Correlated scalar in the select list, outer table by alias.
        assert_eq!(q(&db, "SELECT o.id, (SELECT COUNT(*) FROM m x WHERE x.rid = o.id) AS n FROM r AS o ORDER BY o.id"), vec![vec!["1", "2"], vec!["2", "2"], vec!["3", "0"]]);
        // Correlated EXISTS reading two outer columns.
        assert_eq!(q(&db, "SELECT COUNT(*) FROM r WHERE r.dev = 'd1' AND EXISTS (SELECT 1 FROM m WHERE m.rid = r.id AND m.kind = 'platform' AND (r.read_at IS NULL OR m.created_at > r.read_at))"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT id FROM r WHERE NOT EXISTS (SELECT 1 FROM m WHERE m.rid = r.id)"), vec![vec!["3"]]);
        // IN / NOT IN, empty set, binary values.
        assert_eq!(q(&db, "SELECT id FROM r WHERE id IN (SELECT rid FROM m WHERE kind = 'user')"), vec![vec!["1"]]);
        assert_eq!(q(&db, "SELECT id FROM r WHERE id NOT IN (SELECT rid FROM m) ORDER BY id"), vec![vec!["3"]]);
        assert!(q(&db, "SELECT id FROM r WHERE id IN (SELECT rid FROM m WHERE kind = 'none')").is_empty());
        assert_eq!(q(&db, "SELECT id FROM r WHERE NULL NOT IN (SELECT rid FROM m WHERE kind = 'none') ORDER BY id").len(), 3);
        assert_eq!(q(&db, "SELECT id FROM r WHERE bid IN (SELECT bid FROM r WHERE id >= 2) ORDER BY id"), vec![vec!["2"], vec!["3"]]);
        // Uncorrelated, no FROM, ORDER BY + LIMIT inside.
        assert_eq!(q(&db, "SELECT (SELECT MAX(created_at) FROM m), (SELECT 5)"), vec![vec!["2026-01-03 00:00:00", "5"]]);
        assert_eq!(q(&db, "SELECT id, (SELECT kind FROM m WHERE m.rid = r.id ORDER BY m.id DESC LIMIT 1) FROM r ORDER BY id"), vec![vec!["1", "user"], vec!["2", "platform"], vec!["3", "NULL"]]);
        // Inner columns win over outer ones of the same name.
        assert_eq!(q(&db, "SELECT id, (SELECT COUNT(*) FROM m WHERE id > 2) FROM r WHERE id = 1"), vec![vec!["1", "2"]]);
        // Writes.
        run(&db, "UPDATE r SET dev = 'd9' WHERE id IN (SELECT rid FROM m WHERE kind = 'user')").unwrap();
        assert_eq!(q(&db, "SELECT dev FROM r WHERE id = 1"), vec![vec!["d9"]]);
        run(&db, "DELETE FROM m WHERE rid IN (SELECT id FROM r WHERE dev = 'd9')").unwrap();
        assert_eq!(q(&db, "SELECT COUNT(*) FROM m"), vec![vec!["2"]]);
        // Errors as MySQL.
        let cat = Catalog::load(&db).unwrap();
        let err = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            select(&sel, &cat, &db, &mut Ctx::default(), &sess()).unwrap_err()
        };
        assert!(err("SELECT (SELECT id FROM r)").contains("more than 1 row"));
        // (Known when it is read.)
        assert_eq!(crate::parse_script("SELECT (SELECT id, dev FROM r LIMIT 1)").unwrap_err().to_string(), "Operand should contain 1 column(s)");
    }

    fn reads(db: &Mem, sql: &str) -> usize {
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
        let cat = Catalog::load(db).unwrap();
        let c = Counting(db, std::cell::Cell::new(0));
        select(&sel, &cat, &c, &mut Ctx::default(), &sess()).unwrap();
        c.1.get()
    }

    fn setup() -> Mem {
        let db = Mem::default();
        run(&db, "CREATE TABLE app.users (id INT NOT NULL AUTO_INCREMENT, email VARCHAR(100) NOT NULL, name VARCHAR(50), age INT, PRIMARY KEY (id), UNIQUE KEY ue (email), KEY ka (age))").unwrap();
        run(&db, "CREATE TABLE app.posts (id INT NOT NULL AUTO_INCREMENT, user_id INT NOT NULL, title VARCHAR(100), score DECIMAL(6,2), PRIMARY KEY (id), KEY ku (user_id))").unwrap();
        run(&db, "INSERT INTO users (email, name, age) VALUES ('a@x', 'Ann', 30), ('b@x', 'Bob', 25), ('c@x', 'Cy', NULL), ('d@x', 'Di', 30)").unwrap();
        run(&db, "INSERT INTO posts (user_id, title, score) VALUES (1, 'p1', 1.50), (1, 'p2', 2.25), (2, 'p3', 4.00), (9, 'orphan', 0.10)").unwrap();
        db
    }

    #[test]
    fn sql_reports_the_greeting_version() {
        let db = setup();
        assert_eq!(q(&db, "SELECT VERSION(), @@version, @@global.version"), vec![vec![SERVER_VERSION; 3]]);
        assert_eq!(q(&db, "SELECT VERSION FROM information_schema.tables WHERE table_schema='app' AND table_name='users'"), vec![vec!["10"]]);
    }

    #[test]
    fn where_order_limit_and_aliases() {
        let db = setup();
        assert_eq!(q(&db, "SELECT name FROM users WHERE age = 30 ORDER BY name DESC"), vec![vec!["Di"], vec!["Ann"]]);
        assert_eq!(q(&db, "SELECT id, name AS n FROM users ORDER BY n LIMIT 1, 2"), vec![vec!["2", "Bob"], vec!["3", "Cy"]]);
        assert_eq!(q(&db, "SELECT name FROM users WHERE age IS NULL"), vec![vec!["Cy"]]);
        assert_eq!(q(&db, "SELECT name FROM users WHERE email = 'B@X'"), vec![vec!["Bob"]], "folded text compares case-blind");
        assert_eq!(q(&db, "SELECT name FROM users WHERE id IN (4, 2) ORDER BY 1"), vec![vec!["Bob"], vec!["Di"]]);
        assert_eq!(q(&db, "SELECT name FROM users WHERE age BETWEEN 26 AND 30 AND name LIKE 'A%'"), vec![vec!["Ann"]]);
        assert_eq!(q(&db, "SELECT name FROM users ORDER BY age, id"), vec![vec!["Cy"], vec!["Bob"], vec!["Ann"], vec!["Di"]], "NULL first ascending");
        assert_eq!(q(&db, "SELECT 1 + 1, 'x' AS s"), vec![vec!["2", "x"]]);
        assert_eq!(q(&db, "SELECT DATABASE(), @@version_comment"), vec![vec!["app", "nadb"]]);
    }

    #[test]
    fn aggregates_and_groups() {
        let db = setup();
        assert_eq!(q(&db, "SELECT COUNT(*), COUNT(age), MAX(age), MIN(name) FROM users"), vec![vec!["4", "3", "30", "Ann"]]);
        assert_eq!(q(&db, "SELECT age, COUNT(*) AS c FROM users GROUP BY age HAVING c > 1"), vec![vec!["30", "2"]]);
        assert_eq!(q(&db, "SELECT user_id, SUM(score) FROM posts GROUP BY user_id ORDER BY SUM(score) DESC"), vec![vec!["2", "4.00"], vec!["1", "3.75"], vec!["9", "0.10"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM users WHERE id > 100"), vec![vec!["0"]]);
        assert_eq!(q(&db, "SELECT SUM(age) FROM users WHERE id > 100"), vec![vec!["NULL"]]);
        assert_eq!(q(&db, "SELECT COUNT(DISTINCT age) FROM users"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT DISTINCT age FROM users WHERE age IS NOT NULL ORDER BY age"), vec![vec!["25"], vec!["30"]]);
    }

    #[test]
    fn joins_inner_and_left() {
        let db = setup();
        assert_eq!(
            q(&db, "SELECT u.name, p.title FROM users u JOIN posts p ON p.user_id = u.id ORDER BY p.id"),
            vec![vec!["Ann", "p1"], vec!["Ann", "p2"], vec!["Bob", "p3"]]
        );
        assert_eq!(
            q(&db, "SELECT u.name, COUNT(p.id) FROM users u LEFT JOIN posts p ON p.user_id = u.id GROUP BY u.id ORDER BY u.id"),
            vec![vec!["Ann", "2"], vec!["Bob", "1"], vec!["Cy", "0"], vec!["Di", "0"]]
        );
        assert_eq!(q(&db, "SELECT u.name FROM users u LEFT JOIN posts p ON p.user_id = u.id WHERE p.id IS NULL ORDER BY u.name"), vec![vec!["Cy"], vec!["Di"]]);
        assert_eq!(q(&db, "SELECT users.name, posts.title FROM users, posts WHERE posts.user_id = users.id AND posts.score > 2 ORDER BY 2"), vec![vec!["Ann", "p2"], vec!["Bob", "p3"]]);
    }

    #[test]
    fn joins_in_brackets_match_or_miss_as_one() {
        let db = setup();
        // Bob's post p3 exists but its author row does not pass the inner ON,
        // so both tables of the group are NULL (flat LEFT JOINs would keep p3).
        let sql = "SELECT u.name, p.title, w.name FROM users u LEFT JOIN (posts p JOIN users w ON w.id = p.user_id AND w.name = 'Ann') ON p.user_id = u.id ORDER BY u.id, p.id";
        assert_eq!(q(&db, sql), vec![vec!["Ann", "p1", "Ann"], vec!["Ann", "p2", "Ann"], vec!["Bob", "NULL", "NULL"], vec!["Cy", "NULL", "NULL"], vec!["Di", "NULL", "NULL"]]);
        assert_eq!(q(&db, "SELECT u.name FROM users u LEFT JOIN (posts p JOIN users w ON w.id = p.user_id) ON p.user_id = u.id WHERE w.id IS NULL ORDER BY u.id"), vec![vec!["Cy"], vec!["Di"]]);
        assert_eq!(q(&db, "SELECT u.name, p.title FROM users u JOIN (posts p LEFT JOIN users w ON w.id = 99) ON p.user_id = u.id ORDER BY p.id"), vec![vec!["Ann", "p1"], vec!["Ann", "p2"], vec!["Bob", "p3"]]);
    }

    /// (Measured on MySQL 8.0.45; more of them in compat/fixed/times.sql.)
    #[test]
    fn times_added_to_dates() {
        let db = Mem::default();
        run(&db, "CREATE TABLE td (d DATE, dt DATETIME, t TIME)").unwrap();
        run(&db, "INSERT INTO td VALUES ('2026-01-02','2026-01-02 03:00:00','10:00:00')").unwrap();
        for (e, want) in [
            ("TIMEDIFF(d, '01:00:00')", "838:59:59"), ("TIMEDIFF(d, '2026-01-01')", "24:00:00"), ("TIMEDIFF(dt, d)", "NULL"), ("TIMEDIFF('2026-01-03', d)", "24:00:00"), ("TIMEDIFF(d, d)", "00:00:00"),
            ("ADDTIME(d, '01:00:00')", "2026-01-02 01:00:00"), ("ADDTIME(t, d)", "58:00:00"), ("ADDTIME(dt, d)", "NULL"), ("SUBTIME(t, d)", "-38:00:00"), ("ADDTIME(t, t)", "20:00:00"),
        ] {
            assert_eq!(q(&db, &format!("SELECT CONCAT({0}) FROM td", e))[0][0].trim_end_matches(".000000"), want, "{}", e);
        }
    }

    /// (Measured on MySQL 8.0.45; more of them in compat/fixed/order.sql.)
    #[test]
    fn names_of_titles_and_columns() {
        let db = setup();
        run(&db, "CREATE TABLE ua (id INT PRIMARY KEY, v INT, n INT)").unwrap();
        run(&db, "CREATE TABLE ub (id INT PRIMARY KEY, v INT)").unwrap();
        run(&db, "INSERT INTO ua VALUES (3,30,1),(4,40,2)").unwrap();
        run(&db, "INSERT INTO ub VALUES (1,1),(2,2),(3,3),(4,0)").unwrap();
        let r = |sql: &str| q(&db, sql).iter().map(|r| r.join(",")).collect::<Vec<_>>().join(" ");
        let both = "ua RIGHT JOIN ub USING (id)";
        assert_eq!(r(&format!("SELECT ua.id a, ub.v FROM {} ORDER BY id DESC, ub.v", both)), "4,0 3,3 NULL,1 NULL,2");
        assert_eq!(r(&format!("SELECT ub.id a, ub.v FROM {} ORDER BY id DESC, ub.v", both)), "4,0 3,3 2,2 1,1");
        assert_eq!(r(&format!("SELECT ua.id a FROM {} HAVING id > 1 ORDER BY id", both)), "3 4");
        for (sql, clause) in [("ORDER BY id", "order clause"), ("GROUP BY id", "group statement"), ("HAVING id > 1", "having clause")] {
            assert_eq!(q_err(&db, &format!("SELECT ua.id a, ub.id b FROM {} {}", both, sql)), format!("Column 'id' in {} is ambiguous", clause));
        }
        assert_eq!(q_err(&db, "SELECT v, MAX(n) FROM ua GROUP BY v HAVING id < 5"), "Unknown column 'id' in 'having clause'");
        assert_eq!(r("SELECT v, -n v FROM ua ORDER BY v"), "40,-2 30,-1");
        assert_eq!(r("SELECT COUNT(*) id FROM ua GROUP BY id HAVING id > 3"), "1");
        assert_eq!(r("SELECT -id id, COUNT(*) FROM ua GROUP BY -id HAVING id > -4"), "-3,1");
    }

    #[test]
    fn using_finds_the_left_table_with_the_column() {
        let db = setup();
        run(&db, "CREATE TABLE ua (id INT PRIMARY KEY, x INT)").unwrap();
        run(&db, "CREATE TABLE ub (bid INT PRIMARY KEY, aid INT)").unwrap();
        run(&db, "CREATE TABLE uc (id INT PRIMARY KEY, x INT)").unwrap();
        run(&db, "INSERT INTO ua VALUES (1,7)").unwrap();
        run(&db, "INSERT INTO ub VALUES (10,1)").unwrap();
        run(&db, "INSERT INTO uc VALUES (100,7),(1,7)").unwrap();
        for from in ["(ua JOIN ub ON ub.aid = ua.id) JOIN uc USING (x)", "ua JOIN ub ON ub.aid = ua.id JOIN uc USING (x)"] {
            assert_eq!(q(&db, &format!("SELECT ua.id, ub.bid, uc.id FROM {} ORDER BY 3", from)), vec![vec!["1", "10", "1"], vec!["1", "10", "100"]]);
        }
        assert_eq!(q(&db, "SELECT ua.id, uc.id FROM ua JOIN uc USING (id, x)"), vec![vec!["1", "1"]]);
        // A comma or a bracket ends the left side (review of 1f48d7e).
        for from in ["ua, (ub JOIN uc c ON c.id = ub.bid) JOIN uc USING (x)", "ua, ub JOIN uc USING (x)", "ua JOIN (ub JOIN uc USING (x)) ON 1 = 1"] {
            let Stmt::Select(sel) = crate::parse_script(&format!("SELECT 1 FROM {}", from)).unwrap().remove(0).stmt else { panic!() };
            let r = select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess());
            if from.contains("c ON") {
                r.unwrap(); // (its left side has x: c's)
            } else {
                assert!(r.unwrap_err().contains("Unknown column 'x' in 'from clause'"), "{}", from);
            }
        }
        assert_eq!(q(&db, "SELECT z.id FROM ua JOIN uc USING (id) JOIN ua z USING (id)"), vec![vec!["1"]]);
    }

    #[test]
    fn like_on_long_text_does_not_recurse() {
        let db = setup();
        let long = "a".repeat(200_000);
        assert_eq!(q(&db, &format!("SELECT '{}' LIKE '%a%b', '{}b' LIKE '%a%b', 'a%c' LIKE 'a\\%_', 'abc' LIKE 'a\\%_', '' LIKE '%'", long, long)), vec![vec!["0", "1", "1", "0", "1"]]);
    }

    #[test]
    fn indexes_narrow_reads() {
        let db = setup();
        for i in 0..500 {
            run(&db, &format!("INSERT INTO users (email, name, age) VALUES ('u{}@x', 'U{}', {})", i, i, 40 + i % 7)).unwrap();
        }
        let full = reads(&db, "SELECT name FROM users WHERE name = 'U7'");
        assert!(full > 500, "no index on name: a full scan ({})", full);
        assert!(reads(&db, "SELECT name FROM users WHERE id = 7") <= 2, "primary key point read");
        assert!(reads(&db, "SELECT name FROM users WHERE email = 'u7@x'") <= 3, "unique index then the row");
        let r = reads(&db, "SELECT name FROM users WHERE age = 41");
        assert!(r < 200, "secondary index range ({})", r);
        assert!(reads(&db, "SELECT name FROM users WHERE id > 500") < 20, "primary key range");
        assert!(reads(&db, "SELECT name FROM users LIMIT 3") <= 1000, "LIMIT stops early (one page)");
        // A value that does not convert exactly must not narrow wrongly.
        assert_eq!(q(&db, "SELECT COUNT(*) FROM users WHERE id = 2.5"), vec![vec!["0"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM users WHERE id < 2.5"), vec![vec!["2"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM users WHERE age = '41'"), vec![vec!["72"]]);
        // Join uses the inner table's index.
        let j = reads(&db, "SELECT p.title FROM users u JOIN posts p ON p.user_id = u.id WHERE u.id = 1");
        assert!(j < 10, "join through ku ({})", j);
    }

    /// `<=>` reads the keys that `=` reads, and with a NULL those that hold
    /// one: the rows of a full read, in every type, either way round, in
    /// SELECT, UPDATE, DELETE and a join.
    #[test]
    fn null_safe_equal_reads_by_a_key() {
        let db = Mem::default();
        let cols = "id INT PRIMARY KEY, i INT, u BIGINT UNSIGNED, n DECIMAL(8,2), f DOUBLE, t VARCHAR(20), b VARCHAR(20) COLLATE utf8mb4_bin, d DATE, a DATETIME, h TIME, y YEAR, x VARBINARY(8), e ENUM('p','q'), q INT, z INT DEFAULT 0";
        let keys = "KEY (i), KEY (u DESC), KEY (n), KEY (f), KEY (t), KEY (b), KEY (d), KEY (a DESC), KEY (h), KEY (y), KEY (x), KEY (e), UNIQUE KEY two (q, i), KEY three (i, t(2), d), KEY ((LOWER(t)))";
        run(&db, &format!("CREATE TABLE k ({cols}, {keys})")).unwrap();
        run(&db, &format!("CREATE TABLE p ({cols})")).unwrap();
        for t in ["k", "p"] {
            let rows: Vec<String> = (1..=600).map(|r| {
                let or = |v: String, m: i32| if r % m == 0 { "NULL".into() } else { v };
                let day = 1 + r % 28;
                let month = 1 + r % 12;
                format!("({r}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, 0)", or((r % 50).to_string(), 51), or((r % 60).to_string(), 61), or(format!("{}.5", r % 70), 71), or(format!("{}.25", r % 40), 41),
                    or(format!("'{}{}'", ["a", "A", "b"][r as usize % 3], r % 45), 47), or(format!("'{}{}'", ["a", "A"][r as usize % 2], r % 45), 53), or(format!("'2024-{month:02}-{day:02}'"), 59), or(format!("'2024-{month:02}-{day:02} 10:00:00'"), 61),
                    or(format!("'10:{:02}:00'", r % 60), 67), or((1990 + r % 40).to_string(), 43), or(format!("'x{}'", r % 50), 57), or("'p'".into(), 37), or(r.to_string(), 29))
            }).collect();
            run(&db, &format!("INSERT INTO {t} VALUES {}", rows.join(", "))).unwrap();
        }
        let conds = [
            ("id <=> 7", 3), ("7 <=> id", 3), ("i <=> 7", 60), ("'7' <=> i", 60), ("i <=> NULL", 60), ("NULL <=> i", 60), ("u <=> 7", 60), ("u <=> NULL", 60), ("n <=> 7.5", 60), ("n <=> NULL", 60), ("f <=> 7.25", 60), ("f <=> NULL", 60),
            ("t <=> 'A7'", 60), ("t <=> NULL", 60), ("b <=> 'a7'", 60), ("b <=> NULL", 60), ("d <=> '2024-03-15'", 60), ("d <=> NULL", 60), ("a <=> '2024-03-15 10:00:00'", 60), ("a <=> NULL", 60), ("h <=> '10:07:00'", 60), ("h <=> NULL", 60),
            ("y <=> 1995", 60), ("y <=> NULL", 60), ("x <=> 'x7'", 60), ("x <=> NULL", 60), ("e <=> NULL", 60), ("q <=> 7 AND i <=> 7", 3), ("q <=> NULL AND i <=> 8", 10), ("q <=> NULL AND i <=> NULL", 10), ("q <=> NULL", 60), ("(q, i) <=> (7, 7)", 3), ("(q, i) <=> (NULL, 8)", 10),
            ("i <=> 7 AND t <=> NULL AND d <=> NULL", 60), ("i <=> NULL AND t <=> 'a6' AND d > '2024-01-01'", 60), ("id <=> NULL", 3), ("i <=> 7 OR u <=> NULL", 90),
            // (Not by a key; the keys of an expression are not trusted here.)
            ("LOWER(t) <=> 'a7'", 9999), ("LOWER(t) <=> NULL", 9999),
            ("i <=> 7.5", 9999), ("NOT (i <=> 7)", 9999), ("NOT (i <=> NULL)", 9999), ("i <=> u", 9999), ("t <=> 7", 9999), ("t COLLATE utf8mb4_bin <=> 'A7'", 9999), ("b COLLATE utf8mb4_0900_ai_ci <=> 'A7'", 9999), ("e <=> 'q'", 9999), ("(i <=> NULL) = 0", 9999),
            ("i <=> NULL AND i = 7", 60), ("i <=> NULL AND i > 7", 60),
            ("i IS NULL", 60), ("u IS NULL", 60), ("t IS NULL", 60), ("b IS NULL", 60), ("d IS NULL", 60), ("a IS NULL", 60), ("x IS NULL", 60), ("e IS NULL", 60), ("q IS NULL AND i = 8", 10), ("q IS NULL AND i IS NULL", 10), ("i IS NULL AND t = 'a6' AND d > '2024-01-01'", 60),
            ("i = 7 OR u IS NULL", 90), ("i IS NULL OR u IS NULL", 90), ("i IS NULL AND i = 7", 60), ("id IS NULL", 9999), ("i IS NOT NULL", 9999), ("NOT (i IS NULL)", 9999), ("(i IS NULL) = 0", 9999), ("i + 1 IS NULL", 9999),
        ];
        for (c, most) in conds {
            for end in ["ORDER BY id", "ORDER BY t, id DESC LIMIT 4", "ORDER BY i DESC, id LIMIT 3"] {
                let ask = |t: &str| q(&db, &format!("SELECT * FROM {t} WHERE {c} {end}"));
                assert_eq!(ask("k"), ask("p"), "{c} {end}");
            }
            let n = reads(&db, &format!("SELECT z FROM k WHERE {c}"));
            assert!(n <= most, "{c}: {n} reads");
            let ask = |t: &str| q(&db, &format!("SELECT i, MAX(u), MIN(t) FROM {t} WHERE {c} GROUP BY i ORDER BY i"));
            assert_eq!(ask("k"), ask("p"), "{c} GROUP BY");
            // (A text that is no number refuses a write, in both.)
            let write = |t: &str| ["z = z + 1", "z = z + 10"].map(|set| run(&db, &format!("UPDATE {t} SET {set} WHERE {c} {}", if set.ends_with("10") { "ORDER BY ABS(CAST(u AS SIGNED) - 9), id DESC LIMIT 2" } else { "" })).err());
            assert_eq!(write("k"), write("p"), "UPDATE {c}");
            assert_eq!(q(&db, "SELECT * FROM k ORDER BY id"), q(&db, "SELECT * FROM p ORDER BY id"), "UPDATE {c}");
        }
        // Joined, where a NULL of the one finds the NULLs of the other. A
        // LEFT JOINed table is not narrowed by what WHERE asks of it.
        for from in ["{} l JOIN {} r ON r.q <=> l.n - 0.5", "{} l LEFT JOIN {} r ON r.q <=> l.u AND r.i <=> l.i", "{} l LEFT JOIN {} r ON r.q = l.id WHERE r.q <=> NULL AND l.i < 9", "{} l LEFT JOIN {} r ON r.id = l.id + 300 AND r.i <=> 7 WHERE r.i <=> NULL", "{} l LEFT JOIN ({} r JOIN p s ON s.id <=> r.id) ON r.t <=> l.t AND r.q <=> l.q",
            "{} l LEFT JOIN {} r ON r.q = l.id WHERE r.q IS NULL AND l.i < 9", "{} l LEFT JOIN {} r ON r.q = l.id AND r.i IS NULL", "{} l LEFT JOIN {} r ON r.i = l.i AND r.q IS NULL WHERE r.i IS NULL", "{} l JOIN {} r ON r.i = l.q AND r.q IS NULL"] {
            let ask = |t: &str| q(&db, &format!("SELECT l.id, r.id FROM {} ORDER BY 1, 2", from.replace("{}", t)));
            assert_eq!(ask("k"), ask("p"), "{from}");
        }
        for c in ["q <=> NULL AND i <=> 8", "t <=> 'a7'", "i <=> NULL"] {
            for t in ["k", "p"] {
                run(&db, &format!("DELETE FROM {t} WHERE {c} ORDER BY ABS(CAST(u AS SIGNED) - 9), id LIMIT 3")).unwrap();
            }
            assert_eq!(q(&db, "SELECT * FROM k ORDER BY id"), q(&db, "SELECT * FROM p ORDER BY id"), "DELETE {c}");
        }
    }

    /// Between keys that serve as many conditions the one that finds fewer
    /// rows is read, whichever is defined first: alone, in the order of a key
    /// and joined. NULLs that most rows have take no key.
    #[test]
    fn the_key_that_finds_fewer_rows() {
        let db = Mem::default();
        let cols = "id INT PRIMARY KEY, del INT, f INT NOT NULL, a INT, few INT, g INT, c INT, z INT DEFAULT 0";
        run(&db, &format!("CREATE TABLE k ({cols}, KEY kdel (del), KEY kf (f), KEY ka (a), KEY kfew (few), KEY kg (g, c), KEY kc (c))")).unwrap();
        run(&db, &format!("CREATE TABLE p ({cols})")).unwrap();
        for t in ["k", "p"] {
            let rows: Vec<String> = (1..=2000).map(|r| format!("({r}, {}, {}, {}, {}, {}, {}, 0)", if r % 50 == 0 { "1" } else { "NULL" }, i32::from(r % 40 == 0), r * 7 % 400, if r % 100 == 0 { "NULL" } else { "5" }, if r % 3 == 0 { "NULL" } else { "2" }, r * 13 % 2003)).collect();
            run(&db, &format!("INSERT INTO {t} VALUES {}", rows.join(", "))).unwrap();
        }
        let cat = Catalog::load(&db).unwrap();
        let ask = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let c = Costing(&db, 0.into(), 0.into());
            let rows = select(&sel, &cat, &c, &mut Ctx::default(), &sess()).unwrap().rows;
            (format!("{rows:?}"), c.2.get())
        };
        for (sql, most) in [
            ("* FROM k WHERE a = 77 AND del <=> NULL ORDER BY id LIMIT 3", 20), ("* FROM k WHERE a = 77 AND del IS NULL ORDER BY id LIMIT 3", 20), ("* FROM k WHERE a = 77 AND f = 0 ORDER BY id LIMIT 3", 20),
            ("* FROM k WHERE f = 0 AND a = 77 ORDER BY c LIMIT 3", 20), ("* FROM k WHERE a = 77 AND del IS NULL ORDER BY c DESC LIMIT 3", 20),
            ("* FROM k WHERE del IS NULL ORDER BY id LIMIT 10", 60), ("* FROM k WHERE del IS NULL AND z = 0 ORDER BY id LIMIT 10", 60), ("* FROM k WHERE g IS NULL ORDER BY c LIMIT 10", 60), ("* FROM k WHERE few IS NULL ORDER BY id LIMIT 4", 30),
            ("SUM(z) FROM k WHERE del IS NULL", 2100), ("SUM(z) FROM k WHERE few IS NULL", 60), ("SUM(z) FROM k WHERE few IS NULL OR a = 5", 60), ("SUM(z) FROM k WHERE (a = 5 AND del IS NULL) OR (a = 6 AND del IS NULL)", 60),
            ("COUNT(*), SUM(y.id) FROM p x JOIN k y ON y.a = x.a AND y.f = 0 WHERE x.id < 8", 2300), ("COUNT(*), SUM(y.id) FROM p x JOIN k y ON y.a = x.a AND y.del <=> NULL WHERE x.id < 8", 2300),
            ("COUNT(*), SUM(y.id) FROM p x LEFT JOIN k y ON y.a = x.a AND y.del IS NULL WHERE x.id < 8", 2300), ("COUNT(*), SUM(y.id) FROM p x LEFT JOIN k y ON y.a = x.a AND y.f = 0 WHERE x.id < 8", 2300),
            ("* FROM k WHERE a = 77 AND del <=> NULL ORDER BY c DESC LIMIT 3", 20), ("* FROM k WHERE del <=> NULL ORDER BY id LIMIT 10", 60), ("SUM(z) FROM k WHERE few <=> NULL", 60), ("SUM(z) FROM k WHERE del <=> NULL", 2100), ("SUM(z) FROM k WHERE (a = 5 AND del <=> NULL) OR (a = 6 AND del <=> NULL)", 60), ("COUNT(*), SUM(y.id) FROM p x LEFT JOIN k y ON y.a = x.a AND y.del <=> NULL WHERE x.id < 8", 2300),
            ("COUNT(*), SUM(y.id) FROM p x JOIN k y ON y.a = x.a AND y.f = 0", 9999),
        ] {
            let (rows, n) = ask(&format!("SELECT {sql}"));
            assert_eq!(rows, ask(&format!("SELECT {}", sql.replace("FROM k", "FROM p").replace("JOIN k", "JOIN p"))).0, "{sql}");
            assert!(n <= most, "{sql}: {n} entries read");
        }
    }

    /// The store counts whole blocks: what it says of keys that find the same
    /// rows differs by chance, and must not take the one without the order.
    #[test]
    fn of_keys_that_find_the_same_rows_the_one_in_order() {
        /// A block begins at every 70th record: of one value there are one or two.
        /// Counts the records read, and one for each look.
        struct Blocks<'a>(&'a Mem, std::cell::Cell<usize>);
        impl Reader for Blocks<'_> {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
                self.1.set(self.1.get() + 1);
                self.0.get(k)
            }
            fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                let rows = self.0.scan(s, e, limit);
                self.1.set(self.1.get() + 1 + rows.len());
                rows
            }
            fn scan_rev(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                let rows = self.0.scan_rev(s, e, limit);
                self.1.set(self.1.get() + 1 + rows.len());
                rows
            }
            fn about(&self, s: &[u8], e: &[u8]) -> Option<u64> {
                Some(self.0.0.borrow().keys().enumerate().filter(|(i, k)| i % 70 == 0 && k.as_slice() >= s && k.as_slice() < e).count() as u64 * 1200)
            }
        }
        for keys in ["KEY ad (a, d), KEY ar (a, r), KEY a1 (a)", "KEY a1 (a), KEY ar (a, r), KEY ad (a, d)", "KEY ar (a, r), KEY a1 (a), KEY ad (a, d)"] {
            let db = Mem::default();
            run(&db, &format!("CREATE TABLE k (id INT PRIMARY KEY, a INT, r INT, d INT, {keys})")).unwrap();
            let rows: Vec<String> = (1..=3000).map(|i| format!("({i}, {}, {}, {})", i % 31, i * 7 % 1000, i * 11 % 3001)).collect();
            run(&db, &format!("INSERT INTO k VALUES {}", rows.join(", "))).unwrap();
            let cat = Catalog::load(&db).unwrap();
            for a in 0..31 {
                let best = (1..=3000).filter(|i| i % 31 == a).map(|i| i * 11 % 3001).max().unwrap();
                for (sql, first) in [
                    (format!("SELECT d FROM k WHERE a = {a} ORDER BY d DESC LIMIT 1"), true), (format!("SELECT d, r FROM k WHERE a <=> {a} ORDER BY d DESC LIMIT 1"), true),
                    (format!("SELECT MAX(d) FROM k WHERE a = {a}"), keys.starts_with("KEY ad")), (format!("SELECT id FROM k WHERE a = {a} ORDER BY id LIMIT 2"), true),
                ] {
                    let Stmt::Select(sel) = crate::parse_script(&sql).unwrap().remove(0).stmt else { panic!() };
                    let c = Blocks(&db, 0.into());
                    let got = select(&sel, &cat, &c, &mut Ctx::default(), &sess()).unwrap().rows;
                    if sql.contains("d DESC") || sql.contains("MAX") {
                        assert_eq!(got[0][0].to_text().as_deref(), Some(&*best.to_string()), "{keys}: {sql}");
                    }
                    assert!(!first || c.1.get() <= 12, "{keys}: {sql}: {} records read", c.1.get());
                }
            }
        }
        // Of keys that serve fewer of the conditions too, none wins by chance.
        for (keys, sql, most) in [
            ("KEY ac (a, c), KEY abd (a, b, d)", "SELECT MAX(d) FROM k WHERE a = {} AND b = 0", 20), ("KEY abd (a, b, d), KEY ac (a, c)", "SELECT d FROM k WHERE a = {} AND b = 0 ORDER BY d DESC LIMIT 1", 20),
            ("KEY ad (a, d), KEY a1 (a)", "SELECT MAX(d) FROM k WHERE a = {} AND d < 2900", 20), ("KEY a1 (a), KEY ad (a, d)", "SELECT MAX(d) FROM k WHERE a = {} AND d < 2900", 20),
            ("KEY ac (a, c), KEY a1 (a)", "SELECT id FROM k WHERE a = {} AND id > 500 ORDER BY id LIMIT 2", 20), ("KEY a1 (a), KEY ac (a, c)", "SELECT id FROM k WHERE a = {} AND id > 500 ORDER BY id LIMIT 2", 20),
            // But one that is read in one piece, not in hundreds, can.
            ("KEY ca (c, a), KEY a1 (a)", "SELECT id FROM k WHERE a = {} AND c IN (MANY)", 400),
        ] {
            let db = Mem::default();
            run(&db, &format!("CREATE TABLE k (id INT PRIMARY KEY, a INT, b INT, c INT, d INT, {keys})")).unwrap();
            let rows: Vec<String> = (1..=3000).map(|i| format!("({i}, {}, {}, {}, {})", i % 31, i / 31 % 2, i * 7 % 1000, i * 11 % 3001)).collect();
            run(&db, &format!("INSERT INTO k VALUES {}", rows.join(", "))).unwrap();
            let cat = Catalog::load(&db).unwrap();
            let many = (0..600).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
            let worst = (0..31).map(|a| {
                let Stmt::Select(sel) = crate::parse_script(&sql.replace("{}", &a.to_string()).replace("MANY", &many)).unwrap().remove(0).stmt else { panic!() };
                let c = Blocks(&db, 0.into());
                select(&sel, &cat, &c, &mut Ctx::default(), &sess()).unwrap();
                c.1.get()
            }).collect::<Vec<_>>();
            let good = |n: &usize| *n <= most;
            assert!(if sql.contains("MANY") { worst.iter().any(good) } else { worst.iter().all(good) }, "{keys}: {sql}: records read {worst:?}");
        }
    }

    /// UPDATE and DELETE ... ORDER BY a key LIMIT n walk the key and stop:
    /// what they read is what they lock. The rows are those of a table
    /// without keys.
    #[test]
    fn writes_walk_a_key_until_the_limit() {
        let db = Mem::default();
        let cols = "id INT PRIMARY KEY, done INT, state INT, at INT, z INT DEFAULT 0";
        run(&db, &format!("CREATE TABLE k ({cols}, KEY kd (done), KEY ks (state, at DESC), KEY ka (at))")).unwrap();
        run(&db, &format!("CREATE TABLE p ({cols})")).unwrap();
        for t in ["k", "p"] {
            let rows: Vec<String> = (1..=1000).map(|r| format!("({r}, {}, {}, {}, 0)", if r % 3 == 0 { "1" } else { "NULL" }, r % 4, r * 7 % 1009)).collect();
            run(&db, &format!("INSERT INTO {t} VALUES {}", rows.join(", "))).unwrap();
        }
        for (rest, most) in [
            ("ORDER BY id LIMIT 1", 9), ("ORDER BY id DESC LIMIT 5", 30), ("WHERE done <=> NULL ORDER BY id LIMIT 5", 60), ("WHERE done IS NULL ORDER BY id LIMIT 5", 60), ("WHERE z < 9 ORDER BY id LIMIT 3", 60),
            ("WHERE state = 2 ORDER BY at LIMIT 3", 30), ("WHERE state = 2 ORDER BY at DESC LIMIT 3", 30), ("WHERE at < 500 ORDER BY at LIMIT 7", 40), ("WHERE at > 20 AND state = 1 ORDER BY at, id DESC LIMIT 7", 60), ("WHERE id > 990 ORDER BY id LIMIT 50", 30),
            ("ORDER BY at LIMIT 4", 30), ("WHERE id = 77 ORDER BY id LIMIT 1", 3), ("WHERE z < 9 ORDER BY at + 1 LIMIT 3", 9999), ("ORDER BY id LIMIT 0", 9), ("WHERE id IN (5, 9, 700) ORDER BY id DESC LIMIT 2", 20),
        ] {
            for verb in ["UPDATE {} SET z = z + 1, done = 1", "DELETE FROM {}"] {
                let n = {
                    let (c, sql) = (Costing(&db, 0.into(), 0.into()), format!("{} {rest}", verb.replace("{}", "k")));
                    let cat = Catalog::load(&db).unwrap();
                    let mut ctx = Ctx::default();
                    match crate::parse_script(&sql).unwrap().remove(0).stmt {
                        Stmt::Update(u) => drop(matching(&u.table, policy::Use::Update, &u.filter, &u.order_by, u.limit, &cat, &c, &mut ctx, &sess()).unwrap()),
                        Stmt::Delete(d) => drop(matching(&d.table, policy::Use::Delete, &d.filter, &d.order_by, d.limit, &cat, &c, &mut ctx, &sess()).unwrap()),
                        _ => panic!(),
                    }
                    c.2.get()
                };
                assert!(n <= most, "{verb} {rest}: {n} entries read");
                for t in ["k", "p"] {
                    run(&db, &format!("{} {rest}", verb.replace("{}", t))).unwrap();
                }
                assert_eq!(q(&db, "SELECT * FROM k ORDER BY id"), q(&db, "SELECT * FROM p ORDER BY id"), "{verb} {rest}");
            }
        }
    }

    /// One known end is enough to rule a value out, NOT or not, tested on the
    /// stored row or evaluated.
    #[test]
    fn one_known_end_of_a_between_rules_a_value_out() {
        let db = setup();
        run(&db, "CREATE TABLE ends (id INT PRIMARY KEY, a INT, b INT, d DATE, s VARCHAR(9), n DECIMAL(5,2), z INT)").unwrap();
        run(&db, "INSERT INTO ends VALUES (1,5,2,'2024-01-05','m',5.5,NULL),(2,-5,3,'2024-01-01','a',-5.5,NULL),(3,NULL,4,NULL,NULL,NULL,NULL),(4,50,60,'2024-02-01','z',50.5,NULL)").unwrap();
        for (c, want) in [
            ("0 NOT BETWEEN a AND NULL", "1, 4"), ("NOT 0 BETWEEN a AND z", "1, 4"), ("b NOT BETWEEN a AND NULL", "1"),
            ("a NOT BETWEEN NULL AND b", "1"), ("a NOT BETWEEN NULL AND 5", "4"), ("a NOT BETWEEN z AND 5", "4"), ("a NOT BETWEEN 5 AND NULL", "2"),
            ("d NOT BETWEEN '2024-01-05' AND NULL", "2"), ("d NOT BETWEEN NULL AND '2024-01-05'", "4"), ("s NOT BETWEEN 'm' AND NULL", "2"),
            ("n NOT BETWEEN NULL AND 5.5", "4"), ("NOT (a BETWEEN 5 AND z)", "2"),
            ("a BETWEEN NULL AND 5", ""), ("a NOT BETWEEN NULL AND NULL", ""), ("(a BETWEEN NULL AND 5) = 0", "4"),
        ] {
            let got: Vec<String> = q(&db, &format!("SELECT id FROM ends WHERE {c} ORDER BY id")).concat();
            assert_eq!(got.join(", "), want, "{c}");
        }
        run(&db, "DELETE FROM ends WHERE 0 NOT BETWEEN a AND NULL").unwrap();
        assert_eq!(q(&db, "SELECT id FROM ends ORDER BY id").concat(), ["2", "3"]);
    }

    #[test]
    fn all_in_an_aggregate_is_the_aggregate() {
        let db = setup();
        run(&db, "CREATE TABLE al (id INT PRIMARY KEY, a INT)").unwrap();
        run(&db, "INSERT INTO al VALUES (1,5),(2,5),(3,7),(4,NULL)").unwrap();
        assert_eq!(q(&db, "SELECT SUM(ALL a), COUNT(ALL a), MIN(ALL a), MAX(ALL (a)), BIT_XOR(ALL a), COUNT(ALL *), SUM(DISTINCT ALL a), SUM(ALL - a) FROM al"), [["17", "3", "5", "7", "7", "4", "12", "-17"]]);
        assert_eq!(q(&db, "SELECT a FROM al GROUP BY a HAVING SUM(ALL a) > 7"), [["5"]]);
        for bad in ["SUM(ALL)", "SUM(ALL DISTINCT a)", "COUNT(ALL a, id)", "ABS(ALL a)", "GROUP_CONCAT(ALL a)"] {
            assert!(run(&db, &format!("SELECT {bad} FROM al")).is_err(), "{bad}");
        }
    }

    /// Conditions tested on the stored row against `eval` of the same
    /// condition (`(c) IS TRUE` is not simple, so it is evaluated), for
    /// every kind of column and value, NULLs and collations included.
    #[test]
    fn the_shape_of_a_query_waits_for_nothing_and_ends_at_once() {
        let of = |q: &str| {
            let mut ctx = Ctx::new(0, 1);
            shape(&crate::parse_script(q).unwrap().remove(0).stmt, &Catalog::default(), &mut ctx, &Session::default())
        };
        // (SLEEP and BENCHMARK are refused where nothing may wait.)
        for (q, n) in [("SELECT SLEEP(1000), BENCHMARK(1e15, MD5('a'))", 2), ("WITH RECURSIVE n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n) SELECT i, i + 1, 'a' FROM n", 3), ("SELECT COUNT(*) FROM (SELECT 1 a UNION SELECT 2) x JOIN (SELECT 1 b UNION SELECT 2) y", 1)] {
            let r = of(q).unwrap_or_else(|e| panic!("{}: {}", q, e));
            assert_eq!(r.columns.len(), n, "{}", q);
        }
        assert!(of("SELECT nope").unwrap_err().contains("nope"));
        let Stmt::Select(sel) = crate::parse_script("SELECT a, b AS c, 1 + 2 FROM t").unwrap().remove(0).stmt else { panic!() };
        assert_eq!(titles(&sel).unwrap(), ["a", "c", "1 + 2"]);
        let Stmt::Select(sel) = crate::parse_script("SELECT a, t.* FROM t").unwrap().remove(0).stmt else { panic!() };
        assert_eq!(titles(&sel), None);
    }

    #[test]
    fn tests_on_stored_rows_decide_as_eval_does() {
        let db = Mem::default();
        run(&db, "CREATE TABLE k (id INT PRIMARY KEY, i INT, u BIGINT UNSIGNED, d DECIMAL(8,3), f DOUBLE, t VARCHAR(20), b VARCHAR(20) COLLATE utf8mb4_bin, a DATETIME, x VARBINARY(8), z INT)").unwrap();
        let cols: [(&str, &[&str]); 8] = [
            ("i", &["-3", "0", "7", "2147483647", "NULL"]),
            ("u", &["0", "7", "18446744073709551615", "NULL"]),
            ("d", &["-1.500", "0", "7", "7.001", "NULL"]),
            ("f", &["-0.5", "0", "7", "7.5", "1e20", "NULL"]),
            ("t", &["''", "'abc'", "'ABC  '", "'Äbc'", "'7'", "' 7x'", "'zz'", "NULL"]),
            ("b", &["''", "'abc'", "'ABC'", "'abc '", "'Äbc'", "NULL"]),
            ("a", &["'2026-10-01 00:00:00'", "'2026-10-01 12:30:00'", "'2025-01-01 00:00:00'", "NULL"]),
            ("x", &["'abc'", "'ABC'", "'7'", "NULL"]),
        ];
        for id in 0..120usize {
            let vals: Vec<&str> = cols.iter().enumerate().map(|(c, (_, v))| v[(id * (c + 3) + id / 7) % v.len()]).collect();
            run(&db, &format!("INSERT INTO k (id, i, u, d, f, t, b, a, x) VALUES ({}, {})", id, vals.join(", "))).unwrap();
        }
        let values = ["-3", "0", "7", "7.0", "7.5", "7.001", "1e20", "18446744073709551615", "''", "'abc'", "'ABC '", "'äBC'", "'7'", "'2026-10-01'", "'2026-10-01 12:30:00'", "NULL", "TRUE", "- 1.5"];
        let mut n = 0;
        let mut check = |c: String| {
            let got = |w: &str| q(&db, &format!("SELECT id FROM k WHERE {} ORDER BY id", w));
            assert_eq!(got(&c), got(&format!("({}) IS TRUE", c)), "{}", c);
            n += 1;
        };
        for col in ["i", "u", "d", "f", "t", "b", "a", "x", "z"] {
            for v in values {
                // (A date against a text that is none is an error.)
                let ops = if col == "a" && v.starts_with('\'') && !v.contains("2026") { &[][..] } else { &["=", "<>", "<", "<=", ">", ">="][..] };
                for op in ops {
                    check(format!("{} {} {}", col, op, v));
                    check(format!("{} {} {}", v, op, col));
                }
                for not in ["", "NOT "] {
                    check(format!("{} {}IN (7, {})", col, not, v));
                    check(format!("{} {}BETWEEN {} AND 'b'", col, not, v));
                    check(format!("{} {}BETWEEN -1 AND {}", col, not, v));
                }
            }
            check(format!("{} IS NULL", col));
            check(format!("{} IS NOT NULL", col));
            check(format!("z IS NULL AND {} IS NOT NULL AND id > 20 AND {} <> 7", col, col));
        }
        assert!(n > 2000);
        // Only what is read is decoded, and everything that is read is.
        assert_eq!(q(&db, "SELECT COUNT(*), SUM(k.i), MAX(t) FROM k WHERE u = 7 AND id < 50"), q(&db, "SELECT COUNT(*), SUM(k.i), MAX(t) FROM k WHERE (u = 7 AND id < 50) IS TRUE"));
        assert_eq!(q(&db, "SELECT o.id FROM k o WHERE o.i = 7 AND EXISTS (SELECT 1 FROM k WHERE id = o.id AND t = o.t) ORDER BY o.id"), q(&db, "SELECT id FROM k WHERE i = 7 AND t IS NOT NULL ORDER BY id"));
        assert_eq!(q(&db, "SELECT i AS m, COUNT(*) FROM k GROUP BY m HAVING m > 0 AND MAX(f) > 1 ORDER BY m").len(), 2);
        let try_q = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess()).map(|r| r.rows.len())
        };
        // Names are checked before rows: LIMIT 0 and empty tables hide none.
        run(&db, "CREATE TABLE none (id INT PRIMARY KEY)").unwrap();
        for sql in ["SELECT id FROM none WHERE bad = 1", "SELECT id FROM k WHERE bad = 1 LIMIT 0", "SELECT id FROM k ORDER BY bad LIMIT 0", "SELECT id FROM k GROUP BY bad LIMIT 0", "SELECT id FROM none HAVING bad = 1",
            "SELECT id FROM k WHERE EXISTS (SELECT bad FROM k) LIMIT 0", "SELECT id FROM k WHERE id = 1 AND k.bad = 1", "SELECT k.id FROM k JOIN none n ON n.bad = k.id"] {
            let r = try_q(sql);
            assert!(r.as_ref().is_err_and(|e| e.contains("Unknown column")), "{}: {:?}", sql, r);
        }
        for sql in ["SELECT id FROM k ORDER BY SLEEP(id) LIMIT 0", "SELECT id FROM k WHERE EXISTS (SELECT 1 FROM missing) LIMIT 0"] {
            assert!(try_q(sql).is_err(), "{}", sql);
        }
    }

    /// ORDER BY ... LIMIT read from a key must give what reading and sorting
    /// every row gives. The plain answer is the same query without LIMIT
    /// (never read in order), cut afterwards; every ORDER BY ends in the
    /// primary key so ties cannot differ.
    #[test]
    fn ordered_limits_match_sorting_everything() {
        let db = Mem::default();
        run(&db, "CREATE TABLE r (id INT PRIMARY KEY, dev VARCHAR(8) COLLATE utf8mb4_0900_ai_ci, n INT, at DATETIME, d DECIMAL(6,2), tag VARCHAR(8) COLLATE utf8mb4_unicode_ci, KEY a(dev, at), KEY b(tag, n), KEY c(n), KEY e(at), KEY f(d DESC, n), UNIQUE KEY u(n, id))").unwrap();
        let mut x = 11u64;
        for i in 0..600i64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = |n: u64| (x >> 33) % n;
            let null = |c: bool, s: String| if c { "NULL".to_string() } else { s };
            let dev = ["'a'", "'A'", "'b'", "'b '", "'c'"][r(5) as usize];
            run(&db, &format!(
                "INSERT INTO r VALUES ({}, {}, {}, {}, {}, {})",
                i - 300, dev, null(r(11) == 0, (r(40) as i64 - 20).to_string()), null(r(13) == 0, format!("'2026-0{}-1{} 0{}:00:00'", 1 + r(3), r(10), r(7))),
                null(r(17) == 0, format!("{}.{:02}", r(30) as i64 - 15, r(100))), ["'x'", "'X '", "'y'"][r(3) as usize]
            )).unwrap();
        }
        let wheres = ["", "WHERE dev = 'a'", "WHERE dev = 'b'", "WHERE dev = 'c' AND n > 3", "WHERE tag = 'x'", "WHERE tag = 'y' AND n BETWEEN -5 AND 9", "WHERE n = 4", "WHERE n IN (1, 2, 7)", "WHERE id > 17", "WHERE id < 40 AND id >= -100 AND n <> 3",
            "WHERE at >= '2026-02-11'", "WHERE dev = 'a' AND at < '2026-02-15 03:00:00'", "WHERE dev = 'zz'", "WHERE n > 5 AND n <= 9.5", "WHERE d < 3.10", "WHERE id = 5", "WHERE n IS NULL", "WHERE at IS NOT NULL AND n = 2"];
        let orders = ["id", "id DESC", "at, id", "at DESC, id DESC", "at DESC, id", "n, id", "n DESC, id DESC", "d DESC, n, id", "d, n DESC, id DESC", "d, id", "dev, at, id", "dev DESC, id", "tag, n, id", "n, at, id", "2 DESC, id DESC"];
        for w in wheres {
            for o in orders {
                let all = q(&db, &format!("SELECT id, n, dev, at FROM r {} ORDER BY {}", w, o));
                for (limit, offset) in [(1, 0), (5, 0), (5, 7), (50, 3), (2000, 0), (0, 0)] {
                    let want: Vec<_> = all.iter().skip(offset).take(limit).cloned().collect();
                    let sql = format!("SELECT id, n, dev, at FROM r {} ORDER BY {} LIMIT {} OFFSET {}", w, o, limit, offset);
                    assert_eq!(q(&db, &sql), want, "{}", sql);
                }
            }
        }
        // A sort for a LIMIT holds no more than it needs.
        run(&db, "CREATE TABLE big (id INT PRIMARY KEY, name VARCHAR(20), v LONGTEXT)").unwrap();
        for i in 0..80 {
            run(&db, &format!("INSERT INTO big VALUES ({}, 'n{:03}', REPEAT('x', 4000))", i, (i * 37) % 80)).unwrap();
        }
        assert_eq!(q(&db, "SELECT id, LENGTH(v), v FROM big ORDER BY name DESC LIMIT 2").into_iter().map(|r| r[..2].join(" ")).collect::<Vec<_>>(), vec!["67 4000", "54 4000"]);
        // And it does stop: about LIMIT entries and their rows, not every match.
        for (sql, most) in [
            ("SELECT * FROM r ORDER BY id DESC LIMIT 5", 5), ("SELECT * FROM r WHERE dev = 'a' ORDER BY at DESC, id DESC LIMIT 5", 10), ("SELECT * FROM r WHERE tag = 'y' ORDER BY n LIMIT 5", 10),
            ("SELECT * FROM r ORDER BY at DESC LIMIT 5", 10), ("SELECT id AS k FROM r ORDER BY k DESC LIMIT 5", 5), ("SELECT * FROM r WHERE n = 4 ORDER BY n, id DESC LIMIT 2", 4),
        ] {
            let got = reads(&db, sql);
            assert!(got <= most + 2, "{}: {} reads", sql, got);
        }
        assert!(reads(&db, "SELECT * FROM r WHERE tag = 'y' ORDER BY dev LIMIT 5") > 50, "text order is sorted, not read");
        for sql in ["SELECT id FROM r ORDER BY id DESC LIMIT 0 OFFSET 2", "SELECT id FROM r LIMIT 0", "SELECT n, COUNT(*) FROM r GROUP BY n LIMIT 0", "SELECT COUNT(*) FROM r LIMIT 0"] {
            assert_eq!((reads(&db, sql), q(&db, sql).len()), (0, 0), "{}", sql);
        }
    }

    /// Review finding (36f73b5): index reads must return what a full scan
    /// returns, for every text collation, trailing spaces, DESC and prefixes.
    #[test]
    fn text_indexes_agree_with_full_scans() {
        let db = Mem::default();
        for (name, col, key) in [
            ("ci", "VARCHAR(30)", "KEY iv (v)"),
            ("cid", "VARCHAR(30)", "KEY iv (v DESC)"),
            ("cip", "VARCHAR(30)", "KEY iv (v(2))"),
            ("pad", "VARCHAR(30) COLLATE utf8mb4_general_ci", "KEY iv (v)"),
            ("bin", "VARCHAR(30) COLLATE utf8mb4_bin", "KEY iv (v)"),
            ("uq", "VARCHAR(30)", "UNIQUE KEY iv (v, id)"),
        ] {
            // Each table, and a twin of the same collation with no usable
            // index: the twin's full scan is the reference.
            for (t, k) in [(name.to_string(), key), (format!("{}_full", name), "KEY other (id)")] {
                run(&db, &format!("CREATE TABLE app.{} (id INT NOT NULL, v {}, PRIMARY KEY (id), {})", t, col, k)).unwrap();
                run(&db, &format!("INSERT INTO {} VALUES (1,'A'),(2,'a'),(3,'á'),(4,'A '),(5,'a  '),(6,'ab'),(7,'a b'),(8,'b'),(9,NULL),(10,'a\\tb'),(11,'')", t)).unwrap();
            }
        }
        let wheres = [
            "v = 'A'", "v = 'a '", "v = 'á  '", "v IN ('a', 'b')", "v IN ('A ', 'zz')", "v = ''", "v = 'ab'", "v = 'a b'",
            "v > 'a'", "v >= 'a'", "v < 'b'", "v <= 'a'", "v BETWEEN 'a' AND 'ab'", "v > 'a ' AND v < 'b'", "v = 'a' AND id > 2", "v IS NULL",
        ];
        for w in wheres {
            for t in ["ci", "cid", "cip", "pad", "bin", "uq"] {
                let want = q(&db, &format!("SELECT id FROM {}_full WHERE {} ORDER BY id", t, w));
                assert_eq!(q(&db, &format!("SELECT id FROM {} WHERE {} ORDER BY id", t, w)), want, "{} on {}", w, t);
            }
        }
        // And the collations really differ: utf8mb4_bin is exact but padded
        // (MySQL: 'A ' = 'A'), padded folded also takes a and á, no-pad
        // folded (0900) leaves out the ones with trailing spaces.
        assert_eq!(q(&db, "SELECT id FROM bin_full WHERE v = 'A' ORDER BY id"), vec![vec!["1"], vec!["4"]]);
        assert_eq!(q(&db, "SELECT id FROM pad_full WHERE v = 'A' ORDER BY id"), vec![vec!["1"], vec!["2"], vec!["3"], vec!["4"], vec!["5"]]);
        assert_eq!(q(&db, "SELECT id FROM ci_full WHERE v = 'A' ORDER BY id"), vec![vec!["1"], vec!["2"], vec!["3"]]);
        // Still narrowed where the key allows it.
        for i in 0..300 {
            run(&db, &format!("INSERT INTO ci VALUES ({}, 'k{}')", 100 + i, i)).unwrap();
        }
        assert!(reads(&db, "SELECT id FROM ci WHERE v = 'k7'") < 10);
    }

    #[test]
    fn insert_on_duplicate_key_update() {
        let db = setup();
        // New row: inserted. Colliding on the unique email: updated.
        let o = run(&db, "INSERT INTO users (email, name, age) VALUES ('e@x', 'Eve', 20) ON DUPLICATE KEY UPDATE name = VALUES(name)").unwrap();
        assert_eq!((o.affected, o.last_insert_id), (1, 5));
        let o = run(&db, "INSERT INTO users (email, name, age) VALUES ('A@X', 'Annie', 99) ON DUPLICATE KEY UPDATE name = VALUES(name), age = age + 1").unwrap();
        assert_eq!((o.affected, o.last_insert_id, o.insert_id), (2, 0, 1), "updated: 2 affected, the row's id for the packet alone");
        assert_eq!(q(&db, "SELECT name, age, email FROM users WHERE id = 1"), vec![vec!["Annie", "31", "a@x"]]);
        // Same values again: matched, nothing changed.
        let o = run(&db, "INSERT INTO users (id, email, name) VALUES (1, 'a@x', 'Annie') ON DUPLICATE KEY UPDATE name = VALUES(name)").unwrap();
        assert_eq!((o.affected, o.matched), (0, 1));
        // By primary key, and assignments see earlier ones.
        run(&db, "INSERT INTO users (id, email) VALUES (2, 'zz@x') ON DUPLICATE KEY UPDATE age = 50, name = CONCAT(name, age)").unwrap();
        assert_eq!(q(&db, "SELECT name, age, email FROM users WHERE id = 2"), vec![vec!["Bob50", "50", "b@x"]]);
        // An update that collides with another row's unique key is refused.
        assert!(run(&db, "INSERT INTO users (id, email) VALUES (2, 'q@x') ON DUPLICATE KEY UPDATE email = 'c@x'").unwrap_err().contains("Duplicate"));
        // Several rows, some new, some not, one statement.
        let o = run(&db, "INSERT INTO users (email, age) VALUES ('f@x', 1), ('b@x', 2), ('f@x', 3) ON DUPLICATE KEY UPDATE age = VALUES(age)").unwrap();
        assert_eq!(o.affected, 1 + 2 + 2);
        assert_eq!(q(&db, "SELECT age FROM users WHERE email IN ('f@x', 'b@x') ORDER BY id"), vec![vec!["2"], vec!["3"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM users WHERE age = 2"), vec![vec!["1"]], "index entries follow");
    }

    fn run_as(db: &Mem, sql: &str, s: &Session) -> Result<Outcome, String> {
        let stmt = crate::parse_script(sql).map_err(|e| e.to_string())?.remove(0).stmt;
        let cat = Catalog::load(db)?;
        let mut ctx = Ctx { now: "2026-01-01 00:00:00".into(), rng: 1, ..Ctx::default() };
        let (b, o) = execute(&stmt, sql, &cat, db, &mut ctx, s)?;
        for (k, v) in b.changes {
            match v {
                Some(v) => db.0.borrow_mut().insert(k, v),
                None => db.0.borrow_mut().remove(&k),
            };
        }
        Ok(o)
    }

    /// Review of 1104ecb (and the open item in docs/10): comparisons follow
    /// the column's collation, not always folded.
    #[test]
    fn comparisons_follow_the_column_collation() {
        let db = Mem::default();
        run(&db, "CREATE TABLE app.acc (u VARCHAR(20) COLLATE utf8mb4_bin NOT NULL, h VARCHAR(20) COLLATE utf8mb4_bin NOT NULL, pw VARCHAR(10), PRIMARY KEY (u, h))").unwrap();
        run(&db, "INSERT INTO acc VALUES ('Alice', '%', 'one'), ('alice', '%', 'two')").unwrap();
        assert_eq!(q(&db, "SELECT pw FROM acc WHERE u = 'Alice' AND h = '%'"), vec![vec!["one"]]);
        assert_eq!(q(&db, "SELECT pw FROM acc WHERE 'alice' = u"), vec![vec!["two"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM acc WHERE u IN ('ALICE', 'alice')"), vec![vec!["1"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM acc WHERE u BETWEEN 'a' AND 'z'"), vec![vec!["1"]], "code point order: 'Alice' < 'a'");
        let o = run(&db, "UPDATE acc SET pw = 'new' WHERE u = 'Alice' AND h = '%'").unwrap();
        assert_eq!(o.matched, 1);
        run(&db, "DELETE FROM acc WHERE u = 'Alice'").unwrap();
        assert_eq!(q(&db, "SELECT u, pw FROM acc"), vec![vec!["alice", "two"]]);
        // Folded, padded (unicode_ci) vs folded, no pad (0900_ai_ci).
        run(&db, "CREATE TABLE app.ci (id INT PRIMARY KEY, a VARCHAR(10) COLLATE utf8mb4_unicode_ci, b VARCHAR(10) COLLATE utf8mb4_0900_ai_ci)").unwrap();
        run(&db, "INSERT INTO ci VALUES (1, 'Abc', 'Abc'), (2, 'abc ', 'abc ')").unwrap();
        assert_eq!(q(&db, "SELECT COUNT(*) FROM ci WHERE a = 'ABC'"), vec![vec!["2"]], "padded: trailing space ignored");
        assert_eq!(q(&db, "SELECT COUNT(*) FROM ci WHERE b = 'ABC'"), vec![vec!["1"]], "no pad: 'abc ' differs");
        // A binary collation decides over another, both ways round; two others
        // are refused (both measured on MySQL 8.0).
        run(&db, "CREATE TABLE app.bt (id INT PRIMARY KEY, v VARCHAR(20) COLLATE utf8mb4_bin, KEY(v))").unwrap();
        run(&db, "CREATE TABLE app.ft (id INT PRIMARY KEY, v VARCHAR(20) COLLATE utf8mb4_0900_ai_ci, KEY(v))").unwrap();
        run(&db, "INSERT INTO bt VALUES (1, 'A')").unwrap();
        run(&db, "INSERT INTO ft VALUES (1, 'a'), (2, 'A')").unwrap();
        for (on, ids) in [("bt.v = ft.v", "2"), ("ft.v = bt.v", "2"), ("bt.v <=> ft.v", "2"), ("ft.v IN (bt.v)", "2"), ("bt.v < ft.v", "1"), ("ft.v > bt.v", "1"), ("'a' BETWEEN bt.v AND ft.v", "1")] {
            for from in ["bt JOIN ft", "ft JOIN bt"] {
                assert_eq!(q(&db, &format!("SELECT ft.id FROM {} ON {}", from, on)), vec![vec![ids]], "{} {}", from, on);
            }
        }
        for on in ["a = b", "b = a", "b IN (a)", "a IN ('A', b)", "'a' BETWEEN a AND b", "'a' BETWEEN b AND a"] {
            assert!(q_err(&db, &format!("SELECT id FROM ci WHERE {}", on)).contains("Illegal mix of collations"), "{}", on);
        }
        assert_eq!(q(&db, "SELECT COUNT(*) FROM bt b1 JOIN bt b2 ON b1.v = b2.v"), vec![vec!["1"]]);
        // Joins through a key of the bytes: a unique one, one of two parts, and
        // VARBINARY (joins and binary keys came together from two branches).
        run(&db, "CREATE TABLE app.k1 (id INT PRIMARY KEY, v VARCHAR(9) COLLATE utf8mb4_bin, w VARBINARY(9), e ENUM('p','q'), UNIQUE KEY (v), KEY (w, id), KEY (e, id))").unwrap();
        run(&db, "INSERT INTO k1 VALUES (1,'a','a','p'), (2,'A','A','q'), (3,'b ','b ','p')").unwrap();
        for (on, n) in [("x.v = y.v", 3), ("x.w = y.w", 3), ("x.v = y.w", 3), ("x.e = y.e AND x.id = y.id", 3), ("x.v = UPPER(y.v)", 2), ("x.v = CONCAT(y.v, ' ')", 3), ("x.w = CONCAT(y.v, ' ')", 0)] {
            for left in ["JOIN", "LEFT JOIN"] {
                assert_eq!(q(&db, &format!("SELECT COUNT(x.id) FROM k1 y {} k1 x ON {}", left, on)), vec![vec![n.to_string()]], "{} {}", left, on);
            }
        }

        // ORDER BY, GROUP BY, DISTINCT, COUNT(DISTINCT) and LIKE follow the
        // column's collation too: binary is case-sensitive and orders by
        // code point (upper case first); case-insensitive folds.
        run(&db, "CREATE TABLE app.cb (id INT PRIMARY KEY, v VARCHAR(20) COLLATE utf8mb4_bin)").unwrap();
        run(&db, "CREATE TABLE app.cf (id INT PRIMARY KEY, v VARCHAR(20) COLLATE utf8mb4_0900_ai_ci)").unwrap();
        for t in ["cb", "cf"] {
            run(&db, &format!("INSERT INTO {} VALUES (1, 'b'), (2, 'A'), (3, 'a'), (4, 'B')", t)).unwrap();
        }
        let col = |rows: Vec<Vec<String>>| rows.into_iter().map(|r| r.join(":")).collect::<Vec<_>>().join(",");
        assert_eq!(col(q(&db, "SELECT v FROM cb ORDER BY v, id")), "A,B,a,b");
        assert_eq!(col(q(&db, "SELECT v FROM cf ORDER BY v, id")), "A,a,b,B");
        assert_eq!(col(q(&db, "SELECT v, COUNT(*) FROM cb GROUP BY v ORDER BY v")), "A:1,B:1,a:1,b:1");
        assert_eq!(col(q(&db, "SELECT COUNT(*) FROM cf GROUP BY v")), "2,2");
        assert_eq!(q(&db, "SELECT DISTINCT v FROM cb").len(), 4);
        assert_eq!(q(&db, "SELECT DISTINCT v FROM cf").len(), 2);
        assert_eq!(col(q(&db, "SELECT COUNT(DISTINCT v) FROM cb")), "4");
        assert_eq!(col(q(&db, "SELECT COUNT(DISTINCT v) FROM cf")), "2");
        assert_eq!(col(q(&db, "SELECT id FROM cb WHERE v LIKE 'a%' ORDER BY id")), "3");
        assert_eq!(col(q(&db, "SELECT id FROM cf WHERE v LIKE 'a%' ORDER BY id")), "2,3");
        // UPDATE ... ORDER BY ... LIMIT picks by the collation's order.
        run(&db, "UPDATE cb SET id = id + 10 ORDER BY v LIMIT 1").unwrap();
        assert_eq!(col(q(&db, "SELECT id FROM cb WHERE v = 'A'")), "12");
        // Keys are exact for big integers and cannot run into each other.
        run(&db, "CREATE TABLE app.bigs (id BIGINT PRIMARY KEY, d DECIMAL(10,2), f DOUBLE)").unwrap();
        run(&db, "INSERT INTO bigs VALUES (9007199254740992, 1.00, 1), (9007199254740993, 1.50, 1.5), (5, 0.10, 0.1)").unwrap();
        assert_eq!(col(q(&db, "SELECT COUNT(DISTINCT id) FROM bigs")), "3");
        assert_eq!(col(q(&db, "SELECT COUNT(*) FROM bigs WHERE id = 9007199254740993")), "1");
        assert_eq!(col(q(&db, "SELECT COUNT(*) FROM bigs WHERE id IN (9007199254740993)")), "1");
        assert_eq!(q(&db, "SELECT DISTINCT id FROM bigs").len(), 3);
        assert_eq!(col(q(&db, "SELECT COUNT(*) FROM bigs GROUP BY id")), "1,1,1");
        // 1.00 = 1, 1.50 = 1.5, 0.10 = 0.1 across DECIMAL and DOUBLE.
        assert_eq!(col(q(&db, "SELECT COUNT(*) FROM bigs WHERE d = f")), "3");
        assert_eq!(col(q(&db, "SELECT COUNT(DISTINCT d, f) FROM bigs")), "3");
        assert_eq!(number_key(&Value::Dec(100, 2)), number_key(&Value::Float(1.0)));
        assert_eq!(number_key(&Value::Dec(150, 2)), number_key(&Value::Float(1.5)));
        assert_eq!(number_key(&Value::Dec(10, 2)), number_key(&Value::Float(0.1)));
        assert_eq!(number_key(&Value::Dec(-5, 2)), "-0.05");
        assert_ne!(distinct_key_in(&[Value::Text("a".into()), Value::Text("b\u{0}Tc".into())], &[]), distinct_key_in(&[Value::Text("a\u{0}Tb".into()), Value::Text("c".into())], &[]));
        run(&db, "CREATE TABLE app.tup (id INT PRIMARY KEY, a VARCHAR(30) COLLATE utf8mb4_bin, b VARCHAR(30) COLLATE utf8mb4_bin)").unwrap();
        run(&db, "INSERT INTO tup VALUES (1, 'a', 'b\u{0}Tc'), (2, 'a\u{0}Tb', 'c')").unwrap();
        assert_eq!(q(&db, "SELECT DISTINCT a, b FROM tup").len(), 2);
        assert_eq!(col(q(&db, "SELECT COUNT(DISTINCT a, b) FROM tup")), "2");
        // Overlapping IN values on a folded index: each row once, and
        // UPDATE/DELETE ... LIMIT take distinct rows.
        for (t, coll) in [("pi_u", "utf8mb4_unicode_ci"), ("pi_a", "utf8mb4_0900_ai_ci")] {
            run(&db, &format!("CREATE TABLE app.{} (id INT PRIMARY KEY, v VARCHAR(20) COLLATE {}, n INT, KEY iv (v))", t, coll)).unwrap();
            run(&db, &format!("INSERT INTO {} VALUES (1, 'a', 0), (2, 'A', 0), (3, 'a ', 0), (4, 'A ', 0)", t)).unwrap();
            // Pad (unicode_ci): 'A' also matches 'a '; no pad (0900): not.
            let want = if coll.contains("0900") { "1,2" } else { "1,2,3,4" };
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE v IN ('A', 'a') ORDER BY id", t))), want, "{}", t);
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE v IN ('A', 'a ', 'a') ORDER BY id", t))), "1,2,3,4", "{}", t);
            assert_eq!(col(q(&db, &format!("SELECT COUNT(*) FROM {} WHERE v IN ('A', 'a ')", t))), "4", "{}", t);
            run(&db, &format!("UPDATE {} SET n = 1 WHERE v IN ('A', 'a ') ORDER BY id LIMIT 2", t)).unwrap();
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE n = 1 ORDER BY id", t))), "1,2", "{}", t);
        }
        assert_eq!(merge_ranges(&[(vec![1], vec![5]), (vec![1], vec![5]), (vec![3], vec![7]), (vec![9], vec![10])]), vec![(vec![1], vec![7]), (vec![9], vec![10])]);
        // DECIMAL against an integer is exact, indexed or not.
        for (t, key) in [("dscan", ""), ("dix", ", KEY kd (d)")] {
            run(&db, &format!("CREATE TABLE app.{} (id INT PRIMARY KEY, d DECIMAL(20,0), e DECIMAL(22,2){})", t, key)).unwrap();
            run(&db, &format!("INSERT INTO {} VALUES (1, 9007199254740992, 9007199254740992.50), (2, 9007199254740993, 9007199254740993.00)", t)).unwrap();
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE d = 9007199254740993", t))), "2", "{}", t);
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE d = 9007199254740992", t))), "1", "{}", t);
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE e = 9007199254740993", t))), "2", "{}", t);
            assert_eq!(col(q(&db, &format!("SELECT id FROM {} WHERE d < e ORDER BY id", t))), "1", "{}", t);
            run(&db, &format!("DELETE FROM {} WHERE d = 9007199254740993", t)).unwrap();
            assert_eq!(col(q(&db, &format!("SELECT id FROM {}", t))), "1", "{}", t);
        }
        // A literal on its own still compares folded.
        assert_eq!(col(q(&db, "SELECT 'a' LIKE 'A'")), "1");
        // A join: each side's qualifier finds its own collation.
        assert_eq!(q(&db, "SELECT ci.id FROM ci JOIN acc ON acc.u = 'alice' WHERE ci.a = 'abc' ORDER BY ci.id"), vec![vec!["1"], vec!["2"]]);
    }

    #[test]
    fn alter_table() {
        let db = Mem::default();
        run(&db, "CREATE TABLE app.u (id INT NOT NULL AUTO_INCREMENT, email VARCHAR(50), n INT, PRIMARY KEY (id), KEY (n)) ENGINE=InnoDB").unwrap();
        run(&db, "INSERT INTO u (email, n) VALUES ('a@x', 1), ('b@x', 2), ('b@x', 3)").unwrap();
        // ADD COLUMN: existing rows take the default, or the type's implicit one.
        run(&db, "ALTER TABLE u ADD nick VARCHAR(20) DEFAULT 'none', ADD COLUMN score INT NOT NULL AFTER email").unwrap();
        assert_eq!(q(&db, "SELECT id, email, score, n, nick FROM u WHERE id = 2"), vec![vec!["2", "b@x", "0", "2", "none"]]);
        let cols: Vec<String> = q(&db, "SHOW COLUMNS FROM u").into_iter().map(|r| r[0].clone()).collect();
        assert_eq!(cols, ["id", "email", "score", "n", "nick"]);
        assert!(run(&db, "ALTER TABLE u ADD nick INT").unwrap_err().contains("Duplicate column name"));
        // A unique key over duplicate data is refused, and nothing changes.
        assert!(run(&db, "ALTER TABLE u ADD UNIQUE INDEX ue (email)").unwrap_err().contains("Duplicate entry 'b@x'"));
        run(&db, "UPDATE u SET email = 'c@x' WHERE id = 3").unwrap();
        run(&db, "ALTER TABLE u ADD UNIQUE INDEX ue (email)").unwrap();
        let r = run(&db, "INSERT INTO u (email, score, n) VALUES ('a@x', 0, 9)");
        assert!(r.is_err_and(|e| e.contains("Duplicate entry")));
        // The new index is used and agrees with the data.
        assert_eq!(q(&db, "SELECT id FROM u WHERE email = 'c@x'"), vec![vec!["3"]]);
        // MODIFY / CHANGE: type change keeps the values; rename follows into keys.
        run(&db, "ALTER TABLE u MODIFY n BIGINT NOT NULL").unwrap();
        run(&db, "ALTER TABLE u CHANGE email mail VARCHAR(80)").unwrap();
        assert_eq!(q(&db, "SELECT id FROM u WHERE mail = 'a@x'"), vec![vec!["1"]]);
        let keys: Vec<(String, String)> = q(&db, "SHOW INDEX FROM u").into_iter().map(|r| (r[2].clone(), r[4].clone())).collect();
        assert!(keys.contains(&("ue".into(), "mail".into())) && keys.contains(&("n".into(), "n".into())), "{:?}", keys);
        // NOT NULL over NULLs is refused.
        run(&db, "UPDATE u SET nick = NULL WHERE id = 1").unwrap();
        assert!(run(&db, "ALTER TABLE u MODIFY nick VARCHAR(20) NOT NULL").unwrap_err().contains("Invalid use of NULL value"));
        // DROP COLUMN leaves its keys; DROP INDEX; RENAME.
        run(&db, "ALTER TABLE u DROP COLUMN n, DROP INDEX ue, RENAME COLUMN score TO points").unwrap();
        assert_eq!(q(&db, "SELECT id, mail, points, nick FROM u ORDER BY id"), vec![vec!["1", "a@x", "0", "NULL"], vec!["2", "b@x", "0", "none"], vec!["3", "c@x", "0", "none"]]);
        assert!(run(&db, "ALTER TABLE u DROP INDEX ue").unwrap_err().contains("check that column/key exists"));
        // Auto-increment carries on after a rewrite.
        run(&db, "INSERT INTO u (mail, points) VALUES ('d@x', 0)").unwrap();
        assert_eq!(q(&db, "SELECT id FROM u WHERE mail = 'd@x'"), vec![vec!["4"]]);
        // Foreign keys: added over good data; refused over an orphan; and a
        // referenced column cannot be dropped from under a child.
        run(&db, "CREATE TABLE app.post (id INT PRIMARY KEY, uid INT)").unwrap();
        run(&db, "INSERT INTO post VALUES (1, 1), (2, 4)").unwrap();
        run(&db, "ALTER TABLE post ADD CONSTRAINT fk_u FOREIGN KEY (uid) REFERENCES u (id) ON DELETE CASCADE").unwrap();
        assert!(run(&db, "INSERT INTO post VALUES (3, 99)").unwrap_err().contains("child row"));
        run(&db, "DELETE FROM u WHERE id = 4").unwrap();
        assert_eq!(q(&db, "SELECT id FROM post"), vec![vec!["1"]]);
        run(&db, "ALTER TABLE post DROP FOREIGN KEY fk_u").unwrap();
        run(&db, "INSERT INTO post VALUES (3, 99)").unwrap();
        assert!(run(&db, "ALTER TABLE post ADD FOREIGN KEY (uid) REFERENCES u (id)").unwrap_err().contains("child row"));
        // Review (95e2e62): an inline PRIMARY KEY / UNIQUE survives MODIFY
        // and CHANGE; a parent's collation change cannot orphan children.
        run(&db, "CREATE TABLE app.p (code VARCHAR(16) COLLATE utf8mb4_0900_ai_ci PRIMARY KEY, tag INT UNIQUE)").unwrap();
        // (A key of two collations is MySQL's 3780 now (P239): one made with
        // checks off, as an older table, still finds its rows.)
        let off = Session { database: "app".into(), no_fk_checks: true, ..std::default::Default::default() };
        assert!(run(&db, "CREATE TABLE app.c (id INT PRIMARY KEY, code VARCHAR(16) COLLATE utf8mb4_bin, KEY ix_code (code), CONSTRAINT fk_pc FOREIGN KEY (code) REFERENCES p (code))").unwrap_err().ends_with("are incompatible."));
        run_as(&db, "CREATE TABLE app.c (id INT PRIMARY KEY, code VARCHAR(16) COLLATE utf8mb4_bin, KEY ix_code (code), CONSTRAINT fk_pc FOREIGN KEY (code) REFERENCES p (code))", &off).unwrap();
        run(&db, "INSERT INTO p VALUES ('abc', 1)").unwrap();
        run(&db, "INSERT INTO c VALUES (1, 'ABC')").unwrap();
        assert!(run(&db, "ALTER TABLE p MODIFY code VARCHAR(16) COLLATE utf8mb4_bin").unwrap_err().contains("would lose their parent"));
        assert!(run(&db, "ALTER TABLE p MODIFY tag BIGINT, MODIFY code VARCHAR(20) COLLATE utf8mb4_0900_ai_ci").unwrap_err().ends_with("are incompatible."));
        run(&db, "ALTER TABLE c MODIFY code VARCHAR(16) COLLATE utf8mb4_0900_ai_ci").unwrap();
        run(&db, "ALTER TABLE p MODIFY tag BIGINT, MODIFY code VARCHAR(20) COLLATE utf8mb4_0900_ai_ci").unwrap();
        run(&db, "ALTER TABLE p MODIFY tag BIGINT, MODIFY code VARCHAR(20) COLLATE utf8mb4_0900_ai_ci").unwrap();
        let keys: Vec<(String, String)> = q(&db, "SHOW INDEX FROM p").into_iter().map(|r| (r[2].clone(), r[4].clone())).collect();
        assert_eq!(keys, vec![("PRIMARY".to_string(), "code".to_string()), ("tag".to_string(), "tag".to_string())]);
        assert!(run(&db, "INSERT INTO p VALUES ('x', 1)").unwrap_err().contains("Duplicate entry"));
        run(&db, "CREATE TABLE app.solo (code INT PRIMARY KEY)").unwrap();
        run(&db, "INSERT INTO solo VALUES (1)").unwrap();
        run(&db, "ALTER TABLE solo CHANGE code newcode BIGINT").unwrap();
        assert!(run(&db, "INSERT INTO solo VALUES (1)").unwrap_err().contains("Duplicate entry"));
        // (MySQL 8.0.46 refuses a key that is there already, 1068.)
        assert_eq!(run(&db, "ALTER TABLE solo MODIFY newcode BIGINT PRIMARY KEY").unwrap_err(), "Multiple primary key defined");
        // Review (cf94b03): quoted text keeps its spacing through a rebuild.
        run(&db, "CREATE TABLE app.spaces (id INT PRIMARY KEY, txt VARCHAR(40) DEFAULT 'hello   world' COMMENT 'keep   gaps', u INT  UNIQUE  DEFAULT 7 COMMENT 'a  b')").unwrap();
        run(&db, "ALTER TABLE spaces ADD COLUMN n INT").unwrap();
        run(&db, "INSERT INTO spaces (id) VALUES (2)").unwrap();
        assert_eq!(q(&db, "SELECT txt, u FROM spaces"), vec![vec!["hello   world", "7"]]);
        let create = q(&db, "SHOW CREATE TABLE spaces")[0][1].clone();
        assert!(create.contains("'keep   gaps'") && create.contains("'a  b'") && create.contains("UNIQUE KEY `u`"), "{}", create);
        // The rebuilt CREATE reads back, and DISABLE KEYS stays a no-op.
        let create = q(&db, "SHOW CREATE TABLE u")[0][1].clone();
        assert!(create.contains("`points` INT NOT NULL") || create.contains("`points` int NOT NULL"), "{}", create);
        assert!(crate::parse_script("ALTER TABLE u DISABLE KEYS").unwrap()[0].stmt == Stmt::Other("ALTER".into()));
    }

    /// Review finding (75d5edb): foreign keys were declared but not enforced.
    #[test]
    fn foreign_keys_are_enforced() {
        let db = Mem::default();
        run(&db, "CREATE TABLE app.org (id INT NOT NULL, code INT, PRIMARY KEY (id), UNIQUE KEY uc (code))").unwrap();
        run(&db, "CREATE TABLE app.team (id INT NOT NULL, org_id INT, org_code INT, PRIMARY KEY (id), KEY ko (org_id), CONSTRAINT fk_org FOREIGN KEY (org_id) REFERENCES org (id) ON DELETE CASCADE ON UPDATE CASCADE, CONSTRAINT fk_code FOREIGN KEY (org_code) REFERENCES org (code) ON DELETE SET NULL)").unwrap();
        run(&db, "CREATE TABLE app.member (id INT NOT NULL, team_id INT NOT NULL, PRIMARY KEY (id), CONSTRAINT fk_team FOREIGN KEY (team_id) REFERENCES team (id))").unwrap();
        run(&db, "CREATE TABLE app.node (id INT NOT NULL, parent INT, PRIMARY KEY (id), KEY kp (parent), FOREIGN KEY (parent) REFERENCES node (id) ON DELETE CASCADE)").unwrap();
        run(&db, "INSERT INTO org VALUES (1, 10), (2, 20)").unwrap();
        // A child needs its parent; NULL keys need nothing.
        assert!(run(&db, "INSERT INTO team VALUES (1, 9, NULL)").unwrap_err().contains("Cannot add or update a child row"));
        run(&db, "INSERT INTO team VALUES (1, 1, 10), (2, 2, 20), (3, NULL, NULL)").unwrap();
        run(&db, "INSERT INTO member VALUES (1, 1), (2, 2)").unwrap();
        assert!(run(&db, "UPDATE member SET team_id = 99 WHERE id = 1").unwrap_err().contains("child row"));
        // RESTRICT (no action given): a team with members stays.
        assert!(run(&db, "DELETE FROM team WHERE id = 1").unwrap_err().contains("Cannot delete or update a parent row"));
        // ON UPDATE CASCADE follows the new id.
        run(&db, "UPDATE org SET id = 5 WHERE id = 2").unwrap();
        assert_eq!(q(&db, "SELECT org_id FROM team WHERE id = 2"), vec![vec!["5"]]);
        // ON DELETE SET NULL on the unique-key reference.
        run(&db, "UPDATE org SET code = NULL WHERE id = 5").unwrap_err(); // fk_code has no ON UPDATE: restrict
        // ON DELETE CASCADE, but the cascade meets member's RESTRICT: all refused.
        assert!(run(&db, "DELETE FROM org WHERE id = 1").unwrap_err().contains("parent row"));
        assert_eq!(q(&db, "SELECT COUNT(*) FROM team"), vec![vec!["3"]]);
        run(&db, "DELETE FROM member").unwrap();
        run(&db, "DELETE FROM org WHERE id = 1").unwrap();
        assert_eq!(q(&db, "SELECT id FROM team ORDER BY id"), vec![vec!["2"], vec!["3"]], "cascaded");
        // A self-referencing tree: deleting the root takes the whole tree.
        run(&db, "INSERT INTO node VALUES (1, NULL), (2, 1), (3, 2), (4, 2), (5, NULL)").unwrap();
        let o = run(&db, "DELETE FROM node WHERE id = 1").unwrap();
        assert_eq!(o.affected, 1);
        assert_eq!(q(&db, "SELECT id FROM node"), vec![vec!["5"]]);
        // A REPLACE that deletes a parent applies its ON DELETE, key by key:
        // where the new row holds the same value nothing is lost (MySQL 9).
        run(&db, "INSERT INTO team VALUES (7, 5, 20)").unwrap();
        run(&db, "REPLACE INTO org VALUES (5, 21)").unwrap();
        assert_eq!(q(&db, "SELECT org_id, org_code FROM team WHERE id = 7"), vec![vec!["5", "NULL"]]);
        run(&db, "REPLACE INTO org VALUES (6, 21)").unwrap();
        assert_eq!(q(&db, "SELECT id FROM team ORDER BY id"), vec![vec!["3"]], "teams of the replaced org cascaded");
        // Checks off: anything goes, as MySQL with FOREIGN_KEY_CHECKS=0.
        // Review (4a5d546): a missing parent table refused at CREATE, and on
        // writes when the table was made with checks off.
        assert!(run(&db, "CREATE TABLE app.orphan (id INT PRIMARY KEY, p INT, CONSTRAINT fk_x FOREIGN KEY (p) REFERENCES absent (id))").unwrap_err().contains("Failed to open the referenced table"));
        assert!(run(&db, "DROP TABLE org").unwrap_err().contains("referenced by a foreign key"));
        // Review (4a5d546): a binary child under a folded parent key; the
        // child index must not hide 'ABC' from a delete of 'abc'.
        run(&db, "CREATE TABLE app.p (code VARCHAR(16) COLLATE utf8mb4_0900_ai_ci PRIMARY KEY)").unwrap();
        let off0 = Session { database: "app".into(), no_fk_checks: true, ..std::default::Default::default() };
        run_as(&db, "CREATE TABLE app.c (id INT PRIMARY KEY, code VARCHAR(16) COLLATE utf8mb4_bin, KEY ix_code (code), CONSTRAINT fk_code FOREIGN KEY (code) REFERENCES p (code))", &off0).unwrap();
        run(&db, "INSERT INTO p VALUES ('abc')").unwrap();
        run(&db, "INSERT INTO c VALUES (1, 'ABC')").unwrap();
        assert!(run(&db, "DELETE FROM p WHERE code = 'abc'").unwrap_err().contains("parent row"));
        let off = Session { database: "app".into(), no_fk_checks: true, ..std::default::Default::default() };
        run_as(&db, "INSERT INTO member VALUES (9, 999)", &off).unwrap();
        run_as(&db, "CREATE TABLE app.orphan (id INT PRIMARY KEY, p INT, CONSTRAINT fk_x FOREIGN KEY (p) REFERENCES absent (id))", &off).unwrap();
        assert!(run(&db, "INSERT INTO orphan VALUES (1, 5)").unwrap_err().contains("Failed to open the referenced table"));
        assert_eq!(q(&db, "SELECT team_id FROM member WHERE id = 9"), vec![vec!["999"]]);
    }

    #[test]
    fn update_and_delete() {
        let db = setup();
        let o = run(&db, "UPDATE users SET age = age + 1 WHERE age = 30").unwrap();
        assert_eq!((o.matched, o.affected), (2, 2));
        assert_eq!(q(&db, "SELECT name FROM users WHERE age = 31 ORDER BY id"), vec![vec!["Ann"], vec!["Di"]]);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM users WHERE age = 30"), vec![vec!["0"]], "old index entries are gone");
        let o = run(&db, "UPDATE users SET name = 'Bob' WHERE id = 2").unwrap();
        assert_eq!((o.matched, o.affected), (1, 0), "unchanged rows match but do not change");
        assert!(run(&db, "UPDATE users SET email = 'a@x' WHERE id = 2").unwrap_err().contains("Duplicate"), "unique key");
        assert!(run(&db, "UPDATE users SET id = 1 WHERE id = 2").unwrap_err().contains("Duplicate"), "primary key");
        run(&db, "UPDATE users SET id = 10 WHERE id = 2").unwrap();
        assert_eq!(q(&db, "SELECT name, email FROM users WHERE id = 10"), vec![vec!["Bob", "b@x"]]);
        assert_eq!(q(&db, "SELECT id FROM users WHERE email = 'b@x'"), vec![vec!["10"]], "unique entry follows the new key");
        let o = run(&db, "INSERT INTO users (email) VALUES ('e@x')").unwrap();
        assert_eq!(o.last_insert_id, 11, "auto-increment moved past an updated id");
        let o = run(&db, "DELETE FROM posts WHERE user_id = 1").unwrap();
        assert_eq!(o.affected, 2);
        assert_eq!(q(&db, "SELECT COUNT(*) FROM posts WHERE user_id = 1"), vec![vec!["0"]]);
        let o = run(&db, "DELETE FROM users ORDER BY id DESC LIMIT 2").unwrap();
        assert_eq!(o.affected, 2);
        assert_eq!(q(&db, "SELECT id FROM users ORDER BY id"), vec![vec!["1"], vec!["3"], vec!["4"]]);
        assert!(run(&db, "UPDATE users SET name = NULL, email = NULL WHERE id = 1").unwrap_err().contains("cannot be null"));
    }

    #[test]
    fn enums_are_numbers_next_to_numbers() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, e ENUM('b','a','1'), w SET('x','y','z'), i INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'b','y,x',0), (2,2,5,0), (3,'1','',0), (4,NULL,NULL,0)").unwrap();
        assert_eq!(q(&db, "SELECT e, w FROM t WHERE id < 4 ORDER BY id"), vec![vec!["b", "x,y"], vec!["a", "x,z"], vec!["1", ""]]);
        assert_eq!(q(&db, "SELECT id FROM t WHERE e = 1"), vec![vec!["1"]]);
        assert_eq!(q(&db, "SELECT id FROM t WHERE e = '1'"), vec![vec!["3"]]);
        assert_eq!(q(&db, "SELECT id FROM t WHERE e IN (1, 'a') ORDER BY id"), vec![vec!["1"], vec!["2"]]);
        assert_eq!(q(&db, "SELECT e + 0, w + 0 FROM t WHERE id = 2"), vec![vec!["2", "5"]]);
        assert_eq!(q(&db, "SELECT id FROM t WHERE id < 4 ORDER BY e DESC"), vec![vec!["3"], vec!["2"], vec!["1"]]);
        run(&db, "UPDATE t SET i = e WHERE id = 3").unwrap();
        assert_eq!(q(&db, "SELECT i FROM t WHERE id = 3"), vec![vec!["3"]]);
        assert!(run(&db, "INSERT INTO t VALUES (5, 4, 1, 0)").unwrap_err().contains("Data truncated for column 'e' at row 1"));
        assert!(run(&db, "INSERT INTO t VALUES (5, 1, 'q', 0)").unwrap_err().contains("Data truncated for column 'w' at row 1"));
    }

    #[test]
    fn a_join_without_an_index_reads_each_table_a_few_times_only() {
        let db = Mem::default();
        for t in ["l", "r"] {
            run(&db, &format!("CREATE TABLE {} (id INT PRIMARY KEY, k VARCHAR(20), d DATE, m DATETIME)", t)).unwrap();
            let rows: Vec<String> = (0..500).map(|i| format!("({}, 'K{}', '2026-01-{:02}', '2026-01-{:02} 00:00:00')", i, i % 250, i % 28 + 1, i % 28 + 1)).collect();
            run(&db, &format!("INSERT INTO {} VALUES {}", t, rows.join(","))).unwrap();
        }
        let rows = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            let c = Counting(&db, std::cell::Cell::new(0));
            let r = select(&sel, &Catalog::load(&db).unwrap(), &c, &mut Ctx::default(), &sess()).unwrap();
            (r.rows[0][0].to_text().unwrap(), c.1.get())
        };
        let (n, read) = rows("SELECT COUNT(*) FROM l JOIN r ON LOWER(l.k) = r.k");
        assert_eq!(n, "1000");
        assert!(read < 5000, "{} rows read", read);
        // A DATE next to a DATETIME, also where a bracketed join hands the condition down.
        let (n, _) = rows("SELECT COUNT(*) FROM l JOIN (r JOIN l AS x ON x.id = r.id) ON l.d = r.m WHERE l.id < 28");
        assert_eq!(n, "500");
    }

    #[test]
    fn a_table_updated_under_two_names_keeps_its_keys() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, y INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,10), (2,20), (3,30)").unwrap();
        for set in ["p.id = p.id + 10, q.y = q.y + 1", "p.y = 1, q.id = q.id + 10"] {
            assert!(run(&db, &format!("UPDATE t p JOIN t q ON q.id = p.id + 1 SET {}", set)).unwrap_err().contains("updated both as 'p' and 'q'"));
        }
        assert_eq!(q(&db, "SELECT id, y FROM t ORDER BY id"), vec![vec!["1", "10"], vec!["2", "20"], vec!["3", "30"]]);
        run(&db, "UPDATE t p JOIN t q ON q.id = p.id + 1 SET p.id = p.id + 10").unwrap();
        assert_eq!(q(&db, "SELECT id FROM t ORDER BY id"), vec![vec!["3"], vec!["11"], vec!["12"]]);
    }

    #[test]
    fn a_set_has_at_most_64_members() {
        let db = Mem::default();
        let table = |n: usize| format!("CREATE TABLE s{} (id INT PRIMARY KEY, s SET({}))", n, (1..=n).map(|i| format!("'m{}'", i)).collect::<Vec<_>>().join(","));
        assert!(run(&db, &table(65)).unwrap_err().contains("Too many strings for column s"));
        run(&db, &table(64)).unwrap();
        run(&db, "INSERT INTO s64 VALUES (1, 'm64,m1')").unwrap();
        assert_eq!(q(&db, "SELECT s FROM s64 WHERE s + 0 <> 0"), vec![vec!["m1,m64"]]);
    }

    #[test]
    fn point_reads() {
        let db = setup();
        let cat = Catalog::load(&db).unwrap();
        let point = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            is_point_read(&sel, &cat, &sess())
        };
        assert!(point("SELECT * FROM users WHERE id = 1") && point("SELECT name FROM users WHERE email = 'a@x'") && point("SELECT 1"));
        assert!(!point("SELECT * FROM users") && !point("SELECT * FROM users WHERE name = 'Ann'") && !point("SELECT * FROM users u JOIN posts p ON p.user_id = u.id WHERE u.id = 1"));
        // (P315: a key against NOW(3) stopped the server: the look had no clock.)
        assert!(!point("SELECT * FROM users WHERE id < NOW(3)") && point("SELECT * FROM users WHERE id = 1 AND name < CURRENT_TIMESTAMP(6)"));
        let Stmt::Update(u) = crate::parse_script("UPDATE users SET name = 'x' WHERE id < NOW(3)").unwrap().remove(0).stmt else { panic!() };
        assert!(!is_point_write(&Stmt::Update(u), &cat, &sess()));
    }

    #[test]
    fn show_and_describe() {
        let db = setup();
        let cat = Catalog::load(&db).unwrap();
        let rs = show_stmt(&Show::Tables { db: None, like: None, full: false }, &cat, &db, &sess()).unwrap();
        assert_eq!(rs.columns[0].name, "Tables_in_app");
        assert_eq!(rs.rows.len(), 2);
        let Stmt::Show(sh) = crate::parse_script("SHOW FULL COLUMNS FROM users").unwrap().remove(0).stmt else { panic!() };
        let rs = show_stmt(&sh, &cat, &db, &sess()).unwrap();
        assert_eq!(rs.rows[0][0].to_text().unwrap(), "id");
        assert_eq!(rs.rows[0][1].to_text().unwrap(), "int");
        assert_eq!(rs.rows[0][4].to_text().unwrap(), "PRI");
        assert_eq!(rs.rows[0][6].to_text().unwrap(), "auto_increment");
        let Stmt::Show(sh) = crate::parse_script("SHOW INDEX FROM users").unwrap().remove(0).stmt else { panic!() };
        let rs = show_stmt(&sh, &cat, &db, &sess()).unwrap();
        assert_eq!(rs.rows.iter().map(|r| r[2].to_text().unwrap()).collect::<Vec<_>>(), vec!["PRIMARY", "ue", "ka"]);
        let Stmt::Show(sh) = crate::parse_script("SHOW CREATE TABLE users").unwrap().remove(0).stmt else { panic!() };
        assert!(show_stmt(&sh, &cat, &db, &sess()).unwrap().rows[0][1].to_text().unwrap().starts_with("CREATE TABLE"));
    }

    /// Where a number is wanted a date is yyyymmdd and a time hhmmss, not the
    /// digits its text begins with. (All values from MySQL 8.0.45.)
    #[test]
    fn dates_where_numbers_are_wanted() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, tm TIME, t3 TIME(3), d DATE, d3 DATETIME(3))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'10:00:00','10:00:00.500','2024-01-01','2024-01-01 10:11:12.678'),(2,'00:05:00','-00:00:59.600','2024-01-02','2024-01-31 23:59:59.500'),(3,'11:00:01','11:59:59.999','2024-01-04','2024-01-04 00:00:00')").unwrap();
        for (sql, want) in [
            ("SELECT ROUND(STDDEV(tm), 3), ROUND(VAR_SAMP(d), 3) FROM t", "49430.916,2.333"),
            ("SELECT BIT_AND(tm), BIT_OR(d), BIT_XOR(t3) FROM t", "160,20240111,18446744073709530621"),
            ("SELECT SUM(tm) OVER (ORDER BY id) a, BIT_OR(d) OVER (ORDER BY id) b FROM t", "100000,20240101 / 100500,20240103 / 210501,20240111"),
            // A TIME(3) is rounded as a time: -00:00:59.6 is -100, not -60.
            ("SELECT t3 | 0, ~d, d3 & 255, tm << 1, BIT_COUNT(d) FROM t ORDER BY id", "100001,18446744073689311514,57,200000,14 / 18446744073709551516,18446744073689311513,64,1000,14 / 120000,18446744073689311511,0,220002,13"),
            ("SELECT CAST(t3 AS SIGNED), CAST(d3 AS SIGNED) FROM t ORDER BY id", "100001,20240101101113 / -100,20240201000000 / 120000,20240104000000"),
            // 00:05:00 is 500, which is not 0.
            ("SELECT id FROM t WHERE tm ORDER BY id", "1 / 2 / 3"),
            ("SELECT IF(tm, 1, 0), tm AND 1, NOT tm, tm IS TRUE FROM t WHERE id = 2", "1,1,0,1"),
            ("SELECT id FROM t GROUP BY id HAVING MAX(tm) ORDER BY id", "1 / 2 / 3"),
            ("SELECT ROUND(SIN(d), 6), FORMAT(t3, 1), LEFT('abc', tm), HEX(CHAR(tm)), INTERVAL(tm, 5, 1000) FROM t WHERE id = 1", "0.697397,100,000.5,abc,0186A0,2"),
            ("SELECT (SELECT MAX(tm) FROM t) + 0, (SELECT MIN(d) FROM t) | 0", "110001,20240101"),
            ("SELECT IF(id = 1, tm, 5) + 0 FROM t ORDER BY id", "100000 / 5 / 5"),
            ("SELECT FIELD(d, 1, 20240102) FROM t ORDER BY id", "0 / 2 / 0"),
            ("SELECT ROUND(t3) FROM t ORDER BY id", "100000 / -60 / 115960"),
        ] {
            let got: Vec<String> = q(&db, sql).iter().map(|r| r.join(",")).collect();
            assert_eq!(got.join(" / "), want, "{}", sql);
        }
    }

    /// In JSON_ARRAY_INSERT alone $[0] is not the object itself. (MySQL 8.0.45.)
    #[test]
    fn json_array_insert_through_an_object() {
        let db = Mem::default();
        let got = q(&db, r#"SELECT JSON_ARRAY_INSERT('{"a": [1, 2]}', '$[0].a[5]', 9), JSON_ARRAY_INSERT('[{"a": [1, 2]}]', '$[0].a[5]', 9), JSON_SET('{"a": [1, 2]}', '$[0].a[5]', 9)"#);
        assert_eq!(got[0].join(" / "), r#"{"a": [1, 2]} / [{"a": [1, 2, 9]}] / {"a": [1, 2, 9]}"#);
    }

    /// LEFT(s, '2x') and the like read 0 from the text. (All from MySQL 8.0.45.)
    #[test]
    fn an_integer_read_from_a_text() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,'2x'),(2,' 1.9'),(3,'x'),(4,'-1e3'),(5,NULL)").unwrap();
        for (sql, want) in [
            ("SELECT LEFT('abc',s), RIGHT('abc',s), SUBSTR('abc',s), SUBSTR('abc',1,s), INSERT('abcd',1,s,'x') FROM t ORDER BY id", "ab,bc,bc,ab,xcd / a,c,abc,a,xbcd / ,,,,xabcd / ,,c,,x / NULL,NULL,NULL,NULL,NULL"),
            ("SELECT LPAD('ab',s,'.'), RPAD('ab',s,'.'), REPEAT('a',s), LENGTH(SPACE(s)), LOCATE('c','abcabc',s), SUBSTRING_INDEX('a.b.c','.',s) FROM t ORDER BY id", "ab,ab,aa,2,3,a.b / a,a,a,1,3,a / ,,,0,0, / NULL,NULL,,0,0,c / NULL,NULL,NULL,NULL,NULL,NULL"),
            ("SELECT WEEK('2023-01-01',s), YEARWEEK('2023-01-01',s), MAKEDATE(2024,s), MAKEDATE(s,1), MAKETIME(s,1,1), FROM_DAYS(s) FROM t ORDER BY id", "1,202301,2024-01-02,2002-01-01,02:01:01,0000-00-00 / 0,202252,2024-01-01,2001-01-01,01:01:01,0000-00-00 / 1,202301,NULL,2000-01-01,00:01:01,0000-00-00 / 52,202252,NULL,NULL,-01:01:01,0000-00-00 / 1,202301,NULL,NULL,NULL,NULL"),
            ("SELECT LEFT(FROM_UNIXTIME(CONCAT(id, ' s')), 19), MAKETIME(1, 1, CONCAT(id * 20, 'x')) IS NULL FROM t WHERE id < 4 ORDER BY id", "1970-01-01 00:00:01,0 / 1970-01-01 00:00:02,0 / 1970-01-01 00:00:03,1"),
            ("SELECT CONV(' ',10,8), CONV('',10,8), BIN('')", "0,NULL,NULL"),
            ("SELECT OCT(9.5), BIN(9.6), OCT(9.6e0), BIN(-1.5), OCT(18446744073709551616), OCT(1e20), BIN('9.6'), OCT(-0.5), OCT('x'), OCT(TRUE)", "11,1001,11,1111111111111111111111111111111111111111111111111111111111111111,1777777777777777777777,1,1001,0,0,1"),
            ("SELECT LEFT('abc',2.5e0), LEFT('abcd',3.5e0), LEFT('abc',2.5), FROM_DAYS('738000x')", "ab,abcd,abc,2020-07-29"),
        ] {
            let got: Vec<String> = q(&db, sql).iter().map(|r| r.join(",")).collect();
            assert_eq!(got.join(" / "), want, "{}", sql);
        }
    }

    /// SUM(DISTINCT s) of texts that are one number. (All from MySQL 8.0.45.)
    #[test]
    fn a_sum_of_distinct_texts() {
        let db = Mem::default();
        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, g INT, s VARCHAR(20), b VARBINARY(9))").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,'2','2'),(2,1,'2.0','2.0'),(3,1,'2x','2x'),(4,2,'x','x'),(5,2,'0','0'),(6,2,'-0','-0'),(7,2,'5','5'),(8,2,NULL,NULL),(9,3,'2024-01-01','a'),(10,3,'2024-05-06','b')").unwrap();
        for (sql, want) in [
            ("SELECT SUM(b), SUM(IF(id = 2, s, b)), SUM(DISTINCT b) FROM t WHERE id IN (2, 9)", "2,2,2"),
            ("SELECT SUM(b), AVG(b) FROM t WHERE id = 9", "0,0"),
            ("SELECT SUM(DISTINCT s), AVG(DISTINCT s), COUNT(DISTINCT s), SUM(DISTINCT b) FROM t", "2031,406.2,9,7"),
            ("SELECT g, SUM(DISTINCT s), SUM(DISTINCT b), AVG(DISTINCT b) FROM t GROUP BY g ORDER BY g", "1,2,2,2 / 2,5,5,1.6666666666666667 / 3,2024,0,0"),
        ] {
            let got: Vec<String> = q(&db, sql).iter().map(|r| r.join(",")).collect();
            assert_eq!(got.join(" / "), want, "{}", sql);
        }
    }

    /// ROADMAP M3.4: the math, string and hash functions and the variance
    /// aggregates give MySQL's answers (values checked against MySQL 8.0).
    #[test]
    fn mysql_functions_m3_4() {
        let db = Mem::default();
        for (e, want) in [
            ("MOD(-7,3)", "-1"),
            ("MOD(7.5,2)", "1.5"),
            ("POW(2,10)", "1024"),
            ("SQRT(-1)", "NULL"),
            ("SIGN(-5.2)", "-1"),
            ("TRUNCATE(-3.789,1)", "-3.7"),
            ("TRUNCATE(1234,-2)", "1200"),
            ("TRUNCATE(3.7,5)", "3.7"),
            ("FIELD('B','a','b','c')", "2"),
            ("FIELD(NULL,'a')", "0"),
            ("ELT(5,'a')", "NULL"),
            ("FIND_IN_SET('b','a,b,c')", "2"),
            ("FIND_IN_SET('a,b','a,b')", "0"),
            ("SUBSTRING_INDEX('www.mysql.com','.',2)", "www.mysql"),
            ("SUBSTRING_INDEX('www.mysql.com','.',-2)", "mysql.com"),
            ("SUBSTRING_INDEX('abc','.',5)", "abc"),
            ("FORMAT(1234567.891,2)", "1,234,567.89"),
            ("FORMAT(-1234.5,0)", "-1,235"),
            ("FORMAT(12,3)", "12.000"),
            ("FORMAT(0.004,2)", "0.00"),
            ("MD5('abc')", "900150983cd24fb0d6963f7d28e17f72"),
            ("SHA1('abc')", "a9993e364706816aba3e25717850c26c9cd0d89d"),
            ("SHA2('abc',0)", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            ("SHA2('abc',7)", "NULL"),
            ("TO_BASE64('ab')", "YWI="),
            ("CONV('ff',16,10)", "255"),
            ("CONV('-1',10,16)", "FFFFFFFFFFFFFFFF"),
            ("CONV(-17,10,-18)", "-H"),
            ("BIN(5)", "101"),
            ("OCT(8)", "10"),
            ("LOG(2,8)", "3"),
            ("LN(0)", "NULL"),
            ("RAND() BETWEEN 0 AND 1", "1"),
            // Review of 23ef1b7, answers from MySQL 8.0.45:
            ("FORMAT(99999999999999999999999999999999999999,2)", "99,999,999,999,999,999,999,999,999,999,999,999,999.00"),
            ("FORMAT(99999999999999999999.99,30)", "99,999,999,999,999,999,999.990000000000000000000000000000"),
            ("CONV('18446744073709551616',10,10)", "18446744073709551615"),
            ("CONV('18446744073709551617',10,10)", "18446744073709551615"),
            ("CONV('+15',10,16)", "F"),
            ("CONV('-18446744073709551616',10,10)", "0"),
            ("CONV('-18446744073709551616',10,16)", "0"),
            ("CONV('-99999999999999999999',10,-10)", "0"),
            ("CONV('-18446744073709551615',10,10)", "1"),
            ("CONV('-FFFFFFFFFFFFFFFFF',16,10)", "18446744073709551615"),
            ("CONV('-FFFFFFFFFFFFFFFFF',16,-10)", "-1"),
            ("CONV('-FFFFFFFFFFFFFFFFF',36,10)", "18446744073709551615"),
            ("CONV('-18446744073709551616',16,10)", "0"),
            ("CONV('-99999999999999999999',16,-10)", "0"),
            ("CONV('-11111111111111111',16,10)", "0"),
            ("CONV('-1FFFFFFFFFFFFFFFF',16,10)", "0"),
            ("CONV('-FFFFFFFFFFFFFFFFFFFF',16,10)", "18446744073709551615"),
            ("CONV('-99999999999999999',36,10)", "0"),
            ("CONV('-18446744073709551616',8,10)", "18446744073709551615"),
            ("CONV('-18446744073709551616',36,10)", "0"),
            // (Signed input, from a negative base: clamped to BIGINT.)
            ("CONV('99999999999999999999',-10,-10)", "9223372036854775807"),
            ("CONV('-99999999999999999999',-10,-10)", "-9223372036854775808"),
            ("FIELD('01',1,2)", "1"),
            ("FIELD(1,'01',2)", "1"),
            ("FIELD('foo',0,1)", "1"),
            ("FIELD('a','A','b')", "1"),
        ] {
            assert_eq!(q(&db, &format!("SELECT {}", e)), vec![vec![want.to_string()]], "{}", e);
        }
        assert!(q_err(&db, "SELECT EXP(1000)").contains("out of range"));
        for a in ["SUM(x)", "AVG(x)", "STDDEV(x)", "VAR_POP(x)"] {
            let e = q_err(&db, &format!("SELECT {} FROM (SELECT 1.5e308 x UNION ALL SELECT 1.5e308 UNION ALL SELECT {}) o", a, if a.len() == 6 { "1" } else { "-1.5e308" }));
            assert!(e.contains("DOUBLE value is out of range in"), "{}: {}", a, e);
        }
        assert!(crate::parse_script("SELECT 1e309").is_err());
        assert_eq!(q(&db, "SELECT '1e309' + 0 = 1.7976931348623157e308"), vec![vec!["1"]]);
        assert!(q_err(&db, "SELECT POW(-8, 1/3)").contains("out of range"));

        run(&db, "CREATE TABLE t (id INT PRIMARY KEY, g INT, x INT)").unwrap();
        run(&db, "INSERT INTO t VALUES (1,1,2),(2,1,4),(3,1,4),(4,1,4),(5,1,5),(6,1,5),(7,1,7),(8,1,9),(9,2,NULL),(10,3,10)").unwrap();
        assert_eq!(
            q(&db, "SELECT STDDEV(x), STD(x), STDDEV_SAMP(x), VARIANCE(x), VAR_SAMP(x) FROM t WHERE g = 1"),
            vec![vec!["2", "2", "2.138089935299395", "4", "4.571428571428571"].into_iter().map(String::from).collect::<Vec<_>>()]
        );
        // One value: no spread, and no sample variance; no values: NULL.
        assert_eq!(
            q(&db, "SELECT g, STDDEV(x), VAR_SAMP(x) FROM t GROUP BY g ORDER BY g"),
            [["1", "2", "4.571428571428571"], ["2", "NULL", "NULL"], ["3", "0", "NULL"]].iter().map(|r| r.iter().map(|s| s.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>()
        );
        assert!(q_err(&db, "SELECT STDDEV(DISTINCT x) FROM t").contains("DISTINCT"));
        // Review of 23ef1b7: a binary column compares exactly here too.
        run(&db, "CREATE TABLE f (id INT PRIMARY KEY, v VARCHAR(20) COLLATE utf8mb4_bin, w VARCHAR(20))").unwrap();
        run(&db, "INSERT INTO f VALUES (1, 'A', 'A')").unwrap();
        assert_eq!(q(&db, "SELECT FIELD(v,'a'), FIND_IN_SET(v,'a,b'), FIND_IN_SET('a',v), FIELD(w,'a'), FIND_IN_SET(w,'a,b'), FIELD(v,'A') FROM f"), vec![["0", "0", "0", "1", "1", "1"].iter().map(|s| s.to_string()).collect::<Vec<_>>()]);
    }

    /// Variance worked out on three threads (parts merged) is the one
    /// worked out row by row.
    #[test]
    fn collations_through_functions() {
        let mut db = Mem::default();
        run(&mut db, "CREATE TABLE b (id INT PRIMARY KEY, b VARCHAR(10) COLLATE utf8mb4_bin, c VARCHAR(10), n BIGINT UNSIGNED)").unwrap();
        run(&mut db, "INSERT INTO b VALUES (1,'A','A',5),(2,'a','a',6),(3,'a ','a ',7),(4,'B','x',8)").unwrap();
        let ids = |sql: &str| q(&db, sql).into_iter().map(|r| r[0].clone()).collect::<Vec<_>>().join(" ");
        // (As MySQL 8.0.45 answers them.)
        assert_eq!(ids("SELECT id FROM b WHERE CONCAT(b, '') = 'a' ORDER BY id"), "2 3");
        assert_eq!(ids("SELECT id FROM b WHERE UPPER(b) = 'a'"), "");
        assert_eq!(ids("SELECT id FROM b WHERE COALESCE(c, '-') = 'a' ORDER BY id"), "1 2");
        assert_eq!(ids("SELECT MIN(id) FROM b GROUP BY CONCAT(b, '') ORDER BY 1"), "1 2 4");
        assert_eq!(ids("SELECT id FROM b ORDER BY CONCAT(b, ''), id"), "1 4 2 3");
        assert_eq!(ids("SELECT x.id FROM b x JOIN b y ON CONCAT(x.b, '') = CONCAT(y.b, '') ORDER BY 1"), "1 2 2 3 3 4");
        assert_eq!(ids("SELECT COUNT(*) FROM (SELECT DISTINCT LEFT(b, 1) k FROM b) q WHERE k = 'a'"), "1");
        assert_eq!(ids("SELECT MAX(b) FROM b"), "a");
        assert_eq!(ids("SELECT (SELECT COUNT(*) FROM b y WHERE y.c = x.b) FROM b x ORDER BY id"), "1 2 2 0");
        assert_eq!(ids("SELECT MAX(CONCAT(b, '')) FROM b GROUP BY id > 0"), "a");
        assert_eq!(ids("SELECT COUNT(*) FROM (SELECT b FROM b UNION SELECT 'A') q"), "3");
        // (Numbers and texts in one column: texts, in a derived table too.)
        assert_eq!(ids("SELECT IF(id > 2, c, 0) FROM b ORDER BY id"), "0 0 a  x");
        assert_eq!(ids("SELECT k FROM (SELECT id, IF(id > 2, c, 0) k FROM b) q ORDER BY id"), "0 0 a  x");
        assert_eq!(ids("SELECT k FROM (SELECT 7 k UNION ALL SELECT c FROM b WHERE id = 4) q"), "7 x");
        assert_eq!(ids("SELECT COUNT(*) FROM (SELECT c FROM b WHERE id < 3 UNION SELECT 'A') q"), "1");
        let kind = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
            select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::default(), &sess()).unwrap().columns[0].kind.clone()
        };
        assert!(matches!(kind("SELECT COALESCE(n, 0) FROM b"), Some(Kind::Dec { scale: 0, .. })));
        assert!(!matches!(kind("SELECT COALESCE(n, n) FROM b"), Some(Kind::Dec { .. })));
        assert!(matches!(kind("SELECT n FROM b UNION ALL SELECT CAST(0 AS SIGNED)"), Some(Kind::Dec { scale: 0, .. })));
    }

    #[test]
    fn a_view_whose_column_is_gone_is_not_read_from_outside() {
        let mut db = Mem::default();
        for sql in ["CREATE TABLE p (id INT PRIMARY KEY, v INT)", "CREATE TABLE q (id INT PRIMARY KEY, v INT)", "INSERT INTO p VALUES (1, 1), (2, 2)", "INSERT INTO q VALUES (1, 5), (2, 6)",
            "CREATE VIEW item AS SELECT id, v FROM p", "CREATE VIEW cond AS SELECT id FROM p WHERE v > 0", "CREATE VIEW deep AS SELECT x.id FROM p x WHERE EXISTS (SELECT 1 FROM q WHERE q.id = x.id AND x.v > 0)",
            "CREATE VIEW over AS SELECT id FROM cond", "CREATE VIEW fine AS SELECT id + 1 n, COUNT(*) c FROM (SELECT id FROM p UNION SELECT id FROM q ORDER BY id) d GROUP BY n HAVING c > 0 ORDER BY n",
            "CREATE VIEW side AS SELECT q.id, l.m FROM q JOIN LATERAL (SELECT MAX(p.id) m FROM p WHERE p.id <= q.id) l ON l.m = q.id"] {
            run(&mut db, sql).unwrap();
        }
        run(&mut db, "ALTER TABLE p RENAME COLUMN v TO w").unwrap();
        for of in ["item", "cond", "deep", "over"] {
            for sql in [format!("SELECT * FROM {}", of), format!("SELECT id FROM q WHERE id IN (SELECT id FROM {})", of), format!("SELECT id FROM q WHERE EXISTS (SELECT 1 FROM {} i WHERE i.id = q.id)", of)] {
                assert!(q_err(&db, &sql).contains("references invalid table"), "{}: {}", sql, q_err(&db, &sql));
            }
            for sql in [format!("DELETE FROM q WHERE id IN (SELECT id FROM {})", of), format!("UPDATE q SET v = 9 WHERE id IN (SELECT id FROM {})", of)] {
                let e = run(&mut db, &sql).map(|_| ()).unwrap_err();
                assert!(e.contains("references invalid table"), "{}: {}", sql, e);
            }
        }
        for of in ["fine", "side", "q"] {
            q(&db, &format!("SELECT * FROM {}", of));
        }
    }

    /// WITH after a table's name is no alias: WITH ... CHECK OPTION.
    #[test]
    fn a_check_option_right_after_a_table() {
        let mut db = Mem::default();
        run(&mut db, "CREATE TABLE r (id INT PRIMARY KEY, x INT)").unwrap();
        for (check, shown) in [("WITH CHECK OPTION", "CASCADED"), ("WITH CASCADED CHECK OPTION", "CASCADED"), ("WITH LOCAL CHECK OPTION", "LOCAL"), ("", "NONE")] {
            for from in ["r", "r a", "r AS a"] {
                run(&mut db, &format!("CREATE OR REPLACE VIEW v AS SELECT x FROM {} {}", from, check)).unwrap();
                assert_eq!(q(&db, "SELECT CHECK_OPTION FROM information_schema.VIEWS")[0][0], shown, "{} {}", from, check);
            }
            // (And ALTER VIEW does not keep it.)
            run(&mut db, "ALTER VIEW v AS SELECT x FROM r").unwrap();
            assert_eq!(q(&db, "SELECT CHECK_OPTION FROM information_schema.VIEWS")[0][0], "NONE");
        }
        assert!(crate::parse_script("SELECT x FROM r WITH").is_err());
    }

    #[test]
    fn a_definer_said_as_current_user_with_brackets() {
        let mut db = Mem::default();
        run(&mut db, "CREATE TABLE r (id INT PRIMARY KEY, x INT)").unwrap();
        for sql in ["CREATE DEFINER=CURRENT_USER() VIEW v AS SELECT x FROM r", "CREATE OR REPLACE DEFINER = CURRENT_USER ( ) SQL SECURITY INVOKER VIEW v AS SELECT x FROM r", "ALTER DEFINER=CURRENT_USER() VIEW v AS SELECT id FROM r"] {
            run(&mut db, sql).unwrap();
            assert!(q(&db, "SHOW CREATE VIEW v")[0][1].contains("DEFINER=`root`@`%`"), "{}", sql);
        }
        // (No view: a routine whose text has the word.)
        run(&mut db, "CREATE DEFINER=CURRENT_USER() FUNCTION f() RETURNS INT RETURN (SELECT 1 AS view)").unwrap();
        assert!(q(&db, "SHOW CREATE FUNCTION f")[0][2].starts_with("CREATE DEFINER=`root`@`%` FUNCTION"));
        run(&mut db, "CREATE DEFINER=CURRENT_USER() PROCEDURE p() SELECT 1 AS view").unwrap();
        assert!(q(&db, "SHOW CREATE PROCEDURE p")[0][2].starts_with("CREATE DEFINER=`root`@`%` PROCEDURE"));
    }

    /// ALTER VIEW keeps the definer, the SQL SECURITY and the ALGORITHM it
    /// does not name; CREATE OR REPLACE VIEW starts anew (all as MySQL 8.0).
    #[test]
    fn alter_view_keeps_what_it_does_not_name() {
        for (made, was) in [("ALGORITHM=TEMPTABLE DEFINER='own'@'%' SQL SECURITY INVOKER", ["TEMPTABLE", "`own`@`%`", "INVOKER"]), ("ALGORITHM=MERGE DEFINER='own'@'10.%'", ["MERGE", "`own`@`10.%`", "DEFINER"]), ("", ["UNDEFINED", "`root`@`%`", "DEFINER"])] {
            for (verb, said, now) in [
                ("ALTER", "", [None, None, None]),
                ("ALTER", "DEFINER='x'@'%'", [None, Some("`x`@`%`"), None]),
                ("ALTER", "DEFINER=CURRENT_USER", [None, Some("`root`@`%`"), None]),
                ("ALTER", "DEFINER=CURRENT_USER() SQL SECURITY INVOKER", [None, Some("`root`@`%`"), Some("INVOKER")]),
                ("ALTER", "SQL SECURITY DEFINER", [None, None, Some("DEFINER")]),
                ("ALTER", "SQL SECURITY INVOKER", [None, None, Some("INVOKER")]),
                ("ALTER", "ALGORITHM=MERGE", [Some("MERGE"), None, None]),
                ("ALTER", "ALGORITHM=TEMPTABLE", [Some("TEMPTABLE"), None, None]),
                // (UNDEFINED is what it says when nothing is said.)
                ("ALTER", "ALGORITHM=UNDEFINED", [None, None, None]),
                ("CREATE OR REPLACE", "", [Some("UNDEFINED"), Some("`root`@`%`"), Some("DEFINER")]),
                ("CREATE OR REPLACE", "SQL SECURITY INVOKER", [Some("UNDEFINED"), Some("`root`@`%`"), Some("INVOKER")]),
            ] {
                let mut db = Mem::default();
                run(&mut db, "CREATE TABLE r (id INT PRIMARY KEY, x INT)").unwrap();
                run(&mut db, &format!("CREATE {} VIEW v (n) AS SELECT id FROM r", made)).unwrap();
                run(&mut db, &format!("{} {} VIEW v AS SELECT x FROM r", verb, said)).unwrap();
                let [a, d, s] = [0, 1, 2].map(|i| now[i].unwrap_or(was[i]));
                let shown = q(&db, "SHOW CREATE VIEW v")[0][1].clone();
                assert!(shown.starts_with(&format!("CREATE ALGORITHM={} DEFINER={} SQL SECURITY {} VIEW `v` AS SELECT x FROM r", a, d, s)), "{} {} of {}: {}", verb, said, made, shown);
            }
        }
    }

    #[test]
    fn a_column_in_a_view_stays_the_one_of_its_table() {
        let mut db = Mem::default();
        for sql in ["CREATE TABLE p (id INT PRIMARY KEY, v INT)", "CREATE TABLE r (id INT PRIMARY KEY, v INT, x INT)", "INSERT INTO p VALUES (1, 1), (2, 0)", "INSERT INTO r VALUES (1, 0, 1), (2, 1, 0)",
            "CREATE VIEW mine AS SELECT id FROM r WHERE id IN (SELECT id FROM p WHERE v > 0)", "CREATE VIEW outer_one AS SELECT id FROM r WHERE id IN (SELECT id FROM p WHERE x > 0)",
            "CREATE VIEW called AS SELECT d.`v + 1` n, `x + 1` FROM (SELECT v + 1, x + 1 FROM r) d"] {
            run(&mut db, sql).unwrap();
        }
        let all = |db: &Mem| [q(db, "SELECT * FROM mine"), q(db, "SELECT * FROM outer_one"), q(db, "SELECT * FROM called ORDER BY n")];
        let was = all(&db);
        assert_eq!((was[0].as_slice(), was[1].as_slice()), (&[vec!["1".to_string()]][..], &[vec!["1".to_string()]][..]));
        // p has an x now too, and it is another one.
        run(&mut db, "ALTER TABLE p ADD COLUMN x INT DEFAULT 1").unwrap();
        assert_eq!(all(&db), was);
        // p has no v any more; r's is not taken for it.
        run(&mut db, "ALTER TABLE p RENAME COLUMN v TO w").unwrap();
        assert!(q_err(&db, "SELECT * FROM mine").contains("references invalid table"));
        assert_eq!(q(&db, "SHOW CREATE VIEW mine")[0][1].matches("WHERE v > 0").count(), 1);
    }

    #[test]
    fn a_name_that_an_item_of_a_view_has_too() {
        // As MySQL: what each reads, and whether it stands on g's x.
        for (sql, want, on_x) in [("SELECT a AS x, COUNT(*) n FROM g GROUP BY x", "10,1 10,2 1,1", true), ("SELECT a AS y, COUNT(*) n FROM g GROUP BY y", "10,2 5,1 1,1", false),
            ("SELECT a AS x FROM g ORDER BY x DESC, id", "10 10 5 1", false), ("SELECT a AS x FROM g ORDER BY x + 0 DESC, id", "1 10 5 10", true), ("SELECT a AS y FROM g ORDER BY y + 0, id", "1 5 10 10", false), ("SELECT a AS x FROM g ORDER BY -1 * (SELECT MAX(k.x) FROM g k WHERE k.x = g.x), id LIMIT 3", "1 10 5", true),
            ("SELECT a AS x FROM g HAVING x > 1", "10 10 5", false), ("SELECT a AS x, COUNT(*) m FROM g GROUP BY a HAVING MAX(x) > 1", "10,2 5,1 1,1", true), ("SELECT a AS y, COUNT(*) m FROM g GROUP BY a HAVING MAX(y) > 1", "10,2 5,1", false),
            ("SELECT a AS x, COUNT(*) OVER (PARTITION BY x) r FROM g", "10,1 10,2 5,2 1,1", true), ("SELECT a AS x FROM g UNION SELECT 9 ORDER BY x", "1 5 9 10", false)] {
            let mut db = Mem::default();
            for sql in ["CREATE TABLE g (id INT PRIMARY KEY, a INT, x INT)", "INSERT INTO g VALUES (1, 10, 1), (2, 10, 2), (3, 5, 2), (4, 1, 7)", &format!("CREATE VIEW v AS {}", sql)] {
                run(&mut db, sql).unwrap();
            }
            if sql.contains(" ORDER BY x DESC") {
                assert_eq!(q(&db, "SELECT x FROM v LIMIT 2"), [["10"], ["10"]]);
                assert_eq!(q(&db, "SELECT x FROM v ORDER BY x LIMIT 1"), [["1"]]);
            }
            let sorted = |rows: Vec<Vec<String>>| {
                let mut r: Vec<String> = rows.into_iter().map(|r| r.join(",")).collect();
                if !sql.contains("ORDER BY") {
                    r.sort();
                }
                r
            };
            let want = sorted(want.split(' ').map(|r| vec![r.to_string()]).collect());
            assert_eq!(sorted(q(&db, "SELECT * FROM v")), want, "{}", sql);
            run(&mut db, "ALTER TABLE g DROP COLUMN x").unwrap();
            match on_x {
                true => assert!(q_err(&db, "SELECT * FROM v").contains("references invalid table"), "{}", sql),
                false => assert_eq!(sorted(q(&db, "SELECT * FROM v")), want, "{}", sql),
            }
            if !on_x && !sql.contains("GROUP BY y") {
                // (An item's name stays the item, but in GROUP BY.)
                run(&mut db, "ALTER TABLE g ADD COLUMN y INT, ADD COLUMN x INT").unwrap();
                assert_eq!(sorted(q(&db, "SELECT * FROM v")), want, "{}", sql);
            }
        }
    }

    #[test]
    fn a_with_query_does_not_see_the_statement_after_it() {
        let mut db = Mem::default();
        for sql in ["CREATE TABLE p (id INT PRIMARY KEY, z INT)", "CREATE TABLE r (id INT PRIMARY KEY, v INT)", "INSERT INTO p VALUES (1, 1), (2, 2)", "INSERT INTO r VALUES (1, 1), (2, 1), (3, 2)"] {
            run(&mut db, sql).unwrap();
        }
        let deep = "WITH c AS (SELECT id FROM r WHERE EXISTS (SELECT 1 FROM r x WHERE x.id = r.id AND x.v = z))";
        for with in ["WITH c AS (SELECT id FROM r WHERE z = 1)", "WITH c AS (SELECT id FROM r WHERE p.z = 1)", deep] {
            assert!(q_err(&db, &format!("{} SELECT id FROM p WHERE id IN (SELECT id FROM c)", with)).contains("nknown column"), "{}", with);
            for then in ["DELETE FROM p", "UPDATE p SET z = 9"] {
                let e = run(&mut db, &format!("{} {} WHERE id IN (SELECT id FROM c)", with, then)).map(|_| ()).unwrap_err();
                assert!(e.contains("nknown column"), "{} {}: {}", with, then, e);
            }
        }
        // One in the subquery sees the row around that, but not of the query
        // between, also when it is read further in.
        run(&mut db, "CREATE TABLE o (id INT PRIMARY KEY, y INT)").unwrap();
        run(&mut db, "INSERT INTO o VALUES (1, 1), (2, 2)").unwrap();
        for (body, want) in [("SELECT id FROM r WHERE z = 1", None), ("SELECT id FROM r WHERE p.z = 1", None), ("SELECT id FROM r WHERE y = 1", Some("1")), ("SELECT id FROM r WHERE EXISTS (SELECT 1 FROM r x WHERE x.id = r.id AND x.v = y)", Some("1")),
            ("SELECT id FROM r WHERE EXISTS (SELECT 1 FROM r x WHERE x.v = z)", None), ("SELECT id FROM r WHERE EXISTS (SELECT 1 FROM r x WHERE x.v = z AND x.v = y)", None), ("SELECT MAX(id) id FROM r WHERE v = y", Some("2"))] {
            for then in ["SELECT p.id FROM p WHERE p.id IN (SELECT id FROM c)", "SELECT p.id FROM p WHERE EXISTS (SELECT 1 FROM p k WHERE k.id = p.id AND k.id IN (SELECT id FROM c))", "SELECT p.id FROM p WHERE p.id IN (WITH e AS (SELECT id FROM c) SELECT id FROM e)", "SELECT p.id FROM p, LATERAL (SELECT id FROM c WHERE c.id = p.id) l"] {
                let sql = format!("SELECT id FROM o WHERE id IN (WITH c AS ({}) {})", body, then);
                match want {
                    None => assert!(q_err(&db, &sql).contains("nknown column"), "{}", sql),
                    Some("1") => assert_eq!(q(&db, &sql), [["1"]], "{}", sql),
                    Some(_) => assert_eq!(q(&db, &sql), Vec::<Vec<String>>::new(), "{}", sql),
                }
            }
        }
        assert_eq!(q(&db, "SELECT id FROM p WHERE id IN (WITH c AS (SELECT id FROM r WHERE z = 1) SELECT id FROM c)"), [["1"]]);
        assert_eq!(q(&db, "SELECT p.id, l.m FROM p, LATERAL (WITH c AS (SELECT MAX(id) m FROM r WHERE r.v = p.z) SELECT m FROM c) l ORDER BY 1"), [["1", "2"], ["2", "3"]]);
        assert_eq!(q(&db, "SELECT id FROM p WHERE EXISTS (WITH c AS (SELECT id FROM r WHERE r.id = p.id) SELECT * FROM c) ORDER BY id"), [["1"], ["2"]]);
    }

    #[test]
    fn views() {
        let mut db = Mem::default();
        for sql in [
            "CREATE TABLE t (id INT PRIMARY KEY, g INT, n VARCHAR(10), KEY (g))",
            "INSERT INTO t VALUES (1,1,'a'),(2,1,'b'),(3,2,'c'),(4,NULL,'d')",
            "CREATE VIEW v AS SELECT * FROM t WHERE id < 4",
            "CREATE VIEW c (k, many) AS SELECT g, COUNT(*) FROM t GROUP BY g ORDER BY g",
            "CREATE DEFINER = 'x'@'%' SQL SECURITY INVOKER VIEW w AS SELECT v.id, UPPER(n) un, g + 1 h FROM v",
            // (`*` stays what it was.)
            "ALTER TABLE t ADD COLUMN more INT DEFAULT 9 FIRST",
        ] {
            run(&mut db, sql).unwrap_or_else(|e| panic!("{}: {}", sql, e));
        }
        let ask = |db: &Mem, sql: &str| q(db, sql).into_iter().map(|r| r.join(",")).collect::<Vec<_>>().join(" ");
        assert_eq!(ask(&db, "SELECT * FROM v ORDER BY id DESC"), "3,2,c 2,1,b 1,1,a");
        assert_eq!(ask(&db, "SELECT many FROM c WHERE k = 1"), "2");
        assert_eq!(ask(&db, "SELECT x.un, x.h FROM w x WHERE x.id > 1 AND h = 2"), "B,2");
        assert_eq!(ask(&db, "SELECT id AS h FROM w ORDER BY h DESC LIMIT 1"), "3");
        assert_eq!(ask(&db, "SELECT h, COUNT(*) FROM w GROUP BY h HAVING COUNT(*) > 1"), "2,2");
        assert_eq!(ask(&db, "SELECT a.id, b.id FROM v a JOIN v b ON b.id = a.id + 1 ORDER BY 1"), "1,2 2,3");
        assert_eq!(ask(&db, "SELECT id FROM t WHERE EXISTS (SELECT 1 FROM w WHERE w.id = t.id AND w.h = 3)"), "3");
        // `*` over a join, `*` in a derived table: as they were (review of 30d8415).
        for sql in [
            "CREATE TABLE jt (id INT PRIMARY KEY, a INT)",
            "CREATE TABLE ju (id INT PRIMARY KEY, b INT)",
            "INSERT INTO jt VALUES (1,10)",
            "INSERT INTO ju VALUES (1,20)",
            "CREATE VIEW j1 (tid, a, uid, b) AS SELECT jt.*, ju.* FROM jt JOIN ju ON jt.id = ju.id ORDER BY a",
            "CREATE VIEW j2 AS SELECT * FROM (SELECT * FROM jt) q WHERE EXISTS (SELECT * FROM ju WHERE ju.id = q.id)",
            "ALTER TABLE jt ADD COLUMN b INT DEFAULT 9",
        ] {
            run(&mut db, sql).unwrap_or_else(|e| panic!("{}: {}", sql, e));
        }
        assert_eq!(ask(&db, "SELECT * FROM j1"), "1,10,1,20");
        assert_eq!(ask(&db, "SELECT x.uid, b FROM j1 x WHERE x.tid = 1"), "1,20");
        assert_eq!(ask(&db, "SELECT * FROM j2"), "1,10");
        let cat = Catalog::load(&db).unwrap();
        assert_eq!(cat.views.len(), 5);
        // Merged into the query: by its table's keys.
        let cat = Catalog::load(&db).unwrap();
        for (sql, few) in [("SELECT un FROM w WHERE id = 2", true), ("SELECT un FROM w WHERE un = 'B'", false), ("SELECT * FROM c WHERE k = 1", false)] {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
            assert_eq!(is_point_read(&sel, &cat, &sess()), few, "{}", sql);
        }
        // What reading it takes, and as whom.
        let Stmt::Select(sel) = crate::parse_script("SELECT 1 FROM t WHERE id IN (SELECT id FROM w)").unwrap().remove(0).stmt else { panic!() };
        let needs = crate::views::needs(&tables_read(&sel), &cat, &sess());
        let short: Vec<String> = needs.iter().map(|n| format!("{} {} {}", n.view, n.account.as_deref().unwrap_or("-"), n.table)).collect();
        assert_eq!(short, ["app.w - app.v", "app.v root@% app.t"]);
        run(&mut db, "CREATE VIEW g AS SELECT COUNT(*) c FROM t").unwrap();
        for (sql, why) in [
            ("CREATE VIEW v AS SELECT 1", "already exists"),
            ("CREATE TABLE v (id INT PRIMARY KEY)", "already exists"),
            ("CREATE OR REPLACE VIEW t AS SELECT 1", "is not VIEW"),
            ("CREATE OR REPLACE VIEW v AS SELECT * FROM v", "does not exist"),
            ("CREATE OR REPLACE VIEW v AS SELECT id FROM w", "does not exist"),
            ("CREATE VIEW z AS SELECT id, id FROM t", "Duplicate column name"),
            ("CREATE VIEW z AS SELECT @x", "variable"),
            ("CREATE VIEW z (a) AS SELECT id, g FROM t", "different column counts"),
            // (v is written through since M5.3; a grouped view is not.)
            ("INSERT INTO g VALUES (1)", "not insertable-into"),
            ("UPDATE g SET c = 1", "not updatable"),
            ("DELETE FROM g", "not updatable"),
            ("DROP VIEW t", "is not VIEW"),
            ("DROP VIEW nosuch", "Unknown table"),
        ] {
            let e = run(&mut db, sql).unwrap_err();
            assert!(e.contains(why), "{}: {}", sql, e);
        }
        run(&mut db, "DROP TABLE t").unwrap();
        assert!(q_err(&db, "SELECT * FROM w").contains("references invalid table"), "{}", q_err(&db, "SELECT * FROM w"));
        run(&mut db, "DROP VIEW IF EXISTS v, c, w, g, nosuch, j1, j2").unwrap();
        assert!(Catalog::load(&db).unwrap().views.is_empty());
    }

    #[test]
    fn window_functions() {
        let mut db = Mem::default();
        run(&mut db, "CREATE TABLE w (id INT PRIMARY KEY, g INT, x INT, d DECIMAL(6,2), dt DATETIME, KEY (g))").unwrap();
        run(&mut db, "INSERT INTO w VALUES (1,1,5,1.5,'2026-01-01'),(2,1,5,2.25,'2026-01-02'),(3,2,NULL,3,'2026-01-03'),(4,2,7,NULL,'2026-01-03 12:00:00'),(5,2,-3,0.01,'2026-02-01'),(6,NULL,7,9,NULL)").unwrap();
        // One column of a query, NULL as it is shown.
        let c = |sql: &str| q(&db, sql).into_iter().map(|r| r.last().unwrap().clone()).collect::<Vec<_>>().join(" ");
        let null = c("SELECT NULL");
        let same = |sql: &str, want: &str| assert_eq!(c(sql), want.replace('~', &null), "{}", sql);
        // (As MySQL 8.0.45 answers them.)
        same("SELECT id, RANK() OVER (ORDER BY x) r FROM w ORDER BY id", "3 3 1 5 2 5");
        same("SELECT id, NTILE(4) OVER (ORDER BY x, id) r FROM w ORDER BY id", "2 2 1 3 1 4");
        same("SELECT id, LAG(d, 1, 0) OVER (PARTITION BY g ORDER BY id) r FROM w ORDER BY id", "0.00 1.50 0.00 3.00 ~ 0.00");
        same("SELECT id, SUM(x) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING) r FROM w ORDER BY id", "~ 5 10 5 7 4");
        same("SELECT id, MIN(x) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) r FROM w ORDER BY id", "5 5 5 -3 -3 -3");
        same("SELECT id, SUM(id) OVER (ORDER BY x DESC RANGE BETWEEN 2 PRECEDING AND CURRENT ROW) r FROM w ORDER BY id", "13 13 3 10 5 10");
        same("SELECT id, COUNT(*) OVER (ORDER BY dt DESC RANGE BETWEEN INTERVAL 1 DAY PRECEDING AND INTERVAL 2 DAY FOLLOWING) r FROM w ORDER BY id", "2 3 4 3 1 1");
        same("SELECT g, SUM(SUM(x)) OVER (ORDER BY g) r FROM w GROUP BY g ORDER BY g", "7 17 21");
        same("SELECT id, SUM(x) OVER (w ORDER BY id) r FROM w WINDOW w AS (PARTITION BY g) ORDER BY id", "5 10 ~ 7 4 7");
        same("SELECT q.id FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY x DESC, id) n FROM w) q WHERE q.n = 1 ORDER BY id", "1 4 6");
        same("SELECT id FROM w ORDER BY ROW_NUMBER() OVER (ORDER BY id DESC) LIMIT 2", "6 5");
        for (sql, why) in [
            ("SELECT id FROM w WHERE ROW_NUMBER() OVER () = 1", "in this context"),
            ("SELECT SUM(ROW_NUMBER() OVER ()) FROM w", "in this context"),
            ("SELECT ROW_NUMBER() OVER () r FROM w HAVING r = 1", "in this context"),
            ("SELECT SUM(x) OVER (RANGE 1 PRECEDING) FROM w", "exactly one ORDER BY"),
            ("SELECT NTILE(0) OVER () FROM w", "Incorrect arguments to ntile"),
            ("SELECT ROW_NUMBER() OVER (ORDER BY nosuch) FROM w", "Unknown column"),
        ] {
            assert!(q_err(&db, sql).contains(why), "{}: {}", sql, q_err(&db, sql));
        }
        for sql in ["SELECT ROW_NUMBER() FROM w", "SELECT RANK() OVER w FROM w", "SELECT LAG(x, -1) OVER () FROM w", "SELECT SUM(DISTINCT x) OVER () FROM w", "SELECT SUM(x) OVER (ROWS -1 PRECEDING) FROM w"] {
            assert!(crate::parse_script(sql).is_err(), "{}", sql);
        }
    }

    #[test]
    fn variance_merges_across_threads() {
        let db = Mem::default();
        run(&db, "CREATE TABLE v (id INT PRIMARY KEY, g INT, x DOUBLE)").unwrap();
        for i in 0..500 {
            run(&db, &format!("INSERT INTO v VALUES ({}, {}, {})", i, i % 3, (i * 37 % 101) as f64 * 0.5 + 1e6)).unwrap();
        }
        let sql = "SELECT g, VAR_POP(x), STDDEV_SAMP(x) FROM v GROUP BY g";
        let cat = Catalog::load(&db).unwrap();
        let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { unreachable!() };
        let go = |rd: &dyn Reader| select(&sel, &cat, rd, &mut Ctx::default(), &sess()).unwrap().rows;
        let (one, split) = (go(&db), go(&Split(&db, false.into())));
        assert_eq!(one.len(), 3);
        for (a, b) in one.iter().zip(split.iter()) {
            for (x, y) in a.iter().zip(b.iter()) {
                let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
                assert!((x - y).abs() <= 1e-9 * x.abs().max(1.0), "{} vs {}", x, y);
            }
        }
    }

    /// Migrations ask with SHOW whether a column is there: a filter that is
    /// not applied answers "yes" to all of them, and they change nothing.
    #[test]
    fn show_applies_its_filter() {
        let db = Mem::default();
        run(&db, "CREATE TABLE u (id INT PRIMARY KEY, name CHAR(9) BINARY, age INT)").unwrap();
        run(&db, "CREATE UNIQUE INDEX u_name ON u (name(4), age DESC) ALGORITHM=INPLACE").unwrap();
        let show = |q: &str| -> Result<Vec<String>, String> {
            let Stmt::Show(sh) = crate::parse_script(q).unwrap().remove(0).stmt else { panic!() };
            Ok(show_stmt(&sh, &Catalog::load(&db).unwrap(), &db, &sess())?.rows.into_iter().map(|r| r[0].to_text().unwrap()).collect())
        };
        for (q, want) in [
            ("SHOW COLUMNS FROM u LIKE 'nope'", vec![]),
            ("SHOW COLUMNS FROM u LIKE 'A%'", vec!["age"]),
            ("SHOW FULL COLUMNS FROM u WHERE Field = 'name' OR `Key` = 'PRI'", vec!["id", "name"]),
            ("DESCRIBE u age", vec!["age"]),
            ("SHOW INDEX FROM u WHERE Column_name = 'name' AND Non_unique = 1", vec![]),
            ("SHOW INDEX FROM u WHERE Key_name = 'u_name'", vec!["u", "u"]),
            ("SHOW TABLES WHERE Tables_in_app = 'x'", vec![]),
            ("SHOW DATABASES LIKE 'ap_'", vec!["app"]),
        ] {
            assert_eq!(show(q).unwrap(), want, "{}", q);
        }
        assert!(show("SHOW COLUMNS FROM u WHERE nope = 1").unwrap_err().contains("Unknown column"));
        assert_eq!(show("SHOW COLUMNS FROM u WHERE information_schema.COLUMNS.Field = 'nope'"), Ok(vec![]));
        for (of, name) in [("COLUMNS", "x.Field"), ("COLUMNS", "information_schema.columns.Field"), ("INDEX", "STATISTICS.Key_name")] {
            assert_eq!(show(&format!("SHOW {} FROM u WHERE {} = 1", of, name)), Err(format!("Unknown column '{}' in 'where clause'", name)));
        }
        assert!(show("SHOW TABLES WHERE nope = 1").is_err());
        run(&db, "DROP INDEX u_name ON u").unwrap();
        assert_eq!(show("SHOW INDEX FROM u").unwrap().len(), 1);
        assert!(run(&db, "DROP INDEX u_name ON u").is_err());
    }

    /// TRUNCATE and DROP leave the rows for `sweep`, which clears them all
    /// and nothing else, also from a view of the middle of it.
    #[test]
    fn rows_of_a_dropped_table_are_cleared_later() {
        let db = Mem::default();
        run(&db, "CREATE TABLE a (id INT PRIMARY KEY AUTO_INCREMENT, v INT, KEY (v))").unwrap();
        run(&db, "CREATE TABLE b (id INT PRIMARY KEY, v INT)").unwrap();
        for i in 0..5 {
            let rows = |o: i32| (0..500).map(|n| format!("({},1)", i * 500 + n + o)).collect::<Vec<_>>().join(",");
            run(&db, &format!("INSERT INTO a VALUES {}", rows(1))).unwrap();
            run(&db, &format!("INSERT INTO b VALUES {}", rows(1))).unwrap();
        }
        let ids = |db: &Mem| db.0.borrow().keys().map(|k| u32::from_be_bytes(k[..4].try_into().unwrap())).filter(|i| *i > 0).fold(BTreeMap::new(), |mut m, i| { *m.entry(i).or_insert(0) += 1; m });
        assert_eq!(ids(&db), BTreeMap::from([(1, 5000), (2, 2500)]));
        run(&db, "TRUNCATE a").unwrap();
        assert_eq!(q(&db, "SELECT COUNT(*) FROM a"), [["0"]]);
        run(&db, "INSERT INTO a (v) VALUES (7)").unwrap();
        assert_eq!(q(&db, "SELECT id, v FROM a"), [["1", "7"]]);
        let sweep = |db: &Mem| {
            let (b, o) = crate::ddl::sweep(db);
            for (k, v) in b.changes {
                match v {
                    Some(v) => db.0.borrow_mut().insert(k, v),
                    None => db.0.borrow_mut().remove(&k),
                };
            }
            o.affected
        };
        let n = sweep(&db);
        assert!(n > 0 && n <= 2000, "{}", n);
        run(&db, "DROP TABLE b").unwrap();
        while sweep(&db) > 0 {}
        assert_eq!(ids(&db), BTreeMap::from([(3, 2)]));
        // (The last sweep of a table may find nothing but the note of it.)
        assert!(db.0.borrow().keys().all(|k| k[..6] != [0; 6] || k[6] != b'G'));
        assert_eq!(q(&db, "SELECT id, v FROM a"), [["1", "7"]]);
        // Rows of 1 MiB: some at a time only.
        for i in 0..12u8 {
            db.0.borrow_mut().insert([&9u32.to_be_bytes()[..], &[0, 0, i]].concat(), vec![7; 1 << 20]);
        }
        db.0.borrow_mut().insert(catalog_dropped_key(9), vec![]);
        let mut all = 0;
        loop {
            match sweep(&db) {
                0 => break,
                n => {
                    assert!(n <= 5, "{} MiB at once", n);
                    all += n;
                }
            }
        }
        assert_eq!((all, ids(&db)), (12, BTreeMap::from([(3, 2)])));
        // Small rows, then large ones: a reader that lends row by row is
        // not asked for more than the limit and one row.
        struct Lends<'a>(&'a Mem, std::cell::Cell<usize>);
        impl Reader for Lends<'_> {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
                self.0.get(k)
            }
            fn scan(&self, a: &[u8], b: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                let page = self.0.scan(a, b, n);
                self.1.set(self.1.get() + page.iter().map(|(_, v)| v.len()).sum::<usize>());
                page
            }
            fn visit(&self, a: &[u8], b: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
                for (k, v) in self.0 .0.borrow().range(a.to_vec()..b.to_vec()) {
                    self.1.set(self.1.get() + v.len());
                    if !f(k, v) {
                        return;
                    }
                }
            }
        }
        for i in 0..421u32 {
            db.0.borrow_mut().insert([&9u32.to_be_bytes()[..], &[0, 0], &i.to_be_bytes()].concat(), vec![7; if i < 341 { 1 } else { 256 << 10 }]);
        }
        db.0.borrow_mut().insert(catalog_dropped_key(9), vec![]);
        loop {
            let rd = Lends(&db, std::cell::Cell::new(0));
            let (b, o) = crate::ddl::sweep(&rd);
            assert!(rd.1.get() <= (4 << 20) + (256 << 10), "{} bytes in one step", rd.1.get());
            for (k, v) in b.changes {
                match v {
                    Some(v) => db.0.borrow_mut().insert(k, v),
                    None => db.0.borrow_mut().remove(&k),
                };
            }
            if o.affected == 0 {
                break;
            }
        }
        assert_eq!(ids(&db), BTreeMap::from([(3, 2)]));
    }
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod reuse_tests;

#[cfg(test)]
#[path = "jsontable_tests.rs"]
mod jsontable_tests;
