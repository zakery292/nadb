//! nadb-store: the versioned, log-structured storage engine (doc 07).
//!
//! Every change is stored under (key, version) where version = the log index
//! that committed it. A read at version v sees the newest version ≤ v of
//! each key. The engine is single-threaded; flushes and compactions are
//! handed out as `Job`s for a background thread to run, and their results
//! come back through `finish`, so the caller's loop never waits on a big write.
//!
//! Tables are leveled (doc 07 §3b): level 0 holds flushed memtables, newest
//! first, with overlapping key ranges; each deeper level holds tables with
//! disjoint key ranges, sorted by key, about ten times the bytes of the one
//! above. A compaction merges one table (all of level 0) with the tables it
//! overlaps one level down, so it rewrites a few tables, never the store.
//!
//! Invariant: for any one key, every version in the memtable is newer than
//! those in the frozen memtable, which are newer than those in level 0
//! (newer level-0 tables newer than older ones), which are newer than those in
//! level 1, and so on down. Reads rely on it to stop at the first hit.

pub mod apart;
pub mod cache;
pub mod cpu;
pub mod disk;
mod gaps;
mod merge_memory;
pub use merge_memory::merging;
mod mem;
pub mod slim;
pub mod steps;
pub mod still;
mod table;
pub mod threads;
pub mod waits;

#[cfg(test)]
mod open_tests;

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering as AtOrd};
use std::sync::{Arc, Mutex};

pub use mem::Mem;
pub use table::{order, stop_with, Rec, Table, Version, BLOCKS_READ, BLOCK_BYTES_READ};
use still::Still;
use table::{fnv64, open_table, table_name, write_table, write_tables, LevelIter};

#[derive(Clone, Debug)]
pub struct Options {
    /// Freeze and flush the memtable past this many bytes.
    pub mem_limit: usize,
    /// Merge level 0 into level 1 when it holds more tables than this.
    pub max_tables: usize,
    /// Versions kept for reads in the past: the GC horizon trails the
    /// applied index by this many log entries.
    pub history: u64,
    /// Compaction output files close at about this many bytes.
    pub table_size: u64,
    /// Level 1 holds about this many bytes; each deeper level ten times more.
    pub level_base: u64,
    /// The number of the order the caller's keys are made in: the store
    /// keeps it, and opens no other's data.
    pub order: u32,
}

/// What stands for the order of data from before it had a number.
pub const NO_ORDER: u32 = 0;

/// The error of a file whose first or last word is `got`, where this nadb
/// writes `ours`: a word that differs in its last letter only is a format of
/// a later nadb (the earlier ones are told apart before), else it is damage.
pub(crate) fn unknown_format(what: &str, got: Option<u64>, ours: u64) -> io::Error {
    let (ours, n) = (ours.to_le_bytes(), got.map(u64::to_le_bytes));
    io::Error::new(io::ErrorKind::InvalidData, match n {
        Some(g) if g[..7] == ours[..7] && g[7] > ours[7] && g[7].is_ascii_alphanumeric() => {
            format!("{} is in format {}, newer than this nadb can read (it knows up to {}). Nothing was changed. Start it with the version of nadb that wrote it, or a later one", what, g[7] as char, ours[7] as char)
        }
        _ => format!("{} is corrupt", what),
    })
}

/// The marks of the formats that this store writes, of the MANIFEST and of a table.
pub fn formats() -> [String; 2] {
    [MANIFEST_MAGIC, table::MAGIC].map(|m| String::from_utf8_lossy(&m.to_le_bytes()).into_owned())
}

/// The order of the keys in the store at `dir`; None without a MANIFEST.
/// Reads only.
pub fn order_of(dir: impl Into<Still>) -> io::Result<Option<u32>> {
    let Some(b) = dir.into().read("MANIFEST")? else { return Ok(None) };
    let word = |i: usize| b.get(8 * i..8 * i + 8).map(|c| u64::from_le_bytes(c.try_into().unwrap()));
    match word(0) {
        Some(OLD_MANIFEST_MAGIC | UNNUMBERED_MANIFEST_MAGIC) => Ok(Some(NO_ORDER)),
        Some(MANIFEST_MAGIC) if b.len() >= 24 && word(b.len() / 8 - 1) == Some(fnv64(&b[..b.len() - 8])) => Ok(word(1).map(|o| o as u32)),
        got => Err(unknown_format("MANIFEST", got, MANIFEST_MAGIC)),
    }
}

/// Up to where the store at `dir` holds every write on its own; None
/// without a MANIFEST of this format. Reads only.
pub fn checkpoint_of(dir: impl Into<Still>) -> io::Result<Option<Version>> {
    let dir = dir.into();
    if !matches!(order_of(dir.clone())?, Some(o) if o != NO_ORDER) {
        return Ok(None);
    }
    let b = dir.read("MANIFEST")?.unwrap_or_default();
    Ok(b.get(16..24).map(|c| u64::from_le_bytes(c.try_into().unwrap())))
}

/// The table files that the MANIFEST at `dir` names and that are not there.
/// Reads only; a MANIFEST that cannot be read names none (`Store::open` says so).
pub fn missing_tables(dir: &Still) -> io::Result<Vec<String>> {
    let w: Vec<u64> = dir.read("MANIFEST")?.unwrap_or_default().chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let mut gone = Vec::new();
    if w.first() != Some(&MANIFEST_MAGIC) || order_of(dir.clone())?.is_none() {
        return Ok(gone);
    }
    let mut p = 6;
    for _ in 0..w.get(5).map_or(0, |n| *n.min(&(MAX_LEVELS as u64))) {
        let n = w.get(p).map_or(0, |n| *n as usize);
        for id in w.iter().skip(p + 1).take(n) {
            if !dir.has(&table_name(*id))? {
                gone.push(table_name(*id));
            }
        }
        p = p.saturating_add(1).saturating_add(n);
    }
    Ok(gone)
}

/// What a MANIFEST says, its tables open.
struct Manifest {
    checkpoint: Version,
    horizon: Version,
    next_file: u64,
    l0: Vec<Arc<Table>>,
    levels: Vec<Vec<Arc<Table>>>,
}

/// The tables `ids`, in this order; the error is that of the first that cannot
/// be opened. Of each the index and the filter are read: one file after the
/// other a node with hundreds of them waited seconds for a disk that has to
/// seek. Asked for together, the disk takes them in the order that suits it.
fn open_tables(dir: &Still, ids: &[u64]) -> io::Result<Vec<Arc<Table>>> {
    const TOGETHER: usize = 8;
    let (next, open) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    let work = || {
        while let Some(&id) = ids.get(next.fetch_add(1, AtOrd::Relaxed)) {
            let t = open_table(dir, id);
            let failed = t.is_err();
            open.lock().unwrap_or_else(|p| p.into_inner()).push((id, t));
            if failed {
                break;
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..TOGETHER.min(ids.len()) {
            // (No thread to be had: fewer do it, in the end this one alone.)
            if threads::helper(s, work).is_err() {
                break;
            }
        }
        work();
    });
    let mut open: HashMap<u64, io::Result<Table>> = open.into_inner().unwrap_or_else(|p| p.into_inner()).into_iter().collect();
    // (One that is not there: another failed before its turn, or its thread died.)
    ids.iter().map(|id| open.remove(id).unwrap_or_else(|| open_table(dir, *id)).map(Arc::new)).collect()
}

/// None: there is no MANIFEST. Reads only.
fn read_manifest(dir: &Still, order: u32) -> io::Result<Option<Manifest>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "MANIFEST is corrupt");
    let Some(b) = dir.read("MANIFEST")? else { return Ok(None) };
    let w: Vec<u64> = b.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect();
    if w.first() == Some(&OLD_MANIFEST_MAGIC) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "store is in format 1 (before leveled compaction): wipe this node's data and restore or catch up again"));
    }
    if w.first() == Some(&UNNUMBERED_MANIFEST_MAGIC) || w.first() == Some(&MANIFEST_MAGIC) && w.get(1).is_some_and(|o| *o != u64::from(order)) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("its keys are in another order (not number {})", order)));
    }
    if w.first() != Some(&MANIFEST_MAGIC) {
        return Err(unknown_format("MANIFEST", w.first().copied(), MANIFEST_MAGIC));
    }
    // magic, order, checkpoint, horizon, next_file, nlevels, then per level: n, ids; then the checksum.
    if b.len() % 8 != 0 || w.len() < 7 || fnv64(&b[..b.len() - 8]) != *w.last().unwrap() {
        return Err(bad());
    }
    let nlevels = w[5] as usize;
    if nlevels == 0 || nlevels > MAX_LEVELS {
        return Err(bad());
    }
    let mut m = Manifest { checkpoint: w[2], horizon: w[3], next_file: w[4], l0: Vec::new(), levels: Vec::new() };
    let mut p = 6;
    for lv in 0..nlevels {
        let n = *w.get(p).ok_or_else(bad)? as usize;
        let ids = w.get(p + 1..p + 1 + n).ok_or_else(bad)?;
        p += 1 + n;
        let tables = open_tables(dir, ids)?;
        if lv == 0 {
            m.l0 = tables;
        } else {
            if tables.windows(2).any(|t| t[0].last_key >= t[1].first_key) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("MANIFEST: level {} tables overlap", lv)));
            }
            m.levels.push(tables);
        }
    }
    if p != w.len() - 1 {
        return Err(bad());
    }
    Ok(Some(m))
}

/// A store that can be opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Whole {
    /// It holds every write up to here.
    pub checkpoint: Version,
    /// The number its next file gets. It only grows, also when writes are
    /// taken back: a store with a lower one than was seen here is an old one.
    pub number: u64,
}

/// Can the store at `dir` be opened? Changes nothing. `full`: every block is
/// read as well.
pub fn check(dir: &Still, order: u32, full: bool) -> io::Result<Whole> {
    let no = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
    let gone = missing_tables(dir)?;
    if !gone.is_empty() {
        return Err(no(format!("{} missing", gone.join(", "))));
    }
    let m = read_manifest(dir, order)?.ok_or_else(|| no("MANIFEST missing".into()))?;
    if full {
        for t in m.l0.iter().chain(m.levels.iter().flatten()) {
            t.check().map_err(|e| no(format!("{}: {e}", table_name(t.id))))?;
        }
    }
    Ok(Whole { checkpoint: m.checkpoint, number: m.next_file })
}

/// In a store's directory: tables its MANIFEST did not name at the last start.
pub const ASIDE: &str = "unnamed";

impl Default for Options {
    fn default() -> Self {
        Options { mem_limit: 8 << 20, max_tables: 4, history: 100_000, table_size: 32 << 20, level_base: 128 << 20, order: 1 }
    }
}

/// Deepest level (level 0 included): its tables are never pushed further.
const MAX_LEVELS: usize = 7;

#[derive(Debug, PartialEq, Eq)]
pub struct TooOld {
    pub horizon: Version,
}

pub enum Job {
    Flush { gen: u64, id: u64, data: Mem, applied: Version },
    /// Merge `inputs` (newest data first) into new tables for level
    /// `target`. `bottom`: no deeper level holds any of these keys, so delete
    /// markers may be dropped.
    Compact { gen: u64, inputs: Vec<Arc<Table>>, target: usize, horizon: Version, bottom: bool, ids: Arc<AtomicU64>, table_size: u64 },
    /// Make a new MANIFEST durable, then delete the table files it no longer
    /// lists. Off the caller's thread: two fsyncs can take seconds on a busy disk.
    /// `aside`: it has a later checkpoint, and what was put aside goes too.
    Manifest { seq: u64, bytes: Vec<u8>, delete: Vec<(u64, Marker)>, aside: bool, written: Arc<Mutex<u64>> },
}

pub enum Done {
    Flushed { gen: u64, id: u64, applied: Version, table: io::Result<Option<Table>> },
    Compacted { gen: u64, input_ids: Vec<u64>, target: usize, horizon: Version, tables: io::Result<Vec<Table>> },
    Manifest { result: io::Result<()> },
}

impl Job {
    /// Runs on any thread: reads only immutable inputs, writes one new file.
    pub fn run(self, dir: &Path) -> Done {
        let _merging = merging();
        match self {
            Job::Flush { gen, id, data, applied } => {
                let recs = data.iter().map(Arc::unwrap_or_clone);
                Done::Flushed { gen, id, applied, table: write_table(dir, id, recs) }
            }
            Job::Compact { gen, inputs, target, horizon, bottom, ids, table_size } => {
                let input_ids = inputs.iter().map(|t| t.id).collect();
                let merge = Merge::of(inputs.iter().map(|t| Source::Table(t.merging())).collect());
                let tables = write_tables(dir, &ids, Gc::new(merge, horizon, bottom), table_size);
                Done::Compacted { gen, input_ids, target, horizon, tables }
            }
            Job::Manifest { seq, bytes, delete, aside, written } => {
                let result = install_manifest(dir, seq, &bytes, &delete, &written);
                if aside && result.is_ok() {
                    let _ = disk::remove_dir_all(&dir.join(ASIDE));
                }
                Done::Manifest { result }
            }
        }
    }
}

/// K-way merge in engine order; on an exact (key, version) tie the
/// lower-numbered (newer) source wins and the others are skipped.
pub struct Merge<'a> {
    srcs: Vec<Source<'a>>,
    heap: BinaryHeap<HeapItem>,
}

enum Source<'a> {
    Any(Box<dyn Iterator<Item = Rec> + 'a>),
    Table(table::TableIter),
    Range(Box<LevelIter>, Version),
    Memory(Box<table::Visible<mem::MemIter>>, Option<Arc<Rec>>),
}

impl Source<'_> {
    fn take_due(&mut self, r: &mut Rec) {
        match self {
            Self::Range(t, _) => t.take_due(r),
            Self::Table(t) => t.take_due(r),
            Self::Memory(_, next) => r.val = next.take().unwrap().val.clone(),
            Self::Any(_) => unreachable!(),
        }
    }
}

struct HeapItem {
    rec: Rec,
    src: usize,
    /// Only key and version: the record is taken when its turn comes. (A
    /// merge of 27 tables held 27 values of 4 MiB, each in its block too.)
    due: bool,
}

impl Ord for HeapItem {
    fn cmp(&self, o: &Self) -> Ordering {
        // BinaryHeap is a max-heap: reverse so the smallest pops first.
        order(&o.rec.key, o.rec.ver, &self.rec.key, self.rec.ver).then(o.src.cmp(&self.src))
    }
}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl PartialEq for HeapItem {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for HeapItem {}

impl<'a> Merge<'a> {
    pub fn new(srcs: Vec<Box<dyn Iterator<Item = Rec> + 'a>>) -> Self {
        Merge::of(srcs.into_iter().map(Source::Any).collect())
    }

    fn of(srcs: Vec<Source<'a>>) -> Self {
        let mut m = Merge { heap: BinaryHeap::with_capacity(srcs.len()), srcs };
        (0..m.srcs.len()).for_each(|i| m.queue(i, None));
        m
    }

    /// The next record of a source, or what is known of it, takes its place.
    fn queue(&mut self, src: usize, previous: Option<&[u8]>) {
        let head = match &mut self.srcs[src] {
            Source::Table(t) => t.due(),
            Source::Range(t, at) => t.due(*at, previous),
            Source::Memory(it, next) => {
                *next = it.next();
                next.as_ref().map(|r| (r.key.as_slice(), r.ver))
            }
            Source::Any(i) => {
                if let Some(rec) = i.next() {
                    self.heap.push(HeapItem { rec, src, due: false });
                }
                return;
            }
        };
        if let Some((key, ver)) = head {
            self.heap.push(HeapItem { rec: Rec { key: key.to_vec(), ver, val: None }, src, due: true });
        }
    }
}

impl Iterator for Merge<'_> {
    type Item = Rec;
    fn next(&mut self) -> Option<Rec> {
        let HeapItem { mut rec, src, due } = self.heap.pop()?;
        if due {
            self.srcs[src].take_due(&mut rec);
        }
        self.queue(src, Some(&rec.key));
        while let Some(dup) = self.heap.peek() {
            if dup.rec.key != rec.key || dup.rec.ver != rec.ver {
                break;
            }
            let mut dup = self.heap.pop().unwrap();
            if dup.due {
                self.srcs[dup.src].take_due(&mut dup.rec);
            }
            self.queue(dup.src, Some(&rec.key));
        }
        Some(rec)
    }
}

