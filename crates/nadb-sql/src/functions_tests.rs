//! What a stored function does in a statement. All of it was tried on MySQL
//! 9.7.4 first, but where it says so.
use crate::testkit::Db;

fn db(l: &[&str]) -> Db {
    let d = Db::new();
    l.iter().for_each(|s| {
        d.ok(s);
    });
    d
}

/// The error of a query, or of a write.
fn fails(d: &Db, sql: &str) -> String {
    let e = if sql.starts_with("SELECT") { d.q(sql).strip_prefix("ERR ").unwrap_or_else(|| panic!("no error: {sql}")).to_string() } else { d.err(sql) };
    crate::triggers::signalled(&e).map(|s| s.2).unwrap_or(e)
}

fn basics() -> Db {
    db(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, s VARCHAR(20), KEY (a))",
        "INSERT INTO t VALUES (1,10,'x'),(2,20,'y'),(3,NULL,'Z')",
        "CREATE FUNCTION f1(x INT) RETURNS INT DETERMINISTIC RETURN x + 1",
        "CREATE FUNCTION n() RETURNS INT READS SQL DATA BEGIN DECLARE c INT; SELECT COUNT(*) INTO c FROM t; RETURN c; END",
        "CREATE FUNCTION a_of(i INT) RETURNS INT READS SQL DATA RETURN (SELECT a FROM t WHERE id = i)",
        "CREATE FUNCTION up(v VARCHAR(20)) RETURNS VARCHAR(30) NO SQL RETURN CONCAT(UPPER(v), '!')",
    ])
}

/// Everywhere an expression may stand.
#[test]
fn where_it_may_stand() {
    let d = basics();
    for (sql, want) in [
        ("SELECT f1(1), app.f1(2), f1 (3), F1(4), `f1`(5)", "2|3|4|5|6"),
        ("SELECT f1(a) FROM t ORDER BY id", "11, 21, NULL"),
        ("SELECT id FROM t WHERE f1(a) = 21", "2"),
        ("SELECT id FROM t WHERE a = f1(9)", "1"),
        ("SELECT id FROM t ORDER BY f1(a) DESC", "2, 1, 3"),
        ("SELECT f1(SUM(a)), SUM(f1(a)) FROM t", "31|32"),
        ("SELECT f1(a), COUNT(*) FROM t GROUP BY f1(a) ORDER BY 1", "NULL|1, 11|1, 21|1"),
        ("SELECT a, f1(a) FROM t GROUP BY a HAVING f1(a) > 11", "20|21"),
        ("SELECT DISTINCT f1(a) > 0 FROM t ORDER BY 1", "NULL, 1"),
        ("SELECT n(), a_of(2), a_of(9)", "3|20|NULL"),
        ("SELECT up(s) FROM t WHERE up(s) = 'X!'", "X!"),
        ("SELECT t.id, u.id FROM t JOIN t u ON u.id = f1(t.id) ORDER BY 1", "1|2, 2|3"),
        ("SELECT (SELECT MAX(f1(u.a)) FROM t u WHERE u.id <= f1(t.id)) FROM t ORDER BY id", "21, 21, 21"),
        ("SELECT id FROM t WHERE id IN (SELECT f1(id) FROM t) ORDER BY id", "2, 3"),
        ("SELECT CASE WHEN f1(1) = 2 THEN 'two' END, IF(n() > 2, 'many', 'few')", "two|many"),
        ("WITH c AS (SELECT f1(id) v FROM t) SELECT SUM(v) FROM c", "9"),
        ("SELECT f1(1) UNION SELECT f1(2)", "2, 3"),
        ("SELECT f1(f1(f1(0)))", "3"),
        ("SELECT SUM(f1(id)) OVER (ORDER BY id) FROM t", "2, 5, 9"),
        ("SELECT f1(1) + 0.5, f1(2) / 2", "2.5|1.5000"),
    ] {
        assert_eq!(d.q(sql), want, "{sql}");
    }
}

