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
        for s in 1..81 {
            let r = run_seed(SimConfig { wipes: true, ..SimConfig::new(s, Mode::SingleFault, parse_topology(topo).unwrap()) });
            rebuilt += r.stats.rebuilds;
            waits += r.stats.waits;
            if !r.ok() {
                failed.push((topo, s, r.violations[0].clone()));
            }
        }
        assert!(waits <= if topo == "3d" { 0 } else { 15 }, "{topo}: {waits} runs ended waiting");
        assert!(rebuilt > 60, "{topo}: only {rebuilt} nodes came back without files");
    }
    assert!(failed.is_empty(), "{} failing seeds: {:#?}", failed.len(), &failed[..failed.len().min(8)]);
}

/// The Peacekeeper changes while a node copies the state: what the node
/// confirmed past the copy stays (until 29 December 2026: 10 of these 60
/// seeds failed). And cut off in the take-over, in any mode, the copy dropped
/// at the next start or not: nothing goes that was flushed by a majority.
#[test]
fn a_copy_while_the_peacekeeper_changes() {
    let mut failed = Vec::new();
    let mut copies = 0;
    for (mode, cut, seeds) in [(Mode::SingleFault, None, 60), (Mode::Chaos, Some(true), 30), (Mode::Chaos, Some(false), 30)] {
        for s in 1..=seeds {
            let r = run_seed(SimConfig { copies: true, cut, ..SimConfig::new(s, mode, parse_topology("3d").unwrap()) });
            copies += r.stats.snapshots;
            if !r.ok() {
                failed.push((cut, s, r.violations[0].clone()));
            }
        }
    }
    assert!(copies > 200, "only {copies} copies were taken over");
    assert!(failed.is_empty(), "{} failing seeds: {:#?}", failed.len(), &failed[..failed.len().min(8)]);
}

/// Copies, lost files, and a node cut off in the take-over, one failure at a
/// time: the group goes on and every node catches up. (Until 1 January 2027
/// 25 of 300 such runs of three stood still: the cut came while another node
/// was down. And with five, seeds 104 and 176, a node without files was given
/// the older copy it had been taking over, which was on the lost disk too.)
#[test]
fn a_copy_and_lost_files() {
    let run = |topo, s, cut_second| run_seed(SimConfig { copies: true, wipes: true, cut: Some(false), cut_second, ..SimConfig::new(s, Mode::SingleFault, parse_topology(topo).unwrap()) });
    let (mut failed, mut cuts, mut copies) = (Vec::new(), 0, 0);
    for (topo, seeds) in [("3d", (1..=60).collect::<Vec<u64>>()), ("2d1w", (1..=30).collect()), ("3d2w", vec![104, 176])] {
        for s in seeds {
            let r = run(topo, s, false);
            (cuts, copies) = (cuts + r.stats.cuts, copies + r.stats.snapshots);
            failed.extend(r.violations.first().map(|v| (topo, s, v.clone())));
        }
    }
    assert!(failed.is_empty(), "{} failing seeds: {:#?}", failed.len(), &failed[..failed.len().min(8)]);
    assert!(cuts > 30 && copies > 100, "only {cuts} cuts and {copies} copies");
    // Two at once, and the files of one or both gone: nobody can lead, as
    // fewer than a majority know what they confirmed (docs/02 §5, `nadb
    // go-on`). Each run that stands still has to be one of those.
    let mut waits = 0;
    for s in (2..=60).step_by(2) {
        let r = run("3d", s, true);
        if !r.ok() {
            waits += 1;
            assert!(r.stats.sure < 2 && r.stats.stalls == 0, "seed {s} stands still with {} nodes that may vote: {:?}", r.stats.sure, r.violations);
        }
    }
    assert!(waits > 0, "no run has the case any more: find other seeds");
}

