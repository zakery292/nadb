//! The system database is not a client's to change, whatever its rights:
//! accounts, grants and policies have their own statements. MySQL answers
//! the same for its `mysql` schema (3552) and its dictionary tables (3554).
//!
//! Two looks. `statement` refuses what names it, before anything runs.
//! `rows` looks at what a write came to: through a view, a trigger or a
//! foreign key it may have got there without naming it. What nadb asks for
//! itself comes without an account and goes past both (server.rs).
use crate::access::Denied;
use crate::acl::SYSTEM_DB;
use crate::ast::{AlterAction, ForeignKey, Stmt, TableRef};
use crate::catalog::{catalog_table_key, prefix, prefix_end, Catalog};
use crate::exec::{qualify, Batch, Session};

/// (MySQL knows one `mysql` only; here another case of it is refused too.)
fn is_system(db: &str) -> bool {
    db.eq_ignore_ascii_case(SYSTEM_DB)
}

fn inside(full: &str) -> bool {
    full.get(..SYSTEM_DB.len()).is_some_and(is_system) && full[SYSTEM_DB.len()..].starts_with('.')
}

/// MySQL's 3552, if this database is ours.
pub fn schema(db: &str) -> Option<Denied> {
    is_system(db).then(|| Denied { code: 3552, text: format!("Access to system schema '{}' is rejected.", SYSTEM_DB) })
}

/// CREATE and ALTER DATABASE (and SCHEMA), which the port answers from their words.
pub fn database(sql: &str) -> Option<Denied> {
    use crate::lexer::Tok;
    let mut words = Vec::new();
    let _ = crate::lexer::lex(sql, 6, &mut words);
    let word = |i: usize| match words.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w) | Tok::Quoted(w)) => w.as_str(),
        _ => "",
    };
    let is = |i: usize, of: &[&str]| of.iter().any(|w| word(i).eq_ignore_ascii_case(w));
    if !is(0, &["CREATE", "ALTER"]) || !is(1, &["DATABASE", "SCHEMA"]) {
        return None;
    }
    schema(word(if is(2, &["IF"]) && is(3, &["NOT"]) { 5 } else { 2 }))
}

fn table(full: &str) -> String {
    format!("Access to system table '{}' is rejected.", full)
}

/// Does it name a table there as one to make, change, drop or write?
pub fn statement(st: &Stmt, s: &Session) -> Option<Denied> {
    let hit = |full: String| inside(&full).then(|| Denied { code: 3554, text: table(&full) });
    let named = |n: &String| hit(qualify(s, n));
    let of = |t: &TableRef| hit(format!("{}.{}", t.db.as_deref().unwrap_or(&s.database), t.name));
    let parents = |child: &str, keys: &[ForeignKey]| {
        let full = qualify(s, child);
        let db = full.split_once('.').map_or("", |(d, _)| d).to_string();
        keys.iter().find_map(|k| {
            let (d, t) = crate::ddl::ref_parts(&k.ref_table, &db);
            hit(format!("{}.{}", d, t))
        })
    };
    match st {
        Stmt::DropDatabase { name, .. } => schema(name),
        Stmt::CreateTable(c) if c.temporary => None,
        Stmt::CreateTable(c) => named(&c.name).or_else(|| parents(&c.name, &c.foreign_keys)),
        Stmt::DropTable { temporary: true, .. } => None,
        Stmt::DropTable { names, .. } | Stmt::DropView { names, .. } => names.iter().find_map(named),
        Stmt::Truncate(n) => named(n),
        Stmt::RenameTable(pairs) => pairs.iter().find_map(|(a, b)| named(a).or_else(|| named(b))),
        Stmt::AlterTable(a) => named(&a.name).or_else(|| {
            a.actions.iter().find_map(|x| match x {
                AlterAction::RenameTable(to) => named(to),
                AlterAction::Add(def) | AlterAction::Column { def, .. } => parents(&a.name, &def.foreign_keys),
                _ => None,
            })
        }),
        Stmt::CreateView(v) => named(&v.name),
        Stmt::CreateProcedure(c) => hit(format!("{}.", c.place(s).0)).and_then(|_| schema(SYSTEM_DB)),
        Stmt::DropProcedure { name, .. } | Stmt::DropTrigger { name, .. } => named(name),
        Stmt::Insert(i) => named(&i.table),
        Stmt::Update(u) => crate::query::tables_updated(u).into_iter().find_map(of),
        Stmt::Delete(d) => crate::query::tables_deleted(d, &s.database).into_iter().find_map(of),
        // (CREATE TRIGGER says MySQL's 1465 itself: triggers.rs.)
        _ => None,
    }
}

