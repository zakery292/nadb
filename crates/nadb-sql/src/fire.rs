//! Triggers as they run (docs/14-triggers.md, section 2): on the Peacekeeper,
//! inside the statement that sets them off, whose batch they write to.
//!
//! A body is a run of statements of its own. In each, NEW, OLD and the
//! variables are first put in as values that go on as the columns they are
//! of (`query::of_outer`, as for the outer row of a subquery); then it is a
//! statement like any other, with the rights of the definer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::ast::*;
use crate::catalog::{Catalog, ColDef, Reader, TableDef};
use crate::eval::Ctx;
use crate::exec::{qualify, Batch, Session};
use crate::parser::trigger::{Event, Step};
use crate::triggers::Trigger;
use crate::value::{Kind, Value};
use crate::zone::Over;

/// Triggers that set each other off, at most.
const DEEPEST: u32 = 16;

thread_local! {
    /// The tables of each statement that is running, the outermost first.
    static USED: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
    /// The tables of which a row is in hand: read already, and written back
    /// when its BEFORE UPDATE triggers have run.
    static HELD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// A body asked for something of the connection that writes, and that was
    /// not said (triggers::UNTOLD).
    static ASKED: Cell<bool> = const { Cell::new(false) };
}

/// USER() and what else is the connection's was asked for in a body, by
/// itself or in a view.
#[cold]
#[inline(never)]
pub(crate) fn asked() {
    ASKED.set(true);
}

fn in_use(t: &str) -> String {
    format!("Can't update table '{}' in stored function/trigger because it is already used by statement which invoked this stored function/trigger.", t.split_once('.').map_or(t, |x| x.1))
}

/// While it lives, a row of this table is in hand. (These are set back by a
/// Drop: what runs too long on the loop unwinds, and the thread goes on.)
pub(crate) struct Held;

impl Held {
    pub(crate) fn row_of(table: &str) -> Held {
        HELD.with(|h| h.borrow_mut().push(table.to_string()));
        Held
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.with(|h| h.borrow_mut().pop());
    }
}

/// While it lives, ASKED is of one body; what was asked before is put back.
struct Asking(bool);

impl Drop for Asking {
    fn drop(&mut self) {
        ASKED.set(self.0);
    }
}

/// A foreign key is about to change rows of `table`. Not if a row of it is in
/// hand: it would be written back over what the cascade did.
#[cold]
#[inline(never)]
pub(crate) fn may_cascade(table: &str) -> Result<(), String> {
    match HELD.with(|h| h.borrow().iter().any(|n| n == table)) {
        true => Err(in_use(table)),
        false => Ok(()),
    }
}

/// While it lives, no trigger may write to the tables of a statement.
pub(crate) struct Using(());

impl Using {
    /// None: there are no triggers.
    #[inline]
    pub(crate) fn of(st: &Stmt, cat: &Catalog, s: &Session) -> Option<Using> {
        if cat.triggers.is_empty() { None } else { Using::named(st, cat, s) }
    }
    #[cold]
    #[inline(never)]
    fn named(st: &Stmt, cat: &Catalog, s: &Session) -> Option<Using> {
        matches!(st, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_)).then(|| Using::tables(crate::query::params::names_of(st, &s.database), cat))
    }
    /// ... of an INSERT whose rows are asked for separately.
    #[inline]
    pub(crate) fn insert(ins: &Insert, cat: &Catalog, s: &Session) -> Option<Using> {
        if cat.triggers.is_empty() { None } else { Some(Using::inserted(ins, cat, s)) }
    }
    #[cold]
    #[inline(never)]
    fn inserted(ins: &Insert, cat: &Catalog, s: &Session) -> Using {
        if ins.subqueries || ins.select.is_some() {
            return Using::tables(crate::query::params::names_of(&Stmt::Insert(ins.clone()), &s.database), cat);
        }
        Using::tables(vec![qualify(s, &ins.table)], cat)
    }
    fn tables(names: Vec<String>, cat: &Catalog) -> Using {
        USED.with(|u| u.borrow_mut().push(under(names, cat)));
        Using(())
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        USED.with(|u| u.borrow_mut().pop());
    }
}

