//! TRUNCATE, RENAME TABLE and DROP DATABASE (M3.5): statements that change
//! which tables exist, or empty one, without reshaping any.

use std::collections::BTreeMap;

use crate::catalog::*;
use crate::exec::{qualify, Batch, Outcome, Session};
use crate::lexer::{tokenize, Tok};

/// Databases a statement may not drop.
pub(crate) const SYSTEM_DBS: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

pub(crate) fn system_db(name: &str) -> bool {
    SYSTEM_DBS.contains(&name) || crate::infoschema::is_info_schema(name)
}

fn encryption(value: &str) -> Result<bool, String> {
    match value {
        "Y" | "y" => Ok(true),
        "N" | "n" => Ok(false),
        _ => Err(format!("Incorrect argument (should be Y or N) value: '{}'", value)),
    }
}

impl crate::ast::DatabaseOptions {
    /// What a table has that names nothing: up to 0.1.5 ALTER DATABASE took
    /// only this.
    pub fn is_default(&self) -> bool {
        let is = |o: &Option<String>, d: &str| o.as_ref().is_none_or(|o| o.eq_ignore_ascii_case(d));
        self.encryption.is_none() && (self.charset.is_some() || self.collation.is_some()) && is(&self.charset, "utf8mb4") && is(&self.collation, "utf8mb4_0900_ai_ci")
    }
}

impl Database {
    pub fn changed(mut self, opts: &crate::ast::DatabaseOptions) -> Result<Self, String> {
        if let Some(value) = &opts.encryption {
            self.encrypted = encryption(value)?;
        }
        if opts.charset.is_some() || opts.collation.is_some() {
            let cs = opts.charset.as_deref().filter(|s| !s.eq_ignore_ascii_case("default"));
            let co = opts.collation.as_deref().filter(|s| !s.eq_ignore_ascii_case("default"));
            crate::value::charset_pair(cs, co)?;
            let mut co = co.map(str::to_ascii_lowercase).unwrap_or_else(|| default_collation(cs.unwrap_or("utf8mb4")));
            if co.starts_with("utf8_") {
                co.insert_str(4, "mb3");
            }
            if !crate::value::known_collation(&co) {
                return Err(crate::value::not_ordered(&co));
            }
            self.collation = co;
        }
        Ok(self)
    }

    pub(crate) fn table_defaults(&self, ct: &crate::ast::CreateTable) -> Result<Option<String>, String> {
        if !ct.temporary && ct.option("ENCRYPTION").map(encryption).transpose()?.unwrap_or(self.encrypted) {
            return Err("Cannot create an encrypted table: nadb has no encryption keyring. Use ENCRYPTION='N' only if plaintext is acceptable".into());
        }
        if ["DEFAULT CHARSET", "COLLATE", "DEFAULT COLLATE"].iter().any(|k| ct.option(k).is_some()) {
            return Ok(None);
        }
        // Older readers only recognized DEFAULT CHARSET. Resolve a
        // bare CHARSET on new tables without changing existing keys.
        if let Some(cs) = ct.option("CHARSET") {
            return Ok(crate::value::known_charset(&cs.to_ascii_lowercase()).then(|| format!(" COLLATE={}", default_collation(cs))));
        }
        if self.collation == "utf8mb4_0900_ai_ci" {
            return Ok(None);
        }
        Ok(Some(format!(" DEFAULT CHARSET={} COLLATE={}", self.charset(), self.collation)))
    }
}

fn qi(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}

fn db_of(full: &str) -> &str {
    full.split_once('.').map(|(d, _)| d).unwrap_or("")
}

fn short_of(full: &str) -> &str {
    full.split_once('.').map(|(_, t)| t).unwrap_or(full)
}

pub fn quoted(full: &str) -> String {
    full.split_once('.').map_or_else(|| qi(full), |(db, table)| format!("{}.{}", qi(db), qi(table)))
}

