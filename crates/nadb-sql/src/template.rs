//! Statements that differ only in their values are parsed once.
//!
//! `SELECT c FROM t WHERE id = 7` and `... id = 8` give the same tree but for
//! one number. The text without its values (its shape) is looked up, and the
//! values are put into a copy of the tree that the shape gave before.
//!
//! Only the parser's work is kept, never a plan: a tree says nothing of
//! tables, rights or settings, so no change to any of them makes it old. The
//! two things outside its text that the parser is told are in the key: the
//! database, and sql_mode, which `ansi::read` writes into the text before.
//!
//! Which values may change: those that stand where the parser takes any value
//! as it is, whatever it says (`values`): a side of a comparison or of a sum,
//! IN, BETWEEN, LIKE without ESCAPE, a value of an INSERT or of SET. To find
//! them the text is parsed with a mark for each value, which has to come back
//! there once and whole. That alone would not do: `'a%' ESCAPE '!'` leaves a
//! mark as it is and rewrites `'5!%'`, and DATE and TIME take their type from
//! the text. All others (LIMIT 10, a title) belong to the shape. What then does
//! not give the tree of the parser for the text it was learnt from is not kept.
//!
//! To learn costs several parses, and pays only if the shape comes again: each
//! shard has so much time to spend, and earns it with what it saves. When a
//! shard is full, what was of use lately stays and the new one is not taken:
//! texts that come by turns and do not all fit would else push each other out,
//! and each be learnt every time.

use crate::ast::*;
use crate::parser::{ParseError, Parser};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// A longer text, or one of more values, is parsed.
/// (A program that names all columns of its joined tables is soon at 10 KB, and
/// its texts are the dearest to parse.)
const TEXT: usize = 16 << 10;
const VALUES: usize = 64;
/// What is kept: shapes in each of the `SHARDS`, and of one shape the trees
/// for other values that belong to it.
const SHARDS: usize = 16;
const SHAPES: usize = 256;
const VARIANTS: usize = 8;
/// ... and the bytes of each shard, keys and trees.
const BYTES: usize = 1 << 20;
/// What a shard has to spend at first and at most, in nanoseconds, and what it
/// is given for each millisecond that passes: all shards together 1% of a core.
const PURSE: i64 = 5_000_000;
const GIVEN: i64 = 10_000 / SHARDS as i64;
/// How often a full shard looks for what was of no use.
const SWEEP: Duration = Duration::from_secs(1);

/// Where a value stands in a text, without quotes.
#[derive(Clone, Copy)]
struct Place {
    from: usize,
    to: usize,
    text: bool,
}

struct Tree {
    /// With `Lit::Param(i)` for the value of place i.
    stmt: Stmt,
    /// Places whose value has a minus that the parser made part of it.
    minus: Vec<bool>,
    /// About what it takes in memory.
    bytes: usize,
    /// What the parser took for its text, in nanoseconds.
    took: i64,
}

enum Shape {
    /// Seen once: most texts never come again, and to learn is dear.
    Once,
    /// Not to be kept.
    Never,
    Known {
        /// The places that belong to the shape.
        fixed: Vec<bool>,
        trees: Vec<(Vec<String>, Arc<Tree>)>,
        /// Values that no tree could be made for, `trees` included.
        tried: usize,
        /// Since the last sweep.
        used: bool,
    },
}

struct Kept {
    shapes: HashMap<Box<[u8]>, Shape>,
    bytes: usize,
    purse: i64,
    paid: Instant,
    swept: Option<Instant>,
}

/// What a key takes beside its text: its place in the map.
const ENTRY: usize = 128;

impl Kept {
    fn new() -> Kept {
        Kept { shapes: HashMap::new(), bytes: 0, purse: PURSE, paid: Instant::now(), swept: None }
    }

    /// Is there room for `more` bytes? Those of no use since the last sweep go.
    fn room(&mut self, more: usize) -> bool {
        let full = |k: &Kept| k.shapes.len() >= SHAPES || k.bytes + more > BYTES;
        if full(self) && self.swept.is_none_or(|t| t.elapsed() >= SWEEP) {
            self.swept = Some(Instant::now());
            self.shapes.retain(|_, s| if let Shape::Known { used, .. } = s { std::mem::take(used) } else { false });
            self.bytes = self.shapes.iter().map(|(k, s)| k.len() + ENTRY + if let Shape::Known { trees, .. } = s { trees.iter().map(|t| t.1.bytes).sum() } else { 0 }).sum();
        }
        let is = !full(self);
        self.bytes += if is { more } else { 0 };
        is
    }

    /// May something be learnt now?
    fn affords(&mut self) -> bool {
        let given = self.paid.elapsed().as_millis() as i64 * GIVEN;
        if given > 0 {
            (self.purse, self.paid) = ((self.purse + given).min(PURSE), Instant::now());
        }
        self.purse > 0
    }
}

