use super::*;
use crate::testkit::Db;

/// 240 rows; `k` with keys, `n` the same rows without.
fn db() -> Db {
    let db = Db::new();
    let cols = "id INT PRIMARY KEY, a INT NOT NULL, c INT, n INT NOT NULL, s VARCHAR(10), m DECIMAL(6,2), d DATETIME, h DATETIME NOT NULL, b VARBINARY(4), e INT DEFAULT 0";
    db.ok(&format!("CREATE TABLE k ({cols}, KEY ac (a, c), KEY acd (a, c DESC, id), KEY an (a, n), KEY am (a, m DESC), KEY asx (a, s), KEY ad (a, d), KEY ah (a, h), KEY ab (a, b), KEY c (c))"));
    db.ok(&format!("CREATE TABLE n ({cols})"));
    let rows: Vec<String> = (1..=240).map(|i| {
        let or = |v: String, m: i32| if i % m == 0 { "NULL".into() } else { v };
        format!("({i}, {}, {}, {}, {}, {}, {}, '2024-01-{:02} 00:00:00', {}, 0)", i % 3, or((i % 17).to_string(), 5), i % 19, or(format!("'{}'", ["a", "A", "b", "c", "ab"][i as usize % 5]), 7), or(format!("{}.5", i % 13 - 4), 6), or(format!("'2024-02-{:02} 00:00:00'", 1 + i % 9), 4), 1 + i % 11, or(format!("x'0{}'", i % 7), 8))
    }).collect();
    for t in ["k", "n"] {
        db.ok(&format!("INSERT INTO {t} VALUES {}", rows.join(", ")));
    }
    db
}

/// (Each with `a = 1 AND`.)
const CONDITIONS: &[&str] = &[
    "(c IS NULL OR c > 12)", "(c > 12 OR c IS NULL)", "(c IS NULL OR c < 3)", "(c IS NULL OR c = 4)", "(c IS NULL OR c IN (1, 4, 4, NULL))", "(c IS NULL OR c BETWEEN 3 AND 5)", "(c IS NULL OR c > 12 OR c = 2)",
    "(c < 3 OR c > 14)", "(c <= 3 OR c >= 3)", "(c IS NULL OR c IS NOT NULL)", "(c IS NULL OR NULL)", "(c > 5 OR c = NULL)", "(c IS NULL OR c <=> NULL)", "(c IS NULL OR (c > 3 AND c < 6))", "(c IS NULL OR c > 3) AND c < 6",
    "(c IS NULL OR c > 3) AND (c IS NULL OR c < 6)", "(c > 3 AND (c < 6 OR c = 9))", "(c IS NULL OR id > 200)", "(c IS NULL AND id > 200 OR c = 3 AND id < 100)", "NOT (c IS NOT NULL AND c <= 12)", "NOT (c <= 12)", "NOT (c IS NULL OR c > 3)", "NOT (c NOT BETWEEN 3 AND 5)", "NOT (c NOT IN (3, 5))", "NOT (c <> 3)", "NOT (c IS NULL)", "NOT c",
    "(c IS NULL OR c > 3 XOR c = 5)", "(c IS NULL OR c > 1.5)", "(c IS NULL OR c > 'x')", "(c IS NULL OR c > 2147483648)",
    "(n IS NULL OR n > 15)", "n IS NULL", "(n IS NULL AND c = 3)", "NOT (n IS NOT NULL)", "(n IS NOT NULL AND n > 15)", "(n IS NOT NULL OR n > 15)", "(n IS NULL OR c = 4)", "NOT (n IS NOT NULL AND n <= 15)", "(NULL IS NULL OR n > 15)", "(5 IS NULL OR n > 15)",
    "(s IS NULL OR s = 'A')", "(s IS NULL OR s > 'a')", "(s IS NULL OR s LIKE 'a%')", "(s IS NULL OR s = 'a' OR s = 'A')", "(s LIKE 'a%' OR s = 'c')",
    "(m IS NULL OR m > 5)", "(m IS NULL OR m < -2.5)", "(m IS NULL OR m = 1.5)", "(m < -1 OR m > 6)",
    "(d IS NULL OR d > '2024-02-07')", "(d IS NULL OR d = '2024-02-07')", "(d IS NULL OR d = '2024-02-07' OR d < '2024-02-02')", "(h IS NULL OR h > '2024-01-09')", "(h IS NULL OR h < '2024-01-02' OR h = '2024-01-05')",
    "(b IS NULL OR b = x'03')", "(b IS NULL OR b > x'03')",
];

