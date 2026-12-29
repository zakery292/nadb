//! CHECK constraints (M3.8). The catalog keeps a table as its CREATE TABLE
//! text, so the constraints are in it already; here they get their names,
//! are looked at when a table is made or changed, and are asked for every
//! row written. As in MySQL they are asked in the order of their names, a
//! NULL answer passes, and one that is NOT ENFORCED is never asked.

use std::sync::Arc;

use crate::ast::*;
use crate::catalog::{Catalog, TableDef};
use crate::eval::{Ctx, Modes};
use crate::lexer::{tokenize, Tok};
use crate::value::Value;

/// One constraint of a table, ready to be asked.
#[derive(Clone)]
pub struct CheckDef {
    pub name: String,
    pub expr: Expr,
    /// The expression as written, for information_schema.
    pub src: String,
    pub enforced: bool,
    /// The expression with its dates, JSON and ENUM values made plain and
    /// the collations it compares under; or why nadb cannot ask it.
    ready: Result<(Expr, Modes), String>,
}

/// (Without what is worked out: `TableDef::shape` compares definitions.)
impl std::fmt::Debug for CheckDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Check({:?}, {:?}, {})", self.name, self.expr, self.enforced)
    }
}

impl CheckDef {
    /// Was this very condition asked of the rows of `old` already? (By its
    /// name alone, one dropped and made anew with another condition was.)
    pub fn asked_in(&self, old: &TableDef) -> bool {
        old.checks.iter().any(|c| c.active() && c.name.eq_ignore_ascii_case(&self.name) && c.expr == self.expr)
    }

    /// Is it asked? One that MySQL would have refused is not: only a table
    /// made before nadb enforced CHECK can hold it (doc 10).
    pub fn active(&self) -> bool {
        self.enforced && self.ready.is_ok()
    }
}

/// The names of a CREATE TABLE's constraints: an unnamed one is
/// `<table>_chk_<n>`, n counting the unnamed ones.
pub fn names(ct: &CreateTable, short: &str) -> Vec<String> {
    let mut n = 0;
    let name = |c: &Check| {
        c.name.clone().unwrap_or_else(|| {
            n += 1;
            format!("{}_chk_{}", short, n)
        })
    };
    ct.checks.iter().map(name).collect()
}

/// The constraints of `t`, in the order they are asked.
pub(crate) fn defs(ct: &CreateTable, t: &TableDef) -> Vec<CheckDef> {
    if ct.checks.is_empty() {
        return Vec::new();
    }
    let short = t.name.rsplit('.').next().unwrap_or(&t.name);
    let table = Arc::new(t.clone());
    let mut out: Vec<CheckDef> = ct
        .checks
        .iter()
        .zip(names(ct, short))
        .map(|(c, name)| {
            let ready = refused(c, &name, t).map_or_else(|| crate::query::for_check(&c.expr, &table), Err);
            CheckDef { name, expr: c.expr.clone(), src: c.src.clone(), enforced: c.enforced, ready }
        })
        .collect();
    out.sort_by_key(|c| c.name.to_lowercase());
    out
}

/// A table made or changed: every constraint must be one MySQL takes, under
/// a name no other in the database has.
pub(crate) fn validate(t: &TableDef, cat: &Catalog) -> Result<(), String> {
    let dup = |n: &str| Err(format!("Duplicate check constraint name '{}'.", n));
    for (i, c) in t.checks.iter().enumerate() {
        if t.checks[..i].iter().any(|x| x.name.eq_ignore_ascii_case(&c.name)) {
            return dup(&c.name);
        }
        if let Err(e) = &c.ready {
            return Err(crate::exec::compared_in_write(e.clone()));
        }
    }
    if t.checks.is_empty() {
        return Ok(());
    }
    let db = |n: &str| n.split_once('.').map(|(d, _)| d.to_string());
    let own = db(&t.name);
    for o in cat.tables.values().filter(|o| !o.checks.is_empty() && o.id != t.id && db(&o.name) == own) {
        if let Some(c) = t.checks.iter().find(|c| o.checks.iter().any(|x| x.name.eq_ignore_ascii_case(&c.name))) {
            return dup(&c.name);
        }
    }
    Ok(())
}