/// The rows and index entries of table `id` go later, a few at a time
/// (`sweep`). One delete for each, in one entry, held the loop for 1.2 s for
/// 300,000 rows, and a table of more than some millions could not be dropped
/// at all (review of a9872a0). No table gets this id again.
pub(crate) fn leave_rows(id: u32, batch: &mut Batch) {
    batch.put(catalog_dropped_key(id), Vec::new());
}

/// ... and those of one index of a table that stays. `sweep` clears what
/// begins with the key's end, so the index's number behind the table's id is
/// enough.
pub(crate) fn leave_index(id: u32, index: u16, batch: &mut Batch) {
    batch.put([catalog_dropped_key(id), index.to_be_bytes().to_vec()].concat(), Vec::new());
}

/// The highest number of an index of table `id` that is not cleared yet (0: none).
pub(crate) fn last_left_index(id: u32, rd: &dyn Reader) -> u16 {
    let key = catalog_dropped_key(id);
    let left = rd.scan(&key, &prefix_end(&key), usize::MAX);
    left.iter().filter_map(|(k, _)| k[key.len()..].try_into().ok().map(u16::from_be_bytes)).max().unwrap_or(0)
}

/// How much one `sweep` clears at most: keys, bytes read, time (it runs on
/// a thread of its own; its deletes are applied like any others).
const SWEEP_KEYS: usize = 2_000;
const SWEEP_BYTES: usize = 4 << 20;
const SWEEP_TIME: std::time::Duration = std::time::Duration::from_millis(50);

/// Clear the next keys of a dropped table; `affected`: how many, 1 if it only
/// got further. Row by row,
/// each looked at before the next is read: 2,000 rows of 4 MiB at once took
/// all memory, and held the loop for 13 s after the restart (review of
/// dd9ecf8); a page as long as the rows so far allow went wrong where small
/// rows are followed by large ones (review of 5acb9e9).
pub fn sweep(rd: &dyn Reader) -> (Batch, Outcome) {
    let began = std::time::Instant::now();
    let mut batch = Batch::default();
    let mut key = prefix(0, 0);
    key.push(b'G');
    let Some((k, next)) = rd.scan(&key, &prefix_end(&key), 1).pop() else { return Default::default() };
    let start = k[key.len()..].to_vec();
    let end = prefix_end(&start);
    let mut from = if next.is_empty() { start } else { next };
    let (mut keys, mut bytes, mut done) = (0, 0, true);
    let stopped = rd.visit_until(&from.clone(), &end, began + SWEEP_TIME, &mut |k, v| {
        keys += 1;
        bytes += k.len() + v.len();
        batch.del(k.to_vec());
        if keys >= SWEEP_KEYS || bytes >= SWEEP_BYTES || began.elapsed() >= SWEEP_TIME {
            from = [k, &[0]].concat();
            done = false;
        }
        done
    });
    // Its time was over among rows deleted long ago: on from there. (These
    // took 32 s in one go on a slow disk, for not one row.)
    if let Some(at) = stopped {
        from = at;
        done = false;
    }
    if done {
        batch.del(k);
    } else {
        batch.put(k, from);
    }
    // (Not 0 while there is more: the caller asks again at once.)
    (batch, Outcome { affected: if done { keys as u64 } else { keys.max(1) as u64 }, ..Default::default() })
}