type Shard = Mutex<Kept>;
type Store = (RandomState, [Shard; SHARDS]);
static SHAPES_KEPT: LazyLock<Store> = LazyLock::new(store);

fn store() -> Store {
    (RandomState::new(), std::array::from_fn(|_| Mutex::new(Kept::new())))
}

/// 0: not asked yet, 1: on, 2: off, 3: on, and each tree is compared with the
/// parser's (`NADB_TEMPLATES=off | check`).
static MODE: AtomicU8 = AtomicU8::new(0);

fn mode() -> u8 {
    match MODE.load(Relaxed) {
        0 => {
            let m = match std::env::var("NADB_TEMPLATES").as_deref() {
                Ok("off") => 2,
                Ok("check") => 3,
                _ => 1,
            };
            MODE.store(m, Relaxed);
            m
        }
        m => m,
    }
}

/// Are the short ways compared with the long ones?
pub(crate) fn checking() -> bool {
    cfg!(test) || mode() == 3
}

/// The first statement of `sql`, for a session whose database is `db`: what
/// `Parser::new(sql)?.in_db(db).next_stmt()` gives.
pub fn parse(sql: &str, db: &str) -> Result<Option<Stmt>, ParseError> {
    let m = mode();
    let Some(st) = (if m == 2 { None } else { known(&SHAPES_KEPT, sql, db) }) else { return parsed(sql, db) };
    if m == 3 {
        let real = parsed(sql, db);
        assert!(real.as_ref().is_ok_and(|r| r.as_ref() == Some(&st)), "template: {sql}\n  kept:   {st:?}\n  parser: {real:?}");
    }
    Ok(Some(st))
}

fn parsed(sql: &str, db: &str) -> Result<Option<Stmt>, ParseError> {
    Parser::new(sql).and_then(|p| p.in_db(db).next_stmt()).map(|o| o.map(|p| p.stmt))
}

fn known((hasher, shards): &Store, sql: &str, db: &str) -> Option<Stmt> {
    if sql.len() > TEXT || !matches!(sql.as_bytes().first()?.to_ascii_lowercase(), b's' | b'i' | b'u' | b'd' | b'r') {
        return None;
    }
    let (key, places) = shape(sql, db)?;
    let shard = &shards[hasher.hash_one(&key[..]) as usize % SHARDS];
    let of = |p: &Place| &sql[p.from..p.to];
    let tree = {
        let mut all = shard.lock().unwrap_or_else(|p| p.into_inner());
        let found = match all.shapes.get_mut(&key[..]) {
            None => {
                if all.room(key.len() + ENTRY) {
                    all.shapes.insert(key.into(), Shape::Once);
                }
                return None;
            }
            Some(Shape::Never) => return None,
            Some(Shape::Once) => None,
            Some(Shape::Known { fixed, trees, tried, used }) => {
                let same = |v: &[String]| places.iter().zip(&*fixed).filter(|(_, f)| **f).map(|(p, _)| of(p)).eq(v.iter().map(String::as_str));
                match trees.iter().find(|(v, _)| same(v)) {
                    Some((_, t)) => {
                        *used = true;
                        Some(t.clone())
                    }
                    None if *tried >= VARIANTS => return None,
                    None => None,
                }
            }
        };
        match &found {
            // (A copy is not free: about half of it is saved.)
            Some(t) => all.purse = (all.purse + t.took / 2).min(PURSE),
            None if !all.affords() => return None,
            None => {}
        }
        found
    };
    if let Some(t) = tree {
        return Some(t.with(&places, sql));
    }
    // (Outside the lock. Two connections may learn the same one at once.)
    let from = Instant::now();
    let learnt = learn(sql, db, &places).filter(|(_, t)| t.bytes <= BYTES / 8);
    let took = from.elapsed().as_nanos() as i64;
    let mut all = shard.lock().unwrap_or_else(|p| p.into_inner());
    all.purse -= took;
    // (The key is counted again: it may have gone since.)
    if !all.room(key.len() + ENTRY + learnt.as_ref().map_or(0, |l| l.1.bytes)) {
        return None;
    }
    let at = all.shapes.entry(key.into()).or_insert(Shape::Once);
    match learnt {
        None => {
            if let Shape::Known { tried, .. } = at { *tried += 1 } else { *at = Shape::Never }
        }
        Some((fixed, tree)) => {
            let own: Vec<String> = places.iter().zip(&fixed).filter(|(_, f)| **f).map(|(p, _)| of(p).to_string()).collect();
            match at {
                // (What belongs to a shape can depend on its values: then only
                // those places that always did are not enough.)
                Shape::Known { fixed: f, trees, tried, .. } if *f == fixed => {
                    if !trees.iter().any(|(v, _)| *v == own) {
                        trees.push((own, Arc::new(tree)));
                    }
                    *tried += 1;
                }
                Shape::Known { .. } => *at = Shape::Never,
                _ => *at = Shape::Known { fixed, trees: vec![(own, Arc::new(tree))], tried: 1, used: true },
            }
        }
    }
    None
}

