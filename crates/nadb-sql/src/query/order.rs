//! A better order for a join that is to be done by nested loops (join.rs):
//! no few rows lead it (`join::first`), and threads cannot share it out, as a
//! subquery is asked of its rows or a table is too large to be held. The
//! written order may then multiply tables, or read a long one again for each
//! row before it.
//!
//! What each order reads is worked out from the sizes the store knows, the
//! keys, and a few rows from both ends of each table, which tell how long a
//! row is and how many meet the table's own conditions. Another order is
//! taken only if it reads far less, and is given up once it has read four times
//! what was thought, or a quarter of what the written one was thought to if that
//! is more, and never more than that one. Rows found in memory count as read.
//! A join in a subquery runs again and again: after each look in vain it goes
//! twice as many runs without one. And most joins are short: nothing is worked
//! out before the written order has read a good many rows.

#[cfg(test)]
use super::join::HELD_ROWS;
use super::join::{attempt, clear_around, equal_cells, loops_in_key_order, movable, moved, own, pure, From0};
use super::*;
use std::cell::{Cell, RefCell};

/// Rows looked at, from each end of a table.
const LOOK: usize = 100;
/// A row found by a key costs as much as so many read in a row.
const BY_KEY: f64 = 16.0;
/// A row put in memory and its key, likewise.
const HOLD: f64 = 2.0;
/// Less than this is read as soon as it is thought about: so many rows are
/// read in the written order first.
const SHORT: f64 = if cfg!(test) { 200.0 } else { 10_000.0 };

/// What is known of a table.
struct About {
    rows: f64,
    /// How many its own conditions read, and how many meet them.
    read: f64,
    left: f64,
    /// Can those be held in memory?
    fits: bool,
}

/// `a.x = b.y`, one of the two a table that is being placed.
type Tie = ((usize, usize), (usize, usize));

fn unique(t: &TableDef, cols: &[usize]) -> bool {
    let all = |parts: &[Part]| !parts.is_empty() && parts.iter().all(|p| p.prefix.is_none() && cols.contains(&p.col));
    all(&t.pk) || t.seen().any(|(_, ix)| ix.unique && all(&ix.parts))
}

fn about(j: usize, sources: &Sources, conds: &[Expr], rd: &dyn Reader, ctx: &mut Ctx) -> Option<About> {
    let src = &sources[j];
    let (start, end) = (prefix(src.def.id, 0), prefix_end(&prefix(src.def.id, 0)));
    let mut some = rd.scan(&start, &end, LOOK);
    let all = some.len() < LOOK;
    let rows = if all {
        some.len() as f64
    } else if src.db == DERIVED_DB {
        rd.count(&start, &end) as f64
    } else {
        let bytes = rd.about(&start, &end)? as f64;
        some.extend(rd.scan_rev(&start, &end, LOOK));
        let each = some.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() as f64 / some.len() as f64;
        (bytes / each).max(LOOK as f64)
    };
    let mine = own(j, conds, sources);
    let none: Row = vec![None; sources.len()];
    let mut within = None;
    let part = match plan_worth(src, j, &mine, sources, &none, rd, ctx) {
        // (No row can meet them: the written order is done at once.)
        Some(p) if p.ranges.is_empty() => return None,
        Some(p) => {
            within = p.ranges.first().zip(p.ranges.last()).filter(|_| p.index.is_none()).map(|(a, b)| (a.0.clone(), b.1.clone()));
            if all { 1.0 } else { part_of(&src.def, &p, rd)? }
        }
        None => 1.0,
    };
    // What the primary key's range holds says more than the ends of the table.
    let (looked, inside) = match &within {
        Some((a, b)) if !all => {
            let mut some = rd.scan(a, b, LOOK);
            if some.len() == LOOK {
                some.extend(rd.scan_rev(a, b, LOOK));
            }
            (some, true)
        }
        _ => (some, false),
    };
    let (pick, _) = Pick::new(j, std::iter::empty(), sources, ctx);
    let (mut met, mut bytes) = (0, 0);
    for (_, v) in &looked {
        let mut vals = Vec::new();
        pick.decode_into(v, src.def.columns.len(), &mut vals).ok()?;
        bytes += row_bytes(&vals) + 64;
        let mut row = none.clone();
        row[j] = Some(vals.into());
        // (Where one warns, who asks of which rows shows: as written.)
        let (pass, clean) = nullor::trial(ctx, |ctx| mine.iter().try_fold(true, |ok, c| Ok::<_, String>(ok && truthy(&eval(c, &|q, n| lookup(sources, &row, q, n), ctx)?))));
        met += usize::from(pass.ok().filter(|_| clean)?);
    }
    let (met, n) = (met as f64, looked.len().max(1) as f64);
    // (None of those looked at is not none of all.)
    let left = match all {
        true => met,
        // (Rows of the range only: of those read, so many meet them.)
        false if inside => (rows * part * met.max(0.5) / n).max(1.0),
        // (A key finds them where nobody looked: all it finds, if none was seen.)
        false if met == 0.0 && part < 1.0 => (rows * part).max(1.0),
        false => (rows * met.max(0.5) / n).min(rows * part).max(1.0),
    };
    let fits = left * bytes as f64 / n <= (RESULT_LIMIT.load(Ordering::Acquire) / 4) as f64;
    Some(About { rows, read: rows * part, left, fits })
}

