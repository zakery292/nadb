//! Views (M2.5): a stored SELECT read as a table.
//!
//! catalog key = 'V' + name → the definition: who made it, whose rights it
//! reads with, the SELECT as written, and the columns it had then (a `*`
//! means the columns of that day, as in MySQL). A query that names a view
//! is rewritten before it runs: a view that only picks rows and columns is
//! merged into the query, so its table's indexes serve the query's WHERE;
//! any other is read as a derived table.
//!
//! A view that reads one table (or, for an UPDATE, a join) can be written
//! through (M5.3): the write becomes one on that table, the view's columns
//! its expressions, its WHERE added to the statement's; WITH CHECK OPTION
//! makes every row written meet the WHERE (checks::with_view_checks).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ast::{CheckOption, CreateView, Delete, Expr, Insert, Join, Lit, SelItem, Select, Stmt, TableRef, Update};
use crate::catalog::{prefix, Catalog, Reader, TableDef};
use crate::eval::Ctx;
use crate::exec::{Batch, Outcome, Session};
use crate::query::{expr_text, has_agg, map_cols, select, tables_read, walk, window};

/// Views read through views read through views: more than MySQL allows too.
pub(crate) const DEEPEST: usize = 32;

#[derive(Clone, Debug)]
pub struct View {
    /// `db.name`.
    pub name: String,
    /// `user@host`: it reads with this account's rights...
    pub definer: String,
    /// ... unless it is SQL SECURITY INVOKER: with those of who asks.
    pub invoker: bool,
    /// The SELECT as written.
    pub text: String,
    /// Columns were named: `v (a, b)`.
    pub named: bool,
    /// Each `*` of the SELECT, innermost first: the columns there were.
    stars: Vec<Vec<(String, String)>>,
    /// The columns: a table of no rows.
    pub def: Arc<TableDef>,
    /// The CREATE TABLE of `def`.
    shape: String,
    /// The SELECT, its tables with their database.
    pub(crate) select: Select,
    /// WITH ... CHECK OPTION, and ALGORITHM= (0 UNDEFINED, 1 MERGE, 2 TEMPTABLE).
    pub check: CheckOption,
    pub algorithm: u8,
}

impl View {
    /// Does it show the same as `was`, to the same?
    pub fn reads_as(&self, was: &View) -> bool {
        (&self.text, &self.definer, self.invoker, &self.stars) == (&was.text, &was.definer, was.invoker, &was.stars)
    }
}

pub fn view_key(name: &str) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'V');
    k.extend_from_slice(name.as_bytes());
    k
}

fn parse_select(text: &str, db: &str) -> Result<Select, String> {
    match crate::parse_in(text, db).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) {
        Some(Stmt::Select(sel)) => map_refs(&sel, &mut |t| Ok(t.db.is_none().then(|| TableRef { db: Some(db.into()), ..t.clone() }))),
        _ => Err("not a SELECT".into()),
    }
}

impl View {
    #[allow(clippy::too_many_arguments)]
    fn new(name: &str, definer: &str, invoker: bool, named: bool, text: &str, shape: &str, stars: Vec<Vec<(String, String)>>, check: CheckOption, algorithm: u8) -> Result<View, String> {
        let db = name.split_once('.').map_or("", |x| x.0);
        let mut left = stars.iter();
        let select = unstar(&parse_select(text, db)?, &mut |_, _| left.next().cloned().ok_or_else(|| "its columns cannot be read".to_string()))?;
        // (After the `*`: the table of each column. None: a view made before
        // that was kept.)
        let select = match left.next() {
            None => select,
            Some(homes) => {
                let mut at = homes.iter();
                each_column(&select, &mut |_, n| at.next().filter(|h| !h.0.is_empty() && h.1 == n).map(|h| h.0.clone()))?
            }
        };
        // (Its key's name is one that no text can say: lexer.rs.)
        let own = shape.rfind("`\u{1}k`").map_or(shape.to_string(), |i| format!("{}`\u{4}{}", &shape[..i], &shape[i + 2..]));
        let Some(Stmt::CreateTable(ct)) = crate::parse_script(&own).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
            return Err("its columns cannot be read".into());
        };
        // (Every table has a primary key: the last column is only that.)
        let mut def = TableDef::new(&ct, 0, name)?;
        def.columns.pop();
        def.pk.clear();
        if def.columns.len() != select.items.len() {
            return Err("its columns cannot be read".into());
        }
        Ok(View { name: name.into(), definer: definer.into(), invoker, text: text.into(), named, stars, def: Arc::new(def), shape: shape.into(), select, check, algorithm })
    }

    /// Version, two flags, then texts by length: definer, SELECT, columns,
    /// for each `*` how many columns and (table, column) of each, and so the
    /// table of each column that is written (`homes`; not read by a version
    /// before it).
    fn encode(&self) -> Vec<u8> {
        // (Version 3: and the check option, the algorithm.)
        let check = match self.check {
            CheckOption::None => 0,
            CheckOption::Local => 1,
            CheckOption::Cascaded => 2,
        };
        let mut o = vec![3, u8::from(self.invoker), u8::from(self.named), check, self.algorithm];
        let mut put = |s: &str| {
            o.extend_from_slice(&(s.len() as u32).to_be_bytes());
            o.extend_from_slice(s.as_bytes());
        };
        [&self.definer, &self.text, &self.shape].into_iter().for_each(|s| put(s));
        for star in &self.stars {
            put(&star.len().to_string());
            star.iter().for_each(|(t, c)| {
                put(t);
                put(c);
            });
        }
        o
    }

    pub fn decode(name: &str, b: &[u8]) -> Result<View, String> {
        let bad = |e: &str| format!("catalog entry for view {}: {}", name, e);
        let (invoker, named, check, algorithm, rest) = match b {
            [2, invoker, named, rest @ ..] => (invoker, named, 0, 0, rest),
            [3, invoker, named, check, algorithm, rest @ ..] => (invoker, named, *check, *algorithm, rest),
            _ => return Err(bad("of another version")),
        };
        let check = match check {
            1 => CheckOption::Local,
            2 => CheckOption::Cascaded,
            _ => CheckOption::None,
        };
        let (mut rest, mut parts) = (rest, Vec::new());
        while !rest.is_empty() {
            let (n, r) = rest.split_first_chunk::<4>().ok_or_else(|| bad("cut short"))?;
            let n = u32::from_be_bytes(*n) as usize;
            if r.len() < n {
                return Err(bad("cut short"));
            }
            parts.push(String::from_utf8_lossy(&r[..n]).into_owned());
            rest = &r[n..];
        }
        let mut parts = parts.into_iter();
        let mut next = || parts.next().ok_or_else(|| bad("cut short"));
        let (definer, text, shape) = (next()?, next()?, next()?);
        let mut stars = Vec::new();
        while let Ok(n) = next() {
            let n: usize = n.parse().map_err(|_| bad("cut short"))?;
            stars.push((0..n).map(|_| Ok((next()?, next()?))).collect::<Result<Vec<_>, String>>()?);
        }
        View::new(name, &definer, *invoker == 1, *named == 1, &crate::lexer::unguarded(&text), &shape, stars, check, algorithm).map_err(|e| bad(&e))
    }

    fn short(&self) -> &str {
        self.name.split_once('.').map_or(&self.name, |x| x.1)
    }

    /// The SELECT, its tables with their database.
    pub(crate) fn query_text(&self) -> &Select {
        &self.select
    }

    /// SHOW CREATE VIEW.
    pub fn create_sql(&self) -> String {
        let q = |s: &str| format!("`{}`", s.replace('`', "``"));
        let (user, host) = self.definer.rsplit_once('@').unwrap_or((&self.definer, "%"));
        let cols = if self.named { format!(" ({})", self.def.columns.iter().map(|c| q(&c.name)).collect::<Vec<_>>().join(",")) } else { String::new() };
        let algorithm = ["UNDEFINED", "MERGE", "TEMPTABLE"][self.algorithm.min(2) as usize];
        let check = match self.check {
            CheckOption::None => "",
            CheckOption::Local => " WITH LOCAL CHECK OPTION",
            CheckOption::Cascaded => " WITH CASCADED CHECK OPTION",
        };
        format!("CREATE ALGORITHM={} DEFINER={}@{} SQL SECURITY {} VIEW {}{} AS {}{}", algorithm, q(user), q(host), if self.invoker { "INVOKER" } else { "DEFINER" }, q(self.short()), cols, self.text, check)
    }

    fn broken(&self) -> String {
        format!("View '{}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them", self.name)
    }

    /// Its SELECT, if what it reads is still there.
    fn query(&self, cat: &Catalog, s: &Session) -> Result<Select, String> {
        for t in tables_read(&self.select) {
            let full = full_name(t, s);
            if !is_info(&full) && !cat.tables.contains_key(&full) && view_of(cat, &full).is_none() {
                return Err(self.broken());
            }
        }
        if lost(&self.select, &mut Vec::new(), true, cat, s) {
            return Err(self.broken());
        }
        // (CONNECTION_ID(), and the statement that names the view does not say
        // of which connection it is.)
        if s.untold {
            let mut asks = false;
            each_expr(&self.select, &mut |e| asks |= crate::exec::asks_connection(e));
            if asks {
                return Err(crate::triggers::UNTOLD.into());
            }
        }
        if cat.temporary.is_empty() {
            return Ok(self.select.clone());
        }
        // A view never reads a temporary table, whatever hides its own.
        map_refs(&self.select, &mut |t| {
            let full = full_name(t, s);
            Ok(cat.temporary.contains_key(&full).then(|| {
                let db = full.split_once('.').map_or("", |x| x.0);
                TableRef { db: Some(crate::temporary::hidden(db)), ..t.clone() }
            }))
        })
    }
}

