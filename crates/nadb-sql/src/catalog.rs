//! Table definitions and key layout (doc 08 §3).
//!
//! key = table id (u32 BE) + index id (u16 BE) + ...
//! table 0 is the catalog: 'T' + name → (id, CREATE TABLE text),
//! 'N' → next table id, 'A' + id → auto-increment counter.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ast::{self, CreateTable, Expr, IndexKind, Stmt};
use crate::value::{Kind, TextMode};

pub fn prefix(table: u32, index: u16) -> Vec<u8> {
    let mut k = table.to_be_bytes().to_vec();
    k.extend_from_slice(&index.to_be_bytes());
    k
}

pub fn catalog_table_key(name: &str) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'T');
    k.extend_from_slice(name.as_bytes());
    k
}
pub fn catalog_next_id_key() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'N');
    k
}
pub fn catalog_autoinc_key(table: u32) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'A');
    k.extend_from_slice(&table.to_be_bytes());
    k
}

/// A table id whose rows are to be cleared (TRUNCATE, DROP): how far that
/// is, as the next key; empty: from the start.
pub fn catalog_dropped_key(table: u32) -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'G');
    k.extend_from_slice(&table.to_be_bytes());
    k
}

/// A table that an ALTER TABLE is copying, a chunk at a time, into a new
/// id (alter::step): the copy's state. One for each table's id.
pub fn catalog_altering_key(table: u32) -> Vec<u8> {
    let mut k = catalog_altering_prefix();
    k.extend_from_slice(&table.to_be_bytes());
    k
}

pub fn catalog_altering_prefix() -> Vec<u8> {
    let mut k = prefix(0, 0);
    k.push(b'L');
    k
}

/// The name of the hidden row id of a table without a primary key: no
/// statement can name it.
pub const HIDDEN_ROW: &str = "\u{0}row";

/// Smallest key above every key that starts with `p`.
pub fn prefix_end(p: &[u8]) -> Vec<u8> {
    let mut e = p.to_vec();
    while let Some(last) = e.pop() {
        if last < 0xff {
            e.push(last + 1);
            return e;
        }
    }
    vec![0xff; p.len() + 1]
}

#[derive(Clone, Debug)]
pub struct ColDef {
    pub name: String,
    pub kind: Kind,
    /// A TIMESTAMP: stored in UTC, shown in the session's time (zone.rs).
    pub stamp: bool,
    pub nullable: bool,
    pub default: Option<ast::Default>,
    pub generated: Option<(Expr, bool)>,
    pub on_update_now: bool,
    pub auto_increment: bool,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub col: usize,
    pub prefix: Option<u32>,
    pub desc: bool,
}

#[derive(Clone, Debug)]
pub struct IdxDef {
    pub id: u16,
    pub name: String,
    pub unique: bool,
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug)]
pub struct TableDef {
    pub id: u32,
    /// "database.table"
    pub name: String,
    pub columns: Vec<ColDef>,
    pub pk: Vec<Part>,
    pub indexes: Vec<IdxDef>,
    pub foreign_keys: Vec<ast::ForeignKey>,
    /// CHECK constraints, in the order they are asked (checks.rs).
    pub checks: Vec<crate::checks::CheckDef>,
    pub comment: Option<String>,
    pub auto_increment_start: Option<u64>,
}

pub(crate) fn default_collation(charset: &str) -> String {
    match charset.to_ascii_lowercase().as_str() {
        "utf8mb4" => "utf8mb4_0900_ai_ci".into(),
        "utf8" | "utf8mb3" => "utf8mb3_general_ci".into(),
        "binary" => "binary".into(),
        "ascii" => "ascii_general_ci".into(),
        // (MySQL's default for latin1.)
        "latin1" => "latin1_swedish_ci".into(),
        other => format!("{}_general_ci", other),
    }
}

