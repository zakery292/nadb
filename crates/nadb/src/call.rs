//! CALL (docs/20-procedures.md section 2): the body of a procedure is run
//! here, on the thread of the client's connection. Each of its statements
//! goes the way it would go had the client sent it; what stands around them
//! (variables, loops, handlers) is worked out here. nadb never runs a CALL
//! again, whole or in part.

use super::*;
use nadb_sql::acl::Who;
use nadb_sql::catalog::ColDef;
use nadb_sql::parser::procedure::{self, as_written, Handler, Mode, On, Round, Signal, Step, VAR};
use nadb_sql::procs::{self, Procedure};
use nadb_sql::value::Value;

/// CALLs inside each other.
const DEEP: usize = 16;
const MULTI_RESULTS: u32 = 1 << 17;
const PS_MULTI_RESULTS: u32 = 1 << 18;
const ST_OUT_PARAMS: u16 = 0x1000;
/// Procedures a connection keeps read.
const KEPT: usize = 64;
/// What a CASE compares is held under this name.
const CASE: &str = "@nadb.var.0.case";

/// Code, SQLSTATE, text.
type Told = (u16, String, String);

/// What a connection knows of the CALL it runs.
#[derive(Default)]
pub(super) struct State {
    /// The procedures that run, outermost first (`db.name`, lower case).
    names: Vec<String>,
    /// The variables of the innermost, by their key.
    cols: HashMap<String, ColDef>,
    /// The error its last statement ended with.
    told: Option<Told>,
    one: One,
    /// The rows of a cursor go here, not to the client.
    grab: Option<Rows>,
    /// Whose rights count, and who USER() is.
    acting: Option<(Who, String)>,
    /// What the client said it reads.
    caps: u32,
    /// While a prepared statement runs: which arguments of a CALL are its `?`.
    sent: Vec<bool>,
    /// The port itself asks for a procedure's text.
    loads: bool,
    read: HashMap<String, Arc<Procedure>>,
}

/// What belongs to one CALL of the client, with all CALLs inside it. It is new
/// with each, and gone when it ends, however it ends (`Conn::call`).
#[derive(Default)]
struct One {
    /// The client has a part of an answer that failed: no handler of any of
    /// them takes an error from then on, since nothing can follow but that.
    cut: bool,
    /// The row that is sent holds the OUT parameters.
    out: bool,
}

#[derive(Default)]
struct Rows {
    width: usize,
    rows: std::collections::VecDeque<Vec<String>>,
    /// Their share of the result memory.
    _held: nadb_sql::query::Charge,
}

impl State {
    pub(super) fn client(&mut self, caps: u32) {
        // (Who sends several statements reads several answers.)
        self.caps = caps | if caps & 0x0001_0000 != 0 { MULTI_RESULTS } else { 0 };
    }

    pub(super) fn runs(&self) -> bool {
        !self.names.is_empty()
    }

    pub(super) fn caught(&mut self, code: u16, state: &str, msg: &str) {
        self.told = Some((code, state.into(), as_written(msg).into_owned()));
    }

    /// An answer of which the client has a part has failed.
    pub(super) fn cut(&mut self) {
        self.one.cut |= self.runs();
    }

    pub(super) fn acting(&self) -> bool {
        self.acting.is_some()
    }

    /// The words of a statement that say so.
    pub(super) fn acts(&self) -> String {
        let hex = |s: &str| crate::server::hex(s.as_bytes());
        self.acting.as_ref().map(|((u, h), c)| format!(" definer:{}@{} caller:{}", hex(u), hex(h), hex(c))).unwrap_or_default()
    }

    pub(super) fn fill(&self, s: &mut nadb_sql::exec::Session) {
        if let Some(((u, h), c)) = &self.acting {
            (s.user, s.host, s.caller) = (u.clone(), h.clone(), Some(c.clone()));
        }
    }

    pub(super) fn grabs(&self) -> bool {
        self.grab.is_some()
    }

    pub(super) fn streams(&self, binary: bool) -> bool {
        !self.grabs() && self.may_answer(binary).is_ok()
    }

