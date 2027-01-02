//! MySQL's JSON functions. A JSON value in an expression is
//! `Value::Json(text)`, the text as `json::normalize` writes it (numbers as
//! they came: a DECIMAL keeps its digits). Results were compared with MySQL
//! 8.0 for every function here.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::json::{escaped, normalize, unescape};
use crate::value::{parse_number, Value};

/// Wrappers the query layer puts around expressions (names no user can
/// write): a JSON column's text as JSON; 0/1 as false/true; a date as JSON
/// writes it; JSON as a text, where several types meet.
pub const AS_JSON: &str = "as json";
pub const JSON_BOOL: &str = "json bool";
pub const JSON_DATE: &str = "json date";
pub const JSON_TEXT: &str = "json text";
pub const MEMBER_OF: &str = "member of";

#[path = "jsontable.rs"]
pub(crate) mod table;

const MAX_DEPTH: usize = 100;
const TOO_DEEP: &str = "The JSON document exceeds the maximum depth.";

#[derive(Clone, Debug)]
enum J {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<J>),
    /// Sorted by name length, then name.
    Obj(Vec<(String, J)>),
}

// ---------- reading and writing ----------

/// Where the value that starts at `i` ends (`b` is normalized text).
fn skip(b: &[u8], mut i: usize) -> usize {
    match b.get(i) {
        Some(b'"') => {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += 1 + usize::from(b[i] == b'\\');
            }
            i + 1
        }
        Some(b'[' | b'{') => {
            let mut depth = 0;
            while i < b.len() {
                match b[i] {
                    b'"' => {
                        i = skip(b, i);
                        continue;
                    }
                    b'[' | b'{' => depth += 1,
                    b']' | b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return i + 1;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            i
        }
        _ => {
            while i < b.len() && !matches!(b[i], b',' | b']' | b'}') {
                i += 1;
            }
            i
        }
    }
}

fn parse(t: &str) -> J {
    fn value(t: &str, i: &mut usize) -> J {
        let b = t.as_bytes();
        let from = *i;
        match b.get(from) {
            Some(b'[') => {
                let mut out = Vec::new();
                *i += 1;
                while *i < b.len() && b[*i] != b']' {
                    out.push(value(t, i));
                    if b.get(*i) == Some(&b',') {
                        *i += 2;
                    }
                }
                *i += 1;
                J::Arr(out)
            }
            Some(b'{') => {
                let mut out = Vec::new();
                *i += 1;
                while *i < b.len() && b[*i] != b'}' {
                    let end = skip(b, *i);
                    let name = unescape(&t[*i..end]).unwrap_or_default();
                    *i = end + 2;
                    out.push((name, value(t, i)));
                    if b.get(*i) == Some(&b',') {
                        *i += 2;
                    }
                }
                *i += 1;
                J::Obj(out)
            }
            _ => {
                *i = skip(b, from).min(b.len());
                let s = &t[from..*i];
                match s {
                    "null" => J::Null,
                    "true" => J::Bool(true),
                    "false" => J::Bool(false),
                    _ if s.starts_with('"') => J::Str(unescape(s).unwrap_or_default()),
                    _ => J::Num(s.to_string()),
                }
            }
        }
    }
    value(t, &mut 0)
}

fn write(j: &J, out: &mut String) {
    match j {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Num(n) => out.push_str(n),
        J::Str(s) => escaped(s, out),
        J::Arr(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write(x, out);
            }
            out.push(']');
        }
        J::Obj(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                escaped(k, out);
                out.push_str(": ");
                write(x, out);
            }
            out.push('}');
        }
    }
}

/// Levels of nesting in normalized text; a scalar is 1.
pub fn depth(t: &str) -> usize {
    let b = t.as_bytes();
    let (mut i, mut now, mut most) = (0, 0usize, 0);
    let mut empty = false;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i = skip(b, i);
                empty = false;
                continue;
            }
            b'[' | b'{' => {
                now += 1;
                most = most.max(now);
                empty = true;
            }
            b']' | b'}' => {
                if !empty {
                    most = most.max(now + 1);
                }
                empty = false;
                now -= 1;
            }
            _ => empty = false,
        }
        i += 1;
    }
    most.max(1)
}

/// Exact size including quotes, escapes and optional indentation.
/// Measuring the tree avoids allocating its serialized form twice.
fn size(j: &J, indent: Option<usize>) -> usize {
    let next = indent.map(|n| n + 1);
    let line = |n: usize| 1 + n * 2;
    let list = |count: usize| {
        let punctuation = 2 + count.saturating_sub(1);
        match indent {
            Some(n) if count > 0 => punctuation + count * line(n + 1) + line(n),
            _ => punctuation + count.saturating_sub(1),
        }
    };
    match j {
        J::Null | J::Bool(true) => 4,
        J::Bool(false) => 5,
        J::Num(n) => n.len(),
        J::Str(s) => crate::packet::quoted(s),
        J::Arr(a) => list(a.len()) + a.iter().map(|v| size(v, next)).sum::<usize>(),
        J::Obj(m) => list(m.len()) + m.iter().map(|(k, v)| crate::packet::quoted(k) + 2 + size(v, next)).sum::<usize>(),
    }
}

fn made(j: &J) -> Result<Value, String> {
    let n = size(j, None);
    if n > crate::packet::MAX {
        return Err(crate::packet::TOO_BIG.into());
    }
    let mut s = String::with_capacity(n);
    write(j, &mut s);
    if depth(&s) > MAX_DEPTH + 1 {
        return Err(TOO_DEEP.into());
    }
    Ok(Value::Json(s))
}

fn put(m: &mut Vec<(String, J)>, k: String, v: J) {
    match find(m, &k) {
        Ok(i) => m[i].1 = v,
        Err(i) => m.insert(i, (k, v)),
    }
}

fn find(m: &[(String, J)], k: &str) -> Result<usize, usize> {
    m.binary_search_by(|(x, _)| (x.len(), x.as_str()).cmp(&(k.len(), k)))
}

/// An SQL value as JSON.
fn to_j(v: &Value) -> Result<J, String> {
    Ok(match v {
        Value::Null => J::Null,
        Value::Json(t) => parse(t),
        Value::Text(t) => J::Str(t.clone()),
        Value::Float(f) if f.is_finite() => J::Num(normalize(&format!("{:e}", f))?),
        Value::Bytes(_) => return Err("Cannot create a JSON value from a string with CHARACTER SET 'binary'.".into()),
        v => J::Num(v.to_text().unwrap_or_default()),
    })
}

