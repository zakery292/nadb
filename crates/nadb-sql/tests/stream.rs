use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{Catalog, Reader};
use nadb_sql::eval::Ctx;
use nadb_sql::exec::{execute, Session};
use nadb_sql::query::{select, ResultSet};
use nadb_sql::value::Value;
use std::collections::BTreeMap;

#[derive(Default)]
struct Mem(BTreeMap<Vec<u8>, Vec<u8>>);

impl Reader for Mem {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.0.get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.0.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

fn session() -> Session {
    Session { database: "app".into(), ..Default::default() }
}

fn run(db: &mut Mem, sql: &str) {
    let stmt = nadb_sql::parse_script(sql).unwrap().remove(0).stmt;
    let cat = Catalog::load(db).unwrap();
    let (batch, _) = execute(&stmt, sql, &cat, db, &mut Ctx::default(), &session()).unwrap();
    for (k, v) in batch.changes {
        match v {
            Some(v) => db.0.insert(k, v),
            None => db.0.remove(&k),
        };
    }
}

fn read(db: &Mem, sql: &str) -> Result<ResultSet, String> {
    let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
    select(&sel, &Catalog::load(db).unwrap(), db, &mut Ctx::default(), &session())
}

use nadb_sql::query::stream::{select_to, Sink};

#[derive(Default)]
struct Rows {
    fields: Option<ResultSet>,
    rows: Vec<Vec<Value>>,
    fail: bool,
}

impl Sink for Rows {
    fn fields(&mut self, rs: &ResultSet) -> Result<(), String> {
        assert!(self.fields.is_none() && rs.rows.is_empty());
        self.fields = Some(rs.clone());
        Ok(())
    }
    fn row(&mut self, row: Vec<Value>) -> Result<(), String> {
        assert_eq!(self.fields.as_ref().unwrap().columns.len(), row.len());
        if self.fail && !self.rows.is_empty() {
            return Err("client stopped".into());
        }
        self.rows.push(row);
        Ok(())
    }
}

fn data() -> Mem {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, v BLOB, d DECIMAL(9,2), KEY ab(a,b))");
    run(&mut db, "INSERT INTO t VALUES (1,1,2,NULL,0.1),(2,1,3,X'00FF',NULL),(3,1,1,X'AA',3.14),(4,2,8,NULL,0.01)");
    db
}

fn send(db: &Mem, sql: &str, rows: &mut Rows, limit: Option<u64>) -> Result<ResultSet,String> {
    let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
    select_to(&sel, &Catalog::load(db).unwrap(), db, &mut Ctx::default(), &Session { select_limit: limit, ..session() }, rows)
}

#[test]
fn fields_before_rows_and_no_collection() {
    let db = data();
    for sql in [
        "SELECT * FROM t", "SELECT id FROM t WHERE a=1 ORDER BY b DESC",
        "SELECT a,b,d FROM t WHERE a=1 AND b>=2 ORDER BY b DESC LIMIT 1 OFFSET 1",
        "SELECT id,v FROM t WHERE b=3 ORDER BY id DESC", "SELECT v FROM t LIMIT 0",
        "SELECT d FROM t WHERE a>9", "SELECT id FROM t ORDER BY id DESC LIMIT 3 OFFSET 1",
    ] {
        let reference = read(&db, sql).unwrap();
        let mut got = Rows::default();
        let result = send(&db, sql, &mut got, None).unwrap();
        assert!(got.fields.is_some(), "{sql}");
        let meta = got.fields.unwrap();
        assert_eq!(meta.columns, reference.columns, "{sql}");
        assert_eq!(meta.flags, reference.flags, "{sql}");
        assert_eq!(got.rows, reference.rows, "{sql}");
        assert!(result.rows.is_empty());
    }
    let mut got = Rows::default();
    send(&db, "SELECT id FROM t ORDER BY id", &mut got, Some(2)).unwrap();
    assert_eq!(got.rows.len(), 2);
}

