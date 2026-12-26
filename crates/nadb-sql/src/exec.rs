//! Statement execution on the Peacekeeper (doc 08 §4): a statement reads
//! the current state and produces a change batch; replicas only apply batches.

use std::collections::BTreeMap;

use crate::ast::{self, Default as Dflt, Expr, Stmt};
use crate::catalog::*;
use crate::eval::{eval, lit_value, Ctx};
use crate::value::{key_encode, row_decode, row_encode, Kind, Value};

/// Ordered puts (Some) and deletes (None); a later write to a key wins.
#[derive(Default, Debug, Clone)]
pub struct Batch {
    pub changes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
}

impl Batch {
    pub const TAG: u8 = 3;

    pub fn put(&mut self, k: Vec<u8>, v: Vec<u8>) {
        self.changes.insert(k, Some(v));
    }
    pub fn del(&mut self, k: Vec<u8>) {
        self.changes.insert(k, None);
    }
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
    pub fn touches_catalog(&self) -> bool {
        self.changes.keys().next().is_some_and(|k| k.starts_with(&[0, 0, 0, 0]))
    }

    /// Log payload: tag, count, then (key, flag, value).
    pub fn encode(&self) -> Vec<u8> {
        let mut o = vec![Self::TAG];
        o.extend_from_slice(&(self.changes.len() as u32).to_le_bytes());
        for (k, v) in &self.changes {
            o.extend_from_slice(&(k.len() as u32).to_le_bytes());
            o.extend_from_slice(k);
            match v {
                Some(v) => {
                    o.push(1);
                    o.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    o.extend_from_slice(v);
                }
                None => o.push(0),
            }
        }
        o
    }

    pub fn decode(b: &[u8]) -> Result<Batch, String> {
        let bad = || "corrupt change batch".to_string();
        if b.first() != Some(&Self::TAG) || b.len() < 5 {
            return Err(bad());
        }
        let n = u32::from_le_bytes(b[1..5].try_into().unwrap()) as usize;
        let mut p = 5;
        let mut take = |k: usize| -> Result<&[u8], String> {
            if p + k > b.len() {
                return Err(bad());
            }
            let s = &b[p..p + k];
            p += k;
            Ok(s)
        };
        let mut batch = Batch::default();
        for _ in 0..n {
            let kl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
            let k = take(kl)?.to_vec();
            let v = match take(1)?[0] {
                0 => None,
                1 => {
                    let vl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                    Some(take(vl)?.to_vec())
                }
                _ => return Err(bad()),
            };
            batch.changes.insert(k, v);
        }
        Ok(batch)
    }
}

/// Reads see the statement's own writes first.
struct Layered<'a> {
    base: &'a dyn Reader,
    batch: &'a Batch,
}

impl Layered<'_> {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        match self.batch.changes.get(k) {
            Some(v) => v.clone(),
            None => self.base.get(k),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Outcome {
    pub affected: u64,
    pub last_insert_id: u64,
    pub note: Option<String>,
}

pub struct Session {
    /// Database that unqualified table names belong to.
    pub database: String,
}

fn qualify(s: &Session, name: &str) -> String {
    if name.contains('.') {
        name.to_string()
    } else {
        format!("{}.{}", s.database, name)
    }
}

fn pk_bytes(t: &TableDef, vals: &[Value]) -> Vec<u8> {
    let mut o = Vec::new();
    for p in &t.pk {
        key_encode(&mut o, &vals[p.col], &t.columns[p.col].kind, None, p.desc);
    }
    o
}

fn row_key(t: &TableDef, pk: &[u8]) -> Vec<u8> {
    let mut k = prefix(t.id, 0);
    k.extend_from_slice(pk);
    k
}

/// (key, value, enforce uniqueness)
fn index_entry(t: &TableDef, ix: &IdxDef, vals: &[Value], pk: &[u8]) -> (Vec<u8>, Vec<u8>, bool) {
    let mut k = prefix(t.id, ix.id);
    let mut any_null = false;
    for p in &ix.parts {
        any_null |= vals[p.col].is_null();
        key_encode(&mut k, &vals[p.col], &t.columns[p.col].kind, p.prefix, p.desc);
    }
    if ix.unique && !any_null {
        (k, pk.to_vec(), true) // unique: one entry per value; NULLs never collide (as in MySQL)
    } else {
        k.extend_from_slice(pk);
        (k, Vec::new(), false)
    }
}

