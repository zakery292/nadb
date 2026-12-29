//! What an account must not get. Three faults planted here by an independent reviewer went past the tests
//! of rights and row policies he ran, on 28 December 2026.
use std::collections::BTreeMap;
use std::sync::Arc;

use nadb_sql::access::check;
use nadb_sql::acl::{Access, Acl, ColumnGrant};
use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{Catalog, TableDef};
use nadb_sql::exec::Session;
use nadb_sql::policy::Security;
use nadb_sql::parse_in;

fn stmt(sql: &str) -> Stmt {
    parse_in(sql, "app").unwrap().remove(0).stmt
}

fn catalog() -> Catalog {
    let Stmt::CreateTable(ct) = stmt("CREATE TABLE t (id INT PRIMARY KEY, secret INT)") else { panic!("table parse") };
    let def = Arc::new(TableDef::new(&ct, 1, "app.t").unwrap());
    Catalog { tables: Arc::new(BTreeMap::from([("app.t".into(), def)])), ..Catalog::default() }
}

fn code(sql: &str, a: &Access) -> Option<u16> {
    let cat = catalog();
    check(&stmt(sql), &cat, &Acl::default(), &Session { database: "app".into(), ..Session::default() }, a).err().map(|e| e.code)
}

#[test]
fn a_grant_on_secret_does_not_grant_id() {
    let a = Access { columns: vec![ColumnGrant {
        db: "app".into(), tbl: "t".into(), col: "secret".into(), privs: vec!["SELECT".into()],
    }], ..Access::default() };
    assert_eq!(code("SELECT id FROM t", &a), Some(1143), "the id column was read with a grant on secret only");
}

#[test]
fn admin_without_select_cannot_read_table() {
    let a = Access { admin: true, ..Access::default() };
    assert_eq!(code("SELECT id FROM t", &a), Some(1142), "CREATE USER authority granted SELECT on app.t");
}

#[test]
fn row_security_blocks_whole_table_change() {
    let mut security = BTreeMap::new();
    security.insert("app.t".into(), Arc::new(Security { enabled: true, ..Security::default() }));
    let a = Access {
        grants: vec![("app".into(), "t".into(), vec!["DROP".into()])],
        security: Arc::new(security),
        ..Access::default()
    };
    assert_eq!(code("TRUNCATE TABLE t", &a), Some(1142), "a row-secured table was truncated without administrator authority");
}
