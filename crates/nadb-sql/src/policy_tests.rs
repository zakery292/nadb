use super::*;
use crate::testkit::{Db, NOW};

/// A database with accounts, where app.* may be used by everybody.
fn db() -> Db {
    let mut d = Db::new();
    d.s.database = crate::acl::SYSTEM_DB.into();
    d.ok("CREATE TABLE users (user VARCHAR(80) NOT NULL, host VARCHAR(255) NOT NULL, PRIMARY KEY (user, host))");
    d.ok("CREATE TABLE grants (user VARCHAR(80) NOT NULL, host VARCHAR(255) NOT NULL, db VARCHAR(64) NOT NULL, tbl VARCHAR(64) NOT NULL, privs VARCHAR(512) NOT NULL, PRIMARY KEY (user, host, db, tbl))");
    d.ok("CREATE TABLE role_grants (user VARCHAR(80) NOT NULL, host VARCHAR(255) NOT NULL, role_user VARCHAR(80) NOT NULL, role_host VARCHAR(255) NOT NULL, admin TINYINT NOT NULL DEFAULT 0, PRIMARY KEY (user, host, role_user, role_host))");
    d.ok("CREATE TABLE account_options (user VARCHAR(80) NOT NULL, host VARCHAR(255) NOT NULL, name VARCHAR(64) NOT NULL, value TEXT NOT NULL, PRIMARY KEY (user, host, name))");
    for t in [CREATE_ROW_SECURITY, CREATE_ROW_POLICIES, CREATE_TOKEN_MAPPINGS] {
        d.ok(t);
    }
    d.ok("INSERT INTO users VALUES ('u', '%'), ('boss', '%'), ('staff', '%'), ('v', '%')");
    d.ok("INSERT INTO grants VALUES ('u', '%', 'app', '*', 'SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER,INDEX'), ('v', '%', 'app', '*', 'SELECT'), ('boss', '%', '*', '*', 'SELECT,INSERT,UPDATE,DELETE,CREATE USER')");
    d.ok("INSERT INTO role_grants VALUES ('u', '%', 'staff', '%', 0)");
    d.s.database = "app".into();
    d
}

fn sys(d: &Db, sql: &str) {
    let s = Session { database: crate::acl::SYSTEM_DB.into(), ..Session::default() };
    d.run_as(sql, &s).unwrap_or_else(|e| panic!("{}: {}", sql, e));
}

fn protect(d: &Db, tbl: &str, forced: bool) {
    sys(d, &format!("REPLACE INTO row_security VALUES ('app', '{}', 1, {})", tbl, u8::from(forced)));
}

/// `p`: (name, cmd, restrictive, to, using, check).
fn policy(d: &Db, tbl: &str, p: (&str, Cmd, bool, &str, &str, &str)) {
    let cat = d.cat();
    for t in [p.4, p.5].iter().filter(|t| !t.is_empty()) {
        validate(t, cat.get(&format!("app.{}", tbl)).unwrap()).unwrap_or_else(|e| panic!("{}: {}", t, e));
    }
    let rule = |t: &str| (!t.is_empty()).then(|| Rule::new(t));
    let p = Policy { name: p.0.into(), cmd: p.1, restrictive: p.2, to: crate::acl::read_list(p.3).unwrap(), using: rule(p.4), check: rule(p.5) };
    sys(d, &p.row("'app'", &format!("'{}'", tbl)));
}

fn who(d: &Db, user: &str, roles: Option<&str>, claims: &[(&str, &str)]) -> Session {
    let mapping = Arc::new(Mapping { name: "m".into(), issuer: String::new(), audience: String::new(), algorithm: String::new(), key: String::new(), values: Vec::new(), role: None, role_claim: None, leeway: 0 });
    let claims = (!claims.is_empty()).then(|| Arc::new(Claims { values: claims.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), until: u64::MAX, mapping }));
    Session { database: "app".into(), user: user.into(), access: Some(d.cat().acl.access(&(user.into(), "%".into()), roles)), claims, ..Session::default() }
}

#[test]
fn legacy_dotted_database_row_policy_survives_catalog_reload() {
    let d = db();
    // This is the catalog key written by 0.1.3 for a table in `my.db`.
    let mut entry = 1_000_000u32.to_be_bytes().to_vec();
    entry.extend_from_slice(b"CREATE TABLE t (id INT PRIMARY KEY)");
    d.put(crate::catalog::catalog_table_key("my.db.t"), entry);
    d.ok("INSERT INTO `my.db`.t VALUES (1), (2)");
    sys(&d, "INSERT INTO grants VALUES ('u', '%', 'my.db', 't', 'SELECT')");
    sys(&d, "INSERT INTO row_security VALUES ('my.db', 't', 1, 0)");
    sys(&d, "INSERT INTO row_policies VALUES ('my.db', 't', 'first', 'SELECT', 0, '', 'id = 1', '')");

    assert_eq!(d.q("SELECT id FROM `my.db`.t ORDER BY id"), "1, 2");
    assert_eq!(d.ask("SELECT id FROM `my.db`.t ORDER BY id", &who(&d, "u", None, &[])), "1");
}

#[test]
fn who_sees_and_writes_what() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20), n INT, UNIQUE KEY un (n))");
    d.ok("INSERT INTO t VALUES (1, 'ann', 10), (2, 'bob', 20), (3, 'ann', 30), (4, NULL, 40), (5, 'Ann', 50)");
    let all = "1, 2, 3, 4, 5";
    let ids = |d: &Db, s: &Session| d.ask("SELECT id FROM t ORDER BY id", s);
    let ann = |d: &Db| who(d, "u", None, &[("user_id", "ann")]);
    assert_eq!(ids(&d, &ann(&d)), all);
    // On, without a policy: nothing.
    protect(&d, "t", false);
    assert_eq!(ids(&d, &ann(&d)), "");
    assert_eq!(d.ask("SELECT COUNT(*), MIN(id) FROM t", &ann(&d)), "0|NULL");
    assert!(d.run_as("INSERT INTO t VALUES (9, 'ann', 9)", &ann(&d)).unwrap_err().contains("violates row policy"));
    // Who administers, and the cluster itself, see all of it.
    assert_eq!(ids(&d, &who(&d, "boss", None, &[])), all);
    assert_eq!(d.q("SELECT id FROM t ORDER BY id"), all);

    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    assert_eq!(ids(&d, &ann(&d)), "1, 3");
    assert_eq!(d.ask("SELECT COUNT(*) FROM t", &ann(&d)), "2");
    for none in [&[][..], &[("user_id", "")], &[("other", "ann")]] {
        assert_eq!(ids(&d, &who(&d, "u", None, none)), "", "{:?}", none);
    }
    // Writes with the condition forgotten.
    assert_eq!(d.run_as("UPDATE t SET n = n + 1", &ann(&d)).unwrap().affected, 2);
    assert_eq!(d.q("SELECT n FROM t ORDER BY id"), "11, 20, 31, 40, 50");
    assert!(d.run_as("UPDATE t SET owner = 'bob' WHERE id = 1", &ann(&d)).unwrap_err().contains("violates row policy"));
    for w in ["INSERT INTO t VALUES (9, 'bob', 9)", "INSERT IGNORE INTO t VALUES (9, 'bob', 9)", "REPLACE INTO t VALUES (9, 'bob', 9)", "INSERT INTO t VALUES (9, 'bob', 20)", "INSERT INTO t (id, n) VALUES (9, 9)", "INSERT INTO t SELECT id + 10, 'bob', n + 100 FROM t", "INSERT INTO t VALUES (1, 'ann', 9) ON DUPLICATE KEY UPDATE owner = 'bob'"] {
        assert!(d.run_as(w, &ann(&d)).unwrap_err().starts_with("new row violates row policy for table 't'"), "{}", w);
    }
    // Another's row under the key.
    assert!(d.run_as("INSERT INTO t VALUES (2, 'ann', 9)", &ann(&d)).unwrap_err().starts_with("Duplicate entry '2'"));
    assert_eq!(d.run_as("INSERT IGNORE INTO t VALUES (2, 'ann', 9)", &ann(&d)).unwrap().affected, 0);
    for w in ["REPLACE INTO t VALUES (2, 'ann', 9)", "REPLACE INTO t VALUES (9, 'ann', 20)", "INSERT INTO t VALUES (2, 'ann', 9) ON DUPLICATE KEY UPDATE n = 0", "INSERT INTO t VALUES (9, 'ann', 20) ON DUPLICATE KEY UPDATE n = 0"] {
        assert!(d.run_as(w, &ann(&d)).unwrap_err().contains("a row with this key is there"), "{}", w);
    }
    d.run_as("REPLACE INTO t VALUES (3, 'ann', 33)", &ann(&d)).unwrap();
    d.run_as("INSERT INTO t VALUES (6, 'ann', 60), (1, 'ann', 1) ON DUPLICATE KEY UPDATE n = 12", &ann(&d)).unwrap();
    assert_eq!(d.run_as("DELETE FROM t", &ann(&d)).unwrap().affected, 3);
    assert_eq!(d.q("SELECT id, owner, n FROM t"), "2|bob|20, 4|NULL|40, 5|Ann|50");

    // FORCE holds the administrator too; BYPASS lets go.
    protect(&d, "t", true);
    assert_eq!(ids(&d, &who(&d, "boss", None, &[("user_id", "bob")])), "2");
    sys(&d, "INSERT INTO account_options VALUES ('staff', '%', 'bypass_row_security', '1')");
    assert_eq!(ids(&d, &who(&d, "u", None, &[])), "");
    assert_eq!(ids(&d, &who(&d, "u", Some("`staff`@`%`"), &[])), "2, 4, 5");
    // One that must send a token hears of it.
    sys(&d, "INSERT INTO account_options VALUES ('u', '%', 'require_token', '1')");
    assert!(ids(&d, &who(&d, "u", None, &[])).starts_with("ERR Access denied; table 't' has row security"));
    assert_eq!(ids(&d, &who(&d, "u", None, &[("user_id", "bob")])), "2");
    assert_eq!(d.ask("SELECT 1", &who(&d, "u", None, &[])), "1");
}

