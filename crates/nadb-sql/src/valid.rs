//! The constants in the condition of a strict UPDATE or DELETE, checked in
//! one place before anything rewrites the condition.
//!
//! MySQL reads a constant beside a date or time column by storing it into
//! that column. If the column cannot take it, a strict write is refused with
//! 1292 and no row is touched. When that happens depends on the form
//! (measured on 9.7.4, compat/refusals.js):
//!
//! - before any row is read, also for an empty table and behind `1 = 0 AND`:
//!   a comparison, a list of texts, a range of a TIME, a range with a number
//!   in it, a range whose two ends are the same (that is `=`);
//! - when a row with a value in the column reaches it: any other range;
//! - when a row reaches the member and none before it was equal: a list of
//!   texts and numbers. There a NULL in the column reaches it too.
//!
//! Lists with columns in them and computed values stay with dates_in.

use super::*;
use crate::dates::written_moment;
use std::cell::RefCell;

/// Where the constant stands. `Beside`: in a range with a number, which reads
/// texts by other rules. `Days`: in a list a DATE column compares as days.
#[derive(Clone, Copy, PartialEq)]
enum Form { Pair, Beside, List, Days }

struct Field { name: String, kind: Kind, stamp: bool }

fn field(e: &Expr, sources: &Sources) -> Option<Field> {
    if !matches!(e, Expr::Col(..)) { return None; }
    let (s, c) = cell_of(e, sources)?;
    let c = &sources[s].def.columns[c];
    matches!(c.kind, Kind::Date | Kind::DateTime { .. } | Kind::Time { .. })
        .then(|| Field { name: c.name.clone(), kind: c.kind.clone(), stamp: c.stamp })
}

fn is_text(e: &Expr) -> bool { matches!(e, Expr::Lit(Lit::Str(_))) }
fn is_number(e: &Expr) -> bool { matches!(e, Expr::Lit(Lit::Num(_))) && !crate::binfn::is_hex(e) }

/// Can the column take this constant? (true for what is no constant.)
fn takes(f: &Field, x: &Expr, form: Form) -> bool {
    let partial = crate::rare::zeros() & crate::session::ZERO_IN_DATE != 0;
    match (&f.kind, x) {
        (Kind::Time { fsp }, Expr::Lit(l @ (Lit::Str(_) | Lit::Num(_)))) if !crate::binfn::is_hex(x) => {
            if *l == Lit::Str(String::new()) { return form == Form::Pair; }
            crate::dates::store_time(&crate::eval::lit_value(l), *fsp).is_ok()
        }
        (_, Expr::Lit(Lit::Str(t))) => {
            let Some(w) = written_moment(t) else { return false };
            match form {
                Form::Beside if w.zero => true,
                Form::Beside if w.partial => partial && !f.stamp,
                Form::Beside => !f.stamp || w.stamp,
                Form::Days if w.clock => false,
                Form::Days if w.partial => true,
                _ if w.zero => crate::rare::zero_dates(),
                _ if w.partial => partial,
                _ => w.real,
            }
        }
        (_, Expr::Lit(Lit::Num(n))) if is_number(x) => {
            if n.trim_matches(['0', '.']).is_empty() { return true; }
            // (Of a DATE too: its time is dropped, its day must be one.)
            let Some(t) = crate::dates::list_date(n, &Kind::DateTime { fsp: 6 }, true) else { return false };
            if f.stamp { crate::dates::in_stamp(&t) } else { partial || !t.contains("-00") }
        }
        _ => true,
    }
}

fn incorrect(f: &Field, x: &Expr) -> String {
    let t = match x { Expr::Lit(Lit::Str(t) | Lit::Num(t)) => crate::warn::shown(t), _ => String::new() };
    let what = match f.kind { Kind::Date => "date", Kind::Time { .. } => "time", _ => "datetime" };
    format!("Incorrect {what} value: '{t}'")
}

fn refusal(f: &Field, x: &Expr, form: Form) -> String {
    let e = incorrect(f, x);
    match form {
        // (A list of days or clocks is made ready as a whole, not by the column.)
        Form::Days => e.replacen("Incorrect", "Truncated incorrect", 1),
        Form::List if matches!(f.kind, Kind::Time { .. }) => e.replacen("Incorrect", "Truncated incorrect", 1),
        _ => format!("{e} for column '{}' at row 1", f.name),
    }
}

/// The write ends here if a row comes this far.
fn reached(why: String, column: &Expr) -> Expr {
    Expr::Func(crate::eval::REFUSED.into(), vec![Expr::Lit(Lit::Str(why)), column.clone()])
}

