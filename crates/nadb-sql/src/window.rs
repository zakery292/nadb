//! Window functions: `f(...) OVER (PARTITION BY ... ORDER BY ... frame)`.
//!
//! A SELECT that uses them runs in three steps. An inner SELECT reads and
//! groups the rows and gives every expression the windows and the rest need.
//! The windows are worked out over those rows, a column each. An outer SELECT
//! then reads the result as a table, for the expressions around the windows,
//! DISTINCT, ORDER BY and LIMIT.

use super::*;

/// The parser's forms: OVER(call, spec); SPEC(name or NULL, PARTITION(...),
/// ORDER(expr, descending, ...), FRAME(unit, start, n, end, n) or NULL).
pub(crate) const OVER: &str = "\u{1}over";
pub(crate) const SPEC: &str = "\u{1}window";
pub(crate) const PART: &str = "\u{1}partition";
pub(crate) const ORDER: &str = "\u{1}order";
pub(crate) const FRAME: &str = "\u{1}frame";

/// Functions that exist only with OVER.
pub(crate) const ONLY: &[&str] = &["row_number", "rank", "dense_rank", "percent_rank", "cume_dist", "ntile", "lag", "lead", "first_value", "last_value", "nth_value"];
/// Aggregates that also take it.
pub(crate) const ALSO: &[&str] = &["count", "sum", "avg", "min", "max", "std", "stddev", "stddev_pop", "stddev_samp", "variance", "var_pop", "var_samp", "json_arrayagg", "json_objectagg", "bit_and", "bit_or", "bit_xor"];

pub(super) const TABLE: &str = "\u{1}w";

/// The name of the first window function in `e`.
fn first(e: &Expr) -> Option<&str> {
    let mut found = None;
    walk(e, &mut |x| {
        if let (None, Expr::Func(n, a)) = (found, x) {
            if n == OVER {
                found = match a.first() {
                    Some(Expr::Func(f, _)) => Some(f.as_str()),
                    _ => Some("?"),
                };
            }
        }
    });
    found
}

/// Does the SELECT use window functions? An error where they may not stand.
pub(super) fn used(sel: &Select) -> Result<bool, String> {
    let on = sel.joins.iter().filter_map(|j| j.on.as_ref());
    for e in sel.filter.iter().chain(&sel.having).chain(&sel.group_by).chain(on) {
        refuse(e)?;
    }
    Ok(sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if first(e).is_some())) || sel.order_by.iter().any(|(e, _)| first(e).is_some()))
}

pub(super) fn refuse(e: &Expr) -> Result<(), String> {
    first(e).map_or(Ok(()), |f| Err(format!("You cannot use the window function '{}' in this context.", f)))
}

