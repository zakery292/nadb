//! The replication state machine for one node in one group.
//!
//! Rule zero (doc 00): this module never reads a clock, opens a socket, touches
//! a file or draws OS randomness. Time comes in with every `step`, randomness
//! from a seed given at construction, and all I/O leaves as `Output`s.

use std::collections::{BTreeMap, BTreeSet};

use crate::rng::SmallRng;
use crate::types::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Follower,
    Candidate,
    Leader,
}

#[derive(Clone, Debug, Default)]
struct Peer {
    next: Index,
    /// After a refusal: send one Append at a time until the logs line up.
    probing: bool,
    /// Probing and an Append is in flight; wait for its answer or a heartbeat.
    paused: bool,
    match_received: Index,
    match_flushed: Index,
    last_heard: Micros,
    /// When we last offered this peer a snapshot (at most one per heartbeat).
    snap_sent_at: Option<Micros>,
    /// It lost its files: what it confirmed below here it has forgotten, and
    /// an old message that says so counts for nothing.
    floor: Index,
    /// Read lease (docs/16-read-lease.md): until when this voter is bound to
    /// us by an echo of this term (sent + its promise / 2), the newest
    /// `sent` it echoed, and what its answers in this term prove.
    bound_until: Micros,
    echoed: Micros,
    proven: Proven,
    /// The marks (FEATURE_*) of its last successful answer of this term, over
    /// the link there is now; 0: none yet.
    features: u64,
}

/// What a voter's successful answers of this term say of its version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Proven {
    /// None yet (or it was silent): counts for nothing, fail closed.
    #[default]
    Unknown,
    /// It answered without the mark: a version before the read lease.
    Old,
    New,
}

/// What a read may rest on now (`Node::read_proof`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadProof {
    /// Leading under a lease: a read checked before `until` (our clock) is
    /// answered from the state of now.
    Lease { until: Micros },
    /// So many voters are proven older that no lease can exist: reads are
    /// as safe as before the lease, no more (a rolling upgrade).
    AsBefore,
    /// Neither: a read must wait for a round to a majority (`confirmed`).
    Round,
}

/// State of a node that restarted and may have lost entries it had only in
/// memory. While recovering it does not vote and does not start elections
/// (doc 02 §5; this is what makes memory-acked writes safe). A witness votes
/// all the same: only what is on its disk ever counted (`advance_commit`).
#[derive(Clone, Debug)]
struct Recovery {
    nonce: u64,
    probe_due: Micros,
    /// Probe replies for the current nonce: node -> (recovering, last_term, last_index).
    replies: BTreeMap<NodeId, (bool, Term, Index)>,
    /// What the healthy ones said since our start, also in earlier rounds.
    known: BTreeMap<NodeId, (Term, Index)>,
    /// How long a majority that crashed has heard each other, and not all others.
    asked: Micros,
    /// Catch-up target learnt from the Peacekeeper (term, leader_last).
    target: Option<(Term, Index)>,
    /// How far the log of each went at its first answer to a probe since our
    /// start. An Append may have been sent before our crash: it does not
    /// know what we confirmed from memory since.
    answered: BTreeMap<NodeId, Index>,
}

/// A nonce is the node's start (random) above these bits, a count in them.
const NONCE_BITS: u32 = 24;

/// In a nonce of a node that recovers: it reads `led` of a vote request. (No
/// version before this one counts so far, and each sends a nonce back as it
/// is. A decoder of before refuses `led`, so only who said this is sent it.)
pub const READS_LED: u64 = 1 << (NONCE_BITS - 1);

/// Is this probe of a node that crashed and does not vote yet? (Else it only
/// makes itself known.)
pub fn still_recovers(nonce: u64) -> bool {
    nonce & ((1 << NONCE_BITS) - 1) != 0
}

#[derive(Clone, Debug)]
struct Pending {
    req: RequestId,
    index: Index,
    level: Durability,
}

/// Elections a node stood in, and leads it won and gave up or lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Elections {
    pub stood: u64,
    pub won: u64,
    pub ended: u64,
}

pub struct Node {
    /// For whoever watches: decides nothing.
    elections: Elections,
    id: NodeId,
    kind: NodeKind,
    members: Vec<(NodeId, NodeKind)>,
    cfg: Config,
    rng: SmallRng,
    now: Micros,

    term: Term,
    voted_for: Option<NodeId>,
    role: Role,
    leader_hint: Option<NodeId>,

    /// Entries after `snap_index`; everything up to it was compacted (it is
    /// durably committed and lives in the driver's state machine).
    log: Vec<Entry>,
    snap_index: Index,
    snap_term: Term,
    /// Follower's view of the Peacekeeper's durable index (safe to compact).
    durable_known: Index,
    /// A snapshot fetch in progress, for this index.
    fetching: Option<Index>,
    flushed: Index,
    flush_in_flight: Option<(u64, Index)>,
    next_flush_seq: u64,

    commit: Index,
    instant_commit: Index,
    applied: Index,
    /// Highest index known to match the current Peacekeeper's log, and the
    /// term in which that was established.
    verified: (Term, Index),

    recovery: Option<Recovery>,
    /// Who recovered at the same time as this node, and which start of theirs
    /// that was. They go on hearing that we recover too, until we are in step
    /// with a Peacekeeper: the first of two to be done no longer counted for
    /// the second, which waited for ever. (Only they: anyone else may have
    /// confirmed writes with others since.)
    together: BTreeMap<NodeId, u64>,
    /// This start of ours, as the upper bits of its nonces.
    start: u64,
    /// It votes again because a majority had crashed, not because enough of
    /// those that had not told it what they know.
    went_on: bool,
    /// After recovering via probes: never vote for a log older than this.
    vote_bar: (Term, Index),

    election_due: Micros,
    heartbeat_due: Micros,
    leader_since: Micros,
    /// Time of the previous Tick: a long gap means this node was stalled.
    last_tick: Micros,
    /// The previous tick skipped the quorum check (it was stalled).
    quorum_skipped: bool,
    votes: BTreeSet<NodeId>,
    /// The last term it led since it started. In memory only, on purpose: after
    /// a crash its log may lack what it confirmed in that term.
    led: Term,
    /// Nodes that recover and read it, until their link ends.
    read_led: BTreeSet<NodeId>,
    /// Pre-vote round in progress: who said yes.
    prevotes: Option<BTreeSet<NodeId>>,
    /// When we last accepted an Append from a Peacekeeper.
    leader_seen: Option<Micros>,
    /// When this node started: what it promised before is not on disk, so
    /// it promises again for a whole election timeout (docs/16-read-lease.md, b).
    started: Micros,
    /// The promise read from disk at the start (0: none), and the one on
    /// disk now. A voter waits out the larger of its own and the old one.
    promise_before: Micros,
    promise_disk: Micros,
    /// The index of the first entry of our term as Peacekeeper (its no-op):
    /// no lease before it is committed and applied.
    term_start: Index,
    /// The `sent` of the newest Append taken from the Peacekeeper, and its term.
    last_sent: Option<(Term, Micros)>,
    /// A Peacekeeper that released us in its term: its later Appends of
    /// that term make no new promise (a repeat sent before the Release).
    released: Option<(Term, NodeId)>,
    peers: BTreeMap<NodeId, Peer>,
    /// Peacekeeper only: nodes that build their files anew, which start of
    /// theirs, and the entry logged when they asked.
    rebuilding: BTreeMap<NodeId, (u64, Index)>,
    pending: Vec<Pending>,
    transfer: Option<Transfer>,
    /// Repeat missing asks only for an invited successor.
    campaign_retry: Option<Micros>,

    out: Vec<Output>,
}

struct Transfer {
    until: Micros,
    // One nonce per attempt. A heartbeat retries it without invalidating
    // an answer still travelling back on a slower link.
    probe: Option<Micros>,
    retry_at: Micros,
}

impl Node {
    /// First boot of a brand-new group: empty log, nothing to recover.
    pub fn new(
        id: NodeId,
        members: Vec<(NodeId, NodeKind)>,
        cfg: Config,
        now: Micros,
        seed: u64,
    ) -> Self {
        let mut n = Self::build(id, members, cfg, now, seed, HardState::default(), (0, 0), Vec::new());
        n.recovery = None;
        n
    }

