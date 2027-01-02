//! CREATE TRIGGER as it is read (docs/14-triggers.md): its head, its body, and
//! what a body may not have. What nadb does not run yet is refused here with
//! its name, so that no trigger is ever kept of which a part would not happen.

use super::*;
use crate::catalog::Catalog;
use crate::exec::Session;
use crate::lexer::lex;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Event {
    Insert,
    Update,
    Delete,
}

impl Event {
    pub fn word(self) -> &'static str {
        match self {
            Event::Insert => "INSERT",
            Event::Update => "UPDATE",
            Event::Delete => "DELETE",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTrigger {
    /// As written: with its database, if that is.
    pub name: String,
    pub table: String,
    pub if_not_exists: bool,
    pub before: bool,
    pub event: Event,
    /// As `CreateView::definer`.
    pub definer: Option<Option<String>>,
    /// FOLLOWS (true) or PRECEDES another.
    pub order: Option<(bool, String)>,
    /// The body as written, and read.
    pub text: String,
    pub body: Vec<Step>,
    /// The columns of NEW (true) and OLD it names, each once, and those of
    /// NEW it sets.
    pub names: Vec<(bool, String)>,
    pub sets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// BEGIN ... END: a scope of its own.
    Block(Vec<Step>),
    Declare { names: Vec<String>, ty: Type, charset: Option<String>, collate: Option<String>, default: Option<Expr> },
    /// SET NEW.column = value.
    New(String, Expr),
    /// SET variable = value.
    Let(String, Expr),
    /// IF ... ELSEIF ..., and ELSE.
    If(Vec<(Expr, Vec<Step>)>, Vec<Step>),
    /// SELECT ... INTO variables.
    Into(Box<Select>, Vec<String>),
    Signal { state: String, message: Option<Expr>, errno: Option<Expr> },
    /// INSERT, REPLACE, UPDATE or DELETE.
    Write(Box<Stmt>),
}

/// What a body may not call: it is of the connection, or lasts beyond the
/// statement, which may run twice.
pub(crate) const NOT_HERE: [&str; 9] = ["ROW_COUNT", "FOUND_ROWS", "GET_LOCK", "RELEASE_LOCK", "RELEASE_ALL_LOCKS", "IS_FREE_LOCK", "IS_USED_LOCK", "SLEEP", "BENCHMARK"];

pub(super) fn told<T>(msg: impl Into<String>) -> R<T> {
    Err(ParseError { pos: NOWHERE, msg: msg.into() })
}

fn not_yet<T>(what: &str) -> R<T> {
    told(format!("nadb does not run {} in a trigger yet", what))
}

/// CREATE [DEFINER = ...] TRIGGER, for a session whose database is `db`.
/// Nothing may stand behind it but `;`.
pub fn read(sql: &str, db: &str) -> Result<CreateTrigger, ParseError> {
    let mut p = Parser::new(sql)?.in_db(db);
    if p.trigger_next() != Some(Head::Trigger) {
        return p.err("expected CREATE TRIGGER");
    }
    let t = p.create_trigger()?;
    while p.eat_sym(";") {}
    if *p.peek() != Tok::End {
        return p.err("expected the end of the statement");
    }
    Ok(t)
}

/// What is made with a body that holds `;`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Head {
    Trigger,
    Procedure,
    Function,
    Event,
}

/// Do these tokens begin a CREATE [DEFINER = account] TRIGGER, PROCEDURE or FUNCTION?
/// By the words at their places: a view of the same definer may be called or
/// read a `trigger`. The parser and the splitter (`begins`) both ask this.
fn head_of(toks: &[Token]) -> Option<Head> {
    let word = |i: usize, w: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w));
    let sym = |i: usize, s: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if *x == s);
    let what = |i: usize| [("TRIGGER", Head::Trigger), ("PROCEDURE", Head::Procedure), ("FUNCTION", Head::Function), ("EVENT", Head::Event)].into_iter().find(|(w, _)| word(i, w)).map(|(_, h)| h);
    if !word(0, "CREATE") && !word(0, "ALTER") {
        return None;
    }
    if !word(1, "DEFINER") {
        return what(1);
    }
    // The account, as `Parser::definer` reads it.
    let mut i = 4;
    if word(3, "CURRENT_USER") {
        if sym(4, "(") {
            i = 6;
        }
    } else if let Some(Tok::Word(h)) = toks.get(4).map(|t| &t.tok) {
        i += match h.strip_prefix('@') {
            Some("") => 2,
            Some(_) => 1,
            None => 0,
        };
    }
    what(i).filter(|_| sym(2, "="))
}

