//! A small database in memory for unit tests: statements in, texts out.

use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::ast::Stmt;
use crate::catalog::{Catalog, Reader};
use crate::eval::Ctx;
use crate::exec::{execute, Batch, Outcome, Session};

#[derive(Default)]
pub struct Db {
    seed: std::cell::Cell<u64>,
    data: RefCell<BTreeMap<Vec<u8>, Vec<u8>>>,
    pub s: Session,
    /// `parallel` runs (in one go, on this thread).
    pub par: bool,
}

/// Rows without any text or bytes that were not asked for, however short:
/// so every test of a SELECT tells if it reads what it did not ask for.
pub struct Cut<'a> {
    rd: &'a dyn Reader,
    need: Vec<bool>,
}

impl<'a> Cut<'a> {
    pub fn narrow(rd: &'a dyn Reader, need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
        Some(Box::new(Cut { rd, need: need.to_vec() }))
    }
    fn cut(&self, k: &[u8], v: &[u8]) -> Vec<u8> {
        cut(&self.need, k, v)
    }
}

fn cut(need: &[bool], k: &[u8], v: &[u8]) -> Vec<u8> {
    assert_eq!(k.get(4..6), Some(&[0, 0][..]), "not a row");
    crate::value::shorten_by(v, &|c, _| !need[c], &mut |_| ()).unwrap_or_else(|| v.to_vec())
}

impl Reader for Cut<'_> {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.rd.get(k).map(|v| self.cut(k, &v))
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.rd.scan(s, e, limit).into_iter().map(|(k, v)| { let v = self.cut(&k, &v); (k, v) }).collect()
    }
    fn parallel(&self, s: &[u8], e: &[u8], work: &crate::catalog::ParWork) -> bool {
        let need = &self.need;
        self.rd.parallel(s, e, &|rows| work(&mut |f| rows(&mut |i, k, v| f(i, k, &cut(need, k, v)))))
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        let found = self.rd.get_sorted(keys)?;
        Some(keys.iter().zip(found).map(|(k, f)| f.map(|v| v.map(|v| self.cut(k, &v)))).collect())
    }
}

impl Reader for Db {
    // Exercise ordinary snapshot plans in the SQL tests too.
    fn index_only(&self, _: u32) -> bool { true }
    fn narrow<'a>(&'a self, _: u32, need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
        Cut::narrow(self, need)
    }
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.data.borrow().get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.data.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
    fn parallel(&self, s: &[u8], e: &[u8], work: &crate::catalog::ParWork) -> bool {
        if self.par {
            let rows = self.scan(s, e, usize::MAX);
            let mut it = rows.iter().enumerate();
            work(&mut |f| {
                it.by_ref().all(|(i, (k, v))| f(i as u64, k, v));
            });
        }
        self.par
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        self.par.then(|| keys.iter().map(|k| Some(self.get(k))).collect())
    }
}

/// 2026-12-27 00:00:00 UTC.
pub const NOW: u64 = 1_798_329_600_000_000;

impl Db {
    pub fn new() -> Db {
        Db { s: Session { database: "app".into(), ..Default::default() }, ..Default::default() }
    }
    pub fn apply(&self, b: &Batch) {
        let mut m = self.data.borrow_mut();
        for (k, v) in &b.changes {
            match v {
                Some(v) => m.insert(k.clone(), v.clone()),
                None => m.remove(k),
            };
        }
    }
    pub fn put(&self, k: Vec<u8>, v: Vec<u8>) {
        self.data.borrow_mut().insert(k, v);
    }
    pub fn data(&self) -> BTreeMap<Vec<u8>, Vec<u8>> {
        self.data.borrow().clone()
    }
    pub fn cat(&self) -> Catalog {
        let mut cat = Catalog::load(self).unwrap();
        cat.trust();
        cat
    }
    /// ... with the temporary tables of a session.
    pub fn cat_of(&self, s: &Session) -> Catalog {
        crate::temporary::catalog(&self.cat(), self, s).unwrap().into_owned()
    }
    pub fn stmt(sql: &str) -> Stmt {
        crate::parse_in(sql, "app").unwrap_or_else(|e| panic!("{}: {}", sql, e)).remove(0).stmt
    }
    /// A write.
    pub fn run(&self, sql: &str) -> Result<Outcome, String> {
        self.run_as(sql, &self.s)
    }
    pub fn run_as(&self, sql: &str, s: &Session) -> Result<Outcome, String> {
        let cat = self.cat_of(s);
        // (A seed of its own for each statement, as the server gives: the
        // hidden ids of rows without a primary key come from it.)
        self.seed.set(self.seed.get() + 2);
        let stmt = crate::parse_in(sql, &s.database).map_err(|e| e.to_string())?.remove(0).stmt;
        let (mut b, o) = execute(&stmt, sql, &cat, self, &mut Ctx::new(NOW, 40 + self.seed.get()), s)?;
        crate::acl::mark(&mut b, &cat.acl);
        self.apply(&Batch::decode(&b.encode()).unwrap()); // through the log format
        Ok(o)
    }
    pub fn ok(&self, sql: &str) -> Outcome {
        self.run(sql).unwrap_or_else(|e| panic!("{}: {}", sql, e))
    }
    pub fn err(&self, sql: &str) -> String {
        self.run(sql).err().unwrap_or_else(|| panic!("no error: {}", sql))
    }
    /// CHECK TABLE: type and text of each row.
    pub fn show_check(&self, table: &str) -> String {
        let Stmt::Show(sh) = Db::stmt(&format!("CHECK TABLE {}", table)) else { panic!("CHECK TABLE is no SHOW") };
        let crate::ast::Show::Upkeep(op, tables) = &sh else { panic!("{:?}", sh) };
        let r = crate::upkeep::run(*op, tables, &self.cat(), self, &mut Ctx::new(NOW, 42), &self.s).unwrap();
        r.rows.iter().map(|r| format!("{}|{}", r[2].to_text().unwrap(), r[3].to_text().unwrap())).collect::<Vec<_>>().join(", ")
    }
    /// A query's rows: columns joined by `|`, rows by `, `; or its error.
    pub fn q(&self, sql: &str) -> String {
        self.ask(sql, &self.s)
    }
    pub fn ask(&self, sql: &str, s: &Session) -> String {
        let stmt = crate::parse_in(sql, &s.database).unwrap_or_else(|e| panic!("{}: {}", sql, e)).remove(0).stmt;
        let r = match stmt {
            Stmt::Select(sel) => crate::query::select(&sel, &self.cat_of(s), self, &mut Ctx::new(NOW, 42), s),
            Stmt::Show(sh) => crate::query::show_stmt(&sh, &self.cat_of(s), self, s),
            other => panic!("not a query: {:?}", other),
        };
        match r {
            Err(e) => format!("ERR {}", e),
            Ok(r) => r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(", "),
        }
    }
}

