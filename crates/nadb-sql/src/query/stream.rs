//! A sink belongs to one outer SELECT. No call means that the normal,
//! buffered result is the answer. Once fields have been sent there can
//! be no fallback, even on an error.
use super::*;

pub trait Sink {
    /// An overlay can add entries that break a secondary key's row order.
    fn orders(&self, _table: u32, _index: u16) -> bool { true }
    fn fields(&mut self, result: &ResultSet) -> Result<(), String>;
    /// For one range of cheap expressions the sink may hold the first
    /// page until completion. Start streaming before scanning another.
    fn page_fields(&mut self, result: &ResultSet) -> Result<(), String> { self.fields(result) }
    fn more(&mut self) -> Result<(), String> { Ok(()) }
    fn row(&mut self, cells: Vec<Value>) -> Result<(), String>;
}

/// Only the client-facing statement gets a sink. Derived tables, subqueries
/// and views keep their intermediate results private.
pub fn select_to(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, sink: &mut dyn Sink) -> Result<ResultSet, String> {
    if sel.from.is_none() || sel.distinct || sel.calc || sel.lock.is_some() || !sel.joins.is_empty()
        || !sel.union.is_empty() || !sel.group_by.is_empty() || sel.having.is_some()
        || has_derived(sel) || uses_subquery(sel) || crate::views::named(sel, cat, s) || window::used(sel)?
    {
        return select_limited(sel, cat, rd, ctx, s);
    }
    let limited;
    let sel = if sel.limit.is_none() && s.select_limit.is_some() {
        limited = Select { limit: s.select_limit, ..sel.clone() };
        &limited
    } else {
        sel
    };
    super::select_to(sel, cat, rd, ctx, s, Some(sink))
}

fn convert(row: &mut [Value], cols: &[Column], exprs: &[Expr], sources: &Sources) {
    for ((v, c), e) in row.iter_mut().zip(cols).zip(exprs) {
        if c.table.is_empty() {
            if let Value::Json(t) = v {
                *v = Value::Text(std::mem::take(t));
            }
            if let Some(k @ Kind::Dec { .. }) = &c.kind {
                fit_scale(v, k, e);
            }
        }
        if c.kind.is_none() && or_text(e, sources) {
            as_text(v);
        }
    }
}

pub(super) fn walk(sink: &mut dyn Sink, sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx,
                   sources: &Sources, columns: Vec<Column>, exprs: &[Expr], filter: &[Expr],
                   ordered: Option<(Plan, bool, u64)>) -> Result<ResultSet, String> {
    let t = &sources[0].def;
    let mut any = None;
    let (index, ranges, back) = match ordered {
        Some((p, back, _)) => (p.index, p.ranges, back),
        None => match plan_worth(&sources[0], 0, filter, sources, &vec![None], rd, ctx) {
            Some(mut p) => {
                p.ranges.retain(|(lo, hi)| lo < hi);
                (p.index, merge_owned(p.ranges), false)
            }
            None => {
                any = anyof::plan(&sources[0], 0, filter, sources, &vec![None], rd, ctx).map(|a| a.find_for(&sources[0], rd, ctx)).transpose()?.flatten();
                (None, vec![(prefix(t.id, 0), prefix(t.id, 1))], false)
            }
        },
    };
    let (pick, tested) = Pick::new(0, filter.iter(), sources, ctx);
    let flags = columns.iter().map(|c| field_flags(c, cat)).collect();
    let meta = ResultSet { columns, flags, ..ResultSet::default() };
    let at: Vec<_> = exprs.iter().map(|e| cell_of(e, sources)).collect();
    let single = ranges.len() == 1 && any.is_none()
        && exprs.iter().chain(filter).all(light::light)
        && t.columns.iter().all(|c| c.generated.as_ref().is_none_or(|(e, stored)| *stored || light::light(e)));
    if single { sink.page_fields(&meta)?; } else { sink.fields(&meta)?; }
    let (mut skip, mut left) = (sel.offset, sel.limit.unwrap_or(u64::MAX));
    let mut row: Row = vec![None];
    let mut give = |sink: &mut dyn Sink, ctx: &mut Ctx, lent: &mut Vec<Value>, left: &mut u64| {
        lend_to(&mut row[0], lent);
        let mut look = || {
            for c in &filter[tested..] {
                if !truthy(&eval(c, &|q, n| lookup(sources, &row, q, n), ctx)?) {
                    return Ok(true);
                }
            }
            if skip > 0 {
                skip -= 1;
                return Ok(true);
            }
            let mut vals = crate::packet::row(exprs.iter().zip(&at).map(|(e, pos)| value_at(e, *pos, sources, &row, ctx)))?;
            convert(&mut vals, &meta.columns, exprs, sources);
            sink.row(vals)?;
            *left -= 1;
            Ok(*left != 0)
        };
        let go = look();
        take_back(&mut row[0], lent);
        go
    };
    if let Some(found) = any {
        if left > 0 {
            found.one_by_one(t, &pick, rd, &mut |_, vals| {
                ctx.more.go_on()?;
                give(sink, ctx, vals, &mut left)
            })?;
        }
        return Ok(meta);
    }
    let by = RowsBy::new(t, pick.need.as_deref(), rd);
    let pages = if index.is_none() { by.rd() } else { rd };
    for (mut lo, mut hi) in ranges {
        while lo < hi && left > 0 {
            ctx.more.go_on()?;
            let size = left.saturating_add(sel.offset).min(PAGE as u64) as usize;
            let (page, more) = pages.scan_page(&lo, &hi, size, back);
            if more && left > page.len() as u64 { sink.more()?; }
            // One secondary lookup at a time. Holding a page of large
            // primary values alongside the index can exceed the budget.
            for entry in &page {
                ctx.more.go_on()?;
                let go = visit_page(t, index, std::slice::from_ref(entry), &pick, by.rd(), &mut 0, &mut |_, vals| give(sink, ctx, vals, &mut left))?;
                if !go {
                    return Ok(meta);
                }
            }
            let Some((last, _)) = page.into_iter().last().filter(|_| more) else { break };
            // A filter or OFFSET may have left the LIMIT unsatisfied.
            sink.more()?;
            if back {
                hi = last;
            } else {
                lo = last;
                lo.push(0);
            }
        }
    }
    Ok(meta)
}
