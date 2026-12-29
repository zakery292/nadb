//! Separate process because all queries share one result pool.
use nadb_sql::query::{result_bytes, set_result_limit, Charge};

#[test]
fn refusals_leave_the_counter_unchanged_and_short_results_fit() {
    const MIB: usize = 1 << 20;
    set_result_limit(256 * MIB);
    let charge = Charge::default();
    charge.add(2 * MIB).unwrap();
    let before = result_bytes();
    let err = charge.add(256 * MIB).unwrap_err();
    assert_eq!(result_bytes(), before);
    assert!(err.contains("waited 0 ms"), "{err}");
    drop(charge);
    assert_eq!(result_bytes(), 0);

    // No actual payload allocations. Hold all successful charges together
    // until every competing worker has tried for its two MiB.
    let workers: Vec<_> = (0..200).map(|_| std::thread::spawn(|| {
        let medium = Charge::default();
        let accepted = medium.add(2 * MIB).is_ok();
        (medium, accepted)
    })).collect();
    let held: Vec<_> = workers.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(held.iter().filter(|(_, ok)| *ok).count(), 126);
    assert_eq!(result_bytes(), 252 * MIB);
    let short = Charge::default();
    short.add(4096).unwrap();
    assert!(short.add(usize::MAX).is_err());
    assert_eq!(result_bytes(), 252 * MIB + 4096);
    drop((held, short));
    assert_eq!(result_bytes(), 0);

    // An answer made of many short rows cannot grow into the reserve.
    let big = Charge::default();
    big.add(251 * MIB).unwrap();
    for _ in 0..256 { big.add(4096).unwrap(); }
    assert!(big.add(1).is_err());
    assert_eq!(result_bytes(), 252 * MIB);
    let small = Charge::default();
    small.add(4096).unwrap();
    assert!(small.add(2 * MIB).is_err());
    assert_eq!(result_bytes(), 252 * MIB + 4096);
    drop((small, big));
    assert_eq!(result_bytes(), 0);
}
