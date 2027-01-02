//! What a statement needs, and whether its account has it (doc 06 section
//! 2): asked where the statement runs, against the catalog it runs with, so
//! every way to send one passes here. Views are read with the rights of
//! their definer, or of who asks (SQL SECURITY INVOKER).
//!
//! Whole tables first: most accounts have rights on those only, and then no
//! name in the statement is looked at. A table of which only some columns
//! are granted has every column the statement names looked up.

use crate::acl::{Access, Acl};
use crate::ast::*;
use crate::catalog::Catalog;
use crate::exec::Session;
use crate::infoschema::is_info_schema;
use crate::parser::USING_LEFT;
use crate::query::{tables_deleted, tables_in_exprs, tables_joined, tables_locked, tables_read, tables_updated, walk, DERIVED_DB};
use crate::views::View;

/// Refused: MySQL's number and text.
#[derive(Clone, Debug, PartialEq)]
pub struct Denied {
    pub code: u16,
    pub text: String,
}

type R = Result<(), Denied>;

/// Views read through views (views.rs refuses deeper ones).
const DEEPEST: usize = 32;

/// `acl`: the accounts of now (a transaction may read an older `cat`).
pub fn check(st: &Stmt, cat: &Catalog, acl: &Acl, s: &Session, a: &Access) -> R {
    if a.all {
        return Ok(());
    }
    let c = Check { cat, acl, db: &s.database, a, depth: 0, asked: &[], exists: None };
    c.stmt(st)?;
    let mut res = Ok(());
    crate::functions::each_call(st, &mut |n| if res.is_ok() { res = c.call(n) });
    res
}

/// A SELECT that reads the moment its transaction began with (`then`) has
/// the rights and policies of `now`. They are of names, so what it reads must
/// still be what the name says: a view as it was (its text decides what its
/// readers see), and, if there is row security, the same table. Else it is
/// as if the table was altered under it, MySQL's 1412. (`own`: the catalog
/// with the connection's temporary tables, which no view reads.)
pub fn same_things(sel: &Select, then: &Catalog, now: &Catalog, own: &Catalog, s: &Session, a: &Access) -> R {
    if a.all {
        return Ok(());
    }
    let secured = [then, now].iter().any(|c| c.acl.security.values().any(|s| s.enabled));
    let (mut next, mut seen) = (vec![(sel, s.database.as_str(), true)], std::collections::BTreeSet::new());
    while let Some((sel, db, top)) = next.pop() {
        for t in tables_read(sel) {
            let full = format!("{}.{}", t.db.as_deref().unwrap_or(db), t.name);
            if top && own.temporary.contains_key(&full) {
                continue;
            }
            let same = match then.views.get(&full) {
                Some(v) => now.views.get(&full).is_some_and(|n| n.reads_as(v)),
                None => !secured || then.tables.get(&full).is_none_or(|d| now.tables.get(&full).is_some_and(|n| n.id == d.id)),
            };
            if !same {
                return Err(Denied { code: 1412, text: "Table definition has changed, please retry transaction".into() });
            }
            if let Some(v) = then.views.get(&full) {
                if seen.insert(full) {
                    next.push((v.query_text(), "", false));
                }
            }
        }
    }
    Ok(())
}

/// A table that names in a statement may belong to.
struct Src<'c> {
    binding: String,
    db: String,
    tbl: String,
    cols: Cols<'c>,
    /// The rights to write that MySQL asked of it before its columns are
    /// read (none: only SELECT): see `above`.
    asked: &'static [&'static str],
    /// Is it changed itself? Then so is what is under it, if it is a view.
    target: bool,
}

enum Cols<'c> {
    /// A table or view of the catalog.
    Of(&'c crate::catalog::TableDef),
    /// A subquery's: what it reads was looked at there.
    Named(Vec<String>),
    /// The new row of an INSERT: a name of it, and the column it is for.
    Row(Vec<(String, String)>),
    /// Not known here: a name that nothing else has may be one of these.
    Any,
}

struct Check<'c> {
    cat: &'c Catalog,
    acl: &'c Acl,
    db: &'c str,
    a: &'c Access,
    depth: usize,
    /// `Src::asked` of every table named: an UPDATE of several asks each.
    asked: &'static [&'static str],
    /// The SELECT of the EXISTS looked at (its * reads nothing).
    exists: Option<&'c Select>,
}

impl Denied {
    /// As a body's statement fails of it: with its number, where the text
    /// alone does not say it.
    pub(crate) fn told(self) -> String {
        if self.code == 1370 { crate::triggers::signal("42000", 1370, &self.text) } else { self.text }
    }
}

