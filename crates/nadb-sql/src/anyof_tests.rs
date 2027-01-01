use super::*;
use crate::testkit::Db;
use std::cell::RefCell;

/// 60 rows; `k` with keys, `n` the same rows without.
fn db() -> Db {
    let db = Db::new();
    let cols = "id INT PRIMARY KEY, a INT, b INT, c INT, s VARCHAR(10), d DATETIME, e INT DEFAULT 0";
    db.ok(&format!("CREATE TABLE k ({cols}, KEY ka (a), KEY kb (b DESC), KEY ks (s), KEY kd (d))"));
    db.ok(&format!("CREATE TABLE n ({cols})"));
    // (No primary key: the rows are told apart by a hidden one.)
    db.ok("CREATE TABLE h (id INT, a INT, b INT, KEY ka (a), KEY kb (b))");
    for t in ["k", "n"] {
        let rows: Vec<String> = (1..=60).map(|i| {
            let or = |v: String, m: i32| if i % m == 0 { "NULL".into() } else { v };
            format!("({i}, {}, {}, {}, '{}', '2024-01-{:02} 00:00:00', 0)", or((i % 7).to_string(), 11), or((i % 5).to_string(), 13), i % 3, ["a", "A", "b", "c "][i as usize % 4], 1 + i % 9)
        }).collect();
        db.ok(&format!("INSERT INTO {t} VALUES {}", rows.join(", ")));
    }
    db.ok("INSERT INTO h VALUES (1, 1, 1), (1, 1, 1), (2, 1, 5), (3, 5, 1), (4, 5, 5), (5, NULL, 1), (6, NULL, NULL)");
    db
}

const CONDITIONS: &[&str] = &[
    "a = 1 OR a = 2", "a = 1 OR b = 2", "a = 1 OR b = 1 OR s = 'a'", "(a = 1 AND c > 0) OR (b = 2 AND c < 2)", "a < 2 OR b >= 4", "a IN (1, 2) OR b IN (2, 3)",
    "(a = 1 OR b = 2) AND c <> 1", "a = 1 OR (c = 1 AND (b = 2 OR s = 'b'))", "a = NULL OR b = 2", "a = 1 OR NULL", "a = 1 OR 1 = 0", "a = 1 OR 1 = 1", "s = 'A' OR a = 3",
    "s LIKE 'b%' OR a = 3", "id = 4 OR id BETWEEN 9 AND 12 OR id = 10", "id < 5 OR a = 6", "a = 1 OR c = 2", "a = 1 OR b IS NULL", "NOT (a = 1 OR b = 2)", "a = 1 OR NOT (b = 2)",
    "d < '2024-01-03' OR (d = '2024-01-03' AND id < 30)", "(a = 1 OR b = 2) AND (a = 3 OR s = 'b')", "a = 1 OR a = 1", "d < '2024-01-03' OR (d = '2024-01-06' AND id < 30)", "a = 1 XOR b = 2", "a BETWEEN 1 AND 2 OR b BETWEEN 1 AND 2",
];

#[test]
fn or_by_keys_gives_the_rows_of_a_full_read() {
    let db = db();
    let mut keyed = 0;
    for w in CONDITIONS {
        keyed += usize::from(plan_of(&db, "k", w).is_some());
        for end in ["", " LIMIT 4", " ORDER BY id DESC LIMIT 3", " ORDER BY d DESC, id DESC LIMIT 5"] {
            let ask = |t: &str| db.q(&format!("SELECT * FROM {t} WHERE {w}{end}"));
            assert_eq!(ask("k"), ask("n"), "{w}{end}");
        }
        let ask = |t: &str| db.q(&format!("SELECT COUNT(*), SUM(id) FROM {t} WHERE {w}"));
        assert_eq!(ask("k"), ask("n"), "{w}");
        for t in ["k", "n"] {
            db.ok(&format!("UPDATE {t} SET e = e + 1 WHERE {w}"));
        }
        assert_eq!(db.q("SELECT * FROM k"), db.q("SELECT * FROM n"), "UPDATE {w}");
    }
    assert!(keyed >= 17, "{keyed}");
    for w in &CONDITIONS[..8] {
        for t in ["k", "n"] {
            db.ok(&format!("DELETE FROM {t} WHERE {w} LIMIT 5"));
        }
        assert_eq!(db.q("SELECT * FROM k"), db.q("SELECT * FROM n"), "DELETE {w}");
    }
}

