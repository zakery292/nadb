//! JSON_TABLE: the rows that a document has under a path. How it stands in a
//! statement and when it is run: lateral.rs. The document is read in its
//! text, a value at a time: a tree of it would take many times its size.

use super::*;
use crate::adjust::{in_json_table, Took};
use crate::ast::{JsonColumn, JsonMissing, JsonPart, JsonTable};
use crate::catalog::ColDef;
use crate::exec::Session;
use crate::funcs::Extra;
use crate::query::Charge;
use crate::value::Kind;
use crate::warn::Level;

type R<T = ()> = Result<T, String>;

/// A JSON_TABLE made ready to be run on documents.
pub(crate) struct Ready<'t> {
    path: Vec<Leg>,
    columns: Vec<Col<'t>>,
    nested: Vec<Ready<'t>>,
    /// Where its columns stand in a row, those of its nested ones included.
    from: usize,
    to: usize,
}

struct Col<'t> {
    at: usize,
    /// None: FOR ORDINALITY.
    value: Option<Of<'t>>,
}

struct Of<'t> {
    def: &'t ColDef,
    path: Vec<Leg>,
    exists: bool,
    empty: Else,
    error: Else,
}

/// What a column is where its value is not there, or will not do.
enum Else {
    Error,
    Value(Value),
}

/// Why a value is none of a column's.
enum Bad {
    /// It is no number: of this type.
    Cast(&'static str),
    Range,
    Structure,
}

impl Bad {
    fn told(self, name: &str) -> String {
        match self {
            Bad::Cast(ty) => format!("Invalid JSON value for CAST to {} from column {} at row 1", ty, name),
            Bad::Range => format!("Value is out of range for JSON_TABLE's column '{}'", name),
            Bad::Structure => format!("Can't store an array or an object in the scalar JSON_TABLE column '{}'", name),
        }
    }
}

/// Is it a path? (Asked when the statement is read.)
pub(crate) fn check_path(p: &str) -> R {
    parse_path(p).map(|_| ())
}

pub(crate) fn ready<'t>(t: &'t JsonTable, s: &Session, more: &Extra) -> R<Ready<'t>> {
    part(&t.path, &t.columns, &mut 0, s, more)
}

fn part<'t>(path: &str, columns: &'t [JsonColumn], at: &mut usize, s: &Session, more: &Extra) -> R<Ready<'t>> {
    let mut r = Ready { path: parse_path(path)?, columns: Vec::new(), nested: Vec::new(), from: *at, to: *at };
    for c in columns {
        match c {
            JsonColumn::Nested(t) => r.nested.push(part(&t.path, &t.columns, at, s, more)?),
            JsonColumn::Own { def, part, .. } => {
                let value = match part {
                    JsonPart::Ordinality => None,
                    JsonPart::Value { path, exists, empty, error } => {
                        let otherwise = |m: &JsonMissing| -> R<Else> {
                            Ok(match m {
                                JsonMissing::Null => Else::Value(Value::Null),
                                JsonMissing::Error => Else::Error,
                                JsonMissing::Default(t) => Else::Value(default(t, def, s, more)?),
                            })
                        };
                        Some(Of { def, path: parse_path(path)?, exists: *exists, empty: otherwise(empty)?, error: otherwise(error)? })
                    }
                };
                r.columns.push(Col { at: *at, value });
                *at += 1;
            }
        }
    }
    r.to = *at;
    Ok(r)
}

/// DEFAULT 'JSON', which is looked at whether a row needs it or not.
fn default(t: &str, def: &ColDef, s: &Session, more: &Extra) -> R<Value> {
    let j = normalize(t).map_err(|e| match e.strip_prefix("Invalid JSON text: ") {
        Some(why) => format!("Invalid JSON text in argument 1 to function JSON_TABLE: {}", why),
        None => e,
    })?;
    if def.kind != Kind::Json && j.starts_with(['[', '{']) {
        return Err(format!("Invalid default value for '{}'", def.name));
    }
    if j == "null" {
        // (Here it is no NULL: the document null, and the text of it.)
        return match &def.kind {
            Kind::Json => Ok(Value::Text(j)),
            Kind::Text { .. } | Kind::Bytes { .. } => one("\"null\"", def, true, s, more).map_err(|b| b.told(&def.name)),
            k => Err(number_type(k).map_or(Bad::Range, Bad::Cast).told(&def.name)),
        };
    }
    // (A DEFAULT is a member of its ENUM, whatever is said of errors. MySQL
    // lets some others through as ''.)
    let member = matches!(&def.kind, Kind::Text { members: Some(m), .. } if !m.set);
    one(&j, def, member, s, more).map_err(|b| b.told(&def.name))
}

