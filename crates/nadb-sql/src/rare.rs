//! Settings of a connection that few programs change, together: they go to
//! the node that answers as one word, and only when one is not the default.

use crate::exec::Session;
use crate::value::{TextMode, Value};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rare {
    /// lc_time_names: its line in locales.txt.
    pub locale: u8,
    /// default_week_format.
    pub week: u8,
    /// div_precision_increment; None: 4.
    pub div: Option<u8>,
    /// cte_max_recursion_depth; None: 1000.
    pub depth: Option<u32>,
    /// collation_connection, which decides where no column does: MySQL's
    /// number for it; 0: utf8mb4_0900_ai_ci.
    pub names: u16,
    /// While a prepared statement runs, whose texts have the collation of its
    /// prepare (`names`): what @@collation_connection says, the session's own.
    pub shown: Option<u16>,
    /// insert_id: the next AUTO_INCREMENT value; 0: the table's own.
    pub insert_id: u64,
    /// innodb_lock_wait_timeout, in seconds; None: 50.
    pub row_wait: Option<u32>,
    /// lock_wait_timeout, in seconds; None: a year.
    pub table_wait: Option<u32>,
    /// wait_timeout, in seconds; None: 8 hours. Open cursors end after it.
    pub idle: Option<u32>,
}

impl Rare {
    /// How many seconds a statement waits for a row, or (`table`) for the
    /// end of an ALTER.
    pub fn waits(&self, table: bool) -> u64 {
        if table { self.table_wait.unwrap_or(31_536_000).into() } else { self.row_wait.unwrap_or(50).into() }
    }
    pub fn idles(&self) -> u64 {
        self.idle.unwrap_or(28_800).into()
    }
    /// The word (without its name) for a frame; None: all defaults.
    pub fn word(&self) -> Option<String> {
        (*self != Rare::default()).then(|| format!("{}/{}/{}/{}/{}/{}/{}/{}/{}/{}", self.locale, self.week, self.div.map_or(-1, i64::from), self.depth.map_or(-1, i64::from), self.insert_id, self.names, self.row_wait.map_or(-1, i64::from), self.table_wait.map_or(-1, i64::from), self.shown.map_or(-1, i64::from), self.idle.map_or(-1, i64::from)))
    }
    pub fn read(w: &str) -> Option<Rare> {
        let mut p = w.split('/');
        let mut next = || p.next();
        Some(Rare { locale: next()?.parse().ok()?, week: next()?.parse().ok()?, div: next()?.parse().ok(), depth: next()?.parse().ok(), insert_id: next()?.parse().ok()?, names: next()?.parse().ok()?, row_wait: next().and_then(|v| v.parse().ok()), table_wait: next().and_then(|v| v.parse().ok()), shown: next().and_then(|v| v.parse().ok()), idle: next().and_then(|v| v.parse().ok()) })
    }
}

/// `@@name`, if it is one of these.
pub(crate) fn variable(n: &str, r: &Rare) -> Option<Value> {
    let names = r.shown.unwrap_or(r.names);
    Some(match n {
        "lc_time_names" => Value::Text(words(r.locale)[0].into()),
        "default_week_format" => Value::UInt(r.week.into()),
        "div_precision_increment" => Value::UInt(r.div.unwrap_or(4).into()),
        "cte_max_recursion_depth" => Value::UInt(r.depth.unwrap_or(1000).into()),
        "insert_id" => Value::UInt(r.insert_id),
        "innodb_lock_wait_timeout" => Value::UInt(r.waits(false)),
        "lock_wait_timeout" => Value::UInt(r.waits(true)),
        "wait_timeout" => Value::UInt(r.idles()),
        "collation_connection" => Value::Text(named(names).into()),
        "character_set_connection" | "character_set_client" | "character_set_results" if names != 0 => Value::Text(named(names).split('_').next().unwrap_or("").into()),
        _ => return None,
    })
}

