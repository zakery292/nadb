//! Row policies (doc 06 section 3): which rows of a table a statement may
//! see and write, by the account it is run for and the claims of its token.
//!
//! No statement gets a condition added. A table under policies is given to
//! the statement as another table, with an id of its own (`Guard`), and the
//! reader the statement runs on (`Guarded`) answers that id with the allowed
//! rows and index entries of the real one. So counts, extrema, ordered and
//! parallel reads, joins, subqueries and views need not know of policies,
//! and nothing a user wrote is evaluated on a hidden row. What a policy asks
//! of a column also goes to the planner (`Source::policy`), for indexes.
//!
//! `enter` arranges for it once per statement. A table that is looked up
//! without is refused (`source`), and an id nobody arranged for has no rows.
//! Writes go to the real table: `whole`, `check_new`, `check_old`.

use super::*;
use crate::acl::{Access, Who};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU32;
use std::sync::Mutex;

pub const CREATE_ROW_SECURITY: &str = "CREATE TABLE IF NOT EXISTS row_security (db VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, tbl VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, enabled TINYINT NOT NULL DEFAULT 0, forced TINYINT NOT NULL DEFAULT 0, PRIMARY KEY (db, tbl))";
pub const CREATE_ROW_POLICIES: &str = "CREATE TABLE IF NOT EXISTS row_policies (db VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, tbl VARCHAR(64) COLLATE utf8mb4_bin NOT NULL, name VARCHAR(64) NOT NULL, cmd VARCHAR(10) NOT NULL, restrictive TINYINT NOT NULL DEFAULT 0, roles TEXT NOT NULL, using_sql TEXT NOT NULL, check_sql TEXT NOT NULL, PRIMARY KEY (db, tbl, name))";
/// (claims: lines of value, tab, claim.)
pub const CREATE_TOKEN_MAPPINGS: &str = "CREATE TABLE IF NOT EXISTS token_mappings (name VARCHAR(64) NOT NULL PRIMARY KEY, issuer VARCHAR(512) NOT NULL, audience VARCHAR(512) NOT NULL, algorithm VARCHAR(10) NOT NULL, key_text MEDIUMTEXT NOT NULL, claims TEXT NOT NULL, role VARCHAR(400) NOT NULL, role_claim VARCHAR(255) NOT NULL, leeway INT NOT NULL DEFAULT 30)";

// ---------- what an administrator said ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    All,
    Select,
    Insert,
    Update,
    Delete,
}

impl Cmd {
    pub const NAMES: [(&'static str, Cmd); 5] = [("ALL", Cmd::All), ("SELECT", Cmd::Select), ("INSERT", Cmd::Insert), ("UPDATE", Cmd::Update), ("DELETE", Cmd::Delete)];

    pub fn name(self) -> &'static str {
        Cmd::NAMES.iter().find(|x| x.1 == self).unwrap().0
    }
    pub fn of(s: &str) -> Option<Cmd> {
        Cmd::NAMES.iter().find(|x| x.0.eq_ignore_ascii_case(s)).map(|x| x.1)
    }
}

/// An expression of a policy: as written, and as read (None: it cannot be
/// read, and lets nothing in).
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub text: String,
    expr: Option<Expr>,
}

impl Rule {
    pub fn new(text: &str) -> Rule {
        let text = crate::lexer::unguarded(text);
        Rule { expr: read(&text).ok(), text: text.into_owned() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    pub name: String,
    pub cmd: Cmd,
    pub restrictive: bool,
    /// Roles and accounts it is for; empty: everybody.
    pub to: Vec<Who>,
    pub using: Option<Rule>,
    pub check: Option<Rule>,
}

/// Row security of one table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Security {
    pub enabled: bool,
    /// Administrators are held to it too.
    pub forced: bool,
    pub policies: Vec<Policy>,
}

/// CREATE TOKEN MAPPING: what makes a token good, and what it says.
#[derive(Clone, PartialEq)]
pub struct Mapping {
    pub name: String,
    pub issuer: String,
    pub audience: String,
    /// RS256, ES256, EdDSA or HS256: never the token's choice.
    pub algorithm: String,
    /// PEM, JWKS, or the secret of HS256.
    pub key: String,
    /// (value, claim), a claim inside others as `a.b`.
    pub values: Vec<(String, String)>,
    pub role: Option<String>,
    pub role_claim: Option<String>,
    pub leeway: u32,
}

impl std::fmt::Debug for Mapping {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mapping({})", self.name)
    }
}

/// What a checked token says.
pub struct Claims {
    pub values: BTreeMap<String, String>,
    /// Seconds since 1970 when it stops counting (the leeway is in it).
    pub until: u64,
    pub mapping: Arc<Mapping>,
}

impl std::fmt::Debug for Claims {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Claims({})", self.mapping.name)
    }
}

// ---------- reading an expression ----------

const SHAPE: &str = "a policy may use the table's columns, constants, session('name'), current_user(), current_role(), starts_with(), comparisons, AND, OR, NOT, IN, BETWEEN and IS NULL";

fn read(text: &str) -> Result<Expr, String> {
    let mut all = crate::parse_script(&format!("SELECT ({}\n)", text)).map_err(|e| e.to_string())?;
    let (Some(Stmt::Select(sel)), true) = (all.pop().map(|p| p.stmt), all.is_empty()) else { return Err(SHAPE.into()) };
    let plain = sel.from.is_none() && sel.filter.is_none() && sel.union.is_empty() && sel.group_by.is_empty() && sel.having.is_none() && sel.order_by.is_empty() && sel.limit.is_none() && !sel.distinct && sel.lock.is_none();
    match <[SelItem; 1]>::try_from(sel.items) {
        Ok([SelItem::Expr(e, _)]) if plain => Ok(e),
        _ => Err(SHAPE.into()),
    }
}

/// Is `text` an expression a policy on `t` may have?
pub fn validate(text: &str, t: &Arc<TableDef>) -> Result<(), String> {
    let e = read(text)?;
    let none = Values { user: String::new(), role: String::new(), claims: None };
    let mut why = None;
    Binder { t, sources: one_source(t), v: &none, why: &mut why }.rule(&e, false);
    why.map_or(Ok(()), Err)
}

/// The values a policy reads that are not the row's.
struct Values<'a> {
    user: String,
    role: String,
    claims: Option<&'a Claims>,
}

/// One side of a comparison.
enum Side<'e> {
    Col(usize),
    /// A constant of the policy.
    Const(&'e Expr),
    /// A session value (None: not set, or empty).
    Said(Option<String>),
}

// ---------- an expression made ready ----------

/// A policy as a test of a stored row. Negations are pushed down to the
/// comparisons, where NULL is neither true nor false, so two answers do.
enum Pred {
    Always,
    Never,
    All(Vec<Pred>),
    Any(Vec<Pred>),
    Test(Test),
    /// The column's text is this one, byte for byte (or, `not`, another).
    Same { col: usize, bytes: Vec<u8>, not: bool },
    Starts { col: usize, bytes: Vec<u8>, not: bool },
    /// Anything else, on the decoded row.
    Expr(Expr),
}