/// Has it a BEFORE UPDATE trigger, which may mend a NULL?
#[inline]
pub(crate) fn mends(t: &TableDef, cat: &Catalog) -> bool {
    !cat.triggers.is_empty() && !t.temporary && cat.triggers.get(&t.name).is_some_and(|l| l.iter().any(|x| x.made.before && x.made.event == Event::Update))
}

/// Does it write to a table that has triggers?
#[cold]
#[inline(never)]
pub(crate) fn sets_off(st: &Stmt, cat: &Catalog, s: &Session) -> bool {
    under(written(st, s), cat).iter().any(|n| cat.triggers.contains_key(n))
}

/// These tables (`db.name`), and for a view those under it.
pub(crate) fn under(names: Vec<String>, cat: &Catalog) -> Vec<String> {
    let (mut next, mut out, mut seen) = (names, Vec::new(), Vec::new());
    while let Some(n) = next.pop() {
        if out.contains(&n) || seen.contains(&n) {
            continue;
        }
        if let Some(v) = cat.views.get(&n) {
            let db = n.split_once('.').map_or("", |x| x.0);
            seen.push(n.clone());
            next.extend(crate::query::tables_read(&v.select).into_iter().map(|t| format!("{}.{}", t.db.as_deref().unwrap_or(db), t.name)));
            continue;
        }
        out.push(n);
    }
    out
}

/// What a trigger needs to run, the same for each row.
struct Ready {
    trigger: Arc<Trigger>,
    s: Session,
    /// The columns that the variables of a DECLARE are, by where it stands.
    vars: RefCell<HashMap<*const Step, Rc<Vec<ColDef>>>>,
}

/// The triggers a statement sets off with its rows of one table.
pub(crate) struct Fires {
    t: Arc<TableDef>,
    cat: Catalog,
    list: Vec<Ready>,
}

/// The rows a trigger sees.
pub(crate) struct Rows<'r> {
    pub(crate) old: Option<&'r [Value]>,
    pub(crate) new: Option<&'r mut Vec<Value>>,
    /// The columns that a BEFORE trigger gave a value.
    pub(crate) set: Vec<usize>,
}

struct Var {
    name: String,
    col: ColDef,
    v: Value,
}

struct Frame<'f, 'r> {
    ready: &'f Ready,
    on: &'f Fires,
    rows: &'f mut Rows<'r>,
    scopes: Vec<Vec<Var>>,
    s: Session,
    rd: &'f dyn Reader,
    batch: &'f mut Batch,
    /// The statement's row, from 1.
    row: usize,
}

impl Fires {
    /// Those an INSERT may set off, as REPLACE and ON DUPLICATE KEY too.
    #[cold]
    #[inline(never)]
    pub(crate) fn of_insert(t: &Arc<TableDef>, ins: &Insert, cat: &Catalog, s: &Session) -> Result<Option<Fires>, String> {
        let mut events = vec![Event::Insert];
        events.extend(ins.replace.then_some(Event::Delete));
        events.extend((!ins.on_duplicate.is_empty()).then_some(Event::Update));
        Fires::of(t, &events, cat, s)
    }

    /// None: nothing is set off by these events.
    #[cold]
    #[inline(never)]
    pub(crate) fn of(t: &Arc<TableDef>, events: &[Event], cat: &Catalog, s: &Session) -> Result<Option<Fires>, String> {
        if cat.triggers.is_empty() || t.temporary {
            return Ok(None);
        }
        let Some(all) = cat.triggers.get(&t.name) else { return Ok(None) };
        let mut list: Vec<Ready> = Vec::new();
        for tr in all.iter().filter(|x| events.contains(&x.made.event)) {
            list.push(Ready { s: session_of(tr, t, cat, s)?, trigger: tr.clone(), vars: RefCell::default() });
        }
        list.sort_by_key(|r| r.trigger.order);
        // (Its definer's row policies would count, not the writer's.)
        Ok((!list.is_empty()).then(|| Fires { t: t.clone(), cat: Catalog { rows: None, ..cat.clone() }, list }))
    }

    pub(crate) fn has(&self, event: Event, before: bool) -> bool {
        self.list.iter().any(|r| r.trigger.made.event == event && r.trigger.made.before == before)
    }

