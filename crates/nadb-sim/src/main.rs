//! nadb-sim: run many seeds, or replay one.
//!
//!   nadb-sim --seeds 10000 [--start 1] [--mode single|chaos] [--topology 2d1w] [--threads 12]
//!   nadb-sim --seed 42 --verbose [--mode chaos]
//!   --wipes: some crashed nodes come back with an empty disk
//!   --spent: again and again, a node loses its files that has voted in a term
//!     nobody on its side knows of (five members or more)
//!   --copies: again and again, the Peacekeeper changes while a node copies the
//!     state (three data nodes or more); --cut finish|drop: some take-overs of a
//!     copy are cut off, and the next start finishes them or drops the copy
//!   --late: again and again, the Peacekeeper stands still and is back while
//!     votes asked for in its absence are on their way over slow links
//!   --again (chaos): again and again, one node crashes and others lose their
//!     files while the Peacekeeper stays up, or is cut off and another leads
//!   --hand-overs: request a hand-over at random during the fault phase
//!   --mixed-versions: each start is of this version or of the one before `led`
//!   --doubles: messages are doubled on a full link too, as until 29 December
//!     2026 (a storm of the simulator's own making in some seeds)
//!   nadb-sim --seed 42 --fault-ms 3000 --trace run.jsonl   (timeline for viewer/index.html)
//!   read lease: --clock-skew 20 (clocks at 0.8 and 1.2), --short-restarts,
//!   --mixed-timeouts (each node its own election timeout),
//!   --lose-promise (some restarts find no promise file), and to see what
//!   breaks: --lease-percent 75, --plant-promise-now (without the file,
//!   only the election timeout of now is waited), --plant-no-flush (the disk
//!   says that it has flushed, and has not)
//!
//! A confirmed write that no store has at the end is LOST; KEPT BUT NOT
//! READABLE, if it is on a disk and no node leads who could go on without it;
//! and a `default` one is LOST, MORE FAILURES THAN PROMISED, if every node that
//! had it crashed since, and a majority was impaired at one time. A seed with
//! a lost `instant` write fails unless erasure accounts for every
//! flushed data copy. A default loss labelled OVERLAP BEFORE THE
//! CONFIRMATION also fails the seed. Totals include passing seeds.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nadb_sim::checker::Mode;
use nadb_sim::{parse_topology, run_seed, SimConfig};

