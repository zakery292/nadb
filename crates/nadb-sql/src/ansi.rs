//! Statements of a connection whose sql_mode reads them in another way
//! (ANSI, ANSI_QUOTES, PIPES_AS_CONCAT, REAL_AS_FLOAT): written here as
//! nadb reads them, before anything else looks at them.

use std::borrow::Cow;

/// `||` that joins texts, to the lexer. (As long as `||`: places stay.)
const JOINS: &[u8] = b"|\x01";

/// Behind a word that is not as it was sent, in a CREATE TRIGGER: a comment
/// with the word as hex, since the body is kept and shown as it was written.
const SENT: &str = "/*\u{1}";

/// The word that `after`, what follows its token, says was sent, and how long
/// that comment is.
pub(crate) fn sent(after: &str) -> Option<(String, usize)> {
    let hex = after.strip_prefix(SENT)?.split_once("*/")?.0;
    let byte = |i: usize| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok();
    let word = (0..hex.len().div_ceil(2)).map(byte).collect::<Option<Vec<u8>>>()?;
    Some((String::from_utf8(word).ok()?, SENT.len() + hex.len() + 2))
}

/// Is this a word that `read` writes otherwise? (A comment of the client's that
/// begins like SENT says another.)
pub(crate) fn changed(word: &str) -> bool {
    word.starts_with('"') || word.eq_ignore_ascii_case("REAL")
}

/// A text that `read` has changed, or part of it, as it was sent.
pub(crate) fn undone(text: &str) -> Cow<'_, str> {
    if !text.contains(SENT) && !text.contains("|\u{1}") {
        return Cow::Borrowed(text);
    }
    let (mut out, mut rest) = (String::new(), text);
    while let Some(i) = rest.find(SENT) {
        let Some((word, n)) = sent(&rest[i..]) else { break };
        out += &rest[..i];
        // (The name or word before it is what was put there.)
        let end = match out.strip_suffix('`') {
            Some(o) => o.rfind('`').unwrap_or(o.len()),
            None => out.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_').len(),
        };
        out.truncate(end);
        out += &word;
        rest = &rest[i + n..];
    }
    Cow::Owned((out + rest).replace("|\u{1}", "||"))
}

/// What `read` says of a `/*!80000 ...` without its end: a mistake (1064), not
/// something that is missing here.
pub const UNCLOSED: &str = "You have an error in your SQL syntax: a comment /*! has no end";