/// (Of what a body makes, only an event can be altered.)
fn head(toks: &[Token]) -> Option<Head> {
    let alter = matches!(toks.first().map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("ALTER"));
    head_of(toks).filter(|h| !alter || *h == Head::Event)
}
/// So many tokens tell.
const HEAD: usize = 7;

/// Is this statement a CREATE TRIGGER or PROCEDURE? Reads its first words only.
pub fn begins(sql: &str) -> bool {
    // (Most of a long text are none, and end here.)
    if !matches!(sql.trim_ascii_start().as_bytes(), [b'c' | b'C' | b'a' | b'A' | b'/' | b'#' | b'-', ..]) {
        return false;
    }
    let mut toks = Vec::new();
    // (An error behind them is told when it is read as a whole.)
    let _ = lex(sql, 1, &mut toks);
    if !matches!(toks.first().map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("CREATE") || w.eq_ignore_ascii_case("ALTER")) {
        return false;
    }
    toks.clear();
    let _ = lex(sql, HEAD, &mut toks);
    head(&toks).is_some()
}

/// How far the CREATE TRIGGER or PROCEDURE goes that begins this text (`begins`), `;`
/// within its body and all. One that cannot be read takes the whole text
/// along: what follows could be the inside of its body, and must not run as
/// statements.
pub(crate) fn length(sql: &str) -> usize {
    // Of the rest only as much as it needs: twice as much each time.
    let mut most = 128;
    loop {
        let mut toks = Vec::new();
        let all = lex(sql, most, &mut toks).unwrap_or(true);
        if !matches!(toks.last(), Some(Token { tok: Tok::End, .. })) {
            let at = toks.last().map_or(0, |t| t.end);
            toks.push(Token { tok: Tok::End, start: at, end: at });
        }
        let mut p = Parser::of(sql, toks);
        // (The `*/` of a dump's /*!50003 ... */ belongs to it.)
        let read = match head(&p.toks) {
            Some(Head::Procedure | Head::Function) => p.create_procedure().is_ok(),
            Some(Head::Event) => p.event().is_ok(),
            _ => p.create_trigger().is_ok(),
        };
        if read && matches!(p.peek(), Tok::Sym(";")) {
            return p.pos();
        }
        if all {
            return sql.len();
        }
        most *= 2;
    }
}

/// Does the `*/` at the end of this text close a /*!50003 opened in it?
/// (Else the lexer reads a star and a slash.)
pub(crate) fn closes(sql: &str) -> bool {
    let mut toks = Vec::new();
    lex(sql, usize::MAX, &mut toks).is_ok() && !matches!(toks.as_slice(), [.., Token { tok: Tok::Sym("/"), .. }, _])
}

/// Names, each once, whatever their case.
#[derive(Default)]
struct Names(HashSet<String>);

impl Names {
    /// Was it not there yet?
    fn add(&mut self, n: &str) -> bool {
        self.0.insert(n.to_ascii_lowercase())
    }
    fn has(&self, n: &str) -> bool {
        self.0.contains(&n.to_ascii_lowercase())
    }
}

/// The columns that SET NEW.x gives a value, in their order.
#[derive(Default)]
struct Sets {
    list: Vec<String>,
    seen: Names,
}