    pub(super) fn grabbed(&mut self, width: usize, rows: Vec<Vec<String>>) -> Result<(), String> {
        let held = nadb_sql::query::Charge::default();
        held.add(rows.iter().flatten().map(|v| v.len() + 24).sum())?;
        self.grab = Some(Rows { width, rows: rows.into(), _held: held });
        Ok(())
    }

    /// May rows go to the client now? It has to read several answers then.
    pub(super) fn may_answer(&self, binary: bool) -> Result<(), (u16, &'static str, String)> {
        match self.names.last() {
            Some(n) if self.caps & if binary { PS_MULTI_RESULTS | MULTI_RESULTS } else { MULTI_RESULTS } == 0 => Err((1312, "0A000", format!("PROCEDURE {} can't return a result set in the given context", n))),
            _ => Ok(()),
        }
    }

    /// Said beside the statement that asks for a procedure's text: only then is
    /// it answered (procs::show_code).
    pub(super) fn asks(&self) -> &'static str {
        if self.loads { " calls:1" } else { "" }
    }

    /// Of a CALL prepared as `text`, with its `?` at `at`: which arguments are one.
    fn marks(text: &str, at: &[usize]) -> Vec<bool> {
        if !text.trim_start().get(..4).is_some_and(|w| w.eq_ignore_ascii_case("CALL")) {
            return Vec::new();
        }
        // (A name in the place of each: the reader knows no `?`.)
        const MARK: &str = "@nadb.sent";
        let (mut told, mut from) = (String::new(), 0);
        for &i in at {
            told += &text[from..i];
            told += MARK;
            from = i + 1;
        }
        told += &text[from..];
        procedure::call(&told, "x").map(|c| c.args.iter().map(|a| a == MARK).collect()).unwrap_or_default()
    }
}

/// How a step ended.
#[derive(PartialEq)]
enum Flow {
    Next,
    Leave(String),
    Iterate(String),
    /// To the end of the block of this number: its EXIT handler ran.
    Exit(usize),
    /// An error that no handler took (`State::told`).
    Fail,
}

struct Block<'a> {
    handlers: &'a [Handler],
    cursors: HashMap<&'a str, (&'a str, Option<Rows>)>,
}

struct Frame<'a> {
    blocks: Vec<Block<'a>>,
    /// The blocks whose handlers a running handler does not see.
    hidden: Vec<std::ops::Range<usize>>,
    /// What the running handlers were called for.
    conditions: Vec<Told>,
    binary: bool,
    looked: Instant,
}

fn same(l: &Option<String>, to: &str) -> bool {
    l.as_deref() == Some(to)
}

/// No handler takes these: it is not known what ran, or nothing more is to.
fn is_final(code: u16) -> bool {
    matches!(code, 1053 | 1317 | 3024)
}

/// How well a handler fits: a number before a state before a class.
fn fits(h: &Handler, code: u16, state: &str) -> u8 {
    h.on.iter()
        .map(|o| match o {
            On::Number(n) => 3 * u8::from(*n == code),
            On::State(s) => 2 * u8::from(s == state),
            On::Warning => u8::from(state.starts_with("01")),
            On::NotFound => u8::from(state.starts_with("02")),
            On::Exception => u8::from(!["00", "01", "02"].iter().any(|c| state.starts_with(c))),
        })
        .max()
        .unwrap_or(0)
}

impl Conn {
    /// Run what the client prepared as `text`. (Whether its CALL is reached or
    /// not, nothing of it is left for the next statement.)
    pub(super) fn with_marks<R>(&mut self, text: &str, at: &[usize], run: impl FnOnce(&mut Self) -> R) -> R {
        self.call.sent = State::marks(text, at);
        let ran = run(self);
        self.call.sent.clear();
        ran
    }

    pub(super) fn call(&mut self, sql: &str, binary: bool, more: bool) -> bool {
        if self.call.runs() {
            return self.call_here(sql, binary, more);
        }
        self.call.one = One::default();
        let ok = self.call_here(sql, binary, more);
        self.call.one = One::default();
        ok
    }

