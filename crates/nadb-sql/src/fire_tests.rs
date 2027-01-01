//! What a trigger does when it runs. All of it was tried on MySQL 9.7.4
//! first, but where it says so.
use super::{ASKED, HELD, USED};
use crate::catalog::Reader;
use crate::testkit::Db;

fn db(l: &[&str]) -> Db {
    let d = Db::new();
    l.iter().for_each(|s| {
        d.ok(s);
    });
    d
}

/// A child marks its parent: what the reference application does.
#[test]
fn a_child_marks_its_parent() {
    let d = db(&[
        "CREATE TABLE p (id INT PRIMARY KEY, n INT NOT NULL DEFAULT 0, tag CHAR(36), at DATETIME(6))",
        "CREATE TABLE c (id INT PRIMARY KEY, p INT, v VARCHAR(20), w DATETIME, FOREIGN KEY (p) REFERENCES p (id) ON DELETE CASCADE)",
        "INSERT INTO p (id) VALUES (1), (2)",
        "CREATE TRIGGER ci AFTER INSERT ON c FOR EACH ROW UPDATE p SET n = n + 1, tag = UUID(), at = NOW(6) WHERE id = NEW.p",
        "CREATE TRIGGER cd AFTER DELETE ON c FOR EACH ROW UPDATE p SET n = n - 1 WHERE id = OLD.p",
        "CREATE TRIGGER cu AFTER UPDATE ON c FOR EACH ROW BEGIN IF NOT (OLD.v <=> NEW.v) OR NOT (OLD.w <=> NEW.w) THEN UPDATE p SET n = n + 100 WHERE id = NEW.p; END IF; END",
    ]);
    assert_eq!(d.ok("INSERT INTO c VALUES (1,1,'a',NULL),(2,1,'b','2026-01-01'),(3,2,NULL,NULL)").affected, 3);
    assert_eq!(d.q("SELECT id, n, LENGTH(tag), at FROM p"), "1|2|36|2026-12-27 00:00:00.000000, 2|1|36|2026-12-27 00:00:00.000000");
    assert_eq!(d.ok("UPDATE c SET v = 'a'").affected, 2);
    assert_eq!(d.q("SELECT id, n FROM p"), "1|102, 2|101");
    // Folded, 'A' is the same as 'a'; NULL to a day is a change.
    d.ok("UPDATE c SET v = 'A', w = '2026-01-01' WHERE p = 1");
    assert_eq!(d.q("SELECT id, n FROM p"), "1|202, 2|101");
    d.ok("DELETE FROM c WHERE id = 1");
    assert_eq!(d.q("SELECT id, n FROM p"), "1|201, 2|101");
    // A cascade sets nothing off.
    d.ok("DELETE FROM p WHERE id = 1");
    assert_eq!(d.q("SELECT id, n FROM p"), "2|101");
    assert_eq!(d.q("SELECT id FROM c"), "3");
    // An index of the parent follows what a body writes.
    d.ok("CREATE INDEX n ON p (n)");
    d.ok("INSERT INTO c VALUES (4,2,'x',NULL)");
    assert_eq!(d.q("SELECT id FROM p WHERE n = 102"), "2");
    assert_eq!(d.q("SELECT id FROM p WHERE n = 101"), "");
}

fn logged(d: &Db) -> String {
    let r = d.q("SELECT w FROM l ORDER BY n");
    d.ok("DELETE FROM l");
    r
}

/// Which run, in what order, and what NEW and OLD are to them.
#[test]
fn each_event_and_what_it_sees() {
    let d = db(&[
        "CREATE TABLE l (n INT AUTO_INCREMENT PRIMARY KEY, w VARCHAR(200))",
        "CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, x INT NOT NULL, y INT NOT NULL DEFAULT 5, g INT AS (x*2), s INT AS (x+1) STORED, u DATETIME DEFAULT '2000-01-01' ON UPDATE CURRENT_TIMESTAMP, k INT UNIQUE)",
        "CREATE TRIGGER a1 BEFORE INSERT ON a FOR EACH ROW BEGIN INSERT INTO l(w) VALUES (CONCAT_WS(',','bi',IFNULL(NEW.id,'N'),IFNULL(NEW.x,'N'),IFNULL(NEW.y,'N'),IFNULL(NEW.g,'N'),IFNULL(NEW.s,'N'))); IF NEW.x IS NULL THEN SET NEW.x = 7; END IF; END",
        "CREATE TRIGGER a2 AFTER INSERT ON a FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT_WS(',','ai',NEW.id,NEW.x,NEW.y,NEW.g,NEW.s))",
        "CREATE TRIGGER a3 BEFORE UPDATE ON a FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT_WS(',','bu',OLD.x,NEW.x,NEW.g,NEW.s,NEW.u=OLD.u))",
        "CREATE TRIGGER a4 AFTER UPDATE ON a FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT_WS(',','au',OLD.x,NEW.x,NEW.g,NEW.s,NEW.u=OLD.u))",
        "CREATE TRIGGER a5 BEFORE DELETE ON a FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT_WS(',','bd',OLD.id,OLD.g))",
        "CREATE TRIGGER a6 AFTER DELETE ON a FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT_WS(',','ad',OLD.id,OLD.g))",
    ]);
    let o = d.ok("INSERT INTO a (x) VALUES (NULL)");
    assert_eq!((o.affected, o.last_insert_id), (1, 1));
    assert_eq!(logged(&d), "bi,0,N,5,N,N, ai,1,7,5,14,8");
    d.ok("INSERT INTO a (y) VALUES (1)");
    assert_eq!(logged(&d), "bi,0,N,1,0,1, ai,2,7,1,14,8");
    d.ok("INSERT INTO a (x) VALUES (NULL),(3)");
    assert_eq!(logged(&d), "bi,0,N,5,N,N, ai,3,7,5,14,8, bi,0,3,5,6,4, ai,4,3,5,6,4");
    assert_eq!(d.err("INSERT INTO a (x,y) VALUES (1,NULL)"), "Column 'y' cannot be null");
    assert_eq!(logged(&d), "", "a statement that fails leaves nothing");
    // A row that stays as it is runs them too.
    assert_eq!(d.ok("UPDATE a SET x=7 WHERE id=1").affected, 0);
    assert_eq!(logged(&d), "bu,7,7,14,8,1, au,7,7,14,8,1");
    d.ok("UPDATE a SET x=8 WHERE id=1");
    assert_eq!(logged(&d), "bu,7,8,16,9,0, au,7,8,16,9,0");
    d.ok("INSERT INTO a (x,k) VALUES (1,1)");
    logged(&d);
    assert_eq!(d.ok("INSERT IGNORE INTO a (x,k) VALUES (2,1)").affected, 0);
    assert_eq!(logged(&d), "bi,0,2,5,4,3", "what was written for a row passed over stays");
    assert_eq!(d.ok("INSERT INTO a (x,k) VALUES (4,1) ON DUPLICATE KEY UPDATE x=VALUES(x)+10").affected, 2);
    assert_eq!(logged(&d), "bi,0,4,5,8,5, bu,1,14,28,15,0, au,1,14,28,15,0");
    assert_eq!(d.ok("REPLACE INTO a (x,k) VALUES (5,1)").affected, 2);
    assert_eq!(logged(&d), "bi,0,5,5,10,6, bd,5,28, ad,5,28, ai,8,5,5,10,6");
    assert_eq!(d.err("INSERT INTO a (x,k) VALUES (6,2),(6,1)"), "Duplicate entry '1' for key 'a.k'");
    assert_eq!(logged(&d), "");
    d.ok("TRUNCATE a");
    assert_eq!(logged(&d), "");
}