#[test]
fn the_rows_are_those_of_a_full_read() {
    let db = db();
    for w in CONDITIONS {
        for w in [format!("a = 1 AND {w}"), format!("a IN (0, 2) AND {w}"), w.to_string()] {
            for end in [" ORDER BY id", " ORDER BY c, id LIMIT 7", " ORDER BY c DESC, id LIMIT 7", " ORDER BY n DESC, id", " ORDER BY d, id LIMIT 3"] {
                let ask = |t: &str| db.q(&format!("SELECT id FROM {t} WHERE {w}{end}"));
                assert_eq!(ask("k"), ask("n"), "{w}{end}");
            }
            for what in ["COUNT(*), SUM(id)", "MIN(c), MAX(c)", "MIN(n)", "MAX(n)", "MIN(id)"] {
                let ask = |t: &str| db.q(&format!("SELECT {what} FROM {t} WHERE {w}"));
                assert_eq!(ask("k"), ask("n"), "{what} {w}");
            }
            let ask = |t: &str| db.q(&format!("SELECT a, MIN(c), MAX(n) FROM {t} WHERE {w} GROUP BY a ORDER BY a"));
            assert_eq!(ask("k"), ask("n"), "GROUP BY {w}");
            for t in ["k", "n"] {
                if db.run(&format!("UPDATE {t} SET e = e + 1 WHERE {w}")).is_err() { assert!(w.contains("'x'"), "{w}"); }
            }
            assert_eq!(db.q("SELECT * FROM k ORDER BY id"), db.q("SELECT * FROM n ORDER BY id"), "UPDATE {w}");
            let on = w.replace("a = 1", "a = x.a").replace("(c ", "(y.c ").replace("(n ", "(y.n ");
            if !on.contains("id ") {
                let ask = |t: &str| db.q(&format!("SELECT x.id, y.id FROM (SELECT 1 id, 1 a UNION SELECT 2, 7) x LEFT JOIN {t} y ON y.{on} ORDER BY 1, 2"));
                if on.starts_with("a = x.a") { assert_eq!(ask("k"), ask("n"), "LEFT JOIN {on}"); }
            }
        }
    }
}

/// The key, how many ranges of it, and how many entries lie in them.
fn plan(db: &Db, w: &str) -> String {
    let crate::ast::Stmt::Select(sel) = Db::stmt(&format!("SELECT * FROM k WHERE {w}")) else { panic!() };
    let cat = db.cat();
    let sources = resolve_sources(sel.from.as_ref().unwrap(), &[], &cat, &db.s).unwrap();
    let mut conds = Vec::new();
    conjuncts(&typed(sel.filter.as_ref().unwrap(), &sources, true).unwrap(), &mut conds);
    let mut ctx = Ctx { modes: modes_for(&sources), ..Ctx::default() };
    plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], db, &mut ctx).map_or("none".into(), |p| {
        let t = &sources[0].def;
        let found: usize = merge_ranges(&p.ranges).iter().map(|(a, b)| db.scan(a, b, usize::MAX).len()).sum();
        format!("{} {} {found}", p.index.map_or("PRIMARY", |i| t.indexes[i].name.as_str()), p.ranges.len())
    })
}

#[test]
fn only_the_ranges_asked_for_are_read() {
    let db = db();
    let count = |w: &str| db.q(&format!("SELECT COUNT(*) FROM n WHERE {w}"));
    for (w, key, ranges) in [
        ("a = 1 AND (c IS NULL OR c > 12)", "ac", 2),
        ("a = 1 AND (c IS NULL OR c = 4)", "ac", 2),
        ("a = 1 AND (c < 3 OR c > 14)", "ac", 2),
        ("a = 1 AND NOT (c IS NOT NULL AND c <= 12)", "ac", 2),
        ("a = 1 AND (c IS NULL OR c > 3) AND c < 6", "ac", 1),
        ("a IN (0, 2) AND (c IS NULL OR c > 12)", "ac", 4),
        ("a = 1 AND (m IS NULL OR m > 5)", "am", 2),
        ("a = 1 AND (s IS NULL OR s = 'a')", "asx", 2),
        ("a = 1 AND (b IS NULL OR b = x'03')", "ab", 2),
        // A column that is never NULL: one range, as without the IS NULL.
        ("a = 1 AND (n IS NULL OR n > 15)", "an", 1),
        ("a = 1 AND NOT (n IS NOT NULL AND n <= 15)", "an", 1),
        ("a = 1 AND (n IS NULL OR c = 4)", "ac", 1),
        ("a = 1 AND (5 IS NULL OR n > 15)", "an", 1),
    ] {
        assert_eq!(plan(&db, w), format!("{key} {ranges} {}", count(w)), "{w}");
    }
    // Never true: nothing is read.
    for w in ["n IS NULL", "a = 1 AND n IS NULL", "a = 1 AND NOT (n IS NOT NULL)", "a = 1 AND (n IS NULL OR c = NULL)"] {
        assert_eq!(plan(&db, w), "PRIMARY 0 0", "{w}");
    }
    // (By anyof.rs, as before.)
    assert_eq!(plan(&db, "c IS NULL OR c > 12"), "none");
}

