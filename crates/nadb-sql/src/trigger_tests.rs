use super::*;

const HEAD: &str = "CREATE TRIGGER g AFTER UPDATE ON t FOR EACH ROW ";

fn body(b: &str) -> CreateTrigger {
    read(&format!("{}{}", HEAD, b), "d").unwrap_or_else(|e| panic!("{}: {}", b, e))
}

fn refused(sql: &str) -> String {
    match read(sql, "d") {
        Ok(t) => panic!("taken: {}: {:?}", sql, t.body),
        Err(e) => e.to_string(),
    }
}

/// The shapes of change tracking: the parent marked, looked up, or chosen.
#[test]
fn what_marks_a_parent_is_read() {
    let t = body(
        "BEGIN
           -- the parent it had; and the one it has
           IF OLD.up IS NOT NULL AND NOT (OLD.up <=> NEW.up) THEN
             UPDATE parent SET mark = UUID(), at = NOW(6) WHERE id = OLD.up;
           END IF;
           IF NEW.kind = 'a' AND NEW.up IS NOT NULL THEN UPDATE parent SET mark = UUID() WHERE id = NEW.up;
           ELSEIF NEW.kind = 'b' THEN UPDATE other SET n = n + 1, at = NEW.made WHERE id = NEW.up;
           ELSE UPDATE third SET n = 0; UPDATE third SET n = 1; END IF;
         END",
    );
    assert_eq!((t.before, t.event, t.name.as_str(), t.table.as_str()), (false, Event::Update, "g", "t"));
    assert_eq!(t.names, [(false, "up".into()), (true, "up".into()), (true, "kind".into()), (true, "made".into())]);
    let [Step::Block(b)] = t.body.as_slice() else { panic!("{:?}", t.body) };
    let [Step::If(one, none), Step::If(two, rest)] = b.as_slice() else { panic!("{:?}", b) };
    assert_eq!((one.len(), none.len(), two.len(), rest.len()), (1, 0, 2, 2));
    assert!(matches!(&one[0].1[..], [Step::Write(w)] if matches!(&**w, Stmt::Update(u) if u.sets.len() == 2)));
    assert!(t.text.starts_with("BEGIN\n") && t.text.ends_with("END") && t.text.contains("-- the parent it had; and"), "as written: {}", t.text);

    let t = body(
        "BEGIN
           DECLARE a, b CHAR(36) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;
           DECLARE n INT DEFAULT 3 + 4;
           SELECT x, y INTO a, b FROM asked WHERE id = NEW.asked_id;
           SELECT COUNT(*) FROM (SELECT 1 AS c) q INTO n;
           IF a IS NOT NULL THEN UPDATE parent SET mark = UUID() WHERE id = a; END IF;
         END",
    );
    let [Step::Block(b)] = t.body.as_slice() else { panic!() };
    assert!(matches!(&b[0], Step::Declare { names, charset: Some(c), collate: Some(l), default: None, .. } if names == &["a", "b"] && c == "utf8mb4" && l == "utf8mb4_0900_ai_ci"), "{:?}", b[0]);
    assert!(matches!(&b[1], Step::Declare { default: Some(Expr::Binary(..)), .. }));
    assert!(matches!(&b[2], Step::Into(s, v) if v == &["a", "b"] && s.from.is_some() && s.filter.is_some()), "{:?}", b[2]);
    assert!(matches!(&b[3], Step::Into(s, v) if v == &["n"] && s.from.is_some()), "{:?}", b[3]);
}

#[test]
fn its_own_row_is_set_before() {
    let t = read("CREATE DEFINER = `a`@`%` TRIGGER IF NOT EXISTS d2.g BEFORE UPDATE ON t FOR EACH ROW PRECEDES h BEGIN IF NOT (NEW.a <=> OLD.a) THEN SET NEW.mark = UUID(), new.`at` = NOW(6); SET `NEW`.mark = 'x'; END IF; END;", "d").unwrap();
    assert_eq!((t.name.as_str(), t.if_not_exists, t.order.clone(), t.definer.clone()), ("d2.g", true, Some((false, "h".into())), Some(Some("a@%".into()))));
    assert_eq!(t.sets, ["mark", "at"]);
    let one = read("CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.a = (SELECT MAX(x) + 1 FROM u WHERE y = NEW.b)", "d").unwrap();
    assert!(matches!(one.body.as_slice(), [Step::New(c, Expr::Subquery(_))] if c == "a"), "{:?}", one.body);
    assert_eq!(one.names, [(true, "a".into()), (true, "b".into())]);
    let s = body("BEGIN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'no; never', MYSQL_ERRNO = 1644; END");
    assert!(matches!(&s.body[..], [Step::Block(b)] if matches!(&b[..], [Step::Signal { state, message: Some(_), errno: Some(_) }] if state == "45000")));
}