/// What a BEFORE trigger sets, and what is decided before it.
#[test]
fn a_row_is_mended_before_it_is_written() {
    let d = db(&[
        "CREATE TABLE a (id INT PRIMARY KEY, x INT NOT NULL, c INT, u DATETIME DEFAULT '2000-01-01' ON UPDATE CURRENT_TIMESTAMP, ch INT CHECK (ch < 10))",
        "CREATE TRIGGER a1 BEFORE INSERT ON a FOR EACH ROW BEGIN IF NEW.id=5 THEN SET NEW.x=1, NEW.x=NEW.x+1, NEW.id=50; END IF; END",
        "CREATE TRIGGER a3 BEFORE UPDATE ON a FOR EACH ROW BEGIN IF NEW.c=1 THEN SET NEW.x=NEW.x+1; END IF; IF NEW.c=2 THEN SET NEW.c=OLD.c; END IF; IF NEW.c=3 THEN SET NEW.u=OLD.u; END IF; IF NEW.c=4 THEN SET NEW.ch=20; END IF; END",
    ]);
    assert_eq!(d.err("INSERT INTO a (id) VALUES (1)"), "Field 'x' doesn't have a default value");
    d.ok("INSERT IGNORE INTO a (id) VALUES (2)");
    d.ok("INSERT INTO a (id) VALUES (5)");
    assert_eq!(d.q("SELECT id, x FROM a"), "2|0, 50|2");
    d.ok("INSERT INTO a (id,x,c,ch) VALUES (10,1,1,1),(11,1,0,1)");
    let row = |id: i32| d.q(&format!("SELECT x, c, u > '2001-01-01' FROM a WHERE id = {}", id));
    // Nothing was changed when the triggers began: ON UPDATE is not due.
    assert_eq!((d.ok("UPDATE a SET c=1 WHERE id=10").affected, row(10)), (1, "2|1|0".into()));
    // It was, and stays so when the trigger takes the change back.
    assert_eq!((d.ok("UPDATE a SET c=2 WHERE id=11").affected, row(11)), (1, "1|0|1".into()));
    d.ok("UPDATE a SET c=3 WHERE id=11");
    assert_eq!(row(11), "1|3|1");
    assert_eq!(d.err("UPDATE a SET c=4 WHERE id=11"), "Check constraint 'a_chk_1' is violated.");
    assert_eq!(d.ok("UPDATE IGNORE a SET c=4 WHERE id=11").affected, 0);
    // In the order they were made, each on what the one before left.
    let d = db(&["CREATE TABLE o (id INT PRIMARY KEY, w VARCHAR(5))", "CREATE TRIGGER z1 BEFORE INSERT ON o FOR EACH ROW SET NEW.w=CONCAT(NEW.w,'1')", "CREATE TRIGGER a2 BEFORE INSERT ON o FOR EACH ROW SET NEW.w=CONCAT(NEW.w,'2')", "INSERT INTO o VALUES (1,'x')"]);
    assert_eq!(d.q("SELECT w FROM o"), "x12");
    // IGNORE does not cover what a trigger sets.
    assert_eq!(d.err("INSERT IGNORE INTO o VALUES (2,'xyzab')"), "Data too long for column 'w' at row 1");
}

