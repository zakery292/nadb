//! A short read does not wait for a thread behind long ones, whatever it
//! reads: it is tried beside them (quick.rs).

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_short_read_is_answered_while_long_ones_have_all_threads() {
    let dir = std::env::temp_dir().join(format!("nadb-quick-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = common::ports(2);
    let spec = format!("0=D@127.0.0.1:{}:{}", p[0], p[1]);
    let nadb = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nadb"));
        c.env("NADB_CLUSTER", &spec).env_remove("NADB_TLS").env_remove("NADB_KEY_FILE");
        c
    };
    let mut node = nadb().args(["serve", "--new-cluster", "--id", "0", "--dir"]).arg(dir.join("0")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let sql = |s: &str| {
        let o = nadb().args(["sql", s]).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let until = Instant::now() + Duration::from_secs(30);
    while !sql("CREATE TABLE t (id INT PRIMARY KEY, n INT, v LONGBLOB)").0 {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(100));
    }
    let rows = |from: i32, to: i32| format!("INSERT INTO t VALUES {}", (from..to).map(|i| format!("({i}, {}, 'x')", i % 7)).collect::<Vec<_>>().join(","));
    for s in [&rows(0, 3000), "CREATE TABLE few (id INT PRIMARY KEY, n INT)", "INSERT INTO few VALUES (1, 5), (2, 6), (3, 7)", "CREATE TABLE big (id INT PRIMARY KEY, v LONGBLOB)", "INSERT INTO big VALUES (1, REPEAT('x', 6000000))"] {
        let r = sql(s);
        assert!(r.0, "{}", r.1);
    }
    std::thread::scope(|s| {
        let began = Instant::now();
        let long: Vec<_> = (0..16).map(|_| s.spawn(|| sql("SELECT SLEEP(8)"))).collect();
        std::thread::sleep(Duration::from_secs(2));
        // Short: at once.
        for (q, has) in [
            ("SELECT SUM(n) AS s FROM few WHERE n + 0 > 5", "13"),
            ("SELECT id FROM t WHERE n + 0 = 3 LIMIT 1", "3"),
            ("SELECT id / 4 AS q FROM t WHERE n + 0 = 3 LIMIT 1", "0.75"),
            ("SELECT a.n + b.n AS s FROM few a JOIN few b ON b.id = a.id + 1 WHERE a.n < 6", "11"),
        ] {
            let r = sql(q);
            assert!(r.0 && r.1.contains(has), "{q}: {}", r.1);
        }
        assert!(began.elapsed() < Duration::from_secs(7), "they waited: {:?}", began.elapsed());
        // Too many rows, too many bytes, not to be run twice, wrong: in its
        // turn, and the answer is the usual one.
        let others: Vec<_> = [
            ("SELECT COUNT(*) AS c, SUM(n) AS s FROM t WHERE n + 0 < 9", "8994"),
            ("SELECT LENGTH(v) AS l FROM big WHERE id + 0 = 1", "6000000"),
            ("SELECT SLEEP(0) AS z, MAX(n) AS m FROM few", "7"),
            ("SELECT nothing FROM few", "nothing"),
        ]
        .map(|(q, has)| s.spawn(move || (q, has, sql(q), began.elapsed())))
        .into_iter()
        .collect();
        for t in others {
            let (q, has, r, at) = t.join().unwrap();
            assert!(r.1.contains(has), "{q}: {}", r.1);
            assert!(at > Duration::from_secs(7) || !r.0, "{q} was answered after {at:?}");
        }
        long.into_iter().for_each(|t| assert!(t.join().unwrap().0));
    });
    let _ = node.kill();
    let _ = node.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