struct Binder<'a> {
    t: &'a Arc<TableDef>,
    sources: Sources,
    v: &'a Values<'a>,
    /// Why it is no expression for a policy.
    why: &'a mut Option<String>,
}

fn all_of(v: Vec<Pred>) -> Pred {
    let mut out = Vec::new();
    for p in v {
        match p {
            Pred::Never => return Pred::Never,
            Pred::Always => {}
            Pred::All(x) => out.extend(x),
            p => out.push(p),
        }
    }
    match out.len() {
        0 => Pred::Always,
        1 => out.pop().unwrap(),
        _ => Pred::All(out),
    }
}

fn any_of(v: Vec<Pred>) -> Pred {
    let mut out = Vec::new();
    for p in v {
        match p {
            Pred::Always => return Pred::Always,
            Pred::Never => {}
            Pred::Any(x) => out.extend(x),
            p => out.push(p),
        }
    }
    match out.len() {
        0 => Pred::Never,
        1 => out.pop().unwrap(),
        _ => Pred::Any(out),
    }
}

fn negated(op: &str) -> Option<&'static str> {
    Some(match op {
        "=" => "<>",
        "<>" => "=",
        "<" => ">=",
        ">=" => "<",
        ">" => "<=",
        "<=" => ">",
        _ => return None,
    })
}

impl Binder<'_> {
    fn no(&mut self, why: String) -> Pred {
        self.why.get_or_insert(why);
        Pred::Never
    }

    fn side<'e>(&mut self, e: &'e Expr) -> Option<Side<'e>> {
        let set = |s: Option<String>| Side::Said(s.filter(|s| !s.is_empty()));
        match e {
            Expr::Col(q, n) => {
                let short = self.t.name.rsplit('.').next().unwrap_or("");
                match self.t.column(n).filter(|_| q.as_ref().is_none_or(|q| q.eq_ignore_ascii_case(short))) {
                    Some(c) if matches!(self.t.columns[c].kind, Kind::Json) => {
                        self.no(format!("column '{}' is JSON: a policy cannot compare it", n));
                        None
                    }
                    Some(c) => Some(Side::Col(c)),
                    None => {
                        self.no(format!("Unknown column '{}' in 'policy'", n));
                        None
                    }
                }
            }
            Expr::Lit(_) => Some(Side::Const(e)),
            Expr::Unary("-", x) if matches!(**x, Expr::Lit(Lit::Num(_))) => Some(Side::Const(e)),
            Expr::Func(n, a) => match (n.to_ascii_lowercase().as_str(), &a[..]) {
                ("session", [Expr::Lit(Lit::Str(name))]) => Some(set(self.v.claims.and_then(|c| c.values.get(name).cloned()))),
                ("current_user", []) => Some(set(Some(self.v.user.clone()))),
                ("current_role", []) => Some(set(Some(self.v.role.clone()))),
                _ => {
                    self.no(SHAPE.into());
                    None
                }
            },
            _ => {
                self.no(SHAPE.into());
                None
            }
        }
    }

    /// True for the rows `e` is true for (`neg`: NOT e).
    fn rule(&mut self, e: &Expr, neg: bool) -> Pred {
        match e {
            Expr::Binary(op, a, b) if op == "and" || op == "or" => {
                let both = vec![self.rule(a, neg), self.rule(b, neg)];
                if (op == "and") != neg { all_of(both) } else { any_of(both) }
            }
            Expr::Unary(op, a) if op.trim().eq_ignore_ascii_case("not") || *op == "!" => self.rule(a, !neg),
            Expr::Binary(op, a, b) => {
                let Some(not) = negated(op) else { return self.no(SHAPE.into()) };
                self.compare(if neg { not } else { op }, a, b)
            }
            Expr::In { e, list, not } => {
                let not = *not != neg;
                let each = list.iter().map(|x| self.compare(if not { "<>" } else { "=" }, e, x)).collect();
                if not { all_of(each) } else { any_of(each) }
            }
            Expr::Between { e, lo, hi, not } => {
                if *not != neg {
                    any_of(vec![self.compare("<", e, lo), self.compare(">", e, hi)])
                } else {
                    all_of(vec![self.compare(">=", e, lo), self.compare("<=", e, hi)])
                }
            }
            Expr::Is { e, what: Lit::Null, not } => match self.side(e) {
                Some(Side::Col(_)) => self.ask(Expr::Is { e: e.clone(), what: Lit::Null, not: *not != neg }),
                Some(Side::Said(v)) => if v.is_none() != (*not != neg) { Pred::Always } else { Pred::Never },
                _ => self.no(SHAPE.into()),
            },
            Expr::Func(n, a) if n.eq_ignore_ascii_case("starts_with") => {
                let [of, with] = &a[..] else { return self.no("starts_with() takes two arguments".into()) };
                let with = match self.side(with) {
                    Some(Side::Said(v)) => v,
                    Some(Side::Const(Expr::Lit(Lit::Str(s)))) if !s.is_empty() => Some(s.clone()),
                    _ => return self.no("starts_with() takes a column (or session value) and a text that is not empty".into()),
                };
                match (self.side(of), with) {
                    (Some(Side::Col(col)), with) => {
                        if !matches!(self.t.columns[col].kind, Kind::Text { members: None, .. }) {
                            return self.no(format!("starts_with(): column '{}' is no text", self.t.columns[col].name));
                        }
                        with.map_or(Pred::Never, |w| Pred::Starts { col, bytes: w.into_bytes(), not: neg })
                    }
                    (Some(Side::Said(Some(v))), Some(w)) => if v.starts_with(&w) != neg { Pred::Always } else { Pred::Never },
                    (Some(Side::Said(_)), _) => Pred::Never,
                    _ => self.no(SHAPE.into()),
                }
            }
            Expr::Lit(Lit::Bool(b)) => if *b != neg { Pred::Always } else { Pred::Never },
            // (A flag: `USING (public)`.)
            Expr::Col(..) => match self.side(e) {
                Some(Side::Col(c)) if matches!(self.t.columns[c].kind, Kind::Int { .. }) => self.compare(if neg { "=" } else { "<>" }, e, &Expr::Lit(Lit::Num("0".into()))),
                Some(_) => self.no("a policy asks a comparison, or a column that is a whole number".into()),
                None => Pred::Never,
            },
            _ => self.no(SHAPE.into()),
        }
    }

    fn compare(&mut self, op: &str, a: &Expr, b: &Expr) -> Pred {
        let (Some(x), Some(y)) = (self.side(a), self.side(b)) else { return Pred::Never };
        let flipped = match op {
            "<" => ">",
            "<=" => ">=",
            ">" => "<",
            ">=" => "<=",
            o => o,
        };
        let same = |not| if (op == "=") != not { Pred::Always } else { Pred::Never };
        match (x, y) {
            (Side::Col(_), Side::Col(_) | Side::Const(_)) | (Side::Const(_), Side::Col(_)) => self.ask(Expr::Binary(op.into(), Box::new(a.clone()), Box::new(b.clone()))),
            (Side::Col(c), Side::Said(v)) => self.said(op, c, v),
            (Side::Said(v), Side::Col(c)) => self.said(flipped, c, v),
            (Side::Said(v), Side::Const(Expr::Lit(Lit::Str(s)))) | (Side::Const(Expr::Lit(Lit::Str(s))), Side::Said(v)) if matches!(op, "=" | "<>") => match v {
                Some(v) => same(v != *s),
                None => Pred::Never,
            },
            (Side::Said(v), Side::Said(w)) if matches!(op, "=" | "<>") => match (v, w) {
                (Some(v), Some(w)) => same(v != w),
                _ => Pred::Never,
            },
            (Side::Said(_), _) | (_, Side::Said(_)) => self.no("a session value is compared with a column, or by = and <> with a text".into()),
            _ => self.no("a comparison in a policy needs a column or a session value".into()),
        }
    }

    /// A column against a session value: never one made to fit. Texts are
    /// equal byte for byte ('Bob' is not 'bob', whatever the collation).
    fn said(&mut self, op: &str, col: usize, v: Option<String>) -> Pred {
        let c = &self.t.columns[col];
        let v = match &c.kind {
            Kind::Float { .. } | Kind::Bit { .. } | Kind::Json | Kind::Text { members: Some(_), .. } => return self.no(format!("column '{}' has a type that cannot be compared with a session value", c.name)),
            Kind::Bytes { .. } if !matches!(op, "=" | "<>") => return self.no(format!("column '{}' is binary: only = and <> with a session value", c.name)),
            Kind::Text { .. } | Kind::Bytes { .. } => match (v, op) {
                (Some(v), "=" | "<>") => return Pred::Same { col, bytes: v.into_bytes(), not: op == "<>" },
                (v, _) => v.map(Value::Text),
            },
            kind => v.and_then(|v| Value::Text(v.clone()).coerce(kind).ok().filter(|x| x.to_text().as_ref() == Some(&v))),
        };
        // (Not said, or no value of the column's type: neither true nor false.)
        let Some(v) = v else { return Pred::Never };
        self.ask(Expr::Binary(op.into(), Box::new(Expr::Col(None, c.name.clone())), Box::new(value_lit(&v))))
    }

    fn ask(&mut self, e: Expr) -> Pred {
        let strip = map_cols(&e, &mut |_, n| Some(Expr::Col(None, n.to_string())));
        match typed(&strip, &self.sources, true) {
            Ok(e) => {
                let mut ctx = Ctx { modes: modes_for(&self.sources), ..Ctx::default() };
                Test::new(&e, 0, &self.sources, &mut ctx).map_or(Pred::Expr(e), Pred::Test)
            }
            Err(why) => self.no(why),
        }
    }
}