/// A row about to be written, generated columns filled in.
pub(crate) fn check_row(t: &TableDef, vals: &[Value], ctx: &mut Ctx) -> Result<(), String> {
    if !t.checks.is_empty() {
        check_some(t, &t.checks.iter().filter(|c| c.enforced).collect::<Vec<_>>(), vals, ctx)?;
    }
    VIEW_CHECKS.with(|v| {
        let v = v.borrow();
        let look = |_: Option<&str>, n: &str| t.column(n).map(|i| vals[i].clone());
        for c in v.iter().filter(|c| c.table == t.name) {
            let (e, modes) = c.ready.as_ref().map_err(|e| e.clone())?;
            let before = std::mem::replace(&mut ctx.modes, modes.clone());
            let r = crate::eval::eval(e, &look, ctx);
            ctx.modes = before;
            // (A row the view would not show fails, NULL too.)
            if crate::eval::truth(&r?) != Some(true) {
                return Err(format!("CHECK OPTION failed '{}'", c.view));
            }
        }
        Ok(())
    })
}

/// A row written through a view WITH CHECK OPTION must meet its WHERE.
struct ViewCheck {
    table: String,
    view: String,
    ready: Result<(Expr, Modes), String>,
}

thread_local!(static VIEW_CHECKS: std::cell::RefCell<Vec<ViewCheck>> = const { std::cell::RefCell::new(Vec::new()) });

/// Run `f` (a write through a view) with the checks of its rows on: each
/// (table, view, condition over the table's columns).
pub(crate) fn with_view_checks<T>(cat: &crate::catalog::Catalog, list: Vec<crate::views::ViewCheck>, f: impl FnOnce() -> T) -> T {
    if list.is_empty() {
        return f();
    }
    let ready: Vec<ViewCheck> = list
        .into_iter()
        .map(|(table, view, e)| {
            let ready = match cat.get(&table) {
                Some(t) => crate::query::for_check(&e, t),
                None => Err(format!("table {} does not exist", table)),
            };
            ViewCheck { table, view, ready }
        })
        .collect();
    struct Restore(Vec<ViewCheck>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let old = std::mem::take(&mut self.0);
            VIEW_CHECKS.with(|v| *v.borrow_mut() = old);
        }
    }
    let _restore = Restore(VIEW_CHECKS.with(|v| std::mem::replace(&mut *v.borrow_mut(), ready)));
    f()
}

pub(crate) fn check_some(t: &TableDef, checks: &[&CheckDef], vals: &[Value], ctx: &mut Ctx) -> Result<(), String> {
    let look = |_: Option<&str>, n: &str| t.column(n).map(|i| vals[i].clone());
    let _usual = crate::rare::Digits::usual();
    for c in checks {
        let Ok((e, modes)) = &c.ready else { continue };
        let before = std::mem::replace(&mut ctx.modes, modes.clone());
        // A conversion that fails inside a strict CHECK is a
        // constraint violation. Keep any earlier column error intact.
        let watch = crate::query::STRICT_WRITE.get() && !ctx.more.has_truncated();
        let v = crate::eval::eval(e, &look, ctx);
        ctx.modes = before;
        if watch && ctx.more.has_truncated() || v.as_ref().is_err_and(|e| e.starts_with("Incorrect DATETIME value")) || crate::eval::truth(&v?) == Some(false) {
            return Err(violated(&c.name));
        }
    }
    Ok(())
}

fn violated(name: &str) -> String {
    format!("Check constraint '{}' is violated.", name)
}

/// Is this the error of a row that fails a constraint? (INSERT IGNORE
/// leaves such a row out.)
pub(crate) fn is_violation(e: &str) -> bool {
    (e.starts_with("Check constraint '") && e.ends_with("' is violated.")) || e.starts_with("CHECK OPTION failed '")
}