#[test]
fn in_writes() {
    let d = basics();
    d.ok("INSERT INTO t VALUES (f1(3), f1(4), up('q'))");
    assert_eq!(d.q("SELECT * FROM t WHERE id = 4"), "4|5|Q!");
    d.ok("UPDATE t SET a = f1(a), s = up(s) WHERE id = f1(0)");
    assert_eq!(d.q("SELECT a, s FROM t WHERE id = 1"), "11|X!");
    d.ok("INSERT INTO t VALUES (1, 0, '') ON DUPLICATE KEY UPDATE a = f1(a)");
    assert_eq!(d.q("SELECT a FROM t WHERE id = 1"), "12");
    d.ok("DELETE FROM t WHERE f1(id) = 5");
    assert_eq!(d.q("SELECT id FROM t ORDER BY id"), "1, 2, 3");
    d.ok("CREATE TABLE c AS SELECT id, f1(a) v, up(s) w FROM t");
    assert_eq!(d.q("SELECT * FROM c WHERE id = 2"), "2|21|Y!");
    d.ok("INSERT INTO c SELECT id + 10, f1(a), up(s) FROM t");
    assert_eq!(d.q("SELECT COUNT(*), MAX(v) FROM c"), "6|21");
    d.ok("CREATE VIEW v AS SELECT id, f1(a) b FROM t");
    assert_eq!(d.q("SELECT b FROM v WHERE id = 2"), "21");
}

/// It sees the rows that its statement changed before it in MySQL, and here
/// not: such a statement is refused (nadb's own). One row is the same.
#[test]
fn a_write_whose_function_reads_what_it_writes() {
    let d = basics();
    let no = "nadb does not run a write of several rows yet whose function reads the table";
    for sql in ["INSERT INTO t VALUES (7,n(),''),(8,n(),'')", "UPDATE t SET a = n() + a_of(1)", "DELETE FROM t WHERE n() > 1", "UPDATE t SET a = a_of(id) + 1"] {
        assert!(fails(&d, sql).starts_with(no), "{sql}");
        assert_eq!(d.q("SELECT n(), a_of(1)"), "3|10", "{sql} left nothing");
    }
    d.ok("INSERT INTO t VALUES (7,n(),'')");
    d.ok("UPDATE t SET a = n() + a_of(1) WHERE id = 7");
    assert_eq!(d.q("SELECT a FROM t WHERE id = 7"), "14");
    // Another table than the one it reads; and one it finds no row in.
    d.ok("CREATE TABLE o (id INT PRIMARY KEY, x INT)");
    d.ok("INSERT INTO o VALUES (1,n()),(2,n())");
    d.ok("UPDATE o SET x = x + n()");
    assert_eq!(d.q("SELECT x FROM o"), "8, 8");
    d.ok("DELETE FROM t WHERE n() > 100");
}

/// A trigger's body sees the writes before it, its functions too.
#[test]
fn in_a_trigger() {
    let d = basics();
    d.ok("CREATE TABLE l (x INT, y INT)");
    d.ok("CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW INSERT INTO l VALUES (f1(NEW.a), n())");
    d.ok("INSERT INTO t VALUES (4,40,''),(5,50,'')");
    assert_eq!(d.q("SELECT * FROM l"), "41|4, 51|5");
}

