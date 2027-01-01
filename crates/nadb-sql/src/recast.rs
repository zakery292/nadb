//! A column's value on its way into a column of another type: UPDATE t SET a = b,
//! INSERT ... SELECT, ALTER TABLE ... MODIFY. What MySQL makes of it depends on the
//! type it comes from, and a `Value` does not say that: a TIME is a text here, a
//! BIT a number, the bytes '12' of a VARBINARY look like those of X'3132'.
//! (Measured on MySQL 9.7.4: compat/matrix.js.)

use crate::catalog::ColDef;
use crate::value::{double_text, latin1_char, parse_number, Charset, Kind, Value};

/// What of a column's type is not in its `Kind`, as it changes no order and no key.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shown {
    /// The width of a ZEROFILL; 0: none.
    pub zeros: u8,
    /// FLOAT(7,3), DOUBLE(7,3): all its digits, and those behind the point.
    pub digits: Option<(u8, u8)>,
}

impl Shown {
    pub fn of(t: &crate::ast::Type) -> Shown {
        use crate::ast::Base;
        let a = |i: usize| t.args.get(i).and_then(|n| u8::try_from(*n).ok());
        let whole = match t.base {
            Base::TinyInt => 3,
            Base::SmallInt => 5,
            Base::MediumInt => 8,
            Base::Int => 10,
            Base::BigInt => 20,
            _ => 0,
        };
        Shown {
            zeros: if t.zerofill && whole > 0 { a(0).unwrap_or(whole) } else { 0 },
            digits: if matches!(t.base, Base::Float | Base::Double) { a(0).zip(a(1)) } else { None },
        }
    }

    /// `f` as a column with these digits holds it, and whether it was out of its
    /// range (then it is the end of that).
    pub(crate) fn fit(&self, f: f64, single: bool) -> (f64, bool) {
        let Some((all, behind)) = self.digits.filter(|d| d.1 < 31) else { return (f, false) };
        let step = 10f64.powi(behind.into());
        let most = 10f64.powi(i32::from(all.max(behind) - behind)) - 1.0 / step;
        let r = f.floor() + ((f - f.floor()) * step).round_ties_even() / step;
        let r = if r.is_finite() { r } else { f };
        let (r, past) = if r.abs() > most { (most.copysign(r), true) } else { (r, false) };
        (if single { r as f32 as f64 } else { r }, past)
    }
}

/// Where a value comes from.
#[derive(Clone, Debug)]
pub struct Origin {
    pub kind: Kind,
    pub shown: Shown,
}

impl Origin {
    pub fn of(c: &ColDef) -> Origin {
        Origin { kind: c.kind.clone(), shown: c.shown }
    }
}

/// How it gets there.
#[derive(Clone, Copy, PartialEq)]
pub enum Way {
    /// UPDATE and INSERT ... SELECT.
    Written,
    /// ... without strict mode.
    Loose,
    /// ALTER TABLE: more goes by the text that a value has.
    Altered,
}

impl Way {
    pub fn of(s: &crate::exec::Session) -> Way {
        if crate::session::is_strict(s) { Way::Written } else { Way::Loose }
    }
}

/// A FLOAT as a text: MySQL writes six digits of it.
pub fn single_text(f: f64) -> String {
    let six: f64 = format!("{:.5e}", f).parse().unwrap_or(f);
    Value::Float(six).to_text().unwrap_or_default()
}

/// The text of a FLOAT or DOUBLE column's value.
pub(crate) fn float_text(f: f64, single: bool, shown: Shown) -> String {
    match shown.digits {
        Some((_, behind)) if behind < 31 => format!("{:.*}", behind.into(), f),
        _ if single => single_text(f),
        _ => Value::Float(f).to_text().unwrap_or_default(),
    }
}