/// The Peacekeeper stands still and is back while votes asked for in its
/// absence are on their way: no old answer under its lease (until 29 December
/// 2026: 3 of the 60 seeds and 2 of the 80 failed).
#[test]
fn a_peacekeeper_is_back_while_votes_are_on_their_way() {
    let mut failed = Vec::new();
    for (topo, seeds) in [("3d", 60), ("2d1w", 80)] {
        for s in 1..=seeds {
            let r = run_seed(SimConfig { late: true, ..SimConfig::new(s, Mode::SingleFault, parse_topology(topo).unwrap()) });
            if !r.ok() {
                failed.push((topo, s, r.violations[0].clone()));
            }
        }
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

/// One node is back from a crash, another one without its files, the
/// Peacekeeper of before was up all the time: it gets the vote of the first
/// (until 29 December 2026 the group stood still: 15 of 500 of this
/// scenario; without that vote seed 285 does). Not if somebody led after it, and never does it lack
/// what was confirmed. Mixed with the version before: as before.
#[test]
fn the_vote_of_a_node_that_recovers() {
    let r = run_seed(SimConfig { copies: true, late: true, wipes: true, ..SimConfig::new(285, Mode::Chaos, parse_topology("3d").unwrap()) });
    assert!(r.ok(), "{:?}", r.violations);
    let mut failed = Vec::new();
    for (topo, mixed_versions) in [("3d", false), ("2d1w", false), ("3d", true), ("5d", false)] {
        let mut votes = 0;
        // A mixed group exercises the exception only when both peers speak
        // the new protocol. Seeds 1–60 give just three such votes.
        let seeds = if mixed_versions { 120 } else { 60 };
        for s in 1..=seeds {
            let r = run_seed(SimConfig { again: true, mixed_versions, ..SimConfig::new(s, Mode::Chaos, parse_topology(topo).unwrap()) });
            votes += r.stats.votes_again;
            let wrong = r.violations.iter().find(|v| ["VOTE OF", "LOST Instant", "ELECTION", "STALE", "PANIC", "the version before"].iter().any(|w| v.contains(w)));
            if let Some(v) = wrong.cloned().or((r.stats.stalls > 0).then(|| "it waits without need".into())) {
                failed.push((topo, mixed_versions, s, v));
            }
        }
        assert!(votes >= if mixed_versions { 4 } else { 20 }, "{topo} mixed_versions={mixed_versions}: only {votes} such votes");
    }
    assert!(failed.is_empty(), "{} failing seeds: {:#?}", failed.len(), &failed[..failed.len().min(8)]);
}

/// Two of three crashed and heard each other, the third one was up, had more,
/// and had answered only in rounds that were over: they went on without it, and
/// a confirmed write was gone (until 29 December 2026).
#[test]
fn a_third_node_that_answered_once() {
    let r = run_seed(SimConfig { copies: true, cut: Some(false), ..SimConfig::new(1220, Mode::SingleFault, parse_topology("3d").unwrap()) });
    assert!(r.ok(), "{:?}", r.violations);
}

/// The witness and one of two data nodes crash within 100 ms. With the
/// server's wait (10 s for a node that says nothing, crates/nadb) nothing is
/// lost; the simulator's own shorter wait lost 3 `default` writes here, which
/// shows that this seed still tests it (31 December 2026).
#[test]
fn two_crash_at_once_with_the_servers_wait() {
    let cfg = |ask_silent| SimConfig { ask_silent, ..SimConfig::new(22004, Mode::Chaos, parse_topology("2d1w").unwrap()) };
    let r = run_seed(cfg(Some(10_000_000)));
    assert!(r.ok(), "{:?}", r.violations);
    assert!(run_seed(cfg(None)).violations.iter().any(|v| v.contains("LOST")), "seed 22004 no longer has this case: find another");
}

/// The words for a write that no store has. 257: the `instant` ones are on the
/// disk of a node that waits. With a disk that only
/// says that it has flushed they are LOST, and nothing else is said of them.
#[test]
fn lost_or_only_not_readable() {
    let words = |cfg| {
        let v = run_seed(cfg).violations;
        let n = |start: &str| v.iter().filter(|v| v.starts_with(start)).count();
        (n("LOST Instant"), n("KEPT BUT NOT READABLE Instant"), n("LOST, MORE FAILURES THAN PROMISED: Default"), n("LOST Default"))
    };
    let three = |s| SimConfig::new(s, Mode::Chaos, parse_topology("3d").unwrap());
    // 78 and 97: at the end all three have lost their files, so it is right
    // that nobody goes on. (In versions before, one node still had some.)
    for (seed, said, down) in [(257, (0, 119, 0, 0), None), (78, (201, 0, 558, 0), Some(3)), (97, (110, 0, 323, 0), Some(3))] {
        let cfg = || SimConfig { copies: true, late: true, wipes: true, ..three(seed) };
        assert_eq!(words(cfg()), said, "seed {seed}");
        let v = run_seed(cfg()).violations;
        if let Some(n) = down {
            assert_eq!(v.iter().filter(|v| v.ends_with("still down at the end")).count(), n, "seed {seed}: {v:?}");
        }
    }
    let (mut lost, mut kept) = (0, 0);
    for s in 1..41 {
        let w = words(SimConfig { plant_no_flush: true, ..three(s) });
        lost += (w.0 > 0) as u32;
        kept += w.1;
    }
    assert!(lost > 5 && kept == 0, "{lost} seeds with a loss, {kept} writes said to be kept");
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