#[test]
fn a_row_two_arms_find_comes_once() {
    let db = db();
    assert_eq!(db.q("SELECT id FROM h WHERE a = 1 OR b = 1"), "1, 1, 2, 3, 5");
    assert_eq!(db.ok("UPDATE h SET id = id + 10 WHERE a = 1 OR b = 1").affected, 5);
    assert_eq!(db.q("SELECT id FROM h ORDER BY id"), "4, 6, 11, 11, 12, 13, 15");
}

/// The plan for a condition on one table.
fn plan_of(db: &Db, table: &str, w: &str) -> Option<AnyOf> {
    let crate::ast::Stmt::Select(sel) = Db::stmt(&format!("SELECT * FROM {table} WHERE {w}")) else { panic!() };
    let cat = db.cat();
    let sources = resolve_sources(sel.from.as_ref().unwrap(), &[], &cat, &db.s).unwrap();
    let mut conds = Vec::new();
    conjuncts(&typed(sel.filter.as_ref().unwrap(), &sources, true).unwrap(), &mut conds);
    let mut ctx = Ctx { modes: modes_for(&sources), ..Ctx::default() };
    plan(&sources[0], 0, &conds, &sources, &vec![None], db, &mut ctx)
}

#[test]
fn which_keys_serve_an_or() {
    let db = db();
    let keys = |w: &str| plan_of(&db, "k", w).map(|p| {
        let t = db.cat();
        let t = t.tables.values().find(|t| t.name.ends_with("k")).unwrap().clone();
        p.arms.iter().map(|a| format!("{}{}", a.index.map_or("PRIMARY", |i| t.indexes[i].name.as_str()), a.ranges.len())).collect::<Vec<_>>().join(" ")
    });
    let is = |w: &str, want: &str| assert_eq!(keys(w).as_deref(), Some(want), "{w}");
    is("a = 1 OR a = 3", "ka2");
    is("a = 1 OR b = 2", "ka1 kb1");
    is("a = 1 OR b = 2 OR a = 9", "ka2 kb1");
    is("id = 1 OR id = 5 OR id = 1", "PRIMARY2");
    // Ranges that overlap are read once.
    is("id BETWEEN 1 AND 9 OR id BETWEEN 5 AND 20", "PRIMARY1");
    is("a = 1 OR a = NULL OR 1 = 0", "ka1");
    is("a = 1 OR (c = 1 AND (b = 2 OR s = 'b'))", "ka1 kb1 ks1");
    is("a = 1 OR b IS NULL", "ka1 kb1");
    for w in ["a = 1 OR c = 2", "a = 1 OR 1 = 1", "a = 1 OR c IS NULL", "a = 1 OR b IS NOT NULL", "a = 1 OR b <> 2", "a = 1 OR RAND() < 0.5", "a = 1 OR a + 0 = 2", "a = 1 XOR b = 1", "NOT (a = 1 OR b = 1)"] {
        assert_eq!(keys(w), None, "{w}");
    }
}

/// Counts what is read, and says how large it is.
struct Counted<'a> {
    db: &'a Db,
    read: RefCell<usize>,
    size: Option<u64>,
}

impl Reader for Counted<'_> {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        *self.read.borrow_mut() += 1;
        self.db.get(k)
    }
    fn scan(&self, a: &[u8], b: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let page = self.db.scan(a, b, limit);
        *self.read.borrow_mut() += page.len();
        page
    }
    fn scan_rev(&self, a: &[u8], b: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let page: Vec<_> = self.db.scan(a, b, usize::MAX).into_iter().rev().take(limit).collect();
        *self.read.borrow_mut() += page.len();
        page
    }
    fn about(&self, a: &[u8], b: &[u8]) -> Option<u64> {
        self.size.map(|each| self.db.scan(a, b, usize::MAX).len() as u64 * each)
    }
}

