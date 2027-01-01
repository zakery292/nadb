//! What of MySQL nadb does not have: the words that show it in a statement,
//! what to say of it, and what to do in its place. The MySQL port answers
//! with it (1235, not "syntax error"), `nadb check` advises from it.
//!
//! A line: what shows it, its name, the advice. What shows it is one or more
//! of, parted by `|`: words that follow one another (`..`: with anything
//! between them), `=` before a statement's kind as check.rs names it, and
//! `=KIND: words` for both.

use nadb_sql::lexer::{tokenize, Tok, Token};

pub struct Missing {
    pub name: &'static str,
    pub instead: &'static str,
}

const ROUTINES: &str = "nadb runs procedures, but no stored functions yet, and a procedure stays as it was made: drop it and make it again. Send the statements from the application, in one transaction.";
const PROCEDURES: &str = "nadb runs procedures, but not all that MySQL's may hold (docs/20-procedures.md). Write the body without it, or do it in the application.";
const PARTITIONS: &str = "Leave out PARTITION BY: the table is then one, and answers the same. DROP PARTITION becomes a DELETE by the same column, which wants an index.";
const SEARCH: &str = "Use one FULLTEXT index on one TEXT column and a Boolean MATCH predicate in WHERE (doc 19).";
const REPLICAS: &str = "nadb copies every write to its other nodes itself: leave it out. To read all changes elsewhere, ask the application's own events.";
const FILES: &str = "Leave it out: nadb lays out its own files.";
const SERVERS: &str = "Leave it out: it is about how a MySQL server is run, and nadb is run in its own way (docs).";
const ACCOUNTS: &str = "Give each account its rights by GRANT, by hand.";

