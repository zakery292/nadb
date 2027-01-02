//! `SET time_zone = '+02:00'`: NOW() and TIMESTAMP columns in the time of the
//! connection. A TIMESTAMP is stored in UTC, in its row and in every key. A
//! statement of a connection with an offset runs on a reader that shows rows
//! and keys in local time (`Local`), and what it writes is taken back to UTC
//! at the end. As the offset is the same for every row, keys keep their
//! order, so plans, unique keys, foreign keys and conditions need not know.
//! Without an offset nothing of this is in the way.
//!
//! In a named zone (tz.rs) one hour a year reads the same as the one before.
//! A time in the later one is marked (`LATER` for the space between date and
//! time) in the rows and keys `Local` shows, so that they can go back. What
//! reads a table's rows takes the marks off and keeps the marked text in a
//! hidden column (`second_of`): as in MySQL a time is what the clock says,
//! but in ORDER BY, UNIX_TIMESTAMP(column), a key and a row written again.

use crate::ast::{Expr, Lit};
use crate::catalog::{Catalog, ParWork, Reader, TableDef};
use crate::dates::{civil, days_of};
use crate::eval::Ctx;
use crate::exec::{Batch, Session};
use crate::value::{key_part_len, row_cells, Raw, Value};
use crate::tz;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

thread_local! {
    static EAST: Cell<i32> = const { Cell::new(0) };
    /// NOW() is a time of the later hour.
    static SECOND: Cell<bool> = const { Cell::new(false) };
}

/// Minutes east of UTC of the statement running on this thread, or the
/// number of its zone. (`-offset()` is the way back to UTC.)
pub(crate) fn offset() -> i32 {
    EAST.get()
}

/// Sets the offset of this thread until it is dropped.
pub(crate) struct Zone(i32);
impl Zone {
    pub(crate) fn new(east: i32) -> Zone {
        Zone(EAST.replace(east))
    }
}
impl Drop for Zone {
    fn drop(&mut self) {
        EAST.set(self.0);
    }
}