/// An SQL value as JSON text (CAST(x AS JSON), aggregates).
pub fn json_of(v: &Value) -> Result<String, String> {
    let mut s = String::new();
    write(&to_j(v)?, &mut s);
    Ok(s)
}

// ---------- comparing ----------

fn number(t: &str) -> Value {
    parse_number(t).filter(|v| !matches!(v, Value::Text(_))).unwrap_or_else(|| Value::Float(t.parse().unwrap_or(0.0)))
}

fn cmp(a: &J, b: &J) -> Ordering {
    let rank = |j: &J| match j {
        J::Null => 0,
        J::Num(_) => 1,
        J::Str(_) => 2,
        J::Obj(_) => 3,
        J::Arr(_) => 4,
        J::Bool(_) => 5,
    };
    match (a, b) {
        (J::Num(x), J::Num(y)) => crate::eval::compare(&number(x), &number(y)).unwrap_or(Ordering::Equal),
        (J::Str(x), J::Str(y)) => x.cmp(y),
        (J::Bool(x), J::Bool(y)) => x.cmp(y),
        (J::Arr(x), J::Arr(y)) => x.iter().zip(y).map(|(a, b)| cmp(a, b)).find(|o| *o != Ordering::Equal).unwrap_or(x.len().cmp(&y.len())),
        (J::Obj(x), J::Obj(y)) => x.len().cmp(&y.len()).then_with(|| {
            let each = |((k, a), (l, b)): (&(String, J), &(String, J))| k.cmp(l).then_with(|| cmp(a, b));
            x.iter().zip(y).map(each).find(|o| *o != Ordering::Equal).unwrap_or(Ordering::Equal)
        }),
        _ => rank(a).cmp(&rank(b)),
    }
}

/// A comparison with JSON on either side: by JSON's types ("1" is not 1),
/// texts as they are.
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    if a.is_null() || b.is_null() {
        return None;
    }
    if let (Value::Json(x), Value::Json(y)) = (a, b) {
        if x == y {
            return Some(Ordering::Equal);
        }
    }
    Some(cmp(&to_j(a).ok()?, &to_j(b).ok()?))
}

/// The same text for all equal JSON values (1 and 1.0).
pub fn key(t: &str) -> String {
    fn plain(j: &mut J) {
        match j {
            J::Num(n) => {
                let v = number(n);
                *n = crate::query::number_key(&v);
            }
            J::Arr(a) => a.iter_mut().for_each(plain),
            J::Obj(m) => m.iter_mut().for_each(|(_, v)| plain(v)),
            _ => {}
        }
    }
    let mut j = parse(t);
    plain(&mut j);
    let mut s = String::new();
    write(&j, &mut s);
    s
}

/// The number a JSON value is in a sum: a text's leading number, true is 1.
pub fn as_number(t: &str) -> Value {
    match t.as_bytes().first() {
        Some(b'"') => crate::eval::leading_number(&unescape(t).unwrap_or_default()),
        Some(b't') => Value::Int(1),
        Some(b'-' | b'0'..=b'9') => number(t),
        _ => Value::Int(0),
    }
}

/// The number a JSON value is when stored in a number column, None if none.
pub fn strict_number(t: &str) -> Option<Value> {
    match t.as_bytes().first() {
        Some(b'"') => parse_number(&unescape(t)?),
        Some(b't') => Some(Value::Int(1)),
        Some(b'f') => Some(Value::Int(0)),
        Some(b'-' | b'0'..=b'9') => Some(number(t)),
        _ => None,
    }
}

/// JSON_UNQUOTE of JSON: a string's characters, else the text.
pub fn unquoted(t: &str) -> String {
    if t.starts_with('"') { unescape(t).unwrap_or_default() } else { t.to_string() }
}

// ---------- paths ----------

#[derive(Clone, Debug, PartialEq)]
struct At {
    n: usize,
    from_end: bool,
}

#[derive(Clone, Debug)]
enum Leg {
    Name(String),
    AnyName,
    Cell(At),
    Cells(At, At),
    AnyCell,
    /// `**`: the value and everything in it.
    Within,
}

impl At {
    /// Its place among `len`; None before the first (`last-n`).
    fn of(&self, len: usize) -> Option<usize> {
        if self.from_end { len.checked_sub(self.n + 1) } else { Some(self.n) }
    }
    /// What is no array counts as an array of itself.
    fn is_self(&self) -> bool {
        self.of(1) == Some(0)
    }
}

