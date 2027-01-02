//! CREATE PROCEDURE as it is read (docs/20-procedures.md): its head, and its
//! body as steps. Unlike a trigger's (trigger.rs), whose statements run
//! inside another one as they were parsed, each statement here is one of the
//! session's and is sent as a text. So a step keeps texts: a variable stands
//! in them as a user variable under a name that only nadb gives
//! (`@nadb.var.3.total`), which the MySQL port puts a literal in for. Every
//! statement is parsed all the same: what cannot run is refused at CREATE.

use super::trigger::{is_state, told, Head};
use super::*;
use crate::catalog::ColDef;
use std::borrow::Cow;

/// What the name of each variable begins with; then its number, and its name.
pub const VAR: &str = "@nadb.var.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    In,
    Out,
    InOut,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Mode::In => "IN",
            Mode::Out => "OUT",
            Mode::InOut => "INOUT",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Var {
    /// As written.
    pub name: String,
    /// As it is among the user variables: in lower case.
    pub key: String,
    /// What it holds, as a column of its type would.
    pub col: ColDef,
    /// The type as written.
    pub ty: String,
}

#[derive(Clone, Debug)]
pub struct CreateProcedure {
    /// As written: with its database, if that is.
    pub name: String,
    pub if_not_exists: bool,
    /// As `CreateView::definer`.
    pub definer: Option<Option<String>>,
    pub params: Vec<(Mode, Var)>,
    /// Between the brackets, as written.
    pub params_text: String,
    pub comment: String,
    pub deterministic: bool,
    pub access: &'static str,
    /// SQL SECURITY INVOKER.
    pub invoker: bool,
    /// The body as written, and read.
    pub text: String,
    pub body: Step,
    /// Of a FUNCTION: what it gives.
    pub returns: Option<Var>,
    /// ... and its body as it runs inside a statement (functions.rs).
    pub code: Option<std::sync::Arc<crate::functions::Code>>,
}

impl CreateProcedure {
    pub fn kind(&self) -> &'static str {
        if self.returns.is_some() { "FUNCTION" } else { "PROCEDURE" }
    }
}

/// What an error, a warning or the end of the rows is caught by.
#[derive(Clone, Debug, PartialEq)]
pub enum On {
    Number(u16),
    State(String),
    Warning,
    NotFound,
    Exception,
}

#[derive(Clone, Debug)]
pub struct Handler {
    pub exit: bool,
    pub on: Vec<On>,
    pub then: Step,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Round {
    Forever,
    /// Asked before each round.
    While(String),
    /// Asked after each.
    Until(String),
}

/// SIGNAL and RESIGNAL: what is not said stays as it was.
#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub again: bool,
    pub state: Option<String>,
    pub message: Option<String>,
    pub errno: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Step {
    /// BEGIN ... END. The cursors by name (in lower case), with their queries.
    Block { label: Option<String>, body: Vec<Step>, cursors: Vec<(String, String)>, handlers: Vec<Handler> },
    Declare(Vec<Var>, Option<String>),
    /// SET variable = value.
    Let(String, String),
    /// A statement of the session's. `into`: the variables its INTO names (they
    /// stand in the text too). `rows`: it answers to the client with rows.
    Run { sql: String, into: Vec<String>, rows: bool },
    If(Vec<(String, Vec<Step>)>, Vec<Step>),
    /// None: no ELSE, and then no match is an error.
    Case(Option<String>, Vec<(String, Vec<Step>)>, Option<Vec<Step>>),
    Loop { label: Option<String>, round: Round, body: Vec<Step> },
    Leave(String),
    Iterate(String),
    /// Of a function.
    Return(String),
    Signal(Signal),
    Open(String),
    Fetch(String, Vec<String>),
    Close(String),
    /// GET DIAGNOSTICS: of a condition, or of the statement; what goes where.
    Diagnostics { condition: Option<u32>, take: Vec<(String, String)> },
}

/// What may be asked of a condition, and of a statement.
const OF_CONDITION: [&str; 3] = ["RETURNED_SQLSTATE", "MYSQL_ERRNO", "MESSAGE_TEXT"];
const OF_STATEMENT: [&str; 2] = ["NUMBER", "ROW_COUNT"];

/// The name of variable `n` in a text. (A name of one's own may hold any
/// character; a user variable's cannot without quotes.)
fn named(n: usize, name: &str) -> String {
    let mut out = format!("{}{}.", VAR, n);
    for b in name.bytes() {
        // (An odd one was written in quotes, and MySQL's titles have them.)
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' => out.push(b as char),
            b => out += &format!(".{:02x}", b),
        }
    }
    out
}

/// A piece of a statement within a CALL as the client wrote it: what an error
/// says, and the process list.
pub fn as_written(text: &str) -> Cow<'_, str> {
    match titled(text) {
        Cow::Borrowed(t) => crate::ansi::undone(t),
        Cow::Owned(t) => Cow::Owned(crate::ansi::undone(&t).into_owned()),
    }
}

/// The title of a column, with the variables named as the client wrote them.
/// (What the sql_mode changed is put back where the title is made, by token:
/// here nobody can tell it from a text of the client's with the same bytes.)
pub fn titled(text: &str) -> Cow<'_, str> {
    if !text.contains(VAR) {
        return Cow::Borrowed(text);
    }
    let mut parts = text.split(VAR);
    let mut out: Vec<u8> = parts.next().unwrap_or("").into();
    for p in parts {
        let Some((_, rest)) = p.split_once('.').filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) else {
            out.extend([VAR, p].concat().bytes());
            continue;
        };
        let (b, mut i, mut name, mut odd) = (rest.as_bytes(), 0, Vec::new(), false);
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
            match rest.get(i + 1..i + 3).filter(|_| b[i] == b'.').and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(x) => {
                    name.push(x);
                    odd = true;
                    i += 3;
                }
                None if b[i] == b'.' => break,
                None => {
                    name.push(b[i]);
                    i += 1;
                }
            }
        }
        let q: &[u8] = if odd { b"`" } else { b"" };
        out.extend([q, &name, q, &b[i..]].concat());
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// Is there a setting of this name?
fn setting(name: &str) -> bool {
    crate::session::variable(&format!("@@{}", name), &crate::exec::Session::default()).is_some() || crate::query::system_variable(name).is_some() || ["NAMES", "insert_id", "last_insert_id", "timestamp", "foreign_key_checks", "unique_checks", "sql_notes", "sql_log_bin"].iter().any(|k| name.eq_ignore_ascii_case(k))
}

