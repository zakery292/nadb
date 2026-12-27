//! `SET time_zone = '+02:00'`: NOW() and TIMESTAMP columns in the time of the
//! connection. A TIMESTAMP is stored in UTC, in its row and in every key. A
//! statement of a connection with an offset runs on a reader that shows rows
//! and keys in local time (`Local`), and what it writes is taken back to UTC
//! at the end. As the offset is the same for every row, keys keep their
//! order, so plans, unique keys, foreign keys and conditions need not know.
//! Without an offset nothing of this is in the way.

use crate::catalog::{Catalog, ParWork, Reader, TableDef};
use crate::dates::{civil, days_of};
use crate::eval::Ctx;
use crate::exec::{Batch, Session};
use crate::value::{key_part_len, row_cells, Raw, Value};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

thread_local!(static EAST: Cell<i32> = const { Cell::new(0) });

/// Minutes east of UTC of the statement running on this thread.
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

/// Move `YYYY-MM-DD HH:MM...` by whole minutes, where it lies (its length
/// and its seconds stay). False: it is no such text, or a zero date, or
/// would leave the years 1 to 9999.
pub(crate) fn shift(t: &mut [u8], minutes: i32) -> bool {
    let num = |r: std::ops::Range<usize>, t: &[u8]| t[r].iter().try_fold(0i64, |n, c| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0')));
    if t.len() < 16 || [t[4], t[7], t[10], t[13]] != [b'-', b'-', b' ', b':'] {
        return false;
    }
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi)) = (num(0..4, t), num(5..7, t), num(8..10, t), num(11..13, t), num(14..16, t)) else { return false };
    if mo == 0 || d == 0 {
        return false;
    }
    let at = days_of(y, mo, d) * 1440 + h * 60 + mi + i64::from(minutes);
    let (y, mo, d) = civil(at.div_euclid(1440));
    if !(1..=9999).contains(&y) {
        return false;
    }
    let m = at.rem_euclid(1440);
    t[..16].copy_from_slice(format!("{:04}-{:02}-{:02} {:02}:{:02}", y, mo, d, m / 60, m % 60).as_bytes());
    true
}

pub(crate) fn shifted(t: &str, minutes: i32) -> String {
    let mut b = t.as_bytes().to_vec();
    shift(&mut b, minutes);
    String::from_utf8(b).unwrap_or_else(|_| t.to_string())
}

fn shift_row(t: &TableDef, row: &mut [u8], minutes: i32) {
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
            let mut cut = None;
            if part[0] == 1 && !shift(&mut part[1..], minutes) && !p.desc {
                cut = day_bound(&part[1..], minutes);
            }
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
    shift(&mut day, minutes + if later { 1440 } else { 0 }).then_some(day)
}

/// The tables of a catalog that have a TIMESTAMP, and how far to move them
/// for the one who reads.
struct Stamps {
    tables: HashMap<u32, Arc<TableDef>>,
    east: i32,
}