impl Pred {
    /// The columns it looks at.
    fn cols(&self, out: &mut Vec<usize>, sources: &Sources) {
        match self {
            Pred::Always | Pred::Never => {}
            Pred::All(v) | Pred::Any(v) => v.iter().for_each(|p| p.cols(out, sources)),
            Pred::Test(t) => out.push(t.col),
            Pred::Same { col, .. } | Pred::Starts { col, .. } => out.push(*col),
            Pred::Expr(e) => walk(e, &mut |x| if let Expr::Col(q, n) = x { out.extend(locate(sources, q.as_deref(), n).map(|x| x.1)) }),
        }
    }

    /// Is it true for a row (`cell`: by column)? An error is not.
    fn holds<'r>(&self, cell: &dyn Fn(usize) -> Option<Raw<'r>>, g: &Guard) -> bool {
        let bytes = |col: usize| match cell(col) {
            Some(Raw::Text(b) | Raw::Bytes(b)) => Some(b),
            _ => None,
        };
        match self {
            Pred::Always => true,
            Pred::Never => false,
            Pred::All(v) => v.iter().all(|p| p.holds(cell, g)),
            Pred::Any(v) => v.iter().any(|p| p.holds(cell, g)),
            Pred::Test(t) => t.passes(cell(t.col)).unwrap_or(false),
            Pred::Same { col, bytes: b, not } => bytes(*col).is_some_and(|x| (x == &b[..]) != *not),
            Pred::Starts { col, bytes: b, not } => bytes(*col).is_some_and(|x| x.starts_with(b) != *not),
            Pred::Expr(e) => {
                let look = |_: Option<&str>, n: &str| g.of.column(n).map(|c| cell(c).map_or(Ok(Value::Null), |r| r.value()).unwrap_or(Value::Null));
                eval(e, &look, &mut Ctx { modes: g.modes.clone(), ..Ctx::default() }).is_ok_and(|v| truthy(&v))
            }
        }
    }

    /// What it asks of single columns, for the planner: conditions that every
    /// row it lets in meets (as a WHERE would compare).
    fn plan(&self, t: &TableDef, out: &mut Vec<Expr>) {
        let col = |c: usize| Box::new(Expr::Col(None, t.columns[c].name.clone()));
        let bin = |op: &str, c: usize, v: Expr| Expr::Binary(op.into(), col(c), Box::new(v));
        let text = |c: usize, b: &[u8]| match t.columns[c].kind {
            Kind::Bytes { .. } => value_lit(&Value::Bytes(b.to_vec())),
            _ => Expr::Lit(Lit::Str(String::from_utf8_lossy(b).into_owned())),
        };
        match self {
            Pred::All(v) => v.iter().for_each(|p| p.plan(t, out)),
            // (Nothing passes: no row is looked at.)
            Pred::Never => out.extend(t.pk.first().map(|p| bin("=", p.col, Expr::Lit(Lit::Null)))),
            Pred::Test(Test { col: c, op, .. }) => match op {
                TestOp::Cmp([false, true, false], v) => out.push(bin("=", *c, value_lit(v))),
                TestOp::Cmp([true, false, false], v) => out.push(bin("<", *c, value_lit(v))),
                TestOp::Cmp([true, true, false], v) => out.push(bin("<=", *c, value_lit(v))),
                TestOp::Cmp([false, false, true], v) => out.push(bin(">", *c, value_lit(v))),
                TestOp::Cmp([false, true, true], v) => out.push(bin(">=", *c, value_lit(v))),
                _ => {}
            },
            Pred::Same { col: c, bytes, not: false } => out.push(bin("=", *c, text(*c, bytes))),
            // One of several values of one column.
            Pred::Any(v) => {
                let one = |p: &Pred| match p {
                    Pred::Test(Test { col, op: TestOp::Cmp([false, true, false], v), .. }) => Some((*col, value_lit(v))),
                    Pred::Same { col, bytes, not: false } => Some((*col, text(*col, bytes))),
                    _ => None,
                };
                let all: Option<Vec<(usize, Expr)>> = v.iter().map(one).collect();
                if let Some(all) = all.filter(|a| a.iter().all(|x| x.0 == a[0].0)) {
                    out.push(Expr::In { e: col(all[0].0), list: all.into_iter().map(|x| x.1).collect(), not: false });
                }
            }
            Pred::Starts { col: c, bytes, not: false } => {
                // As a range: only where a longer text never comes before a
                // shorter one it starts with (a padded one may).
                let Kind::Text { mode, .. } = t.columns[*c].kind else { return };
                if mode.pads() {
                    return;
                }
                out.push(bin(">=", *c, text(*c, bytes)));
                if let Some(to) = after(bytes, mode) {
                    out.push(bin("<", *c, text(*c, &to)));
                }
            }
            _ => {}
        }
    }
}

