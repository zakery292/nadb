//! Which SELECTs may be run a first time for nothing: they change nothing,
//! say the same in a second run with the same clock, and what they work out
//! for a row takes little time and memory for the row's size.
use super::*;

/// Functions of that kind. Not here: what waits, locks, draws a number or
/// sets something (SLEEP, GET_LOCK, RAND, LAST_INSERT_ID(x)), what makes much
/// out of little (REPEAT, REPLACE, RPAD), what computes long (SHA2, REGEXP)
/// and what takes a JSON text apart.
#[rustfmt::skip]
const LIGHT: &[&str] = &[
    "count", "sum", "avg", "min", "max", "group_concat",
    "coalesce", "ifnull", "nullif", "if", "isnull", "greatest", "least",
    "abs", "ceil", "ceiling", "floor", "round", "truncate", "mod", "sign",
    "length", "octet_length", "char_length", "character_length", "lower", "lcase", "upper", "ucase", "trim", "ltrim", "rtrim",
    "left", "right", "substring", "substr", "mid", "concat", "concat_ws",
    "now", "curdate", "current_date", "current_timestamp", "utc_timestamp", "unix_timestamp", "from_unixtime",
    "date", "time", "year", "quarter", "month", "week", "day", "dayofmonth", "dayofweek", "weekday", "hour", "minute", "second",
    "date_add", "date_sub", "adddate", "subdate", "datediff", "timestampdiff", "last_day", "date_format", "time_format", crate::parser::INTERVAL,
];

pub(super) fn light(e: &Expr) -> bool {
    match e {
        Expr::Lit(_) | Expr::Star | Expr::Keyword(..) => true,
        // (Not a variable.)
        Expr::Col(_, n) => !n.starts_with('@'),
        Expr::Unary(_, a) | Expr::Is { e: a, .. } => light(a),
        Expr::Cast { e: a, ty } => light(a) && !ty.to_ascii_lowercase().contains("json"),
        Expr::Binary(_, a, b) => light(a) && light(b),
        Expr::Func(n, args) => LIGHT.contains(&n.as_str()) && args.iter().all(light),
        Expr::In { e, list, .. } => light(e) && list.iter().all(light),
        Expr::Between { e, lo, hi, .. } => light(e) && light(lo) && light(hi),
        Expr::Like { e, pat, .. } => light(e) && matches!(**pat, Expr::Lit(_)),
        Expr::Case { operand, arms, otherwise } => operand.iter().chain(otherwise).all(|e| light(e)) && arms.iter().all(|(a, b)| light(a) && light(b)),
        Expr::Json { .. } | Expr::Subquery(_) | Expr::Exists(_) => false,
    }
}

/// One SELECT over stored tables, joined or not, of nothing but light
/// expressions. (Not over views, subqueries, information_schema or tables
/// with row security: more may be behind them than it says.)
pub fn is_light(sel: &Select, cat: &Catalog, s: &Session) -> bool {
    let Some(from) = &sel.from else { return false };
    let items = sel.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
    let mut all = items.chain(&sel.filter).chain(&sel.group_by).chain(&sel.having).chain(sel.order_by.iter().map(|(e, _)| e)).chain(sel.joins.iter().flat_map(|j| j.ons()));
    sel.union.is_empty() && sel.lock.is_none() && !has_derived(sel) && all.all(light)
        && !crate::views::named(sel, cat, s)
        // (An error for a table with row security for this session.)
        && resolve_sources(from, &sel.joins, cat, s).is_ok_and(|t| {
            t.iter().all(|t| !crate::infoschema::is_info_schema(&t.db) && t.def.columns.iter().all(|c| c.generated.as_ref().is_none_or(|(e, stored)| *stored || light(e))))
        })
}

/// Is it clear, before a row is read, that such a SELECT reads more than
/// `most` rows? `rows`: how many are in a range of keys at least. No, if it may
/// end early (a LIMIT) or has a way that is not looked at here (an OR, the
/// ends of an index for MIN and MAX).
pub fn is_long(sel: &Select, cat: &Catalog, rd: &dyn Reader, s: &Session, most: usize, rows: &dyn Fn(&[u8], &[u8]) -> usize) -> bool {
    let Some(sources) = sel.from.as_ref().and_then(|from| resolve_sources(from, &sel.joins, cat, s).ok()) else { return false };
    let mut conds = Vec::new();
    for f in sel.filter.iter().chain(sel.joins.iter().flat_map(|j| j.ons())) {
        let Ok(f) = typed(&with_session(f, s), &sources, true) else { return false };
        conjuncts(&f, &mut conds);
    }
    let mut ctx = Ctx::looking(modes_for(&sources));
    let bound = vec![None; sources.len()];
    let items = || sel.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
    let grouped = !sel.group_by.is_empty() || items().chain(&sel.having).chain(sel.order_by.iter().map(|(e, _)| e)).any(has_agg);
    let mut counts = false;
    items().for_each(|e| walk(e, &mut |x| counts |= is_agg(x) && !matches!(x, Expr::Func(n, _) if n == "min" || n == "max")));
    let ends = grouped && !counts && sel.filter.is_none();
    let short = sel.limit.or(s.select_limit).is_some_and(|n| n.saturating_add(sel.offset) <= most as u64);
    let early = short && !grouped && !sel.distinct && (sel.order_by.is_empty() || {
        // (A place or a title: it may be a column with a key.)
        let order: Option<Vec<_>> = sel.order_by.iter().map(|(e, d)| if let Expr::Col(q, n) = e { locate(&sources, q.as_deref(), n).map(|(t, c)| (t, (c, *d))) } else { None }).collect();
        order.is_none_or(|o| o.iter().all(|(t, _)| *t == 0) && {
            let usual = plan_for_cost(&sources[0], 0, &conds, &sources, &bound, rd, &mut ctx);
            let (by_col, order) = (super::conditions(0, &conds, &sources, &bound, &mut ctx), o.into_iter().map(|x| x.1).collect::<Vec<_>>());
            ordered_plan(&sources[0].def, &by_col, &order, !conds.is_empty(), most as u64, usual.as_ref(), rd, &sources[0].hints[1]).is_some()
        })
    });
    if early || ends || conds.iter().any(|e| matches!(e, Expr::Binary(op, ..) if op == "or")) {
        return false;
    }
    // (A join may begin at any of its tables.)
    sources.iter().enumerate().all(|(i, src)| {
        let whole = prefix(src.def.id, 0);
        // (What another table's row must say is not known yet.)
        let own: Vec<Expr> = conds.iter().filter(|e| refs(e, &sources).is_some_and(|r| r.iter().all(|&t| t == i))).cloned().collect();
        let plan = plan_worth(src, i, &own, &sources, &bound, rd, &mut ctx);
        // (An entry of an index leads to a row elsewhere: `plan_worth`.)
        let each = if plan.as_ref().is_some_and(|p| p.index.is_some()) { 5 } else { 1 };
        let ranges = plan.map_or_else(|| vec![(whole.clone(), prefix_end(&whole))], |p| merge_ranges(&p.ranges));
        let mut n = 0;
        ranges.iter().any(|(a, b)| {
            n += rows(a, b).max(1) * each;
            n > most
        })
    })
}