/// Generated columns and DEFAULT expressions cannot hold a subquery (MySQL
/// refuses them at CREATE / ALTER: 3102, 3769; for CHECK see checks.rs).
/// Review of 146589d: they were accepted and every INSERT then failed.
pub fn check_column_exprs(ct: &CreateTable) -> Result<(), String> {
    // A bit for each member, in 64 (review of 80e1ed8: 65 were taken, and
    // reading the 65th as a number overflowed).
    if let Some(c) = ct.columns.iter().find(|c| c.ty.base == crate::ast::Base::Set && c.ty.members.len() > 64) {
        return Err(format!("Too many strings for column {} and SET", c.name));
    }
    let own = ct.columns.iter().flat_map(|c| c.generated.as_ref().map(|g| &g.0).into_iter().chain(match &c.default {
        Some(ast::Default::Expr(e)) => Some(e),
        _ => None,
    }));
    let mut why = None;
    own.chain(ct.checks.iter().map(|c| &c.expr)).for_each(|e| {
        crate::query::walk(e, &mut |x| {
            if let Expr::Func(n, _) = x {
                why = why.take().or_else(|| crate::funcs::unknown(n));
            }
        })
    });
    if let Some(e) = why {
        return Err(e);
    }
    for c in &ct.columns {
        if c.generated.as_ref().is_some_and(|(e, _)| crate::query::has_subquery(e)) {
            return Err(format!("Expression of generated column '{}' contains a disallowed function.", c.name));
        }
        if let Some(f) = c.generated.as_ref().and_then(|(e, _)| crate::checks::disallowed(e, false)) {
            return Err(format!("Expression of generated column '{}' contains a disallowed function: {}.", c.name, f));
        }
        if let Some(ast::Default::Expr(e)) = &c.default {
            if crate::query::has_subquery(e) {
                return Err(format!("Default value expression of column '{}' contains a disallowed function.", c.name));
            }
            if let Some(f) = crate::checks::disallowed(e, true) {
                return Err(format!("Default value expression of column '{}' contains a disallowed function: {}.", c.name, f));
            }
        }
    }
    Ok(())
}

impl TableDef {
    /// Fingerprint of the definition: columns, types, keys, indexes,
    /// defaults, generated columns, foreign keys; not the table id. Two
    /// tables built from equivalent CREATE TABLEs have the same one.
    pub fn shape(&self) -> String {
        let mut d = self.clone();
        d.id = 0;
        d.name = d.name.to_ascii_lowercase();
        format!("{:016x}", crate::canon::row_hash(format!("{:?}", d).as_bytes()))
    }

    pub fn new(ct: &CreateTable, id: u32, full_name: &str) -> Result<TableDef, String> {
        let table_coll = ct
            .option("COLLATE")
            .or(ct.option("DEFAULT COLLATE"))
            .map(String::from)
            .unwrap_or_else(|| default_collation(ct.option("DEFAULT CHARSET").unwrap_or("utf8mb4")));
        let mut columns = Vec::new();
        for c in &ct.columns {
            let coll = c.collate.clone().unwrap_or_else(|| c.charset.as_deref().map(default_collation).unwrap_or_else(|| table_coll.clone()));
            columns.push(ColDef {
                name: c.name.clone(),
                kind: Kind::from_type(&c.ty, TextMode::from_collation(&coll)),
                stamp: c.ty.base == ast::Base::Timestamp,
                nullable: c.nullable(),
                default: c.default.clone(),
                generated: c.generated.clone(),
                on_update_now: c.on_update.is_some(),
                auto_increment: c.auto_increment,
            });
        }
        let col = |n: &str| columns.iter().position(|c| c.name.eq_ignore_ascii_case(n)).ok_or(format!("Key column '{}' doesn't exist in table", n));
        let parts = |ix: &ast::Index| -> Result<Vec<Part>, String> {
            ix.parts
                .iter()
                .map(|p| match &p.column {
                    Some(n) => Ok(Part { col: col(n)?, prefix: p.prefix, desc: p.desc }),
                    None => Err("indexes on expressions are not supported yet".to_string()),
                })
                .collect()
        };
        let mut pk = None;
        let mut indexes = Vec::new();
        for ix in &ct.indexes {
            match ix.kind {
                IndexKind::Primary => pk = Some(parts(ix)?),
                IndexKind::Unique | IndexKind::Plain => {
                    let id = indexes.len() as u16 + 1;
                    // Unnamed: MySQL's name, the first column (then _2, _3...).
                    let name = ix.name.clone().unwrap_or_else(|| {
                        let base = ix.parts.first().and_then(|p| p.column.clone()).unwrap_or_else(|| format!("index_{}", id));
                        let mut n = base.clone();
                        let mut k = 2;
                        while indexes.iter().any(|d: &IdxDef| d.name.eq_ignore_ascii_case(&n)) || ct.indexes.iter().any(|o| o.name.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&n))) {
                            n = format!("{}_{}", base, k);
                            k += 1;
                        }
                        n
                    });
                    indexes.push(IdxDef { id, name, unique: ix.kind == IndexKind::Unique, parts: parts(ix)? });
                }
                IndexKind::Fulltext | IndexKind::Spatial => return Err("FULLTEXT / SPATIAL indexes are not supported".into()),
            }
        }
        for (i, c) in ct.columns.iter().enumerate() {
            if c.inline_primary && pk.is_none() {
                pk = Some(vec![Part { col: i, prefix: None, desc: false }]);
            }
            if c.inline_unique {
                let id = indexes.len() as u16 + 1;
                indexes.push(IdxDef { id, name: c.name.clone(), unique: true, parts: vec![Part { col: i, prefix: None, desc: false }] });
            }
        }
        // A table without a primary key: its rows are keyed by a hidden
        // last column (as InnoDB's row id), given at INSERT (hidden_row_id)
        // and never shown (M5.3).
        let mut columns = columns;
        let pk = match pk {
            Some(pk) => pk,
            None => {
                columns.push(ColDef { name: HIDDEN_ROW.into(), kind: Kind::Bytes { max: Some(64), fixed: false }, stamp: false, nullable: false, default: None, generated: None, on_update_now: false, auto_increment: false });
                vec![Part { col: columns.len() - 1, prefix: None, desc: false }]
            }
        };
        if pk.iter().any(|p| p.prefix.is_some()) {
            return Err("primary keys on a column prefix are not supported".into());
        }
        for p in &pk {
            columns[p.col].nullable = false; // primary key columns are NOT NULL
        }
        let mut t = TableDef {
            id,
            name: full_name.to_string(),
            columns,
            pk,
            indexes,
            foreign_keys: ct.foreign_keys.clone(),
            checks: Vec::new(),
            comment: ct.option("COMMENT").map(String::from),
            auto_increment_start: ct.option("AUTO_INCREMENT").and_then(|v| v.parse().ok()),
        };
        t.checks = crate::checks::defs(ct, &t);
        Ok(t)
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))
    }
    /// Has the table no primary key of its own (its last column is the
    /// hidden row id)?
    pub fn hidden_key(&self) -> bool {
        self.columns.last().is_some_and(|c| c.name == HIDDEN_ROW)
    }
    /// The columns a user sees: all but a hidden row id.
    pub fn shown(&self) -> &[ColDef] {
        &self.columns[..self.columns.len() - self.hidden_key() as usize]
    }
    pub fn auto_inc_column(&self) -> Option<usize> {
        self.columns.iter().position(|c| c.auto_increment)
    }
}