    /// Run those of this time and event for one row (`row` of the statement,
    /// from 1), one after the other.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(&self, event: Event, before: bool, rows: &mut Rows, row: usize, rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx) -> Result<(), String> {
        for ready in self.list.iter().filter(|r| r.trigger.made.event == event && r.trigger.made.before == before) {
            if ctx.body.depth >= DEEPEST {
                return Err(format!("nadb runs triggers that set each other off at most {} deep", DEEPEST));
            }
            let mut c = ctx.clone();
            c.body.depth += 1;
            let mut f = Frame { ready, on: self, rows: &mut *rows, scopes: Vec::new(), s: ready.s.clone(), rd, batch: &mut *batch, row };
            let _reads = crate::functions::Writing::body(&self.cat);
            // (Whatever came of it: it may have gone by a USER() that was none.)
            let r = telling(|| f.steps(&ready.trigger.made.body, &mut c));
            // What goes on through the whole statement: random numbers, and
            // which hidden ids are taken.
            (ctx.rng, ctx.row_salt, ctx.body.begun) = (c.rng, c.row_salt, c.body.begun);
            r?;
        }
        Ok(())
    }

    /// The part of an UPDATE's row that comes before it is written: its
    /// generated and ON UPDATE columns, then the BEFORE triggers. What
    /// `rewrite_row` is then to take as set. `single`: of an INSERT ... ON
    /// DUPLICATE KEY UPDATE, as adjust::At.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn before_update(&self, old: &[Value], vals: &mut Vec<Value>, set: &[usize], (row, ignore, single): (usize, bool, Option<bool>), rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx, s: &Session) -> Result<Vec<usize>, String> {
        if !self.has(Event::Update, true) {
            return Ok(set.to_vec());
        }
        let t = &self.t;
        self.generate(vals, row, ctx)?;
        let mut all = set.to_vec();
        let changed = vals.iter().zip(old).any(|(a, b)| crate::value::row_encode(std::slice::from_ref(a)) != crate::value::row_encode(std::slice::from_ref(b)));
        for (ci, c) in t.columns.iter().enumerate().filter(|(ci, c)| c.on_update_now && !set.contains(ci)) {
            if changed {
                vals[ci] = Value::Text(ctx.now.clone()).coerce(&c.kind)?;
                if c.stamp {
                    vals[ci] = crate::zone::present(std::mem::replace(&mut vals[ci], Value::Null));
                }
            }
            all.push(ci);
        }
        let mut rows = Rows { old: Some(old), new: Some(vals), set: Vec::new() };
        let held = Held::row_of(&t.name);
        self.run(Event::Update, true, &mut rows, row, rd, batch, ctx)?;
        drop(held);
        let given = rows.set;
        // (A NULL of the statement's own that no trigger touched is what it
        // is without triggers: with IGNORE or without STRICT a warning.)
        for &ci in set.iter().filter(|c| !given.contains(c)) {
            if vals[ci].is_null() && !t.columns[ci].nullable && t.columns[ci].generated.is_none() {
                vals[ci] = crate::adjust::written(Value::Null, &t.columns[ci], crate::adjust::At { row, ignore, insert: single.is_some(), single: single == Some(true), mend: false }, ctx, s)?;
            }
        }
        all.extend(given.into_iter().filter(|c| !set.contains(c)));
        Ok(all)
    }

    /// The generated columns of a row, for a trigger to read (what they warn
    /// of is said when the row is written).
    pub(crate) fn generate(&self, vals: &mut [Value], row: usize, ctx: &mut Ctx) -> Result<(), String> {
        let said = ctx.more.warned_yet();
        for (ci, c) in self.t.columns.iter().enumerate() {
            if let Some((e, _)) = &c.generated {
                vals[ci] = crate::query::generate(e, c, &self.t, vals, (row, ctx.writes), ctx)?;
            }
        }
        ctx.more.go_back(said);
        Ok(())
    }
}

