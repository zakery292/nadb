//! The catalog needed after an election. One job per node, also while
//! following, so the first statement need not wait for a cold disk.
use super::*;

pub(super) struct Loader<'a> {
    shared: &'a SharedCatalog,
    pool: &'a Line,
    pending: Option<(u64, Receiver<Result<Catalog, String>>)>,
}

impl<'a> Loader<'a> {
    pub(super) fn new(shared: &'a SharedCatalog, pool: &'a Line) -> Self {
        Self { shared, pool, pending: None }
    }

    /// Only the loop installs a result. An ordinary row write may advance
    /// the view while the job runs. A change to anything we read, including
    /// the term of the last applied entry, calls `forget_catalog` instead.
    pub(super) fn ready(&mut self, catalog: &mut Option<Catalog>, accounts: &mut bool, store: &Store, term: Option<Term>) -> Result<bool, String> {
        if !*accounts && catalog.as_ref().is_some_and(|c| c.judged.is_some()) {
            return Ok(true);
        }
        let current = self.shared.lock().unwrap_or_else(|p| p.into_inner()).0;
        if let Some((generation, rx)) = &self.pending {
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => Err("catalog worker stopped".into()),
                Ok(result) => result,
            };
            let valid = current == *generation;
            self.pending = None;
            if valid {
                *catalog = Some(result?);
                *accounts = false;
                return Ok(true);
            }
        }

        let view = store.view(store.applied()).expect("the applied view");
        let (mut cat, mut changed) = (catalog.clone(), *accounts);
        let (tx, rx) = mpsc::channel();
        self.pending = Some((current, rx));
        self.pool.put(Box::new(move || {
            let result = renew(&mut cat, &mut changed, &ViewReader::new(view), term);
            let _ = tx.send(result.map(|()| cat.unwrap()));
        }));
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nadb_store::{cpu, Options};

    #[test]
    fn election_reads_no_catalog_blocks_on_the_loop() {
        let dir = std::env::temp_dir().join(format!("nadb-election-catalog-{}-{:?}", std::process::id(), thread::current().id()));
        let options = Options { mem_limit: 1, ..Options::default() };
        let mut store = Store::open(&dir, options.clone()).unwrap();
        let step = nadb_sql::rules::Step { term: 1, before: None, clean: Vec::new() };
        let base = StoreReader { store: &store, at: 0 };
        let mut batch = nadb_sql::rules::run(&step, &Catalog::default(), &base);
        let table = nadb_sql::catalog::catalog_table_key("r.events");
        let sql = b"CREATE TABLE r.events (seq BIGINT AUTO_INCREMENT PRIMARY KEY, w INT, n INT, KEY (w, n))";
        batch.put(table, [1u32.to_be_bytes().as_slice(), sql].concat());
        store.write_batch(1, batch.changes);
        store.set_applied(1);
        store.run_jobs_now().unwrap();
        assert_eq!(store.checkpoint(), 1);
        drop(store);

        let shared = SharedCatalog::default();
        let pool = Line::default();
        let mut loader = Loader::new(&shared, &pool);
        let (mut cat, mut accounts) = (None::<Catalog>, false);
        let local = Arc::new(cpu::Tally::default());
        let worker = Arc::new(cpu::Tally::default());
        let _count = cpu::tally_by(Some(local.clone()));
        for term in [1, 2] {
            // A fresh block cache for both a missing catalog and a new
            // term with the previous catalog but cold rule marks.
            let store = Store::open(&dir, options.clone()).unwrap();
            if let Some(c) = &mut cat {
                c.judged = None;
                forget_catalog(&shared);
            }
            let mut ready = || loader.ready(&mut cat, &mut accounts, &store, Some(term)).unwrap();
            let before = worker.read.load(Ordering::Relaxed);
            if !ready() {
                thread::scope(|s| s.spawn(|| {
                    let _count = cpu::tally_by(Some(worker.clone()));
                    pool.next()();
                }).join().unwrap());
                assert!(ready());
            }
            let c = cat.as_ref().unwrap();
            assert!(c.get("r.events").is_some());
            assert_eq!(c.judged.as_ref().unwrap().epoch, (term == 1).then_some(1));
            assert_eq!(local.read.load(Ordering::Relaxed), 0, "term {term}");
            assert!(worker.read.load(Ordering::Relaxed) > before);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_change_while_loading_discards_the_result() {
        let dir = std::env::temp_dir().join(format!("nadb-catalog-change-{}", std::process::id()));
        let mut store = Store::open(&dir, Options::default()).unwrap();
        let shared = SharedCatalog::default();
        let pool = Line::default();
        let mut loader = Loader::new(&shared, &pool);
        let (mut cat, mut accounts) = (None, false);
        assert!(!loader.ready(&mut cat, &mut accounts, &store, Some(1)).unwrap());

        // Even a completed job for the old generation must not clear a
        // later invalidation or let SQL run during a restore.
        store.write(nadb_sql::load::mark_key(), 1, Some(b"copy".to_vec()));
        store.set_applied(1);
        forget_catalog(&shared);
        assert!(!loader.ready(&mut cat, &mut accounts, &store, Some(2)).unwrap());
        pool.next()();
        assert!(!loader.ready(&mut cat, &mut accounts, &store, Some(2)).unwrap());
        assert!(cat.is_none());
        pool.next()();
        assert!(loader.ready(&mut cat, &mut accounts, &store, Some(2)).unwrap());
        assert_eq!(cat.unwrap().unfinished.as_deref(), Some("copy"));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_new_terms_mark_still_runs_alone_but_off_the_loop() {
        let cat = Catalog::default();
        let opts = SqlOpts::default();
        let mark = Stmt::Rules(nadb_sql::rules::Step { term: 2, before: Some(1), clean: Vec::new() });
        assert!(on_a_thread(&mark, &cat, &opts, &opts.session("main")));
        assert!(!searches_beside(&mark, &opts, Some(&cat), "main"));
    }
}