/// The time of a statement, for its other threads.
#[derive(Clone)]
pub(crate) struct Here(i32, bool, tz::Known, u8, u16, u8);
pub(crate) fn here() -> Here {
    Here(offset(), SECOND.get(), tz::known(), crate::rare::div(), crate::rare::number(), crate::rare::zeros())
}
/// This thread runs a part of that statement until it is dropped.
pub(crate) struct There(Here, #[allow(dead_code)] crate::rare::Digits);
impl Here {
    pub(crate) fn enter(&self) -> There {
        There(Here(EAST.replace(self.0), SECOND.replace(self.1), tz::know(self.2.clone()), 0, self.4, self.5), crate::rare::Digits::there(self.3, self.4, self.5))
    }
}
impl Drop for There {
    fn drop(&mut self) {
        EAST.set(self.0.0);
        SECOND.set(self.0.1);
        tz::know(std::mem::take(&mut self.0.2));
    }
}

/// Between date and time of a time in the later of two equal hours.
const LATER: u8 = 0x1f;

pub(crate) fn named() -> bool {
    tz::is_named(offset())
}

fn is_marked(t: &[u8]) -> bool {
    t.get(10) == Some(&LATER) && t.len() >= 16 && t[4] == b'-' && t[7] == b'-' && t[13] == b':'
}

/// Is this a time of the later hour?
pub(crate) fn is_later(v: &Value) -> bool {
    matches!(v, Value::Text(t) if is_marked(t.as_bytes()))
}

fn put_mark(t: &str, mark: u8) -> String {
    let mut b = t.as_bytes().to_vec();
    if let Some(x) = b.get_mut(10) {
        *x = mark;
    }
    String::from_utf8(b).unwrap_or_else(|_| t.to_string())
}

/// What the clock says.
pub(crate) fn clock(v: Value) -> Value {
    match v {
        Value::Text(t) if named() && is_marked(t.as_bytes()) => Value::Text(put_mark(&t, b' ')),
        v => v,
    }
}
/// The same of a text in a row; None: as it is.
pub(crate) fn clock_text(t: &[u8]) -> Option<Vec<u8>> {
    (is_marked(t) && named()).then(|| {
        let mut t = t.to_vec();
        t[10] = b' ';
        t
    })
}

/// The present, for a TIMESTAMP that takes it by DEFAULT or ON UPDATE.
pub(crate) fn present(v: Value) -> Value {
    match v {
        Value::Text(t) if SECOND.get() => Value::Text(put_mark(&t, LATER)),
        v => v,
    }
}

/// NOW() in UTC.
pub(crate) fn utc_now(now: &str) -> String {
    shifted(&if SECOND.get() { put_mark(now, LATER) } else { now.to_string() }, -offset())
}

/// `v`, made of `from`, a text with an offset (+01:00): that says which hour.
pub(crate) fn exact(from: &Value, v: Value) -> Value {
    match (from, &v) {
        (Value::Text(f), Value::Text(t)) if named() => match crate::dates::utc_of(f) {
            Some(us) if tz::local(us.div_euclid(1_000_000), offset()).1 => Value::Text(put_mark(t, LATER)),
            _ => v,
        },
        _ => v,
    }
}

/// Did the clock jump over this time? Then the time it jumped to.
pub(crate) fn jumped(v: &Value) -> Option<Value> {
    let Value::Text(t) = v else { return None };
    let s = seconds(t.as_bytes()).filter(|_| named())?;
    let (utc, there) = tz::utc((s, false), offset());
    (!there).then(|| Value::Text(write_seconds(tz::local(utc, offset()).0) + &".000000"[..t.len().saturating_sub(19).min(7)]))
}

/// The hidden column that has a TIMESTAMP marked, if its time is of the
/// later hour (NULL if not).
const SECOND_OF: &str = "\u{0}second:";
pub(crate) fn second_of(column: &str) -> String {
    format!("{}{}", SECOND_OF, column)
}

/// A table as its rows are read in a named zone.
pub(crate) fn with_seconds(t: Arc<TableDef>) -> Arc<TableDef> {
    if !named() || !has_stamp(&t) {
        return t;
    }
    let mut t = (*t).clone();
    let more: Vec<_> = t.columns.iter().filter(|c| c.stamp).map(|c| crate::catalog::ColDef { name: second_of(&c.name), kind: c.kind.clone(), stamp: false, shown: crate::recast::Shown::default(), nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false }).collect();
    t.columns.extend(more);
    Arc::new(t)
}
/// The table itself.
pub(crate) fn without_seconds(t: &Arc<TableDef>) -> Arc<TableDef> {
    let n = seconds_from(t);
    if n == t.columns.len() {
        return t.clone();
    }
    let mut t = (**t).clone();
    t.columns.truncate(n);
    Arc::new(t)
}
fn seconds_from(t: &TableDef) -> usize {
    let n = t.columns.iter().rev().take_while(|c| c.name.starts_with(SECOND_OF)).count();
    t.columns.len() - n
}

/// Each TIMESTAMP and its hidden column.
pub(crate) fn seconds_in(t: &TableDef) -> Vec<(usize, usize)> {
    t.columns.iter().enumerate().filter(|(_, c)| c.stamp).map(|(i, _)| i).zip(seconds_from(t)..t.columns.len()).collect()
}
/// A row as it was read: marks go to the hidden columns.
pub(crate) fn unmark(of: &[(usize, usize)], row: &mut [Value]) {
    for &(c, h) in of {
        if is_later(&row[c]) {
            row[h] = row[c].clone();
            row[c] = clock(std::mem::replace(&mut row[c], Value::Null));
        } else {
            // (The row may be one that another was read into: P281.)
            row[h] = Value::Null;
        }
    }
}
/// A row to write: the marks back (but on the columns `set`), and no hidden
/// columns.
pub(crate) fn mark(t: &TableDef, mut row: Vec<Value>, set: &[usize]) -> Vec<Value> {
    for (c, h) in seconds_in(t) {
        if !set.contains(&c) && !row[h].is_null() {
            row[c] = std::mem::replace(&mut row[h], Value::Null);
        }
    }
    row.truncate(seconds_from(t));
    row
}

/// A function of a column: the moment a TIMESTAMP is, in UTC, to sort by.
pub(crate) const MOMENT: &str = "\u{1}moment";
pub(crate) fn moment(e: &Expr, stamp: bool) -> Expr {
    if stamp && named() { Expr::Func(MOMENT.into(), vec![e.clone()]) } else { e.clone() }
}
/// Is a column's time of the later hour?
pub(crate) fn is_second(q: Option<&str>, n: &str, row: &dyn Fn(Option<&str>, &str) -> Option<Value>) -> bool {
    !n.starts_with('@') && (row(q, n).is_some_and(|v| is_later(&v)) || row(q, &second_of(n)).is_some_and(|h| !h.is_null()))
}
/// The moment of a column's value; `row` as in `eval`.
pub(crate) fn moment_of(q: Option<&str>, n: &str, row: &dyn Fn(Option<&str>, &str) -> Option<Value>) -> Option<Value> {
    let v = row(q, n)?;
    let v = if is_later(&v) { v } else { row(q, &second_of(n)).filter(|h| !h.is_null()).unwrap_or(v) };
    Some(in_utc(v))
}
fn in_utc(v: Value) -> Value {
    match v {
        Value::Text(t) => Value::Text(shifted(&t, -offset())),
        v => v,
    }
}
/// The moment of any value (`v`: what `e` gives).
pub(crate) fn moment_as(e: &Expr, v: Value) -> Value {
    in_utc(sought(e, &|_, _| None).unwrap_or(v))
}
/// An outer row's TIMESTAMP as a literal that says which moment it is; None:
/// it is no TIMESTAMP (or the zero date).
pub(crate) fn moment_lit(q: Option<&str>, n: &str, fsp: u8, row: &dyn Fn(Option<&str>, &str) -> Option<Value>) -> Option<Expr> {
    if !named() || n.starts_with('@') {
        return None;
    }
    row(q, &second_of(n))?;
    let t = moment_of(q, n, row)?.to_text()?;
    seconds(t.as_bytes())?;
    let e = Box::new(Expr::Lit(Lit::Str(t + "+00:00")));
    Some(Expr::Func(crate::eval::AS_COLUMN.into(), vec![Expr::Cast { e, ty: format!("datetime({})", fsp) }]))
}
/// The moment in what `moment_lit` made (nobody can write that).
fn lit_moment(e: &Expr) -> Option<&str> {
    let Expr::Func(f, a) = e else { return None };
    let (true, [Expr::Cast { e, .. }]) = (f == crate::eval::AS_COLUMN, a.as_slice()) else { return None };
    if let Expr::Lit(Lit::Str(t)) = &**e { t.strip_suffix("+00:00") } else { None }
}
pub(crate) fn is_moment(e: &Expr) -> bool {
    lit_moment(e).is_some()
}
/// The value to look for in a key of a TIMESTAMP, if it is known which of
/// two equal hours is meant: that of another TIMESTAMP.
pub(crate) fn sought(e: &Expr, row: &dyn Fn(Option<&str>, &str) -> Option<Value>) -> Option<Value> {
    if !named() {
        return None;
    }
    match e {
        Expr::Col(q, n) if !n.starts_with('@') => match row(q.as_deref(), &second_of(n))? {
            Value::Null => row(q.as_deref(), n),
            h => Some(h),
        },
        e => lit_moment(e).map(|t| Value::Text(shown(t))),
    }
}

/// A function of two TIMESTAMPs whose clocks say the same: are they in the
/// same hour? True if one is NULL (moments.rs).
pub(crate) const SAME: &str = "\u{1}same moment";
pub(crate) fn same(a: &Expr, b: &Expr, row: &dyn Fn(Option<&str>, &str) -> Option<Value>) -> bool {
    match (sought(a, row), sought(b, row)) {
        (Some(a), Some(b)) => a.is_null() || b.is_null() || is_later(&a) == is_later(&b),
        _ => true,
    }
}

/// The same time in the later hour, if it is there twice.
pub(crate) fn later(v: &Value) -> Option<Value> {
    let Value::Text(t) = v else { return None };
    let s = seconds(t.as_bytes()).filter(|_| named() && !is_later(v))?;
    (tz::utc((s, true), offset()).0 != tz::utc((s, false), offset()).0).then(|| Value::Text(put_mark(t, LATER)))
}
/// The end of a range that goes to `v`: past the hour that is there twice,
/// if `v` is in it. (Marked times are not in the order of their texts.)
pub(crate) fn range_end(v: &Value) -> Option<Value> {
    let Value::Text(t) = v else { return None };
    tz::single_after(seconds(t.as_bytes()).filter(|_| named())?, offset()).map(|s| Value::Text(write_seconds(s)))
}
pub(crate) fn twice(v: &Value) -> bool {
    is_later(v) || later(v).is_some()
}

/// `YYYY-MM-DD HH:MM[:SS]...` in seconds since 1970, if it is a date.
fn seconds(t: &[u8]) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| t[r].iter().try_fold(0i64, |n, c| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0')));
    if t.len() < 16 || [t[4], t[7], t[13]] != [b'-', b'-', b':'] || !matches!(t[10], b' ' | LATER) {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let s = if t.len() >= 19 { num(17..19)? } else { 0 };
    (mo > 0 && d > 0).then_some(days_of(y, mo, d) * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + s)
}
fn write_seconds(s: i64) -> String {
    let (y, mo, d) = civil(s.div_euclid(86_400));
    let t = s.rem_euclid(86_400);
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, mo, d, t / 3600, t / 60 % 60, t % 60)
}

/// `shift` in a named zone: to local time (marked), or to UTC.
fn shift_named(t: &mut [u8], zone: i32) -> bool {
    let Some(s) = seconds(t) else { return false };
    let (to, later) = if zone > 0 { tz::local(s, zone) } else { (tz::utc((s, t[10] == LATER), -zone).0, false) };
    let (y, mo, d) = civil(to.div_euclid(86_400));
    if !(1..=9999).contains(&y) {
        return false;
    }
    let r = to.rem_euclid(86_400);
    two(t, 0, y / 100);
    two(t, 2, y % 100);
    two(t, 5, mo as i64);
    two(t, 8, d as i64);
    t[10] = if later { LATER } else { b' ' };
    two(t, 11, r / 3600);
    two(t, 14, r / 60 % 60);
    if t.len() >= 19 {
        two(t, 17, r % 60);
    }
    true
}

/// The bytes of a time the clock jumped over, as the end of a range: those
/// of the jump.
fn jump(t: &[u8], zone: i32) -> Option<Vec<u8>> {
    let (utc, there) = tz::utc((seconds(t)?, t[10] == LATER), -zone);
    (!there).then(|| write_seconds(utc).into_bytes())
}

fn two(t: &mut [u8], at: usize, n: i64) {
    t[at] = b'0' + (n / 10) as u8;
    t[at + 1] = b'0' + (n % 10) as u8;
}

/// Move `YYYY-MM-DD HH:MM...` by whole minutes, where it lies (its length
/// and its seconds stay), or into or out of a named zone. False: it is no such text, or a zero date, or
/// would leave the years 1 to 9999.
pub(crate) fn shift(t: &mut [u8], minutes: i32) -> bool {
    if tz::is_named(minutes) {
        return shift_named(t, minutes);
    }
    let num = |r: std::ops::Range<usize>, t: &[u8]| t[r].iter().try_fold(0i64, |n, c| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0')));
    if t.len() < 16 || [t[4], t[7], t[10], t[13]] != [b'-', b'-', b' ', b':'] {
        return false;
    }
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi)) = (num(0..4, t), num(5..7, t), num(8..10, t), num(11..13, t), num(14..16, t)) else { return false };
    if mo == 0 || d == 0 {
        return false;
    }
    let mut m = h * 60 + mi + i64::from(minutes);
    // (A long read moves every row: P190. Most stay on their day.)
    if !(0..1440).contains(&m) || y == 0 {
        let at = days_of(y, mo, d) * 1440 + m;
        let (y, mo, d) = civil(at.div_euclid(1440));
        if !(1..=9999).contains(&y) {
            return false;
        }
        m = at.rem_euclid(1440);
        two(t, 0, y / 100);
        two(t, 2, y % 100);
        two(t, 5, mo as i64);
        two(t, 8, d as i64);
    }
    two(t, 11, m / 60);
    two(t, 14, m % 60);
    true
}

