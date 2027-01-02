//! Joins: nested loops over the tables of a FROM, in the written order or in
//! a better one (doc 08 §6).
//!
//! What is fixed for the whole statement is worked out once per table
//! (`Step`): its conditions, and the key its rows are looked up by. A joined
//! table's rows come from that key, from the rows a key gave before
//! (`Seen`), or, with no key, from a table held in memory (`Buffer`).
//! `spread` joins the rows of one long table on several threads, all others
//! being held; `first` tries the orders that may need to read only a little.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Mutex;

use super::*;

/// One table's row in a joined row.
#[derive(Clone)]
pub(super) enum Cells<'b> {
    Own(Vec<Value>),
    /// From a table held for the whole statement.
    Lent(&'b [Value]),
    /// From the rows kept by key.
    Shared(Arc<Vec<Value>>),
}

impl std::ops::Deref for Cells<'_> {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        match self {
            Cells::Own(v) => v,
            Cells::Lent(v) => v,
            Cells::Shared(v) => v,
        }
    }
}

impl From<Vec<Value>> for Cells<'_> {
    fn from(v: Vec<Value>) -> Self {
        Cells::Own(v)
    }
}

impl Cells<'_> {
    pub(super) fn into_own(self) -> Vec<Value> {
        match self {
            Cells::Own(v) => v,
            Cells::Lent(v) => v.to_vec(),
            Cells::Shared(v) => v.to_vec(),
        }
    }
    /// To change it: a copy of its own, if it is not that already.
    pub(super) fn own(&mut self) -> &mut Vec<Value> {
        if !matches!(self, Cells::Own(_)) {
            *self = Cells::Own(self.to_vec());
        }
        match self {
            Cells::Own(v) => v,
            _ => unreachable!(),
        }
    }
}

/// A joined row to keep after the join is done.
pub(super) fn kept(row: &Row) -> Row<'static> {
    row.iter().map(|r| r.as_ref().map(|r| Cells::Own(r.to_vec()))).collect()
}

/// A value of a joined row, by table and column.
pub(super) fn cell<'r>(row: &'r Row, (si, c): (usize, usize)) -> &'r Value {
    row.get(si).and_then(|r| r.as_deref()).map_or(&Value::Null, |r| &r[c])
}

/// The table and column an expression is, if it is just that.
pub(super) fn cell_of(e: &Expr, sources: &Sources) -> Option<(usize, usize)> {
    match e {
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n),
        _ => None,
    }
}

/// The value of an expression, whose names were looked up before if it is a
/// plain column (`at`).
pub(super) fn value_at(e: &Expr, at: Option<(usize, usize)>, sources: &Sources, row: &Row, ctx: &mut Ctx) -> Result<Value, String> {
    match at {
        Some(at) => Ok(cell(row, at).clone()),
        None => eval(e, &|q, n| lookup(sources, row, q, n), ctx),
    }
}

/// A condition checked on every row.
enum Check {
    /// A comparison of columns and constants, decided as `eval` does.
    Cmp { pass: [bool; 3], a: Side, b: Side, mode: Option<TextMode> },
    Any(Expr),
}

enum Side {
    Cell((usize, usize)),
    Val(Value),
}

impl Side {
    fn of(e: &Expr, sources: &Sources) -> Option<Side> {
        match e {
            // (A number or a text, as the other side is.)
            e if crate::binfn::is_hex(e) => None,
            Expr::Lit(l) => Some(Side::Val(lit_value(l))),
            _ => cell_of(e, sources).map(Side::Cell),
        }
    }
    fn get<'r>(&'r self, row: &'r Row) -> &'r Value {
        match self {
            Side::Cell(at) => cell(row, *at),
            Side::Val(v) => v,
        }
    }
}

impl Check {
    fn new(e: &Expr, sources: &Sources, ctx: &Ctx) -> Check {
        let cmp = || {
            let Expr::Binary(op, a, b) = e else { return None };
            let pass = match op.as_str() {
                "=" => [false, true, false],
                "<>" => [true, false, true],
                "<" => [true, false, false],
                "<=" => [true, true, false],
                ">" => [false, false, true],
                ">=" => [false, true, true],
                _ => return None,
            };
            // (An illegal mix of collations is raised by the first row, if any.)
            let mode = crate::eval::mode_of(a, b, op, ctx).ok()?;
            Some(Check::Cmp { pass, a: Side::of(a, sources)?, b: Side::of(b, sources)?, mode })
        };
        cmp().unwrap_or_else(|| Check::Any(e.clone()))
    }

    fn passes(&self, sources: &Sources, row: &Row, ctx: &mut Ctx) -> Result<bool, String> {
        Ok(match self {
            Check::Cmp { pass, a, b, mode } => {
                let o = match (a.get(row), b.get(row)) {
                    (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
                    (Value::Text(x), Value::Text(y)) if x.is_ascii() && y.is_ascii() => Some(compare_ascii(x.as_bytes(), y.as_bytes(), *mode)),
                    (x, y) => crate::eval::compare_in(x, y, *mode),
                };
                o.is_some_and(|o| pass[(o as i8 + 1) as usize])
            }
            Check::Any(e) => truthy(&eval(e, &|q, n| lookup(sources, row, q, n), ctx)?),
        })
    }
}

/// The key a joined table's rows are looked up by, each time with other
/// values: what `plan_for` would work out again for every row before it.
struct Fast {
    /// The primary key (None) or an index.
    index: Option<usize>,
    /// Leading parts of the key: the column, and what it equals.
    parts: Vec<(usize, Expr, Option<(usize, usize)>)>,
    /// All of a unique key: one row at most.
    full: bool,
    /// The last part is text whose key keeps trailing spaces: the row must
    /// be looked for among those that differ in them.
    spaces: bool,
    /// That part is descending.
    down: bool,
}

/// What a `Fast` key is for one row.
enum Key {
    /// Equals nothing: a part is NULL, or a fraction where the column has
    /// whole numbers.
    Never,
    /// Not for this value (a text next to a number, say).
    Unfit,
    Bytes(Vec<u8>),
}

impl Fast {
    /// The best key of table `j` given by equalities with tables before it:
    /// one row's if there is one, else that with most parts.
    fn new(j: usize, conds: &[Expr], sources: &Sources, ctx: &Ctx) -> Option<Fast> {
        let t = &sources[j].def;
        let before = |e: &Expr| pure(e) && refs(e, sources).is_some_and(|r| r.iter().all(|&x| x < j));
        let eqs: Vec<(usize, &Expr, &Expr)> = conds.iter().filter_map(|c| {
            let Expr::Binary(op, a, b) = c else { return None };
            let mine = |e: &Expr| cell_of(e, sources).filter(|(si, _)| *si == j).map(|(_, c)| c);
            match (mine(a), mine(b)) {
                _ if op != "=" => None,
                (Some(c), _) if before(b) => Some((c, &**b, &**a)),
                (_, Some(c)) if before(a) => Some((c, &**a, &**b)),
                _ => None,
            }
        }).collect();
        // (Fixed by constants alone is not a join.)
        if !eqs.iter().any(|(_, e, _)| refs(e, sources).is_some_and(|r| !r.is_empty())) {
            return None;
        }
        let mut best: Option<Fast> = None;
        for (index, parts, unique) in std::iter::once((None, &t.pk, true)).chain(t.seen().map(|(i, ix)| (Some(i), &ix.parts, ix.unique))) {
            if !sources[j].hints[0].allows(index) { continue; }
            let mut got = Vec::new();
            let (mut spaces, mut down) = (false, false);
            for p in parts {
                let tk = join_text_key(&t.columns[p.col].kind);
                if spaces || p.prefix.is_some() || tk == TextKey::Never {
                    break;
                }
                let Some((_, e, mine)) = eqs.iter().find(|x| x.0 == p.col) else { break };
                // (As in `conditions`: a key of the bytes serves only a
                // comparison of the bytes.)
                if !crate::eval::serves(&t.columns[p.col].kind, &[mine, e], true, ctx) {
                    break;
                }
                got.push((p.col, (*e).clone(), cell_of(e, sources)));
                spaces = tk == TextKey::Spaces;
                down = p.desc;
            }
            let full = unique && !got.is_empty() && got.len() == parts.len();
            // (As many parts: that which more of them tie to a table before.)
            let ties = |parts: &[(usize, Expr, Option<(usize, usize)>)]| parts.iter().filter(|x| refs(&x.1, sources).is_some_and(|r| !r.is_empty())).count();
            if !got.is_empty() && best.as_ref().is_none_or(|b| (full, got.len(), ties(&got)) > (b.full, b.parts.len(), ties(&b.parts))) {
                best = Some(Fast { index, parts: got, full, spaces, down });
            }
        }
        best
    }

    fn key(&self, t: &TableDef, sources: &Sources, row: &Row, ctx: &mut Ctx) -> Key {
        let parts = match self.index {
            None => &t.pk,
            Some(i) => &t.indexes[i].parts,
        };
        let mut k = prefix(t.id, self.index.map_or(0, |i| t.indexes[i].id));
        for ((c, e, at), p) in self.parts.iter().zip(parts) {
            let made;
            // (A TIMESTAMP finds its own moment.)
            let own = if t.columns[*c].stamp { crate::zone::sought(e, &|q, n| lookup(sources, row, q, n)) } else { None };
            let v = match at {
                _ if own.is_some() => own.as_ref().expect("just looked"),
                Some(at) => cell(row, *at),
                None => match eval(e, &|q, n| lookup(sources, row, q, n), ctx) {
                    Ok(v) => {
                        made = v;
                        &made
                    }
                    Err(_) => return Key::Unfit,
                },
            };
            // (A time that is there twice: `conditions` asks for both.)
            if own.is_none() && t.columns[*c].stamp && crate::zone::later(v).is_some() {
                return Key::Unfit;
            }
            if v.is_null() {
                return Key::Never;
            }
            let kind = &t.columns[*c].kind;
            let fraction = match v {
                Value::Float(f) => f.is_finite() && f.fract() != 0.0,
                Value::Dec(m, s) => 10i128.checked_pow(u32::from(*s)).is_none_or(|p| m % p != 0) && *m != 0,
                Value::Big(n) => n.short().places() > 0,
                _ => false,
            };
            if fraction && matches!(kind, Kind::Int { .. }) {
                return Key::Never;
            }
            let tk = join_text_key(kind);
            if !matches!(tk, TextKey::No | TextKey::Exact) {
                let Some(f) = text_form(v, kind, None) else { return Key::Unfit };
                k.extend(turned(f, p.desc));
                if tk == TextKey::Same {
                    k.extend(turned(vec![0, 1], p.desc));
                }
            } else {
                let Some(v) = exact(v, kind) else { return Key::Unfit };
                key_encode(&mut k, &v, kind, None, p.desc);
            }
        }
        Key::Bytes(k)
    }

    /// Does the planner choose this key too?
    fn is(&self, p: &Plan) -> bool {
        p.index == self.index && p.score == (self.parts.len(), false, self.full)
    }

    /// The entries of a key, as `plan_from` has them.
    fn range(&self, k: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
        if !self.spaces {
            let end = prefix_end(&k);
            return (k, end);
        }
        let (from, to) = space_range(self.down);
        let end = to.map_or_else(|| prefix_end(&k), |t| [&k[..], &t].concat());
        ([k, from.unwrap_or_default()].concat(), end)
    }