/// What a query reads: each table by its name there, and its columns (None:
/// not known here).
type Scope = Vec<(String, Option<Vec<String>>)>;

fn columns_of(t: &TableRef, cat: &Catalog, s: &Session) -> Option<Vec<String>> {
    if let Some(sub) = &t.sub {
        return t.cols.clone().or_else(|| sub.items.iter().all(|i| matches!(i, SelItem::Expr(..))).then(|| sub.items.iter().map(title).collect()));
    }
    let full = full_name(t, s);
    let def = cat.tables.get(&crate::temporary::hidden(&full)).or_else(|| cat.tables.get(&full)).or_else(|| view_of(cat, &full).map(|v| &v.def))?;
    Some(def.columns.iter().map(|c| c.name.clone()).collect())
}

fn is(n: &str, all: &[String]) -> bool {
    all.iter().any(|c| c.eq_ignore_ascii_case(n))
}

/// Does a view's SELECT name a column that is gone? (Looked for where the
/// view stands, it was found in the query around it: DELETE ... WHERE id IN
/// (SELECT id FROM v) deleted by a column of the wrong table.) `scopes`: what
/// each query around `q` reads. `unknown`: does a table whose columns are not
/// known here have any name?
fn lost(q: &Select, scopes: &mut Vec<Scope>, unknown: bool, cat: &Catalog, s: &Session) -> bool {
    lost_name(q, scopes, unknown, cat, s).is_some()
}

/// The first such name, with what stands before it.
fn lost_name(q: &Select, scopes: &mut Vec<Scope>, unknown: bool, cat: &Catalog, s: &Session) -> Option<(Option<String>, String)> {
    let mut mine = Scope::new();
    for t in q.from.iter().chain(q.joins.iter().map(|j| &j.table)) {
        if let Some(sub) = &t.sub {
            let around = scopes.len();
            scopes.extend(t.lateral.then(|| mine.clone()));
            let bad = lost_name(sub, scopes, unknown, cat, s);
            scopes.truncate(around);
            if bad.is_some() {
                return bad;
            }
        }
        mine.push((binding(t), columns_of(t, cat, s).or_else(|| (!unknown).then(|| star_columns(t, cat, s)).flatten())));
    }
    scopes.push(mine);
    let titles: Vec<String> = q.items.iter().map(title).collect();
    let items = q.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
    let read = items.chain(q.joins.iter().flat_map(|j| j.ons())).chain(&q.filter).map(|e| (e, false));
    // (There an item's name does as well.)
    let after = q.group_by.iter().chain(&q.having).chain(q.order_by.iter().map(|o| &o.0)).map(|e| (e, true));
    let bad = read.chain(after).find_map(|(e, named)| {
        let (mut names, mut subs) = (Vec::new(), Vec::new());
        walk(e, &mut |x| match x {
            Expr::Col(t, n) if !n.starts_with('@') => names.push((t, n)),
            Expr::Subquery(q) | Expr::Exists(q) => subs.push(q),
            _ => {}
        });
        let gone = names.iter().find(|(t, n)| {
            // (What USING compares stands for one of several tables.)
            let of = t.as_ref().filter(|t| !t.starts_with(crate::parser::USING_LEFT));
            !(named && t.is_none() && is(n, &titles))
                && !scopes.iter().flatten().any(|(b, all)| of.is_none_or(|t| crate::fullname::called(b, t)) && all.as_ref().map_or(unknown, |all| is(n, all)))
        });
        gone.map(|(t, n)| ((*t).clone(), (*n).clone())).or_else(|| subs.iter().find_map(|q| lost_name(q, scopes, unknown, cat, s)))
    });
    scopes.pop();
    bad.or_else(|| q.union.iter().find_map(|(_, m)| lost_name(m, scopes, unknown, cat, s)))
}

/// The columns of a derived table with a `*` in its list, in no order.
fn star_columns(t: &TableRef, cat: &Catalog, s: &Session) -> Option<Vec<String>> {
    let sub = t.sub.as_deref()?;
    let mut out = Vec::new();
    for i in &sub.items {
        match i {
            SelItem::Expr(..) => out.push(title(i)),
            SelItem::Wild(_) | SelItem::Joined(_) => {
                let of = if let SelItem::Wild(Some(q)) = i { Some(q) } else { None };
                for t in sub.from.iter().chain(sub.joins.iter().map(|j| &j.table)).filter(|t| of.is_none_or(|q| crate::fullname::called(&binding(t), q))) {
                    out.extend(columns_of(t, cat, s).or_else(|| star_columns(t, cat, s))?);
                }
            }
        }
    }
    Some(out)
}

/// May `q` name something of a row around it? `unknown` as in `lost`.
pub fn looks_out(q: &Select, unknown: bool, cat: &Catalog, s: &Session) -> bool {
    lost(q, &mut Vec::new(), unknown, cat, s)
}

/// Writes at each column of a view's SELECT the table that has it now, as
/// MySQL does at CREATE VIEW: in `WHERE id IN (SELECT id FROM p WHERE v > 0)`
/// v stays p's, and is gone when p has none, whatever other table around it
/// has a v. (What several have, or cannot be told, stays as it is written.)
fn bind(q: &mut Select, scopes: &mut Vec<Scope>, cat: &Catalog, s: &Session) {
    let mut mine = Scope::new();
    for t in q.from.iter_mut().chain(q.joins.iter_mut().map(|j| &mut j.table)) {
        let columns = columns_of(t, cat, s);
        if let Some(sub) = &mut t.sub {
            let around = scopes.len();
            scopes.extend(t.lateral.then(|| mine.clone()));
            bind(sub, scopes, cat, s);
            scopes.truncate(around);
        }
        mine.push((binding(t), columns));
    }
    scopes.push(mine);
    let around: Vec<Option<Vec<String>>> = scopes.iter().flatten().map(|x| x.1.clone()).collect();
    let titles: Vec<String> = q.items.iter().map(title).collect();
    let mut one = |e: &mut Expr, named: bool| {
        let was = e.clone();
        *e = map_cols(e, &mut |t, n| {
            if t.is_some() || n.starts_with('@') || named && is(n, &titles) {
                return None;
            }
            let at = scopes.iter().rposition(|of| of.iter().any(|(_, all)| all.as_ref().is_none_or(|all| is(n, all))))?;
            let mut has = scopes[at].iter().filter(|(_, all)| all.as_ref().is_none_or(|all| is(n, all)));
            let (Some((b, Some(_))), None) = (has.next(), has.next()) else { return None };
            let same = scopes[at..].iter().flatten().filter(|(x, _)| x.eq_ignore_ascii_case(b)).count();
            (same == 1).then(|| Expr::Col(Some(b.clone()), n.into()))
        });
        *e = window::replace(e, &mut |x| {
            let mut sub = |q: &Select| {
                let mut q = q.clone();
                bind(&mut q, scopes, cat, s);
                Box::new(q)
            };
            match x {
                Expr::Subquery(q) => Some(Expr::Subquery(sub(q))),
                Expr::Exists(q) => Some(Expr::Exists(sub(q))),
                _ => None,
            }
        });
        *e != was
    };
    for (i, it) in q.items.iter_mut().enumerate() {
        if let SelItem::Expr(e, name) = it {
            // (It is called what was written.)
            if one(e, false) && name.is_none() && !matches!(e, Expr::Col(..)) {
                *name = Some(titles[i].clone());
            }
        }
    }
    for e in q.joins.iter_mut().flat_map(|j| j.ons_mut()).chain(q.filter.iter_mut()) {
        one(e, false);
    }
    // A name that an item has as well (each run on MySQL): in GROUP BY it is
    // the column; in ORDER BY the item if it stands alone, else the column;
    // in HAVING the item, but in an aggregate the column.
    for e in q.group_by.iter_mut() {
        one(e, false);
    }
    let items = |e: &Expr| map_cols(e, &mut |t, n| (t.is_none() && is(n, &titles) && !around.iter().any(|all| all.as_ref().is_none_or(|all| is(n, all)))).then(|| Expr::Col(Some(ITEM.into()), n.into())));
    for (e, _) in q.order_by.iter_mut() {
        if !matches!(e, Expr::Col(None, n) if is(n, &titles)) {
            one(e, false);
            *e = items(e);
        }
    }
    for e in q.having.iter_mut() {
        *e = window::replace(e, &mut |x| {
            crate::query::is_agg(x).then(|| {
                let mut x = x.clone();
                one(&mut x, false);
                items(&x)
            })
        });
        one(e, true);
    }
    scopes.pop();
    for (_, m) in q.union.iter_mut() {
        bind(m, scopes, cat, s);
    }
}

