//! A statement is tried over one state and put to a later one. What stands
//! must be what the loop would have come to there, whatever was written in
//! between: to the store, or to the overlay only.

use super::*;
use crate::own::Ready;

struct World {
    dir: PathBuf,
    store: Store,
    overlay: Overlay,
    last: u64,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn parse(sql: &str) -> Stmt {
    nadb_sql::parse_script(sql).unwrap().remove(0).stmt
}

fn session() -> Session {
    Session { database: "d".into(), ..Default::default() }
}

/// Of a statement that ran, all that its client and the log get.
fn told(d: &(Batch, exec::Outcome, Option<String>)) -> String {
    // (Which entry and how long it took are not part of it.)
let rows = |r: &String| r.split_once("\"rows\"").unwrap().1.split_once(",\"at\"").unwrap().0.to_string();
    format!("{:?} {:?} {:?}", d.0.changes, d.1, d.2.as_ref().map(rows))
}

impl World {
    fn new(name: &str) -> World {
        let dir = std::env::temp_dir().join(format!("nadb-ahead-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir, nadb_store::Options { mem_limit: 8 << 10, ..Default::default() }).unwrap();
        let mut w = World { dir, store, overlay: Overlay::default(), last: 0 };
        for sql in [
            "CREATE TABLE p (id INT PRIMARY KEY, n INT)",
            "CREATE TABLE t (id INT PRIMARY KEY, u INT, v INT, p INT, UNIQUE KEY (u), KEY (v), FOREIGN KEY (p) REFERENCES p (id))",
            "INSERT INTO p VALUES (1, 0), (2, 0), (3, 0)",
            "INSERT INTO t VALUES (1, 11, 0, 1), (2, 12, 0, 2), (3, 13, 0, NULL)",
        ] {
            w.write(sql).unwrap();
        }
        w.apply();
        w
    }

    fn present<T>(&self, f: impl FnOnce(&dyn Reader) -> T) -> T {
        let base = StoreReader { store: &self.store, at: self.store.applied() };
        f(&OverlayReader { base: &base, overlay: &self.overlay })
    }

    fn run(&self, sql: &str, own: &Batch) -> Result<(Batch, exec::Outcome, Option<String>), String> {
        self.present(|rd| {
            let (cat, none) = (Catalog::load(rd)?, HashMap::new());
            let log = RefCell::new(TxLog::default());
            let rd = TxReader { base: rd, batch: own, reserved: &none, log: Some(&log) };
            carry_out(&parse(sql), sql, &cat, &rd, &mut Ctx::new(1, 1), &session(), 0)
        })
    }

    /// Proposed; not in the store yet.
    fn write(&mut self, sql: &str) -> Result<(), String> {
        let b = self.run(sql, &Batch::default())?.0;
        self.last += 1;
        self.overlay.push(self.last, 1, 1, b);
        if parse(sql).is_ddl() {
            self.apply();
        }
        Ok(())
    }

    fn apply(&mut self) {
        while self.store.applied() < self.last {
            let at = self.store.applied() + 1;
            self.store.write_batch(at, self.overlay.take(at, 1).unwrap().changes);
            self.store.set_applied(at);
            self.overlay.applied(at);
        }
    }

    fn ready(&self) -> Ready {
        let cat = self.present(|rd| Catalog::load(rd).unwrap());
        Ready { since: Instant::now(), view: self.store.view(self.store.applied()).unwrap(), cat: Arc::new(cat), gen: 1, tables_at: 0, term: 1, limit: 0 }
    }

    fn tried(&self, sql: &str, own: &Arc<Batch>) -> Option<Made> {
        self.carried(sql, own, false)
    }

    /// (`single`: outside a transaction.)
    fn carried(&self, sql: &str, own: &Arc<Batch>, single: bool) -> Option<Made> {
        carry(&parse(sql), sql, &self.ready(), (own.clone(), single), session(), &Default::default(), None)
    }

    fn stands(&self, made: Made, own: &Arc<Batch>) -> Option<Written> {
        self.present(|rd| made.stands(Present { own, term: 1, gen: 1, session: &session(), rd, at: self.last }))
    }
}

/// For each kind of statement: something it read is another one now, a key
/// that was missing and a range that was empty too; and what it did not read
/// does not matter.
#[test]
fn what_it_read_was_changed_before_the_loop_looked() {
    let cases = [
        ("SELECT * FROM t WHERE id = 1 FOR UPDATE", "UPDATE t SET v = 5 WHERE id = 1", "UPDATE t SET v = 5 WHERE id = 2"),
        ("SELECT * FROM t WHERE id = 9 FOR UPDATE", "INSERT INTO t VALUES (9, 19, 0, 1)", "INSERT INTO t VALUES (8, 18, 0, 1)"),
        ("SELECT * FROM t WHERE u = 19 FOR UPDATE", "UPDATE t SET u = 19 WHERE id = 1", "UPDATE t SET u = 18 WHERE id = 1"),
        ("SELECT * FROM t WHERE id BETWEEN 20 AND 30 FOR UPDATE", "INSERT INTO t VALUES (25, 19, 0, 1)", "INSERT INTO t VALUES (31, 19, 0, 1)"),
        ("UPDATE t SET v = v + 1 WHERE id = 1", "UPDATE t SET v = v + 1 WHERE id = 1", "UPDATE t SET v = v + 1 WHERE id = 2"),
        ("UPDATE t SET v = v + 1 WHERE id = 1", "DELETE FROM t WHERE id = 1", "DELETE FROM t WHERE id = 2"),
        ("UPDATE t SET v = v + 1 WHERE id = 9", "INSERT INTO t VALUES (9, 19, 0, 1)", "INSERT INTO t VALUES (8, 19, 0, 1)"),
        ("UPDATE t SET v = 7 WHERE id BETWEEN 20 AND 30", "INSERT INTO t VALUES (25, 19, 0, 1)", "INSERT INTO t VALUES (31, 19, 0, 1)"),
        // The unique key it takes, and the parent it names.
        ("UPDATE t SET u = 19 WHERE id = 1", "INSERT INTO t VALUES (9, 19, 0, 1)", "INSERT INTO t VALUES (9, 18, 0, 1)"),
        ("UPDATE t SET p = 3 WHERE id = 1", "DELETE FROM p WHERE id = 3", "INSERT INTO p VALUES (4, 0)"),
        ("DELETE FROM t WHERE id = 1", "UPDATE t SET u = 19 WHERE id = 1", "UPDATE t SET u = 19 WHERE id = 2"),
        ("DELETE FROM t WHERE id = 9", "INSERT INTO t VALUES (9, 19, 0, 1)", "INSERT INTO t VALUES (8, 19, 0, 1)"),
        // (A parent: nobody may have become its child.)
        ("DELETE FROM p WHERE id = 3", "UPDATE t SET p = 3 WHERE id = 1", "UPDATE t SET p = 2 WHERE id = 1"),
        ("INSERT INTO t VALUES (9, 19, 0, 1)", "INSERT INTO t VALUES (9, 18, 0, 1)", "INSERT INTO t VALUES (8, 18, 0, 1)"),
        ("INSERT INTO t VALUES (9, 19, 0, 1)", "INSERT INTO t VALUES (8, 19, 0, 1)", "UPDATE t SET u = 18 WHERE id = 1"),
        ("INSERT INTO t VALUES (9, 19, 0, 3)", "DELETE FROM p WHERE id = 3", "INSERT INTO p VALUES (4, 0)"),
        ("INSERT INTO t VALUES (9, 19, 0, 1) ON DUPLICATE KEY UPDATE v = v + 1", "INSERT INTO t VALUES (9, 18, 4, 1)", "INSERT INTO t VALUES (8, 18, 4, 1)"),
        ("REPLACE INTO t VALUES (1, 12, 0, 1)", "UPDATE t SET v = 5 WHERE id = 2", "UPDATE t SET v = 5 WHERE id = 3"),
    ];
    for (applied, single) in [(false, false), (false, true), (true, false), (true, true)] {
        for (sql, other, apart) in cases {
            let own = Arc::new(Batch::default());
            for (change, stands) in [(Some(other), false), (Some(apart), true), (None, true)] {
                let mut w = World::new("read");
                let made = w.carried(sql, &own, single).unwrap_or_else(|| panic!("not tried: {sql}: {:?}", w.run(sql, &own)));
                if let Some(c) = change {
                    w.write(c).unwrap();
                }
                if applied {
                    w.apply();
                }
                let back = w.stands(made, &own);
                assert_eq!(back.is_some(), stands, "{sql} after {change:?}, applied: {applied}");
                if let Some((done, log, _, entry, wants)) = back {
                    let done = done.unwrap();
                    assert_eq!(told(&done), told(&w.run(sql, &own).unwrap()), "{sql}");
                    assert!(log.since == w.last && wants.is_none() == single, "{sql}");
                    // What the loop asks for it while a transaction is open.
                    let locks = wants.map_or_else(|| wanted(&parse(sql), &done.0, &log, Some(&ReadRanges::default())), |w| w.locks);
                    assert!(!locks.is_empty(), "{sql}");
                    assert_eq!(entry, (single && !done.0.is_empty()).then(|| done.0.encode()), "{sql}");
                }
            }
        }
    }
}

/// Whatever statements and writes come together: what stands is what the
/// loop would have done, and with no write in between it always stands.
#[test]
fn what_stands_is_what_the_loop_would_have_done() {
    let mut w = World::new("any");
    let mut x = 77u64;
    let mut roll = |n: u64| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (x >> 33) % n
    };
    let any = |roll: &mut dyn FnMut(u64) -> u64| {
        let (a, b, u, p) = (roll(8), roll(8), roll(8), roll(5));
        match roll(16) {
            0 => format!("SELECT * FROM t WHERE id = {a} FOR UPDATE"),
            1 => format!("SELECT * FROM t WHERE id IN ({a}, {b}) FOR UPDATE"),
            2 => format!("SELECT id, v FROM t WHERE u = {u} FOR UPDATE"),
            3 => format!("SELECT id, v FROM t WHERE id BETWEEN {a} AND {} FOR SHARE", a + 2),
            4 | 5 => format!("UPDATE t SET v = v + 1 WHERE id = {a}"),
            6 => format!("UPDATE t SET u = {u} WHERE id = {a}"),
            7 => format!("UPDATE t SET p = {p} WHERE id = {a}"),
            8 => format!("UPDATE t SET id = {b} WHERE id = {a}"),
            9 => format!("DELETE FROM t WHERE id = {a}"),
            10 => format!("INSERT INTO t VALUES ({a}, {u}, 0, {p})"),
            11 => format!("INSERT INTO t VALUES ({a}, {u}, 0, NULL), ({b}, NULL, 1, {p}) ON DUPLICATE KEY UPDATE v = v + 1"),
            12 => format!("REPLACE INTO t VALUES ({a}, {u}, 0, {p})"),
            13 => format!("INSERT IGNORE INTO t VALUES ({a}, {u}, 0, {p})"),
            14 => format!("DELETE FROM p WHERE id = {p}"),
            _ => format!("INSERT INTO p VALUES ({p}, 1)"),
        }
    };
    let (mut stood, mut fell, mut failed) = (0, 0, 0);
    for round in 0..6_000 {
        // Its transaction has written before.
        let mut own = Batch::default();
        for _ in 0..roll(3) {
            if let Ok(d) = w.run(&any(&mut roll), &own) {
                own.changes.extend(d.0.changes);
            }
        }
        let own = Arc::new(own);
        // (The view is the last applied state; there may be newer writes.)
        if roll(3) > 0 {
            w.apply();
        }
        let sql = any(&mut roll);
        let was = w.store.applied();
        let made = w.tried(&sql, &own);
        for _ in 0..roll(3) {
            let _ = w.write(&any(&mut roll));
            if roll(2) == 0 {
                w.apply();
            }
        }
        if round % 50 == 0 {
            w.apply();
            w.store.run_jobs_now().unwrap();
        }
        let Some(made) = made else {
            failed += 1;
            continue;
        };
        match w.stands(made, &own) {
            Some((done, ..)) => {
                let now = w.run(&sql, &own).unwrap_or_else(|e| panic!("{round}: {sql} stands, and fails now: {e}"));
                assert_eq!(told(&done.unwrap()), told(&now), "{round}: {sql}");
                stood += usize::from(w.last > was);
            }
            None => {
                assert!(w.last > was, "{round}: {sql}: nothing was written");
                fell += 1;
            }
        }
    }
    assert!(stood > 1_000 && fell > 200 && failed < 2_000, "{stood} {fell} {failed}");
}

/// Another term, catalog, session or other writes of its transaction than it
/// ran with: it runs again, though all that it read is the same.
#[test]
fn it_stands_only_where_it_ran() {
    let w = World::new("where");
    let sql = "UPDATE t SET v = v + 1 WHERE id = 1";
    let own = Arc::new(w.run("UPDATE t SET v = 40 WHERE id = 1", &Batch::default()).unwrap().0);
    let put = |own: &Arc<Batch>, now: &Arc<Batch>, term, gen, s: Session| {
        let made = w.tried(sql, own).unwrap();
        w.present(|rd| made.stands(Present { own: now, term, gen, session: &s, rd, at: w.last })).map(|b| b.0.unwrap())
    };
    let seen = put(&own, &own, 1, 1, session()).unwrap();
    assert!(told(&seen) == told(&w.run(sql, &own).unwrap()) && told(&seen) != told(&w.run(sql, &Batch::default()).unwrap()), "its own writes");
    assert!(put(&own, &own, 2, 1, session()).is_none(), "another term");
    assert!(put(&own, &own, 1, 2, session()).is_none(), "another catalog");
    assert!(put(&own, &own, 1, 1, Session { modes: 1, ..session() }).is_none(), "another session");
    let none = Arc::new(Batch::default());
    assert!(put(&own, &none, 1, 1, session()).is_none() && put(&none, &own, 1, 1, session()).is_none(), "other writes");
    // (Two times nothing is the same.)
    assert!(put(&none, &Arc::default(), 1, 1, session()).is_some());
}

/// What is not for a try at all.
#[test]
fn what_the_loop_alone_can_say_is_left_to_it() {
    let mut w = World::new("left");
    for sql in ["CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, v INT)", "INSERT INTO a VALUES (1, 1)", "CREATE TABLE f (id INT PRIMARY KEY, s TEXT, FULLTEXT (s))"] {
        w.write(sql).unwrap();
    }
    w.apply();
    let none = Arc::new(Batch::default());
    let cat = w.ready().cat;
    for (sql, may) in [
        ("INSERT INTO t VALUES (7, 7, 7, 1)", true),
        ("INSERT INTO a (v) VALUES (1)", false),
        ("INSERT INTO a VALUES (9, 1)", false),
        ("INSERT INTO f VALUES (1, 'x')", false),
        ("SELECT * FROM t WHERE id = 1 FOR UPDATE", true),
        ("SELECT * FROM t WHERE id = 1 FOR UPDATE SKIP LOCKED", false),
    ] {
        assert_eq!(plain(&parse(sql), &cat, &session()), may, "{sql}");
    }
    // (If it came to one all the same: a counter gives it away.)
    assert!(w.tried("INSERT INTO a (v) VALUES (1)", &none).is_none());
    assert!(w.tried("INSERT INTO a VALUES (9, 1)", &none).is_none());
    // (Every node is to read the accounts again: the loop says so in the entry.)
    w.write("CREATE TABLE nadb_system.users (user VARCHAR(80) NOT NULL, host VARCHAR(255) NOT NULL, auth_string TEXT, PRIMARY KEY (user, host))").unwrap();
    w.write("INSERT INTO nadb_system.users VALUES ('a', '%', 'x')").unwrap();
    w.apply();
    let sql = "UPDATE nadb_system.users SET auth_string = 'y' WHERE user = 'a' AND host = '%'";
    assert!(w.carried(sql, &none, false).is_some() && w.carried(sql, &none, true).is_none());
    // An error is told by the loop.
    assert!(w.tried("INSERT INTO t VALUES (1, 7, 7, 1)", &none).is_none());
}

/// A long one is carried out ahead, and only its entry is left to the loop.
#[test]
fn a_long_write_is_not_held_twice() {
    let mut w = World::new("long");
    w.write("CREATE TABLE l (id INT PRIMARY KEY, s LONGTEXT)").unwrap();
    w.write("INSERT INTO l VALUES (1, '')").unwrap();
    w.apply();
    let none = Arc::new(Batch::default());
    for (n, entry) in [(ENTRY / 2, true), (ENTRY, false)] {
        let sql = format!("UPDATE l SET s = '{}' WHERE id = 1", "x".repeat(n));
        let (done, _, _, encoded, _) = w.stands(w.carried(&sql, &none, true).unwrap(), &none).unwrap();
        assert!(done.unwrap().0.encoded_len() > n && encoded.is_some() == entry, "{n}");
    }
}

/// The writes of a transaction lie on the desk once, for that one only.
#[test]
fn the_desk_gives_the_writes_once() {
    let desk = Desk::default();
    let tx = Tx::new(1, None, 1, Isolation::Serializable);
    assert!(desk.take(5, false).is_none() && desk.take(5, true).is_some_and(|b| b.is_empty()));
    desk.put(5, &tx);
    assert!(desk.take(5, false).is_some_and(|b| Arc::ptr_eq(&b, &tx.batch)) && desk.take(5, false).is_none());
    desk.put(5, &tx);
    assert!(desk.take(6, false).is_none() && desk.take(5, false).is_none());
    assert_eq!(Arc::strong_count(&tx.batch), 1);
}

/// The shelf gives the last state also when the newest is gone, but not one
/// of long ago, and never to who answers from it as it is.
#[test]
fn the_shelf_keeps_the_last_state_for_a_try_only() {
    let w = World::new("shelf");
    let shelf = crate::own::Shelf::new(Arc::default(), Arc::default());
    shelf.put(w.ready());
    assert!(shelf.take().is_some(), "for reads");
    shelf.clear();
    assert!(shelf.near().is_none(), "not for tries: the loop is not busy");
    shelf.loaded.store(true, Ordering::Relaxed);
    assert!(shelf.near().is_none() && shelf.wants());
    // (From a while ahead: how long this thread rests does not matter.)
    shelf.put(Ready { since: Instant::now() + Duration::from_secs(60), ..w.ready() });
    let first = shelf.near().unwrap();
    shelf.clear();
    assert!(shelf.take().is_none() && Arc::ptr_eq(&first, &shelf.near().unwrap()));
    // (So new that no newer one is asked for.)
    assert!(!shelf.wants());
    // While others are written it goes soon; without them in the end too.
    let of = |ms| Ready { since: Instant::now() - Duration::from_millis(ms), ..w.ready() };
    shelf.put(of(10));
    assert!(shelf.near().is_some() && !shelf.wants());
    shelf.clear();
    assert!(shelf.wants() && shelf.near().is_none());
    shelf.put(of(10));
    shelf.expire();
    assert!(shelf.near().is_some());
    shelf.put(of(2_000));
    shelf.expire();
    assert!(shelf.near().is_none());
}

/// Busy from 70 % on, until it is below 30 %: what is tried leaves the loop
/// with less to do, and that must not end it.
#[test]
fn only_a_busy_loop_has_statements_tried() {
    let (mut load, loaded, mut at) = (Load::default(), std::sync::atomic::AtomicBool::new(false), 1_000);
    load.turn(0, at);
    for (percent, is) in [(10, false), (69, false), (70, true), (40, true), (30, true), (29, false), (60, false), (100, true), (0, false)] {
        for _ in 0..100 {
            at += 1;
            if let Some(share) = load.turn(percent * 10, at) {
                assert_eq!(share, percent);
                Load::tell(&loaded, share);
            }
        }
        assert_eq!(loaded.load(Ordering::Relaxed), is, "{percent} %");
    }
    // One long turn is not more than all of its time.
    at += 500;
    assert_eq!(load.turn(500_000, at), Some(100));
}
