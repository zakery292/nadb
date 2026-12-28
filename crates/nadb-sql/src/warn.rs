//! What a statement did, and has something to say about: what SHOW WARNINGS
//! shows after it.

/// Kept to be shown of one statement (MySQL's max_error_count); the others
/// are only counted.
pub const SHOWN: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Note,
    Warning,
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        ["Note", "Warning", "Error"][self as usize]
    }
    pub fn read(s: &str) -> Option<Level> {
        [Level::Note, Level::Warning, Level::Error].into_iter().find(|l| l.name() == s)
    }
}

/// `code` 0: nadb's own words for an error, which the MySQL port numbers.
#[derive(Clone, Debug, PartialEq)]
pub struct Warning {
    pub level: Level,
    pub code: u16,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Warned {
    pub n: u64,
    pub errors: u64,
    pub list: Vec<Warning>,
}

impl Warned {
    pub fn add(&mut self, level: Level, code: u16, text: impl Into<String>) {
        self.n += 1;
        self.errors += (level == Level::Error) as u64;
        if self.list.len() < SHOWN {
            self.list.push(Warning { level, code, text: text.into() });
        }
    }
    pub fn append(&mut self, other: Warned) {
        self.n += other.n;
        self.errors += other.errors;
        let room = SHOWN - self.list.len().min(SHOWN);
        self.list.extend(other.list.into_iter().take(room));
    }
}

/// The value a warning tells of, blanked.
pub(crate) fn without_value(w: &mut Warning) {
    if matches!(w.code, 1292 | 1366 | 1411) {
        if let (Some(a), Some(b)) = (w.text.find('\''), w.text.rfind('\'')) {
            if a < b {
                w.text.replace_range(a + 1..b, "...");
            }
        }
    }
}

/// A value as a message shows it.
pub fn shown(t: &str) -> String {
    t.chars().take(128).collect()
}

/// Is all of `t` a number (spaces around it are fine)?
fn whole_number(t: &str, integer: bool) -> bool {
    let t = t.trim_matches(|c: char| c.is_ascii_whitespace());
    let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let mut rest = t.strip_prefix(['+', '-']).unwrap_or(t);
    let before = digits(rest);
    rest = &rest[before..];
    let mut after = 0;
    if !integer {
        if let Some(r) = rest.strip_prefix('.') {
            after = digits(r);
            rest = &r[after..];
        }
        if let Some(r) = rest.strip_prefix(['e', 'E']).filter(|_| before + after > 0) {
            let r = r.strip_prefix(['+', '-']).unwrap_or(r);
            let n = digits(r);
            if n > 0 {
                rest = &r[n..];
            }
        }
    }
    before + after > 0 && rest.is_empty()
}

/// The text of a value that is taken for a number and is not all of one.
pub(crate) fn not_a_number(v: &crate::value::Value, integer: bool) -> Option<String> {
    use crate::value::Value;
    let t = match v {
        Value::Text(t) => t.clone(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        _ => return None,
    };
    // (MySQL says nothing of an empty text taken for a DOUBLE.)
    (!whole_number(&t, integer) && (integer || !t.is_empty())).then(|| shown(&t))
}

/// What CAST(v AS ty) lost of `v`.
pub(crate) fn of_cast(v: &crate::value::Value, ty: &str, made: &crate::value::Value) -> Vec<(u16, String)> {
    use crate::value::{Kind, Value};
    let mut out = Vec::new();
    if let (Some(Kind::Dec { .. }), Value::Text(t)) = (crate::eval::cast_kind(ty), v) {
        // (Its words for a text without a number, as they are.)
        if !t.trim_start().trim_start_matches(['+', '-']).trim_start_matches('.').starts_with(|c: char| c.is_ascii_digit()) {
            out.push((1366, "Incorrect DECIMAL value: '0' for column '' at row -1".to_string()));
        }
        if t.is_empty() {
            out.push((1292, "Truncated incorrect DECIMAL value: ''".into()));
        }
    }
    out.extend(cast_lost(v, ty, made));
    out
}

fn cast_lost(v: &crate::value::Value, ty: &str, made: &crate::value::Value) -> Option<(u16, String)> {
    use crate::value::{Kind, Value};
    if v.is_null() {
        return None;
    }
    let truncated = |what: &str, t: String| Some((1292, format!("Truncated incorrect {} value: '{}'", what, t)));
    match crate::eval::cast_kind(ty) {
        Some(Kind::Int { .. }) => not_a_number(v, true).and_then(|t| truncated("INTEGER", t)),
        Some(Kind::Dec { .. }) => not_a_number(v, false).and_then(|t| truncated("DECIMAL", t)),
        Some(Kind::Float { .. }) => not_a_number(v, false).and_then(|t| truncated("DOUBLE", t)),
        Some(Kind::Date | Kind::DateTime { .. }) if made.is_null() => Some((1292, format!("Incorrect datetime value: '{}'", shown(&v.to_text()?)))),
        Some(Kind::Time { .. }) if made.is_null() => truncated("time", shown(&v.to_text()?)),
        kind @ (None | Some(Kind::Bytes { .. })) => {
            let (a, b) = (v.to_text()?, made.to_text()?);
            let cut = if kind.is_none() { b.chars().count() < a.chars().count() } else { matches!(made, Value::Bytes(m) if m.len() < a.len()) };
            cut.then(|| ty.split_once(')')).flatten().and_then(|(t, _)| truncated(&format!("{})", t.to_uppercase()), shown(&a)))
        }
        _ => None,
    }
}

/// (Most are: they need not be read a second time.)
fn surely_a_date(t: &[u8]) -> bool {
    let two = |i: usize| if t[i].is_ascii_digit() && t[i + 1].is_ascii_digit() { (t[i] - b'0') * 10 + t[i + 1] - b'0' } else { 99 };
    (t.len() == 10 || t.len() >= 19 && t[10] == b' ') && t[4] == b'-' && t[7] == b'-' && two(0) < 99 && two(2) < 99 && (1..=12).contains(&two(5)) && (1..=28).contains(&two(8))
}

pub(crate) struct Told {
    pub code: u16,
    pub text: String,
    /// Only if the answer is NULL.
    pub if_null: bool,
}

/// What a function may have to say of its arguments.
pub(crate) fn before(name: &str, args: &[crate::value::Value]) -> Vec<Told> {
    use crate::value::Value;
    let not_date = |i: usize| match args.get(i) {
        Some(Value::Text(t)) if surely_a_date(t.as_bytes()) => None,
        Some(v @ Value::Text(t)) if crate::dates::cast_date(v, Some(6)).is_null() => Some(shown(t)),
        _ => None,
    };
    let of = |code, text: String, if_null| vec![Told { code, text, if_null }];
    match name {
        "abs" | "round" | "truncate" | "ceil" | "ceiling" | "floor" | "sqrt" | "exp" | "ln" | "log" | "log2" | "log10" | "sin" | "cos" | "tan" | "cot" | "asin" | "acos" | "atan" | "pow" | "power" | "sign" | "degrees" | "radians" => {
            args.iter().filter(|v| matches!(v, Value::Text(_) | Value::Bytes(_))).filter_map(|v| not_a_number(v, false)).map(|t| Told { code: 1292, text: format!("Truncated incorrect DOUBLE value: '{}'", t), if_null: false }).collect()
        }
        "date" | "year" | "month" | "monthname" | "day" | "dayofmonth" | "dayname" | "dayofweek" | "dayofyear" | "weekday" | "week" | "weekofyear" | "yearweek" | "quarter" | "last_day" | "to_days" | "to_seconds" | "date_format" | "date_add" | "date_sub" | "adddate" | "subdate" => {
            not_date(0).map_or(Vec::new(), |t| of(1292, format!("Incorrect datetime value: '{}'", t), true))
        }
        "datediff" => [0, 1].into_iter().filter_map(not_date).take(1).map(|t| Told { code: 1292, text: format!("Incorrect datetime value: '{}'", t), if_null: true }).collect(),
        "str_to_date" => match args {
            [Value::Text(t), Value::Text(_)] => of(1411, format!("Incorrect datetime value: '{}' for function str_to_date", shown(t)), true),
            _ => Vec::new(),
        },
        "inet_aton" | "inet6_aton" | "unhex" => match args {
            [Value::Text(t)] => of(1411, format!("Incorrect string value: ''{}'' for function {}", shown(t), name), true),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_a_number() {
        for t in ["1", " 1 ", "-1", "+1.5", ".5", "5.", "1e3", "1E-3"] {
            assert!(whole_number(t, false), "{}", t);
        }
        for t in ["", " ", "x", "1x", "1e", "e3", "1 2", "--1", "."] {
            assert!(!whole_number(t, false), "{}", t);
        }
        assert!(whole_number("-12", true) && !whole_number("1.5", true) && !whole_number("1e3", true));
    }

    /// Measured on MySQL 8.0.45.
    #[test]
    fn what_a_statement_warns_of() {
        let d = crate::testkit::Db::new();
        d.ok("CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(10), n INT)");
        let codes = |w: Warned| w.list.iter().map(|w| format!("{} {}", w.code, w.text)).collect::<Vec<_>>().join("; ");
        let o = d.ok("INSERT INTO t VALUES (1,'a',0),(2,'2x',2)");
        assert_eq!((o.note.as_deref(), o.warned.n), (Some("Records: 2  Duplicates: 0  Warnings: 0"), 0));
        let o = d.ok("INSERT IGNORE INTO t VALUES (1,'b',0),(3,'c',3),(3,'d',3)");
        assert_eq!((o.note.as_deref(), o.warned.n), (Some("Records: 3  Duplicates: 2  Warnings: 0"), 2));
        assert_eq!(d.ok("INSERT INTO t VALUES (1,'a',0),(2,'2x',9),(5,'5',5) ON DUPLICATE KEY UPDATE n = VALUES(n)").note.as_deref(), Some("Records: 3  Duplicates: 1+1  Warnings: 0"));
        assert_eq!(d.ok("REPLACE INTO t VALUES (1,'a',0),(2,'2x',2),(6,'6',6)").note.as_deref(), Some("Records: 3  Duplicates: 1  Warnings: 0"));
        assert_eq!(d.ok("INSERT INTO t VALUES (7,'7',7)").note, None);
        assert_eq!(codes(d.ok("DROP TABLE IF EXISTS a, b").warned), "1051 Unknown table 'app.a'; 1051 Unknown table 'app.b'");
        assert_eq!(codes(d.ok("CREATE TABLE IF NOT EXISTS t (id INT)").warned), "1050 Table 't' already exists");
        // Only the branch that is asked for is worked out, so a guarded
        // division is none by zero, in a write either.
        assert_eq!(d.ok("UPDATE t SET n = IF(n = 0, 0, id / n)").warned.n, 0);
        d.ok("UPDATE t SET n = IFNULL(id, 1 / 0)");
        d.ok("UPDATE t SET n = COALESCE(id, 1 / 0)");
        assert_eq!(d.err("UPDATE t SET n = IF(id = 1, 1 / 0, 1)"), "Division by 0");
        for (sql, want) in [
            ("SELECT 1 / 0, 5 % 0, LN(0)", "1365 Division by 0; 1365 Division by 0; 3020 Invalid argument for logarithm"),
            ("SELECT CAST('5x' AS SIGNED), '5x' + 1, CAST('abc' AS CHAR(2))", "1292 Truncated incorrect INTEGER value: '5x'; 1292 Truncated incorrect DOUBLE value: '5x'; 1292 Truncated incorrect CHAR(2) value: 'abc'"),
            ("SELECT YEAR('x'), YEAR('2026-02-30'), YEAR('2026-02-03')", "1292 Incorrect datetime value: 'x'; 1292 Incorrect datetime value: '2026-02-30'"),
            ("SELECT IF(0, 1 / 0, 1), COALESCE(1, 1 / 0)", ""),
        ] {
            let mut ctx = crate::eval::Ctx::new(crate::testkit::NOW, 42);
            let crate::ast::Stmt::Select(sel) = crate::testkit::Db::stmt(sql) else { panic!() };
            crate::query::select(&sel, &d.cat(), &d, &mut ctx, &d.s).unwrap();
            assert_eq!(codes(ctx.more.warned()), want, "{}", sql);
        }
    }

    #[test]
    fn group_concat_is_cut_as_asked() {
        let mut d = crate::testkit::Db::new();
        d.s.concat_max = 10;
        assert_eq!(d.q("SELECT GROUP_CONCAT(a) FROM (SELECT 'abc' a UNION ALL SELECT 'def' UNION ALL SELECT 'ghi') t"), "abc,def,gh");
        assert_eq!(d.q("SELECT GROUP_CONCAT(a) FROM (SELECT 'aééééééé' a) t"), "aéééé"); // 11 bytes would cut one in two
        d.s.concat_max = 0;
        assert_eq!(d.q("SELECT LENGTH(GROUP_CONCAT(a)) FROM (SELECT REPEAT('a', 3000) a) t"), "1024");
    }

    #[test]
    fn counts_past_what_is_kept() {
        let (mut a, mut b) = (Warned::default(), Warned::default());
        for _ in 0..SHOWN - 1 {
            a.add(Level::Warning, 1365, "Division by 0");
        }
        b.add(Level::Error, 1062, "x");
        b.add(Level::Note, 1051, "y");
        a.append(b);
        assert_eq!((a.n, a.errors, a.list.len()), (SHOWN as u64 + 1, 1, SHOWN));
    }
}
