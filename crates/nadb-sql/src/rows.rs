//! Row values, `(a, b) = (1, 2)` and `(a, b) IN (...)`, what compares with
//! every row of a subquery (ANY, ALL, a row of a subquery), and the
//! statements TABLE and VALUES.
//!
//! The parser takes rows apart: `(a, b) = (1, 2)` is `a = 1 AND b = 2`, so
//! types, collations and indexes work as they do for single values. The
//! columns of a subquery stand in such a condition as places, and [`ROWS`]
//! tests it for each row.

use super::*;
use crate::eval::Ctx;
use crate::query::members::{Answer, From};
use crate::value::Value;
use std::rc::Rc;

/// (how, columns, condition, subquery): the condition for the subquery's
/// rows. `any`: true for one, `all`: true for each, `one`: for its only row
/// (of NULLs, if there is none).
pub(crate) const ROWS: &str = "rows of";
/// `(pattern, escape)`: a LIKE pattern with another escape character, as
/// one with a backslash.
pub(crate) const ESCAPED: &str = "like escape";

/// A place is the subquery itself (what it is decides how it compares) with
/// this in `offset`: PLACE + subquery's number * WIDE + column.
const PLACE: u64 = 1 << 60;
const WIDE: u64 = 1 << 12;

/// The number and the column of a place.
pub(crate) fn place(q: &Select) -> Option<(u64, usize)> {
    let n = q.offset.checked_sub(PLACE)?;
    Some((n / WIDE, (n % WIDE) as usize))
}

/// How many values an expression is; None: a `SELECT *`, not known yet.
fn width(e: &Expr) -> Option<usize> {
    match e {
        Expr::Func(n, a) if n == "row" => Some(a.len()),
        Expr::Subquery(q) if place(q).is_some() => Some(1),
        Expr::Subquery(q) => q.items.iter().all(|i| matches!(i, SelItem::Expr(..))).then_some(q.items.len()),
        _ => Some(1),
    }
}

/// The rows in `e` that something has yet to take apart.
pub(super) fn unread(e: &Expr) -> isize {
    match e {
        Expr::Func(n, a) if n == "row" => 1 + a.iter().map(unread).sum::<isize>(),
        Expr::Subquery(_) => isize::from(width(e).is_some_and(|w| w > 1)),
        _ => 0,
    }
}

fn nowhere<T>(msg: String) -> R<T> {
    Err(ParseError { pos: NOWHERE, msg })
}

fn operand<T>(n: usize) -> R<T> {
    nowhere(format!("Operand should contain {} column(s)", n))
}

/// What is written once and evaluated more than once must give the same.
fn steady(e: &Expr) -> R<()> {
    let mut varies = false;
    crate::query::walk(e, &mut |x| varies |= matches!(x, Expr::Func(n, _) if crate::funcs::varies(n)));
    if varies { nowhere("a function that gives another value each time is not supported yet in such a comparison".into()) } else { Ok(()) }
}

fn not_if(not: bool, e: Expr) -> Expr {
    if not { Expr::Unary("not", Box::new(e)) } else { e }
}