const LIST: &[(&str, &str, &str)] = &[
    ("=CREATE TRIGGER", "CREATE TRIGGER", "nadb runs triggers, but not all that MySQL's may hold (docs/14-triggers.md). Write the body without it, or do it in the application, in the same transaction as the write; for a value worked out from the row use a generated column or a DEFAULT, to refuse a row a CHECK."),
    ("=DROP TRIGGER", "DROP TRIGGER", "There is none of this name: leave it out, or write DROP TRIGGER IF EXISTS."),
    ("=CREATE PROCEDURE", "CREATE PROCEDURE", PROCEDURES),
    ("=CREATE FUNCTION|=ALTER PROCEDURE|=ALTER FUNCTION|=SIGNAL|=RESIGNAL", "a stored routine", ROUTINES),
    ("=DROP FUNCTION|=DROP EVENT", "a stored function or event", "There are none: leave it out, or write IF EXISTS."),
    ("=CREATE EVENT|=ALTER EVENT", "an event", "nadb has no event scheduler. Run it from cron or the application's own scheduler, from one place at a time."),
    ("=GET", "GET DIAGNOSTICS", "Take the error's number, state and text from the driver, or from SHOW WARNINGS."),
    ("=LOAD: LOAD INDEX", "LOAD INDEX INTO CACHE", "Leave it out: it only warms MyISAM's cache."),
    ("=LOAD", "LOAD DATA and LOAD XML", "Send the rows as INSERT ... VALUES (...), (...) of about a thousand each."),
    ("=IMPORT", "IMPORT TABLE", "Load the table's dump (CREATE TABLE and INSERT) with nadb restore."),
    ("INTO OUTFILE|INTO DUMPFILE", "SELECT ... INTO OUTFILE", "Read the rows with a client and write the file there."),
    ("LOAD_FILE (", "LOAD_FILE()", "Read the file in the application and send its bytes."),
    ("=HANDLER", "HANDLER", "Write it as SELECT ... WHERE ... ORDER BY ... LIMIT."),
    ("=XA", "XA", "nadb has no two-phase commit across servers: keep what belongs together in one database and one transaction."),
    ("=CREATE ROLE|=DROP ROLE|=SET: SET ROLE|SET DEFAULT ROLE|=GRANT: ROLE", "a role", ACCOUNTS),
    ("=GRANT|=REVOKE|=CREATE USER|=ALTER USER|=RENAME USER|=RENAME|=DROP USER", "this account statement", "Make the accounts on nadb by hand."),
    ("SHOW CREATE USER|SHOW PRIVILEGES", "SHOW CREATE USER and SHOW PRIVILEGES", "SHOW GRANTS tells what an account may do."),
    ("SHOW MASTER|SHOW BINARY|SHOW BINLOG|SHOW RELAYLOG|SHOW REPLICA|SHOW REPLICAS|SHOW SLAVE|=CHANGE|=PURGE|=RESET: RESET MASTER|=RESET: RESET REPLICA|=RESET: RESET SLAVE|=RESET: RESET BINARY|START REPLICA|START SLAVE|START GROUP_REPLICATION|STOP REPLICA|STOP SLAVE|STOP GROUP_REPLICATION|=BINLOG", "MySQL replication", REPLICAS),
    ("=ALTER INSTANCE|=CLONE|=RESTART|=SHUTDOWN|=CACHE", "this statement", SERVERS),
    ("=CREATE TABLESPACE|=ALTER TABLESPACE|=DROP TABLESPACE|=CREATE UNDO|=ALTER UNDO|=DROP UNDO|=CREATE LOGFILE|=ALTER LOGFILE|=DROP LOGFILE|DISCARD TABLESPACE|IMPORT TABLESPACE|=CREATE TABLE: TABLESPACE|=ALTER TABLE: TABLESPACE|DATA DIRECTORY|INDEX DIRECTORY", "a tablespace or directory", FILES),
    ("=CREATE SERVER|=ALTER SERVER|=DROP SERVER", "a SERVER (FEDERATED tables)", "Read the other server from the application."),
    ("RESOURCE GROUP", "a resource group", "Leave it out: nadb shares its threads itself."),
    ("=INSTALL|=UNINSTALL|SHOW PLUGINS", "plugins and components", "Leave it out: nadb loads no plugins."),
    ("=RESET", "RESET PERSIST", "Leave it out: nadb keeps no settings of SET PERSIST."),
    ("=SHOW: SHOW CREATE DATABASE|=SHOW: SHOW CREATE SCHEMA", "a database without tables", "nadb knows a database by its tables: make one first."),
    ("SHOW ENGINE|SHOW PROFILE|SHOW EXTENDED|SHOW PARSE_TREE|SHOW CODE", "this SHOW statement", "nadb has its own page of numbers: open its console, or ask GET /status."),
    ("SHOW CREATE FUNCTION|SHOW CREATE EVENT|SHOW FUNCTION CODE", "a stored function or event", "There are none of these on nadb: leave it out."),
    ("=CHECKSUM", "CHECKSUM TABLE", "Compare two tables by COUNT(*) and the sum of a CRC32() of their columns."),
    ("ANALYZE TABLE .. HISTOGRAM", "a histogram", "Leave it out: it changes no answer."),
    ("=HELP", "HELP", "Read the manual of MySQL 8.0: nadb takes the same SQL."),
    ("=EXPLAIN|=DESCRIBE|=DESC", "this form of EXPLAIN", "Use plain EXPLAIN SELECT ..."),
    ("=CREATE TABLE: PARTITION BY|=ALTER TABLE: PARTITION|=ALTER TABLE: PARTITIONING|PARTITION (|=ALTER TABLE: PARTITIONS", "partitions", PARTITIONS),
    ("FULLTEXT KEY|FULLTEXT INDEX|FULLTEXT (|ADD FULLTEXT|=CREATE TABLE: FULLTEXT|MATCH ( .. AGAINST (|MATCH .. AGAINST (", "full-text search", SEARCH),
    ("JSON_TABLE (", "JSON_TABLE()", "Take the values out in the application, or keep them as rows of a table of their own."),
    ("=ALTER TABLE: ALTER INDEX|=ALTER TABLE: INVISIBLE|=ALTER TABLE: VISIBLE|=CREATE TABLE: INVISIBLE", "an invisible column", "Leave INVISIBLE out, and name the columns that a SELECT and an INSERT want."),
    ("=ALTER TABLE: ORDER BY", "ALTER TABLE ... ORDER BY", "Leave it out: rows are kept by their primary key, as InnoDB keeps them."),
    ("=ALTER TABLE: SECONDARY_LOAD|=ALTER TABLE: SECONDARY_UNLOAD|=ALTER TABLE: SECONDARY_ENGINE", "a secondary engine", "Leave it out."),
    ("=CREATE TABLE: IGNORE|=CREATE TABLE: REPLACE", "CREATE TABLE ... IGNORE | REPLACE SELECT", "Make the table first, then INSERT IGNORE ... SELECT or REPLACE ... SELECT."),
    ("=ALTER DATABASE|=ALTER SCHEMA", "ALTER DATABASE", "Write the character set and collation on each table: nadb keeps none for a database."),
    ("SET NAMES|SET CHARACTER|SET CHARSET", "another character set for the connection", "Connect with utf8mb4, and turn the text into it before it is sent."),
    ("ANSI_QUOTES|PIPES_AS_CONCAT|NO_BACKSLASH_ESCAPES|IGNORE_SPACE|HIGH_NOT_PRECEDENCE|REAL_AS_FLOAT|ANSI", "this sql_mode", "Write names in `backticks`, texts in 'quotes' and CONCAT() for ||, and leave the mode out."),
    ("EXTRACTVALUE (|UPDATEXML (", "the XML functions", "Read the XML in the application."),
    ("AES_ENCRYPT (|AES_DECRYPT (", "AES_ENCRYPT() with a key derivation function", "Make the key in the application (PBKDF2 or HKDF) and give it as it is."),
    ("CAST ( .. ARRAY )", "an index over the members of an array", "Keep the members as rows of a table of their own, with an index."),
    ("COMPRESS (|ICU_VERSION (|WEIGHT_STRING (|STATEMENT_DIGEST (|STATEMENT_DIGEST_TEXT (|VALIDATE_PASSWORD_STRENGTH (|FORMAT_BYTES (|FORMAT_PICO_TIME (|PS_THREAD_ID (|PS_CURRENT_THREAD_ID (|JSON_SCHEMA_VALID (|JSON_SCHEMA_VALIDATION_REPORT (|MASTER_POS_WAIT (|SOURCE_POS_WAIT (|ASYMMETRIC_ENCRYPT (|ROLES_GRAPHML (", "this function", "Do it in the application."),
    ("=SELECT: VALUES (", "VALUES() outside ON DUPLICATE KEY UPDATE", "Leave it out: it is always NULL there."),
    ("PERFORMANCE_SCHEMA|SYS .", "performance_schema and sys", "nadb has its own page of numbers: open its console, or ask GET /status."),
    ("MYSQL . USER|MYSQL . DB|MYSQL . PROC", "MySQL's own tables", "SHOW GRANTS tells what an account may do."),
    ("INFORMATION_SCHEMA .", "this table or column of information_schema", "Ask SHOW TABLES, SHOW COLUMNS or SHOW INDEX, or the tables of information_schema that nadb has (docs)."),
    (":=", "a user variable set within a statement", "Use a window function: ROW_NUMBER(), LAG(), SUM(...) OVER (...)."),
    ("@@", "this setting", "Leave it out, or take the value the application needs from its own settings."),
    ("SET", "this setting", "Leave it out if its default is meant: nadb works as if it were set to that."),
];

