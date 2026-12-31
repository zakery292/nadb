//! Limit a function's result before reserving space for it. The limit is
//! in bytes, including separators, escapes and multi-byte characters.
use crate::eval::Ctx;
use crate::value::Value;

pub const MAX: usize = 64 << 20;

pub fn overflow(ctx: &Ctx, name: &str) -> Value {
    ctx.more.warn(1301, format!("Result of {}() was larger than max_allowed_packet ({MAX}) - truncated", name));
    Value::Null
}

pub fn len(v: &Value) -> usize {
    match v {
        Value::Bytes(b) => b.len(),
        Value::Text(t) | Value::Json(t) => t.len(),
        _ => v.to_text().map_or(0, |s| s.len()),
    }
}

pub fn joined<'a>(parts: impl Iterator<Item = &'a Value>, sep: usize, binary: bool) -> usize {
    parts.enumerate().fold(0usize, |n, (i, v)| n.saturating_add(if i == 0 { 0 } else { sep }).saturating_add(match v {
        Value::Text(t) if binary => t.chars().count(),
        _ => len(v),
    }))
}

pub fn quoted(t: &str) -> usize {
    t.bytes().fold(2, |n, c| n + match c {
        8 | 9 | 10 | 12 | 13 | b'"' | b'\\' => 2,
        0..=31 => 6,
        _ => 1,
    })
}

/// Size of REPLACE without constructing the output. Count only
/// non-overlapping matches, as str::replace does.
pub fn replace(s: &str, from: &str, to: &str, binary: bool) -> usize {
    let size = |t: &str| if binary { t.chars().count() } else { t.len() };
    let n = size(s);
    if from.is_empty() {
        return n;
    }
    let (a, b) = (size(from), size(to));
    if b <= a && n <= MAX {
        return n;
    }
    let count = s.matches(from).count();
    (n - count * a).saturating_add(count.saturating_mul(b))
}

/// Charge a row as it is made. Waiting for the complete row before
/// checking would let many individually legal values exhaust memory.
pub fn row(values: impl Iterator<Item = Result<Value, String>>) -> Result<Vec<Value>, String> {
    row_with_limit(values, MAX)
}

fn row_with_limit(values: impl Iterator<Item = Result<Value, String>>, limit: usize) -> Result<Vec<Value>, String> {
    let mut remaining = limit;
    let mut out = Vec::with_capacity(values.size_hint().0);
    for v in values {
        let v = v?;
        let bytes = match &v {
            Value::Text(t) | Value::Json(t) => t.len(),
            Value::Bytes(b) => b.len(),
            _ => 0,
        };
        remaining = remaining.checked_sub(bytes).ok_or_else(|| "A result row exceeds max_allowed_packet".to_string())?;
        out.push(v);
    }
    Ok(out)
}

pub fn base64(n: usize) -> usize {
    let symbols = n.div_ceil(3).saturating_mul(4);
    symbols.saturating_add(symbols.saturating_sub(1) / 76)
}

/// The binary-string adapter represents one byte by one Unicode scalar.
/// Count those characters, not the temporary representation's UTF-8 bytes.
pub fn text_size(t: &str, binary: bool) -> usize {
    if binary { t.chars().count() } else { t.len() }
}

/// The prefix of at most n characters and the rest, on a character boundary.
pub fn split(t: &str, n: usize) -> (&str, &str) {
    t.split_at(t.char_indices().nth(n).map_or(t.len(), |p| p.0))
}

// Only internal to functions with a fallible writer (JSON and regexp).
pub const TOO_BIG: &str = "function result exceeds max_allowed_packet";

pub fn checked(name: &str, r: Result<Value, String>, ctx: &Ctx) -> Result<Value, String> {
    match r {
        Ok(v @ (Value::Text(_) | Value::Json(_) | Value::Bytes(_))) if len(&v) > MAX => Ok(overflow(ctx, name)),
        Err(e) if e == TOO_BIG => Ok(overflow(ctx, name)),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_the_row_before_building_the_remaining_columns() {
        let mut made = 0;
        let values = (0..50).map(|_| {
            made += 1;
            Ok(Value::Bytes(vec![0; 60]))
        });
        assert!(row_with_limit(values, 64).is_err());
        assert_eq!(made, 2);
    }

    #[test]
    fn byte_counts_before_expansion() {
        let s = "a".repeat(4096);
        let to = "b".repeat(MAX / 4096);
        assert_eq!(replace(&s, "a", &to, false), MAX);
        assert_eq!(replace(&(s + "c"), "a", &to, false), MAX + 1);
        assert_eq!(replace("abcabc", "abc", "éé", true), 6);
        assert_eq!(replace("abcabc", "abc", "éé", false), 8);
        assert_eq!(base64(57), 76);
        assert_eq!(base64(58), 81);
        assert_eq!(quoted("a\n\"\0"), 13);
    }
}
