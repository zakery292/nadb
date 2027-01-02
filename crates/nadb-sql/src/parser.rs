//! Parser for the MySQL dialect found in dumps, plus the expression grammar
//! that queries will reuse. Unknown statements are skipped, not errors, so a
//! whole dump can be read; `Stmt::Other` says what was skipped.

use crate::ast::*;
use crate::fullname;
use crate::lexer::{tokenize, Tok, Token};

pub mod infile;
#[path = "rows.rs"]
pub(crate) mod rows;
#[path = "procedure.rs"]
pub mod procedure;
#[path = "event.rs"]
pub mod event;
#[path = "trigger.rs"]
pub mod trigger;
#[path = "jsoncolumns.rs"]
mod jsoncolumns;

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub pos: usize,
    pub msg: String,
}

/// The place of an error that is not one of the syntax.
const NOWHERE: usize = usize::MAX;

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.pos == NOWHERE {
            return f.write_str(&self.msg);
        }
        write!(f, "at byte {}: {}", self.pos, self.msg)
    }
}

/// One statement plus where it sat in the source.
#[derive(Debug, Clone)]
pub struct Parsed {
    pub stmt: Stmt,
    pub start: usize,
    pub end: usize,
}

pub struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    p: usize,
    /// A window function was read (its windows are named at the end).
    fulltext: usize,
    windows: bool,
    /// Brackets, subqueries and prefix operators open around this point.
    depth: usize,
    /// Height of the tallest expression finished since the enclosing one
    /// began measuring (see `measured`).
    height: usize,
    /// A RIGHT JOIN was turned round in the FROM being read: `SELECT *`
    /// keeps the order its tables were written in.
    swapped: bool,
    /// How the tables of the last table factor read were joined, as written.
    joined: Joined,
    /// Rows, `(a, b)` and `(SELECT a, b)`, that no comparison has taken yet.
    rows: isize,
    /// The last union member read is a VALUES statement.
    values: bool,
    /// The default database, when it is known.
    db: Option<String>,
    /// What fullname.rs has to see: a name of three parts was read; a table
    /// of another database, or a derived one.
    three: bool,
    told_db: bool,
    /// An expression of a table's own is read: its columns are the table's,
    /// whatever stands before them (as MySQL).
    own: bool,
    /// Subqueries whose rows were given places so far (rows.rs).
    places: u64,
    /// The WITH names in scope, innermost last.
    ctes: Vec<Cte>,
    /// How many queries around what is read see the rows around them.
    asked: usize,
    /// Where the statement began, and whether it says SQL_CALC_FOUND_ROWS.
    begin: usize,
    calc: bool,
    /// LAST_INSERT_ID(n) was read.
    said_id: bool,
    /// Where the parameters stand (`parse_marked`), in order.
    params: &'a [usize],
    /// Where user variables stand that a front end puts values for, in
    /// order, and the names of the select items that this or a parameter
    /// changes: where each ends.
    variables: &'a [usize],
    titles: Vec<(usize, String)>,
    /// The SELECT of a trigger's body is read, and may say INTO: what follows it.
    into: Option<Vec<String>>,
}

/// What MySQL leaves out at the front of a column's name.
fn unseen(c: char) -> bool {
    c == ' ' || c.is_ascii_control()
}

/// An interval (`INTERVAL 1 DAY`) where it is read: what follows it says
/// what it is for. The function INTERVAL() has the plain name.
pub(crate) const INTERVAL: &str = "an interval";

/// One `WITH` name: its columns' names, and its query (None while a
/// RECURSIVE one's own query is read; `used` says it named itself).
#[derive(Clone)]
struct Cte {
    /// Unique in the process (see TableRef::shared).
    id: u64,
    name: String,
    cols: Option<Vec<String>>,
    body: Option<Select>,
    used: bool,
    /// `Parser::asked` where it stands.
    asked: usize,
}

/// A number for a WITH query's result, unique in the process.
pub(crate) fn next_cte_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// In its number: the WITH stands before the whole statement, not in a
/// subquery or after LATERAL. No row is around its query, wherever its name is read.
pub(crate) const CTE_CLOSED: u64 = 1 << 63;
/// Also in it, else: how many queries further in than the WITH its name is
/// read. The rows of those are not around its query either (query.rs
/// bind_deeper).
const DEEPER: u32 = 56;
/// Some statement had one of those (so that no other is looked through).
pub(crate) static ANY_DEEPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn deeper_by(id: u64, by: usize) -> u64 {
    if by == 0 || id & CTE_CLOSED != 0 {
        return id;
    }
    ANY_DEEPER.store(true, std::sync::atomic::Ordering::Relaxed);
    id | (by.min(127) as u64) << DEEPER
}

pub(crate) fn cte_depth(id: u64) -> usize {
    (id >> DEEPER) as usize & 127
}

/// The number alone, the same wherever the name is read.
pub(crate) fn cte_id(id: u64) -> u64 {
    id & !(CTE_CLOSED | 127 << DEEPER)
}

/// What a recursive WITH query names itself as, inside: a held table.
pub const CTE_SELF: &str = "\u{1}cte:";

/// Nesting a statement may have, and how tall an expression's tree may get
/// (`1+1+1+...` grows one level per operator without nesting). Everything
/// that walks a statement recurses along these, on a thread's stack: one
/// 80 KB list of ORs used to end the process. Threads are given stacks that
/// hold this much (main.rs).
const MAX_DEPTH: usize = 200;
/// With a number n after it, stands for "the one of the n tables before this
/// one that has the column" in the condition USING becomes: the join's left
/// side, which a comma or a bracket ends. No identifier can be this.
pub const USING_LEFT: &str = "\0using";
const MAX_HEIGHT: usize = 2000;
/// A NATURAL JOIN's condition: (tables before, tables here) it joins.
pub const NATURAL: &str = "natural join";

/// A union read as a derived table, with its own ORDER BY and LIMIT.
fn over_union(head: Select, order_by: Vec<(Expr, bool)>, limit: Option<u64>, offset: u64) -> R<Select> {
    if !head.union.is_empty() {
        let mut of = None;
        order_by.iter().for_each(|(e, _)| crate::query::walk(e, &mut |x| if let Expr::Col(Some(q), _) = x {
            of = of.or(q.rsplit(crate::query::upsert::OF_DB).next());
        }));
        if let Some(t) = of {
            return Err(ParseError { pos: NOWHERE, msg: format!("Table '{}' from one of the SELECTs cannot be used in global ORDER clause", t) });
        }
    }
    // Names in a union's ORDER BY are its result columns.
    let order_by = order_by.into_iter().map(|(e, d)| (crate::query::unqualify(&e), d)).collect();
    let name = "\u{0}union".to_string();
    let from = TableRef { db: None, name: name.clone(), alias: Some(name), sub: Some(Box::new(head)), cols: None, shared: None, lateral: false, hints: Vec::new() };
    Ok(Select { items: vec![SelItem::Wild(None)], from: Some(from), order_by, limit, offset, ..Select::nothing() })
}

/// `parts` joined by an associative operator, as a balanced tree: as many
/// ORs as fit in a statement are a few levels deep. Read left to right it
/// is the list as written, so evaluation order is unchanged.
fn balanced(op: &str, mut parts: Vec<Expr>) -> Expr {
    if parts.len() == 1 {
        return parts.pop().unwrap();
    }
    let right = parts.split_off(parts.len().div_ceil(2));
    Expr::Binary(op.into(), Box::new(balanced(op, parts)), Box::new(balanced(op, right)))
}

type R<T> = Result<T, ParseError>;

impl<'a> Parser<'a> {
    pub fn new(src: &'a str) -> R<Self> {
        let toks = tokenize(src).map_err(|e| ParseError { pos: e.pos, msg: e.msg })?;
        Ok(Parser::of(src, toks))
    }

    /// Of a text whose tokens are at hand (the last is `Tok::End`).
    fn of(src: &'a str, toks: Vec<Token>) -> Self {
        Parser { src, toks, p: 0, fulltext: 0, windows: false, depth: 0, height: 0, swapped: false, joined: Joined::Table(String::new()), rows: 0, places: 0, values: false, db: None, three: false, told_db: false, own: false, ctes: Vec::new(), asked: 0, begin: 0, calc: false, said_id: false, params: &[], variables: &[], titles: Vec::new(), into: None }
    }

    /// Its statements are read for a session whose database is `db` ("": none).
    pub fn in_db(mut self, db: &str) -> Self {
        self.db = Some(db.to_string()).filter(|d| !d.is_empty());
        self
    }