/// A list of texts and numbers is compared one after the other: up to the
/// first text that is no date a row can still be found equal.
fn member_by_member(f: &Field, c: &Expr, list: &[Expr], not: bool) -> Option<Expr> {
    if matches!(f.kind, Kind::Time { .. }) || !list.iter().all(|x| is_text(x) || is_number(x) || matches!(x, Expr::Lit(Lit::Null))) {
        return None;
    }
    let i = list.iter().position(|x| is_text(x) && !takes(f, x, Form::List))?;
    let stop = reached(refusal(f, &list[i], Form::List), c);
    if i == 0 { return Some(stop); }
    let mut before = list[..i].to_vec();
    // Numbers alone would be read by another rule. (A text no row of these
    // columns equals; one with six digits could.)
    if !before.iter().any(is_text) {
        if matches!(f.kind, Kind::DateTime { fsp: 6 }) { return None; }
        before.push(Expr::Lit(Lit::Str("9999-12-31 23:59:59.999999".into())));
    }
    let found = Expr::In { e: Box::new(c.clone()), list: before, not: false };
    Some(Expr::Func("if".into(), vec![found, Expr::Lit(Lit::Bool(!not)), stop]))
}

/// TRUE and FALSE beside such a column are the numbers 1 and 0.
fn truths_as_numbers(e: &Expr, sources: &Sources) -> Expr {
    let beside = |x: &Expr| field(x, sources).is_some();
    let number = |x: &Expr| match x { Expr::Lit(Lit::Bool(b)) => Expr::Lit(Lit::Num(u8::from(*b).to_string())), x => x.clone() };
    map_all(e, &|node| Some(match node {
        Expr::Binary(o, a, b) if beside(a) || beside(b) => Expr::Binary(o.clone(), Box::new(number(a)), Box::new(number(b))),
        Expr::In { e: c, list, not } if beside(c) => Expr::In { e: c.clone(), list: list.iter().map(number).collect(), not: *not },
        Expr::Between { e: c, lo, hi, not } if beside(c) => Expr::Between { e: c.clone(), lo: Box::new(number(lo)), hi: Box::new(number(hi)), not: *not },
        _ => return None,
    }))
}

/// A text written beside an integer or DECIMAL column that is no number, an
/// empty one too: refused before any row is read. (MySQL takes '' for 0
/// beside an integer and in lists and ranges. Here it is not guessed.)
pub(super) fn numbers(e: &Expr, sources: &Sources) -> Result<(), String> {
    if !STRICT_WRITE.get() { return Ok(()); }
    let refused: RefCell<Option<String>> = RefCell::new(None);
    let look = |c: &Expr, others: &[&Expr]| {
        let whole = matches!(c, Expr::Col(..)) && cell_of(c, sources).is_some_and(|(s, c)| matches!(sources[s].def.columns[c].kind, Kind::Int { .. } | Kind::Dec { .. }));
        if !whole || !others.iter().all(|x| matches!(x, Expr::Lit(_))) { return; }
        let bad = |x: &&Expr| match x { Expr::Lit(l @ Lit::Str(t)) => if t.is_empty() { Some(String::new()) } else { crate::warn::not_a_number(&crate::eval::lit_value(l), false) }, _ => None };
        if let Some(t) = others.iter().find_map(bad) { refused.borrow_mut().get_or_insert(format!("Truncated incorrect DOUBLE value: '{t}'")); }
    };
    map_all(e, &|node| {
        match node {
            Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>") => {
                look(a, &[b]);
                look(b, &[a]);
            }
            Expr::In { e, list, .. } => look(e, &list.iter().collect::<Vec<_>>()),
            Expr::Between { e, lo, hi, .. } => look(e, &[lo, hi]),
            _ => {}
        }
        None
    });
    refused.into_inner().map_or(Ok(()), Err)
}