impl Parser<'_> {
    /// Every row was compared with something.
    pub(super) fn rows_read(&self) -> R<()> {
        if self.rows == 0 { Ok(()) } else { operand(1) }
    }

    /// `n` values of `e`: a row's own, or places for a subquery's columns.
    fn values(&mut self, e: Expr, n: usize, subs: &mut Vec<(u64, Expr)>) -> Vec<Expr> {
        self.rows -= isize::from(width(&e).is_some_and(|w| w > 1));
        match e {
            Expr::Func(_, a) => a,
            Expr::Subquery(q) => {
                self.places += 1;
                let id = self.places;
                let out = (0..n as u64).map(|i| Expr::Subquery(Box::new(Select { offset: PLACE + id * WIDE + i, ..(*q).clone() }))).collect();
                subs.push((id, Expr::Subquery(q)));
                out
            }
            e => vec![e],
        }
    }

    /// `l op r`, either side a value, a row or a subquery.
    pub(super) fn compared(&mut self, op: &str, l: Expr, r: Expr) -> R<Expr> {
        let n = match (width(&l), width(&r)) {
            (Some(a), Some(b)) if a != b => return operand(a),
            (Some(n), _) | (_, Some(n)) => n,
            _ => 1,
        };
        if n == 1 {
            return Ok(Expr::Binary(op.into(), Box::new(l), Box::new(r)));
        }
        let mut subs = Vec::new();
        let (l, r) = (self.values(l, n, &mut subs), self.values(r, n, &mut subs));
        let test = self.each(op, l, r)?;
        Ok(subs.into_iter().fold(test, |test, (id, q)| rows_of("one", id, n, test, q)))
    }

    /// The comparison of two rows of the same length.
    fn each(&mut self, op: &str, l: Vec<Expr>, r: Vec<Expr>) -> R<Expr> {
        let pairs: Vec<(Expr, Expr)> = l.into_iter().zip(r).collect();
        if matches!(op, "=" | "<=>" | "<>") {
            let same = if op == "<>" { "=" } else { op };
            let parts = pairs.into_iter().map(|(a, b)| self.compared(same, a, b)).collect::<R<Vec<_>>>()?;
            return Ok(not_if(op == "<>", balanced("and", parts)));
        }
        // a < c OR (a = c AND (b < d OR ...)): the first that differ decide.
        let strict = op.trim_end_matches('=');
        let mut rest: Option<Expr> = None;
        for (a, b) in pairs.into_iter().rev() {
            rest = Some(match rest {
                None => self.compared(op, a, b)?,
                Some(rest) => {
                    steady(&a)?;
                    steady(&b)?;
                    self.rows += unread(&a) + unread(&b);
                    let same = self.compared("=", a.clone(), b.clone())?;
                    let before = self.compared(strict, a, b)?;
                    Expr::Binary("or".into(), Box::new(before), Box::new(Expr::Binary("and".into(), Box::new(same), Box::new(rest))))
                }
            });
        }
        Ok(rest.expect("a row has values"))
    }

    /// `l [NOT] IN (list)`.
    pub(super) fn in_list(&mut self, l: Expr, list: Vec<Expr>, not: bool) -> R<Expr> {
        let n = width(&l);
        if let Some(n) = n {
            if list.iter().any(|x| width(x).is_some_and(|w| w != n)) {
                return operand(n);
            }
        }
        if n.unwrap_or(1) == 1 {
            // (x IN ((SELECT ...)) is a subquery's IN too.)
            if let [q] = list.as_slice() {
                no_limit(q)?;
            }
            return Ok(Expr::In { e: Box::new(l), list, not });
        }
        if list.len() > 1 {
            steady(&l)?;
            self.rows += unread(&l) * (list.len() as isize - 1);
        }
        // Each column is in the list of its values too: that says nothing
        // new, and lets an index narrow the read.
        let mut narrow = Vec::new();
        if let Expr::Func(_, cols) = &l {
            let plain = |x: &Expr| matches!(x, Expr::Func(_, a) if a.iter().all(|v| matches!(v, Expr::Lit(_))));
            if cols.iter().all(|c| matches!(c, Expr::Col(..))) && list.iter().all(plain) {
                for (i, c) in cols.iter().enumerate() {
                    let of = list.iter().filter_map(|x| if let Expr::Func(_, a) = x { Some(a[i].clone()) } else { None }).collect();
                    narrow.push(Expr::In { e: Box::new(c.clone()), list: of, not: false });
                }
            }
        }
        let any = list.into_iter().map(|x| self.compared("=", l.clone(), x)).collect::<R<Vec<_>>>()?;
        self.tall(self.height + any.len().next_power_of_two().ilog2() as usize + 4)?;
        narrow.push(balanced("or", any));
        Ok(not_if(not, balanced("and", narrow)))
    }

    /// `l [NOT] IN (SELECT ...)`.
    pub(super) fn in_subquery(&mut self, l: Expr, sel: Select, not: bool) -> R<Expr> {
        let sel = Expr::Subquery(Box::new(sel));
        let n = width(&l).unwrap_or(1);
        if width(&sel).is_some_and(|w| w != n) {
            return operand(n);
        }
        if n == 1 {
            no_limit(&sel)?;
            return Ok(Expr::In { e: Box::new(l), list: vec![sel], not });
        }
        self.rows += unread(&sel);
        steady(&l)?;
        no_limit(&sel)?;
        let mut subs = Vec::new();
        let l = self.values(l, n, &mut subs);
        let r = self.values(sel, n, &mut subs);
        let (id, q) = subs.pop().expect("the subquery");
        let any = rows_of("any", id, n, self.each("=", l, r)?, q);
        // (The row on the left may be a subquery's too.)
        let test = subs.into_iter().fold(any, |test, (id, q)| rows_of("one", id, n, test, q));
        Ok(not_if(not, test))
    }

    /// ANY, SOME (false) or ALL (true) and a subquery after a comparison.
    pub(super) fn quantifier(&mut self, op: &str) -> R<Option<bool>> {
        let all = self.is_kw("ALL");
        if !(all || self.is_kw("ANY") || self.is_kw("SOME")) || !matches!(self.peek_at(1), Tok::Sym("(")) {
            return Ok(None);
        }
        if op == "<=>" || !self.query_at(2) {
            return self.err("ANY, SOME and ALL take a subquery, after =, <>, <, <=, > or >=");
        }
        self.bump();
        self.bump();
        Ok(Some(all))
    }

    /// `l op ANY (SELECT ...)`, from the SELECT on.
    pub(super) fn quantified(&mut self, op: &str, l: Expr, all: bool) -> R<Expr> {
        let sel = self.subquery()?;
        self.expect_sym(")")?;
        if op == "=" && !all || op == "<>" && all {
            return self.in_subquery(l, sel, all);
        }
        let sel = Expr::Subquery(Box::new(sel));
        if width(&l) != Some(1) && !matches!(l, Expr::Subquery(_)) || width(&sel).is_some_and(|w| w != 1) {
            return operand(1);
        }
        steady(&l)?;
        no_limit(&sel)?;
        let mut subs = Vec::new();
        let r = self.values(sel, 1, &mut subs).remove(0);
        let (id, q) = subs.pop().expect("the subquery");
        Ok(rows_of(if all { "all" } else { "any" }, id, 1, Expr::Binary(op.into(), Box::new(l), Box::new(r)), q))
    }

    /// The pattern of LIKE ... ESCAPE, read up to that word.
    pub(super) fn escape(&mut self, pat: Expr) -> R<Expr> {
        let bad = || nowhere("Incorrect arguments to ESCAPE".into());
        let mut esc = self.expr_unary()?;
        let mut fixed = true;
        crate::query::walk(&esc, &mut |x| fixed &= !matches!(x, Expr::Col(..) | Expr::Subquery(_) | Expr::Exists(_)) && !matches!(x, Expr::Func(n, _) if crate::funcs::varies(n)));
        if fixed && !matches!(esc, Expr::Lit(_)) {
            esc = match crate::eval::eval(&esc, &|_, _| None, &mut crate::eval::Ctx::default()) {
                Ok(v) => match v.to_text() {
                    Some(t) => Expr::Lit(Lit::Str(t)),
                    None => Expr::Lit(Lit::Null),
                },
                Err(_) => return bad(),
            };
        }
        let esc = match esc {
            // (NULL: the backslash.)
            Expr::Lit(Lit::Null) => return Ok(pat),
            Expr::Lit(Lit::Str(t) | Lit::Num(t)) if t.chars().count() <= 1 => t,
            _ => return bad(),
        };
        Ok(match pat {
            _ if esc == "\\" => pat,
            Expr::Lit(Lit::Str(p)) => Expr::Lit(Lit::Str(escaped(&p, esc.chars().next()))),
            pat => Expr::Func(ESCAPED.into(), vec![pat, Expr::Lit(Lit::Str(esc))]),
        })
    }

    /// `TABLE t [ORDER BY ...] [LIMIT ...]`.
    pub(super) fn table_stmt(&mut self) -> R<Select> {
        self.expect_kw("TABLE")?;
        let table = match self.from_ref()? {
            t if t.sub.is_some() && t.shared.is_none() => return self.err("expected a table"),
            t => t,
        };
        let order_by = self.order_by()?;
        let (limit, offset) = self.limit()?;
        Ok(Select { items: vec![SelItem::Wild(None)], from: Some(table), order_by, limit, offset, ..Select::nothing() })
    }

    /// `VALUES ROW(1, 2), ROW(3, 4) [ORDER BY ...] [LIMIT ...]`: a union of
    /// its rows, whose ORDER BY and LIMIT are the first member's here
    /// (select_here puts them round it).
    pub(super) fn values_stmt(&mut self) -> R<Select> {
        self.expect_kw("VALUES")?;
        let mut head: Option<Select> = None;
        loop {
            self.expect_kw("ROW")?;
            self.expect_sym("(")?;
            if matches!(self.peek(), Tok::Sym(")")) {
                return nowhere("Each row of a VALUES clause must have at least one column, unless when used as source in an INSERT statement.".into());
            }
            let mut items = Vec::new();
            loop {
                if self.is_kw("DEFAULT") && matches!(self.peek_at(1), Tok::Sym("," | ")")) {
                    return nowhere("A VALUES clause cannot use DEFAULT values, unless used as a source in an INSERT statement.".into());
                }
                items.push(SelItem::Expr(self.expr()?, Some(format!("column_{}", items.len()))));
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
            let row = Select { items, ..Select::nothing() };
            match &mut head {
                None => head = Some(row),
                Some(h) if h.items.len() != row.items.len() => return nowhere(format!("Column count doesn't match value count at row {}", h.union.len() + 2)),
                Some(h) => h.union.push((SetOp { kind: SetKind::Union, all: true }, row)),
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        let mut head = head.expect("a row");
        self.values = true;
        head.order_by = self.order_by()?;
        (head.limit, head.offset) = self.limit()?;
        Ok(head)
    }
}

/// The ORDER BY of a VALUES statement: MySQL 8.0 reads its columns' names
/// and numbers and sorts nothing by them (measured on 8.0.45; it does sort a
/// union that VALUES is part of, and a derived table).
pub(super) fn unsorted(head: &Select, by: &[(Expr, bool)]) -> R<()> {
    for (e, _) in by {
        let bad = match e {
            Expr::Col(None, n) if head.items.iter().any(|i| matches!(i, SelItem::Expr(_, Some(a)) if a.eq_ignore_ascii_case(n))) => None,
            Expr::Lit(Lit::Num(n)) if n.parse().is_ok_and(|n: usize| (1..=head.items.len()).contains(&n)) => None,
            Expr::Lit(Lit::Num(n)) => Some(n.clone()),
            e => {
                let mut name = None;
                crate::query::walk(e, &mut |x| if let (None, Expr::Col(_, n)) = (&name, x) { name = Some(n.clone()) });
                name
            }
        };
        if let Some(n) = bad {
            return nowhere(format!("Unknown column '{}' in 'order clause'", n));
        }
    }
    Ok(())
}

fn no_limit(q: &Expr) -> R<()> {
    match q {
        Expr::Subquery(q) if q.limit.is_some() => nowhere("This version of MySQL doesn't yet support 'LIMIT & IN/ALL/ANY/SOME subquery'".into()),
        _ => Ok(()),
    }
}

fn rows_of(how: &str, id: u64, n: usize, test: Expr, q: Expr) -> Expr {
    let num = |n: u64| Expr::Lit(Lit::Num(n.to_string()));
    Expr::Func(ROWS.into(), vec![Expr::Lit(Lit::Str(how.into())), num(id), num(n as u64), test, q])
}

/// A LIKE pattern whose escape character is `esc` (None: it has none), with
/// the backslash for it.
pub(crate) fn escaped(p: &str, esc: Option<char>) -> String {
    let mut out = String::with_capacity(p.len() + 4);
    let mut chars = p.chars();
    while let Some(c) = chars.next() {
        // (At the end it stands for itself.)
        let (c, literal) = if Some(c) == esc { (chars.next().unwrap_or(c), true) } else { (c, false) };
        if c == '\\' || literal && matches!(c, '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

thread_local! {
    /// The rows that conditions are being tested for: subquery's number, row.
    static HERE: std::cell::RefCell<Vec<(u64, Vec<Value>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The value a place stands for.
pub(crate) fn value_at((id, col): (u64, usize)) -> Result<Value, String> {
    HERE.with(|h| h.borrow().iter().rev().find(|x| x.0 == id).and_then(|x| x.1.get(col).cloned())).ok_or_else(|| "a row of a subquery is not supported here".into())
}

/// Does it hold a place of subquery `id`? None: with something that is not
/// the same for every row outside.
fn places(e: &Expr, id: u64) -> Option<bool> {
    let (mut mine, mut other) = (false, false);
    crate::query::walk(e, &mut |x| match x {
        Expr::Subquery(q) if place(q).is_some_and(|p| p.0 == id) => mine = true,
        Expr::Subquery(_) | Expr::Exists(_) | Expr::Col(..) => other = true,
        Expr::Func(n, _) if crate::funcs::varies(n) => other = true,
        _ => {}
    });
    if mine && other { None } else { Some(mine) }
}

/// The comparisons that `cond` is made of (all of them hold): each its
/// operator, the value from outside, and the one of the subquery's row.
fn pairs(cond: &Expr, id: u64) -> Option<Vec<(&str, &Expr, &Expr)>> {
    let mut out = Vec::new();
    let mut left = vec![cond];
    while let Some(e) = left.pop() {
        let Expr::Binary(op, a, b) = e else { return None };
        if op == "and" {
            left.extend([&**a, &**b]);
            continue;
        }
        let turned = match op.as_str() {
            "=" | "<>" | "!=" => op.as_str(),
            "<" => ">",
            "<=" => ">=",
            ">" => "<",
            ">=" => "<=",
            _ => return None,
        };
        out.push(match (places(a, id)?, places(b, id)?) {
            (false, true) => (op.as_str(), &**a, &**b),
            (true, false) => (turned, &**b, &**a),
            _ => return None,
        });
    }
    (out.len() == 1 || out.iter().all(|p| p.0 == "=")).then_some(out)
}

type Ev<'a> = dyn Fn(&Expr, &mut Ctx) -> Result<Value, String> + 'a;

fn with_row<T>(id: u64, row: &[Value], f: impl FnOnce() -> T) -> T {
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            HERE.with(|h| h.borrow_mut().pop());
        }
    }
    HERE.with(|h| h.borrow_mut().push((id, row.to_vec())));
    let _leave = Leave;
    f()
}

/// ANY or ALL of the rows of a subquery that is kept, looked up. Outside
/// None: to be asked row by row.
fn looked_up(got: &Answer, id: u64, cond: &Expr, all: bool, ctx: &mut Ctx, ev: &Ev) -> Result<Option<Option<bool>>, String> {
    let Some(pairs) = pairs(cond, id).filter(|p| got.kept && (!all || p.len() == 1) && !p.iter().any(|p| crate::query::may_fail(p.1, ctx))) else { return Ok(None) };
    let modes = pairs.iter().map(|(op, l, r)| crate::eval::mode_of(l, r, op, ctx)).collect::<Result<Vec<_>, _>>()?;
    let what: Vec<&Expr> = pairs.iter().map(|p| p.2).collect();
    let set = got.set(&what, &modes, &mut |e| match e {
        Expr::Subquery(q) => Ok(From::Column(place(q).map_or(0, |p| p.1))),
        e => got.rows.iter().map(|r| with_row(id, r, || ev(e, ctx))).collect::<Result<_, _>>().map(From::Made),
    })?;
    let Some(set) = set else { return Ok(None) };
    let mut x = Vec::with_capacity(pairs.len());
    for p in &pairs {
        x.push(ev(p.1, ctx)?);
    }
    Ok(match x.as_slice() {
        [x] => set.compares(&got.rows, x, pairs[0].0, all),
        x => set.has(&got.rows, x),
    })
}

/// What [`ROWS`] gives: `run` gives the subquery's answer, `ev` the value of
/// the condition for the row that [`value_at`] reads.
pub(crate) fn tested(args: &[Expr], ctx: &mut Ctx, run: &dyn Fn(&Select, &mut Ctx) -> Result<Rc<Answer>, String>, ev: &Ev) -> Result<Option<bool>, String> {
    let [Expr::Lit(Lit::Str(how)), Expr::Lit(Lit::Num(id)), Expr::Lit(Lit::Num(n)), cond, Expr::Subquery(q)] = args else { return Err("not the rows of a subquery".into()) };
    let (id, n): (u64, usize) = (id.parse().unwrap_or(0), n.parse().unwrap_or(1));
    let got = run(q, ctx)?;
    if got.cols != n {
        return Err(format!("Operand should contain {} column(s)", n));
    }
    let mut at = |row: &[Value]| with_row(id, row, || ev(cond, ctx)).map(|v| crate::eval::truth(&v));
    if how == "one" {
        return match got.rows.as_slice() {
            [] => at(&vec![Value::Null; n]),
            [r] => at(r),
            _ => Err("Subquery returns more than 1 row".into()),
        };
    }
    // The answer that one row decides; without one, a NULL makes it NULL.
    let decides = how == "any";
    if got.rows.is_empty() {
        return Ok(Some(!decides));
    }
    if let Some(r) = looked_up(&got, id, cond, !decides, ctx, ev)? {
        return Ok(r);
    }
    let mut at = |row: &[Value]| with_row(id, row, || ev(cond, ctx)).map(|v| crate::eval::truth(&v));
    let mut unknown = false;
    for row in &got.rows {
        match at(row)? {
            Some(x) if x == decides => return Ok(Some(decides)),
            None => unknown = true,
            _ => {}
        }
    }
    Ok(if unknown { None } else { Some(!decides) })
}