/// Each with MySQL 9.7.4's words, where it refuses it too.
#[test]
fn what_a_body_may_not_have_is_named() {
    for (b, why) in [
        ("COMMIT", "Explicit or implicit commit is not allowed in stored function or trigger."),
        ("BEGIN UPDATE u SET a = 1; CREATE TABLE z (a INT); END", "Explicit or implicit commit is not allowed in stored function or trigger."),
        ("SELECT 1", "Not allowed to return a result set from a trigger"),
        ("SHOW TABLES", "Not allowed to return a result set from a trigger"),
        ("SET NEW.a = 1", "Updating of NEW row is not allowed in after trigger"),
        ("SET OLD.a = 1", "Updating of OLD row is not allowed in trigger"),
        ("LOCK TABLES t WRITE", "LOCK is not allowed in stored procedures"),
        ("SET v = 1", "Unknown system variable 'v'"),
        ("BEGIN DECLARE a INT; DECLARE A INT; END", "Duplicate variable: A"),
        ("BEGIN SELECT 1 INTO v; END", "Undeclared variable: v"),
        ("FLUSH TABLES", "FLUSH is not allowed in stored function or trigger"),
        ("ANALYZE TABLE t", "Not allowed to return a result set from a trigger"),
        ("CHECK TABLE t", "CHECK is not allowed in stored procedures"),
        ("LOAD DATA INFILE 'x' INTO TABLE t", "LOAD DATA is not allowed in stored procedures"),
        ("USE x", "USE is not allowed in stored procedures"),
        ("SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO = 1, MYSQL_ERRNO = 2", "Duplicate condition information item 'MYSQL_ERRNO'"),
        ("SIGNAL SQLSTATE '00000'", "Bad SQLSTATE: '00000'"),
        ("CALL p()", "nadb does not run CALL in a trigger yet"),
        ("BEGIN WHILE 1 DO UPDATE u SET a = 1; END WHILE; END", "nadb does not run WHILE in a trigger yet"),
        ("CASE 1 WHEN 1 THEN UPDATE u SET a = 1; END CASE", "nadb does not run CASE in a trigger yet"),
        ("BEGIN DECLARE CONTINUE HANDLER FOR NOT FOUND SET @a = 1; END", "nadb does not run DECLARE ... HANDLER in a trigger yet"),
        ("BEGIN DECLARE c CURSOR FOR SELECT 1; END", "nadb does not run DECLARE ... CURSOR in a trigger yet"),
        ("SET @a = 1", "nadb does not run SET @a in a trigger yet"),
        ("SET SESSION sql_mode = ''", "nadb does not run SET SESSION in a trigger yet"),
        ("UPDATE u SET a = @who", "nadb does not run the user variable @who in a trigger yet"),
        ("UPDATE u SET a = (SELECT b FROM c WHERE d = @who)", "nadb does not run the user variable @who in a trigger yet"),
        ("SELECT a INTO @x FROM t", "nadb does not run the user variable @x in a trigger yet"),
        ("UPDATE u SET a = @@sql_mode", "nadb does not run the setting @@sql_mode in a trigger yet"),
        ("UPDATE u SET a = ROW_COUNT()", "nadb does not run ROW_COUNT() in a trigger yet"),
        ("UPDATE u SET a = GET_LOCK('x', 1)", "nadb does not run GET_LOCK() in a trigger yet"),
        ("UPDATE u SET a = LAST_INSERT_ID(5)", "nadb does not run LAST_INSERT_ID(value) in a trigger yet"),
        ("CREATE TEMPORARY TABLE z (a INT)", "nadb does not run temporary tables in a trigger yet"),
    ] {
        assert_eq!(refused(&format!("{}{}", HEAD, b)), why, "{}", b);
    }
    // NEW and OLD that are not there, also deep inside.
    assert_eq!(refused("CREATE TRIGGER g AFTER DELETE ON t FOR EACH ROW UPDATE u SET a = (SELECT 1 FROM c WHERE d = NEW.a)"), "There is no NEW row in on DELETE trigger");
    assert_eq!(refused("CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.a = OLD.a"), "There is no OLD row in on INSERT trigger");
    // No statement of a trigger at all, or not whole.
    for b in ["", "BEGIN", "BEGIN UPDATE u SET a = 1 END", "BEGIN UPDATE u SET a = 1;", "IF 1 THEN END IF", "IF 1 THEN UPDATE u SET a = 1; END", "BEGIN UPDATE u SET a = 1; DECLARE v INT; END", "UPDATE u SET a = 1; UPDATE u SET a = 2", "BEGIN ; END", "BEGIN END x"] {
        assert!(refused(&format!("{}{}", HEAD, b)).starts_with("at byte "), "{}", b);
    }
    assert!(refused(&format!("{}{}{}{}", HEAD, "BEGIN ".repeat(5000), "", "END; ".repeat(5000))).contains("nested too deeply"));
    // What is no NEW: a column of that name, and one of a table called so.
    assert!(body("UPDATE u SET new = 1, `old` = a.new.b").names.is_empty());
}

