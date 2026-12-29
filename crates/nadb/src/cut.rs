//! `nadb restore`'s second wall: does a statement look like a piece of a
//! stored routine that was cut at a `;` within it? The splitter follows
//! DELIMITER; this asks nothing of it, nor of the lexer. A piece means that
//! what stands around it is no statement of the dump either, so the restore
//! stops there: an INSERT of a procedure nobody called was run otherwise.

/// What a statement begins with only inside a routine (or a command of the
/// mysql client that has no delimiter, and takes the next statement with it).
const INSIDE: &[&str] = &[
    "END", "DECLARE", "IF", "THEN", "ELSE", "ELSEIF", "WHILE", "DO", "LOOP", "REPEAT", "UNTIL", "RETURN", "LEAVE", "ITERATE", "CASE", "WHEN", "OPEN", "FETCH", "CLOSE", "DELIMITER", "SOURCE", "SYSTEM", "CONNECT",
    "QUIT", "EXIT", "TEE", "NOTEE", "PAGER", "NOPAGER", "EDIT", "GO", "EGO", "CLEAR", "PRINT",
];

/// What the statements of any file begin with. One that nadb cannot read
/// and that begins with something else is not known to be a whole one.
const HEADS: &[&str] = &[
    "ALTER", "ANALYZE", "BEGIN", "CALL", "CHANGE", "CHECK", "CHECKSUM", "COMMIT", "CREATE", "DELETE", "DROP", "FLUSH", "GRANT", "INSERT", "INSTALL", "LOAD", "LOCK", "OPTIMIZE", "RENAME", "REPLACE", "RESET", "REVOKE",
    "ROLLBACK", "SELECT", "SET", "SHOW", "START", "STOP", "TRUNCATE", "UNINSTALL", "UNLOCK", "UPDATE", "USE", "WITH",
];

const ROUTINES: [&str; 4] = ["TRIGGER", "PROCEDURE", "FUNCTION", "EVENT"];

#[derive(Debug, PartialEq)]
pub enum Piece {
    /// Upper case; with its `@`, and after a dot none.
    Word(String),
    /// A text, or a name in quotes (upper case).
    Quoted(String),
    Sym(u8),
}
use Piece::*;

/// The words of a statement; those of `/*! ... */` too.
pub fn words(sql: &str) -> Vec<Piece> {
    let b = sql.as_bytes();
    let (mut out, mut i, mut versioned) = (Vec::new(), 0, 0);
    let part = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'@') || c >= 0x80;
    while i < b.len() {
        let rest = &b[i..];
        let find = |p: &[u8]| rest.windows(p.len()).position(|w| w == p).map_or(rest.len(), |n| n + p.len());
        i += match rest {
            [b'#', ..] => find(b"\n"),
            [b'-', b'-', c, ..] if c.is_ascii_whitespace() => find(b"\n"),
            [b'/', b'*', b'!', more @ ..] => {
                versioned += 1;
                3 + more.iter().take_while(|c| c.is_ascii_digit()).count()
            }
            [b'/', b'*', ..] => 2 + rest[2..].windows(2).position(|w| w == b"*/").map_or(rest.len() - 2, |n| n + 2),
            [b'*', b'/', ..] if versioned > 0 => {
                versioned -= 1;
                2
            }
            [q @ (b'\'' | b'"' | b'`'), text @ ..] => {
                let mut n = 0;
                while n < text.len() && text[n] != *q {
                    n += if text[n] == b'\\' && *q != b'`' { 2 } else { 1 };
                }
                let n = n.min(text.len());
                out.push(Quoted(String::from_utf8_lossy(&text[..n]).to_uppercase()));
                (n + 2).min(rest.len())
            }
            [c, ..] if part(*c) => {
                let n = rest.iter().take_while(|c| part(**c)).count();
                let w = String::from_utf8_lossy(&rest[..n]).to_uppercase();
                out.push(if out.last() == Some(&Sym(b'.')) { Quoted(w) } else { Word(w) });
                n
            }
            [c, ..] => {
                if !c.is_ascii_whitespace() {
                    out.push(Sym(*c));
                }
                1
            }
            [] => 1,
        };
    }
    out
}

pub fn word(w: &[Piece], i: usize) -> &str {
    match w.get(i) {
        Some(Word(w)) => w,
        _ => "",
    }
}

fn is(w: &[Piece], i: usize, sym: u8) -> bool {
    w.get(i) == Some(&Sym(sym))
}

/// Does a CREATE of a routine begin at `i`?
fn routine(w: &[Piece], i: usize) -> Option<&str> {
    if word(w, i) != "CREATE" {
        return None;
    }
    // (OR REPLACE, DEFINER=`a`@`%`, AGGREGATE.)
    let on = |p: &Piece| match p {
        Word(w) => matches!(w.as_str(), "OR" | "REPLACE" | "AGGREGATE" | "CURRENT_USER") || w.starts_with("DEFINER") || w.contains('@'),
        Quoted(_) => true,
        Sym(c) => matches!(c, b'=' | b'(' | b')' | b'.' | b'%' | b'-'),
    };
    // (DEFINER=root@localhost: any word after the =.)
    let k = (i + 1..w.len().min(i + 24)).find(|&k| !(on(&w[k]) || is(w, k - 1, b'=')))?;
    ROUTINES.contains(&word(w, k)).then(|| word(w, k))
}