/// TRUNCATE [TABLE] t: every row goes, the definition stays and the
/// AUTO_INCREMENT counter starts again at 1. Refused for a table another
/// table's foreign key points at (MySQL's 1701), unless the checks are off.
pub fn truncate(name: &str, cat: &Catalog, rd: &dyn Reader, s: &Session) -> Result<(Batch, Outcome), String> {
    let full = qualify(s, name);
    // (A view is no table here: MySQL's 1146 too. So is a table of a
    // database that is not there, unlike in other statements.)
    let t = cat.get(&full).ok_or_else(|| format!("table {} does not exist", full))?;
    if !s.no_fk_checks {
        if let Some(c) = crate::fk::referrers(cat, t).first() {
            return Err(format!("Cannot truncate a table referenced in a foreign key constraint ({}, table {})", quoted(&full), quoted(&c.name)));
        }
    }
    // The table goes on under a new id, with nothing in it.
    let id = rd.get(&catalog_next_id_key()).map(|v| u32::from_le_bytes(v[..4].try_into().unwrap())).unwrap_or(1);
    let mut entry = rd.get(&catalog_table_key(&full)).filter(|v| v.len() >= 4).ok_or_else(|| format!("table {} does not exist", full))?;
    entry[..4].copy_from_slice(&id.to_be_bytes());
    let mut batch = Batch::default();
    batch.put(catalog_table_key(&full), entry);
    batch.put(catalog_next_id_key(), (id + 1).to_le_bytes().to_vec());
    crate::rules::begin(&TableDef { id, ..(**t).clone() }, rd, &mut batch);
    leave_rows(t.id, &mut batch);
    // The counter starts at 1 again, whatever the table's AUTO_INCREMENT=
    // option: measured on MySQL 8.0.45 (review of a9872a0).
    batch.del(catalog_autoinc_key(t.id));
    Ok((batch, Outcome::default()))
}

/// The parser marks a single quoted dotted parent. Both the REFERENCES
/// grant and the stored constraint must resolve it in the child's database.
pub(crate) fn ref_parts<'a>(name: &'a str, child_db: &'a str) -> (&'a str, &'a str) {
    if let Some(table) = name.strip_prefix('\u{2}') {
        (child_db, table)
    } else {
        name.split_once('.').unwrap_or((child_db, name))
    }
}

pub(crate) fn ref_target(name: &str, child_db: &str) -> String {
    let (db, table) = ref_parts(name, child_db);
    format!("{}.{}", db, table)
}

/// Turn each REFERENCES target into `db`.`table` in stored CREATE text.
/// The one-quoted dotted form in a definition from 0.1.3 is legacy SQL:
/// there it meant `db`.`table`, not a table with a dot in the child's db.
pub(crate) fn qualify_refs(sql: &str, db: &str, legacy: bool) -> Result<String, String> {
    mapped_refs(sql, db, legacy, &|name| name.to_string(), None)
}

/// SHOW CREATE and dumps omit the database for a parent in this table's db.
pub(crate) fn shown_refs(sql: &str, db: &str) -> Result<String, String> {
    mapped_refs(sql, db, false, &|name| name.to_string(), Some(db))
}

/// Rewrite reference targets when a table is renamed. The catalog's text is
/// already qualified by `qualify_refs`; only name tokens change here.
fn rewrite_refs(sql: &str, old_db: &str, _new_db: &str, map: &dyn Fn(&str) -> String) -> Result<String, String> {
    mapped_refs(sql, old_db, false, map, None)
}

fn mapped_refs(sql: &str, old_db: &str, legacy: bool, map: &dyn Fn(&str) -> String, shown_db: Option<&str>) -> Result<String, String> {
    if !sql.as_bytes().windows(10).any(|w| w.eq_ignore_ascii_case(b"REFERENCES")) {
        return Ok(sql.to_string());
    }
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
            } else if legacy && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Quoted(n)) if n.contains('.')) {
                (a, i + 1)
            } else {
                (format!("{}.{}", old_db, a), i + 1)
            };
            let to = map(&full);
            let text = if shown_db.is_some_and(|db| db == db_of(&to)) {
                qi(short_of(&to))
            } else {
                format!("{}.{}", qi(db_of(&to)), qi(short_of(&to)))
            };
            cuts.push((toks[i + 1].start, toks[last].end, text));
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
        if state.contains_key(&t) || cat.views.contains_key(&t) {
            return Err(format!("Table '{}' already exists", short_of(&t)));
        }
        let Some((id, sql)) = state.remove(&f) else {
            return Err(cat.missing(&f));
        };
        if system_db(db_of(&t)) {
            return Err(format!("Access denied: tables cannot be moved into database '{}'", db_of(&t)));
        }
        let map = |x: &str| if x == f { t.clone() } else { x.to_string() };
        let own = rewrite_refs(&crate::checks::rename_own(&rename_own(&sql, short_of(&t))?, short_of(&f), short_of(&t))?, db_of(&f), db_of(&t), &map)?;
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
        let def = TableDef::new(&ct, *id, n)?;
        let mut v = id.to_be_bytes().to_vec();
        v.extend_from_slice(crate::fulltext::versioned(&def, sql.clone()).as_bytes());
        batch.put(catalog_table_key(n), v);
    }
    let full: Vec<(String, String)> = pairs.iter().map(|(a, b)| (qualify(s, a), qualify(s, b))).collect();
    crate::triggers::follow(&full, cat, &mut batch)?;
    Ok((batch, Outcome::default()))
}

