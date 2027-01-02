//! Wire and storage types shared by the core and its drivers.

pub type NodeId = u32;
pub type Term = u64;
/// Log position, counted from 1. 0 means "before the first entry".
pub type Index = u64;
/// Monotonic time in microseconds, supplied by the driver.
pub type Micros = u64;
pub type RequestId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    /// Holds the buffer and the rows; can become Peacekeeper.
    Data,
    /// Votes and stores positions, terms and checksums only. Never holds row
    /// data and never becomes Peacekeeper (doc 03).
    Witness,
}

/// Per-write durability level (doc 02 §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Durability {
    /// Acked once the Peacekeeper has it in memory. May be lost.
    Fast,
    /// Acked once a majority of voters have it in memory (and two data nodes,
    /// or one data node on disk in degraded mode). In a group of three data
    /// nodes: all three in memory, or a majority on disk. Survives one node
    /// failure.
    Default,
    /// Acked once a majority of voters have it on disk (including a data node).
    Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub term: Term,
    pub index: Index,
    /// Checksum over (term, index, payload). Witness copies keep it, so the
    /// witness can prove what was committed without holding it.
    pub checksum: u64,
    /// Row changes. `None` on a witness copy. An empty payload is a no-op.
    /// Shared: the log, the disk writer, each follower's send and the apply
    /// step hold the same bytes (each clone of an 8 MiB entry was a copy).
    pub payload: Option<std::sync::Arc<Vec<u8>>>,
}

impl Entry {
    pub fn new(term: Term, index: Index, payload: Vec<u8>) -> Self {
        let checksum = entry_checksum(term, index, &payload);
        Entry { term, index, checksum, payload: Some(std::sync::Arc::new(payload)) }
    }

    /// The copy sent to a witness: everything except the row data.
    pub fn metadata(&self) -> Self {
        Entry { term: self.term, index: self.index, checksum: self.checksum, payload: None }
    }

    /// True when the payload is present and matches the checksum.
    pub fn verify(&self) -> bool {
        match &self.payload {
            Some(p) => entry_checksum(self.term, self.index, p) == self.checksum,
            None => true,
        }
    }
}

/// FNV-1a 64. Placeholder until the storage format picks a real CRC; it only
/// has to detect corruption, not resist an attacker.
pub fn entry_checksum(term: Term, index: Index, payload: &[u8]) -> u64 {
    let mut h = EntryDigest::new(term, index);
    h.add(payload);
    h.0
}

/// Check a log entry as its bytes arrive. A digest alone is never a
/// proposal or proof of receipt.
pub struct EntryDigest(u64);

impl EntryDigest {
    pub fn new(term: Term, index: Index) -> Self {
        let mut h = Self(0xcbf2_9ce4_8422_2325);
        h.add(&term.to_le_bytes());
        h.add(&index.to_le_bytes());
        h
    }

    pub fn checksum(self) -> u64 {
        self.0
    }

