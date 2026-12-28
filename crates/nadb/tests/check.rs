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
    assert_eq!(code, 3, "{}", said);
    assert!(said.contains("Nothing that was given is refused, but 1 statement is not known: read them") && said.contains("somewhere_else"), "{}", said);

    // Without queries it says so; a file that is not there is no all-clear.
    let (code, said) = check(&dir, &[], &["a.sql"]);
    assert!(code == 0 && said.contains("The application's own queries: none were given."), "{}", said);
    assert_eq!(check(&dir, &[], &["b.sql"]).0, 2);
    assert_eq!(check(&dir, &[], &[]).0, 2);

    // Values that are not there, with or without an Execute (P247).
    let t = "CREATE TABLE t (id INT PRIMARY KEY, v INT);\nINSERT INTO t VALUES (1, 1);\n";
    let (code, said) = check(&dir, &[("t.sql", t), ("u.sql", "UPDATE t SET v=v+? WHERE id=?;\n")], &["t.sql", "--queries", "u.sql"]);
    assert!(code == 3 && said.contains("u.sql:1  UPDATE t SET v=v+? WHERE id=?") && said.contains("Not known (1)"), "{}", said);
    let at = "2026-12-28T01:02:03.123456Z\t   12 ";
    let log = format!("{at}Prepare\tUPDATE t SET v=? WHERE id=?\n{at}Prepare\tDELETE FROM t WHERE id=?\n{at}Execute\tUPDATE t SET v=5 WHERE id=1\n");
    let (code, said) = check(&dir, &[("p.log", &log)], &["t.sql", "--queries", "p.log"]);
    assert!(code == 3 && said.contains("p.log:2  DELETE") && said.contains("Not known (1)") && said.contains("1 UPDATE"), "{}", said);

    // A trigger acts on its own database's table, and on an upsert (P248).
    let two = "CREATE DATABASE east; CREATE DATABASE west;\nCREATE TABLE east.o (id INT PRIMARY KEY, n INT); CREATE TABLE west.o (id INT PRIMARY KEY, n INT);\nUSE east;\nDELIMITER $$\nCREATE TRIGGER up BEFORE UPDATE ON o FOR EACH ROW BEGIN SET NEW.n = 1; END$$\nDELIMITER ;\n";
    let asks = "INSERT INTO west.o VALUES (1,1) ON DUPLICATE KEY UPDATE n=2;\nINSERT INTO east.o VALUES (1,1) ON DUPLICATE KEY UPDATE n=2;\nINSERT INTO east.o VALUES (2,1);\n";
    let (code, said) = check(&dir, &[("two.sql", two), ("asks.sql", asks)], &["two.sql", "--queries", "asks.sql"]);
    assert!(code == 1 && said.contains("Runs, but not as in MySQL (1)") && said.contains("asks.sql:2  INSERT") && said.contains("2 INSERT"), "{}", said);

    // Accepted without effect is no all-clear (P251).
    let (code, said) = check(&dir, &[("l.sql", "CREATE TABLE l (id INT PRIMARY KEY, n INT);\nLOCK TABLES l WRITE;\nUPDATE l SET n=n+1 WHERE id=1;\nUNLOCK TABLES;\n")], &["l.sql"]);
    assert!(code == 3 && said.contains("1 statement does not do what MySQL does"), "{}", said);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn its_node_has_a_key_and_accounts_of_its_own() {
    let dir = std::env::temp_dir().join(format!("nadb-check-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // A dump's views name accounts of the server it is from, which are not
    // here; and an account statement does not lock us out.
    let sql = "CREATE TABLE t (id INT PRIMARY KEY, q INT);\nINSERT INTO t VALUES (1, 1);\n\
        /*!50001 CREATE ALGORITHM=UNDEFINED */ /*!50013 DEFINER=`shopkeeper`@`localhost` SQL SECURITY DEFINER */ /*!50001 VIEW v AS SELECT * FROM t */;\n\
        CREATE DEFINER='a'@localhost VIEW w AS SELECT * FROM v;\nRENAME USER root TO other;\nDROP USER root;\nSELECT * FROM w;\nUPDATE v SET q = 2;\n";
    std::fs::write(dir.join("a.sql"), sql).unwrap();
    // The person's own cluster has another key, and wants TLS.
    let key = dir.join("theirs");
    let nadb = || Command::new(env!("CARGO_BIN_EXE_nadb"));
    assert!(nadb().args(["key", "new"]).arg(&key).status().unwrap().success());
    let out = nadb().args(["check", "a.sql"]).current_dir(&dir).env("TMPDIR", &dir).env("NADB_KEY_FILE", &key).env("NADB_TLS", "require").output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    // (3: something is left to look at.)
    assert!(out.status.code() == Some(3) && said.contains("but 2 statements are not known") && said.contains("2 CREATE VIEW"), "{}", said);
    std::fs::remove_dir_all(&dir).unwrap();
}
