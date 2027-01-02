//! Stored functions (docs/21-functions.md): how one is called inside a
//! statement, and how its body runs there. What is kept of them in the
//! catalog is procs.rs', how one is read procedure.rs'.
//!
//! A call is `Expr::Func(CALL, [marker, argument, ...])`. The marker is an
//! `Expr::Subquery` that holds the name and is never run as one. It is there
//! so that all that looks at an expression takes it for what it is: something
//! that may read tables, and that is worked out for each row, on the thread
//! of the statement. What does not know of functions does not take it for a
//! constant, for a plain read, or for something to do on other threads.
//!
//! The body runs where the call stands: it reads through the statement's own
//! reader, so it sees what the statement sees, with the writes of its
//! transaction. The thread that runs the statement runs the body. Only
//! reading is done: a body that writes is refused when it is made.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::ast::*;
use crate::catalog::{Catalog, ColDef, Reader};
use crate::eval::Ctx;
use crate::exec::Session;
use crate::fire::Puts;
use crate::parser::procedure::{On, Round, Signal as Said, Step, Var, VAR};
use crate::procs::{holds, Procedure};
use crate::query::{map_all, walk};
use crate::value::{Kind, Value};

/// The name of a call of a stored function.
pub const CALL: &str = "\u{1}call";
/// ... whose types are known (`resolved`).
const KNOWN: &str = "\u{1}called";
/// ... and that gives the same all through the statement: it is worked out once.
const ONCE: &str = "\u{1}once";
/// What the marker begins with.
const MARKER: &str = "\u{1}function ";
/// Functions that call each other, and triggers around them.
const DEEPEST: u32 = 16;
/// What the variables of one body may hold.
const MOST_BYTES: usize = 16 << 20;
/// So long may one call run inside a write: other writes wait for it.
const LONGEST_IN_A_WRITE: Duration = Duration::from_secs(10);

/// Was a call of one read since this process began? (Else nobody looks.)
static ANY: AtomicBool = AtomicBool::new(false);

type Hooks = (fn(&str) -> (u16, &'static str), fn());
static HOOKS: std::sync::OnceLock<Hooks> = std::sync::OnceLock::new();

/// What a body asks of the server: the number and SQLSTATE of an error's
/// text, as the port tells them (for handlers); and that a step was taken,
/// which counts as a row read: on the loop a long body is given up, and the
/// statement begins again on a thread.
pub fn hooks(codes: fn(&str) -> (u16, &'static str), step: fn()) {
    let _ = HOOKS.set((codes, step));
}

// ---------- calls in an expression ----------

/// What the parser makes of `name(args)`. `name`: with its database, if that is known.
pub(crate) fn call(name: &str, args: Vec<Expr>) -> Expr {
    ANY.store(true, Ordering::Relaxed);
    let marker = Select { items: vec![SelItem::Expr(Expr::Lit(Lit::Str(format!("{}{}", MARKER, name))), None)], ..Select::nothing() };
    Expr::Func(CALL.into(), std::iter::once(Expr::Subquery(Box::new(marker))).chain(args).collect())
}

/// The type that a call gives, told with it once that is known (`resolved`).
fn told(marker: &Expr, returns: &Var) -> Expr {
    match marker {
        Expr::Subquery(q) => {
            let mut q = q.clone();
            q.items.truncate(1);
            q.items.push(SelItem::Expr(Expr::Lit(Lit::Str(returns.ty.clone())), None));
            Expr::Subquery(q)
        }
        e => e.clone(),
    }
}

/// The type of an expression that is a call and nothing more, as the function
/// was made with it (INT, and not the BIGINT it is worked out as).
pub(crate) fn gives(e: &Expr) -> Option<Kind> {
    thread_local!(static KINDS: RefCell<HashMap<String, Option<Kind>>> = RefCell::new(HashMap::new()));
    match e {
        Expr::Cast { e, .. } => gives(e),
        Expr::Func(n, a) if n == crate::eval::AS_COLUMN || n == crate::eval::OF_COLLATION => gives(a.first()?),
        Expr::Subquery(q) if once(q) => match q.items.as_slice() {
            [SelItem::Expr(e, _)] => gives(e),
            _ => None,
        },
        Expr::Func(n, a) if n == KNOWN || n == ONCE => {
            let Some(Expr::Subquery(q)) = a.first() else { return None };
            let Some(SelItem::Expr(Expr::Lit(Lit::Str(ty)), _)) = q.items.get(1) else { return None };
            KINDS.with(|k| {
                let mut k = k.borrow_mut();
                if k.len() > 256 {
                    k.clear();
                }
                k.entry(ty.clone()).or_insert_with(|| crate::procs::kind_of(ty)).clone()
            })
        }
        _ => None,
    }
}

/// The name in a marker; None: it is a subquery like any other.
pub(crate) fn marker(q: &Select) -> Option<&str> {
    match q.items.as_slice() {
        [SelItem::Expr(Expr::Lit(Lit::Str(n)), None), ..] if q.from.is_none() => n.strip_prefix(MARKER),
        _ => None,
    }
}

/// The name and the arguments, if `e` is a call.
pub(crate) fn called(e: &Expr) -> Option<(&str, &[Expr])> {
    match e {
        Expr::Func(n, a) if n == CALL || n == KNOWN || n == ONCE => match a.split_first()? {
            (Expr::Subquery(q), args) => Some((marker(q)?, args)),
            _ => None,
        },
        _ => None,
    }
}

/// May a call of this name give another value each time?
pub(crate) fn varies(n: &str) -> bool {
    n == CALL || n == KNOWN
}

/// The same of a SELECT written out (`{:?}`).
pub(crate) fn varied(text: &str) -> bool {
    ANY.load(Ordering::Relaxed) && (text.contains("{1}call\"") || text.contains("{1}called\""))
}

/// A subquery that is one call, worked out once (`resolved`).
pub(crate) fn once(q: &Select) -> bool {
    let mut any = false;
    if let (None, [SelItem::Expr(e, None)]) = (&q.from, q.items.as_slice()) {
        walk(e, &mut |x| any |= matches!(x, Expr::Func(n, _) if n == ONCE));
    }
    any
}

/// The name of the first call in `e`.
pub(crate) fn first(e: &Expr) -> Option<String> {
    if !ANY.load(Ordering::Relaxed) {
        return None;
    }
    let mut found = None;
    walk(e, &mut |x| if let (None, Some((n, _))) = (&found, called(x)) {
        found = Some(n.rsplit('.').next().unwrap_or(n).to_string());
    });
    found
}

fn each_in(e: &Expr, f: &mut dyn FnMut(&str)) {
    walk(e, &mut |x| match x {
        Expr::Func(..) => if let Some((n, _)) = called(x) { f(n) },
        Expr::Subquery(q) | Expr::Exists(q) if marker(q).is_none() => each_of(q, f),
        _ => {}
    });
}

/// The same of a query.
pub(crate) fn each_of(q: &Select, f: &mut dyn FnMut(&str)) {
    if !ANY.load(Ordering::Relaxed) {
        return;
    }
    crate::query::select_exprs(q).into_iter().for_each(|e| each_in(e, f));
    q.from.iter().chain(q.joins.iter().map(|j| &j.table)).filter_map(|t| t.sub.as_ref()).for_each(|s| each_of(s, f));
    q.union.iter().for_each(|(_, m)| each_of(m, f));
}

/// The names of the functions that a statement calls itself (not those in the
/// views it names), each time.
pub(crate) fn each_call(st: &Stmt, f: &mut dyn FnMut(&str)) {
    if !ANY.load(Ordering::Relaxed) {
        return;
    }
    let of_from = |t: &TableRef, joins: &[Join], f: &mut dyn FnMut(&str)| {
        std::iter::once(t).chain(joins.iter().map(|j| &j.table)).filter_map(|t| t.sub.as_ref()).for_each(|s| each_of(s, f));
        joins.iter().flat_map(|j| j.ons()).for_each(|e| each_in(e, f));
    };
    match st {
        Stmt::Select(q) => each_of(q, f),
        Stmt::Insert(i) => {
            i.rows.iter().flatten().chain(i.on_duplicate.iter().map(|(_, e)| e)).for_each(|e| each_in(e, f));
            i.select.iter().for_each(|q| each_of(q, f));
        }
        Stmt::Update(u) => {
            of_from(&u.table, &u.joins, f);
            u.sets.iter().map(|(_, _, e)| e).chain(&u.filter).chain(u.order_by.iter().map(|o| &o.0)).for_each(|e| each_in(e, f));
        }
        Stmt::Delete(d) => {
            of_from(&d.table, &d.joins, f);
            d.filter.iter().chain(d.order_by.iter().map(|o| &o.0)).for_each(|e| each_in(e, f));
        }
        Stmt::CreateTable(c) => c.select.iter().for_each(|q| each_of(q, f)),
        Stmt::Show(Show::Explain { stmt, .. }) => each_call(stmt, f),
        _ => {}
    }
}

/// Does a statement call one?
pub(crate) fn calls(st: &Stmt) -> bool {
    let mut any = false;
    each_call(st, &mut |_| any = true);
    any
}

fn find<'c>(name: &str, cat: &'c Catalog, s: &Session) -> Result<&'c std::sync::Arc<Procedure>, String> {
    crate::procs::find_function(name, cat, s).ok_or_else(|| {
        if s.database.is_empty() || s.no_database {
            if !name.contains('.') {
                return format!("FUNCTION {} does not exist", name);
            }
        }
        format!("FUNCTION {} does not exist", crate::exec::qualify(s, name))
    })
}

/// An expression whose calls are of functions that are there, each with the
/// type of what it gives around it. An error: one is not there.
pub(crate) fn resolved(e: &Expr, cat: &Catalog, s: &Session) -> Result<Expr, String> {
    if !ANY.load(Ordering::Relaxed) {
        return Ok(e.clone());
    }
    let wrong: RefCell<Option<String>> = RefCell::new(None);
    let fails = |e: String| { wrong.borrow_mut().get_or_insert(e); };
    let sub = |q: &Select| match select(q, cat, s) {
        Ok(Some(q)) => Some(Box::new(q)),
        Ok(None) => None,
        Err(e) => {
            fails(e);
            None
        }
    };
    let out = map_all(e, &|x| match x {
        Expr::Subquery(q) if marker(q).is_none() => sub(q).map(Expr::Subquery),
        Expr::Exists(q) => sub(q).map(Expr::Exists),
        Expr::Func(n, a) if n == CALL => {
            let (name, args) = called(x)?;
            let f = match find(name, cat, s) {
                Ok(f) => f,
                Err(e) => {
                    fails(e);
                    return None;
                }
            };
            if f.made.params.len() != args.len() {
                fails(format!("Incorrect number of arguments for FUNCTION {}; expected {}, got {}", f.name, f.made.params.len(), args.len()));
                return None;
            }
            let returns = f.made.returns.as_ref()?;
            // (The same for the whole statement, as its maker says: worked
            // out once, and good for an index, as a subquery that reads no
            // column of the row.)
            let once = f.made.deterministic && args.iter().all(|a| matches!(a, Expr::Lit(l) if !matches!(l, Lit::Param(_))) || matches!(a, Expr::Unary("-", x) if matches!(**x, Expr::Lit(_))));
            let alone = |e: Expr| Expr::Subquery(Box::new(Select { items: vec![SelItem::Expr(e, None)], ..Select::nothing() }));
            let call = |n: &str| Expr::Func(n.into(), std::iter::once(told(&a[0], returns)).chain(a[1..].iter().cloned()).collect());
            Some(match &returns.col.kind {
                _ if !once => of_type(call(KNOWN), &returns.col),
                _ => of_type(alone(call(ONCE)), &returns.col),
            })
        }
        // (An index is looked into with the value of a subquery: where one is
        // compared, the type is given inside it.)
        Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<" | "<=" | ">" | ">=") && (inside(a).is_some() || inside(b).is_some()) => {
            let of = |e: &Expr| Box::new(inside(e).unwrap_or_else(|| e.clone()));
            Some(Expr::Binary(o.clone(), of(a), of(b)))
        }
        Expr::Between { e, lo, hi, not } if inside(lo).is_some() || inside(hi).is_some() => {
            let of = |e: &Expr| Box::new(inside(e).unwrap_or_else(|| e.clone()));
            Some(Expr::Between { e: e.clone(), lo: of(lo), hi: of(hi), not: *not })
        }
        _ => None,
    });
    wrong.into_inner().map_or(Ok(out), Err)
}

