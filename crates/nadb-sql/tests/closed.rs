//! As released: triggers cannot be made yet (docs/14-triggers.md section 8).
#![cfg(not(feature = "triggers"))]

use nadb_sql::ast::Stmt;

#[test]
fn a_trigger_is_one_statement_that_is_not_run() {
    let kinds = |s: &str| nadb_sql::parse_script(s).unwrap().into_iter().map(|p| p.stmt).collect::<Vec<_>>();
    let other = Stmt::Other("CREATE".into());
    let head = "CREATE TRIGGER g AFTER UPDATE ON t FOR EACH ROW ";
    let two = kinds(&format!("{}BEGIN DELETE FROM u; DELETE FROM w; END; SELECT 1", head));
    assert!(two.len() == 2 && two[0] == other && matches!(two[1], Stmt::Select(_)), "{:?}", two);
    // (Not read: nothing behind it either.)
    assert_eq!(kinds(&format!("{}BEGIN WHILE 1 DO DELETE FROM u; END WHILE; END; DELETE FROM t", head)), [other]);
    assert_eq!(kinds("DROP TRIGGER g"), [Stmt::Other("DROP".into())]);
}
