//! `nadb check` as a person runs it: one missing business rule blocks an
//! otherwise good migration; with the rule kept another way it is clear, and
//! what is not known stays not known.

mod common;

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
    let trigger = many.clone() + "DELIMITER $$\nCREATE TRIGGER worth BEFORE INSERT ON orders\nFOR EACH ROW BEGIN\n  SET @worth = NEW.qty * NEW.price; SET NEW.total = @worth;\nEND$$\nDELIMITER ;\n";
    let log = "2026-12-28T01:02:03.123456Z\t   12 Query\tINSERT INTO orders (qty, price) VALUES (3, 4)\n2026-12-28T01:02:03.123456Z\t   12 Query\tSELECT * FROM somewhere_else\n";
    let (code, said) = check(&dir, &[("a.sql", &trigger), ("q.log", log)], &["a.sql", "--queries", "q.log", "--report", "r.json"]);
    assert_eq!(code, 1, "{}", said);
    assert!(said.contains("It cannot move as it is: 1 statement must change."), "{}", said);
    assert!(said.contains("a.sql:503  CREATE TRIGGER worth (BEFORE INSERT on orders)"), "{}", said);
    assert!(said.contains("q.log:1  INSERT INTO orders") && said.contains("It runs without CREATE TRIGGER worth"), "{}", said);
    let json = std::fs::read_to_string(dir.join("r.json")).unwrap();
    assert!(json.contains("\"must_change\":1,") && json.contains("\"unknown\":1,") && json.contains("\"line\":503,"), "{}", json);

    // The same rule in a form that nadb runs.
    let runs = trigger.replace("SET @worth = NEW.qty * NEW.price; SET NEW.total = @worth;", "SET NEW.total = NEW.qty * NEW.price;");
    let (code, said) = check(&dir, &[("a.sql", &runs)], &["a.sql", "--queries", "q.log"]);
    assert!(code == 3 && said.contains("Nothing that was given is refused") && said.contains("1 CREATE TRIGGER") && !said.contains("It runs without"), "{}", said);

    // ... and as a generated column.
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
    let two = "CREATE DATABASE east; CREATE DATABASE west;\nCREATE TABLE east.o (id INT PRIMARY KEY, n INT); CREATE TABLE west.o (id INT PRIMARY KEY, n INT);\nUSE east;\nDELIMITER $$\nCREATE TRIGGER up BEFORE UPDATE ON o FOR EACH ROW BEGIN SET @n = 1; SET NEW.n = @n; END$$\nDELIMITER ;\n";
    let asks = "INSERT INTO west.o VALUES (1,1) ON DUPLICATE KEY UPDATE n=2;\nINSERT INTO east.o VALUES (1,1) ON DUPLICATE KEY UPDATE n=2;\nINSERT INTO east.o VALUES (2,1);\n";
    let (code, said) = check(&dir, &[("two.sql", two), ("asks.sql", asks)], &["two.sql", "--queries", "asks.sql"]);
    assert!(code == 1 && said.contains("Runs, but not as in MySQL (1)") && said.contains("asks.sql:2  INSERT") && said.contains("2 INSERT"), "{}", said);

    // A time limit in the file does not end what comes after it.
    let limit = "SET SESSION max_execution_time = 1;\nSELECT COUNT(*) FROM t WHERE SLEEP(0.05) = 0;\n";
    let (code, said) = check(&dir, &[("t.sql", t), ("limit.sql", limit)], &["t.sql", "--queries", "limit.sql"]);
    assert!(code == 0 && !said.contains("limit.sql:"), "{}", said);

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

/// `--beside`: with a nadb in MySQL's place there is no difference, whatever
/// is run; one that has a table is not touched.
#[test]
fn beside_another_server() {
    let dir = std::env::temp_dir().join(format!("nadb-check-beside-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ports = common::ports(3);
    let mut node = Command::new(env!("CARGO_BIN_EXE_nadb"))
        .args(["serve", "--new-cluster", "--id", "0", "--cluster", &format!("0=D@127.0.0.1:{}:{}", ports[0], ports[1]), "--mysql", &format!("127.0.0.1:{}", ports[2]), "--dir"])
        .arg(dir.join("data"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let files = [
        ("a.sql", "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, n VARCHAR(9) UNIQUE, at DATETIME DEFAULT CURRENT_TIMESTAMP, f DOUBLE);\nINSERT INTO t (n, f) VALUES ('a', 0.1), ('b', 0.2);\nCREATE VIEW v AS SELECT n FROM t;\n"),
        ("q.sql", "SELECT *, NOW() FROM t;\nINSERT INTO t (n) VALUES ('A');\nINSERT INTO t (n) VALUES ('c');\nBEGIN;\nUPDATE t SET f = f * 3;\nROLLBACK;\nDELETE FROM t WHERE n = 'b';\nSELECT * FROM v ORDER BY n;\nSELECT UUID();\nSELECT nope FROM t;\n"),
    ];
    let to = format!("mysql://root@127.0.0.1:{}", ports[2]);
    let run = || check(&dir, &files, &["a.sql", "--queries", "q.sql", "--beside", &to, "--report", "r.json"]);
    let mut got = run();
    for _ in 0..100 {
        if got.0 != 2 {
            break;
        }
        assert!(node.try_wait().unwrap().is_none(), "the node on {:?} is not running", ports);
        std::thread::sleep(std::time::Duration::from_millis(100));
        got = run();
    }
    let again = run(); // what it made there is gone
    let (_, own) = check(&dir, &[("keep.sql", "CREATE TABLE k (id INT PRIMARY KEY);")], &["keep.sql"]);
    // Now it has a table of somebody's.
    let text = |s: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_nadb")).args(["sql", "--cluster", &format!("0=D@127.0.0.1:{}:{}", ports[0], ports[1]), s]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    text("CREATE TABLE theirs.t (id INT PRIMARY KEY)");
    let full = run();
    let kept = text("SHOW CREATE TABLE theirs.t");
    let _ = node.kill();
    let _ = node.wait();
    let json = std::fs::read_to_string(dir.join("r.json")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!((got.0, again.0), (0, 0), "{}\nand again:\n{}", got.1, again.1);
    assert!(got.1.contains("6 answers compared"), "{}", got.1);
    assert!(got.1.contains("2 statements refused by both") && got.1.contains("1 table compared whole, 2 rows") && got.1.contains("No difference"), "{}", got.1);
    assert!(json.contains("\"beside\":{") && !own.contains("Beside"));
    assert!(full.0 == 2 && full.1.contains("not empty") && kept.contains("CREATE TABLE"), "{} {}", full.1, kept);
}