/// The session a body runs in: the definer's rights, the sql_mode and the
/// database it was made with, and the rest of the writer's.
fn session_of(tr: &Trigger, t: &TableDef, cat: &Catalog, s: &Session) -> Result<Session, String> {
    let (user, host) = tr.definer.rsplit_once('@').unwrap_or((&tr.definer, "%"));
    let who = (user.to_string(), host.to_string());
    let (db, short) = t.name.split_once('.').unwrap_or(("", &t.name));
    if cat.acl.limited && cat.acl.account(&who).is_none() {
        return Err(format!("The user specified as a definer ('{}'@'{}') does not exist", user, host));
    }
    let out = session_as(&tr.definer, &tr.mode, db, cat, s)?;
    if let Some(access) = out.access.as_ref().filter(|a| !a.all) {
        let at = format!("'{}'@'{}'", user, host);
        let denied = |what: &str| format!("{} command denied to user {} for table '{}'", what, at, short);
        let column = |what: &str, col: &str| format!("{} command denied to user {} for column '{}' in table '{}'", what, at, col, short);
        if !access.allows("TRIGGER", db, Some(short)) {
            return Err(denied("TRIGGER"));
        }
        // (A column only set needs no SELECT; one the body reads does.)
        if let Some((_, c)) = tr.made.names.iter().find(|(new, c)| !(*new && tr.made.sets.iter().any(|x| x.eq_ignore_ascii_case(c))) && !access.allows("SELECT", db, Some(short)) && !access.column("SELECT", db, short, c)) {
            return Err(column("SELECT", c));
        }
        if let Some(c) = tr.made.sets.iter().find(|c| !access.allows("UPDATE", db, Some(short)) && !access.column("UPDATE", db, short, c)) {
            return Err(column("UPDATE", c));
        }
    }
    Ok(out)
}

/// The session of a body that runs in the name of `definer`.
pub(crate) fn session_as(definer: &str, mode: &str, db: &str, cat: &Catalog, s: &Session) -> Result<Session, String> {
    let (user, host) = definer.rsplit_once('@').unwrap_or((definer, "%"));
    let who = (user.to_string(), host.to_string());
    if cat.acl.limited && cat.acl.account(&who).is_none() {
        return Err(format!("The user specified as a definer ('{}'@'{}') does not exist", user, host));
    }
    let access = cat.acl.access(&who, None);
    let caller = s.caller.clone().unwrap_or_else(|| {
        let at = [&s.from, &s.host].into_iter().find(|x| !x.is_empty()).map_or("%", |x| x);
        format!("{}@{}", if s.user.is_empty() { "root" } else { &s.user }, at)
    });
    Ok(Session { user: who.0, host: who.1, caller: Some(caller), access: Some(access), roles: None, ..session_in(mode, db, s) })
}

/// The session of a body, in the name of the one who runs the statement.
pub(crate) fn session_in(mode: &str, db: &str, s: &Session) -> Session {
    let modes = crate::session::mode_bits(mode);
    let lax = !mode.split(',').any(|w| matches!(w, "STRICT_TRANS_TABLES" | "STRICT_ALL_TABLES"));
    Session { database: db.into(), no_database: false, modes, lax, sql_mode: Some(mode.into()), select_limit: None, ..s.clone() }
}

/// Run a body. What it says does not count if it asked who the client is and
/// that was not told: then the statement is to be sent again with it.
pub(crate) fn telling<T>(body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let asking = Asking(ASKED.replace(false));
    let r = body();
    let r = if ASKED.get() { Err(crate::triggers::UNTOLD.into()) } else { r };
    drop(asking);
    r
}

/// The tables a statement writes to, those under a view too.
pub(crate) fn written_to(st: &Stmt, cat: &Catalog, s: &Session) -> Vec<String> {
    under(written(st, s), cat)
}

impl Frame<'_, '_> {
    fn steps(&mut self, l: &[Step], ctx: &mut Ctx) -> Result<(), String> {
        l.iter().try_for_each(|x| self.step(x, ctx))
    }