/// The value of a call that is worked out once, with its type in the subquery
/// and not around it. None: it is no such call, or a text.
fn inside(e: &Expr) -> Option<Expr> {
    let (ty, of, moment) = match e {
        Expr::Cast { e, ty } => (ty, e, false),
        Expr::Func(n, a) if n == crate::eval::AS_COLUMN => match a.as_slice() {
            [Expr::Cast { e, ty }] => (ty, e, true),
            _ => return None,
        },
        _ => return None,
    };
    let Expr::Subquery(q) = of.as_ref() else { return None };
    let ([SelItem::Expr(call, None)], true) = (q.items.as_slice(), once(q)) else { return None };
    let typed = Expr::Cast { e: Box::new(call.clone()), ty: ty.clone() };
    let typed = if moment { Expr::Func(crate::eval::AS_COLUMN.into(), vec![typed]) } else { typed };
    Some(Expr::Subquery(Box::new(Select { items: vec![SelItem::Expr(typed, None)], ..Select::nothing() })))
}

/// The same of a whole SELECT, with all in it. None: it calls none.
pub(crate) fn select(q: &Select, cat: &Catalog, s: &Session) -> Result<Option<Select>, String> {
    if !ANY.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let mut any = false;
    each_of(q, &mut |_| any = true);
    if !any {
        return Ok(None);
    }
    let mut q = q.clone();
    in_select(&mut q, cat, s)?;
    Ok(Some(q))
}

fn in_select(q: &mut Select, cat: &Catalog, s: &Session) -> Result<(), String> {
    let one = |e: &mut Expr| resolved(e, cat, s).map(|x| *e = x);
    for i in &mut q.items {
        if let SelItem::Expr(e, _) = i {
            one(e)?;
        }
    }
    q.joins.iter_mut().flat_map(|j| j.ons_mut()).chain(&mut q.filter).chain(&mut q.having).chain(&mut q.group_by).chain(q.order_by.iter_mut().map(|o| &mut o.0)).try_for_each(one)?;
    q.from.iter_mut().chain(q.joins.iter_mut().map(|j| &mut j.table)).filter_map(|t| t.sub.as_mut()).try_for_each(|x| in_select(x, cat, s))?;
    q.union.iter_mut().try_for_each(|(_, m)| in_select(m, cat, s))
}

