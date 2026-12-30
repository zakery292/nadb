//! A constant next to a YEAR column is the year it would be stored as, as
//! in MySQL: `y = 5` finds 2005, `y > '0'` what comes after 2000. (Not one
//! of a list of numbers, and not a user variable.)

use super::{locate, walk, Sources};
use crate::ast::{Expr, Lit};
use crate::value::{year_of, Kind, Value};
use std::borrow::Cow;

fn is_year(e: &Expr, sources: &Sources) -> bool {
    let Expr::Col(q, n) = e else { return false };
    !n.starts_with('@') && locate(sources, q.as_deref(), n).is_some_and(|(s, c)| sources[s].def.columns[c].kind == Kind::Year)
}

/// The constant as a year; None: compared as it is.
pub(super) fn year(e: &Expr) -> Option<Expr> {
    let mut plain = true;
    walk(e, &mut |x| plain &= matches!(x, Expr::Lit(_) | Expr::Unary(..) | Expr::Binary(..)));
    if !plain {
        return None;
    }
    let v = crate::eval::eval(e, &|_, _| None, &mut Default::default()).ok()?;
    let y = match &v {
        Value::Null | Value::Json(_) => return None,
        Value::Bytes(b) if b.len() <= 8 => year_of(b.iter().fold(0, |n, x| n << 8 | i128::from(*x)), None)?,
        Value::Text(t) => {
            let n = crate::adjust::leading_number(t).0?;
            year_of(crate::value::parse_number(n)?.as_i128()?, Some(t))?
        }
        v => year_of(v.as_i128()?, None)?,
    };
    Some(Expr::Lit(Lit::Num(y.to_string())))
}

pub(super) fn as_years<'e>(e: &'e Expr, sources: &Sources) -> Cow<'e, Expr> {
    let mut any = false;
    walk(e, &mut |x| {
        any |= match x {
            Expr::Binary(o, a, b) => compares(o) && (is_year(a, sources) || is_year(b, sources)),
            Expr::In { e, .. } => year_probe(e, sources),
            Expr::Between { e, .. } => is_year(e, sources),
            _ => false,
        }
    });
    if !any {
        return Cow::Borrowed(e);
    }
    Cow::Owned(rewrite(e, sources))
}

fn year_probe(e: &Expr, sources: &Sources) -> bool {
    is_year(e, sources) || matches!(e, Expr::Func(n, _) if n == "year")
}

/// An invariant string list uses the displayed year. A row input or
/// an exact number forces the numeric comparison, including any
/// truncation of strings in a strict write.
fn string_member(e: &Expr, sources: &Sources) -> bool {
    let mut row = false;
    walk(e, &mut |v| row |= matches!(v, Expr::Col(..)));
    if row { return false; }
    match e {
        Expr::Lit(Lit::Null | Lit::Str(_)) => true,
        Expr::Lit(Lit::Num(n)) => crate::binfn::is_hex(e) || n.contains(['e', 'E']),
        Expr::Func(n, a) if n == "nullif" => a.first().is_some_and(|v| string_member(v, sources)),
        _ => super::strict::text(e, sources) || super::subkinds::is_text(e)
            || matches!(super::date_kind(e, sources), Some(Kind::Time { .. })),
    }
}

fn rewrite(e: &Expr, sources: &Sources) -> Expr {
    let on = |x: &Expr| rewrite(x, sources);
    let bx = |x: &Expr| Box::new(on(x));
    let put = |x: &Expr| year(x).unwrap_or_else(|| on(x));
    match e {
        Expr::Binary(o, a, b) if compares(o) && is_year(a, sources) => Expr::Binary(o.clone(), a.clone(), Box::new(put(b))),
        Expr::Binary(o, a, b) if compares(o) && is_year(b, sources) => Expr::Binary(o.clone(), Box::new(put(a)), b.clone()),
        Expr::Binary(o, a, b) => Expr::Binary(o.clone(), bx(a), bx(b)),
        Expr::Unary(o, a) => Expr::Unary(o, bx(a)),
        // A list made of strings compares the printed year, including
        // for YEAR(date). A single member still follows equality.
        Expr::In { e: x, list, not } => {
            if list.len() > 1 && year_probe(x, sources)
                && list.iter().any(|v| super::strict::text(v, sources))
                && list.iter().all(|v| string_member(v, sources)) {
                let text = |v| Expr::Cast { e: bx(v), ty: "char".into() };
                let probe = if is_year(x, sources) {
                    Expr::Func("lpad".into(), vec![on(x), Expr::Lit(Lit::Num("4".into())), Expr::Lit(Lit::Str("0".into()))])
                } else { text(x) };
                return Expr::In { e: Box::new(probe), list: list.iter().map(text).collect(), not: *not };
            }
            let each = is_year(x, sources) && list.len() == 1;
            Expr::In { e: bx(x), list: list.iter().map(|x| if each { put(x) } else { on(x) }).collect(), not: *not }
        }
        Expr::Between { e: x, lo, hi, not } => {
            let end = |b: &Expr| Box::new(if is_year(x, sources) { put(b) } else { on(b) });
            Expr::Between { e: bx(x), lo: end(lo), hi: end(hi), not: *not }
        }
        Expr::Like { e, pat, not } => Expr::Like { e: bx(e), pat: bx(pat), not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: bx(e), what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| bx(o)),
            arms: arms.iter().map(|(w, v)| (on(w), on(v))).collect(),
            otherwise: otherwise.as_ref().map(|v| bx(v)),
        },
        Expr::Cast { e, ty } => Expr::Cast { e: bx(e), ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: bx(e), path: path.clone(), unquote: *unquote },
        Expr::Func(n, a) => Expr::Func(n.clone(), a.iter().map(on).collect()),
        other => other.clone(),
    }
}

fn compares(op: &str) -> bool {
    matches!(op, "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=")
}
