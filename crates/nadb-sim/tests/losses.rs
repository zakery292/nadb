use nadb_sim::{checker::Mode, parse_topology, run_seed, SimConfig};

#[test]
fn a_reply_in_flight_when_the_second_peer_crashes() {
    let r = run_seed(SimConfig::new(1243, Mode::Chaos, parse_topology("3d").unwrap()));
    assert!(!r.ok());
    assert_eq!(r.stats.gone_default, 0);
    assert!(r.violations.iter().any(|v| v.contains("OVERLAP BEFORE THE CONFIRMATION") && v.contains("Default WRITE req 1932")), "{:?}", r.violations);
}

#[test]
fn the_batch_counts_a_default_loss_and_exits_with_failure() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_nadb-sim"))
        .args(["--mode", "chaos", "--topology", "3d", "--start", "1243", "--seeds", "1", "--threads", "1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("1 of them wrong or lost something"), "{text}");
    assert!(text.contains("seed 1243: LOST, OVERLAP BEFORE THE CONFIRMATION"), "{text}");
}

#[test]
fn erased_stores_cannot_keep_confirmations_alive_in_the_checker() {
    let mut cfg = SimConfig::new(100003, Mode::Chaos, parse_topology("2d1w").unwrap());
    cfg.again = true;
    cfg.wipes = true;
    let r = run_seed(cfg);
    assert_eq!((r.stats.acks_default, r.stats.acks_instant), (87, 29));
    assert_eq!(r.stats.gone_default, 87);
    assert_eq!(r.violations.iter().filter(|v| v.contains("LOST Instant WRITE")).count(), 29);
}
