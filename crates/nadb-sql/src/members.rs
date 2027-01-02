//! The answer of a subquery, kept for the statement if no row outside
//! changes it, and what is looked up in it: `x IN (SELECT ...)`, rows, and
//! `x op ANY / ALL (SELECT ...)`. Equal values are found by the keys a join
//! has (join.rs), the smallest and the largest value answer `<` and `>`.
//! Whatever has no key is compared row by row.

use super::join::{join_key, JoinKey, KeyKind};
use super::*;
use crate::eval::{as_float, compare_in};
use std::cell::RefCell;
use std::cmp::Ordering;

#[derive(Default)]
pub struct Answer {
    pub cols: usize,
    pub rows: Vec<Vec<Value>>,
    /// It stays the same for the whole statement: worth a set.
    pub kept: bool,
    pub charge: Option<Arc<Charge>>,
    #[allow(clippy::type_complexity)]
    sets: RefCell<Vec<(Vec<Expr>, Vec<Option<TextMode>>, Option<Rc<Set>>)>>,
}

/// Where a value of a row is.
pub enum From {
    /// A column of the subquery.
    Column(usize),
    /// Worked out from it, for each row.
    Made(Vec<Value>),
}

/// The rows as values to compare with, each under its collation.
pub struct Set {
    from: Vec<From>,
    modes: Vec<Option<TextMode>>,
    like: Vec<KeyKind>,
    /// Which values of a row are not NULL (a bit each), as they occur.
    shapes: Vec<u64>,
    shape: Vec<u64>,
    #[allow(clippy::type_complexity)]
    indexes: RefCell<HashMap<(u64, u64, u64), Rc<Index>>>,
    /// The rows of the smallest and the largest value.
    ends: Option<(usize, usize)>,
    /// All of them, if it is one column of whole numbers (and NULLs).
    ints: Option<Ints>,
    charge: Charge,
}

/// Whole numbers to look one up in: a bit for each from the smallest on if
/// they are close together, else in order.
enum Ints {
    Bits(i64, Vec<u64>),
    Sorted(Vec<i64>),
}

impl Ints {
    fn new(mut v: Vec<i64>) -> Ints {
        v.sort_unstable();
        v.dedup();
        let (lo, hi) = (v.first().copied().unwrap_or(0), v.last().copied().unwrap_or(0));
        // (No more bytes than the numbers themselves take.)
        let span = hi.abs_diff(lo);
        if span / 64 >= v.len() as u64 {
            return Ints::Sorted(v);
        }
        let mut bits = vec![0u64; (span / 64) as usize + 1];
        for x in v {
            let at = x.abs_diff(lo);
            bits[(at / 64) as usize] |= 1 << (at % 64);
        }
        Ints::Bits(lo, bits)
    }

    fn has(&self, x: i64) -> bool {
        match self {
            Ints::Sorted(v) => v.binary_search(&x).is_ok(),
            Ints::Bits(lo, bits) => {
                let at = x.abs_diff(*lo);
                x >= *lo && bits.get((at / 64) as usize).is_some_and(|b| b >> (at % 64) & 1 == 1)
            }
        }
    }
}

/// The first and last row of each key, and the row after each.
struct Index {
    first: HashMap<Vec<JoinKey>, (u32, u32)>,
    next: Vec<u32>,
}

const END: u32 = u32::MAX;

/// What a value is compared as.
#[derive(PartialEq, Clone, Copy)]
enum Class {
    Number,
    Text,
    Bytes,
    Other,
}

impl KeyKind {
    /// The class of all values it was made of.
    fn class(&self) -> Class {
        match (self.number(), self.text, self.bytes) {
            (true, false, false) => Class::Number,
            (false, true, false) => Class::Text,
            (false, false, true) => Class::Bytes,
            _ => Class::Other,
        }
    }
    fn number(&self) -> bool {
        self.whole || self.dec || self.float
    }
}

impl Answer {
    pub fn new(cols: usize, rows: Vec<Vec<Value>>) -> Answer {
        Answer { cols, rows, ..Answer::default() }
    }

    /// The set of `what` (one expression for each value; `from` tells where
    /// they are), made when first asked for. None: it cannot be one.
    pub fn set(&self, what: &[&Expr], modes: &[Option<TextMode>], from: &mut dyn FnMut(&Expr) -> Result<From, String>) -> Result<Option<Rc<Set>>, String> {
        let mut sets = self.sets.borrow_mut();
        if let Some(s) = sets.iter().find(|s| s.1 == modes && s.0.iter().eq(what.iter().copied())) {
            return Ok(s.2.clone());
        }
        let from = what.iter().map(|e| from(e)).collect::<Result<Vec<_>, _>>()?;
        let set = Set::new(&self.rows, from, modes).map(Rc::new);
        sets.push((what.iter().map(|e| (*e).clone()).collect(), modes.to_vec(), set.clone()));
        Ok(set)
    }
}

