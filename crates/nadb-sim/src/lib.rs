//! Deterministic simulator for nadb (docs/00-testing-charter.md, T1 + T2).
//!
//! A whole group runs in one thread on virtual time. Every random choice
//! (latency, loss, crashes, client mix) comes from one seed, so any failure
//! replays exactly with `nadb-sim --seed N --verbose`.

pub mod checker;
pub mod disk;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use checker::{Checker, Mode, Stats};
use disk::SimDisk;
use nadb_core::{
    Config, Durability, Entry, HardState, Index, Input, Message, Micros, Node, NodeId, NodeKind, Output, RejectReason,
    SmallRng, Term,
};

/// The longest election timeout a node of the simulator can have (with
/// --mixed-timeouts: 100 ms to this, ten times apart as on a real cluster
/// may be): what a node that finds no promise waits out
/// (nadb_core::MAX_ELECTION_TIMEOUT in a real node).
const SIM_MAX_ELECTION_TIMEOUT: u64 = 1_000_000;

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub seed: u64,
    pub mode: Mode,
    pub topology: Vec<NodeKind>,
    pub clients: usize,
    /// Virtual time with faults injected.
    pub fault_time: Micros,
    /// Virtual time after all faults are healed; the group must make progress.
    pub heal_time: Micros,
    pub verbose: bool,
    /// Record a JSON-lines timeline for the viewer (viewer/index.html).
    /// Recording never draws randomness, so a traced run is the same run.
    pub trace: bool,
    /// Read lease (P428): Config::lease_percent of every node.
    pub lease_percent: u64,
    /// Clocks run at 1 - skew or 1 + skew, in percent, one rate per node
    /// for the whole run (their own random numbers: the run is otherwise
    /// the same as without).
    pub clock_skew_pct: u64,
    /// Some restarts come with an election timeout a quarter as long.
    pub short_restarts: bool,
    /// Some restarts find no promise file: the node then waits the longest
    /// election timeout this simulator gives (as a node waits
    /// MAX_ELECTION_TIMEOUT).
    pub lose_promise: bool,
    /// A planted fault, to see that it is caught: without the file the node
    /// waits only its election timeout of now (the rule of 701d594).
    pub plant_promise_now: bool,
    /// Every node its own election timeout.
    pub mixed_timeouts: bool,
    /// Some crashed nodes come back with an empty disk.
    pub wipes: bool,
    /// Play the scenario `Spent` again and again (five members or more).
    pub spent: bool,
    /// Play the scenario `Copy` again and again (three data nodes or more).
    pub copies: bool,
    /// Play the scenario `late_begin` again and again.
    pub late: bool,
    /// Double messages on a full link too (see `DOUBLED`): can be a storm.
    pub doubles: bool,
    /// Some take-overs of a copy are cut off between the emptied log and the
    /// new base. True: the next start drops the copy, as it did until 29
    /// December 2026; false: it finishes the take-over.
    pub cut: Option<bool>,
    /// Such a cut may come while another node is down, with lost files too
    /// (`wipes`): more than Mode::SingleFault allows.
    pub cut_second: bool,
    /// A planted fault: the disk says that it has flushed, and has not.
    pub plant_no_flush: bool,
    /// How long nodes that crashed ask one that says nothing before they go
    /// on (Config::ask_silent). None: ten election timeouts, 1 to 2 s.
    pub ask_silent: Option<Micros>,
    /// Play the scenario `Again` again and again (more failures at once than
    /// `default` survives: Mode::Chaos).
    pub again: bool,
    /// Every start of a node is of this version, or of the one before `led`.
    pub mixed_versions: bool,
    /// Ask for hand-overs while the network and disks are still subject to faults.
    pub hand_overs: bool,
}

impl SimConfig {
    pub fn new(seed: u64, mode: Mode, topology: Vec<NodeKind>) -> Self {
        SimConfig {
            seed,
            mode,
            topology,
            clients: 3,
            fault_time: 10_000_000,
            heal_time: 5_000_000,
            verbose: false,
            trace: false,
            lease_percent: 50,
            clock_skew_pct: 0,
            short_restarts: false,
            lose_promise: false,
            plant_promise_now: false,
            mixed_timeouts: false,
            wipes: false,
            spent: false,
            copies: false,
            late: false,
            doubles: false,
            cut: None,
            cut_second: false,
            plant_no_flush: false,
            ask_silent: None,
            again: false,
            mixed_versions: false,
            hand_overs: false,
        }
    }
}

/// Parse "2d1w", "3d", "4d1w" into node kinds.
pub fn parse_topology(s: &str) -> Option<Vec<NodeKind>> {
    let mut out = Vec::new();
    let mut num = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
        } else {
            let n: usize = num.parse().ok()?;
            num.clear();
            let k = match ch {
                'd' => NodeKind::Data,
                'w' => NodeKind::Witness,
                _ => return None,
            };
            out.extend(std::iter::repeat(k).take(n));
        }
    }
    (num.is_empty() && !out.is_empty() && out.contains(&NodeKind::Data)).then_some(out)
}

#[derive(Debug, Clone)]
pub struct Report {
    pub seed: u64,
    pub violations: Vec<String>,
    pub stats: Stats,
    pub trace_hash: u64,
    /// JSON lines, when `SimConfig::trace` was set.
    pub timeline: Option<String>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.violations.is_empty()
    }
}

#[derive(Debug)]
enum Event {
    Tick { node: NodeId, inc: u64 },
    Deliver { from: NodeId, to: NodeId, msg: Message },
    FlushDone { node: NodeId, inc: u64, seq: u64, mark: usize },
    /// A snapshot fetch from `from` finishes (or fails) on `node`.
    SnapshotDone { node: NodeId, inc: u64, from: NodeId, index: Index, term: Term },
    /// The new log base of a copy is on the disk.
    Installed { node: NodeId, inc: u64 },
    /// A store that is behind its log takes in some more.
    Engine { node: NodeId, inc: u64 },
    /// The next step of `Copy`.
    Copy,
    /// The next step of `late_begin`.
    Late,
    /// The next step of `Again`.
    Again,
    Restart { node: NodeId },
    /// A node without files asks the others for a state.
    Rebuild { node: NodeId },
    ClientGo { client: usize },
    ClientTimeout { client: usize, req: u64 },
    Fault,
    /// Cut off whoever leads at that moment (targeted follow-up to a crash).
    IsolateLeader,
    /// A crash planned by a targeted scenario (still obeys the mode's limit).
    Crash { node: NodeId },
    /// Steps of the Raft "figure 8" scenario (see `Fig8`).
    Fig8Heal,
    Fig8Cut,
    Fig8End,
    /// The next step of `Spent`.
    Spent,
    Heal,
    /// The promise scenario (--lose-promise): crash the voter, back at once
    /// without its promise file and with a quarter of its election timeout.
    PromiseCrash { node: NodeId },
}

impl Event {
    fn tag(&self) -> u64 {
        match self {
            Event::Tick { node, .. } => 1 + 16 * *node as u64,
            Event::Deliver { to, .. } => 2 + 16 * *to as u64,
            Event::FlushDone { node, .. } => 3 + 16 * *node as u64,
            Event::Restart { node } => 4 + 16 * *node as u64,
            Event::Rebuild { node } => 15 + 16 * *node as u64,
            Event::ClientGo { client } => 5 + 16 * *client as u64,
            Event::ClientTimeout { client, .. } => 6 + 16 * *client as u64,
            Event::Fault => 7,
            Event::IsolateLeader => 9,
            Event::Crash { node } => 10 + 16 * *node as u64,
            Event::Fig8Heal => 11,
            Event::Fig8Cut => 12,
            Event::Fig8End => 13,
            Event::Spent => 14,
            Event::Heal => 8,
            Event::Installed { node, .. } => 1 << 20 | *node as u64,
            Event::Engine { node, .. } => 2 << 20 | *node as u64,
            Event::Copy => 3 << 20,
            Event::Late => 4 << 20,
            Event::Again => 5 << 20,
            Event::SnapshotDone { node, .. } => 14 + 16 * *node as u64,
            Event::PromiseCrash { node } => 15 + 16 * *node as u64,
        }
    }
}

struct SimNode {
    node: Option<Node>,
    /// It is stopped, or was, by a stop that wrote everything to disk.
    clean: bool,
    disk: SimDisk,
    inc: u64,
    /// What this node's storage engine has applied: (term, checksum) per index.
    applied: Vec<(Term, u64)>,
    slow_disk_until: Micros,
    /// The node's process is frozen until then (GC pause, swap, a long fsync
    /// on its loop): its events wait and run when it wakes.
    stalled_until: Micros,
    /// After a restart, the highest commit index in the group: until the
    /// node's log reaches it again, entries it lost may exist on one data
    /// node only, so the group still counts as impaired.
    rejoin_at: Index,
    /// A snapshot fetch is running; like the server, further offers are
    /// ignored until it ends.
    fetching: bool,
    /// Its clock's rate, parts per million of the simulator's.
    rate_ppm: u64,
    /// Its election timeout (Config's, unless --mixed-timeouts).
    et: u64,
    /// Its next start finds no promise file and runs a quarter of `et`.
    lose_next: bool,
    /// Committed, and not in the store yet, which is slow until then.
    apply_q: VecDeque<Entry>,
    slow_store_until: Micros,
    /// The copy that is on its way (`copies` only), and is then taken over.
    copy: Option<(Index, Term, Vec<(Term, u64)>)>,
    installing: bool,
    /// It lost its files and has no new ones yet: this start of it, and the
    /// terms it was told since.
    wiped: Option<(u64, BTreeMap<NodeId, Term>)>,
    /// It runs the version before `led` (`mixed_versions` only).
    old: bool,
}

/// A forgotten vote in a later term than the Peacekeeper knows of
/// (docs/02 §5, "with more than three"): the group is cut in two, the side
/// without the Peacekeeper elects another one, a member that voted for it
/// loses its files and starts on the Peacekeeper's side. If it got a state and
/// its vote there, that side could elect a second leader in the later term.
/// (What stops it is the entry a majority without it has to confirm: some of
/// those who voted in the later term would have to be among them.)
#[derive(Clone)]
struct Spent {
    /// The first leader; MAX: it was stopped by now.
    l: NodeId,
    term: Term,
    other: Vec<NodeId>,
    x: Option<NodeId>,
    /// When the next step is.
    due: Micros,
}

/// The Peacekeeper changes while a node copies its state (docs/07, "Snapshot
/// transfer"). Follower B is cut off, the Peacekeeper A drops the start of its
/// log, B comes back and has to copy A's state. Then A is cut off, and C, whose
/// log goes back further, leads and sends B the entries. B's store is slow, so
/// B confirms entries past the copy before its store has got there. Now the
/// copy is whole, C is lost, and A and B go on.
#[derive(Clone, Copy)]
struct Copy {
    a: NodeId,
    b: NodeId,
    step: u8,
}

/// One node crashes and as many as may be lost lose their files, the
/// Peacekeeper L stays up: the one that crashed has nobody to tell it enough,
/// and L needs its vote. In half of the plays L is cut off first, and the
/// others confirm writes in a later term that L knows nothing of: then the
/// group has to wait. In half of those the crash comes right after that
/// election, and the disk is slow: the node that is back has nothing left of
/// the later term but its number.
#[derive(Clone)]
struct Again {
    back: NodeId,
    lost: Vec<NodeId>,
    step: u8,
    /// Step 0: wait for another Peacekeeper than this one, until then at most.
    l: NodeId,
    until: Micros,
}

/// Raft paper figure 8: an old-term entry copied to a majority by a later
/// leader must not count as committed until an entry of that leader's own
/// term is. The scenario: cut off leader A (it keeps appending), cut off the
/// next leader B the moment it is elected, bring A back, cut A off again
/// shortly after it is re-elected, then heal so B can win.
#[derive(Clone, Copy, Debug)]
struct Fig8 {
    a: NodeId,
    a_term: Term,
    b: Option<NodeId>,
    b_term: Term,
    stage: u8,
}