/// ON DUPLICATE KEY UPDATE, subqueries in an INSERT, and IGNORE.
#[test]
fn upserts_and_ignore() {
    let d = db();
    d.ok("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, owner VARCHAR(20) NOT NULL, n INT, UNIQUE KEY un (n))");
    d.ok("CREATE TABLE src (id INT PRIMARY KEY, owner VARCHAR(20), z INT)");
    d.ok("CREATE TABLE kid (id INT PRIMARY KEY, t_id INT, FOREIGN KEY (t_id) REFERENCES t (id))");
    d.ok("INSERT INTO t VALUES (1, 'ann', 10), (2, 'bob', 20), (3, 'ann', 30), (4, 'ann', 40)");
    d.ok("INSERT INTO src VALUES (1, 'ann', 100), (2, 'bob', 200), (3, 'bob', 777)");
    d.ok("INSERT INTO kid VALUES (1, 4)");
    d.ok("CREATE VIEW vs AS SELECT * FROM src");
    for t in ["t", "src"] {
        protect(&d, t, false);
        policy(&d, t, ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    }
    let ann = who(&d, "u", None, &[("user_id", "ann")]);
    let run = |q: &str| d.run_as(q, &ann);
    let all = || d.q("SELECT id, owner, n FROM t ORDER BY id");
    let was = all();

    // Its SELECT, and what the assignments read of it and beside it, is of her rows.
    for (q, want) in [
        ("INSERT INTO t SELECT id, 'ann', 5 FROM src ON DUPLICATE KEY UPDATE n = src.z", "1|ann|100"),
        ("INSERT INTO t SELECT id, 'ann', 5 FROM vs ON DUPLICATE KEY UPDATE n = vs.z + 1", "1|ann|101"),
        ("INSERT INTO t SELECT x.id, 'ann', 5 FROM (SELECT * FROM src) x ON DUPLICATE KEY UPDATE n = x.z + 2", "1|ann|102"),
        ("INSERT INTO t VALUES (1, 'ann', 5) ON DUPLICATE KEY UPDATE n = (SELECT SUM(z) FROM src) + 3", "1|ann|103"),
        ("INSERT INTO t VALUES (1, 'ann', 5) AS new ON DUPLICATE KEY UPDATE n = (SELECT COUNT(*) FROM src WHERE src.id <> new.id) + 104", "1|ann|104"),
        ("INSERT INTO t VALUES (1, 'ann', (SELECT MAX(z) FROM vs) + 5) ON DUPLICATE KEY UPDATE n = VALUES(n)", "1|ann|105"),
    ] {
        run(q).unwrap_or_else(|e| panic!("{}: {}", q, e));
        assert_eq!(d.q("SELECT * FROM t WHERE id = 1"), want, "{}", q);
        assert_eq!(all(), was.replacen("1|ann|10", want, 1), "{}", q);
    }
    d.ok("UPDATE t SET n = 10 WHERE id = 1");

    // The row that is there, the one given, and the one it becomes.
    for ignore in ["", "IGNORE "] {
        for (q, want) in [
            ("INTO t VALUES (2, 'ann', 5) ON DUPLICATE KEY UPDATE n = 6", "a row with this key is there"),
            ("INTO t VALUES (9, 'ann', 20) ON DUPLICATE KEY UPDATE owner = 'ann'", "a row with this key is there"),
            ("INTO t SELECT 2, 'ann', z FROM src ON DUPLICATE KEY UPDATE n = src.z", "a row with this key is there"),
            ("INTO t VALUES (1, 'bob', 5) ON DUPLICATE KEY UPDATE n = 6", "new row violates row policy"),
            ("INTO t VALUES (1, 'ann', 5) ON DUPLICATE KEY UPDATE owner = 'bob'", "new row violates row policy"),
            ("INTO t VALUES (1, 'ann', 5) ON DUPLICATE KEY UPDATE owner = (SELECT 'eve')", "new row violates row policy"),
        ] {
            let q = format!("INSERT {}{}", ignore, q);
            let e = run(&q).unwrap_err();
            assert!(e.contains(want) && !e.contains("bob") && !e.contains("20"), "{}: {}", q, e);
        }
    }
    for q in ["UPDATE IGNORE t SET owner = 'bob'", "UPDATE IGNORE t SET owner = 'bob', n = 20 WHERE id = 1"] {
        assert!(run(q).unwrap_err().contains("new row violates row policy"), "{}", q);
    }
    assert_eq!(all(), was);

    // With IGNORE, a key that a hidden row has: the value sent is all that is said.
    let said = |q: &str| {
        let o = run(q).unwrap_or_else(|e| panic!("{}: {}", q, e));
        (o.affected, o.warned.list.iter().map(|w| w.text.clone()).collect::<Vec<_>>().join("; "))
    };
    assert_eq!(said("INSERT IGNORE INTO t VALUES (2, 'ann', 5)"), (0, "Duplicate entry '2' for key 't.PRIMARY'".into()));
    assert_eq!(said("UPDATE IGNORE t SET n = 20 WHERE id < 4"), (0, "Duplicate entry '20' for key 't.un'; Duplicate entry '20' for key 't.un'".into()));
    assert_eq!(said("UPDATE IGNORE t SET id = 2 WHERE id = 1"), (0, "Duplicate entry '2' for key 't.PRIMARY'".into()));
    assert_eq!(said("INSERT IGNORE INTO t VALUES (1, 'ann', 5) ON DUPLICATE KEY UPDATE n = 20"), (0, "Duplicate entry '20' for key 't.un'".into()));
    assert_eq!(all(), was);
    assert_eq!(said("DELETE IGNORE FROM t").0, 2);
    assert_eq!(all(), "2|bob|20, 4|ann|40");

    // The counter counts hidden rows.
    let made = |s: &Session| d.ask("SHOW CREATE TABLE t", s).contains("AUTO_INCREMENT=");
    let next = |s: &Session| d.ask("SELECT AUTO_INCREMENT FROM information_schema.TABLES WHERE TABLE_NAME = 't'", s);
    let boss = who(&d, "boss", None, &[]);
    assert_eq!((made(&ann), next(&ann)), (false, "NULL".into()));
    assert!(made(&boss) && next(&boss) != "NULL");
}

#[test]
fn policies_combine() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20) COLLATE utf8mb4_bin, gone INT NOT NULL DEFAULT 0, path VARCHAR(50), KEY ko (owner), KEY kp (path))");
    d.ok("INSERT INTO t VALUES (1, 'ann', 0, 'O/A/'), (2, 'bob', 0, 'O/A/x'), (3, 'ann', 1, 'O/AB/'), (4, 'eve', 0, 'O/B/'), (5, 'pub', 0, NULL)");
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    policy(&d, "t", ("pub", Cmd::Select, false, "", "owner = 'pub'", ""));
    policy(&d, "t", ("team", Cmd::Update, false, "'staff'@'%'", "starts_with(path, session('path'))", "owner <> 'eve'"));
    policy(&d, "t", ("see_team", Cmd::Select, false, "staff", "starts_with(path, session('path'))", ""));
    policy(&d, "t", ("live", Cmd::All, true, "", "gone = 0", ""));
    let c = [("user_id", "ann"), ("path", "O/A/")];
    let ids = |s: &Session, tail: &str| d.ask(&format!("SELECT id FROM t{}", tail), s);
    let (plain, staff) = (who(&d, "u", None, &c), who(&d, "u", Some("`staff`@`%`"), &c));
    assert_eq!(ids(&plain, " ORDER BY id"), "1, 5");
    assert_eq!(ids(&staff, " ORDER BY id"), "1, 2, 5");
    assert_eq!(ids(&plain, " ORDER BY id FOR UPDATE"), "1");
    assert_eq!(ids(&staff, " ORDER BY id FOR SHARE"), "1, 2");
    // (No DELETE policy but `own`.)
    let run = |s: &Session, sql: &str| d.run_as(sql, s).map(|o| o.affected);
    assert_eq!(run(&staff, "UPDATE t SET owner = 'bill' WHERE id = 2"), Ok(1));
    assert!(run(&staff, "UPDATE t SET owner = 'eve' WHERE id = 2").is_err());
    assert!(run(&staff, "UPDATE t SET gone = 1 WHERE id = 2").is_err());
    assert_eq!(run(&staff, "DELETE FROM t WHERE id > 1"), Ok(0));
    assert_eq!(run(&plain, "DELETE FROM t"), Ok(1));
    assert_eq!(d.q("SELECT id FROM t ORDER BY id"), "2, 3, 4, 5");
}

#[test]
fn what_a_policy_may_say() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(20), d DATE, j JSON, f DOUBLE, b VARBINARY(9), ts TIMESTAMP NULL, e ENUM('x','y'))");
    let cat = d.cat();
    let t = cat.get("app.t").unwrap();
    for ok in ["id = 1", "t.id = session('x')", "a = session('x') OR (id BETWEEN 1 AND 5 AND NOT a IS NULL)", "a IN ('x', session('y'), current_user())", "starts_with(a, session('p'))", "session('role') = 'admin'", "current_role() <> 'NONE'", "TRUE", "id", "d >= '2026-01-01'", "a < d", "e = 'x'", "ts > '2026-01-01'", "b = session('x')", "id > -5", "session('x') IS NOT NULL"] {
        assert_eq!(validate(ok, t), Ok(()), "{}", ok);
    }
    for bad in ["nope = 1", "x.id = 1", "id = (SELECT 1)", "id IN (SELECT 1)", "a LIKE 'x%'", "id = RAND()", "d < NOW()", "id + 1 = 2", "f = session('x')", "e = session('x')", "j = 1", "id = 1) OR (1 = 1", "1", "id = @@port", "id = @x", "starts_with(id, 'x')", "starts_with(a, '')", "b < session('x')", "id = 1; SELECT 1", "id = 1 FROM t", "", "SLEEP(1)", "a = session(a)", "MAX(id) = 1", "a", "id = 1 -- x\n UNION SELECT 1"] {
        assert!(validate(bad, t).is_err(), "{}", bad);
    }
    assert_eq!(validate("id = 1 -- x", t), Ok(()));
}

#[test]
fn session_values_are_exact() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(20), n INT, k BIGINT UNSIGNED, d DATE, c DECIMAL(6,2), KEY ka (a), KEY kn (n))");
    d.ok("INSERT INTO t VALUES (1, 'bob', 5, 5, '2026-01-02', 1.5), (2, 'Bob', 0, 0, '2026-01-03', 0), (3, 'bob ', 7, 7, NULL, 2)");
    protect(&d, "t", false);
    let mut last = String::new();
    let mut see = |rule: &str, v: &str| {
        if last != rule {
            sys(&d, "DELETE FROM row_policies");
            policy(&d, "t", ("p", Cmd::All, false, "", rule, ""));
            last = rule.into();
        }
        d.ask("SELECT id FROM t ORDER BY id", &who(&d, "u", None, &[("x", v)]))
    };
    for (rule, v, ids) in [
        ("a = session('x')", "bob", "1"),
        ("a = session('x')", "BOB", ""),
        ("a <> session('x')", "bob", "2, 3"),
        ("NOT (a = session('x'))", "", ""),
        ("n = session('x')", "5", "1"),
        ("n = session('x')", "5abc", ""),
        ("n = session('x')", "05", ""),
        ("n = session('x')", "abc", ""),
        ("n <> session('x')", "abc", ""),
        ("n = session('x')", "99999999999", ""),
        ("n >= session('x')", "5", "1, 3"),
        ("session('x') > n", "7", "1, 2"),
        ("k = session('x')", "-1", ""),
        ("k = session('x')", "7", "3"),
        ("d = session('x')", "2026-01-03", "2"),
        ("c = session('x')", "1.50", "1"),
        ("starts_with(a, session('x'))", "bo", "1, 3"),
        ("NOT starts_with(a, session('x'))", "bo", "2"),
        ("NOT starts_with(a, session('x'))", "", ""),
        ("session('x') = 'all' OR n = 0", "all", "1, 2, 3"),
        ("session('x') = 'all' OR n = 0", "ALL", "2"),
        ("starts_with(session('x'), 'ad')", "admin", "1, 2, 3"),
        ("a = session('x') OR session('x') IS NULL", "", "1, 2, 3"),
        ("current_user() = 'u@%'", "", "1, 2, 3"),
    ] {
        assert_eq!(see(rule, v), ids, "{} with {:?}", rule, v);
    }
}

#[test]
fn hidden_rows_do_not_speak() {
    let d = db();
    d.ok("CREATE TABLE p (id INT PRIMARY KEY, owner INT, s VARCHAR(20), KEY ko (owner))");
    d.ok("CREATE TABLE c (id INT PRIMARY KEY, pid INT, owner INT, s VARCHAR(20), UNIQUE KEY us (s, pid), CONSTRAINT fc FOREIGN KEY (pid) REFERENCES p (id) ON DELETE CASCADE ON UPDATE CASCADE)");
    d.ok("INSERT INTO p VALUES (1, 1, 'x'), (2, 2, 'secret')");
    d.ok("INSERT INTO c VALUES (1, 1, 1, 'a'), (2, 1, 2, 'hidden'), (3, 2, 2, 'b')");
    for t in ["p", "c"] {
        protect(&d, t, false);
        policy(&d, t, ("own", Cmd::All, false, "", "owner = session('u')", ""));
    }
    let me = who(&d, "u", None, &[("u", "1")]);
    // An expression that fails, or tells, is not evaluated on them.
    assert_eq!(d.ask("SELECT id FROM p WHERE JSON_EXTRACT(s, '$') IS NULL OR 1", &me).contains("secret"), false);
    assert_eq!(d.ask("SELECT id FROM p WHERE id = 1 OR JSON_EXTRACT(IF(id = 1, '1', s), '$') = 1", &me), "1");
    assert!(d.q("SELECT id FROM p WHERE JSON_EXTRACT(IF(id = 1, '1', s), '$') = 1").starts_with("ERR"));
    // Views, whoever made them, and at any depth.
    d.ok("CREATE VIEW v AS SELECT * FROM p");
    d.ok("CREATE VIEW w AS SELECT v.id, c.id AS cid FROM v JOIN c ON c.pid = v.id");
    assert_eq!(d.ask("SELECT id FROM v", &me), "1");
    assert_eq!(d.ask("SELECT id, cid FROM w", &me), "1|1");
    assert_eq!(d.ask("WITH x AS (SELECT * FROM v) SELECT (SELECT COUNT(*) FROM x), (SELECT MAX(id) FROM p), EXISTS (SELECT 1 FROM p WHERE id = 2)", &me), "1|1|0");
    // Keys see all rows: a parent that is not shown is there.
    assert!(d.run_as("INSERT INTO c VALUES (9, 2, 1, 'z')", &me).is_ok());
    assert!(d.run_as("INSERT INTO c VALUES (8, 3, 1, 'z')", &me).is_err());
    // A cascade goes on over rows not shown, and says nothing of them.
    d.ok("INSERT INTO p VALUES (7, 1, 'y')");
    d.ok("INSERT INTO c VALUES (20, 1, 2, 'zz'), (21, 5, 2, 'zz')".replace("(21, 5", "(21, 7").as_str());
    d.ok("DELETE FROM p WHERE id = 7");
    assert_eq!(d.q("SELECT id FROM c WHERE id = 21"), "");
    assert_eq!(d.run_as("UPDATE p SET id = 5", &me).unwrap().affected, 1);
    assert_eq!(d.q("SELECT pid FROM c WHERE id = 2"), "5");
    assert_eq!(d.run_as("DELETE FROM p", &me).unwrap().affected, 1);
    assert_eq!(d.q("SELECT id FROM c ORDER BY id"), "3, 9");
}

