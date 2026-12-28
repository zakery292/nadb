//! `nadb restore` meeting 1062: two texts that were different where the dump
//! was made are equal under the collation they have here (doc 11, section 7).
//! The error names one value; this names both rows.

use std::collections::{BTreeMap, HashMap};

use nadb_sql::ast::{Expr, Insert};
use nadb_sql::eval::lit_value;
use nadb_sql::value::{Kind, Value};

use crate::mysql::{parse_json, J};
use crate::restore::sql_str;
use crate::SqlConn;

/// The rows of `ins` that are equal in one of `keys` to another of it, or to
/// one in the table already, with other bytes. None if there are none.
pub fn told(conn: &mut SqlConn, table: &str, ins: &Insert, all: &[String], kinds: &BTreeMap<String, Kind>, keys: &[Vec<String>]) -> Option<String> {
    let cols: Vec<String> = ins.columns.as_deref().unwrap_or(all).iter().map(|c| c.to_ascii_lowercase()).collect();
    let rows: Option<Vec<Vec<Value>>> = ins.rows.iter().map(|r| r.iter().map(|e| if let Expr::Lit(l) = e { Some(lit_value(l)) } else { None }).collect()).collect();
    let rows = rows?;
    for key in keys {
        let Some(at) = key.iter().map(|k| cols.iter().position(|c| c == k)).collect::<Option<Vec<usize>>>() else { continue };
        let Some(modes) = key.iter().map(|k| kinds.get(k)).collect::<Option<Vec<_>>>() else { continue };
        if let Some((a, b)) = twins(&rows, &at, &modes) {
            return Some(say(&cols, &at, &modes, &rows[a], &rows[b]));
        }
        // One that is there already: asked for by the key, a few hundred rows at most.
        for r in rows.iter().take(500) {
            let vals: Vec<&Value> = at.iter().filter_map(|&i| r.get(i)).collect();
            if vals.len() < at.len() || vals.iter().any(|v| v.is_null()) || !modes.iter().any(|k| matches!(k, Kind::Text { .. })) {
                continue;
            }
            let lit = |v: &Value| match v {
                v => v.to_text().map_or("NULL".into(), |t| quoted(&t)),
            };
            let name = |c: &str| format!("`{}`", c.replace('`', "``"));
            let conds: Vec<String> = key.iter().zip(&vals).map(|(k, v)| format!("{} = {}", name(k), lit(v))).collect();
            let list: Vec<String> = cols.iter().map(|c| name(c)).collect();
            let (db, short) = table.split_once('.')?;
            let ans = conn.run(db, &format!("SELECT {} FROM {} WHERE {} LIMIT 1", list.join(", "), name(short), conds.join(" AND ")));
            let Some(found) = first_row(&ans).filter(|f| f.len() == cols.len()) else { continue };
            if at.iter().zip(&modes).any(|(&i, k)| matches!(k, Kind::Text { .. }) && r[i].to_text() != found[i].to_text()) {
                return Some(say(&cols, &at, &modes, &found, r));
            }
        }
    }
    None
}

fn quoted(t: &str) -> String {
    format!("'{}'", sql_str(t))
}

/// The first row of an answer, as texts.
fn first_row(ans: &str) -> Option<Vec<Value>> {
    let j = parse_json(ans)?;
    let Some(J::Arr(rows)) = j.get("rows") else { return None };
    let Some(J::Arr(r)) = rows.first() else { return None };
    Some(r.iter().map(|v| match v {
        J::Null => Value::Null,
        J::Num(n) => Value::Text(n.to_string()),
        v => Value::Text(v.str().unwrap_or("").to_string()),
    }).collect())
}

/// Two rows whose keys are equal, and not the same.
fn twins(rows: &[Vec<Value>], at: &[usize], kinds: &[&Kind]) -> Option<(usize, usize)> {
    let mut seen: HashMap<Vec<String>, usize> = HashMap::new();
    for (n, r) in rows.iter().enumerate() {
        let form = |(&i, k): (&usize, &&Kind)| match (r.get(i)?, k) {
            (Value::Null, _) => None,
            (Value::Text(t), Kind::Text { mode, members: None, .. }) => Some(mode.form(t)),
            (v, _) => v.to_text(),
        };
        let Some(key) = at.iter().zip(kinds).map(form).collect::<Option<Vec<String>>>() else { continue };
        if let Some(&first) = seen.get(&key) {
            if at.iter().any(|&i| rows[first][i].to_text() != r[i].to_text()) {
                return Some((first, n));
            }
        } else {
            seen.insert(key, n);
        }
    }
    None
}

fn say(cols: &[String], at: &[usize], kinds: &[&Kind], a: &[Value], b: &[Value]) -> String {
    // The key, and the first column (the id, as a rule).
    let mut shown: Vec<usize> = std::iter::once(0).chain(at.iter().copied()).collect();
    shown.dedup();
    let row = |r: &[Value]| shown.iter().filter_map(|&i| Some(format!("{} = {}", cols.get(i)?, r.get(i)?.to_text().map_or("NULL".into(), |t| quoted(&t.chars().take(80).collect::<String>()))))).collect::<Vec<_>>().join(", ");
    let coll = kinds.iter().find_map(|k| if let Kind::Text { mode, .. } = k { Some(mode.collation()) } else { None }).unwrap_or("its collation");
    format!(" -- the rows ({}) and ({}) are equal under {}: change one of them where the dump was made (docs/11-backup.md, section 7)", row(a), row(b), coll)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_that_are_equal_now() {
        let t = |s: &str| Value::Text(s.into());
        let kind = |c: &str| Kind::Text { max_chars: Some(20), max_bytes: None, mode: nadb_sql::value::TextMode::from_collation(c), members: None, cs: nadb_sql::value::Charset::Full, fixed: false };
        let rows = vec![vec![Value::Int(1), t("Stra\u{df}e")], vec![Value::Int(2), Value::Null], vec![Value::Int(3), Value::Null], vec![Value::Int(4), t("STRASSE")]];
        let k = kind("utf8mb4_0900_ai_ci");
        assert_eq!(twins(&rows, &[1], &[&k]), Some((0, 3)));
        assert_eq!(twins(&rows, &[1], &[&kind("utf8mb4_bin")]), None);
        // (The same twice: MySQL's own message says it.)
        assert_eq!(twins(&[rows[0].clone(), rows[0].clone()], &[1], &[&k]), None);
        let cols = ["id".to_string(), "name".to_string()];
        assert!(say(&cols, &[1], &[&k], &rows[0], &rows[3]).contains("(id = '1', name = 'Stra\u{df}e') and (id = '4', name = 'STRASSE') are equal under utf8mb4_0900_ai_ci"));
    }
}
