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
    /// 'u': only LF ends a line (else CR and CRLF do too, as ICU).
    unix: bool,
}

fn flags(mode: Option<TextMode>, match_type: Option<&str>) -> Result<Flags, String> {
    let mut f = Flags { fold: !mode.unwrap_or_else(crate::rare::texts).cased(), multi: false, dot_nl: false, unix: false };
    for c in match_type.unwrap_or("").chars() {
        match c {
            'c' => f.fold = false,
            'i' => f.fold = true,
            'm' => f.multi = true,
            'n' => f.dot_nl = true,
            'u' => f.unix = true,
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
    // ICU refuses an empty pattern (MySQL 3685).
    if pat.is_empty() {
        return Err("Illegal argument to a regular expression.".into());
    }
    if let Some(r) = CACHE.with(|c| c.borrow().get(&(pat.to_string(), f)).cloned()) {
        return Ok(r);
    }
    let icu = icu_pattern(pat)?;
    let r = RegexBuilder::new(&icu).case_insensitive(f.fold).multi_line(f.multi).dot_matches_new_line(f.dot_nl).crlf(!f.unix).size_limit(1 << 22).build().map_err(bad)?;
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

/// The `occ`th match (1-based) at or after byte `from`, matched in the
/// whole text so `^` still means its start (review of 005f001: matching a
/// slice made `^b` match 'ab' from position 2).
fn nth_at<'t>(re: &Regex, t: &'t str, from: usize, occ: usize) -> Option<regex::Captures<'t>> {
    let mut at = from;
    for k in 1..=occ {
        let c = re.captures_at(t, at)?;
        if k == occ {
            return Some(c);
        }
        let m = c.get(0).unwrap();
        at = if m.end() > m.start() { m.end() } else { t[m.end()..].chars().next().map_or(t.len() + 1, |ch| m.end() + ch.len_utf8()) };
        if at > t.len() {
            return None;
        }
    }
    None
}

/// ICU's replacement text in the regex crate's: `$n` takes as many digits
/// as keep it a group of the pattern (`$12` with one group is group 1 then
/// '2'), `${name}` a named group, `\x` is x as it is (so `\$` is a dollar
/// sign). Anything else after `$` is refused, as ICU.
fn icu_replacement(rep: &str, groups: usize) -> Result<String, String> {
    let mut out = String::with_capacity(rep.len() + 8);
    let mut it = rep.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some('$') => out.push_str("$$"),
                Some(x) => out.push(x),
                None => out.push('\\'),
            },
            '$' => match it.peek().copied() {
                Some(d) if d.is_ascii_digit() => {
                    let mut n = d.to_digit(10).unwrap() as usize;
                    it.next();
                    if n > groups {
                        return Err("Index out of bounds in regular expression search.".into());
                    }
                    while let Some(m) = it.peek().and_then(|x| x.to_digit(10)).map(|x| n * 10 + x as usize).filter(|m| *m <= groups) {
                        n = m;
                        it.next();
                    }
                    out.push_str(&format!("${{{}}}", n));
                }
                Some('{') => {
                    it.next();
                    let name: String = it.by_ref().take_while(|x| *x != '}').collect();
                    if !name.chars().next().is_some_and(|x| x.is_ascii_alphabetic()) || !name.chars().all(|x| x.is_ascii_alphanumeric()) {
                        return Err("A capture group has an invalid name.".into());
                    }
                    out.push_str(&format!("${{{}}}", name));
                }
                _ => return Err("A capture group has an invalid name.".into()),
            },
            x => out.push(x),
        }
    }
    Ok(out)
}

/// The replacement was normalized above to literals, $$ and dollar
/// references in braces. A single reference can copy the entire input.
fn append(out: &mut String, piece: &str) -> Result<(), String> {
    if piece.len() > crate::packet::MAX.saturating_sub(out.len()) {
        return Err(crate::packet::TOO_BIG.into());
    }
    out.push_str(piece);
    Ok(())
}

fn expand(out: &mut String, mut rep: &str, c: &regex::Captures) -> Result<(), String> {
    while let Some((before, after)) = rep.split_once('$') {
        append(out, before)?;
        if let Some(rest) = after.strip_prefix('$') {
            append(out, "$")?;
            rep = rest;
        } else {
            let (key, rest) = after.strip_prefix('{').and_then(|t| t.split_once('}')).ok_or("Invalid capture group")?;
            if let Some(m) = key.parse().map_or_else(|_| c.name(key), |i| c.get(i)) {
                append(out, m.as_str())?;
            }
            rep = rest;
        }
    }
    append(out, rep)
}