fn not_yet<T>(what: &str) -> R<T> {
    told(format!("nadb does not run {} in a procedure yet", what))
}

/// CREATE PROCEDURE, for a session whose database is `db`. Nothing may stand
/// behind it but `;`.
pub fn read(sql: &str, db: &str) -> Result<CreateProcedure, ParseError> {
    let mut p = Parser::new(sql)?.in_db(db);
    let c = p.create_procedure()?;
    while p.eat_sym(";") {}
    if *p.peek() != Tok::End {
        return p.err("expected the end of the statement");
    }
    Ok(c)
}

/// The arguments of a CALL, and the procedure's name as it is written.
pub struct Call {
    pub name: String,
    pub args: Vec<String>,
}

pub fn call(sql: &str, db: &str) -> Result<Call, ParseError> {
    let mut p = Parser::new(sql)?.in_db(db);
    p.expect_kw("CALL")?;
    let name = p.table_name()?;
    let mut args = Vec::new();
    if p.eat_sym("(") && !p.eat_sym(")") {
        loop {
            let from = p.p;
            p.past(&[",", ")"], &[]);
            if p.p == from {
                return p.err("expected a value");
            }
            args.push(p.src[p.toks[from].start..p.toks[p.p - 1].end].to_string());
            if p.eat_sym(")") {
                break;
            }
            p.expect_sym(",")?;
        }
    }
    while p.eat_sym(";") {}
    if *p.peek() != Tok::End {
        return p.err("expected the end of the statement");
    }
    Ok(Call { name, args })
}

/// What is known where a step stands.
#[derive(Default)]
struct Known {
    /// (Name in lower case, its key as text), by scope.
    vars: Vec<Vec<(String, usize)>>,
    conditions: Vec<Vec<(String, On)>>,
    cursors: Vec<Vec<String>>,
    /// Labels around it, and whether ITERATE may go there.
    labels: Vec<(String, bool)>,
    n: usize,
    /// In a FUNCTION; and whether a RETURN was read.
    function: bool,
    returned: bool,
}

impl Known {
    fn var(&self, name: &str) -> Option<String> {
        let low = name.to_lowercase();
        self.vars.iter().rev().flatten().find(|v| v.0 == low).map(|v| named(v.1, name))
    }

    fn scope(&mut self) {
        self.vars.push(Vec::new());
        self.conditions.push(Vec::new());
        self.cursors.push(Vec::new());
    }

    fn end(&mut self) {
        self.vars.pop();
        self.conditions.pop();
        self.cursors.pop();
    }
}

/// How a run of tokens is read as a statement of its own.
#[derive(Clone, Copy, PartialEq)]
enum As {
    Statement,
    /// One value.
    Value,
    /// Values with commas.
    Values,
}

