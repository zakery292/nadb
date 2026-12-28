//! CREATE TEMPORARY TABLE (M5.3): a table of one connection.
//!
//! catalog key = 't' + the connection's token (8 bytes) + name → the table's
//! id and its CREATE TABLE, as a table's 'T' entry; its rows are a table's
//! rows under that id (from the one counter). No other connection reads the
//! entries ('T' is what Catalog::load reads): not in SHOW TABLES,
//! information_schema, other sessions, a view (1352) or a foreign key
//! (1215, 1824). In the connection it hides a table or view of its name.
//! The server gives each connection a token (Session::temp) and, when the
//! connection ends (or the server finds one left by a connection gone),
//! drops what is left with `drop_all`.
//!
//! ALTER TABLE of one is a table's, in one step (never in chunks), and
//! ALTER ... RENAME TO moves its entry; RENAME TABLE never sees them (as
//! MySQL).

use std::sync::Arc;

use crate::ast::{CreateTable, Stmt, TableRef};
use crate::catalog::{prefix, prefix_end, Catalog, Reader, TableDef};
use crate::eval::Ctx;
use crate::exec::{qualify, Batch, Outcome, Session};

fn token_prefix(token: u64) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b't');
    k.extend_from_slice(&token.to_be_bytes());
    k
}

/// The entry of `token`'s temporary table `name` ("db.table").
pub fn key(token: u64, name: &str) -> Vec<u8> {
    let mut k = token_prefix(token);
    k.extend_from_slice(name.as_bytes());
    k
}

/// What all temporary tables' entries are under (a backup leaves them out,
/// and their rows: `ids`).
pub fn all_prefix() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b't');
    k
}

/// Every token that has temporary tables, with their table ids.
pub fn tokens(rd: &dyn Reader) -> Vec<(u64, Vec<u32>)> {
    let start = all_prefix();
    let mut out: Vec<(u64, Vec<u32>)> = Vec::new();
    rd.visit(&start.clone(), &prefix_end(&start), &mut |k, v| {
        if let (Some(t), Some(id)) = (k.get(start.len()..start.len() + 8), v.first_chunk::<4>()) {
            let t = u64::from_be_bytes(t.try_into().unwrap());
            match out.last_mut() {
                Some((l, ids)) if *l == t => ids.push(u32::from_be_bytes(*id)),
                _ => out.push((t, vec![u32::from_be_bytes(*id)])),
            }
        }
        true
    });
    out
}

/// `token`'s temporary tables: (name, definition, CREATE TABLE).
pub fn load(rd: &dyn Reader, token: u64) -> Result<Vec<(String, Arc<TableDef>, String)>, String> {
    let start = token_prefix(token);
    let mut out = Vec::new();
    let mut bad = None;
    rd.visit(&start.clone(), &prefix_end(&start), &mut |k, v| {
        let name = String::from_utf8_lossy(&k[start.len()..]).into_owned();
        let r = (|| {
            let id = u32::from_be_bytes(v.first_chunk::<4>().ok_or("corrupt")?.to_owned());
            let sql = String::from_utf8_lossy(&v[4..]).trim().to_string();
            let Some(Stmt::CreateTable(ct)) = crate::parse_script(&sql).map_err(|e| e.to_string())?.into_iter().next().map(|p| p.stmt) else {
                return Err("not a CREATE TABLE".to_string());
            };
            Ok((name.clone(), Arc::new(TableDef { temporary: true, ..TableDef::new(&ct, id, &name)? }), sql))
        })();
        match r {
            Ok(t) => out.push(t),
            Err(e) => bad = Some(format!("temporary table {}: {}", name, e)),
        }
        bad.is_none()
    });
    bad.map_or(Ok(out), Err)
}

/// The catalog a statement of `s` runs with: `cat` and its connection's
/// temporary tables, which hide the tables of their names. Borrowed when it
/// has none.
pub fn catalog<'a>(cat: &'a Catalog, rd: &dyn Reader, s: &Session) -> Result<std::borrow::Cow<'a, Catalog>, String> {
    let Some(token) = s.temp else { return Ok(std::borrow::Cow::Borrowed(cat)) };
    let list = load(rd, token)?;
    if list.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(cat));
    }
    let mut c = cat.clone();
    for (name, def, sql) in list {
        if c.views.contains_key(&name) {
            let views = Arc::make_mut(&mut c.views);
            let v = views.remove(&name).unwrap();
            views.insert(hidden(&name), v);
        }
        let texts = Arc::make_mut(&mut c.create_sql);
        if let Some(sql) = texts.insert(name.clone(), sql) {
            texts.insert(hidden(&name), sql);
        }
        c.temporary.insert(name, def);
    }
    Ok(std::borrow::Cow::Owned(c))
}