/// Garbage collection during compaction of ALL older data: keep every version
/// above the horizon, plus the newest one at or below it unless that is a
/// tombstone (nothing older survives anywhere, so the tombstone is not needed).
struct Gc<I> {
    inner: I,
    horizon: Version,
    key: Option<Vec<u8>>,
    kept_below: bool,
    /// Older tables are outside this merge: a delete marker must stay, or the
    /// older version under it would come back.
    bottom: bool,
}

impl<I> Gc<I> {
    fn new(inner: I, horizon: Version, bottom: bool) -> Self {
        Gc { inner, horizon, key: None, kept_below: false, bottom }
    }
}

impl<I: Iterator<Item = Rec>> Iterator for Gc<I> {
    type Item = Rec;
    fn next(&mut self) -> Option<Rec> {
        loop {
            let r = self.inner.next()?;
            if self.key.as_deref() != Some(&r.key[..]) {
                self.key = Some(r.key.clone());
                self.kept_below = false;
            }
            if r.ver > self.horizon {
                return Some(r);
            }
            if self.kept_below {
                continue;
            }
            self.kept_below = true;
            if r.val.is_some() || !self.bottom {
                return Some(r);
            }
        }
    }
}

const MANIFEST_MAGIC: u64 = u64::from_le_bytes(*b"NADBMAN3");
/// Before the MANIFEST said how the keys are ordered (Options::order).
const UNNUMBERED_MANIFEST_MAGIC: u64 = u64::from_le_bytes(*b"NADBMAN2");
const OLD_MANIFEST_MAGIC: u64 = u64::from_le_bytes(*b"NADBMAN1");

/// See `Store::view`.
#[derive(Clone)]
pub struct View {
    pub at: Version,
    /// The memtables (newest first), shared with the store: they may hold
    /// versions above `at`, which every read skips.
    mems: Vec<Mem>,
    /// The files, one count each however many there are: the store makes a
    /// list of its own when it changes one that a view holds.
    l0: Arc<Vec<Arc<Table>>>,
    levels: Arc<Vec<Vec<Arc<Table>>>>,
    gaps: Arc<gaps::Gaps>,
    /// Of a narrow view (`narrow`): the tables whose companions it reads.
    _whole: Vec<Arc<Table>>,
}

type Marker = std::sync::Weak<std::sync::atomic::AtomicBool>;

/// A view can be monitored without keeping any file open on its behalf.
pub struct Pins(Arc<[Marker]>);

fn unlinked(marker: &Marker) -> bool {
    marker.upgrade().is_some_and(|m| m.load(AtOrd::Acquire))
}

impl Pins {
    pub fn none() -> Pins {
        Pins(Arc::new([]))
    }

    pub fn retains(&self) -> bool {
        self.0.iter().any(unlinked)
    }
}

impl View {
    /// This view for a read of the rows of `table` (first four bytes of the
    /// keys, the next two are 0) that wants the columns `need` only: rows may
    /// come in their short form, without long values it does not want. None:
    /// it would read the same as this one. Other keys are not to be read by it.
    pub fn narrow(&self, table: u32, need: &[bool]) -> Option<View> {
        let lo = [&table.to_be_bytes()[..], &[0, 0]].concat();
        let hi = [&table.to_be_bytes()[..], &[0, 1]].concat();
        let short = |t: &Table| t.slim().is_some_and(|s| s.serves(table, need));
        let run = |v: &[Arc<Table>]| (v.partition_point(|t| t.last_key < lo), v.partition_point(|t| t.first_key < hi));
        let levels: Vec<&[Arc<Table>]> = self.levels.iter().map(|l| {
            let (a, b) = run(l);
            l.get(a..b).unwrap_or(&[])
        }).collect();
        let l0 = || self.l0.iter().filter(|t| t.overlaps(&lo, &hi));
        if !levels.iter().copied().flatten().chain(l0()).any(|t| short(t)) {
            return None;
        }
        let mut whole = Vec::new();
        let mut of = |t: &Arc<Table>| match t.slim().filter(|_| short(t)) {
            Some(s) => {
                s.rows.whole.get_or_init(|| Arc::downgrade(t));
                whole.push(t.clone());
                s.rows.clone()
            }
            None => t.clone(),
        };
        let l0 = Arc::new(l0().map(&mut of).collect());
        let levels = Arc::new(levels.iter().map(|l| l.iter().map(&mut of).collect()).collect());
        Some(View { at: self.at, mems: self.mems.clone(), l0, levels, gaps: self.gaps.clone(), _whole: whole })
    }

    pub fn pins(&self) -> Pins {
        // (The files are mostly those of the query before. That list is known
        // by where it is, which nothing else takes while it is held weakly.)
        type Files = (std::sync::Weak<Vec<Arc<Table>>>, std::sync::Weak<Vec<Vec<Arc<Table>>>>);
        thread_local!(static LAST: std::cell::RefCell<Option<(Files, Pins)>> = const { std::cell::RefCell::new(None) });
        LAST.with_borrow_mut(|last| {
            if let Some(((l0, levels), pins)) = last {
                if std::ptr::eq(l0.as_ptr(), Arc::as_ptr(&self.l0)) && std::ptr::eq(levels.as_ptr(), Arc::as_ptr(&self.levels)) {
                    return Pins(pins.0.clone());
                }
            }
            let pins: Arc<[Marker]> = self.l0.iter().chain(self.levels.iter().flatten()).map(|t| Arc::downgrade(&t.unlinked)).collect();
            *last = Some(((Arc::downgrade(&self.l0), Arc::downgrade(&self.levels)), Pins(pins.clone())));
            Pins(pins)
        })
    }

    /// Every live key at the view's version with its value, in key order:
    /// one streaming merge over all sources.
    pub fn rows(self) -> impl Iterator<Item = (Vec<u8>, Vec<u8>)> {
        self.range(&[], None)
    }