/// A text that comes after all that begin with these ASCII bytes: with a last
/// character that the collation puts later (`-` is before `,`, `:` before `9`).
fn after(bytes: &[u8], mode: TextMode) -> Option<Vec<u8>> {
    let (last, start) = bytes.split_last().filter(|_| bytes.is_ascii())?;
    let one = |b: u8| char::from(b).to_string();
    // (Later by the letter itself, not by its accent or case only.)
    let by = if matches!(mode, TextMode::Exact { .. }) { mode } else { TextMode::default() };
    let next = (b' '..=b'~').filter(|b| by.compare(&one(*last), &one(*b)).is_lt()).min_by(|a, b| by.compare(&one(*a), &one(*b)))?;
    Some([start, &[next]].concat())
}

// ---------- a table under policies ----------

/// Ids of tables under policies (below those of derived tables).
const BASE: u32 = 0xFFC0_0000;
const END: u32 = 0xFFE0_0000;
static NEXT: AtomicU32 = AtomicU32::new(0);

/// What a table is looked up for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Use {
    Read,
    /// The rows an UPDATE (or a locking read) may find.
    Update,
    Delete,
    /// The rows an INSERT or an UPDATE may write.
    Inserted,
    Updated,
}

pub(crate) struct Guard {
    /// The real table, and the one that stands for it.
    of: Arc<TableDef>,
    table: Arc<TableDef>,
    pred: Pred,
    /// The columns `pred` looks at, ascending.
    cols: Vec<usize>,
    modes: crate::eval::Modes,
    plan: Vec<Expr>,
    /// The policy's own way to its rows (keys of the stand-in).
    way: Option<Plan>,
    /// Key ranges of the real table that hold allowed entries only, and all
    /// of their index.
    whole: Vec<(Vec<u8>, Vec<u8>)>,
    for_: Use,
    claims: Option<Arc<Claims>>,
}

/// Those of an account's tables that were asked for, for its next statements.
#[derive(Default)]
pub struct Made(Mutex<Vec<Arc<Guard>>>);

const KEPT: usize = 128;

impl Clone for Made {
    fn clone(&self) -> Made {
        Made::default()
    }
}
impl PartialEq for Made {
    fn eq(&self, _: &Made) -> bool {
        true
    }
}
impl std::fmt::Debug for Made {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Made")
    }
}

