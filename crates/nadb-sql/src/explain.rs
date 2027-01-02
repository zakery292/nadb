//! EXPLAIN (doc 08 §9): what running a statement would read, and how.
//!
//! There is no second planner here. The statement goes through the code that
//! runs it (`select`, `update`, `delete`) up to the point where rows would be
//! read; there, a hook notes the plan that was chosen and gives back no rows.
//! The hooks are the calls of `explain::` in query.rs and window.rs: they do
//! nothing unless this thread is explaining. The reader is one that shows no
//! rows, so a place without a hook reads nothing either.
//!
//! What a joined table is read by depends on the rows before it. Those are
//! not read, so values that stand for them are used (`sample`), of several
//! kinds; if the plan differs between them, it is told as MySQL tells it:
//! "Range checked for each record".

use std::cell::{Cell, RefCell};

use super::join::{at_levels, steps, Buffer, From0, Step};
use super::*;
use crate::parser::rows;

/// One line of the answer.
#[derive(Clone, Default)]
struct Line {
    /// The number of its block (a union's result has one of its own).
    id: u32,
    kind: String,
    table: Option<String>,
    how: Option<&'static str>,
    possible: Vec<String>,
    key: Option<String>,
    key_len: Option<String>,
    refs: Option<String>,
    rows: Option<u64>,
    filtered: bool,
    extra: Vec<String>,
}

#[derive(Default)]
struct Trace {
    /// Query blocks numbered so far.
    last: u32,
    /// The block being planned, and its select_type.
    cur: (u32, String),
    /// Number and select_type for the next block.
    next: Option<(u32, String)>,
    lines: Vec<Line>,
    /// Held tables (catalog id) and the block that fills each.
    derived: Vec<(u32, u32)>,
    /// Those that are a JSON_TABLE.
    functions: Vec<u32>,
    /// What the block does with its rows, told on its first line.
    after: Vec<&'static str>,
    /// Table names as the block writes them.
    names: Vec<String>,
    /// The members of the last union.
    union: Vec<u32>,
    /// How a joined table would be read once, to be held.
    held: Option<Option<super::Plan>>,
    /// Subqueries told already, by block.
    seen: Vec<(u32, Select)>,
    /// UPDATE or DELETE: the tables written, and the assignments.
    write: Option<(Vec<usize>, Vec<Expr>)>,
}

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    /// A subquery is being told (not evaluated).
    static TOLD: Cell<bool> = const { Cell::new(false) };
    static TRACE: RefCell<Trace> = RefCell::new(Trace::default());
}

#[cfg(test)]
thread_local! {
    /// Tell what follows when so many orders tried first are given up.
    pub(super) static GIVEN_UP: Cell<u32> = const { Cell::new(0) };
}

/// Is this thread explaining?
pub(super) fn on() -> bool {
    ON.get()
}

fn trace<R>(f: impl FnOnce(&mut Trace) -> R) -> R {
    TRACE.with(|t| f(&mut t.borrow_mut()))
}

// ---------- the hooks ----------