impl Set {
    fn new(rows: &[Vec<Value>], from: Vec<From>, modes: &[Option<TextMode>]) -> Option<Set> {
        let n = from.len();
        if n > 32 || rows.len() >= END as usize {
            return None;
        }
        let mut s = Set { from, modes: modes.to_vec(), like: vec![KeyKind::default(); n], shapes: Vec::new(), shape: Vec::new(), indexes: RefCell::default(), ends: None, ints: None, charge: Charge::default() };
        let made: usize = s.from.iter().map(|f| if let From::Made(v) = f { row_bytes(v) } else { 0 }).sum();
        s.charge.add(made + rows.len() * 8).ok()?;
        for r in 0..rows.len() {
            let mut shape = 0;
            for c in 0..n {
                let v = s.at(rows, r, c);
                if !v.is_null() {
                    let kind = KeyKind::of(v, modes[c])?;
                    s.like[c] = s.like[c].and(kind);
                    shape |= 1 << c;
                }
            }
            if !s.shapes.contains(&shape) {
                s.shapes.push(shape);
            }
            s.shape.push(shape);
        }
        if n == 1 && s.like[0].class() != Class::Other && !(s.like[0].float && (s.like[0].whole || s.like[0].dec)) {
            for r in (0..rows.len()).filter(|&r| s.shape[r] != 0) {
                let (lo, hi) = s.ends.unwrap_or((r, r));
                let than = |o: usize| compare_in(s.at(rows, r, 0), s.at(rows, o, 0), modes[0]);
                s.ends = Some((if than(lo) == Some(Ordering::Less) { r } else { lo }, if than(hi) == Some(Ordering::Greater) { r } else { hi }));
            }
        }
        if n == 1 {
            let of = |r| match s.at(rows, r, 0) {
                Value::Int(i) => Some(Some(*i)),
                Value::Null => Some(None),
                _ => None,
            };
            if let Some(v) = (0..rows.len()).map(of).collect::<Option<Vec<_>>>() {
                let v: Vec<i64> = v.into_iter().flatten().collect();
                s.charge.add(v.len() * 8 + 8).ok()?;
                s.ints = Some(Ints::new(v));
            }
        }
        Some(s)
    }

    fn at<'a>(&'a self, rows: &'a [Vec<Value>], r: usize, c: usize) -> &'a Value {
        match &self.from[c] {
            From::Column(i) => &rows[r][*i],
            From::Made(v) => &v[r],
        }
    }

    /// Is the row `x` one of them (`x = ANY`)? Outside None: that has to be
    /// asked row by row.
    pub fn has(&self, rows: &[Vec<Value>], x: &[Value]) -> Option<Option<bool>> {
        if let (Some(all), [Value::Int(i)]) = (&self.ints, x) {
            return Some(match all.has(*i) {
                true => Some(true),
                false if self.shapes.contains(&0) => None,
                false => Some(false),
            });
        }
        let all = (1u64 << x.len()) - 1;
        let (mut mask, mut floats) = (0u64, 0u64);
        for (c, v) in x.iter().enumerate().filter(|(_, v)| !v.is_null()) {
            mask |= 1 << c;
            let l = self.like[c];
            if l.class() == Class::Other && self.shapes.iter().any(|s| s >> c & 1 == 1) {
                return None;
            }
            let kind = KeyKind::of(v, self.modes[c])?;
            match (kind.class(), l.class()) {
                (_, Class::Other) => {} // only NULLs there
                // A text and a number are compared as floats.
                (Class::Text, Class::Number) | (Class::Number, Class::Text) => floats |= 1 << c,
                (a, b) if a != b => return None,
                _ if l.and(kind).ok() => {}
                // (Decimals among themselves, and with whole numbers, are
                // compared exactly.)
                _ if kind.float || !l.whole && !l.dec => floats |= 1 << c,
                _ => return None,
            }
        }
        let mut unknown = false;
        for &shape in &self.shapes {
            let by = shape & mask;
            let sure = by == all;
            if (sure || !unknown) && (by == 0 || self.meets(rows, x, shape, by, floats & by)?) {
                if sure {
                    return Some(Some(true));
                }
                unknown = true;
            }
        }
        Some(if unknown { None } else { Some(false) })
    }

    /// Is there a row of this shape with the values of `x` in `by`? Those
    /// in `floats` are compared as floats.
    fn meets(&self, rows: &[Vec<Value>], x: &[Value], shape: u64, by: u64, floats: u64) -> Option<bool> {
        let columns = || (0..x.len()).filter(move |c| by >> c & 1 == 1);
        let key = |v: &Value, c: usize| if floats >> c & 1 == 1 { as_float(v).map(JoinKey::float) } else { join_key(v, self.modes[c]).map(|k| k.0) };
        let index = self.indexes.borrow().get(&(shape, by, floats)).cloned();
        let index = match index {
            Some(i) => i,
            None => {
                let mut i = Index { first: HashMap::new(), next: vec![END; rows.len()] };
                let mut bytes = rows.len() * 4;
                for r in (0..rows.len()).filter(|&r| self.shape[r] == shape) {
                    let k = columns().map(|c| key(self.at(rows, r, c), c)).collect::<Option<Vec<_>>>()?;
                    bytes += 64 + k.iter().map(JoinKey::bytes).sum::<usize>();
                    let ends = i.first.entry(k).or_insert((r as u32, r as u32));
                    if ends.1 != r as u32 {
                        i.next[ends.1 as usize] = r as u32;
                        ends.1 = r as u32;
                    }
                }
                self.charge.add(bytes).ok()?;
                let i = Rc::new(i);
                self.indexes.borrow_mut().insert((shape, by, floats), i.clone());
                i
            }
        };
        let k = columns().map(|c| key(&x[c], c)).collect::<Option<Vec<_>>>()?;
        let mut r = index.first.get(&k).map_or(END, |e| e.0);
        // (Large numbers share a key.)
        while r != END {
            if columns().all(|c| compare_in(&x[c], self.at(rows, r as usize, c), self.modes[c]) == Some(Ordering::Equal)) {
                return Some(true);
            }
            r = index.next[r as usize];
        }
        Some(false)
    }

    /// Makes what `equal` looks up in; false: there is no room for it.
    fn ready(&self, rows: &[Vec<Value>]) -> bool {
        let all = (1u64 << self.from.len()) - 1;
        let Some(r) = self.shape.iter().position(|s| *s == all) else { return true };
        let x: Vec<Value> = (0..self.from.len()).map(|c| self.at(rows, r, c).clone()).collect();
        self.meets(rows, &x, all, all, 0).is_some()
    }