#[test]
fn steps_of_a_body() {
    let d = basics();
    for f in [
        "CREATE FUNCTION fac(n INT) RETURNS BIGINT BEGIN DECLARE r BIGINT DEFAULT 1; WHILE n > 1 DO SET r = r * n, n = n - 1; END WHILE; RETURN r; END",
        "CREATE FUNCTION names() RETURNS TEXT BEGIN DECLARE done INT DEFAULT 0; DECLARE v VARCHAR(20); DECLARE r TEXT DEFAULT ''; DECLARE c CURSOR FOR SELECT s FROM t ORDER BY id; DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; OPEN c; l: LOOP FETCH c INTO v; IF done THEN LEAVE l; END IF; SET r = CONCAT(r, v); END LOOP; CLOSE c; RETURN r; END",
        "CREATE FUNCTION grade(n INT) RETURNS CHAR(4) BEGIN CASE WHEN n > 9 THEN RETURN 'high'; WHEN n > 5 THEN RETURN 'mid'; ELSE RETURN 'low'; END CASE; END",
        "CREATE FUNCTION safe(a INT) RETURNS INT BEGIN DECLARE EXIT HANDLER FOR SQLSTATE '45000' RETURN -1; IF a < 0 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'neg'; END IF; RETURN a; END",
        "CREATE FUNCTION nth(k INT) RETURNS INT READS SQL DATA BEGIN DECLARE r INT DEFAULT -5; SELECT id INTO r FROM t ORDER BY id LIMIT k, 1; RETURN r; END",
        "CREATE FUNCTION sig() RETURNS INT BEGIN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'no such thing', MYSQL_ERRNO = 5000; RETURN 1; END",
    ] {
        d.ok(f);
    }
    assert_eq!(d.q("SELECT fac(5), fac(0), names(), grade(10), grade(6), grade(NULL), safe(-3), safe(3), nth(1), nth(70)"), "120|1|xyZ|high|mid|low|-1|3|2|-5");
    let e = d.q("SELECT sig()");
    assert_eq!(crate::triggers::signalled(e.trim_start_matches("ERR ")).map(|s| (s.0.to_string(), s.1, s.2)), Some(("45000".into(), 5000, "no such thing".into())));
}

#[test]
fn types_and_errors() {
    let d = basics();
    for f in [
        "CREATE FUNCTION tiny(x VARCHAR(3)) RETURNS TINYINT RETURN x",
        "CREATE FUNCTION short(x VARCHAR(50)) RETURNS VARCHAR(3) RETURN x",
        "CREATE FUNCTION dd(x DECIMAL(10,2)) RETURNS DECIMAL(10,2) RETURN x * 2",
        "CREATE FUNCTION dt() RETURNS DATETIME RETURN '2026-01-02 03:04:05'",
        "CREATE FUNCTION da() RETURNS DATE RETURN '2026-01-02'",
        "CREATE FUNCTION js() RETURNS JSON RETURN JSON_OBJECT('a', 1)",
        "CREATE FUNCTION bin(x VARCHAR(5) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin) RETURNS VARCHAR(5) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin RETURN x",
        "CREATE FUNCTION norett(x INT) RETURNS INT BEGIN IF x THEN RETURN 1; END IF; END",
        "CREATE FUNCTION nocol() RETURNS INT RETURN nowhere",
    ] {
        d.ok(f);
    }
    assert_eq!(d.q("SELECT tiny('12'), short('abc'), dd(1.5), dt(), da(), js()"), "12|abc|3.00|2026-01-02 03:04:05|2026-01-02|{\"a\": 1}");
    assert_eq!(d.q("SELECT dt() = '2026-1-2 3:4:5', da() + INTERVAL 1 DAY, js()->>'$.a', bin('a') = 'A', short('a') = 'A'"), "1|2026-01-03|1|0|1");
    for (sql, want) in [
        ("SELECT tiny('999')", "Out of range value"),
        ("SELECT tiny('abcd')", "Data too long for column 'x'"),
        ("SELECT short('abcd')", "short"),
        ("SELECT f1('abc')", "Incorrect integer value: 'abc' for column 'x'"),
        ("SELECT norett(0)", "FUNCTION norett ended without RETURN"),
        ("SELECT nocol()", "Unknown column 'nowhere' in 'field list'"),
        ("SELECT f1()", "Incorrect number of arguments for FUNCTION app.f1; expected 1, got 0"),
        ("SELECT nix(1)", "FUNCTION app.nix does not exist"),
        ("SELECT nix(1) FROM t WHERE id = 99", "FUNCTION app.nix does not exist"),
        ("SELECT other.f1(1)", "FUNCTION other.f1 does not exist"),
    ] {
        assert!(fails(&d, sql).contains(want), "{sql}: {}", fails(&d, sql));
    }
    assert_eq!(d.q("SELECT norett(1)"), "1");
}

