//! Power cuts, kills and disk errors under the real log, hard state, store
//! and snapshot code (docs/00, T4). `NADB_POWER_SEEDS=100..200` runs other
//! seeds; scripts/power.sh runs many.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nadb_core::{Config, Durability, Entry, HardState, Index, Input, Message, Micros, Node, NodeId, NodeKind, Output, Role, SmallRng, Term};
use nadb_power::{any_fault, read_image, seeds, test_dir, write_image, Disk, Image, Op, Recorder};

use nadb_store::{Done, Job, Options, Store};

use crate::parts::{self, Dir};
use crate::{snapshot, start};
use crate::wal::{self, Wal};

// ---------------------------------------------------------------- the log

/// What the log should hold after one step.
#[derive(Clone, Debug)]
struct Log {
    base: (Index, Term),
    /// By index - 1; None: compacted away, or below a snapshot.
    entries: Vec<Option<Entry>>,
    /// Snapshots installed: entries and base must be of the same time.
    installs: u32,
}

impl Log {
    fn last(&self) -> Index {
        self.entries.len() as Index
    }
}

/// Every step of one life with when it began, and what was promised when.
struct Life {
    steps: Vec<(usize, Log)>,
    /// (changes seen, step): all up to the step is on the disk since then.
    synced: Vec<(usize, usize)>,
    base_synced: Vec<(usize, usize)>,
    hard: Vec<(usize, HardState)>,
    hard_synced: Vec<(usize, usize)>,
}

/// The value the last promise up to `n` changes was about.
fn promised(marks: &[(usize, usize)], n: usize) -> usize {
    marks.iter().rev().find(|(at, _)| *at <= n).map_or(0, |m| m.1)
}

impl Life {
    fn check(&self, n: usize, got: &((Index, Term), Vec<Entry>, HardState)) -> Result<(), String> {
        let (base, entries, hard) = got;
        let seen = |at: &usize| *at <= n;
        let from = promised(&self.synced, n);
        let steps: Vec<&Log> = self.steps[from..].iter().filter(|(at, _)| seen(at)).map(|(_, l)| l).collect();
        let bases: Vec<&Log> = self.steps[promised(&self.base_synced, n)..].iter().filter(|(at, _)| seen(at)).map(|(_, l)| l).filter(|l| l.base == *base).collect();
        if bases.is_empty() {
            return Err(format!("log base {base:?} is not one it had since the last was promised"));
        }
        let last = base.0 + entries.len() as Index;
        let least = steps.iter().map(|l| l.last()).min().unwrap();
        if last < least {
            return Err(format!("log ends at {last}, but up to {least} was on the disk"));
        }
        let fits = |l: &&&Log| {
            bases.iter().any(|b| b.installs == l.installs) && last <= l.last().max(base.0) && entries.iter().all(|e| l.entries[e.index as usize - 1].as_ref() == Some(e))
        };
        if !steps.iter().any(|l| fits(&l)) {
            let terms = |es: Vec<&Entry>| es.iter().map(|e| (e.index, e.term)).collect::<Vec<_>>();
            return Err(format!("log {base:?} + {:?} is no state it had; last {:?}", terms(entries.iter().collect()), terms(steps.last().unwrap().entries.iter().flatten().collect())));
        }
        if !self.hard[promised(&self.hard_synced, n)..].iter().any(|(at, h)| seen(at) && h == hard) {
            return Err(format!("term and vote went back to {hard:?}"));
        }
        Ok(())
    }
}

