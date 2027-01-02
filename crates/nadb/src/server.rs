//! `nadb serve`: one node, driving the replication core with real I/O.
//!
//! Threads:
//! - the event loop owns the `Node` and the key/value state; nothing else touches them
//! - one disk thread owns the write-ahead log and executes log writes and flushes in order
//! - one outbound thread per peer (bounded queue; messages are dropped while the
//!   peer is unreachable, which the protocol tolerates)
//! - a peer listener and a client listener, with a thread per connection
//!
//! Every queue is bounded, so a slow or dead peer cannot grow memory.

mod catchup;
mod decisions;
pub(crate) mod ahead;
mod catalog;
mod large;
mod heartbeat;
mod handover;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use nadb_core::{Config, Durability, Entry, HardState, Index, Input, Message, Node, NodeId, NodeKind, Output, RejectReason, Role, Term};

use crate::tls::Stream;
use crate::cluster::Member;
use crate::sysinfo::{Counted, Routed, SENT_PEERS};
use crate::codec::{read_peer, Frame, read_frame, write_frame};
use crate::kv;
use crate::quick::Line;
use std::collections::{HashMap, HashSet};
use nadb_store::{disk, Done, Job, Store};
use nadb_sql::access::Denied;
use nadb_sql::ast::Stmt;
use nadb_sql::catalog::{Catalog, Reader};
use nadb_sql::eval::Ctx;
use ahead::Ahead;
use crate::overlay::{Overlay, OverlayReader, ReadRanges, Recent, Watched};
use nadb_sql::session::Isolation;
use crate::rowlocks::Locks;
use nadb_sql::exec::{self, Batch, Session};
use crate::wal::{self, Wal};

// The peer queue never carries statements or completed SQL jobs. Keep
// those large variants out of every slot and every peer handoff.
pub(crate) enum PeerEvent {
    /// `at`: when the listener read it off the wire (to measure how long
    /// it waits for the loop).
    Message { from: NodeId, msg: Message, at: Instant, link: u64 },
    ReturnHeartbeat { from: NodeId, pair: heartbeat::Pair, msg: Message },
    /// A link from a peer began (`up`) or ended: what came over another
    /// one is dropped, and the core forgets what the link proved.
    Link { from: NodeId, link: u64, up: bool },
}

#[test]
fn peer_queue_slots_stay_small() {
    // At most 16 MiB of event bodies for the bounded queue.
    assert!(std::mem::size_of::<PeerEvent>() <= 256);
}

pub(crate) enum Ev {
    Peer(PeerEvent),
    HandOver(crate::answer::Reply, String),
    /// A peer's message waits, and the loop slept.
    Wake,
    /// `who`: an account, whose rights count (the HTTP API). `current`: its
    /// TABLES, COUNT and ROWS must show the present (the console), so only a
    /// Peacekeeper with proof answers them; otherwise they read this node's
    /// own state, as the client port's always did.
    Client { line: String, reply: crate::answer::Reply, who: Option<nadb_sql::acl::Who>, current: bool },
    Flushed { seq: u64 },
    Store(Done),
    /// Parsed on the connection's thread, so a multi-MB statement does not stall the loop.
    /// `prep`: the INSERT's rows prepared on the connection's threads against
    /// catalog generation `.0` (doc 08 §4b); the loop uses them only if the
    /// catalog has not changed since.
    /// `tx`: the transaction it belongs to (`SQL <n> <db> tx:<id>`), if any.
    Sql { db: String, text: String, stmt: Result<Option<Stmt>, String>, prep: Option<Ahead>, reply: crate::answer::Reply, tx: SqlOpts },
    /// A peer wants our state (`SNAPSHOT` on the client port); frames go to `tx`.
    SnapshotReq { tx: SyncSender<Vec<u8>>, progress: Option<Arc<AtomicU64>> },
    /// Our fetch of a Peacekeeper's state (asked for `index`) finished.
    SnapFetched { index: Index, result: Result<(Index, Term), String> },
    /// The disk thread made the log base of an installed snapshot durable.
    BaseInstalled { index: Index, term: Term },
    /// What a read inside a transaction read, for its COMMIT check; sent by
    /// the query thread before it answers, so it lands before the next statement.
    TxReads { tx: u64, log: TxLog, accepted: Option<mpsc::Sender<bool>> },
    /// A transaction with the many writes of a statement in it (None: lost).
    Joined { seq: u64, tx: Option<Box<Tx>> },
    /// Parts of the locks of transaction `tx`, and what they are in one.
    LocksJoined { tx: u64, old: Vec<Arc<crate::rowlocks::Part>>, new: Option<Arc<crate::rowlocks::Part>> },
    /// Reserve space for a growing LOCAL INFILE row on this node.
    FileSpace { bytes: usize, reply: mpsc::Sender<FileSpace> },
    /// A connection that had a transaction has ended.
    Closed { conn: u64 },
    /// A connection types its parameters (typed.rs) and the catalog is not
    /// shared yet: this node loads it.
    Catalog,
    /// Statements were told to stop: those that wait for a row do not look.
    Stopped,
    /// An UPDATE or DELETE found its rows (`Running::away`).
    Wrote { seq: u64, done: Written },
}

enum DiskOp {
    Append(Vec<Entry>),
    Truncate(Index),
    Flush { entries: Vec<Entry>, seq: u64 },
    /// Log compaction: entries up to here are in the engine's durable state.
    Base(Index, Term, u64),
    /// The vote file was saved for the so-manieth time.
    Voted(u64),
    /// Rows were taken back: the number (`Whole`) the store has now.
    StoreIs(u64),
    /// A snapshot replaces the log: empty it and record the base (commit point).
    Install(Index, Term),
    /// The node stops: make all of it durable and say so.
    Stop(mpsc::Sender<()>),
}

/// Our side of installing a snapshot.
enum Install {
    /// A fetch thread is copying the Peacekeeper's state into store.incoming.
    Fetching,
    /// The copy is ready: wait for the live store's background jobs, then
    /// commit. The core is paused from here until the swap.
    Draining { index: Index, term: Term },
    /// The base write is with the disk thread.
    Committing,
}

/// Log compaction keeps the newest entries behind the engine's durable state,
/// so a peer that is a little behind catches up from the log rather than a
/// snapshot: about this many payload bytes, or this many entries.
const COMPACT_KEEP_BYTES: usize = 64 << 20;
const COMPACT_KEEP_ENTRIES: Index = 50_000;

/// Where to compact to: walk back from `upto` until enough is kept.
fn compact_point(node: &Node, upto: Index) -> Index {
    let (mut i, mut bytes) = (upto, 0usize);
    while i > node.snapshot_index() && upto - i < COMPACT_KEEP_ENTRIES && bytes < COMPACT_KEEP_BYTES {
        bytes += node.entry(i).and_then(|e| e.payload.as_ref()).map_or(0, |p| p.len());
        i -= 1;
    }
    i
}

pub struct ServeOpts {
    pub backup_dir: Option<PathBuf>,
    pub id: NodeId,
    pub dir: PathBuf,
    pub cluster: Vec<Member>,
    /// Without a key: let other machines in all the same (`--insecure-lan`).
    pub insecure_lan: bool,
    /// The certificate and key files MySQL clients and browsers are shown
    /// (`--tls-cert`, `--tls-key`); None: one the node makes for itself.
    pub tls_files: Option<(String, String)>,
    /// Pages from other places that may use the HTTP API (`--http-origin`).
    pub http_origin: Vec<String>,
    /// Bytes of the disk that stay free (`--min-free-mb`, room.rs).
    pub min_free: Option<u64>,
    /// `--new-cluster`: an empty directory is a new node's (rebuild.rs).
    pub new_cluster: bool,
    /// Milliseconds without a Peacekeeper before the others elect a new one.
    pub election_ms: u64,
    /// When an SQL write is confirmed.
    pub durability: Durability,
    /// Read-only HTTP JSON API (and the console's files) on this address.
    pub http: Option<String>,
    /// Directory of the files served at / by the HTTP listener, in place of
    /// the console in this program.
    pub ui: Option<PathBuf>,
    /// MySQL wire protocol on this address (doc 10); it sends statements to
    /// whichever node is the Peacekeeper.
    pub mysql: Option<String>,
}

/// For threads that only move bytes and never parse or run a statement
/// (those get 32 MiB, see main.rs): a node limited in address space ran out
/// of it for stacks nobody used.
pub const SMALL_STACK: usize = 1 << 20;

pub fn serve(opts: ServeOpts) -> ! {
    crate::sysinfo::started();
    crate::memory::watch();
    // Results being built share the memory-sized budget answers use.
    nadb_sql::query::set_result_limit(crate::answer::budget());
    eprintln!("nadb: result and answer budget {} MiB each", crate::answer::budget() >> 20);
    let me = opts.cluster.iter().find(|m| m.id == opts.id).cloned().unwrap_or_else(|| {
        eprintln!("nadb: node {} is not in --cluster", opts.id);
        std::process::exit(2)
    });
    crate::link::set_node(opts.id, opts.insecure_lan);
    let ip = crate::link::bind_ip(&me.host, me.client_port).unwrap_or_else(|e| die(&e));
    for (what, addr) in [("--http", &opts.http), ("--mysql", &opts.mysql)] {
        if let Some(a) = addr.as_deref().filter(|a| crate::link::keys().is_empty() && !opts.insecure_lan && !crate::link::is_loopback(a)) {
            die(&format!("{} {} can be reached from other machines: that takes a cluster key (--key-file FILE), or --insecure-lan if you trust everybody on that network", what, a));
        }
    }
    match (crate::link::keys().len(), opts.insecure_lan) {
        (0, true) => eprintln!("nadb: WARNING --insecure-lan without --key-file: ANYBODY who can reach this machine can read and change ALL data, without a password"),
        (0, false) => eprintln!("nadb: no cluster key: listening on this machine only"),
        (n, open) => eprintln!("nadb: cluster key in use{}{}", if n > 1 { " (and a second one accepted)" } else { "" }, if open { "; --insecure-lan: until there is an account, anybody on the network can use the MySQL port and the console" } else { "" }),
    }
    let members: Vec<(NodeId, NodeKind)> = opts.cluster.iter().map(|m| (m.id, m.kind)).collect();
    let client_addr: BTreeMap<NodeId, String> = opts.cluster.iter().map(|m| (m.id, m.client_addr())).collect();

    // Whatever can keep this node from starting is looked at before anything
    // is written there. (The directory itself and the file that says that a
    // node runs are made first, and go again.)
    let lock = opts.dir.join(crate::logtool::RUNNING);
    let (had_dir, had_lock) = (opts.dir.exists(), lock.exists());
    let refuse = |why: &str| -> ! {
        if !had_lock {
            let _ = disk::remove_file(&lock);
        }
        if !had_dir {
            let _ = std::fs::remove_dir(&opts.dir);
        }
        die(why)
    };
    let look = || {
        let began = Instant::now();
        let seen = crate::start::look(&(&opts.dir).into(), me.id, me.kind).unwrap_or_else(|e| refuse(&e.to_string()));
        if seen.is_none() {
            crate::start::may_be_empty(&(&opts.dir).into(), opts.cluster.len() - 1, opts.new_cluster).unwrap_or_else(|e| refuse(&e));
        }
        if began.elapsed() >= Duration::from_secs(1) {
            eprintln!("nadb: looked through the log and the table files in {:.1} s", began.elapsed().as_secs_f64());
        }
        seen
    };
    if !had_lock {
        look();
    }
    disk::create_dir_all(&opts.dir).and_then(|_| disk::sync_parent(&opts.dir)).unwrap_or_else(|e| die(&format!("cannot create {}: {}", opts.dir.display(), e)));
    // A killed node may still be closing its files when its replacement starts.
    let _one = crate::logtool::alone(&opts.dir, Duration::from_secs(10)).unwrap_or_else(|e| die(&e));
    let seen = look();
    for (what, addr) in [("peer port", Some(format!("{ip}:{}", me.peer_port))), ("client port", Some(format!("{ip}:{}", me.client_port))), ("http", opts.http.clone()), ("the MySQL port", opts.mysql.clone())] {
        if let Some(Err(e)) = addr.as_deref().map(TcpListener::bind) {
            refuse(&format!("bind {what} {}: {e}", addr.unwrap_or_default()));
        }
    }
    if crate::tls::mode() == crate::tls::Mode::Off {
        eprintln!("nadb: --tls off: everything is sent in the clear");
    } else {
        let named = |a: &Option<String>| a.as_deref().and_then(|a| a.rsplit_once(':')).map(|(h, _)| h.trim_matches(['[', ']']).to_string()).filter(|h| h.parse::<std::net::IpAddr>().map_or(true, |ip| !ip.is_unspecified()));
        let mut names = vec![me.host.clone()];
        names.extend([named(&opts.http), named(&opts.mysql)].into_iter().flatten());
        names.extend(opts.http_origin.iter().filter_map(|o| Some(o.split_once("://")?.1.split(':').next()?.to_string())));
        let what = crate::tls::serve(&opts.dir, opts.id, names, opts.tls_files.clone()).unwrap_or_else(|e| refuse(&e));
        eprintln!("nadb: TLS{}: {}", if crate::tls::mode() == crate::tls::Mode::Require { " (required of MySQL clients and browsers)" } else { "" }, what);
    }
    crate::rebuild::prepare(&opts.dir, &me, &opts.cluster, opts.new_cluster).unwrap_or_else(|e| die(&e));
    crate::voters::watch(me.id, &opts.cluster, &opts.dir);
    crate::room::watch(me.id, &opts.dir, opts.min_free, opts.cluster.iter().filter(|m| m.id != me.id).map(|m| (m.id, m.client_addr())).collect());
    let seen = seen.or_else(look).unwrap_or_else(|| die(&format!("{} was filled and is empty", opts.dir.display())));
    let (hard, wal, base, log) = crate::start::open(&opts.dir, me.id, me.kind, wal::SEGMENT_BYTES, seen).unwrap_or_else(|e| die(&format!("{}: {}", opts.dir.display(), e)));
    // The core's clock goes on while the machine is suspended (BOOTTIME):
    // a lease must be over when it wakes (docs/16-read-lease.md, e).
    let start = boot_us();
    let now = || boot_us().saturating_sub(start);
    let seed = random_seed();
    crate::STATEMENT_LIMIT_MS.store(read_round_limit(opts.election_ms) / 1000, Ordering::Relaxed);
    let config = Config { election_timeout: opts.election_ms * 1000, heartbeat: (opts.election_ms * 1000 / 5).min(100_000), ..Config::default() };
    let last = log.last().map_or(base, |e| (e.index, e.term));
    let fresh = hard == HardState::default() && log.is_empty() && base.0 == 0;
    crate::waiting::load(&opts.dir);
    let clean = wal::take_clean(&opts.dir, last).unwrap_or_else(|e| die(&format!("the mark of the last stop: {}", e))) && !fresh;
    let mut node = if fresh {
        Node::new(opts.id, members.clone(), config, now(), seed)
    } else if clean {
        Node::restore_clean(opts.id, members.clone(), config, now(), seed, hard, base, log)
    } else {
        Node::restore(opts.id, members.clone(), config, now(), seed, hard, base, log)
    };
    let (before, on_disk) = wal::promise_at_start(&opts.dir, fresh);
    node.promised_before(before, on_disk);
    eprintln!(
        "nadb: node {} ({:?}) peers on {}, clients on {}, data in {} — {}",
        me.id, me.kind, me.peer_addr(), me.client_addr(), opts.dir.display(),
        if fresh { "fresh start".to_string() } else { format!("restored log base {} + {} entries, {}", base.0, node.last_index() - base.0, if clean { "stopped cleanly" } else { "recovering" }) }
    );

    let (ev_tx, ev_rx) = mpsc::sync_channel::<Ev>(65_536);
    let ask_tx = ev_tx.clone();
    // Peer messages have their own channel, read before anything else: in
    // the one shared channel heartbeats waited 117-191 ms behind SQL, client
    // and store events on a busy node, past the election timeout (150 ms then),
    // and a loaded cluster changed leader every few seconds.
    let (peer_tx, peer_rx) = mpsc::sync_channel::<PeerEvent>(65_536);

    // Disk thread.
    let (disk_tx, disk_rx) = mpsc::sync_channel::<DiskOp>(65_536);
    {
        let ev_tx = ev_tx.clone();
        needed("disk".into(), SMALL_STACK, move || disk_loop(wal, disk_rx, ev_tx));
    }

    answer_pool();
    let most = crate::limits::query_threads(QUERY_THREADS);
    let queries = (Arc::new(Line::of(most)), Arc::<Line>::default(), most);
    query_threads(most, &queries.0, Line::work);
    query_threads(2, &queries.1, Line::work);
    query_threads(2, &queries.0, Line::try_next);
    let querying = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let shelf = Arc::new(crate::own::Shelf::new(queries.0.clone(), querying.clone()));

    // Outbound peer threads.
    let keep = Arc::new(Keepalive {
        origin: start,
        routes: opts.cluster.iter().filter(|m| m.id != me.id).map(|m| (m.id, Arc::default())).collect(),
        heard: opts.cluster.iter().filter(|m| m.id != me.id).map(|m| (m.id, AtomicU64::new(0))).collect(),
        proven_new: opts.cluster.iter().filter(|m| m.id != me.id).map(|m| (m.id, std::sync::atomic::AtomicBool::new(false))).collect(),
        voters: opts.cluster.len(),
        ..Keepalive::default()
    });
    crate::links::watch(me.id, { let k = keep.clone(); move || k.since.elapsed().as_millis() as u64 }, { let k = keep.clone(); move || k.heard.iter().map(|(id, at)| (*id, at.load(Ordering::Relaxed))).collect() });
    let mut peers: BTreeMap<NodeId, SyncSender<Outgoing>> = BTreeMap::new();
    for m in opts.cluster.iter().filter(|m| m.id != me.id) {
        let (tx, rx) = mpsc::sync_channel::<Outgoing>(8_192);
        let (addr, my_id, to, keep) = (m.peer_addr(), me.id, m.id, keep.clone());
        let (deliver, wake) = (peer_tx.clone(), ev_tx.clone());
        needed(format!("out-{}", to), SMALL_STACK, move || outbound(addr, my_id, to, rx, keep, deliver, wake));
        peers.insert(m.id, tx);
    }

    // Listeners.
    let shared_catalog: SharedCatalog = std::sync::Arc::new(std::sync::Mutex::new((0, None)));
    {
        let (wake, ev_tx) = (ev_tx.clone(), peer_tx.clone());
        let l = TcpListener::bind((ip, me.peer_port)).unwrap_or_else(|e| die(&format!("bind peer port {}: {}", me.peer_port, e)));
        let ids: Vec<NodeId> = members.iter().map(|m| m.0).collect();
        needed("peer-listen".into(), SMALL_STACK, { let keep = keep.clone(); move || peer_listener(l, ev_tx, wake, ids, keep) });
    }
    let lock_table: Arc<crate::locks::Locks> = Default::default();
    {
        let ev_tx = ev_tx.clone();
        let l = TcpListener::bind((ip, me.client_port)).unwrap_or_else(|e| die(&format!("bind client port {}: {}", me.client_port, e)));
        let home = Home { ev: ev_tx, shared: shared_catalog.clone(), me: me.id, keep: keep.clone(), locks: lock_table.clone(), shelf: shelf.clone() };
        let _ = crate::direct::HOME.set((me.client_addr(), home.clone()));
        kept("client-listen", SMALL_STACK, move || client_listener(&l, &home));
    }
    // Recovery also runs if the owner came back without HTTP or its backup folder.
    let backups = crate::web_backup::Backups::new(me.id, opts.backup_dir.clone(), opts.ui.clone(), opts.cluster.clone());
    if let Some(addr) = &opts.http {
        let ev_tx = ev_tx.clone();
        let l = TcpListener::bind(addr.as_str()).unwrap_or_else(|e| die(&format!("bind http {}: {}", addr, e)));
        eprintln!("nadb: HTTP API on http{}://{}/api/status{}", if crate::tls::server().is_some() { "s" } else { "" }, addr, opts.ui.as_ref().map(|d| format!(", console files from {}", d.display())).unwrap_or_default());
        let door = Arc::new(crate::login::Door::new(opts.cluster.clone(), me.id, opts.http_origin.clone(), addr.clone(), backups));
        let ui = opts.ui.clone();
        {
            let door = door.clone();
            kept("http-accounts", SMALL_STACK * 2, move || door.keep_reading());
        }
        kept("http-listen", SMALL_STACK, move || crate::http::listen(&l, &ev_tx, ui.as_ref(), &door));
    }
    if let Some(addr) = &opts.mysql {
        let l = TcpListener::bind(addr).unwrap_or_else(|e| die(&format!("binding the MySQL port {}: {}", addr, e)));
        eprintln!("nadb: MySQL protocol on {}", addr);
        let (members, me_id) = (opts.cluster.clone(), me.id);
        crate::mysql::before_listening(&members, me_id);
        kept("mysql-listen", SMALL_STACK, move || crate::mysql::listen(&l, &members, me_id));
    }

    // Storage engine, with one background thread for its flushes and compactions.
    let mut store = Store::open(&opts.dir.join("store"), crate::order::options()).unwrap_or_else(|e| die(&format!("store: {}", e)));
    if me.kind == NodeKind::Data && store.checkpoint() < base.0 {
        die(&format!("the store has the rows up to {} only, and the log starts after index {}: what is between is gone. Nothing was changed, and this node does not start: keep its directory as it is (docs/02-write-path.md, 5)", store.checkpoint(), base.0));
    }
    if store.checkpoint() > 0 {
        eprintln!("nadb: store checkpoint at index {} ({} tables); replaying the log above it", store.checkpoint(), store.stats().tables);
    }
    let mut old_files = crate::steps::old_files(&store, opts.dir.join("store"));
    let (mut slim_files, mut slim_first) = (nadb_store::apart::Work::default(), true);
    // Two threads: flushes never wait behind a long compaction (a waiting
    // flush lets the live memtable grow without bound during a big load).
    let mut job_txs = Vec::new();
    // A third, in order, makes MANIFEST versions durable (never on the event loop).
    for name in ["store-flush", "store-compact", "store-manifest"] {
        // Unbounded: handing a job over must never block the event loop. With
        // 16 slots it did, for 393 ms at the end of a 9 M-row load (and one
        // election): every trivial level move queued a manifest while the
        // manifest thread synced and deleted replaced tables. The store now
        // keeps at most one job of each kind out, so nothing piles up.
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (ev_tx, dir) = (ev_tx.clone(), opts.dir.join("store"));
        needed(name.into(), 4 * SMALL_STACK, move || {
            crate::prio::background();
            while let Ok(job) = job_rx.recv() {
                if ev_tx.send(Ev::Store(job.run(&dir))).is_err() {
                    return;
                }
            }
        });
        job_txs.push(job_tx);
    }

    // Event loop.
    let mut web = crate::factor::Gate::default();
    let mut pending: BTreeMap<u64, crate::answer::Reply> = BTreeMap::new();
    let mut next_req: u64 = 1;
    let mut sql_queue = decisions::Queue::new();
    // Open transactions on this Peacekeeper (doc 10): their writes and the
    // shared state their writes read, checked again at COMMIT.
    let mut txs: HashMap<u64, Tx> = HashMap::new();
    // Small statements in a row that went past an INSERT of many rows.
    let mut ahead_of_bulk = 0;
    // When something else than an INSERT of many rows last came.
    let mut small_at: Option<Instant> = None;
    // How many INSERTs of many rows may be in flight beside small statements
    // (BULK_BESIDE_SMALL), if one was held back by that, how long the loop was
    // idle meanwhile, and since when that is counted.
    // (With a flush for each: more go into one.)
    let least_room = if opts.durability == Durability::Instant { 2 * BULK_BESIDE_SMALL } else { BULK_BESIDE_SMALL };
    let (mut bulk_room, mut held_back, mut idled, mut room_at) = (least_room, false, Duration::ZERO, Instant::now());
    let mut tx_dropped: HashMap<u64, String> = HashMap::new();
    // Auto-increment values handed out inside open transactions, per
    // counter key, so two transactions never take the same id.
    let mut ai_reserved: HashMap<Vec<u8>, u64> = HashMap::new();
    let mut last_tx_sweep = Instant::now();
    let mut last_wait_sweep = Instant::now();
    // Elections are logged with what this node had last heard, so a term
    // change can be explained afterwards (nothing recorded them before).
    let mut seen_term = 0u64;
    let mut last_wait_note = Instant::now() - Duration::from_secs(10);
    let mut peer_streak = 0u32;
    // Taken off its channel for the next turn.
    let mut peer_next: Option<PeerEvent> = None;
    // When a write last began.
    let mut wrote_at = Instant::now();
    let mut tick_deferred = false;
    let mut heard: BTreeMap<NodeId, Instant> = BTreeMap::new();
    // Who asked as one that crashed (waiting.rs).
    let mut crashed: BTreeMap<NodeId, Instant> = BTreeMap::new();
    let (mut told, mut went_on) = (crate::waiting::Told::default(), false);
    let mut copies = crate::copies::Copies::new(opts.election_ms);
    // SQL statements proposed and not yet confirmed (req, reply when confirmed,
    // reply channel), oldest first; and their batches, kept until applied so
    // the next INSERT's duplicate checks see them (pipelining, doc 08 §4b).
    // ALTERs being copied: the clients to answer, the step that is out, and
    // whether there may be any (not known on becoming the Peacekeeper).
    let mut altering: Vec<(String, crate::answer::Reply)> = Vec::new();
    let mut stepping: Option<std::sync::mpsc::Receiver<crate::answer::Answer>> = None;
    let (mut copying, mut next_step) = (true, Instant::now());
    nadb_sql::alter::CHUNKED.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut sql_inflight: std::collections::VecDeque<(u64, String, crate::answer::Reply)> = std::collections::VecDeque::new();
    let mut overlay = Overlay::default();
    let mut looked_for_spaces = false;
    let mut looker = crate::rules::Looker::default();
    let _ = crate::events::HOME.set((opts.cluster.clone(), me.id));
    let mut event_timer = crate::events::Timer::default();
    // The last entry a client was told of: a read sees at least that
    // (MAX: a new Peacekeeper, which must have applied all it holds).
    let mut acked = u64::MAX;
    // The clearing of dropped tables: the answer awaited, and when next.
    let mut sweeping: Option<std::sync::mpsc::Receiver<crate::answer::Answer>> = None;
    let mut next_sweep = Instant::now();
    // The committed suffix is already in the log. Keep one private
    // result at most, and no second queue of entries or decoded batches.
    let mut worker = large::Worker::new();
    let mut confirming = large::Confirmations::default();
    let mut window = large::Window::default();
    // Answers decided against the overlay with nothing of their own to write
    // (an error, an INSERT IGNORE that skipped every row): held until the
    // statement they read (by req) is confirmed, since it might never commit.
    let mut deferred: std::collections::VecDeque<(u64, crate::answer::Reply, String)> = std::collections::VecDeque::new();
    let mut sql_running: Option<Running> = None;
    // Writes that look for their rows on a thread while others go on, and
    // what was written meanwhile.
    let mut searching: Vec<Running> = Vec::new();
    // Statements of transactions that are done but for their many writes:
    // a thread puts those to the transaction's (`join`).
    let mut joining: Vec<Joining> = Vec::new();
    // Transactions with locks to join (rowlocks::Part), and how many
    // threads are at it.
    let (mut locks_to_join, mut lock_joins) = (std::collections::BTreeSet::<u64>::new(), 0usize);
    let mut recent = Recent::default();
    // Statements that wait for rows another transaction holds (rowlocks.rs),
    // and whether one may have ended since they were looked at.
    let mut waiting: Vec<Waiting> = Vec::new();
    let mut relook = false;
    let mut write_seq = 0u64;
    // Row counts run on their own threads over a frozen view (exact, at one version).
    let counting = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut loader = catalog::Loader::new(&shared_catalog);
    let mut prefetch = true;
    let mut catalog: Option<Catalog> = None;
    let mut install: Option<Install> = None;
    // A round to a majority for reads without a lease: when it began.
    let mut read_round = decisions::Round::default();
    // When statements last had to wait for this node itself (a large entry
    // to publish, a flush to catch up with): `proof_late`.
    let (mut shut, mut was_shut) = (0u64, false);
    // Console reads that wait for a round (Ev::Client, `current`).
    let mut console_held: Vec<Held> = Vec::new();
    let (mut lock_term, mut lock_sure) = (0u64, false);
    keep.lock_epoch.store(1, Ordering::Relaxed);
    let mut proving: Vec<Proving> = Vec::new();
    // The link each peer's messages come over now (PeerEvent::Link).
    let mut next_link_check = Instant::now();
    let mut links_now: BTreeMap<NodeId, u64> = BTreeMap::new();
    // The term in which reads without proof were last logged.
    let mut unproven_said = 0;
    // Core inputs held back while a snapshot install has the core paused.
    let mut held: std::collections::VecDeque<Ev> = std::collections::VecDeque::new();
    let mut released: std::collections::VecDeque<Ev> = std::collections::VecDeque::new();
    // Snapshots being sent, each from its own thread over a frozen view.
    let serving = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut last_compact = Instant::now();
    let mut temps = Temps::new();
    let mut next_tick = now();
    // One committed entry into the store (after a restart the core replays
    // from the start; the store already holds everything up to its
    // checkpoint, and after a snapshot install up to the snapshot).
    // The accounts of `catalog` are to be read again.
    let mut accounts_changed = false;
    // The last entry that changed a table or view. (After a start: one that
    // is not before it.)
    let mut tables_at = store.applied();
    APPLIED.store(tables_at, Ordering::Release);
    let mut terms = crate::rules::Terms::from(node.term_of(store.applied()));
    // Between validation and proposal, keep the next log slot for this
    // SQL statement. At most one client command can arrive per slice, so
    // even a maximum-sized entry holds at most 32 other proposals.
    let mut draft: Option<(nadb_core::Draft, Box<Running>, u64)> = None;
    let mut catchup = catchup::CatchUp::default();
    let mut held_proposals = std::collections::VecDeque::new();
    macro_rules! apply_one {
        ($entry:expr, $notes:expr) => {{
            let entry: Entry = $entry;
            let notes: Option<Batch> = $notes;
            let installed = notes.is_some();
            if installed || entry.index > store.applied() {
                shelf.clear();
                // (Another Peacekeeper: by its rules rows are written now.)
                if terms.apply(entry.term) {
                    if let Some(c) = catalog.as_mut() {
                        c.judged = None;
                    }
                    forget_catalog(&shared_catalog);
                }
                match entry.payload.as_deref() {
                    Some(p) if p.first() == Some(&Batch::TAG) => {
                        // An entry the leader proposed itself: its writes are
                        // at hand in the overlay, not decoded again.
                        let b = match notes.or_else(|| overlay.take(entry.index, entry.term)) {
                            Some(b) => b,
                            None => Batch::decode(p).unwrap_or_else(|e| die(&format!("log entry {}: {}", entry.index, e))),
                        };
                        let accounts = b.touches_accounts();
                        if accounts {
                            crate::factor::audit_changes(&b, catalog.as_ref());
                        }
                        let moved = b.moved_tables();
                        if b.touches_catalog() {
                            if b.only_accounts() {
                                accounts_changed = true;
                            } else if b.only_marks() {
                                if let Some(c) = catalog.as_mut() {
                                    c.judged = None;
                                }
                            } else {
                                catalog = None;
                            }
                            forget_catalog(&shared_catalog);
                        }
                        // (After the catalog has another number: `Typed::look`.)
                        if !moved.is_empty() {
                            crate::mysql::typed::moved(moved, entry.index);
                            tables_at = entry.index;
                        }
                        if !installed {
                            store.write_batch(entry.index, b.changes);
                        }
                        if accounts {
                            crate::accounts::changed();
                        }
                    }
                    Some(p) => {
                        if let Some((k, v)) = kv::decode(p) {
                            store.write(k, entry.index, v);
                        }
                    }
                    None => {}
                }
                if !installed {
                    store.set_applied(entry.index);
                }
                overlay.applied(entry.index);
                APPLIED.store(entry.index, Ordering::Release);
            }
        }};
    }
    let mut turn = Instant::now();
    let mut load = ahead::Load::default();
    let mut what = "idle";
    // What a slow turn waited for, and the statement that took longest in it.
    let mut sched = crate::sysinfo::Sched::new();
    let mut longest: Option<(Duration, String)> = None;
    // Time spent per loop step since start (busy turns only): where a load's
    // time goes, in STATUS as "loop".
    let mut spent: BTreeMap<&'static str, (u128, u64)> = BTreeMap::new();
    let stop = crate::check::on_stop();
    let mut hand = handover::HandOver::default();
    let mut stop_by = None;
    loop {
        if stop_by.is_none() && stop.load(Ordering::Relaxed) {
            // Spend no part of shutdown waiting for reads or a probe.
            // Revoke proofs before any release leaves this thread, just as
            // for a command. The ordinary stop gives senders 50 ms.
            let deadline = now() + 50_000;
            hand.stop(&mut released);
            keep.streams.publish(0, 0);
            keep.lease_until.store(0, Ordering::Release);
            keep.leader_term.store(0, Ordering::Release);
            shelf.clear();
            let was_leader = node.is_leader();
            let mut invited = None;
            for out in node.resign(now()) {
                if let Output::Send { to, msg } = out {
                    if let (Some(tx), true) = (peers.get(&to), keep.proven_new.get(&to).is_some_and(|n| n.load(Ordering::Acquire))) {
                        let offer = matches!(msg, Message::HandOver { .. });
                        if tx.try_send((Instant::now(), Frame::new(msg), 0)).is_ok() && offer {
                            invited = Some(to);
                        }
                    }
                }
            }
            if let Some(target) = invited {
                eprintln!("nadb: hand-over requested by stop signal, invited node {target} in term {}", node.term());
                // Use the existing send grace for votes and redirects.
                stop_by = Some(deadline);
            } else {
                if was_leader {
                    eprintln!("nadb: hand-over requested by stop signal skipped, no immediately ready successor, ordinary release");
                }
                std::thread::sleep(Duration::from_millis(50));
                stop_by = Some(0);
            }
        }
        if stop_by.is_some_and(|at| now() >= at) {
            // Everything this node said is with the disk thread by now, and
            // from here on it says nothing more.
            if install.is_none() && node.may_stop_clean() {
                let (done, synced) = mpsc::channel();
                send_disk(&disk_tx, DiskOp::Stop(done));
                if synced.recv().is_ok() {
                    wal::mark_clean(&opts.dir, (node.last_index(), node.last_term())).unwrap_or_else(|e| die(&format!("the mark of a clean stop: {}", e)));
                    eprintln!("nadb: stopped cleanly");
                }
            } else {
                eprintln!("nadb: stopped while catching up: it recovers at the next start");
            }
            std::process::exit(0);
        }
        let us = turn.elapsed().as_micros();
        if what != "idle" {
            let e = spent.entry(what).or_default();
            e.0 += us;
            e.1 += 1;
        }
        let ms = us / 1000;
        if ms >= 50 {
            let read = nadb_store::cpu::read_us() / 1000;
            let longest = longest.take().map(|(t, of)| format!(", longest statement: {} ({} ms)", of, t.as_millis())).unwrap_or_default();
            eprintln!("nadb: slow loop turn: {} ms, last step: {}{}; {}{} ms reading table files (an election can start after {} ms)", ms, what, longest, sched.since(), read, opts.election_ms);
        }
        let busy = what != "idle";
        let spent_us = if busy { us as u64 } else { 0 };
        turn = Instant::now();
        sched.mark();
        nadb_store::cpu::read_us();
        longest = None;
        what = "idle";
        let at = keep.since.elapsed().as_millis() as u64;
        keep.loop_ms.store(at, Ordering::Relaxed);
        if let Some(share) = load.turn(spent_us, at) {
            ahead::Load::tell(&shelf.loaded, share);
        }
        if busy {
            crate::metrics::turn(us as u64, at);
        }
        keep.leader_term.store(if node.role() == Role::Leader { node.term() } else { 0 }, Ordering::Relaxed);
        // (A deadline: one of an earlier turn is earlier, never wrong.)
        // A newly elected leader cannot serve before its first local
        // publication in this term. Existing streams retain the ordinary
        // lease checks on their frozen views.
        let proof = (node.is_leader() && terms.last == Some(node.term())).then(|| node.read_proof(now()));
        keep.lease_until.store(match proof {
            Some(nadb_core::ReadProof::Lease { until }) => until.saturating_add(start),
            _ => 0,
        }, Ordering::Relaxed);
        match proof {
            Some(nadb_core::ReadProof::Lease { until }) => keep.streams.publish(node.term(), until.saturating_add(start)),
            Some(nadb_core::ReadProof::Round) => keep.streams.publish(node.term(), 0),
            _ => keep.streams.publish(0, 0),
        }
        keep.as_before.store(matches!(proof, Some(nadb_core::ReadProof::AsBefore)), Ordering::Relaxed);
        // The generation of named locks ends when this node is no longer sure
        // it leads: the next one starts with none (P505).
        {
            let term_now = if node.role() == Role::Leader { node.term() } else { 0 };
            let sure = lock_gen(&keep) != 0;
            let lapsed = keep.lock_lapsed.swap(false, Ordering::Relaxed);
            if term_now != lock_term || (lock_sure && !sure) || lapsed && lock_sure {
                if lock_sure && term_now == lock_term && term_now != 0 {
                    LOCK_LAPSES.fetch_add(1, Ordering::Relaxed);
                }
                keep.lock_epoch.fetch_add(1, Ordering::Relaxed);
            }
            (lock_term, lock_sure) = (term_now, lock_gen(&keep) != 0);
            keep.lock_lapsed.store(false, Ordering::Relaxed);
        }
        crate::links::leads(node.leader_hint());
        // Entries left to apply: look for events, but do not sleep.
        catchup.update(&node, now());
        let behind = large::behind(&node, &store);
        let pressure = store.backlogged();
        // (Also the turn in which that ended.)
        let shut_now = behind || pressure || draft.is_some();
        if shut_now || was_shut {
            shut = now();
        }
        was_shut = shut_now;
        if !behind && !pressure {
            window = large::Window::default();
        }
        let ready = behind && !worker.busy() && !pressure;
        let wait = if draft.is_none() && !ready { next_tick.saturating_sub(now()) } else { 0 };
        let paused = matches!(install, Some(Install::Draining { .. } | Install::Committing));
        let ev = if let Some(ev) = (!paused).then(|| released.pop_front()).flatten() {
            Some(ev)
        } else if let Some(ev) = (peer_streak >= 64).then(|| ev_rx.try_recv().ok()).flatten() {
            // Peer messages first, but not forever: after 64 in a row, one
            // waiting other event (a client read, a finished store job), so
            // a steady stream of log entries cannot starve them.
            peer_streak = 0;
            Some(ev)
        } else if let Some(ev) = peer_next.take().or_else(|| peer_rx.try_recv().ok()) {
            peer_streak += 1;
            Some(Ev::Peer(ev))
        } else {
            peer_streak = 0;
            // A peer's message wakes it: a write waits for one on each side,
            // and each lay up to a millisecond until the next tick.
            keep.asleep.store(true, Ordering::SeqCst);
            let idle = Instant::now();
            let ev = peer_rx.try_recv().ok().map(Ev::Peer).or_else(|| match ev_rx.recv_timeout(Duration::from_micros(wait.max(1))) {
                Ok(Ev::Wake) => peer_rx.try_recv().ok().map(Ev::Peer),
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => die("event channel closed"),
            });
            keep.asleep.store(false, Ordering::SeqCst);
            if held_back {
                idled += idle.elapsed();
            }
            ev
        };
        // While an install has the core paused, its inputs wait.
        let ev = match ev {
            Some(ev @ (Ev::Peer(_) | Ev::Flushed { .. })) if paused => {
                held.push_back(ev);
                None
            }
            ev => ev,
        };
        let ev = ev.and_then(|e| hand.admit(e));
        let mut outs = Vec::new();
        if ev.is_some() {
            turn = Instant::now();
        }
        what = match &ev {
            Some(Ev::Wake) => "idle",
            Some(Ev::HandOver(..)) => "hand-over request",
            Some(Ev::Peer(PeerEvent::Message { .. } | PeerEvent::ReturnHeartbeat { .. })) => "peer message",
            Some(Ev::Peer(PeerEvent::Link { .. })) => "peer link",
            Some(Ev::Flushed { .. }) => "flush done",
            Some(Ev::Store(_)) => "store job done",
            Some(Ev::Sql { .. }) => "sql received",
            Some(Ev::FileSpace { .. }) => "file upload memory",
            Some(Ev::TxReads { .. }) => "transaction reads",
            Some(Ev::Closed { .. }) => "ending a connection",
            Some(Ev::Stopped) => "ending statements that wait",
            Some(Ev::Catalog) => "loading the catalog",
            Some(Ev::Wrote { .. }) => "rows of a write found",
            Some(Ev::Joined { .. }) => "a transaction's writes joined",
            Some(Ev::LocksJoined { .. }) => "a transaction's locks joined",
            Some(Ev::Client { .. }) => "client command",
            Some(Ev::SnapshotReq { .. }) => "snapshot request",
            Some(Ev::SnapFetched { .. }) => "snapshot fetched",
            Some(Ev::BaseInstalled { .. }) => "snapshot install",
            None => what,
        };
        match ev {
            Some(Ev::Peer(PeerEvent::Link { from, link, up })) => {
                if (up && keep.routes[&from].current(link)) || (!up && links_now.get(&from) == Some(&link)) {
                    if up {
                        links_now.insert(from, link);
                    } else {
                        links_now.remove(&from);
                    }
                    outs = node.step(now(), Input::LinkReset { peer: from });
                }
            }
            // A late message of a link that is no longer the peer's: as lost.
            Some(Ev::Peer(PeerEvent::Message { from, link, .. })) if links_now.get(&from) != Some(&link) => {}
            Some(Ev::Peer(PeerEvent::ReturnHeartbeat { from, pair, msg })) => {
                if links_now.get(&from) == Some(&pair.incoming)
                    && keep.routes[&from].accepts(pair, from, &node, &msg)
                {
                    heard.insert(from, Instant::now());
                    outs = node.step(now(), Input::Receive { from, msg });
                }
            }
            Some(Ev::Peer(PeerEvent::Message { from, mut msg, at, link })) => {
                keep.routes[&from].observe(link, &msg);
                heard.insert(from, Instant::now());
                if matches!(msg, Message::RecoveryProbe { nonce, .. } if nadb_core::still_recovers(nonce)) {
                    crashed.insert(from, Instant::now());
                }
                crate::room::heard(from);
                let waited = at.elapsed();
                if waited >= Duration::from_millis(100) && last_wait_note.elapsed() >= Duration::from_secs(1) {
                    last_wait_note = Instant::now();
                    eprintln!("nadb: a message from node {} waited {} ms for the loop", from, waited.as_millis());
                }
                if worker.busy() || pressure || behind {
                    window.limit(node.applied_index(), &mut msg);
                }
                outs = node.step(now(), Input::Receive { from, msg })
            }
            Some(Ev::Wake) => {}
            Some(Ev::HandOver(reply, caller)) => hand.start(&node, now(), !altering.is_empty(), reply, caller),
            Some(Ev::Flushed { seq }) => outs = node.step(now(), Input::FlushDone { seq }),
            Some(Ev::Store(done)) => {
                // (Else it would keep files that are to go.)
                shelf.clear();
                store.finish(done).unwrap_or_else(|e| die(&format!("store: {}", e)));
            }
            Some(Ev::SnapshotReq { tx, progress }) => {
                let at = node.durable_index().min(store.applied());
                let term = node.term_of(at);
                let refuse = if node.kind() != NodeKind::Data {
                    Some("a witness holds no data".to_string())
                } else if at == 0 || term.is_none() {
                    Some("nothing durable to send yet".to_string())
                } else if serving.load(std::sync::atomic::Ordering::SeqCst) >= 2 {
                    Some("busy sending snapshots".to_string())
                } else {
                    None
                };
                match refuse.map(Err).unwrap_or_else(|| store.view(at).map_err(|t| format!("state at {} is no longer kept (horizon {})", at, t.horizon))) {
                    Err(why) => {
                        let _ = tx.try_send(crate::snapshot::error(&why));
                    }
                    Ok(view) => {
                        eprintln!("nadb: sending a snapshot at index {}", at);
                        let term = term.unwrap();
                        if let Some(sent) = progress {
                            catchup.start(&node, &links_now, at, sent, now());
                        }
                        let slot = Slot::take(&serving);
                        // (Not started: the receiver sees its channel close and asks again.)
                        let started = nadb_store::threads::detached(thread::Builder::new().name("snapshot-send".into()), move || {
                            let _merging = nadb_store::merging();
                                crate::prio::background();
                                match crate::snapshot::send(view, term, &tx) {
                                    Ok(rows) => eprintln!("nadb: snapshot at index {} sent ({} rows)", at, rows),
                                    Err(()) => eprintln!("nadb: snapshot at index {}: the receiver went away", at),
                                }
                                drop(slot);
                            });
                        if let Err(e) = started {
                            no_thread("snapshot-send", &e);
                        }
                    }
                }
            }
            Some(Ev::SnapFetched { index, result }) => match result {
                Ok((at, term)) if node.wants_copy(at, term, store.applied()) => {
                    // (It works in the folder that is to go.)
                    store.cancel_stage();
                    old_files.stop();
                    slim_files.stop();
                    install = Some(Install::Draining { index: at, term });
                }
                Ok((at, _)) => {
                    eprintln!("nadb: snapshot at {} is no longer needed (applied {})", at, store.applied());
                    crate::snapshot::drop_copy(&opts.dir).unwrap_or_else(|e| die(&format!("dropping a snapshot copy: {}", e)));
                    install = None;
                    outs = node.step(now(), Input::SnapshotFailed { index });
                }
                Err(e) => {
                    eprintln!("nadb: snapshot fetch failed: {}", e);
                    install = None;
                    outs = node.step(now(), Input::SnapshotFailed { index });
                }
            },
            Some(Ev::BaseInstalled { index, term }) => {
                // The base is durable: the snapshot is ours. Swap the stores.
                crate::snapshot::swap(&opts.dir).unwrap_or_else(|e| die(&format!("snapshot swap: {}", e)));
                store = Store::open(&opts.dir.join("store"), crate::order::options()).unwrap_or_else(|e| die(&format!("store after snapshot: {}", e)));
                assert_eq!(store.checkpoint(), index, "installed store is not at the snapshot");
                old_files = crate::steps::old_files(&store, opts.dir.join("store"));
                slim_first = true;
                tables_at = index;
                terms = crate::rules::Terms::from(Some(term));
                crate::snapshot::settled(&opts.dir, false).unwrap_or_else(|e| die(&format!("after a snapshot: {}", e)));
                catalog = None;
                forget_catalog(&shared_catalog);
                crate::mysql::typed::moved_all(index);
                APPLIED.store(index, Ordering::Release);
                crate::accounts::changed();
                install = None;
                eprintln!("nadb: installed a snapshot at index {} (term {})", index, term);
                outs = node.step(now(), Input::SnapshotInstalled { index, term });
                released.extend(held.drain(..));
            }
            Some(Ev::Wrote { seq, done }) => {
                // (Another seq: the Peacekeeper changed meanwhile.)
                if let Some(r) = searching.iter_mut().chain(sql_running.as_mut()).find(|r| r.away == Some(seq)) {
                    r.back = Some(done);
                }
            }
            Some(Ev::Joined { seq, tx }) => if let Some(i) = joining.iter().position(|j| j.seq == seq) {
                let j = joining.swap_remove(i);
                // (Gone meanwhile: its connection ended, or it was idle.)
                let text = match (tx, txs.get_mut(&j.id)) {
                    (Some(mut tx), Some(t)) => {
                        tx.takes_over(t);
                        let (stale, written) = (tx.log.stale, tx.encoded);
                        *t = *tx;
                        if stale {
                            txs.remove(&j.id);
                            relook = true;
                            STALE.to_string()
                        } else {
                            tx_answer(j.result, j.insert, written)
                        }
                    }
                    _ => {
                        txs.remove(&j.id);
                        relook = true;
                        tx_lost(&mut tx_dropped, j.id)
                    }
                };
                // (As if it had been answered when it ran: `depends_on`.)
                let waits = j.depends_on.filter(|req| sql_inflight.iter().any(|f| f.0 <= *req));
                if j.failed {
                    fail_deferred(&mut [(0, j.reply, text)].into());
                } else if let Some(req) = waits {
                    deferred.push_back((req, j.reply, text));
                } else if node.role() == Role::Leader && !matches!(node.read_proof(now()), nadb_core::ReadProof::Round) {
                    let _ = j.reply.send(text);
                } else {
                    proving.push(Proving { reply: j.reply, text, came: now(), term: j.term, confirmed: None });
                }
            },
            Some(Ev::LocksJoined { tx, old, new }) => {
                lock_joins -= 1;
                // (It may have ended: then they go.)
                if let Some(t) = txs.get_mut(&tx) {
                    if new.is_some() {
                        locks_to_join.insert(tx);
                    }
                    t.locks.joined(&old, new);
                }
            }
            Some(Ev::FileSpace { bytes, reply }) => {
                // Serialize increases with the other transaction checks.
                // Dropping the sender refuses the request. A grant dropped
                // on either side of the channel releases the space.
                if tx_held(&txs) + bytes <= crate::answer::budget() {
                    FILE_BYTES.fetch_add(bytes, Ordering::Relaxed);
                    let _ = reply.send(FileSpace(bytes));
                }
            }
            Some(Ev::TxReads { tx, log, accepted }) => {
                if let Some(t) = txs.get_mut(&tx) {
                    t.log.absorb(log);
                }
                if txs.contains_key(&tx) && tx_held(&txs) > crate::answer::budget() {
                    // Its answer is sent: the transaction is rolled back and
                    // its next statement told why.
                    txs.remove(&tx);
                    if tx_dropped.len() > 10_000 {
                        tx_dropped.clear();
                    }
                    tx_dropped.insert(tx, tx_too_large());
                }
                if let Some(accepted) = accepted { let _ = accepted.send(txs.contains_key(&tx)); }
            }
            Some(Ev::Catalog) => {
                // (What is not applied yet and changes it is waited for.)
                if !overlay.touches_catalog() {
                    // (With the accounts of now: a change to them alone leaves
                    // the catalog in place, and the old rights were published
                    // as the new ones, until the next change.)
                    if loader.required(&mut catalog, &mut accounts_changed, &store, terms.last).unwrap_or_else(|e| die(&format!("catalog: {}", e))) {
                        publish_catalog(&shared_catalog, catalog.as_ref().unwrap());
                    }
                }
            }
            Some(Ev::Stopped) => waiting.retain(|w| {
                let on = !w.opts.stop.load(Ordering::Relaxed);
                if !on {
                    let _ = w.reply.send(stopped_json());
                }
                on
            }),
            Some(Ev::Closed { conn }) => {
                // Nobody can end them any more: their locks would stay.
                txs.retain(|_, t| t.conn != conn);
                waiting.retain(|w| w.opts.conn != conn);
                relook = true;
            }
            Some(Ev::Sql { db, text, stmt, prep, reply, tx }) => {
                match stmt {
                    Err(e) => {
                        let _ = reply.send(format!("{{\"ok\":false,\"error\":\"syntax\",\"detail\":\"{}\"}}", esc(&e)));
                    }
                    Ok(None) => {
                        let _ = reply.send("{\"ok\":true,\"note\":\"empty statement\"}".into());
                    }
                    Ok(Some(stmt)) => match stmt {
                        Stmt::Other(w) => {
                            // (Only what changes nothing may be passed over:
                            // TRUNCATE and DROP DATABASE answered ok here.)
                            let _ = reply.send(if crate::restore::passed_over(&w, &text) {
                                format!("{{\"ok\":true,\"ignored\":\"{}\"}}", esc(&w))
                            } else {
                                format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{} is not supported yet: nothing was done\"}}", esc(&w))
                            });
                        }
                        stmt => {
                            if node.role() != Role::Leader {
                                let _ = reply.send(not_leader_json(&node, &client_addr));
                            } else if sql_queue.len() >= 1024 {
                                let _ = reply.send("{\"ok\":false,\"error\":\"busy\"}".into());
                            } else {
                                if is_small(&stmt) {
                                    small_at = Some(Instant::now());
                                }
                                let mut tx = tx;
                                tx.came = now();
                                sql_queue.push_back((db, text, stmt, prep, reply, tx));
                            }
                        }
                    },
                }
            }
            Some(Ev::Client { line, reply, who, current }) => {
                let proof = node.read_proof(now());
                let present = current && matches!(parse_command(&line), Cmd::Tables | Cmd::Count(_) | Cmd::Rows { .. });
                if present && proof == nadb_core::ReadProof::AsBefore {
                    READS_UNPROVEN.fetch_add(1, Ordering::Relaxed);
                }
                match parse_command(&line) {
                    _ if present && node.role() != Role::Leader => {
                        let _ = reply.send(not_leader_json(&node, &client_addr));
                    }
                    // No lease: it waits for a round (below), as a SELECT does.
                    _ if present && (proof == nadb_core::ReadProof::Round || behind) => {
                        console_held.push(Held { line, reply, who, came: now(), confirmed: None });
                    }
                    cmd @ (Cmd::Write { .. } | Cmd::Web(_) | Cmd::Barrier | Cmd::Rebuild { .. })
                        if draft.is_some() || (node.is_leader() && behind && !matches!(cmd, Cmd::Rebuild { .. })) => {
                        if held_proposals.len() < 32 {
                            held_proposals.push_back(Ev::Client { line, reply, who, current });
                        } else {
                            let _ = reply.send("{\"ok\":false,\"error\":\"busy\"}".into());
                        }
                    }
                    Cmd::Write { op, level } => {
                        let payload = kv::encode(&op);
                        if payload.len() > crate::codec::MAX_ENTRY {
                            let _ = reply.send(entry_too_large(payload.len()));
                        } else if crate::room::low() && matches!(op, kv::Op::Put(..)) {
                            let _ = reply.send(denied(&Denied { code: 1021, text: crate::room::full() }));
                        } else {
                            let req = next_req;
                            next_req += 1;
                            pending.insert(req, reply);
                            outs = node.step(now(), Input::Write { req, payload, level });
                        }
                    }
                    Cmd::Web(op) => {
                        if terms.last != Some(node.term()) || !node.is_leader() {
                            let _ = reply.send(not_leader_json(&node, &client_addr));
                        } else {
                            match web.request(&op, &node, &store) {
                                Err(answer) => { let _ = reply.send(answer); }
                                Ok(payload) => {
                                    let req = next_req;
                                    next_req += 1;
                                    pending.insert(req, reply);
                                    outs = node.step(now(), Input::Write { req, payload, level: Durability::Instant });
                                    web.proposed(&node);
                                }
                            }
                        }
                    }
                    Cmd::Barrier => {
                        // An empty entry: its confirmation means every entry before
                        // it is settled for good (committed, or gone with an old term).
                        let req = next_req;
                        next_req += 1;
                        pending.insert(req, reply);
                        outs = node.step(now(), Input::Write { req, payload: Vec::new(), level: Durability::Default });
                    }
                    // A version this node's store has not reached yet (a
                    // follower applies in slices behind the commit) is not
                    // answered: absence there would be a false negative
                    // (review of 4017f1b).
                    Cmd::Get { at: Some(at), .. } | Cmd::Scan { at: Some(at), .. } if at > store.applied() => {
                        let _ = reply.send(format!(
                            "{{\"ok\":false,\"error\":\"retry\",\"detail\":\"this node has applied up to {}; ask again shortly or ask the Peacekeeper\",\"applied\":{}}}",
                            store.applied(),
                            store.applied()
                        ));
                    }
                    Cmd::Get { key, at } => {
                        let at = at.unwrap_or(store.applied());
                        let tail = format!("\"at\":{},\"node\":{},\"role\":\"{}\"", at, node.id(), role_name(&node));
                        // One buffer for the answer (review of da3d3ca: value, escaped
                        // copy and final string were three copies per GET).
                        let answer = move |ver: u64, v: Vec<u8>| {
                            let mut o = String::with_capacity(v.len() + tail.len() + 64);
                            o.push_str("{\"ok\":true,\"found\":true,\"value\":\"");
                            esc_into(&mut o, &String::from_utf8_lossy(&v));
                            drop(v);
                            o.push_str(&format!("\",\"version\":{},{}}}", ver, tail));
                            o
                        };
                        match store.get(key.as_bytes(), at) {
                            Ok(Some((ver, v))) => off_loop(v.len(), reply.clone(), move || answer(ver, v)),
                            Ok(None) => {
                                let _ = reply.send(format!("{{\"ok\":true,\"found\":false,\"at\":{},\"node\":{},\"role\":\"{}\"}}", at, node.id(), role_name(&node)));
                            }
                            Err(t) => {
                                let _ = reply.send(too_old(t.horizon));
                            }
                        }
                    }
                    Cmd::Scan { prefix, limit, at } => {
                        let at = at.unwrap_or(store.applied());
                        let end = prefix_end(prefix.as_bytes());
                        match store.scan(prefix.as_bytes(), end.as_deref(), at, limit) {
                            Ok(rows) => {
                                let bytes = rows.iter().map(|(k, _, v)| k.len() + v.len()).sum();
                                off_loop(bytes, reply.clone(), move || {
                                    let mut o = String::with_capacity(bytes + rows.len() * 24 + 64);
                                    o.push_str(&format!("{{\"ok\":true,\"at\":{},\"count\":{},\"rows\":[", at, rows.len()));
                                    for (i, (k, ver, v)) in rows.into_iter().enumerate() {
                                        if i > 0 {
                                            o.push(',');
                                        }
                                        o.push_str("[\"");
                                        esc_into(&mut o, &String::from_utf8_lossy(&k));
                                        o.push_str("\",\"");
                                        esc_into(&mut o, &String::from_utf8_lossy(&v));
                                        o.push_str(&format!("\",{}]", ver));
                                    }
                                    o.push_str("]}");
                                    o
                                });
                            }
                            Err(t) => {
                                let _ = reply.send(too_old(t.horizon));
                            }
                        }
                    }
                    Cmd::Tables => {
                        let rd = StoreReader { store: &store, at: store.applied() };
                        if catalog.is_none() {
                            catalog = Catalog::load(&rd).ok();
                        }
                        let _ = reply.send(match &catalog {
                            Some(c) => tables_json(c),
                            None => "{\"ok\":false,\"error\":\"catalog unreadable\"}".into(),
                        });
                    }
                    // For an account: on a thread, as its policies may pass
                    // over many rows.
                    cmd @ (Cmd::Rows { .. } | Cmd::Count(_)) if who.is_some() => {
                        // (The accounts too as they are now: nobody else
                        // reads them again on a node that does not lead.)
                        let at = store.applied();
                        let known = renew(&mut catalog, &mut accounts_changed, &StoreReader { store: &store, at }, terms.last).is_ok();
                        match (catalog.as_ref().filter(|_| known), store.view(at)) {
                            _ if counting.load(std::sync::atomic::Ordering::SeqCst) >= 4 => {
                                let _ = reply.send("{\"ok\":false,\"error\":\"busy\"}".into());
                            }
                            (Some(c), Ok(view)) => {
                                let (cat, who, slot) = (c.clone(), who.unwrap(), Slot::take(&counting));
                                on_thread("rows", reply, move |reply| {
                                    crate::prio::background();
                                    let _ = reply.send(slot.answer(|| read_as(&who, &cat, &ViewReader::new(view), at, cmd)));
                                });
                            }
                            (None, _) => {
                                let _ = reply.send("{\"ok\":false,\"error\":\"catalog unreadable\"}".into());
                            }
                            (_, Err(t)) => {
                                let _ = reply.send(too_old(t.horizon));
                            }
                        }
                    }
                    Cmd::Rows { table, limit, after } => {
                        let rd = StoreReader { store: &store, at: store.applied() };
                        if catalog.is_none() {
                            catalog = Catalog::load(&rd).ok();
                        }
                        let _ = reply.send(match catalog.as_ref().and_then(|c| c.get(&table)) {
                            // (HS256's secret signs tokens; nobody has logged in here.)
                            Some(t) if t.name == format!("{}.{}", nadb_sql::acl::SYSTEM_DB, nadb_sql::acl::TOKEN_MAPPINGS) => format!("{{\"ok\":false,\"error\":\"denied\",\"table\":\"{}\"}}", esc(&table)),
                            Some(t) => rows_json(t, &(0..t.shown().len()).collect::<Vec<_>>(), &rd, rd.at, limit, after),
                            None => format!("{{\"ok\":false,\"error\":\"no_table\",\"table\":\"{}\"}}", esc(&table)),
                        });
                    }
                    Cmd::Count(name) => {
                        let rd = StoreReader { store: &store, at: store.applied() };
                        if catalog.is_none() {
                            catalog = Catalog::load(&rd).ok();
                        }
                        let at = rd.at;
                        match catalog.as_ref().and_then(|c| c.get(&name)) {
                            Some(_) if counting.load(std::sync::atomic::Ordering::SeqCst) >= 4 => {
                                let _ = reply.send("{\"ok\":false,\"error\":\"busy\"}".into());
                            }
                            Some(t) => match store.view(at) {
                                // Counted on its own thread over a frozen view: a big
                                // table never holds up the loop (doc 07 §6).
                                Ok(view) => {
                                    let (from, end) = count_range(t);
                                    let slot = Slot::take(&counting);
                                    on_thread("count", reply, move |reply| {
                                            crate::prio::background();
                                            let t0 = Instant::now();
                                            let ans = slot.answer(|| {
                                                let rows = view.count_range(&from, &end);
                                                let ms = t0.elapsed().as_millis();
                                                format!("{{\"ok\":true,\"table\":\"{}\",\"rows\":{},\"at\":{},\"ms\":{}}}", esc(&name), rows, at, ms)
                                            });
                                            let _ = reply.send(ans);
                                        });
                                }
                                Err(t) => {
                                    let _ = reply.send(too_old(t.horizon));
                                }
                            },
                            None => {
                                let _ = reply.send(format!("{{\"ok\":false,\"error\":\"no_table\",\"table\":\"{}\"}}", esc(&name)));
                            }
                        }
                    }
                    Cmd::Checksum { table: name, cols } => {
                        // Content checksum (doc 08 §8): like COUNT, on its own
                        // thread over a frozen view, so the loop keeps beating.
                        let rd = StoreReader { store: &store, at: store.applied() };
                        if catalog.is_none() {
                            catalog = Catalog::load(&rd).ok();
                        }
                        let at = rd.at;
                        let def = catalog.as_ref().and_then(|c| c.get(&name)).cloned();
                        let picked: Option<Result<Vec<usize>, String>> =
                            def.as_ref().map(|t| cols.iter().map(|c| t.column(c).ok_or_else(|| c.clone())).collect());
                        match (def, picked) {
                            (None, _) | (_, None) => {
                                let _ = reply.send(format!("{{\"ok\":false,\"error\":\"no_table\",\"table\":\"{}\"}}", esc(&name)));
                            }
                            (_, Some(Err(c))) => {
                                let _ = reply.send(format!("{{\"ok\":false,\"error\":\"no_column\",\"column\":\"{}\"}}", esc(&c)));
                            }
                            _ if counting.load(std::sync::atomic::Ordering::SeqCst) >= 4 => {
                                let _ = reply.send("{\"ok\":false,\"error\":\"busy\"}".into());
                            }
                            (Some(t), Some(Ok(idx))) => match store.view(at) {
                                Ok(view) => {
                                    let slot = Slot::take(&counting);
                                    on_thread("checksum", reply, move |reply| {
                                            crate::prio::background();
                                            let _ = reply.send(slot.answer(|| checksum_json(&t, &idx, view, &name, at)));
                                        });
                                }
                                Err(e) => {
                                    let _ = reply.send(too_old(e.horizon));
                                }
                            },
                        }
                    }
                    Cmd::Status => {
                        // (proven: its commit is the cluster's now, as for a
                        // read; what a backup counts on, P482.)
                        let proven = node.role() == Role::Leader && !matches!(node.read_proof(now()), nadb_core::ReadProof::Round);
                        sched.publish();
                        crate::metrics::SENT_OFF_WAITING.store(sql_queue.iter().filter(|q| q.5.on_disk || q.5.long).count() as u64, Ordering::Relaxed);
                        crate::metrics::ON_THREADS.store(searching.len() as u64, Ordering::Relaxed);
                        crate::metrics::elections(node.elections(), now().saturating_sub(node.leader_since()));
                        let s = status_json(&node, &store, &client_addr, opts.http.as_deref(), &spent, &opts.dir, tx_held(&txs));
                        let _ = reply.send(s.replacen("{\"ok\":true,", &format!("{{\"ok\":true,\"proven\":{},{},", proven, copies.json(now(), &crate::copies::View::of(&node))), 1));
                    }
                    Cmd::Rebuild { id, start } => {
                        if node.is_leader() && node.rebuild_ready(id, start).is_none() {
                            eprintln!("nadb: node {id} has no data and asks for a copy; nothing it confirmed before counts any more");
                        }
                        outs = node.step(now(), Input::Rebuild { node: id, start });
                        let at = node.durable_index();
                        let (ready, barrier) = node.rebuild_ready(id, start).unwrap_or((false, 0));
                        let _ = reply.send(format!(
                            "{{\"ok\":true,\"start\":{start},\"term\":{},\"ready\":{ready},\"barrier\":{barrier},\"durable\":{at},\"durable_term\":{}}}",
                            node.term(),
                            node.term_of(at).unwrap_or(0)
                        ));
                    }
                    Cmd::GoOn(a) => {
                        let me = crate::goon::Line { id: node.id(), crashed: node.is_recovering(), start: crate::goon::start(), term: node.term(), last: (node.last_term(), node.last_index()) };
                        let up: Vec<NodeId> = heard.iter().filter(|(_, t)| t.elapsed() < Duration::from_secs(2)).map(|(i, _)| *i).collect();
                        let led = node.is_leader() || crate::mysql::LED.quiet() < crate::mysql::ALONE_AFTER;
                        let _ = reply.send(match crate::goon::allowed(&a, &me, &members, led, &up) {
                            Ok(best) => {
                                if a.really {
                                    crate::goon::log(&a, &members);
                                    outs = node.step(now(), Input::GoOn { best });
                                }
                                "{\"ok\":true}".into()
                            }
                            Err(why) => format!("{{\"ok\":false,\"error\":\"{}\"}}", esc(&why)),
                        });
                    }
                    Cmd::Bad(why) => {
                        let _ = reply.send(format!("{{\"ok\":false,\"error\":\"{}\"}}", esc(&why)));
                    }
                }
            }
            None => {}
        }
        // Those that waited for a transaction that has ended run again, each
        // before others that want the same rows.
        if !hand.holding() && relook && !waiting.is_empty() && !sql_queue.iter().any(|q| q.5.woken) && !searching.iter().chain(&sql_running).any(|r| r.opts.woken) {
            relook = false;
            let mut go: Vec<Waiting> = Vec::new();
            for w in std::mem::take(&mut waiting) {
                if w.altering || w.behind.iter().any(|b| txs.contains_key(b)) {
                    waiting.push(w);
                    continue;
                }
                let behind = blockers(&txs, &w.want, w.opts.tx);
                if !behind.is_empty() || go.iter().any(|g| g.want.clash(&w.want)) {
                    waiting.push(Waiting { behind, ..w });
                } else {
                    go.push(w);
                }
            }
            relook |= !go.is_empty();
            for w in go.into_iter().rev() {
                sql_queue.push_front((w.db, w.text, w.stmt, None, w.reply, SqlOpts { woken: true, ..w.opts }));
            }
        }
        // SQL writes run one at a time on the Peacekeeper, against a fully
        // applied log, so each statement sees every earlier one (doc 08 §4).
        if node.role() != Role::Leader {
            // Revoke the published proofs before any HandOver can leave.
            keep.streams.publish(0, 0);
            keep.lease_until.store(0, Ordering::Release);
            shelf.clear();
            recent.clear();
            if let Some((_, r, _)) = draft.take() {
                // Nothing was appended. The next leader may reuse the slot.
                let _ = r.reply.send(not_leader_json(&node, &client_addr));
                let _ = nadb_store::threads::detached(thread::Builder::new().name("free".into()), move || drop(r));
            }
            for j in joining.drain(..) {
                let _ = j.reply.send(not_leader_json(&node, &client_addr)); // its transaction goes with the others
            }
            for r in searching.drain(..).chain(sql_running.take()) {
                let _ = r.reply.send(not_leader_json(&node, &client_addr)); // never proposed: safe to retry
            }
            decisions::refuse_sql(&node, &client_addr, &mut sql_queue);
            for w in waiting.drain(..) {
                let _ = w.reply.send(not_leader_json(&node, &client_addr));
            }
            decisions::lost(&node, &client_addr, &mut proving, &mut console_held);
            // Open transactions lived on this node's turn as Peacekeeper.
            txs.clear();
            ai_reserved.clear();
            overlay.clear();
            acked = u64::MAX;
            fail_deferred(&mut deferred);
            // (The next Peacekeeper goes on with them.)
            for (_, reply) in altering.drain(..) {
                let _ = reply.send("{\"ok\":false,\"error\":\"indeterminate\",\"detail\":\"leadership changed while the table was altered; the ALTER goes on, look at the table before you run it again\"}".into());
            }
            // Keep a private copy ready. A speculative failure only stops
            // prefetch. A caller that needs the catalog will ask again.
            if prefetch && node.kind() == NodeKind::Data && store.applied() != 0 && !behind && install.is_none() {
                prefetch = loader.ready(&mut catalog, &mut accounts_changed, &store, terms.last).is_ok();
            }
            (stepping, copying) = (None, true);
        } else if let Some((mut bytes, r, req)) = draft.take() {
            what = "checksumming a log entry";
            if bytes.advance() {
                outs.extend(node.write_draft(now(), req, bytes, opts.durability));
                let ok = outcome_json(&r.out, Some(node.last_index()));
                sql_inflight.push_back((req, ok, r.reply));
                overlay.push(node.last_index(), node.term(), r.opts.conn, r.batch);
                if !searching.is_empty() {
                    overlay.since(node.last_index() - 1).for_each(|(i, keys)| recent.note(i, keys));
                }
            } else {
                draft = Some((bytes, r, req));
            }
        } else if !node.handing_over() && !store.backlogged() && !node.is_recovering() && !behind {
            if acked == u64::MAX {
                acked = node.last_index();
            }
            // The rows of dropped tables, some at a time, in line with the
            // other writes: again at once while there are more.
            if let Some(ans) = sweeping.as_ref().map(|s| s.try_recv()) {
                match ans {
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    ans => {
                        sweeping = None;
                        let more = ans.is_ok_and(|a| crate::field(a.as_str(), "affected").is_some_and(|n| n != "0"));
                        next_sweep = Instant::now() + Duration::from_millis(if more { 20 } else { 1_000 });
                    }
                }
            } else if !hand.holding() && Instant::now() >= next_sweep && sql_queue.len() < 1024 {
                let (reply, back) = crate::answer::channel();
                sql_queue.push_back(("main".into(), String::new(), Stmt::Sweep, None, reply, SqlOpts { conn: u64::MAX, ..Default::default() }));
                sweeping = Some(back);
            }
            // ALTERs that copy their tables go on, a piece at a time, beside
            // the other writes (nadb_sql::alter; also those another
            // Peacekeeper began). Writes to such a table wait.
            if let Some(ans) = stepping.as_ref().map(|s| s.try_recv()) {
                match ans {
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    ans => {
                        stepping = None;
                        let ans = ans.ok().filter(|a| a.as_str().starts_with("{\"ok\":true"));
                        let more = ans.as_ref().is_some_and(|a| crate::field(a.as_str(), "affected").is_some_and(|n| n != "0"));
                        next_step = Instant::now() + Duration::from_millis(if more { 0 } else { 1_000 });
                        if ans.is_some() && !more {
                            copying = false;
                        }
                        if !more || ans.is_some_and(|a| crate::field(a.as_str(), "note").is_some()) {
                            // One has ended.
                            waiting.iter_mut().for_each(|w| w.altering = false);
                            relook = true;
                        }
                    }
                }
            } else if !hand.holding() && copying && !crate::room::low() && Instant::now() >= next_step && sql_queue.len() < 1024 {
                let (reply, back) = crate::answer::channel();
                sql_queue.push_back(("main".into(), String::new(), Stmt::AlterStep, None, reply, SqlOpts { conn: u64::MAX - 1, ..Default::default() }));
                stepping = Some(back);
            }
            // While small statements come, all that wait are taken in at every
            // turn: other nodes' messages go first, and behind hundreds of
            // confirmations, each with rows to apply, a statement waited 100 ms
            // to be seen at all (P270). (Not for INSERTs of many rows alone:
            // those are 10 % slower with it.)
            let small_ones = small_at.is_some_and(|t| t.elapsed() < SMALL_ONES);
            while !hand.holding() && small_ones && released.is_empty() && sql_queue.len() < 1024 {
                match ev_rx.try_recv() {
                    Ok(Ev::Sql { db, text, stmt: Ok(Some(stmt)), prep, reply, tx }) if !matches!(stmt, Stmt::Other(_)) => {
                        if is_small(&stmt) {
                            small_at = Some(Instant::now());
                        }
                        let mut tx = tx;
                        tx.came = now();
                        sql_queue.push_back((db, text, stmt, prep, reply, tx))
                    }
                    Ok(other) => released.push_back(other),
                    Err(_) => break,
                }
            }
            // Leave reads queued and the write gate closed until the
            // catalog of the applied state is ready, including its rights.
            let applied = decisions::caught_up(store.applied(), acked, &overlay)
                && loader.required(&mut catalog, &mut accounts_changed, &store, terms.last).unwrap_or_else(|e| die(&format!("catalog: {}", e)));
            if applied {
                publish_catalog(&shared_catalog, catalog.as_ref().unwrap());
                if !looked_for_spaces {
                    looked_for_spaces = true;
                    if let (Ok(view), Some(cat)) = (store.view(store.applied()), &catalog) {
                        look_for_spaces(view, cat, opts.dir.join(SPACES_LOOKED));
                    }
                }
                // (Once an entry of its own term is applied: what came before
                // it is known then.)
                if node.role() == Role::Leader && terms.last == Some(node.term()) {
                    if sql_queue.len() < 1024 {
                        let next = looker.turn(catalog.as_ref().unwrap(), node.term(), terms.before, || store.view(store.applied()).ok());
                        if let Some((stmt, reply)) = next {
                            sql_queue.push_back(("main".into(), String::new(), stmt, None, reply, SqlOpts { conn: u64::MAX - 2, ..Default::default() }));
                        }
                        // (Scheduled events: only a claim of the moment is
                        // put in line here, the body runs on a thread.)
                        if !hand.holding() {
                            if let Some((stmt, reply)) = event_timer.turn(catalog.as_ref().unwrap(), (wall_us() / 1_000_000) as i64) {
                                sql_queue.push_back(("main".into(), String::new(), stmt, None, reply, SqlOpts { conn: u64::MAX - 3, ..Default::default() }));
                            }
                        }
                    }
                } else {
                    event_timer.stop();
                    looker.stop();
                }
            }
            // Reads (SELECT, SHOW) run on their own threads over a frozen
            // view while the loop goes on: past the writes that wait, seeing
            // all that anyone was told of, but not past an earlier statement
            // of their own connection.
            // Proof of leadership for reads (docs/16-read-lease.md): a round to
            // a majority confirms the reads that came before it began; one
            // without an answer is begun again each heartbeat, and a read
            // that waits too long is given up, never answered from here.
            // A change of role or term ends every round and confirmation.
            let leading = (node.role() == Role::Leader).then(|| node.term());
            read_round.finish(leading, &mut sql_queue, &mut console_held, &mut proving, |began, term| {
                node.confirmed(began).then(|| {
                    keep.streams.confirmed(term, start.saturating_add(began));
                    node.commit_index()
                })
            });
            let limit = read_round_limit(opts.election_ms);
            decisions::Gate { node: &node, client_addr: &client_addr, shut, limit }
                .release(&mut proving, &mut console_held, &mut released, store.applied(), now);
            if (keep.streams.requested() || console_held.iter().any(|h| h.confirmed.is_none()) || proving.iter().any(|p| p.confirmed.is_none())) && leading.is_some() {
                let t = now();
                if read_round.ask(t, node.term(), opts.election_ms) {
                    outs.extend(node.round(t));
                }
            }
            decisions::Gate { node: &node, client_addr: &client_addr, shut, limit }.expire(&mut sql_queue, now);
            while applied {
                let proof = node.read_proof(now());
                let before = sql_running.iter().chain(&searching).map(|r| r.opts.conn)
                    .chain(joining.iter().map(|j| j.conn)).collect();
                let t = now();
                let (next, waits) = decisions::next_read(&mut sql_queue, &overlay, before, proof, t);
                if waits && node.role() == Role::Leader {
                    if read_round.ask(t, node.term(), opts.election_ms) {
                        outs.extend(node.round(t));
                    }
                }
                let Some(i) = next else { break };
                let (db, text, stmt, _prep, reply, mut opts) = sql_queue.remove(i).unwrap();
                if opts.last {
                    let _ = reply.send(format!("{{\"ok\":true,\"tables_at\":{}}}", tables_at));
                    continue;
                }
                if let Some(moved) = opts.moved(tables_at) {
                    let _ = reply.send(moved);
                    continue;
                }
                begin_with(&mut txs, &opts, &shared_catalog);
                let tx = opts.tx;
                // In a transaction a read sees the transaction's own writes.
                let tx_batch = match tx {
                    None => None,
                    Some(id) => match txs.get_mut(&id) {
                        Some(t) => {
                            t.used = Instant::now();
                            Some(t.batch.clone())
                        }
                        None => {
                            let _ = reply.send(tx_lost(&mut tx_dropped, id));
                            continue;
                        }
                    },
                };
                let ahead = querying.load(std::sync::atomic::Ordering::SeqCst);
                if ahead >= QUERY_THREADS + QUERIES_WAITING {
                    let _ = reply.send(format!("{{\"ok\":false,\"error\":\"busy\",\"detail\":\"{} queries are waiting; try again\"}}", QUERIES_WAITING));
                    continue;
                }
                let Ok(view) = store.view(store.applied()) else {
                    let _ = reply.send("{\"ok\":false,\"error\":\"busy\"}".into());
                    continue;
                };
                // The proof that counts, after the view: a loop that stood
                // still between the two would have taken an old one.
                if let Some(proof) = decisions::after_view(&mut opts, &node, store.applied(), now) {
                    match proof {
                        nadb_core::ReadProof::Lease { .. } => {}
                        nadb_core::ReadProof::AsBefore => {
                            READS_UNPROVEN.fetch_add(1, Ordering::Relaxed);
                            if unproven_said != node.term() {
                                unproven_said = node.term();
                                eprintln!("nadb: reads without proof of leadership in term {}: voters of a version before the read lease (an upgrade); they are as safe as before it, no more", node.term());
                            }
                        }
                        nadb_core::ReadProof::Round => {
                            drop(view);
                            sql_queue.insert(i, (db, text, stmt, _prep, reply, opts));
                            break;
                        }
                    }
                }
                // What proved it, for @@nadb_node and @@nadb_term: the round of
                // that term, or a lease that holds now, after the view. Not
                // known (voters of an older version): they are NULL.
                let proven = opts.confirmed.map(|(term, _)| term).or_else(|| matches!(node.read_proof(now()), nadb_core::ReadProof::Lease { .. }).then(|| node.term())).map(|term| (node.id() as u64, term));
                // (Published above: shared, not a copy per read.)
                let (gen, now_cat) = match &*shared_catalog.lock().unwrap_or_else(|p| p.into_inner()) {
                    (g, c) => (*g, c.clone().unwrap_or_default()),
                };
                // The next ones may go without this loop (own.rs).
                if let (None, Some((_, term)), true) = (&opts.confirmed, proven, reply.local() && matches!(stmt, Stmt::Select(_)) && now_cat.unfinished.is_none() && shelf.take().is_none()) {
                    shelf.put(crate::own::Ready { since: Instant::now(), view: view.clone(), cat: now_cat.clone(), gen, tables_at, term, limit });
                }
                let cat = now_cat.clone();
                let (level, later) = tx.and_then(|id| txs.get(&id)).map(|t| (t.level, (t.level == Isolation::RepeatableRead && t.snap.is_some()).then(|| t.later.clone()))).unwrap_or_default();
                // CHECKSUM reads rows in the same transaction as SELECT.
                let checksum = matches!(&stmt, Stmt::Show(nadb_sql::ast::Show::Upkeep(op, _)) if op.checksum());
                let reads_rows = checksum || matches!(stmt, Stmt::Select(_));
                let (view, cat) = match tx.and_then(|id| txs.get_mut(&id)).filter(|_| reads_rows) {
                    Some(t) => t.reads_from(view, cat, &StoreReader { store: &store, at: store.applied() }),
                    None => (view, cat),
                };
                // (Its accounts, policies and functions are those of now all the same.)
                let earlier = !std::sync::Arc::ptr_eq(&cat, &now_cat);
                let (then, cat) = if earlier { let c = Catalog { acl: now_cat.acl.clone(), functions: now_cat.functions.clone(), ..(*cat).clone() }; (Some(cat), std::sync::Arc::new(c)) } else { (None, cat) };
                let cat = match with_temporary(&mut temps, cat, &now_cat, &StoreReader { store: &store, at: store.applied() }, &opts, &db) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = reply.send(statement_error(&e));
                        continue;
                    }
                };
                if let Some(t) = tx.and_then(|id| txs.get_mut(&id)) {
                    t.views.extend(nadb_sql::query::explain::views_used(&stmt, &cat, &opts.session(&db)));
                }
                if let Some(no) = refused(&stmt, &cat) {
                    let _ = reply.send(no);
                    continue;
                }
                // A read of a few rows by key does not wait behind long ones, nor
                // does one of the accounts (a MySQL connection makes them
                // before a statement: inserts waited seconds for them).
                let short = ahead >= queries.2 && matches!(&stmt, Stmt::Select(sel) if looked(false, || nadb_sql::query::is_point_read(sel, &cat, &opts.session(&db))));
                // Any other SELECT is tried first beside the long ones (quick.rs),
                // but not where a transaction logs what it reads, nor over its
                // own writes.
                let plain = !earlier && level != Isolation::Serializable && tx_batch.as_ref().is_none_or(|b| b.changes.is_empty());
                let quick = ahead >= queries.2 && !short && plain && matches!(stmt, Stmt::Select(_));
                // A connection of this node waits for it: while not many run,
                // its own thread tries it, and no other one is woken twice.
                let here = if ahead < queries.2 && plain && !opts.tried && reply.local() && opts.console.is_none() && matches!(stmt, Stmt::Select(_)) { queries.0.enter(&text) } else { None };
                let to = here.is_some().then(|| reply.clone());
                let (own_thread, rows, known) = (here.is_some(), here.as_ref().map_or(crate::quick::ROWS, |h| h.rows), here.as_ref().is_some_and(|h| h.known));
                let slot = Slot::take(&querying);
                let wall = wall_us();
                let seed = random_seed();
                let mut ctx = Ctx::new(wall, seed);
                let back = ev_tx.clone();
                let asked = Instant::now();
                // max_execution_time: a SELECT's reads end then.
                let due = match &opts.console {
                    Some(job) => Some(asked + job.remaining()),
                    None => opts.due.filter(|_| matches!(stmt, Stmt::Select(_)))
                        .and_then(|d| opts.received.unwrap_or(asked).checked_add(d)),
                };
                let stream = proven.filter(|_| opts.stream && matches!(stmt, Stmt::Select(_)) && !short)
                    .and_then(|(_, term)| crate::stream::Control::admit(keep.streams.clone(), term, limit, tx, due, view.pins(), opts.stop.clone(), (queries.2 / 2).max(1)));
                let long_read = stream.is_some();
                ctx.more.due = due;
                // SLEEP and BENCHMARK: as long as the client waits.
                let stop = opts.stop.clone();
                ctx.more.pause = Some(std::sync::Arc::new(move |d: Duration| {
                    if due.is_some_and(|e| Instant::now() >= e) {
                        return Err(nadb_store::cpu::TIMED_OUT.into());
                    }
                    if d.is_zero() {
                        nadb_store::cpu::rows(64);
                    } else {
                        let start = Instant::now();
                        let wait = due.map_or(d, |e| d.min(e.saturating_duration_since(start)));
                        nadb_store::cpu::blocking(|| {
                            while !stop.load(Ordering::Relaxed) && start.elapsed() < wait {
                                std::thread::sleep(wait.saturating_sub(start.elapsed()).min(Duration::from_millis(100)));
                            }
                        });
                    }
                    if stop.load(Ordering::Relaxed) {
                        return Err(nadb_store::cpu::STOPPED.into());
                    }
                    if due.is_none_or(|e| Instant::now() < e) { Ok(()) } else { Err(nadb_store::cpu::TIMED_OUT.into()) }
                }));
                let work = move |only_try: bool| -> Option<crate::quick::Left> {
                    let mut lost = Duration::ZERO;
                    if only_try {
                        let first = TryRead { stmt: &stmt, opts: &mut opts, db: &db, view: &view, cat: &cat, acl: &now_cat.acl, gen, proven, asked, due, wall, seed, stream: stream.as_ref(), reply: &reply, plan: !own_thread || rows > crate::quick::ROWS, rows };
                        match first.run() {
                            Ok(()) => return None,
                            Err(took) => lost = took,
                        }
                    }
                    let whole = move || {
                        if let Some(t) = &opts.tally {
                            t.line_us.fetch_add(asked.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                        }
                        // (Its client has stopped waiting for the answer.)
                        if opts.stop.load(Ordering::Relaxed) {
                            let _ = reply.send(stopped_json());
                            return;
                        }
                        // A long query runs on CPU shared with the others.
                        let _cpu = nadb_store::cpu::Share::join();
                        let _stop = nadb_store::cpu::stop_by(Some(opts.stop.clone()));
                        let _tally = nadb_store::cpu::tally_by(opts.tally.clone());
                        let _due = nadb_store::cpu::due_by(due);
                        let _buffers = opts.console.as_ref().map(|_| {
                            // Do not install a wait callback even for a stored expression.
                            ctx.more.pause = None;
                            nadb_sql::query::console::limit_buffers(crate::console_sql::BYTES)
                        });
                        ctx.more.stop = Some(opts.stop.clone());
                        let t0 = Instant::now();
                        let at = view.at;
                        // (By the accounts of now, also for a transaction
                        // that reads an earlier moment.)
                        let gen = Some(gen).filter(|_| then.is_none());
                        let may = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            opts.check(&stmt, &cat, &now_cat.acl, gen, &db)?;
                            if let Stmt::Use(name) = &stmt {
                                // (As up to 0.1.5 unless all of them keep names.)
                                if !now_cat.database_exists(name) && crate::voters::all() {
                                    return Err(Denied { code: 1049, text: format!("Unknown database '{}'", name) });
                                }
                            }
                            let s = opts.session(&db);
                            if opts.console.is_some() {
                                nadb_sql::query::console::check_views(&stmt, &cat, &s).map_err(|text| Denied { code: 1235, text })?;
                            }
                            match (&then, &stmt, &s.access) {
                                (Some(then), Stmt::Select(sel), Some(a)) => nadb_sql::access::same_things(sel, then, &now_cat, &cat, &s, a),
                                _ => Ok(()),
                            }
                        }));
                        match may.unwrap_or_else(|p| Err(Denied { code: 1105, text: panic_detail(p) })) {
                            Ok(()) if !matches!(stmt, Stmt::Use(_)) => {}
                            may => {
                                let _ = reply.send(may.map_or_else(|d| denied(&d), |_| {
                                    let Stmt::Use(name) = &stmt else { unreachable!() };
                                    let database_collation = Some(now_cat.database(name).collation);
                                    outcome_json(&exec::Outcome { database_collation, ..Default::default() }, None)
                                }));
                                return;
                            }
                        }
                        let mut session = opts.session(&db);
                        let vr = ViewReader::new(view);
                        let none = HashMap::new();
                        let tb: std::sync::Arc<Batch> = tx_batch.unwrap_or_default();
                        // In a SERIALIZABLE transaction every read is checked again at
                        // COMMIT: a value read then written back stays right.
                        let logged = tx.is_some() && level == Isolation::Serializable;
                        let report = tx.filter(|_| logged && long_read).map(|id| (id, back.clone()));
                        let log = std::cell::RefCell::new(TxLog { report, since: at, ..TxLog::default() });
                        let moved = later.filter(|_| reads_rows && !tb.is_empty()).map(|l| l.lock().unwrap_or_else(|p| p.into_inner()).seen_from(&vr, &tb, &cat)).unwrap_or_default();
                        // (REPEATABLE READ after a write of its own: its rows may be
                        // newer than the moment it reads the others from.)
                        session.served = nadb_sql::session::Served { proven, applied: (level != Isolation::RepeatableRead || tb.is_empty()).then_some(at) };
                        let cat = moved.catalog(cat);
                        let then = TxReader { base: &vr, batch: &moved.entries, reserved: &none, log: None };
                        let rd = TxReader { base: if moved.entries.is_empty() { &vr } else { &then }, batch: &tb, reserved: &none, log: (logged && (checksum || !matches!(stmt, Stmt::Show(_)))).then_some(&log) };
                        let mut out = stream.map(|c| crate::stream::Output::new(reply.clone(), c, at));
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &stmt {
                            Stmt::Select(sel) if out.is_some() => nadb_sql::query::stream::select_to(sel, &cat, &rd, &mut ctx, &session, out.as_mut().unwrap()),
                            Stmt::Select(sel) => nadb_sql::query::select_limited(sel, &cat, &rd, &mut ctx, &session),
                            Stmt::Show(nadb_sql::ast::Show::Explain { stmt, refused }) => {
                                // Plan with the same reader restrictions as a SELECT.
                                // No planner lookup belongs in the COMMIT read set.
                                let scratch = std::cell::RefCell::default();
                                let plan = TxReader { log: logged.then_some(&scratch), ..rd };
                                nadb_sql::query::explain::explain(stmt, refused.as_deref(), &cat, &plan, &mut ctx, &session)
                            }
                            Stmt::Show(nadb_sql::ast::Show::Upkeep(op, tables)) => nadb_sql::upkeep::run(*op, tables, &cat, &rd, &mut ctx, &session),
                            Stmt::Show(sh) => nadb_sql::query::show_with_context(sh, &cat, &rd, &session, &mut ctx).map(|mut r| {
                                // (A list that MySQL SELECTs: sql_select_limit cuts it too.)
                                if !matches!(sh, nadb_sql::ast::Show::CreateTable(_) | nadb_sql::ast::Show::CreateView(_) | nadb_sql::ast::Show::CreateTrigger(_) | nadb_sql::ast::Show::CreateEvent(_) | nadb_sql::ast::Show::CreateProcedure(_) | nadb_sql::ast::Show::CreateFunction(_) | nadb_sql::ast::Show::ProcedureCode(_) | nadb_sql::ast::Show::CreateDatabase { .. }) {
                                    r.rows.truncate(session.select_limit.map_or(usize::MAX, |n| n as usize));
                                }
                                r
                            }),
                            _ => unreachable!(),
                        }))
                        .unwrap_or_else(|p| Err(panic_detail(p)));
                        drop(rd);
                        if let Some(id) = tx.filter(|_| logged) {
                            let mut log = log.into_inner();
                            if long_read {
                                log.deliver();
                                if log.overflow {
                                    if let Some(out) = out.filter(|o| o.started()) {
                                        out.abort(tx_too_large());
                                    } else {
                                        let _ = reply.send(tx_too_large());
                                    }
                                    return;
                                }
                            } else {
                                let _ = back.send(Ev::TxReads { tx: id, log, accepted: None });
                            }
                        }
                        drop(vr);
                        if let Some(out) = out.filter(|o| o.started()) {
                            out.finish(res, &ctx.more);
                            return;
                        }
                        reply.gives(res.as_ref().map_or(0, |rs| rs.rows.len() as u64));
                        let _ = reply.send(match res {
                            Ok(rs) => match &opts.console {
                                Some(job) => crate::console_sql::result(job, &rs, t0.elapsed().as_millis())
                                    .unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"query","detail":"{}"}}"#, esc(e))),
                                None => result_json(&rs, at, t0.elapsed().as_millis(), &ctx.more),
                            },
                            Err(e) => statement_error(&e),
                        });
                        drop(slot);
                    };
                    if only_try {
                        return Some((Box::new(whole), lost));
                    }
                    whole();
                    None
                };
                if let (Some(inside), Some(to)) = (here, to) {
                    let line = queries.0.clone();
                    to.here(Box::new(move || {
                        let left = work(true);
                        drop(inside);
                        if let Some((whole, took)) = left {
                            line.wasted_here(&text, took, known);
                            line.put(whole);
                        }
                    }));
                } else if quick {
                    queries.0.put_fresh(Box::new(work));
                } else {
                    let line = if short { &queries.1 } else { &queries.0 };
                    line.put(Box::new(move || drop(work(false))));
                }
            }
            // Writes, one after another, for some milliseconds. What waits to be
            // taken in goes first, for as long: with a slice after each
            // message, what the other nodes confirmed waited for dozens of
            // slices.
            if peer_next.is_none() {
                peer_next = peer_rx.try_recv().ok();
            }
            let first_in = (peer_next.is_some() || !released.is_empty()) && wrote_at.elapsed() < SLICE;
            let writes = Instant::now();
            while !first_in && writes.elapsed() < SLICE {
                wrote_at = Instant::now();
                if searching.is_empty() {
                    recent.clear();
                }
                // One that has found its rows goes first. Were they, or
                // anything it looked at, changed meanwhile, it looks again,
                // and in the end alone.
                if sql_running.is_none() {
                    // Keep the usual conflict check *after* waiting. While a
                    // large result waits here smaller ones can go past it.
                    if let Some(i) = searching.iter().position(|r| r.back.as_ref().is_some_and(|(_, _, _, encoded, _)| {
                        !catchup.pacing() || !catchup.hold(now(), r.opts.came, encoded.as_ref().map_or(0, Vec::len))
                    })) {
                        let r = &searching[i];
                        if !sql_may_start(&node, &store, &overlay, sql_inflight.len(), &Stmt::Commit, false) {
                            break;
                        }
                        let (res, _, seen, ..) = r.back.as_ref().unwrap();
                        let none = Batch::default();
                        // (A COMMIT holds the rows it writes, and its counters
                        // are raised when it is proposed.)
                        let own = res.as_ref().ok().filter(|_| r.commit.is_none()).map_or(&none, |d| &d.0);
                        let ids = r.commit.is_none() && own.changes.keys().take_while(|k| k.starts_with(&[0; 6])).any(|k| is_counter(k) && ai_reserved.get(k) != r.reserved.get(k));
                        // (COMMIT asks of the rights itself: conflict_but_reads.)
                        let rights = r.commit.is_none() && r.opts.unchecked(shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).0);
                        // (A COMMIT that cannot be stays so: not looked at again.)
                        let again = ids || rights || !(r.commit.is_some() && res.is_err()) && recent.changed(r.at, seen, own);
                        let mut r = searching.remove(i);
                        if again && r.commit.is_some() {
                            // (Without its record of reads it cannot commit.)
                            if let (Some(t), Some((Ok((batch, ..)), log, ..))) = (r.commit.and_then(|id| txs.get_mut(&id)), r.back.take()) {
                                t.log = log;
                                t.batch = std::sync::Arc::new(batch);
                            }
                        }
                        if again {
                            // (Its blocks are in the cache now: here again, if it was here.)
                            sql_queue.push_front((r.db, r.text, r.stmt, None, r.reply, SqlOpts { tries: r.opts.tries + 1, on_disk: false, ..r.opts }));
                        } else {
                            sql_running = Some(r);
                        }
                    }
                }
                let mut before: HashSet<u64> = searching.iter().map(|r| r.opts.conn).chain(joining.iter().map(|j| j.conn)).collect();
                // (A search sees what was confirmed, so that must be applied.)
                let no_search = searching.len() >= SEARCHES || store.applied() < acked;
                let computing = catchup.pacing() && searching.iter().any(|r| r.back.is_none());
                let at = if sql_running.is_some() {
                    None
                } else {
                    let mut may = |q: &(String, String, Stmt, Option<Ahead>, crate::answer::Reply, SqlOpts)| before.insert(q.5.conn) && !is_read(&q.2)
                        && !(computing && catchup::computes(&q.2))
                        && !(catchup.pacing() && catchup.hold(now(), q.5.came, match q.2 {
                            Stmt::Commit => q.5.tx.and_then(|id| txs.get(&id)).map_or(0, |t| t.bytes),
                            Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) if q.5.tx.is_none() => q.1.len(),
                            _ => 0,
                        }))
                        && !(no_search && (searches_beside(&q.2, &q.5, catalog.as_ref(), &q.0) || long_commit(&q.2, &q.5, &txs)));
                    let first = sql_queue.iter().position(&mut may);
                    // A small one goes past INSERTs of many rows, or it waits for
                    // those of all other connections at each of its statements
                    // (P270). Some, then the first. (Not past one that goes to
                    // a thread: it holds up nobody, and with slow reads small
                    // ones went past it for as long as they came.)
                    let small = first.filter(|&i| ahead_of_bulk < AHEAD_OF_BULK && is_bulk(&sql_queue[i].2) && !sql_queue[i].5.on_disk).and_then(|i| sql_queue.iter().enumerate().skip(i + 1).take(256).find(|(_, q)| may(q) && !is_bulk(&q.2)).map(|(j, _)| j));
                    ahead_of_bulk = if small.is_some() { ahead_of_bulk + 1 } else { 0 };
                    small.or(first)
                };
                // What is confirmed is confirmed in order: a small write waits for
                // every entry before it.
                // Idle for half of the time with INSERTs held back: what confirms
                // them is slow (a disk that is flushed for each: P279), and
                // more fit on the way. (Not for every pause: P287.)
                if room_at.elapsed() > ROOM_FOR {
                    bulk_room = if idled > room_at.elapsed() / 2 { (bulk_room * 2).min(IN_FLIGHT / 4) } else { (bulk_room - bulk_room.div_ceil(8)).max(least_room) };
                    (idled, room_at) = (Duration::ZERO, Instant::now());
                }
                held_back = small_ones && sql_inflight.len() >= bulk_room && at.is_some_and(|i| is_bulk(&sql_queue[i].2));
                if held_back {
                    break;
                }
                let (stmt, alone) = match (&sql_running, at) {
                    (Some(r), _) if r.away.is_some() && r.back.is_none() => break,
                    (Some(r), _) => (&r.stmt, false),
                    (None, Some(i)) => {
                        let q = &sql_queue[i];
                        // (That one searches on a thread is asked only where it
                        // may not do so beside others: the plan costs as much as
                        // the statement, and this is looked at every turn.)
                        let on_thread = || !may_search_beside(&q.2, &q.5) && catalog.as_ref().is_some_and(|c| on_a_thread(&q.2, c, &q.5, &q.5.session(&q.0), &Default::default()));
                        let last_try = q.5.tries >= SEARCH_TRIES && long_commit(&q.2, &q.5, &txs);
                        (&q.2, q.2.is_ddl() || q.2.of_temporary() || q.5.temp().is_some() || last_try || on_thread())
                    }
                    (None, None) => break,
                };
                if catalog.as_ref().is_none_or(|c| c.judged.is_none()) || accounts_changed || alone && !searching.is_empty() || !sql_may_start(&node, &store, &overlay, sql_inflight.len(), stmt, alone) {
                    break;
                }
                let base = StoreReader { store: &store, at: store.applied() };
                let rd = OverlayReader { base: &base, overlay: &overlay };
            if sql_running.is_none() {
                if let Some((db, text, stmt, prep, reply, mut opts)) = at.and_then(|i| sql_queue.remove(i)) {
                    // A small statement can compute a large row. Use the
                    // existing write worker so its result can wait above
                    // without reserving a log position or blocking reads.
                    if catchup.pacing() && opts.tx.is_none() && catchup::computes(&stmt) {
                        opts.long = true;
                    }
                    begin_with(&mut txs, &opts, &shared_catalog);
                    let mine = match own_catalog(&mut temps, &shared_catalog, &rd, &opts, &db) {
                        Ok(c) => c,
                        Err(e) => {
                            leave(&node, now(), &mut proving, reply, statement_error(&e));
                            continue;
                        }
                    };
                    let cat = mine.as_deref().or(catalog.as_ref());
                    if let Some(cat) = cat {
                        let gen = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).0;
                        let no = refused(&stmt, cat).or_else(|| opts.moved(tables_at)).or_else(|| opts.check(&stmt, cat, &cat.acl, Some(gen), &db).err().map(|d| denied(&d)))
                            .or_else(|| crate::room::refuses(&stmt).map(|text| denied(&Denied { code: 1021, text })));
                        if let Some(no) = no {
                            // (From the catalog and its accounts: rows too.)
                            leave(&node, now(), &mut proving, reply, no);
                            continue;
                        }
                    }
                    // As many data nodes as there are say first whether they
                    // keep databases: on a thread, then its turn comes again.
                    let named = matches!(stmt, Stmt::CreateDatabase { .. } | Stmt::AlterDatabase { .. } | Stmt::DropDatabase { .. });
                    // (The last table of a database leaves its name.)
                    let leaves = !stmt.of_temporary() && matches!(stmt, Stmt::DropTable { .. } | Stmt::DropView { .. } | Stmt::RenameTable(_)) && !nadb_sql::ddl::databases_kept();
                    if (named || leaves) && opts.tx.is_none() && opts.voters.is_none_or(|v| v.0.elapsed() > Duration::from_secs(5)) {
                        let (ev, to) = (ask_tx.clone(), reply.clone());
                        let began = crate::limits::thread("voters", SMALL_STACK, move || {
                            let voters = Some((Instant::now(), crate::voters::all()));
                            let _ = ev.send(Ev::Sql { db, text, stmt: Ok(Some(stmt)), prep, reply, tx: SqlOpts { voters, ..opts } });
                        });
                        if began.is_err() {
                            let _ = to.send("{\"ok\":false,\"error\":\"busy\"}".into());
                        }
                        continue;
                    }
                    // (Not BEGIN and COMMIT: the connection counts on them.)
                    if opts.stop.load(Ordering::Relaxed) && matches!(stmt, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Select(_)) {
                        let _ = reply.send(stopped_json());
                        continue;
                    }
                    let tx = opts.tx;
                    if let (Some(t), Some(cat)) = (tx.and_then(|id| txs.get_mut(&id)), cat) {
                        t.views.extend(nadb_sql::query::explain::views_used(&stmt, cat, &opts.session(&db)));
                    }
                    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
                    // Prepared rows count only if the catalog is the one they were built against.
                    let current = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).0;
                    let (prep, made) = match prep {
                        Some(Ahead::Rows(g, p)) if g == current && tx.is_none() => (Some(exec::Committing::new(p)), None),
                        Some(Ahead::Made(m)) => (None, Some(m)),
                        _ => (None, None),
                    };
                    match (&stmt, tx) {
                        (Stmt::Begin, Some(id)) => {
                            let began_with = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).1.clone();
                            txs.insert(id, Tx::new(current, began_with, opts.conn, opts.who.as_ref().map(|w| w.isolation).unwrap_or_default()));
                            relook = true;
                            let _ = reply.send("{\"ok\":true,\"affected\":0,\"last_insert_id\":0,\"index\":null}".into());
                        }
                        // Savepoints: a copy of the transaction's writes, by name
                        // (review of dee7926: SAVEPOINT was accepted and did
                        // nothing, ROLLBACK TO was a syntax error).
                        (Stmt::Savepoint(_) | Stmt::RollbackTo(_) | Stmt::ReleaseSavepoint(_), Some(id)) => {
                            let txs_bytes_now: usize = tx_held(&txs);
                            let ans = match txs.get_mut(&id) {
                                None => tx_lost(&mut tx_dropped, id),
                                Some(t) => {
                                    t.used = Instant::now();
                                    let find = |t: &Tx, n: &str| t.savepoints.iter().rposition(|(m, _)| m.eq_ignore_ascii_case(n));
                                    match &stmt {
                                        Stmt::Savepoint(_) if savepoint_over_budget(&txs_bytes_now, id) => {
                                            format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"Multi-statement transaction required more than {} MiB of storage (open transactions of this node together); COMMIT sooner or set fewer savepoints\"}}", crate::answer::budget() >> 20)
                                        }
                                        Stmt::Savepoint(n) => {
                                            // Only a position in the undo log: writes after it
                                            // save what they replace (review of 146589d: a full
                                            // copy per SAVEPOINT, 130 of them over 4 MiB OOM'd
                                            // a 768 MiB leader).
                                            if let Some(i) = find(t, n) {
                                                t.savepoints.remove(i);
                                                t.unread -= (i < t.unread) as usize;
                                            }
                                            t.savepoints.push((n.clone(), t.undo.len()));
                                            if t.level == Isolation::RepeatableRead && t.snap.is_none() && !t.wrote {
                                                t.unread = t.savepoints.len();
                                            }
                                            t.recount();
                                            t.undo_seen.clear();
                                            "{\"ok\":true,\"affected\":0,\"last_insert_id\":0,\"index\":null}".to_string()
                                        }
                                        Stmt::RollbackTo(n) | Stmt::ReleaseSavepoint(n) => match find(t, n) {
                                            None => format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"SAVEPOINT {} does not exist\"}}", esc(n)),
                                            Some(i) => {
                                                if matches!(stmt, Stmt::RollbackTo(_)) {
                                                    // Writes after it are undone; it stays, later ones go.
                                                    t.rollback_to(t.savepoints[i].1);
                                                    t.savepoints.truncate(i + 1);
                                                    // Back to before its first read: the next is
                                                    // the first again, as MySQL.
                                                    if i < t.unread {
                                                        (t.snap, t.later, t.wrote) = (None, Default::default(), false);
                                                    }
                                                    t.unread = t.unread.min(i + 1);
                                                } else {
                                                    // RELEASE drops it and every later one, as MySQL's SQL
                                                    // layer does (checked on 8.0.46: SAVEPOINT a; SAVEPOINT b;
                                                    // RELEASE SAVEPOINT a; ROLLBACK TO b -> 1305).
                                                    t.savepoints.truncate(i);
                                                    t.unread = t.unread.min(i);
                                                    t.after_release();
                                                }
                                                "{\"ok\":true,\"affected\":0,\"last_insert_id\":0,\"index\":null}".to_string()
                                            }
                                        },
                                        _ => unreachable!(),
                                    }
                                }
                            };
                            let _ = reply.send(ans);
                        }
                        (Stmt::Savepoint(_), None) => {
                            let _ = reply.send(outcome_json(&exec::Outcome::default(), None));
                        }
                        (Stmt::RollbackTo(n) | Stmt::ReleaseSavepoint(n), None) => {
                            let _ = reply.send(format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"SAVEPOINT {} does not exist\"}}", esc(n)));
                        }
                        (Stmt::Rollback, Some(id)) => {
                            txs.remove(&id);
                            relook = true;
                            let _ = reply.send("{\"ok\":true,\"affected\":0,\"last_insert_id\":0,\"index\":null}".into());
                        }
                        (Stmt::Commit, Some(id)) if long_commit(&stmt, &opts, &txs) => {
                            if let Some(t) = txs.get_mut(&id) {
                                t.used = Instant::now();
                            }
                            sql_running = Some(Running { db, text, stmt, prep: None, next_row: 0, batch: Batch::default(), out: exec::Outcome::default(), log: TxLog::default(), ctx: Ctx::new(wall, random_seed()), reply, tx: None, opts, away: None, back: None, at: 0, reserved: HashMap::new(), rows: None, commit: Some(id), skip: None });
                        }
                        (Stmt::Commit, Some(id)) => {
                        // (Its look at what it read must not wait for the disk
                        // here: then as a long one.)
                        let now_cat = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).1.clone();
                        let found = match txs.get(&id).map(|t| without_disk(|| t.conflict(&rd, current, now_cat.as_deref()))) {
                            Some(None) => {
                                crate::metrics::LEFT_LOOP.fetch_add(1, Ordering::Relaxed);
                                let i = turn_for_disk(sql_queue.iter().map(|q| &q.5), opts.conn);
                                sql_queue.insert(i, (db, text, stmt, None, reply, SqlOpts { on_disk: true, ..opts }));
                                continue;
                            }
                            found => found.flatten().flatten(),
                        };
                        match txs.remove(&id) {
                            None => {
                                let _ = reply.send(tx_lost(&mut tx_dropped, id));
                            }
                            Some(t) => {
                                // Everything before it is applied (COMMIT is not an INSERT,
                                // so it starts only then): check what the transaction's
                                // writes read is still so, then write it all as one entry.
                                relook = true;
                                match found {
                                    Some(why) => {
                                        let _ = reply.send(format!("{{\"ok\":false,\"error\":\"conflict\",\"detail\":\"{}\"}}", esc(&why)));
                                    }
                                    None => {
                                        let b = t.into_batch(&rd, &mut None);
                                        if b.is_empty() {
                                            let _ = reply.send(outcome_json(&exec::Outcome::default(), None));
                                        } else {
                                            // Proposed by the statement path below, like any batch.
                                            sql_running = Some(Running { db, text, stmt: Stmt::Commit, prep: None, next_row: 0, batch: b, out: exec::Outcome::default(), log: TxLog::default(), ctx: Ctx::new(wall, random_seed()), reply, tx: None, opts: SqlOpts { conn: opts.conn, ..SqlOpts::default() }, away: None, back: None, at: 0, reserved: HashMap::new(), rows: None, commit: None, skip: None });
                                        }
                                    }
                                }
                            }
                        }
                        }
                        (Stmt::Begin | Stmt::Commit | Stmt::Rollback, None) => {
                            let _ = reply.send(outcome_json(&exec::Outcome::default(), None));
                        }
                        (st, Some(_)) if st.is_ddl() => {
                            let _ = reply.send("{\"ok\":false,\"error\":\"statement\",\"detail\":\"CREATE, ALTER and DROP inside a transaction are not supported yet: COMMIT first\"}".into());
                        }
                        (_, Some(id)) if !txs.contains_key(&id) => {
                            let _ = reply.send(tx_lost(&mut tx_dropped, id));
                        }
                        _ => {
                            if let Some(t) = tx.and_then(|id| txs.get_mut(&id)) {
                                t.used = Instant::now();
                                // From here its reads are of the present, and COMMIT checks them.
                                // (Other levels keep the moment, or have none.)
                                t.wrote = true;
                                if t.level == Isolation::Serializable {
                                    t.snap = None;
                                }
                                t.writes_as(&opts, &stmt, cat, &db);
                            }
                            let mut ctx = Ctx::new(wall, random_seed());
                            // (Asked again of what it writes, below: an ALTER
                            // may begin while a thread works at this.)
                            ctx.more.no_copies = !copying;
                            // Its connection has run it: is all that it read
                            // still so? Else it runs here, as if it had not.
                            let back = made.and_then(|m| {
                                let none = Arc::default();
                                let own = tx.map_or(Some(&none), |id| txs.get(&id).map(|t| &t.batch));
                                let back = own.filter(|_| !copying).and_then(|own| {
                                    m.stands(ahead::Present { own, term: node.term(), gen: current, session: &opts.session(&db), rd: &rd, at: overlay.last().unwrap_or(base.at) })
                                });
                                if back.is_none() {
                                    ahead::in_vain(&opts);
                                }
                                back
                            });
                            sql_running = Some(Running { db, text, stmt, prep, next_row: 0, batch: Batch::default(), out: exec::Outcome::default(), log: TxLog::default(), ctx, reply, tx, opts, away: None, back, at: 0, reserved: HashMap::new(), rows: None, commit: None, skip: None });
                        }
                    }
                }
            }
            // A long COMMIT's look at what it read, likewise.
            if let Some((r, id)) = sql_running.as_mut().filter(|r| r.away.is_none()).and_then(|r| r.commit.map(|id| (r, id))) {
                what = "starting a COMMIT";
                write_seq += 1;
                r.away = Some(write_seq);
                let failed = |why: &str| Some((Err(why.to_string()), TxLog::default(), Default::default(), None, None));
                match (store.view(store.applied()), txs.get_mut(&id)) {
                    (Ok(view), Some(t)) => {
                        r.at = view.at;
                        let (seq, back, log) = (write_seq, ev_tx.clone(), std::mem::take(&mut t.log));
                        let batch = std::mem::take(&mut t.batch);
                        let now_cat = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).1.clone();
                        let started = crate::limits::thread("commit", crate::STACK, move || {
                            crate::prio::background();
                            let _cpu = nadb_store::cpu::Share::join();
                            let vr = ViewReader::new(view);
                            let done = check_commit(log, batch, &vr, |b| now_cat.and_then(|cat| encode_large(b, &cat)));
                            let _ = back.send(Ev::Wrote { seq, done });
                        });
                        if let Err(e) = started {
                            no_thread("commit", &e);
                            r.back = failed("the server cannot start another thread now; the transaction was rolled back, try it again");
                        }
                    }
                    _ => r.back = failed("the transaction could not be checked; it was rolled back, try it again"),
                }
                if r.opts.tries < SEARCH_TRIES {
                    overlay.since(r.at).for_each(|(i, keys)| recent.note(i, keys));
                    searching.extend(sql_running.take());
                }
            }
            // It has looked: COMMIT as a short one does.
            if let Some(mut r) = sql_running.take_if(|r| r.commit.is_some() && r.back.is_some()) {
                relook = true;
                let current = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).0;
                let now_cat = shared_catalog.lock().unwrap_or_else(|p| p.into_inner()).1.clone();
                let id = r.commit.take().unwrap();
                let (found, _, _, mut encoded, _) = r.back.take().unwrap();
                let mut gone = txs.remove(&id);
                let found = found.map(|(batch, ..)| if let Some(t) = &mut gone { t.batch = std::sync::Arc::new(batch) });
                match (gone, found) {
                    (None, _) => {
                        let _ = r.reply.send(tx_lost(&mut tx_dropped, id));
                    }
                    (Some(t), found) => match found.err().or_else(|| t.conflict_but_reads(current, now_cat.as_deref())) {
                        Some(why) => {
                            let _ = r.reply.send(format!("{{\"ok\":false,\"error\":\"conflict\",\"detail\":\"{}\"}}", esc(&why)));
                        }
                        None => {
                            let batch = t.into_batch(&rd, &mut encoded);
                            r.back = Some((Ok((batch, exec::Outcome::default(), None)), TxLog::default(), Default::default(), encoded, None));
                            // (Not in the transaction any more; proposed below.)
                            (r.away, r.opts) = (None, SqlOpts { conn: r.opts.conn, ..SqlOpts::default() });
                            sql_running = Some(r);
                        }
                    },
                }
            }
            if let Some(r) = sql_running.as_mut().filter(|r| r.away.is_none() && r.back.is_none() && r.skip.is_none()) {
                if let Stmt::Select(sel) = &r.stmt {
                    match nadb_sql::query::skips(sel, catalog.as_ref().unwrap(), &r.opts.session(&r.db)) {
                        Ok(None) => {}
                        Ok(Some(tables)) => r.skip = Some(Arc::new(crate::skip::Skip::new(tables, txs.iter().filter(|(id, _)| Some(**id) != r.tx).map(|(_, t)| &t.locks), locks_exclusive(&r.stmt)))),
                        Err(e) => {
                            let _ = r.reply.send(statement_error(&e));
                            sql_running = None;
                            continue;
                        }
                    }
                }
            }
            // An UPDATE or DELETE that must look for its rows does so on a
            // thread, over a frozen view: no write starts until it is back,
            // so what it read still holds, and heartbeats and reads go on.
            // (INSERT ... SELECT reads like one: off this loop too.)
            let mut point = std::cell::OnceCell::new();
            if let Some(r) = sql_running.as_mut().filter(|r| r.away.is_none() && r.back.is_none()) {
                let mine = r.own_catalog(&mut temps, &shared_catalog, &rd);
                let cat = mine.as_deref().or(catalog.as_ref()).unwrap();
                let session = r.opts.session(&r.db);
                point = FewKeys::known(&r.opts, &shared_catalog, &session);
                if r.back.is_none() && on_a_thread(&r.stmt, cat, &r.opts, &session, &point) {
                    if let Ok(view) = store.view(store.applied()) {
                        what = "starting a write";
                        write_seq += 1;
                        r.away = Some(write_seq);
                        r.at = view.at;
                        r.reserved = ai_reserved.clone();
                        let (seq, cat, back) = (write_seq, cat.clone(), ev_tx.clone());
                        let (stmt, text, mut ctx, reserved) = (r.stmt.clone(), r.text.clone(), r.ctx.clone(), ai_reserved.clone());
                        let in_tx = r.tx.and_then(|id| txs.get(&id)).map(|t| t.batch.clone());
                        let note = r.tx.is_some();
                        OPEN.store(txs.len(), Ordering::Relaxed);
                        let skip = r.skip.clone();
                        // (An ALTER goes on without its client.)
                        let stop = (!stmt.is_ddl() && !matches!(stmt, Stmt::AlterStep)).then(|| r.opts.stop.clone());
                        ctx.more.stop = stop.clone();
                        let tally = r.opts.tally.clone();
                        let told = r.ctx.more.clone();
                        let started = crate::limits::thread("write", crate::STACK, move || {
                            crate::prio::background();
                            let _cpu = nadb_store::cpu::Share::join();
                            let _stop = nadb_store::cpu::stop_by(stop);
                            let _tally = nadb_store::cpu::tally_by(tally);
                            let log = std::cell::RefCell::new(TxLog { since: view.at, ..TxLog::default() });
                            let mut encoded = None;
                            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let none = Batch::default();
                                let at = view.at;
                                let vr = ViewReader::new(view);
                                let own = in_tx.as_deref().unwrap_or(&none);
                                if let Some(skip) = &skip {
                                    let rd = TxReader { base: &vr, batch: own, reserved: &reserved, log: note.then_some(&log) };
                                    return pass_over(skip, &TxReader { log: None, ..rd }, &rd, |rd| carry_out(&stmt, &text, &cat, rd, &mut ctx, &session, at));
                                }
                                let vr = Watched { base: &vr, seen: Default::default() };
                                let rd = TxReader { base: &vr, batch: own, reserved: &reserved, log: note.then_some(&log) };
                                let mut res = carry_out(&stmt, &text, &cat, &rd, &mut ctx, &session, at);
                                // Autocommit DML has its final changes here. A
                                // transaction still has to combine them at COMMIT.
                                if !note && matches!(stmt, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_)) {
                                    if let Ok((b, _, _)) = &mut res {
                                        encoded = encode_large(b, &cat);
                                    }
                                }
                                if res.is_err() {
                                    ctx.more.pass_on(&told);
                                }
                                (res, vr.seen.into_inner())
                            }));
                            // (What a panic saw is not known: not looked at again.)
                            let (res, seen) = res.unwrap_or_else(|p| (Err(panic_detail(p)), Default::default()));
                            // (The loop adds to the transaction's writes: not a copy.)
                            drop(in_tx);
                            let log = log.into_inner();
                            let none = Batch::default();
                            let wants = (skip.is_none() && (note || OPEN.load(Ordering::Relaxed) > 0))
                                // (If that panics the loop makes them, as for a few.)
                                .then(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Wants::of_many(&stmt, res.as_ref().map_or(&none, |d| &d.0), &log, (!note).then_some(&seen)))).ok().flatten()).flatten();
                            let _ = back.send(Ev::Wrote { seq, done: (res, log, seen, encoded, wants) });
                        });
                        if let Err(e) = started {
                            no_thread("write", &e);
                            r.back = Some((Err("the server cannot start another thread now; try again".into()), TxLog::default(), Default::default(), None, None));
                        }
                        if searches_beside(&r.stmt, &r.opts, catalog.as_ref(), &r.db) {
                            overlay.since(r.at).for_each(|(i, keys)| recent.note(i, keys));
                            searching.extend(sql_running.take());
                        }
                    }
                }
            }
            if let Some(mut r) = sql_running.take_if(|r| r.away.is_none() || r.back.is_some()) {
                what = "executing a statement slice";
                let mine = r.own_catalog(&mut temps, &shared_catalog, &rd);
                let cat = mine.as_deref().or(catalog.as_ref()).unwrap();
                let session = r.opts.session(&r.db);
                // Work for at most ~5 ms per loop turn, so heartbeats keep flowing.
                let budget = Instant::now();
                // In a transaction: read through its writes, and note what the
                // shared state said, to check again at COMMIT.
                // (The overlay holds every entry that is not applied:
                // `sql_may_start`.)
                let tx_log = std::cell::RefCell::new(TxLog { since: overlay.last().unwrap_or(base.at), ..TxLog::default() });
                let empty_batch = Batch::default();
                let note = notes_reads(&r, &txs);
                let mut seen = ReadRanges::default();
                // A panic in a statement fails that statement, not the loop
                // (review of 56dc6bc: an overflow in SUBSTRING killed a thread).
                // (What a trigger's body reads is known only when it runs.)
                let fires = r.back.is_none() && nadb_sql::triggers::sets_off(&r.stmt, cat, &session);
                let trial = r.back.is_none() && (fires || matches!(r.stmt, Stmt::Update(_) | Stmt::Delete(_) | Stmt::Select(_)) && !*point.get_or_init(|| looked(true, || nadb_sql::query::is_point_write(&r.stmt, cat, &session))));
                let most = if fires || trial && tried_here(&r.stmt, cat, &r.opts, &session) { TRIAL_ROWS } else { usize::MAX };
                // Nor may it wait for the disk here: with all others the
                // heartbeats would wait too, and the messages of the peers.
                let here = r.back.is_none() && !r.opts.on_disk && matches!(r.stmt, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Select(_));
                let ahead = r.back.is_some() && r.away.is_none();
                let (mut encoded, mut wants, mut weighs) = (None, None::<Wants>, None);
                let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_the_loop(here, r.batch.changes.len(), r.opts.tally.clone(), || nadb_store::cpu::within(most, usize::MAX, || {
                let tb = r.tx.and_then(|id| txs.get(&id)).map(|t| &*t.batch).unwrap_or(&empty_batch);
                let rd = TxReader { base: &rd, batch: tb, reserved: &ai_reserved, log: note.then_some(&tx_log) };
                if let Some((res, log, s, bytes, w)) = r.back.take() {
                    (encoded, wants) = (bytes, w);
                    tx_log.replace(log);
                    seen = s;
                    (r.batch, r.out, r.rows) = res?;
                    return Ok(true);
                }
                match &r.stmt {
                    // A transaction's checked writes, ready to propose.
                    Stmt::Commit => Ok(true),
                    Stmt::Insert(ins) if r.prep.is_some() => {
                        what = "committing prepared rows";
                        let c = r.prep.as_mut().unwrap();
                        let done = exec::commit_step(ins, c, cat, &rd, &mut r.batch, Duration::from_millis(5));
                        if let Ok(true) = done {
                            r.out = c.outcome().clone();
                            r.out.note = exec::insert_note(ins, ins.rows.len(), &r.out);
                        }
                        done
                    }
                    // (Rows of its own: INSERT ... SELECT went to a write thread.)
                    Stmt::Insert(ins) if ins.select.is_none() && !fires => {
                        let mut res = Ok(false);
                        while r.next_row < ins.rows.len() {
                            // Small chunks: the 5 ms budget is checked between them, and
                            // a 200-row chunk of a many-index table ran past 1 s.
                            let end = (r.next_row + 16).min(ins.rows.len());
                            match exec::insert_rows(ins, &ins.rows[r.next_row..end], cat, &rd, &mut r.ctx, &session, &mut r.batch) {
                                Ok(o) => {
                                    r.out.affected += o.affected;
                                    r.out.matched += o.matched.max(o.affected);
                                    r.out.said_id = o.said_id;
                                    r.out.refused += o.refused;
                                    r.out.warned.append(o.warned);
                                    r.out.insert_id = o.insert_id;
                                    if o.last_insert_id > 0 {
                                        if r.out.last_insert_id == 0 {
                                            r.out.last_insert_id = o.last_insert_id;
                                        }
                                    }
                                    r.next_row = end;
                                }
                                Err(e) => {
                                    res = Err(e);
                                    break;
                                }
                            }
                            if budget.elapsed() > Duration::from_millis(5) {
                                break;
                            }
                        }
                        if res.is_ok() && r.next_row >= ins.rows.len() {
                            r.out.warned.append(r.ctx.more.warned());
                            r.out.note = exec::insert_note(ins, ins.rows.len(), &r.out);
                        }
                        res.map(|_| r.next_row >= ins.rows.len())
                    }
                    other if r.skip.is_some() => {
                        let plain = TxReader { log: None, ..rd };
                        let (res, took) = pass_over(r.skip.as_ref().unwrap(), &plain, &rd, |rd| carry_out(other, &r.text, cat, rd, &mut r.ctx, &session, base.at));
                        seen = took;
                        res.map(|done| {
                            (r.batch, r.out, r.rows) = done;
                            true
                        })
                    }
                    other if trial => {
                        let watched = Watched { base: rd.base, seen: Default::default() };
                        let res = carry_out(other, &r.text, cat, &TxReader { base: &watched, ..rd }, &mut r.ctx, &session, base.at);
                        seen = watched.seen.into_inner();
                        res.map(|done| {
                            (r.batch, r.out, r.rows) = done;
                            true
                        })
                    }
                    other => carry_out(other, &r.text, cat, &rd, &mut r.ctx, &session, base.at).map(|done| {
                        (r.batch, r.out, r.rows) = done;
                        true
                    }),
                }
                }))));
                // (For the line about a slow turn: never its values.)
                let took = budget.elapsed();
                if took >= Duration::from_millis(5) && longest.as_ref().is_none_or(|l| l.0 < took) {
                    longest = Some((took, kind_and_table(&r.stmt)));
                }
                let step: Result<bool, String> = match done {
                    Ok(x) => x,
                    Err(p) if p.is::<nadb_sql::fulltext::ManyWords>() || p.downcast_ref::<&str>() == Some(&nadb_store::cpu::TOO_LONG) => {
                        sql_queue.push_front((r.db, r.text, r.stmt, None, r.reply, SqlOpts { long: true, ..r.opts }));
                        continue;
                    }
                    // From its start, on a thread. (Rows of an INSERT that were
                    // prepared, or in place already, are made again.)
                    Err(p) if p.downcast_ref::<&str>() == Some(&nadb_store::cpu::WOULD_WAIT) => {
                        crate::metrics::LEFT_LOOP.fetch_add(1, Ordering::Relaxed);
                        let i = turn_for_disk(sql_queue.iter().map(|q| &q.5), r.opts.conn);
                        sql_queue.insert(i, (r.db, r.text, r.stmt, None, r.reply, SqlOpts { on_disk: true, ..r.opts }));
                        continue;
                    }
                    Err(p) => Err(panic_detail(p)),
                };
                // Read an unconfirmed statement: hold the answer until it is confirmed.
                let depends_on = if overlay.is_empty() && opts.durability == Durability::Default { None } else { sql_inflight.back().map(|f| f.0) };
                // An answer with no entry of its own (an error, nothing
                // matched, a locking read, a statement of a transaction) was
                // worked out from rows a Peacekeeper cut off may hold old:
                // it leaves with proof of leadership after the statement ran,
                // as a read (P477, P482; the table in docs/16-read-lease.md).
                let answer = decisions::answer(&node, depends_on, now);
                // Rows it wants that another transaction holds: it waits for
                // that one to end, and is then run from the start.
                let mut want = Locks::default();
                if !matches!(step, Ok(false)) && (r.tx.is_some() || !txs.is_empty()) && !matches!(r.stmt, Stmt::Commit) && !r.stmt.is_ddl() && !r.stmt.of_temporary() {
                    want = match wants.take() {
                        Some(w) => {
                            weighs = Some(w.bytes);
                            w.locks
                        }
                        None if r.skip.is_some() => { // the rows it was given
                            let mut given = Locks::default();
                            given.read(&seen.rows, locks_exclusive(&r.stmt));
                            given.read(&seen.zones, false);
                            given
                        }
                        None => wanted(&r.stmt, &r.batch, &tx_log.borrow(), r.tx.is_none().then_some(&seen)),
                    };
                }
                // A table being copied takes no writes: a row written now would
                // be missing in the copy. (Here for all of them, INSERT and
                // the statements of transactions too.)
                let step = match step {
                    Ok(true) if copying && !matches!(r.stmt, Stmt::AlterStep | Stmt::Load(_)) => nadb_sql::alter::refuse_while_copying(&r.batch, &rd).map(|_| true),
                    s => s,
                };
                // A client's write that got to the system database by a view,
                // a trigger or a key (guard.rs; its name was asked before).
                let step = match step {
                    Ok(true) if r.opts.acts.is_some() || r.opts.open => nadb_sql::guard::rows(&r.stmt, &r.batch, cat).map(|_| true),
                    s => s,
                };
                let held = matches!(&step, Err(e) if nadb_sql::alter::is_copying(e));
                if held || matches!(r.stmt, Stmt::AlterStep) {
                    want = Locks::default();
                }
                // As MySQL's metadata lock: an ALTER waits for the open
                // transactions that wrote or locked rows of its table.
                if let (Some(name), Ok(true)) = (r.stmt.waits_for(cat, &session), &step) {
                    if let Some(t) = cat.get(&name) {
                        want.add(&nadb_sql::catalog::prefix(t.id, 0), &nadb_sql::catalog::prefix(t.id + 1, 0), true);
                    }
                }
                // In a transaction too, a temporary table is made or dropped at
                // once: ROLLBACK keeps it, as MySQL, and no two transactions
                // take one id. Only its rows (AS SELECT) are the transaction's.
                if let (Ok(true), true, Some(id)) = (&step, r.stmt.of_temporary(), r.tx) {
                    if !tx_over_budget(&txs, id, batch_bytes(&r.batch), tx_log.borrow().bytes) {
                        let gone: Vec<u32> = r.batch.changes.iter().filter(|(k, v)| v.is_none() && k.starts_with(&nadb_sql::temporary::all_prefix())).filter_map(|(k, _)| rd.get(k)?.first_chunk::<4>().map(|b| u32::from_be_bytes(*b))).collect();
                        let (own, rows) = std::mem::take(&mut r.batch.changes).into_iter().partition(|(k, _)| k.starts_with(&[0; 4]));
                        r.batch.changes = own;
                        if let Some(t) = txs.get_mut(&id) {
                            let mut read = tx_log.take();
                            read.forget(&[0]);
                            t.log.absorb(read);
                            t.absorb(rows);
                            t.forget(&gone);
                            t.used = Instant::now();
                        }
                        r.tx = None;
                    }
                }
                let nowait = matches!(&r.stmt, Stmt::Select(s) if nadb_sql::query::strongest_lock(s).is_some_and(|l| l.nowait));
                match step {
                    // (Also what it failed for: the row it is a duplicate of
                    // may be on its way out.)
                    // (Another took one of them meanwhile: look again.)
                    Ok(true) if r.skip.is_some() && !blockers(&txs, &want, r.tx).is_empty() => {
                        sql_queue.push_front((r.db, r.text, r.stmt, None, r.reply, SqlOpts { tries: r.opts.tries + 1, ..r.opts }));
                    }
                    Ok(true) | Err(_) if r.skip.is_none() && !want.is_empty() && !blockers(&txs, &want, r.tx).is_empty() => {
                        if ahead {
                            ahead::in_vain(&r.opts);
                        }
                        let waits: Vec<(u64, &Locks)> = waiting.iter().filter_map(|w| Some((w.opts.tx?, &w.want))).collect();
                        if nowait {
                            answer(&r.reply, "{\"ok\":false,\"error\":\"statement\",\"detail\":\"Statement aborted because lock(s) could not be acquired immediately and NOWAIT is set.\"}".into(), &mut deferred, &mut proving);
                        } else if r.tx.is_some_and(|me| crate::rowlocks::deadlock(me, &want, &waits, &|w, of| blockers(&txs, w, Some(of)))) {
                            txs.remove(&r.tx.unwrap());
                            relook = true;
                            answer(&r.reply, "{\"ok\":false,\"error\":\"transaction_lost\",\"detail\":\"Deadlock found when trying to get lock; try restarting transaction\"}".into(), &mut deferred, &mut proving);
                        } else if waiting.len() >= QUERIES_WAITING {
                            answer(&r.reply, format!("{{\"ok\":false,\"error\":\"busy\",\"detail\":\"{} statements are waiting for locks; try again\"}}", QUERIES_WAITING), &mut deferred, &mut proving);
                        } else {
                            // (An ALTER waits for the table, as MySQL's.)
                            let since = r.opts.waits_from(matches!(r.stmt, Stmt::AlterTable(_) | Stmt::CreateTrigger(_) | Stmt::DropTrigger { .. }));
                            waiting.push(Waiting { db: r.db, text: r.text, stmt: r.stmt, reply: r.reply, opts: SqlOpts { woken: false, on_disk: false, tries: 0, waits_since: Some(since), ..r.opts }, behind: blockers(&txs, &want, r.tx), want, altering: false });
                        }
                    }
                    Err(e) if held && matches!(r.stmt, Stmt::Commit) => {
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"conflict\",\"detail\":\"{}\"}}", esc(&e)), &mut deferred, &mut proving);
                    }
                    Err(_) if held && waiting.len() < QUERIES_WAITING => {
                        let since = r.opts.waits_from(true);
                        waiting.push(Waiting { db: r.db, text: r.text, stmt: r.stmt, reply: r.reply, opts: SqlOpts { woken: false, on_disk: false, tries: 0, waits_since: Some(since), ..r.opts }, behind: Vec::new(), want, altering: true });
                    }
                    Err(e) => {
                        // What it said before it failed goes with it, as MySQL's
                        // SHOW WARNINGS has it (a dump's duplicate after its 1265s).
                        let mut said = std::mem::take(&mut r.out.warned);
                        said.append(r.ctx.more.warned());
                        let (e, own) = match nadb_sql::triggers::signalled(&e) {
                            Some((state, code, text)) => (text, format!(",\"code\":{},\"state\":\"{}\"", code, state)),
                            None => (e, String::new()),
                        };
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"{own}{}{}}}", esc(&e), r.ctx.more.id_after().map(|n| format!(",\"said_id\":{}", n)).unwrap_or_default(), crate::warnings::json(&said)), &mut deferred, &mut proving);
                    }
                    Ok(false) => {
                        if r.tx.is_some() {
                            r.log.absorb(tx_log.take());
                        }
                        if r.tx.is_some() && tx_held(&txs) + r.log.bytes > crate::answer::budget() {
                            // What it read is past the budget: the transaction goes.
                            txs.remove(&r.tx.unwrap());
                            answer(&r.reply, tx_too_large(), &mut deferred, &mut proving);
                        } else {
                            sql_running = Some(r); // more slices next turn
                        }
                    }
                    // (Before it goes into a transaction too: a GRANT is one.)
                    Ok(true) if r.opts.keeps_new.is_some() && !r.batch.is_empty() && !node.lacking(nadb_core::FEATURE_JSON_TABLE).is_empty() => {
                        let l: Vec<String> = node.lacking(nadb_core::FEATURE_JSON_TABLE).iter().map(|n| n.to_string()).collect();
                        let text = format!("{} cannot be kept now: every data node must be up and run 0.1.9 or newer, and node {} has not shown that", r.opts.keeps_new.unwrap_or_default(), l.join(", "));
                        answer(&r.reply, denied(&Denied { code: 1235, text }), &mut deferred, &mut proving);
                    }
                    Ok(true) if r.tx.is_some() && tx_over_budget(&txs, r.tx.unwrap(), *weighs.get_or_insert_with(|| batch_bytes(&r.batch)), r.log.bytes + tx_log.borrow().bytes) => {
                        // The statement is undone; the transaction stays open.
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"Multi-statement transaction required more than {} MiB of storage (open transactions of this node together); COMMIT sooner or write less in one transaction\"}}", crate::answer::budget() >> 20), &mut deferred, &mut proving);
                    }
                    Ok(true) if r.tx.is_some() => match txs.get_mut(&r.tx.unwrap()) {
                        None => answer(&r.reply, tx_lost(&mut tx_dropped, r.tx.unwrap()), &mut deferred, &mut proving),
                        Some(t) => {
                            // Kept in the transaction until COMMIT; nothing is proposed.
                            for (k, v) in r.batch.changes.range(counters()) {
                                if let Some(v) = v {
                                    let e = ai_reserved.entry(k.clone()).or_insert(0);
                                    *e = (*e).max(counter_value(v));
                                }
                            }
                            if r.batch.changes.len() + r.log.gets.len() + tx_log.borrow().gets.len() >= MANY {
                                // Off this loop: 100,000 rows took it half a second.
                                write_seq += 1;
                                t.locks.absorb(want);
                                locks_to_join.insert(r.tx.unwrap());
                                let full = t.lend(weighs.unwrap_or_else(|| batch_bytes(&r.batch)), r.log.bytes + tx_log.borrow().bytes);
                                joining.push(Joining {
                                    seq: write_seq, id: r.tx.unwrap(), conn: r.opts.conn, reply: r.reply, insert: matches!(r.stmt, Stmt::Insert(_)),
                                    result: r.rows.take().unwrap_or_else(|| outcome_json(&r.out, None)), depends_on, term: node.term(), failed: false,
                                });
                                released.extend(join(write_seq, full, r.batch, [r.log, tx_log.into_inner()], ev_tx.clone()));
                                continue;
                            }
                            t.absorb(std::mem::take(&mut r.batch.changes));
                            t.log.absorb(std::mem::take(&mut r.log));
                            t.log.absorb(tx_log.take());
                            t.locks.absorb(want);
                            locks_to_join.insert(r.tx.unwrap());
                            t.used = Instant::now();
                            if t.log.stale {
                                // COMMIT would fail: told before more is done.
                                txs.remove(&r.tx.unwrap());
                                relook = true;
                                answer(&r.reply, STALE.into(), &mut deferred, &mut proving);
                            } else {
                                let result = tx_answer(r.rows.take().unwrap_or_else(|| outcome_json(&r.out, None)), matches!(r.stmt, Stmt::Insert(_)), t.encoded);
                                if let Some(desk) = &r.opts.desk {
                                    desk.put(r.tx.unwrap(), t);
                                }
                                answer(&r.reply, result, &mut deferred, &mut proving);
                            }
                        }
                    },
                    Ok(true) if r.batch.is_empty() => {
                        answer(&r.reply, r.rows.take().unwrap_or_else(|| outcome_json(&r.out, None)), &mut deferred, &mut proving);
                    }
                    // Check at proposal, after the worker has prepared the
                    // actual row values. Replicas never evaluate ordinary DML.
                    Ok(true) if r.opts.stores_functions && !node.lacking(nadb_core::FEATURE_SQL_FUNCTIONS).is_empty() => {
                        let text = "Cannot store expressions using COMPRESS or VALIDATE_PASSWORD_STRENGTH until every data node is up and supports them";
                        answer(&r.reply, denied(&Denied { code: 1235, text: text.into() }), &mut deferred, &mut proving);
                    }
                    Ok(true) if lacking_words(&node, &r.stmt, &r.batch).is_some() => {
                        let text = lacking_words(&node, &r.stmt, &r.batch).unwrap_or_default();
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"}}", text), &mut deferred, &mut proving);
                    }
                    // No trigger is made (or put back by a restore) before every
                    // node that may lead runs them (docs/14-triggers.md section 5).
                    Ok(true) if matches!(r.stmt, Stmt::CreateTrigger(_) | Stmt::Load(_)) && nadb_sql::triggers::makes(&r.batch) && !node.lacking(nadb_core::FEATURE_TRIGGERS).is_empty() => {
                        let l: Vec<String> = node.lacking(nadb_core::FEATURE_TRIGGERS).iter().map(|n| n.to_string()).collect();
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"no trigger can be made now: every data node must be up and run a version with triggers, and node {} has not shown that\"}}", l.join(", ")), &mut deferred, &mut proving);
                    }
                    // (Nor a procedure: docs/20-procedures.md section 5.)
                    Ok(true) if matches!(r.stmt, Stmt::CreateProcedure(_) | Stmt::Load(_)) && nadb_sql::procs::makes(&r.batch) && !node.lacking(nadb_core::FEATURE_PROCEDURES).is_empty() => {
                        let l: Vec<String> = node.lacking(nadb_core::FEATURE_PROCEDURES).iter().map(|n| n.to_string()).collect();
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"no procedure can be made now: every data node must be up and run a version with procedures, and node {} has not shown that\"}}", l.join(", ")), &mut deferred, &mut proving);
                    }
                    // (Nor a stored function: docs/21-functions.md section 5.)
                    Ok(true) if matches!(r.stmt, Stmt::CreateProcedure(_) | Stmt::Load(_)) && nadb_sql::procs::makes_function(&r.batch) && !node.lacking(nadb_core::FEATURE_FUNCTIONS_EVENTS).is_empty() => {
                        let l: Vec<String> = node.lacking(nadb_core::FEATURE_FUNCTIONS_EVENTS).iter().map(|n| n.to_string()).collect();
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"no function can be made now: every data node must be up and run a version with stored functions, and node {} has not shown that\"}}", l.join(", ")), &mut deferred, &mut proving);
                    }
                    // (Nor an event: docs/22-events.md section 5. One that is there
                    // can be changed, or nobody could stop it with a node down.)
                    Ok(true) if (matches!(&r.stmt, Stmt::Event(e) if !e.alter) || matches!(r.stmt, Stmt::Load(_))) && nadb_sql::events::makes(&r.batch) && !node.lacking(nadb_core::FEATURE_FUNCTIONS_EVENTS).is_empty() => {
                        let l: Vec<String> = node.lacking(nadb_core::FEATURE_FUNCTIONS_EVENTS).iter().map(|n| n.to_string()).collect();
                        answer(&r.reply, format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"no event can be made now: every data node must be up and run a version with events, and node {} has not shown that\"}}", l.join(", ")), &mut deferred, &mut proving);
                    }
                    Ok(true) => {
                        // (Encoded on its thread: it touches no accounts, `encode_large`.)
                        let mut protected = false;
                        let payload = encoded.unwrap_or_else(|| {
                            nadb_sql::acl::mark(&mut r.batch, &cat.acl);
                            protected = crate::factor::protect(&mut r.batch, cat);
                            r.batch.encode()
                        });
                        if payload.len() > crate::codec::MAX_ENTRY {
                            answer(&r.reply, entry_too_large(payload.len()), &mut deferred, &mut proving);
                        } else {
                            let req = next_req;
                            next_req += 1;
                            // ALTER, restore and account changes retain their
                            // immediate publication bookkeeping below.
                            if payload.len() >= nadb_core::LARGE_PAYLOAD && !protected
                                && matches!(r.stmt, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Commit)
                            {
                                draft = Some((nadb_core::Draft::new(node.term(), node.last_index() + 1, payload), Box::new(r), req));
                                break;
                            }
                            let level = if protected { Durability::Instant } else { opts.durability };
                            outs.extend(node.step(now(), Input::Write { req, payload, level }));
                            if protected {
                                web.proposed(&node);
                            }
                            let mut ok = outcome_json(&r.out, Some(node.last_index()));
                            // (The backup may have been taken during an ALTER: it goes on.)
                            if matches!(&r.stmt, Stmt::Load(l) if l.step == nadb_sql::load::Step::End) {
                                (stepping, copying, next_step) = (None, true, Instant::now());
                            }
                            if r.out.note.as_deref() == Some(nadb_sql::alter::COPYING) {
                                // The step that ends it answers the client.
                                if let Some(table) = nadb_sql::alter::starts(&r.batch) {
                                    altering.push((table, std::mem::replace(&mut r.reply, crate::answer::channel().0)));
                                }
                                // (An answer still on its way knows nothing of this one.)
                                (stepping, copying, next_step) = (None, true, Instant::now());
                            } else if let Some((table, error)) = r.out.note.as_deref().filter(|_| matches!(r.stmt, Stmt::AlterStep)).and_then(nadb_sql::alter::ended) {
                                let text = match error {
                                    None => outcome_json(&nadb_sql::alter::altered(r.out.matched), Some(node.last_index())),
                                    Some(e) => format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"}}", esc(e)),
                                };
                                if let Some(i) = altering.iter().position(|a| a.0 == table) {
                                    deferred.push_back((req, altering.remove(i).1, text));
                                }
                                ok = "{\"ok\":true,\"affected\":1,\"note\":\"ended\"}".into();
                            }
                            sql_inflight.push_back((req, ok, r.reply));
                            overlay.push(node.last_index(), node.term(), r.opts.conn, std::mem::take(&mut r.batch));
                            if !searching.is_empty() {
                                overlay.since(node.last_index() - 1).for_each(|(i, keys)| recent.note(i, keys));
                            }
                        }
                    }
                }
                // Answers held for proof: a round now, not at the next tick.
                if proving.iter().any(|p| p.confirmed.is_none()) && node.role() == Role::Leader {
                    let t = now();
                    if read_round.ask(t, node.term(), opts.election_ms) {
                        outs.extend(node.round(t));
                    }
                }
            }
            }
        }
        while lock_joins < LOCK_JOINS {
            let Some(id) = locks_to_join.pop_first() else { break };
            let Some(old) = txs.get_mut(&id).and_then(|t| t.locks.to_join()) else { continue };
            locks_to_join.insert(id);
            lock_joins += 1;
            released.extend(beside("locks", crate::STACK, ev_tx.clone(), move || {
                let new = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Arc::new(crate::rowlocks::Part::join(&old)))).ok();
                Ev::LocksJoined { tx: id, old, new }
            }));
        }
        if draft.is_none() && (!node.is_leader() || !behind) && !held_proposals.is_empty() {
            released.append(&mut held_proposals);
        }
        if let Some(Install::Draining { index, term }) = install {
            if !store.busy() && old_files.ended() && slim_files.ended() {
                send_disk(&disk_tx, DiskOp::Install(index, term));
                install = Some(Install::Committing);
            }
        }
        if last_tx_sweep.elapsed() >= Duration::from_secs(1) {
            last_tx_sweep = Instant::now();
            if install.is_none() && old_files.ended() && slim_files.ended() {
                slim_files = crate::steps::slim_files(&store, opts.dir.join("store"), std::mem::take(&mut slim_first));
            }
            // A transaction idle for 10 minutes is rolled back (its client is gone).
            if let Some((free, least, _)) = crate::room::here() {
                relieve_streams(free, least, &mut txs, &mut tx_dropped);
            }
            txs.retain(|id, t| t.used.elapsed() < Duration::from_secs(600) || crate::stream::active(*id));
            relook = true;
        }
        if !waiting.is_empty() && last_wait_sweep.elapsed() >= Duration::from_millis(10) {
            last_wait_sweep = Instant::now();
            waiting.retain(|w| {
                let on = !w.opts.waited();
                if !on {
                    let _ = w.reply.send("{\"ok\":false,\"error\":\"statement\",\"detail\":\"Lock wait timeout exceeded; try restarting transaction\"}".into());
                }
                on
            });
        }
        if install.is_none() && last_compact.elapsed() >= Duration::from_secs(1) {
            last_compact = Instant::now();
            store.tidy();
            let done = if node.kind() == NodeKind::Data { store.durable_checkpoint() } else { node.commit_index() };
            let upto = catchup.compact(compact_point(&node, done.min(node.last_index())));
            if upto > node.snapshot_index() {
                outs.extend(node.step(now(), Input::Compact { upto }));
            }
        }
        // After a long turn, peer messages that arrived during it are read
        // first (the next turn takes them before anything else), then the
        // timer: ticking straight after a 135 ms step found 181 ms of
        // silence with heartbeats waiting unread, and started an election
        // on a 9 M-row load. Once only, so a run of long turns cannot hold
        // back a leader's heartbeats.
        let long_turn = turn.elapsed() >= Duration::from_millis(10) && !tick_deferred;
        tick_deferred = long_turn && now() >= next_tick;
        if !long_turn && now() >= next_tick && !matches!(install, Some(Install::Draining { .. } | Install::Committing)) {
            outs.extend(node.step(now(), Input::Tick));
            let at = Instant::now();
            if at >= next_link_check {
                next_link_check = at + KEEPALIVE_EVERY;
                shelf.expire();
                for route in keep.routes.values() {
                    route.expire(at);
                }
            }
            if node.role() != Role::Leader { keep.streams.publish(0, 0); }
            next_tick = now() + 1_000;
            let led = node.is_leader() || node.leader_hint().and_then(|l| heard.get(&l)).is_some_and(|t| t.elapsed() < Duration::from_secs(1));
            if led {
                crate::mysql::LED.now();
                told.led();
            } else if crate::mysql::LED.quiet() >= crate::mysql::ALONE_AFTER {
                let new = |m: &BTreeMap<NodeId, Instant>| m.iter().filter(|(_, t)| t.elapsed() < Duration::from_secs(2)).map(|(i, _)| *i).collect::<Vec<_>>();
                let mut down = new(&crashed);
                if node.is_recovering() {
                    down.push(node.id());
                    down.sort_unstable();
                }
                told.waits(&crate::waiting::Seen { me: node.id(), members: &members, heard: new(&heard), crashed: down });
            }
            if let Some(line) = copies.look(now(), crate::waiting::unix_now(), &crate::copies::View::of(&node)) {
                eprintln!("nadb: {line}");
            }
            if !went_on && node.went_on() {
                went_on = true;
                crate::waiting::went_on(&opts.dir);
            }
            // (A Peacekeeper knows what waits behind a large entry: while that
            // leaves the accounts alone, it knows them. A follower that is
            // behind may not even have been sent a change of them yet.)
            crate::accounts::set_in_step(node.kind() == NodeKind::Data && led && (!large::behind(&node, &store)
                || node.is_leader() && overlay.leaves_accounts(store.applied() + 1, node.applied_index())));
        }
        if hand.active() {
            // No reserved log slot or statement still capable of proposing.
            // The core additionally waits for the local and majority flush.
            let drained = pending.is_empty() && draft.is_none() && searching.is_empty() && joining.is_empty() && sql_running.is_none()
                && sql_queue.is_empty() && sql_inflight.is_empty() && deferred.is_empty() && proving.is_empty()
                && altering.is_empty() && store.applied() == node.last_index() && install.is_none();
            let quiet = querying.load(Ordering::SeqCst) == 0 && crate::stream::drained();
            hand.advance(&mut node, now(), !altering.is_empty(), quiet, drained, &mut outs, &mut released);
            if hand.holding() {
                // Reads wait here with the writes, for the next Peacekeeper.
                shelf.clear();
            }
        }
        keep.leader_term.store(if node.is_leader() { node.term() } else { 0 }, Ordering::Release);
        confirming.release(store.applied(), node.is_leader(), &mut outs);
        let mut outs = outs.into_iter().peekable();
        while let Some(out) = outs.next() {
            match out {
                out @ (Output::Ack { .. } | Output::Reject { .. }) => {
                    decisions::Writes {
                        sql_inflight: &mut sql_inflight, pending: &mut pending, acked: &mut acked,
                        overlay: &mut overlay, shelf: &shelf, confirming: &mut confirming, joining: &mut joining,
                        deferred: &mut deferred, proving: &mut proving, client_addr: &client_addr,
                    }.respond(out, &node, store.applied(), now);
                }
                Output::ReturnHeartbeat { to, msg } => {
                    if node.is_leader() && msg.term() == node.term() {
                        keep.routes[&to].send(msg);
                    }
                }
                Output::Send { to, msg } => {
                    if let Some(tx) = peers.get(&to) {
                        // An empty Append is a heartbeat: the send thread may repeat it.
                        let hb = match &msg {
                            Message::Append { term, entries, .. } if entries.is_empty() => *term,
                            _ => 0,
                        };
                        // (To a peer not proven new: nothing it would refuse.)
                        let msg = match keep.proven_new.get(&to).is_some_and(|n| n.load(Ordering::Acquire)) {
                            true => Some(msg),
                            false => crate::codec::for_old(msg),
                        };
                        if let Some(msg) = msg {
                            if let Message::Append { term, entries, .. } = &msg {
                                if entries.iter().any(|e| e.payload.as_ref().is_some_and(|p| p.len() >= nadb_core::LARGE_PAYLOAD)) {
                                    keep.routes[&to].begin(*term, entries.last().unwrap().index);
                                }
                            }
                            let _ = tx.try_send((Instant::now(), Frame::new(msg), hb)); // full or down: drop, the protocol retries
                        }
                    }
                }
                Output::SaveHardState(h) => {
                    let n = wal::save_hard_state(&opts.dir, &h).unwrap_or_else(|e| die(&format!("saving hard state: {}", e)));
                    send_disk(&disk_tx, DiskOp::Voted(n));
                }
                Output::SavePromise(us) => {
                    if let Some(n) = wal::save_promise(&opts.dir, us).unwrap_or_else(|e| die(&format!("saving the promise: {}", e))) {
                        send_disk(&disk_tx, DiskOp::Voted(n));
                    }
                }
                Output::AppendLog { entries } => send_disk(&disk_tx, append_op(entries, &mut outs)),
                Output::TruncateLog { from } => send_disk(&disk_tx, DiskOp::Truncate(from)),
                Output::Flush { seq } => send_disk(&disk_tx, DiskOp::Flush { entries: Vec::new(), seq }),
                Output::Apply { entry } => {
                    if node.is_leader() && entry.index == store.applied() + 1 && !worker.busy() && !large::large(&entry) {
                        what = "applying log entries";
                        apply_one!(entry, None);
                    }
                }
                Output::Rollback { to } => {
                    // The core has already truncated the tail. Any earlier
                    // unpublished prefix remains in the log in order.
                    eprintln!("nadb: rolling the state back to index {} (failures beyond the durability guarantee)", to);
                    shelf.clear();
                    store.rollback(to).unwrap_or_else(|e| die(&format!("store rollback: {}", e)));
                    tables_at = store.applied();
                    terms = crate::rules::Terms::from(node.term_of(tables_at));
                    send_disk(&disk_tx, DiskOp::StoreIs(store.durable_number()));
                    overlay.clear();
                    DEFINED.store(0, Ordering::Release);
                    fail_deferred(&mut deferred);
                    joining.iter_mut().for_each(|j| j.failed |= j.depends_on.is_some());
                    catalog = None;
                    forget_catalog(&shared_catalog);
                    crate::mysql::typed::moved_all(tables_at);
                    crate::accounts::changed();
                    APPLIED.store(tables_at, Ordering::Release);
                }
                Output::LogBase { index, term } => send_disk(&disk_tx, DiskOp::Base(index, term, store.durable_number())),
                Output::FetchSnapshot { from, index, .. } => {
                    if install.is_none() {
                        if let Some(addr) = client_addr.get(&from).cloned() {
                            eprintln!("nadb: log is behind node {}'s log base {}: copying its state", from, index);
                            install = Some(Install::Fetching);
                            let (ev_tx, dir) = (ev_tx.clone(), opts.dir.clone());
                            let started = nadb_store::threads::detached(thread::Builder::new().name("snapshot-fetch".into()), move || {
                                    let result = crate::copyroom::fetch(&addr, &dir).map_err(|e| e.to_string());
                                    let _ = ev_tx.send(Ev::SnapFetched { index, result });
                                });
                            if let Err(e) = started {
                                // Taken up at the loop's next turn, as a failed fetch.
                                no_thread("snapshot-fetch", &e);
                                released.push_back(Ev::SnapFetched { index, result: Err("no thread to fetch it".into()) });
                            }
                        }
                    }
                }
            }
        }
        if let Some((entry, notes)) = worker.finish(&mut store) {
            what = "publishing a log entry";
            apply_one!(entry, Some(notes));
        }
        if !worker.busy() && large::behind(&node, &store) && !matches!(install, Some(Install::Draining { .. } | Install::Committing)) {
            let t0 = Instant::now();
            // Give peers another turn after 5 ms of small entries. A large
            // one starts exactly where that prefix ends. Permit a pending
            // flush to catch up before reserving another active root.
            while large::behind(&node, &store) && !store.backlogged() {
                let entry = node.entry(store.applied() + 1).expect("unpublished log entry was compacted").clone();
                if large::large(&entry) {
                    what = "starting a private merge";
                    let batch = overlay.take(entry.index, entry.term);
                    worker.start(&mut store, entry, batch);
                    break;
                }
                what = "applying log entries";
                apply_one!(entry, None);
                if t0.elapsed() >= Duration::from_millis(5) {
                    break;
                }
            }
        }
        // The new state for the reads that come (own.rs), by the rules of a
        // read that this loop takes up: all that anyone was told of is in it,
        // the catalog is the one of it, and after the view a lease holds.
        if shelf.wants() && !hand.holding() && node.role() == Role::Leader && install.is_none() && !accounts_changed
            && catalog.as_ref().is_some_and(|c| c.judged.is_some()) && decisions::caught_up(store.applied(), acked, &overlay)
        {
            if let Ok(view) = store.view(store.applied()) {
                let (gen, cat) = match &*shared_catalog.lock().unwrap_or_else(|p| p.into_inner()) {
                    (g, c) => (*g, c.clone()),
                };
                if let (Some(cat), nadb_core::ReadProof::Lease { .. }) = (cat.filter(|c| c.unfinished.is_none()), node.read_proof(now())) {
                    shelf.put(crate::own::Ready { since: Instant::now(), view, cat, gen, tables_at, term: node.term(), limit: read_round_limit(opts.election_ms) });
                }
            }
        }
        if node.term() != seen_term {
            let quiet: Vec<String> = heard.iter().map(|(id, t)| format!("{}:{}ms", id, t.elapsed().as_millis())).collect();
            if seen_term != 0 {
                eprintln!("nadb: term {} -> {}: now {}, leader {}; last heard from peers {}", seen_term, node.term(), role_name(&node), node.leader_hint().map(|l| l.to_string()).unwrap_or("none".into()), quiet.join(" "));
            }
            seen_term = node.term();
        }
        // (None while a snapshot takes this store's place: its files would
        // land in the new one.)
        let jobs = if matches!(install, Some(Install::Committing)) { Vec::new() } else { store.take_jobs_upto(node.durable_index()) };
        for job in jobs {
            let tx = &job_txs[match job {
                Job::Flush { .. } => 0,
                Job::Compact { .. } => 1,
                Job::Manifest { .. } => 2,
            }];
            if tx.send(job).is_err() {
                die("store thread stopped");
            }
        }
    }
}

/// There once no table held a row that `look_for_spaces` looks for.
const SPACES_LOOKED: &str = "char-spaces-looked";

/// Tell of the rows an older version wrote with spaces at the end of a CHAR
/// (nadb_sql::upkeep), beside all other work. A node looks when it first
/// becomes the Peacekeeper, from when on all rows are written as they
/// should be, and not again once there are none.
fn look_for_spaces(view: nadb_store::View, cat: &Catalog, done: std::path::PathBuf) {
    if done.exists() {
        return;
    }
    let tables: Vec<_> = cat.all().filter(|t| nadb_sql::upkeep::may_hold_spaces(t)).cloned().collect();
    let started = nadb_store::threads::detached(thread::Builder::new().name("char-spaces".into()).stack_size(SMALL_STACK), move || {
        crate::prio::background();
        let mut clean = true;
        for t in tables {
            let mut n = 0u64;
            for (_, v) in view.clone().range(&nadb_sql::catalog::prefix(t.id, 0), Some(&nadb_sql::catalog::prefix(t.id, 1))) {
                n += nadb_sql::upkeep::holds_spaces(&t, &v) as u64;
            }
            if n > 0 {
                clean = false;
                eprintln!("nadb: {}: {}", t.name, nadb_sql::upkeep::spaces_told(&t, n));
            }
        }
        if clean {
            let _ = std::fs::write(&done, "");
        }
    });
    if let Err(e) = started {
        no_thread("char-spaces", &e);
    }
}

/// Row count and order-free content sum of a table's rows over the named
/// columns (positions in `idx`), as nadb_sql::canon defines them.
fn checksum_json(t: &nadb_sql::catalog::TableDef, idx: &[usize], view: nadb_store::View, name: &str, at: u64) -> String {
    let (from, end) = (nadb_sql::catalog::prefix(t.id, 0), nadb_sql::catalog::prefix(t.id, 1));
    let mut sum = nadb_sql::canon::Sum::default();
    let mut buf = Vec::new();
    for (k, v) in view.range(&from, Some(&end)) {
        match nadb_sql::value::row_decode(&v, t.columns.len()) {
            Ok(vals) => sum.add(idx.iter().map(|&i| (&t.columns[i].kind, &vals[i])), &mut buf),
            Err(e) => {
                return format!("{{\"ok\":false,\"error\":\"corrupt\",\"detail\":\"{} at key {}\"}}", esc(&e), hex(&k));
            }
        }
    }
    format!("{{\"ok\":true,\"table\":\"{}\",\"rows\":{},\"sum\":\"{:016x}\",\"at\":{}}}", esc(name), sum.rows, sum.sum, at)
}

fn count_range(t: &nadb_sql::catalog::TableDef) -> (Vec<u8>, Vec<u8>) {
    nadb_sql::catalog::count_range(t, |_| true, false)
}

/// Threads for preparing one INSERT: the cores but one (the loop's).
fn prep_threads() -> usize {
    // (Fewer under an address-space limit, limits.rs.)
    nadb_store::cpu::slots()
}

fn prepare_on_threads(ins: &nadb_sql::ast::Insert, shared: &SharedCatalog, s: &Session) -> Option<(u64, exec::Prepared)> {
    let (gen, cat) = {
        let g = shared.lock().unwrap_or_else(|p| p.into_inner());
        (g.0, g.1.clone()?)
    };
    if bulk_words(ins, &cat, s) {
        return None;
    }
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
    let now = Ctx::new(wall, 1).now;
    // Errors are left to the loop's serial path, which words them the same.
    // (The salt: the random part of a keyless table's row ids.)
    exec::prepare_insert(ins, &cat, s, &now, prep_threads(), random_seed()).ok().flatten().map(|p| (gen, p))
}

/// A change to the catalog was applied: prepared rows built against the old
/// one must not be used.
fn forget_catalog(shared: &SharedCatalog) {
    let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
    g.0 += 1;
    g.1 = None;
}

/// The last log entry whose writes this node holds, and the last one that a
/// connection of this node changed a table with: until it is held too (a
/// follower gets it a moment later) the catalog here is an old one.
static APPLIED: AtomicU64 = AtomicU64::new(0);
pub static DEFINED: AtomicU64 = AtomicU64::new(0);

/// Has any table row security, as far as this node knows?
pub static ROW_SECURITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn publish_catalog(shared: &SharedCatalog, cat: &Catalog) {
    let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
    if g.1.is_none() {
        ROW_SECURITY.store(cat.acl.security.values().any(|s| s.enabled), Ordering::Relaxed);
        g.1 = Some(std::sync::Arc::new(cat.clone()));
    }
}

fn too_old(horizon: u64) -> String {
    format!("{{\"ok\":false,\"error\":\"too_old\",\"detail\":\"history before index {} has been collected\",\"horizon\":{}}}", horizon, horizon)
}

/// Smallest key greater than every key starting with `p` (None = no upper bound).
fn prefix_end(p: &[u8]) -> Option<Vec<u8>> {
    let mut e = p.to_vec();
    while let Some(last) = e.pop() {
        if last < 0xff {
            e.push(last + 1);
            return Some(e);
        }
    }
    None
}

/// A thread that the node cannot do without. If an error inside it ends it,
/// the node stops and says so: another one takes over. (The store hands out
/// one job of each kind and waits for it. With its thread gone it waited for
/// ever, and the node went on confirming writes until one hung.)
fn needed(name: String, stack: usize, work: impl FnOnce() + Send + 'static) {
    let of = name.clone();
    thread::Builder::new()
        .name(name)
        .stack_size(stack)
        .spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
                die(&format!("the thread {of} ended by an error (see the line above). This node stops, as it cannot work without it; others take over if they can"));
            }
        })
        .unwrap();
}

/// A thread that takes connections for as long as the node runs. If an error
/// inside it ends it, it is told and begins again with the same open port: the
/// data is not touched by it, so the node need not stop. (It went on without:
/// nobody could connect, and nothing said so.)
pub(crate) fn kept(name: &str, stack: usize, work: impl Fn() + Send + 'static) {
    let of = name.to_string();
    thread::Builder::new()
        .name(name.into())
        .stack_size(stack)
        .spawn(move || loop {
            let why = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(&work)) {
                Ok(()) => "it returned".into(),
                Err(p) => panic_text(&*p),
            };
            eprintln!("nadb: the thread {of} ended by an error ({why}); it is started again");
            // (Not as fast as it can, if it ends at once each time.)
            thread::sleep(Duration::from_millis(100));
        })
        .unwrap();
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown".into())
}

// One trip through the queue for an append and its own flush. Never look
// past another output or change which writes a flush covers.
fn append_op(entries: Vec<Entry>, outs: &mut std::iter::Peekable<impl Iterator<Item = Output>>) -> DiskOp {
    match outs.next_if(|o| matches!(o, Output::Flush { .. })) {
        Some(Output::Flush { seq }) => DiskOp::Flush { entries, seq },
        _ => DiskOp::Append(entries),
    }
}

#[test]
fn only_an_immediately_following_flush_shares_the_disk_request() {
    let entry = Entry::new(2, 9, vec![1, 2]);
    let mut outs = vec![Output::Flush { seq: 7 }, Output::Flush { seq: 8 }].into_iter().peekable();
    let op = append_op(vec![entry.clone()], &mut outs);
    assert!(matches!(op, DiskOp::Flush { entries, seq: 7 } if entries == [entry.clone()]));
    assert_eq!(outs.next(), Some(Output::Flush { seq: 8 }));

    let later = [Output::TruncateLog { from: 9 }, Output::Flush { seq: 9 }];
    let mut outs = later.clone().into_iter().peekable();
    assert!(matches!(append_op(vec![entry.clone()], &mut outs), DiskOp::Append(es) if es == [entry]));
    assert!(outs.eq(later));
}

#[test]
fn flush_replies_cover_the_append_and_respect_a_truncate() {
    let dir = std::env::temp_dir().join(format!("nadb-flush-order-{}", std::process::id()));
    let (wal, _, _) = Wal::open(&dir).unwrap();
    let (disk, rx) = mpsc::sync_channel(4);
    let (ev, replies) = mpsc::sync_channel(0);
    let writer = thread::spawn(move || disk_loop(wal, rx, ev));
    let check = |want, last| {
        assert!(matches!(replies.recv_timeout(Duration::from_secs(10)), Ok(Ev::Flushed { seq }) if seq == want));
        let log = wal::look(&nadb_store::still::Still::from(&dir)).unwrap();
        assert_eq!(log.damage, None);
        assert_eq!(log.last, last);
        assert_eq!(log.synced, last.0);
    };

    let first = Entry::new(1, 1, vec![1]);
    let mut outs = [Output::Flush { seq: 7 }].into_iter().peekable();
    send_disk(&disk, append_op(vec![first.clone()], &mut outs));
    check(7, (1, 1));

    // The flush after a conflicting tail was cut must see only the prefix.
    send_disk(&disk, DiskOp::Append(vec![Entry::new(1, 2, vec![2])]));
    send_disk(&disk, DiskOp::Truncate(2));
    send_disk(&disk, DiskOp::Flush { entries: Vec::new(), seq: 8 });
    check(8, (1, 1));

    let replacement = Entry::new(2, 2, vec![3]);
    send_disk(&disk, DiskOp::Flush { entries: vec![replacement.clone()], seq: 9 });
    check(9, (2, 2));
    drop(disk);
    writer.join().unwrap();
    assert_eq!(Wal::open(&dir).unwrap().2, [first, replacement]);
    std::fs::remove_dir_all(dir).unwrap();
}

fn send_disk(tx: &SyncSender<DiskOp>, op: DiskOp) {
    if tx.send(op).is_err() {
        die("disk thread stopped");
    }
}

fn disk_loop(mut wal: Wal, rx: Receiver<DiskOp>, ev: SyncSender<Ev>) {
    // The mark of how far the log is synced is itself synced only once
    // nothing comes for a while. (Else the next records carry it.)
    let quiet = Duration::from_millis(100);
    loop {
        let next = if wal.mark_waits() { rx.recv_timeout(quiet) } else { rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected) };
        let op = match next {
            Ok(op) => op,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                wal.sync_mark().unwrap_or_else(|e| die(&format!("disk error: {}", e)));
                continue;
            }
            Err(_) => return,
        };
        let r = match op {
            DiskOp::Append(es) => wal.append(&es),
            DiskOp::Truncate(from) => wal.truncate(from),
            DiskOp::Base(index, term, number) => wal.set_base((index, term), number),
            DiskOp::Voted(counter) => wal.voted(counter),
            DiskOp::StoreIs(number) => wal.store_is(number),
            DiskOp::Install(index, term) => wal.install_base((index, term)).map(|_| {
                let _ = ev.send(Ev::BaseInstalled { index, term });
            }),
            DiskOp::Flush { entries, seq } => wal.append(&entries).and_then(|_| wal.sync()).map(|_| {
                let _ = ev.send(Ev::Flushed { seq });
            }),
            DiskOp::Stop(done) => wal.sync().and_then(|_| wal.sync_mark()).map(|_| {
                let _ = done.send(());
            }),
        };
        if let Err(e) = r {
            // Fail-stop: a node that cannot trust its disk must not continue.
            die(&format!("disk error: {}", e));
        }
    }
}

/// A frame for a peer: when it was queued, its bytes, and the term if it is
/// a heartbeat (an empty Append), else 0.
type Outgoing = (Instant, Frame, u64);

/// What the send threads know of the event loop, to repeat heartbeats while
/// it is busy for a moment.
///
/// A Peacekeeper whose loop is stuck in one long turn sends nothing, and
/// followers start an election after 150-300 ms although nothing is wrong:
/// eight concurrent 10,000-row INSERTs under a 1-CPU cap stretched turns to
/// 200+ ms and the cluster changed leader during the load (and every write
/// in flight failed with it). The send thread repeats the last heartbeat of
/// the current term when nothing went out for a heartbeat interval. Raft
/// takes a duplicated Append as it is (everything is max-merged; stale
/// refusals are ignored). It stops when the node is no longer Peacekeeper
/// in that term (a Peacekeeper that loses its quorum steps down in the same
/// term, and its followers must then be free to elect), and when the loop
/// has not started a turn for a second, so a hung node is still replaced.
#[derive(Default)]
struct Keepalive {
    origin: u64,
    routes: BTreeMap<NodeId, Arc<heartbeat::Route>>,
    since: StartInstant,
    /// The loop waits for an event: a peer's message must wake it.
    asleep: std::sync::atomic::AtomicBool,
    /// `since`-relative time the loop last started a turn.
    loop_ms: AtomicU64,
    /// The term while this node is Peacekeeper, 0 otherwise (as of the start
    /// of the loop's current turn).
    leader_term: AtomicU64,
    /// Until when (boot_us) this node's lease holds, u64::MAX while its
    /// voters are of a version before the lease, 0 without one: a named
    /// lock is granted only before it (P505), as a read is answered.
    lease_until: AtomicU64,
    /// Leading with voters of a version before the lease (ReadProof::AsBefore).
    as_before: std::sync::atomic::AtomicBool,
    /// The generation named locks are given in: one more each time this node
    /// stops being sure it leads (a lease ends, a term changes). Locks of an
    /// older one are gone, also if it leads again (P505).
    lock_epoch: AtomicU64,
    /// A lock function saw the generation end before the loop did.
    lock_lapsed: std::sync::atomic::AtomicBool,
    /// The highest real term in any message received from a peer, set by the
    /// reader threads as messages arrive: repeats stop the moment a higher
    /// term is seen, even while the loop is still in the turn that steps
    /// down (review of f1afac6: 7 old-term heartbeats over 69 ms otherwise).
    streams: Arc<crate::stream::Gate>,
    /// When each peer was last heard from (`since`-relative ms, 0 = never),
    /// set by the reader threads. Repeats need a majority heard within
    /// KEEPALIVE_QUORUM: a Peacekeeper cut off from its replies must not
    /// keep its followers from electing while its loop is too busy to run
    /// the quorum check (review of f1afac6).
    heard: BTreeMap<NodeId, AtomicU64>,
    /// Peers proven to know the read lease's fields, by what came over
    /// their present link to us (docs/16-read-lease.md, "Wire and old
    /// nodes"): until then they are sent nothing older nodes refuse.
    proven_new: BTreeMap<NodeId, std::sync::atomic::AtomicBool>,
    voters: usize,
}

impl Keepalive {
    fn majority_heard(&self) -> bool {
        let now = self.since.elapsed().as_millis() as u64;
        let recent = self.heard.values().filter(|a| {
            let t = a.load(Ordering::Relaxed);
            t > 0 && now.saturating_sub(t) < KEEPALIVE_QUORUM
        });
        1 + recent.count() > self.voters / 2
    }
}

struct StartInstant(Instant);
impl Default for StartInstant {
    fn default() -> Self {
        StartInstant(Instant::now())
    }
}
impl StartInstant {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A link between nodes that acknowledges nothing for so long is made anew: a
/// new one works as soon as the network does, the old one only when TCP next
/// tries, which it does ever more seldom (6 s after a cut of 9).
const PEER_GONE: Duration = Duration::from_secs(2);
const KEEPALIVE_EVERY: Duration = Duration::from_millis(30);
const KEEPALIVE_FOR: u64 = 1_000;
const KEEPALIVE_QUORUM: u64 = 300;

fn outbound(addr: String, my_id: NodeId, to: NodeId, rx: Receiver<Outgoing>, keep: Arc<Keepalive>, ev: SyncSender<PeerEvent>, wake: SyncSender<Ev>) {
    let mut last_hb: Option<(u64, Vec<u8>)> = None;
    // How long a message sat in this queue before it went out (logged at
    // most once a second, over 100 ms): heartbeats behind log entries.
    let mut noted = Instant::now() - Duration::from_secs(10);
    let mut note = |queued: Instant, len: usize, bytes: usize| {
        let w = queued.elapsed();
        if w >= Duration::from_millis(100) && noted.elapsed() >= Duration::from_secs(1) {
            noted = Instant::now();
            eprintln!("nadb: a message to {} waited {} ms in the send queue ({} queued behind it, {} bytes)", addr_label(&addr), w.as_millis(), len, bytes);
        }
    };
    loop {
        let stream = match crate::link::connect(&addr, crate::link::Role::Peer, Duration::from_millis(300)) {
            Ok(s) => s,
            Err(e) => {
                let wrong = e.kind() == std::io::ErrorKind::PermissionDenied;
                if wrong || e.kind() == std::io::ErrorKind::UnexpectedEof {
                    crate::link::say(&addr, &format!("cannot talk to the node at {}: {}", addr_label(&addr), e));
                }
                while rx.try_recv().is_ok() {} // drop what queued while the peer was away
                thread::sleep(Duration::from_millis(if wrong { 1000 } else { 100 }));
                continue;
            }
        };
        let _ = stream.sock().set_write_timeout(Some(Duration::from_secs(2)));
        crate::locks::give_up_after(stream.sock(), PEER_GONE);
        let _return_reader = heartbeat::outgoing(&stream, to, &keep, &ev, &wake);
        let mut w = BufWriter::with_capacity(256 * 1024, Counted(stream, &SENT_PEERS));
        if write_frame(&mut w, &crate::order::greeting(my_id)).is_err() {
            continue;
        }
        let mut wrote = Instant::now();
        'conn: loop {
            let (q, first, hb) = match rx.recv_timeout(KEEPALIVE_EVERY) {
                Ok(m) => m,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let loop_age = (keep.since.elapsed().as_millis() as u64).saturating_sub(keep.loop_ms.load(Ordering::Relaxed));
                    match &last_hb {
                        Some((t, frame))
                            if wrote.elapsed() >= KEEPALIVE_EVERY
                                && *t == keep.leader_term.load(Ordering::Relaxed)
                                && *t >= keep.streams.heard.load(Ordering::Acquire)
                                && keep.majority_heard()
                                && loop_age < KEEPALIVE_FOR =>
                        {
                            if write_frame(&mut w, frame).is_err() || w.flush().is_err() {
                                break 'conn;
                            }
                            wrote = Instant::now();
                        }
                        _ => {}
                    }
                    continue;
                }
            };
            if hb != 0 {
                last_hb = Some((hb, first.heartbeat().to_vec()));
            }
            note(q, 0, first.len());
            if oversize(first.len()) {
                continue;
            }
            if first.write(&mut w).is_err() {
                break 'conn;
            }
            loop {
                match rx.try_recv() {
                    Ok((q, m, hb)) => {
                        if hb != 0 {
                            last_hb = Some((hb, m.heartbeat().to_vec()));
                        }
                        note(q, 0, m.len());
                        if oversize(m.len()) {
                            continue;
                        }
                        if m.write(&mut w).is_err() {
                            break 'conn;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
            if w.flush().is_err() {
                break 'conn;
            }
            wrote = Instant::now();
        }
    }
}

/// Answer on a thread of its own. If none can be started (a process or
/// address-space limit) the request is refused as busy, which clients try
/// again; it ended the whole node once (scan report on 1f48d7e).
/// A SELECT run within the bounds of a try (quick.rs).
struct TryRead<'a> {
    stmt: &'a Stmt,
    opts: &'a mut SqlOpts,
    db: &'a str,
    view: &'a nadb_store::View,
    cat: &'a Catalog,
    acl: &'a nadb_sql::acl::Acl,
    gen: u64,
    proven: Option<(u64, u64)>,
    asked: Instant,
    due: Option<Instant>,
    wall: u64,
    seed: u64,
    stream: Option<&'a Arc<crate::stream::Control>>,
    reply: &'a crate::answer::Reply,
    /// Look at its plan first, whether it reads too many rows.
    plan: bool,
    /// So many it may read.
    rows: usize,
}

impl TryRead<'_> {
    /// Ok: it is answered. Else nothing is left of it, and it took so long.
    fn run(self) -> Result<(), Duration> {
        let TryRead { stmt, opts, db, view, cat, acl, gen, proven, asked, due, wall, seed, stream, reply, plan, rows } = self;
        let Stmt::Select(sel) = stmt else { return Err(Duration::ZERO) };
        let (t0, at, stop, tally) = (Instant::now(), view.at, opts.stop.clone(), opts.tally.clone());
        let mut ctx = Ctx::new(wall, seed);
        let (mut spent, mut sent) = (plan.then(crate::quick::Spent::from_now), false);
        // (One that may turn out long keeps to the CPU of the long ones.)
        let _cpu = (rows > crate::quick::ROWS).then(nadb_store::cpu::Share::join);
        let found = crate::quick::tried(rows, asked, due, &stop, tally.as_deref(), &mut ctx, |ctx| {
            opts.check(stmt, cat, acl, Some(gen), db).ok()?;
            let mut session = opts.session(db);
            if !nadb_sql::query::light::is_light(sel, cat, &session) {
                return None;
            }
            session.served = nadb_sql::session::Served { proven, applied: Some(at) };
            let (vr, own, none) = (ViewReader::new(view.clone()), Batch::default(), HashMap::new());
            // (On a connection's own thread the first rows say it: to plan
            // each short one twice took a fifth more CPU. For one that may
            // read many rows that is little, and a try in vain is much.)
            if plan && nadb_sql::query::light::is_long(sel, cat, &vr, &session, rows, &|a, b| view.at_least(a, b, rows)) {
                return None;
            }
            let rd = TxReader { base: &vr, batch: &own, reserved: &none, log: None };
            if !plan {
                // (To look whether it is a short one wastes little.)
                spent = Some(crate::quick::Spent::from_now());
            }
            // Typed rows for a local port, if they fit one page.
            let Some(c) = stream.filter(|_| reply.local()) else { return crate::quick::run(sel, cat, &rd, ctx, &session) };
            let mut page = crate::stream::Output::page(reply.clone(), c.clone(), at);
            let mut rs = nadb_sql::query::stream::select_to(sel, cat, &rd, ctx, &session, &mut page).ok()?;
            page.whole(&mut rs).ok()?;
            if page.started() {
                sent = true;
                page.finish(Ok(rs), &ctx.more);
                return Some(Default::default());
            }
            Some(rs)
        });
        if let Some(rs) = found.filter(|_| !sent) {
            reply.gives(rs.rows.len() as u64);
            let _ = reply.send(result_json(&rs, at, t0.elapsed().as_millis(), &ctx.more));
            sent = true;
        }
        if sent { Ok(()) } else { Err(spent.map_or(Duration::ZERO, |s| s.so_far())) }
    }
}

fn wall_us() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0)
}

fn on_thread(name: &str, reply: crate::answer::Reply, work: impl FnOnce(crate::answer::Reply) + Send + 'static) {
    let refused = reply.clone();
    if let Err(e) = crate::limits::thread(name, crate::STACK, move || work(reply)) {
        no_thread(name, &e);
        let _ = refused.send("{\"ok\":false,\"error\":\"busy\",\"detail\":\"the server cannot start another thread now; try again\"}".into());
    }
}

/// Log that a thread could not be started, at most once a second.
pub(crate) fn no_thread(name: &str, e: &std::io::Error) {
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
        *last = Some(Instant::now());
        eprintln!("nadb: cannot start a {} thread: {}", name, e);
    }
}

/// How many reads run at once, and how many more may wait for a thread.
const QUERY_THREADS: usize = 16;
const QUERIES_WAITING: usize = 1000;
/// Base wait for writes and internal requests. Reads have no fixed lifetime.
const SQL_WAIT: Duration = Duration::from_secs(120);
/// How often it is told that its statement still runs or waits (a space).
const SIGN: Duration = Duration::from_secs(30);

/// Threads that run reads, started with the server and kept: under an
/// address-space limit a thread per query could not always be started, and
/// the read was refused (review of 5dd197f). With fewer than `n` the work
/// waits its turn.
fn query_threads(n: usize, line: &Arc<Line>, step: fn(&Line)) {
    for i in 0..n {
        let line = line.clone();
        let started = thread::Builder::new().name("query".into()).spawn(move || {
            crate::prio::background();
            loop {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(&line)));
            }
        });
        match started {
            Ok(_) => {}
            Err(e) if i == 0 => die(&format!("cannot start a query thread: {}", e)),
            Err(e) => {
                no_thread("query", &e);
                break;
            }
        }
    }
}

type AnswerWork = (usize, crate::answer::Reply, Box<dyn FnOnce() -> String + Send>);
static ANSWERS_WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Send an answer built by `make`: on this thread when it is small, else on
/// a background thread. Turning a 15 MiB value into JSON took the loop
/// 37-73 ms per GET (the read itself 2 ms), and six such GETs at once on
/// one CPU stretched turns to 0.9 s (review of f1afac6). What `make` owns
/// is already copied out of the store, so it needs nothing from the loop.
fn off_loop(bytes: usize, reply: crate::answer::Reply, make: impl FnOnce() -> String + Send + 'static) {
    // A fixed pool of 4 (review of 4a6d60b: one thread per answer had no
    // cap), and at most 256 MiB of answers waiting for it; past that a
    // large read is refused as busy (retryable) rather than held in memory.
    let max_waiting = crate::answer::budget();
    // Retrying can free a worker or a pending answer, never make this
    // GET value or these SCAN keys and values fit by themselves.
    if bytes > max_waiting {
        let _ = reply.send(format!(r#"{{"ok":false,"error":"too_large","detail":"GET or SCAN needs {bytes} bytes, the limit is {max_waiting} bytes"}}"#));
        return;
    }
    if bytes < 64 * 1024 {
        let _ = reply.send(make());
        return;
    }
    // Inputs waiting to be formatted plus answers not yet written (answer.rs)
    // share one budget.
    if ANSWERS_WAITING.fetch_add(bytes, Ordering::AcqRel) + bytes > max_waiting || !crate::answer::room(ANSWERS_WAITING.load(Ordering::Acquire)) {
        ANSWERS_WAITING.fetch_sub(bytes, Ordering::AcqRel);
        let _ = reply.send("{\"ok\":false,\"error\":\"busy\",\"detail\":\"too many large answers being built; try again\"}".into());
        return;
    }
    if let Err(mpsc::SendError((n, reply, _))) = answer_pool().lock().unwrap_or_else(|p| p.into_inner()).send((bytes, reply, Box::new(make))) {
        ANSWERS_WAITING.fetch_sub(n, Ordering::AcqRel);
        let _ = reply.send("{\"ok\":false,\"error\":\"busy\",\"detail\":\"no thread for the answer; try again\"}".into());
    }
}

/// Both GET and SCAN pass the input size to the same formatter. Hold the
/// worker at the exact limit to distinguish contention from an impossible fit.
#[test]
fn text_answer_budget_boundary() {
    let budget = crate::answer::budget();
    let (release, wait) = mpsc::channel();
    let (tx, rx) = crate::answer::channel();
    off_loop(budget, tx, move || {
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        "at the limit".into()
    });
    let refused = |bytes| {
        let (tx, rx) = crate::answer::channel();
        off_loop(bytes, tx, || panic!("a refused answer must not be formatted"));
        rx.recv_timeout(Duration::from_secs(2)).unwrap().into_string()
    };
    let busy = refused(crate::answer::LARGE);
    let over = refused(budget + 1);
    release.send(()).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap().as_str(), "at the limit");
    assert_eq!(ANSWERS_WAITING.load(Ordering::Acquire), 0);
    assert_eq!(crate::field(&busy, "error"), Some("busy"));
    for message in [over, refused(budget + 1)] {
        assert_eq!(crate::field(&message, "error"), Some("too_large"), "{message}");
        assert!(!message.contains("try again"));
    }
}

/// An error while an answer is written ends that answer and no thread; the
/// listeners begin again.
#[cfg(test)]
#[test]
fn what_ends_by_an_error_does_not_stay_away() {
    use std::{io::Read, net::TcpStream};
    for i in 0..9 {
        let (tx, rx) = crate::answer::channel();
        off_loop(crate::answer::LARGE, tx, move || if i < 8 { panic!("no \"answer\" {i}") } else { "written".into() });
        let got = loop {
            // (Another test may fill the pool at this moment.)
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(t) => break t.into_string(),
                Err(e) => panic!("answer {i}: {e}"),
            }
        };
        if crate::field(&got, "error") == Some("busy") {
            continue;
        }
        assert!(if i < 8 { got.contains("could not be written") } else { got == "written" }, "{got}");
    }
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = l.local_addr().unwrap();
    kept("test-listen", SMALL_STACK, move || for mut s in l.incoming().flatten() {
        let mut b = [0];
        let _ = s.read_exact(&mut b);
        assert!(b[0] != b'!', "a bad one");
        let _ = s.write_all(b"yes");
    });
    for say in [b"!", b"?", b"!", b"!", b"?"] {
        let mut s = TcpStream::connect(at).unwrap();
        s.write_all(say).unwrap();
        let mut got = String::new();
        let _ = s.read_to_string(&mut got);
        assert_eq!(got, if say == b"?" { "yes" } else { "" });
    }
}

/// The pool's threads, started with the server so that they are there.
fn answer_pool() -> &'static std::sync::Mutex<mpsc::Sender<AnswerWork>> {
    use std::sync::{Mutex, OnceLock};
    static POOL: OnceLock<Mutex<mpsc::Sender<AnswerWork>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<AnswerWork>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..4 {
            let rx = rx.clone();
            thread::Builder::new().name("answer".into()).stack_size(SMALL_STACK).spawn(move || {
                crate::prio::background();
                loop {
                    let next = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                    let Ok((n, reply, make)) = next else { return };
                    // (One answer that fails is its client's alone: with its
                    // thread gone the next ones waited for ever.)
                    let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).unwrap_or_else(|p| {
                        let why = panic_text(&*p);
                        eprintln!("nadb: an answer could not be written ({why})");
                        format!(r#"{{"ok":false,"error":"internal","detail":"the answer could not be written ({})"}}"#, esc(&why))
                    });
                    ANSWERS_WAITING.fetch_sub(n, Ordering::AcqRel);
                    let _ = reply.send(text);
                }
            })
            .unwrap();
        }
        Mutex::new(tx)
    })
}

fn addr_label(a: &str) -> &str {
    a
}

fn peer_listener(l: TcpListener, ev: SyncSender<PeerEvent>, wake: SyncSender<Ev>, ids: Vec<NodeId>, keep: Arc<Keepalive>) {
    let gate = crate::link::Gate::new(crate::limits::unproven());
    for stream in l.incoming().flatten() {
        let (ev, wake, ids, keep) = (ev.clone(), wake.clone(), ids.clone(), keep.clone());
        crate::link::admit(&gate, stream, crate::link::Role::Peer, move |stream, proven| peer(stream, proven, ev, wake, ids, keep));
    }
}

/// One connection to the peer port, on a thread of its own.
fn peer(stream: Stream, proven: Option<NodeId>, ev: SyncSender<PeerEvent>, wake: SyncSender<Ev>, ids: Vec<NodeId>, keep: Arc<Keepalive>) {
    let started = nadb_store::threads::detached(thread::Builder::new().name("peer".into()).stack_size(SMALL_STACK), move || {
        let _ = stream.sock().set_nodelay(true);
        let return_stream = stream.clone();
        crate::locks::give_up_after(stream.sock(), PEER_GONE);
        if crate::link::wants_handshake(&stream) {
            return;
        }
        let mut r = BufReader::with_capacity(256 * 1024, stream);
        let Ok(hello) = read_frame(&mut r) else { return };
        let Some(from) = crate::order::greeted(&hello) else {
            crate::link::say("order", &format!("refusing a node: {}", crate::order::ANOTHER));
            return;
        };
        if !keep.routes.contains_key(&from) || !ids.contains(&from) || proven.is_some_and(|p| p != from) {
            return;
        }
        // What this link proves of the peer's version ends with it, here
        // and in the core (PeerEvent::Link, after its last message).
        static LINKS: AtomicU64 = AtomicU64::new(1);
        let link = LINKS.fetch_add(1, Ordering::Relaxed);
        struct Unproven<'a>(Option<&'a std::sync::atomic::AtomicBool>, SyncSender<PeerEvent>, NodeId, u64);
        impl Drop for Unproven<'_> {
            fn drop(&mut self) {
                if let Some(n) = self.0 {
                    n.store(false, Ordering::Release);
                }
                crate::voters::leaves(self.2);
                let _ = self.1.send(PeerEvent::Link { from: self.2, link: self.3, up: false });
            }
        }
        crate::voters::joins(from);
        let _return_writer = heartbeat::incoming(return_stream, from, link, &keep);
        let new = keep.proven_new.get(&from);
        if let Some(n) = new {
            n.store(false, Ordering::Release);
        }
        if ev.send(PeerEvent::Link { from, link, up: true }).is_err() {
            return;
        }
        let _unproven = Unproven(new, ev.clone(), from, link);
        loop {
            match read_peer(&mut r) {
                Ok(msg) => {
                    // A higher term ends this node's heartbeat repeats at
                    // once, before the loop has read the message.
                    let real = match &msg {
                        Message::PreVote { .. } => 0, // proposes a term, changes none
                        Message::PreVoteResp { current, .. } => *current,
                        m => m.term(),
                    };
                    keep.streams.heard.fetch_max(real, Ordering::AcqRel);
                    let shows = match &msg {
                        Message::AppendResp { success: true, rejected, .. } => Some(rejected & nadb_core::MARK != 0),
                        Message::Append { sent: Some(_), .. } | Message::Release { .. }
                        | Message::CanLead { .. } | Message::Ready { .. } | Message::HandOver { .. } => Some(true),
                        _ => None,
                    };
                    if let (Some(is_new), Some(n)) = (shows, new) {
                        n.store(is_new, Ordering::Release);
                    }
                    if let Some(at) = keep.heard.get(&from) {
                        at.store(keep.since.elapsed().as_millis() as u64, Ordering::Relaxed);
                    }
                    if ev.send(PeerEvent::Message { from, msg, at: Instant::now(), link }).is_err() {
                        return;
                    }
                    if keep.asleep.swap(false, Ordering::SeqCst) {
                        let _ = wake.try_send(Ev::Wake);
                    }
                }
                Err(e) if e.kind() != std::io::ErrorKind::InvalidData => return,
                Err(e) => {
                    eprintln!("nadb: dropping connection from node {}: {}", from, e);
                    return;
                }
            }
        }
    });
    if let Err(e) = started {
        // The peer connects again; this thread must outlive the shortage.
        no_thread("peer", &e);
        thread::sleep(Duration::from_millis(50));
    }
}

/// A peer message no peer would read (over codec::MAX_PEER_FRAME): not sent,
/// so the connection stays up for the rest, and said every 10 s. Writes are
/// refused before they grow this large (codec::MAX_ENTRY); one can only be
/// an entry logged before that check, and the follower stays behind on it
/// (recovering one is not built: ROADMAP R).
fn oversize(len: usize) -> bool {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if len <= crate::codec::MAX_PEER_FRAME {
        return false;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if now >= SAID.load(Ordering::Relaxed) + 10 {
        SAID.store(now, Ordering::Relaxed);
        eprintln!("nadb: not sending a {} MiB message to a peer (over {} MiB): an entry this large predates the size check, and that peer stays behind on it", len >> 20, crate::codec::MAX_PEER_FRAME >> 20);
    }
    true
}

fn stream_frames(w: &mut impl Write, rx: Receiver<Vec<u8>>, sent: Option<&AtomicU64>) -> std::io::Result<()> {
    while let Ok(f) = rx.recv() {
        write_frame(w, &f)?;
        if let Some(sent) = sent {
            sent.fetch_add(1, Ordering::Relaxed);
        }
        if f.first() != Some(&1) {
            w.flush()?; // header, end or error: don't sit in the buffer
        }
    }
    w.flush()
}

/// The catalog as the loop last loaded it, with its generation (bumped
/// whenever a change to it is applied): connection threads prepare INSERT
/// rows against it.
type SharedCatalog = std::sync::Arc<std::sync::Mutex<(u64, Option<std::sync::Arc<Catalog>>)>>;

/// Counts an answer as paid when dropped (written, or the connection broke).
struct Owed<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for Owed<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Client-port connections, capped like the MySQL port (each MySQL
/// connection also holds one of these to the Peacekeeper, so the cap is
/// higher). With the write timeout this bounds the answers slow readers can
/// make a node hold (review of 4d5757d).
static CLIENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_CLIENTS: usize = 4000;

const NO_ROOM: &[u8] = b"{\"ok\":false,\"error\":\"busy\",\"detail\":\"the server cannot start another thread now; try again\"}\n";

/// `LOCK <get|release|all|free|used> <name in hex, or -> <ms to wait> <id>`,
/// from a MySQL port (mysql.rs), answered on the connection's own thread.
fn lock_request(rest: &str, locks: &crate::locks::Locks, conn: u64, since: &mut u64, keep: &Keepalive) -> String {
    let p: Vec<&str> = rest.split_whitespace().collect();
    let [op, name, ms, id] = p[..] else { return "{\"ok\":false,\"error\":\"syntax\"}".into() };
    // With voters of a version before the lease there is no lease, and no
    // round can be confirmed either (they echo nothing): no named lock is
    // given or kept while the versions are mixed (P505; docs/10, docs/13).
    if keep.as_before.load(Ordering::Relaxed) && keep.leader_term.load(Ordering::Relaxed) != 0 {
        return "{\"ok\":false,\"error\":\"statement\",\"detail\":\"named locks need every voter on a version with the read lease, and some run an older one (an upgrade under way): upgrade them first\"}".into();
    }
    // Only in a generation this node is sure it leads in (a lease, or such
    // rounds): a Peacekeeper cut off from the others still thinks it leads,
    // and one elected beside it gives the same name to another (P505).
    let term = || lock_gen(keep);
    let wait = Duration::from_millis(ms.parse::<u64>().unwrap_or(0).min(5000));
    match locks.run(op, name, wait, conn, id.parse().unwrap_or(0), *since, &term) {
        crate::locks::Got::Value(v) => {
            let held = locks.holds(conn);
            *since = if held == 0 { 0 } else if *since == 0 { term() } else { *since };
            format!("{{\"ok\":true,\"value\":{},\"held\":{}}}", v.map_or("null".into(), |v| v.to_string()), held)
        }
        crate::locks::Got::Deadlock => "{\"ok\":false,\"error\":\"lock_deadlock\"}".into(),
        crate::locks::Got::NotLeader => "{\"ok\":false,\"error\":\"not_leader\",\"leader\":null}".into(),
    }
}

/// An answer to wait for, how long, and what ends its statement then.
type Waited = (mpsc::Receiver<crate::answer::Answer>, Wait, nadb_store::cpu::Stop);

/// The statements of one connection that may still run.
type Stops = Arc<Mutex<Vec<std::sync::Weak<std::sync::atomic::AtomicBool>>>>;

fn stop_all(s: &Stops) {
    s.lock().unwrap_or_else(|p| p.into_inner()).iter().filter_map(std::sync::Weak::upgrade).for_each(|s| s.store(true, Ordering::Relaxed));
}

/// By the key a MySQL port gave its connection: what KILL stops.
static KNOWN: Mutex<BTreeMap<u64, Stops>> = Mutex::new(BTreeMap::new());

struct Known(u64, Stops);

impl Known {
    fn new(key: u64, stops: &Stops) -> Known {
        KNOWN.lock().unwrap_or_else(|p| p.into_inner()).insert(key, stops.clone());
        Known(key, stops.clone())
    }
}

impl Drop for Known {
    fn drop(&mut self) {
        let mut all = KNOWN.lock().unwrap_or_else(|p| p.into_inner());
        // (It may have a newer connection already.)
        if all.get(&self.0).is_some_and(|s| Arc::ptr_eq(s, &self.1)) {
            all.remove(&self.0);
        }
    }
}

/// How long a statement waits for this node to have the last change to a
/// table, before it is refused.
const CATALOG_WAIT: Duration = Duration::from_secs(10);

pub const MOVED: &str = "tables_moved";

fn stopped_json() -> String {
    format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"}}", nadb_store::cpu::STOPPED)
}

struct ClientSlot;
impl Drop for ClientSlot {
    fn drop(&mut self) {
        CLIENTS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a connection to this node's statements needs of it.
#[derive(Clone)]
pub(crate) struct Home {
    ev: SyncSender<Ev>,
    shared: SharedCatalog,
    me: NodeId,
    keep: Arc<Keepalive>,
    locks: Arc<crate::locks::Locks>,
    shelf: Arc<crate::own::Shelf>,
}

impl Home {
    /// The number of this node's catalog: another one after each change.
    /// None while one is not applied yet.
    pub(crate) fn catalog_number(&self) -> Option<u64> {
        let n = self.shared.lock().unwrap_or_else(|p| p.into_inner()).0;
        (!crate::overlay::CATALOG_AHEAD.load(Ordering::Acquire) && APPLIED.load(Ordering::Acquire) >= DEFINED.load(Ordering::Acquire)).then_some(n)
    }

    /// Is that still the last catalog?
    pub(crate) fn still(&self, number: u64) -> bool {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).0 == number
    }

    /// The log entry up to which this node has everything. Read before
    /// `catalog_number`: that catalog is not older.
    pub(crate) fn applied(&self) -> u64 {
        APPLIED.load(Ordering::Acquire)
    }

    /// ... and the catalog. None: it cannot be read now.
    pub(crate) fn catalog(&self) -> Option<(u64, Arc<Catalog>)> {
        // (On a MySQL connection, within its statement's look for a
        // Peacekeeper: a cut-off one waited 10 s here.)
        // Tried once at least, then the clock: the look may have run out
        // before (a long statement parsed on a loaded machine).
        let full = Instant::now() + CATALOG_WAIT;
        let until = crate::look::until().map_or(full, |u| u.min(full));
        loop {
            if self.catalog_number().is_some() {
                let g = self.shared.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(c) = &g.1 {
                    return Some((g.0, c.clone()));
                }
            }
            if Instant::now() >= until {
                break;
            }
            self.ev.try_send(Ev::Catalog).ok();
            nadb_store::cpu::blocking(|| std::thread::sleep(Duration::from_millis(2)));
        }
        // (Not waited for at every statement: the Peacekeeper looks at the
        // index of each, `SqlOpts::at`.) Only once the whole wait has passed:
        // a statement whose own look ran out says so and leaves the others'
        // changes waited for.
        if Instant::now() >= full {
            DEFINED.store(0, Ordering::Release);
        }
        None
    }

    /// ... if it is there already: never waited for.
    pub(crate) fn catalog_here(&self) -> Option<Arc<Catalog>> {
        self.catalog_number()?;
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).1.clone()
    }

    /// The term this node leads in, 0 when it does not.
    fn term(&self) -> u64 {
        self.keep.leader_term.load(Ordering::Relaxed)
    }
}

/// One connection that asks for statements: over the client port, or of this
/// node's own MySQL port (direct.rs). What it left open ends with it.
pub(crate) struct Asker {
    home: Home,
    conn: u64,
    /// The term its named locks were given in (0: it holds none).
    since: u64,
    had_tx: bool,
    /// Its statements that may still run.
    stops: Stops,
    known: Option<Known>,
    /// From a MySQL port: 1 another node's, 2 this one's.
    route: Arc<std::sync::atomic::AtomicU8>,
    /// Its link (client port), shut when its named locks end (P505).
    link: Option<std::net::TcpStream>,
    /// Watched for that while it holds some: false ends the watch.
    watched: Option<Arc<std::sync::atomic::AtomicBool>>,
    trying: ahead::Trying,
}

pub(crate) enum Asked {
    /// Give this to the loop (None: it is answered), and wait so long.
    This(Option<Ev>, Wait),
    /// Not a request of these.
    Else,
    /// Its named locks ended with the term they were given in.
    Ended,
    /// Not to be made sense of: close.
    Broken,
}

const NO_ANSWER: &str = "{\"ok\":false,\"error\":\"timeout\",\"detail\":\"no answer from the node\"}";
pub(crate) const NOT_LEADER: &str = "{\"ok\":false,\"error\":\"not_leader\",\"leader\":null}";

/// A read may compute for a long time before its first answer, even
/// when the client accepts streams (for example, an aggregate).
#[derive(Clone, Copy)]
pub(crate) enum Wait {
    Limited(Duration),
    Read(Term),
}

impl Wait {
    /// Poll both paths for disconnects. A read stays with the term it
    /// started in. An interruption here must not cause a transparent retry.
    pub(crate) fn receive(self, rx: &Receiver<crate::answer::Answer>, stop: &nadb_store::cpu::Stop,
                          interval: Duration, mut poll: impl FnMut() -> Option<Term>) -> Option<crate::answer::Answer> {
        let until = match self {
            Self::Limited(d) => Some(Instant::now() + d),
            Self::Read(_) => None,
        };
        loop {
            let wait = until.map_or(interval, |u| interval.min(u.saturating_duration_since(Instant::now())));
            match rx.recv_timeout(wait) {
                Ok(answer) => return Some(answer),
                Err(RecvTimeoutError::Timeout) if until.is_none_or(|u| Instant::now() < u) => {
                    let term = poll()?;
                    if matches!(self, Self::Read(t) if t != 0 && term != t) {
                        stop.store(true, Ordering::Relaxed);
                        return Some(r#"{"ok":false,"error":"connection_lost","detail":"This node is no longer the Peacekeeper for this read"}"#.into());
                    }
                }
                Err(_) => {
                    stop.store(true, Ordering::Relaxed);
                    return Some(NO_ANSWER.into());
                }
            }
        }
    }
}

fn connection_id() -> u64 {
    static CONNS: AtomicU64 = AtomicU64::new(1);
    CONNS.fetch_add(1, Ordering::Relaxed)
}

impl Asker {
    pub(crate) fn term(&self) -> Term {
        self.home.term()
    }

    pub(crate) fn new(home: Home) -> Asker {
        Asker { home, conn: connection_id(), since: 0, had_tx: false, stops: Default::default(), known: None, route: Default::default(), link: None, watched: None, trying: Default::default() }
    }

    /// Its named locks are gone, also if this node leads again.
    pub(crate) fn lost(&self) -> bool {
        self.since != 0 && self.since != lock_gen(&self.home.keep)
    }

    pub(crate) fn lost_check(&self) -> Box<dyn Fn() -> bool + Send> {
        let (keep, since) = (self.home.keep.clone(), self.since);
        Box::new(move || since != 0 && since != lock_gen(&keep))
    }

    pub(crate) fn give(&self, ev: Ev) -> bool {
        self.home.ev.send(ev).is_ok()
    }

    pub(crate) fn runs(&self, stop: &nadb_store::cpu::Stop) {
        let mut stops = self.stops.lock().unwrap_or_else(|p| p.into_inner());
        stops.retain(|s| s.strong_count() > 0);
        stops.push(Arc::downgrade(stop));
    }

    /// Run it on this thread, if it is a short read and nothing of it needs
    /// the loop (own.rs). Else it comes back; a small statement of a
    /// transaction with what came of it here (ahead.rs).
    pub(crate) fn own(&self, ev: Ev) -> Option<Ev> {
        let Ev::Sql { db, text, stmt: Ok(Some(stmt)), prep, reply, mut tx } = ev else { return Some(ev) };
        let done = self.own_read(&db, &text, &stmt, &reply, &mut tx);
        if done {
            return None;
        }
        let prep = self.trying.run(&self.home, &db, &text, &stmt, &mut tx).map(Ahead::Made).or(prep);
        Some(Ev::Sql { db, text, stmt: Ok(Some(stmt)), prep, reply, tx })
    }

    fn own_read(&self, db: &str, text: &str, stmt: &Stmt, reply: &crate::answer::Reply, opts: &mut SqlOpts) -> bool {
        // (In a transaction the loop knows what it has read and written.)
        if !matches!(stmt, Stmt::Select(_)) || !reply.local() || opts.tx.is_some() || opts.begin.is_some() || opts.last
            || opts.temp().is_some() || opts.console.is_some() || opts.definer.is_some() || opts.old_port
        {
            return false;
        }
        let (shelf, asked) = (&self.home.shelf, Instant::now());
        // (Counted before it looks: a hand-over empties the shelf, then waits
        // for the reads that are counted.)
        let _slot = Slot::take(&shelf.querying);
        // The state first, then the proof that this node still leads.
        let Some(r) = shelf.ask() else { return false };
        if opts.moved(r.tables_at).is_some() || !self.home.keep.streams.leased(r.term) {
            return false;
        }
        let Some(inside) = shelf.line.enter(text) else { return false };
        let due = opts.due.and_then(|d| opts.received.unwrap_or(asked).checked_add(d));
        let stream = opts.stream.then(|| crate::stream::Control::alone(self.home.keep.streams.clone(), r.term, r.limit, due, opts.stop.clone()));
        let proven = Some((self.home.me as u64, r.term));
        let first = TryRead { stmt, opts, db, view: &r.view, cat: &r.cat, acl: &r.cat.acl, gen: r.gen, proven, asked, due, wall: wall_us(), seed: random_seed(), stream: stream.as_ref(), reply, plan: inside.rows > crate::quick::ROWS, rows: inside.rows };
        match first.run() {
            Ok(()) => true,
            Err(took) => {
                shelf.line.wasted_here(text, took, inside.known);
                drop(inside);
                opts.tried = true;
                false
            }
        }
    }

    /// Nobody waits for its statements any more.
    pub(crate) fn stop(&self) {
        stop_all(&self.stops);
        let _ = self.home.ev.send(Ev::Stopped);
    }

    /// `l`, a line of the client port; `body` gives so many bytes after it.
    pub(crate) fn ask(&mut self, l: &str, body: &mut dyn FnMut(usize) -> Option<String>, given: Option<Stmt>, reply: &crate::answer::Reply, stop: &nadb_store::cpu::Stop) -> Asked {
        // "SQL <bytes> <database> [tx:<id>] ..." then exactly <bytes> of statement text.
        let (ev, wait) = if let Some(rest) = l.strip_prefix("LOCK ") {
            let _ = reply.send(lock_request(rest, &self.home.locks, self.conn, &mut self.since, &self.home.keep));
            // Holding locks: closed by itself when their generation ends,
            // also while its client says nothing (P505).
            if self.since != 0 && self.watched.as_ref().is_none_or(|w| !w.load(Ordering::Relaxed)) {
                if let Some(link) = self.link.as_ref().and_then(|l| l.try_clone().ok()) {
                    let (keep, since, on) = (self.home.keep.clone(), self.since, Arc::new(std::sync::atomic::AtomicBool::new(true)));
                    let alive = on.clone();
                    crate::locks::watch(link, Box::new(move || alive.load(Ordering::Relaxed) && lock_gen(&keep) != since));
                    self.watched = Some(on);
                }
            } else if self.since == 0 {
                if let Some(w) = self.watched.take() {
                    w.store(false, Ordering::Relaxed);
                }
            }
            (None, Wait::Limited(Duration::from_secs(10)))
        } else if let Some(key) = l.strip_prefix("STOP ") {
            // KILL, from the MySQL port the connection is on.
            let of = u64::from_str_radix(key, 16).ok().and_then(|k| KNOWN.lock().unwrap_or_else(|p| p.into_inner()).get(&k).cloned());
            if let Some(of) = of {
                stop_all(&of);
                let _ = self.home.ev.send(Ev::Stopped);
            }
            let _ = reply.send(if self.home.term() == 0 { "{\"ok\":false,\"error\":\"not_leader\",\"leader\":null}".into() } else { "{\"ok\":true}".to_string() });
            (None, Wait::Limited(Duration::from_secs(10)))
        } else if let Some((from, to)) = l.strip_prefix("TEMPS ").and_then(|r| r.split_once(' ')).and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))) {
            // Connections with temporary tables ended.
            let tx = SqlOpts { conn: self.conn, ..SqlOpts::default() };
            (Some(Ev::Sql { db: "main".into(), text: String::new(), stmt: Ok(Some(Stmt::EndTemporary { from, to })), prep: None, reply: reply.clone(), tx }), Wait::Limited(SQL_WAIT))
        } else if let Some(rest) = l.strip_prefix("SQL ") {
            let mut it = rest.split_whitespace();
            let word = it.next().unwrap_or("");
            let limited = word.starts_with(['r', 'p']);
            let n: usize = match word.strip_prefix(['r', 'p']).unwrap_or(word).parse().ok() {
                Some(n) if n <= 64 << 20 => n,
                _ => return Asked::Broken,
            };
            let db = crate::name_of_wire(it.next().unwrap_or("main"));
            let mut tx = SqlOpts { conn: self.conn, received: Some(Instant::now()), stop: stop.clone(), ..SqlOpts::default() };
            if limited {
                tx.acts = Some(Default::default()); // (one that may do nothing, until `as:`)
            }
            let mut key = None;
            for t in it {
                if let Some(id) = t.strip_prefix("tx:").and_then(|t| t.parse::<u64>().ok()) {
                    tx.tx = Some(id);
                    self.had_tx = true;
                } else if t == "stream:1" {
                    tx.stream = true;
                } else if let Some(node) = t.strip_prefix("via:").and_then(|t| t.parse::<NodeId>().ok()) {
                    // From a node's own MySQL port, which counts what
                    // it sends its client itself.
                    tx.port = true;
                    self.route.store(if node == self.home.me { 2 } else { 1 }, Ordering::Relaxed);
                } else if let Some(k) = t.strip_prefix("k:").and_then(|t| u64::from_str_radix(t, 16).ok()) {
                    key = Some(k);
                } else if let Some((u, h)) = t.strip_prefix("as:").and_then(|t| t.split_once('@')) {
                    // (Unreadable: an account that may do nothing.)
                    let name = |v: &str| unhex(v).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                    tx.acts = Some(Box::new(((name(u), name(h)), String::new())));
                } else if let Some((u, h)) = t.strip_prefix("definer:").and_then(|t| t.split_once('@')) {
                    // (Unreadable: an account that is not there.)
                    let name = |v: &str| unhex(v).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                    tx.definer = Some(Box::new(((name(u), name(h)), String::new())));
                } else if let (Some(v), Some(d)) = (t.strip_prefix("caller:"), tx.definer.as_mut()) {
                    d.1 = String::from_utf8_lossy(&unhex(v).unwrap_or_default()).into_owned();
                } else if t == "calls:1" {
                    tx.calls = true;
                } else if let Some(b) = t.strip_prefix("born:") {
                    tx.born = Some(String::from_utf8_lossy(&unhex(b).unwrap_or_default()).into_owned());
                } else if let Some(ip) = t.strip_prefix("ip:") {
                    // (Unreadable: nowhere.)
                    tx.from = Some(ip.parse().unwrap_or(std::net::Ipv4Addr::UNSPECIFIED.into()));
                } else if let (Some(v), Some(acts)) = (t.strip_prefix("roles:"), tx.acts.as_mut()) {
                    acts.1 = String::from_utf8_lossy(&unhex(v).unwrap_or_default()).into_owned();
                } else if let Some(v) = t.strip_prefix("token:") {
                    match crate::tokens::Token::new(v).filter(|_| limited) {
                        Some(t) => tx.token = Some(t),
                        None => return Asked::Broken,
                    }
                } else if t.starts_with("views:") {
                    tx.old_port = true;
                } else if let Some(l) = t.strip_prefix("begin:") {
                    tx.begin = Isolation::read(l);
                } else if t == "last" {
                    tx.last = true;
                } else if let Some(n) = t.strip_prefix("at:") {
                    tx.at = n.parse().ok();
                } else if t == "nofk" {
                    tx.nofk = true;
                } else if t == "open" {
                    tx.open = true;
                } else if let Some(ms) = t.strip_prefix("due:").and_then(|v| v.parse().ok()) {
                    tx.due = Some(Duration::from_millis(ms));
                } else {
                    let who = tx.who.get_or_insert_default();
                    match t.split_once(':') {
                        Some(("id", v)) => who.last_insert_id = v.parse().unwrap_or(0),
                        Some(("anew", v)) => who.anew = (v.contains('t'), v.contains('v')),
                        Some(("rc", v)) => who.row_count = v.parse().unwrap_or(0),
                        Some(("fr", v)) => who.found_rows = v.parse().unwrap_or(0),
                        Some(("tz", v)) => who.offset = v.parse().unwrap_or(0),
                        Some(("tn", v)) => (who.time_zone, who.offset) = (String::from_utf8_lossy(&unhex(v).unwrap_or_default()).into_owned(), nadb_sql::tz::NAMED),
                        Some(("mode", v)) => who.modes = v.parse().unwrap_or(0),
                        Some(("temp", v)) => who.temp = v.parse().ok(),
                        Some(("iso", v)) => who.isolation = Isolation::read(v).unwrap_or_default(),
                        Some(("ts", v)) => who.stamp = v.parse().unwrap_or(0),
                        Some(("gc", v)) => who.concat_max = v.parse().unwrap_or(0),
                        Some(("sl", v)) => who.select_limit = v.parse().ok(),
                        Some(("rare", v)) => who.rare = nadb_sql::rare::Rare::read(v).unwrap_or_default(),
                        Some(("mx", v)) => who.exec_max = v.parse().unwrap_or(0),
                        Some(("wc", v)) => {
                            let n: Vec<u64> = v.split(',').filter_map(|n| n.parse().ok()).collect();
                            if let [all, errors, notes, kept] = n[..] {
                                (who.warnings, who.no_notes, who.errors_kept) = ((all, errors), notes == 0, Some(kept));
                            }
                        }
                        Some(("tls", v)) => who.tls = nadb_sql::session::Tls::of_text(&String::from_utf8_lossy(&unhex(v).unwrap_or_default())).map(Arc::new),
                        Some(("zone", v)) => who.time_zone = v.to_string(),
                        Some(("sm", v)) => who.sql_mode = Some(String::from_utf8_lossy(&unhex(v).unwrap_or_default()).into_owned()),
                        Some(("cid", v)) => who.connection_id = v.parse().unwrap_or(0),
                        Some((w @ ("user" | "host" | "from"), v)) => {
                            let b = unhex(v).unwrap_or_default();
                            *(match w { "user" => &mut who.user, "host" => &mut who.host, _ => &mut who.from }) = String::from_utf8_lossy(&b).into_owned();
                        }
                        _ if t == "ro" => who.read_only = true,
                        _ if t == "nodb" => who.no_database = true,
                        _ if t == "safe" => who.safe_updates = true,
                        _ if t == "lax" => who.lax = true,
                        _ => who.manual_commit |= t == "manual",
                    }
                }
            }
            // (A link goes from one client to the next: links.rs.)
            if self.known.as_ref().map(|n| n.0) != key {
                self.known = key.map(|k| Known::new(k, &self.stops));
            }
            let Some(mut text) = body(n) else { return Asked::Broken };
            // (Its locks ended with the term they were given in, also if
            // this node leads again.)
            if self.lost() {
                return Asked::Ended;
            }
            let stmt = match given {
                Some(st) => Ok(Some(st)),
                // Native SQL may come directly to this port, without the MySQL session.
                None => (|| {
                    if let std::borrow::Cow::Owned(sql) = nadb_sql::ansi::read(&text, None)? {
                        text = sql;
                    }
                    nadb_sql::template::parse(&text, &db).map_err(|e| e.to_string())
                })(),
            };
            if let Ok(Some(st)) = &stmt {
                tx.stores_functions = nadb_sql::stored_functions::stores(st);
                tx.keeps_new = keeps_new(st);
                tx.needs_functions = tx.stores_functions || needs_sql_functions(&text);
                tx.maker(st);
            }
            if let (Ok(Some(st)), true) = (&stmt, tx.acts.is_some() && tx.temp().is_none()) {
                let now = match &*self.home.shared.lock().unwrap_or_else(|p| p.into_inner()) {
                    (g, Some(c)) => Some((*g, c.clone())),
                    _ => None,
                };
                if let Some((g, cat)) = now {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tx.check(st, &cat, &cat.acl, Some(g), &db)));
                }
            }
            // (A loop with nothing to do asks as fast for itself, and then
            // one thread less has the plan to read into its CPU's cache.)
            if let (Ok(Some(st)), false) = (&stmt, self.home.keep.asleep.load(Ordering::Relaxed) && !ahead::checking()) {
                tx.few = FewKeys::ask(st, &self.home.shared, &tx, &db);
            }
            let prep = match &stmt {
                // (Not into a temporary table: the shared catalog has none.
                // Nor at a time that SET timestamp says.)
                Ok(Some(Stmt::Insert(ins))) if ins.rows.len() >= 256 && tx.temp().is_none() && tx.who.as_ref().is_none_or(|w| w.stamp == 0) => prepare_on_threads(ins, &self.home.shared, &tx.session(&db)).map(|(g, p)| Ahead::Rows(g, p)),
                _ => None,
            };
            // (To copy a large table takes as long as it takes.)
            let wait = match &stmt {
                Ok(Some(st)) if is_read(st) => Wait::Read(self.term()),
                Ok(Some(Stmt::AlterTable(_))) => Wait::Limited(Duration::from_secs(86_400)),
                // (... and one that waits for a lock as long as it may.)
                Ok(Some(_)) => {
                    let rare = tx.who.as_ref().map_or_else(Default::default, |w| w.rare);
                    Wait::Limited(SQL_WAIT + Duration::from_secs(rare.waits(false).max(rare.waits(true))))
                }
                _ => Wait::Limited(SQL_WAIT),
            };
            let run = crate::slow::Run::new(&text);
            tx.tally = Some(run.tally.clone());
            (Some(Ev::Sql { db, text, stmt, prep, reply: reply.of(run), tx }), wait)
        } else {
            return Asked::Else;
        };
        Asked::This(ev, wait)
    }
}

impl Drop for Asker {
    fn drop(&mut self) {
        self.known = None;
        // What it left open is rolled back, its named locks are given back.
        if self.had_tx {
            let _ = self.home.ev.send(Ev::Closed { conn: self.conn });
        }
        self.home.locks.end(self.conn);
    }
}

fn client_listener(l: &TcpListener, home: &Home) {
    let gate = crate::link::Gate::new(crate::limits::unproven());
    for stream in l.incoming().flatten() {
        let home = home.clone();
        crate::link::admit(&gate, stream, crate::link::Role::Client, move |stream, from| {
            crate::locks::keepalive(stream.sock());
            crate::locks::give_up_after(stream.sock(), crate::mysql::WRITE_TIMEOUT);
            if let Some(from) = from {
                crate::links::came_from(from, stream.tcp());
            }
            client(stream, from, home)
        });
    }
}

/// One connection to the client port, on a thread of its own.
fn client(mut stream: Stream, from: Option<NodeId>, home: Home) {
    if CLIENTS.fetch_add(1, Ordering::AcqRel) >= MAX_CLIENTS {
        CLIENTS.fetch_sub(1, Ordering::AcqRel);
        let _ = stream.write_all(b"{\"ok\":false,\"error\":\"busy\",\"detail\":\"too many connections\"}\n");
        return;
    }
    let ev = home.ev.clone();
    let mut asker = Asker::new(home);
    asker.link = stream.sock().try_clone().ok();
    let slot = ClientSlot;
    let mut spare = stream.clone();
    let started = crate::limits::thread("client", crate::STACK, move || {
        let _slot = slot;
        crate::prio::background();
        let _ = stream.sock().set_nodelay(true);
        let _ = stream.sock().set_write_timeout(Some(crate::mysql::WRITE_TIMEOUT));
        if crate::link::wants_handshake(&stream) {
            return;
        }
        let write_half = stream.clone();
        let route = asker.route.clone();
        let mut w = BufWriter::new(Routed(write_half, route.clone()));
        let mut r = BufReader::with_capacity(1 << 20, stream);
        let mut line = String::new();
        // Requests are pipelined: this thread reads (and prepares) the next
        // request while a writer thread waits for earlier answers and
        // writes them back in request order. At most 16 outstanding.
        let mut writer: Option<(mpsc::SyncSender<Waited>, thread::JoinHandle<()>)> = None;
        // Answers owed on this connection. A non-SQL request (COUNT,
        // STATUS, GET, ...) waits until it is zero, so it sees every
        // statement sent before it on the connection.
        let owed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        'conn: loop {
            line.clear();
            match r.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let l = line.trim_end().to_string();
            if l.trim().is_empty() {
                continue;
            }
            // Only the node itself says that it has lost its files.
            let mut words = l.split_whitespace();
            if words.next().is_some_and(|w| w.eq_ignore_ascii_case("REBUILD")) && from.is_some_and(|f| words.next() != Some(f.to_string().as_str())) {
                let _ = w.write_all(b"{\"ok\":false,\"error\":\"REBUILD is for the node itself\"}\n").and_then(|_| w.flush());
                return;
            }
            if l == "SEEN" && writer.is_none() {
                let said = match crate::waiting::seen(&crate::waiting::DIR.get().cloned().unwrap_or_default()) {
                    Ok(()) => "{\"ok\":true}\n".to_string(),
                    Err(e) => format!("{{\"ok\":false,\"error\":\"{}\"}}\n", esc(&e.to_string())),
                };
                if w.write_all(said.as_bytes()).and_then(|_| w.flush()).is_err() {
                    return;
                }
                continue;
            }
            if let Some(how) = l.strip_prefix("SHORTROWS ").filter(|_| writer.is_none()) {
                let said = if crate::steps::short_rows(how) { "{\"ok\":true}\n" } else { "{\"ok\":false,\"error\":\"usage: SHORTROWS stop|go|faster\"}\n" };
                if w.write_all(said.as_bytes()).and_then(|_| w.flush()).is_err() {
                    return;
                }
                continue;
            }
            if l == "SNAPSHOT" && writer.is_none() {
                // Stream our state as frames until the loop closes the channel.
                let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
                let sent = Arc::new(AtomicU64::new(0));
                if ev.send(Ev::SnapshotReq { tx, progress: Some(sent.clone()) }).is_err() {
                    return;
                }
                let _ = stream_frames(&mut w, rx, Some(&sent));
                return;
            }
            if l == "BACKUP" && writer.is_none() {
                // The same, for `nadb backup`: few pages waiting, and a
                // reader that is too slow is cut off (backup.rs).
                let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
                if ev.send(Ev::SnapshotReq { tx, progress: None }).is_err() {
                    return;
                }
                let _ = stream_frames(&mut crate::backup::Paced::new(&mut w), rx, None);
                return;
            }
            let (tx_reply, rx) = crate::answer::channel();
            let stop = nadb_store::cpu::Stop::default();
            let mut body = |n: usize| {
                let mut b = vec![0u8; n];
                std::io::Read::read_exact(&mut r, &mut b).ok()?;
                Some(String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
            };
            let (ev_msg, wait) = match asker.ask(&l, &mut body, None, &tx_reply, &stop) {
                Asked::This(m, wait) => (m, wait),
                Asked::Broken => return,
                Asked::Ended => {
                    let mut s = r.get_ref();
                    let _ = s.write_all(NOT_LEADER.as_bytes()).and_then(|_| s.write_all(b"\n"));
                    break;
                }
                Asked::Else => if let Some(rest) = l.strip_prefix("LOAD ") {
                    // A piece of a backup being restored (backup.rs).
                    let Ok(load) = crate::backup::read_load(rest, &mut r) else { return };
                    let stmt = Stmt::Load(load);
                    let tx = SqlOpts { conn: asker.conn, stores_functions: nadb_sql::stored_functions::stores(&stmt), keeps_new: keeps_new(&stmt), ..SqlOpts::default() };
                    (Some(Ev::Sql { db: "main".into(), text: String::new(), stmt: Ok(Some(stmt)), prep: None, reply: tx_reply, tx }), Wait::Limited(SQL_WAIT))
                } else {
                    // If the writer has stopped (the client went away), the
                    // answers it dropped will never be paid: close instead.
                    while owed.load(std::sync::atomic::Ordering::Acquire) > 0 {
                        if writer.as_ref().is_some_and(|w| w.1.is_finished()) {
                            break 'conn;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    // COUNT and CHECKSUM run on their own threads and always
                    // answer; a whole table can take minutes. Anything else
                    // answers within a loop turn or two.
                    let slow = matches!(l.split_whitespace().next(), Some("COUNT" | "CHECKSUM"));
                    // An administrative command on the cluster client port
                    // only. It is neither a SQL statement nor an HTTP request.
                    let event = if l == "HANDOVER" {
                        let addr = r.get_ref().sock().peer_addr().map_or_else(|_| "unknown".into(), |a| a.to_string());
                        Ev::HandOver(tx_reply, from.map_or_else(|| format!("client {addr}"), |id| format!("node {id} at {addr}")))
                    } else {
                        Ev::Client { line: l, reply: tx_reply, who: None, current: false }
                    };
                    (Some(event), Wait::Limited(Duration::from_secs(if slow { 1800 } else { 10 })))
                }
            };
            // (Started before the first request is handed over: if it cannot
            // start, nothing has been done that the client is not told of.)
            if writer.is_none() {
                let (wtx, wrx) = mpsc::sync_channel::<Waited>(16);
                let mut w = std::mem::replace(&mut w, BufWriter::new(Routed(r.get_ref().clone(), route.clone())));
                let (owed, route) = (owed.clone(), route.clone());
                let keep = asker.home.keep.clone();
                let h = crate::limits::joined("client-writer", SMALL_STACK, move || {
                    for (rx, wait, stop) in wrx {
                        let _settle = Owed(&owed);
                        // Pooled links check for silence after two looks.
                        let interval = if matches!(wait, Wait::Read(_)) { crate::LOOK } else { SIGN };
                        let Some(mut resp) = wait.receive(&rx, &stop, interval, || {
                            if route.load(Ordering::Relaxed) != 0 && (w.write_all(b" ").is_err() || w.flush().is_err()) {
                                let _ = w.get_ref().0.sock().shutdown(std::net::Shutdown::Both);
                                return None;
                            }
                            Some(keep.leader_term.load(Ordering::Relaxed))
                        }) else { return };
                        // A client that stopped reading (write timeout) or went
                        // away: close the connection, which also ends the reader.
                        if writeln!(w, "{}", resp).is_err() || w.flush().is_err()
                            || resp.stream.take().is_some_and(|input| crate::stream::wire::forward(w.get_mut(), input).is_err())
                        {
                            let _ = w.get_ref().0.sock().shutdown(std::net::Shutdown::Both);
                            return;
                        }
                    }
                });
                match h {
                    Ok(h) => writer = Some((wtx, h)),
                    Err(e) => {
                        // (Nothing of the request has been done.)
                        no_thread("client-writer", &e);
                        let mut s = r.get_ref();
                        let _ = s.write_all(NO_ROOM);
                        return;
                    }
                }
            }
            if ev_msg.is_some_and(|m| ev.send(m).is_err()) {
                break;
            }
            owed.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            asker.runs(&stop);
            if writer.as_ref().unwrap().0.send((rx, wait, stop.clone())).is_err() {
                break;
            }
        }
        // (Of a MySQL port: its client is gone. Others may have sent all
        // they had to, and read on.)
        if asker.route.load(Ordering::Relaxed) != 0 {
            asker.stop();
        }
        // Finish writing the answers still owed, then close.
        if let Some((wtx, h)) = writer {
            drop(wtx);
            let _ = h.join();
        }
    });
    if let Err(e) = started {
        no_thread("client", &e);
        // The request is read first: closing with it unread would reset
        // the connection and lose the answer.
        let _ = spare.sock().set_read_timeout(Some(Duration::from_millis(20)));
        let _ = std::io::Read::read(&mut spare, &mut [0u8; 4096]);
        let _ = spare.write_all(NO_ROOM);
    }
}
/// An answer worked out from rows, with no entry of its own: out now while
/// a lease holds (or the voters are of a version before it), else held in
/// `proving` for a round from after now, in this term.
fn leave(node: &Node, t: u64, proving: &mut Vec<Proving>, reply: crate::answer::Reply, text: String) {
    if node.role() == Role::Leader && !matches!(node.read_proof(t), nadb_core::ReadProof::Round) {
        let _ = reply.send(text);
    } else {
        proving.push(Proving { reply, text, came: t, term: node.term(), confirmed: None });
    }
}

/// An answer of the SQL path with no entry of its own, waiting for proof
/// of leadership from after it was worked out (`came`).
struct Proving {
    reply: crate::answer::Reply,
    text: String,
    came: u64,
    /// The term it was worked out in: only that term's proof counts (a node
    /// that lost and won again between holds other rows' answer).
    term: u64,
    confirmed: Option<u64>,
}

/// A console read waiting for a round to a majority (docs/16-read-lease.md).
struct Held {
    line: String,
    reply: crate::answer::Reply,
    who: Option<nadb_sql::acl::Who>,
    came: u64,
    confirmed: Option<(u64, u64)>,
}

enum Cmd {
    Web(String),
    Write { op: kv::Op, level: Durability },
    Barrier,
    Get { key: String, at: Option<u64> },
    Scan { prefix: String, limit: usize, at: Option<u64> },
    Status,
    /// From a node without files (rebuild.rs).
    Rebuild { id: NodeId, start: u64 },
    /// `nadb go-on` (goon.rs).
    GoOn(crate::goon::Asked),
    Tables,
    Count(String),
    Checksum { table: String, cols: Vec<String> },
    Rows { table: String, limit: usize, after: Option<Vec<u8>> },
    Bad(String),
}

/// Client protocol (one line each way, for now; MySQL wire comes later):
///   PUT <fast|default|instant> <key> <value...>
///   DEL <fast|default|instant> <key>
///   GET <key> [AT <index>]
///   SCAN <prefix> [LIMIT <n>] [AT <index>]   (prefix \"*\" = everything)
///   STATUS
fn parse_command(line: &str) -> Cmd {
    let mut it = line.trim().splitn(4, ' ');
    let cmd = it.next().unwrap_or("").to_ascii_uppercase();
    let level = |s: Option<&str>| match s.map(|x| x.to_ascii_lowercase()).as_deref() {
        Some("fast") => Ok(Durability::Fast),
        Some("default") => Ok(Durability::Default),
        Some("instant") => Ok(Durability::Instant),
        other => Err(format!("unknown durability level {:?}", other)),
    };
    match cmd.as_str() {
        "PUT" => {
            let lvl = level(it.next());
            match (lvl, it.next(), it.next()) {
                (Ok(level), Some(k), Some(v)) => Cmd::Write { op: kv::Op::Put(k.into(), v.into()), level },
                (Err(e), _, _) => Cmd::Bad(e),
                _ => Cmd::Bad("usage: PUT <fast|default|instant> <key> <value>".into()),
            }
        }
        "WEBLOGIN" => Cmd::Web(line.trim().get(8..).unwrap_or("").into()),
        "BARRIER" => Cmd::Barrier,
        "DEL" => match (level(it.next()), it.next()) {
            (Ok(level), Some(k)) => Cmd::Write { op: kv::Op::Del(k.into()), level },
            (Err(e), _) => Cmd::Bad(e),
            _ => Cmd::Bad("usage: DEL <fast|default|instant> <key>".into()),
        },
        "GET" | "SCAN" => {
            let rest: Vec<&str> = line.split_whitespace().skip(1).collect();
            let Some(first) = rest.first() else { return Cmd::Bad(format!("usage: {} <key> ...", cmd)) };
            let (mut at, mut limit) = (None, 100usize);
            let mut i = 1;
            while i < rest.len() {
                let v = rest.get(i + 1).and_then(|v| v.parse::<u64>().ok());
                match (rest[i].to_ascii_uppercase().as_str(), v) {
                    ("AT", Some(v)) => at = Some(v),
                    ("LIMIT", Some(v)) => limit = (v as usize).clamp(1, 10_000),
                    _ => return Cmd::Bad(format!("unexpected {:?}", rest[i])),
                }
                i += 2;
            }
            if cmd == "GET" {
                Cmd::Get { key: first.to_string(), at }
            } else {
                Cmd::Scan { prefix: if *first == "*" { String::new() } else { first.to_string() }, limit, at }
            }
        }
        "STATUS" => Cmd::Status,
        "REBUILD" => {
            let mut w = line.split_whitespace().skip(1).map(|w| w.parse::<u64>().ok());
            match (w.next().flatten().and_then(|i| NodeId::try_from(i).ok()), w.next().flatten()) {
                (Some(id), Some(start)) => Cmd::Rebuild { id, start },
                _ => Cmd::Bad("usage: REBUILD <node> <start>".into()),
            }
        }
        "GOON" => crate::goon::read(line).map_or_else(|| Cmd::Bad("usage: GOON CHECK|DO <code> <nodes>".into()), Cmd::GoOn),
        "TABLES" => Cmd::Tables,
        // ROWS <database.table> <limit> <after-key hex or ->: one page of rows in key order.
        "ROWS" => {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.as_slice() {
                [_, t, n, after] => match (n.parse::<usize>(), *after) {
                    (Ok(n), "-") => Cmd::Rows { table: t.to_string(), limit: n.clamp(1, 1000), after: None },
                    (Ok(n), h) => match unhex(h) {
                        Some(k) => Cmd::Rows { table: t.to_string(), limit: n.clamp(1, 1000), after: Some(k) },
                        None => Cmd::Bad("ROWS: after must be hex".into()),
                    },
                    _ => Cmd::Bad("usage: ROWS <database.table> <limit> <after-hex|->".into()),
                },
                _ => Cmd::Bad("usage: ROWS <database.table> <limit> <after-hex|->".into()),
            }
        }
        "COUNT" => match line.split_whitespace().nth(1) {
            Some(t) => Cmd::Count(t.to_string()),
            None => Cmd::Bad("usage: COUNT <database.table>".into()),
        },
        "CHECKSUM" => {
            let mut w = line.split_whitespace().skip(1);
            match (w.next(), w.next(), w.next()) {
                (Some(t), Some(c), None) => Cmd::Checksum { table: t.to_string(), cols: c.split(',').filter(|x| !x.is_empty()).map(String::from).collect() },
                _ => Cmd::Bad("usage: CHECKSUM <database.table> <col1,col2,...>".into()),
            }
        }
        _ => Cmd::Bad(format!("unknown command {:?}", cmd)),
    }
}

fn role_name(n: &Node) -> &'static str {
    if n.is_recovering() {
        "recovering"
    } else {
        match n.role() {
            Role::Leader => "peacekeeper",
            Role::Candidate => "candidate",
            Role::Follower => {
                if n.kind() == NodeKind::Witness {
                    "witness"
                } else {
                    "follower"
                }
            }
        }
    }
}

fn status_json(n: &Node, store: &Store, client_addr: &BTreeMap<NodeId, String>, http: Option<&str>, spent: &BTreeMap<&'static str, (u128, u64)>, dir: &std::path::Path, transactions: usize) -> String {
    let reads = reads_json(store);
    let first = store.durable_checkpoint().max(n.snapshot_index());
    let log = (first..n.last_index()).filter_map(|i| n.entry(i + 1)?.payload.as_ref()).map(|p| p.len()).sum();
    let (retained_files, retained_bytes) = store.retained();
    let answer_bytes = crate::answer::alive();
    let databases = crate::voters::mine();
    let select_streams = crate::stream::STARTED.load(Ordering::Relaxed);
    let lp: Vec<String> = spent.iter().map(|(k, (us, n))| format!("\"{}\":{{\"ms\":{},\"turns\":{}}}", k, us / 1000, n)).collect();
    let peers: Vec<String> = n
        .peer_progress()
        .iter()
        .map(|(id, r, f)| format!("{{\"id\":{},\"received\":{},\"flushed\":{}}}", id, r, f))
        .collect();
    let st = store.stats();
    format!(
        "{{\"ok\":true,\"node\":{},\"version\":\"{}\",\"kind\":\"{}\",\"role\":\"{}\",\"start\":{},\"term\":{},\"databases\":\"{databases}\",\"indexes\":\"{databases}\",\"retained_files\":{retained_files},\"retained_bytes\":{retained_bytes},\"answer_bytes\":{answer_bytes},\"select_streams\":{select_streams},\"votes_in_ms\":{},{},\"lock_lapses\":{},\"leader\":{},\"leader_addr\":{},\"last\":{},\"last_term\":{},\"flushed\":{},\"commit\":{},\"applied\":{},\"tables\":{},\"table_bytes\":{},\"mem_bytes\":{},\"memory\":{},\"checkpoint\":{},\"horizon\":{},\"log_base\":{},\"http\":{},\"keys\":{},\"tls\":\"{}\",\"loop\":{{{}}},\"reads\":{},\"peers\":[{}],\"members\":[{}],\"sys\":{},\"short_rows\":\"{}\",\"steps\":{}}}",
        n.id(),
        // (For the order of an upgrade; 0.1.2 and before do not say it.)
        env!("CARGO_PKG_VERSION"),
        if n.kind() == NodeKind::Data { "data" } else { "witness" },
        role_name(n),
        crate::goon::start(),
        n.term(),
        // (After a start: no vote until the promise from before it has run.)
        n.start_wait_left() / 1000,
        crate::waiting::json(),
        // (Leases that ended while it led: each closed the lock holders.)
        LOCK_LAPSES.load(Ordering::Relaxed),
        n.leader_hint().map(|l| l.to_string()).unwrap_or("null".into()),
        n.leader_hint().and_then(|l| client_addr.get(&l)).map(|a| format!("\"{}\"", a)).unwrap_or("null".into()),
        n.last_index(),
        n.last_term(),
        n.flushed_index(),
        n.commit_index(),
        // What the store holds and reads see, not what the core has handed
        // out to apply (a follower applies behind it): STATUS.applied is a
        // read fence (review of 4017f1b).
        // A witness keeps no data, so only the core's index means anything.
        if n.kind() == NodeKind::Witness { n.applied_index() } else { store.applied() },
        st.tables,
        st.table_bytes,
        st.mem_bytes,
        crate::memory::json(transactions, log, answer_bytes),
        st.checkpoint,
        st.horizon,
        n.snapshot_index(),
        http.map(|h| format!("\"{}\"", esc(h))).unwrap_or("null".into()),
        crate::link::keys().len(),
        crate::tls::mode().name(),
        lp.join(","),
        reads,
        peers.join(","),
        client_addr.iter().map(|(id, a)| format!("{{\"id\":{},\"addr\":\"{}\"}}", id, esc(a))).collect::<Vec<_>>().join(","),
        crate::sysinfo::snapshot(dir),
        crate::steps::making(),
        crate::steps::json()
    )
}

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    esc_into(&mut o, s);
    o
}

/// `esc`, appended to `o`: large answers are built in one buffer.
pub fn esc_into(o: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
}

pub(crate) fn random_seed() -> u64 {
    // (Kept open, and read 64 at a time: every statement asks for one.)
    static SOURCE: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    thread_local!(static READY: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) });
    let next = READY.with_borrow_mut(|ready| {
        if ready.is_empty() {
            use std::io::Read;
            let mut b = [0u8; 512];
            SOURCE.get_or_init(|| std::fs::File::open("/dev/urandom").ok()).as_ref()?.read_exact(&mut b).ok()?;
            ready.extend(b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())));
        }
        ready.pop()
    });
    if let Some(n) = next {
        return n;
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
}

fn die(msg: &str) -> ! {
    crate::die(msg)
}

/// A frozen store view as a SQL reader (queries run over one consistent state).
struct ViewReader(std::sync::Arc<nadb_store::View>, std::cell::RefCell<Vec<Narrowed>>);

/// What `narrow` gave for a table and columns: a join asks for each row.
type Narrowed = (u32, Vec<bool>, Option<std::sync::Arc<nadb_store::View>>);

impl ViewReader {
    fn new(v: nadb_store::View) -> ViewReader {
        ViewReader(v.into(), Default::default())
    }
}

impl Reader for ViewReader {
    fn index_only(&self, _table: u32) -> bool {
        true
    }
    fn narrow<'a>(&'a self, table: u32, need: &[bool]) -> Option<Box<dyn Reader + 'a>> {
        let mut had = self.1.borrow_mut();
        let i = had.iter().position(|(t, n, _)| *t == table && n == need).unwrap_or_else(|| {
            had.push((table, need.to_vec(), self.0.narrow(table, need).map(Into::into)));
            had.len() - 1
        });
        Some(Box::new(ViewReader(had[i].2.clone()?, Default::default())))
    }
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.0.get(key)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.0.scan(start, end, limit)
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.0.scan_rev(start, end, limit)
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        if back { self.0.scan_rev_page(start, end, limit, nadb_sql::catalog::PAGE_BYTES) } else { self.0.scan_page(start, end, limit, nadb_sql::catalog::PAGE_BYTES) }
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.0.visit(start, end, f)
    }
    fn visit_until(&self, start: &[u8], end: &[u8], until: Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        self.0.visit_until(start, end, Some(until), f)
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.0.visit_where(start, end, keep, f)
    }
    fn parallel(&self, start: &[u8], end: &[u8], work: &nadb_sql::catalog::ParWork) -> bool {
        self.0.parallel(start, end, work)
    }
    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        Some(self.0.get_sorted(keys, 16 * nadb_sql::catalog::PAGE_BYTES))
    }
    fn about(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        Some(self.0.about(start, end))
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        Some(self.0.inside(start, end))
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        self.0.count_range(start, end)
    }
}

/// The same type name goes to a local MySQL writer and to the wire.
pub(crate) fn result_type(c: &nadb_sql::query::Column) -> Option<String> {
    use nadb_sql::value::{Kind, type_name};
    match (&c.kind, c.sort) {
        // (PI() is shown with 6 digits.)
        (Some(Kind::Float { single, unsigned }), nadb_sql::commontype::Sort::Digits(d)) => Some(format!("{}({}){}", if *single { "float" } else { "double" }, d, if *unsigned { " unsigned" } else { "" })),
        (Some(k), _) => Some(type_name(k)),
        // A computed whole number is BIGINT even with no rows.
        (None, _) => c.whole.map(|unsigned| type_name(&Kind::Int { bits: 64, unsigned })),
    }
}

/// A query result: columns (name, table, type) and rows of JSON values.
/// `said`: what LAST_INSERT_ID(n) said in it (Extra::last_id).
pub fn result_json(rs: &nadb_sql::query::ResultSet, at: u64, ms: u128, more: &nadb_sql::funcs::Extra) -> String {
    let said = more.last_id();
    use nadb_sql::value::Kind;
    let cols: Vec<String> = rs
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            format!(
                "{{\"name\":\"{}\",\"table\":\"{}\",{}{}\"type\":{}}}",
                esc(&c.name),
                esc(nadb_sql::fullname::shown(&c.table)),
                // MySQL's flags (P250): both protocols' column definitions.
                rs.flags.get(i).map_or(String::new(), |f| format!("\"flags\":{},", f)),
                // (Of a table's texts, for a variable that is given one.)
                c.collation().filter(|x| c.table.is_empty() || x != "utf8mb4_0900_ai_ci").map_or(String::new(), |c| format!("\"collation\":\"{}\",", c)),
                result_type(c).map(|t| format!("\"{}\"", esc(&t))).unwrap_or("null".into()),
            )
        })
        .collect();
    let any = Kind::Text { max_chars: None, max_bytes: None, mode: nadb_sql::value::TextMode::Exact { pad: false }, members: None, cs: nadb_sql::value::Charset::Full, fixed: false };
    let mut rows = String::new();
    for (i, r) in rs.rows.iter().enumerate() {
        if i > 0 {
            rows.push(',');
        }
        rows.push('[');
        for (j, v) in r.iter().enumerate() {
            if j > 0 {
                rows.push(',');
            }
            match (v, rs.columns.get(j).and_then(|c| c.kind.as_ref())) {
                // A computed byte value: as hex, so the MySQL port answers it
                // as binary (review: echoed binary parameters became text).
                (nadb_sql::value::Value::Bytes(b), None) => rows.push_str(&format!("{{\"hex\":\"{}\"}}", hex(b))),
                (v, k) => rows.push_str(&value_json(v, k.unwrap_or(&any))),
            }
        }
        rows.push(']');
    }
    format!("{{\"ok\":true,\"columns\":[{}],\"rows\":[{}],\"count\":{}{}{}{},\"at\":{},\"ms\":{}}}", cols.join(","), rows, rs.rows.len(), rs.found.map_or(String::new(), |n| format!(",\"found\":{}", n)), said.map_or(String::new(), |n| format!(",\"said_id\":{}", n)), crate::warnings::json(&more.warned()), at, ms)
}

/// Store reads and the block cache, for STATUS.
fn reads_json(store: &Store) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    let stt = store.stats();
    let c = nadb_store::cache::global();
    let (hits, misses) = (c.hits.load(Relaxed), c.misses.load(Relaxed));
    format!(
        "{{\"gets\":{},\"blocks_read\":{},\"block_bytes_read\":{},\"levels\":[{}],\"cache\":{{\"bytes\":{},\"capacity\":{},\"hits\":{},\"misses\":{},\"hit_rate\":{:.4},\"evictions\":{}}}}}",
        stt.gets,
        stt.blocks_read,
        nadb_store::BLOCK_BYTES_READ.load(Relaxed),
        stt.level_tables.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(","),
        c.bytes(),
        c.capacity(),
        hits,
        misses,
        if hits + misses > 0 { hits as f64 / (hits + misses) as f64 } else { 0.0 },
        c.evictions.load(Relaxed)
    )
}

/// The statements these answers were decided against may not have
/// committed. Nothing of theirs was written, so they can simply run again.
fn fail_deferred(deferred: &mut std::collections::VecDeque<(u64, crate::answer::Reply, String)>) {
    for (_, reply, _) in deferred.drain(..) {
        let _ = reply.send("{\"ok\":false,\"error\":\"retry\",\"detail\":\"decided against an earlier statement that was not confirmed; nothing was written, run it again\"}".into());
    }
}

/// How long writes run before the loop looks at what came in, and how long it
/// takes that in before they go on.
const SLICE: Duration = Duration::from_millis(3);

/// Small statements that may go past one INSERT of many rows.
const AHEAD_OF_BULK: usize = 8;

/// So long after a small statement others are expected.
const SMALL_ONES: Duration = Duration::from_millis(100);

/// INSERTs of many rows that may be proposed and not confirmed while small
/// statements come: a small write waited 170 ms for 125 of them. (More where
/// the loop would be idle.)
const BULK_BESIDE_SMALL: usize = 8;
/// So often that number is looked at again.
const ROOM_FOR: Duration = Duration::from_millis(20);

/// An INSERT of many rows: it takes the time of dozens of small statements.
fn is_bulk(st: &Stmt) -> bool {
    matches!(st, Stmt::Insert(i) if i.rows.len() >= 20) || matches!(st, Stmt::Load(_))
}

/// One that somebody waits for beside INSERTs of many rows.
fn is_small(st: &Stmt) -> bool {
    !matches!(st, Stmt::EndTemporary { .. }) && !is_bulk(st)
}

pub(crate) fn is_read(st: &Stmt) -> bool {
    matches!(st, Stmt::Select(_) | Stmt::Show(_) | Stmt::Use(_)) && !locks_rows(st)
}

/// Entries of statements proposed and not confirmed, and the bytes of those
/// not applied: more wait.
const IN_FLIGHT: usize = 512;
const IN_FLIGHT_BYTES: usize = 64 << 20;

/// Writes that look for their rows at the same time, and how often one does
/// so beside others.
const SEARCHES: usize = 8;
const SEARCH_TRIES: u8 = 3;

/// May a write start now? Once the log is applied in full, any. With
/// statements in flight, one that sees their writes through the overlay, if
/// every entry not applied is one of them. One that must run alone (it
/// changes the catalog, or looks for its rows with no write beside it) waits
/// for all.
fn sql_may_start(node: &Node, store: &Store, overlay: &Overlay, inflight: usize, next: &Stmt, alone: bool) -> bool {
    if inflight >= IN_FLIGHT {
        return false;
    }
    if overlay.is_empty() {
        return node.applied_index() == node.last_index() && store.applied() == node.last_index();
    }
    !alone && !next.is_ddl() && overlay.open() && overlay.bytes() < IN_FLIGHT_BYTES && overlay.last() == Some(node.last_index()) && overlay.len() as u64 == node.last_index().saturating_sub(store.applied())
}

/// Does it look for its rows on a thread while other writes go on?
fn searches_beside(st: &Stmt, opts: &SqlOpts, cat: Option<&Catalog>, db: &str) -> bool {
    may_search_beside(st, opts) && cat.is_some_and(|c| on_a_thread(st, c, opts, &opts.session(db), &Default::default()))
}

/// If it does look for its rows on a thread, may other writes go on?
fn may_search_beside(st: &Stmt, opts: &SqlOpts) -> bool {
    !matches!(st, Stmt::Rules(_)) && opts.tries < SEARCH_TRIES && opts.temp().is_none() && !st.is_ddl() && !st.of_temporary()
}

/// `work` of a statement on the loop: with `here` it does not wait for the disk.
fn on_the_loop<T>(here: bool, keys: usize, tally: Option<std::sync::Arc<nadb_store::cpu::Tally>>, work: impl FnOnce() -> T) -> T {
    let _tally = nadb_store::cpu::tally_by(tally);
    if here { nadb_store::cpu::no_wait(|| nadb_sql::fulltext::trial(keys, work)) } else { work() }
}

/// Where in the queue a statement goes that must wait for the disk: behind
/// those that do already (only `SEARCHES` do so at once, and in front of
/// them the newest always went first: one waited for 20 s), but before
/// what its connection sent after it.
fn turn_for_disk<'a>(queue: impl Iterator<Item = &'a SqlOpts>, conn: u64) -> usize {
    let mut at = 0;
    for (i, o) in queue.enumerate() {
        if o.conn == conn {
            break;
        }
        if o.on_disk {
            at = i + 1;
        }
    }
    at
}

/// None: it would have to wait for the disk.
fn without_disk<T>(work: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nadb_store::cpu::no_wait(work))) {
        Ok(x) => Some(x),
        Err(p) if p.downcast_ref::<&str>() == Some(&nadb_store::cpu::WOULD_WAIT) => None,
        Err(p) => std::panic::resume_unwind(p),
    }
}

/// Rows that a write of one table may read here, on the loop. Only one that
/// reads more goes to a thread: another write may take its row meanwhile, and
/// then it looks again (32 workers of a queue: P273).
const TRIAL_ROWS: usize = 512;
/// Rows of an INSERT that sets off triggers, here: each runs its bodies.
const FIRED_ROWS: usize = 16;

fn tried_here(st: &Stmt, cat: &Catalog, opts: &SqlOpts, session: &Session) -> bool {
    !opts.long && opts.temp().is_none() && looked(false, || nadb_sql::query::is_plain_write(st, cat, session))
}

/// What the log says of a statement: its kind and table, never its values.
fn kind_and_table(st: &Stmt) -> String {
    let of = |kind: &str, t: Option<&nadb_sql::ast::TableRef>| match t {
        Some(t) if t.sub.is_none() => format!("{} of {}", kind, t.name),
        _ => kind.to_string(),
    };
    match st {
        Stmt::Insert(i) => format!("{} into {}", if i.replace { "REPLACE" } else { "INSERT" }, i.table),
        Stmt::Update(u) => of("UPDATE", Some(&u.table)),
        Stmt::Delete(d) => of("DELETE", Some(&d.table)),
        Stmt::Select(s) => of("locking SELECT", s.from.as_ref()),
        Stmt::Commit => "COMMIT".into(),
        Stmt::AlterTable(a) => format!("ALTER TABLE of {}", a.name),
        Stmt::Sweep => "clearing a dropped table's rows".into(),
        Stmt::AlterStep => "a step of ALTER TABLE".into(),
        Stmt::EventDue(c) => format!("the turn of event {}", c.name),
        st if st.is_ddl() => "a change of tables".into(),
        _ => "another statement".into(),
    }
}

/// CLOCK_BOOTTIME in µs: monotonic, and counting while suspended.
pub(crate) fn boot_us() -> u64 {
    clock_us(7)
}

/// CLOCK_THREAD_CPUTIME_ID in µs: what this thread has computed so far.
pub(crate) fn thread_us() -> u64 {
    clock_us(3)
}

fn clock_us(clock: i32) -> u64 {
    #[repr(C)]
    struct Timespec {
        s: i64,
        ns: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
    }
    let mut ts = Timespec { s: 0, ns: 0 };
    if unsafe { clock_gettime(clock, &mut ts) } != 0 {
        die("the clocks of the system cannot be read");
    }
    ts.s as u64 * 1_000_000 + ts.ns as u64 / 1_000
}

/// Reads answered without proof of leadership, because so many voters are
/// of a version before the read lease that none can exist (an upgrade).
pub static READS_UNPROVEN: AtomicU64 = AtomicU64::new(0);
/// Times the generation of named locks ended while this node still led (a
/// lease that ran out without a new one): each closed the lock holders.
pub static LOCK_LAPSES: AtomicU64 = AtomicU64::new(0);

/// Has a read that came at `came` waited longer than `limit` for a proof of
/// leadership? The time the node was `shut` does not count: it asked for no
/// proof then, and refused as "no majority" under a lease that held what had
/// only waited for its own disk.
fn proof_late(came: u64, shut: u64, now: u64, limit: u64) -> bool {
    now.saturating_sub(came.max(shut)) > limit
}

/// Why a statement held for proof of leadership was not answered.
fn round_failed(node: &Node, limit: u64, what: &str) -> String {
    let old = node.old_voters();
    let why = if old.is_empty() {
        String::new()
    } else {
        let ids: Vec<String> = old.iter().map(|i| i.to_string()).collect();
        format!(" (node {} runs a version before the read lease and confirms no read: upgrade it, docs/13)", ids.join(", "))
    };
    format!("{{\"ok\":false,\"error\":\"timeout\",\"detail\":\"no majority confirmed this node as Peacekeeper within {} ms: {}{}\"}}", limit / 1000, what, why)
}

/// The generation named locks may be given and kept in now, 0: none (P505).
/// Under a lease only, never from the role alone (with voters of a version
/// before the lease there is none: no locks then).
fn lock_gen(keep: &Keepalive) -> u64 {
    let t = boot_us();
    let led = keep.leader_term.load(Ordering::Relaxed) != 0;
    if led && t < keep.lease_until.load(Ordering::Relaxed) {
        keep.lock_epoch.load(Ordering::Relaxed)
    } else {
        keep.lock_lapsed.store(true, Ordering::Relaxed);
        0
    }
}
/// Reads that waited for a round to a majority, and those of them that
/// were given up (no majority within READ_ROUND_LIMIT).
pub static READS_ROUND: AtomicU64 = AtomicU64::new(0);
pub static READS_ROUND_FAILED: AtomicU64 = AtomicU64::new(0);

/// How long a read waits for a majority to confirm this node as Peacekeeper.
fn read_round_limit(election_ms: u64) -> u64 {
    (election_ms * 10).max(3_000) * 1_000
}

/// A look at a statement on the loop's own thread (which plan, which
/// thread): if it fails, `or`, the careful answer. The statement then runs
/// where a failure costs it alone, never the node (P315).
fn looked(or: bool, f: impl FnOnce() -> bool) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(or)
}

fn encode_large(b: &mut Batch, cat: &Catalog) -> Option<Vec<u8>> {
    if b.changes.len() < MANY && b.encoded_len() < 512 * 1024 {
        return None;
    }
    nadb_sql::acl::mark(b, &cat.acl);
    // The loop still adds to a change of accounts (`factor::protect`), by
    // the accounts as they are then.
    if b.touches_accounts() {
        return None;
    }
    Some(b.encode())
}

// Prepared rows would still put every posting into the batch on the
// loop. Let one write worker do the whole INSERT, including the checks.
fn bulk_words(i: &nadb_sql::ast::Insert, cat: &Catalog, session: &Session) -> bool {
    i.rows.len() >= 256 && cat.get(&exec::qualify(session, &i.table)).is_some_and(|t| t.indexes.iter().any(|ix| ix.fulltext))
}

/// Does a write look for its rows on a thread (it may take long)? `point`:
/// what `is_point_write` says of this statement, catalog and session, once
/// it was asked (here, or by its connection: `FewKeys`).
fn on_a_thread(st: &Stmt, cat: &Catalog, opts: &SqlOpts, session: &Session, point: &std::cell::OnceCell<bool>) -> bool {
    if opts.needs_functions {
        return true;
    }
    let looks = match st {
        Stmt::Update(_) | Stmt::Delete(_) | Stmt::Select(_) | Stmt::CreateView(_) => true,
        Stmt::Insert(i) if bulk_words(i, cat, session) => return true,
        Stmt::Insert(i) => i.select.is_some() || i.subqueries,
        Stmt::CreateTable(c) => c.select.is_some(),
        // (Before the first row that is left it passes all that were deleted
        // and are still in the files: on the loop that took 32 s once.)
        Stmt::AlterStep | Stmt::Sweep => true,
        // The first term mark scans the old marks. Keep its turn alone
        // (searches_beside) but do the reads on the write thread.
        Stmt::Rules(_) => true,
        _ => false,
    };
    if (opts.on_disk || opts.long) && matches!(st, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Select(_)) {
        return true;
    }
    if nadb_sql::triggers::sets_off(st, cat, session) && (opts.long || matches!(st, Stmt::Insert(i) if i.rows.len() > FIRED_ROWS)) {
        return true;
    }
    looks && !*point.get_or_init(|| looked(true, || nadb_sql::query::is_point_write(st, cat, session))) && !tried_here(st, cat, opts, session)
}

/// Is this the COMMIT of a transaction that wrote, and read so much that a
/// second look at it takes more than a few milliseconds, or waits for the disk?
fn long_commit(st: &Stmt, opts: &SqlOpts, txs: &HashMap<u64, Tx>) -> bool {
    matches!(st, Stmt::Commit) && opts.tx.and_then(|id| txs.get(&id)).is_some_and(|t| t.wrote && (opts.on_disk || t.log.long() || t.batch.changes.len() >= MANY || t.encoded >= 512 << 10))
}

struct StoreReader<'a> {
    store: &'a Store,
    at: u64,
}

impl Reader for StoreReader<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.store.get(key, self.at).ok().flatten().map(|(_, v)| v)
    }
    fn unwritten(&self, start: &[u8], end: Option<&[u8]>, since: u64) -> bool {
        self.store.unwritten(start, end, since)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let found = self.store.rows(start, end, self.at, limit).unwrap_or_default();
        // (A view counts what it reads; this did not, and a trigger's body
        // read a whole table on the loop.)
        nadb_store::cpu::rows(found.len() + 1);
        found
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        if !back {
            return self.store.scan_page(start, end, self.at, limit, nadb_sql::catalog::PAGE_BYTES).unwrap_or_default();
        }
        self.store.view(self.at).map(|v| ViewReader::new(v).scan_page(start, end, limit, back)).unwrap_or_default()
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if let Ok(view) = self.store.view(self.at) {
            view.visit(start, end, f)
        }
    }
    fn visit_until(&self, start: &[u8], end: &[u8], until: Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        self.store.view(self.at).ok()?.visit_until(start, end, Some(until), f)
    }
}

/// Why a write to the catalog waits for full-text search on other nodes.
fn lacking_words(node: &Node, stmt: &Stmt, batch: &Batch) -> Option<String> {
    let (feature, what) = match nadb_sql::fulltext::makes(stmt, batch) {
        0 => return None,
        1 => (nadb_core::FEATURE_FULLTEXT, "FULLTEXT creation or restore"),
        _ => (nadb_core::FEATURE_FULLTEXT_SCORES, "A FULLTEXT index on several columns, or MATCH in a procedure or trigger,"),
    };
    let l: Vec<String> = node.lacking(feature).iter().map(|n| n.to_string()).collect();
    (!l.is_empty()).then(|| format!("{} is not supported until every data node is up and supports it. Waiting for node {}", what, l.join(", ")))
}

/// A statement failed. (A SIGNAL brings its own number: of a stored function,
/// in a read too.)
pub(crate) fn statement_error(e: &str) -> String {
    match nadb_sql::triggers::signalled(e) {
        Some((state, code, text)) => format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\",\"code\":{},\"state\":\"{}\"}}", esc(&text), code, state),
        None => format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"}}", esc(e)),
    }
}

fn not_leader_json(node: &Node, client_addr: &BTreeMap<NodeId, String>) -> String {
    format!(
        "{{\"ok\":false,\"error\":\"not_leader\",\"leader\":{}}}",
        node.leader_hint().and_then(|h| client_addr.get(&h)).map(|a| format!("\"{}\"", a)).unwrap_or("null".into())
    )
}

/// A write too large for one log entry (codec::MAX_ENTRY): refused before
/// it is proposed, so nothing is written. Worded as MySQL's 1197.
pub(crate) fn entry_too_large(bytes: usize) -> String {
    format!(
        "{{\"ok\":false,\"error\":\"statement\",\"detail\":\"Multi-statement transaction required more than {} MiB of storage: its writes are {} MiB, and one write must reach every data node in one piece; split it into smaller statements or transactions\"}}",
        crate::codec::MAX_ENTRY >> 20,
        bytes >> 20
    )
}

pub(crate) fn outcome_json(o: &exec::Outcome, index: Option<u64>) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(128);
    let (matched, own) = (o.matched.max(o.affected), if o.affected > 0 { o.insert_id } else { 0 });
    let _ = write!(s, "{{\"ok\":true,\"affected\":{},\"matched\":{},\"last_insert_id\":{},\"insert_id\":{},\"index\":", o.affected, matched, o.last_insert_id, own);
    let _ = match index {
        Some(i) => write!(s, "{i}"),
        None => write!(s, "null"),
    };
    if let Some(n) = o.said_id {
        let _ = write!(s, ",\"said_id\":{n}");
    }
    if let Some(n) = &o.note {
        let _ = write!(s, ",\"note\":\"{}\"", esc(n));
    }
    if let Some(co) = &o.database_collation {
        let _ = write!(s, ",\"database_collation\":\"{}\"", esc(co));
    }
    s += &crate::warnings::json(&o.warned);
    s.push('}');
    s
}

/// What each table holds, in nadb's terms (for the parity report).
fn tables_json(c: &Catalog) -> String {
    use nadb_sql::value::{Kind, TextMode};
    let rows: Vec<String> = c
        .tables
        .values()
        .map(|t| {
            let folded = t.columns.iter().filter(|c| matches!(c.kind, Kind::Text { mode: TextMode::Folded(_), members: None, .. })).count();
            let choice = t.columns.iter().filter(|c| matches!(c.kind, Kind::Text { members: Some(_), .. })).count();
            let json = t.columns.iter().filter(|c| c.kind == Kind::Json).count();
            format!(
                "{{\"name\":\"{}\",\"id\":{},\"columns\":{},\"pk_columns\":{},\"indexes\":{},\"unique\":{},\"foreign_keys\":{},\"generated\":{},\"auto_increment\":{},\"auto_timestamps\":{},\"folded_text\":{},\"choice\":{},\"json\":{},\"shape\":\"{}\"}}",
                esc(&t.name), t.id, t.columns.len(), t.pk.len(),
                t.indexes.iter().filter(|i| !i.unique).count(),
                t.indexes.iter().filter(|i| i.unique).count(),
                t.foreign_keys.len(),
                t.columns.iter().filter(|c| c.generated.is_some()).count(),
                t.auto_inc_column().is_some(),
                t.columns.iter().filter(|c| c.on_update_now || matches!(c.default, Some(nadb_sql::ast::Default::Keyword(..)))).count(),
                folded, choice, json, t.shape()
            )
        })
        .collect();
    format!("{{\"ok\":true,\"tables\":[{}]}}", rows.join(","))
}

/// Worker result, reads for revalidation, and optional pre-encoded DML.
/// A conflict discards all of them together and starts the statement afresh.
type Written = (Result<(Batch, exec::Outcome, Option<String>), String>, TxLog, ReadRanges, Option<Vec<u8>>, Option<Wants>);

/// A write statement being executed in slices on the Peacekeeper.
struct Running {
    db: String,
    text: String,
    stmt: Stmt,
    prep: Option<exec::Committing>,
    next_row: usize,
    batch: Batch,
    out: exec::Outcome,
    /// What its slices read so far, for its transaction once it is done. (It
    /// may have to begin anew, and then reads other values.)
    log: TxLog,
    ctx: Ctx,
    reply: crate::answer::Reply,
    tx: Option<u64>,
    opts: SqlOpts,
    /// It looks for its rows on a thread: which one, and what came back.
    away: Option<u64>,
    back: Option<Written>,
    /// ... over the state of which entry, with which ids given out.
    at: u64,
    reserved: HashMap<Vec<u8>, u64>,
    /// The answer of a locking read.
    rows: Option<String>,
    /// COMMIT of this transaction, which read much: what it read is looked at
    /// again on a thread. (On the loop 32 MiB took 2.3 s, and the others
    /// elected another Peacekeeper: P202.) It is open, with its locks, until
    /// that is done.
    commit: Option<u64>,
    /// SKIP LOCKED: what it passes over.
    skip: Option<Arc<crate::skip::Skip>>,
}

impl Running {
    /// The catalog it runs with, if that is not everybody's. If its temporary
    /// tables cannot be read now it fails: never on what they hide.
    fn own_catalog(&mut self, temps: &mut Temps, shared: &SharedCatalog, rd: &dyn Reader) -> Option<std::sync::Arc<Catalog>> {
        own_catalog(temps, shared, rd, &self.opts, &self.db).unwrap_or_else(|e| {
            self.back.get_or_insert_with(|| (Err(e), TxLog::default(), Default::default(), None, None));
            None
        })
    }
}

/// A statement put aside until the rows it wants are free.
struct Waiting {
    db: String,
    text: String,
    stmt: Stmt,
    reply: crate::answer::Reply,
    opts: SqlOpts,
    want: Locks,
    /// The transactions in its way: it waits while one of them is open.
    behind: Vec<u64>,
    /// An ALTER copies the table it writes: it waits until one has ended.
    altering: bool,
}

fn locks_exclusive(st: &Stmt) -> bool {
    matches!(st, Stmt::Select(s) if nadb_sql::query::strongest_lock(s).is_some_and(|l| !l.share))
}

fn locks_rows(st: &Stmt) -> bool {
    matches!(st, Stmt::Select(s) if nadb_sql::query::strongest_lock(s).is_some())
}

/// Must it be known what the statement reads? In a transaction, for a
/// locking read, and where a row it reads may be held by another.
fn notes_reads(r: &Running, txs: &HashMap<u64, Tx>) -> bool {
    r.tx.is_some() || locks_rows(&r.stmt) || txs.values().any(|t| !t.locks.is_empty())
}

/// The open transactions that hold what `want` asks for.
fn blockers(txs: &HashMap<u64, Tx>, want: &Locks, me: Option<u64>) -> Vec<u64> {
    txs.iter().filter(|(id, t)| Some(**id) != me && t.locks.clash(want)).map(|(id, _)| *id).collect()
}

/// So many rows or keys of one statement are not gone through on the loop.
const MANY: usize = 2048;

/// Transactions open on this Peacekeeper: does a write's thread have to tell
/// what it wants to hold?
static OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The rows a statement that ran must hold: those it changes, and those it
/// looked at (`seen`: outside a transaction, where no log is kept).
fn wanted(stmt: &Stmt, batch: &Batch, log: &TxLog, seen: Option<&ReadRanges>) -> Locks {
    let exclusive = locks_exclusive(stmt);
    let end = |k: &[u8]| [k, &[0]].concat();
    let mut want = Locks::of(batch.changes.keys().map(|k| (k.clone(), end(k), true))
        .chain(log.gets.iter().map(|(k, (_, zone))| (k.clone(), end(k), exclusive && !zone)))
        .chain(log.scans.iter().map(|((from, _, _), (_, to, _, zone))| (from.clone(), to.clone(), exclusive && !zone))));
    if let Some(seen) = seen {
        want.read(&seen.rows, exclusive);
        want.read(&seen.zones, false);
    }
    want
}

/// `wanted` of a statement with many rows, made on its own thread.
pub(crate) struct Wants {
    locks: Locks,
    /// What its writes take (`change_bytes`).
    bytes: usize,
}

impl Wants {
    fn of_many(stmt: &Stmt, batch: &Batch, log: &TxLog, seen: Option<&ReadRanges>) -> Option<Wants> {
        (batch.changes.len() + log.gets.len() + log.scans.len() >= MANY).then(|| Wants { locks: wanted(stmt, batch, log, seen), bytes: batch_bytes(batch) })
    }
}

/// A statement of a transaction whose many writes a thread adds to the
/// transaction's. Its locks are held already, and its connection waits.
struct Joining {
    seq: u64,
    /// Of this transaction.
    id: u64,
    conn: u64,
    reply: crate::answer::Reply,
    result: String,
    insert: bool,
    /// What `answer` goes by where a statement runs.
    depends_on: Option<u64>,
    term: u64,
    /// What it depended on was not confirmed.
    failed: bool,
}

/// So many threads join locks at once.
const LOCK_JOINS: usize = 4;

/// `work` on a thread, which sends what comes of it. If no thread can start
/// it is done here, and returned: never sent, the loop cannot wait for room
/// in its own queue.
fn beside(name: &'static str, stack: usize, back: SyncSender<Ev>, work: impl FnOnce() -> Ev + Send + 'static) -> Option<Ev> {
    let work = Arc::new(std::sync::Mutex::new(Some(work)));
    let theirs = work.clone();
    let take = |w: &std::sync::Mutex<Option<_>>| w.lock().unwrap_or_else(|p| p.into_inner()).take();
    let started = crate::limits::thread(name, stack, move || {
        if let Some(work) = take(&theirs) {
            let _ = back.send(work());
        }
    });
    started.err().and_then(|e| {
        no_thread(name, &e);
        take(&work).map(|work| work())
    })
}

/// Adds `batch` and what was read for it to `tx`, on a thread.
fn join(seq: u64, mut tx: Box<Tx>, mut batch: Batch, logs: [TxLog; 2], back: SyncSender<Ev>) -> Option<Ev> {
    beside("join", crate::STACK, back, move || {
        let tx = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            tx.absorb(std::mem::take(&mut batch.changes));
            logs.into_iter().for_each(|l| tx.log.absorb(l));
            tx
        })).ok();
        Ev::Joined { seq, tx }
    })
}

/// A long COMMIT's look at what it read, and its writes as they go into the
/// log. Whatever panics, it has an answer: else its client would wait for
/// ever, and others for its locks.
fn check_commit(log: TxLog, batch: std::sync::Arc<Batch>, now: &dyn Reader, encode: impl FnOnce(&mut Batch) -> Option<Vec<u8>>) -> Written {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let found = log.changed(now);
        let seen = ReadRanges { rows: log.ranges(), ..Default::default() };
        let mut encoded = None;
        let done = match found {
            Some(why) => Err(why.to_string()),
            None => {
                let mut b = std::sync::Arc::try_unwrap(batch).unwrap_or_else(|a| (*a).clone());
                encoded = encode(&mut b);
                Ok((b, exec::Outcome::default(), None))
            }
        };
        (done, log, seen, encoded, None)
    })).unwrap_or_else(|_| (Err("the check of what this transaction read failed; it was rolled back, try it again".into()), TxLog::default(), Default::default(), None, None))
}

const STALE: &str = "{\"ok\":false,\"error\":\"conflict\",\"detail\":\"a row this transaction read before was changed by another transaction since; it was rolled back, try it again\"}";

/// The answer of a statement of a transaction. A connection feeding one
/// statement in pages can stop early, even on a follower. An ordinary
/// transaction may still shrink its writes before COMMIT.
fn tx_answer(mut result: String, insert: bool, written: usize) -> String {
    if written > crate::codec::MAX_ENTRY && insert {
        result.pop();
        result.push_str(&format!(",\"transaction_bytes\":{}}}", written));
    }
    result
}

/// A write, or a locking read: its answer is made here too.
fn carry_out(st: &Stmt, text: &str, cat: &Catalog, rd: &dyn Reader, ctx: &mut Ctx, s: &exec::Session, at: u64) -> Result<(Batch, exec::Outcome, Option<String>), String> {
    let t0 = Instant::now();
    match st {
        Stmt::Select(sel) => nadb_sql::query::select_limited(sel, cat, rd, ctx, s).map(|rs| (Batch::default(), exec::Outcome::default(), Some(result_json(&rs, at, t0.elapsed().as_millis(), &ctx.more)))),
        _ => exec::execute(st, text, cat, rd, ctx, s).map(|(b, o)| (b, o, None)),
    }
}

/// `carry_out` of a SELECT ... SKIP LOCKED, and the rows it was given (which
/// `noted` then has read, for COMMIT).
fn pass_over<T>(skip: &crate::skip::Skip, plain: &dyn Reader, noted: &dyn Reader, run: impl FnOnce(&dyn Reader) -> T) -> (T, ReadRanges) {
    let rd = crate::skip::SkipReader { skip, plain, noted, took: Default::default() };
    let res = run(&rd);
    let mut took = crate::rowlocks::Ranges::default();
    for k in rd.took.into_inner() {
        noted.get(&k);
        took.note(&k, &[k.as_slice(), &[0]].concat());
    }
    (res, ReadRanges { rows: took, ..Default::default() })
}

const TX_LOST: &str = "{\"ok\":false,\"error\":\"transaction_lost\",\"detail\":\"the transaction is no longer open (the Peacekeeper changed, it was idle for 10 minutes, or it never began); it was rolled back\"}";

/// Put direct compression calls on a worker. This affects scheduling
/// only. The feature check is for expressions stored in the catalog.
fn needs_sql_functions(sql: &str) -> bool {
    if !sql.contains('(') || !sql.match_indices(['c', 'C', 'v', 'V']).any(|(i, _)| {
        let s = &sql.as_bytes()[i..];
        s.get(..8).is_some_and(|w| w.eq_ignore_ascii_case(b"compress")) ||
            s.get(..26).is_some_and(|w| w.eq_ignore_ascii_case(b"validate_password_strength"))
    }) {
        return false;
    }
    nadb_sql::stored_functions::calls(sql)
}

#[cfg(test)]
#[test]
fn detects_sql_functions() {
    assert!(needs_sql_functions("SELECT CoMpReSs /* bytes */ ('a')"));
    assert!(needs_sql_functions("SELECT VALIDATE_PASSWORD_STRENGTH(NULL)"));
    assert!(!needs_sql_functions("SELECT UNCOMPRESS('COMPRESS(x)')"));
    assert!(!needs_sql_functions("SELECT 1 /* COMPRESS(x) */"));
}

/// See `SqlOpts::keeps_new`.
fn keeps_new(st: &Stmt) -> Option<&'static str> {
    if nadb_sql::stored_functions::stores_json_table(st) {
        Some("A view, a trigger or a procedure with JSON_TABLE")
    } else {
        nadb_sql::acl::gives_file(st).then_some("The FILE privilege")
    }
}

/// Per-statement options from the frame: `tx:<id>` (the transaction it is
/// in) and `nofk` (SET FOREIGN_KEY_CHECKS = 0 on that connection).
#[derive(Clone, Debug, Default)]
pub(crate) struct SqlOpts {
    /// When the other data nodes were asked and whether all keep databases.
    voters: Option<(Instant, bool)>,
    needs_functions: bool,
    stores_functions: bool,
    /// What it is to keep that a node before 0.1.9 cannot read.
    keeps_new: Option<&'static str>,
    // Only the HTTP handler can set this. Never read it from a SQL frame.
    console: Option<Arc<crate::console_sql::Job>>,
    stream: bool,
    received: Option<Instant>,
    /// When it came (the core's clock), and whether a round to a majority
    /// begun after that confirmed this node as Peacekeeper (a read without
    /// a lease, docs/16-read-lease.md h).
    came: u64,
    /// When its turn came (nothing of its connection before it) and it
    /// waited for proof: only a round begun after that confirms it.
    turn: Option<u64>,
    /// (term, commit) of the round that confirmed it: it may read any state
    /// applied up to that commit or later, while this node is still the
    /// Peacekeeper of that term.
    confirmed: Option<(u64, u64)>,
    tx: Option<u64>,
    /// `tx` begins here, if it has not yet.
    begin: Option<Isolation>,
    nofk: bool,
    /// From a node's MySQL port.
    port: bool,
    /// Sent with a statement that asks for them.
    who: Option<Box<Session>>,
    /// The connection it came on.
    conn: u64,
    /// Set when nobody waits for its answer any more.
    stop: nadb_store::cpu::Stop,
    /// What it reads (slow.rs).
    tally: Option<std::sync::Arc<nadb_store::cpu::Tally>>,
    /// The account it is run for, and its active roles as CURRENT_ROLE()
    /// says them. None: the cluster's own, which may do everything.
    acts: Option<Box<(nadb_sql::acl::Who, String)>>,
    /// In a procedure with SQL SECURITY DEFINER: whose rights count for it
    /// (`acts` has to be good as well), and what USER() says.
    definer: Option<Box<(nadb_sql::acl::Who, String)>>,
    /// A CALL on a MySQL port asks: it may have a procedure's text whole.
    calls: bool,
    /// From a client that logged in while no account could: it may do
    /// everything until one can.
    open: bool,
    /// Where its client is (None: a port of an older version does not say).
    from: Option<std::net::IpAddr>,
    /// Which account of that name it logged in as (acl::born; None: from a
    /// port of an older version).
    born: Option<String>,
    /// Sent by the MySQL port of an older version, for an account with
    /// limits. It checked them itself, but for what views read.
    old_port: bool,
    /// Its parameters were typed by the tables as they were at this log
    /// index, on the node that it came from (typed.rs).
    at: Option<u64>,
    /// Asks only which entry last changed a table: a node types the
    /// parameters of a statement when it is prepared, by columns that are not
    /// older. (GAP, until the Peacekeeper proves for each read that it still
    /// is one: a former one that was cut off and does not know it yet
    /// answers with its own last entry, as it answers any SELECT.)
    last: bool,
    /// The token that came with it (tokens.rs).
    token: Option<crate::tokens::Token>,
    /// Whether that may run it, by the catalog of this generation.
    checked: Option<(u64, Result<(), Denied>)>,
    /// It waited for a row, or (true) for an ALTER to end or to begin: since
    /// when, and may it go now?
    waits_since: Option<(Instant, bool)>,
    woken: bool,
    /// Whether it finds its rows by a few keys, as its connection found.
    few: Option<Box<FewKeys>>,
    /// It read more rows than a write may here (`tried_here`).
    long: bool,
    /// It has to wait for the disk (`no_wait`): not on the loop.
    on_disk: bool,
    /// It looked for its rows on a thread this often, and they changed.
    tries: u8,
    /// Its connection tried it already (own.rs).
    tried: bool,
    /// Where its transaction's writes are left for its connection (ahead.rs).
    desk: Option<Arc<ahead::Desk>>,
    /// A SELECT of the client's: how long it may run (max_execution_time).
    due: Option<Duration>,
}

/// What `is_point_write` said of a statement on its connection's thread, and
/// of what: the catalog of this number, and the session it runs with. (The
/// statement itself goes with it and is never changed.) It says only where
/// the statement runs, never what it does.
#[derive(Clone, Debug)]
struct FewKeys {
    gen: u64,
    session: Session,
    few: bool,
}

impl FewKeys {
    /// Asked before the statement goes to the loop, which then need not plan
    /// it for this. None: the loop asks (temporary tables hide others, and
    /// only the loop knows the catalog with them; no catalog is here yet).
    fn ask(st: &Stmt, shared: &SharedCatalog, opts: &SqlOpts, db: &str) -> Option<Box<FewKeys>> {
        let looks = match st {
            Stmt::Update(_) | Stmt::Delete(_) => true,
            Stmt::Select(_) => locks_rows(st),
            _ => false,
        };
        if !looks || opts.needs_functions || opts.temp().is_some() {
            return None;
        }
        let (gen, cat) = match &*shared.lock().unwrap_or_else(|p| p.into_inner()) {
            (g, Some(c)) => (*g, c.clone()),
            _ => return None,
        };
        let session = opts.session(db);
        let few = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nadb_sql::query::is_point_write(st, &cat, &session))).ok()?;
        Some(Box::new(FewKeys { gen, session, few }))
    }

    /// The answer as the loop may use it, now that the statement runs with
    /// `session`: only if catalog, rights and settings are still the same.
    /// Empty: the loop asks for itself.
    fn known(opts: &SqlOpts, shared: &SharedCatalog, session: &Session) -> std::cell::OnceCell<bool> {
        let gen = || shared.lock().unwrap_or_else(|p| p.into_inner()).0;
        let known = opts.few.as_ref().filter(|f| f.gen == gen() && f.session.same(session));
        known.map_or_else(Default::default, |f| f.few.into())
    }
}

/// The catalogs of connections with temporary tables: each beside the one
/// it was made from, which may be that of a transaction's moment, and the
/// newest then (made anew whenever any table changes, a temporary one too).
type Temps = HashMap<u64, [std::sync::Arc<Catalog>; 3]>;

fn with_temporary(temps: &mut Temps, cat: std::sync::Arc<Catalog>, newest: &std::sync::Arc<Catalog>, rd: &dyn Reader, opts: &SqlOpts, db: &str) -> Result<std::sync::Arc<Catalog>, String> {
    let Some(token) = opts.temp() else { return Ok(cat) };
    if let Some([_, _, mine]) = temps.get(&token).filter(|[of, then, _]| std::sync::Arc::ptr_eq(of, &cat) && std::sync::Arc::ptr_eq(then, newest)) {
        return Ok(mine.clone());
    }
    let mine = match nadb_sql::temporary::catalog(&cat, rd, &opts.session(db))? {
        std::borrow::Cow::Borrowed(_) => cat.clone(),
        std::borrow::Cow::Owned(c) => std::sync::Arc::new(c),
    };
    if temps.len() >= 64 {
        temps.clear();
    }
    temps.insert(token, [cat, newest.clone(), mine.clone()]);
    Ok(mine)
}

/// ... for a write: None, the catalog as it is.
fn own_catalog(temps: &mut Temps, shared: &SharedCatalog, rd: &dyn Reader, opts: &SqlOpts, db: &str) -> Result<Option<std::sync::Arc<Catalog>>, String> {
    if opts.temp().is_none() {
        return Ok(None);
    }
    let cat = shared.lock().unwrap_or_else(|p| p.into_inner()).1.clone();
    cat.map(|cat| with_temporary(temps, cat.clone(), &cat, rd, opts, db)).transpose()
}

/// While a restore is unfinished nothing else runs: the answer then.
fn refused(stmt: &Stmt, cat: &Catalog) -> Option<String> {
    let id = cat.unfinished.as_ref().filter(|_| !matches!(stmt, Stmt::Load(_)))?;
    Some(format!("{{\"ok\":false,\"error\":\"statement\",\"detail\":\"{}\"}}", esc(&nadb_sql::load::unfinished(id))))
}

fn denied(d: &Denied) -> String {
    format!("{{\"ok\":false,\"error\":\"denied\",\"code\":{},\"detail\":\"{}\"}}", d.code, esc(&d.text))
}

fn bad_token(text: String) -> Denied {
    Denied { code: 1227, text: format!("Access denied; {}", text) }
}

impl SqlOpts {
    /// One read-only transaction. Like any autocommit SELECT, it gets a
    /// fresh TxReader over a pinned view, with no outstanding transaction
    /// or connection state after the answer.
    pub(crate) fn console(job: Arc<crate::console_sql::Job>, who: nadb_sql::acl::Who, born: String, ip: std::net::IpAddr) -> Self {
        let conn = connection_id();
        let session = Session {
            read_only: true, select_limit: Some(crate::console_sql::ROWS as u64 + 1),
            connection_id: conn, user: who.0.clone(), host: who.1.clone(), from: ip.to_string(),
            ..Session::default()
        };
        Self {
            stop: job.stop.clone(), received: Some(job.received), console: Some(job),
            conn, acts: Some(Box::new((who, String::new()))), born: Some(born), from: Some(ip),
            who: Some(Box::new(session)), ..Self::default()
        }
    }

    /// From when on its wait counts: also the time before it was woken and
    /// found the row taken again, but not a wait of the other kind.
    fn waits_from(&self, table: bool) -> (Instant, bool) {
        self.waits_since.filter(|w| w.1 == table).unwrap_or_else(|| (Instant::now(), table))
    }

    /// Has it waited as long as its connection said (innodb_lock_wait_timeout,
    /// lock_wait_timeout)?
    fn waited(&self) -> bool {
        let rare = self.who.as_ref().map_or_else(Default::default, |w| w.rare);
        self.waits_since.is_some_and(|(t, table)| t.elapsed() >= Duration::from_secs(rare.waits(table)))
    }

    /// Its connection's temporary tables, if it made any.
    fn temp(&self) -> Option<u64> {
        self.who.as_ref()?.temp
    }

    /// May its account run it (access.rs)? Asked on the connection's thread
    /// when it comes in, and again if anything of the catalog changed since
    /// (`gen`; None: `cat` is not the one of now).
    fn check(&mut self, stmt: &Stmt, cat: &Catalog, acl: &nadb_sql::acl::Acl, gen: Option<u64>, db: &str) -> Result<(), Denied> {
        // (It says for whom, but not enough to hold it to a policy: nothing
        // through it, whatever tables, while there is row security.)
        if self.old_port && acl.security.values().any(|s| s.enabled) {
            return Err(Denied { code: 1227, text: "Access denied; there is row security, which this node of an older version does not know: upgrade it, or connect to another".into() });
        }
        if self.old_port && !nadb_sql::query::explain::needs(stmt, cat, &self.session(db)).is_empty() {
            return Err(Denied { code: 1105, text: "views cannot be read through a node of an older version until it is upgraded".into() });
        }
        if self.open && acl.closed && !matches!(stmt, Stmt::Rollback) {
            return Err(Denied { code: 1045, text: if acl.lost { crate::auth::LOST } else { crate::auth::NOW_CLOSED }.into() });
        }
        let Some(acts) = &self.acts else {
            // (What nadb asks for itself says neither.)
            let r = if self.open { nadb_sql::guard::statement(stmt, &self.session(db)).map_or(Ok(()), Err) } else { Ok(()) };
            self.checked = gen.map(|g| (g, r.clone()));
            return r;
        };
        // (What its connection's temporary tables hide may be another table
        // the next time.)
        let gen = gen.filter(|_| self.temp().is_none());
        match &self.checked {
            Some((g, r)) if Some(*g) == gen => {
                // (Its token may have expired while it waited for a row.)
                let over = r.is_ok() && self.who.as_ref().and_then(|w| w.claims.as_ref()).is_some_and(|c| c.until <= crate::tokens::now());
                return if over { Err(bad_token("the token was refused: it has expired".into())) } else { r.clone() };
            }
            _ => {}
        }
        // (What is done may be ended by an account that is no longer the one.)
        if let Some(ip) = self.from.filter(|_| !matches!(stmt, Stmt::Commit | Stmt::Rollback)) {
            if let Err(text) = crate::hosts::still(acl, &acts.0, self.born.as_deref(), ip) {
                return Err(Denied { code: 1045, text });
            }
        }
        let mut a = acl.access(&acts.0, self.console.is_none().then_some(acts.1.as_str()));
        let mut roles = if self.console.is_some() { nadb_sql::acl::role_list(&a.active) } else { acts.1.clone() };
        let mut claims = None;
        if let Some(t) = &self.token {
            let role = crate::tokens::check(t, &acl.mappings, crate::tokens::now()).and_then(|x| {
                claims = Some(x.claims);
                let Some(r) = x.role else { return Ok(None) };
                match nadb_sql::acl::read_list(&r).as_deref() {
                    Some([r]) if acl.granted(&acts.0).contains(r) => Ok(Some(r.clone())),
                    _ => Err("the token was refused: its role is not granted to this account".into()),
                }
            });
            match role {
                Err(e) => {
                    let r = Err(bad_token(e));
                    self.checked = gen.map(|g| (g, r.clone()));
                    return r;
                }
                Ok(Some(r)) if !a.active.contains(&r) => {
                    let mut all = a.active.clone();
                    all.push(r);
                    all.sort();
                    roles = nadb_sql::acl::role_list(&all);
                    a = acl.access(&acts.0, Some(&roles));
                }
                Ok(_) => {}
            }
        }
        if let Some(d) = &self.definer {
            let no = |code, text: String| Err(Denied { code, text });
            let r = match acl.account(&d.0) {
                None => no(1449, format!("The user specified as a definer ('{}'@'{}') does not exist", d.0.0, d.0.1)),
                // (Whose claims would count there is not settled.)
                Some(_) if self.token.is_some() => no(1235, "nadb does not run a procedure with SQL SECURITY DEFINER in a session with nadb.token yet".into()),
                Some(_) => {
                    a = acl.access(&d.0, None);
                    roles = nadb_sql::acl::role_list(&a.active);
                    match nadb_sql::procs::under_policy(stmt, cat, &self.session(db), &a) {
                        Some(t) => no(1235, format!("nadb does not run a procedure yet whose definer a row policy holds: table {}", t)),
                        None => Ok(()),
                    }
                }
            };
            if r.is_err() {
                self.checked = gen.map(|g| (g, r.clone()));
                return r;
            }
        }
        let who = self.who.get_or_insert_default();
        if let Some(d) = &self.definer {
            (who.user, who.host, who.caller) = (d.0.0.clone(), d.0.1.clone(), Some(d.1.clone()));
        }
        (who.access, who.roles, who.claims) = (Some(a.clone()), Some(roles), claims);
        let s = self.session(db);
        let r = nadb_sql::access::check(stmt, cat, acl, &s, &a).and_then(|()| nadb_sql::guard::statement(stmt, &s).map_or(Ok(()), Err));
        self.checked = gen.map(|g| (g, r.clone()));
        r
    }

    /// Was that last asked of another catalog?
    fn unchecked(&self, gen: u64) -> bool {
        (self.acts.is_some() || self.open) && self.checked.as_ref().is_none_or(|c| c.0 != gen)
    }

    /// The answer when a table changed since its parameters were typed: not
    /// run, typed again first. (By another node's DDL, which this one's
    /// client may have the answer of before the other node holds it.)
    fn moved(&self, tables_at: u64) -> Option<String> {
        self.at.filter(|at| *at < tables_at).map(|_| format!("{{\"ok\":false,\"error\":\"{}\",\"index\":{}}}", MOVED, tables_at))
    }

    /// Whose rights count.
    fn actor(&self) -> Option<&nadb_sql::acl::Who> {
        self.definer.as_ref().or(self.acts.as_ref()).map(|a| &a.0)
    }

    /// A trigger, view or procedure is of the account it is made as, whatever way it
    /// came. (It was root's: its body ran with all rights.)
    fn maker(&mut self, st: &Stmt) {
        if let (Stmt::CreateTrigger(_) | Stmt::CreateView(_) | Stmt::CreateProcedure(_) | Stmt::Event(_), Some((u, h))) = (st, self.actor().cloned()) {
            let who = self.who.get_or_insert_default();
            (who.user, who.host) = (u, h);
        }
    }

    fn session(&self, db: &str) -> Session {
        let who = self.who.as_deref().cloned().unwrap_or_default();
        // (An account's right to DROP is asked of a DROP.)
        let anew = if self.acts.is_some() { (false, false) } else { who.anew };
        // (`via`: from a MySQL port, whose connections have a number.)
        let untold = self.port && who.connection_id == 0;
        Session { database: db.to_string(), no_fk_checks: self.nofk, anew, untold, calls: self.calls, databases_kept: self.voters.map(|v| v.1), ..who }
    }
}

/// Whose rights a transaction wrote with: the account, its active roles,
/// what it might do then, and what its token was good by.
struct Rights {
    who: nadb_sql::acl::Who,
    roles: String,
    access: std::sync::Arc<nadb_sql::acl::Access>,
    mapping: Option<std::sync::Arc<nadb_sql::policy::Mapping>>,
}

/// An open transaction (doc 10).
pub(crate) struct Tx {
    /// Shared with the statements reading it (no copy per read).
    batch: std::sync::Arc<Batch>,
    log: TxLog,
    /// Catalog generation at BEGIN, and the catalog then: a schema change
    /// since fails the COMMIT only if it changed a table the transaction
    /// read or wrote (None: unknown, so any change fails it).
    catalog_gen: u64,
    began_with: Option<std::sync::Arc<Catalog>>,
    used: Instant,
    /// SAVEPOINTs in order: name and the undo log's length then.
    savepoints: Vec<(String, usize)>,
    /// Since the first savepoint: each key's value in `batch` before a
    /// write replaced it (None: not written yet), first write per key after
    /// each savepoint only.
    undo: Vec<(Vec<u8>, Option<Option<Vec<u8>>>)>,
    undo_seen: HashSet<Vec<u8>>,
    /// Size of the writes at COMMIT, without walking all the previous
    /// writes on the main loop for each page of a LOCAL file.
    encoded: usize,
    /// Bytes held by `batch` and `undo` (an upper bound).
    bytes: usize,
    /// The connection it belongs to, and the rows it holds.
    conn: u64,
    locks: Locks,
    /// What its SELECTs read, from the first one until it writes or locks:
    /// the store and the catalog of one moment.
    snap: Option<(nadb_store::View, std::sync::Arc<Catalog>)>,
    /// It ran a write or a locking read.
    wrote: bool,
    /// The views its statements read or wrote through.
    views: HashSet<String>,
    /// Those it wrote through.
    through: HashSet<String>,
    /// So many of its savepoints were set before it read or wrote.
    unread: usize,
    level: Isolation,
    /// REPEATABLE READ: its writes since `snap`, seen from there.
    later: std::sync::Arc<std::sync::Mutex<Later>>,
    /// Whose rights its writes were made with, and what those were.
    rights: Vec<Rights>,
}

/// A statement that its transaction begins with. (When it is taken up: a table
/// made just before must be in the catalog the transaction starts from.)
fn begin_with(txs: &mut HashMap<u64, Tx>, opts: &SqlOpts, shared: &SharedCatalog) {
    if let (Some(id), Some(level)) = (opts.tx, opts.begin) {
        txs.entry(id).or_insert_with(|| {
            let (gen, cat) = shared.lock().unwrap_or_else(|p| p.into_inner()).clone();
            Tx::new(gen, cat, opts.conn, level)
        });
    }
}

impl Tx {
    fn new(catalog_gen: u64, began_with: Option<std::sync::Arc<Catalog>>, conn: u64, level: Isolation) -> Tx {
        Tx { batch: Default::default(), log: TxLog::default(), catalog_gen, began_with, used: Instant::now(), savepoints: Vec::new(), undo: Vec::new(), undo_seen: HashSet::new(), encoded: Batch::default().encoded_len(), bytes: 0, conn, locks: Default::default(), unread: 0, level, later: Default::default(), snap: None, views: HashSet::new(), through: HashSet::new(), wrote: false, rights: Vec::new() }
    }
}

/// A transaction's own writes were made to the rows of the present; its
/// SELECTs read an earlier moment. A row that others changed in between is
/// seen as written, but the moment has index entries of a row that nobody
/// sees, and lacks some of the row written: the difference, by row.
///
/// And a value of a unique key may belong to two rows there: another
/// transaction gave it up since that moment and this one took it, so the row
/// that had it and the row that has it are both seen. A unique index has one
/// entry for a value; then it is read as one that is not unique, with an
/// entry of its own for the row that had it (P245).
#[derive(Default)]
struct Later {
    /// Rows and index entries written (or undone), not looked at yet.
    keys: Vec<Vec<u8>>,
    found: HashMap<Vec<u8>, Vec<(Vec<u8>, Option<Vec<u8>>)>>,
    /// Entries of unique keys that are another row's at that moment: whose.
    shared: HashMap<Vec<u8>, Vec<u8>>,
    seen: std::sync::Arc<Seen>,
}

#[derive(Default)]
struct Seen {
    entries: Batch,
    /// (Table, index) that are not unique here.
    loose: HashSet<(u32, u16)>,
}

impl Later {
    fn seen_from(&mut self, then: &dyn Reader, own: &Batch, cat: &Catalog) -> std::sync::Arc<Seen> {
        if self.keys.is_empty() {
            return self.seen.clone();
        }
        let (rows, mut entries): (Vec<_>, Vec<_>) = std::mem::take(&mut self.keys).into_iter().partition(|k| k[4..6] == [0, 0]);
        for k in rows {
            let mut moved = match own.changes.get(&k) {
                Some(new) => exec::entries_moved(cat, &k, then.get(&k).as_deref(), new.as_deref()),
                None => Vec::new(),
            };
            // (What the write itself did to the index is in its own writes.)
            moved.retain(|(e, _)| !own.changes.contains_key(e));
            entries.extend(moved.iter().map(|(e, _)| e.clone()));
            let before = if moved.is_empty() { self.found.remove(&k) } else { self.found.insert(k, moved) };
            entries.extend(before.into_iter().flatten().map(|(e, _)| e));
        }
        let mut seen = Seen::default();
        seen.entries.changes.extend(self.found.values().flatten().cloned());
        for e in entries {
            // (An entry with a value is a unique one: the value is its row.)
            let had = then.get(&e).filter(|v| !v.is_empty());
            let now = own.changes.get(&e).or_else(|| seen.entries.changes.get(&e));
            match (had, now) {
                (Some(had), Some(now)) if now.as_ref() != Some(&had) => self.shared.insert(e, had),
                _ => self.shared.remove(&e),
            };
        }
        for (e, had) in &self.shared {
            // Its row as it was, if this transaction did not write it.
            let row = [&e[..4], &[0, 0], had].concat();
            if !own.changes.contains_key(&row) {
                seen.loose.insert((u32::from_be_bytes(e[..4].try_into().unwrap()), u16::from_be_bytes(e[4..6].try_into().unwrap())));
                seen.entries.changes.insert([&e[..], had].concat(), Some(Vec::new()));
            }
        }
        self.seen = std::sync::Arc::new(seen);
        self.seen.clone()
    }
}

impl Seen {
    fn catalog(&self, cat: std::sync::Arc<Catalog>) -> std::sync::Arc<Catalog> {
        if self.loose.is_empty() {
            return cat;
        }
        let mut c = (*cat).clone();
        for t in std::sync::Arc::make_mut(&mut c.tables).values_mut() {
            if self.loose.iter().any(|(id, _)| *id == t.id) {
                let id = t.id;
                std::sync::Arc::make_mut(t).indexes.iter_mut().filter(|ix| self.loose.contains(&(id, ix.id))).for_each(|ix| ix.read_twice());
            }
        }
        std::sync::Arc::new(c)
    }
}

fn change_bytes(k: &[u8], v: &Option<Vec<u8>>) -> usize {
    k.len() + v.as_ref().map_or(0, |v| v.len()) + 48
}

/// Would one more savepoint take the node's open transactions past the budget?
fn savepoint_over_budget(held: &usize, _id: u64) -> bool {
    held + 128 > crate::answer::budget()
}

fn batch_bytes(b: &Batch) -> usize {
    b.changes.iter().map(|(k, v)| change_bytes(k, v)).sum()
}

/// Would these writes (`batch_bytes`) take the node's open transactions past the budget?
fn tx_over_budget(txs: &HashMap<u64, Tx>, id: u64, add: usize, add_log: usize) -> bool {
    let add = add * if txs.get(&id).is_some_and(|t| !t.savepoints.is_empty()) { 2 } else { 1 };
    tx_held(txs) + add + add_log > crate::answer::budget()
}

/// Bytes the open transactions hold, including file rows being read here
/// even when another node leads and holds their writes.
fn tx_held(txs: &HashMap<u64, Tx>) -> usize {
    txs.values().map(|t| t.bytes + t.log.bytes + t.locks.bytes).sum::<usize>() + FILE_BYTES.load(Ordering::Relaxed)
}

static FILE_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Default)]
pub(crate) struct FileSpace(usize);

impl FileSpace {
    // Keep one small grant across rows. Ask again only as buffers grow.
    pub(crate) fn reserve(&mut self, need: usize) -> bool {
        if need <= self.0 {
            return true;
        }
        let Some((_, home)) = crate::direct::HOME.get() else { return false };
        let bytes = need.next_multiple_of(64 * 1024).min(crate::answer::budget());
        if bytes < need {
            return false;
        }
        let (reply, rx) = mpsc::channel();
        if home.ev.send(Ev::FileSpace { bytes: bytes - self.0, reply }).is_err() {
            return false;
        }
        let Ok(mut grant) = rx.recv() else { return false };
        self.0 += std::mem::take(&mut grant.0);
        true
    }

    pub(crate) fn shrink_to(&mut self, need: usize) {
        let keep = need.max(1).next_multiple_of(64 * 1024);
        if keep < self.0 {
            FILE_BYTES.fetch_sub(self.0 - keep, Ordering::Relaxed);
            self.0 = keep;
        }
    }
}

impl Drop for FileSpace {
    fn drop(&mut self) {
        if self.0 != 0 {
            FILE_BYTES.fetch_sub(self.0, Ordering::Relaxed);
        }
    }
}

/// The answer for a transaction that was rolled back for its size.
fn tx_too_large() -> String {
    format!("{{\"ok\":false,\"error\":\"transaction_lost\",\"detail\":\"Multi-statement transaction required more than {} MiB of storage (open transactions of this node together, counting the rows they read); it was rolled back\"}}", crate::answer::budget() >> 20)
}

/// One of a limited number of worker threads: given back when dropped, so
/// also when the work panics (review of 05101f1: four counts over a corrupt
/// block took all four count slots until the node was restarted).
struct Slot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Slot {
    fn take(of: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Slot {
        of.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Slot(of.clone())
    }

    /// Do the work and give the slot back; a panic becomes an error answer.
    fn answer(self, work: impl FnOnce() -> String) -> String {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|p| format!("{{\"ok\":false,\"error\":\"internal\",\"detail\":\"{}\"}}", esc(&panic_detail(p))))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A caught panic as a statement error.
pub(crate) fn panic_detail(p: Box<dyn std::any::Any + Send>) -> String {
    if p.downcast_ref::<&str>() == Some(&nadb_store::cpu::STOPPED) {
        return nadb_store::cpu::STOPPED.into();
    }
    if p.downcast_ref::<&str>() == Some(&nadb_store::cpu::TIMED_OUT) {
        return nadb_store::cpu::TIMED_OUT.into();
    }
    let m = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown".into());
    format!("internal error while running the statement ({}); nothing was changed", m)
}

/// Why a transaction is gone: told once, to its next statement.
fn tx_lost(dropped: &mut HashMap<u64, String>, id: u64) -> String {
    dropped.remove(&id).unwrap_or_else(|| TX_LOST.to_string())
}

/// Very much of it is given back on a thread.
impl Drop for Tx {
    fn drop(&mut self) {
        if self.batch.changes.len() + self.undo.len() > 10_000 || self.bytes > 4 << 20 {
            crate::rowlocks::free((std::mem::take(&mut self.batch), std::mem::take(&mut self.undo), std::mem::take(&mut self.undo_seen)));
        }
    }
}

impl Tx {
    /// All of it but its locks, for a thread to add `batch` to. What stays
    /// holds the locks and its place in the budget.
    fn lend(&mut self, writes: usize, log: usize) -> Box<Tx> {
        let more = writes * if self.savepoints.is_empty() { 1 } else { 2 };
        let mut stays = Tx::new(self.catalog_gen, None, self.conn, self.level);
        (stays.bytes, stays.wrote, stays.snap) = (self.bytes + self.log.bytes + log + more, self.wrote, self.snap.clone());
        std::mem::swap(&mut stays.locks, &mut self.locks);
        Box::new(std::mem::replace(self, stays))
    }

    /// It is back, in place of what stayed.
    fn takes_over(&mut self, stayed: &mut Tx) {
        self.locks = std::mem::take(&mut stayed.locks);
        self.log.absorb(std::mem::take(&mut stayed.log));
        (self.used, stayed.bytes) = (Instant::now(), 0);
    }

    /// What its next plain SELECT reads, `view` and `cat` being the present.
    /// Before it writes or locks, all its SELECTs read one moment, so a
    /// transaction that only reads sees a consistent state and always
    /// commits. While it has read little and nothing of that has changed,
    /// that moment moves on to the present: it could as well have begun
    /// now, and a write after it meets fewer rows changed since.
    fn reads_from(&mut self, view: nadb_store::View, cat: std::sync::Arc<Catalog>, now: &dyn Reader) -> (nadb_store::View, std::sync::Arc<Catalog>) {
        match (self.level, &self.snap) {
            (Isolation::ReadUncommitted | Isolation::ReadCommitted, _) => return (view, cat),
            (Isolation::RepeatableRead, Some((v, c))) => return (v.clone(), c.clone()),
            _ => {}
        }
        if self.wrote && self.level == Isolation::Serializable {
            return (view, cat);
        }
        if let Some((v, c)) = &self.snap {
            let little = self.log.read <= 64 << 10 && self.log.gets.len() + self.log.scans.len() <= 64;
            if v.at == view.at || !little || !std::sync::Arc::ptr_eq(c, &cat) || self.log.changed(now).is_some() {
                return (v.clone(), c.clone());
            }
        }
        self.snap = Some((view.clone(), cat.clone()));
        (view, cat)
    }

    /// Rows of its own that its SELECTs see from an earlier moment.
    fn moved<'a>(&self, keys: impl Iterator<Item = &'a Vec<u8>>) {
        if self.level == Isolation::RepeatableRead && self.snap.is_some() {
            let of_tables = keys.filter(|k| k.len() > 6 && !k.starts_with(&[0; 4]));
            self.later.lock().unwrap_or_else(|p| p.into_inner()).keys.extend(of_tables.cloned());
        }
    }

    /// A statement's writes, saving what they replace while a savepoint is open.
    fn absorb(&mut self, changes: std::collections::BTreeMap<Vec<u8>, Option<Vec<u8>>>) {
        self.moved(changes.keys());
        let batch = std::sync::Arc::make_mut(&mut self.batch);
        for (k, v) in changes {
            if !self.savepoints.is_empty() && self.undo_seen.insert(k.clone()) {
                let prior = batch.changes.get(&k).cloned();
                self.bytes += k.len() + prior.as_ref().and_then(|p| p.as_ref()).map_or(0, |p| p.len()) + 48;
                self.undo.push((k.clone(), prior));
            }
            self.bytes += change_bytes(&k, &v);
            let key_len = k.len();
            self.encoded += Batch::encoded_change(key_len, &v);
            if let Some(old) = batch.changes.insert(k, v) {
                // The same key and flag were already counted.
                self.encoded -= Batch::encoded_change(key_len, &old);
            }
        }
    }

    /// Put back the writes as they were when the undo log was `pos` long.
    /// These tables are gone (temporary ones): nothing of them is written or
    /// checked at COMMIT.
    fn forget(&mut self, tables: &[u32]) {
        if tables.is_empty() {
            return;
        }
        let of = |k: &[u8]| k.first_chunk::<4>().is_some_and(|b| tables.contains(&u32::from_be_bytes(*b)));
        std::sync::Arc::make_mut(&mut self.batch).changes.retain(|k, _| !of(k));
        // (Kept in place, savepoints count them: undone, they are not written.)
        self.undo.iter_mut().filter(|(k, _)| of(k)).for_each(|(_, was)| *was = None);
        self.log.forget(tables);
        self.recount();
    }

    fn rollback_to(&mut self, pos: usize) {
        self.moved(self.undo[pos..].iter().map(|(k, _)| k));
        let batch = std::sync::Arc::make_mut(&mut self.batch);
        while self.undo.len() > pos {
            let (k, prior) = self.undo.pop().unwrap();
            match prior {
                None => {
                    batch.changes.remove(&k);
                }
                Some(v) => {
                    batch.changes.insert(k, v);
                }
            }
        }
        self.undo_seen.clear();
        self.recount();
    }

    /// Savepoints were released: the undo log is needed only back to the
    /// earliest one left.
    fn after_release(&mut self) {
        match self.savepoints.last() {
            None => {
                self.undo.clear();
                self.undo_seen.clear();
            }
            Some(&(_, pos)) => self.undo_seen = self.undo[pos..].iter().map(|(k, _)| k.clone()).collect(),
        }
        self.recount();
    }

    fn recount(&mut self) {
        self.bytes = self.savepoints.iter().map(|(n, _)| n.len() + 64).sum::<usize>() + self.undo.iter().map(|(k, p)| k.len() + p.as_ref().and_then(|p| p.as_ref()).map_or(0, |p| p.len()) + 48).sum::<usize>();
        self.encoded = Batch::default().encoded_len();
        for (k, v) in &self.batch.changes {
            self.bytes += change_bytes(k, v);
            self.encoded += Batch::encoded_change(k.len(), v);
        }
    }
}

/// The writes of a statement put to a transaction on a thread: as on the
/// loop, with what came to the part that stayed meanwhile.
#[test]
fn a_transaction_joined_on_a_thread_is_the_same() {
    for savepoint in [false, true] {
        let key = |t: u8, i: u32| [&[0, 0, 0, t, 0, 1][..], &i.to_be_bytes()].concat();
        let some = |from: u32, v: u8| {
            let mut b = Batch::default();
            (from..from + 3000).for_each(|i| b.put(key(9, i), vec![v; 5]));
            b
        };
        let log = |from: u32| {
            let mut l = TxLog::default();
            (from..from + 3000).for_each(|i| l.note_get(key(9, i), Some(i as u64)));
            l
        };
        let make = || {
            let mut t = Tx::new(7, None, 3, Isolation::RepeatableRead);
            t.absorb(some(0, 1).changes);
            t.log.absorb(log(0));
            if savepoint {
                t.savepoints.push(("s".into(), 0));
            }
            t
        };
        let (mut plain, mut t) = (make(), make());
        plain.absorb(some(1000, 2).changes);
        plain.log.absorb(log(1000));
        let want = || wanted(&Stmt::Commit, &some(1000, 2), &TxLog::default(), None);
        plain.locks.absorb(want());
        plain.log.note_get(key(8, 1), None);
        t.locks.absorb(want());
        let (tx, rx) = mpsc::sync_channel(1);
        let full = t.lend(batch_bytes(&some(1000, 2)), log(1000).bytes);
        assert!(t.locks.clash(&want()) && !full.locks.clash(&want()), "others see its locks meanwhile");
        assert!(t.bytes >= plain.bytes, "its place in the budget");
        t.log.note_get(key(8, 1), None);
        assert!(join(5, full, some(1000, 2), [TxLog::default(), log(1000)], tx).is_none());
        let Ok(Ev::Joined { seq: 5, tx: Some(mut full) }) = rx.recv() else { panic!() };
        full.takes_over(&mut t);
        assert_eq!(full.batch.changes, plain.batch.changes);
        assert_eq!((full.bytes, full.encoded, full.undo.len(), full.undo_seen.len()), (plain.bytes, plain.encoded, plain.undo.len(), plain.undo_seen.len()));
        assert_eq!((&full.log.gets, full.log.stale, full.log.bytes, full.conn, full.catalog_gen), (&plain.log.gets, false, plain.log.bytes, 3, 7));
        assert!(full.locks.clash(&want()) && full.locks.bytes == plain.locks.bytes);
        // Read anew with another value: as before, it cannot commit.
        full.log.absorb({ let mut l = TxLog::default(); l.note_get(key(9, 5), Some(99)); l });
        assert!(full.log.stale);
    }
}

/// No thread can start and the loop's queue is full: done at once and given
/// back, where the loop would have waited for itself.
#[test]
fn what_finds_no_thread_is_not_sent() {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(Ev::Stopped).unwrap();
    let back = beside("join", 1 << 60, tx.clone(), || Ev::Joined { seq: 4, tx: None });
    assert!(matches!(back, Some(Ev::Joined { seq: 4, .. })));
    assert!(matches!(rx.recv(), Ok(Ev::Stopped)) && rx.try_recv().is_err());
    assert!(beside("join", crate::STACK, tx, || Ev::Joined { seq: 5, tx: None }).is_none());
    assert!(matches!(rx.recv(), Ok(Ev::Joined { seq: 5, .. })));
}

/// A COMMIT whose thread panics, wherever: it has an answer and is undone.
#[test]
fn a_commit_that_panics_on_its_thread_is_answered() {
    struct At(bool);
    impl Reader for At {
        fn get(&self, _: &[u8]) -> Option<Vec<u8>> { if self.0 { panic!("a broken block") } None }
        fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![] }
    }
    let run = |read: bool, encode: bool| {
        let mut log = TxLog::default();
        log.note_get(vec![9; 9], None);
        check_commit(log, Default::default(), &At(read), |_| if encode { panic!("no memory") } else { Some(vec![1]) })
    };
    let fine = run(false, false);
    assert!(fine.0.is_ok() && fine.3 == Some(vec![1]));
    for (read, encode) in [(true, false), (false, true)] {
        assert!(matches!(run(read, encode).0, Err(e) if e.contains("rolled back")));
    }
}

/// A counter that others raised while the COMMIT was made ready is put into
/// what was encoded.
#[test]
fn counters_in_what_was_encoded() {
    struct At(u64);
    impl Reader for At {
        fn get(&self, _: &[u8]) -> Option<Vec<u8>> { Some(self.0.to_le_bytes().to_vec()) }
        fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![] }
    }
    let counter = |n: u8| vec![0, 0, 0, 0, 0, 0, b'A', n];
    for there in [3, 900] {
        let mut t = Tx::new(0, None, 1, Isolation::RepeatableRead);
        t.absorb([(vec![0, 0, 0, 0, 0, 0, b'0'], Some(vec![1; 30])), (counter(1), Some(500u64.to_le_bytes().into())), (counter(2), Some(2u64.to_le_bytes().into())), (vec![0, 0, 0, 5], None)].into());
        let mut encoded = Some(t.batch.encode());
        let b = t.into_batch(&At(there), &mut encoded);
        assert_eq!(b.changes[&counter(1)], Some(there.max(500).to_le_bytes().to_vec()));
        assert_eq!(encoded, Some(b.encode()));
    }
}

#[test]
fn infile_transaction_size_tracks_replacements_and_undo() {
    let mut t = Tx::new(0, None, 1, Isolation::RepeatableRead);
    let key = vec![1, 2, 3];
    let check = |t: &Tx| assert_eq!(t.encoded, t.batch.encode().len());
    check(&t);
    t.absorb([(key.clone(), Some(vec![42; 80]))].into());
    check(&t);
    t.savepoints.push(("start".into(), 0));
    for value in [None, Some(vec![4]), Some(vec![5; 300])] {
        t.absorb([(key.clone(), value)].into());
        check(&t);
    }
    t.absorb([(vec![4; 9], None)].into());
    check(&t);
    t.rollback_to(0);
    check(&t);
    assert_eq!(t.batch.changes[&key], Some(vec![42; 80]));
}

/// The shared state a transaction's statements read (not its own writes):
/// point reads with the value seen, and scanned pages with a hash of what
/// they held. COMMIT reads them again; any difference fails it.
#[derive(Default)]
pub(crate) struct TxLog {
    /// Everything noted here was read from the shared state at this version
    /// or a later one (0: not known). What was not written since is as it
    /// was, and COMMIT need not read it again.
    since: u64,
    // Only for a SERIALIZABLE read worker. Deliver bounded chunks to the
    // transaction owner before scanning further or sending a terminal event.
    report: Option<(u64, SyncSender<Ev>)>,
    overflow: bool,
    /// Key -> hash of the value read (None: absent). Once per key (review
    /// of e51ef46: every repeated read kept a full copy of a 4 MiB row, 166
    /// reads OOM'd a 768 MiB leader).
    /// The last bool here and in scans is true only for reads made solely
    /// to resolve a zone. It matters until the statement takes its locks.
    gets: HashMap<Vec<u8>, (Option<u64>, bool)>,
    /// (start, end, limit) -> hash of the page read.
    /// ... and where that page ended.
    scans: HashMap<(Vec<u8>, Vec<u8>, usize), (u64, Vec<u8>, usize, bool)>,
    /// Two reads of one key or page saw different contents: COMMIT fails.
    stale: bool,
    /// A counter was asked for, which nothing here says.
    counters: bool,
    /// Bytes the log holds (charged to the open-transaction budget).
    bytes: usize,
    /// Bytes of the rows read: what looking at them again would cost.
    read: usize,
}

impl TxLog {
    fn deliver(&mut self) {
        let Some((tx, back)) = self.report.take() else { return };
        let log = std::mem::take(self);
        self.since = log.since;
        let accepted = nadb_store::cpu::blocking(|| {
            let (sent, rx) = mpsc::channel();
            back.send(Ev::TxReads { tx, log, accepted: Some(sent) }).is_ok() && rx.recv().unwrap_or(false)
        });
        self.overflow = !accepted;
        if accepted { self.report = Some((tx, back)); }
    }
    fn check_size(&mut self) {
        if self.bytes >= crate::stream::BATCH && self.report.is_some() {
            self.deliver();
            if self.overflow { std::panic::resume_unwind(Box::new("transaction read limit exceeded")); }
        }
    }

    fn is_empty(&self) -> bool {
        self.gets.is_empty() && self.scans.is_empty()
    }

    fn absorb(&mut self, mut o: TxLog) {
        self.stale |= o.stale;
        self.since = match (self.is_empty(), o.is_empty()) {
            (true, _) => o.since,
            (_, true) => self.since,
            _ => self.since.min(o.since),
        };
        self.read += o.read;
        if self.gets.is_empty() && self.scans.is_empty() && !self.stale && self.report.is_none() && !nadb_sql::tz::looking_up() {
            // (As if each was noted; only the locks asked for the zones.)
            o.gets.values_mut().for_each(|g| g.1 = false);
            o.scans.values_mut().for_each(|s| s.3 = false);
            std::mem::swap(&mut self.gets, &mut o.gets);
            std::mem::swap(&mut self.scans, &mut o.scans);
            self.bytes += std::mem::take(&mut o.bytes);
            return;
        }
        for (k, (v, _)) in std::mem::take(&mut o.gets) {
            self.note_get(k, v);
        }
        for ((st, e, l), (h, to, bytes, _)) in std::mem::take(&mut o.scans) {
            self.note_scan(st, e, l, h, to, bytes);
        }
    }

    /// Not what was read of these tables.
    fn forget(&mut self, tables: &[u32]) {
        let of = |k: &[u8]| k.first_chunk::<4>().is_some_and(|b| tables.contains(&u32::from_be_bytes(*b)));
        self.gets.retain(|k, _| !of(k));
        self.scans.retain(|(k, ..), _| !of(k));
    }

    fn long(&self) -> bool {
        self.read > 256 << 10 || self.gets.len() + self.scans.len() > 500
    }

    /// All it looked at.
    fn ranges(&self) -> crate::rowlocks::Ranges {
        let mut all = crate::rowlocks::Ranges::default();
        self.gets.keys().for_each(|k| all.note(k, &[k.as_slice(), &[0]].concat()));
        self.scans.iter().for_each(|((from, ..), (_, to, ..))| all.note(from, to));
        all
    }

    /// Is any of it no longer so?
    fn changed(&self, now: &dyn Reader) -> Option<&'static str> {
        if self.gets.iter().any(|(k, (v, _))| !now.unwritten(k, None, self.since) && now.get(k).map(|x| value_hash(&x)) != *v) {
            return Some("a row this transaction read was changed by another transaction that committed first; it was rolled back, try it again");
        }
        // Long ones without a copy: COMMIT copied all that was read again, and
        // after a sum over 520 MiB it answered 1205 (P187).
        let again = |s: &[u8], e: &[u8], limit: usize, bytes: usize| {
            if bytes <= 64 << 10 {
                return page_hash(&now.scan(s, e, limit));
            }
            let (mut h, mut n) = (RowHash::default(), 0);
            now.visit(s, e, &mut |k, v| {
                h.row(k, v);
                n += 1;
                n < limit
            });
            h.0
        };
        if self.scans.iter().any(|((s, e, limit), (h, _, bytes, _))| !now.unwritten(s, Some(e), self.since) && again(s, e, *limit, *bytes) != *h) {
            return Some("rows this transaction scanned were changed by another transaction that committed first; it was rolled back, try it again");
        }
        None
    }

    fn note_get(&mut self, k: Vec<u8>, v: Option<u64>) {
        match self.gets.get_mut(&k) {
            Some((old, zone)) => {
                self.stale |= *old != v;
                *zone &= nadb_sql::tz::looking_up();
            }
            None => {
                self.bytes += k.len() + 64;
                self.gets.insert(k, (v, nadb_sql::tz::looking_up()));
                self.check_size();
            }
        }
    }

    fn note_scan(&mut self, st: Vec<u8>, e: Vec<u8>, l: usize, h: u64, to: Vec<u8>, bytes: usize) {
        let key = (st, e, l);
        match self.scans.get_mut(&key) {
            Some((old, _, _, zone)) => {
                self.stale |= *old != h;
                *zone &= nadb_sql::tz::looking_up();
            }
            None => {
                self.bytes += key.0.len() + key.1.len() + to.len() + 104;
                self.scans.insert(key, (h, to, bytes, nadb_sql::tz::looking_up()));
                self.check_size();
            }
        }
    }
}

/// What was read, to tell whether it is still so: eight bytes at a time.
struct RowHash(u64);

impl Default for RowHash {
    fn default() -> RowHash {
        RowHash(0xcbf2_9ce4_8422_2325)
    }
}

impl RowHash {
    fn word(&mut self, w: u64) {
        let h = (self.0 ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = h ^ (h >> 32);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.word(b.len() as u64);
        let mut words = b.chunks_exact(8);
        words.by_ref().for_each(|w| self.word(u64::from_le_bytes(w.try_into().unwrap())));
        let mut last = [0; 8];
        last[..words.remainder().len()].copy_from_slice(words.remainder());
        self.word(u64::from_le_bytes(last));
    }
    fn row(&mut self, k: &[u8], v: &[u8]) {
        self.bytes(k);
        self.bytes(v);
    }
}

fn value_hash(v: &[u8]) -> u64 {
    let mut h = RowHash::default();
    h.bytes(v);
    h.0
}

impl Tx {
    /// The tables this transaction read or wrote: the table id that starts
    /// each key of its writes and reads (0, the catalog's own, left out).
    fn tables_used(&self) -> HashSet<u32> {
        let id = |k: &[u8]| k.get(..4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).filter(|&i| i != 0);
        self.batch.changes.keys().filter_map(|k| id(k)).chain(self.log.gets.keys().filter_map(|k| id(k))).chain(self.log.scans.keys().filter_map(|(a, _, _)| id(a))).collect()
    }

    /// As MySQL, whose metadata locks hold back only DDL on tables a
    /// transaction used: another session's CREATE TABLE while this one is
    /// open (a migration on a second connection) is no conflict; a change
    /// to a table it used is (the change is not waited for, as MySQL would:
    /// this transaction is rolled back instead).
    fn schema_changed_under(&self, now: Option<&Catalog>) -> bool {
        let (Some(was), Some(now)) = (self.began_with.as_deref(), now) else { return true };
        // A view it used, made anew between two reads of it, is one (review
        // of d6aa829); another is not.
        let view = |v: &nadb_sql::views::View| (v.definer.clone(), v.invoker, v.text.clone(), v.named, v.check, v.algorithm);
        if self.views.iter().any(|n| was.views.get(n).map(|v| view(v)) != now.views.get(n).map(|v| view(v))) {
            return true;
        }
        let used = self.tables_used();
        if used.is_empty() {
            return false;
        }
        // A table changed, made or dropped since BEGIN conflicts if it is one
        // this transaction used, or if its foreign keys, before or after,
        // point at one: a key added to a child of a parent whose rows this
        // transaction deletes must see those deletes (review of d6aa829:
        // the child was left pointing at a deleted parent).
        let refs = |cat: &Catalog, t: &nadb_sql::catalog::TableDef| -> Vec<u32> {
            let db = t.name.split_once('.').map(|(d, _)| d).unwrap_or("");
            t.foreign_keys
                .iter()
                .filter_map(|fk| {
                    let full = if fk.ref_table.contains('.') { fk.ref_table.clone() } else { format!("{}.{}", db, fk.ref_table) };
                    cat.get(&full).map(|p| p.id)
                })
                .collect()
        };
        let names: HashSet<&String> = was.tables.keys().chain(now.tables.keys()).collect();
        names.into_iter().any(|n| {
            let (a, b) = (was.tables.get(n), now.tables.get(n));
            let same = match (a, b) {
                (Some(a), Some(b)) => a.id == b.id && was.create_sql.get(n) == now.create_sql.get(n) && was.triggers.get(n) == now.triggers.get(n),
                _ => false,
            };
            if same {
                return false;
            }
            let mut ids: Vec<u32> = Vec::new();
            if let Some(a) = a {
                ids.push(a.id);
                ids.extend(refs(was, a));
            }
            if let Some(b) = b {
                ids.push(b.id);
                ids.extend(refs(now, b));
            }
            ids.iter().any(|i| used.contains(i))
        })
    }

    fn writes_as(&mut self, opts: &SqlOpts, stmt: &Stmt, cat: Option<&Catalog>, db: &str) {
        let (Some(me), Some(w)) = (opts.actor(), &opts.who) else { return };
        let (Some(access), Some(roles)) = (&w.access, &w.roles) else { return };
        let mapping = w.claims.as_ref().map(|c| c.mapping.clone());
        if !self.rights.iter().any(|r| r.mapping == mapping && (std::sync::Arc::ptr_eq(&r.access, access) || (r.who == *me && r.roles == *roles && r.access == *access))) {
            self.rights.push(Rights { who: me.clone(), roles: roles.clone(), access: access.clone(), mapping });
        }
        // Through a view: with the right on it, and with its definer's.
        let Some(cat) = cat.filter(|c| !c.views.is_empty()) else { return };
        for n in nadb_sql::views::write_needs(stmt, cat, &opts.session(db)) {
            if let Some(v) = nadb_sql::views::view_of(cat, &n.view).filter(|v| !v.invoker) {
                let who = nadb_sql::access::definer_of(v);
                let access = cat.acl.access(&who, None);
                let roles = nadb_sql::acl::role_list(&access.active);
                if !self.rights.iter().any(|r| r.who == who && r.mapping.is_none() && r.roles == roles && *r.access == *access) {
                    self.rights.push(Rights { who, roles, access, mapping: None });
                }
            }
            self.through.insert(n.view);
        }
    }

    /// Was a right on a table it wrote taken away since (doc 06 section 5)?
    fn rights_lost(&self, cat: &Catalog) -> bool {
        if self.rights.iter().filter_map(|r| r.mapping.as_ref()).any(|m| !cat.acl.mappings.contains(m)) {
            return true;
        }
        let changed: Vec<_> = self.rights.iter().map(|r| (&r.access, cat.acl.access(&r.who, Some(&r.roles)))).filter(|(was, now)| **was != *now).collect();
        if changed.is_empty() {
            return false;
        }
        let wrote: HashSet<u32> = self.batch.changes.keys().filter_map(|k| k.get(..4).map(|b| u32::from_be_bytes(b.try_into().unwrap()))).collect();
        cat.tables.values().filter(|t| wrote.contains(&t.id)).map(|t| &t.name).chain(&self.through).filter_map(|n| n.split_once('.')).any(|(db, tbl)| changed.iter().any(|(was, now)| !now.still(was, db, tbl)))
    }

    fn conflict(&self, now: &dyn Reader, catalog_gen: u64, now_cat: Option<&Catalog>) -> Option<String> {
        if !self.wrote {
            return None; // it only read, and all of it at one moment
        }
        self.conflict_but_reads(catalog_gen, now_cat).or_else(|| self.log.changed(now).map(String::from))
    }

    /// Why it cannot commit, without a look at what it read.
    fn conflict_but_reads(&self, catalog_gen: u64, now_cat: Option<&Catalog>) -> Option<String> {
        if catalog_gen != self.catalog_gen && now_cat.is_some_and(|c| self.rights_lost(c)) {
            return Some("a right this transaction wrote with was taken away; it was rolled back".into());
        }
        if catalog_gen != self.catalog_gen && self.schema_changed_under(now_cat) {
            return Some("a table definition changed during the transaction; it was rolled back, try it again".into());
        }
        if self.log.stale {
            return Some("a row this transaction read twice was changed in between by another transaction; it was rolled back, try it again".into());
        }
        None
    }

    /// What it writes, with its counters no lower than they are now.
    /// (`encoded`: what was made of it before, which then has them too.)
    fn into_batch(mut self, now: &dyn Reader, encoded: &mut Option<Vec<u8>>) -> Batch {
        let mut b = std::sync::Arc::try_unwrap(std::mem::take(&mut self.batch)).unwrap_or_else(|a| (*a).clone());
        // (They are near the front: the keys of the catalog come first.)
        let mut at = 5 + b.changes.range(..counters().start).map(|(k, v)| Batch::encoded_change(k.len(), v)).sum::<usize>();
        for (k, v) in b.changes.range_mut(counters()) {
            let value = at + 4 + k.len() + 5;
            at += Batch::encoded_change(k.len(), v);
            let mine = v.as_ref().map(|x| counter_value(x)).unwrap_or(0);
            let there = now.get(k).map(|x| counter_value(&x)).unwrap_or(0);
            let new = mine.max(there).to_le_bytes();
            match (encoded.as_mut().and_then(|e| e.get_mut(value..value + 8)), &v) {
                (Some(there), Some(old)) if old.len() == 8 => there.copy_from_slice(&new),
                _ => *encoded = None,
            }
            *v = Some(new.to_vec());
        }
        b
    }
}

fn page_bytes(page: &[(Vec<u8>, Vec<u8>)]) -> usize {
    page.iter().map(|(k, v)| k.len() + v.len()).sum()
}

fn page_hash(page: &[(Vec<u8>, Vec<u8>)]) -> u64 {
    let mut h = RowHash::default();
    page.iter().for_each(|(k, v)| h.row(k, v));
    h.0
}

/// Auto-increment counter keys (catalog prefix, then 'A').
fn is_counter(k: &[u8]) -> bool {
    k.len() > 6 && k[..6] == [0, 0, 0, 0, 0, 0] && k[6] == b'A'
}

fn counters() -> std::ops::Range<Vec<u8>> {
    vec![0, 0, 0, 0, 0, 0, b'A']..vec![0, 0, 0, 0, 0, 0, b'A' + 1]
}

fn counter_value(v: &[u8]) -> u64 {
    v.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0)
}

/// What a statement reads: a transaction's own writes (`batch`) over the
/// shared state, auto-increment counters raised past ids reserved by open
/// transactions, and (in a transaction) a note of each shared read.
struct TxReader<'a> {
    base: &'a dyn Reader,
    batch: &'a Batch,
    reserved: &'a HashMap<Vec<u8>, u64>,
    log: Option<&'a std::cell::RefCell<TxLog>>,
}

/// A TxReader over a reader of its own (`narrow`).
struct OwnBase<'a> {
    base: Box<dyn Reader + 'a>,
    batch: &'a Batch,
    reserved: &'a HashMap<Vec<u8>, u64>,
}

impl OwnBase<'_> {
    fn tx(&self) -> TxReader<'_> {
        TxReader { base: &*self.base, batch: self.batch, reserved: self.reserved, log: None }
    }
}

impl Reader for OwnBase<'_> {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.tx().get(k)
    }
    fn get_many(&self, keys: &[&[u8]], most: usize) -> Option<Vec<Option<Vec<u8>>>> {
        self.tx().get_many(keys, most)
    }
    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.tx().scan(start, end, limit)
    }
    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.tx().scan_rev(start, end, limit)
    }
    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        self.tx().scan_page(start, end, limit, back)
    }
    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.tx().visit(start, end, f)
    }
    fn visit_until(&self, start: &[u8], end: &[u8], until: Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        self.tx().visit_until(start, end, until, f)
    }
    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.tx().visit_where(start, end, keep, f)
    }
    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        self.tx().count(start, end)
    }
    fn tally(&self, start: &[u8], end: &[u8]) -> usize {
        self.tx().tally(start, end)
    }
    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.tx().rough(start, end)
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.tx().inside(start, end)
    }
}

impl Reader for TxReader<'_> {
    fn index_only(&self, table: u32) -> bool {
        self.log.is_none() && self.batch.is_empty() && self.base.index_only(table)
    }
    /// (What is noted for COMMIT is compared with whole rows there, so it is
    /// read whole. Its own rows are whole, those of `base` may be short.)
    fn narrow<'b>(&'b self, table: u32, need: &[bool]) -> Option<Box<dyn Reader + 'b>> {
        if self.log.is_some() {
            return None;
        }
        let base = self.base.narrow(table, need)?;
        Some(if self.batch.is_empty() { base } else { Box::new(OwnBase { base, batch: self.batch, reserved: self.reserved }) })
    }

    fn recorded(&self) -> bool {
        self.log.is_some()
    }

    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        // An AUTO_INCREMENT counter is past every id handed out: this
        // transaction's, committed ones and those reserved by other open
        // transactions (review of dee7926: A got 1, B 2, then A 2 again).
        // A reset in this transaction's own writes stands.
        if is_counter(k) {
            if let (true, Some(l)) = (self.batch.changes.contains_key(k), self.log) {
                l.borrow_mut().counters = true;
            }
            if let Some(mine) = self.batch.changes.get(k) {
                let Some(mine) = mine else { return None };
                let base = self.base.get(k).map(|x| counter_value(&x)).unwrap_or(0);
                let r = self.reserved.get(k).copied().unwrap_or(0);
                return Some(counter_value(mine).max(base).max(r).to_le_bytes().to_vec());
            }
        }
        if let Some(v) = self.batch.changes.get(k) {
            return v.clone();
        }
        let v = self.base.get(k);
        if is_counter(k) {
            if let Some(l) = self.log {
                l.borrow_mut().counters = true;
            }
            return match self.reserved.get(k) {
                Some(r) => Some(counter_value(v.as_deref().unwrap_or(&[])).max(*r).to_le_bytes().to_vec()),
                None => v,
            };
        }
        if let Some(l) = self.log {
            let mut l = l.borrow_mut();
            l.read += v.as_ref().map_or(0, |v| v.len());
            l.note_get(k.to_vec(), v.as_deref().map(value_hash));
        }
        v
    }

    fn get_many(&self, keys: &[&[u8]], most: usize) -> Option<Vec<Option<Vec<u8>>>> {
        if keys.iter().any(|k| is_counter(k)) {
            return None;
        }
        let (lo, hi) = (*keys.iter().min()?, *keys.iter().max()?);
        // (Through the reader below, which records nothing: each key is
        // recorded here as a point, hit or miss, as `get` does.)
        let found = self.base.scan(lo, &[hi, &[0]].concat(), most.saturating_add(1));
        if found.len() > most {
            return None;
        }
        let mut log = self.log.map(|l| l.borrow_mut());
        Some(keys.iter().map(|&k| {
            if let Some(v) = self.batch.changes.get(k) {
                return v.clone();
            }
            let v = found.binary_search_by(|(f, _)| f.as_slice().cmp(k)).ok().map(|i| found[i].1.clone());
            if let Some(l) = log.as_mut() {
                l.read += v.as_ref().map_or(0, |v| v.len());
                l.note_get(k.to_vec(), v.as_deref().map(value_hash));
            }
            v
        }).collect())
    }

    fn count(&self, start: &[u8], end: &[u8]) -> usize {
        if self.batch.is_empty() && self.log.is_none() {
            return self.base.count(start, end);
        }
        // Include staged changes and record the shared rows for COMMIT.
        let mut n = 0;
        self.visit(start, end, &mut |_, _| {
            n += 1;
            true
        });
        n
    }

    fn tally(&self, start: &[u8], end: &[u8]) -> usize {
        TxReader { log: None, ..*self }.count(start, end)
    }

    fn parallel(&self, start: &[u8], end: &[u8], work: &nadb_sql::catalog::ParWork) -> bool {
        // (Staged writes and the record of reads are one thread's.)
        self.batch.is_empty() && self.log.is_none() && self.base.parallel(start, end, work)
    }

    fn get_sorted(&self, keys: &[&[u8]]) -> Option<Vec<Option<Option<Vec<u8>>>>> {
        if self.batch.is_empty() && self.log.is_none() && !keys.iter().any(|k| is_counter(k)) { self.base.get_sorted(keys) } else { None }
    }

    fn about(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        if self.batch.is_empty() && self.log.is_none() { self.base.about(start, end) } else { None }
    }

    fn rough(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.base.rough(start, end)
    }
    fn inside(&self, start: &[u8], end: &[u8]) -> Option<u64> {
        self.base.inside(start, end)
    }

    fn visit_until(&self, start: &[u8], end: &[u8], until: Instant, f: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        if self.batch.is_empty() && self.log.is_none() {
            return self.base.visit_until(start, end, until, f);
        }
        self.visit(start, end, f);
        None
    }

    fn visit(&self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if self.batch.is_empty() && self.log.is_none() {
            return self.base.visit(start, end, f);
        }
        if start >= end {
            return;
        }
        // Lent by the shared state, not copied, and recorded for COMMIT a
        // stretch at a time.
        let (mut from, mut hash, mut n, mut bytes) = (start.to_vec(), RowHash::default(), 0, 0);
        let note = |from: Vec<u8>, to: Vec<u8>, n: usize, hash: u64, bytes: usize| {
            if let Some(l) = self.log {
                let mut l = l.borrow_mut();
                l.read += bytes;
                if from < to {
                    l.note_scan(from, to.clone(), n + 1, hash, to, bytes);
                }
            }
        };
        let own = self.batch.changes.range::<[u8], _>((std::ops::Bound::Included(start), std::ops::Bound::Excluded(end)));
        let mut shared = |k: &[u8], v: &[u8]| {
            if self.log.is_none() {
                return;
            }
            hash.row(k, v);
            n += 1;
            bytes += k.len() + v.len();
            if n >= 1000 || bytes >= nadb_sql::catalog::PAGE_BYTES {
                let to = [k, &[0]].concat();
                note(std::mem::replace(&mut from, to.clone()), to, n, std::mem::take(&mut hash).0, bytes);
                (n, bytes) = (0, 0);
            }
        };
        let stop = crate::overlay::visit_over(self.base, own.map(|(k, v)| (k.as_slice(), v.as_deref())), start, end, &mut shared, f);
        note(from, stop.map_or(end.to_vec(), |k| [k.as_slice(), &[0]].concat()), n, hash.0, bytes);
    }

    fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        if self.batch.is_empty() && self.log.is_none() {
            return self.base.visit_where(start, end, keep, f);
        }
        self.visit(start, end, &mut |k, v| !keep(v) || f(k, v))
    }

    fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        // As `scan`, from the end. Only the stretch looked at is recorded:
        // a change beyond it must not fail the COMMIT, whether or not this
        // transaction has written (review of 899db0f).
        let mut out = Vec::new();
        let mut hi = end.to_vec();
        while limit > 0 {
            let mut page = self.base.scan_rev(start, &hi, limit);
            let full = page.len() == limit;
            let lo = if full { page.last().unwrap().0.clone() } else { start.to_vec() };
            page.reverse();
            let mut merged: BTreeMap<Vec<u8>, Vec<u8>> = page.iter().cloned().collect();
            for (k, v) in self.batch.changes.range(lo.clone()..hi.clone()) {
                match v {
                    Some(v) => merged.insert(k.clone(), v.clone()),
                    None => merged.remove(k),
                };
            }
            out.extend(merged.into_iter().rev());
            if let Some(l) = self.log {
                // As the forward read COMMIT can repeat, with room for one
                // more, and no further than the last row given: its own rows
                // may have pushed shared ones out (review of 0f28e78).
                let from = if out.len() >= limit { lo.clone().max(out[limit - 1].0.clone()) } else { lo.clone() };
                page.retain(|(k, _)| *k >= from);
                let mut l = l.borrow_mut();
                l.read += page_bytes(&page);
                l.note_scan(from, hi.clone(), page.len() + 1, page_hash(&page), hi.clone(), page_bytes(&page));
            }
            if !full || out.len() >= limit {
                break;
            }
            hi = lo;
        }
        out.truncate(limit);
        out
    }

    fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.batch.is_empty() && self.log.is_none() {
            return self.base.scan(start, end, limit);
        }
        self.over(start, end, limit)
    }

    fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        if self.batch.is_empty() && self.log.is_none() {
            return self.base.scan_page(start, end, limit, back);
        }
        self.bounded(start, end, limit, back)
    }
}

impl TxReader<'_> {
    /// Page through shared rows and staged changes in the same direction.
    /// Merge references, so a large batch is never copied into a tiny page.
    fn bounded(&self, start: &[u8], end: &[u8], limit: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let (mut lo, mut hi) = (start.to_vec(), end.to_vec());
        let mut ask = limit;
        while lo < hi && limit > 0 {
            let (page, full) = self.base.scan_page(&lo, &hi, ask, back);
            let mut from = lo.clone();
            let mut to = hi.clone();
            if let Some((k, _)) = page.last().filter(|_| full) {
                if back {
                    from = k.clone();
                } else {
                    to = [k.as_slice(), &[0]].concat();
                }
            }
            let own = self.batch.changes.range(from.clone()..to.clone());
            let own: Box<dyn Iterator<Item = _> + '_> = if back { Box::new(own.rev()) } else { Box::new(own) };
            let mut own = own.peekable();
            let mut shared = page.iter().peekable();
            let (mut out, mut held, mut more) = (Vec::new(), 0, full && !page.is_empty());
            loop {
                let choose = match (own.peek(), shared.peek()) {
                    (None, None) => break,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (Some((k, _)), Some((base, _))) if *k == base => { shared.next(); true }
                    (Some((k, _)), Some((base, _))) => (*k > base) == back,
                };
                let (k, v) = if choose {
                    let (k, Some(v)) = own.next().unwrap() else { continue };
                    (k, v)
                } else {
                    let (k, v) = shared.next().unwrap();
                    (k, v)
                };
                held += k.len() + v.len();
                out.push((k.clone(), v.clone()));
                if out.len() == limit || held >= nadb_sql::catalog::PAGE_BYTES {
                    more = true;
                    if back { from = k.clone(); } else { to = [k.as_slice(), &[0]].concat(); }
                    break;
                }
            }
            if let Some(log) = self.log {
                // COMMIT replays the exact shared interval, in forward order.
                let mut seen: Vec<_> = page.into_iter().filter(|(k, _)| k >= &from && k < &to).collect();
                if back { seen.reverse(); }
                let mut log = log.borrow_mut();
                let n = page_bytes(&seen);
                log.read += n;
                log.note_scan(from.clone(), to.clone(), seen.len() + 1, page_hash(&seen), to.clone(), n);
            }
            if !out.is_empty() || !more { return (out, more); }
            // The whole shared page was deleted here. Grow the next one
            // even for LIMIT 1, keeping the output limit and the exact
            // window above. Adjacent windows join in TxLog::ranges.
            ask = ask.saturating_mul(8).min(4096).max(limit);
            if back { hi = from; } else { lo = to; }
        }
        (Vec::new(), false)
    }

    /// The batch over the shared state for an unpaged read.
    fn over(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        // Page through the shared state, laying the batch over each stretch,
        // until `limit` rows (deletions in the batch can thin a page out).
        let mut out = Vec::new();
        let mut from = start.to_vec();
        loop {
            let page = self.base.scan(&from, end, limit);
            let full = page.len() == limit && limit > 0;
            let bound = match page.last() {
                Some((k, _)) if full => [k.as_slice(), &[0]].concat(),
                _ => end.to_vec(),
            };
            // Per shared row what is recorded if it is the last one looked at.
            let mut upto: Vec<(Vec<u8>, u64, usize)> = Vec::new();
            if self.log.is_some() {
                let (mut hash, mut bytes) = (RowHash::default(), 0);
                upto.extend(page.iter().map(|(k, v)| {
                    hash.row(k, v);
                    bytes += k.len() + v.len();
                    (k.clone(), hash.0, bytes)
                }));
            }
            let mut merged: BTreeMap<Vec<u8>, Vec<u8>> = page.into_iter().collect();
            for (k, v) in self.batch.changes.range(from.clone()..bound.clone()) {
                match v {
                    Some(v) => merged.insert(k.clone(), v.clone()),
                    None => merged.remove(k),
                };
            }
            if let Some(l) = self.log {
                // With rows of its own among them the last one returned comes
                // before the page's last: what lies behind it was not read
                // (P197: a row inserted there failed the COMMIT).
                let left = limit - out.len();
                let to = match merged.keys().nth(left.saturating_sub(1)) {
                    Some(last) if merged.len() > left || full => [last.as_slice(), &[0]].concat(),
                    _ => bound.clone(),
                };
                let n = upto.partition_point(|(k, ..)| *k < to);
                let (hash, bytes) = n.checked_sub(1).map_or((RowHash::default().0, 0), |i| (upto[i].1, upto[i].2));
                let mut l = l.borrow_mut();
                l.read += bytes;
                l.note_scan(from.clone(), to.clone(), n + 1, hash, to, bytes);
            }
            out.extend(merged);
            if !full || out.len() >= limit {
                break;
            }
            from = bound;
        }
        out.truncate(limit);
        out
    }
}

pub fn unhex(h: &str) -> Option<Vec<u8>> {
    if h.len() % 2 != 0 {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    h.as_bytes().chunks_exact(2).map(|p| Some(digit(p[0])? << 4 | digit(p[1])?)).collect()
}

/// (Every statement of an account has a few of these: P331.)
pub use nadb_sql::hashfn::hex;

/// A value as JSON. Integers beyond 2^53 and decimals are strings, so a
/// browser does not round them.
pub(crate) fn value_json(v: &nadb_sql::value::Value, kind: &nadb_sql::value::Kind) -> String {
    use nadb_sql::value::{Kind, Value};
    match v {
        Value::Null => "null".into(),
        Value::Int(i) if i.unsigned_abs() <= 1 << 53 => i.to_string(),
        Value::UInt(u) if *u <= 1 << 53 => u.to_string(),
        // A FLOAT column holds a 32-bit value: show the fewest digits that
        // read back as the same 32-bit value, as MySQL does (407.7, not
        // 407.70001220703125, the same stored number printed as a double).
        // Very large and small ones with an exponent, as MySQL: written out,
        // 1e-300 is more digits than a number read back may have (it was 0).
        Value::Float(f) if f.is_finite() && *f != 0.0 && !(1e-15..1e15).contains(&f.abs()) => match kind {
            Kind::Float { single: true, .. } => format!("{:e}", *f as f32),
            _ if f.abs() > 1.0 => nadb_sql::value::double_text(*f),
            _ => format!("{:e}", f),
        },
        Value::Float(f) if f.is_finite() && matches!(kind, Kind::Float { single: true, .. }) => format!("{}", *f as f32),
        Value::Float(f) if f.is_finite() => format!("{}", f),
        Value::Float(_) => "null".into(),
        Value::Bytes(b) => match std::str::from_utf8(b) {
            Ok(t) => format!("\"{}\"", esc(t)),
            Err(_) => format!("{{\"hex\":\"{}\"}}", hex(b)),
        },
        other => format!("\"{}\"", esc(&other.to_text().unwrap_or_default())),
    }
}

/// The catalog, with its accounts, as of the last entry applied.
/// (`term`: of that entry, if it is known.)
fn renew(catalog: &mut Option<Catalog>, accounts_changed: &mut bool, base: &dyn Reader, term: Option<u64>) -> Result<(), String> {
    if catalog.is_none() || *accounts_changed {
        *catalog = Some(match catalog.take() {
            Some(c) => nadb_sql::acl::Acl::load(base, &c).map(|a| Catalog { acl: Arc::new(a), ..c })?,
            None => Catalog::load(base)?,
        });
        *accounts_changed = false;
    }
    if let Some(c) = catalog.as_mut().filter(|c| c.judged.is_none()) {
        nadb_sql::rules::judge(c, base, term);
    }
    Ok(())
}

/// ROWS and COUNT for an account: the rows and columns its SELECT would see,
/// by the accounts, grants and policies of the same moment as the rows.
fn read_as(who: &nadb_sql::acl::Who, cat: &Catalog, rd: &dyn Reader, at: u64, cmd: Cmd) -> String {
    let access = cat.acl.access(who, None);
    let s = Session { user: who.0.clone(), host: who.1.clone(), roles: Some(nadb_sql::acl::role_list(&access.active)), access: Some(access), ..Session::default() };
    let t0 = Instant::now();
    let r = match cmd {
        Cmd::Rows { table, limit, after } => nadb_sql::policy::readable(cat, rd, &s, &table, |t, cols, rd| rows_json(t, cols, rd, at, limit, after)),
        Cmd::Count(table) => nadb_sql::policy::readable(cat, rd, &s, &table, |t, _, rd| {
            let (from, end) = count_range(t);
            format!("{{\"ok\":true,\"table\":\"{}\",\"rows\":{},\"at\":{},\"ms\":{}}}", esc(&table), rd.count(&from, &end), at, t0.elapsed().as_millis())
        }),
        _ => return "{\"ok\":false,\"error\":\"denied\"}".into(),
    };
    r.unwrap_or_else(|d| format!("{{\"ok\":false,\"error\":\"{}\",\"detail\":\"{}\"}}", if d.code == 1146 { "no_table" } else { "denied" }, esc(&d.text)))
}

/// `cols`: those shown, by their places.
fn rows_json(t: &nadb_sql::catalog::TableDef, cols: &[usize], rd: &dyn Reader, at: u64, limit: usize, after: Option<Vec<u8>>) -> String {
    let start = match after {
        Some(mut k) => {
            k.push(0);
            k
        }
        None => nadb_sql::catalog::prefix(t.id, 0),
    };
    let end = nadb_sql::catalog::prefix(t.id, 1);
    if start < nadb_sql::catalog::prefix(t.id, 0) || start >= end {
        return "{\"ok\":false,\"error\":\"after key is not in this table\"}".into();
    }
    let page = rd.scan(&start, &end, limit);
    let pk: Vec<usize> = t.pk.iter().map(|p| p.col).collect();
    // (Not the hidden row id of a table without a primary key.)
    let names: Vec<String> = cols
        .iter()
        .map(|&i| (i, &t.columns[i]))
        .map(|(i, c)| format!("{{\"name\":\"{}\",\"type\":\"{}\",\"nullable\":{},\"pk\":{}}}", esc(&c.name), esc(&c.kind.describe()), c.nullable, pk.contains(&i)))
        .collect();
    let mut rows = Vec::with_capacity(page.len());
    for (_, v) in &page {
        match nadb_sql::value::row_decode(v, t.columns.len()) {
            Ok(vals) => rows.push(format!("[{}]", cols.iter().map(|&i| value_json(&vals[i], &t.columns[i].kind)).collect::<Vec<_>>().join(","))),
            Err(e) => return format!("{{\"ok\":false,\"error\":\"{}\"}}", esc(&e)),
        }
    }
    // (A key says the primary key's values.)
    let told = pk.iter().all(|i| *i >= t.shown().len() || cols.contains(i));
    let next = if page.len() == limit && told { page.last().map(|(k, _)| format!("\"{}\"", hex(k))) } else { None };
    format!(
        "{{\"ok\":true,\"table\":\"{}\",\"at\":{},\"columns\":[{}],\"rows\":[{}],\"next\":{}{}}}",
        esc(&t.name), at, names.join(","), rows.join(","), next.unwrap_or("null".into()), if page.len() == limit && !told { ",\"more\":true" } else { "" }
    )
}

#[cfg(test)]
mod wait_tests {
    use super::*;

    #[test]
    fn read_polls_are_not_a_deadline() {
        let (reply, rx) = crate::answer::channel();
        let stop = nadb_store::cpu::Stop::default();
        let mut polls = 0;
        let answer = Wait::Read(9).receive(&rx, &stop, Duration::ZERO, || {
            polls += 1;
            if polls == 130 { reply.send("done".into()).unwrap(); }
            Some(9)
        }).unwrap();
        assert_eq!(answer.as_str(), "done");
        assert!(!stop.load(Ordering::Relaxed));
        let lost = Wait::Read(9).receive(&rx, &stop, Duration::ZERO, || Some(10)).unwrap();
        assert!(lost.as_str().contains("no longer the Peacekeeper"));
        assert!(stop.load(Ordering::Relaxed));
    }

    #[test]
    fn a_deadline_and_a_closed_channel_still_end_the_wait() {
        let (reply, rx) = crate::answer::channel();
        let stop = nadb_store::cpu::Stop::default();
        let a = Wait::Limited(Duration::ZERO).receive(&rx, &stop, SIGN, || unreachable!()).unwrap();
        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(a.as_str(), NO_ANSWER);
        assert!(!a.as_str().contains("majority"));
        drop(reply);
        stop.store(false, Ordering::Relaxed);
        let a = Wait::Read(9).receive(&rx, &stop, SIGN, || unreachable!()).unwrap();
        assert_eq!(a.as_str(), NO_ANSWER);
        assert!(stop.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod display_tests {
    use super::value_json;
    use nadb_sql::value::{Kind, Value};

    #[test]
    fn single_floats_show_as_mysql_shows_them() {
        let single = Kind::Float { single: true, unsigned: false };
        let double = Kind::Float { single: false, unsigned: false };
        let stored = Value::Float(407.7f32 as f64);
        assert_eq!(value_json(&stored, &single), "407.7");
        assert_eq!(value_json(&Value::Float(54.2f32 as f64), &single), "54.2");
        assert_eq!(value_json(&Value::Float(0.1), &double), "0.1");
        assert_eq!(value_json(&Value::Float(406.0f32 as f64), &single), "406");
    }
}

#[cfg(test)]
mod count_tests {
    use super::*;

    /// On the loop it read for 32 s, and no other write may wait for it.
    #[test]
    fn a_dropped_tables_rows_are_cleared_beside_the_writes() {
        let (cat, opts) = (Catalog::default(), SqlOpts { conn: u64::MAX, ..Default::default() });
        assert!(on_a_thread(&Stmt::Sweep, &cat, &opts, &opts.session("main"), &Default::default()));
        assert!(searches_beside(&Stmt::Sweep, &opts, Some(&cat), "main"));
        assert_eq!(kind_and_table(&Stmt::Sweep), "clearing a dropped table's rows");
        // On its thread it reads through these, and each hands its time limit
        // on: one that did not let it read for 9 s in one go.
        struct Asked(std::cell::Cell<bool>);
        impl Reader for Asked {
            fn get(&self, _: &[u8]) -> Option<Vec<u8>> { None }
            fn scan(&self, start: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![([start, &9u32.to_be_bytes()].concat(), vec![])] }
            fn visit_until(&self, start: &[u8], _: &[u8], _: Instant, _: &mut dyn FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
                self.0.set(true);
                Some([start, &[7]].concat())
            }
        }
        let store = Asked(Default::default());
        let (none, reserved) = (Batch::default(), Default::default());
        let vr = crate::overlay::Watched { base: &store, seen: Default::default() };
        let (batch, done) = nadb_sql::ddl::sweep(&TxReader { base: &vr, batch: &none, reserved: &reserved, log: None });
        assert!(store.0.get() && done.affected == 1 && batch.changes.len() == 1, "it was not asked to stop");
    }

    #[test]
    fn whose_a_trigger_is_and_who_writes() {
        let st = |sql: &str| nadb_sql::parse_script(sql).unwrap().remove(0).stmt;
        for sql in ["CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW DELETE FROM u", "CREATE VIEW v AS SELECT 1"] {
            let mut o = SqlOpts { acts: Some(Box::new((("ann".into(), "10.%".into()), String::new()))), ..Default::default() };
            o.maker(&st(sql));
            let s = o.session("d");
            assert_eq!((s.user.as_str(), s.host.as_str()), ("ann", "10.%"), "{}", sql);
        }
        // A write from a MySQL port that says nothing of its connection is
        // told apart; one from elsewhere has nothing more to say.
        let mut o = SqlOpts { port: true, ..Default::default() };
        assert!(o.session("d").untold && !SqlOpts::default().session("d").untold);
        o.who.get_or_insert_default().connection_id = 7;
        assert!(!o.session("d").untold);
    }

    /// What a connection found out about its statement counts on the loop
    /// only while all that it was found with is the same.
    #[test]
    fn what_a_connection_found_out_counts_only_if_nothing_changed() {
        let parse = |sql: &str| nadb_sql::parse_script(sql).unwrap().remove(0).stmt;
        let with = |sql: &str| {
            let Stmt::CreateTable(ct) = parse(sql) else { unreachable!() };
            let mut cat = Catalog::default();
            let t = nadb_sql::catalog::TableDef::new(&ct, 1, "d.t").unwrap();
            Arc::make_mut(&mut cat.tables).insert("d.t".into(), Arc::new(t));
            cat
        };
        let keyed = with("CREATE TABLE t(id INT PRIMARY KEY, u INT, v INT, UNIQUE KEY (u))");
        let bare = with("CREATE TABLE t(id INT PRIMARY KEY, u INT, v INT)");
        let shared = SharedCatalog::default();
        let who = |f: &dyn Fn(&mut Session)| {
            let mut s = Session::default();
            f(&mut s);
            SqlOpts { who: Some(Box::new(s)), ..Default::default() }
        };
        let plain = || who(&|_| {});
        let st = parse("UPDATE t SET v = 1 WHERE u = 5");
        // No catalog is here yet.
        assert!(FewKeys::ask(&st, &shared, &plain(), "d").is_none());
        publish_catalog(&shared, &keyed);

        // It says what the loop would, of each statement by its own values.
        let many = (0..65).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        for (sql, few) in [
            ("UPDATE t SET v = 1 WHERE u = 5".to_string(), true),
            ("UPDATE t SET v = 1 WHERE id IN (1, 2)".into(), true),
            (format!("UPDATE t SET v = 1 WHERE id IN ({many})"), false),
            ("UPDATE t SET v = 1 WHERE v = 5".into(), false),
            ("UPDATE t SET v = (SELECT 1) WHERE id = 5".into(), false),
            ("DELETE FROM t WHERE id = 5".into(), true),
            ("DELETE FROM t".into(), false),
            ("SELECT * FROM t WHERE id = 5 FOR UPDATE".into(), true),
            ("SELECT * FROM t WHERE v = 5 FOR UPDATE".into(), false),
        ] {
            let (st, mut opts) = (parse(&sql), plain());
            opts.few = FewKeys::ask(&st, &shared, &opts, "d");
            let session = opts.session("d");
            assert_eq!(FewKeys::known(&opts, &shared, &session).get(), Some(&few), "{sql}");
            assert_eq!(nadb_sql::query::is_point_write(&st, &keyed, &session), few, "{sql}");
        }
        // Not asked: what the loop never asks it of, and what it alone can say.
        for sql in ["SELECT * FROM t WHERE id = 5", "INSERT INTO t VALUES (1, 1, 1)", "COMMIT"] {
            assert!(FewKeys::ask(&parse(sql), &shared, &plain(), "d").is_none(), "{sql}");
        }
        assert!(FewKeys::ask(&st, &shared, &who(&|s| s.temp = Some(1)), "d").is_none());
        assert!(FewKeys::ask(&st, &shared, &SqlOpts { needs_functions: true, ..plain() }, "d").is_none());

        // The session it runs with is another than the one it was asked for.
        let few = || FewKeys::ask(&st, &shared, &plain(), "d");
        let known = |opts: &SqlOpts, db: &str| FewKeys::known(opts, &shared, &opts.session(db)).get().copied();
        assert_eq!(known(&SqlOpts { few: few(), ..plain() }, "d"), Some(true));
        let claims = || {
            let mapping = nadb_sql::policy::Mapping { name: "m".into(), issuer: String::new(), audience: String::new(), algorithm: "HS256".into(), key: String::new(), values: Vec::new(), role: None, role_claim: None, leeway: 0 };
            Arc::new(nadb_sql::policy::Claims { values: Default::default(), until: 7, mapping: Arc::new(mapping) })
        };
        let rights = |s: &mut Session| s.access = Some(Default::default());
        let changes: [(&str, &dyn Fn(&mut Session)); 6] = [
            ("rights", &rights),
            ("roles", &|s| s.roles = Some("r".into())),
            ("a token", &|s| s.claims = Some(claims())),
            ("sql_mode", &|s| s.modes ^= 1),
            ("the time zone", &|s| (s.time_zone, s.offset) = ("+02:00".into(), 120)),
            ("temporary tables", &|s| s.temp = Some(1)),
        ];
        for (what, change) in changes {
            assert_eq!(known(&SqlOpts { few: few(), ..who(change) }, "d"), None, "{what}");
        }
        assert_eq!(known(&SqlOpts { few: few(), ..plain() }, "e"), None, "USE");
        assert_eq!(known(&SqlOpts { few: few(), nofk: true, ..plain() }, "d"), None, "foreign_key_checks");
        // (The same rights, asked for anew: not looked into, the loop asks.)
        let mut opts = who(&rights);
        opts.few = FewKeys::ask(&st, &shared, &opts, "d");
        assert_eq!(known(&opts, "d"), Some(true));
        rights(opts.who.as_mut().unwrap());
        assert_eq!(known(&opts, "d"), None);

        // DDL while it was on its way, or waited for a row: u has no key now.
        let opts = SqlOpts { few: few(), ..plain() };
        forget_catalog(&shared);
        assert_eq!(known(&opts, "d"), None, "no catalog");
        publish_catalog(&shared, &bare);
        assert_eq!(known(&opts, "d"), None, "another catalog");
        assert!(!nadb_sql::query::is_point_write(&st, &bare, &opts.session("d")));
    }

    #[test]
    fn one_text_can_outgrow_a_turn() {
        struct Empty;
        impl Reader for Empty {
            fn get(&self, _: &[u8]) -> Option<Vec<u8>> { None }
            fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { Vec::new() }
        }
        let parse = |sql: &str| nadb_sql::parse_script(sql).unwrap().remove(0).stmt;
        let Stmt::CreateTable(ct) = parse("CREATE TABLE m(id INT PRIMARY KEY, b TEXT, FULLTEXT f(b))") else { unreachable!() };
        let mut cat = Catalog::default();
        let t = nadb_sql::catalog::TableDef::new(&ct, 1, "app.m").unwrap();
        Arc::make_mut(&mut cat.tables).insert("app.m".into(), Arc::new(t));
        let opts = SqlOpts::default();
        let session = opts.session("app");
        let text = (0..5000).map(|n| format!("w{n:04} ")).collect::<String>();
        let sql = format!("INSERT INTO m VALUES(1,'{text}')");
        let st = parse(&sql);
        let run = |here| on_the_loop(here, 0, None, || exec::execute(&st, &sql, &cat, &Empty, &mut Ctx::new(1, 1), &session));
        let mut batch = run(false).unwrap().0;
        assert_eq!(batch.changes.len(), 5001);
        assert_eq!(encode_large(&mut batch, &cat).unwrap(), batch.encode());
        let mut wide = Batch::default();
        wide.put(vec![1], vec![2; 512 * 1024]);
        assert_eq!(encode_large(&mut wide, &cat).unwrap(), wide.encode());
        // Not a change of accounts: the loop still adds to it (`factor::protect`).
        let mut users = Batch::default();
        users.put(nadb_sql::acl::mark_key(), vec![1]);
        users.put(vec![1], vec![2; 512 * 1024]);
        assert!(encode_large(&mut users, &cat).is_none());
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(true))).is_err());
        // A retry must leave the loop even for a primary key lookup.
        let retry = SqlOpts { long: true, ..opts };
        for stmt in [st, parse("REPLACE INTO m VALUES(1,'old')"), parse("INSERT INTO m VALUES(1,'old') ON DUPLICATE KEY UPDATE b='new'"), parse("UPDATE m SET b='new' WHERE id=1")] {
            assert!(searches_beside(&stmt, &retry, Some(&cat), "app"));
        }
    }

    /// COMMIT finds what it found when it read everything again: what was
    /// read of the store and of waiting writes, by key and by range, with
    /// writes, flushes and applied entries since.
    #[test]
    fn a_commit_that_reads_less_again_finds_the_same() {
        use crate::overlay::{Overlay, OverlayReader};
        let dir = std::env::temp_dir().join(format!("nadb-reads-less-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = Store::open(&dir, Default::default()).unwrap();
        let mut overlay = Overlay::default();
        let mut x = 3u64;
        let mut roll = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let key = |n: u64| vec![0, 0, 0, 9, 0, 0, n as u8];
        let (mut last, mut changed, mut spared) = (0, 0, 0);
        let mut write = |store: &mut Store, overlay: &mut Overlay, roll: &mut dyn FnMut(u64) -> u64| {
            last += 1;
            let mut b = Batch::default();
            for _ in 0..roll(3) + 1 {
                // (Two values: one may come back to what it was.)
                let v = (roll(4) > 0).then(|| vec![roll(2) as u8]);
                b.changes.insert(key(roll(60)), v);
            }
            overlay.push(last, 1, 1, b);
            while overlay.len() as u64 > roll(4) {
                let at = store.applied() + 1;
                store.write_batch(at, overlay.take(at, 1).unwrap().changes);
                store.set_applied(at);
                overlay.applied(at);
            }
        };
        for round in 0..6_000 {
            write(&mut store, &mut overlay, &mut roll);
            let mut all = TxLog::default();
            for _ in 0..roll(3) + 1 {
                let base = StoreReader { store: &store, at: store.applied() };
                let now = OverlayReader { base: &base, overlay: &overlay };
                let log = std::cell::RefCell::new(TxLog { since: overlay.last().unwrap_or(base.at), ..TxLog::default() });
                let (none, own) = (HashMap::new(), Batch::default());
                let rd = TxReader { base: &now, batch: &own, reserved: &none, log: Some(&log) };
                for _ in 0..roll(3) {
                    rd.get(&key(roll(60)));
                    let lo = roll(60);
                    rd.scan(&key(lo), &key(lo + roll(6)), 1 + roll(4) as usize);
                    rd.scan_page(&key(lo), &key(lo + roll(6)), 1 + roll(4) as usize, roll(2) == 0);
                }
                all.absorb(log.into_inner());
                (0..roll(3)).for_each(|_| write(&mut store, &mut overlay, &mut roll));
            }
            if round % 500 == 0 {
                store.run_jobs_now().unwrap();
            }
            let base = StoreReader { store: &store, at: store.applied() };
            let now = OverlayReader { base: &base, overlay: &overlay };
            let short = all.changed(&now).is_some();
            spared += all.gets.keys().filter(|k| now.unwritten(k, None, all.since)).count();
            all.since = 0;
            assert_eq!(all.changed(&now).is_some(), short, "round {round}");
            changed += usize::from(short);
        }
        assert!(changed > 500 && spared > 1_000, "{changed} {spared}");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// However a statement reads on the loop, it is given up at so many rows
    /// (a trigger's body that scanned by pages held the loop for 40 s).
    #[test]
    fn every_way_to_read_is_counted_on_the_loop() {
        let dir = std::env::temp_dir().join(format!("nadb-counted-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        let mut store = Store::open(&dir, crate::order::options()).unwrap();
        (0..2000u32).for_each(|i| store.write(i.to_be_bytes().to_vec(), 1, Some(vec![1])));
        store.set_applied(1);
        let rd = StoreReader { store: &store, at: 1 };
        let (from, to) = (vec![0], vec![255]);
        let ways: [(&str, &dyn Fn()); 4] = [
            ("scan", &|| drop(rd.scan(&from, &to, 1000))),
            ("scan_page", &|| drop(rd.scan_page(&from, &to, 1000, false))),
            ("backwards", &|| drop(rd.scan_page(&from, &to, 1000, true))),
            ("visit", &|| rd.visit(&from, &to, &mut |_, _| true)),
        ];
        for (name, way) in ways {
            let given_up = |most| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nadb_store::cpu::within(most, usize::MAX, way))).is_err();
            assert!(given_up(TRIAL_ROWS) && !given_up(100_000), "{}", name);
        }
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A statement that would wait for the disk on the loop runs on a thread,
    /// whatever it is, and so does the look of a COMMIT; those that wait for
    /// a thread keep their order, and each connection its own.
    #[test]
    fn what_waits_for_the_disk_leaves_the_loop() {
        struct Nothing;
        impl Reader for Nothing {
            fn get(&self, _: &[u8]) -> Option<Vec<u8>> { None }
            fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![] }
        }
        let cat = Catalog::load(&Nothing).unwrap();
        let parsed = |sql: &str| nadb_sql::parse_script(sql).unwrap().remove(0).stmt;
        let (here, disk) = (SqlOpts::default(), SqlOpts { on_disk: true, ..Default::default() });
        for sql in ["INSERT INTO t VALUES (1), (2)", "UPDATE t SET a = 1 WHERE id = 1", "DELETE FROM t WHERE id = 1"] {
            let st = parsed(sql);
            assert!(on_a_thread(&st, &cat, &disk, &disk.session("d"), &Default::default()), "{sql}");
            assert!(searches_beside(&st, &disk, Some(&cat), "d"), "{sql}");
        }
        let st = parsed("INSERT INTO t VALUES (1), (2)");
        assert!(!on_a_thread(&st, &cat, &here, &here.session("d"), &Default::default()));
        assert_eq!(kind_and_table(&st), "INSERT into t");
        assert!(without_disk(|| 1) == Some(1) && without_disk(|| std::panic::resume_unwind(Box::new(nadb_store::cpu::WOULD_WAIT))).is_none_or(|()| false));

        let q = |l: &[(u64, bool)]| l.iter().map(|&(conn, on_disk)| SqlOpts { conn, on_disk, ..Default::default() }).collect::<Vec<_>>();
        let at = |l: &[(u64, bool)], conn| turn_for_disk(q(l).iter(), conn);
        assert_eq!(at(&[], 9), 0);
        assert_eq!(at(&[(1, false), (2, false)], 9), 0);
        assert_eq!(at(&[(1, true), (2, false), (3, true), (4, false)], 9), 3);
        assert_eq!(at(&[(1, true), (9, false), (3, true)], 9), 1);
    }

    #[test]
    fn a_look_that_fails_gives_the_careful_answer() {
        assert!(looked(true, || panic!("a plan of the loop's thread")));
        assert!(!looked(false, || panic!("a plan of the loop's thread")));
        assert!(looked(false, || true) && !looked(true, || false));
    }

    /// In a process of its own, as the node ends with it.
    #[test]
    fn a_node_stops_when_a_thread_it_needs_is_gone() {
        const CHILD: &str = "NADB_TEST_NEEDED_CHILD";
        if let Ok(how) = std::env::var(CHILD) {
            let (tx, rx) = mpsc::channel::<u32>();
            needed("store-flush".into(), SMALL_STACK, move || while let Ok(n) = rx.recv() {
                assert!(n != 7, "made on purpose");
            });
            tx.send(1).unwrap();
            if how == "error" {
                tx.send(7).unwrap();
                thread::sleep(Duration::from_secs(20));
            }
            drop(tx); // (one that is done ends nothing)
            thread::sleep(Duration::from_millis(200));
            std::process::exit(42);
        }
        for (how, code) in [("error", 1), ("done", 42)] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture", "server::count_tests::a_node_stops_when_a_thread_it_needs_is_gone"])
                .env(CHILD, how).output().unwrap();
            let said = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(code), "{how}: {said}");
            assert_eq!(said.contains("the thread store-flush ended by an error"), how == "error", "{said}");
            assert_eq!(said.contains("made on purpose"), how == "error", "{said}");
        }
        // Also when it cannot say so: whoever read its stderr is gone.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", "server::count_tests::a_node_stops_when_a_thread_it_needs_is_gone"])
            .env(CHILD, "error").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        drop(child.stderr.take());
        assert_eq!(child.wait().unwrap().code(), Some(1), "without a stderr that can be written");
    }

    #[test]
    fn a_panicking_worker_gives_its_slot_back() {
        let used = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot = Slot::take(&used);
        assert_eq!(used.load(std::sync::atomic::Ordering::SeqCst), 1);
        let ans = slot.answer(|| panic!("block checksum mismatch"));
        assert!(ans.contains("\"ok\":false") && ans.contains("block checksum mismatch"), "{}", ans);
        assert_eq!(used.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// Keys looked up together give what a get of each gives, and record
    /// the same: a point for each, hit or miss, no range; or nothing at all
    /// when the range holds too many rows.
    #[test]
    fn keys_looked_up_together_read_and_record_as_gets() {
        struct Map(BTreeMap<Vec<u8>, Vec<u8>>);
        impl Reader for Map {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k).cloned() }
            fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                if s >= e { return vec![]; }
                self.0.range(s.to_vec()..e.to_vec()).take(n).map(|(k, v)| (k.clone(), v.clone())).collect()
            }
        }
        let reserved = HashMap::new();
        let mut x = 11u64;
        let mut r = |n: u64| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (x >> 33) % n };
        let (mut answered, mut refused) = (0, 0);
        for round in 0..400 {
            let base = Map((0..r(30)).map(|_| (vec![b'k', r(60) as u8], vec![r(9) as u8])).collect());
            let mut batch = Batch::default();
            for _ in 0..r(8) {
                batch.changes.insert(vec![b'k', r(60) as u8], (r(2) == 0).then(|| vec![99]));
            }
            let keys: Vec<Vec<u8>> = (0..1 + r(10)).map(|_| vec![b'k', r(60) as u8]).collect();
            let keys: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
            let (one, many) = (std::cell::RefCell::new(TxLog::default()), std::cell::RefCell::new(TxLog::default()));
            let rd = |log| TxReader { base: &base, batch: &batch, reserved: &reserved, log: Some(log) };
            let want: Vec<_> = keys.iter().map(|k| rd(&one).get(k)).collect();
            match rd(&many).get_many(&keys, keys.len()) {
                Some(got) => {
                    answered += 1;
                    assert_eq!(got, want, "round {}", round);
                    let (one, many) = (one.borrow(), many.borrow());
                    assert_eq!(many.gets, one.gets, "round {}", round);
                    assert!(many.scans.is_empty() && many.read == one.read && many.bytes == one.bytes && !many.stale);
                }
                None => {
                    refused += 1;
                    let lo = *keys.iter().min().unwrap();
                    let hi = [*keys.iter().max().unwrap(), &[0][..]].concat();
                    assert!(base.scan(lo, &hi, usize::MAX).len() > keys.len(), "round {}: refused with few rows between", round);
                    assert!(many.borrow().gets.is_empty() && many.borrow().scans.is_empty());
                }
            }
        }
        assert!(answered > 50 && refused > 50, "{} answered, {} refused", answered, refused);
    }

    #[test]
    fn pages_through_an_overlay_stop_at_the_byte_limit_in_both_directions() {
        struct Empty;
        impl Reader for Empty {
            fn get(&self, _: &[u8]) -> Option<Vec<u8>> { None }
            fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![] }
        }
        let mut batch = Batch::default();
        for i in 1..=8 { batch.changes.insert(vec![i], Some(vec![i; 600_000])); }
        let rd = TxReader { base: &Empty, batch: &batch, reserved: &HashMap::new(), log: None };
        for back in [false, true] {
            let (page, more) = rd.scan_page(&[0], &[10], 8, back);
            assert_eq!(page.len(), 2);
            assert!(more);
            assert_eq!(page[1].0, [if back { 7 } else { 2 }]);
        }
    }

    /// MAX and ORDER BY ... LIMIT 1 ask for a single row. Crossing an
    /// end deleted by this transaction must cost pages, not one seek per key.
    #[test]
    fn endpoint_after_own_deletes() {
        struct Map(BTreeMap<Vec<u8>, Vec<u8>>, std::cell::Cell<usize>);
        impl Reader for Map {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k).cloned() }
            fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                self.scan_page(s, e, n, false).0
            }
            fn scan_page(&self, s: &[u8], e: &[u8], n: usize, back: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
                self.1.set(self.1.get() + 1);
                let rows = self.0.range(s.to_vec()..e.to_vec()).map(|(k,v)| (k.clone(),v.clone()));
                let page: Vec<_> = if back { rows.rev().take(n).collect() } else { rows.take(n).collect() };
                let more = page.len() == n;
                (page, more)
            }
        }
        let key = |i: u32| i.to_be_bytes().to_vec();
        let reserved = HashMap::new();
        for back in [true, false] {
            let mut base = Map((0..10000).map(|i| (key(i), vec![1])).collect(), Default::default());
            let mut batch = Batch::default();
            let visible = if back { 999 } else { 9000 };
            for i in if back { 1000..10000 } else { 0..9000 } {
                batch.del(key(i));
            }
            let log = std::cell::RefCell::new(TxLog::default());
            let rd = TxReader { base: &base, batch: &batch, reserved: &reserved, log: Some(&log) };
            let (rows, more) = rd.scan_page(&key(0), &key(10000), 1, back);
            assert!(more);
            assert_eq!(rows, [(key(visible), vec![1])]);
            let (seeks, intervals) = (base.1.get(), log.borrow().scans.len());
            eprintln!("back={back}: {seeks} seeks, {intervals} intervals");
            assert!(seeks < 20 && intervals < 20);
            // A larger shared page may have read past the visible row.
            // COMMIT must ignore changes there, but catch a new row in the gap.
            base.0.insert(key(if back { 998 } else { 9001 }), vec![2]);
            assert!(log.borrow().changed(&base).is_none());
            base.0.insert([key(5000), vec![0]].concat(), vec![2]);
            assert!(log.borrow().changed(&base).is_some());
        }
    }

    /// A backward read under staged writes gives the end of what a forward
    /// read gives, and records no more than it looked at.
    #[test]
    fn backward_reads_see_staged_writes_and_record_only_their_window() {
        struct Map(BTreeMap<Vec<u8>, Vec<u8>>);
        impl Reader for Map {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> { self.0.get(k).cloned() }
            fn scan(&self, s: &[u8], e: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                if s >= e { return vec![]; }
                self.0.range(s.to_vec()..e.to_vec()).take(n).map(|(k, v)| (k.clone(), v.clone())).collect()
            }
        }
        let reserved = HashMap::new();
        let mut x = 5u64;
        let mut r = |n: u64| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (x >> 33) % n };
        for round in 0..400 {
            let mut base = Map((0..r(30)).map(|_| (vec![b'k', r(40) as u8], vec![r(9) as u8])).collect());
            let mut batch = Batch::default();
            for _ in 0..r(12) {
                batch.changes.insert(vec![b'k', r(40) as u8], (r(2) == 0).then(|| vec![99]));
            }
            let (lo, hi, limit) = (vec![b'k', r(20) as u8], vec![b'k', 20 + r(25) as u8], 1 + r(6) as usize);
            let log = std::cell::RefCell::new(TxLog::default());
            let plain = TxReader { base: &base, batch: &batch, reserved: &reserved, log: None };
            let mut want = plain.scan(&lo, &hi, usize::MAX);
            want.reverse();
            want.truncate(limit);
            let got = TxReader { log: Some(&log), ..plain }.scan_rev(&lo, &hi, limit);
            assert_eq!(got, want, "round {}", round);
            // Every change to what other transactions share: seen if it is in
            // the recorded window, ignored below it.
            let window = log.borrow().scans.keys().map(|(s, _, _)| s.clone()).min().unwrap();
            // No wider than what was returned.
            assert_eq!(window, if want.len() < limit { lo.clone() } else { want.last().unwrap().0.clone() });
            for i in 0..45u8 {
                let k = vec![b'k', i];
                let before = base.0.insert(k.clone(), vec![200]);
                let changed = log.borrow().scans.iter().any(|((s, e, n), (h, ..))| page_hash(&base.scan(s, e, *n)) != *h);
                assert_eq!(changed, k >= window && k < hi, "round {} key {}", round, i);
                match before {
                    Some(v) => base.0.insert(k, v),
                    None => base.0.remove(&k),
                };
            }
        }
    }

    /// Pages that end early for their size (P187) give the same rows, with a
    /// transaction's writes over them, and COMMIT still sees every change to
    /// what was read, and nothing else.
    #[test]
    fn pages_that_end_early_miss_nothing() {
        struct Short(BTreeMap<Vec<u8>, Vec<u8>>);
        impl Reader for Short {
            fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
                self.0.get(k).cloned()
            }
            fn scan(&self, a: &[u8], b: &[u8], n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
                if a >= b { return vec![] }
                self.0.range(a.to_vec()..b.to_vec()).take(n).map(|(k, v)| (k.clone(), v.clone())).collect()
            }
            fn scan_page(&self, a: &[u8], b: &[u8], n: usize, _: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
                let page = self.scan(a, b, n.min(3));
                let more = page.len() == n.min(3);
                (page, more)
            }
        }
        let mut seed = 7u64;
        let mut r = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for round in 0..2000 {
            let mut base = Short(Default::default());
            for _ in 0..r(30) {
                base.0.insert(vec![b'k', r(40) as u8], vec![r(9) as u8]);
            }
            let (mut batch, reserved) = (Batch::default(), HashMap::new());
            for _ in 0..r(12) {
                batch.changes.insert(vec![b'k', r(40) as u8], (r(2) == 0).then(|| vec![99]));
            }
            let (lo, hi) = (vec![b'k', r(20) as u8], vec![b'k', 20 + r(25) as u8]);
            let log = std::cell::RefCell::new(TxLog::default());
            let plain = TxReader { base: &base, batch: &batch, reserved: &reserved, log: None };
            let want = plain.scan(&lo, &hi, usize::MAX);
            let tx = TxReader { log: Some(&log), ..plain };
            let mut got = Vec::new();
            tx.visit(&lo, &hi, &mut |k, v| {
                got.push((k.to_vec(), v.to_vec()));
                true
            });
            assert_eq!(got, want, "round {}", round);
            assert_eq!(tx.count(&lo, &hi), want.len());
            for i in 0..46u8 {
                let k = vec![b'k', i];
                let before = base.0.insert(k.clone(), vec![200]);
                assert_eq!(log.borrow().changed(&base).is_some(), k >= lo && k < hi, "round {} key {}", round, i);
                match before {
                    Some(v) => base.0.insert(k, v),
                    None => base.0.remove(&k),
                };
            }
            // The same under statements waiting for confirmation.
            let mut overlay = crate::overlay::Overlay::default();
            overlay.push(1, 1, 1, batch);
            let over = crate::overlay::OverlayReader { base: &base, overlay: &overlay };
            let mut got = Vec::new();
            over.visit(&lo, &hi, &mut |k, v| {
                got.push((k.to_vec(), v.to_vec()));
                true
            });
            assert_eq!(got, want, "overlay, round {}", round);
        }
    }

    #[test]
    fn a_read_that_waited_for_the_disk_is_not_late() {
        // It came at 1, the node was shut until 9000: 3000 from there on.
        assert!(!proof_late(1, 9_000, 9_001, 3_000));
        assert!(!proof_late(1, 9_000, 12_000, 3_000));
        assert!(proof_late(1, 9_000, 12_001, 3_000));
        // Never shut, or before it came: from when it came.
        assert!(proof_late(1, 0, 3_002, 3_000) && !proof_late(5_000, 9, 8_000, 3_000));
    }

    #[test]
    fn only_plain_snapshots_can_skip_the_primary_row() {
        struct Snapshot;
        impl Reader for Snapshot {
            fn index_only(&self, table: u32) -> bool { table == 3 }
            fn get(&self, _: &[u8]) -> Option<Vec<u8>> { unreachable!() }
            fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { unreachable!() }
        }
        let reserved = HashMap::new();
        let batch = Batch::default();
        let plain = TxReader { base: &Snapshot, batch: &batch, reserved: &reserved, log: None };
        assert!(plain.index_only(3));
        assert!(!plain.index_only(4));
        let log = std::cell::RefCell::new(TxLog::default());
        assert!(!TxReader { log: Some(&log), ..plain }.index_only(3));
        let mut staged = Batch::default();
        staged.put(b"k".to_vec(), vec![]);
        let own = TxReader { batch: &staged, ..plain };
        assert!(!own.index_only(3));
        assert!(!TxReader { base: &own, ..plain }.index_only(3));
    }

    #[test]
    fn only_plain_counts_bypass_scan() {
        struct Empty(std::cell::Cell<usize>);
        impl Reader for Empty {
            fn get(&self, _: &[u8]) -> Option<Vec<u8>> { unreachable!() }
            fn scan(&self, _: &[u8], _: &[u8], _: usize) -> Vec<(Vec<u8>, Vec<u8>)> { vec![] }
            fn count(&self, _: &[u8], _: &[u8]) -> usize {
                self.0.set(self.0.get() + 1);
                0
            }
            fn visit(&self, _: &[u8], _: &[u8], _: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
                self.0.set(self.0.get() + 100);
            }
        }
        let base = Empty(std::cell::Cell::new(0));
        let reserved = HashMap::new();
        let mut batch = Batch::default();
        let log = std::cell::RefCell::new(TxLog::default());
        let empty = Batch::default();
        let plain = TxReader { base: &base, batch: &empty, reserved: &reserved, log: None };
        assert_eq!(plain.count(b"a", b"z"), 0);
        assert_eq!(base.0.get(), 1);
        let logged = TxReader { log: Some(&log), ..plain };
        assert_eq!(logged.count(b"a", b"z"), 0);
        assert_eq!(log.borrow().scans.len(), 1);
        batch.put(b"k".to_vec(), vec![]);
        let staged = TxReader { base: &base, batch: &batch, reserved: &reserved, log: None };
        assert_eq!(staged.count(b"a", b"z"), 1);
        // (`count` once, the rows lent twice.)
        assert_eq!(base.0.get(), 201);
        let mut seen = 0;
        staged.visit(b"a", b"z", &mut |_, _| { seen += 1; true });
        TxReader { log: Some(&log), ..plain }.visit(b"a", b"y", &mut |_, _| true);
        assert_eq!((seen, base.0.get(), log.borrow().scans.len()), (1, 401, 2));
        TxReader { log: None, ..plain }.visit(b"a", b"z", &mut |_, _| true);
        assert_eq!(base.0.get(), 501);
    }

    #[test]
    fn each_wait_has_its_own_length() {
        let of = |rare, since: Option<(u64, bool)>| {
            let since = since.map(|(ago, table)| (Instant::now().checked_sub(Duration::from_secs(ago)).unwrap(), table));
            SqlOpts { who: Some(Box::new(Session { rare, ..Session::default() })), waits_since: since, ..SqlOpts::default() }
        };
        let set = nadb_sql::rare::Rare { row_wait: Some(2), table_wait: Some(4), ..Default::default() };
        let gone = |ago, table| (of(set, Some((ago, table))).waited(), of(Default::default(), Some((ago, table))).waited());
        assert_eq!((gone(1, false), gone(3, false), gone(3, true), gone(5, true)), ((false, false), (true, false), (false, false), (true, false)));
        assert!(!of(set, None).waited() && of(Default::default(), Some((51, false))).waited());
        // It goes on when the row was taken again, and begins anew for a table.
        let o = of(set, Some((3, false)));
        assert_eq!(o.waits_from(false), o.waits_since.unwrap());
        assert!(o.waits_from(true).1 && o.waits_from(true).0.elapsed() < Duration::from_secs(2));
    }
}


fn relieve_streams(free: u64, least: u64, txs: &mut HashMap<u64, Tx>, tx_dropped: &mut HashMap<u64, String>) {
    if let Some(id) = crate::stream::relieve(free, least) {
        // A READ COMMITTED read has a view of its own. Cancelling it
        // releases its files without undoing unrelated earlier writes.
        if txs.get(&id).and_then(|t| t.snap.as_ref()).is_some_and(|(v, _)| v.pins().retains()) {
            txs.remove(&id);
            if tx_dropped.len() > 10_000 { tx_dropped.clear(); }
            tx_dropped.insert(id, format!(r#"{{"ok":false,"error":"transaction_lost","detail":"{} and the transaction was rolled back"}}"#, crate::stream::DISK));
        }
    }
}

#[cfg(test)]
#[test]
fn disk_relief_stops_only_affected_streams_in_order() {
    use nadb_store::{Options, Store};
    let dir = std::env::temp_dir().join(format!("nadb-pressure-{}-{}", std::process::id(), boot_us()));
    let mut st = Store::open(&dir, Options { mem_limit: 1, history: 0, ..Default::default() }).unwrap();
    let write = |st: &mut Store, v| {
        st.write(b"k".to_vec(), v, Some(vec![v as u8; 512]));
        st.set_applied(v);
        st.run_jobs_now().unwrap();
    };
    write(&mut st, 1);
    let view = st.view(1).unwrap();
    let admit = |id, v: &nadb_store::View| crate::stream::Control::admit(Default::default(),
        1, 10, Some(id), None, v.pins(), Default::default(), 8).unwrap();
    let mut txs = HashMap::new();
    let mut dropped = HashMap::new();
    for id in 1..=3 {
        let mut t = Tx::new(0, None, id, Isolation::RepeatableRead);
        if id != 2 { t.snap = Some((view.clone(), Default::default())); }
        txs.insert(id, t);
    }
    let a = admit(1, &view);
    let b = admit(2, &view);
    let c = admit(3, &view);
    for v in 2..=18 { write(&mut st, v); }
    drop(view);
    assert!(st.retained().0 > 0);
    relieve_streams(111, 100, &mut txs, &mut dropped);
    assert!(a.check().is_ok());
    relieve_streams(110, 100, &mut txs, &mut dropped);
    assert_eq!(a.check(), Err(crate::stream::DISK));
    assert!(b.check().is_ok() && c.check().is_ok());
    assert!(!txs.contains_key(&1));
    assert!(tx_lost(&mut dropped, 1).contains("rolled back"));
    relieve_streams(109, 100, &mut txs, &mut dropped);
    assert_eq!(b.check(), Err(crate::stream::DISK));
    assert!(txs.contains_key(&2), "no transaction snapshot to roll back");
    relieve_streams(108, 100, &mut txs, &mut dropped);
    assert_eq!(c.check(), Err(crate::stream::DISK));
    assert!(tx_lost(&mut dropped, 3).contains("rolled back"));
    for _ in 0..100 {
        if st.retained() == (0, 0) { break; }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(st.retained(), (0, 0));
    drop(st);
    std::fs::remove_dir_all(dir).unwrap();
}
