//! The values bound beside a date or time column in the condition of a strict
//! UPDATE or DELETE. What is no date or time ends the statement on the node
//! that received it, before anything is sent on, whatever the comparison and
//! also if no row would be reached: nothing about it stands in the SQL, so no
//! other place (an ON, an older Peacekeeper) can take it for something else.
//!
//! This is stricter than MySQL on purpose. It takes February 31 as a day after
//! the 29th, and a text that goes on after its date beside one value. Whatever
//! is not placed here is compared as without this.

use super::*;
use params::Sent;
use std::cell::RefCell;

/// One parameter that only a date or time column is compared with.
#[derive(Clone, Debug)]
pub struct Bound {
    at: usize,
    kind: Kind,
    column: String,
    /// In a range, a list of several or the ON of an outer join, where MySQL
    /// can refuse a text that ends in Z or UTC.
    whole: bool,
}

/// The parameters of `st` to be checked. `of`: its tables.
pub(super) fn places(filter: &Option<Expr>, joins: &[Join], of: &Sources) -> Vec<Bound> {
    let out = RefCell::new(Vec::new());
    let look = |c: &Expr, others: &[&Expr], on: bool| {
        if !matches!(c, Expr::Col(..)) || !others.iter().all(|x| matches!(x, Expr::Lit(_))) { return; }
        let Some((s, i)) = cell_of(c, of) else { return };
        let c = &of[s].def.columns[i];
        if !matches!(c.kind, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. }) { return; }
        out.borrow_mut().extend(others.iter().filter_map(|x| match x {
            Expr::Lit(Lit::Param(at)) => Some(Bound { at: *at, kind: c.kind.clone(), column: c.name.clone(), whole: on || others.len() > 1 }),
            _ => None,
        }));
    };
    // (An ON with an outer join around it, or of one.)
    let outer = |i: usize| joins[i].kind == JoinKind::Left || joins[..=i].iter().enumerate().any(|(k, j)| j.groups.iter().any(|g| g.left && k + g.len > i));
    for (e, on) in filter.iter().map(|e| (e, false)).chain(joins.iter().enumerate().flat_map(|(i, j)| j.ons().map(move |e| (i, e))).map(|(i, e)| (e, outer(i)))) {
        map_all(e, &|node| {
            match node {
                Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>") => {
                    look(a, &[b], on);
                    look(b, &[a], on);
                }
                Expr::In { e, list, .. } => look(e, &list.iter().collect::<Vec<_>>(), on),
                Expr::Between { e, lo, hi, .. } => look(e, &[lo, hi], on),
                _ => {}
            }
            None
        });
    }
    out.into_inner()
}

/// The message (1292) if one of the values is refused in this sql_mode.
pub fn refused(places: &[Bound], sent: &[Sent], lits: &[String], mode: &str) -> Option<String> {
    if !mode.contains("STRICT_") && !mode.contains("TRADITIONAL") { return None; }
    // (A DATE may have a month or day of zero then.)
    let partial = !mode.contains("NO_ZERO_IN_DATE") && !mode.contains("TRADITIONAL");
    places.iter().find_map(|p| {
        let (how, v) = (*sent.get(p.at)?, params::bare(*sent.get(p.at)?, lits.get(p.at)?));
        if takes(p, how, &v, partial) { return None; }
        let what = match p.kind { Kind::Date => "date", Kind::Time { .. } => "time", _ => "datetime" };
        Some(format!("Incorrect {what} value: '{}' for column '{}' at row 1", crate::warn::shown(&v), p.column))
    })
}

fn takes(p: &Bound, how: Sent, v: &str, partial: bool) -> bool {
    let day = |v: &str| crate::dates::written_moment(v).is_some_and(|w| w.real || w.zero || w.partial && partial && !w.clock);
    match (how, &p.kind) {
        (Sent::Text, Kind::Time { fsp }) => !v.trim().is_empty() && crate::dates::store_time(&Value::Text(v.into()), *fsp).is_ok(),
        (Sent::Text, _) => day(v) || !p.whole && utc(v),
        (Sent::Int | Sent::Dec | Sent::Double, kind) => {
            let Ok(n) = v.parse::<f64>() else { return true };
            if let Kind::Time { fsp } = kind {
                return crate::value::parse_number(v).is_none_or(|n| crate::dates::store_time(&n, *fsp).is_ok());
            }
            // (A fraction of a second: as without this.)
            if n == 0.0 || n > 99_999_999.0 && n.fract() != 0.0 { return true; }
            n > 0.0 && n.fract() == 0.0 && n < 1e14
                && crate::dates::list_date(&format!("{n}"), &Kind::DateTime { fsp: 6 }, true).is_some_and(|t| day(&t))
        }
        // NULL, what the driver sent as a date or time itself, bytes.
        _ => true,
    }
}