/// An ICU pattern in the regex crate's syntax: POSIX classes are Unicode
/// (`[[:alpha:]]` is \p{Alphabetic}, also outside brackets), `~~` in a
/// set is two tildes (the crate's symmetric difference). Possessive
/// quantifiers (`a++`, `a*+`, `a?+`, `a{2}+`), which the crate reads as
/// another quantifier, are refused.
fn icu_pattern(pat: &str) -> Result<String, String> {
    fn posix(name: &str) -> Option<&'static str> {
        Some(match name {
            "alpha" => r"\p{Alphabetic}",
            "upper" => r"\p{Uppercase}",
            "lower" => r"\p{Lowercase}",
            "digit" => r"\p{Nd}",
            "alnum" => r"\p{Alphabetic}\p{Nd}",
            "space" => r"\p{White_Space}",
            "punct" => r"\p{P}",
            "cntrl" => r"\p{Cc}",
            "blank" => r"\p{Zs}\t",
            "xdigit" => r"0-9A-Fa-f",
            _ => return None,
        })
    }
    let c: Vec<char> = pat.chars().collect();
    let mut out = String::with_capacity(pat.len() + 16);
    let (mut depth, mut i) = (0usize, 0usize);
    // The last thing written outside a set could take a quantifier.
    let mut quantified = false;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' {
            out.push(ch);
            if let Some(n) = c.get(i + 1) {
                out.push(*n);
            }
            i += 2;
            quantified = true;
            continue;
        }
        // [:name:] / [:^name:], in a set or alone.
        if ch == '[' && c.get(i + 1) == Some(&':') {
            if let Some(end) = (i + 2..c.len().saturating_sub(1)).find(|&k| c[k] == ':' && c[k + 1] == ']') {
                let inner: String = c[i + 2..end].iter().collect();
                let (neg, name) = inner.strip_prefix('^').map_or((false, inner.as_str()), |n| (true, n));
                if let Some(body) = posix(name) {
                    let set = if neg { format!("[^{}]", body) } else if depth > 0 { body.to_string() } else { format!("[{}]", body) };
                    out.push_str(&set);
                    i = end + 2;
                    quantified = true;
                    continue;
                }
            }
        }
        if depth > 0 {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    quantified = depth == 0;
                }
                '~' if c.get(i + 1) == Some(&'~') => {
                    out.push_str(r"\~\~");
                    i += 2;
                    continue;
                }
                _ => {}
            }
            out.push(ch);
            i += 1;
            continue;
        }
        match ch {
            '[' => {
                depth = 1;
                out.push(ch);
                // (A ] or ^] first is part of the set.)
                if c.get(i + 1) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if c.get(i + 1) == Some(&']') {
                    out.push_str(r"\]");
                    i += 1;
                }
                i += 1;
                continue;
            }
            '*' | '+' | '?' | '}' if quantified && c.get(i + 1) == Some(&'+') => {
                return Err(bad("possessive quantifiers (such as a++) are not supported yet"));
            }
            _ => {}
        }
        quantified = !matches!(ch, '(' | '|');
        out.push(ch);
        i += 1;
    }
    Ok(out)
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
    // The argument count first (REGEXP_LIKE(NULL) is 1582, not NULL);
    // then a NULL argument makes the result NULL, as MySQL.
    let (min, max) = match name {
        "regexp_like" => (2, 3),
        "regexp_instr" => (2, 6),
        "regexp_substr" => (2, 5),
        _ => (3, 6),
    };
    need(min, max)?;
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
            let hit = nth_at(&re, &t, from, occ as usize).map(|c| c.get(0).unwrap()).map(|m| if ret == 1 { m.end() } else { m.start() });
            Ok(Value::Int(hit.map_or(0, |b| (chars_before(&t, b) + 1) as i64)))
        }
        "regexp_substr" => {
            need(2, 5)?;
            let (t, f) = (text(0), flags(mode, a.get(4).and_then(|v| v.to_text()).as_deref())?);
            let re = compile(&text(1), f)?;
            let (pos, occ) = (int(2, 1), int(3, 1).max(1));
            let Some(from) = byte_at(&t, pos)? else { return Ok(Value::Null) };
            let hit = nth_at(&re, &t, from, occ as usize).map(|c| c.get(0).unwrap().as_str().to_string());
            Ok(hit.map_or(Value::Null, Value::Text))
        }
        "regexp_replace" => {
            need(3, 6)?;
            let (t, f) = (text(0), flags(mode, a.get(5).and_then(|v| v.to_text()).as_deref())?);
            let re = compile(&text(1), f)?;
            let rep = icu_replacement(&text(2), re.captures_len() - 1)?;
            // 0: every match; a negative occurrence is the first (as MySQL).
            let (pos, occ) = (int(3, 1), int(4, 0));
            if pos < 1 {
                return Err("Incorrect parameters in the call to native function 'regexp_replace'".into());
            }
            let Some(from) = byte_at(&t, pos)? else { return Ok(Value::Text(t)) };
            let (mut out, mut done) = (t[..from].to_string(), from);
            let mut k = 0;
            let mut at = from;
            while at <= t.len() {
                let Some(c) = re.captures_at(&t, at) else { break };
                let m = c.get(0).unwrap();
                k += 1;
                if occ <= 0 && occ != 0 && k > 1 {
                    break;
                }
                if occ == 0 || k == occ.max(1) as usize {
                    append(&mut out, &t[done..m.start()])?;
                    expand(&mut out, &rep, &c)?;
                    done = m.end();
                    if occ != 0 {
                        break;
                    }
                }
                at = if m.end() > m.start() { m.end() } else { t[m.end()..].chars().next().map_or(t.len() + 1, |ch| m.end() + ch.len_utf8()) };
            }
            append(&mut out, &t[done..])?;
            Ok(Value::Text(out))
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
        // Review of 005f001, against MySQL 8.0.45.
        assert_eq!(c("regexp_like", &[t("a\rb"), t("^b"), t("m")]), i(1));
        assert_eq!(c("regexp_like", &[t("a\rb"), t("^b"), t("mu")]), i(0));
        assert_eq!(c("regexp_replace", &[t("ab12cd"), t("([0-9]+)"), t("[\\1]")]), t("ab[1]cd"));
        assert_eq!(c("regexp_replace", &[t("ab12cd"), t("([0-9]+)"), t("[$1]")]), t("ab[12]cd"));
        assert_eq!(c("regexp_replace", &[t("ab12cd"), t("([0-9]+)"), t("$1a\\$")]), t("ab12a$cd"));
        assert_eq!(c("regexp_replace", &[t("a1b2c3"), t("[0-9]"), t("X"), i(1), i(-1)]), t("aXb2c3"));
        assert_eq!(c("regexp_replace", &[t("a1b2c3"), t("[0-9]"), t("X"), i(1), i(0)]), t("aXbXcX"));
        assert_eq!(c("regexp_replace", &[t("a1b2c3"), t("[0-9]"), t("X"), i(3), i(2)]), t("a1b2cX"));
        assert_eq!(c("regexp_substr", &[t("ab"), t("^b"), i(2)]), Value::Null);
        assert_eq!(c("regexp_replace", &[t("ab"), t("^b"), t("X"), i(2)]), t("ab"));
        assert_eq!(c("regexp_instr", &[t("ab"), t("b"), i(2)]), i(2));
        assert_eq!(c("regexp_replace", &[t("abc"), t("x*"), t("-")]), t("-a-b-c-"));
        assert!(call("regexp_like", &[Value::Null], None).unwrap_err().contains("parameter count"));
        assert!(call("regexp_like", &[t("abc"), t("")], None).unwrap_err().starts_with("Illegal argument"));
        // ICU, not the crate (review of 843ec6e).
        for p in ["a++a", "a*+", "a?+", "a{2}+", "\\d++", "[ab]++", "(a)++"] {
            assert!(call("regexp_like", &[t("aaa"), t(p)], None).unwrap_err().starts_with("Illegal argument"), "{}", p);
        }
        assert_eq!(c("regexp_like", &[t("aa"), t("a+?a")]), i(1));
        assert_eq!(c("regexp_like", &[t("é"), t("^[[:alpha:]]$")]), i(1));
        assert_eq!(c("regexp_like", &[t("É"), t("^[[:upper:]]$"), t("c")]), i(1));
        assert_eq!(c("regexp_like", &[t("٣"), t("^[[:digit:]]$")]), i(1));
        assert_eq!(c("regexp_like", &[t("é"), t("^[[:^alpha:]]$")]), i(0));
        assert_eq!(c("regexp_like", &[t("x1"), t("^[x[:digit:]]+$")]), i(1));
        assert_eq!(c("regexp_like", &[t("~"), t("^[a~~b]$")]), i(1));
        assert_eq!(c("regexp_like", &[t("]"), t("^[]a]$")]), i(1));
        assert_eq!(c("regexp_replace", &[t("a"), t("(a)"), t("$12")]), t("a2"));
        assert_eq!(c("regexp_replace", &[t("ab"), t("(a)(b)"), t("$21")]), t("b1"));
        assert!(call("regexp_replace", &[t("a"), t("(a)"), t("${1}")], None).unwrap_err().starts_with("A capture group has an invalid name"));
        assert!(call("regexp_replace", &[t("a"), t("(a)"), t("$x")], None).unwrap_err().starts_with("A capture group has an invalid name"));
        assert!(call("regexp_replace", &[t("a"), t("(a)"), t("$2")], None).unwrap_err().starts_with("Index out of bounds"));
        assert_eq!(c("regexp_replace", &[t("ab"), t("(?<x>a)"), t("[${x}]")]), t("[a]b"));
        assert!(call("regexp_replace", &[t("abc"), t(""), t("X")], None).unwrap_err().starts_with("Illegal argument"));
        assert!(call("regexp_replace", &[Value::Null], None).unwrap_err().contains("parameter count"));
        assert!(call("regexp_replace", &[t("a1"), t("[0-9]"), t("X"), i(0)], None).unwrap_err().starts_with("Incorrect parameters"));
        assert!(call("regexp_like", &[t("a"), t("a(?=b)")], None).is_err());
        assert!(call("regexp_like", &[t("a"), t("a"), t("z")], None).is_err());
        assert!(call("regexp_instr", &[t("a"), t("a"), i(0)], None).is_err());
    }
}