impl<'c> Check<'c> {
    fn who(&self) -> String {
        format!("'{}'@'{}'", self.a.who.0, self.a.who.1)
    }
    fn on_table(&self, what: &str, tbl: &str) -> Denied {
        Denied { code: 1142, text: format!("{} command denied to user {} for table '{}'", what, self.who(), tbl) }
    }
    fn on_column(&self, what: &str, tbl: &str, col: &str) -> Denied {
        Denied { code: 1143, text: format!("{} command denied to user {} for column '{}' in table '{}'", what, self.who(), col, tbl) }
    }
    fn on_db(&self, db: &str) -> Denied {
        Denied { code: 1044, text: format!("Access denied for user {} to database '{}'", self.who(), db) }
    }
    /// Is it one of the connection's temporary tables? They need no right,
    /// and hide what has their name; a view never reads them.
    fn own(&self, db: &str, tbl: &str) -> bool {
        self.depth == 0 && !self.cat.temporary.is_empty() && self.cat.temporary.contains_key(&format!("{}.{}", db, tbl))
    }
    fn allows(&self, what: &str, db: &str, tbl: &str) -> bool {
        self.a.allows(what, db, Some(tbl)) || self.own(db, tbl)
    }
    fn column(&self, what: &str, db: &str, tbl: &str, col: &str) -> bool {
        self.a.column(what, db, tbl, col) || self.own(db, tbl)
    }
    fn some_column(&self, what: &str, db: &str, tbl: &str) -> bool {
        self.a.some_column(what, db, tbl) || self.own(db, tbl)
    }
    /// The view of that name (one a temporary table hides, for a view).
    fn view_at(&self, full: &str) -> Option<&'c View> {
        if self.depth == 0 { self.cat.views.get(full) } else { crate::views::view_of(self.cat, full) }.map(|v| &**v)
    }
    fn def_at(&self, full: &str) -> Option<&'c crate::catalog::TableDef> {
        let own = self.cat.temporary.get(full).filter(|_| self.depth == 0);
        own.or_else(|| self.cat.tables.get(full)).map(|d| &**d).or_else(|| self.view_at(full).map(|v| &*v.def))
    }
    fn need(&self, what: &str, t: (&str, &str)) -> R {
        if self.own(t.0, t.1) { Ok(()) } else { self.need_there(what, t) }
    }
    /// ... on what others see of that name.
    fn need_there(&self, what: &str, (db, tbl): (&str, &str)) -> R {
        if self.a.allows(what, db, Some(tbl)) { Ok(()) } else { Err(self.on_table(what, tbl)) }
    }
    /// A change of the table itself is not for who does not see all of its
    /// rows (doc 06 3.2).
    fn whole_table(&self, what: &str, (db, tbl): (&str, &str)) -> R {
        if !self.a.admin && self.a.held(&format!("{}.{}", db, tbl)).is_some() { Err(self.on_table(what, tbl)) } else { Ok(()) }
    }

    fn of(&self, t: &'c TableRef) -> (&'c str, &'c str) {
        (t.db.as_deref().unwrap_or(self.db), &t.name)
    }
    /// `db.name` or `name`, as a write names its table.
    fn split(&self, name: &'c str) -> (&'c str, &'c str) {
        name.split_once('.').unwrap_or((self.db, name))
    }

    /// SELECT on these tables, or on some column of each: were there any of
    /// the second kind? What a view reads is asked too.
    fn tables(&self, ts: &[&'c TableRef]) -> Result<bool, Denied> {
        let mut some = false;
        for t in ts {
            let (db, tbl) = self.of(t);
            if is_info_schema(db) {
                continue;
            }
            if self.own(db, tbl) {
                continue;
            }
            if !self.a.allows("SELECT", db, Some(tbl)) {
                if !self.a.some_column("SELECT", db, tbl) {
                    return Err(self.on_table("SELECT", tbl));
                }
                some = true;
            }
            self.view(db, tbl)?;
        }
        Ok(some)
    }

    /// What reading db.tbl takes, if it is a view.
    fn view(&self, db: &str, tbl: &str) -> R {
        self.within(db, tbl, &|inner, v| {
            inner.select(v.query_text())?;
            let mut res = Ok(());
            crate::functions::each_of(v.query_text(), &mut |n| if res.is_ok() { res = inner.call(n) });
            res
        })
    }

    /// Ask `f` for whom the view db.tbl is run, if it is one: its definer, or
    /// who asks. Refused, it is the view named in the statement that is broken.
    fn within(&self, db: &str, tbl: &str, f: &dyn for<'x> Fn(&Check<'x>, &'x View) -> R) -> R {
        let Some(v) = (!self.cat.views.is_empty()).then(|| self.view_at(&format!("{}.{}", db, tbl))).flatten() else { return Ok(()) };
        if self.depth > DEEPEST {
            return Ok(()); // (Expanding it is refused.)
        }
        let definer;
        let a = if v.invoker {
            self.a
        } else {
            definer = self.acl.access(&definer_of(v), None);
            &*definer
        };
        if a.all {
            return Ok(());
        }
        f(&Check { cat: self.cat, acl: self.acl, db: "", a, depth: self.depth + 1, asked: &[], exists: None }, v).map_err(|_| broken(v))
    }

    /// What writing `cols` (None: whole rows) through db.tbl takes, if it is a
    /// view: `what` on the columns under them, for whom the view is run, and
    /// all that reading it takes.
    fn through(&self, what: &str, (db, tbl): (&str, &str), cols: Option<&[&str]>) -> R {
        self.view(db, tbl)?;
        self.beneath(what, (db, tbl), cols)
    }

    fn beneath(&self, what: &str, (db, tbl): (&str, &str), cols: Option<&[&str]>) -> R {
        self.within(db, tbl, &|inner, v| {
            let sel = v.query_text();
            let scope: Vec<Src> = sel.from.iter().flat_map(|f| inner.scope(f, &sel.joins)).collect();
            let Some(cols) = cols else {
                return scope.iter().try_for_each(|t| {
                    inner.need(what, (&t.db, &t.tbl))?;
                    inner.beneath(what, (&t.db, &t.tbl), None)
                });
            };
            for c in cols {
                // (An expression is refused when it runs, or no such column.)
                let item = v.def.columns.iter().position(|d| d.name.eq_ignore_ascii_case(c)).and_then(|i| sel.items.get(i));
                let Some(SelItem::Expr(Expr::Col(q, n), _)) = item else { continue };
                let of = |t: &&Src| q.as_ref().map_or_else(|| matches!(&t.cols, Cols::Of(d) if d.column(n).is_some()), |q| means(&t.binding, q));
                for t in scope.iter().filter(of) {
                    if !inner.a.column(what, &t.db, &t.tbl, n) {
                        return Err(inner.on_column(what, &t.tbl, n));
                    }
                    inner.beneath(what, (&t.db, &t.tbl), Some(&[n.as_str()]))?;
                }
            }
            Ok(())
        })
    }

    /// A whole SELECT, its locks too.
    fn select(&self, sel: &'c Select) -> R {
        if self.whole(sel)? { self.names(sel, &mut Vec::new()) } else { Ok(()) }
    }

    /// What it needs of whole tables; are its columns to be looked at too?
    fn whole(&self, sel: &'c Select) -> Result<bool, Denied> {
        let some = self.tables(&tables_read(sel))?;
        // FOR UPDATE keeps others from writing: for those who may change
        // the table themselves.
        for t in tables_locked(sel) {
            let (db, tbl) = self.of(t);
            if !is_info_schema(db) && !self.some_column("UPDATE", db, tbl) && !self.allows("DELETE", db, tbl) {
                return Err(self.on_table("SELECT with locking clause", tbl));
            }
        }
        Ok(some)
    }

    /// `what` on every column of a table.
    fn every(&self, what: &str, (db, tbl): (&str, &str), def: &crate::catalog::TableDef) -> R {
        // (A hidden one is no column to grant.)
        if self.allows(what, db, tbl) || def.shown().iter().all(|c| self.column(what, db, tbl, &c.name)) { Ok(()) } else { Err(self.on_table(what, tbl)) }
    }

    // ---------- columns ----------

    fn src(&self, t: &'c TableRef) -> Src<'c> {
        let binding = t.alias.as_ref().unwrap_or(&t.name).to_lowercase();
        let (db, tbl) = self.of(t);
        let cols = match &t.sub {
            Some(q) => match (&t.cols, q.items.iter().map(crate::views::title).collect::<Vec<_>>()) {
                (Some(c), _) => Cols::Named(c.clone()),
                (None, c) if q.items.iter().any(|i| matches!(i, SelItem::Wild(_) | SelItem::Joined(_))) || c.is_empty() => Cols::Any,
                (None, c) => Cols::Named(c),
            },
            None if db == DERIVED_DB || is_info_schema(db) => Cols::Any,
            None => {
                let full = format!("{}.{}", db, tbl);
                match self.def_at(&full) {
                    Some(d) => Cols::Of(d),
                    None => Cols::Any,
                }
            }
        };
        Src { binding, db: db.into(), tbl: tbl.into(), cols, asked: self.asked, target: false }
    }

    /// MySQL looks for the rights to write on the database first. Are they
    /// all there, it does not look at those on the table: then SELECT on the
    /// table is not seen when its columns are read, only on the database or
    /// on the column.
    fn above(&self, t: &Src) -> bool {
        !t.asked.is_empty() && !self.own(&t.db, &t.tbl) && t.asked.iter().all(|w| self.a.allows(w, &t.db, None))
    }

    /// SELECT on a column of a table that a name stands for.
    fn reads(&self, t: &Src, col: &str) -> R {
        if !self.column("SELECT", &t.db, &t.tbl, col) || self.above(t) && !self.a.column_beside("SELECT", &t.db, &t.tbl, col) {
            return Err(self.on_column("SELECT", &t.tbl, col));
        }
        if t.target { self.reads_under(t, col) } else { Ok(()) }
    }

    /// ... on what is under it, if it is a column of a view. (That the view
    /// may be read was asked before.)
    fn reads_under(&self, t: &Src, col: &str) -> R {
        self.within(&t.db, &t.tbl, &|inner, v| {
            let sel = v.query_text();
            let mut res = Ok(());
            for (q, n) in columns_under(v, col) {
                let scope = sel.from.iter().flat_map(|f| inner.scope(f, &sel.joins)).filter(|s| q.map_or_else(|| matches!(&s.cols, Cols::Of(d) if d.column(n).is_some()), |q| means(&s.binding, q)));
                for s in scope {
                    res = res.and_then(|_| inner.reads(&Src { asked: t.asked, target: true, ..s }, n));
                }
            }
            res
        })
    }

    /// Is SELECT on the whole of it enough to read any column, whatever is
    /// asked beside?
    fn plain(&self, db: &str, tbl: &str) -> bool {
        is_info_schema(db) || self.own(db, tbl)
            || self.a.allows("SELECT", db, Some(tbl)) && self.view_at(&format!("{}.{}", db, tbl)).is_none()
                && (self.a.allows("SELECT", db, None) || !["INSERT", "UPDATE", "DELETE"].iter().any(|w| self.a.allows(w, db, None)))
    }

    fn scope(&self, table: &'c TableRef, joins: &'c [Join]) -> Vec<Src<'c>> {
        std::iter::once(table).chain(joins.iter().map(|j| &j.table)).map(|t| self.src(t)).collect()
    }

    /// Every column `sel` names. `outer`: the tables of the queries around it.
    fn names(&self, sel: &'c Select, outer: &mut Vec<Vec<Src<'c>>>) -> R {
        for (at, t) in sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)).enumerate() {
            let Some(q) = &t.sub else { continue };
            // LATERAL sees the tables before it, before the queries around.
            if t.lateral {
                outer.push(sel.from.iter().flat_map(|f| self.scope(f, &sel.joins[..at.max(1) - 1])).collect());
            }
            let res = self.names(q, outer);
            if t.lateral {
                outer.pop();
            }
            res?;
        }
        outer.push(sel.from.iter().flat_map(|f| self.scope(f, &sel.joins)).collect());
        let res = self.names_here(sel, outer);
        outer.pop();
        res?;
        sel.union.iter().try_for_each(|(_, m)| self.names(m, outer))
    }

    fn names_here(&self, sel: &'c Select, scopes: &mut Vec<Vec<Src<'c>>>) -> R {
        let mut titles: Vec<&str> = Vec::new();
        for i in &sel.items {
            match i {
                SelItem::Wild(_) if self.exists.is_some_and(|q| std::ptr::eq(q, sel)) && !self.asked.is_empty() => {}
                SelItem::Wild(of) => self.star(of.as_deref(), scopes)?,
                SelItem::Joined(_) => self.star(None, scopes)?,
                SelItem::Expr(e, alias) => {
                    self.expr(e, scopes)?;
                    titles.extend(alias.as_deref());
                }
            }
        }
        for e in sel.joins.iter().flat_map(|j| j.ons()).chain(&sel.filter) {
            self.expr(e, scopes)?;
        }
        self.natural(&sel.joins, scopes)?;
        // The name of what is selected stands for that, as when it runs
        // (query.rs): in HAVING anywhere, elsewhere only by itself.
        let titled = |e: &Expr| matches!(e, Expr::Col(None, n) if titles.iter().any(|t| t.eq_ignore_ascii_case(n)));
        for e in sel.group_by.iter().chain(sel.order_by.iter().map(|o| &o.0)).filter(|e| !titled(e)) {
            self.expr(e, scopes)?;
        }
        sel.having.iter().try_for_each(|e| self.exprs_but(e, scopes, &titled))
    }

    /// NATURAL compares the columns that both sides have, without naming them.
    fn natural(&self, joins: &[Join], scopes: &[Vec<Src<'c>>]) -> R {
        let Some(scope) = scopes.last() else { return Ok(()) };
        for (at, on) in joins.iter().enumerate().flat_map(|(i, j)| j.ons().into_iter().map(move |e| (i + 1, e))) {
            let mut sides = Vec::new();
            walk(on, &mut |x| if let Expr::Func(n, a) = x {
                if n == crate::parser::NATURAL {
                    let n = |i: usize| if let Some(Expr::Lit(Lit::Num(n))) = a.get(i) { n.parse().unwrap_or(0) } else { 0usize };
                    sides.push((n(0), n(1)));
                }
            });
            for (before, here) in sides {
                let (l, r) = (scope.get(at.saturating_sub(before)..at).unwrap_or_default(), scope.get(at..at + here).unwrap_or_default());
                // (Of a side whose columns are not known here: any may be.)
                let has = |side: &[Src], n: &str| side.iter().any(|t| match &t.cols {
                    Cols::Of(d) => d.column(n).is_some(),
                    Cols::Named(c) => c.iter().any(|c| c.eq_ignore_ascii_case(n)),
                    Cols::Any | Cols::Row(_) => true,
                });
                for (side, other) in [(l, r), (r, l)] {
                    for t in side {
                        let Cols::Of(d) = &t.cols else { continue };
                        for c in d.shown().iter().filter(|c| has(other, &c.name)) {
                            if !self.column("SELECT", &t.db, &t.tbl, &c.name) {
                                return Err(self.on_column("SELECT", &t.tbl, &c.name));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn star(&self, of: Option<&str>, scopes: &[Vec<Src<'c>>]) -> R {
        for t in scopes.last().into_iter().flatten().filter(|t| of.is_none_or(|w| means(&t.binding, w))) {
            if let Cols::Of(def) = &t.cols {
                self.every("SELECT", (&t.db, &t.tbl), def)?;
                if self.above(t) {
                    def.shown().iter().try_for_each(|c| self.reads(t, &c.name))?;
                }
            }
        }
        Ok(())
    }

    fn expr(&self, e: &'c Expr, scopes: &mut Vec<Vec<Src<'c>>>) -> R {
        self.exprs_but(e, scopes, &|_| false)
    }

    /// SELECT on every column `e` names, those of its subqueries too.
    fn exprs_but(&self, e: &'c Expr, scopes: &mut Vec<Vec<Src<'c>>>, but: &dyn Fn(&Expr) -> bool) -> R {
        let mut res = Ok(());
        walk(e, &mut |x| {
            if res.is_err() || but(x) {
                return;
            }
            res = match x {
                Expr::Col(q, n) if n == "*" => self.star(q.as_deref(), scopes),
                Expr::Col(q, n) => self.read(q.as_deref(), n, scopes),
                Expr::Exists(q) => Check { exists: Some(q), ..*self }.names(q, scopes),
                Expr::Subquery(q) => self.names(q, scopes),
                _ => Ok(()),
            };
        });
        res
    }

    /// SELECT on the column a name stands for: the innermost query that has
    /// it. One that several tables have (USING) is asked of each.
    fn read(&self, q: Option<&str>, n: &str, scopes: &[Vec<Src<'c>>]) -> R {
        if n.starts_with('@') {
            return Ok(());
        }
        // (MySQL asks nothing of what USING compares beyond SELECT.)
        let using = q.is_some_and(|q| q.starts_with(USING_LEFT));
        let q = q.filter(|_| !using);
        let mut lacks = None;
        for scope in scopes.iter().rev() {
            let (mut found, mut maybe) = (false, false);
            for t in scope.iter().filter(|t| q.is_none_or(|q| means(&t.binding, q))) {
                match &t.cols {
                    Cols::Of(def) if def.column(n).is_some() => {
                        found = true;
                        if !using {
                            self.reads(t, n)?;
                        } else if !self.column("SELECT", &t.db, &t.tbl, n) {
                            return Err(self.on_column("SELECT", &t.tbl, n));
                        }
                    }
                    // (A value of the new row, by the column it is for.)
                    Cols::Row(names) => if let Some((_, col)) = names.iter().find(|c| c.0.eq_ignore_ascii_case(n)) {
                        found = true;
                        // (Of a view MySQL asks only what is under it.)
                        if self.view_at(&format!("{}.{}", t.db, t.tbl)).is_some() { self.reads_under(t, col)? } else { self.reads(t, col)? }
                    },
                    // (Whether there is such a column is not said.)
                    Cols::Of(_) if !self.allows("SELECT", &t.db, &t.tbl) => drop(lacks.get_or_insert_with(|| t.tbl.clone())),
                    Cols::Of(_) => {}
                    Cols::Named(c) => found |= c.iter().any(|c| c.eq_ignore_ascii_case(n)),
                    Cols::Any => maybe = true,
                }
            }
            if found {
                return Ok(());
            }
            if maybe {
                lacks = None;
                break;
            }
        }
        lacks.map_or(Ok(()), |t| Err(self.on_column("SELECT", &t, n)))
    }

    /// `what` on these columns of a table (None: on all of it).
    fn write<'n>(&self, what: &str, (db, tbl): (&str, &str), cols: Option<impl Iterator<Item = &'n str>>) -> R {
        if self.allows(what, db, tbl) {
            return Ok(());
        }
        let Some(cols) = cols.filter(|_| self.some_column(what, db, tbl)) else { return Err(self.on_table(what, tbl)) };
        for c in cols {
            if !self.column(what, db, tbl, c) {
                return Err(self.on_column(what, tbl, c));
            }
        }
        Ok(())
    }

    // ---------- statements ----------

    fn stmt(&self, st: &'c Stmt) -> R {
        match st {
            Stmt::Select(sel) => self.select(sel),
            Stmt::Insert(i) => self.insert(i),
            Stmt::Update(u) => {
                let scope = self.scope(&u.table, &u.joins);
                let limited: Vec<&TableRef> = tables_updated(u).into_iter().filter(|t| !self.allows("UPDATE", self.db_of(t), &t.name)).collect();
                // The columns set that are (or may be) a table's.
                let set_of = |t: &TableRef| -> Vec<&'c str> {
                    let name = t.alias.as_ref().unwrap_or(&t.name);
                    let is = |q: &Option<String>, c: &str| match q {
                        // (Of two tables of that name the one that has it.)
                        Some(q) if q.eq_ignore_ascii_case(name) => true,
                        Some(q) => means(name, q) && scope.iter().any(|s| s.binding.eq_ignore_ascii_case(name) && !matches!(&s.cols, Cols::Of(d) if d.column(c).is_none())),
                        None => scope.len() == 1 || scope.iter().any(|s| s.binding.eq_ignore_ascii_case(name) && matches!(&s.cols, Cols::Of(d) if d.column(c).is_some())),
                    };
                    u.sets.iter().filter(|(q, c, _)| is(q, c)).map(|(_, c, _)| c.as_str()).collect()
                };
                for t in &limited {
                    if !self.some_column("UPDATE", self.db_of(t), &t.name) {
                        // (Among several tables MySQL names the column.)
                        match set_of(t).first() {
                            Some(c) if scope.len() > 1 => return Err(self.on_column("UPDATE", &t.name, c)),
                            None if scope.len() > 1 => {}
                            _ => return Err(self.on_table("UPDATE", &t.name)),
                        }
                    }
                }
                self.tables(&tables_in_exprs(u.sets.iter().map(|(_, _, e)| e).chain(&u.filter)))?;
                for t in &limited {
                    self.write("UPDATE", (self.db_of(t), &t.name), Some(set_of(t).into_iter())).or_else(|e| if e.code == 1142 && scope.len() > 1 { Ok(()) } else { Err(e) })?;
                }
                for t in tables_updated(u) {
                    self.through("UPDATE", self.of(t), Some(&set_of(t)))?;
                }
                let reads = u.sets.iter().map(|(_, _, e)| e).filter(|e| !is_default(e)).chain(&u.filter).chain(u.order_by.iter().map(|(e, _)| e));
                let one = u.joins.is_empty() && u.table.sub.is_none();
                let several = Check { asked: if one { &[] } else { &["UPDATE"] }, ..*self };
                several.changes(&u.table, &u.joins, &tables_updated(u), &["UPDATE"], reads.collect())
            }
            Stmt::Delete(d) => {
                let of = tables_deleted(d, self.db);
                for t in &of {
                    self.need("DELETE", self.of(t))?;
                    self.through("DELETE", self.of(t), None)?;
                }
                self.changes(&d.table, &d.joins, &of, &["DELETE"], d.filter.iter().chain(d.order_by.iter().map(|(e, _)| e)).collect())
            }
            Stmt::CreateTable(ct) => {
                let t = self.split(&ct.name);
                if !ct.temporary {
                    self.need_there("CREATE", t)?;
                } else if !self.a.allows(crate::acl::CREATE_TEMPORARY, t.0, None) {
                    return Err(self.on_db(t.0));
                }
                // CREATE TABLE ... SELECT: INSERT on the new table (not on a
                // temporary one), and what the query takes.
                if let Some(sel) = &ct.select {
                    if !ct.temporary {
                        self.need_there("INSERT", t)?;
                    }
                    self.select(sel)?;
                }
                // LIKE shows the other table's columns (P233): SELECT on it.
                // Of one with row security too: its rows are not read, and
                // its policies stay with it.
                if let Some(like) = &ct.like {
                    self.need("SELECT", self.split(like))?;
                }
                self.parents(t.0, &ct.foreign_keys)
            }
            // (CREATE stands for CREATE VIEW, which nadb does not grant by itself.)
            Stmt::CreateView(v) => {
                let t = self.split(&v.name);
                if !self.a.allows("CREATE", t.0, Some(t.1)) {
                    return Err(self.on_table("CREATE VIEW", t.1));
                }
                if v.replace {
                    self.need_there("DROP", t)?;
                }
                // Another account's rights are not one's own to give, nor to
                // keep: ALTER VIEW leaves the definer it does not name.
                let kept = if v.alter && v.definer.is_none() { self.view_at(&format!("{}.{}", t.0, t.1)).map(|v| &v.definer) } else { None };
                if v.names().or(kept).is_some_and(|d| *d != format!("{}@{}", self.a.who.0, self.a.who.1)) && !self.a.allows("CREATE USER", "*", None) {
                    return Err(global("CREATE USER"));
                }
                // Its tables are in its own database unless they say, and
                // none is temporary (1352).
                let depth = self.depth + usize::from(t.0 != self.db);
                Check { cat: self.cat, acl: self.acl, db: t.0, a: self.a, depth, asked: &[], exists: None }.select(&v.select)
            }
            Stmt::CreateTrigger(ct) => {
                let t = ct.table_of(&Session { database: self.db.into(), ..Session::default() });
                let t = t.split_once('.').unwrap_or(("", &t));
                // (It would see, and could change, every row that is written.)
                self.need_there("TRIGGER", t)?;
                self.whole_table("TRIGGER", t)?;
                // Another account's rights are not one's own to give.
                if ct.definer.as_ref().and_then(|d| d.as_ref()).is_some_and(|d| *d != format!("{}@{}", self.a.who.0, self.a.who.1)) && !self.a.allows("CREATE USER", "*", None) {
                    return Err(global("CREATE USER"));
                }
                Ok(())
            }
            Stmt::CreateProcedure(c) => {
                let (db, name) = c.place(&Session { database: self.db.into(), ..Session::default() });
                self.routine("CREATE ROUTINE", &db, &format!("{}.{}", db, name), c.returns.is_some(), false)?;
                if c.definer.as_ref().and_then(|d| d.as_ref()).is_some_and(|d| *d != format!("{}@{}", self.a.who.0, self.a.who.1)) && !self.a.allows("CREATE USER", "*", None) {
                    return Err(global("CREATE USER"));
                }
                Ok(())
            }
            Stmt::DropProcedure { name, function, .. } => {
                let (db, n) = self.split(name);
                self.routine("ALTER ROUTINE", db, &format!("{}.{}", db, n), *function, true)
            }
            Stmt::Event(e) => {
                let of = |n: &str| if crate::events::may(self.a, self.split(n).0) { Ok(()) } else { Err(self.on_db(self.split(n).0)) };
                of(&e.name)?;
                e.rename.as_deref().map_or(Ok(()), of)?;
                // (It runs with the rights of its definer.)
                if e.definer.as_ref().and_then(|d| d.as_ref()).is_some_and(|d| *d != format!("{}@{}", self.a.who.0, self.a.who.1)) && !self.a.allows("CREATE USER", "*", None) {
                    return Err(global("CREATE USER"));
                }
                Ok(())
            }
            Stmt::DropEvent { name, .. } => if crate::events::may(self.a, self.split(name).0) { Ok(()) } else { Err(self.on_db(self.split(name).0)) },
            // (No client can send it: it is read from no text.)
            Stmt::EventDue(_) => Ok(()),
            // (One that is not there is told when it runs, as MySQL.)
            Stmt::DropTrigger { name, .. } => match self.trigger(name) {
                Some(t) => self.need_there("TRIGGER", t).and_then(|()| self.whole_table("TRIGGER", t)),
                None => Ok(()),
            },
            Stmt::DropTable { temporary: true, .. } => Ok(()),
            Stmt::DropView { names, .. } => names.iter().try_for_each(|n| self.need_there("DROP", self.split(n))),
            Stmt::DropTable { names, .. } => names.iter().map(|n| self.split(n)).filter(|t| !self.own(t.0, t.1)).try_for_each(|t| self.need("DROP", t).and_then(|()| self.whole_table("DROP", t))),
            Stmt::Truncate(n) if self.own(self.split(n).0, self.split(n).1) => Ok(()),
            Stmt::Truncate(n) => self.need("DROP", self.split(n)).and_then(|()| self.whole_table("DROP", self.split(n))),
            Stmt::RenameTable(pairs) => pairs.iter().try_for_each(|(from, to)| self.renamed(self.split(from), self.split(to), true).and_then(|()| self.whole_table("ALTER", self.split(from)))),
            Stmt::CreateDatabase { name, .. } => if self.a.allows("CREATE", name, None) { Ok(()) } else { Err(self.on_db(name)) },
            Stmt::AlterDatabase { name, .. } => {
                let db = name.as_deref().unwrap_or(self.db);
                if self.a.allows("ALTER", db, None) { Ok(()) } else { Err(self.on_db(db)) }
            }
            Stmt::DropDatabase { name, .. } => {
                if !self.a.allows("DROP", name, None) {
                    return Err(self.on_db(name));
                }
                self.acl.security.keys().filter_map(|k| k.split_once('.')).filter(|t| t.0 == name).try_for_each(|t| self.whole_table("DROP", t))
            }
            Stmt::AlterTable(x) => {
                let t = self.split(&x.name);
                let what = if x.index_stmt { "INDEX" } else { "ALTER" };
                if !self.own(t.0, t.1) {
                    self.need(what, t)?;
                    self.whole_table(what, t)?;
                }
                for act in &x.actions {
                    match act {
                        AlterAction::RenameTable(to) => self.renamed(t, self.split(to), false)?,
                        AlterAction::Add(def) | AlterAction::Column { def, .. } => self.parents(t.0, &def.foreign_keys)?,
                        _ => {}
                    }
                }
                Ok(())
            }
            Stmt::Use(db) => if self.a.sees_db(db) { Ok(()) } else { Err(self.on_db(db)) },
            Stmt::Show(sh) => self.show(sh),
            _ => Ok(()),
        }
    }

    /// May it run the function of this name? (One that is not there is told
    /// when it runs.)
    fn call(&self, name: &str) -> R {
        let (db, n) = name.split_once('.').unwrap_or((self.db, name));
        let full = format!("{}.{}", db, n);
        if crate::procs::there(&full, self.cat) { self.routine("EXECUTE", db, &full, true, true) } else { Ok(()) }
    }

    /// May it make (`there` false), run or drop this procedure, or function?
    fn routine(&self, what: &str, db: &str, full: &str, function: bool, there: bool) -> R {
        if self.a.allows(what, db, None) || there && crate::procs::may(self.a, what, full, function, self.cat) {
            return Ok(());
        }
        if !there {
            return Err(self.on_db(db));
        }
        Err(Denied { code: 1370, text: format!("{} command denied to user '{}'@'{}' for routine '{}'", what.to_ascii_lowercase(), self.a.who.0, self.a.who.1, full) })
    }

    /// The table of the trigger of that name.
    fn trigger(&self, name: &str) -> Option<(&'c str, &'c str)> {
        let full = if name.contains('.') { name.to_string() } else { format!("{}.{}", self.db, name) };
        crate::triggers::find_in(&full, self.cat).and_then(|t| t.table.split_once('.'))
    }

    /// As MySQL: ALTER and DROP on the old name, CREATE and INSERT on the new.
    fn renamed(&self, from: (&str, &str), to: (&str, &str), alter: bool) -> R {
        if alter {
            self.need_there("ALTER", from)?;
            self.need_there("DROP", from)?;
        }
        self.need("DROP", from)?;
        self.need_there("CREATE", to)?;
        self.need_there("INSERT", to)
    }

    /// A foreign key reads its parent (a refused child row says whether a
    /// parent row exists) and blocks deletes there: REFERENCES on every
    /// parent, or on the columns it names. (A bare name is in the child's
    /// database, not the session's.)
    fn parents(&self, db: &str, keys: &[ForeignKey]) -> R {
        keys.iter().try_for_each(|fk| {
            let t = crate::ddl::ref_parts(&fk.ref_table, db);
            self.write("REFERENCES", t, Some(fk.ref_columns.iter().map(|c| c.as_str())))
        })
    }

    fn insert(&self, i: &'c Insert) -> R {
        let t = self.split(&i.table);
        // Whole tables first, as MySQL, then the columns.
        let some = |what: &str| if self.some_column(what, t.0, t.1) { Ok(()) } else { Err(self.on_table(what, t.1)) };
        some("INSERT")?;
        if i.replace {
            self.need("DELETE", t)?;
        }
        if !i.on_duplicate.is_empty() {
            some("UPDATE")?;
        }
        let sel = i.select.as_ref().map(|sel| self.whole(sel).map(|names| (sel, names))).transpose()?;
        let full = format!("{}.{}", t.0, t.1);
        let def = self.def_at(&full);
        match i.columns.as_ref().filter(|c| !c.is_empty()) {
            Some(c) => self.write("INSERT", t, Some(c.iter().map(|c| c.as_str())))?,
            None => match def {
                Some(def) => self.every("INSERT", t, def)?,
                None => self.need("INSERT", t)?,
            },
        }
        if self.cat.views.contains_key(&full) {
            let all = || def.iter().flat_map(|d| d.shown()).map(|c| c.name.as_str()).collect::<Vec<_>>();
            let cols = i.columns.as_ref().filter(|c| !c.is_empty()).map_or_else(all, |c| c.iter().map(|c| c.as_str()).collect());
            self.through("INSERT", t, Some(&cols))?;
            if i.replace {
                self.beneath("DELETE", t, None)?;
            }
            self.beneath("UPDATE", t, Some(&i.on_duplicate.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>()))?;
        }
        if let Some((sel, true)) = sel {
            self.names(sel, &mut Vec::new())?;
        }
        // What the new row reads of itself takes SELECT, as if of the table.
        let asked: &[&str] = if i.replace { &["INSERT", "DELETE"] } else if i.on_duplicate.is_empty() { &["INSERT"] } else { &["INSERT", "UPDATE"] };
        let target = || Src { binding: t.1.to_lowercase(), db: t.0.into(), tbl: t.1.into(), cols: def.map_or(Cols::Any, Cols::Of), asked, target: true };
        let some = self.tables(&tables_in_exprs(i.rows.iter().flatten()))?;
        let plain = self.plain(t.0, t.1);
        if some || !plain {
            let mut scopes = vec![vec![target()]];
            i.rows.iter().flatten().filter(|e| !is_default(e)).try_for_each(|e| self.expr(e, &mut scopes))?;
        }
        if i.on_duplicate.is_empty() {
            return Ok(());
        }
        self.write("UPDATE", t, Some(i.on_duplicate.iter().map(|(c, _)| c.as_str())))?;
        self.tables(&tables_in_exprs(i.on_duplicate.iter().map(|(_, e)| e)))?;
        if plain && i.select.is_none() && !i.on_duplicate.iter().any(|(_, e)| asks(e)) {
            return Ok(());
        }
        let mut scope = vec![target()];
        if let Some((name, names)) = &i.row_alias {
            let of: Vec<String> = match i.columns.as_ref().filter(|c| !c.is_empty()) {
                Some(c) => c.clone(),
                None => def.iter().flat_map(|d| d.shown()).map(|c| c.name.clone()).collect(),
            };
            let cols = Cols::Row(names.clone().unwrap_or_else(|| of.clone()).into_iter().zip(of).collect());
            scope.push(Src { binding: name.to_lowercase(), cols, ..target() });
        }
        if let Some(sel) = i.select.as_ref().filter(|s| s.from.is_some()) {
            scope.extend(self.scope(sel.from.as_ref().unwrap(), &sel.joins));
        }
        let mut scopes = vec![scope];
        i.on_duplicate.iter().filter(|(_, e)| !is_default(e)).try_for_each(|(_, e)| self.expr(e, &mut scopes))
    }

    /// The rest of an UPDATE or DELETE: SELECT on the columns it reads, of
    /// the tables it changes (`of`, for which `asked` was) and of those
    /// joined to them.
    fn changes(&self, table: &'c TableRef, joins: &'c [Join], of: &[&TableRef], asked: &'static [&'static str], reads: Vec<&'c Expr>) -> R {
        self.tables(&tables_in_exprs(reads.iter().copied()))?;
        let whole = |t: &TableRef| is_info_schema(self.db_of(t)) || self.allows("SELECT", self.db_of(t), &t.name);
        let joined = tables_joined(table, joins);
        let others: Vec<&TableRef> = joined.iter().copied().filter(|t| !of.iter().any(|o| std::ptr::eq(*o, *t))).collect();
        self.tables(&others)?;
        // (A view may be named where it cannot be changed.)
        if joined.iter().all(|t| whole(t) && self.plain(self.db_of(t), &t.name)) && !reads.iter().any(|e| asks(e)) {
            return Ok(());
        }
        for (at, t) in std::iter::once(table).chain(joins.iter().map(|j| &j.table)).enumerate() {
            if let Some(q) = &t.sub {
                let mut near = if t.lateral { vec![self.scope(table, &joins[..at.max(1) - 1])] } else { Vec::new() };
                self.names(q, &mut near)?;
            }
        }
        let mut scope = self.scope(table, joins);
        for (s, t) in scope.iter_mut().zip(std::iter::once(table).chain(joins.iter().map(|j| &j.table))) {
            if of.iter().any(|o| std::ptr::eq(*o, t)) {
                (s.asked, s.target) = (asked, true);
            }
        }
        let mut scopes = vec![scope];
        self.natural(joins, &scopes)?;
        reads.into_iter().chain(joins.iter().flat_map(|j| j.ons())).try_for_each(|e| self.expr(e, &mut scopes))
    }

    fn db_of<'x>(&'x self, t: &'x TableRef) -> &'x str {
        t.db.as_deref().unwrap_or(self.db)
    }

    fn show(&self, sh: &'c Show) -> R {
        let there = |(db, tbl): (&str, &str)| {
            let full = format!("{}.{}", db, tbl);
            is_info_schema(db) || self.cat.tables.contains_key(&full) || self.cat.views.contains_key(&full)
        };
        match sh {
            Show::Columns { table, .. } | Show::Index(table) | Show::CreateTable(table) if self.own(self.of(table).0, self.of(table).1) => Ok(()),
            Show::Only { show, .. } => self.show(show),
            // What it tells is for those who may run the statement, and may
            // read what it reads themselves.
            Show::Explain { stmt, .. } => {
                self.stmt(stmt)?;
                for n in crate::query::explain::needs(&Stmt::Show(sh.clone()), self.cat, &Session { database: self.db.into(), ..Session::default() }) {
                    let (db, tbl) = n.table.split_once('.').unwrap_or(("", &n.table));
                    if !self.a.allows("SELECT", db, Some(tbl)) {
                        return Err(Denied { code: 1345, text: "EXPLAIN/SHOW can not be issued; lacking privileges for underlying table".into() });
                    }
                }
                Ok(())
            }
            // CHECK takes SELECT, the others INSERT too; on a column is enough.
            Show::Upkeep(op, tables) => {
                for t in tables {
                    let (db, tbl) = self.of(t);
                    if is_info_schema(db) || self.own(db, tbl) {
                        continue;
                    }
                    if op.checksum() {
                        // A checksum includes every column, even without a projection.
                        self.need("SELECT", (db, tbl))?;
                        continue;
                    }
                    for what in ["SELECT", "INSERT"].into_iter().take(if *op == Upkeep::Check { 1 } else { 2 }) {
                        if !self.some_column(what, db, tbl) {
                            self.need(what, (db, tbl))?;
                        }
                    }
                    if *op == Upkeep::Check && self.view_at(&format!("{}.{}", db, tbl)).is_some() {
                        self.tables(&[t])?; // (what it reads)
                    }
                }
                Ok(())
            }
            Show::ProcedureCode(n) => {
                let (db, name) = self.split(n);
                self.routine("EXECUTE", db, &format!("{}.{}", db, name), false, true)
            }
            Show::CreateTrigger(n) => match self.trigger(n) {
                Some((db, t)) if !self.a.allows("TRIGGER", db, Some(t)) => Err(global("TRIGGER")),
                _ => Ok(()),
            },
            Show::Tables { db, .. } | Show::Triggers { db, .. } => {
                let db = db.as_deref().unwrap_or(self.db);
                if db.is_empty() || self.a.sees_db(db) { Ok(()) } else { Err(self.on_db(db)) }
            }
            Show::CreateDatabase { name, .. } => if self.a.sees_db(name) { Ok(()) } else { Err(self.on_db(name)) },
            Show::Columns { table, .. } | Show::Index(table) => {
                let t = self.of(table);
                if self.a.describes(t.0, t.1) || !there(t) { Ok(()) } else { Err(self.on_table("SELECT", t.1)) }
            }
            // The definition: a view's is for those who may read all of it.
            Show::CreateTable(table) | Show::CreateView(table) => {
                let t = self.of(table);
                if is_info_schema(t.0) {
                    return Ok(());
                }
                if self.cat.views.contains_key(&format!("{}.{}", t.0, t.1)) {
                    return if self.a.allows("SELECT", t.0, Some(t.1)) { Ok(()) } else { Err(self.on_table("SHOW VIEW", t.1)) };
                }
                if self.a.on_table(t.0, t.1) || !there(t) && self.a.sees(t.0, t.1) { Ok(()) } else { Err(self.on_table("SHOW", t.1)) }
            }
            _ => Ok(()),
        }
    }
}

/// May `q` before a column stand for the table that goes by `binding`?
/// (fullname.rs: `t` for either of two tables t, then it is asked of both.
/// Of a name of three parts that was not resolved, the table's.)
fn means(binding: &str, q: &str) -> bool {
    crate::fullname::called(binding, q.rsplit(crate::query::upsert::OF_DB).next().unwrap_or(q))
}

/// The word DEFAULT for a value: no column.
fn is_default(e: &Expr) -> bool {
    matches!(e, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT"))
}

/// The names that a column of a view stands for, in its SELECT.
fn columns_under<'v>(v: &'v View, col: &str) -> Vec<(Option<&'v str>, &'v str)> {
    let mut out = Vec::new();
    if let Some(SelItem::Expr(e, _)) = v.def.columns.iter().position(|d| d.name.eq_ignore_ascii_case(col)).and_then(|i| v.query_text().items.get(i)) {
        walk(e, &mut |x| if let Expr::Col(q, n) = x { out.push((q.as_deref(), n.as_str())) });
    }
    out
}

/// Is there a subquery in it?
fn asks(e: &Expr) -> bool {
    let mut any = false;
    walk(e, &mut |x| any |= matches!(x, Expr::Subquery(_) | Expr::Exists(_)));
    any
}

/// Whose rights a view is read and written with (SQL SECURITY DEFINER).
pub fn definer_of(v: &View) -> crate::acl::Who {
    v.definer.rsplit_once('@').map_or((v.definer.clone(), "%".into()), |(u, h)| (u.into(), h.into()))
}

fn broken(v: &View) -> Denied {
    Denied { code: 1356, text: format!("View '{}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them", v.name) }
}

pub fn global(privilege: &str) -> Denied {
    Denied { code: 1227, text: format!("Access denied; you need (at least one of) the {} privilege(s) for this operation", privilege) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    /// Tables of a small shop, and `GRANT`s as rows: (who, db, tbl, privs),
    /// or with a column (who, db, tbl, col, privs).
    fn setup(grants: &[(&str, &str, &str, &str)], cols: &[(&str, &str, &str, &str, &str)]) -> Db {
        let mut db = Db::new();
        for sql in [
            "CREATE TABLE t (a INT PRIMARY KEY, b INT, c VARCHAR(9), d INT)",
            "CREATE TABLE u (id INT PRIMARY KEY, x INT)",
            "CREATE TABLE other.o (id INT PRIMARY KEY)",
        ] {
            db.ok(sql);
        }
        db.s.database = "nadb_system".into();
        for sql in [
            "CREATE TABLE users (user VARCHAR(80), host VARCHAR(255), PRIMARY KEY (user, host))",
            "CREATE TABLE grants (user VARCHAR(80), host VARCHAR(255), db VARCHAR(64), tbl VARCHAR(64), privs VARCHAR(512), PRIMARY KEY (user, host, db, tbl))",
            "CREATE TABLE column_grants (user VARCHAR(80), host VARCHAR(255), db VARCHAR(64), tbl VARCHAR(64), col VARCHAR(64), privs VARCHAR(512), PRIMARY KEY (user, host, db, tbl, col))",
            "INSERT INTO users VALUES ('ann', '%'), ('own', '%')",
        ] {
            db.ok(sql);
        }
        for (w, d, t, p) in grants {
            db.ok(&format!("INSERT INTO grants VALUES ('{}', '%', '{}', '{}', '{}')", w, d, t, p));
        }
        for (w, d, t, c, p) in cols {
            db.ok(&format!("INSERT INTO column_grants VALUES ('{}', '%', '{}', '{}', '{}', '{}')", w, d, t, c, p));
        }
        db.s.database = "app".into();
        db
    }

    /// 0: it may.
    fn code(db: &Db, sql: &str) -> u16 {
        let cat = db.cat();
        let a = cat.acl.access(&("ann".into(), "%".into()), None);
        check(&Db::stmt(sql), &cat, &cat.acl, &db.s, &a).err().map_or(0, |d| d.code)
    }

    /// EXECUTE, wherever a stored function stands in a statement: also where
    /// the rights on the tables are had as a whole, or no table is read.
    #[test]
    fn stored_functions() {
        let all = ("ann", "app", "*", "SELECT,INSERT,UPDATE,DELETE");
        let statements = ["SELECT f()", "SELECT app.F()", "SELECT a FROM t ORDER BY f()", "SELECT a FROM t GROUP BY a HAVING f() = 1", "SELECT 1 FROM t JOIN u ON u.id = f()", "SELECT SUM(a) OVER (ORDER BY f()) FROM t",
            "SELECT 1 FROM t WHERE EXISTS (SELECT f())", "SELECT * FROM (SELECT f() x) q", "WITH q AS (SELECT f() x) SELECT 1 FROM q", "SELECT 1 UNION SELECT f()", "SELECT IF(1, 2, f())", "INSERT INTO t (a) VALUES (f())",
            "INSERT INTO t (a) SELECT f()", "INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE a = f()", "UPDATE t SET a = f()", "UPDATE t SET a = 1 WHERE f() = 1", "DELETE FROM t WHERE f() = 1", "EXPLAIN SELECT f()"];
        for (grants, want) in [(vec![all], 1370), (vec![("ann", "app", "*", "SELECT,INSERT,UPDATE,DELETE,EXECUTE")], 0), (vec![all, ("ann", "other", "*", "EXECUTE")], 1370)] {
            let db = setup(&grants, &[]);
            db.ok("CREATE FUNCTION f() RETURNS INT NO SQL RETURN 1");
            for sql in statements {
                assert_eq!(code(&db, sql), want, "{sql} {grants:?}");
            }
            assert_eq!(code(&db, "CREATE FUNCTION g() RETURNS INT NO SQL RETURN 1"), 1044);
            assert_eq!(code(&db, "DROP FUNCTION f"), 1370);
            assert_eq!(code(&db, "SELECT nope()"), 0, "told when it runs");
        }
        // A view asks it of whom it runs for.
        for (owner, security, want) in [("SELECT,EXECUTE", "DEFINER", 0), ("SELECT", "DEFINER", 1356), ("SELECT,EXECUTE", "INVOKER", 1356)] {
            let db = setup(&[all, ("own", "app", "*", owner)], &[]);
            db.ok("CREATE FUNCTION f() RETURNS INT NO SQL RETURN 1");
            db.ok(&format!("CREATE DEFINER=own@`%` SQL SECURITY {security} VIEW w AS SELECT a, f() x FROM t"));
            assert_eq!(code(&db, "SELECT a FROM w"), want, "{owner} {security}");
        }
    }

    /// Both rights to routines stand for EVENT; another account as definer
    /// is for who may make accounts.
    #[test]
    fn events() {
        const NEW: &str = "ON SCHEDULE EVERY 1 DAY DISABLE DO DO 1";
        for (grants, want) in [(vec![("ann", "app", "*", "SELECT,CREATE ROUTINE")], 1044), (vec![("ann", "app", "*", "CREATE ROUTINE,ALTER ROUTINE")], 0), (vec![("ann", "other", "*", "CREATE ROUTINE,ALTER ROUTINE")], 1044)] {
            let db = setup(&grants, &[]);
            db.ok(&format!("CREATE EVENT e {NEW}"));
            for sql in [&format!("CREATE EVENT n {NEW}"), "ALTER EVENT e ENABLE", "DROP EVENT e"] {
                assert_eq!(code(&db, sql), want, "{sql} {grants:?}");
            }
            assert_ne!(code(&db, "ALTER EVENT e RENAME TO other.e"), 0, "a right to both is needed");
            assert_eq!(code(&db, &format!("CREATE DEFINER=root@`%` EVENT n {NEW}")), if want == 0 { 1227 } else { 1044 });
        }
    }

    #[test]
    fn tables_and_databases() {
        let db = setup(&[("ann", "app", "t", "SELECT,INSERT"), ("ann", "other", "*", "SELECT")], &[]);
        for (sql, want) in [
            ("SELECT * FROM t", 0),
            ("SELECT * FROM t JOIN other.o ON o.id = t.a", 0),
            ("SELECT * FROM u", 1142),
            ("SELECT 1 FROM t WHERE EXISTS (SELECT 1 FROM u)", 1142),
            ("SELECT (SELECT max(id) FROM u)", 1142),
            ("SELECT 1 FROM t ORDER BY (SELECT max(id) FROM u)", 1142),
            ("SELECT a FROM t UNION SELECT id FROM u", 1142),
            ("WITH q AS (SELECT id FROM u) SELECT 1 FROM q", 1142),
            ("SELECT * FROM (SELECT id FROM u) q", 1142),
            ("INSERT INTO t (a) VALUES (1)", 0),
            ("INSERT INTO t (a) VALUES ((SELECT max(id) FROM u))", 1142),
            ("INSERT INTO t (a) SELECT id FROM u", 1142),
            ("INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE b = 1", 1142),
            ("REPLACE INTO t (a) VALUES (1)", 1142),
            ("UPDATE t SET b = 1", 1142),
            ("DELETE FROM t", 1142),
            ("SELECT * FROM t FOR UPDATE", 1142),
            ("CREATE TABLE app.n (a INT PRIMARY KEY)", 1142),
            ("DROP TABLE t", 1142),
            ("TRUNCATE TABLE t", 1142),
            ("DROP DATABASE app", 1044),
            ("USE app", 0),
            ("USE nadb_system", 1044),
            ("SHOW TABLES FROM nadb_system", 1044),
            ("SELECT * FROM nadb_system.grants", 1142),
            ("SHOW CREATE TABLE u", 1142),
            ("SHOW COLUMNS FROM u", 1142),
            ("SELECT * FROM information_schema.tables", 0),
            ("EXPLAIN SELECT * FROM u", 1142),
        ] {
            assert_eq!(code(&db, sql), want, "{}", sql);
        }
    }

    #[test]
    fn columns() {
        let db = setup(&[], &[("ann", "app", "t", "a", "SELECT,INSERT"), ("ann", "app", "t", "b", "SELECT,UPDATE")]);
        for (sql, want) in [
            ("SELECT a, b FROM t", 0),
            ("SELECT A FROM t x WHERE x.B = 1 ORDER BY a", 0),
            ("SELECT count(*) FROM t", 0),
            ("SELECT * FROM t", 1142),
            ("SELECT t.* FROM t", 1142),
            ("SELECT b FROM t FOR UPDATE", 0),
            ("SELECT c FROM t", 1143),
            ("SELECT nosuch FROM t", 1143),
            ("SELECT a FROM t WHERE c = 'x'", 1143),
            ("SELECT a FROM t GROUP BY a, c", 1143),
            ("SELECT a FROM t GROUP BY a HAVING max(c) > 'x'", 1143),
            ("SELECT a FROM t ORDER BY c", 1143),
            ("SELECT a AS c FROM t ORDER BY c", 0),
            ("SELECT a AS c FROM t WHERE c = 1", 1143),
            ("SELECT a AS c FROM t ORDER BY concat(c, '')", 1143),
            ("SELECT x.a FROM t x JOIN t y ON x.a = y.d", 1143),
            ("SELECT a FROM t WHERE EXISTS (SELECT 1 FROM t z WHERE z.a = t.c)", 1143),
            ("SELECT q.a FROM (SELECT a, c FROM t) q", 1143),
            ("SELECT q.a FROM (SELECT a, b FROM t) q", 0),
            ("SELECT sum(b) OVER (ORDER BY c) FROM t", 1143),
            ("INSERT INTO t (a) VALUES (1)", 0),
            ("INSERT INTO t (a, b) VALUES (1, 2)", 1143),
            ("INSERT INTO t VALUES (1, 2, 'x', 3)", 1142),
            ("INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE b = b + 1", 0),
            ("INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE b = d", 1143),
            ("INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE c = 'x'", 1143),
            ("UPDATE t SET b = 1 WHERE a = 1", 0),
            ("UPDATE t SET b = d", 1143),
            ("UPDATE t SET b = 1 WHERE c = 'x'", 1143),
            ("UPDATE t SET c = 'x'", 1143),
            ("UPDATE t SET b = 1 ORDER BY c LIMIT 1", 1143),
            ("DELETE FROM t WHERE a = 1", 1142),
        ] {
            assert_eq!(code(&db, sql), want, "{}", sql);
        }
    }

    #[test]
    fn views_run_with_the_rights_they_say() {
        let mut db = setup(&[("ann", "app", "v_own", "SELECT"), ("ann", "app", "v_inv", "SELECT"), ("ann", "app", "v_bad", "SELECT"), ("own", "app", "*", "SELECT")], &[]);
        db.s.user = "own".into();
        db.s.host = "%".into();
        db.ok("CREATE VIEW v_own AS SELECT id FROM u");
        db.ok("CREATE SQL SECURITY INVOKER VIEW v_inv AS SELECT id FROM u");
        db.ok("CREATE VIEW v_bad AS SELECT id FROM other.o");
        assert_eq!(code(&db, "SELECT * FROM v_own"), 0);
        assert_eq!(code(&db, "SELECT * FROM u"), 1142);
        // (The definer cannot read it; the asker cannot.)
        assert_eq!(code(&db, "SELECT * FROM v_bad"), 1356);
        assert_eq!(code(&db, "SELECT * FROM v_inv"), 1356);
        assert_eq!(code(&db, "SELECT 1 FROM t WHERE a IN (SELECT id FROM v_inv)"), 1142);
        assert_eq!(code(&db, "SHOW CREATE VIEW v_own"), 0);
        // What the definer may no longer do, its view may not either.
        db.s.database = "nadb_system".into();
        db.ok("DELETE FROM grants WHERE user = 'own'");
        db.s.database = "app".into();
        assert_eq!(code(&db, "SELECT * FROM v_own"), 1356);
    }

    /// A view reads with its definer's rights: to name another account
    /// there, or to alter another's view and leave him, takes CREATE USER,
    /// however near the name and whatever the statement.
    #[test]
    fn a_view_in_the_name_of_another_takes_create_user() {
        let mine = [("ann", "app", "*", "SELECT,CREATE,DROP"), ("own", "app", "*", "SELECT")];
        let some = [("ann", "app", "*", "SELECT,CREATE,DROP,ALTER,INSERT,UPDATE,DELETE"), ("own", "*", "*", "CREATE USER")];
        let with = [("ann", "app", "*", "SELECT,CREATE,DROP"), ("ann", "*", "*", "CREATE USER")];
        for (grants, other) in [(&mine[..], 1227), (&some[..], 1227), (&with[..], 0)] {
            let db = setup(grants, &[]);
            db.ok("CREATE DEFINER = 'ann'@'%' VIEW v AS SELECT id FROM u");
            for start in ["CREATE {} VIEW w", "CREATE OR REPLACE {} VIEW v", "CREATE OR REPLACE {} SQL SECURITY INVOKER VIEW v", "ALTER {} VIEW v", "ALTER {} SQL SECURITY INVOKER VIEW v"] {
                let sql = |definer: &str| format!("{} AS SELECT id FROM u", start.replace("{}", definer));
                for own in ["", "DEFINER = 'ann'@'%'", "DEFINER = ann", "DEFINER = CURRENT_USER"] {
                    assert_eq!(code(&db, &sql(own)), 0, "{}", sql(own));
                }
                for of in ["'own'@'%'", "'ann'@'localhost'", "'an'@'%'", "'anna'@'%'", "'root'@'%'", "'nobody'@'%'", "''@'%'"] {
                    let sql = sql(&format!("DEFINER = {}", of));
                    assert_eq!(code(&db, &sql), other, "{}", sql);
                }
            }
            // The view of another: altered with his name left, taken over,
            // or made anew in one's own.
            for whose in ["'own'@'%'", "'ann'@'localhost'", "'nobody'@'%'"] {
                for security in ["DEFINER", "INVOKER"] {
                    db.ok(&format!("CREATE OR REPLACE DEFINER = {} SQL SECURITY {} VIEW v AS SELECT id FROM u", whose, security));
                    for (start, want) in [("ALTER", other), ("ALTER SQL SECURITY INVOKER", other), ("ALTER ALGORITHM = MERGE", other), ("ALTER DEFINER = CURRENT_USER", 0), ("ALTER DEFINER = ann", 0), ("CREATE OR REPLACE", 0)] {
                        for name in ["v", "app.v"] {
                            let sql = format!("{} VIEW {} AS SELECT id FROM u", start, name);
                            assert_eq!(code(&db, &sql), want, "{} of {}", sql, whose);
                        }
                    }
                }
            }
        }
    }

    /// A write through a view: the asker's rights on the view's columns, and
    /// those of whom it is run for on the columns under them, as MySQL.
    #[test]
    fn views_are_written_with_the_rights_they_say() {
        let w = "SELECT,INSERT,UPDATE,DELETE";
        let mut db = setup(
            &[("ann", "app", "v", w), ("ann", "app", "all_", w), ("ann", "app", "vv", w), ("ann", "app", "inv", w), ("ann", "app", "blind", w), ("own", "app", "t", "SELECT"), ("own", "app", "v", w), ("ann", "app", "t", "SELECT"), ("own", "app", "u", w), ("own", "app", "vv", "UPDATE"), ("only", "app", "t", w)],
            &[("own", "app", "t", "b", "UPDATE,INSERT"), ("own", "app", "t", "a", "INSERT"), ("ann", "app", "some", "x", "SELECT,UPDATE,INSERT"), ("ann", "app", "some", "id", "INSERT"), ("ann", "app", "t", "d", "UPDATE")],
        );
        db.s.user = "own".into();
        db.s.host = "%".into();
        db.ok("CREATE VIEW v AS SELECT a, b AS bb, c, b + 1 AS e FROM t WHERE d > 0");
        db.ok("CREATE VIEW all_ (k, y) AS SELECT * FROM u");
        db.ok("CREATE VIEW vv AS SELECT a, bb AS x, c FROM v");
        db.ok("CREATE SQL SECURITY INVOKER VIEW inv AS SELECT a, d, b FROM t");
        db.ok("CREATE VIEW some AS SELECT id, x, x AS secret FROM u WHERE x < 9 WITH CHECK OPTION");
        db.ok("CREATE DEFINER = 'nobody'@'%' VIEW blind AS SELECT a, b FROM t");
        for (sql, want) in [
            ("UPDATE v SET bb = 1 WHERE c = 'x'", 0),
            ("UPDATE v SET c = 'x'", 1356),
            ("UPDATE v SET bb = 1, c = 'x'", 1356),
            ("UPDATE v JOIN t ON t.a = v.a SET v.bb = t.d", 0),
            ("UPDATE v JOIN t ON t.a = v.a SET v.c = 'x'", 1356),
            ("UPDATE t JOIN v ON t.a = v.a SET t.d = v.bb", 0),
            ("UPDATE t JOIN v ON t.a = v.a SET c = 'x'", 1143),
            ("DELETE FROM v", 1356),
            ("INSERT INTO v (a, bb) VALUES (1, 2)", 0),
            ("INSERT INTO v (a, c) VALUES (1, 'x')", 1356),
            ("INSERT INTO v VALUES (1, 2, 'x', 3)", 1356),
            ("REPLACE INTO v (a, bb) VALUES (1, 2)", 1356),
            ("INSERT INTO v (a, bb) VALUES (1, 2) ON DUPLICATE KEY UPDATE bb = 3", 0),
            ("INSERT INTO v (a, bb) VALUES (1, 2) ON DUPLICATE KEY UPDATE c = 'x'", 1356),
            // Through a view of a view: on each.
            ("UPDATE vv SET x = 1", 0),
            ("UPDATE vv SET c = 'x'", 1356),
            ("DELETE FROM vv", 1356),
            // A `*` stands for the columns it was then.
            ("UPDATE all_ SET y = 1 WHERE k = 2", 0),
            ("DELETE FROM all_ WHERE k = 2", 0),
            ("INSERT INTO all_ VALUES (1, 2)", 0),
            // With the asker's own rights.
            ("UPDATE inv SET d = 1", 0),
            ("UPDATE inv SET b = 1", 1356),
            ("INSERT INTO inv (a) VALUES (1)", 1356),
            // Its definer has none.
            ("UPDATE blind SET b = 1", 1356),
            // Rights on some of the view's columns.
            ("UPDATE some SET x = x + 1 WHERE x > 1", 0),
            ("UPDATE some SET x = 1 WHERE secret = 4", 1143),
            ("UPDATE some SET x = secret", 1143),
            ("UPDATE some SET secret = 1", 1143),
            ("DELETE FROM some", 1142),
            ("INSERT INTO some (id, x) VALUES (1, 2)", 0),
            ("INSERT INTO some (id, secret) VALUES (1, 2)", 1143),
            ("INSERT INTO some (id, x) VALUES (1, 2) ON DUPLICATE KEY UPDATE x = secret", 1143),
            ("EXPLAIN UPDATE some SET secret = 1", 1143),
            ("EXPLAIN UPDATE inv SET b = 1", 1356),
            ("EXPLAIN UPDATE all_ SET y = 1", 1345),
        ] {
            assert_eq!(code(&db, sql), want, "{}", sql);
        }
    }

    /// As measured on MySQL 8.0: SELECT on the table is not seen where the
    /// rights to write are all on the database.
    #[test]
    fn select_on_the_table_beside_rights_to_write_on_the_database() {
        let writes = ("ann", "app", "*", "INSERT,UPDATE,DELETE");
        let reads = [("ann", "app", "t", "SELECT"), ("ann", "app", "u", "SELECT"), ("ann", "app", "i", "SELECT")];
        let cases = [
            ("DELETE FROM t", 0),
            ("DELETE FROM t WHERE b = 1", 1143),
            ("DELETE FROM t ORDER BY b LIMIT 1", 1143),
            ("DELETE x FROM t x JOIN t y ON x.b = y.b", 1143),
            ("DELETE x FROM t x JOIN t y ON y.b = 1", 0),
            ("DELETE x FROM t x JOIN t y USING (b)", 0),
            ("DELETE FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.x = t.b)", 1143),
            ("DELETE FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.x = 1)", 0),
            ("UPDATE t SET b = 1", 0),
            ("UPDATE t SET b = DEFAULT", 0),
            ("UPDATE t SET b = b", 1143),
            ("UPDATE t SET b = 1 WHERE EXISTS (SELECT x FROM u)", 0),
            // An UPDATE of several tables asks UPDATE of each.
            ("UPDATE t JOIN u ON u.x = 1 SET t.b = 1", 1143),
            ("UPDATE t JOIN (SELECT * FROM u) y SET t.b = 1", 1143),
            ("UPDATE t JOIN u SET t.b = 1 WHERE EXISTS (SELECT x FROM u)", 1143),
            ("UPDATE t JOIN u SET t.b = 1 WHERE EXISTS (SELECT * FROM u)", 0),
            ("INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE b = 5", 0),
            ("INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE b = b", 1143),
            ("INSERT INTO t (a) VALUES (1) AS n (z) ON DUPLICATE KEY UPDATE b = z", 1143),
            ("INSERT INTO t (a, b) VALUES (1, a)", 1143),
            ("INSERT INTO t (a, b) VALUES (1, DEFAULT)", 0),
            ("INSERT INTO t (a) SELECT b FROM t", 0),
            ("DELETE FROM i WHERE d = 1", 1143),
            ("INSERT INTO i (a) VALUES (1) ON DUPLICATE KEY UPDATE d = VALUES(a)", 1143),
            ("INSERT INTO i (a) VALUES (1) AS n ON DUPLICATE KEY UPDATE d = n.a", 1356),
            ("SELECT b FROM t FOR UPDATE", 0),
        ];
        let view = "CREATE SQL SECURITY INVOKER VIEW i AS SELECT a, d FROM t WHERE b > 0";
        let db = setup(&[&[writes][..], &reads].concat(), &[]);
        db.ok(view);
        for (sql, want) in cases {
            assert_eq!(code(&db, sql), want, "{}", sql);
        }
        // On the view's columns: then it is the table under it.
        let db = setup(&[writes, reads[0]], &[("ann", "app", "i", "a", "SELECT"), ("ann", "app", "i", "d", "SELECT"), ("ann", "app", "t", "a", "SELECT")]);
        db.ok(view);
        for (sql, want) in [("DELETE FROM i WHERE d = 1", 1356), ("DELETE FROM i WHERE a = 1", 0), ("DELETE FROM t WHERE a = 1", 0), ("DELETE FROM t WHERE b = 1", 1143), ("DELETE FROM i", 0)] {
            assert_eq!(code(&db, sql), want, "{}", sql);
        }
        // SELECT on the database, or a right to write on the table: seen.
        for more in [("ann", "app", "*", "INSERT,UPDATE,DELETE,SELECT"), ("ann", "app", "t", "INSERT,UPDATE,DELETE")] {
            let mut grants = reads.to_vec();
            if more.2 == "*" { grants.push(more) } else { grants[0] = ("ann", "app", "t", "SELECT,INSERT,UPDATE,DELETE") }
            let db = setup(&grants, &[]);
            for sql in ["DELETE FROM t WHERE b = 1", "UPDATE t SET b = b", "INSERT INTO t (a, b) VALUES (1, a)"] {
                assert_eq!(code(&db, sql), 0, "{} {}", more.2, sql);
            }
        }
        // To list a table's columns, a right on the database must be SELECT.
        let db = setup(&[writes, ("ann", "app", "t", "DELETE")], &[]);
        for (sql, want) in [("SHOW COLUMNS FROM u", 1142), ("SHOW INDEX FROM u", 1142), ("SHOW COLUMNS FROM t", 0)] {
            assert_eq!(code(&db, sql), want, "{}", sql);
        }
    }

    #[test]
    fn a_change_of_grants_is_marked_and_read_again() {
        let mut db = setup(&[("ann", "app", "t", "SELECT")], &[]);
        assert_eq!(code(&db, "SELECT * FROM t"), 0);
        db.s.database = "nadb_system".into();
        let cat = db.cat();
        let sql = "DELETE FROM grants WHERE user = 'ann'";
        let (mut b, _) = crate::exec::execute(&Db::stmt(sql), sql, &cat, &db, &mut crate::eval::Ctx::new(1, 1), &db.s).unwrap();
        assert!(!b.touches_catalog());
        assert!(!b.touches_accounts());
        crate::acl::mark(&mut b, &cat.acl);
        assert!(b.touches_catalog() && b.only_accounts() && b.touches_accounts());
        db.apply(&b);
        db.s.database = "app".into();
        assert_eq!(code(&db, "SELECT * FROM t"), 1142);
        // Another table's write is not marked.
        let sql = "INSERT INTO t (a) VALUES (1)";
        let (mut b, _) = crate::exec::execute(&Db::stmt(sql), sql, &cat, &db, &mut crate::eval::Ctx::new(1, 1), &db.s).unwrap();
        crate::acl::mark(&mut b, &cat.acl);
        assert!(!b.touches_catalog() && !b.touches_accounts());
    }
}