/// The spatial types, functions and keys.
const SPATIAL: Missing = Missing { name: "spatial types and functions", instead: "nadb has no spatial types: keep latitude and longitude as two DOUBLE or DECIMAL columns." };

fn words(toks: &[Token]) -> Vec<String> {
    toks.iter()
        .take_while(|t| t.tok != Tok::End)
        .map(|t| match &t.tok {
            Tok::Word(w) => w.to_ascii_uppercase(),
            Tok::Sym(s) => s.to_string(),
            Tok::Quoted(q) => format!("`{}`", q.to_ascii_uppercase()),
            _ => "'".into(),
        })
        .collect()
}

fn shows(w: &[String], what: &str) -> bool {
    let is = |a: &str, b: &str| a.trim_matches('`') == b && (!a.starts_with('`') || matches!(b, "PERFORMANCE_SCHEMA" | "INFORMATION_SCHEMA" | "SYS" | "MYSQL" | "USER" | "DB" | "PROC"));
    let run = |from: usize, l: &[&str]| l.iter().enumerate().all(|(i, x)| w.get(from + i).is_some_and(|y| if *x == "@@" { y.starts_with("@@") } else { is(y, x) }));
    let mut from = 0;
    for part in what.split(" .. ") {
        let l: Vec<&str> = part.split(' ').collect();
        match (from..w.len()).find(|&i| run(i, &l)) {
            Some(i) => from = i + l.len(),
            None => return false,
        }
    }
    true
}

fn is_spatial(w: &[String], verb: &str) -> bool {
    const TYPES: [&str; 9] = ["POINT", "GEOMETRY", "LINESTRING", "POLYGON", "MULTIPOINT", "MULTILINESTRING", "MULTIPOLYGON", "GEOMETRYCOLLECTION", "GEOMCOLLECTION"];
    let called = |i: usize| w.get(i + 1).is_some_and(|n| n == "(");
    let table = verb.ends_with(" TABLE");
    w.iter().enumerate().any(|(i, x)| {
        called(i) && (x.starts_with("ST_") || x.starts_with("MBR")) || TYPES.contains(&x.as_str()) && (called(i) || table && i > 0 && !matches!(w[i - 1].as_str(), "(" | "," | "ADD" | "COLUMN" | "TABLE" | "DROP" | "MODIFY" | "CHANGE")) || table && x == "SPATIAL" || x == "SPATIAL" && verb.ends_with(" INDEX") || x == "ST_SPATIAL_REFERENCE_SYSTEMS" || x == "SPATIAL" && w.get(i + 1).is_some_and(|n| n == "REFERENCE")
    })
}

