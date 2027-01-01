//! How many rows a join or a subquery reads to answer, with so little memory
//! for what it holds that a whole table does not fit. (The pool is one for the
//! process: one test at a time, in a process of their own.)

use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{Catalog, Reader};
use nadb_sql::eval::Ctx;
use nadb_sql::exec::{execute, Session};
use nadb_sql::query::{select, set_result_limit};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

/// Counts the rows it gives; knows how long its ranges are, as a store does.
#[derive(Default)]
struct Mem(BTreeMap<Vec<u8>, Vec<u8>>, Cell<usize>);

impl Reader for Mem {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.1.set(self.1.get() + 1);
        self.0.get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let rows: Vec<_> = self.0.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect();
        self.1.set(self.1.get() + rows.len());
        rows
    }
    fn scan_rev(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let rows: Vec<_> = self.0.range(s.to_vec()..e.to_vec()).rev().take(limit).map(|(k, v)| (k.clone(), v.clone())).collect();
        self.1.set(self.1.get() + rows.len());
        rows
    }
    fn about(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        Some(self.0.range(s.to_vec()..e.to_vec()).map(|(k, v)| (k.len() + v.len()) as u64).sum())
    }
}

static ONE: Mutex<()> = Mutex::new(());

struct Db(Mem, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Db {
    fn new() -> Db {
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        set_result_limit(256 << 20);
        Db(Mem::default(), one)
    }
    fn session() -> Session {
        Session { database: "app".into(), ..Default::default() }
    }
    /// Runs a write; the rows it read and changed.
    fn run(&mut self, sql: &str) -> (usize, u64) {
        let stmt = nadb_sql::parse_script(sql).unwrap().remove(0).stmt;
        let cat = Catalog::load(&self.0).unwrap();
        self.0 .1.set(0);
        let (batch, o) = execute(&stmt, sql, &cat, &self.0, &mut Ctx::default(), &Db::session()).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let read = self.0 .1.get();
        for (k, v) in batch.changes {
            match v {
                Some(v) => self.0 .0.insert(k, v),
                None => self.0 .0.remove(&k),
            };
        }
        (read, o.affected)
    }
    fn fill(&mut self, table: &str, n: usize, row: &dyn Fn(usize) -> String) {
        let rows: Vec<String> = (0..n).map(|i| format!("({})", row(i))).collect();
        rows.chunks(1000).for_each(|c| {
            self.run(&format!("INSERT INTO {table} VALUES {}", c.join(", ")));
        });
    }
    /// The answer, and how many rows were read for it.
    fn read(&self, sql: &str) -> (Vec<String>, usize) {
        let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{sql}") };
        let cat = Catalog::load(&self.0).unwrap();
        self.0 .1.set(0);
        let r = select(&sel, &cat, &self.0, &mut Ctx::default(), &Db::session()).unwrap_or_else(|e| panic!("{sql}: {e}"));
        (r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect(), self.0 .1.get())
    }
    /// The same answer with little memory, for at most `most` rows read.
    fn with_little(&self, sql: &str, kib: usize, most: usize) {
        set_result_limit(256 << 20);
        let (want, _) = self.read(sql);
        set_result_limit(kib << 10);
        let (got, read) = self.read(sql);
        set_result_limit(256 << 20);
        assert_eq!(got, want, "{sql}");
        assert!(!want.is_empty() && want != ["0"], "{sql}: {want:?}");
        assert!(read <= most, "{read} rows read: {sql}");
    }
}

/// Read in the written order before another is thought about, and what is then
/// looked at. (The written orders below would read up to 3 million rows.)
const FIRST: usize = 11_000;

/// Orders of 2000 people, 3000 rows of 300 bytes, no index but the keys.
fn shop() -> Db {
    let mut db = Db::new();
    db.run("CREATE TABLE people (id INT PRIMARY KEY, town INT, name VARCHAR(20), pad VARCHAR(300))");
    db.run("CREATE TABLE towns (id INT PRIMARY KEY, name VARCHAR(20))");
    db.run("CREATE TABLE orders (id INT PRIMARY KEY, person INT, state INT, sent INT, due INT, pad VARCHAR(300))");
    db.run("CREATE TABLE parts (ord INT, n INT, seller INT, late INT, pad VARCHAR(300), PRIMARY KEY (ord, n))");
    db.fill("towns", 20, &|i| format!("{i}, 'town{i}'"));
    db.fill("people", 1000, &|i| format!("{i}, {}, 'p{i}', REPEAT('x', 200)", i % 20));
    db.fill("orders", 3000, &|i| format!("{i}, {}, {}, {}, {}, REPEAT('x', 200)", if i % 50 == 0 { "NULL".into() } else { (i * 7 % 900).to_string() }, i % 3, i % 11, i % 13));
    db.fill("parts", 6000, &|i| format!("{}, {}, {}, {}, REPEAT('x', 200)", i / 2, i % 2, i * 11 % 1000, i % 5));
    db
}

#[test]
fn what_every_arm_of_an_or_says_joins_the_tables() {
    let mut db = shop();
    let arms = "(o.person = p.id AND p.town = 3 AND o.state IN (1, 2)) OR (o.sent < 4 AND p.id = o.person AND p.town = 5)";
    db.with_little(&format!("SELECT COUNT(*), SUM(o.id) FROM orders o, people p WHERE {arms}"), 32, 8000);
    db.with_little(&format!("SELECT COUNT(*), SUM(o.id) FROM people p JOIN orders o ON {arms}"), 128, 8000 + FIRST);
    // A write reads no more.
    let want = db.read(&format!("SELECT COUNT(*) FROM orders o, people p WHERE {arms}")).0;
    set_result_limit(1 << 20);
    let (read, changed) = db.run(&format!("UPDATE orders o, people p SET o.state = 9 WHERE {arms}"));
    assert_eq!(vec![changed.to_string()], want);
    assert!(read < 12_000, "{read}");
}

#[test]
fn a_subquery_beside_a_join_leaves_the_order_free() {
    let db = shop();
    // Written so that the long table is read for each of the short one.
    let joined = "people p, orders o, towns t WHERE p.id = o.person AND o.sent > o.due AND p.town = t.id AND t.name = 'town7'";
    for asks in ["EXISTS (SELECT * FROM parts x WHERE x.ord = o.id AND x.seller <> p.id)", "NOT EXISTS (SELECT * FROM parts x WHERE x.ord = o.id AND x.seller <> p.id AND x.late > 3)", "o.state >= (SELECT MIN(x.late) FROM parts x WHERE x.ord = o.id)"] {
        db.with_little(&format!("SELECT COUNT(*), SUM(o.id) FROM {joined} AND {asks}"), 600, 15_000 + FIRST);
        // With a LIMIT the rows are those of the written order.
        db.with_little(&format!("SELECT p.id, o.id FROM {joined} AND {asks} ORDER BY p.town LIMIT 5"), 1024, 15_000 + FIRST);
    }
}

#[test]
fn exists_without_an_index_holds_each_key_once() {
    let db = shop();
    // 3000 rows with their keys do not fit, 900 different ones do.
    for how in ["EXISTS", "NOT EXISTS"] {
        db.with_little(&format!("SELECT COUNT(*) FROM people p WHERE {how} (SELECT * FROM orders o WHERE o.person = p.id)"), 400, 80_000);
    }
}

#[test]
fn another_comparison_beside_the_equality_is_asked_of_the_rows_of_the_key() {
    let mut db = shop();
    for op in ["<>", "<", ">=", ">", "<="] {
        for how in ["EXISTS", "NOT EXISTS"] {
            let asks = format!("{how} (SELECT 1 FROM orders o WHERE p.town {op} o.sent AND o.person = p.id AND o.state > 0)");
            let (_, read) = db.read(&format!("SELECT COUNT(*) FROM people p WHERE {asks}"));
            assert!(read < 90_000, "{read}: {asks}");
            let each: Vec<String> = db.read(&format!("SELECT p.id, {asks} FROM people p ORDER BY p.id")).0;
            for id in [0, 7, 14, 350, 950] {
                // (One row outside: the subquery is run as it is.)
                assert_eq!(db.read(&format!("SELECT p.id, {asks} FROM people p WHERE p.id = {id}")).0[0], each[id], "{asks}");
            }
        }
    }
    let (read, changed) = db.run("DELETE FROM people WHERE NOT EXISTS (SELECT * FROM orders o WHERE o.person = people.id AND o.sent <> people.town)");
    assert!(changed > 0 && read < 90_000, "{changed} {read}");
}

#[test]
fn a_row_tied_to_nobody_fails_no_write() {
    let mut db = shop();
    db.run("CREATE TABLE notes (id INT PRIMARY KEY, person INT, town INT, note VARCHAR(20))");
    db.fill("notes", 600, &|i| format!("{i}, {}, {}, '{}'", if i % 10 == 0 { 5000 + i } else { i }, i % 7, if i % 10 == 0 { "abc".into() } else { (i % 9).to_string() }));
    let asks = "(SELECT * FROM notes o WHERE o.person = people.id AND o.town <> people.town AND o.note > 5)";
    for how in ["EXISTS", "NOT EXISTS"] {
        let want = db.read(&format!("SELECT COUNT(*) FROM people WHERE {how} {asks}")).0;
        assert_eq!(vec![db.run(&format!("UPDATE people SET pad = '{how}' WHERE {how} {asks}")).1.to_string()], want);
    }
}

/// Sums for each row outside, of a table with many columns that nobody asks for.
fn sales() -> Db {
    let mut db = Db::new();
    db.run(&format!("CREATE TABLE sales (id INT PRIMARY KEY, item INT, shop INT, amount INT, {})", (0..12).map(|i| format!("c{i} INT")).collect::<Vec<_>>().join(", ")));
    db.fill("sales", 6000, &|i| format!("{i}, {}, {}, {}{}", i * 7 % 1500, i * 7 % 1500 % 2 + i / 3000, i % 13, ", 1".repeat(12)));
    db
}

#[test]
fn a_group_keeps_of_its_first_row_what_is_asked_of_it() {
    let db = sales();
    db.with_little("SELECT COUNT(*) FROM sales o WHERE o.amount < (SELECT 0.9 * AVG(x.amount) FROM sales x WHERE x.item = o.item)", 1000, 120_000);
}

#[test]
fn groups_that_do_not_fit_are_made_in_parts() {
    let db = sales();
    db.with_little("SELECT COUNT(*) FROM sales o WHERE o.amount < (SELECT 0.9 * AVG(x.amount) FROM sales x WHERE x.item = o.item AND x.shop = o.shop)", 1000, 250_000);
}

/// A join inside a subquery is run again for each row outside. To look at some
/// rows of its tables each time costs more than the few it has to read.
#[test]
fn a_short_join_in_a_subquery_is_not_thought_about_for_each_row() {
    let mut db = Db::new();
    db.run("CREATE TABLE buyers (id INT PRIMARY KEY, paid INT)");
    db.run("CREATE TABLE bills (area INT, buyer INT, id INT, sent INT, PRIMARY KEY (area, id), KEY ix (area, buyer))");
    db.run("CREATE TABLE items (area INT, bill INT, nr INT, price INT, pad VARCHAR(60), PRIMARY KEY (area, bill, nr))");
    db.fill("buyers", 500, &|i| format!("{i}, {}", i % 50));
    db.fill("bills", 1500, &|i| format!("1, {}, {i}, {}", i % 500, i % 9));
    db.fill("items", 15_000, &|i| format!("1, {}, {}, {}, '{}'", i / 10, i % 10, i % 7, "x".repeat(50)));
    let (rows, read) = db.read("SELECT COUNT(*) FROM (SELECT b.paid p, (SELECT SUM(price) FROM bills, items WHERE items.area = bills.area AND items.bill = bills.id AND bills.area = 1 AND bills.buyer = b.id AND items.nr >= 0) s FROM buyers b) t WHERE p <> s");
    assert_eq!(rows.len(), 1);
    // (3 bills of 10 items for each of 500 buyers.)
    assert!(read < 40_000, "{read}");
}

/// A join of a few rows is done before anything is worked out about it.
#[test]
fn a_short_join_reads_its_rows_only() {
    let mut db = Db::new();
    db.run("CREATE TABLE firms (id INT PRIMARY KEY, name VARCHAR(60))");
    db.run("CREATE TABLE goods (id INT PRIMARY KEY, firm INT, name VARCHAR(60), KEY f (firm))");
    db.fill("firms", 10_000, &|i| format!("{i}, '{}'", "f".repeat(50)));
    db.fill("goods", 20_000, &|i| format!("{i}, {}, '{}'", i % 10_000, "g".repeat(50)));
    let (rows, read) = db.read("SELECT g.id, f.name FROM goods g JOIN firms f ON f.id = g.firm WHERE g.id = 777");
    assert_eq!(rows.len(), 1);
    assert!(read <= 4, "{read}");
    let (rows, read) = db.read("SELECT COUNT(*), SUM(g.id) FROM firms f, goods g WHERE g.firm = f.id AND f.id BETWEEN 10 AND 14");
    assert_eq!(rows.len(), 1);
    assert!(read <= 30, "{read}");
    // Nor is anything read twice, or looked at, for one of some hundreds.
    for n in [100, 250, 500, 1000, 2000] {
        let (rows, read) = db.read(&format!("SELECT g.id, f.name FROM goods g JOIN firms f ON f.id = g.firm WHERE g.id BETWEEN 1 AND {n}"));
        assert_eq!(rows.len(), n);
        assert!(read <= 2 * n + 10, "{n}: {read}");
    }
}

/// An order that is given up is not tried again for each row outside: the rows
/// at both ends of `marks`, which are looked at, say that few have f = 1.
#[test]
fn an_order_given_up_in_a_subquery_is_not_tried_for_each_row() {
    let mut db = Db::new();
    db.run("CREATE TABLE outside (id INT PRIMARY KEY)");
    db.run("CREATE TABLE marks (id INT PRIMARY KEY, f INT, pad VARCHAR(60))");
    db.run("CREATE TABLE calls (id INT PRIMARY KEY, mark INT, pad VARCHAR(60), KEY m (mark))");
    db.fill("outside", 20, &|i| format!("{i}"));
    db.fill("marks", 20_000, &|i| format!("{i}, {}, '{}'", i32::from((200..19_800).contains(&i)), "m".repeat(40)));
    db.fill("calls", 40_000, &|i| format!("{i}, {}, '{}'", i * 7 % 20_000, "c".repeat(40)));
    let (rows, read) = db.read("SELECT COUNT(*) FROM outside o WHERE (SELECT COUNT(DISTINCT c.id) FROM calls c JOIN marks k ON k.id = c.mark WHERE k.f = 1 AND c.id < 6000 AND c.mark <> o.id) > 1");
    assert_eq!(rows, ["20"]);
    // (20 times 12,000 in the written order, and five tries.)
    assert!(read < 1_000_000, "{read}");
}

/// A range in the middle of a table, where the ends of it say nothing, is
/// thought to be as long as it is.
#[test]
fn a_range_in_the_middle_is_joined_as_one_at_the_start() {
    let mut db = Db::new();
    db.run("CREATE TABLE firms (id INT PRIMARY KEY, label VARCHAR(60))");
    db.run("CREATE TABLE items (id INT PRIMARY KEY, firm INT, pad VARCHAR(60))");
    db.fill("firms", 10_000, &|i| format!("{i}, '{}'", "f".repeat(50)));
    db.fill("items", 60_000, &|i| format!("{i}, {}, '{}'", i * 7 % 10_000, "g".repeat(50)));
    let read = |from: usize| {
        let (rows, read) = db.read(&format!("SELECT i.id, f.label FROM firms f JOIN items i ON f.id = i.firm WHERE i.id BETWEEN {from} AND {}", from + 9_999));
        assert_eq!(rows.len(), 10_000);
        read
    };
    let (start, middle) = (read(1), read(30_000));
    assert!(middle < start + 500, "{start} {middle}");
}