#[cfg(test)]
mod dotted_table_tests {
    use super::*;

    #[test]
    fn quoted_dot_is_one_table_and_stays_in_its_database() {
        let db = Db::new();
        db.ok("CREATE TABLE `archive`.`users` (id INT PRIMARY KEY, v INT)");
        db.ok("CREATE TABLE `archive.users` (id INT PRIMARY KEY, v INT)");
        db.ok("INSERT INTO `archive`.`users` VALUES (1, 11)");
        db.ok("INSERT INTO `archive.users` VALUES (1, 22)");
        assert_eq!(db.q("SELECT v FROM `archive`.`users`"), "11");
        assert_eq!(db.q("SELECT v FROM `archive.users`"), "22");
        assert!(db.cat().get("archive.users").is_some());
        assert!(db.cat().get("app.archive.users").is_some());

        assert!(db.q("SHOW INDEX FROM `archive.users`").contains("PRIMARY"));
        assert!(db.q("SHOW FULL COLUMNS FROM `archive.users`").contains("v|"));
        assert!(db.q("DESCRIBE `archive.users`").contains("v|"));
        assert!(db.q("SHOW CREATE TABLE `archive.users`").contains("`archive.users`"));
        db.ok("ALTER TABLE `archive.users` ADD COLUMN extra INT");
        let cat = db.cat();
        let rebuilt = crate::describe::create_table(&cat, cat.get("app.archive.users").unwrap());
        assert!(rebuilt.contains("`archive.users`"), "{rebuilt}");
        Db::new().ok(&rebuilt);
        assert_eq!(db.q("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'app' AND TABLE_NAME = 'archive.users'"), "archive.users");
        db.ok("CREATE INDEX ix_extra ON `archive.users` (extra)");
        assert!(db.q("SHOW INDEX FROM `archive.users`").contains("ix_extra"));
        db.ok("DROP INDEX ix_extra ON `archive.users`");
        db.ok("TRUNCATE TABLE `archive.users`");
        assert_eq!(db.q("SELECT COUNT(*) FROM `archive.users`"), "0");
        assert_eq!(db.q("SELECT v FROM `archive`.`users`"), "11");
        db.ok("RENAME TABLE `archive.users` TO `archive.people`");
        assert!(db.cat().get("app.archive.people").is_some());
        let cat = db.cat();
        let renamed = crate::describe::create_table(&cat, cat.get("app.archive.people").unwrap());
        assert!(renamed.contains("`archive.people`"), "{renamed}");
        db.ok("DROP TABLE `archive.people`");
        assert!(db.cat().get("app.archive.people").is_none());
        assert!(db.cat().get("archive.users").is_some());
    }

    #[test]
    fn a_foreign_key_to_a_dotted_table_uses_the_one_quoted_name() {
        let db = Db::new();
        db.ok("CREATE TABLE `archive`.`users` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE `archive.users` (id INT PRIMARY KEY)");
        db.ok("INSERT INTO `archive`.`users` VALUES (2)");
        db.ok("INSERT INTO `archive.users` VALUES (1)");
        db.ok("CREATE TABLE child (id INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES `archive.users` (id))");
        db.ok("INSERT INTO child VALUES (1, 1)");
        assert!(db.err("INSERT INTO child VALUES (2, 2)").contains("foreign key"));
        let cat = db.cat();
        let sql = crate::describe::create_table(&cat, cat.get("app.child").unwrap());
        assert!(sql.contains("REFERENCES `archive.users`"), "{sql}");
    }

