//! One type for several values, as MySQL has it before a row is read: what
//! COALESCE, IF and CASE give (a DOUBLE among them makes all DOUBLE), the
//! digits ROUND keeps, and the column of a UNION, by its members' types also
//! where a member has no row. Also what JSON is as a condition, and the
//! digits PI() is shown with.

use crate::ast::{Expr, Lit};
use crate::eval::SCALE;
use crate::query::{date_kind, is_json, num_kind, Sources};
use crate::value::{Kind, Value};

const DOUBLE: Kind = Kind::Float { single: false, unsigned: false };

/// `e` with values of mixed number types made one type.
pub(crate) fn as_numbers(e: Expr, sources: &Sources) -> Expr {
    let mut any = false;
    crate::query::walk(&e, &mut |x| any |= matches!(x, Expr::Case { .. }) || matches!(x, Expr::Cast { e, .. } if is_double_cast(e)) || matches!(x, Expr::Func(n, _) if one_of(n) || matches!(n.as_str(), "round" | "truncate" | "pi" | "floor" | "ceil" | "ceiling")));
    if !any {
        return e;
    }
    let e = &e;
    // A quotient that IF or CASE gives has the digits of its own type (it is
    // worked out with more).
    let decimal = matches!(num_kind(e, sources), Some(Kind::Dec { .. }));
    let own = |x: &Expr| match (x, num_kind(x, sources)) {
        (Expr::Binary(o, ..), Some(Kind::Dec { scale, .. })) if decimal && o == "/" => with_scale(x.clone(), scale),
        _ => x.clone(),
    };
    match e {
        Expr::Func(n, a) if n == "if" && a.len() == 3 => numbers_in(&Expr::Func(n.clone(), vec![a[0].clone(), own(&a[1]), own(&a[2])]), sources),
        Expr::Case { operand, arms, otherwise } => numbers_in(&Expr::Case { operand: operand.clone(), arms: arms.iter().map(|(w, v)| (w.clone(), own(v))).collect(), otherwise: otherwise.as_ref().map(|v| Box::new(own(v))) }, sources),
        _ => numbers_in(e, sources),
    }
}

fn is_double_cast(e: &Expr) -> bool {
    matches!(e, Expr::Cast { ty, .. } if matches!(crate::eval::cast_kind(ty), Some(Kind::Float { .. })))
}

fn one_of(name: &str) -> bool {
    matches!(name, "coalesce" | "ifnull" | "if" | "greatest" | "least")
}

/// A COALESCE, IFNULL, GREATEST or LEAST without the digits of its type
/// (SCALE) put round it: the value it takes.
fn taken(x: Expr) -> Expr {
    match x {
        Expr::Func(f, mut v) if f == SCALE && v.len() == 2 && matches!(&v[0], Expr::Func(n, _) if one_of(n) && n != "if") => v.swap_remove(0),
        other => other,
    }
}

fn numbers_in(e: &Expr, sources: &Sources) -> Expr {
    let on = |x: &Expr| numbers_in(x, sources);
    let bx = |x: &Expr| Box::new(on(x));
    // One of several of which another is a DOUBLE.
    let double = |whole: bool, x: &Expr| if whole && !matches!(x, Expr::Lit(Lit::Null)) && num_kind(x, sources) != Some(DOUBLE) { Expr::Cast { e: bx(x), ty: "double".into() } } else { on(x) };
    let number = |x: &Expr| date_kind(x, sources).is_none() && num_kind(x, sources).is_some();
    let shown = |x: &Expr| shown_digits(x, sources).filter(|_| !matches!(x, Expr::Col(..))).map_or_else(|| on(x), |d| Expr::Func("round".into(), vec![on(x), Expr::Lit(Lit::Num(d.to_string()))]));
    match e {
        Expr::Cast { e, ty } if ty.starts_with("char") => Expr::Cast { e: Box::new(shown(e)), ty: ty.clone() },
        // A COALESCE, IFNULL, GREATEST or LEAST worked with (an operand,
        // what SUM or AVG adds) is the value it takes, all its digits: its
        // type's are only for showing it. MySQL divides
        // CAST(100 AS DECIMAL(12,5)) / COALESCE(i, k) with i's (none), and
        // cuts at 9 digits (6.666666666), where k's 4 give 18 (and ...667);
        // SUM(COALESCE(k / 3, 1)) of four 1s is 1.33333333, not ...332, and
        // COALESCE(k / 3, 1) * 3 is 1.00000000.
        Expr::Binary(o, a, b) if matches!(o.as_str(), "/" | "*" | "+" | "-" | "%" | "div") => Expr::Binary(o.clone(), Box::new(taken(on(a))), Box::new(taken(on(b)))),
        Expr::Func(n, a) if matches!(n.as_str(), "sum" | "avg") && a.len() == 1 => Expr::Func(n.clone(), vec![taken(on(&a[0]))]),
        // Numbers and texts together are a text too: MySQL's
        // HOUR(COALESCE(20270107, 'x')) reads '20270107' (838, out of
        // range), where the number alone gives NULL.
        Expr::Func(n, a) if matches!(n.as_str(), "hour" | "minute" | "second" | "microsecond" | "time" | "time_to_sec")
            && matches!(a.first(), Some(Expr::Func(f, c)) if (f == "coalesce" || f == "ifnull")
                && c.iter().any(|x| number(x))
                && c.iter().any(|x| crate::query::is_text(x, sources) && date_kind(x, sources).is_none())) =>
        {
            let Expr::Func(f, c) = &a[0] else { unreachable!() };
            let first = Expr::Func(f.clone(), c.iter().map(|x| if number(x) { Expr::Cast { e: bx(x), ty: "char".into() } } else { on(x) }).collect());
            Expr::Func(n.clone(), std::iter::once(first).chain(a[1..].iter().map(on)).collect())
        }
        // Numbers and dates together: texts.
        Expr::Func(n, a) if matches!(n.as_str(), "coalesce" | "ifnull" | "if") && {
            let a = &a[usize::from(n == "if").min(a.len())..];
            a.iter().any(|x| date_kind(x, sources).is_some()) && a.iter().any(|x| number(x))
        } => Expr::Func(n.clone(), a.iter().enumerate().map(|(i, x)| if (n != "if" || i > 0) && number(x) { Expr::Cast { e: bx(x), ty: "char".into() } } else { on(x) }).collect()),
        Expr::Func(n, a) if one_of(n) => {
            let kind = num_kind(e, sources);
            let done = Expr::Func(n.clone(), a.iter().enumerate().map(|(i, x)| if n == "if" && i == 0 { on(x) } else { double(kind == Some(DOUBLE), x) }).collect());
            match kind {
                // (What IF and CASE give keeps its own digits.)
                Some(Kind::Dec { scale, .. }) if n != "if" && a.iter().any(|x| num_kind(x, sources) != kind) => with_scale(done, scale),
                _ => done,
            }
        }
        // (A wide decimal's whole part stays a decimal: CEIL(w) * 54 is no BIGINT.)
        Expr::Func(n, a) if matches!(n.as_str(), "floor" | "ceil" | "ceiling") && matches!(num_kind(e, sources), Some(Kind::Dec { .. })) => with_scale(Expr::Func(n.clone(), a.iter().map(on).collect()), 0),
        Expr::Func(n, a) if matches!(n.as_str(), "round" | "truncate") => {
            let done = Expr::Func(n.clone(), a.iter().map(on).collect());
            // (A column cut to fewer digits has them already.)
            let plain = matches!(a.as_slice(), [Expr::Col(..), Expr::Lit(_)] | [_]);
            match num_kind(e, sources) {
                Some(Kind::Dec { scale, .. }) => match (num_kind(&a[0], sources), a.get(1)) {
                    // As many digits as the value has, or more: it stays.
                    (Some(Kind::Dec { scale: s, .. }), Some(Expr::Lit(Lit::Num(d)))) if d.parse::<u32>().is_ok_and(|d| d >= u32::from(s)) => with_scale(on(&a[0]), s),
                    _ if plain => done,
                    _ => with_scale(done, scale),
                },
                _ => done,
            }
        }
        // The text of an IF or CASE is that of the value taken, as it is.
        Expr::Func(n, a) if crate::eval::OF_TEXT.contains(&n.as_str()) => Expr::Func(n.clone(), a.iter().map(|x| match x {
            Expr::Func(f, _) if f == "if" => children(x, &on),
            Expr::Case { .. } => children(x, &on),
            x => shown(x),
        }).collect()),
        Expr::Case { operand, arms, otherwise } => {
            let whole = num_kind(e, sources) == Some(DOUBLE);
            Expr::Case {
                operand: operand.as_ref().map(|o| bx(o)),
                arms: arms.iter().map(|(w, v)| (on(w), double(whole, v))).collect(),
                otherwise: otherwise.as_ref().map(|v| Box::new(double(whole, v))),
            }
        }
        // MySQL cuts CAST(... AS DOUBLE) where it rounds any other DOUBLE.
        Expr::Cast { e, ty } if (ty.starts_with("signed") || ty.starts_with("unsigned")) && is_double_cast(e) => Expr::Cast { e: Box::new(Expr::Func("truncate".into(), vec![on(e), Expr::Lit(Lit::Num("0".into()))])), ty: ty.clone() },
        // The integer of an IF or CASE is that of the value taken, as it is: a
        // DECIMAL 0.5 beside a DOUBLE is 1, where the DOUBLE 0.5 is 0.
        Expr::Cast { e, ty } if (ty.starts_with("signed") || ty.starts_with("unsigned")) && num_kind(e, sources) == Some(DOUBLE) && matches!(&**e, Expr::Func(n, a) if n == "if" && a.len() == 3) => {
            let Expr::Func(n, a) = &**e else { unreachable!() };
            Expr::Func(n.clone(), vec![on(&a[0]), whole_of(&a[1], ty, &on), whole_of(&a[2], ty, &on)])
        }
        Expr::Cast { e, ty } if (ty.starts_with("signed") || ty.starts_with("unsigned")) && num_kind(e, sources) == Some(DOUBLE) && matches!(&**e, Expr::Case { .. }) => {
            let Expr::Case { operand, arms, otherwise } = &**e else { unreachable!() };
            Expr::Case {
                operand: operand.as_ref().map(|o| bx(o)),
                arms: arms.iter().map(|(w, v)| (on(w), whole_of(v, ty, &on))).collect(),
                otherwise: otherwise.as_ref().map(|v| Box::new(whole_of(v, ty, &on))),
            }
        }
        other => children(other, &on),
    }
}