/// What placing `j` after those in `before` costs for each row so far (in
/// rows read), what it costs once, and the rows of it that go with each.
fn placed(j: usize, before: &[usize], tables: &[About], ties: &[Tie], sources: &Sources) -> (f64, f64, f64) {
    let (me, t) = (&tables[j], &sources[j].def);
    let mine: Vec<Tie> = ties.iter().flat_map(|&(a, b)| [(a, b), (b, a)]).filter(|(a, b)| a.0 == j && before.contains(&b.0)).collect();
    if mine.is_empty() {
        return if me.fits { (me.left, me.read * HOLD, me.left) } else { (me.read, 0.0, me.left) };
    }
    let cols: Vec<usize> = mine.iter().map(|(a, _)| a.1).collect();
    // Rows of it with one value: one of its own key; as many as there are for
    // each row of a table whose key that is; not known: ten. What ties it to
    // one more table leaves fewer.
    let with = |cols: &[usize]| -> f64 {
        let mut found = me.rows;
        for &i in before {
            let (ours, theirs): (Vec<usize>, Vec<usize>) = mine.iter().filter(|(a, b)| b.0 == i && cols.contains(&a.1)).map(|(a, b)| (a.1, b.1)).unzip();
            if !ours.is_empty() {
                found /= if unique(t, &ours) { me.rows } else if unique(&sources[i].def, &theirs) { tables[i].rows } else { me.rows / 10.0 }.max(1.0);
            }
        }
        if unique(t, cols) { found.min(1.0) } else { found }
    };
    let found = with(&cols);
    let go = found * me.left / me.rows.max(1.0);
    let led = |parts: &[Part]| -> Vec<usize> { parts.iter().take_while(|p| p.prefix.is_none() && cols.contains(&p.col)).map(|p| p.col).collect() };
    let keys = std::iter::once((None, &t.pk)).chain(t.seen().map(|(i, ix)| (Some(i), &ix.parts)));
    let by_key = keys.filter(|(i, _)| sources[j].hints[0].allows(*i)).map(|(_, parts)| led(parts)).filter(|l| !l.is_empty()).map(|l| (1.0 + with(&l)) / 2.0 * BY_KEY).fold(f64::INFINITY, f64::min);
    let (each, once) = match (by_key.is_finite(), me.fits) {
        (true, false) => (by_key, 0.0),
        (false, true) => (1.0 + go, me.read * HOLD),
        (false, false) => (me.read, 0.0),
        // (Held only once that is less.)
        (true, true) => (by_key, me.read * HOLD),
    };
    (each, once, go)
}

fn cost(order: &[usize], tables: &[About], ties: &[Tie], sources: &Sources) -> (f64, f64) {
    let first = &tables[order[0]];
    let (mut sum, mut rows) = (first.read, first.left);
    for at in 1..order.len() {
        let (work, next) = step(order[at], &order[..at], rows, tables, ties, sources);
        (sum, rows) = (sum + work, next);
    }
    (sum, rows)
}

/// The work of one more table for so many rows, and the rows after it.
fn step(j: usize, before: &[usize], rows: f64, tables: &[About], ties: &[Tie], sources: &Sources) -> (f64, f64) {
    let (each, once, go) = placed(j, before, tables, ties, sources);
    // (Each asks once, and goes through the rows it finds.)
    let held = once + rows * (1.0 + go);
    let work = if once > 0.0 && each > 1.0 && go != tables[j].left { (rows * each).min(held) } else { once + rows * each };
    (work, rows * go)
}

