use super::*;
use crate::testkit::{Db, NOW};
use std::cell::Cell;

struct Count<'a> {
    db: &'a Db,
    tracked: bool,
    primary: Cell<usize>,
    entries: Cell<usize>,
}

impl Count<'_> {
    fn count(&self, key: &[u8]) {
        let n = if key.get(4..6) == Some(&[0, 0]) { &self.primary } else { &self.entries };
        n.set(n.get() + 1);
    }
}

impl Reader for Count<'_> {
    fn index_only(&self, _: u32) -> bool { true }
    fn recorded(&self) -> bool { self.tracked }

    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.count(k);
        self.db.get(k)
    }

    fn scan(&self, lo: &[u8], hi: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let page = self.db.scan(lo, hi, limit);
        for (key, _) in &page {
            self.count(key);
        }
        page
    }
}

fn check(db: &Db, sql: &str, hits: usize, covered: bool) {
    check_counts(db, sql, hits, hits, covered);
}

fn check_counts(db: &Db, sql: &str, hits: usize, gets: usize, covered: bool) -> Vec<Vec<Value>> {
    let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
    let run = |tracked| {
        let rd = Count { db, tracked, primary: Cell::new(0), entries: Cell::new(0) };
        let r = select(&sel, &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
        assert_eq!(rd.entries.get(), hits, "{sql}");
        assert_eq!(rd.primary.get(), if covered && !tracked { 0 } else { gets }, "{sql}");
        r.rows
    };
    let rows = run(false);
    assert_eq!(rows, run(true), "{sql}");
    rows
}

#[test]
fn overlapping_ranges_visit_each_entry_once_without_reading_the_table() {
    let db = Db::new();
    db.ok("create table t (id int primary key, k int, payload int, key ix(k desc))");
    db.ok("insert into t values (1,4,0),(2,-1,1),(3,2,2),(4,2,3),(5,7,4),(6,null,5)");
    let range = " from t force index(ix) where k between -2 and 2 or k between 1 and 6";
    check(&db, &format!("select count(k), sum(k), min(id), max(id), avg(k){range}"), 4, true);
    // All four keys must be sorted, only the first two are looked up by
    // the tracking reader. A covering scan must fetch neither row.
    let rows = check_counts(&db, &format!("select id,k{range} limit 2"), 4, 2, true);
    assert_eq!(rows, vec![vec![Value::Int(1),Value::Int(4)],vec![Value::Int(2),Value::Int(-1)]]);
    check(&db, &format!("select k,count(*),sum(id){range} group by k"), 4, true);
    check(&db, &format!("select sum(payload){range}"), 4, false);
    check(&db, "select id,k from t where k in (4,2,2) for update", 3, false);
}

#[test]
fn unique_keys_with_and_without_null_and_composite_primary() {
    let db = Db::new();
    db.ok("create table t (a int,b int,d decimal(10,2), primary key(a desc,b), unique key ix(d desc))");
    db.ok("insert into t values (3,4,null),(1,2,-1.11),(3,5,null),(2,1,0.11)");
    check(&db, "select a,b,d from t force index(ix) where d is null", 2, true);
    check(&db, "select a,b,d from t force index(ix) where d in (-1.11,0.11)", 2, true);
}

#[test]
fn full_values_required_including_the_filter_and_the_primary_key() {
    let db = Db::new();
    db.ok("create table t (id varchar(20) primary key, x int, y varchar(20), key ix(x,y(2)))");
    db.ok("insert into t values ('A',1,'Zebra'),('B',1,'Zed')");
    check(&db, "select x from t where x=1", 2, true);
    // Neither a prefix nor collation weights tell the original spelling.
    check(&db, "select id from t where x=1", 2, false);
    check(&db, "select y from t where x=1", 2, false);
    check(&db, "select count(*) from t where x=1 and length(y)>3", 2, false);
}

#[test]
fn bytes_in_both_directions_and_residual_checks() {
    let db = Db::new();
    db.ok("create table t (id varbinary(12) primary key, a int unsigned, b varbinary(12), key ix(a,b desc))");
    db.ok("insert into t values (x'010000',2,x'0001ff'),(x'00ff',2,x'00ff00'),(x'ff00',2,null),(x'01',3,x'')");
    check(&db, "select b,id from t where a=2 and length(b)=3", 3, true);
    check(&db, "select id,b from t where a=2 order by b limit 3", 3, true);
    check(&db, "select count(b),max(b) from t where a in (2,3)", 4, true);
}

#[test]
fn only_floating_zero_needs_its_row() {
    let db = Db::new();
    db.ok("create table t (id int primary key, d double, key ix(d desc))");
    db.ok("insert into t values (1,0),(2,2.25),(3,-1.5)");
    // Both signs have the same index entry. Put the negative sign in
    // the row directly, independent of how SQL literals are evaluated.
    let cat = db.cat();
    let t = cat.get("app.t").unwrap();
    let vals = [Value::Int(1), Value::Float(-0.0)];
    db.put(row_key(t, &pk_bytes(t, &vals)), row_encode(&vals));
    let rd = Count { db: &db, tracked: false, primary: Cell::new(0), entries: Cell::new(0) };
    let Stmt::Select(sel) = Db::stmt("select d from t force index(ix) where d between -2 and 3 order by id") else { panic!() };
    let r = select(&sel, &cat, &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
    assert_eq!(rd.entries.get(), 3);
    assert_eq!(rd.primary.get(), 1);
    assert!(matches!(r.rows[0][0], Value::Float(x) if x.to_bits() == (-0.0f64).to_bits()));
    assert_eq!(r.rows[1][0], Value::Float(2.25));
    assert_eq!(r.rows[2][0], Value::Float(-1.5));
}

#[test]
fn large_decimal_sign_and_scale() {
    let db = Db::new();
    db.ok("create table t (id int primary key, x int, d decimal(65,17), key ix(x,d desc))");
    let magnitude = "987654321012345678901234567890123456789012345678.12345678900000000";
    db.ok(&format!("insert into t values (1,1,{magnitude}),(2,1,-{magnitude}),(3,1,9.1),(4,1,null)"));
    check(&db, "select id,d from t where x=1", 4, true);
}

#[test]
fn integer_intervals_are_a_test_not_an_assumption_about_the_plan() {
    let db = Db::new();
    db.ok("create table t (id int primary key, x int, k bigint unsigned, key ix(x,k desc))");
    db.ok("insert into t values (1,1,null),(2,1,1),(3,1,2),(4,1,3),(5,1,4),(6,1,18446744073709551615)");
    // A whole leading prefix, also containing non-matching values.
    let sql = "select id,k from t force index(ix) where x=1 and (k between 4 and 2 or k=1 or (k>2 and k<4) or k in(1,18446744073709551615)) order by id";
    let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
    let rd = Count { db: &db, tracked: false, primary: Cell::new(0), entries: Cell::new(0) };
    let r = select(&sel, &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
    assert_eq!(r.rows.iter().map(|r| r[0].as_i128().unwrap()).collect::<Vec<_>>(), vec![2,4,6]);
    assert_eq!(rd.primary.get(), 0);
}

#[test]
fn streaming_and_explain_use_the_same_proof() {
    #[derive(Default)]
    struct Rows(Vec<Vec<Value>>);
    impl stream::Sink for Rows {
        fn fields(&mut self, _: &ResultSet) -> Result<(), String> { Ok(()) }
        fn row(&mut self, r: Vec<Value>) -> Result<(), String> {
            self.0.push(r);
            Ok(())
        }
    }
    let db = Db::new();
    db.ok("create table t (id int primary key, k int, v int, key ix(k))");
    db.ok("insert into t values (1,4,100),(2,2,200),(3,2,300),(4,4,400)");
    db.ok("create table dest (id int primary key, v int)");
    let rd = Count { db: &db, tracked: false, primary: Cell::new(0), entries: Cell::new(0) };
    let explains = |sql| {
        let Stmt::Show(Show::Explain { stmt, refused }) = Db::stmt(&format!("explain format=traditional {sql}")) else { panic!() };
        let r = explain::explain(&stmt, refused.as_deref(), &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
        r.rows.iter().any(|row| row[11].to_text().unwrap_or_default().contains("Using index"))
    };
    let sql = "select id,k from t where k=4 or k=2";
    assert!(explains(sql));
    assert!(!explains("select id,v from t where k=4 or k=2"));
    assert!(!explains("select id,k from t where k=2 for update"));
    assert!(!explains("update dest set v=1 where id in (select id from t where k=2)"));
    assert!(!explains("delete from dest where id in (select id from t where k=2)"));
    let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
    let mut rows = Rows::default();
    stream::select_to(&sel, &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s, &mut rows).unwrap();
    assert_eq!(rows.0.iter().map(|r| r[0].as_i128().unwrap()).collect::<Vec<_>>(), vec![1,2,3,4]);
    assert_eq!(rd.primary.get(), 0);
}

#[test]
fn a_covering_range_costs_no_primary_seeks() {
    // The index and table are large. The range spans a sixth of the
    // index, expensive if each entry leads to a separate row.
    struct Estimates<'a>(Count<'a>);
    impl Reader for Estimates<'_> {
        fn index_only(&self, _: u32) -> bool { true }
        fn about(&self, lo: &[u8], _: &[u8]) -> Option<u64> {
            Some(if lo.len() == 6 { 6 * WIDE_FROM } else { WIDE_FROM })
        }
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
        fn scan(&self, lo: &[u8], hi: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.scan(lo, hi, limit)
        }
    }
    let db = Db::new();
    db.ok("create table t (id int primary key, k int, v int, key ix(k))");
    db.ok("insert into t values (1,9,1),(2,4,2),(3,2,3),(4,7,4),(5,0,5),(6,null,6)");
    let run = |sql, entries, gets| {
        let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
        let rd = Estimates(Count { db: &db, tracked: false, primary: Cell::new(0), entries: Cell::new(0) });
        let r = select(&sel, &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
        assert_eq!((rd.0.entries.get(),rd.0.primary.get()), (entries,gets));
        r.rows[0][0].as_i128().unwrap()
    };
    assert_eq!(run("select sum(k) from t where k between 1 and 5", 2, 0), 6);
    assert_eq!(run("select sum(v) from t where k between 1 and 5", 0, 6), 5);
    // Table order matters here. Do not trade it for a cheaper index scan.
    assert_eq!(run("select k from t where k between 1 and 5 limit 1", 0, 6), 4);
}

#[test]
fn large_or_skips_the_entry_buffer_only_when_it_would_be_needed() {
    // The store estimates many entries. A few real rows suffice to check
    // both the chosen access path and the resulting primary key order.
    struct Large<'a>(Count<'a>);
    impl Reader for Large<'_> {
        fn index_only(&self, _: u32) -> bool { true }
        fn about(&self, _: &[u8], _: &[u8]) -> Option<u64> { Some(32 << 20) }
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k) }
        fn scan(&self, lo: &[u8], hi: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.scan(lo, hi, limit)
        }
    }
    let db = Db::new();
    db.ok("create table t (id int primary key, k int, key ix(k))");
    db.ok("insert into t values (1,4),(2,1),(3,3),(4,2)");
    let run = |what: &str, direct: bool| {
        let sql = format!("select {what} from t force index(ix) where k between 1 and 2 or k = 4");
        let stmt = Db::stmt(&sql);
        let rd = Large(Count { db: &db, tracked: false, primary: Cell::new(0), entries: Cell::new(0) });
        let plan = explain::explain(&stmt, None, &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
        assert_eq!(plan.rows[0][11].to_text().unwrap_or_default().contains("Using index"), direct);
        let Stmt::Select(sel) = stmt else { panic!() };
        let r = select(&sel, &db.cat(), &rd, &mut Ctx::new(NOW, 1), &db.s).unwrap();
        assert_eq!(rd.0.entries.get(), 3);
        assert_eq!(rd.0.primary.get(), if direct { 0 } else { 3 });
        r.rows.into_iter().map(|row| row[0].as_i128().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(run("id", false), vec![1, 2, 4]);
    assert_eq!(run("sum(k)", true), vec![7]);
}