#[test]
fn no_retry_after_first_row() {
    let db = data();
    let mut got = Rows { fail: true, ..Rows::default() };
    assert_eq!(send(&db, "SELECT id FROM t", &mut got, None).unwrap_err(), "client stopped");
    assert_eq!(got.rows.len(), 1);
}

#[test]
fn keep_buffering_when_rows_are_needed_together() {
    let db = data();
    for sql in ["SELECT DISTINCT a FROM t", "SELECT SUM(a) FROM t", "SELECT v FROM t ORDER BY d", "SELECT id FROM t UNION ALL SELECT a FROM t"] {
        let mut got = Rows::default();
        let out = send(&db, sql, &mut got, None).unwrap();
        assert!(got.fields.is_none() && got.rows.is_empty(), "{sql}");
        assert_eq!(out.rows, read(&db, sql).unwrap().rows, "{sql}");
    }
}

/// `Mem` that counts the entries read, with sizes known.
struct Counted(Mem, std::cell::Cell<usize>);

impl Reader for Counted {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.1.set(self.1.get() + 1);
        self.0.get(k)
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let got = self.0.scan(s, e, limit);
        self.1.set(self.1.get() + got.len());
        got
    }
    fn about(&self, s: &[u8], e: &[u8]) -> Option<u64> {
        Some(self.0.0.range(s.to_vec()..e.to_vec()).map(|(k, v)| (k.len() + v.len()) as u64).sum())
    }
}

/// ORDER BY the primary key may walk the table so that a large answer needs
/// no memory, but not where an index finds a few rows: those are sorted.
#[test]
fn few_rows_by_an_index_are_sorted_not_looked_for_in_the_table() {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE f (id INT PRIMARY KEY, a INT, s VARCHAR(9), w TEXT, KEY a(a), KEY sa(s, a))");
    let wide = "x".repeat(3000);
    for from in (0..4000).step_by(500) {
        let rows: Vec<_> = (from..from + 500).map(|i| format!("({i},{},'{}','{wide}')", if i % 100 == 7 { 1 } else { 5 }, if i % 200 == 7 { "few" } else { "most" })).collect();
        run(&mut db, &format!("INSERT INTO f VALUES {}", rows.join(",")));
    }
    let cat = Catalog::load(&db).unwrap();
    let db = Counted(db, Default::default());
    for (sql, rows, streamed) in [
        ("SELECT id FROM f WHERE a=1 ORDER BY id", 40, true), // (the index is in that order)
        ("SELECT id FROM f WHERE s='few' ORDER BY id", 20, false),
        ("SELECT id FROM f WHERE s='few' AND a=1 AND w>'a' ORDER BY id DESC", 20, true),
        ("SELECT id FROM f WHERE s IN ('few','none') AND a<=3 ORDER BY id", 20, false),
        ("SELECT id FROM f WHERE a=5 ORDER BY id", 3960, true),
        ("SELECT id,w FROM f WHERE s IN ('most','none') ORDER BY id", 3980, true),
        ("SELECT id FROM f WHERE w>'a' ORDER BY id", 4000, true),
    ] {
        let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{sql}") };
        let mut out = Rows::default();
        db.1.set(0);
        let back = select_to(&sel, &cat, &db, &mut Ctx::default(), &session(), &mut out).unwrap();
        assert_eq!(out.fields.is_some(), streamed, "{sql}");
        let got: Vec<_> = if streamed { out.rows } else { back.rows };
        assert_eq!(got, select(&sel, &cat, &db.0, &mut Ctx::default(), &session()).unwrap().rows, "{sql}");
        assert_eq!(got.len(), rows, "{sql}");
        assert!(rows > 100 || db.1.get() < 4 * rows, "{sql}: {} entries read", db.1.get());
    }
}