/// Does it ask something else each time?
fn varied(sel: &Select) -> bool {
    let mut any = false;
    for e in select_exprs(sel) {
        walk(e, &mut |x| any |= match x {
            Expr::Func(f, _) => crate::funcs::varies(f),
            Expr::Subquery(s) | Expr::Exists(s) => varied(s),
            _ => false,
        });
    }
    any || sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).filter_map(|t| t.sub.as_deref()).any(varied) || sel.union.iter().any(|(_, m)| varied(m))
}

/// Which join of the statement this is, whatever values it is asked with.
fn which(sources: &Sources, filter: &[Expr]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    sources.iter().for_each(|s| (s.def.id, &s.binding).hash(&mut h));
    for e in filter {
        walk(e, &mut |x| {
            std::mem::discriminant(x).hash(&mut h);
            match x {
                Expr::Col(q, n) => (q, n).hash(&mut h),
                Expr::Binary(op, ..) => op.hash(&mut h),
                Expr::Func(f, _) => f.hash(&mut h),
                _ => {}
            }
        });
    }
    h.finish()
}

/// The tables in an order that reads far less.
struct Better {
    order: Vec<usize>,
    sources: Sources,
    filter: Vec<Expr>,
    /// Rows to read before it is given up.
    most: usize,
}

/// Joins the tables. In the written order at first: most joins are short, and
/// nothing is worked out for them. Once it has read a good many rows, another
/// order is thought about, once: if one reads far less, the join starts again
/// in that, else it goes on. `emit` is told each row, and None to start again.
/// `limit`: only so many rows are wanted. Unless `steady`, what is made of the
/// rows depends on which comes first.
pub(super) fn join(sources: &Sources, filter: &[Expr], limit: bool, steady: bool, rd: &dyn Reader, ctx: &mut Ctx, emit: &mut dyn FnMut(Option<&Row>) -> Result<bool, String>) -> Result<(), String> {
    if movable(sources) < 2 {
        return join::join_rows(sources, filter, limit, rd, ctx, &mut |r| emit(Some(r)));
    }
    let stable = limit || !steady;
    if explain::on() {
        if let Some(b) = better(sources, filter, stable, rd, ctx) {
            if b.run(sources, stable, rd, ctx, emit) {
                return Ok(());
            }
        }
        return join::join_rows(sources, filter, limit, rd, ctx, &mut |r| emit(Some(r)));
    }
    let (found, its) = (RefCell::new(None), RefCell::new(ctx.clone()));
    let think = || {
        let me = which(sources, filter);
        let ctx = &mut *its.borrow_mut();
        if !ctx.more.look(me) {
            return false;
        }
        let b = better(sources, filter, stable, rd, ctx);
        if b.is_none() {
            ctx.more.looked(me, false);
        }
        *found.borrow_mut() = b.map(|b| (me, b));
        found.borrow().is_some()
    };
    let before = ctx.more.warned_yet();
    let from = From0 { ordered: None, most: Cell::new(SHORT as usize), read: Cell::new(0), think: Some(&think), long: true };
    let done = join::join_rows_from(sources, filter, limit, rd, Some(&from), ctx, &mut |r| emit(Some(r)));
    let Some((me, b)) = found.take() else { return done };
    ctx.more.go_back(before.clone());
    emit(None)?;
    let done = b.run(sources, stable, rd, ctx, emit);
    ctx.more.looked(me, done);
    if done {
        return Ok(());
    }
    ctx.more.go_back(before);
    join::join_rows(sources, filter, limit, rd, ctx, &mut |r| emit(Some(r)))
}