/// Functions a constraint cannot call (MySQL's list: what they give is not
/// decided by the row).
const REFUSED: &[&str] = &[
    "now", "curdate", "curtime", "utc_date", "utc_time", "utc_timestamp", "unix_timestamp", "rand", "uuid", "uuid_short", "random_bytes", "user", "current_user", "session_user", "system_user", "current_role", "database", "schema",
    "sysdate", "session", "version", "connection_id", "last_insert_id", "found_rows", "row_count", "sleep", "benchmark", "get_lock", "release_lock", "release_all_locks", "is_free_lock", "is_used_lock", "load_file", "values", "name_const", "statement_digest",
    "statement_digest_text", "roles_graphml", "icu_version", "master_pos_wait", "source_pos_wait", "wait_for_executed_gtid_set",
];

/// Those of them that a DEFAULT may call.
const IN_DEFAULT: &[&str] = &[
    "now", "curdate", "curtime", "utc_date", "utc_time", "utc_timestamp", "unix_timestamp", "rand", "uuid", "uuid_short", "random_bytes", "user", "current_user", "session_user", "system_user", "current_role", "database", "connection_id",
];

/// Does `e` read a user or system variable?
pub(crate) fn has_variable(e: &Expr) -> bool {
    let mut any = false;
    crate::query::walk(e, &mut |x| any |= matches!(x, Expr::Col(_, n) if n.starts_with('@')));
    any
}

/// The function an expression calls, by MySQL's name for it.
fn called(e: &Expr) -> Option<String> {
    let n = match e {
        Expr::Keyword(n, _) | Expr::Func(n, _) => n.to_ascii_lowercase(),
        _ => return None,
    };
    Some(match n.as_str() {
        "current_timestamp" | "localtime" | "localtimestamp" => "now".into(),
        "current_date" => "curdate".into(),
        "current_time" => "curtime".into(),
        "schema" => "database".into(),
        _ => n,
    })
}

/// The function a generated column, or the DEFAULT of one, cannot call.
pub(crate) fn disallowed(e: &Expr, default: bool) -> Option<String> {
    let mut found = None;
    crate::query::walk(e, &mut |e| {
        if let Some(f) = called(e).filter(|f| REFUSED.contains(&f.as_str()) && !(default && IN_DEFAULT.contains(&f.as_str()))) {
            found.get_or_insert(f);
        }
    });
    found
}

/// Why MySQL would refuse the constraint, if it would.
fn refused(c: &Check, name: &str, t: &TableDef) -> Option<String> {
    let mut why: Option<String> = None;
    if crate::query::has_subquery(&c.expr) {
        return Some(format!("An expression of a check constraint '{}' contains disallowed function.", name));
    }
    let mut cols: Vec<String> = Vec::new();
    crate::query::walk(&c.expr, &mut |e| {
        let f = match e {
            Expr::Func(..) if crate::query::is_agg(e) => {
                why.get_or_insert_with(|| "Invalid use of group function".into());
                return;
            }
            Expr::Keyword(..) | Expr::Func(..) => called(e).unwrap_or_default(),
            Expr::Col(_, n) if n.starts_with('@') => {
                why.get_or_insert_with(|| format!("An expression of a check constraint '{}' cannot refer to a user or system variable.", name));
                return;
            }
            Expr::Col(_, n) => {
                cols.push(n.clone());
                return;
            }
            _ => return,
        };
        if REFUSED.contains(&f.as_str()) {
            why.get_or_insert_with(|| format!("An expression of a check constraint '{}' contains disallowed function: {}.", name, f));
        }
    });
    if why.is_some() {
        return why;
    }
    for n in &cols {
        let Some(i) = t.column(n) else { return Some(format!("Check constraint '{}' refers to non-existing column '{}'.", name, n)) };
        if t.columns[i].auto_increment {
            return Some(format!("Check constraint '{}' cannot refer to an auto-increment column.", name));
        }
        if c.column.as_ref().is_some_and(|own| !own.eq_ignore_ascii_case(n)) {
            return Some(format!("Column check constraint '{}' references other column.", name));
        }
        for (k, fk) in t.foreign_keys.iter().enumerate() {
            let writes = |a: &Option<FkAction>, cascade: bool| matches!(a, Some(FkAction::SetNull | FkAction::SetDefault)) || cascade && matches!(a, Some(FkAction::Cascade));
            if fk.columns.iter().any(|x| x.eq_ignore_ascii_case(n)) && (writes(&fk.on_update, true) || writes(&fk.on_delete, false)) {
                let fk_name = crate::fk::fk_name(&t.name, &t.foreign_keys, k);
                return Some(format!("Column '{}' cannot be used in a check constraint '{}': needed in a foreign key constraint '{}' referential action.", n, name, fk_name));
            }
        }
    }
    (!boolean(&c.expr)).then(|| format!("An expression of non-boolean type specified to a check constraint '{}'.", name))
}