/// What a client's write would change there, for its error. DDL takes the
/// row policies of a table along with it, in their own tables: of DDL only
/// the definitions count.
pub fn rows(st: &Stmt, batch: &Batch, cat: &Catalog) -> Result<(), String> {
    let own = format!("{}.", SYSTEM_DB);
    for key in [catalog_table_key(&own), crate::views::view_key(&own)] {
        if batch.changes.range(key.clone()..prefix_end(&key)).next().is_some() {
            return Err(table(&format!("{}*", own)));
        }
    }
    if st.is_ddl() || batch.is_empty() {
        return Ok(());
    }
    for (name, t) in cat.tables.range(own.clone()..).take_while(|(n, _)| n.starts_with(&own)) {
        if batch.changes.range(prefix(t.id, 0)..prefix(t.id + 1, 0)).next().is_some() {
            return Err(table(name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    #[test]
    fn no_client_statement_changes_the_system_database() {
        let mut db = Db::new();
        db.ok("CREATE TABLE nadb_system.users (user VARCHAR(80) PRIMARY KEY, host VARCHAR(9) DEFAULT '%', n INT)");
        db.ok("CREATE TABLE app.t (id INT PRIMARY KEY)");
        db.ok("CREATE TABLE app.`nadb_system.users` (id INT PRIMARY KEY)");
        let code = |db: &Db, sql: &str| super::statement(&crate::parse_script(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).remove(0).stmt, &db.s).map(|d| d.code);
        let refused = [
            "CREATE TABLE # (a INT)", "CREATE TABLE IF NOT EXISTS # (a INT)", "CREATE TABLE # LIKE app.t", "CREATE TABLE # AS SELECT 1 a",
            "DROP TABLE #", "DROP TABLE IF EXISTS app.t, #", "DROP VIEW #", "TRUNCATE TABLE #", "TRUNCATE #",
            "RENAME TABLE # TO app.x", "RENAME TABLE app.t TO #", "RENAME TABLE app.t TO app.y, app.y TO #",
            "ALTER TABLE # ADD COLUMN x INT", "ALTER TABLE # RENAME TO app.x", "ALTER TABLE app.t RENAME TO #",
            "CREATE INDEX i ON # (n)", "CREATE UNIQUE INDEX i ON # (n)", "DROP INDEX i ON #",
            "CREATE VIEW # AS SELECT 1 a", "CREATE OR REPLACE VIEW # AS SELECT 1 a",
            "DROP TRIGGER #", "DROP PROCEDURE #",
            "INSERT INTO # VALUES ('x', 1)", "INSERT IGNORE INTO # SELECT 'x', 1", "REPLACE INTO # VALUES ('x', 1)",
            "INSERT INTO # (user) VALUES ('x') ON DUPLICATE KEY UPDATE n = 2",
            "UPDATE # SET n = 1", "UPDATE app.t JOIN # u ON u.n = t.id SET u.n = 1",
            "DELETE FROM #", "DELETE u FROM app.t JOIN # u ON u.n = t.id", "DELETE FROM u USING # u JOIN app.t",
            "CREATE TABLE app.c (a VARCHAR(80), FOREIGN KEY (a) REFERENCES # (user))",
            "ALTER TABLE app.t ADD FOREIGN KEY (id) REFERENCES # (n)",
        ];
        for sql in refused {
            for name in ["nadb_system.users", "`nadb_system`.`users`", "NADB_System.users"] {
                assert_eq!(code(&db, &sql.replace('#', name)), Some(3554), "{sql} {name}");
            }
            db.s.database = "nadb_system".into();
            // (A parent without a database is in its child's.)
            let want = (!sql.contains("REFERENCES")).then_some(3554);
            assert_eq!(code(&db, &sql.replace('#', "users")), want, "{sql} by USE");
            db.s.database = "app".into();
            assert_eq!(code(&db, &sql.replace('#', "app.other")), None, "{sql} elsewhere");
            assert_eq!(code(&db, &sql.replace('#', "`nadb_system.users`")), None, "{sql}: one name of database app");
        }
        for (sql, want) in [("CREATE DATABASE nadb_system", true), ("create schema if not exists `NADB_SYSTEM` charset latin1", true), ("/* x */ ALTER DATABASE nadb_system CHARACTER SET latin1", true), ("CREATE DATABASE app", false), ("CREATE TABLE nadb_system (a INT)", false)] {
            assert_eq!(super::database(sql).map(|d| d.code), want.then_some(3552), "{sql}");
        }
        for (sql, want) in [("DROP DATABASE nadb_system", Some(3552)), ("DROP SCHEMA IF EXISTS `Nadb_System`", Some(3552)), ("DROP DATABASE app", None), ("CREATE PROCEDURE nadb_system.p() SELECT 1", Some(3552)), ("SELECT * FROM nadb_system.users", None), ("UPDATE app.t JOIN nadb_system.users u ON u.n = t.id SET t.id = 1", None), ("DELETE t FROM app.t JOIN nadb_system.users u ON u.n = t.id", None)] {
            assert_eq!(code(&db, sql), want, "{sql}");
        }
    }

    #[test]
    fn nor_does_a_write_that_gets_there_by_another_way() {
        let db = Db::new();
        db.ok("CREATE TABLE nadb_system.users (user VARCHAR(80) PRIMARY KEY, host VARCHAR(9) DEFAULT '%', n INT)");
        db.ok("INSERT INTO nadb_system.users (user, n) VALUES ('ann', 1)");
        db.ok("CREATE TABLE app.t (id INT PRIMARY KEY)");
        db.ok("CREATE VIEW app.v AS SELECT user, n FROM nadb_system.users");
        db.ok("CREATE TRIGGER app.g AFTER INSERT ON app.t FOR EACH ROW DELETE FROM nadb_system.users");
        let run = |sql: &str| {
            let st = crate::parse_script(sql).unwrap().remove(0).stmt;
            assert_eq!(super::statement(&st, &db.s), None, "{sql}");
            let cat = db.cat();
            let (batch, _) = crate::exec::execute(&st, sql, &cat, &db, &mut crate::eval::Ctx::new(0, 1), &db.s).unwrap();
            super::rows(&st, &batch, &cat)
        };
        for sql in ["UPDATE app.v SET n = 2", "DELETE FROM app.v", "INSERT INTO app.v VALUES ('eve', 1)", "INSERT INTO app.t VALUES (1)"] {
            assert!(run(sql).is_err_and(|e| e == "Access to system table 'nadb_system.users' is rejected."), "{sql}");
        }
        assert_eq!(run("DELETE FROM app.t"), Ok(()));
    }
}