/// Keep each request even when a new term reuses the same log position.
struct Confirmation {
    level: Durability,
    at: Micros,
    index: Index,
    term: Term,
    checksum: u64,
    /// Data nodes with the entry (flushed copies only for instant).
    had: Vec<NodeId>,
    /// A crash can beat its node's last reply to the Peacekeeper.
    down_at_confirmation: bool,
}

struct Client {
    busy: Option<(u64, Vec<u8>)>,
    guess: Option<NodeId>,
    counter: u64,
}

const TICK: Micros = 1_000;
/// How long past the end a lagging data node may take to catch up.
const DRAIN: Micros = 30_000_000;
/// A healthy run uses well under 1M events; far more means a message storm.
const MAX_EVENTS: u64 = 3_000_000;
/// A link with this many messages on their way doubles none. (Doubling 30 % of
/// the Appends and of their answers makes each round of them 1.7 times as
/// many, whatever the nodes do. Past this, only they can make more.)
const DOUBLED: usize = 64;
/// The most on one link when all is written and sent (measured, both ways of
/// a link together: 29 in 180 runs).
const AT_REST: usize = 50;
/// Caps memory: a storm fills the queue long before it burns the event budget.
const MAX_QUEUE: usize = 100_000;
const CLIENT_TIMEOUT: Micros = 500_000;

pub struct Sim {
    engine: Option<Box<dyn Engine>>,
    /// The highest index a client was told is written for good, or that a
    /// Peacekeeper committed, by the term of the one that said so (to find
    /// a stale read).
    acked_by_term: BTreeMap<Term, Index>,
    confirmed: BTreeMap<u64, Confirmation>,
    /// Entries on data disks at erasure, including a disk erased while
    /// its acknowledgment was in flight. A witness does not hold the data.
    erased: BTreeMap<(Index, u64), BTreeMap<NodeId, Micros>>,
    /// When each node last crashed or lost its files (not: was stopped).
    crashed: Vec<Micros>,
    /// When a crash last left a majority impaired at the same time.
    many_down: Micros,
    restart_rng: SmallRng,
    cfg: SimConfig,
    core_cfg: Config,
    members: Vec<(NodeId, NodeKind)>,
    now: Micros,
    rng: SmallRng,
    seq: u64,
    queue: BTreeMap<(Micros, u64), Event>,
    nodes: Vec<SimNode>,
    clients: Vec<Client>,
    next_req: u64,
    /// Payload of every write a client sent, by request id.
    requests: BTreeMap<u64, Vec<u8>>,
    blocked: BTreeSet<(NodeId, NodeId)>,
    drop_ppm: u64,
    dup_ppm: u64,
    faults_on: bool,
    heal_at: Micros,
    last_progress: Micros,
    /// The last confirmation at `default` or `instant` during the faults.
    last_confirmed: Micros,
    checker: Checker,
    trace: u64,
    timeline: Option<RefCell<Vec<String>>>,
    fig8: Option<Fig8>,
    spent: Option<Spent>,
    copy: Option<Copy>,
    again: Option<Again>,
    /// Candidates that got the vote of a node that recovers, by term.
    voted_again: BTreeSet<(Term, NodeId)>,
    successors: BTreeSet<(Term, NodeId)>,
    handed_over: BTreeSet<Term>,
    version_rng: SmallRng,
    /// How many messages are on their way, by link.
    flying: BTreeMap<(NodeId, NodeId), usize>,
    /// Links that are slow now, and by how much.
    late: BTreeMap<(NodeId, NodeId), Micros>,
    /// The Peacekeeper that stands still meanwhile, and until when at most.
    still: Option<(NodeId, Micros)>,
    /// Last node state written to the timeline, to record changes only.
    last_snap: Vec<String>,
    /// Per tick, the chance (ppm) a node is asked to compact its log.
    compact_ppm: u64,
}

/// Optional driver for testing an actual application with virtual time.
/// The ordinary checker still sees every log entry and checks every ack.
/// Starting a batch and making it visible are distinct events when a
/// follower's engine is slow. A restart or snapshot can intervene.
pub trait Engine {
    fn encode(&mut self, value: Vec<u8>) -> Vec<u8>;
    fn start(&mut self, id: NodeId, entry: &Entry);
    fn apply(&mut self, id: NodeId, entry: &Entry);
    fn replace(&mut self, id: NodeId, at: Index);
    fn ack(&mut self, id: NodeId, at: Index, level: Durability);
}

impl Sim {
    pub fn with_engine(mut self, engine: impl Engine + 'static) -> Self {
        self.engine = Some(Box::new(engine));
        self
    }

    pub fn new(cfg: SimConfig) -> Self {
        let mut rng = SmallRng::new(cfg.seed);
        let members: Vec<(NodeId, NodeKind)> =
            cfg.topology.iter().enumerate().map(|(i, k)| (i as NodeId, *k)).collect();
        // Vary the protocol's knobs per seed: small batches copy logs in
        // partial pieces, which some rare cases need.
        let core_cfg = Config {
            max_batch: [1, 2, 3, 8, 64][rng.below(5) as usize],
            heartbeat: rng.between(10_000, 40_000),
            election_timeout: rng.between(100_000, 200_000),
            // Tiny limits on some seeds so flow control and split batches are exercised.
            max_batch_bytes: [16, 64, 4 << 20][rng.below(3) as usize],
            max_inflight_bytes: [8, 128, 16 << 20][rng.below(3) as usize],
            lease_percent: cfg.lease_percent,
            ask_silent: 0, // (below)
        };
        let core_cfg = Config { ask_silent: cfg.ask_silent.unwrap_or(10 * core_cfg.election_timeout), ..core_cfg };
        // Log compaction: off on some seeds, rare or frequent on others.
        let compact_ppm = [0, 2_000, 30_000][rng.below(3) as usize];
        // Each node its own election timeout (--election-ms may differ),
        // from its own random numbers: the run is otherwise unchanged.
        let mut timeouts = SmallRng::new(cfg.seed ^ 0x7469_6d65_6f75);
        let et: Vec<u64> = members.iter().map(|_| if cfg.mixed_timeouts { timeouts.between(100_000, SIM_MAX_ELECTION_TIMEOUT) } else { core_cfg.election_timeout }).collect();
        let nodes = members
            .iter()
            .map(|(id, _)| SimNode {
                et: et[*id as usize],
                node: Some(Node::new(*id, members.clone(), Config { election_timeout: et[*id as usize], ..core_cfg.clone() }, 0, rng.next_u64())),
                disk: SimDisk::default(),
                inc: 0,
                applied: Vec::new(),
                slow_disk_until: 0,
                stalled_until: 0,
                rejoin_at: 0,
                clean: false,
                fetching: false,
                rate_ppm: 1_000_000,
                lose_next: false,
                apply_q: VecDeque::new(),
                slow_store_until: 0,
                copy: None,
                installing: false,
                wiped: None,
                old: false,
            })
            .collect();
        let clients = (0..cfg.clients).map(|_| Client { busy: None, guess: None, counter: 0 }).collect();
        let mode = cfg.mode;
        let heal_at = cfg.fault_time;
        // A start that finds no promise waits the longest one on purpose:
        // the heal phase gives the group that much more (twice: a slow clock).
        let mut cfg = cfg;
        if cfg.lose_promise {
            cfg.heal_time += 2 * SIM_MAX_ELECTION_TIMEOUT;
        }
        let cfg_seed = cfg.seed;
        let mut nodes: Vec<SimNode> = nodes;
        if cfg.clock_skew_pct > 0 {
            let mut clocks = SmallRng::new(cfg.seed ^ 0x6c65_6173_6521);
            for n in nodes.iter_mut() {
                n.rate_ppm = if clocks.below(2) == 0 { 1_000_000 - cfg.clock_skew_pct * 10_000 } else { 1_000_000 + cfg.clock_skew_pct * 10_000 };
            }
        }
        let mut sim = Sim {
            engine: None,
            cfg,
            core_cfg,
            members,
            now: 0,
            rng,
            seq: 0,
            queue: BTreeMap::new(),
            nodes,
            clients,
            next_req: 1,
            requests: BTreeMap::new(),
            blocked: BTreeSet::new(),
            drop_ppm: 0,
            dup_ppm: 0,
            faults_on: true,
            heal_at,
            last_progress: 0,
            last_confirmed: 0,
            compact_ppm,
            checker: Checker::new(mode),
            trace: 0xcbf2_9ce4_8422_2325,
            timeline: None,
            fig8: None,
            spent: None,
            copy: None,
            again: None,
            voted_again: BTreeSet::new(),
            successors: BTreeSet::new(),
            handed_over: BTreeSet::new(),
            version_rng: SmallRng::new(cfg_seed ^ 0x7665_7273_696f),
            flying: BTreeMap::new(),
            late: BTreeMap::new(),
            still: None,
            last_snap: Vec::new(),
            acked_by_term: BTreeMap::new(),
            confirmed: BTreeMap::new(),
            erased: BTreeMap::new(),
            crashed: Vec::new(),
            many_down: 0,
            restart_rng: SmallRng::new(cfg_seed ^ 0x7368_6f72_7421),
        };
        sim.crashed = vec![0; sim.nodes.len()];
        for id in 0..sim.nodes.len() {
            sim.nodes[id].old = sim.cfg.mixed_versions && sim.version_rng.below(2) == 0;
        }
        if sim.cfg.trace {
            sim.timeline = Some(RefCell::new(Vec::new()));
            sim.last_snap = vec![String::new(); sim.nodes.len()];
            let topo: Vec<String> = sim.members.iter().map(|(_, k)| format!("\"{}\"", if *k == NodeKind::Data { "D" } else { "W" })).collect();
            let meta = format!(
                "{{\"t\":0,\"k\":\"meta\",\"seed\":{},\"mode\":\"{:?}\",\"topo\":[{}],\"heal\":{},\"end\":{}}}",
                sim.cfg.seed, sim.cfg.mode, topo.join(","), sim.cfg.fault_time, sim.cfg.fault_time + sim.cfg.heal_time);
            sim.emit(meta);
            for id in 0..sim.nodes.len() as NodeId {
                sim.snapshot(id);
            }
        }
        for id in 0..sim.nodes.len() as NodeId {
            let at = sim.rng.below(TICK);
            sim.schedule(at, Event::Tick { node: id, inc: 0 });
        }
        for c in 0..sim.clients.len() {
            let at = 200_000 + sim.rng.below(50_000);
            sim.schedule(at, Event::ClientGo { client: c });
        }
        let first_fault = 300_000 + sim.rng.below(300_000);
        sim.schedule(first_fault, Event::Fault);
        sim.schedule(heal_at, Event::Heal);
        sim
    }

    fn schedule(&mut self, at: Micros, ev: Event) {
        self.seq += 1;
        self.queue.insert((at.max(self.now), self.seq), ev);
    }

    fn log(&self, s: impl FnOnce() -> String) {
        if self.cfg.verbose || self.timeline.is_some() {
            let text = s();
            if self.cfg.verbose {
                println!("{:>10} {}", self.now, text);
            }
            if self.timeline.is_some() {
                self.emit(format!("{{\"t\":{},\"k\":\"info\",\"s\":\"{}\"}}", self.now, esc(&text)));
            }
        }
    }

    fn emit(&self, line: String) {
        if let Some(t) = &self.timeline {
            t.borrow_mut().push(line);
        }
    }

