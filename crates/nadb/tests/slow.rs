//! A slow statement is named in the log of the node that ran it, and none of its values is.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_slow_statement_is_in_the_log_without_its_values() {
    let dir = std::env::temp_dir().join(format!("nadb-slow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = common::ports(3);
    let spec = format!("0=D@127.0.0.1:{}:{}", p[0], p[1]);
    let nadb = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nadb"));
        c.env("NADB_CLUSTER", &spec).env_remove("NADB_TLS").env_remove("NADB_KEY_FILE");
        c
    };
    let log = dir.join("log");
    let mut node = nadb()
        .args(["serve", "--new-cluster", "--id", "0", "--slow-ms", "1", "--http", &format!("127.0.0.1:{}", p[2]), "--dir"])
        .arg(dir.join("0"))
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let sql = |s: &str| nadb().args(["sql", s]).output().unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    while !sql("CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(50))").status.success() {
        assert!(Instant::now() < until, "{}", std::fs::read_to_string(&log).unwrap());
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut said = String::new();
    for s in [
        &format!("INSERT INTO t VALUES {}", (4000..8000).map(|i| format!("({i}, 'SeCrEt')")).collect::<Vec<_>>().join(",")),
        "SELECT COUNT(IF(s='SeCrEt',1,NULL)) AS `SeCrEt@example.com`, MAX(s) AS SeCrEt, SLEEP(0.06) FROM t ORDER BY SeCrEt",
        "SELECT s, 'SeCrEt', 7391 FROM t WHERE id = 7391 AND s = 'SeCrEt' AND SLEEP(0.06) = 0",
        "UPDATE t SET s = 'SeCrEt too' WHERE id <> 7391 AND s = 'SeCrEt'",
    ] {
        let o = sql(s);
        said += &String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "{s}: {said}");
    }
    // (Another thread writes it.)
    let until = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&log).unwrap().contains(": UPDATE") && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = node.kill();
    let _ = node.wait();
    let log = std::fs::read_to_string(&log).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(log.contains(" 1 rows given") && log.contains(": SELECT s, ?, ... FROM t WHERE id = ? AND s = ? AND SLEEP (?) = ?"), "{log}");
    assert!(log.contains(": UPDATE t SET s = ? WHERE id <> ? AND s = ?"), "{log}");
    assert!(log.contains(": INSERT INTO t VALUES (?, ...)"), "{log}");
    assert!(!log.contains("SeCrEt") && !log.contains("7391"), "{log}");
}
