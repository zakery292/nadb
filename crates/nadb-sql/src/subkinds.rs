//! What a subquery gives, by its type, where it is compared with a date or a
//! time: `tm IN (SELECT s ...)` compares texts, as `tm = s` in a join does,
//! `tm IN (SELECT t3 ...)` times, `i = (SELECT tm ...)` numbers. The type
//! stands beside the subquery (`OF_QUERY`) until `as_dates` has read it.

use super::*;
use crate::parser::rows::{place, ROWS};

/// Around a subquery (or a place in its row): its type, as CAST names it.
pub(super) const OF_QUERY: &str = "of query";
const TEXT: &str = "char";
const NUMBER: &str = "double";
/// The one item is a text written there, (SELECT '10:0'): beside a column
/// MySQL reads it as if it stood in the comparison.
const WRITTEN: &str = "char(0)";

/// The type a mark tells.
pub(super) fn told(e: &Expr) -> Option<Kind> {
    match e {
        Expr::Func(n, a) if n == OF_QUERY => match a.as_slice() {
            [_, Expr::Lit(Lit::Str(ty))] => crate::eval::cast_kind(ty),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn is_text(e: &Expr) -> bool {
    matches!(e, Expr::Func(n, a) if n == OF_QUERY && matches!(a.get(1), Some(Expr::Lit(Lit::Str(t))) if t == TEXT))
}

pub(super) fn is_number(e: &Expr) -> bool {
    matches!(told(e), Some(Kind::Float { .. }))
}

/// A user variable needs its numeric origin before the query is marked.
pub(super) fn scalar_kind(x: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> Option<Kind> {
    let Expr::Subquery(q) = x else { return None };
    let ty = Marks { sources, cat, s }.types(q).into_iter().next()??;
    crate::eval::cast_kind(&ty)
}

/// Without the marks.
pub(super) fn bare(e: Expr) -> Expr {
    let mut any = false;
    walk(&e, &mut |x| any |= matches!(x, Expr::Func(n, _) if n == OF_QUERY));
    if !any {
        return e;
    }
    map_funcs(&e, &|n, a| (n == OF_QUERY).then(|| a[0].clone()))
}

/// The subqueries around an expression whose rows it asks for.
type Rows = Vec<(u64, Vec<Option<String>>)>;

/// `e` with the subqueries that are compared with a date or time marked.
pub(super) fn marked(e: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> Expr {
    if !has_subquery(e) {
        return e.clone();
    }
    Marks { sources, cat, s }.mark(e, &Rows::new())
}

struct Marks<'a> {
    sources: &'a Sources,
    cat: &'a Catalog,
    s: &'a Session,
}

impl Marks<'_> {
    fn mark(&self, e: &Expr, rows: &Rows) -> Expr {
        if !has_subquery(e) {
            return e.clone();
        }
        let e = match e {
            Expr::Func(n, a) if n == ROWS => {
                let (Some(Expr::Lit(Lit::Num(id))), Some(Expr::Subquery(q))) = (a.get(1), a.last()) else { return e.clone() };
                let mut rows = rows.clone();
                rows.push((id.parse().unwrap_or(0), self.types(q)));
                return crate::commontype::children(e, &|x| self.mark(x, &rows));
            }
            e => crate::commontype::children(e, &|x| self.mark(x, rows)),
        };
        match &e {
            Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<=>" | "<>" | "!=" | "<" | "<=" | ">" | ">=") => {
                let [a, b] = self.compared([a, b], rows);
                Expr::Binary(o.clone(), Box::new(a), Box::new(b))
            }
            Expr::In { e: x, list, not } => {
                if let ([Expr::Subquery(q)], true) = (list.as_slice(), date_kind(x, self.sources).is_some()) {
                    // (As MySQL, each SELECT of a UNION by its own type.)
                    if let Some(all) = self.apart(q) {
                        let any = all.into_iter().map(|q| Expr::In { e: x.clone(), list: vec![q], not: false });
                        let any = any.reduce(|a, b| Expr::Binary("or".into(), Box::new(a), Box::new(b))).expect("two");
                        return if *not { Expr::Unary("not", Box::new(any)) } else { any };
                    }
                }
                let mut all = self.compared_all(std::iter::once(&**x).chain(list), rows, matches!(&**x, Expr::Func(n, _) if n == "year"));
                let x = all.remove(0);
                Expr::In { e: Box::new(x), list: all, not: *not }
            }
            Expr::Between { e: x, lo, hi, not } => {
                let [x, lo, hi] = self.compared([x, lo, hi], rows);
                Expr::Between { e: Box::new(x), lo: Box::new(lo), hi: Box::new(hi), not: *not }
            }
            // (Where a number is wanted: (SELECT tm ...) + 0.)
            Expr::Binary(o, a, b) => Expr::Binary(o.clone(), Box::new(self.dated(a, rows)), Box::new(self.dated(b, rows))),
            Expr::Unary(o, a) => Expr::Unary(o, Box::new(self.dated(a, rows))),
            Expr::Func(n, a) if summed(n) || (0..a.len()).any(|i| crate::funcs::number_wanted(n, i).is_some()) => Expr::Func(n.clone(), a.iter().map(|x| self.dated(x, rows)).collect()),
            _ => e,
        }
    }

    /// A subquery that gives a date or time, marked with its type.
    fn dated(&self, x: &Expr, rows: &Rows) -> Expr {
        let ty = self.told_type(x, rows).filter(|t| t != TEXT && t != NUMBER && t != WRITTEN);
        with_type(x.clone(), ty)
    }

    fn told_type(&self, x: &Expr, rows: &Rows) -> Option<String> {
        let Expr::Subquery(q) = x else { return None };
        match place(q) {
            Some((id, c)) => rows.iter().rev().find(|r| r.0 == id).and_then(|r| r.1.get(c).cloned().flatten()),
            None => self.types(q).into_iter().next().flatten(),
        }
    }

    fn compared<const N: usize>(&self, all: [&Expr; N], rows: &Rows) -> [Expr; N] {
        self.compared_all(all.into_iter(), rows, false).try_into().expect("as many")
    }

    /// The sides of a comparison.
    fn compared_all<'e>(&self, all: impl Iterator<Item = &'e Expr>, rows: &Rows, year_list: bool) -> Vec<Expr> {
        let all: Vec<&Expr> = all.collect();
        let types: Vec<Option<String>> = all
            .iter()
            .map(|x| self.told_type(x, rows))
            .collect();
        let column = all.iter().any(|x| matches!(x, Expr::Col(..)));
        let types: Vec<_> = types.into_iter().map(|t| if t.as_deref() == Some(WRITTEN) { (!column).then(|| TEXT.into()) } else { t }).collect();
        let dated = |(x, t): (&&Expr, &Option<String>)| date_kind(x, self.sources).is_some()
            || matches!(x, Expr::Func(n, a) if n == "nullif" && a.first().is_some_and(|v| date_kind(v, self.sources).is_some()))
            || t.as_ref().is_some_and(|t| t != TEXT && t != NUMBER);
        // YEAR's list comparison needs to distinguish a scalar
        // string from an exact number before the marks are removed.
        if !year_list && !all.iter().zip(&types).any(dated) || all.iter().any(|x| is_json(x, self.sources)) {
            return all.into_iter().cloned().collect();
        }
        all.into_iter()
            .zip(types)
            .map(|(x, t)| with_type(x.clone(), t))
            .collect()
    }

    /// The SELECTs of a UNION of one column with more than one type.
    fn apart(&self, q: &Select) -> Option<Vec<Expr>> {
        let all: Vec<&Select> = std::iter::once(q).chain(q.union.iter().map(|m| &m.1)).collect();
        let plain = |q: &&Select| q.items.len() == 1 && q.limit.is_none() && q.offset == 0;
        if all.len() < 2 || !all.iter().all(plain) || !q.union.iter().all(|(o, m)| o.kind == SetKind::Union && m.union.is_empty()) {
            return None;
        }
        let types: Vec<Option<String>> = all.iter().map(|q| self.of_items(q, false).pop().flatten()).collect();
        let alone = |q: &Select| Expr::Subquery(Box::new(Select { union: Vec::new(), order_by: Vec::new(), ..q.clone() }));
        types.windows(2).any(|t| t[0] != t[1]).then(|| all.into_iter().zip(types).map(|(q, t)| with_type(alone(q), t)).collect())
    }

    /// The types of the columns of `q`; None: not known.
    fn types(&self, q: &Select) -> Vec<Option<String>> {
        let mut out = self.of_items(q, q.union.is_empty());
        for (_, m) in &q.union {
            let of = self.of_items(m, false);
            for (i, x) in out.iter_mut().enumerate() {
                // (Of two types a text, as a UNION's column is.)
                *x = match (x.take(), of.get(i).cloned().flatten()) {
                    (Some(a), Some(b)) => Some(if a == b { a } else { together(&a, &b) }),
                    _ => None,
                };
            }
        }
        out
    }

    /// Those of its first SELECT; `alone`: it is no UNION.
    fn of_items(&self, q: &Select, alone: bool) -> Vec<Option<String>> {
        let Some(head) = starless(&Select { union: Vec::new(), ..q.clone() }, self.cat, self.s, &Ctx::default(), self.sources) else { return Vec::new() };
        head.items.iter().map(|i| self.type_of(i, &head, alone)).collect()
    }

    fn type_of(&self, item: &SelItem, q: &Select, alone: bool) -> Option<String> {
        let SelItem::Expr(e, _) = item else { return None };
        match e {
            Expr::Lit(Lit::Str(_)) if alone => return Some(WRITTEN.into()),
            Expr::Lit(Lit::Null) => return None,
            _ => {}
        }
        let one = Select { items: vec![SelItem::Expr(e.clone(), None)], ..q.clone() };
        if let Some(c) = sub_column(&one, self.cat, self.s, &Ctx::default(), self.sources) {
            return type_name(&c);
        }
        // (A column of the rows outside.)
        let Expr::Col(q, n) = e else { return None };
        let (s, c) = locate(self.sources, q.as_deref(), n)?;
        type_name(&Column { kind: Some(self.sources[s].def.columns[c].kind.clone()), ..Column::computed(String::new()) })
    }
}

/// Functions of numbers that `number_wanted` does not name.
fn summed(n: &str) -> bool {
    matches!(n, "sum" | "avg" | "std" | "stddev" | "stddev_pop" | "stddev_samp" | "variance" | "var_pop" | "var_samp" | "abs" | "round" | "floor" | "ceil" | "ceiling" | "truncate" | "mod" | "pow" | "power" | "exp" | "sqrt" | "ln" | "log" | "log2" | "log10" | "sign" | "sec_to_time")
}

fn with_type(x: Expr, ty: Option<String>) -> Expr {
    match ty {
        Some(t) => Expr::Func(OF_QUERY.into(), vec![x, Expr::Lit(Lit::Str(t))]),
        None => x,
    }
}

fn together(a: &str, b: &str) -> String {
    let digits = |t: &str, head: &str| t.strip_prefix(head)?.strip_prefix('(')?.strip_suffix(')')?.parse::<u8>().ok();
    for head in ["time", "datetime"] {
        if let (Some(a), Some(b)) = (digits(a, head), digits(b, head)) {
            return format!("{}({})", head, a.max(b));
        }
    }
    let day = |t: &str| t == "date" || t.starts_with("datetime(");
    if day(a) && day(b) {
        return if a == "date" { b } else { a }.into();
    }
    TEXT.into()
}

fn type_name(c: &Column) -> Option<String> {
    Some(match &c.kind {
        Some(Kind::Date) => "date".into(),
        Some(Kind::DateTime { fsp }) => format!("datetime({})", fsp),
        Some(Kind::Time { fsp }) => format!("time({})", fsp),
        Some(Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year | Kind::Bit { .. }) => NUMBER.into(),
        Some(Kind::Text { .. } | Kind::Bytes { .. } | Kind::Json) => TEXT.into(),
        None if c.whole.is_some() => NUMBER.into(),
        None if c.sort == Sort::Null => return None,
        None => TEXT.into(),
    })
}