    /// Show `f` the rows of a key.
    fn read(&self, t: &TableDef, k: Vec<u8>, pick: &Pick, rd: &dyn Reader, f: &mut dyn FnMut(&[u8], &mut Vec<Value>) -> Result<bool, String>) -> Result<(), String> {
        if !self.full || self.spaces {
            return scan_rows(t, Some(&Plan { index: self.index, ranges: vec![self.range(k)], score: (0, false, false), nulls: false, any: false }), pick, rd, f);
        }
        let k = match self.index {
            None => k,
            Some(_) => match rd.get(&k) {
                Some(pk) => row_key(t, &pk),
                None => return Ok(()),
            },
        };
        if let Some(b) = RowsBy::new(t, pick.need.as_deref(), rd).rd().get(&k).map(|b| pick.passes(&b).map(|p| p.then_some(b))).transpose()?.flatten() {
            pick.lend(|row| {
                pick.decode_into(&b, t.columns.len(), row)?;
                f(&k[6..], row)
            })?;
        }
        Ok(())
    }
}

/// The rows a table gave by key, for when the key comes again (many
/// readings, few devices). Given up if few do.
#[derive(Default)]
struct Seen {
    rows: HashMap<Vec<u8>, Vec<Arc<Vec<Value>>>>,
    bytes: usize,
    asked: usize,
    hits: usize,
    off: bool,
    charge: Charge,
}

impl Seen {
    fn keep(&mut self, k: Vec<u8>, rows: Vec<Arc<Vec<Value>>>) {
        let n = k.len() + 96 + rows.iter().map(|r| row_bytes(r) + 24).sum::<usize>();
        if self.bytes + n > RESULT_LIMIT.load(Ordering::Acquire) / 16 {
            return;
        }
        if self.charge.add(n).is_err() {
            // (Others need the memory: do without.)
            self.give_up();
            return;
        }
        self.bytes += n;
        self.rows.insert(k, rows);
    }
    fn give_up(&mut self) {
        *self = Seen { off: true, ..Seen::default() };
    }
}

/// Rows found by a key before the table may be held instead.
const MANY_FOUND: usize = if cfg!(test) { 40 } else { 2000 };
/// More rows than this for one key are not kept.
const FEW: usize = 64;

/// What is known of a joined table before any row is read.
pub(super) struct Step {
    /// All that can narrow its read, and what is checked once it is bound.
    pub conds: Vec<Expr>,
    pub here: Vec<Expr>,
    checks: Vec<Check>,
    /// The leading ones of `here` that are tested on the stored bytes.
    pick: Pick,
    tested: usize,
    fast: Option<Fast>,
    /// The planner agreed with `fast` (or did not) for some row.
    agreed: Cell<Option<bool>>,
    seen: RefCell<Seen>,
    /// Read from the store for this many rows of the tables before it.
    probed: Cell<u32>,
    /// At so many it is asked whether its rows are held from then on, and how
    /// many entries a key was thought to find, each time that it was asked.
    hold_at: Cell<u32>,
    thought: Cell<(f64, f64)>,
    /// Its rows, once held (None: an index narrows it by the tables before
    /// it, or it is too large).
    held: OnceCell<Option<Arc<Buffer>>>,
    /// Rows of the tables before it that no key served, and what is held for
    /// those.
    unkeyed: Cell<u32>,
    /// Rows found by a key so far; so many are reason to ask whether to hold
    /// the table (`spare`) instead, and whether that was done.
    found: Cell<usize>,
    ask: Cell<usize>,
    turned: Cell<bool>,
    spare: OnceCell<Option<Arc<Buffer>>>,
}

impl Step {
    /// One entry per row, disjoint ranges. This reduction needs no sort.
    pub(super) fn direct_ranges(&self, src: &Source, a: &anyof::AnyOf) -> bool {
        src.cover == Some(cover::Order::Either)
            && self.conds.len() == 1 && self.here.len() == 1
            && matches!(&self.pick.tests[..], [Test { op: TestOp::Intervals(_), .. }])
            && a.arms.len() == 1 && cover::serves(src, &a.arms[0])
    }

    #[cfg(test)]
    pub(super) fn fast_index(&self) -> Option<Option<usize>> {
        self.fast.as_ref().map(|f| f.index)
    }
}

/// A WHERE condition can be checked as soon as every table it reads is
/// there, unless one of them is LEFT JOINed (it may be NULL-extended later).
pub(super) fn at_levels(sources: &Sources, filter: &[Expr]) -> Vec<Option<usize>> {
    filter
        .iter()
        .map(|c| match refs(c, sources) {
            Some(r) if r.iter().all(|&x| !sources[x].outer) => Some(r.into_iter().max().unwrap_or(0)),
            _ => None,
        })
        .collect()
}

pub(super) fn steps(sources: &Sources, filter: &[Expr], ctx: &mut Ctx) -> Vec<Step> {
    let at = at_levels(sources, filter);
    (0..sources.len())
        .map(|j| {
            let src = &sources[j];
            let mut conds: Vec<Expr> = Vec::new();
            if let Some(on) = &src.on {
                conjuncts(on, &mut conds);
            }
            let here: Vec<Expr> = conds.iter().chain(filter.iter().zip(&at).filter(|(_, l)| **l == Some(j)).map(|(c, _)| c)).cloned().collect();
            conds.extend(src.narrow.iter().cloned());
            if !src.outer {
                conds.extend(filter.iter().cloned());
            }
            // (Tied to those before it by an `=`, its rows are found or held by
            // that: a key of a `<=>` beside it would find more, each time.)
            let before: Vec<usize> = (0..j).collect();
            if conds.iter().any(|c| matches!(c, Expr::Binary(op, ..) if op == "<=>")) && tied(&equalities(conds.iter(), sources), j, &before) {
                conds.retain(|c| !matches!(c, Expr::Binary(op, ..) if op == "<=>") || refs(c, sources).is_some_and(|r| r.iter().all(|&x| x == j)));
            }
            let (pick, tested) = Pick::new(j, here.iter(), sources, ctx);
            let checks = here.iter().map(|c| Check::new(c, sources, ctx)).collect();
            let fast = if j > 0 { Fast::new(j, &conds, sources, ctx) } else { None };
            Step { conds, here, checks, pick, tested, fast, agreed: Cell::new(None), seen: RefCell::default(), probed: Cell::new(0), hold_at: Cell::new(2), thought: Cell::new((0.0, 0.0)), held: OnceCell::new(), unkeyed: Cell::new(0), found: Cell::new(0), ask: Cell::new(MANY_FOUND), turned: Cell::new(false), spare: OnceCell::new() }
        })
        .collect()
}

/// Every joined row passing the WHERE; `emit` returns false to stop.
/// `stable`: always in the same order (it matters for a LIMIT).
pub(super) fn join_rows(sources: &Sources, filter: &[Expr], stable: bool, rd: &dyn Reader, ctx: &mut Ctx, emit: &mut dyn FnMut(&Row) -> Result<bool, String>) -> Result<(), String> {
    join_rows_from(sources, filter, stable, rd, None, ctx, emit)
}

pub(super) fn join_rows_from(sources: &Sources, filter: &[Expr], stable: bool, rd: &dyn Reader, from: Option<&From0>, ctx: &mut Ctx, emit: &mut dyn FnMut(&Row) -> Result<bool, String>) -> Result<(), String> {
    let steps = steps(sources, filter, ctx);
    if explain::on() {
        return explain::joins(sources, filter, &steps, None, rd, ctx);
    }
    run_steps(sources, filter, &steps, stable, rd, from, ctx, &mut |row| emit(row)).map(|_| ())
}

fn run_steps<'b>(sources: &'b Sources, filter: &[Expr], steps: &'b [Step], stable: bool, rd: &'b dyn Reader, from: Option<&'b From0<'b>>, ctx: &mut Ctx, emit: &mut dyn FnMut(&mut Row<'b>) -> Result<bool, String>) -> Result<bool, String> {
    let at = at_levels(sources, filter);
    // Last, the conditions not checked on the way (on LEFT JOINed tables).
    let last: Vec<Check> = filter.iter().zip(&at).filter(|(_, l)| l.is_none()).map(|(c, _)| Check::new(c, sources, ctx)).collect();
    let mut row: Row = vec![None; sources.len()];
    let jn = Joins { sources, steps, stable, rd, from, nth: Cell::new(0) };
    jn.run(0, 0, sources.len(), &mut row, ctx, &mut |row, ctx| {
        for c in &last {
            if !c.passes(sources, row, ctx)? {
                return Ok(true);
            }
        }
        emit(row)
    })
}

/// Steps for a table and one row before it, kept for one such row after
/// another: a subquery that reads the row outside as `column = its column`.
pub(super) struct Again {
    sources: Sources,
    steps: Vec<Step>,
}

impl Again {
    /// None: no key finds the rows.
    pub fn new(sources: Sources, filter: Vec<Expr>, ctx: &mut Ctx) -> Option<Again> {
        // (Each condition belongs to a step, or nothing would ask it.)
        if at_levels(&sources, &filter).iter().any(Option::is_none) {
            return None;
        }
        let steps = steps(&sources, &filter, ctx);
        steps[1].fast.as_ref()?;
        Some(Again { sources, steps })
    }

    /// Give `emit` each row that goes with `first`, until it says false.
    pub fn rows(&self, first: Vec<Value>, stable: bool, rd: &dyn Reader, ctx: &mut Ctx, emit: &mut dyn FnMut(&[Value], &mut Ctx) -> Result<bool, String>) -> Result<(), String> {
        let mut row: Row = vec![Some(first.into()), None];
        // The row before the table is given, not read: what is asked of it
        // alone, and what names no column (`AND 1 = 0`), is asked here.
        for c in &self.steps[0].checks {
            if !c.passes(&self.sources, &row, ctx)? {
                return Ok(());
            }
        }
        let jn = Joins { sources: &self.sources, steps: &self.steps, stable, rd, from: None, nth: Cell::new(0) };
        jn.run(1, 0, 2, &mut row, ctx, &mut |row, ctx| emit(row[1].as_deref().expect("bound"), ctx)).map(|_| ())
    }
}

/// The index that the conditions on table `j` alone read it by.
fn read_by(sources: &Sources, conds: &[Expr], j: usize, rd: &dyn Reader, ctx: &mut Ctx) -> Option<usize> {
    plan_for_cost(&sources[j], j, &own(j, conds, sources), sources, &vec![None; sources.len()], rd, ctx)?.index
}

/// Do nested loops read the rows of table `j` that go with one row in the
/// order of its primary key (or is it one row at most)?
fn pk_order(sources: &Sources, step: &Step, j: usize, rd: &dyn Reader, ctx: &mut Ctx) -> bool {
    // (Next to a padded _bin column, texts of several keys can be equal.)
    let padded = |c: &Check| matches!(c, Check::Cmp { mode: Some(TextMode::Exact { pad: true }), .. });
    if step.fast.as_ref().is_some_and(|f| f.spaces) && step.checks.iter().any(padded) {
        return false;
    }
    if step.fast.as_ref().is_some_and(|f| f.full) {
        return true;
    }
    let t = &sources[j].def;
    if read_by(sources, &step.conds, j, rd, ctx).is_some() {
        return false;
    }
    // Any key that starts with a column joined on may be chosen: only one
    // may be there, with nothing after what is joined on but the primary key.
    let mut joined = vec![false; t.columns.len()];
    for c in &step.conds {
        if !refs(c, sources).is_some_and(|r| r.iter().all(|&x| x == j)) {
            walk(c, &mut |e| match cell_of(e, sources) {
                Some((si, c)) if si == j => joined[c] = true,
                _ => {}
            });
        }
    }
    let led = |parts: &[Part]| parts.first().is_some_and(|p| joined[p.col]);
    !led(&t.pk) && t.seen().filter(|(_, ix)| led(&ix.parts)).all(|(i, ix)| step.fast.as_ref().is_some_and(|f| f.index == Some(i) && f.parts.len() == ix.parts.len() && ix.then_by_pk()))
}

/// How the first table is read, if not as its conditions say.
pub(super) struct From0<'t> {
    /// In the order of a key (backwards if true), about so many rows at first.
    pub ordered: Option<(Plan, bool, u64)>,
    /// Rows looked at, all tables together, before giving up. If it is
    /// `long`, those found in memory too: they may be far more.
    pub most: Cell<usize>,
    pub read: Cell<usize>,
    /// Asked then, once: is it to be given up? Else it goes on to the end.
    pub think: Option<&'t dyn Fn() -> bool>,
    /// Goes to the end, if it can: a table may be held on the way.
    pub long: bool,
}

impl From0<'_> {
    #[inline]
    fn one_more(&self) -> Result<(), String> {
        self.read.set(self.read.get() + 1);
        if self.read.get() > self.most.get() { self.enough() } else { Ok(()) }
    }

    #[cold]
    fn enough(&self) -> Result<(), String> {
        if self.think.is_none_or(|think| think()) {
            return Err(GAVE_UP.to_string());
        }
        self.most.set(usize::MAX);
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// Rows taken from memory, in any order of a join.
    pub(super) static HELD_ROWS: Cell<usize> = const { Cell::new(0) };
}

const GAVE_UP: &str = "too many rows for this order";

/// Nested loops over the tables of a FROM.
struct Joins<'a> {
    sources: &'a Sources,
    steps: &'a [Step],
    stable: bool,
    rd: &'a dyn Reader,
    from: Option<&'a From0<'a>>,
    /// Which row of the second table is bound, if it is held.
    nth: Cell<u32>,
}