/// `x` as an integer.
fn whole_of(x: &Expr, ty: &str, on: &dyn Fn(&Expr) -> Expr) -> Expr {
    on(&Expr::Cast { e: Box::new(x.clone()), ty: ty.into() })
}

/// `e` with each expression directly in it replaced.
pub(crate) fn children(e: &Expr, on: &dyn Fn(&Expr) -> Expr) -> Expr {
    let bx = |x: &Expr| Box::new(on(x));
    match e {
        Expr::Func(n, a) => Expr::Func(n.clone(), a.iter().map(on).collect()),
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| bx(o)),
            arms: arms.iter().map(|(w, v)| (on(w), on(v))).collect(),
            otherwise: otherwise.as_ref().map(|v| bx(v)),
        },
        Expr::Unary(o, a) => Expr::Unary(o, bx(a)),
        Expr::Binary(o, a, b) => Expr::Binary(o.clone(), bx(a), bx(b)),
        Expr::In { e, list, not } => Expr::In { e: bx(e), list: list.iter().map(on).collect(), not: *not },
        Expr::Between { e, lo, hi, not } => Expr::Between { e: bx(e), lo: bx(lo), hi: bx(hi), not: *not },
        Expr::Like { e, pat, not } => Expr::Like { e: bx(e), pat: bx(pat), not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: bx(e), what: what.clone(), not: *not },
        Expr::Cast { e, ty } => Expr::Cast { e: bx(e), ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: bx(e), path: path.clone(), unquote: *unquote },
        other => other.clone(),
    }
}

/// How many digits a number has before the point at most, by its type, as
/// MySQL counts them.
pub(crate) fn whole_digits(e: &Expr, sources: &Sources) -> u32 {
    let of = |x: &Expr| whole_digits(x, sources);
    let most = |a: &[Expr]| a.iter().map(of).max().unwrap_or(0);
    let scale = |x: &Expr| if let Some(Kind::Dec { scale, .. }) = num_kind(x, sources) { u32::from(scale) } else { 0 };
    let of_kind = |k: &Kind| match k {
        Kind::Dec { precision, scale, .. } => u32::from(precision.saturating_sub(*scale)),
        Kind::Int { bits, .. } => [(8, 3), (16, 5), (24, 7), (32, 10)].iter().find(|(b, _)| b == bits).map_or(19, |x| x.1),
        _ => 19,
    };
    match e {
        Expr::Lit(Lit::Num(n)) => n.split('.').next().unwrap_or("").trim_start_matches(['-', '0']).len() as u32,
        Expr::Col(q, n) => crate::query::kind_of(sources, q.as_deref(), n).map_or(19, of_kind),
        Expr::Cast { ty, .. } => crate::eval::cast_kind(ty).map_or(19, |k| of_kind(&k)),
        Expr::Unary(_, x) => of(x),
        Expr::Binary(o, a, b) => match o.as_str() {
            "+" | "-" => of(a).max(of(b)) + 1,
            "*" => of(a) + of(b),
            "/" => of(a) + scale(b),
            _ => of(a).max(of(b)),
        },
        Expr::Case { arms, otherwise, .. } => arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).map(of).max().unwrap_or(0),
        Expr::Func(n, a) => match (n.as_str(), a.as_slice()) {
            ("sum", [.., x]) => of(x) + 22,
            ("round", [x, ..]) => of(x) + 1,
            ("if", [_, rest @ ..]) => most(rest),
            (SCALE, [x, _]) => of(x),
            ("avg", [.., x]) => of(x),
            (_, a) => most(a),
        },
        _ => 19,
    }
}

fn with_scale(e: Expr, scale: u8) -> Expr {
    Expr::Func(SCALE.into(), vec![e, Expr::Lit(Lit::Num(scale.to_string()))])
}

/// What is known of a computed column besides its `kind`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Sort {
    #[default]
    Unknown,
    /// The literal NULL: of any type.
    Null,
    Text,
    /// A DOUBLE shown with this many digits after the point (PI()).
    Digits(u8),
}

/// The digits after the point a DOUBLE made of PI() or of a FLOAT(7,3) is shown
/// with; None: all it has.
pub(crate) fn shown_digits(e: &Expr, sources: &Sources) -> Option<u8> {
    let mut has = false;
    crate::query::walk(e, &mut |x| has |= matches!(x, Expr::Func(n, _) if n == "pi") || crate::query::column_digits(x, sources).is_some());
    if has { digits_of(e, sources).filter(|d| *d < 31) } else { None }
}

/// (None: a DOUBLE of any other sort.)
fn digits_of(e: &Expr, sources: &Sources) -> Option<u8> {
    let of = |x: &Expr| digits_of(x, sources);
    let most = |a: &[Expr]| a.iter().map(of).collect::<Option<Vec<_>>>()?.into_iter().max();
    match e {
        Expr::Col(..) if crate::query::column_digits(e, sources).is_some() => crate::query::column_digits(e, sources),
        Expr::Lit(Lit::Num(_)) | Expr::Col(..) => match num_kind(e, sources)? {
            Kind::Int { .. } => Some(0),
            Kind::Dec { scale, .. } => Some(scale),
            _ => None,
        },
        Expr::Unary("-", x) => of(x),
        Expr::Binary(o, a, b) => {
            let (a, b) = (of(a)?, of(b)?);
            match o.as_str() {
                "+" | "-" | "*" => Some(a.max(b)),
                "/" => Some(a.max(b).saturating_add(crate::rare::div())),
                _ => None,
            }
        }
        Expr::Func(n, a) => match (n.as_str(), a.as_slice()) {
            ("pi", []) => Some(6),
            ("abs" | "max" | "min" | "sum", [x]) => of(x),
            ("avg", [x]) => of(x).map(|d| d.saturating_add(4)),
            ("if", [_, rest @ ..]) => most(rest),
            ("coalesce" | "ifnull" | "greatest" | "least", a) => most(a),
            _ => None,
        },
        _ => None,
    }
}