/// A seed's log: random work, a cut or a kill, and on from what was left.
/// `errors`: the disk also gives an error in each life, and takes writes in
/// parts; the node then stops, as `disk_loop` in server.rs does.
fn log_seed(seed: u64, dir: &Path, errors: bool) -> Result<(), String> {
    let mut rng = SmallRng::new(seed);
    let limit = [1_000, 3_000, 20_000][rng.below(3) as usize];
    let mut disk = Disk::new(&Image::new());
    write_image(dir, &Image::new());
    let mut term = 1;
    let sizes: Vec<usize> = (0..3).map(|_| [0, 10, 100, 443, 700, 4000][rng.below(6) as usize]).collect();
    let mut known: Option<((Index, Term), Vec<Entry>, HardState)> = None;
    // The life before, if a kill ended it: its promises are all there are
    // until the log is open again.
    let mut before: Option<(usize, Life)> = None;
    for life in 0..6 {
        let r = Recorder::start(dir);
        if seed % 3 == 0 {
            r.refuse(seed + life);
        }
        let hard = wal::load_hard_state(dir).map_err(|e| format!("life {life}: {e}"))?.unwrap_or_default();
        let (mut w, base, es) = Wal::open_with(dir, limit).map_err(|e| format!("life {life}: {e}"))?;
        if let Some(k) = &known {
            assert_eq!(*k, (base, es.clone(), hard), "opened twice, read twice");
        }
        let mut l = Log { base, entries: vec![None; base.0 as usize], installs: 0 };
        l.entries.extend(es.into_iter().map(Some));
        term = l.entries.iter().flatten().map(|e| e.term).max().unwrap_or(0).max(term).max(base.1).max(hard.term);
        let mut all = Life { steps: vec![(0, l.clone())], synced: vec![(0, 0)], base_synced: vec![(0, 0)], hard: vec![(0, hard)], hard_synced: vec![(0, 0)] };
        // From here on the node says of all of it that it is on its disk.
        let opened = r.count();
        let mut flushed = l.last();
        if errors {
            r.inject(Some(any_fault(&mut rng, 40)), Some(seed));
        }
        for _ in 0..rng.below(40) {
            let at = r.count();
            // (Zeros ahead of the records are only for speed.)
            let failed = || r.failed().filter(|op| !matches!(op, Op::Write { data, .. } if data.iter().all(|b| *b == 0)));
            macro_rules! must {
                ($what:expr) => {
                    match $what {
                        Err(_) if r.failed().is_some() => break,
                        Err(e) => return Err(format!("life {life}: {e}")),
                        Ok(_) if failed().is_some() => return Err(format!("life {life}: went on after an error at {:.80?}", failed())),
                        Ok(x) => x,
                    }
                };
            }
            match rng.below(100) {
                0..45 => {
                    let mut new = Vec::new();
                    let first = l.last() + 1;
                    for i in 0..1 + rng.below(5) {
                        let size = sizes[rng.below(3) as usize];
                        let e = Entry::new(term, first + i, (0..size).map(|_| rng.next_u64() as u8 | 1).collect());
                        l.entries.push(Some(e.clone()));
                        new.push(e);
                    }
                    all.steps.push((at, l.clone()));
                    must!(w.append(&new));
                }
                45..75 => {
                    must!(w.sync());
                    flushed = l.last();
                    all.synced.push((r.count(), all.steps.len() - 1));
                }
                75..85 if l.last() > l.base.0 => {
                    // Another leader: its entries go in the place of ours.
                    let from = l.last() - rng.below((l.last() - l.base.0).min(8));
                    term += 1;
                    l.entries.truncate(from as usize - 1);
                    all.steps.push((at, l.clone()));
                    flushed = flushed.min(l.last());
                    let e = Entry::new(term, from, vec![7; sizes[rng.below(3) as usize]]);
                    if rng.below(2) == 0 {
                        must!(w.truncate(from));
                    }
                    l.entries.push(Some(e.clone()));
                    all.steps.push((at, l.clone()));
                    must!(w.append(&[e]));
                }
                85..92 if flushed > l.base.0 => {
                    let to = flushed - rng.below(flushed - l.base.0);
                    l.base = (to, l.entries[to as usize - 1].as_ref().unwrap().term);
                    all.steps.push((at, l.clone()));
                    must!(w.set_base(l.base, rng.next_u64() >> 40));
                    all.base_synced.push((r.count(), all.steps.len() - 1));
                }
                92..94 => {
                    let to = l.base.0 + 1 + rng.below(20);
                    l.entries.truncate(l.base.0 as usize);
                    all.steps.push((at, l.clone()));
                    term += 1;
                    l = Log { base: (to, term), entries: vec![None; to as usize], installs: l.installs + 1 };
                    all.steps.push((at, l.clone()));
                    must!(w.install_base(l.base));
                    flushed = to;
                    all.synced.push((r.count(), all.steps.len() - 1));
                    all.base_synced.push((r.count(), all.steps.len() - 1));
                }
                94.. => {
                    term += rng.below(2);
                    let h = HardState { term, voted_for: (rng.below(2) == 0).then(|| rng.below(3) as u32) };
                    all.hard.push((at, h));
                    must!(wal::save_hard_state(dir, &h));
                    all.hard_synced.push((r.count(), all.hard.len() - 1));
                }
                _ => {}
            }
        }
        if rng.below(2) == 0 && r.failed().is_none() {
            drop(w); // writes what it had in memory, as a kill at another moment would
        } else {
            std::mem::forget(w);
        }
        let ops = r.stop();
        let killed = read_image(dir);
        // Cut everywhere a few times, then go on from one place.
        let end = ops.len();
        // (After a failed sync what the kernel shows may not be on the disk, ever.)
        let kill = rng.below(4) == 0 && !ops.iter().any(|op| matches!(op, Op::SyncFailed { .. }));
        // (A kill at the end is compared with the real files; others come in the
        // middle of a save or a job.)
        let on = if kill && rng.below(2) == 0 { end } else { rng.below(end as u64 + 1) as usize };
        let mut at: Vec<(usize, bool)> = (0..12).map(|_| (rng.below(end as u64 + 1) as usize, false)).collect();
        at.push((on, true));
        at.sort();
        let mut now = disk.clone();
        let mut done = 0;
        for (n, go_on) in at {
            ops[done..n].iter().for_each(|op| now.apply(op));
            done = n;
            if go_on && kill && n == end {
                assert!(now.now() == killed, "a change went past the file layer");
            }
            let image = if go_on && kill { now.now() } else { now.cut(&mut rng) };
            write_image(dir, &image);
            // (What was opened stands for itself until then.)
            let got = (|| {
                let hard = wal::load_hard_state(dir)?.unwrap_or_default();
                let (_, base, es) = Wal::open_with(dir, limit)?;
                Ok::<_, std::io::Error>((base, es, hard))
            })()
            .map_err(|e| format!("life {life}, cut at {n} of {end}: does not open: {e}"))?;
            let ok = match &before {
                Some((end, l)) if n < opened => l.check(*end, &got),
                _ => all.check(n, &got),
            };
            ok.map_err(|e| format!("life {life}, cut at {n} of {end} (kill {kill}): {e}"))?;
            if go_on {
                known = Some(got);
                disk = if kill { now.clone() } else { Disk::new(&image) };
            }
        }
        write_image(dir, &disk.now());
        before = match before {
            // Ended while it opened: what the life before promised still counts.
            Some(b) if kill && on < opened => Some(b),
            _ => kill.then_some((on, all)),
        };
    }
    Ok(())
}

/// Run a test for the seeds that found something and for `n` more, and name
/// those it fails for.
fn run(name: &str, found: &[u64], n: u64, test: impl Fn(u64, &Path) -> Result<(), String>) {
    crate::limits::files(); // (whole clusters in one process)
    let dir = test_dir(name);
    let mut bad = Vec::new();
    for seed in found.iter().copied().chain(seeds(n)) {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(seed, &dir))).unwrap_or_else(|p| {
            let text = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
            Err(format!("panic: {}", text.unwrap_or_default()))
        });
        if let Err(e) = r {
            eprintln!("{name}: seed {seed}: {e}");
            bad.push(seed);
        }
        nadb_store::disk::watch(&dir, None);
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(bad.is_empty(), "{name}: {} seeds failed: {:?}", bad.len(), &bad[..bad.len().min(20)]);
}

#[test]
fn power_cut_log() {
    run("log", &[0, 3, 65, 1, 6], 300, |seed, dir| log_seed(seed, dir, false));
}

#[test]
fn disk_errors_log() {
    run("log-errors", &[], 200, |seed, dir| log_seed(seed, dir, true));
}

// ------------------------------------------------------------ whole nodes
//
// Three nodes (two with data, a witness) of the real core, log, store and
// snapshot code, driven as server.rs drives them, on virtual time. The
// simulator (nadb-sim) has the same core on a model of a disk; here the disk
// is the real files and the power goes in the middle of a write.

const MS: Micros = 1000;

enum DiskOp {
    Append(Vec<Entry>),
    Truncate(Index),
    Flush(u64),
    Base(Index, Term, u64),
    Voted(u64),
    StoreIs(u64),
    Install(Index, Term),
}

enum Install {
    Fetching,
    Draining(Index, Term),
    Committing,
}

enum Ev {
    Peer(NodeId, Message),
    Flushed(u64),
}

struct Up {
    node: Node,
    wal: Wal,
    store: Store,
    disk: VecDeque<DiskOp>,
    jobs: [VecDeque<Job>; 3],
    done: VecDeque<Done>,
    apply: VecDeque<Entry>,
    install: Option<Install>,
    held: VecDeque<Ev>,
    /// Highest index the group had when this node started.
    behind: Index,
}