fn show(vals: &[Value], parts: &[Part]) -> String {
    parts.iter().map(|p| vals[p.col].to_text().unwrap_or_else(|| "NULL".into())).collect::<Vec<_>>().join("-")
}

fn default_value(c: &ColDef, ctx: &mut Ctx) -> Result<Value, String> {
    match &c.default {
        Some(Dflt::Value(l)) => lit_value(l).coerce(&c.kind),
        Some(Dflt::Keyword(k, p)) => {
            if k == "CURRENT_DATE" || k == "CURDATE" {
                Ok(Value::Text(ctx.now[..10].into()))
            } else {
                let fsp = match c.kind {
                    Kind::DateTime { fsp } => fsp,
                    _ => p.unwrap_or(0) as u8,
                };
                Value::Text(ctx.now_at(fsp)).coerce(&c.kind)
            }
        }
        Some(Dflt::Expr(e)) => eval(e, &|_, _| None, ctx)?.coerce(&c.kind),
        None => Ok(Value::Null),
    }
}

/// Execute one write statement. Returns the batch to replicate and the result.
pub fn execute(stmt: &Stmt, sql: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session) -> Result<(Batch, Outcome), String> {
    let mut batch = Batch::default();
    let out = match stmt {
        Stmt::CreateTable(ct) => {
            let name = qualify(s, &ct.name);
            if cat.get(&name).is_some() {
                if ct.if_not_exists {
                    return Ok((batch, Outcome { note: Some(format!("table {} already exists", name)), ..Default::default() }));
                }
                return Err(format!("table {} already exists", name));
            }
            let id = rd.get(&catalog_next_id_key()).map(|v| u32::from_le_bytes(v[..4].try_into().unwrap())).unwrap_or(1);
            let def = TableDef::new(ct, id, &name)?; // validate before writing
            let mut v = id.to_be_bytes().to_vec();
            v.extend_from_slice(sql.trim().as_bytes());
            batch.put(catalog_table_key(&name), v);
            batch.put(catalog_next_id_key(), (id + 1).to_le_bytes().to_vec());
            if let Some(start) = def.auto_increment_start {
                batch.put(catalog_autoinc_key(id), start.saturating_sub(1).to_le_bytes().to_vec());
            }
            Outcome::default()
        }
        Stmt::DropTable { names, if_exists } => {
            let mut dropped = 0;
            for n in names {
                let name = qualify(s, n);
                let Some(t) = cat.get(&name) else {
                    if *if_exists {
                        continue;
                    }
                    return Err(format!("table {} does not exist", name));
                };
                batch.del(catalog_table_key(&name));
                batch.del(catalog_autoinc_key(t.id));
                let start = t.id.to_be_bytes().to_vec();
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
                dropped += 1;
            }
            Outcome { affected: dropped, ..Default::default() }
        }
        Stmt::Insert(ins) => insert_rows(ins, &ins.rows, cat, rd, ctx, s, &mut batch)?,
        Stmt::Other(w) => return Err(format!("{} is not a write statement nadb executes", w)),
    };
    Ok((batch, out))
}