    /// Write the node's visible state to the timeline if it changed.
    fn snapshot(&mut self, id: NodeId) {
        if self.timeline.is_none() {
            return;
        }
        let state = match &self.nodes[id as usize].node {
            None => "\"alive\":0".to_string(),
            Some(n) => format!(
                "\"alive\":1,\"role\":\"{}\",\"term\":{},\"last\":{},\"fl\":{},\"cm\":{},\"ap\":{},\"rec\":{},\"base\":{}",
                match n.role() { nadb_core::Role::Leader => "L", nadb_core::Role::Candidate => "C", nadb_core::Role::Follower => "F" },
                n.term(), n.last_index(), n.flushed_index(), n.commit_index(), n.applied_index(), n.is_recovering() as u8, n.snapshot_index()),
        };
        if self.last_snap[id as usize] != state {
            self.last_snap[id as usize] = state.clone();
            self.emit(format!("{{\"t\":{},\"k\":\"node\",\"n\":{},{}}}", self.now, id, state));
        }
    }

    fn alive(&self, id: NodeId) -> bool {
        self.nodes[id as usize].node.is_some()
    }

    fn impaired_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| {
                // (A witness that voted again, and a node that was stopped
                // cleanly, lost nothing: the next fault may come at once.)
                n.node.as_ref().map_or(true, |x| x.is_recovering() || x.below_vote_bar() || (x.kind() == NodeKind::Data && !n.clean && x.last_index() < n.rejoin_at))
                    || self.now < n.stalled_until
            })
            .count()
    }

    fn data_nodes(&self) -> Vec<NodeId> {
        self.members.iter().filter(|(_, k)| *k == NodeKind::Data).map(|(i, _)| *i).collect()
    }

    // ---------------------------------------------------------------- running

    pub fn run(mut self) -> Report {
        let end = self.cfg.fault_time + self.cfg.heal_time;
        while let Some(((at, _), ev)) = self.queue.pop_first() {
            // Past the end, keep running (no clients, no faults) while a data
            // node is still catching up, up to DRAIN: slow is fine, stuck is not.
            if at > end && (self.converged() || at > end + DRAIN) {
                break;
            }
            self.now = at;
            self.checker.stats.events += 1;
            self.trace = (self.trace ^ at ^ ev.tag().rotate_left(32)).wrapping_mul(0x0000_0100_0000_01b3);
            self.handle(ev);
            if self.checker.violations.len() >= 5 {
                break;
            }
            if self.checker.stats.events > MAX_EVENTS || self.queue.len() > MAX_QUEUE {
                let q = self.queue.len();
                let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
                for ev in self.queue.values() {
                    let k = match ev {
                        Event::Deliver { from, to, msg } => {
                            let name = format!("{:?}", msg);
                            let name = name.split(|c: char| c == ' ' || c == '{').next().unwrap_or("").to_string();
                            format!("{} {}->{}", name, from, to)
                        }
                        other => format!("{:?}", other).split(' ').next().unwrap_or("").to_string(),
                    };
                    *kinds.entry(k).or_default() += 1;
                }
                let mut top: Vec<_> = kinds.into_iter().collect();
                top.sort_by(|a, b| b.1.cmp(&a.1));
                top.truncate(6);
                self.checker.fail(at, format!("queue by kind: {:?}", top));
                self.checker.fail(at, format!("EVENT STORM: {} events, {} queued (limits {} / {})", self.checker.stats.events, q, MAX_EVENTS, MAX_QUEUE));
                break;
            }
        }
        self.now = self.now.max(end);
        self.final_checks();
        for v in self.checker.violations.clone() {
            let t = v
                .strip_prefix("t=")
                .and_then(|r| r.split("us:").next())
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(end);
            self.emit(format!("{{\"t\":{},\"k\":\"violation\",\"s\":\"{}\"}}", t, esc(&v)));
        }
        let timeline = self.timeline.take().map(|t| {
            let mut lines = t.into_inner();
            lines.push(String::new());
            lines.join("\n")
        });
        Report {
            seed: self.cfg.seed,
            violations: self.checker.violations,
            stats: self.checker.stats,
            trace_hash: self.trace,
            timeline,
        }
    }

    fn handle(&mut self, ev: Event) {
        // A stalled node handles nothing until it wakes; its events pile up
        // and then run in whatever order ties fall (a tick may come first).
        let target = match &ev {
            Event::Tick { node, .. } | Event::FlushDone { node, .. } | Event::SnapshotDone { node, .. } => Some(*node),
            Event::Deliver { to, .. } => Some(*to),
            _ => None,
        };
        if let Some(t) = target {
            let until = self.nodes[t as usize].stalled_until;
            if self.now < until {
                self.schedule(until, ev);
                return;
            }
        }
        match ev {
            Event::Tick { node, inc } => {
                if self.alive(node) && self.nodes[node as usize].inc == inc {
                    self.step(node, Input::Tick);
                    if self.cfg.hand_overs && self.faults_on && !self.nodes[node as usize].old
                        && self.nodes[node as usize].node.as_ref().is_some_and(|n| n.is_leader() && !n.handing_over())
                        && self.rng.chance(2_000)
                    {
                        self.checker.stats.hand_over_requests += 1;
                        self.step(node, Input::HandOver { until: self.local(node) + 500_000 });
                    }
                    if self.compact_ppm > 0 && self.copy.is_none() && self.rng.chance(self.compact_ppm) && self.alive(node) {
                        let n = self.nodes[node as usize].node.as_ref().unwrap();
                        let mut upto = n.applied_index().max(n.commit_index()).saturating_sub(self.rng.below(4));
                        if n.kind() == NodeKind::Data {
                            upto = upto.min(self.nodes[node as usize].applied.len() as Index);
                        }
                        self.step(node, Input::Compact { upto });
                    }
                    self.schedule(self.now + TICK, Event::Tick { node, inc });
                }
            }
            Event::Deliver { from, to, msg } => {
                *self.flying.get_mut(&(from, to)).expect("it was sent") -= 1;
                // A probe lost with the old link still leaves the queue.
                if self.cfg.mixed_versions && self.nodes[from as usize].old
                    && matches!(&msg, Message::RecoveryProbe { nonce, .. } if nadb_core::still_recovers(*nonce) && *nonce & nadb_core::READS_LED != 0)
                {
                    return;
                }
                if self.alive(to) && !self.blocked.contains(&(from, to)) {
                    self.step(to, Input::Receive { from, msg });
                }
            }
            Event::FlushDone { node, inc, seq, mark } => {
                let n = &mut self.nodes[node as usize];
                if n.node.is_some() && n.inc == inc {
                    if !self.cfg.plant_no_flush {
                        n.disk.complete_flush(mark);
                    }
                    self.step(node, Input::FlushDone { seq });
                }
            }
            Event::SnapshotDone { node, inc, from, index, term } => {
                if self.nodes[node as usize].inc == inc {
                    self.nodes[node as usize].fetching = false;
                }
                if self.alive(node) && self.nodes[node as usize].inc == inc {
                    self.finish_fetch(node, from, index, term);
                }
            }
            Event::Installed { node, inc } => {
                if self.alive(node) && self.nodes[node as usize].inc == inc {
                    self.installed(node);
                }
            }
            Event::Engine { node, inc } => {
                if self.alive(node) && self.nodes[node as usize].inc == inc {
                    let slow = self.now < self.nodes[node as usize].slow_store_until;
                    let some = 1 + self.rng.below(if slow { 4 } else { 400 }) as usize;
                    self.apply_some(node, some);
                    if !self.nodes[node as usize].apply_q.is_empty() {
                        let at = self.now + self.rng.between(1_000, 20_000);
                        self.schedule(at, Event::Engine { node, inc });
                    }
                }
            }
            Event::Copy => self.copy_step(),
            Event::Late => self.late_step(),
            Event::Again => self.again_step(),
            Event::Restart { node } => self.restart(node),
            Event::PromiseCrash { node } => {
                if self.alive(node) {
                    self.nodes[node as usize].lose_next = true;
                    self.crash(node);
                    self.schedule(self.now + 1_000, Event::Restart { node });
                }
            }
            Event::Rebuild { node } => self.rebuild(node),
            Event::ClientGo { client } => self.client_go(client),
            Event::ClientTimeout { client, req } => {
                if self.clients[client].busy.as_ref().map(|b| b.0) == Some(req) {
                    self.clients[client].busy = None;
                    self.clients[client].guess = None;
                    self.schedule(self.now + 1_000, Event::ClientGo { client });
                }
            }
            Event::Fault => {
                if self.faults_on {
                    self.inject_fault();
                    let next = self.now + self.rng.between(10_000, 150_000);
                    self.schedule(next, Event::Fault);
                }
            }
            Event::IsolateLeader => {
                if self.faults_on {
                    if let Some(l) = self.current_leader() {
                        self.isolate(l);
                    }
                }
            }
            Event::Crash { node } => {
                let allowed = self.cfg.mode == Mode::Chaos || self.impaired_count() == 0;
                if self.faults_on && allowed {
                    self.crash(node);
                }
            }
            Event::Fig8Heal => {
                if let Some(f) = self.fig8.as_mut().filter(|f| f.stage == 2) {
                    f.stage = 3;
                    let (a, b) = (f.a, f.b);
                    self.blocked.retain(|&(x, y)| !((x == a || y == a) && Some(x) != b && Some(y) != b));
                    self.log(|| format!("FIG8 heal node {} (node {:?} stays cut off)", a, b));
                }
            }
            Event::Fig8Cut => {
                if let Some(f) = self.fig8.as_mut().filter(|f| f.stage == 4) {
                    f.stage = 5;
                    let a = f.a;
                    self.isolate(a);
                    let end = self.now + self.rng.between(50_000, 300_000);
                    self.schedule(end, Event::Fig8End);
                }
            }
            Event::Fig8End => {
                match self.fig8 {
                    Some(mut f) if f.stage == 5 => {
                        // Everyone but A reconnects, so B can win while A is away
                        // (A crashes at this point in the paper's version).
                        f.stage = 6;
                        self.fig8 = Some(f);
                        let a = f.a;
                        self.blocked.retain(|&(x, y)| x == a || y == a);
                        self.log(|| format!("FIG8 heal all but node {}", a));
                        let at = self.now + self.rng.between(300_000, 800_000);
                        self.schedule(at, Event::Fig8End);
                    }
                    Some(_) => {
                        self.fig8 = None;
                        self.log(|| "FIG8 end: HEAL network".to_string());
                        self.blocked.clear();
                    }
                    None => {}
                }
            }
            Event::Spent => self.spent_step(),
            Event::Heal => self.heal(),
        }
    }

    /// Node `id`'s own clock.
    fn local(&self, id: NodeId) -> Micros {
        (self.now as u128 * self.nodes[id as usize].rate_ppm as u128 / 1_000_000) as Micros
    }

    fn step(&mut self, id: NodeId, input: Input) {
        let now = self.local(id);
        let outs = {
            let node = self.nodes[id as usize].node.as_mut().expect("step on a crashed node");
            node.step(now, input)
        };
        self.execute(id, outs);
        self.snapshot(id);
        if let Some(n) = self.nodes[id as usize].node.as_ref() {
            if n.is_leader() {
                let t = n.term();
                let lease = matches!(n.read_proof(now), nadb_core::ReadProof::Lease { .. });
                // (What it has committed counts as confirmed: a client may be told of it.)
                let committed = n.commit_index();
                self.checker.on_leader(self.now, id, t);
                if self.successors.remove(&(t, id)) {
                    self.checker.stats.successions += 1;
                }
                if self.voted_again.remove(&(t, id)) {
                    self.leads_again(id, t);
                }
                self.fig8_on_leader(id, t);
                let e = self.acked_by_term.entry(t).or_default();
                *e = (*e).max(committed);
                // A read on its own (a lease) sees its applied state: it
                // must hold every write a later Peacekeeper confirmed.
                if lease {
                    let applied = self.nodes[id as usize].applied.len() as Index;
                    if let Some((later, idx)) = self.acked_by_term.range(t + 1..).find(|(_, i)| **i > applied).map(|(a, b)| (*a, *b)) {
                        let msg = format!("STALE READ: node {} reads under a lease of term {} at index {}, but term {} confirmed index {}", id, t, applied, later, idx);
                        self.checker.fail(self.now, msg);
                    }
                }
                self.spent_on_leader(id, t);
            }
        }
    }

    fn execute(&mut self, id: NodeId, outs: Vec<Output>) {
        for out in outs {
            match out {
                Output::Send { to, msg } => self.net_send(id, to, msg, false),
                Output::ReturnHeartbeat { to, msg } => self.net_send(id, to, msg, true),
                Output::SaveHardState(h) => self.nodes[id as usize].disk.hard = h,
                Output::SavePromise(us) => self.nodes[id as usize].disk.promise = us,
                Output::AppendLog { entries } => {
                    let last = self.nodes[id as usize].disk.last();
                    if entries.first().is_some_and(|e| e.index > last + 1) {
                        self.log(|| format!("node {} stops: log append with a gap, entry {} after {}", id, entries[0].index, last));
                        self.crash_with(id, false, false);
                        return;
                    }
                    self.nodes[id as usize].disk.append(&entries)
                }
                Output::TruncateLog { from } => self.nodes[id as usize].disk.truncate(from),
                Output::Flush { seq } => {
                    let n = &self.nodes[id as usize];
                    let mark = n.disk.flush_mark();
                    let slow = self.now < n.slow_disk_until;
                    let inc = n.inc;
                    let lat = if slow {
                        self.rng.between(5_000, 60_000)
                    } else if self.rng.chance(150_000) {
                        self.rng.between(2_000, 20_000) // a sluggish fsync keeps writes memory-only for longer
                    } else {
                        self.rng.between(50, 1_500)
                    };
                    self.schedule(self.now + lat, Event::FlushDone { node: id, inc, seq, mark });
                }
                Output::Ack { req, index, level, degraded } => self.on_ack(id, req, index, level, degraded),
                Output::Reject { req, reason } => self.on_reject(req, reason),
                Output::Apply { entry } => {
                    let now = self.now;
                    let n = &mut self.nodes[id as usize];
                    // (A Peacekeeper applies all of it before it serves.)
                    let slow = !n.node.as_ref().is_some_and(|x| x.is_leader()) && (now < n.slow_store_until || !n.apply_q.is_empty());
                    let (first, inc) = (n.apply_q.is_empty(), n.inc);
                    if first {
                        if let Some(engine) = &mut self.engine {
                            engine.start(id, &entry);
                        }
                    }
                    n.apply_q.push_back(entry);
                    if !slow {
                        self.apply_some(id, usize::MAX);
                    } else if first {
                        self.schedule(now + 1_000, Event::Engine { node: id, inc });
                    }
                }
                Output::Rollback { to } => {
                    self.nodes[id as usize].apply_q.retain(|e| e.index <= to);
                    self.nodes[id as usize].applied.truncate(to as usize);
                    if let Some(engine) = &mut self.engine {
                        engine.replace(id, self.nodes[id as usize].applied.len() as Index);
                    }
                    self.checker.on_rollback(self.now, id, to);
                }
                Output::LogBase { index, term } => {
                    let n = &mut self.nodes[id as usize];
                    let core = n.node.as_ref().unwrap();
                    let tail: Vec<Entry> = (index + 1..=core.last_index()).map(|i| core.entry(i).unwrap().clone()).collect();
                    let state = if self.members[id as usize].1 == NodeKind::Data {
                        assert!(n.applied.len() as Index >= index, "log base {} past applied {}", index, n.applied.len());
                        n.applied[..index as usize].to_vec()
                    } else {
                        Vec::new()
                    };
                    n.disk.set_base((index, term), state, tail);
                    self.checker.stats.compactions += 1;
                    self.log(|| format!("node {} log base -> {} (term {})", id, index, term));
                }
                Output::FetchSnapshot { from, index, term } => {
                    if self.nodes[id as usize].fetching {
                        continue;
                    }
                    self.nodes[id as usize].fetching = true;
                    let inc = self.nodes[id as usize].inc;
                    let mut lat = self.rng.between(1_000, 80_000);
                    if self.cfg.copies {
                        // As the server: what the sender has now goes on its way.
                        let src = &self.nodes[from as usize];
                        let at = src.node.as_ref().map_or(0, |n| n.durable_index().min(src.applied.len() as Index));
                        self.nodes[id as usize].copy = (at >= index).then(|| (at, src.applied[at as usize - 1].0, src.applied[..at as usize].to_vec()));
                        lat = self.copy_begins(id, from).unwrap_or(lat);
                    }
                    self.schedule(self.now + lat, Event::SnapshotDone { node: id, inc, from, index, term });
                }
            }
        }
    }

    fn net_send(&mut self, from: NodeId, to: NodeId, msg: Message, returning: bool) {
        let me = &self.nodes[from as usize];
        if let Message::HandOver { term, last, target } = &msg {
            if *target == to {
                self.checker.stats.hand_overs += 1;
                self.successors.insert((*term + 1, to));
                self.handed_over.insert(*term);
                let n = me.node.as_ref().unwrap();
                if n.is_leader() || n.read_proof(self.local(from)) != nadb_core::ReadProof::Round
                    || self.members[to as usize].1 != NodeKind::Data || n.flushed_index() != *last || n.commit_index() != *last
                {
                    self.checker.fail(self.now, format!("unsafe hand-over from node {from} to {to} in term {term}"));
                }
            }
        }
        if matches!(msg, Message::Ready { .. }) && me.node.as_ref().is_some_and(|n|
            n.is_recovering() || n.start_wait_left() != 0 || n.flushed_index() != n.last_index() || n.kind() != NodeKind::Data)
        {
            self.checker.fail(self.now, format!("node {from} offered to lead before ready"));
        }
        if matches!(msg, Message::Vote { granted: true, .. }) && self.members[from as usize].1 == NodeKind::Data && me.node.as_ref().is_some_and(|n| n.is_recovering()) {
            self.checker.stats.votes_again += 1;
            self.voted_again.insert((msg.term(), to));
        }
        // (The version before does not say that it reads `led`, and has none.)
        let msg = match msg {
            Message::AppendResp { term, success: true, received, flushed, rejected, echo } if me.old =>
                Message::AppendResp { term, success: true, received, flushed, rejected: rejected & !(nadb_core::FEATURE_RETURN_HEARTBEAT | nadb_core::FEATURE_HAND_OVER), echo },
            Message::RecoveryProbe { term, nonce } if me.old && nadb_core::still_recovers(nonce) => Message::RecoveryProbe { term, nonce: nonce & !nadb_core::READS_LED },
            Message::RecoveryResp { term, nonce, recovering, last_index, last_term } if self.nodes[to as usize].old => Message::RecoveryResp { term, nonce: nonce | nadb_core::READS_LED, recovering, last_index, last_term },
            Message::RequestVote { term, last_index, last_term, .. } if me.old => Message::RequestVote { term, last_index, last_term, led: 0 },
            Message::PreVote { term, last_index, last_term, .. } if me.old => Message::PreVote { term, last_index, last_term, led: 0 },
            m => m,
        };
        if self.nodes[to as usize].old && self.alive(to) && matches!(msg, Message::RequestVote { led: 1.., .. } | Message::PreVote { led: 1.., .. }) {
            self.checker.fail(self.now, format!("node {to} runs the version before `led` and is sent it"));
        }
        let blocked = self.blocked.contains(&(from, to));
        if blocked || self.rng.chance(self.drop_ppm) {
            self.trace_msg(from, to, &msg, None);
            return;
        }
        let flying = self.flying.entry((from, to)).or_insert(0);
        let copies = if self.rng.chance(self.dup_ppm) && (*flying < DOUBLED || self.cfg.doubles) { 2 } else { 1 };
        *flying += copies;
        for _ in 0..copies {
            let lat = if self.rng.chance(20_000) {
                self.rng.between(5_000, 50_000) // occasional slow packet: reordering
            } else {
                self.rng.between(100, 600)
            };
            if let (Message::PreVote { .. }, Some((l, until))) = (&msg, self.still) {
                let more = if self.rng.chance(700_000) { 0 } else { self.rng.between(0, 20_000) };
                self.still = Some((l, until.min(self.now + more)));
            }
            // A return heartbeat travels on the opposite connection.
            // It has its own loss draw and can pass a delayed data frame.
            let path = if returning { (to, from) } else { (from, to) };
            let lat = lat + self.late.get(&path).copied().unwrap_or(0);
            self.trace_msg(from, to, &msg, Some(self.now + lat));
            self.schedule(self.now + lat, Event::Deliver { from, to, msg: msg.clone() });
        }
    }

    fn trace_msg(&self, from: NodeId, to: NodeId, msg: &Message, recv: Option<Micros>) {
        if self.timeline.is_none() {
            return;
        }
        let (kind, extra) = match msg {
            Message::RequestVote { .. } => ("Vote?", String::new()),
            Message::Vote { granted, .. } => ("Vote", format!(",\"ok\":{}", *granted as u8)),
            Message::Append { entries, .. } => ("Append", format!(",\"e\":{}", entries.len())),
            Message::AppendResp { success, received, flushed, .. } => {
                ("Ack", format!(",\"ok\":{},\"rc\":{},\"fl\":{}", *success as u8, received, flushed))
            }
            Message::PreVote { .. } => ("PreVote?", String::new()),
            Message::PreVoteResp { granted, .. } => ("PreVote", format!(",\"ok\":{}", *granted as u8)),
            Message::RecoveryProbe { .. } => ("Probe", String::new()),
            Message::RecoveryResp { .. } => ("ProbeResp", String::new()),
            Message::Snapshot { index, .. } => ("Snapshot", format!(",\"si\":{}", index)),
            Message::CanLead { .. } => ("CanLead", String::new()),
            Message::Ready { .. } => ("Ready", String::new()),
            Message::HandOver { target, .. } => ("HandOver", format!(",\"target\":{target}")),
            Message::Release { .. } => ("Release", String::new()),
        };
        let r = match recv {
            Some(t) => format!("\"r\":{}", t),
            None => "\"r\":null,\"lost\":1".to_string(),
        };
        self.emit(format!(
            "{{\"t\":{},\"k\":\"msg\",\"f\":{},\"to\":{},\"m\":\"{}\",\"term\":{},{}{}}}",
            self.now, from, to, kind, msg.term(), r, extra));
    }

    // ---------------------------------------------------------------- clients

    /// Every live data node has applied everything committed anywhere.
    fn converged(&self) -> bool {
        let top = self.nodes.iter().filter_map(|n| n.node.as_ref()).map(|x| x.commit_index()).max().unwrap_or(0);
        self.data_nodes().iter().all(|&d| !self.alive(d) || self.nodes[d as usize].applied.len() as Index >= top)
    }

    /// Clients stop sending for the last part of the heal phase, so the end
    /// check can require every data node to have caught up (a node stuck
    /// behind would otherwise be rescued by the next write's compaction).
    fn quiet_from(&self) -> Micros {
        let end = self.cfg.fault_time + self.cfg.heal_time;
        end - (self.cfg.heal_time / 5).min(1_000_000)
    }

    fn client_go(&mut self, c: usize) {
        if self.clients[c].busy.is_some() || self.now >= self.quiet_from() {
            return;
        }
        let level = match self.rng.below(10) {
            0 | 1 => Durability::Fast,
            2..=7 => Durability::Default,
            _ => Durability::Instant,
        };
        let data = self.data_nodes();
        let target = match self.clients[c].guess {
            Some(g) => g,
            None => data[self.rng.below(data.len() as u64) as usize],
        };
        if !self.alive(target) {
            self.clients[c].guess = None;
            self.schedule(self.now + 5_000, Event::ClientGo { client: c });
            return;
        }
        self.clients[c].counter += 1;
        let mut payload = format!("c{}-{}", c, self.clients[c].counter).into_bytes();
        if let Some(engine) = &mut self.engine {
            payload = engine.encode(payload);
        }
        let req = self.next_req;
        self.next_req += 1;
        self.requests.insert(req, payload.clone());
        self.clients[c].busy = Some((req, payload.clone()));
        self.schedule(self.now + CLIENT_TIMEOUT, Event::ClientTimeout { client: c, req });
        self.log(|| format!("client {} -> node {} req {} {:?}", c, target, req, level));
        self.emit(format!("{{\"t\":{},\"k\":\"write\",\"c\":{},\"req\":{},\"n\":{},\"lvl\":\"{:?}\"}}", self.now, c, req, target, level));
        self.step(target, Input::Write { req, payload, level });
    }

    fn client_of(&self, req: u64) -> Option<usize> {
        self.clients.iter().position(|c| c.busy.as_ref().map(|b| b.0) == Some(req))
    }

    fn on_ack(&mut self, node: NodeId, req: u64, index: Index, level: Durability, degraded: bool) {
        if let Some(engine) = &mut self.engine {
            engine.ack(node, index, level);
        }
        let payload = self.requests.get(&req).cloned().unwrap_or_default();
        let entry = self.nodes[node as usize].node.as_ref().and_then(|n| n.entry(index)).cloned();
        self.log(|| format!("ack req {} idx {} {:?} degraded={} from {}", req, index, level, degraded, node));
        self.checker.on_ack(self.now, req, index, level, degraded, &payload, entry.as_ref());
        if let Some(e) = &entry {
            let had = if level == Durability::Fast {
                Vec::new()
            } else {
                self.data_nodes().into_iter().filter(|&id| {
                    let peer = &self.nodes[id as usize];
                    let Some(n) = &peer.node else {
                        return level == Durability::Instant && peer.disk.keeps(index, e.checksum);
                    };
                    if level == Durability::Instant && n.flushed_index() < index { return false; }
                    if index <= n.snapshot_index() {
                        peer.applied.get(index as usize - 1).is_some_and(|x| x.1 == e.checksum)
                    } else {
                        n.entry(index).is_some_and(|x| x.checksum == e.checksum)
                    }
                }).collect()
            };
            // Count absent processes here. A peer that is merely slow or
            // recovering is no evidence of a crash before this confirmation.
            let down_at_confirmation = self.nodes.iter().filter(|n| n.node.is_none()).count() > (self.nodes.len() - 1) / 2;
            self.confirmed.insert(req, Confirmation { level, at: self.now, index, term: e.term, checksum: e.checksum, had, down_at_confirmation });
        }
        if self.checker.strict(level) {
            if let Some(t) = self.nodes[node as usize].node.as_ref().map(|n| n.term()) {
                let e = self.acked_by_term.entry(t).or_default();
                *e = (*e).max(index);
            }
        }
        self.emit(format!(
            "{{\"t\":{},\"k\":\"ack\",\"req\":{},\"n\":{},\"idx\":{},\"lvl\":\"{:?}\",\"deg\":{}}}",
            self.now, req, node, index, level, degraded as u8));
        if level != Durability::Fast && self.last_confirmed < self.heal_at {
            self.checker.stats.quiet(self.last_confirmed, self.now.min(self.heal_at));
            self.last_confirmed = self.now;
        }
        if level != Durability::Fast && self.now >= self.heal_at {
            self.last_progress = self.now;
        }
        if let Some(c) = self.client_of(req) {
            self.clients[c].busy = None;
            self.clients[c].guess = Some(node);
            let think = self.rng.below(3_000);
            self.schedule(self.now + think, Event::ClientGo { client: c });
        }
    }

    fn on_reject(&mut self, req: u64, reason: RejectReason) {
        self.checker.stats.rejects += 1;
        self.emit(format!("{{\"t\":{},\"k\":\"reject\",\"req\":{},\"why\":\"{}\"}}", self.now, req,
            match reason { RejectReason::NotLeader { .. } => "not-leader", RejectReason::Indeterminate => "indeterminate" }));
        if let Some(c) = self.client_of(req) {
            self.clients[c].busy = None;
            self.clients[c].guess = match reason {
                RejectReason::NotLeader { hint } => hint,
                RejectReason::Indeterminate => None,
            };
            self.schedule(self.now + 2_000, Event::ClientGo { client: c });
        }
    }

    // ----------------------------------------------------------------- faults

    fn crash(&mut self, id: NodeId) {
        let clean = self.rng.chance(200_000);
        self.crash_with(id, clean, false);
    }

    fn crash_with(&mut self, id: NodeId, clean: bool, wipe: bool) {
        let n = &mut self.nodes[id as usize];
        let Some(node) = n.node.take() else { return };
        n.clean = clean && node.may_stop_clean() && !n.installing && n.apply_q.is_empty();
        if n.clean {
            let all = n.disk.flush_mark();
            n.disk.complete_flush(all);
        }
        let clean = n.clean;
        n.inc += 1;
        n.stalled_until = 0;
        n.fetching = false;
        n.apply_q.clear();
        n.slow_store_until = 0;
        if !n.installing {
            n.copy = None;
        }
        let recovered = n.disk.crash(&mut self.rng);
        let lost = recovered.lost;
        if wipe || self.cfg.wipes && !clean && self.rng.chance(400_000) {
            if self.members[id as usize].1 == NodeKind::Data {
                // (In a take-over its files are empty already: what it holds
                // is the copy, on that disk too.)
                let state = match &n.copy {
                    Some((_, _, state)) if n.installing => state,
                    _ => &recovered.state,
                };
                let entries = state.iter().map(|x| x.1).chain(recovered.log.iter().map(|e| e.checksum));
                for (i, checksum) in entries.enumerate() {
                    self.erased.entry((i as Index + 1, checksum)).or_default().insert(id, self.now);
                }
            }
            n.disk = SimDisk::default();
            // A wiped node has no applied state for the end-of-run checks.
            n.applied.clear();
            n.wiped = Some((0, BTreeMap::new()));
            // (The copy it was taking over was on that disk as well. Kept, it
            // replaced the newer state the node was rebuilt from.)
            (n.installing, n.copy) = (false, None);
            self.log(|| format!("WIPE node {}", id));
        }
        self.checker.stats.crashes += 1;
        self.checker.stats.lost_unflushed_ops += lost as u64;
        self.log(|| format!("{} node {} (lost {} unflushed log ops)", if clean { "STOP" } else { "CRASH" }, id, lost));
        if !clean || self.nodes[id as usize].wiped.is_some() {
            self.crashed[id as usize] = self.now;
            if self.impaired_count() > (self.nodes.len() - 1) / 2 {
                self.many_down = self.now;
            }
        }
        self.snapshot(id);
        let back = self.now + self.rng.between(20_000, 800_000);
        self.schedule(back, Event::Restart { node: id });
    }

    fn restart(&mut self, id: NodeId) {
        if self.alive(id) {
            return;
        }
        let seed = self.rng.next_u64();
        let n = &mut self.nodes[id as usize];
        if n.wiped.is_some() {
            n.wiped = Some((seed, BTreeMap::new()));
            self.log(|| format!("node {} starts without files", id));
            self.schedule(self.now + 1, Event::Rebuild { node: id });
            return;
        }
        if std::mem::take(&mut n.installing) {
            let (at, term, state) = n.copy.take().expect("the copy that is taken over");
            if self.cfg.cut != Some(true) {
                n.disk.set_base((at, term), state, Vec::new());
            }
        }
        let rec = n.disk.crash(&mut self.rng); // no-op: disk is already in its crashed state
        let group_commit = self.nodes.iter().filter_map(|x| x.node.as_ref()).map(|x| x.commit_index()).max().unwrap_or(0);
        let n = &mut self.nodes[id as usize];
        n.rejoin_at = group_commit;
        // The engine restarts from its checkpoint (the log base) and replays the log after it.
        n.applied = rec.state;
        if let Some(engine) = &mut self.engine {
            engine.replace(id, n.applied.len() as Index);
        }
        let start = if n.clean { Node::restore_clean } else { Node::restore };
        let mut cfg = Config { election_timeout: n.et, ..self.core_cfg.clone() };
        let lose = std::mem::take(&mut n.lose_next);
        if lose || self.cfg.short_restarts && self.restart_rng.below(2) == 0 {
            cfg.election_timeout /= 4;
            cfg.heartbeat = (cfg.heartbeat / 4).max(1);
        }
        // (before, on disk) as wal::promise_at_start gives them.
        let (before, on_disk) = if lose || self.cfg.lose_promise && self.restart_rng.below(2) == 0 {
            n.disk.promise = 0;
            (if self.cfg.plant_promise_now { cfg.election_timeout } else { SIM_MAX_ELECTION_TIMEOUT }, 0)
        } else {
            (n.disk.promise, n.disk.promise)
        };
        let local = (self.now as u128 * n.rate_ppm as u128 / 1_000_000) as Micros;
        let mut node = start(id, self.members.clone(), cfg, local, seed, rec.hard, rec.base, rec.log);
        node.promised_before(before, on_disk);
        n.node = Some(node);
        n.old = self.cfg.mixed_versions && self.version_rng.below(2) == 0;
        let inc = n.inc;
        self.log(|| format!("RESTART node {}", id));
        self.snapshot(id);
        self.schedule(self.now + 1, Event::Tick { node: id, inc });
        // Its links are new: what the old ones proved of it is forgotten.
        for other in 0..self.nodes.len() as NodeId {
            if other != id && self.nodes[other as usize].node.is_some() {
                self.step(other, Input::LinkReset { peer: id });
            }
        }
    }

    /// As the server does it (rebuild.rs): ask everybody, and take the state
    /// of the Peacekeeper once what it logged at the first question is durable.
    fn rebuild(&mut self, id: NodeId) {
        let Some((start, mut terms)) = self.nodes[id as usize].wiped.clone() else { return };
        let mut state = None;
        for o in 0..self.nodes.len() as NodeId {
            let shut = self.blocked.contains(&(id, o)) || self.blocked.contains(&(o, id)) || self.now < self.nodes[o as usize].stalled_until;
            if o == id || !self.alive(o) || shut || self.rng.chance(100_000) {
                continue;
            }
            self.step(o, Input::Rebuild { node: id, start });
            let Some(n) = self.nodes[o as usize].node.as_ref() else { continue };
            terms.insert(o, n.term());
            let at = n.durable_index();
            if n.rebuild_ready(id, start).is_some_and(|r| r.0) && self.nodes[o as usize].applied.len() as Index >= at {
                state = Some((o, at, n.term_of(at).expect("the durable end is in the log"), n.term()));
            }
        }
        let enough = terms.len() >= Node::rebuild_hears(self.nodes.len());
        let spent = terms.values().copied().max().unwrap_or(0);
        let Some((from, index, term, leads)) = state.filter(|_| enough) else {
            self.nodes[id as usize].wiped = Some((start, terms));
            let next = self.now + self.rng.between(5_000, 50_000);
            self.schedule(next, Event::Rebuild { node: id });
            return;
        };
        let data = self.members[id as usize].1 == NodeKind::Data;
        let state = if data { self.nodes[from as usize].applied[..index as usize].to_vec() } else { Vec::new() };
        if data {
            self.checker.on_install(self.now, id, &state);
        }
        self.checker.stats.rebuilds += 1;
        self.log(|| format!("node {} rebuilt from node {}: state {} (term {}), votes after term {}", id, from, index, term, spent.max(leads)));
        let n = &mut self.nodes[id as usize];
        n.wiped = None;
        n.disk.hard = HardState { term: spent.max(leads), voted_for: Some(id) };
        n.disk.set_base((index, term), state, Vec::new());
        self.restart(id);
    }

    /// Copy `from`'s engine state up to `index` into `node`, if `from` still has it.
    fn finish_fetch(&mut self, node: NodeId, from: NodeId, index: Index, term: Term) {
        if self.cfg.copies {
            return self.take_over(node, index);
        }
        let src = &self.nodes[from as usize];
        let ok = src.node.is_some()
            && src.applied.len() as Index >= index
            && src.applied[index as usize - 1].0 == term
            && !self.blocked.contains(&(from, node))
            && !self.rng.chance(50_000);
        if !ok {
            self.log(|| format!("node {} snapshot fetch {} from {} failed", node, index, from));
            self.step(node, Input::SnapshotFailed { index });
            return;
        }
        let own = &self.nodes[node as usize];
        if own.applied.len() as Index >= index || own.node.as_ref().is_some_and(|n| n.term_of(index) == Some(term)) {
            // The engine got there through the log while the fetch ran: keep it.
            self.step(node, Input::SnapshotFailed { index });
            return;
        }
        let state = src.applied[..index as usize].to_vec();
        self.checker.on_install(self.now, node, &state);
        self.checker.stats.snapshots += 1;
        self.log(|| format!("node {} installs snapshot {} (term {}) from {}", node, index, term, from));
        self.nodes[node as usize].applied = state;
        if let Some(engine) = &mut self.engine {
            engine.replace(node, index);
        }
        self.step(node, Input::SnapshotInstalled { index, term });
    }

    /// As the server does it (server.rs, SnapFetched and BaseInstalled): the
    /// log goes, then comes the new base; until then the node does nothing else.
    fn take_over(&mut self, node: NodeId, index: Index) {
        let me = &self.nodes[node as usize];
        let applied = me.applied.len() as Index;
        if !me.copy.as_ref().is_some_and(|c| me.node.as_ref().unwrap().wants_copy(c.0, c.1, applied)) {
            self.nodes[node as usize].copy = None;
            return self.step(node, Input::SnapshotFailed { index });
        }
        let lat = self.rng.between(100, 5_000);
        let n = &mut self.nodes[node as usize];
        n.disk.empty();
        n.installing = true;
        n.stalled_until = n.stalled_until.max(self.now + lat + 1);
        let inc = n.inc;
        let others = self.impaired_count() - 1; // (this one stands still by now)
        // With lost files a second failure at once can leave nobody who may
        // vote (docs/02 §5, "When a person gives a node up"): 25 of 300 such
        // runs ended so, by this cut while another node was down.
        let one_too_many = !self.cfg.cut_second && self.cfg.wipes && self.cfg.mode == Mode::SingleFault && others > 0;
        if self.cfg.cut.is_some() && self.now < self.heal_at && self.rng.chance(500_000) && !one_too_many {
            self.checker.stats.cuts += 1;
            self.log(|| format!("node {node} is cut off in the take-over of a copy"));
            self.crash_with(node, false, false);
        } else {
            self.schedule(self.now + lat, Event::Installed { node, inc });
        }
    }

    fn installed(&mut self, node: NodeId) {
        let n = &mut self.nodes[node as usize];
        n.installing = false;
        let (at, term, state) = n.copy.take().expect("the copy that is taken over");
        n.disk.set_base((at, term), state.clone(), Vec::new());
        n.applied = state.clone();
        if let Some(engine) = &mut self.engine {
            engine.replace(node, at);
        }
        self.checker.on_install(self.now, node, &state);
        self.checker.stats.snapshots += 1;
        self.log(|| format!("node {node} installs snapshot {at} (term {term})"));
        self.step(node, Input::SnapshotInstalled { index: at, term });
    }

    /// The store of `id` takes in up to `most` entries of those that wait.
    fn apply_some(&mut self, id: NodeId, most: usize) {
        for _ in 0..most {
            let n = &mut self.nodes[id as usize];
            let Some(entry) = n.apply_q.pop_front() else { return };
            let have = n.applied.len();
            if self.cfg.copies && entry.index as usize <= have {
                continue; // (the copy had it)
            }
            if entry.index as usize != have + 1 {
                self.checker.fail(self.now, format!("node {} applied index {} after {}", id, entry.index, have));
            }
            if let Some(engine) = &mut self.engine {
                engine.apply(id, &entry);
                if let Some(next) = n.apply_q.front() {
                    engine.start(id, next);
                }
            }
            n.applied.push((entry.term, entry.checksum));
            self.checker.on_apply(self.now, id, &entry);
        }
    }

    /// The Peacekeeper stands still until another one asks for a pre-vote, or
    /// some time longer, and half of the links are slow: they lose nothing,
    /// and keep the order. So it is back, and heard by some, while pre-votes
    /// and votes asked for in its absence, and the answers, are still on
    /// their way (docs/16-read-lease.md, 16.2).
    fn late_begin(&mut self) -> bool {
        let Some(l) = self.current_leader().filter(|_| self.blocked.is_empty() && self.impaired_count() == 0) else { return false };
        let et = self.nodes[l as usize].et;
        self.still = Some((l, self.now + 4 * et));
        let n = self.nodes.len() as NodeId;
        for (from, to) in (0..n).flat_map(|a| (0..n).map(move |b| (a, b))).filter(|(a, b)| a != b) {
            if self.rng.chance(500_000) {
                let most = et >> self.rng.below(5);
                let by = self.rng.between(1_000, most);
                self.late.insert((from, to), by);
            }
        }
        self.log(|| format!("SCENARIO late: leader {l} stands still, slow links {:?}", self.late));
        self.late_step();
        true
    }

    fn late_step(&mut self) {
        match self.still {
            Some((l, until)) if self.now < until => {
                self.nodes[l as usize].stalled_until = self.now + 1_500;
                self.schedule(self.now + 1_000, Event::Late);
            }
            Some((l, _)) => {
                self.log(|| format!("LATE: node {l} runs again"));
                self.still = None;
                let at = self.now + 2 * self.nodes[l as usize].et;
                self.schedule(at, Event::Late);
            }
            None => self.late.clear(),
        }
    }

    fn copy_begin(&mut self) -> bool {
        let Some(a) = self.current_leader().filter(|_| self.blocked.is_empty() && self.impaired_count() == 0) else { return false };
        let others: Vec<NodeId> = self.data_nodes().into_iter().filter(|i| *i != a).collect();
        if others.len() < 2 {
            return false;
        }
        let b = others[self.rng.below(others.len() as u64) as usize];
        self.log(|| format!("SCENARIO copy: node {b} falls behind {a}"));
        self.isolate(b);
        self.copy_next(Copy { a, b, step: 1 }, 100_000, 500_000);
        true
    }

    fn copy_next(&mut self, c: Copy, from: Micros, to: Micros) {
        self.copy = Some(c);
        let at = self.now + self.rng.between(from, to);
        self.schedule(at, Event::Copy);
    }

    /// B copies A's state: A is cut off now, and the copy takes this long.
    fn copy_begins(&mut self, id: NodeId, from: NodeId) -> Option<Micros> {
        let c = self.copy.filter(|c| c.step == 2 && c.b == id && c.a == from)?;
        self.isolate(from);
        let lat = self.rng.between(150_000, 900_000);
        if self.rng.chance(800_000) {
            self.nodes[id as usize].slow_store_until = self.now + lat + self.rng.below(200_000);
        }
        self.copy_next(Copy { step: 3, ..c }, lat, lat + 60_000);
        Some(lat)
    }

    fn copy_step(&mut self) {
        let Some(c) = self.copy else { return };
        match c.step {
            1 => {
                if self.alive(c.a) {
                    // (Nobody else drops the start of its log meanwhile.)
                    let upto = self.nodes[c.a as usize].applied.len() as Index;
                    self.step(c.a, Input::Compact { upto });
                }
                self.blocked.clear();
                self.copy_next(Copy { step: 2, ..c }, 300_000, 400_000);
            }
            3 => {
                self.blocked.clear();
                let lost = self.current_leader().filter(|l| *l != c.b);
                self.log(|| format!("COPY node {} is back, and {lost:?} goes", c.a));
                if let Some(l) = lost.filter(|_| self.cfg.mode == Mode::Chaos || self.impaired_count() == 0) {
                    self.crash(l);
                }
                self.copy_next(Copy { step: 4, ..c }, 300_000, 1_000_000);
            }
            _ => {
                self.copy = None;
                self.blocked.clear();
            }
        }
    }

    /// `id` leads by the vote of a node that recovers: it has every `default`
    /// write that was confirmed in the term it led last, or after it.
    fn leads_again(&mut self, id: NodeId, term: Term) {
        let led = self.checker.leaders.range(..term).rev().find(|(_, l)| **l == id).map_or(0, |(t, _)| *t);
        let n = self.nodes[id as usize].node.as_ref().expect("it leads");
        let has = |d: &Confirmation| d.index <= n.snapshot_index() || n.entry(d.index).is_some_and(|e| e.checksum == d.checksum);
        let gone: Vec<String> = self.confirmed.iter().filter(|(_, d)| d.level == Durability::Default && d.term >= led && !has(d)).map(|(r, d)| format!("req {r} at index {} of term {}", d.index, d.term)).collect();
        if let Some(first) = gone.first() {
            self.checker.fail(self.now, format!("VOTE OF A RECOVERING NODE: node {id} leads term {term}, led term {led} before, and lacks {} confirmed writes: {first}", gone.len()));
        }
    }

    /// Nobody leads, and a node that runs led the last term anybody had, while
    /// enough others run to elect it.
    fn could_go_on(&self) -> bool {
        let up = |n: &&SimNode| n.node.is_some() && !n.old;
        let Some((last, l)) = self.checker.leaders.last_key_value() else { return false };
        let ready = self.nodes.get(*l as usize).filter(up).and_then(|n| n.node.as_ref()).is_some_and(|n| n.led() == *last && n.term() <= last + 1);
        ready && self.current_leader().is_none() && self.nodes.iter().filter(up).count() > self.nodes.len() / 2
    }

    fn again_begin(&mut self) -> bool {
        let n = self.nodes.len();
        let Some(l) = self.current_leader().filter(|_| self.blocked.is_empty() && self.impaired_count() == 0) else { return false };
        let data: Vec<NodeId> = self.data_nodes().into_iter().filter(|i| *i != l).collect();
        if data.is_empty() || n < 3 {
            return false;
        }
        let back = data[self.rng.below(data.len() as u64) as usize];
        let mut lost: Vec<NodeId> = (0..n as NodeId).filter(|i| *i != l && *i != back).collect();
        while lost.len() > (n - 1) / 2 {
            lost.remove(self.rng.below(lost.len() as u64) as usize);
        }
        let cut = self.rng.below(2) == 0;
        self.log(|| format!("SCENARIO again: leader {l}{}, node {back} is to crash, {lost:?} to lose their files", if cut { ", cut off," } else { "" }));
        if cut {
            self.isolate(l);
        }
        let early = cut && self.rng.below(2) == 0;
        if early {
            self.nodes[back as usize].slow_disk_until = self.now + 900_000;
        }
        let at = self.now + if early { 0 } else if cut { self.rng.between(400_000, 900_000) } else { self.rng.between(1_000, 50_000) };
        self.again = Some(Again { back, lost, step: !early as u8, until: self.now + 900_000, l });
        self.schedule(at, Event::Again);
        true
    }

    fn again_step(&mut self) {
        let Some(a) = self.again.clone() else { return };
        let next = match a.step {
            0 if self.now < a.until && self.current_leader().map_or(true, |x| x == a.l) => {
                self.schedule(self.now + 1_000, Event::Again);
                return;
            }
            0 => self.rng.between(500, 30_000),
            1 => {
                self.crash_with(a.back, false, false);
                self.rng.between(1, 100_000)
            }
            2 => {
                for x in &a.lost {
                    self.crash_with(*x, false, true);
                }
                self.rng.between(200_000, 600_000)
            }
            3 => {
                self.blocked.clear();
                1_500_000
            }
            _ => {
                self.again = None;
                return;
            }
        };
        self.again = Some(Again { step: a.step + 1, ..a });
        self.schedule(self.now + next, Event::Again);
    }

    fn fig8_on_leader(&mut self, id: NodeId, term: Term) {
        let Some(mut f) = self.fig8 else { return };
        if f.stage == 1 && id != f.a && term > f.a_term {
            f.b = Some(id);
            f.b_term = term;
            f.stage = 2;
            self.fig8 = Some(f);
            self.isolate(id); // its first Appends are dropped at delivery
            let at = self.now + self.rng.between(10_000, 200_000);
            self.schedule(at, Event::Fig8Heal);
        } else if f.stage == 3 && id == f.a && term > f.b_term {
            f.stage = 4;
            self.fig8 = Some(f);
            let at = self.now + self.rng.between(0, 20_000);
            self.schedule(at, Event::Fig8Cut);
        }
    }

    /// Everybody can talk to everybody, and has for a while: cut the group in
    /// two, the Peacekeeper with two others on one side.
    fn spent_begin(&mut self) -> bool {
        let data = |i: NodeId| self.members[i as usize].1 == NodeKind::Data;
        let n = self.nodes.len() as NodeId;
        let Some(l) = self.current_leader().filter(|_| n >= 5 && self.blocked.is_empty() && (0..n).all(|i| self.alive(i))) else { return false };
        let rest: Vec<NodeId> = (0..n).filter(|i| *i != l).collect();
        let from = self.rng.below(rest.len() as u64) as usize;
        let mut other: Vec<NodeId> = (0..rest.len()).map(|k| rest[(from + k) % rest.len()]).collect();
        let stays = other.split_off(n as usize / 2 + 1);
        // (Somebody on each side has to be able to lead.)
        if !other.iter().any(|i| data(*i)) || !stays.iter().any(|i| data(*i)) {
            return false;
        }
        self.log(|| format!("SCENARIO spent vote: leader {l} with {stays:?}, cut off: {other:?}"));
        for a in &other {
            for b in stays.iter().chain([&l]) {
                self.blocked.insert((*a, *b));
                self.blocked.insert((*b, *a));
            }
        }
        let term = self.nodes[l as usize].node.as_ref().map_or(0, |n| n.term());
        self.spent_next(Spent { l, term, other, x: None, due: self.now + 2_000_000 });
        true
    }

    /// The other side has a leader in a later term: one that voted for it
    /// loses its files and wakes up on the first side.
    fn spent_on_leader(&mut self, id: NodeId, term: Term) {
        let Some(s) = self.spent.clone().filter(|s| s.x.is_none() && s.other.contains(&id) && term > s.term) else { return };
        let voters: Vec<NodeId> = s.other.iter().copied().filter(|i| *i != id && self.alive(*i)).collect();
        if voters.is_empty() {
            return;
        }
        let x = voters[self.rng.below(voters.len() as u64) as usize];
        self.blocked.retain(|(a, b)| *a != x && *b != x);
        for o in s.other.iter().filter(|o| **o != x) {
            self.blocked.insert((x, *o));
            self.blocked.insert((*o, x));
        }
        self.crash_with(x, false, true);
        self.log(|| format!("SPENT node {x} voted for {id} in term {term}, is empty now and hears the other side"));
        // It has some time to get a state; then the first leader is stopped
        // cleanly, and votes again as soon as it is back: with the empty node
        // that side is a majority now, still in the first term.
        let due = self.now + self.rng.between(900_000, 1_500_000);
        self.spent_next(Spent { x: Some(x), due, ..s });
    }

    fn spent_next(&mut self, s: Spent) {
        self.schedule(s.due, Event::Spent);
        self.spent = Some(s);
    }

    fn spent_step(&mut self) {
        if self.spent.as_ref().is_some_and(|s| self.now < s.due) {
            return; // (a step that came before took its place)
        }
        match self.spent.take() {
            Some(s) if s.x.is_some() && s.l != NodeId::MAX => {
                self.crash_with(s.l, true, false);
                self.spent_next(Spent { l: NodeId::MAX, due: self.now + 1_500_000, ..s });
            }
            Some(_) => {
                self.log(|| "SPENT end: HEAL network".to_string());
                self.blocked.clear();
            }
            None => {}
        }
    }

    fn current_leader(&self) -> Option<NodeId> {
        let mut best: Option<(Term, NodeId)> = None;
        for (i, n) in self.nodes.iter().enumerate() {
            if let Some(x) = &n.node {
                if x.is_leader() && best.map_or(true, |(t, _)| x.term() > t) {
                    best = Some((x.term(), i as NodeId));
                }
            }
        }
        best.map(|(_, i)| i)
    }

    fn isolate(&mut self, pick: NodeId) {
        self.log(|| format!("ISOLATE node {}", pick));
        for other in 0..self.nodes.len() as NodeId {
            if other != pick {
                self.blocked.insert((pick, other));
                self.blocked.insert((other, pick));
            }
        }
    }

    fn inject_fault(&mut self) {
        if self.fig8.is_some() || self.spent.is_some() || self.copy.is_some() || self.again.is_some() || !self.late.is_empty() {
            return; // let the scenario play out undisturbed
        }
        // The promise scenario: the Peacekeeper cut off from the other data
        // nodes keeps its lease through the voter that still echoes; that
        // voter comes back at once without its promise and with a short
        // timeout. (Its own random numbers: other runs stay the same.)
        // (Two faults at once: chaos mode only.)
        if self.cfg.lose_promise && self.cfg.mode == Mode::Chaos && self.restart_rng.chance(150_000) {
            if let Some(l) = self.current_leader() {
                let n = self.nodes.len() as NodeId;
                let data: Vec<NodeId> = (0..n).filter(|i| *i != l && self.alive(*i) && self.members[*i as usize].1 == NodeKind::Data).collect();
                let voters: Vec<NodeId> = (0..n).filter(|i| *i != l && self.alive(*i) && !data.contains(i)).collect();
                if let (false, Some(&w)) = (data.is_empty(), voters.first()) {
                    let wait = data.iter().map(|d| self.nodes[*d as usize].et).max().unwrap_or(0);
                    for d in &data {
                        self.blocked.insert((l, *d));
                        self.blocked.insert((*d, l));
                    }
                    self.log(|| format!("SCENARIO promise: leader {} cut from data nodes {:?}, voter {} crashes in {} us", l, data, w, wait));
                    self.schedule(self.now + wait, Event::PromiseCrash { node: w });
                    return;
                }
            }
        }
        if self.cfg.spent && self.spent_begin() || self.cfg.copies && self.copy_begin() || self.cfg.late && self.late_begin() || self.cfg.again && self.again_begin() {
            return;
        }
        if self.rng.chance(100_000) {
            if let Some(a) = self.current_leader() {
                let a_term = self.nodes[a as usize].node.as_ref().map(|n| n.term()).unwrap_or(0);
                self.fig8 = Some(Fig8 { a, a_term, b: None, b_term: 0, stage: 1 });
                self.log(|| format!("SCENARIO fig8: cut off leader {}", a));
                self.isolate(a);
                return;
            }
        }
        let n = self.nodes.len() as u64;
        let mut pick = self.rng.below(n) as NodeId;
        if self.rng.chance(500_000) {
            if let Some(l) = self.current_leader() {
                pick = l; // half the faults go for the Peacekeeper
            }
        }
        // Targeted combination: crash a follower, then cut off the Peacekeeper
        // while that follower is still recovering.
        if self.rng.chance(150_000) {
            let leader = self.current_leader();
            let followers: Vec<NodeId> = (0..n as NodeId).filter(|i| self.alive(*i) && Some(*i) != leader).collect();
            let allowed = self.cfg.mode == Mode::Chaos || self.impaired_count() == 0;
            if allowed && !followers.is_empty() {
                let f = followers[self.rng.below(followers.len() as u64) as usize];
                self.crash(f);
                let at = self.now + self.rng.between(1_000, 300_000);
                self.schedule(at, Event::IsolateLeader);
                return;
            }
        }
        // Targeted: the amnesia scenario. Follower B falls behind, follower A
        // acks writes it holds only in memory and crashes, then the
        // Peacekeeper is cut off. A must not help elect B over writes A forgot.
        if self.rng.chance(150_000) {
            if let Some(l) = self.current_leader() {
                let fs: Vec<NodeId> = (0..n as NodeId)
                    .filter(|i| *i != l && self.alive(*i) && self.members[*i as usize].1 == NodeKind::Data)
                    .collect();
                let others: Vec<NodeId> = (0..n as NodeId).filter(|i| *i != l && self.alive(*i)).collect();
                if !fs.is_empty() && others.len() >= 2 {
                    let a = fs[self.rng.below(fs.len() as u64) as usize];
                    let bs: Vec<NodeId> = others.into_iter().filter(|i| *i != a).collect();
                    let b = bs[self.rng.below(bs.len() as u64) as usize];
                    self.log(|| format!("SCENARIO amnesia: leader {} behind {} crash {}", l, b, a));
                    self.blocked.insert((l, b));
                    self.nodes[a as usize].slow_disk_until = self.now + 400_000;
                    let crash_at = self.now + self.rng.between(5_000, 60_000);
                    self.schedule(crash_at, Event::Crash { node: a });
                    let iso_at = crash_at + self.rng.between(1_000, 100_000);
                    self.schedule(iso_at, Event::IsolateLeader);
                    return;
                }
            }
        }
        match self.rng.below(107) {
            0..=19 => {
                let allowed = match self.cfg.mode {
                    Mode::SingleFault => self.impaired_count() == 0,
                    Mode::Chaos => true,
                };
                if allowed {
                    self.crash(pick);
                }
            }
            20..=39 => {
                let crashed: Vec<NodeId> =
                    (0..n as NodeId).filter(|i| !self.alive(*i)).collect();
                if !crashed.is_empty() {
                    let c = crashed[self.rng.below(crashed.len() as u64) as usize];
                    self.restart(c);
                }
            }
            40..=54 => self.isolate(pick),
            55..=64 => {
                let other = self.rng.below(n) as NodeId;
                if other != pick {
                    self.log(|| format!("BLOCK {} -> {}", pick, other));
                    self.blocked.insert((pick, other));
                }
            }
            65..=79 => {
                self.log(|| "HEAL network".to_string());
                self.blocked.clear();
            }
            80..=87 => {
                let levels = [0, 0, 10_000, 100_000, 300_000];
                self.drop_ppm = levels[self.rng.below(levels.len() as u64) as usize];
                self.dup_ppm = levels[self.rng.below(levels.len() as u64) as usize];
                let (d, u) = (self.drop_ppm, self.dup_ppm);
                self.log(|| format!("NET drop={}ppm dup={}ppm", d, u));
            }
            88..=94 => {
                let until = self.now + self.rng.between(50_000, 500_000);
                self.nodes[pick as usize].slow_disk_until = until;
                self.log(|| format!("SLOW DISK node {} until {}", pick, until));
            }
            95..=101 => {
                let allowed = match self.cfg.mode {
                    Mode::SingleFault => self.impaired_count() == 0,
                    Mode::Chaos => true,
                };
                if allowed && self.alive(pick) {
                    let until = self.now + self.rng.between(50_000, 600_000);
                    self.nodes[pick as usize].stalled_until = until;
                    self.log(|| format!("STALL node {} until {}", pick, until));
                }
            }
            _ => {
                if self.cfg.mode == Mode::Chaos {
                    self.log(|| "POWER CUT: every node".to_string());
                    for i in 0..n as NodeId {
                        self.crash(i);
                    }
                }
            }
        }
    }

    fn heal(&mut self) {
        self.log(|| "=== HEAL: faults off, network healed, every node restarting".to_string());
        self.faults_on = false;
        self.fig8 = None;
        self.spent = None;
        self.copy = None;
        self.again = None;
        self.late.clear();
        self.still = None;
        self.blocked.clear();
        self.drop_ppm = 0;
        self.dup_ppm = 0;
        for n in &mut self.nodes {
            n.slow_disk_until = 0;
            n.slow_store_until = 0;
            n.stalled_until = 0;
        }
        for i in 0..self.nodes.len() as NodeId {
            if !self.alive(i) {
                self.restart(i);
            }
        }
    }

    // ----------------------------------------------------------- final checks

    /// Is a node without files waiting, and nobody can lead, because a witness
    /// knows of an entry that no data node has? It may have been confirmed by
    /// the lost disk and the witness, so to wait is right (docs/02 §5).
    fn nobody_has_it(&self) -> bool {
        let end = |k| self.nodes.iter().filter_map(|n| n.node.as_ref()).filter(|n| n.kind() == k).map(|n| (n.last_term(), n.last_index())).max();
        self.nodes.iter().any(|n| n.wiped.is_some()) && self.current_leader().is_none() && end(NodeKind::Witness) > end(NodeKind::Data)
    }

    fn final_checks(&mut self) {
        // Nobody writes any more: an Append that brings about an answer that
        // brings about an Append for nothing would still go round.
        if let Some((link, n)) = self.flying.iter().max_by_key(|(_, n)| **n).filter(|(_, n)| **n > AT_REST) {
            let msg = format!("PILE-UP: {n} messages still on the link {link:?} with nothing to send");
            self.checker.fail(self.now, msg);
        }
        if self.nobody_has_it() {
            self.checker.stats.waits += 1;
        } else {
            self.check_progress();
        }
        // Even an intentional wait must pass the consistency and loss checks.
        // Every data node's engine must agree on the common prefix.
        let data = self.data_nodes();
        for w in data.windows(2) {
            let (a, b) = (&self.nodes[w[0] as usize].applied, &self.nodes[w[1] as usize].applied);
            let common = a.len().min(b.len());
            if let Some(i) = (0..common).find(|&i| a[i] != b[i]) {
                self.checker.violations.push(format!(
                    "DIVERGENCE: nodes {} and {} applied different entries at index {}", w[0], w[1], i + 1));
            }
        }
        let longest = data.iter().map(|d| &self.nodes[*d as usize].applied).max_by_key(|a| a.len()).cloned().unwrap_or_default();
        self.count_losses(&longest);
    }

    fn check_progress(&mut self) {
        let now = self.now;
        self.checker.stats.stalls += self.could_go_on() as u64;
        self.checker.stats.sure = self.nodes.iter().filter_map(|n| n.node.as_ref()).filter(|n| !n.is_recovering()).count() as u64;
        // Liveness: once healed, the group must confirm writes again within 3 s
        // (or 60% of a shorter heal phase).
        let window = 3_000_000.min(self.cfg.heal_time * 6 / 10);
        if self.last_progress < self.heal_at + window || self.last_progress == 0 {
            let lp = self.last_progress;
            self.checker.fail(now, format!("LIVENESS: no confirmed write in the last part of the heal phase (last at {})", lp));
        }
        for (i, n) in self.nodes.iter().enumerate() {
            match &n.node {
                None => self.checker.violations.push(format!("node {} still down at the end", i)),
                Some(x) if x.is_recovering() => {
                    self.checker.violations.push(format!("node {} still recovering at the end", i))
                }
                _ => {}
            }
        }
        // Quiet tail: every data node must have applied everything committed.
        let top = self.nodes.iter().filter_map(|n| n.node.as_ref()).map(|x| x.commit_index()).max().unwrap_or(0);
        for d in self.data_nodes() {
            let have = self.nodes[d as usize].applied.len() as Index;
            if self.alive(d) && have < top {
                self.checker.violations.push(format!(
                    "CONVERGENCE: data node {} applied {} of {} after the quiet end of the run and {} s more", d, have, top, DRAIN / 1_000_000));
            }
        }
    }

    /// The word for a confirmed write that no store has. It is on a disk, and
    /// nobody leads who could go on without it: kept. Else it is lost.
    fn missing(&self, index: Index, checksum: u64) -> (&'static str, String) {
        let on: Vec<NodeId> = self.data_nodes().into_iter().filter(|d| self.nodes[*d as usize].disk.keeps(index, checksum)).collect();
        if on.is_empty() || self.current_leader().is_some() {
            return ("LOST", String::new());
        }
        ("KEPT BUT NOT READABLE", format!(", on the disk of {on:?}"))
    }

    /// Count before selecting examples. Losing two entries at the same
    /// position is two losses, losing several copies of one is only one.
    fn count_losses(&mut self, longest: &[(Term, u64)]) {
        let (mut bad, mut told) = (Vec::new(), Vec::new());
        for (&req, d) in &self.confirmed {
            // Even Fast is on a majority of disks once this term was
            // voluntarily handed over. Check that prefix separately from
            // Fast writes exposed to a crash before a hand-over.
            let handed = d.level == Durability::Fast && self.handed_over.contains(&d.term);
            self.checker.stats.fast_handed += u64::from(handed);
            let applied = longest.get(d.index as usize - 1);
            if applied.is_some_and(|x| x.1 == d.checksum) { continue; }
            let strict = self.checker.strict(d.level);
            let (word, on) = if strict && applied.is_some() {
                ("LOST", String::from(": replaced"))
            } else {
                self.missing(d.index, d.checksum)
            };
            let stats = &mut self.checker.stats;
            let counts = match d.level {
                Durability::Fast => {
                    stats.lost_fast += (word == "LOST") as u64;
                    if handed && word == "LOST" {
                        bad.push(format!("LOST Fast WRITE req {req} at index {} after hand-over of term {}", d.index, d.term));
                    }
                    continue;
                }
                Durability::Default => &mut stats.default_losses,
                Durability::Instant => &mut stats.instant_losses,
            };
            let line = |w: &str| format!("{w} {:?} WRITE req {req} at index {}{on}; had by {:?} when confirmed", d.level, d.index, d.had);
            if word != "LOST" {
                counts.kept += 1;
                if strict && stats.waits == 0 { bad.push(line(word)); } else { told.push(line(word)); }
                continue;
            }
            let erased = self.erased.get(&(d.index, d.checksum));
            // Require evidence of this very entry on a wiped data disk,
            // and of erasure of every known holder at confirmation.
            let wiped = erased.is_some_and(|disks| {
                d.had.iter().all(|id| disks.get(id).is_some_and(|t| *t >= d.at))
            });
            let one_copy = wiped && d.had.len() == 1;
            if d.level == Durability::Instant {
                if wiped {
                    counts.one_copy += one_copy as u64;
                    counts.wiped += 1;
                    told.push(format!("{}; flushed copies wiped", line("LOST")));
                } else {
                    counts.unexplained += 1;
                    bad.push(line("LOST"));
                }
                continue;
            }
            // Keep the historical counter for comparisons. An overlap
            // can precede the reply and later also be followed by a crash.
            let excess = !strict && self.many_down >= d.at;
            if excess { stats.gone_default += 1; }
            if !d.down_at_confirmation && wiped && (one_copy || stats.waits != 0) {
                counts.wiped += 1;
                counts.one_copy += one_copy as u64;
                told.push(line("LOST, COPIES WIPED:"));
                continue;
            }
            if d.down_at_confirmation {
                counts.overlap += 1;
            } else if !excess {
                counts.unexplained += 1;
            } else if erased.is_some() {
                counts.wiped += 1;
            } else {
                counts.excess += 1;
            }
            if excess {
                let all = d.had.iter().all(|n| self.crashed[*n as usize] >= d.at);
                told.push(line(if all { "LOST, MORE FAILURES THAN PROMISED:" } else { "LOST" }));
            } else if d.down_at_confirmation {
                bad.push(line("LOST, OVERLAP BEFORE THE CONFIRMATION:"));
            } else {
                bad.push(line("LOST"));
            }
        }
        self.checker.violations.append(&mut bad);
        if !self.checker.violations.is_empty() {
            self.checker.violations.append(&mut told);
        }
    }
}