#[test]
fn variables_and_what_goes_wrong() {
    let d = db(&[
        "CREATE TABLE v (id INT PRIMARY KEY, a INT, b VARCHAR(5), n INT NOT NULL)",
        "CREATE TABLE p (id INT PRIMARY KEY, a INT, b INT)",
        "INSERT INTO p VALUES (1,1,1),(2,2,2)",
        "CREATE TRIGGER v1 AFTER INSERT ON v FOR EACH ROW BEGIN DECLARE a INT DEFAULT 100; UPDATE p SET b = a WHERE id = NEW.id; END",
        "CREATE TRIGGER v2 AFTER DELETE ON v FOR EACH ROW BEGIN DECLARE z INT DEFAULT 9; SELECT a INTO z FROM p WHERE id=OLD.id; UPDATE p SET b=z WHERE id=1; END",
        "CREATE TRIGGER v3 AFTER UPDATE ON v FOR EACH ROW BEGIN DECLARE z INT; IF NEW.a=1 THEN SELECT a INTO z FROM p; ELSEIF NEW.a=2 THEN UPDATE v SET a=1; ELSEIF NEW.a=3 THEN UPDATE p SET b='zz' WHERE id=1; ELSEIF NEW.a=5 THEN SELECT a,b INTO z FROM p WHERE id=1; ELSEIF NEW.a=6 THEN UPDATE p SET nope=1; ELSEIF NEW.a=7 THEN SET z='abc'; ELSEIF NEW.a=8 THEN SET z=1/0; ELSEIF NEW.a=9 THEN UPDATE p SET b=99 WHERE id=(SELECT MAX(id) FROM v); END IF; END",
        "INSERT INTO v VALUES (2,2,'b',1),(1,1,'c',1)",
    ]);
    assert_eq!(d.q("SELECT b FROM p"), "100, 100", "a variable goes before a column of its name");
    d.ok("INSERT INTO v VALUES (77,1,'d',1)");
    d.ok("DELETE FROM v WHERE id=77");
    assert_eq!(d.q("SELECT b FROM p"), "9, 100", "no row: the variable stays as it was");
    for (a, want) in [
        (1, "Result consisted of more than one row"),
        (2, "Can't update table 'v' in stored function/trigger because it is already used by statement which invoked this stored function/trigger."),
        (3, "Incorrect integer value: 'zz' for column 'b' at row 1"),
        (5, "The used SELECT statements have a different number of columns"),
        (6, "Unknown column 'nope' in 'field list'"),
        (7, "Incorrect integer value: 'abc' for column 'z' at row 1"),
        (8, "Division by 0"),
    ] {
        assert_eq!(d.err(&format!("UPDATE v SET a={} WHERE id=2", a)), want);
        assert_eq!(d.err(&format!("UPDATE IGNORE v SET a={} WHERE id=2", a)), want, "IGNORE does not cover a body");
    }
    assert_eq!(d.q("SELECT a FROM v WHERE id=2"), "2");
    // It reads its own table, with the rows written so far.
    d.ok("UPDATE v SET a=9 WHERE id=2");
    assert_eq!(d.q("SELECT b FROM p"), "9, 99");
    d.ok("UPDATE v JOIN p ON p.id=v.id SET v.a=30 WHERE v.id=2");
    assert!(d.err("INSERT INTO v SELECT id+50,a,'x',1 FROM p").starts_with("Can't update table 'p' in stored function/trigger"));
    assert!(d.err("INSERT INTO v VALUES (60,(SELECT MAX(a) FROM p),'x',1)").starts_with("Can't update table 'p' in stored function/trigger"));
}

#[test]
fn triggers_that_set_off_others() {
    let t = |n: &str| format!("CREATE TABLE {} (id INT PRIMARY KEY, a INT)", n);
    let mark = |n: &str, on: &str, to: &str| format!("CREATE TRIGGER {} AFTER UPDATE ON {} FOR EACH ROW UPDATE {} SET a=NEW.a", n, on, to);
    let d = db(&[&t("c1"), &t("c2"), &t("c3"), "INSERT INTO c1 VALUES (1,0)", "INSERT INTO c2 VALUES (1,0)", "INSERT INTO c3 VALUES (1,0)", "CREATE VIEW cv AS SELECT * FROM c2", "CREATE VIEW dv AS SELECT * FROM c1", &mark("t1", "c1", "c2"), &mark("t2", "c2", "c3")]);
    let c3 = || d.q("SELECT a FROM c3");
    d.ok("UPDATE c1 SET a=5");
    assert_eq!(c3(), "5");
    d.ok(&mark("t3", "c3", "c1"));
    assert!(d.err("UPDATE c1 SET a=6").starts_with("Can't update table 'c1' in stored function/trigger"));
    assert_eq!(c3(), "5");
    d.ok("DROP TRIGGER t3");
    d.ok("DROP TRIGGER t1");
    d.ok(&mark("t1", "c1", "cv"));
    d.ok("UPDATE c1 SET a=7");
    assert_eq!(c3(), "7", "through a view");
    assert!(d.err("UPDATE c1 SET a=(SELECT MAX(a)+1 FROM cv)").starts_with("Can't update table 'c2' in stored function/trigger"));
    d.ok("UPDATE dv SET a=9");
    assert_eq!(c3(), "9");
    // (nadb's own limit.)
    for i in 0..18 {
        d.ok(&t(&format!("d{}", i)));
        d.ok(&format!("INSERT INTO d{} VALUES (1,0)", i));
    }
    (0..16).for_each(|i| {
        d.ok(&mark(&format!("e{}", i), &format!("d{}", i), &format!("d{}", i + 1)));
    });
    d.ok("UPDATE d0 SET a=3");
    assert_eq!(d.q("SELECT a FROM d16"), "3");
    d.ok(&mark("e16", "d16", "d17"));
    assert_eq!(d.err("UPDATE d0 SET a=4"), "nadb runs triggers that set each other off at most 16 deep");
}

/// The first trap of docs/14: rows without a primary key have ids made of the
/// statement and the row.
#[test]
fn rows_of_a_table_without_a_key() {
    let d = db(&["CREATE TABLE l (w INT)", "CREATE TABLE t (id INT PRIMARY KEY)", "CREATE TRIGGER t1 AFTER INSERT ON t FOR EACH ROW BEGIN INSERT INTO l VALUES (NEW.id), (NEW.id * 10); INSERT INTO l VALUES (NEW.id * 100); END", "INSERT INTO t VALUES (3),(1),(2)"]);
    assert_eq!(d.q("SELECT w FROM l"), "3, 30, 300, 1, 10, 100, 2, 20, 200");
}