    /// Restart after a stop that wrote everything to disk (`may_stop_clean`):
    /// nothing it ever said is lost.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_clean(
        id: NodeId,
        members: Vec<(NodeId, NodeKind)>,
        cfg: Config,
        now: Micros,
        seed: u64,
        hard: HardState,
        snap: (Index, Term),
        log: Vec<Entry>,
    ) -> Self {
        let mut n = Self::build(id, members, cfg, now, seed, hard, snap, log);
        n.recovery = None;
        n
    }

    /// Restart from what survived on disk. The node starts recovering.
    pub fn restore(
        id: NodeId,
        members: Vec<(NodeId, NodeKind)>,
        cfg: Config,
        now: Micros,
        seed: u64,
        hard: HardState,
        snap: (Index, Term),
        log: Vec<Entry>,
    ) -> Self {
        Self::build(id, members, cfg, now, seed, hard, snap, log)
    }

    fn build(
        id: NodeId,
        members: Vec<(NodeId, NodeKind)>,
        cfg: Config,
        now: Micros,
        seed: u64,
        hard: HardState,
        snap: (Index, Term),
        log: Vec<Entry>,
    ) -> Self {
        let kind = members
            .iter()
            .find(|(m, _)| *m == id)
            .map(|(_, k)| *k)
            .expect("node must be a member of its group");
        for (i, e) in log.iter().enumerate() {
            assert_eq!(e.index, snap.0 + i as Index + 1, "restored log must be contiguous after its base");
        }
        let flushed = snap.0 + log.len() as Index;
        let mut n = Node {
            id,
            kind,
            members,
            cfg,
            rng: SmallRng::new(seed),
            now,
            term: hard.term,
            voted_for: hard.voted_for,
            role: Role::Follower,
            leader_hint: None,
            log,
            snap_index: snap.0,
            snap_term: snap.1,
            durable_known: snap.0,
            fetching: None,
            flushed,
            flush_in_flight: None,
            next_flush_seq: 1,
            // The snapshot is durably committed and already in the state machine.
            commit: snap.0,
            instant_commit: snap.0,
            applied: snap.0,
            verified: (0, 0),
            recovery: Some(Recovery {
                nonce: 0,
                probe_due: now,
                replies: BTreeMap::new(),
                known: BTreeMap::new(),
                asked: 0,
                target: None,
                answered: BTreeMap::new(),
            }),
            together: BTreeMap::new(),
            went_on: false,
            start: 0,
            vote_bar: (0, 0),
            election_due: 0,
            heartbeat_due: 0,
            leader_since: 0,
            last_tick: 0,
            quorum_skipped: false,
            votes: BTreeSet::new(),
            elections: Elections::default(),
            led: 0,
            read_led: BTreeSet::new(),
            prevotes: None,
            leader_seen: None,
            started: now,
            promise_before: 0,
            promise_disk: 0,
            term_start: Index::MAX,
            last_sent: None,
            released: None,
            peers: BTreeMap::new(),
            rebuilding: BTreeMap::new(),
            pending: Vec::new(),
            transfer: None,
            campaign_retry: None,
            out: Vec::new(),
        };
        n.reset_election_timer();
        n.start = n.rng.next_u64() << NONCE_BITS;
        n.recovery.as_mut().expect("just made").nonce = n.start | READS_LED;
        n
    }

    // ---------------------------------------------------------------- queries

    pub fn id(&self) -> NodeId {
        self.id
    }
    pub fn kind(&self) -> NodeKind {
        self.kind
    }
    pub fn term(&self) -> Term {
        self.term
    }
    pub fn role(&self) -> Role {
        self.role
    }
    pub fn is_leader(&self) -> bool {
        self.role == Role::Leader
    }
    pub fn is_recovering(&self) -> bool {
        self.recovery.is_some()
    }
    /// The last term it led since it started (0: none).
    pub fn led(&self) -> Term {
        self.led
    }
    /// It crashed with a majority of the group, or a person gave the silent
    /// ones up (`Input::GoOn`), and it goes on with the logs on the disks: what was confirmed from memory only may be gone.
    pub fn went_on(&self) -> bool {
        self.went_on
    }
    /// Whether a stop that writes everything to disk loses nothing. (Not
    /// while catching up: the bar for its votes is in memory only.)
    pub fn may_stop_clean(&self) -> bool {
        self.recovery.is_none() && self.fetching.is_none() && !self.below_vote_bar()
    }
    /// Our log is below what peers reported when we recovered: we cannot
    /// stand for election until a Peacekeeper catches us up. (If the only
    /// copy of those entries is lost by a second failure in that window, the
    /// group waits rather than risk electing a log without committed writes.)
    pub fn below_vote_bar(&self) -> bool {
        (self.last_term(), self.last_index()) < self.vote_bar
    }
    pub fn leader_hint(&self) -> Option<NodeId> {
        self.leader_hint
    }
    pub fn commit_index(&self) -> Index {
        self.commit
    }
    pub fn applied_index(&self) -> Index {
        self.applied
    }
    pub fn last_index(&self) -> Index {
        self.snap_index + self.log.len() as Index
    }
    /// Term of the entry at `index`, if it is in the log or is the log base.
    pub fn term_of(&self, index: Index) -> Option<Term> {
        self.term_at(index)
    }
    /// The log's base: entries up to here were compacted.
    pub fn snapshot_index(&self) -> Index {
        self.snap_index
    }
    /// Highest index this node knows to be durably committed (never rolled back).
    pub fn durable_index(&self) -> Index {
        if self.role == Role::Leader {
            self.instant_commit
        } else {
            self.durable_known
        }
    }
    pub fn flushed_index(&self) -> Index {
        self.flushed
    }
    /// Peacekeeper only: (peer, received, flushed) as last reported.
    pub fn peer_progress(&self) -> Vec<(NodeId, Index, Index)> {
        self.peers.iter().map(|(id, p)| (*id, p.match_received, p.match_flushed)).collect()
    }
    /// Peacekeeper only: the other data nodes, what each has on disk, and when
    /// it last confirmed anything in this term (0: it came without files).
    pub fn data_copies(&self) -> Vec<(NodeId, Index, Micros)> {
        self.peers.iter().filter(|(id, _)| self.kind_of(**id) == NodeKind::Data).map(|(id, p)| (*id, p.match_flushed, p.last_heard)).collect()
    }
    pub fn members(&self) -> &[(NodeId, NodeKind)] {
        &self.members
    }
    pub fn entry(&self, index: Index) -> Option<&Entry> {
        if index <= self.snap_index {
            None
        } else {
            self.log.get((index - self.snap_index) as usize - 1)
        }
    }

    // ------------------------------------------------------------------- step

    pub fn step(&mut self, now: Micros, input: Input) -> Vec<Output> {
        debug_assert!(now >= self.now, "time must not go backwards");
        self.now = now;
        if self.transfer.as_ref().is_some_and(|t| now >= t.until) {
            self.transfer = None;
        }
        match input {
            Input::HandOver { until } => {
                if self.transfer.is_none() && now < until && self.can_hand_over() {
                    self.transfer = Some(Transfer { until, probe: None, retry_at: 0 });
                    self.heartbeat_round();
                }
            }
            Input::Tick => self.on_tick(),
            Input::Receive { from, msg } => self.on_message(from, msg),
            Input::LinkReset { peer } => {
                self.read_led.remove(&peer);
                // (A promise it echoed stays given: only the proof of its
                // version goes with the link.)
                if let Some(p) = self.peers.get_mut(&peer) {
                    p.proven = Proven::Unknown;
                    p.features = 0;
                }
            }
            Input::Write { req, payload, level } => self.on_write(req, payload, level),
            Input::FlushDone { seq } => self.on_flush_done(seq),
            Input::Compact { upto } => self.compact(upto),
            Input::SnapshotInstalled { index, term } => {
                // The driver may install a newer state than was offered.
                self.fetching = None;
                self.install_snapshot(index, term);
            }
            Input::SnapshotFailed { .. } => {
                // The driver runs one fetch at a time, so after any failure
                // none is in flight, even if a newer offer arrived meanwhile
                // (the driver ignores offers while it fetches): accept the
                // next offer, whatever its index.
                self.fetching = None;
            }
            Input::Rebuild { node, start } => self.on_rebuild(node, start),
            Input::GoOn { best } => {
                if let Some(rec) = self.recovery.as_mut().filter(|_| self.kind == NodeKind::Data) {
                    rec.known.insert(self.id, best);
                    self.went_on = true;
                    self.recovered();
                    self.together.clear();
                }
            }
        }
        if self.transfer.is_some() {
            self.check_successors();
        }
        self.check_invariants();
        std::mem::take(&mut self.out)
    }

    fn check_invariants(&self) {
        assert!(self.applied <= self.commit, "applied past commit");
        assert!(self.commit <= self.last_index(), "commit past log end");
        assert!(self.flushed <= self.last_index(), "flushed past log end");
        if self.role == Role::Leader {
            assert_eq!(self.kind, NodeKind::Data, "a witness became Peacekeeper");
            assert!(self.instant_commit <= self.commit, "instant commit past commit");
        }
    }

    // ----------------------------------------------------------------- helpers

    fn majority(&self) -> usize {
        self.members.len() / 2 + 1
    }

    fn n_data(&self) -> usize {
        self.members.iter().filter(|(_, k)| *k == NodeKind::Data).count()
    }

    fn others(&self) -> Vec<NodeId> {
        self.members.iter().map(|(m, _)| *m).filter(|m| *m != self.id).collect()
    }

    fn kind_of(&self, id: NodeId) -> NodeKind {
        self.members.iter().find(|(m, _)| *m == id).map(|(_, k)| *k).unwrap_or(NodeKind::Data)
    }

    pub fn last_term(&self) -> Term {
        self.log.last().map(|e| e.term).unwrap_or(self.snap_term)
    }

    /// Term of the entry at `index`; `None` if beyond the log or compacted
    /// (except the base itself, whose term is kept).
    fn term_at(&self, index: Index) -> Option<Term> {
        if index == 0 {
            Some(0)
        } else if index == self.snap_index {
            Some(self.snap_term)
        } else {
            self.entry(index).map(|e| e.term)
        }
    }

    fn send(&mut self, to: NodeId, msg: Message) {
        self.out.push(Output::Send { to, msg });
    }

    fn save_hard_state(&mut self) {
        self.out.push(Output::SaveHardState(HardState { term: self.term, voted_for: self.voted_for }));
    }

    fn reset_election_timer(&mut self) {
        let et = self.cfg.election_timeout;
        self.election_due = self.now + et + self.rng.below(et);
    }

    fn maybe_flush(&mut self) {
        if self.flush_in_flight.is_none() && self.flushed < self.last_index() {
            let seq = self.next_flush_seq;
            self.next_flush_seq += 1;
            self.flush_in_flight = Some((seq, self.last_index()));
            self.out.push(Output::Flush { seq });
        }
    }

    /// Remove entries from `from` onwards (a conflicting tail).
    fn truncate_from(&mut self, from: Index) {
        debug_assert!(from >= 1);
        if from > self.last_index() {
            return;
        }
        assert_ne!(self.role, Role::Leader, "a Peacekeeper never truncates its own log");
        assert!(from > self.snap_index, "truncating compacted (durably committed) entries from {} (base {})", from, self.snap_index);
        self.log.truncate((from - self.snap_index) as usize - 1);
        self.out.push(Output::TruncateLog { from });
        let keep = from - 1;
        self.flushed = self.flushed.min(keep);
        if let Some((_, idx)) = &mut self.flush_in_flight {
            *idx = (*idx).min(keep);
        }
        if self.commit > keep {
            self.commit = keep;
        }
        if self.applied > keep {
            self.applied = keep;
            self.out.push(Output::Rollback { to: keep });
        }
        if self.verified.1 > keep {
            self.verified.1 = keep;
        }
    }

    fn up_to_date(&self, last_term: Term, last_index: Index) -> bool {
        let mine = (self.last_term(), self.last_index()).max(self.vote_bar);
        (last_term, last_index) >= mine
    }

    fn become_follower(&mut self, term: Term, leader: Option<NodeId>) {
        if term > self.term {
            self.term = term;
            self.voted_for = None;
            self.save_hard_state();
        }
        if self.role == Role::Leader {
            for p in std::mem::take(&mut self.pending) {
                self.out.push(Output::Reject { req: p.req, reason: RejectReason::Indeterminate });
            }
            self.peers.clear();
            self.rebuilding.clear();
            self.elections.ended += 1;
        }
        self.transfer = None;
        self.campaign_retry = None;
        self.role = Role::Follower;
        self.leader_hint = leader;
        self.votes.clear();
        self.prevotes = None;
        self.reset_election_timer();
    }

    fn apply_committed(&mut self) {
        while self.applied < self.commit {
            self.applied += 1;
            if self.kind == NodeKind::Data {
                let e = self.entry(self.applied).expect("committed entry is in the log").clone();
                self.out.push(Output::Apply { entry: e });
            }
        }
    }

    // ------------------------------------------------------------------ timers

    fn on_tick(&mut self) {
        // After a stall, what we "heard" is stale (replies are still queued,
        // unread), so a quorum check now would depose a healthy Peacekeeper.
        // Skip it for this one tick; it is a liveness rule, terms keep safety.
        // Once only: under sustained long turns every tick is "stalled", and a
        // Peacekeeper that no longer hears a majority must still step down
        // (review of f1afac6). Replies queued during a stall are read before
        // the next tick by the server, so the second check sees them.
        let stalled = self.last_tick > 0 && self.now > self.last_tick + self.cfg.election_timeout / 2 && !self.quorum_skipped;
        self.quorum_skipped = stalled;
        self.last_tick = self.now;
        // Once the promise from before the start has run out, every node
        // keeps its own present one on disk, also one that takes no Append
        // (a Peacekeeper, a node not yet heard from): its next start then
        // waits that, not the longest of all (the leader's note on P473).
        if self.now >= self.started + self.promise_before {
            self.keep_promise();
        }
        match self.role {
            Role::Leader => {
                if self.now >= self.heartbeat_due {
                    self.heartbeat_due = self.now + self.cfg.heartbeat;
                    // A heartbeat continues from `next`; it does not resend what is in
                    // flight. A lost Append shows up as a refusal of a later one, and
                    // the probe path then resends from where the logs agree.
                    self.heartbeat_round();
                }
                if !stalled {
                    self.check_quorum();
                }
            }
            Role::Follower | Role::Candidate => {
                if let Some(rec) = &self.recovery {
                    if self.now >= rec.probe_due {
                        self.send_probes();
                    }
                } else if self.kind == NodeKind::Data && self.now >= self.election_due {
                    self.start_pre_vote();
                } else if self.campaign_retry.is_some_and(|due| self.now >= due) {
                    self.retry_campaign();
                }
            }
        }
    }

    // Follower connections can have been idle since the last election.
    // Repeat only missing messages in this campaign. No new term, new
    // vote or timer reset. A normal election timeout ends the retries.
    fn retry_campaign(&mut self) {
        self.campaign_retry = Some(self.now + self.cfg.heartbeat);
        if let Some(yes) = &self.prevotes {
            for p in self.others().into_iter().filter(|p| !yes.contains(p)).collect::<Vec<_>>() {
                self.ask_pre_vote(p);
            }
        } else if self.role == Role::Candidate {
            for p in self.others() {
                if !self.votes.contains(&p) {
                    self.ask_vote(p);
                }
            }
        } else {
            self.campaign_retry = None;
        }
    }

    /// A Peacekeeper that cannot hear a majority for an election timeout steps
    /// down, so clients stop waiting on it.
    fn check_quorum(&mut self) {
        if self.now < self.leader_since + self.cfg.election_timeout {
            return;
        }
        let horizon = self.now.saturating_sub(self.cfg.election_timeout);
        let heard = 1 + self.peers.values().filter(|p| p.last_heard >= horizon).count();
        if heard < self.majority() {
            let t = self.term;
            self.become_follower(t, None);
        }
    }

    fn send_probes(&mut self) {
        // A group of one has nobody to ask: what is on its disk is all there
        // is (it waited for ever after a restart).
        if self.majority() == 1 {
            self.recovery = None;
            self.reset_election_timer();
            return;
        }
        // A majority restarted (cold start after a site-wide outage), so we
        // carry on from the logs on disk. But another one that is up may know
        // more: it is asked for a while, and what it said is the bar for our
        // votes. (Counted in rounds in which the majority did hear each other:
        // while the network is down, no time passes.)
        let (maj, others, et) = (self.majority(), self.others(), self.cfg.election_timeout);
        let rec = self.recovery.as_mut().expect("recovering");
        let too = rec.replies.iter().filter(|(p, (r, _, _))| *r && self.together.contains_key(p)).count();
        if 1 + too >= maj {
            if rec.asked >= self.cfg.ask_silent || others.iter().all(|p| rec.replies.contains_key(p) || rec.known.contains_key(p)) {
                self.went_on = true;
                self.recovered();
                return;
            }
            rec.asked += et;
        }
        rec.nonce += 1;
        rec.replies.clear();
        rec.probe_due = self.now + self.cfg.election_timeout;
        let nonce = rec.nonce;
        let term = self.term;
        for p in self.others() {
            self.send(p, Message::RecoveryProbe { term, nonce });
        }
    }

    /// Our own vote is one too: while promised we do not stand, whatever
    /// answers to an earlier pre-vote come in. We ask again after it.
    fn may_stand(&mut self) -> bool {
        if self.promised() && self.majority() > 1 {
            self.prevotes = None;
            let et = self.cfg.election_timeout;
            self.election_due = self.election_due.max(self.promised_until() + self.rng.below(et));
            return false;
        }
        true
    }

    fn start_pre_vote(&mut self) {
        self.campaign_retry = None;
        if !self.may_stand() {
            return;
        }
        if (self.last_term(), self.last_index()) < self.vote_bar {
            self.reset_election_timer();
            return;
        }
        if self.role == Role::Candidate && self.led != 0 && self.led + 1 == self.term {
            // Only in this term does a node that recovers vote for us: if our
            // request got lost, or its answer, it is asked again.
            for p in self.read_led.difference(&self.votes).copied().collect::<Vec<_>>() {
                self.ask_vote(p);
            }
        }
        let mut yes = BTreeSet::new();
        yes.insert(self.id);
        self.prevotes = Some(yes);
        self.reset_election_timer();
        for p in self.others() {
            self.ask_pre_vote(p);
        }
        if 1 >= self.majority() {
            self.prevotes = None;
            self.start_election();
        }
    }

    fn ask_pre_vote(&mut self, p: NodeId) {
        self.send(p, Message::PreVote { term: self.term + 1, last_index: self.last_index(),
            last_term: self.last_term(), led: self.led_for(p) });
    }

    /// Would we vote for this candidate if it started an election now?
    fn pre_vote_ok(&self, term: Term, last_index: Index, last_term: Term, led: Term) -> bool {
        term > self.term && !self.promised() && self.vote_rules_ok(term, last_index, last_term, led)
    }

    fn led_for(&self, to: NodeId) -> Term {
        if self.read_led.contains(&to) { self.led } else { 0 }
    }

    fn ask_vote(&mut self, to: NodeId) {
        let msg = Message::RequestVote { term: self.term, last_index: self.last_index(), last_term: self.last_term(), led: self.led_for(to) };
        self.send(to, msg);
    }

    /// How long after a start this node still gives no vote: the promise
    /// from before it, or its own election timeout, runs (0: it votes).
    /// What an upgrade waits for before it restarts the next node.
    pub fn start_wait_left(&self) -> Micros {
        (self.started + self.cfg.election_timeout.max(self.promise_before)).saturating_sub(self.now)
    }

    /// Bound by a promise to a Peacekeeper (docs/16-read-lease.md): we lead,
    /// or took an Append within an election timeout, or started within one.
    /// Meanwhile no vote, real or pre-vote, for anyone else or ourselves, and
    /// no term from a vote request: it may be answering reads on that promise.
    fn promised(&self) -> bool {
        self.role == Role::Leader || self.now < self.promised_until()
    }

    fn promised_until(&self) -> Micros {
        let et = self.cfg.election_timeout;
        (self.started + et.max(self.promise_before)).max(self.leader_seen.map_or(0, |t| t + et))
    }

    /// The `sent` to echo: of the newest Append of this term, if it had one.
    fn echo_for(&self) -> Option<Micros> {
        self.last_sent.filter(|(t, _)| *t == self.term).map(|(_, s)| s)
    }

    /// Since it started.
    pub fn elections(&self) -> Elections {
        self.elections
    }

    /// When it last began to lead, by the clock it is given.
    pub fn leader_since(&self) -> Micros {
        self.leader_since
    }

    /// Others needed beside us for a majority of voters.
    fn others_needed(&self) -> usize {
        self.majority().saturating_sub(1)
    }

    /// What a read may rest on at `now` (docs/16-read-lease.md). Only a
    /// Peacekeeper whose own no-op is committed and applied has a lease.
    pub fn read_proof(&self, now: Micros) -> ReadProof {
        if self.role != Role::Leader {
            return ReadProof::Round;
        }
        let k = self.others_needed();
        if self.own_entry_done() {
            let mut until: Vec<Micros> = self.peers.values().map(|p| p.bound_until).collect();
            until.sort_unstable_by(|a, b| b.cmp(a));
            let lease = if k == 0 { Micros::MAX } else { until.get(k - 1).copied().unwrap_or(0) };
            if now < lease {
                return ReadProof::Lease { until: lease };
            }
        }
        // Proven older ones (never silent ones) make a lease impossible.
        let old = self.peers.values().filter(|p| p.proven == Proven::Old).count();
        if self.peers.len() - old < k {
            return ReadProof::AsBefore;
        }
        ReadProof::Round
    }

    /// Voters proven to run a version before the read lease: they confirm
    /// no read round (they never echo).
    pub fn old_voters(&self) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = self.peers.iter().filter(|(_, p)| p.proven == Proven::Old).map(|(id, _)| *id).collect();
        v.sort_unstable();
        v
    }

    /// Witnesses serve the console too. Require a fresh mark on every link.
    pub fn all_web_logins(&self) -> bool {
        self.is_leader() && self.peers.len() + 1 == self.members.len() && self.peers.values().all(|p| p.features & FEATURE_WEB_LOGIN != 0)
    }

    /// The other data nodes that have not shown `feature` to this leader, over
    /// the link there is now: one that is down is among them. (A witness never
    /// leads: it is not asked.)
    pub fn lacking(&self, feature: u64) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = self.peers.iter().filter(|(id, p)| self.kind_of(**id) == NodeKind::Data && p.features & feature == 0).map(|(id, _)| *id).collect();
        v.sort_unstable();
        v
    }

    /// Has a majority echoed an Append sent at `since` or later, in this
    /// term? (A read-index round: start one with `round`.)
    pub fn confirmed(&self, since: Micros) -> bool {
        self.role == Role::Leader && self.own_entry_done() && self.peers.values().filter(|p| p.echoed >= since).count() >= self.others_needed()
    }

    /// Our term's first entry (its no-op) is committed and, on a data node,
    /// applied: everything committed before us is in what we read.
    fn own_entry_done(&self) -> bool {
        self.commit >= self.term_start && (self.kind != NodeKind::Data || self.applied >= self.term_start)
    }

    /// Heartbeats to every peer now, for reads that wait (`confirmed`).
    pub fn round(&mut self, now: Micros) -> Vec<Output> {
        self.now = self.now.max(now);
        if self.role == Role::Leader {
            self.heartbeat_round();
        }
        std::mem::take(&mut self.out)
    }

    fn heartbeat_round(&mut self) {
        for p in self.others() {
            if let Some(peer) = self.peers.get_mut(&p) {
                peer.paused = false;
            }
            self.send_append_inner(p, true);
        }
    }

    /// Require a mark in this term on every current link, witnesses included.
    /// Otherwise an orderly stop uses Release as before.
    pub fn can_hand_over(&self) -> bool {
        self.is_leader() && self.n_data() > 1 && self.peers.len() + 1 == self.members.len()
            && self.peers.values().all(|p| p.features & FEATURE_HAND_OVER != 0)
    }

    /// Why no data node could take over in a moment, as far as is known
    /// before any write is held for a hand-over.
    pub fn no_successor(&self, now: Micros) -> Option<&'static str> {
        let mut heard = self.peers.iter().filter(|(id, p)| {
            self.kind_of(**id) == NodeKind::Data && now.saturating_sub(p.last_heard) <= self.cfg.heartbeat * 4
        }).peekable();
        if heard.peek().is_none() {
            return Some("no other data node has answered within the last heartbeats");
        }
        // (One that needs entries which are no longer in the log copies the state.)
        heard.all(|(_, p)| p.next <= self.snap_index).then_some("the other data node is still copying the state")
    }

    pub fn handing_over(&self) -> bool {
        self.transfer.is_some()
    }

    fn drained(&self) -> bool {
        self.pending.is_empty() && self.flushed == self.last_index() && self.instant_commit == self.last_index()
    }

    fn check_successors(&mut self) {
        if !self.can_hand_over() {
            self.transfer = None;
            return;
        }
        if !self.drained() {
            return;
        }
        let transfer = self.transfer.as_mut().unwrap();
        if self.now < transfer.retry_at {
            return;
        }
        let sent = transfer.probe.unwrap_or(self.now);
        let (term, last) = (self.term, self.last_index());
        // Only nodes tied at the very end of the log can be chosen. Probe
        // them together so a frozen node cannot keep a live one waiting.
        for (&to, peer) in &self.peers {
            if self.kind_of(to) == NodeKind::Data && peer.match_flushed == last && !peer.probing {
                let t = self.transfer.as_mut().unwrap();
                t.probe = Some(sent);
                t.retry_at = self.now + self.cfg.heartbeat;
                self.out.push(Output::Send { to, msg: Message::CanLead { term, last, sent } });
            }
        }
    }

    fn ready_to_lead(&self, from: NodeId, last: Index) -> bool {
        self.kind == NodeKind::Data && self.role == Role::Follower && self.leader_hint == Some(from)
            && self.released != Some((self.term, from)) && self.recovery.is_none() && self.fetching.is_none()
            && self.start_wait_left() == 0 && !self.below_vote_bar()
            && self.verified == (self.term, last) && self.flushed == last && self.last_index() == last
    }

    fn hand_over_to(&mut self, target: NodeId, last: Index, sent: Micros) {
        if !self.transfer.as_ref().is_some_and(|t| t.probe == Some(sent))
            || !self.can_hand_over() || !self.drained() || self.last_index() != last
            || self.kind_of(target) != NodeKind::Data
            || !self.peers.get(&target).is_some_and(|p| p.match_flushed == last && !p.probing)
        {
            return;
        }
        // From here there is no resuming this term, even on packet loss.
        // The driver revokes published read proofs before dispatching outputs.
        let term = self.term;
        self.become_follower(term, None);
        for to in self.others() {
            self.send(to, Message::HandOver { term, last, target });
        }
    }

    /// A stop has no time for a probe. Use a recent echo only to give
    /// one data node a head start on a short link. The receiver must
    /// check readiness itself. Everybody else gets the ordinary Release,
    /// with the same short election timer even if the target is frozen.
    fn stop_target(&self) -> Option<NodeId> {
        if !self.can_hand_over() || !self.drained() {
            return None;
        }
        // When only one other data node exists it cannot split the
        // vote with a rival. Start it at once even on a longer link.
        let sole = self.n_data() == 2;
        self.peers.iter().filter(|(id, p)| {
            self.kind_of(**id) == NodeKind::Data && !p.probing && p.match_flushed == self.last_index()
                && p.echoed != 0 && self.now.saturating_sub(p.last_heard) <= self.cfg.heartbeat * 2
                && (sole || p.last_heard.saturating_sub(p.echoed) <= self.cfg.heartbeat / 2)
        }).max_by_key(|(_, p)| p.echoed).map(|(&id, _)| id)
    }

    /// The caller revokes all published proofs before sending these frames.
    pub fn resign(&mut self, now: Micros) -> Vec<Output> {
        self.now = self.now.max(now);
        if self.role == Role::Leader {
            let (term, last, target) = (self.term, self.last_index(), self.stop_target());
            self.become_follower(term, None);
            for p in self.others() {
                let msg = if Some(p) == target {
                    Message::HandOver { term, last, target: p }
                } else {
                    Message::Release { term }
                };
                self.send(p, msg);
            }
        }
        std::mem::take(&mut self.out)
    }

    /// At the start: `before`, the longest promise that may have been made
    /// before it (waited out from the start), and `on_disk`, what the
    /// promise file holds (0: none). Called once, right after the node is made.
    pub fn promised_before(&mut self, before: Micros, on_disk: Micros) {
        (self.promise_before, self.promise_disk) = (before, on_disk);
    }

    /// Before a promise is made (an Append or Snapshot taken): the disk holds
    /// at least every promise that may still run, so that a start after a
    /// crash waits them out. While the one from before the start may run,
    /// that is it or ours, whichever is longer; then ours. (Counted from the
    /// start: a time on disk would be of another boot's clock.)
    fn keep_promise(&mut self) {
        let et = self.cfg.election_timeout;
        let need = if self.now < self.started + self.promise_before { et.max(self.promise_before) } else { et };
        if need != self.promise_disk {
            self.promise_disk = need;
            self.out.push(Output::SavePromise(need));
        }
    }

    /// The rules a candidate must pass for our vote, real or pre-vote. Kept in
    /// one place so the two can never drift apart (and so a planted bug here
    /// is not masked by a second copy).
    ///
    /// A data node that recovers votes for one candidate only: the one that led
    /// the term just before and runs since (docs/02 §5, "The vote of a node
    /// that recovers"). Nothing confirmed can be missing there.
    fn vote_rules_ok(&self, term: Term, last_index: Index, last_term: Term, led: Term) -> bool {
        (self.recovery.is_none() || self.kind == NodeKind::Witness || led != 0 && led + 1 == term)
            && self.up_to_date(last_term, last_index)
    }

    fn start_election(&mut self) {
        // (Asked here, where the vote is given: nothing gets around it.)
        if !self.may_stand() {
            return;
        }
        if (self.last_term(), self.last_index()) < self.vote_bar {
            // Our log is behind what a majority reported; we cannot win and
            // must not try. Wait for a Peacekeeper to catch us up.
            self.reset_election_timer();
            return;
        }
        self.elections.stood += 1;
        self.term += 1;
        self.voted_for = Some(self.id);
        self.save_hard_state();
        if self.campaign_retry.is_some() {
            self.campaign_retry = Some(self.now + self.cfg.heartbeat / 4);
        }
        self.role = Role::Candidate;
        self.leader_hint = None;
        self.votes.clear();
        self.votes.insert(self.id);
        self.reset_election_timer();
        for p in self.others() {
            self.ask_vote(p);
        }
        if self.votes.len() >= self.majority() {
            self.become_leader();
        }
    }

    fn become_leader(&mut self) {
        debug_assert_eq!(self.kind, NodeKind::Data);
        self.elections.won += 1;
        self.campaign_retry = None;
        self.role = Role::Leader;
        self.led = self.term;
        self.leader_hint = Some(self.id);
        self.together.clear();
        self.leader_since = self.now;
        self.heartbeat_due = self.now + self.cfg.heartbeat;
        // (What it was told as a follower counts too: it sends no copy of its
        // state past that. Without it none at all, and with everyone else
        // down but a node that needs one, nothing was ever confirmed again.)
        self.instant_commit = self.instant_commit.max(self.durable_known).min(self.commit);
        let next = self.last_index() + 1;
        self.peers = self
            .others()
            .into_iter()
            .map(|p| (p, Peer { next, probing: true, paused: false, match_received: 0, match_flushed: 0, last_heard: self.now, snap_sent_at: None, bound_until: 0, echoed: 0, proven: Proven::Unknown, features: 0, floor: 0 }))
            .collect();
        // A no-op in our term lets earlier entries commit (Raft §5.4.2).
        self.term_start = self.local_append(Vec::new());
        for p in self.others() {
            self.send_append(p);
        }
        self.advance_commit();
    }

    /// A node without files asks for our state. Nothing it confirmed counts
    /// any more, and an entry is logged now. Once that one is durable, by a
    /// majority without the node, all it may have confirmed is below it and
    /// durable as well (or never was, and never will be): a state from there on
    /// is one the node can vote with again.
    fn on_rebuild(&mut self, id: NodeId, start: u64) {
        if self.role != Role::Leader || self.rebuilding.get(&id).is_some_and(|r| r.0 == start) {
            return;
        }
        let next = self.last_index() + 1;
        let Some(p) = self.peers.get_mut(&id) else { return };
        *p = Peer { next, probing: true, paused: false, match_received: 0, match_flushed: 0, last_heard: 0, snap_sent_at: None, floor: next, bound_until: 0, echoed: 0, proven: Proven::Unknown, features: 0 };
        self.rebuilding.insert(id, (start, next));
        self.local_append(Vec::new());
        for p in self.others() {
            self.send_append(p);
        }
        self.advance_commit();
    }

    /// How many of the other members a node without files must have heard
    /// since it started, before it takes a state and votes again. With three,
    /// the Peacekeeper's word is enough: the third member confirmed the entry
    /// logged for the node, so it was in no later term. With more, one that
    /// did not may have the node's forgotten vote in a later term.
    pub fn rebuild_hears(members: usize) -> usize {
        if members <= 3 { 1 } else { members - 1 }
    }

    /// For a node that asked with `Input::Rebuild`: is the entry logged then
    /// durable, and which is it? A state from there on will do then. None:
    /// this node is no Peacekeeper, or was not asked yet.
    pub fn rebuild_ready(&self, id: NodeId, start: u64) -> Option<(bool, Index)> {
        self.rebuilding.get(&id).filter(|r| r.0 == start).map(|r| (self.instant_commit >= r.1, r.1))
    }

    // ------------------------------------------------------------------ writes

    fn local_append(&mut self, payload: Vec<u8>) -> Index {
        self.append_entry(Entry::new(self.term, self.last_index() + 1, payload))
    }

    fn append_entry(&mut self, e: Entry) -> Index {
        // A rebuild or outstanding draft changed the end of the log.
        self.transfer = None;
        let idx = e.index;
        self.log.push(e.clone());
        self.out.push(Output::AppendLog { entries: vec![e] });
        self.maybe_flush();
        idx
    }

    fn on_write(&mut self, req: RequestId, payload: Vec<u8>, level: Durability) {
        if self.role != Role::Leader || self.handing_over() {
            let hint = self.leader_hint.filter(|h| *h != self.id);
            self.out.push(Output::Reject { req, reason: RejectReason::NotLeader { hint } });
            return;
        }
        self.propose(req, Entry::new(self.term, self.last_index() + 1, payload), level);
    }

    /// As Input::Write, with a checksum calculated over several turns.
    /// Only the leader that started the draft may submit it. Send a normal
    /// round before the large frame occupies the peer links.
    pub fn write_draft(&mut self, now: Micros, req: RequestId, draft: Draft, level: Durability) -> Vec<Output> {
        assert!(self.is_leader());
        let e = draft.finish(self.term, self.last_index() + 1);
        self.now = self.now.max(now);
        self.propose(req, e, level);
        self.check_invariants();
        std::mem::take(&mut self.out)
    }

    fn propose(&mut self, req: RequestId, e: Entry, level: Durability) {
        // Give a caught-up peer a fresh election interval before it has
        // to read and verify a large frame. Use the ordinary round so that
        // a lagging peer still obeys probing and inflight limits.
        if Self::payload_len(&e) >= LARGE_PAYLOAD {
            self.heartbeat_round();
        }
        let index = self.append_entry(e);
        if level == Durability::Fast {
            self.out.push(Output::Ack { req, index, level, degraded: false });
        } else {
            self.pending.push(Pending { req, index, level });
        }
        for p in self.others() {
            self.send_append(p);
        }
        self.advance_commit();
    }

    /// Send what the peer is missing from `next`. Witnesses only get entries
    /// the Peacekeeper has on disk: every entry a witness knows about then
    /// exists durably on some data node, so a witness can never block an
    /// election over an entry that is gone everywhere.
    fn send_append(&mut self, to: NodeId) {
        self.send_append_inner(to, false)
    }

    /// `heartbeat`: send even when there is nothing new (keeps leadership and
    /// carries the commit index). Otherwise an Append that would carry no
    /// entries is not sent: its reply would ask for another, endlessly.
    fn send_append_inner(&mut self, to: NodeId, heartbeat: bool) {
        let witness = self.kind_of(to) == NodeKind::Witness;
        let limit = self.send_limit(to);
        let Some(peer) = self.peers.get(&to) else { return };
        if peer.paused {
            return;
        }
        let start = peer.next.max(1);
        if start <= self.snap_index {
            // What it needs was compacted: offer our state instead.
            let due = peer.snap_sent_at.map_or(true, |t| self.now >= t + self.cfg.heartbeat);
            if heartbeat || due {
                let msg = Message::Snapshot { term: self.term, index: self.snap_index, last_term: self.snap_term };
                self.send(to, msg);
                if let Some(p) = self.peers.get_mut(&to) {
                    p.snap_sent_at = Some(self.now);
                }
            }
            return;
        }
        let prev_index = start - 1;
        let Some(prev_term) = self.term_at(prev_index) else { return };
        let mut end = limit.min(prev_index + self.cfg.max_batch as Index);
        // Flow control: nothing new while too much is unacknowledged.
        let unacked: usize = if witness || peer.probing {
            0
        } else {
            (peer.match_received.max(self.snap_index) + 1..start).filter_map(|i| self.entry(i)).map(Self::payload_len).sum()
        };
        // A following, ordinary heartbeat may wait for the entire frame.
        // A heartbeat overtaking it must use the prefix this peer actually
        // reported. Do not move next, probe, or count the send as an answer.
        if heartbeat && unacked >= LARGE_PAYLOAD && peer.features & FEATURE_RETURN_HEARTBEAT != 0
            && peer.match_received >= self.snap_index && peer.match_received >= peer.floor
        {
            let matched = peer.match_received;
            if let Some(prev_term) = self.term_at(matched) {
                self.out.push(Output::ReturnHeartbeat { to, msg: Message::Append {
                    term: self.term, prev_index: matched, prev_term, entries: Vec::new(),
                    commit: self.commit.min(matched), durable: self.instant_commit.min(matched),
                    leader_last: self.last_index(), sent: Some(self.now),
                }});
            }
        }
        if unacked >= self.cfg.max_inflight_bytes {
            if !heartbeat {
                return;
            }
            end = prev_index;
        }
        let mut entries: Vec<Entry> = Vec::new();
        let mut bytes = 0usize;
        let mut i = start;
        while i <= end {
            let e = self.entry(i).expect("entry to send is in the log");
            if !entries.is_empty() && bytes + Self::payload_len(e) > self.cfg.max_batch_bytes {
                break;
            }
            bytes += Self::payload_len(e);
            entries.push(if witness { e.metadata() } else { e.clone() });
            i += 1;
        }
        let sent_to = prev_index + entries.len() as Index;
        let msg = Message::Append {
            term: self.term,
            prev_index,
            prev_term,
            entries,
            commit: self.commit,
            leader_last: self.last_index(),
            durable: self.instant_commit,
            sent: Some(self.now),
        };
        self.send(to, msg);
        if let Some(peer) = self.peers.get_mut(&to) {
            if peer.probing {
                peer.paused = true;
            } else {
                peer.next = sent_to + 1;
            }
        }
    }

    fn payload_len(e: &Entry) -> usize {
        e.payload.as_ref().map_or(0, |p| p.len())
    }

    /// The last entry `to` may be sent: everything for a data node, only what
    /// is on our disk for a witness.
    fn send_limit(&self, to: NodeId) -> Index {
        if self.kind_of(to) == NodeKind::Witness {
            self.flushed
        } else {
            self.last_index()
        }
    }

    fn advance_commit(&mut self) {
        if self.role != Role::Leader {
            return;
        }
        let maj = self.majority();
        let need_data = self.n_data().min(2);
        let mut received: Vec<(Index, NodeKind)> = vec![(self.last_index(), self.kind)];
        let mut flushed: Vec<(Index, NodeKind)> = vec![(self.flushed, self.kind)];
        for (id, p) in &self.peers {
            let k = self.kind_of(*id);
            // (A witness counts with what is on its disk: it can then restart
            // while a data node is down without anyone waiting for that one.)
            received.push((if k == NodeKind::Witness { p.match_flushed } else { p.match_received }, k));
            flushed.push((p.match_flushed, k));
        }
        let count = |v: &[(Index, NodeKind)], i: Index, data_only: bool| {
            v.iter().filter(|(x, k)| *x >= i && (!data_only || *k == NodeKind::Data)).count()
        };
        let instant_ok =
            |i: Index| count(&flushed, i, false) >= maj && count(&flushed, i, true) >= 1;
        // A copy in memory goes with its node. To lose a write, as many nodes
        // have to fail as have it: two would do in a group of three data
        // nodes, so all three must have it. If one is down, cut off or behind,
        // a majority needs it on disk. (So no time has to pass before a node
        // counts as missing, and nothing has to be told when it is back.)
        let copies = maj.max(self.n_data().min(3));
        let default_ok = |i: Index| {
            count(&received, i, false) >= copies
                && (count(&received, i, true) >= need_data || count(&flushed, i, true) >= 1)
                || instant_ok(i)
        };

        let mut i = self.last_index();
        while i > self.commit {
            if self.term_at(i) == Some(self.term) && default_ok(i) {
                self.commit = i;
                break;
            }
            i -= 1;
        }
        let mut i = self.commit;
        while i > self.instant_commit {
            if self.term_at(i) == Some(self.term) && instant_ok(i) {
                self.instant_commit = i;
                break;
            }
            i -= 1;
        }
        self.apply_committed();

        let (commit, instant) = (self.commit, self.instant_commit);
        let mut still = Vec::new();
        for p in std::mem::take(&mut self.pending) {
            let done = match p.level {
                Durability::Default => p.index <= commit,
                Durability::Instant => p.index <= instant,
                Durability::Fast => true,
            };
            if done {
                let degraded = match p.level {
                    Durability::Instant => count(&flushed, p.index, true) < need_data,
                    _ => count(&received, p.index, true) < need_data,
                };
                self.out.push(Output::Ack { req: p.req, index: p.index, level: p.level, degraded });
            } else {
                still.push(p);
            }
        }
        self.pending = still;
    }

    fn on_flush_done(&mut self, seq: u64) {
        let Some((s, idx)) = self.flush_in_flight else { return };
        if s != seq {
            return;
        }
        self.flush_in_flight = None;
        self.flushed = self.flushed.max(idx).min(self.last_index());
        self.maybe_flush();
        match self.role {
            Role::Leader => {
                // Witnesses can now receive the newly flushed entries.
                let witnesses: Vec<NodeId> = self
                    .others()
                    .into_iter()
                    .filter(|p| self.kind_of(*p) == NodeKind::Witness)
                    .collect();
                for w in witnesses {
                    self.send_append(w);
                }
                self.advance_commit();
            }
            _ => self.report_progress(),
        }
    }

    fn report_progress(&mut self) {
        if let Some(leader) = self.leader_hint {
            if self.verified.0 == self.term && leader != self.id {
                let received = self.verified.1;
                let flushed = self.flushed.min(received);
                let term = self.term;
                self.send(leader, Message::AppendResp { term, success: true, received, flushed, rejected: mark(self.cfg.election_timeout), echo: self.echo_for() });
            }
        }
    }

    // ---------------------------------------------------------------- messages

    fn election_soon(&mut self) {
        if self.kind == NodeKind::Data {
            self.election_due = self.election_due.min(self.now + self.rng.below(self.cfg.election_timeout / 5 + 1));
        }
    }

    fn release_promise(&mut self, term: Term, from: NodeId) {
        self.leader_seen = None;
        self.last_sent = None;
        self.released = Some((term, from));
    }

    fn on_message(&mut self, from: NodeId, msg: Message) {
        let mterm = msg.term();
        // A hand-over is only between nodes already in the same term.
        if mterm != self.term && matches!(msg, Message::CanLead { .. } | Message::Ready { .. } | Message::HandOver { .. }) {
            return;
        }
        // A pre-vote changes no terms: that is its whole point.
        let prevote = matches!(msg, Message::PreVote { .. } | Message::PreVoteResp { .. });
        // (a) A vote request while we are promised is refused in our own
        // term, whose term we do not take (else a pre-vote granted before
        // our last Append, and then the real vote, would end the promise).
        // Nor in just our term: we may have heard of it since the promise,
        // from others or before a start.
        if let Message::RequestVote { .. } = msg {
            if self.promised() {
                let t = self.term;
                self.send(from, Message::Vote { term: t, granted: false });
                return;
            }
        }
        if mterm > self.term && !prevote {
            let leader = matches!(msg, Message::Append { .. } | Message::Snapshot { .. }).then_some(from);
            self.become_follower(mterm, leader);
        }
        match msg {
            Message::RequestVote { term, last_index, last_term, led } => {
                let grant = term == self.term
                    && self.role != Role::Leader
                    && self.voted_for.map_or(true, |v| v == from)
                    && self.vote_rules_ok(term, last_index, last_term, led);
                if grant {
                    self.voted_for = Some(from);
                    self.save_hard_state();
                    self.reset_election_timer();
                }
                let t = self.term;
                self.send(from, Message::Vote { term: t, granted: grant });
            }
            Message::PreVote { term, last_index, last_term, led } => {
                let granted = self.pre_vote_ok(term, last_index, last_term, led);
                let current = self.term;
                self.send(from, Message::PreVoteResp { term, granted, current });
            }
            Message::PreVoteResp { term, granted, current } => {
                if current > self.term && !granted {
                    // We are behind on terms: catch up (no Peacekeeper is deposed by this).
                    self.become_follower(current, None);
                } else if granted && term == self.term + 1 && self.role != Role::Leader {
                    let maj = self.majority();
                    if let Some(yes) = self.prevotes.as_mut() {
                        yes.insert(from);
                        if yes.len() >= maj {
                            self.prevotes = None;
                            self.start_election();
                        }
                    }
                }
            }
            Message::Vote { term, granted } => {
                if self.role == Role::Candidate && term == self.term && granted {
                    self.votes.insert(from);
                    if self.votes.len() >= self.majority() {
                        self.become_leader();
                    }
                }
            }
            Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, sent } => {
                self.on_append(from, term, prev_index, prev_term, entries, commit, leader_last, durable, sent)
            }
            Message::CanLead { term, last, sent } => {
                if self.ready_to_lead(from, last) {
                    self.send(from, Message::Ready { term, last, sent });
                }
            }
            Message::Ready { last, sent, .. } => self.hand_over_to(from, last, sent),
            Message::HandOver { term, last, target } => {
                if self.role == Role::Follower && self.leader_hint == Some(from) && self.released != Some((term, from)) {
                    let stand = target == self.id && self.ready_to_lead(from, last);
                    self.release_promise(term, from);
                    if stand {
                        self.start_pre_vote();
                        if self.prevotes.is_some() {
                            self.campaign_retry = Some(self.now + self.cfg.heartbeat / 4);
                        }
                    } else if target == self.id {
                        self.election_soon();
                    }
                }
            }
            Message::Release { term } => {
                // Frees only the promise to that Peacekeeper of that term; a
                // late one, after a later term, does nothing.
                if term == self.term && self.leader_hint == Some(from) && self.role != Role::Leader {
                    self.release_promise(term, from);
                    // Its Peacekeeper left on purpose: a data node asks for
                    // the role soon (a short random wait, so two do not tie)
                    // instead of a whole election timeout.
                    self.election_soon();
                }
            }
            Message::Snapshot { term, index, last_term } => self.on_snapshot(from, term, index, last_term),
            Message::AppendResp { term, success, received, flushed, rejected, echo } => {
                self.on_append_resp(from, term, success, received, flushed, rejected, echo)
            }
            Message::RecoveryProbe { nonce, .. } => {
                let (t, li, lt) = (self.term, self.last_index(), self.last_term());
                let start = nonce >> NONCE_BITS;
                if self.recovery.is_some() {
                    self.together.insert(from, start);
                }
                if nonce == start << NONCE_BITS {
                    return; // it only makes itself known (below)
                }
                if nonce & READS_LED != 0 {
                    self.read_led.insert(from);
                } else {
                    self.read_led.remove(&from);
                }
                let recovering = self.together.get(&from) == Some(&start);
                if recovering && self.recovery.is_none() {
                    // It has to know of us too, and we ask no more.
                    self.send(from, Message::RecoveryProbe { term: t, nonce: self.start });
                }
                self.send(
                    from,
                    Message::RecoveryResp { term: t, nonce, recovering, last_index: li, last_term: lt },
                );
            }
            Message::RecoveryResp { nonce, recovering, last_index, last_term, .. } => {
                self.on_recovery_resp(from, nonce, recovering, last_term, last_index)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_append(
        &mut self,
        from: NodeId,
        term: Term,
        prev_index: Index,
        prev_term: Term,
        entries: Vec<Entry>,
        commit: Index,
        leader_last: Index,
        durable: Index,
        sent: Option<Micros>,
    ) {
        let (mut prev_index, mut prev_term, mut entries) = (prev_index, prev_term, entries);
        if term < self.term {
            let t = self.term;
            let li = self.last_index();
            self.send(from, Message::AppendResp { term: t, success: false, received: li, flushed: 0, rejected: prev_index, echo: None });
            return;
        }
        // Same term: there is exactly one Peacekeeper for it.
        assert_ne!(self.role, Role::Leader, "two Peacekeepers in term {}", term);
        if self.role != Role::Follower || self.leader_hint != Some(from) {
            self.become_follower(term, Some(from));
        } else if self.campaign_retry.is_none() || self.released != Some((term, from)) {
            // A queued heartbeat cannot cancel the invited pre-vote.
            self.reset_election_timer();
            self.prevotes = None;
        }
        if self.released != Some((term, from)) {
            self.leader_seen = Some(self.now);
            self.keep_promise();
            // (Only an Append that carried it is echoed: its sender reads the echo.)
            self.last_sent = sent.map(|s| (term, s));
        }

        let rejected = prev_index;
        let fail = |n: &mut Node, hint: Index| {
            let t = n.term;
            n.send(from, Message::AppendResp { term: t, success: false, received: hint, flushed: 0, rejected, echo: None });
        };
        if prev_index < self.snap_index {
            // Everything up to our base is durably committed, so it matches
            // any Peacekeeper's log: skip it and continue from the base.
            entries.retain(|e| e.index > self.snap_index);
            prev_index = self.snap_index;
            prev_term = self.snap_term;
            if entries.first().is_some_and(|e| e.index != prev_index + 1) {
                let li = self.last_index();
                fail(self, li);
                return;
            }
        }
        if prev_index > self.last_index() {
            let li = self.last_index();
            fail(self, li);
            return;
        }
        if self.term_at(prev_index) != Some(prev_term) {
            fail(self, prev_index.saturating_sub(1));
            return;
        }

        let sent = entries.len() as Index;
        let mut new_entries = Vec::new();
        for e in entries {
            debug_assert!(e.verify(), "corrupt entry on the wire");
            if e.index <= self.last_index() {
                if self.term_at(e.index) == Some(e.term) {
                    continue; // already have it (duplicate or reordered message)
                }
                self.truncate_from(e.index);
            }
            debug_assert_eq!(e.index, self.last_index() + 1);
            let stored = if self.kind == NodeKind::Witness { e.metadata() } else { e };
            self.log.push(stored.clone());
            new_entries.push(stored);
        }
        if !new_entries.is_empty() {
            self.out.push(Output::AppendLog { entries: new_entries });
        }
        self.maybe_flush();

        // Everything up to prev_index + sent now matches this Peacekeeper's log.
        let to = prev_index + sent;
        self.verified = if self.verified.0 == term { (term, self.verified.1.max(to)) } else { (term, to) };
        self.durable_known = self.durable_known.max(durable.min(self.verified.1));
        self.commit = self.commit.max(commit.min(self.verified.1));
        self.apply_committed();

        if let Some(rec) = self.recovery.as_mut() {
            if rec.target.map_or(true, |(t, _)| t != term) {
                rec.target = Some((term, leader_last));
            }
            let target = rec.target.map(|(_, i)| i).unwrap_or(0);
            if rec.answered.get(&from).is_some_and(|&then| self.verified.1 >= target.max(then)) {
                // Caught up to a Peacekeeper that holds every committed entry.
                self.recovery = None;
                self.together.clear();
            }
        }

        let received = self.verified.1;
        let flushed = self.flushed.min(received);
        self.send(from, Message::AppendResp { term, success: true, received, flushed, rejected: mark(self.cfg.election_timeout), echo: self.echo_for() });
    }

    /// Drop log entries up to `upto` where that is safe: applied here (the
    /// driver says its state up to `upto` is durable), on our own disk, and
    /// durably committed so no Peacekeeper can ever ask us to roll it back.
    fn compact(&mut self, upto: Index) {
        let done = if self.kind == NodeKind::Data { self.applied } else { self.commit };
        let c = upto.min(done).min(self.flushed).min(self.durable_index());
        if c <= self.snap_index {
            return;
        }
        let term = self.term_at(c).expect("compaction point is in the log");
        self.log.drain(..(c - self.snap_index) as usize);
        self.snap_index = c;
        self.snap_term = term;
        self.out.push(Output::LogBase { index: c, term });
    }

    fn on_snapshot(&mut self, from: NodeId, term: Term, index: Index, last_term: Term) {
        if term < self.term {
            // (Said, as for an Append: a node in a later term that needs a
            // copy would else wait for ever, offered one of a term gone by.)
            let (t, li) = (self.term, self.last_index());
            self.send(from, Message::AppendResp { term: t, success: false, received: li, flushed: 0, rejected: 0, echo: None });
            return;
        }
        assert_ne!(self.role, Role::Leader, "two Peacekeepers in term {}", term);
        if self.role != Role::Follower || self.leader_hint != Some(from) {
            self.become_follower(term, Some(from));
        } else if self.campaign_retry.is_none() || self.released != Some((term, from)) {
            // A queued heartbeat cannot cancel the invited pre-vote.
            self.reset_election_timer();
            self.prevotes = None;
        }
        if self.released != Some((term, from)) {
            self.leader_seen = Some(self.now);
            self.keep_promise();
        }
        let have = if self.kind == NodeKind::Data { self.applied } else { self.commit };
        if index <= have || self.term_at(index) == Some(last_term) {
            // We already hold it (it may not be applied yet): say how far our
            // log matches.
            let received = if self.verified.0 == term { self.verified.1.max(index) } else { index }.min(self.last_index());
            let flushed = self.flushed.min(received);
            self.send(from, Message::AppendResp { term, success: true, received, flushed, rejected: mark(self.cfg.election_timeout), echo: self.echo_for() });
            return;
        }
        if self.kind == NodeKind::Witness {
            // No data to fetch: the witness only needs the base.
            self.install_snapshot(index, last_term);
        } else if self.fetching.map_or(true, |f| f < index) {
            self.fetching = Some(index);
            self.out.push(Output::FetchSnapshot { from, index, term: last_term });
        }
    }

    /// Is a copy of the state at `at` still wanted, by a node whose store has
    /// `applied`? Not when the log goes past it by now: it was confirmed that
    /// far, and taking the copy over empties the log.
    pub fn wants_copy(&self, at: Index, term: Term, applied: Index) -> bool {
        at > applied && at > self.snap_index && self.term_at(at) != Some(term)
    }

    /// The state machine now holds everything up to `index` (installed by the
    /// driver, or a witness moving its base): make it our log base.
    fn install_snapshot(&mut self, index: Index, term: Term) {
        let have = if self.kind == NodeKind::Data { self.applied } else { self.commit };
        if index <= self.snap_index || index <= have || self.term_at(index) == Some(term) {
            // (The log got there while the copy was made. What it has past
            // `index` was confirmed to a Peacekeeper: it must not go.)
            return;
        }
        // What is left ends before `index`, or is of a Peacekeeper that did
        // not have the entry there: such a tail can never be committed.
        if self.last_index() > self.snap_index {
            self.out.push(Output::TruncateLog { from: self.snap_index + 1 });
        }
        self.log.clear();
        self.flushed = index;
        self.flush_in_flight = None;
        self.snap_index = index;
        self.snap_term = term;
        self.out.push(Output::LogBase { index, term });
        self.flushed = self.flushed.max(index);
        self.commit = self.commit.max(index);
        self.applied = index;
        self.durable_known = self.durable_known.max(index);
        // (The tail is gone: what matches the Peacekeeper ends at the base.
        // Kept past it, the next Append raised commit past the log's end.)
        self.verified = (self.term, index);
        if let Some(leader) = self.leader_hint {
            let (t, received) = (self.term, self.verified.1);
            let flushed = self.flushed.min(received);
            self.send(leader, Message::AppendResp { term: t, success: true, received, flushed, rejected: mark(self.cfg.election_timeout), echo: self.echo_for() });
        }
    }

    fn on_append_resp(
        &mut self,
        from: NodeId,
        term: Term,
        success: bool,
        received: Index,
        flushed: Index,
        rejected: Index,
        echo: Option<Micros>,
    ) {
        if self.role != Role::Leader || term != self.term {
            return;
        }
        if success {
            let voter = self.kind_of(from) == NodeKind::Data || self.kind_of(from) == NodeKind::Witness;
            if let (true, Some(p)) = (voter, self.peers.get_mut(&from)) {
                p.features = if rejected & MARK == 0 { 0 } else { rejected & !(MARK | PROMISE_BITS) };
                if rejected & MARK == 0 {
                    p.proven = Proven::Old;
                } else {
                    p.proven = Proven::New;
                    if let Some(s) = echo.filter(|s| *s <= self.now) {
                        p.echoed = p.echoed.max(s);
                        p.bound_until = p.bound_until.max(s + (rejected & PROMISE_BITS) * self.cfg.lease_percent / 100);
                    }
                }
            }
        }
        let last = self.last_index();
        let limit = self.send_limit(from);
        let Some(p) = self.peers.get_mut(&from) else { return };
        if success && received < p.floor {
            // From before it lost its files, or it is still catching up.
            (p.probing, p.paused) = (false, false);
            p.next = p.next.max(received + 1).min(last + 1);
            if p.next <= limit {
                self.send_append(from);
            }
            return;
        }
        p.last_heard = self.now;
        if success {
            p.match_received = p.match_received.max(received.min(last));
            p.match_flushed = p.match_flushed.max(flushed.min(p.match_received));
            if p.probing {
                p.probing = false;
                p.paused = false;
                p.next = p.match_received + 1;
            } else {
                p.next = p.next.max(p.match_received + 1);
            }
            // Only send again if there is something this peer may receive;
            // comparing with the log end made the Peacekeeper and a lagging
            // witness ping-pong empty Appends forever (simulator, seed 48).
            let more = p.next <= limit;
            self.advance_commit();
            if more {
                self.send_append(from);
            }
            return;
        }
        // A refusal. Ignore it unless it answers the Append we are waiting on:
        // duplicated or reordered refusals must not trigger resends, or the
        // traffic grows without bound (found by the simulator, seed 2).
        let current = if p.probing { rejected + 1 == p.next } else { rejected >= p.match_received };
        if !current {
            return;
        }
        // The peer may have lost entries in a restart: believe its hint.
        p.match_received = p.match_received.min(received);
        p.match_flushed = p.match_flushed.min(received);
        p.probing = true;
        p.paused = false;
        p.next = (received + 1).min(rejected.max(1)).max(1);
        self.send_append(from);
    }

    fn on_recovery_resp(&mut self, from: NodeId, nonce: u64, recovering: bool, lt: Term, li: Index) {
        let f = (self.members.len() - 1) / 2;
        let Some(rec) = self.recovery.as_mut() else { return };
        if nonce >> NONCE_BITS == rec.nonce >> NONCE_BITS {
            rec.answered.entry(from).or_insert(li);
        }
        // An older round must not lower or clear a position we already heard.
        if nonce != rec.nonce {
            return;
        }
        // (It has crashed since: what it had in memory then may be nowhere.)
        if recovering {
            rec.known.remove(&from);
        } else {
            rec.known.insert(from, (lt, li));
        }
        rec.replies.insert(from, (recovering, lt, li));
        let healthy = rec.replies.values().filter(|(r, _, _)| !r).count();
        // f+1 healthy replies (VR-style): with at most f failures, one of them
        // holds every committed entry, so their best log is a safe voting bar.
        if healthy >= f + 1 {
            self.recovered();
            self.together.clear();
        }
    }

    /// Votes again, for no log older than the best one it was told of.
    fn recovered(&mut self) {
        let Some(rec) = self.recovery.take() else { return };
        let bar = rec.replies.values().map(|(_, t, i)| (*t, *i)).chain(rec.known.values().copied()).max().unwrap_or((0, 0));
        self.vote_bar = self.vote_bar.max(bar);
        self.reset_election_timer();
    }
}