impl Parser<'_> {
    pub(super) fn trigger_next(&self) -> Option<Head> {
        head(&self.toks[self.p..self.toks.len().min(self.p + HEAD)])
    }

    #[cold]
    #[inline(never)]
    pub(super) fn create_trigger(&mut self) -> R<CreateTrigger> {
        self.expect_kw("CREATE")?;
        let mut definer = None;
        if self.eat_kw("DEFINER") {
            self.expect_sym("=")?;
            definer = Some(self.definer()?);
        }
        self.expect_kw("TRIGGER")?;
        let if_not_exists = self.eat_kw("IF");
        if if_not_exists {
            self.expect_kw("NOT")?;
            self.expect_kw("EXISTS")?;
        }
        let name = self.table_name()?;
        let short = name.rsplit('.').next().unwrap_or(&name);
        if short.chars().count() > 64 {
            return told(format!("Identifier name '{}' is too long", short));
        }
        let before = self.eat_kw("BEFORE");
        if !before {
            self.expect_kw("AFTER")?;
        }
        let event = if self.eat_kw("INSERT") {
            Event::Insert
        } else if self.eat_kw("UPDATE") {
            Event::Update
        } else if self.eat_kw("DELETE") {
            Event::Delete
        } else {
            return self.err("expected INSERT, UPDATE or DELETE");
        };
        self.expect_kw("ON")?;
        let table = self.table_name()?;
        for w in ["FOR", "EACH", "ROW"] {
            self.expect_kw(w)?;
        }
        let order = if self.is_kw("FOLLOWS") || self.is_kw("PRECEDES") {
            let follows = self.eat_kw("FOLLOWS") || !self.eat_kw("PRECEDES");
            Some((follows, self.ident()?))
        } else {
            None
        };
        let first = self.p;
        // (Names without a database are of the trigger's.)
        let own = name.split_once('.').filter(|_| !name.starts_with('\u{2}')).map(|(d, _)| d.to_string());
        let outer = own.map(|d| self.db.replace(d));
        let (mut known, mut sets) = (Vec::new(), Sets::default());
        let mut t = CreateTrigger { name, table, if_not_exists, before, event, definer, order, text: String::new(), body: Vec::new(), names: Vec::new(), sets: Vec::new() };
        t.body = vec![self.step(&mut known, &mut sets)?];
        t.sets = sets.list;
        if let Some(outer) = outer {
            self.db = outer;
        }
        t.text = self.as_sent(first);
        self.look_through(first, &mut t)?;
        Ok(t)
    }

    /// The body from token `first` up to here as the client wrote it, whose
    /// sql_mode may have had it read in another way (ansi.rs).
    pub(super) fn as_sent(&self, first: usize) -> String {
        let (mut at, mut end) = (self.toks[first].start, self.toks[self.p - 1].end);
        // A guard can enclose the first or last token, or contain no
        // tokens at all. Keep it whole, excluding a dump's outer wrapper.
        let head = self.toks[first - 1].end;
        let body = &self.src[head..self.pos()];
        if body.contains("/*!") {
            at = self.pos() - body.trim_start().len();
            let mut text = body.trim_end();
            if let Some(inner) = text.strip_suffix("*/") {
                if closes(&format!("{} */", &self.src[..head])) {
                    text = inner.trim_end();
                }
            }
            end = head + text.len();
        }
        let mut out = String::new();
        for t in &self.toks[first..self.p] {
            let (word, end) = match crate::ansi::sent(&self.src[t.end..]) {
                Some((word, n)) => (word, t.end + n),
                None if t.tok == Tok::Sym("|\u{1}") => ("||".into(), t.end),
                None => continue,
            };
            out += &self.src[at..t.start];
            out += &word;
            at = end;
        }
        out + self.src.get(at..end).unwrap_or("")
    }

    /// What can stand anywhere in the body, in a subquery too: NEW and OLD,
    /// variables of the connection, functions that are not for here.
    fn look_through(&self, first: usize, t: &mut CreateTrigger) -> R<()> {
        let mut seen = [Names::default(), Names::default()];
        for i in first..self.p {
            let sym = |i: usize, s: &str| matches!(&self.toks[i].tok, Tok::Sym(x) if *x == s);
            let (Tok::Word(w) | Tok::Quoted(w)) = &self.toks[i].tok else { continue };
            if matches!(&self.toks[i].tok, Tok::Word(_)) {
                if w.starts_with("@@") {
                    return not_yet(&format!("the setting {}", w));
                }
                if w.starts_with('@') {
                    return not_yet(&format!("the user variable {}", w));
                }
                if sym(i + 1, "(") && (i == first || !sym(i - 1, ".")) {
                    if let Some(f) = NOT_HERE.iter().find(|f| f.eq_ignore_ascii_case(w)) {
                        return not_yet(&format!("{}()", f));
                    }
                    if w.eq_ignore_ascii_case("LAST_INSERT_ID") && !sym(i + 2, ")") {
                        return not_yet("LAST_INSERT_ID(value)");
                    }
                }
            }
            let new = w.eq_ignore_ascii_case("NEW");
            if (new || w.eq_ignore_ascii_case("OLD")) && sym(i + 1, ".") && (i == first || !sym(i - 1, ".")) {
                let (Tok::Word(c) | Tok::Quoted(c)) = &self.toks[i + 2].tok else { continue };
                if t.event == if new { Event::Delete } else { Event::Insert } {
                    return told(format!("There is no {} row in on {} trigger", if new { "NEW" } else { "OLD" }, t.event.word()));
                }
                if seen[usize::from(new)].add(c) {
                    t.names.push((new, c.clone()));
                }
            }
        }
        if !t.before && !t.sets.is_empty() {
            return told("Updating of NEW row is not allowed in after trigger");
        }
        Ok(())
    }

    /// Statements up to one of `ends`, each with its `;`.
    fn steps(&mut self, ends: &[&str], known: &mut Vec<Names>, sets: &mut Sets) -> R<Vec<Step>> {
        let mut out = Vec::new();
        while !ends.iter().any(|e| self.is_kw(e)) {
            if matches!(self.peek(), Tok::End) {
                return self.err(format!("expected {}", ends.join(" or ")));
            }
            out.push(self.step(known, sets)?);
            self.expect_sym(";")?;
        }
        Ok(out)
    }

    fn step(&mut self, known: &mut Vec<Names>, sets: &mut Sets) -> R<Step> {
        self.nested(|p| p.step_here(known, sets))
    }

    fn step_here(&mut self, known: &mut Vec<Names>, sets: &mut Sets) -> R<Step> {
        let Tok::Word(w) = self.peek().clone() else { return self.err("expected a statement of the trigger") };
        let w = w.to_ascii_uppercase();
        match w.as_str() {
            "BEGIN" => {
                self.bump();
                known.push(Names::default());
                let mut out = Vec::new();
                while self.is_kw("DECLARE") {
                    out.push(self.declare(known)?);
                    self.expect_sym(";")?;
                }
                out.append(&mut self.steps(&["END"], known, sets)?);
                self.expect_kw("END")?;
                known.pop();
                Ok(Step::Block(out))
            }
            "DECLARE" => self.err("DECLARE stands at the start of a BEGIN ... END only"),
            "SET" => self.assign(known, sets),
            "IF" => {
                self.bump();
                let (mut arms, mut otherwise) = (Vec::new(), Vec::new());
                loop {
                    let when = self.value()?;
                    self.expect_kw("THEN")?;
                    arms.push((when, self.some_steps(&["ELSEIF", "ELSE", "END"], known, sets)?));
                    if !self.eat_kw("ELSEIF") {
                        break;
                    }
                }
                if self.eat_kw("ELSE") {
                    otherwise = self.some_steps(&["END"], known, sets)?;
                }
                self.expect_kw("END")?;
                self.expect_kw("IF")?;
                Ok(Step::If(arms, otherwise))
            }
            "SIGNAL" => self.signal(),
            "INSERT" | "REPLACE" | "UPDATE" | "DELETE" => self.write(),
            "WITH" if self.with_write().is_some() => self.write(),
            "SELECT" => self.select_into(known),
            "WITH" | "TABLE" | "VALUES" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "ANALYZE" | "OPTIMIZE" | "REPAIR" | "CHECKSUM" => told("Not allowed to return a result set from a trigger"),
            "CREATE" | "DROP" if self.is_kw_at(1, "TEMPORARY") => not_yet("temporary tables"),
            "COMMIT" | "ROLLBACK" | "START" | "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "GRANT" | "REVOKE" => told("Explicit or implicit commit is not allowed in stored function or trigger."),
            "FLUSH" => told("FLUSH is not allowed in stored function or trigger"),
            "LOCK" | "UNLOCK" | "USE" | "CHECK" | "LOAD" => told(format!("{} is not allowed in stored procedures", if w == "LOAD" { "LOAD DATA" } else { &w })),
            "CALL" | "CASE" | "WHILE" | "LOOP" | "REPEAT" | "LEAVE" | "ITERATE" | "RESIGNAL" | "GET" | "OPEN" | "FETCH" | "CLOSE" | "PREPARE" | "EXECUTE" | "DEALLOCATE" | "DO" | "SAVEPOINT" | "RELEASE" => not_yet(&w),
            _ => self.err("expected a statement of the trigger"),
        }
    }

    /// (THEN and ELSE want at least one, as MySQL.)
    fn some_steps(&mut self, ends: &[&str], known: &mut Vec<Names>, sets: &mut Sets) -> R<Vec<Step>> {
        let out = self.steps(ends, known, sets)?;
        if out.is_empty() { self.err("expected a statement of the trigger") } else { Ok(out) }
    }

    /// An expression, whole: rows taken apart, names of three parts resolved.
    fn value(&mut self) -> R<Expr> {
        (self.rows, self.three, self.told_db) = (0, false, false);
        let e = self.expr()?;
        let mut st = Stmt::Select(Select { items: vec![SelItem::Expr(e, None)], ..Select::nothing() });
        self.settle(&mut st)?;
        match st {
            Stmt::Select(s) => match s.items.into_iter().next() {
                Some(SelItem::Expr(e, _)) => Ok(e),
                _ => unreachable!("put there above"),
            },
            _ => unreachable!("put there above"),
        }
    }

    fn write(&mut self) -> R<Step> {
        match self.next_stmt()? {
            Some(p) => Ok(Step::Write(Box::new(p.stmt))),
            None => self.err("expected a statement of the trigger"),
        }
    }

    fn select_into(&mut self, known: &[Names]) -> R<Step> {
        (self.begin, self.calc, self.rows) = (self.p, false, 0);
        (self.three, self.told_db, self.own) = (false, false, false);
        self.into = Some(Vec::new());
        let mut st = Stmt::Select(self.select_paren()?);
        let mut vars = self.into.take().unwrap_or_default();
        if vars.is_empty() && self.eat_kw("INTO") {
            vars = self.variables_named()?;
        }
        if vars.is_empty() {
            return told("Not allowed to return a result set from a trigger");
        }
        self.settle(&mut st)?;
        let Stmt::Select(sel) = st else { unreachable!("put there above") };
        if let Some(v) = vars.iter().find(|v| !is_known(known, v)) {
            return told(format!("Undeclared variable: {}", v));
        }
        // (Another number of columns than of variables is told when it runs, as in MySQL.)
        Ok(Step::Into(Box::new(sel), vars))
    }

    /// Behind INTO.
    pub(super) fn variables_named(&mut self) -> R<Vec<String>> {
        let mut vars = Vec::new();
        loop {
            match self.peek() {
                Tok::Word(w) if w.starts_with('@') => return not_yet(&format!("the user variable {}", w)),
                Tok::Word(w) if ["OUTFILE", "DUMPFILE"].iter().any(|k| w.eq_ignore_ascii_case(k)) => return not_yet("SELECT INTO a file"),
                _ => vars.push(self.ident()?),
            }
            if !self.eat_sym(",") {
                return Ok(vars);
            }
        }
    }

    fn declare(&mut self, known: &mut [Names]) -> R<Step> {
        self.expect_kw("DECLARE")?;
        if ["CONTINUE", "EXIT", "UNDO"].iter().any(|k| self.is_kw(k)) && self.is_kw_at(1, "HANDLER") {
            return not_yet("DECLARE ... HANDLER");
        }
        for k in ["CURSOR", "CONDITION"] {
            if self.is_kw_at(1, k) {
                return not_yet(&format!("DECLARE ... {}", k));
            }
        }
        let mut names = vec![self.ident()?];
        while self.eat_sym(",") {
            names.push(self.ident()?);
        }
        let here = known.last_mut().expect("in a block");
        for n in &names {
            if !here.add(n) {
                return told(format!("Duplicate variable: {}", n));
            }
        }
        let (ty, charset, collate) = self.type_of_variable()?;
        let default = if self.eat_kw("DEFAULT") { Some(self.value()?) } else { None };
        Ok(Step::Declare { names, ty, charset, collate, default })
    }

    /// The type of a variable or parameter, with its character set.
    pub(super) fn type_of_variable(&mut self) -> R<(Type, Option<String>, Option<String>)> {
        let ty = self.data_type()?;
        let (mut charset, mut collate) = (None, None);
        loop {
            if self.eat_kw("CHARSET") || (self.is_kw("CHARACTER") && self.is_kw_at(1, "SET")) {
                if self.eat_kw("CHARACTER") {
                    self.bump();
                }
                charset = Some(self.ident()?.to_ascii_lowercase());
            } else if self.eat_kw("COLLATE") {
                collate = Some(self.ident()?.to_ascii_lowercase());
            } else {
                return Ok((ty, charset, collate));
            }
        }
    }

    /// SET a = 1, NEW.b = 2: one step for each, in a block if several.
    fn assign(&mut self, known: &[Names], sets: &mut Sets) -> R<Step> {
        self.expect_kw("SET")?;
        let mut out = Vec::new();
        loop {
            if let Tok::Word(w) = self.peek() {
                if w.starts_with('@') {
                    return not_yet(&format!("SET {}", w));
                }
                if ["GLOBAL", "SESSION", "LOCAL", "PERSIST", "PERSIST_ONLY", "NAMES", "CHARACTER", "CHARSET", "PASSWORD", "TRANSACTION", "ROLE", "DEFAULT"].iter().any(|k| w.eq_ignore_ascii_case(k)) && !matches!(self.peek_at(1), Tok::Sym("=" | ":=")) {
                    return not_yet(&format!("SET {}", w.to_ascii_uppercase()));
                }
            }
            let first = self.ident()?;
            let column = if self.eat_sym(".") { Some(self.ident()?) } else { None };
            if !self.eat_sym(":=") {
                self.expect_sym("=")?;
            }
            let value = self.value()?;
            out.push(match column {
                Some(c) if first.eq_ignore_ascii_case("NEW") => {
                    if sets.seen.add(&c) {
                        sets.list.push(c.clone());
                    }
                    Step::New(c, value)
                }
                Some(_) if first.eq_ignore_ascii_case("OLD") => return told("Updating of OLD row is not allowed in trigger"),
                None if is_known(known, &first) => Step::Let(first, value),
                c => return told(format!("Unknown system variable '{}'", c.unwrap_or(first))),
            });
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(if out.len() == 1 { out.remove(0) } else { Step::Block(out) })
    }

    fn signal(&mut self) -> R<Step> {
        self.expect_kw("SIGNAL")?;
        if !self.eat_kw("SQLSTATE") {
            return not_yet("SIGNAL with a named condition");
        }
        self.eat_kw("VALUE");
        let state = self.string()?;
        if !is_state(&state) {
            return told(format!("Bad SQLSTATE: '{}'", state));
        }
        let (mut message, mut errno) = (None, None);
        if self.eat_kw("SET") {
            loop {
                let item = self.ident()?.to_ascii_uppercase();
                self.expect_sym("=")?;
                let to = match item.as_str() {
                    "MESSAGE_TEXT" => &mut message,
                    "MYSQL_ERRNO" => &mut errno,
                    _ => return not_yet(&format!("SIGNAL ... SET {}", item)),
                };
                if to.is_some() {
                    return told(format!("Duplicate condition information item '{}'", item));
                }
                *to = Some(self.value()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(Step::Signal { state, message, errno })
    }
}

/// (00 is success.)
pub(super) fn is_state(state: &str) -> bool {
    state.len() == 5 && state.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) && !state.starts_with("00")
}

fn is_known(known: &[Names], name: &str) -> bool {
    known.iter().any(|k| k.has(name))
}

impl CreateTrigger {
    /// Its table, `db.name`. (Without a database it is of the trigger's.)
    pub fn table_of(&self, s: &Session) -> String {
        let name = crate::exec::qualify(s, &self.name);
        let db = name.split_once('.').map_or("", |x| x.0);
        match self.table.strip_prefix('\u{2}') {
            Some(t) => format!("{}.{}", db, t),
            None if self.table.contains('.') => self.table.clone(),
            None => format!("{}.{}", db, self.table),
        }
    }

    /// Does it fit the table it is for? (What its other statements name is
    /// looked for when they run, as in MySQL.)
    pub fn fits(&self, cat: &Catalog, s: &Session) -> Result<(), String> {
        let name = crate::exec::qualify(s, &self.name);
        let db = name.split_once('.').map_or("", |x| x.0);
        let table = self.table_of(s);
        if table.split_once('.').map(|x| x.0) != Some(db) {
            return Err("Trigger in wrong schema".into());
        }
        // (A write to them that sets something off is no GRANT any more.)
        if table.split('.').next() == Some(crate::acl::SYSTEM_DB) {
            return Err("Triggers can not be created on system tables".into());
        }
        if cat.temporary.contains_key(&table) {
            return Err(format!("Trigger's '{}' is view or temporary table", table.rsplit('.').next().unwrap_or(&table)));
        }
        if cat.views.contains_key(&table) {
            return Err(format!("'{}' is not BASE TABLE", table));
        }
        let t = cat.get(&table).ok_or_else(|| cat.missing(&table))?;
        for (new, c) in &self.names {
            if !t.shown().iter().any(|x| x.name.eq_ignore_ascii_case(c)) {
                return Err(format!("Unknown column '{}' in '{}'", c, if *new { "NEW" } else { "OLD" }));
            }
        }
        for c in &self.sets {
            match t.column(c) {
                Some(i) if t.columns[i].generated.is_some() => return Err(crate::query::not_allowed(t, i)),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "trigger_tests.rs"]
mod tests;
