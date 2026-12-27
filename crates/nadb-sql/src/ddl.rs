//! TRUNCATE, RENAME TABLE and DROP DATABASE (M3.5): statements that change
//! which tables exist, or empty one, without reshaping any.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::catalog::*;
use crate::exec::{qualify, Batch, Outcome, Session};
use crate::lexer::{tokenize, Tok};

/// Databases a statement may not drop.
const SYSTEM_DBS: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

fn qi(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}

fn db_of(full: &str) -> &str {
    full.split_once('.').map(|(d, _)| d).unwrap_or("")
}

fn short_of(full: &str) -> &str {
    full.split_once('.').map(|(_, t)| t).unwrap_or(full)
}

fn quoted(full: &str) -> String {
    format!("`{}`.`{}`", db_of(full), short_of(full))
}

/// Every key of table `id` (rows and index entries) deleted in `batch`.
pub(crate) fn delete_rows(rd: &dyn Reader, id: u32, batch: &mut Batch) {
    let start = id.to_be_bytes().to_vec();
    let end = prefix_end(&start);
    let mut from = start.clone();
    loop {
        let page = rd.scan(&from, &end, 10_000);
        for (k, _) in &page {
            batch.del(k.clone());
        }
        match page.last() {
            Some((k, _)) if page.len() == 10_000 => {
                from = k.clone();
                from.push(0);
            }
            _ => break,
        }
    }
}

/// TRUNCATE [TABLE] t: every row goes, the definition stays and the
/// AUTO_INCREMENT counter starts again. Refused for a table another
/// table's foreign key points at (MySQL's 1701), unless the checks are off.
pub fn truncate(name: &str, cat: &Catalog, rd: &dyn Reader, s: &Session) -> Result<(Batch, Outcome), String> {
    let full = qualify(s, name);
    // (A view is no table here: MySQL's 1146 too.)
    let t = cat.get(&full).ok_or_else(|| format!("table {} does not exist", full))?;
    if !s.no_fk_checks {
        if let Some(c) = crate::fk::referrers(cat, t).first() {
            return Err(format!("Cannot truncate a table referenced in a foreign key constraint ({}, table {})", quoted(&full), quoted(&c.name)));
        }
    }
    let mut batch = Batch::default();
    delete_rows(rd, t.id, &mut batch);
    match t.auto_increment_start {
        Some(start) => batch.put(catalog_autoinc_key(t.id), start.saturating_sub(1).to_le_bytes().to_vec()),
        None => batch.del(catalog_autoinc_key(t.id)),
    }
    Ok((batch, Outcome::default()))
}

/// The table names after REFERENCES in `sql` (a CREATE TABLE of a table in
/// database `old_db`), each mapped by `map` from its full name, written
/// back relative to `new_db`: short when in that database, else qualified.
/// Only the name tokens change; the rest of the text is kept as written.
fn rewrite_refs(sql: &str, old_db: &str, new_db: &str, map: &dyn Fn(&str) -> String) -> Result<String, String> {
    let toks = tokenize(sql).map_err(|e| format!("{:?}", e))?;
    let name = |i: usize| match toks.get(i).map(|t| &t.tok) {
        Some(Tok::Word(w) | Tok::Quoted(w)) => Some(w.clone()),
        _ => None,
    };
    let mut cuts: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if matches!(&toks[i].tok, Tok::Word(w) if w.eq_ignore_ascii_case("REFERENCES")) {
            let Some(a) = name(i + 1) else { break };
            let (full, last) = if matches!(toks.get(i + 2).map(|t| &t.tok), Some(Tok::Sym("."))) {
                match name(i + 3) {
                    Some(b) => (format!("{}.{}", a, b), i + 3),
                    None => break,
                }
            } else {
                (format!("{}.{}", old_db, a), i + 1)
            };
            let to = map(&full);
            if to != full || old_db != new_db {
                let text = if db_of(&to) == new_db { qi(short_of(&to)) } else { format!("{}.{}", qi(db_of(&to)), qi(short_of(&to))) };
                cuts.push((toks[i + 1].start, toks[last].end, text));
            }
            i = last + 1;
        } else {
            i += 1;
        }
    }
    let mut out = sql.to_string();
    for (a, b, text) in cuts.into_iter().rev() {
        out.replace_range(a..b, &text);
    }
    Ok(out)
}

