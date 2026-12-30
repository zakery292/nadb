//! One of several values (IF, CASE, COALESCE, IFNULL) is of one type in
//! MySQL, whichever value a row gives: a text and a number make a text, a DATE
//! and a TIME a DATETIME. Here each value is made one of that type, so that
//! 0 = 'x' is not true in the rows where IF(g = 1, 'x', 0) gives the number,
//! and that it is sorted, grouped and joined as MySQL does.

use super::{about, date_kind, is_json, is_text, locate, num_kind, walk, Sources};
use crate::ast::{Expr, Lit};
use crate::commontype::children;
use crate::value::Kind;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Of {
    Null,
    Number,
    /// Bits: bytes in a text, a number among numbers.
    Bits(u8),
    Year,
    Date,
    DateTime(u8),
    Time(u8),
    Json,
    Text,
    /// Not known here: such a value stays as it is.
    Unknown,
}

/// BIT supplies its packed bytes to a string function.
pub(super) fn string_arg(x: &Expr, sources: &Sources) -> Expr {
    let k = of(x, sources);
    if matches!(k, Of::Bits(_)) { made(x.clone(), k, Of::Text) } else { x.clone() }
}

/// A DATE and a BIT column have a binary string result. one_type
/// supplies the day as text and the BIT as packed bytes on every row,
/// including rows following a different arm. Sort keys are checked separately.
pub(super) fn unstable_comparison(e: &Expr, sources: &Sources) -> bool {
    unstable_case(e, sources, false)
}

fn unstable_case(e: &Expr, sources: &Sources, ordering: bool) -> bool {
    let Expr::Case { arms, otherwise, .. } = about::column(e) else { return false };
    let (mut bits, mut moment) = (false, false);
    for v in arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()) {
        if matches!(of(v, sources), Of::Bits(_)) {
            bits = true;
        } else if matches!(v, Expr::Cast { e, .. } if matches!(**e, Expr::Lit(_))) {
            let Some(kind) = date_kind(v, sources) else { return false };
            moment |= ordering || !matches!(kind, Kind::Date);
        } else {
            return false;
        }
    }
    bits && moment
}

/// Sorting these mixed keys can give different ranks to equal constants
/// when the same rows arrive in a different order. Keep projection and
/// comparison separate from sort keys, including those inside windows.
pub(super) fn unstable_order(e: &Expr, sources: &Sources) -> bool {
    let day = |v: &Expr| matches!(v, Expr::Cast { e, .. } if matches!(**e, Expr::Lit(_)))
        && matches!(of(v, sources), Of::Date | Of::DateTime(_));
    let bits = |v: &Expr| matches!(of(v, sources), Of::Bits(_));
    match about::column(e) {
        Expr::Func(f, a) if f == "if" && a.len() == 3 => {
            day(&a[1]) && bits(&a[2]) || bits(&a[1]) && day(&a[2])
        }
        Expr::Case { operand: None, arms, otherwise: Some(last) } if arms.first().is_some_and(|(_, v)| day(v))
            && bits(last) && arms.iter().all(|(_, v)| matches!(of(v, sources), Of::Date | Of::DateTime(_))) => true,
        // Simple CASE compares the common string result on every row.
        // The separate IF guard above still applies to a date and BIT.
        Expr::Case { operand: Some(_), arms, otherwise: None } if arms.len() == 2 => false,
        _ => unstable_case(e, sources, true),
    }
}

/// Under the default collation MySQL 8.0 can put equal TIME
/// constants on opposite sides of a decimal after the first match.
pub(super) fn unstable_clock_order(e: &Expr, sources: &Sources) -> bool {
    let Expr::Case { operand: Some(_), arms, otherwise } = about::column(e) else { return false };
    let (mut clock, mut decimal) = (false, false);
    for v in arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()) {
        match v {
            Expr::Lit(Lit::Num(n)) if n.contains('.') && !n.contains(['e', 'E']) => decimal = true,
            Expr::Cast { e, .. } if matches!(**e, Expr::Lit(_)) && matches!(of(v, sources), Of::Time(_)) => clock = true,
            _ => return false,
        }
    }
    clock && decimal
}

