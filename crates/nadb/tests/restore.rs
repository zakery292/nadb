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
DELIMITER ;
";

/// The body of the procedure was run: row 99 was there and counted as equal,
/// and the table `keep` was gone. So was that of a trigger, which mysqldump
/// writes without being told to, from the end of a comment in it.
#[test]
fn a_dump_with_a_routine_a_trigger_and_partitions() {
    let dir = std::env::temp_dir().join(format!("nadb-restore-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = common::ports(2);
    let nadb = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nadb"));
        c.args(args).env("NADB_CLUSTER", format!("0=D@127.0.0.1:{}:{}", p[0], p[1])).env_remove("NADB_KEY_FILE");
        c
    };
    let mut node = nadb(&["serve", "--id", "0", "--dir"]).arg(dir.join("data")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let run = |args: &[&str]| {
        let out = nadb(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let until = Instant::now() + Duration::from_secs(30);
        while !run(&["sql", "CREATE TABLE IF NOT EXISTS keep (a INT PRIMARY KEY)", "--db", "a"]).1.contains("\"ok\":true") {
            assert!(Instant::now() < until, "no Peacekeeper");
            std::thread::sleep(Duration::from_millis(200));
        }
        // (A byte of latin1 as mysqldump writes it: \u{1} above.)
        let bytes: Vec<u8> = DUMP.bytes().map(|b| if b == 1 { 0xE9 } else { b }).collect();
        let file = dir.join("dump.sql");
        std::fs::write(&file, bytes).unwrap();
        let (ok, said) = run(&["restore", file.to_str().unwrap(), "--db", "a"]);
        assert!(!ok, "{}", said);
        for want in ["1 procedure of the dump not loaded, nadb has none: pc", "2 triggers of the dump not loaded, nadb has none: trg (BEFORE INSERT on log), noted (AFTER UPDATE on log)", "NOT CREATED: partitions are not supported", "1 of 3 tables restored"] {
            assert!(said.contains(want), "{}: {}", want, said);
        }
        assert!(said.lines().any(|l| l.starts_with("odd ") && l.contains(" NO ") && l.contains("1 failed statement")), "{}", said);
        assert!(said.lines().any(|l| l.starts_with("Parts ") && l.contains("NOT CREATED")), "{}", said);
        run(&["sql", "INSERT INTO log (id) VALUES (2)", "--db", "a"]);
        let (_, rows) = run(&["sql", "SELECT id, HEX(s) FROM log ORDER BY id", "--db", "a"]);
        assert!(rows.contains("C3A9") && !rows.contains("98") && !rows.contains("99"), "{}", rows);
        assert!(run(&["sql", "SELECT COUNT(*) FROM keep", "--db", "a"]).1.contains("\"ok\":true"));

        // Characters in another set than UTF-8, and it says so.
        std::fs::write(&file, b"/*!50503 SET NAMES latin1 */;\nCREATE TABLE l (a INT PRIMARY KEY, s TEXT);\nINSERT INTO l VALUES (1,'\xe9');\n").unwrap();
        let (ok, said) = run(&["restore", file.to_str().unwrap(), "--db", "b"]);
        assert!(!ok && said.contains("--default-character-set=utf8mb4"), "{}", said);
    }));
    let _ = node.kill();
    let _ = node.wait();
    let _ = std::fs::remove_dir_all(&dir);
    result.unwrap();
}