/// Does the expression give true or false by its form (MySQL takes no other)?
fn boolean(e: &Expr) -> bool {
    match e {
        Expr::Lit(Lit::Bool(_)) | Expr::In { .. } | Expr::Between { .. } | Expr::Like { .. } | Expr::Is { .. } => true,
        Expr::Unary(o, _) => *o == "not",
        Expr::Binary(o, ..) => matches!(o.as_str(), "=" | "<" | ">" | "<=" | ">=" | "<>" | "!=" | "<=>" | "and" | "or" | "xor"),
        Expr::Func(n, _) => matches!(n.as_str(), "regexp_like" | "isnull" | "json_valid" | "json_contains" | "json_contains_path" | "json_overlaps" | "json_schema_valid" | crate::jsonfn::MEMBER_OF),
        _ => false,
    }
}

/// The text of a table's constraint names after a rename: those of the form
/// `<old>_chk_<n>` and `<old>_ibfk_<any>` follow the table, as in MySQL.
pub(crate) fn rename_own(sql: &str, old: &str, new: &str) -> Result<String, String> {
    let toks = tokenize(sql).map_err(|e| format!("{:?}", e))?;
    let mut out = sql.to_string();
    for w in toks.windows(3).rev() {
        let (Tok::Word(a), Tok::Word(n) | Tok::Quoted(n), Tok::Word(c)) = (&w[0].tok, &w[1].tok, &w[2].tok) else { continue };
        let kind = if c.eq_ignore_ascii_case("CHECK") { "chk" } else { "ibfk" };
        if !a.eq_ignore_ascii_case("CONSTRAINT") || kind == "ibfk" && !c.eq_ignore_ascii_case("FOREIGN") {
            continue;
        }
        if let Some(k) = n.strip_prefix(&format!("{}_{}_", old, kind)).filter(|k| !k.is_empty() && (kind == "ibfk" || k.bytes().all(|b| b.is_ascii_digit()))) {
            out.replace_range(w[1].start..w[1].end, &format!("`{}_{}_{}`", new.replace('`', "``"), kind, k));
        }
    }
    Ok(out)
}

