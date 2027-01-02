//! Feature bit 55 protects definitions that a later Peacekeeper may have
//! to evaluate. A SELECT or the source rows of a write leave only values.
use crate::ast::{self, AlterAction, CreateTable, Expr, Stmt};
use crate::lexer::{tokenize, Tok};

fn new_function(name: &str) -> bool {
    name.eq_ignore_ascii_case("compress") || name.eq_ignore_ascii_case("validate_password_strength")
}

fn expression(e: &Expr) -> bool {
    let mut found = false;
    crate::query::walk(e, &mut |e| found |= matches!(e, Expr::Func(n, _) if new_function(n)));
    found
}

fn definition(ct: &CreateTable) -> bool {
    ct.columns.iter().any(|c| c.generated.as_ref().is_some_and(|(e, _)| expression(e))
        || matches!(&c.default, Some(ast::Default::Expr(e)) if expression(e)))
        || ct.checks.iter().any(|c| expression(&c.expr))
        || ct.indexes.iter().flat_map(|i| &i.parts).any(|p| p.expr.as_ref().is_some_and(expression))
}

/// Views, bodies of triggers and procedures, and ALTER COLUMN SET DEFAULT keep the SQL text.
pub fn calls(sql: &str) -> bool {
    tokenize(sql).is_ok_and(|tokens| tokens.windows(2).any(|p| {
        matches!(&p[0].tok, Tok::Word(w) | Tok::Quoted(w) if new_function(w)) && p[1].tok == Tok::Sym("(")
    }))
}

/// Called on the connection thread, before queueing a write.
pub fn stores(st: &Stmt) -> bool {
    match st {
        Stmt::CreateTable(ct) => definition(ct),
        Stmt::AlterTable(a) => a.actions.iter().any(|action| match action {
            AlterAction::Column { def, .. } | AlterAction::Add(def) => definition(def),
            AlterAction::Default { value: Some(s), .. } => calls(s),
            _ => false,
        }),
        Stmt::CreateView(v) => calls(&v.text),
        Stmt::CreateTrigger(t) => calls(&t.text),
        Stmt::CreateProcedure(p) => calls(&p.text),
        Stmt::Load(l) => matches!(&l.step, crate::load::Step::Rows(rows)
            if rows.iter().any(|(key, value)| restored(key, value))),
        _ => false,
    }
}

/// The same of JSON_TABLE, which a node before 0.1.8 cannot read: it would
/// load no catalog with it. Only what is kept as SQL can have one.
pub fn stores_json_table(st: &Stmt) -> bool {
    match st {
        Stmt::CreateView(v) => asks_json_table(&v.text),
        Stmt::CreateTrigger(t) => asks_json_table(&t.text),
        Stmt::CreateProcedure(p) => asks_json_table(&p.text),
        Stmt::Load(l) => matches!(&l.step, crate::load::Step::Rows(rows) if rows.iter().any(|(key, value)| restores_json_table(key, value))),
        _ => false,
    }
}

fn asks_json_table(sql: &str) -> bool {
    tokenize(sql).is_ok_and(|t| t.windows(2).any(|p| matches!(&p[0].tok, Tok::Word(w) if w.eq_ignore_ascii_case("json_table")) && p[1].tok == Tok::Sym("(")))
}

fn restores_json_table(key: &[u8], value: &[u8]) -> bool {
    key.strip_prefix(&[0; 6]).is_some_and(|k| k.first() == Some(&b'V'))
        && value.windows(10).any(|s| s.eq_ignore_ascii_case(b"json_table"))
        && kept(&String::from_utf8_lossy(&key[7..]), value).is_some_and(|s| asks_json_table(&s))
}

/// The SQL of a view, a trigger or a procedure in the catalog.
fn kept(name: &str, value: &[u8]) -> Option<String> {
    if let Ok(p) = crate::procs::Procedure::decode("", value) {
        return Some(p.made.text);
    }
    if crate::triggers::is_one(name) {
        return crate::triggers::stored_body(name, value);
    }
    crate::views::View::decode(name, value).ok().map(|v| v.text.clone())
}

