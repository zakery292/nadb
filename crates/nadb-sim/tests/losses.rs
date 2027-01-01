use nadb_sim::{checker::Mode, parse_topology, run_seed, SimConfig};

/// Two of three data nodes crash close to each other, the third one is cut
/// off. Each of these lost confirmed writes until a write in memory had to be
/// with all three (1 January 2027).
#[test]
fn a_second_crash_loses_nothing_confirmed() {
    for seed in [1243, 50157023, 50202764, 50203448] {
        let r = run_seed(SimConfig::new(seed, Mode::Chaos, parse_topology("3d").unwrap()));
        assert!(r.ok(), "seed {seed}: {:?}", r.violations);
        assert_eq!((r.stats.default_losses.total(), r.stats.instant_losses.total()), (0, 0), "seed {seed}");
    }
}

/// (With disks that say they have written and have not: nothing else is known
/// to confirm a write when two of three are down already.)
#[test]
fn a_reply_in_flight_when_the_second_peer_crashes() {
    let r = run_seed(SimConfig { plant_no_flush: true, ..SimConfig::new(216, Mode::Chaos, parse_topology("3d").unwrap()) });
    assert!(!r.ok());
    assert_eq!(r.stats.default_losses.overlap, 2);
    assert!(r.violations.iter().any(|v| v.contains("OVERLAP BEFORE THE CONFIRMATION") && v.contains("Default WRITE req 2535")), "{:?}", r.violations);
}

#[test]
fn the_batch_counts_a_default_loss_and_exits_with_failure() {
    let text = batch(&["--start", "216", "--topology", "3d", "--plant-no-flush"]);
    assert!(text.contains("1 of them wrong or lost something"), "{text}");
    assert!(text.contains("default lost 6 of 172") && text.contains("  seed 216: ") && text.contains("LOST Instant WRITE"), "{text}");
}

#[test]
fn erased_stores_cannot_keep_confirmations_alive_in_the_checker() {
    let mut cfg = SimConfig::new(100003, Mode::Chaos, parse_topology("2d1w").unwrap());
    cfg.again = true;
    cfg.wipes = true;
    let r = run_seed(cfg);
    assert_eq!((r.stats.acks_default, r.stats.acks_instant), (87, 29));
    assert_eq!(r.stats.gone_default, 87);
    assert_eq!(r.stats.default_losses.total(), 87);
    assert_eq!(r.stats.instant_losses.total(), 29);
    assert_eq!(r.stats.default_losses.one_copy, 54);
    assert_eq!(r.stats.instant_losses.one_copy, 25);
    assert_eq!(r.violations.iter().filter(|v| v.contains("LOST Instant WRITE")).count(), 29);
}

fn batch(args: &[&str]) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nadb-sim"))
        .args(["--mode", "chaos", "--seeds", "1", "--threads", "1"])
        .args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn lost_requests_are_counted_even_when_the_example_is_a_stall() {
    let text = batch(&["--start", "100003", "--topology", "2d1w", "--again", "--wipes"]);
    assert!(text.contains("default lost 87 of 87 (1000.000 per 1000)"), "{text}");
    assert!(text.contains("instant lost 29 of 29 (1000.000 per 1000)"), "{text}");
    assert!(text.contains("wiped 29 (1000.000 per 1000)"), "{text}");
    assert!(text.contains("fast lost "), "{text}");
}

#[test]
fn an_overlap_is_in_the_total_even_when_the_excess_counter_is_zero() {
    let text = batch(&["--start", "216", "--topology", "3d", "--plant-no-flush"]);
    assert!(text.contains("default lost 6 of 172 (34.884 per 1000)"), "{text}");
    assert!(text.contains("overlap 2 (11.628 per 1000)"), "{text}");
    assert!(text.contains("unexplained 0 (0.000 per 1000)"), "{text}");
}

#[test]
fn a_wait_for_a_person_cannot_skip_the_loss_check() {
    // The last fast confirmation (request 1065, position 258) was on
    // the erased node. The other data node stops at position 246.
    let mut cfg = SimConfig::new(24, Mode::SingleFault, parse_topology("2d1w").unwrap());
    cfg.wipes = true;
    let r = run_seed(cfg);
    assert_eq!(r.stats.waits, 1);
    assert_eq!(r.stats.lost_fast, 7);
    assert_eq!(r.stats.instant_losses.wiped, 2);
    assert_eq!(r.stats.default_losses.one_copy, 3);
    assert_eq!(r.stats.instant_losses.one_copy, 2);
}

#[test]
fn erasure_of_the_only_copy_is_visible_even_when_waiting_is_correct() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nadb-sim"))
        .args(["--wipes", "--start", "24", "--seeds", "1", "--threads", "1"])
        .output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let reason = "confirmed on ONE data copy (the other data node was away), that disk erased";
    for expected in [
        format!("{reason} 3 (21.429 per 1000)"),
        format!("{reason} 2 (40.000 per 1000)"),
        "fast lost 7 of 62 (112.903 per 1000)".to_owned(),
    ] {
        assert!(text.contains(&expected), "{text}");
    }
}

#[test]
fn a_lost_instant_write_without_an_erased_disk_is_a_fault() {
    let three = parse_topology("3d").unwrap();
    for seed in 1..=40 {
        let mut cfg = SimConfig::new(seed, Mode::Chaos, three.clone());
        cfg.plant_no_flush = true;
        let r = run_seed(cfg);
        let lost = &r.stats.instant_losses;
        if lost.total() > 0 {
            assert_eq!(lost.unexplained, lost.total());
            assert!(!r.ok());
            return;
        }
    }
    panic!("the planted flush failure caused no loss");
}
