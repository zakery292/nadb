//! Step A (doc 08): every statement of a real schema dump parses.
//! The reference application schema is private, so it is not in the repo: point
//! NADB_SCHEMA_DIR at a folder of `mysqldump --no-data` files to run this.

use nadb_sql::ast::Stmt;

#[test]
fn whole_schema_dump_parses() {
    let Ok(dir) = std::env::var("NADB_SCHEMA_DIR") else {
        eprintln!("NADB_SCHEMA_DIR not set: skipped");
        return;
    };
    let mut tables = 0;
    let mut failures = Vec::new();
    for ent in std::fs::read_dir(&dir).unwrap() {
        let path = ent.unwrap().path();
        if path.extension().is_none_or(|e| e != "sql") || path.file_name().is_some_and(|n| n == "all.sql") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap();
        let expected = src.matches("CREATE TABLE").count();
        match nadb_sql::parse_script(&src) {
            Ok(stmts) => {
                let n = stmts.iter().filter(|s| matches!(s.stmt, Stmt::CreateTable(_))).count();
                if n != expected {
                    failures.push(format!("{}: {} of {} tables", path.display(), n, expected));
                }
                tables += n;
            }
            Err(e) => failures.push(format!("{}: {}", path.display(), e)),
        }
    }
    println!("parsed {} tables", tables);
    assert!(failures.is_empty(), "{:#?}", failures);
    assert!(tables > 0);
}
