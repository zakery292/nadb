//! A small database in memory for unit tests: statements in, texts out.

use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::ast::Stmt;
use crate::catalog::{Catalog, Reader};
use crate::eval::Ctx;
use crate::exec::{execute, Batch, Outcome, Session};

#[derive(Default)]
pub struct Db {
    seed: std::cell::Cell<u64>,
    data: RefCell<BTreeMap<Vec<u8>, Vec<u8>>>,
    pub s: Session,
    /// `parallel` runs (in one go, on this thread).
    pub par: bool,
}

impl Reader for Db {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.data.borrow().get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.data.borrow().range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
    fn parallel(&self, s: &[u8], e: &[u8], work: &crate::catalog::ParWork) -> bool {
        if self.par {
            let rows = self.scan(s, e, usize::MAX);
            let mut it = rows.iter().enumerate();
            work(&mut |f| {
                it.by_ref().all(|(i, (k, v))| f(i as u64, k, v));
            });
        }
        self.par
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        self.par.then(|| keys.iter().map(|k| Some(self.get(k))).collect())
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
    pub fn data(&self) -> BTreeMap<Vec<u8>, Vec<u8>> {
        self.data.borrow().clone()
    }
    pub fn cat(&self) -> Catalog {
        let mut cat = Catalog::load(self).unwrap();
        cat.trust();
        cat
    }
    /// ... with the temporary tables of a session.
    pub fn cat_of(&self, s: &Session) -> Catalog {
        crate::temporary::catalog(&self.cat(), self, s).unwrap().into_owned()
    }
    pub fn stmt(sql: &str) -> Stmt {
        crate::parse_in(sql, "app").unwrap_or_else(|e| panic!("{}: {}", sql, e)).remove(0).stmt
    }
    /// A write.
    pub fn run(&self, sql: &str) -> Result<Outcome, String> {
        self.run_as(sql, &self.s)
    }
    pub fn run_as(&self, sql: &str, s: &Session) -> Result<Outcome, String> {
        let cat = self.cat_of(s);
        // (A seed of its own for each statement, as the server gives: the
        // hidden ids of rows without a primary key come from it.)
        self.seed.set(self.seed.get() + 2);
        let (mut b, o) = execute(&Db::stmt(sql), sql, &cat, self, &mut Ctx::new(NOW, 40 + self.seed.get()), s)?;
        crate::acl::mark(&mut b, &cat.acl);
        self.apply(&Batch::decode(&b.encode()).unwrap()); // through the log format
        Ok(o)
    }
    pub fn ok(&self, sql: &str) -> Outcome {
        self.run(sql).unwrap_or_else(|e| panic!("{}: {}", sql, e))
    }
    pub fn err(&self, sql: &str) -> String {
        self.run(sql).err().unwrap_or_else(|| panic!("no error: {}", sql))
    }
    /// CHECK TABLE: type and text of each row.
    pub fn show_check(&self, table: &str) -> String {
        let Stmt::Show(sh) = Db::stmt(&format!("CHECK TABLE {}", table)) else { panic!("CHECK TABLE is no SHOW") };
        let crate::ast::Show::Upkeep(op, tables) = &sh else { panic!("{:?}", sh) };
        let r = crate::upkeep::run(*op, tables, &self.cat(), self, &mut Ctx::new(NOW, 42), &self.s).unwrap();
        r.rows.iter().map(|r| format!("{}|{}", r[2].to_text().unwrap(), r[3].to_text().unwrap())).collect::<Vec<_>>().join(", ")
    }
    /// A query's rows: columns joined by `|`, rows by `, `; or its error.
    pub fn q(&self, sql: &str) -> String {
        self.ask(sql, &self.s)
    }
    pub fn ask(&self, sql: &str, s: &Session) -> String {
        let r = match Db::stmt(sql) {
            Stmt::Select(sel) => crate::query::select(&sel, &self.cat_of(s), self, &mut Ctx::new(NOW, 42), s),
            Stmt::Show(sh) => crate::query::show_stmt(&sh, &self.cat_of(s), self, s),
            other => panic!("not a query: {:?}", other),
        };
        match r {
            Err(e) => format!("ERR {}", e),
            Ok(r) => r.rows.iter().map(|r| r.iter().map(|v| v.to_text().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(", "),
        }
    }
}