/// The rows of a joined table that meet its own conditions, read once. The
/// next table's rows look theirs up by the columns they are joined on (a
/// hash join) instead of reading the table again for each.
pub(super) struct Buffer {
    rows: Held,
    /// The other side of each `column = value` it is joined on.
    pub probe: Vec<(Expr, Option<(usize, usize)>)>,
    modes: Vec<Option<TextMode>>,
    like: Vec<KeyKind>,
    /// First and last row with a key; `next`: the one after each.
    by_key: Index,
    next: Vec<u32>,
    /// Which of the table's checks its rows have passed already.
    done: Vec<bool>,
    /// Which are surely met by a row that was found by its key.
    keyed: Vec<bool>,
    _charge: Charge,
}

const END: u32 = u32::MAX;

/// A number of a row held: half of a `Value`, and nothing on the heap.
#[derive(Clone, Copy)]
enum Small {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    Dec(i64, u8),
}

impl Small {
    fn of(v: &Value) -> Option<Small> {
        Some(match v {
            Value::Null => Small::Null,
            Value::Int(n) => Small::Int(*n),
            Value::UInt(n) => Small::UInt(*n),
            Value::Float(n) => Small::Float(*n),
            Value::Dec(n, scale) => Small::Dec(i64::try_from(*n).ok()?, *scale),
            _ => return None,
        })
    }
    fn value(self) -> Value {
        match self {
            Small::Null => Value::Null,
            Small::Int(n) => Value::Int(n),
            Small::UInt(n) => Value::UInt(n),
            Small::Float(n) => Value::Float(n),
            Small::Dec(n, scale) => Value::Dec(n as i128, scale),
        }
    }
}

/// Rows held: the columns that the statement reads, one row after the other,
/// while they are all numbers; else as values, or once those are many, as
/// they are stored.
struct Held {
    /// Which columns `small` has of a row.
    cols: Vec<usize>,
    small: Vec<Small>,
    /// How many rows `small` has.
    thin: usize,
    plain: Vec<Vec<Value>>,
    packed: Vec<u8>,
    /// Where each packed row ends.
    ends: Vec<usize>,
    ncols: usize,
}

impl Held {
    fn new(ncols: usize, need: Option<&[bool]>) -> Held {
        let cols = (0..ncols).filter(|&i| need.is_none_or(|n| n.get(i) == Some(&true))).collect();
        Held { cols, small: Vec::new(), thin: 0, plain: Vec::new(), packed: Vec::new(), ends: Vec::new(), ncols }
    }
    fn len(&self) -> usize {
        self.thin + self.plain.len() + self.ends.len()
    }
    /// What row `i` of `small` is as values.
    fn wide(&self, i: usize, vals: &mut Vec<Value>) {
        if vals.len() != self.ncols {
            *vals = vec![Value::Null; self.ncols];
        }
        let w = self.cols.len();
        for (&c, v) in self.cols.iter().zip(&self.small[i * w..(i + 1) * w]) {
            vals[c] = v.value();
        }
    }
    /// Gives what the rows take more than before.
    fn push(&mut self, vals: Vec<Value>) -> usize {
        if self.plain.is_empty() && self.ends.is_empty() {
            let from = self.small.len();
            for &c in &self.cols {
                match Small::of(&vals[c]) {
                    Some(v) => self.small.push(v),
                    None => break,
                }
            }
            if self.small.len() == from + self.cols.len() {
                self.thin += 1;
                return self.cols.len() * std::mem::size_of::<Small>();
            }
            // Not only numbers: from here on as values.
            self.small.truncate(from);
            for i in 0..self.thin {
                let mut vals = Vec::new();
                self.wide(i, &mut vals);
                self.plain.push(vals);
            }
            let had = self.small.len() * std::mem::size_of::<Small>();
            (self.small, self.thin) = (Vec::new(), 0);
            self.plain.push(vals);
            return self.plain.iter().map(|r| row_bytes(r)).sum::<usize>() - had;
        }
        if self.ends.is_empty() {
            let n = row_bytes(&vals);
            self.plain.push(vals);
            return n;
        }
        let from = self.packed.len();
        self.packed.extend(crate::value::row_encode(&vals));
        self.ends.push(self.packed.len());
        self.packed.len() - from + 8
    }
    /// Pack them, those to come too; gives what they take then.
    fn pack(&mut self) -> usize {
        for vals in std::mem::take(&mut self.plain) {
            self.packed.extend(crate::value::row_encode(&vals));
            self.ends.push(self.packed.len());
        }
        self.packed.len() + 8 * self.ends.len()
    }
    /// Row `i` into `at`, over the row that is there.
    fn show<'b>(&'b self, i: usize, at: &mut Option<Cells<'b>>) {
        if i < self.thin {
            match at {
                Some(Cells::Own(v)) => self.wide(i, v),
                _ => {
                    let mut vals = Vec::new();
                    self.wide(i, &mut vals);
                    *at = Some(Cells::Own(vals));
                }
            }
            return;
        }
        if let Some(r) = self.plain.get(i) {
            *at = Some(Cells::Lent(r));
            return;
        }
        let from = i.checked_sub(1).map_or(0, |i| self.ends[i]);
        let mut vals = match at.take() {
            Some(Cells::Own(v)) => v,
            _ => Vec::new(),
        };
        crate::value::row_decode_into(&self.packed[from..self.ends[i]], self.ncols, None, &mut vals).expect("a row packed here");
        *at = Some(Cells::Own(vals));
    }
}

enum Index {
    One(HashMap<JoinKey, (u32, u32), Seeded>),
    /// Numbers (`JoinKey::Num`), to the first row of each.
    Nums(HashMap<u64, u32, Seeded>),
    /// Whole numbers near each other: the first row of each from the first
    /// number on, END where there is none.
    Near(i64, Vec<u32>),
    Many(HashMap<Vec<JoinKey>, (u32, u32), Seeded>),
}

/// The index of rows by a number each, and in `next` the row after each with
/// the same one.
fn by_number(keys: &[(u64, u32)], next: &mut [u32]) -> Index {
    let whole = |k: u64| Some(f64::from_bits(k)).filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64);
    let ends = keys.iter().try_fold((i64::MAX, i64::MIN), |(a, b), &(k, _)| whole(k).map(|n| (a.min(n), b.max(n))));
    // (From the last row to the first: so each is put before those after it.)
    if let Some((from, to)) = ends.filter(|(a, b)| (b - a) as usize <= keys.len() * 4 + 64) {
        let mut first = vec![END; (to - from) as usize + 1];
        for &(k, at) in keys.iter().rev() {
            next[at as usize] = std::mem::replace(&mut first[(f64::from_bits(k) as i64 - from) as usize], at);
        }
        return Index::Near(from, first);
    }
    let mut first = HashMap::with_capacity_and_hasher(keys.len(), Seeded::new());
    for &(k, at) in keys.iter().rev() {
        next[at as usize] = first.insert(k, at).unwrap_or(END);
    }
    Index::Nums(first)
}

/// Hashes keys by one multiplication for eight bytes, from a random start so
/// that nobody can choose keys that all fall together.
#[derive(Clone)]
struct Seeded(u64);

impl Seeded {
    fn new() -> Seeded {
        use std::hash::{BuildHasher, Hasher};
        Seeded(std::hash::RandomState::new().build_hasher().finish())
    }
}

impl std::hash::BuildHasher for Seeded {
    type Hasher = Mix;
    fn build_hasher(&self) -> Mix {
        Mix(self.0)
    }
}

struct Mix(u64);

impl std::hash::Hasher for Mix {
    fn write_u64(&mut self, n: u64) {
        let m = (self.0 ^ n) as u128 * 0x9E37_79B9_7F4A_7C15_u128;
        self.0 = (m as u64 ^ (m >> 64) as u64).wrapping_add(0x2545_F491_4F6C_DD1D);
    }
    fn write(&mut self, b: &[u8]) {
        for c in b.chunks(8) {
            let mut n = [0; 8];
            n[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(n));
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    fn write_isize(&mut self, n: isize) {
        self.write_u64(n as u64);
    }
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n as u64);
    }
    fn finish(&self) -> u64 {
        let m = self.0 as u128 * 0xD6E8_FEB8_6659_FD93_u128;
        m as u64 ^ (m >> 64) as u64
    }
}

/// The rows that may match.
enum Found {
    All,
    /// From this one on, by `next`.
    From(u32),
}

/// Equal values have equal keys, as long as their kinds go together.
#[derive(PartialEq, Eq, Hash)]
pub(super) enum JoinKey {
    Num(u64),
    Text(Vec<u8>),
}

impl JoinKey {
    pub fn float(f: f64) -> JoinKey {
        JoinKey::Num(if f == 0.0 { 0 } else { f.to_bits() })
    }
    pub fn bytes(&self) -> usize {
        32 + if let JoinKey::Text(t) = self { t.len() } else { 0 }
    }
}

/// What the values of a joined column are (all numbers, or all texts).
#[derive(Clone, Copy, Default)]
pub(super) struct KeyKind {
    pub whole: bool,
    pub dec: bool,
    pub float: bool,
    pub text: bool,
    /// Bytes that do not meet texts as they are.
    pub bytes: bool,
}

impl KeyKind {
    /// Numbers are compared exactly, or as floats when one is a float: a
    /// decimal's key does not serve the second.
    pub fn ok(&self) -> bool {
        !(self.dec && self.float) && !(self.bytes && (self.text || self.whole || self.dec || self.float)) && !(self.text && (self.whole || self.dec || self.float))
    }
    /// Of one value; None if it has no key.
    pub fn of(v: &Value, mode: Option<TextMode>) -> Option<KeyKind> {
        let k = KeyKind::default();
        Some(match v {
            Value::Int(_) | Value::UInt(_) => KeyKind { whole: true, ..k },
            Value::Dec(..) | Value::Big(_) => KeyKind { dec: true, ..k },
            Value::Float(_) => KeyKind { float: true, ..k },
            Value::Text(_) => KeyKind { text: true, ..k },
            Value::Bytes(_) => {
                let alike = mode == Some(TextMode::Exact { pad: false });
                KeyKind { text: alike, bytes: !alike, ..k }
            }
            _ => return None,
        })
    }
    pub fn and(self, o: KeyKind) -> KeyKind {
        KeyKind { whole: self.whole || o.whole, dec: self.dec || o.dec, float: self.float || o.float, text: self.text || o.text, bytes: self.bytes || o.bytes }
    }
}

/// `text_key`, and an ENUM's or SET's key is its whole value.
fn join_text_key(kind: &Kind) -> TextKey {
    if has_members(kind) { TextKey::Same } else { text_key(kind) }
}

/// The key of a value; None if it has none (a document).
pub(super) fn join_key(v: &Value, mode: Option<TextMode>) -> Option<(JoinKey, KeyKind)> {
    let num = JoinKey::float;
    let kind = KeyKind::of(v, mode)?;
    let key = match v {
        Value::Int(i) => num(*i as f64),
        Value::UInt(i) => num(*i as f64),
        Value::Dec(m, s) => {
            let (mut m, mut s) = (*m, *s);
            while s > 0 && m % 10 == 0 {
                (m, s) = (m / 10, s - 1);
            }
            num(m as f64 / 10f64.powi(i32::from(s)))
        }
        // (Equal to a smaller form with fewer zeros behind the point.)
        Value::Big(n) => match n.short().value() {
            Value::Big(n) => num(n.to_f64()),
            v => return Some((join_key(&v, mode)?.0, kind)),
        },
        Value::Float(f) => num(*f),
        Value::Text(t) => JoinKey::Text(crate::eval::text_key(t, mode).into_bytes()),
        // (Compared byte by byte the key of a text is its bytes too. Without
        // a key 4,096 by 32,768 rows took 22 s: P205.)
        Value::Bytes(b) => JoinKey::Text(b.clone()),
        _ => return None,
    };
    Some((key, kind))
}

/// No part of it differs from one row to the next by itself, or reads other
/// tables.
pub(super) fn pure(e: &Expr) -> bool {
    let mut ok = true;
    walk(e, &mut |x| ok &= !matches!(x, Expr::Subquery(_) | Expr::Exists(_)) && !matches!(x, Expr::Func(f, _) if crate::funcs::varies(f)));
    ok
}

/// In a write a division by zero is an error: may this meet one? Then it is
/// asked only of the rows nested loops ask it of.
pub(crate) fn may_fail(e: &Expr, ctx: &Ctx) -> bool {
    let mut may = false;
    if ctx.div0.is_some() {
        walk(e, &mut |x| may |= matches!(x, Expr::Binary(op, ..) if matches!(op.as_str(), "/" | "%" | "div" | "mod")) || matches!(x, Expr::Func(f, _) if matches!(f.as_str(), "mod" | "ln" | "log" | "log2" | "log10")));
    }
    may
}