    #[test]
    fn indexed_child_of_quoted_dotted_parent_survives_catalog_reload_and_alter() {
        let db = Db::new();
        db.ok("CREATE TABLE `a.b` (id INT PRIMARY KEY, v INT)");
        db.ok("CREATE TABLE c1 (id INT PRIMARY KEY, p INT, KEY kp(p), CONSTRAINT f1 FOREIGN KEY (p) REFERENCES `a.b` (id) ON DELETE CASCADE ON UPDATE CASCADE)");
        db.ok("INSERT INTO `a.b` VALUES (1, 1)");
        db.ok("INSERT INTO c1 VALUES (1, 1)");
        db.ok("ALTER TABLE c1 ADD w INT");
        db.ok("UPDATE `a.b` SET id=2 WHERE id=1");
        assert_eq!(db.q("SELECT p FROM c1"), "2");
        let shown = db.q("SHOW CREATE TABLE c1");
        assert!(shown.contains("REFERENCES `a.b`"), "{shown}");
        assert!(!shown.contains("REFERENCES `app`"), "{shown}");
        assert_eq!(db.q("SELECT REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA='app' AND TABLE_NAME='c1' AND CONSTRAINT_NAME='f1'"), "app|a.b");
        db.ok("DELETE FROM `a.b` WHERE id=2");
        assert_eq!(db.q("SELECT COUNT(*) FROM c1"), "0");
    }

    #[test]
    fn legacy_013_reference_keeps_its_database_and_cascades() {
        let db = Db::new();
        db.ok("CREATE TABLE `archive`.`users` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE `archive`.`posts` (id INT PRIMARY KEY, p INT, KEY kp(p), CONSTRAINT fk FOREIGN KEY(p) REFERENCES `archive`.`users`(id) ON DELETE CASCADE)");
        let key = crate::catalog::catalog_table_key("archive.posts");
        let mut entry = db.get(&key).unwrap();
        entry.truncate(4);
        entry.extend_from_slice(b"CREATE TABLE `posts` (id INT PRIMARY KEY, p INT, KEY kp(p), CONSTRAINT fk FOREIGN KEY(p) REFERENCES `archive.users`(id) ON DELETE CASCADE)");
        db.put(key, entry);
        let cat = db.cat();
        assert!(cat.create_sql["archive.posts"].contains("REFERENCES `archive`.`users`"));
        db.ok("INSERT INTO `archive`.`users` VALUES (1)");
        db.ok("INSERT INTO `archive`.`posts` VALUES (1,1)");
        db.ok("DELETE FROM `archive`.`users` WHERE id=1");
        assert_eq!(db.q("SELECT COUNT(*) FROM `archive`.`posts`"), "0");
    }

    #[test]
    fn self_and_cross_database_references_keep_their_boundaries() {
        let db = Db::new();
        db.ok("CREATE TABLE `a.b` (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES `a.b`(id) ON DELETE CASCADE)");
        db.ok("INSERT INTO `a.b` VALUES (1,NULL), (2,1)");
        db.ok("DELETE FROM `a.b` WHERE id=1");
        assert_eq!(db.q("SELECT COUNT(*) FROM `a.b`"), "0");
        db.ok("CREATE TABLE `other`.`p.q` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE child2 (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES `other`.`p.q`(id) ON DELETE CASCADE)");
        db.ok("INSERT INTO `other`.`p.q` VALUES (1)");
        db.ok("INSERT INTO child2 VALUES (1,1)");
        assert!(db.q("SHOW CREATE TABLE child2").contains("REFERENCES `other`.`p.q`"));
        db.ok("DELETE FROM `other`.`p.q` WHERE id=1");
        assert_eq!(db.q("SELECT COUNT(*) FROM child2"), "0");
    }

    #[test]
    fn alter_add_foreign_key_to_a_quoted_dotted_parent_is_persisted() {
        let db = Db::new();
        db.ok("CREATE TABLE `a.b` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE c3 (id INT PRIMARY KEY, p INT, KEY kp(p))");
        db.ok("ALTER TABLE c3 ADD CONSTRAINT f3 FOREIGN KEY(p) REFERENCES `a.b`(id) ON DELETE CASCADE");
        assert!(db.cat().create_sql["app.c3"].contains("REFERENCES `app`.`a.b`"));
        db.ok("INSERT INTO `a.b` VALUES (1)");
        db.ok("INSERT INTO c3 VALUES (1,1)");
        db.ok("DELETE FROM `a.b` WHERE id=1");
        assert_eq!(db.q("SELECT COUNT(*) FROM c3"), "0");
    }

    #[test]
    fn shown_definitions_of_dotted_tables_load_in_another_database() {
        let source = Db::new();
        source.ok("CREATE TABLE `a.p` (id INT PRIMARY KEY)");
        source.ok("CREATE TABLE child (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES `a.p`(id) ON DELETE CASCADE)");
        let cat = source.cat();
        let parent = crate::describe::create_table(&cat, cat.get("app.a.p").unwrap());
        let child = crate::describe::create_table(&cat, cat.get("app.child").unwrap());
        assert!(child.contains("REFERENCES `a.p`"), "{child}");
        let mut target = Db::new();
        target.s.database = "r2".into();
        target.ok(&parent);
        target.ok(&child);
        target.ok("INSERT INTO `a.p` VALUES (1)");
        target.ok("INSERT INTO child VALUES (1,1)");
        target.ok("DELETE FROM `a.p` WHERE id=1");
        assert_eq!(target.q("SELECT COUNT(*) FROM child"), "0");
    }