/// ... of a write. None: it calls none.
pub(crate) fn write(st: &Stmt, cat: &Catalog, s: &Session) -> Result<Option<Stmt>, String> {
    if !calls(st) {
        return Ok(None);
    }
    let one = |e: &mut Expr| resolved(e, cat, s).map(|x| *e = x);
    let of_from = |t: &mut TableRef, joins: &mut [Join]| -> Result<(), String> {
        joins.iter_mut().flat_map(|j| j.ons_mut()).try_for_each(one)?;
        std::iter::once(t).chain(joins.iter_mut().map(|j| &mut j.table)).filter_map(|t| t.sub.as_mut()).try_for_each(|x| in_select(x, cat, s))
    };
    let mut st = st.clone();
    match &mut st {
        Stmt::Insert(i) => {
            i.rows.iter_mut().flatten().chain(i.on_duplicate.iter_mut().map(|(_, e)| e)).try_for_each(one)?;
            i.select.iter_mut().try_for_each(|q| in_select(q, cat, s))?;
        }
        Stmt::Update(u) => {
            of_from(&mut u.table, &mut u.joins)?;
            u.sets.iter_mut().map(|(_, _, e)| e).chain(&mut u.filter).chain(u.order_by.iter_mut().map(|o| &mut o.0)).try_for_each(one)?;
        }
        Stmt::Delete(d) => {
            of_from(&mut d.table, &mut d.joins)?;
            d.filter.iter_mut().chain(d.order_by.iter_mut().map(|o| &mut o.0)).try_for_each(one)?;
        }
        _ => return Ok(None),
    }
    Ok(Some(st))
}

/// A definition of a table that calls a stored function, which none may.
pub(crate) fn in_definition(st: &Stmt) -> Result<(), String> {
    // (One that is not there too.)
    let there = first;
    let of = |ct: &CreateTable| -> Result<(), String> {
        for c in &ct.columns {
            if let Some(f) = c.generated.as_ref().and_then(|g| there(&g.0)) {
                return Err(format!("Expression of generated column '{}' contains a disallowed function: `{}`.", c.name, f));
            }
            if let Some(f) = if let Some(Default::Expr(e)) = &c.default { there(e) } else { None } {
                return Err(format!("Default value expression of column '{}' contains a disallowed function: `{}`.", c.name, f));
            }
        }
        let short = ct.name.rsplit('.').next().unwrap_or(&ct.name);
        if let Some((n, f)) = ct.checks.iter().zip(crate::checks::names(ct, short)).find_map(|(c, n)| Some((n, there(&c.expr)?))) {
            return Err(format!("An expression of a check constraint '{}' contains disallowed function: `{}`.", n, f));
        }
        match ct.indexes.iter().find(|i| i.parts.iter().any(|p| p.expr.as_ref().and_then(there).is_some())) {
            Some(i) => Err(format!("Expression of functional index '{}' contains a disallowed function.", i.name.as_deref().unwrap_or("functional_index"))),
            None => Ok(()),
        }
    };
    match st {
        Stmt::CreateTable(ct) => of(ct),
        Stmt::AlterTable(a) => a.actions.iter().try_for_each(|x| match x {
            AlterAction::Add(def) | AlterAction::Column { def, .. } => of(def),
            _ => Ok(()),
        }),
        _ => Ok(()),
    }
}

/// The value of a call with the type that it says it gives.
fn of_type(call: Expr, c: &ColDef) -> Expr {
    let cast = |e: Expr, ty: String| Expr::Cast { e: Box::new(e), ty };
    let as_column = |e: Expr| Expr::Func(crate::eval::AS_COLUMN.into(), vec![e]);
    match &c.kind {
        Kind::Int { unsigned, .. } => cast(call, if *unsigned { "unsigned" } else { "signed" }.into()),
        Kind::Bit { .. } => cast(call, "unsigned".into()),
        Kind::Dec { precision, scale, .. } => cast(call, format!("decimal({},{})", precision, scale)),
        Kind::Float { single, .. } => cast(call, if *single { "float" } else { "double" }.into()),
        Kind::Date => as_column(cast(call, "date".into())),
        Kind::DateTime { fsp } => as_column(cast(call, format!("datetime({})", fsp))),
        Kind::Time { fsp } => as_column(cast(call, format!("time({})", fsp))),
        Kind::Year => cast(call, "year".into()),
        Kind::Json => cast(call, "json".into()),
        Kind::Bytes { .. } => cast(call, "binary".into()),
        Kind::Text { mode, .. } => Expr::Func(crate::eval::OF_COLLATION.into(), vec![call, Expr::Lit(Lit::Str(mode.collation().into())), Expr::Lit(Lit::Bool(true))]),
    }
}

// ---------- a body, ready to run ----------

/// A value or a query of a body, read once.
#[derive(Clone, Debug)]
pub enum Ask {
    Value(Expr),
    Query(Box<Select>),
    /// With a variable where only a number is read (LIMIT): the text, read
    /// anew with its values in it, in this database.
    Late(String, String),
}

type Arm = (Ask, Vec<Code>);

/// The steps of a body (procedure::Step), with what they ask read.
#[derive(Clone, Debug)]
pub enum Code {
    Block { label: Option<String>, body: Vec<Code>, cursors: Vec<(String, Ask)>, handlers: Vec<Catch> },
    Declare(Vec<Var>, Option<Ask>),
    Let(String, Ask),
    Into(Ask, Vec<String>),
    If(Vec<Arm>, Vec<Code>),
    Case(Option<Ask>, Vec<Arm>, Option<Vec<Code>>),
    Loop { label: Option<String>, first: Option<Ask>, last: Option<Ask>, body: Vec<Code> },
    Leave(String),
    Iterate(String),
    Return(Ask),
    Signal { again: bool, state: Option<String>, message: Option<Ask>, errno: Option<Ask> },
    Open(String),
    Fetch(String, Vec<String>),
    Close(String),
    Diagnostics { condition: Option<u32>, take: Vec<(String, String)> },
}

#[derive(Clone, Debug)]
pub struct Catch {
    exit: bool,
    on: Vec<On>,
    then: Code,
}

fn not_yet<T>(what: &str) -> Result<T, String> {
    Err(format!("nadb does not run {} in a function yet", what))
}

const COMMITS: &str = "Explicit or implicit commit is not allowed in stored function or trigger.";
const ROWS: &str = "Not allowed to return a result set from a function";

/// The body of a function, each part read, and nothing in it that nadb
/// does not run there.
pub(crate) fn made_ready(body: &Step, returns: &Var, db: &str) -> Result<Code, String> {
    if matches!(&returns.col.kind, Kind::Text { members: Some(_), .. }) {
        return not_yet("RETURNS of an ENUM or a SET");
    }
    Reading { db }.step(body)
}

struct Reading<'d> {
    db: &'d str,
}