/// That a column is NOT NULL says nothing where an outer join, a view of
/// groups or a table made on the way adds NULLs.
#[test]
fn nulls_that_a_query_adds_are_found() {
    let db = db();
    for (q, want) in [
        ("SELECT x.id FROM k x LEFT JOIN k y ON y.id = x.id + 1 WHERE y.n IS NULL", "240"),
        ("SELECT x.id FROM k x LEFT JOIN k y ON y.id = x.id + 1 WHERE (y.n IS NULL OR y.n > 99)", "240"),
        ("SELECT x.id FROM k x LEFT JOIN k y ON y.id = x.id + 1 WHERE NOT (y.n IS NOT NULL)", "240"),
        ("SELECT y.id FROM k x RIGHT JOIN k y ON x.id = y.id + 1 WHERE (x.n IS NULL OR x.n > 99)", "240"),
        ("SELECT COUNT(*) FROM k x LEFT JOIN k y ON y.id = x.id AND (y.n IS NULL OR y.n > 17)", "240"),
        ("SELECT a, c FROM (SELECT a, COUNT(*) c FROM k GROUP BY a WITH ROLLUP) x WHERE a IS NULL OR a > 9", "NULL|240"),
        ("SELECT a, c FROM (SELECT a, COUNT(*) c FROM k GROUP BY a WITH ROLLUP) x WHERE c = 240 AND (a IS NULL OR a > 9)", "NULL|240"),
        ("SELECT id FROM (SELECT y.id, y.n, x.a FROM k x LEFT JOIN k y ON y.id = x.id + 1) z WHERE a = 0 AND (n IS NULL OR n > 99)", "NULL"),
    ] {
        let (k, n) = (db.q(q), db.q(&q.replace(" k ", " n ")));
        assert_eq!(k, n, "{q}");
        assert_eq!(k, want, "{q}");
    }
}