#[test]
fn functions_that_call_functions() {
    let d = basics();
    d.ok("CREATE FUNCTION rec(x INT) RETURNS INT BEGIN IF x = 0 THEN RETURN 0; END IF; RETURN rec(x - 1); END");
    d.ok("CREATE FUNCTION pa(x INT) RETURNS INT RETURN pb(x)");
    d.ok("CREATE FUNCTION pb(x INT) RETURNS INT RETURN IF(x = 0, 0, pa(x - 1))");
    d.ok("CREATE FUNCTION two(x INT) RETURNS INT RETURN f1(f1(x))");
    assert_eq!(d.q("SELECT two(1), rec(0)"), "3|0");
    for sql in ["SELECT rec(2)", "SELECT pa(3)"] {
        assert!(fails(&d, sql).contains("Recursive stored functions and triggers are not allowed."), "{sql}: {}", fails(&d, sql));
    }
    // Nothing of it is left over.
    assert_eq!(d.q("SELECT two(1)"), "3");
}

/// What a body does is its own: names of the statement around it, its WITH
/// queries and its rows are not seen from inside, nor lost by it.
#[test]
fn nothing_goes_in_or_out_by_the_way() {
    let d = basics();
    d.ok("CREATE FUNCTION w() RETURNS INT READS SQL DATA RETURN (WITH c AS (SELECT a FROM t WHERE id = 1) SELECT a FROM c)");
    assert_eq!(d.q("WITH c AS (SELECT id FROM t) SELECT c.id, w(), (SELECT COUNT(*) FROM c) FROM c ORDER BY 1"), "1|10|3, 2|10|3, 3|10|3");
    d.ok("CREATE FUNCTION peek() RETURNS INT READS SQL DATA RETURN (SELECT a FROM t u WHERE u.id = outside.id)");
    assert!(fails(&d, "SELECT peek() FROM t outside").contains("Unknown column 'outside.id'"));
    // A table of the statement's own name is another than the function's.
    assert_eq!(d.q("WITH t AS (SELECT 5 id) SELECT id, n() FROM t"), "5|3");
}

/// One that does not say DETERMINISTIC is asked for each row; the other once,
/// if nothing of the row goes in.
#[test]
fn for_each_row_or_once() {
    let d = basics();
    d.ok("CREATE FUNCTION r() RETURNS DOUBLE RETURN RAND()");
    assert_eq!(d.q("SELECT COUNT(DISTINCT r()) FROM t"), "3");
    assert_eq!(d.q("SELECT COUNT(DISTINCT (SELECT r())) FROM t"), "3");
    d.ok("CREATE FUNCTION rd() RETURNS DOUBLE DETERMINISTIC RETURN RAND()");
    assert_eq!(d.q("SELECT COUNT(DISTINCT rd()) FROM t"), "1");
}

