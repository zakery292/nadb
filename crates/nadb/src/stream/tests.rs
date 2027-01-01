use super::*;

#[test]
fn stream_progress_is_client_bytes_over_delivery_time() {
    let sec = Duration::from_secs;
    let mut p = Progress::default();
    assert!(p.allowed(sec(59), true));
    assert!(!p.allowed(sec(60), true));
    assert!(p.allowed(sec(60), false));
    p.last = sec(119);
    p.bytes = 120 * 65536 - 1;
    assert!(p.allowed(sec(119), true));
    assert!(!p.allowed(sec(120), false));
    p.bytes += 1;
    assert!(p.allowed(sec(120), true));
    p.last = sec(240);
    p.bytes *= 2;
    assert!(p.allowed(sec(240), true));
    assert!(!p.allowed(sec(241), true));
}

#[test]
fn stream_lease_and_round_are_checked_at_release() {
    let mut p = Proof { term: 8, until: 30, round: 0 };
    assert_eq!(p.permits(8, 8, 29, 27), Some(true));
    assert_eq!(p.permits(8, 8, 30, 27), Some(false));
    p.round = 28;
    assert_eq!(p.permits(8, 8, 31, 27), Some(true));
    assert_eq!(p.permits(8, 8, 31, 29), Some(false));
    p.until = 60;
    assert_eq!(p.permits(8, 8, 32, 29), Some(true));
    assert_eq!(p.permits(8, 9, 32, 29), None);
    assert_eq!(p.permits(9, 8, 32, 29), None);
    p.term = 0;
    assert_eq!(p.permits(8, 8, 33, 31), None);
}

#[test]
fn stream_disk_pressure_begins_above_write_refusal() {
    assert!(!pressure(0, 0));
    assert!(!pressure(111, 100));
    assert!(pressure(110, 100));
    assert!(pressure(99, 100));
    assert!(!pressure((2 << 30) + (129 << 20), 2 << 30));
}