/// Why this is a piece of a routine, if it is one.
pub fn piece(w: &[Piece]) -> Option<String> {
    let first = word(w, 0);
    let inside = |what: String| Some(format!("{} stands only inside a stored routine: something before it was cut", what));
    if INSIDE.contains(&first) {
        return inside(format!("a statement that begins with {}", first));
    }
    match w.first() {
        Some(Sym(c)) if !matches!(c, b'(' | b';') => return inside(format!("a statement that begins with {}", *c as char)),
        Some(Word(_) | Quoted(_)) if is(w, 1, b':') => return inside("a label".into()),
        _ => {}
    }
    if first == "BEGIN" && word(w, 1) != "WORK" && w.len() > 1 {
        return inside("BEGIN with a statement behind it".into());
    }
    if first == "SET" && (1..w.len()).any(|i| is(w, i + 1, b'.') && matches!(&w[i], Word(n) | Quoted(n) if n == "NEW" || n == "OLD")) {
        return inside("SET NEW or OLD".into());
    }
    if let Some(kind) = routine(w, 0) {
        let open = unfinished(w);
        return (open > 0).then(|| format!("the body of this {} is cut: {} BEGIN, IF, CASE or loop without its END", kind.to_ascii_lowercase(), open));
    }
    // (One swallowed by a statement before it, whose end was not found.)
    (first != "SHOW" && (1..w.len()).any(|i| routine(w, i).is_some())).then(|| "a stored routine stands within a statement".into())
}

/// Of a statement that nadb cannot read: is it none that a file has?
pub fn unknown(w: &[Piece]) -> bool {
    !is(w, 0, b'(') && !HEADS.contains(&word(w, 0))
}

/// How many blocks of a routine's body are open at its end.
fn unfinished(w: &[Piece]) -> usize {
    let (mut open, mut i) = (0usize, 1);
    while i < w.len() {
        match word(w, i) {
            "END" => {
                open = open.saturating_sub(1);
                if matches!(word(w, i + 1), "IF" | "CASE" | "LOOP" | "WHILE" | "REPEAT") {
                    i += 1;
                }
            }
            "BEGIN" | "CASE" | "LOOP" | "WHILE" => open += 1,
            "REPEAT" if !is(w, i + 1, b'(') => open += 1,
            "IF" if statement_if(w, i) => open += 1,
            _ => {}
        }
        i += 1;
    }
    open
}

/// IF ... THEN, and not IF(a, b, c) nor IF [NOT] EXISTS.
fn statement_if(w: &[Piece], i: usize) -> bool {
    let n = i + 1 + (word(w, i + 1) == "NOT") as usize;
    if word(w, n) == "EXISTS" {
        return is(w, n + 1, b'(');
    }
    let mut depth = 0;
    for j in i + 1..w.len() {
        match &w[j] {
            Sym(b'(') => depth += 1,
            Sym(b')') if depth > 0 => depth -= 1,
            Sym(b')' | b';') => return false,
            Sym(b',') if depth == 1 && is(w, i + 1, b'(') => return false,
            Word(t) if depth == 0 && t == "THEN" => return true,
            _ => {}
        }
    }
    // (Cut within its condition.)
    !is(w, i + 1, b'(')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_of_a_routine() {
        for cut in [
            "CREATE PROCEDURE p() BEGIN SELECT 1",
            "CREATE OR REPLACE DEFINER=`a`@`%` FUNCTION f() RETURNS INT BEGIN DECLARE x INT",
            "CREATE DEFINER=root@localhost PROCEDURE p() l: LOOP SET @a=1",
            "/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`%`*/ /*!50003 TRIGGER g BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a=1",
            "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW IF (NEW.a > 1) THEN SET NEW.a=1",
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO BEGIN IF a THEN SELECT CASE WHEN 1 THEN 2 END; END IF",
            "CREATE PROCEDURE p() WHILE a DO SET @a=1",
            "END", "END */", "END IF", "DECLARE x INT", "IF a THEN SET @x=1", "RETURN 1", "LEAVE l", "BEGIN SET @x=1", "l: LOOP SET @x=1", "SET NEW.a=1", "SET @x=1, `old`.a=1", "*/", "DELIMITER $$ CREATE x",
            "SELECT 0 CREATE PROCEDURE p() BEGIN SELECT 1", "source x.sql INSERT INTO t VALUES (1)",
        ] {
            assert!(piece(&words(cut)).is_some(), "{}", cut);
        }
        for whole in [
            "CREATE PROCEDURE p() BEGIN IF a THEN SET @b = IF(a,1,2); ELSEIF c THEN x; END IF; SELECT CASE WHEN IF(a,b,c) THEN 1 END, t.end, REPEAT('a',2); CASE a WHEN 1 THEN x; END CASE; l: LOOP LEAVE l; END LOOP l; REPEAT x; UNTIL a END REPEAT; WHILE a DO x; END WHILE; END",
            "/*!50003 CREATE*/ /*!50003 TRIGGER IF NOT EXISTS g BEFORE INSERT ON t FOR EACH ROW SET NEW.a='BEGIN' /* BEGIN */ */",
            "CREATE PROCEDURE p() BEGIN DROP TABLE IF EXISTS x; IF EXISTS (SELECT 1) THEN x; END IF; IF NOT EXISTS (SELECT 1) THEN x; END IF; END",
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY ENDS '2030-01-01' DO DELETE FROM t",
            "BEGIN", "BEGIN WORK", "START TRANSACTION", "SET @a = 1, @new = 2", "SELECT CASE WHEN 1 THEN 2 END", "CREATE TABLE t (a INT, `end` INT)", "(SELECT 1)", "SHOW CREATE PROCEDURE p", "GRANT CREATE ROUTINE, EVENT, TRIGGER ON *.* TO a",
        ] {
            assert_eq!(piece(&words(whole)), None, "{}", whole);
        }
        for (s, not) in [("\u{feff}DELIMITER $$ x", true), ("quux 1", true), ("INSERT INTO t VALUES (,1)", false), ("/*!50001 CREATE VIEW x */", false)] {
            assert_eq!(unknown(&words(s)), not, "{}", s);
        }
    }
}