/// MySQL's locales in the order of their numbers, a line each: the name, the
/// months, the months in short, the days from Monday, the days in short.
const LOCALES: &str = include_str!("locales.txt");

/// The words of a locale: 1 + 12 + 12 + 7 + 7.
pub(crate) fn words(locale: u8) -> &'static [&'static str] {
    static ALL: std::sync::OnceLock<Vec<Vec<&str>>> = std::sync::OnceLock::new();
    let all = ALL.get_or_init(|| LOCALES.lines().map(|l| l.split('|').collect()).collect());
    all.get(usize::from(locale)).unwrap_or(&all[0])
}

/// A locale by its name or number.
pub fn locale(v: &Value) -> Result<u8, String> {
    let at = match v {
        Value::Text(t) => LOCALES.lines().position(|l| l.split('|').next().is_some_and(|n| n.eq_ignore_ascii_case(t))),
        v => v.as_i128().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < LOCALES.lines().count()),
    };
    at.map(|i| i as u8).ok_or_else(|| format!("Unknown locale: '{}'", v.to_text().unwrap_or_else(|| "NULL".into())))
}

thread_local! {
    static DIV: Cell<u8> = const { Cell::new(4) };
    /// May a comparison have a zero date, may CAST make one or one with a
    /// month or day 0? (session::ZERO_DATE, ZERO_IN_DATE)
    static ZERO: Cell<u8> = const { Cell::new(ZEROS) };
    static TEXTS: Cell<(u16, TextMode)> = const { Cell::new((0, TextMode::ALL[0])) };
}

/// The collations a connection may have, and their numbers.
pub const CONNECTION: &[(u16, &str)] = &[
    (0, "utf8mb4_0900_ai_ci"), (255, "utf8mb4_0900_ai_ci"), (305, "utf8mb4_0900_as_ci"), (278, "utf8mb4_0900_as_cs"), (309, "utf8mb4_0900_bin"), (224, "utf8mb4_unicode_ci"), (246, "utf8mb4_unicode_520_ci"),
    (45, "utf8mb4_general_ci"), (46, "utf8mb4_bin"), (33, "utf8mb3_general_ci"), (192, "utf8mb3_unicode_ci"), (214, "utf8mb3_unicode_520_ci"), (83, "utf8mb3_bin"), (11, "ascii_general_ci"), (65, "ascii_bin"), (63, "binary"),
];

fn named(names: u16) -> &'static str {
    CONNECTION.iter().find(|c| c.0 == names).unwrap_or(&CONNECTION[0]).1
}

/// The number of a collation; None: no connection may have it.
pub fn connection(collation: &str) -> Option<u16> {
    CONNECTION.iter().find(|c| c.1 == collation).map(|c| c.0)
}

pub(crate) fn number() -> u16 {
    TEXTS.get().0
}

/// How the statement running on this thread compares texts of no column.
pub(crate) fn texts() -> TextMode {
    TEXTS.get().1
}

/// collation_connection of the statement running on this thread.
pub(crate) fn names() -> &'static str {
    named(TEXTS.get().0)
}

/// div_precision_increment of the statement running on this thread.
pub(crate) fn div() -> u8 {
    DIV.get()
}

const ZEROS: u8 = crate::session::ZERO_DATE | crate::session::ZERO_IN_DATE;

pub(crate) fn zero_dates() -> bool {
    ZERO.get() & crate::session::ZERO_DATE != 0
}

pub(crate) fn zeros() -> u8 {
    ZERO.get()
}

