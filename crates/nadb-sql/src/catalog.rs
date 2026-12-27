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
    pub checks: usize,
    pub comment: Option<String>,
    pub auto_increment_start: Option<u64>,
}

fn default_collation(charset: &str) -> String {
    match charset.to_ascii_lowercase().as_str() {
        "utf8mb4" => "utf8mb4_0900_ai_ci".into(),
        "utf8" | "utf8mb3" => "utf8mb3_general_ci".into(),
        "binary" => "binary".into(),
        "ascii" => "ascii_general_ci".into(),
        other => format!("{}_general_ci", other),
    }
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
                nullable: c.nullable(),
                default: c.default.clone(),
                generated: c.generated.clone(),
                on_update_now: c.on_update.is_some(),
                auto_increment: c.auto_increment,
            });
        }
        let col = |n: &str| columns.iter().position(|c| c.name.eq_ignore_ascii_case(n)).ok_or(format!("index names unknown column {}", n));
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
        let pk = pk.ok_or("tables without a primary key are not supported yet")?;
        if pk.iter().any(|p| p.prefix.is_some()) {
            return Err("primary keys on a column prefix are not supported".into());
        }
        let mut columns = columns;
        for p in &pk {
            columns[p.col].nullable = false; // primary key columns are NOT NULL
        }
        Ok(TableDef {
            id,
            name: full_name.to_string(),
            columns,
            pk,
            indexes,
            foreign_keys: ct.foreign_keys.clone(),
            checks: ct.checks.len(),
            comment: ct.option("COMMENT").map(String::from),
            auto_increment_start: ct.option("AUTO_INCREMENT").and_then(|v| v.parse().ok()),
        })
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))
    }
    pub fn auto_inc_column(&self) -> Option<usize> {
        self.columns.iter().position(|c| c.auto_increment)
    }
}

/// Everything a reader of the engine needs: point gets and ordered range scans.
pub trait Reader {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>>;
    /// Keys in [start, end), at most `limit`.
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)>;
}

#[derive(Default, Clone)]
pub struct Catalog {
    pub tables: BTreeMap<String, Arc<TableDef>>,
    /// The CREATE TABLE each table was made with (SHOW CREATE TABLE).
    pub create_sql: BTreeMap<String, String>,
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
        Ok(cat)
    }

    pub fn get(&self, name: &str) -> Option<&Arc<TableDef>> {
        self.tables.get(name)
    }
}