#[test]
fn they_follow_their_table() {
    let d = db();
    for t in ["a", "b", "c"] {
        d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, owner INT, x INT)", t));
        protect(&d, t, t == "b");
        policy(&d, t, (&format!("p'{}", t), Cmd::All, false, "staff", "owner = 1", if t == "c" { "x = 1" } else { "" }));
    }
    let now = |d: &Db| d.q("SELECT s.tbl, s.forced, p.name, p.roles FROM nadb_system.row_security s LEFT JOIN nadb_system.row_policies p ON p.tbl = s.tbl ORDER BY s.tbl");
    d.ok("RENAME TABLE a TO tmp, b TO a, tmp TO b");
    assert_eq!(now(&d), "a|1|p'b|`staff`@`%`, b|0|p'a|`staff`@`%`, c|0|p'c|`staff`@`%`");
    d.ok("ALTER TABLE a RENAME TO z");
    assert_eq!(now(&d), "b|0|p'a|`staff`@`%`, c|0|p'c|`staff`@`%`, z|1|p'b|`staff`@`%`");
    assert_eq!(d.cat().acl.security["app.z"].policies[0].using.as_ref().unwrap().text, "owner = 1");
    for sql in ["ALTER TABLE c DROP COLUMN x", "ALTER TABLE c DROP COLUMN owner", "ALTER TABLE c RENAME COLUMN x TO y", "ALTER TABLE c MODIFY owner JSON"] {
        assert!(d.err(sql).contains("uses what this changes"), "{}", sql);
    }
    d.ok("ALTER TABLE b DROP COLUMN x");
    d.ok("ALTER TABLE c ADD COLUMN y INT, MODIFY owner BIGINT");
    d.ok("TRUNCATE TABLE b");
    d.ok("DROP TABLE c");
    assert_eq!(now(&d), "b|0|p'a|`staff`@`%`, z|1|p'b|`staff`@`%`");
    d.ok("DROP DATABASE app");
    assert_eq!(now(&d), "");
    // Changing the table is not for who is held to them.
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, x INT)");
    protect(&d, "t", false);
    for sql in ["ALTER TABLE t ADD y INT", "CREATE INDEX i ON t (x)", "DROP TABLE t", "TRUNCATE t", "RENAME TABLE t TO u", "DROP TABLE nix, t"] {
        assert_eq!(refused(&d, "u", sql), Some(1142), "{}", sql);
    }
    assert_eq!(refused(&d, "u", "DROP DATABASE app"), Some(1142));
    sys(&d, "UPDATE row_security SET enabled = 0");
    assert_eq!(refused(&d, "u", "DROP DATABASE app"), None);
}

/// The number of the error `u` gets.
fn refused(d: &Db, u: &str, sql: &str) -> Option<u16> {
    let (cat, s) = (d.cat(), who(d, u, None, &[]));
    crate::access::check(&Db::stmt(sql), &cat, &cat.acl, &s, s.access.as_ref().unwrap()).err().map(|e| e.code)
}

/// CREATE TABLE ... LIKE a table with policies: its columns and keys, with
/// SELECT on it; no row of it, and no policy.
#[test]
fn like_a_table_with_policies() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner INT, KEY k ((owner + 1)))");
    d.ok("INSERT INTO t VALUES (1, 1), (2, 2)");
    protect(&d, "t", true);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('u')", ""));
    assert_eq!(refused(&d, "u", "CREATE TABLE c LIKE t"), None);
    d.run_as("CREATE TABLE c LIKE t", &who(&d, "u", None, &[])).unwrap();
    assert_eq!(d.q("SELECT COUNT(*) FROM c"), "0");
    assert!(d.cat().acl.security.get("app.c").is_none());
    sys(&d, "UPDATE grants SET privs = 'CREATE' WHERE user = 'u'");
    assert_eq!(refused(&d, "u", "CREATE TABLE c2 LIKE t"), Some(1142));
    assert_eq!(refused(&d, "u", "CREATE TABLE c2 LIKE app.nix"), Some(1142));
}

#[test]
fn readable_rows_and_columns() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner INT, x INT)");
    d.ok("INSERT INTO t VALUES (1, 1, 5), (2, 2, 6), (3, 1, 7)");
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('u')", ""));
    let read = |s: &Session| {
        readable(&d.cat(), &d, s, "app.t", |t, cols, rd| {
            let (a, z) = (prefix(t.id, 0), prefix_end(&prefix(t.id, 0)));
            (rd.scan(&a, &z, 100).len(), rd.count(&a, &z), cols.to_vec())
        })
    };
    assert_eq!(read(&who(&d, "u", None, &[("u", "1")])), Ok((2, 2, vec![0, 1, 2])));
    assert_eq!(read(&who(&d, "u", None, &[])), Ok((0, 0, vec![0, 1, 2])));
    assert_eq!(read(&who(&d, "staff", None, &[])).unwrap_err().code, 1142);
    assert_eq!(read(&Session::default()), Ok((3, 3, vec![0, 1, 2])));
    // A hidden column is none to read.
    d.ok("CREATE TABLE h (x INT, KEY k ((x + 1)))");
    d.ok("INSERT INTO h VALUES (1), (2)");
    let cols = readable(&d.cat(), &d, &who(&d, "u", None, &[]), "app.h", |t, cols, _| (t.columns.len(), cols.to_vec())).unwrap();
    assert_eq!(cols, (3, vec![0]));
}

/// Rights and policies are of names: a transaction that reads an earlier
/// moment may use them only for what still has the name (doc 06 section 5).
#[test]
fn an_earlier_moment_is_of_the_same_things() {
    let made = |secure: bool| {
        let d = db();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, x INT)");
        d.ok("CREATE VIEW v AS SELECT id, x FROM t");
        d.ok("CREATE VIEW w AS SELECT id FROM v");
        if secure {
            protect(&d, "t", false);
        }
        d
    };
    for (secure, sql, t, w) in [
        (true, vec!["INSERT INTO t VALUES (1, 1)"], 0, 0),
        (true, vec!["ALTER TABLE t ADD y INT"], 0, 0),
        (true, vec!["RENAME TABLE t TO u"], 1412, 1412),
        (true, vec!["DROP TABLE t", "CREATE TABLE t (id INT PRIMARY KEY, x INT)"], 1412, 1412),
        (false, vec!["DROP TABLE t", "CREATE TABLE t (id INT PRIMARY KEY, x INT)"], 0, 0),
        (false, vec!["CREATE OR REPLACE VIEW v AS SELECT id, 1 AS x FROM t"], 0, 1412),
        (false, vec!["DROP VIEW v"], 0, 1412),
    ] {
        let d = made(secure);
        let then = d.cat();
        sql.iter().for_each(|q| drop(d.ok(q)));
        let (now, s) = (d.cat(), who(&d, "u", None, &[]));
        let ask = |q: &str| {
            let Stmt::Select(sel) = Db::stmt(q) else { panic!() };
            crate::access::same_things(&sel, &then, &now, &now, &s, s.access.as_ref().unwrap()).err().map_or(0, |e| e.code)
        };
        assert_eq!((ask("SELECT 1 FROM t"), ask("SELECT (SELECT MAX(id) FROM w)")), (t, w), "{:?}", sql);
    }
}

/// What a token says belongs to a statement: nothing stored may rest on it.
#[test]
fn session_values_are_not_stored() {
    let d = db();
    for sql in [
        "CREATE TABLE n (a INT PRIMARY KEY, b INT, KEY k ((CONCAT(session('u'), b))))",
        "CREATE TABLE n (a INT PRIMARY KEY, b INT, KEY k ((CONCAT(CURRENT_ROLE(), b))))",
        "CREATE TABLE n (a INT PRIMARY KEY, b VARCHAR(9) AS (session('u')) STORED)",
        "CREATE TABLE n (a INT PRIMARY KEY, b INT, CHECK (b = session('u')))",
        "CREATE TABLE n (a INT PRIMARY KEY, b VARCHAR(9) DEFAULT (session('u')))",
    ] {
        d.err(sql);
    }
}

/// The secret of a token mapping is for those who may make one, whatever
/// else an account was given.
#[test]
fn token_mappings_are_for_administrators() {
    let d = db();
    sys(&d, "INSERT INTO token_mappings (name, issuer, audience, algorithm, key_text, claims, role, role_claim, leeway) VALUES ('m', 'i', 'a', 'HS256', 'the secret', '', '', '', 0)");
    sys(&d, "INSERT INTO users VALUES ('all', '%'), ('one', '%'), ('viewer', '%')");
    sys(&d, "INSERT INTO grants VALUES ('all', '%', '*', '*', 'SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER,INDEX,REFERENCES,GRANT OPTION'), ('one', '%', 'nadb_system', 'token_mappings', 'SELECT,ALTER'), ('viewer', '%', 'app', '*', 'SELECT')");
    d.ok("CREATE DEFINER = 'all'@'%' VIEW w AS SELECT key_text FROM nadb_system.token_mappings");
    for u in ["all", "one"] {
        for sql in [
            "SELECT * FROM nadb_system.token_mappings",
            "TABLE nadb_system.token_mappings",
            "SELECT COUNT(*) FROM nadb_system.token_mappings",
            "SELECT 1 FROM nadb_system.users WHERE EXISTS (SELECT 1 FROM nadb_system.token_mappings WHERE key_text LIKE 't%')",
            "CREATE TABLE app.c AS SELECT * FROM nadb_system.token_mappings",
            "INSERT INTO app.c SELECT * FROM nadb_system.token_mappings",
            "RENAME TABLE nadb_system.token_mappings TO app.c",
            "ALTER TABLE nadb_system.token_mappings RENAME TO app.c",
            "UPDATE nadb_system.token_mappings SET key_text = 'mine'",
            "SHOW CREATE TABLE nadb_system.token_mappings",
            "SHOW COLUMNS FROM nadb_system.token_mappings",
            "EXPLAIN SELECT * FROM nadb_system.token_mappings",
        ] {
            assert!(refused(&d, u, sql).is_some(), "{}: {}", u, sql);
        }
        let s = who(&d, u, None, &[]);
        for sql in ["SELECT TABLE_NAME FROM information_schema.TABLES", "SELECT TABLE_NAME FROM information_schema.COLUMNS"] {
            assert!(!d.ask(sql, &s).contains("token_mappings"), "{}: {}", u, sql);
        }
        assert_eq!(readable(&d.cat(), &d, &s, "nadb_system.token_mappings", |_, _, _| ()).unwrap_err().code, 1142);
    }
    assert_eq!(refused(&d, "viewer", "SELECT * FROM app.w"), Some(1356));
    assert_eq!(refused(&d, "all", "SELECT * FROM nadb_system.users"), None);
    assert_eq!(refused(&d, "boss", "SELECT * FROM nadb_system.token_mappings"), None);
}

