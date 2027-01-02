//! Foreign keys (doc 04: always on; doc 08 §9). Checked when a statement
//! writes, against the state the statement sees (the store under its own
//! batch, so rows written earlier in the same statement count):
//!
//! - a child row written (INSERT, or UPDATE of its key columns) must find
//!   its parent row, unless a key column is NULL;
//! - a parent row deleted, or updated so its referenced columns change,
//!   applies each child's ON DELETE / ON UPDATE: RESTRICT and NO ACTION
//!   refuse while children exist, CASCADE deletes or updates them, SET NULL
//!   clears their key columns. Cascades go 15 levels deep, as MySQL.
//!
//! `SET FOREIGN_KEY_CHECKS = 0` (Session::no_fk_checks) turns all of this
//! off for a connection, as in MySQL: dumps load children before parents.

use std::sync::Arc;

use crate::ast::FkAction;
use crate::catalog::*;
use crate::eval::Ctx;
use crate::exec::{pk_bytes, row_key, Batch, Layered};
use crate::value::*;

const MAX_DEPTH: usize = 15;

/// A foreign key resolved against the catalog.
struct Link {
    child: Arc<TableDef>,
    name: String,
    cols: Vec<usize>,
    parent: Arc<TableDef>,
    ref_cols: Vec<usize>,
    on_delete: FkAction,
    on_update: FkAction,
}

impl Link {
    /// As MySQL's messages have it (applications read the names out of them).
    fn sql(&self) -> String {
        let name = |t: &TableDef| t.name.split_once('.').map_or(("", &*t.name), |x| x).1.to_string();
        let cols = |t: &TableDef, l: &[usize]| l.iter().map(|&c| format!("`{}`", t.columns[c].name)).collect::<Vec<_>>().join(", ");
        let (db, of) = (table_db(&self.child), table_db(&self.parent));
        let parent = if db == of { format!("`{}`", name(&self.parent)) } else { format!("`{}`.`{}`", of, name(&self.parent)) };
        let mut o = format!("`{}`.`{}`, CONSTRAINT `{}` FOREIGN KEY ({}) REFERENCES {} ({})", db, name(&self.child), self.name, cols(&self.child, &self.cols), parent, cols(&self.parent, &self.ref_cols));
        for (what, a) in [("DELETE", &self.on_delete), ("UPDATE", &self.on_update)] {
            if !matches!(a, FkAction::NoAction) {
                o += &format!(" ON {} {}", what, a.sql());
            }
        }
        o
    }
}

fn table_db(t: &TableDef) -> &str {
    t.name.split_once('.').map(|(d, _)| d).unwrap_or("")
}

/// The name of foreign key `i` of these: its own, else MySQL's
/// `<table>_ibfk_<n>`, n counting the unnamed ones only (a named key
/// before it takes no number).
pub fn fk_name(table: &str, fks: &[crate::ast::ForeignKey], i: usize) -> String {
    fks[i].name.clone().unwrap_or_else(|| format!("{}_ibfk_{}", table.rsplit('.').next().unwrap_or(""), fks[..=i].iter().filter(|f| f.name.is_none()).count()))
}

fn resolve(cat: &Catalog, child: &Arc<TableDef>, i: usize) -> Result<Link, String> {
    let fk = &child.foreign_keys[i];
    let name = fk_name(&child.name, &child.foreign_keys, i);
    let full = if fk.ref_table.contains('.') { fk.ref_table.clone() } else { format!("{}.{}", table_db(child), fk.ref_table) };
    let parent = if full.eq_ignore_ascii_case(&child.name) {
        child.clone()
    } else {
        // (Never a temporary table of its name.)
        cat.tables.get(&full)
            .or_else(|| cat.tables.iter().find(|(k, _)| k.eq_ignore_ascii_case(&full)).map(|(_, v)| v))
            .ok_or_else(|| format!("Failed to open the referenced table '{}' (foreign key {} of {})", fk.ref_table, name, child.name))?
            .clone()
    };
    let cols: Vec<usize> = fk.columns.iter().map(|c| child.column(c).ok_or_else(|| format!("Key column '{}' doesn't exist in table (foreign key {})", c, name))).collect::<Result<_, _>>()?;
    let ref_cols: Vec<usize> = fk.ref_columns.iter().map(|c| parent.column(c).ok_or_else(|| format!("Failed to add the foreign key constraint. Missing column '{}' for constraint '{}' in the referenced table '{}'", c, name, parent.name.rsplit('.').next().unwrap_or("")))).collect::<Result<_, _>>()?;
    if cols.len() != ref_cols.len() {
        return Err(format!("foreign key {} has {} columns but references {}", name, cols.len(), ref_cols.len()));
    }
    Ok(Link {
        child: child.clone(),
        name,
        cols,
        parent,
        ref_cols,
        on_delete: fk.on_delete.clone().unwrap_or(FkAction::NoAction),
        on_update: fk.on_update.clone().unwrap_or(FkAction::NoAction),
    })
}

/// The keys `t` declares. One that does not resolve (its table or a column
/// is missing: created with checks off) refuses the write rather than
/// letting rows through unchecked.
fn outgoing(cat: &Catalog, t: &Arc<TableDef>) -> Result<Vec<Link>, String> {
    (0..t.foreign_keys.len()).map(|i| resolve(cat, t, i)).collect()
}

