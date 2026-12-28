//! ORDER BY, GROUP BY and HAVING of a column that is selected under another
//! name. As in MySQL a name there is looked for among the titles of the select
//! list first, then among the columns behind its aliases, and only then in the
//! tables. It shows with USING and NATURAL, where a name alone is one of the
//! joined columns: after `SELECT b.id x FROM a LEFT JOIN b USING (id)` ORDER BY
//! id sorts by b.id, not by a.id.

use super::{ambiguous, hidden, is_agg, locate, resolve_sources, same_item, unjoined, window, Sources};
use crate::ast::{Expr, Lit, SelItem, Select};
use crate::catalog::Catalog;
use crate::exec::Session;

/// `sel` with those names written out. None: there are none.
pub(crate) fn select(sel: &Select, cat: &Catalog, s: &Session) -> Result<Option<Select>, String> {
    let renamed = |n: &str| {
        sel.items.iter().any(|i| matches!(i, SelItem::Expr(Expr::Col(_, m), Some(a)) if m.eq_ignore_ascii_case(n) && !a.eq_ignore_ascii_case(n)))
    };
    let alone = |e: &Expr| matches!(e, Expr::Col(None, n) if renamed(n));
    let joined = !sel.joins.is_empty() && sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if !matches!(e, Expr::Col(..) | Expr::Lit(_))));
    let looked = |e: &Expr| alone(e) || (joined || sel.distinct) && !matches!(e, Expr::Col(..) | Expr::Lit(_));
    let having = sel.having.as_ref().is_some_and(|h| {
        let mut any = false;
        super::walk(h, &mut |x| any |= alone(x) || matches!(x, Expr::Col(..)) && !sel.group_by.is_empty());
        any
    });
    let clauses = || sel.group_by.iter().chain(sel.order_by.iter().map(|(e, _)| e));
    let summed = !sel.group_by.is_empty() && sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, Some(_)) if super::has_agg(e)));
    let Some(from) = sel.from.as_ref().filter(|_| having || summed || clauses().any(looked)) else { return Ok(None) };
    // (What is wrong with the tables is told by who reads them.)
    let Ok(sources) = resolve_sources(from, &sel.joins, cat, s) else { return Ok(None) };
    let Some(items) = selected(sel, &sources) else { return Ok(None) };
    let twice = |n: &str, clause: &str| format!("Column '{}' in {} is ambiguous", n, clause);
    let mut out = sel.clone();
    for g in out.group_by.iter_mut() {
        let Expr::Col(None, n) = &*g else {
            if let Some(x) = as_selected(g, &items) {
                *g = x;
            }
            continue;
        };
        // (One of them alone is not taken: GROUP BY goes by the tables.)
        if behind(&items, &sources, n).is_some_and(|x| x.is_none() || ambiguous(&sources, None, n)) {
            return Err(twice(n, "group statement"));
        }
        let of_tables = sources.iter().filter(|x| x.def.column(n).is_some()).count() == 1;
        if !of_tables && matches!(titled(&items, &sources, n), Some(Some(e)) if super::has_agg(&e)) {
            return Err(format!("Can't group on '{}'", n));
        }
    }
    if let Some(h) = &sel.having {
        let mut err = None;
        out.having = Some(window::replace(h, &mut |x| match x {
            // (Inside an aggregate a name is one of the tables'.)
            x if is_agg(x) => {
                let Expr::Func(f, a) = x else { return None };
                let mut of_table = |y: &Expr| {
                    let Expr::Col(None, n) = y else { return None };
                    if ambiguous(&sources, None, n) {
                        err.get_or_insert_with(|| twice(n, "having clause"));
                    }
                    let sum = |e: &Option<Option<Expr>>| matches!(e, Some(Some(e)) if super::has_agg(e));
                    if locate(&sources, None, n).is_none() && sum(&titled(&items, &sources, n)) {
                        err.get_or_insert_with(|| "Invalid use of group function".into());
                    }
                    placed(&sources, y)
                };
                Some(Expr::Func(f.clone(), a.iter().map(|x| window::replace(x, &mut of_table)).collect()))
            }
            // (Which column it is of the group is asked by its name there.)
            Expr::Func(f, _) if f == "grouping" => Some(x.clone()),
            Expr::Col(None, n) => {
                let title = titled(&items, &sources, n);
                let under = if title.is_none() { behind(&items, &sources, n) } else { None };
                // (The column of GROUP BY goes before what is selected.)
                let group = grouped(&sel.group_by, &items, &sources, n);
                if title == Some(None) || under == Some(None) || group == Some(None) {
                    err.get_or_insert_with(|| twice(n, "having clause"));
                }
                // (Neither selected nor grouped, though the group may fix it.)
                if !sel.group_by.is_empty() && title.is_none() && under.is_none() && group.is_none() && locate(&sources, None, n).is_some() {
                    err.get_or_insert_with(|| super::unknown_column(None, n, "having clause"));
                }
                group.or(under).flatten()
            }
            Expr::Col(Some(q), n) if !sel.group_by.is_empty() && locate(&sources, Some(q), n).is_some() => {
                if !items.iter().map(|x| &x.1).chain(&sel.group_by).any(|e| same_item(&sources, e, x)) && !matches!(grouped(&sel.group_by, &items, &sources, n), Some(Some(g)) if same_item(&sources, &g, x)) {
                    err.get_or_insert_with(|| super::unknown_column(Some(q), n, "having clause"));
                }
                None
            }
            _ => None,
        }));
        if let Some(e) = err {
            return Err(e);
        }
    }
    for (e, _) in out.order_by.iter_mut() {
        let Expr::Col(None, n) = &*e else {
            if let Some(x) = as_selected(e, &items) {
                *e = x;
            }
            continue;
        };
        // (A name that two tables have is refused where all are.)
        if ambiguous(&sources, None, n) {
            continue;
        }
        match behind(&items, &sources, n) {
            Some(Some(x)) => *e = x,
            Some(None) => return Err(twice(n, "order clause")),
            None => {}
        }
    }
    Ok(Some(out))
}