/// The second: ids are of each statement alone.
#[test]
fn ids_of_a_body_are_its_own() {
    let mut d = db(&[
        "CREATE TABLE l (n INT AUTO_INCREMENT PRIMARY KEY, w VARCHAR(20)) AUTO_INCREMENT = 500",
        "CREATE TABLE r (id INT)",
        "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a INT)",
        "CREATE TRIGGER t1 AFTER INSERT ON t FOR EACH ROW BEGIN INSERT INTO l(w) VALUES (NEW.id), ('x'); INSERT INTO r VALUES (LAST_INSERT_ID()); END",
    ]);
    d.s.last_insert_id = 77;
    let o = d.ok("INSERT INTO t (a) VALUES (1),(2)");
    assert_eq!((o.affected, o.last_insert_id), (2, 1));
    assert_eq!(d.q("SELECT id FROM t"), "1, 2");
    assert_eq!(d.q("SELECT n, w FROM l"), "500|1, 501|x, 502|2, 503|x");
    assert_eq!(d.q("SELECT id FROM r"), "500, 502");
}

/// In another time zone a body's writes are in UTC once, not twice.
#[test]
fn moments_in_a_time_zone() {
    let mut d = db(&["CREATE TABLE p (id INT PRIMARY KEY, a TIMESTAMP(6) NULL, b DATETIME(6), c TIMESTAMP NULL)", "CREATE TABLE t (id INT PRIMARY KEY, a TIMESTAMP NULL)", "INSERT INTO p (id) VALUES (1)", "CREATE TRIGGER t1 AFTER INSERT ON t FOR EACH ROW UPDATE p SET a = NOW(6), b = NOW(6), c = NEW.a WHERE id = NEW.id"]);
    (d.s.time_zone, d.s.offset) = ("+02:00".into(), 120);
    d.ok("INSERT INTO t VALUES (1,'2026-05-05 10:00:00')");
    assert_eq!(d.q("SELECT a, b, c FROM p"), "2026-12-27 02:00:00.000000|2026-12-27 02:00:00.000000|2026-05-05 10:00:00");
    (d.s.time_zone, d.s.offset) = (String::new(), 0);
    assert_eq!(d.q("SELECT a, b, c FROM p"), "2026-12-27 00:00:00.000000|2026-12-27 02:00:00.000000|2026-05-05 08:00:00");
}

/// A column a body names is renamed: told at the next write.
#[test]
fn a_column_that_is_gone() {
    let d = db(&["CREATE TABLE p (id INT PRIMARY KEY, n INT)", "CREATE TABLE t (id INT PRIMARY KEY, a INT)", "CREATE TRIGGER t1 AFTER INSERT ON t FOR EACH ROW UPDATE p SET n = 1 WHERE id = NEW.a", "INSERT INTO p VALUES (1,0)"]);
    d.ok("ALTER TABLE p RENAME COLUMN n TO m");
    assert_eq!(d.err("INSERT INTO t VALUES (1,1)"), "Unknown column 'n' in 'field list'");
    d.ok("ALTER TABLE p RENAME COLUMN m TO n");
    d.ok("ALTER TABLE t RENAME COLUMN a TO b");
    assert_eq!(d.err("INSERT INTO t VALUES (1,1)"), "Unknown column 'a' in 'NEW'");
}

/// NULL reaches a BEFORE trigger in every mode. If it is still there after it
/// that is an error, with IGNORE too (MySQL: a warning, and the statement ends
/// there without the rows behind it).
#[test]
fn a_null_is_mended_or_an_error() {
    let mut d = db(&["CREATE TABLE a (id INT PRIMARY KEY, n INT NOT NULL, c INT)", "INSERT INTO a VALUES (1,1,0),(2,2,0)",
        "CREATE TRIGGER i BEFORE INSERT ON a FOR EACH ROW SET NEW.n = IF(NEW.c=1, NULL, IF(NEW.c=2, 55, NEW.n))",
        "CREATE TRIGGER u BEFORE UPDATE ON a FOR EACH ROW SET NEW.n = IF(NEW.c=1, NULL, IF(NEW.c=2, 55, NEW.n))"]);
    for lax in [false, true] {
        d.s.lax = lax;
        for sql in ["INSERT INTO a VALUES (3,3,1)", "INSERT IGNORE INTO a VALUES (4,4,1),(5,5,0)", "INSERT IGNORE INTO a VALUES (1,4,0) ON DUPLICATE KEY UPDATE c=1", "UPDATE IGNORE a SET c=1", "UPDATE a SET n=NULL WHERE id=2", "UPDATE IGNORE a SET n=NULL WHERE id=2", "INSERT IGNORE INTO a VALUES (7,NULL,0)", "INSERT INTO a VALUES (7,NULL,0),(8,1,0)", "REPLACE INTO a VALUES (2,4,1)", "UPDATE IGNORE a JOIN a b USING (id) SET a.n=NULL"] {
            assert_eq!(d.err(sql), "Column 'n' cannot be null", "{}", sql);
        }
        assert_eq!(d.q("SELECT * FROM a"), "1|1|0, 2|2|0");
    }
    d.s.lax = false;
    d.ok("UPDATE a SET n=NULL, c=2 WHERE id=2");
    d.ok("INSERT IGNORE INTO a VALUES (3,NULL,2)");
    d.ok("INSERT INTO a VALUES (1,0,0) ON DUPLICATE KEY UPDATE n=NULL, c=2");
    assert_eq!(d.q("SELECT * FROM a"), "1|55|2, 2|55|2, 3|55|2");
}