    /// The body of an event, by itself. In the zone it was made in.
    pub(super) fn event(&mut self, p: &Arc<Procedure>) -> Result<(), (u16, String)> {
        self.call.one = One::default();
        // (Rows that it SELECTs go nowhere, as MySQL's.)
        self.call.client(MULTI_RESULTS);
        // (USER() in it.)
        let definer = p.definer.rsplit_once('@').map_or((p.definer.clone(), "%".into()), |(u, h)| (u.into(), h.into()));
        self.call.acting = Some((definer, "event_scheduler@localhost".into()));
        let ok = self.call_it(p.clone(), &[], &[], false, false);
        self.call.one = One::default();
        if ok {
            return Ok(());
        }
        Err(self.warned.list.last().map_or((self.refused, "no reason given".into()), |w| (w.code, w.text.clone())))
    }

    fn call_here(&mut self, sql: &str, binary: bool, more: bool) -> bool {
        self.typed_at = None;
        // (A `?` is the client's own, not of a CALL in a body.)
        let sent = if self.call.runs() { Vec::new() } else { self.call.sent.clone() };
        let c = match procedure::call(sql, &self.db) {
            Ok(c) => c,
            Err(e) => {
                self.err(1064, "42000", &format!("You have an error in your SQL syntax: {}", e));
                return false;
            }
        };
        let Some(p) = self.procedure(&c.name) else { return false };
        self.call_it(p, &c.args, &sent, binary, more)
    }

    fn call_it(&mut self, p: Arc<Procedure>, args: &[String], sent: &[bool], binary: bool, more: bool) -> bool {
        let name = p.name.to_lowercase();
        if self.call.names.contains(&name) {
            self.err(1456, "HY000", &format!("Recursive limit 0 (as set by the max_sp_recursion_depth variable) was exceeded for routine {}", p.name.split_once('.').map_or("", |n| n.1)));
            return false;
        }
        if self.call.names.len() >= DEEP {
            self.err(1456, "HY000", &format!("nadb runs procedures that call each other at most {} deep: {}", DEEP, p.name));
            return false;
        }
        let params = &p.made.params;
        if params.len() != args.len() {
            self.err(1318, "42000", &format!("Incorrect number of arguments for PROCEDURE {}; expected {}, got {}", p.name, params.len(), args.len()));
            return false;
        }
        // Where each OUT goes: a variable, or with `?` a row of its own.
        let mut to = Vec::new();
        for (i, ((mode, _), a)) in params.iter().zip(args).enumerate() {
            let var = a.starts_with('@') && !a.starts_with("@@") && nadb_sql::lexer::tokenize(a).is_ok_and(|t| t.len() == 2);
            let mark = binary && sent.get(i) == Some(&true);
            if *mode != Mode::In && !var && !mark {
                self.err(1414, "42000", &format!("OUT or INOUT argument {} for routine {} is not a variable or NEW pseudo-variable in BEFORE trigger", i + 1, p.name));
                return false;
            }
            to.push(var.then(|| a.to_ascii_lowercase()));
        }
        let mut given = Vec::new();
        for ((mode, _), a) in params.iter().zip(args) {
            given.push(match mode {
                Mode::Out => Value::Null,
                _ => match self.worth(a) {
                    Some(v) => v,
                    None => return false,
                },
            });
        }
        // The session as the body has it, and back at the end.
        let aside = self.aside.take();
        let db = std::mem::replace(&mut self.db, p.name.split_once('.').map_or(String::new(), |n| n.0.into()));
        let mode = self.set.sql_mode.replace(p.mode.clone());
        self.sql.opts = self.set.frame();
        let keys: Vec<String> = self.vars.keys().filter(|k| k.starts_with(VAR)).cloned().collect();
        let own: Vec<(String, String)> = keys.into_iter().filter_map(|k| self.vars.remove_entry(&k)).collect();
        let cols = std::mem::take(&mut self.call.cols);
        let acting = if p.made.invoker {
            self.call.acting.clone()
        } else {
            let caller = self.call.acting.as_ref().map_or_else(|| format!("{}@{}", if self.user.is_empty() { "root" } else { &self.user }, self.from), |a| a.1.clone());
            Some((p.definer.rsplit_once('@').map_or((p.definer.clone(), "%".into()), |(u, h)| (u.into(), h.into())), caller))
        };
        let acting = std::mem::replace(&mut self.call.acting, acting);
        self.call.names.push(name);
        (self.call.told, self.row_count) = (None, 0);

        let mut ok = true;
        for ((_, v), x) in params.iter().zip(given) {
            self.call.cols.insert(v.key.clone(), v.col.clone());
            ok = ok && self.assign(&v.key, x);
        }
        ok = ok && {
            let mut f = Frame { blocks: Vec::new(), hidden: Vec::new(), conditions: Vec::new(), binary, looked: Instant::now() };
            self.step(&p.made.body, &mut f) != Flow::Fail
        };
        let mut out = Vec::new();
        if ok {
            for ((mode, v), to) in params.iter().zip(to).filter(|(p, _)| p.0 != Mode::In) {
                let _ = mode;
                match self.worth(&v.key) {
                    Some(x) => out.push((v.clone(), to, x)),
                    None => ok = false,
                }
            }
        }

        self.call.names.pop();
        let told = self.call.told.take();
        self.call.acting = acting;
        self.call.cols = cols;
        self.vars.retain(|k, _| !k.starts_with(VAR));
        self.vars.extend(own);
        self.set.sql_mode = mode;
        self.db = db;
        self.aside = aside;
        self.sql.opts = self.set.frame();
        let _ = self.hold_vars();
        if !ok {
            let (code, state, msg) = told.unwrap_or_else(|| (1105, "HY000".into(), "the procedure ended without saying why".into()));
            self.err(code, &state, &msg);
            return false;
        }
        let n = self.row_count;
        let (mut kept, mut row) = (true, Vec::new());
        for (v, to, x) in out {
            match to {
                Some(k) if self.call.cols.contains_key(&k) => kept = kept && self.assign(&k, x),
                Some(k) => {
                    let (lit, coll) = procs::plain(&x, &v.col);
                    self.vars.insert(k, coll.map_or(lit.clone(), |c| crate::uservars::tagged(lit, c)));
                    if let Err(e) = self.hold_vars() {
                        self.err(1038, "HY001", &e);
                        kept = false;
                    }
                }
                None => row.push((v, x)),
            }
        }
        if !kept {
            return false;
        }
        if !row.is_empty() && self.call.caps & PS_MULTI_RESULTS != 0 && !self.call.runs() {
            self.out_params(&row);
        }
        self.ok(n.max(0) as u64, 0, more, "");
        true
    }

