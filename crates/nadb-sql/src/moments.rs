//! `a.ts = b.ts` in a zone with a name, where one hour a year is there
//! twice. Two TIMESTAMPs that are joined compare the moments they are, not
//! what the clock says: that is what MySQL does by a key, and here the
//! answer is the same whatever plan is chosen (P286). It holds where a key
//! could serve: the conditions of WHERE and ON, and IN and ANY of a
//! subquery. Elsewhere, and for `<` and `<>`, a time is what the clock says,
//! as in MySQL.
//!
//! The condition itself stays as it is, so that every way to find rows is
//! open to it; beside it stands `SAME`, which tells the two hours apart.

use super::*;
use crate::parser::rows::{place, ROWS};
use crate::zone::{is_moment, moment, named, SAME};

/// Is it a column that is a TIMESTAMP, or one of a row further out?
fn stamp(e: &Expr, sources: &Sources) -> bool {
    is_moment(e) || cell_of(e, sources).is_some_and(|(s, c)| sources[s].def.columns[c].stamp)
}

/// A condition of WHERE or ON.
pub(super) fn condition(e: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> Expr {
    condition_ref(e, sources, cat, s).into_owned()
}

pub(super) fn condition_ref<'a>(e: &'a Expr, sources: &Sources, cat: &Catalog, s: &Session) -> std::borrow::Cow<'a, Expr> {
    use std::borrow::Cow;
    if named() {
        Cow::Owned(subkinds::marked(&top(e, sources, cat, s), sources, cat, s))
    } else if has_subquery(e) {
        Cow::Owned(subkinds::marked(e, sources, cat, s))
    } else {
        Cow::Borrowed(e)
    }
}

fn top(e: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> Expr {
    match e {
        Expr::Binary(o, a, b) if o == "and" => Expr::Binary(o.clone(), Box::new(top(a, sources, cat, s)), Box::new(top(b, sources, cat, s))),
        Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<=>") && stamp(a, sources) && stamp(b, sources) => {
            let same = Expr::Func(SAME.into(), vec![(**a).clone(), (**b).clone()]);
            Expr::Binary("and".into(), Box::new(e.clone()), Box::new(same))
        }
        _ => zoned(e, sources, cat, s),
    }
}

/// Any expression: only what it looks for in a subquery.
pub(super) fn value(e: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> Expr {
    if !named() || !has_subquery(e) { return subkinds::marked(e, sources, cat, s); }
    subkinds::marked(&zoned(e, sources, cat, s), sources, cat, s)
}

fn zoned(e: &Expr, sources: &Sources, cat: &Catalog, s: &Session) -> Expr {
    if !named() || !has_subquery(e) {
        return e.clone();
    }
    map_all(e, &mut |x| match x {
        Expr::In { e, list, not } if stamp(e, sources) => {
            let [Expr::Subquery(q)] = list.as_slice() else { return None };
            let q = items(q, &[0], cat, s)?;
            Some(Expr::In { e: Box::new(moment(e, true)), list: vec![Expr::Subquery(Box::new(q))], not: *not })
        }
        Expr::Func(f, a) if f == ROWS => {
            let [.., test, Expr::Subquery(q)] = a.as_slice() else { return None };
            // The columns of the subquery that only `=` and `<>` ask for,
            // next to a TIMESTAMP.
            let (mut with, mut other) = (Vec::new(), Vec::new());
            walk(test, &mut |x| match x {
                Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<=>" | "<>" | "!=") => {
                    for (a, b) in [(a, b), (b, a)] {
                        if let Some((_, i)) = at_place(b) {
                            if stamp(a, sources) { with.push(i) } else { other.push(i) }
                        }
                    }
                }
                Expr::Binary(o, a, b) if !matches!(o.as_str(), "and" | "or") => other.extend([a, b].into_iter().filter_map(|x| at_place(x)).map(|p| p.1)),
                _ => {}
            });
            with.retain(|i| !other.contains(i) && items(q, &[*i], cat, s).is_some());
            if with.is_empty() {
                return None;
            }
            let test = map_all(test, &mut |x| match x {
                Expr::Binary(o, a, b) => {
                    let on = |x: &Expr, y: &Expr| at_place(y).is_some_and(|p| with.contains(&p.1)) && stamp(x, sources);
                    let side = |x: &Expr, y: &Expr| Box::new(moment(x, on(x, y)));
                    (on(a, b) || on(b, a)).then(|| Expr::Binary(o.clone(), side(a, b), side(b, a)))
                }
                _ => None,
            });
            let mut out = a.clone();
            let n = out.len();
            (out[n - 2], out[n - 1]) = (test, Expr::Subquery(Box::new(items(q, &with, cat, s)?)));
            Some(Expr::Func(f.clone(), out))
        }
        _ => None,
    })
}