/// An ALTER that copies its table in pieces, and policies: refused at its
/// start, or at its end if the policy came while it ran.
#[test]
fn policies_and_a_table_that_is_copied() {
    crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(2));
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner INT, x INT)");
    d.ok("INSERT INTO t VALUES (1, 1, 5), (2, 2, 6), (3, 1, 7), (4, 1, 8), (5, 2, 9)");
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('u')", ""));
    let e = d.err("ALTER TABLE t DROP COLUMN owner, MODIFY x BIGINT");
    assert!(e.contains("policy 'own'"), "{}", e);
    let one = who(&d, "u", None, &[("u", "1")]);
    let shape = |d: &Db, c: &str| d.q(&format!("SELECT COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'app' AND TABLE_NAME = 't' AND COLUMN_NAME = '{}'", c));
    let steps = |d: &Db| {
        use crate::alter::{step, Step};
        for n in 0.. {
            assert_eq!(d.ask("SELECT id FROM t ORDER BY id", &one), "1, 3, 4");
            match step(&d.cat(), d) {
                Some(Step::Chunk { batch, .. } | Step::Done { batch, .. }) => d.apply(&batch),
                Some(Step::Failed { batch, error, .. }) => {
                    d.apply(&batch);
                    return error;
                }
                None => return if n > 2 { String::new() } else { "not in pieces".into() },
            }
        }
        unreachable!()
    };
    d.ok("ALTER TABLE t MODIFY x BIGINT");
    assert_eq!(steps(&d), "");
    assert_eq!(shape(&d, "x"), "bigint");
    // The policy that uses x comes while x goes.
    d.ok("ALTER TABLE t DROP COLUMN x, MODIFY id BIGINT");
    policy(&d, "t", ("late", Cmd::Select, true, "", "x > 0", ""));
    assert!(steps(&d).contains("policy 'late'"));
    assert_eq!(shape(&d, "x"), "bigint");
    crate::alter::TEST_CHUNK_ROWS.with(|c| c.set(0));
}

// ---------- the same as a table with only the allowed rows ----------

struct Dice(u64);

impl Dice {
    fn n(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n
    }
    fn of<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.n(v.len())]
    }
}

const COLS: [&str; 7] = ["id", "owner", "path", "n", "s", "ts", "f"];

/// A condition on the columns of `t`.
fn cond(r: &mut Dice, t: &str, depth: usize) -> String {
    let c = |r: &mut Dice| format!("{}.{}", t, r.of(&COLS));
    match r.n(if depth == 0 { 11 } else { 20 }) {
        0 => format!("{}.id = {}", t, r.n(200)),
        1 => format!("{}.id IN ({}, {}, {})", t, r.n(200), r.n(200), r.n(200)),
        2 => format!("{}.owner {} '{}'", t, r.of(&["=", "<>", ">", "<="]), r.of(&["ann", "bob", "Ann", "eve"])),
        3 => format!("{}.n {} {}", t, r.of(&["=", "<", ">=", "<>"]), r.n(12)),
        4 => format!("{}.path LIKE '{}%'", t, r.of(&["O/A", "O/B/", "o/a/", ""])),
        5 => format!("{}.s BETWEEN '{}' AND '{}'", t, r.of(&["a", "c"]), r.of(&["d", "k"])),
        6 => format!("{} IS {}NULL", c(r), r.of(&["", "NOT "])),
        7 => format!("{}.ts {} '2026-01-0{} 12:00:00'", t, r.of(&["<", ">="]), 1 + r.n(9)),
        8 => format!("{}.f + {} > 3", t, r.n(4)),
        9 => format!("UPPER({}.s) {} '{}{}'", t, r.of(&["=", "<", ">="]), r.of(&["A", "B", "C", "G"]), r.n(20)),
        10 => format!("{}.n + 1 {} {}", t, r.of(&["=", "<", ">="]), r.n(13)),
        11 => format!("{}.n {} {} (SELECT z.n FROM b z WHERE {})", t, r.of(&["=", "<>", "<", ">="]), r.of(&["ANY", "ALL"]), cond(r, "z", depth - 1)),
        12 => format!("({0}.n, {0}.owner) {1}IN (SELECT z.n, z.owner FROM {2} z WHERE {3})", t, r.of(&["", "NOT "]), r.of(&["a", "b", "v"]), cond(r, "z", depth - 1)),
        13 => format!("({0}.id, {0}.n) {1} (SELECT z.id, z.n FROM {2} z WHERE z.id = {3})", t, r.of(&["=", "<", "<>"]), r.of(&["a", "b", "v"]), r.n(140)),
        14 => format!("({} OR {})", cond(r, t, depth - 1), cond(r, t, depth - 1)),
        15 => format!("NOT ({})", cond(r, t, depth - 1)),
        16 => format!("{}.n IN (SELECT z.n FROM b z WHERE {})", t, cond(r, "z", depth - 1)),
        17 => format!("EXISTS (SELECT 1 FROM {} z WHERE z.n = {}.n AND {})", r.of(&["a", "b", "v"]), t, cond(r, "z", depth - 1)),
        _ => format!("({} AND {})", cond(r, t, depth - 1), cond(r, t, depth - 1)),
    }
}

fn query(r: &mut Dice) -> String {
    let t = r.of(&["a", "b", "v"]);
    let w = if r.n(4) == 0 { String::new() } else { format!(" WHERE {}", cond(r, "x", 2)) };
    let agg = |r: &mut Dice| {
        let c = r.of(&COLS);
        match r.n(6) {
            0 => "COUNT(*)".to_string(),
            1 => format!("COUNT(DISTINCT x.{})", c),
            2 => format!("MIN(x.{})", c),
            3 => format!("MAX(x.{})", c),
            4 => "SUM(x.n)".into(),
            _ => "GROUP_CONCAT(x.id ORDER BY x.id)".into(),
        }
    };
    match r.n(29) {
        0 | 1 => format!("SELECT * FROM {} x{}", t, w),
        2 => format!("SELECT COUNT({}) FROM {}", r.of(&["*", "1"]), t),
        3 => format!("SELECT MIN({0}), MAX({0}) FROM {1}", r.of(&COLS), t),
        4 | 5 => format!("SELECT {}, {} FROM {} x{}", agg(r), agg(r), t, w),
        6 => {
            let c = r.of(&COLS);
            format!("SELECT x.{0}, {1} FROM {2} x{3} GROUP BY x.{0}", c, agg(r), t, w)
        }
        7 => format!("SELECT DISTINCT x.{} FROM {} x{}", r.of(&COLS), t, w),
        8 | 9 => format!("SELECT x.* FROM {} x{} ORDER BY x.{} {}, x.id LIMIT {} OFFSET {}", t, w, r.of(&COLS), r.of(&["", "DESC"]), 1 + r.n(20), r.n(5)),
        10 | 11 => format!("SELECT x.id, y.id, y.n FROM {} x {} {} y ON {} AND {}{}", t, r.of(&["JOIN", "LEFT JOIN", "RIGHT JOIN"]), r.of(&["a", "b", "v"]), r.of(&["y.n = x.n", "y.id = x.id", "y.owner = x.owner", "y.path = x.path"]), cond(r, "y", 0), w),
        12 => format!("SELECT x.id, (SELECT {} FROM b y WHERE y.n = x.n) FROM {} x{}", r.of(&["COUNT(*)", "MAX(y.id)", "MIN(y.s)"]), t, w),
        13 => format!("WITH q AS (SELECT n, COUNT(*) c FROM {} GROUP BY n) SELECT q.n, q.c, x.id FROM q JOIN {} x ON x.n = q.n{}", r.of(&["a", "b", "v"]), t, w),
        14 => format!("SELECT x.id FROM {} x{} UNION {}SELECT y.n FROM b y WHERE {}", t, w, r.of(&["", "ALL "]), cond(r, "y", 1)),
        15 => format!("SELECT x.id, ROW_NUMBER() OVER (PARTITION BY x.n ORDER BY x.id, x.owner), COUNT(*) OVER (PARTITION BY x.owner) FROM {} x{}", t, w),
        // LATERAL: its rows are held for the outer values it has seen.
        16 | 17 => format!("SELECT x.id, q.id, q.n FROM {} x {} JOIN LATERAL (SELECT y.id, y.n FROM {} y WHERE y.{} = x.n AND {} ORDER BY y.id LIMIT {}) q ON TRUE{}", t, r.of(&["", "LEFT"]), r.of(&["a", "b", "v"]), r.of(&["n", "id"]), cond(r, "y", 1), 1 + r.n(4), w),
        18 => format!("SELECT x.n, q.c, q.m FROM {} x, LATERAL (SELECT COUNT(*) c, MAX(y.id) m FROM {} y WHERE y.owner = x.owner AND y.n < x.n) q{}", t, r.of(&["a", "b", "v"]), w),
        19 => format!("TABLE {} ORDER BY {}, id LIMIT {}", t, r.of(&["id", "n", "UPPER(s)"]), 1 + r.n(20)),
        20 => format!("SELECT x.id, z.k FROM {} x NATURAL {}JOIN (SELECT y.n, y.owner, y.id k FROM {} y WHERE {}) z{}", t, r.of(&["", "LEFT ", "RIGHT "]), r.of(&["a", "b", "v"]), cond(r, "y", 1), w),
        21 => format!("SELECT * FROM (SELECT id, n FROM {} x{}) p NATURAL JOIN (SELECT n, s FROM {}) q", t, w, r.of(&["a", "b", "v"])),
        // Ways to the rows by a key on an expression.
        22 => format!("SELECT x.id FROM {} x{} ORDER BY {}, x.id LIMIT {}", t, w, r.of(&["UPPER(x.s)", "x.n + 1", "UPPER(x.s) DESC"]), 1 + r.n(20)),
        23 => format!("SELECT {}, COUNT(*) FROM {} x{} GROUP BY 1", r.of(&["UPPER(x.s)", "x.n + 1"]), t, w),
        // Subqueries whose answer is kept and looked up, or whose table is
        // held for all rows outside (members.rs).
        24 => format!("SELECT x.id, (SELECT {} FROM {} y WHERE y.owner = x.owner AND y.n = x.n AND {}) FROM {} x{}", r.of(&["COUNT(*)", "MIN(y.id)", "SUM(y.n)"]), r.of(&["a", "b", "v"]), cond(r, "y", 0), t, w),
        25 => format!("SELECT x.id FROM {} x WHERE {}EXISTS (SELECT 1 FROM {} y WHERE y.path = x.path AND y.n = x.n AND y.id <> 5)", t, r.of(&["", "NOT "]), r.of(&["a", "b", "vw"])),
        26 => format!("SELECT x.id, (SELECT MAX(z.n) FROM (SELECT n FROM a WHERE {0}) z), (SELECT MAX(z.n) FROM (SELECT n FROM b WHERE {0}) z), x.n IN (SELECT z.n FROM (SELECT n FROM a WHERE {0}) z), x.n IN (SELECT z.n FROM (SELECT n FROM b WHERE {0}) z) FROM {1} x{2}", r.of(&["id < 30", "n < 8", "owner = 'ann'"]), t, w),
        27 => format!("SELECT x.num, COUNT(*), MAX(x.id) FROM vw x WHERE x.id IN (SELECT y.id FROM {} y WHERE {}) GROUP BY x.num", t, cond(r, "y", 1)),
        _ => format!("SELECT x.id FROM (SELECT * FROM {} y WHERE {}) x{} FOR UPDATE", t, cond(r, "y", 1), w),
    }
}