pub(crate) fn shifted(t: &str, minutes: i32) -> String {
    let mut b = t.as_bytes().to_vec();
    if shift(&mut b, minutes) && tz::is_named(minutes) {
        b[10] = b' ';
    }
    String::from_utf8(b).unwrap_or_else(|_| t.to_string())
}

/// A time of UTC as `Local` shows it, marked if need be.
pub(crate) fn shown(t: &str) -> String {
    let mut b = t.as_bytes().to_vec();
    shift(&mut b, offset());
    String::from_utf8(b).unwrap_or_else(|_| t.to_string())
}

pub(crate) fn shift_row(t: &TableDef, row: &mut [u8], minutes: i32) {
    let base = row.as_ptr() as usize;
    let mut at = Vec::new();
    let _ = row_cells(row, &mut |i, v| {
        if let (Some(true), Raw::Text(s)) = (t.columns.get(i).map(|c| c.stamp), v) {
            at.push((s.as_ptr() as usize - base, s.len()));
        }
        Ok(true)
    });
    for (from, len) in at {
        shift(&mut row[from..from + len], minutes);
    }
}

/// Key parts from `pos` on. A bound may end anywhere, and its last byte may
/// be one up (`prefix_end`).
fn shift_parts<'a>(t: &TableDef, parts: impl Iterator<Item = &'a crate::catalog::Part>, k: &mut Vec<u8>, mut pos: usize, minutes: i32) {
    for p in parts {
        if pos >= k.len() {
            return;
        }
        let c = &t.columns[p.col];
        let len = key_part_len(&k[pos..], &c.kind, p.desc);
        if c.stamp {
            let end = len.map_or(k.len(), |l| pos + l);
            let part = &mut k[pos..end];
            let turn = |b: &mut [u8]| if p.desc { b.iter_mut().for_each(|x| *x = !*x) };
            turn(part);
            // The last digit may be one up, or down in a key that goes down:
            // 9 + 1 is `:`, 0 - 1 is `/`. In a zone with a name that is no
            // time to look up, so it is taken back until it is moved.
            let up = match part.last() {
                Some(b':') if len.is_none() && part.len() >= 20 => 1,
                Some(b'/') if len.is_none() && part.len() >= 20 => u8::MAX,
                _ => 0,
            };
            let last = part.len() - 1;
            part[last] = part[last].wrapping_sub(up);
            // (Only the end of a range can be such a time.)
            if let Some(j) = if part[0] == 1 && minutes < 0 && tz::is_named(minutes) { jump(&part[1..], minutes) } else { None } {
                k.truncate(pos + 1);
                k[pos] = 1;
                k.extend_from_slice(&j);
                if p.desc {
                    turn(&mut k[pos..]);
                    *k = crate::catalog::prefix_end(k);
                }
                return;
            }
            let mut cut = None;
            if part[0] == 1 && !shift(&mut part[1..], minutes) && !p.desc {
                cut = day_bound(&part[1..], minutes);
            }
            part[last] = part[last].wrapping_add(up);
            turn(part);
            if let Some(b) = cut {
                k.truncate(pos + 1);
                k.extend_from_slice(&b);
                return;
            }
        }
        match len {
            Some(l) => pos += l,
            None => return,
        }
    }
}

/// A bound made of a day only: before all its times, or after them if the
/// byte behind says so. (Its last digit may be one up: `:` is 9 + 1.)
fn day_bound(b: &[u8], minutes: i32) -> Option<Vec<u8>> {
    let mut day = b.get(..10)?.to_vec();
    let mut later = b.get(10).is_some_and(|c| *c > b' ');
    if day[9] == b':' {
        day[9] = b'9';
        later = true;
    }
    day.extend_from_slice(b" 00:00");
    if tz::is_named(minutes) {
        if later {
            shift(&mut day, 1440);
        }
        day.extend_from_slice(b":00");
        return shift(&mut day, minutes).then_some(day);
    }
    shift(&mut day, minutes + if later { 1440 } else { 0 }).then_some(day)
}

/// The tables of a catalog that have a TIMESTAMP, and how far to move them
/// for the one who reads.
struct Stamps {
    tables: HashMap<u32, Arc<TableDef>>,
    /// (Tables under row policies stand under other ids.)
    rows: Option<Arc<crate::query::policy::Rows>>,
    east: i32,
}