/// `sql` without its values, after the database, and where those stand. None:
/// it has something that is left to the parser.
fn shape(sql: &str, db: &str) -> Option<(Vec<u8>, Vec<Place>)> {
    let b = sql.as_bytes();
    let (mut key, mut places) = (Vec::with_capacity(db.len() + 1 + b.len()), Vec::new());
    key.extend_from_slice(db.as_bytes());
    key.push(0);
    let word = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.') || c >= 0x80;
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'\'' => {
                let n = b[i + 1..].iter().position(|c| matches!(c, b'\'' | b'\\'))?;
                let to = i + 1 + n;
                // (x'41', _utf8mb4'a' and 'it''s' are not only what stands
                // between two quotes.)
                if b[to] == b'\\' || b.get(to + 1) == Some(&b'\'') || i > 0 && word(b[i - 1]) {
                    return None;
                }
                key.extend_from_slice(&b[from..i]);
                key.push(2);
                places.push(Place { from: i + 1, to, text: true });
                (i, from) = (to + 1, to + 1);
            }
            b'`' => i += 2 + b[i + 1..].iter().position(|c| *c == b'`')?,
            b'0'..=b'9' if i == 0 || !word(b[i - 1]) => {
                let n = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
                // (A longer number, or one with a point, is part of the shape.)
                if n <= 18 && !b.get(i + n).is_some_and(|c| word(*c)) {
                    key.extend_from_slice(&b[from..i]);
                    key.push(1);
                    places.push(Place { from: i, to: i + n, text: false });
                    from = i + n;
                    i += n;
                } else {
                    i += b[i..].iter().take_while(|c| word(**c)).count();
                }
            }
            // Comments, which may be hints or hold a statement; variables;
            // several statements; what sql_mode reads in two ways; the signs
            // that stand for a value here.
            b'#' | b'@' | b';' | b'"' | b'\\' | b'?' | 0..=8 => return None,
            // (It rewrites the pattern before it.)
            b'e' | b'E' if b[i..].get(..6).is_some_and(|w| w.eq_ignore_ascii_case(b"escape")) => return None,
            b'-' if b.get(i + 1) == Some(&b'-') => return None,
            b'/' if b.get(i + 1) == Some(&b'*') => return None,
            _ => i += 1,
        }
        if places.len() > VALUES {
            return None;
        }
    }
    key.extend_from_slice(&b[from..]);
    Some((key, places))
}

/// What each mark begins with.
const MARK: &str = "7306512948";
const FIRST: usize = 41_000_000;

/// The mark for place `i`: 18 digits, in a text or as a number.
fn mark(i: usize) -> String {
    format!("{MARK}{:08}", FIRST + i)
}

/// The place that `t` begins with the mark of.
fn place(t: &str) -> Option<usize> {
    t.strip_prefix(MARK)?.get(..8)?.parse::<usize>().ok()?.checked_sub(FIRST)
}

/// `sql` with the marks in the places that `put` says.
fn marked(sql: &str, places: &[Place], put: impl Fn(usize) -> bool) -> String {
    let (mut out, mut last) = (String::with_capacity(sql.len() + 20 * places.len()), 0);
    for (i, p) in places.iter().enumerate() {
        out.push_str(&sql[last..p.from]);
        if put(i) { out.push_str(&mark(i)) } else { out.push_str(&sql[p.from..p.to]) }
        last = p.to;
    }
    out.push_str(&sql[last..]);
    out
}

fn learn(sql: &str, db: &str, places: &[Place]) -> Option<(Vec<bool>, Tree)> {
    let parsed = |sql: &str| parsed(sql, db).ok().flatten();
    let from = Instant::now();
    let real = parsed(sql)?;
    let took = from.elapsed().as_nanos() as i64;
    if !simple(&real) {
        return None;
    }
    // Which marks stand once as a value, whole, and nowhere else: in a name, a
    // title, another text.
    let found = |st: &mut Stmt| {
        let (mut whole, mut all) = (vec![0; places.len()], vec![0; places.len()]);
        values(st, &mut |l| if let Some((i, _)) = stands(l, places) { whole[i] += 1 });
        let text = format!("{st:?}");
        text.match_indices(MARK).filter_map(|(at, _)| place(&text[at..])).for_each(|i| if let Some(n) = all.get_mut(i) { *n += 1 });
        whole.iter().zip(&all).map(|n| n == (&1, &1)).collect::<Vec<bool>>()
    };
    // All at once, which most statements allow. Else each by itself: one that
    // the parser does not take there must not hide the others.
    let fixed: Vec<bool> = match parsed(&marked(sql, places, |_| true)) {
        Some(mut st) => found(&mut st).iter().map(|f| !f).collect(),
        None => (0..places.len()).map(|i| !parsed(&marked(sql, places, |k| k == i)).is_some_and(|mut st| found(&mut st)[i])).collect(),
    };
    let mut stmt = parsed(&marked(sql, places, |i| !fixed[i]))?;
    if found(&mut stmt).iter().zip(&fixed).any(|(is, fixed)| !is && !fixed) {
        return None;
    }
    let mut minus = vec![false; places.len()];
    values(&mut stmt, &mut |l| {
        if let Some((i, m)) = stands(l, places).filter(|(i, _)| !fixed[*i]) {
            (minus[i], *l) = (m, Lit::Param(i));
        }
    });
    // (Each expression in a box or a list, its texts with what malloc adds.)
    let (mut nodes, names) = (0, sql.len());
    each(&mut stmt, &mut |_| nodes += 1);
    let bytes = std::mem::size_of::<Stmt>() + nodes * (std::mem::size_of::<Expr>() + 64) + 2 * names;
    let tree = Tree { stmt, minus, bytes, took };
    (tree.with(places, sql) == real).then_some((fixed, tree))
}