/// `id`s and how many entries and rows were read for them.
fn counted(db: &Db, sql: &str, size: Option<u64>) -> (String, usize) {
    let crate::ast::Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
    let cat = db.cat();
    let rd = Counted { db, read: RefCell::new(0), size };
    let r = select(&sel, &cat, &rd, &mut Ctx::new(crate::testkit::NOW, 42), &db.s).unwrap();
    let ids = r.rows.iter().map(|r| r[0].to_text().unwrap()).collect::<Vec<_>>().join(", ");
    (ids, rd.read.into_inner())
}

#[test]
fn an_or_reads_only_what_its_keys_find() {
    let db = Db::new();
    db.ok("CREATE TABLE p (id INT PRIMARY KEY, a INT, b INT, d INT, KEY (a), KEY (b), KEY (d))");
    db.ok(&format!("INSERT INTO p VALUES {}", (0..2000).map(|i| format!("({i}, {i}, {}, {})", 1999 - i, i / 4)).collect::<Vec<_>>().join(", ")));
    db.ok("CREATE TABLE m (dev VARCHAR(20), at DATETIME, no INT, PRIMARY KEY (dev, at, no))");
    db.ok(&format!("INSERT INTO m VALUES {}", (0..1500).map(|i| format!("('d{}', '2024-01-01 {:02}:{:02}:00', {i})", i % 3, i / 60 % 24, i % 60)).collect::<Vec<_>>().join(", ")));
    let of = |sql: &str, most: usize, want: &str| {
        for size in [None, Some(5000)] {
            let (ids, read) = counted(&db, sql, size);
            assert_eq!(ids, want, "{sql}");
            assert!(read <= most, "{sql}: {read} read");
        }
    };
    of("SELECT id FROM p WHERE a = 7 OR a = 5", 4, "5, 7");
    of("SELECT id FROM p WHERE a = 7 OR b = 1990 OR a = 9", 5, "7, 9");
    // A key of several columns, an equality and a range in each arm: apart, overlapping, touching.
    of("SELECT no FROM m WHERE (dev = 'd1' AND at >= '2024-01-01 05:00' AND at < '2024-01-01 05:03') OR (dev = 'd2' AND at >= '2024-01-01 07:00' AND at < '2024-01-01 07:03')", 6, "301, 422");
    of("SELECT no FROM m WHERE (dev = 'd1' AND at >= '2024-01-01 05:00' AND at < '2024-01-01 05:05') OR (dev = 'd1' AND at >= '2024-01-01 05:01' AND at < '2024-01-01 05:06')", 5, "301, 304");
    of("SELECT no FROM m WHERE (dev = 'd1' AND at >= '2024-01-01 05:00' AND at < '2024-01-01 05:04') OR (dev = 'd1' AND at >= '2024-01-01 05:04' AND at < '2024-01-01 05:06')", 5, "301, 304");
    // From where the arms begin together, backwards, and no further than the LIMIT.
    of("SELECT id FROM p WHERE d < 300 OR (d = 300 AND id < 1202) ORDER BY d DESC, id DESC LIMIT 3", 25, "1201, 1200, 1199");
    // What finds a large part is read along the table, if that part is known.
    let sql = "SELECT COUNT(*) FROM p WHERE a < 900 OR b < 900";
    assert_eq!(counted(&db, sql, Some(5000)), ("1800".into(), 2000));
    // In a write every row must be looked at if one may be an error.
    for (w, ok) in [("a = 1 OR b = 2", true), ("(a = 1 AND d / 0 > 1) OR b = 2", false), ("(a = 1 OR b = 2) AND d LIKE '1%'", false)] {
        STRICT_WRITE.set(true);
        let p = plan_of(&db, "p", w).is_some();
        STRICT_WRITE.set(false);
        assert_eq!(p, ok, "{w}");
        assert!(plan_of(&db, "p", w).is_some(), "{w}");
    }
}

