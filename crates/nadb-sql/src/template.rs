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
//! Which values may change is found out, not assumed: the text is parsed with
//! a mark for each value, and one that does not come back once, whole and as a
//! value (LIMIT 10, a title, a text that a word before it reads) belongs to
//! the shape. What then does not give the tree of the parser for the text it
//! was learnt from is not kept.

use crate::ast::*;
use crate::parser::{ParseError, Parser};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};

/// A longer text, or one of more values, is parsed.
const TEXT: usize = 4096;
const VALUES: usize = 64;
/// What is kept: shapes in each of the `SHARDS`, and of one shape the trees
/// for other values that belong to it.
const SHARDS: usize = 16;
const SHAPES: usize = 256;
const VARIANTS: usize = 8;
/// ... and the bytes of text in each shard (a tree is some times its text).
const BYTES: usize = 256 << 10;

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
    },
}

#[derive(std::default::Default)]
struct Kept {
    shapes: HashMap<Box<[u8]>, Shape>,
    /// Of the keys, and of each tree once more.
    bytes: usize,
}

impl Kept {
    /// Room for `more` bytes: those of no use go first, then all.
    fn room(&mut self, more: usize) {
        let full = |k: &Kept| k.shapes.len() >= SHAPES || k.bytes + more > BYTES;
        if full(self) {
            self.shapes.retain(|_, s| matches!(s, Shape::Known { .. }));
            self.bytes = self.shapes.iter().map(|(k, s)| k.len() * if let Shape::Known { trees, .. } = s { 1 + trees.len() } else { 1 }).sum();
            if full(self) {
                *self = Kept::default();
            }
        }
        self.bytes += more;
    }
}

type Shard = Mutex<Kept>;
static SHAPES_KEPT: LazyLock<(RandomState, [Shard; SHARDS])> = LazyLock::new(|| (RandomState::new(), std::array::from_fn(|_| Shard::default())));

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
    let Some(st) = (if m == 2 { None } else { known(sql, db) }) else { return parsed(sql, db) };
    if m == 3 {
        let real = parsed(sql, db);
        assert!(real.as_ref().is_ok_and(|r| r.as_ref() == Some(&st)), "template: {sql}\n  kept:   {st:?}\n  parser: {real:?}");
    }
    Ok(Some(st))
}

fn parsed(sql: &str, db: &str) -> Result<Option<Stmt>, ParseError> {
    Parser::new(sql).and_then(|p| p.in_db(db).next_stmt()).map(|o| o.map(|p| p.stmt))
}