/// The place whose mark that is, of its kind, and does a minus stand before it?
fn stands(l: &Lit, places: &[Place]) -> Option<(usize, bool)> {
    let (t, text, minus) = match l {
        Lit::Str(t) => (t.as_str(), true, false),
        Lit::Num(n) => n.strip_prefix('-').map_or((n.as_str(), false, false), |n| (n, false, true)),
        _ => return None,
    };
    let i = place(t).filter(|i| t.len() == MARK.len() + 8 && places.get(*i).is_some_and(|p| p.text == text))?;
    Some((i, minus))
}

impl Tree {
    fn with(&self, places: &[Place], sql: &str) -> Stmt {
        let mut st = self.stmt.clone();
        values(&mut st, &mut |l| {
            if let Lit::Param(i) = *l {
                let (p, v) = (places[i], &sql[places[i].from..places[i].to]);
                *l = match (p.text, self.minus[i]) {
                    (true, _) => Lit::Str(v.into()),
                    (false, false) => Lit::Num(v.into()),
                    (false, true) => Lit::Num(["-", v].concat()),
                };
            }
        });
        st
    }
}

/// One query over tables, or one write, without any other query in it: those
/// are numbered where they are read.
fn simple(st: &Stmt) -> bool {
    let table = |t: &TableRef| t.sub.is_none() && t.shared.is_none() && t.cols.is_none() && !t.lateral;
    let joins = |j: &[Join]| j.iter().all(|j| table(&j.table));
    let of = match st {
        Stmt::Select(s) => s.union.is_empty() && s.from.as_ref().is_none_or(table) && joins(&s.joins),
        Stmt::Update(u) => table(&u.table) && joins(&u.joins),
        Stmt::Delete(d) => table(&d.table) && joins(&d.joins),
        Stmt::Insert(i) => i.select.is_none() && !i.subqueries,
        _ => false,
    };
    let (mut plain, mut copy) = (of, None);
    if of {
        each(copy.insert(st.clone()), &mut |e| {
            // (RAND(7) is told where it stands in the text.)
            plain &= !matches!(e, Expr::Subquery(_) | Expr::Exists(_)) && !matches!(e, Expr::Func(n, _) if n == "rand");
        });
    }
    plain
}

/// Every value of `st` that stands where the parser looks at no value. (Not in
/// what is selected, which gives titles, nor in a function, a CAST or a CASE:
/// the words before or after a value there may read it.)
fn values(st: &mut Stmt, f: &mut dyn FnMut(&mut Lit)) {
    fn lit(e: &mut Expr, f: &mut dyn FnMut(&mut Lit)) {
        match e {
            Expr::Lit(l) => f(l),
            e => inside(e, f),
        }
    }
    fn inside(e: &mut Expr, f: &mut dyn FnMut(&mut Lit)) {
        match e {
            Expr::Binary(_, a, b) | Expr::Like { e: a, pat: b, .. } => [a, b].into_iter().for_each(|e| lit(e, f)),
            Expr::In { e, list, .. } => std::iter::once(&mut **e).chain(list).for_each(|e| lit(e, f)),
            Expr::Between { e, lo, hi, .. } => [e, lo, hi].into_iter().for_each(|e| lit(e, f)),
            Expr::Unary(_, a) | Expr::Is { e: a, .. } => inside(a, f),
            _ => {}
        }
    }
    let joins = |j: &mut [Join], f: &mut dyn FnMut(&mut Lit)| j.iter_mut().flat_map(|j| j.ons_mut()).for_each(|e| inside(e, f));
    match st {
        Stmt::Select(s) => {
            joins(&mut s.joins, f);
            s.filter.iter_mut().chain(&mut s.having).for_each(|e| inside(e, f));
        }
        Stmt::Update(u) => {
            joins(&mut u.joins, f);
            u.sets.iter_mut().for_each(|(_, _, e)| lit(e, f));
            u.filter.iter_mut().for_each(|e| inside(e, f));
        }
        Stmt::Delete(d) => {
            joins(&mut d.joins, f);
            d.filter.iter_mut().for_each(|e| inside(e, f));
        }
        Stmt::Insert(i) => i.rows.iter_mut().flatten().chain(i.on_duplicate.iter_mut().map(|(_, e)| e)).for_each(|e| lit(e, f)),
        _ => {}
    }
}