/// The document's text, normalized. None: NULL. `kind`: of what it is given by.
pub(crate) fn document(v: Value, kind: Option<&Kind>) -> R<Option<String>> {
    let wrong = || Err("Invalid data type for JSON data in argument 1 to function json_table; a JSON string or JSON type is required.".to_string());
    match (v, kind) {
        (Value::Null, _) => Ok(None),
        (Value::Json(t), _) | (Value::Text(t), Some(Kind::Json)) => Ok(Some(t)),
        (Value::Text(t), None | Some(Kind::Text { .. })) => doc(&[Value::Text(t)], 0, "json_table"),
        (Value::Bytes(_), _) => Err("Cannot create a JSON value from a string with CHARACTER SET 'binary'.".into()),
        _ => wrong(),
    }
}

impl Ready<'_> {
    /// Each row of `doc` to `row`, in the order of the document.
    pub(crate) fn run(&self, doc: &str, s: &Session, more: &Extra, charge: &Charge, row: &mut dyn FnMut(Vec<Value>) -> R) -> R {
        let mut of = Run { s, more, charge, row, cells: vec![Value::Null; self.to] };
        of.part(self, doc).map(|_| ())
    }
}

struct Run<'r> {
    s: &'r Session,
    more: &'r Extra,
    charge: &'r Charge,
    row: &'r mut dyn FnMut(Vec<Value>) -> R,
    cells: Vec<Value>,
}

impl Run<'_> {
    /// The rows of `p` within `doc`. false: there is none.
    fn part(&mut self, p: &Ready, doc: &str) -> R<bool> {
        let charge = self.charge;
        let mut n = 0i64;
        each(doc, &p.path, charge, &mut |at| {
            n += 1;
            self.more.go_on()?;
            for c in &p.columns {
                self.cells[c.at] = match &c.value {
                    None => Value::Int(n),
                    Some(of) => self.value(of, at)?,
                };
            }
            // (Each nested one has rows of its own, the others' columns NULL
            // in them; without any the row stands alone.)
            let mut any = false;
            for inner in &p.nested {
                any |= self.part(inner, at)?;
                self.cells[inner.from..inner.to].fill(Value::Null);
            }
            if any { Ok(()) } else { (self.row)(self.cells.clone()) }
        })?;
        Ok(n > 0)
    }

    fn value(&self, c: &Of, at: &str) -> R<Value> {
        let json = c.def.kind == Kind::Json;
        // What it finds: the first, and for a JSON column, which takes
        // several as an array, all of them.
        let (mut first, mut all, mut n) = (None, String::new(), 0);
        if many(&c.path) {
            each(at, &c.path, self.charge, &mut |x| {
                n += 1;
                if n == 1 {
                    first = Some(x);
                } else if json && !c.exists {
                    if n == 2 {
                        all = format!("[{}", first.unwrap_or_default());
                    }
                    if all.len() + x.len() + 3 > crate::packet::MAX {
                        return Err(crate::packet::TOO_BIG.into());
                    }
                    all.push_str(", ");
                    all.push_str(x);
                }
                Ok(())
            })?;
        } else {
            first = seek_text(at, &c.path);
            n = usize::from(first.is_some());
        }
        let name = &c.def.name;
        if c.exists {
            return one(if n > 0 { "1" } else { "0" }, c.def, false, self.s, self.more).map_err(|b| b.told(name));
        }
        let Some(x) = first else {
            return match &c.empty {
                Else::Value(v) => Ok(v.clone()),
                Else::Error => Err(format!("Missing value for JSON_TABLE column '{}'", name)),
            };
        };
        let strict = matches!(c.error, Else::Error);
        let v = if n > 1 && json {
            all.push(']');
            Ok(Value::Text(all))
        } else if n > 1 || !json && x.starts_with(['[', '{']) {
            Err(Bad::Structure)
        } else {
            one(x, c.def, strict, self.s, self.more)
        };
        v.or_else(|b| match &c.error {
            Else::Value(v) => Ok(v.clone()),
            Else::Error => Err(b.told(name)),
        })
    }
}