    #[test]
    fn rename_of_dotted_parent_rewrites_the_stored_target() {
        let db = Db::new();
        db.ok("CREATE TABLE `a.p` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE child4 (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES `a.p`(id) ON DELETE CASCADE)");
        db.ok("RENAME TABLE `a.p` TO `a.q`");
        assert!(db.cat().create_sql["app.child4"].contains("REFERENCES `app`.`a.q`"));
        db.ok("INSERT INTO `a.q` VALUES (1)");
        db.ok("INSERT INTO child4 VALUES (1,1)");
        db.ok("DELETE FROM `a.q` WHERE id=1");
        assert_eq!(db.q("SELECT COUNT(*) FROM child4"), "0");
    }

    #[test]
    fn a_parent_in_a_database_differing_only_by_case_keeps_its_qualifier() {
        let db = Db::new();
        db.ok("CREATE TABLE `App`.`parent` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE child5 (id INT PRIMARY KEY, p INT, KEY kp(p), FOREIGN KEY(p) REFERENCES `App`.`parent`(id))");
        let shown = db.q("SHOW CREATE TABLE child5");
        assert!(shown.contains("REFERENCES `App`.`parent`"), "{shown}");
    }

    #[test]
    fn legacy_dotted_keys_load_even_when_the_create_text_lost_the_boundary() {
        let db = Db::new();
        // 0.1.3 rewrote the name to the last component on ALTER and CREATE INDEX.
        for (id, name, sql) in [
            (1u32, "m.n.alt", "CREATE TABLE `alt` (id INT PRIMARY KEY, extra INT)"),
            (2, "m.n.idx", "CREATE TABLE `idx` (id INT PRIMARY KEY, v INT, KEY ix(v))"),
            (3, "m.n.one", "CREATE TABLE `m.n.one` (id INT PRIMARY KEY)"),
        ] {
            let mut entry = id.to_be_bytes().to_vec();
            entry.extend_from_slice(sql.as_bytes());
            db.put(crate::catalog::catalog_table_key(name), entry);
        }
        let before = db.data();
        assert_eq!(db.q("SHOW TABLES FROM m"), "n.alt, n.idx, n.one");
        assert_eq!(db.data(), before);
        db.ok("INSERT INTO m.`n.alt` VALUES (1,2)");
        db.ok("CREATE VIEW m.`n.v` AS SELECT * FROM m.`n.alt`");
        assert_eq!(db.q("SELECT extra FROM m.`n.v`"), "2");
        assert!(db.q("SHOW INDEX FROM m.`n.idx`").contains("ix"));
        assert!(db.err("CREATE TABLE m.`n.one` (id INT PRIMARY KEY)").contains("already exists"));
    }

    #[test]
    fn legacy_view_reloads_with_a_dotted_database_in_its_select() {
        let mut db = Db::new();
        db.s.database = "my.db".into();
        db.ok("CREATE TABLE t (id INT PRIMARY KEY)");
        db.ok("INSERT INTO t VALUES (1)");
        db.ok("CREATE VIEW ok.v AS SELECT * FROM `my.db`.t");
        assert_eq!(db.q("SELECT * FROM ok.v"), "1");
        assert_eq!(db.q("SHOW TABLES FROM `my.db`"), "t");
        assert_eq!(db.q("SELECT * FROM t"), "1");
    }

    #[test]
    fn references_grant_is_checked_on_the_dotted_parent_in_the_child_database() {
        let db = Db::new();
        let cat = db.cat();
        let create = Db::stmt("CREATE TABLE other.child (id INT PRIMARY KEY, p INT, FOREIGN KEY(p) REFERENCES `archive.users`(id))");
        let alter = Db::stmt("ALTER TABLE other.child ADD FOREIGN KEY(p) REFERENCES `archive.users`(id)");
        for (schema, table, allowed) in [("other", "archive.users", true), ("app", "archive.users", false), ("archive", "users", false)] {
            let rights = crate::acl::Access {
                grants: vec![
                    ("other".into(), "child".into(), vec!["CREATE".into(), "ALTER".into()]),
                    (schema.into(), table.into(), vec!["REFERENCES".into()]),
                ],
                ..Default::default()
            };
            for st in [&create, &alter] {
                assert_eq!(crate::access::check(st, &cat, &cat.acl, &db.s, &rights).is_ok(), allowed);
            }
        }
    }

    #[test]
    fn a_grant_on_the_quoted_dot_never_opens_the_other_database() {
        let db = Db::new();
        db.ok("CREATE TABLE `archive`.`users` (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE `archive.users` (id INT PRIMARY KEY)");
        let rights = crate::acl::Access { grants: vec![("app".into(), "archive.users".into(), vec!["SELECT".into()])], ..Default::default() };
        let cat = db.cat();
        let own = Db::stmt("SELECT id FROM `archive.users`");
        let other = Db::stmt("SELECT id FROM `archive`.`users`");
        assert!(crate::access::check(&own, &cat, &cat.acl, &db.s, &rights).is_ok());
        assert!(crate::access::check(&other, &cat, &cat.acl, &db.s, &rights).is_err());
        assert!(rights.sees("app", "archive.users"));
        assert!(!rights.sees("archive", "users"));
    }
}