fn restored(key: &[u8], value: &[u8]) -> bool {
    let Some([kind @ (b'T' | b't' | b'V' | b'L'), name @ ..]) = key.strip_prefix(&[0; 6]) else { return false };
    // Skip ordinary catalogs without decoding their definitions.
    if !value.windows(8).any(|s| s.eq_ignore_ascii_case(b"compress") || s.eq_ignore_ascii_case(b"validate")) {
        return false;
    }
    let table = |sql: &str| crate::parse_script(sql).map_or_else(|_| calls(sql), |p| p.iter().any(|p| stores(&p.stmt)));
    match *kind {
        b'T' | b't' => value.get(4..).and_then(|v| std::str::from_utf8(v).ok()).is_some_and(table),
        b'L' => crate::alter::copy_sql(value).is_some_and(|s| table(&s)),
        b'V' => {
            let name = String::from_utf8_lossy(name);
            if let Ok(p) = crate::procs::Procedure::decode("", value) {
                calls(&p.made.text)
            } else if crate::triggers::is_one(&name) {
                crate::triggers::stored_body(&name, value).is_some_and(|s| calls(&s))
            } else {
                crate::views::View::decode(&name, value).is_ok_and(|v| calls(&v.text))
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_saved_expressions_need_the_feature() {
        let needs = |sql| stores(&crate::parse_script(sql).unwrap().remove(0).stmt);
        assert!(!needs("SELECT COMPRESS('abc')"));
        assert!(!needs("INSERT INTO t VALUES (COMPRESS('abc'))"));
        assert!(!needs("CREATE TABLE t AS SELECT COMPRESS('abc') AS z"));
        assert!(!needs("CREATE TABLE t (z TEXT DEFAULT 'COMPRESS(x)')"));
        assert!(needs("CREATE TABLE t (v TEXT, z VARBINARY(100) AS (CoMpReSs /* bytes */ (v)) STORED)"));
        assert!(needs("CREATE TABLE t (z VARBINARY(100) DEFAULT (COMPRESS('abc')))"));
        assert!(needs("CREATE TABLE t (v TEXT, CHECK (LENGTH(COMPRESS(v)) < 100))"));
        assert!(needs("ALTER TABLE t ALTER z SET DEFAULT (COMPRESS('abc'))"));
        assert!(needs("ALTER TABLE t ADD z INT AS (VALIDATE_PASSWORD_STRENGTH(v)) STORED"));
        assert!(needs("CREATE VIEW v AS SELECT COMPRESS(z) AS x FROM t"));
        assert!(!needs("CREATE VIEW v AS SELECT UNCOMPRESS('COMPRESS(z)') AS x"));
        assert!(needs("CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.z=COMPRESS(NEW.v)"));
        assert!(needs("CREATE PROCEDURE p() SELECT COMPRESS('abc')"));
        assert!(!needs("CREATE PROCEDURE p() SELECT 'COMPRESS(x)'"));
    }

    #[test]
    fn restore_reads_view_trigger_and_procedure_definitions() {
        use crate::catalog::Reader;
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, v TEXT, z VARBINARY(100))");
        d.ok("CREATE VIEW v AS SELECT COMPRESS(v) AS z FROM t");
        d.ok("CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.z=COMPRESS(NEW.v)");
        d.ok("CREATE PROCEDURE p() SELECT COMPRESS('abc')");
        let start = crate::views::view_key("");
        let rows = d.scan(&start, &crate::catalog::prefix_end(&start), 10);
        assert_eq!(rows.len(), 3);
        for (k, v) in rows {
            assert!(restored(&k, &v), "{k:?}");
        }
    }

    #[test]
    fn what_keeps_a_json_table() {
        let keeps = |sql| stores_json_table(&crate::parse_script(sql).unwrap().remove(0).stmt);
        let from = "SELECT v FROM JSON_TABLE /* rows */ ('[1]', '$[*]' COLUMNS (v INT PATH '$')) j";
        let made = [format!("CREATE VIEW v AS {from}"), format!("CREATE PROCEDURE p() {from}"), format!("CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW SET NEW.v=({from})")];
        made.iter().for_each(|sql| assert!(keeps(sql), "{sql}"));
        for sql in [from, "CREATE VIEW v AS SELECT 'json_table(' AS v", "CREATE TABLE json_table (id INT)", &format!("CREATE TABLE t AS {from}")] {
            assert!(!keeps(sql), "{sql}");
        }
        // The same of a backup that is restored.
        use crate::catalog::Reader;
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        d.ok("CREATE VIEW plain AS SELECT 'json_table(' AS v");
        made.iter().for_each(|sql| { d.ok(sql); });
        let start = crate::views::view_key("");
        let rows = d.scan(&start, &crate::catalog::prefix_end(&start), 10);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().filter(|(k, v)| restores_json_table(k, v)).count(), 3);
    }

    #[test]
    fn a_generated_value_is_compressed_off_the_event_loop() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, v TEXT, z VARBINARY(512) AS (COMPRESS(v)) STORED)");
        let write = || d.ok("INSERT INTO t(id,v) VALUES (1,'abc')");
        let trial = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::fulltext::trial(0, write)));
        assert!(matches!(trial, Err(e) if e.is::<crate::fulltext::ManyWords>()));
        assert_eq!(write().affected, 1);
        assert_eq!(d.q("SELECT HEX(UNCOMPRESS(z)) FROM t"), "616263");
    }

    #[test]
    fn restore_checks_definitions_and_leaves_row_bytes_alone() {
        let key = crate::catalog::catalog_table_key("app.t");
        let mut val = 1u32.to_be_bytes().to_vec();
        val.extend_from_slice(b"CREATE TABLE t (v TEXT, z VARBINARY(100) AS (COMPRESS(v)) STORED)");
        assert!(restored(&key, &val));
        assert!(!restored(&crate::catalog::prefix(1, 0), &val));
        let load = crate::load::Load { id: "test".into(), step: crate::load::Step::Rows(vec![(key, val)].into()) };
        assert!(stores(&Stmt::Load(load)));
    }
}