/// `stable`: the rows are to come as the written order gives them.
fn better(sources: &Sources, filter: &[Expr], stable: bool, rd: &dyn Reader, ctx: &mut Ctx) -> Option<Better> {
    let m = movable(sources);
    if m < 2 || rd.recorded() || rd.takes() || ctx.more.searches.is_some() {
        return None;
    }
    if !sources.iter().all(|s| s.on.iter().chain(&s.narrow).chain(s.groups.iter().filter_map(|g| g.on.as_ref())).all(pure)) {
        return None;
    }
    // What subqueries are asked of comes last: of no more rows than before.
    let (asks, mut late): (Vec<Expr>, Vec<Expr>) = filter.iter().cloned().partition(pure);
    let mut vary = false;
    late.iter().for_each(|e| walk(e, &mut |x| vary |= match x {
        Expr::Func(f, _) => crate::funcs::varies(f),
        Expr::Subquery(s) | Expr::Exists(s) => varied(s),
        _ => false,
    }));
    if vary || !clear_around(sources, &late) {
        return None;
    }
    let mut conds = asks.clone();
    sources[..m].iter().filter_map(|s| s.on.as_ref()).for_each(|on| conjuncts(on, &mut conds));
    if STRICT_WRITE.get() && !conds.iter().all(|c| nullor::quiet(c, sources, ctx)) {
        return None;
    }
    let ties = equal_cells(&conds, sources, m);
    // (A table that is tied by something else may be read by that: not known.)
    let loose = |c: &Expr| refs(c, sources).is_none_or(|r| r.iter().any(|x| *x != r[0]) && r.iter().all(|&x| x < m)) && !matches!(c, Expr::Binary(op, a, b) if op == "=" && cell_of(a, sources).is_some() && cell_of(b, sources).is_some());
    let written: Vec<usize> = (0..m).collect();
    let tied = |i: usize| ties.iter().any(|(a, b)| a.0 == i && b.0 < i || b.0 == i && a.0 < i);
    if (1..m).any(|i| !tied(i) && conds.iter().any(|c| loose(c) && refs(c, sources).is_none_or(|r| r.contains(&i) && r.iter().all(|&x| x <= i)))) {
        return None;
    }
    // Each table is read once at most, and all of them in hardly more time than
    // it takes to look at some rows of each?
    let all = |s: &Source| if s.db == DERIVED_DB { Some(0) } else { rd.about(&prefix(s.def.id, 0), &prefix_end(&prefix(s.def.id, 0))) };
    let bytes = sources[..m].iter().map(all).sum::<Option<u64>>()?;
    if (1..m).all(tied) && bytes < (m as u64 * 20 * 2 * LOOK as u64 * 100).min(RESULT_LIMIT.load(Ordering::Acquire) as u64 / 16) {
        return None;
    }
    let mut tables = Vec::new();
    for j in 0..m {
        tables.push(about(j, sources, &conds, rd, ctx)?);
    }
    let (usual, _) = cost(&written, &tables, &ties, sources);
    if usual < SHORT {
        return None;
    }
    let mut best: Option<(f64, f64, Vec<usize>)> = None;
    for first in 0..m {
        let (mut order, mut sum, mut rows) = (vec![first], tables[first].read, tables[first].left);
        while order.len() < m {
            let next = (0..m).filter(|j| !order.contains(j)).map(|j| (j, step(j, &order, rows, &tables, &ties, sources)));
            let Some((j, (work, after))) = next.min_by(|(_, a), (_, b)| (a.0 + a.1 * BY_KEY).total_cmp(&(b.0 + b.1 * BY_KEY))) else { break };
            order.push(j);
            (sum, rows) = (sum + work, after);
        }
        if best.as_ref().is_none_or(|b| sum < b.0) {
            best = Some((sum, rows, order));
        }
    }
    let (sum, rows, mut order) = best?;
    if sum * 2.0 >= usual || order == written {
        return None;
    }
    if stable && (rows * 100.0 > room() as f64 || !loops_in_key_order(sources, filter, m, rd, ctx)) {
        return None;
    }
    order.extend(m..sources.len());
    let (mut s, mut f) = moved(sources, &asks, &order)?;
    f.append(&mut late);
    if stable {
        for (src, &at) in s.list.iter_mut().zip(&order) {
            if let (Some(need), true) = (&mut src.need, at < m) {
                sources[at].def.pk.iter().for_each(|p| need[p.col] = true);
            }
        }
    }
    // (What is tried in vain comes on top of the written order: a quarter of
    // it is risked, more only if that much was expected.)
    let most = (4.0 * sum).max(usual / 4.0).min(usual).min(1e15) as usize;
    Some(Better { order, sources: s, filter: f, most })
}

/// Bytes for the rows that are put back in order.
fn room() -> usize {
    RESULT_LIMIT.load(Ordering::Acquire) / 16
}