/// A block starts (in `select`); it ends when this is dropped.
pub(super) struct Block(u32, String, Vec<&'static str>, Vec<String>);

impl Drop for Block {
    fn drop(&mut self) {
        trace(|t| {
            t.cur = (self.0, std::mem::take(&mut self.1));
            t.after = std::mem::take(&mut self.2);
            t.names = std::mem::take(&mut self.3);
        });
    }
}

/// The name of the table a union with an ORDER BY of its own is read as.
const UNION: &str = "\u{0}union";

fn is_union(t: &TableRef) -> bool {
    t.name == UNION
}

pub(super) fn enter(sel: &Select) -> Option<Block> {
    // (A union's members are blocks, it is none.)
    if !on() || !sel.union.is_empty() || sel.from.as_ref().is_some_and(is_union) {
        return None;
    }
    trace(|t| {
        let new = t.next.take().unwrap_or_else(|| {
            t.last += 1;
            (t.last, "SIMPLE".into())
        });
        let old = std::mem::replace(&mut t.cur, new);
        Some(Block(old.0, old.1, std::mem::take(&mut t.after), std::mem::take(&mut t.names)))
    })
}

/// The next block is this table's query. Gives its number.
pub(super) fn derived(t: &TableRef) -> Option<u32> {
    (on() && !is_union(t)).then(|| child("DERIVED"))
}

/// The table `name` is a JSON_TABLE's.
pub(super) fn function(cat: &Catalog, name: &str) {
    if let Some(def) = cat.tables.get(&format!("{}.{}", DERIVED_DB, name)).filter(|_| on()) {
        trace(|t| t.functions.push(def.id));
    }
}

fn child(kind: &str) -> u32 {
    trace(|t| {
        t.last += 1;
        t.next = Some((t.last, kind.into()));
        t.last
    })
}

/// The block `id` fills the table `name`.
pub(super) fn holds(cat: &Catalog, name: &str, id: Option<u32>) {
    if let (Some(id), Some(def)) = (id, cat.tables.get(&format!("{}.{}", DERIVED_DB, name))) {
        trace(|t| t.derived.push((def.id, id)));
    }
}

/// In a union, before the next member; `before`: the numbers of those
/// before it. Gives its number.
pub(super) fn member(before: &[u32]) -> Option<u32> {
    on().then(|| {
        trace(|t| {
            match before.first() {
                // (The first is the block that the union stands for.)
                None if t.next.is_some() => {}
                None => {
                    t.last += 1;
                    t.next = Some((t.last, "SIMPLE".into()));
                }
                Some(first) => {
                    let depends = t.lines.iter().any(|l| l.id == *first && l.kind.starts_with("DEPENDENT"));
                    t.last += 1;
                    t.next = Some((t.last, if depends { "DEPENDENT UNION" } else { "UNION" }.into()));
                }
            }
            t.next.as_ref().unwrap().0
        })
    })
}

/// After the members of a union: is there a step that tells rows apart?
pub(super) fn united(members: Vec<u32>, distinct: bool) {
    if on() {
        trace(|t| {
            t.union = members;
            if distinct {
                united_line(t);
            }
        });
    }
}

fn united_line(t: &mut Trace) -> &mut Line {
    let of: Vec<String> = t.union.iter().map(|i| i.to_string()).collect();
    let name = format!("<union{}>", of.join(","));
    let at = t.lines.iter().position(|l| l.table.as_ref() == Some(&name)).unwrap_or_else(|| {
        t.last += 1;
        t.lines.push(Line { id: t.last, kind: "UNION RESULT".into(), table: Some(name), how: Some("ALL"), extra: vec!["Using temporary".into()], ..Line::default() });
        t.lines.len() - 1
    });
    &mut t.lines[at]
}

/// A subquery's runner is called. Some(answer): only told, not run.
pub(super) fn evaluates() -> Option<(usize, Vec<Vec<Value>>)> {
    // (A value worked out while planning: as if it found no row.)
    (on() && !TOLD.replace(false)).then(|| (1, Vec::new()))
}

/// The next block is a subquery (its number was given before its derived
/// tables got theirs).
pub(super) fn subquery(correlated: bool, id: Option<u32>) {
    if let Some(id) = id {
        trace(|t| t.next = Some((id, if correlated { "DEPENDENT SUBQUERY" } else { "SUBQUERY" }.into())));
    }
}

pub(super) fn number() -> Option<u32> {
    on().then(|| {
        trace(|t| {
            t.last += 1;
            t.last
        })
    })
}

/// A line of the current block that reads no table.
pub(super) fn nothing(why: &str) {
    if on() {
        trace(|t| {
            t.after.clear();
            push(t, Line { extra: vec![why.into()], ..Line::default() });
        });
    }
}

fn push(t: &mut Trace, mut l: Line) {
    l.id = t.cur.0;
    if l.kind.is_empty() {
        l.kind = t.cur.1.clone();
    }
    l.extra.extend(std::mem::take(&mut t.after).into_iter().map(String::from));
    t.lines.push(l);
}

/// Adds to the first line of the current block.
fn add(what: &[&'static str]) {
    trace(|t| {
        let id = t.cur.0;
        if let Some(l) = t.lines.iter_mut().find(|l| l.id == id && l.table.is_some()) {
            for w in what {
                if !l.extra.iter().any(|x| x == w) {
                    l.extra.push(w.to_string());
                }
            }
        }
    });
}

/// The block's rows are held for its window functions (`sorts`: and sorted).
pub(super) fn windowed(sorts: bool) {
    if on() {
        add(if sorts { &["Using temporary", "Using filesort"] } else { &["Using temporary"] });
    }
}

/// `select_from` is ready to read. True: nothing is left to plan.
#[allow(clippy::too_many_arguments)]
pub(super) fn block(sel: &Select, sources: &Sources, exprs: &[Expr], filter: &[Expr], ordered: Option<(&super::Plan, bool)>, grouped: bool, ctx: &mut Ctx) -> Result<bool, String> {
    if !on() {
        return Ok(false);
    }
    let mut after = Vec::new();
    if sel.distinct || !sel.group_by.is_empty() {
        after.push("Using temporary");
    }
    // (Aggregates without groups give one row.)
    if !sel.order_by.is_empty() && ordered.is_none() && !(grouped && sel.group_by.is_empty()) {
        after.push("Using filesort");
    }
    let held = |n: &str| sources.len() == 1 && sources[0].db == DERIVED_DB && sources[0].short == n;
    if held(UNION) {
        if !after.is_empty() {
            trace(|t| {
                if !t.union.is_empty() {
                    let l = united_line(t);
                    l.extra.extend(after.iter().filter(|a| **a != "Using temporary").map(|a| a.to_string()));
                }
            });
        }
        return Ok(true);
    }
    let ons = sources.iter().flat_map(|x| x.on.iter().chain(x.groups.iter().filter_map(|g| g.on.as_ref())));
    let all: Vec<&Expr> = exprs.iter().chain(ons).chain(filter).chain(&sel.group_by).chain(&sel.having).chain(sel.order_by.iter().map(|(e, _)| e)).collect();
    if held(window::TABLE) {
        add(&after);
        subqueries(&all, sources, ctx)?;
        return Ok(true);
    }
    // (`tighten` may have moved the tables.)
    let mut written: Vec<&TableRef> = sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).collect();
    let names = sources.iter().map(|s| match written.iter().position(|t| binding(t).eq_ignore_ascii_case(&s.binding)) {
        Some(i) => shown(binding(written.remove(i))).to_string(),
        None => shown(&s.binding).to_string(),
    }).collect();
    trace(|t| (t.after, t.names) = (after, names));
    if sources.is_empty() {
        nothing("No tables used");
        subqueries(&all, sources, ctx)?;
        return Ok(true);
    }
    subqueries(&all, sources, ctx)?;
    let Some((plan, back)) = ordered else { return Ok(false) };
    let mut l = in_order(sources, filter, &filter.iter().collect::<Vec<_>>(), plan, back, ctx);
    if cover::serves(&sources[0], plan) {
        l.extra.push(cover::explain(&sources[0]).into());
    }
    trace(|t| push(t, l));
    Ok(true)
}

/// The first table, read in the order of a key until the LIMIT is met.
fn in_order(sources: &Sources, conds: &[Expr], here: &[&Expr], plan: &super::Plan, back: bool, ctx: &mut Ctx) -> Line {
    let row: Row = vec![None; sources.len()];
    let mut l = access(sources, 0, conds, plan, &row, ctx);
    if plan.score.0 == 0 && !plan.score.1 {
        let t = &sources[0].def;
        l.how = Some("index");
        l.key_len = Some(plan.index.map_or(&t.pk, |i| &t.indexes[i].parts).iter().map(|p| part_len(t, p)).sum::<u32>().to_string());
    }
    where_and_more(&mut l, sources, 0, here, Some(plan));
    if back {
        l.extra.push("Backward index scan".into());
    }
    l
}

/// `join_rows` would read these tables. `tried`: an order it tries before
/// the written one (where each table is written, and how far it goes).
pub(super) fn joins(sources: &Sources, filter: &[Expr], steps: &[Step], tried: Option<(&[usize], &From0)>, rd: &dyn Reader, ctx: &mut Ctx) -> Result<(), String> {
    let at_level = at_levels(sources, filter);
    let in_key_order = tried.and_then(|(_, f)| f.ordered.as_ref());
    if let Some((order, _)) = tried {
        trace(|t| {
            if t.names.len() == order.len() {
                t.names = order.iter().map(|&o| t.names[o].clone()).collect();
            }
            if in_key_order.is_some() {
                t.after.retain(|a| *a != "Using filesort");
            }
        });
    }
    let write = trace(|t| t.write.take());
    let targets = write.map(|(targets, sets)| {
        let ons = sources.iter().flat_map(|x| x.on.iter().chain(x.groups.iter().filter_map(|g| g.on.as_ref())));
        let all: Vec<&Expr> = sets.iter().chain(ons).chain(filter).collect();
        subqueries(&all, sources, ctx).map(|()| targets)
    });
    let targets = targets.transpose()?;
    let alone: Row = vec![None; sources.len()];
    // At most one combination of rows so far?
    let mut one = true;
    let mut lines: Vec<Line> = Vec::new();
    for (j, src) in sources.iter().enumerate() {
        let conds = &steps[j].conds;
        let here: Vec<&Expr> = steps[j].here.iter().collect();
        // Never true, whatever the rows before are?
        let own: Vec<Expr> = conds.iter().filter(|c| refs(c, sources).is_some_and(|r| r.iter().all(|&x| x == j))).cloned().collect();
        if super::plan_for(src, j, &own, sources, &alone, ctx).is_some_and(|p| p.score.0 == usize::MAX) {
            if j == 0 {
                nothing("Impossible WHERE");
                return Ok(());
            }
            let why = if src.outer { "Impossible ON condition" } else { "Impossible WHERE" };
            lines.push(Line { table: Some(table_name(sources, j)), extra: vec![why.into()], ..Line::default() });
            continue;
        }
        let rounds = if j == 0 { 1 } else { SAMPLES.len() };
        let rows: Vec<Row> = (0..rounds).map(|r| sample_row(sources, j, r)).collect();
        // (A sample that gives NULL says nothing of the others.)
        let plans: Vec<(&Row, Option<super::Plan>)> = rows.iter().map(|r| (r, super::plan_for_cost(src, j, conds, sources, r, rd, ctx).filter(|p| j > 0 || targets.is_some() || super::worth_range(src, p, conds, sources, rd)))).filter(|(_, p)| p.as_ref().is_none_or(|p| p.score.0 != usize::MAX)).collect();
        let same = |a: &Option<super::Plan>, b: &Option<super::Plan>| a.as_ref().map(|p| (p.index, p.score, p.ranges.len())) == b.as_ref().map(|p| (p.index, p.score, p.ranges.len()));
        let mut unique = false;
        let mut l;
        if let (0, Some((p, back, _))) = (j, in_key_order) {
            l = in_order(sources, conds, &here, p, *back, ctx);
        } else if plans.is_empty() || !plans.iter().all(|(_, p)| same(p, &plans[0].1)) {
            l = Line { table: Some(table_name(sources, j)), how: Some("ALL"), possible: rows.iter().fold(Vec::new(), |mut all, r| {
                possible(sources, j, conds, r, ctx).into_iter().for_each(|k| if !all.contains(&k) { all.push(k) });
                all
            }), ..Line::default() };
            let map = keys(&src.def).iter().enumerate().filter(|(_, k)| l.possible.contains(&k.1)).fold(0u64, |m, (i, _)| m | 1u64.checked_shl(i as u32).unwrap_or(0));
            l.extra.push(format!("Range checked for each record (index map: 0x{:X})", map));
        } else {
            let (row, plan) = plans.into_iter().next().unwrap();
            let any = match &plan {
                None if j == 0 && targets.is_some() => super::anyof::plan_for_reader(src, j, conds, sources, row, true, rd, ctx),
                None if j == 0 => super::anyof::plan(src, j, conds, sources, row, rd, ctx),
                None => super::anyof::inner(src, j, conds, sources, row, rd, ctx),
                _ => None,
            };
            if any.as_ref().is_some_and(|a| j == 0 && a.arms.is_empty()) {
                nothing("Impossible WHERE");
                return Ok(());
            }
            // Read again for each row before it, unless its rows are held.
            let soon = plan.as_ref().is_some_and(|p| Buffer::too_soon(sources, &steps[j], j, rd, p, ctx));
            let held = (!one && !soon && any.is_none()).then(|| Buffer::build(sources, &steps[j], j, rd, plan.as_ref(), None, None, ctx)).flatten();
            let join = held.map(|b| if b.probe.is_empty() { "Using join buffer (Block Nested Loop)" } else { "Using join buffer (hash join)" });
            let first = row;
            let (plan, row) = if join.is_some() { (trace(|t| t.held.take()).flatten(), &alone) } else { (plan, row) };
            l = match &plan {
                None if any.is_some() => by_arms(sources, j, &any.as_ref().unwrap().arms),
                Some(p) => {
                    unique = p.score.2 && points(p) <= 1;
                    access(sources, j, conds, p, row, ctx)
                }
                None => Line { table: Some(table_name(sources, j)), how: Some("ALL"), ..Line::default() },
            };
            // (`a.x <=> b.y` by a row that has a value: of a NULL there is no key.)
            for of in [row, first] {
                possible(sources, j, conds, of, ctx).into_iter().for_each(|k| if !l.possible.contains(&k) { l.possible.push(k) });
            }
            where_and_more(&mut l, sources, j, &here, plan.as_ref());
            if plan.as_ref().is_some_and(|p| cover::serves(src, p))
                || any.as_ref().is_some_and(|a| steps[j].direct_ranges(src, a)) {
                l.extra.push(cover::explain(src).into());
            } else if any.as_ref().is_some_and(|a| a.buffered_index(src).is_some()) {
                l.extra.push(cover::explain(src).into());
                l.extra.push("Row lookups if index entries exceed memory budget".into());
            }
            l.extra.extend(join.map(String::from));
        }
        // Conditions tested once a group of tables, or every table, is there.
        let late = sources[..=j].iter().enumerate().any(|(at, x)| x.groups.iter().any(|g| g.on.is_some() && at + g.len == j + 1)) || (j + 1 == sources.len() && at_level.iter().any(|l| l.is_none()));
        if late && !l.extra.iter().any(|x| x == "Using where") {
            l.filtered = false;
            l.extra.insert(0, "Using where".into());
        }
        if targets.as_ref().is_some_and(|t| !t.contains(&j)) {
            l.kind = "SIMPLE".into();
        }
        // (0: an UPDATE or DELETE along a key, for good.)
        if let (0, Some((_, from))) = (j, tried.filter(|(_, f)| f.most.get() > 0)) {
            l.extra.push(format!("Tried first, up to {} rows", from.most.get()));
        }
        one &= unique;
        lines.push(l);
    }
    trace(|t| {
        if one {
            t.after.clear(); // one row is neither sorted nor grouped
        }
        lines.into_iter().for_each(|l| push(t, l));
    });
    Ok(())
}

/// `Buffer::build` would read the table by this plan and hold it.
pub(super) fn held(plan: Option<super::Plan>) {
    trace(|t| t.held = Some(plan));
}

/// `matching` would read the one table of an UPDATE or DELETE.
pub(super) fn written(sources: &Sources, conds: &[Expr], order_by: &[(Expr, bool)], ordered: Option<(super::Plan, bool)>, rd: &dyn Reader, ctx: &mut Ctx) -> Result<(), String> {
    trace(|t| {
        if !order_by.is_empty() && ordered.is_none() {
            t.after = vec!["Using filesort"];
        }
    });
    let all: Vec<&Expr> = order_by.iter().map(|(e, _)| e).collect();
    subqueries(&all, sources, ctx)?;
    let from = ordered.map(|(p, back)| From0 { ordered: Some((p, back, 0)), most: std::cell::Cell::new(0), read: std::cell::Cell::new(0), think: None, long: false });
    joins(sources, conds, &steps(sources, conds, ctx), from.as_ref().map(|f| (&[0][..], f)), rd, ctx)
}

/// `group_extrema` would seek the ends of each group in the index `id`
/// (0: the primary key), by its first `n` parts (the groups', and what is
/// the least or greatest).
pub(super) fn seeks(sources: &Sources, id: u16, n: usize, reads_rows: bool) {
    let t = &sources[0].def;
    let (_, name, parts) = keys(t).into_iter().find(|k| k.0.map_or(0, |i| t.indexes[i].id) == id).unwrap();
    let mut l = Line { table: Some(table_name(sources, 0)), how: Some("range"), possible: vec![name.clone()], key: Some(name), key_len: Some(parts.iter().take(n).map(|p| part_len(t, p)).sum::<u32>().to_string()), ..Line::default() };
    l.extra.push(if reads_rows { "Using index for group-by (rows read at its ends)" } else { "Using index for group-by" }.into());
    trace(|t| {
        t.after.retain(|a| *a != "Using temporary");
        push(t, l);
    });
}

/// `count_whole_table` would walk the keys from `from`.
pub(super) fn counts(sources: &Sources, from: &[u8]) {
    if !on() {
        return;
    }
    let t = &sources[0].def;
    let (_, name, parts) = keys(t).into_iter().find(|k| from == prefix(t.id, k.0.map_or(0, |i| t.indexes[i].id))).unwrap();
    let l = Line { table: Some(table_name(sources, 0)), how: Some("index"), key: Some(name), key_len: Some(parts.iter().map(|p| part_len(t, p)).sum::<u32>().to_string()), filtered: true, extra: vec!["Using index".into()], ..Line::default() };
    trace(|t| push(t, l));
}

// ---------- what a plan says ----------

/// Every key of a table: its place in `indexes` (None: the primary key).
fn keys(t: &TableDef) -> Vec<(Option<usize>, String, &[Part])> {
    std::iter::once((None, "PRIMARY".to_string(), t.pk.as_slice())).chain(t.seen().map(|(i, x)| (Some(i), x.name.clone(), x.parts.as_slice()))).collect()
}

fn table_name(sources: &Sources, j: usize) -> String {
    let src = &sources[j];
    trace(|t| match t.derived.iter().rev().find(|d| d.0 == src.def.id) {
        Some((_, id)) => format!("<derived{}>", id),
        None if t.names.len() == sources.len() => t.names[j].clone(),
        None if src.binding.eq_ignore_ascii_case(&src.short) => src.short.clone(),
        None => shown(&src.binding).to_string(),
    })
}

/// The line of a table read by a plan.
fn access(sources: &Sources, j: usize, conds: &[Expr], plan: &super::Plan, row: &Row, ctx: &mut Ctx) -> Line {
    let t = &sources[j].def;
    if let Some(ix) = plan.index.map(|i| &t.indexes[i]).filter(|ix| ix.fulltext) {
        return Line { table: Some(table_name(sources, j)), how: Some("fulltext"), key: Some(ix.name.clone()),
            possible: vec![ix.name.clone()], key_len: Some("0".into()), refs: Some("const".into()), ..Line::default() };
    }
    let (_, name, parts) = keys(t).into_iter().find(|k| k.0 == plan.index).unwrap();
    let (eqs, range, unique) = plan.score;
    let ranges = points(plan);
    let used = (eqs + usize::from(range)).min(parts.len());
    // Where each key part's value comes from.
    let from: Vec<(String, bool)> = parts[..eqs.min(parts.len())].iter().map(|p| {
        let e = conds.iter().find_map(|c| equals(c, sources, j, p.col));
        match e {
            Some(Expr::Col(q, n)) if !n.starts_with('@') => locate(sources, q.as_deref(), n).map_or(("func".into(), false), |(s, c)| {
                let (src, col) = (&sources[s], &sources[s].def.columns[c].name);
                (if src.db == DERIVED_DB { format!("{}.{}", shown(&src.binding), col) } else { format!("{}.{}.{}", src.db, table_name(sources, s), col) }, false)
            }),
            Some(e) if refs(e, sources).is_none_or(|r| !r.is_empty()) => ("func".into(), false),
            _ => ("const".into(), true),
        }
    }).collect();
    let point = ranges <= 1 && !range && eqs > 0;
    let how = match (point, unique) {
        (true, true) if from.iter().all(|f| f.1) => "const",
        (true, true) => "eq_ref",
        (true, false) => "ref",
        _ => "range",
    };
    Line {
        table: Some(table_name(sources, j)),
        how: Some(how),
        possible: possible(sources, j, conds, row, ctx),
        key: Some(name),
        key_len: Some(parts[..used].iter().map(|p| part_len(t, p)).sum::<u32>().to_string()),
        refs: point.then(|| from.into_iter().map(|f| f.0).collect::<Vec<_>>().join(",")),
        // (Not known for anything but whole unique keys: there are no
        // statistics.)
        rows: unique.then_some(ranges as u64),
        ..Line::default()
    }
}

/// The line of a table read by a key for each arm of an OR (anyof.rs).
fn by_arms(sources: &Sources, j: usize, arms: &[super::Plan]) -> Line {
    let t = &sources[j].def;
    let used: Vec<(String, String)> = arms.iter().map(|a| {
        let (_, name, parts) = keys(t).into_iter().find(|k| k.0 == a.index).unwrap();
        let n = (a.score.0 + usize::from(a.score.1)).min(parts.len());
        (name, parts[..n].iter().map(|p| part_len(t, p)).sum::<u32>().to_string())
    }).collect();
    let names: Vec<String> = used.iter().map(|u| u.0.clone()).collect();
    let mut l = Line { table: Some(table_name(sources, j)), how: Some("range"), possible: names.clone(), key: Some(names.join(",")), key_len: Some(used.iter().map(|u| u.1.clone()).collect::<Vec<_>>().join(",")), ..Line::default() };
    if arms.len() > 1 {
        l.how = Some("index_merge");
        l.extra.push(format!("Using union({})", names.join(",")));
    }
    l
}

/// How many places of the key are looked up (`merge_ranges` would make one
/// of 1, 2, 3, which lie side by side).
fn points(plan: &super::Plan) -> usize {
    let mut from: Vec<&Vec<u8>> = plan.ranges.iter().map(|r| &r.0).collect();
    from.sort();
    from.dedup();
    from.len()
}

/// The other side of `column = value`, for this column of table `j`.
fn equals<'a>(c: &'a Expr, sources: &Sources, j: usize, col: usize) -> Option<&'a Expr> {
    const NULL: &Expr = &Expr::Lit(Lit::Null);
    let is = |e: &Expr| matches!(e, Expr::Col(q, n) if locate(sources, q.as_deref(), n) == Some((j, col)));
    if let Expr::Is { e, what: Lit::Null, not: false } = c {
        return is(e).then_some(NULL);
    }
    let Expr::Binary(op, a, b) = c else { return None };
    let known = |e: &Expr| refs(e, sources).is_some_and(|r| r.iter().all(|&x| x < j));
    match matches!(op.as_str(), "=" | "<=>") {
        true if is(a) && known(b) => Some(&**b),
        true if is(b) && known(a) => Some(&**a),
        _ => None,
    }
}