/// Everything a reader of the engine needs: point gets and ordered range scans.
/// Shows a function one thread's share of the rows, each with its place in
/// the whole; the function gives false to stop all threads.
pub type ParRows<'a> = dyn FnMut(&mut dyn FnMut(u64, &[u8], &[u8]) -> bool) + 'a;
/// What each thread of a parallel read does.
pub type ParWork<'a> = dyn Fn(&mut ParRows) + Sync + 'a;

/// What a page of a long read holds at most, and the row that reaches it:
/// 730 rows of up to 4 MiB in one page took all memory (P187).
pub const PAGE_BYTES: usize = 1 << 20;

pub trait Reader {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>>;
    /// Keys in [start, end), at most `limit`.
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)>;
    /// The last `limit` keys in [start, end), last first. Readers over a
    /// store walk backwards; others read the range and keep its end.
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut keep = std::collections::VecDeque::new();
        let mut from = start.to_vec();
        loop {
            let page = self.scan(&from, end, 4096);
            let more = page.len() == 4096;
            for kv in page {
                keep.push_back(kv);
                if keep.len() > limit {
                    keep.pop_front();
                }
            }
            match keep.back() {
                Some((k, _)) if more => {
                    from = k.clone();
                    from.push(0);
                }
                _ => return keep.into_iter().rev().collect(),
            }
        }
    }
    /// `scan`, or `scan_rev` if `back`, for reading on page by page: ends at
    /// PAGE_BYTES too; and may there be more? Readers that cannot stop at a
    /// size read few rows at a time backwards.
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let limit = if back { limit.min(16) } else { limit };
        let page = if back { self.scan_rev(start, end, limit) } else { self.scan(start, end, limit) };
        let more = page.len() == limit;
        (page, more)
    }
    /// Show `f` every key and value in [start, end), in order, until it
    /// returns false. Readers over a store lend the rows where they lie.
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        visit_by_scan(self, start, end, f)
    }
    /// `visit` of the rows whose value passes `keep`; a store may test a long
    /// range on several threads.
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.visit(start, end, &mut |k, v| !keep(v) || f(k, v))
    }
    /// Read a long range on several threads (nadb-store `View::parallel`);
    /// false, having done nothing, if this reader or range is not for that.
    fn parallel(&self, _start: &[u8], _end: &[u8], _work: &ParWork) -> bool {
        false
    }
    /// How many keys are in [start, end). Readers over a store walk the
    /// keys; others page through `scan` (so overlays see their own writes
    /// and record what they read).
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        count_by_scan(self, start, end)
    }
}