    /// One level further in (an error ends the statement, so only success
    /// comes back out).
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.err(format!("the statement is nested too deeply (more than {} levels)", MAX_DEPTH));
        }
        let r = f(self)?;
        self.depth -= 1;
        Ok(r)
    }

    /// Run `f` and say how tall the expressions it made are.
    fn measured<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<(T, usize)> {
        let outer = std::mem::replace(&mut self.height, 0);
        let r = f(self)?;
        Ok((r, std::mem::replace(&mut self.height, outer)))
    }

    /// An expression `h` levels tall is finished here.
    fn tall(&mut self, h: usize) -> R<()> {
        if h > MAX_HEIGHT {
            return self.err(format!("the statement is nested too deeply (an expression of more than {} operators in a row)", MAX_HEIGHT));
        }
        self.height = self.height.max(h);
        Ok(())
    }

    /// Operands of AND, OR or XOR.
    fn chain(&mut self, op: &str, words: (&str, &'static str), next: fn(&mut Self) -> R<Expr>) -> R<Expr> {
        let (first, mut h) = self.measured(next)?;
        let another = |p: &mut Self| p.eat_kw(words.0) || (!words.1.is_empty() && p.eat_sym(words.1));
        if !another(self) {
            self.tall(h)?;
            return Ok(first);
        }
        let mut parts = vec![first];
        loop {
            let (e, eh) = self.measured(next)?;
            parts.push(e);
            h = h.max(eh);
            if !another(self) { break; }
        }
        self.tall(h + parts.len().next_power_of_two().ilog2() as usize)?;
        Ok(balanced(op, parts))
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.p].tok
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.p + n).min(self.toks.len() - 1)].tok
    }
    fn pos(&self) -> usize {
        self.toks[self.p].start
    }
    fn bump(&mut self) -> Tok {
        let t = self.toks[self.p].tok.clone();
        if self.p < self.toks.len() - 1 {
            self.p += 1;
        }
        t
    }
    fn err<T>(&self, msg: impl Into<String>) -> R<T> {
        let near: String = self.src[self.pos()..].chars().take(40).collect();
        Err(ParseError { pos: self.pos(), msg: format!("{} (near {:?})", msg.into(), near) })
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }
    fn is_kw_at(&self, n: usize, kw: &str) -> bool {
        matches!(self.peek_at(n), Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }
    /// A query starts n tokens on: SELECT, WITH, TABLE t or VALUES ROW(...).
    fn sel_at(&self, n: usize) -> bool {
        self.is_kw_at(n, "SELECT") || self.is_kw_at(n, "WITH") || self.is_kw_at(n, "TABLE") || (self.is_kw_at(n, "VALUES") && self.is_kw_at(n + 1, "ROW"))
    }
    /// A query from token `n` on: one as `sel_at` says, or one whose first
    /// member is in brackets, `(SELECT ...) UNION ...` or `(SELECT ...)
    /// LIMIT 1` (where a bracket alone would be a value, `((SELECT 1))`).
    fn query_at(&self, n: usize) -> bool {
        if self.sel_at(n) {
            return true;
        }
        let mut k = n;
        while matches!(self.peek_at(k), Tok::Sym("(")) {
            k += 1;
        }
        if k == n || !self.sel_at(k) {
            return false;
        }
        let (mut depth, mut i) = (0usize, n);
        loop {
            match self.peek_at(i) {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Tok::End => return false,
                _ => {}
            }
            i += 1;
        }
        ["UNION", "EXCEPT", "INTERSECT", "ORDER", "LIMIT"].iter().any(|w| self.is_kw_at(i + 1, w))
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.p += 1;
            true
        } else {
            false
        }
    }
    fn expect_kw(&mut self, kw: &str) -> R<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            self.err(format!("expected {}", kw))
        }
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Tok::Sym(x) if *x == s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_sym(&mut self, s: &str) -> R<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.err(format!("expected '{}'", s))
        }
    }
    fn ident(&mut self) -> R<String> {
        match self.bump() {
            Tok::Quoted(s) | Tok::Word(s) => Ok(s),
            _ => {
                self.p -= 1;
                self.err("expected a name")
            }
        }
    }
    /// The name of a table, its alias or a database: without what nadb puts
    /// between two of them (`upsert::OF_DB`, fullname.rs).
    fn table(&mut self) -> R<String> {
        if matches!(self.peek(), Tok::Quoted(n) if n.bytes().any(|b| b < 4)) {
            return self.err("a table's name cannot hold the characters 1 to 3");
        }
        self.ident()
    }
    /// `name` or `db`.`name` (kept as "db.name": the statement then
    /// names that database, whatever the session's is).
    fn table_name(&mut self) -> R<String> {
        let dotted_one_name = matches!(self.peek(), Tok::Quoted(n) if n.contains('.'));
        let n = self.table()?;
        if self.eat_sym(".") {
            return Ok(format!("{}.{}", n, self.table()?));
        }
        if dotted_one_name {
            // The dot was inside one pair of quotes, not between database
            // and table. Keep it in the table part of the catalog key.
            return Ok(self.db.as_ref().map_or_else(|| format!("\u{2}{}", n), |db| format!("{}.{}", db, n)));
        }
        Ok(n)
    }

    /// A quoted dot after REFERENCES belongs to the table, even when the
    /// child is created in another database than this session's default.
    fn referenced_table_name(&mut self) -> R<String> {
        if matches!(self.peek(), Tok::Quoted(n) if n.contains('.')) && !matches!(self.peek_at(1), Tok::Sym(".")) {
            return Ok(format!("\u{2}{}", self.table()?));
        }
        self.table_name()
    }
    fn number(&mut self) -> R<u32> {
        match self.bump() {
            Tok::Num(n) => n.parse().or_else(|_| self.err("expected a whole number")),
            _ => {
                self.p -= 1;
                self.err("expected a number")
            }
        }
    }
    fn string(&mut self) -> R<String> {
        match self.bump() {
            Tok::Str(s) => Ok(s),
            _ => {
                self.p -= 1;
                self.err("expected a 'string'")
            }
        }
    }
    fn skip_to_semicolon(&mut self) {
        while !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
            self.bump();
        }
    }

    /// `name`, `db`.`name`, with an optional alias (`AS a` or a bare name).
    fn table_ref(&mut self, alias: bool) -> R<TableRef> {
        let mut db = None;
        let mut name = self.table()?;
        if self.eat_sym(".") {
            db = Some(name);
            name = self.table()?;
        }
        let alias = if !alias {
            None
        } else if self.eat_kw("AS") {
            Some(self.table()?)
        } else {
            match self.peek().clone() {
                Tok::Quoted(_) => Some(self.table()?),
                Tok::Word(a) if !is_clause_word(&a) => {
                    self.bump();
                    Some(a)
                }
                _ => None,
            }
        };
        Ok(TableRef { db, name, alias, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() })
    }

    /// A savepoint's name: an identifier of at most 64 characters, as MySQL
    /// (review of e51ef46: 4 MiB names, kept per savepoint, OOM'd a leader).
    fn savepoint_name(&mut self) -> R<String> {
        let n = self.ident()?;
        if n.chars().count() > 64 {
            let short: String = n.chars().take(64).collect();
            return self.err(format!("Identifier name '{}' is too long", short));
        }
        Ok(n)
    }

    /// Does the bracket here hold a query, `(SELECT ...)` or `((SELECT ...)
    /// UNION ...)`, not joins that begin with one, `((SELECT ...) x JOIN ...)`?
    fn query_in_brackets(&self) -> bool {
        if !matches!(self.peek_at(1), Tok::Sym("(")) || !self.sel_at(2) {
            return self.sel_at(1);
        }
        let (mut n, mut depth) = (1, 0);
        loop {
            match self.peek_at(n) {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth -= 1,
                Tok::End => return true,
                _ => {}
            }
            n += 1;
            if depth == 0 {
                return !matches!(self.peek_at(n), Tok::Quoted(_)) && !matches!(self.peek_at(n), Tok::Word(w) if !is_clause_word(w));
            }
        }
    }

    /// What stands where a table may: a table, or joins in brackets.
    fn table_factor(&mut self) -> R<Vec<Join>> {
        // ODBC's {OJ a LEFT JOIN b ON ...}.
        if self.eat_sym("{") {
            self.ident()?;
            let tables = self.nested(Self::table_list)?;
            self.expect_sym("}")?;
            return Ok(tables);
        }
        let sub = self.query_in_brackets();
        if !matches!(self.peek(), Tok::Sym("(")) || sub {
            let table = self.from_ref()?;
            let name = table.alias.as_ref().unwrap_or(&table.name);
            let derived = table.sub.is_some() || table.db.as_deref() == Some(crate::query::DERIVED_DB);
            let of = if derived { Some("") } else { table.db.as_deref() };
            self.told_db |= of.is_some();
            self.joined = Joined::Table(of.map_or(name.clone(), |d| fullname::beside(name, d)));
            return Ok(vec![Join { kind: JoinKind::Inner, table, on: None, groups: Vec::new() }]);
        }
        self.bump();
        let tables = self.nested(Self::table_list)?;
        self.expect_sym(")")?;
        // (table_list left in `joined` how they were.)
        Ok(tables)
    }

    /// The tables of a FROM with their joins, in written order (the first
    /// one's kind means nothing).
    fn table_list(&mut self) -> R<Vec<Join>> {
        let mut out = self.table_factor()?;
        // How the tables before the last comma, and those after it, are joined.
        let (mut before, mut shape): (Option<Joined>, Joined) = (None, self.joined.clone());
        let mut left = 0; // where the left side of the next join starts
        loop {
            let natural = self.eat_kw("NATURAL");
            let kind = if !natural && self.eat_sym(",") {
                left = out.len();
                out.extend(self.table_factor()?);
                let done = std::mem::replace(&mut shape, self.joined.clone());
                before = Some(match before {
                    Some(b) => Joined::pair(b, done, Shared::Nothing, false),
                    None => done,
                });
                continue;
            } else if self.eat_kw("LEFT") {
                self.eat_kw("OUTER");
                self.expect_kw("JOIN")?;
                JoinKind::Left
            } else if self.eat_kw("RIGHT") {
                // a RIGHT JOIN b ON c = b LEFT JOIN a ON c, where a is all
                // that stands left of it (joins bind to the left).
                self.eat_kw("OUTER");
                self.expect_kw("JOIN")?;
                let mut r = self.table_factor()?;
                let mut g: Vec<Join> = out.drain(left..).collect();
                let right = self.joined.clone();
                let (Some(on), shared) = self.join_on(natural, r.len(), g.len())? else { return self.err("RIGHT JOIN needs ON or USING") };
                shape = Joined::pair(shape, right, shared, true);
                r[0].kind = g[0].kind;
                if g.len() == 1 {
                    (g[0].kind, g[0].on) = (JoinKind::Left, Some(on));
                } else {
                    let len = g.len();
                    g[0].groups.insert(0, JoinGroup { len, left: true, on: Some(on) });
                }
                out.extend(r);
                out.extend(g);
                self.swapped = true;
                continue;
            } else if self.eat_kw("INNER") || (!natural && self.eat_kw("CROSS")) {
                self.expect_kw("JOIN")?;
                JoinKind::Inner
            } else if self.eat_kw("JOIN") || (!natural && self.eat_kw("STRAIGHT_JOIN")) {
                JoinKind::Inner
            } else if natural {
                return self.err("expected JOIN after NATURAL");
            } else {
                self.joined = match before {
                    Some(b) => Joined::pair(b, shape, Shared::Nothing, false),
                    None => shape,
                };
                return Ok(out);
            };
            let mut right = self.table_factor()?;
            let other = self.joined.clone();
            let (on, shared) = self.join_on(natural, out.len() - left, right.len())?;
            shape = Joined::pair(shape, other, shared, false);
            let len = right.len();
            if len == 1 {
                (right[0].kind, right[0].on) = (kind, on);
            } else {
                right[0].groups.insert(0, JoinGroup { len, left: kind == JoinKind::Left, on });
            }
            out.extend(right);
        }
    }

    /// ON, USING or what NATURAL stands for, between the `before` tables
    /// that come first (once a RIGHT JOIN is turned round) and the `here`
    /// after them. Which of them has a column is known once the tables are:
    /// query.rs shared_columns.
    fn join_on(&mut self, natural: bool, before: usize, here: usize) -> R<(Option<Expr>, Shared)> {
        if natural {
            let n = |n: usize| Expr::Lit(Lit::Num(n.to_string()));
            return Ok((Some(Expr::Func(NATURAL.into(), vec![n(before), n(here)])), Shared::Natural));
        }
        if self.eat_kw("ON") {
            return Ok((Some(self.expr()?), Shared::Nothing));
        }
        if !self.eat_kw("USING") {
            return Ok((None, Shared::Nothing));
        }
        let names = self.name_list()?;
        let col = |side: String, c: &String| Box::new(Expr::Col(Some(side), c.clone()));
        let parts = names.iter().map(|c| Expr::Binary("=".into(), col(format!("{}{}", USING_LEFT, before), c), col(format!("{}+{}", USING_LEFT, here), c))).collect();
        Ok((Some(balanced("and", parts)), Shared::Using(names)))
    }

    /// `USE | FORCE | IGNORE {INDEX | KEY} [FOR ...] (names)`, several times.
    fn index_hints(&mut self) -> R<Vec<IndexHint>> {
        let (mut hints, mut kinds) = (Vec::new(), [false; 2]);
        while ["USE", "FORCE", "IGNORE"].iter().any(|k| self.is_kw(k)) && (self.is_kw_at(1, "INDEX") || self.is_kw_at(1, "KEY")) {
            let kind = if self.is_kw("USE") { IndexHintKind::Use } else if self.is_kw("FORCE") { IndexHintKind::Force } else { IndexHintKind::Ignore };
            kinds[0] |= kind == IndexHintKind::Use;
            kinds[1] |= kind == IndexHintKind::Force;
            self.bump();
            self.bump();
            let scope = if self.eat_kw("FOR") {
                if self.eat_kw("JOIN") { Some(IndexHintScope::Join) }
                else if self.eat_kw("ORDER") { self.expect_kw("BY")?; Some(IndexHintScope::Order) }
                else { self.expect_kw("GROUP")?; self.expect_kw("BY")?; Some(IndexHintScope::Group) }
            } else { None };
            let names = if kind == IndexHintKind::Use && matches!(self.peek(), Tok::Sym("(")) && matches!(self.peek_at(1), Tok::Sym(")")) {
                self.bump();
                self.bump();
                Vec::new()
            } else { self.name_list()? };
            hints.push(IndexHint { kind, scope, names });
        }
        if kinds == [true; 2] {
            return Err(ParseError { pos: NOWHERE, msg: "Incorrect usage of USE INDEX and FORCE INDEX".into() });
        }
        Ok(hints)
    }

    /// A FROM or JOIN source: a table, or a derived table `(SELECT ...) [AS] name`.
    fn from_ref(&mut self) -> R<TableRef> {
        let lateral = self.is_kw("LATERAL") && matches!(self.peek_at(1), Tok::Sym("("));
        if lateral {
            self.bump();
        } else if self.is_kw("LATERAL") {
            return self.err("expected a query in brackets after LATERAL");
        }
        if self.is_kw("JSON_TABLE") && matches!(self.peek_at(1), Tok::Sym("(")) {
            return self.nested(Self::json_table);
        }
        if matches!(self.peek(), Tok::Sym("(")) && self.query_in_brackets() {
            self.bump();
            let sub = if lateral { self.subquery()? } else { self.select()? };
            self.expect_sym(")")?;
            self.eat_kw("AS");
            let name = match self.peek() {
                Tok::Quoted(_) => self.table()?,
                Tok::Word(a) if !is_clause_word(a) => self.table()?,
                _ => return self.err("Every derived table must have its own alias".to_string()),
            };
            let cols = if matches!(self.peek(), Tok::Sym("(")) { Some(self.name_list()?) } else { None };
            return Ok(TableRef { db: None, name: name.clone(), alias: Some(name), sub: Some(Box::new(sub)), cols, shared: None, lateral, hints: Vec::new() });
        }
        let mut t = self.table_ref(true)?;
        t.hints = self.index_hints()?;
        // A WITH name: its query as a derived table (as a view's).
        if t.db.is_none() {
            if let Some(c) = self.ctes.iter_mut().rev().find(|c| c.name == t.name) {
                let alias = t.alias.unwrap_or_else(|| t.name.clone());
                if let Some(h) = t.hints.iter().flat_map(|h| &h.names).next() {
                    return Err(ParseError { pos: NOWHERE, msg: format!("Key '{}' doesn't exist in table '{}'", h, alias) });
                }
                return Ok(match &c.body {
                    Some(b) => TableRef { db: None, name: alias.clone(), alias: Some(alias), sub: Some(Box::new(b.clone())), cols: c.cols.clone(), shared: Some(deeper_by(c.id, self.asked.saturating_sub(c.asked))), lateral: false, hints: Vec::new() },
                    None => {
                        c.used = true;
                        TableRef { db: Some(crate::query::DERIVED_DB.into()), name: format!("{}{}", CTE_SELF, c.name), alias: Some(alias), sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() }
                    }
                });
            }
        }
        Ok(t)
    }

    /// A query in an expression, or after LATERAL: the rows around it can be
    /// named in it.
    fn subquery(&mut self) -> R<Select> {
        self.asked += 1;
        let r = self.select();
        self.asked -= 1;
        r
    }

    fn select_paren(&mut self) -> R<Select> {
        self.select()
    }

    /// A SELECT, or several joined by UNION [ALL | DISTINCT]. ORDER BY and
    /// LIMIT after an unparenthesized last member belong to the union (as
    /// MySQL): then the union is read as a derived table and they apply to it.
    fn select(&mut self) -> R<Select> {
        if self.is_kw("WITH") {
            return self.nested(Self::with_select);
        }
        self.nested(Self::select_here)
    }

    /// `WITH [RECURSIVE] name [(columns)] AS (query), ... query`: each
    /// name, where the query after (and the later WITH queries) reads it,
    /// is that query as a derived table.
    fn with_select(&mut self) -> R<Select> {
        self.with(Self::select_here)
    }

    fn with<T>(&mut self, then: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        self.expect_kw("WITH")?;
        let recursive = self.eat_kw("RECURSIVE");
        let base = self.ctes.len();
        let r = (|| {
            loop {
                let name = self.table()?;
                if self.ctes[base..].iter().any(|c| c.name == name) {
                    return self.err(format!("Not unique table/alias: '{}'", name));
                }
                let cols = if matches!(self.peek(), Tok::Sym("(")) { Some(self.name_list()?) } else { None };
                self.expect_kw("AS")?;
                self.expect_sym("(")?;
                if recursive {
                    self.ctes.push(Cte { id: 0, name: name.clone(), cols: cols.clone(), body: None, used: false, asked: self.asked });
                }
                let body = self.select();
                let used = recursive && self.ctes.pop().is_some_and(|c| c.used);
                let body = body?;
                self.expect_sym(")")?;
                if used && body.union.is_empty() {
                    return self.err(format!("Recursive Common Table Expression '{}' should contain a UNION", name));
                }
                let id = next_cte_id() | if self.asked == 0 { CTE_CLOSED } else { 0 };
                self.ctes.push(Cte { id, name, cols, body: Some(body), used, asked: self.asked });
                if !self.eat_sym(",") {
                    break;
                }
            }
            then(self)
        })();
        self.ctes.truncate(base);
        r
    }

    fn select_here(&mut self) -> R<Select> {
        let (mut head, paren) = self.select_member()?;
        let set_word = |p: &Self| p.is_kw("UNION") || p.is_kw("EXCEPT") || p.is_kw("INTERSECT");
        if !set_word(self) {
            if paren && (self.is_kw("ORDER") || self.is_kw("LIMIT")) {
                let order_by = self.order_by()?;
                let (limit, offset) = self.limit()?;
                if self.values && head.limit.is_none() && head.from.is_none() {
                    rows::unsorted(&head, &order_by)?;
                    return Ok(if head.union.is_empty() { Select { limit, offset, ..head } } else if limit.is_none() { head } else { over_union(head, Vec::new(), limit, offset)? });
                }
                return over_union(head, order_by, limit, offset);
            }
            // (VALUES ROW(1), ROW(2) ORDER BY ...)
            if self.values && !paren {
                let by = std::mem::take(&mut head.order_by);
                rows::unsorted(&head, &by)?;
                if !head.union.is_empty() && head.limit.is_some() {
                    let (limit, offset) = (head.limit.take(), std::mem::take(&mut head.offset));
                    return over_union(head, Vec::new(), limit, offset);
                }
            }
            return Ok(head);
        }
        let mut last_paren = false;
        // The last member went into the member before it (INTERSECT after
        // a UNION or EXCEPT member: `a UNION b INTERSECT c` is a UNION (b
        // INTERSECT c), as MySQL 8.0.31).
        let mut nested = false;
        // Members a bracketed first member brought with it: (a UNION b)
        // INTERSECT c is no a UNION (b INTERSECT c).
        let own = head.union.len();
        while set_word(self) {
            let kind = if self.eat_kw("UNION") {
                SetKind::Union
            } else if self.eat_kw("EXCEPT") {
                SetKind::Except
            } else {
                self.bump();
                SetKind::Intersect
            };
            let all = if self.eat_kw("ALL") {
                true
            } else {
                self.eat_kw("DISTINCT");
                false
            };
            let (m, p) = self.select_member()?;
            let op = SetOp { kind, all };
            let after_member = head.union.len() > own && head.union.last().is_some_and(|(o, _)| o.kind != SetKind::Intersect);
            nested = kind == SetKind::Intersect && after_member;
            if nested {
                head.union.last_mut().unwrap().1.union.push((op, m));
            } else {
                head.union.push((op, m));
            }
            last_paren = p;
        }
        self.values = false;
        let (order_by, (limit, offset)) = if last_paren {
            (self.order_by()?, self.limit()?)
        } else {
            let mut l = &mut head.union.last_mut().unwrap().1;
            if nested {
                l = &mut l.union.last_mut().unwrap().1;
            }
            (std::mem::take(&mut l.order_by), (l.limit.take(), std::mem::take(&mut l.offset)))
        };
        if order_by.is_empty() && limit.is_none() && offset == 0 {
            return Ok(head);
        }
        over_union(head, order_by, limit, offset)
    }

    /// One union member: `SELECT ...` or `( SELECT ... )` (true).
    fn select_member(&mut self) -> R<(Select, bool)> {
        if self.eat_sym("(") {
            let s = self.select()?;
            self.expect_sym(")")?;
            return Ok((s, true));
        }
        if self.is_kw("TABLE") {
            self.values = false;
            return Ok((self.table_stmt()?, false));
        }
        if self.is_kw("VALUES") {
            return Ok((self.values_stmt()?, false));
        }
        let sel = self.select_one()?;
        self.values = false;
        Ok((sel, false))
    }

    /// A function read up to its closing bracket, and the OVER after it.
    fn windowed(&mut self, name: String, args: Vec<Expr>) -> R<Expr> {
        use crate::query::window::{ALSO, ONLY, OVER, SPEC};
        let only = ONLY.contains(&name.as_str());
        if !self.is_kw("OVER") || !(only || ALSO.contains(&name.as_str()) || name == "group_concat") {
            return if only { self.err(format!("{} needs an OVER clause", name)) } else { Ok(Expr::Func(name, args)) };
        }
        if name == "group_concat" {
            return self.err("group_concat as window function is not supported yet");
        }
        if matches!(args.first(), Some(Expr::Keyword(k, _)) if k == "DISTINCT") {
            return self.err("<window function>(DISTINCT ..) is not supported yet");
        }
        let whole = |e: Option<&Expr>| e.is_none_or(|e| matches!(e, Expr::Lit(Lit::Num(n)) if n.bytes().all(|b| b.is_ascii_digit())));
        let right = match name.as_str() {
            "row_number" | "rank" | "dense_rank" | "percent_rank" | "cume_dist" => args.is_empty(),
            "lag" | "lead" => (1..=3).contains(&args.len()) && whole(args.get(1)),
            "nth_value" | "json_objectagg" => args.len() == 2,
            _ => args.len() == 1,
        };
        if !right {
            return self.err(format!("wrong arguments of {}", name));
        }
        self.bump();
        if matches!(name.as_str(), "lag" | "lead" | "first_value" | "last_value" | "nth_value") {
            if name == "nth_value" && self.eat_kw("FROM") {
                self.expect_kw("FIRST")?;
            }
            if self.eat_kw("RESPECT") {
                self.expect_kw("NULLS")?;
            }
        }
        let spec = if self.eat_sym("(") {
            self.window_spec()?
        } else {
            let n = self.ident()?;
            Expr::Func(SPEC.into(), vec![Expr::Lit(Lit::Str(n))])
        };
        self.windows = true;
        Ok(Expr::Func(OVER.into(), vec![Expr::Func(name, args), spec]))
    }

    /// `[name] [PARTITION BY ...] [ORDER BY ...] [frame] )`.
    fn window_spec(&mut self) -> R<Expr> {
        use crate::query::window::{FRAME, ORDER, PART, SPEC};
        const NOT_NAMES: [&str; 5] = ["PARTITION", "ORDER", "ROWS", "RANGE", "GROUPS"];
        let null = || Expr::Lit(Lit::Null);
        let base = match self.peek() {
            Tok::Word(w) if !NOT_NAMES.iter().any(|n| w.eq_ignore_ascii_case(n)) => Expr::Lit(Lit::Str(self.ident()?)),
            Tok::Quoted(_) => Expr::Lit(Lit::Str(self.ident()?)),
            _ => null(),
        };
        let mut part = Vec::new();
        if self.eat_kw("PARTITION") {
            self.expect_kw("BY")?;
            loop {
                part.push(self.expr()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let order = self.order_by()?.into_iter().flat_map(|(e, d)| [e, Expr::Lit(Lit::Bool(d))]).collect();
        if self.is_kw("GROUPS") {
            return self.err("GROUPS is not supported yet");
        }
        let mut frame = null();
        if let Some(unit) = ["ROWS", "RANGE"].into_iter().find(|k| self.eat_kw(k)) {
            let between = self.eat_kw("BETWEEN");
            let (a, an) = self.frame_bound()?;
            if a == "last" {
                return self.err("frame start cannot be UNBOUNDED FOLLOWING.");
            }
            let (b, bn) = if between {
                self.expect_kw("AND")?;
                self.frame_bound()?
            } else if a == "after" {
                return self.err("a frame that starts with FOLLOWING needs an end");
            } else {
                ("current", null())
            };
            if b == "first" {
                return self.err("Window '<unnamed window>': frame end cannot be UNBOUNDED PRECEDING.");
            }
            if (a == "current" && b == "before") || (a == "after" && matches!(b, "current" | "before")) {
                return self.err("Window '<unnamed window>': frame start or end is negative, NULL or of non-integral type");
            }
            if self.is_kw("EXCLUDE") {
                return self.err("EXCLUDE in a window frame is not supported yet");
            }
            let word = |w: &str| Expr::Lit(Lit::Str(w.into()));
            frame = Expr::Func(FRAME.into(), vec![word(&unit.to_ascii_lowercase()), word(a), an, word(b), bn]);
        }
        self.expect_sym(")")?;
        Ok(Expr::Func(SPEC.into(), vec![base, Expr::Func(PART.into(), part), Expr::Func(ORDER.into(), order), frame]))
    }

    fn frame_bound(&mut self) -> R<(&'static str, Expr)> {
        let null = Expr::Lit(Lit::Null);
        if self.eat_kw("UNBOUNDED") {
            if self.eat_kw("PRECEDING") {
                return Ok(("first", null));
            }
            self.expect_kw("FOLLOWING")?;
            return Ok(("last", null));
        }
        if self.eat_kw("CURRENT") {
            self.expect_kw("ROW")?;
            return Ok(("current", null));
        }
        if matches!(self.peek(), Tok::Sym("-")) {
            return self.err("a window frame takes no negative number");
        }
        let n = self.expr()?;
        if self.eat_kw("PRECEDING") {
            return Ok(("before", n));
        }
        self.expect_kw("FOLLOWING")?;
        Ok(("after", n))
    }

    /// `WINDOW name AS (spec), ...`.
    fn window_clause(&mut self) -> R<Vec<(String, Expr)>> {
        let mut named: Vec<(String, Expr)> = Vec::new();
        if self.eat_kw("WINDOW") {
            loop {
                let n = self.ident()?;
                self.expect_kw("AS")?;
                self.expect_sym("(")?;
                if named.iter().any(|x| x.0.eq_ignore_ascii_case(&n)) {
                    return self.err(format!("Window '{}' is defined twice.", n));
                }
                let spec = self.window_spec()?;
                named.push((n, spec));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(named)
    }

    /// Put the definitions of the named windows where their names stand.
    fn name_windows(&self, sel: &mut Select, named: &[(String, Expr)]) -> R<()> {
        let bad = std::cell::RefCell::new(None);
        let put = |e: &Expr| {
            crate::query::map_funcs(e, &|n, a| {
                if n != crate::query::window::OVER {
                    return None;
                }
                let spec = full_window(&a[1], named, 0).unwrap_or_else(|m| {
                    bad.borrow_mut().get_or_insert(m);
                    a[1].clone()
                });
                Some(Expr::Func(n.into(), vec![a[0].clone(), spec]))
            })
        };
        for i in sel.items.iter_mut() {
            if let SelItem::Expr(e, _) = i {
                *e = put(e);
            }
        }
        for (e, _) in sel.order_by.iter_mut() {
            *e = put(e);
        }
        bad.into_inner().map_or(Ok(()), |m| self.err(m))
    }

    /// The title of the select item from token `first` up to here: as it was
    /// written.
    fn written(&self, first: usize) -> String {
        // (MySQL looks one word ahead after a name: the blanks there are in the title.)
        let (last, next) = (&self.toks[self.p - 1], &self.toks[self.p]);
        let name = matches!(&last.tok, Tok::Word(w) if !w.starts_with('@')) && !matches!(next.tok, Tok::End | Tok::Sym(";"));
        let blanks = self.src.get(last.end..next.start).filter(|t| name && t.bytes().all(|c| c.is_ascii_whitespace())).map_or(0, str::len);
        let (mut out, mut at) = (String::new(), self.toks[first].start);
        for i in first..self.p {
            let t = &self.toks[i];
            let (as_written, end) = if self.param(i).is_some() {
                ("?".into(), t.end)
            } else if t.tok == Tok::Sym("|\u{1}") {
                ("||".into(), t.end)
            } else if let Some((word, n)) = self.src.get(t.end..).and_then(crate::ansi::sent).filter(|(w, _)| crate::ansi::changed(w)) {
                (word, t.end + n)
            } else {
                continue;
            };
            out.push_str(&self.src[at..t.start]);
            out.push_str(&as_written);
            at = end;
        }
        out + self.src.get(at..last.end + blanks).unwrap_or("")
    }

    /// Of 'a' 'b' the first names the column.
    fn first_text(&self, from: usize) -> Option<String> {
        let at = self.toks[..self.p].iter().rposition(|t| t.start == from)?;
        match &self.toks[at].tok {
            Tok::Str(t) if self.p - at > 1 && self.toks[at..self.p].iter().all(|t| matches!(t.tok, Tok::Str(_))) => Some(t.clone()),
            _ => None,
        }
    }

    /// SQL_CALC_FOUND_ROWS: of the statement's first SELECT.
    fn calc_found_rows(&mut self) -> R<bool> {
        if !self.is_kw("SQL_CALC_FOUND_ROWS") {
            return Ok(false);
        }
        // (Only DISTINCT and its like may stand between.)
        let mut at = self.p;
        while at > 0 && matches!(&self.toks[at - 1].tok, Tok::Word(w) if !w.eq_ignore_ascii_case("SELECT")) {
            at -= 1;
        }
        if at == 0 || at - 1 != self.begin {
            return self.err("Incorrect usage/placement of 'SQL_CALC_FOUND_ROWS'");
        }
        self.bump();
        self.calc = true;
        Ok(true)
    }

    fn select_one(&mut self) -> R<Select> {
        self.expect_kw("SELECT")?;
        // (Of the outermost only.)
        let into = self.into.take();
        let outer = std::mem::take(&mut self.windows);
        let mut distinct = false;
        loop {
            if self.eat_kw("DISTINCT") || self.eat_kw("DISTINCTROW") {
                distinct = true;
            } else if !(self.eat_kw("ALL")
                || self.calc_found_rows()?
                || self.eat_kw("SQL_NO_CACHE")
                || self.eat_kw("SQL_CACHE")
                || self.eat_kw("HIGH_PRIORITY")
                || self.eat_kw("STRAIGHT_JOIN")
                || self.eat_kw("SQL_SMALL_RESULT")
                || self.eat_kw("SQL_BIG_RESULT")
                || self.eat_kw("SQL_BUFFER_RESULT"))
            {
                break;
            }
        }
        let mut items = Vec::new();
        loop {
            if self.eat_sym("*") {
                items.push(SelItem::Wild(None));
            } else if matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) && matches!(self.peek_at(1), Tok::Sym(".")) && matches!(self.peek_at(2), Tok::Sym("*")) {
                let t = self.ident()?;
                self.bump();
                self.bump();
                items.push(SelItem::Wild(Some(t)));
            } else if matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) && [1, 3].iter().all(|&i| matches!(self.peek_at(i), Tok::Sym("."))) && matches!(self.peek_at(4), Tok::Sym("*")) {
                let d = self.ident()?;
                self.bump();
                let t = self.ident()?;
                self.bump();
                self.bump();
                self.three = true;
                items.push(SelItem::Wild(Some(fullname::full(&d, &t))));
            } else {
                let (from, before) = (self.toks[self.p].start, std::mem::take(&mut self.windows));
                let e = self.expr()?;
                // (Titled as written.)
                let (first, end) = (self.toks.partition_point(|t| t.start < from), self.p);
                let put = !(self.params.is_empty() && self.variables.is_empty()) && self.toks[first..end].iter().any(|t| [self.params, self.variables].iter().any(|l| l.binary_search(&t.start).is_ok()));
                let raw = (self.windows || put || matches!(self.toks[self.p - 1].tok, Tok::Num(_)) && self.src[from..].starts_with("0b") || matches!(e, Expr::Binary(..) | Expr::Unary(..) | Expr::Func(..) | Expr::Case { .. } | Expr::Cast { .. } | Expr::Json { .. } | Expr::In { .. } | Expr::Between { .. } | Expr::Like { .. } | Expr::Is { .. } | Expr::Subquery(..) | Expr::Exists(..))).then(|| self.written(first))
                    .or_else(|| self.first_text(from))
                    // (A text is named by itself, `query::expr_text`.)
                    .or_else(|| if let Expr::Lit(Lit::Str(t)) = &e { t.starts_with(unseen).then(|| t.clone()) } else { None });
                self.windows |= before;
                let alias = if self.eat_kw("AS") {
                    Some(match self.bump() {
                        Tok::Word(a) | Tok::Quoted(a) | Tok::Str(a) => a,
                        _ => return self.err("expected an alias"),
                    })
                } else {
                    match self.peek().clone() {
                        Tok::Quoted(a) | Tok::Str(a) => {
                            self.bump();
                            Some(a)
                        }
                        Tok::Word(a) if !is_clause_word(&a) => {
                            self.bump();
                            Some(a)
                        }
                        _ => None,
                    }
                };
                // (NAME_CONST names its column.)
                let named = if let Expr::Func(n, a) = &e { if let ("name_const", Some(Expr::Lit(Lit::Str(t)))) = (n.as_str(), a.first()) { Some(t.clone()) } else { None } } else { None };
                // (MySQL leaves out what is not printed at the front of a
                // name. So none is one of nadb's own, `\u{0}row`.)
                if let (true, None, None, Some(t)) = (put, &alias, &named, &raw) {
                    self.titles.push((self.toks[end - 1].end, t.clone()));
                }
                items.push(SelItem::Expr(e, alias.or(named).or(raw).map(|a| if a.starts_with(unseen) { a.trim_start_matches(unseen).to_string() } else { a })));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        let mut sel = Select { distinct, items, ..Select::nothing() };
        let vars = if into.is_some() && self.eat_kw("INTO") { Some(self.variables_named()?) } else { None };
        if self.eat_kw("FROM") {
            if self.is_kw("DUAL") {
                self.bump();
            } else {
                let outer = std::mem::take(&mut self.swapped);
                let mut tables = self.table_list()?;
                if tables.len() > 61 {
                    return self.err("Too many tables; a join can have at most 61 (as MySQL)");
                }
                // A RIGHT JOIN is run as a LEFT JOIN with its sides turned
                // round; `*` still lists the tables as written. USING and
                // NATURAL give the columns they share once.
                let shares = self.joined.shares();
                if std::mem::replace(&mut self.swapped, outer) || shares {
                    sel.items = std::mem::take(&mut sel.items)
                        .into_iter()
                        .flat_map(|it| match it {
                            SelItem::Wild(None) if shares => vec![SelItem::Joined(Box::new(self.joined.clone()))],
                            // (Of two of one name the plain one is the default database's.)
                            SelItem::Wild(None) if self.told_db => self.joined.tables().into_iter().map(|b| SelItem::Wild(Some(if b.contains('\u{3}') { b } else { fullname::beside(&b, fullname::DEFAULT) }))).collect(),
                            SelItem::Wild(None) => self.joined.tables().into_iter().map(|b| SelItem::Wild(Some(b))).collect(),
                            it => vec![it],
                        })
                        .collect();
                }
                sel.from = Some(tables.remove(0).table);
                sel.joins = tables;
            }
        }
        if self.eat_kw("WHERE") {
            sel.filter = Some(self.expr()?);
        }
        if self.eat_kw("GROUP") {
            self.expect_kw("BY")?;
            loop {
                sel.group_by.push(self.expr()?);
                self.eat_kw("ASC");
                self.eat_kw("DESC");
                if !self.eat_sym(",") {
                    break;
                }
            }
            // (Not a view's WITH CHECK OPTION.)
            if self.is_kw("WITH") && !self.is_kw_at(1, "CHECK") && !self.is_kw_at(1, "LOCAL") && !self.is_kw_at(1, "CASCADED") {
                self.eat_kw("WITH");
                self.expect_kw("ROLLUP")?;
                sel.group_by.push(Expr::Func(ROLLUP.into(), Vec::new()));
            }
        }
        if self.eat_kw("HAVING") {
            sel.having = Some(self.expr()?);
        }
        let named = self.window_clause()?;
        sel.order_by = self.order_by()?;
        if std::mem::replace(&mut self.windows, outer) {
            self.name_windows(&mut sel, &named)?;
        }
        (sel.limit, sel.offset) = self.limit()?;
        // Locking reads: the statement is answered from a consistent state.
        if self.eat_kw("FOR") {
            let share = !self.eat_kw("UPDATE");
            if share && !self.eat_kw("SHARE") {
                return self.err("expected FOR UPDATE or FOR SHARE");
            }
            // (OF: the others are locked too.)
            if self.eat_kw("OF") {
                loop {
                    let t = self.ident()?;
                    sel.lock_of.push(if self.eat_sym(".") {
                        self.three = true;
                        fullname::full(&t, &self.ident()?)
                    } else {
                        t
                    });
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            let skip = self.eat_kw("SKIP");
            if skip {
                self.expect_kw("LOCKED")?;
            }
            sel.lock = Some(RowLock { share, skip, nowait: !skip && self.eat_kw("NOWAIT") });
        } else if self.eat_kw("LOCK") {
            self.expect_kw("IN")?;
            self.expect_kw("SHARE")?;
            self.expect_kw("MODE")?;
            sel.lock = Some(RowLock { share: true, nowait: false, skip: false });
        }
        self.into = vars;
        Ok(sel)
    }

    fn order_by(&mut self) -> R<Vec<(Expr, bool)>> {
        let mut out = Vec::new();
        if self.eat_kw("ORDER") {
            self.expect_kw("BY")?;
            loop {
                let e = self.expr()?;
                let desc = if self.eat_kw("DESC") {
                    true
                } else {
                    self.eat_kw("ASC");
                    false
                };
                out.push((e, desc));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn whole(&mut self) -> R<u64> {
        match self.bump() {
            Tok::Num(n) => n.parse().or_else(|_| self.err("expected a whole number")),
            _ => {
                self.p -= 1;
                self.err("expected a number")
            }
        }
    }

    /// LIMIT n | LIMIT off, n | LIMIT n OFFSET off
    fn limit(&mut self) -> R<(Option<u64>, u64)> {
        if !self.eat_kw("LIMIT") {
            return Ok((None, 0));
        }
        let a = self.whole()?;
        if self.eat_sym(",") {
            let b = self.whole()?;
            return Ok((Some(b), a));
        }
        if self.eat_kw("OFFSET") {
            let off = self.whole()?;
            return Ok((Some(a), off));
        }
        Ok((Some(a), 0))
    }

    /// The tables of an UPDATE or DELETE over several.
    fn write_tables(&mut self) -> R<(TableRef, Vec<Join>)> {
        let mut tables = self.table_list()?;
        if tables.len() > 61 {
            return self.err("Too many tables; a join can have at most 61 (as MySQL)");
        }
        Ok((tables.remove(0).table, tables))
    }

    fn update(&mut self) -> R<Update> {
        self.expect_kw("UPDATE")?;
        self.eat_kw("LOW_PRIORITY");
        let ignore = self.eat_kw("IGNORE");
        let (table, joins) = self.write_tables()?;
        self.expect_kw("SET")?;
        let mut sets = Vec::new();
        loop {
            let Expr::Col(q, c) = self.column_ref()? else { return self.err("expected a column") };
            self.expect_sym("=")?;
            sets.push((q, c, self.expr()?));
            if !self.eat_sym(",") {
                break;
            }
        }
        let filter = if self.eat_kw("WHERE") { Some(self.expr()?) } else { None };
        let order_by = self.order_by()?;
        let (limit, off) = self.limit()?;
        if off > 0 {
            return self.err("UPDATE takes LIMIT n without an offset");
        }
        if !joins.is_empty() && (limit.is_some() || !order_by.is_empty()) {
            return self.err(format!("Incorrect usage of UPDATE and {}", if order_by.is_empty() { "LIMIT" } else { "ORDER BY" }));
        }
        Ok(Update { table, joins, sets, filter, order_by, limit, ignore })
    }

    /// `a, db.b, c.*`: the tables a DELETE takes rows from.
    fn delete_targets(&mut self) -> R<Vec<(Option<String>, String)>> {
        let mut out = Vec::new();
        loop {
            let (mut db, mut name) = (None, self.ident()?);
            for _ in 0..2 {
                if self.eat_sym(".") && !self.eat_sym("*") {
                    db = Some(std::mem::replace(&mut name, self.ident()?));
                }
            }
            out.push((db, name));
            if !self.eat_sym(",") {
                return Ok(out);
            }
        }
    }

    fn delete(&mut self) -> R<Delete> {
        self.expect_kw("DELETE")?;
        self.eat_kw("LOW_PRIORITY");
        self.eat_kw("QUICK");
        let ignore = self.eat_kw("IGNORE");
        let mut targets = Vec::new();
        if self.eat_kw("FROM") {
            // DELETE FROM a, b USING a JOIN b ...
            let at = self.p;
            match self.delete_targets() {
                Ok(t) if self.eat_kw("USING") => targets = t,
                _ => self.p = at,
            }
        } else {
            targets = self.delete_targets()?;
            self.expect_kw("FROM")?;
        }
        if !targets.is_empty() {
            let (table, joins) = self.write_tables()?;
            let filter = if self.eat_kw("WHERE") { Some(self.expr()?) } else { None };
            return Ok(Delete { table, targets, joins, filter, order_by: Vec::new(), limit: None, ignore });
        }
        let table = self.table_ref(true)?;
        let filter = if self.eat_kw("WHERE") { Some(self.expr()?) } else { None };
        let order_by = self.order_by()?;
        let (limit, off) = self.limit()?;
        if off > 0 {
            return self.err("DELETE takes LIMIT n without an offset");
        }
        Ok(Delete { table, targets, joins: Vec::new(), filter, order_by, limit, ignore })
    }

    fn show(&mut self) -> R<Show> {
        let show = self.show_what()?;
        let keep = if self.eat_kw("LIKE") {
            Keep::Like(self.string()?)
        } else if self.eat_kw("WHERE") {
            let three = self.three;
            let e = self.expr()?;
            // (The names here are of the answer: query.rs looks at them.)
            self.three = three;
            Keep::Where(e)
        } else {
            return Ok(show);
        };
        Ok(Show::Only { show: Box::new(show), keep })
    }

    /// SHOW up to its LIKE or WHERE.
    fn show_what(&mut self) -> R<Show> {
        self.expect_kw("SHOW")?;
        let full = self.eat_kw("FULL");
        self.eat_kw("SESSION");
        let global = self.eat_kw("GLOBAL");
        let like = |p: &mut Self| -> R<Option<String>> {
            if p.eat_kw("LIKE") {
                Ok(Some(p.string()?))
            } else {
                Ok(None)
            }
        };
        if self.eat_kw("DATABASES") || self.eat_kw("SCHEMAS") {
            return Ok(Show::Databases);
        }
        if self.eat_kw("TABLES") {
            let db = if self.eat_kw("FROM") || self.eat_kw("IN") { Some(self.ident()?) } else { None };
            let like = like(self)?;
            return Ok(Show::Tables { db, like, full });
        }
        if self.eat_kw("TRIGGERS") {
            let db = if self.eat_kw("FROM") || self.eat_kw("IN") { Some(self.ident()?) } else { None };
            return Ok(Show::Triggers { db, like: like(self)? });
        }
        if self.eat_kw("COLUMNS") || self.eat_kw("FIELDS") {
            if !(self.eat_kw("FROM") || self.eat_kw("IN")) {
                return self.err("expected FROM");
            }
            let mut table = self.table_ref(false)?;
            if self.eat_kw("FROM") || self.eat_kw("IN") {
                table.db = Some(self.ident()?);
            }
            return Ok(Show::Columns { table, full });
        }
        if self.is_kw("CREATE") && (self.is_kw_at(1, "DATABASE") || self.is_kw_at(1, "SCHEMA")) {
            self.bump();
            self.bump();
            let if_not_exists = self.eat_kw("IF");
            if if_not_exists {
                self.expect_kw("NOT")?;
                self.expect_kw("EXISTS")?;
            }
            return Ok(Show::CreateDatabase { name: self.ident()?, if_not_exists });
        }
        if self.is_kw("CREATE") && self.is_kw_at(1, "VIEW") {
            self.bump();
            self.bump();
            return Ok(Show::CreateView(self.table_ref(false)?));
        }
        if self.is_kw("CREATE") && self.is_kw_at(1, "TRIGGER") {
            self.bump();
            self.bump();
            return Ok(Show::CreateTrigger(self.table_name()?));
        }
        if self.is_kw("CREATE") && self.is_kw_at(1, "PROCEDURE") {
            self.bump();
            self.bump();
            return Ok(Show::CreateProcedure(self.table_name()?));
        }
        if self.is_kw("CREATE") && self.is_kw_at(1, "FUNCTION") {
            self.bump();
            self.bump();
            return Ok(Show::CreateFunction(self.table_name()?));
        }
        if self.is_kw("CREATE") && self.is_kw_at(1, "EVENT") {
            self.bump();
            self.bump();
            return Ok(Show::CreateEvent(self.table_name()?));
        }
        if self.eat_kw("EVENTS") {
            let db = if self.eat_kw("FROM") || self.eat_kw("IN") { Some(self.ident()?) } else { None };
            return Ok(Show::Events { db, like: like(self)? });
        }
        if (self.is_kw("PROCEDURE") || self.is_kw("FUNCTION")) && self.is_kw_at(1, "STATUS") {
            let function = self.eat_kw("FUNCTION") || !self.eat_kw("PROCEDURE");
            self.bump();
            let like = like(self)?;
            return Ok(if function { Show::Functions { like } } else { Show::Procedures { like } });
        }
        if self.is_kw("PROCEDURE") && self.is_kw_at(1, "CODE") {
            self.bump();
            self.bump();
            return Ok(Show::ProcedureCode(self.table_name()?));
        }
        if self.is_kw("CREATE") && self.is_kw_at(1, "TABLE") {
            self.bump();
            self.bump();
            return Ok(Show::CreateTable(self.table_ref(false)?));
        }
        if self.eat_kw("INDEX") || self.eat_kw("INDEXES") || self.eat_kw("KEYS") {
            if !(self.eat_kw("FROM") || self.eat_kw("IN")) {
                return self.err("expected FROM");
            }
            let mut table = self.table_ref(false)?;
            if self.eat_kw("FROM") || self.eat_kw("IN") {
                table.db = Some(self.ident()?);
            }
            return Ok(Show::Index(table));
        }
        // (What MySQL has and nadb has not is refused as that, below, and not
        // as a mistake: a PREPARE of it is then taken, as in MySQL.)
        let whole = ["STATUS", "MUTEX", "LOGS"].iter().any(|w| self.is_kw_at(2, w));
        let has = self.is_kw_at(2, "STATUS") && (self.is_kw_at(1, "INNODB") || self.is_kw_at(1, "NADB"));
        if self.is_kw("ENGINE") && (has || !whole) {
            self.bump();
            if !(self.eat_kw("INNODB") || self.eat_kw("NADB")) || !self.eat_kw("STATUS") {
                return self.err("only SHOW ENGINE INNODB STATUS and SHOW ENGINE NADB STATUS are supported");
            }
            return Ok(Show::Other("ENGINE STATUS".into()));
        }
        for command in ["PLUGINS", "PRIVILEGES", "ENGINES"] {
            if self.eat_kw(command) {
                return Ok(Show::Other(command.into()));
            }
        }
        if self.eat_kw("PROCESSLIST") {
            return Ok(Show::Processlist { full });
        }
        if self.eat_kw("VARIABLES") {
            return Ok(Show::Variables { like: like(self)?, global });
        }
        let w = match self.peek() {
            Tok::Word(w) => w.to_ascii_uppercase(),
            _ => String::new(),
        };
        while !matches!(self.peek(), Tok::Sym(";") | Tok::End) && !self.is_kw("LIKE") && !self.is_kw("WHERE") {
            self.bump();
        }
        Ok(Show::Other(w))
    }

    /// Next statement, or None at the end.
    pub fn next_stmt(&mut self) -> R<Option<Parsed>> {
        while self.eat_sym(";") {}
        if *self.peek() == Tok::End {
            return Ok(None);
        }
        (self.begin, self.calc, self.rows) = (self.p, false, 0);
        (self.three, self.told_db, self.own) = (false, false, false);
        let start = self.pos();
        let mut stmt = if let Some(a) = self.index_stmt()? {
            Stmt::AlterTable(a)
        } else if self.is_kw("CREATE") && (self.is_kw_at(1, "TABLE") || (self.is_kw_at(1, "TEMPORARY") && self.is_kw_at(2, "TABLE"))) {
            self.bump();
            let temporary = self.eat_kw("TEMPORARY");
            self.expect_kw("TABLE")?;
            Stmt::CreateTable(CreateTable { temporary, ..self.create_table()? })
        } else if self.is_kw("DROP") && (self.is_kw_at(1, "TABLE") || (self.is_kw_at(1, "TEMPORARY") && self.is_kw_at(2, "TABLE"))) {
            self.bump();
            let temporary = self.eat_kw("TEMPORARY");
            self.bump();
            let if_exists = if self.eat_kw("IF") {
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            let mut names = vec![self.table_name()?];
            while self.eat_sym(",") {
                names.push(self.table_name()?);
            }
            let _ = self.eat_kw("RESTRICT") || self.eat_kw("CASCADE");
            Stmt::DropTable { names, if_exists, temporary }
        } else if matches!(self.trigger_next(), Some(trigger::Head::Procedure | trigger::Head::Function)) {
            let c = self.create_procedure()?;
            (self.rows, self.three, self.told_db) = (0, false, false);
            if !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
                return self.err("expected the end of the statement");
            }
            Stmt::CreateProcedure(Box::new(c))
        } else if self.trigger_next() == Some(trigger::Head::Event) {
            let e = self.event()?;
            (self.rows, self.three, self.told_db) = (0, false, false);
            if !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
                return self.err("expected the end of the statement");
            }
            Stmt::Event(Box::new(e))
        } else if self.is_kw("DROP") && self.is_kw_at(1, "EVENT") {
            self.bump();
            self.bump();
            let if_exists = self.eat_kw("IF");
            if if_exists {
                self.expect_kw("EXISTS")?;
            }
            Stmt::DropEvent { name: self.table_name()?, if_exists }
        } else if self.trigger_next().is_some() {
            let t = self.create_trigger()?;
            (self.rows, self.three, self.told_db) = (0, false, false);
            if !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
                return self.err("expected the end of the statement");
            }
            Stmt::CreateTrigger(Box::new(t))
        } else if (self.is_kw("CREATE") || self.is_kw("ALTER")) && self.view_next() {
            Stmt::CreateView(self.create_view()?)
        } else if self.is_kw("DROP") && self.is_kw_at(1, "TRIGGER") {
            self.bump();
            self.bump();
            let if_exists = self.eat_kw("IF");
            if if_exists {
                self.expect_kw("EXISTS")?;
            }
            Stmt::DropTrigger { name: self.table_name()?, if_exists }
        } else if self.is_kw("DROP") && (self.is_kw_at(1, "PROCEDURE") || self.is_kw_at(1, "FUNCTION")) {
            self.bump();
            let function = self.eat_kw("FUNCTION") || !self.eat_kw("PROCEDURE");
            let if_exists = self.eat_kw("IF");
            if if_exists {
                self.expect_kw("EXISTS")?;
            }
            Stmt::DropProcedure { name: self.table_name()?, if_exists, function }
        } else if self.is_kw("DROP") && self.is_kw_at(1, "VIEW") {
            self.bump();
            self.bump();
            let if_exists = self.eat_kw("IF");
            if if_exists {
                self.expect_kw("EXISTS")?;
            }
            let mut names = vec![self.table_name()?];
            while self.eat_sym(",") {
                names.push(self.table_name()?);
            }
            let _ = self.eat_kw("RESTRICT") || self.eat_kw("CASCADE");
            Stmt::DropView { names, if_exists }
        } else if self.is_kw("TRUNCATE") {
            self.bump();
            self.eat_kw("TABLE");
            Stmt::Truncate(self.table_name()?)
        } else if self.is_kw("RENAME") && self.is_kw_at(1, "TABLE") {
            self.bump();
            self.bump();
            let mut pairs = Vec::new();
            loop {
                let from = self.table_name()?;
                self.expect_kw("TO")?;
                pairs.push((from, self.table_name()?));
                if !self.eat_sym(",") {
                    break;
                }
            }
            Stmt::RenameTable(pairs)
        } else if (self.is_kw("CREATE") || self.is_kw("ALTER")) && (self.is_kw_at(1, "DATABASE") || self.is_kw_at(1, "SCHEMA")) {
            let alter = self.is_kw("ALTER");
            self.bump();
            self.bump();
            let if_not_exists = !alter && self.eat_kw("IF");
            if if_not_exists {
                self.expect_kw("NOT")?;
                self.expect_kw("EXISTS")?;
            }
            // CHARSET and ENCRYPTION are also legal database names.
            // Without a name MySQL takes these options after DEFAULT.
            let implicit = self.is_kw("DEFAULT") || self.is_kw("COLLATE") || self.is_kw("CHARACTER") && self.is_kw_at(1, "SET");
            let name = if alter && implicit { None } else { Some(self.table()?) };
            let mut options = DatabaseOptions::default();
            while let Some((opt, OptVal::Word(v) | OptVal::Str(v))) = self.alter_option()? {
                let slot = match opt.as_str() {
                    "DEFAULT CHARSET" => &mut options.charset,
                    "COLLATE" => &mut options.collation,
                    "ENCRYPTION" => &mut options.encryption,
                    _ => return self.err("expected a database option"),
                };
                if slot.replace(v).is_some() {
                    return self.err("duplicate database option");
                }
            }
            if alter {
                if options == DatabaseOptions::default() {
                    return self.err("expected a database option");
                }
                Stmt::AlterDatabase { name, options }
            } else {
                Stmt::CreateDatabase { name: name.unwrap(), if_not_exists, options }
            }
        } else if self.is_kw("DROP") && (self.is_kw_at(1, "DATABASE") || self.is_kw_at(1, "SCHEMA")) {
            self.bump();
            self.bump();
            let if_exists = if self.eat_kw("IF") {
                self.expect_kw("EXISTS")?;
                true
            } else {
                false
            };
            Stmt::DropDatabase { name: self.table()?, if_exists }
        } else if self.is_kw("ALTER") && self.is_kw_at(1, "TABLE") {
            let at = self.p;
            self.bump();
            self.bump();
            match self.alter_table() {
                Ok(Some(a)) => Stmt::AlterTable(a),
                // DISABLE KEYS, ALGORITHM=..., anything else: read, not run.
                _ => {
                    (self.p, self.rows) = (at, 0);
                    self.skip_to_semicolon();
                    Stmt::Other("ALTER".into())
                }
            }
        } else if self.is_kw("INSERT") || self.is_kw("REPLACE") {
            Stmt::Insert(self.insert()?)
        } else if let Some(update) = self.with_write() {
            self.with(|p| Ok(if update { Stmt::Update(p.update()?) } else { Stmt::Delete(p.delete()?) }))?
        } else if self.sel_at(0) || (matches!(self.peek(), Tok::Sym("(")) && self.sel_at(1)) {
            let sel = self.select_paren()?;
            Stmt::Select(Select { calc: self.calc, ..sel })
        } else if self.is_kw("UPDATE") {
            Stmt::Update(self.update()?)
        } else if self.is_kw("DELETE") {
            Stmt::Delete(self.delete()?)
        } else if self.is_kw("SHOW") && self.is_kw_at(1, "TABLE") && self.is_kw_at(2, "STATUS") {
            Stmt::Select(self.table_status()?.select()?)
        } else if self.is_kw("SHOW") {
            Stmt::Show(self.show()?)
        } else if let Some(op) = self.upkeep() {
            Stmt::Show(self.kept_up(op)?)
        } else if let Some((skip, refused)) = self.explained() {
            (0..skip).for_each(|_| { self.bump(); });
            if self.is_kw("FOR") {
                return self.err("EXPLAIN FOR CONNECTION is not supported yet");
            }
            let at = self.pos();
            let Some(p) = self.next_stmt()? else { return self.err("expected a statement to explain") };
            if !matches!(p.stmt, Stmt::Select(_) | Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_)) || p.start != at {
                return self.err("only SELECT, INSERT, REPLACE, UPDATE and DELETE can be explained");
            }
            Stmt::Show(Show::Explain { stmt: Box::new(p.stmt), refused })
        } else if self.is_kw("DESCRIBE") || self.is_kw("DESC") || self.is_kw("EXPLAIN") {
            self.bump();
            let show = Show::Columns { table: self.table_ref(false)?, full: false };
            // DESCRIBE t col | 'pattern'
            Stmt::Show(match self.peek().clone() {
                Tok::Word(w) | Tok::Quoted(w) | Tok::Str(w) => {
                    self.bump();
                    Show::Only { show: Box::new(show), keep: Keep::Like(w) }
                }
                _ => show,
            })
        } else if self.is_kw("BEGIN") || (self.is_kw("START") && self.is_kw_at(1, "TRANSACTION")) {
            self.skip_to_semicolon();
            Stmt::Begin
        } else if self.is_kw("COMMIT") {
            self.skip_to_semicolon();
            Stmt::Commit
        } else if self.is_kw("SAVEPOINT") {
            self.bump();
            Stmt::Savepoint(self.savepoint_name()?)
        } else if self.is_kw("ROLLBACK") && (self.is_kw_at(1, "TO") || (self.is_kw_at(1, "WORK") && self.is_kw_at(2, "TO"))) {
            self.bump();
            self.eat_kw("WORK");
            self.expect_kw("TO")?;
            self.eat_kw("SAVEPOINT");
            Stmt::RollbackTo(self.savepoint_name()?)
        } else if self.is_kw("RELEASE") && self.is_kw_at(1, "SAVEPOINT") {
            self.bump();
            self.bump();
            Stmt::ReleaseSavepoint(self.savepoint_name()?)
        } else if self.is_kw("ROLLBACK") && !self.is_kw_at(1, "TO") {
            self.skip_to_semicolon();
            Stmt::Rollback
        } else if self.is_kw("USE") {
            self.bump();
            Stmt::Use(self.ident()?)
        } else {
            let w = match self.peek() {
                Tok::Word(w) => w.to_ascii_uppercase(),
                other => format!("{:?}", other),
            };
            self.skip_to_semicolon();
            Stmt::Other(w)
        };
        let end = self.toks[self.p.saturating_sub(1)].end;
        if !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
            return self.err("expected ';' after the statement");
        }
        // Only a SELECT makes a search ready (query/search.rs). EXPLAIN has
        // already parsed its inner statement.
        if self.fulltext != 0 {
            if !matches!(&stmt, Stmt::Select(s) if s.lock.is_none()) {
                return self.err(crate::fulltext::UNSUPPORTED);
            }
            self.fulltext = 0;
        }
        self.settle(&mut stmt)?;
        Ok(Some(Parsed { stmt, start, end }))
    }

    /// MATCH (column, ...) AGAINST (text mode), after its first bracket.
    fn against(&mut self, bracket: bool) -> R<Expr> {
        let mut cols = Vec::new();
        loop {
            let col = self.nested(Self::primary)?;
            if !matches!(col, Expr::Col(..)) { return self.err(crate::fulltext::UNSUPPORTED); }
            cols.push(col);
            if !self.eat_sym(",") { break; }
        }
        if bracket { self.expect_sym(")")?; }
        if !self.eat_kw("AGAINST") { return self.err("expected AGAINST"); }
        self.expect_sym("(")?;
        // Take only a primary expression. IN belongs to the mode. The port
        // reads PREPARE with a number in every slot.
        let text = self.nested(Self::primary)?;
        if !matches!(text, Expr::Lit(Lit::Str(_) | Lit::Num(_) | Lit::Null)) { return self.err(crate::fulltext::UNSUPPORTED); }
        let mut mode = crate::fulltext::Mode::Natural;
        if self.eat_kw("IN") {
            if self.eat_kw("BOOLEAN") { mode = crate::fulltext::Mode::Boolean; } else { self.expect_kw("NATURAL")?; self.expect_kw("LANGUAGE")?; }
            self.expect_kw("MODE")?;
        }
        if mode == crate::fulltext::Mode::Natural && self.eat_kw("WITH") {
            self.expect_kw("QUERY")?;
            self.expect_kw("EXPANSION")?;
            return self.err(format!("{}: WITH QUERY EXPANSION", crate::fulltext::UNSUPPORTED));
        }
        self.expect_sym(")")?;
        self.fulltext += 1;
        cols.insert(0, text);
        Ok(Expr::Func(crate::fulltext::call(mode, None), cols))
    }

    /// A statement was read to its end: no row is left over, and its names of
    /// three parts are resolved.
    fn settle(&mut self, stmt: &mut Stmt) -> R<()> {
        self.rows_read()?;
        if self.three || self.told_db {
            fullname::resolve(stmt, self.db.as_deref(), self.three).map_err(|msg| ParseError { pos: NOWHERE, msg })?;
            // (EXPLAIN reads its statement by itself.)
            (self.three, self.told_db) = (false, false);
        }
        Ok(())
    }

    /// WITH ... before an UPDATE (true) or a DELETE?
    fn with_write(&self) -> Option<bool> {
        if !self.is_kw("WITH") {
            return None;
        }
        let mut depth = 0;
        for t in &self.toks[self.p..] {
            match &t.tok {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth -= 1,
                Tok::End | Tok::Sym(";") => return None,
                Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("UPDATE") => return Some(true),
                Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("DELETE") => return Some(false),
                Tok::Word(w) if depth == 0 && ["SELECT", "TABLE", "VALUES"].iter().any(|k| w.eq_ignore_ascii_case(k)) => return None,
                _ => {}
            }
        }
        None
    }

    fn upkeep(&self) -> Option<Upkeep> {
        if self.is_kw("CHECKSUM") && (self.is_kw_at(1, "TABLE") || self.is_kw_at(1, "TABLES")) {
            return Some(Upkeep::Checksum { quick: false });
        }
        let op = [Upkeep::Analyze, Upkeep::Optimize, Upkeep::Check, Upkeep::Repair].into_iter().find(|o| self.is_kw(o.name()))?;
        let i = 1 + (self.is_kw_at(1, "LOCAL") || self.is_kw_at(1, "NO_WRITE_TO_BINLOG")) as usize;
        (self.is_kw_at(i, "TABLE") || self.is_kw_at(i, "TABLES")).then_some(op)
    }

    /// ANALYZE [LOCAL] TABLE a, b ...
    fn kept_up(&mut self, op: Upkeep) -> R<Show> {
        while !(self.eat_kw("TABLE") || self.eat_kw("TABLES")) {
            self.bump();
        }
        let mut tables = Vec::new();
        loop {
            let first = self.ident()?;
            let (db, name) = if self.eat_sym(".") { (Some(first), self.ident()?) } else { (None, first) };
            tables.push(TableRef { db, name, alias: None, sub: None, cols: None, shared: None, lateral: false, hints: Vec::new() });
            if !self.eat_sym(",") {
                break;
            }
        }
        if op.checksum() {
            let quick = !self.eat_kw("EXTENDED") && self.eat_kw("QUICK");
            return Ok(Show::Upkeep(Upkeep::Checksum { quick }, tables));
        }
        if op == Upkeep::Analyze && (self.is_kw("UPDATE") || self.is_kw("DROP")) {
            return self.err("ANALYZE TABLE ... HISTOGRAM is not supported yet");
        }
        // (nadb has one way to check, which leaves nothing out.)
        let words: &[&str] = match op {
            Upkeep::Check => &["QUICK", "FAST", "MEDIUM", "EXTENDED", "CHANGED"],
            Upkeep::Repair => &["QUICK", "EXTENDED", "USE_FRM"],
            _ => &[],
        };
        loop {
            if op == Upkeep::Check && self.is_kw("FOR") && self.is_kw_at(1, "UPGRADE") {
                self.bump();
                self.bump();
            } else if !words.iter().any(|w| self.eat_kw(w)) {
                return Ok(Show::Upkeep(op, tables));
            }
        }
    }

    /// EXPLAIN | DESCRIBE | DESC before a statement (not a table): the words
    /// before it, and what is not supported of them.
    fn explained(&self) -> Option<(usize, Option<String>)> {
        if !["EXPLAIN", "DESCRIBE", "DESC"].iter().any(|k| self.is_kw(k)) {
            return None;
        }
        if self.is_kw_at(1, "FOR") && self.is_kw_at(2, "CONNECTION") {
            return Some((1, None));
        }
        let (mut i, mut refused) = (1, None);
        if self.is_kw_at(i, "ANALYZE") {
            refused = Some("EXPLAIN ANALYZE is not supported: it would run the statement".to_string());
            i += 1;
        }
        if self.is_kw_at(i, "FORMAT") && matches!(self.peek_at(i + 1), Tok::Sym("=")) {
            let (Tok::Word(f) | Tok::Str(f)) = self.peek_at(i + 2) else { return None };
            if f.eq_ignore_ascii_case("JSON") || f.eq_ignore_ascii_case("TREE") {
                refused = refused.or(Some(format!("EXPLAIN FORMAT={} is not supported yet: only FORMAT=TRADITIONAL", f.to_ascii_uppercase())));
            } else if !f.eq_ignore_ascii_case("TRADITIONAL") {
                refused = Some(format!("Unknown EXPLAIN format name: '{}'", f));
            }
            i += 3;
        }
        let stmt = ["SELECT", "WITH", "TABLE", "VALUES", "INSERT", "REPLACE", "UPDATE", "DELETE"].iter().any(|k| self.is_kw_at(i, k)) || matches!(self.peek_at(i), Tok::Sym("("));
        (stmt || i > 1).then_some((i, refused))
    }

    /// The one statement read, if it is SHOW TABLE STATUS.
    pub(crate) fn table_status_only(&mut self) -> Option<crate::showstatus::TableStatus> {
        while self.eat_sym(";") {}
        (self.is_kw("SHOW") && self.is_kw_at(1, "TABLE") && self.is_kw_at(2, "STATUS")).then(|| self.table_status().ok())?
    }

    /// `SHOW TABLE STATUS [FROM db] [LIKE 'x' | WHERE ...]`.
    fn table_status(&mut self) -> R<crate::showstatus::TableStatus> {
        (0..3).for_each(|_| { self.bump(); });
        let db = if self.eat_kw("FROM") || self.eat_kw("IN") { Some(self.ident()?) } else { None };
        let like = if self.eat_kw("LIKE") { Some(self.string()?) } else { None };
        let mut cond = None;
        if like.is_none() && self.eat_kw("WHERE") {
            let from = self.pos();
            self.expr()?;
            cond = Some(self.src[from..self.toks[self.p - 1].end].to_string());
        }
        Ok(crate::showstatus::TableStatus { db, like, cond })
    }

    /// CREATE or ALTER, and VIEW after what may stand before it?
    fn view_next(&self) -> bool {
        // (A bracket ends the search, but for the one of CURRENT_USER().)
        (1..16).take_while(|i| !matches!(self.peek_at(*i), Tok::End | Tok::Sym(";" | "(")) || self.is_kw_at(*i - 1, "CURRENT_USER")).any(|i| self.is_kw_at(i, "VIEW"))
            && ["OR", "ALGORITHM", "DEFINER", "SQL", "VIEW"].iter().any(|k| self.is_kw_at(1, k))
    }

    fn create_view(&mut self) -> R<CreateView> {
        let alter = self.is_kw("ALTER");
        self.bump();
        let mut replace = alter;
        if self.eat_kw("OR") {
            self.expect_kw("REPLACE")?;
            replace = true;
        }
        let mut algorithm = 0;
        if self.eat_kw("ALGORITHM") {
            self.expect_sym("=")?;
            algorithm = if self.eat_kw("UNDEFINED") {
                0
            } else if self.eat_kw("MERGE") {
                1
            } else if self.eat_kw("TEMPTABLE") {
                2
            } else {
                return self.err("expected UNDEFINED, MERGE or TEMPTABLE");
            };
        }
        let mut definer = None;
        if self.eat_kw("DEFINER") {
            self.expect_sym("=")?;
            definer = Some(self.definer()?);
        }
        let mut invoker = None;
        if self.eat_kw("SQL") {
            self.expect_kw("SECURITY")?;
            invoker = Some(self.eat_kw("INVOKER"));
            if invoker == Some(false) {
                self.expect_kw("DEFINER")?;
            }
        }
        self.expect_kw("VIEW")?;
        let name = self.table_name()?;
        let mut columns = None;
        if self.eat_sym("(") {
            let mut names = vec![self.ident()?];
            while self.eat_sym(",") {
                names.push(self.ident()?);
            }
            self.expect_sym(")")?;
            columns = Some(names);
        }
        self.expect_kw("AS")?;
        let from = self.toks[self.p].start;
        let select = Box::new(self.select_paren()?);
        let text = crate::lexer::whole(&self.src[from..self.toks[self.p - 1].end]);
        let mut check = CheckOption::None;
        if self.eat_kw("WITH") {
            check = if self.eat_kw("LOCAL") {
                CheckOption::Local
            } else {
                self.eat_kw("CASCADED");
                CheckOption::Cascaded
            };
            self.expect_kw("CHECK")?;
            self.expect_kw("OPTION")?;
        }
        Ok(CreateView { name, columns, replace, alter, definer, invoker, text, select, check, algorithm })
    }

    /// `user@host`, or None for CURRENT_USER.
    fn definer(&mut self) -> R<Option<String>> {
        let name = |p: &mut Self| match p.peek().clone() {
            Tok::Str(s) => {
                p.bump();
                Ok(s)
            }
            _ => p.ident(),
        };
        if self.eat_kw("CURRENT_USER") {
            if self.eat_sym("(") {
                self.expect_sym(")")?;
            }
            return Ok(None);
        }
        let user = name(self)?;
        let host = if self.eat_sym("@") {
            name(self)?
        } else if let Tok::Word(w) = self.peek().clone() {
            // (@localhost and @`%` may come as one word.)
            match w.strip_prefix('@') {
                Some("") => {
                    self.bump();
                    name(self)?
                }
                Some(h) => {
                    self.bump();
                    h.to_string()
                }
                None => "%".into(),
            }
        } else {
            "%".into()
        };
        Ok(Some(format!("{}@{}", user, host.trim().to_ascii_lowercase())))
    }

    fn create_table(&mut self) -> R<CreateTable> {
        self.own = true;
        let if_not_exists = if self.eat_kw("IF") {
            self.expect_kw("NOT")?;
            self.expect_kw("EXISTS")?;
            true
        } else {
            false
        };
        let name = self.table_name()?;
        let mut t = CreateTable::empty(name);
        t.if_not_exists = if_not_exists;
        // CREATE TABLE t LIKE u, CREATE TABLE t (LIKE u).
        let bracket = matches!(self.peek(), Tok::Sym("(")) && self.is_kw_at(1, "LIKE");
        if self.is_kw("LIKE") || bracket {
            if bracket {
                self.expect_sym("(")?;
            }
            self.expect_kw("LIKE")?;
            t.like = Some(self.table_name()?);
            if bracket {
                self.expect_sym(")")?;
            }
            return Ok(t);
        }
        // CREATE TABLE t [(...)] [options] [AS] SELECT ...: where the query starts.
        let query_next = |p: &Self| {
            p.is_kw("AS") || p.sel_at(0) || (matches!(p.peek(), Tok::Sym("(")) && (p.sel_at(1) || matches!(p.peek_at(1), Tok::Sym("("))))
                || ((p.is_kw("IGNORE") || p.is_kw("REPLACE")) && (p.sel_at(1) || p.is_kw_at(1, "AS") || matches!(p.peek_at(1), Tok::Sym("("))))
        };
        // (No body is allowed only before a query: checked at the end.)
        if !query_next(self) && matches!(self.peek(), Tok::Sym("(")) {
            self.expect_sym("(")?;
            loop {
                self.element(&mut t)?;
                if self.eat_sym(",") {
                    continue;
                }
                self.expect_sym(")")?;
                break;
            }
        }
        // Table options.
        let opt_start = self.p;
        while !matches!(self.peek(), Tok::Sym(";") | Tok::End) && !query_next(self) {
            self.eat_sym(",");
            let mut key = self.ident()?.to_ascii_uppercase();
            if key == "DEFAULT" {
                key = format!("DEFAULT {}", self.ident()?.to_ascii_uppercase());
            }
            if key == "CHARACTER" || key == "DEFAULT CHARACTER" {
                self.expect_kw("SET")?;
                key = "DEFAULT CHARSET".into();
            }
            self.eat_sym("=");
            let val = match self.bump() {
                Tok::Str(s) => OptVal::Str(s),
                Tok::Word(w) | Tok::Quoted(w) | Tok::Num(w) => OptVal::Word(w),
                _ => {
                    self.p -= 1;
                    return self.err("expected a table option value");
                }
            };
            t.options.push((key, val));
        }
        if self.p > opt_start {
            t.options_src = self.src[self.toks[opt_start].start..self.toks[self.p - 1].end].to_string();
        }
        if query_next(self) {
            t.duplicate = if self.eat_kw("IGNORE") {
                Duplicate::Ignore
            } else if self.eat_kw("REPLACE") {
                Duplicate::Replace
            } else {
                Duplicate::Error
            };
            self.eat_kw("AS");
            self.own = false;
            t.select = Some(Box::new(self.select()?));
        }
        if t.select.is_none() && t.elements.is_empty() {
            return self.err("expected '(' and the table's columns");
        }
        Ok(t)
    }

    /// One body element, with its text recorded in `t.elements`.
    fn element(&mut self, t: &mut CreateTable) -> R<()> {
        let start = self.p;
        let before = (t.columns.len(), t.indexes.len(), t.foreign_keys.len(), t.checks.len());
        self.table_element(t)?;
        let end = self.toks[self.p - 1].end;
        let elem = if t.columns.len() > before.0 {
            Elem::Column(t.columns.last().unwrap().name.clone())
        } else if t.indexes.len() > before.1 {
            if t.indexes.last().unwrap().kind == IndexKind::Primary { Elem::Primary } else { Elem::Index(t.indexes.len() - 1) }
        } else if t.foreign_keys.len() > before.2 {
            Elem::ForeignKey(t.foreign_keys.len() - 1)
        } else if t.checks.len() > before.3 {
            Elem::Check(t.checks.len() - 1)
        } else {
            return Ok(());
        };
        // A column's text without its name, so a rename can put a new one.
        let from = if matches!(elem, Elem::Column(_)) { self.toks[start + 1].start } else { self.toks[start].start };
        // A /*! ... */ comment ending the element keeps its closer, which is
        // no token (`x INT /*!99999 NO DEFAULT */` read back whole).
        let rest = &self.src[end..];
        let end = if rest.trim_start().starts_with("*/") { end + (rest.len() - rest.trim_start().len()) + 2 } else { end };
        let src = self.src[from..end].to_string();
        if let Elem::Index(i) = elem {
            t.indexes[i].number = crate::alter::number_in(&src);
        }
        t.elements.push((elem, src));
        Ok(())
    }

    /// ALTER TABLE: None when it holds an action nadb does not run (the
    /// statement is then read as Other("ALTER"), as before).
    fn alter_table(&mut self) -> R<Option<AlterTable>> {
        self.own = true;
        let name = self.table_name()?;
        let mut actions = Vec::new();
        loop {
            let a = if self.eat_kw("ADD") {
                let column = self.eat_kw("COLUMN") || !(self.is_kw("PRIMARY") || self.is_kw("UNIQUE") || self.is_kw("KEY") || self.is_kw("INDEX") || self.is_kw("CONSTRAINT") || self.is_kw("FOREIGN") || self.is_kw("CHECK") || self.is_kw("FULLTEXT") || self.is_kw("SPATIAL"));
                if column && self.eat_sym("(") {
                    // ADD (a INT, b INT, KEY (a)): one after another.
                    loop {
                        let mut def = CreateTable::empty(name.clone());
                        self.element(&mut def)?;
                        actions.push(if def.columns.len() == 1 { AlterAction::Column { old: None, def: Box::new(def), place: Place::Keep } } else { AlterAction::Add(Box::new(def)) });
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                    self.expect_sym(")")?;
                    if !self.eat_sym(",") {
                        break;
                    }
                    continue;
                }
                let mut def = CreateTable::empty(name.clone());
                self.element(&mut def)?;
                if column {
                    if def.columns.len() != 1 {
                        return Ok(None);
                    }
                    AlterAction::Column { old: None, def: Box::new(def), place: self.place()? }
                } else {
                    AlterAction::Add(Box::new(def))
                }
            } else if self.is_kw("MODIFY") || self.is_kw("CHANGE") {
                let change = self.is_kw("CHANGE");
                self.bump();
                self.eat_kw("COLUMN");
                let old = if change { Some(self.ident()?) } else { None };
                let mut def = CreateTable::empty(name.clone());
                self.element(&mut def)?;
                if def.columns.len() != 1 {
                    return Ok(None);
                }
                let old = old.unwrap_or_else(|| def.columns[0].name.clone());
                AlterAction::Column { old: Some(old), def: Box::new(def), place: self.place()? }
            } else if self.eat_kw("DROP") {
                if self.eat_kw("PRIMARY") {
                    self.expect_kw("KEY")?;
                    AlterAction::DropPrimary
                } else if self.eat_kw("INDEX") || self.eat_kw("KEY") {
                    AlterAction::DropIndex(self.ident()?)
                } else if self.eat_kw("FOREIGN") {
                    self.expect_kw("KEY")?;
                    AlterAction::DropForeignKey(self.ident()?)
                } else if self.eat_kw("CONSTRAINT") {
                    AlterAction::DropConstraint(self.ident()?)
                } else if self.eat_kw("CHECK") {
                    AlterAction::DropCheck(self.ident()?)
                } else {
                    self.eat_kw("COLUMN");
                    AlterAction::DropColumn(self.ident()?)
                }
            } else if self.eat_kw("RENAME") {
                if self.eat_kw("COLUMN") {
                    let from = self.ident()?;
                    self.expect_kw("TO")?;
                    AlterAction::RenameColumn { from, to: self.ident()? }
                } else if self.eat_kw("INDEX") || self.eat_kw("KEY") {
                    let from = self.ident()?;
                    self.expect_kw("TO")?;
                    AlterAction::RenameIndex { from, to: self.ident()? }
                } else {
                    if !self.eat_kw("TO") {
                        self.eat_kw("AS");
                    }
                    AlterAction::RenameTable(self.table_name()?)
                }
            } else if self.is_kw("ALTER") && (self.is_kw_at(1, "CHECK") || self.is_kw_at(1, "CONSTRAINT")) {
                self.bump();
                let check = self.eat_kw("CHECK");
                if !check {
                    self.bump();
                }
                let name = self.ident()?;
                let enforced = !self.eat_kw("NOT");
                self.expect_kw("ENFORCED")?;
                AlterAction::Enforce { check, name, enforced }
            } else if self.is_kw("ALTER") && self.is_kw_at(1, "INDEX") {
                self.bump();
                self.bump();
                let name = self.ident()?;
                let visible = self.eat_kw("VISIBLE");
                if !visible {
                    self.expect_kw("INVISIBLE")?;
                }
                AlterAction::ShowIndex { name, visible }
            } else if self.is_kw("ALTER") && !self.is_kw_at(1, "CHECK") && !self.is_kw_at(1, "CONSTRAINT") {
                self.bump();
                self.eat_kw("COLUMN");
                let column = self.ident()?;
                if self.eat_kw("DROP") {
                    self.expect_kw("DEFAULT")?;
                    AlterAction::Default { column, value: None }
                } else if self.eat_kw("SET") && self.eat_kw("DEFAULT") {
                    // The value as written: a literal (signed), or (expr).
                    let from = self.pos();
                    if self.eat_sym("(") {
                        let mut depth = 1;
                        while depth > 0 {
                            match self.peek() {
                                Tok::End => return self.err("unclosed ( in SET DEFAULT"),
                                Tok::Sym("(") => depth += 1,
                                Tok::Sym(")") => depth -= 1,
                                _ => {}
                            }
                            self.bump();
                        }
                    } else {
                        if matches!(self.peek(), Tok::Sym("-") | Tok::Sym("+")) {
                            self.bump();
                        }
                        if matches!(self.peek(), Tok::End | Tok::Sym(";") | Tok::Sym(",")) {
                            return self.err("SET DEFAULT needs a value");
                        }
                        self.bump();
                    }
                    let end = self.toks[self.p - 1].end;
                    AlterAction::Default { column, value: Some(self.src[from..end].to_string()) }
                } else {
                    return Ok(None); // SET VISIBLE / INVISIBLE: not yet
                }
            } else if self.eat_kw("ALGORITHM") {
                self.eat_sym("=");
                let w = self.ident()?;
                if w.eq_ignore_ascii_case("COPY") {
                    AlterAction::ByCopy
                } else {
                    AlterAction::Hint((!["DEFAULT", "INSTANT", "INPLACE"].iter().any(|k| w.eq_ignore_ascii_case(k))).then(|| format!("Unknown ALGORITHM '{}'", w)))
                }
            } else if self.eat_kw("LOCK") {
                self.eat_sym("=");
                let w = self.ident()?;
                AlterAction::Hint((!["DEFAULT", "NONE", "SHARED", "EXCLUSIVE"].iter().any(|k| w.eq_ignore_ascii_case(k))).then(|| format!("Unknown LOCK type '{}'", w)))
            } else if self.eat_kw("FORCE") {
                AlterAction::Force
            } else if self.is_kw("CONVERT") && self.is_kw_at(1, "TO") {
                self.bump();
                self.bump();
                if self.eat_kw("CHARACTER") {
                    self.expect_kw("SET")?;
                } else {
                    self.expect_kw("CHARSET")?;
                }
                let charset = self.ident()?;
                let collate = if self.eat_kw("COLLATE") { Some(self.ident()?) } else { None };
                AlterAction::Convert { charset, collate }
            } else if let Some((k, v)) = self.alter_option()? {
                AlterAction::TableOption(k, v)
            } else {
                return Ok(None);
            };
            actions.push(a);
            // (Table options may follow one another without a comma.)
            if !self.eat_sym(",") && !self.option_next() {
                break;
            }
        }
        if !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
            return Ok(None);
        }
        Ok(Some(AlterTable { name, index_stmt: false, actions }))
    }

    /// Does a table option start here (ALTER TABLE t ENGINE=... COMMENT=...)?
    fn option_next(&self) -> bool {
        const KEYS: &[&str] = &["ENGINE", "COMMENT", "AUTO_INCREMENT", "ROW_FORMAT", "CHARSET", "CHARACTER", "COLLATE", "DEFAULT", "STATS_PERSISTENT", "STATS_AUTO_RECALC", "STATS_SAMPLE_PAGES", "KEY_BLOCK_SIZE", "PACK_KEYS", "CHECKSUM", "DELAY_KEY_WRITE", "AVG_ROW_LENGTH", "MAX_ROWS", "MIN_ROWS", "COMPRESSION", "ENCRYPTION", "ALGORITHM", "LOCK", "FORCE"];
        KEYS.iter().any(|k| self.is_kw(k)) && !(self.is_kw("CHARACTER") && !self.is_kw_at(1, "SET"))
    }

    /// One table option of an ALTER TABLE, its key as CREATE TABLE keeps it
    /// (DEFAULT CHARSET, COLLATE, ...); None: not one.
    fn alter_option(&mut self) -> R<Option<(String, OptVal)>> {
        if !self.option_next() || self.is_kw("ALGORITHM") || self.is_kw("LOCK") || self.is_kw("FORCE") {
            return Ok(None);
        }
        let mut key = self.ident()?.to_ascii_uppercase();
        if key == "DEFAULT" {
            key = self.ident()?.to_ascii_uppercase();
        }
        if key == "CHARACTER" {
            self.expect_kw("SET")?;
            key = "CHARSET".into();
        }
        let key = match key.as_str() {
            "CHARSET" => "DEFAULT CHARSET".to_string(),
            _ => key,
        };
        self.eat_sym("=");
        let val = match self.bump() {
            Tok::Str(s) => OptVal::Str(s),
            Tok::Word(w) | Tok::Quoted(w) | Tok::Num(w) => OptVal::Word(w),
            _ => {
                self.p -= 1;
                return self.err("expected a table option value");
            }
        };
        Ok(Some((key, val)))
    }

    /// CREATE [UNIQUE] INDEX n ON t (...) and DROP INDEX n ON t, as the ALTER
    /// TABLE they are. None: not such a statement.
    fn index_stmt(&mut self) -> R<Option<AlterTable>> {
        let drop = self.is_kw("DROP");
        let kind = ["UNIQUE", "FULLTEXT", "SPATIAL"].into_iter().find(|k| !drop && self.is_kw_at(1, k));
        if !(drop || self.is_kw("CREATE")) || !self.is_kw_at(1 + kind.is_some() as usize, "INDEX") {
            return Ok(None);
        }
        (0..2 + kind.is_some() as usize).for_each(|_| { self.bump(); });
        let index = self.ident()?;
        let (mut using, mut copy) = (String::new(), false);
        if !drop && self.eat_kw("USING") {
            using = format!(" USING {}", self.ident()?);
        }
        self.expect_kw("ON")?;
        let name = self.table_name()?;
        let from = self.pos();
        let mut end = from;
        while !matches!(self.peek(), Tok::Sym(";") | Tok::End) {
            // ALGORITHM and LOCK say how, not what.
            if self.is_kw("ALGORITHM") || self.is_kw("LOCK") {
                let how = self.is_kw("ALGORITHM");
                self.bump();
                self.eat_sym("=");
                copy |= self.ident()?.eq_ignore_ascii_case("COPY") && how;
                continue;
            }
            self.bump();
            end = self.toks[self.p - 1].end;
        }
        let rest = &self.src[from..end];
        let action = if drop {
            if !rest.is_empty() {
                return self.err("DROP INDEX name ON table");
            }
            AlterAction::DropIndex(index)
        } else {
            let text = format!("{} INDEX `{}` {}{}", kind.unwrap_or(""), index.replace('`', "``"), rest, using);
            let mut p = Parser::new(text.trim_start())?;
            let mut def = CreateTable::empty(name.clone());
            p.own = true;
            p.element(&mut def)?;
            if def.indexes.len() != 1 || !matches!(p.peek(), Tok::End) {
                return self.err("CREATE INDEX name ON table (columns)");
            }
            AlterAction::Add(Box::new(def))
        };
        Ok(Some(AlterTable { name, index_stmt: true, actions: if copy { vec![action, AlterAction::ByCopy] } else { vec![action] } }))
    }

    fn place(&mut self) -> R<Place> {
        Ok(if self.eat_kw("FIRST") {
            Place::First
        } else if self.eat_kw("AFTER") {
            Place::After(self.ident()?)
        } else {
            Place::Keep
        })
    }

    fn name_list(&mut self) -> R<Vec<String>> {
        self.expect_sym("(")?;
        let mut v = vec![self.ident()?];
        while self.eat_sym(",") {
            v.push(self.ident()?);
        }
        self.expect_sym(")")?;
        Ok(v)
    }

    fn table_element(&mut self, t: &mut CreateTable) -> R<()> {
        let mut cname = None;
        if self.is_kw("CONSTRAINT") {
            self.bump();
            if !self.is_kw("PRIMARY") && !self.is_kw("UNIQUE") && !self.is_kw("FOREIGN") && !self.is_kw("CHECK") {
                cname = Some(self.ident()?);
            }
        }
        let kind = if self.is_kw("PRIMARY") {
            self.bump();
            self.expect_kw("KEY")?;
            Some(IndexKind::Primary)
        } else if self.is_kw("UNIQUE") {
            self.bump();
            let _ = self.eat_kw("KEY") || self.eat_kw("INDEX");
            Some(IndexKind::Unique)
        } else if self.is_kw("FULLTEXT") || self.is_kw("SPATIAL") {
            let k = if self.is_kw("FULLTEXT") { IndexKind::Fulltext } else { IndexKind::Spatial };
            self.bump();
            let _ = self.eat_kw("KEY") || self.eat_kw("INDEX");
            Some(k)
        } else if (self.is_kw("KEY") || self.is_kw("INDEX")) && !matches!(self.peek_at(1), Tok::Word(w) if is_type_word(w)) {
            self.bump();
            Some(IndexKind::Plain)
        } else {
            None
        };
        if let Some(kind) = kind {
            let mut idx = Index { kind, name: cname, parts: vec![], using: None, comment: None, invisible: false, number: None };
            if kind != IndexKind::Primary && !matches!(self.peek(), Tok::Sym("(")) && !self.is_kw("USING") {
                idx.name = Some(self.ident()?);
            }
            if self.eat_kw("USING") {
                idx.using = Some(self.ident()?.to_ascii_uppercase());
            }
            self.expect_sym("(")?;
            loop {
                let mut part = IndexPart { column: None, expr: None, src: None, prefix: None, desc: false };
                if self.eat_sym("(") {
                    let from = self.toks[self.p].start;
                    part.expr = Some(self.expr()?);
                    part.src = Some(crate::lexer::whole(&self.src[from..self.toks[self.p - 1].end]));
                    self.expect_sym(")")?;
                } else {
                    part.column = Some(self.ident()?);
                    if self.eat_sym("(") {
                        part.prefix = Some(self.number()?);
                        self.expect_sym(")")?;
                    }
                }
                if self.eat_kw("DESC") {
                    part.desc = true;
                } else {
                    self.eat_kw("ASC");
                }
                idx.parts.push(part);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
            loop {
                if self.eat_kw("USING") {
                    idx.using = Some(self.ident()?.to_ascii_uppercase());
                } else if self.eat_kw("COMMENT") {
                    idx.comment = Some(self.string()?);
                } else if self.eat_kw("INVISIBLE") {
                    idx.invisible = true;
                } else if self.eat_kw("VISIBLE") {
                } else {
                    break;
                }
            }
            t.indexes.push(idx);
            return Ok(());
        }
        if self.eat_kw("FOREIGN") {
            self.expect_kw("KEY")?;
            if !matches!(self.peek(), Tok::Sym("(")) {
                let n = self.ident()?;
                cname = cname.or(Some(n));
            }
            let columns = self.name_list()?;
            self.expect_kw("REFERENCES")?;
            let ref_table = self.referenced_table_name()?;
            let ref_columns = self.name_list()?;
            let mut fk = ForeignKey { name: cname, columns, ref_table, ref_columns, on_delete: None, on_update: None };
            while self.eat_kw("ON") {
                let del = if self.eat_kw("DELETE") {
                    true
                } else {
                    self.expect_kw("UPDATE")?;
                    false
                };
                let a = self.fk_action()?;
                if del {
                    fk.on_delete = Some(a);
                } else {
                    fk.on_update = Some(a);
                }
            }
            t.foreign_keys.push(fk);
            return Ok(());
        }
        if self.is_kw("CHECK") {
            let c = self.check(cname, None)?;
            t.checks.push(c);
            return Ok(());
        }
        let c = self.column(&mut t.checks)?;
        t.columns.push(c);
        Ok(())
    }

    /// `CHECK (expr) [[NOT] ENFORCED]`.
    fn check(&mut self, name: Option<String>, column: Option<String>) -> R<Check> {
        self.expect_kw("CHECK")?;
        self.expect_sym("(")?;
        let from = self.pos();
        let expr = self.expr()?;
        let src = crate::lexer::whole(&self.src[from..self.toks[self.p - 1].end]);
        self.expect_sym(")")?;
        let enforced = if self.is_kw("NOT") && self.is_kw_at(1, "ENFORCED") {
            self.bump();
            self.bump();
            false
        } else {
            self.eat_kw("ENFORCED");
            true
        };
        Ok(Check { name, expr, src, enforced, column })
    }

    fn fk_action(&mut self) -> R<FkAction> {
        Ok(if self.eat_kw("CASCADE") {
            FkAction::Cascade
        } else if self.eat_kw("RESTRICT") {
            FkAction::Restrict
        } else if self.eat_kw("SET") {
            if self.eat_kw("NULL") {
                FkAction::SetNull
            } else {
                self.expect_kw("DEFAULT")?;
                FkAction::SetDefault
            }
        } else {
            self.expect_kw("NO")?;
            self.expect_kw("ACTION")?;
            FkAction::NoAction
        })
    }

    pub fn data_type(&mut self) -> R<Type> {
        let word = match self.bump() {
            Tok::Word(w) => w,
            _ => {
                self.p -= 1;
                return self.err("expected a type");
            }
        };
        let lw = word.to_ascii_lowercase();
        let (base, name) = match lw.as_str() {
            "int1" => (Base::TinyInt, "tinyint".into()),
            "int2" => (Base::SmallInt, "smallint".into()),
            "int3" | "middleint" => (Base::MediumInt, "mediumint".into()),
            "int4" => (Base::Int, "int".into()),
            "int8" | "serial" => (Base::BigInt, "bigint".into()),
            "float4" => (Base::Float, "float".into()),
            "float8" => (Base::Double, "double".into()),
            "nchar" | "national" | "character" => {
                if lw == "national" && !(self.eat_kw("CHAR") || self.eat_kw("CHARACTER")) {
                    self.expect_kw("VARCHAR")?;
                    (Base::Varchar, "varchar".into())
                } else if self.eat_kw("VARYING") || lw == "nchar" && self.eat_kw("VARCHAR") {
                    (Base::Varchar, "varchar".into())
                } else {
                    (Base::Char, "char".into())
                }
            }
            "nvarchar" => (Base::Varchar, "varchar".into()),
            "long" => {
                if self.eat_kw("VARBINARY") {
                    (Base::MediumBlob, "mediumblob".into())
                } else {
                    if self.eat_kw("CHAR") || self.eat_kw("CHARACTER") {
                        self.expect_kw("VARYING")?;
                    } else {
                        self.eat_kw("VARCHAR");
                    }
                    (Base::MediumText, "mediumtext".into())
                }
            }
            "tinyint" => (Base::TinyInt, lw.clone()),
            "bool" | "boolean" => (Base::TinyInt, "tinyint".into()),
            "smallint" => (Base::SmallInt, lw.clone()),
            "mediumint" => (Base::MediumInt, lw.clone()),
            "int" | "integer" => (Base::Int, "int".into()),
            "bigint" => (Base::BigInt, lw.clone()),
            "decimal" | "numeric" | "dec" | "fixed" => (Base::Decimal, "decimal".into()),
            "float" => (Base::Float, lw.clone()),
            "double" | "real" => {
                self.eat_kw("PRECISION");
                (Base::Double, "double".into())
            }
            "bit" => (Base::Bit, lw.clone()),
            "char" if self.eat_kw("VARYING") => (Base::Varchar, "varchar".into()),
            "char" => (Base::Char, lw.clone()),
            "varchar" => (Base::Varchar, lw.clone()),
            "binary" => (Base::Binary, lw.clone()),
            "varbinary" => (Base::Varbinary, lw.clone()),
            "tinytext" => (Base::TinyText, lw.clone()),
            "text" => (Base::Text, lw.clone()),
            "mediumtext" => (Base::MediumText, lw.clone()),
            "longtext" => (Base::LongText, lw.clone()),
            "tinyblob" => (Base::TinyBlob, lw.clone()),
            "blob" => (Base::Blob, lw.clone()),
            "mediumblob" => (Base::MediumBlob, lw.clone()),
            "longblob" => (Base::LongBlob, lw.clone()),
            "enum" => (Base::Enum, lw.clone()),
            "set" => (Base::Set, lw.clone()),
            "json" => (Base::Json, lw.clone()),
            "date" => (Base::Date, lw.clone()),
            "time" => (Base::Time, lw.clone()),
            "datetime" => (Base::Datetime, lw.clone()),
            "timestamp" => (Base::Timestamp, lw.clone()),
            "year" => (Base::Year, lw.clone()),
            _ => {
                self.p -= 1;
                return self.err(format!("unknown type {}", word));
            }
        };
        let mut ty = Type { base, name, args: vec![], members: vec![], unsigned: lw == "serial", zerofill: false };
        if self.eat_sym("(") {
            if matches!(base, Base::Enum | Base::Set) {
                loop {
                    // (MySQL keeps no spaces at their end.)
                    ty.members.push(self.string()?.trim_end_matches(' ').to_string());
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            } else {
                loop {
                    ty.args.push(self.number()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            self.expect_sym(")")?;
        } else if lw.starts_with("bool") {
            ty.args.push(1); // TINYINT(1)
        }
        loop {
            if self.eat_kw("UNSIGNED") {
                ty.unsigned = true;
            } else if self.eat_kw("SIGNED") {
            } else if self.eat_kw("ZEROFILL") {
                (ty.zerofill, ty.unsigned) = (true, true);
            } else {
                break;
            }
        }
        Ok(ty)
    }

    /// A column; the CHECKs behind it go to `checks`.
    fn column(&mut self, checks: &mut Vec<Check>) -> R<Column> {
        let name = self.ident()?;
        let first = match self.peek() {
            Tok::Word(w) => w.to_ascii_uppercase(),
            _ => String::new(),
        };
        let mut ty = self.data_type()?;
        // CHAR(3) BYTE is BINARY(3).
        if matches!(ty.base, Base::Char | Base::Varchar) && self.eat_kw("BYTE") {
            (ty.base, ty.name) = if ty.base == Base::Char { (Base::Binary, "binary".into()) } else { (Base::Varbinary, "varbinary".into()) };
        }
        let mut c = Column {
            name,
            ty,
            charset: None,
            collate: None,
            generated: None,
            null: None,
            default: None,
            on_update: None,
            auto_increment: false,
            comment: None,
            inline_primary: false,
            inline_unique: false,
            not_yet: None,
        };
        if matches!(first.as_str(), "NCHAR" | "NVARCHAR" | "NATIONAL") {
            c.charset = Some("utf8mb3".into());
        }
        if first == "SERIAL" {
            (c.null, c.auto_increment, c.inline_unique) = (Some(false), true, true);
        }
        let mut binary = false;
        loop {
            if self.is_kw("CHARACTER") && self.is_kw_at(1, "SET") {
                self.bump();
                self.bump();
                c.charset = Some(self.ident()?);
            } else if self.eat_kw("CHARSET") {
                c.charset = Some(self.ident()?);
            } else if self.eat_kw("COLLATE") {
                c.collate = Some(self.ident()?);
            } else if self.eat_kw("NOT") {
                self.expect_kw("NULL")?;
                c.null = Some(false);
            } else if self.eat_kw("NULL") {
                c.null = Some(true);
            } else if self.eat_kw("DEFAULT") {
                c.default = Some(self.default_value()?);
            } else if self.is_kw("NO") && self.is_kw_at(1, "DEFAULT") {
                self.bump();
                self.bump();
                c.default = Some(Default::None);
            } else if self.eat_kw("ON") {
                self.expect_kw("UPDATE")?;
                match self.default_value()? {
                    Default::Keyword(k, p) => c.on_update = Some((k, p)),
                    _ => return self.err("ON UPDATE must be CURRENT_TIMESTAMP"),
                }
            } else if self.eat_kw("AUTO_INCREMENT") {
                c.auto_increment = true;
            } else if self.eat_kw("COMMENT") {
                c.comment = Some(self.string()?);
            } else if self.is_kw("GENERATED") || (self.is_kw("AS") && matches!(self.peek_at(1), Tok::Sym("("))) {
                if self.eat_kw("GENERATED") {
                    self.expect_kw("ALWAYS")?;
                }
                self.expect_kw("AS")?;
                self.expect_sym("(")?;
                let e = self.expr()?;
                self.expect_sym(")")?;
                let stored = if self.eat_kw("STORED") || self.eat_kw("PERSISTENT") {
                    true
                } else {
                    self.eat_kw("VIRTUAL");
                    false
                };
                c.generated = Some((e, stored));
            } else if self.eat_kw("PRIMARY") {
                self.expect_kw("KEY")?;
                c.inline_primary = true;
            } else if self.eat_kw("UNIQUE") {
                self.eat_kw("KEY");
                c.inline_unique = true;
            } else if self.eat_kw("KEY") {
                c.inline_primary = true;
            } else if self.eat_kw("INVISIBLE") {
                c.not_yet = Some("an INVISIBLE column is not supported yet");
            } else if self.eat_kw("VISIBLE") {
            } else if self.eat_kw("SERIAL") {
                // SERIAL DEFAULT VALUE
                self.expect_kw("DEFAULT")?;
                self.expect_kw("VALUE")?;
                (c.null, c.auto_increment, c.inline_unique) = (Some(false), true, true);
            } else if self.eat_kw("COLUMN_FORMAT") || self.eat_kw("STORAGE") {
                self.ident()?; // (Of NDB: InnoDB passes it over too.)
            } else if self.eat_kw("ASCII") {
                c.charset = Some("latin1".into());
            } else if self.eat_kw("UNICODE") {
                c.charset = Some("ucs2".into());
            } else if self.eat_kw("BINARY") {
                // CHAR(36) BINARY: the _bin collation of its character set.
                binary = true;
            } else if self.is_kw("CHECK") || self.is_kw("CONSTRAINT") {
                let name = if self.eat_kw("CONSTRAINT") && !self.is_kw("CHECK") { Some(self.ident()?) } else { None };
                checks.push(self.check(name, Some(c.name.clone()))?);
            } else if self.eat_kw("SRID") {
                self.number()?;
            } else {
                break;
            }
        }
        // TEXT(100), BLOB(100): the smallest type that holds so much.
        if let (Base::Text | Base::Blob, Some(&n)) = (c.ty.base, c.ty.args.first()) {
            let wide = match c.charset.as_deref() {
                _ if c.ty.base == Base::Blob => 1,
                Some(s) if s.eq_ignore_ascii_case("utf8") || s.eq_ignore_ascii_case("utf8mb3") => 3,
                Some(s) if s.eq_ignore_ascii_case("latin1") || s.eq_ignore_ascii_case("ascii") => 1,
                _ => 4,
            };
            let (i, size) = match u64::from(n) * wide {
                0..=255 => (0, "tiny"),
                256..=65_535 => (1, ""),
                65_536..=16_777_215 => (2, "medium"),
                _ => (3, "long"),
            };
            let blob = c.ty.base == Base::Blob;
            c.ty.base = if blob { [Base::TinyBlob, Base::Blob, Base::MediumBlob, Base::LongBlob][i] } else { [Base::TinyText, Base::Text, Base::MediumText, Base::LongText][i] };
            c.ty.name = format!("{}{}", size, if blob { "blob" } else { "text" });
            c.ty.args.clear();
        }
        if binary && c.collate.is_none() {
            // (Without a character set: the table's, see describe.rs.)
            c.collate = Some(format!("{}_bin", c.charset.as_deref().unwrap_or("")));
        }
        Ok(c)
    }

    fn default_value(&mut self) -> R<Default> {
        if self.eat_sym("(") {
            let e = self.expr()?;
            self.expect_sym(")")?;
            return Ok(Default::Expr(e));
        }
        if let Tok::Word(w) = self.peek().clone() {
            let u = w.to_ascii_uppercase();
            if matches!(u.as_str(), "CURRENT_TIMESTAMP" | "NOW" | "LOCALTIME" | "LOCALTIMESTAMP" | "CURRENT_DATE" | "CURDATE") {
                self.bump();
                let mut prec = None;
                if self.eat_sym("(") {
                    if !matches!(self.peek(), Tok::Sym(")")) {
                        prec = Some(self.number()?);
                    }
                    self.expect_sym(")")?;
                }
                return Ok(Default::Keyword(u, prec));
            }
        }
        Ok(Default::Value(self.literal()?))
    }

    fn literal(&mut self) -> R<Lit> {
        if let Some(cs) = self.introduced() {
            self.bump();
            let bytes = match self.literal()? {
                Lit::Str(t) => t.into_bytes(),
                Lit::Num(n) => crate::value::hex_bytes(&n),
                _ => Vec::new(),
            };
            return match crate::value::Charset::decode(&cs, bytes) {
                Ok(l) => Ok(l),
                Err(e) => {
                    self.p -= 1;
                    self.err(&e)
                }
            };
        }
        let neg = self.eat_sym("-");
        if !neg {
            self.eat_sym("+");
        }
        Ok(match self.bump() {
            Tok::Num(n) if n.parse::<f64>().is_ok_and(f64::is_infinite) => return self.err(&format!("Illegal double '{}' value found during parsing", n)),
            Tok::Num(n) => Lit::Num(if neg { format!("-{}", n) } else { n }),
            Tok::Str(s) if !neg => self.param(self.p - 1).unwrap_or(Lit::Str(s)),
            Tok::Word(w) if !neg && w.eq_ignore_ascii_case("NULL") => Lit::Null,
            Tok::Word(w) if !neg && w.eq_ignore_ascii_case("TRUE") => Lit::Bool(true),
            Tok::Word(w) if !neg && w.eq_ignore_ascii_case("FALSE") => Lit::Bool(false),
            // X'0A0B', b'0101'
            Tok::Word(w) if !neg && matches!(self.peek(), Tok::Str(_)) && ["x", "b"].iter().any(|k| w.eq_ignore_ascii_case(k)) => {
                let s = self.string()?;
                if w.eq_ignore_ascii_case("x") {
                    // Bytes, like 0x...: as a string, bytes that are not
                    // UTF-8 were lost (review: binary data round trip).
                    let h = if s.len() % 2 == 1 { format!("0{}", s) } else { s };
                    if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
                        return self.err("X'...' holds only hexadecimal digits");
                    }
                    Lit::Num(format!("0x{}", h))
                } else {
                    // (It was the text '0101'.)
                    if !s.bytes().all(|c| matches!(c, b'0' | b'1')) {
                        return self.err("b'...' holds only 0 and 1");
                    }
                    let bits = format!("{}{}", "0".repeat((8 - s.len() % 8) % 8), s);
                    Lit::Num(format!("0x{}", bits.as_bytes().chunks(4).map(|c| char::from_digit(c.iter().fold(0, |n, b| n * 2 + u32::from(b - b'0')), 16).unwrap()).collect::<String>()))
                }
            }
            _ => {
                self.p -= 1;
                return self.err("expected a value");
            }
        })
    }

    // ---- INSERT ----

    fn insert(&mut self) -> R<Insert> {
        let replace = self.eat_kw("REPLACE");
        if !replace {
            self.expect_kw("INSERT")?;
        }
        let mut ignore = false;
        loop {
            if self.eat_kw("IGNORE") {
                ignore = true;
            } else if self.eat_kw("LOW_PRIORITY") || self.eat_kw("DELAYED") || self.eat_kw("HIGH_PRIORITY") {
            } else {
                break;
            }
        }
        self.eat_kw("INTO");
        let table = self.table_name()?;
        let paren_select = |p: &Self| matches!(p.peek(), Tok::Sym("(")) && (p.sel_at(1) || matches!(p.peek_at(1), Tok::Sym("(")));
        let columns = if matches!(self.peek(), Tok::Sym("(")) && matches!(self.peek_at(1), Tok::Sym(")")) {
            // INSERT INTO t () VALUES (): no columns named.
            self.bump();
            self.bump();
            Some(Vec::new())
        } else if matches!(self.peek(), Tok::Sym("(")) && !paren_select(self) {
            self.bump();
            let mut v = vec![self.insert_column(&table)?];
            while self.eat_sym(",") {
                v.push(self.insert_column(&table)?);
            }
            self.expect_sym(")")?;
            Some(v)
        } else {
            None
        };
        let mut rows = Vec::new();
        let mut select = None;
        let mut columns = columns;
        let set = columns.is_none() && self.eat_kw("SET");
        let values = self.is_kw("VALUES");
        // VALUES ROW(...), ROW(...).
        let worded = values && self.is_kw_at(1, "ROW");
        if set {
            let (names, row) = self.insert_set(&table)?;
            columns = Some(names);
            rows.push(row);
        } else if !values && self.sel_at(0) || paren_select(self) {
            // INSERT ... SELECT (ON DUPLICATE KEY after it, as MySQL).
            select = Some(Box::new(self.select()?));
        } else if !self.eat_kw("VALUES") {
            self.expect_kw("VALUE")?;
        }
        while select.is_none() && !set {
            if worded {
                self.expect_kw("ROW")?;
            }
            self.expect_sym("(")?;
            let mut row = Vec::new();
            if !matches!(self.peek(), Tok::Sym(")")) {
                // (As the row before, not as many as there are columns: short
                // rows under a long list of names took all the memory.)
                row.reserve(rows.last().map_or(0, |r: &Vec<Expr>| r.len()));
                loop {
                    row.push(match self.plain_value() {
                        Some(v) => v,
                        // (A value alone: its character set says no more. Dumps
                        // write _binary'...' for each.)
                        None if self.introduced().is_some() && matches!(self.peek_at(1), Tok::Str(_)) && matches!(self.peek_at(2), Tok::Sym("," | ")")) => Expr::Lit(self.literal()?),
                        None => self.expr()?,
                    });
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            self.expect_sym(")")?;
            rows.push(row);
            if !self.eat_sym(",") {
                break;
            }
        }
        // VALUES (...) AS new [(a, b)]: MySQL 8.0.19's name for the row
        // being inserted, read as VALUES(col) (which it replaces).
        let mut alias: Option<(String, Option<Vec<String>>)> = None;
        if select.is_none() && self.eat_kw("AS") {
            let name = self.table()?;
            let cols = if matches!(self.peek(), Tok::Sym("(")) { Some(self.name_list()?) } else { None };
            alias = Some((name, cols));
        }
        let (mut on_duplicate, mut named) = (Vec::new(), Vec::new());
        if self.eat_kw("ON") {
            self.expect_kw("DUPLICATE")?;
            self.expect_kw("KEY")?;
            self.expect_kw("UPDATE")?;
            loop {
                let mut path = vec![self.ident()?];
                while path.len() < 3 && self.eat_sym(".") {
                    path.push(self.ident()?);
                }
                let c = path[path.len() - 1].clone();
                if path.len() > 1 {
                    named.push(path);
                }
                self.expect_sym("=")?;
                on_duplicate.push((c, self.expr()?));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let subqueries = rows.iter().flatten().chain(on_duplicate.iter().map(|(_, e)| e)).any(crate::query::has_subquery);
        Ok(Insert { table, columns, rows, replace, ignore, on_duplicate, select, row_alias: alias, named, subqueries })
    }

    /// `[[database.]table.]column` of the table of an INSERT.
    /// A number, a text or NULL that is all of a value in VALUES (...), as
    /// `expr` reads it: going down through every operator for each of the
    /// millions in a dump took half of its load.
    fn plain_value(&mut self) -> Option<Expr> {
        let neg = matches!(self.peek(), Tok::Sym("-"));
        let at = self.p + usize::from(neg);
        if !matches!(self.toks.get(at + 1)?.tok, Tok::Sym("," | ")")) {
            return None;
        }
        let param = self.param(at);
        let v = match &mut self.toks[at].tok {
            Tok::Str(_) if !neg && param.is_some() => param?,
            // (Too large a number, and -0x1F, are `expr`'s.)
            Tok::Num(n) if n.len() < 40 && n.bytes().all(|b| b.is_ascii_digit() || b == b'.') => Lit::Num(if neg { format!("-{}", n) } else { std::mem::take(n) }),
            Tok::Str(s) if !neg => Lit::Str(std::mem::take(s)),
            Tok::Word(w) if !neg && w.eq_ignore_ascii_case("NULL") => Lit::Null,
            _ => return None,
        };
        self.p = at + 1;
        self.height = self.height.max(1 + usize::from(neg));
        Some(Expr::Lit(v))
    }

    /// The parameter that token `i` is, if it is one.
    fn param(&self, i: usize) -> Option<Lit> {
        self.params.binary_search(&self.toks[i].start).ok().map(Lit::Param)
    }

    fn insert_column(&mut self, table: &str) -> R<String> {
        let mut path = vec![self.ident()?];
        while path.len() < 3 && self.eat_sym(".") {
            path.push(self.ident()?);
        }
        let (db, short) = table.split_once('.').map_or((self.db.as_deref(), table), |(d, t)| (Some(d), t));
        let ok = match &path[..] {
            [d, t, _] => t == short && db.is_none_or(|x| x == d),
            [t, _] => t == short,
            _ => true,
        };
        if !ok {
            return Err(ParseError { pos: NOWHERE, msg: format!("Unknown column '{}' in 'field list'", path.join(".")) });
        }
        Ok(path.pop().expect("one"))
    }

    /// `INSERT ... SET a = 1, b = DEFAULT`: the columns and the row.
    fn insert_set(&mut self, table: &str) -> R<(Vec<String>, Vec<Expr>)> {
        let (mut names, mut row) = (Vec::new(), Vec::new());
        loop {
            let name = self.insert_column(table)?;
            if !self.eat_sym(":=") {
                self.expect_sym("=")?;
            }
            names.push(name);
            row.push(self.expr()?);
            if !self.eat_sym(",") {
                return Ok((names, row));
            }
        }
    }

    // ---- expressions (precedence climbing, MySQL order) ----

    pub fn expr(&mut self) -> R<Expr> {
        let (e, h) = self.measured(|p| p.nested(Self::expr_or))?;
        // One more for what it is an operand of (a function, IN, CASE, ...).
        self.tall(h + 1)?;
        Ok(e)
    }
    fn expr_or(&mut self) -> R<Expr> {
        self.chain("or", ("OR", "||"), Self::expr_xor)
    }
    fn expr_xor(&mut self) -> R<Expr> {
        self.chain("xor", ("XOR", ""), Self::expr_and)
    }
    fn expr_and(&mut self) -> R<Expr> {
        self.chain("and", ("AND", "&&"), Self::expr_not)
    }
    fn expr_not(&mut self) -> R<Expr> {
        if self.eat_kw("NOT") {
            return Ok(Expr::Unary("not", Box::new(self.prefixed(Self::expr_not)?)));
        }
        self.expr_cmp()
    }
    /// The operand of a prefix operator.
    fn prefixed(&mut self, next: fn(&mut Self) -> R<Expr>) -> R<Expr> {
        let (e, h) = self.measured(|p| p.nested(next))?;
        self.tall(h + 1)?;
        Ok(e)
    }
    fn expr_cmp(&mut self) -> R<Expr> {
        let mut l = self.predicate()?;
        let mut links = 0;
        loop {
            // Each turn wraps `l` once more.
            links += 1;
            self.tall(self.height + usize::from(links > 1))?;
            if let Tok::Sym(s) = *self.peek() {
                if matches!(s, "=" | "<=>" | ">=" | ">" | "<=" | "<" | "<>" | "!=") {
                    self.bump();
                    let op = if s == "!=" { "<>" } else { s };
                    if let Some(all) = self.quantifier(op)? {
                        l = self.quantified(op, l, all)?;
                        continue;
                    }
                    let r = self.predicate()?;
                    l = self.compared(op, l, r)?;
                    continue;
                }
            }
            if self.eat_kw("IS") {
                let not = self.eat_kw("NOT");
                let what = match self.bump() {
                    Tok::Word(w) if w.eq_ignore_ascii_case("NULL") || w.eq_ignore_ascii_case("UNKNOWN") => Lit::Null,
                    Tok::Word(w) if w.eq_ignore_ascii_case("TRUE") => Lit::Bool(true),
                    Tok::Word(w) if w.eq_ignore_ascii_case("FALSE") => Lit::Bool(false),
                    _ => {
                        self.p -= 1;
                        return self.err("expected NULL, TRUE or FALSE after IS");
                    }
                };
                l = Expr::Is { e: Box::new(l), what, not };
                continue;
            }
            return Ok(l);
        }
    }
    /// `x [NOT] IN / BETWEEN / LIKE / MEMBER OF`: bound tighter than = and <
    /// (a = b IN (1, 2) is a = (b IN (1, 2))).
    fn predicate(&mut self) -> R<Expr> {
        let l = self.expr_bitor()?;
        if self.is_kw("SOUNDS") && self.is_kw_at(1, "LIKE") {
            self.bump();
            self.bump();
            let r = self.expr_bitor()?;
            let of = |e| Box::new(Expr::Func("soundex".into(), vec![e]));
            return Ok(Expr::Binary("=".into(), of(l), of(r)));
        }
        let not = self.is_kw("NOT") && (self.is_kw_at(1, "IN") || self.is_kw_at(1, "BETWEEN") || self.is_kw_at(1, "LIKE") || self.is_kw_at(1, "REGEXP") || self.is_kw_at(1, "RLIKE"));
        if not {
            self.bump();
        }
        if not || ["IN", "BETWEEN", "LIKE", "MEMBER", "REGEXP", "RLIKE"].iter().any(|k| self.is_kw(k)) {
            self.tall(self.height + 1)?;
        }
        if self.eat_kw("IN") {
            self.expect_sym("(")?;
            if self.query_at(0) {
                let sel = self.subquery()?;
                self.expect_sym(")")?;
                return self.in_subquery(l, sel, not);
            }
            let mut list = vec![self.expr()?];
            while self.eat_sym(",") {
                list.push(self.expr()?);
            }
            self.expect_sym(")")?;
            self.in_list(l, list, not)
        } else if self.eat_kw("BETWEEN") {
            let lo = self.expr_bitor()?;
            self.expect_kw("AND")?;
            let hi = self.expr_bitor()?;
            Ok(Expr::Between { e: Box::new(l), lo: Box::new(lo), hi: Box::new(hi), not })
        } else if !not && self.is_kw("MEMBER") && (matches!(self.peek_at(1), Tok::Sym("(")) || matches!(self.peek_at(1), Tok::Word(w) if w.eq_ignore_ascii_case("OF"))) {
            self.bump();
            self.eat_kw("OF");
            self.expect_sym("(")?;
            let list = self.expr()?;
            self.expect_sym(")")?;
            Ok(Expr::Func(crate::jsonfn::MEMBER_OF.into(), vec![l, list]))
        } else if self.eat_kw("LIKE") {
            let mut pat = self.expr_bitor()?;
            if self.eat_kw("ESCAPE") {
                pat = self.escape(pat)?;
            }
            Ok(Expr::Like { e: Box::new(l), pat: Box::new(pat), not })
        } else if self.eat_kw("REGEXP") || self.eat_kw("RLIKE") {
            let pat = self.expr_bitor()?;
            let m = Expr::Func("regexp_like".into(), vec![l, pat]);
            Ok(if not { Expr::Unary("not", Box::new(m)) } else { m })
        } else if not {
            self.err("expected IN, BETWEEN, LIKE or REGEXP after NOT")
        } else {
            Ok(l)
        }
    }
    fn binary_level(&mut self, ops: &[&'static str], words: &[&str], next: fn(&mut Self) -> R<Expr>) -> R<Expr> {
        let (mut l, mut h) = self.measured(next)?;
        loop {
            let op = match self.peek() {
                Tok::Sym(s) if ops.contains(s) => s.to_string(),
                Tok::Word(w) if words.iter().any(|x| w.eq_ignore_ascii_case(x)) => w.to_ascii_lowercase(),
                _ => {
                    self.tall(h)?;
                    return Ok(l);
                }
            };
            self.bump();
            let (r, rh) = self.measured(next)?;
            h = h.max(rh) + 1;
            if h > MAX_HEIGHT {
                self.tall(h)?;
            }
            l = Expr::Binary(op, Box::new(l), Box::new(r));
        }
    }
    fn expr_bitor(&mut self) -> R<Expr> {
        self.binary_level(&["|"], &[], Self::expr_bitand)
    }
    fn expr_bitand(&mut self) -> R<Expr> {
        self.binary_level(&["&"], &[], Self::expr_shift)
    }
    fn expr_shift(&mut self) -> R<Expr> {
        self.binary_level(&["<<", ">>"], &[], Self::expr_add)
    }
    fn expr_add(&mut self) -> R<Expr> {
        // d + INTERVAL n unit is DATE_ADD(d, INTERVAL n unit).
        let is_interval = |e: &Expr| matches!(e, Expr::Func(n, _) if n == INTERVAL);
        let mut spine = Vec::new();
        let mut e = self.binary_level(&["+", "-"], &[], Self::expr_mul)?;
        loop {
            match e {
                Expr::Binary(op, a, b) if op == "+" || op == "-" => {
                    spine.push((op, b));
                    e = *a;
                }
                first => {
                    e = first;
                    break;
                }
            }
        }
        for (op, b) in spine.into_iter().rev() {
            let (date, iv) = if is_interval(&b) { (e, *b) } else if is_interval(&e) && op == "+" { (*b, e) } else {
                e = Expr::Binary(op, Box::new(e), b);
                continue;
            };
            let Expr::Func(_, mut args) = iv else { unreachable!() };
            args.insert(0, date);
            e = Expr::Func(if op == "+" { "date_add" } else { "date_sub" }.into(), args);
        }
        Ok(e)
    }
    fn expr_mul(&mut self) -> R<Expr> {
        self.binary_level(&["*", "/", "%"], &["DIV", "MOD"], Self::expr_xorbit)
    }
    fn expr_xorbit(&mut self) -> R<Expr> {
        self.binary_level(&["^"], &[], Self::expr_joined)
    }
    /// `||` as CONCAT() (sql_mode PIPES_AS_CONCAT: the port writes it so).
    fn expr_joined(&mut self) -> R<Expr> {
        let (first, mut h) = self.measured(Self::expr_unary)?;
        if !self.eat_sym("|\u{1}") {
            self.tall(h)?;
            return Ok(first);
        }
        let mut parts = vec![first];
        loop {
            let (e, eh) = self.measured(Self::expr_unary)?;
            parts.push(e);
            h = h.max(eh);
            if !self.eat_sym("|\u{1}") { break; }
        }
        self.tall(h + 1)?;
        Ok(Expr::Func("concat".into(), parts))
    }
    fn expr_unary(&mut self) -> R<Expr> {
        if self.eat_sym("-") {
            let e = self.prefixed(Self::expr_unary)?;
            // Fold -number into a literal so values stay values.
            if let (Expr::Lit(Lit::Num(n)), false) = (&e, crate::binfn::is_hex(&e)) {
                return Ok(Expr::Lit(Lit::Num(n.strip_prefix('-').map_or_else(|| format!("-{}", n), String::from))));
            }
            return Ok(Expr::Unary("-", Box::new(e)));
        }
        if self.eat_sym("+") {
            return self.prefixed(Self::expr_unary);
        }
        if self.eat_sym("~") {
            return Ok(Expr::Unary("~", Box::new(self.prefixed(Self::expr_unary)?)));
        }
        if self.eat_sym("!") {
            return Ok(Expr::Unary("not", Box::new(self.prefixed(Self::expr_unary)?)));
        }
        // BINARY x: CAST(x AS BINARY), as MySQL (deprecated there, still read).
        if self.is_kw("BINARY") && !matches!(self.peek_at(1), Tok::Sym(")" | "," | ";") | Tok::End) {
            self.bump();
            let e = self.prefixed(Self::expr_unary)?;
            return Ok(Expr::Cast { e: Box::new(e), ty: "binary".into() });
        }
        self.expr_postfix()
    }
    fn expr_postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        let mut links = 0;
        loop {
            links += 1;
            self.tall(self.height + usize::from(links > 1))?;
            if self.eat_sym("->") {
                e = Expr::Json { e: Box::new(e), path: self.string()?, unquote: false };
            } else if self.eat_sym("->>") {
                e = Expr::Json { e: Box::new(e), path: self.string()?, unquote: true };
            } else if self.eat_kw("COLLATE") {
                e = {
                    let c = self.ident()?;
                    if !crate::value::known_collation(&c) {
                        return self.err(format!("Unknown collation: '{}'", c));
                    }
                    if !crate::value::ordered(&c) {
                        return self.err(crate::value::not_ordered(&c));
                    }
                    Expr::Func("collate".into(), vec![e, Expr::Lit(Lit::Str(c))])
                };
            } else {
                return Ok(e);
            }
        }
    }
    fn primary(&mut self) -> R<Expr> {
        // A literal is taken before cloning the token (a large string was
        // copied here just to choose a branch).
        if matches!(self.peek(), Tok::Num(_) | Tok::Str(_)) {
            let mut l = self.literal()?;
            // ('a' 'b' is one text.)
            while let (Lit::Str(t), Tok::Str(more), None) = (&mut l, self.peek(), self.param(self.p)) {
                t.push_str(more);
                self.bump();
            }
            return Ok(Expr::Lit(l));
        }
        match self.peek().clone() {
            Tok::Num(_) | Tok::Str(_) => Ok(Expr::Lit(self.literal()?)),
            Tok::Sym("(") if self.query_at(1) => {
                self.bump();
                let sel = self.subquery()?;
                self.expect_sym(")")?;
                let e = Expr::Subquery(Box::new(sel));
                self.rows += rows::unread(&e);
                Ok(e)
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("EXISTS") && matches!(self.peek_at(1), Tok::Sym("(")) && self.query_at(2) => {
                self.bump();
                self.bump();
                let sel = self.subquery()?;
                self.expect_sym(")")?;
                Ok(Expr::Exists(Box::new(sel)))
            }
            Tok::Sym("(") => {
                self.bump();
                let e = self.expr()?;
                if self.eat_sym(",") {
                    // A row: what compares it takes it apart (rows.rs).
                    let mut items = vec![e];
                    loop {
                        items.push(self.expr()?);
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                    self.expect_sym(")")?;
                    self.rows += 1;
                    return Ok(Expr::Func("row".into(), items));
                }
                self.expect_sym(")")?;
                Ok(e)
            }
            // ROW(a, b): the same (ROW(a) is an error, as in MySQL).
            Tok::Word(w) if w.eq_ignore_ascii_case("ROW") && matches!(self.peek_at(1), Tok::Sym("(")) => {
                self.bump();
                let had = self.rows;
                let e = self.primary()?;
                if !matches!(&e, Expr::Func(n, _) if n == "row") || self.rows == had {
                    return self.err("ROW needs two values or more");
                }
                Ok(e)
            }
            Tok::Sym("*") => {
                self.bump();
                Ok(Expr::Star)
            }
            // ODBC's {d '2026-01-02'}, {t ...}, {ts ...}, {fn NOW()}.
            Tok::Sym("{") => {
                self.bump();
                let what = self.ident()?.to_ascii_lowercase();
                let e = match (what.as_str(), self.peek().clone()) {
                    ("d" | "t" | "ts", Tok::Str(t)) => {
                        self.bump();
                        let ty = crate::dates::literal_type(match what.as_str() { "d" => "DATE", "t" => "TIME", _ => "TIMESTAMP" }, &t).or_else(|e| self.err(&e))?;
                        Expr::Cast { e: Box::new(Expr::Lit(Lit::Str(t))), ty }
                    }
                    _ => self.expr()?,
                };
                self.expect_sym("}")?;
                Ok(e)
            }
            Tok::Quoted(_) => self.column_ref(),
            Tok::Word(w) => {
                let u = w.to_ascii_uppercase();
                match u.as_str() {
                    "NULL" | "TRUE" | "FALSE" => return Ok(Expr::Lit(self.literal()?)),
                    "X" | "B" if matches!(self.peek_at(1), Tok::Str(_)) => return Ok(Expr::Lit(self.literal()?)),
                    _ if self.introduced().is_some() => {
                        let cs = self.introduced().unwrap_or_default();
                        let l = self.literal()?;
                        return Ok(match cs.as_str() {
                            "binary" => Expr::Cast { e: Box::new(Expr::Lit(l)), ty: crate::eval::LITERAL_BYTES.into() },
                            _ => Expr::Func(crate::eval::INTRODUCED.into(), vec![Expr::Lit(l), Expr::Lit(Lit::Str(crate::catalog::default_collation(&cs)))]),
                        });
                    }
                    "CASE" => return self.case_expr(),
                    "DATE" | "TIME" | "TIMESTAMP" if matches!(self.peek_at(1), Tok::Str(_)) => {
                        self.bump();
                        let Tok::Str(t) = self.bump() else { return self.err("expected a string") };
                        let ty = match crate::dates::literal_type(&u, &t) { Ok(ty) => ty, Err(e) => return self.err(&e) };
                        return Ok(Expr::Cast { e: Box::new(Expr::Lit(Lit::Str(t))), ty });
                    }
                    // (Of a column only, by the grammar.)
                    "DEFAULT" if matches!(self.peek_at(1), Tok::Sym("(")) => {
                        self.bump();
                        self.bump();
                        if !matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) {
                            return self.err("expected a column");
                        }
                        let c = self.column_ref()?;
                        self.expect_sym(")")?;
                        return Ok(Expr::Func("default".into(), vec![c]));
                    }
                    "CAST" | "CONVERT" if matches!(self.peek_at(1), Tok::Sym("(")) => {
                        self.bump();
                        self.bump();
                        let e = self.expr()?;
                        let ty = if self.eat_kw("AS") || self.eat_sym(",") {
                            self.cast_type()?
                        } else if self.eat_kw("USING") {
                            format!("using {}", self.ident()?)
                        } else {
                            return self.err("expected AS in CAST");
                        };
                        self.expect_sym(")")?;
                        return Ok(Expr::Cast { e: Box::new(e), ty });
                    }
                    "CURRENT_TIMESTAMP" | "CURRENT_DATE" | "CURRENT_TIME" | "LOCALTIME" | "LOCALTIMESTAMP" | "UTC_TIMESTAMP"
                        if !matches!(self.peek_at(1), Tok::Sym("(")) =>
                    {
                        self.bump();
                        return Ok(Expr::Keyword(u, None));
                    }
                    "UTC_DATE" | "UTC_TIME" | "CURRENT_USER" if !matches!(self.peek_at(1), Tok::Sym("(" | ".")) => {
                        self.bump();
                        return Ok(Expr::Func(u.to_ascii_lowercase(), Vec::new()));
                    }
                    "INTERVAL" => {
                        self.bump();
                        if let Some(args) = self.interval_function()? {
                            return Ok(Expr::Func("interval".into(), args));
                        }
                        // (Any condition too: INTERVAL a = b SECOND.)
                        let e = self.expr()?;
                        let unit = self.ident()?.to_ascii_lowercase();
                        return Ok(Expr::Func(INTERVAL.into(), vec![e, Expr::Lit(Lit::Str(unit))]));
                    }
                    _ => {}
                }
                // (MySQL takes the columns without brackets too.)
                if w.eq_ignore_ascii_case("MATCH") && matches!(self.peek_at(1), Tok::Word(_) | Tok::Quoted(_)) {
                    self.bump();
                    return self.against(false);
                }
                if matches!(self.peek_at(1), Tok::Sym("(")) {
                    self.bump();
                    self.bump();
                    let name = w.to_ascii_lowercase();
                    let mut args = Vec::new();
                    if name == "match" {
                        return self.against(true);
                    }
                    // TRIM([BOTH | LEADING | TRAILING] [remove] FROM s) -> trim(side, remove, s).
                    if name == "trim" {
                        let side = ["BOTH", "LEADING", "TRAILING"].into_iter().find(|k| self.eat_kw(k));
                        if side.is_some() || !matches!(self.peek(), Tok::Sym(")")) {
                            let rem = if self.is_kw("FROM") { None } else { Some(self.expr()?) };
                            if side.is_some() || self.is_kw("FROM") {
                                self.expect_kw("FROM")?;
                                let s = self.expr()?;
                                self.expect_sym(")")?;
                                let side = Expr::Lit(Lit::Str(side.unwrap_or("BOTH").to_ascii_lowercase()));
                                return Ok(Expr::Func(name, vec![side, rem.unwrap_or(Expr::Lit(Lit::Str(" ".into()))), s]));
                            }
                            self.expect_sym(")")?;
                            return Ok(Expr::Func(name, rem.into_iter().collect()));
                        }
                    }
                    // POSITION(sub IN s), the standard form (review of 56dc6bc).
                    if name == "position" {
                        let sub = self.expr_bitor()?;
                        let s = if self.eat_kw("IN") {
                            self.expr()?
                        } else {
                            self.expect_sym(",")?;
                            self.expr()?
                        };
                        self.expect_sym(")")?;
                        return Ok(Expr::Func(name, vec![sub, s]));
                    }
                    // The unit these begin with is no column.
                    if matches!(name.as_str(), "timestampdiff" | "timestampadd" | "extract") {
                        let unit = self.ident()?.to_ascii_lowercase();
                        let unit = unit.strip_prefix("sql_tsi_").unwrap_or(&unit).to_string();
                        args.push(Expr::Lit(Lit::Str(unit)));
                        if name == "extract" {
                            self.expect_kw("FROM")?;
                        } else {
                            self.expect_sym(",")?;
                        }
                    }
                    if name == "get_format" {
                        let what = self.ident()?.to_ascii_lowercase();
                        if !matches!(what.as_str(), "date" | "time" | "datetime" | "timestamp") {
                            self.p -= 1;
                            return self.err("expected DATE, TIME or DATETIME");
                        }
                        args.push(Expr::Lit(Lit::Str(what)));
                        self.expect_sym(",")?;
                    }
                    if self.eat_kw("DISTINCT") {
                        args.push(Expr::Keyword("DISTINCT".into(), None));
                    }
                    // SUM(ALL x) is SUM(x), as in the standard. (MySQL has it for
                    // these, and takes it after DISTINCT too.)
                    let all = matches!(name.as_str(), "count" | "sum" | "avg" | "min" | "max" | "std" | "stddev" | "stddev_pop" | "stddev_samp"
                        | "variance" | "var_pop" | "var_samp" | "bit_and" | "bit_or" | "bit_xor" | "json_arrayagg") && self.eat_kw("ALL");
                    if all && matches!(self.peek(), Tok::Sym(")")) {
                        return self.err("expected an expression");
                    }
                    if !matches!(self.peek(), Tok::Sym(")")) {
                        loop {
                            args.push(self.expr()?);
                            if all || !self.eat_sym(",") {
                                break;
                            }
                        }
                    }
                    // SUBSTRING(s FROM pos [FOR len]).
                    if matches!(name.as_str(), "substring" | "substr") {
                        if self.eat_kw("FROM") {
                            args.push(self.expr()?);
                        }
                        if self.eat_kw("FOR") {
                            args.push(self.expr()?);
                        }
                    }
                    if name == "char" && self.eat_kw("USING") {
                        args.insert(0, Expr::Lit(Lit::Str(self.ident()?)));
                        self.expect_sym(")")?;
                        return Ok(Expr::Func(crate::funcs::CHAR_USING.into(), args));
                    }
                    if name == "json_value" && self.eat_kw("RETURNING") {
                        args.push(Expr::Lit(Lit::Str(self.returning_type()?)));
                    }
                    if name == "json_value" {
                        self.json_value_errors(&mut args)?;
                    }
                    // GROUP_CONCAT(... ORDER BY k [ASC|DESC], ... SEPARATOR 's'): marked arguments.
                    if name == "group_concat" {
                        if self.eat_kw("ORDER") {
                            self.expect_kw("BY")?;
                            args.push(Expr::Keyword("ORDER BY".into(), None));
                            loop {
                                args.push(self.expr()?);
                                let desc = if self.eat_kw("DESC") {
                                    true
                                } else {
                                    self.eat_kw("ASC");
                                    false
                                };
                                args.push(Expr::Lit(Lit::Bool(desc)));
                                if !self.eat_sym(",") {
                                    break;
                                }
                            }
                        }
                        if self.eat_kw("SEPARATOR") {
                            let sep = match self.bump() {
                                Tok::Str(s) => s,
                                _ => return self.err("expected a string after SEPARATOR"),
                            };
                            args.push(Expr::Keyword("SEPARATOR".into(), None));
                            args.push(Expr::Lit(Lit::Str(sep)));
                        }
                    }
                    self.expect_sym(")")?;
                    if matches!(name.as_str(), "date_add" | "date_sub" | "adddate" | "subdate") {
                        if let Some(Expr::Func(i, iv)) = args.last().filter(|e| matches!(e, Expr::Func(i, _) if i == INTERVAL)).cloned() {
                            let _ = i;
                            args.pop();
                            args.extend(iv);
                        }
                    }
                    if crate::funcs::unknown(&name).is_some_and(|e| e.starts_with("FUNCTION ")) {
                        if matches!(args.first(), Some(Expr::Keyword(k, _)) if k == "DISTINCT") || matches!(args.first(), Some(Expr::Star)) {
                            return self.err("DISTINCT and * go to the functions of groups");
                        }
                        return Ok(self.stored_call(None, &w, args));
                    }
                    self.native(&name, &mut args)?;
                    // (After LAST_INSERT_ID(n) it gives that n.)
                    if name == "last_insert_id" {
                        if args.is_empty() && self.said_id {
                            return Ok(Expr::Func(crate::funcs::SAME_ID.into(), vec![Expr::Func(name, args)]));
                        }
                        self.said_id |= !args.is_empty();
                    }
                    return self.windowed(name, args);
                }
                self.column_ref()
            }
            _ => self.err("expected an expression"),
        }
    }
    /// The type in JSON_VALUE(... RETURNING type ...).
    fn returning_type(&mut self) -> R<String> {
        let start = self.pos();
        let mut end = start;
        let mut depth = 0;
        while !(depth == 0 && (matches!(self.peek(), Tok::Sym(")")) || ["NULL", "ERROR", "DEFAULT"].iter().any(|w| self.is_kw(w)))) {
            match self.bump() {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth -= 1,
                Tok::End => return self.err("unterminated RETURNING"),
                _ => {}
            }
            end = self.toks[self.p - 1].end;
        }
        Ok(self.src[start..end].trim().to_ascii_lowercase())
    }

    /// JSON_VALUE(... [NULL | ERROR | DEFAULT x ON EMPTY] [... ON ERROR]):
    /// both as arguments after the type, ON ERROR first.
    fn json_value_errors(&mut self, args: &mut Vec<Expr>) -> R<()> {
        let (mut on_error, mut on_empty) = (Lit::Null, None);
        while !matches!(self.peek(), Tok::Sym(")")) {
            let what = if self.eat_kw("DEFAULT") {
                let minus = self.eat_sym("-");
                match self.bump() {
                    Tok::Str(t) if !minus => Lit::Str(t),
                    Tok::Num(n) => Lit::Str(if minus { format!("-{}", n) } else { n }),
                    _ => {
                        self.p -= 1;
                        return self.err("expected a value after DEFAULT");
                    }
                }
            } else if self.eat_kw("ERROR") {
                Lit::Str(crate::funcs::ERROR.into())
            } else {
                self.expect_kw("NULL")?;
                Lit::Null
            };
            self.expect_kw("ON")?;
            if on_empty.is_none() && self.eat_kw("EMPTY") {
                on_empty = Some(what);
                continue;
            }
            self.expect_kw("ERROR")?;
            on_error = what;
            on_empty = on_empty.or(Some(Lit::Null));
            break;
        }
        let on_empty = on_empty.unwrap_or(Lit::Null);
        if on_error != Lit::Null || on_empty != Lit::Null {
            args.resize(3, Expr::Lit(Lit::Null));
            args.extend([Expr::Lit(on_error), Expr::Lit(on_empty)]);
        }
        Ok(())
    }

    /// INTERVAL(n, a, ...), the function; None (and nothing read) for an
    /// interval whose number is in brackets.
    fn interval_function(&mut self) -> R<Option<Vec<Expr>>> {
        let from = self.p;
        if self.eat_sym("(") {
            let mut args = vec![self.expr()?];
            while self.eat_sym(",") {
                args.push(self.expr()?);
            }
            if args.len() > 1 {
                self.expect_sym(")")?;
                return Ok(Some(args));
            }
        }
        self.p = from;
        Ok(None)
    }

    /// Checks a call of a native function, and says in its arguments what
    /// only its place tells.
    fn native(&mut self, name: &str, args: &mut Vec<Expr>) -> R<()> {
        // (A definition stored by an older nadb is read whatever it calls: one
        // that is made now is checked by catalog::check_column_exprs.)
        let stored = matches!(self.toks.get(self.begin).map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("CREATE"));
        if let Some(why) = crate::funcs::refused(name, args.len()) {
            return if stored { Ok(()) } else { Err(ParseError { pos: NOWHERE, msg: why }) };
        }
        match name {
            // A seed that is the same for every row: one sequence for this call.
            "rand" if args.len() == 1 => {
                let mut fixed = true;
                crate::query::walk(&args[0], &mut |x| fixed &= !matches!(x, Expr::Subquery(_) | Expr::Exists(_)) && !matches!(x, Expr::Col(_, n) if !n.starts_with('@')) && !matches!(x, Expr::Func(n, _) if crate::funcs::varies(n)));
                if fixed {
                    // (In a table's definition: the same however it is written.)
                    let is = |t: Option<&Token>, w: &str| matches!(t.map(|t| &t.tok), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w));
                    let site = if stored && is(self.toks.get(self.begin + 1), "TABLE") {
                        (self.begin..self.p).filter(|i| is(self.toks.get(*i), "RAND")).count()
                    } else {
                        (self.src.len() << 24) + self.pos()
                    };
                    args.push(Expr::Lit(Lit::Num(site.to_string())));
                }
            }
            "name_const" => {
                let plain = match &args[1] {
                    Expr::Unary("-", x) => matches!(**x, Expr::Lit(_)),
                    e => matches!(e, Expr::Lit(_)),
                };
                if !plain || !matches!(args[0], Expr::Lit(_)) {
                    return Err(ParseError { pos: NOWHERE, msg: "Incorrect arguments to NAME_CONST".into() });
                }
            }
            "grouping" if args.iter().any(|a| matches!(a, Expr::Lit(_))) => return Err(ParseError { pos: NOWHERE, msg: "Incorrect arguments to GROUPING function".into() }),
            _ => {}
        }
        Ok(())
    }

    /// The type in CAST(... AS type), as written, up to the closing bracket.
    /// The character set of the _latin1'text', _utf8mb4 0x41 or N'text' that
    /// comes next.
    fn introduced(&self) -> Option<String> {
        let Tok::Word(w) = self.peek() else { return None };
        let bits = |n: usize| matches!((self.peek_at(n), self.peek_at(n + 1)), (Tok::Word(w), Tok::Str(_)) if w.eq_ignore_ascii_case("x") || w.eq_ignore_ascii_case("b"));
        let text = matches!(self.peek_at(1), Tok::Str(_));
        if w.eq_ignore_ascii_case("n") {
            return text.then(|| "utf8mb3".into());
        }
        let cs = w.strip_prefix('_')?.to_ascii_lowercase();
        let hex = matches!(self.peek_at(1), Tok::Num(n) if n.starts_with("0x") || n.starts_with("0b"));
        ((text || hex || bits(1)) && crate::value::known_charset(&cs)).then(|| if cs == "utf8" { "utf8mb3".into() } else { cs })
    }

    fn cast_type(&mut self) -> R<String> {
        let start = self.pos();
        let mut depth = 0;
        while !(depth == 0 && matches!(self.peek(), Tok::Sym(")"))) {
            match self.bump() {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth -= 1,
                Tok::End => return self.err("unterminated CAST"),
                _ => {}
            }
        }
        let ty = self.src[start..self.pos()].trim().to_ascii_lowercase();
        const TYPES: [&str; 16] = ["binary", "char", "character", "nchar", "national", "date", "datetime", "time", "year", "decimal", "dec", "double", "float", "real", "json", "nadb"];
        let word = ty.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
        if TYPES.contains(&word) || word == "signed" || word == "unsigned" {
            return Ok(ty);
        }
        self.err("not a type of CAST")
    }
    /// The call of a stored function (functions.rs).
    fn stored_call(&self, db: Option<&str>, name: &str, args: Vec<Expr>) -> Expr {
        match db.or(self.db.as_deref()).filter(|d| !d.is_empty()) {
            Some(d) => crate::functions::call(&format!("{}.{}", d, name), args),
            None => crate::functions::call(name, args),
        }
    }

    /// What stands in the brackets after its name.
    fn call_arguments(&mut self) -> R<Vec<Expr>> {
        self.expect_sym("(")?;
        let mut args = Vec::new();
        while !matches!(self.peek(), Tok::Sym(")")) {
            if !args.is_empty() {
                self.expect_sym(",")?;
            }
            args.push(self.expr()?);
        }
        self.expect_sym(")")?;
        Ok(args)
    }

    fn column_ref(&mut self) -> R<Expr> {
        let quoted = matches!(self.peek(), Tok::Quoted(_));
        let a = self.ident()?;
        if quoted && matches!(self.peek(), Tok::Sym("(")) && crate::funcs::unknown(&a.to_ascii_lowercase()).is_some_and(|e| e.starts_with("FUNCTION ")) {
            let args = self.call_arguments()?;
            return Ok(self.stored_call(None, &a, args));
        }
        if self.eat_sym(".") {
            if self.eat_sym("*") {
                return Ok(Expr::Col(Some(a), "*".into()));
            }
            let b = self.ident()?;
            if self.eat_sym(".") {
                let c = self.ident()?;
                if self.own {
                    return Ok(Expr::Col(Some(b), c));
                }
                self.three = true;
                return Ok(Expr::Col(Some(fullname::full(&a, &b)), c));
            }
            if matches!(self.peek(), Tok::Sym("(")) {
                let args = self.call_arguments()?;
                return Ok(self.stored_call(Some(&a), &b, args));
            }
            return Ok(Expr::Col(Some(a), b));
        }
        Ok(Expr::Col(None, a))
    }
    fn case_expr(&mut self) -> R<Expr> {
        self.expect_kw("CASE")?;
        let operand = if self.is_kw("WHEN") { None } else { Some(Box::new(self.expr()?)) };
        let mut arms = Vec::new();
        while self.eat_kw("WHEN") {
            let w = self.expr()?;
            self.expect_kw("THEN")?;
            arms.push((w, self.expr()?));
        }
        let otherwise = if self.eat_kw("ELSE") { Some(Box::new(self.expr()?)) } else { None };
        self.expect_kw("END")?;
        Ok(Expr::Case { operand, arms, otherwise })
    }
}

fn is_type_word(w: &str) -> bool {
    matches!(
        w.to_ascii_lowercase().as_str(),
        "int" | "integer" | "tinyint" | "smallint" | "mediumint" | "bigint" | "varchar" | "char" | "text" | "datetime" | "timestamp" | "date" | "json" | "decimal" | "float" | "double" | "enum" | "blob"
    )
}

/// Parse a whole script (e.g. a mysqldump file).
pub fn parse_script(src: &str) -> Result<Vec<Parsed>, ParseError> {
    parse_in(src, "")
}

/// The same for a session whose database is `db`.
pub fn parse_in(src: &str, db: &str) -> Result<Vec<Parsed>, ParseError> {
    marked(src, db, &[], &[]).map(|x| x.0)
}

/// The same of a statement with parameters: a text (`params::MARK`) stands at
/// each byte offset of `params`, and is read as `Lit::Param`. Also what the
/// select items are called that have one and no name of their own, by where
/// they end: values are to be put there, and the names after them.
pub fn parse_marked(src: &str, db: &str, params: &[usize]) -> Result<(Vec<Parsed>, Titles), ParseError> {
    marked(src, db, params, &[])
}

/// What the select items are called that have a user variable of those that
/// stand at `variables`, as in `parse_marked`. (Nothing: not to be read.)
pub fn titles(src: &str, variables: &[usize]) -> Titles {
    marked(src, "", &[], variables).map_or(Vec::new(), |x| x.1)
}

pub type Titles = Vec<(usize, String)>;

fn marked(src: &str, db: &str, params: &[usize], variables: &[usize]) -> Result<(Vec<Parsed>, Titles), ParseError> {
    let mut p = Parser { params, variables, ..Parser::new(src)?.in_db(db) };
    let mut out = Vec::new();
    while let Some(s) = p.next_stmt()? {
        out.push(s);
    }
    // (What is read twice is one item.)
    p.titles.sort();
    p.titles.dedup_by_key(|t| t.0);
    Ok((out, p.titles))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deep statements are refused, long ones are not (one list of 5,000 ORs
    /// overflowed a thread's stack, which ends the process).
    #[test]
    fn a_plain_value_is_what_expr_reads() {
        let mut taken = 0;
        for v in ["0", "-0", "7", "-7", "1.50", "-1.50", ".5", "5.", "1.2.3", "1e5", "-1e5", "1e999", "0x1F", "-0x1F", "0b101", "''", "'a'", "'it''s\\n'", "-'a'", "'a' 'b'", "\"q\"", "NULL", "null", "-NULL", "TRUE", "DEFAULT", "x'41'", "N'a'", "+5", "--5", "a", "1+1", "123456789012345678901234567890123456789", "1234567890123456789012345678901234567890", "NULL IS NULL"] {
            for end in [",", ")"] {
                let text = format!("{}{} 9", v, end);
                let (Ok(mut a), Ok(mut b)) = (Parser::new(&text), Parser::new(&text)) else { panic!("{text}") };
                let Some(fast) = a.plain_value() else {
                    assert_eq!(a.p, 0);
                    continue;
                };
                taken += 1;
                assert_eq!(fast, b.expr().unwrap(), "{text}");
                assert_eq!((a.p, a.height, a.pos()), (b.p, b.height, b.pos()), "{text}");
            }
        }
        assert_eq!(taken, 2 * 16);
    }

    #[test]
    fn nesting_is_limited_and_long_lists_are_not() {
        // On a stack as the server's (main.rs); a test's own is 2 MiB.
        let t = std::thread::Builder::new().stack_size(32 << 20).spawn(|| {
            let of = |a: &str, n: usize, mid: &str, z: &str| parse_script(&format!("SELECT {}{}{}", a.repeat(n), mid, z.repeat(n))).map(|_| ()).map_err(|e| e.msg);
            for (a, mid, z) in [("(", "1", ")"), ("NOT ", "1", ""), ("- ", "a", ""), ("ABS(", "1", ")"), ("(SELECT ", "1", ")"), ("CASE WHEN 1 THEN ", "1", " END"), ("1 FROM (SELECT ", "1", ") x")] {
                assert_eq!(of(a, 50, mid, z), Ok(()), "{}", a);
                assert!(of(a, 100_000, mid, z).unwrap_err().contains("nested too deeply"), "{}", a);
            }
            assert_eq!(of("", 1500, "1", "+1"), Ok(()));
            assert!(of("", 100_000, "1", "+1").unwrap_err().contains("nested too deeply"));
            for op in [" OR a", " AND a", " XOR a"] {
                assert_eq!(of("", 100_000, "a", op), Ok(()));
            }
        });
        t.unwrap().join().unwrap();
    }

    #[test]
    fn create_table_mysqldump_style() {
        let sql = "CREATE TABLE `t` (
  `id` char(36) COLLATE utf8mb4_unicode_ci NOT NULL DEFAULT (uuid()),
  `n` int unsigned NOT NULL AUTO_INCREMENT,
  `cost` decimal(10,4) GENERATED ALWAYS AS ((`a` - coalesce(`b`,0))) STORED COMMENT 'Net (GBP)',
  `wk` tinyint(1) GENERATED ALWAYS AS ((`d` in (0,6))) STORED,
  `sev` enum('info','warning') NOT NULL DEFAULT 'info',
  `at` timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
  `p` int NOT NULL DEFAULT '0',
  PRIMARY KEY (`id`,`n`),
  UNIQUE KEY `u` (`sev`),
  KEY `k` (`n`,`at` DESC),
  KEY `pre` (`id`(10)),
  CONSTRAINT `fk` FOREIGN KEY (`n`) REFERENCES `p` (`id`) ON DELETE CASCADE ON UPDATE CASCADE
) ENGINE=InnoDB AUTO_INCREMENT=5 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci COMMENT='x';";
        let s = parse_script(sql).unwrap();
        let Stmt::CreateTable(t) = &s[0].stmt else { panic!() };
        assert_eq!(t.columns.len(), 7);
        assert_eq!(t.indexes.len(), 4);
        assert_eq!(t.foreign_keys[0].on_delete, Some(FkAction::Cascade));
        assert_eq!(t.option("ENGINE"), Some("InnoDB"));
        assert_eq!(t.option("DEFAULT CHARSET"), Some("utf8mb4"));
        assert!(matches!(t.columns[0].default, Some(Default::Expr(Expr::Func(ref f, _))) if f == "uuid"));
        assert!(t.columns[2].generated.as_ref().unwrap().1);
        assert_eq!(t.columns[5].on_update, Some(("CURRENT_TIMESTAMP".into(), None)));
        assert!(t.indexes[2].parts[1].desc);
        assert_eq!(t.indexes[3].parts[0].prefix, Some(10));
    }

    #[test]
    fn dump_noise_and_inserts() {
        let sql = "/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
LOCK TABLES `t` WRITE;
/*!40000 ALTER TABLE `t` DISABLE KEYS */;
INSERT INTO `t` VALUES (1,'a\\'b',NULL,-2.5),(2,'',X'41',1e3);
/*!40000 ALTER TABLE `t` ENABLE KEYS */;
UNLOCK TABLES;";
        let s = parse_script(sql).unwrap();
        let kinds: Vec<String> = s.iter().map(|p| match &p.stmt {
            Stmt::Other(w) => w.clone(),
            Stmt::Insert(i) => format!("INSERT {} rows", i.rows.len()),
            _ => "?".into(),
        }).collect();
        assert_eq!(kinds, ["SET", "LOCK", "ALTER", "INSERT 2 rows", "ALTER", "UNLOCK"]);
        let Stmt::Insert(i) = &s[3].stmt else { panic!() };
        assert_eq!(i.rows[0][1], Expr::Lit(Lit::Str("a'b".into())));
        assert_eq!(i.rows[0][3], Expr::Lit(Lit::Num("-2.5".into())));
        // X'..' is bytes (as 0x..), so binary data survives; a text column
        // still stores it as text.
        assert_eq!(i.rows[1][2], Expr::Lit(Lit::Num("0x41".into())));
        assert_eq!(crate::eval::lit_value(&Lit::Num("0x41".into())).coerce(&crate::value::Kind::Text { max_chars: Some(5), max_bytes: None, mode: crate::value::TextMode::default(), members: None, cs: crate::value::Charset::Full, fixed: false }).unwrap(), crate::value::Value::Text("A".into()));
    }

    #[test]
    fn expression_precedence() {
        let mut p = Parser::new("a = 1 OR b > 2 AND NOT c IS NULL").unwrap();
        let e = p.expr().unwrap();
        let Expr::Binary(op, _, r) = e else { panic!() };
        assert_eq!(op, "or");
        assert!(matches!(*r, Expr::Binary(ref o, _, _) if o == "and"));
    }

    #[test]
    fn found_rows_are_counted_without_the_limit() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE f (id INT PRIMARY KEY, g INT)");
        d.ok("INSERT INTO f VALUES (1, 1), (2, 1), (3, 2), (4, 2), (5, 3)");
        for (sql, rows, found) in [
            ("SELECT SQL_CALC_FOUND_ROWS id FROM f ORDER BY id LIMIT 2 OFFSET 1", "2,3", Some(5)),
            ("SELECT SQL_CALC_FOUND_ROWS id FROM f LIMIT 9, 1", "", Some(5)),
            ("SELECT DISTINCT SQL_CALC_FOUND_ROWS g FROM f LIMIT 1", "1", Some(3)),
            ("SELECT SQL_CALC_FOUND_ROWS id FROM f UNION ALL SELECT id FROM f LIMIT 3", "1,2,3", Some(10)),
            ("SELECT SQL_CALC_FOUND_ROWS COUNT(*) FROM f LIMIT 1", "5", Some(1)),
            ("SELECT id FROM f LIMIT 2", "1,2", None),
        ] {
            let crate::ast::Stmt::Select(sel) = crate::testkit::Db::stmt(sql) else { unreachable!() };
            let r = crate::query::select(&sel, &d.cat(), &d, &mut crate::eval::Ctx::new(crate::testkit::NOW, 1), &d.s).unwrap();
            assert_eq!((r.rows.iter().map(|r| r[0].to_text().unwrap()).collect::<Vec<_>>().join(","), r.found), (rows.to_string(), found), "{}", sql);
        }
        for bad in ["SELECT id FROM f UNION SELECT SQL_CALC_FOUND_ROWS id FROM f", "SELECT * FROM (SELECT SQL_CALC_FOUND_ROWS id FROM f) x"] {
            assert!(crate::parse_script(bad).unwrap_err().msg.contains("Incorrect usage/placement"), "{}", bad);
        }
    }
}

/// A window's definition with that of the window it names put in.
fn full_window(spec: &Expr, named: &[(String, Expr)], depth: usize) -> Result<Expr, String> {
    let Expr::Func(f, own) = spec else { return Err("not a window".into()) };
    let Some(Expr::Lit(Lit::Str(name))) = own.first() else { return Ok(spec.clone()) };
    let Some((_, base)) = named.iter().find(|n| n.0.eq_ignore_ascii_case(name)) else { return Err(format!("Window name '{}' is not defined.", name)) };
    if depth > named.len() {
        return Err("There is a circularity in the window dependency graph.".into());
    }
    let base = full_window(base, named, depth + 1)?;
    let Expr::Func(_, b) = &base else { return Err("not a window".into()) };
    if own.len() == 1 {
        return Ok(base);
    }
    let empty = |e: &Expr| matches!(e, Expr::Func(_, a) if a.is_empty());
    if !empty(&own[1]) {
        return Err("A window which depends on another cannot define partitioning.".into());
    }
    if !empty(&own[2]) && !empty(&b[2]) {
        return Err(format!("Window '<unnamed window>' cannot inherit '{}' since both contain an ORDER BY clause.", name));
    }
    if b[3] != Expr::Lit(Lit::Null) {
        return Err(format!("Window '{}' has a frame definition, so cannot be referenced by another window.", name));
    }
    let order = if empty(&own[2]) { b[2].clone() } else { own[2].clone() };
    Ok(Expr::Func(f.clone(), vec![Expr::Lit(Lit::Null), b[1].clone(), order, own[3].clone()]))
}

/// Words that end a select item or table name: never taken as a bare alias.
fn is_clause_word(w: &str) -> bool {
    const W: &[&str] = &[
        "FROM", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "OFFSET", "UNION", "EXCEPT", "INTERSECT", "FOR", "LOCK", "INTO", "JOIN", "INNER", "LEFT", "RIGHT", "CROSS", "OUTER", "STRAIGHT_JOIN", "ON", "USING", "SET", "AND", "OR", "NATURAL", "WINDOW", "USE", "FORCE", "IGNORE", "LATERAL", "WITH",
    ];
    W.iter().any(|k| k.eq_ignore_ascii_case(w))
}