    /// The value of `key` at the view's version (newest source first).
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        cpu::rows(1);
        for m in &self.mems {
            if let Some(r) = m.get(key, self.at) {
                return r.val.clone();
            }
        }
        for t in self.l0.iter() {
            if let Some((_, v)) = t.get(key, self.at) {
                return v;
            }
        }
        for lv in self.levels.iter() {
            let i = lv.partition_point(|t| t.last_key.as_slice() < key);
            if let Some((_, v)) = lv.get(i).and_then(|t| t.get(key, self.at)) {
                return v;
            }
        }
        None
    }

    /// `get` of many keys in rising order. Once the values hold `bytes` the
    /// rest is not read: None on the outside.
    pub fn get_sorted(&self, keys: &[&[u8]], bytes: usize) -> Vec<Option<Option<Vec<u8>>>> {
        /// Keys a thread takes at a time.
        const PART: usize = 1000;
        debug_assert!(keys.windows(2).all(|w| w[0] <= w[1]));
        let held = AtomicUsize::new(0);
        if keys.len() < 4 * PART {
            return self.get_part(keys, bytes, &held);
        }
        cpu::long();
        let parts: Vec<_> = keys.chunks(PART).map(|k| (k, std::sync::OnceLock::new())).collect();
        let next = AtomicUsize::new(0);
        let panic = std::sync::Mutex::new(None);
        let helpers = Helpers::take(cpu::slots().saturating_sub(1).min(parts.len() - 1));
        helpers.with(&|| {
            let work = || while let Some((k, found)) = parts.get(next.fetch_add(1, AtOrd::Relaxed)) {
                cpu::run();
                let _ = found.set(self.get_part(k, bytes, &held));
            };
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                next.store(parts.len(), AtOrd::Relaxed);
                panic.lock().unwrap().get_or_insert(p);
            }
        });
        if let Some(p) = panic.into_inner().unwrap() {
            std::panic::resume_unwind(p);
        }
        parts.into_iter().flat_map(|(k, found)| found.into_inner().unwrap_or_else(|| vec![None; k.len()])).collect()
    }

    fn get_part(&self, keys: &[&[u8]], bytes: usize, held: &AtomicUsize) -> Vec<Option<Option<Vec<u8>>>> {
        let mut spots: Vec<Option<table::Spot>> = (0..self.l0.len() + self.levels.len()).map(|_| None).collect();
        let mut at_table = vec![0; self.levels.len()];
        let mut find = |key: &[u8]| {
            for m in &self.mems {
                if let Some(r) = m.get(key, self.at) {
                    return r.val.clone();
                }
            }
            let (l0, deep) = spots.split_at_mut(self.l0.len());
            for (t, s) in self.l0.iter().zip(l0) {
                if let Some(v) = t.get_on(key, self.at, s) {
                    return v;
                }
            }
            for ((lv, s), i) in self.levels.iter().zip(deep).zip(&mut at_table) {
                while lv.get(*i).is_some_and(|t| t.last_key.as_slice() < key) {
                    *i += 1;
                }
                if let Some(v) = lv.get(*i).and_then(|t| t.get_on(key, self.at, s)) {
                    return v;
                }
            }
            None
        };
        keys.iter().map(|k| {
            if held.load(AtOrd::Relaxed) >= bytes {
                return None;
            }
            cpu::rows(1);
            let v = find(k);
            held.fetch_add(v.as_ref().map_or(0, |v| v.len()), AtOrd::Relaxed);
            Some(v)
        }).collect()
    }

    /// Up to `limit` live keys in [start, end).
    pub fn scan(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.scan_page(start, end, limit, usize::MAX).0
    }

    /// `scan` that also stops once the rows hold `bytes`; and may there be
    /// more?
    pub fn scan_page(&self, start: &[u8], end: &[u8], limit: usize, bytes: usize) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let mut wide = false;
        if let Some((page, more)) = short(self.mems.iter(), &self.l0, &self.levels, self.at, start, end, limit, bytes, &mut wide) {
            cpu::rows(page.len() + 1);
            return (page, more);
        }
        self.long(start, end, limit, bytes, wide)
    }

    /// `scan_page` of what `short` gave up.
    fn long(&self, start: &[u8], end: &[u8], limit: usize, bytes: usize, wide: bool) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let (mut page, mut held) = (Vec::new(), 0);
        let mut full = |page: &[_], k: &[u8], v: &[u8]| {
            held += k.len() + v.len();
            page.len() + 1 >= limit || held >= bytes
        };
        let mut more = false;
        if wide {
            // (It opens one large value at a time.)
            self.visit(start, end, |k, v| {
                more = full(&page, k, v);
                page.push((k.to_vec(), v.to_vec()));
                !more
            });
            return (page, more);
        }
        for (k, v) in self.clone().range(start, Some(end)) {
            more = full(&page, &k, &v);
            page.push((k, v));
            if more {
                break;
            }
        }
        cpu::rows(page.len() + 1);
        (page, more)
    }

    /// The last `limit` live keys in [start, end), last first.
    pub fn scan_rev(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.scan_rev_page(start, end, limit, usize::MAX).0
    }

    /// `scan_page` from the end.
    pub fn scan_rev_page(&self, start: &[u8], end: &[u8], limit: usize, bytes: usize) -> (Vec<(Vec<u8>, Vec<u8>)>, bool) {
        let (mut out, mut held) = (Vec::new(), 0);
        let mut walk = gaps::Walk::new(&self.gaps, self.at, end, true);
        let mut from = end.to_vec();
        while start < from.as_slice() {
            match self.back_to(start, &from, limit, bytes, &mut out, &mut held, &mut walk) {
                Some(to) => from = to,
                None => break,
            }
        }
        cpu::rows(out.len() + 1);
        let more = out.len() >= limit || held >= bytes;
        if !more {
            walk.end(start);
        }
        (out, more)
    }

    /// Some: nothing is live from there to where it was.
    #[allow(clippy::too_many_arguments)]
    fn back_to(&self, start: &[u8], end: &[u8], limit: usize, bytes: usize, out: &mut Vec<(Vec<u8>, Vec<u8>)>, held: &mut usize, walk: &mut gaps::Walk) -> Option<Vec<u8>> {
        let mut srcs: Vec<Box<dyn Iterator<Item = Rec>>> = Vec::new();
        for m in &self.mems {
            srcs.push(Box::new(m.back_visible(end, self.at).map(Arc::unwrap_or_clone)));
        }
        for t in self.l0.iter() {
            srcs.push(Box::new(table::back(vec![t.clone()], end)));
        }
        for lv in self.levels.iter() {
            srcs.push(Box::new(table::back(lv.clone(), end)));
        }
        // Greatest key first, its versions oldest first; on a tie the newest
        // source comes last, so the last visible record seen decides a key.
        let entry = |r: Rec, i: usize| (r.key, Reverse(r.ver), i, r.val);
        let mut heap = BinaryHeap::new();
        for (i, s) in srcs.iter_mut().enumerate() {
            heap.extend(s.next().map(|r| entry(r, i)));
        }
        while out.len() < limit && *held < bytes {
            let Some(key) = heap.peek().map(|h| h.0.clone()).filter(|k| k.as_slice() >= start) else { break };
            let mut newest = None;
            while heap.peek().is_some_and(|h| h.0 == key) {
                let (_, Reverse(ver), i, val) = heap.pop().unwrap();
                if ver <= self.at {
                    newest = val;
                }
                heap.extend(srcs[i].next().map(|r| entry(r, i)));
            }
            if let Some(v) = newest {
                walk.live(&key);
                *held += key.len() + v.len();
                out.push((key, v));
            } else if let Some(to) = walk.dead(&key) {
                return Some(to);
            }
        }
        None
    }

    /// About how many bytes are in [start, end), of all versions: from the
    /// index in memory, nothing is read. Coarse (blocks of some hundred), to
    /// be compared with another such number.
    pub fn about(&self, start: &[u8], end: &[u8]) -> u64 {
        let levels = self.levels.iter().flat_map(|l| {
            let from = l.partition_point(|t| t.last_key.as_slice() < start);
            l[from..].iter().take_while(|t| t.first_key.as_slice() < end).map(|t| t.about(start, end))
        });
        let mems = self.mems.iter().map(|m| m.about(start, end));
        let l0 = self.l0.iter().filter(|t| t.first_key.as_slice() < end && t.last_key.as_slice() >= start);
        levels.chain(mems).chain(l0.map(|t| t.about(start, end))).sum()
    }

    /// `about`, without the blocks that may be in the range in part only.
    pub fn inside(&self, start: &[u8], end: &[u8]) -> u64 {
        let files = self.levels.iter().flatten().chain(self.l0.iter()).filter(|t| t.first_key.as_slice() < end && t.last_key.as_slice() >= start);
        self.mems.iter().map(|m| m.about_less(start, end, 1)).chain(files.map(|t| t.about_less(start, end, 1))).sum()
    }

    /// So many records, old versions too, are in [start, end) at least, or
    /// about `most`. From what is in memory: of files, whole blocks.
    pub fn at_least(&self, start: &[u8], end: &[u8], most: usize) -> usize {
        let disk = self.levels.iter().flatten().chain(self.l0.iter()).filter(|t| t.first_key.as_slice() < end && t.last_key.as_slice() >= start);
        self.mems.iter().map(|m| m.at_least(start, end, most)).sum::<usize>() + disk.map(|t| t.at_least(start, end)).sum::<usize>()
    }

    /// Exact live-key count for [start, end).
    pub fn count_range(&self, start: &[u8], end: &[u8]) -> usize {
        let total = std::sync::atomic::AtomicUsize::new(0);
        let count = |rows: &mut Rowsof| {
            let mut n = 0;
            rows(&mut |_, _, _| {
                n += 1;
                true
            });
            total.fetch_add(n, AtOrd::Relaxed);
        };
        if !self.parallel(start, end, &count) {
            count(&mut |f| self.visit(start, end, |k, v| f(0, k, v)));
        }
        total.into_inner()
    }

    /// Where to cut [start, end) into stretches of about `blocks` blocks
    /// each: at block starts of the run with the most blocks in the range.
    fn cuts<'a>(&'a self, start: &'a [u8], end: &'a [u8], blocks: usize) -> Vec<&'a [u8]> {
        // (Counted first, by their places: to look at the key of each block of
        // a long range was 2 % of the CPU of a day of monitoring.)
        let blocks = blocks.max(1);
        let runs = self.l0.iter().map(std::slice::from_ref).chain(self.levels.iter().map(|l| &l[..]));
        let within = runs.map(|r| {
            let (from, to) = (r.partition_point(|t| t.last_key.as_slice() <= start), r.partition_point(|t| t.first_key.as_slice() < end));
            r.get(from..to).unwrap_or(&[])
        });
        let counted = within.map(|r| (r.iter().map(|t| t.blocks_in(start, end).len()).sum::<usize>(), r));
        let Some((n, run)) = counted.max_by_key(|(n, _)| n.div_ceil(blocks)).filter(|(n, _)| *n > blocks) else { return Vec::new() };
        let (mut cuts, mut before) = (Vec::with_capacity(n / blocks), 0usize);
        for t in run {
            let of = t.blocks_in(start, end);
            let first = if before == 0 { blocks } else { before.next_multiple_of(blocks) };
            cuts.extend((first..before + of.len()).step_by(blocks).map(|i| t.first_of(of.start + i - before)));
            before += of.len();
        }
        cuts
    }

    /// Read a long range on several threads, for work whose parts can be put
    /// together in any order. `work` runs once on each (this one included)
    /// and gets a way to read: it shows a function rows in key order, a
    /// share of all rows, each with its place (rising with the key, over all
    /// threads). That function gives false to stop every thread. Gives false,
    /// having done nothing, if the range is short.
    pub fn parallel(&self, start: &[u8], end: &[u8], work: &Work) -> bool {
        self.parallel_with(start, end, work, cpu::slots(), 128)
    }

    fn parallel_with(&self, start: &[u8], end: &[u8], work: &Work, threads: usize, blocks: usize) -> bool {
        if start >= end {
            return false;
        }
        let cuts = self.cuts(start, end, blocks);
        if cuts.len() < 2 {
            return false;
        }
        cpu::long();
        let mut edges = vec![start];
        edges.extend(cuts);
        edges.push(end);
        edges.dedup(); // versions of one key can start several blocks
        let helpers = Helpers::take(threads.saturating_sub(1).min(edges.len() - 2));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let panic = std::sync::Mutex::new(None);
        // Threads take the next stretch when they are done with one.
        let run = || {
            let mut rows = |f: &mut dyn FnMut(u64, &[u8], &[u8]) -> bool| {
                while !stop.load(AtOrd::Relaxed) {
                    let i = next.fetch_add(1, AtOrd::Relaxed);
                    let Some([from, to]) = edges.get(i..i + 2) else { return };
                    cpu::run();
                    let mut at = (i as u64) << 40;
                    self.visit(from, to, |k, v| {
                        at += 1;
                        let go = f(at, k, v);
                        if !go {
                            stop.store(true, AtOrd::Relaxed);
                        }
                        go
                    });
                }
            };
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&mut rows))) {
                stop.store(true, AtOrd::Relaxed);
                panic.lock().unwrap().get_or_insert(p);
            }
        };
        helpers.with(&run);
        if let Some(p) = panic.into_inner().unwrap() {
            std::panic::resume_unwind(p);
        }
        true
    }

    /// Show `f` every live key in [start, end) with its value, in key order,
    /// until it returns false. Same rows as `range`, but one reusable key per
    /// source and values lent from the block they are in, so a row `f` does
    /// not want costs no copy. For long reads: leaves the block cache alone.
    pub fn visit(&self, start: &[u8], end: &[u8], f: impl FnMut(&[u8], &[u8]) -> bool) {
        self.visit_until(start, end, None, f);
    }

    /// `visit` that also stops at `until`, among deleted rows too, which `f`
    /// never sees. Some: it stopped for that, everything before this key is
    /// done; always further than `start`.
    pub fn visit_until(&self, start: &[u8], end: &[u8], until: Option<std::time::Instant>, mut f: impl FnMut(&[u8], &[u8]) -> bool) -> Option<Vec<u8>> {
        let mut walk = gaps::Walk::new(&self.gaps, self.at, start, false);
        let mut from = start.to_vec();
        let mut paused = None;
        while from.as_slice() < end {
            // (Asked at each record: with large rows each is a block to read.)
            let mut late = |key: &[u8]| {
                let stop = until.is_some_and(|t| key > start && std::time::Instant::now() >= t);
                if stop {
                    paused = Some(key.to_vec());
                }
                stop
            };
            match self.visit_to(&from, end, &mut f, &mut walk, &mut late) {
                Some(to) => from = to,
                None => break,
            }
        }
        paused
    }

    /// Some: nothing is live from where it was to there.
    fn visit_to(&self, start: &[u8], end: &[u8], f: &mut impl FnMut(&[u8], &[u8]) -> bool, walk: &mut gaps::Walk, late: &mut impl FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
        enum From<'a> {
            Mem(table::Visible<mem::MemIter>, Option<Arc<Rec>>),
            Disk(table::Keys<'a>),
        }
        impl From<'_> {
            fn next(&mut self, key: &mut Vec<u8>) -> Option<(Version, Option<bool>)> {
                match self {
                    Self::Mem(rows, cur) => {
                        let r = cur.insert(rows.next()?);
                        key.clone_from(&r.key);
                        Some((r.ver, Some(r.val.is_some())))
                    }
                    Self::Disk(keys) => keys.next(key),
                }
            }
            /// Is the record live that `next` gave without saying so?
            fn open(&mut self) -> bool {
                match self {
                    Self::Mem(..) => unreachable!("it says so"),
                    Self::Disk(keys) => keys.open(),
                }
            }
            /// The value of the record `next` last gave.
            fn val(&self) -> &[u8] {
                match self {
                    Self::Mem(_, cur) => cur.as_ref().and_then(|r| r.val.as_deref()).unwrap_or(&[]),
                    Self::Disk(keys) => keys.val(),
                }
            }
        }

        let mut sources = Vec::new();
        for m in &self.mems {
            sources.push(From::Mem(table::Visible::new(m.seek(start, Version::MAX), self.at), None));
        }
        for t in self.l0.iter() {
            sources.push(From::Disk(table::Keys::new(std::slice::from_ref(t), start)));
        }
        for lv in self.levels.iter() {
            sources.push(From::Disk(table::Keys::new(lv, start)));
        }
        for s in &mut sources {
            if let From::Disk(keys) = s {
                keys.skip_to(start);
            }
        }
        // Key ascending, version descending, newest source first on ties.
        let mut heap = BinaryHeap::new();
        for (i, src) in sources.iter_mut().enumerate() {
            let mut key = Vec::new();
            while let Some((ver, live)) = src.next(&mut key) {
                if key.as_slice() >= start {
                    heap.push(Reverse((key, Reverse(ver), i, live)));
                    break;
                }
            }
        }
        let mut decided = None::<Vec<u8>>;
        // Records in a row of a source that this read has no use for.
        let mut waste = vec![0u32; sources.len()];
        let mut seen = 0usize;
        while let Some(mut head) = heap.peek_mut() {
            seen += 1;
            if seen == 256 {
                cpu::rows(seen);
                seen = 0;
            }
            let Reverse((key, Reverse(ver), i, live)) = &mut *head;
            if key.as_slice() >= end {
                break;
            }
            // (Not `walk.end`: what lies ahead has not been seen.)
            if late(key) {
                cpu::rows(seen);
                return None;
            }
            // A visible tombstone also decides the key, hiding older puts.
            if *ver <= self.at && decided.as_ref() != Some(key) {
                if live.unwrap_or_else(|| sources[*i].open()) {
                    if let From::Mem(_, Some(r)) = &sources[*i] {
                        cpu::bytes(r.val.as_ref().map_or(0, |v| v.len()));
                    }
                    walk.live(key);
                    if !f(key, sources[*i].val()) {
                        cpu::rows(seen);
                        return None;
                    }
                } else if let Some(to) = walk.dead(key) {
                    cpu::rows(seen);
                    return Some(to);
                }
                decided.get_or_insert_with(Vec::new).clone_from(key);
                waste[*i] = 0;
            } else {
                waste[*i] += 1;
                if let From::Disk(keys) = &mut sources[*i] {
                    if waste[*i] % 8 == 0 || live.is_none() {
                        keys.goto(key, if *ver > self.at { self.at } else { 0 });
                    }
                }
            }
            if let Some(next) = sources[*i].next(key) {
                (*ver, *live) = next;
            } else {
                std::collections::binary_heap::PeekMut::pop(head);
            }
        }
        walk.end(end);
        cpu::rows(seen + 1);
        None
    }

    /// `visit` of the rows whose value passes `keep`. A long range is read by
    /// several threads: each unpacks and tests stretches of it and hands over
    /// copies of what passed; `f` sees the rows here, in key order.
    pub fn visit_where(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), f: impl FnMut(&[u8], &[u8]) -> bool) {
        self.visit_with(start, end, keep, f, cpu::slots(), 128)
    }

    /// `threads`: all such reads of the process together. `blocks`: per stretch.
    fn visit_with(&self, start: &[u8], end: &[u8], keep: &(dyn Fn(&[u8]) -> bool + Sync), mut f: impl FnMut(&[u8], &[u8]) -> bool, threads: usize, blocks: usize) {
        let cuts = self.cuts(start, end, blocks);
        if cuts.len() >= 2 {
            cpu::long();
        }
        let helpers = Helpers::take(threads.min(cuts.len() + 1));
        if cuts.len() < 2 || helpers.0 < 2 {
            return self.visit(start, end, |k, v| !keep(v) || f(k, v));
        }
        let mut edges = vec![start];
        edges.extend(cuts);
        edges.push(end);
        edges.dedup(); // versions of one key can start several blocks
        let (edges, n) = (&edges, helpers.0);
        let (stop_by, due, tally) = (cpu::stopper(), cpu::due(), cpu::tally());
        let shares = cpu::shares(); // helpers wait for CPU only if this thread does
        let read = std::thread::scope(|s| {
            // Leaving here waits for the workers, who may need the slot.
            let _pause = cpu::PauseOnDrop;
            // Worker w reads stretches w, w + n, ...; taking turns between
            // their channels gives the rows back in order. The channels bound
            // what is read ahead, and closing them (a stop, or an unwinding
            // `f`) ends the workers.
            let from: std::io::Result<Vec<_>> = (0..n)
                .map(|w| {
                    let (tx, rx) = std::sync::mpsc::sync_channel::<Part>(2);
                    let (stop_by, tally) = (stop_by.clone(), tally.clone());
                    threads::helper(s, move || {
                        let _cpu = shares.then(cpu::Share::join);
                        let _stop = cpu::stop_by(stop_by);
                        let _tally = cpu::tally_by(tally);
                        let _due = cpu::due_by(due);
                        let read = std::panic::AssertUnwindSafe(|| {
                            for e in edges.windows(2).skip(w).step_by(n) {
                                let mut rows = Rows::default();
                                let mut open = true;
                                cpu::run();
                                self.visit(e[0], e[1], |k, v| {
                                    if keep(v) {
                                        rows.push(k, v);
                                        if rows.bytes.len() >= 1 << 20 {
                                            open = send(&tx, Part::Rows(std::mem::take(&mut rows)));
                                        }
                                    }
                                    open
                                });
                                if !open || !send(&tx, Part::Last(rows)) {
                                    return;
                                }
                            }
                        });
                        // A damaged block is the reader's panic, with its message.
                        if let Err(p) = std::panic::catch_unwind(read) {
                            let _ = tx.send(Part::Panic(p));
                        }
                    })?;
                    Ok(rx)
                })
                .collect();
            // (Dropping the channels ends the workers that did start.)
            let Ok(from) = from else { return false };
            for i in 0..edges.len() - 1 {
                loop {
                    let (rows, last) = match recv(&from[i % n]) {
                        Part::Rows(r) => (r, false),
                        Part::Last(r) => (r, true),
                        Part::Panic(p) => std::panic::resume_unwind(p),
                    };
                    if !rows.each(&mut f) {
                        return true;
                    }
                    if last {
                        break;
                    }
                }
            }
            true
        });
        if !read {
            self.visit(start, end, |k, v| !keep(v) || f(k, v)); // not enough threads: here
        }
    }

    /// Live keys in [start, end) at the view's version, in key order.
    pub fn range(self, start: &[u8], end: Option<&[u8]>) -> impl Iterator<Item = (Vec<u8>, Vec<u8>)> {
        let at = self.at;
        let end: Option<Vec<u8>> = end.map(|e| e.to_vec());
        let mut walk = gaps::Walk::new(&self.gaps, at, start, false);
        let mut recs = Some(self.recs(start));
        let mut decided: Option<Vec<u8>> = None;
        std::iter::from_fn(move || loop {
            let Some(r) = recs.as_mut()?.next().filter(|r| end.as_ref().is_none_or(|e| r.key < *e)) else {
                recs = None;
                if let Some(e) = &end {
                    walk.end(e);
                }
                return None;
            };
            if r.ver > at || decided.as_deref() == Some(&r.key[..]) {
                continue;
            }
            if let Some(v) = r.val {
                walk.live(&r.key);
                decided = Some(r.key.clone());
                return Some((r.key, v));
            }
            if let Some(to) = walk.dead(&r.key) {
                recs = Some(self.recs(&to));
            }
            decided = Some(r.key);
        })
    }

    /// The records from `start` on, those a read at `at` needs at least.
    fn recs(&self, start: &[u8]) -> Merge<'static> {
        read_merge(self.mems.iter(), &self.l0, &self.levels, start, self.at)
    }
}

/// `View::scan_page` of a few rows (what an index gives for one value, the
/// first of a long range): read where they lie, without a merge of
/// everything. None: too much to look at, or there are large values: it
/// would hold the blocks of every place until the last one is read (`wide`).
#[allow(clippy::too_many_arguments)]
fn short<'m>(mems: impl Iterator<Item = &'m Mem>, l0: &[Arc<Table>], levels: &[Vec<Arc<Table>>], now: Version, start: &[u8], end: &[u8], limit: usize, bytes: usize, wide: &mut bool) -> Option<(Vec<(Vec<u8>, Vec<u8>)>, bool)> {
    // (A block is held once, not by each of its records: the counts of
    // blocks that all readers use are what the cores wait for.)
    #[derive(Clone, Copy)]
    enum At<'a> {
        Mem(&'a Rec),
        Table(usize, usize),
    }
    if start >= end || limit == 0 {
        return None;
    }
    // Records looked at in each memtable, table and level.
    let few = limit.saturating_mul(2).saturating_add(16).min(128);
    let mut found: Vec<At> = Vec::new();
    let mut blocks: Vec<cache::Block> = Vec::new();
    // What is below this key has been seen in all of them.
    let mut known: Option<Vec<u8>> = None;
    let mut places = 0;
    // Is this record to be the last of its place?
    let mut last = |n: &mut usize, key: &[u8]| {
        *n += 1;
        if *n == few && known.as_deref().is_none_or(|k| key < k) {
            known = Some(key.to_vec());
        }
        *n == few
    };
    for m in mems {
        let mut n = 0;
        m.walk(start, |r| {
            let go = r.key.as_slice() < end && !last(&mut n, &r.key);
            if go {
                found.push(At::Mem(r));
            }
            go
        });
        places += usize::from(n > 0);
    }
    for run in l0.iter().map(std::slice::from_ref).chain(levels.iter().map(|l| &l[..])) {
        let mut n = 0;
        for t in &run[run.partition_point(|t| t.last_key.as_slice() < start)..] {
            if t.first_key.as_slice() >= end {
                break;
            }
            let on = t.walk(start, &mut |b, i| {
                let k = b.key(i).0;
                let go = k < end && !last(&mut n, k);
                if go {
                    if !blocks.last().is_some_and(|l| Arc::ptr_eq(l, b)) {
                        blocks.push(b.clone());
                    }
                    found.push(At::Table(blocks.len() - 1, i));
                }
                go
            });
            *wide = on.is_none();
            if !on? {
                break;
            }
        }
        places += usize::from(n > 0);
    }
    let mut found: Vec<(&[u8], Version, At)> = found
        .into_iter()
        .map(|a| match a {
            At::Mem(r) => (r.key.as_slice(), r.ver, a),
            At::Table(b, i) => (blocks[b].key(i).0, blocks[b].key(i).1, a),
        })
        .collect();
    if places > 1 {
        found.sort_by(|a, b| table::order(a.0, a.1, b.0, b.1));
    }
    let (mut page, mut held, mut decided) = (Vec::new(), 0, None);
    for (i, &(key, ver, at)) in found.iter().enumerate() {
        if known.as_ref().is_some_and(|k| key >= k.as_slice()) {
            break;
        }
        if ver > now || decided.is_some_and(|d: usize| found[d].0 == key) {
            continue;
        }
        decided = Some(i);
        let val = match at {
            At::Mem(r) => {
                cpu::bytes(r.val.as_ref().map_or(0, |v| v.len()));
                r.val.as_deref()
            }
            At::Table(b, i) => blocks[b].val(i),
        };
        if let Some(v) = val {
            held += key.len() + v.len();
            page.push((key.to_vec(), v.to_vec()));
            if page.len() >= limit || held >= bytes {
                return Some((page, true));
            }
        }
    }
    known.is_none().then_some((page, false))
}