fn parse_path(p: &str) -> Result<Vec<Leg>, String> {
    let b = p.as_bytes();
    let bad = |i: usize| Err(format!("Invalid JSON path expression. The error is around character position {}.", p.get(..i.min(p.len())).map_or(i, |x| x.chars().count())));
    let space = |i: &mut usize| {
        while matches!(b.get(*i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            *i += 1;
        }
    };
    let mut i = 0;
    space(&mut i);
    if b.get(i) != Some(&b'$') {
        return bad((i + 1).min(b.len()));
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        space(&mut i);
        match b.get(i) {
            None => break,
            Some(b'.') => {
                i += 1;
                space(&mut i);
                match b.get(i) {
                    Some(b'*') => {
                        i += 1;
                        out.push(Leg::AnyName);
                    }
                    Some(b'"') => {
                        let end = skip(b, i);
                        match p.get(i..end).and_then(unescape) {
                            Some(n) => out.push(Leg::Name(n)),
                            None => return bad(i),
                        }
                        i = end;
                    }
                    Some(_) => {
                        let from = i;
                        while i < b.len() && !matches!(b[i], b' ' | b'\t' | b'\n' | b'\r' | b'.' | b'[' | b'*') {
                            i += 1;
                        }
                        if !plain_name(&p[from..i]) {
                            return bad(i);
                        }
                        out.push(Leg::Name(p[from..i].to_string()));
                    }
                    None => return bad(i),
                }
            }
            Some(b'[') => {
                i += 1;
                space(&mut i);
                if b.get(i) == Some(&b'*') {
                    i += 1;
                    out.push(Leg::AnyCell);
                } else {
                    let at = |i: &mut usize| -> Option<At> {
                        let digits = |i: &mut usize| {
                            let from = *i;
                            while matches!(b.get(*i), Some(b'0'..=b'9')) {
                                *i += 1;
                            }
                            p[from..*i].parse::<u32>().ok().map(|n| n as usize)
                        };
                        if b[*i..].starts_with(b"last") {
                            *i += 4;
                            let mut j = *i;
                            space(&mut j);
                            if b.get(j) != Some(&b'-') {
                                return Some(At { n: 0, from_end: true });
                            }
                            j += 1;
                            space(&mut j);
                            *i = j;
                            return digits(i).map(|n| At { n, from_end: true });
                        }
                        digits(i).map(|n| At { n, from_end: false })
                    };
                    let Some(first) = at(&mut i) else { return bad(i) };
                    let gap = i;
                    space(&mut i);
                    if i > gap && b[i..].starts_with(b"to") && matches!(b.get(i + 2), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                        i += 2;
                        space(&mut i);
                        let Some(to) = at(&mut i) else { return bad(i) };
                        if first.from_end == to.from_end && (if to.from_end { to.n > first.n } else { to.n < first.n }) {
                            return bad(i);
                        }
                        out.push(Leg::Cells(first, to));
                        space(&mut i);
                    } else {
                        out.push(Leg::Cell(first));
                    }
                }
                space(&mut i);
                if b.get(i) != Some(&b']') {
                    return bad(i + 1);
                }
                i += 1;
            }
            Some(b'*') if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                space(&mut i);
                // Something must follow, and not another *.
                if !matches!(b.get(i), Some(b'.' | b'[')) {
                    return bad(i);
                }
                out.push(Leg::Within);
            }
            Some(_) => return bad(i),
        }
    }
    if out.len() > MAX_DEPTH {
        return bad(p.len());
    }
    Ok(out)
}

/// A name a path can hold without quotes.
fn plain_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$') && c.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '\u{200c}' | '\u{200d}'))
}

fn many(legs: &[Leg]) -> bool {
    legs.iter().any(|l| !matches!(l, Leg::Name(_) | Leg::Cell(_)))
}

/// A path that names one place.
fn one_place(p: &str) -> Result<Vec<Leg>, String> {
    let legs = parse_path(p)?;
    if many(&legs) {
        return Err("In this situation, path expressions may not contain the * and ** tokens or an array range.".into());
    }
    Ok(legs)
}

/// What a path finds, in document order, each place once.
/// `wrap`: does what is no array count as an array of itself?
fn seek<'a>(root: &'a J, legs: &[Leg], wrap: bool) -> Vec<&'a J> {
    fn within<'a>(j: &'a J, out: &mut Vec<&'a J>) {
        out.push(j);
        match j {
            J::Arr(a) => a.iter().for_each(|x| within(x, out)),
            J::Obj(m) => m.iter().for_each(|(_, x)| within(x, out)),
            _ => {}
        }
    }
    let mut at = vec![root];
    let mut twice = false;
    for leg in legs {
        let mut next: Vec<&J> = Vec::new();
        for j in at {
            match (leg, j) {
                (Leg::Name(k), J::Obj(m)) => next.extend(find(m, k).ok().map(|i| &m[i].1)),
                (Leg::AnyName, J::Obj(m)) => next.extend(m.iter().map(|(_, v)| v)),
                (Leg::Cell(c), J::Arr(a)) => next.extend(c.of(a.len()).and_then(|i| a.get(i))),
                (Leg::Cell(c), _) if wrap && c.is_self() => next.push(j),
                (Leg::AnyCell, J::Arr(a)) => next.extend(a),
                (Leg::Cells(from, to), _) if wrap || matches!(j, J::Arr(_)) => {
                    let me = std::slice::from_ref(j);
                    let a = if let J::Arr(a) = j { a.as_slice() } else { me };
                    let end = to.of(a.len()).map_or(0, |i| (i + 1).min(a.len()));
                    next.extend(a.get(from.of(a.len()).unwrap_or(0)..end).unwrap_or(&[]));
                }
                (Leg::Within, _) => within(j, &mut next),
                _ => {}
            }
        }
        // `**` can reach one place by several ways.
        twice |= matches!(leg, Leg::Within);
        if twice {
            let mut met: HashSet<*const J> = HashSet::with_capacity(next.len());
            next.retain(|j| met.insert(*j as *const J));
        }
        at = next;
    }
    at
}

/// `seek` for a path to one place, in the text itself: a column holds
/// kilobytes and most queries want one member of it.
fn seek_text<'a>(t: &'a str, legs: &[Leg]) -> Option<&'a str> {
    let b = t.as_bytes();
    let mut i = 0;
    let mut name = String::new();
    for leg in legs {
        match (leg, b.get(i)?) {
            (Leg::Name(k), b'{') => {
                name.clear();
                escaped(k, &mut name);
                i += 1;
                loop {
                    if *b.get(i)? != b'"' {
                        return None;
                    }
                    let end = skip(b, i);
                    let hit = t.get(i..end) == Some(name.as_str());
                    i = end + 2;
                    if hit {
                        break;
                    }
                    i = skip(b, i);
                    if *b.get(i)? != b',' {
                        return None;
                    }
                    i += 2;
                }
            }
            (Leg::Cell(c), b'[') => {
                i += 1;
                let first = i;
                let len = |mut i: usize| {
                    let mut n = 0;
                    while i < b.len() && b[i] != b']' {
                        n += 1;
                        i = skip(b, i);
                        if b.get(i) != Some(&b',') {
                            break;
                        }
                        i += 2;
                    }
                    n
                };
                let mut skipped = c.of(if c.from_end { len(first) } else { 0 })?;
                if *b.get(i)? == b']' {
                    return None;
                }
                while skipped > 0 {
                    i = skip(b, i);
                    if *b.get(i)? != b',' {
                        return None;
                    }
                    i += 2;
                    skipped -= 1;
                }
            }
            (Leg::Cell(c), _) if c.is_self() => {}
            _ => return None,
        }
    }
    t.get(i..skip(b, i))
}