/// A first table whose only key finds nearly every row is as good as one
/// without a key: the join starts at the table that a key does narrow.
#[test]
fn a_join_does_not_start_at_a_key_that_finds_nearly_every_row() {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE big (id INT PRIMARY KEY, u INT, s VARCHAR(20), KEY u(u), KEY s(s))");
    run(&mut db, "CREATE TABLE small (id INT PRIMARY KEY, who INT, KEY who(who))");
    for from in (0..20_000).step_by(1000) {
        let rows: Vec<_> = (from..from + 1000).map(|i| format!("({i},{},'planned')", i % 500)).collect();
        run(&mut db, &format!("INSERT INTO big VALUES {}", rows.join(",")));
    }
    let rows: Vec<_> = (0..500).map(|i| format!("({i},{})", i + 7)).collect();
    run(&mut db, &format!("INSERT INTO small VALUES {}", rows.join(",")));
    let cat = Catalog::load(&db).unwrap();
    let db = Counted(db, Default::default());
    for sql in [
        "SELECT big.id FROM big JOIN small ON small.id=big.u WHERE small.who=9 AND big.s IN ('planned','other')",
        "SELECT big.id FROM big JOIN small ON small.id=big.u WHERE small.who=9 AND big.s='planned' ORDER BY big.id",
        "SELECT big.id FROM big, small WHERE small.id=big.u AND small.who=9 AND big.s='planned' ORDER BY big.id DESC LIMIT 50",
    ] {
        let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{sql}") };
        db.1.set(0);
        let mut rows: Vec<_> = select(&sel, &cat, &db, &mut Ctx::default(), &session()).unwrap().rows.into_iter().map(|r| match r[0] { Value::Int(n) => n, ref x => panic!("{x:?}") }).collect();
        assert!(db.1.get() < 200, "{sql}: {} entries read", db.1.get());
        rows.sort_unstable();
        assert_eq!(rows, (0..40).map(|i| 2 + 500 * i).collect::<Vec<_>>(), "{sql}");
    }
}

/// Only what may be run twice, and is quick for the rows it reads, is tried
/// beside long reads.
#[test]
fn what_is_light() {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE t (id INT PRIMARY KEY, a INT, s TEXT, j JSON, at DATETIME)");
    run(&mut db, "CREATE TABLE heavy (id INT PRIMARY KEY, s TEXT, h TEXT GENERATED ALWAYS AS (SHA2(s, 512)) VIRTUAL)");
    run(&mut db, "CREATE VIEW w AS SELECT * FROM t");
    let is = |sql: &str| {
        let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
        nadb_sql::query::light::is_light(&sel, &Catalog::load(&db).unwrap(), &session())
    };
    for sql in [
        "SELECT * FROM t WHERE a + 0 > 3 LIMIT 5",
        "SELECT COUNT(DISTINCT a), MAX(s) FROM t WHERE s LIKE 'x%' AND at > NOW() - INTERVAL 1 DAY GROUP BY a HAVING COUNT(*) > 1 ORDER BY 1",
        "SELECT x.id, IFNULL(y.s, '-') FROM t x LEFT JOIN t y ON y.id = x.a WHERE x.a IN (1, 2) ORDER BY y.a",
        "SELECT CASE WHEN a BETWEEN 1 AND 2 THEN CAST(s AS UNSIGNED) ELSE -a END FROM t WHERE j IS NOT NULL",
    ] {
        assert!(is(sql), "{sql}");
    }
    for e in [
        "SLEEP(1)", "BENCHMARK(9, 1)", "GET_LOCK('a', 1)", "RELEASE_LOCK('a')", "LAST_INSERT_ID(7)", "RAND()", "UUID()", "SYSDATE()", "@@nadb_term",
        "SHA2(REPEAT(s, 2000), 512)", "REPLACE(s, 'a', s)", "RPAD(s, 9999999, 'x')", "s REGEXP '(a+)+b'", "j->'$.x'", "JSON_LENGTH(j)", "CAST(s AS JSON)", "s LIKE s",
        "ROW_NUMBER() OVER (ORDER BY a)", "(SELECT MAX(a) FROM t)", "EXISTS (SELECT 1 FROM t)",
    ] {
        for sql in [format!("SELECT {e} FROM t"), format!("SELECT id FROM t WHERE IFNULL({e}, 1)"), format!("SELECT id FROM t ORDER BY {e}"), format!("SELECT x.id FROM t x JOIN t y ON y.id = {}", e.replace("(s", "(x.s").replace(" s", " x.s"))] {
            // (Some are refused where they stand.)
            if nadb_sql::parse_script(&sql).is_ok() {
                assert!(!is(&sql), "{sql}");
            }
        }
    }
    for sql in [
        "SELECT * FROM w", "SELECT * FROM (SELECT a FROM t) d", "SELECT a FROM t UNION SELECT 1", "WITH c AS (SELECT a FROM t) SELECT * FROM c",
        "SELECT a FROM t FOR UPDATE", "SELECT table_name FROM information_schema.tables", "SELECT id FROM heavy",
    ] {
        assert!(!is(sql), "{sql}");
    }
}