/// A DOUBLE in a text column of `width` characters: with as many of its digits as
/// have room (1/3 in a CHAR(5) is 0.333). None: it has no room at all.
pub(crate) fn narrow_text(f: f64, width: usize) -> Option<String> {
    let whole = Value::Float(f).to_text()?;
    if whole.len() <= width {
        return Some(whole);
    }
    (0..17).rev().map(|n| format!("{:.*e}", n, f).parse().map_or(String::new(), |r: f64| {
        if !r.is_finite() {
            return String::new();
        }
        let plain = Value::Float(r).to_text().unwrap_or_default();
        if plain.len() <= width { plain } else { double_text(r) }
    })).find(|t| !t.is_empty() && t.len() <= width)
}

/// The digits of a date or a time as a number: 10:11:12.5 is 101112.5.
fn digits(t: &str) -> Value {
    let n: String = t.chars().enumerate().filter(|(i, c)| c.is_ascii_digit() || *c == '.' || *i == 0 && *c == '-').map(|x| x.1).collect();
    parse_number(&n).unwrap_or(Value::Int(0))
}

fn is_number(k: &Kind) -> bool {
    matches!(k, Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Year | Kind::Bit { .. })
}

/// May it be longer than a CHAR or BINARY? (MySQL gives those the text of a
/// number as such, and a TEXT or BLOB what the column shows.)
fn is_long(k: &Kind) -> bool {
    match k {
        Kind::Text { max_chars, members: None, .. } => max_chars.is_none(),
        Kind::Bytes { max, fixed: false } => max.is_none_or(|m| m >= 65_535),
        _ => false,
    }
}