/// What is selected, each with its title.
fn selected(sel: &Select, sources: &Sources) -> Option<Vec<(String, Expr)>> {
    let mut items: Vec<(String, Expr)> = Vec::new();
    for i in unjoined(&sel.items, sources) {
        match i {
            SelItem::Expr(Expr::Col(q, n), a) => items.push((a.unwrap_or_else(|| n.clone()), Expr::Col(q, n))),
            SelItem::Expr(e, a) => items.push((a.unwrap_or_default(), e)),
            SelItem::Wild(q) => {
                for src in sources.iter().filter(|x| q.as_ref().is_none_or(|q| super::called(&x.binding, q))) {
                    items.extend(src.def.columns.iter().filter(|c| !hidden(&c.name)).map(|c| (c.name.clone(), Expr::Col(Some(src.binding.clone()), c.name.clone()))));
                }
            }
            SelItem::Joined(_) => return None,
        }
    }
    Some(items)
}

/// The selected expression that `e` of ORDER BY or GROUP BY is, where a name
/// without a table is that with any: `-v` is `-b.v` if that is selected,
/// though v alone may be a.v.
fn as_selected(e: &Expr, items: &[(String, Expr)]) -> Option<Expr> {
    fn names(e: &Expr) -> (Vec<(Option<String>, String)>, Expr) {
        let mut out = Vec::new();
        let rest = window::replace(e, &mut |x| if let Expr::Col(q, n) = x {
            out.push((q.clone(), n.clone()));
            Some(Expr::Star)
        } else {
            None
        });
        (out, rest)
    }
    if matches!(e, Expr::Col(..) | Expr::Lit(_)) {
        return None;
    }
    let (mine, shape) = names(e);
    if mine.iter().all(|x| x.0.is_some()) {
        return None;
    }
    let same = |a: &(Option<String>, String), b: &(Option<String>, String)| a.1.eq_ignore_ascii_case(&b.1) && (a.0.is_none() || b.0.is_none() || a.0 == b.0);
    items.iter().map(|x| &x.1).find(|i| {
        let (theirs, form) = names(i);
        form == shape && theirs.len() == mine.len() && mine.iter().zip(&theirs).all(|(a, b)| same(a, b))
    }).cloned()
}