/// As in MySQL: several values of one key are a condition by a key, two keys
/// (index_merge) are not.
#[test]
fn safe_updates_take_an_or_by_one_key() {
    let mut db = db();
    db.s.safe_updates = true;
    for w in ["a = 1 OR a = 2", "id = 1 OR id > 50", "(a = 1 AND c = 1) OR a = 4"] {
        db.ok(&format!("UPDATE k SET e = 1 WHERE {w}"));
    }
    for w in ["a = 1 OR b = 2", "a = 1 OR id = 2", "a = 1 OR c = 2"] {
        assert!(db.err(&format!("UPDATE k SET e = 1 WHERE {w}")).contains("safe update"), "{w}");
        assert!(db.err(&format!("DELETE FROM k WHERE {w}")).contains("safe update"), "{w}");
        db.ok(&format!("DELETE FROM k WHERE {w} LIMIT 1"));
    }
}

/// An hour that comes twice or not at all: keys are in the order of the
/// moments, conditions in that of the clock.
#[test]
fn a_moment_two_arms_find_comes_once() {
    for zone in ["Europe/London", "Europe/Paris"] {
        let mut db = Db::new();
        let cols = "ts TIMESTAMP NOT NULL, id INT, dev INT, v INT DEFAULT 0";
        db.ok(&format!("CREATE TABLE k ({cols}, PRIMARY KEY (ts, id))"));
        db.ok(&format!("CREATE TABLE p ({cols}, PRIMARY KEY (dev, ts DESC, id))"));
        db.ok(&format!("CREATE TABLE i ({cols}, KEY (dev, ts), PRIMARY KEY (id))"));
        db.ok(&format!("CREATE TABLE n ({cols}, PRIMARY KEY (id))"));
        db.ok("CREATE TABLE j (at TIMESTAMP NOT NULL, dev INT)");
        let times: Vec<String> = (0..48).map(|n| format!("2026-{} {:02}:{:02}:00", if n < 24 { "03-29" } else { "10-25" }, n % 24 / 6, n % 6 * 10)).collect();
        let rows = times.iter().enumerate().map(|(n, t)| format!("('{t}', {n}, {}, 0)", n % 2)).collect::<Vec<_>>().join(", ");
        for t in ["k", "p", "i", "n"] {
            db.ok(&format!("INSERT INTO {t} VALUES {rows}"));
        }
        db.ok("INSERT INTO j VALUES ('2026-10-25 00:20:00', 0), ('2026-10-25 01:20:00', 1), ('2026-03-29 01:00:00', 0)");
        crate::tz::tests::zones(&mut db);
        crate::tz::tests::at(&mut db, zone);
        let clocks = ["2026-03-29 00:50:00", "2026-03-29 02:00:00", "2026-03-29 03:10:00", "2026-10-25 00:50:00", "2026-10-25 01:20:00", "2026-10-25 01:50:00", "2026-10-25 02:20:00", "2026-10-25 03:00:00"];
        for t in clocks {
            let mut all = Vec::new();
            for (o, by) in [(">", ["ts, id", "ts DESC, id DESC"]), ("<", ["ts DESC, id DESC", "ts, id"])] {
                for w in [format!("ts {o} '{t}' OR (ts = '{t}' AND id >= 0)"), format!("dev = 1 AND (ts {o} '{t}' OR ts = '{t}')"), format!("(dev = 1 AND ts {o}= '{t}') OR (dev = 1 AND ts = '{t}') OR (dev = 0 AND ts = '{t}')")] {
                    all.push(format!("SELECT id FROM t WHERE {w}"));
                    by.iter().for_each(|by| all.push(format!("SELECT id FROM t WHERE {w} ORDER BY {by} LIMIT 9")));
                }
            }
            for x in clocks {
                all.push(format!("SELECT id FROM t WHERE ts BETWEEN '{t}' AND '{x}' OR ts >= '{x}' OR ts = '{t}'"));
            }
            for q in all {
                let ask = |table: &str| {
                    let r = db.q(&q.replace(" t ", &format!(" {table} ")));
                    let mut ids: Vec<&str> = r.split(", ").collect();
                    if !q.contains("ORDER") {
                        ids.sort_unstable();
                    }
                    ids.join(" ")
                };
                for table in ["k", "p", "i"] {
                    assert_eq!(ask(table), ask("n"), "{zone} {table}: {q}");
                }
            }
        }
        for on in ["t.ts > j.at OR t.ts = j.at", "(t.dev = j.dev AND t.ts <= j.at) OR (t.dev = j.dev AND t.ts = j.at)"] {
            let ask = |t: &str| counted(&db, &format!("SELECT t.id FROM j JOIN {t} t ON {on} ORDER BY t.id, j.at"), Some(9000)).0;
            for t in ["k", "p", "i"] {
                assert_eq!(ask(t), ask("n"), "{zone} {t}: {on}");
            }
        }
        for t in ["k", "p", "i"] {
            assert_eq!(db.ok(&format!("DELETE FROM {t} WHERE ts > '2026-10-25 01:20:00' OR ts = '2026-10-25 01:20:00' LIMIT 3")).affected, 3);
            assert_eq!(db.q(&format!("SELECT COUNT(*) FROM {t}")), "45", "{zone} {t}");
        }
    }
}