/// `v`, which a column of `from` held, as the value to give to a column of `to`.
/// `today`: the day a TIME is of, yyyy-mm-dd.
pub(crate) fn given(v: Value, from: &Origin, to: &Kind, way: Way, today: &str) -> Result<Value, String> {
    let altered = way == Way::Altered;
    let text = matches!(to, Kind::Text { .. } | Kind::Bytes { .. });
    let members = if let Kind::Text { members, .. } = to { members.is_some() } else { false };
    let as_shown = text && (is_long(to) || altered);
    let day = matches!(to, Kind::Date | Kind::DateTime { .. });
    // (Read back of an INSERT ... SELECT it is a number like any other.)
    let v = match (v, &from.kind) {
        (Value::Int(n), Kind::Bit { .. } | Kind::Year) if n >= 0 => Value::UInt(n as u64),
        (v, _) => v,
    };
    Ok(match (v, &from.kind) {
        (Value::Null, _) => Value::Null,
        // Numbers.
        (v @ (Value::UInt(_) | Value::Int(_)), Kind::Int { .. }) if as_shown && from.shown.zeros > 0 => {
            Value::Text(format!("{:0>w$}", v.to_text().unwrap_or_default(), w = from.shown.zeros.into()))
        }
        (Value::UInt(y), Kind::Year) if as_shown => Value::Text(format!("{:04}", y)),
        (Value::UInt(n), Kind::Bit { bits }) if is_long(to) => bytes(n.to_be_bytes()[8 - (*bits as usize).div_ceil(8)..].to_vec(), to),
        (Value::Float(f), Kind::Float { single, .. }) if as_shown => Value::Text(float_text(f, *single, from.shown)),
        (v @ (Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Big(_)), Kind::Int { .. } | Kind::Dec { .. }) if altered && members => Value::Text(v.to_text().unwrap_or_default()),
        // (All its 64 bits, whatever they stand for.)
        (Value::Int(n), Kind::Int { .. }) if matches!(to, Kind::Bit { bits: 64 }) => Value::UInt(n as u64),
        (Value::Float(f), Kind::Float { .. }) if altered && matches!(to, Kind::Year) => Value::Float(f.round_ties_even()),
        // (A member by its number: what is behind the point is cut off.)
        (Value::Float(f), _) if members => Value::Int(f.trunc() as i64),
        (Value::Dec(n, s), _) if members => Value::Int(i64::try_from(n / 10i128.checked_pow(s.into()).unwrap_or(i128::MAX)).unwrap_or(if n < 0 { i64::MIN } else { i64::MAX })),
        // (0 is the day 0000-00-00, if the mode lets it in; 127 is 000127.)
        (v @ (Value::Int(_) | Value::UInt(_) | Value::Dec(..) | Value::Float(_)), k) if day && (!altered || matches!(k, Kind::Bit { .. })) && v.as_f64() == Some(0.0) => {
            Value::Text(crate::dates::zero_date(if let Kind::DateTime { fsp } = to { Some(*fsp) } else { None }))
        }
        (v @ (Value::Int(101..=99_999) | Value::UInt(101..=99_999)), _) if day => Value::Text(format!("{:0>6}", v.to_text().unwrap_or_default())),
        // (1e-20 is no 1 followed by something.)
        (Value::Float(f), _) if matches!(to, Kind::Time { .. }) && double_text(f).contains('e') => parse_number(&format!("{:.7}", f)).unwrap_or(Value::Float(f)),
        // Dates and times.
        (Value::Text(t), Kind::Date | Kind::DateTime { .. } | Kind::Time { .. }) => match (&from.kind, to) {
            (Kind::Time { .. }, Kind::Date | Kind::DateTime { .. }) => {
                let fsp = if let Kind::DateTime { fsp } = to { Some(*fsp) } else { None };
                crate::dates::time_on(today, &t, fsp).map_or(Value::Text(t), Value::Text)
            }
            (Kind::Date, Kind::Time { .. }) => Value::Int(0),
            (Kind::Date, Kind::Year) => t.get(..4).and_then(parse_number).unwrap_or(Value::Int(0)),
            // (Whole seconds first: 23:59:59.9 is the next day's 000000.)
            (Kind::Time { .. }, Kind::Int { .. } | Kind::Bit { .. } | Kind::Year) => digits(&crate::dates::store_time(&Value::Text(t), 0)?),
            (Kind::DateTime { .. }, Kind::Int { .. } | Kind::Bit { .. } | Kind::Year) => digits(&crate::dates::store_date(&t, Some(0)).unwrap_or(t)),
            (_, k) if is_number(k) => digits(&t),
            _ => Value::Text(t),
        },
        // ENUM and SET by their number.
        (Value::Text(t), Kind::Text { members: Some(m), .. }) if is_number(to) => {
            Value::UInt(if t.is_empty() && !m.set { m.iter().position(|x| x.is_empty()).map_or(0, |i| i as u64 + 1) } else { m.number(&t) })
        }
        // Texts and bytes.
        (Value::Text(t), Kind::Text { cs, members: None, .. }) if matches!(to, Kind::Bytes { .. } | Kind::Bit { .. }) => match cs.encode(&t) {
            Some(b) if matches!(to, Kind::Bytes { .. }) || !altered && b.len() <= 8 => Value::Bytes(b),
            _ => Value::Text(t),
        },
        (Value::Bytes(b), Kind::Bytes { .. }) => match to {
            Kind::Text { members: None, .. } => bytes(b, to),
            Kind::Bit { .. } if !altered => Value::Bytes(b),
            k if is_number(k) => Value::Text(read_as_number(String::from_utf8_lossy(&b).into_owned(), to)),
            _ => Value::Bytes(b),
        },
        (Value::Text(t), Kind::Text { members: None, .. }) => Value::Text(read_as_number(t, to)),
        // Documents: what is in them. (An ALTER takes only numbers out of them, and
        // a text in one is no date and time.)
        (Value::Text(t) | Value::Json(t), Kind::Json) if altered && is_number(to) && !matches!(to, Kind::Dec { .. }) && (t.starts_with('"') || t == "true" || t == "false") => {
            return Err(format!("Incorrect {} value: '{}'", match to {
                Kind::Float { single: true, .. } => "FLOAT",
                Kind::Float { .. } => "DOUBLE",
                _ => "integer",
            }, t))
        }
        (Value::Text(t) | Value::Json(t), Kind::Json) if t.starts_with('"') && (altered && day || matches!(to, Kind::DateTime { .. } | Kind::Time { .. })) => match (way, to) {
            (Way::Loose, Kind::DateTime { fsp }) => Value::Text(crate::dates::zero_date(Some(*fsp))),
            (Way::Loose, _) => Value::Int(0),
            (_, Kind::Time { .. }) if !altered => return Err("Invalid JSON value for CAST to TIME".into()),
            _ => return Err(format!("Incorrect {} value: '{}'", match to {
                Kind::Date => "date",
                Kind::Time { .. } => "time",
                _ => "datetime",
            }, if altered { t } else { crate::jsonfn::unquoted(&t).to_string() })),
        },
        (Value::Text(t) | Value::Json(t), Kind::Json) if !altered && matches!(to, Kind::Bit { .. }) => Value::Bytes(t.into_bytes()),
        (Value::Text(t) | Value::Json(t), Kind::Json) if way == Way::Loose && members && t.starts_with('"') => Value::Text(String::new()),
        (Value::Text(t) | Value::Json(t), Kind::Json) if is_number(to) => match t.as_str() {
            "true" => Value::Int(1),
            "false" => Value::Int(0),
            x if x.starts_with('"') => Value::Text(read_as_number(crate::jsonfn::unquoted(x), to)),
            _ => Value::Json(t),
        },
        (Value::Text(t) | Value::Json(t), Kind::Json) => match to {
            Kind::Time { .. } if !t.starts_with('"') => return Err("Invalid JSON value for CAST to TIME".into()),
            _ => Value::Json(t),
        },
        (v, _) => v,
    })
}