#[cfg(test)]
mod primary_index_metadata_tests {
    use super::*;

    #[test]
    fn dropping_primary_removes_it_from_all_metadata_tables() {
        let db = Db::new();
        db.ok("CREATE TABLE users (id INT NOT NULL PRIMARY KEY, v INT)");
        for table in ["TABLE_CONSTRAINTS", "KEY_COLUMN_USAGE", "STATISTICS"] {
            let sql = format!("SELECT COUNT(*) FROM information_schema.{table} WHERE TABLE_SCHEMA = 'app' AND TABLE_NAME = 'users' AND {} = 'PRIMARY'", if table == "STATISTICS" { "INDEX_NAME" } else { "CONSTRAINT_NAME" });
            assert_eq!(db.q(&sql), "1", "{table} before");
        }
        db.ok("DROP INDEX `PRIMARY` ON `users`");
        for table in ["TABLE_CONSTRAINTS", "KEY_COLUMN_USAGE", "STATISTICS"] {
            let sql = format!("SELECT COUNT(*) FROM information_schema.{table} WHERE TABLE_SCHEMA = 'app' AND TABLE_NAME = 'users' AND {} = 'PRIMARY'", if table == "STATISTICS" { "INDEX_NAME" } else { "CONSTRAINT_NAME" });
            assert_eq!(db.q(&sql), "0", "{table} after");
        }
    }

    #[test]
    fn drop_constraint_primary_after_adding_it_removes_all_metadata() {
        let db = Db::new();
        db.ok("CREATE TABLE users (id INT NOT NULL PRIMARY KEY, username VARCHAR(32))");
        db.ok("ALTER TABLE users DROP COLUMN id");
        db.ok("ALTER TABLE users MODIFY username VARCHAR(32) NOT NULL");
        db.ok("ALTER TABLE users ADD CONSTRAINT PRIMARY KEY (username)");
        db.ok("ALTER TABLE users DROP CONSTRAINT `PRIMARY`");
        for table in ["TABLE_CONSTRAINTS", "KEY_COLUMN_USAGE", "STATISTICS"] {
            let sql = format!("SELECT COUNT(*) FROM information_schema.{table} WHERE TABLE_SCHEMA = 'app' AND TABLE_NAME = 'users' AND {} = 'PRIMARY'", if table == "STATISTICS" { "INDEX_NAME" } else { "CONSTRAINT_NAME" });
            assert_eq!(db.q(&sql), "0", "{table} after");
        }
    }

    #[test]
    fn internal_account_table_does_not_look_like_an_application_constraint() {
        let db = Db::new();
        db.ok("CREATE TABLE nadb_system.users (user VARCHAR(80), host VARCHAR(255), plugin VARCHAR(64), auth_string VARCHAR(64), created DATETIME, id VARCHAR(32), PRIMARY KEY (user, host))");
        db.ok("CREATE TABLE users (id INT PRIMARY KEY)");
        db.ok("ALTER TABLE users DROP CONSTRAINT `PRIMARY`");
        for table in ["TABLE_CONSTRAINTS", "KEY_COLUMN_USAGE", "STATISTICS"] {
            let sql = format!("SELECT TABLE_SCHEMA FROM information_schema.{table} WHERE TABLE_NAME = 'users' AND {} = 'PRIMARY'", if table == "STATISTICS" { "INDEX_NAME" } else { "CONSTRAINT_NAME" });
            assert_eq!(db.q(&sql), "", "{table} exposed an unrelated internal users table");
        }
    }
}

#[test]
fn expressions_observe_stop_and_deadline_without_another_disk_read() {
    let db = Db::new();
    let cat = db.cat();
    let Stmt::Select(sel) = Db::stmt("SELECT LENGTH(REPEAT('a', 40))") else { panic!() };
    let mut ctx = Ctx::new(NOW, 42);
    let run = |ctx: &mut Ctx| crate::query::select(&sel, &cat, &db, ctx, &db.s).err();
    ctx.more.stop = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)));
    assert_eq!(run(&mut ctx).as_deref(), Some("Query execution was interrupted"));
    ctx.more.stop = None;
    ctx.more.due = Some(std::time::Instant::now());
    assert!(run(&mut ctx).is_some_and(|e| e.contains("time exceeded")));
    let Stmt::Show(sh) = Db::stmt("SHOW TABLES WHERE LENGTH(REPEAT('a', 40))") else { panic!() };
    let show = |ctx: &mut Ctx| crate::query::show_with_context(&sh, &cat, &db, &db.s, ctx).err();
    assert!(show(&mut ctx).is_some_and(|e| e.contains("time exceeded")));
    ctx.more.due = None;
    ctx.more.stop = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)));
    assert_eq!(show(&mut ctx).as_deref(), Some("Query execution was interrupted"));
}

#[test]
fn a_function_cannot_grow_past_the_packet_limit() {
    let db = Db::new();
    let cat = db.cat();
    let mut ctx = Ctx::new(NOW, 42);
    let Stmt::Select(q) = Db::stmt("SELECT REPEAT('a', 67108865)") else { panic!() };
    let r = crate::query::select(&q, &cat, &db, &mut ctx, &db.s).unwrap();
    assert!(r.rows[0][0].is_null());
    let warnings = ctx.more.warned();
    assert!(warnings.list.iter().any(|w| w.code == 1301), "{warnings:?}");
}

