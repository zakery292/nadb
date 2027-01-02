//! `nadb restore` of dumps that hold more than tables and rows.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DUMP: &str = "/*!50503 SET NAMES utf8mb4 */;
DROP TABLE IF EXISTS `log`;
CREATE TABLE `log` (`id` int NOT NULL, `s` varchar(20) DEFAULT (_latin1'\u{1}'), PRIMARY KEY (`id`), CONSTRAINT `c` CHECK ((`s` <> _utf8mb4'x')));
INSERT INTO `log` VALUES (1,'real');
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `trg` BEFORE INSERT ON `log` FOR EACH ROW BEGIN SET NEW.s = 'b'; END */;;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `noted` AFTER UPDATE ON `log` FOR EACH ROW BEGIN
  /* it's a note */
  INSERT INTO log VALUES (98,'noted');
  INSERT INTO log VALUES (99,'noted');
  DROP TABLE IF EXISTS keep;
END */;;
DELIMITER ;
CREATE TABLE `Parts` (`id` int NOT NULL, PRIMARY KEY (`id`))
/*!50100 PARTITION BY HASH (`id`)
PARTITIONS 4 */;
INSERT INTO `Parts` VALUES (1),(2);
CREATE TABLE `odd` (`x` int GENERATED ALWAYS AS ((`y` + 1)) VIRTUAL, `y` int NOT NULL, PRIMARY KEY (`y`));
INSERT INTO `odd` (`y`) VALUES (,1);
--
-- Dumping routines for database 'a'
--
DELIMITER ;;
CREATE DEFINER=`root`@`%` PROCEDURE `pc`()
BEGIN
  INSERT INTO log VALUES (99,'only when called');
  DROP TABLE IF EXISTS keep;
END ;;
CREATE DEFINER=`root`@`%` FUNCTION `fc`() RETURNS int
BEGIN
  INSERT INTO log VALUES (99,'only when asked');
  DROP TABLE IF EXISTS keep;
  RETURN 1;
END ;;
DELIMITER ;
";

type Run<'a> = &'a dyn Fn(&[&str]) -> (bool, String);

/// A node of its own; database `a` of it has the table `keep`.
fn with_node(name: &str, test: impl Fn(Run, &std::path::Path)) {
    let dir = std::env::temp_dir().join(format!("nadb-restore-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = common::ports(2);
    let nadb = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nadb"));
        c.args(args).env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1])).env_remove("NADB_KEY_FILE");
        c
    };
    let mut node = nadb(&["serve", "--new-cluster", "--id", "0", "--dir"]).arg(dir.join("data")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let run = |args: &[&str]| {
        let out = nadb(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let until = Instant::now() + Duration::from_secs(30);
        while !run(&["sql", "CREATE TABLE IF NOT EXISTS keep (a INT PRIMARY KEY, b INT)", "--db", "a"]).1.contains("\"ok\":true") {
            assert!(Instant::now() < until, "no Peacekeeper");
            std::thread::sleep(Duration::from_millis(200));
        }
        test(&run, &dir);
    }));
    let _ = node.kill();
    let _ = node.wait();
    let _ = std::fs::remove_dir_all(&dir);
    result.unwrap();
}

/// The body of the procedure was run: row 99 was there and counted as equal,
/// and the table `keep` was gone. So was that of a trigger, which mysqldump
/// writes without being told to, from the end of a comment in it.
#[test]
fn a_dump_with_a_routine_a_trigger_and_partitions() {
    with_node("routine", |run, dir| {
        // (A byte of latin1 as mysqldump writes it: \u{1} above.)
        let bytes: Vec<u8> = DUMP.bytes().map(|b| if b == 1 { 0xE9 } else { b }).collect();
        let file = dir.join("dump.sql");
        std::fs::write(&file, bytes).unwrap();
        let (ok, said) = run(&["restore", file.to_str().unwrap(), "--db", "a"]);
        assert!(!ok, "{}", said);
        for want in ["1 procedures ", "function fc of the dump not made", "trigger noted (AFTER UPDATE on log) of the dump not made: Explicit or implicit commit is not allowed", "1 triggers ", "NOT CREATED: partitions are not supported", "1 of 3 tables restored"] {
            assert!(said.contains(want), "{}: {}", want, said);
        }
        assert!(said.lines().any(|l| l.starts_with("odd ") && l.contains(" NO ") && l.contains("1 failed statement")), "{}", said);
        assert!(said.lines().any(|l| l.starts_with("Parts ") && l.contains("NOT CREATED")), "{}", said);
        // (The one that could be made runs from now on, and not for the dump's own row.)
        run(&["sql", "INSERT INTO log (id) VALUES (3)", "--db", "a"]);
        let (_, rows) = run(&["sql", "SELECT id, s FROM log ORDER BY id", "--db", "a"]);
        assert!(rows.contains("\"real\"") && rows.contains("\"b\""), "{}", rows);
        run(&["sql", "DROP TRIGGER trg", "--db", "a"]);
        run(&["sql", "INSERT INTO log (id) VALUES (2)", "--db", "a"]);
        let (_, rows) = run(&["sql", "SELECT id, HEX(s) FROM log ORDER BY id", "--db", "a"]);
        assert!(rows.contains("C3A9") && !rows.contains("98") && !rows.contains("99"), "{}", rows);
        assert!(run(&["sql", "SELECT COUNT(*) FROM keep", "--db", "a"]).1.contains("\"ok\":true"));

        // Characters in another set than UTF-8, and it says so.
        std::fs::write(&file, b"/*!50503 SET NAMES latin1 */;\nCREATE TABLE l (a INT PRIMARY KEY, s TEXT);\nINSERT INTO l VALUES (1,'\xe9');\n").unwrap();
        let (ok, said) = run(&["restore", file.to_str().unwrap(), "--db", "b"]);
        assert!(!ok && said.contains("--default-character-set=utf8mb4"), "{}", said);
    });
}