/// What IGNORE does cover: a duplicate made by a trigger is passed over.
#[test]
fn ignore_passes_a_row_over() {
    let d = db(&["CREATE TABLE a (id INT PRIMARY KEY, k INT UNIQUE)", "CREATE TABLE l (n INT AUTO_INCREMENT PRIMARY KEY, w INT)", "INSERT INTO a VALUES (1,1),(2,2)", "CREATE TRIGGER b BEFORE UPDATE ON a FOR EACH ROW IF NEW.k = 7 AND NEW.id = 2 THEN SET NEW.k = 1; END IF", "CREATE TRIGGER f AFTER UPDATE ON a FOR EACH ROW INSERT INTO l(w) VALUES (NEW.id)"]);
    d.ok("UPDATE IGNORE a SET k = 7 WHERE id = 2");
    assert_eq!((d.q("SELECT * FROM a"), d.q("SELECT w FROM l")), ("1|1, 2|2".into(), "".into()));
    d.ok("UPDATE IGNORE a SET k = 8 WHERE id = 1");
    assert_eq!((d.q("SELECT * FROM a"), d.q("SELECT w FROM l")), ("1|8, 2|2".into(), "1".into()));
}

/// Joined writes, writes through a view and INSERT ... SELECT, each row once.
#[test]
fn every_way_to_write_sets_them_off() {
    let d = db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)", "CREATE TABLE u (id INT PRIMARY KEY, t INT)", "CREATE TABLE l (n INT AUTO_INCREMENT PRIMARY KEY, w VARCHAR(20))",
        "CREATE VIEW v AS SELECT id, a FROM t", "INSERT INTO u VALUES (1,1),(2,1),(3,2)",
        "CREATE TRIGGER i AFTER INSERT ON t FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT('i', NEW.id))",
        "CREATE TRIGGER u AFTER UPDATE ON t FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT('u', OLD.id, '>', NEW.id))",
        "CREATE TRIGGER d AFTER DELETE ON t FOR EACH ROW INSERT INTO l(w) VALUES (CONCAT('d', OLD.id))",
    ]);
    for (sql, want) in [
        ("INSERT INTO t SELECT id, 0 FROM u", "i1, i2, i3"),
        ("INSERT INTO v VALUES (4,0)", "i4"),
        ("INSERT INTO t SET id = 5", "i5"),
        ("UPDATE t JOIN u ON u.t = t.id SET t.a = 5", "u1>1, u2>2"),
        ("UPDATE v SET a = 6 WHERE id = 3", "u3>3"),
        ("UPDATE t SET id = 30 WHERE id = 3", "u3>30"),
        ("REPLACE INTO t VALUES (30, 1), (31, 1)", "d30, i30, i31"),
        ("REPLACE INTO t VALUES (30, 1)", "d30, i30"),
        ("DELETE t FROM t JOIN u ON u.t = t.id", "d1, d2"),
        ("DELETE FROM v WHERE id = 4", "d4"),
        ("DELETE FROM t ORDER BY id DESC LIMIT 1", "d31"),
        ("DELETE FROM t", "d5, d30"),
    ] {
        d.ok(sql);
        assert_eq!(logged(&d), want, "{}", sql);
    }
}

/// A body has the rights of its definer, and only those.
#[test]
fn a_body_has_its_definers_rights() {
    let mut d = db(&["CREATE TABLE t (id INT PRIMARY KEY, a INT)", "CREATE TABLE p (id INT PRIMARY KEY, w VARCHAR(40))", "INSERT INTO p VALUES (1,'')", "CREATE DEFINER = maker@`%` TRIGGER g AFTER INSERT ON t FOR EACH ROW UPDATE p SET w = CONCAT_WS(' ', USER(), CURRENT_USER()) WHERE id = 1"]);
    let grants = |d: &Db, l: &[(&str, &str, &str)]| {
        let cat = d.cat();
        let mut acl = crate::acl::Acl::default();
        acl.limited = true;
        for (who, tbl, privs) in l {
            let a = acl.accounts.entry((who.to_string(), "%".into())).or_default();
            a.exists = true;
            a.grants.push(("app".into(), tbl.to_string(), privs.split(',').map(String::from).collect()));
        }
        crate::catalog::Catalog { acl: std::sync::Arc::new(acl), ..cat }
    };
    (d.s.user, d.s.host, d.s.from) = ("ann".into(), "%".into(), "ann@10.0.0.9".into());
    let run = |cat: &crate::catalog::Catalog| crate::exec::execute(&Db::stmt("INSERT INTO t VALUES (1,1)"), "", cat, &d, &mut crate::eval::Ctx::new(0, 1), &d.s);
    assert_eq!(run(&grants(&d, &[("ann", "*", "INSERT")])).unwrap_err(), "The user specified as a definer ('maker'@'%') does not exist");
    assert_eq!(run(&grants(&d, &[("maker", "p", "SELECT,UPDATE")])).unwrap_err(), "TRIGGER command denied to user 'maker'@'%' for table 't'");
    assert_eq!(run(&grants(&d, &[("maker", "t", "TRIGGER")])).unwrap_err(), "UPDATE command denied to user 'maker'@'%' for table 'p'");
    run(&grants(&d, &[("maker", "t", "TRIGGER"), ("maker", "p", "SELECT,UPDATE")])).unwrap();
}

/// A body that asks who writes is not run without knowing: USER() was root.
#[test]
fn a_body_that_asks_who_writes() {
    let mut d = db(&["CREATE TABLE t (id INT PRIMARY KEY, user_id INT)", "CREATE TABLE l (w VARCHAR(80), c INT)", "CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW INSERT INTO l VALUES (USER(), CONNECTION_ID())"]);
    d.s.untold = true;
    assert_eq!(d.err("INSERT INTO t VALUES (1, 1)"), crate::triggers::UNTOLD);
    assert_eq!(d.q("SELECT id FROM t"), "");
    (d.s.untold, d.s.user, d.s.from, d.s.connection_id) = (false, "ann".into(), "10.0.0.9".into(), 7);
    d.ok("INSERT INTO t VALUES (1, 1)");
    assert_eq!(d.q("SELECT * FROM l"), "ann@10.0.0.9|7");
    // (A column called user_id asks nothing.)
    d.ok("DROP TRIGGER g");
    d.ok("CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW INSERT INTO l VALUES (NEW.user_id, 0)");
    d.s.untold = true;
    d.ok("INSERT INTO t VALUES (2, 1)");
}

