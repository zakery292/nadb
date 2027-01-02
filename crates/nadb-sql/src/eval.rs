//! Expression evaluation (defaults, generated columns; queries next).
//! NULL follows SQL's three-valued logic.

use std::cmp::Ordering;
use std::rc::Rc;

use crate::ast::{Expr, Lit};
use crate::big::Num;
use crate::parser::rows;
use crate::packet::{self, MAX};
use crate::query::members::{Answer, From};
use crate::value::{Kind, parse_number, small, TextMode, Value};

/// Per-statement context, decided on the Peacekeeper and shipped in the
/// change batch, so every node holds the same bytes (doc 08 §4).
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    /// UTC "YYYY-MM-DD HH:MM:SS.ffffff"
    pub now: String,
    /// The time it is, where SET timestamp says another (SYSDATE, row ids).
    pub wall: Option<String>,
    pub rng: u64,
    /// How a named column's text compares (its collation), set by the query
    /// layer for the tables a statement reads. Not part of what is shipped.
    pub modes: Modes,
    /// Set where a division by zero is an error (session.rs): was there one
    /// (1), or a logarithm of no positive number (2)?
    pub div0: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
    /// What some functions need more.
    pub more: crate::funcs::Extra,
    /// The random part of this statement's hidden row ids (hidden_row_id),
    /// drawn at the first.
    pub row_salt: Option<u64>,
    /// Rows of the INSERT that earlier calls have written: a long one is run
    /// in pieces, and a row's number in it makes its hidden id.
    pub rows_before: usize,
    /// How the UPDATE (query::update), or the ON DUPLICATE KEY UPDATE of an
    /// INSERT, writes: its generated values go as values given to a column
    /// in it (adjust::generated).
    pub writes: Writes,
    /// Of a statement in the body of a trigger.
    pub body: Body,
}

/// Where the statements of a trigger's body are (fire.rs).
#[derive(Clone, Copy, Debug, Default)]
pub struct Body {
    /// So many triggers deep.
    pub depth: u32,
    /// How many have begun in the whole statement, and which this one is: the
    /// rows of each have hidden ids of their own.
    pub begun: u64,
    pub this: u64,
}

/// How a statement writes its values: with IGNORE, without STRICT, and
/// the session's date modes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Writes {
    pub ignore: bool,
    pub lax: bool,
    pub modes: u8,
    /// An INSERT, and of one row of VALUES (as adjust::At).
    pub insert: bool,
    pub single: bool,
    /// The row an UPDATE is at, from 1 (0: the first).
    pub row: usize,
}

impl Writes {
    pub fn of(s: &crate::exec::Session, ignore: bool) -> Writes {
        Writes { ignore, lax: s.lax, modes: s.modes, insert: false, single: false, row: 0 }
    }

    /// The writes of an INSERT (`single`: of one row of VALUES).
    pub fn inserting(s: &crate::exec::Session, ignore: bool, single: bool) -> Writes {
        Writes { insert: true, single, ..Writes::of(s, ignore) }
    }
}

/// Column (qualifier, name) to its text mode.
pub type ModeFn = std::sync::Arc<dyn Fn(Option<&str>, &str) -> Option<TextMode> + Send + Sync>;

/// Column (qualifier, name) to its type: for a row further out, whose
/// values a subquery takes as literals (query::bind_outer).
pub type KindFn = std::sync::Arc<dyn Fn(Option<&str>, &str) -> Option<crate::value::Kind> + Send + Sync>;

/// Column (qualifier, name): is its collation an explicit one (a derived
/// table's or WITH query's column made of `x COLLATE c`)? It decides as
/// a COLLATE does (P192).
pub type ExplicitFn = std::sync::Arc<dyn Fn(Option<&str>, &str) -> bool + Send + Sync>;

/// The mark, in a held table's comment, of the columns whose collation is
/// explicit: "<mark>a,b".
pub const EXPLICIT_COLUMNS: &str = "\u{0}explicit:";

#[derive(Clone, Default)]
pub struct Modes(pub Option<ModeFn>, pub Option<KindFn>, pub Option<ExplicitFn>);

impl Modes {
    /// Is the column known to hold texts or bytes? (Then what looks like a
    /// marked time in it, zone.rs, is its user's.)
    fn is_text(&self, q: Option<&str>, n: &str) -> bool {
        // (An aggregate's argument was read without its mark.)
        q == Some("\u{1}agg") || self.1.as_ref().and_then(|f| f(q, n)).is_some_and(|k| matches!(k, Kind::Text { .. } | Kind::Bytes { .. } | Kind::Json))
    }
}

impl std::fmt::Debug for Modes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Modes(set)" } else { "Modes(none)" })
    }
}

/// Names no statement can call: the number of an ENUM's or SET's value, with
/// its members after it.
pub const ENUM_NUMBER: &str = "enum number";
pub const SET_NUMBER: &str = "set number";
/// A value of an ENUM or SET column of a row further out: (value, "enum"
/// or "set", members...). It is the value; ENUM_NUMBER reads its members.
pub const OF_MEMBERS: &str = "of members";
/// A TIME column of a row further out (its value, cast): compared as a
/// column is, which reads a text next to it as a time (MySQL).
pub const AS_COLUMN: &str = "as column";
/// A scalar subquery whose column has a binary collation: (subquery,
/// collation). It is the subquery's value, compared under that collation
/// as a column's would be (query::mark_subqueries). With a third argument it
/// is the text of a column of a row further out.
pub const OF_COLLATION: &str = "of collation";
/// A number of a row further out (its value), in an expression that makes a
/// text of it: no constant.
pub const OF_ROW: &str = "of row";
/// (text, character set): the bytes a text has in its character set, for
/// functions of bytes (HEX, LENGTH, MD5).
pub const IN_CHARSET: &str = "in character set";
/// The type _binary'x' is cast to: bytes, but a constant, which takes the
/// collation of what it meets.
pub const LITERAL_BYTES: &str = "binary ";
/// (text, collation): a constant with its character set, _utf8mb4'x'.
/// (A space in the name, as all of the parser's own: funcs::unknown.)
pub const INTRODUCED: &str = "introduced text";

/// The collation a comparison follows: that of a column on either side
/// (review of 1104ecb: `user = 'Alice'` on a utf8mb4_bin column matched
/// 'alice' too, so ALTER/DROP USER touched both accounts).
/// Two columns of different collations: MySQL's "Illegal mix of
/// collations" (review of 5eb7a31: taking the first column's made
/// `b.v = f.v` and `f.v = b.v` disagree).
pub(crate) fn mode_of(a: &Expr, b: &Expr, op: &str, ctx: &Ctx) -> Result<Option<TextMode>, String> {
    mode_all(&[a, b], op, ctx)
}

/// One collation for every column operand of an expression (all of an IN
/// list, both BETWEEN bounds), checked before any value is compared, so
/// neither the order of the operands nor an early match changes the
/// outcome (review of cb7b738).
pub(crate) fn mode_all(es: &[&Expr], op: &str, ctx: &Ctx) -> Result<Option<TextMode>, String> {
    // An explicit COLLATE decides; two different ones are an error.
    let explicit = |e: &Expr| match e {
        Expr::Func(n, _) => n == "collate",
        Expr::Col(q, n) => ctx.modes.2.as_ref().is_some_and(|f| f(q.as_deref(), n)),
        _ => false,
    };
    let mut named = es.iter().filter_map(|e| if explicit(e) { expr_mode(e, ctx) } else { None });
    if let Some(m) = named.next() {
        return match named.find(|x| *x != m) {
            Some(x) => Err(format!("Illegal mix of collations ({}) and ({}) for operation '{}'", m.collation(), x.collation(), op)),
            None => Ok(Some(m)),
        };
    }
    let f = mode_by(ctx);
    let mut got: Option<TextMode> = None;
    for e in es {
        if let Some(m) = column_mode(e, &f) {
            {
                match got {
                    // A binary collation decides over another; of two, the
                    // one without padding (a BINARY or VARBINARY against a
                    // _bin column compares bytes: P186, 'a ' <> 'a').
                    Some(TextMode::Exact { pad: true }) if m == (TextMode::Exact { pad: false }) => got = Some(m),
                    Some(g) if g.is_bin() => {}
                    Some(_) if m.is_bin() => got = Some(m),
                    Some(g) if g != m => return Err(format!("Illegal mix of collations ({}) and ({}) for operation '{}'", g.collation(), m.collation(), op)),
                    _ => got = Some(m),
                }
            }
        }
    }
    // A text from JSON is exact, but among columns theirs decides.
    Ok(got.or_else(|| es.iter().find(|e| json_text(e)).and_then(|e| expr_mode(e, ctx))))
}

/// The same where two collations are no error (INSTR, FIELD): the first
/// text's is taken.
fn mode_first(es: &[&Expr], op: &str, ctx: &Ctx) -> Result<Option<TextMode>, String> {
    let explicit: Vec<&Expr> = es.iter().filter(|e| matches!(e, Expr::Func(n, _) if n == "collate")).copied().collect();
    if !explicit.is_empty() {
        return mode_all(&explicit, op, ctx);
    }
    Ok(es.iter().find_map(|e| expr_mode(e, ctx)))
}

fn mode_by(ctx: &Ctx) -> impl Fn(Option<&str>, &str) -> Option<TextMode> + '_ {
    |q, n| ctx.modes.0.as_ref().and_then(|f| f(q, n))
}

/// Functions whose text is made of their arguments', and keeps the
/// collation of the columns among them.
pub(crate) const OF_ARGS: &[&str] = &[
    "concat", "concat_ws", "upper", "lower", "ucase", "lcase", "trim", "ltrim", "rtrim", "substring", "substr", "mid", "substring_index", "left", "right", "replace", "insert", "lpad", "rpad", "repeat", "reverse", "coalesce",
    "ifnull", "greatest", "least", "min", "max", "any_value", "group_concat",
    // (Review of 62b5950: REGEXP_REPLACE(v_bin, 'A', 'A') = 'a' was 1.)
    "regexp_replace", "regexp_substr", "elt",
];

/// Functions that take their arguments as texts.
pub(crate) const OF_TEXT: &[&str] = &["concat", "concat_ws", "upper", "lower", "ucase", "lcase", "trim", "ltrim", "rtrim", "substring", "substr", "mid", "left", "right", "replace", "lpad", "rpad", "repeat", "reverse", "length", "char_length", "group_concat"];

/// The collation of the columns a text is made of, a binary one before
/// another (UPPER(name), COALESCE(name, '-')).
fn column_mode(e: &Expr, f: &dyn Fn(Option<&str>, &str) -> Option<TextMode>) -> Option<TextMode> {
    let e = crate::query::about::column(e);
    let of = |es: &mut dyn Iterator<Item = &Expr>| {
        let mut got = None;
        for m in es.filter_map(|e| column_mode(e, f)) {
            if m.is_bin() {
                return Some(m);
            }
            got = got.or(Some(m));
        }
        got
    };
    match e {
        Expr::Col(q, n) => f(q.as_deref(), n),
        Expr::Func(n, a) if n == "collate" => match a.get(1) {
            Some(Expr::Lit(Lit::Str(c))) => Some(TextMode::from_collation(c)),
            _ => None,
        },
        // BINARY x and CAST(x AS BINARY): byte by byte.
        Expr::Cast { ty, .. } if ty == LITERAL_BYTES => None,
        Expr::Cast { ty, .. } if ty.starts_with(crate::query::about::VARIABLE) => Some(TextMode::from_collation(&ty[crate::query::about::VARIABLE.len()..])),
        Expr::Cast { ty, .. } if ty.split('(').next().is_some_and(|h| h.trim() == "binary") => Some(TextMode::Exact { pad: false }),
        Expr::Func(n, a) if n == OF_COLLATION => match a.get(1) {
            Some(Expr::Lit(Lit::Str(c))) => Some(TextMode::from_collation(c)),
            _ => None,
        },
        Expr::Func(n, a) if n == "nullif" || n == rows::ESCAPED => of(&mut a.iter().take(1)),
        Expr::Func(n, a) if n == "if" => of(&mut a.iter().skip(1)),
        Expr::Func(n, a) if OF_ARGS.contains(&n.as_str()) => of(&mut a.iter()),
        Expr::Case { arms, otherwise, .. } => of(&mut arms.iter().map(|(_, v)| v).chain(otherwise.as_deref())),
        _ => None,
    }
}

/// The collation an expression compares under: that of the columns it is
/// made of; None for anything else (literals), which compares folded.
pub fn expr_mode(e: &Expr, ctx: &Ctx) -> Option<TextMode> {
    // (utf8mb4_0900_bin; the other JSON functions give utf8mb4_bin.)
    column_mode(e, &mode_by(ctx)).or_else(|| json_text(e).then(|| TextMode::Exact { pad: !matches!(e, Expr::Func(n, _) if n == "json_value") }))
}

/// Does it compare exactly whatever column it meets (a _bin collation)?
pub fn always_exact(e: &Expr, ctx: &Ctx) -> bool {
    !json_text(e) && expr_mode(e, ctx).is_some_and(TextMode::is_bin)
}