/// The keys that could narrow the read: each asked for alone.
fn possible(sources: &Sources, j: usize, conds: &[Expr], row: &Row, ctx: &mut Ctx) -> Vec<String> {
    let t = &sources[j].def;
    let by_col = conditions(j, conds, sources, row, ctx);
    let mut out = Vec::new();
    for (i, name, _) in keys(t) {
        if !sources[j].hints[0].allows(i) { continue; }
        let mut only = TableDef { indexes: i.map(|i| t.indexes[i].clone()).into_iter().collect(), ..(**t).clone() };
        if i.is_some() {
            only.pk.clear();
        }
        if super::plan_from_allowed_with(&only, &by_col, |_| true, true, true, None).is_some_and(|p| p.score.0 > 0 || p.score.1) {
            out.push(name);
        }
    }
    out
}

/// "Using where" if a condition is left that the key does not answer.
fn where_and_more(l: &mut Line, sources: &Sources, j: usize, here: &[&Expr], plan: Option<&super::Plan>) {
    let t = &sources[j].def;
    let mut cols: Vec<usize> = plan.filter(|p| p.score.0 != usize::MAX && points(p) <= 1).map_or(Vec::new(), |p| {
        let parts = p.index.map_or(&t.pk, |i| &t.indexes[i].parts);
        parts.iter().take(p.score.0).filter(|x| x.prefix.is_none()).map(|x| x.col).collect()
    });
    if trace(|x| x.functions.contains(&t.id)) {
        l.extra.push("Table function: json_table; Using temporary".into());
    }
    // (By which document a row is there is no condition anybody wrote.)
    let keyed = |c: &Expr| matches!(c, Expr::Binary(_, _, k) if matches!(&**k, Expr::Col(_, n) if n.starts_with(lateral::KEY)));
    let left = here.iter().filter(|c| !keyed(c)).any(|c| match cols.iter().position(|col| equals(c, sources, j, *col).is_some()) {
        Some(i) => {
            cols.remove(i);
            false
        }
        None => true,
    });
    if left {
        l.extra.push("Using where".into());
    }
    l.filtered = !left;
    if sources[j].policy.is_some() {
        l.extra.push("Using row policy".into());
    }
}