pub(crate) fn is_year(e: &Expr, sources: &Sources) -> bool {
    of(e, sources) == Of::Year
}

fn of(e: &Expr, sources: &Sources) -> Of {
    let e = about::column(e);
    if let Some(values) = values(e) {
        return whole(&values, sources);
    }
    if let Expr::Col(q, n) = e {
        if let Some((s, c)) = locate(sources, q.as_deref(), n).filter(|_| !n.starts_with('@')) {
            match sources[s].def.columns[c].kind {
                Kind::Bit { bits } => return Of::Bits(bits),
                Kind::Year => return Of::Year,
                _ => {}
            }
        }
    }
    match (e, date_kind(e, sources)) {
        (Expr::Lit(Lit::Null), _) => Of::Null,
        (_, Some(Kind::Date)) => Of::Date,
        (_, Some(Kind::DateTime { fsp })) => Of::DateTime(fsp),
        (_, Some(Kind::Time { fsp })) => Of::Time(fsp),
        _ if is_json(e, sources) => Of::Json,
        // A date mixed with a document returns text. A neighbouring
        // COALESCE must acquire its text type even when no collation
        // marker was necessary on the connection.
        (Expr::Func(n, a), _) if n == "greatest" && a.iter().any(|x| is_json(x, sources))
            && a.iter().any(|x| matches!(date_kind(x, sources), Some(Kind::Date | Kind::DateTime { .. }))) => Of::Text,
        _ if crate::binfn::is_hex(e) => Of::Unknown,
        // (A text of a row further out.)
        (Expr::Func(n, a), _) if n == crate::eval::OF_COLLATION || n == crate::eval::OF_MEMBERS => if a.len() == 2 { of(&a[0], sources) } else { Of::Text },
        (Expr::Cast { ty, .. }, _) if ty.starts_with("char") => Of::Text,
        _ if num_kind(e, sources).is_some() => Of::Number,
        _ if is_text(e, sources) => Of::Text,
        _ => Of::Unknown,
    }
}

/// The values that `e` is one of.
fn values(e: &Expr) -> Option<Vec<&Expr>> {
    match e {
        Expr::Func(n, a) if matches!(n.as_str(), "coalesce" | "ifnull") => Some(a.iter().collect()),
        Expr::Func(n, a) if n == "if" && a.len() == 3 => Some(a[1..].iter().collect()),
        Expr::Case { arms, otherwise, .. } => Some(arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).collect()),
        _ => None,
    }
}

/// A simple CASE can ask these values for their native representation
/// (including a TIME's digits) instead of their displayed text.
fn native_when(e: &Expr, sources: &Sources) -> bool {
    values(e).is_some_and(|xs| xs.iter().any(|v| matches!(of(v, sources), Of::Year | Of::Json | Of::Time(_) | Of::Bits(_))))
}

/// A mixed result whose numeric branches were widened to text.
pub(crate) fn number_as_text(e: &Expr, sources: &Sources) -> bool {
    values(e).is_some_and(|xs| whole(&xs, sources) == Of::Text && xs.iter().any(|x| of(x, sources) == Of::Number))
        && !native_when(e, sources)
}

pub(super) fn nullif_of_year(e: &Expr, sources: &Sources) -> bool {
    matches!(e, Expr::Func(n, a) if n == "nullif" && a.first().is_some_and(|x| is_year(x, sources)))
}

/// NULLIF(y, 0) of a YEAR is a number by itself, and a text as one of several
/// values: IFNULL(NULLIF(y, 0), 7) is one, as MySQL.
pub(super) fn text_of_year(e: &Expr, sources: &Sources) -> bool {
    values(e).is_some_and(|v| v.iter().any(|x| nullif_of_year(x, sources) || text_of_year(x, sources)))
}