impl Better {
    /// False: given up, and `emit` was told to start again.
    fn run(&self, sources: &Sources, stable: bool, rd: &dyn Reader, ctx: &mut Ctx, emit: &mut dyn FnMut(Option<&Row>) -> Result<bool, String>) -> bool {
        let (order, s, f, m) = (&self.order, &self.sources, &self.filter, movable(sources));
        let from = From0 { ordered: None, most: Cell::new(self.most), read: Cell::new(0), think: None, long: true };
        if !stable {
            if attempt(order, s, f, &from, rd, ctx, &mut |r| emit(Some(r))) {
                return true;
            }
            let _ = emit(None);
            return false;
        }
        // In the order of the keys, one table after the other, as the written
        // loops would have met them.
        let (charge, mut held) = (Charge::default(), Vec::new());
        let kept = attempt(order, s, f, &from, rd, ctx, &mut |r| {
            let place: Vec<Vec<u8>> = sources[..m].iter().zip(r).map(|(s, r)| r.as_deref().map_or_else(Vec::new, |r| read_key(&s.def, r))).collect();
            let n = r.iter().map(|r| r.as_deref().map_or(8, |r| row_bytes(r) + 24)).sum::<usize>() + place.iter().map(|p| p.len() + 24).sum::<usize>();
            charge.add(n)?;
            if charge.0.load(Ordering::Acquire) > room() {
                return Err("too many rows to put in order".into());
            }
            held.push((place, join::kept(r)));
            Ok(true)
        });
        if !kept {
            return false;
        }
        held.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, r) in &held {
            match emit(Some(r)) {
                Ok(true) => {}
                Ok(false) => return true,
                // (One thread in the written order says what is wrong.)
                Err(_) => {
                    let _ = emit(None);
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Db, NOW};

    /// Knows how long its ranges are, as a store does.
    struct Long<'a>(&'a Db);

    impl Reader for Long<'_> {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k)
        }
        fn scan(&self, lo: &[u8], hi: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.scan(lo, hi, limit)
        }
        fn about(&self, lo: &[u8], hi: &[u8]) -> Option<u64> {
            Some(self.0.scan(lo, hi, usize::MAX).iter().map(|(k, v)| (k.len() + v.len()) as u64).sum())
        }
    }

    /// Most of its work is rows found in memory: calls with agents, of three
    /// teams only, before the codes, which few calls have.
    #[test]
    fn an_order_is_given_up_for_rows_found_in_memory_too() {
        let db = Db::new();
        db.ok("create table agents (id int primary key, team int)");
        db.ok("create table codes (code int primary key, label varchar(20))");
        db.ok("create table calls (id int primary key, team int, code int, note varchar(40))");
        db.ok("create table bans (id int primary key, agent int)");
        let fill = |t: &str, n: usize, row: &dyn Fn(usize) -> String| {
            db.ok(&format!("insert into {t} values {}", (0..n).map(|i| format!("({})", row(i))).collect::<Vec<_>>().join(",")));
        };
        fill("agents", 300, &|i| format!("{i},{}", i % 3));
        fill("codes", 300, &|i| format!("{},'c{i}'", i * 1000));
        fill("calls", 10_000, &|i| format!("{i},{},{i},'a note of some length'", i % 3));
        fill("bans", 5, &|i| format!("{i},{}", i * 50));
        let Stmt::Select(sel) = Db::stmt("select count(*), sum(c.id) from agents a, codes k, calls c where c.team = a.team and c.code = k.code and not exists (select 1 from bans b where b.agent = a.id)") else { panic!() };
        HELD_ROWS.set(0);
        let r = select(&sel, &db.cat(), &Long(&db), &mut Ctx::new(NOW, 1), &db.s).unwrap();
        // (Of 10 calls: 100 agents each, less the banned.)
        assert_eq!(r.rows[0][0].as_i128(), Some(983));
        // 300 agents with 300 codes are 90,000; 10,000 calls with 100 agents
        // each are a million.
        let held = HELD_ROWS.get();
        assert!(held < 400_000, "{held}");
    }

    /// After each look in vain twice as many runs go by; one that finds an
    /// order has the next run look too, and no join waits for another.
    #[test]
    fn a_join_looked_at_in_vain_waits_longer_each_time() {
        let more = crate::funcs::Extra::default();
        let mut looks = Vec::new();
        for run in 0..40 {
            if more.look(1) {
                looks.push(run);
                more.looked(1, false);
            }
        }
        assert_eq!(looks, [0, 1, 3, 7, 15, 31]);
        assert!(more.look(2));
        while !more.look(1) {}
        more.looked(1, true);
        assert!(more.look(1) && more.look(1));
    }
}