    /// The parameters sent as `?`, as a row that is marked as theirs.
    fn out_params(&mut self, row: &[(procedure::Var, Value)]) {
        let set = nadb_sql::query::ResultSet { columns: row.iter().map(|(v, _)| nadb_sql::query::Column { kind: Some(v.col.kind.clone()), ..nadb_sql::query::Column::computed(v.name.clone()) }).collect(), rows: vec![row.iter().map(|r| r.1.clone()).collect()], ..Default::default() };
        let json = crate::server::result_json(&set, 0, 0, &Default::default());
        self.call.one.out = true; // (`status`: the mark)
        self.answer(&json, true, true, false);
        self.call.one.out = false;
    }

    /// The bits of a status that a CALL gives.
    pub(super) fn call_status(&self) -> u16 {
        if self.call.one.out { ST_OUT_PARAMS | ST_MORE_RESULTS } else { 0 }
    }

    /// The procedure of that name, if it may be run: asked each time, read
    /// once.
    fn procedure(&mut self, name: &str) -> Option<Arc<Procedure>> {
        if self.db.is_empty() && !name.contains('.') {
            self.err(1046, "3D000", "No database selected");
            return None;
        }
        let db = if self.db.is_empty() { "main".to_string() } else { self.db.clone() };
        let q = |n: &str| format!("`{}`", n.replace('`', "``"));
        let sql = format!("SHOW PROCEDURE CODE {}", name.splitn(2, '.').map(q).collect::<Vec<_>>().join("."));
        self.sql.who = self.of_me(false);
        self.call.loads = true;
        let ans = self.run_checked(&db, &sql, None);
        self.call.loads = false;
        self.sql.who.clear();
        self.lost_tx(&ans);
        let j = parse_json(&ans).filter(|j| j.get("ok") == Some(&J::Bool(true)));
        let row = j.as_ref().and_then(|j| if let Some(J::Arr(r)) = j.get("rows") { r.first() } else { None });
        let Some(J::Arr(row)) = row else {
            // (A Peacekeeper from before procedures finds none, and says no more.)
            match j {
                Some(_) => self.err(1235, "42000", "CALL is not supported yet: the node that leads runs a version without procedures. Upgrade every node."),
                None => {
                    self.answer(&ans, false, false, false);
                }
            };
            return None;
        };
        let text = |i: usize| row.get(i).and_then(|t| t.str()).unwrap_or_default().to_string();
        let key = format!("{}.{}", text(0), text(4));
        if let Some(p) = self.call.read.get(&key) {
            return Some(p.clone());
        }
        match procs::of_code(&text(0), &text(4)) {
            Ok(p) => {
                if self.call.read.len() >= KEPT {
                    self.call.read.clear();
                }
                let p = Arc::new(p);
                self.call.read.insert(key, p.clone());
                Some(p)
            }
            Err(e) => {
                self.err(1457, "HY000", &format!("Failed to load routine {}: {}", name, e));
                None
            }
        }
    }