fn number_type(k: &Kind) -> Option<&'static str> {
    match k {
        Kind::Int { .. } | Kind::Year | Kind::Bit { .. } => Some("INTEGER"),
        Kind::Dec { .. } => Some("DECIMAL"),
        Kind::Float { .. } => Some("DOUBLE"),
        _ => None,
    }
}

/// A JSON value that is no array and no object as a value of a column (an
/// array or object: of a JSON column). Measured on MySQL 9.7.4. `strict`:
/// ERROR ON ERROR, where MySQL tells also of what is cut off.
fn one(t: &str, def: &ColDef, strict: bool, s: &Session, more: &Extra) -> Result<Value, Bad> {
    let kind = &def.kind;
    if t == "null" {
        return Ok(Value::Null);
    }
    if *kind == Kind::Json {
        return Ok(Value::Text(t.to_string()));
    }
    let text = if t.starts_with('"') { Some(unescape(t).unwrap_or_default()) } else { None };
    let (yes, no) = (t == "true", t == "false");
    let range = |v: Value| v.into_column(kind).map_err(|_| Bad::Range);
    match kind {
        Kind::Int { .. } | Kind::Year | Kind::Bit { .. } => {
            // (A text that is no whole number is none at all: '1.5', '12 '.)
            let (n, wraps) = match &text {
                Some(x) => (whole(x).ok_or(Bad::Cast("INTEGER"))?, true),
                None if yes || no => (i128::from(yes), false),
                None => match number(t) {
                    Value::Int(n) => (n.into(), false),
                    Value::UInt(n) => (n.into(), false),
                    // (Half to even, as MySQL rounds a DOUBLE.)
                    v => (v.as_f64().map_or(0.0, f64::round_ties_even) as i128, true),
                },
            };
            // (-5 as a BIGINT UNSIGNED, as CAST('-5' AS UNSIGNED): MySQL
            // takes its 64 bits, but not of a whole number in the document.)
            let n = if wraps && n < 0 && n >= i64::MIN.into() && matches!(kind, Kind::Int { bits: 64, unsigned: true }) { (n as i64 as u64).into() } else { n };
            if *kind == Kind::Year {
                return crate::value::year_of(n, None).map(Value::UInt).ok_or(Bad::Range);
            }
            let v = i64::try_from(n).map(Value::Int).or_else(|_| u64::try_from(n).map(Value::UInt)).map_err(|_| Bad::Range)?;
            v.coerce(kind).map_err(|_| Bad::Range)
        }
        Kind::Dec { scale, .. } => {
            let v = match &text {
                Some(x) => parse_number(x).filter(|_| !x.to_ascii_lowercase().contains("0x")).ok_or(Bad::Cast("DECIMAL"))?,
                None if yes || no => Value::Int(yes.into()),
                None => number(t),
            };
            let v = if let Value::Float(f) = v { parse_number(&f.to_string()).unwrap_or(v) } else { v };
            let cut = matches!(v, Value::Dec(_, x) if x > *scale);
            let v = range(v)?;
            if cut && strict {
                more.note(1265, format!("Data truncated for column '{}' at row 1", def.name));
            }
            Ok(v)
        }
        Kind::Float { .. } => {
            let f = match &text {
                // (MySQL takes the empty text for 0.)
                Some(x) if x.is_empty() => 0.0,
                Some(x) => crate::value::float_text(x).filter(|_| !x.ends_with(crate::adjust::blank)).ok_or(Bad::Cast("DOUBLE"))?,
                None if yes || no => f64::from(u8::from(yes)),
                None => number(t).as_f64().unwrap_or(0.0),
            };
            range(crate::adjust::fitted(Value::Float(f), def).map_err(|_| Bad::Range)?)
        }
        // (As their characters, whatever they are in the document.)
        _ => {
            let x = text.unwrap_or_else(|| t.to_string());
            let (v, took) = in_json_table(x, def, strict, s).ok_or(Bad::Range)?;
            match took {
                Took::All => {}
                Took::Cut => if strict {
                    more.warn(1265, format!("Data truncated for column '{}' at row 1", def.name));
                },
                Took::Part(what, x) => more.warn_at(Level::Note, 1292, format!("Incorrect {} value: '{}' for column '{}' at row 1", what, x, def.name)),
            }
            Ok(v)
        }
    }
}