/// A column's default and a view that ask who is there: of the connection, and
/// not done at all while that is not said (it was 0 and root@%).
#[test]
fn defaults_and_views_that_ask_who_is_there() {
    let mut d = db(&["CREATE TABLE t (id INT PRIMARY KEY, c INT DEFAULT (CONNECTION_ID()), w VARCHAR(80) DEFAULT (USER()), b VARCHAR(20) DEFAULT (DATABASE()))", "CREATE TABLE l (id INT PRIMARY KEY, c INT)", "CREATE VIEW v AS SELECT id, CONNECTION_ID() AS c FROM l", "INSERT INTO l VALUES (1, 1)"]);
    d.s.untold = true;
    for q in ["INSERT INTO t (id) VALUES (1)", "INSERT INTO t (id) SELECT id FROM l", "INSERT INTO t (id, c) SELECT id, c FROM v", "UPDATE l JOIN v USING (id) SET l.c = 5"] {
        assert!(d.err(q).contains(crate::triggers::UNTOLD), "{}", q);
    }
    d.ok("INSERT INTO t VALUES (9, 1, 'x', 'y')"); // (asks nothing)
    (d.s.untold, d.s.user, d.s.from, d.s.connection_id) = (false, "ann".into(), "10.0.0.9".into(), 7);
    d.ok("INSERT INTO t (id) VALUES (1)");
    d.ok("INSERT INTO t (id, c) SELECT id + 1, c * 10 FROM v");
    d.ok("UPDATE t SET c = DEFAULT, w = DEFAULT WHERE id = 9");
    assert_eq!(d.q("SELECT id, c, w FROM t ORDER BY id"), "1|7|ann@10.0.0.9, 2|70|ann@10.0.0.9, 9|7|ann@10.0.0.9");
    assert_eq!(d.q("SELECT b = DATABASE() FROM t WHERE id = 1"), "1");
    assert_eq!(d.q("SELECT c FROM v"), "7");
    // (MySQL 9.7.4: 1674. Which connection the old rows should name, nobody knows.)
    assert!(d.err("ALTER TABLE l ADD w INT DEFAULT (CONNECTION_ID())").starts_with("Statement is unsafe"));
}

/// A table with a dot in its name, on both sides, and an index hint in a body.
#[test]
fn a_dot_in_a_name_and_a_hint() {
    let d = db(&["CREATE TABLE `k.id` (id INT PRIMARY KEY, p INT)", "CREATE TABLE `dad.id` (id INT PRIMARY KEY, n INT, KEY n (n))", "INSERT INTO `dad.id` VALUES (1, 0)", "CREATE TRIGGER g AFTER INSERT ON `k.id` FOR EACH ROW UPDATE `dad.id` FORCE INDEX (PRIMARY) SET n = n + 1 WHERE id = NEW.p"]);
    d.ok("INSERT INTO `k.id` VALUES (1, 1), (2, 1)");
    assert_eq!(d.q("SELECT n FROM `dad.id`"), "2");
    assert!(d.err("INSERT INTO `k.id` SELECT id + 5, id FROM `dad.id`").starts_with("Can't update table 'dad.id'"));
    assert_eq!(d.q("SELECT COUNT(*) FROM `k.id`"), "2");
    // The trigger's own name too, through a view, and for the statement's own table.
    d.ok("CREATE VIEW `v.id` AS SELECT id FROM `dad.id`");
    assert!(d.err("INSERT INTO `k.id` SELECT id + 5, id FROM `v.id`").starts_with("Can't update table 'dad.id'"));
    d.ok("DROP TRIGGER g");
    d.ok("CREATE TRIGGER `g.id` BEFORE INSERT ON `k.id` FOR EACH ROW SET NEW.p = (SELECT MAX(n) FROM `dad.id`)");
    d.ok("INSERT INTO `k.id` VALUES (3, 0)");
    assert_eq!(d.q("SELECT p FROM `k.id` WHERE id = 3"), "2");
    d.ok("DROP TRIGGER `g.id`");
    d.ok("CREATE TRIGGER g AFTER INSERT ON `k.id` FOR EACH ROW DELETE FROM `k.id` WHERE id = 1");
    assert!(d.err("INSERT INTO `k.id` VALUES (4, 0)").starts_with("Can't update table 'k.id'"));
}

