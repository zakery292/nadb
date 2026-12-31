use super::*;
use crate::testkit::{Db, NOW};

fn db() -> Db {
    let d = Db::new();
    for t in ["t", "u", "w"] {
        d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, a INT)", t));
    }
    d.ok("CREATE TABLE other.t (id INT PRIMARY KEY)");
    d
}

fn names(d: &Db) -> Vec<String> {
    d.cat().triggers.iter().flat_map(|(t, l)| l.iter().map(move |x| format!("{} {}", t, x.name))).collect()
}

const BODY: &str = "BEGIN\n  -- why; so\n  UPDATE u SET a = a + 1 WHERE id = NEW.id; /* x */\nEND";

#[test]
fn kept_as_written_and_listed_as_mysql_lists_them() {
    let d = db();
    d.ok(&format!("CREATE DEFINER = `ann`@`10.%` TRIGGER g AFTER UPDATE ON t FOR EACH ROW {}", BODY));
    d.ok("CREATE TRIGGER z1 BEFORE DELETE ON t FOR EACH ROW UPDATE u SET a = 1");
    d.ok("CREATE TRIGGER z2 AFTER INSERT ON t FOR EACH ROW UPDATE u SET a = 1");
    d.ok("CREATE TRIGGER z3 BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1");
    d.ok("CREATE TRIGGER A6 AFTER UPDATE ON t FOR EACH ROW UPDATE w SET a = 1");
    d.ok("/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `z``5` AFTER DELETE ON `u` FOR EACH ROW BEGIN UPDATE w SET a = OLD.a; END */");
    assert_eq!(names(&d), ["app.t z3", "app.t z2", "app.t g", "app.t A6", "app.t z1", "app.u z`5"]);
    let show = |like: Option<&str>| show("app", &like.map(String::from), &d.cat(), &d.s);
    let all = show(None);
    let text = |r: &[Value]| r.iter().map(|v| v.to_text().unwrap()).collect::<Vec<_>>();
    assert_eq!(text(&all[2]), ["g", "UPDATE", "t", BODY, "AFTER", "2026-12-27 00:00:00.00", crate::session::DEFAULT_SQL_MODE, "ann@10.%", "utf8mb4", "utf8mb4_0900_ai_ci", "utf8mb4_0900_ai_ci"]);
    assert_eq!(all[5][3].to_text().unwrap(), "BEGIN UPDATE w SET a = OLD.a; END");
    assert_eq!((show(Some("u%")).len(), show(Some("g%")).len(), super::show("other", &None, &d.cat(), &d.s).len()), (1, 0, 0), "LIKE is of the table");
    let c = show_create("z`5", &d.cat(), &d.s).unwrap();
    assert_eq!(c[2].to_text().unwrap(), "CREATE DEFINER=`root`@`%` TRIGGER `z``5` AFTER DELETE ON `u` FOR EACH ROW BEGIN UPDATE w SET a = OLD.a; END");
    let order: Vec<String> = rows(&d.cat(), None).iter().map(|r| format!("{} {}", r[2].to_text().unwrap(), r[7].to_text().unwrap())).collect();
    assert_eq!(order, ["z3 1", "z2 1", "g 1", "A6 2", "z1 1", "z`5 1"]);
    // Made again from what is shown, it is the same.
    let e = db();
    e.ok(&show_create("g", &d.cat(), &d.s).unwrap()[2].to_text().unwrap());
    assert_eq!(e.cat().triggers["app.t"][0].made.body, d.cat().triggers["app.t"][2].made.body);
    assert_eq!(NOW, 1_798_329_600_000_000);
}

