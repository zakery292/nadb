//! Named time zones (`SET time_zone = 'Europe/London'`, CONVERT_TZ). Their
//! rules are rows of the tables `mysql.time_zone*`, as in MySQL: replicated
//! like any others, put there by `nadb zones` or by the output of
//! `mysql_tzinfo_to_sql`. No node looks at its own system's zones.
//!
//! A zone in use has a number, which goes where minutes east of UTC go
//! (zone.rs): `FIRST` and up; its negative is the way back to UTC.

use crate::catalog::{prefix, prefix_end, Catalog, Reader, TableDef};
use crate::exec::{Batch, Session};
use crate::value::{key_encode, row_decode, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// `Session::offset` of a session in a named zone: its rules are looked up
/// when a statement begins.
pub const NAMED: i32 = 1_000_000;
const FIRST: i32 = NAMED + 1;

/// The tables, as `nadb zones` and the first statement that names one make
/// them.
pub const TABLES: [&str; 5] = [
    "CREATE TABLE IF NOT EXISTS time_zone (Time_zone_id INT UNSIGNED NOT NULL AUTO_INCREMENT, Use_leap_seconds ENUM('Y','N') NOT NULL DEFAULT 'N', PRIMARY KEY (Time_zone_id)) DEFAULT CHARSET=utf8mb3 COMMENT='Time zones'",
    "CREATE TABLE IF NOT EXISTS time_zone_name (Name CHAR(64) NOT NULL, Time_zone_id INT UNSIGNED NOT NULL, PRIMARY KEY (Name)) DEFAULT CHARSET=utf8mb3 COMMENT='Time zone names'",
    "CREATE TABLE IF NOT EXISTS time_zone_transition (Time_zone_id INT UNSIGNED NOT NULL, Transition_time BIGINT NOT NULL, Transition_type_id INT UNSIGNED NOT NULL, PRIMARY KEY (Time_zone_id, Transition_time)) DEFAULT CHARSET=utf8mb3 COMMENT='Time zone transitions'",
    "CREATE TABLE IF NOT EXISTS time_zone_transition_type (Time_zone_id INT UNSIGNED NOT NULL, Transition_type_id INT UNSIGNED NOT NULL, `Offset` INT NOT NULL DEFAULT 0, Is_DST TINYINT UNSIGNED NOT NULL DEFAULT 0, Abbreviation CHAR(8) NOT NULL DEFAULT '', PRIMARY KEY (Time_zone_id, Transition_type_id)) DEFAULT CHARSET=utf8mb3 COMMENT='Time zone transition types'",
    "CREATE TABLE IF NOT EXISTS time_zone_leap_second (Transition_time BIGINT NOT NULL, Correction INT NOT NULL, PRIMARY KEY (Transition_time)) DEFAULT CHARSET=utf8mb3 COMMENT='Leap seconds information for time zones'",
];

/// When a zone's clock changes, and to how many seconds east of UTC.
#[derive(Debug, PartialEq)]
struct Rules {
    /// (from this second on, seconds east), by time.
    from: Vec<(i64, i64)>,
    /// Before the first.
    before: i64,
}

/// A local time in seconds, and whether it is the later of two that read so.
type Local = (i64, bool);

impl Rules {
    /// The piece of time `utc` is in: 0 is the one before the first change.
    fn piece(&self, utc: i64) -> usize {
        self.from.partition_point(|x| x.0 <= utc)
    }
    fn east(&self, piece: usize) -> i64 {
        if piece == 0 { self.before } else { self.from[piece - 1].1 }
    }
    fn local(&self, utc: i64) -> Local {
        let p = self.piece(utc);
        let t = utc + self.east(p);
        // (Later than one that reads the same: it was there before the change.)
        (t, p > 0 && t < self.from[p - 1].0 + self.east(p - 1))
    }
    /// The first moment that reads `t` (or the later one), and whether there
    /// is one: a time the clock jumped over is the moment of the jump, as in
    /// MySQL.
    fn utc(&self, (t, later): Local) -> (i64, bool) {
        const DAYS: i64 = 2 * 86_400; // more than any offset
        let mut p = self.piece(t - DAYS);
        let mut found = None;
        loop {
            let end = self.from.get(p).map_or(i64::MAX, |x| x.0);
            let utc = t - self.east(p);
            if utc < end {
                let start = if p == 0 { i64::MIN } else { self.from[p - 1].0 };
                if utc >= start {
                    found = Some(utc);
                    if !later {
                        return (utc, true);
                    }
                } else if found.is_none() {
                    return (start, false);
                }
            }
            p += 1;
            if p > self.from.len() || self.from[p - 1].0 > t + DAYS {
                return found.map_or((t - self.east(p - 1), true), |u| (u, true));
            }
        }
    }
}

static ALL: RwLock<Vec<Arc<Rules>>> = RwLock::new(Vec::new());

/// The number of a zone with these rules.
fn number(r: Rules) -> i32 {
    let mut all = ALL.write().unwrap_or_else(|e| e.into_inner());
    let at = all.iter().position(|x| **x == r).unwrap_or_else(|| {
        all.push(Arc::new(r));
        all.len() - 1
    });
    FIRST + at as i32
}

fn with<T>(zone: i32, f: impl FnOnce(&Rules) -> T) -> T {
    thread_local!(static LAST: RefCell<Option<(i32, Arc<Rules>)>> = const { RefCell::new(None) });
    LAST.with(|l| {
        let mut l = l.borrow_mut();
        if l.as_ref().is_none_or(|x| x.0 != zone) {
            let all = ALL.read().unwrap_or_else(|e| e.into_inner());
            *l = Some((zone, all[(zone - FIRST) as usize].clone()));
        }
        f(&l.as_ref().expect("just put there").1)
    })
}

/// Is this a named zone (either way)?
pub(crate) fn is_named(zone: i32) -> bool {
    zone.abs() >= FIRST
}

/// Seconds of UTC in `zone` (minutes east, or a named zone's number).
pub(crate) fn local(utc: i64, zone: i32) -> Local {
    if is_named(zone) { with(zone, |r| r.local(utc)) } else { (utc + i64::from(zone) * 60, false) }
}

/// The way back, and whether there is such a time.
pub(crate) fn utc(t: Local, zone: i32) -> (i64, bool) {
    if is_named(zone) { with(zone, |r| r.utc(t)) } else { (t.0 - i64::from(zone) * 60, true) }
}

/// Of a time that is there twice: the first time after it that is not.
pub(crate) fn single_after(t: i64, zone: i32) -> Option<i64> {
    let (a, b) = (utc((t, false), zone).0, utc((t, true), zone).0);
    if a == b {
        return None;
    }
    with(zone, |r| r.from.iter().find(|x| x.0 > a && x.0 <= b).map(|x| x.0 + (t - a)))
}

/// The same with microseconds.
pub(crate) fn local_us(us: i64, zone: i32) -> i64 {
    local(us.div_euclid(1_000_000), zone).0 * 1_000_000 + us.rem_euclid(1_000_000)
}
pub(crate) fn utc_us(us: i64, zone: i32) -> i64 {
    utc((us.div_euclid(1_000_000), false), zone).0 * 1_000_000 + us.rem_euclid(1_000_000)
}

// ---------- looking a name up ----------

/// Names looked up in this statement: None is no zone.
pub(crate) type Known = HashMap<String, Option<i32>>;

type Source = (*const Catalog, *const dyn Reader);
thread_local! {
    static KNOWN: RefCell<Known> = RefCell::new(HashMap::new());
    static FROM: Cell<Option<Source>> = const { Cell::new(None) };
    static LOOKUP: Cell<bool> = const { Cell::new(false) };
}

/// What a statement's other threads take along (they read no tables).
pub(crate) fn known() -> Known {
    KNOWN.with(|k| k.borrow().clone())
}
pub(crate) fn know(k: Known) -> Known {
    KNOWN.with(|x| x.replace(k))
}

/// Run a statement whose zone names are looked up in `rd`.
pub(crate) fn reading<T>(cat: &Catalog, rd: &dyn Reader, f: impl FnOnce() -> T) -> T {
    if FROM.get().is_some() {
        return f();
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            FROM.set(None);
            KNOWN.with(|k| k.borrow_mut().clear());
        }
    }
    let rd: *const (dyn Reader + '_) = rd;
    // SAFETY: only `find` uses it, on this thread, while `f` runs: `Done`
    // takes it away before the borrows end.
    let rd: *const (dyn Reader + 'static) = unsafe { std::mem::transmute(rd) };
    FROM.set(Some((cat, rd)));
    let _done = Done;
    f()
}

/// Reads made to resolve a zone take shared locks even in a FOR UPDATE.
/// An explicit read of the same tables follows the usual locking clause.
pub fn looking_up() -> bool {
    LOOKUP.get()
}

/// The zone called `name`; None if there is none.
pub(crate) fn find(name: &str) -> Result<Option<i32>, String> {
    if let Some(z) = KNOWN.with(|k| k.borrow().get(name).copied()) {
        return Ok(z);
    }
    // (A thread of a parallel read: the statement starts again on one.)
    let Some((cat, rd)) = FROM.get() else { return Err(format!("time zone '{}' cannot be looked up here", name)) };
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            LOOKUP.set(self.0);
        }
    }
    let _restore = Restore(LOOKUP.replace(true));
    // SAFETY: see `reading`.
    let z = unsafe { load(name, &*cat, &*rd) }?;
    KNOWN.with(|k| k.borrow_mut().insert(name.to_string(), z));
    Ok(z)
}