/// The type of all together.
fn whole(values: &[&Expr], sources: &Sources) -> Of {
    let mut all = values.iter().map(|x| if nullif_of_year(x, sources) { Of::Text } else { of(x, sources) }).filter(|k| *k != Of::Null);
    let Some(first) = all.next() else { return Of::Null };
    let digits = |k: Of| if let Of::DateTime(n) | Of::Time(n) = k { n } else { 0 };
    let number = |k: Of| matches!(k, Of::Number | Of::Bits(_) | Of::Year);
    all.fold(first, |a, b| match (a, b) {
        (a, b) if a == b => a,
        (Of::Text, _) | (_, Of::Text) => Of::Text,
        (Of::Unknown, _) | (_, Of::Unknown) => Of::Unknown,
        (Of::Bits(a), Of::Bits(b)) => Of::Bits(a.max(b)),
        (a, b) if number(a) && number(b) => Of::Number,
        (Of::Time(a), Of::Time(b)) => Of::Time(a.max(b)),
        (Of::Date | Of::DateTime(_) | Of::Time(_), Of::Date | Of::DateTime(_) | Of::Time(_)) => Of::DateTime(digits(a).max(digits(b))),
        _ => Of::Text,
    })
}

/// `x`, a value of type `is`, as one of type `to`.
fn made(x: Expr, is: Of, to: Of) -> Expr {
    let cast = |x: Expr, ty: String| Expr::Cast { e: Box::new(x), ty };
    let num = |n: u32| Expr::Lit(Lit::Num(n.to_string()));
    let zeros = |x: Expr, n: u32| Expr::Func("lpad".into(), vec![x, num(n), Expr::Lit(Lit::Str("0".into()))]);
    match (is, to) {
        (Of::Null | Of::Unknown | Of::Text, _) => x,
        (Of::Bits(n), Of::Text) => Expr::Func("unhex".into(), vec![zeros(Expr::Func("hex".into(), vec![x]), u32::from(n).div_ceil(8) * 2)]),
        // json_in converts JSON to its text and preserves its collation.
        (Of::Json, Of::Text) => x,
        (Of::Year, Of::Text) => zeros(x, 4),
        (_, Of::Text) => cast(x, "char".into()),
        // (Of today, as MySQL.)
        (Of::Time(_), Of::DateTime(n)) => cast(Expr::Func(crate::dates::TIME_TODAY.into(), vec![x]), format!("datetime({})", n)),
        (Of::Date, Of::DateTime(n)) => Expr::Func(crate::dates::MIDNIGHT.into(), vec![x, num(n.into())]),
        _ => x,
    }
}

/// (what the text or DATETIME of all is, the value itself): a value of IF or
/// CASE that has two forms. Only until as_members has chosen one of them.
pub(crate) const BOTH: &str = "one of both";

/// The value itself as a number, which is what IF and CASE give where a
/// number is wanted: IF(g = 1, d, 'x') + 0 is 20240506.
pub(super) fn by_itself(e: &Expr, on: &dyn Fn(&Expr) -> Expr) -> Option<Expr> {
    match e {
        Expr::Func(n, a) if n == BOTH => Some(Expr::Binary("+".into(), Box::new(on(&a[1])), Box::new(Expr::Lit(Lit::Num("0".into()))))),
        _ => None,
    }
}

/// `e` with the first form of what is left.
pub(super) fn settled(e: &Expr) -> Expr {
    match e {
        Expr::Func(n, a) if n == BOTH => settled(&a[0]),
        e => children(e, &settled),
    }
}

/// Is there an IF, CASE, COALESCE, IFNULL or NULLIF in it?
pub(super) fn any(e: &Expr) -> bool {
    let mut any = false;
    walk(e, &mut |x| any |= values(x).is_some() || matches!(x, Expr::Func(n, _) if n == "nullif"));
    any
}