/// `sql` under `mode`; or what of it is not supported.
pub fn read<'a>(sql: &'a str, mode: Option<&str>) -> Result<Cow<'a, str>, String> {
    let has = |n: &str| mode.is_some_and(|m| m.split(',').any(|w| w == n));
    let (quotes, pipes, real) = (has("ANSI_QUOTES"), has("PIPES_AS_CONCAT"), has("REAL_AS_FLOAT"));
    if !(quotes || pipes || real || sql.contains("/*!")) {
        return Ok(sql.into());
    }
    // (What is written for || cannot be the user's.)
    if (quotes || pipes || real) && sql.contains("|\u{1}") && crate::lexer::tokenize(sql).is_ok_and(|t| t.iter().any(|t| sql[t.start..t.end] == *"|\u{1}")) {
        return Err("a character 1 after | is no operator".into());
    }
    let b = sql.as_bytes();
    let trigger = crate::parser::trigger::begins(sql);
    let tell = |out: &mut Vec<u8>, word: &[u8]| {
        if trigger {
            out.extend(SENT.bytes());
            word.iter().for_each(|b| out.extend(format!("{b:02x}").bytes()));
            out.extend(b"*/");
        }
    };
    let (mut out, mut i, mut joined) = (Vec::with_capacity(b.len()), 0, false);
    let word = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'@' | b'.') || c >= 0x80;
    let mut words: Vec<String> = Vec::new(); // the first two
    let mut open = false; // an executable comment
    while i < b.len() {
        let from = i;
        match b[i] {
            b'"' if quotes => {
                // A name: "" in it is one, and a backslash is itself.
                out.push(b'`');
                i += 1;
                loop {
                    match b.get(i) {
                        None => return Err("unterminated name".into()),
                        Some(b'"') if b.get(i + 1) == Some(&b'"') => {
                            out.push(b'"');
                            i += 2;
                        }
                        Some(b'"') => break,
                        Some(b'`') => {
                            out.extend(b"``");
                            i += 1;
                        }
                        Some(&c) => {
                            out.push(c);
                            i += 1;
                        }
                    }
                }
                out.push(b'`');
                i += 1;
                tell(&mut out, &b[from..i]);
            }
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += if b[i] == b'\\' && q != b'`' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                out.extend(&b[from..i]);
            }
            b'#' | b'-' if b[i] == b'#' || b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|c| c.is_ascii_whitespace()) => {
                i += b[i..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - i);
                out.extend(&b[from..i]);
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                // Decide once on input, before parsing or storing a definition.
                // Older catalogs ran every versioned comment. Reinterpreting
                // one on reload could change the columns of an existing table.
                if let Some(n) = crate::lexer::executable(&b[i..]) {
                    open = true;
                    i += n;
                    out.extend(&b[from..i]);
                    // Keep a number belonging to the SQL apart from the guard.
                    if b.get(i).is_some_and(u8::is_ascii_digit) {
                        out.push(b' ');
                    }
                } else {
                    let n = crate::lexer::skipped(&b[i..]);
                    i += n.unwrap_or(b.len() - i);
                    let at = out.len();
                    out.extend(&b[from..i]);
                    // The trigger lexer checks the guard itself. Keep the
                    // original bytes for SHOW CREATE and the next catalog load.
                    if !trigger && b.get(from + 2) == Some(&b'!') {
                        out[at + 2] = b' ';
                        // (An ordinary comment would end at the first of those in it.)
                        let end = out.len() - if n.is_some() { 2 } else { 0 };
                        for k in at + 3..end {
                            if out[k..end].starts_with(b"*/") {
                                out[k + 1] = b' ';
                            }
                        }
                    }
                }
            }
            b'|' if pipes && b.get(i + 1) == Some(&b'|') => {
                out.extend(JOINS);
                (i, joined) = (i + 2, true);
            }
            b'*' if open && b.get(i + 1) == Some(&b'/') => {
                out.extend(b"*/");
                (i, open) = (i + 2, false);
            }
            c if word(c) => {
                while i < b.len() && word(b[i]) {
                    i += 1;
                }
                let w = &b[from..i];
                if words.len() < 2 {
                    words.push(String::from_utf8_lossy(w).to_ascii_uppercase());
                }
                if real && w.eq_ignore_ascii_case(b"REAL") {
                    out.extend(b"FLOAT");
                    tell(&mut out, w);
                } else {
                    out.extend(w);
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    // (The `*/` of a dump's trigger can stand behind its last `;`: split.rs.)
    if open && !trigger {
        return Err(UNCLOSED.into());
    }
    let first = words.first().map_or("", |w| w.as_str());
    if joined && !trigger && matches!(first, "CREATE" | "ALTER") {
        return Err(format!("|| for CONCAT() in {} is not supported yet: write CONCAT()", first));
    }
    if quotes && first == "SHOW" && words.get(1).is_some_and(|w| w == "CREATE") {
        return Err("SHOW CREATE with sql_mode ANSI_QUOTES is not supported yet: set another mode first".into());
    }
    String::from_utf8(out).map(Cow::Owned).map_err(|_| "a statement that is not UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_version_comments() {
        let sql = "SELECT 1 /*!80000 +2 */ /*!90000 +4 */ /*!90704 +8 */ /*!90705 +16 */ /*!100000 +32 */ /*!090704 +64 */";
        let t = read(sql, None).unwrap();
        let nums = crate::lexer::tokenize(&t).unwrap().into_iter().filter_map(|t| match t.tok {
            crate::lexer::Tok::Num(n) => Some(n),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(nums, ["1", "2", "4", "8", "64"]);
        let keep = "SELECT '/*!90705 foo */', `/*!99999 bar */` /* normal */";
        assert_eq!(read(keep, None).unwrap(), keep);
        let stored = "CREATE TABLE t(a INT /*!99999 NO DEFAULT */)";
        assert_eq!(read(stored, None).unwrap(), stored);
        assert_eq!(read("SELECT /*!1234 + */ 1", None).unwrap(), "SELECT /*! 1234 + */ 1");
        for sql in ["/*!90705 SET x=1 */", "/*!90705 CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1 */"] {
            assert!(crate::parse_script(&read(sql, None).unwrap()).unwrap().is_empty(), "{sql}");
        }
    }

    #[test]
    fn statements_are_read_as_their_mode_says() {
        let ansi = Some("REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ANSI");
        let r = |sql: &str| read(sql, ansi).map(|s| s.replace('\x01', "+"));
        for (sql, want) in [
            (r#"SELECT "a""b", 'it''s "q"' || '\'"' FROM "x`y""#, r#"SELECT `a"b`, 'it''s "q"' |+ '\'"' FROM `x``y`"#),
            ("SELECT 1 -- \"a\" ||\n || 2 /* || \" */ # \"", "SELECT 1 -- \"a\" ||\n |+ 2 /* || \" */ # \""),
            ("CREATE TABLE \"t\" (a REAL, `real` INT)", "CREATE TABLE `t` (a FLOAT, `real` INT)"),
            (r#"SELECT "\" "#, r#"SELECT `\` "#),
        ] {
            assert_eq!(r(sql).as_deref(), Ok(want), "{}", sql);
        }
        // (Only of a trigger is it kept as it was written, however its CREATE stands there.)
        assert!(r("/*!90705 CREATE */ SELECT 'a' || 'b'").is_ok());
        assert!(r("/*!90705 SHOW CREATE */ SELECT 1").is_ok());
        assert!(r("/*!50003 CREATE*/ /*!50003 TRIGGER p BEFORE INSERT ON m FOR EACH ROW SET NEW.v = NEW.v || 'q' */").is_ok());
        for sql in ["CREATE VIEW v AS SELECT 'a' || 'b'", "/*!50001 CREATE ALGORITHM=UNDEFINED */ /*!50001 VIEW v AS SELECT 'a' || 'b' */", "/*!50003 SHOW CREATE TABLE t */", "SHOW CREATE TABLE t", "SELECT \"a"] {
            assert!(r(sql).is_err(), "{}", sql);
        }
        assert_eq!(read("SELECT \"a\" || 1", Some("ONLY_FULL_GROUP_BY")).unwrap(), "SELECT \"a\" || 1");
        assert_eq!(read("SELECT \"a\" || 1", Some("ANSI_QUOTES")).unwrap(), "SELECT `a` || 1");
    }
}