/// `Reader::visit` by pages of `scan`.
pub fn visit_by_scan<R: Reader + ?Sized>(r: &R, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
    let mut from = start.to_vec();
    loop {
        let (page, more) = r.scan_page(&from, end, 1000, false);
        if !page.iter().all(|(k, v)| f(k, v)) || !more {
            return;
        }
        let Some((k, _)) = page.last() else { return };
        from.clone_from(k);
        from.push(0);
    }
}

/// `Reader::count` by pages of `scan`.
pub fn count_by_scan<R: Reader + ?Sized>(r: &R, start: &[u8], end: &[u8]) -> usize {
    let mut from = start.to_vec();
    let mut n = 0;
    loop {
        let (page, more) = r.scan_page(&from, end, 4096, false);
        n += page.len();
        match page.last() {
            Some((k, _)) if more => {
                from = k.clone();
                from.push(0);
            }
            _ => return n,
        }
    }
}

/// Key range a whole-table count walks: every row has exactly one entry in
/// every index (doc 08 §3), so the narrowest index gives the exact count
/// with the fewest bytes read, as MySQL counts by its smallest index. The
/// rows when there is none.
pub fn count_range(t: &TableDef) -> (Vec<u8>, Vec<u8>) {
    let width = |k: &Kind| -> u64 {
        match k {
            Kind::Int { bits, .. } => *bits as u64 / 8 + 1,
            Kind::Bit { .. } | Kind::Year => 9,
            Kind::Dec { .. } | Kind::Float { .. } => 17,
            Kind::Date | Kind::Time { .. } | Kind::DateTime { .. } => 27,
            Kind::Text { max_chars: Some(n), .. } => (*n as u64).min(255) + 2,
            _ => 300,
        }
    };
    let pk: u64 = t.pk.iter().map(|p| width(&t.columns[p.col].kind)).sum();
    // A row carries every column; an index entry its parts plus the primary key.
    let row: u64 = pk + t.columns.iter().map(|c| width(&c.kind)).sum::<u64>();
    let best = t
        .indexes
        .iter()
        .map(|ix| (ix.parts.iter().map(|p| width(&t.columns[p.col].kind)).sum::<u64>() + pk, ix.id))
        .filter(|(w, _)| *w < row)
        .min();
    let ix = best.map_or(0, |(_, id)| id);
    let from = prefix(t.id, ix);
    let end = prefix_end(&from);
    (from, end)
}

#[derive(Default, Clone)]
pub struct Catalog {
    pub tables: BTreeMap<String, Arc<TableDef>>,
    /// The CREATE TABLE each table was made with (SHOW CREATE TABLE).
    pub create_sql: BTreeMap<String, String>,
    pub views: BTreeMap<String, Arc<crate::views::View>>,
    /// The backup whose restore is not finished (load.rs): then nothing
    /// else of the catalog is read, and every statement is refused.
    pub unfinished: Option<String>,
}

impl Catalog {
    pub fn load(rd: &dyn Reader) -> Result<Catalog, String> {
        let start = {
            let mut k = prefix(0, 0);
            k.push(b'T');
            k
        };
        let end = prefix_end(&start);
        let mut cat = Catalog::default();
        if let Some(id) = rd.get(&crate::load::mark_key()) {
            cat.unfinished = Some(String::from_utf8_lossy(&id).into_owned());
            return Ok(cat);
        }
        let mut from = start.clone();
        loop {
            let page = rd.scan(&from, &end, 1000);
            for (k, v) in &page {
                let name = String::from_utf8_lossy(&k[start.len()..]).into_owned();
                if v.len() < 4 {
                    return Err(format!("catalog entry for {} is corrupt", name));
                }
                let id = u32::from_be_bytes(v[..4].try_into().unwrap());
                let sql = String::from_utf8_lossy(&v[4..]);
                let parsed = crate::parse_script(&sql).map_err(|e| format!("catalog entry for {}: {}", name, e))?;
                let Some(Stmt::CreateTable(ct)) = parsed.into_iter().next().map(|p| p.stmt) else {
                    return Err(format!("catalog entry for {} is not a CREATE TABLE", name));
                };
                cat.tables.insert(name.clone(), Arc::new(TableDef::new(&ct, id, &name)?));
                cat.create_sql.insert(name.clone(), sql.trim().to_string());
            }
            match page.last() {
                Some((k, _)) if page.len() == 1000 => {
                    from = k.clone();
                    from.push(0);
                }
                _ => break,
            }
        }
        cat.views = crate::views::load(rd)?;
        Ok(cat)
    }

    pub fn get(&self, name: &str) -> Option<&Arc<TableDef>> {
        self.tables.get(name)
    }
}
