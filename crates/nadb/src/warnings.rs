//! SHOW WARNINGS and SHOW ERRORS as the MySQL port reads and answers them,
//! and a statement's warnings on their way from the Peacekeeper.

use nadb_sql::lexer::{tokenize, Tok};
use nadb_sql::query::{Column, ResultSet};
use nadb_sql::value::{Charset, Kind, TextMode, Value};
use nadb_sql::warn::{Level, Warned};

/// max_error_count, as nadb has it unless asked for less.
pub const SHOWN: u64 = nadb_sql::warn::SHOWN as u64;

#[derive(Debug, PartialEq)]
pub enum Ask {
    /// SHOW COUNT(*) WARNINGS | ERRORS.
    Count { errors: bool },
    Rows { errors: bool, skip: u64, take: u64 },
}

/// None: another statement. Err: what does not belong there.
pub fn asked(sql: &str) -> Option<Result<Ask, String>> {
    if !sql.trim_start().get(..4).is_some_and(|w| w.eq_ignore_ascii_case("SHOW")) {
        return None;
    }
    let toks = tokenize(sql).ok()?;
    let toks: Vec<String> = toks
        .iter()
        .take_while(|t| !matches!(t.tok, Tok::Sym(";") | Tok::End))
        .map(|t| match &t.tok {
            Tok::Word(w) => w.to_ascii_uppercase(),
            Tok::Num(n) => n.clone(),
            Tok::Sym(s) => s.to_string(),
            _ => "?".into(),
        })
        .collect();
    let w: Vec<&str> = toks.iter().map(|t| t.as_str()).collect();
    let (count, rest) = match &w[1..] {
        ["COUNT", "(", "*", ")", rest @ ..] => (true, rest),
        rest => (false, rest),
    };
    let (errors, rest) = match rest {
        ["WARNINGS", rest @ ..] => (false, rest),
        ["ERRORS", rest @ ..] => (true, rest),
        _ => return None,
    };
    let near = |s: &str| Err(format!("You have an error in your SQL syntax near '{}'", s));
    Some(match (count, rest) {
        (true, []) => Ok(Ask::Count { errors }),
        (false, []) => Ok(Ask::Rows { errors, skip: 0, take: u64::MAX }),
        (false, ["LIMIT", n]) => n.parse().map(|take| Ask::Rows { errors, skip: 0, take }).or_else(|_| near(n)),
        (false, ["LIMIT", a, by @ ("," | "OFFSET"), b]) => match (a.parse(), b.parse()) {
            (Ok(a), Ok(b)) => Ok(if *by == "," { Ask::Rows { errors, skip: a, take: b } } else { Ask::Rows { errors, skip: b, take: a } }),
            _ => near(a),
        },
        (_, rest) => near(&rest.join(" ")),
    })
}

/// `shown`: max_error_count.
pub fn answer(ask: &Ask, of: &Warned, shown: u64) -> ResultSet {
    let col = |name: &str, kind: Kind| Column { kind: Some(kind), nullable: false, ..Column::computed(name.into()) };
    match ask {
        Ask::Count { errors } => crate::warnings::set(
            vec![col(if *errors { "@@session.error_count" } else { "@@session.warning_count" }, Kind::Int { bits: 64, unsigned: true })],
            vec![vec![Value::UInt(if *errors { of.errors } else { of.n })]],
        ),
        Ask::Rows { errors, skip, take } => {
            let text = |n: u32| Kind::Text { max_chars: Some(n), max_bytes: None, mode: TextMode::default(), members: None, cs: Charset::Full, fixed: false };
            let rows = of.list.iter().take(shown as usize).filter(|w| !errors || w.level == Level::Error).skip((*skip).min(SHOWN) as usize).take((*take).min(SHOWN) as usize);
            crate::warnings::set(
                vec![col("Level", text(7)), col("Code", Kind::Int { bits: 32, unsigned: true }), col("Message", text(512))],
                rows.map(|w| vec![Value::Text(w.level.name().into()), Value::UInt(w.code.into()), Value::Text(w.text.clone())]).collect(),
            )
        }
    }
}

fn set(columns: Vec<Column>, rows: Vec<Vec<Value>>) -> ResultSet {
    ResultSet { columns, rows, ..Default::default() }
}

/// For the end of an answer's JSON; "" if there are none.
pub fn json(w: &Warned) -> String {
    if w.n == 0 {
        return String::new();
    }
    let list: Vec<String> = w.list.iter().map(|w| format!("[\"{}\",{},\"{}\"]", w.level.name(), w.code, crate::server::esc(&w.text))).collect();
    format!(",\"warned\":{{\"n\":{},\"errors\":{},\"list\":[{}]}}", w.n, w.errors, list.join(","))
}

/// Could the text of a statement say something MySQL warns of? (Not every
/// statement is to be read twice.)
pub fn may_warn(sql: &str) -> bool {
    let b = sql.as_bytes();
    let starts = |i: usize, w: &str| b.get(i..i + w.len()).is_some_and(|x| x.eq_ignore_ascii_case(w.as_bytes()));
    let t = sql.trim_start().as_bytes();
    if t.len() > 6 && (t[..6].eq_ignore_ascii_case(b"CREATE") || t[..5].eq_ignore_ascii_case(b"ALTER")) {
        return true;
    }
    (0..b.len()).any(|i| match b[i] {
        b'&' | b'|' => b.get(i + 1) == Some(&b[i]),
        b':' => b.get(i + 1) == Some(&b'='),
        b'!' => b.get(i + 1) != Some(&b'='),
        b'u' | b'U' => starts(i, "utf8") && !starts(i, "utf8mb4"),
        b'b' | b'B' => starts(i, "binary"),
        b'f' | b'F' => starts(i, "found_rows"),
        b'd' | b'D' => starts(i, "duplicate"),
        b'j' | b'J' => starts(i, "json_table"),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_warnings_is_read() {
        let rows = |errors, skip, take| Some(Ok(Ask::Rows { errors, skip, take }));
        assert_eq!(asked("show warnings"), rows(false, 0, u64::MAX));
        assert_eq!(asked(" SHOW ERRORS;"), rows(true, 0, u64::MAX));
        assert_eq!(asked("SHOW WARNINGS LIMIT 3"), rows(false, 0, 3));
        assert_eq!(asked("SHOW WARNINGS LIMIT 1, 3"), rows(false, 1, 3));
        assert_eq!(asked("SHOW WARNINGS LIMIT 3 OFFSET 1"), rows(false, 1, 3));
        assert_eq!(asked("SHOW COUNT(*) ERRORS"), Some(Ok(Ask::Count { errors: true })));
        for bad in ["SHOW WARNINGS FOO", "SHOW WARNINGS LIMIT", "SHOW COUNT(*) WARNINGS LIMIT 1", "SHOW WARNINGS LIMIT x"] {
            assert!(matches!(asked(bad), Some(Err(_))), "{}", bad);
        }
        for other in ["SHOW TABLES", "SELECT 1", "SHOW COUNT(*)", "SHOW"] {
            assert_eq!(asked(other), None, "{}", other);
        }
    }

    #[test]
    fn who_may_warn() {
        for t in ["SELECT 1 && 2", "CREATE TABLE t (a INT(3))", "SELECT !a", "SET NAMES utf8", "SELECT @a := 1"] {
            assert!(may_warn(t), "{}", t);
        }
        for t in ["SELECT a != 1", "SET NAMES utf8mb4", "INSERT INTO t VALUES (1)", "", "SELECT a & 1 | 2"] {
            assert!(!may_warn(t), "{}", t);
        }
    }
}
