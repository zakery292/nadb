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

/// One node at a time crashes, and some come back with an empty disk: what
/// they had confirmed still counts.
#[test]
fn wiped_nodes() {
    let mut failed = Vec::new();
    for topo in ["2d1w", "3d", "3d2w"] {
        let (mut rebuilt, mut waits) = (0, 0);
        for s in 1..61 {
            let r = run_seed(SimConfig { wipes: true, ..SimConfig::new(s, Mode::SingleFault, parse_topology(topo).unwrap()) });
            rebuilt += r.stats.rebuilds;
            waits += r.stats.waits;
            if !r.ok() {
                failed.push((topo, s, r.violations[0].clone()));
            }
        }
        assert!(waits <= if topo == "3d" { 0 } else { 15 }, "{topo}: {waits} runs ended waiting");
        assert!(rebuilt > 50, "{topo}: only {rebuilt} nodes came back without files");
    }
    assert!(failed.is_empty(), "{} failing seeds: {:#?}", failed.len(), &failed[..failed.len().min(8)]);
}

/// A node without files that had voted in a term nobody on its side knows of:
/// two leaders in one term, if it got a state and its vote back there.
#[test]
fn a_spent_vote_with_five_members() {
    let mut failed = Vec::new();
    for topo in ["5d", "4d1w", "3d2w"] {
        let mut rebuilt = 0;
        for s in 1..31 {
            let r = run_seed(SimConfig { spent: true, ..SimConfig::new(s, Mode::SingleFault, parse_topology(topo).unwrap()) });
            rebuilt += r.stats.rebuilds;
            if !r.ok() {
                failed.push((topo, s, r.violations[0].clone()));
            }
        }
        assert!(rebuilt >= 15, "{topo}: the scenario came to its end only {rebuilt} times");
    }
    assert!(failed.is_empty(), "{} failing seeds: {:#?}", failed.len(), &failed[..failed.len().min(8)]);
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