/// The "table" of a name that is an item of the same SELECT, where MySQL puts
/// the item in its place: a column of that name that comes later is not it.
const ITEM: &str = "\u{1}item";

/// `sel` with each column in it given the table `f` says, in one order always.
fn each_column(sel: &Select, f: &mut dyn FnMut(Option<&str>, &str) -> Option<String>) -> Result<Select, String> {
    each_select(sel, &mut |q| {
        let titles: Vec<String> = q.items.iter().map(title).collect();
        let mut one = |e: &mut Expr, items: &[SelItem]| {
            let mut any = false;
            *e = map_cols(e, &mut |t, n| {
                let b = f(t, n)?;
                any = true;
                if b == ITEM {
                    return items.iter().zip(&titles).find_map(|(i, t)| if let SelItem::Expr(e, _) = i { t.eq_ignore_ascii_case(n).then(|| e.clone()) } else { None });
                }
                Some(Expr::Col(Some(b), n.into()))
            });
            any
        };
        for (i, it) in q.items.iter_mut().enumerate() {
            if let SelItem::Expr(e, name) = it {
                if one(e, &[]) && name.is_none() && !matches!(e, Expr::Col(..)) {
                    *name = Some(titles[i].clone());
                }
            }
        }
        for e in q.joins.iter_mut().flat_map(|j| j.ons_mut()).chain(q.filter.iter_mut()).chain(q.group_by.iter_mut()).chain(q.having.iter_mut()).chain(q.order_by.iter_mut().map(|o| &mut o.0)) {
            one(e, &q.items);
        }
        Ok(())
    })
}

/// The table of each column of `sel` ("": as it is written), and its name.
fn homes(sel: &Select, cat: &Catalog, s: &Session) -> Result<Vec<(String, String)>, String> {
    let (mut bound, mut out) = (sel.clone(), Vec::new());
    bind(&mut bound, &mut Vec::new(), cat, s);
    each_column(&bound, &mut |t, n| {
        out.push((t.unwrap_or("").to_string(), n.to_string()));
        None
    })?;
    let mut at = out.iter_mut();
    each_column(sel, &mut |t, _| {
        if let (Some(_), Some(home)) = (t, at.next()) {
            home.0.clear();
        }
        None
    })?;
    Ok(out)
}

/// Why the view cannot be read, if so.
pub fn trouble(v: &View, cat: &Catalog, s: &Session) -> Option<String> {
    v.query(cat, s).and_then(|q| expand_at(&q, cat, s, 1)).err().map(|_| v.broken())
}

/// What an item is called.
pub(crate) fn title(i: &SelItem) -> String {
    match i {
        SelItem::Expr(_, Some(a)) => a.clone(),
        SelItem::Expr(Expr::Col(_, n), None) => n.clone(),
        SelItem::Expr(e, None) => expr_text(e),
        SelItem::Wild(_) | SelItem::Joined(_) => "*".into(),
    }
}

/// `sel` with each `*`, wherever, written out as the columns `f` gives it.
fn unstar(sel: &Select, f: &mut dyn FnMut(&Select, Option<&str>) -> Result<Vec<(String, String)>, String>) -> Result<Select, String> {
    each_select(sel, &mut |q| {
        if q.items.iter().any(|i| !matches!(i, SelItem::Expr(..))) {
            let mut items = Vec::new();
            for i in &q.items {
                match i {
                    SelItem::Wild(w) => items.extend(f(q, w.as_deref())?.into_iter().map(|(t, c)| SelItem::Expr(Expr::Col(Some(t), c), None))),
                    SelItem::Joined(j) => {
                        let all = f(q, None)?;
                        let of = |t: &str| all.iter().filter(|(b, _)| b.eq_ignore_ascii_case(t)).map(|(_, c)| c.clone()).collect();
                        items.extend(j.columns(&of).into_iter().map(|(t, c)| SelItem::Expr(Expr::Col(Some(t), c), None)));
                    }
                    other => items.push(other.clone()),
                }
            }
            q.items = items;
        }
        Ok(())
    })
}

/// The columns a `*` (or `t.*`) stands for today.
fn star(q: &Select, of: Option<&str>, cat: &Catalog, s: &Session) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for t in q.from.iter().chain(q.joins.iter().map(|j| &j.table)) {
        let binding = t.alias.clone().unwrap_or_else(|| t.name.clone());
        if of.is_some_and(|w| !crate::fullname::called(&binding, w)) {
            continue;
        }
        let names: Vec<String> = match &t.sub {
            Some(sub) => sub.items.iter().map(title).collect(),
            None => {
                let full = full_name(t, s);
                if is_info(&full) {
                    return Err("a view with * over information_schema is not supported yet: name the columns".into());
                }
                let def = cat.get(&full).cloned().or_else(|| cat.views.get(&full).map(|v| v.def.clone())).ok_or_else(|| cat.missing(&full))?;
                def.shown().iter().map(|c| c.name.clone()).collect()
            }
        };
        out.extend(names.into_iter().map(|n| (binding.clone(), n)));
    }
    match of {
        Some(w) if out.is_empty() => Err(format!("unknown table '{}'", w)),
        _ => Ok(out),
    }
}

fn empty() -> Select {
    Select { distinct: false, items: Vec::new(), from: None, joins: Vec::new(), filter: None, group_by: Vec::new(), having: None, order_by: Vec::new(), limit: None, offset: 0, union: Vec::new(), lock: None, lock_of: Vec::new(), calc: false }
}

fn full_name(t: &TableRef, s: &Session) -> String {
    format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name)
}

/// The view a view names so, also when a temporary table hides it.
pub fn view_of<'a>(cat: &'a Catalog, full: &str) -> Option<&'a Arc<View>> {
    cat.views.get(full).or_else(|| cat.views.get(&crate::temporary::hidden(full)))
}

fn is_info(full: &str) -> bool {
    full.split_once('.').is_some_and(|(d, _)| crate::infoschema::is_info_schema(d))
}