/// Bytes read as a text of the column's set.
fn bytes(b: Vec<u8>, to: &Kind) -> Value {
    match to {
        Kind::Text { cs: Charset::Latin1, .. } => Value::Text(b.iter().map(|b| latin1_char(*b)).collect()),
        _ => Value::Bytes(b),
    }
}

/// A text for a number column. One that looks like a date is a text all the same
/// where it comes from a text column: 2024-02-29 begins with 2024. (Elsewhere it is
/// not known to be one: adjust::nearest.)
fn read_as_number(t: String, to: &Kind) -> String {
    if is_number(to) && !matches!(to, Kind::Year | Kind::Bit { .. }) && crate::adjust::a_moment(&t) {
        let (n, _) = crate::adjust::leading_number(&t);
        return n.map(|n| format!("{} {}", n, &t)).unwrap_or(t);
    }
    t
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    fn two() -> Db {
        let d = Db::new();
        for q in [
            r#"CREATE TABLE s (id INT PRIMARY KEY, t TIME(3), d DATE, dt DATETIME(3), dt6 DATETIME(6), b VARBINARY(30), j JSON, f FLOAT, db DOUBLE, e ENUM('b','a','12'), st SET('b','a','12'), y YEAR, bt BIT(10), z INT(5) ZEROFILL, f73 FLOAT(7,3), n INT)"#,
            r#"INSERT INTO s VALUES (1,'23:59:59.999','2024-02-29','2024-02-29 23:59:59.999','2024-02-29 23:59:59.999999','12','"12"',0.1,1.9,'a','a,12',2024,b'0011000100',7,1.5,-1)"#,
            r#"CREATE TABLE o (id INT PRIMARY KEY, i BIGINT, de DECIMAL(20,2), f DOUBLE, y YEAR, b64 BIT(64), d DATE, dt DATETIME, t TIME, c CHAR(10), vc VARCHAR(30), tx TEXT, bl BLOB, f73 FLOAT(7,3), e ENUM('b','a','12'), vb VARBINARY(30))"#,
            r#"INSERT INTO o (id) VALUES (1)"#,
        ] {
            d.ok(q);
        }
        d
    }

    fn show(c: &str) -> String {
        if matches!(c, "b64" | "bl" | "vb") { format!("HEX({c})") } else { format!("CONCAT({c})") }
    }

    /// (to, from, what MySQL 9.7.4 stores), by UPDATE and by INSERT ... SELECT.
    #[test]
    fn a_column_of_one_type_goes_into_one_of_another() {
        let d = two();
        let mut wrong = Vec::new();
        for (to, from, want) in [
            ("i", "t", "240000"),
            ("de", "t", "235960.00"),
            ("f", "t", "235959.999"),
            ("i", "dt", "20240301000000"),
            ("de", "dt", "20240229235960.00"),
            ("i", "d", "20240229"),
            ("y", "d", "2024"),
            ("t", "d", "00:00:00"),
            ("t", "dt6", "24:00:00"),
            ("i", "b", "12"),
            ("de", "b", "12.00"),
            ("f", "b", "12"),
            ("i", "j", "12"),
            ("de", "j", "12.00"),
            ("y", "j", "2012"),
            ("i", "e", "2"),
            ("i", "st", "6"),
            ("f", "e", "2"),
            ("i", "bt", "196"),
            ("vc", "bt", "196"),
            ("vc", "b", "12"),
            ("c", "f", "0.1"),
            ("vc", "f", "0.10000000149011612"),
            ("tx", "f", "0.1"),
            ("vb", "f", "302E3130303030303030313439303131363132"),
            ("c", "f73", "1.5"),
            ("tx", "f73", "1.500"),
            ("bl", "f73", "312E353030"),
            ("vc", "z", "7"),
            ("tx", "z", "00007"),
            ("tx", "y", "2024"),
            ("b64", "n", "FFFFFFFFFFFFFFFF"),
            ("f73", "db", "1.900"),
            ("e", "db", "b"),
            ("f73", "f", "0.100"),
            ("dt", "d", "2024-02-29 00:00:00"),
            ("d", "dt", "2024-03-01"),
            ("i", "y", "2024"),
            ("vc", "y", "2024"),
        ] {
            for sql in [
                format!("UPDATE o, s SET o.{to} = s.{from}"),
                format!("INSERT INTO o (id, {to}) SELECT 1, {from} FROM s ON DUPLICATE KEY UPDATE {to} = s.{from}"),
                format!("REPLACE INTO o (id, {to}) SELECT id, {from} FROM s"),
            ] {
                d.ok("DELETE FROM o");
                d.ok("INSERT INTO o (id) VALUES (1)");
                let got = d.run(&sql).map(|_| d.q(&format!("SELECT {} FROM o", show(to))));
                if got.as_deref() != Ok(want) {
                    wrong.push(format!("{sql}: {got:?}, MySQL {want}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_column_is_altered_into_one_of_another_type() {
        let mut wrong = Vec::new();
        for (c, ty, want) in [
            ("t", "BIGINT", "240000"),
            ("t", "DECIMAL(20,2)", "235960.00"),
            ("t", "DOUBLE", "235959.999"),
            ("dt", "BIGINT", "20240301000000"),
            ("dt", "DECIMAL(20,2)", "20240229235960.00"),
            ("d", "BIGINT", "20240229"),
            ("d", "TIME", "00:00:00"),
            ("dt6", "TIME", "24:00:00"),
            ("b", "BIGINT", "12"),
            ("b", "DECIMAL(20,2)", "12.00"),
            ("b", "DOUBLE", "12"),
            ("j", "DECIMAL(20,2)", "12.00"),
            ("e", "BIGINT", "2"),
            ("st", "BIGINT", "6"),
            ("e", "DOUBLE", "2"),
            ("bt", "BIGINT", "196"),
            ("bt", "VARCHAR(30)", "196"),
            ("b", "VARCHAR(30)", "12"),
            ("f", "CHAR(10)", "0.1"),
            ("f", "VARCHAR(30)", "0.1"),
            ("f", "TEXT", "0.1"),
            ("f", "VARBINARY(30)", "302E31"),
            ("f73", "CHAR(10)", "1.500"),
            ("f73", "TEXT", "1.500"),
            ("f73", "BLOB", "312E353030"),
            ("z", "VARCHAR(30)", "00007"),
            ("z", "TEXT", "00007"),
            ("y", "TEXT", "2024"),
            ("n", "BIT(64)", "FFFFFFFFFFFFFFFF"),
            ("db", "FLOAT(7,3)", "1.900"),
            ("f", "FLOAT(7,3)", "0.100"),
            ("d", "DATETIME", "2024-02-29 00:00:00"),
            ("dt", "DATE", "2024-03-01"),
            ("y", "BIGINT", "2024"),
            ("y", "VARCHAR(30)", "2024"),
        ] {
            let d = two();
            let sql = format!("ALTER TABLE s MODIFY {c} {ty}");
            let show = if ty == "BLOB" || ty.starts_with("BIT") || ty.starts_with("VARB") { format!("HEX({c})") } else { format!("CONCAT({c})") };
            let got = d.run(&sql).map(|_| d.q(&format!("SELECT {show} FROM s")));
            if got.as_deref() != Ok(want) {
                wrong.push(format!("{sql}: {got:?}, MySQL {want}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// MySQL 9.7.4.
    #[test]
    fn what_a_column_cannot_be_is_refused_and_not_guessed() {
        let d = two();
        d.ok("UPDATE s SET bt = b'110001'");
        for sql in ["UPDATE o, s SET o.bl = s.bt", "REPLACE INTO o (id, bl) SELECT id, bt FROM s"] {
            d.ok(sql);
            assert_eq!(d.q("SELECT HEX(bl) FROM o"), "0031", "{sql}");
        }
        d.ok("CREATE TABLE w (id INT PRIMARY KEY, u INT UNSIGNED)");
        d.ok("INSERT INTO w VALUES (1, 12)");
        d.ok("ALTER TABLE w MODIFY u SET('b','a','12','x')");
        assert_eq!(d.q("SELECT u FROM w"), "12");
        assert_eq!(d.err("ALTER TABLE s MODIFY j INT"), "Incorrect integer value: '\"12\"' for column 'j' at row 1");
        d.ok("UPDATE s SET j = '\"2024-02-29\"'");
        assert_eq!(d.err("UPDATE o, s SET o.dt = s.j"), "Incorrect datetime value: '2024-02-29' for column 'dt' at row 1");
        let lax = crate::exec::Session { lax: true, modes: crate::session::mode_bits(""), sql_mode: Some(String::new()), ..d.s.clone() };
        d.run_as("UPDATE o, s SET o.dt = s.j, o.e = s.j", &lax).unwrap();
        assert_eq!(d.q("SELECT CONCAT(dt), e FROM o"), "0000-00-00 00:00:00|");
    }

    /// MySQL 9.7.4.
    #[test]
    fn a_float_and_a_zerofill_are_texts_as_they_are_shown() {
        let d = two();
        assert_eq!(d.q("SELECT CONCAT(f), CAST(f AS CHAR), CONCAT(f73), CONCAT(z, ''), LEFT(z, 2), LENGTH(z), z + 0, LPAD(z, 7, 'x'), GROUP_CONCAT(z) FROM s GROUP BY id"), "0.1|0.1|1.500|00007|00|5|7|xx00007|00007");
        d.ok("CREATE TABLE g (id INT PRIMARY KEY, f FLOAT, z INT(5) ZEROFILL, t VARCHAR(30) AS (CONCAT(f)) STORED, u VARCHAR(30) AS (CAST(z AS CHAR)), KEY k ((CAST(CONCAT(f) AS CHAR(20)))), CHECK (CONCAT(f) <> '0.7'))");
        d.ok("INSERT INTO g (id, f, z) VALUES (1, 0.1, 7)");
        assert_eq!(d.q("SELECT t, u FROM g WHERE CAST(CONCAT(f) AS CHAR(20)) = '0.1'"), "0.1|00007");
        d.err("INSERT INTO g (id, f) VALUES (2, 0.7)");
        d.ok("CREATE TABLE q (id INT PRIMARY KEY, a FLOAT(7,3), b DOUBLE(10,3) DEFAULT 1.23456, w FLOAT(7,3) DEFAULT 2.5)");
        d.ok("INSERT INTO q (id, a) VALUES (1, 9999.9994), (2, -0.0006), (3, 1.0005)");
        assert_eq!(d.q("SELECT CONCAT(a), CONCAT(b), CONCAT(w) FROM q ORDER BY id"), "9999.999|1.235|2.500, -0.001|1.235|2.500, 1.000|1.235|2.500");
        assert_eq!(d.err("INSERT INTO q (id, a) VALUES (4, 9999.9996)"), "Out of range value for column 'a' at row 1");
    }
}