    pub fn add(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// From this size the leader sends an extra round and the sender
/// shares a single entry with the log.
pub const LARGE_PAYLOAD: usize = 1 << 20;
const SLICE: usize = 2 << 20;

/// Not visible in the log. The driver serializes other proposals until
/// this is submitted or the leader steps down.
pub struct Draft {
    term: Term,
    index: Index,
    payload: Vec<u8>,
    digest: EntryDigest,
    done: usize,
}

impl Draft {
    pub fn new(term: Term, index: Index, payload: Vec<u8>) -> Self {
        Self { term, index, payload, digest: EntryDigest::new(term, index), done: 0 }
    }

    /// Hash at most 2 MiB this turn. The caller can service peers between slices.
    pub fn advance(&mut self) -> bool {
        let end = self.done.saturating_add(SLICE).min(self.payload.len());
        self.digest.add(&self.payload[self.done..end]);
        self.done = end;
        self.done == self.payload.len()
    }

    pub(crate) fn finish(self, term: Term, index: Index) -> Entry {
        assert_eq!((self.term, self.index, self.done), (term, index, self.payload.len()));
        Entry { term, index, checksum: self.digest.0, payload: Some(std::sync::Arc::new(self.payload)) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct HardState {
    pub term: Term,
    pub voted_for: Option<NodeId>,
}

/// A successful AppendResp of a node that knows the read lease carries
/// in `rejected`: bit 63 (no older version writes anything there on
/// success: always 0), feature bits 48..63 (FEATURE_*), and in the low 48
/// bits its promise in µs. Later features add bits, not fields.
pub const MARK: u64 = 1 << 63;
pub const FEATURE_LEASE: u64 = 1 << 48;
/// It runs the triggers of the tables it writes when it leads (docs/14-triggers.md).
/// (Bit 49 is what 0.1.4 sends, which knew of triggers and ran none.)
pub const FEATURE_TRIGGERS: u64 = 1 << 50;
/// It maintains version 1 postings for FULLTEXT indexes (doc 19).
pub const FEATURE_FULLTEXT: u64 = 1 << 51;
/// Verifies a second factor on the HTTP port, including on witnesses.
pub const FEATURE_WEB_LOGIN: u64 = 1 << 52;
/// It keeps the procedures of the catalog, and runs what a CALL of another
/// node sends with the rights of their definers (docs/20-procedures.md).
pub const FEATURE_PROCEDURES: u64 = 1 << 53;
/// Accepts an ordinary empty Append in the return direction of a peer link.
pub const FEATURE_RETURN_HEARTBEAT: u64 = 1 << 54;
/// COMPRESS and VALIDATE_PASSWORD_STRENGTH in stored SQL expressions.
pub const FEATURE_SQL_FUNCTIONS: u64 = 1 << 55;
/// Knows the election hand-over messages. All voters must advertise this.
pub const FEATURE_HAND_OVER: u64 = 1 << 58;
/// Explicit databases, including their defaults and empty names.
pub const FEATURE_DATABASES: u64 = 1 << 59;
/// It reads what 0.1.8 brought into the catalog. One bit for all of it, as it
/// came in one release (few bits are left): JSON_TABLE in views, triggers and
/// procedures and the FILE privilege; FULLTEXT indexes of several columns, and
/// MATCH with its score, modes and operators in procedures and triggers (doc 19);
/// stored functions (doc 21) and scheduled events (doc 22), which it also runs.
pub const FEATURE_0_1_8: u64 = 1 << 60;
pub const FEATURE_JSON_TABLE: u64 = FEATURE_0_1_8;
pub const FEATURE_FULLTEXT_SCORES: u64 = FEATURE_0_1_8;
pub const FEATURE_FUNCTIONS_EVENTS: u64 = FEATURE_0_1_8;
/// Every bit this version sends. A new one gets a line here and a number of
/// 48..62 that no version ever had: 0.1.4 sends 49 for triggers it does not
/// run (docs/14).
pub const FEATURES: [u64; 10] = [FEATURE_LEASE, FEATURE_TRIGGERS, FEATURE_FULLTEXT, FEATURE_WEB_LOGIN, FEATURE_PROCEDURES, FEATURE_RETURN_HEARTBEAT, FEATURE_SQL_FUNCTIONS, FEATURE_HAND_OVER, FEATURE_DATABASES, FEATURE_0_1_8];
pub const PROMISE_BITS: u64 = (1 << 48) - 1;

pub fn mark(promise: Micros) -> u64 {
    FEATURES.iter().fold(MARK, |all, f| all | f) | promise.min(PROMISE_BITS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// `led`: the last term the sender led since it started, 0: none, or the
    /// receiver did not say that it reads it (`node::READS_LED`).
    RequestVote { term: Term, last_index: Index, last_term: Term, led: Term },
    Vote { term: Term, granted: bool },
    Append {
        term: Term,
        prev_index: Index,
        prev_term: Term,
        entries: Vec<Entry>,
        commit: Index,
        /// The Peacekeeper's last index when it sent this. A recovering node
        /// may vote again once it has caught up to this point.
        leader_last: Index,
        /// Entries up to here are on disk on a majority (incl. a data node):
        /// they can never be rolled back, so a follower may compact them.
        durable: Index,
        /// When the Peacekeeper sent it (its own clock, µs), to be echoed
        /// (docs/16-read-lease.md). On the wire only to a node proven new.
        sent: Option<Micros>,
    },
    /// The entries a follower needs were compacted away on the Peacekeeper:
    /// take its state at `index` instead (a data node fetches it; a witness,
    /// holding no data, just moves its log base).
    Snapshot { term: Term, index: Index, last_term: Term },
    AppendResp {
        term: Term,
        success: bool,
        /// On success: last index known to match the Peacekeeper's log (held in
        /// memory). On failure: a hint where to resume.
        received: Index,
        /// Last matching index that is on disk.
        flushed: Index,
        /// On failure: the `prev_index` of the Append that was refused, so the
        /// Peacekeeper can ignore stale or duplicated refusals. On success:
        /// 0 from nodes before the read lease (no version reads it then), or
        /// `MARK | features | promise` (see `mark`).
        rejected: Index,
        /// The `sent` of the newest Append of this term taken from the
        /// Peacekeeper; only to an Append that carried one.
        echo: Option<Micros>,
    },
    /// The Peacekeeper of `term` gives up its lease and frees the voters
    /// from their promise to it (a clean stop). Only to nodes proven new.
    Release { term: Term },
    /// A check and its echo. Neither releases a promise nor grants a vote.
    CanLead { term: Term, last: Index, sent: Micros },
    Ready { term: Term, last: Index, sent: Micros },
    /// Release for a specific successor. Only that node starts a pre-vote.
    HandOver { term: Term, last: Index, target: NodeId },
    /// "Would you vote for me in `term`?" — asked before a real election and
    /// changes no one's term (Raft thesis §9.6). Refused by anyone who heard a
    /// live Peacekeeper within the election timeout, so a node coming back
    /// from a stall or a partition cannot depose a working Peacekeeper.
    PreVote { term: Term, last_index: Index, last_term: Term, led: Term },
    /// `term` echoes the PreVote's; `current` is the responder's own term.
    PreVoteResp { term: Term, granted: bool, current: Term },
    RecoveryProbe { term: Term, nonce: u64 },
    RecoveryResp { term: Term, nonce: u64, recovering: bool, last_index: Index, last_term: Term },
}

impl Message {
    pub fn term(&self) -> Term {
        match self {
            Message::RequestVote { term, .. }
            | Message::Vote { term, .. }
            | Message::Append { term, .. }
            | Message::AppendResp { term, .. }
            | Message::CanLead { term, .. }
            | Message::Ready { term, .. }
            | Message::HandOver { term, .. }
            | Message::Release { term, .. }
            | Message::Snapshot { term, .. }
            | Message::PreVote { term, .. }
            | Message::PreVoteResp { term, .. }
            | Message::RecoveryProbe { term, .. }
            | Message::RecoveryResp { term, .. } => *term,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// Time has passed; the node checks its timers.
    Tick,
    /// The driver has stopped admitting proposals. Keep replicating until
    /// a successor proves ready or this local deadline expires.
    HandOver { until: Micros },
    Receive { from: NodeId, msg: Message },
    /// The link from `peer` to us ended, or a new one began: what its
    /// answers proved of the peer's version is forgotten (docs/16-read-lease.md).
    LinkReset { peer: NodeId },
    Write { req: RequestId, payload: Vec<u8>, level: Durability },
    /// The driver finished the flush requested by `Output::Flush { seq }`.
    FlushDone { seq: u64 },
    /// The driver's state up to `upto` is durable outside the log (the storage
    /// engine's checkpoint): drop log entries up to there if they are safe.
    Compact { upto: Index },
    /// The driver installed the Peacekeeper's state at `index` (after
    /// `Output::FetchSnapshot`), durably, and dropped its whole log: the log
    /// is now empty with its base at (`index`, `term`).
    SnapshotInstalled { index: Index, term: Term },
    /// The fetch requested by `Output::FetchSnapshot` failed; nothing changed.
    SnapshotFailed { index: Index },
    /// `node` has lost its files and forgotten what it confirmed; it asks for
    /// our state (docs/02 §5). `start` names this start of it.
    Rebuild { node: NodeId, start: u64 },
    /// A person has given up the nodes that do not answer: this one, if it
    /// recovers, votes again without them, for no log older than `best` (the
    /// best (term, index) of those that do answer).
    GoOn { best: (Term, Index) },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejectReason {
    NotLeader { hint: Option<NodeId> },
    /// Leadership was lost before the write was confirmed. It may or may not
    /// have committed; the client must treat the outcome as unknown.
    Indeterminate,
}

/// Everything the core wants done. The driver executes outputs **in order**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    Send { to: NodeId, msg: Message },
    /// A second, independent path for an empty Append. Losing it must
    /// leave the regular replication path fully functional.
    ReturnHeartbeat { to: NodeId, msg: Message },
    /// Must be durable before any later output is executed.
    SaveHardState(HardState),
    /// The longest promise this node may have made to a Peacekeeper (µs),
    /// to be read back at the next start (`Node::promised_before`). Must be
    /// durable before any later output is executed (docs/16-read-lease.md).
    SavePromise(Micros),
    /// Write entries to the log (volatile until a flush covers them).
    AppendLog { entries: Vec<Entry> },
    /// Remove log entries from `from` onwards.
    TruncateLog { from: Index },
    /// Make every log write issued so far durable, then report `FlushDone`.
    Flush { seq: u64 },
    Ack { req: RequestId, index: Index, level: Durability, degraded: bool },
    Reject { req: RequestId, reason: RejectReason },
    /// Apply a committed entry to the storage engine (data nodes only).
    Apply { entry: Entry },
    /// The engine must undo every applied entry after `to`. Only possible after
    /// failures beyond the guarantee of the levels involved.
    Rollback { to: Index },
    /// Log entries up to `index` are gone; the log now starts after
    /// (`index`, `term`). Must be durable before later outputs are executed.
    LogBase { index: Index, term: Term },
    /// Fetch the state machine at `index` from node `from` (the Peacekeeper),
    /// install it durably, then report `Input::SnapshotInstalled`.
    FetchSnapshot { from: NodeId, index: Index, term: Term },
}

/// The longest election timeout a node may have (--election-ms is refused
/// past it), so the longest promise any node can have given: what a node
/// that already has data waits out at a start when its promise is not on
/// disk or cannot be read (docs/16-read-lease.md, b).
pub const MAX_ELECTION_TIMEOUT: Micros = 30_000_000;

#[derive(Clone, Debug)]
pub struct Config {
    pub election_timeout: Micros,
    pub heartbeat: Micros,
    pub max_batch: usize,
    /// Stop adding entries to one Append past this many payload bytes (at least one entry is sent).
    pub max_batch_bytes: usize,
    /// Send no new entries to a peer while this many payload bytes are unacknowledged.
    pub max_inflight_bytes: usize,
    /// The part of a voter's echoed promise that the lease takes, in percent.
    /// 50 is safe while no clock runs twice as fast as another's; it is a
    /// knob only so that the simulator can show what a larger one breaks.
    pub lease_percent: u64,
    /// How long nodes that crashed together ask one that is silent, before
    /// they go on with what is on their disks (docs/02 §5). `Micros::MAX`:
    /// never without it.
    pub ask_silent: Micros,
}

impl Default for Config {
    fn default() -> Self {
        // 300 ms: with 150 a cluster whose CPU quota ran out (all of it
        // stood still for up to 0.3 s) changed leader five times in 20 s,
        // with 300 never; a real failover takes 1 s instead of 0.6.
        Config { election_timeout: 300_000, heartbeat: 60_000, max_batch: 64, max_batch_bytes: 4 << 20, max_inflight_bytes: 16 << 20, lease_percent: 50, ask_silent: 10_000_000 }
    }
}

#[test]
fn stored_sql_functions_have_their_own_bit() {
    // A peer with return-path heartbeats can still lack stored SQL functions.
    let heartbeat_only = MARK | (1u64 << 54) | PROMISE_BITS;
    assert_eq!(heartbeat_only & FEATURE_SQL_FUNCTIONS, 0);
    assert_eq!(mark(0) & FEATURE_SQL_FUNCTIONS, 1u64 << 55);
    assert_eq!(mark(0) & FEATURE_DATABASES, 1u64 << 59);
    assert_eq!(mark(0) & FEATURE_FUNCTIONS_EVENTS, 1u64 << 62);
}

#[test]
fn no_feature_bit_is_used_twice() {
    for (i, f) in FEATURES.iter().enumerate() {
        assert!(f.is_power_of_two() && f & (MARK | PROMISE_BITS | 1 << 49) == 0, "{f:#x}");
        assert!(!FEATURES[..i].contains(f), "{f:#x} twice");
    }
}