fn write(r: &mut Dice, k: usize, keyed: bool) -> String {
    let t = r.of(&["a", "b"]);
    let w = format!(" WHERE {}", cond(r, "x", 1));
    let set = match r.n(4) {
        0 => "x.n = x.n + 1".to_string(),
        1 => format!("x.s = CONCAT(x.s, '{}')", r.n(10)),
        2 => format!("x.owner = '{}'", r.of(&["ann", "bob", "eve"])),
        _ => format!("x.path = '{}', x.ts = '2026-01-0{} 01:00:00'", r.of(&["O/A/k", "O/B/"]), 1 + r.n(9)),
    };
    let row = |r: &mut Dice, id: usize| format!("({}, '{}', '{}', {}, 's{}', '2026-01-0{} 10:00:00', 1.5)", id, r.of(&["ann", "ann", "bob"]), r.of(&["O/A/q", "O/B/"]), r.n(12), r.n(9), 1 + r.n(9));
    // (Ids the hidden rows do not have: those are looked at elsewhere.)
    // Without a primary key each is a new one: of equal ones, any comes first.
    let given = std::cell::Cell::new(0);
    let id = |r: &mut Dice| {
        let id = if r.n(2) == 0 { 10_000 + r.n(30) } else { 1000 + k };
        given.set(given.get() + 1);
        if keyed { id } else { 100_000 + 10 * k + given.get() }
    };
    match r.n(23) {
        // Through views (vw: WITH CHECK OPTION; vj: a join).
        11 => format!("UPDATE v x SET {}{}", set, w),
        12 => format!("UPDATE vw SET num = num + {}, who = '{}' WHERE id {} {}", r.n(4), r.of(&["ann", "bob"]), r.of(&["<", ">"]), r.n(140)),
        13 => format!("UPDATE {} y JOIN vw ON vw.num = y.n SET vw.who = 'ann', y.s = 'by vw' WHERE vw.id < {}", r.of(&["b", "v"]), r.n(140)),
        14 => format!("UPDATE vj SET {} WHERE bn {} {}", r.of(&["num = 2", "bs = 'vj'", "bn = bn + 1"]), r.of(&["<", "="]), r.n(12)),
        15 => format!("DELETE FROM {} WHERE id > {} AND id NOT IN (SELECT id FROM b WHERE n = {})", r.of(&["v", "vw"]), 60 + r.n(1000), r.n(12)),
        16 => format!("{} INTO vw (id, who, num) VALUES ({}, '{}', {}), ({}, 'ann', {})", r.of(&["INSERT", "INSERT IGNORE", "REPLACE"]), id(r), r.of(&["ann", "bob"]), r.n(12), id(r), r.n(12)),
        17 => format!("INSERT INTO vw (id, who, num) SELECT x.id + {}, x.owner, x.n FROM b x{} ORDER BY x.id LIMIT 3{}", 20_000 + 1000 * k, w, r.of(&["", " ON DUPLICATE KEY UPDATE num = num + 1"])),
        // What an upsert reads beside its row, and IGNORE.
        18 | 19 => format!("INSERT {}INTO {} (id, owner, path, n) SELECT {}, y.owner, 'O/A/u', y.n FROM {} y WHERE {} ORDER BY y.id LIMIT {} ON DUPLICATE KEY UPDATE {}", r.of(&["", "IGNORE "]), t, id(r), r.of(&["b", "v"]), cond(r, "y", 1), if keyed { 3 } else { 1 }, r.of(&["f = y.f + 1", "n = y.n", "f = (SELECT COUNT(*) FROM b z WHERE z.n = y.n)", "s = CONCAT('k', y.id)"]).replace("b z", if t == "a" { "b z" } else { "a z" })),
        20 => format!("INSERT INTO {} (id, owner, path, n, f) VALUES ({}, 'ann', 'O/A/s', (SELECT MAX(y.n) FROM {} y WHERE {}), (SELECT COUNT(*) FROM {2} y))", t, id(r), if t == "a" { "b" } else { "v" }, cond(r, "y", 1)),
        21 => format!("UPDATE IGNORE {} x SET {}, x.id = x.id + {}{}", t, set, r.of(&["0", "0", "0 * x.n"]), w).replace(", x.id = x.id + 0 * x.n", ""),
        22 => format!("DELETE IGNORE FROM {} WHERE id > 60 AND n = {}", r.of(&["a", "b", "v"]), r.n(12)),
        9 => format!("INSERT INTO {} SET id = {}, owner = '{}', n = {}, s = 's{}', ts = NULL, path = 'O/A/z', f = 2", t, id(r), r.of(&["ann", "ann", "bob"]), r.n(12), r.n(9)),
        10 => format!("UPDATE {} x SET x.f = x.f + 1 WHERE {}", t, r.of(&["UPPER(x.s) = 'A3'", "x.n + 1 = 4", "UPPER(x.s) LIKE 'S%'", "x.n = ANY (SELECT q.n FROM (SELECT n FROM b WHERE id < 20) q)"])),
        0 | 1 => format!("UPDATE {} x SET {}{}", t, set, w),
        2 => format!("UPDATE {} x SET x.n = 3{} ORDER BY x.id LIMIT {}", t, w, 1 + r.n(5)),
        3 => format!("UPDATE a x JOIN b y ON y.n = x.n SET {}, y.s = 'joined'{}", set, w),
        4 => format!("DELETE x FROM {} x JOIN {} y ON y.id = x.id{}", t, r.of(&["a", "b", "v"]), w),
        5 => format!("DELETE FROM {} WHERE id > 900 AND n = {}", t, r.n(12)),
        6 => {
            let (a, b) = (id(r), id(r));
            format!("INSERT {}INTO {} VALUES {}, {}", r.of(&["", "IGNORE "]), t, row(r, a), row(r, b))
        }
        7 => {
            let a = id(r);
            format!("{} INTO {} VALUES {}{}", "INSERT", t, row(r, a), r.of(&[" ON DUPLICATE KEY UPDATE n = n + 1", " ON DUPLICATE KEY UPDATE owner = VALUES(owner)"]))
        }
        _ => {
            let a = id(r);
            if r.n(2) == 0 { format!("REPLACE INTO {} VALUES {}", t, row(r, a)) } else { format!("INSERT INTO {} SELECT x.id + {}, x.owner, x.path, x.n, x.s, x.ts, x.f FROM b x{} ORDER BY x.id LIMIT 3", t, 20_000 + 1000 * k, w) }
        }
    }
}

fn sorted(sql: &str, out: String) -> String {
    // (Without an order, another way to the rows gives them otherwise.)
    if sql.contains(" LIMIT ") && !sql.contains("LATERAL") || out.starts_with("ERR") {
        return out;
    }
    let mut v: Vec<&str> = out.split(", ").collect();
    v.sort_unstable();
    v.join(", ")
}