struct Machine {
    dir: PathBuf,
    kind: NodeKind,
    up: Option<Up>,
    rec: Arc<Recorder>,
    /// Its disk when it started; what came since is with the recorder.
    disk: Disk,
    back_at: Micros,
    life: u64,
    /// It has run: from now on its directory must be whole.
    founded: bool,
}

struct Group {
    rng: SmallRng,
    now: Micros,
    machines: Vec<Machine>,
    net: Vec<(Micros, NodeId, NodeId, u64, Message)>,
    cfg: Config,
    opts: Options,
    seg: u64,
    /// In percent: how often a thread that has work does a piece of it.
    speed: [u64; 5],
    /// Entries as applied first, by index - 1.
    chosen: Vec<Entry>,
    /// Confirmed: up to here nothing may change any more.
    firm: Index,
    /// Writes waiting for their answer.
    asked: BTreeMap<u64, Durability>,
    acked: [u64; 2],
    next_req: u64,
    /// All nodes may fail at once: only what `instant` confirmed must stay.
    all_at_once: bool,
    /// Machine whose next change to a file is cut off in the middle.
    armed: Option<(NodeId, Fall)>,
    /// This one's network is down until then.
    alone: (usize, Micros),
    cuts: u64,
    installs: u64,
    rollbacks: u64,
    /// Times the last writes were lost.
    lost: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fall {
    Kill,
    Power,
    /// The power of every machine, or now and then all but one.
    Site,
}

type Res<T = ()> = Result<T, String>;

impl Group {
    fn new(seed: u64, dir: &Path, all_at_once: bool) -> Group {
        let mut rng = SmallRng::new(seed);
        let kinds = [NodeKind::Data, NodeKind::Data, if rng.below(4) == 0 { NodeKind::Data } else { NodeKind::Witness }];
        write_image(dir, &Image::new());
        let machines = kinds.iter().enumerate().map(|(i, kind)| {
            let d = dir.join(i.to_string());
            fs::create_dir(&d).unwrap();
            let rec = Recorder::start(&d);
            Machine { dir: d, kind: *kind, up: None, rec, disk: Disk::new(&Image::new()), back_at: 0, life: 0, founded: false }
        });
        let machines = machines.collect();
        let mut speed = [0; 5];
        speed.iter_mut().for_each(|s| *s = [1, 5, 30, 100][rng.below(4) as usize]);
        speed[0] = speed[0].max(20); // (the log's: or nothing gets done)
        Group {
            cfg: Config { election_timeout: 150 * MS, heartbeat: 30 * MS, max_batch: [1, 3, 64][rng.below(3) as usize], ..Config::default() },
            opts: Options { mem_limit: 1 << (8 + rng.below(4)), max_tables: 2, history: 200, table_size: 1 << 10, level_base: 4 << 10, order: 1 },
            seg: [1_000, 4_000, 64_000][rng.below(3) as usize],
            now: 0, machines, net: Vec::new(), speed, chosen: Vec::new(), firm: 0, asked: BTreeMap::new(), acked: [0; 2], next_req: 1, all_at_once, armed: None, alone: (0, 0), cuts: 0, installs: 0, rollbacks: 0, lost: 0, rng,
        }
    }

    fn members(&self) -> Vec<(NodeId, NodeKind)> {
        self.machines.iter().enumerate().map(|(i, m)| (i as NodeId, m.kind)).collect()
    }

    /// As `serve` starts.
    fn start(&mut self, i: usize) -> Res {
        let (members, seed) = (self.members(), self.rng.next_u64());
        let behind = self.chosen.len() as Index;
        let (cfg, opts, seg, now) = (self.cfg.clone(), self.opts.clone(), self.seg, self.now);
        let m = &mut self.machines[i];
        let r = (|| -> std::io::Result<Up> {
            if !m.founded {
                // (Cut off in this before it said a word: once more.)
                crate::rebuild::found(&m.dir, i as NodeId, m.kind)?;
            }
            let (hard, wal, base, log) = open(&m.dir, i as NodeId, m.kind, seg)?;
            let fresh = hard == HardState::default() && log.is_empty() && base.0 == 0;
            let mut node = if fresh {
                Node::new(i as NodeId, members, cfg, now, seed)
            } else {
                Node::restore(i as NodeId, members, cfg, now, seed, hard, base, log)
            };
            let (before, on_disk) = wal::promise_at_start(&m.dir, fresh);
            node.promised_before(before, on_disk);
            let store = Store::open(&m.dir.join("store"), opts)?;
            if m.kind == NodeKind::Data && store.checkpoint() < base.0 {
                return Err(std::io::Error::other(format!("the store's checkpoint {} is behind the log base {}", store.checkpoint(), base.0)));
            }
            Ok(Up { node, wal, store, disk: VecDeque::new(), jobs: Default::default(), done: VecDeque::new(), apply: VecDeque::new(), install: None, held: VecDeque::new(), behind })
        })();
        m.up = Some(r.map_err(|e| format!("node {i} does not start: {e}"))?);
        Ok(())
    }

    /// Machine `i` stops, its files as they were after `keep` changes.
    fn stop(&mut self, i: usize, how: Fall, keep: Option<usize>) {
        let m = &mut self.machines[i];
        if let Some(up) = m.up.take() {
            std::mem::forget(up.wal); // no last write by it
        }
        let ops = m.rec.stop();
        ops[..keep.unwrap_or(ops.len())].iter().for_each(|op| m.disk.apply(op));
        let image = if how == Fall::Kill { m.disk.now() } else { m.disk.cut(&mut self.rng) };
        if how != Fall::Kill {
            m.disk = Disk::new(&image);
        }
        write_image(&m.dir, &image);
        m.life += 1;
        m.rec = Recorder::start(&m.dir);
        m.back_at = self.now + self.rng.below(400) * MS;
        self.cuts += 1;
    }

