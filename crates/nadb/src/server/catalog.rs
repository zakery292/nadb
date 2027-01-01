//! The catalog needed after an election. One job per node, also while
//! following, so the first statement need not wait for a cold disk.
use super::*;

type Job = Box<dyn FnOnce() + Send>;

pub(super) struct Loader<'a> {
    shared: &'a SharedCatalog,
    jobs: SyncSender<Job>,
    pending: Option<(u64, Receiver<Result<Catalog, String>>)>,
}

impl<'a> Loader<'a> {
    fn channel(shared: &'a SharedCatalog) -> (Self, Receiver<Job>) {
        let (jobs, rx) = mpsc::sync_channel(1);
        (Self { shared, jobs, pending: None }, rx)
    }

    pub(super) fn new(shared: &'a SharedCatalog) -> Self {
        // SQL waits for this job after a change of schema or grants.
        // Neither query queue may stand between it and the disk.
        let (loader, rx) = Self::channel(shared);
        let started = thread::Builder::new().name("catalog".into()).spawn(move || {
            while let Ok(job) = rx.recv() {
                // Unwinding drops the reply sender. The loop sees the
                // disconnect and can load the catalog itself.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        if let Err(e) = started {
            no_thread("catalog", &e);
        }
        loader
    }

    // Only a caller that needs the catalog falls back. A follower doing
    // speculative work can instead stop prefetching. Use the state and
    // term of this turn, never those of the failed job.
    pub(super) fn required(&mut self, catalog: &mut Option<Catalog>, accounts: &mut bool, store: &Store, term: Option<Term>) -> Result<bool, String> {
        match self.ready(catalog, accounts, store, term) {
            Ok(done) => Ok(done),
            Err(_) => {
                renew(catalog, accounts, &StoreReader { store, at: store.applied() }, term)?;
                Ok(true)
            }
        }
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

        let view = store.view(store.applied()).map_err(|_| "cannot take a catalog view")?;
        let (mut cat, mut changed) = (catalog.clone(), *accounts);
        let (tx, rx) = mpsc::channel();
        self.jobs.try_send(Box::new(move || {
            let result = renew(&mut cat, &mut changed, &ViewReader::new(view), term);
            let _ = tx.send(result.map(|()| cat.unwrap()));
        })).map_err(|_| "catalog worker unavailable")?;
        self.pending = Some((current, rx));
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
        let (mut loader, jobs) = Loader::channel(&shared);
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
                let job = jobs.try_recv().unwrap();
                thread::scope(|s| s.spawn(|| {
                    let _count = cpu::tally_by(Some(worker.clone()));
                    job();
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
        let (mut loader, jobs) = Loader::channel(&shared);
        let (mut cat, mut accounts) = (None, false);
        assert!(!loader.ready(&mut cat, &mut accounts, &store, Some(1)).unwrap());

        // Even a completed job for the old generation must not clear a
        // later invalidation or let SQL run during a restore.
        store.write(nadb_sql::load::mark_key(), 1, Some(b"copy".to_vec()));
        store.set_applied(1);
        forget_catalog(&shared);
        assert!(!loader.ready(&mut cat, &mut accounts, &store, Some(2)).unwrap());
        jobs.try_recv().unwrap()();
        assert!(!loader.ready(&mut cat, &mut accounts, &store, Some(2)).unwrap());
        assert!(cat.is_none());
        jobs.try_recv().unwrap()();
        assert!(loader.ready(&mut cat, &mut accounts, &store, Some(2)).unwrap());
        assert_eq!(cat.unwrap().unfinished.as_deref(), Some("copy"));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_catalog_jobs_reload_the_applied_state() {
        let dir = std::env::temp_dir().join(format!("nadb-catalog-fallback-{}", std::process::id()));
        let mut store = Store::open(&dir, Options::default()).unwrap();
        store.write(nadb_sql::load::mark_key(), 1, Some(b"copy".to_vec()));
        store.set_applied(1);
        let shared = SharedCatalog::default();
        let check = |loader: &mut Loader<'_>| {
            let (mut cat, mut accounts) = (None, true);
            assert!(loader.required(&mut cat, &mut accounts, &store, Some(1)).unwrap());
            assert_eq!(cat.unwrap().unfinished.as_deref(), Some("copy"));
            assert!(!accounts);
        };

        // A worker that never started, or has gone away.
        let (mut loader, jobs) = Loader::channel(&shared);
        drop(jobs);
        check(&mut loader);

        let mut loader = Loader::new(&shared);
        let (tx, rx) = mpsc::channel();
        loader.pending = Some((0, rx));
        tx.send(Err("failed catalog load".into())).unwrap();
        check(&mut loader);

        // A panic drops the reply sender. A second job shows that the
        // thread survived and that the failed job has finished unwinding.
        let (tx, rx) = mpsc::channel();
        loader.pending = Some((0, rx));
        loader.jobs.send(Box::new(move || {
            let _reply = tx;
            panic!("injected catalog job panic");
        })).unwrap();
        let (done, heard) = mpsc::channel();
        loader.jobs.send(Box::new(move || done.send(()).unwrap())).unwrap();
        heard.recv_timeout(Duration::from_secs(5)).unwrap();
        check(&mut loader);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_new_terms_mark_still_runs_alone_but_off_the_loop() {
        let cat = Catalog::default();
        let opts = SqlOpts::default();
        let mark = Stmt::Rules(nadb_sql::rules::Step { term: 2, before: Some(1), clean: Vec::new() });
        assert!(on_a_thread(&mark, &cat, &opts, &opts.session("main"), &Default::default()));
        assert!(!searches_beside(&mark, &opts, Some(&cat), "main"));
    }
}