fn same_claims(a: &Option<Arc<Claims>>, b: &Option<Arc<Claims>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

impl Guard {
    fn new(of: &Arc<TableDef>, sec: &Security, a: &Access, claims: &Option<Arc<Claims>>, for_: Use) -> Guard {
        let v = Values { user: format!("{}@{}", a.who.0, a.who.1), role: crate::acl::role_list(&a.active), claims: claims.as_deref() };
        let rules = |cmd: Cmd, check: bool| -> Pred {
            let (mut lets_in, mut must) = (Vec::new(), Vec::new());
            for p in sec.policies.iter().filter(|p| (p.cmd == Cmd::All || p.cmd == cmd) && (p.to.is_empty() || p.to.iter().any(|r| a.names.contains(r)))) {
                let rule = if check { p.check.as_ref().or(p.using.as_ref()) } else { p.using.as_ref() };
                let mut why = None;
                let mut pred = match rule.and_then(|r| r.expr.as_ref()) {
                    Some(e) => Binder { t: of, sources: one_source(of), v: &v, why: &mut why }.rule(e, false),
                    None => Pred::Never,
                };
                if why.is_some() {
                    pred = Pred::Never; // (no longer an expression for this table)
                }
                if p.restrictive { must.push(pred) } else { lets_in.push(pred) }
            }
            must.push(any_of(lets_in));
            all_of(must)
        };
        let pred = match for_ {
            Use::Read => rules(Cmd::Select, false),
            Use::Update => all_of(vec![rules(Cmd::Select, false), rules(Cmd::Update, false)]),
            Use::Delete => all_of(vec![rules(Cmd::Select, false), rules(Cmd::Delete, false)]),
            Use::Inserted => rules(Cmd::Insert, true),
            Use::Updated => rules(Cmd::Update, true),
        };
        let id = BASE + NEXT.fetch_add(1, Ordering::Relaxed) % (END - BASE);
        let table = Arc::new(TableDef { id, ..(**of).clone() });
        let sources = one_source(&table);
        let (mut cols, mut plan) = (Vec::new(), Vec::new());
        pred.cols(&mut cols, &sources);
        cols.sort_unstable();
        cols.dedup();
        let modes = modes_for(&sources);
        let mut way = None;
        if !matches!(for_, Use::Inserted | Use::Updated) {
            pred.plan(of, &mut plan);
            // (A TIMESTAMP is stored in UTC, the planner works in the
            // session's time.)
            plan.retain(|e| {
                let mut stamp = false;
                walk(e, &mut |x| if let Expr::Col(_, n) = x { stamp |= of.column(n).is_some_and(|c| of.columns[c].stamp) });
                !stamp
            });
            way = plan_for(&sources[0], 0, &plan, &sources, &vec![None], &mut Ctx { modes: modes.clone(), ..Ctx::default() });
        }
        let whole = whole_ranges(of, &pred);
        Guard { of: of.clone(), table, pred, cols, modes, plan, way, whole, for_, claims: claims.clone() }
    }

    /// Does a stored row pass?
    fn passes(&self, row: &[u8]) -> bool {
        match self.pred {
            Pred::Always => return true,
            Pred::Never => return false,
            _ => {}
        }
        let mut few = [None; 8];
        let mut many;
        let cells: &mut [Option<Raw>] = if self.cols.len() <= few.len() {
            &mut few[..self.cols.len()]
        } else {
            many = vec![None; self.cols.len()];
            &mut many
        };
        let mut i = 0;
        let read = row_cells(row, &mut |c, v| {
            while i < self.cols.len() && self.cols[i] < c {
                i += 1;
            }
            if i < self.cols.len() && self.cols[i] == c {
                cells[i] = Some(v);
                i += 1;
            }
            Ok(i < self.cols.len())
        });
        read.is_ok() && self.pred.holds(&|c| self.cols.binary_search(&c).ok().and_then(|i| cells[i]), self)
    }

    /// A key of the stand-in as one of the real table. (A range may end where
    /// the next table begins.)
    fn real(&self, k: &[u8]) -> Vec<u8> {
        moved(k, self.table.id, self.of.id)
    }
    fn shown(&self, k: &[u8]) -> Vec<u8> {
        moved(k, self.of.id, self.table.id)
    }

    fn is_whole(&self, k: &[u8]) -> bool {
        self.whole.iter().any(|(a, b)| &a[..] <= k && k < &b[..])
    }
}

fn moved(k: &[u8], from: u32, to: u32) -> Vec<u8> {
    let mut o = k.to_vec();
    if let Some(id) = o.first_chunk_mut::<4>() {
        let up = u32::from_be_bytes(*id).wrapping_sub(from);
        *id = to.wrapping_add(up).to_be_bytes();
    }
    o
}

/// Where a policy is one `column = value` whose key is as exact as it is:
/// the entries under that key, in each index that begins with the column.
fn whole_ranges(t: &TableDef, pred: &Pred) -> Vec<(Vec<u8>, Vec<u8>)> {
    let (col, v) = match pred {
        Pred::Test(Test { col, op: TestOp::Cmp([false, true, false], v), .. }) if matches!(t.columns[*col].kind, Kind::Int { .. }) => match v.clone().coerce(&t.columns[*col].kind) {
            Ok(c) if compare(&c, v) == Some(std::cmp::Ordering::Equal) => (*col, c),
            _ => return Vec::new(),
        },
        Pred::Same { col, bytes, not: false } if matches!(t.columns[*col].kind, Kind::Text { mode: TextMode::Exact { pad: false }, .. }) => match String::from_utf8(bytes.clone()) {
            Ok(s) => (*col, Value::Text(s)),
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let parts = std::iter::once((0, t.pk.first())).chain(t.indexes.iter().filter(|ix| !ix.fulltext).map(|ix| (ix.id, ix.parts.first())));
    parts
        .filter_map(|(ix, p)| p.filter(|p| p.col == col && p.prefix.is_none()).map(|p| (ix, p.desc)))
        .map(|(ix, desc)| {
            let mut k = prefix(t.id, ix);
            key_encode(&mut k, &v, &t.columns[col].kind, None, desc);
            let end = prefix_end(&k);
            (k, end)
        })
        .collect()
}

// ---------- a statement ----------

/// Whose policies a statement is under, and the tables it looked up.
pub struct Rows {
    access: Arc<Access>,
    /// Of the catalog the statement reads, which may be older.
    then: Arc<crate::acl::Acl>,
    claims: Option<Arc<Claims>>,
    used: Mutex<Vec<Arc<Guard>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The row security of `t` that `a` is held to: as it is now; of a table
/// that is known by another name now, or gone, as it was `then`.
fn held_to<'a>(a: &'a Access, then: &'a crate::acl::Acl, t: &TableDef) -> Option<&'a Security> {
    if a.bypass || t.temporary {
        return None;
    }
    let sec = a.security.get(&t.name).or_else(|| then.security.get(&t.name))?;
    (sec.enabled && (sec.forced || !a.admin)).then_some(&**sec)
}

impl Rows {
    /// The table that stands for `t`; None if it has no policies for this one.
    fn guard(&self, t: &Arc<TableDef>, for_: Use) -> Result<Option<Arc<Guard>>, String> {
        let Some(sec) = held_to(&self.access, &self.then, t) else { return Ok(None) };
        if self.access.needs_token && self.claims.is_none() {
            return Err(format!("Access denied; table '{}' has row security, and this account must send a token with its statements: /*+ NADB_TOKEN('...') */ or SET LOCAL nadb.token", short(&t.name)));
        }
        let mut used = lock(&self.used);
        if let Some(g) = used.iter().find(|g| g.for_ == for_ && Arc::ptr_eq(&g.of, t)) {
            return Ok(Some(g.clone()));
        }
        let mut made = lock(&self.access.made.0);
        let kept = made.iter().find(|g| g.for_ == for_ && Arc::ptr_eq(&g.of, t) && same_claims(&g.claims, &self.claims)).cloned();
        let fits = |g: &Guard| used.iter().all(|u| u.table.id != g.table.id);
        let g = match kept.filter(|g| fits(g)) {
            Some(g) => g,
            None => {
                let mut g = Guard::new(t, sec, &self.access, &self.claims, for_);
                while !fits(&g) {
                    g = Guard::new(t, sec, &self.access, &self.claims, for_);
                }
                let g = Arc::new(g);
                if made.len() >= KEPT {
                    made.clear();
                }
                made.push(g.clone());
                g
            }
        };
        used.push(g.clone());
        Ok(Some(g))
    }

    fn by_id(&self, id: u32) -> Option<Arc<Guard>> {
        lock(&self.used).iter().find(|g| g.table.id == id).cloned()
    }

    /// The real table a stand-in's id is for (zone.rs).
    pub(crate) fn real(&self, id: u32) -> Option<Arc<TableDef>> {
        if (BASE..END).contains(&id) { self.by_id(id).map(|g| g.of.clone()) } else { None }
    }
}

fn short(full: &str) -> &str {
    full.split_once('.').map_or(full, |x| x.1)
}

fn arranged(cat: &Catalog, s: &Session) -> Option<Catalog> {
    let a = s.access.as_ref().filter(|a| cat.rows.is_none() && !a.bypass && !(a.security.is_empty() && cat.acl.security.is_empty()))?;
    Some(Catalog { rows: Some(Arc::new(Rows { access: a.clone(), then: cat.acl.clone(), claims: s.claims.clone(), used: Mutex::default() })), ..cat.clone() })
}

/// Run a statement under the policies of its session.
pub(crate) fn enter<T>(cat: &Catalog, rd: &dyn Reader, s: &Session, f: impl FnOnce(&Catalog, &dyn Reader) -> T) -> T {
    match arranged(cat, s) {
        None => f(cat, rd),
        Some(cat) => {
            let rows = cat.rows.clone().unwrap();
            f(&cat, &Guarded { rd, rows: &rows, held: std::default::Default::default() })
        }
    }
}

/// The catalog for a look at how a statement would run, which reads no rows.
pub(crate) fn planning<'c>(cat: &'c Catalog, s: &Session) -> Cow<'c, Catalog> {
    arranged(cat, s).map_or(Cow::Borrowed(cat), Cow::Owned)
}

pub(crate) fn held(t: &TableDef, cat: &Catalog, s: &Session) -> bool {
    cat.rows.is_none() && s.access.as_ref().is_some_and(|a| held_to(a, &cat.acl, t).is_some())
}

fn forgotten(t: &TableDef) -> String {
    format!("Access denied; table '{}' has row security, which was not arranged for here", short(&t.name))
}

/// Give a source of a statement the rows it may have for `for_`.
pub(crate) fn narrow(src: &mut Source, for_: Use, cat: &Catalog, s: &Session) -> Result<(), String> {
    let t = whole(cat, &src.def);
    if held(&t, cat, s) {
        return Err(forgotten(&t));
    }
    let Some(rows) = &cat.rows else { return Ok(()) };
    if let Some(g) = rows.guard(&t, for_)? {
        src.def = crate::zone::with_seconds(g.table.clone());
        src.policy = Some(g.plan.iter().map(|e| map_cols(e, &mut |_, n| Some(Expr::Col(Some(src.binding.clone()), n.to_string())))).collect());
    }
    Ok(())
}

/// The real table, for writes, behind one a statement read.
pub(crate) fn whole(cat: &Catalog, t: &Arc<TableDef>) -> Arc<TableDef> {
    cat.rows.as_ref().and_then(|r| r.real(t.id)).unwrap_or_else(|| t.clone())
}

/// `t`'s policies for the rows a statement writes, or for rows of it that a
/// write came upon by a key: asked of each by `Gate::passes`.
pub(crate) struct Gate(Option<Arc<Guard>>);

impl Gate {
    pub(crate) fn new(t: &Arc<TableDef>, for_: Use, cat: &Catalog, s: &Session) -> Result<Gate, String> {
        if held(t, cat, s) {
            return Err(forgotten(t));
        }
        cat.rows.as_ref().map_or(Ok(None), |r| r.guard(t, for_)).map(Gate)
    }

    /// `vals` as the statement has them, in the session's time.
    fn passes(&self, vals: &[Value]) -> bool {
        self.0.as_ref().is_none_or(|g| {
            let mut row = row_encode(vals);
            if crate::zone::offset() != 0 {
                crate::zone::shift_row(&g.of, &mut row, -crate::zone::offset());
            }
            g.passes(&row)
        })
    }

    /// May this row be written?
    pub(crate) fn new_row(&self, vals: &[Value]) -> Result<(), String> {
        if self.passes(vals) { Ok(()) } else { Err(format!("new row violates row policy for table '{}'", short(&self.0.as_ref().unwrap().of.name))) }
    }

    /// May the row that is there be changed?
    pub(crate) fn old_row(&self, vals: &[Value]) -> Result<(), String> {
        if self.passes(vals) { Ok(()) } else { Err(format!("a row with this key is there, and a row policy for table '{}' keeps it from being changed", short(&self.0.as_ref().unwrap().of.name))) }
    }

    /// Lets everything pass.
    pub(crate) fn open() -> Gate {
        Gate(None)
    }
    pub(crate) fn is_open(&self) -> bool {
        self.0.is_none()
    }
}

/// Is a table under policies for whom this statement runs (what an error
/// about another row of it may say)?
pub(crate) fn hides(cat: &Catalog, t: &TableDef) -> bool {
    cat.rows.as_ref().is_some_and(|r| held_to(&r.access, &r.then, t).is_some())
}

// ---------- the reader ----------

/// Answers the ids of tables under policies with their allowed rows; the rest
/// goes through.
struct Guarded<'a> {
    rd: &'a dyn Reader,
    rows: &'a Rows,
    /// Rows looked at for the index entries last given out: they are asked
    /// for next.
    held: std::cell::RefCell<(usize, HashMap<Vec<u8>, Vec<u8>>)>,
}

/// Bytes of rows kept so.
const HELD: usize = 4 << 20;

fn is_row(k: &[u8]) -> bool {
    k.get(4..6) == Some(&[0, 0])
}

impl Guarded<'_> {
    /// None: another table. Some(None): one nobody looked up: no rows.
    fn of(&self, k: &[u8]) -> Option<Option<Arc<Guard>>> {
        let id = u32::from_be_bytes(*k.first_chunk::<4>()?);
        (BASE..END).contains(&id).then(|| self.rows.by_id(id))
    }

    /// Does an entry of the real table (a row, or of an index) pass?
    fn admits(&self, g: &Guard, k: &[u8], v: &[u8], keep: bool) -> bool {
        match g.pred {
            Pred::Always => return true,
            Pred::Never => return false,
            _ => {}
        }
        if is_row(k) {
            return g.passes(v);
        }
        if g.is_whole(k) {
            return true;
        }
        let ix = k.get(4..6).map(|b| u16::from_be_bytes([b[0], b[1]]));
        let Some(pk) = g.of.indexes.iter().find(|x| Some(x.id) == ix).and_then(|ix| pk_of_entry(&g.of, ix, k, v)) else { return false };
        let rk = row_key(&g.of, &pk);
        let Some(row) = self.rd.get(&rk) else { return false };
        let ok = g.passes(&row);
        // (Only looked at: it is read again if the statement comes to it.)
        if self.rd.takes() {
            self.rd.refused(&rk);
        } else if ok && keep {
            let mut held = self.held.borrow_mut();
            held.0 += row.len();
            if held.0 <= HELD {
                held.1.insert(rk, row);
            }
        }
        ok
    }

    /// Allowed entries, at most `limit`: as many as there are, unless `part`
    /// (then at least one if there is one); and may there be more?
    fn page(&self, g: &Guard, start: &[u8], end: &[u8], limit: usize, back: bool, part: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        *self.held.borrow_mut() = std::default::Default::default();
        let mut out = Vec::new();
        if matches!(g.pred, Pred::Never) || limit == 0 {
            return (out, false);
        }
        let (mut from, mut to) = (g.real(start), g.real(end));
        let mut want = limit;
        loop {
            let (page, more) = self.rd.scan_page(&from, &to, want, back);
            let last = page.last().map(|x| x.0.clone());
            for (k, v) in page {
                if out.len() == limit {
                    return (out, true);
                }
                if self.admits(g, &k, &v, true) {
                    out.push((g.shown(&k), v));
                } else if is_row(&k) {
                    self.rd.refused(&k);
                }
            }
            let Some(last) = last.filter(|_| more) else { return (out, false) };
            if out.len() == limit || part && !out.is_empty() {
                return (out, true);
            }
            if back {
                to = last;
            } else {
                from = last;
                from.push(0);
            }
            want = want.saturating_mul(4).clamp(16, PAGE.max(limit));
        }
    }

    /// Visit the allowed rows (not index entries) where they lie.
    fn rows_where(&self, g: &Guard, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if matches!(g.pred, Pred::Never) {
            return;
        }
        let id = g.table.id.to_be_bytes();
        let mut k2 = Vec::new();
        self.rd.visit_where(&g.real(start), &g.real(end), &|v| g.passes(v) && keep(v), &mut |k, v| {
            k2.clear();
            k2.extend_from_slice(&id);
            k2.extend_from_slice(&k[4..]);
            f(&k2, v)
        })
    }
}