impl Stamps {
    fn new(cat: &Catalog, east: i32) -> Stamps {
        Stamps { tables: cat.all().filter(|t| has_stamp(t)).map(|t| (t.id, t.clone())).collect(), rows: cat.rows.clone(), east }
    }
    fn table(&self, key: &[u8]) -> Option<&Arc<TableDef>> {
        let id = u32::from_be_bytes(key.get(..4)?.try_into().ok()?);
        self.tables.get(&self.rows.as_ref().and_then(|r| r.real(id)).map_or(id, |t| t.id))
    }
    fn key(&self, t: &TableDef, k: &mut Vec<u8>, minutes: i32) {
        let Some(ix) = k.get(4..6).map(|b| u16::from_be_bytes([b[0], b[1]])) else { return };
        match (ix, t.indexes.iter().find(|x| x.id == ix)) {
            (0, _) => shift_parts(t, t.pk.iter(), k, 6, minutes),
            // (Entries that need not be unique end with the primary key.)
            (_, Some(x)) => shift_parts(t, x.stored().iter().chain(&t.pk), k, 6, minutes),
            _ => {}
        }
    }
    /// The value under `key`: a row, or the primary key an index names.
    fn value(&self, t: &TableDef, key: &[u8], v: &mut Vec<u8>, minutes: i32) {
        if key.get(4..6) == Some(&[0, 0]) {
            shift_row(t, v, minutes);
        } else if !v.is_empty() {
            shift_parts(t, t.pk.iter(), v, 0, minutes);
        }
    }
    fn bound(&self, k: &[u8]) -> Vec<u8> {
        let mut k = k.to_vec();
        if let Some(t) = self.table(&k) {
            self.key(t, &mut k, -self.east);
        }
        k
    }
    /// Has the index these keys are of a TIMESTAMP in it?
    fn in_keys(&self, t: &TableDef, start: &[u8]) -> bool {
        let stamp = |parts: &[crate::catalog::Part]| parts.iter().any(|p| t.columns[p.col].stamp);
        start.get(4..6) != Some(&[0, 0]) || stamp(&t.pk)
    }
    fn local(&self, t: &TableDef, k: &mut Vec<u8>, v: &mut Vec<u8>) {
        self.value(t, k, v, self.east);
        self.key(t, k, self.east);
    }
    /// What a statement wrote, in UTC.
    fn utc(&self, b: Batch) -> Batch {
        let mut o = Batch::default();
        for (mut k, mut v) in b.changes {
            if let Some(t) = self.table(&k) {
                if let Some(v) = &mut v {
                    self.value(t, &k, v, -self.east);
                }
                self.key(t, &mut k, -self.east);
            }
            o.changes.insert(k, v);
        }
        o
    }
}

pub(crate) fn has_stamp(t: &TableDef) -> bool {
    t.columns.iter().any(|c| c.stamp)
}

/// A reader in local time.
struct Local<'a> {
    rd: crate::catalog::RowsBy<'a>,
    of: Arc<Stamps>,
}

impl Reader for Local<'_> {
    fn index_only(&self, table: u32) -> bool {
        self.of.table(&table.to_be_bytes()).is_none() && self.rd.rd().index_only(table)
    }
    fn recorded(&self) -> bool {
        self.rd.rd().recorded()
    }
    fn refused(&self, k: &[u8]) {
        self.rd.rd().refused(&self.of.bound(k))
    }
    fn narrow<'b>(&'b self, table: u32, need: &[bool]) -> Option<Box<dyn Reader + 'b>> {
        let rd = self.rd.rd().narrow(table, need)?;
        // (No time in it: a row and its key are the same here and there.)
        if self.of.table(&table.to_be_bytes()).is_none() {
            return Some(rd);
        }
        Some(Box::new(Local { rd: crate::catalog::RowsBy::Short(rd), of: self.of.clone() }))
    }
    fn takes(&self) -> bool {
        self.rd.rd().takes()
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let mut v = self.rd.rd().get(&self.of.bound(key))?;
        if let Some(t) = self.of.table(key) {
            self.of.value(t, key, &mut v, self.of.east);
        }
        Some(v)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let (start, end) = (self.of.bound(start), self.of.bound(end));
        if start < end { self.moved(self.rd.rd().scan(&start, &end, limit)) } else { Vec::new() }
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let (start, end) = (self.of.bound(start), self.of.bound(end));
        if start < end { self.moved(self.rd.rd().scan_rev(&start, &end, limit)) } else { Vec::new() }
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let (start, end) = (self.of.bound(start), self.of.bound(end));
        if start >= end {
            return (Vec::new(), false);
        }
        let (page, more) = self.rd.rd().scan_page(&start, &end, limit, back);
        (self.moved(page), more)
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        let Some(t) = self.of.table(start) else { return self.rd.rd().visit(start, end, f) };
        let mut moved = Moved::new(&self.of, t, start);
        self.rd.rd().visit(&self.of.bound(start), &self.of.bound(end), &mut |k, v| moved.show(k, v, f));
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        match self.of.table(start) {
            None => self.rd.rd().visit_where(start, end, keep, f),
            Some(t) => {
                // The store tests the rows, on several threads: each moves a
                // row of its own (and only the rows kept are moved again).
                let first = start.get(4..6) == Some(&[0, 0]);
                let of = &self.of;
                let local = |v: &[u8]| {
                    thread_local!(static ROW: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) });
                    // (Of its store's threads: only simple tests run there.)
                    let _zone = Zone::new(of.east);
                    let mut row = ROW.take();
                    row.clear();
                    row.extend_from_slice(v);
                    of.value(t, if first { &[0; 6] } else { &[1; 6] }, &mut row, of.east);
                    let kept = keep(&row);
                    ROW.set(row);
                    kept
                };
                let mut moved = Moved::new(&self.of, t, start);
                self.rd.rd().visit_where(&self.of.bound(start), &self.of.bound(end), &local, &mut |k, v| moved.show(k, v, f));
            }
        }
    }
    fn parallel(&self, start: &[u8], end: &[u8], work: &ParWork) -> bool {
        let Some(t) = self.of.table(start) else { return self.rd.rd().parallel(start, end, work) };
        let of = &self.of;
        self.rd.rd().parallel(&of.bound(start), &of.bound(end), &|rows| {
            let mut moved = Moved::new(of, t, start);
            work(&mut |f| rows(&mut |at, k, v| moved.show(k, v, &mut |k, v| f(at, k, v))))
        })
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        let at: Vec<Vec<u8>> = keys.iter().map(|k| self.of.bound(k)).collect();
        // (A key can hold times, whose order here is not the one there.)
        if !at.is_sorted() {
            return None;
        }
        let mut found = self.rd.rd().get_sorted(&at.iter().map(|k| &k[..]).collect::<Vec<_>>())?;
        for (k, v) in keys.iter().zip(&mut found) {
            if let (Some(t), Some(Some(v))) = (self.of.table(k), v) {
                self.of.value(t, k, v, self.of.east);
            }
        }
        Some(found)
    }
    fn about(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        match self.of.table(start) {
            None => self.rd.rd().about(start, end),
            Some(_) => self.rd.rd().about(&self.of.bound(start), &self.of.bound(end)),
        }
    }
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        match self.of.table(start) {
            None => self.rd.rd().rough(start, end),
            Some(_) => self.rd.rd().rough(&self.of.bound(start), &self.of.bound(end)),
        }
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        match self.of.table(start) {
            None => self.rd.rd().inside(start, end),
            Some(_) => self.rd.rd().inside(&self.of.bound(start), &self.of.bound(end)),
        }
    }
    fn tally(&self, start: &[u8], end: &[u8]) -> usize {
        self.rd.rd().tally(&self.of.bound(start), &self.of.bound(end))
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        self.rd.rd().count(&self.of.bound(start), &self.of.bound(end))
    }
}

