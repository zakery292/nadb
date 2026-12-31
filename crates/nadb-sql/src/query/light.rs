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

fn light(e: &Expr) -> bool {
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
        && matches!(policy::planning(cat, s), std::borrow::Cow::Borrowed(_))
        && resolve_sources(from, &sel.joins, cat, s).is_ok_and(|t| {
            t.iter().all(|t| !crate::infoschema::is_info_schema(&t.db) && t.def.columns.iter().all(|c| c.generated.as_ref().is_none_or(|(e, stored)| *stored || light(e))))
        })
}