fn read_merge<'a>(mems: impl Iterator<Item = &'a Mem>, l0: &[Arc<Table>], levels: &[Vec<Arc<Table>>], start: &[u8], at: Version) -> Merge<'static> {
    let mut srcs = Vec::new();
    for m in mems {
        srcs.push(Source::Memory(Box::new(table::Visible::new(m.seek(start, Version::MAX), at)), None));
    }
    for t in l0 {
        srcs.push(Source::Range(Box::new(LevelIter::new(vec![t.clone()], start)), at));
    }
    for lv in levels {
        srcs.push(Source::Range(Box::new(LevelIter::new(lv.clone(), start)), at));
    }
    Merge::of(srcs)
}

/// Shows a function a thread's rows (`View::parallel`).
pub type Rowsof<'a> = dyn FnMut(&mut dyn FnMut(u64, &[u8], &[u8]) -> bool) + 'a;
/// What each thread does with them.
pub type Work<'a> = dyn Fn(&mut Rowsof) + Sync + 'a;

/// Hand a part over, without a CPU slot if that has to wait.
fn send(tx: &std::sync::mpsc::SyncSender<Part>, p: Part) -> bool {
    match tx.try_send(p) {
        Err(std::sync::mpsc::TrySendError::Full(p)) => cpu::blocking(|| tx.send(p)).is_ok(),
        r => r.is_ok(),
    }
}

fn recv(rx: &std::sync::mpsc::Receiver<Part>) -> Part {
    let p = match rx.try_recv() {
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            let p = cpu::blocking(|| rx.recv()).ok();
            cpu::run();
            p
        }
        r => r.ok(),
    };
    p.expect("a scan worker ended early")
}

/// Threads helping long reads now, all reads together (this bounds what is
/// read ahead; `cpu` bounds how many of them run).
static HELPERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Free something big on another thread (here, if there is none to be had).
fn free<T: Send + 'static>(big: T) {
    let _ = threads::detached(std::thread::Builder::new().name("free".into()), move || drop(big));
}

/// This read's share of them, given back on drop.
struct Helpers(usize);

impl Helpers {
    /// Run `run` on this thread and each helper; back when all are done.
    fn with(&self, run: &(dyn Fn() + Sync)) {
        let (shares, stop_by, due, tally) = (cpu::shares(), cpu::stopper(), cpu::due(), cpu::tally());
        std::thread::scope(|s| {
            // Leaving here waits for the helpers, who may need the slot.
            let _pause = cpu::PauseOnDrop;
            for _ in 0..self.0 {
                // (A thread that cannot be started: the others do its part.)
                let help = threads::helper(s, || {
                    let _cpu = shares.then(cpu::Share::join);
                    let _stop = cpu::stop_by(stop_by.clone());
                    let _tally = cpu::tally_by(tally.clone());
                    let _due = cpu::due_by(due);
                    run()
                });
                if help.is_err() {
                    break;
                }
            }
            run();
        });
    }

    fn take(limit: usize) -> Helpers {
        let mut got = 0;
        let _ = HELPERS.try_update(AtOrd::AcqRel, AtOrd::Acquire, |used| {
            got = limit.saturating_sub(used);
            Some(used + got)
        });
        Helpers(got)
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        HELPERS.fetch_sub(self.0, AtOrd::AcqRel);
    }
}

/// Rows copied end to end, with where each key and value ends.
#[derive(Default)]
struct Rows {
    bytes: Vec<u8>,
    ends: Vec<(usize, usize)>,
}

impl Rows {
    fn push(&mut self, k: &[u8], v: &[u8]) {
        self.bytes.extend_from_slice(k);
        let key = self.bytes.len();
        self.bytes.extend_from_slice(v);
        self.ends.push((key, self.bytes.len()));
    }

    fn each(&self, f: &mut impl FnMut(&[u8], &[u8]) -> bool) -> bool {
        let mut at = 0;
        self.ends.iter().all(|&(key, end)| {
            let row = (&self.bytes[at..key], &self.bytes[key..end]);
            at = end;
            f(row.0, row.1)
        })
    }
}