impl Buffer {
    /// Would holding table j, by its own conditions, take longer than its rows
    /// were looked up by key `p` so far (a quarter of it, so that little is
    /// lost if many more follow)? Where that is not known: no.
    pub fn too_soon(sources: &Sources, step: &Step, j: usize, rd: &dyn Reader, p: &Plan, ctx: &mut Ctx) -> bool {
        let t = &sources[j].def;
        let Some(q) = plan_for_cost(&sources[j], j, &own(j, &step.conds, sources), sources, &vec![None; sources.len()], rd, ctx) else { return false };
        if p.score > q.score || q.score.2 || (q.index, &q.ranges) == (p.index, &p.ranges) {
            return false;
        }
        let Some(all) = super::rough_all(t, p.index, rd) else { return false };
        let (Some(one), Some(held)) = (super::part_of(t, p, rd), super::part_of(t, &q, rd)) else { return false };
        // (A row takes more than an entry.)
        let rows = all as f64 / if p.index.is_some() { super::ENTRY } else { 4.0 * super::ENTRY };
        let (n, sum) = step.thought.get();
        step.thought.set((n + 1.0, sum + one * rows));
        let probed = f64::from(step.probed.get().max(1));
        let each = 1.0 + ((sum + one * rows) / (n + 1.0)).max(step.found.get() as f64 / probed);
        probed * each * 12.0 * 4.0 < rows * if q.index.is_some() { (held * 12.0).min(1.0) } else { held }
    }

    /// Read table j. None: better read from the store for each row.
    /// `by_index`: how the rows before it narrow it. `most`: the rows it
    /// may look at. `every`: all rows meeting just these are held, also
    /// those that can match nothing.
    pub fn build(sources: &Sources, step: &Step, j: usize, rd: &dyn Reader, by_index: Option<&Plan>, most: Option<usize>, every: Option<&[Expr]>, ctx: &mut Ctx) -> Option<Buffer> {
        let fails: Vec<bool> = step.conds.iter().chain(every.unwrap_or(&[])).map(|c| may_fail(c, ctx)).collect();
        let fails = fails.contains(&true);
        let reads = |e: &Expr| refs(e, sources).filter(|_| !fails && pure(e));
        let conds = &step.conds;
        let own: Vec<Expr> = every.unwrap_or(conds).iter().filter(|c| reads(c).is_some_and(|r| r.iter().all(|&x| x == j))).cloned().collect();
        let alone: Row = vec![None; sources.len()];
        let plan = plan_for_cost(&sources[j], j, &own, sources, &alone, rd, ctx);
        // The rows before it narrow it further than its own conditions do.
        if by_index.is_some_and(|p| plan.as_ref().is_none_or(|q| p.score > q.score)) {
            return None;
        }
        let plan = plan.filter(|p| !super::too_wide(&sources[j].def, p, rd));
        let (mut probe, mut mine, mut modes, mut sure) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for c in conds {
            let Expr::Binary(op, a, b) = c else { continue };
            if op != "=" {
                continue;
            }
            let (Some(ra), Some(rb)) = (reads(a), reads(b)) else { continue };
            let is_mine = |r: &[usize]| !r.is_empty() && r.iter().all(|&x| x == j);
            let is_before = |r: &[usize]| !r.is_empty() && r.iter().all(|&x| x < j);
            let (m, p) = match (is_mine(&ra), is_mine(&rb)) {
                (true, false) if is_before(&rb) => (a, b),
                (false, true) if is_before(&ra) => (b, a),
                _ => continue,
            };
            if matches!(&**p, Expr::Func(f, _) if f == super::LATERAL_VALUE) {
                sure.push(c);
            }
            modes.push(crate::eval::mode_of(a, b, "=", ctx).ok()?);
            mine.push(((**m).clone(), cell_of(m, sources)));
            probe.push(((**p).clone(), cell_of(p, sources)));
        }
        let limit = RESULT_LIMIT.load(Ordering::Acquire) / 4;
        let charge = Charge::default();
        let by_key = if mine.len() == 1 { Index::One(HashMap::with_hasher(Seeded::new())) } else { Index::Many(HashMap::with_hasher(Seeded::new())) };
        let done = step.here.iter().map(|h| own.contains(h)).collect();
        // (A whole number, and it is part of the key: nothing else is found.
        // In another order of the tables it may be asked where it is not.)
        let keyed = step.here.iter().map(|h| sure.contains(&h)).collect();
        let rows = Held::new(sources[j].def.columns.len(), sources[j].need.as_deref());
        let mut b = Buffer { rows, like: vec![KeyKind::default(); mine.len()], probe, modes, by_key, next: Vec::new(), done, keyed, _charge: charge };
        if explain::on() {
            explain::held(plan);
            return Some(b);
        }
        let (mut pick, tested) = Pick::new(j, own.iter(), sources, ctx);
        pick.most = most.map(AtomicUsize::new);
        let mut row = alone;
        // (What the rows take, and their keys.)
        let (mut held, mut keys) = (0, 0);
        let mut nums: Vec<(u64, u32)> = Vec::new();
        let mut fits = true;
        scan_rows(&sources[j].def, plan.as_ref(), &pick, rd, &mut |_, vals| {
            lend_to(&mut row[j], vals);
            let mut keep = || {
                for c in &own[tested..] {
                    if !truthy(&eval(c, &|q, n| lookup(sources, &row, q, n), ctx)?) {
                        return Ok(true);
                    }
                }
                let mut key = Vec::with_capacity(mine.len());
                for (i, (e, at)) in mine.iter().enumerate() {
                    let made;
                    let v = match at {
                        Some(at) => cell(&row, *at),
                        None => {
                            made = value_at(e, None, sources, &row, ctx)?;
                            &made
                        }
                    };
                    if v.is_null() {
                        if every.is_none() {
                            return Ok(true); // equals nothing
                        }
                        key.clear();
                        break;
                    }
                    let Some((k, kind)) = join_key(v, b.modes[i]) else {
                        fits = false;
                        return Ok(false);
                    };
                    b.like[i] = b.like[i].and(kind);
                    key.push(k);
                }
                let vals = row[j].take().unwrap().into_own();
                let k = if key.is_empty() { 0 } else if let [JoinKey::Num(_)] = key[..] { 32 } else { 64 + key.iter().map(|k| 32 + if let JoinKey::Text(t) = k { t.len() } else { 0 }).sum::<usize>() };
                if b.rows.len() >= END as usize || !b.like.iter().all(|k| k.ok()) {
                    fits = false;
                    return Ok(false);
                }
                let at = b.rows.len() as u32;
                if let (Index::One(_), Some(&JoinKey::Num(n))) = (&b.by_key, key.first()) {
                    nums.push((n, at));
                } else if !key.is_empty() {
                    let ends = match &mut b.by_key {
                        Index::Many(m) => m.entry(key).or_insert((at, at)),
                        Index::One(m) => m.entry(key.pop().unwrap()).or_insert((at, at)),
                        _ => unreachable!("made when all rows are here"),
                    };
                    if ends.1 != at {
                        b.next[ends.1 as usize] = at;
                        ends.1 = at;
                    }
                }
                b.next.push(END);
                let n = b.rows.push(vals);
                (held, keys) = (held + n, keys + k);
                fits = b._charge.add(n + k).is_ok();
                // (A second of two equal hours is marked by the read only.)
                if fits && held + keys > if cfg!(test) { 3000 } else { limit / 4 } && !b.rows.plain.is_empty() && pick.seconds.is_empty() {
                    let n = b.rows.pack();
                    b._charge.sub(held);
                    held = n;
                    fits = b._charge.add(n).is_ok();
                }
                fits &= held + keys <= if b.rows.plain.is_empty() { limit * 2 } else { limit };
                Ok(fits)
            };
            let go = keep();
            take_back(&mut row[j], vals);
            go
        })
        .ok()?;
        if !nums.is_empty() {
            b.by_key = by_number(&nums, &mut b.next);
        }
        fits.then_some(b)
    }

    fn find(&self, sources: &Sources, row: &Row, ctx: &mut Ctx) -> Result<Found, String> {
        let mut first = None;
        let mut key = Vec::new();
        for (i, (e, at)) in self.probe.iter().enumerate() {
            let made;
            let v = match at {
                Some(at) => cell(row, *at),
                None => {
                    made = value_at(e, None, sources, row, ctx)?;
                    &made
                }
            };
            if v.is_null() {
                return Ok(Found::From(END));
            }
            match join_key(v, self.modes[i]) {
                Some((k, kind)) if self.like[i].and(kind).ok() => match &self.by_key {
                    Index::Many(_) => key.push(k),
                    _ => first = Some(k),
                },
                // A text with numbers, say: compared one by one.
                _ => return Ok(Found::All),
            }
        }
        let ends = match (&self.by_key, first) {
            (Index::One(m), Some(k)) => m.get(&k),
            (Index::Nums(m), Some(JoinKey::Num(k))) => return Ok(Found::From(m.get(&k).copied().unwrap_or(END))),
            (Index::Near(from, m), Some(JoinKey::Num(k))) => {
                let f = f64::from_bits(k);
                let at = if f.fract() == 0.0 && f.abs() < 9e15 { (f as i64).checked_sub(*from).and_then(|i| usize::try_from(i).ok()) } else { None };
                return Ok(Found::From(at.and_then(|i| m.get(i)).copied().unwrap_or(END)));
            }
            (Index::Many(m), _) if !key.is_empty() => m.get(&key),
            _ => return Ok(Found::All),
        };
        Ok(Found::From(ends.map_or(END, |e| e.0)))
    }
}

/// Goes on with a row that has some more tables bound; false stops it all.
type Then<'t, 'b> = &'t mut dyn FnMut(&mut Row<'b>, &mut Ctx) -> Result<bool, String>;