impl Reader for Guarded<'_> {
    fn index_only(&self, table: u32) -> bool {
        self.of(&table.to_be_bytes()).is_none() && self.rd.index_only(table)
    }
    fn recorded(&self) -> bool {
        self.rd.recorded()
    }
    fn refused(&self, k: &[u8]) {
        match self.of(k) {
            None => self.rd.refused(k),
            Some(g) => {
                if let Some(g) = g {
                    self.rd.refused(&g.real(k))
                }
            }
        }
    }
    fn takes(&self) -> bool {
        self.rd.takes()
    }
    /// (Under a policy: whole rows, it may ask for any column.)
    fn narrow<'b>(&'b self, table: u32, need: &[bool]) -> Option<Box<dyn Reader + 'b>> {
        if self.of(&table.to_be_bytes()).is_some() { None } else { self.rd.narrow(table, need) }
    }
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        let Some(g) = self.of(k) else { return self.rd.get(k) };
        let g = g?;
        let k = g.real(k);
        if let Some(row) = self.held.borrow_mut().1.remove(&k) {
            return Some(row);
        }
        let v = self.rd.get(&k)?;
        if !self.admits(&g, &k, &v, false) {
            self.rd.refused(&k);
            return None;
        }
        Some(v)
    }
    fn get_many(&self, keys: &[&[u8]], most: usize) -> Option<Vec<Option<Vec<u8>>>> {
        // (Of a table under policies: one by one, by `get`.)
        if keys.iter().any(|k| self.of(k).is_some()) { None } else { self.rd.get_many(keys, most) }
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        let Some(g) = keys.first().and_then(|k| self.of(k)) else {
            return if keys.iter().any(|k| self.of(k).is_some()) { None } else { self.rd.get_sorted(keys) };
        };
        // Rows of one table: their order is the same under its real id.
        let g = g?;
        let id = g.table.id.to_be_bytes();
        if !keys.iter().all(|k| k.starts_with(&id) && is_row(k)) {
            return None;
        }
        let real: Vec<Vec<u8>> = keys.iter().map(|k| g.real(k)).collect();
        let mut found = self.rd.get_sorted(&real.iter().map(|k| &k[..]).collect::<Vec<_>>())?;
        for v in found.iter_mut().flatten() {
            if v.as_ref().is_some_and(|v| !g.passes(v)) {
                *v = None;
            }
        }
        Some(found)
    }
    fn about(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        // (Of a table under policies it would tell of rows not to be seen.)
        if self.of(start).is_some() { None } else { self.rd.about(start, end) }
    }
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        if self.of(start).is_some() { None } else { self.rd.rough(start, end) }
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        if self.of(start).is_some() { None } else { self.rd.inside(start, end) }
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        match self.of(start) {
            None => self.rd.scan(start, end, limit),
            Some(None) => Vec::new(),
            Some(Some(g)) => self.page(&g, start, end, limit, false, false).0,
        }
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        match self.of(start) {
            None => self.rd.scan_rev(start, end, limit),
            Some(None) => Vec::new(),
            Some(Some(g)) => self.page(&g, start, end, limit, true, false).0,
        }
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        match self.of(start) {
            None => self.rd.scan_page(start, end, limit, back),
            Some(None) => (Vec::new(), false),
            Some(Some(g)) => self.page(&g, start, end, limit, back, true),
        }
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        match self.of(start) {
            None => self.rd.visit(start, end, f),
            Some(None) => {}
            Some(Some(g)) if is_row(start) => self.rows_where(&g, start, end, &|_| true, f),
            Some(Some(_)) => visit_by_scan(self, start, end, f),
        }
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        match self.of(start) {
            None => self.rd.visit_where(start, end, keep, f),
            Some(None) => {}
            Some(Some(g)) if is_row(start) => self.rows_where(&g, start, end, keep, f),
            Some(Some(_)) => visit_by_scan(self, start, end, &mut |k, v| !keep(v) || f(k, v)),
        }
    }
    fn parallel(&self, start: &[u8], end: &[u8], work: &ParWork) -> bool {
        let g = match self.of(start) {
            None => return self.rd.parallel(start, end, work),
            Some(Some(g)) if is_row(start) && !matches!(g.pred, Pred::Never) => g,
            _ => return false,
        };
        let id = g.table.id.to_be_bytes();
        self.rd.parallel(&g.real(start), &g.real(end), &|rows| {
            let mut k2 = Vec::new();
            work(&mut |f| {
                rows(&mut |n, k, v| {
                    if !g.passes(v) {
                        return true;
                    }
                    k2.clear();
                    k2.extend_from_slice(&id);
                    k2.extend_from_slice(&k[4..]);
                    f(n, &k2, v)
                })
            })
        })
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        let g = match self.of(start) {
            None => return self.rd.count(start, end),
            Some(None) => return 0,
            Some(Some(g)) => g,
        };
        // Every row has one entry in each index: any way counts them all.
        let all = start.len() == 6 && end == prefix_end(start) || start == prefix(g.table.id, 0) && end == prefix(g.table.id, 1);
        if !all {
            return count_by_scan(self, start, end);
        }
        match (&g.pred, &g.way) {
            (Pred::Never, _) => 0,
            (Pred::Always, _) => self.rd.count(&g.real(start), &g.real(end)),
            (_, Some(p)) => merge_ranges(&p.ranges)
                .iter()
                .map(|(a, b)| {
                    let (x, y) = (g.real(a), g.real(b));
                    if g.whole.iter().any(|(s, e)| *s <= x && y <= *e) { self.rd.count(&x, &y) } else { count_by_scan(self, a, b) }
                })
                .sum(),
            _ => {
                let n = AtomicUsize::new(0);
                let (from, to) = (prefix(g.of.id, 0), prefix(g.of.id, 1));
                let done = self.rd.parallel(&from, &to, &|rows| {
                    let mut mine = 0;
                    rows(&mut |_, _, v| {
                        mine += usize::from(g.passes(v));
                        true
                    });
                    n.fetch_add(mine, Ordering::Relaxed);
                });
                if !done {
                    let mut mine = 0;
                    self.rd.visit(&from, &to, &mut |_, v| {
                        mine += usize::from(g.passes(v));
                        true
                    });
                    return mine;
                }
                n.into_inner()
            }
        }
    }
}