/// A cascade out of a BEFORE UPDATE body may not reach a row that is in hand:
/// it was written back over the cascade, and the key pointed at nothing.
/// Everywhere else it runs.
#[test]
fn a_cascade_does_not_reach_a_row_in_hand() {
    const USED: &str = "Can't update table 'c' in stored function/trigger";
    let made = |action: &str, body: &str| db(&["CREATE TABLE p (id INT PRIMARY KEY)", "CREATE TABLE o (id INT PRIMARY KEY, v INT)", &format!("CREATE TABLE c (id INT PRIMARY KEY, pid INT, v INT, FOREIGN KEY (pid) REFERENCES p (id) {})", action), "INSERT INTO p VALUES (1), (2)", "INSERT INTO o VALUES (1, 5)", "INSERT INTO c VALUES (1, 1, 0), (2, 1, 0)", body]);
    for (action, body, after) in [
        ("ON DELETE SET NULL", "DELETE FROM p WHERE id = OLD.pid", "1|NULL|1, 2|NULL|1"),
        ("ON DELETE CASCADE", "DELETE FROM p WHERE id = OLD.pid", ""),
        ("ON UPDATE CASCADE", "UPDATE p SET id = id + 10 WHERE id = OLD.pid", "1|21|1, 2|21|1"),
    ] {
        let d = made(action, &format!("CREATE TRIGGER g BEFORE UPDATE ON c FOR EACH ROW {}", body));
        for sql in ["UPDATE c SET v = 1", "UPDATE c JOIN o ON o.id = c.id SET c.v = o.v", "INSERT INTO c VALUES (1, 2, 0) ON DUPLICATE KEY UPDATE v = 5"] {
            assert!(d.err(sql).starts_with(USED), "{} {}", action, sql);
        }
        assert_eq!(d.q("SELECT * FROM c"), "1|1|0, 2|1|0");
        // A table between them does not open a way around.
        d.ok("DROP TRIGGER g");
        d.ok("CREATE TRIGGER g BEFORE UPDATE ON c FOR EACH ROW UPDATE o SET v = OLD.pid");
        d.ok(&format!("CREATE TRIGGER h AFTER UPDATE ON o FOR EACH ROW {}", body.replace("OLD.pid", "NEW.v")));
        assert!(d.err("UPDATE c SET v = 1").starts_with(USED));
        assert_eq!(d.q("SELECT * FROM p"), "1, 2");
        let d = made(action, &format!("CREATE TRIGGER g AFTER UPDATE ON c FOR EACH ROW {}", body));
        d.ok("UPDATE c SET v = 1");
        assert_eq!(d.q("SELECT * FROM c"), after, "{}", action);
    }
}

/// A row that an earlier row's cascade changed or took away is seen as it is
/// now, and counted as MySQL counts it.
#[test]
fn rows_after_a_cascade_are_read_as_they_are() {
    let made = |action: &str, on: &str, body: &str| db(&["CREATE TABLE p (id INT PRIMARY KEY)", "CREATE TABLE l (id INT PRIMARY KEY, pid INT)", &format!("CREATE TABLE c (id INT PRIMARY KEY, pid INT, v INT, FOREIGN KEY (pid) REFERENCES p (id) {})", action), "INSERT INTO p VALUES (1), (2)", "INSERT INTO c VALUES (1, 1, 0), (2, 1, 0)", &format!("CREATE TRIGGER g {} ON c FOR EACH ROW BEGIN INSERT INTO l VALUES (OLD.id, OLD.pid); {} WHERE id = OLD.pid; END", on, body)]);
    for on in ["BEFORE DELETE", "AFTER DELETE"] {
        let d = made("ON DELETE SET NULL", on, "DELETE FROM p");
        assert_eq!(d.ok("DELETE FROM c").affected, 2);
        assert_eq!(d.q("SELECT * FROM l"), "1|1, 2|NULL");
        let d = made("ON UPDATE CASCADE", on, "UPDATE p SET id = id + 10");
        d.ok("DELETE FROM c");
        assert_eq!(d.q("SELECT * FROM l"), "1|1, 2|11");
        assert_eq!(d.q("SELECT * FROM p"), "2, 21");
    }
    let d = made("ON DELETE CASCADE", "AFTER UPDATE", "DELETE FROM p");
    let o = d.ok("UPDATE c SET v = 1");
    assert_eq!((o.affected, o.matched), (1, 1));
    let d = made("ON DELETE CASCADE", "BEFORE DELETE", "DELETE FROM p");
    assert_eq!(d.ok("REPLACE INTO c VALUES (1, 2, 5)").affected, 2);
    // The row an upsert will change is in hand from the first trigger on.
    let d = made("ON DELETE CASCADE", "BEFORE DELETE", "DELETE FROM p");
    d.ok("CREATE TRIGGER i BEFORE INSERT ON c FOR EACH ROW DELETE FROM p WHERE id = 1");
    assert!(d.err("INSERT INTO c VALUES (1, 2, 0) ON DUPLICATE KEY UPDATE v = 5").starts_with("Can't update table 'c'"));
}

/// On the loop a statement that reads too much is given up by a panic. The
/// thread goes on, and nothing of the body may be left standing.
#[test]
fn a_body_given_up_leaves_nothing_behind() {
    let mut d = db(&["CREATE TABLE p (id INT PRIMARY KEY, n INT UNIQUE)", "CREATE TABLE c (id INT PRIMARY KEY, pid INT, n INT, FOREIGN KEY (pid) REFERENCES p (id) ON DELETE CASCADE)", "INSERT INTO p VALUES (1, 1)", "INSERT INTO c VALUES (1, 1, 0)",
        "CREATE TABLE w (id INT PRIMARY KEY, u VARCHAR(80))", "CREATE TRIGGER w BEFORE INSERT ON w FOR EACH ROW SET NEW.u = USER()",
        "CREATE TRIGGER c BEFORE UPDATE ON c FOR EACH ROW BEGIN DECLARE u VARCHAR(80); SET u = USER(); SET NEW.n = (SELECT COUNT(*) FROM w); END"]);
    d.s.untold = true;
    let cat = d.cat();
    struct Slow<'a>(&'a dyn Reader);
    impl Reader for Slow<'_> {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            assert!(!ASKED.get(), "too much for the loop");
            self.0.get(k)
        }
        fn scan(&self, a: &[u8], b: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            // (The count of `w`, in the body.)
            assert!(!ASKED.get(), "too much for the loop");
            self.0.scan(a, b, n)
        }
    }
    let sql = "UPDATE c SET n = 5";
    let st = Db::stmt(sql);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::exec::execute(&st, sql, &cat, &Slow(&d), &mut crate::eval::Ctx::new(crate::testkit::NOW, 42), &d.s)));
    assert!(r.is_err(), "it was not given up");
    assert!(!ASKED.get() && HELD.with(|h| h.borrow().is_empty()) && USED.with(|u| u.borrow().is_empty()));
    (d.s.untold, d.s.connection_id) = (false, 7);
    d.ok("INSERT INTO w VALUES (1, '')");
    d.ok("REPLACE INTO p VALUES (2, 1)");
    assert_eq!(d.q("SELECT COUNT(*) FROM c"), "0");
}