/// The ways to read rows do ask for short ones (else no test above says
/// anything of them), and what is asked for is whole.
#[test]
fn selects_read_rows_without_what_they_do_not_want() {
    thread_local!(static CUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
    struct Seen<'a>(&'a Db);
    impl Reader for Seen<'_> {
        fn narrow<'a>(&'a self, _: u32, need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
            CUTS.set(CUTS.get() + usize::from(need.iter().any(|n| !n)));
            Cut::narrow(self, need)
        }
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k)
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.scan(s, e, limit)
        }
        fn parallel(&self, s: &[u8], e: &[u8], work: &crate::catalog::ParWork) -> bool {
            self.0.parallel(s, e, work)
        }
    }
    let db = Db { par: false, ..Db::new() };
    db.run("CREATE TABLE t (id INT PRIMARY KEY, a INT, long_one TEXT, at TIMESTAMP NULL, KEY (a))").unwrap();
    db.run("INSERT INTO t VALUES (1, 5, 'x', '2026-01-01 00:00:00'), (2, 5, 'y', NULL), (3, 6, 'z', NULL)").unwrap();
    for (sql, short) in [
        ("SELECT a FROM t", true),
        ("SELECT a, at FROM t WHERE id = 1", true),
        ("SELECT id, at FROM t WHERE a = 5", true),
        ("SELECT at FROM t WHERE a = 5 ORDER BY id DESC LIMIT 1", true),
        ("SELECT at FROM t WHERE id = 1 OR a = 6", true),
        ("SELECT x.at FROM t x JOIN t y ON y.id = x.a - 4", true),
        ("SELECT a, MAX(at) FROM t GROUP BY a", true),
        ("SELECT * FROM t", false),
        ("SELECT id, a, at FROM t WHERE long_one > 'a'", false),
    ] {
        CUTS.set(0);
        let Stmt::Select(sel) = Db::stmt(sql) else { panic!() };
        let ask = |rd: &dyn Reader| crate::query::select_limited(&sel, &db.cat(), rd, &mut Ctx::default(), &db.s).unwrap().rows;
        assert_eq!(format!("{:?}", ask(&Seen(&db))), format!("{:?}", ask(&db)), "{sql}");
        assert_eq!(CUTS.get() > 0, short, "{sql}");
    }
}

/// A write reads the store for a copying ALTER, unless the caller knows that
/// there is none.
#[test]
fn a_write_looks_for_a_copying_alter_only_where_there_may_be_one() {
    struct Seen<'a>(&'a Db, std::cell::Cell<usize>);
    impl Reader for Seen<'_> {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k)
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.1.set(self.1.get() + usize::from(s.starts_with(&crate::catalog::catalog_altering_prefix())));
            self.0.scan(s, e, limit)
        }
    }
    let db = Db::new();
    db.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT)");
    db.ok("INSERT INTO t VALUES (1, 5)");
    for sql in ["INSERT INTO t VALUES (2, 6)", "UPDATE t SET a = 7 WHERE id = 1", "DELETE FROM t WHERE id = 1"] {
        let run = |no_copies| {
            let rd = Seen(&db, Default::default());
            let mut ctx = Ctx::new(NOW, 42);
            ctx.more.no_copies = no_copies;
            let (batch, _) = execute(&Db::stmt(sql), sql, &db.cat(), &rd, &mut ctx, &db.s).unwrap();
            (format!("{:?}", batch.changes), rd.1.get())
        };
        let (looked, not) = (run(false), run(true));
        assert_eq!((looked.1, not.1), (1, 0), "{sql}");
        assert_eq!(looked.0, not.0, "{sql}");
    }
}

#[test]
fn databases_outlive_the_last_table_or_view() {
    let db = Db::new();
    db.ok("CREATE DATABASE kk DEFAULT CHARACTER SET utf8mb4");
    assert_eq!(db.q("SHOW DATABASES LIKE 'kk'"), "kk");
    assert!(db.err("CREATE SCHEMA kk").contains("database exists"));
    db.ok("CREATE DATABASE IF NOT EXISTS kk");
    db.ok("CREATE TABLE kk.t (id INT PRIMARY KEY)");
    db.ok("RENAME TABLE kk.t TO archive.t");
    db.ok("CREATE VIEW kk.v AS SELECT id FROM archive.t");
    db.ok("DROP VIEW kk.v");
    db.ok("DROP TABLE archive.t");
    assert_eq!(db.q("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME IN ('archive','kk') ORDER BY SCHEMA_NAME"), "archive, kk");
    assert!(db.q("SHOW CREATE DATABASE kk").contains("CREATE DATABASE `kk`"));
    db.ok("DROP SCHEMA kk");
    assert!(db.q("SHOW CREATE DATABASE kk").contains("Unknown database"));
    assert!(db.err("DROP DATABASE kk").contains("doesn't exist"));
    db.ok("DROP DATABASE IF EXISTS kk");
    assert!(db.err("CREATE DATABASE `a.b`").contains("dot"));
}

