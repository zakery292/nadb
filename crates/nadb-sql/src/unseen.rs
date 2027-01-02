//! What a write through a view may not touch: the columns of the tables
//! under it that the view does not show under their own name.
//!
//! Such a write runs on the table itself, whose columns are all there. So
//! before it does, every name in the statement that is the name of such a
//! column must be PROVEN to be something else: a column the view shows, one
//! of another table, one of the subquery it stands in. What is not proven is
//! refused. A name that no such column has cannot do harm, and is left to
//! what reads the statement anyway.

use crate::ast::{Expr, SelItem, Select, TableRef};
use crate::catalog::Catalog;
use crate::exec::Session;
use crate::fullname::called;
use crate::parser::{NATURAL, USING_LEFT};
use crate::query::{is_agg, unknown_column, walk};
use crate::views::{binding, full_name, title, Through};

/// The tables of one FROM: what each goes by, and its columns (None: not
/// known here, as those of information_schema and of a recursive WITH).
type Scope = Vec<(String, Option<Vec<String>>)>;

pub(crate) struct Unseen<'a> {
    targets: &'a [(String, Through)],
    /// The statement's other tables.
    others: Scope,
    names: Vec<String>,
    cat: &'a Catalog,
    s: &'a Session,
}

fn is(n: &str, all: &[String]) -> bool {
    all.iter().any(|c| c.eq_ignore_ascii_case(n))
}

/// The columns of a table, view or derived table, in no order.
fn known(t: &TableRef, cat: &Catalog, s: &Session) -> Option<Vec<String>> {
    let Some(sub) = t.sub.as_deref() else {
        let full = full_name(t, s);
        let def = cat.get(&full).or_else(|| cat.views.get(&full).map(|v| &v.def))?;
        return Some(def.columns.iter().map(|c| c.name.clone()).collect());
    };
    if t.cols.is_some() {
        return t.cols.clone();
    }
    let mut out = Vec::new();
    for i in &sub.items {
        let SelItem::Wild(of) = i else {
            if let SelItem::Expr(..) = i {
                out.push(title(i));
                continue;
            }
            for t in tables(sub) {
                out.extend(known(t, cat, s)?);
            }
            continue;
        };
        for t in tables(sub).filter(|t| of.as_ref().is_none_or(|q| called(&binding(t), q))) {
            out.extend(known(t, cat, s)?);
        }
    }
    Some(out)
}

fn tables(q: &Select) -> impl Iterator<Item = &TableRef> {
    q.from.iter().chain(q.joins.iter().map(|j| &j.table))
}

fn ambiguous(n: &str, clause: &str) -> String {
    format!("Column '{}' in {} is ambiguous", n, clause)
}

fn unclear(n: &str) -> String {
    format!("the column '{}' without its table, in a write through a view whose table has a column of that name which the view does not show, is not supported yet", n)
}

impl<'a> Unseen<'a> {
    pub fn of<'t>(targets: &'a [(String, Through)], others: impl Iterator<Item = &'t TableRef>, cat: &'a Catalog, s: &'a Session) -> Unseen<'a> {
        let mut names = Vec::new();
        for (_, t) in targets {
            for b in std::iter::once(&t.from).chain(t.joins.iter().map(|j| &j.table)) {
                let Some(def) = cat.get(&full_name(b, s)) else { continue };
                let by = binding(b);
                let shown = |c: &str| t.cols.iter().any(|(n, e)| n.eq_ignore_ascii_case(c) && matches!(e, Expr::Col(Some(q), x) if q.eq_ignore_ascii_case(&by) && x.eq_ignore_ascii_case(c)));
                names.extend(def.columns.iter().filter(|c| !shown(&c.name)).map(|c| c.name.clone()));
            }
        }
        Unseen { targets, others: others.map(|t| (binding(t), known(t, cat, s))).collect(), names, cat, s }
    }

    /// Is `n` the name of a column that must not be reached?
    pub fn has(&self, n: &str) -> bool {
        is(n, &self.names)
    }

    fn view(&self, q: &str) -> Option<&Through> {
        self.targets.iter().find(|(ua, _)| ua.eq_ignore_ascii_case(q)).map(|(_, t)| t)
    }

    /// Does a table under a view go by `q` in what is run?
    fn under(&self, q: &str) -> bool {
        let q = q.rsplit(crate::query::upsert::OF_DB).next().unwrap_or(q);
        self.targets.iter().any(|(_, t)| std::iter::once(&t.from).chain(t.joins.iter().map(|j| &j.table)).any(|b| called(&binding(b), q)))
    }

    /// Whose column `q.n` of the statement itself is: another table's (its
    /// name), or the view's (None). Asked for names that `has` has.
    pub fn home(&self, q: Option<&str>, n: &str, clause: &str) -> Result<Option<String>, String> {
        let unknown = || unknown_column(q, n, clause);
        if let Some(q) = q {
            return match self.view(q) {
                Some(t) => t.col(n).map(|_| None).ok_or_else(unknown),
                // (Who reads the statement takes the table that goes by just
                // this name first: it must not be the view's.)
                None if self.under(q) => Err(unknown()),
                None => match self.others.iter().find(|(b, _)| called(b, q)) {
                    Some((b, all)) if all.as_ref().is_none_or(|all| is(n, all)) => Ok(Some(b.clone())),
                    _ => Err(unknown()),
                },
            };
        }
        let views = self.targets.iter().filter(|(_, t)| t.col(n).is_some()).map(|_| None);
        let others = self.others.iter().filter(|(_, all)| all.as_ref().is_some_and(|all| is(n, all))).map(|(b, _)| Some(b.clone()));
        let mut all = views.chain(others);
        match (all.next(), all.next()) {
            (Some(_), _) | (None, _) if self.others.iter().any(|(_, all)| all.is_none()) => Err(unclear(n)),
            (Some(one), None) => Ok(one),
            (Some(_), Some(_)) => Err(ambiguous(n, clause)),
            (None, _) => Err(unknown()),
        }
    }