/// Rows a store lends, one after another, in local time.
struct Moved<'a> {
    of: &'a Stamps,
    t: &'a TableDef,
    keys: bool,
    k: Vec<u8>,
    v: Vec<u8>,
}

impl<'a> Moved<'a> {
    fn new(of: &'a Stamps, t: &'a TableDef, start: &[u8]) -> Moved<'a> {
        Moved { of, t, keys: of.in_keys(t, start), k: Vec::new(), v: Vec::new() }
    }
    fn show(&mut self, k: &[u8], v: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> bool {
        self.v.clear();
        self.v.extend_from_slice(v);
        self.of.value(self.t, k, &mut self.v, self.of.east);
        if !self.keys {
            return f(k, &self.v);
        }
        self.k.clear();
        self.k.extend_from_slice(k);
        self.of.key(self.t, &mut self.k, self.of.east);
        f(&self.k, &self.v)
    }
}

impl Local<'_> {
    fn moved(&self, mut page: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<(Vec<u8>, Vec<u8>)> {
        for (k, v) in &mut page {
            if let Some(t) = self.of.table(k) {
                self.of.local(t, k, v);
            }
        }
        page
    }
}

/// Is the time of this session another than UTC, and not yet arranged for?
fn needed(s: &Session) -> bool {
    s.offset != 0 && offset() == 0
}

/// SET timestamp: the statement's time is what the client says. Was it to be
/// put there? (Then `wall` has the time it is.)
fn set_clock(ctx: &mut Ctx, s: &Session) -> bool {
    let put = s.stamp != 0 && ctx.wall.is_none();
    if put {
        ctx.wall = Some(std::mem::replace(&mut ctx.now, crate::eval::format_utc(s.stamp)));
    }
    put
}

/// Run a read in the session's time.
pub(crate) fn read<T>(cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, f: impl FnOnce(&dyn Reader, &mut Ctx) -> Result<T, String>) -> Result<T, String> {
    if set_clock(ctx, s) {
        let r = read(cat, rd, ctx, s, f);
        ctx.now = ctx.wall.take().expect("put there");
        return r;
    }
    tz::reading(cat, rd, || {
        if !needed(s) {
            return f(rd, ctx);
        }
        let _zone = enter(s, &ctx.now)?;
        let now = shifted(&ctx.now, offset());
        let utc = std::mem::replace(&mut ctx.now, now);
        let r = f(&Local { rd: crate::catalog::RowsBy::All(rd), of: Arc::new(Stamps::new(cat, offset())) }, ctx);
        ctx.now = utc;
        // (An error may tell a value of a row.)
        r.map_err(|e| if named() { e.replace(LATER as char, " ") } else { e })
    })
}

/// This thread is in the session's zone until it is dropped; `now` in UTC.
pub(crate) fn enter(s: &Session, now: &str) -> Result<There, String> {
    let east = tz::of(s)?;
    let later = tz::is_named(east) && seconds(now.as_bytes()).is_some_and(|n| tz::local(n, east).1);
    Ok(Here(east, later, tz::known(), crate::rare::div(), crate::rare::number(), crate::rare::zeros()).enter())
}

/// Run a write in the session's time; its batch is in UTC.
pub(crate) fn write<T>(cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, f: impl FnOnce(&dyn Reader, &mut Ctx) -> Result<(Batch, T), String>) -> Result<(Batch, T), String> {
    // (One inside another leaves it to that.)
    let outer = needed(s);
    read(cat, rd, ctx, s, |rd, ctx| {
        let (b, r) = f(rd, ctx)?;
        Ok((if outer { Stamps::new(cat, offset()).utc(b) } else { b }, r))
    })
}

/// Run a further piece of a write, on top of `batch` (in UTC).
pub(crate) fn write_more<T>(cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch, f: impl FnOnce(&dyn Reader, &mut Ctx, &mut Batch) -> Result<T, String>) -> Result<T, String> {
    if set_clock(ctx, s) {
        let r = write_more(cat, rd, ctx, s, batch, f);
        ctx.now = ctx.wall.take().expect("put there");
        return r;
    }
    if !needed(s) {
        return tz::reading(cat, rd, || f(rd, ctx, batch));
    }
    let (more, r) = {
        let over = Over { rd, batch };
        write(cat, &over, ctx, s, |rd, ctx| {
            let mut b = Batch::default();
            f(rd, ctx, &mut b).map(|r| (b, r))
        })?
    };
    batch.changes.extend(more.changes);
    Ok(r)
}

/// A CREATE TABLE ... SELECT or an ALTER TABLE in the session's time.
pub(crate) fn define<T>(old: Option<&str>, name: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, f: impl FnOnce(&dyn Reader, &mut Ctx) -> Result<(Batch, T), String>) -> Result<(Batch, T), String> {
    let outer = needed(s);
    read(cat, rd, ctx, s, |local, ctx| {
        let (b, r) = f(local, ctx)?;
        if !outer {
            return Ok((b, r));
        }
        let after = Catalog::load(&Over { rd, batch: &b })?;
        let (old, new) = (old.and_then(|n| cat.get(n)), after.get(name));
        if let Some(new) = new {
            refuse_default(new, old.map(|t| &**t))?;
        }
        let writes = |t: &Arc<TableDef>| has_stamp(t) && b.changes.keys().any(|k| k.starts_with(&t.id.to_be_bytes()));
        if old.is_some_and(|t| writes(t) || new.is_some_and(writes)) {
            return Err(format!("ALTER of a table with a TIMESTAMP column is not supported yet with time_zone {}: SET time_zone = '+00:00' first", s.time_zone));
        }
        Ok((Stamps::new(&after, offset()).utc(b), r))
    })
}

/// A literal DEFAULT of a TIMESTAMP is kept as it is written, in UTC.
pub(crate) fn refuse_default(t: &TableDef, old: Option<&TableDef>) -> Result<(), String> {
    use crate::ast::{Default, Lit};
    for c in t.columns.iter().filter(|c| c.stamp) {
        let same = old.is_some_and(|o| o.columns.iter().any(|x| x.stamp && x.name == c.name && x.default == c.default));
        if matches!(&c.default, Some(Default::Value(l)) if !matches!(l, Lit::Null) && !crate::eval::lit_value(l).to_text().is_some_and(|t| t.starts_with("0000"))) && !same {
            return Err(format!("a DEFAULT date for the TIMESTAMP column {} is not supported yet with another time_zone: SET time_zone = '+00:00' first", c.name));
        }
    }
    Ok(())
}

/// May this value (in the session's time) be in a TIMESTAMP? MySQL:
/// 1970-01-01 00:00:01 to 2038-01-19 03:14:07 UTC, or the zero date.
pub(crate) fn holds(v: &Value) -> bool {
    let Value::Text(t) = v else { return true };
    if t.starts_with("0000-00-00") {
        return true;
    }
    if jumped(v).is_some() {
        return false;
    }
    let utc = if offset() == 0 { None } else { Some(shifted(t, -offset())) };
    let utc = utc.as_deref().unwrap_or(t);
    ("1970-01-01 00:00:01".."2038-01-19 03:14:08").contains(&utc)
}