    /// The rows equal to `x` that `too` lets through, in order (`one`: the
    /// first of them); None: to be asked one by one.
    fn equal(&self, rows: &[Vec<Value>], x: &[Value], too: &dyn Fn(&[Value]) -> bool, one: bool) -> Option<Vec<usize>> {
        let all = (1u64 << x.len()) - 1;
        if x.iter().any(Value::is_null) || !self.shapes.contains(&all) {
            return Some(Vec::new());
        }
        if x.iter().enumerate().any(|(c, v)| KeyKind::of(v, self.modes[c]).is_none_or(|k| !k.and(self.like[c]).ok())) {
            return None;
        }
        self.meets(rows, x, all, all, 0)?;
        let index = self.indexes.borrow().get(&(all, all, 0)).cloned()?;
        let k = x.iter().enumerate().map(|(c, v)| join_key(v, self.modes[c]).map(|k| k.0)).collect::<Option<Vec<_>>>()?;
        let (mut out, mut r) = (Vec::new(), index.first.get(&k).map_or(END, |e| e.0));
        while r != END {
            if x.iter().enumerate().all(|(c, v)| compare_in(v, self.at(rows, r as usize, c), self.modes[c]) == Some(Ordering::Equal)) && too(&rows[r as usize]) {
                out.push(r as usize);
                if one {
                    break;
                }
            }
            r = index.next[r as usize];
        }
        Some(out)
    }

    /// `x op ANY`, or `x op ALL`. Outside None: as for `has`.
    pub fn compares(&self, rows: &[Vec<Value>], x: &Value, op: &str, all: bool) -> Option<Option<bool>> {
        if all {
            let other = match op {
                "=" => "<>",
                "<>" | "!=" => "=",
                "<" => ">=",
                "<=" => ">",
                ">" => "<=",
                ">=" => "<",
                _ => return None,
            };
            return self.compares(rows, x, other, false).map(|r| r.map(|r| !r));
        }
        if op == "=" {
            return self.has(rows, std::slice::from_ref(x));
        }
        if x.is_null() {
            return Some(None);
        }
        // (Without an end there are only NULLs, if they can be compared.)
        if self.ends.is_none() && self.shapes.iter().any(|s| *s != 0) {
            return None;
        }
        if let Some((lo, hi)) = self.ends {
            match (KeyKind::of(x, self.modes[0])?.class(), self.like[0].class()) {
                (a, b) if a == b => {}
                (Class::Text, Class::Number) => {}
                _ => return None,
            }
            let to = |r: usize| compare_in(x, self.at(rows, r, 0), self.modes[0]);
            let (lo, hi) = (to(lo)?, to(hi)?);
            if match op {
                "<" => hi == Ordering::Less,
                "<=" => hi != Ordering::Greater,
                ">" => lo == Ordering::Greater,
                ">=" => lo != Ordering::Less,
                "<>" | "!=" => lo != Ordering::Equal || hi != Ordering::Equal,
                _ => return None,
            } {
                return Some(Some(true));
            }
        }
        Some(if self.shapes.contains(&0) { None } else { Some(false) })
    }
}

/// A subquery that reads the row outside only as `column = outer column`
/// (and, beside one such, as `column <> outer column` or the like), asked
/// often: its table is read once, without those conditions, and each row
/// outside finds its rows by key.
pub struct Linked {
    pub of: Select,
    since: std::time::Instant,
    calls: u32,
    /// Once the calls took so long it is tried before their number says so:
    /// each may read a whole table.
    patience: std::time::Duration,
    way: Way,
}

enum Way {
    /// EXISTS of an aggregate: true.
    Always,
    /// To be tried at this many calls.
    At(u32),
    Never,
    Held(Box<Held>),
    /// An index leads to its rows: each row outside reads its own.
    Keyed(Box<Keyed>),
}

type Outer = Vec<(Option<String>, String, Kind)>;

struct Held {
    /// All rows: the subquery's columns (so many), its keys, and what is
    /// compared in another way.
    all: Answer,
    cols: usize,
    /// The columns outside that the keys equal, and the others: which
    /// outcomes of the comparison pass (less, equal, greater).
    outer: Outer,
    beside: Vec<Beside>,
    /// What it gives where no row is found (aggregates give a row then too).
    none: Option<Vec<Value>>,
    _charges: Vec<Arc<Charge>>,
}

/// `mine op theirs`, `op` another than `=`.
struct Beside {
    mine: Expr,
    op: String,
    theirs: (Option<String>, String, Kind),
    mode: Option<TextMode>,
}

impl Beside {
    fn passes(&self, mine: &Value, theirs: &Value) -> bool {
        compare_in(mine, theirs, self.mode).is_some_and(|o| match self.op.as_str() {
            "<>" => o != Ordering::Equal,
            "<" => o == Ordering::Less,
            "<=" => o != Ordering::Greater,
            ">" => o == Ordering::Greater,
            _ => o != Ordering::Less,
        })
    }
}

/// The subquery as a join of the row outside with its table.
struct Keyed {
    again: join::Again,
    outer: Outer,
    modes: crate::eval::Modes,
    /// The columns it gives, or its aggregates: of which column (None:
    /// COUNT(*)), and with what state they start.
    items: Vec<usize>,
    aggs: Vec<(Expr, Option<usize>, Option<TextMode>, Option<u8>)>,
}