/// Do all data nodes keep databases by name and defaults? As long as one is
/// old, or has not said it, they are as up to 0.1.5: a name is there by its
/// tables, no name is refused and nothing is written that an old one does not
/// know. (A server sets it, voters.rs.)
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn databases_kept() -> bool {
    KEPT.load(std::sync::atomic::Ordering::Acquire)
}

/// The same for one statement, for which they were just asked.
pub(crate) fn kept_for(s: &Session) -> bool {
    s.databases_kept.unwrap_or_else(databases_kept)
}

pub fn keep_databases(all: bool) {
    KEPT.store(all, std::sync::atomic::Ordering::Release);
}

/// Does every data node know an index's number from its mark
/// (`alter::NUMBER`)? One that does not takes the place for it, reads another
/// index and lets a UNIQUE one have a value twice. Until all have said it
/// (voters.rs), an ALTER that drops an index writes the table again.
static NUMBERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_OLDER_NODE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn indexes_numbered() -> bool {
    #[cfg(test)]
    if TEST_OLDER_NODE.with(|o| o.get()) {
        return false;
    }
    NUMBERED.load(std::sync::atomic::Ordering::Acquire)
}

pub fn number_indexes(all: bool) {
    NUMBERED.store(all, std::sync::atomic::Ordering::Release);
}

/// The answer to CREATE DATABASE meanwhile.
pub fn not_kept(name: &str) -> String {
    format!("Database '{name}' is kept once it has a table: a data node has an older version, or has not been heard yet. If it is still empty after the upgrade, create it again")
}

pub const NO_ALTER: &str = "ALTER DATABASE is not supported yet by nadb while a node of an older version is in the cluster, or one has not been heard yet. Write the character set and collation on each table.";

/// Drop the database and its objects together. Refuse if another
/// database has a foreign key into it.
pub fn drop_database(name: &str, cat: &Catalog, s: &Session) -> Result<(Batch, Outcome), String> {
    if system_db(name) {
        return Err(format!("Access denied for user to database '{}'", name));
    }
    let pre = format!("{}.", name);
    let names: Vec<String> = cat.tables.keys().filter(|n| n.starts_with(&pre)).cloned().collect();
    let mut batch = Batch::default();
    if kept_for(s) {
        cat.acl.keep_legacy_names(&mut batch);
    }
    batch.del(database_key(name));
    for n in &names {
        let t = &cat.tables[n];
        if !s.no_fk_checks {
            crate::fk::check_drop(cat, t, &names)?;
        }
        batch.del(catalog_table_key(n));
        batch.del(catalog_autoinc_key(t.id));
        leave_rows(t.id, &mut batch);
        crate::triggers::drop_of(n, cat, &mut batch);
    }
    let mut affected = names.len() as u64;
    for v in cat.views.keys().filter(|n| n.starts_with(&pre)) {
        affected += 1;
        batch.del(crate::views::view_key(v));
    }
    crate::procs::drop_of(name, cat, &mut batch);
    Ok((batch, Outcome { affected, ..Default::default() }))
}
