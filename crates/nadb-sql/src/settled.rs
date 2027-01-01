//! The short way past the passes that make an expression ready. `id = 5` of an
//! INT column comes out of all of them as it went in, and they are most of what
//! a small statement costs. Said here is only what is known to stay as it is;
//! anything else takes the passes. `NADB_TEMPLATES=check` (and this crate's own
//! tests) take them every time and compare.

use super::*;

/// Digits alone, few enough for a BIGINT.
fn digits(t: &str) -> bool {
    (1..=18).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_digit())
}

/// What is compared: Some(true) a text, Some(false) an integer.
fn side(e: &Expr, sources: &Sources) -> Option<bool> {
    match e {
        Expr::Lit(Lit::Num(n)) if digits(n) => Some(false),
        Expr::Lit(Lit::Str(_)) => Some(true),
        Expr::Col(q, n) if !n.starts_with('@') => {
            let (s, c) = locate(sources, q.as_deref(), n)?;
            let c = &sources[s].def.columns[c];
            match c.kind {
                Kind::Int { .. } if c.shown.zeros == 0 => Some(false),
                Kind::Text { members: None, .. } => Some(true),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Is it a condition made of nothing but comparisons of like with like?
pub(super) fn condition(e: &Expr, sources: &Sources) -> bool {
    let same = |a: &Expr, b: &Expr| side(a, sources).is_some_and(|k| side(b, sources) == Some(k));
    match e {
        Expr::Binary(o, a, b) => match o.as_str() {
            "and" | "or" => condition(a, sources) && condition(b, sources),
            "=" | "<>" | "<" | "<=" | ">" | ">=" => same(a, b),
            _ => false,
        },
        Expr::Between { e, lo, hi, .. } => same(e, lo) && same(e, hi),
        Expr::In { e, list, .. } => list.iter().all(|x| same(e, x)),
        _ => false,
    }
}

/// Is it made of comparisons of integers alone, columns and digits? No row makes
/// such a condition an error or a warning, and a strict write takes it as it is.
pub(super) fn whole_numbers(e: &Expr, sources: &Sources) -> bool {
    let int = |e: &Expr| side(e, sources) == Some(false);
    match e {
        Expr::Binary(o, a, b) => match o.as_str() {
            "and" | "or" => whole_numbers(a, sources) && whole_numbers(b, sources),
            "=" | "<>" | "<" | "<=" | ">" | ">=" => int(a) && int(b),
            _ => false,
        },
        _ => false,
    }
}

/// Is it a value that `to_write` gives back as it is: an integer column, digits,
/// or a sum or difference of such?
pub(super) fn sum(e: &Expr, sources: &Sources) -> bool {
    match e {
        Expr::Binary(o, a, b) if o == "+" || o == "-" => sum(a, sources) && sum(b, sources),
        e => side(e, sources) == Some(false),
    }
}

/// Does `typed_for` give `e` back as it is?
pub(super) fn settled(e: &Expr, sources: &Sources, whole: bool) -> bool {
    if whole {
        return condition(e, sources);
    }
    match e {
        Expr::Func(n, a) if matches!(n.as_str(), "count" | "sum" | "min" | "max") => matches!(&a[..], [x] if matches!(x, Expr::Star) || side(x, sources) == Some(false)),
        // (A column alone is what it is, but for a document.)
        Expr::Col(q, n) if !n.starts_with('@') => locate(sources, q.as_deref(), n).is_some_and(|(s, c)| sources[s].def.columns[c].kind != Kind::Json),
        e => side(e, sources).is_some() || condition(e, sources),
    }
}

/// Is a setting (`@@x`) among what is selected? As a look for `@@` in all of it
/// written out: where that is not clear at once it is written out.
pub(super) fn asks_settings(items: &[SelItem]) -> bool {
    fn none(e: &Expr) -> bool {
        let no = |t: &str| !t.contains('@');
        match e {
            Expr::Star | Expr::Lit(Lit::Null | Lit::Bool(_)) => true,
            Expr::Lit(Lit::Num(t) | Lit::Str(t)) => no(t),
            Expr::Col(q, n) => no(n) && q.as_deref().is_none_or(no),
            Expr::Binary(o, a, b) => no(o) && none(a) && none(b),
            Expr::Func(n, a) => no(n) && a.iter().all(none),
            _ => false,
        }
    }
    let clear = items.iter().all(|i| match i {
        SelItem::Expr(e, a) => none(e) && a.as_ref().is_none_or(|a| !a.contains('@')),
        SelItem::Wild(q) => q.as_ref().is_none_or(|q| !q.contains('@')),
        SelItem::Joined(_) => false,
    });
    let written = || format!("{:?}", items).to_ascii_lowercase().contains("@@");
    if clear && crate::template::checking() {
        assert!(!written(), "settings in {items:?}");
    }
    !clear && written()
}

/// Can the join give one row at most, by the primary keys of its tables: the
/// first given a number, each other one a number or a column of one before it?
/// Then no other order and no second thread can gain anything.
pub(super) fn one_row(sources: &Sources, filter: &[Expr]) -> bool {
    fn pinned(e: &Expr, at: (usize, usize), sources: &Sources) -> bool {
        let Expr::Binary(o, a, b) = e else { return false };
        if o == "and" {
            return pinned(a, at, sources) || pinned(b, at, sources);
        }
        let place = |x: &Expr| if let Expr::Col(q, n) = x { locate(sources, q.as_deref(), n) } else { None };
        let known = |x: &Expr| match x {
            Expr::Lit(Lit::Num(n)) => digits(n),
            x => side(x, sources) == Some(false) && place(x).is_some_and(|(s, _)| s < at.0),
        };
        o == "=" && (place(a) == Some(at) && known(b) || place(b) == Some(at) && known(a))
    }
    sources.iter().enumerate().all(|(j, s)| {
        let of = |c: usize| s.on.iter().chain(filter.iter().filter(|_| !s.left)).any(|e| pinned(e, (j, c), sources));
        s.groups.is_empty() && s.hints[0].allows(None) && !s.def.pk.is_empty()
            && s.def.pk.iter().all(|p| p.prefix.is_none() && matches!(s.def.columns[p.col].kind, Kind::Int { .. }) && of(p.col))
    })
}

/// The plan for `id = 5` alone, where that is the whole primary key: no other
/// key is better than one row.
pub(super) fn by_id(src: &Source, si: usize, conds: &[Expr], sources: &Sources) -> Option<Plan> {
    let ([Expr::Binary(o, a, b)], [part]) = (conds, &src.def.pk[..]) else { return None };
    let (Expr::Col(q, n), Expr::Lit(Lit::Num(t))) = (&**a, &**b) else { return None };
    let kind = &src.def.columns[part.col].kind;
    if o != "=" || !digits(t) || !matches!(kind, Kind::Int { .. }) || part.prefix.is_some() || !src.hints[0].allows(None) || locate(sources, q.as_deref(), n) != Some((si, part.col)) {
        return None;
    }
    // (None: a number that the column cannot hold.)
    let v = exact(&Value::Int(t.parse().ok()?), kind)?;
    let mut from = prefix(src.def.id, 0);
    key_encode(&mut from, &v, kind, None, part.desc);
    let to = prefix_end(&from);
    Some(Plan { index: None, ranges: vec![(from, to)], score: (1, false, true), nulls: false, any: false })
}

/// (Of the check.)
pub(super) fn same_plan(p: &Plan, full: Option<Plan>, conds: &[Expr]) {
    let f = full.unwrap_or_else(|| panic!("settled: no plan for {conds:?}"));
    assert!((p.index, &p.ranges, p.score, p.nulls, p.any) == (f.index, &f.ranges, f.score, f.nulls, f.any), "settled: another plan for {conds:?}: {:?} {:?}", f.index, f.score);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{Db, NOW};

    fn db() -> Db {
        let db = Db::new();
        db.ok("CREATE TABLE t (id INT PRIMARY KEY, k INT, s VARCHAR(20), z INT(5) ZEROFILL, d DATE, y YEAR, e ENUM('a','b'), b BIT(3), j JSON, n DECIMAL(5,1), x TINYINT, KEY(k))");
        db.ok("CREATE TABLE p (a INT, b INT, t INT, PRIMARY KEY(a, b))");
        db
    }

    /// The tables and the WHERE of a SELECT.
    fn read(db: &Db, sql: &str) -> (Select, Sources) {
        let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
        let sources = resolve_sources(sel.from.as_ref().unwrap(), &sel.joins, &db.cat(), &db.s).unwrap();
        (sel, sources)
    }

    /// Which conditions take the short way: each that does is compared with
    /// the passes by `typed`, here as everywhere in these tests.
    #[test]
    fn only_like_with_like_is_settled() {
        let db = db();
        let short = |cond: &str| {
            let (sel, sources) = read(&db, &format!("SELECT 1 FROM t WHERE {cond}"));
            let e = sel.filter.unwrap();
            let _ = typed(&e, &sources, true);
            settled(&e, &sources, true)
        };
        for yes in ["id = 5", "5 < id", "id = k", "s = 'x'", "s BETWEEN 'a' AND 'b'", "id IN (1, 2)", "id >= 1 AND (k = 2 OR s <> 'x')"] {
            assert!(short(yes), "{yes}");
        }
        for no in ["id", "s", "id = '5'", "s = 5", "s IN ('a', 5)", "id BETWEEN 1 AND '2'", "id = 1.5", "id = 0x05", "id = 1234567890123456789", "id = NULL", "z = 5", "d = '2024-01-01'", "y = 24",
            "e = 'a'", "b = 1", "j = 1", "n = 1", "id + 0 = 5", "id = 5 AND d", "id = 5 XOR k = 1", "NOT id = 5", "id <=> 5", "nosuch = 5"] {
            assert!(!short(no), "{no}");
        }
    }

    /// Of a strict write: the short ways are compared where they are taken.
    #[test]
    fn a_write_of_whole_numbers_is_settled() {
        let db = db();
        let of = |cond: &str| {
            let (sel, sources) = read(&db, &format!("SELECT 1 FROM t WHERE {cond}"));
            (whole_numbers(sel.filter.as_ref().unwrap(), &sources), sum(sel.filter.as_ref().unwrap(), &sources))
        };
        for yes in ["id = 5", "id = k AND k < 9 OR 1 = 1"] {
            assert!(of(yes).0, "{yes}");
        }
        for no in ["s = 'x'", "id = '5'", "id = 1.5", "z = 5", "id", "id IN (1)", "id = k + 1", "id = NULL", "d = 5"] {
            assert!(!of(no).0, "{no}");
        }
        assert!(of("k + 1").1 && of("k - id + 7").1 && of("5").1);
        assert!(!of("k * 2").1 && !of("s + 1").1 && !of("k + 1.5").1 && !of("k + '1'").1 && !of("d + 1").1 && !of("-k").1);
        db.ok("INSERT INTO t (id, k, x) VALUES (1, 2, 100), (2, 5, 0)");
        db.ok("UPDATE t SET k = k + 1, x = x + k WHERE id = 1 AND k = 2");
        assert_eq!(db.q("SELECT k, x FROM t WHERE id = 1"), "3|103");
        assert!(db.err("UPDATE t SET x = x + 100 WHERE id = 1").contains("Out of range"));
        db.ok("DELETE FROM t WHERE id = 2 AND k = 5");
        assert_eq!(db.q("SELECT COUNT(*) FROM t"), "1");
    }

    #[test]
    fn a_row_by_its_id_has_one_plan() {
        let db = db();
        let plan = |cond: &str| {
            let (sel, sources) = read(&db, &format!("SELECT 1 FROM t WHERE {cond}"));
            let conds = [sel.filter.unwrap()];
            let _ = plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], &db, &mut Ctx::new(NOW, 1));
            by_id(&sources[0], 0, &conds, &sources).is_some()
        };
        assert!(plan("id = 5") && plan("t.id = 0"));
        for no in ["id = 5000000000", "k = 5", "id > 5", "id = k", "id = '5'", "5 = id"] {
            assert!(!plan(no), "{no}");
        }
        let (sel, sources) = read(&db, "SELECT 1 FROM t IGNORE INDEX (PRIMARY) WHERE id = 5");
        assert!(by_id(&sources[0], 0, &[sel.filter.unwrap()], &sources).is_none());
    }

    #[test]
    fn a_join_of_one_row_at_most() {
        let db = db();
        db.ok("INSERT INTO t (id, k) VALUES (1, 2), (2, 1), (3, 9)");
        db.ok("INSERT INTO p VALUES (1, 1, 2), (1, 2, 3), (2, 1, 1)");
        let one = |sql: &str| {
            let (sel, sources) = read(&db, sql);
            let mut conds = Vec::new();
            sel.filter.iter().for_each(|f| conjuncts(f, &mut conds));
            one_row(&sources, &conds)
        };
        for yes in ["SELECT 1 FROM t a JOIN t b ON b.id = a.k WHERE a.id = 1", "SELECT 1 FROM t a LEFT JOIN t b ON b.id = a.k WHERE a.id = 1", "SELECT 1 FROM t a JOIN p ON p.a = a.id AND p.b = 2 WHERE a.id = 1", "SELECT 1 FROM t a, t b WHERE a.id = 1 AND a.k = b.id"] {
            assert!(one(yes), "{yes}");
        }
        for no in ["SELECT 1 FROM t a JOIN t b ON b.id = a.k", "SELECT 1 FROM t a JOIN t b ON b.id = a.k WHERE a.k = 1", "SELECT 1 FROM t a JOIN p ON p.a = a.id WHERE a.id = 1", "SELECT 1 FROM t a JOIN t b ON b.id = a.k OR b.id = 2 WHERE a.id = 1",
            "SELECT 1 FROM t a JOIN t b ON b.id = a.s WHERE a.id = 1", "SELECT 1 FROM t a LEFT JOIN t b ON b.id > a.k WHERE a.id = 1 AND b.id = 2", "SELECT 1 FROM t a JOIN t b ON b.id = b.k WHERE a.id = 1", "SELECT 1 FROM t a JOIN t b ON b.id = a.k WHERE a.id > 1"] {
            assert!(!one(no), "{no}");
        }
        assert_eq!(db.q("SELECT a.id, b.id FROM t a JOIN t b ON b.id = a.k WHERE a.id = 1"), db.q("SELECT a.id, b.id FROM t a JOIN t b ON b.id + 0 = a.k WHERE a.id + 0 = 1"));
        assert_eq!(db.q("SELECT a.id, b.id FROM t a LEFT JOIN t b ON b.id = a.k WHERE a.id = 3"), db.q("SELECT a.id, b.id FROM t a LEFT JOIN t b ON b.id + 0 = a.k WHERE a.id + 0 = 3"));
    }

    #[test]
    fn settings_are_found_where_they_are() {
        let asks = |sql: &str| if let Stmt::Select(s) = Db::stmt(sql) { asks_settings(&s.items) } else { panic!() };
        for yes in ["SELECT @@autocommit", "SELECT 1, IF(@@autocommit = 1, 'a', 'b')", "SELECT CAST(@@port AS CHAR)"] {
            assert!(asks(yes), "{yes}");
        }
        for no in ["SELECT 1", "SELECT a, t.b, COUNT(*) FROM t", "SELECT 'a@b'", "SELECT CASE WHEN a THEN 1 END FROM t", "SELECT t.* FROM t"] {
            assert!(!asks(no), "{no}");
        }
    }
}