impl Keyed {
    fn answer(&self, x: Vec<Value>, exists: bool, rd: &dyn Reader, ctx: &mut Ctx) -> Result<Answer, String> {
        if exists {
            let mut any = false;
            self.again.rows(x, false, rd, ctx, &mut |_, _| {
                any = true;
                Ok(false)
            })?;
            return Ok(Answer::new(0, if any { vec![Vec::new()] } else { Vec::new() }));
        }
        if self.aggs.is_empty() {
            let mut rows = Vec::new();
            self.again.rows(x, true, rd, ctx, &mut |row, _| {
                rows.push(self.items.iter().map(|&c| row[c].clone()).collect());
                Ok(true)
            })?;
            return Ok(Answer::new(self.items.len(), rows));
        }
        let mut states = self.aggs.iter().map(|(e, _, mode, scale)| AggState::new(e, *mode).map(|a| a.with_scale(*scale))).collect::<Result<Vec<_>, _>>()?;
        let (charge, mut at) = (Charge::default(), 0);
        self.again.rows(x, true, rd, ctx, &mut |row, ctx| {
            at += 1;
            for (st, (e, col, ..)) in states.iter_mut().zip(&self.aggs) {
                match col {
                    Some(c) if row[*c].is_null() => {}
                    Some(c) => st.take(&row[*c], at, &charge)?,
                    None => st.add(e, &|_, _| None, at, ctx, &charge)?,
                }
            }
            Ok(true)
        })?;
        let row = states.into_iter().map(|s| s.finish(&mut 0, ctx)).collect::<Result<Vec<_>, _>>()?;
        Ok(Answer::new(row.len(), vec![row]))
    }
}

/// What `keyed` needs to know of a subquery: its table, the conditions on
/// that alone, and `its column = column outside` (with that one's type).
struct Links<'a> {
    of: &'a Select,
    rest: &'a [Expr],
    mine: &'a [Expr],
    outer: &'a [(Option<String>, String, Kind)],
    beside: &'a [Beside],
}

fn keyed(l: &Links, mut inner: Sources, exists: bool, cat: &Catalog, s: &Session, ctx: &mut Ctx) -> Option<Keyed> {
    const ROW: &str = "\0row";
    let src = &inner[0];
    let t = src.def.clone();
    if crate::zone::named() && t.columns.iter().any(|c| c.stamp) {
        return None;
    }
    let column = |q: &Option<String>, n: &str| locate(&inner, q.as_deref(), n).map(|(_, c)| c).filter(|&c| !matches!(t.columns[c].kind, Kind::Json | Kind::Text { members: Some(_), .. }));
    let (mut items, mut aggs) = (Vec::new(), Vec::new());
    if !exists {
        for i in &l.of.items {
            match i {
                SelItem::Expr(Expr::Col(q, n), _) => items.push(column(q, n)?),
                SelItem::Expr(e @ Expr::Func(f, args), _) if matches!(f.as_str(), "count" | "sum" | "avg" | "min" | "max") && args.len() == 1 => match &args[0] {
                    Expr::Col(q, n) => aggs.push((e.clone(), Some(column(q, n)?))),
                    Expr::Star if f == "count" => aggs.push((e.clone(), None)),
                    _ => return None,
                },
                _ => return None,
            }
        }
        if !items.is_empty() && !aggs.is_empty() {
            return None;
        }
    }
    // The row outside, as a table of its own.
    let like = &t.columns[0];
    let outer: Outer = l.outer.iter().chain(l.beside.iter().map(|b| &b.theirs)).cloned().collect();
    let columns = outer.iter().enumerate().map(|(i, (_, _, kind))| ColDef { name: format!("\0{i}"), kind: kind.clone(), stamp: false, shown: crate::recast::Shown::default(), nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false, ..like.clone() }).collect();
    let def = TableDef { id: u32::MAX, name: ROW.into(), columns, pk: Vec::new(), indexes: Vec::new(), foreign_keys: Vec::new(), temporary: false, trusted: false, numbered: false, checks: Vec::new(), comment: None, auto_increment_start: None };
    let outside = Source { hints: unrestricted(&def), def: Arc::new(def), binding: ROW.into(), db: String::new(), short: ROW.into(), left: false, on: None, policy: None, groups: Vec::new(), outer: false, narrow: Vec::new(), using: Vec::new(), need: None, cover: None };
    inner.list.insert(0, outside);
    let mut sources = Sources { list: inner.list, ..Sources::default() };
    let modes = modes_for(&sources);
    ctx.modes = modes.clone();
    // The conditions as `select_from` makes them.
    let mut filter = Vec::new();
    for e in l.rest {
        filter.push(typed(&moments::condition(&with_session(e, s), &sources, cat, s), &sources, true).ok()?);
    }
    for (i, e) in l.mine.iter().enumerate() {
        filter.push(Expr::Binary("=".into(), Box::new(e.clone()), Box::new(Expr::Col(Some(ROW.into()), format!("\0{i}")))));
    }
    for (i, b) in l.beside.iter().enumerate() {
        filter.push(Expr::Binary(b.op.clone(), Box::new(b.mine.clone()), Box::new(Expr::Col(Some(ROW.into()), format!("\0{}", l.outer.len() + i)))));
    }
    // (An aggregate that is turned into something else is not for here.)
    if aggs.iter().any(|(e, _)| typed(&moments::value(e, &sources, cat, s), &sources, false).ok().as_ref() != Some(e)) {
        return None;
    }
    let of: Vec<Expr> = aggs.iter().map(|(e, _)| e.clone()).collect();
    let how = Grouping::new(&[], &[], &of, &sources, ctx);
    let aggs = aggs.into_iter().zip(how.agg_modes).zip(how.agg_scales).map(|(((e, c), m), d)| (e, c, m, d)).collect::<Vec<_>>();
    let mut need = vec![false; t.columns.len()];
    items.iter().copied().chain(aggs.iter().filter_map(|a| a.1)).for_each(|c| need[c] = true);
    for e in &filter {
        walk(e, &mut |x| if let Expr::Col(q, n) = x { if let Some((1, c)) = locate(&sources, q.as_deref(), n) { need[c] = true } });
    }
    sources.list[1].need = Some(need);
    Some(Keyed { again: join::Again::new(sources, filter, ctx)?, outer, modes, items, aggs })
}