/// A strict write is refused by a row that is an error, also by one that an OR
/// would not have read.
#[test]
fn a_strict_write_reads_the_rows_that_refuse_it() {
    let db = db();
    db.ok("CREATE TABLE o (id INT)");
    let all = db.q("SELECT * FROM k ORDER BY id");
    for w in [
        "a = 1 AND (c IS NULL OR (e > 'x' AND c > 90))", "a = 1 AND (c IS NULL OR (c > 90 OR e > 'x'))", "a = 1 AND NOT (c IS NOT NULL AND (e <= 'x' OR c <= 90))", "a = 1 AND (n IS NULL OR (e > 'x' AND n > 90))",
        "a = 1 AND e > 'x' AND (c < -9 OR c > 90)", "a = 1 AND e > 'x' AND n IS NULL", "a = 1 AND (c > 90 OR (s = 1 AND c < 90))", "a = 1 AND s = 1 AND (c IS NULL OR c > 90)", "a = 1 AND 1 / e > 1 AND (c IS NULL OR c > 90)",
    ] {
        for q in [format!("DELETE FROM k WHERE {w}"), format!("UPDATE k SET b = NULL WHERE {w}"), format!("INSERT INTO o SELECT id FROM k WHERE {w}"), format!("DELETE k FROM k JOIN n ON n.id = k.id WHERE {}", ["a", "c", "e", "n", "s"].iter().fold(format!(" {w}"), |w, c| w.replace(&format!(" {c} "), &format!(" k.{c} ")).replace(&format!("({c} "), &format!("(k.{c} "))))] {
            assert!(db.run(&q).is_err(), "{q}");
            if !q.contains("JOIN") { assert!(db.run(&q.replace("FROM k", "FROM n").replace("UPDATE k", "UPDATE n")).is_err(), "without keys: {q}"); }
        }
    }
    assert_eq!(db.q("SELECT * FROM k ORDER BY id"), all);
    // Without such an expression it reads only what the OR asks for.
    let calm = |w: &str| {
        let crate::ast::Stmt::Delete(d) = Db::stmt(&format!("DELETE FROM k WHERE {w}")) else { panic!() };
        let cat = db.cat();
        let _strict = crate::exec::StrictWrite::set(true);
        let sources = resolve_sources(&d.table, &[], &cat, &db.s).unwrap();
        let mut conds = Vec::new();
        conjuncts(&typed_for(d.filter.as_ref().unwrap(), &sources, true, DateUse::WriteFilter).unwrap(), &mut conds);
        let mut ctx = Ctx { modes: modes_for(&sources), ..Ctx::default() };
        heed(&sources, &conds, &mut ctx);
        plan_for_cost(&sources[0], 0, &conds, &sources, &vec![None], &db, &mut ctx).map(|p| (p.ranges.len(), p.score.1))
    };
    assert_eq!(calm("a = 1 AND (c IS NULL OR c > 12) AND e = 0 AND id <= 99"), Some((2, true)));
    assert_eq!(calm("a = 1 AND (h IS NULL OR h > '2024-01-09') AND e >= 0"), Some((1, true)));
    assert_eq!(calm("a = 1 AND NOT (c IS NOT NULL AND c <= 12)"), Some((2, true)));
    assert_eq!(calm("a = 1 AND (c IS NULL OR c > 12) AND e > 'x'"), Some((1, false)));
}

/// With 'x' for its parameter, as a prepared statement has it.
fn prepared(db: &Db, q: &str) -> String {
    use crate::query::params::{tests::told, write, Sent, Temps};
    if !q.contains('?') {
        return q.into();
    }
    let params = told(&db.cat(), q, &Temps::new()).unwrap();
    q.replace('?', &write(&params, &mut None, &[Sent::Text], &["'x'".into()], false)[0])
}

/// Constants are tried before a row is read. What is found to be wrong with
/// them then is no error if no row comes to them.
#[test]
fn what_a_trial_says_is_not_said() {
    let db = db();
    let rows = |t: &str| db.q(&format!("SELECT COUNT(*) FROM {t}"));
    for w in [
        "n IS NOT NULL OR e = 'x'", "n IS NOT NULL OR e > 'x1'", "n IS NOT NULL OR e IN (1, 'x')", "n IS NOT NULL OR e BETWEEN 'x' AND 5", "a >= 0 OR e = 'x'", "NOT (n IS NULL AND e = 'x')",
        "n IS NOT NULL OR e = ?", "n IS NOT NULL OR e > ?", "n IS NOT NULL OR e IN (1, ?)", "a = 1 AND (n IS NOT NULL OR e = ?)",
        "n IS NOT NULL OR 1 / 0 > 1", "n IS NOT NULL OR e > 1 / 0", "n IS NOT NULL OR LN(0) > 1", "n IS NOT NULL OR 'x' + 1 > 0", "a = 1 AND (n IS NOT NULL OR e = 'x')",
    ] {
        for (t, own) in [("k", true), ("n", false)] {
            let all: usize = db.q(&format!("SELECT COUNT(*) FROM {t} WHERE {}", if w.starts_with("a = 1") { "a = 1" } else { "1 = 1" })).parse().unwrap();
            for q in [format!("UPDATE {t} SET b = x'0909' WHERE {w}"), format!("DELETE FROM {t} WHERE {w} LIMIT 1")] {
                let q = prepared(&db, &q);
                let o = db.run(&q).unwrap_or_else(|e| panic!("{q}: {e}"));
                // (The server makes an error of a warning in a strict write.)
                assert!(o.warned.list.is_empty(), "{q}: {:?}", o.warned.list);
                assert_eq!(o.affected as usize, if q.starts_with("UPDATE") { all } else { 1 }, "{q} {own}");
            }
            db.ok(&format!("UPDATE {t} SET b = NULL"));
        }
    }
    assert_eq!(rows("k"), rows("n"));
}