/// The catalog as everybody has it: what SHOW TABLES and information_schema
/// list, and what a statement that is never about a temporary table changes.
pub(crate) fn without(cat: &Catalog) -> std::borrow::Cow<'_, Catalog> {
    if cat.temporary.is_empty() {
        return std::borrow::Cow::Borrowed(cat);
    }
    let mut c = Catalog { temporary: Default::default(), ..cat.clone() };
    let texts = Arc::make_mut(&mut c.create_sql);
    for name in cat.temporary.keys() {
        texts.remove(name);
        if let Some(sql) = texts.remove(&hidden(name)) {
            texts.insert(name.clone(), sql);
        }
        if let Some(v) = cat.views.get(&hidden(name)) {
            let views = Arc::make_mut(&mut c.views);
            views.remove(&hidden(name));
            views.insert(name.clone(), v.clone());
        }
    }
    std::borrow::Cow::Owned(c)
}

/// The name of a table or view that a temporary table of its name hides:
/// how the views that read it name it (Catalog::get).
pub(crate) fn hidden(name: &str) -> String {
    format!("{}{}", HIDDEN, name)
}

pub(crate) const HIDDEN: char = '\u{1}';

/// What is left of `token`'s temporary tables goes: the connection ended.
pub fn drop_all(rd: &dyn Reader, token: u64) -> Batch {
    drop_range(rd, token, token)
}

/// ... and of every token from `from` to `to`.
pub fn drop_range(rd: &dyn Reader, from: u64, to: u64) -> Batch {
    let mut batch = Batch::default();
    rd.visit(&token_prefix(from), &prefix_end(&token_prefix(to)), &mut |k, v| {
        if let Some(id) = v.first_chunk::<4>() {
            crate::ddl::leave_rows(u32::from_be_bytes(*id), &mut batch);
        }
        batch.del(k.to_vec());
        true
    });
    batch
}

fn unknown(full: &str) -> String {
    format!("Unknown table '{}'", full)
}

fn refers(t: &TableRef, cat: &Catalog, s: &Session) -> Option<String> {
    let full = match &t.db {
        Some(d) => format!("{}.{}", d, t.name),
        None => qualify(s, &t.name),
    };
    cat.temporary.contains_key(&full).then(|| t.name.clone())
}