/// Every expression of a statement that is `simple`.
fn each(st: &mut Stmt, f: &mut dyn FnMut(&mut Expr)) {
    fn joins(j: &mut [Join], f: &mut dyn FnMut(&mut Expr)) {
        j.iter_mut().flat_map(|j| j.ons_mut()).for_each(|e| within(e, f));
    }
    match st {
        Stmt::Select(s) => {
            s.items.iter_mut().for_each(|i| if let SelItem::Expr(e, _) = i { within(e, f) });
            joins(&mut s.joins, f);
            s.filter.iter_mut().chain(&mut s.group_by).chain(&mut s.having).chain(s.order_by.iter_mut().map(|(e, _)| e)).for_each(|e| within(e, f));
        }
        Stmt::Update(u) => {
            joins(&mut u.joins, f);
            u.sets.iter_mut().map(|(_, _, e)| e).chain(&mut u.filter).chain(u.order_by.iter_mut().map(|(e, _)| e)).for_each(|e| within(e, f));
        }
        Stmt::Delete(d) => {
            joins(&mut d.joins, f);
            d.filter.iter_mut().chain(d.order_by.iter_mut().map(|(e, _)| e)).for_each(|e| within(e, f));
        }
        Stmt::Insert(i) => i.rows.iter_mut().flatten().chain(i.on_duplicate.iter_mut().map(|(_, e)| e)).for_each(|e| within(e, f)),
        _ => {}
    }
}