fn place<'a>(root: &'a mut J, legs: &[Leg]) -> Option<&'a mut J> {
    let mut at = root;
    for leg in legs {
        at = match (leg, at) {
            (Leg::Name(k), J::Obj(m)) => {
                let i = find(m, k).ok()?;
                &mut m[i].1
            }
            (Leg::Cell(c), J::Arr(a)) => {
                let i = c.of(a.len())?;
                a.get_mut(i)?
            }
            (Leg::Cell(c), j) if c.is_self() && !matches!(j, J::Arr(_)) => j,
            _ => return None,
        };
    }
    Some(at)
}

// ---------- the functions ----------

/// A document argument as normalized text; None for NULL.
fn doc(a: &[Value], i: usize, f: &str) -> Result<Option<String>, String> {
    match a.get(i) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Json(t)) => Ok(Some(t.clone())),
        Some(Value::Text(t)) => normalize(t).map(Some).map_err(|e| match e.strip_prefix("Invalid JSON text: ") {
            Some(why) => format!("Invalid JSON text in argument {} to function {}: {}", i + 1, f, why),
            None => e,
        }),
        Some(_) => Err(format!("Invalid data type for JSON data in argument {} to function {}; a JSON string or JSON type is required.", i + 1, f)),
    }
}

/// A path argument; None for NULL.
fn path(v: &Value, single: bool) -> Result<Option<Vec<Leg>>, String> {
    match v.to_text() {
        None => Ok(None),
        Some(p) if single => one_place(&p).map(Some),
        Some(p) => parse_path(&p).map(Some),
    }
}

fn extract(t: &str, paths: &[Vec<Leg>]) -> Result<Value, String> {
    if let [p] = paths {
        if !many(p) {
            return Ok(seek_text(t, p).map_or(Value::Null, |t| Value::Json(t.to_string())));
        }
    }
    let root = parse(t);
    let mut s = String::from("[");
    let mut any = false;
    for p in paths {
        for j in seek(&root, p, true) {
            if s.len() + size(j, None) + if any { 3 } else { 1 } > crate::packet::MAX {
                return Err(crate::packet::TOO_BIG.into());
            }
            if any {
                s.push_str(", ");
            }
            any = true;
            write(j, &mut s);
        }
    }
    s.push(']');
    if any && depth(&s) > MAX_DEPTH + 1 {
        return Err(TOO_DEEP.into());
    }
    Ok(if any { Value::Json(s) } else { Value::Null })
}

fn contains(t: &J, c: &J) -> bool {
    match (t, c) {
        // (An array of the list is looked for among the arrays only: [1, 2]
        // does not hold [[1, 2]].)
        (J::Arr(a), J::Arr(c)) => c.iter().all(|x| match x {
            J::Arr(_) => a.iter().any(|y| matches!(y, J::Arr(_)) && contains(y, x)),
            _ => contains(t, x),
        }),
        (J::Arr(t), _) => t.iter().any(|x| contains(x, c)),
        (J::Obj(t), J::Obj(c)) => c.iter().all(|(k, x)| find(t, k).is_ok_and(|i| contains(&t[i].1, x))),
        _ => cmp(t, c) == Ordering::Equal,
    }
}

fn patch(to: J, with: J) -> J {
    let J::Obj(with) = with else { return with };
    let mut m = if let J::Obj(m) = to { m } else { Vec::new() };
    for (k, v) in with {
        let old = find(&m, &k);
        if matches!(v, J::Null) {
            if let Ok(i) = old {
                m.remove(i);
            }
            continue;
        }
        let was = old.map_or(J::Null, |i| std::mem::replace(&mut m[i].1, J::Null));
        put(&mut m, k, patch(was, v));
    }
    J::Obj(m)
}

fn preserve(a: J, b: J) -> J {
    match (a, b) {
        (J::Obj(mut m), J::Obj(n)) => {
            for (k, v) in n {
                let v = match find(&m, &k) {
                    Ok(i) => preserve(std::mem::replace(&mut m[i].1, J::Null), v),
                    Err(_) => v,
                };
                put(&mut m, k, v);
            }
            J::Obj(m)
        }
        (a, b) => {
            let list = |j: J| if let J::Arr(a) = j { a } else { vec![j] };
            let mut a = list(a);
            a.extend(list(b));
            J::Arr(a)
        }
    }
}

fn pretty(j: &J, pad: usize, out: &mut String) {
    let line = |n: usize, out: &mut String| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", n));
    };
    match j {
        J::Arr(a) if !a.is_empty() => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(pad + 1, out);
                pretty(x, pad + 1, out);
            }
            line(pad, out);
            out.push(']');
        }
        J::Obj(m) if !m.is_empty() => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(pad + 1, out);
                escaped(k, out);
                out.push_str(": ");
                pretty(x, pad + 1, out);
            }
            line(pad, out);
            out.push('}');
        }
        j => write(j, out),
    }
}

/// The paths of the texts LIKE `pat`, under the places in `roots` (None:
/// anywhere).
struct Search<'a> {
    pat: &'a str,
    one: bool,
    out: Vec<String>,
}

impl Search<'_> {
    fn go(&mut self, j: &J, path: &mut String) {
        let (pat, one, out) = (self.pat, self.one, &mut self.out);
        places(j, path, &mut |j, path| {
            if matches!(j, J::Str(s) if !(one && !out.is_empty()) && crate::eval::like(s, pat, crate::value::TextMode::Exact { pad: false })) {
                out.push(path.to_string());
            }
        });
    }
}

/// Every value in `j`, itself first, with its path.
fn places<'a>(j: &'a J, path: &mut String, f: &mut dyn FnMut(&'a J, &str)) {
    f(j, path);
    let len = path.len();
    match j {
        J::Arr(a) => {
            for (i, x) in a.iter().enumerate() {
                path.push_str(&format!("[{}]", i));
                places(x, path, f);
                path.truncate(len);
            }
        }
        J::Obj(m) => {
            for (k, x) in m {
                path.push('.');
                if plain_name(k) { path.push_str(k) } else { escaped(k, path) }
                places(x, path, f);
                path.truncate(len);
            }
        }
        _ => {}
    }
}