enum Part {
    Rows(Rows),
    Last(Rows),
    Panic(Box<dyn std::any::Any + Send>),
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    /// Where a long range is cut, as the walk over the keys of all its blocks
    /// says it; and the files of a view are told apart from those of the next.
    #[test]
    fn cuts_are_where_a_walk_over_the_blocks_puts_them() {
        let dir = std::env::temp_dir().join(format!("nadb-cuts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options { mem_limit: 64 << 10, table_size: 48 << 10, ..Default::default() }).unwrap();
        let mut x = 7u64;
        let mut roll = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let (mut long, mut before) = (0, s.view(0).unwrap().pins());
        for ver in 1..=60u64 {
            for _ in 0..120 {
                let k = roll(4000);
                s.write(format!("k{k:04}").into_bytes(), ver, Some((0..300).map(|_| roll(256) as u8).collect()));
            }
            s.set_applied(ver);
            let same = Arc::as_ptr(&s.view(ver).unwrap().l0) as usize;
            s.schedule();
            s.run_jobs_now().unwrap();
            let v = s.view(ver).unwrap();
            let pins = v.pins();
            let all: Vec<_> = v.l0.iter().chain(v.levels.iter().flatten()).collect();
            assert!(pins.0.len() == all.len() && pins.0.iter().zip(&all).all(|(p, t)| std::ptr::eq(p.as_ptr(), Arc::as_ptr(&t.unlinked))), "{ver}");
            assert!(Arc::ptr_eq(&pins.0, &v.pins().0));
            assert!(same == Arc::as_ptr(&v.l0) as usize || !Arc::ptr_eq(&pins.0, &before.0));
            before = pins;
            for _ in 0..60 {
                let (from, n, blocks) = (roll(4100), [1, 30, 900, 5000][roll(4) as usize], [1, 2, 3, 7, 40][roll(5) as usize]);
                let (lo, hi) = (format!("k{from:04}").into_bytes(), format!("k{:04}", (from + roll(n)).min(9999)).into_bytes());
                let runs = v.l0.iter().map(std::slice::from_ref).chain(v.levels.iter().map(|l| &l[..]));
                let walk = |r: &[Arc<Table>]| r.iter().flat_map(|t| (0..).map_while(move |i| t.blocks_in(b"", b"~").contains(&i).then(|| t.first_of(i).to_vec()))).filter(|k| *k > lo && *k < hi).step_by(blocks).skip(1).collect::<Vec<_>>();
                let want = runs.map(walk).max_by_key(|c| c.len()).unwrap_or_default();
                assert_eq!(v.cuts(&lo, &hi, blocks), want, "{from} {blocks} at {ver}");
                long += usize::from(want.len() > 3);
            }
        }
        assert!(long > 100 && s.stats().tables > 20, "{long} {:?}", s.stats());
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A read with a bound in bytes (cpu::within) ends before it unpacks or
    /// copies a value too large for that, wherever it lies.
    #[test]
    fn a_bounded_read_leaves_a_large_value_alone() {
        let dir = std::env::temp_dir().join(format!("nadb-bounded-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options { mem_limit: 1, ..Default::default() }).unwrap();
        let mut x = 7u64;
        let mut noise = |n: usize| (0..n).map(|_| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (x >> 33) as u8 }).collect::<Vec<u8>>();
        for i in 0..100 {
            s.write(format!("a{i:03}").into_bytes(), 1, Some(noise(1000)));
        }
        s.write(b"b".to_vec(), 1, Some(noise(6 << 20)));
        s.write(b"c".to_vec(), 1, Some(vec![0; 6 << 20])); // (small on disk)
        s.set_applied(1);
        let fits = |v: &View, bytes: usize, work: &dyn Fn(&View)| {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cpu::within(512, bytes, || work(v))));
            r.map_err(|p| assert_eq!(p.downcast_ref::<&str>(), Some(&cpu::TOO_LONG))).is_ok()
        };
        for place in ["in memory", "in a table", "in the block cache"] {
            if place == "in a table" {
                s.run_jobs_now().unwrap();
                assert!(s.stats().tables > 0, "{:?}", s.stats());
            }
            let v = s.view(1).unwrap();
            for k in [&b"b"[..], b"c"] {
                let end = [k, b"x"].concat();
                let reads: [(&str, &dyn Fn(&View)); 5] = [
                    ("get", &|v| drop(v.get(k))),
                    ("get_sorted", &|v| drop(v.get_sorted(&[k], usize::MAX))),
                    ("scan", &|v| drop(v.scan(k, &end, 10))),
                    ("scan_rev", &|v| drop(v.scan_rev(k, &end, 10))),
                    ("visit", &|v| v.visit(k, &end, |_, _| true)),
                ];
                for (name, read) in reads {
                    assert!(!fits(&v, 4 << 20, read), "{name} of {k:?} {place}");
                }
            }
            // (Not up to the large one: a merge has the row after the last in hand.)
            assert!(fits(&v, 4 << 20, &|v| assert_eq!(v.scan(b"a", b"a050", 500).len(), 50)), "{place}");
            // (And the bound ends with it.)
            assert_eq!(v.get(b"b").map(|v| v.len()), Some(6 << 20));
            assert!(v.get(b"c").is_some());
        }
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    /// What the store reads in place is what a view and a merge of all read:
    /// at every version, over memtables, level 0 and a level below.
    #[test]
    fn a_read_in_place_gives_what_a_view_gives() {
        let dir = std::env::temp_dir().join(format!("nadb-in-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options::default()).unwrap();
        s.pin(0).unwrap();
        let mut x = 7u64;
        let mut roll = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        for ver in 1..=400 {
            for _ in 0..5 {
                let n = roll(300);
                s.write(format!("k{n:03}").into_bytes(), ver, (roll(4) > 0).then(|| vec![ver as u8; 9]));
            }
            s.set_applied(ver);
            if ver % 90 == 0 {
                s.force_flush = true;
                s.schedule();
                s.run_jobs_now().unwrap();
            }
        }
        assert!(s.stats().tables > 0 && !s.mem.is_empty());
        let mut quiet = 0;
        for _ in 0..4000 {
            let (from, n, at, limit) = (roll(300), roll(40), roll(401), [1, 2, 7, usize::MAX][roll(4) as usize]);
            let (lo, hi) = (format!("k{from:03}").into_bytes(), format!("k{:03}", from + n).into_bytes());
            let whole: Vec<_> = s.scan(&lo, Some(&hi), at, limit).unwrap().into_iter().map(|(k, _, v)| (k, v)).collect();
            assert_eq!(s.rows(&lo, &hi, at, limit).unwrap(), whole);
            assert_eq!(s.scan_page(&lo, &hi, at, limit, usize::MAX).unwrap(), s.view(at).unwrap().scan_page(&lo, &hi, limit, usize::MAX));
            assert_eq!(s.scan_page(&lo, &hi, at, limit, usize::MAX).unwrap().0, whole);
            assert_eq!(s.get(&lo, at).unwrap().map(|x| x.1), s.view(at).unwrap().get(&lo));
            // What is said not to be written since is as it was.
            for (end, there) in [(None, [&lo[..], &[0]].concat()), (Some(&hi[..]), hi.clone())] {
                if s.unwritten(&lo, end, at) {
                    quiet += 1;
                    assert_eq!(s.scan(&lo, Some(&there), at, usize::MAX).unwrap(), s.scan(&lo, Some(&there), 400, usize::MAX).unwrap());
                } else {
                    let after = s.mem.iter().any(|r| r.key >= lo && r.key < there && r.ver > at);
                    assert!(after || at < s.checkpoint(), "{from} {n} {at}");
                }
            }
        }
        assert!(quiet > 100 && s.scan_page(b"a", b"z", 401, 1, 9).is_err());
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    /// `at_least` never says more than there is, and little less.
    #[test]
    fn at_least_so_many_records() {
        let dir = std::env::temp_dir().join(format!("nadb-at-least-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options { mem_limit: 1, ..Default::default() }).unwrap();
        for i in 0..9000 {
            s.write(format!("k{i:05}").into_bytes(), 1, Some(format!("{i:0100}").into_bytes()));
        }
        s.set_applied(1);
        for place in ["in memory", "in a table"] {
            if place == "in a table" {
                s.run_jobs_now().unwrap();
                assert!(s.stats().tables > 0);
            }
            let v = s.view(1).unwrap();
            for (from, n) in [(0, 9000), (10, 1), (3000, 300), (3000, 1500), (4001, 4000), (9500, 5)] {
                let there = (from + n).min(9000usize).saturating_sub(from);
                let said = v.at_least(format!("k{from:05}").as_bytes(), format!("k{:05}", from + n).as_bytes(), 20_000);
                assert!(said <= there && said + 400 >= there, "{said} of {there} from {from} {place}");
            }
            // (Counted no further than asked.)
            assert!((1000..9000).contains(&v.at_least(b"k", b"l", 1000)) || place == "in a table");
            // Of the bytes: nearly all of a large range, nothing of one row.
            assert!(v.inside(b"k", b"l") <= v.about(b"k", b"l") && v.inside(b"k", b"l") * 10 > v.about(b"k", b"l") * 8, "{place}");
            assert_eq!(v.inside(b"k00000", b"k00001"), 0, "{place}");
        }
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A visit with no time left still gets on by a key each time, among
    /// deleted rows too, and all of them together see what one visit sees.
    #[test]
    fn a_visit_stops_for_the_time_among_deleted_rows_and_goes_on() {
        let dir = std::env::temp_dir().join(format!("nadb-until-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options { mem_limit: 16 << 10, history: 1000, ..Default::default() }).unwrap();
        for ver in 1..=6u64 {
            for k in 0..400u32 {
                let gone = ver > 3 && (50..350).contains(&k) && k % 97 != 0;
                s.write(format!("k{k:03}").into_bytes(), ver, (!gone).then(|| vec![ver as u8; 100]));
            }
            s.set_applied(ver);
            if ver < 6 {
                s.run_jobs_now().unwrap();
            }
        }
        let v = s.view(6).unwrap();
        let (mut whole, mut parts) = (Vec::new(), Vec::new());
        v.visit(b"a", b"z", |k, x| { whole.push((k.to_vec(), x.to_vec())); true });
        let (mut from, mut steps, over) = (b"a".to_vec(), 0, std::time::Instant::now());
        while let Some(to) = v.visit_until(&from, b"z", Some(over), |k, x| { parts.push((k.to_vec(), x.to_vec())); true }) {
            assert!(to > from, "it stays at {to:?}");
            (from, steps) = (to, steps + 1);
        }
        assert!(whole.len() == 103 && parts == whole, "{} and {} rows", whole.len(), parts.len());
        assert!(steps > 300, "{steps} steps: it did not stop among the deleted rows");
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    /// No helper is at work. (Tests that run beside this one have some now and
    /// then: one that is never given back stays.)
    fn all_given_back() {
        let from = std::time::Instant::now();
        while HELPERS.load(AtOrd::Acquire) != 0 {
            assert!(from.elapsed() < std::time::Duration::from_secs(60), "{} helpers are never given back", HELPERS.load(AtOrd::Acquire));
            std::thread::yield_now();
        }
    }

    /// Read by several threads: the same rows in the same order as one,
    /// at old versions, with deletes and unflushed writes, and stopping.
    #[test]
    fn threads_give_what_one_reader_gives() {
        let dir = std::env::temp_dir().join(format!("nadb-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options { mem_limit: 64 << 10, history: 1000, table_size: 200 << 10, ..Default::default() }).unwrap();
        let mut x = 9u64;
        for ver in 1..=60u64 {
            for _ in 0..200 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let k = format!("k{:05}", (x >> 33) % 4000).into_bytes();
                s.write(k, ver, ((x >> 20) % 5 > 0).then(|| vec![(x >> 40) as u8; (x >> 50) as usize % 400]));
            }
            // One key's versions fill several blocks.
            s.write(b"k02000".to_vec(), ver, Some(vec![ver as u8; 3000]));
            s.set_applied(ver);
            if ver < 58 {
                s.run_jobs_now().unwrap();
            }
        }
        assert!(s.stats().mem_bytes > 0 && s.stats().tables > 1, "{:?}", s.stats());
        let keep = |v: &[u8]| v.first().is_some_and(|b| b % 3 == 0);
        for at in [60, 41, 7] {
            let v = s.view(at).unwrap();
            // Many look-ups in rising order find what one each finds: keys
            // near each other, far apart, twice, missing, before and past all.
            for step in [1, 2, 7, 61, 1900] {
                let mut keys: Vec<Vec<u8>> = (0..4100).step_by(step).flat_map(|k| [format!("k{k:05}"), format!("k{k:05}x")]).map(String::into_bytes).collect();
                keys.extend([b"a".to_vec(), b"k02000".to_vec(), b"k02000".to_vec(), b"z".to_vec()]);
                keys.sort();
                let keys: Vec<&[u8]> = keys.iter().map(|k| &k[..]).collect();
                let want: Vec<_> = keys.iter().map(|k| Some(v.get(k))).collect();
                assert!(v.get_sorted(&keys, usize::MAX) == want, "at {at} step {step}");
                assert!(v.get_part(&keys, usize::MAX, &AtomicUsize::new(0)) == want, "at {at} step {step}, one thread");
                let some = v.get_sorted(&keys, 5000);
                assert!(some.iter().zip(&want).all(|(s, w)| s.is_none() || s == w) && (step > 7 || some.contains(&None)));
            }
            // Short ranges, and the first rows of long ones.
            let all: Vec<_> = v.clone().range(b"a", Some(b"z")).collect();
            for from in (0..4100).step_by(3) {
                let lo = format!("k{from:05}").into_bytes();
                for (len, limit, bytes) in [(1, 9, 9000), (2, 1, 9000), (20, 7, 9000), (20, 100, 300), (400, 2, 9000), (400, 1000, 9000)] {
                    let hi = format!("k{:05}", from + len).into_bytes();
                    let mut held = 0;
                    let mut want: Vec<_> = Vec::new();
                    let mut more = false;
                    for (k, x) in all.iter().filter(|(k, _)| *k >= lo && *k < hi) {
                        held += k.len() + x.len();
                        want.push((k.clone(), x.clone()));
                        more = want.len() >= limit || held >= bytes;
                        if more {
                            break;
                        }
                    }
                    assert!(v.scan_page(&lo, &hi, limit, bytes) == (want, more), "at {at} from {from} len {len} limit {limit}");
                }
            }
            for (lo, hi) in [("a", "z"), ("k00500", "k03210"), ("k01000", "k01000"), ("x", "z")] {
                let (lo, hi) = (lo.as_bytes(), hi.as_bytes());
                let want: Vec<_> = v.scan(lo, hi, usize::MAX).into_iter().filter(|(_, v)| keep(v)).collect();
                for threads in [0, 1, 2, 3, 7] {
                    for stop in [usize::MAX, 1, 90] {
                        let mut got = Vec::new();
                        v.visit_with(lo, hi, &keep, |k, v| { got.push((k.to_vec(), v.to_vec())); got.len() < stop }, threads, 2);
                        assert!(got == want[..want.len().min(stop)], "at {at} threads {threads} stop {stop}");
                    }
                    // Every row once, each with a place that gives the order.
                    let got = std::sync::Mutex::new(Vec::new());
                    let done = v.parallel_with(lo, hi, &|rows| {
                        let (mut mine, mut last) = (Vec::new(), 0);
                        rows(&mut |at, k, x| {
                            assert!(at > last);
                            last = at;
                            mine.push((at, k.to_vec(), x.to_vec()));
                            true
                        });
                        got.lock().unwrap().extend(mine);
                    }, threads, 2);
                    let mut got = got.into_inner().unwrap();
                    got.sort();
                    let all = v.scan(lo, hi, usize::MAX);
                    assert!(done || all.len() < 900, "{} rows", all.len());
                    assert!(got.into_iter().map(|(_, k, x)| (k, x)).eq(if done { all } else { Vec::new() }));
                    assert_eq!(v.count_range(lo, hi), v.scan(lo, hi, usize::MAX).len());
                }
            }
        }
        // A worker's panic arrives with its message, and its share is returned.
        let v = s.view(60).unwrap();
        let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.visit_with(b"a", b"z", &|_| panic!("block checksum mismatch"), |_, _| true, 3, 2))).unwrap_err();
        assert_eq!(p.downcast_ref::<&str>(), Some(&"block checksum mismatch"));
        let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.parallel_with(b"a", b"z", &|rows| rows(&mut |_, k, _| k < b"k03" || panic!("block checksum mismatch")), 3, 2))).unwrap_err();
        assert_eq!(p.downcast_ref::<&str>(), Some(&"block checksum mismatch"));
        // A read that nobody waits for any more ends, on every thread it has;
        // the next one of the same thread does not.
        let stop = cpu::Stop::default();
        {
            let _told = cpu::stop_by(Some(stop.clone()));
            let n = std::sync::atomic::AtomicUsize::new(0);
            for threads in [1, 3] {
                stop.store(false, AtOrd::Relaxed);
                let left = |v: &[u8]| {
                    if n.fetch_add(1, AtOrd::Relaxed) == 20 {
                        stop.store(true, AtOrd::Relaxed);
                    }
                    keep(v)
                };
                n.store(0, AtOrd::Relaxed);
                let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.visit_with(b"a", b"z", &left, |_, _| true, threads, 2))).unwrap_err();
                assert_eq!(p.downcast_ref::<&str>(), Some(&cpu::STOPPED));
            }
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.parallel_with(b"a", b"z", &|rows| rows(&mut |_, _, _| true), 3, 2))).is_err());
        }
        // What it reads counts for its statement, on every thread it has, and
        // for nobody afterwards.
        let visited = |read: &dyn Fn()| {
            let t = std::sync::Arc::new(cpu::Tally::default());
            {
                let _tally = cpu::tally_by(Some(t.clone()));
                read();
            }
            read();
            t.visited.load(AtOrd::Relaxed)
        };
        // (Each part of the range begins with a search of its own.)
        let alone = visited(&|| {
            v.visit_with(b"a", b"z", &keep, |_, _| true, 1, 2);
        });
        assert!(alone > 10, "{alone}");
        for threads in [2, 3] {
            let one = visited(&|| {
                v.visit_with(b"a", b"z", &keep, |_, _| true, threads, 2);
            });
            let other = visited(&|| {
                v.parallel_with(b"a", b"z", &|rows| rows(&mut |_, _, _| true), threads, 2);
            });
            assert!((alone..alone * 4).contains(&one) && (alone..alone * 4).contains(&other), "{alone} blocks alone, {one} and {other} on {threads} threads");
        }
        assert!(v.get(b"a").is_none());
        all_given_back();
        // Reads that share the CPU: right rows, never more threads at work
        // than there are slots, whatever the readers do (stop, panic, read
        // again inside a read), and nobody is left waiting.
        let want: Vec<_> = v.scan(b"a", b"z", usize::MAX).into_iter().filter(|(_, v)| keep(v)).collect();
        let (now, peak) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        let counted = |v: &[u8]| {
            peak.fetch_max(now.fetch_add(1, AtOrd::SeqCst) + 1, AtOrd::SeqCst);
            let k = keep(v);
            now.fetch_sub(1, AtOrd::SeqCst);
            k
        };
        std::thread::scope(|s| {
            for r in 0..12 {
                let (v, want, counted) = (&v, &want, &counted);
                s.spawn(move || {
                    let _cpu = cpu::Share::join();
                    for round in 0..6 {
                        let (mut got, stop) = (Vec::new(), if (r + round) % 3 == 0 { 40 } else { usize::MAX });
                        v.visit_with(b"a", b"z", counted, |k, x| {
                            if got.len() == 20 {
                                let mut inner = 0;
                                v.visit_with(b"k01", b"k02", counted, |_, _| { inner += 1; true }, 64, 2);
                                assert!(inner > 0);
                            }
                            got.push((k.to_vec(), x.to_vec()));
                            got.len() < stop
                        }, 64, 2);
                        assert!(got == want[..want.len().min(stop)]);
                        let hit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| v.visit_with(b"a", b"z", counted, |_, _| std::panic::resume_unwind(Box::new(1)), 64, 2)));
                        assert!(hit.is_err());
                        let n = std::sync::atomic::AtomicUsize::new(0);
                        v.parallel_with(b"a", b"z", &|rows| rows(&mut |_, _, x| { n.fetch_add(counted(x) as usize, AtOrd::Relaxed); true }), 64, 2);
                        assert_eq!(n.into_inner(), want.len());
                    }
                });
            }
        });
        // (The first rows of a read, before it counts as long, are outside.)
        assert!(peak.load(AtOrd::SeqCst) >= 1);
        all_given_back();
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// One committed version being prepared away from the event loop. No
/// reader, snapshot or flush can get at its new records. A job can be
/// finished only once, and the store accepts only its own current ticket.
pub struct Stage {
    ticket: Arc<()>,
    mem: Mem,
    version: Version,
}

/// A completely built root. Only Stage::build can produce one.
pub struct Prepared(Stage);

impl Stage {
    /// Consume a stream of distinct keys in ascending order. Even a
    /// partially decoded entry cannot escape if the decoder fails.
    pub fn build<E>(mut self, feed: impl FnOnce(&mut dyn FnMut(Vec<u8>, Option<Vec<u8>>)) -> Result<(), E>) -> Result<Prepared, E> {
        let mut merge = mem::Merge::new(&self.mem);
        feed(&mut |key, val| merge.write(Rec { key, ver: self.version, val }))?;
        self.mem = merge.finish();
        Ok(Prepared(self))
    }
}

pub struct Store {
    staging: Option<Arc<()>>,
    dir: PathBuf,
    opts: Options,
    mem: Mem,
    imm: Option<Mem>,
    /// Level 0, newest first.
    l0: Arc<Vec<Arc<Table>>>,
    /// Levels 1.. (index 0 = level 1), each sorted by key, ranges disjoint.
    levels: Arc<Vec<Vec<Arc<Table>>>>,
    /// Per level (index = level): where the last compaction out of it ended,
    /// so each level is compacted round the whole key space in turn.
    cursor: Vec<Vec<u8>>,
    checkpoint: Version,
    applied: Version,
    horizon: Version,
    /// Next table file number; shared with compaction jobs, which may write several.
    next_file: Arc<AtomicU64>,
    gen: u64,
    flushing: bool,
    compacting: bool,
    /// Flushes since level 0 last went down, and calls of `tidy` since the
    /// last flush.
    flushes: usize,
    quiet: u32,
    pending: Vec<Job>,
    /// MANIFEST versions: each new one gets the next number; the newest written wins.
    manifest_seq: u64,
    manifest_written: Arc<Mutex<u64>>,
    /// (MANIFEST seq, checkpoint it records), for versions not known durable yet.
    manifest_ckpts: Vec<(u64, Version, u64)>,
    /// Manifest jobs handed out and not yet finished. A job whose manifest
    /// a newer one already made durable still deletes its replaced tables
    /// afterwards, so the store is busy until every job is back (review of
    /// a493cb1: a snapshot install could otherwise swap the directory while
    /// an old job still unlinks table ids in it).
    manifest_jobs: usize,
    /// The state changed while a manifest job was out: one more is queued
    /// when it returns, with every table deleted meanwhile. At most one
    /// manifest job is ever out, so their memory is bounded (review of
    /// a493cb1).
    manifest_dirty: bool,
    deferred_deletes: Vec<(u64, Marker)>,
    retired: Vec<(u64, Marker)>,
    /// Checkpoint of the newest MANIFEST known to be durable.
    durable_ckpt: Version,
    /// `next_file` in the newest MANIFEST that is on the disk.
    durable_number: u64,
    /// There are tables aside (`ASIDE`).
    aside: bool,
    /// Versions a reader needs kept (a snapshot being sent): the GC horizon
    /// does not pass the lowest. Count per version.
    pins: BTreeMap<Version, usize>,
    /// Freeze the memtable on the next schedule whatever its size.
    force_flush: bool,
    gets: AtomicU64,
    /// Highest version written; above `applied` while a change is under way.
    written: Version,
    /// (Shared with the views. A rollback starts a new one: what was seen
    /// then may never have been.)
    gaps: Arc<gaps::Gaps>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub applied: Version,
    pub checkpoint: Version,
    pub horizon: Version,
    pub tables: usize,
    pub table_bytes: u64,
    pub mem_bytes: usize,
    /// Tables per level, level 0 first.
    pub level_tables: Vec<usize>,
    /// Point reads served (`get`) since start.
    pub gets: u64,
    /// Blocks read from table files since start (all stores in the process).
    pub blocks_read: u64,
}

impl Store {
    pub fn open(dir: &Path, opts: Options) -> io::Result<Store> {
        disk::create_dir_all(dir)?;
        disk::sync_parent(dir)?;
        // After a kill the names here may be in the kernel's memory only: the
        // MANIFEST must be on the disk before tables it no longer names go.
        disk::sync_dir(dir)?;
        let mut s = Store {
            dir: dir.to_path_buf(),
            opts,
            mem: Mem::default(),
            imm: None,
            l0: Arc::default(),
            levels: Arc::default(),
            cursor: vec![Vec::new(); MAX_LEVELS],
            checkpoint: 0,
            applied: 0,
            horizon: 0,
            next_file: Arc::new(AtomicU64::new(1)),
            gen: 0,
            flushing: false,
            compacting: false,
            flushes: 0,
            quiet: 0,
            pending: Vec::new(),
            manifest_seq: 0,
            manifest_written: Arc::new(Mutex::new(0)),
            manifest_ckpts: Vec::new(),
            manifest_jobs: 0,
            manifest_dirty: false,
            deferred_deletes: Vec::new(),
            retired: Vec::new(),
            durable_ckpt: 0,
            durable_number: 0,
            aside: false,
            pins: BTreeMap::new(),
            force_flush: false,
            gets: AtomicU64::new(0),
            written: 0,
            staging: None,
            gaps: Default::default(),
        };
        match read_manifest(&dir.into(), s.opts.order)? {
            Some(m) => {
                (s.checkpoint, s.horizon, s.l0) = (m.checkpoint, m.horizon, Arc::new(m.l0));
                s.next_file.store(m.next_file, AtOrd::SeqCst);
                s.levels = Arc::new(m.levels);
            }
            // (New: it says at once what order its keys are in.)
            None => s.write_manifest()?,
        }
        let named: Vec<u64> = s.l0.iter().chain(s.levels.iter().flatten()).map(|t| t.id).collect();
        // (What is beside a table that is gone goes too.)
        let beside: Vec<String> = s.all_tables().flat_map(|t| [apart::name(t.id), slim::name(t.id)]).collect();
        // A table the manifest does not name is a leftover of a crash (it was
        // written, and the manifest was not yet; the log has its rows). But
        // if it is the manifest that is wrong, it may be all there is: it
        // goes aside, until a later checkpoint is on the disk.
        let mut aside = Vec::new();
        // (Not there any more is as good as removed.)
        let gone = |r: io::Result<()>| if r.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) { Ok(()) } else { r };
        for ent in fs::read_dir(dir)? {
            let name = ent?.file_name().to_string_lossy().into_owned();
            if name.ends_with(".tmp") {
                gone(disk::remove_file(&dir.join(&name)))?; // (never finished)
            } else if name.ends_with(apart::ENDING) && !beside.contains(&name) {
                gone(disk::remove_file(&dir.join(&name)))?;
            } else if name.strip_suffix(".sst").and_then(|n| n.parse::<u64>().ok()).is_some_and(|id| !named.contains(&id)) {
                aside.push(name);
            }
        }
        s.aside = dir.join(ASIDE).exists() || !aside.is_empty();
        if !aside.is_empty() {
            disk::create_dir_all(&dir.join(ASIDE))?;
            disk::sync_dir(dir)?;
            for name in &aside {
                let to = (1..).map(|n| dir.join(ASIDE).join(if n == 1 { name.clone() } else { format!("{name}.{n}") })).find(|p| !p.exists()).unwrap();
                disk::rename(&dir.join(name), &to)?;
            }
            eprintln!("nadb: tables that the MANIFEST does not name (left by a crash), put in {} until the next checkpoint: {}", dir.join(ASIDE).display(), aside.join(", "));
        }
        s.applied = s.checkpoint;
        (s.durable_ckpt, s.durable_number) = (s.checkpoint, s.next_file.load(AtOrd::SeqCst));
        Ok(s)
    }

    fn manifest_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        let next = self.next_file.load(AtOrd::SeqCst);
        for v in [MANIFEST_MAGIC, u64::from(self.opts.order), self.checkpoint, self.horizon, next, 1 + self.levels.len() as u64] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for lv in std::iter::once(&*self.l0).chain(self.levels.iter()) {
            b.extend_from_slice(&(lv.len() as u64).to_le_bytes());
            for t in lv {
                b.extend_from_slice(&t.id.to_le_bytes());
            }
        }
        let sum = fnv64(&b);
        b.extend_from_slice(&sum.to_le_bytes());
        b
    }

    /// Write the MANIFEST now (open and rollback: rare, and must be durable before returning).
    fn write_manifest(&mut self) -> io::Result<()> {
        self.manifest_seq += 1;
        install_manifest(&self.dir, self.manifest_seq, &self.manifest_bytes(), &[], &self.manifest_written)?;
        self.manifest_ckpts.clear();
        (self.durable_ckpt, self.durable_number) = (self.checkpoint, self.next_file.load(AtOrd::SeqCst));
        Ok(())
    }

    /// Queue a MANIFEST write as a background job; `delete` are table files
    /// to remove once it (or a newer one) is durable.
    fn queue_manifest(&mut self, delete: Vec<(u64, Marker)>) {
        if self.manifest_jobs > 0 {
            self.manifest_dirty = true;
            self.deferred_deletes.extend(delete);
            return;
        }
        self.manifest_seq += 1;
        // (No other thread takes numbers between the two but for tables that
        // this MANIFEST does not name: then the lower one is the right one.)
        self.manifest_ckpts.push((self.manifest_seq, self.checkpoint, self.next_file.load(AtOrd::SeqCst)));
        self.manifest_jobs += 1;
        let aside = self.aside && self.checkpoint > self.durable_ckpt;
        self.aside &= !aside;
        self.pending.push(Job::Manifest { seq: self.manifest_seq, bytes: self.manifest_bytes(), delete, aside, written: self.manifest_written.clone() });
    }

    /// The tables for `apart::work_out`, the lowest levels first: they are
    /// rewritten last.
    pub fn without_parts(&self) -> Vec<std::sync::Weak<Table>> {
        self.levels.iter().rev().flatten().chain(self.l0.iter()).filter(|t| !t.parts_known()).map(Arc::downgrade).collect()
    }

    /// The tables for `slim::start`, the lowest levels first.
    pub fn without_slim(&self) -> Vec<std::sync::Weak<Table>> {
        self.levels.iter().rev().flatten().chain(self.l0.iter()).filter(|t| !t.slim_known()).map(Arc::downgrade).collect()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
    /// Highest log index whose effects are in the engine.
    pub fn applied(&self) -> Version {
        self.applied
    }
    /// Highest log index durable in table files; replay the log above it after a restart.
    pub fn checkpoint(&self) -> Version {
        self.checkpoint
    }
    /// Reads below this version may miss collected history.
    /// Highest log index whose state is durable in table files *and* named by
    /// a durable MANIFEST: the log up to here may be dropped.
    pub fn durable_checkpoint(&self) -> Version {
        self.durable_ckpt
    }
    /// The number (`Whole`) of what is on the disk by now.
    pub fn durable_number(&self) -> u64 {
        self.durable_number
    }
    /// Keep every version at or above `at` readable until `unpin`.
    pub fn pin(&mut self, at: Version) -> Result<(), TooOld> {
        if at < self.horizon {
            return Err(TooOld { horizon: self.horizon });
        }
        *self.pins.entry(at).or_default() += 1;
        Ok(())
    }
    pub fn unpin(&mut self, at: Version) {
        if let Some(n) = self.pins.get_mut(&at) {
            *n -= 1;
            if *n == 0 {
                self.pins.remove(&at);
            }
        }
    }
    /// Background jobs handed out and not yet finished (a store must be idle
    /// before its directory is replaced). A flush not handed out does not count.
    pub fn busy(&self) -> bool {
        self.flushing || self.compacting || self.manifest_jobs > 0 || self.manifest_dirty || !self.manifest_ckpts.is_empty()
    }
    pub fn horizon(&self) -> Version {
        self.horizon
    }

    /// Writes are outrunning flushes: a flush is pending and the live
    /// memtable is already well past its limit. Callers that can wait (the
    /// Peacekeeper starting a new statement) should, so memory stays bounded.
    pub fn backlogged(&self) -> bool {
        self.imm.is_some() && self.mem.bytes() >= 4 * self.opts.mem_limit
    }

    pub fn stats(&self) -> Stats {
        Stats {
            applied: self.applied,
            checkpoint: self.checkpoint,
            horizon: self.horizon,
            tables: self.all_tables().count(),
            table_bytes: self.all_tables().map(|t| t.size).sum(),
            mem_bytes: self.mem.bytes() + self.imm.as_ref().map_or(0, |m| m.bytes()),
            level_tables: std::iter::once(self.l0.len()).chain(self.levels.iter().map(|l| l.len())).collect(),
            gets: self.gets.load(AtOrd::Relaxed),
            blocks_read: BLOCKS_READ.load(AtOrd::Relaxed),
        }
    }

    fn all_tables(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.l0.iter().chain(self.levels.iter().flatten())
    }

    /// Record a change at `ver` (None = delete). `ver` must be above `applied`.
    pub fn write(&mut self, key: Vec<u8>, ver: Version, val: Option<Vec<u8>>) {
        assert!(self.staging.is_none(), "write during a private merge");
        assert!(ver > self.applied, "nadb-store: write at {} but already applied {}", ver, self.applied);
        self.written = self.written.max(ver);
        if val.is_some() {
            self.gaps.put(&key, ver);
        }
        self.mem.insert(Rec { key, ver, val });
    }

    /// One ordered batch, followed by the usual set_applied. Repack full
    /// chunks only when the new run is large enough to pay for visiting
    /// the old records. Overlapping versions still need insert's replacement
    /// rule. Previous views keep both their original root and gap notes.
    pub fn write_batch(&mut self, ver: Version, changes: BTreeMap<Vec<u8>, Option<Vec<u8>>>) {
        assert!(self.staging.is_none(), "batch during a private merge");
        if changes.len() <= 10_000 || ver <= self.written || self.mem.bytes() / 256 > changes.len() {
            for (key, val) in changes {
                self.write(key, ver, val);
            }
            return;
        }
        assert!(ver > self.applied);
        let mut merge = mem::Merge::new(&self.mem);
        for (key, val) in changes {
            merge.write(Rec { key, ver, val });
        }
        self.mem = merge.finish();
        self.gaps = Default::default();
        self.written = ver;
    }

    /// Hold the active root while the worker builds the next version.
    /// Completing a previous flush may retire its own immutable root.
    pub fn stage(&mut self, version: Version) -> Stage {
        assert!(self.staging.is_none() && version == self.applied + 1 && self.written <= self.applied);
        let ticket = Arc::new(());
        self.staging = Some(ticket.clone());
        Stage { ticket, mem: self.mem.clone(), version }
    }

    /// Discard any private result when taking over a snapshot. A new
    /// store cannot accept the old ticket even if it reuses the index.
    pub fn cancel_stage(&mut self) {
        self.staging = None;
    }

    /// Swap the root, gap state and visible version in one exclusive
    /// operation. The event loop publishes its matching catalog before
    /// it can answer another request or advertise the new index.
    pub fn publish(&mut self, Prepared(stage): Prepared) -> bool {
        if !self.staging.as_ref().is_some_and(|t| Arc::ptr_eq(t, &stage.ticket)) {
            free(stage);
            return false;
        }
        assert_eq!(stage.version, self.applied + 1);
        self.staging = None;
        self.written = stage.version;
        self.gaps = Default::default();
        let old = std::mem::replace(&mut self.mem, stage.mem);
        self.set_applied(stage.version);
        if old.bytes() >= 1 << 20 {
            free(old);
        }
        true
    }

    /// Everything up to `ver` has been written; may schedule a flush or compaction.
    pub fn set_applied(&mut self, ver: Version) {
        assert!(self.staging.is_none(), "passed a private merge");
        assert!(ver >= self.applied, "nadb-store: applied moved backwards");
        self.applied = ver;
        self.schedule();
    }

    /// Load one row of a snapshot taken at `at` into an empty store (a node
    /// catching up from a Peacekeeper's state). Call `finish_load` at the end.
    pub fn load(&mut self, key: Vec<u8>, at: Version, val: Vec<u8>) {
        assert!(self.applied == 0 && at > 0, "nadb-store: load into a store that is in use");
        self.write(key, at, Some(val));
        self.schedule();
    }

    /// Every snapshot row is loaded: make the store durable at `at`
    /// (tables plus MANIFEST, on this thread).
    pub fn finish_load(&mut self, at: Version) -> io::Result<()> {
        self.applied = at;
        // The snapshot holds only the state at `at`: reads further back must
        // say the history is gone, not answer from a state that never had it.
        self.horizon = at;
        self.force_flush = true;
        self.schedule();
        self.run_jobs_now()?;
        if self.checkpoint != at {
            // Nothing was in memory (an empty state): record the checkpoint anyway.
            self.checkpoint = at;
            self.write_manifest()?;
        }
        Ok(())
    }

    fn schedule(&mut self) {
        if self.staging.is_none() && !self.flushing && self.imm.is_none() && (self.mem.bytes() >= self.opts.mem_limit || (self.force_flush && !self.mem.is_empty())) {
            self.force_flush = false;
            let data = std::mem::take(&mut self.mem);
            self.imm = Some(data.clone());
            let id = self.next_file.fetch_add(1, AtOrd::SeqCst);
            self.pending.push(Job::Flush { gen: self.gen, id, data, applied: self.applied });
        }
        if !self.compacting {
            self.pick_compaction();
        }
    }

    fn level_target(&self, lv: usize) -> u64 {
        self.opts.level_base.saturating_mul(10u64.saturating_pow(lv as u32 - 1))
    }

    /// The level most over its budget, if any: level 0 by table count, the
    /// others by bytes. Move a table down without rewriting it when nothing
    /// below overlaps; otherwise hand out one merge job.
    fn pick_compaction(&mut self) {
        loop {
            let mut best: Option<(f64, usize)> = None;
            // (Counted in flushes: `tidy` makes fewer tables of them.)
            let l0 = if self.l0.is_empty() { 0 } else { self.l0.len().max(self.flushes) };
            if l0 > self.opts.max_tables {
                best = Some((l0 as f64 / self.opts.max_tables.max(1) as f64, 0));
            }
            for lv in 1..=self.levels.len() {
                if lv + 1 >= MAX_LEVELS {
                    break;
                }
                let bytes: u64 = self.levels[lv - 1].iter().map(|t| t.size).sum();
                let score = bytes as f64 / self.level_target(lv) as f64;
                if score > 1.0 && best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, lv));
                }
            }
            let Some((_, from)) = best else { return };
            let target = from + 1;
            if self.levels.len() < target {
                Arc::make_mut(&mut self.levels).push(Vec::new());
            }
            // Upper inputs: all of level 0 (its tables overlap each other, and
            // taking all keeps "level 0 is newer than level 1" true), or one
            // table of a deeper level, the next after the level's cursor.
            let upper: Vec<Arc<Table>> = if from == 0 {
                self.flushes = 0;
                self.l0.to_vec()
            } else {
                let lv = &self.levels[from - 1];
                let c = &self.cursor[from];
                let i = lv.iter().position(|t| t.first_key.as_slice() > c.as_slice()).unwrap_or(0);
                vec![lv[i].clone()]
            };
            let lo = upper.iter().map(|t| t.first_key.clone()).min().unwrap();
            let hi = upper.iter().map(|t| t.last_key.clone()).max().unwrap();
            self.cursor[from] = hi.clone();
            let lower: Vec<Arc<Table>> = self.levels[target - 1].iter().filter(|t| t.overlaps(&lo, &hi)).cloned().collect();
            if lower.is_empty() && upper.len() == 1 {
                // Trivial move: the file goes down a level as it is.
                let t = upper[0].clone();
                if from == 0 {
                    self.l0 = Arc::default();
                } else {
                    Arc::make_mut(&mut self.levels)[from - 1].retain(|x| x.id != t.id);
                }
                let dst = &mut Arc::make_mut(&mut self.levels)[target - 1];
                let at = dst.partition_point(|x| x.first_key < t.first_key);
                dst.insert(at, t);
                self.queue_manifest(Vec::new());
                continue;
            }
            let lo = lower.first().map_or(lo.clone(), |t| t.first_key.clone().min(lo.clone()));
            let hi = lower.last().map_or(hi.clone(), |t| t.last_key.clone().max(hi.clone()));
            let bottom = self.levels[target..].iter().flatten().all(|t| !t.overlaps(&lo, &hi));
            let horizon = self.may_forget();
            let mut inputs = upper;
            inputs.extend(lower);
            self.compacting = true;
            self.pending.push(Job::Compact { gen: self.gen, inputs, target, horizon, bottom, ids: self.next_file.clone(), table_size: self.opts.table_size });
            return;
        }
    }