impl Linked {
    pub fn new(of: &Select) -> Linked {
        let plain = of.joins.is_empty() && of.group_by.is_empty() && of.having.is_none() && of.order_by.is_empty() && of.limit.is_none() && of.offset == 0 && of.union.is_empty() && of.lock.is_none() && !of.calc && !of.distinct;
        let one = of.from.as_ref().is_some_and(|t| t.sub.is_none() && t.shared.is_none());
        let way = if plain && one && of.filter.is_some() && !uses_subquery(of) && !window::used(of).unwrap_or(true) { Way::At(16) } else { Way::Never };
        Linked { of: of.clone(), since: std::time::Instant::now(), calls: 0, patience: std::time::Duration::from_millis(20), way }
    }

    /// The answer for the row outside that `near` reads (`mode_of`: how its
    /// columns compare, and their types); None: to be run as it is.
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub fn answer(&mut self, near: &dyn Fn(Option<&str>, &str) -> Option<Value>, mode_of: &dyn Fn(Option<&str>, &str) -> (Option<TextMode>, Option<Kind>), exists: bool, cat: &Catalog, rd: &dyn Reader, s: &Session, ctx: &mut Ctx) -> Option<Answer> {
        self.calls += 1;
        if matches!(self.way, Way::At(n) if self.calls >= n || self.calls > 1 && self.since.elapsed() >= self.patience) {
            // As many rows as could be read in the time it took so far.
            let most = self.since.elapsed().as_micros() as u64;
            let saved = ctx.modes.clone();
            self.way = hold(&self.of, near, mode_of, exists, (most, self.calls < 16), cat, rd, s, ctx).unwrap_or(Way::Never);
            ctx.modes = saved;
            if matches!(self.way, Way::At(_)) {
                self.way = Way::At(self.calls * 2);
                self.patience = self.since.elapsed() * 2;
            }
        }
        if matches!(self.way, Way::Always) {
            return Some(Answer::new(0, vec![Vec::new()]));
        }
        if let Way::Keyed(k) = &self.way {
            let x = k.outer.iter().map(|(q, n, k)| near(q.as_deref(), n).filter(|_| mode_of(q.as_deref(), n).1.as_ref() == Some(k))).collect::<Option<Vec<_>>>()?;
            let saved = std::mem::replace(&mut ctx.modes, k.modes.clone());
            let a = k.answer(x, exists, rd, ctx);
            ctx.modes = saved;
            // (What fails is run as it is, and says so.)
            return a.ok();
        }
        let Way::Held(h) = &self.way else { return None };
        let value = |(q, n, k): &(Option<String>, String, Kind)| near(q.as_deref(), n).filter(|_| mode_of(q.as_deref(), n).1.as_ref() == Some(k));
        let x = h.outer.iter().map(value).collect::<Option<Vec<_>>>()?;
        let y = h.beside.iter().map(|b| value(&b.theirs)).collect::<Option<Vec<_>>>()?;
        let sets = h.all.sets.borrow();
        let mut at = sets[0].2.as_ref()?.equal(&h.all.rows, &x, &|row| h.beside.iter().zip(&y).zip(&row[h.cols + h.outer.len()..]).all(|((b, y), v)| b.passes(v, y)), exists)?;
        if let (true, Some(none)) = (at.is_empty(), &h.none) {
            return Some(Answer::new(h.cols, vec![none.clone()]));
        }
        Some(Answer::new(h.cols, at.drain(..).map(|r| h.all.rows[r][..h.cols].to_vec()).collect()))
    }
}