/// Does a key of a column of `kind` find the rows for which it compares with
/// the others of `es` (it is one of them)? Only under its own collation; an
/// equality of the bytes also finds them by a key of weights.
pub(crate) fn serves(kind: &Kind, es: &[&Expr], equal: bool, ctx: &Ctx) -> bool {
    let own = match kind {
        Kind::Text { mode, .. } => *mode,
        Kind::Bytes { .. } => TextMode::Exact { pad: false },
        _ => return true,
    };
    match mode_all(es, "=", ctx) {
        Ok(Some(m)) => m == own || equal && matches!(m, TextMode::Exact { pad } if !pad || own.pads()),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// Is this a text that comes from JSON? Those compare exactly (MySQL gives
/// them utf8mb4_bin), but not with a column, whose collation decides.
pub(crate) fn json_text(e: &Expr) -> bool {
    let sub = |e: &Expr| json_text(e);
    match e {
        Expr::Json { .. } => true,
        Expr::Func(n, a) => match n.as_str() {
            "json_value" => true,
            "json_unquote" | "json_extract" | crate::jsonfn::AS_JSON | crate::jsonfn::JSON_TEXT => !matches!(a.first(), Some(Expr::Lit(_))),
            "concat" | "concat_ws" | "upper" | "lower" | "ucase" | "lcase" | "trim" | "ltrim" | "rtrim" | "substring" | "substr" | "left" | "right" | "replace" | "coalesce" | "ifnull" | "nullif" | "min" | "max" | "any_value" => a.iter().any(sub),
            "if" => a.iter().skip(1).any(sub),
            _ => false,
        },
        Expr::Case { arms, otherwise, .. } => arms.iter().map(|(_, v)| v).chain(otherwise.as_deref()).any(sub),
        _ => false,
    }
}

/// A text value as the key it groups and deduplicates under: equal keys =
/// equal under the collation (None: folded, trailing spaces ignored).
pub fn text_key(t: &str, mode: Option<TextMode>) -> String {
    mode.unwrap_or_else(crate::rare::texts).form(t)
}

/// `compare` under a collation: exact (code points) or folded, with or
/// without trailing-space padding. Numbers and NULLs as `compare`.
pub fn compare_in(a: &Value, b: &Value, mode: Option<TextMode>) -> Option<Ordering> {
    if matches!(a, Value::Json(_)) || matches!(b, Value::Json(_)) {
        return crate::jsonfn::compare(a, b);
    }
    let Some(mode) = mode else { return compare(a, b) };
    if a.is_null() || b.is_null() || is_numeric(a) || is_numeric(b) {
        return compare(a, b);
    }
    if let (Value::Text(x), Value::Text(y)) = (a, b) {
        return Some(mode.compare(x, y));
    }
    if let Some(o) = crate::binfn::compare(a, b, Some(mode)) {
        return Some(o);
    }
    Some(mode.compare(&text_of(a)?, &text_of(b)?))
}

impl Ctx {
    pub fn new(unix_micros: u64, seed: u64) -> Ctx {
        let mut c = Ctx { now: format_utc(unix_micros), rng: seed | 1, ..Ctx::default() };
        c.more.serial = crate::funcs::next_serial();
        c
    }
    /// Of a look at a statement before it runs (which plan, which thread):
    /// the clock is now, so that NOW(3) in a condition can be worked out
    /// (P315: it was "", and the server stopped), and nothing is kept
    /// for the statement (serial 0).
    pub fn looking(modes: Modes) -> Ctx {
        let micros = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
        Ctx { now: format_utc(micros), rng: 1, modes, ..Ctx::default() }
    }
    /// A new row's hidden id (a table without a primary key): the
    /// statement's time, a random part drawn once for the statement, the
    /// row's number in it. Rows of a statement keep the order they were
    /// written in, and those of statements at different times too; the
    /// id is the same on every node (time and seed come with the entry).
    pub fn hidden_row_id(&mut self, row: usize) -> Vec<u8> {
        let salt = match self.row_salt {
            Some(s) => s,
            None => {
                let s = self.next();
                self.row_salt = Some(s);
                s
            }
        };
        let mut id: Vec<u8> = self.wall.as_ref().unwrap_or(&self.now).bytes().filter(u8::is_ascii_digit).collect();
        id.extend_from_slice(&salt.to_be_bytes());
        id.extend_from_slice(&((self.body.this << 32) + row as u64).to_be_bytes());
        id
    }
    fn next(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
    pub fn uuid(&mut self) -> String {
        let a = self.next();
        let b = self.next();
        let a = (a & 0xffff_ffff_ffff_0fff) | 0x4000; // version 4
        let b = (b & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000;
        format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", a >> 32, (a >> 16) & 0xffff, a & 0xffff, b >> 48, b & 0xffff_ffff_ffff)
    }
    fn divided(&self, by_zero: bool) {
        self.invalid(by_zero, 1);
    }
    fn invalid(&self, is: bool, what: u8) {
        if !is {
            return;
        }
        match &self.div0 {
            Some(f) => f.store(what, std::sync::atomic::Ordering::Relaxed),
            None if what == 1 && self.more.quiet_division => {}
            None if what == 1 => self.more.warn(1365, "Division by 0"),
            None => self.more.warn(3020, "Invalid argument for logarithm"),
        }
    }
    /// CURRENT_TIMESTAMP at the column's precision.
    pub fn now_at(&self, fsp: u8) -> String {
        if fsp == 0 {
            self.now[..19].to_string()
        } else {
            self.now[..20 + fsp as usize].to_string()
        }
    }
}

pub fn format_utc(unix_micros: u64) -> String {
    let secs = (unix_micros / 1_000_000) as i64;
    let micros = unix_micros % 1_000_000;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    if !(0..=9999).contains(&y) {
        return format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06}", y, m, d, sod / 3600, sod / 60 % 60, sod % 60, micros);
    }
    // (By hand: every statement asks for it.)
    let mut out = *b"0000-00-00 00:00:00.000000";
    let mut put = |at: std::ops::Range<usize>, mut n: u64| for b in out[at].iter_mut().rev() {
        *b = b'0' + (n % 10) as u8;
        n /= 10;
    };
    let sod = sod as u64;
    put(0..4, y as u64);
    put(5..7, m as u64);
    put(8..10, d as u64);
    put(11..13, sod / 3600);
    put(14..16, sod / 60 % 60);
    put(17..19, sod % 60);
    put(20..26, micros);
    String::from_utf8_lossy(&out).into_owned()
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
        }
    }
    !c
}

pub fn lit_value(l: &Lit) -> Value {
    match l {
        Lit::Null => Value::Null,
        Lit::Bool(b) => Value::Int(*b as i64),
        // (Read only for its type: `params::infer`.)
        Lit::Param(_) => Value::Null,
        Lit::Num(n) if n.starts_with("0x") || n.starts_with("0X") => {
            // mysqldump --hex-blob: binary data as 0x... literals.
            let h = &n[2..];
            Value::Bytes((0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect())
        }
        Lit::Num(n) => parse_number(n).or_else(|| n.parse().ok().map(Value::Float)).unwrap_or_else(|| Value::Text(n.clone())),
        Lit::Str(s) => Value::Text(s.clone()),
    }
}

pub(crate) fn truth(v: &Value) -> Option<bool> {
    match v {
        Value::Null => None,
        other => Some(as_float(other).unwrap_or(0.0) != 0.0),
    }
}

fn boolv(b: Option<bool>) -> Value {
    match b {
        None => Value::Null,
        Some(b) => Value::Int(b as i64),
    }
}

/// An integer or decimal as (digits, scale); None for anything else.
fn exact(v: &Value) -> Option<(i128, u8)> {
    match v {
        Value::Int(i) => Some((*i as i128, 0)),
        Value::UInt(u) => Some((*u as i128, 0)),
        Value::Dec(x, s) => Some((*x, *s)),
        _ => None,
    }
}

pub(crate) fn is_numeric(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) | Value::Float(_))
}

/// SQL comparison; text compares folded (most the reference application text is case-insensitive).
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    if a.is_null() || b.is_null() {
        return None;
    }
    if matches!(a, Value::Json(_)) || matches!(b, Value::Json(_)) {
        return crate::jsonfn::compare(a, b);
    }
    let int = |v: &Value| matches!(v, Value::Int(_) | Value::UInt(_));
    if int(a) && int(b) {
        return Some(a.as_i128()?.cmp(&b.as_i128()?));
    }
    // Integers and decimals compare exactly, at the larger scale (review
    // of 93887c0: through f64, DECIMAL 9007199254740992 equalled the
    // integer ...993 on a full scan while the index told them apart).
    if let (Some((x, xs)), Some((y, ys))) = (exact(a), exact(b)) {
        let s = xs.max(ys);
        let up = |v: i128, from: u8| 10i128.checked_pow((s - from) as u32).and_then(|m| v.checked_mul(m));
        if let (Some(x), Some(y)) = (up(x, xs), up(y, ys)) {
            return Some(x.cmp(&y));
        }
    }
    if let (Some(x), Some(y)) = (Num::of(a), Num::of(b)) {
        return Some(x.compare(&y));
    }
    if is_numeric(a) || is_numeric(b) {
        return as_float(a)?.partial_cmp(&as_float(b)?);
    }
    if let Some(o) = crate::binfn::compare(a, b, None) {
        return Some(o);
    }
    let (x, y) = (text_of(a)?, text_of(b)?);
    Some(crate::rare::texts().compare(&x, &y))
}

/// `to_text` without a copy of a text.
fn text_of(v: &Value) -> Option<std::borrow::Cow<'_, str>> {
    match v {
        Value::Text(t) => Some(t.as_str().into()),
        v => v.to_text().map(Into::into),
    }
}

fn divides(op: &str, a: &Value, b: &Value) -> bool {
    matches!(op, "/" | "%" | "div" | "mod") && !a.is_null() && !b.is_null()
}

fn range(kind: &str, op: &str, a: &Value, b: &Value) -> String {
    format!("{} value is out of range in '({} {} {})'", kind, a.to_text().unwrap_or_default(), op, b.to_text().unwrap_or_default())
}

pub fn arith(op: &str, a: Value, b: Value) -> Result<Value, String> {
    if a.is_null() || b.is_null() {
        return Ok(Value::Null);
    }
    let ints = |v: &Value| matches!(v, Value::Int(_) | Value::UInt(_));
    if ints(&a) && ints(&b) && op != "/" {
        let (x, y) = (a.as_i128().unwrap(), b.as_i128().unwrap());
        // Unsigned if either side is (% : the left), and then not negative.
        let mut unsigned = matches!(a, Value::UInt(_)) || matches!(b, Value::UInt(_));
        let r = match op {
            "+" => x + y,
            "-" => x - y,
            // (Two 64-bit numbers: 128 bits hold any product but -2^63 * 2^64.)
            "*" => x.checked_mul(y).ok_or_else(|| range("BIGINT", op, &a, &b))?,
            "div" | "%" | "mod" if y == 0 => return Ok(Value::Null),
            "div" => x / y,
            "%" | "mod" => {
                unsigned = matches!(a, Value::UInt(_));
                x % y
            }
            _ => return Err(format!("unknown operator {}", op)),
        };
        return match unsigned {
            true => u64::try_from(r).map(Value::UInt).map_err(|_| range("BIGINT UNSIGNED", op, &a, &b)),
            false => i64::try_from(r).map(Value::Int).map_err(|_| range("BIGINT", op, &a, &b)),
        };
    }
    if let (Some(x), Some(y)) = (exact(&a), exact(&b)) {
        if let Some(v) = exact_arith(op, x, y) {
            return Ok(v);
        }
    }
    if let (Some(x), Some(y)) = (Num::of(&a), Num::of(&b)) {
        return big_arith(op, &x, &y).ok_or_else(|| range(if op == "div" { "BIGINT" } else { "DECIMAL" }, op, &a, &b));
    }
    let (x, y) = (as_float(&a).ok_or("not a number")?, as_float(&b).ok_or("not a number")?);
    if matches!(op, "/" | "div" | "%" | "mod") && y == 0.0 {
        return Ok(Value::Null);
    }
    let r = match op {
        "+" => x + y,
        "-" => x - y,
        "*" => x * y,
        "/" => x / y,
        "div" => {
            // (By the digits they show, as MySQL: 0.7e0 DIV 0.1 is 7.)
            let shown = |f: f64| parse_number(&f.to_string()).and_then(|v| exact(&v));
            if let Some(v) = shown(x).zip(shown(y)).and_then(|(x, y)| exact_arith(op, x, y)) {
                return Ok(v);
            }
            let r = (x / y).trunc();
            if r.abs() >= 9.3e18 {
                return Err(range("BIGINT", op, &a, &b));
            }
            return Ok(Value::Int(r as i64));
        }
        "%" | "mod" => x % y,
        _ => return Err(format!("unknown operator {}", op)),
    };
    if r.is_infinite() && x.is_finite() && y.is_finite() {
        return Err(range("DOUBLE", op, &a, &b));
    }
    Ok(Value::Float(r))
}

/// Arithmetic on integers and decimals; None where an i128 does not hold
/// the result with all the digits MySQL has (`big_arith`).
fn exact_arith(op: &str, (x, xs): (i128, u8), (y, ys): (i128, u8)) -> Option<Value> {
    let up = |v: i128, by: u8| 10i128.checked_pow(u32::from(by)).and_then(|m| v.checked_mul(m));
    if matches!(op, "/" | "div" | "%" | "mod") && y == 0 {
        return Some(Value::Null);
    }
    match op {
        "*" if xs + ys <= 36 => Some(Value::Dec(x.checked_mul(y).and_then(small)?, xs + ys)),
        "*" => None,
        // MySQL divides in groups of nine digits and keeps them all: 1/3 is
        // 0.333333333 to go on with ((1/3)*3 = 1.0000) and shows as 0.3333.
        "/" => {
            let words = |s: u8| s.div_ceil(9) * 9;
            let more = crate::rare::div().saturating_sub(words(xs) - xs + words(ys) - ys);
            let s = words(words(xs) + words(ys) + more);
            // x/10^xs / (y/10^ys) at scale s
            if s > 36 { None } else { Some(Value::Dec(up(x, s + ys - xs)? / y, s)) }
        }
        _ => {
            let s = xs.max(ys);
            if s > 36 {
                return None;
            }
            let (x, y) = (up(x, s - xs)?, up(y, s - ys)?);
            Some(match op {
                "+" => Value::Dec(x.checked_add(y).and_then(small)?, s),
                "-" => Value::Dec(x.checked_sub(y).and_then(small)?, s),
                "div" => Value::Int(i64::try_from(x / y).ok()?),
                "%" | "mod" => Value::Dec(x % y, s),
                _ => return None,
            })
        }
    }
}

/// The same with MySQL's 81 digits; None where those do not hold it.
fn big_arith(op: &str, x: &Num, y: &Num) -> Option<Value> {
    if matches!(op, "/" | "div" | "%" | "mod") && y.is_zero() {
        return Some(Value::Null);
    }
    Some(match op {
        "+" => x.plus(y)?.value(),
        "-" => x.plus(&y.minus())?.value(),
        "*" => x.times(y)?.value(),
        "/" => x.over(y)?.value(),
        "div" => Value::Int(i64::try_from(x.over(y)?.round(0, true)?.to_i128()).ok()?),
        "%" | "mod" => x.rest(y)?.value(),
        _ => return None,
    })
}

/// ROUND and TRUNCATE of a large decimal.
fn rounded_big(n: &Num, places: i32, cut: bool) -> Result<Value, String> {
    if places >= i32::from(n.places()) {
        return Ok(Value::Big(Box::new(*n)));
    }
    n.round(places, cut).map(Num::value).ok_or_else(|| format!("DECIMAL value is out of range in '{}({}, {})'", if cut { "truncate" } else { "round" }, n.text(), places))
}

pub(crate) fn like(text: &str, pat: &str, mode: TextMode) -> bool {
    // % = any run, _ = one character, \ escapes; the others by the
    // collation, each by itself. The text is read only as far as it takes
    // (folded whole first, 'y%' over 130 texts of 4 MiB took 4 s: P207).
    let p: Vec<char> = pat.chars().collect();
    match mode {
        TextMode::Exact { .. } => like_chars(text.chars(), &p, |a, b| a == b),
        TextMode::Folded(c) => like_chars(text.chars(), &p, |a, b| c.same(a, b)),
    }
}

fn like_chars(mut t: std::str::Chars<'_>, p: &[char], same: impl Fn(char, char) -> bool) -> bool {
    // A loop, not recursion: a text can be megabytes long. On a mismatch
    // only the last % takes one more character (an earlier one never needs to).
    let (mut j, mut any) = (0, None);
    loop {
        if p.get(j) == Some(&'%') {
            j += 1;
            if j == p.len() {
                return true;
            }
            any = Some((t.clone(), j));
            continue;
        }
        let mut next = t.clone();
        let Some(c) = next.next() else { return j == p.len() };
        let used = match p.get(j) {
            Some('_') => 1,
            Some('\\') if j + 1 < p.len() => 2 * usize::from(same(c, p[j + 1])),
            Some(x) => usize::from(same(c, *x)),
            None => 0,
        };
        if used > 0 {
            (t, j) = (next, j + used);
        } else if let Some((from, after)) = &mut any {
            // From the next place at which what follows the % can begin.
            from.next();
            let first = Some(p[*after]).filter(|c| !matches!(c, '_' | '\\' | '%'));
            if let Some(first) = first {
                let mut ahead = from.clone();
                loop {
                    match ahead.next() {
                        None => return false,
                        Some(c) if same(c, first) => break,
                        _ => from.clone_from(&ahead),
                    }
                }
            }
            (t, j) = (from.clone(), *after);
        } else {
            return false;
        }
    }
}

/// Runs a subquery for `eval`: (select, the outer row, exists-only) ->
/// (column count, rows). Installed by the query layer for one statement
/// (it needs the catalog and the reader, which expressions do not carry).
pub type SubRunner<'a> = dyn Fn(&crate::ast::Select, &dyn Fn(Option<&str>, &str) -> Option<Value>, bool, &mut Ctx) -> Result<Rc<Answer>, String> + 'a;

thread_local! {
    static SUB: std::cell::Cell<Option<*const SubRunner<'static>>> = const { std::cell::Cell::new(None) };
}

/// Run `body` with `runner` answering the subqueries its expressions meet.
/// Nested statements install their own and the previous one comes back
/// when they end (also on unwind).
pub fn with_subqueries<R>(runner: &SubRunner<'_>, body: impl FnOnce() -> R) -> R {
    struct Restore(Option<*const SubRunner<'static>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SUB.with(|s| s.set(self.0));
        }
    }
    let p: *const SubRunner<'_> = runner;
    // SAFETY: the pointer is only used by run_sub on this thread while this
    // frame (which borrows `runner`) is alive: Restore puts the previous
    // value back before `runner` can be dropped.
    let p: *const SubRunner<'static> = unsafe { std::mem::transmute(p) };
    let _restore = Restore(SUB.with(|s| s.replace(Some(p))));
    body()
}

struct Watched {
    at: *const crate::ast::Select, // compared, never dereferenced
    value: Option<Value>,
    kind: Option<Kind>,
}

