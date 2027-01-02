//! INSERT ... ON DUPLICATE KEY UPDATE: the names its assignments may use,
//! and the subqueries of an INSERT.
//!
//! The assignments see the target table and, in INSERT ... SELECT, the
//! tables of the SELECT, as MySQL: a name both have is ambiguous (1052).
//! The columns they read of the SELECT's tables come along as further items
//! of it. A SELECT that groups, aggregates or is a UNION has no rows of its
//! tables left: there only the target is seen.

use super::*;

/// Between the database and the table of a name of three parts.
pub(crate) const OF_DB: char = '\u{1}';

struct Seen {
    binding: String,
    db: String,
    def: Arc<TableDef>,
    using: Vec<String>,
}

/// The tables whose columns can be named: the target first.
#[derive(Clone, Default)]
struct Scope(Arc<Vec<Seen>>);

pub(crate) fn told(q: Option<&str>, n: &str) -> String {
    q.map(|q| format!("{}.", q.replace(OF_DB, "."))).unwrap_or_default() + n
}

impl Scope {
    fn find(&self, q: Option<&str>, n: &str) -> Result<Option<(usize, usize)>, String> {
        let (db, table) = match q.map(|q| q.split_once(OF_DB).map_or((None, q), |(d, t)| (Some(d), t))) {
            Some((d, t)) => (d, Some(t)),
            None => (None, None),
        };
        let hits = self.0.iter().enumerate().filter(|(_, t)| table.is_none_or(|x| called(&t.binding, x)) && db.is_none_or(|d| t.db.eq_ignore_ascii_case(d))).filter_map(|(i, t)| t.def.column(n).map(|c| (i, c)));
        let (mut first, mut own) = (None, 0);
        for (i, c) in hits {
            first = first.or(Some((i, c)));
            own += (q.is_some() || !self.0[i].using.iter().any(|u| u.eq_ignore_ascii_case(n))) as usize;
        }
        if own > 1 {
            return Err(format!("Column '{}' in field list is ambiguous", told(q, n)));
        }
        Ok(first)
    }

    fn must(&self, q: Option<&str>, n: &str) -> Result<(usize, usize), String> {
        self.find(q, n)?.ok_or_else(|| format!("Unknown column '{}' in 'field list'", told(q, n)))
    }
}

fn target(t: &Arc<TableDef>) -> Seen {
    let (db, short) = t.name.split_once('.').unwrap_or(("", &t.name));
    Seen { binding: short.into(), db: db.into(), def: t.clone(), using: Vec::new() }
}

/// The SELECT's side of INSERT ... SELECT ... ON DUPLICATE KEY UPDATE.
#[derive(Default)]
pub(crate) struct Side {
    tables: Vec<Seen>,
    /// The columns read of them, and their values for each row inserted.
    cols: Vec<(usize, usize)>,
    pub rows: Vec<Vec<Value>>,
    /// What the columns of the SELECT are, where that is known.
    pub from: Vec<Option<Origin>>,
}

impl Side {
    /// The table of the SELECT it is a column of.
    pub fn of(&self, q: Option<&str>, n: &str) -> Option<&str> {
        self.tables.iter().find(|t| q.is_none_or(|q| q.rsplit(OF_DB).next().is_some_and(|q| called(&t.binding, q))) && t.def.column(n).is_some()).map(|t| &*t.binding)
    }
}

/// Every column the assignments name, also in their subqueries (where it
/// may be a table's of the subquery).
fn names(ins: &Insert) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    for (_, e) in &ins.on_duplicate {
        walk(e, &mut |x| if let Expr::Col(q, n) = x {
            out.push((q.clone(), n.clone()));
        });
        inner_names(e, &mut out);
    }
    out
}

/// The columns that the subqueries of `e` name.
pub(crate) fn inner_names(e: &Expr, out: &mut Vec<(Option<String>, String)>) {
    if has_subquery(e) {
        let item = Select { distinct: false, items: vec![SelItem::Expr(e.clone(), None)], from: None, joins: Vec::new(), filter: None, group_by: Vec::new(), having: None, order_by: Vec::new(), limit: None, offset: 0, union: Vec::new(), lock: None, lock_of: Vec::new(), calc: false, table: None };
        nested_cols(&item, out);
    }
}

