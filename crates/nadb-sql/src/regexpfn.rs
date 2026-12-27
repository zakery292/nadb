//! REGEXP / RLIKE and REGEXP_LIKE, REGEXP_INSTR, REGEXP_SUBSTR,
//! REGEXP_REPLACE (ROADMAP M3.3), on the `regex` crate.
//!
//! MySQL 8 uses ICU. The common syntax is the same; what `regex` does not
//! have (back-references `\1`, look-around `(?=`, possessive `*+`) is
//! refused with MySQL's error for a bad pattern, never matched otherwise.
//! Case follows the operands' collation (folded unless it is binary or
//! `_bin`), as MySQL; match_type c / i / m / n / u overrides, as there.

use std::cell::RefCell;
use std::collections::HashMap;

use regex::{Regex, RegexBuilder};

use crate::value::{TextMode, Value};

/// MySQL's 3692-family message for a pattern it cannot compile.
fn bad(e: impl std::fmt::Display) -> String {
    format!("Illegal argument to a regular expression: {}", e)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Flags {
    fold: bool,
    multi: bool,
    dot_nl: bool,
}

fn flags(mode: Option<TextMode>, match_type: Option<&str>) -> Result<Flags, String> {
    let mut f = Flags { fold: !matches!(mode, Some(TextMode::Exact { .. })), multi: false, dot_nl: false };
    for c in match_type.unwrap_or("").chars() {
        match c {
            'c' => f.fold = false,
            'i' => f.fold = true,
            'm' => f.multi = true,
            'n' => f.dot_nl = true,
            'u' => {}
            _ => return Err(format!("Incorrect arguments to regexp: match type '{}'", c)),
        }
    }
    Ok(f)
}

thread_local! {
    /// Compiled patterns, so a pattern is compiled once per statement and
    /// thread, not once per row (cleared when it grows past 64).
    static CACHE: RefCell<HashMap<(String, Flags), Regex>> = RefCell::new(HashMap::new());
}

fn compile(pat: &str, f: Flags) -> Result<Regex, String> {
    if let Some(r) = CACHE.with(|c| c.borrow().get(&(pat.to_string(), f)).cloned()) {
        return Ok(r);
    }
    let r = RegexBuilder::new(pat).case_insensitive(f.fold).multi_line(f.multi).dot_matches_new_line(f.dot_nl).size_limit(1 << 22).build().map_err(bad)?;
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 64 {
            c.clear();
        }
        c.insert((pat.to_string(), f), r.clone());
    });
    Ok(r)
}

/// The byte offset of 1-based character position `pos` (past the end: None).
fn byte_at(t: &str, pos: i128) -> Result<Option<usize>, String> {
    if pos < 1 {
        return Err("Index out of bounds in regular expression search.".into());
    }
    let n = t.chars().count() as i128;
    if pos > n + 1 {
        return Err("Index out of bounds in regular expression search.".into());
    }
    Ok(t.char_indices().map(|(i, _)| i).chain(std::iter::once(t.len())).nth((pos - 1) as usize))
}

fn chars_before(t: &str, b: usize) -> i128 {
    t[..b].chars().count() as i128
}

/// One REGEXP function. `a` holds its evaluated arguments; `mode` the
/// collation of subject and pattern together.
pub fn call(name: &str, a: &[Value], mode: Option<TextMode>) -> Result<Value, String> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    let need = |min: usize, max: usize| -> Result<(), String> {
        if a.len() < min || a.len() > max {
            Err(format!("Incorrect parameter count in the call to native function '{}'", name.to_ascii_uppercase()))
        } else {
            Ok(())
        }
    };
    // Optional arguments given as NULL make the result NULL, as MySQL.
    if a.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let text = |i: usize| arg(i).to_text().unwrap_or_default();
    let int = |i: usize, d: i128| if i < a.len() { arg(i).as_i128().unwrap_or(0) } else { d };
    match name {
        "regexp_like" => {
            need(2, 3)?;
            let f = flags(mode, a.get(2).and_then(|v| v.to_text()).as_deref())?;
            Ok(Value::Int(compile(&text(1), f)?.is_match(&text(0)) as i64))
        }
        "regexp_instr" => {
            need(2, 6)?;
            let (t, f) = (text(0), flags(mode, a.get(5).and_then(|v| v.to_text()).as_deref())?);
            let re = compile(&text(1), f)?;
            let (pos, occ, ret) = (int(2, 1), int(3, 1).max(1), int(4, 0));
            if ret != 0 && ret != 1 {
                return Err("Incorrect arguments to regexp_instr: return_option must be 1 or 0.".into());
            }
            let Some(from) = byte_at(&t, pos)? else { return Ok(Value::Int(0)) };
            let hit = re.find_iter(&t[from..]).nth((occ - 1) as usize).map(|m| if ret == 1 { m.end() } else { m.start() });
            Ok(Value::Int(hit.map_or(0, |b| (chars_before(&t, from + b) + 1) as i64)))
        }
        "regexp_substr" => {
            need(2, 5)?;
            let (t, f) = (text(0), flags(mode, a.get(4).and_then(|v| v.to_text()).as_deref())?);
            let re = compile(&text(1), f)?;
            let (pos, occ) = (int(2, 1), int(3, 1).max(1));
            let Some(from) = byte_at(&t, pos)? else { return Ok(Value::Null) };
            let hit = re.find_iter(&t[from..]).nth((occ - 1) as usize).map(|m| m.as_str().to_string());
            Ok(hit.map_or(Value::Null, Value::Text))
        }
        "regexp_replace" => {
            need(3, 6)?;
            let (t, f) = (text(0), flags(mode, a.get(5).and_then(|v| v.to_text()).as_deref())?);
            let re = compile(&text(1), f)?;
            let rep = text(2);
            let (pos, occ) = (int(3, 1), int(4, 0));
            let Some(from) = byte_at(&t, pos)? else { return Ok(Value::Text(t)) };
            let (head, tail) = t.split_at(from);
            let out = if occ <= 0 {
                re.replace_all(tail, rep.as_str()).into_owned()
            } else {
                match re.captures_iter(tail).nth((occ - 1) as usize) {
                    Some(c) => {
                        let m = c.get(0).unwrap();
                        let mut s = tail[..m.start()].to_string();
                        c.expand(&rep, &mut s);
                        s.push_str(&tail[m.end()..]);
                        s
                    }
                    None => tail.to_string(),
                }
            };
            Ok(Value::Text(format!("{}{}", head, out)))
        }
        _ => Err(format!("function {}() is not supported yet", name)),
    }
}