/// A path to one place as MySQL writes it in an answer: `last` stays.
fn written(legs: &[Leg]) -> Option<String> {
    let mut out = "$".to_string();
    for l in legs {
        match l {
            Leg::Name(k) => {
                out.push('.');
                if plain_name(k) { out.push_str(k) } else { escaped(k, &mut out) }
            }
            Leg::Cell(At { n: 0, from_end: true }) => out.push_str("[last]"),
            Leg::Cell(At { n, from_end: true }) => out.push_str(&format!("[last-{}]", n)),
            Leg::Cell(At { n, .. }) => out.push_str(&format!("[{}]", n)),
            _ => return None,
        }
    }
    Some(out)
}

/// 'one' or 'all'; None for NULL.
fn one_or_all(v: &Value, f: &str) -> Result<Option<bool>, String> {
    match v.to_text().map(|t| t.to_ascii_lowercase()).as_deref() {
        None => Ok(None),
        Some("one") => Ok(Some(true)),
        Some("all") => Ok(Some(false)),
        _ => Err(format!("The oneOrAll argument to {} may take these values: 'one' or 'all'.", f)),
    }
}

/// How many arguments each takes: (least, most, their step after the least).
fn arity(f: &str) -> Option<(usize, usize, usize)> {
    const ANY: usize = usize::MAX;
    Some(match f {
        "json_extract" | "json_remove" => (2, ANY, 1),
        "json_set" | "json_insert" | "json_replace" | "json_array_append" | "json_array_insert" => (3, ANY, 2),
        "json_contains" => (2, 3, 1),
        "json_contains_path" => (3, ANY, 1),
        "json_search" => (3, ANY, 1),
        "json_object" => (0, ANY, 2),
        "json_array" => (0, ANY, 1),
        "json_merge" | "json_merge_preserve" | "json_merge_patch" => (2, ANY, 1),
        "json_overlaps" | MEMBER_OF => (2, 2, 1),
        "json_length" | "json_keys" => (1, 2, 1),
        "json_value" => (2, 5, 1),
        "json_storage_size" | "json_storage_free" | "json_type" | "json_valid" | "json_depth" | "json_pretty" | "json_quote" | "json_unquote" => (1, 1, 1),
        AS_JSON | JSON_BOOL | JSON_DATE | JSON_TEXT => (1, 1, 1),
        _ => return None,
    })
}

/// What JSON_VALUE gives in place of a value: NULL, or a DEFAULT as its
/// type; None is an error.
fn otherwise(v: Option<&Value>, ty: Option<&str>) -> Result<Option<Value>, String> {
    use crate::value::Kind;
    let Some(t) = v.and_then(|v| v.to_text()) else { return Ok(Some(Value::Null)) };
    if t == crate::funcs::ERROR {
        return Ok(None);
    }
    let Some(kind) = ty.map(|ty| (ty, crate::eval::cast_kind(ty))) else { return Ok(Some(Value::Text(t))) };
    let large = || Err(format!("{} DEFAULT value is out of range in 'json_value'", ty.unwrap_or("char").split(['(', ' ']).next().unwrap_or("").to_uppercase()));
    Ok(Some(match kind {
        (_, Some(Kind::Json)) => Value::Json(normalize(&t).map_err(|e| format!("Invalid JSON text in argument 1 to function json_value: {}", e.strip_prefix("Invalid JSON text: ").unwrap_or(&e)))?),
        (_, Some(k @ Kind::Int { .. })) => match parse_number(&t) {
            Some(n) if !matches!(n, Value::Dec(_, 1..) | Value::Float(_) | Value::Text(_)) => match n.coerce(&k) {
                Ok(v) => v,
                Err(_) => return large(),
            },
            _ => return Err(format!("Truncated incorrect INTEGER {} value: '{}'", ty.unwrap_or("").to_uppercase(), t)),
        },
        (_, Some(k @ (Kind::Dec { .. } | Kind::Float { .. }))) => match parse_number(&t) {
            Some(n) if !matches!(n, Value::Text(_)) => match n.coerce(&k) {
                Ok(v) => v,
                Err(_) => return large(),
            },
            _ => return Err(format!("Truncated incorrect {} value: '{}'", if matches!(k, Kind::Dec { .. }) { "DECIMAL" } else { "DOUBLE" }, t)),
        },
        (_, Some(k @ (Kind::Date | Kind::DateTime { .. } | Kind::Time { .. }))) => Value::Text(t.clone()).coerce(&k).map_err(|_| format!("Incorrect {} value: '{}'", if matches!(k, Kind::Time { .. }) { "time" } else { "datetime" }, t))?,
        (ty, k) => {
            let most: Option<usize> = ty.split_once('(').and_then(|(_, n)| n.split(')').next()?.trim().parse().ok());
            if most.is_some_and(|n| t.chars().count() > n) {
                return large();
            }
            match k {
                Some(k) => Value::Text(t).coerce(&k)?,
                None => crate::eval::cast(Value::Text(t), ty)?,
            }
        }
    }))
}

/// The bytes MySQL's binary JSON takes for a value, without its type, and
/// whether it needs offsets of four bytes (its container does too then).
fn stored(j: &J) -> (usize, bool) {
    // A string's length, seven bits to a byte.
    let counted = |n: usize| (1..).find(|i| n >> (7 * i) == 0).unwrap_or(1) + n;
    let (names, parts): (Vec<&str>, Vec<&J>) = match j {
        J::Null | J::Bool(_) => return (1, false),
        J::Str(s) => return (counted(s.len()), false),
        J::Num(n) => {
            return (
                match n.parse::<i64>() {
                    Ok(n) if i16::try_from(n).is_ok() => 2,
                    Ok(n) if i32::try_from(n).is_ok() => 4,
                    _ => 8,
                },
                false,
            )
        }
        J::Arr(v) => (Vec::new(), v.iter().collect()),
        J::Obj(m) => m.iter().map(|(k, v)| (k.as_str(), v)).unzip(),
    };
    let each: Vec<(usize, bool, bool)> = parts
        .iter()
        .map(|p| {
            let (n, large) = stored(p);
            // (Small values stand in place of their offset.)
            (n, large, matches!(p, J::Null | J::Bool(_)) || matches!(p, J::Num(n) if n.parse::<i64>().is_ok()))
        })
        .collect();
    let size = |wide: usize| {
        let values: usize = each.iter().map(|(n, _, fits)| 1 + wide + if *fits && *n <= wide || *fits && *n == 1 { 0 } else { *n }).sum();
        2 * wide + names.iter().map(|k| wide + 2 + k.len()).sum::<usize>() + values
    };
    let small = size(2);
    if small <= 65_535 && !each.iter().any(|e| e.1) { (small, false) } else { (size(4), true) }
}