/// The triggers of a dump are made after its rows, each in its own sql_mode and
/// in the order of the file; one that cannot be as in the dump is told.
#[test]
fn the_triggers_of_a_dump() {
    let made = "DROP TABLE IF EXISTS m;\nCREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9));\nINSERT INTO m VALUES (1,'x');\n";
    let t = |name: &str, rest: &str| format!("/*!50032 DROP TRIGGER IF EXISTS {name} */;;\n/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `{name}` BEFORE INSERT ON `m` FOR EACH ROW {rest} */;;\n");
    let add = |c: &str| format!("SET NEW.v = CONCAT(NEW.v, '{c}')");
    let two = format!("{made}DELIMITER ;;\nSET sql_mode='NO_ENGINE_SUBSTITUTION';;\n{}SET sql_mode='';;\n{}DELIMITER ;\n", t("z", &add("1")), t("b", &add("2")));
    with_node("triggers", |run, dir| {
        for args in [&[][..], &[], &["--verify-only"]] {
            let (ok, out) = restore(run, dir, two.as_bytes(), args);
            assert!(ok && out.contains("    2 triggers "), "{out}");
        }
        let modes = run(&["sql", "SELECT TRIGGER_NAME, SQL_MODE FROM information_schema.TRIGGERS ORDER BY ACTION_ORDER", "--db", "a"]).1;
        assert!(modes.contains(r#"[["z","NO_ENGINE_SUBSTITUTION"],["b",""]]"#), "{modes}");
        run(&["sql", "INSERT INTO m VALUES (2,'y')", "--db", "a"]);
        assert!(is(run, "1:x,2:y12"), "{}", rows(run));
        // One gone, then with another sql_mode.
        run(&["sql", "DELETE FROM m WHERE a = 2", "--db", "a"]);
        run(&["sql", "DROP TRIGGER z", "--db", "a"]);
        let (ok, out) = restore(run, dir, two.as_bytes(), &["--verify-only"]);
        assert!(!ok && out.contains("trigger z on m: it is not there"), "{out}");
        run(&["sql", "CREATE TRIGGER z BEFORE INSERT ON m FOR EACH ROW SET NEW.v = CONCAT(NEW.v, '1')", "--db", "a"]);
        let (ok, out) = restore(run, dir, two.as_bytes(), &["--verify-only"]);
        assert!(!ok && out.contains("trigger z on m: it is not the one the dump defines"), "its sql_mode: {out}");
        let cases = [
            (format!("{two}INSERT INTO m VALUES (3,'late');\n"), "rows of m come after a trigger of it"),
            (format!("{made}DELIMITER ;;\n{}DELIMITER ;\n", t("w", "BEGIN WHILE 1 DO SET NEW.v = 1; END WHILE; END")), "trigger w (BEFORE INSERT on m) of the dump not made: nadb does not run WHILE"),
            (format!("{made}DELIMITER ;;\n{}DELIMITER ;\n", t("n", "SET NEW.nope = 1")), "trigger n on m: Unknown column 'nope' in 'NEW'"),
            (format!("{made}DELIMITER ;;\nSET sql_mode='NO_BACKSLASH_ESCAPES';;\n{}DELIMITER ;\n", t("e", &add("e"))), "NO_BACKSLASH_ESCAPES, which nadb does not run"),
        ];
        for (sql, said) in cases {
            let (ok, out) = restore(run, dir, sql.as_bytes(), &[]);
            assert!(!ok && out.contains(said), "{said}: {out}");
        }
    });
}

/// A trigger written in PIPES_AS_CONCAT or ANSI: kept in the file's own words
/// (`||` was stored as a mark of nadb's own, which no server can load).
#[test]
fn a_trigger_of_a_dump_in_another_mode_is_kept_as_written() {
    let body = r#"SET NEW."v" = NEW.v || 'q'"#;
    let sql = format!("CREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9));\nDELIMITER ;;\nSET sql_mode='PIPES_AS_CONCAT';;\n/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER p BEFORE INSERT ON m FOR EACH ROW SET NEW.v = NEW.v || 'q' */;;\nSET sql_mode='ANSI';;\n/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER p2 BEFORE INSERT ON m FOR EACH ROW {body} */;;\nDELIMITER ;\n");
    with_node("modes", |run, dir| {
        for args in [&[][..], &["--verify-only"]] {
            let (ok, out) = restore(run, dir, sql.as_bytes(), args);
            assert!(ok && out.contains("    2 triggers "), "{out}");
        }
        let have = run(&["sql", "SELECT ACTION_STATEMENT FROM information_schema.TRIGGERS ORDER BY ACTION_ORDER", "--db", "a"]).1;
        assert!(have.contains(r#"[["SET NEW.v = NEW.v || 'q'"],["SET NEW.\"v\" = NEW.v || 'q'"]]"#), "{have}");
        run(&["sql", "INSERT INTO m VALUES (1,'x')", "--db", "a"]);
        assert!(is(run, "1:xqq"), "{}", rows(run));
    });
}

/// What the file does with its triggers besides making them.
#[test]
fn the_triggers_of_a_dump_and_what_is_told_of_them() {
    let t = |name: &str, on: &str| format!("CREATE TRIGGER `{name}` BEFORE INSERT ON `{on}` FOR EACH ROW SET NEW.v = CONCAT(NEW.v, 'q');\n");
    let made = "DROP TABLE IF EXISTS m;\nCREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9));\n";
    let p = t("p", "m");
    // (Name, file, ends well, triggers right, what is said, what is not.)
    let cases: &[(&str, String, bool, usize, &str, &str)] = &[
        ("dropped", format!("{made}{p}DROP TRIGGER p;\n"), true, 0, "", "trigger p"),
        ("dropped and made", format!("{made}{p}DROP TRIGGER p;\n{p}"), true, 1, "", "not made"),
        ("one nadb refuses, dropped", format!("{made}CREATE TRIGGER w BEFORE INSERT ON m FOR EACH ROW CALL x();\nDROP TRIGGER w;\n"), true, 0, "", "trigger w"),
        ("dropped with its database", format!("{made}{p}DROP TRIGGER src.p;\n"), false, 1, "trigger src.p of the dump not made: its DROP names a database", ""),
        ("collation", format!("{made}SET @c=@@collation_connection, collation_connection=utf8mb4_unicode_ci;\n{p}SET collation_connection=@c;\n{}", t("r", "m")), true, 2, "written with collation_connection utf8mb4_unicode_ci: p. ", "_ci: p, r"),
        ("collation of NAMES", format!("{made}SET NAMES utf8mb4 COLLATE utf8mb4_bin;\n{p}SET NAMES utf8mb4;\n{}", t("r", "m")), true, 2, "written with collation_connection utf8mb4_bin: p. ", "_bin: p, r"),
        ("dots", format!("{made}{}{}", t("d.t", "m"), t("d.u", "m")), true, 2, "", "another order"),
        ("dots, late", format!("DROP TABLE IF EXISTS `m.x`;\n{}{}INSERT INTO `m.x` VALUES (1,'a');\n", made.replace(" m ", " `m.x` ").replace(" m;", " `m.x`;"), t("d.t", "m.x")), false, 1, "rows of m.x come after a trigger of it", "\u{2}"),
        ("old table", format!("DROP TABLE IF EXISTS m;\nCREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9)) PARTITION BY HASH (a);\n{p}"), false, 0, "trigger p not made: m is not the table that the dump makes", "→ as in the dump"),
    ];
    with_node("told", |run, dir| {
        let mut bad = Vec::new();
        for (name, sql, good, right, said, not) in cases {
            run(&["sql", "DROP TABLE IF EXISTS m", "--db", "a"]);
            run(&["sql", "CREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9), old INT)", "--db", "a"]);
            let (ok, out) = restore(run, dir, sql.as_bytes(), &[]);
            let there = run(&["sql", "SELECT COUNT(*) FROM information_schema.TRIGGERS", "--db", "a"]).1;
            let told = if *right > 0 { out.contains(&format!("{right} triggers  ")) } else { !out.contains(" triggers  ") };
            if ok != *good || !told || !(there.contains(&format!("[[{right}]]")) || there.contains(&format!("[[\"{right}\"]]"))) || !out.contains(said) || !not.is_empty() && out.contains(not) {
                bad.push(format!("{name}: ended {ok}, there are {there}, said {out}"));
            }
            run(&["sql", "DROP TABLE IF EXISTS `m.x`", "--db", "a"]);
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    });
}

/// The functions of a dump taken with `--routines`, as mysqldump writes them:
/// before the view that calls one, in the order of their names (one calls a
/// later one), and the one that writes is told.
#[test]
fn the_functions_of_a_dump() {
    let dump = "CREATE TABLE `t` (`id` int NOT NULL, `a` int DEFAULT NULL, PRIMARY KEY (`id`));
INSERT INTO `t` VALUES (1,1),(2,20);
/*!50001 CREATE VIEW `v` AS SELECT
 1 AS `id`,
 1 AS `x`*/;
--
-- Dumping routines for database 'a'
--
/*!50003 DROP FUNCTION IF EXISTS `b_twice` */;
/*!50003 SET @saved_sql_mode       = @@sql_mode */ ;
/*!50003 SET sql_mode              = 'NO_ENGINE_SUBSTITUTION' */ ;
DELIMITER ;;
CREATE DEFINER=`root`@`%` FUNCTION `b_twice`(k INT) RETURNS int
    DETERMINISTIC
RETURN c_plus(c_plus(k)) ;;
DELIMITER ;
/*!50003 SET sql_mode              = @saved_sql_mode */ ;
/*!50003 DROP FUNCTION IF EXISTS `c_plus` */;
DELIMITER ;;
CREATE DEFINER=`root`@`%` FUNCTION `c_plus`(k INT) RETURNS int
    NO SQL
    COMMENT 'it''s; one'
BEGIN
  /* not the end; */
  DECLARE r INT DEFAULT k;
  SET r = r + 1;
  RETURN r;
END ;;
CREATE DEFINER=`root`@`%` FUNCTION `d_writes`() RETURNS int
BEGIN
  INSERT INTO t VALUES (99,99);
  RETURN 1;
END ;;
CREATE DEFINER=`root`@`%` PROCEDURE `p`()
SELECT c_plus(1) ;;
DELIMITER ;
/*!50001 DROP VIEW IF EXISTS `v`*/;
/*!50001 CREATE ALGORITHM=UNDEFINED */
/*!50013 DEFINER=`root`@`%` SQL SECURITY DEFINER */
/*!50001 VIEW `v` AS select `t`.`id` AS `id`,`b_twice`(`t`.`a`) AS `x` from `t` */;
";
    with_node("functions", |run, dir| {
        let file = dir.join("dump.sql");
        for (text, good) in [(dump.to_string(), false), (dump.replace("  INSERT INTO t VALUES (99,99);\n", ""), true)] {
            std::fs::write(&file, text).unwrap();
            run(&["sql", "DROP TABLE IF EXISTS t", "--db", "a"]);
            let (ok, said) = run(&["restore", file.to_str().unwrap(), "--db", "a"]);
            assert_eq!(ok, good, "{}", said);
            assert!(said.contains("1 views ") && said.contains("1 procedures ") && said.contains(if good { "3 stored functions " } else { "2 stored functions " }), "{}", said);
            assert_eq!(said.contains("function d_writes of the dump not made: nadb does not run INSERT"), !good, "{}", said);
            let (_, rows) = run(&["sql", "SELECT id, x FROM v ORDER BY id", "--db", "a"]);
            assert!(rows.contains('3') && rows.contains("22") && !rows.contains("99"), "{}", rows);
            let (_, rows) = run(&["sql", "SHOW CREATE FUNCTION b_twice", "--db", "a"]);
            assert!(rows.contains("NO_ENGINE_SUBSTITUTION") && !rows.contains("STRICT_TRANS_TABLES"), "{}", rows);
            for sql in ["DROP VIEW v", "DROP FUNCTION b_twice", "DROP FUNCTION c_plus", "DROP PROCEDURE p"] {
                run(&["sql", sql, "--db", "a"]);
            }
        }
    });
}

/// Whatever a file holds: no piece of a routine is run, nothing is dropped
/// or filled that the file does not make, and what was not read is told.
#[test]
fn a_file_is_run_only_as_far_as_it_is_understood() {
    let body = "CREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  INSERT INTO m VALUES (9,90);\n  DROP TABLE keep;\nEND";
    let function = body.replace("PROCEDURE p()", "FUNCTION p() RETURNS INT");
    let made = "CREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9));\nINSERT INTO m VALUES (1,'x');\n";
    // (The file, does it end well, what is said, the rows of m.)
    let cases: &[(&str, String, bool, &[&str], &str)] = &[
        ("mark", format!("\u{feff}DELIMITER $$\n{}$$\nDELIMITER ;\n{}", body, made), true, &["1 procedures ", "1 of 1 tables"], "1:x"),
        ("function", format!("\u{feff}DELIMITER $$\n{}$$\nDELIMITER ;\n{}", function, made), false, &["function p of the dump not made: No RETURN found in FUNCTION p", "1 of 1 tables"], "1:x"),
        ("comment", format!("DELIMITER $$ -- comment\n{}$$\nDELIMITER ;\n{}", body, made), true, &["1 procedures ", "1 of 1 tables"], "1:x"),
        ("label", format!("DELIMITER $$\nCREATE PROCEDURE lab() BEGIN l: LOOP LEAVE l; END LOOP l; END$$\nDELIMITER ;\n{}", made), true, &["1 procedures ", "1 of 1 tables"], "1:x"),
        ("semicolon", format!("{}{};\n\n", made, body), false, &["STOPPED at line 3", "Lines 3 to 9 of the file were not read", "NOT at parity (lines 3 to 9 not read"], "1:x"),
        ("late mark", format!("{}\u{feff}DELIMITER $$\n{}$$\n", made, body), false, &["STOPPED at line 3"], "1:x"),
        ("never ends", format!("{}DELIMITER $$\n{}\nDELIMITER ;\n", made, body), false, &["STOPPED at line 4", "not read"], "1:x"),
        ("piece", format!("{}END;\nINSERT INTO m VALUES (2,'y');\n", made), false, &["STOPPED at line 3"], "1:x"),
        ("others", format!("DROP TABLE IF EXISTS keep;\n{}INSERT INTO keep VALUES (1,1);\nUPDATE m SET v='z';\nCREATE TABLE n AS SELECT 1;\n", made), false, &["DROP TABLE keep not run", "--into-existing", "UPDATE m SET", "CREATE TABLE n AS"], "1:x"),
        ("plain", format!("DROP TABLE IF EXISTS m;\n{}", made), true, &["1 of 1 tables", "was not asked"], "1:x"),
        ("backslash", "CREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9));\nSET @o=@@sql_mode, sql_mode='NO_BACKSLASH_ESCAPES';\nINSERT INTO m VALUES (1,'a\\b'),(2,'\\');\nSET sql_mode=@o;\nINSERT INTO m VALUES (3,'\\\\');\n".into(), true, &["1 of 1 tables"], "1:a\\b,2:\\,3:\\"),
        ("ansi", "SET sql_mode='ANSI_QUOTES';\nCREATE TABLE \"m\" (\"a\" INT PRIMARY KEY, v VARCHAR(9));\nINSERT INTO \"m\" VALUES (1,'\"');\n".into(), true, &["1 of 1 tables"], "1:\""),
        ("mode", "SET sql_mode='HIGH_NOT_PRECEDENCE';\nCREATE TABLE m (a INT PRIMARY KEY, v VARCHAR(9));\n".into(), false, &["STOPPED at line 2", "HIGH_NOT_PRECEDENCE"], ""),
        ("zone", format!("SET time_zone='+02:00';\n{}", made), false, &["time_zone +02:00"], ""),
        ("setting", format!("{}SET insert_id=5;\nINSERT INTO m VALUES (2,'y');\n", made), false, &["STOPPED at line 3", "SET insert_id"], "1:x"),
    ];
    with_node("cases", |run, dir| {
        // (All of them, not the first only: each stands for a fault.)
        let mut bad = Vec::new();
        for (name, sql, good, said, want) in cases {
            run(&["sql", "DROP PROCEDURE IF EXISTS p", "--db", "a"]);
            run(&["sql", "DROP TABLE IF EXISTS m", "--db", "a"]);
            run(&["sql", "CREATE TABLE IF NOT EXISTS keep (a INT PRIMARY KEY, b INT)", "--db", "a"]);
            run(&["sql", "DELETE FROM keep", "--db", "a"]);
            let (ok, out) = restore(run, dir, sql.as_bytes(), &[]);
            let kept = run(&["sql", "SELECT COUNT(*) FROM keep", "--db", "a"]).1;
            if ok != *good || !said.iter().all(|s| out.contains(s)) {
                bad.push(format!("{}: ended {}, said {}", name, ok, out));
            }
            if !is(run, want) || !(kept.contains("[[0]]") || kept.contains("[[\"0\"]]")) {
                bad.push(format!("{}: WRONG ROWS, m {} keep {}", name, rows(run), kept));
            }
        }
        // UTF-16, by its name.
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain("SELECT 1;".bytes().flat_map(|b| [b, 0])).collect();
        let (ok, out) = restore(run, dir, &wide, &[]);
        if ok || !out.contains("UTF-16") {
            bad.push(format!("utf-16: {}", out));
        }
        assert!(bad.is_empty(), "{} bad\n{}", bad.len(), bad.join("\n"));
    });
}

/// What the file does not commit MySQL drops; a dump cut off looks like that.
#[test]
fn rows_that_the_file_does_not_commit_are_told() {
    let made = "DROP TABLE IF EXISTS m;\nCREATE TABLE m (a INT PRIMARY KEY, v INT);\n";
    // (What follows `made`; the lines that are not committed, if any.)
    let cases: &[(&str, &[&str])] = &[
        ("SET autocommit=0;\nINSERT INTO m VALUES (1,7);\n", &["lines 4 to 4"]),
        ("SET autocommit=0;\nINSERT INTO m VALUES (1,7);\nCOMMIT;\nINSERT INTO m\nVALUES (2,7);\nINSERT INTO m VALUES (3,7);\n", &["lines 6 to 8"]),
        ("BEGIN;\nINSERT INTO m VALUES (1,7);\nROLLBACK;\nINSERT INTO m VALUES (2,7);\n", &["lines 4 to 4"]),
        ("SET autocommit=0;\nINSERT INTO m VALUES (1,7);\nROLLBACK;\nINSERT INTO m VALUES (2,7);\n", &["lines 4 to 4", "lines 6 to 6"]),
        ("START TRANSACTION;\nINSERT INTO m VALUES (1,7);\nUNLOCK TABLES;\nSET autocommit=1;\n", &["lines 4 to 4"]),
        ("BEGIN;\nINSERT INTO m VALUES (1,7);\nEND;\n", &["lines 4 to 4"]),
        ("BEGIN;\nINSERT INTO m VALUES (1,7);\nCOMMIT;\nROLLBACK;\n", &[]),
        ("SET autocommit=0;\nINSERT INTO m VALUES (1,7);\nSET autocommit=1;\n", &[]),
        ("SET @a=@@autocommit, autocommit=0;\nINSERT INTO m VALUES (1,7);\nSET autocommit=@a;\nINSERT INTO m VALUES (2,7);\n", &[]),
        ("BEGIN;\nINSERT INTO m VALUES (1,7);\nBEGIN;\n", &[]),
        ("BEGIN;\nINSERT INTO m VALUES (1,7);\n/*!40000 ALTER TABLE m ENABLE KEYS */;\n", &[]),
        ("LOCK TABLES m WRITE;\nset autocommit=0;\nINSERT INTO m VALUES (1,7);\nUNLOCK TABLES;\n", &[]),
        ("BEGIN;\nINSERT INTO m VALUES (1,7);\nDROP TABLE IF EXISTS n;\nCREATE TABLE n (a INT);\n", &[]),
    ];
    with_node("commits", |run, dir| {
        let mut bad = Vec::new();
        for (sql, lines) in cases {
            let (ok, out) = restore(run, dir, format!("{}{}", made, sql).as_bytes(), &[]);
            let told = out.matches("MySQL would not keep them").count();
            if ok != lines.is_empty() || told < lines.len() || lines.is_empty() && told > 0 || !lines.iter().all(|l| out.contains(&format!("{}: ", l))) {
                bad.push(format!("{}: ended {}, said {}", sql, ok, out));
            }
        }
        // Cut off between two statements, by mysqldump's own first and last line.
        let head = "-- MySQL dump 10.13  Distrib 8.0.46, for Linux (x86_64)\n--\n";
        for (sql, whole) in [(format!("{}{}", head, made), false), (format!("{}{}-- Dump completed on 2026-12-29  5:00:00\n", head, made), true), (format!("{}{}-- Dump completed\n{}{}", head, made, head, made.replace(" m", " n")), false), (made.to_string(), true)] {
            let (ok, out) = restore(run, dir, sql.as_bytes(), &[]);
            if !ok || out.contains("remark: the file has no line \"-- Dump completed\"") == whole {
                bad.push(format!("{}: ended {}, said {}", sql, ok, out));
            }
        }
        assert!(bad.is_empty(), "{} bad\n{}", bad.len(), bad.join("\n"));
    });
}

/// The DROP of a table whose CREATE is refused took it away before (P552).
#[test]
fn a_table_is_not_dropped_for_one_that_cannot_be_made() {
    with_node("guard", |run, dir| {
        for create in ["a INT DEFAULT 'x'", "a INT, a INT", "a INT, KEY (b)", "a INT, CHECK (b > 1)", "a VARCHAR(3) DEFAULT 'long'", "a INT COLLATE nowhere_ci"] {
            run(&["sql", "INSERT IGNORE INTO keep VALUES (1,1)", "--db", "a"]);
            let (ok, out) = restore(run, dir, format!("DROP TABLE IF EXISTS keep;\nCREATE TABLE keep ({});\n", create).as_bytes(), &[]);
            let n = run(&["sql", "SELECT CONCAT('n', COUNT(*), b) FROM keep GROUP BY b", "--db", "a"]).1;
            assert!(!ok && n.contains("n11"), "{}: {} {}", create, n, out);
        }
    });
}

/// What only the other tables can say: the CREATE is asked of the catalog,
/// and the old table goes in the same change or not at all.
#[test]
fn the_old_table_goes_only_when_the_new_one_is_there() {
    with_node("swap", |run, dir| {
        let sql = |s: &str| run(&["sql", s, "--db", "a"]).1;
        let kept = || sql("SELECT CONCAT('n', COUNT(*), b) FROM keep GROUP BY b").contains("n11");
        sql("INSERT IGNORE INTO keep VALUES (1,1)");
        sql("CREATE TABLE pa (a INT PRIMARY KEY, s VARCHAR(5))");
        let key = |of: &str| format!("DROP TABLE IF EXISTS keep;\nCREATE TABLE keep (a INT PRIMARY KEY, b INT, CONSTRAINT f FOREIGN KEY (b) REFERENCES {});\n", of);
        let after = format!("{}CREATE TABLE late (a INT PRIMARY KEY);\n", key("late (a)"));
        for (what, dump) in [("no table", key("absent (a)")), ("no column", key("pa (x)")), ("another type", key("pa (s)")), ("made later", after)] {
            let (ok, out) = restore(run, dir, dump.as_bytes(), &[]);
            assert!(!ok && kept() && out.contains("what had this name before is left as it was"), "{}: {}", what, out);
        }
        // One that others refer to: neither goes with the checks on, both do
        // with them off, and the new one is empty but for the file's rows.
        sql("CREATE TABLE child (a INT, CONSTRAINT c FOREIGN KEY (a) REFERENCES keep (a))");
        let new = "DROP TABLE IF EXISTS keep;\nCREATE TABLE keep (a INT PRIMARY KEY, b INT, c INT);\nINSERT INTO keep VALUES (7,8,9);\n";
        let (ok, out) = restore(run, dir, new.as_bytes(), &[]);
        assert!(!ok && kept() && out.contains("Cannot drop table"), "{}", out);
        let (ok, out) = restore(run, dir, format!("SET FOREIGN_KEY_CHECKS=0;\n{}", new).as_bytes(), &[]);
        assert!(ok && sql("SELECT GROUP_CONCAT(a, b, c) FROM keep").contains("\"789\""), "{}", out);
        // A view, and each in the place of the other.
        sql("CREATE VIEW v AS SELECT 5 AS x");
        let (ok, out) = restore(run, dir, b"DROP VIEW IF EXISTS v;\nCREATE VIEW v AS SELECT nothing FROM pa;\n", &[]);
        assert!(!ok && sql("SELECT CONCAT('x', x) FROM v").contains("x5") && out.contains("left as it was"), "{}", out);
        let (ok, out) = restore(run, dir, b"DROP TABLE IF EXISTS v;\nCREATE TABLE v (a INT PRIMARY KEY);\n", &[]);
        assert!(!ok && sql("SELECT CONCAT('x', x) FROM v").contains("x5"), "a view is no table: {}", out);
        let (ok, out) = restore(run, dir, b"DROP VIEW IF EXISTS v;\nCREATE TABLE v (a INT PRIMARY KEY);\nINSERT INTO v VALUES (3);\nDROP TABLE IF EXISTS pa;\nDROP VIEW IF EXISTS pa;\nCREATE VIEW pa AS SELECT 6 AS y;\n", &[]);
        assert!(ok && sql("SELECT CONCAT(a, y) FROM v, pa").contains("\"36\""), "{}", out);
        // (A CREATE by itself takes nobody's place.)
        assert!(sql("CREATE TABLE keep (a INT)").contains("already exists"));
    });
}

fn restore(run: Run, dir: &std::path::Path, sql: &[u8], more: &[&str]) -> (bool, String) {
    let file = dir.join("dump.sql");
    std::fs::write(&file, sql).unwrap();
    run(&[&["restore", file.to_str().unwrap(), "--db", "a"], more].concat())
}

fn rows(run: Run) -> String {
    run(&["sql", "SELECT GROUP_CONCAT(CONCAT(a,':',v) ORDER BY a) FROM m", "--db", "a"]).1
}

/// Are these the rows of `m`? ("": there is no such table.)
fn is(run: Run, want: &str) -> bool {
    let have = rows(run);
    if want.is_empty() { !have.contains("\"ok\":true") } else { have.contains(&format!("[[\"{}\"]]", want.replace('\\', "\\\\").replace('"', "\\\""))) }
}

#[test]
fn keys_are_checked_as_the_file_says_and_looked_at_in_the_end() {
    let keys = "CREATE TABLE pa (a INT PRIMARY KEY);\nCREATE TABLE m (a INT PRIMARY KEY, v INT, KEY k (v), CONSTRAINT f FOREIGN KEY (v) REFERENCES pa (a), CHECK (a < 5) NOT ENFORCED);\n";
    with_node("keys", |run, dir| {
        // A child without its parent: refused with the checks on; loaded with
        // them off as MySQL does, and told.
        let (ok, out) = restore(run, dir, format!("{}SET FOREIGN_KEY_CHECKS=1;\nINSERT INTO m VALUES (9,999);\n", keys).as_bytes(), &[]);
        assert!(!ok && out.contains("foreign key") && !is(run, "9:999"), "{}", out);
        let (ok, out) = restore(run, dir, format!("SET FOREIGN_KEY_CHECKS=0;\nDROP TABLE m, pa;\n{}INSERT INTO m VALUES (9,999);\n", keys).as_bytes(), &[]);
        assert!(ok && out.contains("remark: 1 of its rows in m (foreign key f (v): no such row in pa)") && out.contains("remark: 1 of its rows in m (CHECK") && is(run, "9:999"), "{}", out);
        // A UNIQUE key is checked whatever the file says, as in MySQL.
        let (ok, out) = restore(run, dir, b"DROP TABLE IF EXISTS u;\nCREATE TABLE u (a INT PRIMARY KEY, b INT, UNIQUE (b));\nSET UNIQUE_CHECKS=0;\nINSERT INTO u VALUES (1,1);\nINSERT INTO u VALUES (2,1);\n", &[]);
        assert!(!ok && out.contains("Duplicate entry"), "{}", out);
    });
}

/// A foreign key without a KEY of its own, as people write it: nadb adds the
/// index, as MySQL does, and that is no difference. Any other is.
#[test]
fn an_index_added_for_a_foreign_key_is_no_difference() {
    with_node("added", |run, dir| {
        let dump = "CREATE TABLE pa (a INT PRIMARY KEY);\nCREATE TABLE m (a INT PRIMARY KEY, v INT, w INT, CONSTRAINT f FOREIGN KEY (v) REFERENCES pa (a), FOREIGN KEY (w) REFERENCES pa (a));\nINSERT INTO m VALUES (1, NULL, NULL);\n";
        let (ok, out) = restore(run, dir, dump.as_bytes(), &[]);
        assert!(ok && out.contains("2 of 2 tables"), "{}", out);
        assert!(run(&["sql", "SHOW CREATE TABLE m", "--db", "a"]).1.contains("KEY `f` (`v`)"), "the index is there");
        // The file does not name the index: with it, it is the same table.
        for (change, same) in [("", true), ("ALTER TABLE m ADD KEY more (a, w)", false), ("ALTER TABLE m DROP KEY more", true), ("ALTER TABLE m RENAME INDEX f TO g", false)] {
            assert!(change.is_empty() || run(&["sql", change, "--db", "a"]).1.contains("\"ok\":true"), "{}", change);
            let (ok, out) = restore(run, dir, dump.as_bytes(), &["--verify-only"]);
            assert!(ok == same && out.contains("table definition differs") != same, "{}: {}", change, out);
        }
    });
}

/// TIMESTAMP and DATETIME, and rows for a table of somebody else.
#[test]
fn times_and_tables_of_others() {
    with_node("times", |run, dir| {
        // TIMESTAMP: the times are UTC, as the file says, whatever zone reads
        // them; a file that does not say so gets a remark.
        let times = "DROP TABLE IF EXISTS z;\nCREATE TABLE z (a INT PRIMARY KEY, t TIMESTAMP NULL, d DATETIME);\nINSERT INTO z VALUES (1,'2024-06-01 10:00:00','2024-06-01 12:00:00');\n";
        for (set, told) in [("SET TIME_ZONE='+00:00';\n", false), ("", true)] {
            let (ok, out) = restore(run, dir, format!("{}{}", set, times).as_bytes(), &[]);
            assert!(ok && out.contains("TIMESTAMP values of z were taken as UTC") == told, "{}", out);
            let got = run(&["sql", "SELECT UNIX_TIMESTAMP(t), CONCAT(d) FROM z", "--db", "a"]).1;
            assert!(got.contains("1717236000") && got.contains("2024-06-01 12:00:00"), "{}", got);
        }
        // Into tables of others only when told to.
        let more = b"INSERT INTO keep VALUES (1,1);\n";
        assert!(restore(run, dir, more, &[]).1.contains("--into-existing"));
        restore(run, dir, more, &["--into-existing"]);
        assert!(run(&["sql", "SELECT b FROM keep WHERE a = 1", "--db", "a"]).1.contains("\"ok\":true"));
        let n = run(&["sql", "SELECT COUNT(*) FROM keep", "--db", "a"]).1;
        assert!(n.contains("[[1]]") || n.contains("[[\"1\"]]"), "{}", n);
    });
}

#[test]
fn a_large_restore_and_an_index_copy_keep_all_the_rows() {
    with_node("publication", |run, dir| {
        let rows = (1..=12_000).map(|i| format!("({i},1)")).collect::<Vec<_>>().join(",");
        let dump = format!("DROP TABLE IF EXISTS keep;\nCREATE TABLE keep (a INT PRIMARY KEY, b INT);\nINSERT INTO keep VALUES {rows};\n");
        let (ok, out) = restore(run, dir, dump.as_bytes(), &[]);
        assert!(ok, "{out}");
        let sql = |s: &str| run(&["sql", s, "--db", "a"]);
        let (ok, out) = sql("ALTER TABLE keep ADD INDEX ix (b)");
        assert!(ok && out.contains("\"ok\":true"), "{out}");
        let (ok, out) = sql("SELECT CONCAT('kept', COUNT(*), '-', SUM(a)) FROM keep WHERE b=1");
        assert!(ok && out.contains("kept12000-72006000"), "{out}");
    });
}