pub(super) fn condition(e: Expr, sources: &Sources) -> Result<Expr, String> {
    if !STRICT_WRITE.get() { return Ok(e); }
    numbers(&e, sources)?;
    let e = truths_as_numbers(&e, sources);
    let refused: RefCell<Option<String>> = RefCell::new(None);
    let refuse = |why: String| { refused.borrow_mut().get_or_insert(why); };
    let made = map_all(&e, &|node| {
        match node {
            Expr::Binary(o, a, b) if matches!(o.as_str(), "=" | "<>" | "<" | "<=" | ">" | ">=" | "<=>") => {
                for (c, x) in [(a, b), (b, a)] {
                    let Some(f) = field(c, sources) else { continue };
                    if !takes(&f, x, Form::Pair) { refuse(refusal(&f, x, Form::Pair)); }
                }
                None
            }
            Expr::In { e: c, list, not } => {
                let f = field(c, sources)?;
                if let [x] = &list[..] {
                    if !takes(&f, x, Form::Pair) { refuse(refusal(&f, x, Form::Pair)); }
                    return None;
                }
                let null = |x: &Expr| matches!(x, Expr::Lit(Lit::Null));
                let made = |x: &Expr| (is_steady(x) && matches!(x, Expr::Func(..) | Expr::Cast { .. })).then(|| date_kind(x, sources)).flatten();
                if list.iter().all(|x| is_text(x) || null(x) || made(x).is_some()) {
                    let days = f.kind == Kind::Date && list.iter().all(|x| made(x).is_none_or(|k| k == Kind::Date));
                    let form = if days { Form::Days } else { Form::List };
                    if let Some(x) = list.iter().find(|x| is_text(x) && !takes(&f, x, form)) { refuse(refusal(&f, x, form)); }
                    return None;
                }
                member_by_member(&f, c, list, *not)
            }
            Expr::Between { e: c, lo, hi, .. } => {
                let f = field(c, sources)?;
                // (A clock between days is compared as a moment of today.)
                let day = |x: &Expr| date_kind(x, sources).is_some_and(|k| !matches!(k, Kind::Time { .. }));
                if matches!(f.kind, Kind::Time { .. }) && (day(lo) || day(hi)) { return None; }
                let ahead = matches!(f.kind, Kind::Time { .. }) || is_number(lo) || is_number(hi) || lo == hi;
                let form = if lo == hi { Form::Pair } else if is_number(lo) || is_number(hi) { Form::Beside } else { Form::List };
                let x = [lo, hi].into_iter().find(|x| !takes(&f, x, form))?;
                let empty = matches!(f.kind, Kind::Time { .. }) && matches!(&**x, Expr::Lit(Lit::Str(t)) if t.is_empty());
                // (An empty clock is a number to a range of constants.)
                if empty && ![lo, hi].into_iter().all(|x| is_text(x) || is_number(x)) { return None; }
                let why = if empty { "Truncated incorrect INTEGER value: ''".to_string() } else { refusal(&f, x, Form::Pair) };
                if ahead { refuse(why); return None; }
                let missing = Expr::Is { e: c.clone(), what: Lit::Null, not: false };
                Some(Expr::Func("if".into(), vec![missing, Expr::Lit(Lit::Null), reached(why, c)]))
            }
            _ => None,
        }
    });
    match refused.into_inner() {
        Some(why) => Err(why),
        None => Ok(made),
    }
}

#[cfg(test)]
mod tests {
    use crate::testkit::Db;

