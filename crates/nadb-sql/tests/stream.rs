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