/// One of the functions here; None for any other name.
pub fn func(f: &str, a: &[Value]) -> Option<Result<Value, String>> {
    let (least, most, step) = arity(f)?;
    if a.len() < least || a.len() > most || !(a.len() - least).is_multiple_of(step) {
        return Some(Err(format!("Incorrect parameter count in the call to native function '{}'", f.to_uppercase())));
    }
    Some(run(f, a))
}

fn run(f: &str, a: &[Value]) -> Result<Value, String> {
    let flag = |b: bool| Ok(Value::Int(i64::from(b)));
    // `return NULL` for a missing document or path.
    macro_rules! need {
        ($e:expr) => {
            match $e {
                Some(x) => x,
                None => return Ok(Value::Null),
            }
        };
    }
    match f {
        AS_JSON => Ok(match &a[0] {
            Value::Text(t) => Value::Json(t.clone()),
            v => v.clone(),
        }),
        JSON_BOOL => Ok(match &a[0] {
            Value::Int(i) => Value::Json(if *i != 0 { "true" } else { "false" }.into()),
            v => v.clone(),
        }),
        // (With six digits, but for a date alone.)
        JSON_DATE => Ok(match a[0].to_text() {
            Some(t) if t.contains(':') => {
                let (s, d) = t.split_once('.').unwrap_or((&t, ""));
                Value::Json(format!("\"{}.{:0<6}\"", s, d))
            }
            Some(t) => Value::Json(format!("\"{}\"", t)),
            None => Value::Null,
        }),
        JSON_TEXT => Ok(match &a[0] {
            v @ (Value::Null | Value::Bytes(_)) => v.clone(),
            v => Value::Text(v.to_text().unwrap_or_default()),
        }),
        "json_extract" => {
            let d = need!(doc(a, 0, f)?);
            let mut paths = Vec::new();
            for p in &a[1..] {
                paths.push(need!(path(p, false)?));
            }
            extract(&d, &paths)
        }
        "json_value" => {
            let ty = a.get(2).and_then(|v| v.to_text());
            let on_error = otherwise(a.get(3), ty.as_deref())?;
            let on_empty = otherwise(a.get(4), ty.as_deref())?;
            // What makes no value: the error, NULL, or a value in its place.
            macro_rules! failed {
                ($e:expr) => {{
                    let e = $e;
                    return on_error.map_or(Err(e), Ok);
                }};
            }
            let d = need!(match doc(a, 0, f) {
                Err(e) if !matches!(a[0], Value::Text(_)) => return Err(e),
                Err(e) => failed!(e),
                Ok(d) => d,
            });
            let p = need!(path(&a[1], false)?);
            let root;
            let t = if path(&a[1], true).is_ok() {
                seek_text(&d, &p).map(str::to_string)
            } else {
                root = parse(&d);
                match seek(&root, &p, true)[..] {
                    [] => None,
                    [one] => {
                        let mut t = String::new();
                        write(one, &mut t);
                        Some(t)
                    }
                    _ => failed!("More than one value was found by 'json_value' on the specified path.".to_string()),
                }
            };
            let Some(t) = t else { return on_empty.map_or_else(|| Err("No value was found by 'json_value' on the specified path.".into()), Ok) };
            if t == "null" {
                return Ok(Value::Null);
            }
            let number = strict_number(&t);
            let t = unquoted(&t);
            // (Without a type, a VARCHAR(512).)
            let most = match &ty {
                None => Some(512),
                Some(ty) if ty.starts_with("char") => ty.split_once('(').and_then(|(_, n)| n.split(')').next()?.trim().parse().ok()),
                Some(_) => None,
            };
            let got = match ty.as_deref().map(|ty| (ty, crate::eval::cast_kind(ty))) {
                _ if most.is_some_and(|n: usize| t.len() > n && t.chars().count() > n) => None,
                None => Some(Value::Text(t)),
                Some((ty, None)) => Some(crate::eval::cast(Value::Text(t), ty)?),
                Some((_, Some(k @ (crate::value::Kind::Int { .. } | crate::value::Kind::Dec { .. } | crate::value::Kind::Float { .. })))) => number.and_then(|n| n.coerce(&k).ok()),
                Some((_, Some(k))) => Value::Text(t).coerce(&k).ok(),
            };
            match got {
                None => failed!(format!("{} value is out of range in 'json_value'", ty.as_deref().unwrap_or("char").split(['(', ' ']).next().unwrap_or("").to_uppercase())),
                Some(got) => Ok(got),
            }
        }
        "json_unquote" => match &a[0] {
            Value::Null => Ok(Value::Null),
            Value::Json(t) => Ok(Value::Text(unquoted(t))),
            Value::Text(t) if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') => Ok(Value::Text(unquoted(&need!(doc(a, 0, f)?)))),
            Value::Text(t) => Ok(Value::Text(t.clone())),
            _ => Err(format!("Incorrect type for argument 1 in function {}.", f)),
        },
        "json_quote" => match &a[0] {
            Value::Null => Ok(Value::Null),
            Value::Text(t) => {
                let n = crate::packet::quoted(t);
                if n > crate::packet::MAX {
                    return Err(crate::packet::TOO_BIG.into());
                }
                let mut s = String::with_capacity(n);
                escaped(t, &mut s);
                Ok(Value::Text(s))
            }
            _ => Err(format!("Incorrect type for argument 1 in function {}.", f)),
        },
        "json_valid" => Ok(match &a[0] {
            Value::Null => Value::Null,
            Value::Json(_) => Value::Int(1),
            Value::Text(t) => Value::Int(i64::from(normalize(t).is_ok())),
            _ => Value::Int(0),
        }),
        "json_storage_free" => Ok(Value::Int(need!(doc(a, 0, f)?.map(|_| 0)))),
        "json_storage_size" => {
            let j = parse(&need!(doc(a, 0, f)?));
            // (Its type, and the value. No number here is a decimal.)
            Ok(Value::Int(1 + stored(&j).0 as i64))
        }
        "json_type" => {
            let d = need!(doc(a, 0, f)?);
            Ok(Value::Text(
                match d.as_bytes()[0] {
                    b'{' => "OBJECT",
                    b'[' => "ARRAY",
                    b'"' => "STRING",
                    b't' | b'f' => "BOOLEAN",
                    b'n' => "NULL",
                    // (MySQL's name for a whole number of a text above 2^32.)
                    _ if d.parse::<i64>().is_ok_and(|n| n <= i64::from(u32::MAX)) => "INTEGER",
                    _ if d.parse::<u64>().is_ok() => "UNSIGNED INTEGER",
                    _ => "DOUBLE",
                }
                .into(),
            ))
        }
        "json_depth" => Ok(Value::Int(depth(&need!(doc(a, 0, f)?)) as i64)),
        "json_pretty" => {
            let mut s = String::new();
            let root = parse(&need!(doc(a, 0, f)?));
            if size(&root, Some(0)) > crate::packet::MAX {
                return Err(crate::packet::TOO_BIG.into());
            }
            pretty(&root, 0, &mut s);
            Ok(Value::Text(s))
        }
        "json_length" | "json_keys" => {
            let mut d = need!(doc(a, 0, f)?);
            if let Some(p) = a.get(1) {
                let p = need!(path(p, f == "json_keys")?);
                d = if f == "json_keys" {
                    let root = parse(&d);
                    let mut s = String::new();
                    write(need!(seek(&root, &p, false).first()), &mut s);
                    s
                } else {
                    match extract(&d, &[p])? {
                        Value::Json(t) => t,
                        _ => return Ok(Value::Null),
                    }
                };
            }
            match (parse(&d), f) {
                (J::Obj(m), "json_keys") => made(&J::Arr(m.into_iter().map(|(k, _)| J::Str(k)).collect())),
                (_, "json_keys") => Ok(Value::Null),
                (J::Obj(m), _) => Ok(Value::Int(m.len() as i64)),
                (J::Arr(v), _) => Ok(Value::Int(v.len() as i64)),
                _ => Ok(Value::Int(1)),
            }
        }
        "json_contains" => {
            let (mut t, c) = (need!(doc(a, 0, f)?), need!(doc(a, 1, f)?));
            if let Some(p) = a.get(2) {
                t = need!(seek_text(&t, &need!(path(p, true)?))).to_string();
            }
            flag(contains(&parse(&t), &parse(&c)))
        }
        "json_contains_path" => {
            let d = parse(&need!(doc(a, 0, f)?));
            let one = need!(one_or_all(&a[1], f)?);
            let mut found = !one;
            for p in &a[2..] {
                let hit = !seek(&d, &need!(path(p, false)?), true).is_empty();
                found = if one { found || hit } else { found && hit };
            }
            flag(found)
        }
        "json_overlaps" | MEMBER_OF => {
            if f == MEMBER_OF && a[0].is_null() {
                return Ok(Value::Null);
            }
            let y = parse(&need!(doc(a, 1, f)?));
            let same = |x: &J, y: &J| cmp(x, y) == Ordering::Equal;
            if f == MEMBER_OF {
                let x = to_j(&a[0])?;
                return flag(if let J::Arr(y) = &y { y.iter().any(|y| same(&x, y)) } else { same(&x, &y) });
            }
            let x = parse(&need!(doc(a, 0, f)?));
            flag(match (&x, &y) {
                (J::Obj(x), J::Obj(y)) => x.iter().any(|(k, v)| find(y, k).is_ok_and(|i| same(v, &y[i].1))),
                (J::Arr(x), J::Arr(y)) => x.iter().any(|x| y.iter().any(|y| same(x, y))),
                (J::Arr(l), one) | (one, J::Arr(l)) => l.iter().any(|x| same(x, one)),
                (x, y) => same(x, y),
            })
        }
        "json_array" => made(&J::Arr(a.iter().map(to_j).collect::<Result<_, _>>()?)),
        "json_object" => {
            let mut m = Vec::new();
            for kv in a.chunks(2) {
                put(&mut m, member_name(&kv[0])?, to_j(&kv[1])?);
            }
            made(&J::Obj(m))
        }
        "json_merge" | "json_merge_preserve" => {
            let mut out: Option<J> = None;
            for i in 0..a.len() {
                let j = parse(&need!(doc(a, i, f)?));
                out = Some(match out {
                    Some(o) => preserve(o, j),
                    None => j,
                });
            }
            made(&out.unwrap_or(J::Null))
        }
        "json_merge_patch" => {
            // (None: NULL, until something that is no object replaces it.)
            let mut out: Option<J> = None;
            for i in 0..a.len() {
                out = match (out, doc(a, i, f)?.map(|t| parse(&t))) {
                    (_, None) => None,
                    (None, Some(j)) if i > 0 && matches!(j, J::Obj(_)) => None,
                    (None, Some(j)) => Some(j),
                    (Some(o), Some(j)) => Some(patch(o, j)),
                };
            }
            made(&need!(out))
        }
        "json_search" => {
            let d = parse(&need!(doc(a, 0, f)?));
            let one = need!(one_or_all(&a[1], f)?);
            let mut pat = need!(a[2].to_text());
            if let Some(esc) = a.get(3).and_then(|v| v.to_text()) {
                let mut c = esc.chars();
                match (c.next(), c.next()) {
                    (None | Some('\\'), None) => {}
                    (Some(e), None) => {
                        let mut out = String::new();
                        let mut it = pat.chars();
                        while let Some(c) = it.next() {
                            match c {
                                c if c == e => out.extend(it.next().into_iter().flat_map(|n| ['\\', n])),
                                '\\' => out.push_str("\\\\"),
                                c => out.push(c),
                            }
                        }
                        pat = out;
                    }
                    _ => return Err("Incorrect arguments to ESCAPE".into()),
                }
            }
            let mut s = Search { pat: &pat, one, out: Vec::new() };
            // Path by path, each place once.
            let mut roots = Vec::new();
            for p in a.iter().skip(4) {
                let p = need!(path(p, false)?);
                let named = written(&p);
                roots.extend(seek(&d, &p, false).into_iter().map(|j| (j as *const J, named.clone())));
            }
            if a.len() > 4 {
                let wanted: HashSet<*const J> = roots.iter().map(|r| r.0).collect();
                let mut at = HashMap::new();
                places(&d, &mut "$".to_string(), &mut |j, path| {
                    if wanted.contains(&(j as *const J)) {
                        at.insert(j as *const J, (j, path.to_string()));
                    }
                });
                for (r, named) in roots {
                    if let Some((j, path)) = at.get(&r) {
                        s.go(j, &mut named.unwrap_or_else(|| path.clone()));
                    }
                }
                let mut seen = HashSet::new();
                s.out.retain(|p| seen.insert(p.clone()));
            } else {
                s.go(&d, &mut "$".to_string());
            }
            let mut out: Vec<J> = s.out.into_iter().map(J::Str).collect();
            match out.len() {
                0 => Ok(Value::Null),
                1 => made(&out.remove(0)),
                _ => made(&J::Arr(out)),
            }
        }
        "json_remove" => {
            let mut d = parse(&need!(doc(a, 0, f)?));
            for p in &a[1..] {
                let mut p = need!(path(p, true)?);
                if p.is_empty() {
                    return Err("The path expression '$' is not allowed in this context.".into());
                }
                while let Some(last) = p.pop() {
                    match (place(&mut d, &p), &last) {
                        (Some(J::Obj(m)), Leg::Name(k)) => {
                            if let Ok(i) = find(m, k) {
                                m.remove(i);
                            }
                        }
                        (Some(J::Arr(v)), Leg::Cell(c)) => {
                            if let Some(i) = c.of(v.len()).filter(|&i| i < v.len()) {
                                v.remove(i);
                            }
                        }
                        // `$.a[0]` of what is no array is `$.a`.
                        (Some(_), Leg::Cell(c)) if c.is_self() => continue,
                        _ => {}
                    }
                    break;
                }
            }
            made(&d)
        }
        // json_set, json_insert, json_replace, json_array_append, json_array_insert
        _ => {
            let mut d = parse(&need!(doc(a, 0, f)?));
            for pv in a[1..].chunks(2) {
                let p = need!(path(&pv[0], true)?);
                let v = to_j(&pv[1])?;
                match f {
                    "json_array_append" => match place(&mut d, &p) {
                        Some(J::Arr(l)) => l.push(v),
                        Some(j) => *j = J::Arr(vec![std::mem::replace(j, J::Null), v]),
                        None => {}
                    },
                    "json_array_insert" => {
                        let Some((Leg::Cell(c), up)) = p.split_last() else { return Err("A path expression is not a path to a cell in an array.".into()) };
                        // (Here $[0] of an object is not the object itself.)
                        if seek(&d, up, false).is_empty() {
                            continue;
                        }
                        if let Some(J::Arr(l)) = place(&mut d, up) {
                            let i = c.of(l.len()).unwrap_or(0).min(l.len());
                            l.insert(i, v);
                        }
                    }
                    _ => {
                        if let Some(j) = place(&mut d, &p) {
                            if f != "json_insert" {
                                *j = v;
                            }
                        } else if f != "json_replace" {
                            let Some((last, up)) = p.split_last() else { continue };
                            match (place(&mut d, up), last) {
                                (Some(J::Obj(m)), Leg::Name(k)) => put(m, k.clone(), v),
                                (Some(J::Arr(l)), Leg::Cell(c)) => {
                                    let i = c.of(l.len()).map_or(0, |_| l.len());
                                    l.insert(i, v);
                                }
                                (Some(j), Leg::Cell(c)) => {
                                    let me = std::mem::replace(j, J::Null);
                                    *j = J::Arr(if c.from_end { vec![v, me] } else { vec![me, v] });
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            made(&d)
        }
    }
}

/// The name of an object's member.
pub fn member_name(v: &Value) -> Result<String, String> {
    v.to_text().ok_or_else(|| "JSON documents may not contain NULL member names.".into())
}

/// JSON_ARRAYAGG's or JSON_OBJECTAGG's result from its parts' JSON texts.
pub fn gathered(parts: Vec<(Option<String>, String)>, ctx: &crate::eval::Ctx) -> Value {
    if parts.is_empty() {
        return Value::Null;
    }
    if parts[0].0.is_none() {
        if parts.iter().map(|p| p.1.len() + 2).sum::<usize>() > crate::packet::MAX {
            return crate::packet::overflow(ctx, "json_arrayagg");
        }
        return Value::Json(format!("[{}]", parts.into_iter().map(|(_, v)| v).collect::<Vec<_>>().join(", ")));
    }
    // (Of a repeated name the last is kept.)
    let m: std::collections::BTreeMap<(usize, String), String> = parts.into_iter().map(|(k, v)| (k.unwrap_or_default(), v)).map(|(k, v)| ((k.len(), k), v)).collect();
    if m.iter().map(|((_, k), v)| crate::packet::quoted(k) + 4 + v.len()).sum::<usize>() > crate::packet::MAX {
        return crate::packet::overflow(ctx, "json_objectagg");
    }
    let mut s = String::from("{");
    for (i, ((_, k), v)) in m.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        escaped(k, &mut s);
        s.push_str(": ");
        s.push_str(v);
    }
    s.push('}');
    Value::Json(s)
}

/// Can a value with this text be put inside another?
pub fn fits_inside(t: &str) -> Result<(), String> {
    if depth(t) > MAX_DEPTH { Err(TOO_DEEP.into()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn search_writes_last_as_it_was_given() {
        let d = crate::testkit::Db::new();
        for (args, want) in [
            ("'all','x',NULL,'$[last]'", r#"["$[last][0]", "$[last][1][0]"]"#),
            ("'all','x',NULL,'$[last-1]','$[0]'", r#"["$[last-1][0]", "$[0][0]"]"#),
            ("'one','x',NULL,'$[last-1]'", r#""$[last-1][0]""#),
            ("'all','x',NULL,'$[*][last]'", r#"["$[0][0]", "$[1][1][0]"]"#),
            ("'all','x',NULL,'$[last-5]','$[1 to 1]'", r#"["$[1][0]", "$[1][1][0]"]"#),
        ] {
            assert_eq!(d.q(&format!("SELECT JSON_SEARCH('[[\"x\"],[\"x\",[\"x\"]]]',{})", args)), want, "{}", args);
        }
    }
}
