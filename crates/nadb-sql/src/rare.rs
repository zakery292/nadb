//! Settings of a connection that few programs change, together: they go to
//! the node that answers as one word, and only when one is not the default.

use crate::exec::Session;
use crate::value::Value;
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
    /// insert_id: the next AUTO_INCREMENT value; 0: the table's own.
    pub insert_id: u64,
}

impl Rare {
    /// The word (without its name) for a frame; None: all defaults.
    pub fn word(&self) -> Option<String> {
        (*self != Rare::default()).then(|| format!("{}/{}/{}/{}/{}", self.locale, self.week, self.div.map_or(-1, i64::from), self.depth.map_or(-1, i64::from), self.insert_id))
    }
    pub fn read(w: &str) -> Option<Rare> {
        let mut p = w.split('/');
        let mut next = || p.next();
        Some(Rare { locale: next()?.parse().ok()?, week: next()?.parse().ok()?, div: next()?.parse().ok(), depth: next()?.parse().ok(), insert_id: next()?.parse().ok()? })
    }
}

/// `@@name`, if it is one of these.
pub(crate) fn variable(n: &str, r: &Rare) -> Option<Value> {
    Some(match n {
        "lc_time_names" => Value::Text(names(r.locale)[0].into()),
        "default_week_format" => Value::UInt(r.week.into()),
        "div_precision_increment" => Value::UInt(r.div.unwrap_or(4).into()),
        "cte_max_recursion_depth" => Value::UInt(r.depth.unwrap_or(1000).into()),
        "insert_id" => Value::UInt(r.insert_id),
        _ => return None,
    })
}

/// MySQL's locales in the order of their numbers, a line each: the name, the
/// months, the months in short, the days from Monday, the days in short.
const LOCALES: &str = include_str!("locales.txt");

/// The words of a locale: 1 + 12 + 12 + 7 + 7.
pub(crate) fn names(locale: u8) -> &'static [&'static str] {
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
}

/// div_precision_increment of the statement running on this thread.
pub(crate) fn div() -> u8 {
    DIV.get()
}

/// Sets it for this thread until it is dropped.
pub(crate) struct Digits(u8);
impl Digits {
    pub(crate) fn of(s: &Session) -> Digits {
        Digits::new(s.rare.div.unwrap_or(4))
    }
    pub(crate) fn new(n: u8) -> Digits {
        Digits(DIV.replace(n))
    }
}
impl Drop for Digits {
    fn drop(&mut self) {
        DIV.set(self.0);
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
        assert!(LOCALES.lines().all(|l| l.split('|').count() == 39));
        assert_eq!((locale(&Value::Text("DE_de".into())), locale(&Value::Int(7))), (Ok(4), Ok(7)));
        assert_eq!(locale(&Value::Text("xx".into())), Err("Unknown locale: 'xx'".into()));
    }

    #[test]
    fn what_they_change() {
        let mut d = Db::new();
        d.s.rare = Rare { locale: 4, week: 3, div: Some(2), depth: Some(10), insert_id: 0 };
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
        assert!(d.err("WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM s WHERE n<11) SELECT COUNT(*) FROM s").contains("aborted after 11 iterations"));
        d.s.rare.insert_id = 50;
        d.ok("INSERT INTO t (id, a) VALUES (60, 1), (NULL, 2), (NULL, 3)");
        assert_eq!(d.q("SELECT id, a FROM t WHERE a < 7"), "50|2, 60|1, 61|3");
    }
}
