//! Views (M2.5): a stored SELECT read as a table.
//!
//! catalog key = 'V' + name → the definition: who made it, whose rights it
//! reads with, the SELECT as written, and the columns it had then (a `*`
//! means the columns of that day, as in MySQL). A query that names a view
//! is rewritten before it runs: a view that only picks rows and columns is
//! merged into the query, so its table's indexes serve the query's WHERE;
//! any other is read as a derived table.
//!
//! Views are read-only here.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ast::{CreateView, Expr, Lit, SelItem, Select, Stmt, TableRef};
use crate::catalog::{prefix, Catalog, Reader, TableDef};
use crate::eval::Ctx;
use crate::exec::{Batch, Outcome, Session};
use crate::query::{expr_text, has_agg, map_cols, select, tables_read, walk, window};

/// Views read through views read through views: more than MySQL allows too.
const DEEPEST: usize = 32;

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
    select: Select,
}

pub fn view_key(name: &str) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'V');
    k.extend_from_slice(name.as_bytes());
    k
}

fn parse_select(text: &str, db: &str) -> Result<Select, String> {
    match crate::parse_script(text).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) {
        Some(Stmt::Select(sel)) => map_refs(&sel, &mut |t| Ok(t.db.is_none().then(|| TableRef { db: Some(db.into()), ..t.clone() }))),
        _ => Err("not a SELECT".into()),
    }
}

impl View {
    #[allow(clippy::too_many_arguments)]
    fn new(name: &str, definer: &str, invoker: bool, named: bool, text: &str, shape: &str, stars: Vec<Vec<(String, String)>>) -> Result<View, String> {
        let db = name.split_once('.').map_or("", |x| x.0);
        let mut left = stars.iter();
        let select = unstar(&parse_select(text, db)?, &mut |_, _| left.next().cloned().ok_or_else(|| "its columns cannot be read".to_string()))?;
        let Some(Stmt::CreateTable(ct)) = crate::parse_script(shape).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
            return Err("its columns cannot be read".into());
        };
        // (Every table has a primary key: the last column is only that.)
        let mut def = TableDef::new(&ct, 0, name)?;
        def.columns.pop();
        def.pk.clear();
        if def.columns.len() != select.items.len() {
            return Err("its columns cannot be read".into());
        }
        Ok(View { name: name.into(), definer: definer.into(), invoker, text: text.into(), named, stars, def: Arc::new(def), shape: shape.into(), select })
    }

    /// Version, two flags, then texts by length: definer, SELECT, columns,
    /// and for each `*` how many columns and (table, column) of each.
    fn encode(&self) -> Vec<u8> {
        let mut o = vec![2, u8::from(self.invoker), u8::from(self.named)];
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
        let [2, invoker, named, rest @ ..] = b else { return Err(bad("of another version")) };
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
        View::new(name, &definer, *invoker == 1, *named == 1, &text, &shape, stars).map_err(|e| bad(&e))
    }

    fn short(&self) -> &str {
        self.name.split_once('.').map_or(&self.name, |x| x.1)
    }

    /// SHOW CREATE VIEW.
    pub fn create_sql(&self) -> String {
        let q = |s: &str| format!("`{}`", s.replace('`', "``"));
        let (user, host) = self.definer.rsplit_once('@').unwrap_or((&self.definer, "%"));
        let cols = if self.named { format!(" ({})", self.def.columns.iter().map(|c| q(&c.name)).collect::<Vec<_>>().join(",")) } else { String::new() };
        format!("CREATE ALGORITHM=UNDEFINED DEFINER={}@{} SQL SECURITY {} VIEW {}{} AS {}", q(user), q(host), if self.invoker { "INVOKER" } else { "DEFINER" }, q(self.short()), cols, self.text)
    }

    fn broken(&self) -> String {
        format!("View '{}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them", self.name)
    }

    /// Its SELECT, if what it reads is still there.
    fn query(&self, cat: &Catalog, s: &Session) -> Result<Select, String> {
        for t in tables_read(&self.select) {
            let full = full_name(t, s);
            if !is_info(&full) && cat.get(&full).is_none() && !cat.views.contains_key(&full) {
                return Err(self.broken());
            }
        }
        Ok(self.select.clone())
    }
}

