//! A small database in memory for unit tests: statements in, texts out.

use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::ast::Stmt;
use crate::catalog::{Catalog, Reader};
use crate::eval::Ctx;
use crate::exec::{execute, Batch, Outcome, Session};

#[derive(Default)]
pub struct Db {
    data: RefCell<BTreeMap<Vec<u8>, Vec<u8>>>,
    pub s: Session,
}

impl Reader for Db {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.data.borrow().get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.data.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

/// 2026-12-27 00:00:00 UTC.
pub const NOW: u64 = 1_798_329_600_000_000;

impl Db {
    pub fn new() -> Db {
        Db { s: Session { database: "app".into(), ..Default::default() }, ..Default::default() }
    }
    pub fn apply(&self, b: &Batch) {
        let mut m = self.data.borrow_mut();
        for (k, v) in &b.changes {
            match v {
                Some(v) => m.insert(k.clone(), v.clone()),
                None => m.remove(k),
            };
        }
    }
    pub fn put(&self, k: Vec<u8>, v: Vec<u8>) {
        self.data.borrow_mut().insert(k, v);
    }
    pub fn cat(&self) -> Catalog {
        Catalog::load(self).unwrap()
    }
    pub fn stmt(sql: &str) -> Stmt {
        crate::parse_script(sql).unwrap_or_else(|e| panic!("{}: {}", sql, e)).remove(0).stmt
    }
    /// A write.
    pub fn run(&self, sql: &str) -> Result<Outcome, String> {
        let (b, o) = execute(&Db::stmt(sql), sql, &self.cat(), self, &mut Ctx::new(NOW, 42), &self.s)?;
        self.apply(&Batch::decode(&b.encode()).unwrap()); // through the log format
        Ok(o)
    }
    pub fn ok(&self, sql: &str) -> Outcome {
        self.run(sql).unwrap_or_else(|e| panic!("{}: {}", sql, e))
    }
    pub fn err(&self, sql: &str) -> String {
        self.run(sql).err().unwrap_or_else(|| panic!("no error: {}", sql))
    }
    /// A query's rows: columns joined by `|`, rows by `, `; or its error.
    pub fn q(&self, sql: &str) -> String {
        let r = match Db::stmt(sql) {
            Stmt::Select(sel) => crate::query::select(&sel, &self.cat(), self, &mut Ctx::new(NOW, 42), &self.s),
            Stmt::Show(sh) => crate::query::show_stmt(&sh, &self.cat(), &self.s),
            other => panic!("not a query: {:?}", other),
        };
        match r {
            Err(e) => format!("ERR {}", e),
            Ok(r) => r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(", "),
        }
    }
}