/// A real day and a time in UTC: 2024-05-06T09:30:00Z, as JavaScript writes
/// it, with a space too, and `2024-05-06 09:30:00 UTC`. (MySQL refuses
/// `09:30 UTC`, without its seconds.)
fn utc(v: &str) -> bool {
    let head = v.strip_suffix(['Z', 'z']).or_else(|| v.strip_suffix(" UTC").filter(|h| h.matches(':').count() == 2));
    head.and_then(|h| h.split_once(['T', 't', ' '])).is_some_and(|(d, t)| {
        t.starts_with(|c: char| c.is_ascii_digit()) && t.bytes().all(|c| c.is_ascii_digit() || matches!(c, b':' | b'.'))
            && crate::dates::written_moment(&format!("{d} {t}")).is_some_and(|w| w.real)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    #[test]
    fn what_is_no_date_or_time_is_refused_before_it_is_sent_on() {
        let db = Db::new();
        db.ok("CREATE TABLE a (id INT PRIMARY KEY, d DATE, dt DATETIME, tm TIME, y YEAR, s VARCHAR(20))");
        db.ok("CREATE TABLE b (id INT PRIMARY KEY, dt DATETIME, tm TIME)");
        let cat = Catalog::load(&db).unwrap();
        let ask = |sql: &str, vals: &[(Sent, &str)], mode: &str| {
            let (text, at) = params::tests::marked_text(sql);
            let st = crate::parser::parse_marked(&text, "", &at).unwrap().0.pop().unwrap().stmt;
            let places = params::infer(&st, at.len(), &cat, &db.s, &params::Temps::new()).unwrap().1;
            let (sent, lits): (Vec<Sent>, Vec<String>) = vals.iter().map(|(s, l)| (*s, l.to_string())).unzip();
            refused(&places, &sent, &lits, mode)
        };
        let strict = crate::session::DEFAULT_SQL_MODE;
        let t = Sent::Text;
        let join = "DELETE x FROM a x JOIN b z ON x.id = z.id AND";
        for (cond, vals) in [
            ("d = ?", vec![(t, "'abc'")]), ("? > d", vec![(t, "''")]), ("d <= ?", vec![(t, "'2024-02-31'")]), ("d <=> ?", vec![(t, "'2024-05-06x'")]),
            ("dt BETWEEN ? AND ?", vec![(t, "'2024-05-06T00:00:00.000Z'"), (t, "'2024-05-07'")]), ("NOT (dt IN (?, ?))", vec![(t, "'2024-05-06'"), (t, "'2024-05-07T00:00:00Z'")]),
            ("id = 9 AND tm < ?", vec![(t, "'noon'")]), ("tm = ?", vec![(t, "''")]), ("d < ?", vec![(Sent::Double, "5.5")]), ("d < ?", vec![(Sent::Int, "20240231")]), ("d > ?", vec![(Sent::Int, "1")]),
            ("d BETWEEN '2024-01-01' AND ?", vec![(t, "'x'")]), ("d = ?", vec![(t, "'2024-05-00'")]),
        ] {
            for sql in [format!("DELETE FROM a WHERE {cond}"), format!("UPDATE a SET s = 1 WHERE {cond}")] {
                assert!(ask(&sql, &vals, strict).is_some_and(|e| e.starts_with("Incorrect ") && e.ends_with(" at row 1")), "{sql} {vals:?}");
                assert_eq!(ask(&sql, &vals, "NO_ENGINE_SUBSTITUTION"), None, "{sql}");
                assert_eq!(ask(&sql.replace("DELETE", "DELETE IGNORE").replace("UPDATE", "UPDATE IGNORE"), &vals, strict), None, "{sql}");
            }
        }
        // UTC: beside one value, not in a range, a list of several or an outer join.
        for v in ["2024-05-06T09:30:00Z", "2024-05-06 09:30:00Z", "2024-05-06 09:30:00.000Z", "2024-05-06t09:30:00.250z", "2024-05-06T09:30Z", "2024-05-06 09:30:00 UTC", "2024-05-06T09:30:00.123456 UTC"] {
            let v = format!("'{v}'");
            let one = [(t, v.as_str())];
            for sql in ["DELETE FROM a WHERE dt = ?", "DELETE FROM a WHERE ? > d", "DELETE FROM a WHERE d IN (?)", &format!("{join} z.dt >= ?"), &format!("{join} z.dt >= ? LEFT JOIN b w ON w.id = z.id")] {
                assert_eq!(ask(sql, &one, strict), None, "{sql} {v}");
            }
            for sql in ["DELETE x FROM a x LEFT JOIN b z ON x.id = z.id AND z.dt >= ?", "DELETE x FROM b z RIGHT JOIN a x ON x.id = z.id AND z.dt >= ?", "DELETE x FROM a x LEFT JOIN (b z JOIN b w ON w.id = z.id AND z.dt >= ?) ON x.id = z.id"] {
                assert!(ask(sql, &one, strict).is_some(), "{sql} {v}");
            }
            for cond in ["dt IN (?, ?)", "dt BETWEEN ? AND ?"] {
                assert!(ask(&format!("{join} z.{cond}"), &[(t, "'2024-05-06'"), one[0]], strict).is_some(), "{cond} {v}");
            }
        }
        for v in ["2024-05-06 09:30 UTC", "2024-05-06Z", "2024-05-06 UTC", "2024-05-06  09:30:00Z", "2024-05-06 09:30:00 Z", "2024-05-06 09:30:00+01:00Z", "2024-02-31T09:30:00Z", "2024-05-06 25:00:00Z", "abcZ", "Z", " UTC", "2024-05-06TZ", "2024-05-06 09:30:00ZZ"] {
            assert!(ask("DELETE FROM a WHERE dt = ?", &[(t, &format!("'{v}'"))], strict).is_some(), "{v}");
        }
        assert_eq!(ask(&format!("{join} z.dt = ?"), &[(t, "'2024-05-06 09:30'")], strict), None);
        for on in ["z.tm < ?", "z.dt = ?"] {
            assert!(ask(&format!("{join} {on}"), &[(t, "'noon'")], strict).is_some(), "{on}");
            assert!(ask(&format!("UPDATE a x LEFT JOIN b z ON x.id = z.id AND {on} SET x.s = 1 WHERE z.id IS NULL"), &[(t, "'noon'")], strict).is_some(), "{on}");
        }
        // Taken: dates and times as they are written, zero, NULL. And what is not looked at.
        for (cond, vals) in [
            ("d = ?", vec![(t, "'2024-5-6'")]), ("d >= ?", vec![(t, "'2024-05-06 09:30'")]), ("dt < ?", vec![(t, "'2024-05-06T09:30:00.000Z'")]), ("dt IN (?)", vec![(t, "'2024-05-06T09:30:00Z'")]),
            ("d IN (?, ?)", vec![(t, "'20240506'"), (t, "'0000-00-00'")]), ("d = ?", vec![(Sent::Double, "20240506")]), ("dt = ?", vec![(Sent::Double, "20240506093000")]), ("d > ?", vec![(Sent::Int, "0")]),
            ("tm = ?", vec![(t, "'9:30'")]), ("tm = ?", vec![(t, "'-01:00:00.5'")]), ("tm < ?", vec![(Sent::Int, "93000")]), ("d = ?", vec![(Sent::Null, "NULL")]), ("dt = ?", vec![(Sent::DateTime, "'2024-05-06 09:30:00'")]),
            ("y = ?", vec![(t, "'x'")]), ("s = ?", vec![(t, "'x'")]), ("d IN (?, dt)", vec![(t, "'x'")]),
        ] {
            assert_eq!(ask(&format!("DELETE FROM a WHERE {cond}"), &vals, strict), None, "{cond} {vals:?}");
        }
        assert_eq!(ask("UPDATE a SET d = ? WHERE id = ?", &[(t, "'x'"), (t, "'x'")], strict), None);
        assert_eq!(ask("SELECT id FROM a WHERE d = ?", &[(t, "'x'")], strict), None);
        assert_eq!(ask("DELETE FROM a WHERE d = ?", &[(t, "'2024-05-00'")], "STRICT_TRANS_TABLES"), None);
    }
}
