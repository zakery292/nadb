//! A condition of a strict write must report a failed implicit conversion.
//! Use the ordinary read wrappers so the value is evaluated exactly once,
//! on the selected branch. session::no_zero_divisor then rejects the batch
//! on the first 1292, including for an INSERT ... SELECT.

use super::*;

fn scalar(e: &Expr) -> Option<&Expr> {
    let expr = match e {
        Expr::Func(n, a) if n == subkinds::OF_QUERY => a.first()?,
        _ => e,
    };
    let Expr::Subquery(q) = expr else { return None };
    match q.items.as_slice() {
        [SelItem::Expr(x, _)] if q.union.is_empty() => Some(x),
        _ => None,
    }
}

pub(super) fn number(e: &Expr, sources: &Sources) -> bool {
    date_kind(e, sources).is_none() && !crate::binfn::is_hex(e)
        && (num_kind(e, sources).is_some() || subkinds::is_number(e)
            || matches!(e, Expr::Func(n, _) if n == "year")
            || matches!(scalar(e), Some(Expr::Lit(Lit::Num(_)))))
}

pub(super) fn text(e: &Expr, sources: &Sources) -> bool {
    if date_kind(e, sources).is_some() || members_of(e, sources).is_some() || is_json(e, sources) {
        return false;
    }
    match e {
        _ if scalar(e).is_some() => matches!(scalar(e), Some(Expr::Lit(Lit::Str(_)))),
        // IF, CASE and NULLIF can supply the original typed value
        // even where their result metadata is text. Do not re-read
        // an ENUM label or a formatted temporal value as a DOUBLE.
        Expr::Case { .. } | Expr::Cast { .. } => false,
        Expr::Func(n, args) if n == crate::eval::OF_COLLATION => matches!(args.first(), Some(Expr::Lit(Lit::Str(_)))),
        Expr::Func(n, args) if n == "if" => args.iter().skip(1).all(|v| matches!(v, Expr::Lit(Lit::Str(_)))),
        Expr::Func(n, _) if matches!(n.as_str(), "nullif" | "ifnull" | "coalesce" | "least" | "greatest") => false,
        _ => reads_text(e, sources),
    }
}

/// A TEXT or BLOB column: MySQL reads a number from it without a word of what
/// is none. (Of a TINYBLOB nobody knows here that it is no VARBINARY(255).)
pub(super) fn silent(x: &Expr, sources: &Sources) -> bool {
    let Some((s, i)) = Some(x).filter(|x| matches!(x, Expr::Col(..))).and_then(|x| cell_of(x, sources)) else { return false };
    matches!(sources[s].def.columns[i].kind, Kind::Text { max_chars: None, members: None, fixed: false, .. } | Kind::Bytes { max: None | Some(65_535 | 16_777_215), fixed: false })
}

fn check(x: Expr, sources: &Sources) -> Expr {
    if text(&x, sources) && !silent(&x, sources) {
        Expr::Func(crate::eval::READ_AS_DOUBLE.into(), vec![x])
    } else {
        x
    }
}

/// A truth test requests a number, including under NOT. Keep the check
/// inside each branch so a temporal or ENUM result uses its own digits.
pub(super) fn truth(e: Expr, sources: &Sources) -> Expr {
    let on = |x| truth(x, sources);
    let bx = |x: Box<Expr>| Box::new(on(*x));
    match e {
        Expr::Binary(o, a, b) if matches!(o.as_str(), "and" | "or" | "xor") => Expr::Binary(o, bx(a), bx(b)),
        Expr::Unary("not", x) => Expr::Unary("not", bx(x)),
        Expr::Func(n, a) if n == "if" => Expr::Func(n, a.into_iter().map(on).collect()),
        Expr::Case { operand, arms, otherwise } => {
            let searched = operand.is_none();
            let arms = arms.into_iter().map(|(w, v)| (if searched { on(w) } else { w }, on(v))).collect();
            Expr::Case { operand, arms, otherwise: otherwise.map(bx) }
        }
        x => check(x, sources),
    }
}

/// A constant expression may be stored in a field for the comparison.
/// A variable and a subquery that reads another table are row inputs.
pub(super) fn constant(x: &Expr) -> bool {
    let mut fixed = true;
    walk(scalar(x).unwrap_or(x), &mut |e| {
        fixed &= !matches!(e, Expr::Col(..) | Expr::Subquery(_) | Expr::Star)
            && !matches!(e, Expr::Func(n, _) if n == crate::eval::OF_COLLATION);
    });
    fixed
}

/// A YEAR field converts a constant with a valid year prefix before
/// the numeric comparison. A computed invalid string still needs a read.
pub(super) fn year_bound(x: &Expr, other: &Expr, sources: &Sources) -> bool {
    if !whole::is_year(other, sources) || !constant(x) {
        return false;
    }
    let mut simple = true;
    walk(x, &mut |e| simple &= matches!(e, Expr::Lit(_))
        || matches!(e, Expr::Func(n, _) if matches!(n.as_str(), "if" | "left" | "concat")));
    if !simple {
        return true;
    }
    let Ok(Value::Text(t)) = crate::eval::eval(x, &|_, _| None, &mut Ctx::default()) else { return true };
    years::year(&Expr::Lit(Lit::Str(t))).is_some()
}