// ---------- others who read ----------

/// For a reader of rows that is no SQL statement (GET /api/rows): what the
/// session's account may see of `table` (`db.name`). `f` gets the table's
/// definition, the columns it may read, and a reader that holds only the
/// rows it may read. Column grants, roles, policies and a token's claims
/// count as they do for a SELECT; a view is refused (it takes a query).
pub fn readable<T>(cat: &Catalog, rd: &dyn Reader, s: &Session, table: &str, f: impl FnOnce(&TableDef, &[usize], &dyn Reader) -> T) -> Result<T, crate::access::Denied> {
    let denied = |code, text: String| crate::access::Denied { code, text };
    let (db, tbl) = table.split_once('.').unwrap_or((&s.database, table));
    let full = format!("{}.{}", db, tbl);
    let sees = |c: Option<&str>| s.access.as_ref().is_none_or(|a| c.map_or(a.some_column("SELECT", db, tbl), |c| a.column("SELECT", db, tbl, c)));
    if !sees(None) {
        let who = s.access.as_ref().map(|a| a.who.clone()).unwrap_or_default();
        return Err(denied(1142, format!("SELECT command denied to user '{}'@'{}' for table '{}'", who.0, who.1, tbl)));
    }
    let Some(t) = cat.get(&full).cloned() else { return Err(denied(1146, format!("table {} does not exist", full))) };
    let cols: Vec<usize> = (0..t.shown().len()).filter(|&i| sees(Some(&t.columns[i].name))).collect();
    enter(cat, rd, s, |cat, rd| {
        let mut src = one_source(&t).list.remove(0);
        narrow(&mut src, Use::Read, cat, s).map_err(|e| denied(1227, e))?;
        Ok(f(&src.def, &cols, rd))
    })
}