/// JSON where a condition is wanted, as MySQL has it: next to AND, OR and
/// NOT, and in WHERE (`at_top`), a document is true when it is not the number
/// 0; what IF and CASE ask is its number.
pub(crate) fn as_conditions(e: &Expr, at_top: bool, sources: &Sources) -> Expr {
    let json = |x: &Expr| is_json(x, sources);
    let on = |x: &Expr| as_conditions(x, false, sources);
    let whole = |x: &Expr| as_conditions(x, true, sources);
    if at_top && json(e) {
        return Expr::Binary("<>".into(), Box::new(on(e)), Box::new(Expr::Lit(Lit::Num("0".into()))));
    }
    // One of several values, some of them JSON.
    let number = |x: &Expr| if json(x) { Expr::Func(crate::eval::JSON_DOUBLE.into(), vec![on(x)]) } else { on(x) };
    let asked = |x: &Expr| match x {
        _ if json(x) && !matches!(x, Expr::Func(n, _) if matches!(n.as_str(), "coalesce" | "ifnull")) => on(x),
        Expr::Func(n, a) if n == "if" && a.len() == 3 => Expr::Func(n.clone(), vec![on(&a[0]), number(&a[1]), number(&a[2])]),
        Expr::Case { operand, arms, otherwise } => {
            // (Its own conditions are seen to as it is a CASE.)
            let e = on(&Expr::Case { operand: operand.clone(), arms: arms.clone(), otherwise: None });
            let Expr::Case { operand, arms: done, .. } = e else { return e };
            Expr::Case { operand, arms: done.into_iter().zip(arms).map(|((w, _), (_, v))| (w, number(v))).collect(), otherwise: otherwise.as_ref().map(|v| Box::new(number(v))) }
        }
        // (Its text: "true" is no number.)
        Expr::Func(n, a) if matches!(n.as_str(), "coalesce" | "ifnull") && a.iter().any(json) => Expr::Func(n.clone(), a.iter().map(|x| if json(x) { Expr::Cast { e: Box::new(on(x)), ty: "char".into() } } else { on(x) }).collect()),
        x => on(x),
    };
    match e {
        _ if at_top => asked(e),
        Expr::Binary(o, a, b) if matches!(o.as_str(), "and" | "or" | "xor") => Expr::Binary(o.clone(), Box::new(whole(a)), Box::new(whole(b))),
        Expr::Unary("not", a) => Expr::Unary("not", Box::new(whole(a))),
        Expr::Is { e, what: what @ Lit::Bool(_), not } => Expr::Is { e: Box::new(whole(e)), what: what.clone(), not: *not },
        Expr::Func(n, a) if n == "if" && a.len() == 3 => {
            let c = asked(&a[0]);
            Expr::Func(n.clone(), vec![c, on(&a[1]), on(&a[2])])
        }
        Expr::Case { operand: None, arms, otherwise } => Expr::Case { operand: None, arms: arms.iter().map(|(w, v)| (asked(w), on(v))).collect(), otherwise: otherwise.as_ref().map(|v| Box::new(on(v))) },
        e => children(e, &on),
    }
}

/// The type of a UNION's column, from those of its members that have one;
/// None: texts, or what goes by the values.
pub(crate) fn unite(kinds: &[Kind]) -> Option<Kind> {
    let first = kinds.first()?;
    if kinds.iter().all(|k| k == first) {
        return Some(first.clone());
    }
    let all = |f: fn(&Kind) -> bool| kinds.iter().all(f);
    if all(|k| matches!(k, Kind::Date | Kind::DateTime { .. })) {
        return Some(Kind::DateTime { fsp: kinds.iter().map(|k| if let Kind::DateTime { fsp } = k { *fsp } else { 0 }).max()? });
    }
    if !all(|k| matches!(k, Kind::Int { .. } | Kind::Year | Kind::Dec { .. } | Kind::Float { .. })) {
        return None;
    }
    if kinds.iter().any(|k| matches!(k, Kind::Float { .. })) {
        return Some(DOUBLE);
    }
    if kinds.iter().any(|k| matches!(k, Kind::Dec { .. })) {
        let scale = kinds.iter().map(|k| if let Kind::Dec { scale, .. } = k { *scale } else { 0 }).max()?;
        return Some(Kind::Dec { precision: 65, scale, unsigned: false });
    }
    let unsigned = |k: &Kind| matches!(k, Kind::Int { unsigned: true, .. } | Kind::Year);
    if kinds.iter().all(unsigned) {
        return Some(Kind::Int { bits: 64, unsigned: true });
    }
    // BIGINT UNSIGNED next to a signed integer: a decimal holds both.
    if kinds.iter().any(|k| matches!(k, Kind::Int { bits: 64, unsigned: true })) {
        return Some(Kind::Dec { precision: 20, scale: 0, unsigned: false });
    }
    Some(Kind::Int { bits: 64, unsigned: false })
}