/// A reader with a batch on top.
pub(crate) struct Over<'a> {
    pub(crate) rd: &'a dyn Reader,
    pub(crate) batch: &'a Batch,
}

impl Reader for Over<'_> {
    fn recorded(&self) -> bool {
        self.rd.recorded()
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        crate::exec::Layered { base: self.rd, batch: self.batch }.get(key)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        // (Page by page: the whole range for each page read a large table
        // once for every 1,000 of its rows.)
        let (mut out, mut from) = (Vec::new(), start.to_vec());
        while from.as_slice() < end && out.len() < limit {
            let page = self.rd.scan(&from, end, limit);
            let to = match page.last() {
                Some((k, _)) if page.len() >= limit => [k.as_slice(), &[0]].concat(),
                _ => end.to_vec(),
            };
            let mut own = self.batch.changes.range(from..to.clone()).peekable();
            for (k, v) in page {
                while let Some((ok, ov)) = own.next_if(|(ok, _)| **ok < k) {
                    out.extend(ov.clone().map(|v| (ok.clone(), v)));
                }
                match own.next_if(|(ok, _)| **ok == k) {
                    Some((_, ov)) => out.extend(ov.clone().map(|v| (k, v))),
                    None => out.push((k, v)),
                }
            }
            out.extend(own.filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v))));
            from = to;
        }
        out.truncate(limit);
        out
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let (mut out, mut to) = (Vec::new(), end.to_vec());
        while start < to.as_slice() && out.len() < limit {
            let page = self.rd.scan_rev(start, &to, limit);
            let from = match page.last() {
                Some((k, _)) if page.len() >= limit => k.clone(),
                _ => start.to_vec(),
            };
            let mut own = self.batch.changes.range(from.clone()..to).rev().peekable();
            for (k, v) in page {
                while let Some((ok, ov)) = own.next_if(|(ok, _)| **ok > k) {
                    out.extend(ov.clone().map(|v| (ok.clone(), v)));
                }
                match own.next_if(|(ok, _)| **ok == k) {
                    Some((_, ov)) => out.extend(ov.clone().map(|v| (k, v))),
                    None => out.push((k, v)),
                }
            }
            out.extend(own.filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v))));
            to = from;
        }
        out.truncate(limit);
        out
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if self.own(start, end) { crate::catalog::visit_by_scan(self, start, end, f) } else { self.rd.visit(start, end, f) }
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if self.own(start, end) { self.visit(start, end, &mut |k, v| !keep(v) || f(k, v)) } else { self.rd.visit_where(start, end, keep, f) }
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        if self.own(start, end) { crate::catalog::count_by_scan(self, start, end) } else { self.rd.count(start, end) }
    }
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.rd.rough(start, end)
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.rd.inside(start, end)
    }
}