/// A result of one row is three frames through one slot. The producer slept
/// 1 ms whenever the slot was taken, so at least 1 ms for each such SELECT.
#[test]
fn a_taken_frame_wakes_the_producer() {
    let dir = std::env::temp_dir().join(format!("nadb-stream-wake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = nadb_store::Store::open(&dir, crate::order::options()).unwrap();
    let pins = store.view(0).ok().unwrap().pins();
    let control = Arc::new(Control { gate: Default::default(), term: 1, timeout: 0, tx: None, due: None, pins, stop: Default::default(), disk: AtomicBool::new(false) });
    let (reply, answers) = crate::answer::channel();
    let c = control.clone();
    let made = std::thread::spawn(move || {
        let mut out = Output::new(reply, c, 1);
        out.fields(&ResultSet::default()).unwrap();
        // As long as nobody takes a frame, the slot stays full.
        let mut waits = Vec::new();
        for _ in 0..200 {
            let t = Instant::now();
            out.put(Frame::new(b'R', 1).unwrap()).unwrap();
            waits.push(t.elapsed());
        }
        waits.sort();
        waits[100]
    });
    let input = answers.recv().unwrap().stream.take().unwrap();
    for _ in 0..201 {
        input.next(Duration::from_secs(5)).unwrap();
    }
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
    let median = made.join().unwrap();
    assert!(median < Duration::from_micros(900), "{median:?}");
}

#[test]
fn local_page_waits_for_completion_and_still_needs_a_live_proof() {
    let dir = std::env::temp_dir().join(format!("nadb-stream-page-{}", std::process::id()));
    let store = nadb_store::Store::open(&dir, crate::order::options()).unwrap();
    let meta = ResultSet {
        columns: vec![nadb_sql::query::Column::computed("v".into())],
        flags: vec![0],
        ..Default::default()
    };
    for rows in [0, 1, 50] {
        let pins = store.view(0).ok().unwrap().pins();
        let control = Arc::new(Control { gate: Default::default(), term: 1, timeout: 0, tx: None, due: None, pins, stop: Default::default(), disk: AtomicBool::new(false) });
        control.gate.publish(1, u64::MAX);
        let (reply, answers) = crate::answer::local_channel();
        let mut out = Output::new(reply, control.clone(), 1);
        out.page_fields(&meta).unwrap();
        for _ in 0..rows {
            out.row(vec![Value::Bytes(vec![42; 384])]).unwrap();
        }
        assert!(out.started() && out.send.is_none());
        assert!(answers.try_recv().is_err());
        out.finish(Ok(meta.clone()), &Default::default());
        let input = answers.recv().unwrap().stream.take().unwrap();
        let result = input.complete().unwrap();
        assert_eq!(result.fields, meta);
        assert_eq!(result.count, rows as u64);
        assert_eq!(result.rows.is_some(), rows > 0);
        if let Some(f) = &result.rows {
            assert_eq!(f.bytes.len(), rows * 388);
            assert!(f.bytes.capacity() < BATCH);
        }
        assert_eq!(input.control.release(boot_us()), Ok(()));
        control.gate.heard.store(2, Ordering::Release);
        assert_eq!(input.control.release(boot_us()), Err(LOST));
    }
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn local_page_overflow_keeps_every_row_in_order() {
    let dir = std::env::temp_dir().join(format!("nadb-stream-overflow-{}", std::process::id()));
    let store = nadb_store::Store::open(&dir, crate::order::options()).unwrap();
    let pins = store.view(0).ok().unwrap().pins();
    let control = Arc::new(Control { gate: Default::default(), term: 1, timeout: 0, tx: None, due: None, pins, stop: Default::default(), disk: AtomicBool::new(false) });
    let (reply, answers) = crate::answer::local_channel();
    let made = std::thread::spawn(move || {
        let mut out = Output::new(reply, control, 1);
        let meta = ResultSet { columns: vec![nadb_sql::query::Column::computed("v".into())], flags: vec![0], ..Default::default() };
        out.page_fields(&meta).unwrap();
        out.row(vec![Value::Bytes(vec![1])]).unwrap();
        out.row(vec![Value::Bytes(vec![2; BATCH])]).unwrap();
        out.finish(Ok(meta), &Default::default());
    });
    let input = answers.recv_timeout(Duration::from_secs(5)).unwrap().stream.take().unwrap();
    assert!(input.complete().is_none());
    let next = || input.next(Duration::from_secs(5)).unwrap();
    assert_eq!(next().kind, b'F');
    assert_eq!(next().bytes, [1, 0, 0, 0, 1]);
    assert_eq!(&next().bytes[4..], &[2; BATCH]);
    assert_eq!(next().kind, b'E');
    made.join().unwrap();
    drop(input);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A read on its connection's own thread goes by the lease alone.
#[test]
fn a_lease_ends_with_its_time_its_term_and_a_higher_one() {
    let (g, later) = (Gate::default(), boot_us() + 60_000_000);
    assert!(!g.leased(0) && !g.leased(3));
    g.publish(3, later);
    assert!(g.leased(3) && !g.leased(2) && !g.leased(4));
    g.publish(3, boot_us());
    assert!(!g.leased(3), "its time is over");
    g.confirmed(3, later);
    assert!(!g.leased(3), "a round is no lease");
    g.publish(3, later);
    g.heard.store(4, Ordering::Release);
    assert!(!g.leased(3), "another one may lead");
    g.heard.store(3, Ordering::Release);
    assert!(g.leased(3));
    g.publish(0, 0);
    assert!(!g.leased(3) && !g.leased(0), "it was given up");
}

/// A joined or summed answer goes as typed rows if it fits one page; what only
/// JSON can tell, or is too much, is left as it was.
#[test]
fn an_answer_made_as_a_whole_goes_without_json() {
    let col = |kind, whole| nadb_sql::query::Column { kind, whole, ..nadb_sql::query::Column::computed("v".into()) };
    let int = Some(Kind::Int { bits: 64, unsigned: false });
    let of = |c: nadb_sql::query::Column, rows: Vec<Vec<Value>>| ResultSet { columns: vec![c], flags: vec![0], rows, ..Default::default() };
    let try_it = |rs: &ResultSet| {
        let control = Control::alone(Default::default(), 1, 0, None, Default::default());
        control.gate.publish(1, u64::MAX);
        let (reply, answers) = crate::answer::local_channel();
        let (mut out, mut left) = (Output::page(reply, control, 1), rs.clone());
        out.whole(&mut left).unwrap();
        if !out.started() {
            assert_eq!(&left, rs);
            return None;
        }
        assert!(answers.try_recv().is_err());
        out.finish(Ok(left), &Default::default());
        let input = answers.recv().unwrap().stream.take().unwrap();
        let c = input.complete().unwrap();
        Some((c.count, c.rows.as_ref().map(|f| f.bytes.clone()).unwrap_or_default()))
    };
    let cells = |n: i64| vec![vec![Value::Int(n)], vec![Value::Null]];
    let bytes = [&2u32.to_le_bytes()[..], b"42", &u32::MAX.to_le_bytes()].concat();
    assert_eq!(try_it(&of(col(int.clone(), None), cells(42))), Some((2, bytes.clone())));
    assert_eq!(try_it(&of(col(None, Some(false)), cells(42))), Some((2, bytes)));
    assert_eq!(try_it(&of(col(int.clone(), None), vec![])), Some((0, vec![])));
    // Not known what it is; FOUND_ROWS(); more than a page.
    assert_eq!(try_it(&of(col(None, None), cells(1))), None);
    assert_eq!(try_it(&of(col(None, Some(false)), vec![vec![Value::Text("5".into())]])), None);
    assert_eq!(try_it(&ResultSet { found: Some(9), ..of(col(int.clone(), None), cells(1)) }), None);
    assert_eq!(try_it(&of(col(int, None), vec![vec![Value::Int(1)]; 1000])), None);
}