    /// Up to where a compaction may drop old versions.
    fn may_forget(&self) -> Version {
        // Not past the checkpoint: after a power cut the log may end there,
        // and nobody could read a store whose horizon is ahead of it.
        let mut horizon = self.applied.saturating_sub(self.opts.history).min(self.checkpoint);
        if let Some((&low, _)) = self.pins.first_key_value() {
            horizon = horizon.min(low);
        }
        horizon.max(self.horizon)
    }

    /// To be called about once a second. When nothing has been flushed for a
    /// while, the tables of level 0 become one, which stays in level 0: each
    /// of them is one more place to look in for every key. They go down to
    /// level 1 after as many flushes as without it, so that level is not
    /// rewritten more often.
    pub fn tidy(&mut self) {
        self.quiet = self.quiet.saturating_add(1);
        if self.quiet < 3 || self.l0.len() < 2 || self.compacting || self.flushing || self.imm.is_some() {
            return;
        }
        let horizon = self.may_forget();
        self.compacting = true;
        // Not the bottom: a delete hides what is below. One table whatever
        // its size: made in pieces, they would be merged again every second.
        self.pending.push(Job::Compact { gen: self.gen, inputs: self.l0.to_vec(), target: 0, horizon, bottom: false, ids: self.next_file.clone(), table_size: u64::MAX });
    }

    /// Jobs to run in the background; hand each result to `finish`.
    pub fn take_jobs(&mut self) -> Vec<Job> {
        self.take_jobs_upto(Version::MAX)
    }