#[test]
fn what_is_refused() {
    let d = basics();
    for (sql, want) in [
        ("CREATE FUNCTION x1() RETURNS INT SET @a = 1", "No RETURN found in FUNCTION"),
        ("CREATE FUNCTION x() RETURNS INT BEGIN SELECT 1; RETURN 1; END", "Not allowed to return a result set from a function"),
        ("CREATE FUNCTION x() RETURNS INT BEGIN COMMIT; RETURN 1; END", "Explicit or implicit commit is not allowed in stored function or trigger."),
        ("CREATE FUNCTION f1(x INT) RETURNS INT RETURN 1", "FUNCTION f1 already exists"),
        ("DROP FUNCTION nix", "FUNCTION app.nix does not exist"),
        ("CREATE TABLE g (a INT, b INT AS (f1(a)))", "Expression of generated column 'b' contains a disallowed function: `f1`."),
        ("CREATE TABLE g (a INT DEFAULT (f1(1)))", "Default value expression of column 'a' contains a disallowed function: `f1`."),
        ("CREATE TABLE g (a INT, CONSTRAINT k CHECK (f1(a) > 1))", "An expression of a check constraint 'k' contains disallowed function: `f1`."),
        // (nadb's own from here.)
        ("CREATE FUNCTION x() RETURNS INT BEGIN INSERT INTO t VALUES (1,1,''); RETURN 1; END", "nadb does not run INSERT (a function may read tables, not write to them) in a function yet"),
        ("CREATE FUNCTION x() RETURNS INT BEGIN CALL p(); RETURN 1; END", "nadb does not run CALL in a function yet"),
        ("CREATE FUNCTION x() RETURNS INT RETURN @a", "nadb does not run the user variable @a in a function yet"),
        ("CREATE FUNCTION x() RETURNS INT RETURN @@sql_mode", "in a function yet"),
        ("CREATE FUNCTION x() RETURNS INT RETURN SLEEP(1)", "nadb does not run SLEEP() in a function yet"),
        ("CREATE FUNCTION x() RETURNS ENUM('a') RETURN 'a'", "nadb does not run RETURNS of an ENUM or a SET in a function yet"),
    ] {
        let e = match crate::parse_script(sql) {
            Err(e) => e.to_string(),
            Ok(_) => fails(&d, sql),
        };
        assert!(e.contains(want), "{sql}: {e}");
    }
    for sql in ["SELECT f1(DISTINCT 1)", "SELECT f1(*)", "CREATE FUNCTION x(OUT a INT) RETURNS INT RETURN 1", "CREATE FUNCTION x() RETURN 1"] {
        assert!(crate::parse_script(sql).is_err() || !fails(&d, sql).is_empty(), "{sql}");
    }
}