/// Which of several equal texts stands for them (DISTINCT, GROUP BY, MIN)
/// depends on the way to the rows, in MySQL too.
fn one_of_equals(collation: &str, out: &str) -> String {
    match collation {
        "" => out.to_lowercase(),
        c if c.ends_with("_bin") => out.split(", ").map(|r| r.split('|').map(str::trim_end).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(", "),
        _ => out.into(),
    }
}

#[test]
fn as_if_only_the_allowed_rows_were_there() {
    let rules = [
        ("owner = session('u')", "ann"),
        ("owner = session('u') OR n = 3", "bob"),
        ("starts_with(path, session('p'))", "ann"),
        ("n IN (1, 2, 7)", "x"),
        ("id BETWEEN 20 AND 90 AND owner <> 'bob'", "x"),
        ("NOT (n < 4) AND s IS NOT NULL", "x"),
        ("ts >= '2026-01-04 00:00:00'", "x"),
        ("owner = session('nobody')", "x"),
        ("id > 0", "x"),
        ("owner < path", "x"),
        ("f > 1", "x"),
    ];
    let seed: u64 = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(7);
    let rounds: usize = std::env::var("ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    let (mut asked, mut errors, mut wrote) = (0, 0, 0);
    for round in 0..rounds * rules.len() {
        let (rule, u) = rules[round % rules.len()];
        let mut r = Dice(seed * 1000 + round as u64);
        let mut full = db();
        full.par = r.n(2) == 0;
        let mut few = Db::new();
        few.par = full.par;
        let bin = r.of(&["", " COLLATE utf8mb4_bin", " COLLATE utf8mb4_0900_as_cs"]);
        let keys = r.of(&["", ", KEY k1 (owner), KEY k2 (path), KEY k3 (n, s)", ", KEY k1 (n), KEY k2 (owner, n), KEY k3 (path(4)), KEY k4 (ts), UNIQUE KEY k5 (s, id)", ", KEY k1 (s), KEY k2 (n, owner, id), KEY k4 (owner DESC)", ", KEY k1 ((UPPER(s))), KEY k2 ((n + 1), owner), KEY k3 (owner, (UPPER(s)))", ", KEY k1 ((n + 1)), KEY k2 (n), UNIQUE KEY k5 ((UPPER(s)), id)"]);
        // (Without a primary key: the rows have a hidden id.)
        let pk = r.of(&[", PRIMARY KEY (id)", ", PRIMARY KEY (id)", "", ", KEY k0 (id)"]);
        for t in ["a", "b"] {
            let sql = format!("CREATE TABLE {} (id INT NOT NULL, owner VARCHAR(20){1}, path VARCHAR(50){1}, n INT, s VARCHAR(60), ts TIMESTAMP NULL, f DOUBLE{3}{2})", t, bin, keys, pk);
            let mut rows = Vec::new();
            for id in 1..=120 {
                let or_null = |r: &mut Dice, v: String| if r.n(12) == 0 { "NULL".into() } else { v };
                let owner = format!("'{}'", r.of(&["ann", "bob", "Ann", "ann ", "eve"]));
                let path = format!("'{}'", r.of(&["O/A/", "O/A/x", "O/AB", "o/a/", "O/B/", "O/A0"]));
                let (n, s, ts) = (r.n(12), format!("'{}{}'", r.of(&["a", "b", "c", "g"]), r.n(20)), format!("'2026-01-0{} 0{}:00:00'", 1 + r.n(9), r.n(9)));
                rows.push(format!("({}, {}, {}, {}, {}, {}, {})", id, or_null(&mut r, owner), or_null(&mut r, path), or_null(&mut r, n.to_string()), or_null(&mut r, s), or_null(&mut r, ts), r.n(3)));
            }
            for d in [&full, &few] {
                d.ok(&sql);
                d.ok(&format!("INSERT INTO {} VALUES {}", t, rows.join(", ")));
            }
        }
        for d in [&full, &few] {
            d.ok("CREATE VIEW v AS SELECT * FROM a");
            d.ok("CREATE VIEW vw AS SELECT id, owner AS who, n AS num, path, n FROM a WHERE n < 9 WITH CHECK OPTION");
            d.ok("CREATE VIEW vj AS SELECT x.id, x.n AS num, y.n AS bn, y.s AS bs FROM a x JOIN b y ON y.id = x.id");
        }
        for t in ["a", "b"] {
            protect(&full, t, false);
            policy(&full, t, ("p", Cmd::All, false, "", rule, ""));
        }
        let mut me = who(&full, "u", None, &[("u", u), ("p", "O/A/")]);
        // The rule written out, for the ordinary table: told from the full one.
        let ids = |d: &Db, t: &str, s: &Session| -> Vec<String> { d.ask(&format!("SELECT id FROM {} ORDER BY id", t), s).split(", ").filter(|x| !x.is_empty()).map(String::from).collect() };
        for t in ["a", "b"] {
            let byhand = rule.replace("session('nobody')", "NULL").replace("starts_with(path, session('p'))", "path LIKE BINARY 'O/A/%' AND HEX(LEFT(path, 4)) = HEX('O/A/')").replace("path LIKE BINARY 'O/A/%' AND ", "").replace("owner = session('u')", &format!("HEX(owner) = HEX('{}')", u));
            let want = few.q(&format!("SELECT id FROM {} WHERE {} ORDER BY id", t, byhand));
            assert_eq!(ids(&full, t, &me).join(", "), want, "{}", rule);
            few.ok(&format!("DELETE FROM {} WHERE NOT COALESCE({}, 0)", t, byhand));
        }
        let hidden = |d: &Db, few: &Db| -> Vec<String> {
            ["a", "b"].iter().map(|t| { let k = few.q(&format!("SELECT id FROM {}", t)); d.q(&format!("SELECT * FROM {}{} ORDER BY id", t, if k.is_empty() { String::new() } else { format!(" WHERE id NOT IN ({})", k) })) }).collect()
        };
        let mut plain = Session { database: "app".into(), ..Session::default() };
        let kept = hidden(&full, &few);
        for k in 0..60 {
            (me.offset, plain.offset) = if r.n(5) == 0 { (120, 120) } else { (0, 0) };
            let sql = query(&mut r);
            let [x, y] = [full.ask(&sql, &me), few.ask(&sql, &plain)].map(|o| sorted(&sql, if sql.starts_with("SELECT *") { o } else { one_of_equals(bin, &o) }));
            errors += usize::from(x.starts_with("ERR"));
            asked += 1;
            assert_eq!(x, y, "seed {} round {} rule {}{} keys {} offset {}\n{}", seed, round, rule, bin, keys, me.offset, sql);
            let ex = Db::stmt(&format!("EXPLAIN {}", sql));
            let Stmt::Show(Show::Explain { stmt, .. }) = &ex else { panic!() };
            let ex = explain::explain(stmt, None, &full.cat(), &full, &mut Ctx::new(NOW, 42), &me);
            assert!(ex.as_ref().err().is_none_or(|e| e == "EXPLAIN of LATERAL is not supported yet"), "EXPLAIN {}: {:?}", sql, ex.err());
            if k % 3 != 0 {
                continue;
            }
            let sql = write(&mut r, k, pk.contains("PRIMARY"));
            let was = |d: &Db| d.data();
            let before = (was(&full), was(&few));
            match full.run_as(&sql, &me) {
                Err(e) if e.contains("violates row policy") => {
                    // The rest must be as before; the other one is not asked.
                    assert_eq!(was(&full), before.0);
                }
                x => {
                    let y = few.run_as(&sql, &plain);
                    let count = |r: &Result<crate::exec::Outcome, String>| r.as_ref().map(|o| (o.affected, o.matched, o.last_insert_id)).map_err(|e| e.clone());
                    assert_eq!(count(&x), count(&y), "seed {} round {} rule {} keys {}{}\n{}", seed, round, rule, pk, keys, sql);
                    wrote += usize::from(x.is_ok_and(|o| o.affected > 0));
                }
            }
            for t in ["a", "b"] {
                let all = format!("SELECT * FROM {} ORDER BY id", t);
                // (Without a primary key, ids that are equal come in any order.)
                assert_eq!(sorted(&all, full.ask(&all, &me)), sorted(&all, few.ask(&all, &plain)), "seed {} round {} rule {} after\n{}", seed, round, rule, sql);
            }
            assert_eq!(hidden(&full, &few), kept, "seed {} round {} rule {} changed hidden rows\n{}", seed, round, rule, sql);
        }
    }
    println!("{} queries ({} errors), {} writes that changed rows", asked, errors, wrote);
    assert!(errors * 20 < asked && wrote * 12 > asked / 3);
}

/// A temporary table hides a protected one of its name, takes no right and
/// no policy of it, and opens nothing of it: not to a view, not by its own
/// making, not when it goes.
#[test]
fn temporary_tables() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20), secret INT, at TIMESTAMP NULL, CHECK (id > 0))");
    d.ok("INSERT INTO t VALUES (1, 'ann', 11, '2026-01-01 00:00:00'), (2, 'bob', 22, '2026-01-01 00:00:00'), (3, 'ann', 33, NULL)");
    d.ok("CREATE TABLE kid (id INT PRIMARY KEY, tid INT, FOREIGN KEY (tid) REFERENCES t (id) ON DELETE CASCADE)");
    d.ok("INSERT INTO kid VALUES (1, 1), (2, 2)");
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    d.ok("CREATE DEFINER = 'u'@'%' VIEW dv AS SELECT id, owner, secret FROM t");
    d.ok("CREATE SQL SECURITY INVOKER VIEW iv AS SELECT id, owner, secret FROM t");
    sys(&d, "DELETE FROM grants WHERE user = 'v'");
    sys(&d, "CREATE TABLE column_grants (user VARCHAR(80), host VARCHAR(255), db VARCHAR(64), tbl VARCHAR(64), col VARCHAR(64), privs VARCHAR(512), PRIMARY KEY (user, host, db, tbl, col))");
    sys(&d, "INSERT INTO column_grants VALUES ('v', '%', 'app', 't', 'id', 'SELECT')");
    sys(&d, "INSERT INTO grants VALUES ('v', '%', 'app', '*', 'CREATE TEMPORARY TABLES'), ('v', '%', 'app', 'dv', 'SELECT,INSERT'), ('v', '%', 'app', 'iv', 'SELECT')");
    sys(&d, "UPDATE grants SET privs = concat(privs, ',CREATE TEMPORARY TABLES') WHERE user = 'u'");
    // As the server runs one: asked first, then run.
    let go = |s: &Session, sql: &str| -> String {
        let (cat, st) = (d.cat_of(s), Db::stmt(sql));
        if let Some(Err(e)) = s.access.as_ref().map(|a| crate::access::check(&st, &cat, &cat.acl, s, a)) {
            return e.code.to_string();
        }
        match st {
            Stmt::Select(_) => d.ask(sql, s),
            _ => d.run_as(sql, s).map_or_else(|e| format!("ERR {}", e), |o| format!("ok {}", o.affected)),
        }
    };
    let u = Session { temp: Some(1), ..who(&d, "u", None, &[("user_id", "ann")]) };
    let v = Session { temp: Some(2), ..who(&d, "v", None, &[("user_id", "ann")]) };
    let run = |s: &Session, list: &[(&str, &str)]| {
        let got: Vec<_> = list.iter().map(|(sql, want)| (*sql, *want, go(s, sql))).filter(|(_, want, got)| if want.starts_with("ERR") { !got.starts_with(want) } else { got != want }).collect();
        assert!(got.is_empty(), "(statement, expected, got) of {}: {:#?}", s.user, got);
    };
    let real = "1|ann|11, 2|bob|22, 3|ann|33";
    run(&u, &[
        // Only the rows it may read go in, also under the same name.
        ("CREATE TEMPORARY TABLE t AS SELECT * FROM t", "ok 2"),
        ("SELECT id, owner, secret FROM t", "1|ann|11, 3|ann|33"),
        // What the policies would refuse is no matter in it.
        ("INSERT INTO t VALUES (7, 'bob', 1, NULL)", "ok 1"),
        ("UPDATE t SET owner = 'eve' WHERE id = 1", "ok 1"),
        ("SELECT t.id, k.tid FROM t LEFT JOIN kid k ON k.id = t.id ORDER BY 1", "1|1, 3|NULL, 7|NULL"),
        // Keys and views are of the table that it hides.
        ("INSERT INTO kid VALUES (5, 7)", "ERR Cannot add or update a child row"),
        ("SELECT * FROM dv", "1|ann|11, 3|ann|33"),
        ("SELECT * FROM iv", "1|ann|11, 3|ann|33"),
        ("SELECT d.id FROM dv d JOIN t ON t.id = d.id", "1, 3"),
        ("INSERT INTO t SELECT id + 100, owner, secret, NULL FROM iv", "ok 2"),
        ("INSERT INTO dv VALUES (8, 'ann', 8)", "ok 1"),
        ("INSERT INTO dv VALUES (9, 'bob', 9)", "ERR new row violates row policy for table 't'"),
        ("UPDATE iv SET secret = 80 WHERE id = 8", "ok 1"),
        ("UPDATE iv SET secret = 0 WHERE id = 2", "ok 0"),
        ("DELETE FROM iv WHERE id IN (2, 8)", "ok 1"),
        ("DELETE FROM t", "ok 5"),
        ("ALTER TABLE t DROP COLUMN owner", "ok 0"),
        ("CREATE INDEX i ON t (secret)", "ok 0"),
        ("TRUNCATE TABLE t", "ok 0"),
        ("ALTER TABLE t RENAME TO t2", "ok 0"),
        ("SELECT id FROM t", "1, 3"),
        ("SELECT id FROM t2", ""),
        ("CREATE TEMPORARY TABLE t LIKE t", "ERR Not unique table/alias: 't'"),
        ("CREATE TEMPORARY TABLE l LIKE t", "ok 0"),
        ("SELECT * FROM l", ""),
        // Onto a protected name.
        ("ALTER TABLE l RENAME TO t", "ok 0"),
        ("SELECT * FROM t", ""),
        ("INSERT INTO t VALUES (2, 'eve', 0, NULL)", "ok 1"),
        ("DROP TEMPORARY TABLE t", "ok 0"),
        ("SELECT id, owner, secret FROM t", "1|ann|11, 3|ann|33"),
        ("DROP TEMPORARY TABLE t", "ERR Unknown table 'app.t'"),
        ("TRUNCATE TABLE t", "1142"),
        ("CREATE TEMPORARY TABLE nadb_system.x (a INT)", "1044"),
    ]);
    assert_eq!(d.q("SELECT id, owner, secret FROM t"), real);
    assert_eq!(d.q("SELECT * FROM kid"), "1|1, 2|2");
    run(&v, &[
        ("CREATE TEMPORARY TABLE a AS SELECT * FROM t", "1142"),
        ("CREATE TEMPORARY TABLE a AS SELECT id, owner FROM t", "1143"),
        ("CREATE TEMPORARY TABLE a LIKE t", "1142"),
        ("CREATE TEMPORARY TABLE a AS SELECT id FROM t", "ok 2"),
        ("SELECT * FROM a", "1, 3"),
        ("ALTER TABLE a RENAME TO t", "1142"),
        ("CREATE TABLE t (id INT)", "1142"),
        ("CREATE TEMPORARY TABLE t (id INT PRIMARY KEY, owner INT, x INT)", "ok 0"),
        ("INSERT INTO t VALUES (1, 2, 3)", "ok 1"),
        ("SELECT owner, x FROM t", "2|3"),
        ("SELECT * FROM t JOIN a ON a.id = t.id", "1|2|3|1"),
        ("SELECT * FROM t WHERE id IN (SELECT id FROM dv)", "1|2|3"),
        ("SELECT * FROM iv", "1356"),
        ("SELECT id FROM iv", "1356"),
        ("SELECT * FROM kid", "1142"),
        ("INSERT INTO kid SELECT id, id FROM t", "1142"),
        ("INSERT INTO t SELECT id + 1, tid, 0 FROM kid", "1142"),
        ("UPDATE t SET x = (SELECT max(tid) FROM kid)", "1142"),
        ("CREATE TABLE r LIKE t", "1142"),
        ("CREATE VIEW w AS SELECT * FROM t", "1142"),
        ("RENAME TABLE t TO z", "1142"),
        ("DROP DATABASE app", "1044"),
        ("DROP VIEW t", "1142"),
        ("DELETE FROM t", "ok 1"),
        ("DROP TABLE t", "ok 0"),
        ("DROP TABLE t", "1142"),
        ("SELECT owner FROM t", "1143"),
        ("SELECT id FROM t", "1, 3"),
        ("DELETE FROM t", "1142"),
        // One that hides a view.
        ("CREATE TEMPORARY TABLE dv (z INT)", "ok 0"),
        ("SELECT z FROM dv", ""),
        ("SELECT TABLE_NAME FROM information_schema.VIEWS WHERE TABLE_NAME = 'dv'", "dv"),
        ("DROP TABLE dv", "ok 0"),
        ("SELECT id FROM dv", "1, 3"),
    ]);
    assert_eq!(d.q("SELECT id, owner, secret FROM t"), real);
    // (The table behind it has a name that cannot be written.)
    assert!(crate::parse_script("SELECT * FROM `\u{1}app`.t").is_err());
    // What is never about a temporary table.
    let boss = Session { temp: Some(4), access: None, ..u.clone() };
    run(&boss, &[("CREATE TEMPORARY TABLE iv (z INT)", "ok 0"), ("DROP VIEW iv", "ok 0"), ("SELECT z FROM iv", ""), ("DROP TABLE iv", "ok 0"), ("SELECT * FROM iv", "ERR table app.iv does not exist")]);
    // The clock of the session: what went in as it came out.
    let z = Session { temp: Some(3), time_zone: "+02:00".into(), offset: 120, ..who(&d, "u", None, &[("user_id", "ann")]) };
    run(&z, &[("CREATE TEMPORARY TABLE t AS SELECT * FROM t", "ok 2"), ("SELECT at FROM t WHERE id = 1", "2026-01-01 02:00:00")]);
}

