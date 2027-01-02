//! Which tables a statement names, as far as a prepare asks: is a database
//! missing, and must they be there?

use crate::ast::{Show, Stmt, TableRef};
use crate::infoschema::is_info_schema;
use crate::query::DERIVED_DB;
use crate::query::tables_of_stmt;

/// Does it name a table without its database, or need one in another way?
/// (MySQL's 1046 when none is chosen.)
pub fn needs_database(st: &Stmt) -> bool {
    let bare = |n: &String| n.starts_with('\u{2}') || !n.contains('.');
    let of = |t: &TableRef| t.db.is_none();
    let own = match st {
        Stmt::CreateTable(c) => bare(&c.name) || c.like.as_ref().is_some_and(bare),
        Stmt::AlterTable(a) => bare(&a.name),
        Stmt::AlterDatabase { name, .. } => name.is_none(),
        Stmt::Insert(i) => bare(&i.table),
        Stmt::DropTable { names, .. } | Stmt::DropView { names, .. } => names.iter().any(bare),
        Stmt::Truncate(n) => bare(n),
        Stmt::RenameTable(l) => l.iter().any(|(a, b)| bare(a) || bare(b)),
        Stmt::CreateView(v) => bare(&v.name),
        Stmt::CreateTrigger(t) => bare(&t.name),
        Stmt::CreateProcedure(c) => bare(&c.name),
        Stmt::Event(e) => bare(&e.name) || e.rename.as_ref().is_some_and(|n| bare(n)),
        Stmt::DropTrigger { name, .. } | Stmt::DropProcedure { name, .. } | Stmt::DropEvent { name, .. } => bare(name),
        Stmt::Show(s) => match s {
            Show::Tables { db, .. } | Show::Events { db, .. } | Show::Triggers { db, .. } => db.is_none(),
            Show::CreateTrigger(n) | Show::CreateEvent(n) | Show::CreateProcedure(n) | Show::CreateFunction(n) => bare(n),
            Show::Columns { table, .. } | Show::CreateTable(table) | Show::CreateView(table) | Show::Index(table) => of(table),
            Show::Upkeep(_, l) => l.iter().any(of),
            Show::Explain { stmt, .. } => needs_database(stmt),
            Show::Only { show, .. } => return needs_database(&Stmt::Show((**show).clone())),
            _ => false,
        },
        _ => false,
    };
    own || tables_of_stmt(st).into_iter().any(of)
}

/// The tables (database, name) that must be there when it is prepared: those
/// that it reads and writes. What makes, changes or drops a table finds out
/// when it runs.
pub fn must_be_there<'a>(st: &'a Stmt, db: &'a str) -> Vec<(&'a str, &'a str)> {
    let full = |n: &'a str| n.strip_prefix('\u{2}').map(|n| (db, n)).unwrap_or_else(|| n.split_once('.').unwrap_or((db, n)));
    let mut out: Vec<_> = match st {
        Stmt::Show(Show::Explain { stmt, .. }) => return must_be_there(stmt, db),
        Stmt::Insert(i) => vec![full(&i.table)],
        Stmt::CreateTable(c) => c.like.iter().map(|n| full(n)).collect(),
        _ => Vec::new(),
    };
    out.extend(tables_of_stmt(st).into_iter().map(|t| (t.db.as_deref().unwrap_or(db), t.name.as_str())));
    out.retain(|(d, _)| *d != DERIVED_DB && !is_info_schema(d));
    out
}

/// The tables whose columns decide those of its answer. Beside the ones above
/// that of SHOW COLUMNS, DESCRIBE and SHOW INDEX: MySQL takes their prepare
/// without it.
pub fn read_by(st: &Stmt, db: &str) -> Vec<String> {
    fn described(s: &Show) -> Option<&TableRef> {
        match s {
            Show::Columns { table, .. } | Show::Index(table) => Some(table),
            Show::Only { show, .. } => described(show),
            _ => None,
        }
    }
    let shown = if let Stmt::Show(s) = st { described(s) } else { None };
    must_be_there(st, db).into_iter().chain(shown.map(|t| (t.db.as_deref().unwrap_or(db), t.name.as_str()))).map(|(d, t)| format!("{}.{}", d, t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(q: &str) -> Stmt {
        crate::parse_script(q).unwrap().remove(0).stmt
    }

    #[test]
    fn a_database_is_needed() {
        for q in ["SELECT * FROM t", "SELECT 1 FROM d.t WHERE a = (SELECT MIN(b) FROM u)", "SELECT * FROM (SELECT * FROM t) x", "WITH q AS (SELECT * FROM t) SELECT * FROM q", "INSERT INTO t VALUES (1)", "INSERT INTO d.t SELECT * FROM u",
            "UPDATE t SET a = 1", "UPDATE d.t JOIN u ON 1 SET a = 1", "DELETE FROM t", "REPLACE INTO t VALUES (1)", "CREATE TABLE t (a INT)", "CREATE TABLE d.t LIKE u", "CREATE TABLE d.t AS SELECT * FROM u", "DROP TABLE d.t, u", "TRUNCATE TABLE t",
            "ALTER TABLE t ADD a INT", "CREATE INDEX i ON t (a)", "RENAME TABLE d.t TO u", "SHOW TABLES", "SHOW COLUMNS FROM t", "SHOW CREATE TABLE t", "EXPLAIN SELECT * FROM t", "CREATE VIEW v AS SELECT 1", "ANALYZE TABLE t"] {
            assert!(needs_database(&read(q)), "{}", q);
        }
        for q in ["SELECT 1", "SELECT * FROM d.t", "WITH q AS (SELECT 1 a) SELECT * FROM q", "WITH RECURSIVE q AS (SELECT 1 a UNION ALL SELECT a + 1 FROM q WHERE a < 3) SELECT * FROM q", "SELECT * FROM (SELECT 1 a) x", "INSERT INTO d.t VALUES (1)", "SHOW TABLES FROM d", "SHOW DATABASES", "BEGIN", "SHOW COLUMNS FROM d.t"] {
            assert!(!needs_database(&read(q)), "{}", q);
        }
    }

    #[test]
    fn what_must_be_there() {
        let of = |q: &str| { let st = read(q); let mut l: Vec<String> = must_be_there(&st, "x").iter().map(|(d, t)| format!("{}.{}", d, t)).collect(); l.sort(); l.join(" ") };
        for (q, want) in [("SELECT * FROM t JOIN d.u", "d.u x.t"), ("INSERT INTO t SELECT * FROM d.u", "d.u x.t"), ("EXPLAIN DELETE FROM t", "x.t"), ("CREATE TABLE a LIKE b", "x.b"), ("DROP TABLE t", ""), ("ALTER TABLE t ADD a INT", ""),
            ("SELECT * FROM information_schema.tables", ""), ("WITH RECURSIVE q AS (SELECT 1 a UNION ALL SELECT a + 1 FROM q WHERE a < 3) SELECT * FROM q", "")] {
            assert_eq!(of(q), want, "{}", q);
        }
    }

    #[test]
    fn a_dot_inside_one_quoted_name_still_needs_a_default_database() {
        assert!(needs_database(&read("CREATE TABLE `archive.users` (id INT)")));
        assert!(needs_database(&read("INSERT INTO `archive.users` VALUES (1)")));
        assert!(!needs_database(&read("CREATE TABLE `archive`.`users` (id INT)")));
        let st = read("INSERT INTO `archive.users` VALUES (1)");
        assert_eq!(must_be_there(&st, "app"), vec![("app", "archive.users")]);
    }
}
