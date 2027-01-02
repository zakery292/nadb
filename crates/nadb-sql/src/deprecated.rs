//! What MySQL 8.0 warns of in the text of a statement: it does as asked,
//! but says that the way of asking will go. (As nadb: they are there for
//! who moves on to a newer MySQL.) Read from the words, in their order.

use crate::lexer::{Tok, Token};
use crate::warn::{Level, Warned};

const SOON: &str = "is deprecated and will be removed in a future release.";

pub fn notes(toks: &[Token]) -> Warned {
    let mut out = Warned::default();
    let word = |i: usize| match toks.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w)) => w.to_ascii_uppercase(),
        _ => String::new(),
    };
    let sym = |i: usize, s: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Sym(x)) if *x == s);
    let num = |i: usize| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Num(_)));
    let first = word(0);
    let table = matches!(first.as_str(), "CREATE" | "ALTER") && word(1) == "TABLE";
    let reads = matches!(first.as_str(), "SELECT" | "WITH" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE" | "DO") || toks.first().is_some_and(|t| matches!(t.tok, Tok::Sym("(")));
    let mut warn = |code: u16, text: String| out.add(Level::Warning, code, text);
    let zerofill = || format!("The ZEROFILL attribute {} Use the LPAD function to zero-pad numbers, or store the formatted numbers in a CHAR column.", SOON);
    let (mut upsert, mut told) = (false, usize::MAX);
    for i in 0..toks.len() {
        let before = if i > 0 { word(i - 1) } else { String::new() };
        let (code, text) = match &toks[i].tok {
            Tok::Sym("&&") => (1287, format!("'&&' {} Please use AND instead", SOON)),
            Tok::Sym("||") => (1287, format!("'|| as a synonym for OR' {} Please use OR instead", SOON)),
            Tok::Sym("!") => (1287, format!("'!' {} Please use NOT instead", SOON)),
            Tok::Sym(":=") if first != "SET" => (1287, format!("Setting user variables within expressions {} Consider alternatives: 'SET variable=expression, ...', or 'SELECT expression(s) INTO variables(s)'.", SOON)),
            Tok::Word(w) => match w.to_ascii_uppercase().as_str() {
                "DUPLICATE" if before == "ON" => {
                    upsert = true;
                    continue;
                }
                "VALUES" if upsert && sym(i + 1, "(") => (1287, format!("'VALUES function' {} Please use an alias (INSERT INTO ... VALUES (...) AS alias) and replace VALUES(col) in the ON DUPLICATE KEY UPDATE clause with alias.col instead", SOON)),
                "SQL_CALC_FOUND_ROWS" => (1287, format!("SQL_CALC_FOUND_ROWS {} Consider using two separate queries instead.", SOON)),
                "FOUND_ROWS" if sym(i + 1, "(") => (1287, format!("FOUND_ROWS() {} Consider using COUNT(*) instead.", SOON)),
                // (The type of a column of JSON_TABLE.)
                "BINARY" if word(i + 1) == "PATH" || sym(i + 1, "(") && num(i + 2) && sym(i + 3, ")") && word(i + 4) == "PATH" => continue,
                "EMPTY" if before == "ON" && reads && (4..6).any(|n| i >= n && word(i - n) == "ON" && word(i - n + 1) == "ERROR") => (1287, "Specifying an ON EMPTY clause after the ON ERROR clause in a JSON_TABLE column definition is deprecated syntax and will be removed in a future release. Specify ON EMPTY before ON ERROR instead.".into()),
                "BINARY" if reads && !matches!(before.as_str(), "AS" | "USING" | "SET" | "CHARSET") && !matches!(toks.get(i + 1).map(|t| &t.tok), None | Some(Tok::Sym(")" | "," | ";" | "." | "=") | Tok::End)) => (1287, format!("'BINARY expr' {} Please use CAST instead", SOON)),
                "TINYINT" if table && sym(i + 1, "(") && matches!(toks.get(i + 2).map(|t| &t.tok), Some(Tok::Num(n)) if n == "1") => continue,
                "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "INTEGER" | "BIGINT" if table && sym(i + 1, "(") && num(i + 2) => {
                    // (MySQL tells of a ZEROFILL behind it first.)
                    if let Some(z) = (i + 4..i + 6).find(|&k| word(k) == "ZEROFILL") {
                        warn(1681, zerofill());
                        told = z;
                    }
                    (1681, format!("Integer display width {}", SOON))
                }
                "FLOAT" | "DOUBLE" | "REAL" if table && sym(i + 1, "(") && num(i + 2) && sym(i + 3, ",") => (1681, format!("Specifying number of digits for floating point data types {}", SOON)),
                "ZEROFILL" if table && told != i => (1681, zerofill()),
                "_UTF8" | "UTF8" if w.starts_with('_') || matches!(before.as_str(), "CHARSET" | "SET" | "NAMES" | "USING") || sym(i.wrapping_sub(1), "=") && matches!(word(i.wrapping_sub(2)).as_str(), "CHARSET" | "SET") => (3719, "'utf8' is currently an alias for the character set UTF8MB3, but will be an alias for UTF8MB4 in a future release. Please consider using UTF8MB4 in order to be unambiguous.".into()),
                "_UTF8MB3" | "UTF8MB3" if w.starts_with('_') || matches!(before.as_str(), "CHARSET" | "SET" | "NAMES" | "USING") || sym(i.wrapping_sub(1), "=") && matches!(word(i.wrapping_sub(2)).as_str(), "CHARSET" | "SET") => (1287, format!("'utf8mb3' {} Please use utf8mb4 instead", SOON)),
                _ => continue,
            },
            _ => continue,
        };
        warn(code, text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Measured on MySQL 8.0.45.
    #[test]
    fn old_ways_of_writing() {
        for (sql, want) in [
            ("SELECT 1 && 1 || !0", vec![1287, 1287, 1287]),
            ("SELECT a != 1, a <> 2", vec![]),
            ("SELECT BINARY 'a', CAST('a' AS BINARY), CONVERT('a' USING BINARY), CAST('a' AS BINARY(3))", vec![1287]),
            ("INSERT INTO t VALUES (1) ON DUPLICATE KEY UPDATE a = VALUES(a), b = VALUES(b)", vec![1287, 1287]),
            ("CREATE TABLE w (id INT(11) PRIMARY KEY, f FLOAT(7,3), z INT ZEROFILL, b TINYINT(1), c DECIMAL(5,2))", vec![1681, 1681, 1681]),
            ("CREATE TABLE w (a VARCHAR(5) CHARACTER SET utf8) DEFAULT CHARSET=utf8mb3", vec![3719, 1287]),
            ("SELECT _utf8'a', CONVERT('a' USING utf8), utf8 FROM t", vec![3719, 3719]),
            ("SET @a := 1", vec![]),
            ("SELECT @a := 1", vec![1287]),
        ] {
            let got: Vec<u16> = notes(&crate::lexer::tokenize(sql).unwrap()).list.iter().map(|w| w.code).collect();
            assert_eq!(got, want, "{}", sql);
        }
    }
}