/// Look up the zones an expression names, for the threads that may run it.
pub(crate) fn prepare(e: &crate::ast::Expr) {
    use crate::ast::{Expr, Lit};
    crate::query::walk(e, &mut |x| {
        if let Expr::Func(n, a) = x {
            if n == "convert_tz" {
                a.iter().skip(1).for_each(|z| {
                    if let Expr::Lit(Lit::Str(z)) = z {
                        let _ = crate::dates::zone(z);
                    }
                });
            }
        }
    });
}

/// Does a SELECT without a table read those of the time zones? (`offset`:
/// the session's. In a named zone everything that may tell the time does.)
pub fn reads(sel: &crate::ast::Select, offset: i32) -> bool {
    use crate::ast::Expr;
    let mut any = false;
    for e in crate::query::select_exprs(sel) {
        crate::query::walk(e, &mut |x| {
            any |= match x {
                Expr::Func(n, _) if n == "convert_tz" => true,
                _ => offset == NAMED && !matches!(x, Expr::Lit(_) | Expr::Col(..) | Expr::Unary(..) | Expr::Binary(..)),
            }
        });
    }
    any
}

/// The zone of a session: minutes, or a number.
pub(crate) fn of(s: &Session) -> Result<i32, String> {
    if s.offset != NAMED {
        return Ok(s.offset);
    }
    find(&s.time_zone)?.ok_or_else(|| format!("Unknown or incorrect time zone: '{}'", s.time_zone))
}