/// Read all rows that `of` may give for any row outside. None: it cannot be
/// done; At: more than `most` rows. (`early`: few rows outside asked so far.)
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn hold(of: &Select, near: &dyn Fn(Option<&str>, &str) -> Option<Value>, mode_of: &dyn Fn(Option<&str>, &str) -> (Option<TextMode>, Option<Kind>), exists: bool, (most, early): (u64, bool), cat: &Catalog, rd: &dyn Reader, s: &Session, ctx: &mut Ctx) -> Option<Way> {
    let from = of.from.as_ref()?;
    if crate::views::named(of, cat, s) || crate::infoschema::is_info_schema(from.db.as_deref().unwrap_or(&s.database)) {
        return None;
    }
    let inner = resolve_sources(from, &[], cat, s).ok()?;
    let t = inner[0].def.clone();
    // Only its own columns, and nothing that may differ or fail.
    let own = |e: &Expr| {
        let mut ok = join::pure(e) && !has_agg(e) && !may_fail(e, ctx);
        walk(e, &mut |x| if let Expr::Col(q, n) = x { ok &= !n.starts_with('@') && locate(&inner, q.as_deref(), n).is_some() });
        ok
    };
    // Aggregates: worked out for every key at once, by GROUP BY. (What
    // depends on the order of the rows is left to each row's own read.)
    let sums = of.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if has_agg(e)));
    let grouped = |e: &Expr| {
        let mut aggs = Vec::new();
        let around = lift_aggs(e, &mut aggs);
        let mut ok = join::pure(&around) && !may_fail(e, ctx);
        walk(&around, &mut |x| ok &= !matches!(x, Expr::Col(q, _) if q.as_deref() != Some("\u{1}agg")));
        walk(e, &mut |x| {
            ok &= match x {
                Expr::Func(f, _) => f != "group_concat" && !f.starts_with("json"),
                Expr::Col(q, n) => !n.starts_with('@') && locate(&inner, q.as_deref(), n).is_some(),
                Expr::Subquery(_) | Expr::Exists(_) => false,
                _ => true,
            }
        });
        ok
    };
    // Without GROUP BY and HAVING they are one row, whatever there is to read:
    // EXISTS of it is true (P265: each row outside read the whole table).
    if sums && exists && of.group_by.is_empty() && of.having.is_none() && of.limit.is_none_or(|l| l > 0) && of.offset == 0 && of.union.is_empty() {
        return Some(Way::Always);
    }
    if sums && (exists || !of.items.iter().all(|i| matches!(i, SelItem::Expr(e, _) if grouped(e)))) {
        return None;
    }
    let mut items = if exists { Vec::new() } else { of.items.clone() };
    if !sums && !items.iter().all(|i| match i {
        SelItem::Expr(e, _) => own(e),
        SelItem::Wild(_) => true,
        SelItem::Joined(_) => false,
    }) {
        return None;
    }
    let (mut all, mut rest, mut outer, mut modes, mut group_by) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut links, mut by_key, mut beside) = (Vec::new(), false, Vec::new());
    conjuncts(of.filter.as_ref()?, &mut all);
    for c in all {
        if own(&c) {
            rest.push(c);
            continue;
        }
        let Expr::Binary(op, a, b) = &c else { return None };
        let (Expr::Col(aq, an), Expr::Col(bq, bn)) = (&**a, &**b) else { return None };
        // (`theirs < mine` is `mine > theirs`.)
        let turned = match op.as_str() {
            "=" | "<>" => op.as_str(),
            "<" => ">",
            "<=" => ">=",
            ">" => "<",
            ">=" => "<=",
            _ => return None,
        };
        let (mine, (q, name), op) = match (locate(&inner, aq.as_deref(), an), locate(&inner, bq.as_deref(), bn)) {
            (Some(at), None) => ((a, at), (bq, bn), op.as_str()),
            (None, Some(at)) => ((b, at), (aq, an), turned),
            _ => return None,
        };
        near(q.as_deref(), name)?;
        if op != "=" {
            // Of one type: nothing is made into anything, no row can warn.
            let (kind, theirs) = (&inner[mine.1 .0].def.columns[mine.1 .1].kind, mode_of(q.as_deref(), name).1?);
            let mode = match (kind, &theirs) {
                (Kind::Int { .. }, Kind::Int { .. }) | (Kind::Dec { .. }, Kind::Dec { .. }) | (Kind::Date, Kind::Date) => None,
                (Kind::DateTime { .. }, t) if kind == t => None,
                (Kind::Text { mode: x, members: None, .. }, Kind::Text { mode: y, members: None, .. }) if x == y => Some(*x),
                _ => return None,
            };
            beside.push(Beside { mine: (**mine.0).clone(), op: op.into(), theirs: (q.clone(), name.clone(), theirs), mode });
            continue;
        }
        // An index leads to it: a transaction's COMMIT need not look at more
        // than each row's own read. (Otherwise reading all once is worth it
        // when the reads so far took as long: 100,000 of them took nine
        // times as long as without the index, P254.)
        let t = &inner[mine.1 .0].def;
        let led = |parts: &[crate::catalog::Part]| parts.first().is_some_and(|p| p.col == mine.1 .1);
        by_key |= led(&t.pk) || t.seen().any(|(_, i)| led(&i.parts));
        // Of one type and collation, so that equal is equal by the key.
        let (kind, theirs) = (&inner[mine.1 .0].def.columns[mine.1 .1].kind, mode_of(q.as_deref(), name).1?);
        modes.push(match (kind, &theirs) {
            (Kind::Int { .. }, Kind::Int { .. }) => None,
            (Kind::Text { mode: x, members: None, .. }, Kind::Text { mode: y, members: None, .. }) if x == y => Some(*x),
            _ => return None,
        });
        if sums {
            group_by.push((**mine.0).clone());
        }
        items.push(SelItem::Expr((**mine.0).clone(), Some(format!("\0{}", outer.len()))));
        links.push((**mine.0).clone());
        outer.push((q.clone(), name.clone(), theirs));
    }
    if outer.is_empty() || outer.len() > 32 || beside.iter().any(|b| matches!(b.theirs.2, Kind::DateTime { .. })) && crate::zone::named() {
        return None;
    }
    // If all are read, rows that go with no row outside are asked too. One of
    // them may warn, which is an error in a strict write: what was run for
    // each row outside until now stays so then.
    ctx.modes = modes_for(&inner);
    let quiet = rest.iter().all(|c| {
        // (As it is asked: what a comparison makes of a text is said there.)
        let c = typed(&moments::condition(&with_session(c, s), &inner, cat, s), &inner, true);
        c.is_ok_and(|c| nullor::quiet(&c, &inner, ctx))
    });
    if by_key {
        if let Some(k) = keyed(&Links { of, rest: &rest, mine: &links, outer: &outer, beside: &beside }, inner, exists, cat, s, ctx) {
            return Some(Way::Keyed(Box::new(k)));
        }
        if rd.recorded() {
            return None;
        }
    }
    // (Sums of the rows of a key, whatever else they are compared with.)
    if sums && !beside.is_empty() {
        return None;
    }
    if !quiet && !beside.is_empty() {
        return None;
    }
    if !quiet && early {
        return Some(Way::At(0));
    }
    items.extend(beside.iter().enumerate().map(|(i, b)| SelItem::Expr(b.mine.clone(), Some(format!("\0b{i}")))));
    let filter = rest.into_iter().reduce(|a, b| Expr::Binary("and".into(), Box::new(a), Box::new(b)));
    let probe = Select { items: vec![SelItem::Expr(Expr::Lit(Lit::Num("1".into())), None)], from: of.from.clone(), filter: filter.clone(), limit: Some(most + 1), ..Select::nothing() };
    // All of the table in that time, or what its own conditions leave? (Those
    // rows are gathered to be counted: if they do not fit, they are too many.)
    let (start, mut n) = (prefix(t.id, 0), 0);
    rd.visit(&start, &prefix_end(&start), &mut |_, _| {
        n += 1;
        n <= most
    });
    if n > most && (filter.is_none() || select(&probe, cat, rd, ctx, s).map_or(true, |r| r.rows.len() as u64 > most)) {
        return Some(Way::At(0));
    }
    let none = if sums {
        let no = Expr::Lit(Lit::Num("0".into()));
        Some(select(&Select { items: of.items.clone(), from: of.from.clone(), filter: Some(no), ..Select::nothing() }, cat, rd, ctx, s).ok()?.rows.pop()?)
    } else {
        None
    };
    let what: Vec<Expr> = (0..outer.len()).map(|i| Expr::Lit(Lit::Num(i.to_string()))).collect();
    let tied = outer.len() + beside.len();
    let mut make = |each: &[Select]| -> Option<(Answer, usize, Vec<Arc<Charge>>)> {
        let (mut all, mut cols, mut charges) = (Answer::new(0, Vec::new()), 0, Vec::new());
        for one in each {
            let rs = select(one, cat, rd, ctx, s).ok()?;
            cols = if exists { 0 } else { rs.columns.len() - tied };
            let a = answer_of(rs, true);
            if let Some(c) = a.charge {
                // (What it took while it was made is free again.)
                let rows = a.rows.iter().map(|r| row_bytes(r)).sum();
                c.sub(c.0.load(std::sync::atomic::Ordering::Acquire).saturating_sub(rows));
                charges.push(c);
            }
            all.rows.extend(a.rows);
        }
        (all.cols, all.kept) = (cols + tied, true);
        let mut at = cols;
        let set = all.set(&what.iter().collect::<Vec<_>>(), &modes, &mut |_| {
            at += 1;
            Ok(From::Column(at - 1))
        });
        set.ok()??.ready(&all.rows).then_some((all, cols, charges))
    };
    let each = Select { items, from: of.from.clone(), filter, group_by, ..Select::nothing() };
    let mut made = make(std::slice::from_ref(&each));
    // Too many rows to hold: EXISTS asks only which there are.
    let each = if exists { Select { group_by: links.iter().cloned().chain(beside.iter().map(|b| b.mine.clone())).collect(), ..each } } else { each };
    if made.is_none() && !quiet {
        return None;
    }
    if exists && made.is_none() {
        made = make(std::slice::from_ref(&each));
    }
    // Each group takes far more while it is made than its row does then: a part
    // of them at a time, by what is left of a whole number in the key. That
    // reads the table once for each part, instead of for each row outside.
    let number = links.iter().zip(&modes).find(|(_, m)| m.is_none()).map(|(l, _)| l);
    if let (None, false, Some(key)) = (&made, each.group_by.is_empty(), number) {
        let lit = |n: u32| Expr::Lit(Lit::Num(n.to_string()));
        for parts in [4, 16] {
            let part = |n: u32| {
                let left = Expr::Func("abs".into(), vec![Expr::Binary("%".into(), Box::new(key.clone()), Box::new(lit(parts)))]);
                let mine = Expr::Binary("=".into(), Box::new(left), Box::new(lit(n)));
                Select { filter: Some(match &each.filter {
                    Some(f) => Expr::Binary("and".into(), Box::new(f.clone()), Box::new(mine)),
                    None => mine,
                }), ..each.clone() }
            };
            made = make(&(0..parts).map(part).collect::<Vec<_>>());
            if made.is_some() {
                break;
            }
        }
    }
    let (all, cols, _charges) = made?;
    Some(Way::Held(Box::new(Held { all, cols, outer, beside, none, _charges })))
}