/// A view of the FROM as a derived table: its columns are named, too.
fn whole_views(mut sel: Select, cat: &Catalog, s: &Session) -> Select {
    for t in sel.from.iter_mut().chain(sel.joins.iter_mut().map(|j| &mut j.table)) {
        if t.sub.is_none() && cat.views.contains_key(&format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name)) {
            let name = binding(t).to_string();
            let view = TableRef { alias: None, hints: Vec::new(), ..t.clone() };
            let all = Select { distinct: false, items: vec![SelItem::Wild(None)], from: Some(view), joins: Vec::new(), filter: None, group_by: Vec::new(), having: None, order_by: Vec::new(), limit: None, offset: 0, union: Vec::new(), lock: sel.lock, lock_of: Vec::new(), calc: false, table: None };
            *t = TableRef { db: None, name, alias: None, sub: Some(Box::new(all)), cols: None, shared: None, lateral: false, hints: Vec::new() };
        }
    }
    sel
}

/// The rows to insert, and what the assignments read beside them.
/// Which columns of a result are an ENUM's.
fn enums(columns: &[Column]) -> Vec<bool> {
    columns.iter().map(|c| matches!(&c.kind, Some(Kind::Text { members: Some(m), .. }) if !m.set)).collect()
}

/// What each column of a result is, where its type is known.
fn origins(columns: &[Column], cat: &Catalog) -> Vec<Option<Origin>> {
    let of = |c: &Column| {
        let kind = c.kind.clone()?;
        let t = if c.org_table.is_empty() { None } else { cat.get(&format!("{}.{}", c.db, c.org_table)) };
        let shown = t.and_then(|t| Some(t.columns[t.column(&c.org_name)?].shown)).unwrap_or_default();
        Some(Origin { kind, shown })
    };
    columns.iter().map(of).collect()
}

/// The rows of an INSERT ... SELECT; which of its columns are ENUMs' (their
/// '' is kept as one: eval::ENUM_ZERO).
pub(crate) fn rows(ins: &Insert, sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Vec<Vec<Value>>, Side, Vec<bool>), String> {
    let of_schema = |t: &TableRef| t.sub.is_none() && crate::infoschema::is_info_schema(t.db.as_deref().unwrap_or(&s.database));
    let whole = sel.union.is_empty() && sel.group_by.is_empty() && !sel.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if has_agg(e))) && !sel.having.as_ref().is_some_and(has_agg);
    if ins.on_duplicate.is_empty() || !whole || sel.from.is_none() || sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).any(of_schema) {
        let rs = select(sel, cat, rd, ctx, s)?;
        return Ok((rs.rows, Side { from: origins(&rs.columns, cat), ..Side::default() }, enums(&rs.columns)));
    }
    let into = cat.get(&crate::exec::qualify(s, &ins.table)).cloned();
    ctx.more.session(s);
    let _digits = crate::rare::Digits::of(s);
    let _scope = CteScope::enter();
    policy::enter(cat, rd, s, |cat, rd| crate::zone::read(cat, rd, ctx, s, |rd, ctx| {
        let runner = subquery_runner(cat, rd, s);
        let marked = if uses_subquery(sel) { mark_select(sel, cat, s) } else { sel.clone() };
        let sel = if crate::views::named(&marked, cat, s) {
            ctx.more.through_views(s);
            crate::views::expand(&whole_views(marked, cat, s), cat, s)?
        } else {
            marked
        };
        let run = |sel: &Select, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx| {
            let sources = resolve_sources(sel.from.as_ref().expect("checked"), &sel.joins, cat, s)?;
            let tables: Vec<Seen> = sources.iter().map(|x| Seen { binding: x.binding.clone(), db: x.db.clone(), def: x.def.clone(), using: x.using.clone() }).collect();
            let scope = Scope(Arc::new(tables));
            let mut cols: Vec<(usize, usize)> = Vec::new();
            for (q, n) in names(ins) {
                // (What is ambiguous or unknown is told by `Upsert::new`.)
                if let Ok(Some(at)) = scope.find(q.as_deref(), &n) {
                    if !cols.contains(&at) {
                        cols.push(at);
                    }
                }
            }
            let tables = Arc::into_inner(scope.0).expect("one owner");
            let mut with = Select { calc: false, ..sel.clone() };
            for &(i, c) in &cols {
                if tables.iter().filter(|t| t.binding == tables[i].binding).count() > 1 {
                    return Err(format!("ON DUPLICATE KEY UPDATE with a column of one of two tables called {} is not supported yet: give them aliases", shown(&tables[i].binding)));
                }
                with.items.push(SelItem::Expr(Expr::Col(Some(tables[i].binding.clone()), tables[i].def.columns[c].name.clone()), None));
            }
            // (MySQL takes the first row's: which one that is, is not said.)
            if sel.distinct && names(ins).iter().any(|(q, n)| into.as_ref().is_none_or(|t| !matches!(Scope(Arc::new(vec![target(t)])).find(q.as_deref(), n), Ok(Some(_))))) {
                return Err("ON DUPLICATE KEY UPDATE with a column of a SELECT DISTINCT is not supported yet: put the SELECT in a derived table".into());
            }
            if sel.distinct {
                with.items.truncate(sel.items.len());
                cols.clear();
            }
            let mut rs = select_top(&with, cat, rd, ctx, s)?;
            let n = rs.columns.len() - cols.len();
            let beside = if cols.is_empty() { Vec::new() } else { rs.rows.iter_mut().map(|r| r.split_off(n)).collect() };
            let mut kinds = enums(&rs.columns);
            kinds.truncate(n);
            let mut from = origins(&rs.columns, cat);
            from.truncate(n);
            Ok((rs.rows, Side { tables, cols, rows: beside, from }, kinds))
        };
        crate::eval::with_subqueries(&runner, || {
            if !has_derived(&sel) {
                return run(&sel, cat, rd, ctx);
            }
            let (sel, ov) = derive(&sel, cat, rd, ctx, s)?;
            run(&sel, &ov.cat, &ov, ctx)
        })
    }))
}