impl Reading<'_> {
    fn steps(&self, l: &[Step]) -> Result<Vec<Code>, String> {
        l.iter().map(|s| self.step(s)).collect()
    }

    fn arms(&self, l: &[(String, Vec<Step>)]) -> Result<Vec<Arm>, String> {
        l.iter().map(|(w, t)| Ok((self.value(w)?, self.steps(t)?))).collect()
    }

    fn value(&self, text: &str) -> Result<Ask, String> {
        self.looked_through(text)?;
        let sql = format!("SELECT ({})", text);
        match self.query(&sql)? {
            Ask::Query(mut q) if matches!(q.items.as_slice(), [SelItem::Expr(..)]) => match q.items.pop() {
                Some(SelItem::Expr(e, _)) => Ok(Ask::Value(e)),
                _ => unreachable!("looked at above"),
            },
            Ask::Query(_) => Err("Operand should contain 1 column(s)".into()),
            late => Ok(late),
        }
    }

    fn select(&self, text: &str) -> Result<Ask, String> {
        self.looked_through(text)?;
        self.query(text)
    }

    fn query(&self, sql: &str) -> Result<Ask, String> {
        match crate::parse_in(sql, self.db) {
            Ok(mut l) if l.len() == 1 => match l.remove(0).stmt {
                Stmt::Select(q) if crate::query::strongest_lock(&q).is_some() => not_yet("SELECT ... FOR UPDATE or FOR SHARE"),
                Stmt::Select(q) => Ok(Ask::Query(Box::new(q))),
                _ => Err("expected a SELECT".into()),
            },
            Ok(_) => Err("expected one statement".into()),
            // (The number of a LIMIT: it was read with a 1 in its place.)
            Err(_) if sql.contains(VAR) && ["limit", "offset"].iter().any(|w| sql.to_ascii_lowercase().contains(w)) => Ok(Ask::Late(sql.into(), self.db.into())),
            Err(e) => Err(e.to_string()),
        }
    }

    /// What is of the connection is not at hand here, or lasts beyond the
    /// statement: as in a trigger.
    fn looked_through(&self, text: &str) -> Result<(), String> {
        let toks = crate::lexer::tokenize(text).map_err(|e| e.msg)?;
        for (i, t) in toks.iter().enumerate() {
            let crate::lexer::Tok::Word(w) = &t.tok else { continue };
            if w.starts_with("@@") {
                return not_yet(&format!("the setting {}", w));
            }
            if w.starts_with('@') && !w.starts_with(VAR) {
                return not_yet(&format!("the user variable {}", w));
            }
            let sym = |i: usize, s: &str| matches!(toks.get(i).map(|t| &t.tok), Some(crate::lexer::Tok::Sym(x)) if **x == *s);
            if sym(i + 1, "(") && (i == 0 || !sym(i - 1, ".")) {
                if let Some(f) = crate::parser::trigger::NOT_HERE.iter().find(|f| f.eq_ignore_ascii_case(w.as_str())) {
                    return not_yet(&format!("{}()", f));
                }
                if w.eq_ignore_ascii_case("LAST_INSERT_ID") && !sym(i + 2, ")") {
                    return not_yet("LAST_INSERT_ID(value)");
                }
            }
        }
        Ok(())
    }

    fn step(&self, s: &Step) -> Result<Code, String> {
        Ok(match s {
            Step::Block { label, body, cursors, handlers } => Code::Block {
                label: label.clone(),
                body: self.steps(body)?,
                cursors: cursors.iter().map(|(n, q)| Ok((n.clone(), self.select(q)?))).collect::<Result<_, String>>()?,
                handlers: handlers.iter().map(|h| Ok(Catch { exit: h.exit, on: h.on.clone(), then: self.step(&h.then)? })).collect::<Result<_, String>>()?,
            },
            Step::Declare(vars, default) => Code::Declare(vars.clone(), default.as_ref().map(|d| self.value(d)).transpose()?),
            Step::Let(k, v) => Code::Let(k.clone(), self.value(v)?),
            Step::If(arms, otherwise) => Code::If(self.arms(arms)?, self.steps(otherwise)?),
            Step::Case(of, arms, otherwise) => Code::Case(of.as_ref().map(|o| self.value(o)).transpose()?, self.arms(arms)?, otherwise.as_ref().map(|l| self.steps(l)).transpose()?),
            Step::Loop { label, round, body } => {
                let (first, last) = match round {
                    Round::Forever => (None, None),
                    Round::While(w) => (Some(self.value(w)?), None),
                    Round::Until(w) => (None, Some(self.value(w)?)),
                };
                Code::Loop { label: label.clone(), first, last, body: self.steps(body)? }
            }
            Step::Leave(l) => Code::Leave(l.clone()),
            Step::Iterate(l) => Code::Iterate(l.clone()),
            Step::Return(v) => Code::Return(self.value(v)?),
            Step::Signal(Said { again, state, message, errno }) => Code::Signal { again: *again, state: state.clone(), message: message.as_ref().map(|m| self.value(m)).transpose()?, errno: errno.as_ref().map(|m| self.value(m)).transpose()? },
            Step::Open(c) => Code::Open(c.clone()),
            Step::Fetch(c, into) => Code::Fetch(c.clone(), into.clone()),
            Step::Close(c) => Code::Close(c.clone()),
            Step::Diagnostics { condition, take } => {
                if let Some((to, _)) = take.iter().find(|t| !t.0.starts_with(VAR)) {
                    return not_yet(&format!("the user variable {}", to));
                }
                if let Some((_, item)) = take.iter().find(|t| t.1 == "ROW_COUNT") {
                    return not_yet(&format!("GET DIAGNOSTICS ... {}", item));
                }
                Code::Diagnostics { condition: *condition, take: take.clone() }
            }
            Step::Run { sql, into, rows } => return self.run(sql, into, *rows),
        })
    }

    fn run(&self, sql: &str, into: &[String], rows: bool) -> Result<Code, String> {
        if !into.is_empty() {
            if let Some(v) = into.iter().find(|v| !v.starts_with(VAR)) {
                return not_yet(&format!("the user variable {}", v));
            }
            // (It stands at the end: Parser::routine_select.)
            let at = sql.rfind(" INTO ").ok_or("INTO takes a SELECT")?;
            return Ok(Code::Into(self.select(&sql[..at])?, into.to_vec()));
        }
        let word = |i: usize| sql.split_whitespace().nth(i).unwrap_or("").to_ascii_uppercase();
        let first = word(0);
        match first.as_str() {
            _ if rows => Err(ROWS.into()),
            "CREATE" | "DROP" if word(1) == "TEMPORARY" => not_yet("temporary tables"),
            "COMMIT" | "ROLLBACK" | "START" | "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" => Err(COMMITS.into()),
            "PREPARE" | "EXECUTE" | "DEALLOCATE" => Err("Dynamic SQL is not allowed in stored function or trigger".into()),
            "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "WITH" => not_yet(&format!("{} (a function may read tables, not write to them)", first)),
            "SET" => not_yet(&format!("SET {}", word(1))),
            _ => not_yet(&first),
        }
    }
}

// ---------- as it runs ----------

thread_local! {
    /// The functions that run on this thread, the outermost first.
    static RUNNING: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The writes that run, the outermost first.
    static WRITES: RefCell<Vec<Written>> = const { RefCell::new(Vec::new()) };
    /// Until when the outermost call in a write may run.
    static DUE: Cell<Option<Instant>> = const { Cell::new(None) };
}

struct Written {
    /// The tables it changes. Empty: a trigger's body, which sees them as they are.
    tables: Vec<String>,
    /// So many calls read one of them; and did the one that runs?
    calls: u64,
    now: bool,
}

/// While it lives, a statement that changes these tables runs on this thread.
///
/// In MySQL a function called for a row sees what the statement did to the
/// rows before it. Here it sees what was there when the statement began. Of
/// one row that is the same, of several it is not: that is an error.
pub(crate) struct Writing {
    on: bool,
    /// It is known to write one row, and to ask its functions of no other.
    one: bool,
    /// ... or is, if it finds no more than one: no function says which.
    plain: bool,
}