thread_local! {
    static WATCH: std::cell::RefCell<Vec<Watched>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Dates, clocks and strings all arrive as Value::Text. Save the actual
/// column type before the runner drops the result header. A cache hit
/// without a header can still supply a number.
pub(crate) fn scalar_kind(sel: &crate::ast::Select, kind: &Kind) {
    WATCH.with(|w| {
        if let Some(slot) = w.borrow_mut().iter_mut().find(|s| std::ptr::eq(s.at, sel)) {
            slot.kind = Some(kind.clone());
        }
    });
}

/// Let the normal evaluator reach the operands in its own order. Only a
/// result kept by the statement's subquery runner can narrow later reads.
pub(crate) fn observe<R>(operands: &[&Expr], read: impl FnOnce() -> R) -> (R, Option<Vec<(Value, Option<Kind>)>>) {
    struct Restore(Vec<Watched>);
    impl Drop for Restore {
        fn drop(&mut self) {
            WATCH.with(|w| w.replace(std::mem::take(&mut self.0)));
        }
    }
    let _restore = Restore(WATCH.with(|w| w.replace(operands.iter().map(|e| {
        let Expr::Subquery(sel) = e else { unreachable!() };
        Watched { at: sel.as_ref(), value: None, kind: None }
    }).collect())));
    let r = read();
    (r, WATCH.with(|w| w.borrow_mut().iter_mut().map(|s| Some((s.value.take()?, s.kind.take()))).collect()))
}

fn run_sub(sel: &crate::ast::Select, row: &dyn Fn(Option<&str>, &str) -> Option<Value>, exists: bool, ctx: &mut Ctx) -> Result<Rc<Answer>, String> {
    ctx.more.go_on()?;
    let Some(p) = SUB.with(|s| s.get()) else { return Err("subqueries are not supported here".into()) };
    // SAFETY: see with_subqueries; set only while the runner is borrowed.
    unsafe { (*p)(sel, row, exists, ctx) }
}

/// What a thread remembers of the expressions it worked out (`eval`):
/// slot by the node's address, of one statement (`Extra::serial`).
struct Seen {
    at: usize,
    serial: u64,
    /// None: seen once. Some(None): not steady. Some(Some): its value.
    steady: Option<Option<Box<(Expr, Value)>>>,
}

const SEEN_SLOTS: usize = 512;

thread_local! {
    static SEEN: std::cell::RefCell<Vec<Seen>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `e` of `row`. A part that reads no row and is the same all through the
/// statement (query::is_steady) is worked out once a thread, the second
/// time it is met: in a select list, CASE, UPDATE SET, a join's ON, a
/// filter for each row. Not where working it out fails, warns or divides
/// by 0: then each row says it, as before (MySQL warns for each row of a
/// select list too).
#[inline]
pub fn eval(e: &Expr, row: &dyn Fn(Option<&str>, &str) -> Option<Value>, ctx: &mut Ctx) -> Result<Value, String> {
    let col = |x: &Expr| matches!(x, Expr::Col(..));
    // (What surely reads the row, or is a value already, is not looked up.)
    let plain = match e {
        Expr::Lit(_) | Expr::Col(..) | Expr::Star | Expr::Subquery(_) | Expr::Exists(_) => true,
        Expr::Binary(_, a, b) => col(a) || col(b),
        Expr::Unary(_, a) | Expr::Cast { e: a, .. } | Expr::Json { e: a, .. } | Expr::Is { e: a, .. } => col(a),
        Expr::In { e: a, .. } | Expr::Between { e: a, .. } | Expr::Like { e: a, .. } => col(a),
        // A single row can evaluate many functions without another
        // block read. Include special forms and cached text values.
        Expr::Func(_, args) => {
            ctx.more.go_on()?;
            args.first().is_some_and(col)
        },
        _ => false,
    };
    if plain || ctx.more.serial == 0 {
        return eval_here(e, row, ctx);
    }
    eval_seen(e, row, ctx)
}

#[inline(never)]
fn eval_seen(e: &Expr, row: &dyn Fn(Option<&str>, &str) -> Option<Value>, ctx: &mut Ctx) -> Result<Value, String> {
    let serial = ctx.more.serial;
    let at = e as *const Expr as usize;
    let slot = (at >> 4) % SEEN_SLOTS;
    // 0: new here, 1: seen once, 2: not steady, 3: steady (and the value).
    let (state, value) = SEEN.with_borrow_mut(|seen| {
        if seen.is_empty() {
            seen.extend((0..SEEN_SLOTS).map(|_| Seen { at: 0, serial: 0, steady: None }));
        }
        let s = &mut seen[slot];
        if s.at != at || s.serial != serial {
            *s = Seen { at, serial, steady: None };
            return (0, None);
        }
        match &s.steady {
            None => (1, None),
            Some(None) => (2, None),
            // (The same address, and the same expression: not another one
            // made where a dropped one was.)
            Some(Some(b)) if b.0 == *e => (3, Some(b.1.clone())),
            Some(Some(_)) => {
                *s = Seen { at, serial, steady: None };
                (0, None)
            }
        }
    });
    match state {
        3 => return Ok(value.expect("kept")),
        0 | 2 => return eval_here(e, row, ctx),
        _ => {}
    }
    if !crate::query::is_steady(e) {
        SEEN.with_borrow_mut(|seen| seen[slot].steady = Some(None));
        return eval_here(e, row, ctx);
    }
    let before = ctx.more.warned();
    let divided = ctx.div0.as_ref().map(|d| d.load(std::sync::atomic::Ordering::Relaxed));
    let v = eval_here(e, row, ctx);
    let said = ctx.more.warned();
    let clean = said.n == 0 && v.is_ok() && ctx.div0.as_ref().map(|d| d.load(std::sync::atomic::Ordering::Relaxed)) == divided;
    ctx.more.put_warned(before);
    for w in said.list {
        ctx.more.warn_at(w.level, w.code, w.text);
    }
    let keep = match (&v, clean) {
        (Ok(v), true) => Some(Box::new((e.clone(), v.clone()))),
        _ => None,
    };
    SEEN.with_borrow_mut(|seen| {
        let s = &mut seen[slot];
        if s.at == at && s.serial == serial {
            s.steady = Some(keep);
        }
    });
    v
}

fn check_double(v: &Value, fixed: bool, ctx: &Ctx) {
    if let Some(t) = crate::warn::not_a_number(v, false) {
        let text = format!("Truncated incorrect DOUBLE value: '{}'", t);
        if fixed {
            ctx.more.warn_ahead(crate::warn::Warning { level: crate::warn::Level::Warning, code: 1292, text });
        } else {
            ctx.more.warn(1292, text);
        }
    }
}
/// A temporal member of an otherwise numeric IN. Compare the probe
/// as a moment here, keeping its original digits for numeric members.
pub(crate) const IN_MOMENT: &str = "\u{1}moment in list";

/// `e IN (list)`, each item worked out and compared in turn.
fn eval_in(e: &Expr, list: &[Expr], not: bool, row: &dyn Fn(Option<&str>, &str) -> Option<Value>, ctx: &mut Ctx) -> Result<Value, String> {
    let ev = |x: &Expr, ctx: &mut Ctx| eval(x, row, ctx);
    // Collations first: a mix is refused whatever the values are.
    let all: Vec<&Expr> = std::iter::once(e).chain(list.iter()).collect();
    let m = mode_all(&all, "IN", ctx)?;
    let mut pending = matches!(e, Expr::Func(n, _) if n == READ_IN_LIST);
    let mixed = matches!(e, Expr::Func(n, _) if n == JSON_IN_LIST);
    let v = ev(e, ctx)?;
    if v.is_null() {
        // With a row-dependent clock list only a match skips later
        // conversion errors. NULL cannot match, even against NULL.
        // A calendar field also reads deferred text on a miss.
        for item in list {
            if matches!(item, Expr::Func(n, a) if n == crate::dates::FIT
                && matches!(a.last(), Some(Expr::Lit(Lit::Str(how))) if how == crate::dates::RANGE_TEXT)) {
                ev(item, ctx)?;
            }
        }
        // Check just the deferred clock literals of a strict write.
        if matches!(e, Expr::Func(n, _) if n == crate::dates::TIME_US) {
            for item in list {
                if matches!(item, Expr::Func(n, a) if n == crate::dates::TIME_US
                    && matches!(a.as_slice(), [Expr::Lit(_), Expr::Lit(Lit::Str(how))] if how == crate::dates::STRICT_CLOCK)) {
                    ev(item, ctx)?;
                }
            }
        }
        return Ok(Value::Null);
    }
    let mut saw_null = false;
    let mut moment = None;
    for item in list {
        if let Expr::Func(n, args) = item {
            if n == IN_MOMENT && args.len() == 1 {
                let w = ev(&args[0], ctx)?;
                // The numeric probe still represents a stored day, including
                // a partial one. Compare its calendar parts with date members.
                let key = moment.get_or_insert_with(|| crate::dates::fit(&v, Some(6))
                    .or_else(|| crate::dates::partial_day(&v.to_text()?, Some(6))));
                if w.is_null() { saw_null = true; }
                else if key.is_some() && *key == w.to_text() { return Ok(Value::Int(!not as i64)); }
                continue;
            }
        }
        let mut w = ev(item, ctx)?;
        if pending && is_numeric(&w) {
            pending = false;
            check_double(&v, false, ctx);
        }
        let read;
        let probe = if !mixed {
            &v
        } else if is_numeric(&w) && !crate::binfn::is_hex(item) {
            check_double(&v, false, ctx);
            read = func(JSON_DOUBLE, vec![v.clone()], ctx)?;
            &read
        } else {
            read = v.to_text().map_or(Value::Null, Value::Text);
            &read
        };
        if is_numeric(probe) {
            crate::binfn::as_number(item, &mut w);
        }
        match compare_in(probe, &w, m) {
            Some(Ordering::Equal) => return Ok(Value::Int(!not as i64)),
            None => saw_null = true,
            _ => {}
        }
    }
    Ok(if saw_null { Value::Null } else { Value::Int(not as i64) })
}

/// A long IN list of literals, as a statement compares with it: its
/// values, how text compares, and the whole numbers sorted.
struct InList {
    e: Expr,
    list: Vec<Expr>,
    mode: Option<TextMode>,
    vals: Vec<Value>,
    ints: Option<Vec<i64>>,
}

const IN_SLOTS: usize = 64;

thread_local! {
    static IN_LISTS: std::cell::RefCell<Vec<Option<(usize, u64, Rc<InList>)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The list of `e IN (list)` made ready once for the statement, on this
/// thread (None: as before, for a mode that is an error or warns).
fn in_list(e: &Expr, list: &[Expr], ctx: &mut Ctx) -> Result<Option<Rc<InList>>, String> {
    let (at, serial) = (list.as_ptr() as usize, ctx.more.serial);
    let slot = (at >> 4) % IN_SLOTS;
    let found = IN_LISTS.with_borrow_mut(|l| {
        if l.is_empty() {
            l.resize(IN_SLOTS, None);
        }
        // (The same list, not another one made where a dropped one was.)
        match &l[slot] {
            Some((a, s, p)) if *a == at && *s == serial && p.list == list && p.e == *e => Some(p.clone()),
            _ => None,
        }
    });
    if found.is_some() {
        return Ok(found);
    }
    let all: Vec<&Expr> = std::iter::once(e).chain(list.iter()).collect();
    let before = ctx.more.warned();
    let mode = mode_all(&all, "IN", ctx);
    let said = ctx.more.warned();
    ctx.more.put_warned(before);
    // (One that warns, or fails, is worked out for each row as before.)
    let Ok(mode) = mode.map_err(|_| ()).and_then(|m| if said.n > 0 { Err(()) } else { Ok(m) }) else { return Ok(None) };
    let vals: Vec<Value> = list.iter().map(|x| if let Expr::Lit(l) = x { lit_value(l) } else { Value::Null }).collect();
    let ints = vals.iter().map(|v| if let Value::Int(i) = v { Some(*i) } else { None }).collect::<Option<Vec<i64>>>().map(|mut v| {
        v.sort_unstable();
        v
    });
    let p = Rc::new(InList { e: e.clone(), list: list.to_vec(), mode, vals, ints });
    IN_LISTS.with_borrow_mut(|l| l[slot] = Some((at, serial, p.clone())));
    Ok(Some(p))
}

fn eval_here(e: &Expr, row: &dyn Fn(Option<&str>, &str) -> Option<Value>, ctx: &mut Ctx) -> Result<Value, String> {
    let ev = |x: &Expr, ctx: &mut Ctx| eval(x, row, ctx);
    let (mut e, mut both_ends) = (e, false);
    while let Expr::Func(n, a) = e {
        if n != BOTH_ENDS {
            break;
        }
        (e, both_ends) = (&a[0], true);
    }
    if let (true, Expr::Func(f, a)) = (crate::zone::named(), e) {
        // (Of a column it is the moment that counts, not what the clock says.)
        match &a[..] {
            [Expr::Col(q, n)] if f == crate::zone::MOMENT => return Ok(crate::zone::moment_of(q.as_deref(), n, row).unwrap_or(Value::Null)),
            [Expr::Col(q, n)] if f == "unix_timestamp" && crate::zone::is_second(q.as_deref(), n, row) && !ctx.modes.is_text(q.as_deref(), n) => {
                return func(crate::dates::UNIX_OF_UTC, crate::zone::moment_of(q.as_deref(), n, row).into_iter().collect(), ctx);
            }
            [x] if f == crate::zone::MOMENT => return ev(x, ctx).map(|v| crate::zone::moment_as(x, v)),
            [x] if f == "unix_timestamp" && crate::zone::is_moment(x) => return func(crate::dates::UNIX_OF_UTC, vec![crate::zone::moment_as(x, Value::Null)], ctx),
            [a, b] if f == crate::zone::SAME => return Ok(boolv(Some(crate::zone::same(a, b, row)))),
            _ => {}
        }
    }
    Ok(match e {
        Expr::Subquery(sel) if rows::place(sel).is_some() => rows::value_at(rows::place(sel).expect("checked"))?,
        Expr::Func(n, args) if n.starts_with('\u{1}') && crate::functions::called(e).is_some() => {
            // (Its marker is run as a subquery that is handed the arguments.)
            let given = args[1..].iter().map(|a| ev(a, ctx)).collect::<Result<Vec<Value>, String>>()?;
            let Expr::Subquery(marker) = &args[0] else { unreachable!("looked at above") };
            let got = run_sub(marker, &|_, n| given.get(n.parse::<usize>().ok()?).cloned(), false, ctx)?;
            got.rows.first().and_then(|r| r.first().cloned()).unwrap_or(Value::Null)
        }
        Expr::Func(n, args) if n == rows::ROWS => boolv(rows::tested(args, ctx, &|q, ctx| run_sub(q, row, false, ctx), &ev)?),
        Expr::Subquery(sel) => {
            let got = run_sub(sel, row, false, ctx)?;
            if got.cols != 1 {
                return Err(format!("Operand should contain 1 column(s), the subquery has {}", got.cols));
            }
            if got.rows.len() > 1 {
                return Err("Subquery returns more than 1 row".into());
            }
            let value = got.rows.first().and_then(|r| r.first().cloned()).unwrap_or(Value::Null);
            if got.kept {
                WATCH.with(|w| {
                    if let Some(slot) = w.borrow_mut().iter_mut().find(|s| std::ptr::eq(s.at, sel.as_ref())) {
                        slot.value = Some(value.clone());
                    }
                });
            }
            value
        }
        Expr::Exists(sel) => Value::Int(!run_sub(sel, row, true, ctx)?.rows.is_empty() as i64),
        Expr::In { e, list, not } if sub_list(list).is_some() => {
            // (The rows of a subquery, each as `query::as_dates` wants it.)
            let (sel, wrap) = sub_list(list).expect("checked");
            let got = run_sub(sel, row, false, ctx)?;
            if got.cols != 1 {
                return Err(format!("Operand should contain 1 column(s), the subquery has {}", got.cols));
            }
            if got.rows.is_empty() {
                // x IN (empty) is false and NOT IN true, even for a NULL x.
                return Ok(Value::Int(*not as i64));
            }
            let wrapped = |r: &Vec<Value>| of_row(&list[0], crate::query::value_lit(&r[0]));
            if got.kept {
                let m = mode_all(&[e.as_ref()], "IN", ctx)?;
                // (The rows are this subquery's: as they are, it need not be
                // named again, which was compared for each row outside.)
                let what = if wrap == 0 { &Expr::Star } else { &list[0] };
                let set = got.set(&[what], &[m], &mut |_| match wrap {
                    0 => Ok(From::Column(0)),
                    _ => got.rows.iter().map(|r| ev(&wrapped(r), ctx)).collect::<Result<_, _>>().map(From::Made),
                })?;
                if let Some(set) = set {
                    if let Some(r) = set.has(&got.rows, &[ev(e, ctx)?]) {
                        return Ok(boolv(r.map(|r| r != *not)));
                    }
                }
            }
            let lits: Vec<Expr> = got.rows.iter().map(wrapped).collect();
            return eval(&Expr::In { e: e.clone(), list: lits, not: *not }, row, ctx);
        }
        Expr::Lit(l) => lit_value(l),
        Expr::Col(q, n) => row(q.as_deref(), n).map(|v| if crate::zone::is_later(&v) && ctx.modes.is_text(q.as_deref(), n) { v } else { crate::zone::clock(v) }).ok_or_else(|| if n.starts_with('@') { format!("unknown column {}", n) } else { crate::query::unknown_column(q.as_deref(), n, "field list") })?,
        Expr::Keyword(k, p) => match k.as_str() {
            "UTC_TIMESTAMP" => Value::Text(crate::zone::utc_now(&ctx.now_at(p.unwrap_or(0) as u8))),
            "CURRENT_TIMESTAMP" | "NOW" | "LOCALTIME" | "LOCALTIMESTAMP" => Value::Text(ctx.now_at(p.unwrap_or(0) as u8)),
            "CURRENT_DATE" | "CURDATE" => Value::Text(ctx.now[..10].to_string()),
            "CURRENT_TIME" => Value::Text(ctx.now[11..19].to_string()),
            "DISTINCT" => return Err("DISTINCT is not valid here".into()),
            other => return Err(format!("unknown keyword {}", other)),
        },
        Expr::Unary(op, x) => {
            let v = ev(x, ctx)?;
            match *op {
                // (-u of an unsigned number is a signed one.)
                "-" if crate::binfn::is_hex(x) => crate::funcs::bits(&v).map_or(Value::Null, |n| Value::Float(-(n as f64))),
                "-" => match v {
                    Value::UInt(u) if u <= 1 << 63 => Value::Int((u as i64).wrapping_neg()),
                    Value::UInt(u) => return Err(format!("BIGINT value is out of range in '-({})'", u)),
                    v => {
                        if let Some(t) = crate::warn::not_a_number(&v, false) {
                            ctx.more.warn(1292, format!("Truncated incorrect DOUBLE value: '{}'", t));
                        }
                        arith("-", Value::Int(0), v)?
                    }
                },
                "not" => boolv(truth(&v).map(|b| !b)),
                "~" => match v {
                    Value::Bytes(b) if !matches!(**x, Expr::Lit(_)) => Value::Bytes(b.iter().map(|x| !x).collect()),
                    v => crate::funcs::bits(&v).map_or(Value::Null, |n| Value::UInt(!n)),
                },
                _ => return Err(format!("unknown operator {}", op)),
            }
        }
        Expr::Binary(op, a, b) => {
            match op.as_str() {
                "and" => {
                    let x = truth(&ev(a, ctx)?);
                    if x == Some(false) {
                        return Ok(Value::Int(0));
                    }
                    let y = truth(&ev(b, ctx)?);
                    return Ok(boolv(match (x, y) {
                        (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    }));
                }
                "or" => {
                    let x = truth(&ev(a, ctx)?);
                    if x == Some(true) {
                        return Ok(Value::Int(1));
                    }
                    let y = truth(&ev(b, ctx)?);
                    return Ok(boolv(match (x, y) {
                        (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    }));
                }
                "xor" => {
                    let (x, y) = (truth(&ev(a, ctx)?), truth(&ev(b, ctx)?));
                    return Ok(boolv(x.zip(y).map(|(x, y)| x != y)));
                }
                _ => {}
            }
            let (mut x, mut y) = (ev(a, ctx)?, ev(b, ctx)?);
            // (Next to a binary string a bit operator takes 0x0F for one: funcs::bitwise.)
            if (matches!(x, Value::Bytes(_)) || matches!(y, Value::Bytes(_))) && !matches!(op.as_str(), "|" | "&" | "^" | "<<" | ">>") {
                let maths = !matches!(op.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>" | "||");
                if maths || is_numeric(&y) {
                    crate::binfn::as_number(a, &mut x);
                }
                if maths || is_numeric(&x) {
                    crate::binfn::as_number(b, &mut y);
                }
            }
            let m = if matches!(op.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>") { mode_of(a, b, op, ctx)? } else { None };
            let compare = |x: &Value, y: &Value| compare_in(x, y, m);
            match op.as_str() {
                "=" => boolv(compare(&x, &y).map(|o| o == Ordering::Equal)),
                "<>" => boolv(compare(&x, &y).map(|o| o != Ordering::Equal)),
                "<" => boolv(compare(&x, &y).map(|o| o == Ordering::Less)),
                "<=" => boolv(compare(&x, &y).map(|o| o != Ordering::Greater)),
                ">" => boolv(compare(&x, &y).map(|o| o == Ordering::Greater)),
                ">=" => boolv(compare(&x, &y).map(|o| o != Ordering::Less)),
                "<=>" => Value::Int(match (x.is_null(), y.is_null()) {
                    (true, true) => 1,
                    (false, false) => (compare(&x, &y) == Some(Ordering::Equal)) as i64,
                    _ => 0,
                }),
                "|" | "&" | "^" | "<<" | ">>" => {
                    for t in [&x, &y].into_iter().filter(|v| matches!(v, Value::Text(_))).filter_map(|v| crate::warn::not_a_number(v, true)) {
                        ctx.more.warn(1292, format!("Truncated incorrect INTEGER value: '{}'", t));
                    }
                    crate::funcs::bitwise(op, &x, &y, (matches!(**a, Expr::Lit(_)), matches!(**b, Expr::Lit(_))))?
                }
                _ => {
                    let divides = divides(op, &x, &y);
                    for t in [&x, &y].into_iter().filter_map(|v| crate::warn::not_a_number(v, false)) {
                        ctx.more.warn(1292, format!("Truncated incorrect {} value: '{}'", if op == "div" { "DECIMAL" } else { "DOUBLE" }, t));
                    }
                    let r = arith(op, x, y)?;
                    ctx.divided(divides && r.is_null());
                    r
                }
            }
        }
        Expr::In { e, list, not } if list.len() > 4 && ctx.more.serial != 0 && list.iter().all(|x| matches!(x, Expr::Lit(_)) && !crate::binfn::is_hex(x)) => {
            let Some(p) = in_list(e, list, ctx)? else {
                return eval_in(e, list, *not, row, ctx);
            };
            let v = ev(e, ctx)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            if let (Value::Int(i), Some(ints)) = (&v, &p.ints) {
                return Ok(Value::Int((ints.binary_search(i).is_ok() != *not) as i64));
            }
            let mut saw_null = false;
            for w in &p.vals {
                match compare_in(&v, w, p.mode) {
                    Some(Ordering::Equal) => return Ok(Value::Int(!not as i64)),
                    None => saw_null = true,
                    _ => {}
                }
            }
            if saw_null {
                Value::Null
            } else {
                Value::Int(*not as i64)
            }
        }
        Expr::In { e, list, not } => return eval_in(e, list, *not, row, ctx),
        Expr::Between { e, lo, hi, not } => {
            // A text column read as a moment, or as a number alongside the
            // digits of a date. The known endpoint can rule out the row.
            let text_range = |missing: &Expr| {
                // For a missing date endpoint the other comparison can
                // still exclude the probe, including under NOT BETWEEN.
                if matches!(missing, Expr::Func(n, a) if n == crate::dates::FIT
                    && (matches!(a.first(), Some(Expr::Lit(Lit::Null)))
                        // A parameter that failed conversion still has
                        // a comparison on the opposite side.
                        || matches!(a.first(), Some(Expr::Cast { e, ty }) if ty.starts_with("datetime")
                            && matches!(**e, Expr::Lit(Lit::Str(_) | Lit::Num(_)))))
                    && matches!(a.last(), Some(Expr::Lit(Lit::Str(how))) if how == crate::dates::RANGE_MOMENT)) {
                    return true;
                }
                if matches!(missing, Expr::Func(n, _) if n == crate::dates::RANGE_PARAMETER) {
                    return true;
                }
                // The typed NULL of NULLIF is not a missing text bound.
                if matches!(missing, Expr::Func(n, a) if n == crate::dates::FIT && matches!(a.first(), Some(Expr::Func(f, _)) if f == "nullif")) {
                    return false;
                }
                let operands = [e.as_ref(), lo.as_ref(), hi.as_ref()];
                let has = |name: &str| operands.iter().any(|x| matches!(x, Expr::Func(n, _) if n == name));
                let converted = matches!(missing, Expr::Func(n, _) if matches!(n.as_str(), crate::dates::TIME_NUM | READ_AS_DOUBLE));
                operands.iter().any(|x| matches!(x, Expr::Func(n, a) if n == crate::dates::FIT && matches!(a.first(), Some(Expr::Func(m, _)) if m == READ_AS_MOMENT)))
                    || (converted || matches!(e.as_ref(), Expr::Func(n, a) if n == crate::dates::TIME_NUM && matches!(a.first(), Some(Expr::Func(f, _)) if f == crate::dates::GREATEST_DATE)))
                        && has(crate::dates::TIME_NUM) && has(READ_AS_DOUBLE)
            };
            let v = ev(e, ctx)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            let (mut l, mut h) = (ev(lo, ctx)?, ev(hi, ctx)?);
            if is_numeric(&v) {
                crate::binfn::as_number(lo, &mut l);
                crate::binfn::as_number(hi, &mut h);
            }
            let m = mode_all(&[e.as_ref(), lo.as_ref(), hi.as_ref()], "BETWEEN", ctx)?;
            // IF or CASE can supply a NULL even though both bounds
            // have type TIME. In that case the other bound can still
            // rule out a row. A literal coerced to a time (including
            // a bare NULL or bytes) does not have this behaviour.
            fn typed_time(x: &Expr) -> Option<&Expr> {
                match x {
                    Expr::Func(n, a) if n == crate::dates::TIME_US => a.first().filter(|v| match v {
                        Expr::Lit(_) => false,
                        // A failed numeric conversion is written as a
                        // cast of the original text. Clipping that value
                        // does not give the range a known endpoint.
                        Expr::Cast { e, .. } => match &**e {
                            Expr::Lit(Lit::Str(s)) => crate::dates::store_time(&Value::Text(s.clone()), 6).is_ok(),
                            _ => true,
                        },
                        _ => true,
                    }),
                    _ => None,
                }
            }
            let branch = |bound: &Expr, other: &Expr| {
                let Some(x) = typed_time(bound) else { return false };
                typed_time(other).is_some() && (matches!(x, Expr::Case { .. }) || matches!(x, Expr::Func(n, _) if n == "if"))
            };
            // Text operands coerced to one collation have a single
            // ordering. A known endpoint can exclude a value even
            // when the other endpoint is NULL.
            // A CASE explicitly widened to text can still return NULL.
            // A bound on the other side can then exclude a text value.
            let branch_text = |x: &Expr| matches!(x, Expr::Case { arms, .. } if arms.iter().any(|(_, v)| matches!(v, Expr::Cast { ty, .. } if ty == "char")));
            // A JSON branch widened to text can already have the
            // winning collation. In that case no OF_COLLATION wrapper
            // is needed, but the two text bounds still form one range.
            // A JSON document also has a collation but is not a
            // text endpoint. Its order cannot rule out a NULL bound.
            let json_range = || matches!(v, Value::Text(_)) && json_text(e)
                && [lo, hi].iter().all(|x| !json_text(x) && expr_mode(x, ctx).is_some());
            // A known string endpoint also excludes a binary value,
            // even when the other endpoint is NULL.
            let binary = matches!(v, Value::Bytes(_)) && matches!((&l, &h),
                (Value::Null, Value::Text(_) | Value::Bytes(_)) | (Value::Text(_) | Value::Bytes(_), Value::Null));
            let collated = binary || matches!(v, Value::Text(_)) && (branch_text(lo) && matches!(h, Value::Text(_)) || branch_text(hi) && matches!(l, Value::Text(_)))
                || [e.as_ref(), lo.as_ref(), hi.as_ref()].iter().all(|x| matches!(x, Expr::Func(n, _) if n == OF_COLLATION));
            // `v >= lo AND v <= hi`: one known end is enough to rule a value
            // out. MySQL has it so for all but a TIME beside another type, a
            // binary string beside a date and some documents, which it may
            // answer with NULL: for those, what follows says when.
            let own = |x: &Expr| matches!(x, Expr::Func(n, _) if n == READ_AS_MOMENT) || json_text(x);
            let plain = !both_ends && ![e.as_ref(), lo.as_ref(), hi.as_ref()].into_iter().any(own);
            let r = match (compare_in(&v, &l, m), compare_in(&v, &h, m)) {
                (Some(a), Some(b)) => Some(a != Ordering::Less && b != Ordering::Greater),
                (Some(Ordering::Less), None) | (None, Some(Ordering::Greater)) if plain => Some(false),
                (Some(Ordering::Less), None) if branch(hi, lo) => Some(false),
                (None, Some(Ordering::Greater)) if branch(lo, hi) => Some(false),
                (Some(Ordering::Less), None) if text_range(hi) || collated || json_range() => Some(false),
                (None, Some(Ordering::Greater)) if text_range(lo) || collated || json_range() => Some(false),
                _ => None,
            };
            boolv(r.map(|r| r != *not))
        }
        Expr::Like { e, pat, not } => {
            let mode = mode_of(e, pat, "LIKE", ctx)?.unwrap_or_else(crate::rare::texts);
            let (v, p) = (ev(e, ctx)?, ev(pat, ctx)?);
            // A binary string matches byte by byte: '_' is one byte (P186:
            // vb LIKE '_' matched the two bytes of 'é').
            let bytes = |v: &Value| match v {
                Value::Bytes(b) => Some(b.iter().map(|&x| x as char).collect::<String>()),
                v => v.to_text().map(|t| t.bytes().map(|x| x as char).collect()),
            };
            let binary = matches!(v, Value::Bytes(_)) || matches!(p, Value::Bytes(_));
            let (t, p) = if binary { (bytes(&v).map(Into::into), bytes(&p).map(Into::into)) } else { (text_of(&v), text_of(&p)) };
            match (t, p) {
                (Some(t), Some(p)) => Value::Int((like(&t, &p, if binary { TextMode::Exact { pad: false } } else { mode }) != *not) as i64),
                _ => Value::Null,
            }
        }
        Expr::Is { e, what, not } => {
            let v = ev(e, ctx)?;
            let r = match what {
                Lit::Null => v.is_null(),
                Lit::Bool(b) => truth(&v) == Some(*b),
                _ => false,
            };
            Value::Int((r != *not) as i64)
        }
        Expr::Case { operand, arms, otherwise } => {
            let base = match operand {
                Some(o) => Some(ev(o, ctx)?),
                None => None,
            };
            // (All of them under one collation, as MySQL.)
            let mode = match (&base, operand) {
                (Some(Value::Text(_)), Some(o)) => mode_all(&std::iter::once(&**o).chain(arms.iter().map(|(w, _)| w)).collect::<Vec<_>>(), "case", ctx)?,
                _ => None,
            };
            for (w, t) in arms {
                let hit = match &base {
                    Some(b) => compare_in(b, &ev(w, ctx)?, mode) == Some(Ordering::Equal),
                    None => truth(&ev(w, ctx)?) == Some(true),
                };
                if hit {
                    return ev(t, ctx);
                }
            }
            match otherwise {
                Some(o) => ev(o, ctx)?,
                None => Value::Null,
            }
        }
        Expr::Cast { e, ty } => {
            let v = ev(e, ctx)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            let was = (matches!(v, Value::Text(_) | Value::Bytes(_)) || ty.ends_with(')')).then(|| v.clone());
            // (A refused DECIMAL names what is cast.)
            let r = cast(v, ty).map_err(|m| if m.contains(" specified for ") { m.replacen("''", &if let Expr::Lit(Lit::Str(t)) = &**e { format!("''{}''", t) } else { format!("'{}'", crate::query::expr_text(e)) }, 1) } else { m })?;
            for (code, text) in was.map_or(Vec::new(), |v| crate::warn::of_cast(&v, ty, &r)) {
                ctx.more.warn(code, text);
            }
            r
        }
        Expr::Json { e, path, unquote } => {
            let v = [ev(e, ctx)?, Value::Text(path.clone())];
            let v = packet::checked("json_extract", crate::jsonfn::func("json_extract", &v).expect("a JSON function"), ctx)?;
            match v {
                Value::Json(t) if *unquote => Value::Text(crate::jsonfn::unquoted(&t)),
                v => v,
            }
        }
        Expr::Star => return Err("* is not a value".into()),
        // Text compared under the operands' collation, as `=` and IN
        // (review of 23ef1b7: a utf8mb4_bin column matched folded).
        // REGEXP: case as the subject's and pattern's collation (mode_of).
        Expr::Func(name, args) if crate::regexpfn::NAMES.contains(&name.as_str()) => {
            let mode = mode_all(&args.iter().take(2).collect::<Vec<_>>(), name, ctx)?;
            let mut vals = Vec::with_capacity(args.len());
            let joining = matches!(name.as_str(), "concat" | "concat_ws");
            let mut bytes = 0usize;
            for a in args {
                let v = ev(a, ctx)?;
                if joining && !v.is_null() && (name == "concat" || !vals.is_empty()) {
                    bytes = bytes.saturating_add(packet::len(&v));
                    if bytes > MAX {
                        return Ok(packet::overflow(ctx, name));
                    }
                }
                vals.push(v);
            }
            packet::checked(name, crate::regexpfn::call(name, &vals, mode), ctx)?
        }
        Expr::Func(name, args) if name == "benchmark" => {
            let [n, e] = &args[..] else { return Err("BENCHMARK needs two arguments".into()) };
            if ctx.more.shape {
                return Ok(Value::Int(0));
            }
            let Some(pause) = ctx.more.pause.clone() else { return Err(crate::funcs::NOT_HERE.replace("{}", "BENCHMARK()")) };
            let n = ev(n, ctx)?;
            if n.is_null() || crate::funcs::bits(&n).is_some_and(|b| !matches!(n, Value::UInt(_)) && (b as i64) < 0) {
                return Ok(Value::Null);
            }
            for i in 0..crate::funcs::bits(&n).unwrap_or(0) {
                // (May it go on?)
                if i % 64 == 0 {
                    // (Out of time it says 0, as MySQL: the next read ends it.)
                    match pause(std::time::Duration::ZERO) {
                        Err(e) if e.ends_with("maximum statement execution time exceeded") => break,
                        r => r?,
                    }
                }
                ev(e, ctx)?;
            }
            Value::Int(0)
        }
        Expr::Func(name, args) if name == "nullif" && args.len() == 2 => {
            let (x, y) = (ev(&args[0], ctx)?, ev(&args[1], ctx)?);
            let mode = if matches!((&x, &y), (Value::Text(_), Value::Text(_))) { mode_all(&[&args[0], &args[1]], name, ctx)? } else { None };
            if compare_in(&x, &y, mode) == Some(Ordering::Equal) { Value::Null } else { x }
        }
        Expr::Func(name, args) if name == "strcmp" && args.len() == 2 => {
            let mode = mode_all(&[&args[0], &args[1]], name, ctx)?.unwrap_or_else(crate::rare::texts);
            let (x, y) = (ev(&args[0], ctx)?, ev(&args[1], ctx)?);
            if matches!(x, Value::Bytes(_)) || matches!(y, Value::Bytes(_)) {
                return func(name, vec![x, y], ctx);
            }
            match (x.to_text(), y.to_text()) {
                (Some(x), Some(y)) => Value::Int(mode.compare(&x, &y) as i64),
                _ => Value::Null,
            }
        }
        // LOCATE(sub, s [, pos]), INSTR(s, sub): 1-based, 0 if absent.
        Expr::Func(name, args) if matches!((name.as_str(), args.len()), ("instr", 2) | ("locate" | "position", 2 | 3)) => {
            let vals = args.iter().map(|x| ev(x, ctx)).collect::<Result<Vec<_>, _>>()?;
            if vals.iter().any(Value::is_null) || vals[..2].iter().any(|v| matches!(v, Value::Bytes(_))) {
                return func(name, vals, ctx);
            }
            let (s, sub) = if name == "instr" { (0, 1) } else { (1, 0) };
            let mode = mode_first(&[&args[s], &args[sub]], name, ctx)?.unwrap_or_else(crate::rare::texts);
            let (s, sub) = (vals[s].to_text().unwrap_or_default(), vals[sub].to_text().unwrap_or_default());
            let from = vals.get(2).map_or(1, |v| as_float(v).unwrap_or(0.0).round() as i64);
            if from < 1 {
                return Ok(Value::Int(0));
            }
            let Some(start) = s.char_indices().map(|x| x.0).chain([s.len()]).nth(from as usize - 1) else { return Ok(Value::Int(0)) };
            let found = match mode {
                _ if sub.is_empty() => Some(0),
                TextMode::Exact { .. } => s[start..].find(&*sub).map(|i| s[start..start + i].chars().count()),
                TextMode::Folded(c) => c.find(&s[start..], &sub),
            };
            Value::Int(found.map_or(0, |i| i as i64 + from))
        }
        Expr::Func(name, args) if name == "field" || name == "find_in_set" => {
            let all: Vec<&Expr> = args.iter().collect();
            let mode = if name == "field" { mode_first(&all, name, ctx)? } else { mode_all(&all, name, ctx)? };
            let mut vals = Vec::with_capacity(args.len());
            let joining = matches!(name.as_str(), "concat" | "concat_ws");
            let mut bytes = 0usize;
            for a in args {
                let v = ev(a, ctx)?;
                if joining && !v.is_null() && (name == "concat" || !vals.is_empty()) {
                    bytes = bytes.saturating_add(packet::len(&v));
                    if bytes > MAX {
                        return Ok(packet::overflow(ctx, name));
                    }
                }
                vals.push(v);
            }
            field_like(name, &vals, mode)
        }
        // Only what is asked for is worked out: IF(n = 0, 0, a / n) divides
        // by no zero.
        // Texts are compared under the collation of the columns among them.
        Expr::Func(name, args) if matches!(name.as_str(), crate::dates::LEAST_DAY | crate::dates::GREATEST_DAY) => {
            // A failed conversion sets every packed DATE bit. Compare
            // the calendar fields before formatting the five-digit year.
            let greatest = name == crate::dates::GREATEST_DAY;
            let mut best: Option<String> = None;
            for arg in args {
                let v = ev(arg, ctx)?;
                let Some(t) = v.to_text() else { return Ok(Value::Null) };
                let valid = (t != "0").then(|| crate::dates::fit(&v, None)).flatten();
                let mut day = match valid.or_else(|| crate::dates::partial_day(&t, None)) {
                    Some(mut s) => { s.truncate(10); s }
                    None => {
                        if matches!(v, Value::Json(_)) && crate::query::STRICT_WRITE.get() {
                            return Err("Invalid JSON value for CAST to DATE".into());
                        }
                        ctx.more.warn(1292, format!("Truncated incorrect date value: '{}'", crate::warn::shown(&t)));
                        "16383-15-31".into()
                    }
                };
                if let Some(prev) = best {
                    if ((prev.len(), &prev) > (day.len(), &day)) == greatest { day = prev; }
                }
                best = Some(day);
            }
            best.map_or(Value::Null, Value::Text)
        }
        Expr::Func(name, args) if matches!(name.as_str(), crate::dates::STRICT_GREATEST_DATETIME | crate::dates::STRICT_LEAST_DATETIME) => {
            // A NULL stops evaluation before later members. Numeric zero
            // can enter the comparison, but its text is not a valid
            // datetime if it wins and the outer column reads it.
            let greatest = name == crate::dates::STRICT_GREATEST_DATETIME;
            let mut best: Option<(String, bool)> = None;
            for arg in args {
                let v = ev(arg, ctx)?;
                if v.is_null() { return Ok(Value::Null); }
                let zero = is_numeric(&v) && v.as_f64() == Some(0.0);
                let key = if zero {
                    crate::dates::zero_date(Some(6))
                } else {
                    crate::dates::fit(&v, Some(6)).filter(|_| v.to_text().as_deref() != Some("0"))
                        .ok_or_else(|| format!("Incorrect DATETIME value: '{}'", crate::warn::shown(&v.to_text().unwrap_or_default())))?
                };
                if best.as_ref().is_none_or(|(prev, _)| (key >= *prev) == greatest) {
                    best = Some((key, zero));
                }
            }
            if matches!(best, Some((_, true))) { return Err("Incorrect DATETIME value: '0'".into()); }
            best.map_or(Value::Null, |(key, _)| Value::Text(key))
        }
        Expr::Func(name, args) if name == crate::dates::GREATEST_DATE => {
            let mut best = (String::new(), Value::Null);
            for arg in args {
                let v = ev(arg, ctx)?;
                if v.is_null() { return Ok(Value::Null); }
                let stamp = crate::dates::fit(&v, Some(6));
                if crate::query::STRICT_WRITE.get() && stamp.as_ref().is_none_or(|k| k.starts_with("0000-00-00")) {
                    return Err(format!("Incorrect DATETIME value: '{}'", v.to_text().unwrap_or_default()));
                }
                let key = stamp.unwrap_or_else(|| crate::dates::zero_date(Some(6)));
                if key >= best.0 { best = (key, v); }
            }
            best.1
        }
        Expr::Func(name, args) if matches!(name.as_str(), "greatest" | "least") && args.len() > 1 => {
            let mut vals = args.iter().map(|x| ev(x, ctx)).collect::<Result<Vec<_>, _>>()?;
            // (Of two collations without COLLATE: by the bytes.)
            let all: Vec<&Expr> = args.iter().collect();
            let mode = mode_all(&all, name, ctx).or_else(|e| if mode_first(&all, name, ctx).is_ok() { Ok(Some(TextMode::Exact { pad: true })) } else { Err(e) })?;
            if !vals.iter().all(|v| matches!(v, Value::Text(_) | Value::Bytes(_))) {
                return func(name, vals, ctx);
            }
            let (want, mode) = (if name == "greatest" { Ordering::Greater } else { Ordering::Less }, mode);
            let mut best = 0;
            for i in 1..vals.len() {
                // (Of equal ones GREATEST gives the last.)
                let by = compare_in(&vals[i], &vals[best], mode);
                if by == Some(want) || by == Some(Ordering::Equal) && want == Ordering::Greater {
                    best = i;
                }
            }
            let binary = vals.iter().any(|v| matches!(v, Value::Bytes(_)));
            match vals.swap_remove(best) {
                Value::Text(t) if binary => Value::Bytes(t.into_bytes()),
                v => v,
            }
        }
        Expr::Func(name, args) if name == "if" && args.len() == 3 => {
            let yes = truth(&ev(&args[0], ctx)?) == Some(true);
            ev(&args[if yes { 1 } else { 2 }], ctx)?
        }
        Expr::Func(name, args) if name == "coalesce" && !args.is_empty() || name == "ifnull" && args.len() == 2 => {
            let mut v = Value::Null;
            for a in args {
                v = ev(a, ctx)?;
                if !v.is_null() {
                    break;
                }
            }
            v
        }
        Expr::Func(name, args) => {
            let held = crate::query::Passing::new();
            let mut vals = Vec::with_capacity(args.len());
            let joining = matches!(name.as_str(), "concat" | "concat_ws");
            let mut bytes = 0usize;
            for a in args {
                let v = ev(a, ctx)?;
                if joining && !v.is_null() && (name == "concat" || !vals.is_empty()) {
                    bytes = bytes.saturating_add(packet::len(&v));
                    if bytes > MAX {
                        return Ok(packet::overflow(ctx, name));
                    }
                }
                vals.push(v);
            }
            let told = crate::warn::before(name, &vals);
            let v = func(name, vals, ctx)?;
            told.into_iter().filter(|w| v.is_null() || !w.if_null).for_each(|w| ctx.more.warn(w.code, w.text));
            held.keep(&v)?;
            v
        }
    })
}

/// A value as a number where one is needed: a text counts as the number it
/// starts with ('3.5x' is 3.5, 'abc' 0).
pub fn as_float(v: &Value) -> Option<f64> {
    match v {
        Value::Text(t) => leading_number(t).as_f64(),
        Value::Bytes(b) => leading_number(&String::from_utf8_lossy(b)).as_f64(),
        v => v.as_f64(),
    }
}

/// What the query layer puts around a decimal that becomes text: the digits
/// its type has (a quotient holds more).
pub const SCALE: &str = "as scale";
/// (a FLOAT column, or one with that many digits behind the point, 31: as many
/// as it has, of six; the width of a ZEROFILL, 0: none): its text.
pub const SHOWN_TEXT: &str = "as shown text";
/// A document needed as a number by a condition.
pub const JSON_DOUBLE: &str = "json double";
/// A text compared with a number, as it is: 1292 if it is no number
/// (query::texts_compared).
pub const READ_AS_DOUBLE: &str = "as double read";
/// The string result of a mixed branch compared with a JSON list.
pub const JSON_AS_STRING: &str = "json string comparison";
/// Mixed IN probes defer conversion until a numeric member is reached.
pub const JSON_IN_LIST: &str = "mixed json list";
pub const READ_IN_LIST: &str = "read in list";
/// The '' of an ENUM (its index 0) copied from one (INSERT ... SELECT):
/// another ENUM keeps it, where a '' given is no member.
pub const ENUM_ZERO: &str = "as enum zero";
/// A text compared with a date or time, as it is: 1292 if it is none.
/// Around a BETWEEN of a TIME and another type: a NULL end leaves it NULL
/// (query::both_ends).
pub const BOTH_ENDS: &str = "both ends";
pub const READ_AS_MOMENT: &str = "as datetime read";
/// The refusal of a strict write whose condition a row has reached
/// (valid.rs): the message, and the column that was read.
pub const REFUSED: &str = "refused condition";
/// Constant compared with a TIME column in NULLIF.
pub const READ_AS_CLOCK: &str = "as clock read";

/// `IN (SELECT ...)`: the subquery, and how many functions of
/// `query::as_dates` its rows go through (FIT(TIME_TODAY(row), 6, ...)).
fn sub_list(list: &[Expr]) -> Option<(&crate::ast::Select, usize)> {
    let [mut x] = list.iter().collect::<Vec<_>>()[..] else { return None };
    let mut n = 0;
    loop {
        match x {
            Expr::Subquery(s) => return Some((s, n)),
            Expr::Func(f, a) if matches!(f.as_str(), crate::dates::FIT | crate::dates::TIME_US | crate::dates::TIME_NUM | crate::dates::TIME_TODAY) => x = a.first()?,
            _ => return None,
        }
        n += 1;
    }
}

/// `e`, the functions round a subquery, round `row` instead.
fn of_row(e: &Expr, row: Expr) -> Expr {
    match e {
        Expr::Func(f, a) => Expr::Func(f.clone(), std::iter::once(of_row(&a[0], row)).chain(a[1..].iter().cloned()).collect()),
        _ => row,
    }
}

/// The type a CAST names, None for a text.
pub fn cast_kind(ty: &str) -> Option<Kind> {
    let (head, args) = ty.split_once('(').unwrap_or((ty, ""));
    let arg = |i: usize| args.split([',', ')']).nth(i).and_then(|x| x.trim().parse::<u8>().ok());
    let fsp = arg(0).unwrap_or(0).min(6);
    Some(match head.split_whitespace().next().unwrap_or("") {
        "signed" | "int" | "integer" => Kind::Int { bits: 64, unsigned: false },
        "unsigned" => Kind::Int { bits: 64, unsigned: true },
        "decimal" | "dec" => Kind::Dec { precision: arg(0).filter(|p| *p > 0).unwrap_or(10).min(65), scale: arg(1).unwrap_or(0).min(30), unsigned: false },
        "double" | "real" => Kind::Float { single: false, unsigned: false },
        "float" => Kind::Float { single: true, unsigned: false },
        "date" => Kind::Date,
        "datetime" => Kind::DateTime { fsp },
        "time" => Kind::Time { fsp },
        "year" => Kind::Year,
        "json" => Kind::Json,
        "binary" => Kind::Bytes { max: None, fixed: false },
        _ => return None,
    })
}

/// A text as the double it starts with: '12ab' is 12.
fn number_in(v: Value) -> Value {
    match v {
        Value::Text(_) | Value::Bytes(_) => Value::Float(leading_number(&v.to_text().unwrap_or_default()).as_f64().unwrap_or(0.0)),
        v => v,
    }
}

/// The number a text starts with ("12.5kg" is 12.5, "x" is 0).
pub(crate) fn leading_number(t: &str) -> Value {
    let t = t.trim_start();
    let b = t.as_bytes();
    let mut n = usize::from(b.first().is_some_and(|c| matches!(c, b'-' | b'+')));
    let digits = |from: usize| b[from.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
    n += digits(n);
    if b.get(n) == Some(&b'.') {
        n += 1 + digits(n + 1);
    }
    if matches!(b.get(n), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(n + 1), Some(b'-' | b'+')));
        let d = digits(n + 1 + sign);
        n += if d > 0 { 1 + sign + d } else { 0 };
    }
    let t = &t[..n];
    match parse_number(t.trim_end_matches('.').trim_start_matches('+')) {
        // (A text beyond the largest DOUBLE counts as the largest.)
        Some(Value::Float(f)) => Value::Float(f.clamp(f64::MIN, f64::MAX)),
        Some(v) => v,
        // (More digits than a decimal holds.)
        None => crate::value::float_text(t).map_or(Value::Int(0), |f| Value::Float(f.clamp(f64::MIN, f64::MAX))),
    }
}

pub(crate) fn cast(v: Value, ty: &str) -> Result<Value, String> {
    let size = || ty.split_once('(').and_then(|(_, a)| a.split(')').next()?.trim().parse::<usize>().ok());
    let number = |v: Value| match v {
        Value::Text(t) => leading_number(&t),
        Value::Bytes(b) => leading_number(&String::from_utf8_lossy(&b)),
        Value::Json(t) => crate::jsonfn::as_number(&t),
        v => v,
    };
    if ty.starts_with("dec") {
        let args: Vec<u64> = ty.split(['(', ',', ')']).skip(1).filter_map(|n| n.trim().parse().ok()).collect();
        crate::alter::decimal_args(&args, "")?;
    }
    if ty.starts_with(crate::query::about::VARIABLE) {
        return Ok(v);
    }
    let Some(kind) = cast_kind(ty) else {
        let t = match v {
            Value::Bytes(b) => String::from_utf8(b).map_err(|_| "binary data is not valid UTF-8 text".to_string())?,
            v => v.to_text().unwrap_or_default(),
        };
        let t = match size() {
            Some(n) if ty.starts_with("char") || ty.starts_with("nchar") => t.chars().take(n).collect(),
            _ => t,
        };
        // CONVERT(x USING cs), CAST(x AS CHAR CHARACTER SET cs): what the
        // set cannot hold becomes '?', as MySQL (P236).
        let low = ty.to_ascii_lowercase();
        let set = low.strip_prefix("using ").or_else(|| low.split_once("character set ").or_else(|| low.split_once("charset ")).map(|(_, r)| r));
        let cs = set.map(|r| crate::value::Charset::of(r.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or(""))).unwrap_or_default();
        return Ok(Value::Text(if cs.first_bad(&t).is_some() { t.chars().map(|c| if cs.holds(c) { c } else { '?' }).collect() } else { t }));
    };
    let v = match v {
        Value::Json(t) if matches!(kind, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. }) => Value::Text(crate::jsonfn::unquoted(&t)),
        v => v,
    };
    Ok(match kind {
        Kind::Date => crate::dates::cast_date(&v, None),
        Kind::DateTime { fsp } => crate::dates::cast_date(&v, Some(fsp)),
        Kind::Time { fsp } => crate::dates::cast_time(&v, fsp),
        Kind::Int { unsigned, .. } => {
            // A text gives the integer it starts with, a number rounds.
            let whole = matches!(v, Value::Text(_) | Value::Int(_) | Value::UInt(_));
            let v = match v {
                Value::Text(t) => leading_number(t.trim_start().split(['.', 'e', 'E']).next().unwrap_or("")),
                v => number(v),
            };
            let i = v.as_i128().unwrap_or(0);
            // (Whole numbers wrap, others stop at the largest.)
            let i = if !unsigned && !whole { i.min(i64::MAX as i128) } else { i };
            if unsigned {
                // (A negative one wraps, as in MySQL.)
                Value::UInt(if i < 0 { i.max(i64::MIN as i128) as i64 as u64 } else { i.min(u64::MAX as i128) as u64 })
            } else {
                Value::Int(if i > i64::MAX as i128 { i.min(u64::MAX as i128) as u64 as i64 } else { i.max(i64::MIN as i128) as i64 })
            }
        }
        Kind::Dec { precision, scale, .. } => {
            let v = number(v);
            let low = v.as_f64().is_some_and(|f| f < 0.0);
            match v.coerce(&kind) {
                Ok(v) => v,
                // Too large: the largest there is.
                Err(_) => crate::value::largest(precision, scale, low),
            }
        }
        Kind::Float { .. } => {
            let v = number(v);
            let shown = v.to_text().unwrap_or_default();
            v.coerce(&kind).map_err(|_| format!("DOUBLE value is out of range in 'cast({} as {})'", shown, ty))?
        }
        Kind::Year => {
            let y = match &v {
                Value::Text(t) if t.contains('-') => crate::dates::cast_date(&v, None).to_text().and_then(|t| t[..4].parse().ok()).unwrap_or(0),
                _ => number(v).as_i128().unwrap_or(0),
            };
            let y = match y { 1..=69 => 2000 + y, 70..=99 => 1900 + y, y => y };
            if y == 0 || (1901..=2155).contains(&y) { Value::Int(y as i64) } else { Value::Null }
        }
        Kind::Json => match v {
            Value::Text(t) => Value::Json(crate::json::normalize(&t).map_err(|e|
                e.replacen("Invalid JSON text:", "Invalid JSON text in argument 1 to function cast_as_json:", 1))?),
            Value::Bytes(_) => return v.coerce(&kind),
            v => Value::Json(crate::jsonfn::json_of(&v)?),
        },
        Kind::Bytes { .. } => {
            let mut b = match v {
                Value::Bytes(b) => b,
                v => v.to_text().unwrap_or_default().into_bytes(),
            };
            if let Some(n) = size() {
                b.resize(n, 0);
            }
            Value::Bytes(b)
        }
        _ => v,
    })
}

fn func(name: &str, a: Vec<Value>, ctx: &mut Ctx) -> Result<Value, String> {
    let r = function(name, a, ctx, false);
    packet::checked(name, r, ctx)
}

fn function(name: &str, mut a: Vec<Value>, ctx: &mut Ctx, binary: bool) -> Result<Value, String> {
    if name == crate::query::LATERAL_VALUE {
        return Ok(a.split_first().map_or(Value::Null, |(id, key)| ctx.more.value_of(id, key)));
    }
    if crate::fulltext::mode(name).is_some() {
        return crate::fulltext::value(name, a.get(1..).unwrap_or(&[]), ctx);
    }
    // (LEFT(s, '2x'): 2, as MySQL reads an integer from a text.)
    for (_, v) in a.iter_mut().enumerate().filter(|(i, v)| matches!(v, Value::Text(_)) && crate::funcs::is_count(name, *i)) {
        if let Some(t) = crate::warn::not_a_number(v, true) {
            ctx.more.warn(1292, format!("Truncated incorrect INTEGER value: '{}'", t));
        }
        *v = Value::Int(crate::funcs::bits(v).unwrap_or(0) as i64);
    }
    let any = match name {
        "from_unixtime" => a.first_mut(),
        "maketime" => a.get_mut(2),
        _ => None,
    };
    if let Some((t, v)) = any.and_then(|v| Some((crate::warn::not_a_number(v, false)?, v))) {
        ctx.more.warn(1292, format!("Truncated incorrect DECIMAL value: '{}'", t));
        *v = leading_number(&v.to_text().unwrap_or_default());
    }
    if let Some(r) = crate::dates::func(name, &a, &ctx.now, &ctx.more.rare).or_else(|| crate::jsonfn::func(name, &a)).or_else(|| crate::funcs::func(name, &a, ctx)) {
        return r;
    }
    if let Some(r) = crate::binfn::func(name, &a, &mut |a| function(name, a, ctx, true)) {
        return r;
    }
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    Ok(match name {
        "greatest" | "least" => {
            if a.len() < 2 {
                return Err(format!("Incorrect parameter count in the call to native function '{}'", name.to_uppercase()));
            }
            if a.iter().any(|v| v.is_null()) {
                return Ok(Value::Null);
            }
            let want = if name == "greatest" { Ordering::Greater } else { Ordering::Less };
            // Texts among numbers: all are compared as texts, as MySQL does.
            let mixed = a.iter().any(is_numeric) && !a.iter().all(is_numeric);
            let a: Vec<Value> = if mixed { a.iter().map(|v| Value::Text(v.to_text().unwrap_or_default())).collect() } else { a };
            // Numbers all take the widest type among them.
            let scale = a.iter().map(|v| match v { Value::Dec(_, s) => *s, Value::Big(n) => n.places(), _ => 0 }).max().unwrap_or(0);
            let float = a.iter().any(|v| matches!(v, Value::Float(_)));
            let mut it = a.into_iter();
            let mut best = it.next().unwrap();
            for v in it {
                // (Of texts that are equal, GREATEST gives the last.)
                let by = compare(&v, &best);
                if by == Some(want) || by == Some(Ordering::Equal) && want == Ordering::Greater && matches!((&v, &best), (Value::Text(_), Value::Text(_))) {
                    best = v;
                }
            }
            match best {
                Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_) if float => Value::Float(best.as_f64().unwrap_or(0.0)),
                v if scale > 0 => crate::value::with_places(&v, scale).unwrap_or(v),
                v => v,
            }
        }
        "coalesce" => a.into_iter().find(|v| !v.is_null()).unwrap_or(Value::Null),
        "isnull" => Value::Int(i64::from(arg(0).is_null())),
        "ifnull" => {
            if arg(0).is_null() {
                arg(1)
            } else {
                arg(0)
            }
        }
        "nullif" => {
            if compare(&arg(0), &arg(1)) == Some(Ordering::Equal) {
                Value::Null
            } else {
                arg(0)
            }
        }
        "if" => {
            if truth(&arg(0)) == Some(true) {
                arg(1)
            } else {
                arg(2)
            }
        }
        "concat" => {
            if a.iter().any(Value::is_null) {
                return Ok(Value::Null);
            }
            if packet::joined(a.iter(), 0, binary) > MAX {
                return Err(packet::TOO_BIG.into());
            }
            let mut s = String::new();
            for v in &a {
                match v.to_text() {
                    Some(t) => s += &t,
                    None => return Ok(Value::Null),
                }
            }
            Value::Text(s)
        }
        "concat_ws" => match arg(0).to_text() {
            None => Value::Null,
            Some(sep) => {
                let parts = a.iter().skip(1).filter(|v| !v.is_null());
                if packet::joined(parts.clone(), packet::text_size(&sep, binary), binary) > MAX {
                    return Err(packet::TOO_BIG.into());
                }
                Value::Text(parts.filter_map(|v| v.to_text()).collect::<Vec<_>>().join(&sep))
            }
        },
        "substring" | "substr" | "mid" | "left" | "right" | "lpad" | "rpad" | "repeat" | "locate" | "instr" | "position" | "replace" | "reverse" | "ltrim" | "rtrim" | "trim" | "space" | "ascii" | "strcmp" | "starts_with" | "insert" => {
            if a.iter().any(|v| v.is_null()) {
                return Ok(Value::Null);
            }
            string_func(name, &a, binary)?
        }
        "lower" | "lcase" | "upper" | "ucase" => {
            let Some(s) = a.first().and_then(Value::to_text) else { return Ok(Value::Null) };
            let lower = matches!(name, "lower" | "lcase");
            // A Unicode case mapping has at most three scalars.
            if s.len() > MAX / 12 {
                let n: usize = if lower {
                    s.chars().flat_map(char::to_lowercase).map(char::len_utf8).sum()
                } else {
                    s.chars().flat_map(char::to_uppercase).map(char::len_utf8).sum()
                };
                if n > MAX {
                    return Err(packet::TOO_BIG.into());
                }
            }
            Value::Text(if lower { s.to_lowercase() } else { s.to_uppercase() })
        }
        "length" | "octet_length" => match arg(0) {
            Value::Bytes(b) => Value::Int(b.len() as i64),
            v => v.to_text().map(|t| Value::Int(t.len() as i64)).unwrap_or(Value::Null),
        },
        "hex" if a.first().is_some_and(|v| packet::len(v) > MAX / 2) => return Err(packet::TOO_BIG.into()),
        "hex" => match arg(0) {
            Value::Null => Value::Null,
            Value::Bytes(b) => Value::Text(b.iter().map(|x| format!("{:02X}", x)).collect()),
            Value::Int(i) => Value::Text(format!("{:X}", i)),
            Value::UInt(u) => Value::Text(format!("{:X}", u)),
            v @ (Value::Dec(..) | Value::Big(_) | Value::Float(_)) => Value::Text(format!("{:X}", v.as_i128().unwrap_or(0).clamp(i64::MIN.into(), i64::MAX.into()) as i64)),
            v => Value::Text(v.to_text().unwrap_or_default().bytes().map(|x| format!("{:02X}", x)).collect()),
        },
        "unhex" => match arg(0).to_text() {
            // ('5' is '05'.)
            Some(h) if h.bytes().all(|c| c.is_ascii_hexdigit()) => {
                let h = if h.len() % 2 == 1 { format!("0{}", h) } else { h };
                Value::Bytes((0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap()).collect())
            }
            _ => Value::Null,
        },
        "char_length" | "character_length" => arg(0).to_text().map(|t| Value::Int(t.chars().count() as i64)).unwrap_or(Value::Null),
        "abs" => match arg(0) {
            Value::Int(i) => Value::Int(i.checked_abs().ok_or_else(|| format!("BIGINT value is out of range in 'abs({})'", i))?),
            v @ (Value::UInt(_) | Value::Null) => v,
            Value::Dec(d, s) => Value::Dec(d.abs(), s),
            Value::Big(n) => Value::Big(Box::new(n.abs())),
            v => Value::Float(as_float(&v).unwrap_or(0.0).abs()),
        },
        // (Of an exact number a whole one, of any other a double.)
        "floor" | "ceil" | "ceiling" => match number_in(arg(0)) {
            v @ (Value::Null | Value::Int(_) | Value::UInt(_)) => v,
            v @ (Value::Dec(..) | Value::Big(_)) => {
                let n = Num::of(&v).ok_or("not a number")?;
                let whole = n.round(0, true).ok_or("not a number")?;
                let up = name != "floor";
                let off = if whole.compare(&n).is_eq() || n.negative() == up { None } else { Num::scaled(if up { 1 } else { -1 }, 0) };
                let v = off.map_or(Some(whole), |o| whole.plus(&o)).ok_or_else(|| format!("DECIMAL value is out of range in '{}({})'", name, n.text()))?.value();
                match v {
                    Value::Dec(v, _) if i64::try_from(v).is_ok() => Value::Int(v as i64),
                    v => v,
                }
            }
            v => v.as_f64().map_or(Value::Null, |f| Value::Float(if name == "floor" { f.floor() } else { f.ceil() })),
        },
        "round" => {
            let d = arg(1).as_i128().unwrap_or(0).clamp(-81, 30) as i32;
            if a.len() > 1 && arg(1).is_null() {
                return Ok(Value::Null);
            }
            if let Value::Big(n) = arg(0) {
                return rounded_big(&n, d, false);
            }
            match (exact(&arg(0)), arg(0)) {
                (Some((v, s)), was) => {
                    let whole = matches!(was, Value::Int(_) | Value::UInt(_));
                    let v = if d >= 0 {
                        if whole || i32::from(s) <= d {
                            return Ok(was);
                        }
                        return Ok(Value::Dec(crate::value::rescale(v, s, d as u8), d as u8));
                    } else if s as i32 - d > 38 {
                        0
                    } else {
                        match crate::value::rescale(v, (s as i32 - d) as u8, 0).checked_mul(10i128.pow(-d as u32)).and_then(small) {
                            Some(v) => v,
                            None => return Num::scaled(v, s).map_or(Ok(Value::Null), |n| rounded_big(&n, d, false)),
                        }
                    };
                    match (whole, i64::try_from(v)) {
                        (true, Ok(i)) => Value::Int(i),
                        _ => Value::Dec(v, 0),
                    }
                }
                (None, v) => as_float(&v).map(|f| {
                    let m = 10f64.powi(d.abs());
                    let r = if d >= 0 { (f * m).round_ties_even() / m } else { (f / m).round_ties_even() * m };
                    Value::Float(if r.is_finite() { r } else { f })
                }).unwrap_or(Value::Null),
            }
        }
        "collate" => arg(0),
        rows::ESCAPED => match (arg(0).to_text(), arg(1).to_text()) {
            // (Byte by byte.)
            (_, Some(e)) if matches!(a.first(), Some(Value::Bytes(_))) && e.is_ascii() => {
                let Some(Value::Bytes(b)) = a.first() else { return Ok(Value::Null) };
                let p: String = b.iter().map(|&x| x as char).collect();
                Value::Bytes(rows::escaped(&p, e.chars().next()).chars().map(|c| c as u8).collect())
            }
            (Some(p), Some(e)) => Value::Text(rows::escaped(&p, e.chars().next())),
            _ => Value::Null,
        },
        // (Where there are rows that roll others up, the query layer answers it.)
        "grouping" => return Err("Invalid use of group function".into()),
        ENUM_ZERO => Value::Text(String::new()),
        JSON_AS_STRING => match arg(0).to_text() {
            Some(t) => Value::Json(crate::jsonfn::json_of(&Value::Text(t))?),
            None => Value::Null,
        },
        READ_IN_LIST | JSON_IN_LIST => arg(0),
        READ_AS_DOUBLE => {
            let v = arg(0);
            check_double(&v, a.len() > 1, ctx);
            v
        }
        JSON_DOUBLE => match arg(0) {
            // A prior row may already have failed to read the retained
            // numeric parameter. Report the first failed conversion.
            Value::Json(t) if crate::query::STRICT_WRITE.get() => crate::jsonfn::strict_number(&t).ok_or_else(||
                ctx.more.take_truncated().unwrap_or_else(|| "Invalid JSON value for CAST to DOUBLE".into()))?,
            Value::Json(t) => crate::jsonfn::as_number(&t),
            v => v,
        },
        REFUSED => return Err(arg(0).to_text().unwrap_or_default()),
        READ_AS_CLOCK => {
            let v = arg(0);
            let fsp = arg(1).as_i128().unwrap_or(0) as u8;
            if v.is_null() || v.to_text().is_some_and(|s| s.is_empty()) {
                Value::Null
            } else {
                match crate::dates::store_time(&v, fsp) {
                    Ok(t) => Value::Text(t),
                    Err(_) => {
                        let shown = crate::warn::shown(&v.to_text().unwrap_or_default());
                        let text = format!("Incorrect time value: '{}' for column '{}'", shown, arg(2).to_text().unwrap_or_default());
                        ctx.more.warn_ahead(crate::warn::Warning { level: crate::warn::Level::Warning, code: 1292, text });
                        Value::Null
                    }
                }
            }
        }
        crate::dates::RANGE_PARAMETER => {
            let v = arg(0);
            let s = v.to_text().unwrap_or_default();
            if crate::dates::range_parameter(&s).as_ref() == Some(&s) {
                v
            } else {
                ctx.more.warn(1292, format!("Incorrect datetime value: '{}'", crate::warn::shown(&s)));
                Value::Null
            }
        }
        READ_AS_MOMENT => {
            let v = arg(0);
            if matches!(v, Value::Text(_) | Value::Bytes(_)) && crate::dates::cast_date(&v, Some(6)).is_null() {
                ctx.more.warn(1292, format!("Truncated incorrect datetime value: '{}'", crate::warn::shown(&v.to_text().unwrap_or_default())));
            }
            v
        }
        SHOWN_TEXT => match (arg(0), arg(1).as_i128()) {
            (Value::Float(f), Some(d)) => Value::Text(crate::recast::float_text(f, d == 31, crate::recast::Shown { zeros: 0, digits: Some((0, d as u8)) })),
            (v, _) if !v.is_null() && arg(2).as_i128() > Some(0) => Value::Text(format!("{:0>1$}", v.to_text().unwrap_or_default(), arg(2).as_i128().unwrap_or(0) as usize)),
            (v, _) => v,
        },
        SCALE => match (arg(0), arg(1).as_i128()) {
            (v @ (Value::Dec(..) | Value::Big(_) | Value::Int(_)), Some(d)) => crate::value::with_places(&v, d as u8).unwrap_or(v),
            (v, _) => v,
        },
        "uuid" => Value::Text(ctx.uuid()),
        // An ENUM or SET where a number is wanted (query::by_number).
        // (query/about.rs answers these where the column is known.)
        "default" if a.len() == 2 => arg(1),
        "default" | "charset" | "collation" | "coercibility" => return Err(format!("{}() here is not supported yet", name.to_uppercase())),
        // (text, character set): its bytes there.
        IN_CHARSET => match arg(0) {
            Value::Text(t) => match crate::value::Charset::of(&arg(1).to_text().unwrap_or_default()).encode(&t) {
                Some(b) => Value::Bytes(b),
                None => Value::Text(t),
            },
            v => v,
        },
        OF_MEMBERS | AS_COLUMN | OF_COLLATION | OF_ROW => arg(0),
        INTRODUCED => match (arg(0), arg(1)) {
            // (Four bytes that utf8mb3 cannot read.)
            (Value::Text(t), Value::Text(c)) if c.starts_with("utf8mb3") && t.chars().any(|c| c > '\u{ffff}') => Value::Text(t.chars().map(|c| if c > '\u{ffff}' { "????".into() } else { c.to_string() }).collect()),
            (v, _) => v,
        },
        ENUM_NUMBER | SET_NUMBER => match arg(0) {
            Value::Text(t) => Value::Int(crate::value::Members { set: name == SET_NUMBER, names: a[1..].iter().filter_map(|v| v.to_text()).collect() }.number(&t) as i64),
            v => v,
        },
        "sysdate" if ctx.wall.is_some() => {
            let now = crate::zone::shifted(ctx.wall.as_ref().unwrap(), crate::zone::offset());
            let fsp = arg(0).as_i128().unwrap_or(0).clamp(0, 6) as usize;
            Value::Text(now[..if fsp == 0 { 19 } else { 20 + fsp }].to_string())
        }
        "now" | "current_timestamp" | "localtime" | "localtimestamp" | "sysdate" | "utc_timestamp" => {
            let now = ctx.now_at(arg(0).as_i128().unwrap_or(0).clamp(0, 6) as u8);
            Value::Text(if name == "utc_timestamp" { crate::zone::utc_now(&now) } else { now })
        }
        "utc_date" => Value::Text(crate::zone::utc_now(&ctx.now)[..10].to_string()),
        "curdate" | "current_date" => Value::Text(ctx.now[..10].to_string()),
        "mod" => {
            let divides = divides("mod", &arg(0), &arg(1));
            let r = arith("mod", arg(0), arg(1))?;
            ctx.divided(divides && r.is_null());
            r
        }
        "pow" | "power" | "exp" | "sqrt" | "ln" | "log" | "log2" | "log10" | "pi" | "sign" | "truncate" | "rand" => {
            let r = math_func(name, &a, ctx)?;
            ctx.invalid((name.starts_with("log") || name == "ln") && r.is_null() && !a.iter().any(|v| v.is_null()), 2);
            r
        }
        "field" | "find_in_set" => field_like(name, &a, None),
        "elt" => match arg(0).as_i128() {
            Some(n) if n >= 1 && (n as usize) < a.len() => a[n as usize].clone(),
            _ => Value::Null,
        },
        "substring_index" => match (arg(0).to_text(), arg(1).to_text(), arg(2).as_i128()) {
            (Some(t), Some(d), Some(n)) => Value::Text(substring_index(&t, &d, n)),
            _ => Value::Null,
        },
        // FORMAT converts to a bounded number first (at most the
        // digits of a finite double) and appends at most 30 decimals.
        "format" => {
            let mut way = ('.', Some(','), false);
            if a.len() > 2 {
                let name = arg(2).to_text();
                match name.as_deref().and_then(crate::names::locale) {
                    Some(l) => way = l,
                    None => ctx.more.warn(1649, format!("Unknown locale: '{}'", name.as_deref().unwrap_or("NULL"))),
                }
            }
            // (An `int` in MySQL: 4294967298 is 2.)
            match (arg(0), arg(1).as_i128().map(|d| d.clamp(i64::MIN.into(), i64::MAX.into()) as i32)) {
                (Value::Null, _) | (_, None) => Value::Null,
                (x, Some(d)) => Value::Text(format_number(&x, d.clamp(0, 30) as u8, way)),
            }
        }
        "md5" => raw(&arg(0)).map(|b| Value::Text(crate::hashfn::hex(&crate::hashfn::md5(&b)))).unwrap_or(Value::Null),
        "sha1" | "sha" => raw(&arg(0)).map(|b| Value::Text(crate::hashfn::hex(&crate::hashfn::sha1(&b)))).unwrap_or(Value::Null),
        "sha2" => match (raw(&arg(0)), arg(1).as_i128()) {
            (Some(b), Some(len)) => crate::hashfn::sha2(&b, len).map(|h| Value::Text(crate::hashfn::hex(&h))).unwrap_or(Value::Null),
            _ => Value::Null,
        },
        "to_base64" if a.first().is_some_and(|v| packet::base64(packet::len(v)) > MAX) => return Err(packet::TOO_BIG.into()),
        "to_base64" => raw(&arg(0)).map(|b| Value::Text(crate::hashfn::to_base64(&b))).unwrap_or(Value::Null),
        "from_base64" => arg(0).to_text().and_then(|t| crate::hashfn::from_base64(&t)).map(Value::Bytes).unwrap_or(Value::Null),
        "conv" => match (arg(0).to_text(), arg(1).as_i128(), arg(2).as_i128()) {
            (Some(n), Some(from), Some(to)) => conv(&n, from, to).map(Value::Text).unwrap_or(Value::Null),
            _ => Value::Null,
        },
        "bin" | "oct" => {
            let to = if name == "bin" { 2 } else { 8 };
            match arg(0) {
                Value::Null => Value::Null,
                Value::Bytes(b) => Value::Text(to_base(leading_number(&String::from_utf8_lossy(&b)).as_i128().unwrap_or(0) as i64 as u64, to)),
                // (The digits of the number, as in CONV: BIN(5.7) = '101'.)
                v => conv(&v.to_text().unwrap_or_default(), 10, to.into()).map_or(Value::Null, Value::Text),
            }
        }
        other => return Err(format!("function {}() is not supported yet", other)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Measured on MySQL 8.0.45.
    #[test]
    fn numbers_spelled_in_other_ways() {
        let d = crate::testkit::Db::new();
        for (sql, want) in [
            ("SELECT HEX(1.5), HEX(2.5), HEX(-1.5), HEX(1.4), HEX(1e0), HEX(2.5e0), HEX('1.5'), HEX(-1)", "2|3|FFFFFFFFFFFFFFFE|1|1|2|312E35|FFFFFFFFFFFFFFFF"),
            ("SELECT FORMAT(1234567.891, 2, 'de_DE'), FORMAT(1234567.891, 2, 'fr_FR'), FORMAT(1234567.891, 2, 'de_CH'), FORMAT(1234567.891, 2, 'en_IN'), FORMAT(1234567.891, 2, 'xx')", "1.234.567,89|1234567,89|1'234'567.89|12,34,567.89|1,234,567.89"),
            ("SELECT EXTRACT(DAY_MINUTE FROM '2019-07-02 01:02:03'), EXTRACT(DAY_HOUR FROM CAST('2019-07-02 01:02:03' AS DATETIME)), EXTRACT(HOUR_MINUTE FROM '-50:30:00'), EXTRACT(DAY_SECOND FROM CAST('100:01:02' AS TIME))", "20102|1|-5030|1000102"),
            ("SELECT FLOOR(1.5), CEIL(-1.5), FLOOR(1.5e0), CEIL('1.5x'), FLOOR(X'41'), FLOOR(12345678901234567890.5), CEIL(9223372036854775807.5), FLOOR(NULL), CEIL(-0.5), FLOOR(-0.5)", "1|-1|1|2|65|12345678901234567890|9223372036854775808|NULL|0|-1"),
            ("SELECT X'41'+0, 0x41*2, 5-0x01, X'05'%3, -X'05'", "65|130|4|2|-5"),
            ("SELECT JSON_SEARCH('{\"a\":\"x\",\"b\":{\"a\":\"x\",\"c\":[\"x\",{\"a\":\"x\"}]}}', 'all', 'x', NULL, '$**.c', '$**.a')", "[\"$.b.c[0]\", \"$.b.c[1].a\", \"$.a\", \"$.b.a\"]"),
            ("SELECT JSON_CONTAINS('[1,2]', '[[1,2]]'), JSON_CONTAINS('[[1,2],3]', '[[1]]'), JSON_CONTAINS('[1,[2,[3]]]', '[[3]]'), JSON_CONTAINS('[]', '[[]]'), JSON_CONTAINS('[1]', '[]'), JSON_CONTAINS('[[1],[2]]', '[1,2]')", "0|1|1|0|1|1"),
            ("SELECT CAST(DATE'2020-01-02' AS SIGNED), CAST(TIME'01:02:03.6' AS SIGNED), CAST(TIMESTAMP'2020-01-02 03:04:05.5' AS UNSIGNED), CAST(DATE'2020-01-02' AS DECIMAL(10,1))", "20200102|10204|20200102030406|20200102.0"),
            ("SELECT ABS(18446744073709551615), ABS(X'41'), ABS('-3x')", "18446744073709551615|65|3"),
            ("SELECT ABS(-9223372036854775808)", "ERR BIGINT value is out of range in 'abs(-9223372036854775808)'"),
        ] {
            assert_eq!(d.q(sql), want, "{}", sql);
        }
    }

    #[test]
    fn like_as_a_plain_search_finds_it() {
        // The plain way: every length for every %.
        fn slow(t: &[char], p: &[char], m: TextMode) -> bool {
            let same = |c: &char| t.first().is_some_and(|x| m.compare(&x.to_string(), &c.to_string()).is_eq());
            match p {
                [] => t.is_empty(),
                ['%', rest @ ..] => (0..=t.len()).any(|i| slow(&t[i..], rest, m)),
                ['_', rest @ ..] => !t.is_empty() && slow(&t[1..], rest, m),
                ['\\', c, rest @ ..] => same(c) && slow(&t[1..], rest, m),
                [c, rest @ ..] => same(c) && slow(&t[1..], rest, m),
            }
        }
        let mut seed = 7u64;
        let mut r = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let (texts, pats) = (["a", "A", "b", "é", "ß", "%", "_"], ["a", "B", "%", "%", "_", "é", "s", "\\%", "\\_"]);
        for _ in 0..200_000 {
            let t: String = (0..r(8)).map(|_| texts[r(texts.len())]).collect();
            let p: String = (0..r(7)).map(|_| pats[r(pats.len())]).collect();
            let c = |s: &str| s.chars().collect::<Vec<_>>();
            let m = TextMode::ALL[r(TextMode::ALL.len())];
            assert_eq!(like(&t, &p, m), slow(&c(&t), &c(&p), m), "{:?} {:?} {:?}", t, p, m);
        }
    }
    use crate::Parser;

    fn run(s: &str) -> Value {
        let e = Parser::new(s).unwrap().expr().unwrap();
        let row = |_: Option<&str>, n: &str| match n {
            "a" => Some(Value::Int(10)),
            "b" => Some(Value::Null),
            "d" => Some(Value::Int(6)),
            "sn" => Some(Value::Text("ABC123".into())),
            _ => None,
        };
        eval(&e, &row, &mut Ctx::new(1_798_329_600_000_000, 7)).unwrap()
    }

    #[test]
    fn app_generated_columns() {
        assert_eq!(run("(`a` - coalesce(`b`,0))"), Value::Int(10));
        assert_eq!(run("(`d` in (0,6))"), Value::Int(1));
        assert_eq!(run("crc32(`sn`)"), Value::UInt(crc32(b"ABC123") as u64));
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926); // standard CRC-32 check value
    }

    #[test]
    fn three_valued_logic_and_misc() {
        assert_eq!(run("b = 1"), Value::Null);
        assert_eq!(run("b = 1 OR a = 10"), Value::Int(1));
        assert_eq!(run("b = 1 AND a = 11"), Value::Int(0));
        assert_eq!(run("b IS NULL"), Value::Int(1));
        assert_eq!(run("'Hello' = 'hello'"), Value::Int(1));
        assert_eq!(run("'abc' LIKE 'A%'"), Value::Int(1));
        assert_eq!(run("1.5 + 2"), Value::Dec(35, 1));
        assert_eq!(run("CASE WHEN a > 5 THEN 'big' ELSE 'small' END"), Value::Text("big".into()));
    }

    #[test]
    fn time_format() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00.000000");
        assert_eq!(format_utc(1_798_329_600_123_456), "2026-12-27 00:00:00.123456");
    }
}

/// String functions of MySQL (arguments known not NULL). Positions count
/// characters from 1; a negative SUBSTRING position counts from the end.
fn string_func(name: &str, a: &[Value], binary: bool) -> Result<Value, String> {
    let text = |i: usize| a.get(i).and_then(|v| v.to_text()).unwrap_or_default();
    let int = |i: usize| -> i64 {
        match a.get(i) {
            Some(Value::Int(n)) => *n,
            Some(Value::UInt(n)) => (*n).min(i64::MAX as u64) as i64,
            // (Half to even, as MySQL rounds a DOUBLE.)
            Some(Value::Float(f)) => f.round_ties_even() as i64,
            Some(v) => v.as_f64().map(|f| f.round() as i64).unwrap_or(0),
            None => 0,
        }
    };
    let chars = |s: &str| s.chars().collect::<Vec<char>>();
    let t = |s: String| Value::Text(s);
    Ok(match name {
        "substring" | "substr" | "mid" => {
            let s = chars(&text(0));
            let n = s.len() as i64;
            let pos = int(1);
            let start = if pos > 0 { pos - 1 } else if pos < 0 { n + pos } else { return Ok(t(String::new())) };
            if start < 0 || start >= n {
                return Ok(t(String::new()));
            }
            let len = if a.len() > 2 { int(2).max(0) } else { n };
            t(s[start as usize..start.saturating_add(len).min(n) as usize].iter().collect())
        }
        "left" => t(text(0).chars().take(int(1).max(0) as usize).collect()),
        "right" => {
            let s = chars(&text(0));
            let k = (int(1).max(0) as usize).min(s.len());
            t(s[s.len() - k..].iter().collect())
        }
        "lpad" | "rpad" => {
            let s = text(0);
            let n = int(1);
            if n < 0 {
                return Ok(Value::Null);
            }
            let n = n as usize;
            // Past max_allowed_packet MySQL answers NULL (with a warning).
            if n > MAX {
                return Err(packet::TOO_BIG.into());
            }
            let count = s.chars().count();
            if count >= n {
                return Ok(t(packet::split(&s, n).0.to_owned()));
            }
            let pad = text(2);
            if pad.is_empty() {
                return Ok(t(String::new()));
            }
            let k = n - count;
            let width = pad.chars().count();
            let tail = packet::split(&pad, k % width).0;
            let bytes = (k / width).saturating_mul(packet::text_size(&pad, binary))
                .saturating_add(packet::text_size(tail, binary)).saturating_add(packet::text_size(&s, binary));
            if bytes > MAX {
                return Err(packet::TOO_BIG.into());
            }
            let fill = pad.repeat(k / width) + tail;
            t(if name == "lpad" { fill + &s } else { s + &fill })
        }
        "repeat" => {
            let s = text(0);
            let n = int(1).max(0) as usize;
            if s.is_empty() {
                return Ok(t(s));
            }
            if packet::text_size(&s, binary).saturating_mul(n) > MAX {
                return Err(packet::TOO_BIG.into());
            }
            t(s.repeat(n))
        }
        "space" => {
            let n = int(0).max(0) as usize;
            if n > MAX {
                return Err(packet::TOO_BIG.into());
            }
            t(" ".repeat(n))
        }
        "replace" => {
            let (s, from, to) = (text(0), text(1), text(2));
            if from.is_empty() {
                t(s)
            } else {
                if packet::replace(&s, &from, &to, binary) > MAX {
                    return Err(packet::TOO_BIG.into());
                }
                t(s.replace(&from, &to))
            }
        }
        "insert" => {
            let s = text(0);
            let (pos, len) = (int(1), int(2));
            if pos < 1 {
                return Ok(t(s));
            }
            let (before, rest) = packet::split(&s, pos as usize - 1);
            if rest.is_empty() {
                return Ok(t(s));
            }
            let after = if len < 0 { "" } else { packet::split(rest, len as usize).1 };
            let insert = text(3);
            if [before, &insert, after].iter().map(|s| packet::text_size(s, binary)).sum::<usize>() > MAX {
                return Err(packet::TOO_BIG.into());
            }
            t([before, &insert, after].concat())
        }
        "reverse" => t(text(0).chars().rev().collect()),
        "ltrim" => t(text(0).trim_start_matches(' ').to_string()),
        "rtrim" => t(text(0).trim_end_matches(' ').to_string()),
        "trim" => {
            if a.len() == 1 {
                return Ok(t(text(0).trim_matches(' ').to_string()));
            }
            let (side, rem, mut s) = (text(0), text(1), text(2));
            if rem.is_empty() {
                return Ok(t(s));
            }
            if side != "trailing" {
                while let Some(r) = s.strip_prefix(rem.as_str()) {
                    s = r.to_string();
                }
            }
            if side != "leading" {
                while let Some(r) = s.strip_suffix(rem.as_str()) {
                    s = r.to_string();
                }
            }
            t(s)
        }
        "ascii" => Value::Int(text(0).bytes().next().map_or(0, |b| b as i64)),
        // (nadb's own, for row policies: byte for byte.)
        "starts_with" => Value::Int(i64::from(text(0).starts_with(&text(1)))),
        "strcmp" => {
            Value::Int(crate::rare::texts().compare(&text(0), &text(1)) as i64)
        }
        _ => unreachable!(),
    })
}

/// The bytes a hash or base64 function works on: a binary value as it is, anything else as its text.
fn raw(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::Null => None,
        Value::Bytes(b) => Some(b.clone()),
        v => v.to_text().map(String::into_bytes),
    }
}

/// POW, EXP, SQRT, LN, LOG, LOG2, LOG10, PI, SIGN, TRUNCATE and RAND as MySQL
/// works them out: logs of zero or less and square roots of negatives are
/// NULL; a result too large for a DOUBLE is an error, never infinity.
fn math_func(name: &str, a: &[Value], ctx: &mut Ctx) -> Result<Value, String> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    let f = |i: usize| as_float(&arg(i));
    if name != "pi" && name != "rand" && a.iter().any(|v| v.is_null()) {
        return Ok(Value::Null);
    }
    let finite = |r: f64, what: &str| -> Result<Value, String> {
        if r.is_finite() {
            Ok(Value::Float(r))
        } else {
            Err(format!("DOUBLE value is out of range in '{}'", what))
        }
    };
    let positive = |x: Option<f64>| x.filter(|v| *v > 0.0);
    Ok(match name {
        "pi" => Value::Float(std::f64::consts::PI),
        "rand" => Value::Float((ctx.next() >> 11) as f64 / (1u64 << 53) as f64),
        "pow" | "power" => {
            let (x, y) = (f(0).unwrap_or(0.0), f(1).unwrap_or(0.0));
            // NaN (a negative to a fraction) is refused too, as MySQL.
            return finite(x.powf(y), &format!("pow({},{})", x, y));
        }
        "exp" => {
            let x = f(0).unwrap_or(0.0);
            return finite(x.exp(), &format!("exp({})", x));
        }
        "sqrt" => match f(0) {
            Some(x) if x >= 0.0 => Value::Float(x.sqrt()),
            _ => Value::Null,
        },
        "ln" => positive(f(0)).map(|x| Value::Float(x.ln())).unwrap_or(Value::Null),
        "log2" => positive(f(0)).map(|x| Value::Float(x.log2())).unwrap_or(Value::Null),
        "log10" => positive(f(0)).map(|x| Value::Float(x.log10())).unwrap_or(Value::Null),
        "log" if a.len() >= 2 => match (positive(f(0)), positive(f(1))) {
            (Some(b), Some(x)) if b != 1.0 => Value::Float(x.ln() / b.ln()),
            _ => Value::Null,
        },
        "log" => positive(f(0)).map(|x| Value::Float(x.ln())).unwrap_or(Value::Null),
        "sign" => match exact(&arg(0)) {
            Some((v, _)) => Value::Int(v.signum() as i64),
            None if matches!(arg(0), Value::Big(_)) => Value::Int(if arg(0).as_f64() < Some(0.0) { -1 } else { 1 }),
            None => Value::Int(f(0).map(|x| if x > 0.0 { 1 } else if x < 0.0 { -1 } else { 0 }).unwrap_or(0)),
        },
        "truncate" => {
            let d = arg(1).as_i128().unwrap_or(0).clamp(-81, 30) as i32;
            if let Value::Big(n) = arg(0) {
                return rounded_big(&n, d, true);
            }
            match (exact(&arg(0)), arg(0)) {
                (Some((v, s)), was) => {
                    let whole = matches!(was, Value::Int(_) | Value::UInt(_));
                    if d >= 0 {
                        if whole || i32::from(s) <= d {
                            return Ok(was);
                        }
                        // Toward zero: integer division drops the digits.
                        Value::Dec(10i128.checked_pow((s as i32 - d) as u32).map_or(0, |p| v / p), d as u8)
                    } else {
                        let drop = s as i32 - d;
                        let t = if drop > 38 { 0 } else { v / 10i128.pow(drop as u32) * 10i128.pow((-d) as u32) };
                        match (whole, i64::try_from(t)) {
                            (true, Ok(i)) if matches!(was, Value::Int(_)) => Value::Int(i),
                            (true, Ok(i)) => Value::UInt(i as u64),
                            _ => Value::Dec(t, 0),
                        }
                    }
                }
                (None, _) => {
                    let x = f(0).unwrap_or(0.0);
                    let m = 10f64.powi(d.abs());
                    Value::Float(if d >= 0 { (x * m).trunc() / m } else { (x / m).trunc() * m })
                }
            }
        }
        _ => unreachable!("math_func({})", name),
    })
}

/// SUBSTRING_INDEX(t, delim, n): before the n-th delimiter from the left, or
/// (n < 0) after the n-th from the right. The delimiter matches exactly.
fn substring_index(t: &str, d: &str, n: i128) -> String {
    if d.is_empty() || n == 0 {
        return String::new();
    }
    if n > 0 {
        let mut at = 0;
        for _ in 0..n {
            match t[at..].find(d) {
                Some(p) => at += p + d.len(),
                None => return t.to_string(),
            }
        }
        t[..at - d.len()].to_string()
    } else {
        let mut end = t.len();
        for _ in 0..(-n) {
            match t[..end].rfind(d) {
                Some(p) => end = p,
                None => return t.to_string(),
            }
        }
        t[end + d.len()..].to_string()
    }
}

/// FORMAT(x, d): rounded to d places (half away from zero, as ROUND for
/// exact numbers), its digits in groups as the locale has them.
fn format_number(x: &Value, d: u8, (point, between, indian): (char, Option<char>, bool)) -> String {
    let fixed = match exact(x) {
        Some((v, s)) => {
            // More places than the number has: digits appended as text (in
            // i128 a 38-digit number times 10^d overflowed; review of 23ef1b7).
            // Fewer: divided, so it cannot overflow.
            let r = if d >= s { v } else { crate::value::rescale(v, s, d) };
            let pad = d.saturating_sub(s) as usize;
            let d = d.min(s);
            let neg = r < 0;
            let digits = r.unsigned_abs().to_string();
            let digits = if digits.len() <= d as usize { format!("{}{}", "0".repeat(d as usize + 1 - digits.len()), digits) } else { digits };
            let (int, frac) = digits.split_at(digits.len() - d as usize);
            let dot = if d as usize + pad > 0 { "." } else { "" };
            format!("{}{}{}{}{}", if neg { "-" } else { "" }, int, dot, frac, "0".repeat(pad))
        }
        None => match crate::value::with_places(x, d) {
            Some(v) => {
                let t = v.to_text().unwrap_or_default();
                let has = t.split_once('.').map_or(0, |(_, f)| f.len());
                format!("{}{}{}", t, if has == 0 && d > 0 { "." } else { "" }, "0".repeat(d as usize - has))
            }
            None => format!("{:.*}", d as usize, as_float(x).unwrap_or(0.0)),
        },
    };
    let (sign, rest) = fixed.strip_prefix('-').map(|r| ("-", r)).unwrap_or(("", fixed.as_str()));
    let (int, frac) = rest.split_once('.').map(|(i, f)| (i, Some(f))).unwrap_or((rest, None));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        let left = int.len() - i;
        if i > 0 && (left == 3 || if indian { left > 3 && left % 2 == 1 } else { left % 3 == 0 }) {
            grouped.extend(between);
        }
        grouped.push(c);
    }
    match frac {
        Some(f) => format!("{}{}{}{}", sign, grouped, point, f),
        None => format!("{}{}", sign, grouped),
    }
}

fn to_base(mut n: u64, base: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(std::char::from_digit((n % base as u64) as u32, base).unwrap().to_ascii_uppercase());
        n /= base as u64;
    }
    out.iter().rev().collect()
}

/// CONV(n, from, to): bases 2 to 36. A negative base means signed, as in
/// MySQL; parsing stops at the first character that is not a digit of the base.
fn conv(n: &str, from: i128, to: i128) -> Option<String> {
    let (fb, tb) = (from.unsigned_abs(), to.unsigned_abs());
    // (CONV('', 10, 8) is NULL too, of ' ' it is 0.)
    if n.is_empty() || !(2..=36).contains(&fb) || !(2..=36).contains(&tb) {
        return None;
    }
    // As MySQL's strtoull / strtoll (review of 23ef1b7): a sign either
    // way; past the range the result saturates, never wraps.
    let t = n.trim_start();
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let mut v: u64 = 0;
    let mut over = false;
    for c in digits.chars() {
        match c.to_digit(fb as u32) {
            Some(d) => match v.checked_mul(fb as u64).and_then(|x| x.checked_add(d as u64)) {
                Some(x) => v = x,
                None => over = true,
            },
            None => break,
        }
    }
    let v = if from < 0 {
        // Signed: clamped to the BIGINT range.
        let m = if over { u64::MAX } else { v };
        if neg {
            if m > i64::MAX as u64 + 1 { i64::MIN as u64 } else { (m as i64).wrapping_neg() as u64 }
        } else if m > i64::MAX as u64 {
            i64::MAX as u64
        } else {
            m
        }
    } else if over {
        // Unsigned: too large is the maximum. A negative past 2^64 is 0
        // when its first digit is 0-9 and the maximum when it is a letter,
        // in any base: measured on MySQL 8.0.45 (reviews of c2ef7c6,
        // 4a7b71c and a247373, 209 cases), not derived from its source.
        let letter_first = digits.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        if neg && !letter_first { 0 } else { u64::MAX }
    } else if neg {
        v.wrapping_neg()
    } else {
        v
    };
    Some(if to < 0 && (v as i64) < 0 { format!("-{}", to_base((v as i64).unsigned_abs(), tb as u32)) } else { to_base(v, tb as u32) })
}

/// FIELD and FIND_IN_SET: the 1-based place of the first argument, 0 if it
/// is not there. Text compares under `mode` (the operands' collation).
fn field_like(name: &str, a: &[Value], mode: Option<TextMode>) -> Value {
    if name == "find_in_set" {
        if let Some(Ok(v)) = crate::binfn::func(name, a, &mut |_| Ok(Value::Null)) {
            return v;
        }
    }
    let same = |x: &str, y: &str| compare_in(&Value::Text(x.to_string()), &Value::Text(y.to_string()), mode) == Some(Ordering::Equal);
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    if name == "find_in_set" {
        return match (arg(0).to_text(), arg(1).to_text()) {
            (Some(x), Some(list)) if !x.contains(',') => Value::Int(list.split(',').position(|e| same(e, &x)).map(|p| p as i64 + 1).unwrap_or(0)),
            (Some(_), Some(_)) => Value::Int(0),
            _ => Value::Null,
        };
    }
    let x = arg(0);
    if x.is_null() {
        return Value::Int(0);
    }
    // As MySQL: all strings compare as strings, all numbers as numbers,
    // and a mix as doubles (FIELD('01', 1) = 1; review of 23ef1b7).
    let texts = a.iter().all(|v| v.is_null() || matches!(v, Value::Text(_) | Value::Bytes(_)));
    let numbers = a.iter().all(|v| v.is_null() || is_numeric(v));
    let pos = a.iter().skip(1).position(|v| {
        !v.is_null()
            && if texts {
                compare_in(v, &x, mode) == Some(Ordering::Equal)
            } else if numbers {
                compare(v, &x) == Some(Ordering::Equal)
            } else {
                as_float(v).unwrap_or(0.0) == as_float(&x).unwrap_or(0.0)
            }
    });
    Value::Int(pos.map(|p| p as i64 + 1).unwrap_or(0))
}

#[test]
fn the_clock_by_hand() {
    for t in [0, 1, 999_999, 951_782_399_999_999, 951_782_400_000_000, 1_709_164_800_000_001, 4_102_444_799_123_456, 253_402_300_799_999_999] {
        let secs = (t / 1_000_000) as i64;
        let text = format_utc(t);
        assert_eq!(text.len(), 26);
        assert_eq!(text[11..], format!("{:02}:{:02}:{:02}.{:06}", secs % 86_400 / 3600, secs / 60 % 60, secs % 60, t % 1_000_000));
    }
    assert_eq!(format_utc(951_782_400_000_000), "2000-02-29 00:00:00.000000");
    assert_eq!(format_utc(253_402_300_799_999_999), "9999-12-31 23:59:59.999999");
    assert_eq!(format_utc(253_402_300_800_000_000), "10000-01-01 00:00:00.000000");
}