/// The first name in the select list, WHERE, GROUP BY and (`all`) ORDER BY that
/// is of no table or of several: MySQL tells of it before other faults.
pub(crate) fn told_first(sel: &Select, all: bool, cat: &Catalog, s: &Session) -> Option<String> {
    let sources = resolve_sources(sel.from.as_ref()?, &sel.joins, cat, s).ok()?;
    let title = |n: &str| sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, a) if a.as_deref().or(if let Expr::Col(_, m) = e { Some(m) } else { None }).is_some_and(|a| a.eq_ignore_ascii_case(n))));
    let items = sel.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some((e, "field list")) } else { None });
    let clauses = items.chain(sel.filter.iter().map(|e| (e, "where clause"))).chain(sel.group_by.iter().map(|e| (e, "group statement")));
    clauses.chain(sel.order_by.iter().filter(|_| all).map(|(e, _)| (e, "order clause"))).find_map(|(e, clause)| {
        let mut bad = None;
        super::walk(e, &mut |x| {
            let Expr::Col(q, n) = x else { return };
            let titled = matches!(clause, "group statement" | "order clause") && q.is_none() && title(n);
            if bad.is_some() || n.starts_with('@') || q.as_ref().is_some_and(|q| q.starts_with('\u{1}')) {
                return;
            }
            let two = titled && std::ptr::eq(x, e) && selected(sel, &sources).is_some_and(|i| self::titled(&i, &sources, n) == Some(None));
            if two || ambiguous(&sources, q.as_deref(), n) && !(titled && std::ptr::eq(x, e)) {
                bad = Some(format!("Column '{}' in {} is ambiguous", super::told(q.as_deref(), n), clause));
            } else if locate(&sources, q.as_deref(), n).is_none() && !titled {
                bad = Some(super::unknown_column(q.as_deref(), n, clause));
            }
        });
        bad
    })
}

/// Names of the tables' columns with their tables, but for those a subquery or
/// GROUPING() reads: they are what they are, not titles.
pub(crate) fn whole(e: &Expr, sources: &Sources) -> Expr {
    window::replace(e, &mut |x| match x {
        Expr::Func(f, _) if f == "grouping" => Some(x.clone()),
        x if is_agg(x) => Some(x.clone()),
        Expr::Col(None, _) => placed(sources, x),
        _ => None,
    })
}

/// What has the title `n`, as `super::titled`.
fn titled(items: &[(String, Expr)], sources: &Sources, n: &str) -> Option<Option<Expr>> {
    let mut of = items.iter().filter(|(t, _)| t.eq_ignore_ascii_case(n)).map(|x| &x.1);
    let first = of.next()?;
    if !matches!(first, Expr::Col(..)) {
        return Some(Some(first.clone()));
    }
    let other = of.find(|e| !same_item(sources, first, e));
    Some(match other {
        Some(Expr::Col(..)) => None,
        other => Some(other.unwrap_or(first).clone()),
    })
}

/// The column `n` of GROUP BY, which HAVING names before what is selected.
fn grouped(groups: &[Expr], items: &[(String, Expr)], sources: &Sources, n: &str) -> Option<Option<Expr>> {
    let of: Vec<Expr> = groups
        .iter()
        .map(|g| match g {
            Expr::Lit(Lit::Num(k)) => k.parse::<usize>().ok().and_then(|k| items.get(k.wrapping_sub(1))).map_or_else(|| g.clone(), |x| x.1.clone()),
            // (A column of one table; else what is titled so.)
            Expr::Col(None, a) if sources.iter().filter(|x| x.def.column(a).is_some()).count() != 1 => titled(items, sources, a).flatten().unwrap_or_else(|| g.clone()),
            _ => g.clone(),
        })
        .filter(|e| matches!(e, Expr::Col(_, m) if m.eq_ignore_ascii_case(n)))
        .collect();
    one(of.iter(), sources).map(|e| e.and_then(|e| placed(sources, &e)))
}

/// None: there are none; Some(None): they differ.
fn one<'a>(mut of: impl Iterator<Item = &'a Expr>, sources: &Sources) -> Option<Option<Expr>> {
    let first = of.next()?;
    Some(of.all(|e| same_item(sources, first, e)).then(|| first.clone()))
}

/// A column with its table, so that no title is taken for it.
fn placed(sources: &Sources, e: &Expr) -> Option<Expr> {
    let Expr::Col(q, n) = e else { return None };
    let at = locate(sources, q.as_deref(), n)?;
    let table = &sources[at.0].binding;
    // (Not of two databases' tables of one name.)
    (locate(sources, Some(table), n) == Some(at)).then(|| Expr::Col(Some(table.clone()), n.clone()))
}

/// The selected column `n` whose title is another. None: there is none, or
/// something is titled `n`; Some(None): several that differ.
fn behind(items: &[(String, Expr)], sources: &Sources, n: &str) -> Option<Option<Expr>> {
    if n.starts_with('@') || items.iter().any(|(t, _)| t.eq_ignore_ascii_case(n)) {
        return None;
    }
    let of = items.iter().map(|(_, e)| e).filter(|e| matches!(e, Expr::Col(q, m) if m.eq_ignore_ascii_case(n) && locate(sources, q.as_deref(), m).is_some()));
    one(of, sources)
}