impl Writing {
    #[inline]
    pub(crate) fn of(st: &Stmt, cat: &Catalog, s: &Session) -> Writing {
        if cat.functions.is_empty() || !matches!(st, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_)) {
            return Writing { on: false, one: false, plain: false };
        }
        let asks = |e: &Expr| first(e).is_some() || crate::query::has_subquery(e);
        let plain = match st {
            Stmt::Update(u) => !u.filter.iter().chain(u.order_by.iter().map(|o| &o.0)).chain(u.joins.iter().flat_map(|j| j.ons())).any(asks),
            Stmt::Delete(d) => !d.filter.iter().chain(d.order_by.iter().map(|o| &o.0)).chain(d.joins.iter().flat_map(|j| j.ons())).any(asks),
            _ => false,
        };
        let mut w = Writing::to(crate::fire::written_to(st, cat, s));
        (w.one, w.plain) = (matches!(st, Stmt::Insert(i) if i.select.is_none() && i.rows.len() == 1), plain);
        w
    }

    /// The body of a trigger: it reads through the writes before it.
    pub(crate) fn body(cat: &Catalog) -> Writing {
        if cat.functions.is_empty() { Writing { on: false, one: false, plain: false } } else { Writing::to(Vec::new()) }
    }

    fn to(tables: Vec<String>) -> Writing {
        WRITES.with(|w| w.borrow_mut().push(Written { tables, calls: 0, now: false }));
        Writing { on: true, one: false, plain: false }
    }

    /// It is done: it found so many rows, and changed so many.
    pub(crate) fn done(&self, found: u64, changed: u64) -> Result<(), String> {
        let calm = !self.on || self.one || changed == 0 || self.plain && found <= 1;
        match !calm && WRITES.with(|w| w.borrow().last().is_some_and(|w| w.calls > 1)) {
            true => Err("nadb does not run a write of several rows yet whose function reads the table that is written: in MySQL it sees each row as soon as it is changed. Write one row at a time, or work the values out in a SELECT first".into()),
            false => Ok(()),
        }
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        if self.on {
            WRITES.with(|w| w.borrow_mut().pop());
        }
    }
}

/// While it lives, a function of this name runs.
struct Running(bool);

impl Running {
    fn new(name: &str, depth: u32) -> Result<Running, String> {
        let low = name.to_lowercase();
        if RUNNING.with(|r| r.borrow().contains(&low)) {
            return Err("Recursive stored functions and triggers are not allowed.".into());
        }
        if depth >= DEEPEST {
            return Err(format!("nadb runs functions that call each other at most {} deep", DEEPEST));
        }
        let first = RUNNING.with(|r| {
            r.borrow_mut().push(low);
            r.borrow().len() == 1
        });
        if first {
            WRITES.with(|w| w.borrow_mut().iter_mut().for_each(|w| w.now = false));
            DUE.set(WRITES.with(|w| !w.borrow().is_empty()).then(|| Instant::now() + LONGEST_IN_A_WRITE));
        }
        Ok(Running(first))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.with(|r| r.borrow_mut().pop());
        if self.0 {
            DUE.set(None);
        }
    }
}

/// Code, SQLSTATE, text as it is told, and as it goes on.
#[derive(Clone)]
struct Told {
    code: u16,
    state: String,
    text: String,
    whole: String,
}

impl Told {
    fn new(code: u16, state: &str, text: impl Into<String>) -> Told {
        let text = text.into();
        Told { code, state: state.into(), whole: crate::triggers::signal(state, code, &text), text }
    }

    fn of(e: String) -> Told {
        if let Some((state, code, text)) = crate::triggers::signalled(&e) {
            return Told { code, state: state.into(), text, whole: e };
        }
        let (code, state) = HOOKS.get().map_or((1105, "HY000"), |h| (h.0)(&e));
        Told { code, state: state.into(), text: e.clone(), whole: e }
    }

    /// No handler takes these: nothing more is to run.
    fn is_final(&self) -> bool {
        matches!(self.code, 1317 | 3024) || self.whole == crate::triggers::UNTOLD || self.whole == TOO_LONG
    }
}

const TOO_LONG: &str = "Query execution was interrupted, maximum statement execution time exceeded: a function called by a write may run 10 seconds in nadb, since other writes wait for it";

enum Flow {
    Next,
    Leave(String),
    Iterate(String),
    /// To the end of the block of this number: its EXIT handler ran.
    Exit(usize),
    Return(Value),
    Fail(Told),
}

/// A cursor's query, and its rows with the types they have, once it is open.
type Cursor<'a> = (&'a Ask, Option<(usize, VecDeque<Vec<Value>>)>);

struct Block<'a> {
    handlers: &'a [Catch],
    cursors: HashMap<&'a str, Cursor<'a>>,
}

struct Frame<'a> {
    cat: &'a Catalog,
    rd: &'a dyn Reader,
    s: Session,
    vars: HashMap<&'a str, (&'a ColDef, Value)>,
    blocks: Vec<Block<'a>>,
    /// The blocks whose handlers a running handler does not see.
    hidden: Vec<std::ops::Range<usize>>,
    /// What the running handlers were called for.
    conditions: Vec<Told>,
    /// What the last statement warned of.
    warned: Vec<Told>,
    returns: &'a ColDef,
    charge: crate::query::Charge,
}

/// One call: of the function named by a marker, with these arguments, for a
/// statement that reads `rd` by `cat`.
pub(crate) fn run(name: &str, args: Vec<Value>, cat: &Catalog, rd: &dyn Reader, s: &Session, ctx: &mut Ctx) -> Result<Value, String> {
    let f = find(name, cat, s)?.clone();
    let (Some(returns), Some(code)) = (&f.made.returns, &f.made.code) else { return Err(format!("FUNCTION {} does not exist", f.name)) };
    if f.made.params.len() != args.len() {
        return Err(format!("Incorrect number of arguments for FUNCTION {}; expected {}, got {}", f.name, f.made.params.len(), args.len()));
    }
    // (Only the columns of an answer are asked for.)
    if ctx.more.shape {
        return Ok(Value::Null);
    }
    // (The policies of the statement around it are not those of who it runs
    // as. Without them a table that is held is refused: `may`, and `narrow`.)
    let bare = cat.rows.is_some().then(|| Catalog { rows: None, ..cat.clone() });
    let cat = bare.as_ref().unwrap_or(cat);
    let _running = Running::new(&f.name, ctx.body.depth)?;
    // Nothing of the statement around it is seen from inside.
    let _aside = crate::query::Aside::new();
    let db = f.name.split_once('.').map_or("", |n| n.0);
    let own = if f.made.invoker {
        crate::fire::session_in(&f.mode, db, s)
    } else {
        crate::fire::session_as(&f.definer, &f.mode, db, cat, s)?
    };
    let mut c = ctx.clone();
    c.modes = crate::eval::Modes::default();
    c.body.depth += 1;
    c.more.begin(&own);
    (c.div0, c.rows_before, c.writes) = (None, 0, crate::eval::Writes::default());
    let mut fr = Frame { cat, rd, s: own, vars: HashMap::new(), blocks: Vec::new(), hidden: Vec::new(), conditions: Vec::new(), warned: Vec::new(), returns: &returns.col, charge: crate::query::Charge::default() };
    let done = crate::fire::telling(|| {
        for ((_, v), x) in f.made.params.iter().zip(args) {
            let x = fr.taken(crate::zone::clock(x), &v.col, &mut c)?;
            fr.vars.insert(&v.key, (&v.col, x));
        }
        match fr.step(code, &mut c) {
            Flow::Return(v) => Ok(v),
            Flow::Fail(t) => Err(t.whole),
            _ => Err(crate::triggers::signal("2F005", 1321, &format!("FUNCTION {} ended without RETURN", f.name.split_once('.').map_or("", |n| n.1)))),
        }
    });
    (ctx.rng, ctx.row_salt) = (c.rng, c.row_salt);
    done
}