fn at_place(e: &Expr) -> Option<(u64, usize)> {
    if let Expr::Subquery(q) = e { place(q) } else { None }
}

/// The subquery with the columns `at` as moments; None if one of them is
/// not just a TIMESTAMP of a table.
fn items(q: &Select, at: &[usize], cat: &Catalog, s: &Session) -> Option<Select> {
    if !q.union.is_empty() || !q.group_by.is_empty() || q.having.is_some() {
        return None;
    }
    let sources = resolve_sources(q.from.as_ref()?, &q.joins, cat, s).ok()?;
    let mut q = q.clone();
    for i in at {
        let Some(SelItem::Expr(e @ Expr::Col(..), _)) = q.items.get_mut(*i) else { return None };
        if !stamp(e, &sources) {
            return None;
        }
        *e = moment(e, true);
    }
    Some(q)
}

/// `e` with what `f` makes of its parts, the outermost first.
fn map_all(e: &Expr, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Expr {
    if let Some(x) = f(e) {
        return x;
    }
    let mut on = |x: &Expr| map_all(x, f);
    match e {
        Expr::Unary(o, a) => Expr::Unary(o, Box::new(on(a))),
        Expr::Binary(o, a, b) => {
            let a = on(a);
            Expr::Binary(o.clone(), Box::new(a), Box::new(on(b)))
        }
        Expr::Func(n, a) => Expr::Func(n.clone(), a.iter().map(on).collect()),
        Expr::Cast { e, ty } => Expr::Cast { e: Box::new(on(e)), ty: ty.clone() },
        Expr::Is { e, what, not } => Expr::Is { e: Box::new(on(e)), what: what.clone(), not: *not },
        Expr::Case { operand, arms, otherwise } => {
            let operand = operand.as_ref().map(|o| Box::new(on(o)));
            let arms = arms.iter().map(|(a, b)| (on(a), on(b))).collect();
            Expr::Case { operand, arms, otherwise: otherwise.as_ref().map(|o| Box::new(on(o))) }
        }
        other => other.clone(),
    }
}

/// The two arguments of ADDTIME, SUBTIME, TIMEDIFF or TIMESTAMP, of these
/// types, as dates::func reads them. False: the answer is NULL.
///
/// A DATE to which a time is added is a DATETIME. As the time added a DATE
/// column is its day of the month in days, what is made by a function or a CAST
/// midnight; beside another date there is no answer for a column. TIMEDIFF takes no
/// two types, but reads a text or number beside a DATE as a date.
pub(crate) fn times_added(n: &str, args: &mut [Expr], kinds: &[Option<Kind>; 2], fit: &mut dyn FnMut(Expr) -> Result<Expr, String>) -> Result<bool, String> {
    let null = |x: &Expr| matches!(x, Expr::Lit(Lit::Null));
    let date = |i: usize| kinds[i] == Some(Kind::Date);
    if n == "timediff" {
        for i in 0..2 {
            if date(i) && !date(1 - i) && !null(&args[1 - i]) {
                if kinds[1 - i].is_some() {
                    return Ok(false);
                }
                let x = std::mem::replace(&mut args[1 - i], Expr::Star);
                args[1 - i] = Expr::Func(crate::dates::A_DAY.into(), vec![x]);
            }
        }
    } else if date(1) || matches!(kinds[1], Some(Kind::DateTime { .. })) {
        if time_of_day(&args[1]) {
            let x = std::mem::replace(&mut args[1], Expr::Star);
            args[1] = Expr::Func("time".into(), vec![if date(1) { fit(x)? } else { x }]);
        } else if date(1) && n != "timestamp" && !matches!(kinds[0], Some(Kind::Date | Kind::DateTime { .. })) {
            let x = std::mem::replace(&mut args[1], Expr::Star);
            args[1] = Expr::Func(crate::dates::DAYS_ADDED.into(), vec![x]);
        } else {
            args[1] = Expr::Lit(Lit::Null);
        }
    }
    for i in 0..2 {
        if date(i) && !(n == "timestamp" && i == 0) && !null(&args[i]) && (i == 0 || n == "timediff") {
            let x = std::mem::replace(&mut args[i], Expr::Star);
            args[i] = fit(x)?;
        }
    }
    Ok(true)
}

fn time_of_day(x: &Expr) -> bool {
    match x {
        Expr::Func(n, a) if n == crate::dates::FIT || n == crate::zone::MOMENT => a.first().is_some_and(time_of_day),
        // (What reckons with dates makes a text, read as the column is.)
        Expr::Func(n, a) => !matches!((n.as_str(), a.len()), ("date_add" | "date_sub" | "adddate" | "subdate" | "timestampadd" | "str_to_date" | "addtime" | "subtime" | "if" | "nullif", _) | ("timestamp", 2..)),
        Expr::Cast { .. } | Expr::Keyword(..) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;
    use crate::tz::tests::{at, zones};

    /// The same rows in tables with other keys.
    fn tables(d: &mut Db) -> [&'static str; 5] {
        zones(d);
        for (t, key) in [("n", ""), ("i", ", KEY (ts)"), ("g", ", KEY (g, ts), KEY (t3)"), ("w", ", KEY (ts, g), KEY (dt)"), ("v", ", KEY (ts DESC), KEY (g DESC, ts DESC), KEY (t3)")] {
            d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, g INT, ts TIMESTAMP NULL, t3 TIMESTAMP(3) NULL, dt DATETIME{})", t, key));
            d.ok(&format!("INSERT INTO {} VALUES (1,1,'2026-10-25 00:30:00','2026-10-25 01:30:00','2026-10-25 01:30:00'),(2,1,'2026-10-25 01:30:00','2026-10-25 00:30:00','2026-10-25 01:30:00'),(3,2,'2026-10-25 02:30:00','2026-10-25 02:30:00','2026-10-25 02:30:00'),(4,2,NULL,NULL,NULL),(5,2,'2026-10-25 01:10:00','2026-10-25 01:10:00','2026-10-25 01:10:00'),(6,2,'2026-10-25 00:50:00','2026-10-25 00:50:00','2026-10-25 01:50:00')", t));
        }
        at(d, "Europe/London");
        ["n", "i", "g", "w", "v"]
    }

    /// P286: (1,1), (2,2) by MySQL's key, all four without; nadb gave (1,1),
    /// (2,1), (2,2) with one.
    #[test]
    fn one_answer_whatever_the_plan() {
        let mut d = Db::new();
        let all = tables(&mut d);
        for a in all {
            for b in all {
                for (sql, want) in [
                    ("SELECT a.id, b.id FROM A a JOIN B b ON a.ts = b.ts AND a.id < 5 ORDER BY 1, 2", "1|1, 2|2, 3|3"),
                    ("SELECT a.id, b.id FROM A a STRAIGHT_JOIN B b WHERE b.ts = a.ts AND a.id < 5 ORDER BY 1, 2", "1|1, 2|2, 3|3"),
                    ("SELECT a.id, b.id FROM A a JOIN B b ON a.ts = b.t3 AND a.id < 5 ORDER BY 1, 2", "1|2, 2|1, 3|3"),
                    ("SELECT a.id, b.id FROM A a JOIN B b ON a.ts <=> b.ts AND a.id < 5 ORDER BY 1, 2", "1|1, 2|2, 3|3, 4|4"),
                    ("SELECT a.id, b.id FROM A a LEFT JOIN B b ON a.ts = b.ts AND b.id = 2 ORDER BY 1", "1|NULL, 2|2, 3|NULL, 4|NULL, 5|NULL, 6|NULL"),
                    ("SELECT a.id, b.id FROM A a JOIN B b USING (g, ts) ORDER BY 1", "1|1, 2|2, 3|3, 5|5, 6|6"),
                    ("SELECT id FROM A a WHERE ts IN (SELECT ts FROM B b WHERE b.id = 2)", "2"),
                    ("SELECT id FROM A a WHERE ts NOT IN (SELECT ts FROM B b WHERE b.id = 2) ORDER BY id", "1, 3, 5, 6"),
                    ("SELECT id FROM A a WHERE ts = ANY (SELECT t3 FROM B b WHERE b.id < 2)", "2"),
                    ("SELECT id FROM A a WHERE (g, ts) IN (SELECT g, ts FROM B b WHERE b.id = 2)", "2"),
                    ("SELECT id FROM A a WHERE EXISTS (SELECT 1 FROM B b WHERE b.ts = a.ts AND b.id = 1)", "1"),
                    ("SELECT id FROM A a WHERE NOT EXISTS (SELECT 1 FROM B b WHERE a.ts = b.ts AND b.id = 1) ORDER BY id", "2, 3, 4, 5, 6"),
                    ("SELECT id FROM A a WHERE EXISTS (SELECT 1 FROM B b WHERE EXISTS (SELECT 1 FROM B c WHERE c.ts = a.ts AND c.id = b.id AND b.id < 3)) ORDER BY id", "1, 2"),
                    ("SELECT id, (SELECT COUNT(*) FROM B b WHERE b.ts = a.ts) FROM A a ORDER BY id", "1|1, 2|1, 3|1, 4|0, 5|1, 6|1"),
                    // What is no TIMESTAMP is what the clock says.
                    ("SELECT a.id, b.id FROM A a JOIN B b ON a.dt = b.ts AND a.id < 5 ORDER BY 1, 2", "1|1, 1|2, 2|1, 2|2, 3|3"),
                    ("SELECT id, (SELECT COUNT(*) FROM B b WHERE b.ts <= a.dt) FROM A a ORDER BY id", "1|3, 2|3, 3|5, 4|0, 5|1, 6|4"),
                    ("SELECT a.id, b.id FROM A a JOIN B b ON b.ts BETWEEN a.ts AND a.ts + INTERVAL 5 MINUTE WHERE a.id < 3 ORDER BY 1, 2", "1|1, 1|2, 2|1, 2|2"),
                    ("SELECT a.id, b.id FROM A a JOIN B b ON a.ts < b.ts AND a.id < 3 ORDER BY 1, 2", "1|3, 1|6, 2|3, 2|6"),
                    ("SELECT a.id, b.id FROM A a JOIN B b ON a.ts <> b.ts AND a.id < 3 ORDER BY 1, 2", "1|3, 1|5, 1|6, 2|3, 2|5, 2|6"),
                    ("SELECT a.id, b.id FROM (SELECT DISTINCT id, ts FROM A) a JOIN B b ON a.ts = b.ts WHERE a.id < 3 ORDER BY 1, 2", "1|1, 1|2, 2|1, 2|2"),
                    ("SELECT COUNT(DISTINCT ts), COUNT(DISTINCT g, ts) FROM A", "4|4"),
                    ("SELECT g, COUNT(DISTINCT ts) FROM A GROUP BY g ORDER BY g", "1|1, 2|3"),
                    ("SELECT g, MIN(ts), MAX(ts) FROM A WHERE id <> 3 GROUP BY g ORDER BY g", "1|2026-10-25 01:30:00|2026-10-25 01:30:00, 2|2026-10-25 01:10:00|2026-10-25 01:50:00"),
                    ("SELECT ts, COUNT(*) FROM A GROUP BY ts HAVING ts > 0 ORDER BY 1", "2026-10-25 01:10:00|1, 2026-10-25 01:30:00|2, 2026-10-25 01:50:00|1, 2026-10-25 02:30:00|1"),
                    ("SELECT COUNT(*) FROM (SELECT DISTINCT g, ts FROM A UNION SELECT g, ts FROM B) d", "5"),
                    ("SELECT id, COUNT(*) OVER (PARTITION BY ts) FROM A ORDER BY id", "1|2, 2|2, 3|1, 4|1, 5|1, 6|1"),
                ] {
                    let sql = sql.replace(" A ", &format!(" {} ", a)).replace(" A)", &format!(" {})", a)).replace(" B ", &format!(" {} ", b)).replace(" B)", &format!(" {})", b));
                    let sql = if let Some(s) = sql.strip_suffix(" A") { format!("{} {}", s, a) } else { sql };
                    assert_eq!(d.q(&sql), want, "{}", sql);
                }
            }
        }
        // Rows in the order of a key, page after page, and group after group:
        // by their bytes, times of the later hour are before all others.
        for t in all {
            for (sql, want) in [
                ("SELECT id FROM T WHERE ts >= '2026-10-25 01:00:00' ORDER BY ts DESC LIMIT 4", "3, 2, 5, 6"),
                ("SELECT id FROM T WHERE ts >= '2026-10-25 01:00:00' AND id <> 3 ORDER BY ts DESC LIMIT 3", "2, 5, 6"),
                ("SELECT id FROM T WHERE ts >= '2026-10-25 01:00:00' AND g > 0 AND id < 2 ORDER BY ts DESC LIMIT 1", "1"),
                ("SELECT DISTINCT g, ts FROM T WHERE ts IS NOT NULL ORDER BY g, ts", "1|2026-10-25 01:30:00, 2|2026-10-25 01:10:00, 2|2026-10-25 01:50:00, 2|2026-10-25 02:30:00"),
                ("SELECT COUNT(DISTINCT ts) FROM T WHERE ts >= '2026-10-25 01:00:00'", "4"),
            ] {
                let sql = sql.replace(" T ", &format!(" {} ", t));
                assert_eq!(d.q(&sql), want, "{}", sql);
            }
        }
        // A time in the statement is what the clock says, by a key too (P302).
        for t in all {
            for (cond, want) in [
                ("ts = '2026-10-25 01:30:00'", "1, 2"),
                ("ts = '2026-10-25 01:30:00' AND g = 1", "1, 2"),
                ("ts = '2026-10-25 01:30:00+00:00'", "1, 2"),
                ("ts = '2026-10-25 01:30:00+01:00'", "1, 2"),
                ("t3 = '2026-10-25 01:30:00'", "1, 2"),
                ("ts IN ('2026-10-25 01:30:00', '2026-10-25 02:30:00')", "1, 2, 3"),
                ("ts <= '2026-10-25 01:30:00'", "1, 2, 5"),
                ("ts < '2026-10-25 01:30:00'", "5"),
                ("ts > '2026-10-25 01:30:00'", "3, 6"),
                ("ts >= '2026-10-25 01:30:00' AND g = 2", "3, 6"),
                ("g = 2 AND ts < '2026-10-25 01:30:00'", "5"),
                ("ts BETWEEN '2026-10-25 01:10:00' AND '2026-10-25 01:30:00'", "1, 2, 5"),
                ("ts BETWEEN '2026-10-25 01:30:00' AND '2026-10-25 01:50:00'", "1, 2, 6"),
                ("ts BETWEEN '2026-10-25 01:50:00' AND '2026-10-25 01:10:00'", ""),
                ("ts = '2026-10-25 01:30:00' OR ts = '2026-10-25 01:10:00'", "1, 2, 5"),
                ("(g, ts) = (1, '2026-10-25 01:30:00')", "1, 2"),
                ("(g, ts) IN ((1, '2026-10-25 01:30:00'), (2, '2026-10-25 01:10:00'))", "1, 2, 5"),
                ("ts > '2026-03-29 01:30:00' AND ts < '2026-10-25 01:20:00'", "5"),
                ("ts = '2026-03-29 01:30:00'", ""),
            ] {
                assert_eq!(d.q(&format!("SELECT id FROM {} WHERE {} ORDER BY id", t, cond)), want, "{} {}", t, cond);
            }
            assert_eq!(d.q(&format!("SELECT MIN(ts), MAX(ts), COUNT(*) FROM {} WHERE ts <= '2026-10-25 01:30:00'", t)), "2026-10-25 01:10:00|2026-10-25 01:30:00|3");
            assert_eq!(d.q(&format!("SELECT ts FROM {} WHERE ts = '2026-10-25 01:30:00' ORDER BY ts DESC LIMIT 2", t)), "2026-10-25 01:30:00, 2026-10-25 01:30:00");
            assert_eq!(d.ok(&format!("UPDATE {} SET dt = dt + INTERVAL 1 YEAR WHERE ts = '2026-10-25 01:30:00'", t)).affected, 2);
            assert_eq!(d.ok(&format!("UPDATE {} SET dt = dt - INTERVAL 1 YEAR WHERE ts IN ('2026-10-25 01:30:00') AND g = 1", t)).affected, 2);
            d.ok(&format!("CREATE TABLE {0}2 LIKE {0}", t));
            d.ok(&format!("INSERT INTO {0}2 (id, g, ts, t3) SELECT id, g, ts, t3 FROM {0}", t));
            assert_eq!(d.ok(&format!("DELETE FROM {}2 WHERE ts <= '2026-10-25 01:30:00'", t)).affected, 3, "{}", t);
        }
        d.ok("UPDATE n JOIN i ON n.ts = i.ts SET n.g = 10 + i.id");
        assert_eq!(d.q("SELECT id, g FROM n ORDER BY id"), "1|11, 2|12, 3|13, 4|2, 5|15, 6|16");
        d.ok("DELETE FROM n WHERE ts IN (SELECT ts FROM g WHERE id = 1)");
        assert_eq!(d.q("SELECT id FROM n ORDER BY id"), "2, 3, 4, 5, 6");
    }

    /// A thread reads row after row into the same place: a mark of the later
    /// hour is taken off there too (joins lost those rows).
    #[test]
    fn threads_read_the_same() {
        let mut d = Db::new();
        zones(&mut d);
        d.ok("CREATE TABLE l (id INT PRIMARY KEY, g INT, ts TIMESTAMP NULL, dt DATETIME)");
        let row = |i: usize| format!("({}, {}, '2026-10-25 {:02}:{:02}:00', '2026-10-25 {:02}:{:02}:00')", i, i % 3, i / 60 % 4, i % 60, [1, 1, 2, 3][i / 60 % 4], i % 60);
        d.ok(&format!("INSERT INTO l VALUES {}", (0..600).map(row).collect::<Vec<_>>().join(",")));
        at(&mut d, "Europe/London");
        let cat = d.cat();
        for (sql, want) in [
            ("SELECT COUNT(*), SUM(b.id) FROM l a JOIN l b ON a.ts = b.ts", 1560),
            ("SELECT COUNT(*), SUM(b.id) FROM l a JOIN l b ON a.dt = b.ts", 2640),
            ("SELECT COUNT(*), SUM(b.id) FROM l a LEFT JOIN l b ON a.ts = b.ts AND b.g = 1", 0),
            ("SELECT g, COUNT(DISTINCT ts), MAX(ts), MIN(ts) FROM l GROUP BY g", 0),
        ] {
            let crate::ast::Stmt::Select(sel) = Db::stmt(sql) else { unreachable!() };
            let split = crate::query::tests::Split(&d, false.into());
            let r = crate::query::select(&sel, &cat, &split, &mut Default::default(), &d.s).unwrap().rows;
            assert!(split.1.get(), "{}", sql);
            let text = |v: &crate::value::Value| v.to_text().unwrap_or("NULL".into());
            assert_eq!(r.iter().map(|r| r.iter().map(text).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(", "), d.q(sql), "{}", sql);
            assert!(want == 0 || text(&r[0][0]) == want.to_string(), "{} {:?}", sql, r);
        }
    }
}