/// What in this statement nadb does not have, by its words alone: ask only
/// of one that was refused.
pub fn of(toks: &[Token]) -> Option<Missing> {
    let w = words(toks);
    let verb = crate::check::shape(toks).verb;
    if is_spatial(&w, &verb) {
        return Some(SPATIAL);
    }
    let by = |p: &str| match p.strip_prefix('=') {
        Some(p) => match p.split_once(": ") {
            Some((v, s)) => v == verb && shows(&w, s),
            None => p == verb,
        },
        // (1 := 2 is no statement of MySQL's either.)
        None if p == ":=" => w.windows(2).any(|w| w[0].starts_with('@') && w[1] == ":="),
        None => shows(&w, p),
    };
    LIST.iter().find(|(p, ..)| p.split('|').any(by)).map(|(_, name, instead)| Missing { name, instead })
}

/// What the port says of a statement that nadb could not read, if that is
/// because it is not here (else it is a syntax error).
pub fn unread(sql: &str, error: &str) -> Option<String> {
    if error.contains("is not supported yet") {
        return Some(error.into());
    }
    // (That is an error of MySQL's.)
    if error.to_ascii_lowercase().contains("incorrect parameter count") {
        return None;
    }
    // (Of a trigger all but the syntax is told by what is wrong with it, with
    // MySQL's number where it is MySQL's error.)
    let syntax = error.starts_with("at byte ");
    told(sql).filter(|t| (syntax || !["CREATE TRIGGER is", "CREATE PROCEDURE is"].iter().any(|s| t.starts_with(s))) && !t.starts_with("EXPLAIN is") && !t.starts_with("DESC") && !t.starts_with("SHOW is"))
        // (A body is long: where it stopped.)
        .map(|t| if t.starts_with("CREATE PROCEDURE is") { format!("{} ({})", t, error) } else { t })
}

/// What the port says of a statement of MySQL's that nadb does not run.
pub fn told(sql: &str) -> Option<String> {
    let toks = tokenize(sql).ok()?;
    let verb = crate::check::shape(&toks).verb;
    let m = of(&toks)?;
    // (Too general to say that this is why.)
    if matches!(m.name, "this function" | "this setting") || m.name.starts_with("VALUES()") || m.name.starts_with("this table or column") {
        return None;
    }
    let name = if m.name.starts_with("this ") { verb.as_str() } else { m.name };
    let many = name.contains(" and ") || name.ends_with(|c: char| c == 's');
    Some(format!("{} {} not supported yet by nadb. {}", name, if many { "are" } else { "is" }, m.instead))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_of_mysql_stays_one() {
        assert_eq!(unread("SELECT 1:=2", "syntax"), None);
        assert!(unread("SELECT @a:=2 FROM t", "syntax").is_some());
        let signal = "CREATE TRIGGER s BEFORE INSERT ON t FOR EACH ROW SIGNAL SQLSTATE '4500'";
        assert_eq!(unread(signal, "Bad SQLSTATE: '4500'"), None);
        assert!(unread(signal, "at byte 9: expected something").is_some());
        assert_eq!(unread("SELECT AES_ENCRYPT('a')", "Incorrect parameter count in the call to native function 'AES_ENCRYPT'"), None);
    }

    #[test]
    fn what_is_missing_is_told_by_its_words() {
        let of = |sql: &str| of(&tokenize(sql).unwrap()).map(|m| m.name);
        for (sql, name) in [
            ("CREATE TABLE t (id INT) PARTITION BY HASH (id)", "partitions"),
            ("SELECT * FROM t PARTITION (p0)", "partitions"),
            ("ALTER TABLE t DROP PARTITION p0", "partitions"),
            ("CREATE TABLE t (p POINT)", "spatial types and functions"),
            ("SELECT ST_AsText(p) FROM t", "spatial types and functions"),
            ("SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (a INT PATH '$')) j", "JSON_TABLE()"),
            ("SELECT * FROM t WHERE MATCH (a, b) AGAINST ('x')", "full-text search"),
            ("SELECT 1 INTO OUTFILE '/tmp/x'", "SELECT ... INTO OUTFILE"),
            ("CREATE DEFINER=`a`@`%` TRIGGER x BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1", "CREATE TRIGGER"),
            ("SELECT * FROM `performance_schema`.`threads`", "performance_schema and sys"),
        ] {
            assert_eq!(of(sql), Some(name), "{}", sql);
        }
        // Names are no words of the language.
        for sql in ["SELECT `partition` FROM t", "SELECT SUM(a) OVER (PARTITION BY b) FROM t", "CREATE TABLE t (point INT, `fulltext` INT)", "SELECT point FROM t"] {
            assert_eq!(of(sql), None, "{}", sql);
        }
        assert_eq!(told("SELECT CHARSET('a') FROM"), None);
        assert!(told("CREATE TABLE t (id INT) PARTITION BY HASH (id)").unwrap().starts_with("partitions are not supported yet by nadb. Leave out"));
    }
}