/// How well a handler fits: a number before a state before a class.
fn fits(h: &Catch, t: &Told) -> u8 {
    h.on.iter()
        .map(|o| match o {
            On::Number(n) => 3 * u8::from(*n == t.code),
            On::State(s) => 2 * u8::from(*s == t.state),
            On::Warning => u8::from(t.state.starts_with("01")),
            On::NotFound => u8::from(t.state.starts_with("02")),
            On::Exception => u8::from(!["00", "01", "02"].iter().any(|c| t.state.starts_with(c))),
        })
        .max()
        .unwrap_or(0)
}

fn same(l: &Option<String>, to: &str) -> bool {
    l.as_deref() == Some(to)
}

impl Puts for Frame<'_> {
    fn stands_for(&self, q: Option<&str>, n: &str, several: bool, greatest: bool) -> Result<Option<Expr>, String> {
        if q.is_some() || !n.starts_with(VAR) {
            return Ok(None);
        }
        let (c, v) = self.vars.get(n.to_ascii_lowercase().as_str()).ok_or_else(|| format!("Undeclared variable: {}", crate::parser::procedure::titled(n)))?;
        let e = crate::fire::standing(v, c, several, greatest);
        // (1 - 2 of two UNSIGNED is an error and not -1.)
        let unsigned = matches!(c.kind, Kind::Int { unsigned: true, .. } | Kind::Bit { .. }) && !v.is_null();
        Ok(Some(if unsigned { Expr::Cast { e: Box::new(e), ty: "unsigned".into() } } else { e }))
    }
}

/// An error of a step, as how it ends.
macro_rules! or_raise {
    ($me:ident, $ctx:ident, $x:expr) => {
        match $x {
            Ok(v) => v,
            Err(e) => return $me.raise(Told::of(e), $ctx),
        }
    };
}

impl<'a> Frame<'a> {
    fn goes_on(&self, ctx: &Ctx) -> Result<(), String> {
        if let Some(h) = HOOKS.get() {
            (h.1)();
        }
        if DUE.get().is_some_and(|d| Instant::now() >= d) {
            return Err(TOO_LONG.into());
        }
        ctx.more.go_on()
    }

    // ---------- values ----------

    /// `v` as a column of this type takes it.
    fn taken(&mut self, v: Value, col: &ColDef, ctx: &mut Ctx) -> Result<Value, String> {
        let v = crate::procs::taken(v, col, ctx, &self.s)?;
        // (As the variables of a procedure's connection: 16 MiB for all.)
        if crate::query::value_bytes(&v) > 4096 && self.vars.values().map(|x| crate::query::value_bytes(&x.1)).sum::<usize>() + crate::query::value_bytes(&v) > MOST_BYTES {
            return Err(crate::triggers::signal("HY001", 1038, "the variables of a function hold more than 16 MiB"));
        }
        Ok(v)
    }