impl<'b> Joins<'b> {
    /// Bind tables j.. up to `stop` in every way that matches, and call
    /// `then` for each. `opened`: the groups starting at j already entered.
    fn run(&self, j: usize, opened: usize, stop: usize, row: &mut Row<'b>, ctx: &mut Ctx, then: Then<'_, 'b>) -> Result<bool, String> {
        if j == stop {
            return then(row, ctx);
        }
        let sources = self.sources;
        let src = &sources[j];
        if let Some(g) = src.groups.get(opened) {
            let end = j + g.len;
            let mut matched = false;
            let go = self.run(j, opened + 1, end, row, ctx, &mut |row, ctx| {
                if let Some(on) = &g.on {
                    if !truthy(&eval(on, &|q, n| lookup(sources, row, q, n), ctx)?) {
                        return Ok(true);
                    }
                }
                matched = true;
                self.run(end, 0, stop, row, ctx, then)
            })?;
            if go && !matched && g.left {
                // The whole group NULL-extended.
                row[j..end].fill(None);
                return self.run(end, 0, stop, row, ctx, then);
            }
            return Ok(go);
        }
        let step = &self.steps[j];
        if let Some(Some(b)) = step.held.get() {
            return self.run_held(b, j, stop, row, ctx, then);
        }
        if step.found.get() >= step.ask.get() && self.from.is_none_or(|f| f.long) {
            step.ask.set(step.ask.get().saturating_mul(4));
            // Each row found by an index is a read of its own: holding what
            // may be asked for again costs less than what was read so far.
            // (Not in a transaction, nor of a short table: how long it is
            // changes with what lies on disk, so the order must not.)
            let id = src.def.id;
            if !step.turned.get() && step.spare.get().is_none_or(|b| b.is_some()) && (!self.stable || pk_order(sources, step, j, self.rd, ctx)) && self.rd.parallel(&prefix(id, 0), &prefix(id, 1), &|_| {}) {
                if step.spare.get().is_none() {
                    let most = step.found.get().saturating_mul(6);
                    // (Counted first, which is cheaper than to give up.)
                    let ranges = match plan_worth(src, j, &own(j, &step.conds, sources), sources, &vec![None; sources.len()], self.rd, ctx) {
                        Some(p) => merge_ranges(&p.ranges),
                        None => vec![(prefix(id, 0), prefix(id, 1))],
                    };
                    let mut n = 0;
                    for (a, b) in &ranges {
                        self.rd.visit(a, b, &mut |_, _| {
                            n += 1;
                            n <= most
                        });
                    }
                    if n <= most {
                        if let Some(b) = Buffer::build(sources, step, j, self.rd, None, Some(most), None, ctx).filter(|b| !b.probe.is_empty()) {
                            let _ = step.spare.set(Some(Arc::new(b)));
                        }
                    }
                }
                if step.spare.get().is_some() {
                    step.turned.set(true);
                    step.seen.borrow_mut().give_up();
                }
            }
        }
        if let (true, Some(Some(b))) = (step.turned.get(), step.spare.get()) {
            return self.run_held(b, j, stop, row, ctx, then);
        }
        let key = match &step.fast {
            Some(f) if step.agreed.get() != Some(false) => Some(f.key(&src.def, sources, row, ctx)),
            _ => None,
        };
        let mut matched = false;
        if let (Some(Key::Bytes(k)), Some(true)) = (&key, step.agreed.get()) {
            let seen = step.seen.borrow();
            if let Some(rows) = seen.rows.get(k) {
                for r in rows {
                    self.found_held()?;
                    row[j] = Some(Cells::Shared(r.clone()));
                    if !self.bound(j, stop, row, ctx, then, &mut matched)? {
                        return Ok(false);
                    }
                }
                let again = !seen.off;
                drop(seen);
                if again {
                    let mut s = step.seen.borrow_mut();
                    (s.asked, s.hits) = (s.asked + 1, s.hits + 1);
                }
                return self.unmatched(j, matched, stop, row, ctx, then);
            }
        }
        if matches!(key, Some(Key::Never)) {
            return self.unmatched(j, false, stop, row, ctx, then);
        }
        // Asked for a second time: worth holding? (Not the first: a LIMIT
        // may be met by then.)
        let first = step.held.get().is_none();
        if first {
            step.probed.set(step.probed.get() + 1);
        }
        let settled = matches!((&key, step.agreed.get()), (Some(Key::Bytes(_)), Some(true)));
        let plan = if settled && !(first && j > 0 && step.probed.get() == step.hold_at.get()) { None } else if j == 0 { plan_worth(src, j, &step.conds, sources, row, self.rd, ctx) } else { plan_for_cost(src, j, &step.conds, sources, row, self.rd, ctx) };
        // (No one key: one for each arm of an OR?)
        let any = match &plan {
            None if j == 0 && self.from.is_none_or(|f| f.ordered.is_none()) => anyof::plan(src, j, &step.conds, sources, row, self.rd, ctx),
            None if j > 0 && !settled => anyof::inner(src, j, &step.conds, sources, row, self.rd, ctx),
            _ => None,
        };
        let (plan, any) = match any {
            Some(mut a) if step.direct_ranges(src, &a) => (a.arms.pop(), None),
            a => (plan, a.map(|a| a.find_for(src, self.rd, ctx)).transpose()?.flatten()),
        };
        if let (Some(f), Some(Key::Bytes(_)), None) = (&step.fast, &key, step.agreed.get()) {
            step.agreed.set(Some(plan.as_ref().is_some_and(|p| f.is(p))));
        }
        let asked = first && j > 0 && step.probed.get() == step.hold_at.get() && any.is_none();
        if asked && plan.as_ref().is_some_and(|p| Buffer::too_soon(sources, step, j, self.rd, p, ctx)) {
            step.hold_at.set(step.hold_at.get().saturating_mul(2));
        } else if asked {
            let b = Buffer::build(sources, step, j, self.rd, plan.as_ref(), None, None, ctx).map(Arc::new);
            if let Some(b) = step.held.get_or_init(|| b) {
                return self.run_held(b, j, stop, row, ctx, then);
            }
        }
        if !settled && plan.is_none() && j > 0 && any.is_none() {
            // An index serves most rows, but all of the table would be read
            // for this one (a text next to a number, say).
            step.unkeyed.set(step.unkeyed.get().saturating_add(1));
            if step.unkeyed.get() > 1 {
                let b = || Buffer::build(sources, step, j, self.rd, None, None, None, ctx).map(Arc::new);
                if let Some(b) = step.spare.get_or_init(b) {
                    return self.run_held(b, j, stop, row, ctx, then);
                }
            }
        }
        let mut keep_going = true;
        let mut err = None;
        // The rows of this key, kept in case it comes again.
        let mut list = match &key {
            Some(Key::Bytes(_)) if step.agreed.get() == Some(true) && !step.seen.borrow().off => Some(Vec::new()),
            _ => None,
        };
        let late = match step.checks.get(step.tested) {
            Some(Check::Any(e)) if sources.len() == 1 && self.from.is_none() => Late::new(sources, Some(e), ctx),
            _ => None,
        };
        let mut each = |_: &[u8], vals: &mut Vec<Value>| {
            if let Some(f) = self.from {
                f.one_more()?;
            }
            step.found.set(step.found.get() + 1);
            row[j] = Some(match &mut list {
                Some(l) if l.len() < FEW => {
                    l.push(Arc::new(std::mem::take(vals)));
                    Cells::Shared(l[l.len() - 1].clone())
                }
                l => {
                    *l = None;
                    std::mem::take(vals).into()
                }
            });
            let bound = self.bound(j, stop, row, ctx, then, &mut matched);
            take_back(&mut row[j], vals);
            match bound {
                Ok(go) => {
                    keep_going = go;
                    Ok(go)
                }
                Err(e) => {
                    err = Some(e);
                    Ok(false)
                }
            }
        };
        let ordered = self.from.filter(|_| j == 0).and_then(|f| f.ordered.as_ref());
        match (&step.fast, key) {
            _ if ordered.is_some() => {
                let (p, back, want) = ordered.unwrap();
                scan_ordered(&src.def, p, *back, *want, &step.pick, self.rd, &mut each)?
            }
            (Some(f), Some(Key::Bytes(k))) if step.agreed.get() == Some(true) => {
                f.read(&src.def, k.clone(), &step.pick, self.rd, &mut each)?;
                if let (Some(l), true) = (list, keep_going && err.is_none()) {
                    let mut s = step.seen.borrow_mut();
                    s.asked += 1;
                    if s.asked == 2048 && s.hits < 256 {
                        s.give_up();
                    }
                    if !s.off {
                        s.keep(k, l);
                    }
                }
            }
            _ => scan_bound(&src.def, plan.as_ref(), any.as_ref(), None, late, &step.pick, self.rd, &mut each)?,
        }
        if let Some(e) = err {
            return Err(e);
        }
        if !keep_going {
            row[j] = None;
            return Ok(false);
        }
        self.unmatched(j, matched, stop, row, ctx, then)
    }

    /// Table j has a row: check what its bytes were not tested for, and go on.
    fn bound(&self, j: usize, stop: usize, row: &mut Row<'b>, ctx: &mut Ctx, then: Then<'_, 'b>, matched: &mut bool) -> Result<bool, String> {
        ctx.more.go_on()?;
        let step = &self.steps[j];
        for c in &step.checks[step.tested..] {
            if !c.passes(self.sources, row, ctx)? {
                return Ok(true);
            }
        }
        *matched = true;
        self.run(j + 1, 0, stop, row, ctx, then)
    }

    /// Table j has no more rows: without any, a LEFT JOIN goes on with NULLs.
    fn unmatched(&self, j: usize, matched: bool, stop: usize, row: &mut Row<'b>, ctx: &mut Ctx, then: Then<'_, 'b>) -> Result<bool, String> {
        row[j] = None;
        if !matched && self.sources[j].left {
            return self.run(j + 1, 0, stop, row, ctx, then);
        }
        Ok(true)
    }

    /// A row is taken from memory.
    fn found_held(&self) -> Result<(), String> {
        #[cfg(test)]
        HELD_ROWS.set(HELD_ROWS.get() + 1);
        self.from.filter(|f| f.long).map_or(Ok(()), From0::one_more)
    }

    /// `run` for a table whose rows are held.
    fn run_held(&self, b: &'b Buffer, j: usize, stop: usize, row: &mut Row<'b>, ctx: &mut Ctx, then: Then<'_, 'b>) -> Result<bool, String> {
        let found = b.find(self.sources, row, ctx)?;
        let all = matches!(found, Found::All);
        let mut i = match found {
            Found::All => 0,
            Found::From(i) => i,
        };
        let mut matched = false;
        'rows: while (i as usize) < b.rows.len() {
            ctx.more.go_on()?;
            self.found_held()?;
            b.rows.show(i as usize, &mut row[j]);
            let this = i;
            i = if all { i + 1 } else { b.next[i as usize] };
            for ((c, done), keyed) in self.steps[j].checks.iter().zip(&b.done).zip(&b.keyed) {
                if !done && !(*keyed && !all) && !c.passes(self.sources, row, ctx)? {
                    continue 'rows;
                }
            }
            matched = true;
            if j == 1 {
                self.nth.set(this);
            }
            if !self.run(j + 1, 0, stop, row, ctx, then)? {
                return Ok(false);
            }
        }
        self.unmatched(j, matched, stop, row, ctx, then)
    }
}

// ---------- other orders ----------

/// How many of the leading tables may be joined in another order: all of
/// them inner joins, outside brackets.
pub(super) fn movable(sources: &Sources) -> usize {
    sources.iter().take_while(|s| !s.left && !s.outer && s.groups.is_empty() && s.using.is_empty() && s.narrow.is_empty()).count()
}

/// Does a name without its table mean the same one in any order?
fn clear<'e>(sources: &Sources, es: impl Iterator<Item = &'e Expr>) -> bool {
    let mut clear = true;
    for e in es {
        clear &= pure(e);
        walk(e, &mut |x| if let Expr::Col(None, n) = x {
            clear &= n.starts_with('@') || sources.iter().filter(|s| s.def.column(n).is_some()).count() == 1;
        });
    }
    clear
}

/// The same of conditions with subqueries: none of the names in those, if it
/// is of a table outside, is of two.
pub(super) fn clear_around(sources: &Sources, es: &[Expr]) -> bool {
    let mut clear = true;
    let mut one = |q: &Option<String>, n: &str| clear &= q.is_some() || n.starts_with('@') || sources.iter().filter(|s| s.def.column(n).is_some()).count() < 2;
    for e in es {
        walk(e, &mut |x| match x {
            Expr::Col(q, n) => one(q, n),
            Expr::Subquery(s) | Expr::Exists(s) => {
                let mut names = Vec::new();
                select_exprs(s).into_iter().for_each(|e| walk(e, &mut |x| if let Expr::Col(q, n) = x { names.push((q.clone(), n.clone())) }));
                super::nested_cols(s, &mut names);
                names.iter().for_each(|(q, n)| one(q, n));
            }
            _ => {}
        });
    }
    clear
}

/// Columns of two of the first `m` tables that are equal and of one type: a
/// key of either finds the other.
pub(super) fn equal_cells(conds: &[Expr], sources: &Sources, m: usize) -> Vec<((usize, usize), (usize, usize))> {
    let alike = |a: (usize, usize), b: (usize, usize)| match (&sources[a.0].def.columns[a.1].kind, &sources[b.0].def.columns[b.1].kind) {
        (Kind::Text { mode: x, members: None, .. }, Kind::Text { mode: y, members: None, .. }) => x == y,
        (Kind::Text { .. } | Kind::Json, _) | (_, Kind::Text { .. } | Kind::Json) => false,
        (x, y) => std::mem::discriminant(x) == std::mem::discriminant(y),
    };
    conds.iter().filter_map(|c| match c {
        Expr::Binary(op, a, b) if op == "=" => Some((cell_of(a, sources)?, cell_of(b, sources)?)).filter(|(a, b)| a.0 != b.0 && a.0.max(b.0) < m && alike(*a, *b)),
        _ => None,
    }).collect()
}

/// Do nested loops in the written order give the joined rows of the first `m`
/// tables in the order of their primary keys, one table after the other?
pub(super) fn loops_in_key_order(sources: &Sources, filter: &[Expr], m: usize, rd: &dyn Reader, ctx: &mut Ctx) -> bool {
    if sources[..m].iter().any(|s| s.def.pk.is_empty() || s.db == super::DERIVED_DB) {
        return false;
    }
    let mut steps = steps(sources, filter, ctx);
    (0..m).all(|j| {
        // (What ties it to later tables leads to none of its keys.)
        steps[j].conds.retain(|c| refs(c, sources).is_some_and(|r| r.iter().all(|&x| x <= j)));
        if j == 0 { read_by(sources, &steps[0].conds, 0, rd, ctx).is_none() } else { pk_order(sources, &steps[j], j, rd, ctx) }
    })
}