// ---------- the tables they are kept in ----------

/// Do the policies of a table fit its new definition?
pub(crate) fn fits(cat: &Catalog, name: &str, t: &Arc<TableDef>) -> Result<(), String> {
    for p in cat.acl.security.get(name).iter().flat_map(|s| &s.policies) {
        for r in p.using.iter().chain(&p.check) {
            validate(&r.text, t).map_err(|e| format!("policy '{}' of table '{}' uses what this changes ({}): drop or alter the policy first", p.name, short(name), e))?;
        }
    }
    Ok(())
}

/// A table made in the place of `full` has none of its policies: whoever has
/// a grant would read every row of it, and nobody was asked.
pub(crate) fn refuse_to_open(cat: &Catalog, full: &str) -> Result<(), String> {
    match cat.acl.security.get(full) {
        Some(x) if x.enabled || !x.policies.is_empty() => Err(format!("table {} has row security, and a new one in its place would be open to every account with a grant. DROP it yourself first, or take the row security off it (DROP POLICY, ALTER TABLE ... DISABLE ROW SECURITY)", full)),
        _ => Ok(()),
    }
}

/// After a statement that changes tables: a policy goes with its table when
/// that is renamed or dropped, and names no column that is gone.
pub(crate) fn follow(st: &Stmt, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch) -> Result<(), String> {
    let sec = &cat.acl.security;
    if sec.is_empty() || !st.is_ddl() || st.of_temporary() {
        return Ok(());
    }
    let mut now: BTreeMap<String, Option<String>> = sec.keys().map(|n| (n.clone(), Some(n.clone()))).collect();
    let mut rename = |from: &str, to: &str| {
        let (from, to) = (crate::exec::qualify(s, from), crate::exec::qualify(s, to));
        now.values_mut().filter(|n| n.as_deref() == Some(&from)).for_each(|n| *n = Some(to.clone()));
    };
    match st {
        Stmt::RenameTable(pairs) => pairs.iter().for_each(|(a, b)| rename(a, b)),
        Stmt::AlterTable(a) => a.actions.iter().for_each(|x| if let AlterAction::RenameTable(to) = x { rename(&a.name, to) }),
        _ => {}
    }
    let gone = |n: &str| matches!(batch.changes.get(&catalog_table_key(n)), Some(None));
    now.iter_mut().filter(|(was, n)| n.as_ref() == Some(*was) && gone(was)).for_each(|(_, n)| *n = None);
    // (An ALTER that copies in pieces says at its start what it will make.)
    let begun = crate::alter::begins(batch);
    for n in sec.keys() {
        let text = match (batch.changes.get(&catalog_table_key(n)), &begun) {
            (Some(Some(v)), _) if v.len() > 4 => crate::alter::unworded(&String::from_utf8_lossy(&v[4..])).0.to_string(),
            (_, Some((name, sql))) if name == n => sql.clone(),
            _ => continue,
        };
        let Some(Stmt::CreateTable(ct)) = crate::parse_script(&text).ok().and_then(|p| p.into_iter().next()).map(|p| p.stmt) else { continue };
        fits(cat, n, &Arc::new(TableDef::new(&ct, 0, n)?))?;
    }
    now.retain(|was, n| n.as_ref() != Some(was));
    if now.is_empty() {
        return Ok(());
    }
    let me = Session { database: crate::acl::SYSTEM_DB.into(), ..Session::default() };
    let at = |n: &str| {
        let (d, t) = n.split_once('.').unwrap_or(("", n));
        (literal_text(&Value::Text(d.into())), literal_text(&Value::Text(t.into())))
    };
    let mut run = |sql: String, batch: &mut Batch| -> Result<(), String> {
        let st = crate::parse_script(&sql).map_err(|e| e.to_string())?.remove(0).stmt;
        if let Stmt::Insert(i) = &st {
            return crate::exec::insert_rows(i, &i.rows, cat, rd, ctx, &me, batch).map(drop);
        }
        let (b, _) = crate::exec::execute(&st, &sql, cat, rd, ctx, &me)?;
        batch.changes.extend(b.changes);
        Ok(())
    };
    for was in now.keys() {
        let (d, t) = at(was);
        for table in [crate::acl::ROW_SECURITY, crate::acl::ROW_POLICIES] {
            if cat.get(&format!("{}.{}", crate::acl::SYSTEM_DB, table)).is_some() {
                run(format!("DELETE FROM {} WHERE db = {} AND tbl = {}", table, d, t), batch)?;
            }
        }
    }
    for (was, n) in now.iter().filter_map(|(w, n)| Some((w, n.as_ref()?))) {
        let (d, t) = at(n);
        for sql in sec[was].rows(&d, &t) {
            run(sql, batch)?;
        }
    }
    Ok(())
}

impl Security {
    /// The statements that write it for a table (its names as literals).
    pub fn rows(&self, db: &str, tbl: &str) -> Vec<String> {
        let mut out = vec![format!("INSERT INTO {} (db, tbl, enabled, forced) VALUES ({}, {}, {}, {})", crate::acl::ROW_SECURITY, db, tbl, u8::from(self.enabled), u8::from(self.forced))];
        out.extend(self.policies.iter().map(|p| p.row(db, tbl)));
        out
    }
}

impl Policy {
    pub fn row(&self, db: &str, tbl: &str) -> String {
        let lit = |s: &str| literal_text(&Value::Text(s.into()));
        let text = |r: &Option<Rule>| lit(r.as_ref().map_or("", |r| &r.text));
        let to = if self.to.is_empty() { String::new() } else { crate::acl::role_list(&self.to) };
        format!(
            "INSERT INTO {} (db, tbl, name, cmd, restrictive, roles, using_sql, check_sql) VALUES ({}, {}, {}, '{}', {}, {}, {}, {})",
            crate::acl::ROW_POLICIES, db, tbl, lit(&self.name), self.cmd.name(), u8::from(self.restrictive), lit(&to), text(&self.using), text(&self.check)
        )
    }
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