/// `sel` with every SELECT in it, itself last, changed by `f`.
fn each_select(sel: &Select, f: &mut dyn FnMut(&mut Select) -> Result<(), String>) -> Result<Select, String> {
    let mut out = sel.clone();
    let mut bad = None;
    let mut exprs = |e: &mut Expr, f: &mut dyn FnMut(&mut Select) -> Result<(), String>| {
        let mut any = false;
        walk(e, &mut |x| any |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
        if !any {
            return;
        }
        *e = window::replace(e, &mut |x| {
            let mut sub = |q: &Select| each_select(q, f).unwrap_or_else(|m| {
                bad.get_or_insert(m);
                q.clone()
            });
            match x {
                Expr::Subquery(q) => Some(Expr::Subquery(Box::new(sub(q)))),
                Expr::Exists(q) => Some(Expr::Exists(Box::new(sub(q)))),
                _ => None,
            }
        });
    };
    for i in out.items.iter_mut() {
        if let SelItem::Expr(e, _) = i {
            exprs(e, f);
        }
    }
    for j in out.joins.iter_mut() {
        j.ons_mut().for_each(|e| exprs(e, f));
    }
    for e in out.filter.iter_mut().chain(out.having.iter_mut()).chain(out.group_by.iter_mut()).chain(out.order_by.iter_mut().map(|o| &mut o.0)) {
        exprs(e, f);
    }
    if let Some(m) = bad {
        return Err(m);
    }
    for t in out.from.iter_mut().chain(out.joins.iter_mut().map(|j| &mut j.table)) {
        if let Some(sub) = &t.sub {
            t.sub = Some(Box::new(each_select(sub, f)?));
        }
    }
    for (_, m) in out.union.iter_mut() {
        *m = each_select(m, f)?;
    }
    f(&mut out)?;
    Ok(out)
}

/// `sel` with each table it names, wherever, replaced by what `f` gives.
fn map_refs(sel: &Select, f: &mut dyn FnMut(&TableRef) -> Result<Option<TableRef>, String>) -> Result<Select, String> {
    each_select(sel, &mut |q| {
        for t in q.from.iter_mut().chain(q.joins.iter_mut().map(|j| &mut j.table)).filter(|t| t.sub.is_none()) {
            if let Some(new) = f(t)? {
                *t = new;
            }
        }
        Ok(())
    })
}

/// Does the query name a view?
pub fn named(sel: &Select, cat: &Catalog, s: &Session) -> bool {
    !cat.views.is_empty() && tables_read(sel).iter().any(|t| cat.views.contains_key(&full_name(t, s)))
}

/// `sel` with no view left in it.
pub fn expand(sel: &Select, cat: &Catalog, s: &Session) -> Result<Select, String> {
    expand_at(sel, cat, s, 0)
}

fn expand_at(sel: &Select, cat: &Catalog, s: &Session, depth: usize) -> Result<Select, String> {
    if depth > DEEPEST {
        return Err(format!("views are read through more than {} others", DEEPEST));
    }
    let out = map_refs(sel, &mut |t| {
        let Some(v) = cat.views.get(&full_name(t, s)) else { return Ok(None) };
        if let Some(h) = t.hints.iter().flat_map(|h| &h.names).next() {
            return Err(format!("Key '{}' doesn't exist in table '{}'", h, crate::fullname::shown(t.alias.as_deref().unwrap_or(&t.name))));
        }
        // (The one that is named is told, not one below it.)
        let q = expand_at(&v.query(cat, s)?, cat, s, depth + 1).map_err(|e| if e.starts_with("View '") { v.broken() } else { e })?;
        let binding = t.alias.clone().unwrap_or_else(|| t.name.clone());
        Ok(Some(TableRef { db: None, name: binding.clone(), alias: Some(binding), sub: Some(Box::new(q)), cols: Some(v.def.columns.iter().map(|c| c.name.clone()).collect()), shared: None, lateral: false, hints: Vec::new() }))
    })?;
    let view = sel.from.as_ref().and_then(|t| cat.views.get(&full_name(t, s)).filter(|_| t.sub.is_none()));
    Ok(match view {
        Some(v) => merged(&out, v).unwrap_or(out),
        None => out,
    })
}

/// `SELECT ... FROM v WHERE ...` over a view that only picks rows and
/// columns, as one query on what the view reads.
fn merged(sel: &Select, v: &View) -> Option<Select> {
    let t = sel.from.as_ref()?;
    let q = t.sub.as_deref()?;
    let asks = |e: &Expr| {
        let mut any = false;
        walk(e, &mut |x| any |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
        any
    };
    let special = |e: &Expr| {
        let mut any = has_agg(e);
        walk(e, &mut |x| any |= matches!(x, Expr::Func(n, _) if n == window::OVER || crate::funcs::varies(n)));
        any
    };
    let plain = q.from.is_some() && !q.distinct && q.group_by.is_empty() && q.having.is_none() && q.limit.is_none() && q.offset == 0 && q.union.is_empty();
    if !sel.joins.is_empty() || !sel.union.is_empty() || !plain {
        return None;
    }
    let mut parts: Vec<&Expr> = Vec::new();
    for i in &q.items {
        let SelItem::Expr(e, _) = i else { return None };
        parts.push(e);
    }
    let mine = sel.items.iter().filter_map(|i| if let SelItem::Expr(e, _) = i { Some(e) } else { None });
    // Its order is that of the answer, if the statement says none and makes no
    // others of its rows (so SELECT ... FROM v LIMIT 2 gives its first two).
    let mut order_by = Vec::new();
    if sel.order_by.is_empty() && sel.group_by.is_empty() && !sel.distinct && sel.having.is_none() && !sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if has_agg(e))) {
        let titles: Vec<String> = q.items.iter().map(title).collect();
        for (e, down) in &q.order_by {
            let item = match e {
                Expr::Col(None, n) => titles.iter().position(|t| t.eq_ignore_ascii_case(n)).map(|i| parts[i]),
                Expr::Lit(Lit::Num(n)) => Some(*n.parse::<usize>().ok().and_then(|n| parts.get(n.checked_sub(1)?))?),
                _ => None,
            };
            let mut named = false;
            walk(e, &mut |x| named |= matches!(x, Expr::Col(None, n) if is(n, &titles)));
            if item.is_none() && (named || special(e) || asks(e)) {
                return None;
            }
            order_by.push((item.unwrap_or(e).clone(), *down));
        }
    }
    if parts.iter().any(|e| special(e)) || mine.chain(&sel.filter).chain(&sel.having).chain(&sel.group_by).chain(sel.order_by.iter().map(|o| &o.0)).any(asks) {
        return None;
    }
    let column = |n: &str| v.def.columns.iter().position(|c| c.name.eq_ignore_ascii_case(n));
    let mut unknown = false;
    let mut put = |e: &Expr, keep: &dyn Fn(&str) -> bool| {
        map_cols(e, &mut |tq, n| {
            if n.starts_with('@') || (tq.is_none() && keep(n)) {
                return None;
            }
            let at = column(n).filter(|_| tq.is_none_or(|x| x.eq_ignore_ascii_case(&t.name)));
            unknown |= at.is_none();
            at.map(|i| parts[i].clone())
        })
    };
    let never = |_: &str| false;
    let mut items = Vec::new();
    for i in &sel.items {
        match i {
            SelItem::Wild(w) => {
                if w.as_ref().is_some_and(|w| !w.eq_ignore_ascii_case(&t.name)) {
                    return None;
                }
                items.extend(v.def.columns.iter().zip(&parts).map(|(c, e)| SelItem::Expr((*e).clone(), Some(c.name.clone()))));
            }
            SelItem::Joined(_) => return None,
            SelItem::Expr(e, a) => {
                let title = a.clone().unwrap_or_else(|| match e {
                    Expr::Col(_, n) => n.clone(),
                    e => expr_text(e),
                });
                items.push(SelItem::Expr(put(e, &never), Some(title)));
            }
        }
    }
    // Names of what is selected stay names in ORDER BY and HAVING.
    let selected = |n: &str| items.iter().any(|i| matches!(i, SelItem::Expr(_, Some(a)) if a.eq_ignore_ascii_case(n)));
    let aliased = |n: &str| column(n).is_none() && selected(n);
    let out = Select {
        lock_of: Vec::new(),
        distinct: sel.distinct,
        from: q.from.clone(),
        joins: q.joins.clone(),
        filter: match (q.filter.clone(), sel.filter.as_ref().map(|e| put(e, &never))) {
            (Some(a), Some(b)) => Some(Expr::Binary("and".into(), Box::new(a), Box::new(b))),
            (a, b) => a.or(b),
        },
        group_by: sel.group_by.iter().map(|e| if matches!(e, Expr::Lit(Lit::Num(_))) { e.clone() } else { put(e, &aliased) }).collect(),
        having: sel.having.as_ref().map(|e| put(e, &selected)),
        order_by: order_by.into_iter().chain(sel.order_by.iter().map(|(e, d)| (put(e, &selected), *d))).collect(),
        limit: sel.limit,
        offset: sel.offset,
        union: Vec::new(), lock: None, calc: false,
        items,
    };
    // (What names nothing is told by the derived table's names.)
    (!unknown).then_some(out)
}

/// What reading the views of a statement takes: `account` (None: who asks)
/// needs `privilege` (SELECT; a write through the view: UPDATE, INSERT or
/// DELETE) on `table`, for `view`.
#[derive(Clone, Debug, PartialEq)]
pub struct Need {
    pub view: String,
    pub account: Option<String>,
    pub table: String,
    pub privilege: String,
}