/// The bytes MySQL counts for a key part in key_len (nadb's own keys have no
/// fixed length): which parts are used can be read from it.
pub(crate) fn part_len(t: &TableDef, p: &Part) -> u32 {
    let c = &t.columns[p.col];
    let digits = |n: u32| n / 9 * 4 + [0, 1, 1, 2, 2, 3, 3, 4, 4][n as usize % 9];
    let frac = |fsp: u32| fsp.div_ceil(2);
    let n = match &c.kind {
        Kind::Int { bits, .. } => u32::from(*bits) / 8,
        Kind::Dec { precision, scale, .. } => digits(u32::from(*precision) - u32::from(*scale)) + digits(u32::from(*scale)),
        Kind::Float { single, .. } => if *single { 4 } else { 8 },
        Kind::Year => 1,
        Kind::Date => 3,
        Kind::Time { fsp } => 3 + frac(u32::from(*fsp)),
        Kind::DateTime { fsp } => 5 - u32::from(c.stamp) + frac(u32::from(*fsp)),
        Kind::Bit { bits } => u32::from(*bits).div_ceil(8),
        Kind::Text { members: Some(m), .. } if m.set => match m.len() { 0..=8 => 1, 9..=16 => 2, 17..=24 => 3, 25..=32 => 4, _ => 8 },
        Kind::Text { members: Some(m), .. } => if m.len() < 256 { 1 } else { 2 },
        Kind::Text { max_chars, fixed, .. } => p.prefix.or(*max_chars).unwrap_or(768) * 4 + if *fixed { 0 } else { 2 },
        Kind::Bytes { max, .. } => p.prefix.or(max.map(|n| n as u32)).unwrap_or(3072) + 2,
        Kind::Json => 0,
    };
    n + u32::from(c.nullable)
}

// ---------- rows that are not read ----------

/// Texts that stand for a value: a number, a word, a date.
const SAMPLES: [&str; 3] = ["1", "a", "2000-01-01"];

fn sample(kind: &Kind, round: usize) -> Value {
    let text = |s: &str| Value::Text(s.into());
    let v = match kind {
        Kind::Text { members: Some(m), .. } => m.iter().next().map_or(Value::Null, |m| text(m)),
        Kind::Text { .. } => return text(SAMPLES[round]),
        Kind::Json => return text(&if round == 0 { "1".to_string() } else { format!("\"{}\"", SAMPLES[round]) }),
        Kind::Bytes { .. } => return Value::Bytes(b"1".to_vec()),
        Kind::Date | Kind::DateTime { .. } => text("2000-01-01"),
        Kind::Time { .. } => text("00:00:01"),
        Kind::Year => Value::Int(2000),
        _ => Value::Int(1),
    };
    v.coerce(kind).unwrap_or(Value::Int(1))
}

/// A row for each table before `upto`.
fn sample_row(sources: &Sources, upto: usize, round: usize) -> Row<'static> {
    sources.iter().enumerate().map(|(i, s)| (i < upto).then(|| s.def.columns.iter().map(|c| sample(&c.kind, round)).collect::<Vec<_>>().into())).collect()
}

/// Tell the subqueries of these expressions, each once (as they are run
/// once, or once for each row of the outer query).
fn subqueries(all: &[&Expr], sources: &Sources, ctx: &mut Ctx) -> Result<(), String> {
    let mut list: Vec<&Expr> = Vec::new();
    // (Those compared with a row: as many columns as it has are right.)
    let mut wide: Vec<(&Select, String)> = Vec::new();
    for e in all {
        walk(e, &mut |x| match x {
            Expr::Subquery(q) if rows::place(q).is_some() || crate::functions::marker(q).is_some() || crate::functions::once(q) => {}
            Expr::Subquery(_) | Expr::Exists(_) => list.push(x),
            Expr::Func(n, a) if n == rows::ROWS => {
                if let [_, _, Expr::Lit(Lit::Num(n)), _, Expr::Subquery(q)] = a.as_slice() {
                    wide.push((q, format!("Operand should contain 1 column(s), the subquery has {}", n)));
                }
            }
            _ => {}
        });
    }
    let row = sample_row(sources, sources.len(), 0);
    for x in list {
        let (Expr::Subquery(q) | Expr::Exists(q)) = x else { continue };
        let new = trace(|t| {
            let new = !t.seen.iter().any(|(id, s)| *id == t.cur.0 && *s == **q);
            if new {
                t.seen.push((t.cur.0, (**q).clone()));
            }
            new
        });
        if new {
            TOLD.set(true);
            let r = eval(x, &|q, n| lookup(sources, &row, q, n), ctx);
            TOLD.set(false);
            match r {
                Err(e) if wide.iter().any(|(w, text)| **w == **q && *text == e) => {}
                r => drop(r?),
            }
        }
    }
    Ok(())
}

/// Shows no rows. A look at one key is let through: `ordered_plan` asks
/// whether an index holds values that differ in trailing spaces only.
struct NoRows<'a>(&'a dyn Reader, bool);

impl Reader for NoRows<'_> {
    fn index_only(&self, table: u32) -> bool {
        self.1 && self.0.index_only(table) && !self.0.takes() && !self.0.recorded()
    }
    fn get(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if limit == 1 { self.0.scan(s, e, 1) } else { Vec::new() }
    }
    fn about(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        self.0.about(s, e)
    }
    fn rough(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        self.0.rough(s, e)
    }
    fn inside(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        self.0.inside(s, e)
    }
    fn scan_rev(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        Vec::new()
    }
}

// ---------- the statement ----------