/// What an item is called.
fn title(i: &SelItem) -> String {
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
        if of.is_some_and(|w| !w.eq_ignore_ascii_case(&binding)) {
            continue;
        }
        let names: Vec<String> = match &t.sub {
            Some(sub) => sub.items.iter().map(title).collect(),
            None => {
                let full = full_name(t, s);
                if is_info(&full) {
                    return Err("a view with * over information_schema is not supported yet: name the columns".into());
                }
                let def = cat.get(&full).cloned().or_else(|| cat.views.get(&full).map(|v| v.def.clone())).ok_or_else(|| format!("table {} does not exist", full))?;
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
    Select { distinct: false, items: Vec::new(), from: None, joins: Vec::new(), filter: None, group_by: Vec::new(), having: None, order_by: Vec::new(), limit: None, offset: 0, union: Vec::new(), lock: None, calc: false }
}

fn full_name(t: &TableRef, s: &Session) -> String {
    format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name)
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
        if let Some(h) = t.hints.first() {
            return Err(format!("Key '{}' doesn't exist in table '{}'", h, t.alias.as_deref().unwrap_or(&t.name)));
        }
        let q = expand_at(&v.query(cat, s)?, cat, s, depth + 1)?;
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
        distinct: sel.distinct,
        from: q.from.clone(),
        joins: q.joins.clone(),
        filter: match (q.filter.clone(), sel.filter.as_ref().map(|e| put(e, &never))) {
            (Some(a), Some(b)) => Some(Expr::Binary("and".into(), Box::new(a), Box::new(b))),
            (a, b) => a.or(b),
        },
        group_by: sel.group_by.iter().map(|e| if matches!(e, Expr::Lit(Lit::Num(_))) { e.clone() } else { put(e, &aliased) }).collect(),
        having: sel.having.as_ref().map(|e| put(e, &selected)),
        order_by: sel.order_by.iter().map(|(e, d)| (put(e, &selected), *d)).collect(),
        limit: sel.limit,
        offset: sel.offset,
        union: Vec::new(), lock: None, calc: false,
        items,
    };
    // (What names nothing is told by the derived table's names.)
    (!unknown).then_some(out)
}

/// What reading the views of a statement takes: `account` (None: who asks)
/// needs SELECT on `table`, for `view`.
#[derive(Clone, Debug, PartialEq)]
pub struct Need {
    pub view: String,
    pub account: Option<String>,
    pub table: String,
}

pub fn needs(reads: &[&TableRef], cat: &Catalog, s: &Session) -> Vec<Need> {
    fn go(v: &View, who: Option<&str>, cat: &Catalog, s: &Session, depth: usize, out: &mut Vec<Need>) {
        let who = if v.invoker { who } else { Some(v.definer.as_str()) };
        for t in tables_read(&v.select) {
            let table = full_name(t, s);
            if is_info(&table) {
                continue;
            }
            let need = Need { view: v.name.clone(), account: who.map(String::from), table: table.clone() };
            if !out.contains(&need) {
                out.push(need);
                if let Some(inner) = cat.views.get(&table).filter(|_| depth < DEEPEST) {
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
        (false, _, true) => return Err(format!("table {} does not exist", name)),
        _ => {}
    }
    // Without the view itself: it cannot read itself.
    let mut without = cat.clone();
    let was = without.views.remove(&name).is_some();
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
    let mut shaped = sel.clone();
    shaped.limit = Some(0);
    shaped.offset = 0;
    let rs = select(&shaped, &without, rd, ctx, s).map_err(|e| if was && e.starts_with("View '") { format!("table {} does not exist", name) } else { e })?;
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
    let definer = cv.definer.clone().unwrap_or_else(|| format!("{}@{}", if s.user.is_empty() { "root" } else { &s.user }, if s.host.is_empty() { "%" } else { &s.host }));
    let v = View::new(&name, &definer, cv.invoker, cv.columns.is_some(), &cv.text, &shape, stars)?;
    // (Its own depth is checked now, not when it is read.)
    let mut with = without;
    with.views.insert(name.clone(), Arc::new(v.clone()));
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
pub fn drop(names: &[String], if_exists: bool, cat: &Catalog, s: &Session) -> Result<(Batch, Outcome), String> {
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
            out.insert(name.clone(), Arc::new(View::decode(&name, v)?));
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