/// A variable is read as a number at execution. Preserve its origin
/// until the type of the comparison is known. If one bound has already
/// established a field comparison, use the ordinary field conversion.
pub(super) fn variable_read(args: &[&Expr], op: &str, sources: &Sources) -> bool {
    let year = |x: &&Expr| whole::is_year(x, sources);
    if op != "between" {
        return args.iter().any(year);
    }
    // INSERT ... SELECT folds the variable in a range as part of
    // the read. DELETE and UPDATE convert it while inspecting rows.
    if INSERT_SELECT.get() {
        return false;
    }
    let [probe, lo, hi] = args else { return false };
    if year(probe) {
        return years::year(lo).is_none() && years::year(hi).is_none();
    }
    args.iter().any(|x| date_kind(scalar(x).unwrap_or(x), sources).is_some())
        && args.iter().any(|x| number(x, sources) && !constant(x))
}

/// BETWEEN chooses one comparison for the three operands. Capture a
/// numeric text read before a date conversion replaces it with zero.
/// A temporal or YEAR field can absorb a constant bound first.
pub(super) fn range(probe: &mut Expr, lo: &mut Expr, hi: &mut Expr, sources: &Sources) {
    let all = [&*probe, &*lo, &*hi];
    if !all.iter().any(|x| number(x, sources)) {
        return;
    }
    let field = (matches!(probe, Expr::Col(..)) || matches!(scalar(probe), Some(Expr::Col(..))))
        && (date_kind(probe, sources).is_some() || whole::is_year(probe, sources));
    let year = whole::is_year(probe, sources);
    let row_number = [&*lo, &*hi].iter().any(|x| number(x, sources) && !constant(x));
    if year {
        for x in [lo, hi] {
            if text(x, sources) && !year_bound(x, probe, sources) {
                *x = check(std::mem::replace(x, Expr::Lit(Lit::Null)), sources);
            }
        }
        return;
    }
    for x in [probe, lo, hi] {
        if field && (constant(x) || !row_number && matches!(x, Expr::Func(n, _) if n == crate::eval::OF_COLLATION)) {
            continue;
        }
        if text(x, sources) {
            *x = check(std::mem::replace(x, Expr::Lit(Lit::Null)), sources);
        }
    }
}

pub(super) fn text_fallback(x: &Expr) -> bool {
    matches!(x, Expr::Func(n, a) if matches!(n.as_str(), "coalesce" | "ifnull")
        && a.iter().any(|v| matches!(v, Expr::Lit(Lit::Str(_)))))
}

/// A constant text in a temporal comparison is read like a literal.
/// Evaluate it with this execution's context. Preserve typed dates,
/// row inputs, non-deterministic functions and expressions with effects.
pub(super) fn temporal_texts(e: Expr, sources: &Sources, ctx: &mut Ctx) -> Expr {
    if !STRICT_WRITE.get() { return e; }
    let ctx = std::cell::RefCell::new(ctx);
    map_all(&e, &|node| {
        let (members, kind) = match node {
            Expr::Func(n, a) if matches!(n.as_str(), "nullif" | "coalesce" | "ifnull" | "greatest" | "least") =>
                (a, a.iter().find_map(|v| date_kind(v, sources))?),
            Expr::In { e, list, .. } => (list, date_kind(e, sources)?),
            _ => return None,
        };
        let mut result = None;
        for (i, x) in members.iter().enumerate() {
            if matches!(x, Expr::Lit(_) | Expr::Col(..)) || date_kind(x, sources).is_some()
                || matches!(x, Expr::Cast { ty, .. } if ty.starts_with("nadb "))
                || !is_steady(x) || !join::pure(x) || is_json(x, sources) {
                continue;
            }
            let mut c = ctx.borrow_mut();
            if join::may_fail(x, &c) { continue; }
            if let Some(Value::Text(t)) = fixed(x, &kind, sources, &mut c) {
                result.get_or_insert_with(|| members.clone())[i] = Expr::Lit(Lit::Str(t));
            }
        }
        let args = result?;
        Some(match node {
            Expr::Func(n, _) => Expr::Func(n.clone(), args),
            Expr::In { e, not, .. } => Expr::In { e: e.clone(), list: args, not: *not },
            _ => unreachable!(),
        })
    })
}

/// Against a calendar field, a DATETIME argument makes LEAST and
/// GREATEST compare moments. An invalid input fails even if it would
/// lose. A NULL left operand can skip the right side except for <=>.
pub(super) fn datetime_extremum(field: &Expr, other: &Expr, sources: &Sources, skip_null: bool) -> Option<(Expr, Expr)> {
    if !matches!(field, Expr::Col(..)) || !matches!(date_kind(field, sources), Some(Kind::Date | Kind::DateTime { .. })) {
        return None;
    }
    let Expr::Func(n, args) = other else { return None };
    if !matches!(n.as_str(), "least" | "greatest") { return None; }
    let args: Vec<_> = args.iter().map(|x| match x {
        Expr::Cast { ty, e } if ty == "char" => e.as_ref(),
        _ => x,
    }).collect();
    let stamp = |x: &Expr| matches!(x, Expr::Col(..)) && matches!(date_kind(x, sources), Some(Kind::DateTime { .. }));
    if !args.iter().any(|x| stamp(x)) || args.iter().all(|x| stamp(x))
        || !args.iter().all(|x| stamp(x) || text(x, sources) || number(x, sources) || crate::binfn::is_hex(x)) {
        return None;
    }
    let op = if n == "greatest" { crate::dates::STRICT_GREATEST_DATETIME } else { crate::dates::STRICT_LEAST_DATETIME };
    let mut result = Expr::Func(op.into(), args.into_iter().cloned().collect());
    if skip_null {
        let missing = Expr::Is { e: Box::new(field.clone()), what: Lit::Null, not: false };
        result = Expr::Func("if".into(), vec![missing, Expr::Lit(Lit::Null), result]);
    }
    let field = Expr::Func(crate::dates::FIT.into(), vec![field.clone(), Expr::Lit(Lit::Num("6".into())), Expr::Lit(Lit::Null)]);
    Some((field, result))
}