/// CREATE TABLE with checks on: every key must resolve now, as MySQL, its
/// columns of types that go together (3780).
pub(crate) fn check_create(cat: &Catalog, t: &TableDef) -> Result<(), String> {
    outgoing(cat, &Arc::new(t.clone()))?.iter().try_for_each(fits)
}

/// MySQL's rule for the two sides of a key (P239): integers of one size and
/// sign, texts of one character set and collation (lengths may differ),
/// otherwise one type; a decimal's precision may differ. (Only at CREATE /
/// ALTER: a table made before keeps working.)
fn fits(l: &Link) -> Result<(), String> {
    for (&c, &p) in l.cols.iter().zip(&l.ref_cols) {
        let (a, b) = (&l.child.columns[c].kind, &l.parent.columns[p].kind);
        let ok = match (a, b) {
            (Kind::Int { bits: x, unsigned: u }, Kind::Int { bits: y, unsigned: v }) => x == y && u == v,
            (Kind::Text { mode: x, cs: u, members: None, .. }, Kind::Text { mode: y, cs: v, members: None, .. }) => x == y && u == v,
            (Kind::Dec { unsigned: u, .. }, Kind::Dec { unsigned: v, .. }) => u == v,
            (Kind::Float { single: x, .. }, Kind::Float { single: y, .. }) => x == y,
            (Kind::Bytes { .. }, Kind::Bytes { .. }) => true,
            (a, b) => a == b,
        };
        if !ok {
            return Err(format!("Referencing column '{}' and referenced column '{}' in foreign key constraint '{}' are incompatible.", l.child.columns[c].name, l.parent.columns[p].name, l.name));
        }
    }
    Ok(())
}

/// ALTER TABLE with checks on: keys in other tables that point at `t` must
/// still resolve against its new definition (a column they name may have
/// been dropped or renamed).
pub(crate) fn check_referrers(cat: &Catalog, t: &TableDef) -> Result<(), String> {
    for c in cat.tables.values() {
        if c.id == t.id {
            continue;
        }
        for i in 0..c.foreign_keys.len() {
            let fk = &c.foreign_keys[i];
            let full = if fk.ref_table.contains('.') { fk.ref_table.clone() } else { format!("{}.{}", table_db(c), fk.ref_table) };
            if full.eq_ignore_ascii_case(&t.name) {
                let l = resolve(cat, c, i).map_err(|e| format!("Cannot change table '{}': a foreign key of {} would break ({})", t.name, c.name, e))?;
                fits(&l)?;
            }
        }
    }
    Ok(())
}

/// Every column a foreign key refers to in `t` must be one of those kept.
pub(crate) fn needed_column(cat: &Catalog, t: &TableDef, kept: impl Fn(&str) -> bool) -> Result<(), String> {
    for l in incoming(cat, t) {
        if let Some(&c) = l.ref_cols.iter().find(|c| !kept(&t.columns[**c].name)) {
            return Err(format!("Cannot drop column '{}': needed in a foreign key constraint '{}' of table '{}'", t.columns[c].name, l.name, l.child.name.rsplit('.').next().unwrap_or("")));
        }
    }
    Ok(())
}

/// ... and with checks off too: what a key of another table refers to in
/// `old` is still there in `new`, of a type that goes with it (`before` and
/// `after`: the catalogs, `from`: the old column each new one is).
pub(crate) fn still_referred(before: &Catalog, after: &Catalog, (old, new): (&TableDef, &TableDef), from: &[Option<usize>]) -> Result<(), String> {
    needed_column(before, old, |c| old.column(c).is_none_or(|i| from.contains(&Some(i))))?;
    // An index has to lead to the rows a key refers to.
    let leads = |parts: &[crate::catalog::Part], cols: &[usize]| parts.len() >= cols.len() && parts.iter().zip(cols).all(|(p, c)| p.col == *c && p.prefix.is_none());
    let had = incoming(before, old);
    for l in incoming(after, new) {
        let Some(was) = had.iter().find(|w| w.child.id == l.child.id && w.name.eq_ignore_ascii_case(&l.name)) else { continue };
        if leads(&new.pk, &l.ref_cols) || new.indexes.iter().any(|x| !x.fulltext && leads(&x.parts, &l.ref_cols)) {
            continue;
        }
        // (Dropped, or left to a new column of the old one's name.)
        let gone = |n: &str| !new.indexes.iter().any(|x| x.name.eq_ignore_ascii_case(n));
        let led: Vec<&str> = old.indexes.iter().filter(|x| !x.fulltext && leads(&x.parts, &was.ref_cols)).map(|x| x.name.as_str()).collect();
        let of = if leads(&old.pk, &was.ref_cols) { Some("PRIMARY") } else { led.iter().find(|n| gone(n)).or(led.first()).copied() };
        if let Some(n) = of {
            return Err(format!("Cannot drop index '{}': needed in a foreign key constraint", n));
        }
    }
    // (Its own keys too, where what they refer to is there.)
    let table = Arc::new(new.clone());
    let own = (0..table.foreign_keys.len()).filter_map(|i| resolve(after, &table, i).ok()).collect::<Vec<_>>();
    // (Texts may change their character set and collation: with checks on
    // check_create and check_referrers ask, with checks off it is taken.)
    let texts = |l: &&Link| l.cols.iter().zip(&l.ref_cols).all(|(&c, &p)| matches!((&l.child.columns[c].kind, &l.parent.columns[p].kind), (Kind::Text { members: None, .. }, Kind::Text { members: None, .. })));
    incoming(after, new).iter().filter(|l| l.child.id != old.id).chain(&own).filter(|l| !texts(l)).try_for_each(fits)
}

