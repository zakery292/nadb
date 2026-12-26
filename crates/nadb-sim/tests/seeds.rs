//! Fast PR gate (charter T1). The long nightly runs use the `nadb-sim` binary.

use nadb_sim::checker::Mode;
use nadb_sim::{parse_topology, run_seed, SimConfig};

fn sweep(mode: Mode, topo: &str, seeds: std::ops::Range<u64>) {
    let topology = parse_topology(topo).unwrap();
    let mut failed = Vec::new();
    for s in seeds {
        let r = run_seed(SimConfig::new(s, mode, topology.clone()));
        if !r.ok() {
            failed.push((s, r.violations));
        }
    }
    assert!(failed.is_empty(), "{:?} {} failing seeds (replay with nadb-sim --seed N --verbose): {:#?}", mode, topo, failed);
}

#[test]
fn single_fault_2d1w() {
    sweep(Mode::SingleFault, "2d1w", 1..21);
}

#[test]
fn single_fault_3d() {
    sweep(Mode::SingleFault, "3d", 1..11);
}

#[test]
fn single_fault_4d1w() {
    sweep(Mode::SingleFault, "4d1w", 1..11);
}

#[test]
fn chaos_2d1w() {
    sweep(Mode::Chaos, "2d1w", 1..11);
}

/// The same seed must give the same run, event for event, or seeds are useless.
#[test]
fn deterministic() {
    for s in [1u64, 7, 42] {
        let mk = || SimConfig::new(s, Mode::Chaos, parse_topology("2d1w").unwrap());
        let (a, b) = (run_seed(mk()), run_seed(mk()));
        assert_eq!(a.trace_hash, b.trace_hash, "seed {} not deterministic", s);
        assert_eq!(a.stats.events, b.stats.events);
        assert_eq!(a.stats.acks_default, b.stats.acks_default);
    }
}

#[test]
fn topology_parse() {
    assert_eq!(parse_topology("2d1w").unwrap().len(), 3);
    assert_eq!(parse_topology("4d1w").unwrap().len(), 5);
    assert!(parse_topology("2w").is_none());
    assert!(parse_topology("x").is_none());
}