/// The tables in the order given (of which only the leading `movable` ones
/// moved), and the WHERE with the moved tables' ON conditions.
pub(super) fn moved(sources: &Sources, filter: &[Expr], order: &[usize]) -> Option<(Sources, Vec<Expr>)> {
    let m = movable(sources);
    let mut conds = Vec::new();
    sources[..m].iter().filter_map(|s| s.on.as_ref()).for_each(|on| conjuncts(on, &mut conds));
    conds.extend(filter.iter().cloned());
    let ons = sources[m..].iter().flat_map(|s| s.on.iter().chain(&s.narrow).chain(s.groups.iter().filter_map(|g| g.on.as_ref())));
    if !clear(sources, conds.iter().chain(ons)) || conds.iter().any(|c| refs(c, sources).is_none()) {
        return None;
    }
    let list = order.iter().map(|&i| if i < m { Source { on: None, ..sources[i].clone() } } else { sources[i].clone() }).collect();
    Some((Sources { list, found: Vec::new().into(), calm: sources.calm.clone() }, conds))
}

/// Give `emit` a row joined in another order as if it were in the written one.
fn as_written<'b, T>(row: &mut Row<'b>, out: &mut Row<'b>, order: &[usize], emit: impl FnOnce(&Row<'b>) -> T) -> T {
    order.iter().enumerate().for_each(|(new, &old)| std::mem::swap(&mut row[new], &mut out[old]));
    let r = emit(out);
    order.iter().enumerate().for_each(|(new, &old)| std::mem::swap(&mut row[new], &mut out[old]));
    r
}

/// The conditions on table j alone.
pub(super) fn own(j: usize, conds: &[Expr], sources: &Sources) -> Vec<Expr> {
    conds.iter().filter(|c| pure(c) && refs(c, sources).is_some_and(|r| !r.is_empty() && r.iter().all(|&x| x == j))).cloned().collect()
}

/// The tables with `first` in front, each of the next found by a key of
/// those before it (one row's before several rows'), else tied to one of them
/// by an equality: a table that is tied to none multiplies the rows (25
/// tables of ten rows each never ended). None if table 0 is not reached.
fn led_by(sources: &Sources, filter: &[Expr], first: usize, ctx: &Ctx) -> Option<(Vec<usize>, Sources, Vec<Expr>)> {
    let m = movable(sources);
    let mut ties = Vec::new();
    sources[..m].iter().filter_map(|s| s.on.as_ref()).for_each(|on| conjuncts(on, &mut ties));
    ties.extend(filter.iter().cloned());
    let ties = equalities(ties.iter(), sources);
    let mut order = vec![first];
    let mut left: Vec<usize> = (0..m).filter(|&i| i != first).collect();
    while !left.is_empty() {
        let mut best: Option<(bool, usize)> = None;
        // (A key of a joined table comes from an equality with those before.)
        for (at, &i) in left.iter().enumerate().filter(|(_, i)| tied(&ties, **i, &order)) {
            let o: Vec<usize> = order.iter().copied().chain([i]).chain((0..sources.len()).filter(|x| *x != i && !order.contains(x))).collect();
            let (s, conds) = moved(sources, filter, &o)?;
            if let Some(f) = Fast::new(order.len(), &conds, &s, ctx) {
                if best.is_none_or(|(full, _)| f.full && !full) {
                    best = Some((f.full, at));
                }
            }
        }
        match best {
            Some((_, at)) => order.push(left.remove(at)),
            None => match left.iter().position(|&i| tied(&ties, i, &order)) {
                Some(at) => order.push(left.remove(at)),
                None if order.contains(&0) => order.push(left.remove(0)),
                None => return None,
            },
        }
    }
    order.extend(m..sources.len());
    let (s, conds) = moved(sources, filter, &order)?;
    Some((order, s, conds))
}

/// What a query may gain by.
pub(super) struct Wish<'a> {
    /// ORDER BY, if it is columns only (table, column, descending), and the
    /// rows wanted in that order.
    pub order: Option<(Vec<((usize, usize), bool)>, u64)>,
    pub sources: &'a Sources,
    pub filter: &'a [Expr],
}

/// Rows looked at before an order that promised few is given up.
const TRY: usize = if cfg!(test) { 60 } else { 10_000 };

/// Rows of a derived table that are few.
const FEW_DERIVED: usize = if cfg!(test) { 6 } else { 1000 };

/// Try the orders that may have to read only little: from a table that a
/// key narrows where the first has none, or in the order of a key up to the
/// LIMIT (`emit` is told which). True if one did it all; else `emit` is told
/// to start again (no row) and the join is still to be done. Decided by the tables and their rows alone, so
/// a LIMIT gives the same rows each time.
pub(super) fn first(wish: &Wish, rd: &dyn Reader, ctx: &mut Ctx, emit: &mut dyn FnMut(Option<&Row>, bool) -> Result<bool, String>) -> bool {
    let (sources, filter) = (wish.sources, wish.filter);
    if sources.len() < 2 || !sources[0].groups.is_empty() || wish.order.is_none() && settled::one_row(sources, filter) || !filter.iter().all(pure) {
        return false;
    }
    if !sources.iter().all(|s| s.on.iter().chain(&s.narrow).chain(s.groups.iter().filter_map(|g| g.on.as_ref())).all(pure)) {
        return false;
    }
    let none: Row = vec![None; sources.len()];
    let mut conds = Vec::new();
    sources[..movable(sources)].iter().filter_map(|s| s.on.as_ref()).for_each(|on| conjuncts(on, &mut conds));
    conds.extend(filter.iter().cloned());
    let plan = |j: usize, ctx: &mut Ctx| plan_for_cost(&sources[j], j, &own(j, &conds, sources), sources, &none, rd, ctx);
    // (A key that finds nearly every row is not used in the end: as none.)
    let bare = plan_worth(&sources[0], 0, &own(0, &conds, sources), sources, &none, rd, ctx).is_none();
    // Does the written order multiply tables that nothing ties to those before?
    let ties = equalities(conds.iter(), sources);
    let loose = |o: &[usize]| (1..movable(sources)).filter(|&i| !tied(&ties, o[i], &o[..i])).count();
    let written = loose(&(0..sources.len()).collect::<Vec<_>>());
    if bare || written > 0 {
        let mut best: Option<((bool, usize), usize)> = None;
        for j in if bare { 1..movable(sources) } else { 0..0 } {
            if let Some(p) = plan(j, ctx).filter(|p| p.score.0 > 0 || p.score.1) {
                let score = (p.score.2, p.score.0);
                if best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, j));
                }
            }
        }
        // A derived table of few rows, whose rows lead to the first by a key
        // (SELECT m.* FROM m JOIN (SELECT device, MAX(ts) ... GROUP BY device)).
        let few = |j: usize| {
            let start = prefix(sources[j].def.id, 0);
            sources[j].db == super::DERIVED_DB && rd.scan(&start, &prefix_end(&start), FEW_DERIVED + 1).len() <= FEW_DERIVED
        };
        let best = best.map(|((_, eqs), j)| (if eqs > 0 { TRY } else { TRY / 3 }, j)).or_else(|| (1..movable(sources)).find(|&j| bare && sources[0].db != super::DERIVED_DB && few(j)).map(|j| (TRY, j)));
        let mut led = best.and_then(|(most, j)| Some((most, led_by(sources, filter, j, ctx)?)));
        if led.is_none() && written > 0 {
            led = led_by(sources, filter, 0, ctx).filter(|(o, ..)| loose(o) < written).map(|l| (TRY, l));
        }
        if let Some((most, (order, s, f))) = led {
            // (A range may have many rows: less is staked on it. More where
            // the written order multiplies.)
            let most = if loose(&order) < written { 100 * TRY } else { most };
            let from = From0 { ordered: None, most: Cell::new(most), read: Cell::new(0), think: None, long: false };
            if attempt(&order, &s, &f, &from, rd, ctx, &mut |r| emit(Some(r), false)) {
                return true;
            }
            let _ = emit(None, false);
        }
    }
    let Some((cols, want)) = &wish.order else { return false };
    let Some(&((d, _), _)) = cols.first() else { return false };
    if cols.iter().any(|((si, _), _)| *si != d) {
        return false;
    }
    let (order, s, f) = if d == 0 {
        ((0..sources.len()).collect(), Sources { list: sources.list.clone(), found: Vec::new().into(), calm: sources.calm.clone() }, filter.to_vec())
    } else {
        match led_by(sources, filter, d, ctx) {
            Some(x) if d < movable(sources) => x,
            _ => return false,
        }
    };
    if ctx.more.searches.is_some() && super::search::prefer_sort(&s, &f, rd, ctx, *want) {
        return false;
    }
    let mine = own(0, &f, &s);
    let by_col = conditions(0, &mine, &s, &none, ctx);
    let cols: Vec<(usize, bool)> = cols.iter().map(|((_, c), desc)| (*c, *desc)).collect();
    // (`filtered` false: rows it refuses count against `most`.)
    let usual = chosen(&s[0], &by_col, rd);
    let Some((p, back)) = ordered_plan(&s[0].def, &by_col, &cols, 0, *want, usual.as_ref(), rd, &s[0].hints[1]) else { return false };
    let most = (*want).saturating_mul(50).min(10 * TRY as u64).max(TRY as u64) as usize;
    let from = From0 { ordered: Some((p, back, *want)), most: Cell::new(most), read: Cell::new(0), think: None, long: false };
    if attempt(&order, &s, &f, &from, rd, ctx, &mut |r| emit(Some(r), true)) {
        return true;
    }
    let _ = emit(None, true);
    false
}

pub(super) fn attempt(order: &[usize], sources: &Sources, filter: &[Expr], from: &From0, rd: &dyn Reader, ctx: &mut Ctx, emit: &mut dyn FnMut(&Row) -> Result<bool, String>) -> bool {
    let steps = steps(sources, filter, ctx);
    if explain::on() {
        #[cfg(test)]
        if explain::GIVEN_UP.get() > 0 {
            explain::GIVEN_UP.set(explain::GIVEN_UP.get() - 1);
            return false;
        }
        // (Told as what is done; not what is done if it is given up.)
        return explain::joins(sources, filter, &steps, Some((order, from)), rd, ctx).is_ok();
    }
    let mut out: Row = vec![None; order.len()];
    // (An error may be of a row the usual order does not come to first.)
    run_steps(sources, filter, &steps, true, rd, Some(from), ctx, &mut |row| as_written(row, &mut out, order, |r| emit(r))).is_ok()
}

// ---------- several threads ----------

/// Rows of a joined table that are always worth reading to hold them.
const HOLD: usize = if cfg!(test) { 100 } else { 50_000 };
/// Fewer rows than this are found by an index sooner than by reading all.
const BY_INDEX: usize = if cfg!(test) { 20 } else { 3000 };
/// Rows of one key counted at most to tell.
const MANY: usize = if cfg!(test) { 10 } else { 500 };
/// A row found by an index costs as much as reading so many in a row.
const AS_MANY: usize = if cfg!(test) { 2 } else { 32 };
/// Rows a thread reads between adding to the count of all.
const TALLY: usize = if cfg!(test) { 8 } else { 1024 };

/// Takes a joined row (its tables in the written order) and its place.
pub(super) type Each<'e> = dyn FnMut(&Sources, &Row, u64, &mut Ctx) -> Result<(), String> + 'e;
/// Shows a function a thread's share of the joined rows; false if any
/// thread failed.
pub(super) type Rows<'r> = dyn FnMut(&mut Each) -> bool + 'r;