/// Does a foreign key, of any table, refer to this column of `t`?
pub(crate) fn refers_to(cat: &Catalog, t: &TableDef, col: &str) -> bool {
    incoming(cat, t).iter().any(|l| l.ref_cols.iter().any(|&c| t.columns[c].name.eq_ignore_ascii_case(col)))
}

/// Other tables with a foreign key pointing at `t`.
pub(crate) fn referrers(cat: &Catalog, t: &TableDef) -> Vec<Arc<TableDef>> {
    cat.tables
        .values()
        .filter(|c| c.id != t.id)
        .filter(|c| {
            c.foreign_keys.iter().any(|fk| {
                let full = if fk.ref_table.contains('.') { fk.ref_table.clone() } else { format!("{}.{}", table_db(c), fk.ref_table) };
                full.eq_ignore_ascii_case(&t.name)
            })
        })
        .cloned()
        .collect()
}

/// DROP TABLE with checks on: refused while another table references it.
pub(crate) fn check_drop(cat: &Catalog, t: &TableDef, dropping: &[String]) -> Result<(), String> {
    for l in incoming(cat, t) {
        if l.child.id != t.id && !dropping.iter().any(|d| d.eq_ignore_ascii_case(&l.child.name)) {
            return Err(format!("Cannot drop table '{}' referenced by a foreign key constraint '{}' on table '{}'.", t.name, l.name, l.child.name));
        }
    }
    Ok(())
}

/// Whether two column kinds agree on which values are equal (text: the
/// same collation; numbers and times compare by value whatever the width).
fn same_equality(a: &Kind, b: &Kind) -> bool {
    match (a, b) {
        (Kind::Text { mode: x, .. }, Kind::Text { mode: y, .. }) => x == y,
        (Kind::Text { .. } | Kind::Bytes { .. } | Kind::Json, _) | (_, Kind::Text { .. } | Kind::Bytes { .. } | Kind::Json) => std::mem::discriminant(a) == std::mem::discriminant(b),
        _ => true,
    }
}

/// Equal under `k`'s rules (its collation): the key encodings agree.
fn equal_under(k: &Kind, a: &Value, b: &Value) -> bool {
    let (Ok(a), Ok(b)) = (a.clone().sought(k), b.clone().sought(k)) else { return false };
    let (mut x, mut y) = (Vec::new(), Vec::new());
    key_encode(&mut x, &a, k, None, false);
    key_encode(&mut y, &b, k, None, false);
    x == y
}

/// Keys in other tables (or this one) that point at `t`.
/// Tables with a foreign key to `t`.
pub(crate) fn children(cat: &Catalog, t: &TableDef) -> Vec<u32> {
    incoming(cat, t).iter().map(|l| l.child.id).collect()
}

/// (Every UPDATE and DELETE asks this, of each key of every table: a name that
/// is another one is passed over before anything is made of it.)
fn incoming(cat: &Catalog, t: &TableDef) -> Vec<Link> {
    // (If `t` is not in the catalog by its name, its name says nothing.)
    let named = cat.tables.get(&t.name).is_some_and(|x| x.id == t.id);
    let out = incoming_of(cat, t, |c, fk| !named || names(c, &fk.ref_table, &t.name));
    if crate::template::checking() {
        let of = |l: &[Link]| l.iter().map(|l| (l.child.id, l.name.clone(), l.cols.clone(), l.ref_cols.clone())).collect::<Vec<_>>();
        assert_eq!(of(&out), of(&incoming_of(cat, t, |_, _| true)), "keys that refer to {}", t.name);
    }
    out
}

fn incoming_of(cat: &Catalog, t: &TableDef, may: impl Fn(&TableDef, &crate::ast::ForeignKey) -> bool) -> Vec<Link> {
    let mut out = Vec::new();
    for c in cat.tables.values() {
        for (i, fk) in c.foreign_keys.iter().enumerate() {
            if !may(c, fk) {
                continue;
            }
            if let Ok(l) = resolve(cat, c, i) {
                if l.parent.id == t.id {
                    out.push(l);
                }
            }
        }
    }
    out
}

/// Is `to`, as a key of `child` has it, the table `full` (with its database)?
/// As `resolve` reads it.
fn names(child: &TableDef, to: &str, full: &str) -> bool {
    let (to, full) = (to.as_bytes(), full.as_bytes());
    let Some(at) = full.len().checked_sub(to.len()) else { return false };
    if !full[at..].eq_ignore_ascii_case(to) {
        return false;
    }
    if to.contains(&b'.') {
        return at == 0;
    }
    let db = table_db(child).as_bytes();
    at == db.len() + 1 && full[at - 1] == b'.' && full[..at - 1].eq_ignore_ascii_case(db)
}