/// Does a subquery of `e` read `table`, itself or through a view? `made`:
/// a derived table that is made first (a GROUP BY, a LIMIT ...) counts too.
fn reads(e: &Expr, table: &str, made: bool, cat: &Catalog, s: &Session) -> bool {
    fn of(sel: &Select, table: &str, made: bool, cat: &Catalog, s: &Session, depth: usize) -> bool {
        let from = sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).any(|t| match &t.sub {
            Some(d) => {
                let first = d.distinct || d.limit.is_some() || !d.group_by.is_empty() || !d.union.is_empty() || d.having.is_some() || d.items.iter().any(|i| matches!(i, SelItem::Expr(e, _) if has_agg(e)));
                (made || !first) && of(d, table, made, cat, s, depth)
            }
            None => {
                let full = format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name);
                full.eq_ignore_ascii_case(table) || depth < 32 && cat.views.get(&full).is_some_and(|v| of(&v.select, table, true, cat, s, depth + 1))
            }
        });
        from || select_exprs(sel).into_iter().any(|e| {
            let mut any = false;
            walk(e, &mut |x| if let Expr::Subquery(q) | Expr::Exists(q) = x {
                any |= of(q, table, made, cat, s, depth);
            });
            any
        }) || sel.union.iter().any(|(_, m)| of(m, table, made, cat, s, depth))
    }
    let mut any = false;
    walk(e, &mut |x| if let Expr::Subquery(q) | Expr::Exists(q) = x {
        any |= of(q, table, made, cat, s, 0);
    });
    any
}

fn own_table(t: &TableDef) -> String {
    format!("You can't specify target table '{}' for update in FROM clause", t.name.split_once('.').map_or(&*t.name, |x| x.1))
}

/// The subqueries in the VALUES of an INSERT may not read its table (1093),
/// but in a derived table that is made first: before any row is written.
pub(crate) fn check_values(rows: &[Vec<Expr>], t: &TableDef, cat: &Catalog, s: &Session) -> Result<(), String> {
    if rows.iter().flatten().any(|e| has_subquery(e) && reads(e, &t.name, false, cat, s)) {
        return Err(own_table(t));
    }
    Ok(())
}

