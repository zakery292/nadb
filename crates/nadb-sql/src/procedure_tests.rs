use super::*;

fn body(b: &str) -> Step {
    read(&format!("CREATE PROCEDURE p(k INT, OUT r INT) {}", b), "d").unwrap_or_else(|e| panic!("{}: {}", b, e)).body
}

fn refused(b: &str) -> String {
    match read(&format!("CREATE PROCEDURE p(k INT) {}", b), "d") {
        Ok(c) => panic!("taken: {}: {:?}", b, c.body),
        Err(e) => e.to_string(),
    }
}

fn sent(b: &str) -> String {
    match body(b) {
        Step::Run { sql, .. } => sql,
        s => panic!("{}: {:?}", b, s),
    }
}

/// A variable stands where a column could, and nowhere else.
#[test]
fn variables_are_found_by_what_the_statement_says() {
    for (b, want) in [
        ("SELECT k, t.k, `k`, k + 1, 'k', f.k FROM t, f", "SELECT @nadb.var.1.k, t.k, @nadb.var.1.k, @nadb.var.1.k + 1, 'k', f.k FROM t, f"),
        ("SELECT a AS k FROM k k WHERE K = 1", "SELECT a AS k FROM k k WHERE @nadb.var.1.K = 1"),
        ("INSERT INTO t (k, a) VALUES (k, 2) ON DUPLICATE KEY UPDATE k = VALUES(k) + k", "INSERT INTO t (k, a) VALUES (@nadb.var.1.k, 2) ON DUPLICATE KEY UPDATE k = VALUES(k) + @nadb.var.1.k"),
        ("UPDATE t SET k = k WHERE t.k = k ORDER BY k LIMIT k", "UPDATE t SET k = @nadb.var.1.k WHERE t.k = @nadb.var.1.k ORDER BY @nadb.var.1.k LIMIT @nadb.var.1.k"),
        ("SELECT a FROM t LIMIT k, 5", "SELECT a FROM t LIMIT @nadb.var.1.k, 5"),
        ("SELECT a FROM t LIMIT 5 OFFSET k", "SELECT a FROM t LIMIT 5 OFFSET @nadb.var.1.k"),
        ("DELETE FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.a = k)", "DELETE FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.a = @nadb.var.1.k)"),
        ("SELECT a INTO r FROM t WHERE b = k", "SELECT a FROM t WHERE b = @nadb.var.1.k INTO @nadb.var.2.r"),
        ("CALL q(k, r, @u)", "CALL q(@nadb.var.1.k, @nadb.var.2.r, @u)"),
        ("CREATE TABLE k (k INT, KEY k (k))", "CREATE TABLE k (k INT, KEY k (k))"),
    ] {
        assert_eq!(sent(b), want);
    }
    // (As the client wrote them, in a title and in an error.)
    assert_eq!(as_written("@nadb.var.1.k + @nadb.var.12.Odd.20name.2e + @nadb.var.x @nadb.var."), "k + `Odd name.` + @nadb.var.x @nadb.var.");
    assert_eq!(named(3, "Odd name."), "@nadb.var.3.Odd.20name.2e");
    assert_eq!(as_written(&named(3, "Odd name.")), "`Odd name.`");
}

/// What the sql_mode changed stands in a title as it was sent, and a text or a
/// comment of the client's that holds the same bytes stays what it is.
#[test]
fn titles_keep_the_bytes_of_the_client() {
    let titles = |sql: &str, mode: &str| {
        let text = crate::ansi::read(sql, Some(mode)).unwrap().into_owned();
        let from = text.find("SELECT").unwrap();
        let Stmt::Select(s) = crate::parse_script(&text[from..]).unwrap().pop().unwrap().stmt else { panic!() };
        s.items.iter().map(|i| if let SelItem::Expr(_, Some(t)) = i { titled(t).into_owned() } else { panic!("{:?}", i) }).collect::<Vec<_>>()
    };
    let items = ["CONCAT('|\u{1}', 1)", "1/*\u{1}61*/ + 2"];
    assert_eq!(titles(&format!("SELECT {}", items.join(", ")), ""), items);
    // (A text by itself is its own title.)
    for t in ["x|\u{1}y", "/*\u{1}61*/"] {
        assert_eq!(titled(t), t);
    }
    let sent = ["\"a b\" || '|\u{1}'", "1 + \"a b\"", "CAST(\"a b\" AS REAL)"];
    assert_eq!(titles(&format!("CREATE PROCEDURE p() SELECT {}", sent.join(", ")), "ANSI,ANSI_QUOTES,PIPES_AS_CONCAT,REAL_AS_FLOAT"), sent);
}