    // ---------- values ----------

    /// The value of an expression; None: an error was told.
    fn worth(&mut self, text: &str) -> Option<Value> {
        let put = put_vars(text, &self.vars).unwrap_or_else(|| text.to_string());
        let put = match self.with_locks(&format!("SELECT ({})", put)) {
            Ok(None) => put,
            Ok(Some(s)) => s.trim_start()[6..].to_string(),
            Err((code, state, msg)) => {
                self.err(code, state, &msg);
                return None;
            }
        };
        let mut ctx = local_ctx();
        ctx.more.stop = Some(self.process.stopper());
        if contains_ci(text, "SLEEP") || contains_ci(text, "BENCHMARK") {
            ctx.more.pause = patience(self.io.r.get_ref(), self.process.stopper(), None);
        }
        let v = match self.value_of(&put, &mut ctx) {
            Err(e) if e.starts_with("only an expression") => match self.value_read(&put) {
                Ok(lit) => self.value_of(crate::uservars::parts(&lit).0, &mut ctx),
                Err(ans) => {
                    self.lost_tx(&ans);
                    self.answer(&ans, false, false, false);
                    return None;
                }
            },
            v => v,
        };
        self.hear(ctx.more.warned());
        v.map_err(|e| {
            let (code, state) = error_code("statement", &e);
            self.err(code, state, &e)
        })
        .ok()
    }

    /// A variable of the procedure takes this value, as a column would.
    fn assign(&mut self, key: &str, v: Value) -> bool {
        let Some(col) = self.call.cols.get(key) else {
            // (GET DIAGNOSTICS @a = ...)
            let lit = nadb_sql::query::literal_text(&v);
            let lit = self.collated("''", lit);
            self.vars.insert(key.into(), lit);
            return true;
        };
        let mut ctx = local_ctx();
        let (lit, coll) = match procs::taken(v, col, &mut ctx, &self.session()) {
            Ok(v) => procs::literal(&v, col),
            Err(e) => {
                let (code, state) = error_code("statement", &e);
                self.err(code, state, &e);
                return false;
            }
        };
        self.vars.insert(key.into(), coll.map_or(lit.clone(), |c| crate::uservars::tagged(lit, c)));
        self.hear(ctx.more.warned());
        if let Err(e) = self.hold_vars() {
            self.vars.insert(key.into(), "NULL".into());
            self.err(1038, "HY001", &e);
            return false;
        }
        true
    }

    /// The warnings of what was before are of what was before.
    fn anew(&mut self) {
        self.warned_before = (self.warned.n, self.warned.errors);
        self.warned = Warned::default();
    }

    // ---------- steps ----------