/// A correlated subquery many rows ask is read once for all of them
/// (members.rs): of the allowed rows, and of the columns granted.
#[test]
fn subqueries_asked_by_many_rows() {
    let d = db();
    d.ok("CREATE TABLE p (id INT PRIMARY KEY, k INT)");
    for t in ["t", "mine"] {
        d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, k INT, i INT, v INT, owner VARCHAR(20), KEY (i))", t));
    }
    for n in 0..200 {
        let row = format!("({}, {}, {}, {}, '{}')", n, n % 50, n % 50, n, if n % 3 == 0 { "ann" } else { "bob" });
        d.ok(&format!("INSERT INTO p VALUES ({}, {})", n, n % 60));
        d.ok(&format!("INSERT INTO t VALUES {}", row));
        if n % 3 == 0 {
            d.ok(&format!("INSERT INTO mine VALUES {}", row));
        }
    }
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    d.ok("CREATE VIEW w AS SELECT * FROM t");
    let s = who(&d, "u", None, &[("user_id", "ann")]);
    let bob = who(&d, "u", None, &[("user_id", "bob")]);
    for k in ["k", "i"] {
        for ask in [
            "(SELECT COUNT(*) FROM $ x WHERE x.@ = p.k)",
            "(SELECT SUM(v) + MAX(v) FROM $ x WHERE x.@ = p.k)",
            "(SELECT IFNULL(MIN(v), -1) FROM $ x WHERE x.@ = p.k AND v > 20)",
            "EXISTS (SELECT 1 FROM $ x WHERE x.@ = p.k)",
            "NOT EXISTS (SELECT COUNT(*) FROM $ x WHERE x.@ = p.k)",
            "(SELECT MAX(v) FROM $ x WHERE x.@ = p.k AND owner <> 'ann')",
        ] {
            let sql = |t: &str| format!("SELECT id, {} FROM p ORDER BY id", ask.replace('$', t).replace('@', k));
            let want = d.q(&sql("mine"));
            assert_eq!(d.ask(&sql("t"), &s), want, "{}", ask);
            assert_eq!(d.ask(&sql("w"), &s), want, "{}", ask);
            assert!(!ask.starts_with("(SELECT COUNT") || d.ask(&sql("t"), &bob) != want);
        }
    }
    // The columns, in the same places.
    sys(&d, "CREATE TABLE column_grants (user VARCHAR(80) NOT NULL, host VARCHAR(255) NOT NULL, db VARCHAR(64) NOT NULL, tbl VARCHAR(64) NOT NULL, col VARCHAR(64) NOT NULL, privs VARCHAR(512) NOT NULL, PRIMARY KEY (user, host, db, tbl, col))");
    sys(&d, "INSERT INTO users VALUES ('c', '%')");
    sys(&d, "INSERT INTO grants VALUES ('c', '%', 'app', 'p', 'SELECT')");
    for c in ["k", "i", "id"] {
        sys(&d, &format!("INSERT INTO column_grants VALUES ('c', '%', 'app', 't', '{}', 'SELECT')", c));
    }
    let s = who(&d, "c", None, &[("user_id", "ann")]);
    for k in ["k", "i"] {
        let sql = |what: &str, t: &str| format!("SELECT id, (SELECT {} FROM {} x WHERE x.{} = p.k) FROM p ORDER BY id", what, t, k);
        assert_eq!(d.ask(&sql("MAX(id)", "t"), &s), d.q(&sql("MAX(id)", "mine")));
        assert_eq!([refused(&d, "c", &sql("MAX(id)", "t")), refused(&d, "c", &sql("MAX(v)", "t"))], [None, Some(1143)]);
    }
    // A policy that names no column.
    policy(&d, "mine", ("who", Cmd::All, false, "", "session('user_id') = 'ann'", ""));
    protect(&d, "mine", false);
    for k in ["k", "i"] {
        let sql = format!("SELECT id, (SELECT COUNT(*) FROM mine x WHERE x.{k} = p.k) FROM p ORDER BY id");
        assert_eq!(d.ask(&sql, &s), d.q(&sql));
        assert!(d.ask(&sql, &bob).split(", ").all(|r| r.ends_with("|0")));
    }
}

/// SHOW WARNINGS and CHECK TABLE say nothing of hidden rows.
#[test]
fn what_is_said_of_hidden_rows() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20), v VARCHAR(20), KEY kv (v))");
    d.ok("INSERT INTO t VALUES (1, 'ann', 'mine1x'), (2, 'bob', 'secret'), (3, 'ann', '7')");
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    d.ok("CREATE VIEW few AS SELECT * FROM t WHERE id > 1");
    let s = who(&d, "u", None, &[("user_id", "ann")]);
    let said = |sql: &str, s: &Session| {
        let mut ctx = Ctx::new(NOW, 42);
        let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
        select(&sel, &d.cat(), &d, &mut ctx, s).unwrap();
        ctx.more.warned().list.into_iter().map(|w| w.text).collect::<Vec<_>>().join("; ")
    };
    for sql in ["SELECT v + 0 FROM t", "SELECT id FROM t WHERE v + 0 > 5", "SELECT id FROM t WHERE CAST(v AS SIGNED) + 0 > 5 ORDER BY v + 0"] {
        assert!(!said(sql, &s).contains("secret") && said(sql, &s).contains("'mine1x'"), "{}", said(sql, &s));
        assert!(said(sql, &d.s).contains("'secret'"));
    }
    // A row the view leaves out.
    let through = said("SELECT id FROM few WHERE v + 0 > 5", &s);
    assert!(!through.contains("mine1x") && !through.contains("secret"), "{}", through);
    let w = said("SELECT id FROM few WHERE v + 0 = v", &who(&d, "boss", None, &[]));
    assert!(w.contains("'secret'"), "{}", w);
    let Stmt::Show(Show::Upkeep(op, tables)) = Db::stmt("CHECKSUM TABLE t") else { panic!() };
    let sums = crate::upkeep::run(op, &tables, &d.cat(), &d, &mut Ctx::new(NOW, 42), &s).unwrap();
    assert!(sums.rows[0][1].is_null());
    // An index entry of a hidden row is gone, and one is there without a row.
    let t = d.cat().get("app.t").unwrap().clone();
    let (a, b) = (prefix(t.id, t.indexes[0].id), prefix(t.id, t.indexes[0].id + 1));
    let check = |s: &Session| {
        let Stmt::Show(Show::Upkeep(op, tables)) = Db::stmt("CHECK TABLE t") else { panic!() };
        let rs = crate::upkeep::run(op, &tables, &d.cat(), &d, &mut Ctx::new(NOW, 42), s).unwrap();
        rs.rows.iter().map(|r| r[3].to_text().unwrap()).collect::<Vec<_>>().join("; ")
    };
    assert_eq!((check(&s), check(&d.s)), ("OK".into(), "OK".into()));
    let entry = Reader::scan(&d, &a, &b, 9).into_iter().last().unwrap().0;
    d.apply(&crate::exec::Batch { changes: [(entry, None)].into(), ..crate::exec::Batch::default() });
    assert_eq!((&check(&s)[..], &check(&d.s)[..]), ("Corrupt", "index 'kv' lacks the entries of 1 rows; Corrupt"));
}

/// Tables large enough for joins held in memory, look-ups in the order of
/// the keys, and subqueries kept between rows: as over the allowed rows.
/// Three accounts ask in turn on one thread, so nothing of one statement
/// (a constant worked out once, a table held) may be there in the next.
#[test]
fn large_joins_and_kept_parts_hold_allowed_rows_only() {
    let mut d = db();
    let owner = |i: usize| ["ann", "bob", "cy"][i % 7 % 3];
    for (t, of) in [("t", None), ("t_ann", Some("ann")), ("t_bob", Some("bob"))] {
        d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, owner VARCHAR(20), k INT, n INT, v VARCHAR(80), KEY kk (k), KEY kn (n))", t));
        let rows: Vec<String> = (0..1500).filter(|i| of.is_none_or(|o| o == owner(*i))).map(|i| format!("({}, '{}', {}, {}, 'text {}')", i, owner(i), i % 50, i * 7919 % 1500, "x".repeat(i % 60))).collect();
        d.ok(&format!("INSERT INTO {} VALUES {}", t, rows.join(",")));
    }
    d.ok("CREATE TABLE o (k INT PRIMARY KEY, w INT)");
    d.ok(&format!("INSERT INTO o VALUES {}", (0..60).map(|k| format!("({}, {})", k, k % 9)).collect::<Vec<_>>().join(",")));
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    let ask = [
        "SELECT COUNT(*), SUM(a.n), SUM(LENGTH(b.v)) FROM {t} a JOIN {t} b ON b.k = a.k",
        "SELECT COUNT(*), SUM(b.id), MIN(b.v) FROM o JOIN {t} b ON b.n = o.k + o.w",
        "SELECT o.k, COUNT(b.id), MAX(b.v) FROM o LEFT JOIN {t} b ON b.k = o.k GROUP BY o.k ORDER BY o.k",
        "SELECT COUNT(*) FROM {t} a JOIN {t} b ON b.v = a.v AND b.id <> a.id",
        "SELECT id, v FROM {t} t FORCE INDEX (kn) WHERE n BETWEEN 100 AND 1300 ORDER BY n",
        "SELECT o.k, (SELECT COUNT(*) FROM {t} t WHERE t.k = o.k), (SELECT MAX(v) FROM {t} t WHERE t.k = o.k) FROM o ORDER BY o.k",
        "SELECT COUNT(*) FROM o WHERE EXISTS (SELECT 1 FROM {t} t WHERE t.n = o.k)",
        "SELECT COUNT(*) FROM o WHERE k NOT IN (SELECT n FROM {t} t)",
        "SELECT a.id, (SELECT SUM(b.n) FROM {t} b WHERE b.k = a.k AND b.n > a.n) FROM {t} a WHERE a.id < 200 ORDER BY a.id",
        "SELECT COUNT(*) FROM o JOIN (SELECT k, COUNT(*) c FROM {t} t GROUP BY k) q ON q.k = o.k WHERE q.c > 3",
    ];
    // (Read of nobody's rows, and the same of each row of the statement.)
    let whose = "SELECT DISTINCT CONCAT(CURRENT_USER(), '/', CURRENT_ROLE(), '/', IFNULL(session('user_id'), '-')) FROM o WHERE w < 100 AND CONCAT(session('user_id'), '') <=> CONCAT(session('user_id'), '')";
    for par in [false, true] {
        d.par = par;
        let us = [(who(&d, "u", None, &[("user_id", "ann")]), "t_ann", "u@%/NONE/ann"), (who(&d, "v", None, &[("user_id", "bob")]), "t_bob", "v@%/NONE/bob"), (who(&d, "boss", None, &[]), "t", "boss@%/NONE/-")];
        for _ in 0..2 {
            for q in ask {
                for (s, own, _) in &us {
                    let (got, want) = (d.ask(&q.replace("{t}", "t"), s), d.q(&q.replace("{t}", own)));
                    assert!(!got.is_empty() && !got.starts_with("ERR"), "{}: {}", q, got);
                    assert!(got == want, "{} ({}, par {})\n{:.300}\n{:.300}", q, own, par, got, want);
                }
            }
            for (s, _, name) in &us {
                assert_eq!(d.ask(whose, s), *name);
            }
        }
    }
}

#[test]
fn the_end_of_what_begins_with_a_text() {
    for mode in TextMode::ALL.into_iter().filter(|m| !m.pads()) {
        for last in b' '..=b'~' {
            let start = format!("a/{}", char::from(last));
            let Some(to) = after(start.as_bytes(), mode) else { continue };
            let to = String::from_utf8(to).unwrap();
            for more in ["", " ", "\t", "a", "Z", "~", "9", "é", "\u{301}", "😀", "\u{10FFFF}"] {
                let t = format!("{start}{more}");
                assert!(mode.compare(&start, &t).is_le() && mode.compare(&t, &to).is_lt(), "{mode:?} {t:?} {to:?}");
            }
        }
        assert!(["org:", "org-", "org9", "org/"].iter().filter(|s| after(s.as_bytes(), mode).is_some()).count() >= 3, "{mode:?}");
    }
    assert_eq!(after("é".as_bytes(), TextMode::default()), None);
    assert_eq!(after(b"", TextMode::default()), None);
}