/// A text with a trigger in it: its body is never taken for statements.
#[test]
fn a_body_is_not_a_script() {
    let kinds = |s: &str| crate::parse_script(s).unwrap().into_iter().map(|p| p.stmt).collect::<Vec<_>>();
    let other = Stmt::Other("CREATE".into());
    let two = kinds(&format!("{}BEGIN DELETE FROM u; DELETE FROM w; END; SELECT 1", HEAD));
    assert!(two.len() == 2 && two[0] == other && matches!(two[1], Stmt::Select(_)), "{:?}", two);
    // (Not read: nothing behind it either.)
    assert_eq!(kinds(&format!("{}BEGIN WHILE 1 DO DELETE FROM u; END WHILE; END; DELETE FROM t", HEAD)), [other]);
}

#[test]
fn it_has_to_fit_its_table() {
    let mut cat = Catalog::default();
    let made = |sql: &str, name: &str| {
        let Stmt::CreateTable(ct) = crate::parse_script(sql).unwrap().remove(0).stmt else { panic!() };
        std::sync::Arc::new(crate::catalog::TableDef::new(&ct, 1, name).unwrap())
    };
    let t = made("CREATE TABLE t (id INT PRIMARY KEY, a INT, g INT AS (a + 1) STORED)", "d.t");
    std::sync::Arc::make_mut(&mut cat.tables).insert("d.t".into(), t.clone());
    std::sync::Arc::make_mut(&mut cat.tables).insert("e.t".into(), t.clone());
    cat.temporary.insert("d.tmp".into(), t);
    let s = Session { database: "d".into(), ..Session::default() };
    let fits = |head: &str, b: &str| read(&format!("CREATE TRIGGER {} FOR EACH ROW {}", head, b), "d").unwrap().fits(&cat, &s);
    assert_eq!(fits("g BEFORE UPDATE ON t", "SET NEW.a = OLD.G + NEW.Id"), Ok(()));
    assert_eq!(fits("e.g BEFORE UPDATE ON t", "SET NEW.a = 1"), Ok(()));
    for (head, b, why) in [
        ("g BEFORE UPDATE ON nowhere", "SET NEW.a = 1", "table d.nowhere does not exist"),
        ("g BEFORE UPDATE ON e.t", "SET NEW.a = 1", "Trigger in wrong schema"),
        ("e.g BEFORE UPDATE ON d.t", "SET NEW.a = 1", "Trigger in wrong schema"),
        ("g BEFORE UPDATE ON tmp", "SET NEW.a = 1", "Trigger's 'tmp' is view or temporary table"),
        ("g BEFORE UPDATE ON t", "SET NEW.nope = 1", "Unknown column 'nope' in 'NEW'"),
        ("g AFTER DELETE ON t", "UPDATE u SET a = 1 WHERE b = OLD.nope", "Unknown column 'nope' in 'OLD'"),
        ("g BEFORE UPDATE ON t", "SET NEW.g = 1", "The value specified for generated column 'g' in table 't' is not allowed."),
    ] {
        assert_eq!(fits(head, b).unwrap_err(), why);
    }
}

/// As written before there were triggers here (review of 65c08b9): a view
/// may be called or read a `trigger`, and what follows is not its body.
#[test]
fn a_view_of_a_definer_is_a_view() {
    for v in ["CREATE DEFINER=CURRENT_USER VIEW v AS SELECT t.trigger FROM t", "CREATE DEFINER=CURRENT_USER() VIEW d.trigger AS SELECT 1", "CREATE DEFINER=a@localhost SQL SECURITY INVOKER VIEW v AS SELECT 1 trigger", "CREATE DEFINER='a'@'%' VIEW v AS SELECT 1 AS `trigger`"] {
        let l = crate::parse_script(&format!("{}; DELETE FROM t", v)).unwrap();
        assert!(l.len() == 2 && matches!(l[0].stmt, Stmt::CreateView(_)) && matches!(l[1].stmt, Stmt::Delete(_)), "{}: {:?}", v, l);
    }
}

/// Eight times the names take about eight times as long, not 64 times.
#[test]
fn many_names_in_one_body() {
    let of = |n: usize| {
        let each = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>();
        let sql = format!("CREATE TRIGGER g BEFORE UPDATE ON t FOR EACH ROW BEGIN DECLARE {} INT; {} {} END", each(&|i| format!("v{}", i)).join(", "), each(&|i| format!("SET NEW.c{} = OLD.c{};", i, i)).concat(), each(&|i| format!("SET v{} = 1;", i)).concat());
        (0..3).map(|_| {
            let at = std::time::Instant::now();
            let t = read(&sql, "d").unwrap();
            assert_eq!((t.names.len(), t.sets.len()), (2 * n, n));
            at.elapsed()
        }).min().unwrap()
    };
    let (one, eight) = (of(1500), of(12_000));
    assert!(eight < one * 24, "{:?}, eight times as many {:?}", one, eight);
}
