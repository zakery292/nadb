//! GET DIAGNOSTICS reads the connection's existing SHOW WARNINGS list.
//! A bad condition number leaves the targets alone and adds a condition.
use nadb_sql::lexer::{tokenize, Tok};
use nadb_sql::warn::{Level, Warned, Warning};
use std::collections::HashMap;

#[derive(Debug, PartialEq)]
pub enum Answer {
    Set(Vec<(String, String)>),
    Invalid,
    Syntax,
    TooBig,
    Stacked,
}

/// Errors sent over the port keep their actual SQLSTATE. Warnings usually
/// arrive with just a MySQL number and text.
fn state(w: &Warning) -> &'static str {
    match w.code {
        1048 | 1062 | 1451 | 1452 => "23000",
        1050 => "42S01",
        1051 | 1146 => "42S02",
        1264 => "22003",
        1265 => "01000",
        1292 => "22007",
        1329 => "02000",
        1365 => "22012",
        1369 => "44000",
        1406 => "22001",
        1758 => "35000",
        _ => {
            let (code, state) = crate::mysql::error_code("statement", &w.text);
            if code == w.code { state } else { "HY000" }
        }
    }
}

pub fn asked(sql: &str, vars: &HashMap<String, String>, warnings: &Warned, kept: u64, rows: i64, error: Option<&(usize, String)>) -> Option<Answer> {
    if !sql.trim_start().get(..3)?.eq_ignore_ascii_case("GET") {
        return None;
    }
    let tokens = tokenize(sql).ok()?;
    let mut items = tokens.iter().map(|t| &t.tok).peekable();
    let word = |t: &&Tok, name: &str| matches!(t, Tok::Word(w) if w.eq_ignore_ascii_case(name));
    items.next_if(|t| word(t, "GET"))?;
    let stacked = items.next_if(|t| word(t, "STACKED")).is_some();
    if !stacked {
        items.next_if(|t| word(t, "CURRENT"));
    }
    items.next_if(|t| word(t, "DIAGNOSTICS"))?;
    let count = warnings.list.len().min(kept as usize);
    let condition = items.next_if(|t| word(t, "CONDITION")).is_some();
    let variable = |s: &str| s.len() > 1 && s.starts_with('@') && !s.starts_with("@@");
    let index = if condition {
        let n = match items.next() {
            Some(Tok::Num(t) | Tok::Str(t)) => t.as_str(),
            Some(Tok::Word(v)) if variable(v) => vars.get(&v.to_ascii_lowercase()).map_or("", |v| crate::uservars::parts(v).0.trim_matches('\'')),
            _ => return Some(Answer::Syntax),
        };
        n.parse::<usize>().ok().filter(|i| (1..=count).contains(i)).map(|i| i - 1)
    } else {
        None
    };
    let mut out = Vec::new();
    let mut size = 0;
    loop {
        let (Some(Tok::Word(name)), Some(Tok::Sym("=")), Some(Tok::Word(field))) = (items.next(), items.next(), items.next()) else {
            return Some(Answer::Syntax);
        };
        if !variable(name) {
            return Some(Answer::Syntax);
        }
        let field = field.to_ascii_uppercase();
        let string = |s: &str| crate::mysql::quote(s.as_bytes());
        let value = match (condition, field.as_str()) {
            (false, "NUMBER") => count.to_string(),
            (false, "ROW_COUNT") => rows.to_string(),
            (true, "CLASS_ORIGIN" | "SUBCLASS_ORIGIN") => string("ISO 9075"),
            (true, "CONSTRAINT_CATALOG" | "CONSTRAINT_SCHEMA" | "CONSTRAINT_NAME" | "CATALOG_NAME" | "SCHEMA_NAME" | "TABLE_NAME" | "COLUMN_NAME" | "CURSOR_NAME") => string(""),
            (true, "MYSQL_ERRNO" | "MESSAGE_TEXT" | "RETURNED_SQLSTATE") => {
                if let Some(i) = index {
                    let w = &warnings.list[i];
                    match field.as_str() {
                        "MYSQL_ERRNO" => w.code.to_string(),
                        "MESSAGE_TEXT" => string(&w.text),
                        _ => string(error.filter(|(at, _)| *at == i && w.level == Level::Error).map_or_else(|| state(w), |(_, s)| s.as_str())),
                    }
                } else {
                    String::new()
                }
            }
            _ => return Some(Answer::Syntax),
        };
        size += name.len() + value.len() + 64;
        if size > crate::mysql::MAX_VARS {
            return Some(Answer::TooBig);
        }
        let value = crate::uservars::tagged(value, "utf8mb3_general_ci");
        out.push((name.to_ascii_lowercase(), value));
        match items.next() {
            Some(Tok::Sym(",")) => {}
            Some(Tok::End) => break,
            _ => return Some(Answer::Syntax),
        }
    }
    Some(if stacked { Answer::Stacked } else if condition && index.is_none() { Answer::Invalid } else { Answer::Set(out) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statement_and_condition_items() {
        let mut w = Warned::default();
        w.add(Level::Warning, 1365, "Division by 0");
        w.add(Level::Error, 1146, "Table 'app.t' doesn't exist");
        let vars = [("@n".into(), "1".into())].into();
        let ask = |sql| asked(sql, &vars, &w, 1, -1, None).unwrap();
        assert_eq!(ask("GET CURRENT DIAGNOSTICS @A=NUMBER, @b=ROW_COUNT"), Answer::Set(vec![("@a".into(),"1".into()), ("@b".into(),"-1".into())]));
        assert_eq!(ask("GET DIAGNOSTICS CONDITION @N @x=RETURNED_SQLSTATE, @m=MESSAGE_TEXT"), Answer::Set(vec![("@x".into(), crate::uservars::tagged("'22012'".into(), "utf8mb3_general_ci")), ("@m".into(), crate::uservars::tagged("'Division by 0'".into(), "utf8mb3_general_ci"))]));
        assert_eq!(ask("GET DIAGNOSTICS CONDITION 2 @x=MYSQL_ERRNO"), Answer::Invalid);
        assert_eq!(ask("GET DIAGNOSTICS @a=NUMBER, @b=MYSQL_ERRNO"), Answer::Syntax);
        assert_eq!(ask("GET DIAGNOSTICS CONDITION 1 @@x=MESSAGE_TEXT"), Answer::Syntax);
    }
}