/// `e` with what `f` gives in place of each part it gives something for.
pub(crate) fn replace(e: &Expr, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Expr {
    if let Some(x) = f(e) {
        return x;
    }
    let mut r = |x: &Expr| Box::new(replace(x, f));
    match e {
        Expr::Unary(o, a) => Expr::Unary(o, r(a)),
        Expr::Binary(o, a, b) => Expr::Binary(o.clone(), r(a), r(b)),
        Expr::Func(n, args) => Expr::Func(n.clone(), args.iter().map(|a| *r(a)).collect()),
        Expr::In { e, list, not } => Expr::In { e: r(e), list: list.iter().map(|a| *r(a)).collect(), not: *not },
        Expr::Between { e, lo, hi, not } => Expr::Between { e: r(e), lo: r(lo), hi: r(hi), not: *not },
        Expr::Like { e, pat, not } => Expr::Like { e: r(e), pat: r(pat), not: *not },
        Expr::Is { e, what, not } => Expr::Is { e: r(e), what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => Expr::Case {
            operand: operand.as_ref().map(|o| r(o)),
            arms: arms.iter().map(|(a, b)| (*r(a), *r(b))).collect(),
            otherwise: otherwise.as_ref().map(|o| r(o)),
        },
        Expr::Cast { e, ty } => Expr::Cast { e: r(e), ty: ty.clone() },
        Expr::Json { e, path, unquote } => Expr::Json { e: r(e), path: path.clone(), unquote: *unquote },
        other => other.clone(),
    }
}

/// The inner SELECT's columns, each expression once.
#[derive(Default)]
struct Inner(Vec<Expr>);

impl Inner {
    fn at(&mut self, e: &Expr) -> usize {
        self.0.iter().position(|x| x == e).unwrap_or_else(|| {
            self.0.push(e.clone());
            self.0.len() - 1
        })
    }
}

fn col(kind: char, i: usize) -> Expr {
    Expr::Col(Some(TABLE.into()), format!("\u{1}{}{}", kind, i))
}

/// `e` for the outer SELECT: windows and what the inner one gives as columns.
fn outer(e: &Expr, inner: &mut Inner, wins: &mut Vec<Expr>) -> Expr {
    replace(e, &mut |x| match x {
        Expr::Func(n, _) if n == OVER => {
            let i = wins.iter().position(|w| w == x).unwrap_or_else(|| {
                wins.push(x.clone());
                wins.len() - 1
            });
            Some(col('w', i))
        }
        Expr::Lit(_) | Expr::Keyword(..) | Expr::Star => Some(x.clone()),
        x if first(x).is_none() => Some(col('c', inner.at(x))),
        // (The list is no value of a row.)
        Expr::In { e, list, not } if matches!(list[..], [Expr::Subquery(_)]) => Some(Expr::In { e: Box::new(outer(e, inner, wins)), list: list.clone(), not: *not }),
        _ => None,
    })
}

pub(super) fn select(sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<ResultSet, String> {
    let sources = match &sel.from {
        Some(f) => {
            let v = resolve_sources(f, &sel.joins, cat, s)?;
            ctx.modes = modes_for(&v);
            v
        }
        None => Sources::default(),
    };
    // What is selected, with its titles.
    let mut items: Vec<(Expr, String)> = Vec::new();
    for item in &unjoined(&sel.items, &sources) {
        match item {
            SelItem::Joined(_) => {}
            SelItem::Wild(q) => {
                let before = items.len();
                for src in sources.iter().filter(|x| q.as_ref().is_none_or(|q| crate::fullname::called(&x.binding, q))) {
                    items.extend(src.def.columns.iter().filter(|c| !hidden(&c.name)).map(|c| (Expr::Col(Some(src.binding.clone()), c.name.clone()), c.name.clone())));
                }
                if items.len() == before {
                    return Err(q.as_ref().map_or("SELECT * needs a FROM".into(), |q| format!("Unknown table '{}'", q.replace(crate::query::upsert::OF_DB, "."))));
                }
            }
            SelItem::Expr(e, alias) => {
                let title = alias.clone().unwrap_or_else(|| match e {
                    Expr::Col(_, n) => n.clone(),
                    e => expr_text(e),
                });
                items.push((with_session(e, s), title));
            }
        }
    }
    for e in items.iter().map(|i| &i.0).chain(sel.order_by.iter().map(|o| &o.0)) {
        let mut inside = Ok(());
        walk(e, &mut |x| {
            if matches!(x, Expr::Func(n, a) if n == ORDER && a.iter().any(|v| whole::unstable_order(v, &sources))) {
                inside = Err("ordering IF or CASE with an unstable temporal constant is not supported yet".into());
            }
            if let (true, Expr::Func(_, a)) = (is_agg(x) && inside.is_ok(), x) {
                inside = a.iter().try_for_each(refuse);
            }
        });
        inside?;
    }
    let named = |n: &str| items.iter().find(|i| i.1.eq_ignore_ascii_case(n));
    let group_by: Vec<Expr> = sel
        .group_by
        .iter()
        .map(|g| {
            let item = match g {
                Expr::Lit(Lit::Num(n)) => n.parse::<usize>().ok().and_then(|i| items.get(i.checked_sub(1)?)),
                Expr::Col(None, n) => named(n).filter(|i| !matches!(&i.0, Expr::Col(_, m) if m.eq_ignore_ascii_case(n) && locate(&sources, None, n).is_some())),
                _ => None,
            };
            match item {
                Some((e, t)) if first(e).is_some() => Err(format!("Can't group on '{}'", t)),
                Some((e, _)) => Ok(e.clone()),
                None => Ok(g.clone()),
            }
        })
        .collect::<Result<_, _>>()?;

    let (mut inner, mut wins) = (Inner::default(), Vec::new());
    let out_items: Vec<Expr> = items.iter().map(|(e, _)| outer(e, &mut inner, &mut wins)).collect();
    let order_by: Vec<(Expr, bool)> = sel
        .order_by
        .iter()
        .map(|(e, d)| match e {
            Expr::Lit(_) => (e.clone(), *d),
            Expr::Col(None, n) if named(n).is_some() => (e.clone(), *d),
            e => (outer(&with_session(e, s), &mut inner, &mut wins), *d),
        })
        .collect();
    let plans: Vec<Plan> = wins.iter().map(|w| Plan::new(w, &mut inner, &sources, ctx, s)).collect::<Result<_, _>>()?;

    let grouped = !group_by.is_empty() || inner.0.iter().any(has_agg) || sel.having.as_ref().is_some_and(has_agg);
    let mut bad = None;
    let having = sel.having.as_ref().map(|h| {
        map_cols(h, &mut |q, n| {
            let found = items.iter().find(|(e, t)| t.eq_ignore_ascii_case(n) && q.is_none_or(|q| matches!(e, Expr::Col(p, _) if p.as_ref().is_none_or(|p| called(p, q)))));
            // (A column selected under another name.)
            let found = found.or_else(|| locate(&sources, q, n).and_then(|_| items.iter().find(|(e, _)| same_item(&sources, e, &Expr::Col(q.map(str::to_string), n.to_string())))));
            match found {
                Some((e, t)) if first(e).is_some() => bad = Some(format!("You cannot use the alias '{}' of an expression containing a window function in this context.", t)),
                None if !grouped && !n.starts_with('@') => bad = bad.take().or(Some(unknown_column(q, n, "having clause"))),
                _ => {}
            }
            found.map(|(e, _)| e.clone())
        })
    });
    if let Some(e) = bad {
        return Err(e);
    }
    let (having, extra) = if grouped { (having, None) } else { (None, having) };
    let filter = match (sel.filter.clone(), extra) {
        (Some(a), Some(b)) => Some(Expr::Binary("and".into(), Box::new(a), Box::new(b))),
        (a, b) => a.or(b),
    };
    if inner.0.is_empty() {
        inner.0.push(Expr::Lit(Lit::Num("1".into())));
    }
    let first_step = Select {
        distinct: false,
        items: inner.0.iter().enumerate().map(|(i, e)| SelItem::Expr(e.clone(), Some(format!("\u{1}c{}", i)))).collect(),
        filter,
        group_by,
        having,
        order_by: Vec::new(),
        limit: None,
        offset: 0,
        union: Vec::new(), lock: None, calc: false,
        ..sel.clone()
    };
    let rs = select_from(&first_step, cat, rd, ctx, s)?;
    explain::windowed(plans.iter().any(|p| !p.keys.is_empty()));
    let charge = Arc::new(Charge::default());
    charge.add(rs.rows.len() * plans.len() * (std::mem::size_of::<Value>() + 8))?;

    let mut columns: Vec<ColDef> = rs.columns.iter().enumerate().map(|(i, c)| ColDef { nullable: c.nullable, ..held_column(c.name.clone(), c.kind.clone().unwrap_or_else(|| guess_kind(rs.rows.iter().map(|r| &r[i]), c.mode))) }).collect();
    let mut made: Vec<Vec<Value>> = Vec::new();
    let mut order: Vec<usize> = (0..rs.rows.len()).collect();
    for (i, p) in plans.iter().enumerate() {
        let arg = p.args.first().map(|a| columns[*a].kind.clone());
        let (mut vals, sorted) = p.run(&rs.rows, ctx, &charge)?;
        order = sorted;
        let kind = p.fit(&mut vals, arg);
        // (A count or a rank is never NULL: MySQL's NOT_NULL_FLAG.)
        let never_null = matches!(p.name.as_str(), "count" | "row_number" | "rank" | "dense_rank" | "ntile" | "percent_rank" | "cume_dist");
        columns.push(ColDef { nullable: !never_null, ..held_column(format!("\u{1}w{}", i), kind.unwrap_or_else(|| guess_kind(vals.iter(), p.mode))) });
        made.push(vals);
    }

    let (kept, source) = (rs.columns, rs.charge);
    let mut rows: Vec<Option<Vec<Value>>> = rs.rows.into_iter().map(Some).collect();
    let mut held = Derived { cat: cat.clone(), rows: std::collections::BTreeMap::new(), base: rd, _charges: source.into_iter().chain([charge]).collect(), numbered: false, ids: Vec::new(), values: Vec::new() };
    // (Without an ORDER BY the rows come as the last window sorted them.)
    held.hold(TABLE, columns, order.into_iter().map(|r| {
        let mut row = rows[r].take().unwrap_or_default();
        row.extend(made.iter_mut().map(|m| std::mem::replace(&mut m[r], Value::Null)));
        row
    }));
    let second_step = Select {
        lock_of: Vec::new(),
        distinct: sel.distinct,
        items: out_items.iter().zip(&items).map(|(e, (_, t))| SelItem::Expr(e.clone(), Some(t.clone()))).collect(),
        from: Some(TableRef { db: Some(DERIVED_DB.into()), name: TABLE.into(), alias: Some(TABLE.into()), sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() }),
        joins: Vec::new(),
        filter: None,
        group_by: Vec::new(),
        having: None,
        order_by,
        limit: sel.limit,
        offset: sel.offset,
        union: Vec::new(), lock: None, calc: false, table: None,
    };
    let mut out = select_from(&second_step, &held.cat, &held, ctx, s)?;
    for (c, (e, title)) in out.columns.iter_mut().zip(&items) {
        let from = inner.0.iter().position(|x| x == e).map(|i| &kept[i]).filter(|_| matches!(e, Expr::Col(..)));
        *c = Column { kind: c.kind.clone(), mode: c.mode, whole: c.whole, sort: c.sort, nullable: from.map_or(c.nullable, |f| f.nullable), ..from.cloned().unwrap_or_else(|| Column::computed(String::new())) };
        // (An integer a window gives is shown as a BIGINT.)
        if let (Some(Kind::Int { bits, .. }), None) = (&mut c.kind, from) {
            *bits = 64;
        }
        c.name = title.clone();
        // (Any text: as other computed ones.)
        if matches!((&c.kind, from.is_none()), (Some(Kind::Text { max_chars: None, max_bytes: None, .. }), true)) {
            c.kind = None;
        }
    }
    Ok(out)
}

fn held_column(name: String, kind: Kind) -> ColDef {
    ColDef { name, kind, stamp: false, shown: crate::recast::Shown::default(), nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false }
}

/// A key rows are sorted by: its column, descending, its collation.
struct Key {
    at: usize,
    desc: bool,
    mode: Option<TextMode>,
}

fn by(keys: &[Key], a: &[Value], b: &[Value]) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    for k in keys {
        let (x, y) = (&a[k.at], &b[k.at]);
        let o = match (x.is_null(), y.is_null()) {
            (true, true) => Equal,
            (true, false) => Less,
            (false, true) => Greater,
            _ => crate::eval::compare_in(x, y, k.mode).unwrap_or(Equal),
        };
        if o != Equal {
            return if k.desc { o.reverse() } else { o };
        }
    }
    Equal
}

/// The first of lo..hi for which `before` no longer holds.
fn halve(mut lo: usize, mut hi: usize, before: impl Fn(usize) -> bool) -> usize {
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if before(m) {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    lo
}

/// A row's key as it is compared, worked out once.
enum Form {
    Null,
    Int(i64),
    /// As its collation sees it.
    Text(String),
    Other(Value),
}

/// The keys of every row.
struct Keyed<'a> {
    keys: &'a [Key],
    /// `keys.len()` parts for each row.
    parts: Vec<Form>,
}

impl<'a> Keyed<'a> {
    fn new(keys: &'a [Key], rows: &[Vec<Value>], charge: &Charge) -> Result<Keyed<'a>, String> {
        // A column of integers only, or of texts only, has its own form.
        let all = |k: &Key, f: fn(&Value) -> bool| rows.iter().all(|r| r[k.at].is_null() || f(&r[k.at]));
        let forms: Vec<(bool, bool)> = keys.iter().map(|k| (all(k, |v| matches!(v, Value::Int(_))), all(k, |v| matches!(v, Value::Text(_))))).collect();
        charge.add(rows.len() * keys.len() * std::mem::size_of::<Form>())?;
        let (mut parts, mut held) = (Vec::with_capacity(rows.len() * keys.len()), 0);
        for r in rows {
            for (k, (int, text)) in keys.iter().zip(&forms) {
                parts.push(match &r[k.at] {
                    Value::Null => Form::Null,
                    Value::Int(i) if *int => Form::Int(*i),
                    Value::Text(t) if *text => {
                        let t = crate::eval::text_key(t, k.mode);
                        held += t.capacity();
                        Form::Text(t)
                    }
                    v => {
                        held += row_bytes(std::slice::from_ref(v));
                        Form::Other(v.clone())
                    }
                });
            }
            if held > 1 << 20 {
                charge.add(std::mem::take(&mut held))?;
            }
        }
        charge.add(held)?;
        Ok(Keyed { keys, parts })
    }

    fn cmp(&self, a: usize, b: usize, which: std::ops::Range<usize>) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        let n = self.keys.len();
        for i in which {
            let o = match (&self.parts[a * n + i], &self.parts[b * n + i]) {
                (Form::Null, Form::Null) => Equal,
                (Form::Null, _) => Less,
                (_, Form::Null) => Greater,
                (Form::Int(x), Form::Int(y)) => x.cmp(y),
                (Form::Text(x), Form::Text(y)) => x.cmp(y),
                (Form::Other(x), Form::Other(y)) => crate::eval::compare_in(x, y, self.keys[i].mode).unwrap_or(Equal),
                _ => Equal,
            };
            if o != Equal {
                return if self.keys[i].desc { o.reverse() } else { o };
            }
        }
        Equal
    }
}

#[derive(Clone, Debug)]
enum Bound {
    First,
    Last,
    Current,
    Rows(bool, usize),
    /// Before (true) or after by a value: a number, or (n, unit).
    By(bool, Expr, Option<Expr>),
}

struct Plan {
    name: String,
    /// The call, its arguments naming the inner columns.
    call: Expr,
    args: Vec<usize>,
    /// The number LAG, LEAD, NTILE and NTH_VALUE take.
    n: usize,
    /// PARTITION BY (the first `parts`), then ORDER BY.
    keys: Vec<Key>,
    parts: usize,
    range: bool,
    start: Bound,
    end: Bound,
    kind: Option<Kind>,
    /// What decides MIN and MAX: the column compared and its collation.
    least: Option<Key>,
    /// LAG and LEAD with a default of another type give text.
    text: bool,
    /// The collation of its values.
    mode: Option<TextMode>,
    /// AVG: the scale of its argument's type (AggState::with_scale).
    scale: Option<u8>,
}

impl Plan {
    fn new(w: &Expr, inner: &mut Inner, sources: &Sources, ctx: &mut Ctx, s: &Session) -> Result<Plan, String> {
        let Expr::Func(_, w) = w else { return Err("not a window".into()) };
        let [Expr::Func(name, args), Expr::Func(_, spec)] = &w[..] else { return Err("not a window".into()) };
        let [_, Expr::Func(_, part), Expr::Func(_, order), frame] = &spec[..] else { return Err("not a window".into()) };
        for e in args.iter().chain(part).chain(order) {
            refuse(e)?;
        }
        let key = |e: &Expr, desc: bool, inner: &mut Inner| -> Result<Key, String> {
            if matches!(e, Expr::Lit(Lit::Num(_))) {
                return Err("Window '<unnamed window>': ORDER BY or PARTITION BY uses legacy position indication which is not supported, use expression.".into());
            }
            Ok(Key { mode: crate::eval::expr_mode(e, ctx), at: inner.at(&sort_form(e, sources)), desc })
        };
        let part = part.iter().map(|e| key(e, false, inner)).collect::<Result<Vec<_>, _>>()?;
        let sorts: Vec<(&Expr, bool)> = order.chunks(2).map(|c| (&c[0], matches!(c.get(1), Some(Expr::Lit(Lit::Bool(true)))))).collect();
        // (By a TIMESTAMP: by its moment. An INTERVAL counts on the clock.)
        let stamp = |e: &Expr| super::cell_of(e, sources).is_some_and(|(si, c)| sources[si].def.columns[c].stamp);
        let by_clock = matches!(frame, Expr::Func(_, f) if matches!(f.first(), Some(Expr::Lit(Lit::Str(u))) if u == "range") && f.iter().any(|x| matches!(x, Expr::Func(i, _) if i == crate::parser::INTERVAL)));
        let order = sorts.iter().map(|(e, d)| {
            let k = key(e, *d, inner)?;
            Ok(if stamp(e) && crate::zone::named() && !by_clock { Key { at: inner.at(&crate::zone::moment(e, true)), ..k } } else { k })
        }).collect::<Result<Vec<_>, String>>()?;

        let number = |e: Option<&Expr>, or: usize| match e {
            None => Ok(or),
            Some(Expr::Lit(Lit::Num(n))) => n.parse::<usize>().map_err(|_| format!("Incorrect arguments to {}", name)),
            Some(_) => Err(format!("Incorrect arguments to {}", name)),
        };
        let n = match name.as_str() {
            "ntile" => number(args.first(), 0)?,
            "lag" | "lead" => number(args.get(1), 1)?,
            "nth_value" => number(args.get(1), 0)?,
            _ => 1,
        };
        if n == 0 && matches!(name.as_str(), "ntile" | "nth_value") {
            return Err(format!("Incorrect arguments to {}", name));
        }
        if matches!(name.as_str(), "bit_and" | "bit_or" | "bit_xor") && bit_width(&args[0], sources)?.is_some() {
            return Err(format!("{} of a binary string as window function is not supported yet", name));
        }
        let taken: Vec<Expr> = match name.as_str() {
            "ntile" => Vec::new(),
            "nth_value" => args[..1].to_vec(),
            "lag" | "lead" => args.iter().enumerate().filter(|(i, _)| *i != 1).map(|(_, e)| e.clone()).collect(),
            "sum" | "avg" | "std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp" => args.iter().map(|e| if members_of(e, sources).is_some() { by_number(e, sources) } else { crate::query::number_of_moment(e.clone(), sources, crate::dates::TIME_NUM) }).collect(),
            "bit_and" | "bit_or" | "bit_xor" => args.iter().map(|e| crate::query::number_of_moment(e.clone(), sources, crate::dates::TIME_WHOLE)).collect(),
            _ => args.iter().filter(|e| !matches!(e, Expr::Star)).cloned().collect(),
        };
        let at: Vec<usize> = taken.iter().map(|e| inner.at(e)).collect();
        let call = if matches!(args[..], [Expr::Star]) { Expr::Func(name.clone(), args.clone()) } else { Expr::Func(name.clone(), at.iter().map(|i| Expr::Col(None, i.to_string())).collect()) };
        let least = matches!(name.as_str(), "min" | "max").then(|| Key { mode: crate::eval::expr_mode(&taken[0], ctx), at: inner.at(&sort_form(&taken[0], sources)), desc: name == "max" });

        let mut text = false;
        let mode = taken.first().and_then(|e| crate::eval::expr_mode(e, ctx));
        let scale = match (name.as_str(), taken.first().and_then(|e| crate::query::num_kind(e, sources))) {
            ("avg", Some(Kind::Dec { scale, .. })) => Some(scale),
            _ => None,
        };
        let kind = match name.as_str() {
            "row_number" | "rank" | "dense_rank" | "ntile" => Some(Kind::Int { bits: 64, unsigned: true }),
            "count" => Some(Kind::Int { bits: 64, unsigned: false }),
            "bit_and" | "bit_or" | "bit_xor" => Some(Kind::Int { bits: 64, unsigned: true }),
            "json_arrayagg" | "json_objectagg" => Some(Kind::Json),
            "percent_rank" | "cume_dist" => Some(Kind::Float { single: false, unsigned: false }),
            "sum" | "avg" if members_of(&args[0], sources).is_some() => Some(Kind::Float { single: false, unsigned: false }),
            "lag" | "lead" if taken.len() > 1 && !matches!(taken[1], Expr::Lit(Lit::Null)) => {
                let both = Expr::Func("coalesce".into(), taken.clone());
                let k = date_kind(&both, sources).or_else(|| num_kind(&both, sources));
                text = k.is_none();
                k
            }
            "min" | "max" | "lag" | "lead" | "first_value" | "last_value" | "nth_value" => None,
            _ => made_kind(&Expr::Func(name.clone(), args.clone()), sources),
        };

        let (range, start, end) = match frame {
            Expr::Func(_, f) => {
                let [Expr::Lit(Lit::Str(unit)), Expr::Lit(Lit::Str(a)), an, Expr::Lit(Lit::Str(b)), bn] = &f[..] else { return Err("not a frame".into()) };
                let range = unit == "range";
                let (temporal, numeric) = match sorts[..] {
                    [(e, _)] => {
                        let date = date_kind(e, sources).is_some();
                        (date, !date && num_kind(e, sources).is_some())
                    }
                    _ => (false, false),
                };
                let mut bound = |what: &str, n: &Expr| -> Result<Bound, String> {
                    let wrong = || "Window '<unnamed window>': frame start or end is negative, NULL or of non-integral type".to_string();
                    Ok(match what {
                        "first" => Bound::First,
                        "last" => Bound::Last,
                        "current" => Bound::Current,
                        _ if !range => match n {
                            Expr::Lit(Lit::Num(n)) => Bound::Rows(what == "before", n.parse().map_err(|_| wrong())?),
                            _ => return Err(wrong()),
                        },
                        _ => {
                            let (n, unit) = match n {
                                Expr::Func(f, a) if f == crate::parser::INTERVAL && a.len() == 2 => (&a[0], Some(a[1].clone())),
                                n => (n, None),
                            };
                            if !temporal && !numeric {
                                return Err("Window '<unnamed window>' with RANGE N PRECEDING/FOLLOWING frame requires exactly one ORDER BY expression, of numeric or temporal type".into());
                            }
                            if temporal && unit.is_none() {
                                return Err("Window '<unnamed window>' with RANGE frame has ORDER BY expression of datetime type. Only INTERVAL bound value allowed.".into());
                            }
                            if numeric && unit.is_some() {
                                return Err("Window '<unnamed window>' with RANGE frame has ORDER BY expression of numeric type, INTERVAL bound value not allowed.".into());
                            }
                            if matches!(date_kind(sorts[0].0, sources), Some(Kind::Time { .. })) {
                                return Err("a RANGE frame over a TIME is not supported yet".into());
                            }
                            let v = eval(&with_session(n, s), &|_, _| None, ctx)?;
                            if v.is_null() || compare(&v, &Value::Int(0)) == Some(std::cmp::Ordering::Less) {
                                return Err(wrong());
                            }
                            Bound::By(what == "before", value_lit(&v), unit)
                        }
                    })
                };
                (range, bound(a, an)?, bound(b, bn)?)
            }
            _ => (true, Bound::First, if order.is_empty() { Bound::Last } else { Bound::Current }),
        };
        Ok(Plan { name: name.clone(), call, args: at, n, parts: part.len(), keys: part.into_iter().chain(order).collect(), range, start, end, kind, least, text, mode, scale })
    }

    /// The window's value for every row, and the rows as it sorts them.
    fn run(&self, rows: &[Vec<Value>], ctx: &mut Ctx, charge: &Charge) -> Result<(Vec<Value>, Vec<usize>), String> {
        let used = charge.0.load(Ordering::Relaxed);
        let keyed = Keyed::new(&self.keys, rows, charge)?;
        let mut sorted: Vec<usize> = (0..rows.len()).collect();
        sorted.sort_by(|a, b| keyed.cmp(*a, *b, 0..self.keys.len()));
        let at = &sorted[..];
        let mut out = vec![Value::Null; rows.len()];
        let mut p = 0;
        while p < at.len() {
            let same = |a: usize, b: usize, which| keyed.cmp(at[a], at[b], which) == std::cmp::Ordering::Equal;
            let q = (p + 1..at.len()).find(|i| !same(p, *i, 0..self.parts)).unwrap_or(at.len());
            // Where each row's peers begin and end.
            let mut peers = Vec::with_capacity(q - p);
            let mut a = p;
            while a < q {
                let b = (a + 1..q).find(|i| !same(a, *i, self.parts..self.keys.len())).unwrap_or(q);
                peers.extend(std::iter::repeat_n((a, b), b - a));
                a = b;
            }
            self.part_values(rows, at, p, q, &peers, &mut out, ctx, charge)?;
            p = q;
        }
        drop(keyed);
        // What the values hold stays charged: each is a copy of its own.
        let held: usize = out.iter().map(|v| crate::query::value_bytes(v) - std::mem::size_of::<Value>()).sum();
        charge.sub(charge.0.load(Ordering::Relaxed).saturating_sub(used + held));
        Ok((out, sorted))
    }

    #[allow(clippy::too_many_arguments)]
    fn part_values(&self, rows: &[Vec<Value>], at: &[usize], p: usize, q: usize, peers: &[(usize, usize)], out: &mut [Value], ctx: &mut Ctx, charge: &Charge) -> Result<(), String> {
        let n = q - p;
        // (Charged before the copy is made: a frame may give one long value
        // to every row.)
        let copy = |v: &Value| -> Result<Value, String> {
            charge.add(crate::query::value_bytes(v) - std::mem::size_of::<Value>())?;
            Ok(v.clone())
        };
        let value = |i: usize| copy(&rows[at[i]][self.args[0]]);
        let mut dense = 0;
        for i in p..q {
            let (a, b) = peers[i - p];
            dense += u64::from(a == i);
            out[at[i]] = match self.name.as_str() {
                "row_number" => Value::UInt((i - p + 1) as u64),
                "rank" => Value::UInt((a - p + 1) as u64),
                "dense_rank" => Value::UInt(dense),
                "percent_rank" => Value::Float(if n == 1 { 0.0 } else { (a - p) as f64 / (n - 1) as f64 }),
                "cume_dist" => Value::Float((b - p) as f64 / n as f64),
                "ntile" => {
                    // The first `more` parts hold one row more.
                    let (size, more) = (n / self.n, n % self.n);
                    let i = i - p;
                    Value::UInt(1 + if i < more * (size + 1) { i / (size + 1) } else { more + (i - more * (size + 1)) / size.max(1) } as u64)
                }
                "lag" | "lead" => {
                    let from = if self.name == "lag" { i.checked_sub(self.n).filter(|j| *j >= p) } else { i.checked_add(self.n).filter(|j| *j < q) };
                    match (from, self.args.get(1)) {
                        (Some(j), _) => value(j)?,
                        (None, Some(d)) => copy(&rows[at[i]][*d])?,
                        _ => Value::Null,
                    }
                }
                _ => break,
            };
        }
        if ONLY[..8].contains(&self.name.as_str()) {
            return Ok(());
        }
        let mut sliding = Sliding { front: Vec::new(), back: None, from: p, mid: p, to: p };
        let mut last: Option<((usize, usize), Value)> = None;
        for i in p..q {
            let lo = self.edge(&self.start, true, rows, at, p, q, i, peers[i - p], ctx)?;
            let hi = self.edge(&self.end, false, rows, at, p, q, i, peers[i - p], ctx)?;
            let (lo, hi) = (lo, hi.max(lo));
            let v = match (&last, self.name.as_str()) {
                (Some((f, v)), _) if *f == (lo, hi) => copy(v)?,
                (_, "first_value") => if lo < hi { value(lo)? } else { Value::Null },
                (_, "last_value") => if lo < hi { value(hi - 1)? } else { Value::Null },
                (_, "nth_value") => if self.n <= hi - lo { value(lo + self.n - 1)? } else { Value::Null },
                _ => sliding.value(self, rows, at, lo, hi, ctx, charge)?,
            };
            // (`last` is one copy more, not one per row.)
            out[at[i]] = v.clone();
            last = Some(((lo, hi), v));
        }
        Ok(())
    }

    /// Where the frame of row `i` begins (`start`) or ends (one past).
    #[allow(clippy::too_many_arguments)]
    fn edge(&self, b: &Bound, start: bool, rows: &[Vec<Value>], at: &[usize], p: usize, q: usize, i: usize, peers: (usize, usize), ctx: &mut Ctx) -> Result<usize, String> {
        let here = if start { i } else { i + 1 };
        Ok(match b {
            Bound::First => p,
            Bound::Last => q,
            Bound::Current if self.range => if start { peers.0 } else { peers.1 },
            Bound::Current => here,
            Bound::Rows(true, n) => here.saturating_sub(*n).max(p),
            Bound::Rows(false, n) => here.saturating_add(*n).min(q),
            Bound::By(before, n, unit) => {
                let k = &self.keys[self.parts];
                let key = |j: usize| &rows[at[j]][k.at];
                if key(i).is_null() {
                    return Ok(if start { peers.0 } else { peers.1 });
                }
                // The rows with a key: NULLs are first, or last descending.
                let nulls = halve(p, q, |j| key(j).is_null() != k.desc);
                let (a, z) = if k.desc { (p, nulls) } else { (nulls, q) };
                let less = *before != k.desc;
                let v = match key(i) {
                    Value::Int(x) => Value::Dec(i128::from(*x), 0),
                    Value::UInt(x) => Value::Dec(i128::from(*x), 0),
                    v => v.clone(),
                };
                let to = match unit {
                    Some(u) => Expr::Func(if less { "date_sub" } else { "date_add" }.into(), vec![value_lit(&v), n.clone(), u.clone()]),
                    None => Expr::Binary(if less { "-" } else { "+" }.into(), Box::new(value_lit(&v)), Box::new(n.clone())),
                };
                let to = eval(&to, &|_, _| None, ctx)?;
                if to.is_null() {
                    // (Past the first or last date there is.)
                    return Ok(if *before { a } else { z });
                }
                halve(a, z, |j| {
                    let o = crate::eval::compare_in(key(j), &to, k.mode).unwrap_or(std::cmp::Ordering::Equal);
                    let o = if k.desc { o.reverse() } else { o };
                    o == std::cmp::Ordering::Less || (!start && o == std::cmp::Ordering::Equal)
                })
            }
        })
    }

    /// The values as the column's type has them, and that type.
    fn fit(&self, vals: &mut [Value], arg: Option<Kind>) -> Option<Kind> {
        let kind = self.kind.clone().or(match arg {
            _ if self.text => None,
            Some(Kind::Text { max_chars, max_bytes, mode, cs, .. }) => Some(Kind::Text { max_chars, max_bytes, mode, members: None, cs, fixed: false }),
            k if matches!(self.name.as_str(), "min" | "max" | "lag" | "lead" | "first_value" | "last_value" | "nth_value") => k,
            _ => None,
        });
        for v in vals.iter_mut().filter(|v| !v.is_null()) {
            match (&kind, &mut *v) {
                (_, Value::Json(t)) => *v = Value::Text(std::mem::take(t)),
                (Some(Kind::Float { .. }), x) => *v = x.as_f64().map_or(Value::Null, Value::Float),
                (Some(k @ Kind::Dec { .. }), x) => fit_scale(x, k, &self.call),
                (None, x) if self.text => *v = x.to_text().map_or(Value::Null, Value::Text),
                _ => {}
            }
        }
        kind
    }

    /// The aggregate of one row.
    fn one(&self, rows: &[Vec<Value>], r: usize, ctx: &mut Ctx, charge: &Charge) -> Result<Part, String> {
        if let Some(k) = &self.least {
            return Ok(Part::Best((!rows[r][k.at].is_null()).then_some(r)));
        }
        let mut st = AggState::new(&self.call, None)?.with_scale(self.scale);
        self.add(&mut st, rows, r, ctx, charge)?;
        Ok(Part::Agg(st))
    }

    fn add(&self, st: &mut AggState, rows: &[Vec<Value>], r: usize, ctx: &mut Ctx, charge: &Charge) -> Result<(), String> {
        st.add(&self.call, &|_, n| n.parse::<usize>().ok().and_then(|i| rows[r].get(i).cloned()), r as u64, ctx, charge)
    }

    /// `a` and the rows after it, `b`.
    fn join(&self, a: Part, b: &Part, rows: &[Vec<Value>], charge: &Charge) -> Result<Part, String> {
        Ok(match (a, b) {
            (Part::Agg(mut a), Part::Agg(b)) => {
                a.merge(b.clone(), charge)?;
                Part::Agg(a)
            }
            (Part::Best(a), Part::Best(b)) => Part::Best(match (a, *b) {
                // (Of equals the first; a Key descending sorts the largest first.)
                (Some(x), Some(y)) if by(self.least.as_slice(), &rows[y], &rows[x]) == std::cmp::Ordering::Less => Some(y),
                (a, b) => a.or(b),
            }),
            (a, _) => a,
        })
    }
}

#[derive(Clone)]
enum Part {
    Agg(AggState),
    /// MIN and MAX: the row that holds it.
    Best(Option<usize>),
}

/// The aggregate of a frame that only moves forward, each row added once and
/// removed once: `back` holds rows mid..to together, `front[k]` the rows from
/// mid - 1 - k to mid.
struct Sliding {
    front: Vec<Part>,
    back: Option<Part>,
    from: usize,
    mid: usize,
    to: usize,
}

impl Sliding {
    #[allow(clippy::too_many_arguments)]
    fn value(&mut self, p: &Plan, rows: &[Vec<Value>], at: &[usize], lo: usize, hi: usize, ctx: &mut Ctx, charge: &Charge) -> Result<Value, String> {
        if lo >= self.to {
            *self = Sliding { front: Vec::new(), back: None, from: lo, mid: lo, to: lo };
        }
        while self.to < hi {
            let r = at[self.to];
            match &mut self.back {
                Some(Part::Agg(b)) => p.add(b, rows, r, ctx, charge)?,
                b => {
                    let one = p.one(rows, r, ctx, charge)?;
                    *b = Some(match b.take() {
                        Some(x) => p.join(x, &one, rows, charge)?,
                        None => one,
                    });
                }
            }
            self.to += 1;
        }
        if lo >= self.mid && lo > self.from {
            // The rows of `back` that stay, each with all after it.
            self.front.clear();
            charge.add((self.to - lo) * std::mem::size_of::<Part>())?;
            for r in (lo..self.to).rev() {
                let one = p.one(rows, at[r], ctx, charge)?;
                let with = match self.front.last() {
                    Some(f) => p.join(one, f, rows, charge)?,
                    None => one,
                };
                self.front.push(with);
            }
            charge.sub((self.to - lo) * std::mem::size_of::<Part>());
            (self.mid, self.back) = (self.to, None);
        }
        self.front.truncate(self.mid.saturating_sub(lo));
        self.from = lo;
        let all = match (self.front.last(), &self.back) {
            (Some(f), Some(b)) => p.join(f.clone(), b, rows, charge)?,
            (Some(x), None) | (None, Some(x)) => x.clone(),
            (None, None) => match &p.least {
                Some(_) => Part::Best(None),
                None => Part::Agg(AggState::new(&p.call, None)?.with_scale(p.scale)),
            },
        };
        match all {
            Part::Agg(a) => {
                let v = a.finish(&mut 0, ctx)?;
                charge.add(crate::query::value_bytes(&v) - std::mem::size_of::<Value>())?;
                Ok(v)
            }
            Part::Best(r) => match r {
                Some(r) => {
                    let v = &rows[r][p.args[0]];
                    charge.add(crate::query::value_bytes(v) - std::mem::size_of::<Value>())?;
                    Ok(v.clone())
                }
                None => Ok(Value::Null),
            },
        }
    }
}