/// What writing through the views of a statement takes, beside what
/// reading them does: the write's right on the table (or view) under each
/// view, held by its definer (SQL SECURITY INVOKER: by who asks), as
/// MySQL. For a view of a join, on every table it joins.
pub fn write_needs(st: &Stmt, cat: &Catalog, s: &Session) -> Vec<Need> {
    fn go(full: &str, who: Option<&str>, privilege: &str, cat: &Catalog, s: &Session, depth: usize, out: &mut Vec<Need>) {
        let Some(v) = (if depth == 0 { cat.views.get(full) } else { view_of(cat, full) }) else { return };
        let who = if v.invoker { who } else { Some(v.definer.as_str()) };
        let Some(from) = &v.select.from else { return };
        for t in std::iter::once(from).chain(v.select.joins.iter().map(|j| &j.table)) {
            let table = full_name(t, s);
            let need = Need { view: v.name.clone(), account: who.map(String::from), table: table.clone(), privilege: privilege.into() };
            if !out.contains(&need) {
                out.push(need);
                if depth < DEEPEST {
                    go(&table, who, privilege, cat, s, depth + 1, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    if cat.views.is_empty() {
        return out;
    }
    let (privilege, targets): (&str, Vec<TableRef>) = match st {
        Stmt::Update(u) => ("UPDATE", std::iter::once(u.table.clone()).chain(u.joins.iter().map(|j| j.table.clone())).collect()),
        Stmt::Delete(d) => ("DELETE", std::iter::once(d.table.clone()).chain(d.joins.iter().map(|j| j.table.clone())).collect()),
        Stmt::Insert(i) => {
            let (db, name) = match i.table.split_once('.') {
                Some((d, n)) => (Some(d.to_string()), n.to_string()),
                None => (None, i.table.clone()),
            };
            ("INSERT", vec![TableRef { db, name, alias: None, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() }])
        }
        _ => return out,
    };
    for t in &targets {
        go(&full_name(t, s), None, privilege, cat, s, 0, &mut out);
        // (INSERT ... ON DUPLICATE KEY UPDATE, REPLACE: those rights too.)
        if let Stmt::Insert(i) = st {
            if !i.on_duplicate.is_empty() {
                go(&full_name(t, s), None, "UPDATE", cat, s, 0, &mut out);
            }
            if i.replace {
                go(&full_name(t, s), None, "DELETE", cat, s, 0, &mut out);
            }
        }
    }
    out
}

/// The views among `reads`, and those they are made of.
pub(crate) fn used(reads: &[&TableRef], cat: &Catalog, s: &Session) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut next: Vec<String> = reads.iter().map(|t| full_name(t, s)).filter(|n| !cat.temporary.contains_key(n)).collect();
    while let Some(name) = next.pop() {
        if let Some(v) = view_of(cat, &name).filter(|v| !out.contains(&v.name)) {
            out.push(v.name.clone());
            next.extend(tables_read(&v.select).iter().map(|t| full_name(t, s)));
        }
    }
    out
}

pub fn needs(reads: &[&TableRef], cat: &Catalog, s: &Session) -> Vec<Need> {
    fn go(v: &View, who: Option<&str>, cat: &Catalog, s: &Session, depth: usize, out: &mut Vec<Need>) {
        let who = if v.invoker { who } else { Some(v.definer.as_str()) };
        for t in tables_read(&v.select) {
            let table = full_name(t, s);
            if is_info(&table) {
                continue;
            }
            let need = Need { view: v.name.clone(), account: who.map(String::from), table: table.clone(), privilege: "SELECT".into() };
            if !out.contains(&need) {
                out.push(need);
                if let Some(inner) = view_of(cat, &table).filter(|_| depth < DEEPEST) {
                    go(inner, who, cat, s, depth + 1, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    if !cat.views.is_empty() {
        for t in reads {
            if let Some(v) = cat.views.get(&full_name(t, s)) {
                go(v, None, cat, s, 0, &mut out);
            }
        }
    }
    out
}

/// CREATE [OR REPLACE] VIEW, ALTER VIEW.
pub fn create(cv: &CreateView, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let name = crate::exec::qualify(s, &cv.name);
    if cat.get(&name).is_some() {
        return Err(if cv.replace { format!("'{}' is not VIEW", name) } else { format!("table {} already exists", name) });
    }
    match (cat.views.contains_key(&name), cv.replace, cv.alter) {
        (true, false, _) => return Err(format!("table {} already exists", name)),
        (false, _, true) => return Err(cat.missing(&name)),
        _ => {}
    }
    // Without the view itself: it cannot read itself.
    let mut without = cat.clone();
    let was = Arc::make_mut(&mut without.views).remove(&name).is_some();
    let db = name.split_once('.').map_or("", |x| x.0);
    let sel = parse_select(&cv.text, db)?;
    let mut variable = false;
    map_refs(&sel, &mut |_| Ok(None))?;
    each_expr(&sel, &mut |e| walk(e, &mut |x| variable |= matches!(x, Expr::Col(_, n) if n.starts_with('@') && !n.starts_with("@@"))));
    if variable {
        return Err("View's SELECT contains a variable or parameter".into());
    }
    let mut stars = Vec::new();
    let sel = unstar(&sel, &mut |q, of| {
        stars.push(star(q, of, &without, s)?);
        Ok(stars.last().cloned().unwrap_or_default())
    })?;
    stars.push(homes(&sel, &without, s)?);
    let mut shaped = sel.clone();
    shaped.limit = Some(0);
    shaped.offset = 0;
    // (A zero date is told to who reads the view, as in MySQL.)
    let zero = Session { modes: s.modes | crate::session::ZERO_DATE, ..s.clone() };
    let rs = select(&shaped, &without, rd, ctx, &zero).map_err(|e| if was && e.starts_with("View '") { format!("table {} does not exist", name) } else { e })?;
    let titles: Vec<String> = rs.columns.iter().map(|c| c.name.clone()).collect();
    let names = match &cv.columns {
        Some(n) if n.len() != titles.len() => return Err("In definition of view, derived table or common table expression, SELECT list and column names list have different column counts".into()),
        Some(n) => n.clone(),
        // (A title no column may have: as MySQL names them.)
        None => {
            let own = |i: usize| sel.items.get(i).is_some_and(|x| matches!(x, SelItem::Expr(Expr::Col(..), Some(_))));
            if let Some((_, n)) = titles.iter().enumerate().find(|(i, n)| n.ends_with(' ') && own(*i)) {
                return Err(format!("Incorrect column name '{}'", n));
            }
            titles.iter().enumerate().map(|(i, n)| if n.ends_with(' ') { format!("Name_exp_{}", i + 1) } else { n.clone() }).collect()
        }
    };
    let mut seen = std::collections::BTreeSet::new();
    if let Some(n) = names.iter().find(|n| !seen.insert(n.to_lowercase())) {
        return Err(format!("Duplicate column name '{}'", n));
    }
    let q = |n: &str| format!("`{}`", n.replace('`', "``"));
    let cols: Vec<String> = rs.columns.iter().zip(&names).map(|(c, n)| format!("{} {}{}", q(n), crate::exec::ddl_type(&c.shown_kind()), if c.nullable { "" } else { " NOT NULL" })).collect();
    let shape = format!("CREATE TABLE v ({}, `\u{1}k` INT NOT NULL PRIMARY KEY)", cols.join(", "));
    // ALTER VIEW keeps what it does not name; CREATE OR REPLACE starts anew.
    let kept = cat.views.get(&name).filter(|_| cv.alter);
    let invoker = cv.invoker.or(kept.map(|v| v.invoker)).unwrap_or(false);
    let algorithm = if cv.algorithm == 0 { kept.map_or(0, |v| v.algorithm) } else { cv.algorithm };
    let definer = cv.names().or(kept.filter(|_| cv.definer.is_none()).map(|v| &v.definer)).cloned().unwrap_or_else(|| format!("{}@{}", if s.user.is_empty() { "root" } else { &s.user }, if s.host.is_empty() { "%" } else { &s.host }));
    let v = View::new(&name, &definer, invoker, cv.columns.is_some(), &cv.text, &shape, stars, cv.check, algorithm)?;
    // A check on a view no row can be written through: MySQL's 1368.
    if cv.check != CheckOption::None && !updatable(&v, &without, s) {
        return Err(format!("CHECK OPTION on non-updatable view '{}'", name));
    }
    // (Its own depth is checked now, not when it is read.)
    let mut with = without;
    Arc::make_mut(&mut with.views).insert(name.clone(), Arc::new(v.clone()));
    let one = Select { items: vec![SelItem::Wild(None)], from: Some(TableRef { db: Some(db.into()), name: v.short().into(), alias: None, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() }), ..empty() };
    expand(&one, &with, s)?;
    let mut batch = Batch::default();
    batch.put(view_key(&name), v.encode());
    Ok((batch, Outcome::default()))
}

fn each_expr(sel: &Select, f: &mut dyn FnMut(&Expr)) {
    let mut subs: Vec<Select> = Vec::new();
    {
        let mut one = |e: &Expr| {
            f(e);
            walk(e, &mut |x| if let Expr::Subquery(q) | Expr::Exists(q) = x { subs.push((**q).clone()) });
        };
        sel.items.iter().for_each(|i| if let SelItem::Expr(e, _) = i { one(e) });
        sel.joins.iter().flat_map(|j| j.ons()).chain(&sel.filter).chain(&sel.having).chain(&sel.group_by).chain(sel.order_by.iter().map(|o| &o.0)).for_each(&mut one);
    }
    subs.extend(sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).filter_map(|t| t.sub.as_deref().cloned()));
    subs.extend(sel.union.iter().map(|u| u.1.clone()));
    subs.iter().for_each(|q| each_expr(q, f));
}

/// DROP VIEW: all of them or none.
pub fn drop(names: &[String], if_exists: bool, cat: &Catalog, ctx: &Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    let mut missing = Vec::new();
    for n in names {
        let name = crate::exec::qualify(s, n);
        if cat.views.contains_key(&name) {
            batch.del(view_key(&name));
        } else if cat.get(&name).is_some() {
            return Err(format!("'{}' is not VIEW", name));
        } else {
            missing.push(name);
        }
    }
    if !missing.is_empty() && !if_exists {
        return Err(format!("Unknown table '{}'", missing.join(",")));
    }
    missing.iter().for_each(|n| ctx.more.note(1051, format!("Unknown table '{}'", n)));
    Ok((batch, Outcome::default()))
}

/// Load every view of the catalog.
pub fn load(rd: &dyn Reader) -> Result<BTreeMap<String, Arc<View>>, String> {
    let start = view_key("");
    let end = crate::catalog::prefix_end(&start);
    let (mut out, mut from) = (BTreeMap::new(), start.clone());
    loop {
        let page = rd.scan(&from, &end, 1000);
        for (k, v) in &page {
            let name = String::from_utf8_lossy(&k[start.len()..]).into_owned();
            if !crate::triggers::is_one(&name) && !crate::fulltext::copy_marker(&name, v) {
                out.insert(name.clone(), Arc::new(View::decode(&name, v)?));
            }
        }
        match page.last() {
            Some((k, _)) if page.len() == 1000 => {
                from = k.clone();
                from.push(0);
            }
            _ => return Ok(out),
        }
    }
}

/// A write to a view is refused: `what` is INSERT, UPDATE or DELETE.
pub fn refuse_write<'a>(tables: impl IntoIterator<Item = &'a TableRef>, what: &str, cat: &Catalog, s: &Session) -> Result<(), String> {
    if cat.views.is_empty() {
        return Ok(());
    }
    match tables.into_iter().find(|t| t.sub.is_none() && cat.views.contains_key(&full_name(t, s))) {
        Some(t) if what == "INSERT" => Err(format!("The target table {} of the INSERT is not insertable-into", t.name)),
        Some(t) => Err(format!("The target table {} of the {} is not updatable", t.name, what)),
        None => Ok(()),
    }
}

// ---------- writing through a view ----------

/// What a write through a view writes: the table under it (`from`, its
/// alias the name the view gave it), or for a view of a join all of them.
#[derive(Clone, Debug)]
pub(crate) struct Through {
    pub from: TableRef,
    pub joins: Vec<Join>,
    /// The view's columns, as expressions over those tables (qualified).
    pub cols: Vec<(String, Expr)>,
    /// The WHERE of the view and of every view under it.
    pub filter: Option<Expr>,
    /// What every row written must meet (CHECK OPTION), over `from`.
    pub checks: Vec<Expr>,
    /// The view named, `db.name`.
    pub view: String,
}

impl Through {
    fn col(&self, n: &str) -> Option<&Expr> {
        self.cols.iter().find(|(c, _)| c.eq_ignore_ascii_case(n)).map(|(_, e)| e)
    }
}

fn binding(t: &TableRef) -> String {
    t.alias.clone().unwrap_or_else(|| t.name.clone())
}

fn and(a: Option<Expr>, b: Option<Expr>) -> Option<Expr> {
    match (a, b) {
        (Some(a), Some(b)) => Some(Expr::Binary("and".into(), Box::new(a), Box::new(b))),
        (a, b) => a.or(b),
    }
}

fn refuse(shown: &str, verb: &str) -> String {
    if verb == "INSERT" {
        format!("The target table {} of the INSERT is not insertable-into", shown)
    } else {
        format!("The target table {} of the {} is not updatable", shown, verb)
    }
}

/// Can rows be written through the view (information_schema.VIEWS'
/// IS_UPDATABLE; CHECK OPTION needs it)?
pub fn updatable(v: &View, cat: &Catalog, s: &Session) -> bool {
    let mut cat = cat.clone();
    Arc::make_mut(&mut cat.views).insert(v.name.clone(), Arc::new(v.clone()));
    let (db, name) = v.name.split_once('.').unwrap_or(("", &v.name));
    let t = TableRef { db: Some(db.into()), name: name.into(), alias: None, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() };
    through(&t, "UPDATE", &cat, s).is_ok()
}

/// The table an INSERT into the view `full` writes, and for each column of
/// the view the one of the table.
pub fn insert_target(full: &str, cat: &Catalog, s: &Session) -> Option<(String, Vec<Option<String>>)> {
    let t = through_at(full, full, "INSERT", false, cat, s, 0).ok().filter(|t| t.joins.is_empty())?;
    let cols = t.cols.into_iter().map(|(_, e)| if let Expr::Col(_, n) = e { Some(n) } else { None }).collect();
    Some((full_name(&t.from, s), cols))
}

/// The view `t` names, ready to be written through by `verb` (INSERT,
/// UPDATE, DELETE); None: `t` is no view. MySQL's rules: one SELECT of
/// tables, no DISTINCT, GROUP BY, HAVING, aggregate, window, LIMIT, UNION,
/// derived table, TEMPTABLE, or subquery in WHERE that reads a table of it.
pub(crate) fn through(t: &TableRef, verb: &str, cat: &Catalog, s: &Session) -> Result<Option<Through>, String> {
    if t.sub.is_some() || cat.views.is_empty() {
        return Ok(None);
    }
    let full = full_name(t, s);
    if !cat.views.contains_key(&full) {
        return Ok(None);
    }
    through_at(&full, &t.name, verb, false, cat, s, 0).map(Some)
}

fn through_at(full: &str, shown: &str, verb: &str, forced: bool, cat: &Catalog, s: &Session, depth: usize) -> Result<Through, String> {
    let no = || refuse(shown, verb);
    let v = cat.views.get(full).ok_or_else(no)?.clone();
    if depth > DEEPEST || v.algorithm == 2 {
        return Err(no());
    }
    let q = v.query(cat, s)?;
    let special = |e: &Expr| {
        let mut any = has_agg(e);
        walk(e, &mut |x| any |= matches!(x, Expr::Func(n, _) if n == window::OVER));
        any
    };
    if q.distinct || !q.group_by.is_empty() || q.having.is_some() || q.limit.is_some() || q.offset != 0 || !q.union.is_empty() {
        return Err(no());
    }
    let from = q.from.clone().ok_or_else(no)?;
    let tables: Vec<&TableRef> = std::iter::once(&from).chain(q.joins.iter().map(|j| &j.table)).collect();
    if tables.iter().any(|t| t.sub.is_some() || is_info(&full_name(t, s))) {
        return Err(no());
    }
    // A subquery in the WHERE that reads a table the view reads.
    let names: Vec<String> = tables.iter().map(|t| full_name(t, s).to_lowercase()).collect();
    let mut reads_own = false;
    if let Some(f) = &q.filter {
        walk(f, &mut |x| {
            if let Expr::Subquery(sq) | Expr::Exists(sq) = x {
                reads_own |= tables_read(sq).iter().any(|t| names.contains(&full_name(t, s).to_lowercase()));
            }
        });
    }
    if reads_own {
        return Err(no());
    }
    let mut parts = Vec::new();
    for i in &q.items {
        match i {
            SelItem::Expr(e, _) if !special(e) => parts.push(e.clone()),
            _ => return Err(no()),
        }
    }
    let names: Vec<String> = v.def.columns.iter().map(|c| c.name.clone()).collect();
    let eff = if forced { CheckOption::Cascaded } else { v.check };
    if q.joins.is_empty() {
        let bb = binding(&from);
        let inner = full_name(&from, s);
        if cat.views.contains_key(&inner) {
            let under = through_at(&inner, shown, verb, eff == CheckOption::Cascaded, cat, s, depth + 1)?;
            let mut unknown = false;
            let sub = |e: &Expr, unknown: &mut bool| {
                map_cols(e, &mut |tq, n| {
                    if n.starts_with('@') || tq.is_some_and(|x| !x.eq_ignore_ascii_case(&bb)) {
                        return None;
                    }
                    let found = under.col(n).cloned();
                    *unknown |= found.is_none();
                    found
                })
            };
            let cols: Vec<(String, Expr)> = names.into_iter().zip(parts.iter().map(|e| sub(e, &mut unknown))).collect();
            let own = q.filter.as_ref().map(|e| sub(e, &mut unknown));
            if unknown {
                return Err(v.broken());
            }
            let mut checks = under.checks.clone();
            if eff != CheckOption::None {
                checks.extend(own.clone());
            }
            return Ok(Through { from: under.from, joins: under.joins, cols, filter: and(under.filter, own), checks, view: full.into() });
        }
        let qual = |e: &Expr| map_cols(e, &mut |tq, n| (tq.is_none() && !n.starts_with('@')).then(|| Expr::Col(Some(bb.clone()), n.to_string())));
        let filter = q.filter.as_ref().map(qual);
        let checks = if eff != CheckOption::None { filter.clone().into_iter().collect() } else { Vec::new() };
        return Ok(Through { from: TableRef { alias: Some(bb.clone()), ..from.clone() }, joins: Vec::new(), cols: names.into_iter().zip(parts.iter().map(qual)).collect(), filter, checks, view: full.into() });
    }
    // A view of a join: of tables only.
    let mut defs = Vec::new();
    for t in &tables {
        let n = full_name(t, s);
        if cat.views.contains_key(&n) {
            return Err(format!("a write through a view that joins views ({}) is not supported yet", v.name));
        }
        defs.push((binding(t), cat.get(&n).cloned().ok_or_else(|| v.broken())?));
    }
    if eff != CheckOption::None {
        return Err(format!("a write through a view of a join WITH CHECK OPTION ({}) is not supported yet", v.name));
    }
    let qual = |e: &Expr| map_cols(e, &mut |tq, n| if tq.is_none() && !n.starts_with('@') { defs.iter().find(|(_, d)| d.column(n).is_some()).map(|(b, _)| Expr::Col(Some(b.clone()), n.to_string())) } else { None });
    let mut joins = q.joins.clone();
    for j in &mut joins {
        j.table.alias = Some(binding(&j.table));
        j.ons_mut().for_each(|e| *e = qual(e));
    }
    Ok(Through {
        from: TableRef { alias: Some(binding(&from)), ..from.clone() },
        joins,
        cols: names.into_iter().zip(parts.iter().map(qual)).collect(),
        filter: q.filter.as_ref().map(qual),
        checks: Vec::new(),
        view: full.into(),
    })
}

/// A check of the rows a write through a view leaves: (table, view, what
/// each row must meet, its columns unqualified).
pub(crate) type ViewCheck = (String, String, Expr);

fn checks_of(t: &Through, s: &Session) -> Vec<ViewCheck> {
    let table = full_name(&t.from, s);
    t.checks.iter().map(|e| (table.clone(), t.view.clone(), crate::query::unqualify(e))).collect()
}

/// The statement's other tables: their bindings and definitions.
fn others<'a>(tables: impl Iterator<Item = &'a TableRef>, cat: &Catalog, s: &Session) -> Vec<(String, Option<Arc<TableDef>>)> {
    tables.map(|t| (binding(t).to_lowercase(), cat.get(&full_name(t, s)).cloned())).collect()
}

/// `e` of the statement, the views' columns put as what they are.
fn put_views(e: &Expr, targets: &[(String, Through)], real: &[(String, Option<Arc<TableDef>>)]) -> Expr {
    map_cols(e, &mut |tq, n| {
        if n.starts_with('@') {
            return None;
        }
        match tq {
            Some(q) => targets.iter().find(|(ua, _)| ua.eq_ignore_ascii_case(q)).and_then(|(_, t)| t.col(n).cloned()),
            None if real.iter().any(|(_, d)| d.as_ref().is_some_and(|d| d.column(n).is_some())) => None,
            None => targets.iter().find_map(|(_, t)| t.col(n).cloned()),
        }
    })
}

/// The column of the table a view's column is; MySQL's 1348 if it is an
/// expression.
fn base_column(t: &Through, n: &str) -> Result<(String, String), String> {
    match t.col(n) {
        Some(Expr::Col(Some(b), c)) => Ok((b.clone(), c.clone())),
        Some(_) => Err(format!("Column '{}' is not updatable", n)),
        None => Err(format!("Unknown column '{}' in 'field list'", n)),
    }
}

/// The view's table under the name the statement gave the view (UPDATE b
/// JOIN v ON ...: v's table is b too). A subquery of the view could name
/// the old one: not supported yet.
fn renamed(t: &Through, to: &str) -> Result<Through, String> {
    let from = binding(&t.from);
    let mut sub = false;
    for e in t.cols.iter().map(|(_, e)| e).chain(&t.filter).chain(&t.checks) {
        walk(e, &mut |x| sub |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
    }
    if sub {
        return Err(format!("a write through view {} next to a table named {} is not supported yet: give one of them another alias", t.view, from));
    }
    let re = |e: &Expr| map_cols(e, &mut |q, n| q.is_some_and(|q| q.eq_ignore_ascii_case(&from)).then(|| Expr::Col(Some(to.to_string()), n.to_string())));
    Ok(Through {
        from: TableRef { alias: Some(to.to_string()), ..t.from.clone() },
        joins: t.joins.clone(),
        cols: t.cols.iter().map(|(n, e)| (n.clone(), re(e))).collect(),
        filter: t.filter.as_ref().map(re),
        checks: t.checks.iter().map(re).collect(),
        view: t.view.clone(),
    })
}

/// Is a name in the statement taken by another table than this view?
fn clash(bb: &str, ua: &str, all: &[String]) -> bool {
    !bb.eq_ignore_ascii_case(ua) && all.iter().any(|b| b.eq_ignore_ascii_case(bb))
}

/// Every column that a write through views names is one that its tables and
/// views show. (Their names are put to the tables under them, and such a
/// table has columns that the view hides: `SET shown = hidden` read them,
/// `WHERE hidden = 5` asked for them, and `SET hidden = 5` wrote them.)
/// `exprs`: each with the place it stands in.
fn all_shown(all: &[&TableRef], targets: &[(String, Through)], exprs: &[(&Expr, &str)], cat: &Catalog, s: &Session) -> Result<(), String> {
    let scope: Scope = all.iter().map(|t| (binding(t), columns_of(t, cat, s).or_else(|| star_columns(t, cat, s)))).collect();
    // A subquery's names are not put: what it calls a column of the view
    // must be the column of the table with that name.
    let same: Scope = scope
        .iter()
        .map(|(b, cols)| match targets.iter().find(|(ua, _)| ua == b) {
            Some((_, t)) => (b.clone(), Some(t.cols.iter().filter(|(n, e)| matches!(e, Expr::Col(_, c) if c.eq_ignore_ascii_case(n))).map(|(n, _)| n.clone()).collect())),
            None => (b.clone(), cols.clone()),
        })
        .collect();
    for (e, clause) in exprs {
        let one = Select { items: vec![SelItem::Expr((*e).clone(), None)], ..empty() };
        if let Some((q, n)) = lost_name(&one, &mut vec![scope.clone()], false, cat, s) {
            return Err(crate::query::unknown_column(q.as_deref(), &n, clause));
        }
        let mut other = None;
        walk(e, &mut |x| if let Expr::Subquery(q) | Expr::Exists(q) = x {
            other = other.take().or_else(|| lost_name(q, &mut vec![same.clone()], false, cat, s));
        });
        if let Some((_, n)) = other {
            return Err(format!("a subquery with the view's column '{}', which has another name in its table, in a write through the view is not supported yet", n));
        }
    }
    Ok(())
}

/// UPDATE through views: the same UPDATE of their tables, and the checks
/// its rows must meet; None: it names no view.
pub(crate) fn update_through(u: &Update, cat: &Catalog, s: &Session) -> Result<Option<(Update, Vec<ViewCheck>)>, String> {
    if cat.views.is_empty() {
        return Ok(None);
    }
    let all: Vec<&TableRef> = std::iter::once(&u.table).chain(u.joins.iter().map(|j| &j.table)).collect();
    let mut targets: Vec<(String, Through)> = Vec::new();
    let mut real = Vec::new();
    for t in &all {
        match through(t, "UPDATE", cat, s)? {
            Some(th) => targets.push((binding(t), th)),
            None => real.push(*t),
        }
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let set: Vec<Expr> = u.sets.iter().map(|(q, c, _)| Expr::Col(q.clone(), c.clone())).collect();
    let values = u.sets.iter().map(|(_, _, e)| e).filter(|e| !matches!(e, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")));
    let mut named: Vec<(&Expr, &str)> = set.iter().chain(values).map(|e| (e, "field list")).collect();
    named.extend(u.joins.iter().flat_map(|j| j.ons()).map(|e| (e, "on clause")));
    named.extend(u.filter.iter().map(|e| (e, "where clause")));
    named.extend(u.order_by.iter().map(|(e, _)| (e, "order clause")));
    all_shown(&all, &targets, &named, cat, s)?;
    let bindings: Vec<String> = all.iter().map(|t| binding(t)).collect();
    for (ua, t) in targets.iter_mut() {
        if !t.joins.is_empty() && all.len() > 1 {
            return Err(format!("an UPDATE of a view of a join ({}) with other tables is not supported yet", t.view));
        }
        if clash(&binding(&t.from), ua, &bindings) {
            *t = renamed(t, ua)?;
        }
    }
    let real = others(real.into_iter(), cat, s);
    let put = |e: &Expr| put_views(e, &targets, &real);
    let mut sets = Vec::new();
    let mut written: Vec<(String, String)> = Vec::new();
    for (q, c, e) in &u.sets {
        let target = match q {
            Some(q) => targets.iter().find(|(ua, _)| ua.eq_ignore_ascii_case(q)),
            None if real.iter().any(|(_, d)| d.as_ref().is_some_and(|d| d.column(c).is_some())) => None,
            None => targets.iter().find(|(_, t)| t.col(c).is_some()),
        };
        match target {
            Some((_, t)) => {
                let (b, col) = base_column(t, c)?;
                if !t.joins.is_empty() {
                    written.push((t.view.clone(), b.clone()));
                }
                sets.push((Some(b), col, put(e)));
            }
            None => sets.push((q.clone(), c.clone(), put(e))),
        }
    }
    written.sort();
    written.dedup();
    if let [(v, _), _, ..] = written.as_slice() {
        return Err(format!("Can not modify more than one base table through a join view '{}'", v));
    }
    let swap = |t: &TableRef| targets.iter().find(|(ua, _)| ua.eq_ignore_ascii_case(&binding(t))).map(|(_, th)| th.from.clone()).unwrap_or_else(|| t.clone());
    let mut joins: Vec<Join> = targets.iter().filter(|(ua, _)| ua.eq_ignore_ascii_case(&binding(&u.table))).flat_map(|(_, t)| t.joins.clone()).collect();
    for j in &u.joins {
        let mut j = j.clone();
        j.table = swap(&j.table);
        j.ons_mut().for_each(|e| *e = put(e));
        joins.push(j);
    }
    let filter = targets.iter().fold(u.filter.as_ref().map(put), |f, (_, t)| and(t.filter.clone(), f));
    let new = Update { table: swap(&u.table), joins, sets, filter, order_by: u.order_by.iter().map(|(e, d)| (put(e), *d)).collect(), limit: u.limit, ignore: u.ignore };
    Ok(Some((new, targets.iter().flat_map(|(_, t)| checks_of(t, s)).collect())))
}

/// DELETE through views, as `update_through`.
pub(crate) fn delete_through(d: &Delete, cat: &Catalog, s: &Session) -> Result<Option<Delete>, String> {
    if cat.views.is_empty() {
        return Ok(None);
    }
    let all: Vec<&TableRef> = std::iter::once(&d.table).chain(d.joins.iter().map(|j| &j.table)).collect();
    let mut targets: Vec<(String, Through)> = Vec::new();
    let mut real = Vec::new();
    for t in &all {
        match through(t, "DELETE", cat, s)? {
            Some(th) if !th.joins.is_empty() => return Err(format!("Can not delete from join view '{}'", th.view)),
            Some(th) => targets.push((binding(t), th)),
            None => real.push(*t),
        }
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let mut named: Vec<(&Expr, &str)> = Vec::new();
    named.extend(d.joins.iter().flat_map(|j| j.ons()).map(|e| (e, "on clause")));
    named.extend(d.filter.iter().map(|e| (e, "where clause")));
    named.extend(d.order_by.iter().map(|(e, _)| (e, "order clause")));
    all_shown(&all, &targets, &named, cat, s)?;
    let bindings: Vec<String> = all.iter().map(|t| binding(t)).collect();
    for (ua, t) in targets.iter_mut() {
        if clash(&binding(&t.from), ua, &bindings) {
            *t = renamed(t, ua)?;
        }
    }
    let real = others(real.into_iter(), cat, s);
    let put = |e: &Expr| put_views(e, &targets, &real);
    let swap = |t: &TableRef| targets.iter().find(|(ua, _)| ua.eq_ignore_ascii_case(&binding(t))).map(|(_, th)| th.from.clone()).unwrap_or_else(|| t.clone());
    let joins = d
        .joins
        .iter()
        .map(|j| {
            let mut j = j.clone();
            j.table = swap(&j.table);
            j.ons_mut().for_each(|e| *e = put(e));
            j
        })
        .collect();
    let targets_named = d
        .targets
        .iter()
        .map(|(db, n)| match targets.iter().find(|(ua, _)| ua.eq_ignore_ascii_case(n)) {
            Some((_, t)) => (None, binding(&t.from)),
            None => (db.clone(), n.clone()),
        })
        .collect();
    let filter = targets.iter().fold(d.filter.as_ref().map(put), |f, (_, t)| and(t.filter.clone(), f));
    Ok(Some(Delete { table: swap(&d.table), targets: targets_named, joins, filter, order_by: d.order_by.iter().map(|(e, x)| (put(e), *x)).collect(), limit: d.limit, ignore: d.ignore }))
}

/// INSERT through a view: into its table, the view's columns its columns
/// (all plain columns, MySQL's 1471 otherwise); for a view of a join, the
/// columns named must be of one table (1393, 1394 without a list).
pub(crate) fn insert_through(ins: &Insert, side: &crate::query::upsert::Side, cat: &Catalog, s: &Session) -> Result<Option<(Insert, Vec<ViewCheck>)>, String> {
    if cat.views.is_empty() {
        return Ok(None);
    }
    let (db, name) = match ins.table.split_once('.') {
        Some((d, n)) => (Some(d.to_string()), n.to_string()),
        None => (None, ins.table.clone()),
    };
    let tr = TableRef { db, name: name.clone(), alias: None, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() };
    let Some(t) = through(&tr, "INSERT", cat, s)? else { return Ok(None) };
    if ins.row_alias.is_some() {
        return Err(format!("INSERT ... AS alias through view {} is not supported yet", t.view));
    }
    let no = || refuse(&name, "INSERT");
    let named: Vec<String> = match &ins.columns {
        Some(c) => c.clone(),
        None if !t.joins.is_empty() => return Err(format!("Can not insert into join view '{}' without fields list", t.view)),
        None => t.cols.iter().map(|(n, _)| n.clone()).collect(),
    };
    // (A column named that is an expression: 1348; one not named: 1471.)
    let mut cols = Vec::new();
    let mut of = None::<String>;
    for n in &named {
        let (b, c) = base_column(&t, n).map_err(|e| if ins.columns.is_none() && e.starts_with("Column '") { no() } else { e })?;
        if of.as_ref().is_some_and(|o| *o != b) {
            return Err(format!("Can not modify more than one base table through a join view '{}'", t.view));
        }
        of = Some(b);
        cols.push(c);
    }
    if t.joins.is_empty() && t.cols.iter().any(|(_, e)| !matches!(e, Expr::Col(Some(_), _))) {
        return Err(no());
    }
    let table = match &of {
        Some(b) => std::iter::once(&t.from).chain(t.joins.iter().map(|j| &j.table)).find(|x| binding(x).eq_ignore_ascii_case(b)).map(|x| full_name(x, s)).ok_or_else(no)?,
        None => full_name(&t.from, s),
    };
    // ON DUPLICATE KEY UPDATE: the view's columns as the table's.
    // (Names of the SELECT's tables stay as they are.)
    let base = table.rsplit('.').next().unwrap_or(&table).to_string();
    let plain = |e: &Expr| {
        let (mut other, mut wrong) = (None, None);
        let out = map_cols(e, &mut |q, n| {
            let own = q.is_none_or(|q| q.rsplit(crate::query::upsert::OF_DB).next().is_some_and(|q| q.eq_ignore_ascii_case(&name)));
            let x = match t.col(n).filter(|_| own) {
                Some(x) if side.of(q, n).is_none() => x,
                // (Not the column of the table that the view does not show.)
                x => {
                    if x.is_some() || side.of(q, n).is_none() && !n.starts_with('@') && !n.eq_ignore_ascii_case("DEFAULT") {
                        let n = crate::query::upsert::told(q, n);
                        wrong.get_or_insert(if x.is_some() { format!("Column '{}' in field list is ambiguous", n) } else { format!("Unknown column '{}' in 'field list'", n) });
                    }
                    // (Not the table's column of that name, either.)
                    return side.of(q, n).filter(|_| q.is_none()).map(|b| Expr::Col(Some(b.to_string()), n.to_string()));
                }
            };
            crate::query::walk(x, &mut |x| if let Expr::Col(Some(b), c) = x {
                if of.as_ref().is_some_and(|o| o != b) {
                    other = Some(c.clone());
                }
            });
            Some(map_cols(x, &mut |_, c| Some(Expr::Col(Some(base.clone()), c.to_string()))))
        });
        match other {
            Some(c) => Err(format!("ON DUPLICATE KEY UPDATE through join view {} with a column of its other table ({}) is not supported yet", t.view, c)),
            None => wrong.map_or(Ok(out), Err),
        }
    };
    let mut on_duplicate = Vec::new();
    for (c, e) in &ins.on_duplicate {
        if crate::query::has_subquery(e) {
            return Err(format!("a subquery in ON DUPLICATE KEY UPDATE through view {} is not supported yet", t.view));
        }
        on_duplicate.push((base_column(&t, c)?.1, plain(e)?));
    }
    let new = Insert { table, columns: Some(cols), rows: ins.rows.clone(), replace: ins.replace, ignore: ins.ignore, on_duplicate, select: ins.select.clone(), row_alias: None, named: Vec::new(), subqueries: ins.subqueries };
    let checks = if t.joins.is_empty() { checks_of(&t, s) } else { Vec::new() };
    Ok(Some((new, checks)))
}
