//! INSERT IGNORE, UPDATE IGNORE and DELETE IGNORE: a value that a column
//! cannot hold is brought to the nearest one it can, a row that may not be
//! written stays out, each with MySQL's warning.

use crate::catalog::{ColDef, Reader};
use crate::dates::Lost;
use crate::eval::Ctx;
use crate::exec::{Batch, Session};
use crate::value::{parse_number, printable, year_of, Kind, Value};

/// Is this an error IGNORE makes a warning of: the row is left as it was?
pub(crate) fn skippable(e: &str) -> bool {
    crate::checks::is_violation(e) || e.starts_with("Duplicate entry '") || e.starts_with("Cannot add or update a child row: ") || e.starts_with("Cannot delete or update a parent row: ")
}

/// The writes of one row. With IGNORE they come to nothing (None) if it
/// may not be written; without it, that is the statement's error.
pub(crate) fn attempt<T>(ignore: bool, rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx, body: impl FnOnce(&dyn Reader, &mut Batch, &mut Ctx) -> Result<T, String>) -> Result<Option<T>, String> {
    if !ignore {
        return body(rd, batch, ctx).map(Some);
    }
    let mut own = Batch::default();
    let r = body(&crate::zone::Over { rd, batch }, &mut own, ctx);
    match r {
        Ok(v) => {
            batch.changes.extend(own.changes);
            Ok(Some(v))
        }
        Err(e) if skippable(&e) => {
            ctx.more.warn(0, e);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// The type's value for a NOT NULL column that is given none.
pub(crate) fn implicit(c: &ColDef) -> Result<Value, String> {
    match &c.kind {
        Kind::Date => Ok(Value::Text(crate::dates::zero_date(None))),
        Kind::DateTime { fsp } => Ok(Value::Text(crate::dates::zero_date(Some(*fsp)))),
        Kind::Time { fsp } => Ok(Value::Text(crate::dates::nearest_time(&Value::Int(0), *fsp).0)),
        k => crate::alter::implicit_default(k).unwrap_or(Value::Null).coerce(k),
    }
}

/// Where a value is written.
#[derive(Clone, Copy)]
pub(crate) struct At {
    /// The row of the statement, from 1.
    pub row: usize,
    pub ignore: bool,
    /// An INSERT, which tells once for each column that it was given NULL.
    pub insert: bool,
    /// An INSERT of one row of VALUES: without STRICT its NULL for a NOT
    /// NULL column is still 1048, where more rows take the implicit value.
    pub single: bool,
    /// A BEFORE trigger is still to see it: NULL stays NULL. Asked again
    /// afterwards, unless a trigger set the column: a NULL of its own is an
    /// error, with IGNORE too. (MySQL then ends the statement at that row
    /// with a warning, without the rows behind it.)
    pub mend: bool,
}

/// `v` as column `c` holds it: as IGNORE has it, or without STRICT (a
/// dump sets SQL_MODE='NO_AUTO_VALUE_ON_ZERO'), or strictly.
pub(crate) fn written(v: Value, c: &ColDef, at: At, ctx: &mut Ctx, s: &Session) -> Result<Value, String> {
    if at.mend && v.is_null() {
        return Ok(v);
    }
    if !at.ignore && !s.lax {
        return strict(v, c, at.row, ctx, s);
    }
    if !at.ignore && at.single && v.is_null() && !c.nullable && !c.auto_increment {
        return Err(format!("Column '{}' cannot be null", c.name));
    }
    adjusted(v, c, at, ctx, s)
}

/// A DOUBLE for a CHAR or BINARY too short for all its digits: those that fit. A
/// fraction for an ENUM or SET: the whole number in it, 1.9 is the first member.
fn narrowed(v: &Value, kind: &Kind) -> Option<Value> {
    if let (Value::Float(_) | Value::Dec(..) | Value::Big(_), Kind::Text { members: Some(_), .. }) = (v, kind) {
        return v.as_f64().filter(|f| f.fract() != 0.0).map(|f| Value::Int(f.trunc() as i64));
    }
    let (Value::Float(f), Kind::Text { max_chars: Some(n), members: None, .. }) = (v, kind) else {
        let (Value::Float(f), Kind::Bytes { max: Some(n), .. }) = (v, kind) else { return None };
        return crate::recast::narrow_text(*f, *n as usize).map(Value::Text);
    };
    crate::recast::narrow_text(*f, *n as usize).map(Value::Text)
}

/// A value of a FLOAT(7,3) with three digits behind the point; an error if it has
/// more than four before it.
pub(crate) fn fitted(v: Value, c: &ColDef) -> Result<Value, String> {
    match (&v, &c.kind) {
        (Value::Float(f), Kind::Float { single, .. }) if c.shown.digits.is_some() => match c.shown.fit(*f, *single) {
            (_, true) => Err(format!("{:e} is out of range for {}", f, c.kind.describe())),
            (f, false) => Ok(Value::Float(f)),
        },
        _ => Ok(v),
    }
}

/// `v` as column `c` holds it, in a statement without IGNORE.
pub(crate) fn strict(v: Value, c: &ColDef, row: usize, ctx: &mut Ctx, s: &Session) -> Result<Value, String> {
    let cut = matches!(&v, Value::Text(t) if matches!(c.kind, Kind::Text { fixed: false, .. }) && crate::value::spaces_from(t, &c.kind).is_some());
    let given = if c.stamp && crate::zone::named() { v.clone() } else { Value::Null };
    // (A text cut to fit, which MySQL notes even strictly: a time dropped
    // from a DATE, 1292, and a DECIMAL rounded, 1265.)
    let part = match (&v, &c.kind) {
        (Value::Text(t), Kind::Date) if t.trim().len() > 10 => Some((1292, format!("Incorrect date value: '{}'", t))),
        (Value::Text(t), Kind::Dec { scale, .. }) if t.split_once('.').is_some_and(|(_, f)| f.trim().len() > *scale as usize) => Some((1265, "Data truncated".to_string())),
        (Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Float(_), Kind::Date) => crate::dates::dropped_time(&v).map(|t| (1292, format!("Incorrect date value: '{}'", t))),
        (Value::Float(f), Kind::Dec { scale, .. }) if (f * 10f64.powi(*scale as i32)).fract() != 0.0 => Some((1265, "Data truncated".to_string())),
        _ => None,
    }
    .filter(|_| matches!(nearest(v.clone(), c, s), Ok((_, Some(Told::Lost(Lost::Part))))));
    let v = narrowed(&v, &c.kind).unwrap_or(v);
    if unheld(&v, c) {
        return Err(format!("Incorrect datetime value: '{}' for column '{}' at row {}", v.to_text().unwrap_or_default(), c.name, row));
    }
    let out = || Err(format!("Out of range value for column '{}' at row {}", c.name, row));
    let no_number = match &v {
        Value::Text(t) if matches!(c.kind, Kind::Float { .. }) && endless(t) => return out(),
        // (A whole number too big is told of before what comes after it.)
        Value::Text(t) if matches!(c.kind, Kind::Int { .. } | Kind::Year) && refused_number(t, &c.kind).is_none() && too_big(t, c, s) => return out(),
        Value::Text(t) => refused_number(t, &c.kind),
        _ => None,
    };
    let v = match (v.into_column(&c.kind).and_then(|v| fitted(v, c)), no_number) {
        (_, Some(e)) if matches!(c.kind, Kind::Int { .. } | Kind::Year) => Err(e),
        (Err(e), Some(w)) if !e.contains(" is out of range for ") => Err(w),
        (v, _) => v,
    }
    .map_err(|e| crate::value::column_error(&c.name, e, row))?;
    if let Some((code, w)) = part {
        ctx.more.note(code, format!("{} for column '{}' at row {}", w, c.name, row));
    }
    // (In MySQL's words: "Incorrect date value: '0000-00-00' for column 'd'
    // at row 1".)
    crate::session::check_date(c, &v, s, false).map_err(|e| match e.strip_prefix(&format!("column {}: ", c.name)) {
        Some(w) => format!("{} for column '{}' at row {}", w, c.name, row),
        None => e,
    })?;
    let v = if c.stamp { crate::zone::exact(&given, v) } else { v };
    if cut {
        ctx.more.note(1265, format!("Data truncated for column '{}' at row {}", c.name, row));
    }
    Ok(v)
}

/// `v`, worked out for generated column `c` of row `row`: as a value given
/// to the column in the same statement (`w`), so out of range or too long
/// it is MySQL's error, or with IGNORE or without STRICT the nearest value
/// with MySQL's warning (P361, P362, P366).
pub(crate) fn generated(v: Value, c: &ColDef, row: usize, w: crate::eval::Writes, ctx: &mut Ctx) -> Result<Value, String> {
    let s = Session { lax: w.lax, modes: w.modes, ..Session::default() };
    let at = At { row, ignore: w.ignore, insert: w.insert, single: w.single, mend: false };
    written(v, c, at, ctx, &s).map_err(|e| match e.strip_prefix(&format!("column {}: ", c.name)) {
        Some(e) => crate::value::generated_error(&c.name, e.to_string()),
        None => e,
    })
}

/// `v` as column `c` holds it, in a statement with IGNORE.
pub(crate) fn adjusted(v: Value, c: &ColDef, at: At, ctx: &mut Ctx, s: &Session) -> Result<Value, String> {
    if v.is_null() {
        if c.nullable || c.auto_increment {
            return Ok(Value::Null);
        }
        if !at.insert || ctx.more.first_null(&c.name) {
            ctx.more.warn(1048, format!("Column '{}' cannot be null", c.name));
        }
        // (An ENUM's is its '', not its first member as when left out.)
        if matches!(&c.kind, Kind::Text { members: Some(m), .. } if !m.set) {
            return Ok(Value::Text(String::new()));
        }
        return implicit(c);
    }
    let (v, lost) = nearest(v, c, s)?;
    let of = |what: &str| format!("{} for column '{}' at row {}", what, c.name, at.row);
    let (lost, past) = match lost {
        Some(Told::AndRange(first)) => (Some(*first), true),
        lost => (lost, false),
    };
    match lost {
        None => {}
        Some(Told::Lost(Lost::Part)) => ctx.more.note(1265, of("Data truncated")),
        Some(Told::Lost(Lost::Text)) => ctx.more.warn(1265, of("Data truncated")),
        Some(Told::Lost(Lost::Range)) => ctx.more.warn(1264, of("Out of range value")),
        Some(Told::AndRange(_)) => unreachable!(),
        Some(Told::Words(1299, w)) => ctx.more.warn(1299, format!("{} in column '{}' at row {}", w, c.name, at.row)),
        Some(Told::Words(code, w)) => ctx.more.warn(code, of(&w)),
    }
    if past {
        ctx.more.warn(1264, of("Out of range value"));
    }
    Ok(v)
}

enum Told {
    Lost(Lost),
    /// What is told of the text, and then that its number does not fit.
    AndRange(Box<Told>),
    Words(u16, String),
}

/// What MySQL passes over around a number: a vertical tab too.
pub(crate) fn blank(c: char) -> bool {
    c.is_ascii_whitespace() || c == '\x0b'
}

/// The number a text begins with, and whether there is more after it.
pub(crate) fn leading_number(t: &str) -> (Option<&str>, bool) {
    let t = t.trim_matches(blank);
    let b = t.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut at = matches!(b.first(), Some(b'+' | b'-')) as usize;
    let mut n = digits(at);
    at += n;
    if b.get(at) == Some(&b'.') {
        let more = digits(at + 1);
        if n + more > 0 {
            at += 1 + more;
        }
        n += more;
    }
    if n == 0 {
        return (None, !t.is_empty());
    }
    if matches!(b.get(at), Some(b'e' | b'E')) {
        let sign = matches!(b.get(at + 1), Some(b'+' | b'-')) as usize;
        let more = digits(at + 1 + sign);
        if more > 0 {
            at += 1 + sign + more;
        }
    }
    (Some(&t[..at]), at < t.len())
}

/// Is it a number for a TIMESTAMP that gives a day or month of zero?
fn unheld(v: &Value, c: &ColDef) -> bool {
    c.stamp && !matches!(v, Value::Text(_) | Value::Bytes(_)) && crate::dates::store_number(v, Some(0)).is_ok_and(|t| t.contains("-00") && !t.starts_with("0000-00-00"))
}

/// Does a text begin with a number that no DOUBLE holds?
fn endless(t: &str) -> bool {
    leading_number(t).0.and_then(|n| n.parse::<f64>().ok()).is_some_and(f64::is_infinite)
}

/// Does a text begin with a number that whole number column `c` cannot hold,
/// and go on after it?
fn too_big(t: &str, c: &ColDef, s: &Session) -> bool {
    match leading_number(t) {
        (Some(_), true) if matches!(c.kind, Kind::Year) => matches!(nearest(Value::Text(t.into()), c, s), Ok((_, Some(Told::Lost(Lost::Range))))),
        (Some(n), true) => number(n).coerce(&c.kind).is_err(),
        _ => false,
    }
}

/// What MySQL says of a text for a whole number that begins with a line end
/// (only spaces and tabs may), and of one for a DOUBLE or FLOAT with more
/// after its number than spaces.
fn refused_number(t: &str, kind: &Kind) -> Option<String> {
    let what = match kind {
        Kind::Int { .. } | Kind::Year if t.trim_start_matches([' ', '\t']).starts_with(blank) => "integer",
        Kind::Float { single, .. } if !matches!(leading_number(t), (Some(_), false)) => if *single { "FLOAT" } else { "DOUBLE" },
        _ => return None,
    };
    Some(format!("Incorrect {} value: '{}'", what, crate::warn::shown(t)))
}

/// Is all of `t` a date or a time?
pub(crate) fn a_moment(t: &str) -> bool {
    t.get(1..).is_some_and(|x| x.contains(['-', ':'])) && (crate::dates::store_date(t, Some(6)).is_ok() || t.contains(':') && crate::dates::store_time(&Value::Text(t.into()), 6).is_ok())
}

/// A number written shorter than it is: MySQL fits the digits of a DOUBLE.
fn cut_double(double: bool, c: &ColDef) -> Result<(), String> {
    if double { Err(format!("IGNORE with a DOUBLE too long for column {} is not supported yet", c.name)) } else { Ok(()) }
}

/// Its value: a DOUBLE where it has more digits than a DECIMAL.
fn number(t: &str) -> Value {
    let plain = t.trim_start_matches('+').trim_end_matches('.');
    let plain = if plain.starts_with('.') { format!("0{}", plain) } else { plain.replacen("-.", "-0.", 1) };
    parse_number(&plain).unwrap_or_else(|| Value::Float(plain.parse().unwrap_or(0.0)))
}

fn below_zero(v: &Value) -> bool {
    v.as_f64().is_some_and(|f| f < 0.0)
}

/// How much of a text [`in_json_table`] took.
pub(crate) enum Took {
    All,
    /// Of a SET only some members.
    Cut,
    /// The date of a date and time, or its clock: what it was taken for.
    Part(&'static str, String),
}

/// A text as JSON_TABLE puts it into a column that holds no number; None: it
/// will not do. MySQL is less strict there than with an INSERT: a time may
/// have something behind it, and of a SET the members that there are will do.
/// `strict`: ERROR ON ERROR.
pub(crate) fn in_json_table(t: String, c: &ColDef, strict: bool, s: &Session) -> Option<(Value, Took)> {
    match &c.kind {
        Kind::Text { members: Some(m), .. } => {
            let (v, told) = nearest(Value::Text(t.clone()), c, s).ok()?;
            let none = matches!(&v, Value::Text(x) if x.is_empty());
            // (Of an ENUM none of its members is the empty one, no error
            // unless it is asked for.)
            let lost = told.is_some() && !t.is_empty() && (m.set || strict);
            if none && (lost || strict && !m.set && !m.names.iter().any(|n| n.is_empty())) {
                return None;
            }
            Some((v, if told.is_some() && m.set { Took::Cut } else { Took::All }))
        }
        Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } => {
            let (v, told) = nearest(Value::Text(t.clone()), c, s).ok()?;
            let Value::Text(d) = &v else { return None };
            let nothing = !d.contains(|c: char| ('1'..='9').contains(&c));
            let digit = t.trim_start().starts_with(|c: char| c.is_ascii_digit());
            let what = if matches!(c.kind, Kind::Time { .. }) { "time" } else { "date" };
            match told {
                None if nothing && (what == "date" || t.trim().is_empty()) => None,
                None => Some((v, Took::All)),
                Some(Told::Lost(Lost::Part)) => Some((v, Took::Part(what, t))),
                Some(Told::Lost(Lost::Text)) if !nothing || what == "time" && digit => Some((v, Took::All)),
                _ => None,
            }
        }
        kind => Value::Text(t).coerce(kind).ok().map(|v| (v, Took::All)),
    }
}

fn nearest(v: Value, c: &ColDef, s: &Session) -> Result<(Value, Option<Told>), String> {
    use Lost::{Part, Range, Text};
    let v = narrowed(&v, &c.kind).unwrap_or(v);
    let lost = |l: Lost| Some(Told::Lost(l));
    let kind = &c.kind;
    match kind {
        Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year => {
            let mut told = None;
            let text = if let (Value::Text(t), Kind::Year) = (&v, kind) { Some(t.clone()) } else { None };
            let v = match v {
                // (Strictly no number either; MySQL reads x'41' as one and
                // the text of a BINARY column as another.)
                Value::Bytes(_) => return v.coerce(kind).map(|v| (v, None)),
                // A date is a number of its own there, a text that looks
                // like one is not: which of them this is, is not known.
                Value::Text(t) if !matches!(kind, Kind::Year) && a_moment(&t) => return Err(format!("IGNORE with a date or time for the number column {} is not supported yet", c.name)),
                Value::Text(t) => match (leading_number(&t), refused_number(&t, kind)) {
                    ((Some(n), true), Some(w)) if matches!(kind, Kind::Float { .. }) => {
                        told = Some(Told::Words(1366, w));
                        number(n)
                    }
                    (_, Some(w)) => return Ok((Value::Int(0).coerce(kind)?, Some(Told::Words(1366, w)))),
                    ((None, _), _) => {
                        let zero = Value::Int(0).coerce(kind)?;
                        let what = if matches!(kind, Kind::Dec { .. }) { "decimal" } else { "integer" };
                        return Ok((zero, Some(Told::Words(1366, format!("Incorrect {} value: '{}'", what, crate::warn::shown(&t))))));
                    }
                    ((Some(n), more), _) => {
                        if more {
                            told = lost(if matches!(kind, Kind::Dec { .. }) { Part } else { Text });
                        }
                        number(n)
                    }
                },
                // (A text in it that is no number is an error here too.)
                Value::Json(t) => match crate::jsonfn::strict_number(&t) {
                    Some(n) => n,
                    None => return Value::Json(t).coerce(kind).map(|v| (v, None)),
                },
                v => v,
            };
            if matches!(kind, Kind::Year) {
                let below = text.is_none() && (matches!(v, Value::Dec(n, _) if n < 0) || matches!(v, Value::Float(f) if f < 0.0));
                let n = match v {
                    _ if below => -1,
                    // (A DOUBLE is cut: 6.9e0 is 2006, but 2155.9e0 is out
                    // of range; P389.)
                    Value::Float(f) if f > 2155.0 => -1,
                    Value::Float(f) if f.is_finite() && f.abs() < 1e18 => f.trunc() as i128,
                    _ => v.as_i128().unwrap_or(-1),
                };
                return Ok(match year_of(n, text.as_deref()) {
                    Some(y) => (Value::UInt(y), told),
                    None => (Value::UInt(0), lost(Range)),
                });
            }
            if let Ok(r) = v.clone().coerce(kind) {
                if let (Value::Float(f), Kind::Float { single, .. }) = (&r, kind) {
                    let (f, past) = c.shown.fit(*f, *single);
                    return Ok((Value::Float(f), if past { lost(Range) } else { told }));
                }
                // A DECIMAL tells also of digits that it rounds away.
                if let (Kind::Dec { scale, .. }, None) = (kind, &told) {
                    let exact = if let Value::Float(f) = v { number(&f.to_string()) } else { v };
                    let part = match &exact {
                        Value::Dec(n, s) => s > scale && 10i128.checked_pow((s - scale) as u32).is_none_or(|p| n % p != 0),
                        Value::Big(n) => n.short().places() > *scale,
                        _ => false,
                    };
                    if part {
                        told = lost(Part);
                    }
                }
                return Ok((r, told));
            }
            let low = below_zero(&v);
            let end = match kind {
                Kind::Int { bits, unsigned: true } => Value::UInt(if low { 0 } else { u64::MAX >> (64 - *bits as u32) }),
                Kind::Int { bits, .. } => {
                    let most = i64::MAX >> (64 - *bits as u32);
                    Value::Int(if low { -most - 1 } else { most })
                }
                Kind::Dec { unsigned: true, scale, .. } if low => Value::Dec(0, *scale),
                Kind::Dec { precision, scale, .. } => crate::value::largest(*precision, *scale, low),
                Kind::Float { unsigned: true, .. } if low => Value::Float(0.0),
                Kind::Float { single, .. } => {
                    let most = if *single { f64::from(f32::MAX) } else { f64::MAX };
                    Value::Float(c.shown.fit(if low { -most } else { most }, *single).0)
                }
                _ => unreachable!(),
            };
            // (Of a whole number only the range is told, and of one with more
            // digits than MySQL's DECIMAL or DOUBLE ever has.)
            let most = if matches!(kind, Kind::Dec { .. }) { 1e81 } else { f64::INFINITY };
            let both = matches!(told, Some(Told::Lost(Part) | Told::Words(1366, _))) && v.as_f64().is_some_and(|f| f.abs() < most);
            Ok((end, match told {
                Some(first) if both => Some(Told::AndRange(Box::new(first))),
                _ => lost(Range),
            }))
        }
        // Too big for its bits: the largest, 1406 as MySQL's STRICT error
        // under IGNORE, 1264 without STRICT; a negative DECIMAL is 0 and
        // 1264 either way (P362).
        Kind::Bit { bits } => Ok(match v.into_column(kind) {
            Ok(v) => (v, None),
            Err(e) if !e.contains(" is out of range for bits") && e.contains(" is out of range for ") => (Value::UInt(0), lost(Range)),
            Err(_) if !crate::session::is_strict(s) => (Value::UInt(u64::MAX >> (64 - *bits as u32)), lost(Range)),
            Err(_) => (Value::UInt(u64::MAX >> (64 - *bits as u32)), Some(Told::Words(1406, "Data too long".into()))),
        }),
        Kind::Text { members: Some(m), .. } => {
            // (An ENUM's members have no spaces at their end.)
            let v = if let (Value::Text(t), false) = (&v, m.set) { Value::Text(t.trim_end_matches(' ').into()) } else { v };
            let part = m.part(&v);
            Ok(match v.coerce(kind) {
                // (0 is no member of an ENUM: the value for what is none.)
                Ok(Value::Text(t)) if !m.set && t.is_empty() => (Value::Text(t), lost(Text)),
                Ok(v) => (v, None),
                Err(_) => (Value::Text(part), lost(Text)),
            })
        }
        Kind::Text { max_chars, max_bytes, cs, fixed, .. } => {
            let double = matches!(v, Value::Float(_));
            let t = match v {
                // (Bytes are in the column's set: only UTF-8's are read.)
                Value::Bytes(b) if !cs.holds('\u{FFFD}') => return Value::Bytes(b).coerce(kind).map(|v| (v, None)),
                Value::Bytes(b) => match String::from_utf8(b) {
                    Ok(t) => t,
                    Err(e) => {
                        let (at, b) = (e.utf8_error().valid_up_to(), e.into_bytes());
                        let kept = String::from_utf8_lossy(&b[..at]).into_owned();
                        // (What does not fit is cut before it is looked at.)
                        let full = max_chars.is_some_and(|n| kept.chars().count() >= n as usize);
                        let (v, _) = nearest(Value::Text(kept), c, s)?;
                        if full {
                            return Ok((v, lost(Text)));
                        }
                        return Ok((v, Some(Told::Words(1366, format!("Incorrect string value: '{}'", printable(&b[at..]))))));
                    }
                },
                v => v.to_text().unwrap_or_default(),
            };
            let (t, bad) = match cs.first_bad(&t) {
                None => (t, None),
                Some(at) => {
                    let mut kept = String::new();
                    t.char_indices().for_each(|(i, ch)| kept.push(if i >= at && cs.first_bad(ch.encode_utf8(&mut [0; 4])).is_some() { '?' } else { ch }));
                    (kept, Some(Told::Words(1366, format!("Incorrect string value: '{}'", printable(&t.as_bytes()[at..])))))
                }
            };
            let t = if *fixed { t.trim_end_matches(' ').to_string() } else { t };
            let mut end = max_chars.and_then(|n| t.char_indices().nth(n as usize)).map_or(t.len(), |x| x.0);
            if let Some(n) = max_bytes.filter(|n| end as u64 > *n) {
                end = n as usize;
                while !t.is_char_boundary(end) {
                    end -= 1;
                }
            }
            let cut = &t[end..];
            if !cut.is_empty() {
                cut_double(double, c)?;
            }
            let told = bad.or(if cut.is_empty() { None } else { lost(if cut.trim_matches(' ').is_empty() { Part } else { Text }) });
            Ok((Value::Text(t[..end].to_string()).coerce(kind)?, told))
        }
        Kind::Bytes { max, .. } => {
            let double = matches!(v, Value::Float(_));
            let mut b = match v {
                Value::Bytes(b) => b,
                v => v.to_text().unwrap_or_default().into_bytes(),
            };
            let long = max.is_some_and(|m| b.len() as u64 > m);
            if long {
                cut_double(double, c)?;
            }
            b.truncate(max.map_or(usize::MAX, |m| m as usize));
            Ok((Value::Bytes(b).coerce(kind)?, if long { lost(Text) } else { None }))
        }
        Kind::Json => v.coerce(kind).map(|v| (v, None)),
        Kind::Date | Kind::DateTime { .. } => {
            let fsp = if let Kind::DateTime { fsp } = kind { Some(*fsp) } else { None };
            let v = if let Value::Json(t) = v { Value::Text(crate::jsonfn::unquoted(&t)) } else { v };
            match v.clone().coerce(kind) {
                Ok(_) if unheld(&v, c) => Ok((Value::Text(crate::dates::zero_date(fsp)), lost(Range))),
                Ok(d) if c.stamp && crate::zone::jumped(&d).is_some() => Ok((crate::zone::jumped(&d).unwrap_or(d), Some(Told::Words(1299, "Invalid TIMESTAMP value".into())))),
                Ok(d) if crate::session::check_date(c, &d, s, false).is_ok() => Ok((if c.stamp { crate::zone::exact(&v, d) } else { d }, if fsp.is_none() && crate::dates::has_time(&v) { lost(Part) } else { None })),
                Ok(_) => Ok((Value::Text(crate::dates::zero_date(fsp)), lost(Range))),
                // The number 0 is the zero date, where the mode allows it.
                Err(_) if v.as_f64() == Some(0.0) && !matches!(v, Value::Text(_) | Value::Bytes(_)) => {
                    let zero = Value::Text(crate::dates::zero_date(fsp));
                    let fine = crate::session::check_date(c, &zero, s, false).is_ok();
                    Ok((zero, if fine { None } else { lost(Range) }))
                }
                Err(_) => {
                    let (d, l) = crate::dates::nearest_date(&v, fsp);
                    let d = Value::Text(d);
                    Ok(if c.stamp && !crate::zone::holds(&d) { (Value::Text(crate::dates::zero_date(fsp)), lost(Range)) } else { (d, lost(l)) })
                }
            }
        }
        Kind::Time { fsp } => {
            let v = if let Value::Json(t) = v { Value::Text(crate::jsonfn::unquoted(&t)) } else { v };
            let (t, l) = crate::dates::nearest_time(&v, *fsp);
            Ok((Value::Text(t), l.map(Told::Lost)))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    fn said(o: crate::exec::Outcome) -> String {
        o.warned.list.iter().map(|w| format!("{} {}", w.code, w.text)).collect::<Vec<_>>().join("; ")
    }

    /// Measured on MySQL 9.7.4, in the sql_mode ''.
    #[test]
    fn a_number_is_a_date_or_a_time() {
        let mut d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, d DATE, dt DATETIME, ts TIMESTAMP NULL, tm TIME, tx TEXT)");
        d.s.modes = crate::session::mode_bits("");
        d.s.lax = true;
        for (i, (c, v, want)) in [
            ("d", "0", "0000-00-00"), ("d", "0e0", "0000-00-00"), ("d", "127", "2000-01-27"), ("d", "300", "2000-03-00"), ("d", "1e10", "2001-00-00"), ("d", "20240203040506", "2024-02-03"),
            ("dt", "0e0", "0000-00-00 00:00:00"), ("dt", "991231", "1999-12-31 00:00:00"), ("dt", "20240203040506", "2024-02-03 04:05:06"),
            ("ts", "0e0", "0000-00-00 00:00:00"), ("ts", "300", "0000-00-00 00:00:00"), ("ts", "1e10", "0000-00-00 00:00:00"), ("tm", "1e10", "00:00:00"),
        ].into_iter().enumerate() {
            d.ok(&format!("INSERT INTO t (id, {}) VALUES ({}, {})", c, i, v));
            let got = d.q(&format!("SELECT {} FROM t WHERE id = {}", c, i));
            assert!(got.contains(want), "{} {}: {}", c, v, got);
        }
        // A strict TIMESTAMP has no day of zero; a TEXT beside a number is read in silence.
        d.s.modes = crate::session::mode_bits("STRICT_TRANS_TABLES");
        d.s.lax = false;
        assert!(d.err("INSERT INTO t (id, ts) VALUES (90, 300)").contains("Incorrect datetime value: '300'"));
        d.ok("INSERT INTO t (id, tx) VALUES (91, 'x')");
        d.ok("UPDATE t SET d = NULL WHERE tx = 0");
    }

    /// Measured on MySQL 8.0.45: what is stored and what is said of it.
    #[test]
    fn values_are_brought_to_the_nearest_one() {
        let d = Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, i TINYINT, u INT UNSIGNED, de DECIMAL(5,2), f FLOAT, vc VARCHAR(4), l VARCHAR(4) CHARACTER SET latin1, d DATE, dt DATETIME, ts TIMESTAMP NULL, tm TIME, y YEAR, e ENUM('x','y'), st SET('p','q'), bi BIT(4), bn BINARY(3))");
        const CUT: &str = "1265 Data truncated";
        const RANGE: &str = "1264 Out of range value";
        for (i, (c, v, want, told)) in [
            ("i", "'12abc'", "12", CUT), ("i", "'1.6x'", "2", CUT), ("i", "'.5z'", "1", CUT), ("i", "'1e99'", "127", RANGE), ("i", "-300", "-128", RANGE), ("i", "1.6", "2", ""),
            ("i", "'--1'", "0", "1366 Incorrect integer value: '--1'"), ("u", "'-5'", "0", RANGE), ("u", "1e10", "4294967295", RANGE),
            ("de", "'abc'", "0.00", "1366 Incorrect decimal value: 'abc'"), ("de", "'1.6x'", "1.60", CUT), ("de", "1.005", "1.01", CUT), ("de", "-1e30", "-999.99", RANGE),
            ("f", "''", "0", "1366 Incorrect FLOAT value: ''"), ("i", "'\n9'", "0", "1366 Incorrect integer value: '\n9'"), ("i", "'300x'", "127", RANGE), ("de", "'1e400 x'", "999.99", RANGE), ("f", "'12abc'", "12", "1366 Incorrect FLOAT value: '12abc'"),
            ("vc", "'abcdef'", "abcd", CUT), ("vc", "'abcd  '", "abcd", CUT), ("vc", "x'ff'", "", "1366 Incorrect string value: '\\xFF'"),
            ("l", "'ab\u{65e5}\u{672c}'", "ab??", "1366 Incorrect string value: '\\xE6\\x97\\xA5\\xE6\\x9C\\xAC'"),
            ("d", "'abc'", "0000-00-00", CUT), ("d", "'2020-02-31'", "0000-00-00", RANGE), ("d", "'2020-13-01'", "0000-00-00", CUT), ("d", "20200230", "0000-00-00", CUT),
            ("d", "'2020-01-01xyz'", "2020-01-01", CUT), ("d", "'2020-01-01 10:11:12'", "2020-01-01", CUT), ("d", "'0000-00-00'", "0000-00-00", RANGE), ("d", "-1", "0000-00-00", RANGE),
            ("dt", "'2020-01-01 25:00:00'", "0000-00-00 00:00:00", CUT), ("dt", "'2020-00-01'", "0000-00-00 00:00:00", RANGE), ("ts", "'2099-01-01 00:00:00'", "0000-00-00 00:00:00", RANGE),
            ("tm", "'999:00:00'", "838:59:59", RANGE), ("tm", "'x'", "00:00:00", CUT), ("tm", "'10:99:00'", "00:00:00", RANGE), ("tm", "'2020-02-31'", "00:20:20", CUT), ("tm", "'2020-01-01 10:11:12'", "10:11:12", CUT), ("tm", "''", "00:00:00", ""),
            ("y", "'2020x'", "2020", CUT), ("y", "'0'", "2000", ""), ("y", "99", "1999", ""), ("y", "1800", "0", RANGE), ("y", "'x'", "0", "1366 Incorrect integer value: 'x'"),
            ("e", "'z'", "", CUT), ("e", "3", "", CUT), ("e", "'x '", "x", ""), ("st", "'z,q'", "q", CUT), ("st", "9", "p", CUT),
            ("bi", "255", "15", "1406 Data too long"), ("bn", "'abcdef'", "abc", CUT),
        ].into_iter().enumerate() {
            let told = if told.is_empty() { String::new() } else { format!("{} for column '{}' at row 1", told, c) };
            let q = format!("INSERT IGNORE INTO t (id, {}) VALUES ({}, {})", c, i, v);
            assert_eq!(said(d.ok(&q)), told, "{}", q);
            assert_eq!(d.q(&format!("SELECT {}{} FROM t WHERE id = {}", c, if c == "bi" { "+0" } else { "" }, i)), want, "{}", q);
            d.ok(&format!("INSERT INTO t (id) VALUES ({})", 1000 + i));
            let q = format!("UPDATE IGNORE t SET {} = {} WHERE id = {}", c, v, 1000 + i);
            assert_eq!(said(d.ok(&q)), told, "{}", q);
        }
        assert!(d.err("INSERT IGNORE INTO t (id, u) VALUES (900, CAST('2020-01-02' AS DATE))").contains("not supported yet"));
    }

    /// Measured on MySQL 8.0.45.
    #[test]
    fn rows_that_may_not_be_written_stay_as_they_are() {
        let d = Db::new();
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, w INT NOT NULL, UNIQUE KEY (w), CHECK (w < 100))");
        d.ok("CREATE TABLE c (id INT PRIMARY KEY, pid INT, FOREIGN KEY (pid) REFERENCES p (id))");
        d.ok("INSERT INTO p VALUES (1,10),(2,20),(3,30)");
        d.ok("INSERT INTO c VALUES (1,1),(2,2)");
        let two = |o: crate::exec::Outcome| (o.note.clone().unwrap_or_default(), said(o));
        let child = "1452 Cannot add or update a child row: a foreign key constraint fails (`app`.`c`, CONSTRAINT `c_ibfk_1` FOREIGN KEY (`pid`) REFERENCES `p` (`id`))".replace("1452", "0");
        let parent = child.replace("add or update a child", "delete or update a parent");
        assert_eq!(two(d.ok("UPDATE IGNORE p SET w = w + 10")), ("Rows matched: 3  Changed: 1  Warnings: 0".into(), "0 Duplicate entry '20' for key 'p.w'; 0 Duplicate entry '30' for key 'p.w'".into()));
        assert_eq!(d.q("SELECT * FROM p ORDER BY id"), "1|10, 2|20, 3|40");
        assert_eq!(said(d.ok("UPDATE IGNORE p SET w = NULL WHERE id = 3")), "1048 Column 'w' cannot be null");
        assert_eq!(said(d.ok("UPDATE IGNORE p SET w = 100 WHERE id = 3")), "0 Check constraint 'p_chk_1' is violated.");
        assert_eq!(two(d.ok("UPDATE IGNORE c SET pid = id + 2")), ("Rows matched: 2  Changed: 1  Warnings: 0".into(), child.clone()));
        assert_eq!(d.q("SELECT * FROM c ORDER BY id"), "1|3, 2|2");
        assert_eq!(said(d.ok("UPDATE IGNORE p SET id = id + 10 WHERE id > 1")), format!("{}; {}", parent, parent));
        let o = d.ok("DELETE IGNORE FROM p");
        assert_eq!((o.affected, said(o)), (1, format!("{}; {}", parent, parent)));
        assert_eq!(two(d.ok("INSERT IGNORE INTO c VALUES (5,99),(6,NULL),(7,2)")), ("Records: 3  Duplicates: 1  Warnings: 0".into(), child));
        // (A parent before its child: it stays, and the child goes.)
        assert_eq!(d.ok("DELETE IGNORE p, c FROM p JOIN c ON c.pid = p.id").affected, 3);
        assert_eq!((d.q("SELECT * FROM p ORDER BY id"), d.q("SELECT * FROM c")), ("2|20, 3|0".into(), "6|NULL".into()));
        assert_eq!(two(d.ok("INSERT IGNORE INTO p VALUES (7,500),(8,5)")).0, "Records: 1  Duplicates: 0  Warnings: 0");
        assert_eq!(said(d.ok("INSERT IGNORE INTO p (id) VALUES (20),(21)")), "1364 Field 'w' doesn't have a default value; 0 Duplicate entry '0' for key 'p.w'; 0 Duplicate entry '0' for key 'p.w'");
        assert_eq!(said(d.ok("INSERT IGNORE INTO p VALUES (20,60) ON DUPLICATE KEY UPDATE w = 1")), "");
        assert_eq!(said(d.ok("INSERT IGNORE INTO p VALUES (20,60) ON DUPLICATE KEY UPDATE w = 5")), "0 Duplicate entry '5' for key 'p.w'");
        // Without IGNORE, the row an error is in (MySQL counts it from 1).
        assert_eq!(d.err("UPDATE p SET w = 5, id = IF(id > 2, 99999999999, id) WHERE id > 7 ORDER BY id"), "Out of range value for column 'id' at row 1");
    }
}