/// Does foreign key `i` of `child` refer to a whole unique key? Then one
/// look finds the parent.
pub(crate) fn to_unique(cat: &Catalog, child: &Arc<TableDef>, i: usize) -> bool {
    let Ok(l) = resolve(cat, child, i) else { return false };
    let whole = |parts: &[Part]| parts.len() == l.ref_cols.len() && parts.iter().zip(&l.ref_cols).all(|(p, c)| p.col == *c && p.prefix.is_none());
    whole(&l.parent.pk) || l.parent.indexes.iter().any(|x| x.unique && whole(&x.parts))
}

/// Which name the referenced key has (information_schema).
pub fn referenced_key(t: &TableDef, cols: &[String]) -> String {
    let idx: Vec<Option<usize>> = cols.iter().map(|c| t.column(c)).collect();
    let same = |parts: &[Part]| parts.len() == idx.len() && parts.iter().zip(&idx).all(|(p, c)| Some(p.col) == *c);
    if same(&t.pk) {
        return "PRIMARY".into();
    }
    t.indexes.iter().find(|ix| ix.unique && same(&ix.parts)).or_else(|| t.indexes.iter().find(|ix| !ix.fulltext && ix.parts.len() >= idx.len() && ix.parts.iter().zip(&idx).all(|(p, c)| Some(p.col) == *c))).map(|ix| ix.name.clone()).unwrap_or_else(|| "PRIMARY".into())
}