/// Where inline constraints lie in a column's text: `[CONSTRAINT [name]]
/// CHECK (...) [[NOT] ENFORCED]`, as byte ranges.
pub(crate) fn inline_spans(src: &str) -> Result<Vec<(usize, usize)>, String> {
    let toks = tokenize(src).map_err(|e| format!("{:?}", e))?;
    let word = |i: usize, w: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w));
    let mut out = Vec::new();
    let mut depth = 0;
    let mut i = 0;
    while i < toks.len() {
        match &toks[i].tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            _ if depth == 0 && word(i, "CHECK") && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Sym("("))) => {
                let first = if i > 0 && word(i - 1, "CONSTRAINT") { i - 1 } else if i > 1 && word(i - 2, "CONSTRAINT") { i - 2 } else { i };
                let mut d = 0;
                i += 1;
                while i < toks.len() {
                    match &toks[i].tok {
                        Tok::Sym("(") => d += 1,
                        Tok::Sym(")") => d -= 1,
                        _ => {}
                    }
                    if d == 0 {
                        break;
                    }
                    i += 1;
                }
                if word(i + 1, "ENFORCED") {
                    i += 1;
                } else if word(i + 1, "NOT") && word(i + 2, "ENFORCED") {
                    i += 2;
                }
                let mut end = toks[i.min(toks.len() - 1)].end;
                // (`/*!80016 NOT ENFORCED */`: the comment's end is no token.)
                let rest = &src[end..];
                if rest.trim_start().starts_with("*/") {
                    end += rest.len() - rest.trim_start().len() + 2;
                }
                let start = toks[first].start;
                out.push((start, end));
            }
            _ => {}
        }
        i += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::exec::{commit_prepared, prepare_insert, Batch};
    use crate::testkit::Db;

    /// Answers and texts measured on MySQL 8.0.45.
    #[test]
    fn every_write_is_checked() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT CHECK (a > 0), b INT CONSTRAINT bb CHECK (b < 10) NOT ENFORCED, c INT NOT NULL DEFAULT 5 CHECK (c <> 3) COMMENT 'x', CHECK (a < c), CONSTRAINT zz CHECK (a + b < 100))");
        assert_eq!(d.err("INSERT INTO t VALUES (1,0,1,5)"), "Check constraint 't_chk_1' is violated.");
        assert_eq!(d.err("INSERT INTO t VALUES (1,9,1,5)"), "Check constraint 't_chk_3' is violated.");
        d.ok("INSERT INTO t VALUES (1,NULL,99,5)"); // NULL passes; bb is not enforced
        assert_eq!(d.err("INSERT INTO t VALUES (2,1,99,5)"), "Check constraint 'zz' is violated.");
        assert_eq!(d.ok("INSERT IGNORE INTO t VALUES (2,1,1,5),(3,-1,1,5),(4,1,1,3)").affected, 1);
        assert_eq!(d.err("INSERT INTO t VALUES (2,-1,1,5) ON DUPLICATE KEY UPDATE a=1"), "Check constraint 't_chk_1' is violated.");
        assert_eq!(d.err("INSERT INTO t VALUES (2,1,1,5) ON DUPLICATE KEY UPDATE a=-1"), "Check constraint 't_chk_1' is violated.");
        assert_eq!(d.ok("INSERT IGNORE INTO t VALUES (2,1,1,5) ON DUPLICATE KEY UPDATE a=-1").affected, 0);
        assert!(d.err("REPLACE INTO t VALUES (2,-1,1,5)").contains("t_chk_1"));
        assert!(d.err("UPDATE t SET a=-5 WHERE id=2").contains("t_chk_1"));
        assert!(d.err("INSERT INTO t SELECT id+10, -1, b, c FROM t").contains("t_chk_1"));
        assert_eq!(d.q("SELECT * FROM t ORDER BY id"), "1|NULL|99|5, 2|1|1|5");
        assert_eq!(
            d.q("SELECT CONSTRAINT_NAME, ENFORCED FROM information_schema.TABLE_CONSTRAINTS WHERE CONSTRAINT_TYPE='CHECK' ORDER BY 1"),
            "bb|NO, t_chk_1|YES, t_chk_2|YES, t_chk_3|YES, zz|YES"
        );
        assert_eq!(d.q("SELECT CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS WHERE CONSTRAINT_NAME='t_chk_3'"), "(a < c)");
    }

    #[test]
    fn prepared_rows_are_checked() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT, CHECK (a <> 700))");
        let go = |sql: &str| {
            let crate::ast::Stmt::Insert(ins) = Db::stmt(sql) else { panic!() };
            prepare_insert(&ins, &d.cat(), &d.s, "2026-01-01 00:00:00", 4, 7).map(|p| p.map(|p| commit_prepared(&ins, p, &d.cat(), &d, &mut Batch::default()).unwrap().affected))
        };
        let rows = |n: usize| (0..n).map(|i| format!("({},{})", i, i)).collect::<Vec<_>>().join(",");
        assert_eq!(go(&format!("INSERT INTO t VALUES {}", rows(700))), Ok(Some(700)));
        assert_eq!(go(&format!("INSERT INTO t VALUES {}", rows(1000))), Err("Check constraint 't_chk_1' is violated.".into()));
        // A row to be left out: the serial path does it.
        assert_eq!(go(&format!("INSERT IGNORE INTO t VALUES {}", rows(1000))), Ok(None));
        assert_eq!(d.ok(&format!("INSERT IGNORE INTO t VALUES {}", rows(1000))).affected, 999);
    }

    #[test]
    fn types_and_collations_compare_as_in_a_query() {
        let d = Db::new();
        d.ok("CREATE TABLE y (id INT PRIMARY KEY, a ENUM('x','y') CHECK (a='x'), b JSON CHECK (b->'$.a' > 1), t VARCHAR(10) CHECK (t = 'abc'), u VARCHAR(10) COLLATE utf8mb4_bin CHECK (u = 'abc'), d DATETIME CHECK (d > '2020-1-1'), g INT GENERATED ALWAYS AS (id*2) STORED CHECK (g < 100))");
        for (row, bad) in [("id,a) VALUES (1,'y')", 1), ("id,a) VALUES (1,2)", 1), ("id,b) VALUES (1,'{\"a\":1}')", 2), ("id,u) VALUES (1,'ABC')", 4), ("id,d) VALUES (1,'2020-01-01')", 5), ("id) VALUES (50)", 6)] {
            assert_eq!(d.err(&format!("INSERT INTO y ({}", row)), format!("Check constraint 'y_chk_{}' is violated.", bad));
        }
        d.ok("INSERT INTO y (id,a,b,t,u,d) VALUES (1,'X','{\"a\":2}','ABC','abc','2020-01-02')");
        assert!(d.err("UPDATE y SET id=60").contains("y_chk_6"));
    }

    #[test]
    fn alter_adds_drops_and_enforces() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT CHECK (a > 0), b INT)");
        d.ok("INSERT INTO t VALUES (1,5,5)");
        assert_eq!(d.err("ALTER TABLE t ADD CHECK (a > 100)"), "Check constraint 't_chk_2' is violated.");
        d.ok("ALTER TABLE t ADD CONSTRAINT late CHECK (a > 100) NOT ENFORCED");
        assert_eq!(d.err("ALTER TABLE t ALTER CHECK late ENFORCED"), "Check constraint 'late' is violated.");
        d.ok("ALTER TABLE t ADD CHECK (b < 10), MODIFY a BIGINT CHECK (a <> 50)");
        assert!(d.err("UPDATE t SET b=10").contains("t_chk_2"));
        assert!(d.err("UPDATE t SET a=50").contains("t_chk_3"));
        assert!(d.err("UPDATE t SET a=0").contains("t_chk_1"));
        assert_eq!(d.err("ALTER TABLE t DROP CHECK nope"), "Check constraint 'nope' is not found in the table.");
        assert_eq!(d.err("ALTER TABLE t DROP CONSTRAINT nope"), "Constraint 'nope' does not exist.");
        assert_eq!(d.err("ALTER TABLE t RENAME COLUMN b TO z"), "Check constraint 't_chk_2' uses column 'b', hence column cannot be dropped or renamed.");
        d.ok("ALTER TABLE t ALTER CONSTRAINT t_chk_1 NOT ENFORCED");
        d.ok("UPDATE t SET a=-1");
        d.ok("ALTER TABLE t DROP COLUMN b, DROP CHECK t_chk_1"); // its own check goes with b
        d.ok("ALTER TABLE t DROP CONSTRAINT late");
        assert!(d.err("UPDATE t SET a=50").contains("t_chk_3"));
        // The generated names follow the table.
        d.ok("RENAME TABLE t TO u");
        assert!(d.err("UPDATE u SET a=50").contains("u_chk_3"));
    }

    #[test]
    fn what_mysql_refuses_is_refused() {
        let d = Db::new();
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, CONSTRAINT taken CHECK (id > 0))");
        for (body, why) in [
            ("CONSTRAINT Taken CHECK (id>0)", "Duplicate check constraint name 'Taken'."),
            ("a INT CHECK (id>0)", "Column check constraint 't_chk_1' references other column."),
            ("CHECK (nope>0)", "Check constraint 't_chk_1' refers to non-existing column 'nope'."),
            ("CHECK (id+1)", "An expression of non-boolean type specified to a check constraint 't_chk_1'."),
            ("CHECK (id > (SELECT 1))", "An expression of a check constraint 't_chk_1' contains disallowed function."),
            ("CHECK (@x > 0)", "An expression of a check constraint 't_chk_1' cannot refer to a user or system variable."),
            ("CHECK (id < NOW())", "An expression of a check constraint 't_chk_1' contains disallowed function: now."),
            ("CHECK (RAND() < 1)", "An expression of a check constraint 't_chk_1' contains disallowed function: rand."),
            ("CHECK (COUNT(*) > 1)", "Invalid use of group function"),
            ("n INT AUTO_INCREMENT, KEY(n), CHECK (n > 0)", "Check constraint 't_chk_1' cannot refer to an auto-increment column."),
            ("q INT, CHECK (q>1), FOREIGN KEY (q) REFERENCES p(id) ON DELETE SET NULL", "Column 'q' cannot be used in a check constraint 't_chk_1': needed in a foreign key constraint 't_ibfk_1' referential action."),
        ] {
            assert_eq!(d.err(&format!("CREATE TABLE t (id INT PRIMARY KEY, {})", body)), why);
        }
    }

    /// Tables of an older nadb, which kept a CHECK and did not ask it: they
    /// open; the constraint holds for what is written from now on; one that
    /// could not be made today stays off, and is listed so.
    #[test]
    fn another_condition_under_the_same_name() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, v INT, CONSTRAINT c CHECK (v > 0))");
        d.ok("INSERT INTO t VALUES (1,1)");
        for more in ["", ", ADD COLUMN x INT", ", ADD COLUMN x INT DEFAULT 3"] {
            let e = d.err(&format!("ALTER TABLE t DROP CHECK c, ADD CONSTRAINT c CHECK (v > 10){}", more));
            assert!(e.contains("'c' is violated"), "{}: {}", more, e);
        }
        assert!(d.err("INSERT INTO t VALUES (2,0)").contains("'c' is violated"));
        d.ok("ALTER TABLE t DROP CHECK c, ADD CONSTRAINT c CHECK (v < 10), ADD COLUMN x INT");
        assert!(d.err("INSERT INTO t VALUES (2,11,1)").contains("'c' is violated"));
        assert_eq!(d.q("SELECT * FROM t"), "1|1|NULL");
    }

    #[test]
    fn older_tables_open() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT)");
        d.ok("INSERT INTO t VALUES (1,-1)");
        let mut v = 1u32.to_be_bytes().to_vec();
        v.extend_from_slice(b"CREATE TABLE t (id INT PRIMARY KEY, a INT, CHECK (a > 0), CONSTRAINT odd CHECK (a < RAND()))");
        d.put(crate::catalog::catalog_table_key("app.t"), v);
        assert_eq!(d.q("SELECT * FROM t"), "1|-1");
        assert!(d.err("INSERT INTO t VALUES (2,-1)").contains("t_chk_1"));
        d.ok("INSERT INTO t VALUES (2,1)");
        assert_eq!(d.q("SELECT CONSTRAINT_NAME, ENFORCED FROM information_schema.TABLE_CONSTRAINTS WHERE CONSTRAINT_TYPE='CHECK' ORDER BY 1"), "odd|NO, t_chk_1|YES");
        assert!(d.err("ALTER TABLE t ADD COLUMN c INT").contains("disallowed function: rand"));
        // (One that writes the rows again; without that they are not asked.)
        assert!(d.err("ALTER TABLE t ADD COLUMN c INT DEFAULT 3, DROP CHECK odd").contains("'t_chk_1' is violated"));
        d.ok("DELETE FROM t WHERE id=1");
        d.ok("ALTER TABLE t ADD COLUMN c INT, DROP CHECK odd");
    }
}