    fn step(&mut self, step: &Step, ctx: &mut Ctx) -> Result<(), String> {
        ctx.more.go_on()?;
        match step {
            Step::Block(l) => {
                self.scopes.push(Vec::new());
                let r = self.steps(l, ctx);
                self.scopes.pop();
                r
            }
            Step::Declare { names, ty, charset, collate, default } => {
                let cols = self.columns(step, names, ty, charset, collate)?;
                let v = match default {
                    None => Value::Null,
                    Some(e) => self.given(e, &cols[0], ctx)?,
                };
                let scope = self.scopes.last_mut().ok_or("DECLARE stands at the start of a BEGIN ... END only")?;
                scope.extend(names.iter().zip(cols.iter()).map(|(n, c)| Var { name: n.clone(), col: c.clone(), v: v.clone() }));
                Ok(())
            }
            Step::Let(name, e) => {
                let col = self.var(name)?.col.clone();
                let v = self.given(e, &col, ctx)?;
                self.var(name)?.v = v;
                Ok(())
            }
            Step::New(name, e) => {
                let t = self.on.t.clone();
                let i = t.column(name).ok_or_else(|| format!("Unknown column '{}' in 'NEW'", name))?;
                let c = &t.columns[i];
                let v = match e {
                    // (The same moment, whatever hour the clock says twice.)
                    Expr::Col(Some(q), n) if c.stamp && t.column(n).is_some_and(|x| t.columns[x].stamp && t.columns[x].kind == c.kind) && self.row_of(q).is_some() => self.row_of(q).unwrap()[t.column(n).unwrap()].clone(),
                    e => self.given(e, c, ctx)?,
                };
                self.rows.new.as_deref_mut().ok_or("There is no NEW row in on DELETE trigger")?[i] = v;
                if !self.rows.set.contains(&i) {
                    self.rows.set.push(i);
                }
                Ok(())
            }
            Step::If(arms, otherwise) => {
                for (when, then) in arms {
                    if crate::query::truthy(&self.value(when, None, ctx)?) {
                        return self.steps(then, ctx);
                    }
                }
                self.steps(otherwise, ctx)
            }
            Step::Into(sel, names) => self.select_into(sel, names, ctx),
            Step::Write(st) => self.write(st, ctx),
            Step::Signal { state, message, errno } => self.signal(state, message.as_ref(), errno.as_ref(), ctx),
        }
    }

    fn signal(&mut self, state: &str, message: Option<&Expr>, errno: Option<&Expr>, ctx: &mut Ctx) -> Result<(), String> {
        let mut told = |f: &mut Self, item: &str, e: Option<&Expr>| -> Result<Option<String>, String> {
            let Some(e) = e else { return Ok(None) };
            let bad = |v: &str| format!("Variable '{}' can't be set to the value of '{}'", item, v);
            let v = f.value(e, None, ctx)?.to_text().ok_or_else(|| bad("NULL"))?;
            if item == "MYSQL_ERRNO" && !v.parse::<f64>().is_ok_and(|n| (1.0..=65535.0).contains(&n.round())) {
                return Err(bad(&v));
            }
            Ok(Some(v))
        };
        let mut text = told(self, "MESSAGE_TEXT", message)?;
        if let Some((at, _)) = text.as_ref().and_then(|t| t.char_indices().nth(128)) {
            if crate::session::is_strict(&self.s) {
                return Err("Data too long for condition item 'MESSAGE_TEXT'".into());
            }
            text.as_mut().unwrap().truncate(at);
        }
        let errno = told(self, "MYSQL_ERRNO", errno)?.and_then(|n| n.parse::<f64>().ok()).map(|n| n.round() as u16);
        let (usual, says) = match &state[..2] {
            // (A warning: the body goes on, and nobody hears it.)
            "01" => return Ok(()),
            "02" => (1643, "Unhandled user-defined not found condition"),
            _ => (1644, "Unhandled user-defined exception condition"),
        };
        Err(crate::triggers::signal(state, errno.unwrap_or(usual), text.as_deref().unwrap_or(says)))
    }

    fn var(&mut self, name: &str) -> Result<&mut Var, String> {
        self.scopes.iter_mut().rev().flat_map(|s| s.iter_mut()).find(|v| v.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("Undeclared variable: {}", name))
    }

    fn row_of(&self, q: &str) -> Option<&[Value]> {
        if q.eq_ignore_ascii_case("NEW") {
            self.rows.new.as_deref().map(|r| r.as_slice())
        } else if q.eq_ignore_ascii_case("OLD") {
            self.rows.old
        } else {
            None
        }
    }