/// Insert `rows` (all or a slice of `ins.rows`) on top of `batch`, which may
/// already hold earlier slices of the same statement: a big INSERT can run in
/// pieces between heartbeats and still become one atomic batch.
pub fn insert_rows(ins: &ast::Insert, rows: &[Vec<Expr>], cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &Session, batch: &mut Batch) -> Result<Outcome, String> {
    let name = qualify(s, &ins.table);
    let t = cat.get(&name).ok_or_else(|| format!("table {} does not exist", name))?.clone();
    if !ins.on_duplicate.is_empty() {
        return Err("INSERT ... ON DUPLICATE KEY UPDATE is not supported yet".into());
    }
    let targets: Vec<usize> = match &ins.columns {
        Some(cols) => cols.iter().map(|c| t.column(c).ok_or_else(|| format!("unknown column {} in {}", c, name))).collect::<Result<_, _>>()?,
        None => (0..t.columns.len()).collect(),
    };
    let ai_col = t.auto_inc_column();
    let ai_key = catalog_autoinc_key(t.id);
    let mut counter = {
        let l = Layered { base: rd, batch };
        l.get(&ai_key).map(|v| u64::from_le_bytes(v[..8].try_into().unwrap())).unwrap_or(0)
    };
    let mut out = Outcome::default();
    for (rn, row) in rows.iter().enumerate() {
        if row.len() != targets.len() {
            return Err(format!("row {} has {} values for {} columns", rn + 1, row.len(), targets.len()));
        }
        let mut vals = vec![None::<Value>; t.columns.len()];
        for (expr, &ci) in row.iter().zip(&targets) {
            let c = &t.columns[ci];
            if matches!(expr, Expr::Col(None, n) if n.eq_ignore_ascii_case("DEFAULT")) {
                continue;
            }
            if c.generated.is_some() {
                continue; // computed below, as MySQL ignores supplied values only via DEFAULT
            }
            let v = eval(expr, &|_, _| None, ctx)?;
            vals[ci] = Some(v.coerce(&c.kind).map_err(|e| format!("column {}: {}", c.name, e))?);
        }
        // Defaults, auto-increment.
        for (ci, c) in t.columns.iter().enumerate() {
            if vals[ci].is_some() || c.generated.is_some() {
                continue;
            }
            vals[ci] = Some(default_value(c, ctx).map_err(|e| format!("column {}: {}", c.name, e))?);
        }
        if let Some(ai) = ai_col {
            let v = vals[ai].as_ref().unwrap();
            let given = v.as_i128().filter(|&i| i > 0);
            match given {
                Some(i) => counter = counter.max(i as u64),
                None => {
                    counter += 1;
                    vals[ai] = Some(Value::UInt(counter).coerce(&t.columns[ai].kind)?);
                    out.last_insert_id = counter;
                }
            }
        }
        // Generated columns see the other values of the row.
        let mut vals: Vec<Value> = vals.into_iter().map(|v| v.unwrap_or(Value::Null)).collect();
        for (ci, c) in t.columns.iter().enumerate() {
            if let Some((e, _)) = &c.generated {
                let snapshot = vals.clone();
                let lookup = |_: Option<&str>, n: &str| t.column(n).map(|i| snapshot[i].clone());
                vals[ci] = eval(e, &lookup, ctx).and_then(|v| v.coerce(&c.kind)).map_err(|e| format!("generated column {}: {}", c.name, e))?;
            }
        }
        for (ci, c) in t.columns.iter().enumerate() {
            if !c.nullable && vals[ci].is_null() {
                return Err(format!("column {} cannot be NULL", c.name));
            }
        }
        let pk = pk_bytes(&t, &vals);
        let rk = row_key(&t, &pk);
        let entries: Vec<(Vec<u8>, Vec<u8>, bool, &IdxDef)> = t
            .indexes
            .iter()
            .map(|ix| {
                let (k, v, u) = index_entry(&t, ix, &vals, &pk);
                (k, v, u, ix)
            })
            .collect();
        let dup = {
            let l = Layered { base: rd, batch };
            if l.get(&rk).is_some() {
                Some(format!("duplicate entry '{}' for the primary key", show(&vals, &t.pk)))
            } else {
                entries.iter().find(|(k, _, u, _)| *u && l.get(k).is_some()).map(|(_, _, _, ix)| format!("duplicate entry '{}' for key '{}'", show(&vals, &ix.parts), ix.name))
            }
        };
        if let Some(d) = dup {
            if ins.ignore {
                continue;
            }
            if !ins.replace {
                return Err(d);
            }
            // REPLACE: delete the row with this key, and any row it collides with on a unique key.
            remove_row(&t, &rk, rd, batch)?;
            let others: Vec<Vec<u8>> = {
                let l = Layered { base: rd, batch };
                entries.iter().filter(|e| e.2).filter_map(|e| l.get(&e.0)).collect()
            };
            for other_pk in others {
                remove_row(&t, &row_key(&t, &other_pk), rd, batch)?;
            }
            out.affected += 1;
        }
        batch.put(rk, row_encode(&vals));
        for (k, v, _, _) in entries {
            batch.put(k, v);
        }
        out.affected += 1;
    }
    if ai_col.is_some() {
        batch.put(ai_key, counter.to_le_bytes().to_vec());
    }
    Ok(out)
}