/// The statement, if it is one about temporary tables (or one they change):
/// CREATE TEMPORARY TABLE, DROP of one, TRUNCATE of one, a view or foreign
/// key of one. None: the statement runs as any.
pub(crate) fn execute(stmt: &Stmt, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Option<Result<(Batch, Outcome), String>> {
    let temp = |name: &str| cat.temporary.get(&qualify(s, name));
    if let Stmt::EndTemporary { from, to } = stmt {
        return Some(Ok((drop_range(rd, *from, *to), Outcome::default())));
    }
    match stmt {
        Stmt::CreateTable(ct) if ct.temporary => Some(create(ct, sql, cat, rd, ctx, s)),
        Stmt::CreateTable(ct) if !cat.temporary.is_empty() => {
            let parent = ct.foreign_keys.iter().find(|f| temp(&f.ref_table).is_some())?;
            Some(Err(format!("Failed to open the referenced table '{}'", parent.ref_table)))
        }
        Stmt::DropTable { names, if_exists, temporary } if *temporary || names.iter().any(|n| temp(n).is_some()) => Some(drop(names, *if_exists, *temporary, sql, cat, rd, ctx, s)),
        Stmt::Truncate(n) => {
            let (t, token) = (temp(n)?, s.temp?);
            Some(Ok(truncate(t, token, rd)))
        }
        Stmt::RenameTable(_) | Stmt::DropView { .. } | Stmt::DropDatabase { .. } if !cat.temporary.is_empty() => Some(crate::exec::execute(stmt, sql, &without(cat), rd, ctx, s)),
        Stmt::AlterTable(a) if temp(&a.name).is_some() => Some(alter(a, sql, cat, rd, ctx, s)),
        Stmt::CreateView(v) if !cat.temporary.is_empty() => {
            let t = crate::query::tables_read(&v.select).into_iter().find_map(|t| refers(t, cat, s))?;
            Some(Err(format!("View's SELECT refers to a temporary table '{}'", t)))
        }
        _ => None,
    }
}

/// What nadb itself keeps is read by its names.
fn not_of_the_system(name: &str) -> Result<(), String> {
    if name.split_once('.').is_some_and(|(d, _)| d.eq_ignore_ascii_case(crate::acl::SYSTEM_DB)) {
        return Err(format!("a temporary table cannot be in {}", crate::acl::SYSTEM_DB));
    }
    Ok(())
}

fn create(ct: &CreateTable, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let Some(token) = s.temp else { return Err("CREATE TEMPORARY TABLE is not supported yet on this connection".into()) };
    let name = qualify(s, &ct.name);
    if cat.temporary.contains_key(&name) {
        if ct.if_not_exists {
            return Ok((Batch::default(), Outcome { note: Some(format!("table {} already exists", name)), ..Default::default() }));
        }
        return Err(format!("table {} already exists", name));
    }
    not_of_the_system(&name)?;
    if !ct.foreign_keys.is_empty() {
        return Err("Cannot add foreign key constraint".into());
    }
    if ct.like.as_ref().is_some_and(|l| qualify(s, l) == name) {
        return Err(format!("Not unique table/alias: '{}'", name.split_once('.').map_or(&*name, |x| x.1)));
    }
    // As a table (what it reads may be the one of its name); then its entry
    // is moved.
    let at = sql.to_ascii_uppercase().find("TEMPORARY").map(|i| i..i + "TEMPORARY".len());
    let text = match at {
        Some(r) => format!("{}{}", &sql[..r.start], &sql[r.end..]),
        None => sql.to_string(),
    };
    let (mut batch, out) = crate::exec::execute_made(&Stmt::CreateTable(ct.clone()), &text, cat, rd, ctx, s)?;
    let table = crate::catalog::catalog_table_key(&name);
    if let Some(Some(v)) = batch.changes.remove(&table) {
        batch.put(key(token, &name), v);
    }
    Ok((batch, Outcome { temporary_changed: true, ..out }))
}

/// ALTER TABLE of a temporary table: as a table's (where it is the only
/// one of its name), its entry moved back; RENAME TO: under the new name,
/// where no temporary table of the connection has it (1050).
fn alter(a: &crate::ast::AlterTable, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    use crate::ast::AlterAction;
    let Some(token) = s.temp else { return Err(format!("table {} does not exist", a.name)) };
    let name = qualify(s, &a.name);
    let t = cat.temporary.get(&name).ok_or_else(|| format!("table {} does not exist", name))?;
    if let [AlterAction::RenameTable(to)] = a.actions.as_slice() {
        let to = qualify(s, to);
        if cat.temporary.contains_key(&to) {
            return Err(format!("table {} already exists", to));
        }
        not_of_the_system(&to)?;
        let mut batch = Batch::default();
        let entry = rd.get(&key(token, &name)).ok_or_else(|| format!("table {} does not exist", name))?;
        batch.del(key(token, &name));
        batch.put(key(token, &to), entry);
        return Ok((batch, Outcome { temporary_changed: true, ..Default::default() }));
    }
    if a.actions.iter().any(|x| matches!(x, AlterAction::RenameTable(_))) {
        return Err("RENAME of a temporary table with other changes in one ALTER is not supported yet".into());
    }
    if a.actions.iter().any(|x| matches!(x, AlterAction::Add(d) if !d.foreign_keys.is_empty())) {
        return Err("Cannot add foreign key constraint".into());
    }
    // (Keys in other tables and policies are of the table it hides.)
    let mut under = Catalog { acl: Default::default(), temporary: Default::default(), ..cat.clone() };
    under.tables = Arc::new([(name.clone(), t.clone())].into());
    Arc::make_mut(&mut under.views).remove(&name);
    let (mut batch, out) = crate::alter::in_one_step(|| crate::exec::execute(&Stmt::AlterTable(a.clone()), sql, &under, rd, ctx, s))?;
    let table = crate::catalog::catalog_table_key(&name);
    if let Some(Some(v)) = batch.changes.remove(&table) {
        batch.put(key(token, &name), v);
    }
    Ok((batch, Outcome { temporary_changed: true, ..out }))
}

#[allow(clippy::too_many_arguments)]
fn drop(names: &[String], if_exists: bool, only: bool, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    let mut rest = Vec::new();
    let mut missing = Vec::new();
    for n in names {
        let full = qualify(s, n);
        match (cat.temporary.get(&full), s.temp) {
            (Some(t), Some(token)) => {
                batch.del(key(token, &full));
                crate::ddl::leave_rows(t.id, &mut batch);
            }
            _ if only => missing.push(full),
            _ => rest.push(n.clone()),
        }
    }
    if !missing.is_empty() && !if_exists {
        return Err(unknown(&missing.join(",")));
    }
    let mut out = Outcome { temporary_changed: true, note: (!missing.is_empty()).then(|| unknown(&missing.join(","))), ..Default::default() };
    if !rest.is_empty() {
        // The tables of the statement (as if the temporary ones were not).
        let under = without(cat);
        let (b, o) = crate::exec::execute(&Stmt::DropTable { names: rest, if_exists, temporary: false }, sql, &under, rd, ctx, s)?;
        batch.changes.extend(b.changes);
        out.note = out.note.or(o.note);
    }
    Ok((batch, out))
}

/// TRUNCATE of a temporary table: under a new id, as a table's.
fn truncate(t: &TableDef, token: u64, rd: &dyn Reader) -> (Batch, Outcome) {
    let id = rd.get(&crate::catalog::catalog_next_id_key()).map(|v| u32::from_le_bytes(v[..4].try_into().unwrap())).unwrap_or(1);
    let mut batch = Batch::default();
    if let Some(mut entry) = rd.get(&key(token, &t.name)).filter(|v| v.len() >= 4) {
        entry[..4].copy_from_slice(&id.to_be_bytes());
        batch.put(key(token, &t.name), entry);
        batch.put(crate::catalog::catalog_next_id_key(), (id + 1).to_le_bytes().to_vec());
        crate::ddl::leave_rows(t.id, &mut batch);
        batch.del(crate::catalog::catalog_autoinc_key(t.id));
    }
    (batch, Outcome { temporary_changed: true, ..Default::default() })
}
