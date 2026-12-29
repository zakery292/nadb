use nadb_sim::{checker::Mode, parse_topology, run_seed, SimConfig};

#[test]
fn a_reply_in_flight_when_the_second_peer_crashes() {
    let r = run_seed(SimConfig::new(1243, Mode::Chaos, parse_topology("3d").unwrap()));
    assert!(!r.ok());
    assert_eq!(r.stats.gone_default, 0);
    assert!(r.violations.iter().any(|v| v.contains("OVERLAP BEFORE THE CONFIRMATION") && v.contains("Default WRITE req 1932")), "{:?}", r.violations);
}