/// `k.ts = f.x` in an arm is true by the clock: the key finds both moments of
/// an hour that comes twice, as the condition takes both.
#[test]
fn an_arm_of_two_timestamps_finds_both_moments() {
    let mut db = Db::new();
    db.ok("CREATE TABLE k (id INT PRIMARY KEY, ts TIMESTAMP NOT NULL, w TIMESTAMP NOT NULL, a INT, KEY (ts), KEY (a), KEY (a, w))");
    db.ok("CREATE TABLE n (id INT PRIMARY KEY, ts TIMESTAMP NOT NULL, w TIMESTAMP NOT NULL, a INT)");
    db.ok("CREATE TABLE f (fid INT PRIMARY KEY, x TIMESTAMP NULL, y TIMESTAMP NULL, z INT)");
    let far = (10..90).map(|i| format!("({i}, '2026-06-01 00:{:02}:00', '2026-06-01 00:00:00', {i})", i % 60)).collect::<Vec<_>>().join(", ");
    for t in ["k", "n"] {
        db.ok(&format!("INSERT INTO {t} VALUES (1, '2026-10-25 00:20:00', '2026-10-25 00:20:00', -1), (2, '2026-10-25 01:20:00', '2026-10-25 01:20:00', -1), (3, '2026-03-29 01:00:00', '2026-03-29 01:00:00', -2), {far}"));
    }
    db.ok("INSERT INTO f VALUES (1, '2026-10-25 00:20:00', '2026-10-25 01:20:00', -1), (2, '2026-10-25 01:20:00', '2026-10-25 01:20:00', -9), (3, '2026-03-29 01:00:00', '2026-10-25 00:20:00', 20), (4, NULL, NULL, NULL)");
    crate::tz::tests::zones(&mut db);
    let size = Some(9000);
    for zone in ["Europe/London", "Europe/Paris"] {
        crate::tz::tests::at(&mut db, zone);
        for op in ["k.ts = f.x", "f.x = k.ts", "k.ts <=> f.x", "k.ts < f.x", "k.ts <= f.x", "k.ts > f.x", "k.ts >= f.x", "k.ts IN (f.x, f.y)", "k.ts BETWEEN f.x AND f.y", "(k.a = f.z AND k.w = f.x)", "(k.ts = f.x AND (k.a = -1 OR k.w = f.y))"] {
            for on in [format!("{op} OR k.a = f.z"), format!("{op} OR k.id = 50")] {
                for q in [
                    format!("SELECT k.id * 10 + f.fid FROM f JOIN t k ON {on} ORDER BY 1"),
                    format!("SELECT COALESCE(k.id, 0) * 10 + f.fid FROM f LEFT JOIN t k ON {on} ORDER BY 1"),
                    format!("SELECT f.fid * 1000 + (SELECT COUNT(*) FROM t k WHERE {on}) FROM f ORDER BY 1"),
                    format!("SELECT fid FROM f WHERE NOT EXISTS (SELECT 1 FROM t k WHERE k.id < 3 AND ({on})) ORDER BY 1"),
                ] {
                    let ask = |t: &str| counted(&db, &q.replace(" t k ", &format!(" {t} k ")), size).0;
                    assert_eq!(ask("k"), ask("n"), "{zone}: {q}");
                }
            }
        }
    }
    // (By the key of the arm, not by reading all.)
    let (found, read) = counted(&db, "SELECT k.id FROM f JOIN k ON k.ts = f.x OR k.a = f.z WHERE f.fid = 2 ORDER BY 1", size);
    assert_eq!(found, "1, 2");
    assert!(read < 20, "{read}");
    // (The row that is found by the clock alone goes too, and none stays for want of a key.)
    db.ok("DELETE FROM k WHERE id = 1");
    let away = db.ok("DELETE FROM f WHERE fid = 1 AND NOT EXISTS (SELECT 1 FROM k WHERE k.ts = f.x OR k.a = 77 AND k.id = 1)").affected;
    assert_eq!(away, 0);
}