/// A NOT NULL column left out or given NULL is NULL to a BEFORE trigger in
/// every mode, and what no trigger set is then as without triggers.
#[test]
fn null_for_a_not_null_column_in_every_mode() {
    let told = |o: &crate::exec::Outcome| o.warned.list.iter().map(|w| w.code).collect::<Vec<_>>();
    for lax in [false, true] {
        let with = |body: &str| {
            let mut d = db(&["CREATE TABLE a (id INT PRIMARY KEY, x INT NOT NULL, s VARCHAR(20))"]);
            for e in ["INSERT", "UPDATE"] {
                d.ok(&format!("CREATE TRIGGER g{} BEFORE {} ON a FOR EACH ROW {}", e, e, body));
            }
            d.s.lax = lax;
            d
        };
        let ig = if lax { "" } else { "IGNORE " };
        let d = with("BEGIN SET NEW.s = IFNULL(NEW.x, 'null'); IF NEW.x IS NULL THEN SET NEW.x = 7; END IF; END");
        for sql in ["INSERT _ INTO a (id) VALUES (1)", "INSERT _ INTO a (id) VALUES (2), (3)", "INSERT _ INTO a (id) SELECT id + 3 FROM a", "INSERT _ INTO a (id, x) VALUES (7, NULL), (8, NULL)"] {
            assert_eq!(told(&d.ok(&sql.replace("_ ", ig))), [0u16; 0], "{}", sql);
        }
        assert_eq!(d.q("SELECT COUNT(*) FROM a WHERE x = 7 AND s = 'null'"), "8");
        let d = with("SET NEW.s = IFNULL(NEW.x, 'null')");
        assert_eq!(told(&d.ok(&format!("INSERT {}INTO a (id) VALUES (1), (2)", ig))), [1364]);
        assert_eq!(told(&d.ok(&format!("INSERT {}INTO a VALUES (3, 1, ''), (4, NULL, ''), (5, 1, '')", ig))), [1048]);
        assert_eq!(d.q("SELECT id, x, s FROM a"), "1|0|null, 2|0|null, 3|1|1, 4|0|null, 5|1|1");
        assert_eq!(told(&d.ok(&format!("UPDATE {}a SET x = NULL WHERE id > 2", ig))), [1048; 3]);
        assert_eq!(told(&d.ok(&format!("INSERT {}INTO a VALUES (1, 3, ''), (2, 3, '') ON DUPLICATE KEY UPDATE x = NULL", ig))), [1048]);
        assert_eq!(d.q("SELECT id, x, s FROM a"), "1|0|null, 2|0|null, 3|0|null, 4|0|null, 5|0|null");
        if lax {
            assert_eq!(d.err("INSERT INTO a VALUES (9, NULL, '')"), "Column 'x' cannot be null");
        }
        // Set by the trigger itself it is an error in every mode.
        let d = with("SET NEW.x = NULL");
        for sql in ["INSERT _ INTO a VALUES (1, 1, ''), (2, 1, '')", "INSERT _ INTO a (id) VALUES (1), (2)"] {
            assert_eq!(d.err(&sql.replace("_ ", ig)), "Column 'x' cannot be null");
        }
    }
}

/// ... and one that asks in a view or in a default is not run either.
#[test]
fn a_body_that_asks_through_a_view() {
    for (ask, sees) in [("CONNECTION_ID()", "7"), ("USER()", "ann@10.0.0.9"), ("LAST_INSERT_ID()", "5"), ("@@autocommit", "0")] {
        let mut d = db(&["CREATE TABLE t (id INT PRIMARY KEY)", "CREATE TABLE l (c VARCHAR(80))", &format!("CREATE VIEW me AS SELECT {} c", ask), "CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW INSERT INTO l SELECT c FROM me"]);
        d.s.untold = true;
        assert_eq!(d.err("INSERT INTO t VALUES (1)"), crate::triggers::UNTOLD, "{}", ask);
        (d.s.untold, d.s.user, d.s.from, d.s.connection_id, d.s.last_insert_id, d.s.manual_commit) = (false, "ann".into(), "10.0.0.9".into(), 7, 5, true);
        d.ok("INSERT INTO t VALUES (1)");
        assert_eq!(d.q("SELECT c FROM l"), sees, "{}", ask);
    }
}

/// SIGNAL undoes the statement, also under IGNORE, and its text is not read as
/// one of nadb's own.
#[test]
fn a_signal_stops_the_statement() {
    let d = db(&["CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(200))", "CREATE TABLE l (id INT)"]);
    d.ok("CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW BEGIN INSERT INTO l VALUES (NEW.id); IF NEW.id > 5 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = NEW.v, MYSQL_ERRNO = 1062; END IF; IF NEW.id = 5 THEN SIGNAL SQLSTATE '01000'; END IF; END");
    for sql in ["INSERT INTO t VALUES (1, 'a'), (6, 'Duplicate entry')", "INSERT IGNORE INTO t VALUES (1, 'a'), (6, 'Duplicate entry')", "REPLACE INTO t VALUES (6, 'Duplicate entry')"] {
        let e = d.err(sql);
        assert!(!e.contains("Duplicate"), "{e}");
        assert_eq!(crate::triggers::signalled(&e), Some(("45000", 1062, "Duplicate entry".into())), "{sql}");
    }
    assert_eq!(d.q("SELECT (SELECT COUNT(*) FROM t), (SELECT COUNT(*) FROM l)"), "0|0");
    d.ok("INSERT INTO t VALUES (5, 'goes on')");
    assert_eq!(d.q("SELECT id FROM t"), "5");
    assert_eq!(crate::triggers::signalled("Duplicate entry"), None);
}