/// Rows of `t` whose columns `cols` equal `vals` (via an index whose
/// leading parts are those columns when there is one, else a scan).
/// Equality is decided by `rule` (the referenced columns' kinds, so their
/// collation): an index of `t` narrows the search only where `t`'s column
/// agrees with it (review: a binary child index under a folded parent key
/// missed 'ABC' when looking for 'abc').
pub(crate) fn rows_with(t: &TableDef, cols: &[usize], vals: &[Value], rule: &[&Kind], rd: &dyn Reader, batch: &Batch, limit: usize) -> Result<Vec<(Vec<u8>, Vec<Value>)>, String> {
    let l = Layered { base: rd, batch };
    let mut out = Vec::new();
    let narrow = cols.iter().zip(rule).all(|(c, k)| same_equality(&t.columns[*c].kind, k));
    let exact: Option<Vec<Value>> = cols.iter().zip(vals).map(|(c, v)| v.clone().sought(&t.columns[*c].kind).ok()).collect();
    let exact = match exact {
        Some(e) => e,
        None if narrow => return Ok(out), // not representable in t: no row has it
        None => vals.to_vec(),
    };
    // The primary key itself.
    if narrow && t.pk.len() == cols.len() && t.pk.iter().zip(cols).all(|(p, c)| p.col == *c && p.prefix.is_none()) {
        let mut row = vec![Value::Null; t.columns.len()];
        for (c, v) in cols.iter().zip(&exact) {
            row[*c] = v.clone();
        }
        let pk = pk_bytes(t, &row);
        if let Some(b) = l.get(&row_key(t, &pk)) {
            out.push((pk, row_decode(&b, t.columns.len())?));
        }
        return Ok(out);
    }
    let matches = |row: &[Value]| cols.iter().zip(vals).zip(rule).all(|((c, v), k)| !row[*c].is_null() && equal_under(k, &row[*c], v));
    let ix = if narrow { t.indexes.iter().find(|ix| !ix.fulltext && ix.parts.len() >= cols.len() && ix.parts.iter().zip(cols).all(|(p, c)| p.col == *c && p.prefix.is_none())) } else { None };
    let (start, end, by_index) = match ix {
        Some(ix) => {
            let mut k = prefix(t.id, ix.id);
            for (p, v) in ix.parts.iter().zip(&exact) {
                key_encode(&mut k, v, &t.columns[p.col].kind, None, p.desc);
            }
            let e = prefix_end(&k);
            (k, e, Some(ix))
        }
        None => (prefix(t.id, 0), prefix(t.id, 1), None),
    };
    for (k, v) in merged_scan(rd, batch, &start, &end) {
        let (pk, row) = match by_index {
            None => (k[6..].to_vec(), row_decode(&v, t.columns.len())?),
            Some(ix) => {
                let pk = if v.is_empty() { entry_pk(t, ix, &k).ok_or("index entry is unreadable")? } else { v.clone() };
                let Some(b) = l.get(&row_key(t, &pk)) else { continue };
                (pk, row_decode(&b, t.columns.len())?)
            }
        };
        if matches(&row) {
            out.push((pk, row));
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

fn entry_pk(t: &TableDef, ix: &IdxDef, k: &[u8]) -> Option<Vec<u8>> {
    let mut at = 6;
    for p in &ix.parts {
        at += key_part_len(&k[at..], &t.columns[p.col].kind, p.desc)?;
    }
    Some(k[at..].to_vec())
}

/// Every live key in [start, end): the store under the batch.
pub(crate) fn merged_scan(rd: &dyn Reader, batch: &Batch, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut m: std::collections::BTreeMap<Vec<u8>, Vec<u8>> = std::collections::BTreeMap::new();
    let mut from = start.to_vec();
    loop {
        let page = rd.scan(&from, end, 1000);
        let full = page.len() == 1000;
        if let Some((k, _)) = page.last() {
            from = k.clone();
            from.push(0);
        }
        m.extend(page);
        if !full {
            break;
        }
    }
    for (k, v) in batch.changes.range(start.to_vec()..end.to_vec()) {
        match v {
            Some(v) => m.insert(k.clone(), v.clone()),
            None => m.remove(k),
        };
    }
    m.into_iter().collect()
}

/// A child row about to be written: each of its keys must find a parent.
/// `old`: the row it replaces (UPDATE), so unchanged keys are not checked.
pub(crate) fn check_child(cat: &Catalog, t: &Arc<TableDef>, row: &[Value], old: Option<&[Value]>, rd: &dyn Reader, batch: &Batch) -> Result<(), String> {
    for l in outgoing(cat, t)? {
        let vals: Vec<Value> = l.cols.iter().map(|c| row[*c].clone()).collect();
        if vals.iter().any(|v| v.is_null()) {
            continue;
        }
        let rule: Vec<&Kind> = l.ref_cols.iter().map(|c| &l.parent.columns[*c].kind).collect();
        if let Some(o) = old {
            if l.cols.iter().zip(&rule).all(|(c, k)| !o[*c].is_null() && equal_under(k, &o[*c], &row[*c])) {
                continue;
            }
        }
        // A row may be its own parent. An UPDATE looks for the parent among
        // the rows from before it, as MySQL: its own new values do not count
        // (`old` is replaced in `batch` already).
        let own = |r: &[Value]| l.parent.id == t.id && l.ref_cols.iter().zip(&vals).zip(&rule).all(|((c, v), k)| !r[*c].is_null() && equal_under(k, &r[*c], v));
        let itself = own(row);
        if itself && old.is_none_or(own) {
            continue;
        }
        let mut found = rows_with(&l.parent, &l.ref_cols, &vals, &rule, rd, batch, 2)?;
        if itself && old.is_some() {
            found.retain(|(_, r)| r.as_slice() != row);
        }
        if found.is_empty() {
            return Err(format!("Cannot add or update a child row: a foreign key constraint fails ({})", l.sql()));
        }
    }
    Ok(())
}

/// A parent row is going away (`new` None) or changing to `new`: apply each
/// referencing key's action to its children, writing into `batch`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parent_changes(cat: &Catalog, t: &TableDef, old: &[Value], new: Option<&[Value]>, rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx, depth: usize) -> Result<(), String> {
    apply(incoming(cat, t), cat, t, old, new, rd, batch, ctx, depth)
}

/// REPLACE takes `old` away for `new`: as a delete, but for the keys whose
/// values `new` holds too, to the byte. Their children keep their parent, as
/// in MySQL 9, whatever ON DELETE says.
#[allow(clippy::too_many_arguments)]
pub(crate) fn replaced(cat: &Catalog, t: &TableDef, old: &[Value], new: &[Value], rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx) -> Result<(), String> {
    let links = incoming(cat, t).into_iter().filter(|l| l.ref_cols.iter().any(|&c| old[c] != new[c])).collect();
    apply(links, cat, t, old, None, rd, batch, ctx, 0)
}

/// Rows of one table that go for `new` all at once, where they are each
/// other's parents: refused if one may not lose its parent, else how many go
/// by another's cascade (MySQL does not count those).
pub(crate) fn among_replaced(cat: &Catalog, t: &TableDef, olds: &[Vec<Value>], new: &[Value]) -> Result<usize, String> {
    let links: Vec<Link> = if olds.len() < 2 { Vec::new() } else { incoming(cat, t).into_iter().filter(|l| l.child.id == t.id).collect() };
    let mut taken = vec![false; olds.len()];
    for (i, old) in olds.iter().enumerate() {
        for l in links.iter().filter(|l| l.ref_cols.iter().any(|&c| old[c] != new[c])) {
            for (j, child) in olds.iter().enumerate().skip(i + 1) {
                if l.cols.iter().zip(&l.ref_cols).all(|(&c, &r)| !old[r].is_null() && !child[c].is_null() && equal_under(&t.columns[r].kind, &child[c], &old[r])) {
                    match l.on_delete {
                        FkAction::Cascade => taken[j] = true,
                        FkAction::SetNull => {}
                        _ if taken[j] => {}
                        _ => return Err(format!("Cannot delete or update a parent row: a foreign key constraint fails ({})", l.sql())),
                    }
                }
            }
        }
    }
    Ok(taken.iter().filter(|t| **t).count())
}

#[allow(clippy::too_many_arguments)]
fn apply(links: Vec<Link>, cat: &Catalog, t: &TableDef, old: &[Value], new: Option<&[Value]>, rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx, depth: usize) -> Result<(), String> {
    if links.is_empty() {
        return Ok(());
    }
    if depth >= MAX_DEPTH {
        return Err("Foreign key cascade delete/update exceeds max depth of 15".into());
    }
    for l in links {
        let before: Vec<Value> = l.ref_cols.iter().map(|c| old[*c].clone()).collect();
        if before.iter().any(|v| v.is_null()) {
            continue;
        }
        let rule: Vec<&Kind> = l.ref_cols.iter().map(|c| &l.parent.columns[*c].kind).collect();
        let after: Option<Vec<Value>> = new.map(|n| l.ref_cols.iter().map(|c| n[*c].clone()).collect());
        if let Some(a) = &after {
            if a.iter().zip(&before).zip(&rule).all(|((x, y), k)| !x.is_null() && equal_under(k, x, y)) {
                continue; // the referenced values did not change
            }
        }
        let action = if after.is_some() { &l.on_update } else { &l.on_delete };
        // (An UPDATE does not cascade within its own table, as in MySQL.)
        let restrict = matches!(action, FkAction::Restrict | FkAction::NoAction | FkAction::SetDefault) || new.is_some() && l.child.id == t.id;
        let own = l.child.id == t.id && l.cols.iter().zip(&before).zip(&rule).all(|((c, v), k)| !old[*c].is_null() && equal_under(k, &old[*c], v));
        if restrict && own {
            return Err(format!("Cannot delete or update a parent row: a foreign key constraint fails ({})", l.sql()));
        }
        let children = rows_with(&l.child, &l.cols, &before, &rule, rd, batch, if restrict { 2 } else { usize::MAX })?;
        // A row referencing itself, being deleted: not a child left behind.
        let children: Vec<_> = children.into_iter().filter(|(_, r)| !(l.child.id == t.id && new.is_none() && r.as_slice() == old)).collect();
        if children.is_empty() {
            continue;
        }
        if restrict {
            return Err(format!("Cannot delete or update a parent row: a foreign key constraint fails ({})", l.sql()));
        }
        if !cat.triggers.is_empty() {
            crate::fire::may_cascade(&l.child.name)?;
        }
        for (pk, row) in children {
            match (action, &after) {
                (FkAction::Cascade, None) => {
                    // (The row first: one whose children lead back to it goes once.)
                    crate::exec::remove_row(&l.child, &row_key(&l.child, &pk), rd, batch)?;
                    parent_changes(cat, &l.child, &row, None, rd, batch, ctx, depth + 1)?;
                }
                (FkAction::Cascade, Some(a)) => {
                    let mut n = row.clone();
                    for (c, v) in l.cols.iter().zip(a) {
                        n[*c] = v.clone().coerce(&l.child.columns[*c].kind)?;
                    }
                    rewrite_child(cat, &l.child, &pk, &row, n, &l.cols, rd, batch, ctx, depth)?;
                }
                (FkAction::SetNull, _) => {
                    let mut n = row.clone();
                    for c in &l.cols {
                        if !l.child.columns[*c].nullable {
                            return Err(format!("foreign key {} is ON ... SET NULL but column {} is NOT NULL", l.name, l.child.columns[*c].name));
                        }
                        n[*c] = Value::Null;
                    }
                    rewrite_child(cat, &l.child, &pk, &row, n, &l.cols, rd, batch, ctx, depth)?;
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn rewrite_child(cat: &Catalog, t: &Arc<TableDef>, pk: &[u8], old: &[Value], new: Vec<Value>, set: &[usize], rd: &dyn Reader, batch: &mut Batch, ctx: &mut Ctx, depth: usize) -> Result<(), String> {
    // The child may be a parent of others in turn.
    parent_changes(cat, t, old, Some(&new), rd, batch, ctx, depth + 1)?;
    // Row policies do not hold a cascade back (doc 06 3.2), but it may not
    // tell what is in a row that is not shown.
    match crate::query::rewrite_row(t, pk, old, new, set, &crate::policy::Gate::open(), rd, batch, ctx) {
        Err(e) if crate::policy::hides(cat, t) && e.starts_with("duplicate entry '") => Err(format!("duplicate entry '' for key '{}'", e.rsplit('\'').nth(1).filter(|_| !e.ends_with("primary key")).unwrap_or("PRIMARY"))),
        r => r.map(drop),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Db;

    /// A key's table is found by its name alone, however that is written, in
    /// its own database or another, and not one whose name only ends so.
    #[test]
    fn the_keys_that_refer_to_a_table() {
        let db = Db::new();
        for sql in ["CREATE TABLE p (id INT PRIMARY KEY)", "CREATE TABLE pp (id INT PRIMARY KEY)", "CREATE TABLE a (id INT PRIMARY KEY, x INT, FOREIGN KEY (x) REFERENCES p (id))", "CREATE TABLE b (id INT PRIMARY KEY, x INT, y INT, FOREIGN KEY (x) REFERENCES pp (id), FOREIGN KEY (y) REFERENCES P (id))",
            "CREATE TABLE own (id INT PRIMARY KEY, x INT, FOREIGN KEY (x) REFERENCES own (id))"] {
            db.ok(sql);
        }
        let mut cat = db.cat();
        let full = |n: &str| format!("{}.{n}", db.s.database);
        let of = |cat: &Catalog, t: &TableDef| incoming(cat, t).iter().map(|l| l.child.name.rsplit('.').next().unwrap().to_string()).collect::<Vec<_>>();
        // (From another database, by its whole name; and one of the same short name there.)
        let other = |n: &str, to: &str, id: u32| {
            let a = cat.tables[&full("a")].clone();
            let keys = a.foreign_keys.iter().map(|f| crate::ast::ForeignKey { ref_table: to.into(), ..f.clone() }).collect();
            Arc::new(TableDef { id, name: format!("other.{n}"), foreign_keys: keys, ..(*a).clone() })
        };
        let more = [other("far", &full("P"), 9001), other("near", "p", 9002), other("p", "nowhere", 9003)];
        more.into_iter().for_each(|t| drop(Arc::make_mut(&mut cat.tables).insert(t.name.clone(), t)));
        let p = cat.tables[&full("p")].clone();
        assert_eq!(of(&cat, &p), ["a", "b", "far"]);
        assert_eq!(of(&cat, &cat.tables[&full("pp")]), ["b"]);
        assert_eq!(of(&cat, &cat.tables["other.p"]), ["near"]);
        assert_eq!(of(&cat, &cat.tables[&full("own")]), ["own"]);
        assert!(of(&cat, &cat.tables[&full("a")]).is_empty());
        // By another name than the catalog has it: still by what it is.
        assert_eq!(of(&cat, &TableDef { name: full("renamed"), ..(*p).clone() }), ["a", "b", "far"]);
    }

    // (Answers of MySQL 9.7.4.)
    #[test]
    fn a_row_that_is_its_own_parent() {
        // (In which order the keys are named makes no difference.)
        for keys in ["UNIQUE KEY (a), KEY (b)", "UNIQUE KEY (b), UNIQUE KEY (a)"] {
            let d = Db::new();
            d.ok(&format!("CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, {}, FOREIGN KEY (b) REFERENCES t (a))", keys));
            d.ok("INSERT INTO t VALUES (1,1,1)");
            d.ok("INSERT INTO t SELECT 2, 2, 2");
            assert!(d.err("INSERT INTO t VALUES (4,4,5),(5,5,5)").starts_with("Cannot add or update a child row"), "{}", keys);
            for sql in ["DELETE FROM t WHERE id = 1", "UPDATE t SET a = 7 WHERE id = 1", "UPDATE t SET a = 7, b = 7 WHERE id = 1", "INSERT INTO t VALUES (1,1,1) ON DUPLICATE KEY UPDATE a = 7, b = 7"] {
                assert!(d.err(sql).starts_with("Cannot delete or update a parent row"), "{}: {}", keys, sql);
            }
            // What an UPDATE makes of the row is no parent for it yet.
            d.ok("UPDATE t SET b = NULL");
            for sql in ["UPDATE t SET a = 7, b = 7 WHERE id = 1", "INSERT INTO t VALUES (1,1,1) ON DUPLICATE KEY UPDATE a = 7, b = 7"] {
                assert!(d.err(sql).starts_with("Cannot add or update a child row"), "{}: {}", keys, sql);
            }
            d.ok("UPDATE t SET b = a");
            assert_eq!(d.q("SELECT * FROM t ORDER BY id"), "1|1|1, 2|2|2");
        }
    }

    #[test]
    fn a_row_that_is_its_own_parent_by_two_columns() {
        for keys in ["UNIQUE KEY (a, b), KEY (c, d)", "UNIQUE KEY (c, d), UNIQUE KEY (a, b)"] {
            let d = Db::new();
            d.ok(&format!("CREATE TABLE m (id INT PRIMARY KEY, a INT, b INT, c INT, d INT, {}, FOREIGN KEY (c, d) REFERENCES m (a, b) ON DELETE CASCADE)", keys));
            d.ok("INSERT INTO m VALUES (1,1,1,1,1),(2,2,2,9,NULL)");
            // (MySQL 9.7.4 stores this one, without a parent.)
            assert!(d.err("INSERT INTO m VALUES (3,3,3,3,4)").starts_with("Cannot add or update a child row"));
            d.ok("DELETE FROM m WHERE id = 1");
            assert_eq!(d.q("SELECT id FROM m"), "2");
        }
    }

    /// The cascade of a key that changes leads back to the row replaced.
    #[test]
    fn a_replace_keeps_its_children_when_a_cascade_comes_back_to_it() {
        for rule in ["ON DELETE CASCADE", "ON DELETE SET NULL", ""] {
            let d = Db::new();
            d.ok("CREATE TABLE cust (id INT PRIMARY KEY, code INT, addr INT, UNIQUE KEY (code))");
            d.ok("CREATE TABLE addr (id INT PRIMARY KEY, code INT, FOREIGN KEY (code) REFERENCES cust (code) ON DELETE CASCADE)");
            d.ok(&format!("CREATE TABLE ord (id INT PRIMARY KEY, cust INT, FOREIGN KEY (cust) REFERENCES cust (id) {rule})"));
            d.ok("INSERT INTO cust VALUES (1,100,NULL)");
            d.ok("INSERT INTO addr VALUES (7,100)");
            d.ok("ALTER TABLE cust ADD FOREIGN KEY (addr) REFERENCES addr (id) ON DELETE CASCADE");
            d.ok("UPDATE cust SET addr = 7");
            d.ok("INSERT INTO ord VALUES (1,1),(2,1)");
            assert_eq!(d.ok("REPLACE INTO cust VALUES (1,200,NULL)").affected, 2);
            assert_eq!(d.q("SELECT * FROM ord"), "1|1, 2|1", "{rule}");
            assert_eq!(d.q("SELECT * FROM cust"), "1|200|NULL");
            assert_eq!(d.q("SELECT * FROM addr"), "");
        }
        let d = Db::new();
        d.ok("CREATE TABLE one (id INT PRIMARY KEY, code INT, up INT, top INT, UNIQUE KEY (code), FOREIGN KEY (up) REFERENCES one (code) ON DELETE CASCADE, FOREIGN KEY (top) REFERENCES one (id) ON DELETE CASCADE)");
        d.ok("INSERT INTO one VALUES (1,100,NULL,NULL),(2,20,100,NULL),(3,30,NULL,1)");
        d.ok("UPDATE one SET up = 20 WHERE id = 1");
        d.ok("REPLACE INTO one VALUES (1,200,NULL,NULL)");
        assert_eq!(d.q("SELECT * FROM one ORDER BY id"), "1|200|NULL|NULL, 3|30|NULL|1");
    }

    /// Two rows go for the new one, the second also by the cascade of the first.
    #[test]
    fn a_replace_of_two_rows_keeps_the_children_of_both() {
        for rule in ["ON DELETE CASCADE", "ON DELETE SET NULL", ""] {
            for own in ["ON DELETE CASCADE", "ON DELETE SET NULL", ""] {
                let d = Db::new();
                d.ok(&format!("CREATE TABLE t (id INT PRIMARY KEY, a INT, c INT, UNIQUE KEY (a), FOREIGN KEY (c) REFERENCES t (a) {own})"));
                d.ok(&format!("CREATE TABLE k (id INT PRIMARY KEY, a INT, FOREIGN KEY (a) REFERENCES t (a) {rule})"));
                d.ok("INSERT INTO t VALUES (1,1,NULL),(5,5,1)");
                d.ok("INSERT INTO k VALUES (1,5),(2,5)");
                if own.is_empty() {
                    assert!(d.err("REPLACE INTO t VALUES (1,5,NULL)").starts_with("Cannot delete or update a parent row"), "{rule}");
                    assert_eq!(d.q("SELECT * FROM t"), "1|1|NULL, 5|5|1", "{rule}");
                } else {
                    let n = d.ok("REPLACE INTO t VALUES (1,5,NULL)").affected;
                    assert_eq!(n, if own.ends_with("NULL") { 3 } else { 2 }, "{rule} {own}");
                    assert_eq!(d.q("SELECT * FROM t"), "1|5|NULL", "{rule} {own}");
                }
                assert_eq!(d.q("SELECT * FROM k"), "1|5, 2|5", "{rule} {own}");
            }
        }
    }

    #[test]
    fn a_replace_keeps_the_children_of_a_parent_that_stays() {
        let d = Db::new();
        d.ok("CREATE TABLE own (id INT PRIMARY KEY, up INT, x INT, FOREIGN KEY (up) REFERENCES own (id))");
        d.ok("INSERT INTO own VALUES (1,1,1),(2,1,2)");
        assert_eq!(d.ok("REPLACE INTO own VALUES (1,1,5)").affected, 2);
        assert_eq!(d.ok("REPLACE INTO own VALUES (1,1,5)").affected, 2);
        assert!(d.err("REPLACE INTO own VALUES (1,9,5)").starts_with("Cannot add or update a child row"));
        assert_eq!(d.q("SELECT * FROM own ORDER BY id"), "1|1|5, 2|1|2");
        for (action, by_a) in [("", false), ("ON DELETE CASCADE", false), ("ON DELETE SET NULL", false), ("", true), ("ON DELETE CASCADE", true), ("ON DELETE SET NULL", true)] {
            let d = Db::new();
            d.ok("CREATE TABLE p (id INT PRIMARY KEY, a VARCHAR(5), x INT, UNIQUE KEY (a))");
            d.ok(&match by_a {
                false => format!("CREATE TABLE c (id INT PRIMARY KEY, r INT, FOREIGN KEY (r) REFERENCES p (id) {})", action),
                true => format!("CREATE TABLE c (id INT PRIMARY KEY, r VARCHAR(5), FOREIGN KEY (r) REFERENCES p (a) {})", action),
            });
            d.ok("INSERT INTO p VALUES (1,'1',1),(2,'2',2)");
            d.ok("INSERT INTO c VALUES (1,1)");
            d.ok("REPLACE INTO p VALUES (3,'3',3),(1,'1',7)");
            d.ok(if by_a { "REPLACE INTO p VALUES (9,'1',8)" } else { "REPLACE INTO p VALUES (1,NULL,8)" });
            assert_eq!(d.q("SELECT * FROM c"), "1|1", "{} {}", action, by_a);
            // Another key value: what ON DELETE says.
            let sql = if by_a { "REPLACE INTO p VALUES (9,'5',8)" } else { "REPLACE INTO p VALUES (8,'1',8),(1,'8',8),(4,'8',8)" };
            match action {
                "" => assert!(d.err(sql).starts_with("Cannot delete or update a parent row"), "{}", by_a),
                _ => {
                    d.ok(sql);
                    assert_eq!(d.q("SELECT * FROM c"), if action.ends_with("NULL") { "1|NULL" } else { "" }, "{} {}", action, by_a);
                }
            }
        }
    }

    #[test]
    fn rows_that_are_each_others_parent_go_by_a_cascade() {
        for (sql, left) in [("DELETE FROM t WHERE id = 1", ""), ("DELETE FROM t", ""), ("REPLACE INTO t VALUES (1,7,7)", "1|7|7")] {
            let d = Db::new();
            d.ok("CREATE TABLE t (id INT PRIMARY KEY, a INT UNIQUE, b INT, FOREIGN KEY (b) REFERENCES t (a) ON DELETE CASCADE)");
            d.ok("INSERT INTO t VALUES (1,1,NULL),(2,2,1)");
            d.ok("UPDATE t SET b = 2 WHERE id = 1");
            assert_eq!(d.ok(sql).affected, if sql.starts_with("REPLACE") { 2 } else { 1 }, "{}", sql);
            assert_eq!(d.q("SELECT * FROM t"), left, "{}", sql);
        }
    }
}