#[test]
fn failed_database_drop_keeps_the_tables_and_name() {
    let db = Db::new();
    db.ok("CREATE TABLE archive.t (id INT PRIMARY KEY)");
    db.ok("CREATE TABLE app.ref_t (id INT PRIMARY KEY, FOREIGN KEY (id) REFERENCES archive.t(id))");
    db.err("DROP DATABASE archive");
    assert_eq!(db.q("SHOW DATABASES LIKE 'archive'"), "archive");
    db.ok("DROP TABLE app.ref_t");
    db.ok("DROP DATABASE archive");
    assert_eq!(db.q("SHOW DATABASES LIKE 'archive'"), "");
}

#[test]
fn database_defaults_are_captured_at_table_creation() {
    let db = Db::new();
    db.ok("CREATE DATABASE app CHARACTER SET latin1");
    db.ok("CREATE TABLE old (v VARCHAR(10)) /* trailing comment */");
    db.ok("ALTER SCHEMA DEFAULT COLLATE utf8mb4_bin");
    db.ok("CREATE TABLE fresh (v VARCHAR(10))");
    db.ok("CREATE TABLE src.t(v VARCHAR(10))");
    db.ok("CREATE TABLE copied LIKE src.t");
    assert!(db.q("SHOW CREATE TABLE copied").contains("DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci"));
    db.ok("CREATE TABLE explicit_cs (v TEXT) DEFAULT CHARSET=ascii");
    db.ok("CREATE DATABASE IF NOT EXISTS app CHARACTER SET ascii");
    assert!(db.q("SHOW CREATE TABLE old").contains("DEFAULT CHARSET=latin1"));
    assert!(db.q("SHOW CREATE TABLE fresh").contains("COLLATE=utf8mb4_bin"));
    assert!(db.q("SHOW CREATE TABLE explicit_cs").contains("DEFAULT CHARSET=ascii"));
    db.ok("DROP TABLE old, fresh, explicit_cs, copied");
    assert_eq!(db.q("SELECT DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME='app'"), "utf8mb4_bin");
    db.err("ALTER DATABASE app CHARACTER SET ascii COLLATE utf8mb4_bin");
    db.err("ALTER DATABASE app CHARACTER SET madeup");
    db.err("ALTER DATABASE missing DEFAULT CHARSET ascii");
    db.ok("ALTER DATABASE app DEFAULT ENCRYPTION='Y'");
    assert!(db.q("SHOW CREATE DATABASE app").contains("COLLATE utf8mb4_bin */ /*!80016 DEFAULT ENCRYPTION='Y'"));
    assert!(db.err("CREATE TABLE refused (id INT)").contains("keyring"));
    db.ok("CREATE TABLE plain (id INT) ENCRYPTION='N'");
}

#[test]
fn database_case_and_dependent_objects() {
    let db = Db::new();
    db.ok("CREATE DATABASE app");
    db.ok("CREATE DATABASE App");
    db.ok("CREATE DATABASE MySQL");
    assert!(db.q("SHOW CREATE DATABASE MySQL").contains("`MySQL`"));
    db.ok("DROP DATABASE MySQL");
    assert!(db.cat().database_exists("mysql"));
    assert_eq!(db.q("SHOW DATABASES LIKE 'App'"), "App");
    assert_eq!(db.q("SHOW DATABASES WHERE `Database`='app'"), "app");
    assert_eq!(db.q("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME='app'"), "app");
    db.ok("CREATE TABLE t (i INT PRIMARY KEY)");
    db.ok("CREATE VIEW v AS SELECT * FROM t");
    db.ok("CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.i = NEW.i + 1");
    db.ok("CREATE PROCEDURE p() SELECT 1");
    assert_eq!(db.ok("DROP DATABASE app").affected, 2);
    let cat = db.cat();
    assert!(cat.triggers.is_empty() && cat.views.is_empty() && cat.procedures.is_empty());
    assert!(!cat.database_exists("app") && cat.database_exists("App"));
}

#[test]
fn legacy_database_grants_are_inferred_once_and_do_not_resurrect_a_drop() {
    for change_grants_first in [false, true] {
        let db = Db::new();
        db.ok("CREATE TABLE nadb_system.grants (user TEXT, host TEXT, db TEXT, tbl TEXT, privs TEXT)");
        db.ok("INSERT INTO nadb_system.grants VALUES ('app','%','bill','*','SELECT'),('app','%','sound','*','CREATE'),('app','%','*','*','SELECT')");
        assert!(!db.cat().database_exists("bill"));
        db.put(crate::acl::mark_key(), vec![1]); // the grant mark in the old store
        assert!(db.cat().database_exists("bill"));
        assert!(!db.cat().database_exists("*"));
        if change_grants_first {
            db.ok("INSERT INTO nadb_system.grants VALUES ('app','%','later','*','SELECT')");
            assert!(!db.cat().database_exists("later"));
        }
        db.ok("DROP DATABASE bill");
        assert!(!db.cat().database_exists("bill"));
        assert!(db.cat().database_exists("sound"));
        assert_eq!(db.q("SELECT COUNT(*) FROM nadb_system.grants WHERE db='bill'"), "1");
    }
}