fn within(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    f(e);
    match e {
        Expr::Unary(_, a) | Expr::Cast { e: a, .. } | Expr::Json { e: a, .. } | Expr::Is { e: a, .. } => within(a, f),
        Expr::Binary(_, a, b) | Expr::Like { e: a, pat: b, .. } => {
            within(a, f);
            within(b, f);
        }
        Expr::Func(_, args) => args.iter_mut().for_each(|a| within(a, f)),
        Expr::In { e, list, .. } => {
            within(e, f);
            list.iter_mut().for_each(|a| within(a, f));
        }
        Expr::Between { e, lo, hi, .. } => [e, lo, hi].into_iter().for_each(|a| within(a, f)),
        Expr::Case { operand, arms, otherwise } => {
            operand.iter_mut().chain(otherwise).for_each(|a| within(a, f));
            arms.iter_mut().for_each(|(a, b)| {
                within(a, f);
                within(b, f);
            });
        }
        Expr::Lit(_) | Expr::Col(..) | Expr::Keyword(..) | Expr::Star | Expr::Subquery(_) | Expr::Exists(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parsed until it is known, then with other values: always the parser's.
    /// Says whether the last one came from what was kept.
    fn run(texts: &[&str]) -> bool {
        let (mut kept, own) = (false, store());
        for t in texts {
            for _ in 0..3 {
                let k = known(&own, t, "tpl");
                kept = k.is_some();
                if let Some(st) = k {
                    assert_eq!(Some(st), parsed(t, "tpl").unwrap(), "{t}");
                }
            }
        }
        kept
    }

    #[test]
    fn other_values_give_the_parsers_tree() {
        for t in [
            &["SELECT c FROM t WHERE id=7", "SELECT c FROM t WHERE id=8", "SELECT c FROM t WHERE id=007", "SELECT c FROM t WHERE id=999999999999999999"][..],
            &["SELECT a FROM t WHERE b = -5 AND c = 'x'", "SELECT a FROM t WHERE b = -0 AND c = ''", "SELECT a FROM t WHERE b = -12 AND c = 'é, 1 and ?'"],
            &["SELECT a FROM t WHERE b - 5 > 1", "SELECT a FROM t WHERE b - 7 > 2"],
            &["SELECT * FROM t a JOIN u b ON b.id = a.k AND b.x = 1 WHERE a.id IN (1,2,3) ORDER BY a.id DESC LIMIT 10", "SELECT * FROM t a JOIN u b ON b.id = a.k AND b.x = 4 WHERE a.id IN (5,6,7) ORDER BY a.id DESC LIMIT 10"],
            &["INSERT INTO t (a,b) VALUES (1,'x'),(2,NULL) ON DUPLICATE KEY UPDATE b = 'y'", "INSERT INTO t (a,b) VALUES (3,'z'),(4,NULL) ON DUPLICATE KEY UPDATE b = 'w'"],
            &["UPDATE t SET a = a + 1, b = 'q' WHERE id = 5", "UPDATE t SET a = a + 2, b = 'r' WHERE id = 6"],
            &["DELETE FROM t WHERE id BETWEEN 1 AND 3 LIMIT 1", "DELETE FROM t WHERE id BETWEEN 4 AND 9 LIMIT 1"],
            &["SELECT CASE a WHEN 1 THEN 'x' ELSE 'y' END AS k FROM t", "SELECT CASE a WHEN 2 THEN 'p' ELSE 'q' END AS k FROM t"],
            &["SELECT a FROM t WHERE `b 1` = 1 AND x2 = 2", "SELECT a FROM t WHERE `b 1` = 3 AND x2 = 4"],
        ] {
            assert!(run(t), "{t:?}");
        }
    }

    /// The review of 4ba7e854: the parser rewrites a pattern by its ESCAPE, and
    /// the kept tree took the third one as it was: DELETE removed another row.
    #[test]
    fn a_pattern_with_an_escape_is_read_by_the_parser() {
        for w in ["DELETE FROM l2 WHERE s LIKE", "SELECT * FROM l2 WHERE s NOT LIKE", "UPDATE l2 SET a = 1 WHERE s like"] {
            for e in ["ESCAPE", "escape"] {
                run(&[&format!("{w} 'abc%' {e} '!'"), &format!("{w} 'abd%' {e} '!'"), &format!("{w} '50!%' {e} '!'"), &format!("{w} '50|%' {e} '|'")]);
            }
        }
    }

    /// Where the parser reads what a value says, no other value may be put in:
    /// each place a value can have, learnt with plain ones, then asked with all
    /// that something might make of one.
    #[test]
    fn whatever_a_value_says_it_is_the_parsers_tree() {
        let texts = ["abc", "abd", "", " ", "%", "50!%", "a|_b", "0", "-1", "1.5", "007", "2024-01-02", "2024-1-2", "20240102", "2024-01-02 03:04:05", "2024-01-02 03:04:05.678", "10:11:12", "10:11:12.13", "1 2:3", "1:2.5", "NULL", "true", "$.a", "$[0]", "utf8mb4", "é", "\u{1}x", "7306512948", "DAY", "a\nb", "?", "0x41"];
        let numbers = ["7", "8", "0", "1", "00", "007", "2", "10", "64", "255", "65536", "2024", "20240102", "999999999999999999"];
        let places = ["a = {}", "{} = a", "a <=> {}", "a <> {} AND b = {}", "NOT a = {}", "a IN ({}, {})", "a NOT IN ({})", "a BETWEEN {} AND {}", "a LIKE {}", "a LIKE {} ESCAPE '!'", "a LIKE 'x!%' ESCAPE {}", "a LIKE {} {}", "a + {} > {}", "a - {} > 1", "-{} < a", "- -{} < a", "a * {} / {} % {} = 1", "a || {}", "a & {} | {}", "a REGEXP {}", "a = {} COLLATE utf8mb4_bin",
            "a = DATE {}", "a = TIME {}", "a = TIMESTAMP {}", "a = {{d {}}}", "a = {{t {}}}", "a = {{ts {}}}", "a > NOW() - INTERVAL {} DAY", "a > b + INTERVAL {} DAY_SECOND", "a > DATE_ADD(b, INTERVAL {} HOUR_MINUTE)", "a = NOW({})", "a = CAST({} AS DATETIME)", "a = CAST({} AS CHAR(5))", "a = CONVERT({}, UNSIGNED)", "a = CONVERT({} USING latin1)", "a = BINARY {}",
            "j -> {} = 1", "j ->> {} = {}", "JSON_VALUE(j, {}) = 1", "JSON_VALUE(j, '$.a' DEFAULT {} ON EMPTY) = 1", "a = IF({}, {}, {})", "a = IFNULL(b, {})", "a = CASE b WHEN {} THEN {} ELSE {} END", "a = NAME_CONST({}, {})", "a = TRIM({} FROM b)", "a = TRIM(LEADING {} FROM {})", "a = SUBSTRING(b FROM {} FOR {})", "a = POSITION({} IN b)", "a = EXTRACT(DAY FROM {})", "a = CHAR({} USING utf8mb4)", "a = ROUND(b, {})", "a = STR_TO_DATE({}, {})", "a = CONVERT_TZ(b, {}, {})", "a = WEIGHT_STRING({} AS CHAR(3))",
            "MATCH(a) AGAINST({})", "MATCH(a) AGAINST({} IN BOOLEAN MODE)", "a IS TRUE = {}", "{}", "({})", "{} AND a", "(a, b) = ({}, {})", "(a, b) IN (({}, {}))", "a MEMBER OF({})", "a SOUNDS LIKE {}", "a = {} XOR b", "a DIV {} = 1", "a MOD {} = 1", "a << {} = 1", "a = ~{}", "a = !{}"];
        let mut all: Vec<String> = places.iter().flat_map(|p| [format!("SELECT c FROM t WHERE {p}"), format!("SELECT c FROM t JOIN u ON {p} GROUP BY c HAVING {p}"), format!("UPDATE t SET c = ({p}) WHERE {p}"), format!("DELETE FROM t WHERE {p}"), format!("SELECT {p} FROM t")]).collect();
        all.extend(["INSERT INTO t VALUES ({}, {}), ({}, DEFAULT)", "INSERT INTO t (a) VALUES (-{}) ON DUPLICATE KEY UPDATE a = {}, b = VALUES(b) + {}", "INSERT INTO t SET a = {}, b = {}", "INSERT INTO t VALUES (DATE {}, NOW() + INTERVAL {} DAY)", "REPLACE INTO t VALUES (ROW({}))", "UPDATE t SET a = {}, b = b + {} ORDER BY {} LIMIT {}", "DELETE FROM t ORDER BY a = {} LIMIT {}",
            "SELECT GROUP_CONCAT(a SEPARATOR {}) FROM t GROUP BY {}", "SELECT a FROM t ORDER BY {}, a = {}", "SELECT a FROM t LIMIT {} OFFSET {}", "SELECT a x, {} FROM t", "SELECT a AS {} FROM t", "SELECT SUM(a) OVER (ORDER BY b ROWS {} PRECEDING) FROM t", "SELECT NTILE({}) OVER (ORDER BY b) FROM t", "SELECT LAG(a, {}, {}) OVER (ORDER BY b) FROM t"].map(|t| t.replace("({p})", "")));
        let mut kept = 0;
        for (n, t) in all.iter().enumerate() {
            let holes = t.matches("{}").count();
            let fill = |v: &dyn Fn(usize) -> String| {
                let mut i = 0;
                let mut out = String::new();
                for (k, part) in t.split("{}").enumerate() {
                    if k > 0 { out.push_str(&v(i)); i += 1; }
                    out.push_str(part);
                }
                out.replace("{{", "{").replace("}}", "}")
            };
            let quoted = |v: &str| format!("'{v}'");
            let db = format!("matrix{n}");
            let own = store();
            let mut ask = |sql: &str| if let Some(st) = known(&own, sql, &db) {
                kept += 1;
                assert_eq!(Ok(Some(st)), parsed(sql, &db).map_err(|e| format!("{e:?}")), "{sql}");
            };
            // (Learnt from plain values of each kind, and of both.)
            for kind in 0..3 {
                let of = |i: usize, k: usize| if kind == 0 || kind == 2 && i % 2 == 0 { quoted(texts[k % texts.len()]) } else { numbers[k % numbers.len()].to_string() };
                for k in [0, 0, 0, 1] { ask(&fill(&|i| of(i, k))); }
                for k in 0..texts.len() {
                    ask(&fill(&|i| of(i, k)));
                    ask(&fill(&|i| of(i, k + 7 * i)));
                    for hole in 0..holes { ask(&fill(&|i| of(i, if i == hole { k } else { 0 }))); }
                }
            }
        }
        // (Not for nothing: many were answered from what was kept.)
        assert!(kept > 10_000, "{kept}");
    }

    /// What is no value, or not one that stands alone, belongs to the shape.
    #[test]
    fn what_belongs_to_the_shape_is_not_replaced() {
        for t in [
            &["SELECT a FROM t LIMIT 10", "SELECT a FROM t LIMIT 20", "SELECT a FROM t LIMIT 10"][..],
            &["SELECT a FROM t LIMIT 5, 6", "SELECT a FROM t LIMIT 6, 5"],
            // (Titles are written by the values.)
            &["SELECT a+1 FROM t", "SELECT a+2 FROM t"],
            &["SELECT 1 FROM t", "SELECT 2 FROM t"],
            &["SELECT 'a' FROM t", "SELECT ' b' FROM t", "SELECT 'c' FROM t"],
            &["SELECT a AS '1' FROM t", "SELECT a AS '2' FROM t"],
            &["SELECT 'a' 'b' FROM t", "SELECT 'c' 'd' FROM t"],
            &["SELECT a FROM t WHERE d = DATE '2026-01-01'", "SELECT a FROM t WHERE d = DATE '2026-01-02'"],
            &["SELECT a FROM t WHERE j -> '$.a' = 1", "SELECT a FROM t WHERE j -> '$.b' = 2"],
            &["SELECT CAST(a AS CHAR(5)) FROM t", "SELECT CAST(a AS CHAR(6)) FROM t"],
            &["SELECT a FROM t WHERE b IS TRUE AND c > NOW() - INTERVAL 1 DAY", "SELECT a FROM t WHERE b IS TRUE AND c > NOW() - INTERVAL 2 DAY"],
            &["SELECT a FROM t ORDER BY 1", "SELECT a FROM t ORDER BY 2"],
            &["SELECT RAND(5) FROM t", "SELECT RAND(6) FROM t"],
            &["SELECT a FROM t WHERE a = 1.5", "SELECT a FROM t WHERE a = 2.5"],
            &["SELECT a FROM t WHERE a = 1e5", "SELECT a FROM t WHERE a = 0x10"],
        ] {
            run(t);
        }
    }

    #[test]
    fn what_is_read_otherwise_is_left_to_the_parser() {
        for t in ["SELECT 'it''s'", "SELECT 'a\\'b'", "SELECT x'41'", "SELECT _utf8mb4'a'", "SELECT \"a\"", "SELECT @a", "SELECT 1 -- x", "SELECT 1 /* x */", "SELECT 1; SELECT 2", "SELECT 'a", "SELECT ?"] {
            assert!(shape(t, "").is_none(), "{t}");
        }
        for t in ["SELECT a FROM t WHERE b IN (SELECT 1)", "SELECT a FROM (SELECT 1 a) x", "WITH x AS (SELECT 1) SELECT * FROM x", "SELECT 1 UNION SELECT 2"] {
            assert!(!run(&[t, t]), "{t}");
        }
        // Another database is another shape.
        let own = store();
        (0..3).for_each(|_| drop(known(&own, "SELECT z FROM t WHERE z=1", "tpl")));
        assert!(known(&own, "SELECT z FROM t WHERE z=1", "tpl").is_some() && known(&own, "SELECT z FROM t WHERE z=1", "tpl2").is_none());
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let own = store();
        for i in 0..SHAPES * SHARDS * 3 {
            let t = format!("SELECT c{i} FROM t WHERE a=1");
            known(&own, &t, "many");
        }
        for s in &own.1 {
            let s = s.lock().unwrap();
            assert!(s.shapes.len() <= SHAPES && s.bytes <= BYTES);
        }
        for i in 0..50 {
            let t = format!("SELECT a FROM t WHERE q=1 LIMIT {i}");
            (0..3).for_each(|_| drop(known(&own, &t, "lim")));
        }
        let (key, _) = shape("SELECT a FROM t WHERE q=1 LIMIT 1", "lim").unwrap();
        let found = own.1.iter().find_map(|s| s.lock().unwrap().shapes.get(&key[..]).map(|s| if let Shape::Known { trees, .. } = s { trees.len() } else { 0 }));
        assert!(found.is_none_or(|n| n <= VARIANTS), "{found:?}");
    }

    /// Long statements, each twice: their trees count, not their texts alone.
    #[test]
    fn trees_count_as_memory() {
        let own = store();
        for i in 0..1500 {
            let t = format!("SELECT c FROM t WHERE 1 = a{}{}", "+a".repeat(1500), i + 1_000_000_000_000_000_000u64);
            (0..2).for_each(|_| drop(known(&own, &t, "long")));
            let t = format!("SELECT x{i} FROM t WHERE 1 = a{}", "+a".repeat(100));
            (0..2).for_each(|_| drop(known(&own, &t, "long")));
        }
        for s in &own.1 {
            let s = s.lock().unwrap();
            let sum: usize = s.shapes.iter().map(|(k, s)| k.len() + ENTRY + if let Shape::Known { trees, .. } = s { trees.iter().map(|t| t.1.bytes).sum::<usize>() } else { 0 }).sum();
            assert!(sum <= s.bytes && s.bytes <= BYTES, "{sum} {}", s.bytes);
        }
        let Some(st) = parsed("SELECT c FROM t WHERE 1 = a+a+a+a+a+a+a+a+a+a+a+a", "").unwrap() else { panic!() };
        let (_, tree) = learn("SELECT c FROM t WHERE 1 = a+a+a+a+a+a+a+a+a+a+a+a", "", &[]).unwrap();
        assert!(tree.stmt == st && tree.bytes > 24 * std::mem::size_of::<Expr>());
    }

    /// What never comes again is not learnt again and again.
    #[test]
    fn learning_has_to_pay() {
        let mut kept = Kept::new();
        let from = Instant::now();
        let mut spent = 0;
        for _ in 0..10_000 {
            if kept.affords() {
                spent += 100_000;
                kept.purse -= 100_000;
            }
        }
        assert!(spent <= PURSE + 100_000 + (from.elapsed().as_millis() as i64 + 1) * GIVEN, "{spent}");
    }

    /// More than fits, by turns: what is kept stays and is of use.
    #[test]
    fn a_full_shard_keeps_what_is_of_use() {
        let mut kept = Kept::new();
        let size = BYTES / 10;
        let mut hits = 0;
        for i in 0..400u32 {
            let key = (i % 20).to_be_bytes();
            if let Some(Shape::Known { used, .. }) = kept.shapes.get_mut(&key[..]) {
                *used = true;
                hits += 1;
            } else if kept.room(size) {
                let tree = Tree { stmt: parsed("SELECT 1", "").unwrap().unwrap(), minus: Vec::new(), bytes: size - ENTRY - 4, took: 0 };
                kept.shapes.insert(key[..].into(), Shape::Known { fixed: Vec::new(), trees: vec![(Vec::new(), Arc::new(tree))], tried: 1, used: false });
            }
            if i == 200 {
                kept.swept = None;
            }
        }
        assert!(hits > 150, "{hits}");
        // And what was not of use makes room.
        kept.swept = None;
        assert!(!kept.room(size));
        kept.swept = None;
        assert!(kept.room(size) && kept.shapes.is_empty());
    }
}