    /// The same, but a flush with changes above `durable` waits. The tables
    /// must hold only what can never be taken back: after a power cut the
    /// replicated log may go on differently above that, and what the
    /// checkpoint covers is not read from it again.
    pub fn take_jobs_upto(&mut self, durable: Version) -> Vec<Job> {
        let (wait, go): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending).into_iter().partition(|j| matches!(j, Job::Flush { applied, .. } if *applied > durable));
        self.pending = wait;
        self.flushing |= go.iter().any(|j| matches!(j, Job::Flush { .. }));
        go
    }

    pub fn finish(&mut self, done: Done) -> io::Result<()> {
        match done {
            Done::Flushed { gen, id, applied, table } => {
                if gen != self.gen {
                    let _ = apart::remove_table(&self.dir, id);
                    return Ok(());
                }
                if let Some(t) = table? {
                    Arc::make_mut(&mut self.l0).insert(0, Arc::new(t));
                }
                // Freeing a big memtable takes a while: not on the caller's thread.
                if let Some(old) = self.imm.take() {
                    free(old);
                }
                self.flushing = false;
                self.flushes += 1;
                self.quiet = 0;
                self.checkpoint = applied;
                self.queue_manifest(Vec::new());
            }
            Done::Compacted { gen, input_ids, target, horizon, tables } => {
                self.compacting = false;
                // Only flushes (adding to level 0's front) run beside a
                // compaction, so the inputs are all still in place unless a
                // rollback came in between (gen moved).
                let present = |id: &u64| self.all_tables().any(|t| t.id == *id);
                let tables = match tables {
                    Ok(t) => t,
                    Err(e) if gen != self.gen => {
                        let _ = e;
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                };
                if gen != self.gen || input_ids.is_empty() || !input_ids.iter().all(present) || target > self.levels.len() {
                    for t in &tables {
                        let _ = apart::remove_table(&self.dir, t.id);
                    }
                    self.schedule();
                    return Ok(());
                }
                // The inputs leave the levels here, but are freed on another
                // thread: a big table's block index and bloom filter are
                // hundreds of thousands of allocations, and freeing them held
                // a follower's event loop for up to 301 ms in an 8 M-row load.
                let mut gone: Vec<Arc<Table>> = Vec::new();
                let mut take = |v: &mut Vec<Arc<Table>>| {
                    let (out, keep): (Vec<_>, Vec<_>) = std::mem::take(v).into_iter().partition(|t| input_ids.contains(&t.id));
                    gone.extend(out);
                    *v = keep;
                };
                take(Arc::make_mut(&mut self.l0));
                for lv in Arc::make_mut(&mut self.levels) {
                    take(lv);
                }
                self.retired.retain(|(_, m)| m.strong_count() > 0);
                let mut delete = Vec::with_capacity(gone.len());
                for t in &gone {
                    self.retired.push((t.size, Arc::downgrade(&t.unlinked)));
                    delete.push((t.id, Arc::downgrade(&t.unlinked)));
                }
                if !gone.is_empty() {
                    free(gone);
                }
                if target == 0 {
                    // Older than what was flushed meanwhile.
                    Arc::make_mut(&mut self.l0).extend(tables.into_iter().map(Arc::new));
                } else {
                    let dst = &mut Arc::make_mut(&mut self.levels)[target - 1];
                    dst.extend(tables.into_iter().map(Arc::new));
                    dst.sort_by(|a, b| a.first_key.cmp(&b.first_key));
                    assert!(dst.windows(2).all(|t| t[0].last_key < t[1].first_key), "nadb-store: compaction left overlapping tables in level {}", target);
                }
                self.horizon = self.horizon.max(horizon);
                self.queue_manifest(delete);
            }
            Done::Manifest { result } => {
                self.manifest_jobs = self.manifest_jobs.saturating_sub(1);
                result?;
                if self.manifest_dirty {
                    // Newer than everything deferred: written before their
                    // replaced tables are deleted.
                    self.manifest_dirty = false;
                    let delete = std::mem::take(&mut self.deferred_deletes);
                    self.queue_manifest(delete);
                }
                let w = *self.manifest_written.lock().unwrap_or_else(|p| p.into_inner());
                for (seq, ck, number) in &self.manifest_ckpts {
                    if *seq <= w {
                        self.durable_ckpt = self.durable_ckpt.max(*ck);
                        self.durable_number = self.durable_number.max(*number);
                    }
                }
                self.manifest_ckpts.retain(|(seq, ..)| *seq > w);
            }
        }
        self.schedule();
        Ok(())
    }

    /// Count a compacted file once, only after unlink and until its last
    /// handle closes, even if several transactions share the old table.
    pub fn retained(&self) -> (usize, u64) {
        self.retired.iter().filter(|(_, m)| unlinked(m)).fold((0, 0), |(n, bytes), (size, _)| (n + 1, bytes + size))
    }

    /// Run all pending jobs on this thread (tests, shutdown).
    pub fn run_jobs_now(&mut self) -> io::Result<()> {
        loop {
            let jobs = self.take_jobs();
            if jobs.is_empty() {
                return Ok(());
            }
            for j in jobs {
                let d = j.run(&self.dir);
                self.finish(d)?;
            }
        }
    }

    /// Newest value of `key` at or below version `at` (None if absent or deleted).
    pub fn get(&self, key: &[u8], at: Version) -> Result<Option<(Version, Vec<u8>)>, TooOld> {
        if at < self.horizon {
            return Err(TooOld { horizon: self.horizon });
        }
        self.gets.fetch_add(1, AtOrd::Relaxed);
        let probe = |m: &Mem| m.get(key, at).map(|r| (r.ver, r.val.clone()));
        let hit = probe(&self.mem)
            .or_else(|| self.imm.as_ref().and_then(probe))
            .or_else(|| self.l0.iter().find_map(|t| t.get(key, at)))
            .or_else(|| {
                self.levels.iter().find_map(|lv| {
                    let i = lv.partition_point(|t| t.last_key.as_slice() < key);
                    lv.get(i).and_then(|t| t.get(key, at))
                })
            });
        Ok(hit.and_then(|(ver, val)| val.map(|v| (ver, v))))
    }

    /// Keys in [start, end) as of version `at`, newest version of each, deletes skipped.
    pub fn scan(&self, start: &[u8], end: Option<&[u8]>, at: Version, limit: usize) -> Result<Vec<(Vec<u8>, Version, Vec<u8>)>, TooOld> {
        if at < self.horizon {
            return Err(TooOld { horizon: self.horizon });
        }
        // Walk memtables in place: copying their whole range per call cost
        // ~0.4 s per page while a big load had a large memtable (dev restore).
        let mut out = Vec::new();
        let mut decided: Option<Vec<u8>> = None;
        for r in read_merge(std::iter::once(&self.mem).chain(&self.imm), &self.l0, &self.levels, start, at) {
            if end.is_some_and(|e| r.key.as_slice() >= e) || out.len() >= limit {
                break;
            }
            if r.ver > at || decided.as_deref() == Some(&r.key[..]) {
                continue;
            }
            decided = Some(r.key.clone());
            if let Some(v) = r.val {
                out.push((r.key, r.ver, v));
            }
        }
        Ok(out)
    }

    /// Surely nothing in [start, end), or of `start` alone without an end, was
    /// written after version `since`? No table is looked at: all they hold is
    /// at or below the checkpoint. False: not known (also after many records).
    pub fn unwritten(&self, start: &[u8], end: Option<&[u8]>, since: Version) -> bool {
        const MOST: usize = 256;
        self.checkpoint <= since && std::iter::once(&self.mem).chain(&self.imm).all(|m| {
            let (mut n, mut quiet) = (0, true);
            m.walk(start, |r| {
                if end.map_or(r.key.as_slice() != start, |e| r.key.as_slice() >= e) {
                    return false;
                }
                n += 1;
                quiet = r.ver <= since && n <= MOST;
                // (Of one key the newest comes first.)
                quiet && end.is_some()
            });
            quiet
        })
    }

    /// `View::scan_page` of the state at `at`. A few rows are read where
    /// they lie: a view for each holds and lets go every table file.
    pub fn scan_page(&self, start: &[u8], end: &[u8], at: Version, limit: usize, bytes: usize) -> Result<(Vec<(Vec<u8>, Vec<u8>)>, bool), TooOld> {
        if at < self.horizon || at > self.applied {
            return Err(TooOld { horizon: self.horizon });
        }
        let mut wide = false;
        if let Some((page, more)) = self.short(start, end, at, limit, bytes, &mut wide) {
            cpu::rows(page.len() + 1);
            return Ok((page, more));
        }
        Ok(self.view(at)?.long(start, end, limit, bytes, wide))
    }

    /// `scan` without the versions, a few rows likewise.
    pub fn rows(&self, start: &[u8], end: &[u8], at: Version, limit: usize) -> Result<Vec<(Vec<u8>, Vec<u8>)>, TooOld> {
        if at < self.horizon {
            return Err(TooOld { horizon: self.horizon });
        }
        if let Some((page, _)) = self.short(start, end, at, limit, usize::MAX, &mut false) {
            return Ok(page);
        }
        Ok(self.scan(start, Some(end), at, limit)?.into_iter().map(|(k, _, v)| (k, v)).collect())
    }

    fn short(&self, start: &[u8], end: &[u8], at: Version, limit: usize, bytes: usize, wide: &mut bool) -> Option<(Vec<(Vec<u8>, Vec<u8>)>, bool)> {
        short(std::iter::once(&self.mem).chain(&self.imm), &self.l0, &self.levels, at, start, end, limit, bytes, wide)
    }

    /// A frozen copy of the state at `at` that another thread can read while
    /// this store moves on. Nothing is copied: later writes copy the few
    /// memtable chunks they touch, the tables never change. A table file deleted by a later compaction stays
    /// readable through the handle the view holds.
    pub fn view(&self, at: Version) -> Result<View, TooOld> {
        if at < self.horizon || at > self.applied {
            return Err(TooOld { horizon: self.horizon });
        }
        let mems = std::iter::once(&self.mem).chain(&self.imm).cloned().collect();
        if self.written <= self.applied {
            self.gaps.arm(self.applied);
        }
        Ok(View { at, mems, l0: self.l0.clone(), levels: self.levels.clone(), gaps: self.gaps.clone(), _whole: Vec::new() })
    }

    /// Forget every version above `to` (doc 02: failures beyond the durability
    /// guarantee). Jobs already running are discarded when they come back.
    pub fn rollback(&mut self, to: Version) -> io::Result<()> {
        if to <= self.applied {
            self.cancel_stage();
        }
        if to >= self.applied {
            return Ok(());
        }
        if to < self.horizon {
            return Err(io::Error::other(format!("rollback to {} is below the history horizon {}; this node needs a rebuild", to, self.horizon)));
        }
        self.gen += 1;
        self.gaps = Default::default();
        self.written = to;
        // (A MANIFEST job is counted as out until it is back; an older one
        // than the one below writes nothing.)
        self.pending.retain(|j| matches!(j, Job::Manifest { .. }));
        self.flushing = false;
        self.compacting = false;
        // Into a new memtable: views out there keep the old one.
        let (mem, imm) = (std::mem::take(&mut self.mem), self.imm.take());
        for r in imm.iter().chain([&mem]).flat_map(|m| m.iter()).filter(|r| r.ver <= to) {
            self.mem.insert(Arc::unwrap_or_clone(r));
        }
        // Rewrite each table holding versions above `to` without them, in
        // place: a filtered table covers no more keys, so levels stay disjoint.
        let mut removed = Vec::new();
        let mut cut = |dir: &Path, next: &AtomicU64, lv: Vec<Arc<Table>>| -> io::Result<Vec<Arc<Table>>> {
            let mut keep = Vec::new();
            for t in lv {
                if t.max_ver <= to {
                    keep.push(t);
                    continue;
                }
                removed.push(t.id);
                if t.min_ver <= to {
                    let id = next.fetch_add(1, AtOrd::SeqCst);
                    if let Some(nt) = write_table(dir, id, t.merging().filter(|r| r.ver <= to))? {
                        keep.push(Arc::new(nt));
                    }
                }
            }
            Ok(keep)
        };
        self.l0 = Arc::new(cut(&self.dir, &self.next_file, self.l0.to_vec())?);
        let mut levels = Vec::new();
        for lv in self.levels.iter() {
            levels.push(cut(&self.dir, &self.next_file, lv.clone())?);
        }
        self.levels = Arc::new(levels);
        self.checkpoint = self.checkpoint.min(to);
        self.applied = to;
        // (Even if no table changed: the MANIFEST from before is an old one.)
        self.next_file.fetch_add(1, AtOrd::SeqCst);
        self.write_manifest()?;
        for id in removed {
            let _ = apart::remove_table(&self.dir, id);
        }
        Ok(())
    }
}