/// Run an INSERT's rows with its subqueries answered.
pub(crate) fn with_runner<R>(cat: &Catalog, rd: &dyn Reader, s: &Session, body: impl FnOnce() -> R) -> R {
    crate::eval::with_subqueries(&subquery_runner(cat, rd, s), body)
}

/// The assignments, ready to run.
pub(crate) struct Upsert {
    t: Arc<TableDef>,
    scope: Scope,
    cols: Vec<(usize, usize)>,
    /// The alias of the row to go in is table 1: the columns it stands for.
    row: Option<Vec<usize>>,
    pub sets: Vec<(usize, Expr, Option<Origin>)>,
    modes: crate::eval::Modes,
}

impl Upsert {
    pub fn new(ins: &Insert, t: &Arc<TableDef>, targets: &[usize], side: &mut Side, cat: &Catalog, ctx: &mut Ctx, s: &Session) -> Result<Upsert, String> {
        let mut tables = vec![target(t)];
        if let Some((alias, cols)) = &ins.row_alias {
            let mut def = TableDef { indexes: Vec::new(), foreign_keys: Vec::new(), pk: Vec::new(), checks: Vec::new(), ..(**t).clone() };
            def.columns = targets.iter().enumerate().map(|(i, &c)| {
                let mut d = t.columns[c].clone();
                if let Some(n) = cols.as_ref().and_then(|c| c.get(i)) {
                    d.name = n.clone();
                }
                d
            }).collect();
            tables.push(Seen { binding: alias.clone(), db: String::new(), def: Arc::new(def), using: Vec::new() });
        }
        tables.append(&mut side.tables);
        let cols = side.cols.iter().map(|&(i, c)| (i + 1, c)).collect();
        // Every table under a name of its own: the target may be read too.
        let name = |i: usize| format!("\u{2}{}", i);
        let sources = Sources {
            list: tables.iter().enumerate().map(|(i, x)| Source { def: x.def.clone(), hints: unrestricted(&x.def), binding: name(i), using: Vec::new(), db: x.db.clone(), short: x.binding.clone(), left: false, on: None, groups: Vec::new(), outer: i > 0, narrow: Vec::new(), need: None, cover: None, policy: None }).collect(),
            found: Vec::new().into(),
            calm: false.into(),
        };
        let scope = Scope(Arc::new(tables));
        let modes = {
            let (inner, a, b) = (modes_for(&sources), scope.clone(), scope.clone());
            let at = move |sc: &Scope, q: Option<&str>, n: &str| -> Option<String> {
                if q.is_some_and(|q| q.starts_with('\u{2}')) { q.map(str::to_string) } else { sc.find(q, n).ok().flatten().map(|x| format!("\u{2}{}", x.0)) }
            };
            let (m, k) = (inner.0, inner.1);
            crate::eval::Modes(
                Some(Arc::new(move |q: Option<&str>, n: &str| m.as_ref().and_then(|f| f(Some(&at(&a, q, n)?), n)))),
                Some(Arc::new(move |q: Option<&str>, n: &str| k.as_ref().and_then(|f| f(Some(&at(&b, q, n)?), n)))),
                inner.2,
            )
        };
        let own = Scope(Arc::new(vec![target(t)]));
        let mut out = Vec::new();
        for (c, e) in &ins.on_duplicate {
            let ci = t.column(c).ok_or_else(|| format!("Unknown column '{}' in 'field list'", c))?;
            if matches!(e, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")) {
                out.push((ci, e.clone(), None));
                continue;
            }
            settable(t, ci, e)?;
            if has_agg(e) {
                return Err("Invalid use of group function".into());
            }
            check_subqueries(e, ins.select.is_some(), t, &scope, &modes, cat, s)?;
            let mut err = None;
            // VALUES(c) names a column of the target, whatever else has one.
            let e = map_funcs(e, &|n, args| match (n, args) {
                ("values", [Expr::Col(q, n)]) => Some(Expr::Func("values".into(), vec![Expr::Col(Some("\u{2}".into()), told(q.as_deref(), n))])),
                _ => None,
            });
            let e = map_cols(&e, &mut |q, n| {
                if n.starts_with('@') {
                    return None;
                }
                let at = match q {
                    Some("\u{2}") => match n.rsplit_once('.') {
                        Some((q, n)) => own.must(Some(&q.replace('.', &OF_DB.to_string())), n),
                        None => own.must(None, n),
                    },
                    q => scope.must(q, n),
                };
                match at {
                    Ok((i, c)) => Some(Expr::Col(Some(name(i)), scope.0[i].def.columns[c].name.clone())),
                    Err(x) => {
                        err.get_or_insert(x);
                        None
                    }
                }
            });
            if let Some(x) = err {
                return Err(x);
            }
            let e = super::about::answered(&with_session(&mark_subqueries(&e, cat, s), s), &sources, cat, ctx, s)?;
            // (A column as it is, or VALUES(c), of which the value is c's by then.)
            let plain = match &e {
                Expr::Col(Some(q), n) => q.strip_prefix('\u{2}').and_then(|i| i.parse().ok()).and_then(|i: usize| scope.0.get(i)).and_then(|t| Some(&t.def.columns[t.def.column(n)?])),
                Expr::Func(f, a) if f == "values" => if let [Expr::Col(_, c)] = &a[..] { t.column(c).map(|c| &t.columns[c]) } else { None },
                _ => None,
            };
            let from = plain.filter(|c| c.kind != t.columns[ci].kind || c.shown != t.columns[ci].shown).map(Origin::of);
            let e = if from.is_some() { e } else { super::to_write(&into_kind(&e, &t.columns[ci].kind, &sources), &sources)? };
            out.push((ci, e, from));
        }
        Ok(Upsert { t: t.clone(), scope, cols, row: ins.row_alias.as_ref().map(|_| targets.to_vec()), sets: out, modes })
    }