    fn steps<'a>(&mut self, l: &'a [Step], f: &mut Frame<'a>) -> Flow {
        for s in l {
            match self.step(s, f) {
                Flow::Next => {}
                other => return other,
            }
        }
        Flow::Next
    }

    /// Is it to go on? Asked before each statement and each round.
    fn goes_on(&mut self, f: &mut Frame) -> bool {
        nadb_store::cpu::rows(1);
        let stop = self.process.stopper();
        if f.looked.elapsed() >= Duration::from_millis(200) {
            f.looked = Instant::now();
            if self.io.w.gone() {
                stop.store(true, Ordering::Relaxed);
                self.closing = true;
            }
        }
        if stop.load(Ordering::Relaxed) {
            self.err(1317, "70100", nadb_store::cpu::STOPPED);
            return false;
        }
        true
    }

    fn step<'a>(&mut self, s: &'a Step, f: &mut Frame<'a>) -> Flow {
        if !self.goes_on(f) {
            return Flow::Fail;
        }
        match s {
            // (Of a function: no procedure has one.)
            Step::Return(_) => Flow::Next,
            Step::Block { label, body, cursors, handlers } => {
                let me = f.blocks.len();
                f.blocks.push(Block { handlers, cursors: cursors.iter().map(|(n, q)| (n.as_str(), (q.as_str(), None))).collect() });
                let flow = self.steps(body, f);
                f.blocks.truncate(me);
                match flow {
                    Flow::Exit(i) if i == me => Flow::Next,
                    Flow::Leave(l) if same(label, &l) => Flow::Next,
                    other => other,
                }
            }
            Step::If(arms, otherwise) => {
                for (when, then) in arms {
                    self.anew();
                    match self.worth(when) {
                        None => return self.raise(f),
                        Some(v) if procs::holds(&v) => return self.steps(then, f),
                        _ => {}
                    }
                }
                self.steps(otherwise, f)
            }
            Step::Case(of, arms, otherwise) => {
                self.anew();
                let held = match of {
                    None => None,
                    Some(of) => match self.worth(of) {
                        None => return self.raise(f),
                        Some(v) => {
                            let put = put_vars(of, &self.vars).unwrap_or_else(|| of.clone());
                            Some(self.collated(&put, nadb_sql::query::literal_text(&v)))
                        }
                    },
                };
                for (when, then) in arms {
                    let v = match &held {
                        None => self.worth(when),
                        Some(h) => {
                            self.vars.insert(CASE.into(), h.clone());
                            let v = self.worth(&format!("{} = ({})", CASE, when));
                            self.vars.remove(CASE);
                            v
                        }
                    };
                    match v {
                        None => return self.raise(f),
                        Some(v) if procs::holds(&v) => return self.steps(then, f),
                        _ => {}
                    }
                }
                match otherwise {
                    Some(l) => self.steps(l, f),
                    None => self.fails(f, 1339, "20000", "Case not found for CASE statement"),
                }
            }
            Step::Loop { label, round, body } => loop {
                if !self.goes_on(f) {
                    return Flow::Fail;
                }
                if let Round::While(when) = round {
                    self.anew();
                    match self.worth(when) {
                        None => return self.raise(f),
                        Some(v) if !procs::holds(&v) => return Flow::Next,
                        _ => {}
                    }
                }
                match self.steps(body, f) {
                    Flow::Next => {}
                    Flow::Leave(l) if same(label, &l) => return Flow::Next,
                    // (Anew, without asking UNTIL, as MySQL.)
                    Flow::Iterate(l) if same(label, &l) => continue,
                    other => return other,
                }
                if let Round::Until(when) = round {
                    self.anew();
                    match self.worth(when) {
                        None => return self.raise(f),
                        Some(v) if procs::holds(&v) => return Flow::Next,
                        _ => {}
                    }
                }
            },
            Step::Leave(l) => Flow::Leave(l.clone()),
            Step::Iterate(l) => Flow::Iterate(l.clone()),
            Step::Declare(vars, default) => {
                let v = match default {
                    None => Value::Null,
                    Some(d) => match self.worth(d) {
                        None => return self.raise(f),
                        Some(v) => v,
                    },
                };
                for x in vars {
                    self.call.cols.insert(x.key.clone(), x.col.clone());
                    self.vars.remove(&x.key);
                    if !self.assign(&x.key, v.clone()) {
                        return self.raise(f);
                    }
                }
                Flow::Next
            }
            Step::Let(key, text) => {
                self.anew();
                let ok = match self.worth(text) {
                    Some(v) => self.assign(key, v),
                    None => false,
                };
                self.ended(ok, f)
            }
            Step::Run { sql, into, rows: _ } => {
                crate::look::begin();
                let n = self.call.names.len();
                let mut ok = self.one(sql, f.binary, true);
                debug_assert_eq!(n, self.call.names.len());
                if ok && self.warned.list.iter().all(|w| w.code != 1329) {
                    for k in into.iter().filter(|k| k.starts_with(VAR)) {
                        let lit = self.vars.get(k).cloned().unwrap_or_else(|| "NULL".into());
                        ok = ok && match self.value_of(crate::uservars::parts(&lit).0, &mut local_ctx()) {
                            Ok(v) => self.assign(k, v),
                            Err(e) => {
                                self.err(1105, "HY000", &e);
                                false
                            }
                        };
                    }
                }
                self.ended(ok, f)
            }
            Step::Open(c) => {
                let Some(sql) = f.cursor(c).map(|c| c.1.is_none().then_some(c.0)) else { return self.fails(f, 1324, "42000", "Undefined CURSOR") };
                let Some(sql) = sql else { return self.fails(f, 1325, "24000", "Cursor is already open") };
                crate::look::begin();
                self.call.grab = Some(Rows::default());
                let ok = self.one(sql, false, true);
                let rows = self.call.grab.take();
                if let Some(c) = f.cursor(c).filter(|_| ok) {
                    c.1 = rows;
                }
                self.ended(ok, f)
            }
            Step::Close(c) => {
                self.anew();
                match f.cursor(c).and_then(|c| c.1.take()) {
                    Some(_) => Flow::Next,
                    None => self.fails(f, 1326, "24000", "Cursor is not open"),
                }
            }
            Step::Fetch(c, into) => {
                self.anew();
                let Some(rows) = f.cursor(c).and_then(|c| c.1.as_mut()) else { return self.fails(f, 1326, "24000", "Cursor is not open") };
                if rows.width != into.len() {
                    return self.fails(f, 1328, "HY000", "Incorrect number of FETCH variables");
                }
                let Some(row) = rows.rows.pop_front() else { return self.fails(f, 1329, "02000", "No data - zero rows fetched, selected, or processed") };
                let mut ctx = local_ctx();
                for (k, lit) in into.iter().zip(row) {
                    let ok = match self.value_of(crate::uservars::parts(&lit).0, &mut ctx) {
                        Ok(v) => self.assign(k, v),
                        Err(e) => {
                            self.err(1105, "HY000", &e);
                            false
                        }
                    };
                    if !ok {
                        return self.raise(f);
                    }
                }
                self.ended(true, f)
            }
            Step::Signal(s) => self.signal(s, f),
            Step::Diagnostics { condition, take } => {
                let c = match condition {
                    None => None,
                    Some(n) => {
                        let warned = self.warned.list.get((*n as usize).wrapping_sub(1)).map(|w| (w.code, warning_state(w.code).to_string(), as_written(&w.text).into_owned()));
                        let Some(c) = f.conditions.last().filter(|_| *n == 1).cloned().or(warned) else { return self.fails(f, 1758, "35000", "Invalid condition number") };
                        Some(c)
                    }
                };
                let n = if f.conditions.is_empty() { self.warned.n } else { 1 };
                for (to, item) in take {
                    let v = match (item.as_str(), &c) {
                        ("RETURNED_SQLSTATE", Some(c)) => Value::Text(c.1.clone()),
                        ("MYSQL_ERRNO", Some(c)) => Value::Int(c.0.into()),
                        ("MESSAGE_TEXT", Some(c)) => Value::Text(c.2.clone()),
                        ("ROW_COUNT", _) => Value::Int(self.row_count),
                        _ => Value::Int(n as i64),
                    };
                    if !self.assign(to, v) {
                        return self.raise(f);
                    }
                }
                Flow::Next
            }
        }
    }

    fn fails(&mut self, f: &mut Frame<'_>, code: u16, state: &str, msg: &str) -> Flow {
        self.err(code, state, msg);
        self.raise(f)
    }

    /// A statement is done: its error, or what it warned of, finds its handler.
    fn ended(&mut self, ok: bool, f: &mut Frame<'_>) -> Flow {
        if !ok {
            return self.raise(f);
        }
        if f.blocks.iter().all(|b| b.handlers.is_empty()) {
            return Flow::Next;
        }
        let w = self.warned.list.iter().rev().find(|w| w.level == Level::Warning).map(|w| (w.code, warning_state(w.code).to_string(), as_written(&w.text).into_owned()));
        match w {
            Some(w) => self.handled(&w, f).unwrap_or(Flow::Next),
            None => Flow::Next,
        }
    }

    /// The error that was told finds its handler, or ends the CALL.
    fn raise(&mut self, f: &mut Frame<'_>) -> Flow {
        let Some(t) = self.call.told.take() else { return Flow::Fail };
        let over = is_final(t.0) || self.closing || self.call.one.cut;
        match if over { None } else { self.handled(&t, f) } {
            Some(flow) => flow,
            None => {
                self.call.told = Some(t);
                Flow::Fail
            }
        }
    }

    /// Run the handler for this, if there is one: the innermost block's that
    /// has any, and there the one that says it most exactly.
    fn handled(&mut self, t: &Told, f: &mut Frame<'_>) -> Option<Flow> {
        let (at, h) = (0..f.blocks.len()).rev().filter(|i| !f.hidden.iter().any(|r| r.contains(i))).find_map(|i| {
            let h = f.blocks[i].handlers.iter().map(|h| (fits(h, t.0, &t.1), h)).filter(|x| x.0 > 0).max_by_key(|x| x.0)?;
            Some((i, h.1))
        })?;
        f.hidden.push(at..f.blocks.len());
        f.conditions.push(t.clone());
        let flow = self.step(&h.then, f);
        f.conditions.pop();
        f.hidden.pop();
        // (What was handled is no longer told.)
        self.warned.list.retain(|w| w.code != t.0);
        self.warned.n = self.warned.list.len() as u64;
        Some(match flow {
            Flow::Next if h.exit => Flow::Exit(at),
            other => other,
        })
    }

    fn signal(&mut self, s: &Signal, f: &mut Frame<'_>) -> Flow {
        let was = f.conditions.last().cloned();
        if s.again && was.is_none() {
            return self.fails(f, 1645, "0K000", "RESIGNAL when handler not active");
        }
        let (mut code, mut state, mut text) = match (&s.state, was.filter(|_| s.again)) {
            (None, Some(w)) => w,
            (state, was) => {
                let state = state.clone().unwrap_or_default();
                let (code, text) = match &state[..2] {
                    "01" => (1642, "Unhandled user-defined warning condition"),
                    "02" => (1643, "Unhandled user-defined not found condition"),
                    _ => (1644, "Unhandled user-defined exception condition"),
                };
                // (RESIGNAL with another state keeps the text there was.)
                match was {
                    Some(w) => (w.0, state, w.2),
                    None => (code, state, text.into()),
                }
            }
        };
        if let Some(m) = &s.message {
            match self.worth(m) {
                None => return self.raise(f),
                Some(Value::Null) => return self.fails(f, 1231, "42000", "Variable 'MESSAGE_TEXT' can't be set to the value of 'NULL'"),
                Some(v) => text = v.to_text().unwrap_or_default(),
            }
            if text.chars().count() > 128 {
                return self.fails(f, 1648, "HY000", "Data too long for condition item 'MESSAGE_TEXT'");
            }
        }
        if let Some(n) = &s.errno {
            let Some(v) = self.worth(n) else { return self.raise(f) };
            match v.to_text().and_then(|t| t.parse::<u16>().ok()).filter(|n| *n > 0) {
                Some(n) => code = n,
                None => return self.fails(f, 1231, "42000", &format!("Variable 'MYSQL_ERRNO' can't be set to the value of '{}'", v.to_text().unwrap_or_else(|| "NULL".into()))),
            }
        }
        if state.starts_with("01") {
            self.anew();
            self.warned.add(Level::Warning, code, text.clone());
            return self.handled(&(code, std::mem::take(&mut state), text), f).unwrap_or(Flow::Next);
        }
        self.fails(f, code, &state, &text)
    }
}

fn warning_state(code: u16) -> &'static str {
    match code {
        1329 => "02000",
        _ => "01000",
    }
}

impl<'a> Frame<'a> {
    fn cursor(&mut self, name: &str) -> Option<&mut (&'a str, Option<Rows>)> {
        self.blocks.iter_mut().rev().find_map(|b| b.cursors.get_mut(name))
    }
}