/// The CREATE TABLE text with its own name replaced by `short`.
fn rename_own(sql: &str, short: &str) -> Result<String, String> {
    let toks = tokenize(sql).map_err(|e| format!("{:?}", e))?;
    let word = |i: usize, w: &str| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w));
    let Some(mut i) = toks.iter().position(|t| matches!(&t.tok, Tok::Word(w) if w.eq_ignore_ascii_case("TABLE"))) else {
        return Err("catalog entry is not a CREATE TABLE".into());
    };
    i += 1;
    if word(i, "IF") {
        i += 3; // IF NOT EXISTS
    }
    let mut last = i;
    if matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Sym("."))) {
        last = i + 2;
    }
    let (Some(a), Some(b)) = (toks.get(i), toks.get(last)) else {
        return Err("catalog entry has no table name".into());
    };
    let mut out = sql.to_string();
    out.replace_range(a.start..b.end, &qi(short));
    Ok(out)
}

/// RENAME TABLE a TO b [, c TO d]...: in order, all or none, so a swap
/// through a third name works. Rows, keys and the AUTO_INCREMENT counter
/// belong to the table's id and stay; foreign keys that name a renamed
/// table, in any table, follow it.
pub fn rename(pairs: &[(String, String)], cat: &Catalog, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut state: BTreeMap<String, (u32, String)> = cat.tables.iter().map(|(n, t)| (n.clone(), (t.id, cat.create_sql.get(n).cloned().unwrap_or_default()))).collect();
    for (from, to) in pairs {
        let (f, t) = (qualify(s, from), qualify(s, to));
        if cat.views.contains_key(&f) {
            return Err(format!("RENAME TABLE of view {} is not supported yet: CREATE OR REPLACE the view under the new name and DROP VIEW the old", f));
        }
        let Some((id, sql)) = state.remove(&f) else {
            return Err(format!("table {} does not exist", f));
        };
        if state.contains_key(&t) || f == t || cat.views.contains_key(&t) {
            return Err(format!("Table '{}' already exists", short_of(&t)));
        }
        if SYSTEM_DBS.iter().any(|d| d.eq_ignore_ascii_case(db_of(&t))) {
            return Err(format!("Access denied: tables cannot be moved into database '{}'", db_of(&t)));
        }
        let map = |x: &str| if x == f { t.clone() } else { x.to_string() };
        let own = rewrite_refs(&rename_own(&sql, short_of(&t))?, db_of(&f), db_of(&t), &map)?;
        for (n, (_, other)) in state.iter_mut() {
            *other = rewrite_refs(other, db_of(n), db_of(n), &map)?;
        }
        state.insert(t, (id, own));
    }
    // Every entry read back as it will load, before anything is written.
    let mut batch = Batch::default();
    for n in cat.tables.keys().filter(|n| !state.contains_key(*n)) {
        batch.del(catalog_table_key(n));
    }
    for (n, (id, sql)) in &state {
        if cat.create_sql.get(n) == Some(sql) && cat.get(n).is_some_and(|t| t.id == *id) {
            continue;
        }
        let parsed = crate::parse_script(sql).map_err(|e| format!("RENAME built a definition nadb cannot read back ({}): {}", e, sql))?;
        let Some(crate::ast::Stmt::CreateTable(ct)) = parsed.into_iter().next().map(|p| p.stmt) else {
            return Err("RENAME built no CREATE TABLE".into());
        };
        let _ = Arc::new(TableDef::new(&ct, *id, n)?);
        let mut v = id.to_be_bytes().to_vec();
        v.extend_from_slice(sql.as_bytes());
        batch.put(catalog_table_key(n), v);
    }
    Ok((batch, Outcome::default()))
}

/// DROP {DATABASE | SCHEMA} [IF EXISTS] db: every table in it. Databases
/// exist in nadb by having tables, so one with none drops nothing and is
/// no error. Refused when a table elsewhere has a foreign key into it.
pub fn drop_database(name: &str, cat: &Catalog, rd: &dyn Reader, s: &Session) -> Result<(Batch, Outcome), String> {
    if SYSTEM_DBS.iter().any(|d| d.eq_ignore_ascii_case(name)) {
        return Err(format!("Access denied for user to database '{}'", name));
    }
    let pre = format!("{}.", name);
    let names: Vec<String> = cat.tables.keys().filter(|n| n.starts_with(&pre)).cloned().collect();
    let mut batch = Batch::default();
    for n in &names {
        let t = &cat.tables[n];
        if !s.no_fk_checks {
            crate::fk::check_drop(cat, t, &names)?;
        }
        batch.del(catalog_table_key(n));
        batch.del(catalog_autoinc_key(t.id));
        delete_rows(rd, t.id, &mut batch);
    }
    for v in cat.views.keys().filter(|n| n.starts_with(&pre)) {
        batch.del(crate::views::view_key(v));
    }
    Ok((batch, Outcome { affected: names.len() as u64, ..Default::default() }))
}