    /// The columns variables are: as those of a table of them would be.
    fn columns(&self, at: &Step, names: &[String], ty: &Type, charset: &Option<String>, collate: &Option<String>) -> Result<Rc<Vec<ColDef>>, String> {
        let at: *const Step = at;
        if let Some(c) = self.ready.vars.borrow().get(&at) {
            return Ok(c.clone());
        }
        let cols = Rc::new(columns_of(names, ty, charset, collate, &self.on.t.name)?);
        self.ready.vars.borrow_mut().insert(at, cols.clone());
        Ok(cols)
    }

    /// The value of an expression as column `c` takes it.
    fn given(&mut self, e: &Expr, c: &ColDef, ctx: &mut Ctx) -> Result<Value, String> {
        let s = self.s.clone();
        let row = self.row;
        let _strict = crate::exec::StrictWrite::set(crate::session::is_strict(&s));
        let mut own = self.own(ctx);
        let v = crate::session::no_zero_divisor(&mut own, false, &s, |own| self.value(e, Some(&c.kind), own));
        ctx.rng = own.rng;
        let v = v.map_err(|e| if crate::session::is_strict(&s) { crate::exec::compared_in_write(e) } else { e })?;
        let mut own = self.own(ctx);
        // (NULL in a NOT NULL column may be mended yet: it is asked when all
        // BEFORE triggers have run.)
        if v.is_null() {
            return Ok(v);
        }
        crate::adjust::written(v, c, crate::adjust::At { row, ignore: false, insert: false, single: false, mend: false }, &mut own, &s)
    }

    /// A context for one statement of the body, whose warnings nobody hears.
    fn own(&self, ctx: &Ctx) -> Ctx {
        let mut own = ctx.clone();
        own.more.begin(&self.s);
        (own.div0, own.rows_before, own.writes) = (None, 0, crate::eval::Writes::default());
        own
    }

    fn value(&mut self, e: &Expr, kind: Option<&Kind>, ctx: &mut Ctx) -> Result<Value, String> {
        let mut e = e.clone();
        self.put(&mut e)?;
        if crate::query::has_subquery(&e) {
            self.may(&Stmt::Select(Select { items: vec![SelItem::Expr(e.clone(), None)], ..Select::nothing() }))?;
        }
        let v = crate::query::value_of(&e, kind, &self.on.cat, &Over { rd: self.rd, batch: self.batch }, ctx, &self.s);
        v
    }

    fn select_into(&mut self, sel: &Select, names: &[String], ctx: &mut Ctx) -> Result<(), String> {
        let mut st = Stmt::Select(sel.clone());
        self.put_all(&mut st)?;
        self.may(&st)?;
        let Stmt::Select(sel) = st else { unreachable!("put there above") };
        let mut own = self.own(ctx);
        let r = crate::query::select(&sel, &self.on.cat, &Over { rd: self.rd, batch: self.batch }, &mut own, &self.s);
        ctx.rng = own.rng;
        let mut r = r?;
        if r.columns.len() != names.len() {
            return Err("The used SELECT statements have a different number of columns".into());
        }
        if r.rows.len() > 1 {
            return Err("Result consisted of more than one row".into());
        }
        // (No row: the variables stay as they are.)
        for (n, v) in names.iter().zip(r.rows.pop().unwrap_or_default()) {
            let (s, row, col) = (self.s.clone(), self.row, self.var(n)?.col.clone());
            self.var(n)?.v = if v.is_null() { v } else { crate::adjust::written(v, &col, crate::adjust::At { row, ignore: false, insert: false, single: false, mend: false }, &mut own, &s)? };
        }
        Ok(())
    }

    fn write(&mut self, st: &Stmt, ctx: &mut Ctx) -> Result<(), String> {
        let mut st = st.clone();
        self.put_all(&mut st)?;
        let cat = &self.on.cat;
        for t in under(written(&st, &self.s), cat) {
            if USED.with(|u| u.borrow().iter().any(|l| l.contains(&t))) {
                return Err(in_use(&t));
            }
        }
        self.may(&st)?;
        let mut own = self.own(ctx);
        own.body.begun += 1;
        own.body.this = own.body.begun;
        let r = crate::exec::execute_made(&st, "", cat, &Over { rd: self.rd, batch: self.batch }, &mut own, &self.s);
        (ctx.rng, ctx.row_salt, ctx.body.begun) = (own.rng, own.row_salt, own.body.begun);
        let (b, out) = r?;
        self.batch.changes.extend(b.changes);
        if let Some(id) = [out.last_insert_id, out.said_id.unwrap_or(0)].into_iter().find(|i| *i > 0) {
            self.s.last_insert_id = id;
        }
        Ok(())
    }