    /// `new`, the row that is there, after the assignments; each sees those
    /// before it. `proposed`: the row that was to go in; `beside`: what was
    /// read of the SELECT's tables for it.
    pub fn assign(&self, new: &mut [Value], proposed: &[Value], beside: &[Value], ctx: &mut Ctx, s: &Session, at: crate::adjust::At) -> Result<(), String> {
        let saved = std::mem::replace(&mut ctx.modes, self.modes.clone());
        let r = self.sets.iter().try_for_each(|(ci, e, from)| {
            let e = map_funcs(e, &|n, args| match (n, args) {
                ("values", [Expr::Col(_, c)]) => self.t.column(c).map(|i| value_lit(&proposed[i])),
                _ => None,
            });
            let two = std::cell::RefCell::new(None);
            let v = assigned(&self.t, *ci, (&e, from.as_ref()), &|q, n| {
                if n.starts_with("@@") {
                    return system_variable(n);
                }
                let at = match q.and_then(|q| q.strip_prefix('\u{2}')) {
                    Some(i) => i.parse().ok().and_then(|i: usize| self.scope.0.get(i)?.def.column(n).map(|c| (i, c))),
                    None => self.scope.find(q, n).unwrap_or_else(|x| {
                        two.borrow_mut().get_or_insert(x);
                        None
                    }),
                };
                match at? {
                    (0, c) => Some(new[c].clone()),
                    (1, c) if self.row.is_some() => self.row.as_ref()?.get(c).map(|&c| proposed[c].clone()),
                    at => self.cols.iter().position(|x| *x == at).and_then(|i| beside.get(i).cloned()),
                }
            }, ctx, s, at);
            if let Some(x) = two.into_inner() {
                return Err(x);
            }
            new[*ci] = v?;
            Ok(())
        });
        ctx.modes = saved;
        r
    }
}