#[test]
fn kept_shown_and_dropped() {
    let d = db(&[
        "CREATE FUNCTION pf(a INT, b VARCHAR(10), c DECIMAL(8,2)) RETURNS varchar(20) CHARSET latin1 DETERMINISTIC NO SQL COMMENT 'it''s' BEGIN RETURN b; END",
        "CREATE FUNCTION pfi() RETURNS int unsigned SQL SECURITY INVOKER READS SQL DATA RETURN 1",
        "CREATE PROCEDURE pf() SELECT 1",
    ]);
    let show = |sql: &str| match Db::stmt(sql) {
        crate::ast::Stmt::Show(s) => crate::query::show_with_context(&s, &d.cat(), &d, &d.s, &mut crate::eval::Ctx::new(0, 1)).unwrap().rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    assert!(show("SHOW CREATE FUNCTION pf")[0].contains("CREATE DEFINER=`root`@`%` FUNCTION `pf`(a INT, b VARCHAR(10), c DECIMAL(8,2)) RETURNS varchar(20) CHARSET latin1\n    NO SQL\n    DETERMINISTIC\n    COMMENT 'it''s'\nBEGIN RETURN b; END"), "{:?}", show("SHOW CREATE FUNCTION pf"));
    assert!(show("SHOW CREATE FUNCTION pfi")[0].contains("FUNCTION `pfi`() RETURNS int unsigned\n    READS SQL DATA\n    SQL SECURITY INVOKER\nRETURN 1"));
    assert_eq!(show("SHOW FUNCTION STATUS LIKE 'pf%'").len(), 2);
    assert_eq!(show("SHOW PROCEDURE STATUS LIKE 'pf%'").len(), 1);
    assert_eq!(d.q("SELECT ROUTINE_NAME, ROUTINE_TYPE, DATA_TYPE, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, DTD_IDENTIFIER, IS_DETERMINISTIC, SQL_DATA_ACCESS, SECURITY_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_TYPE = 'FUNCTION' ORDER BY 1"), "pf|FUNCTION|varchar|20|NULL|varchar(20)|YES|NO SQL|DEFINER, pfi|FUNCTION|int|NULL|10|int unsigned|NO|READS SQL DATA|INVOKER");
    assert_eq!(d.q("SELECT ORDINAL_POSITION, PARAMETER_MODE, PARAMETER_NAME, DATA_TYPE, DTD_IDENTIFIER FROM information_schema.PARAMETERS WHERE SPECIFIC_NAME = 'pf' ORDER BY 1"), "0|NULL|NULL|varchar|varchar(20), 1|IN|a|int|int, 2|IN|b|varchar|varchar(10), 3|IN|c|decimal|decimal(8,2)");
    assert_eq!(d.q("SELECT pf(1, 'abc', 2)"), "abc");
    d.ok("DROP FUNCTION pf");
    assert_eq!((show("SHOW FUNCTION STATUS").len(), show("SHOW PROCEDURE STATUS").len()), (1, 1));
    d.ok("DROP FUNCTION IF EXISTS pf");
    d.ok("CREATE FUNCTION IF NOT EXISTS pfi() RETURNS INT RETURN 2");
    assert_eq!(d.q("SELECT pfi()"), "1");
}


/// Whole numbers of a body are worked out without a SELECT: the values have
/// to be those of one, at the edges too.
#[test]
fn whole_numbers_of_a_body() {
    let d = db(&[
        "CREATE FUNCTION up_to(k INT) RETURNS BIGINT DETERMINISTIC BEGIN DECLARE i INT DEFAULT 0; DECLARE r BIGINT DEFAULT 0; WHILE i < k AND NOT (i = 1000 OR r < 0) DO SET i = i + 1, r = r + i * 2; END WHILE; RETURN r; END",
        "CREATE FUNCTION big(a BIGINT, b BIGINT) RETURNS BIGINT DETERMINISTIC RETURN a + b",
        "CREATE FUNCTION small(a BIGINT) RETURNS INT DETERMINISTIC RETURN a * 2",
        "CREATE FUNCTION rest(a INT, b INT) RETURNS INT DETERMINISTIC RETURN a % b",
        "CREATE FUNCTION less(a INT, b INT) RETURNS VARCHAR(9) DETERMINISTIC BEGIN IF a < b THEN RETURN 'yes'; ELSEIF a >= b THEN RETURN 'no'; END IF; RETURN 'who knows'; END",
        "CREATE FUNCTION minus(a INT UNSIGNED, b INT UNSIGNED) RETURNS INT DETERMINISTIC RETURN a - b",
        "CREATE FUNCTION half(a INT) RETURNS INT DETERMINISTIC RETURN a / 2",
        "CREATE FUNCTION text_(a INT) RETURNS VARCHAR(9) DETERMINISTIC RETURN a + 1",
    ]);
    for (sql, want) in [
        ("SELECT up_to(0), up_to(3), up_to(2000)", "0|12|1001000"),
        ("SELECT big(9223372036854775806, 1)", "9223372036854775807"),
        ("SELECT rest(7, 3), rest(-7, 3), rest(7, -3), rest(NULL, 1)", "1|-1|1|NULL"),
        ("SELECT less(1, 2), less(2, 2), less(NULL, 2)", "yes|no|who knows"),
        ("SELECT half(5), text_(4), small(-5)", "3|5|-10"),
    ] {
        assert_eq!(d.q(sql), want, "{sql}");
    }
    assert_eq!(fails(&d, "SELECT big(9223372036854775807, 1)"), "BIGINT value is out of range in '(9223372036854775807 + 1)'");
    assert_eq!(fails(&d, "SELECT small(1073741824)"), "Out of range value for column 'small' at row 1");
    assert!(fails(&d, "SELECT minus(1, 2)").starts_with("BIGINT UNSIGNED value is out of range"));
}
