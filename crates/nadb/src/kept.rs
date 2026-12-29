//! What a prepared statement keeps of the session, as in MySQL.

/// Set once, when the client prepares it: there is no way to change one.
/// Whatever happens to its tables later, it means the same database, and its
/// texts compare the same way; what is made anew for a changed table is only
/// the types of its parameters (typed.rs) and its plan.
#[derive(Clone, Debug)]
pub struct Kept {
    /// None: no database was chosen. It is not the one of later.
    db: Option<String>,
    /// The collation of its texts and parameters (Rare::names).
    names: u16,
    /// Its text, with sql_mode's reading of it (ansi.rs).
    text: String,
}

impl Kept {
    /// `db`: of the session, "" if none is chosen.
    pub fn at_prepare(db: &str, names: u16, text: String) -> Kept {
        Kept { db: (!db.is_empty()).then(|| db.to_string()), names, text }
    }
    /// The database, "" if there was none.
    pub fn db(&self) -> &str {
        self.db.as_deref().unwrap_or("")
    }
    pub fn names(&self) -> u16 {
        self.names
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// The session's own values while a prepared statement runs with those it
/// keeps. What the statement changes in the session is written here.
#[derive(Clone, Debug)]
pub struct Aside {
    pub db: String,
    pub names: u16,
}

/// What MySQL 8.0 prepares neither with PREPARE nor for a driver (1295); it
/// was asked, compat/parts/unprepared.js. A text of comments only is one too.
pub fn never(sql: &str) -> bool {
    use nadb_sql::lexer::{tokenize, Tok};
    let Ok(toks) = tokenize(sql) else { return false };
    let mut w: Vec<String> = Vec::new();
    for t in &toks {
        match &t.tok {
            Tok::Word(x) => w.push(x.to_ascii_uppercase()),
            Tok::Sym(";") if w.is_empty() => return false,
            Tok::Sym(";") | Tok::End => break,
            Tok::Sym("=") => w.push("=".into()),
            _ => w.push(String::new()),
        }
        // (An INSERT may be long; only CREATE and ALTER say late what they make.)
        if w.len() >= 24 || w.len() >= 4 && !matches!(w[0].as_str(), "CREATE" | "ALTER") {
            break;
        }
    }
    let at = |i: usize| w.get(i).map_or("", |x| x.as_str());
    match at(0) {
        "" => w.is_empty() && !sql.trim().is_empty(),
        "USE" | "BEGIN" | "SAVEPOINT" | "RELEASE" | "LOCK" | "UNLOCK" | "XA" | "PREPARE" | "EXECUTE" | "DEALLOCATE" | "PURGE" | "HANDLER" | "CHECK" | "HELP" | "IMPORT" | "RESTART" | "SHUTDOWN" | "SIGNAL" | "RESIGNAL" | "GET" | "CLONE" => true,
        "START" => matches!(at(1), "TRANSACTION" | "GROUP_REPLICATION"),
        "STOP" => at(1) == "GROUP_REPLICATION",
        "ROLLBACK" => at(1) == "TO" || at(1) == "WORK" && at(2) == "TO",
        "LOAD" => matches!(at(1), "DATA" | "XML"),
        "SHOW" => matches!(at(1), "WARNINGS" | "ERRORS" | "COUNT"),
        "EXPLAIN" | "DESCRIBE" | "DESC" => at(1) == "FOR" && at(2) == "CONNECTION",
        "INSTALL" | "UNINSTALL" => at(1) == "COMPONENT",
        verb @ ("CREATE" | "ALTER" | "DROP") => {
            // What is made stands behind OR REPLACE and DEFINER = who.
            const KINDS: &[&str] = &["TABLE", "TEMPORARY", "INDEX", "UNIQUE", "FULLTEXT", "VIEW", "DATABASE", "SCHEMA", "USER", "ROLE", "PROCEDURE", "FUNCTION", "AGGREGATE", "TRIGGER", "EVENT", "SERVER", "TABLESPACE", "UNDO", "LOGFILE", "RESOURCE", "SPATIAL", "INSTANCE", "PREPARE"];
            let of = (1..w.len()).find(|i| KINDS.contains(&at(*i)) && at(i - 1) != "=");
            match of.map_or("", |i| at(i)) {
                "PREPARE" | "ROLE" | "PROCEDURE" | "FUNCTION" | "AGGREGATE" | "TRIGGER" | "EVENT" | "SERVER" | "TABLESPACE" | "UNDO" | "LOGFILE" | "RESOURCE" => true,
                "SPATIAL" => of.is_some_and(|i| at(i + 1) == "REFERENCE"),
                "VIEW" | "DATABASE" | "SCHEMA" => verb == "ALTER",
                _ => false,
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn some_are_never_prepared() {
        for q in ["USE d", " use d;", "/* c */ USE d", "/*!50000 USE d */", "-- c", "BEGIN WORK", "START TRANSACTION", "ROLLBACK TO s", "ROLLBACK WORK TO SAVEPOINT s", "LOCK TABLES t READ", "SHOW COUNT(*) WARNINGS", "DROP PREPARE p", "ALTER VIEW v AS SELECT 1", "ALTER SCHEMA d CHARACTER SET utf8mb4",
            "ALTER ALGORITHM=MERGE DEFINER=root@`%` SQL SECURITY INVOKER VIEW v AS SELECT 1", "CREATE DEFINER=`event`@`%` PROCEDURE p() SELECT 1", "CREATE OR REPLACE SPATIAL REFERENCE SYSTEM 1 NAME 'x'", "LOAD DATA INFILE 'x' INTO TABLE t", "CREATE ROLE r"] {
            assert!(super::never(q), "{}", q);
        }
        for q in ["", ";", "SELECT 1", "ROLLBACK", "ROLLBACK WORK", "COMMIT", "START REPLICA", "SHOW TABLES", "CREATE TABLE event (id INT)", "CREATE TABLE t (role INT)", "ALTER TABLE t ADD trigger_id INT", "CREATE DEFINER=root VIEW v AS SELECT 1", "CREATE USER `role`", "CREATE DATABASE d", "DROP DATABASE d",
            "LOAD INDEX INTO CACHE t", "CREATE SPATIAL INDEX i ON t (g)", "EXPLAIN SELECT 1", "DESCRIBE t", "CREATE DEFINER=event VIEW v AS SELECT 1", "ALTER USER u DEFAULT ROLE NONE"] {
            assert!(!super::never(q), "{}", q);
        }
    }
}