#[test]
fn beside_an_older_node_databases_are_as_in_0_1_5() {
    let mut db = Db::new();
    db.ok("CREATE DATABASE before_it CHARACTER SET latin1");
    db.s.databases_kept = Some(false);
    let was = db.data();
    for sql in ["CREATE DATABASE f", "CREATE DATABASE f CHARACTER SET nothing", "CREATE DATABASE before_it", "CREATE DATABASE IF NOT EXISTS f"] {
        assert_eq!(db.ok(sql).affected, 1, "{sql}");
    }
    assert_eq!((db.ok("DROP DATABASE f").affected, db.ok("DROP DATABASE IF EXISTS f").affected), (0, 0));
    for sql in ["ALTER DATABASE f CHARACTER SET utf8mb4", "ALTER DATABASE COLLATE = UTF8MB4_0900_AI_CI", "ALTER SCHEMA f DEFAULT CHARSET utf8mb4 COLLATE utf8mb4_0900_ai_ci"] {
        assert_eq!(db.ok(sql).affected, 0, "{sql}");
    }
    for o in ["CHARACTER SET latin1", "COLLATE utf8mb4_bin", "CHARACTER SET utf8mb4 COLLATE utf8mb4_bin", "ENCRYPTION 'N'", "CHARACTER SET utf8mb4 ENCRYPTION 'N'"] {
        assert!(db.err(&format!("ALTER DATABASE f {o}")).contains("ALTER DATABASE is not supported yet"), "{o}");
    }
    assert_eq!(db.data(), was, "nothing is written");
    // A name is there by its tables, and goes with them.
    db.ok("CREATE TABLE f.t (a INT)");
    assert!(db.cat().database_exists("f"));
    db.ok("DROP TABLE f.t");
    assert!(!db.cat().database_exists("f"));
    db.ok("CREATE TABLE f.t (a INT)");
    assert_eq!(db.ok("DROP DATABASE f").affected, 1);
    // What was kept before goes for good.
    db.ok("DROP DATABASE before_it");
    assert!(!db.cat().database_exists("before_it"));
    db.s.databases_kept = Some(true);
    db.ok("CREATE TABLE f.t (a INT)");
    db.ok("DROP TABLE f.t");
    assert!(db.cat().database_exists("f"), "from now on the name stays");
}

/// A table of a database that is not there: what MySQL 9.7.4 says of each.
#[test]
fn a_table_of_a_database_that_is_not_there() {
    let db = Db::new();
    db.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT)");
    db.ok("INSERT INTO t VALUES (1, 1)");
    let err = |sql: &str| match Db::stmt(sql) {
        Stmt::Select(_) | Stmt::Show(_) => db.q(sql).trim_start_matches("ERR ").to_string(),
        _ => db.err(sql),
    };
    for sql in [
        "SELECT * FROM gone.t", "SELECT * FROM t JOIN gone.t g ON 1", "SELECT (SELECT MAX(id) FROM gone.t) FROM t", "INSERT INTO gone.t VALUES (1)", "INSERT IGNORE INTO gone.t VALUES (1)",
        "INSERT INTO gone.t SELECT 1", "INSERT INTO t SELECT * FROM gone.t", "INSERT INTO gone.t VALUES (1) ON DUPLICATE KEY UPDATE a = 2", "REPLACE INTO gone.t VALUES (1)", "UPDATE gone.t SET a = 1",
        "UPDATE t JOIN gone.t g ON 1 SET t.a = 1", "UPDATE t SET a = (SELECT MAX(id) FROM gone.t)", "DELETE FROM gone.t", "DELETE t FROM t JOIN gone.t g ON 1", "ALTER TABLE gone.t ADD b INT", "ALTER TABLE gone.t RENAME TO gone.u",
        "ALTER TABLE gone.t RENAME TO u", "RENAME TABLE gone.t TO u", "CREATE INDEX i ON gone.t (a)", "DROP INDEX i ON gone.t", "CREATE TABLE x LIKE gone.t", "CREATE TABLE x AS SELECT * FROM gone.t", "CREATE VIEW x AS SELECT * FROM gone.t",
        "ALTER VIEW gone.v AS SELECT 1", "DESCRIBE gone.t", "SHOW INDEX FROM gone.t", "SHOW CREATE TABLE gone.t",
    ] {
        assert_eq!(err(sql), "Unknown database 'gone'", "{}", sql);
    }
    assert_eq!(db.show_check("gone.t"), "Error|Unknown database 'gone', error|Corrupt");
    for (sql, want) in [("TRUNCATE TABLE gone.t", "table gone.t does not exist"), ("DROP TABLE gone.t", "Unknown table 'gone.t'"), ("DROP VIEW gone.t", "Unknown table 'gone.t'"), ("SELECT * FROM nothere JOIN gone.t g ON 1", "table app.nothere does not exist"), ("INSERT INTO nothere VALUES (1)", "table app.nothere does not exist"), ("SELECT * FROM mysql.nothere", "table mysql.nothere does not exist")] {
        assert_eq!(err(sql), want, "{}", sql);
    }
    // An account without rights there is not told which of the two it is.
    let none = Session { access: Some(Default::default()), ..db.s.clone() };
    assert_eq!(db.ask("DESCRIBE gone.t", &none), "ERR table gone.t does not exist");
    // One that had a table once is there still, with none in it.
    db.ok("CREATE DATABASE kept");
    assert_eq!(db.err("INSERT INTO kept.t VALUES (1)"), "table kept.t does not exist");
}