/// A value of one member as the column's type has it.
pub(crate) fn as_united(v: &mut Value, k: &Kind) {
    if v.is_null() {
        return;
    }
    match k {
        Kind::Float { .. } => {
            if let Some(f) = v.as_f64() {
                *v = Value::Float(f);
            }
        }
        Kind::Dec { .. } => crate::query::fit_scale(v, k, &Expr::Star),
        Kind::DateTime { fsp } => {
            if let Some(t) = crate::dates::fit(v, Some(*fsp)) {
                *v = Value::Text(t);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    fn db() -> Db {
        let d = Db::new();
        d.ok("CREATE TABLE v (id INT PRIMARY KEY, m DECIMAL(10,2), i INT, f DOUBLE, u BIGINT UNSIGNED, s VARCHAR(9), d DATE, dt DATETIME(3))");
        d.ok("INSERT INTO v VALUES (1, -91.65, 3, -22.5, 18446744073709551615, 'b', '2026-01-15', '2026-01-15 01:02:03'), (2, 2.25, NULL, 23.5, 9, 'a', NULL, NULL), (4, 1.05, 10, 0.5, 2, NULL, NULL, NULL)");
        d
    }

    /// Answers of MySQL 8.0.45.
    #[test]
    fn one_of_several_is_of_their_common_type() {
        let d = db();
        for (e, want) in [
            ("ROUND(COALESCE(m, 2.5e0), 1)", "-91.6, 2.2, 1"),
            ("ROUND(IF(id = 1, m, 2.5e0), 1)", "-91.6, 2.5, 2.5"),
            ("ROUND(CASE WHEN id < 4 THEN m ELSE f END, 1)", "-91.6, 2.2, 0.5"),
            ("COALESCE(m, f) * 3", "-274.95000000000005, 6.75, 3.1500000000000004"),
            ("COALESCE(1.10, 2.5e0)", "1.1, 1.1, 1.1"),
            ("CONCAT(IF(id = 1, m * 1.0, 2.5e0), COALESCE(1.10, f))", "-91.6501.1, 2.51.1, 2.51.1"),
            ("CASE WHEN id = 1 THEN CAST(i AS DECIMAL(12,5)) ELSE 100 / 1.5 END", "3.00000, 66.6667, 66.6667"),
            ("IF(id = 1, f, 100 / 7.96)", "-22.5, 12.56281407, 12.56281407"),
            ("CONCAT(0.7e0 DIV 0.1, (0.3e0 - 1) DIV 0.0001)", "7-7000, 7-7000, 7-7000"),
            ("CASE WHEN id > 9 THEN f ELSE 1.50 END", "1.5, 1.5, 1.5"),
            ("IF(id = 2, m, i)", "3, 2.25, 10"),
            ("ROUND(IF(id = 2, m, i), 1)", "3.0, 2.3, 10.0"),
            ("ROUND(IF(id = 2, m, i), 3)", "3.00, 2.25, 10.00"),
            ("CONCAT(ROUND(IF(id = 2, m, i), 1))", "3.0, 2.3, 10.0"),
            ("ROUND(m, 3)", "-91.65, 2.25, 1.05"),
            ("ROUND(m, 3) * 2", "-183.30, 4.50, 2.10"),
            ("ROUND(m, id)", "-91.70, 2.25, 1.05"),
            ("ROUND(m / 3, 8)", "-30.550000, 0.750000, 0.350000"),
            ("ROUND(m, -1)", "-90, 0, 0"),
            ("ROUND(1.5, 4)", "1.5, 1.5, 1.5"),
            ("CAST(f AS SIGNED)", "-22, 24, 0"),
            ("CAST(COALESCE(m, f) AS SIGNED)", "-92, 2, 1"),
            ("CAST(CAST(m AS DOUBLE) AS SIGNED)", "-91, 2, 1"),
            ("CAST(CAST(f AS DOUBLE) AS SIGNED)", "-22, 23, 0"),
            ("CAST(0.285e0 AS DECIMAL(6,2))", "0.29, 0.29, 0.29"),
            ("CASE WHEN id = 1 THEN COALESCE(m, i) ELSE i END", "-91.65, NULL, 10"),
            ("IF(id = 4, IFNULL(i, m), 1)", "1, 1, 10.00"),
        ] {
            assert_eq!(d.q(&format!("SELECT {} FROM v ORDER BY id", e)), want, "{}", e);
        }
        assert_eq!(d.q("SELECT SUM(ROUND(m, 3)), AVG(ROUND(m, 3)) FROM v"), "-88.35|-29.450000");
        d.ok("UPDATE v SET m = ROUND(COALESCE(m, 2.5e0), 1) WHERE id = 1");
        assert_eq!(d.q("SELECT m FROM v WHERE id = 1"), "-91.60");
    }

    #[test]
    fn a_union_goes_by_the_types_of_its_members() {
        let d = db();
        for (q, want) in [
            ("SELECT '1' x UNION SELECT i FROM v ORDER BY x", "NULL, 1, 10, 3"),
            ("SELECT '1' x UNION SELECT u FROM v ORDER BY x", "1, 18446744073709551615, 2, 9"),
            ("SELECT i x FROM v UNION SELECT s FROM v WHERE 0 ORDER BY x", "NULL, 10, 3"),
            ("SELECT i x FROM v UNION ALL SELECT m FROM v WHERE 0 ORDER BY x", "NULL, 3.00, 10.00"),
            ("SELECT i x FROM v UNION ALL SELECT d FROM v WHERE 0 ORDER BY x", "NULL, 10, 3"),
            ("SELECT 1 x UNION SELECT dt FROM v WHERE id > 9 UNION ALL SELECT m FROM v WHERE id = 2", "1, 2.25"),
            ("SELECT x + 0 FROM (SELECT COUNT(*) x FROM v UNION SELECT dt FROM v WHERE 0) q", "3"),
            ("SELECT NULL x UNION SELECT i FROM v ORDER BY x", "NULL, 3, 10"),
            ("SELECT UPPER(s) x FROM v WHERE 0 UNION SELECT i FROM v ORDER BY x", "NULL, 10, 3"),
            ("SELECT d x FROM v WHERE id = 1 UNION SELECT dt FROM v WHERE id = 1 ORDER BY x", "2026-01-15 00:00:00.000, 2026-01-15 01:02:03.000"),
            ("SELECT x + 1 FROM (SELECT '10' x UNION SELECT i FROM v WHERE id = 1) q ORDER BY x", "11, 4"),
        ] {
            assert_eq!(d.q(q), want, "{}", q);
        }
    }

    #[test]
    fn pi_is_shown_with_six_digits() {
        let d = db();
        assert_eq!(d.q("SELECT CONCAT(PI()), CAST(PI() AS CHAR), ROUND(PI(), 10), CONCAT(PI() * 2, ''), PI() > 3.1415926"), "3.141593|3.141593|3.1415926536|6.283185|1");
    }

    /// Next to AND, OR, NOT and in WHERE a document is true when it is not the
    /// number 0; what IF and CASE ask is its number.
    #[test]
    fn json_as_a_condition() {
        let d = Db::new();
        d.ok("CREATE TABLE q (id INT PRIMARY KEY, j JSON)");
        d.ok(r#"INSERT INTO q VALUES (1, '1'), (2, '0'), (3, '"a"'), (4, '[]'), (5, 'false'), (6, 'true'), (7, NULL), (8, '"1"'), (9, '0.0')"#);
        for (cond, want) in [
            ("j", "1, 3, 4, 5, 6, 8"),
            ("j AND 1", "1, 3, 4, 5, 6, 8"),
            ("NOT j", "2, 9"),
            ("j IS TRUE", "1, 3, 4, 5, 6, 8"),
            ("IF(id > 0, j, j)", "1, 3, 4, 5, 6, 8"),
            ("CASE WHEN id > 0 THEN j END", "1, 3, 4, 5, 6, 8"),
            ("IF(id > 0, j, 0)", "1, 6, 8"),
            ("IF(id > 0, j, 'x')", "1, 6, 8"),
            ("COALESCE(j, 0)", "1"),
            ("IF(j, 1, 0)", "1, 6, 8"),
            ("CASE WHEN j THEN 1 ELSE 0 END", "1, 6, 8"),
            ("IF(COALESCE(j, j), 1, 0)", "1"),
        ] {
            assert_eq!(d.q(&format!("SELECT id FROM q WHERE {} ORDER BY id", cond)), want, "{}", cond);
        }
        assert_eq!(d.q("SELECT NOT j, j AND 1, j OR 0 FROM q WHERE id IN (3, 7) ORDER BY id"), "0|1|1, NULL|NULL|NULL");
    }

    #[test]
    fn json_value_that_does_not_fit_is_null() {
        let d = Db::new();
        for (e, want) in [
            (r#"JSON_VALUE('{"a":"12x"}', '$.a' RETURNING SIGNED)"#, "NULL"),
            (r#"JSON_VALUE('{"a":"12"}', '$.a' RETURNING SIGNED)"#, "12"),
            (r#"JSON_VALUE('{"a":1.6}', '$.a' RETURNING SIGNED)"#, "2"),
            (r#"JSON_VALUE('{"a":"abc"}', '$.a' RETURNING CHAR(2))"#, "NULL"),
            (r#"JSON_VALUE('{"a":"abc"}', '$.a' RETURNING CHAR(3))"#, "abc"),
            ("JSON_VALUE('{bad', '$.a')", "NULL"),
            ("JSON_VALUE('{bad', '$.a' RETURNING DATE NULL ON EMPTY NULL ON ERROR)", "NULL"),
        ] {
            assert_eq!(d.q(&format!("SELECT {}", e)), want, "{}", e);
        }
        assert!(d.q("SELECT JSON_VALUE('{bad', '$.a' ERROR ON ERROR)").contains("Invalid JSON text"));
        assert!(d.q(r#"SELECT JSON_VALUE('{"a":"12x"}', '$.a' RETURNING SIGNED ERROR ON ERROR)"#).contains("SIGNED value is out of range in 'json_value'"));
    }

    #[test]
    fn numbers_and_dates_together_are_texts() {
        let d = db();
        assert_eq!(d.q("SELECT MAX(COALESCE(dt, 20260501)), MIN(IF(id = 1, d, 5)), MAX(COALESCE(20260501, d)) FROM v"), "20260501|2026-01-15|20260501");
        assert_eq!(d.q("SELECT id FROM v WHERE d < COALESCE(20260116, d)"), "1");
        assert_eq!(d.q("SELECT COALESCE(3, d) + 1 FROM v WHERE id = 1"), "4");
    }

    #[test]
    fn constant_date_text_is_checked_before_scanning() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.rare.names = crate::rare::connection("utf8mb4_unicode_ci").unwrap();
        db.ok("CREATE TABLE c (id INT PRIMARY KEY, d DATE, dt DATETIME, KEY (d))");
        for populated in [false, true] {
            if populated {
                db.ok("INSERT INTO c VALUES (1,NULL,NULL),(2,'2024-01-01','2024-01-01 00:00:00')");
            }
            for (cond, want) in [
                ("d <=> IF(1,'x','2024-01-01')", "Incorrect DATE value: 'x'"),
                ("0x05 < dt", "Incorrect DATETIME value: '\x05'"),
                ("0x05 < COALESCE(d,d)", "Incorrect DATE value: '\x05'"),
                ("d NOT IN (0x05)", "Incorrect DATE value: '\x05'"),
            ] {
                for write in ["DELETE FROM c", "UPDATE c SET d=NULL"] {
                    assert_eq!(db.err(&format!("{write} WHERE {cond}")), want, "{cond}");
                }
            }
        }
        for (cond, want) in [
            ("d = 0x3230323430313031", "2"),
            ("d = IF(0,'x','2024-01-01')", "2"),
            ("d <=> IF(1,NULL,'x')", "1"),
            ("d = IF(id=1,'x','2024-01-01')", "2"),
        ] {
            assert_eq!(db.q(&format!("SELECT id FROM c WHERE {cond}")), want, "{cond}");
        }
    }

    #[test]
    fn invalid_numbers_with_temporal_columns() {
        let _mode = crate::rare::Digits::there(4, 0, 0);
        let db = Db::new();
        db.ok("CREATE TABLE w (id INT PRIMARY KEY, d DATE, dt DATETIME, ts TIMESTAMP NULL, tm TIME)");
        db.ok("INSERT INTO w VALUES (1,'2024-01-01','2024-01-01','2024-01-01','00:00:00'),(2,'2024-05-13','2024-05-13','2024-05-13','10:00:00')");
        assert_eq!(db.q("SELECT ts < 20240231, 20240231 > ts, dt > 20240500, ts > 20240500 FROM w ORDER BY id"), "0|0|1|1, 0|0|1|1");
        assert_eq!(db.q("SELECT d < 1e30, d = 20240500 FROM w ORDER BY id"), "1|0, 1|0");
        assert!(db.err("DELETE FROM w WHERE ts < 20240231").contains("Incorrect"));
        let mut strict = db.s.clone();
        strict.modes = crate::session::mode_bits("STRICT_TRANS_TABLES");
        strict.sql_mode = Some("STRICT_TRANS_TABLES".into());
        db.run_as("UPDATE w SET id=id WHERE dt < 20240500", &strict).unwrap();
        db.run_as("UPDATE w SET id=id WHERE d < 20240500", &strict).unwrap();
    }

    #[test]
    fn clocks_with_binary_bounds() {
        let db = Db::new();
        db.ok("CREATE TABLE w (id INT PRIMARY KEY, tm TIME)");
        db.ok("INSERT INTO w VALUES (1,'00:05:00'),(2,'10:00:00'),(3,'-01:00:00'),(4,'838:59:59'),(5,'00:00:05'),(6,'00:00:00')");
        assert_eq!(db.q("SELECT id FROM w WHERE tm BETWEEN 0x05 AND 0 ORDER BY id"), "");
        assert_eq!(db.q("SELECT id FROM w WHERE tm BETWEEN 0x05 AND '10:00' ORDER BY id"), "1, 2, 5");
        assert_eq!(db.q("SELECT id FROM w WHERE tm BETWEEN '0' AND b'110111' ORDER BY id"), "5, 6");
        assert_eq!(db.q("SELECT id FROM w WHERE tm BETWEEN 0x05 AND 5.5 ORDER BY id"), "5");
        assert_eq!(db.q("SELECT id FROM w WHERE tm BETWEEN -5 AND 0x05 ORDER BY id"), "5, 6");
        assert_eq!(db.q("SELECT id FROM w WHERE tm BETWEEN 0x05 AND 20240101101112 ORDER BY id"), "1, 2, 5");
        assert!(db.err("DELETE FROM w WHERE tm >= 0x05").contains("time value"));
    }

    #[test]
    fn nullif_keeps_the_year_used_for_a_constant_date() {
        let db = Db::new();
        db.ok("CREATE TABLE w (id INT PRIMARY KEY, y YEAR, e ENUM('x','0','abc'))");
        db.ok("INSERT INTO w VALUES (1,2024,'0'),(2,2007,'x'),(3,1999,NULL)");
        assert_eq!(db.q("SELECT NULLIF(DATE'2024-05-06',y) FROM w ORDER BY id"), "NULL, 2024, 2024");
        db.ok("DELETE FROM w WHERE NULLIF(DATE'2024-05-06',y) NOT BETWEEN e AND ''");
        assert_eq!(db.q("SELECT id FROM w ORDER BY id"), "1");
    }

    #[test]
    fn outer_temporal_columns_are_not_literals() {
        let db = Db::new();
        db.ok("CREATE TABLE w (id INT PRIMARY KEY, y YEAR, d DATE, dt DATETIME, tm TIME)");
        db.ok("INSERT INTO w VALUES (1,2024,'2024-05-06','2024-05-06 00:00:00','00:00:00'),(2,0,'1999-12-31','2020-01-01 10:11:12','10:11:12')");
        assert_eq!(db.q("SELECT id, (SELECT COUNT(*) FROM w i WHERE i.y=o.d), (SELECT COUNT(*) FROM w i WHERE i.tm=o.dt), (SELECT COUNT(*) FROM w i WHERE i.y=o.tm) FROM w o ORDER BY id"), "1|0|0|1, 2|0|0|0");
        assert_eq!(db.q("SELECT id FROM w WHERE IF(id=1,y,y) >= DATE'2024-05-06' ORDER BY id"), "");
    }

    #[test]
    fn days_and_numbers_in_write_comparisons() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.ok("CREATE TABLE v (id INT PRIMARY KEY, d DATE, dt DATETIME, n BIGINT, m DECIMAL(20,2), hit INT DEFAULT 0, KEY (d))");
        db.ok("INSERT INTO v (id,d,dt,n,m) VALUES (1,'2024-01-01','2024-01-01 10:11:12',20240101,20240101),(2,'2024-05-05','2024-05-05 00:00:00',20240505000000,20240505000000),(3,NULL,NULL,NULL,NULL)");
        for (cond, want) in [
            ("d = n", "1"), ("m = d", "1"), ("dt = n", "2"),
            ("d = 20240101101112", "1"), ("20240101.5 = d", "1"),
            ("DATE(dt) = 20240101101112", ""), ("DATE(dt) < 20240101.5", "1"),
            ("CAST(d AS DATETIME) = 20240101", ""), ("dt = 20240505", "2"),
            ("dt < 20240231", "1"), ("dt > 99999999", "1, 2"),
            ("d < 1e30", "1, 2"), ("d = NULL", ""),
        ] {
            db.ok(&format!("UPDATE v SET hit=1 WHERE {cond}"));
            assert_eq!(db.q("SELECT id FROM v WHERE hit=1 ORDER BY id"), want, "{cond}");
            db.ok("UPDATE v SET hit=0");
        }
        db.ok("DELETE FROM v WHERE d = m");
        assert_eq!(db.q("SELECT id FROM v ORDER BY id"), "2, 3");
    }

    #[test]
    fn clock_lists_read_binary_members_as_bytes() {
        let db = Db::new();
        db.ok("CREATE TABLE t (id INT PRIMARY KEY, tm TIME)");
        db.ok("INSERT INTO t VALUES (1,'10:11:12'),(2,'00:00:00'),(3,'00:00:05')");
        assert_eq!(db.q("SELECT id FROM t WHERE tm NOT IN (0,0x05) ORDER BY id"), "1, 3");
        assert_eq!(db.q("SELECT id FROM t WHERE tm IN ('10:11:12',0x05) ORDER BY id"), "1, 2");
        assert_eq!(db.q("SELECT id FROM t WHERE tm IN (0x35,0x35) ORDER BY id"), "3");
    }

    #[test]
    fn mixed_date_lists_preserve_the_partial_day_of_a_field() {
        let mut db = Db::new();
        let strict = db.s.clone();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("CREATE TABLE t(id INT PRIMARY KEY,d DATE,m DECIMAL(9,2))");
        db.ok("INSERT INTO t VALUES(1,'2024-05-00',7),(2,'0000-00-00',1),(3,'2024-02-29',2),(4,NULL,NULL)");
        for _ in 0..2 {
            for list in ["d,20240101000000", "5.5,d", "m,d", "d,TRUE"] {
                let sql = format!("SELECT id FROM t WHERE d IN ({list}) ORDER BY id");
                assert_eq!(db.q(&sql), "1, 2, 3", "{sql}");
                db.ok(&format!("DELETE FROM t WHERE d NOT IN ({list})"));
                assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "1, 2, 3, 4");
            }
            db.s = strict.clone();
        }
        db.ok("DELETE FROM t WHERE d IN (m,d)");
        assert_eq!(db.q("SELECT id FROM t"), "4");
    }

    #[test]
    fn datetimes_contribute_their_clock_in_constant_time_lists() {
        let db = Db::new();
        db.ok("CREATE TABLE t(id INT PRIMARY KEY,tm TIME)");
        db.ok("INSERT INTO t VALUES(1,'00:05:00'),(2,'10:00:00'),(3,NULL),(4,'00:00:00')");
        for list in ["'2024-01-01 10:00:00',5.5", "-5,'2024-01-01 10:00:00'", "'2024-01-01 10:00:00',20240101101112"] {
            let sql = format!("SELECT id FROM t WHERE tm IN ({list}) ORDER BY id");
            assert_eq!(db.q(&sql), "2", "{sql}");
        }
        db.ok("DELETE FROM t WHERE tm NOT IN (5.5,'2024-01-01 10:00:00')");
        assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "2, 3");
    }

    #[test]
    fn partial_date_text_is_checked_in_mixed_lists() {
        let db = Db::new();
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, d DATE, dt DATETIME(3), ts TIMESTAMP NULL, s VARCHAR(20))");
        db.ok("INSERT INTO t VALUES(1,'2024-05-13','2024-05-13','2024-05-13','2024-05-13')");
        for cond in [
            "d IN (d,'2024-05-00')", "d NOT IN ('2024-00-31',ts)", "dt IN ('2024-00-31',NULL)",
            "ts IN ('2024-05-00','2024-05-13')", "DATE(dt) NOT IN ('2024-02-31',20240101000000)",
            "DATE(dt) NOT IN ('',20240101000000)",
        ] {
            let sql = format!("DELETE FROM t WHERE {cond}");
            assert!(db.err(&sql).to_lowercase().contains("incorrect"), "{sql}");
        }
        db.ok("DELETE FROM t WHERE d IN ('2024-05-00','2024-05-13')");
        assert_eq!(db.q("SELECT id FROM t"), "");
    }

    #[test]
    fn a_folded_null_still_forces_moment_comparison() {
        let db = Db::new();
        db.ok("CREATE TABLE t(d DATE)");
        db.ok("INSERT INTO t VALUES ('2024-01-01')");
        assert!(db.err("DELETE FROM t WHERE d IN ('2024-05-00',NULLIF(1,1))").contains("Incorrect"));
    }

    #[test]
    fn text_expressions_in_a_mixed_list_obey_date_checks() {
        let mut db = Db::new();
        db.ok("CREATE TABLE t(id INT PRIMARY KEY,d DATE,s VARCHAR(20))");
        db.ok("INSERT INTO t VALUES(1,'2024-01-01','x')");
        for item in ["CONCAT('x','')", "IF(1,'x','2024-01-01')", "s"] {
            let sql = format!("DELETE FROM t WHERE d NOT IN (240101,{item})");
            assert!(db.err(&sql).to_lowercase().contains("incorrect"), "{sql}");
        }
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("INSERT INTO t VALUES(2,'0000-00-00',''),(3,'2024-05-00','2024-05-00'),(4,NULL,NULL)");
        assert_eq!(db.q("SELECT id FROM t WHERE d IN (5.5,IF(1,'x','2024-01-01')) ORDER BY id"), "2");
        assert_eq!(db.q("SELECT id FROM t WHERE d IN (5.5,s) ORDER BY id"), "2, 3");
        assert_eq!(db.q("SELECT id FROM t WHERE d IN (5.5,'2024-05-00') ORDER BY id"), "3");
        assert_eq!(db.q("SELECT id FROM t WHERE d NOT IN (5.5,NULLIF(1,1)) ORDER BY id"), "");
    }

    #[test]
    fn date_lists_do_not_match_a_bad_binary_day_to_zero() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("CREATE TABLE t(id INT PRIMARY KEY,d DATE)");
        db.ok("INSERT INTO t VALUES(1,'0000-00-00'),(2,'2024-01-01'),(3,NULL)");
        assert_eq!(db.q("SELECT id FROM t WHERE d IN (0x05,NULL)"), "");
        db.ok("DELETE FROM t WHERE d NOT IN (0x05,0x05)");
        assert_eq!(db.q("SELECT id FROM t"), "3");
    }

    #[test]
    fn year_in_a_generated_list_checks_text_beside_a_date() {
        let db = Db::new();
        db.ok("CREATE TABLE t(y YEAR,d DATE,s VARCHAR(20),g INT AS (y IN (d,s)) STORED)");
        assert!(db.err("INSERT INTO t(y,d,s) VALUES(2024,'2024-01-01','x')").to_lowercase().contains("incorrect"));
        db.ok("INSERT INTO t(y,d,s) VALUES(2024,'2024-01-01','2024')");
        assert_eq!(db.q("SELECT g FROM t"), "1");
    }

    #[test]
    fn mixed_list_clocks_preserve_the_branch_type_and_strict_delete() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,g INT,d DATE,m DATETIME,h TIME,y YEAR,t VARCHAR(20))");
        db.ok("INSERT INTO r VALUES(1,1,'2024-05-06','2024-05-06 00:00:00','00:00:00',2024,'x'),(2,2,NULL,'2024-05-06 10:11:12','10:11:12',2020,'0')");
        assert_eq!(db.q("SELECT id FROM r WHERE '2024-05-06' IN (h,CASE g WHEN 1 THEN y ELSE t END) ORDER BY id"), "1");
        assert_eq!(db.q("SELECT id FROM r WHERE LEAST(m,y) NOT IN ('2024-05-06',DATE'2024-05-06') ORDER BY id"), "1, 2");
        assert!(db.err("DELETE FROM r WHERE '7.0' IN (CASE g WHEN 1 THEN d ELSE t END,h)").contains("time value"));
        assert_eq!(db.q("SELECT id FROM r ORDER BY id"), "1, 2");
    }

    #[test]
    fn mixed_list_day_branches_read_numbers_before_json_conversion() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,g INT,f DOUBLE,j JSON)");
        db.ok("INSERT INTO r VALUES(1,1,0,'0'),(2,2,7,'7'),(3,1,0.5,'[1]')");
        let predicate = "CASE g WHEN 1 THEN f ELSE j END NOT IN (DATE'2024-05-06','2024-05-06')";
        assert_eq!(db.q(&format!("SELECT id FROM r WHERE {predicate} ORDER BY id")), "1, 3");
    }

    #[test]
    fn fixed_day_membership_uses_the_selected_type_and_the_temporal_extremum() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,g INT,i INT,t VARCHAR(20),d DATE,e ENUM('x','0','abc'),b BIT(8))");
        db.ok("INSERT INTO r VALUES(1,1,7,'x','2024-05-06','0',0),(2,2,0,'0',NULL,'x',55),(3,1,10,NULL,'2020-01-01','abc',7),(4,2,NULL,'7','2024-05-06',NULL,120),(5,1,-3,'abc','1999-12-31','0',10),(6,2,0,'10','2024-05-07','x',NULL)");
        assert_eq!(db.q("SELECT IF(g=1,i,t) IN ('',DATE'2024-05-06') FROM r ORDER BY id"), "0, NULL, 0, NULL, NULL, NULL");
        assert_eq!(db.q("SELECT id FROM r WHERE LEAST(d,b) NOT IN (DATE'2024-05-06','x') ORDER BY id"), "3, 5");
        assert_eq!(db.q("SELECT id FROM r WHERE GREATEST(e,TIMESTAMP'2024-05-06 00:00:00') NOT IN ('7.0',DATE'2024-05-06') ORDER BY id"), "");
    }

    #[test]
    fn a_returned_datetime_does_not_let_a_text_probe_read_only_clocks() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,m DATETIME,h TIME)");
        db.ok("INSERT INTO r VALUES(6,'2024-05-07 01:02:03','00:00:07')");
        assert_eq!(db.q("SELECT id FROM r WHERE '7.0' IN (NULLIF(m, 5e-1), h)"), "");
    }

    #[test]
    fn a_mixed_clock_probe_keeps_its_range_conversion_in_a_fixed_date_list() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.lax = true;
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,g INT,h TIME,f DOUBLE)");
        db.ok("INSERT INTO r VALUES(1,1,'00:00:00',0),(2,2,'10:11:12',7),(3,1,'-01:00:00',0.5),(4,2,NULL,1e20),(5,1,'100:00:00',NULL),(6,2,'00:00:07',-3.25)");
        assert_eq!(db.q("SELECT id FROM r WHERE CASE WHEN g=1 THEN h WHEN id>4 THEN 5e-1 ELSE f END NOT IN ('0',DATE'2024-05-06') ORDER BY id"), "1, 2, 3, 5, 6");
    }

    #[test]
    fn a_constant_date_list_differs_from_a_varying_day_and_a_timestamp() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,g INT,i INT,t VARCHAR(20),d DATE,e ENUM('x','0','abc'),n DECIMAL(8,2))");
        db.ok("INSERT INTO r VALUES(1,1,7,'x','2024-05-06','0',0),(2,2,0,'0',NULL,'x',7),(3,1,10,NULL,'2020-01-01','abc',9.50),(4,2,NULL,'7','2024-05-06',NULL,NULL),(5,1,-3,'abc','1999-12-31','0',-3.25),(6,2,0,'10','2024-05-07','x',10)");
        assert_eq!(db.q("SELECT id FROM r WHERE GREATEST(e,d) NOT IN (DATE'2024-05-06','') ORDER BY id"), "1, 3, 5, 6");
        assert_eq!(db.q("SELECT id FROM r WHERE IF(g=1,i,t) IN ('',DATE'2024-05-06') ORDER BY id"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE IF(g=1,n,e) IN ('',DATE'2024-05-06') ORDER BY id"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE t IN ('x',DATE'2024-05-06') ORDER BY id"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE t IN ('x',d) ORDER BY id"), "1, 2, 4, 5, 6");
        assert_eq!(db.q("SELECT id FROM r WHERE t IN ('x',TIMESTAMP'2024-05-06 00:00:00') ORDER BY id"), "1, 2, 4, 5, 6");
    }

    #[test]
    fn a_text_probe_reads_the_clock_in_a_mixed_case_list() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,g INT,h TIME,o INT DEFAULT 0)");
        db.ok("INSERT INTO r(id,g,h) VALUES(1,1,'00:00:00'),(2,2,'10:11:12'),(3,1,'-01:00:00'),(4,2,NULL),(5,1,'100:00:00'),(6,2,'00:00:07')");
        let filter = "'7.0' IN (CASE WHEN g=1 THEN 7e0 WHEN id>4 THEN h ELSE TIME'10:11:12' END, TIME'10:11:12')";
        assert_eq!(db.q(&format!("SELECT id FROM r WHERE {filter} ORDER BY id")), "1, 3, 5, 6");
        db.ok(&format!("UPDATE r SET o=o+1 WHERE {filter}"));
        assert_eq!(db.q("SELECT id FROM r WHERE o=1 ORDER BY id"), "1, 3, 5, 6");
    }

    #[test]
    fn text_in_a_day_list_compares_the_converted_moments() {
        let mut db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,t VARCHAR(20),d DATE,e ENUM('x','0'))");
        db.ok("INSERT INTO r VALUES(1,'x','2024-05-06','x'),(2,'0',NULL,'0'),(3,NULL,NULL,NULL)");
        assert_eq!(db.q("SELECT id FROM r WHERE t IN (d,'0') ORDER BY id"), "1, 2");
        assert_eq!(db.q("SELECT id FROM r WHERE e IN (d,'0') ORDER BY id"), "1, 2");
        assert_eq!(db.q("SELECT id FROM r WHERE '' IN (d,'x') ORDER BY id"), "1, 2, 3");
        db.s.modes = crate::session::mode_bits("");
        db.s.lax = true;
        db.ok("DELETE FROM r WHERE '' IN (d,'0')");
        assert_eq!(db.q("SELECT id FROM r"), "");
    }

    #[test]
    fn a_time_in_a_text_list_and_a_time_probe_differ() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,h TIME,t VARCHAR(10),n DECIMAL(8,2))");
        db.ok("INSERT INTO r VALUES(1,'00:00:00','x',0),(2,'10:11:12','0',7),(3,NULL,NULL,NULL)");
        assert_eq!(db.q("SELECT id FROM r WHERE '' IN (TIME'10:11:12','x') ORDER BY id"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE h IN (NULLIF(h,n),'x') ORDER BY id"), "2");
        assert_eq!(db.q("SELECT id FROM r WHERE h IN (CAST('7' AS JSON),t) ORDER BY id"), "");
    }

    #[test]
    fn nullif_in_a_mixed_list_retains_the_selected_value() {
        let db = Db::new();
        db.ok("CREATE TABLE r(id INT PRIMARY KEY,d DATE,m DATETIME,t VARCHAR(10),n DECIMAL(8,2))");
        db.ok("INSERT INTO r VALUES(1,'2024-05-06','2024-05-06','x',7),(2,NULL,NULL,'0',0)");
        assert_eq!(db.q("SELECT id FROM r WHERE NULLIF(d,d) IN (n,'0') ORDER BY id"), "");
        assert_eq!(db.q("SELECT id FROM r WHERE NULLIF(m,TIME'10:11:12') NOT IN (7.00,'') ORDER BY id"), "1");
        assert_eq!(db.q("SELECT id FROM r WHERE '7.0' IN (NULLIF(m,n),t) ORDER BY id"), "");
    }

    #[test]
    fn date_lists_with_typed_constants_still_compare_days() {
        let mut db = Db::new();
        let strict = db.s.clone();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.lax = true;
        db.ok("CREATE TABLE t(id INT PRIMARY KEY, d DATE,ts TIMESTAMP NULL)");
        db.ok("INSERT INTO t VALUES(1,'0000-00-00',NULL),(2,'2024-05-00',NULL),(3,'2024-01-01',NULL)");
        for rhs in ["ts", "NULLIF(1,1)"] {
            let sql = format!("SELECT id FROM t WHERE d IN (0x05,{rhs}) ORDER BY id");
            assert_eq!(db.q(&sql), "1", "{sql}");
        }
        db.ok("DELETE FROM t WHERE d IN (ts,0x05)");
        assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "2, 3");
        db.s = strict;
        db.ok("DELETE FROM t WHERE d IN ('2024-05-00',DATE '2024-01-01')");
        assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "");
    }

    #[test]
    fn a_typed_day_does_not_reject_a_partial_date_in_a_generated_list() {
        let db = Db::new();
        db.ok("CREATE TABLE t(d DATE, g INT AS (d IN (DATE '2024-01-01','2024-00-31')) STORED)");
        db.ok("INSERT INTO t(d) VALUES ('2024-01-01'),('2024-12-31')");
        assert_eq!(db.q("SELECT g FROM t ORDER BY d"), "1, 0");
    }

    #[test]
    fn numeric_constants_in_temporal_lists() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.ok("CREATE TABLE z (id INT PRIMARY KEY, d DATE, tm TIME, hit INT DEFAULT 0)");
        db.ok("INSERT INTO z (id,d,tm) VALUES (1,'2024-01-01','10:11:12'),(2,'2024-05-05','00:00:00'),(3,NULL,NULL)");
        // An invalid nullable member is unknown on a miss, while a
        // non-nullable number can still give a definite false.
        assert_eq!(db.q("SELECT CAST(d AS DATETIME) IN (NULLIF(5,6),20240101), CAST(d AS DATETIME) IN (5,20240101) FROM z ORDER BY id"), "1|1, NULL|0, NULL|NULL");
        for (cond, want) in [
            ("d IN (20240101,(0-1))", "1"), ("d NOT IN (20240101,(5+0))", "2"),
            ("d IN (20240101,20240505+0)", "1, 2"), ("d IN (20240101,8400000)", "1"),
            ("tm IN (101112,20240505)", "1"), ("tm IN (101112,6000)", "1"),
            ("tm IN (101112,NULL)", "1"), ("tm IN (0,NULL)", "2"),
            ("tm NOT IN (101112,NULL)", ""), ("tm IN (101112,0)", "1, 2"),
            ("tm IN (20240101101112,TRUE)", "1"), ("tm IN (20240101101112,FALSE)", "1, 2"),
        ] {
            db.ok(&format!("UPDATE z SET hit=1 WHERE {cond}"));
            assert_eq!(db.q("SELECT id FROM z WHERE hit=1 ORDER BY id"), want, "{cond}");
            db.ok("UPDATE z SET hit=0");
        }
    }

    #[test]
    fn members_of_a_temporal_list() {
        let db = Db::new();
        db.ok("CREATE TABLE v (id INT PRIMARY KEY, d DATE, dt DATETIME, y YEAR, tm TIME, hit INT DEFAULT 0)");
        db.ok("INSERT INTO v (id,d,dt,y,tm) VALUES (1,'2024-01-01','2024-01-01 10:11:12',2024,'10:11:12'),(2,'2024-05-05','2024-05-05 00:00:00',2001,'20:00:00'),(3,NULL,NULL,NULL,NULL)");
        for (cond, want) in [
            ("DATE(dt) NOT IN (20240101.5,20240505)", ""),
            ("y IN (5,dt)", ""), ("YEAR(d) IN (d,20240505)", ""),
            ("DATE(dt) IN (5,20240505)", "2"), ("d IN (20240101101112,20240505)", "1, 2"),
            ("CAST(d AS DATETIME) IN (20240101,20240505)", "1, 2"),
            ("d IN (20240101.5,dt)", "2"), ("tm IN (20240101101112,dt)", "1"),
            ("COALESCE(d,dt) IN (20240101.5,dt)", "2"),
            ("d IN (CAST(20240101 AS nadb variable numeric),20240505)", "1, 2"),
            ("(SELECT d) IN (CAST(20240101 AS nadb variable numeric),20240505)", "1, 2"),
        ] {
            db.ok(&format!("UPDATE v SET hit=1 WHERE {cond}"));
            assert_eq!(db.q("SELECT id FROM v WHERE hit=1 ORDER BY id"), want, "{cond}");
            db.ok("UPDATE v SET hit=0");
        }
        for cond in ["tm IN ('x',5)", "tm IN ('2024-01-01',5)", "d IN (20240101,0x05)"] {
            assert!(db.err(&format!("DELETE FROM v WHERE {cond}")).contains("Incorrect"), "{cond}");
        }
        assert!(db.err("DELETE FROM v WHERE d IN (20240101,'no')").contains("Incorrect"));
        db.ok("DELETE FROM v WHERE y NOT IN (5,dt)");
        assert_eq!(db.q("SELECT id FROM v"), "3");
    }

    #[test]
    fn temporal_write_filters_keep_the_clock() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.ok("CREATE TABLE v (id INT PRIMARY KEY, d DATE, dt DATETIME, s VARCHAR(32), tm TIME, y YEAR, hit INT DEFAULT 0)");
        db.ok("INSERT INTO v (id,d,dt,s,tm,y) VALUES (1,'2024-01-01','2024-01-01 10:11:12','2024-01-01','10:11:12',2024),(2,'2030-12-31','2030-12-31 23:59:59','2030-12-31 23:59:59','-01:00:00',2030)");
        assert_eq!(db.q("SELECT id FROM v WHERE d=s ORDER BY id"), "1, 2");
        for (cond, want) in [
            ("d=s", "1"), ("d=CONCAT(s)", "1"), ("COALESCE(d,dt) > 20240101101112", "2"),
            ("tm < 20240101101112", "2"), ("tm < 0x05", ""),
            ("tm = TIMESTAMP '2024-01-01 10:11:12'", "1"),
            ("tm < DATE '2024-01-01'", "2"), ("y=DATE '2024-01-01'", "1"),
            ("YEAR(d) < TIME(dt)", "1, 2"),
        ] {
            db.ok(&format!("UPDATE v SET hit=1 WHERE {cond}"));
            assert_eq!(db.q("SELECT id FROM v WHERE hit=1 ORDER BY id"), want, "{cond}");
            db.ok("UPDATE v SET hit=0");
        }
        db.ok("DELETE FROM v WHERE d = s");
        assert_eq!(db.q("SELECT id FROM v"), "2");
    }

    #[test]
    fn temporal_comparisons_with_subqueries_and_bytes() {
        let mut db = Db::new();
        db.s.modes = crate::session::mode_bits("");
        db.s.sql_mode = Some(String::new());
        db.s.rare.names = crate::rare::connection("utf8mb4_unicode_ci").unwrap();
        db.ok("CREATE TABLE v (id INT PRIMARY KEY, d DATE, k DATE, tm TIME, y YEAR, dt DATETIME, hit INT DEFAULT 0)");
        db.ok("INSERT INTO v (id,d,k,tm,y,dt) VALUES (1,'2024-01-01','2024-05-13','20:00:00',2001,'2024-01-01 00:00:00'),(2,'2024-05-05','2001-03-02','00:00:00',0,'2024-05-05 01:02:03')");
        let mut wrong = Vec::new();
        for (cond, want) in [
            ("tm > (SELECT '2024-01-01')", ""), ("NULLIF(d,k) > tm", ""),
            ("NULLIF(d,k) <> (SELECT 20240101)", "2"), ("TIME(dt) < 0x05", ""),
            ("y = tm", "2"), ("dt = CAST(20240101 AS nadb variable numeric)", ""),
        ] {
            db.ok(&format!("UPDATE v SET hit=1 WHERE {cond}"));
            let got = db.q("SELECT id FROM v WHERE hit=1 ORDER BY id");
            if got != want { wrong.push((cond, got, want)); }
            db.ok("UPDATE v SET hit=0");
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn dates_next_to_mixed_values() {
        let d = Db::new();
        d.ok("CREATE TABLE e (id INT PRIMARY KEY, d DATE, dt DATETIME, s VARCHAR(30), KEY (d))");
        d.ok("INSERT INTO e VALUES (1, '2026-01-15', '2026-01-15 10:00:00', '2026-01-15 16:15:41'), (2, '2026-01-16', '2026-01-16 00:00:00', 'nodate'), (3, '2026-01-14', NULL, '2026-01-14')");
        for (cond, want) in [
            // What differs by row is compared by its day, a constant with its time.
            ("d < COALESCE('2026-01-15 16:15:41', d)", "3"),
            ("d = COALESCE('2026-01-15 16:15:41', d)", "1"),
            ("d < '2026-01-15 16:15:41'", "1, 3"),
            ("d < CONCAT('2026-01-15', ' 16:15:41')", "1, 3"),
            ("d = s", "1, 3"),
            ("d < s", ""),
            ("d < dt", "1"),
            ("d > COALESCE('nodate', d)", "1, 2, 3"),
            ("d < IF(1, 'nodate', d)", ""),
            // A list of numbers.
            ("d IN (20260115, 5)", "1"),
            ("d NOT IN (20260115, 5)", "2, 3"),
            ("d IN (20260115, 20260231)", "1"),
            ("d IN (20260115, 0)", "1"),
            ("d IN (20260115, 20260116, NULL)", "1, 2"),
            ("d IN ('2026-01-15', 20260116, NULL)", "1, 2"),
            ("d IN (20260115, '2026-01-16', 5)", "1, 2"),
            ("dt IN (20260116, 20260115100000)", "1, 2"),
            // Typed literals, wherever an expression is.
            ("d = DATE '2026-01-15' OR dt BETWEEN TIMESTAMP '2026-01-16 00:00:00' AND TIMESTAMP '2026-01-17 00:00:00'", "1, 2"),
        ] {
            assert_eq!(d.q(&format!("SELECT id FROM e WHERE {} ORDER BY id", cond)), want, "{}", cond);
        }
        assert!(d.q("SELECT id FROM e WHERE d < CONCAT('no', 'date')").contains("Incorrect DATE value: 'nodate'"));
        assert_eq!(d.q("SELECT CONVERT_TZ(DATE '1970-01-01', '+00:00', '+05:45'), CONVERT_TZ('1970-01-01 00:00:01', '+00:00', '+05:45'), HOUR(TIME '10:11:12'), DATE '2026-01-01' + INTERVAL 1 DAY"), "1970-01-01 00:00:00|1970-01-01 05:45:01|10|2026-01-02");
        assert_eq!(d.q("SELECT TIMESTAMPDIFF(SECOND, '1970-01-01', CONVERT_TZ('1970-01-01', '+00:00', '+05:45'))"), "0");
        for (sql, want) in [("DATE '2026-02-31'", "DATE"), ("DATE '2026-01-02 10:00:00'", "DATE"), ("TIME 'zz'", "TIME"), ("TIMESTAMP '2026-01-02'", "DATETIME")] {
            assert!(crate::parse_script(&format!("SELECT {}", sql)).err().expect(sql).to_string().contains(&format!("Incorrect {} value", want)), "{}", sql);
        }
    }
}