/// The subqueries of an assignment: what they read, and their names (told
/// also if no row is there twice, as MySQL).
fn check_subqueries(e: &Expr, select: bool, t: &TableDef, scope: &Scope, modes: &crate::eval::Modes, cat: &Catalog, s: &Session) -> Result<(), String> {
    if !has_subquery(e) {
        return Ok(());
    }
    if reads(e, &t.name, false, cat, s) && !select {
        return Err(own_table(t));
    }
    // (MySQL reads it as it is by then, with the rows written before.)
    if reads(e, &t.name, true, cat, s) {
        return Err(format!("a subquery of ON DUPLICATE KEY UPDATE that reads the table inserted into ({}) is not supported yet", t.name));
    }
    let mut subs = Vec::new();
    walk(e, &mut |x| if let Expr::Subquery(q) | Expr::Exists(q) = x {
        subs.push(q);
    });
    for q in subs {
        let mut values = false;
        each_select_in(q, &mut |x| select_exprs(x).into_iter().for_each(|e| walk(e, &mut |f| values |= matches!(f, Expr::Func(n, _) if n == "values"))));
        if values {
            // (In MySQL it is NULL there, with a warning.)
            return Err("VALUES() in a subquery of ON DUPLICATE KEY UPDATE is not supported: name the row (VALUES (...) AS new) and use new.column".into());
        }
        let schema = |t: &TableRef| crate::infoschema::is_info_schema(t.db.as_deref().unwrap_or(&s.database));
        if has_derived(q) || crate::views::named(q, cat, s) || q.from.iter().chain(q.joins.iter().map(|j| &j.table)).any(schema) || q.union.iter().any(|(_, m)| has_derived(m)) {
            continue; // (told when it runs)
        }
        let err = std::cell::RefCell::new(None);
        bind_outer(q, cat, s, &|q, n| match scope.must(q, n) {
            Ok(_) => Some(Value::Null),
            Err(x) => {
                err.borrow_mut().get_or_insert(x);
                None
            }
        }, modes)?;
        if let Some(x) = err.into_inner() {
            return Err(x);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    fn db() -> Db {
        let d = Db::new();
        for q in [
            "CREATE TABLE t (id INT PRIMARY KEY, v INT, w INT)",
            "CREATE TABLE s (id INT, v INT, z INT)",
            "CREATE TABLE u (id INT PRIMARY KEY, y INT)",
            "INSERT INTO t VALUES (1,100,0),(2,200,0)",
            "INSERT INTO s VALUES (1,11,111),(2,22,222),(3,33,333)",
            "INSERT INTO u VALUES (1,7),(2,8)",
        ] {
            d.ok(q);
        }
        d
    }

    /// Measured on MySQL 8.0.45.
    #[test]
    fn the_assignments_see_the_tables_of_the_select() {
        for (q, want) in [
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s ON DUPLICATE KEY UPDATE w = z + t.v", "1|100|211, 2|200|422, 3|5|NULL"),
            ("INSERT INTO t (id,v) SELECT x.id, x.v FROM t x ON DUPLICATE KEY UPDATE v = x.v + 1, w = t.v", "1|101|101, 2|201|201"),
            ("INSERT INTO t (id,v) WITH q AS (SELECT id, z FROM s) SELECT id, 5 FROM q ON DUPLICATE KEY UPDATE w = q.z", "1|100|111, 2|200|222, 3|5|NULL"),
            ("INSERT INTO t (id,v) SELECT id, m FROM (SELECT id, MAX(v) m FROM s WHERE id < 2 GROUP BY id) d ON DUPLICATE KEY UPDATE app.t.w = d.m", "1|100|11, 2|200|0"),
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s WHERE id = 1 ON DUPLICATE KEY UPDATE w = (SELECT y + z FROM u WHERE u.id = t.id)", "1|100|118, 2|200|0"),
            ("INSERT INTO t (id,v) VALUES (1,5) AS new ON DUPLICATE KEY UPDATE w = new.v + t.v, v = (SELECT y FROM u WHERE u.id = new.id)", "1|7|105, 2|200|0"),
            ("INSERT INTO t (id,v) VALUES (1,5) AS new(a,b) ON DUPLICATE KEY UPDATE w = b + v, v = (SELECT y + b FROM u WHERE u.id = a)", "1|12|105, 2|200|0"),
            ("INSERT INTO t (id,v) VALUES (1,5) AS new ON DUPLICATE KEY UPDATE w = VALUES(v) + 1", "1|100|6, 2|200|0"),
            ("INSERT INTO t VALUES (3, (SELECT MAX(y) FROM u), 1 + (SELECT COUNT(*) FROM s))", "1|100|0, 2|200|0, 3|8|4"),
        ] {
            let d = db();
            d.ok(q);
            assert_eq!(d.q("SELECT * FROM t ORDER BY id"), want, "{}", q);
        }
    }

    /// Measured on MySQL 8.0.45 (but for what is not supported yet).
    #[test]
    fn what_the_assignments_do_not_see() {
        let d = db();
        for (q, want) in [
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s ON DUPLICATE KEY UPDATE w = v", "Column 'v' in field list is ambiguous"),
            ("INSERT INTO t (id,v) SELECT id, v FROM t ON DUPLICATE KEY UPDATE w = t.v", "Column 't.v' in field list is ambiguous"),
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s WHERE id = 9 ON DUPLICATE KEY UPDATE w = s.nope", "Unknown column 's.nope' in 'field list'"),
            ("INSERT INTO t (id,v) VALUES (9,5) ON DUPLICATE KEY UPDATE w = nope", "Unknown column 'nope' in 'field list'"),
            ("INSERT INTO t (id,v) SELECT id, MAX(v) FROM s GROUP BY id ON DUPLICATE KEY UPDATE w = z", "Unknown column 'z' in 'field list'"),
            ("INSERT INTO t (id,v) SELECT id, v FROM s UNION SELECT 7, 7 ON DUPLICATE KEY UPDATE w = s.z", "Unknown column 's.z' in 'field list'"),
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s ON DUPLICATE KEY UPDATE s.v = 1", "Unknown column 's.v' in 'field list'"),
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s ON DUPLICATE KEY UPDATE w = VALUES(z)", "Unknown column 'z' in 'field list'"),
            ("INSERT INTO t (id,v) VALUES (1,5) AS new ON DUPLICATE KEY UPDATE w = new.w", "Unknown column 'new.w' in 'field list'"),
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s ON DUPLICATE KEY UPDATE w = COUNT(z)", "Invalid use of group function"),
            ("INSERT INTO t (id,v) VALUES (1,5) ON DUPLICATE KEY UPDATE w = (SELECT v FROM t WHERE id = 2)", "You can't specify target table 't' for update in FROM clause"),
            ("INSERT INTO t (id,v) VALUES (5,(SELECT MAX(v) FROM t))", "You can't specify target table 't' for update in FROM clause"),
            ("INSERT INTO t (id,v) SELECT DISTINCT id, 5 FROM s ON DUPLICATE KEY UPDATE w = z", "ON DUPLICATE KEY UPDATE with a column of a SELECT DISTINCT is not supported yet: put the SELECT in a derived table"),
            ("INSERT INTO t (id,v) SELECT id, 5 FROM s ON DUPLICATE KEY UPDATE w = (SELECT MAX(v) FROM t)", "a subquery of ON DUPLICATE KEY UPDATE that reads the table inserted into (app.t) is not supported yet"),
        ] {
            assert_eq!(d.err(q), want, "{}", q);
        }
        assert_eq!(d.q("SELECT * FROM t ORDER BY id"), "1|100|0, 2|200|0");
    }

    /// MySQL's 3105: such a value was taken, and thrown away.
    #[test]
    fn a_value_for_a_generated_column() {
        let d = Db::new();
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, a INT AS (id + 1) STORED, v INT AS (id * 2), b INT)");
        d.ok("CREATE VIEW w AS SELECT * FROM g");
        d.ok("INSERT INTO g VALUES (1, DEFAULT, DEFAULT, 5)");
        for (sql, c) in [
            ("INSERT INTO g (id, a) VALUES (2, 3)", "a"),
            ("INSERT INTO g (id, a) VALUES (1, 3)", "a"),
            ("INSERT INTO g (id, a) VALUES (2, NULL)", "a"),
            ("INSERT INTO g (id, a) VALUES ('x', DEFAULT), (3, 4)", "a"),
            ("INSERT INTO g VALUES (2, DEFAULT, 4, 5)", "v"),
            ("INSERT INTO g (id, v, a) VALUES (2, 4, 3)", "v"),
            ("INSERT IGNORE INTO g (id, a) VALUES (1, 3)", "a"),
            ("REPLACE INTO g SET id = 1, a = 3", "a"),
            ("INSERT INTO g (id, a) SELECT 2, 3", "a"),
            ("INSERT INTO g SELECT * FROM g WHERE id = 7", "a"),
            ("INSERT INTO w (id, a) VALUES (2, 3)", "a"),
            ("INSERT INTO g (id) VALUES (1) ON DUPLICATE KEY UPDATE v = 5", "v"),
            ("UPDATE g SET b = 1, v = 5", "v"),
            ("UPDATE g SET a = a WHERE id = 7", "a"),
            ("UPDATE g JOIN w x ON x.id = g.id SET g.a = 3", "a"),
            ("CREATE TABLE h (x INT, y INT AS (x + 1)) SELECT 1 x, 2 y", "y"),
        ] {
            assert_eq!(d.err(sql), format!("The value specified for generated column '{}' in table '{}' is not allowed.", c, if c == "y" { "h" } else { "g" }), "{}", sql);
        }
        assert_eq!(d.err("UPDATE g SET a = 1, nope = 1"), "Unknown column 'nope' in 'field list'");
        assert_eq!(d.q("SELECT * FROM g"), "1|2|2|5");
        d.ok("UPDATE g SET a = DEFAULT, id = 4, v = DEFAULT");
        d.ok("UPDATE g JOIN (SELECT 1 x) z SET g.a = DEFAULT, g.b = 6");
        d.ok("INSERT INTO w VALUES (5, DEFAULT, DEFAULT, 7)");
        d.ok("INSERT INTO g (id, b) VALUES (5, 7) ON DUPLICATE KEY UPDATE a = DEFAULT, b = 8");
        assert_eq!(d.q("SELECT * FROM g ORDER BY id"), "4|5|8|6, 5|6|10|8");
    }

    /// As mysqldump writes a table: 1305 of a function "introduced" before.
    #[test]
    fn texts_with_their_character_set_in_a_table() {
        let d = Db::new();
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, s VARCHAR(9) DEFAULT (CONCAT(_utf8mb4'a',_utf8mb4'b')), g VARCHAR(20) AS (CONCAT(id,_utf8mb4'-',s)) STORED, CHECK (s <> _utf8mb4'x'))");
        d.ok("ALTER TABLE g ADD COLUMN l VARCHAR(20) AS (CONCAT(s,_latin1'z' COLLATE latin1_bin))");
        d.ok("INSERT INTO g (id) VALUES (1)");
        assert!(d.err("INSERT INTO g (id, s) VALUES (2, 'X')").contains("is violated"));
        assert_eq!(d.q("SELECT * FROM g"), "1|ab|1-ab|abz");
        assert!(d.err("CREATE TABLE h (a INT, b INT AS (introduced(a, a)))").contains("contains a disallowed function: `introduced`"));
    }

    /// A row that MySQL tries again uses up another of the ids set aside:
    /// the ids after such a REPLACE (each as MySQL 8.0.46 gives it).
    #[test]
    fn ids_after_a_replace_that_brings_some() {
        let next = |table: &str, had: &str, rows: &str, insert: &str| {
            let d = Db::new();
            d.ok(&format!("CREATE TABLE t ({})", table));
            d.ok(&format!("INSERT INTO t VALUES {}", had));
            d.ok(&format!("REPLACE INTO t VALUES {}", rows));
            d.ok(insert);
            d.q("SELECT MAX(id) FROM t")
        };
        let by_k = "k INT PRIMARY KEY, id INT AUTO_INCREMENT UNIQUE";
        assert_eq!(next(by_k, "(1, 1), (2, 2)", "(6, NULL), (6, 12), (2, NULL)", "INSERT INTO t (k) VALUES (50)"), "15");
        assert_eq!(next(by_k, "(1, 1), (2, 2)", "(5, NULL), (2, 11), (8, 0), (9, 8)", "INSERT INTO t (k) VALUES (50)"), "13");
        // (ua is the last key: a row met by it is written over.)
        let two = "id INT AUTO_INCREMENT PRIMARY KEY, a INT, b INT, UNIQUE KEY ub (b), UNIQUE KEY ua (a)";
        assert_eq!(next(two, "(1, 1, 1), (2, 2, 2), (3, 3, 3)", "(NULL, 1, 2), (20, 3, 9), (NULL, 8, 8), (NULL, 9, 3), (NULL, 11, 11), (NULL, 12, 12)", "INSERT INTO t (a) VALUES (60)"), "28");
    }
}
