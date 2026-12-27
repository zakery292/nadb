//! Joins on several threads and the result pool, which is one for the whole
//! process: tested in a process of their own. Keep this file to one test.

use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{Catalog, ParWork, Reader};
use nadb_sql::eval::Ctx;
use nadb_sql::exec::{execute, Session};
use nadb_sql::query::{select, set_result_limit};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Reads long ranges on three threads.
#[derive(Default)]
struct Mem(BTreeMap<Vec<u8>, Vec<u8>>);

impl Reader for Mem {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.0.get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.0.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
    fn parallel(&self, s: &[u8], e: &[u8], work: &ParWork) -> bool {
        let rows: Vec<_> = self.0.range(s.to_vec()..e.to_vec()).collect();
        if rows.len() < 500 {
            return false;
        }
        let next = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..3 {
                sc.spawn(|| {
                    work(&mut |f| loop {
                        let i = next.fetch_add(100, Ordering::SeqCst);
                        if i >= rows.len() {
                            return;
                        }
                        if !rows[i..].iter().take(100).enumerate().all(|(j, (k, v))| f((i + j) as u64, k, v)) {
                            return;
                        }
                    })
                });
            }
        });
        true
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

fn read(db: &Mem, sql: &str) -> Result<Vec<String>, String> {
    let Stmt::Select(sel) = nadb_sql::parse_script(sql).unwrap().remove(0).stmt else { panic!("{}", sql) };
    select(&sel, &Catalog::load(db).unwrap(), db, &mut Ctx::default(), &session()).map(|r| r.rows.iter().map(|r| format!("{:?}", r)).collect())
}

/// With little memory a join is refused or done another way: never a wrong
/// answer, and what it held is given back.
#[test]
fn a_join_with_little_memory_is_refused_or_right() {
    let mut db = Mem::default();
    run(&mut db, "CREATE TABLE p (id INT PRIMARY KEY, g INT, name VARCHAR(100))");
    run(&mut db, "CREATE TABLE c (id INT PRIMARY KEY, p INT, n INT, v VARCHAR(100), KEY (p))");
    let list = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>().join(",");
    run(&mut db, &format!("INSERT INTO p VALUES {}", list(300, &|i| format!("({}, {}, REPEAT('{}', 90))", i, i % 7, i % 10))));
    run(&mut db, &format!("INSERT INTO c VALUES {}", list(9000, &|i| format!("({}, {}, {}, REPEAT('{}', 90))", i, if i % 11 == 0 { "NULL".into() } else { (i * 7 % 310).to_string() }, i % 100, i % 10))));
    let all = [
        "SELECT p.g, COUNT(*), SUM(c.n) FROM p JOIN c ON c.p = p.id GROUP BY p.g ORDER BY p.g",
        "SELECT p.id, COUNT(c.id), MAX(c.v) FROM p LEFT JOIN c ON c.p = p.id AND c.n > 50 GROUP BY p.id ORDER BY p.id",
        "SELECT c.id, c.v, p.name FROM c LEFT JOIN p ON c.p = p.id ORDER BY c.id",
        "SELECT c.id, c.v, p.name FROM p JOIN c ON c.p = p.id ORDER BY c.n, c.id LIMIT 50",
        "SELECT COUNT(*), MIN(p.name) FROM c JOIN p ON c.n = p.g",
    ];
    set_result_limit(256 << 20);
    let right: Vec<_> = all.iter().map(|q| read(&db, q).unwrap()).collect();
    let (mut refused, mut done) = (0, 0);
    for kib in [16, 128, 512, 1024, 4096] {
        set_result_limit(kib << 10);
        for (q, want) in all.iter().zip(&right) {
            // (Again and again: nothing may stay behind.)
            let first = read(&db, q);
            for _ in 0..2 {
                match read(&db, q) {
                    Ok(got) => {
                        assert_eq!(&got, want, "{} in {} KiB", q, kib);
                        done += 1;
                    }
                    Err(e) => {
                        assert!(e.contains("too large"), "{}: {}", q, e);
                        assert!(first.is_err(), "{} in {} KiB went once only", q, kib);
                        refused += 1;
                    }
                }
            }
        }
    }
    assert!(refused > 5 && done > 15, "{} refused, {} done", refused, done);
}
