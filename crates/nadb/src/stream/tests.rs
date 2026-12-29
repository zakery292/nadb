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