#[test]
fn a_block_has_its_own_names() {
    let Step::Block { body, .. } = body("BEGIN DECLARE v INT DEFAULT k; BEGIN DECLARE v INT DEFAULT v; SET v = v; END; SET v = 2, @a = v, r = 1; END") else { panic!() };
    let [Step::Declare(a, Some(one)), Step::Block { body: inner, .. }, Step::Block { body: sets, .. }] = &body[..] else { panic!("{:?}", body) };
    assert_eq!((a[0].key.as_str(), one.as_str()), ("@nadb.var.3.v", "@nadb.var.1.k"));
    assert!(matches!(&inner[..], [Step::Declare(b, Some(d)), Step::Let(k, v)] if b[0].key == "@nadb.var.4.v" && d == "@nadb.var.3.v" && k == "@nadb.var.4.v" && v == "@nadb.var.4.v"), "{:?}", inner);
    assert!(matches!(&sets[..], [Step::Let(k, _), Step::Run { sql, .. }, Step::Let(r, _)] if k == "@nadb.var.3.v" && sql == "SET @a = @nadb.var.3.v" && r == "@nadb.var.2.r"), "{:?}", sets);
}

#[test]
fn what_cannot_run_is_refused_when_it_is_made() {
    for (b, want) in [
        ("GRANT SELECT ON t TO u", "nadb does not run GRANT in a procedure yet"),
        ("SELECT 1 INTO OUTFILE 'x'", "nadb does not run SELECT INTO a file in a procedure yet"),
        ("KILL 5", "nadb does not run KILL in a procedure yet"),
        ("DROP PROCEDURE q", "Can't drop or alter a PROCEDURE from within another stored routine"),
        ("LOAD DATA INFILE 'x' INTO TABLE t", "LOAD DATA is not allowed in stored procedures"),
        ("CREATE DEFINER=root TRIGGER g AFTER INSERT ON t FOR EACH ROW DELETE FROM u", "Can't create a TRIGGER from within another stored routine"),
        ("BEGIN SET nope = 1; END", "Unknown system variable 'nope'"),
        ("BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION l: LOOP LEAVE m; END LOOP; END", "LEAVE with no matching label: m"),
    ] {
        assert_eq!(refused(b), want);
    }
    for b in ["BEGIN SELECT 1", "BEGIN SELECT 1 END", "IF k THEN END IF", "SELECT 1 +", "BEGIN SELECT 1; DECLARE v INT; END", "SET r", "nope", "BEGIN END x y", "WHILE k DO END WHILE", "SELECT 1; SELECT 2"] {
        refused(b);
    }
    // However deep: an error, no crash.
    // (On a stack as every thread of nadb has it.)
    let deep = || assert!(refused(&format!("{}{}", "BEGIN ".repeat(20_000), "END; ".repeat(20_000))).contains("nested too deeply"));
    std::thread::Builder::new().stack_size(32 << 20).spawn(deep).unwrap().join().unwrap();
}

/// A word is not enough to say where a body ends.
#[test]
fn a_script_is_cut_behind_the_body() {
    let p = "CREATE PROCEDURE p() BEGIN IF 1 THEN SELECT CASE 1 WHEN 1 THEN 2 END; END IF; l: LOOP LEAVE l; END LOOP l; END";
    for head in ["", "DEFINER=`root`@`%` ", "DEFINER = CURRENT_USER() "] {
        let one = p.replace("CREATE ", &format!("CREATE {}", head));
        assert_eq!(crate::split::split_str(&format!("{}; SELECT 1;", one)), [one.as_str(), "SELECT 1"], "{}", head);
    }
}