/// How long a zone that was read is taken as it is.
const FRESH: Duration = Duration::from_secs(1);

fn load(name: &str, cat: &Catalog, rd: &dyn Reader) -> Result<Option<i32>, String> {
    let table = |n: &str| cat.get(&format!("mysql.{}", n));
    let (Some(names), Some(zones), Some(moves), Some(types)) = (table("time_zone_name"), table("time_zone"), table("time_zone_transition"), table("time_zone_transition_type")) else { return Ok(None) };
    let col = |t: &TableDef, c: &str| t.column(c).ok_or_else(|| format!("{} has no column {}", t.name, c));
    let n = col(names, "Name")?;
    let hit = crate::fk::rows_with(names, &[n], &[Value::Text(name.trim_end_matches(' ').into())], &[&names.columns[n].kind], rd, &Batch::default(), 1)?;
    let Some(id) = hit.first().map(|r| col(names, "Time_zone_id").map(|c| r.1[c].as_i128())).transpose()?.flatten() else { return Ok(None) };
    static READ: Mutex<Option<HashMap<(u32, i128), (Instant, i32)>>> = Mutex::new(None);
    let key = (moves.id, id);
    let lock = || READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, z)) = lock().as_ref().and_then(|m| m.get(&key)).filter(|x| x.0.elapsed() < FRESH && !cfg!(test)) {
        return Ok(Some(*z));
    }
    let ints = |t: &TableDef, cols: &[&str]| -> Result<Vec<Vec<i64>>, String> {
        let at = cols.iter().map(|c| col(t, c)).collect::<Result<Vec<_>, _>>()?;
        let of = col(t, "Time_zone_id")?;
        let mut from = prefix(t.id, 0);
        // (Without that primary key all rows are looked at.)
        if let Some(p) = t.pk.first().filter(|p| p.col == of && p.prefix.is_none()) {
            key_encode(&mut from, &Value::Int(id as i64).coerce(&t.columns[of].kind)?, &t.columns[of].kind, None, p.desc);
        }
        let mut out = Ok(Vec::new());
        rd.visit(&from, &prefix_end(&from), &mut |_, v| {
            match row_decode(v, t.columns.len()) {
                Ok(r) if r[of].as_i128() == Some(id) => {
                    if let Ok(o) = &mut out {
                        o.push(at.iter().map(|&c| r[c].as_i128().unwrap_or(0) as i64).collect());
                    }
                }
                Ok(_) => {}
                Err(e) => out = Err(e),
            }
            out.is_ok()
        });
        out
    };
    let leaps = col(zones, "Use_leap_seconds")?;
    let z = col(zones, "Time_zone_id")?;
    let zone = crate::fk::rows_with(zones, &[z], &[Value::Int(id as i64).coerce(&zones.columns[z].kind)?], &[&zones.columns[z].kind], rd, &Batch::default(), 1)?;
    if zone.first().and_then(|r| r.1[leaps].to_text()).is_some_and(|t| t == "Y") {
        return Err(format!("time zone '{}' is not supported: it counts leap seconds", name));
    }
    let types = ints(types, &["Transition_type_id", "Offset", "Is_DST"])?;
    let mut moves = ints(moves, &["Transition_time", "Transition_type_id"])?;
    moves.sort();
    let east = |id: i64| types.iter().find(|t| t[0] == id).map(|t| t[1]);
    let broken = || format!("time zone '{}' is incomplete in mysql.time_zone_transition_type", name);
    if types.iter().any(|t| t[1].abs() > 86_400) {
        return Err(broken());
    }
    let from = moves.iter().map(|m| east(m[1]).map(|e| (m[0], e))).collect::<Option<Vec<_>>>().ok_or_else(broken)?;
    let before = types.iter().find(|t| t[2] == 0).or(types.first()).map(|t| t[1]).ok_or_else(broken)?;
    let z = number(Rules { from, before });
    lock().get_or_insert_default().insert(key, (Instant::now(), z));
    Ok(Some(z))
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::testkit::Db;

    /// Paris and London with their changes of 2026 and 2037, as MySQL has
    /// them.
    pub(crate) fn zones(d: &mut Db) {
        let db = std::mem::replace(&mut d.s.database, "mysql".into());
        super::TABLES.iter().for_each(|t| {
            d.ok(t);
        });
        for (id, name, east) in [(1, "Europe/London", 0), (2, "Europe/Paris", 3600), (3, "Etc/UTC", 0)] {
            d.ok(&format!("INSERT INTO time_zone VALUES ({}, 'N')", id));
            d.ok(&format!("INSERT INTO time_zone_name VALUES ('{}', {})", name, id));
            d.ok(&format!("INSERT INTO time_zone_transition_type VALUES ({}, 0, {}, 0, 'STD'), ({0}, 1, {}, 1, 'DST')", id, east, east + 3600));
            if id < 3 {
                d.ok(&format!("INSERT INTO time_zone_transition VALUES ({}, 1743296400, 1), ({0}, 1761440400, 0), ({0}, 1774746000, 1), ({0}, 1792890000, 0), ({0}, 2121901200, 1), ({0}, 2140045200, 0)", id));
            }
        }
        d.s.database = db;
    }
    pub(crate) fn at(d: &mut Db, name: &str) {
        (d.s.time_zone, d.s.offset) = crate::session::time_zone(name).unwrap_or((name.into(), super::NAMED));
    }
    fn table(d: &mut Db, name: &str, key: &str) {
        d.ok(&format!("CREATE TABLE {} (id INT PRIMARY KEY, ts TIMESTAMP NULL, dt DATETIME{})", name, key));
        d.ok(&format!("INSERT INTO {} VALUES (1,'2026-10-24 23:59:00','2026-10-25 00:59:00'),(2,'2026-10-25 00:10:00','2026-10-25 01:10:00'),(3,'2026-10-25 00:30:00','2026-10-25 01:30:00'),(4,'2026-10-25 01:10:00','2026-10-25 01:10:00'),(5,'2026-10-25 01:30:00','2026-10-25 01:30:00'),(6,'2026-10-25 02:00:00','2026-10-25 02:00:00'),(7,'2026-03-29 00:59:59','2026-03-29 00:59:59'),(8,'2026-03-29 01:00:00','2026-03-29 02:00:00'),(9,'2026-03-29 01:30:00','2026-03-29 02:30:00')", name));
    }

    /// All answers here were measured on MySQL 8.0.45.
    #[test]
    fn convert_tz_with_names() {
        let mut d = Db::new();
        assert_eq!(d.q("SELECT CONVERT_TZ('2026-07-01 12:00:00', 'UTC', 'Europe/Paris')"), "NULL");
        d.ok("CREATE TABLE p (id INT PRIMARY KEY, z VARCHAR(20))");
        at(&mut d, "Europe/London");
        assert_eq!(d.err("DELETE FROM p"), "Unknown or incorrect time zone: 'Europe/London'");
        at(&mut d, "SYSTEM");
        zones(&mut d);
        for (t, from, to, want) in [
            ("2026-10-25 01:30:00", "Europe/London", "Etc/UTC", "2026-10-25 00:30:00"),
            ("2026-10-25 02:00:00", "Europe/London", "Etc/UTC", "2026-10-25 02:00:00"),
            ("2026-10-25 00:59:59", "Europe/London", "Etc/UTC", "2026-10-24 23:59:59"),
            ("2026-03-29 01:30:00", "Europe/London", "Etc/UTC", "2026-03-29 01:00:00"),
            ("2026-03-29 01:59:59.5", "Europe/London", "+00:00", "2026-03-29 01:00:00.5"),
            ("2026-10-25 02:30:00", "Europe/Paris", "Etc/UTC", "2026-10-25 00:30:00"),
            ("2040-07-01 12:00:00", "Etc/UTC", "Europe/London", "2040-07-01 12:00:00"),
            ("2037-07-01 12:00:00", "Etc/UTC", "Europe/London", "2037-07-01 13:00:00"),
            ("1969-07-01 12:00:00", "Etc/UTC", "Europe/London", "1969-07-01 12:00:00"),
            ("2026-07-01 12:00:00", "Etc/UTC", "europe/LONDON", "2026-07-01 13:00:00"),
            ("2026-07-01 12:00:00", "Etc/UTC", "No/Zone", "NULL"),
            ("2026-07-01", "Europe/Paris", "+00:00", "2026-06-30 22:00:00"),
        ] {
            assert_eq!(d.q(&format!("SELECT CONVERT_TZ('{}', '{}', '{}')", t, from, to)), want, "{} {} {}", t, from, to);
        }
        d.ok("INSERT INTO p VALUES (1, 'Europe/Paris'), (2, 'Europe/London'), (3, 'x'), (4, NULL), (5, '-05:00')");
        assert_eq!(d.q("SELECT id, CONVERT_TZ('2026-07-01', '+00:00', z) FROM p"), "1|2026-07-01 02:00:00, 2|2026-07-01 01:00:00, 3|NULL, 4|NULL, 5|2026-06-30 19:00:00");
    }

    #[test]
    fn the_hour_that_is_twice_and_the_one_that_is_missing() {
        let mut d = Db::new();
        zones(&mut d);
        table(&mut d, "n", "");
        table(&mut d, "i", ", KEY (ts)");
        table(&mut d, "w", ", KEY (ts DESC)");
        d.ok("CREATE TABLE u (ts TIMESTAMP PRIMARY KEY, id INT)");
        d.ok("INSERT INTO u SELECT ts, id FROM n");
        at(&mut d, "Europe/London");
        assert_eq!(d.q("SELECT id, ts FROM n WHERE id > 1"), "2|2026-10-25 01:10:00, 3|2026-10-25 01:30:00, 4|2026-10-25 01:10:00, 5|2026-10-25 01:30:00, 6|2026-10-25 02:00:00, 7|2026-03-29 00:59:59, 8|2026-03-29 02:00:00, 9|2026-03-29 02:30:00");
        for t in ["n", "i", "u"] {
            assert_eq!(d.q(&format!("SELECT id FROM {} ORDER BY ts", t)), "7, 8, 9, 1, 2, 3, 4, 5, 6", "{}", t);
            assert_eq!(d.q(&format!("SELECT ts AS x, id FROM {} ORDER BY x DESC LIMIT 2, 2", t)), "2026-10-25 01:10:00|4, 2026-10-25 01:30:00|3", "{}", t);
        }
        // What MySQL finds without an index. (By one it takes a time for the
        // first moment that reads so; nadb has one answer: P302.)
        for (cond, want) in [
            ("ts = '2026-10-25 01:30:00'", "3, 5"),
            ("ts >= '2026-10-25 01:20:00' AND ts < '2026-11-01'", "3, 5, 6"),
            ("ts > '2026-10-25 01:30:00' AND ts < '2027-01-01'", "6"),
            ("ts <= '2026-10-25 01:30:00' AND ts > '2026-10-01'", "1, 2, 3, 4, 5"),
            ("ts IN ('2026-10-25 01:10:00', '2026-10-25 01:30:00')", "2, 3, 4, 5"),
            ("ts >= '2026-03-29 01:30:00' AND ts < '2026-04-01'", "8, 9"),
            ("ts > '2026-03-29 01:30:00' AND ts < '2026-04-01'", "8, 9"),
            ("ts < '2026-03-29 01:30:00'", "7"),
            ("ts > '2026-10-25'", "1, 2, 3, 4, 5, 6"),
            // (A last digit of 9 at the end of a range.)
            ("ts <= '2026-10-25 00:59:59' AND ts > '2026-10-01'", "1"),
            ("ts BETWEEN '2026-03-29 00:59:59' AND '2026-03-29 02:29:59'", "7, 8"),
            ("DATE(ts) = '2026-10-25'", "1, 2, 3, 4, 5, 6"),
            ("ts = dt", "1, 2, 3, 4, 5, 6, 7, 8, 9"),
        ] {
            for t in ["n", "i", "w"] {
                assert_eq!(d.q(&format!("SELECT id FROM {} WHERE {} ORDER BY id", t, cond)), want, "{} {}", t, cond);
            }
        }
        for (cond, want) in [("ts <= '2026-03-29 00:59:59'", "7"), ("ts >= '2026-03-29 02:00:00' AND ts < '2026-04-01'", "8, 9"), ("ts > '2026-03-29 00:59:59' AND ts <= '2026-03-29 02:29:59'", "8")] {
            assert_eq!(d.q(&format!("SELECT id FROM w WHERE {} ORDER BY id", cond)), want, "{}", cond);
        }
        assert_eq!(d.q("SELECT id, UNIX_TIMESTAMP(ts), UNIX_TIMESTAMP(dt), UNIX_TIMESTAMP(COALESCE(ts, 1)) FROM n WHERE id IN (3, 5)"), "3|1792888200|1792888200|1792888200, 5|1792891800|1792888200|1792888200");
        assert_eq!(d.q("SELECT id, ROW_NUMBER() OVER (ORDER BY ts) FROM n ORDER BY id"), "1|4, 2|5, 3|6, 4|7, 5|8, 6|9, 7|1, 8|2, 9|3");
        assert_eq!(d.q("SELECT COUNT(*) FROM n WHERE EXISTS (SELECT 1 FROM i WHERE i.ts = n.ts AND i.id = n.id)"), "9");
        assert_eq!(d.q("SELECT n.id FROM n JOIN u ON u.ts = n.ts AND u.id = n.id ORDER BY 1"), "1, 2, 3, 4, 5, 6, 7, 8, 9");
        assert_eq!(d.q("SELECT (SELECT UNIX_TIMESTAMP(n.ts)) FROM n WHERE id = 5"), "1792891800");
        assert_eq!(d.q("SELECT UNIX_TIMESTAMP('2026-10-25 01:30:00.25'), UNIX_TIMESTAMP('2026-03-29 01:30:00'), FROM_UNIXTIME(1792891800)"), "1792888200.25|1774746000|2026-10-25 01:30:00");
    }

    #[test]
    fn writes_keep_the_moment() {
        let mut d = Db::new();
        zones(&mut d);
        d.ok("CREATE TABLE c (ts TIMESTAMP, id INT, x INT, b TIMESTAMP NULL, PRIMARY KEY (ts, id), KEY (b), KEY (x, ts))");
        d.ok("INSERT INTO c VALUES ('2026-10-25 00:30:00', 3, 0, NULL), ('2026-10-25 01:30:00', 5, 0, '2026-10-25 01:30:00')");
        at(&mut d, "Europe/London");
        d.ok("UPDATE c SET x = 1");
        d.ok("UPDATE c SET ts = ts, b = b, x = 2");
        d.ok("UPDATE c JOIN (SELECT 5 i) q ON q.i = c.id SET x = 3");
        d.ok("INSERT INTO c VALUES ('2026-10-25 01:30:00+00:00', 5, 0, NULL) ON DUPLICATE KEY UPDATE x = 4");
        let all = "SELECT id, UNIX_TIMESTAMP(ts), x, UNIX_TIMESTAMP(b) FROM c ORDER BY id";
        assert_eq!(d.q(all), "3|1792888200|2|NULL, 5|1792891800|4|1792891800");
        assert_eq!(d.q("SELECT id FROM c WHERE x = 4 AND ts > '2026-10-25 01:00:00'"), "5");
        assert!(d.err("INSERT INTO c VALUES ('2026-10-25 01:30:00', 3, 0, NULL)").contains("Duplicate entry '2026-10-25 01:30:00-3'"));
        assert!(d.err("INSERT INTO c VALUES ('2026-10-25 01:30:00+00:00', 5, 0, NULL)").contains("Duplicate entry '2026-10-25 01:30:00-5'"));
        d.ok("DELETE FROM c WHERE id = 3");
        assert_eq!(d.q(all), "5|1792891800|4|1792891800");
        // Copied, it is the first moment that reads so; as MySQL.
        d.ok("CREATE TABLE k AS SELECT ts, b FROM c");
        assert_eq!(d.q("SELECT UNIX_TIMESTAMP(ts), UNIX_TIMESTAMP(b) FROM k"), "1792888200|1792888200");
        assert!(d.err("INSERT INTO c VALUES ('2026-03-29 01:30:00', 1, 0, NULL)").contains("Incorrect datetime value: '2026-03-29 01:30:00'"));
        d.ok("INSERT IGNORE INTO c VALUES ('2026-03-29 01:30:00', 1, 0, NULL)");
        d.ok("DELETE FROM c WHERE ts >= '2026-10-25 01:00:00'");
        assert_eq!(d.q("SELECT id, ts FROM c"), "1|2026-03-29 02:00:00");
        at(&mut d, "SYSTEM");
        assert_eq!(d.q("SELECT id, ts FROM c"), "1|2026-03-29 01:00:00");
        assert_eq!(d.q("SELECT COUNT(*) FROM c WHERE x >= 0"), "1");
    }

    #[test]
    fn now_in_the_later_hour() {
        let mut d = Db::new();
        zones(&mut d);
        at(&mut d, "Europe/London");
        d.s.stamp = 1_792_891_800_000_000;
        d.ok("CREATE TABLE nn (id INT PRIMARY KEY, a TIMESTAMP DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP, b TIMESTAMP NULL, x INT)");
        d.ok("INSERT INTO nn (id, b) VALUES (1, NOW())");
        assert_eq!(d.q("SELECT UNIX_TIMESTAMP(a), UNIX_TIMESTAMP(b), a, b FROM nn"), "1792891800|1792888200|2026-10-25 01:30:00|2026-10-25 01:30:00");
        d.ok("UPDATE nn SET a = '2026-01-01'");
        d.ok("UPDATE nn SET x = 1");
        assert_eq!(d.q("SELECT UNIX_TIMESTAMP(a) FROM nn"), "1792891800");
        assert_eq!(d.q("SELECT UNIX_TIMESTAMP(), UNIX_TIMESTAMP(NOW()), NOW(), UTC_TIMESTAMP()"), "1792891800|1792888200|2026-10-25 01:30:00|2026-10-25 01:30:00");
    }
}
