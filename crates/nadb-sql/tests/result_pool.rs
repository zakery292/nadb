//! The result pool is one for the whole process, so its limits are tested in
//! a process of their own. Keep this file to one test.

use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{Catalog, Reader};
use nadb_sql::eval::Ctx;
use nadb_sql::exec::{execute, Session};
use nadb_sql::query::{select, set_result_limit, ResultSet};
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

/// Review of 899db0f: with room for one of the rows, a sort for LIMIT 1 was
/// refused at the second, before the worse of the two was dropped.
#[test]
fn a_sort_for_a_limit_needs_room_for_what_it_keeps() {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(5), v LONGTEXT)");
    for (i, n) in ["c", "a", "d", "b"].iter().enumerate() {
        run(&mut db, &format!("INSERT INTO t VALUES ({}, '{}', REPEAT('{}', 12000000))", i, n, n));
    }
    set_result_limit(20 << 20);
    for _ in 0..3 {
        // Again and again: what was dropped must be given back.
        for (order, first) in [("name", "a"), ("name DESC", "d")] {
            let rs = read(&db, &format!("SELECT v FROM t ORDER BY {} LIMIT 1", order)).unwrap();
            assert!(rs.rows.len() == 1 && matches!(&rs.rows[0][0], Value::Text(v) if v.len() == 12_000_000 && v.starts_with(first)));
        }
        for sql in ["SELECT v FROM t ORDER BY name LIMIT 2", "SELECT v FROM t ORDER BY name LIMIT 1 OFFSET 1", "SELECT v FROM t ORDER BY name"] {
            assert!(read(&db, sql).unwrap_err().contains("too large"), "{}", sql);
        }
    }
    set_result_limit(50 << 20);
    assert_eq!(read(&db, "SELECT v FROM t ORDER BY name").unwrap().rows.len(), 4);
}