/// Join on several threads: they share out the rows of one long table, the
/// others are held in memory. `work` runs on each thread. The places of the
/// rows order them as one thread would have given them (with `stable`; else
/// another table may lead, and the order is that table's). False if the join
/// is not for that, or anything went wrong: one thread then does it. (`again`
/// is called when it starts anew: what `work` gave before does not count.)
pub(super) fn spread(sources: &Sources, filter: &[Expr], stable: bool, rd: &dyn Reader, ctx: &mut Ctx, again: &dyn Fn(), work: &(dyn Fn(&mut Rows) + Sync)) -> bool {
    if explain::on() || sources.len() < 2 || !sources[0].groups.is_empty() || settled::one_row(sources, filter) || !filter.iter().all(pure) {
        return false;
    }
    if !sources.iter().all(|s| s.on.iter().chain(&s.narrow).chain(s.groups.iter().filter_map(|g| g.on.as_ref())).all(pure)) {
        return false;
    }
    let plain = steps(sources, filter, ctx);
    if anyof::follows(sources, &plain[1].conds, rd, ctx) {
        return false;
    }
    let m = movable(sources);
    // The table with the most rows for each of the others, probably.
    let many = |j: usize| !plain[j].fast.as_ref().is_some_and(|f| f.full);
    // (Of two tables also the LEFT JOINed one.)
    let left = m == 1 && sources.len() == 2 && sources[1].left && sources[1].groups.is_empty() && sources[1].narrow.is_empty();
    // (One long enough: not the short result of a WITH query, say.)
    let long = |j: usize| rd.parallel(&prefix(sources[j].def.id, 0), &prefix(sources[j].def.id, 1), &|_| {});
    if let Some(d) = if left { Some(1).filter(|_| many(1)) } else { (1..m).rev().find(|&j| many(j) && long(j)) } {
        let order = linked(sources, &plain, d, m);
        let as_nested = pk_order(sources, &plain[1], 1, rd, ctx);
        if !left && (!stable || as_nested && m == 2) {
            // (An ON may narrow the first table too: by another index?)
            let same = |s: &Sources, f: &[Expr], ctx: &mut Ctx| !stable || read_by(sources, filter, 0, rd, ctx) == read_by(s, f, 1, rd, ctx);
            if let Some((s, f)) = moved(sources, filter, &order).filter(|(s, f)| same(s, f, ctx)) {
                if lead(&s, &f, &Lead { order: &order, stable, paired: stable, instead: Some((&plain[d], sources, d)), outer: None }, rd, ctx, work) {
                    return true;
                }
                again();
            }
        }
        if left && (!stable || as_nested) && plain[1].here.iter().all(|c| refs(c, sources).is_some()) {
            let list = vec![Source { on: None, left: false, outer: false, ..sources[1].clone() }, Source { on: sources[1].on.clone(), ..sources[0].clone() }];
            let s = Sources { list, found: Vec::new().into(), calm: sources.calm.clone() };
            // What the first table's rows must meet narrows them; the rest of
            // the WHERE is for the joined rows, with NULLs or not.
            let mine = own(0, filter, sources);
            if clear(sources, filter.iter().chain(&plain[1].here)) && lead(&s, &mine, &Lead { order: &order, stable, paired: stable, instead: Some((&plain[1], sources, 1)), outer: Some(filter) }, rd, ctx, work) {
                return true;
            }
            again();
        }
    }
    let order: Vec<usize> = (0..sources.len()).collect();
    lead(sources, filter, &Lead { order: &order, stable, paired: false, instead: None, outer: None }, rd, ctx, work)
}

/// The tables on both sides of each equality.
fn equalities<'e>(conds: impl Iterator<Item = &'e Expr>, sources: &Sources) -> Vec<(Vec<usize>, Vec<usize>)> {
    conds.filter_map(|c| match c {
        Expr::Binary(op, a, b) if op == "=" => Some((refs(a, sources)?, refs(b, sources)?)),
        _ => None,
    }).collect()
}

/// Does an equality tie table `i` to those in `order`?
fn tied(ties: &[(Vec<usize>, Vec<usize>)], i: usize, order: &[usize]) -> bool {
    let one = |a: &[usize], b: &[usize]| !a.is_empty() && a.iter().all(|&x| x == i) && !b.is_empty() && b.iter().all(|x| order.contains(x));
    ties.iter().any(|(a, b)| one(a, b) || one(b, a))
}

/// Table `d` first, then each table joined to one before it by an equality,
/// where there is one. Those after the first `m` stay.
fn linked(sources: &Sources, plain: &[Step], d: usize, m: usize) -> Vec<usize> {
    let mut order = vec![d];
    let mut left: Vec<usize> = (0..m.max(d + 1)).filter(|&i| i != d).collect();
    let ties = equalities(plain.iter().flat_map(|s| &s.conds), sources);
    while !left.is_empty() {
        let at = left.iter().position(|&i| tied(&ties, i, &order)).unwrap_or(0);
        order.push(left.remove(at));
    }
    order.extend((0..sources.len()).filter(|i| !order.contains(i)).collect::<Vec<_>>());
    order
}