/// The whole number that is all of a text but the spaces before it.
fn whole(x: &str) -> Option<i128> {
    let x = x.trim_start_matches(crate::adjust::blank);
    let digits = x.strip_prefix(['-', '+']).unwrap_or(x);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // (Past an i128 it is past every column.)
    Some(x.parse().unwrap_or(i128::MAX))
}

// ---------- paths, in the text ----------

/// What is in an array or an object: the name as it is written, the value.
struct Parts<'a> {
    t: &'a str,
    i: usize,
    names: bool,
}

fn parts(t: &str) -> Parts<'_> {
    Parts { t, i: 1, names: t.starts_with('{') }
}

impl<'a> Iterator for Parts<'a> {
    type Item = (&'a str, &'a str);
    fn next(&mut self) -> Option<(&'a str, &'a str)> {
        let b = self.t.as_bytes();
        if matches!(b.get(self.i), None | Some(b']' | b'}')) {
            return None;
        }
        let mut name = "";
        if self.names {
            let end = skip(b, self.i);
            name = self.t.get(self.i..end)?;
            self.i = end + 2;
        }
        let end = skip(b, self.i);
        let v = self.t.get(self.i..end)?;
        self.i = end + if b.get(end) == Some(&b',') { 2 } else { 0 };
        Some((name, v))
    }
}

/// `seek` in the text, each place told as it is found.
fn each<'a>(t: &'a str, legs: &[Leg], charge: &Charge, f: &mut dyn FnMut(&'a str) -> R) -> R {
    if !legs.iter().any(|l| matches!(l, Leg::Within)) {
        return go(t, legs, f);
    }
    // `**` can reach one place by several ways: step by step.
    fn within<'a>(t: &'a str, out: &mut dyn FnMut(&'a str) -> R) -> R {
        out(t)?;
        if t.starts_with(['[', '{']) { parts(t).try_for_each(|(_, v)| within(v, out)) } else { Ok(()) }
    }
    const EACH: usize = 64;
    let held = std::cell::Cell::new(0);
    let r = (|| {
        let (mut at, mut twice) = (vec![t], false);
        for leg in legs {
            let mut next: Vec<&'a str> = Vec::new();
            let mut met = HashSet::new();
            twice |= matches!(leg, Leg::Within);
            let mut put = |x: &'a str| -> R {
                if twice && !met.insert(x.as_ptr()) {
                    return Ok(());
                }
                if next.len() % 1024 == 0 {
                    charge.add(1024 * EACH)?;
                    held.set(held.get() + 1024 * EACH);
                }
                next.push(x);
                Ok(())
            };
            for x in at {
                match leg {
                    Leg::Within => within(x, &mut put)?,
                    leg => go(x, std::slice::from_ref(leg), &mut put)?,
                }
            }
            at = next;
        }
        at.into_iter().try_for_each(&mut *f)
    })();
    charge.give_back(held.get());
    r
}

fn go<'a>(t: &'a str, legs: &[Leg], f: &mut dyn FnMut(&'a str) -> R) -> R {
    let Some((leg, rest)) = legs.split_first() else { return f(t) };
    let (list, object) = (t.starts_with('['), t.starts_with('{'));
    match leg {
        Leg::Name(k) if object => {
            let mut name = String::new();
            escaped(k, &mut name);
            parts(t).find(|(n, _)| *n == name).map_or(Ok(()), |(_, v)| go(v, rest, f))
        }
        Leg::AnyName if object => parts(t).try_for_each(|(_, v)| go(v, rest, f)),
        Leg::AnyCell if list => parts(t).try_for_each(|(_, v)| go(v, rest, f)),
        Leg::Cell(c) if list => {
            let len = if c.from_end { parts(t).count() } else { 0 };
            c.of(len).and_then(|i| parts(t).nth(i)).map_or(Ok(()), |(_, v)| go(v, rest, f))
        }
        Leg::Cell(c) if c.is_self() => go(t, rest, f),
        Leg::Cells(from, to) => {
            let len = if !list { 1 } else if from.from_end || to.from_end { parts(t).count() } else { usize::MAX };
            let end = to.of(len).map_or(0, |i| i.saturating_add(1));
            let from = from.of(len).unwrap_or(0);
            if !list {
                return if from == 0 && end > 0 { go(t, rest, f) } else { Ok(()) };
            }
            parts(t).take(end).skip(from).try_for_each(|(_, v)| go(v, rest, f))
        }
        _ => Ok(()),
    }
}