    /// May the definer? (Not under row policies yet: refused, never passed over.)
    fn may(&self, st: &Stmt) -> Result<(), String> {
        let (cat, Some(a)) = (&self.on.cat, &self.s.access) else { return Ok(()) };
        crate::access::check(st, cat, &cat.acl, &self.s, a).map_err(|d| d.told())?;
        if !cat.acl.security.is_empty() && !a.bypass {
            if let Some(n) = under(crate::query::params::names_of(st, &self.s.database), cat).iter().find(|n| cat.get(n).is_some_and(|t| crate::query::policy::held(t, cat, &self.s))) {
                return Err(format!("nadb does not run a trigger yet whose definer is under a row policy (table '{}')", n.rsplit('.').next().unwrap_or(n)));
            }
        }
        Ok(())
    }
}

// ---------- NEW, OLD and variables ----------

impl Puts for Frame<'_, '_> {
    /// What a name of the body stands for. A variable goes before a column of
    /// its name, as in MySQL.
    fn stands_for(&self, q: Option<&str>, n: &str, several: bool, greatest: bool) -> Result<Option<Expr>, String> {
        let (v, c) = match q {
            None => match self.scopes.iter().rev().flat_map(|s| s.iter()).find(|v| v.name.eq_ignore_ascii_case(n)) {
                None => return Ok(None),
                Some(v) => (&v.v, &v.col),
            },
            Some(q) => {
                let Some(row) = self.row_of(q) else { return Ok(None) };
                let i = self.on.t.column(n).ok_or_else(|| format!("Unknown column '{}' in '{}'", n, q.to_ascii_uppercase()))?;
                (&row[i], &self.on.t.columns[i])
            }
        };
        Ok(Some(standing(v, c, several, greatest)))
    }
}

/// How a body's own names are put into its statements as values.
pub(crate) trait Puts {
    /// What a name stands for. None: it is not one of the body's.
    fn stands_for(&self, q: Option<&str>, n: &str, several: bool, greatest: bool) -> Result<Option<Expr>, String>;

    /// Put them into one whole expression.
    fn put(&self, e: &mut Expr) -> Result<(), String> {
        let several = crate::query::whole::any(e);
        let mut greatest = false;
        crate::query::walk(e, &mut |x| greatest |= matches!(x, Expr::Func(n, _) if n == "greatest"));
        self.put_in(e, several, greatest)
    }

    fn put_in(&self, e: &mut Expr, several: bool, greatest: bool) -> Result<(), String> {
        let each = |x: &mut Expr| self.put_in(x, several, greatest);
        match e {
            Expr::Col(q, n) => {
                if let Some(v) = self.stands_for(q.as_deref(), n, several, greatest)? {
                    *e = v;
                }
                Ok(())
            }
            Expr::Lit(_) | Expr::Keyword(..) | Expr::Star => Ok(()),
            Expr::Unary(_, a) | Expr::Is { e: a, .. } | Expr::Cast { e: a, .. } | Expr::Json { e: a, .. } => each(a),
            Expr::Binary(_, a, b) | Expr::Like { e: a, pat: b, .. } => {
                each(a)?;
                each(b)
            }
            // (The column's value in the row that is inserted.)
            Expr::Func(n, _) if n == "values" => Ok(()),
            Expr::Func(_, a) => a.iter_mut().try_for_each(each),
            Expr::In { e, list, .. } => {
                each(e)?;
                list.iter_mut().try_for_each(each)
            }
            Expr::Between { e, lo, hi, .. } => [e, lo, hi].into_iter().try_for_each(|x| each(x)),
            Expr::Case { operand, arms, otherwise } => {
                operand.iter_mut().chain(otherwise).try_for_each(|x| each(x))?;
                arms.iter_mut().flat_map(|(w, v)| [w, v]).try_for_each(each)
            }
            Expr::Subquery(q) | Expr::Exists(q) => self.put_select(q),
        }
    }