/// The columns whose NULL a condition refuses.
fn refuses(c: &Expr, sources: &Sources) -> Vec<usize> {
    let es: &[&Expr] = match c {
        _ if !pure(c) => return Vec::new(),
        Expr::Binary(op, a, b) if matches!(op.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=") => &[a, b],
        Expr::In { e, .. } | Expr::Between { e, .. } | Expr::Is { e, what: Lit::Null, not: true } => &[e],
        _ => return Vec::new(),
    };
    es.iter().filter_map(|e| cell_of(e, sources)).map(|(si, _)| si).collect()
}

/// LEFT JOINs whose NULLs a later condition refuses become inner joins. A
/// condition says so for what is in the same brackets as its join (the ON of
/// LEFT JOINed brackets: for what is in them), the WHERE for all. Was there
/// one?
fn drop_nulls(sources: &mut Sources, always: &[Expr]) -> bool {
    // Every pair of brackets: where, which there, how many tables.
    let groups: Vec<(usize, usize, usize)> = sources.iter().enumerate().flat_map(|(at, s)| s.groups.iter().enumerate().map(move |(gi, g)| (at, gi, g.len))).collect();
    let within = |a: &(usize, usize, usize), b: &(usize, usize, usize)| a.0 >= b.0 && a.0 + a.2 <= b.0 + b.2 && (a.0, a.1) > (b.0, b.1);
    let holds = |g: &(usize, usize, usize), si: usize| (g.0..g.0 + g.2).contains(&si);
    let mut found: Vec<(usize, Option<(usize, usize, usize)>)> = Vec::new();
    let mut look = |conds: &[Expr], scope: Option<(usize, usize, usize)>| {
        found.extend(conds.iter().flat_map(|c| refuses(c, sources)).filter(|&si| scope.is_none_or(|g| holds(&g, si))).map(|si| (si, scope)));
    };
    let parts = |on: &Option<Expr>| {
        let mut out = Vec::new();
        on.iter().for_each(|on| conjuncts(on, &mut out));
        out
    };
    look(always, None);
    for (si, s) in sources.iter().enumerate().filter(|(_, s)| !s.left) {
        look(&parts(&s.on), groups.iter().filter(|g| holds(g, si)).max_by_key(|g| (g.0, g.1)).copied());
    }
    for g in &groups {
        let j = &sources[g.0].groups[g.1];
        look(&parts(&j.on), if j.left { Some(*g) } else { groups.iter().filter(|o| within(g, o)).max_by_key(|o| (o.0, o.1)).copied() });
    }
    let mut any = false;
    for (si, scope) in found {
        any |= std::mem::take(&mut sources.list[si].left);
        for g in groups.iter().filter(|g| holds(g, si) && scope.is_none_or(|s| within(g, &s))) {
            any |= std::mem::take(&mut sources.list[g.0].groups[g.1].left);
        }
    }
    any
}

/// Make of the joins what can be done in more ways, with the same rows:
/// - a LEFT JOIN whose NULLs the WHERE (or a later ON) refuses is an inner
///   join;
/// - inner joins in brackets that are inner joined need no brackets;
/// - of inner joins in brackets (`a JOIN b RIGHT JOIN c` is `c LEFT JOIN
///   (a JOIN b)`), the table that the outer ON is about goes
///   first, or all of them would be joined anew for each row of c.
pub(super) fn tighten(sources: &mut Sources, filter: Option<&Expr>, ctx: &Ctx) {
    if !sources.iter().any(|s| s.left || !s.groups.is_empty()) {
        return;
    }
    let mut always = Vec::new();
    filter.iter().for_each(|f| conjuncts(f, &mut always));
    // An illegal mix of collations is an error once two rows are compared:
    // as many as before must be.
    let mut mixed = false;
    let ons = sources.iter().flat_map(|s| s.on.iter().chain(s.groups.iter().filter_map(|g| g.on.as_ref())));
    ons.chain(&always).for_each(|e| walk(e, &mut |x| if let Expr::Binary(op, a, b) = x {
        mixed |= matches!(op.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=") && crate::eval::mode_of(a, b, op, ctx).is_err();
    }));
    if mixed {
        return;
    }
    while drop_nulls(sources, &always) {}
    in_brackets(&mut sources.list);
    let using = sources.iter().any(|s| !s.using.is_empty());
    for at in (1..sources.len()).rev() {
        // (Innermost first.)
        for gi in (0..sources[at].groups.len()).rev() {
            let g = sources[at].groups[gi].clone();
            let all = at..at + g.len;
            if gi + 1 != sources[at].groups.len() || sources[all.clone()].iter().any(|s| s.left) || sources[at + 1..all.end].iter().any(|s| !s.groups.is_empty()) {
                break;
            }
            let mut on = Vec::new();
            g.on.iter().for_each(|e| conjuncts(e, &mut on));
            if !using {
                turn(sources, all.clone(), &on);
            }
            if !g.left {
                if on.iter().any(|c| refs(c, sources).is_none()) {
                    break;
                }
                sources.list[at].groups.pop();
                place(sources, all, on);
            }
        }
    }
    in_brackets(&mut sources.list);
}

/// Put each condition at the last table it reads of these.
fn place(sources: &mut Sources, all: std::ops::Range<usize>, conds: Vec<Expr>) {
    for c in conds {
        let at = refs(&c, sources).into_iter().flatten().filter(|i| all.contains(i)).max().unwrap_or(all.end - 1);
        let on = &mut sources.list[at].on;
        *on = Some(match on.take() {
            Some(o) => Expr::Binary("and".into(), Box::new(o), Box::new(c)),
            None => c,
        });
    }
}

/// Of inner joined tables in brackets, let one lead that the ON of the
/// brackets ties to the tables before them, then those tied to it.
fn turn(sources: &mut Sources, all: std::ops::Range<usize>, on: &[Expr]) {
    let mut inner = Vec::new();
    sources[all.clone()].iter().flat_map(|s| &s.on).for_each(|e| conjuncts(e, &mut inner));
    if !clear(sources, on.iter().chain(&inner)) || inner.iter().any(|c| refs(c, sources).is_none()) {
        return;
    }
    let sides = |c: &Expr| match c {
        Expr::Binary(op, a, b) if op == "=" => Some((refs(a, sources)?, refs(b, sources)?)),
        _ => None,
    };
    let ties = |conds: &[Expr], i: usize, to: &dyn Fn(usize) -> bool| {
        let one = |a: &[usize], b: &[usize]| !a.is_empty() && a.iter().all(|&x| x == i) && !b.is_empty() && b.iter().all(|&x| to(x));
        conds.iter().filter_map(sides).any(|(a, b)| one(&a, &b) || one(&b, &a))
    };
    let before = |x: usize| x < all.start;
    if ties(on, all.start, &before) {
        return;
    }
    let Some(first) = all.clone().find(|&i| ties(on, i, &before)) else { return };
    let mut order = vec![first];
    while order.len() < all.len() {
        let mut left = all.clone().filter(|i| !order.contains(i));
        let next = left.clone().find(|&i| ties(&inner, i, &|x| order.contains(&x))).or(left.next()).unwrap();
        order.push(next);
    }
    let groups = std::mem::take(&mut sources.list[all.start].groups);
    let moved: Vec<Source> = order.iter().map(|&i| Source { on: None, ..sources[i].clone() }).collect();
    sources.list.splice(all.clone(), moved);
    sources.list[all.start].groups = groups;
    sources.found.borrow_mut().clear();
    place(sources, all, inner);
}

struct Lead<'a> {
    /// Where each table is written.
    order: &'a [usize],
    /// The rows' places must order them as nested loops do.
    stable: bool,
    /// A row's place is that of the second table's row, then that of the
    /// first's.
    paired: bool,
    /// How the first table would be read for the rows of the others.
    instead: Option<(&'a Step, &'a Sources, usize)>,
    /// The first of two tables is LEFT JOINed to the second: the second's
    /// rows without a match come last, with NULLs. What all rows must meet.
    outer: Option<&'a [Expr]>,
}

/// `spread` with the first of `sources` as the long table.
fn lead(sources: &Sources, filter: &[Expr], how: &Lead, rd: &dyn Reader, ctx: &mut Ctx, work: &(dyn Fn(&mut Rows) + Sync)) -> bool {
    let Lead { order, stable, paired, instead, outer } = *how;
    let every = outer.map(|_| filter);
    let t = &sources[0].def;
    let n = sources.len();
    let none: Row = vec![None; n];
    let mine = own(0, filter, sources);
    let (start, end) = match plan_worth(&sources[0], 0, &mine, sources, &none, rd, ctx) {
        None if anyof::serves(sources, &mine, rd, ctx) => return false,
        None => (prefix(t.id, 0), prefix(t.id, 1)),
        Some(p) if p.index.is_none() => match &merge_ranges(&p.ranges)[..] {
            [(a, b)] => (a.clone(), b.clone()),
            _ => return false,
        },
        Some(_) => return false,
    };
    // Is it long, and may it be read so? (Not in a transaction, which notes
    // what is read: so nothing is before this.)
    if !rd.parallel(&start, &end, &|_| {}) {
        return false;
    }
    let by = RowsBy::new(t, sources[0].need.as_deref(), rd);
    // The table whose rows would each look up some of this one's: if they are
    // a handful, that is the end of it.
    let mut x: Vec<usize> = match instead {
        Some((Step { fast: Some(f), .. }, written, _)) => f.parts.iter().filter_map(|(_, e, _)| refs(e, written)).flatten().collect(),
        _ => Vec::new(),
    };
    x.sort();
    x.dedup();
    if let &[x] = &x[..] {
        let j = order.iter().position(|&o| o == x).unwrap();
        let few = BY_INDEX / MANY;
        let ranges = match plan_worth(&sources[j], j, &own(j, filter, sources), sources, &none, rd, ctx) {
            Some(p) => merge_ranges(&p.ranges),
            None => vec![(prefix(sources[j].def.id, 0), prefix(sources[j].def.id, 1))],
        };
        let mut n = 0;
        for (a, b) in &ranges {
            n += rd.scan(a, b, few + 1 - n).len();
            if n > few {
                break;
            }
        }
        if n <= few {
            return false;
        }
    }
    let plan = steps(sources, filter, ctx);
    if stable && !(1 + usize::from(paired)..n).all(|j| pk_order(sources, &plan[j], j, rd, ctx)) {
        return false;
    }
    // (div0 is a shared flag, so what a thread meets is seen here.)
    let (list, base, zone) = (&sources.list, &ctx.clone(), crate::zone::here());
    // Its rows that pass its own conditions, once one needs to know.
    let mut long = None;
    let mut count = || {
        *long.get_or_insert_with(|| {
            let all = AtomicUsize::new(0);
            by.rd().parallel(&start, &end, &|rows| {
                let _zone = zone.enter();
                let sources = Sources { list: list.clone(), found: Vec::new().into(), calm: false.into() };
                let mut ctx = Ctx { rng: 0, ..base.clone() };
                let step = steps(&sources, filter, &mut ctx).swap_remove(0);
                let mut n = 0;
                rows(&mut |_, _, v| {
                    n += usize::from(step.pick.passes(v).unwrap_or(true));
                    true
                });
                all.fetch_add(n, Ordering::Relaxed);
            });
            all.into_inner()
        })
    };
    let mut held: Vec<Arc<Buffer>> = Vec::new();
    for j in 1..n {
        let b = Buffer::build(sources, &plan[j], j, rd, None, Some(HOLD), every, ctx).or_else(|| {
            let most = count().saturating_mul(8);
            if most <= HOLD { None } else { Buffer::build(sources, &plan[j], j, rd, None, Some(most), every, ctx) }
        });
        match b {
            // (Every row with every row is not what threads are for.)
            Some(b) if order[0] == 0 || !b.probe.is_empty() || b.rows.len() <= 1000 => held.push(Arc::new(b)),
            _ => return false,
        }
    }
    // Reading the first table by an index for the rows of the others may be
    // less work than reading all of it.
    let mut most = usize::MAX;
    if let Some((Step { fast: Some(f), .. }, written, d)) = instead {
        let &[x] = &x[..] else { return false };
        let rows = &held[order.iter().position(|&o| o == x).unwrap() - 1].rows;
        let (mut asked, mut got) = (0, 0);
        let mut row: Row = vec![None; n];
        for r in (0..rows.len()).step_by(rows.len().div_ceil(16).max(1)) {
            rows.show(r, &mut row[x]);
            asked += 1;
            if let Key::Bytes(k) = f.key(&written[d].def, written, &row, ctx) {
                let (from, to) = f.range(k);
                got += rd.scan(&from, &to, MANY).len();
            }
        }
        let lookups = rows.len() * got / asked.max(1);
        if lookups < BY_INDEX {
            return false;
        }
        most = lookups.saturating_mul(AS_MANY);
    }
    let matched: Vec<AtomicBool> = outer.iter().flat_map(|_| (0..held[0].rows.len()).map(|_| AtomicBool::new(false))).collect();
    let read = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let moves = order.iter().enumerate().any(|(a, b)| a != *b);
    let written = || Sources { list: (0..n).map(|i| list[order.iter().position(|&o| o == i).unwrap()].clone()).collect(), found: Vec::new().into(), calm: false.into() };
    let ran = by.rd().parallel(&start, &end, &|rows| {
        let _zone = zone.enter();
        let sources = Sources { list: list.clone(), found: Vec::new().into(), calm: false.into() };
        let written = written();
        let mut ctx = Ctx { rng: 0, ..base.clone() };
        let steps = steps(&sources, filter, &mut ctx);
        for (s, b) in steps[1..].iter().zip(&held) {
            let _ = s.held.set(Some(b.clone()));
        }
        let at = at_levels(&sources, filter);
        let last: Vec<Check> = filter.iter().zip(&at).filter(|(_, l)| l.is_none()).map(|(c, _)| c).chain(outer.into_iter().flatten()).map(|c| Check::new(c, &sources, &ctx)).collect();
        let jn = Joins { sources: &sources, steps: &steps, stable: true, rd: &Nothing, from: None, nth: Cell::new(0) };
        let (first, ncols) = (&steps[0], sources[0].def.columns.len());
        work(&mut |each| {
            let mut row: Row = vec![None; n];
            let mut out: Row = vec![None; n];
            let mut seen = 0;
            let mut one = |at: u64, v: &[u8]| -> Result<(), String> {
                seen += 1;
                if seen == TALLY {
                    seen = 0;
                    if read.fetch_add(TALLY, Ordering::Relaxed) > most {
                        return Err(GAVE_UP.into());
                    }
                }
                if !first.pick.passes(v)? {
                    return Ok(());
                }
                let r = row[0].get_or_insert_with(|| Vec::new().into());
                first.pick.decode_into(v, ncols, r.own())?;
                for c in &first.checks[first.tested..] {
                    if !c.passes(&sources, &row, &mut ctx)? {
                        return Ok(());
                    }
                }
                jn.run(1, 0, n, &mut row, &mut ctx, &mut |row, ctx| {
                    if outer.is_some() {
                        matched[jn.nth.get() as usize].store(true, Ordering::Relaxed);
                    }
                    for c in &last {
                        if !c.passes(&sources, row, ctx)? {
                            return Ok(true);
                        }
                    }
                    let at = if paired { pair(jn.nth.get(), at).ok_or(GAVE_UP)? } else { at };
                    if moves {
                        as_written(row, &mut out, order, |r| each(&written, r, at, ctx))?;
                    } else {
                        each(&sources, row, at, ctx)?;
                    }
                    Ok(true)
                })
                .map(|_| ())
            };
            rows(&mut |at, _, v| {
                let ok = one(at, v).is_ok();
                if !ok {
                    failed.store(true, Ordering::Release);
                }
                ok
            });
            !failed.load(Ordering::Acquire)
        });
    });
    let failed = failed.into_inner();
    let Some(after) = outer.filter(|_| ran && !failed) else { return ran && !failed };
    // (The threads are done: this one makes the last part.)
    let written = written();
    let checks: Vec<Check> = after.iter().map(|c| Check::new(c, &written, ctx)).collect();
    let ok = Cell::new(false);
    let ctx = RefCell::new(ctx.clone());
    work(&mut |each| {
        let ctx = &mut *ctx.borrow_mut();
        let mut one = |i: usize| -> Result<(), String> {
            let mut row: Row = vec![None, None];
            held[0].rows.show(i, &mut row[0]);
            for c in &checks {
                if !c.passes(&written, &row, ctx)? {
                    return Ok(());
                }
            }
            each(&written, &row, if paired { pair(i as u32, 0).ok_or(GAVE_UP)? } else { 1 << 63 | i as u64 }, ctx)
        };
        ok.set((0..held[0].rows.len()).filter(|&i| !matched[i].load(Ordering::Relaxed)).all(|i| one(i).is_ok()));
        ok.get()
    });
    ok.get()
}


/// One place from that of a held row and that of a row of the table read
/// (stretch and row in it, `Reader::parallel`), if they fit.
fn pair(held: u32, at: u64) -> Option<u64> {
    let (stretch, row) = (at >> 40, at & ((1 << 40) - 1));
    (held < 1 << 22 && stretch < 1 << 22 && row < 1 << 20).then_some(u64::from(held) << 42 | stretch << 20 | row)
}

/// Where every table is held, nothing is read.
struct Nothing;
impl Reader for Nothing {
    fn get(&self, _: &[u8]) -> Option<Vec<u8>> {
        unreachable!("a held table was read")
    }
    fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        unreachable!("a held table was read")
    }
}

/// The groups of a join, made on several threads.
pub(super) fn group_spread(how: &Grouping, sources: &Sources, filter: &[Expr], stable: bool, rd: &dyn Reader, ctx: &mut Ctx, charge: &Charge) -> Option<Groups> {
    if !how.splits() {
        return None;
    }
    let parts = Mutex::new(Vec::new());
    let again = || {
        // (Its charge is given back too.)
        parts.lock().unwrap().clear();
        charge.sub(charge.0.load(Ordering::Acquire));
    };
    let ok = spread(sources, filter, stable, rd, ctx, &again, &|rows| {
        let mut groups = Groups::default();
        if rows(&mut |sources, row, at, ctx| groups.feed(how, sources, row, at, ctx, charge)) {
            parts.lock().unwrap().push(groups);
        }
    });
    if !ok {
        return None;
    }
    put_together(parts.into_inner().unwrap(), charge)
}

/// One output row of a join and its ORDER BY keys.
type Out = (Vec<Value>, Vec<Value>);

/// The rows of a join, worked out on several threads by `make`, in the order
/// one thread gives them. With `top` (an order, and how many) only the first
/// of them in that order.
pub(super) fn rows_spread(sources: &Sources, filter: &[Expr], stable: bool, top: Option<(&(dyn Fn(&Out, &Out) -> std::cmp::Ordering + Sync), usize)>, make: &(dyn Fn(&Sources, &Row, &mut Ctx) -> Result<Out, String> + Sync), rd: &dyn Reader, ctx: &mut Ctx, charge: &Charge) -> Option<Vec<Out>> {
    let parts = Mutex::new(Vec::new());
    let size = |o: &Out| row_bytes(&o.0) + row_bytes(&o.1);
    let cut = |list: &mut Vec<(u64, Out)>| {
        if let Some((by, w)) = top.filter(|(_, w)| list.len() > *w) {
            // (Stable, and a thread's rows come by place.)
            list.sort_by(|a, b| by(&a.1, &b.1).then(a.0.cmp(&b.0)));
            list.drain(w..).map(|(_, o)| size(&o)).sum()
        } else { 0 }
    };
    let again = || {
        parts.lock().unwrap().clear();
        charge.sub(charge.0.load(Ordering::Acquire));
    };
    let ok = spread(sources, filter, stable, rd, ctx, &again, &|rows| {
        let mut list: Vec<(u64, Out)> = Vec::new();
        let mut fresh = 0;
        let ok = rows(&mut |sources, row, at, ctx| {
            let o = make(sources, row, ctx)?;
            let n = size(&o);
            fresh += n;
            list.push((at, o));
            let room = charge.add(n);
            if list.len() > MAX_RESULT_ROWS {
                return Err("too many rows".into());
            }
            if top.is_some_and(|(_, w)| room.is_err() || fresh > 4 << 20 || list.len() > w.saturating_mul(2).saturating_add(100)) {
                let dropped = cut(&mut list);
                fresh = 0;
                return charge.after_cut(if room.is_err() { n } else { 0 }, dropped);
            }
            room
        });
        if ok {
            charge.sub(cut(&mut list));
            parts.lock().unwrap().push(list);
        }
    });
    if !ok {
        return None;
    }
    let mut all: Vec<(u64, Out)> = parts.into_inner().unwrap().into_iter().flatten().collect();
    all.sort_by_key(|(at, _)| *at);
    (all.len() <= MAX_RESULT_ROWS).then(|| all.into_iter().map(|(_, o)| o).collect())
}