pub const NAMES: &[&str] = &["regexp_like", "regexp_instr", "regexp_substr", "regexp_replace"];

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }
    fn i(n: i64) -> Value {
        Value::Int(n)
    }

    /// Results from the MySQL 8.0 manual's examples for each function.
    #[test]
    fn manual_examples() {
        let c = |n: &str, a: &[Value]| call(n, a, None).unwrap();
        assert_eq!(c("regexp_like", &[t("CamelCase"), t("CAMELCASE")]), i(1));
        assert_eq!(c("regexp_like", &[t("CamelCase"), t("CAMELCASE"), t("c")]), i(0));
        assert_eq!(c("regexp_like", &[t("abc"), t("ABC"), t("c")]), i(0));
        assert_eq!(call("regexp_like", &[t("abc"), t("ABC")], Some(TextMode::Exact { pad: true })).unwrap(), i(0));
        assert_eq!(c("regexp_like", &[t("Michael!"), t(".*")]), i(1));
        assert_eq!(c("regexp_like", &[t("new*\nline"), t("new\\*.\\*line")]), i(0));
        assert_eq!(c("regexp_like", &[t("a"), t("^[a-d]")]), i(1));
        assert_eq!(c("regexp_instr", &[t("dog cat dog"), t("dog")]), i(1));
        assert_eq!(c("regexp_instr", &[t("dog cat dog"), t("dog"), i(2)]), i(9));
        assert_eq!(c("regexp_instr", &[t("aa aaa aaaa"), t("a{2}")]), i(1));
        assert_eq!(c("regexp_instr", &[t("aa aaa aaaa"), t("a{4}")]), i(8));
        assert_eq!(c("regexp_instr", &[t("aa aaa aaaa"), t("a{4}"), i(1), i(1), i(1)]), i(12));
        assert_eq!(c("regexp_replace", &[t("a b c"), t("b"), t("X")]), t("a X c"));
        assert_eq!(c("regexp_replace", &[t("abc def ghi"), t("[a-z]+"), t("X"), i(1), i(3)]), t("abc def X"));
        assert_eq!(c("regexp_substr", &[t("abc def ghi"), t("[a-z]+")]), t("abc"));
        assert_eq!(c("regexp_substr", &[t("abc def ghi"), t("[a-z]+"), i(1), i(3)]), t("ghi"));
        assert_eq!(c("regexp_substr", &[t("abc"), t("x")]), Value::Null);
        assert_eq!(c("regexp_like", &[Value::Null, t("a")]), Value::Null);
        // Characters, not bytes.
        assert_eq!(c("regexp_instr", &[t("ééx"), t("x")]), i(3));
        assert_eq!(c("regexp_replace", &[t("aXbX"), t("x"), t("-"), i(3)]), t("aXb-"));
        // What `regex` lacks is an error, not a wrong answer.
        assert!(call("regexp_like", &[t("aa"), t("(a)\\1")], None).unwrap_err().starts_with("Illegal argument"));
        assert!(call("regexp_like", &[t("a"), t("a(?=b)")], None).is_err());
        assert!(call("regexp_like", &[t("a"), t("a"), t("z")], None).is_err());
        assert!(call("regexp_instr", &[t("a"), t("a"), i(0)], None).is_err());
    }
}