/// NULL, of a column of this kind in a row further out.
pub(super) fn null_of(k: &Kind) -> Option<Expr> {
    let ty = match k {
        Kind::Text { mode, .. } => return Some(Expr::Func(crate::eval::OF_COLLATION.into(), vec![Expr::Lit(Lit::Null), Expr::Lit(Lit::Str(mode.collation().into())), Expr::Lit(Lit::Bool(true))])),
        Kind::Int { .. } => "signed".into(),
        Kind::Dec { scale, .. } => format!("decimal(65,{})", scale),
        Kind::Float { .. } => "double".into(),
        Kind::Date => "date".into(),
        Kind::DateTime { fsp } => format!("datetime({})", fsp),
        Kind::Time { fsp } => format!("time({})", fsp),
        _ => return None,
    };
    Some(Expr::Cast { e: Box::new(Expr::Lit(Lit::Null)), ty })
}

/// `e` with each value of an IF, CASE, COALESCE or IFNULL of the type of all.
pub(super) fn one_type<'e>(e: &'e Expr, sources: &Sources) -> std::borrow::Cow<'e, Expr> {
    if any(e) { std::borrow::Cow::Owned(rewrite(e, sources)) } else { std::borrow::Cow::Borrowed(e) }
}

fn clock_constant(e: &Expr) -> bool {
    match e {
        Expr::Lit(Lit::Num(_) | Lit::Str(_)) => true,
        Expr::Unary(op, x) if *op == "-" => clock_constant(x),
        Expr::Func(n, a) if n == "concat" && super::STRICT_WRITE.get() => a.iter().all(clock_constant),
        Expr::Func(n, a) if matches!(n.as_str(), "if" | "ifnull" | "coalesce") => a.iter().all(clock_constant),
        _ => false,
    }
}

/// NULLIF of a date literal and a TIME field takes the precision
/// of the field for both its comparison and its result column.
pub(super) fn literal_clock(a: &[Expr], sources: &Sources) -> Option<(String, u8)> {
    let [Expr::Cast { e, ty }, y] = a else { return None };
    let Expr::Lit(Lit::Str(s)) = &**e else { return None };
    if ty.starts_with("time") || !matches!(date_kind(&a[0], sources), Some(Kind::Date | Kind::DateTime { .. })) {
        return None;
    }
    if !matches!(y, Expr::Col(..)) && !matches!(y, Expr::Func(f, _) if f == crate::eval::AS_COLUMN)
        && !matches!(y, Expr::Cast { e, .. } if matches!(**e, Expr::Lit(Lit::Null))) {
        return None;
    }
    let Of::Time(fsp) = of(y, sources) else { return None };
    Some((crate::dates::clock_of_day(s, fsp)?, fsp))
}