#[test]
fn what_is_clearly_long_is_not_tried() {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE t (id INT PRIMARY KEY, a INT, n INT, KEY ka (a, n))");
    run(&mut db, "CREATE TABLE few (id INT PRIMARY KEY, n INT)");
    let rows = |to: i32| (0..to).map(|i| format!("({i}, {}, {})", i % 100, i % 7)).collect::<Vec<_>>().join(", ");
    run(&mut db, &format!("INSERT INTO t VALUES {}", rows(5000)));
    run(&mut db, "INSERT INTO few VALUES (1, 1), (2, 2)");
    let cat = Catalog::load(&db).unwrap();
    let long = |sql: &str| {
        let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
        assert!(nadb_sql::query::light::is_light(&sel, &cat, &session()), "{sql}");
        nadb_sql::query::light::is_long(&sel, &cat, &db, &session(), 1000, &|a, b| db.scan(a, b, 2000).len())
    };
    for sql in [
        "SELECT COUNT(*), SUM(n) FROM t",
        "SELECT * FROM t WHERE n = 3",
        "SELECT SUM(n) FROM t WHERE id BETWEEN 100 AND 1600",
        "SELECT n, COUNT(*) FROM t WHERE id < 1500 GROUP BY n ORDER BY 2 LIMIT 5",
        "SELECT * FROM t ORDER BY n LIMIT 5",
        "SELECT * FROM t LIMIT 3000",
        "SELECT DISTINCT n FROM t LIMIT 100",
        "SELECT MAX(id) FROM t WHERE n = 3",
        // (Each leads to a row elsewhere.)
        "SELECT SUM(id) FROM t WHERE a < 6",
        "SELECT x.id FROM t x JOIN t y ON y.id = x.a",
    ] {
        assert!(long(sql), "{sql}");
    }
    for sql in [
        "SELECT * FROM t LIMIT 5",
        "SELECT * FROM t WHERE n + 0 > 3 LIMIT 5",
        "SELECT * FROM t ORDER BY id DESC LIMIT 5",
        "SELECT * FROM t WHERE a = 7 ORDER BY n LIMIT 5",
        "SELECT SUM(n) FROM t WHERE id BETWEEN 100 AND 1000",
        "SELECT SUM(n) FROM t WHERE id IN (1, 2, 3000)",
        "SELECT * FROM t WHERE a = 7 ORDER BY id",
        "SELECT * FROM t WHERE id = 1 OR id = 4000",
        "SELECT MIN(id), MAX(id) FROM t",
        "SELECT x.id FROM t x JOIN t y ON y.id = x.a WHERE x.id < 20",
        "SELECT x.id FROM t x JOIN t y ON y.id = x.a AND y.id = 4",
        "SELECT t.id FROM t JOIN few ON few.id = t.id",
    ] {
        assert!(!long(sql), "{sql}");
    }
}