/// A restore puts a table in the place of the old one (`Session::anew`): one
/// with row security stays, or its rows were everybody's.
#[test]
fn a_restore_does_not_open_a_table() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20))");
    d.ok("INSERT INTO t VALUES (1, 'ann'), (2, 'bob')");
    let v = |d: &Db| d.ask("SELECT id FROM t ORDER BY id", &who(d, "v", None, &[("user_id", "ann")]));
    let anew = Session { database: "app".into(), anew: (true, true), ..Session::default() };
    let made = "CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20))";
    let refused = |d: &Db, sql: &str| d.run_as(sql, &anew).err().is_some_and(|e| e.starts_with("table app.t has row security") && e.contains("DROP it yourself"));
    protect(&d, "t", false);
    assert_eq!(v(&d), "");
    assert!(refused(&d, made), "no policy yet: nobody sees a row");
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = session('user_id')", ""));
    assert_eq!(v(&d), "1");
    for sql in [made, "CREATE TABLE IF NOT EXISTS t (id INT PRIMARY KEY)", "CREATE VIEW t AS SELECT 1 AS id"] {
        assert!(refused(&d, sql), "{}", sql);
        assert_eq!((v(&d).as_str(), d.q("SELECT COUNT(*) FROM t").as_str()), ("1", "2"), "{}", sql);
    }
    // (Policies, switched off for now.)
    sys(&d, "UPDATE row_security SET enabled = 0 WHERE tbl = 't'");
    assert!(refused(&d, made));
    // Taken off: then it is replaced, and so is one that never had any.
    sys(&d, "DELETE FROM row_policies WHERE tbl = 't'");
    d.run_as(made, &anew).unwrap();
    assert_eq!(v(&d), "");
    d.ok("INSERT INTO t VALUES (3, 'bob')");
    assert_eq!(v(&d), "3");
    // A DROP by hand goes, and takes the policies with it.
    protect(&d, "t", false);
    d.ok("DROP TABLE t");
    d.ok(made);
    d.ok("INSERT INTO t VALUES (4, 'bob')");
    assert_eq!(v(&d), "4");
}

/// A read is tried beside the long ones (light.rs) unless one of its own
/// tables has policies for this session.
#[test]
fn only_a_table_with_policies_is_not_tried() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20))");
    d.ok("CREATE TABLE free (id INT PRIMARY KEY)");
    protect(&d, "t", false);
    let cat = d.cat();
    let is = |sql: &str, s: &Session| {
        let crate::ast::Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
        crate::query::light::is_light(&sel, &cat, s)
    };
    let (u, boss) = (who(&d, "u", None, &[]), who(&d, "boss", None, &[]));
    for sql in ["SELECT id FROM t", "SELECT f.id FROM free f LEFT JOIN t ON t.id = f.id"] {
        assert!(!is(sql, &u), "{sql}");
        assert!(is(sql, &boss), "{sql}");
    }
    assert!(is("SELECT id FROM free", &u));
}

/// A transaction that reads an earlier moment sees a value of a unique key in
/// two rows: one entry has no primary key, the older row's has (P245). Their
/// order is that of the value only, for a table and for what stands for it
/// under a policy.
#[test]
fn a_unique_value_of_two_rows_is_not_in_the_order_of_their_keys() {
    let d = db();
    d.ok("CREATE TABLE t (id INT PRIMARY KEY, owner VARCHAR(20), u INT NOT NULL, UNIQUE KEY u (u))");
    // Row 1 had the value; another transaction took it away, and this one gave it to row 2.
    d.ok("INSERT INTO t VALUES (1, 'ann', 7), (3, 'ann', 9), (4, 'bob', 10)");
    let then = d.data();
    d.ok("DELETE FROM t WHERE id = 1");
    d.ok("INSERT INTO t VALUES (2, 'ann', 7)");
    let now = d.data();
    let (row, had) = then.iter().filter(|(k, _)| !now.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).next().expect("row 1");
    let entry = then.iter().find(|(k, v)| now.get(*k).is_some_and(|n| n != *v) && v.as_slice() == &row[6..]).expect("the entry of 7").0;
    d.put([&entry[..], &row[6..]].concat(), Vec::new());
    d.put(row, had);
    let ask = |sql: &str, s: &Session| {
        let mut cat = d.cat_of(s);
        for t in Arc::make_mut(&mut cat.tables).values_mut() {
            if t.name == "app.t" {
                Arc::make_mut(t).indexes[0].read_twice();
            }
        }
        let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
        let r = crate::query::select(&sel, &cat, &d, &mut Ctx::new(NOW, 42), s).unwrap();
        r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap()).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(", ")
    };
    let free = d.s.clone();
    let held = who(&d, "u", None, &[]);
    protect(&d, "t", false);
    policy(&d, "t", ("own", Cmd::All, false, "", "owner = 'ann'", ""));
    for s in [&free, &held] {
        for (sql, want) in [
            ("SELECT id FROM t WHERE u = 7 ORDER BY id", "1, 2"),
            ("SELECT id FROM t WHERE u = 7 ORDER BY id LIMIT 1", "1"),
            ("SELECT id FROM t WHERE u = 7 ORDER BY id DESC LIMIT 1", "2"),
            ("SELECT x.id FROM t x WHERE x.u = 7 ORDER BY x.id LIMIT 1", "1"),
            ("SELECT (SELECT id FROM t WHERE u = 7 ORDER BY id LIMIT 1)", "1"),
            ("SELECT id FROM (SELECT id FROM t WHERE u = 7 ORDER BY id LIMIT 1) d", "1"),
            ("SELECT u, id FROM t WHERE u < 10 ORDER BY u, id LIMIT 2", "7|1, 7|2"),
            ("SELECT u, id FROM t WHERE u < 10 ORDER BY u DESC, id DESC LIMIT 2", "9|3, 7|2"),
            ("SELECT a.id, b.id FROM t a JOIN t b ON b.u = a.u WHERE a.u < 10 ORDER BY a.id, b.id LIMIT 3", "1|1, 1|2, 2|1"),
            ("SELECT u FROM t WHERE u < 10 ORDER BY u", "7, 7, 9"),
            ("SELECT DISTINCT u FROM t WHERE u < 10 ORDER BY u LIMIT 2", "7, 9"),
            ("SELECT u, MIN(id), MAX(id), COUNT(*) FROM t WHERE u < 10 GROUP BY u ORDER BY u", "7|1|2|2, 9|3|3|1"),
            ("SELECT MIN(u), MIN(id) FROM t WHERE u < 10", "7|1"),
            // (Still a unique key for ONLY_FULL_GROUP_BY: no 1055.)
            ("SELECT u, owner FROM t WHERE u = 9 GROUP BY u", "9|ann"), ("SELECT u, owner FROM t WHERE u < 10 GROUP BY u ORDER BY u", "7|ann, 9|ann"),
        ] {
            assert_eq!(ask(sql, s), want, "{} (user {:?})", sql, s.user);
        }
    }
}

/// Asked for each table a stored function reads, of the account it runs as:
/// one that is held refuses the function, and nothing else does.
#[test]
fn stored_functions_and_held_tables() {
    let d = db();
    sys(&d, "REPLACE INTO grants VALUES ('u', '%', 'app', '*', 'SELECT,INSERT,UPDATE,DELETE,EXECUTE')");
    sys(&d, "REPLACE INTO grants VALUES ('v', '%', 'app', '*', 'SELECT,EXECUTE')");
    // (Whose the views are.)
    sys(&d, "INSERT INTO users VALUES ('root', '%')");
    sys(&d, "INSERT INTO grants VALUES ('root', '%', '*', '*', 'SELECT,INSERT,UPDATE,DELETE,EXECUTE,CREATE USER')");
    for sql in [
        "CREATE TABLE secret (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE free (id INT PRIMARY KEY, n INT)",
        "INSERT INTO secret VALUES (1, 10), (2, 20)",
        "INSERT INTO free VALUES (1, 100), (2, 200)",
        "CREATE VIEW w AS SELECT * FROM secret",
        "CREATE FUNCTION add1(x INT) RETURNS INT NO SQL RETURN x + 1",
    ] {
        d.ok(sql);
    }
    for (account, security) in [("u", "DEFINER"), ("boss", "DEFINER"), ("root", "INVOKER")] {
        let name = if security == "INVOKER" { "inv" } else { account };
        let make = |f: &str, body: &str| d.ok(&format!("CREATE DEFINER={account}@`%` FUNCTION {name}_{f}() RETURNS INT READS SQL DATA SQL SECURITY {security} {body}"));
        make("free", "RETURN (SELECT SUM(n) FROM free)");
        make("direct", "RETURN (SELECT SUM(n) FROM secret)");
        make("into", "BEGIN DECLARE x INT; SELECT SUM(n) INTO x FROM free WHERE id IN (SELECT id FROM secret); RETURN x; END");
        make("view", "RETURN (SELECT SUM(n) FROM w)");
        make("limit", "BEGIN DECLARE x INT DEFAULT 1; SELECT n INTO x FROM secret ORDER BY id LIMIT x; RETURN x; END");
        make("caught", "BEGIN DECLARE x INT DEFAULT -1; DECLARE c CURSOR FOR SELECT n FROM secret; DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET x = -2; OPEN c; RETURN x; END");
        make("nested", &format!("RETURN {name}_direct() + 1"));
    }
    d.ok("CREATE VIEW calls AS SELECT inv_direct() AS x");
    let held = ["direct", "into", "view", "limit", "nested"];
    let refused = |sql: &str, s: &Session| {
        let e = if sql.starts_with("SELECT") { d.ask(sql, s) } else { d.run_as(sql, s).map_or_else(|e| format!("ERR {e}"), |_| "ran".into()) };
        assert!(e.starts_with("ERR ") && e.contains("row polic"), "{sql}: {e}");
    };
    sys(&d, "REPLACE INTO grants VALUES ('boss', '%', '*', '*', 'SELECT,INSERT,UPDATE,DELETE,EXECUTE,CREATE USER')");

    // A table nobody here reads stops nothing.
    d.ok("CREATE TABLE zz (id INT PRIMARY KEY)");
    protect(&d, "zz", false);
    for user in ["u", "v", "boss"] {
        let s = who(&d, user, None, &[]);
        assert_eq!(d.ask("SELECT add1(1), u_free(), inv_free(), inv_direct(), u_nested(), inv_view()", &s), "2|300|300|30|31|30", "{user}");
    }

    protect(&d, "secret", false);
    policy(&d, "secret", ("one", Cmd::All, false, "", "id = 1", ""));
    let u = who(&d, "u", None, &[]);
    assert_eq!(d.ask("SELECT id, add1(n), inv_free() FROM secret", &u), "1|11|300", "beside the rows it may see");
    assert_eq!(d.ask("SELECT add1(n) FROM w WHERE add1(id) < 9", &u), "11");
    for f in held {
        refused(&format!("SELECT inv_{f}()"), &u);
        refused(&format!("SELECT id FROM free WHERE inv_{f}() > 0"), &u);
        refused(&format!("SELECT id FROM secret WHERE inv_{f}() > 0"), &u);
        // By DEFINER it is the definer that counts, whoever calls.
        for s in [&u, &who(&d, "boss", None, &[])] {
            refused(&format!("SELECT u_{f}()"), s);
        }
        let all = d.ask(&format!("SELECT inv_{f}()"), &who(&d, "boss", None, &[]));
        assert_eq!(d.ask(&format!("SELECT boss_{f}()"), &u), all, "{f}");
    }
    assert_eq!(d.ask("SELECT inv_caught(), u_caught(), boss_caught()", &u), "-2|-2|-1", "a handler sees the refusal, and no rows");
    refused("SELECT x FROM calls", &u);
    refused("UPDATE free SET n = inv_direct() WHERE id = 1", &u);
    assert_eq!(d.run_as("UPDATE secret SET n = add1(n)", &u).unwrap().affected, 1);
    assert_eq!(d.q("SELECT n FROM secret ORDER BY id"), "11, 20");

    // FORCED holds administrators too.
    protect(&d, "secret", true);
    let boss = who(&d, "boss", None, &[]);
    refused("SELECT boss_direct()", &u);
    refused("SELECT inv_view()", &boss);
    assert_eq!(d.ask("SELECT add1(1), boss_free()", &boss), "2|300");
}