impl Over<'_> {
    /// Has the batch anything in it?
    fn own(&self, start: &[u8], end: &[u8]) -> bool {
        start < end && self.batch.changes.range::<[u8], _>((std::ops::Bound::Included(start), std::ops::Bound::Excluded(end))).next().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    /// `Over` beside the plain merge, and a large range is read once.
    #[test]
    fn a_batch_over_a_reader() {
        struct Base(std::collections::BTreeMap<Vec<u8>, Vec<u8>>, std::cell::Cell<usize>);
        impl Reader for Base {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
                self.0.get(k).cloned()
            }
            fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                let r: Vec<_> = self.0.range(start.to_vec()..end.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect();
                self.1.set(self.1.get() + r.len());
                r
            }
        }
        let mut seed = 7u64;
        let mut some = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..3000 {
            let (mut base, mut batch) = (Base(Default::default(), Default::default()), Batch::default());
            (0..some(12)).for_each(|_| _ = base.0.insert(vec![some(9) as u8, some(3) as u8], vec![1]));
            for _ in 0..some(12) {
                let k = vec![some(9) as u8, some(3) as u8];
                if some(2) == 0 { batch.del(k) } else { batch.put(k, vec![2]) }
            }
            let (from, to, limit) = (vec![some(9) as u8], vec![some(10) as u8], 1 + some(6) as usize);
            if from >= to {
                continue;
            }
            let all = crate::fk::merged_scan(&base, &batch, &from, &to);
            let over = Over { rd: &base, batch: &batch };
            assert_eq!(over.scan(&from, &to, limit), all.iter().take(limit).cloned().collect::<Vec<_>>());
            assert_eq!(over.scan_rev(&from, &to, limit), all.iter().rev().take(limit).cloned().collect::<Vec<_>>());
            let mut seen = Vec::new();
            over.visit(&from, &to, &mut |k, v| {
                seen.push((k.to_vec(), v.to_vec()));
                true
            });
            assert_eq!((seen, over.count(&from, &to)), (all.clone(), all.len()));
        }
        let (mut base, mut batch) = (Base(Default::default(), Default::default()), Batch::default());
        (0..50_000u32).for_each(|i| _ = base.0.insert(i.to_be_bytes().to_vec(), vec![1]));
        batch.put(7u32.to_be_bytes().to_vec(), vec![2]);
        let mut n = 0;
        Over { rd: &base, batch: &batch }.visit(&[0], &[255], &mut |_, _| {
            n += 1;
            true
        });
        assert!(n == 50_000 && base.1.get() < 60_000, "{} rows read for {}", base.1.get(), n);
    }

    #[test]
    fn minutes_move_dates_and_nothing_else() {
        assert_eq!(shifted("2026-01-01 00:30:07.123", -60), "2025-12-31 23:30:07.123");
        assert_eq!(shifted("2024-02-28 23:00:59", 120), "2024-02-29 01:00:59");
        for same in ["0000-00-00 00:00:00", "9999-12-31 23:59:59", "2026-01-01", "", "2026-00-01 00:00:00"] {
            assert_eq!(shifted(same, 120), same);
        }
    }

    /// P443: a text with the byte that marks a TIMESTAMP of the later hour
    /// was changed, and found as another. (As MySQL 8.0.45.)
    #[test]
    fn a_text_that_looks_marked_is_a_text() {
        let mut d = crate::testkit::Db::new();
        crate::tz::tests::zones(&mut d);
        d.ok("CREATE TABLE mk (id INT PRIMARY KEY, a VARCHAR(40), b VARBINARY(40), KEY (a))");
        crate::tz::tests::at(&mut d, "Europe/London");
        let t = "2026-10-25\u{1f}01:30:00";
        d.ok(&format!("INSERT INTO mk VALUES (1, '{}', '{}'), (2, '2026-10-25 01:30:00', '2026-10-25 01:30:00')", t, t));
        for c in ["a", "b"] {
            assert_eq!(d.q(&format!("SELECT id, HEX(SUBSTR({}, 11, 1)) FROM mk ORDER BY id", c)), "1|1F, 2|20");
            assert_eq!(d.q(&format!("SELECT id FROM mk WHERE {} = '{}'", c, t)), "1");
            assert_eq!(d.q(&format!("SELECT id FROM mk WHERE CONCAT({}, '') = '2026-10-25 01:30:00'", c)), "2");
            assert_eq!(d.q(&format!("SELECT COUNT(DISTINCT {}) FROM mk", c)), "2");
            assert_eq!(d.q(&format!("SELECT HEX(SUBSTR(MAX({}), 11, 1)), HEX(SUBSTR(MIN({}), 11, 1)) FROM mk", c, c)), if c == "a" { "1F|20" } else { "20|1F" });
        }
        d.ok("UPDATE mk SET a = CONCAT(a, 'x') WHERE id = 1");
        assert_eq!(d.q("SELECT HEX(SUBSTR(a, 11, 1)) FROM mk WHERE id = 1"), "1F");
    }

    #[test]
    fn a_row_read_into_again_keeps_no_mark() {
        let later = Value::Text(put_mark("2024-10-27 01:30:00", LATER));
        assert!(is_later(&later));
        let mut row = vec![later, Value::Null];
        unmark(&[(0, 1)], &mut row);
        assert!(!row[1].is_null());
        row[0] = Value::Text("2024-10-28 09:00:00".into());
        unmark(&[(0, 1)], &mut row);
        assert_eq!(row, [Value::Text("2024-10-28 09:00:00".into()), Value::Null]);
    }

    #[test]
    fn bounds_of_a_day() {
        let day = |b: &[u8]| String::from_utf8(day_bound(b, -120).unwrap()).unwrap();
        assert_eq!(day(b"2026-01-05"), "2026-01-04 22:00");
        assert_eq!(day(b"2026-01-05\x00\x01"), "2026-01-04 22:00");
        assert_eq!(day(b"2026-01-05!"), "2026-01-05 22:00");
        assert_eq!(day(b"2026-01-0:"), "2026-01-09 22:00");
    }

    fn at(d: &mut Db, name: &str) {
        let (n, off) = crate::session::time_zone(name).unwrap();
        (d.s.time_zone, d.s.offset) = (n, off);
    }

    /// Answers measured on MySQL 8.0.45.
    #[test]
    fn timestamps_are_utc_and_shown_in_local_time() {
        let mut d = Db::new();
        d.ok("CREATE TABLE z (id INT PRIMARY KEY, ts TIMESTAMP NULL, t6 TIMESTAMP(6) NULL, dt DATETIME, d TIMESTAMP DEFAULT CURRENT_TIMESTAMP, h INT AS (HOUR(ts)) STORED, KEY (ts), UNIQUE (d, id))");
        d.ok("INSERT INTO z (id, ts, t6, dt) VALUES (1, '2026-01-01 00:00:00', '2026-01-01 00:00:00.5', '2026-01-01 00:00:00')");
        at(&mut d, "+02:00");
        assert_eq!(d.q("SELECT * FROM z"), "1|2026-01-01 02:00:00|2026-01-01 02:00:00.500000|2026-01-01 00:00:00|2026-12-27 02:00:00|0");
        assert_eq!(d.q("SELECT NOW(), UTC_TIMESTAMP(), UTC_TIME(), CURTIME(), UNIX_TIMESTAMP(), FROM_UNIXTIME(0), UNIX_TIMESTAMP('2026-01-01 00:00:00')"), "2026-12-27 02:00:00|2026-12-27 00:00:00|00:00:00|02:00:00|1798329600|1970-01-01 02:00:00|1767218400");
        d.ok("INSERT INTO z (id, ts, dt) VALUES (2, '2026-01-01 00:00:00', NOW()), (3, '2026-01-01 00:00:00+00:00', '2026-01-01 00:00:00-05:00')");
        assert!(d.err("INSERT INTO z (id, ts) VALUES (4, '1970-01-01 02:00:00')").contains("Incorrect datetime value"));
        assert!(d.err("INSERT INTO z (id, ts) VALUES (4, '2038-01-19 05:14:08')").contains("Incorrect datetime value"));
        d.ok("INSERT INTO z (id, ts) VALUES (4, '1970-01-01 02:00:01'), (5, '2038-01-19 05:14:07')");
        assert_eq!(d.q("SELECT id, ts, dt, h FROM z WHERE id IN (2, 3)"), "2|2026-01-01 00:00:00|2026-12-27 02:00:00|0, 3|2026-01-01 02:00:00|2026-01-01 07:00:00|2");
        for (cond, want) in [
            ("ts = '2026-01-01 00:00:00'", "2"),
            ("ts BETWEEN '2026-01-01 00:00:00' AND '2026-01-01 02:00:00'", "1, 2, 3"),
            ("ts IN ('2026-01-01 02:00:00', '1970-01-01 02:00:01')", "1, 3, 4"),
            ("ts < '2026-01-01'", "4"),
            ("ts >= '2026-01-01 02:00:00' AND ts < '2027-01-01'", "1, 3"),
            ("DATE(ts) = '2026-01-01'", "1, 2, 3"),
        ] {
            assert_eq!(d.q(&format!("SELECT id FROM z WHERE {} ORDER BY id", cond)), want, "{}", cond);
            assert_eq!(d.q(&format!("SELECT id FROM z WHERE NOT (NOT ({})) ORDER BY id", cond)), want, "{}", cond);
        }
        assert_eq!(d.q("SELECT id FROM z ORDER BY ts DESC, id LIMIT 2"), "5, 1");
        assert_eq!(d.q("SELECT id FROM z WHERE ts >= '2026-01-01' ORDER BY ts LIMIT 1"), "2");
        assert_eq!(d.q("SELECT MIN(ts), MAX(ts), (SELECT MAX(ts) FROM z WHERE id = 1) FROM z"), "1970-01-01 02:00:01|2038-01-19 05:14:07|2026-01-01 02:00:00");
        assert_eq!(d.q("SELECT a.id, b.id FROM z a JOIN z b ON a.ts = b.dt"), "2|1");
        d.ok("UPDATE z SET ts = ts + INTERVAL 1 HOUR, dt = ts WHERE ts = '2026-01-01 00:00:00'");
        d.ok("DELETE FROM z WHERE ts > '2038-01-01'");
        d.ok("CREATE TABLE copy (PRIMARY KEY (id)) AS SELECT id, ts FROM z");
        at(&mut d, "-05:30");
        assert_eq!(d.q("SELECT id, ts, dt FROM z WHERE id <= 2"), "1|2025-12-31 18:30:00|2026-01-01 00:00:00, 2|2025-12-31 17:30:00|2026-01-01 01:00:00");
        at(&mut d, "SYSTEM");
        assert_eq!(d.q("SELECT id, ts FROM z"), "1|2026-01-01 00:00:00, 2|2025-12-31 23:00:00, 3|2026-01-01 00:00:00, 4|1970-01-01 00:00:01");
        assert_eq!(d.q("SELECT id FROM z WHERE ts = '2025-12-31 23:00:00'"), "2");
    }

    #[test]
    fn timestamps_in_unique_and_primary_keys() {
        let mut d = Db::new();
        at(&mut d, "+02:00");
        d.ok("CREATE TABLE k (ts TIMESTAMP, n INT, u TIMESTAMP(3) NULL, PRIMARY KEY (ts DESC, n), UNIQUE (u), KEY (n, u DESC))");
        d.ok("INSERT INTO k VALUES ('2026-01-01 01:00:00', 1, '2026-02-01 00:00:00.123'), ('2026-01-01 03:00:00', 1, NULL)");
        assert!(d.err("INSERT INTO k VALUES ('2026-01-01 01:00:00', 1, NULL)").contains("Duplicate entry '2026-01-01 01:00:00-1'"));
        assert!(d.err("INSERT INTO k VALUES ('2026-01-01 09:00:00', 1, '2026-02-01 00:00:00.123')").contains("Duplicate entry"));
        d.ok("REPLACE INTO k VALUES ('2026-01-01 05:00:00', 2, '2026-02-01 00:00:00.123')");
        assert_eq!(d.q("SELECT * FROM k"), "2026-01-01 05:00:00|2|2026-02-01 00:00:00.123, 2026-01-01 03:00:00|1|NULL");
        assert_eq!(d.q("SELECT n FROM k WHERE u = '2026-02-01 00:00:00.123'"), "2");
        d.ok("INSERT INTO k VALUES ('2026-01-01 05:00:00', 2, NULL) ON DUPLICATE KEY UPDATE ts = '2026-01-01 04:00:00'");
        assert_eq!(d.q("SELECT ts FROM k WHERE ts = '2026-01-01 04:00:00' AND n = 2"), "2026-01-01 04:00:00");
        at(&mut d, "SYSTEM");
        assert_eq!(d.q("SELECT * FROM k WHERE n = 2 ORDER BY u DESC"), "2026-01-01 02:00:00|2|2026-01-31 22:00:00.123");
        assert_eq!(d.q("SELECT n FROM k WHERE ts = '2026-01-01 02:00:00'"), "2");
    }

    #[test]
    fn definitions_with_an_offset() {
        let mut d = Db::new();
        d.ok("CREATE TABLE a (id INT PRIMARY KEY, ts TIMESTAMP DEFAULT '2026-01-01 00:00:00')");
        at(&mut d, "+02:00");
        d.ok("INSERT INTO a (id) VALUES (1)");
        assert_eq!(d.q("SELECT ts FROM a"), "2026-01-01 02:00:00");
        assert!(d.err("ALTER TABLE a ADD COLUMN x INT DEFAULT 3").contains("SET time_zone = '+00:00'"));
        // (What writes no row is taken; the time and the default stay.)
        d.ok("ALTER TABLE a ADD COLUMN x INT");
        assert!(d.err("ALTER TABLE a RENAME COLUMN ts TO ts2").contains("SET time_zone = '+00:00'"));
        d.ok("INSERT INTO a (id) VALUES (2)");
        assert_eq!(d.q("SELECT * FROM a"), "1|2026-01-01 02:00:00|NULL, 2|2026-01-01 02:00:00|NULL");
        assert!(d.err("CREATE TABLE b (id INT PRIMARY KEY, ts TIMESTAMP DEFAULT '2026-01-01 00:00:00')").contains("SET time_zone = '+00:00'"));
        d.ok("CREATE TABLE b (id INT PRIMARY KEY, dt DATETIME DEFAULT CURRENT_TIMESTAMP)");
        d.ok("INSERT INTO b (id) VALUES (1)");
        d.ok("ALTER TABLE b ADD COLUMN x DATETIME DEFAULT CURRENT_TIMESTAMP");
        assert_eq!(d.q("SELECT * FROM b"), "1|2026-12-27 02:00:00|2026-12-27 02:00:00");
        d.ok("TRUNCATE TABLE a");
        d.ok("DROP TABLE a, b");
    }

    /// A random table read with an offset gives what it gives without one,
    /// moved: with and without an index, forwards and backwards.
    #[test]
    fn any_range_is_the_same_range_moved() {
        let mut d = Db::new();
        d.ok("CREATE TABLE r (id INT PRIMARY KEY, ts TIMESTAMP NULL, g INT, KEY (ts), KEY (g, ts))");
        let mut x = 7u64;
        let mut next = |n: u64| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (x >> 33) % n
        };
        let mut time = |days: u64| format!("2026-01-{:02} {:02}:{:02}:{:02}", 1 + next(days), next(24), [0, 0, 30, 59][next(4) as usize], [0, 0, 9, 59][next(4) as usize]);
        for id in 0..300 {
            d.ok(&format!("INSERT INTO r VALUES ({}, '{}', {})", id, time(20), id % 3));
        }
        for n in 0..200 {
            let (a, b) = (time(20), time(20));
            let (min, tz) = [(330, "+05:30"), (-600, "-10:00"), (840, "+14:00")][n % 3];
            let sql = |a: &str, b: &str| {
                let cond = [format!("ts >= '{}' AND ts < '{}'", a, b), format!("ts > '{}'", a), format!("ts <= '{}'", b), format!("g = 1 AND ts BETWEEN '{}' AND '{}'", a, b)][n / 3 % 4].clone();
                format!("SELECT id FROM r WHERE {} ORDER BY ts {}, id LIMIT 20", cond, ["", "DESC"][n % 2])
            };
            at(&mut d, "SYSTEM");
            let want = d.q(&sql(&a, &b));
            at(&mut d, tz);
            assert_eq!(d.q(&sql(&shifted(&a, min), &shifted(&b, min))), want, "{} {}", tz, sql(&a, &b));
        }
    }

    /// The store's own tests of the rows and its threads see local time too
    /// (P190).
    #[test]
    fn long_reads_in_local_time() {
        let mut d = Db::new();
        d.ok("CREATE TABLE z (ts TIMESTAMP, id INT, s VARCHAR(5), dt DATETIME, PRIMARY KEY (ts, id), KEY (s))");
        let row = |i: i64| format!("('2026-{:02}-{:02} {:02}:{:02}:00', {}, 'n{}', '2026-01-01')", 1 + i / 2800 % 12, 1 + i / 100 % 28, i % 24, i % 60, i, i % 7);
        for k in 0..4 {
            d.ok(&format!("INSERT INTO z VALUES {}", (k * 500..k * 500 + 500).map(row).collect::<Vec<_>>().join(", ")));
        }
        for zone in ["+00:00", "+05:30", "-11:00"] {
            at(&mut d, zone);
            let shift = format!("CONVERT_TZ(ts, '{}', '+00:00')", zone);
            assert_eq!(d.q("SELECT COUNT(*) FROM z WHERE s = 'n5' AND id >= 0"), "285", "{}", zone);
            assert_eq!(d.q(&format!("SELECT COUNT(*), SUM(id) FROM z WHERE HOUR({}) = 3", shift)), "84|83916", "{}", zone);
            assert_eq!(d.q(&format!("SELECT MIN({s}), MAX({s}) FROM z WHERE dt = '2026-01-01'", s = shift)), "2026-01-01 00:00:00|2026-01-20 23:59:00", "{}", zone);
        }
        at(&mut d, "+05:30");
        assert_eq!(d.q("SELECT ts, id FROM z WHERE id = 23"), "2026-01-02 04:53:00|23");
        assert_eq!(d.q("SELECT id FROM z WHERE ts = '2026-01-02 04:53:00'"), "23");
        assert_eq!(d.q("SELECT ts FROM z WHERE s = 'n2' AND id = 23"), "2026-01-02 04:53:00");
    }
}
