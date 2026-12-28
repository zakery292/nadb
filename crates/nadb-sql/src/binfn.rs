//! Binary strings (BINARY, VARBINARY, BLOB, 0x...): compared and cut byte by
//! byte. They need not be UTF-8: read as text, 0xFF and 0xFE were the same
//! value, so `b = x'fe'` also found, updated and joined the rows with x'ff'.

use crate::ast::{Expr, Lit};
use crate::eval::crc32;
use crate::value::{TextMode, Value};
use std::borrow::Cow;
use std::cmp::Ordering;

/// The bytes a value is: a binary string's own, or those of its text.
pub fn raw(v: &Value) -> Option<Cow<'_, [u8]>> {
    match v {
        Value::Null => None,
        Value::Bytes(b) => Some(b.into()),
        Value::Text(t) | Value::Json(t) => Some(t.as_bytes().into()),
        v => v.to_text().map(|t| t.into_bytes().into()),
    }
}

/// The order of two strings of which one is binary; None if neither is, or
/// if a column's collation decides (a literal against a text column).
pub fn compare(a: &Value, b: &Value, mode: Option<TextMode>) -> Option<Ordering> {
    let both = match (a, b) {
        (Value::Bytes(_), Value::Bytes(_)) => true,
        (Value::Bytes(x), Value::Text(_)) | (Value::Text(_), Value::Bytes(x)) => {
            if matches!(mode, Some(TextMode::Folded { .. })) && std::str::from_utf8(x).is_ok() {
                return None;
            }
            false
        }
        _ => return None,
    };
    let (x, y) = (raw(a)?, raw(b)?);
    let end = |s: &[u8]| match mode {
        Some(TextMode::Exact { pad: true }) if !both => s.iter().rposition(|&c| c != b' ').map_or(0, |i| i + 1),
        _ => s.len(),
    };
    Some(x[..end(&x)].cmp(&y[..end(&y)]))
}

/// Is it 0x41 or x'41'?
pub fn is_hex(e: &Expr) -> bool {
    matches!(e, Expr::Lit(Lit::Num(n)) if n.starts_with("0x") || n.starts_with("0X"))
}

/// 0x41 and x'41' are numbers where a number is needed.
pub fn as_number(e: &Expr, v: &mut Value) {
    if let (true, Value::Bytes(b)) = (is_hex(e), &*v) {
        // (Of more than eight bytes the last ones, as MySQL.)
        let last = &b[b.len().saturating_sub(8)..];
        *v = Value::UInt(last.iter().fold(0, |n, &x| n << 8 | u64::from(x)));
    }
}

/// Binary strings one after the other, or texts.
pub fn joined<'a>(vals: impl Iterator<Item = &'a Value> + Clone, sep: &str) -> Value {
    if vals.clone().any(|v| matches!(v, Value::Bytes(_))) {
        Value::Bytes(vals.map(|v| raw(v).unwrap_or_default()).collect::<Vec<_>>().join(sep.as_bytes()))
    } else {
        Value::Text(vals.map(|v| v.to_text().unwrap_or_default()).collect::<Vec<_>>().join(sep))
    }
}

/// Functions that give a string made of their arguments.
const TEXT: &[&str] = &["concat", "concat_ws", "substring", "substr", "mid", "left", "right", "lpad", "rpad", "repeat", "replace", "reverse", "ltrim", "rtrim", "trim", "insert", "substring_index"];

/// What a function gives when one of its strings is binary; None if it does
/// not care. `text` calls it with texts.
pub fn func(name: &str, a: &[Value], text: &mut dyn FnMut(Vec<Value>) -> Result<Value, String>) -> Option<Result<Value, String>> {
    if !a.iter().any(|v| matches!(v, Value::Bytes(_))) {
        return None;
    }
    let of = |i: usize| a.get(i).and_then(raw);
    Some(Ok(match name {
        // Every byte a character of its own (U+0000 to U+00FF), and back.
        n if TEXT.contains(&n) => {
            let wide = |b: &[u8]| Value::Text(b.iter().map(|&x| x as char).collect());
            let args = a.iter().map(|v| match v {
                Value::Bytes(_) | Value::Text(_) | Value::Json(_) => wide(&raw(v).unwrap()),
                v => v.clone(),
            });
            return Some(text(args.collect()).map(|v| match v {
                Value::Text(t) => Value::Bytes(t.chars().map(|c| c as u8).collect()),
                v => v,
            }));
        }
        "lower" | "lcase" | "upper" | "ucase" => a[0].clone(),
        "char_length" | "character_length" => Value::Int(a[0].len_bytes()),
        "ascii" | "ord" => Value::Int(of(0)?.first().map_or(0, |&b| i64::from(b))),
        "crc32" => Value::UInt(u64::from(crc32(&of(0)?))),
        "strcmp" if a.len() == 2 => match (of(0), of(1)) {
            (Some(x), Some(y)) => Value::Int(x.cmp(&y) as i64),
            _ => Value::Null,
        },
        "locate" | "position" | "instr" if a.len() >= 2 => {
            let (sub, s) = if name == "instr" { (of(1), of(0)) } else { (of(0), of(1)) };
            let from = match a.get(2) {
                Some(Value::Null) => return Some(Ok(Value::Null)),
                Some(v) => crate::eval::as_float(v)?.round() as i64,
                None => 1,
            };
            let (Some(sub), Some(s)) = (sub, s) else { return Some(Ok(Value::Null)) };
            let at = from.saturating_sub(1) as usize;
            Value::Int(match () {
                _ if from < 1 || at > s.len() => 0,
                _ if sub.is_empty() => from,
                _ => s[at..].windows(sub.len()).position(|w| w == &*sub).map_or(0, |i| from + i as i64),
            })
        }
        "find_in_set" if a.len() == 2 => match (of(0), of(1)) {
            (Some(x), Some(list)) if !x.contains(&b',') && !list.is_empty() => Value::Int(list.split(|&c| c == b',').position(|e| e == &*x).map_or(0, |p| p as i64 + 1)),
            (Some(_), Some(_)) => Value::Int(0),
            _ => Value::Null,
        },
        _ => return None,
    }))
}

impl Value {
    fn len_bytes(&self) -> i64 {
        raw(self).map_or(0, |b| b.len() as i64)
    }
}
