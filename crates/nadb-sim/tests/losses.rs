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