/// Ranges that are not apart give each row once all the same.
#[test]
fn a_row_of_two_ranges_comes_once() {
    let db = db();
    let cat = db.cat();
    let t = cat.tables.values().find(|t| t.name.ends_with("k")).unwrap().clone();
    let all = (prefix(t.id, 0), prefix(t.id, 1));
    let found = Found::Ranges(Plan { index: None, ranges: vec![all.clone(), all], score: (0, true, false), nulls: false, any: false });
    let mut n = 0;
    found.one_by_one(&t, &Pick::default(), &db, &mut |_, _| { n += 1; Ok(true) }).unwrap();
    assert_eq!(n, 60);
}

/// What is beside the OR is worked out once, not for each arm, and planning
/// ends at a bound.
#[test]
fn planning_an_or_is_not_arms_times_the_rest() {
    let db = db();
    let list = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    let arms = |n: usize, k: &str| (0..n).map(|i| format!("{k} = {i}")).collect::<Vec<_>>().join(" OR ");
    let time = |w: &str| (0..3).map(|_| { let t = std::time::Instant::now(); plan_of(&db, "k", w); t.elapsed() }).min().unwrap();
    for n in [900, 30_000] {
        let (few, many) = (format!("({}) AND c IN ({})", arms(2, "a"), list(n)), format!("({}) AND c IN ({})", arms(300, "a"), list(n)));
        assert!(plan_of(&db, "k", &many).is_some());
        let (few, many) = (time(&few), time(&many));
        assert!(many < few * 20 + std::time::Duration::from_millis(5), "{few:?}, {many:?}");
    }
    assert!(plan_of(&db, "k", &arms(2000, "a")).is_some());
    assert!(plan_of(&db, "k", &arms(2001, "a")).is_none());
    let wide = (0..1500).map(|i| format!("a IN ({i}, {})", list(20))).collect::<Vec<_>>().join(" OR ");
    assert!(plan_of(&db, "k", &wide).is_none());
}

/// A constant that a plan only looks at warns of nothing: a row that comes to
/// it does.
#[test]
fn a_look_at_the_arms_says_nothing() {
    let db = db();
    let crate::ast::Stmt::Select(sel) = Db::stmt("SELECT id FROM k WHERE b = 9 OR (c > 9 AND a = CAST('x' AS SIGNED))") else { panic!() };
    let mut ctx = Ctx::new(crate::testkit::NOW, 42);
    assert!(select(&sel, &db.cat(), &db, &mut ctx, &db.s).unwrap().rows.is_empty());
    assert!(ctx.more.warned().list.is_empty());
}

/// ... and a row that does come to it refuses a strict write, as without keys.
#[test]
fn a_value_that_does_not_fit_still_refuses_the_write() {
    let db = db();
    // (No key finds a row; the first row of the table comes to the value.)
    for w in ["(a > '2024-13-01' AND b = 9) OR a = 9", "(c IN (7, 'x') AND b = 9) OR a = 9", "(s = 5 AND b = 9) OR a = 9", "(c BETWEEN 1 AND '3x' AND b = 9) OR a = 9"] {
        assert!(plan_of(&db, "k", w).is_some(), "{w}");
        for q in ["UPDATE t SET e = 1 WHERE ", "DELETE FROM t WHERE "] {
            let [k, n] = ["k", "n"].map(|t| db.run(&format!("{}{w}", q.replace(" t ", &format!(" {t} ")))).map(|o| o.affected));
            assert!(n.is_err(), "{q}{w}");
            assert_eq!(k, n, "{q}{w}");
        }
    }
}