#[test]
fn versioned_trigger_after_catalog_reload() {
    for body in [
        "BEGIN SET NEW.a = NEW.a /*!90704 + 1 */ /*!90705 + 10 */; END",
        "SET NEW.a = NEW.a /*!90704 + 1 */ /*!90705 + 10 */",
        "SET NEW.a = NEW.a /*!90705 + 10 */ /*!90704 + 1 */",
    ] {
        for dump in [false, true] {
            let d = db();
            let head = "TRIGGER g BEFORE INSERT ON t FOR EACH ROW";
            let sql = if dump { format!("/*!50003 CREATE*/ /*!50003 {head} {body} */") } else { format!("CREATE {head} {body}") };
            d.ok(&crate::ansi::read(&sql, None).unwrap());
            let shown = show_create("g", &d.cat(), &d.s).unwrap()[2].to_text().unwrap().to_string();
            assert!(shown.ends_with(body), "{shown}");
            let e = db();
            e.ok(&crate::ansi::read(&shown, None).unwrap());
            for copy in [d, e] {
                copy.ok("INSERT INTO t VALUES (1, 0)");
                assert_eq!(copy.q("SELECT a FROM t"), "1");
            }
        }
    }
}

/// A body with `||` had the lexer's own mark for it in its text, and a name
/// in " came back in `.
#[test]
fn kept_as_written_in_a_mode_that_reads_it_in_another_way() {
    let mut d = db();
    d.ok("CREATE TABLE `q\"n` (`a\"b` VARCHAR(20), c VARCHAR(20))");
    let mode = "REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ANSI";
    let body = r#"BEGIN DECLARE "x""y" Real DEFAULT 1.5; /* " || */ SET NEW."a""b" = NEW.`a"b`||'q"||' || "x""y", NEW."c" = NEW."c" || 'ž'; END"#;
    d.s.sql_mode = Some(mode.into());
    let send = |sql: &str| crate::ansi::read(sql, Some(mode)).unwrap().into_owned();
    d.ok(&send(&format!(r#"/*!50003 CREATE*/ /*!50017 DEFINER="root"@"%"*/ /*!50003 TRIGGER "p""1" BEFORE INSERT ON "q""n" FOR EACH ROW {} */"#, body)));
    d.ok(&send(r#"CREATE TRIGGER p2 BEFORE INSERT ON "q""n" FOR EACH ROW PRECEDES "p""1" SET NEW.c = NEW.c||"NEW"."c""#));
    let shown = |n: &str| show_create(n, &d.cat(), &d.s).unwrap()[2].to_text().unwrap().to_string();
    assert_eq!(shown("p\"1"), format!("CREATE DEFINER=`root`@`%` TRIGGER `p\"1` BEFORE INSERT ON `q\"n` FOR EACH ROW {}", body));
    assert!(shown("p2").ends_with(r#" SET NEW.c = NEW.c||"NEW"."c""#), "{}", shown("p2"));
    // It means that whatever mode a writer has.
    d.s.sql_mode = None;
    d.ok("INSERT INTO `q\"n` VALUES ('a','b')");
    assert_eq!(d.q("SELECT * FROM `q\"n`"), "aq\"||1.5|bbž");
    // One that was kept with the mark is read, and shown as it should be.
    let t = d.cat().triggers["app.q\"n"][0].clone();
    let old = Trigger { made: CreateTrigger { text: "SET NEW.c = NEW.c |\u{1} `NEW`.`c`".into(), ..t.made.clone() }, ..Trigger::decode(&t.table, &t.name, &t.raw).unwrap() };
    let back = Trigger::decode(&t.table, &t.name, &Trigger::encode(&old.made, "root@%", mode, "2026-12-31 00:00:00", 1)).unwrap();
    assert_eq!((&back.made.body, back.made.text.as_str()), (&t.made.body, "SET NEW.c = NEW.c || `NEW`.`c`"));
}

#[test]
fn a_name_is_taken_once_in_a_database() {
    let d = db();
    d.ok("CREATE TRIGGER g AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1");
    assert_eq!(d.err("CREATE TRIGGER g AFTER INSERT ON u FOR EACH ROW UPDATE t SET a = 1"), "Trigger already exists");
    d.ok("CREATE TRIGGER IF NOT EXISTS g AFTER INSERT ON t FOR EACH ROW UPDATE w SET a = 1");
    assert_eq!(names(&d), ["app.t g"]);
    assert!(d.err("CREATE TRIGGER IF NOT EXISTS g AFTER INSERT ON u FOR EACH ROW UPDATE t SET a = 1").starts_with("Trigger 'app'.'g' already exists on a different table."));
    d.ok("CREATE TRIGGER G AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1");
    d.ok("CREATE TRIGGER other.g AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1");
    assert_eq!(names(&d), ["app.t g", "app.t G", "other.t g"]);
    assert_eq!(d.err("CREATE TRIGGER h AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = NEW.nope"), "Unknown column 'nope' in 'NEW'");
    assert_eq!(d.err("DROP TRIGGER nope"), "Trigger does not exist");
    d.ok("DROP TRIGGER IF EXISTS nope");
    d.ok("DROP TRIGGER g");
    assert_eq!(names(&d), ["app.t G", "other.t g"]);
}

#[test]
fn they_go_where_their_table_goes() {
    let d = db();
    d.ok("CREATE TRIGGER g AFTER UPDATE ON t FOR EACH ROW UPDATE w SET a = 1");
    d.ok("CREATE TRIGGER h AFTER UPDATE ON u FOR EACH ROW UPDATE w SET a = 1");
    // Two tables change places.
    d.ok("RENAME TABLE t TO x, u TO t, x TO u");
    assert_eq!(names(&d), ["app.t h", "app.u g"]);
    assert!(show_create("g", &d.cat(), &d.s).unwrap()[2].to_text().unwrap().contains(" ON `u` "));
    d.ok("ALTER TABLE u RENAME TO v");
    d.ok("ALTER TABLE v ADD COLUMN more INT");
    assert_eq!(names(&d), ["app.t h", "app.v g"]);
    for sql in ["RENAME TABLE v TO other.v", "ALTER TABLE v RENAME other.v", "RENAME TABLE v TO y, y TO other.v"] {
        assert_eq!(d.err(sql), "Trigger in wrong schema");
    }
    // Not what they read, and one with them made anew has none.
    d.ok("DROP TABLE w");
    d.ok("CREATE TABLE like_t LIKE t");
    assert_eq!(names(&d), ["app.t h", "app.v g"]);
    d.ok("DROP TABLE v");
    d.ok("CREATE TABLE v (id INT PRIMARY KEY)");
    assert_eq!(names(&d), ["app.t h"]);
    d.ok("DROP DATABASE app");
    assert!(names(&d).is_empty());
    assert!(!d.data().keys().any(|k| k.starts_with(&view_key(""))));
}

/// What a version before this makes of an entry: none reads its catalog.
#[test]
fn an_older_version_cannot_pass_over_one() {
    let d = db();
    d.ok("CREATE VIEW v AS SELECT id FROM t");
    d.ok("CREATE TRIGGER g AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1");
    let start = view_key("");
    let own: Vec<_> = d.data().into_iter().filter(|(k, _)| k.starts_with(&start)).collect();
    assert_eq!(own.len(), 2, "both among the views");
    let (k, v) = own.iter().find(|(k, _)| is_one(&String::from_utf8_lossy(&k[start.len()..]))).unwrap();
    // (`View::decode` of 0.1.3 knows 2 and 3.)
    assert!(crate::views::View::decode("app.x", v).unwrap_err().contains("of another version") && ![2, 3].contains(&v[0]));
    let c = d.cat();
    assert_eq!((c.views.len(), c.triggers.len()), (1, 1));
    // One of a later version, cut short or damaged stops this one as well.
    for bad in [vec![b'T', 2], v[..v.len() - 1].to_vec(), [v.as_slice(), b"x"].concat(), vec![], vec![b'T', 1, 0, 9, 0, 0, 0, 1]] {
        d.put(k.clone(), bad);
        assert!(Catalog::load(&d).is_err());
    }
}

/// (MySQL: 1465. After one on `grants` every GRANT failed.)
#[test]
fn none_on_a_system_table() {
    let d = db();
    d.ok("CREATE TABLE nadb_system.t (user VARCHAR(80) PRIMARY KEY)");
    assert_eq!(d.err("CREATE TRIGGER nadb_system.g AFTER INSERT ON nadb_system.t FOR EACH ROW UPDATE app.u SET a = 1"), "Triggers can not be created on system tables");
}

#[test]
fn who_may_make_and_see_them() {
    use crate::access::check;
    let d = db();
    d.ok("CREATE TRIGGER g AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1");
    let access = |grants: &[(&str, &str, &str)]| Access { who: ("ann".into(), "%".into()), admin: grants.iter().any(|g| g.2.contains("CREATE USER")), grants: grants.iter().map(|g| (g.0.into(), g.1.into(), g.2.split(',').map(String::from).collect())).collect(), ..Access::default() };
    let cat = d.cat();
    let ask = |a: &Access, sql: &str| check(&Db::stmt(sql), &cat, &cat.acl, &d.s, a).map_err(|e| (e.code, e.text));
    let (make, drop, see) = ("CREATE TRIGGER h AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1", "DROP TRIGGER g", "SHOW CREATE TRIGGER g");
    let none = access(&[("app", "*", "SELECT,INSERT,UPDATE,DELETE,CREATE,DROP,ALTER")]);
    for sql in [make, drop] {
        assert_eq!(ask(&none, sql).unwrap_err(), (1142, "TRIGGER command denied to user 'ann'@'%' for table 't'".into()));
    }
    assert_eq!(ask(&none, see).unwrap_err().0, 1227);
    assert_eq!(ask(&none, "DROP TRIGGER nope"), Ok(()), "told when it runs");
    assert!(rows(&cat, Some(&none)).is_empty());
    let may = access(&[("app", "t", "TRIGGER")]);
    for sql in [make, drop, see, "CREATE DEFINER=ann@`%` TRIGGER h AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1", "SHOW TRIGGERS"] {
        assert_eq!(ask(&may, sql), Ok(()), "{}", sql);
    }
    assert_eq!(rows(&cat, Some(&may)).len(), 1);
    assert_eq!(ask(&may, "CREATE TRIGGER h AFTER UPDATE ON u FOR EACH ROW UPDATE t SET a = 1").unwrap_err().0, 1142);
    let other = "CREATE DEFINER=root@`%` TRIGGER h AFTER UPDATE ON t FOR EACH ROW UPDATE u SET a = 1";
    assert_eq!(ask(&may, other).unwrap_err().0, 1227, "another's rights");
    assert_eq!(ask(&access(&[("app", "t", "TRIGGER"), ("*", "*", "CREATE USER")]), other), Ok(()));
}

/// FOLLOWS and PRECEDES: next to the other, and the rest keep their order.
#[test]
fn a_trigger_takes_the_place_it_names() {
    let d = db();
    let make = |n: &str, when: &str, place: &str| format!("CREATE TRIGGER {n} {when} UPDATE ON t FOR EACH ROW {place} UPDATE u SET a = 1");
    for (n, place) in [("a", ""), ("b", ""), ("c", "PRECEDES a"), ("e", "FOLLOWS A"), ("f", "FOLLOWS b"), ("g", "")] {
        d.ok(&make(n, "AFTER", place));
    }
    d.ok(&make("first", "BEFORE", ""));
    d.ok(&make("h", "AFTER", "PRECEDES c"));
    assert_eq!(names(&d), ["app.t first", "app.t h", "app.t c", "app.t a", "app.t e", "app.t b", "app.t f", "app.t g"]);
    for (when, other) in [("AFTER", "nope"), ("AFTER", "first"), ("BEFORE", "a")] {
        assert_eq!(d.err(&make("x", when, &format!("FOLLOWS {other}"))), format!("Referenced trigger '{other}' for the given action time and event type does not exist."));
    }
}