/// What a SELECT gave, as the answer of a subquery.
pub fn answer_of(mut rs: ResultSet, kept: bool) -> Answer {
    let mut rows = std::mem::take(&mut rs.rows);
    for (i, _) in rs.columns.iter().enumerate().filter(|(_, c)| c.kind == Some(Kind::Json)) {
        for r in &mut rows {
            if let Value::Text(t) = &mut r[i] {
                r[i] = Value::Json(std::mem::take(t));
            }
        }
    }
    Answer { kept, charge: rs.charge, ..Answer::new(rs.columns.len(), rows) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every answer of a set is the one that comparing row by row gives.
    #[test]
    fn whole_numbers_are_found_wherever_they_lie() {
        let far = [i64::MIN, i64::MAX, 0, -1, 63, 64, 65];
        for v in [vec![], vec![7], vec![i64::MIN], vec![i64::MAX, i64::MAX - 1], vec![-64, -1, 0, 63, 64], far.to_vec(), (0..500).map(|i| i * 3 - 700).collect::<Vec<i64>>()] {
            let set = Ints::new(v.clone());
            let near = v.iter().flat_map(|x| [x.wrapping_sub(1), *x, x.wrapping_add(1), x.wrapping_add(64)]);
            for x in near.chain(far) {
                assert_eq!(set.has(x), v.contains(&x), "{x} in {v:?}");
            }
        }
    }

    #[test]
    fn a_set_answers_as_its_rows_do() {
        let mut seed = 7u64;
        let mut below = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let texts = ["a", "A", "a ", "b", "é", "e", "1", "1.5", "01", "", "x1"];
        let modes = [None, Some(TextMode::Exact { pad: true }), Some(TextMode::Exact { pad: false }), Some(TextMode::default()), Some(TextMode::from_collation("utf8mb4_unicode_ci"))];
        let (mut told, mut asked) = (0, 0);
        for _ in 0..6000 {
            let n = 1 + below(3) as usize;
            let many = 1 + below(7) as usize;
            let by: Vec<_> = (0..n).map(|_| modes[below(5) as usize]).collect();
            // Each column of one type, or two.
            let mut types: Vec<[u64; 2]> = Vec::new();
            for _ in 0..n {
                let a = below(6);
                types.push([a, if below(4) == 0 { below(6) } else { a }]);
            }
            let nulls = 2 + below(8);
            let mut value = |c: usize| {
                if below(nulls) == 0 {
                    return Value::Null;
                }
                match types[c][below(2) as usize] {
                    0 => Value::Int(if below(5) == 0 { (1 << 53) + below(3) as i64 } else { below(4) as i64 - 1 }),
                    1 => Value::UInt(if below(5) == 0 { u64::MAX - below(3000) } else { below(3) }),
                    2 => Value::Dec([0, 10, 15, 150, 9007199254740993][below(5) as usize], below(3) as u8),
                    3 => Value::Float([0.0, -0.0, 1.0, 1.5, 0.1, 9007199254740992.0][below(6) as usize]),
                    4 => Value::Text(texts[below(11) as usize].into()),
                    _ => Value::Bytes(texts[below(11) as usize].as_bytes().to_vec()),
                }
            };
            let rows: Vec<Vec<Value>> = (0..many).map(|_| (0..n).map(&mut value).collect()).collect();
            let xs: Vec<Vec<Value>> = (0..4).map(|_| (0..n).map(&mut value).collect()).collect();
            let Some(set) = Set::new(&rows, (0..n).map(From::Column).collect(), &by) else { continue };
            for x in &xs {
                asked += 1;
                let test = |op: &str, r: &[Value]| {
                    let mut out = Some(true);
                    for c in 0..n {
                        let is = compare_in(&x[c], &r[c], by[c]).map(|o| match op {
                            "=" => o == Ordering::Equal,
                            "<>" => o != Ordering::Equal,
                            "<" => o == Ordering::Less,
                            "<=" => o != Ordering::Greater,
                            ">" => o == Ordering::Greater,
                            _ => o != Ordering::Less,
                        });
                        out = if out == Some(false) || is == Some(false) { Some(false) } else { out.and(is) };
                    }
                    out
                };
                let each = |op: &str, decides: bool| {
                    let all: Vec<_> = rows.iter().map(|r| test(op, r)).collect();
                    if all.contains(&Some(decides)) { Some(decides) } else if all.contains(&None) { None } else { Some(!decides) }
                };
                if let Some(got) = set.has(&rows, x) {
                    told += 1;
                    assert_eq!(got, each("=", true), "{:?} in {:?} {:?}", x, rows, by);
                }
                for op in ["=", "<>", "<", "<=", ">", ">="].iter().filter(|_| n == 1) {
                    for all in [false, true] {
                        if let Some(got) = set.compares(&rows, &x[0], op, all) {
                            assert_eq!(got, each(op, !all), "{:?} {} {} {:?} {:?}", x, op, all, rows, by);
                        }
                    }
                }
                if let Some(at) = set.equal(&rows, x, &|_| true, false) {
                    assert_eq!(at, (0..rows.len()).filter(|&r| test("=", &rows[r]) == Some(true)).collect::<Vec<_>>(), "{:?} {:?} {:?}", x, rows, by);
                }
            }
        }
        assert!(told * 2 > asked, "{} of {}", told, asked);
    }

    /// From the 16th row outside on a subquery is answered by a key or by rows
    /// held. Rows 1 to 15 at a time are answered by running it: both are the
    /// same, for conditions that name no column, or only one of them, too.
    #[test]
    fn many_rows_outside_get_what_few_get() {
        let db = crate::testkit::Db::new();
        db.ok("CREATE TABLE o (id INT PRIMARY KEY, g INT, s VARCHAR(9))");
        let cols = "(id INT PRIMARY KEY, g INT, v INT, s VARCHAR(9)";
        db.ok(&format!("CREATE TABLE k {cols}, KEY (g), KEY (s))"));
        db.ok(&format!("CREATE TABLE n {cols})"));
        let or = |v: i32, none: bool| if none { "NULL".into() } else { v.to_string() };
        let rows = |n: i32, f: &dyn Fn(i32) -> String| (0..n).map(f).collect::<Vec<_>>().join(", ");
        db.ok(&format!("INSERT INTO o VALUES {}", rows(60, &|i| format!("({i}, {}, 's{}')", or(i % 7, i % 9 == 8), i % 7))));
        for t in ["k", "n"] {
            db.ok(&format!("INSERT INTO {t} VALUES {}", rows(120, &|i| format!("({i}, {}, {}, 'S{}')", or(i % 6, i % 13 == 0), or(i % 11, i % 5 == 0), i % 6))));
        }
        let constant = ["0", "1 = 0", "FALSE", "NULL", "NOT 1", "'0'", "5 IS NULL", "(0 OR 1 = 0)", "NULL = NULL", "CURDATE() < '2000-01-01'", "1", "1 = 1", "(NULL IS NULL OR x.v = 3)", "(5 IS NULL OR x.v = 3)", "x.v > 3", "(x.v IS NULL OR x.v < 2)", "x.v = NULL", "x.v > 3 AND 0", "x.v > 3 AND 2", "x.v / 0 > 1",
            // (Of the row outside alone, and beside a column.)
            "o.g IS NULL", "o.g IS NOT NULL", "o.g > 3", "(o.g IS NULL OR x.v > o.g)", "(x.v > 3 OR o.g > 3)", "(o.g IS NULL OR 1 = 0)", "o.g > 3 AND 1 = 0"];
        for t in ["k", "n"] {
            for (i, c) in constant.iter().enumerate() {
                let tie = ["x.g = o.g", "o.s = x.s", "x.g = o.g AND x.s = o.s", "x.id = o.id"][i % 4];
                for w in [format!("x.g = o.g AND {c}"), format!("{c} AND {tie}")] {
                    for before in ["(SELECT COUNT(*)", "(SELECT SUM(x.v)", "EXISTS (SELECT 1", "NOT EXISTS (SELECT x.v", "o.id IN (SELECT x.v"] {
                        let q = format!("SELECT o.id, {before} FROM {t} x WHERE {w}) FROM o");
                        let few: Vec<String> = (0..60).step_by(15).map(|i| db.q(&format!("{q} WHERE o.id >= {i} AND o.id < {} ORDER BY o.id", i + 15))).collect();
                        assert_eq!(db.q(&format!("{q} ORDER BY o.id")), few.join(", "), "{q}");
                    }
                }
            }
        }
    }
}