fn losses(t: &nadb_sim::checker::Stats) {
    let rate = |n: u64, acks: u64| {
        if acks == 0 { return "n/a".to_owned(); }
        let per = 1000.0 * n as f64 / acks as f64;
        if n > 0 && per < 0.001 { format!("{per:.6} per 1000") } else { format!("{per:.3} per 1000") }
    };
    for (name, acks, lost) in [
        ("default", t.acks_default, &t.default_losses),
        ("instant", t.acks_instant, &t.instant_losses),
    ] {
        println!("{name} lost {} of {acks} ({})", lost.total(), rate(lost.total(), acks));
        for (cause, n) in [
            ("overlap", lost.overlap), ("other excess", lost.excess),
            ("wiped", lost.wiped),
            ("  of which confirmed on ONE data copy (the other data node was away), that disk erased", lost.one_copy),
            ("  other wiped", lost.wiped - lost.one_copy),
            ("unexplained", lost.unexplained), ("kept but not readable (excluded)", lost.kept),
        ] {
            println!("  {cause} {n} ({})", rate(n, acks));
        }
    }
    println!("fast lost {} of {} ({})", t.lost_fast, t.acks_fast, rate(t.lost_fast, t.acks_fast));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let flag = |name: &str| args.iter().any(|a| a == name);

    let mode = match get("--mode").as_deref() {
        None | Some("single") => Mode::SingleFault,
        Some("chaos") => Mode::Chaos,
        Some(m) => die(&format!("unknown mode {}", m)),
    };
    let topo_s = get("--topology").unwrap_or_else(|| "2d1w".into());
    let topology = parse_topology(&topo_s).unwrap_or_else(|| die("bad --topology, e.g. 2d1w, 3d, 4d1w"));
    let fault_ms: u64 = get("--fault-ms").map(|s| s.parse().unwrap()).unwrap_or(10_000);
    let heal_ms: u64 = get("--heal-ms").map(|s| s.parse().unwrap()).unwrap_or(5_000);
    let clients: usize = get("--clients").map(|s| s.parse().unwrap()).unwrap_or(3);

    let lease_percent: u64 = get("--lease-percent").map(|s| s.parse().unwrap()).unwrap_or(50);
    let clock_skew: u64 = get("--clock-skew").map(|s| s.parse().unwrap()).unwrap_or(0);
    let mixed_timeouts = flag("--mixed-timeouts");
    let (short_restarts, lose_promise, plant_promise_now) = (flag("--short-restarts"), flag("--lose-promise"), flag("--plant-promise-now"));
    // Some crashed nodes come back with an empty disk.
    let wipes = flag("--wipes");
    let spent = flag("--spent");
    let copies = flag("--copies");
    let hand_overs = flag("--hand-overs");
    let late = flag("--late");
    let plant_no_flush = flag("--plant-no-flush");
    let ask_silent = get("--ask-silent-ms").map(|v| if v == "never" { u64::MAX } else { v.parse::<u64>().unwrap() * 1_000 });
    let (again, mixed_versions) = (flag("--again"), flag("--mixed-versions"));
    let doubles = flag("--doubles");
    let cut = get("--cut").map(|c| c == "drop");
    let mk = move |seed: u64, verbose: bool| {
        let mut c = SimConfig::new(seed, mode, topology.clone());
        c.fault_time = fault_ms * 1_000;
        c.heal_time = heal_ms * 1_000;
        c.clients = clients;
        c.verbose = verbose;
        c.lease_percent = lease_percent;
        c.clock_skew_pct = clock_skew;
        c.short_restarts = short_restarts;
        c.lose_promise = lose_promise;
        c.plant_promise_now = plant_promise_now;
        c.mixed_timeouts = mixed_timeouts;
        c.wipes = wipes;
        c.spent = spent;
        c.copies = copies;
        c.hand_overs = hand_overs;
        c.late = late;
        c.doubles = doubles;
        c.cut = cut;
        c.plant_no_flush = plant_no_flush;
        c.ask_silent = ask_silent;
        c.again = again;
        c.mixed_versions = mixed_versions;
        c
    };

    if let Some(seed) = get("--seed") {
        let seed: u64 = seed.parse().unwrap_or_else(|_| die("bad --seed"));
        let mut cfg = mk(seed, flag("--verbose"));
        let trace_file = get("--trace");
        cfg.trace = trace_file.is_some();
        let r = run_seed(cfg);
        if let (Some(f), Some(t)) = (trace_file, &r.timeline) {
            std::fs::write(&f, t).unwrap_or_else(|e| die(&format!("cannot write {}: {}", f, e)));
            eprintln!("timeline: {} ({} lines); open viewer/index.html and load it", f, t.lines().count());
        }
        println!("seed {} {:?} {}: {}", seed, mode, topo_s, if r.ok() { "OK" } else { "FAILED" });
        println!("{:#?}", r.stats);
        losses(&r.stats);
        for v in &r.violations {
            println!("  {}", v);
        }
        std::process::exit(if r.ok() { 0 } else { 1 });
    }

    let seeds: u64 = get("--seeds").map(|s| s.parse().unwrap()).unwrap_or(1_000);
    let start: u64 = get("--start").map(|s| s.parse().unwrap()).unwrap_or(1);
    let threads: usize = get("--threads")
        .map(|s| s.parse().unwrap())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));

    std::panic::set_hook(Box::new(|_| {})); // panics are reported per seed
    let next = Arc::new(AtomicU64::new(start));
    let failures = Arc::new(Mutex::new(Vec::new()));
    let totals = Arc::new(Mutex::new(nadb_sim::checker::Stats::default()));
    let t0 = std::time::Instant::now();
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let (next, failures, totals, mk) = (next.clone(), failures.clone(), totals.clone(), mk.clone());
            std::thread::spawn(move || loop {
                let s = next.fetch_add(1, Ordering::Relaxed);
                if s >= start + seeds {
                    break;
                }
                let r = run_seed(mk(s, false));
                let mut t = totals.lock().unwrap();
                t.acks_fast += r.stats.acks_fast;
                t.acks_default += r.stats.acks_default;
                t.acks_instant += r.stats.acks_instant;
                t.acks_degraded += r.stats.acks_degraded;
                t.crashes += r.stats.crashes;
                t.lost_unflushed_ops += r.stats.lost_unflushed_ops;
                t.rollbacks += r.stats.rollbacks;
                t.overwritten_default += r.stats.overwritten_default;
                t.overwritten_fast += r.stats.overwritten_fast;
                t.gone_default += r.stats.gone_default;
                t.lost_fast += r.stats.lost_fast;
                t.default_losses.add(&r.stats.default_losses);
                t.instant_losses.add(&r.stats.instant_losses);
                t.events += r.stats.events;
                t.compactions += r.stats.compactions;
                t.snapshots += r.stats.snapshots;
                t.rebuilds += r.stats.rebuilds;
                t.waits += r.stats.waits;
                t.votes_again += r.stats.votes_again;
                t.hand_over_requests += r.stats.hand_over_requests;
                t.hand_overs += r.stats.hand_overs;
                t.fast_handed += r.stats.fast_handed;
                t.successions += r.stats.successions;
                t.stalls += r.stats.stalls;
                t.quiet_spans += r.stats.quiet_spans;
                t.quiet_us += r.stats.quiet_us;
                t.quiet_longest = t.quiet_longest.max(r.stats.quiet_longest);
                t.max_term = t.max_term.max(r.stats.max_term);
                drop(t);
                if !r.ok() {
                    failures.lock().unwrap().push((s, r.violations));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let mut f = failures.lock().unwrap();
    f.sort_by_key(|x| x.0);
    let t = totals.lock().unwrap();
    println!(
        "{} seeds ({}..{}) {:?} {} in {:.1}s: {} failed",
        seeds, start, start + seeds - 1, mode, topo_s, t0.elapsed().as_secs_f64(), f.len()
    );
    println!(
        "  acks fast/default/instant {}/{}/{} (degraded {}), crashes {}, unflushed ops lost {}, rollbacks {}, overwritten default/fast {}/{}, compactions {}, snapshots {}, rebuilt {}, waiting for a person {}, votes while recovering {}, waiting without need {}, events {}",
        t.acks_fast, t.acks_default, t.acks_instant, t.acks_degraded, t.crashes, t.lost_unflushed_ops,
        t.rollbacks, t.overwritten_default, t.overwritten_fast, t.compactions, t.snapshots, t.rebuilds, t.waits, t.votes_again, t.stalls, t.events
    );
    if hand_overs {
        println!("  hand-overs requested {}, released {}, target won next term {}, Fast confirmations in released terms {}",
            t.hand_over_requests, t.hand_overs, t.successions, t.fast_handed);
    }
    println!("  no write confirmed for 1 s or more, during the faults: {} times, {:.0} s of {:.0} s, longest {:.1} s",
        t.quiet_spans, t.quiet_us as f64 / 1e6, (seeds * fault_ms) as f64 / 1e3, t.quiet_longest as f64 / 1e6);
    // (First the runs with something wrong or lost: one that only stands still
    // may have to.)
    let only_stands = |v: &String| v.contains("LIVENESS") || v.starts_with("node ") || v.starts_with("CONVERGENCE") || v.starts_with("KEPT");
    let wrong = |v: &Vec<String>| v.iter().find(|v| !only_stands(v)).cloned();
    let mut worst: Vec<(u64, String)> = f.iter().filter_map(|(s, v)| Some((*s, wrong(v)?))).collect();
    if !f.is_empty() {
        println!("  {} of them wrong or lost something, the others only stand still", worst.len());
        worst.extend(f.iter().filter(|(_, v)| wrong(v).is_none()).map(|(s, v)| (*s, v.first().cloned().unwrap_or_default())));
    }
    for (s, v) in worst.iter().take(10) {
        println!("  seed {s}: {v}");
    }
    if let Some((s, _)) = worst.first() {
        println!("replay: nadb-sim --seed {} --verbose --mode {}", s, if mode == Mode::Chaos { "chaos" } else { "single" });
    }
    losses(&t);
    if !f.is_empty() {
        std::process::exit(1);
    }
}

fn die(msg: &str) -> ! {
    eprintln!("nadb-sim: {}", msg);
    std::process::exit(2)
}