    /// A key to sort or group by: a value is no column's number there.
    fn put_key(&self, e: &mut Expr) -> Result<(), String> {
        let name = matches!(e, Expr::Col(..));
        self.put(e)?;
        if name && matches!(e, Expr::Lit(Lit::Num(_)) | Expr::Unary(..)) {
            *e = Expr::Func(crate::eval::OF_ROW.into(), vec![e.clone()]);
        }
        Ok(())
    }

    fn put_from(&self, first: Option<&mut TableRef>, joins: &mut [Join]) -> Result<(), String> {
        first.into_iter().chain(joins.iter_mut().map(|j| &mut j.table)).filter_map(|t| t.sub.as_mut()).try_for_each(|q| self.put_select(q))?;
        joins.iter_mut().flat_map(|j| j.ons_mut()).try_for_each(|e| self.put(e))
    }

    fn put_select(&self, q: &mut Select) -> Result<(), String> {
        self.put_from(q.from.as_mut(), &mut q.joins)?;
        for i in &mut q.items {
            if let SelItem::Expr(e, _) = i {
                self.put(e)?;
            }
        }
        q.filter.iter_mut().chain(&mut q.having).try_for_each(|e| self.put(e))?;
        q.group_by.iter_mut().chain(q.order_by.iter_mut().map(|(e, _)| e)).try_for_each(|e| self.put_key(e))?;
        q.union.iter_mut().try_for_each(|(_, m)| self.put_select(m))
    }

    fn put_all(&self, st: &mut Stmt) -> Result<(), String> {
        match st {
            Stmt::Select(q) => self.put_select(q),
            Stmt::Insert(i) => {
                i.rows.iter_mut().flatten().chain(i.on_duplicate.iter_mut().map(|(_, e)| e)).try_for_each(|e| self.put(e))?;
                i.select.iter_mut().try_for_each(|q| self.put_select(q))
            }
            Stmt::Update(u) => {
                self.put_from(Some(&mut u.table), &mut u.joins)?;
                u.sets.iter_mut().map(|(_, _, e)| e).chain(&mut u.filter).try_for_each(|e| self.put(e))?;
                u.order_by.iter_mut().try_for_each(|(e, _)| self.put_key(e))
            }
            Stmt::Delete(d) => {
                self.put_from(Some(&mut d.table), &mut d.joins)?;
                d.filter.iter_mut().try_for_each(|e| self.put(e))?;
                d.order_by.iter_mut().try_for_each(|(e, _)| self.put_key(e))
            }
            _ => Err("expected a statement of the trigger".into()),
        }
    }
}

/// The value of a variable or a column, to stand in a statement: it goes on as
/// what it is of.
pub(crate) fn standing(v: &Value, c: &ColDef, several: bool, greatest: bool) -> Expr {
    let mode = match &c.kind {
        Kind::Text { mode, .. } => Some(*mode),
        _ => None,
    };
    let v = crate::zone::clock(v.clone());
    crate::query::of_outer(&v, mode, Some(c.kind.clone()), several, greatest, &|_| None)
}

/// The columns that variables of this type are.
pub(crate) fn columns_of(names: &[String], ty: &Type, charset: &Option<String>, collate: &Option<String>, table: &str) -> Result<Vec<ColDef>, String> {
    let mut ct = CreateTable::empty(table.to_string());
    ct.columns = names
        .iter()
        .map(|n| Column { name: n.clone(), ty: ty.clone(), charset: charset.clone(), collate: collate.clone(), generated: None, null: None, default: None, on_update: None, auto_increment: false, comment: None, inline_primary: false, inline_unique: false, not_yet: None })
        .collect();
    let mut cols = TableDef::new(&ct, 0, table)?.columns;
    cols.truncate(names.len());
    Ok(cols)
}

/// The tables a statement of a body writes to, `db.name`.
fn written(st: &Stmt, s: &Session) -> Vec<String> {
    let full = |t: &TableRef| format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name);
    match st {
        Stmt::Insert(i) => vec![qualify(s, &i.table)],
        Stmt::Update(u) => crate::query::tables_updated(u).into_iter().map(full).collect(),
        Stmt::Delete(d) => crate::query::tables_deleted(d, &s.database).into_iter().map(full).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "fire_tests.rs"]
mod tests;
