//! `nadb check` as a person runs it: one missing business rule blocks an
//! otherwise good migration; with the rule kept another way it is clear, and
//! what is not known stays not known.

use std::process::Command;

fn check(dir: &std::path::Path, files: &[(&str, &str)], args: &[&str]) -> (i32, String) {
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_nadb")).arg("check").args(args).current_dir(dir).env("TMPDIR", dir).output().unwrap();
    let left = std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("nadb-check-")).count();
    assert_eq!(left, 0, "its folder is gone");
    (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
}

#[test]
fn a_missing_rule_blocks_and_its_equivalent_clears_it() {
    let dir = std::env::temp_dir().join(format!("nadb-check-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tables = "CREATE TABLE orders (id INT AUTO_INCREMENT PRIMARY KEY, qty INT NOT NULL, price INT NOT NULL, total INT);\n";
    let mut many = String::from(tables);
    (0..500).for_each(|i| many += &format!("INSERT INTO orders (qty, price) VALUES ({}, 2);\n", i));
    let trigger = many.clone() + "DELIMITER $$\nCREATE TRIGGER worth BEFORE INSERT ON orders\nFOR EACH ROW BEGIN\n  SET NEW.total = NEW.qty * NEW.price;\nEND$$\nDELIMITER ;\n";
    let log = "2026-12-28T01:02:03.123456Z\t   12 Query\tINSERT INTO orders (qty, price) VALUES (3, 4)\n2026-12-28T01:02:03.123456Z\t   12 Query\tSELECT * FROM somewhere_else\n";
    let (code, said) = check(&dir, &[("a.sql", &trigger), ("q.log", log)], &["a.sql", "--queries", "q.log", "--report", "r.json"]);
    assert_eq!(code, 1, "{}", said);
    assert!(said.contains("It cannot move as it is: 1 statement must change."), "{}", said);
    assert!(said.contains("a.sql:503  CREATE TRIGGER worth (BEFORE INSERT on orders)"), "{}", said);
    assert!(said.contains("q.log:1  INSERT INTO orders") && said.contains("It runs without CREATE TRIGGER worth"), "{}", said);
    let json = std::fs::read_to_string(dir.join("r.json")).unwrap();
    assert!(json.contains("\"must_change\":1,") && json.contains("\"unknown\":1,") && json.contains("\"line\":503,"), "{}", json);

    // The same rule as a generated column.
    let kept = many.replace("total INT)", "total INT AS (qty * price) STORED)");
    let (code, said) = check(&dir, &[("a.sql", &kept)], &["a.sql", "--queries", "q.log"]);
    assert_eq!(code, 0, "{}", said);
    assert!(said.contains("Nothing that was given must change, but 1 statement is not known.") && said.contains("somewhere_else"), "{}", said);

    // Without queries it says so; a file that is not there is no all-clear.
    let (code, said) = check(&dir, &[], &["a.sql"]);
    assert!(code == 0 && said.contains("The application's own queries: none were given."), "{}", said);
    assert_eq!(check(&dir, &[], &["b.sql"]).0, 2);
    assert_eq!(check(&dir, &[], &[]).0, 2);
    std::fs::remove_dir_all(&dir).unwrap();
}