    /// Each answer as MySQL 9.7.4 gave it (compat/refusals.js asks it again).
    #[test]
    fn a_constant_the_column_cannot_take_refuses_the_write() {
        let mut db = Db::new();
        db.ok("CREATE TABLE t (id INT PRIMARY KEY, d DATE, dt DATETIME, ts TIMESTAMP NULL, tm TIME, KEY (d))");
        db.ok("CREATE TABLE z (id INT PRIMARY KEY, d DATE, tm TIME)");
        db.ok("INSERT INTO t VALUES (1,'2024-05-06','2024-05-06 09:30:00','2024-05-06 09:30:00','09:30:00'),(2,NULL,NULL,NULL,NULL),(3,'2023-01-02','2023-01-02 10:00:00','2023-01-02 10:00:00','10:00:00')");
        // Before any row is read.
        for (cond, says) in [
            ("d = '2024-05-06x'", "Incorrect date value: '2024-05-06x' for column 'd' at row 1"),
            ("d <> TRUE", "Incorrect date value: '1' for column 'd' at row 1"),
            ("'x' > dt", "Incorrect datetime value: 'x' for column 'dt' at row 1"),
            ("d IN ('2024-05-06', 'x')", "Truncated incorrect date value: 'x'"),
            ("d IN ('2024-05-06', '2024-05-06 09:30')", "Truncated incorrect date value: '2024-05-06 09:30'"),
            ("dt NOT IN ('2024-05-06', 'x')", "Incorrect datetime value: 'x' for column 'dt' at row 1"),
            ("tm BETWEEN '9:30' AND 'abc'", "Incorrect time value: 'abc' for column 'tm' at row 1"),
            ("tm IN ('9:30', 'abc')", "Truncated incorrect time value: 'abc'"),
            ("d NOT BETWEEN '2024-05-06' AND 5", "Incorrect date value: '5' for column 'd' at row 1"),
            ("d BETWEEN 'x' AND 20240506", "Incorrect date value: 'x' for column 'd' at row 1"),
            ("ts BETWEEN 19690101 AND 20240506", "Incorrect datetime value: '19690101' for column 'ts' at row 1"),
            ("ts BETWEEN 0 AND '1969-01-01'", "Incorrect datetime value: '1969-01-01' for column 'ts' at row 1"),
            ("d BETWEEN 'x' AND 'x'", "Incorrect date value: 'x' for column 'd' at row 1"),
        ] {
            for w in [cond.to_string(), format!("id = 99 AND {cond}"), format!("1 = 0 AND {cond}"), format!("id = 1 OR {cond}")] {
                assert_eq!(db.err(&format!("DELETE FROM t WHERE {w}")), says, "{w}");
                assert_eq!(db.err(&format!("UPDATE t SET tm = NULL WHERE {w}")), says, "{w}");
            }
        }
        assert!(db.err("DELETE FROM z WHERE d = 'x'").starts_with("Incorrect date value"));
        // When a row with a value reaches it.
        for w in ["d BETWEEN '2024-05-06' AND 'x'", "d NOT BETWEEN 'x' AND '2024-05-06'", "dt BETWEEN '2024-05-06' AND '2024-05-06T09:30:00Z'"] {
            assert!(db.err(&format!("DELETE FROM t WHERE {w}")).contains("Incorrect date"), "{w}");
            assert!(db.err(&format!("DELETE FROM t WHERE id = 1 AND {w}")).contains("Incorrect date"), "{w}");
            db.ok(&format!("DELETE FROM t WHERE id IN (2, 99) AND {w}"));
        }
        db.ok("DELETE FROM z WHERE d BETWEEN '2024-05-06' AND 'x'");
        // Member by member: row 1 is equal before the text is read.
        for w in ["d IN (20240506, 'x')", "d NOT IN (20240506, 'x')", "dt IN (20240506093000, 'x', 5)"] {
            assert!(db.err(&format!("DELETE FROM t WHERE {w}")).contains("ncorrect date"), "{w}");
            assert!(db.err(&format!("DELETE FROM t WHERE id = 2 AND {w}")).contains("ncorrect date"), "{w}");
            db.ok(&format!("UPDATE t SET tm = tm WHERE id IN (1, 99) AND {w}"));
        }
        assert!(db.err("DELETE FROM t WHERE id = 1 AND d IN ('x', 20240506)").contains("ncorrect date"));
        assert_eq!(db.q("SELECT id FROM t ORDER BY id"), "1, 2, 3");
        // What the column can take runs.
        for w in ["d = '2024-5-6'", "d IN ('2024-05-06 00:00:00', '24-5-7')", "dt = '2024-05-06T09:30:00+00:00'", "d BETWEEN 101 AND 20240506", "tm = ''", "tm BETWEEN '' AND ''", "tm NOT BETWEEN '' AND ''"] {
            db.ok(&format!("UPDATE t SET tm = tm WHERE {w}"));
        }
        // A text beside a number column that is no number.
        db.ok("CREATE TABLE n (id INT PRIMARY KEY, i INT, m DECIMAL(9,2), f DOUBLE)");
        db.ok("INSERT INTO n VALUES (1,5,5,5),(2,0,0,0)");
        for w in ["m <> ''", "'' < i", "i NOT IN (1, '')", "m BETWEEN '' AND 7", "id = 99 AND i = 'abc'"] {
            assert!(db.err(&format!("DELETE FROM n WHERE {w}")).starts_with("Truncated incorrect DOUBLE value: '"), "{w}");
            assert!(db.err(&format!("DELETE x FROM n x JOIN t z ON x.id = z.id AND ({})", w.replace("id =", "x.id ="))).starts_with("Truncated incorrect DOUBLE value: '"), "{w}");
        }
        for w in ["m = '5'", "i = ' 5 '", "i IN ('5e0', 7)", "f <> ''"] { db.ok(&format!("UPDATE n SET id = id WHERE {w}")); }
        // IGNORE and no STRICT: no refusal of a range or list.
        db.ok("UPDATE IGNORE t SET tm = tm WHERE d BETWEEN '2024-05-06' AND 'x'");
        db.s.lax = true;
        db.ok("UPDATE t SET tm = tm WHERE d BETWEEN '2024-05-06' AND 'x'");
    }
}