/// What the views a statement reads take. To be told how they are read is
/// to be told what they read: an EXPLAIN takes the asker's own rights on it
/// (and names no view).
pub fn needs(st: &Stmt, cat: &Catalog, s: &Session) -> Vec<crate::views::Need> {
    let Stmt::Show(Show::Explain { stmt, .. }) = st else {
        let mut out = crate::views::needs(&tables_of_stmt(st), cat, s);
        out.extend(crate::views::write_needs(st, cat, s).into_iter().filter(|n| !out.contains(n)).collect::<Vec<_>>());
        return out;
    };
    let mut out = Vec::new();
    for n in crate::views::needs(&tables_of_stmt(stmt), cat, s) {
        let n = crate::views::Need { view: String::new(), account: None, table: n.table, privilege: n.privilege };
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// The views a statement reads or writes through, inner ones too.
pub fn views_used(st: &Stmt, cat: &Catalog, s: &Session) -> Vec<String> {
    if cat.views.is_empty() {
        return Vec::new();
    }
    let mut out = crate::views::used(&tables_of_stmt(st), cat, s);
    out.extend(crate::views::write_needs(st, cat, s).into_iter().map(|n| n.view));
    out
}

/// EXPLAIN `st`: nothing is run, written or locked.
pub fn explain(st: &Stmt, refused: Option<&str>, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    if let Some(why) = refused {
        return Err(why.to_string());
    }
    super::policy::enter(cat, rd, s, |cat, rd| crate::tz::reading(cat, rd, || explain_here(st, cat, rd, ctx, s)))
}

fn explain_here(st: &Stmt, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    struct Off;
    impl Drop for Off {
        fn drop(&mut self) {
            ON.set(false);
            TOLD.set(false);
            TRACE.with(|t| *t.borrow_mut() = Trace::default());
        }
    }
    let _off = Off;
    let _zone = crate::zone::enter(s, &ctx.now)?;
    trace(|t| *t = Trace::default());
    ON.set(true);
    // EXPLAIN itself is an ordinary read. The statement it describes
    // may instead have to watch or lock rows, including in subqueries.
    let rd = &NoRows(rd, matches!(st, Stmt::Select(s) if s.lock.is_none()));
    let start = |kind: &str| trace(|t| (t.last, t.cur) = (1, (1, kind.to_string())));
    let names = |table: &TableRef, joins: &[Join]| trace(|t| t.names = all_tables(table, joins).map(|t| binding(t).to_string()).collect());
    match st {
        Stmt::Select(sel) => {
            select(sel, cat, rd, ctx, s)?;
        }
        Stmt::Update(u) => {
            start("UPDATE");
            names(&u.table, &u.joins);
            let mut targets = Vec::new();
            for (q, c, _) in &u.sets {
                match set_table(u, q.as_deref())? {
                    Some(i) => targets.push(i),
                    // (Named without its table: the one that has it.)
                    None => targets.extend(all_tables(&u.table, &u.joins).position(|t| u.joins.is_empty() || cat.get(&format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name)).is_some_and(|d| d.column(c).is_some()))),
                }
            }
            trace(|t| t.write = Some((targets, u.sets.iter().map(|x| x.2.clone()).collect())));
            update(u, cat, rd, ctx, s)?;
        }
        Stmt::Delete(d) => {
            start("DELETE");
            names(&d.table, &d.joins);
            let targets = if d.targets.is_empty() { vec![0] } else { delete_tables(d, &s.database)? };
            trace(|t| t.write = Some((targets, Vec::new())));
            delete(d, cat, rd, ctx, s)?;
        }
        Stmt::Insert(i) => {
            let kind = if i.replace { "REPLACE" } else { "INSERT" };
            start(kind);
            insert(i, cat, rd, ctx, s)?;
        }
        _ => return Err("EXPLAIN of this statement is not supported yet: only SELECT, INSERT, REPLACE, UPDATE and DELETE".into()),
    }
    let mut lines = trace(|t| std::mem::take(&mut t.lines));
    lines.sort_by_key(|l| l.id);
    let several = lines.iter().any(|l| l.id != 1);
    lines.iter_mut().filter(|l| several && l.kind == "SIMPLE").for_each(|l| l.kind = "PRIMARY".into());
    Ok(ResultSet { columns: columns(), rows: lines.into_iter().map(values).collect(), charge: None, found: None, flags: Vec::new() })
}

fn insert(i: &Insert, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(), String> {
    let full = crate::exec::qualify(s, &i.table);
    let (db, short) = full.split_once('.').unwrap_or(("", &full));
    let target = TableRef { db: Some(db.into()), name: short.into(), alias: None, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() };
    crate::views::refuse_write([&target], "INSERT", cat, s)?;
    let t = cat.get(&full).ok_or_else(|| cat.missing(&full))?;
    if let Some(c) = i.columns.iter().flatten().chain(i.on_duplicate.iter().map(|x| &x.0)).find(|c| t.column(c).is_none()) {
        return Err(format!("unknown column {} in {}", c, t.name));
    }
    trace(|t| push(t, Line { table: Some(short.into()), how: Some("ALL"), ..Line::default() }));
    let exprs: Vec<&Expr> = i.rows.iter().flatten().chain(i.on_duplicate.iter().map(|x| &x.1)).filter(|e| has_subquery(e)).collect();
    if !exprs.is_empty() {
        let runner = subquery_runner(cat, rd, s);
        // (Those of ON DUPLICATE KEY UPDATE see the row that is there.)
        let sources = one_source(t);
        crate::eval::with_subqueries(&runner, || subqueries(&exprs, &sources, ctx))?;
    }
    if let Some(sel) = &i.select {
        trace(|t| t.next = Some((1, "SIMPLE".into())));
        let got = select(sel, cat, rd, ctx, s)?.columns.len();
        if got != i.columns.as_ref().map_or(t.columns.len(), |c| c.len()) {
            return Err("Column count doesn't match value count at row 1".into());
        }
    }
    Ok(())
}

/// The columns of MySQL's EXPLAIN.
fn columns() -> Vec<Column> {
    let text = |n: u32| Kind::Text { max_chars: Some(n), max_bytes: None, mode: TextMode::default(), members: None, cs: crate::value::Charset::Full, fixed: false };
    let big = Kind::Int { bits: 64, unsigned: true };
    let of = |n: &str, kind: Kind| Column { kind: Some(kind), ..Column::computed(n.into()) };
    vec![
        of("id", big.clone()), of("select_type", text(19)), of("table", text(64)), of("partitions", text(1024)), of("type", text(10)), of("possible_keys", text(4096)),
        of("key", text(64)), of("key_len", text(4096)), of("ref", text(1024)), of("rows", big), of("filtered", Kind::Float { single: false, unsigned: false }), of("Extra", text(255)),
    ]
}

fn values(l: Line) -> Vec<Value> {
    let or = |v: Option<String>| v.map_or(Value::Null, Value::Text);
    let list = |v: Vec<String>, by: &str| if v.is_empty() { Value::Null } else { Value::Text(v.join(by)) };
    // (Of how many rows a condition keeps, nothing is known.)
    let filtered = if l.filtered && l.rows.is_some() { Value::Float(100.0) } else { Value::Null };
    vec![
        Value::UInt(l.id.into()), Value::Text(l.kind), or(l.table), Value::Null, or(l.how.map(String::from)), list(l.possible, ","),
        or(l.key), or(l.key_len), or(l.refs), l.rows.map_or(Value::Null, Value::UInt), filtered, list(l.extra, "; "),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    /// A store that remembers which key of which table was walked.
    #[derive(Default)]
    struct Seen(RefCell<BTreeMap<Vec<u8>, Vec<u8>>>, RefCell<BTreeSet<(u32, u16)>>);
    impl Seen {
        fn note(&self, k: &[u8]) {
            self.1.borrow_mut().insert((u32::from_be_bytes(k[..4].try_into().unwrap()), u16::from_be_bytes(k[4..6].try_into().unwrap())));
        }
    }
    impl Reader for Seen {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            // (Reading a row found by an index is no walk of the primary key.)
            if k[4..6] != [0, 0] {
                self.note(k);
            }
            self.0.borrow().get(k).cloned()
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            if s >= e {
                return Vec::new();
            }
            // (Not `ordered_plan` looking for trailing spaces.)
            if limit > 1 || s.len() <= 6 || !s.ends_with(&[0, 2]) {
                self.note(s);
            }
            self.0.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    }

    fn sess() -> Session {
        Session { database: "app".into(), ..Session::default() }
    }

    fn run(db: &Seen, sql: &str) {
        let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
        let (b, _) = crate::exec::execute(&stmt, sql, &Catalog::load(db).unwrap(), db, &mut Ctx::new(1_700_000_000_000_000, 1), &sess()).unwrap_or_else(|e| panic!("{}: {}", sql, e));
        for (k, v) in b.changes {
            match v {
                Some(v) => db.0.borrow_mut().insert(k, v),
                None => db.0.borrow_mut().remove(&k),
            };
        }
    }

    fn setup() -> Seen {
        let db = Seen::default();
        run(&db, "CREATE TABLE a (id INT NOT NULL, x INT, y INT, s VARCHAR(20), d DATETIME NOT NULL, u BIGINT UNSIGNED, PRIMARY KEY (id), KEY kx (x, d), KEY ks (s), UNIQUE KEY ku (u))");
        run(&db, "CREATE TABLE b (g INT NOT NULL, d DATETIME NOT NULL, x INT, s VARCHAR(20) NOT NULL, j JSON, PRIMARY KEY (g, d), KEY kx (x), KEY ks (s(5)))");
        for i in 0..30 {
            run(&db, &format!("INSERT INTO a VALUES ({}, {}, {}, 's{}', '2026-01-{:02} 00:00:00', {})", i, i % 5, i % 3, i % 7, i % 28 + 1, i * 2));
            run(&db, &format!("INSERT INTO b VALUES ({}, '2026-01-{:02} 00:00:00', {}, 's{}', '{{\"k\": {}}}')", i % 5, i % 28 + 1, i % 6, i % 9, i));
        }
        db
    }

    fn tell(db: &Seen, sql: &str) -> Result<Vec<Vec<String>>, String> {
        let Stmt::Show(Show::Explain { stmt, refused }) = crate::parse_script(&format!("EXPLAIN {}", sql)).map_err(|e| e.to_string())?.remove(0).stmt else { panic!("{}", sql) };
        let rs = explain(&stmt, refused.as_deref(), &Catalog::load(db).unwrap(), db, &mut Ctx::new(1, 1), &sess())?;
        Ok(rs.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("-".into())).collect()).collect())
    }

    /// select_type, table, type, key, key_len, ref, Extra.
    fn short(db: &Seen, sql: &str) -> Vec<String> {
        tell(db, sql).unwrap_or_else(|e| panic!("{}: {}", sql, e)).iter().map(|r| [1, 2, 4, 6, 7, 8, 11].map(|i| r[i].as_str()).join("|")).collect()
    }

    #[test]
    fn endpoint_explain_requires_a_single_covered_range() {
        let db = setup();
        let plan = |cond: &str| short(&db, &format!("SELECT MAX(id) FROM a WHERE {cond}")).remove(0);
        assert!(plan("id < 20").ends_with("Select tables optimized away"));
        assert!(plan("id IN (1,2,3)").contains("|range|PRIMARY|"));
        assert!(!plan("id NOT BETWEEN 5 AND 900000").contains("optimized away"));
        assert!(!plan("id > 1 AND id <> 15").contains("optimized away"));
    }

    #[test]
    fn plans_are_told() {
        let db = setup();
        for (sql, want) in [
            ("SELECT * FROM a", vec!["SIMPLE|a|ALL|-|-|-|-"]),
            ("SELECT * FROM a WHERE id = 3", vec!["SIMPLE|a|const|PRIMARY|4|const|-"]),
            ("SELECT * FROM a WHERE id IN (1, 2, 3)", vec!["SIMPLE|a|range|PRIMARY|4|-|Using where"]),
            ("SELECT * FROM a WHERE x = 3 AND d > '2026-01-05' AND y = 1", vec!["SIMPLE|a|range|kx|10|-|Using where"]),
            ("SELECT * FROM a WHERE id = NULL", vec!["SIMPLE|-|-|-|-|-|Impossible WHERE"]),
            ("SELECT * FROM a WHERE x = 1 ORDER BY d DESC LIMIT 2", vec!["SIMPLE|a|ref|kx|5|const|Backward index scan"]),
            ("SELECT * FROM a ORDER BY id LIMIT 2", vec!["SIMPLE|a|index|PRIMARY|4|-|-"]),
            ("SELECT * FROM a ORDER BY y LIMIT 2", vec!["SIMPLE|a|ALL|-|-|-|Using filesort"]),
            ("SELECT * FROM a WHERE id = 1 ORDER BY y", vec!["SIMPLE|a|const|PRIMARY|4|const|-"]),
            ("SELECT COUNT(*) FROM b", vec!["SIMPLE|b|index|kx|5|-|Using index"]),
            ("SELECT x, MIN(d) FROM a GROUP BY x ORDER BY x", vec!["SIMPLE|a|range|kx|10|-|Using index for group-by (rows read at its ends); Using filesort"]),
            ("SELECT * FROM a JOIN b ON b.g = a.x AND b.d = a.d", vec!["SIMPLE|a|ALL|-|-|-|-", "SIMPLE|b|eq_ref|PRIMARY|9|app.a.x,app.a.d|-"]),
            ("SELECT * FROM a P LEFT JOIN b Q ON Q.s = P.s AND Q.x > 1", vec!["SIMPLE|P|ALL|-|-|-|-", "SIMPLE|Q|ref|ks|22|app.P.s|Using where"]),
            ("SELECT * FROM a JOIN b ON b.d = a.d", vec!["SIMPLE|a|ALL|-|-|-|-", "SIMPLE|b|ALL|-|-|-|Using where; Using join buffer (hash join)"]),
            // One row before it: read once, nothing to hold.
            ("SELECT * FROM a JOIN b ON b.d = a.d WHERE a.id = 1", vec!["SIMPLE|a|const|PRIMARY|4|const|-", "SIMPLE|b|ALL|-|-|-|Using where"]),
            // An order tried before the written one.
            ("SELECT P.id, Q.g FROM b Q JOIN a P ON P.x = Q.x WHERE P.id = 1", vec!["SIMPLE|P|const|PRIMARY|4|const|Tried first, up to 60 rows", "SIMPLE|Q|ref|kx|5|app.P.x|-"]),
            ("SELECT * FROM a JOIN b ON b.g = a.x ORDER BY a.id DESC LIMIT 3", vec!["SIMPLE|a|index|PRIMARY|4|-|Backward index scan; Tried first, up to 150 rows", "SIMPLE|b|ref|PRIMARY|4|app.a.x|-"]),
            ("SELECT * FROM a RIGHT JOIN b ON a.id = b.x WHERE a.y = 1", vec!["SIMPLE|b|ALL|-|-|-|-", "SIMPLE|a|eq_ref|PRIMARY|4|app.b.x|Using where"]),
            // The bracketed table that the ON is about goes first, by its own name.
            ("SELECT * FROM a P JOIN a Q ON Q.y = P.x RIGHT JOIN b ON Q.id = b.x", vec!["SIMPLE|b|ALL|-|-|-|-", "SIMPLE|Q|eq_ref|PRIMARY|4|app.b.x|-", "SIMPLE|P|ref|kx|5|app.Q.y|Using where"]),
            // A key or not, by what the document holds.
            ("SELECT * FROM b JOIN a ON a.id = b.j->'$.k'", vec!["SIMPLE|b|ALL|-|-|-|-", "SIMPLE|a|ALL|-|-|-|Range checked for each record (index map: 0x1)"]),
            ("SELECT * FROM a WHERE id IN (SELECT x FROM b WHERE b.g = a.y)", vec!["PRIMARY|a|ALL|-|-|-|Using where", "DEPENDENT SUBQUERY|b|ref|PRIMARY|4|const|-"]),
            ("SELECT * FROM (SELECT x, MAX(id) m FROM a GROUP BY x) t JOIN a ON a.id = t.m", vec!["PRIMARY|<derived2>|ALL|-|-|-|-", "PRIMARY|a|eq_ref|PRIMARY|4|t.m|-", "DERIVED|a|ALL|-|-|-|Using temporary"]),
            ("SELECT id FROM a UNION SELECT g FROM b UNION ALL SELECT 1 ORDER BY 1", vec!["PRIMARY|a|ALL|-|-|-|-", "UNION|b|ALL|-|-|-|-", "UNION|-|-|-|-|-|No tables used", "UNION RESULT|<union1,2,3>|ALL|-|-|-|Using temporary; Using filesort"]),
            ("SELECT RANK() OVER (ORDER BY y) FROM a WHERE x = 1", vec!["SIMPLE|a|ref|kx|5|const|Using temporary; Using filesort"]),
            ("SELECT * FROM a WHERE x = 1 OR x = 3", vec!["SIMPLE|a|range|kx|5|-|Using where"]),
            ("SELECT * FROM a WHERE x = 1 OR u = 3 OR id = 4", vec!["SIMPLE|a|index_merge|kx,ku,PRIMARY|5,9,4|-|Using union(kx,ku,PRIMARY); Using where"]),
            ("SELECT * FROM a WHERE x = 1 OR y = 3", vec!["SIMPLE|a|ALL|-|-|-|Using where"]),
            ("DELETE FROM a WHERE x = 1 OR u = 3", vec!["DELETE|a|index_merge|kx,ku|5,9|-|Using union(kx,ku); Using where"]),
            ("UPDATE a SET y = (SELECT MAX(x) FROM b) WHERE id > 4", vec!["UPDATE|a|range|PRIMARY|4|-|Using where", "SUBQUERY|-|-|-|-|-|Select tables optimized away"]),
            ("UPDATE a JOIN b ON b.g = a.id SET b.x = 1 WHERE a.id = 2", vec!["SIMPLE|a|const|PRIMARY|4|const|-", "UPDATE|b|ref|PRIMARY|4|app.a.id|-"]),
            ("DELETE FROM a WHERE u = 4", vec!["DELETE|a|const|ku|9|const|-"]),
            // `<=>` by the keys of `=`. Of NULLs a unique key may hold many.
            ("SELECT * FROM a WHERE id <=> 3", vec!["SIMPLE|a|const|PRIMARY|4|const|-"]),
            ("SELECT * FROM a WHERE 4 <=> u", vec!["SIMPLE|a|const|ku|9|const|-"]),
            ("SELECT * FROM a WHERE u <=> NULL", vec!["SIMPLE|a|ref|ku|9|const|-"]),
            ("SELECT * FROM a WHERE x <=> NULL AND d > '2026-01-05' AND y = 1", vec!["SIMPLE|a|range|kx|10|-|Using where"]),
            ("SELECT * FROM a WHERE x <=> NULL ORDER BY d DESC LIMIT 2", vec!["SIMPLE|a|ref|kx|5|const|Backward index scan"]),
            ("SELECT * FROM a WHERE (x, d) <=> (1, '2026-01-05')", vec!["SIMPLE|a|ref|kx|10|const,const|-"]),
            ("SELECT * FROM a WHERE NOT (x <=> 1)", vec!["SIMPLE|a|ALL|-|-|-|Using where"]),
            ("SELECT * FROM a JOIN b ON b.x <=> a.x", vec!["SIMPLE|a|ALL|-|-|-|-", "SIMPLE|b|ref|kx|5|app.a.x|-"]),
            ("SELECT * FROM a LEFT JOIN b ON b.g = a.id WHERE b.x <=> NULL", vec!["SIMPLE|a|ALL|-|-|-|-", "SIMPLE|b|ref|PRIMARY|4|app.a.id|Using where"]),
            ("UPDATE a SET y = 1 WHERE x <=> 1 AND y = 2 ORDER BY ABS(y), id DESC LIMIT 1", vec!["UPDATE|a|ref|kx|5|const|Using where; Using filesort"]),
            ("DELETE FROM a WHERE x <=> 1 OR u <=> NULL", vec!["DELETE|a|index_merge|kx,ku|5,9|-|Using union(kx,ku); Using where"]),
            ("SELECT * FROM a WHERE x IS NULL AND y = 1", vec!["SIMPLE|a|ref|kx|5|const|Using where"]),
            ("SELECT * FROM a WHERE id IS NULL", vec!["SIMPLE|-|-|-|-|-|Impossible WHERE"]),
            ("UPDATE a SET y = 1 ORDER BY id LIMIT 1", vec!["UPDATE|a|index|PRIMARY|4|-|-"]),
            ("DELETE FROM a WHERE x IS NULL ORDER BY d DESC LIMIT 2", vec!["DELETE|a|ref|kx|5|const|Backward index scan"]),
            ("DELETE FROM a WHERE y = 1 ORDER BY d LIMIT 2", vec!["DELETE|a|ALL|-|-|-|Using where; Using filesort"]),
            ("INSERT INTO a (id, d) SELECT g + 100, d FROM b WHERE x = 1", vec!["INSERT|a|ALL|-|-|-|-", "SIMPLE|b|ref|kx|5|const|-"]),
        ] {
            assert_eq!(short(&db, sql), want, "{}", sql);
        }
        for (sql, err) in [("ANALYZE SELECT 1", "not supported"), ("FORMAT=JSON SELECT 1", "not supported"), ("FORMAT=x SELECT 1", "Unknown EXPLAIN format name: 'x'"), ("SELECT * FROM nope", "does not exist"), ("SELECT nope FROM a", "Unknown column"), ("INSERT INTO a (nope) VALUES (1)", "unknown column"), ("DROP TABLE a", "expected")] {
            let e = tell(&db, sql).unwrap_err();
            assert!(e.contains(err), "{}: {}", sql, e);
        }
        // Afterwards, statements run again.
        assert!(!on());
        // Of a table, it is DESCRIBE.
        assert!(matches!(crate::parse_script("EXPLAIN a").unwrap()[0].stmt, Stmt::Show(Show::Columns { .. })));
    }

    /// Its groups are the whole index: there is no part after them.
    #[test]
    fn groups_by_a_whole_index() {
        let db = Seen::default();
        run(&db, "CREATE TABLE g (id INT PRIMARY KEY, a INT, b INT, KEY k (a, b), KEY j (b))");
        (0..90).for_each(|i| run(&db, &format!("INSERT INTO g VALUES ({}, {}, {})", i, i % 3, i % 7)));
        for (sql, key) in [("SELECT b FROM g GROUP BY b", "|j|5|"), ("SELECT a FROM g GROUP BY a", "|k|5|"), ("SELECT a, MIN(b) FROM g GROUP BY a", "|k|10|"), ("SELECT a, b FROM g GROUP BY a, b", "|k|10|")] {
            let told = short(&db, sql);
            assert!(told[0].contains(key), "{}: {:?}", sql, told);
        }
    }

    #[test]
    fn index_hints_restrict_possible_and_chosen_keys_in_every_read_path() {
        let db = setup();
        let plan = |sql: &str| tell(&db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let first = |sql: &str| plan(sql).remove(0);
        let forced = first("SELECT id FROM a FORCE INDEX (kx) WHERE x=1 AND id=1");
        assert_eq!((&forced[5][..], &forced[6][..]), ("kx", "kx"));
        let empty = first("SELECT id FROM a USE INDEX () WHERE x=1");
        assert_eq!((&empty[5][..], &empty[6][..]), ("-", "-"));
        let ignored = first("SELECT id FROM a IGNORE INDEX (PRIMARY) WHERE x=1 AND id=1");
        assert_eq!((&ignored[5][..], &ignored[6][..]), ("kx", "kx"));
        assert!(tell(&db, "SELECT id FROM a FORCE INDEX (k) WHERE x=1").unwrap_err().contains("doesn't exist"));
        let abbreviated = first("SELECT id FROM a FORCE INDEX (PRIM) WHERE id=1");
        assert_eq!((&abbreviated[5][..], &abbreviated[6][..]), ("PRIMARY", "PRIMARY"));
        let scoped = first("SELECT id FROM a FORCE INDEX FOR JOIN (kx) FORCE INDEX FOR ORDER BY (ks) WHERE x=1 ORDER BY id LIMIT 2");
        assert_eq!((&scoped[5][..], &scoped[6][..]), ("kx", "kx"));
        assert!(scoped[11].contains("filesort"));
        let merged = first("SELECT id FROM a FORCE INDEX (kx,ku,PRIMARY) WHERE x=1 OR u=4 OR id=3");
        assert_eq!(merged[4], "index_merge");
        assert_eq!(merged[6], "kx,ku,PRIMARY");
        let update = first("UPDATE a FORCE INDEX (kx) SET y=1 WHERE x=1");
        assert_eq!((&update[5][..], &update[6][..]), ("kx", "kx"));
        let delete = first("DELETE a FROM a FORCE INDEX (kx) WHERE x=1");
        assert_eq!((&delete[5][..], &delete[6][..]), ("kx", "kx"));
        let grouped = first("SELECT x, MIN(d) FROM a IGNORE INDEX FOR GROUP BY (kx) GROUP BY x");
        assert!(!grouped[11].contains("Using index for group-by"));
    }

    /// A number written as a text finds the key that the number finds.
    #[test]
    fn number_texts_find_keys() {
        let db = setup();
        for (text, number) in [("id = '5'", "id = 5"), ("id IN ('5', '6')", "id IN (5, 6)"), ("'5' = id", "5 = id"), ("id BETWEEN '2' AND '3'", "id BETWEEN 2 AND 3"), ("x = '5'", "x = 5")] {
            let plan = |c: &str| tell(&db, &format!("SELECT * FROM a WHERE {}", c)).unwrap().into_iter().map(|l| (l[4].clone(), l[6].clone())).collect::<Vec<_>>();
            assert_eq!(plan(text), plan(number), "{}", text);
            assert_ne!(plan(text)[0].0, "ALL", "{}", text);
        }
        assert_eq!(tell(&db, "SELECT * FROM a WHERE id = 'x5'").unwrap()[0][4], "ALL");
    }

    /// What random queries walk is what EXPLAIN said they would, and
    /// EXPLAIN itself walks nothing.
    #[test]
    fn told_is_what_runs() {
        let db = setup();
        let cat = Catalog::load(&db).unwrap();
        let mut seed = 7u64;
        let mut n = |to: usize| {
            seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
            (seed >> 33) as usize % to
        };
        let (mut checked, mut nonempty, mut orders, mut merged) = (0, 0, 0, 0);
        for _ in 0..4000 {
            let tables: Vec<&str> = (0..1 + n(3)).map(|_| ["a", "b"][n(2)]).collect();
            let ints = |t: &str| if t == "a" { vec!["id", "x", "y", "u"] } else { vec!["g", "x"] };
            let cond = |j: usize, joined: bool, n: &mut dyn FnMut(usize) -> usize| {
                let c = ints(tables[j]);
                let c = c[n(c.len())];
                if joined {
                    let i = n(j);
                    let o = ints(tables[i]);
                    let o = o[n(o.len())];
                    return match n(6) {
                        0 => format!("t{j}.s = t{i}.s"),
                        1 => format!("t{j}.d = t{i}.d"),
                        2 => format!("t{j}.{c} = t{i}.{o} + 1"),
                        3 => format!("t{j}.{c} > t{i}.{o}"),
                        4 if o == "x" => format!("t{j}.{c} <=> t{i}.{o}"),
                        _ => format!("t{i}.{o} = t{j}.{c}"),
                    };
                }
                match n(9) {
                    0 => format!("t{j}.{c} IN ({}, {})", n(6), n(6)),
                    1 => format!("t{j}.{c} > {}", n(20)),
                    2 => format!("t{j}.{c} BETWEEN {} AND {}", n(6), n(20)),
                    3 => format!("t{j}.s = 's{}'", n(9)),
                    4 => format!("t{j}.d >= '2026-01-{:02}'", 1 + n(28)),
                    5 => format!("t{j}.d = '2026-01-{:02}'", 1 + n(28)),
                    6 => format!("t{j}.s LIKE 's{}%'", n(9)),
                    _ => format!("t{j}.{c} = {}", n(8)),
                }
            };
            let mut from = format!("{} t0", tables[0]);
            for (j, t) in tables.iter().enumerate().skip(1) {
                let on: Vec<String> = (0..1 + n(2)).map(|_| cond(j, true, &mut n)).collect();
                from += &format!(" {} {} t{} ON {}", ["JOIN", "LEFT JOIN"][n(2)], t, j, on.join(" AND "));
            }
            let filter: Vec<String> = (0..n(3)).map(|_| {
                let j = n(tables.len());
                match n(3) {
                    0 => format!("({} OR {})", cond(j, false, &mut n), cond(j, false, &mut n)),
                    _ => cond(j, false, &mut n),
                }
            }).collect();
            let filter = if filter.is_empty() { String::new() } else { format!(" WHERE {}", filter.join(" AND ")) };
            let sql = match n(5) {
                0 => format!("SELECT t0.x, MAX(t0.d) FROM {}{} GROUP BY t0.x ORDER BY t0.x", from, filter),
                1 => format!("SELECT * FROM {}{} ORDER BY t0.{} {} LIMIT {}", from, filter, ["x", "d", "s"][n(3)], ["", "DESC"][n(2)], 1 + n(4)),
                2 => format!("SELECT COUNT(*) FROM {}{}", from, filter),
                _ => format!("SELECT * FROM {}{}", from, filter),
            };
            db.1.borrow_mut().clear();
            let lines = tell(&db, &sql).unwrap_or_else(|e| panic!("{}: {}", sql, e));
            // (Loading the catalog walks it.)
            let walked: Vec<_> = db.1.borrow().iter().filter(|(t, _)| cat.tables.values().any(|d| d.id == *t)).cloned().collect();
            assert!(walked.is_empty(), "EXPLAIN {} walked {:?}", sql, walked);
            let mut told = BTreeSet::new();
            let mut sure = BTreeSet::new();
            // An order may be tried first, and given up for the written one.
            let mut all = lines.clone();
            let tried = lines.iter().any(|l| l[11].contains("Tried first"));
            if tried {
                orders += 1;
                for i in 1.. {
                    GIVEN_UP.set(i);
                    let next = tell(&db, &sql).unwrap();
                    GIVEN_UP.set(0);
                    let last = !next.iter().any(|l| l[11].contains("Tried first"));
                    all.extend(next);
                    if last {
                        break;
                    }
                }
            }
            for l in all.iter().filter(|l| l[2] != "-") {
                let def = &cat.tables[&format!("app.{}", tables[l[2][1..].parse::<usize>().unwrap()])];
                if l[11].starts_with("Range checked") {
                    (0..8).for_each(|i| { told.insert((def.id, i)); });
                    continue;
                }
                let named = |k: &str| def.indexes.iter().find(|i| i.name == k).map_or(0, |i| i.id);
                if l[4] == "index_merge" {
                    merged += 1;
                    let ids: Vec<_> = l[6].split(',').map(|k| (def.id, named(k))).collect();
                    told.extend(ids.clone());
                    if !tried {
                        sure.extend(ids);
                    }
                    continue;
                }
                let id = named(&l[6]);
                told.insert((def.id, id));
                if sql.contains("<=>") {
                    // (For a NULL of a table before it the table is read.)
                    told.insert((def.id, 0));
                }
                if l[11].contains("join buffer") {
                    // (Held from the second row before it on: the first is
                    // looked up as it comes, maybe by another key.)
                    told.extend(def.indexes.iter().filter(|i| l[5].split(',').any(|k| k == i.name)).map(|i| (def.id, i.id)));
                    if l[5].contains("PRIMARY") {
                        told.insert((def.id, 0));
                    }
                }
                if !tried && !l[11].contains("join buffer") && !l[11].contains("Impossible") && !(id == 0 && l[4] == "eq_ref") {
                    sure.insert((def.id, id));
                }
            }
            let Stmt::Select(sel) = crate::parse_script(&sql).unwrap().remove(0).stmt else { panic!() };
            db.1.borrow_mut().clear();
            let rows = select(&sel, &cat, &db, &mut Ctx::new(1, 1), &sess()).unwrap_or_else(|e| panic!("{}: {}", sql, e)).rows;
            let ran = db.1.borrow().clone();
            assert!(ran.is_subset(&told), "{}\nwalked {:?}, told {:?}\n{:?}", sql, ran, told, lines);
            if !rows.is_empty() && !sql.contains("LEFT") && !sql.contains("COUNT") {
                assert!(sure.is_subset(&ran), "{}\nwalked {:?}, told {:?}\n{:?}", sql, ran, sure, lines);
                nonempty += 1;
            }
            checked += 1;
        }
        assert!(checked == 4000 && nonempty > 800 && orders > 200 && merged > 100, "{} of {}, {}, {}", nonempty, checked, orders, merged);
    }

    #[test]
    fn views_are_explained_with_ones_own_rights() {
        let db = setup();
        run(&db, "CREATE VIEW v AS SELECT id, x FROM a WHERE x = 1");
        assert_eq!(short(&db, "SELECT * FROM v WHERE id = 1"), ["SIMPLE|a|const|PRIMARY|4|const|Using where"]);
        let cat = Catalog::load(&db).unwrap();
        let st = |sql: &str| crate::parse_script(sql).unwrap().remove(0).stmt;
        let run_it = needs(&st("SELECT * FROM v"), &cat, &sess());
        assert!(run_it[0].account.is_some() && run_it[0].view == "app.v");
        let told = needs(&st("/* x */ EXPLAIN SELECT * FROM v"), &cat, &sess());
        assert_eq!(told, [crate::views::Need { view: String::new(), account: None, table: "app.a".into(), privilege: "SELECT".into() }]);
    }

    #[test]
    fn table_status_is_information_schema() {
        let db = setup();
        run(&db, "CREATE TABLE other.t (id INT NOT NULL PRIMARY KEY)");
        let q = |sql: &str| {
            let Stmt::Select(sel) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
            let rs = select(&sel, &Catalog::load(&db).unwrap(), &db, &mut Ctx::new(1, 1), &sess()).unwrap_or_else(|e| panic!("{}: {}", sql, e));
            assert_eq!(rs.columns.len(), 18);
            assert_eq!((rs.columns[0].name.as_str(), rs.columns[17].name.as_str()), ("Name", "Comment"));
            rs.rows.iter().map(|r| r[0].to_text().unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(q("SHOW TABLE STATUS"), ["a", "b"]);
        assert_eq!(q("show table status from other"), ["t"]);
        assert_eq!(q("SHOW TABLE STATUS LIKE 'a%'"), ["a"]);
        assert!(q("SHOW TABLE STATUS LIKE 'A'").is_empty());
        assert_eq!(q("SHOW TABLE STATUS IN `app` WHERE Name = 'b' AND Engine IS NOT NULL;"), ["b"]);
        assert!(crate::showstatus::TableStatus::of("SELECT 'SHOW TABLE STATUS'").is_none());
        // (No way out of the brackets its condition is put in.)
        assert!(crate::showstatus::TableStatus::of("SHOW TABLE STATUS WHERE 1) OR (1").is_none() || crate::parse_script("SHOW TABLE STATUS WHERE 1) OR (1").is_err());
    }
}