impl Parser<'_> {
    #[cold]
    #[inline(never)]
    pub(super) fn create_procedure(&mut self) -> R<CreateProcedure> {
        let function = self.trigger_next() == Some(Head::Function);
        self.create_routine().map_err(|e| match function {
            true => ParseError { msg: e.msg.replace("in a procedure yet", "in a function yet"), ..e },
            false => e,
        })
    }

    fn create_routine(&mut self) -> R<CreateProcedure> {
        self.expect_kw("CREATE")?;
        let mut definer = None;
        if self.eat_kw("DEFINER") {
            self.expect_sym("=")?;
            definer = Some(self.definer()?);
        }
        let function = self.eat_kw("FUNCTION");
        if !function {
            self.expect_kw("PROCEDURE")?;
        }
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
        // (Names without a database are of the procedure's.)
        let own = name.split_once('.').filter(|_| !name.starts_with('\u{2}')).map(|(d, _)| d.to_string());
        let outer = own.map(|d| self.db.replace(d));
        self.expect_sym("(")?;
        let (first, mut known, mut params) = (self.p, Known { function, ..Known::default() }, Vec::new());
        known.scope();
        while !self.is_sym(")") {
            if !params.is_empty() {
                self.expect_sym(",")?;
            }
            let mode = match self.peek() {
                Tok::Word(w) if !function && !matches!(self.peek_at(2), Tok::Sym("," | ")" | "(")) || matches!(self.peek_at(1), Tok::Quoted(_)) => match w.to_ascii_uppercase().as_str() {
                    "IN" => Some(Mode::In),
                    "OUT" => Some(Mode::Out),
                    "INOUT" => Some(Mode::InOut),
                    _ => None,
                },
                _ => None,
            };
            if mode.is_some() {
                self.bump();
            }
            let n = self.ident()?;
            if known.vars[0].iter().any(|v| v.0 == n.to_lowercase()) {
                return told(format!("Duplicate parameter: {}", n));
            }
            params.push((mode.unwrap_or(Mode::In), self.variables(vec![n], &mut known)?.remove(0)));
        }
        let params_text = if self.p == first { String::new() } else { self.as_sent(first) };
        self.expect_sym(")")?;
        let returns = if function { Some(self.returned(short)?) } else { None };
        let (mut comment, mut deterministic, mut access, mut invoker) = (String::new(), false, "CONTAINS SQL", false);
        loop {
            if self.eat_kw("COMMENT") {
                comment = self.string()?;
            } else if self.is_kw("LANGUAGE") {
                self.bump();
                if !self.eat_kw("SQL") {
                    return not_yet("LANGUAGE of another kind than SQL");
                }
            } else if self.is_kw("NOT") && self.is_kw_at(1, "DETERMINISTIC") {
                self.bump();
                self.bump();
                deterministic = false;
            } else if self.eat_kw("DETERMINISTIC") {
                deterministic = true;
            } else if let Some((a, b)) = [("CONTAINS", "CONTAINS SQL"), ("NO", "NO SQL"), ("READS", "READS SQL DATA"), ("MODIFIES", "MODIFIES SQL DATA")].into_iter().find(|(a, _)| self.is_kw(a) && self.is_kw_at(1, "SQL")) {
                access = b;
                (0..b.split(' ').count()).for_each(|_| { self.bump(); });
                let _ = a;
            } else if self.is_kw("SQL") && self.is_kw_at(1, "SECURITY") {
                self.bump();
                self.bump();
                invoker = self.eat_kw("INVOKER");
                if !invoker {
                    self.expect_kw("DEFINER")?;
                }
            } else {
                break;
            }
        }
        let first = self.p;
        let body = self.routine_step(&mut known)?;
        if function && !known.returned {
            let short = name.trim_start_matches('\u{2}');
            let full = if short.contains('.') && short == name { short.to_string() } else { self.db.as_deref().filter(|d| !d.is_empty()).map_or(short.to_string(), |d| format!("{}.{}", d, short)) };
            return told(format!("No RETURN found in FUNCTION {}", full));
        }
        let code = match &returns {
            None => None,
            Some(r) => Some(std::sync::Arc::new(crate::functions::made_ready(&body, r, self.db.as_deref().unwrap_or("")).or_else(told)?)),
        };
        if let Some(outer) = outer {
            self.db = outer;
        }
        let text = self.as_sent(first);
        Ok(CreateProcedure { name, if_not_exists, definer, params, params_text, comment, deterministic, access, invoker, text, body, returns, code })
    }

    /// The body of an event, as a procedure without parameters.
    pub(super) fn routine_body(&mut self, name: &str) -> R<CreateProcedure> {
        let first = self.p;
        let body = self.routine_step(&mut Known::default()).map_err(|e| ParseError { msg: e.msg.replace("in a procedure yet", "in an event yet"), ..e })?;
        let text = self.as_sent(first);
        Ok(CreateProcedure { name: name.into(), if_not_exists: false, definer: None, params: Vec::new(), params_text: String::new(), comment: String::new(), deterministic: false, access: "CONTAINS SQL", invoker: false, text, body, returns: None, code: None })
    }

    /// RETURNS type [CHARACTER SET ...] [COLLATE ...], of a function.
    fn returned(&mut self, name: &str) -> R<Var> {
        self.expect_kw("RETURNS")?;
        let from = self.p;
        let (ty, charset, collate) = self.type_of_variable()?;
        let text = self.src[self.toks[from].start..self.toks[self.p - 1].end].to_string();
        let name = name.trim_start_matches('\u{2}').to_string();
        let col = crate::fire::columns_of(std::slice::from_ref(&name), &ty, &charset, &collate, "routine").or_else(told)?.remove(0);
        Ok(Var { name, key: String::new(), col, ty: text })
    }

    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Sym(x) if *x == s)
    }

    /// The type behind these names, which are variables from here on.
    fn variables(&mut self, names: Vec<String>, known: &mut Known) -> R<Vec<Var>> {
        let from = self.p;
        let (ty, charset, collate) = self.type_of_variable()?;
        let text = self.src[self.toks[from].start..self.toks[self.p - 1].end].to_string();
        let mut out = Vec::new();
        for (name, col) in names.iter().zip(crate::fire::columns_of(&names, &ty, &charset, &collate, "routine").or_else(told)?) {
            known.n += 1;
            known.vars.last_mut().expect("a scope").push((name.to_lowercase(), known.n));
            out.push(Var { name: name.clone(), key: named(known.n, name).to_ascii_lowercase(), col, ty: text.clone() });
        }
        Ok(out)
    }

    /// Pass over what stands before one of these, outside brackets and CASE.
    fn past(&mut self, syms: &[&str], words: &[&str]) {
        let (mut depth, mut cases) = (0usize, 0usize);
        loop {
            match self.peek() {
                Tok::End => return,
                Tok::Sym(s) => {
                    if depth == 0 && cases == 0 && syms.contains(s) || *s == ";" {
                        return;
                    }
                    match *s {
                        "(" => depth += 1,
                        ")" => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                }
                Tok::Word(w) if self.p == 0 || self.toks[self.p - 1].tok != Tok::Sym(".") => {
                    if depth == 0 && cases == 0 && words.iter().any(|k| w.eq_ignore_ascii_case(k)) {
                        return;
                    }
                    if w.eq_ignore_ascii_case("CASE") {
                        cases += 1;
                    } else if w.eq_ignore_ascii_case("END") {
                        cases = cases.saturating_sub(1);
                    }
                }
                _ => {}
            }
            self.bump();
        }
    }

    /// The text of tokens `from` to here with its variables named as nadb
    /// names them, and what it says.
    fn with_variables(&self, from: usize, as_: As, known: &Known) -> R<(String, Stmt)> {
        self.taken(self.toks[from..self.p].to_vec(), as_, known)
    }

    fn taken(&self, own: Vec<Token>, as_: As, known: &Known) -> R<(String, Stmt)> {
        let sym = |i: usize, s: &[&str]| matches!(own.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if s.contains(x));
        let word = |i: usize, w: &[&str]| matches!(own.get(i).map(|t| &t.tok), Some(Tok::Word(x)) if w.iter().any(|w| x.eq_ignore_ascii_case(w)));
        let Some(last) = own.last().map(|t| t.end) else { return self.err("expected a value") };
        // What may be one, by its looks; and the numbers of a LIMIT, where
        // nothing but a number is read.
        let (mut may, mut limits) = (Vec::new(), Vec::new());
        for (i, t) in own.iter().enumerate() {
            let (Tok::Word(w) | Tok::Quoted(w)) = &t.tok else { continue };
            if sym(i + 1, &[".", "("]) || i > 0 && sym(i - 1, &["."]) {
                continue;
            }
            let Some(key) = known.var(w) else { continue };
            let limit = i > 0 && (word(i - 1, &["LIMIT", "OFFSET"]) || i > 2 && sym(i - 1, &[","]) && word(i - 3, &["LIMIT"]));
            if limit { limits.push((i, key)) } else { may.push((i, key)) }
        }
        // Each under a name that nothing else has: where that is read as the
        // name of a column, the variable stands.
        let mark = |i: usize| format!("nadb.mark.{}", i);
        let read = |marked: &[usize]| -> R<(Stmt, String)> {
            let mut toks: Vec<Token> = own.clone();
            marked.iter().for_each(|&i| toks[i].tok = Tok::Quoted(mark(i)));
            limits.iter().for_each(|(i, _)| toks[*i].tok = Tok::Num("1".into()));
            let at = |tok: Tok| Token { tok, start: own[0].start, end: own[0].start };
            match as_ {
                As::Statement => {}
                As::Value => {
                    toks.splice(0..0, [at(Tok::Word("SELECT".into())), at(Tok::Sym("("))]);
                    toks.push(Token { tok: Tok::Sym(")"), start: last, end: last });
                }
                As::Values => toks.insert(0, at(Tok::Word("SELECT".into()))),
            }
            toks.push(Token { tok: Tok::End, start: last, end: last });
            let mut p = Parser::of(self.src, toks);
            p.db = self.db.clone();
            let st = p.next_stmt()?;
            match st {
                Some(st) if *p.peek() == Tok::End => {
                    let said = if marked.is_empty() { String::new() } else { format!("{:?}", st.stmt) };
                    Ok((st.stmt, said))
                }
                _ => p.err("expected the end of the statement"),
            }
        };
        let is = |said: &str, i: usize| {
            let col = format!("Col(None, {:?})", mark(i));
            said.contains(&col) && !["values", "default"].iter().any(|f| said.contains(&format!("Func({:?}, [{}", f, col)))
        };
        let all: Vec<usize> = may.iter().map(|m| m.0).collect();
        let (stmt, mine): (Stmt, Vec<usize>) = match read(&all) {
            Ok((st, said)) => (st, all.into_iter().filter(|&i| is(&said, i)).collect()),
            // (A word of SQL may be a variable's name too: `date`, `day`. Then each by itself.)
            Err(_) => (read(&[])?.0, all.into_iter().filter(|&i| read(&[i]).is_ok_and(|(_, said)| is(&said, i))).collect()),
        };
        let mut puts: Vec<(usize, String)> = may.into_iter().filter(|m| mine.contains(&m.0)).chain(limits).collect();
        puts.sort();
        let (mut out, mut at) = (String::new(), own[0].start);
        for (i, key) in puts {
            out += &self.src[at..own[i].start];
            out += &key;
            at = own[i].end;
        }
        Ok((out + &self.src[at..last], stmt))
    }

    /// A value up to one of these.
    fn value_to(&mut self, syms: &[&str], words: &[&str], known: &Known) -> R<String> {
        let from = self.p;
        self.past(syms, words);
        if self.p == from {
            return self.err("expected a value");
        }
        Ok(self.with_variables(from, As::Value, known)?.0)
    }

    fn routine_steps(&mut self, ends: &[&str], known: &mut Known) -> R<Vec<Step>> {
        let mut out = Vec::new();
        while !ends.iter().any(|e| self.is_kw(e)) {
            if matches!(self.peek(), Tok::End) {
                return self.err(format!("expected {}", ends.join(" or ")));
            }
            out.push(self.routine_step(known)?);
            self.expect_sym(";")?;
        }
        Ok(out)
    }

    /// (THEN, ELSE and DO want at least one, as MySQL.)
    fn some_routine_steps(&mut self, ends: &[&str], known: &mut Known) -> R<Vec<Step>> {
        let out = self.routine_steps(ends, known)?;
        if out.is_empty() { self.err("expected a statement of the procedure") } else { Ok(out) }
    }

    fn routine_step(&mut self, known: &mut Known) -> R<Step> {
        self.nested(|p| p.routine_step_here(known))
    }

    fn routine_step_here(&mut self, known: &mut Known) -> R<Step> {
        // name: BEGIN | LOOP | WHILE | REPEAT
        let mut label = None;
        if matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) && matches!(self.peek_at(1), Tok::Sym(":")) {
            let l = self.ident()?;
            self.bump();
            if !["BEGIN", "LOOP", "WHILE", "REPEAT"].iter().any(|k| self.is_kw(k)) {
                return self.err("expected BEGIN, LOOP, WHILE or REPEAT behind the label");
            }
            if known.labels.iter().any(|x| x.0.eq_ignore_ascii_case(&l)) {
                return told(format!("Redefining label {}", l));
            }
            label = Some(l);
        }
        let from = self.p;
        let w = match self.peek() {
            Tok::Word(w) => w.to_ascii_uppercase(),
            Tok::Sym("(") => "SELECT".into(),
            _ => return self.err("expected a statement of the procedure"),
        };
        match w.as_str() {
            "BEGIN" => {
                self.bump();
                known.labels.extend(label.iter().map(|l| (l.clone(), false)));
                known.scope();
                let step = self.block(label.clone(), known)?;
                known.end();
                self.label_again(&label, known)?;
                Ok(step)
            }
            "LOOP" | "WHILE" | "REPEAT" => {
                self.bump();
                known.labels.extend(label.iter().map(|l| (l.clone(), true)));
                let (round, body) = match w.as_str() {
                    "WHILE" => {
                        let when = self.value_to(&[], &["DO"], known)?;
                        self.expect_kw("DO")?;
                        (Round::While(when), self.some_routine_steps(&["END"], known)?)
                    }
                    "REPEAT" => {
                        let body = self.some_routine_steps(&["UNTIL"], known)?;
                        self.expect_kw("UNTIL")?;
                        (Round::Until(self.value_to(&[], &["END"], known)?), body)
                    }
                    _ => (Round::Forever, self.some_routine_steps(&["END"], known)?),
                };
                self.expect_kw("END")?;
                self.expect_kw(&w)?;
                self.label_again(&label, known)?;
                Ok(Step::Loop { label: label.map(|l| l.to_lowercase()), round, body })
            }
            "IF" => {
                self.bump();
                let (mut arms, mut otherwise) = (Vec::new(), Vec::new());
                loop {
                    let when = self.value_to(&[], &["THEN"], known)?;
                    self.expect_kw("THEN")?;
                    arms.push((when, self.some_routine_steps(&["ELSEIF", "ELSE", "END"], known)?));
                    if !self.eat_kw("ELSEIF") {
                        break;
                    }
                }
                if self.eat_kw("ELSE") {
                    otherwise = self.some_routine_steps(&["END"], known)?;
                }
                self.expect_kw("END")?;
                self.expect_kw("IF")?;
                Ok(Step::If(arms, otherwise))
            }
            "CASE" => {
                self.bump();
                let of = if self.is_kw("WHEN") { None } else { Some(self.value_to(&[], &["WHEN"], known)?) };
                let (mut arms, mut otherwise) = (Vec::new(), None);
                while self.eat_kw("WHEN") {
                    let when = self.value_to(&[], &["THEN"], known)?;
                    self.expect_kw("THEN")?;
                    arms.push((when, self.some_routine_steps(&["WHEN", "ELSE", "END"], known)?));
                }
                if arms.is_empty() {
                    return self.err("expected WHEN");
                }
                if self.eat_kw("ELSE") {
                    otherwise = Some(self.some_routine_steps(&["END"], known)?);
                }
                self.expect_kw("END")?;
                self.expect_kw("CASE")?;
                Ok(Step::Case(of, arms, otherwise))
            }
            "LEAVE" | "ITERATE" => {
                self.bump();
                let l = self.ident()?;
                match known.labels.iter().rev().find(|x| x.0.eq_ignore_ascii_case(&l)) {
                    Some((_, true)) if w == "ITERATE" => Ok(Step::Iterate(l.to_lowercase())),
                    Some(_) if w == "LEAVE" => Ok(Step::Leave(l.to_lowercase())),
                    _ => told(format!("{} with no matching label: {}", w, l)),
                }
            }
            "DECLARE" => self.err("DECLARE stands at the start of a BEGIN ... END only"),
            "SET" => self.set_variables(known),
            "SIGNAL" | "RESIGNAL" => self.routine_signal(known),
            "GET" => self.diagnostics(known),
            "OPEN" | "CLOSE" | "FETCH" => {
                self.bump();
                if w == "FETCH" {
                    let next = self.eat_kw("NEXT");
                    if !self.eat_kw("FROM") && next {
                        return self.err("expected FROM");
                    }
                }
                let c = self.ident()?;
                if !known.cursors.iter().flatten().any(|x| *x == c.to_lowercase()) {
                    return told(format!("Undefined CURSOR: {}", c));
                }
                let c = c.to_lowercase();
                if w != "FETCH" {
                    return Ok(if w == "OPEN" { Step::Open(c) } else { Step::Close(c) });
                }
                self.expect_kw("INTO")?;
                let mut into = Vec::new();
                loop {
                    let v = self.ident()?;
                    into.push(known.var(&v).map_or_else(|| told(format!("Undeclared variable: {}", v)), Ok)?.to_ascii_lowercase());
                    if !self.eat_sym(",") {
                        return Ok(Step::Fetch(c, into));
                    }
                }
            }
            "RETURN" if known.function => {
                self.bump();
                known.returned = true;
                Ok(Step::Return(self.value_to(&[], &[], known)?))
            }
            "RETURN" => told("RETURN is only allowed in a FUNCTION"),
            "LOCK" | "UNLOCK" | "USE" | "CHECK" | "LOAD" => told(format!("{} is not allowed in stored procedures", if w == "LOAD" { "LOAD DATA" } else { &w })),
            "SELECT" | "WITH" | "TABLE" | "VALUES" => self.routine_select(known),
            "CALL" => {
                self.bump();
                let _ = self.table_name()?;
                if self.eat_sym("(") && !self.is_sym(")") {
                    let first = self.p;
                    self.past(&[")"], &[]);
                    let args = self.with_variables(first, As::Values, known)?.0;
                    self.expect_sym(")")?;
                    return Ok(Step::Run { sql: format!("{}{})", &self.src[self.toks[from].start..self.toks[first].start], args), into: Vec::new(), rows: false });
                }
                self.eat_sym(")");
                Ok(Step::Run { sql: self.src[self.toks[from].start..self.toks[self.p - 1].end].into(), into: Vec::new(), rows: false })
            }
            "DO" => {
                self.bump();
                let first = self.p;
                self.past(&[], &[]);
                Ok(Step::Run { sql: format!("DO {}", self.with_variables(first, As::Values, known)?.0), into: Vec::new(), rows: false })
            }
            "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "TRUNCATE" | "RENAME" | "CREATE" | "ALTER" | "DROP" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "ANALYZE" | "OPTIMIZE" | "REPAIR" | "CHECKSUM" | "COMMIT" | "ROLLBACK" | "START" | "SAVEPOINT"
            | "RELEASE" | "PREPARE" | "EXECUTE" | "DEALLOCATE" => self.routine_statement(known),
            _ if matches!(self.peek_at(1), Tok::Sym("=" | ":=" | ";") | Tok::End) => self.err("expected a statement of the procedure"),
            _ => not_yet(&w),
        }
    }

    /// END [label]
    fn label_again(&mut self, label: &Option<String>, known: &mut Known) -> R<()> {
        if label.is_some() {
            known.labels.pop();
        }
        if !matches!(self.peek(), Tok::Word(_) | Tok::Quoted(_)) {
            return Ok(());
        }
        let l = self.ident()?;
        if label.as_ref().is_some_and(|x| x.eq_ignore_ascii_case(&l)) { Ok(()) } else { told(format!("End-label {} without match", l)) }
    }

    /// Behind BEGIN, to its END.
    fn block(&mut self, label: Option<String>, known: &mut Known) -> R<Step> {
        let (mut body, mut cursors, mut handlers) = (Vec::new(), Vec::new(), Vec::new());
        while self.eat_kw("DECLARE") {
            if ["CONTINUE", "EXIT", "UNDO"].iter().any(|k| self.is_kw(k)) && self.is_kw_at(1, "HANDLER") {
                let exit = self.is_kw("EXIT");
                if self.is_kw("UNDO") {
                    return self.err("expected CONTINUE or EXIT");
                }
                self.bump();
                self.bump();
                self.expect_kw("FOR")?;
                let mut on = vec![self.condition(known)?];
                while self.eat_sym(",") {
                    on.push(self.condition(known)?);
                }
                if (1..on.len()).any(|i| on[..i].contains(&on[i])) {
                    return told("Duplicate handler declared in the same block");
                }
                if handlers.iter().any(|h: &Handler| h.on.iter().any(|x| on.contains(x))) {
                    return told("Duplicate handler declared in the same block");
                }
                // (No LEAVE or ITERATE goes out of it, as MySQL.)
                let labels = std::mem::take(&mut known.labels);
                let then = self.routine_step(known)?;
                known.labels = labels;
                handlers.push(Handler { exit, on, then });
            } else if self.is_kw_at(1, "CURSOR") {
                if !handlers.is_empty() {
                    return told("Cursor declaration after handler declaration");
                }
                let n = self.ident()?.to_lowercase();
                self.bump();
                self.expect_kw("FOR")?;
                if known.cursors.last().is_some_and(|c| c.contains(&n)) {
                    return told(format!("Duplicate cursor: {}", n));
                }
                let from = self.p;
                self.past(&[], &[]);
                match self.with_variables(from, As::Statement, known)? {
                    (sql, Stmt::Select(_)) => cursors.push((n.clone(), sql)),
                    _ => return self.err("a cursor is for a SELECT"),
                }
                known.cursors.last_mut().expect("in a block").push(n);
            } else if !cursors.is_empty() || !handlers.is_empty() {
                return told("Variable or condition declaration after cursor or handler declaration");
            } else if self.is_kw_at(1, "CONDITION") {
                let n = self.ident()?.to_lowercase();
                self.bump();
                self.expect_kw("FOR")?;
                if known.conditions.last().is_some_and(|c| c.iter().any(|x| x.0 == n)) {
                    return told(format!("Duplicate condition: {}", n));
                }
                let on = self.condition(&Known::default())?;
                if !matches!(on, On::Number(_) | On::State(_)) {
                    return self.err("expected SQLSTATE or a number");
                }
                known.conditions.last_mut().expect("in a block").push((n, on));
            } else {
                let mut names = vec![self.ident()?];
                while self.eat_sym(",") {
                    names.push(self.ident()?);
                }
                for (i, n) in names.iter().enumerate() {
                    if names[..i].iter().any(|x| x.to_lowercase() == n.to_lowercase()) || known.vars.last().is_some_and(|s| s.iter().any(|v| v.0 == n.to_lowercase())) {
                        return told(format!("Duplicate variable: {}", n));
                    }
                }
                // (Its DEFAULT does not see the names it gives.)
                let scope = known.vars.last().expect("in a block").len();
                let vars = self.variables(names, known)?;
                let default = if self.eat_kw("DEFAULT") {
                    let own = known.vars.last_mut().expect("in a block").split_off(scope);
                    let v = self.value_to(&[], &[], known)?;
                    known.vars.last_mut().expect("in a block").extend(own);
                    Some(v)
                } else {
                    None
                };
                body.push(Step::Declare(vars, default));
            }
            self.expect_sym(";")?;
        }
        body.append(&mut self.routine_steps(&["END"], known)?);
        self.expect_kw("END")?;
        Ok(Step::Block { label: label.map(|l| l.to_lowercase()), body, cursors, handlers })
    }

    fn sqlstate(&mut self) -> R<String> {
        self.expect_kw("SQLSTATE")?;
        self.eat_kw("VALUE");
        let state = self.string()?;
        if is_state(&state) { Ok(state) } else { told(format!("Bad SQLSTATE: '{}'", state)) }
    }

    fn condition(&mut self, known: &Known) -> R<On> {
        if self.is_kw("SQLSTATE") {
            return Ok(On::State(self.sqlstate()?));
        }
        if let Tok::Num(n) = self.peek().clone() {
            self.bump();
            return match n.parse::<u16>() {
                Ok(n) if n > 0 => Ok(On::Number(n)),
                _ => told(format!("Incorrect CONDITION value: '{}'", n)),
            };
        }
        if self.eat_kw("SQLWARNING") {
            return Ok(On::Warning);
        }
        if self.eat_kw("SQLEXCEPTION") {
            return Ok(On::Exception);
        }
        if self.is_kw("NOT") && self.is_kw_at(1, "FOUND") {
            self.bump();
            self.bump();
            return Ok(On::NotFound);
        }
        let n = self.ident()?;
        known.conditions.iter().rev().flatten().find(|c| c.0 == n.to_lowercase()).map(|c| c.1.clone()).map_or_else(|| told(format!("Undefined CONDITION: {}", n)), Ok)
    }

    /// SET a = 1, @b = 2, sql_mode = '': one step for each.
    fn set_variables(&mut self, known: &Known) -> R<Step> {
        self.expect_kw("SET")?;
        let mut out = Vec::new();
        loop {
            let from = self.p;
            let scope = ["GLOBAL", "SESSION", "LOCAL", "PERSIST", "PERSIST_ONLY"].iter().any(|k| self.is_kw(k)) && !matches!(self.peek_at(1), Tok::Sym("=" | ":="));
            if !scope && ["PASSWORD", "ROLE", "DEFAULT", "RESOURCE"].iter().any(|k| self.is_kw(k)) && !matches!(self.peek_at(1), Tok::Sym("=" | ":=")) || self.is_kw("PASSWORD") {
                return not_yet("SET of a password or a role");
            }
            if !scope && matches!(self.peek_at(1), Tok::Sym("=" | ":=")) {
                let (Tok::Word(name) | Tok::Quoted(name)) = self.peek().clone() else { return self.err("expected a variable") };
                let key = if name.starts_with('@') { None } else { known.var(&name) };
                self.bump();
                self.bump();
                let value = self.value_to(&[","], &[], known)?;
                out.push(match key {
                    Some(k) => Step::Let(k.to_ascii_lowercase(), value),
                    None if name.starts_with('@') && !name.starts_with("@@") => Step::Run { sql: format!("SET {} = {}", name, value), into: Vec::new(), rows: false },
                    None if name.starts_with("@@") || setting(&name) => Step::Run { sql: format!("SET {} = {}", name, value), into: Vec::new(), rows: false },
                    None => return told(format!("Unknown system variable '{}'", name)),
                });
            } else {
                // (SESSION x = ..., NAMES, TRANSACTION: as written.)
                let at = self.peek_at(usize::from(scope)).clone();
                if !matches!(self.peek_at(2), Tok::Sym("=" | ":=")) && !matches!(&at, Tok::Word(w) if ["NAMES", "CHARACTER", "CHARSET", "TRANSACTION"].iter().any(|k| w.eq_ignore_ascii_case(k))) {
                    return self.err("expected = after the variable");
                }
                self.past(&[","], &[]);
                if self.p == from {
                    return self.err("expected a variable");
                }
                let mut sql = self.src[self.toks[from].start..self.toks[self.p - 1].end].to_string();
                if sql.to_ascii_lowercase().contains("nadb.token") {
                    return not_yet("SET nadb.token");
                }
                if scope && matches!(self.toks.get(from + 2).map(|t| &t.tok), Some(Tok::Sym("=" | ":="))) {
                    let value = self.with_variables(from + 3, As::Value, known)?.0;
                    sql = format!("{}{}", &self.src[self.toks[from].start..self.toks[from + 3].start], value);
                }
                out.push(Step::Run { sql: format!("SET {}", sql), into: Vec::new(), rows: false });
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(if out.len() == 1 { out.remove(0) } else { Step::Block { label: None, body: out, cursors: Vec::new(), handlers: Vec::new() } })
    }

    fn routine_signal(&mut self, known: &Known) -> R<Step> {
        let again = self.eat_kw("RESIGNAL");
        if !again {
            self.expect_kw("SIGNAL")?;
        }
        let mut s = Signal { again, state: None, message: None, errno: None };
        if self.is_kw("SQLSTATE") {
            s.state = Some(self.sqlstate()?);
        } else if !(again && (self.is_kw("SET") || matches!(self.peek(), Tok::Sym(";") | Tok::End))) {
            s.state = match self.condition(known)? {
                On::State(x) => Some(x),
                _ => return told("SIGNAL/RESIGNAL can only use a CONDITION defined with SQLSTATE"),
            };
        }
        if self.eat_kw("SET") {
            loop {
                let item = self.ident()?.to_ascii_uppercase();
                self.expect_sym("=")?;
                let v = self.value_to(&[","], &[], known)?;
                let to = match item.as_str() {
                    "MESSAGE_TEXT" => &mut s.message,
                    "MYSQL_ERRNO" => &mut s.errno,
                    _ => return not_yet(&format!("SIGNAL ... SET {}", item)),
                };
                if to.replace(v).is_some() {
                    return told(format!("Duplicate condition information item '{}'", item));
                }
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(Step::Signal(s))
    }

    /// GET [CURRENT | STACKED] DIAGNOSTICS [CONDITION n] target = item, ...
    fn diagnostics(&mut self, known: &Known) -> R<Step> {
        self.expect_kw("GET")?;
        let _ = self.eat_kw("CURRENT") || self.eat_kw("STACKED");
        self.expect_kw("DIAGNOSTICS")?;
        let mut condition = None;
        if self.eat_kw("CONDITION") {
            condition = match self.bump() {
                Tok::Num(n) => n.parse().ok(),
                _ => return not_yet("GET DIAGNOSTICS CONDITION with a number that is worked out"),
            };
        }
        let mut take = Vec::new();
        loop {
            let to = match self.peek().clone() {
                Tok::Word(w) if w.starts_with('@') && !w.starts_with("@@") => {
                    self.bump();
                    w.to_ascii_lowercase()
                }
                _ => {
                    let v = self.ident()?;
                    known.var(&v).map_or_else(|| told(format!("Undeclared variable: {}", v)), Ok)?.to_ascii_lowercase()
                }
            };
            self.expect_sym("=")?;
            let item = self.ident()?.to_ascii_uppercase();
            if !(if condition.is_some() { &OF_CONDITION[..] } else { &OF_STATEMENT[..] }).contains(&item.as_str()) {
                return not_yet(&format!("GET DIAGNOSTICS ... {}", item));
            }
            take.push((to, item));
            if !self.eat_sym(",") {
                return Ok(Step::Diagnostics { condition, take });
            }
        }
    }

    /// A query, with INTO or for the client.
    fn routine_select(&mut self, known: &Known) -> R<Step> {
        let from = self.p;
        self.past(&[], &[]);
        let mut own = self.toks[from..self.p].to_vec();
        let (mut depth, mut at) = (0usize, None);
        for (i, t) in own.iter().enumerate() {
            match &t.tok {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth = depth.saturating_sub(1),
                Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case("INTO") => {
                    at = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(at) = at else {
            let (sql, st) = self.taken(own, As::Statement, known)?;
            return Ok(Step::Run { sql, into: Vec::new(), rows: matches!(st, Stmt::Select(_)) });
        };
        let (mut i, mut names) = (at + 1, Vec::new());
        loop {
            let (Some(Tok::Word(w)) | Some(Tok::Quoted(w))) = own.get(i).map(|t| &t.tok) else { return self.err("expected a variable behind INTO") };
            if ["OUTFILE", "DUMPFILE"].iter().any(|k| w.eq_ignore_ascii_case(k)) {
                return not_yet("SELECT INTO a file");
            }
            names.push(if w.starts_with('@') { w.clone() } else { known.var(w).map_or_else(|| told(format!("Undeclared variable: {}", w)), Ok)? });
            i += 1;
            if !matches!(own.get(i).map(|t| &t.tok), Some(Tok::Sym(","))) {
                break;
            }
            i += 1;
        }
        own.drain(at..i);
        // (INTO may stand in the middle; the rest is one text with a hole.)
        let first = own[..at].to_vec();
        let (sql, st) = self.taken_around(first, own, known)?;
        if !matches!(st, Stmt::Select(_)) {
            return self.err("INTO takes a SELECT");
        }
        Ok(Step::Run { sql: format!("{} INTO {}", sql, names.join(", ")), into: names.into_iter().map(|n| n.to_ascii_lowercase()).collect(), rows: false })
    }

    /// The text of `all`, whose tokens after the first `head` stand further on
    /// in the source.
    fn taken_around(&self, head: Vec<Token>, all: Vec<Token>, known: &Known) -> R<(String, Stmt)> {
        if all.len() == head.len() {
            return self.taken(all, As::Statement, known);
        }
        // Read as one text of its own, without what was between.
        let (a, b) = (&all[..head.len()], &all[head.len()..]);
        let text = format!("{} {}", &self.src[a[0].start..a[a.len() - 1].end], &self.src[b[0].start..b[b.len() - 1].end]);
        let mut p = Parser::new(&text)?;
        p.db = self.db.clone();
        let mut toks = std::mem::take(&mut p.toks);
        toks.pop();
        p.toks.push(Token { tok: Tok::End, start: 0, end: 0 });
        p.taken(toks, As::Statement, known)
    }

    /// One that nadb runs as it runs it outside.
    fn routine_statement(&mut self, known: &Known) -> R<Step> {
        let from = self.p;
        let words: Vec<String> = (0..4).map(|i| if let Tok::Word(w) = self.peek_at(i) { w.to_ascii_uppercase() } else { String::new() }).collect();
        let w = |i: usize| words[i].as_str();
        if matches!(w(0), "CREATE" | "DROP" | "ALTER") {
            const ROUTINES: [&str; 4] = ["PROCEDURE", "FUNCTION", "TRIGGER", "EVENT"];
            // (DEFINER = a CREATE names stands before what it makes.)
            let kind = ROUTINES.into_iter().find(|k| w(1) == *k).or_else(|| (self.trigger_next() == Some(Head::Trigger)).then_some("TRIGGER")).or_else(|| (self.trigger_next() == Some(Head::Procedure)).then_some("PROCEDURE")).or_else(|| (self.trigger_next() == Some(Head::Function)).then_some("FUNCTION"));
            match kind.or_else(|| (self.trigger_next() == Some(Head::Event)).then_some("EVENT")) {
                Some("EVENT") if w(0) != "DROP" => return told("Recursion of EVENT DDL statements is forbidden when body is present"),
                Some(k) if w(0) == "CREATE" => return told(format!("Can't create a {} from within another stored routine", k)),
                Some(k @ ("PROCEDURE" | "FUNCTION")) => return told(format!("Can't drop or alter a {} from within another stored routine", k)),
                _ => {}
            }
        }
        self.past(&[], &[]);
        if matches!(w(0), "PREPARE" | "EXECUTE" | "DEALLOCATE") || w(0) == "DROP" && w(1) == "PREPARE" {
            return Ok(Step::Run { sql: self.src[self.toks[from].start..self.toks[self.p - 1].end].into(), into: Vec::new(), rows: false });
        }
        let (sql, st) = self.with_variables(from, As::Statement, known)?;
        let rows = match &st {
            Stmt::Show(Show::Other(what)) if matches!(what.as_str(), "WARNINGS" | "ERRORS" | "COUNT") => return not_yet(&format!("SHOW {}", what)),
            Stmt::Show(_) | Stmt::Select(_) => true,
            Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::CreateTable(_) | Stmt::DropTable { .. } | Stmt::AlterTable(_) | Stmt::CreateView(_) | Stmt::DropView { .. } | Stmt::Truncate(_) | Stmt::RenameTable(_) | Stmt::DropDatabase { .. } | Stmt::DropTrigger { .. } => false,
            Stmt::Begin | Stmt::Commit | Stmt::Rollback | Stmt::Savepoint(_) | Stmt::RollbackTo(_) | Stmt::ReleaseSavepoint(_) => false,
            Stmt::Other(_) if w(0) == "CREATE" && matches!(w(1), "DATABASE" | "SCHEMA") => false,
            _ => return not_yet(format!("{} {}", w(0), w(1)).trim_end()),
        };
        Ok(Step::Run { sql, into: Vec::new(), rows })
    }
}

#[cfg(test)]
#[path = "procedure_tests.rs"]
mod tests;
