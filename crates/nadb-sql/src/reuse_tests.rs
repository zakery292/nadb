//! A read of many rows makes one row and reads each into it: nothing of the
//! row before may be left in the next.

use crate::testkit::Db;
use crate::value::ROWS_MADE;

const N: usize = 400;

/// Rows with values and rows of NULLs in turn; `late` was added when half of
/// them were there, so the stored rows of those end before it.
fn db() -> Db {
    let db = Db::new();
    db.ok("CREATE TABLE w (id INT PRIMARY KEY, g INT, a INT, s VARCHAR(20), d DATETIME, KEY ka (a), KEY kg (g, a))");
    let row = |i: usize, more: &str| if i % 3 == 0 { format!("({i}, {}, NULL, NULL, NULL{})", i % 5, if more.is_empty() { "" } else { ", NULL" }) } else { format!("({i}, {}, {}, 'text {i}', '2026-01-{:02} 00:00:00'{more})", i % 5, i % 50, 1 + i % 28) };
    let fill = |from: usize, to: usize, more: &str| db.ok(&format!("INSERT INTO w VALUES {}", (from..to).map(|i| row(i, more)).collect::<Vec<_>>().join(", ")));
    fill(0, N / 2, "");
    db.ok("ALTER TABLE w ADD COLUMN late VARCHAR(9) DEFAULT NULL");
    fill(N / 2, N, ", 'late'");
    db.ok("CREATE TABLE few (k INT PRIMARY KEY, a INT)");
    db.ok("INSERT INTO few VALUES (1, 7), (2, 8), (3, 9)");
    db
}

#[test]
fn nothing_of_the_row_before_is_left() {
    let db = db();
    // Each row read alone, by its key.
    let alone: Vec<String> = (0..N).map(|i| db.q(&format!("SELECT CONCAT_WS('|', id, g, IFNULL(a, '-'), IFNULL(s, '-'), IFNULL(d, '-'), IFNULL(late, '-')) FROM w WHERE id = {i}"))).collect();
    let all = "CONCAT_WS('|', w.id, w.g, IFNULL(w.a, '-'), IFNULL(w.s, '-'), IFNULL(w.d, '-'), IFNULL(w.late, '-'))";
    let field = |i: usize, n: usize| alone[i].split('|').nth(n).unwrap().to_string();
    let a = |i: usize| field(i, 2).parse::<usize>().ok();
    let some = |f: &dyn Fn(usize) -> bool| (0..N).filter(|i| f(*i)).map(|i| alone[i].clone()).collect::<Vec<_>>();
    let sorted = |mut v: Vec<String>| { v.sort(); v };
    // (What it reads, the rows it must give, how many rows it may make.)
    let queries: Vec<(String, Vec<String>)> = vec![
        (format!("SELECT {all} FROM w"), some(&|_| true)),
        (format!("SELECT {all} FROM w WHERE id + 0 >= 7"), some(&|i| i >= 7)),
        (format!("SELECT {all} FROM w WHERE CHAR_LENGTH(s) > 6"), some(&|i| i % 3 != 0 && i >= 10)),
        (format!("SELECT {all} FROM w WHERE late IS NULL AND id * 2 > 20"), some(&|i| i > 10 && (i < N / 2 || i % 3 == 0))),
        (format!("SELECT {all} FROM w WHERE a BETWEEN 3 AND 30"), some(&|i| a(i).is_some_and(|a| (3..=30).contains(&a)))),
        (format!("SELECT {all} FROM w WHERE a = 3 OR id < 40"), some(&|i| a(i) == Some(3) || i < 40)),
        (format!("SELECT {all} FROM w ORDER BY id LIMIT 300"), some(&|i| i < 300)),
        (format!("SELECT {all} FROM w WHERE s LIKE '%5' OR s IS NULL ORDER BY id DESC LIMIT 1000"), some(&|i| i % 3 == 0 || i % 10 == 5)),
        (format!("SELECT {all} FROM few JOIN w ON w.id = few.k * 3"), some(&|i| [3, 6, 9].contains(&i))),
        (format!("SELECT {all} FROM w JOIN few ON w.a = few.a"), some(&|i| a(i).is_some_and(|a| (7..=9).contains(&a)))),
        (format!("SELECT {all} FROM w JOIN w x ON x.id = w.id WHERE x.g + 0 = 2"), some(&|i| i % 5 == 2)),
    ];
    for (n, (sql, want)) in queries.into_iter().enumerate() {
        let before = ROWS_MADE.get();
        let got: Vec<String> = db.q(&sql).split(", ").filter(|s| !s.is_empty()).map(str::to_string).collect();
        let made = ROWS_MADE.get() - before;
        assert_eq!(sorted(got), sorted(want), "{sql}");
        // (The last holds the rows of one table: those are its own.)
        assert!(made < if n == 10 { N + 40 } else { 40 }, "{made} rows made: {sql}");
    }
    // Groups: a walk of the index, and all rows.
    for sql in ["SELECT CONCAT(g, ':', MAX(a), ':', MIN(a)) FROM w GROUP BY g", "SELECT CONCAT(g, ':', MAX(a), ':', MIN(a)) FROM w WHERE id >= 0 AND CHAR_LENGTH(CONCAT(id, '')) > 0 GROUP BY g"] {
        let want: Vec<String> = (0..5).map(|g| { let of: Vec<usize> = (0..N).filter(|i| i % 5 == g).filter_map(a).collect(); format!("{g}:{}:{}", of.iter().max().unwrap(), of.iter().min().unwrap()) }).collect();
        let before = ROWS_MADE.get();
        assert_eq!(sorted(db.q(sql).split(", ").map(str::to_string).collect()), want, "{sql}");
        assert!(ROWS_MADE.get() - before < 40, "{} rows made: {sql}", ROWS_MADE.get() - before);
    }
    // Rows that a write keeps are its own.
    db.ok("UPDATE w SET s = CONCAT(IFNULL(s, 'none'), '!') WHERE id % 2 = 0");
    for i in 0..N {
        let was = field(i, 3);
        let want = if i % 2 == 1 { was } else if was == "-" { "none!".into() } else { format!("{was}!") };
        assert_eq!(db.q(&format!("SELECT IFNULL(s, '-') FROM w WHERE id = {i}")), want);
    }
}