    /// If `i` is to fall: during what it did since it had made `before` changes.
    fn falls(&mut self, i: usize, before: usize) -> bool {
        let after = self.machines[i].rec.count();
        match self.armed {
            Some((m, how)) if m as usize == i && after > before => {
                self.armed = None;
                let at = before + self.rng.below((after - before) as u64 + 1) as usize;
                self.stop(i, how, Some(at));
                if how == Fall::Site {
                    let stays = self.rng.below(9) as usize;
                    self.alone = (stays, self.now + self.rng.below(3000) * MS);
                    for j in (0..self.machines.len()).filter(|j| *j != i && *j != stays) {
                        self.stop(j, how, None);
                    }
                    if self.rng.below(2) == 0 {
                        // The power is back everywhere at once.
                        let at = self.now + self.rng.below(200) * MS;
                        self.machines.iter_mut().for_each(|m| m.back_at = at);
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn up(&mut self, i: usize) -> &mut Up {
        self.machines[i].up.as_mut().unwrap()
    }

    fn step(&mut self, i: usize, input: Input) -> Res {
        let now = self.now;
        self.machines[i].founded = true;
        let outs = self.up(i).node.step(now, input);
        for out in outs {
            let dir = self.machines[i].dir.clone();
            let before = self.machines[i].rec.count();
            match out {
                Output::ReturnHeartbeat { to, msg } => {
                    // Independent of the normal connection's queue.
                    let split = now < self.alone.1 && (self.alone.0 == i || self.alone.0 == to as usize);
                    if self.rng.below(200) > 0 && !split {
                        let at = now + 100 + self.rng.below(900);
                        self.net.push((at, i as NodeId, to, self.machines[to as usize].life, msg));
                    }
                }
                Output::Send { to, msg } => {
                    // A connection keeps its order; one that breaks loses some.
                    let split = now < self.alone.1 && (self.alone.0 == i || self.alone.0 == to as usize);
                    if self.rng.below(200) > 0 && !split {
                        let last = self.net.iter().filter(|m| (m.1, m.2) == (i as NodeId, to)).map(|m| m.0).max().unwrap_or(0);
                        let at = last.max(now + 100 + self.rng.below(900));
                        let life = self.machines[to as usize].life;
                        self.net.push((at, i as NodeId, to, life, msg));
                    }
                }
                Output::SaveHardState(h) => {
                    let n = wal::save_hard_state(&dir, &h).map_err(|e| e.to_string())?;
                    self.up(i).disk.push_back(DiskOp::Voted(n));
                }
                Output::SavePromise(us) => {
                    if let Some(n) = wal::save_promise(&dir, us).map_err(|e| e.to_string())? {
                        self.up(i).disk.push_back(DiskOp::Voted(n));
                    }
                }
                Output::AppendLog { entries } => self.up(i).disk.push_back(DiskOp::Append(entries)),
                Output::TruncateLog { from } => self.up(i).disk.push_back(DiskOp::Truncate(from)),
                Output::Flush { seq } => self.up(i).disk.push_back(DiskOp::Flush(seq)),
                Output::LogBase { index, term } => {
                    let up = self.up(i);
                    up.disk.push_back(DiskOp::Base(index, term, up.store.durable_number()));
                }
                Output::Ack { req, index, level, .. } => {
                    if self.asked.remove(&req).is_some() {
                        self.acked[(level == Durability::Instant) as usize] += 1;
                        if level == Durability::Instant || !self.all_at_once {
                            self.firm = self.firm.max(index);
                        }
                    }
                }
                Output::Reject { req, .. } => {
                    self.asked.remove(&req);
                }
                Output::Apply { entry } => {
                    self.agree(i, &entry)?;
                    let up = self.up(i);
                    if up.node.role() == Role::Leader && up.apply.is_empty() {
                        apply(&mut up.store, entry);
                    } else {
                        up.apply.push_back(entry);
                    }
                }
                Output::Rollback { to } => {
                    if !self.all_at_once {
                        return Err(format!("node {i} takes committed writes back, to {to}"));
                    }
                    self.rollbacks += 1;
                    let up = self.up(i);
                    while up.apply.front().is_some_and(|e| e.index <= to) {
                        apply(&mut up.store, up.apply.pop_front().unwrap());
                    }
                    up.apply.clear();
                    up.store.rollback(to).map_err(|e| format!("node {i}: rollback to {to}: {e}"))?;
                    up.disk.push_back(DiskOp::StoreIs(up.store.durable_number()));
                }
                Output::FetchSnapshot { from, index, .. } => {
                    if self.up(i).install.is_none() {
                        let got = self.fetch(from as usize, &dir);
                        if self.falls(i, before) {
                            return Ok(());
                        }
                        self.up(i).install = Some(Install::Fetching);
                        let up = self.up(i);
                        match got {
                            Ok((at, term)) if at > up.store.applied() && at > up.node.snapshot_index() => up.install = Some(Install::Draining(at, term)),
                            _ => {
                                snapshot::drop_copy(&dir).map_err(|e| e.to_string())?;
                                up.install = None;
                                self.step(i, Input::SnapshotFailed { index })?;
                            }
                        }
                    }
                }
            }
            if self.falls(i, before) {
                return Ok(());
            }
        }
        Ok(())
    }

    /// `entry` is committed: is it what was committed there before?
    fn agree(&mut self, i: usize, entry: &Entry) -> Res {
        let at = entry.index as usize - 1;
        match self.chosen.get(at) {
            None => {
                assert_eq!(at, self.chosen.len(), "committed with a gap");
                self.chosen.push(entry.clone());
            }
            Some(e) if (e.term, e.checksum) == (entry.term, entry.checksum) => {}
            Some(e) => {
                if entry.index <= self.firm || !self.all_at_once {
                    return Err(format!("node {i} commits another entry at {} (term {}, was {}); confirmed up to {}", entry.index, entry.term, e.term, self.firm));
                }
                // The last writes are gone, and so must be all after them.
                self.lost += 1;
                self.chosen.truncate(at);
                self.chosen.push(entry.clone());
            }
        }
        Ok(())
    }

    fn fetch(&mut self, from: usize, dir: &Path) -> std::io::Result<(Index, Term)> {
        let no = || std::io::Error::other("no snapshot");
        let up = self.machines[from].up.as_ref().ok_or_else(no)?;
        let at = up.node.durable_index().min(up.store.applied());
        let term = up.node.term_of(at).ok_or_else(no)?;
        let view = up.store.view(at).map_err(|_| no())?;
        copy(view, term, dir)
    }

    /// One piece of work of one of the node's threads, if it has any.
    fn work(&mut self, i: usize, thread: usize) -> Res {
        let dir = self.machines[i].dir.clone();
        let before = self.machines[i].rec.count();
        let io = |e: std::io::Error| format!("node {i}: {e}");
        let mut then: Option<Input> = None;
        let up = self.up(i);
        match thread {
            0 => {
                let Some(op) = up.disk.pop_front() else { return Ok(()) };
                match op {
                    DiskOp::Append(es) => up.wal.append(&es).map_err(io)?,
                    DiskOp::Truncate(from) => up.wal.truncate(from).map_err(io)?,
                    DiskOp::Base(index, term, number) => up.wal.set_base((index, term), number).map_err(io)?,
                    DiskOp::Voted(n) => up.wal.voted(n).map_err(io)?,
                    DiskOp::StoreIs(n) => up.wal.store_is(n).map_err(io)?,
                    DiskOp::Flush(seq) => {
                        up.wal.sync().map_err(io)?;
                        then = Some(Input::FlushDone { seq });
                    }
                    DiskOp::Install(index, term) => {
                        up.wal.install_base((index, term)).map_err(io)?;
                        if self.falls(i, before) {
                            return Ok(());
                        }
                        snapshot::swap(&dir).map_err(io)?;
                        let opts = self.opts.clone();
                        self.installs += 1;
                        let up = self.up(i);
                        up.store = Store::open(&dir.join("store"), opts).map_err(io)?;
                        assert_eq!(up.store.checkpoint(), index, "installed store is not at the snapshot");
                        snapshot::settled(&dir, true).map_err(io)?;
                        up.install = None;
                        then = Some(Input::SnapshotInstalled { index, term });
                    }
                }
            }
            1..4 => {
                let Some(job) = up.jobs[thread - 1].pop_front() else { return Ok(()) };
                let d = job.run(&dir.join("store"));
                up.done.push_back(d);
            }
            _ => {
                if let Some(e) = up.apply.pop_front() {
                    apply(&mut up.store, e);
                }
            }
        }
        if self.falls(i, before) {
            return Ok(());
        }
        let Some(input) = then else { return Ok(()) };
        let up = self.up(i);
        if let (Input::FlushDone { seq }, Some(Install::Draining(..) | Install::Committing)) = (&input, &up.install) {
            up.held.push_back(Ev::Flushed(*seq));
            return Ok(());
        }
        let installed = matches!(input, Input::SnapshotInstalled { .. });
        self.step(i, input)?;
        while installed && self.machines[i].up.as_ref().is_some_and(|u| !u.held.is_empty()) {
            match self.up(i).held.pop_front().unwrap() {
                Ev::Peer(from, msg) => self.step(i, Input::Receive { from, msg })?,
                Ev::Flushed(seq) => self.step(i, Input::FlushDone { seq })?,
            }
        }
        Ok(())
    }

    /// Everything one node does in a millisecond.
    fn turn(&mut self, i: usize) -> Res {
        macro_rules! go_on {
            () => {
                if self.machines[i].up.is_none() {
                    return Ok(());
                }
            };
        }
        while let Some(at) = self.net.iter().position(|m| m.2 as usize == i && m.0 <= self.now) {
            let (_, from, _, life, msg) = self.net.remove(at);
            go_on!();
            if life != self.machines[i].life {
                continue;
            }
            match self.up(i).install {
                Some(Install::Draining(..) | Install::Committing) => self.up(i).held.push_back(Ev::Peer(from, msg)),
                _ => self.step(i, Input::Receive { from, msg })?,
            }
        }
        go_on!();
        while let Some(d) = self.up(i).done.pop_front() {
            self.up(i).store.finish(d).map_err(|e| format!("node {i}: store: {e}"))?;
        }
        let up = self.up(i);
        if let Some(Install::Draining(index, term)) = up.install {
            if !up.store.busy() {
                up.disk.push_back(DiskOp::Install(index, term));
                up.install = Some(Install::Committing);
            }
        }
        if up.install.is_none() && self.rng.below(50) == 0 {
            let keep = self.rng.below(20);
            let up = self.up(i);
            let done = if up.node.kind() == NodeKind::Data { up.store.durable_checkpoint() } else { up.node.commit_index() };
            let upto = done.min(up.node.last_index()).saturating_sub(keep);
            if upto > up.node.snapshot_index() {
                self.step(i, Input::Compact { upto })?;
            }
            go_on!();
        }
        if !matches!(self.up(i).install, Some(Install::Draining(..) | Install::Committing)) {
            self.step(i, Input::Tick)?;
        }
        for t in 0..5 {
            go_on!();
            let up = self.up(i);
            up.store.tidy();
            let jobs = if matches!(up.install, Some(Install::Committing)) { Vec::new() } else { up.store.take_jobs_upto(up.node.durable_index()) };
            for j in jobs {
                let kind = match j {
                    Job::Flush { .. } => 0,
                    Job::Compact { .. } => 1,
                    Job::Manifest { .. } => 2,
                };
                self.up(i).jobs[kind].push_back(j);
            }
            if self.rng.below(100) < self.speed[t] {
                self.work(i, t)?;
            }
        }
        go_on!();
        let up = self.up(i);
        if up.node.role() == Role::Leader {
            while let Some(e) = up.apply.pop_front() {
                apply(&mut up.store, e);
            }
        }
        Ok(())
    }

    fn leader(&self) -> Option<usize> {
        let up = |i: &usize| self.machines[*i].up.as_ref().is_some_and(|u| u.node.is_leader());
        (0..self.machines.len()).filter(up).max_by_key(|&i| self.machines[i].up.as_ref().unwrap().node.term())
    }

    fn write(&mut self) -> Res {
        let Some(l) = self.leader() else { return Ok(()) };
        let req = self.next_req;
        self.next_req += 1;
        let key = format!("k{:02}", self.rng.below(40));
        let payload = if self.rng.below(6) == 0 {
            crate::kv::encode(&crate::kv::Op::Del(key))
        } else {
            let pad = self.rng.below(200) as usize;
            crate::kv::encode(&crate::kv::Op::Put(key, format!("{req}:{}", "x".repeat(pad))))
        };
        let level = if self.rng.below(2) == 0 { Durability::Default } else { Durability::Instant };
        self.asked.insert(req, level);
        self.step(l, Input::Write { req, payload, level })
    }

    /// Every node is up and has all there is; nothing is under way.
    fn healthy(&self) -> bool {
        self.armed.is_none()
            && self.leader().is_some()
            && self.machines.iter().all(|m| {
                m.up.as_ref().is_some_and(|u| {
                    !u.node.is_recovering() && !u.node.below_vote_bar() && (self.all_at_once || u.node.last_index() >= u.behind) && u.install.is_none()
                })
            })
    }

    /// Each node's rows are what the committed writes make.
    fn check(&self) -> Res {
        for (i, m) in self.machines.iter().enumerate() {
            let Some(up) = m.up.as_ref().filter(|_| m.kind == NodeKind::Data) else { continue };
            let at = up.store.applied();
            let (mine, ours) = (up.node.term_of(at), self.chosen.get((at as usize).wrapping_sub(1)).map(|e| e.term));
            if self.all_at_once && at > 0 && mine.is_some() && mine != ours {
                continue; // cut off with writes the others lost: it will take them back
            }
            let mut want = BTreeMap::new();
            for e in self.chosen.iter().take(at as usize) {
                if let Some((k, v)) = e.payload.as_deref().and_then(|p| crate::kv::decode(p)) {
                    want.insert(k, v);
                }
            }
            let want: Vec<_> = want.into_iter().filter_map(|(k, v)| Some((k, v?))).collect();
            // (Without the index of each: rows of a snapshot all have its own.)
            let got: Vec<_> = up.store.scan(b"", None, u64::MAX, usize::MAX).map_err(|_| "too old")?.into_iter().map(|(k, _, v)| (k, v)).collect();
            if got != want {
                let show = |r: &(Vec<u8>, Vec<u8>)| String::from_utf8_lossy(&[&r.0[..], b" = ", &r.1[..r.1.len().min(12)]].concat()).into_owned();
                let miss = want.iter().find(|w| !got.contains(w)).map(show);
                let more = got.iter().find(|g| !want.contains(g)).map(show);
                return Err(format!("node {i} at {at} has other rows than were committed: misses {miss:?}, has {more:?} (key = request)"));
            }
        }
        Ok(())
    }

    fn tick(&mut self) -> Res {
        self.now += MS;
        for i in 0..self.machines.len() {
            if self.machines[i].up.is_none() && self.now >= self.machines[i].back_at {
                self.start(i)?;
                // The power may go again while it starts.
                if self.all_at_once && self.rng.below(10) == 0 {
                    let n = self.machines[i].rec.count();
                    let at = self.rng.below(n as u64 + 1) as usize;
                    self.stop(i, Fall::Power, Some(at));
                }
            }
            if self.machines[i].up.is_some() {
                self.turn(i)?;
            }
        }
        Ok(())
    }

    fn run(&mut self) -> Res {
        let busy = 2 + self.rng.below(10);
        let mut next_fault = 500 * MS;
        let mut writes = 0;
        while self.now < 6_000 * MS {
            if self.rng.below(busy) == 0 {
                self.write()?;
                writes += 1;
            }
            if self.now >= next_fault && self.armed.is_none() && (self.all_at_once || self.healthy()) {
                self.check()?;
                let how = match self.rng.below(4) {
                    0 => Fall::Kill,
                    1 | 2 if self.all_at_once => Fall::Site,
                    _ => Fall::Power,
                };
                let i = self.rng.below(3) as usize;
                if self.machines[i].up.is_some() {
                    self.armed = Some((i as NodeId, how));
                }
                next_fault = self.now + self.rng.below(800) * MS;
            }
            self.tick()?;
        }
        // Quiet: everything must come back and agree.
        self.armed = None;
        self.speed = [100; 5];
        for round in 0..2 {
            let until = self.now + 5_000 * MS;
            while self.now < until {
                if self.now % (100 * MS) == 0 {
                    self.write()?;
                }
                self.tick()?;
                let same = |m: &Machine| m.up.as_ref().is_some_and(|u| m.kind == NodeKind::Witness || (u.store.applied() == self.chosen.len() as Index && u.apply.is_empty()));
                if self.now + 4_000 * MS > until && self.healthy() && self.machines.iter().all(same) {
                    if (self.chosen.len() as Index) < self.firm {
                        return Err(format!("ends at {}, confirmed up to {}", self.chosen.len(), self.firm));
                    }
                    self.check()?;
                    if writes > 200 && self.acked[1] == 0 {
                        return Err("nothing was ever confirmed".into());
                    }
                    return Ok(());
                }
            }
            if round == 0 && self.all_at_once {
                // The group waits rather than lose something (doc 02 §3, a
                // second failure in a recovery): an operator starts it anew.
                (0..3).for_each(|i| self.stop(i, Fall::Kill, None));
            }
        }
        let at: Vec<_> = self.machines.iter().map(|m| m.up.as_ref().map(|u| (u.node.role(), u.node.is_recovering(), u.node.last_index(), u.store.applied(), u.install.is_some()))).collect();
        Err(format!("stuck: {} entries, nodes (role, recovering, last, applied, installing) {at:?}", self.chosen.len()))
    }
}

fn apply(store: &mut Store, e: Entry) {
    if e.index > store.applied() {
        if let Some((k, v)) = e.payload.as_deref().and_then(|p| crate::kv::decode(p)) {
            store.write(k, e.index, v);
        }
        store.set_applied(e.index);
    }
}

/// Send `view` over a real connection to `snapshot::fetch`.
fn copy(view: nadb_store::View, term: Term, dir: &Path) -> std::io::Result<(Index, Term)> {
    let l = TcpListener::bind("127.0.0.1:0")?;
    let addr = l.local_addr()?.to_string();
    let sender = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let mut line = String::new();
        BufReader::new(s.try_clone().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "SNAPSHOT\n");
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let send = std::thread::spawn(move || snapshot::send(view, term, &tx));
        let mut w = std::io::BufWriter::new(s);
        for frame in rx {
            crate::codec::write_frame(&mut w, &frame).unwrap();
        }
        w.flush().unwrap();
        send.join().unwrap().unwrap();
    });
    let got = snapshot::fetch(&addr, dir);
    sender.join().unwrap();
    got
}

fn swapped(dir: &Path) {
    while dir.join("store.old").exists() {
        std::thread::yield_now(); // its thread is not on our clock
    }
}

/// As `serve` opens a directory that is not empty.
fn open(dir: &Path, id: NodeId, kind: NodeKind, seg: u64) -> std::io::Result<(HardState, Wal, (Index, Term), Vec<Entry>)> {
    let seen = start::look(&dir.into(), id, kind)?.ok_or_else(|| std::io::Error::other("its directory is taken for an empty one"))?;
    start::open(dir, id, kind, seg, seen)
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn rows(s: &Store) -> Rows {
    s.scan(b"", None, u64::MAX, usize::MAX).unwrap().into_iter().map(|(k, _, v)| (k, v)).collect()
}

/// A node takes over another's state, or drops the copy and goes on; cut at
/// every change. It has its own state then or the other's, whole.
fn install_seed(seed: u64, dir: &Path) -> Res {
    let mut rng = SmallRng::new(seed);
    let opts = Options { mem_limit: 1 << 10, max_tables: 2, history: 0, table_size: 1 << 10, level_base: 4 << 10, order: 1 };
    write_image(dir, &Image::new());
    let from = test_dir("install-from");
    let mut other = Store::open(&from.join("store"), opts.clone()).unwrap();
    let mut fill = |s: &mut Store, range: std::ops::Range<u64>| {
        for v in range {
            s.write(format!("k{:03}", rng.below(80)).into_bytes(), v, (rng.below(5) > 0).then(|| format!("{v}").repeat(9).into_bytes()));
            s.set_applied(v);
            s.run_jobs_now().unwrap();
        }
    };
    let (mine, at) = (40 + seed % 7, 60 + seed % 40);
    fill(&mut other, 1..at + 1);
    let r = Recorder::start(dir);
    crate::rebuild::found(dir, 0, NodeKind::Data).unwrap();
    wal::save_hard_state(dir, &HardState { term: 2, voted_for: None }).unwrap();
    let (mut w, _, _) = Wal::open_with(dir, 1000).unwrap();
    w.append(&(1..=mine).map(|i| Entry::new(1, i, vec![1; 50])).collect::<Vec<_>>()).unwrap();
    w.sync().unwrap();
    let mut store = Store::open(&dir.join("store"), opts.clone()).unwrap();
    fill(&mut store, 1..mine + 1);
    let base = store.durable_checkpoint().min(20);
    w.set_base((base, 1), store.durable_number()).unwrap();
    let start = r.count();
    let (old, new) = (store.checkpoint(), rows(&other));
    let olds: Vec<Rows> = vec![store.view(old).unwrap().rows().collect()];
    let mut news = vec![(at, new)];
    copy(other.view(at).unwrap(), 2, dir).map_err(|e| e.to_string())?;
    if seed % 3 > 0 {
        w.install_base((at, 2)).unwrap();
        snapshot::swap(dir).unwrap();
        snapshot::settled(dir, true).unwrap();
    } else {
        // Not needed any more: the log had it all, up to the same entry.
        snapshot::drop_copy(dir).unwrap();
        w.append(&(mine + 1..=at + 5).map(|i| Entry::new(1, i, vec![1; 50])).collect::<Vec<_>>()).unwrap();
        w.sync().unwrap();
        fill(&mut store, mine + 1..at + 6);
        news.push((store.checkpoint(), store.view(store.checkpoint()).unwrap().rows().collect()));
        if store.durable_checkpoint() >= at {
            w.set_base((at, 1), store.durable_number()).unwrap();
        }
    }
    let done = r.count();
    let ops = r.stop();
    let mut disk = Disk::new(&Image::new());
    ops[..start].iter().for_each(|op| disk.apply(op));
    for n in start..=done {
        for _ in 0..4 {
            write_image(dir, &disk.cut(&mut rng));
            // (Now and then this start is cut off as well.)
            if rng.below(3) == 0 {
                let mut then = Disk::new(&read_image(dir));
                let r = Recorder::start(dir);
                open(dir, 0, NodeKind::Data, 1000).map_err(|e| format!("cut at {n} of {done}: {e}"))?;
                let ops = r.stop();
                ops[..rng.below(ops.len() as u64 + 1) as usize].iter().for_each(|op| then.apply(op));
                write_image(dir, &then.cut(&mut rng));
            }
            let (_, _, base, es) = open(dir, 0, NodeKind::Data, 1000).map_err(|e| format!("cut at {n} of {done}: {e}"))?;
            if parts::look(&dir.into(), 0, NodeKind::Data).ok() != Some(Dir::Whole) {
                return Err(format!("cut at {n} of {done}: its files are not whole"));
            }
            let s = Store::open(&dir.join("store"), opts.clone()).map_err(|e| format!("cut at {n} of {done}: store: {e}"))?;
            if nadb_store::order_of(&dir.join("store")).ok().flatten() != Some(opts.order) {
                return Err(format!("cut at {n} of {done}: the store lost the number of its order"));
            }
            let c = s.checkpoint();
            if c < base.0 {
                return Err(format!("cut at {n} of {done}: the store's checkpoint {c} is behind the log base {}", base.0));
            }
            let last = base.0 + es.len() as Index;
            if last < mine {
                return Err(format!("cut at {n} of {done}: the log ends at {last}, and it had confirmed up to {mine}"));
            }
            let whole = (c == old && base.0 < at && olds.contains(&rows(&s))) || news.iter().any(|(i, x)| *i == c && *x == rows(&s));
            if seed % 3 > 0 && c == at && base.0 < at {
                return Err(format!("cut at {n} of {done}: the copy at {at} is in place, but the log base is {}", base.0));
            }
            // (While the log takes in more, the store passes other states.)
            if !whole && (seed % 3 > 0 || c == old || n == done) {
                return Err(format!("cut at {n} of {done}: base {base:?}, log to {last}, store at {c}: neither its own state nor the other's"));
            }
        }
        if n < done {
            disk.apply(&ops[n]);
        }
    }
    let _ = fs::remove_dir_all(&from);
    Ok(())
}

#[test]
fn power_cut_install() {
    run("install", &[1, 0, 25], 30, install_seed);
}

/// An empty node takes another's state (rebuild.rs), cut at every change: a
/// start finds all of it, or knows that it has to begin again.
fn rebuild_seed(seed: u64, dir: &Path) -> Res {
    use crate::rebuild;
    let mut rng = SmallRng::new(seed);
    write_image(dir, &Image::new());
    let from = test_dir("rebuild-from");
    let mut other = Store::open(&from.join("store"), crate::order::options()).unwrap();
    let at = 5 + seed % 40;
    for v in 1..=at {
        other.write(format!("k{:03}", rng.below(20)).into_bytes(), v, Some(format!("{v}").repeat(9).into_bytes()));
        other.set_applied(v);
        other.run_jobs_now().unwrap();
    }
    let whole = rows(&other);
    let kind = if seed % 4 == 0 { NodeKind::Witness } else { NodeKind::Data };
    let r = Recorder::start(dir);
    // (The second time over what the first one left.)
    for round in 0..1 + seed % 2 {
        rebuild::begin(dir).unwrap();
        crate::order::claim(dir).unwrap();
        if kind == NodeKind::Data {
            copy(other.view(at).unwrap(), 2, dir).map_err(|e| e.to_string())?;
        }
        if round == seed % 2 {
            rebuild::complete(dir, 1, kind, (at, 2), 7).unwrap();
            swapped(dir);
        }
    }
    let done = r.count();
    let ops = r.stop();
    let mut disk = Disk::new(&Image::new());
    let mut filled = 0;
    for n in 0..=done {
        for _ in 0..4 {
            write_image(dir, &disk.cut(&mut rng));
            let bad = |e: String| format!("cut at {n} of {done}: {e}");
            if rebuild::needs_copy(&dir.into(), 1, kind).map_err(|e| bad(e.to_string()))? {
                if n == done {
                    return Err(bad("it is not done at the end".into()));
                }
                continue;
            }
            filled += 1;
            if !matches!(parts::look(&dir.into(), 1, kind), Ok(Dir::Whole)) {
                return Err(bad("its files are not whole".into()));
            }
            let (hard, _, base, es) = open(dir, 1, kind, 1000).map_err(|e| bad(e.to_string()))?;
            if hard != (HardState { term: 7, voted_for: Some(1) }) {
                return Err(bad(format!("its vote is {hard:?}")));
            }
            let s = Store::open(&dir.join("store"), crate::order::options()).map_err(|e| bad(e.to_string()))?;
            if base != (at, 2) || !es.is_empty() || kind == NodeKind::Data && (s.checkpoint() != at || rows(&s) != whole) {
                return Err(bad(format!("base {base:?}, {} entries, store at {}", es.len(), s.checkpoint())));
            }
        }
        if n < done {
            disk.apply(&ops[n]);
        }
    }
    assert!(filled > 0);
    let _ = fs::remove_dir_all(&from);
    Ok(())
}

/// The first start of this version on an older one's directory, or the first
/// of a new cluster, cut at every change: the next start is never refused, and
/// an older node is never taken for an empty one.
fn seal_seed(seed: u64, dir: &Path) -> Res {
    use crate::rebuild;
    let mut rng = SmallRng::new(seed);
    write_image(dir, &Image::new());
    let kind = if seed % 4 < 2 { NodeKind::Witness } else { NodeKind::Data };
    let older = seed % 2 == 0;
    let log: Vec<Entry> = (1..=30).map(|i| Entry::new(1, i, vec![1; 50])).collect();
    if older {
        rebuild::found(dir, 1, kind).unwrap();
        parts::as_older(dir, &HardState { term: 2, voted_for: Some(0) }, &log);
    }
    let first = read_image(dir);
    let r = Recorder::start(dir);
    if older {
        assert_eq!(parts::look(&dir.into(), 1, kind).unwrap(), Dir::Older);
        drop(Wal::open_with(dir, 1000).unwrap());
        parts::seal(dir, 1, kind).unwrap();
    } else {
        rebuild::found(dir, 1, kind).unwrap();
    }
    let done = r.count();
    let ops = r.stop();
    let mut disk = Disk::new(&first);
    for n in 0..=done {
        for _ in 0..4 {
            write_image(dir, &disk.cut(&mut rng));
            let bad = |e: String| format!("cut at {n} of {done}: {e}");
            let copy = rebuild::needs_copy(&dir.into(), 1, kind).map_err(|e| bad(e.to_string()))?;
            if copy && (older || n == done) {
                return Err(bad("taken for an empty one".into()));
            }
            if copy {
                continue;
            }
            if n == done && parts::look(&dir.into(), 1, kind).unwrap() != Dir::Whole {
                return Err(bad("not whole at the end".into()));
            }
            let (_, _, es) = Wal::open_with(dir, 1000).map_err(|e| bad(e.to_string()))?;
            if older && (es != log || wal::load_hard_state(dir).unwrap() != Some(HardState { term: 2, voted_for: Some(0) })) {
                return Err(bad(format!("{} entries", es.len())));
            }
        }
        if n < done {
            disk.apply(&ops[n]);
        }
    }
    Ok(())
}

/// An older version's directory has no `logbase` before its first
/// compaction. Its process was killed in the middle of that one, at every
/// change, and then the power is cut during the first start of this version,
/// at every change: the log is all there.
fn upgrade_seed(seed: u64, dir: &Path) -> Res {
    let mut rng = SmallRng::new(seed);
    write_image(dir, &Image::new());
    let log: Vec<Entry> = (1..=30).map(|i| Entry::new(1, i, vec![1; 50])).collect();
    crate::rebuild::found(dir, 1, NodeKind::Witness).unwrap();
    parts::as_older(dir, &HardState { term: 2, voted_for: Some(0) }, &log);
    let (second, base) = (2 + rng.below(20), 1 + rng.below(29));
    for (from, to) in [(1, second - 1), (second, 30)] {
        fs::write(dir.join(format!("wal/seg-{from:020}")), wal::older_records(&log[from as usize - 1..to as usize])).unwrap();
    }
    let mut disk = Disk::new(&read_image(dir));
    let r = Recorder::start(dir);
    wal::save_base(dir, (base, 1)).unwrap();
    let old = r.stop();
    for k in 0..=old.len() {
        write_image(dir, &disk.now());
        let r = Recorder::start(dir);
        open(dir, 1, NodeKind::Witness, 1000).map_err(|e| format!("killed at {k}: {e}"))?;
        let ops = r.stop();
        let mut now = disk.clone();
        for n in 0..=ops.len() {
            for _ in 0..4 {
                write_image(dir, &now.cut(&mut rng));
                let (_, _, b, es) = open(dir, 1, NodeKind::Witness, 1000).map_err(|e| format!("killed at {k} of {}, cut at {n} of {}: {e}", old.len(), ops.len()))?;
                if (b.0 != 0 && b.0 != base) || es != log[b.0 as usize..] {
                    return Err(format!("killed at {k}, cut at {n}: base {b:?} and {} entries", es.len()));
                }
            }
            if n < ops.len() {
                now.apply(&ops[n]);
            }
        }
        if k < old.len() {
            disk.apply(&old[k]);
        }
    }
    Ok(())
}

#[test]
fn power_cut_upgrade() {
    run("upgrade", &[], 40, upgrade_seed);
}

#[test]
fn power_cut_first_start() {
    run("seal", &[0, 0, 3], 24, seal_seed);
}

#[test]
fn power_cut_rebuild() {
    run("rebuild", &[1, 0, 25], 30, rebuild_seed);
}

fn group_seed(seed: u64, dir: &Path, all_at_once: bool) -> Res {
    let mut g = Group::new(seed, dir, all_at_once);
    let r = g.run().map_err(|e| format!("at {} ms, after {} falls: {e}", g.now / MS, g.cuts));
    if std::env::var("NADB_POWER_STATS").is_ok() {
        eprintln!("group {seed}: {} entries, {:?} confirmed (default, instant), {} falls, {} installs, {} rollbacks, {} times lost", g.chosen.len(), g.acked, g.cuts, g.installs, g.rollbacks, g.lost);
    }
    for m in &mut g.machines {
        if let Some(up) = m.up.take() {
            std::mem::forget(up.wal);
        }
        m.rec.stop();
    }
    r
}

/// One node at a time loses its power: nothing confirmed is lost, whatever the level.
#[test]
fn power_cut_one_node() {
    run("one", &[], 60, |seed, dir| group_seed(seed, dir, false));
}

/// All at once: `instant` writes stay, others may be lost from the end only.
#[test]
fn power_cut_all_nodes() {
    run("all", &[5, 112], 60, |seed, dir| group_seed(seed, dir, true));
}