/// Sets all for this thread until it is dropped.
pub(crate) struct Digits(u8, (u16, TextMode), u8);
impl Digits {
    pub(crate) fn of(s: &Session) -> Digits {
        let d = Digits::new(s.rare.div.unwrap_or(4), s.rare.names);
        ZERO.set(s.modes & ZEROS);
        d
    }
    /// As another thread of the statement has them.
    pub(crate) fn there(n: u8, names: u16, zeros: u8) -> Digits {
        let d = Digits::new(n, names);
        ZERO.set(zeros);
        d
    }
    /// For the expressions of a table: its texts compare by the default
    /// collation, whoever writes a row.
    pub(crate) fn usual() -> Digits {
        // Keep the existing zero-date rule for stored expressions. A text
        // range bound with a missing month or day follows the writer.
        Digits::there(DIV.get(), 0, ZERO.get() | crate::session::ZERO_DATE)
    }
    pub(crate) fn new(n: u8, names: u16) -> Digits {
        Digits(DIV.replace(n), TEXTS.replace((names, TextMode::from_collation(named(names)))), ZERO.replace(ZEROS))
    }
}
impl Drop for Digits {
    fn drop(&mut self) {
        DIV.set(self.0);
        TEXTS.set(self.1);
        ZERO.set(self.2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    #[test]
    fn as_a_word() {
        assert_eq!(Rare::default().word(), None);
        for r in [Rare { locale: 4, ..Rare::default() }, Rare { week: 3, div: Some(0), depth: Some(0), insert_id: u64::MAX, ..Rare::default() }] {
            assert_eq!(Rare::read(&r.word().unwrap()), Some(r));
        }
        let r = Rare { row_wait: Some(1), table_wait: Some(2), ..Rare::default() };
        assert_eq!(Rare::read(&r.word().unwrap()), Some(r));
        let r = Rare { names: 46, shown: Some(0), ..Rare::default() };
        assert_eq!(Rare::read(&r.word().unwrap()), Some(r));
        assert_eq!(variable("collation_connection", &r), Some(Value::Text("utf8mb4_0900_ai_ci".into())));
        // (From a node of an older version, which has six.)
        assert_eq!(Rare::read("4/0/-1/-1/0/0"), Some(Rare { locale: 4, ..Rare::default() }));
        assert!(LOCALES.lines().all(|l| l.split('|').count() == 39));
        assert_eq!((locale(&Value::Text("DE_de".into())), locale(&Value::Int(7))), (Ok(4), Ok(7)));
        assert_eq!(locale(&Value::Text("xx".into())), Err("Unknown locale: 'xx'".into()));
    }

    #[test]
    fn what_they_change() {
        let mut d = Db::new();
        d.s.rare = Rare { locale: 4, week: 3, div: Some(2), depth: Some(10), insert_id: 0, ..Rare::default() };
        assert_eq!(d.q("SELECT DAYNAME('2026-01-05'), MONTHNAME('2026-03-05'), DATE_FORMAT('2026-03-05', '%W %a %M %b')"), "Montag|März|Donnerstag Do März Mär");
        assert_eq!(d.q("SELECT WEEK('2026-01-04'), WEEK('2026-01-04', 0), YEARWEEK('2026-01-04'), DATE_FORMAT('2026-01-04', '%U %u')"), "1|1|202601|01 01");
        d.ok("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a INT)");
        d.ok("INSERT INTO t (a) VALUES (7), (7)");
        assert_eq!(d.q("SELECT 1/3, 1.25/3, AVG(a), AVG(a/3), 10/4, SUM(a)/3, 1/3 FROM t"), "0.33|0.4167|7.00|2.3333|2.50|4.67|0.33");
        d.s.rare.div = Some(0);
        assert_eq!(d.q("SELECT 1/3, 2/3, AVG(a), 1/3*3 FROM t"), "0|0|7|0");
        d.s.rare.div = None;
        assert_eq!(d.q("SELECT 1/3, AVG(a) FROM t"), "0.3333|7.0000");
        assert_eq!(d.q("WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM s WHERE n<10) SELECT COUNT(*) FROM s"), "10");
        assert!(d.q("WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM s WHERE n<11) SELECT COUNT(*) FROM s").contains("aborted after 11 iterations"));
        d.s.rare.insert_id = 50;
        d.ok("INSERT INTO t (id, a) VALUES (60, 1), (NULL, 2), (NULL, 3)");
        assert_eq!(d.q("SELECT id, a FROM t WHERE a < 7"), "50|2, 51|3, 60|1");
    }
}