/// Run one seed, turning a panic in the core (an internal invariant) into a
/// reported violation.
pub fn run_seed(cfg: SimConfig) -> Report {
    let seed = cfg.seed;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Sim::new(cfg).run())) {
        Ok(r) => r,
        Err(e) => {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            Report { seed, violations: vec![format!("PANIC: {}", msg)], stats: Stats::default(), trace_hash: 0, timeline: None }
        }
    }
}

/// Escape a string for a JSON string literal.
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

#[test]
fn a_probe_discarded_after_a_version_change_leaves_the_link() {
    let mut cfg = SimConfig::new(1, Mode::Chaos, parse_topology("3d").unwrap());
    cfg.mixed_versions = true;
    let mut sim = Sim::new(cfg);
    // The sender restarted on the older version before this probe arrived.
    sim.nodes[0].old = true;
    sim.flying.insert((0, 1), 1);
    let msg = Message::RecoveryProbe { term: 1, nonce: nadb_core::READS_LED | 1 };
    let queued = sim.queue.len();
    sim.handle(Event::Deliver { from: 0, to: 1, msg });
    assert_eq!(sim.queue.len(), queued, "the old link's probe must not be answered");
    assert_eq!(sim.flying[&(0, 1)], 0);
}

#[test]
fn a_return_round_passes_a_stalled_connection_even_after_loss_on_both_paths() {
    fn until(sim: &mut Sim, end: Micros) {
        while sim.queue.first_key_value().is_some_and(|((t, _), _)| *t <= end) {
            let ((at, _), ev) = sim.queue.pop_first().unwrap();
            sim.now = at;
            sim.handle(ev);
        }
        sim.now = end;
    }

    for lose_data in [false, true] {
        let mut sim = Sim::new(SimConfig::new(7, Mode::SingleFault, parse_topology("3d").unwrap()));
        sim.queue.retain(|_, ev| matches!(ev, Event::Tick { .. }));
        sim.compact_ppm = 0;
        until(&mut sim, 1_000_000);
        let l = sim.current_leader().unwrap();
        fn current(s: &Sim, l: NodeId) -> &Node { s.nodes[l as usize].node.as_ref().unwrap() }
        let term = current(&sim, l).term();
        let at = current(&sim, l).last_index();
        for id in sim.data_nodes() {
            if id != l {
                sim.late.insert((l, id), 700_000);
            }
        }
        let payload = vec![8; 1 << 20];
        sim.requests.insert(1, payload.clone());
        sim.drop_ppm = if lose_data { 1_000_000 } else { 0 };
        sim.step(l, Input::Write { req: 1, payload, level: Durability::Instant });
        // Lose a whole round including the extra heartbeats.
        sim.drop_ppm = 1_000_000;
        let now = sim.now;
        let outs = sim.nodes[l as usize].node.as_mut().unwrap().round(now);
        assert!(outs.iter().any(|o| matches!(o, Output::ReturnHeartbeat { .. })));
        sim.execute(l, outs);
        sim.drop_ppm = 0;
        until(&mut sim, 1_600_000);
        assert_eq!(sim.current_leader(), Some(l));
        assert_eq!(current(&sim, l).term(), term);
        assert_eq!(current(&sim, l).commit_index(), at);
        assert!(current(&sim, l).confirmed(1_400_000));
        assert!(!sim.confirmed.contains_key(&1));
        for node in &sim.nodes {
            assert_eq!(node.applied.len() as u64, at);
        }
        sim.late.clear();
        until(&mut sim, 2_500_000);
        assert_eq!(sim.current_leader(), Some(l));
        assert_eq!(current(&sim, l).term(), term);
        assert!(sim.confirmed.contains_key(&1));
        assert!(sim.checker.violations.is_empty(), "{:?}", sim.checker.violations);
    }
}