fn remove_row(t: &TableDef, rk: &[u8], rd: &dyn Reader, batch: &mut Batch) -> Result<(), String> {
    let Some(bytes) = (Layered { base: rd, batch }).get(rk) else { return Ok(()) };
    let vals = row_decode(&bytes, t.columns.len())?;
    let pk = rk[6..].to_vec();
    batch.del(rk.to_vec());
    for ix in &t.indexes {
        batch.del(index_entry(t, ix, &vals, &pk).0);
    }
    Ok(())
}

/// Number of rows in a table (a scan of its row range).
pub fn count_rows(t: &TableDef, rd: &dyn Reader) -> u64 {
    let start = prefix(t.id, 0);
    let end = prefix(t.id, 1);
    let mut from = start;
    let mut n = 0;
    loop {
        let page = rd.scan(&from, &end, 10_000);
        n += page.len() as u64;
        match page.last() {
            Some((k, _)) if page.len() == 10_000 => {
                from = k.clone();
                from.push(0);
            }
            _ => return n,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Mem(RefCell<BTreeMap<Vec<u8>, Vec<u8>>>);
    impl Reader for Mem {
        fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.borrow().get(k).cloned()
        }
        fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.0.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    }
    impl Mem {
        fn apply(&self, b: &Batch) {
            let mut m = self.0.borrow_mut();
            for (k, v) in &b.changes {
                match v {
                    Some(v) => m.insert(k.clone(), v.clone()),
                    None => m.remove(k),
                };
            }
        }
    }

    fn run(db: &Mem, sql: &str) -> Result<Outcome, String> {
        let stmt = crate::parse_script(sql).unwrap().remove(0).stmt;
        let cat = Catalog::load(db)?;
        let mut ctx = Ctx::new(1_798_329_600_000_000, 42);
        let (b, o) = execute(&stmt, sql, &cat, db, &mut ctx, &Session { database: "app".into() })?;
        let b = Batch::decode(&b.encode()).unwrap(); // through the log format
        db.apply(&b);
        Ok(o)
    }

    #[test]
    fn create_insert_constraints() {
        let db = Mem::default();
        run(&db, "CREATE TABLE `users` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `uid` char(36) NOT NULL DEFAULT (uuid()),
  `email` varchar(100) COLLATE utf8mb4_unicode_ci NOT NULL,
  `sn` varchar(20) DEFAULT NULL,
  `sn_hash` int unsigned GENERATED ALWAYS AS (crc32(`sn`)) VIRTUAL,
  `created_at` timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uq_email` (`email`),
  KEY `idx_sn` (`sn_hash`)
) ENGINE=InnoDB AUTO_INCREMENT=100 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci").unwrap();
        let o = run(&db, "INSERT INTO users (email, sn) VALUES ('Bob@x.com','ABC'),('amy@x.com',NULL)").unwrap();
        assert_eq!(o, Outcome { affected: 2, last_insert_id: 101, note: None });
        let e = run(&db, "INSERT INTO users (email) VALUES ('bob@X.COM')").unwrap_err();
        assert!(e.contains("duplicate entry") && e.contains("uq_email"), "{}", e);
        run(&db, "INSERT IGNORE INTO users (email) VALUES ('BOB@x.com'),('cat@x.com')").unwrap();
        let e = run(&db, "INSERT INTO users (id, email) VALUES (100, NULL)").unwrap_err();
        assert!(e.contains("cannot be NULL"), "{}", e);
        let cat = Catalog::load(&db).unwrap();
        let t = cat.get("app.users").unwrap();
        assert_eq!(count_rows(t, &db), 3);
        // Row contents: generated hash, defaults decided once.
        let rows = db.scan(&prefix(t.id, 0), &prefix(t.id, 1), 10);
        let first = row_decode(&rows[0].1, t.columns.len()).unwrap();
        assert_eq!(first[0], Value::UInt(100));
        assert_eq!(first[4], Value::UInt(crate::eval::crc32(b"ABC") as u64));
        assert_eq!(first[5], Value::Text("2026-12-27 00:00:00".into()));
        assert!(matches!(&first[1], Value::Text(u) if u.len() == 36));
        run(&db, "DROP TABLE IF EXISTS `users`").unwrap();
        assert_eq!(db.0.borrow().keys().filter(|k| k[..4] == t.id.to_be_bytes()).count(), 0);
    }
}