fn known(sql: &str, db: &str) -> Option<Stmt> {
    if sql.len() > TEXT || !matches!(sql.as_bytes().first()?.to_ascii_lowercase(), b's' | b'i' | b'u' | b'd' | b'r') {
        return None;
    }
    let (key, places) = shape(sql, db)?;
    let (hasher, shards) = &*SHAPES_KEPT;
    let shard = &shards[hasher.hash_one(&key[..]) as usize % SHARDS];
    let of = |p: &Place| &sql[p.from..p.to];
    let tree = {
        let mut all = shard.lock().unwrap_or_else(|p| p.into_inner());
        match all.shapes.get_mut(&key[..]) {
            None => {
                all.room(key.len());
                all.shapes.insert(key.into(), Shape::Once);
                return None;
            }
            Some(Shape::Never) => return None,
            Some(Shape::Once) => None,
            Some(Shape::Known { fixed, trees, tried }) => {
                let same = |v: &[String]| places.iter().zip(&*fixed).filter(|(_, f)| **f).map(|(p, _)| of(p)).eq(v.iter().map(String::as_str));
                match trees.iter().find(|(v, _)| same(v)) {
                    Some((_, t)) => Some(t.clone()),
                    None if *tried >= VARIANTS => return None,
                    None => None,
                }
            }
        }
    };
    if let Some(t) = tree {
        return Some(t.with(&places, sql));
    }
    // (Outside the lock. Two connections may learn the same one at once.)
    let learnt = learn(sql, db, &places);
    let mut all = shard.lock().unwrap_or_else(|p| p.into_inner());
    let size = key.len();
    all.room(size);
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
                Shape::Known { fixed: f, trees, tried } if *f == fixed => {
                    if !trees.iter().any(|(v, _)| *v == own) {
                        trees.push((own, Arc::new(tree)));
                    }
                    *tried += 1;
                }
                Shape::Known { .. } => *at = Shape::Never,
                _ => *at = Shape::Known { fixed, trees: vec![(own, Arc::new(tree))], tried: 1 },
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

/// The mark for place `i`: 18 digits, in a text or as a number.
fn mark(i: usize) -> String {
    format!("7306512948{:08}", 41_000_000 + i)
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
    let real = parsed(sql, db).ok()??;
    if !simple(&real) {
        return None;
    }
    let found = |st: &Stmt, i: usize| {
        let (m, mut whole) = (mark(i), 0);
        let mut copy = st.clone();
        values(&mut copy, &mut |l| whole += usize::from(stands(l, &m, places[i].text).is_some()));
        // (A selected text names its column, by what it begins with.)
        let titles = matches!(st, Stmt::Select(s) if s.items.iter().any(|x| matches!(x, SelItem::Expr(Expr::Lit(l), _) if stands(l, &m, places[i].text).is_some())));
        // (Nowhere else either: in a name, a title, another text.)
        whole == 1 && !titles && format!("{st:?}").matches(&m).count() == 1
    };
    // All at once, which most statements allow. Else each by itself: one that
    // the parser does not take there must not hide the others.
    let all = parsed(&marked(sql, places, |_| true), db).is_ok_and(|st| st.is_some_and(|st| (0..places.len()).all(|i| found(&st, i))));
    let fixed: Vec<bool> = (0..places.len()).map(|i| !all && !parsed(&marked(sql, places, |k| k == i), db).is_ok_and(|st| st.is_some_and(|st| found(&st, i)))).collect();
    let mut stmt = parsed(&marked(sql, places, |i| !fixed[i]), db).ok()??;
    if (0..places.len()).any(|i| !fixed[i] && !found(&stmt, i)) {
        return None;
    }
    let mut minus = vec![false; places.len()];
    values(&mut stmt, &mut |l| {
        if let Some((i, m)) = (0..places.len()).filter(|i| !fixed[*i]).find_map(|i| Some((i, stands(l, &mark(i), places[i].text)?))) {
            (minus[i], *l) = (m, Lit::Param(i));
        }
    });
    let tree = Tree { stmt, minus };
    (tree.with(places, sql) == real).then_some((fixed, tree))
}

/// Is that the mark `m`, and does a minus stand before it?
fn stands(l: &Lit, m: &str, text: bool) -> Option<bool> {
    match l {
        Lit::Str(t) if text && t == m => Some(false),
        Lit::Num(n) if !text && n == m => Some(false),
        Lit::Num(n) if !text && n.strip_prefix('-') == Some(m) => Some(true),
        _ => None,
    }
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

/// Every value of `st`, in any order.
fn values(st: &mut Stmt, f: &mut dyn FnMut(&mut Lit)) {
    each(st, &mut |e| match e {
        Expr::Lit(l) | Expr::Is { what: l, .. } => f(l),
        _ => {}
    });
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
        let mut kept = false;
        for t in texts {
            for _ in 0..3 {
                let k = known(t, "tpl");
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
        run(&["SELECT z FROM t WHERE z=1"]);
        assert!(known("SELECT z FROM t WHERE z=1", "tpl2").is_none());
    }

    #[test]
    fn what_is_kept_is_bounded() {
        for i in 0..SHAPES * SHARDS * 3 {
            let t = format!("SELECT c{i} FROM t WHERE a=1");
            known(&t, "many");
        }
        for s in &SHAPES_KEPT.1 {
            let s = s.lock().unwrap();
            assert!(s.shapes.len() <= SHAPES && s.bytes <= BYTES);
        }
        for i in 0..50 {
            let t = format!("SELECT a FROM t WHERE q=1 LIMIT {i}");
            (0..3).for_each(|_| drop(known(&t, "lim")));
        }
        let (key, _) = shape("SELECT a FROM t WHERE q=1 LIMIT 1", "lim").unwrap();
        let found = SHAPES_KEPT.1.iter().find_map(|s| s.lock().unwrap().shapes.get(&key[..]).map(|s| if let Shape::Known { trees, .. } = s { trees.len() } else { 0 }));
        assert!(found.is_none_or(|n| n <= VARIANTS), "{found:?}");
    }
}