impl Stamps {
    fn new(cat: &Catalog, east: i32) -> Stamps {
        Stamps { tables: cat.tables.values().filter(|t| has_stamp(t)).map(|t| (t.id, t.clone())).collect(), east }
    }
    fn table(&self, key: &[u8]) -> Option<&Arc<TableDef>> {
        self.tables.get(&u32::from_be_bytes(key.get(..4)?.try_into().ok()?))
    }
    fn key(&self, t: &TableDef, k: &mut Vec<u8>, minutes: i32) {
        let Some(ix) = k.get(4..6).map(|b| u16::from_be_bytes([b[0], b[1]])) else { return };
        match (ix, t.indexes.iter().find(|x| x.id == ix)) {
            (0, _) => shift_parts(t, t.pk.iter(), k, 6, minutes),
            // (Entries that need not be unique end with the primary key.)
            (_, Some(x)) => shift_parts(t, x.parts.iter().chain(&t.pk), k, 6, minutes),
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
    rd: &'a dyn Reader,
    of: Stamps,
}

impl Reader for Local<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let mut v = self.rd.get(&self.of.bound(key))?;
        if let Some(t) = self.of.table(key) {
            self.of.value(t, key, &mut v, self.of.east);
        }
        Some(v)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.moved(self.rd.scan(&self.of.bound(start), &self.of.bound(end), limit))
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.moved(self.rd.scan_rev(&self.of.bound(start), &self.of.bound(end), limit))
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let (page, more) = self.rd.scan_page(&self.of.bound(start), &self.of.bound(end), limit, back);
        (self.moved(page), more)
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        let Some(t) = self.of.table(start) else { return self.rd.visit(start, end, f) };
        let (mut k2, mut v2) = (Vec::new(), Vec::new());
        self.rd.visit(&self.of.bound(start), &self.of.bound(end), &mut |k, v| {
            k2.clear();
            k2.extend_from_slice(k);
            v2.clear();
            v2.extend_from_slice(v);
            self.of.local(t, &mut k2, &mut v2);
            f(&k2, &v2)
        });
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        match self.of.table(start) {
            None => self.rd.visit_where(start, end, keep, f),
            Some(_) => self.visit(start, end, &mut |k, v| !keep(v) || f(k, v)),
        }
    }
    fn parallel(&self, start: &[u8], end: &[u8], work: &ParWork) -> bool {
        self.of.table(start).is_none() && self.rd.parallel(start, end, work)
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        self.rd.count(&self.of.bound(start), &self.of.bound(end))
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

/// Run a read in the session's time.
pub(crate) fn read<T>(cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, f: impl FnOnce(&dyn Reader, &mut Ctx) -> T) -> T {
    if !needed(s) {
        return f(rd, ctx);
    }
    let _zone = Zone::new(s.offset);
    let now = shifted(&ctx.now, s.offset);
    let utc = std::mem::replace(&mut ctx.now, now);
    let r = f(&Local { rd, of: Stamps::new(cat, s.offset) }, ctx);
    ctx.now = utc;
    r
}

/// Run a write in the session's time; its batch is in UTC.
pub(crate) fn write<T>(cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, f: impl FnOnce(&dyn Reader, &mut Ctx) -> Result<(Batch, T), String>) -> Result<(Batch, T), String> {
    let (b, r) = read(cat, rd, ctx, s, f)?;
    Ok((if needed(s) { Stamps::new(cat, s.offset).utc(b) } else { b }, r))
}

/// Run a further piece of a write, on top of `batch` (in UTC).
pub(crate) fn write_more<T>(cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch, f: impl FnOnce(&dyn Reader, &mut Ctx, &mut Batch) -> Result<T, String>) -> Result<T, String> {
    if !needed(s) {
        return f(rd, ctx, batch);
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
pub(crate) fn define<T>(name: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, f: impl FnOnce(&dyn Reader, &mut Ctx) -> Result<(Batch, T), String>) -> Result<(Batch, T), String> {
    let (b, r) = read(cat, rd, ctx, s, f)?;
    if !needed(s) {
        return Ok((b, r));
    }
    let after = Catalog::load(&Over { rd, batch: &b })?;
    let (old, new) = (cat.get(name), after.get(name));
    if let Some(new) = new {
        refuse_default(new, old.map(|t| &**t))?;
    }
    let writes = |t: &Arc<TableDef>| has_stamp(t) && b.changes.keys().any(|k| k.starts_with(&t.id.to_be_bytes()));
    if old.is_some_and(|t| writes(t) || new.is_some_and(writes)) {
        return Err(format!("ALTER of a table with a TIMESTAMP column is not supported yet with time_zone {}: SET time_zone = '+00:00' first", s.time_zone));
    }
    let of = Stamps::new(&after, s.offset);
    Ok((of.utc(b), r))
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
    let utc = if offset() == 0 { None } else { Some(shifted(t, -offset())) };
    let utc = utc.as_deref().unwrap_or(t);
    ("1970-01-01 00:00:01".."2038-01-19 03:14:08").contains(&utc)
}

/// A reader with a batch on top.
struct Over<'a> {
    rd: &'a dyn Reader,
    batch: &'a Batch,
}

impl Reader for Over<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        crate::exec::Layered { base: self.rd, batch: self.batch }.get(key)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut r = crate::fk::merged_scan(self.rd, self.batch, start, end);
        r.truncate(limit);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    #[test]
    fn minutes_move_dates_and_nothing_else() {
        assert_eq!(shifted("2026-01-01 00:30:07.123", -60), "2025-12-31 23:30:07.123");
        assert_eq!(shifted("2024-02-28 23:00:59", 120), "2024-02-29 01:00:59");
        for same in ["0000-00-00 00:00:00", "9999-12-31 23:59:59", "2026-01-01", "", "2026-00-01 00:00:00"] {
            assert_eq!(shifted(same, 120), same);
        }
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
        assert!(d.err("INSERT INTO k VALUES ('2026-01-01 01:00:00', 1, NULL)").contains("duplicate entry '2026-01-01 01:00:00-1'"));
        assert!(d.err("INSERT INTO k VALUES ('2026-01-01 09:00:00', 1, '2026-02-01 00:00:00.123')").contains("duplicate entry"));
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
        assert!(d.err("ALTER TABLE a ADD COLUMN x INT").contains("SET time_zone = '+00:00'"));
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
}