fn rewrite(e: &Expr, sources: &Sources) -> Expr {
    let on = |x: &Expr| rewrite(x, sources);
    // (NULLIF compares as = does, a TIME with 5 or with TIME'0:0:5.000'.)
    if let Expr::Func(n, a) = e {
        if n == "nullif" && a.len() == 2 && matches!(of(&a[0], sources), Of::Date | Of::DateTime(_) | Of::Time(_)) {
            let (x, y) = (on(&a[0]), on(&a[1]));
            if let Some((t, fsp)) = literal_clock(a, sources) {
                let clock = Expr::Cast { e: Box::new(Expr::Lit(Lit::Str(t))), ty: format!("time({fsp})") };
                let same = Expr::Binary("=".into(), Box::new(clock.clone()), Box::new(y));
                return Expr::Func("if".into(), vec![same, Expr::Lit(Lit::Null), clock]);
            }
            if let Expr::Cast { e, ty } = &x {
                let column = matches!(y, Expr::Col(..)) || matches!(&y, Expr::Func(f, _) if f == crate::eval::AS_COLUMN)
                    || matches!(&y, Expr::Cast { e, .. } if matches!(**e, Expr::Lit(Lit::Null)));
                // Alongside an integer field a constant DATE is cached
                // as its digits. A non-match returns that cached value.
                if ty == "date" && matches!(**e, Expr::Lit(Lit::Str(_))) && matches!(&y, Expr::Col(q, n)
                    if matches!(super::kind_of(sources, q.as_deref(), n), Some(Kind::Int { .. }))) {
                    let digits = Expr::Func(crate::dates::TIME_NUM.into(), vec![x.clone()]);
                    return Expr::Func(n.clone(), vec![digits, y]);
                }
                // Against a YEAR column a literal day is cached as
                // its year. NULLIF returns those bytes on a non-match.
                if column && ty == "date" && is_year(&a[1], sources) {
                    if let Expr::Lit(Lit::Str(t)) = &**e {
                        if let Some(year) = t.get(..4).filter(|_| t.as_bytes().get(4) == Some(&b'-')) {
                            let same = Expr::Binary("=".into(), Box::new(x.clone()), Box::new(y));
                            let bytes = Expr::Cast { e: Box::new(Expr::Lit(Lit::Str(year.into()))), ty: "binary".into() };
                            return Expr::Func("if".into(), vec![same, Expr::Lit(Lit::Null), bytes]);
                        }
                    }
                }
            }
            // A TIME column asks for a constant in the column's format.
            // Invalid constants warn even if the NULLIF result is only
            // tested for NULL. Bound TIME values already carry a cast.
            let y = match (&x, of(&a[0], sources)) {
                (Expr::Col(_, name), Of::Time(fsp)) if clock_constant(&y) => Expr::Func(
                    crate::eval::READ_AS_CLOCK.into(),
                    vec![y, Expr::Lit(Lit::Num(fsp.to_string())), Expr::Lit(Lit::Str(name.clone()))],
                ),
                _ => y,
            };
            let same = Expr::Binary("=".into(), Box::new(x.clone()), Box::new(y));
            let either = |x: Expr, y: Expr| Expr::Func("if".into(), vec![same.clone(), x, y]);
            let text = Expr::Func(n.clone(), vec![x.clone(), either(x.clone(), Expr::Lit(Lit::Null))]);
            // (As a number it is that of the date, a DOUBLE.)
            let number = Expr::Cast { e: Box::new(either(Expr::Lit(Lit::Null), x)), ty: "double".into() };
            return Expr::Func(BOTH.into(), vec![text, number]);
        }
    }
    if let (true, Expr::Func(n, a)) = (nullif_of_year(e, sources), e) {
        let x = on(&a[0]);
        let rhs = match of(&a[1], sources) {
            Of::Date | Of::DateTime(_) => Expr::Func("year".into(), vec![on(&a[1])]),
            _ => on(&a[1]),
        };
        let same = Expr::Binary("=".into(), Box::new(x.clone()), Box::new(rhs));
        return Expr::Func(n.clone(), vec![x.clone(), Expr::Func("if".into(), vec![same, x, Expr::Lit(Lit::Null)])]);
    }
    // BETWEEN chooses its type across all three operands. IN and
    // simple CASE can use a different type for each comparison, e.g.
    // numbers and JSON. Do not stringify their numeric branches here.
    let native = |x: &Expr| if values(x).is_some() { children(x, &on) } else { on(x) };
    let has = |x: &Expr, test: fn(Of) -> bool| values(x).is_some_and(|xs| xs.iter().any(|v| test(of(v, sources))));
    let bits = |x: &Expr| has(x, |k| matches!(k, Of::Bits(_)));
    if let Expr::Binary(op, a, b) = e {
        let year_or_json = |x: &Expr| is_json(x, sources) || is_year(x, sources) || has(x, |k| k == Of::Year);
        if matches!(op.as_str(), "=" | "<=>" | "!=" | "<>" | ">" | "<" | "<=" | ">=") && (year_or_json(a) || year_or_json(b)) {
            // Beside a YEAR, widen a mixed clock and day to DATETIME
            // before reading its digits.
            let value = |x: &Expr| if matches!(x, Expr::Func(n, _) if n == "coalesce") && matches!(of(x, sources), Of::DateTime(_)) && has(x, |k| matches!(k, Of::Time(_))) {
                on(x)
            } else { native(x) };
            return Expr::Binary(op.clone(), Box::new(value(a)), Box::new(value(b)));
        }
    }
    if let Expr::Between { e, lo, hi, not } = e {
        if ![e, lo, hi].iter().all(|x| of(x, sources) == Of::Text && !bits(x)) {
            return Expr::Between { e: Box::new(native(e)), lo: Box::new(native(lo)), hi: Box::new(native(hi)), not: *not };
        }
    }
    if let Expr::In { e, list, not } = e {
        let several = |x: &Expr| {
            matches!(of(x, sources), Of::Json | Of::Year | Of::Time(_))
                || has(x, |k| matches!(k, Of::Year | Of::Time(_) | Of::Bits(_) | Of::Json))
        };
        // A numeric branch used as a date bound must keep its native
        // conversion (a bad number gives the zero date, a bad text NULL).
        let day = matches!(of(e, sources), Of::Date | Of::DateTime(_));
        let json = list.iter().any(|x| is_json(x, sources));
        if day && list.iter().any(|x| super::is_member(x, sources)) || std::iter::once(e.as_ref()).chain(list).any(several) {
            // Compare the digits of a temporal item, or the bits of
            // a binary one, before converting it for display.
            let item = |x: &Expr| if day && super::is_member(x, sources) || json && has(x, |k| matches!(k, Of::Date | Of::DateTime(_))) || matches!(of(x, sources), Of::DateTime(_)) || bits(x) { native(x) } else { on(x) };
            return Expr::In { e: Box::new(native(e)), list: list.iter().map(item).collect(), not: *not };
        }
    }
    // A simple CASE with a JSON comparison needs the selected value in
    // its native type for conversion to JSON (7 differs from "7").
    if let Expr::Case { operand: Some(x), arms, otherwise } = e {
        let by_kind = |k| matches!(k, Of::Year | Of::Json | Of::Time(_) | Of::Bits(_));
        if values(x).is_some() && arms.iter().any(|(w, _)| {
            let k = of(w, sources);
            by_kind(k) || k == Of::Number && native_when(x, sources)
        }) {
            return Expr::Case {
                operand: Some(Box::new(children(x, &on))),
                arms: arms.iter().map(|(w, v)| (on(w), on(v))).collect(),
                otherwise: otherwise.as_ref().map(|v| Box::new(on(v))),
            };
        }
    }
    let Some(all) = values(e) else { return children(e, &on) };
    let to = whole(&all, sources);
    let asks = !matches!(e, Expr::Func(n, _) if n != "if");
    let has_json = all.iter().any(|x| is_json(x, sources));
    let binary = to == Of::Text && all.iter().any(|x| matches!(of(x, sources), Of::Bits(_)));
    let has_time = all.iter().any(|x| matches!(of(x, sources), Of::Time(_)));
    let one = |x: &Expr| {
        let (x, is) = (on(x), if nullif_of_year(x, sources) { Of::Year } else { of(x, sources) });
        // Dates already read as text. Keep the date visible to the
        // function asking for it (HOUR, BIT_OR, CHAR, ...). dates_in
        // widens a DATE beside a DATETIME after choosing how to read it.
        if asks && matches!(is, Of::Date | Of::DateTime(_) | Of::Time(_))
            && (to == Of::Text || !has_time && matches!(to, Of::DateTime(_))) {
            return x;
        }
        if has_json && is == Of::Year { return x; }
        let all = made(x.clone(), is, to);
        let all = if binary && !matches!(is, Of::Bits(_) | Of::Null) { Expr::Cast { e: Box::new(all), ty: "binary".into() } } else { all };
        if asks && is != Of::Number && all != x { Expr::Func(BOTH.into(), vec![all, x]) } else { all }
    };
    match e {
        Expr::Func(n, a) => Expr::Func(n.clone(), a.iter().enumerate().map(|(i, x)| if n == "if" && i == 0 { on(x) } else { one(x) }).collect()),
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| Box::new(on(o))),
            arms: arms.iter().map(|(w, v)| (on(w), one(v))).collect(),
            otherwise: otherwise.as_ref().map(|v| Box::new(one(v))),
        },
        e => e.clone(),
    }
}

/// The result type used for mixed temporal members of a UNION.
pub(super) fn moment(e: &Expr, sources: &Sources) -> Option<Kind> {
    let all = values(e)?;
    if let Of::DateTime(fsp) = whole(&all, sources) { Some(Kind::DateTime { fsp }) } else { None }
}