    fn asked(&self, a: &Ask) -> Result<Ask, String> {
        match a {
            Ask::Value(e) => {
                let mut e = e.clone();
                self.put(&mut e)?;
                Ok(Ask::Value(e))
            }
            Ask::Query(q) => {
                let mut q = q.clone();
                self.put_select(&mut q)?;
                Ok(Ask::Query(q))
            }
            Ask::Late(sql, db) => {
                let toks = crate::lexer::tokenize(sql).map_err(|e| e.msg)?;
                let (mut out, mut at) = (String::new(), 0);
                for t in &toks {
                    let crate::lexer::Tok::Word(w) = &t.tok else { continue };
                    let Some((c, v)) = w.starts_with(VAR).then(|| self.vars.get(w.to_ascii_lowercase().as_str())).flatten() else { continue };
                    out += &sql[at..t.start];
                    // (A LIMIT takes a number, and not in brackets.)
                    out += &match v {
                        Value::Int(n) if *n >= 0 => n.to_string(),
                        Value::UInt(n) => n.to_string(),
                        v => crate::procs::literal(v, c).0,
                    };
                    at = t.end;
                }
                out += &sql[at..];
                match crate::parse_in(&out, db).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) {
                    Some(Stmt::Select(q)) => Ok(Ask::Query(Box::new(q))),
                    _ => Err("expected a SELECT".into()),
                }
            }
        }
    }

    fn rows(&mut self, a: &Ask, kind: Option<&Kind>, ctx: &mut Ctx) -> Result<crate::query::ResultSet, String> {
        self.goes_on(ctx)?;
        let q = match self.asked(a)? {
            Ask::Value(e) => {
                let e = kind.map_or_else(|| e.clone(), |k| crate::query::into_kind(&e, k, &crate::query::Sources::default()));
                Box::new(Select { items: vec![SelItem::Expr(e, None)], ..Select::nothing() })
            }
            Ask::Query(q) => q,
            Ask::Late(..) => unreachable!("read above"),
        };
        if !matches!(a, Ask::Value(e) if !crate::query::has_subquery(e)) {
            self.may(&q)?;
        }
        ctx.more.begin(&self.s);
        let r = crate::query::select(&q, self.cat, self.rd, ctx, &self.s);
        self.warned = ctx.more.warned().list.into_iter().filter(|w| w.level == crate::warn::Level::Warning).map(|w| match w.code {
            0 => Told::of(w.text),
            n => Told::new(n, "01000", w.text),
        }).collect();
        r
    }

    /// May the one in whose name it runs read this? And does a write that is
    /// under way change it?
    fn may(&self, q: &Select) -> Result<(), String> {
        let st = Stmt::Select(q.clone());
        if let Some(a) = &self.s.access {
            crate::access::check(&st, self.cat, &self.cat.acl, &self.s, a).map_err(|d| d.told())?;
        }
        let tables = crate::fire::under(crate::query::params::names_of(&st, &self.s.database), self.cat);
        if self.s.access.as_ref().is_some_and(|a| !a.bypass && !(a.security.is_empty() && self.cat.acl.security.is_empty())) {
            if let Some(n) = tables.iter().find(|n| self.cat.get(n).is_some_and(|t| crate::query::policy::held(t, self.cat, &self.s))) {
                return not_yet(&format!("a SELECT of table '{}', whose row policies hold the account it runs as,", n.rsplit('.').next().unwrap_or(n)));
            }
        }
        WRITES.with(|w| {
            if let Some(w) = w.borrow_mut().last_mut() {
                if !w.now && tables.iter().any(|t| w.tables.contains(t)) {
                    (w.now, w.calls) = (true, w.calls + 1);
                }
            }
        });
        Ok(())
    }

    /// What a loop counts and asks with: signed whole numbers, none of them
    /// NULL, and nothing that does not fit. All else (None) goes the way of
    /// a SELECT, which knows MySQL's types.
    fn number(&self, e: &Expr) -> Option<i64> {
        match e {
            Expr::Lit(Lit::Num(n)) if n.len() < 19 && n.bytes().all(|b| b.is_ascii_digit()) => n.parse().ok(),
            Expr::Col(None, n) if n.starts_with(VAR) => match self.vars.get(n.as_str())? {
                (ColDef { kind: Kind::Int { unsigned: false, .. }, .. }, Value::Int(v)) => Some(*v),
                _ => None,
            },
            Expr::Binary(op, a, b) => {
                let (a, b) = (self.number(a)?, self.number(b)?);
                match op.as_str() {
                    "+" => a.checked_add(b),
                    "-" => a.checked_sub(b),
                    "*" => a.checked_mul(b),
                    "%" | "mod" => a.checked_rem(b),
                    "=" => Some(i64::from(a == b)),
                    "<>" | "!=" => Some(i64::from(a != b)),
                    "<" => Some(i64::from(a < b)),
                    "<=" => Some(i64::from(a <= b)),
                    ">" => Some(i64::from(a > b)),
                    ">=" => Some(i64::from(a >= b)),
                    "and" => Some(i64::from(a != 0 && b != 0)),
                    "or" => Some(i64::from(a != 0 || b != 0)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn worth(&mut self, a: &Ask, kind: Option<&Kind>, ctx: &mut Ctx) -> Result<Value, String> {
        if let (Ask::Value(e), None | Some(Kind::Int { .. })) = (a, kind) {
            if let Some(n) = self.number(e) {
                self.goes_on(ctx)?;
                self.warned.clear();
                return Ok(Value::Int(n));
            }
        }
        let mut r = self.rows(a, kind, ctx)?;
        Ok(crate::zone::clock(r.rows.pop().and_then(|mut r| r.pop()).unwrap_or(Value::Null)))
    }

    /// The value of an expression as `col` takes it.
    fn given(&mut self, a: &Ask, col: &ColDef, ctx: &mut Ctx) -> Result<Value, String> {
        if let (Ask::Value(e), Kind::Int { bits: 32 | 64, unsigned: false }) = (a, &col.kind) {
            if let Some(n) = self.number(e).filter(|n| matches!(col.kind, Kind::Int { bits: 64, .. }) || i32::try_from(*n).is_ok()) {
                self.goes_on(ctx)?;
                self.warned.clear();
                return Ok(Value::Int(n));
            }
        }
        let s = self.s.clone();
        let _strict = crate::exec::StrictWrite::set(crate::session::is_strict(&s));
        let v = crate::session::no_zero_divisor(ctx, false, &s, |ctx| self.worth(a, Some(&col.kind), ctx));
        let v = v.map_err(|e| if crate::session::is_strict(&s) { crate::exec::compared_in_write(e) } else { e })?;
        self.taken(v, col, ctx)
    }

    fn assign(&mut self, key: &str, v: Value, ctx: &mut Ctx) -> Result<(), String> {
        let (col, _) = self.vars.get(key).ok_or_else(|| format!("Undeclared variable: {}", crate::parser::procedure::titled(key)))?;
        let col: &'a ColDef = col;
        let v = self.taken(v, col, ctx)?;
        self.vars.get_mut(key).expect("just seen").1 = v;
        Ok(())
    }

    // ---------- steps ----------

    fn steps(&mut self, l: &'a [Code], ctx: &mut Ctx) -> Flow {
        for s in l {
            match self.step(s, ctx) {
                Flow::Next => {}
                other => return other,
            }
        }
        Flow::Next
    }

    fn step(&mut self, s: &'a Code, ctx: &mut Ctx) -> Flow {
        if let Err(e) = self.goes_on(ctx) {
            return Flow::Fail(Told::of(e));
        }
        match s {
            Code::Block { label, body, cursors, handlers } => {
                let me = self.blocks.len();
                self.blocks.push(Block { handlers, cursors: cursors.iter().map(|(n, q)| (n.as_str(), (q, None))).collect() });
                let flow = self.steps(body, ctx);
                self.blocks.truncate(me);
                match flow {
                    Flow::Exit(i) if i == me => Flow::Next,
                    Flow::Leave(l) if same(label, &l) => Flow::Next,
                    other => other,
                }
            }
            Code::Declare(vars, default) => {
                for x in vars {
                    self.vars.insert(&x.key, (&x.col, Value::Null));
                }
                if let Some(d) = default {
                    let v = or_raise!(self, ctx, self.given(d, &vars[0].col, ctx));
                    for x in vars {
                        self.vars.insert(&x.key, (&x.col, v.clone()));
                    }
                }
                Flow::Next
            }
            Code::Let(key, a) => {
                let Some(col) = self.vars.get(key.as_str()).map(|v| v.0) else { return Flow::Fail(Told::of(format!("Undeclared variable: {}", key))) };
                let v = or_raise!(self, ctx, self.given(a, col, ctx));
                self.vars.insert(key, (col, v));
                self.ended(ctx)
            }
            Code::If(arms, otherwise) => {
                for (when, then) in arms {
                    if holds(&or_raise!(self, ctx, self.worth(when, None, ctx))) {
                        return self.steps(then, ctx);
                    }
                }
                self.steps(otherwise, ctx)
            }
            Code::Case(of, arms, otherwise) => {
                // (What is compared is worked out once.)
                let held = match of {
                    None => None,
                    Some(of) => {
                        let mut r = or_raise!(self, ctx, self.rows(of, None, ctx));
                        let v = crate::zone::clock(r.rows.pop().and_then(|mut r| r.pop()).unwrap_or(Value::Null));
                        let c = r.columns.pop();
                        Some(crate::query::of_outer(&v, c.as_ref().and_then(|c| c.mode), c.and_then(|c| c.kind), false, false, &|_| None))
                    }
                };
                for (when, then) in arms {
                    let v = match &held {
                        None => self.worth(when, None, ctx),
                        Some(of) => self.equal(of, when, ctx),
                    };
                    if holds(&or_raise!(self, ctx, v)) {
                        return self.steps(then, ctx);
                    }
                }
                match otherwise {
                    Some(l) => self.steps(l, ctx),
                    None => self.raise(Told::new(1339, "20000", "Case not found for CASE statement"), ctx),
                }
            }
            Code::Loop { label, first, last, body } => loop {
                if let Err(e) = self.goes_on(ctx) {
                    return Flow::Fail(Told::of(e));
                }
                if let Some(w) = first {
                    if !holds(&or_raise!(self, ctx, self.worth(w, None, ctx))) {
                        return Flow::Next;
                    }
                }
                match self.steps(body, ctx) {
                    Flow::Next => {}
                    Flow::Leave(l) if same(label, &l) => return Flow::Next,
                    // (Anew, without asking UNTIL, as MySQL.)
                    Flow::Iterate(l) if same(label, &l) => continue,
                    other => return other,
                }
                if let Some(w) = last {
                    if holds(&or_raise!(self, ctx, self.worth(w, None, ctx))) {
                        return Flow::Next;
                    }
                }
            },
            Code::Leave(l) => Flow::Leave(l.clone()),
            Code::Iterate(l) => Flow::Iterate(l.clone()),
            Code::Return(a) => {
                let col = self.returns;
                // (MySQL has other words for it than for a variable.)
                let long = |e: String| e.replace("Data too long for column '", "Data truncated for column '");
                Flow::Return(or_raise!(self, ctx, self.given(a, col, ctx).map_err(long)))
            }
            Code::Into(a, names) => {
                let mut r = or_raise!(self, ctx, self.rows(a, None, ctx));
                if r.columns.len() != names.len() {
                    return self.raise(Told::new(1222, "21000", "The used SELECT statements have a different number of columns"), ctx);
                }
                if r.rows.len() > 1 {
                    return self.raise(Told::new(1172, "42000", "Result consisted of more than one row"), ctx);
                }
                // (No row: the variables stay as they are.)
                let Some(row) = r.rows.pop() else {
                    self.warned.push(Told::new(1329, "02000", "No data - zero rows fetched, selected, or processed"));
                    return self.ended(ctx);
                };
                for (n, v) in names.iter().zip(row) {
                    or_raise!(self, ctx, self.assign(n, crate::zone::clock(v), ctx));
                }
                self.ended(ctx)
            }
            Code::Open(c) => {
                let Some((q, rows)) = self.cursor(c) else { return self.raise(Told::new(1324, "42000", "Undefined CURSOR"), ctx) };
                if rows.is_some() {
                    return self.raise(Told::new(1325, "24000", "Cursor is already open"), ctx);
                }
                let q: &'a Ask = q;
                let r = or_raise!(self, ctx, self.rows(q, None, ctx));
                or_raise!(self, ctx, self.charge.add(r.rows.iter().flatten().map(|v| crate::query::value_bytes(v) + 24).sum()));
                if let Some(c) = self.cursor(c) {
                    c.1 = Some((r.columns.len(), r.rows.into()));
                }
                self.ended(ctx)
            }
            Code::Close(c) => match self.cursor(c).and_then(|c| c.1.take()) {
                Some(_) => Flow::Next,
                None => self.raise(Told::new(1326, "24000", "Cursor is not open"), ctx),
            },
            Code::Fetch(c, into) => {
                self.warned.clear();
                let Some((width, rows)) = self.cursor(c).and_then(|c| c.1.as_mut()) else { return self.raise(Told::new(1326, "24000", "Cursor is not open"), ctx) };
                if *width != into.len() {
                    return self.raise(Told::new(1328, "HY000", "Incorrect number of FETCH variables"), ctx);
                }
                let Some(row) = rows.pop_front() else { return self.raise(Told::new(1329, "02000", "No data - zero rows fetched, selected, or processed"), ctx) };
                for (k, v) in into.iter().zip(row) {
                    or_raise!(self, ctx, self.assign(k, crate::zone::clock(v), ctx));
                }
                Flow::Next
            }
            Code::Signal { again, state, message, errno } => self.signal(*again, state, message, errno, ctx),
            Code::Diagnostics { condition, take } => {
                let c = match condition {
                    None => None,
                    Some(n) => match self.conditions.last().filter(|_| *n == 1).cloned().or_else(|| self.warned.get((*n as usize).wrapping_sub(1)).cloned()) {
                        None => return self.raise(Told::new(1758, "35000", "Invalid condition number"), ctx),
                        c => c,
                    },
                };
                let n = if self.conditions.is_empty() { self.warned.len() } else { 1 };
                for (to, item) in take {
                    let v = match (item.as_str(), &c) {
                        ("RETURNED_SQLSTATE", Some(c)) => Value::Text(c.state.clone()),
                        ("MYSQL_ERRNO", Some(c)) => Value::Int(c.code.into()),
                        ("MESSAGE_TEXT", Some(c)) => Value::Text(c.text.clone()),
                        _ => Value::Int(n as i64),
                    };
                    or_raise!(self, ctx, self.assign(to, v, ctx));
                }
                Flow::Next
            }
        }
    }

    fn equal(&mut self, a: &Expr, b: &Ask, ctx: &mut Ctx) -> Result<Value, String> {
        let Ask::Value(b) = b else { return Err("a LIMIT with a variable is not supported in a CASE".into()) };
        self.worth(&Ask::Value(Expr::Binary("=".into(), Box::new(a.clone()), Box::new(b.clone()))), None, ctx)
    }

    fn cursor(&mut self, name: &str) -> Option<&mut Cursor<'a>> {
        self.blocks.iter_mut().rev().find_map(|b| b.cursors.get_mut(name))
    }

    /// A statement is done: what it warned of finds its handler.
    fn ended(&mut self, ctx: &mut Ctx) -> Flow {
        if self.warned.is_empty() || self.blocks.iter().all(|b| b.handlers.is_empty()) {
            return Flow::Next;
        }
        let w = self.warned[self.warned.len() - 1].clone();
        self.handled(&w, ctx).unwrap_or(Flow::Next)
    }

    /// An error finds its handler, or ends the function.
    fn raise(&mut self, t: Told, ctx: &mut Ctx) -> Flow {
        match if t.is_final() { None } else { self.handled(&t, ctx) } {
            Some(flow) => flow,
            None => Flow::Fail(t),
        }
    }

    /// Run the handler for this, if there is one: the innermost block's that
    /// has any, and there the one that says it most exactly.
    fn handled(&mut self, t: &Told, ctx: &mut Ctx) -> Option<Flow> {
        let (at, h) = (0..self.blocks.len()).rev().filter(|i| !self.hidden.iter().any(|r| r.contains(i))).find_map(|i| {
            let h = self.blocks[i].handlers.iter().map(|h| (fits(h, t), h)).filter(|x| x.0 > 0).max_by_key(|x| x.0)?;
            Some((i, h.1))
        })?;
        self.hidden.push(at..self.blocks.len());
        self.conditions.push(t.clone());
        let flow = self.step(&h.then, ctx);
        self.conditions.pop();
        self.hidden.pop();
        self.warned.clear();
        Some(match flow {
            Flow::Next if h.exit => Flow::Exit(at),
            other => other,
        })
    }

    fn signal(&mut self, again: bool, state: &Option<String>, message: &Option<Ask>, errno: &Option<Ask>, ctx: &mut Ctx) -> Flow {
        let was = self.conditions.last().cloned();
        if again && was.is_none() {
            return self.raise(Told::new(1645, "0K000", "RESIGNAL when handler not active"), ctx);
        }
        let (mut code, state, mut text) = match (state, was.filter(|_| again)) {
            (None, Some(w)) => (w.code, w.state, w.text),
            (state, was) => {
                let state = state.clone().unwrap_or_default();
                let (code, text) = match &state[..2] {
                    "01" => (1642, "Unhandled user-defined warning condition"),
                    "02" => (1643, "Unhandled user-defined not found condition"),
                    _ => (1644, "Unhandled user-defined exception condition"),
                };
                // (RESIGNAL with another state keeps the text there was.)
                match was {
                    Some(w) => (w.code, state, w.text),
                    None => (code, state, text.into()),
                }
            }
        };
        if let Some(m) = message {
            match or_raise!(self, ctx, self.worth(m, None, ctx)).to_text() {
                None => return self.raise(Told::new(1231, "42000", "Variable 'MESSAGE_TEXT' can't be set to the value of 'NULL'"), ctx),
                Some(v) => text = v,
            }
            if text.chars().count() > 128 {
                return self.raise(Told::new(1648, "HY000", "Data too long for condition item 'MESSAGE_TEXT'"), ctx);
            }
        }
        if let Some(n) = errno {
            let v = or_raise!(self, ctx, self.worth(n, None, ctx)).to_text();
            match v.as_ref().and_then(|t| t.parse::<u16>().ok()).filter(|n| *n > 0) {
                Some(n) => code = n,
                None => return self.raise(Told::new(1231, "42000", format!("Variable 'MYSQL_ERRNO' can't be set to the value of '{}'", v.unwrap_or_else(|| "NULL".into()))), ctx),
            }
        }
        let t = Told::new(code, &state, text);
        if t.state.starts_with("01") {
            self.warned = vec![t.clone()];
            return self.handled(&t, ctx).unwrap_or(Flow::Next);
        }
        self.raise(t, ctx)
    }
}

#[cfg(test)]
#[path = "functions_tests.rs"]
mod tests;