    /// An expression of the statement itself.
    pub fn check(&self, e: &Expr, clause: &str) -> Result<(), String> {
        let mut bad = Ok(());
        walk(e, &mut |x| {
            if bad.is_ok() {
                bad = match x {
                    Expr::Col(Some(q), n) if q.starts_with(USING_LEFT) && self.has(n) => Err(unclear(n)),
                    Expr::Col(q, n) if self.has(n) => self.home(q.as_deref(), n, clause).map(|_| ()),
                    Expr::Func(n, _) if n == NATURAL && !self.names.is_empty() => Err("a NATURAL JOIN in a write through a view that does not show all columns of its table under their names is not supported yet".into()),
                    Expr::Subquery(q) | Expr::Exists(q) => self.inside(q, &mut Vec::new(), clause),
                    _ => Ok(()),
                };
            }
        });
        bad
    }

    /// The query of a derived table of the statement.
    pub fn check_table(&self, t: &TableRef) -> Result<(), String> {
        t.sub.as_deref().map_or(Ok(()), |q| self.inside(q, &mut Vec::new(), "field list"))
    }

    /// A query in the statement: what it calls by such a name is its own, or
    /// has the name of another table of the statement before it.
    fn inside(&self, q: &Select, scopes: &mut Vec<Scope>, clause: &str) -> Result<(), String> {
        let mut mine = Scope::new();
        for t in tables(q) {
            if let Some(sub) = &t.sub {
                let around = scopes.len();
                scopes.extend(t.lateral.then(|| mine.clone()));
                let r = self.inside(sub, scopes, clause);
                scopes.truncate(around);
                r?;
            }
            mine.push((binding(t), known(t, self.cat, self.s)));
        }
        // (ON sees the tables up to its own.)
        for (i, j) in q.joins.iter().enumerate() {
            let most = j.groups.iter().map(|g| g.len).max().unwrap_or(1);
            scopes.push(mine[..(i + 1 + most).min(mine.len())].to_vec());
            let r = j.ons().try_for_each(|e| self.names_in(e, scopes, clause));
            scopes.pop();
            r?;
        }
        scopes.push(mine);
        let r = self.parts(q, scopes, clause);
        scopes.pop();
        r?;
        q.union.iter().try_for_each(|(_, m)| self.inside(m, scopes, clause))
    }

    fn parts(&self, q: &Select, scopes: &mut Vec<Scope>, clause: &str) -> Result<(), String> {
        let titles: Vec<String> = q.items.iter().map(title).collect();
        let items = q.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
        for e in items.chain(&q.filter).chain(&q.group_by) {
            self.names_in(e, scopes, clause)?;
        }
        // (There an item's name does, too: alone in ORDER BY, and in HAVING
        // but for its aggregates.)
        let item = |e: &Expr| matches!(e, Expr::Col(None, n) if is(n, &titles));
        for (e, _) in q.order_by.iter().filter(|(e, _)| !item(e)) {
            self.names_in(e, scopes, clause)?;
        }
        if let Some(h) = &q.having {
            let rest = crate::query::window::replace(h, &mut |x| (item(x) || is_agg(x)).then_some(Expr::Star));
            self.names_in(&rest, scopes, clause)?;
            let mut aggs = Vec::new();
            walk(h, &mut |x| if is_agg(x) { aggs.push(x) });
            aggs.into_iter().try_for_each(|a| self.names_in(a, scopes, clause))?;
        }
        Ok(())
    }

    fn names_in(&self, e: &Expr, scopes: &mut Vec<Scope>, clause: &str) -> Result<(), String> {
        let (mut names, mut subs) = (Vec::new(), Vec::new());
        walk(e, &mut |x| match x {
            Expr::Col(q, n) if self.has(n) => names.push((q.as_deref().filter(|q| !q.starts_with(USING_LEFT)), n.as_str())),
            Expr::Subquery(q) | Expr::Exists(q) => subs.push(q),
            _ => {}
        });
        for (q, n) in names {
            let own = |of: &Scope| of.iter().any(|(b, all)| q.is_none_or(|q| called(b, q)) && all.as_ref().is_some_and(|all| is(n, all)));
            if scopes.iter().any(own) {
                continue;
            }
            // (Perhaps one of a table whose columns are not known here.)
            if scopes.iter().flatten().any(|(b, all)| all.is_none() && q.is_none_or(|q| called(b, q))) {
                return Err(unclear(n));
            }
            match self.home(q, n, clause)? {
                Some(_) if q.is_some() => {}
                Some(_) => return Err(unclear(n)),
                // (A subquery's names are not put: it would read the table's
                // column of that name.)
                None if q.is_some_and(|q| self.same(q, n)) => {}
                None => return Err(format!("a subquery with the column '{}' of the view around it, in a write through the view, is not supported yet: the view's table has another one of that name", n)),
            }
        }
        subs.into_iter().try_for_each(|q| self.inside(q, scopes, clause))
    }

    /// Is the view's column `q.n` the table's, and the table called `q` too?
    fn same(&self, q: &str, n: &str) -> bool {
        self.view(q).is_some_and(|t| matches!(t.col(n), Some(Expr::Col(Some(b), c)) if b.eq_ignore_ascii_case(q) && c.eq_ignore_ascii_case(n)))
    }
}