/// Durably install MANIFEST version `seq` unless a newer one is already in
/// place (jobs may finish out of order), then delete `delete`: those files
/// are listed by neither this version nor any newer one.
fn install_manifest(dir: &Path, seq: u64, bytes: &[u8], delete: &[(u64, Marker)], written: &Mutex<u64>) -> io::Result<()> {
    {
        let mut w = written.lock().unwrap_or_else(|p| p.into_inner());
        if seq > *w {
            let tmp = dir.join("MANIFEST.tmp");
            {
                let mut f = disk::File::create(&tmp)?;
                f.write_all(bytes)?;
                f.sync_all()?;
            }
            disk::rename(&tmp, &dir.join("MANIFEST"))?;
            disk::sync_dir(dir)?;
            *w = seq;
        }
    }
    for (id, marker) in delete {
        if apart::remove_table(dir, *id).is_ok() {
            if let Some(m) = marker.upgrade() {
                m.store(true, AtOrd::Release);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod gap_tests {
    use super::*;
    #[test]
    fn private_merge_is_invisible_to_readers_and_concurrent_flush() {
        let dir = std::env::temp_dir().join(format!("nadb-private-{}", std::process::id()));
        let opts = Options { mem_limit: 1, ..Options::default() };
        let mut st = Store::open(&dir, opts.clone()).unwrap();
        st.write(vec![1], 1, Some(vec![1]));
        st.set_applied(1);
        let flush = st.take_jobs().pop().unwrap().run(&dir);
        st.write(vec![2], 2, Some(vec![2]));
        st.set_applied(2);
        let old = st.view(2).unwrap();
        let root = st.stage(3).build(|write| {
            write(vec![1], None);
            st.finish(flush).unwrap();
            st.run_jobs_now().unwrap();
            assert_eq!(st.checkpoint(), 1);
            assert!(st.take_jobs().is_empty());
            assert_eq!(st.applied(), 2);
            assert!(st.view(3).is_err());
            assert_eq!(st.view(2).unwrap().rows().collect::<Vec<_>>(), old.clone().rows().collect::<Vec<_>>());
            write(vec![2], Some(vec![3]));
            write(vec![3], Some(vec![3]));
            Ok::<_, ()>(())
        }).unwrap();
        assert_eq!(st.applied(), 2);
        assert!(Arc::ptr_eq(&old.gaps, &st.gaps));
        assert!(st.publish(root));
        assert_eq!(st.applied(), 3);
        assert!(!Arc::ptr_eq(&old.gaps, &st.gaps));
        assert_eq!(old.get(&[1]), Some(vec![1]));
        assert_eq!(old.get(&[2]), Some(vec![2]));
        assert_eq!(old.get(&[3]), None);
        assert!(st.take_jobs_upto(2).is_empty());
        let expected = vec![(vec![2], vec![3]), (vec![3], vec![3])];
        assert_eq!(st.view(3).unwrap().rows().collect::<Vec<_>>(), expected);
        st.run_jobs_now().unwrap();
        assert_eq!(st.durable_checkpoint(), 3);
        drop(st);
        let reopened = Store::open(&dir, opts).unwrap();
        assert_eq!(reopened.view(3).unwrap().rows().collect::<Vec<_>>(), expected);
        drop(reopened);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_tickets_cannot_survive_rollback_or_a_snapshot_swap() {
        let dir = std::env::temp_dir().join(format!("nadb-tickets-{}", std::process::id()));
        let mut st = Store::open(&dir.join("old"), Options::default()).unwrap();
        let prepare = |st: &mut Store, value| st.stage(2).build(|write| {
            write(vec![2], Some(vec![value]));
            Ok::<_, ()>(())
        }).unwrap();
        st.set_applied(1);
        let stale = prepare(&mut st, 1);
        st.rollback(1).unwrap();
        let next = prepare(&mut st, 2);
        assert!(!st.publish(stale));
        assert_eq!(st.applied(), 1);
        let mut copy = Store::open(&dir.join("new"), Options::default()).unwrap();
        copy.load(vec![1], 1, vec![4]);
        copy.finish_load(1).unwrap();
        let good = prepare(&mut copy, 3);
        assert!(!copy.publish(next));
        assert!(copy.publish(good));
        assert_eq!(copy.view(2).unwrap().get(&[1]), Some(vec![4]));
        assert_eq!(copy.view(2).unwrap().get(&[2]), Some(vec![3]));
        drop((st, copy));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bulk_merge_replaces_gap_notes_and_keeps_every_version() {
        let dir = std::env::temp_dir().join(format!("nadb-bulk-{}", std::process::id()));
        let mut st = Store::open(&dir, Options::default()).unwrap();
        let key = |n: u32| n.to_be_bytes().to_vec();
        for n in 0..12_000 {
            st.write(key(n), 1, (n % 11 == 0).then(|| vec![1]));
        }
        st.set_applied(1);
        let old = st.view(1).unwrap();
        let before = old.scan(&[], &[255], usize::MAX);
        let mut reference = st.mem.clone();
        let changes = (0..12_345).map(|n| {
            let val = (n % 3 != 0).then(|| vec![2]);
            reference.insert(Rec { key: key(n), ver: 2, val: val.clone() });
            (key(n), val)
        }).collect();
        st.write_batch(2, changes);
        assert!(!Arc::ptr_eq(&st.gaps, &old.gaps), "old readers must not note gaps in the new root");
        assert_eq!(st.mem.bytes(), reference.bytes());
        assert!(st.mem.iter().eq(reference.iter()));
        st.set_applied(2);
        assert_eq!(old.scan(&[], &[255], usize::MAX), before);
        assert_eq!(st.view(1).unwrap().scan(&[], &[255], usize::MAX), before);
        let now = st.view(2).unwrap();
        let expected = (0..12_345).rev().filter(|n| n % 3 != 0).map(|n| (key(n), vec![2]));
        assert!(now.scan_rev(&[], &[255], usize::MAX).into_iter().eq(expected));
        // A second write at the same version must still replace the first.
        st.write(key(1), 3, Some(vec![3]));
        st.write_batch(3, (0..10_001).map(|n| (key(n), None)).collect());
        st.set_applied(3);
        assert_eq!(st.view(3).unwrap().get(&key(1)), None);
        assert_eq!(now.get(&key(1)), Some(vec![2]));
        drop(st);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retained_files_count_once_until_last_view_drops() {
        let dir = std::env::temp_dir().join(format!("nadb-pinned-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut st = Store::open(&dir, Options { mem_limit: 1, history: 0, ..Default::default() }).unwrap();
        let write = |st: &mut Store, v| {
            st.write(b"k".to_vec(), v, Some(vec![v as u8; 512]));
            st.set_applied(v);
            st.run_jobs_now().unwrap();
        };
        write(&mut st, 1);
        let a = st.view(1).unwrap();
        let b = st.view(1).unwrap();
        let size = a.l0[0].size;
        let watch = a.pins();
        assert_eq!(st.retained(), (0, 0));
        for v in 2..=18 {
            write(&mut st, v);
        }
        assert!(watch.retains());
        assert_eq!(a.get(b"k").unwrap(), vec![1; 512]);
        drop(a);
        // Background free may still be releasing unrelated file handles.
        for _ in 0..100 {
            if st.retained() == (1, size) { break; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(st.retained(), (1, size));
        drop(b);
        assert!(!watch.retains());
        assert_eq!(st.retained(), (0, 0));
        drop(st);
        fs::remove_dir_all(dir).unwrap();
    }



    /// A key written many times, in tables: a read of now or of long ago
    /// gives its one row, and does not go through them all.
    /// An older MANIFEST in the place of the last: the tables it does not name
    /// may be all there is. They stay until there is a later checkpoint.
    #[test]
    fn unnamed_tables_are_put_aside() {
        let dir = std::env::temp_dir().join(format!("nadb-store-unnamed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let opts = Options { mem_limit: 1, ..Options::default() };
        let mut s = Store::open(&dir, opts.clone()).unwrap();
        let old = fs::read(dir.join("MANIFEST")).unwrap();
        let write = |s: &mut Store, v| {
            s.write(b"k".to_vec(), v, Some(vec![v as u8]));
            s.set_applied(v);
            s.run_jobs_now().unwrap();
        };
        write(&mut s, 1);
        let number = check(&Still::from(&dir), 1, true).unwrap().number;
        assert_eq!(s.durable_number(), number);
        drop(s);
        let table = fs::read(dir.join("000001.sst")).unwrap();
        fs::write(dir.join("MANIFEST"), old).unwrap();
        assert!(check(&Still::from(&dir), 1, true).unwrap().number < number);
        // (Twice: neither the first nor the second one goes.)
        drop(Store::open(&dir, opts.clone()).unwrap());
        fs::write(dir.join("000001.sst"), &table).unwrap();
        let mut s = Store::open(&dir, opts).unwrap();
        let aside = || Still::from(dir.join(ASIDE)).names().unwrap().map(|mut n| { n.sort(); n });
        assert_eq!(aside().unwrap(), ["000001.sst", "000001.sst.2"]);
        assert_eq!(fs::read(dir.join(ASIDE).join("000001.sst")).unwrap(), table);
        write(&mut s, 1);
        assert_eq!(aside(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hot_key_in_tables_costs_little() {
        let dir = std::env::temp_dir().join(format!("nadb-hot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut st = Store::open(&dir, Options { mem_limit: 1 << 20, history: 1_000_000, ..Default::default() }).unwrap();
        for ver in 1..=100_000u64 {
            let k = if ver % 1000 == 0 { format!("k{:03}", ver / 1000 % 9) } else { "k004".into() };
            st.write(k.into_bytes(), ver, Some(ver.to_string().into_bytes()));
            st.set_applied(ver);
            if ver % 5000 == 0 {
                st.run_jobs_now().unwrap();
            }
        }
        for at in [1, 999, 1000, 45_678, 90_000, 99_999, 100_000] {
            let v = st.view(at).unwrap();
            let mut got = Vec::new();
            v.visit(b"k", b"l", |k, v| {
                got.push((k.to_vec(), v.to_vec()));
                true
            });
            let last = |n: u64| (1..=at).rev().find(|v| if v % 1000 == 0 { v / 1000 % 9 == n } else { n == 4 });
            let want: Vec<_> = (0..9).filter_map(|n| Some((format!("k{:03}", n).into_bytes(), last(n)?.to_string().into_bytes()))).collect();
            assert_eq!(got, want, "at {}", at);
        }
        let v = st.view(100_000).unwrap();
        let t = std::time::Instant::now();
        for _ in 0..200 {
            v.visit(b"k", b"l", |_, _| true);
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(t.elapsed().as_millis() < 400, "{:?} for 200 reads", t.elapsed());
    }

    /// Closing the last row between two known empty stretches should let
    /// the next reads cross both with one seek, even for a one-row delete.
    #[test]
    fn short_deletes_join_empty_stretches() {
        for back in [false, true] {
            let dir = std::env::temp_dir().join(format!("nadb-join-gaps-{}-{back}", std::process::id()));
            let mut st = Store::open(&dir, Options { mem_limit: 1, ..Default::default() }).unwrap();
            let read = |v: &View| {
                if back { v.scan_rev(&[0], &[161], 200) } else { v.scan(&[0], &[161], 200) }
            };
            for i in 1..=160 {
                st.write(vec![i], 1, (i % 10 == 0).then_some(vec![i]));
            }
            st.set_applied(1);
            st.run_jobs_now().unwrap();
            // One pass asks for notes, the next records the gaps.
            assert_eq!(read(&st.view(1).unwrap()).len(), 16);
            let old = st.view(1).unwrap();
            let before = read(&old);
            for i in (10..=160).step_by(10) {
                st.write(vec![i], 2, None);
            }
            st.set_applied(2);
            let empty = st.view(2).unwrap();
            assert!(read(&empty).is_empty());
            let tally = Arc::new(cpu::Tally::default());
            let counted = cpu::tally_by(Some(tally.clone()));
            assert!(read(&empty).is_empty());
            drop(counted);
            let visits = tally.visited.load(AtOrd::Relaxed);
            assert!(visits <= 4, "back={back}, {visits} block visits for one empty stretch");

            // A put splits the stretch. Even a late read of the empty
            // version must leave the newly written row visible.
            st.write(vec![80], 3, Some(vec![42]));
            st.set_applied(3);
            assert!(read(&empty).is_empty());
            assert_eq!(read(&st.view(3).unwrap()), vec![(vec![80], vec![42])]);
            assert_eq!(read(&old), before);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Newer puts cut a long gap into pieces. An old scan can still
    /// jump over the pieces, but cannot join them across those puts.
    #[test]
    fn old_scan_stops_searching_puts_after_a_conflict() {
        let dir = std::env::temp_dir().join(format!("nadb-old-gaps-{}", std::process::id()));
        let mut st = Store::open(&dir, Options::default()).unwrap();
        for i in 1..=200 {
            st.write(vec![i], 1, None);
        }
        st.set_applied(1);
        let scan = |v: &View| v.scan(&[0], &[201], 201);
        assert!(scan(&st.view(1).unwrap()).is_empty());
        let old = st.view(1).unwrap();
        assert!(scan(&old).is_empty());
        for i in (5..200).step_by(5) {
            st.write(vec![i], 2, Some(vec![i]));
        }
        st.set_applied(2);
        for back in [false, true] {
            let searches = st.gaps.put_searches();
            let hops = st.gaps.hops();
            let rows = if back { old.scan_rev(&[0], &[201], 201) } else { scan(&old) };
            assert!(rows.is_empty());
            assert!(st.gaps.hops() - hops > 30, "still uses the known gaps");
            assert_eq!(st.gaps.put_searches() - searches, 1, "back={back}");
        }
        let want: Vec<_> = (5..200).step_by(5).map(|i| (vec![i], vec![i])).collect();
        assert_eq!(scan(&st.view(2).unwrap()), want);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Reads of old and new versions, both ways, while rows come and go in
    /// long empty stretches: the same rows as a model, notes or not.
    #[test]
    fn stepping_over_what_is_empty_loses_no_row() {
        let dir = std::env::temp_dir().join(format!("nadb-gaps-{}", std::process::id()));
        let mut hops = 0;
        for seed in 1..=12u64 {
            let _ = fs::remove_dir_all(&dir);
            let mut st = Store::open(&dir, Options { mem_limit: 20_000, history: 50, ..Default::default() }).unwrap();
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut rnd = move |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            type Model = BTreeMap<Vec<u8>, Vec<u8>>;
            let (mut model, mut held): (Model, Vec<(View, Model)>) = Default::default();
            for ver in 1..=4000u64 {
                for _ in 0..1 + rnd(3) {
                    // Mostly deletes, of neighbours; a wave that moves on.
                    let n = if rnd(3) == 0 { rnd(400) } else { (ver / 12 + rnd(12)) % 400 };
                    let key = format!("k{:04}", n).into_bytes();
                    let val = (rnd(5) == 0).then(|| vec![b'v'; 1 + rnd(30) as usize]);
                    match &val {
                        Some(v) => drop(model.insert(key.clone(), v.clone())),
                        None => drop(model.remove(&key)),
                    }
                    st.write(key, ver, val);
                }
                st.set_applied(ver);
                if rnd(20) == 0 {
                    st.run_jobs_now().unwrap();
                }
                if rnd(4) == 0 {
                    held.push((st.view(ver).unwrap(), model.clone()));
                }
                if held.len() > 12 {
                    held.swap_remove(rnd(13) as usize);
                }
                if ver == 3000 && st.horizon() < 2990 {
                    // What was seen above it may never have been.
                    let (v, m) = (st.view(ver).unwrap(), model.clone());
                    st.rollback(2990).unwrap();
                    model = st.view(2990).unwrap().rows().collect();
                    for n in 2991..=3000 {
                        st.write(b"k0000".to_vec(), n, None);
                        model.remove(b"k0000".as_slice());
                        st.set_applied(n);
                    }
                    held = vec![(v, m)];
                }
                for _ in 0..3 {
                    let now = (st.view(ver).unwrap(), model.clone());
                    let (v, m) = if held.is_empty() || rnd(2) == 0 { &now } else { &held[rnd(held.len() as u64) as usize] };
                    let (a, b) = (rnd(400), rnd(420));
                    let (lo, hi) = (format!("k{:04}", a.min(b)).into_bytes(), format!("k{:04}", a.max(b)).into_bytes());
                    let want: Vec<_> = m.range(lo.clone()..hi.clone()).map(|(k, v)| (k.clone(), v.clone())).collect();
                    let back: Vec<_> = want.iter().rev().cloned().collect();
                    let limit = 1 + rnd(4) as usize;
                    match rnd(5) {
                        0 => assert_eq!(v.scan(&lo, &hi, 9999), want),
                        1 => assert_eq!(v.scan(&lo, &hi, limit), want[..limit.min(want.len())]),
                        2 => assert_eq!(v.scan_rev(&lo, &hi, 9999), back),
                        3 => assert_eq!(v.scan_rev(&lo, &hi, limit), back[..limit.min(back.len())]),
                        _ => {
                            let mut got = Vec::new();
                            v.visit(&lo, &hi, |k, v| {
                                got.push((k.to_vec(), v.to_vec()));
                                got.len() < limit * 9
                            });
                            assert_eq!(got, want[..(limit * 9).min(want.len())]);
                        }
                    }
                }
            }
            hops += st.gaps.hops();
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(hops > 5000, "it did step over some: {}", hops);
    }

    /// Level 0 becomes one table in a quiet moment, and goes down after as
    /// many flushes as before; deletes in it still hide what is below.
    #[test]
    fn quiet_moments_leave_one_place_to_look_in() {
        let dir = std::env::temp_dir().join(format!("nadb-tidy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut st = Store::open(&dir, Options { mem_limit: 1 << 12, history: 0, table_size: 1, ..Default::default() }).unwrap();
        let rows = |st: &Store| st.view(st.applied()).ok().unwrap().scan(b"a", b"z", 1000);
        let mut ver = 0;
        let mut round = |st: &mut Store, del: bool| {
            for i in 0..60u32 {
                ver += 1;
                let key = format!("k{:03}", i).into_bytes();
                let val = (!del || i % 2 == 0).then(|| vec![b'0' + (ver % 10) as u8; 100]);
                st.write(key, ver, val);
                st.set_applied(ver);
            }
            st.force_flush = true;
            st.schedule();
            st.run_jobs_now().unwrap();
        };
        for _ in 0..5 {
            round(&mut st, false);
        }
        assert!(!st.levels.is_empty() && !st.levels[0].is_empty(), "went down");
        while st.l0.len() < 2 {
            round(&mut st, true);
        }
        let (before, at) = (rows(&st), st.levels[0].iter().map(|t| t.id).collect::<Vec<_>>());
        assert_eq!(before.len(), 30);
        (0..2).for_each(|_| st.tidy());
        assert!(st.pending.is_empty(), "not at once");
        st.tidy();
        st.run_jobs_now().unwrap();
        assert_eq!(st.l0.len(), 1);
        assert!(st.l0[0].size > 1, "larger than a table of a level");
        (0..9).for_each(|_| st.tidy());
        assert!(st.pending.is_empty(), "and that was it");
        assert_eq!(st.levels[0].iter().map(|t| t.id).collect::<Vec<_>>(), at, "level 1 as it was");
        assert_eq!(rows(&st), before);
        drop(st);
        let st = Store::open(&dir, Options::default()).unwrap();
        assert_eq!((st.l0.len(), rows(&st)), (1, before));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Whatever writes the MANIFEST anew keeps the number of the order: a
    /// flush, a merge down, `tidy`, a rollback, a state taken in whole.
    #[test]
    fn the_order_stays_with_the_store() {
        let dir = std::env::temp_dir().join(format!("nadb-order-kept-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let opts = |order| Options { mem_limit: 1 << 12, history: 0, table_size: 1 << 10, order, ..Default::default() };
        let mut st = Store::open(&dir, opts(7)).unwrap();
        let kept = |what: &str| assert_eq!(order_of(&dir).unwrap(), Some(7), "{}", what);
        kept("new");
        let mut ver = 0;
        let mut flush = |st: &mut Store| {
            for i in 0..60u32 {
                ver += 1;
                st.write(format!("k{:03}", i).into_bytes(), ver, Some(vec![b'x'; 100]));
                st.set_applied(ver);
            }
            st.force_flush = true;
            st.schedule();
            st.run_jobs_now().unwrap();
        };
        while st.levels.first().is_none_or(|l| l.is_empty()) {
            flush(&mut st);
            kept("flushed, merged down");
        }
        while st.l0.len() < 2 {
            flush(&mut st);
        }
        let before = fs::read(dir.join("MANIFEST")).unwrap();
        (0..3).for_each(|_| st.tidy());
        st.run_jobs_now().unwrap();
        assert_eq!(st.l0.len(), 1);
        assert_ne!(fs::read(dir.join("MANIFEST")).unwrap(), before, "tidy wrote one");
        kept("tidied");
        let all = st.view(st.applied()).ok().unwrap().scan(b"a", b"z", 1000);
        drop(st);
        // Another's keys: nothing is opened, nothing changed.
        let before = fs::read(dir.join("MANIFEST")).unwrap();
        assert!(Store::open(&dir, opts(8)).is_err());
        assert_eq!(fs::read(dir.join("MANIFEST")).unwrap(), before);
        let mut st = Store::open(&dir, opts(7)).unwrap();
        assert_eq!(st.view(st.applied()).ok().unwrap().scan(b"a", b"z", 1000), all);
        let at = st.applied();
        st.write(b"later".to_vec(), at + 1, Some(vec![1]));
        st.set_applied(at + 1);
        st.rollback(at).unwrap();
        kept("rolled back");
        drop(st);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// `no_wait`: a block that is on the disk only stops the read, one in the
    /// cache does not, and afterwards the thread may wait again.
    #[test]
    fn a_read_that_may_not_wait_stops_at_the_disk() {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn posix_fadvise(fd: i32, from: i64, len: i64, advice: i32) -> i32;
        }
        let dir = std::env::temp_dir().join(format!("nadb-no-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = |i: u32| format!("k{i:06}").into_bytes();
        let recs = (0..20_000).map(|i| table::Rec { key: key(i), ver: 1, val: Some(vec![i as u8; 50]) });
        let t = std::sync::Arc::new(table::write_table(&dir, 1, recs).unwrap().unwrap());
        // (4: POSIX_FADV_DONTNEED, out of the system's memory too.)
        let f = std::fs::File::open(table::table_path(&dir, 1)).unwrap();
        f.sync_all().unwrap();
        assert_eq!(unsafe { posix_fadvise(f.as_raw_fd(), 0, 0, 4) }, 0);
        let get = |i: u32| t.get(&key(i), 9).and_then(|x| x.1);
        let here = |i: u32| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cpu::no_wait(|| get(i))));
        let stopped = here(10_000).expect_err("it waited for the disk");
        assert_eq!(stopped.downcast_ref::<&str>(), Some(&cpu::WOULD_WAIT));
        let there = Some(vec![10_000u32 as u8; 50]);
        assert_eq!(get(10_000), there, "it may wait again");
        assert_eq!(here(10_000).unwrap(), there, "it is in the cache now");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
