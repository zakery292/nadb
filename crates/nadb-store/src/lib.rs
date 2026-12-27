//! nadb-store: the versioned, log-structured storage engine (doc 07).
//!
//! Every change is stored under (key, version) where version = the log index
//! that committed it. A read at version v sees the newest version ≤ v of
//! each key. The engine is single-threaded; flushes and compactions are
//! handed out as `Job`s for a background thread to run, and their results
//! come back through `finish`, so the caller's loop never waits on a big write.
//!
//! Invariant: every version in the memtable is newer than every version in
//! the frozen memtable, which is newer than every table; newer tables hold
//! newer versions than older ones. Reads rely on it to stop at the first hit.

mod table;

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap};
use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use table::{order, Rec, Table, Version};
use table::{fnv64, open_table, table_path, write_table};

pub type Mem = BTreeMap<(Vec<u8>, Reverse<Version>), Option<Vec<u8>>>;

#[derive(Clone, Debug)]
pub struct Options {
    /// Freeze and flush the memtable past this many bytes.
    pub mem_limit: usize,
    /// Compact when more tables than this exist.
    pub max_tables: usize,
    /// Versions kept for reads in the past: the GC horizon trails the
    /// applied index by this many log entries.
    pub history: u64,
}

impl Default for Options {
    fn default() -> Self {
        Options { mem_limit: 4 << 20, max_tables: 6, history: 100_000 }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TooOld {
    pub horizon: Version,
}

pub enum Job {
    Flush { gen: u64, id: u64, data: Arc<Mem>, applied: Version },
    /// Merge a contiguous run of tables (newest first). `bottom`: the run
    /// includes the oldest table, so delete markers may be dropped.
    Compact { gen: u64, id: u64, inputs: Vec<Arc<Table>>, horizon: Version, bottom: bool },
    /// Make a new MANIFEST durable, then delete the table files it no longer
    /// lists. Off the caller's thread: two fsyncs can take seconds on a busy disk.
    Manifest { seq: u64, bytes: Vec<u8>, delete: Vec<u64>, written: Arc<Mutex<u64>> },
}

pub enum Done {
    Flushed { gen: u64, id: u64, applied: Version, table: io::Result<Option<Table>> },
    Compacted { gen: u64, id: u64, input_ids: Vec<u64>, horizon: Version, table: io::Result<Option<Table>> },
    Manifest { result: io::Result<()> },
}

impl Job {
    /// Runs on any thread: reads only immutable inputs, writes one new file.
    pub fn run(self, dir: &Path) -> Done {
        match self {
            Job::Flush { gen, id, data, applied } => {
                let recs = data.iter().map(|((k, Reverse(v)), val)| Rec { key: k.clone(), ver: *v, val: val.clone() });
                Done::Flushed { gen, id, applied, table: write_table(dir, id, recs) }
            }
            Job::Compact { gen, id, inputs, horizon, bottom } => {
                let input_ids = inputs.iter().map(|t| t.id).collect();
                let srcs: Vec<Box<dyn Iterator<Item = Rec>>> = inputs.iter().map(|t| Box::new(t.iter()) as Box<dyn Iterator<Item = Rec>>).collect();
                let table = write_table(dir, id, Gc::new(Merge::new(srcs), horizon, bottom));
                Done::Compacted { gen, id, input_ids, horizon, table }
            }
            Job::Manifest { seq, bytes, delete, written } => Done::Manifest { result: install_manifest(dir, seq, &bytes, &delete, &written) },
        }
    }
}

/// K-way merge in engine order; on an exact (key, version) tie the
/// lower-numbered (newer) source wins and the others are skipped.
pub struct Merge<'a> {
    srcs: Vec<Box<dyn Iterator<Item = Rec> + 'a>>,
    heap: BinaryHeap<HeapItem>,
}

struct HeapItem {
    rec: Rec,
    src: usize,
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
    pub fn new(mut srcs: Vec<Box<dyn Iterator<Item = Rec> + 'a>>) -> Self {
        let mut heap = BinaryHeap::new();
        for (i, s) in srcs.iter_mut().enumerate() {
            if let Some(rec) = s.next() {
                heap.push(HeapItem { rec, src: i });
            }
        }
        Merge { srcs, heap }
    }
}

impl Iterator for Merge<'_> {
    type Item = Rec;
    fn next(&mut self) -> Option<Rec> {
        let top = self.heap.pop()?;
        if let Some(rec) = self.srcs[top.src].next() {
            self.heap.push(HeapItem { rec, src: top.src });
        }
        while let Some(dup) = self.heap.peek() {
            if dup.rec.key != top.rec.key || dup.rec.ver != top.rec.ver {
                break;
            }
            let dup = self.heap.pop().unwrap();
            if let Some(rec) = self.srcs[dup.src].next() {
                self.heap.push(HeapItem { rec, src: dup.src });
            }
        }
        Some(top.rec)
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

const MANIFEST_MAGIC: u64 = u64::from_le_bytes(*b"NADBMAN1");

/// See `Store::view`.
pub struct View {
    pub at: Version,
    mems: Vec<Vec<Rec>>,
    tables: Vec<Arc<Table>>,
}

impl View {
    /// Every live key at the view's version with its value, in key order:
    /// one streaming merge over all sources.
    pub fn rows(self) -> impl Iterator<Item = (Vec<u8>, Vec<u8>)> {
        self.range(&[], None)
    }

    /// Live keys in [start, end) at the view's version, in key order.
    pub fn range(self, start: &[u8], end: Option<&[u8]>) -> impl Iterator<Item = (Vec<u8>, Vec<u8>)> {
        let at = self.at;
        let end: Option<Vec<u8>> = end.map(|e| e.to_vec());
        let mut srcs: Vec<Box<dyn Iterator<Item = Rec>>> = Vec::new();
        for m in self.mems {
            let st = start.to_vec();
            srcs.push(Box::new(m.into_iter().filter(move |r| r.key.as_slice() >= st.as_slice())));
        }
        for t in &self.tables {
            srcs.push(Box::new(t.seek(start, u64::MAX)));
        }
        let mut decided: Option<Vec<u8>> = None;
        Merge::new(srcs).take_while(move |r| end.as_ref().map_or(true, |e| r.key < *e)).filter_map(move |r| {
            if r.ver > at || decided.as_deref() == Some(&r.key[..]) {
                return None;
            }
            decided = Some(r.key.clone());
            r.val.map(|v| (r.key, v))
        })
    }
}

pub struct Store {
    dir: PathBuf,
    opts: Options,
    mem: Mem,
    mem_bytes: usize,
    imm: Option<Arc<Mem>>,
    /// Newest first.
    tables: Vec<Arc<Table>>,
    checkpoint: Version,
    applied: Version,
    horizon: Version,
    next_file: u64,
    gen: u64,
    flushing: bool,
    compacting: bool,
    pending: Vec<Job>,
    /// MANIFEST versions: each new one gets the next number; the newest written wins.
    manifest_seq: u64,
    manifest_written: Arc<Mutex<u64>>,
    /// (MANIFEST seq, checkpoint it records), for versions not known durable yet.
    manifest_ckpts: Vec<(u64, Version)>,
    /// Checkpoint of the newest MANIFEST known to be durable.
    durable_ckpt: Version,
    /// Versions a reader needs kept (a snapshot being sent): the GC horizon
    /// does not pass the lowest. Count per version.
    pins: BTreeMap<Version, usize>,
    /// Freeze the memtable on the next schedule whatever its size.
    force_flush: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub applied: Version,
    pub checkpoint: Version,
    pub horizon: Version,
    pub tables: usize,
    pub table_bytes: u64,
    pub mem_bytes: usize,
}

fn rec_bytes(key: &[u8], val: &Option<Vec<u8>>) -> usize {
    key.len() + val.as_ref().map_or(0, |v| v.len()) + 48
}

impl Store {
    pub fn open(dir: &Path, opts: Options) -> io::Result<Store> {
        fs::create_dir_all(dir)?;
        let mut s = Store {
            dir: dir.to_path_buf(),
            opts,
            mem: Mem::new(),
            mem_bytes: 0,
            imm: None,
            tables: Vec::new(),
            checkpoint: 0,
            applied: 0,
            horizon: 0,
            next_file: 1,
            gen: 0,
            flushing: false,
            compacting: false,
            pending: Vec::new(),
            manifest_seq: 0,
            manifest_written: Arc::new(Mutex::new(0)),
            manifest_ckpts: Vec::new(),
            durable_ckpt: 0,
            pins: BTreeMap::new(),
            force_flush: false,
        };
        let mut named = Vec::new();
        match fs::read(dir.join("MANIFEST")) {
            Ok(b) => {
                let w: Vec<u64> = b.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect();
                if b.len() % 8 != 0 || w.len() < 6 || w[0] != MANIFEST_MAGIC || w.len() != 6 + w[4] as usize || fnv64(&b[..b.len() - 8]) != *w.last().unwrap() {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "MANIFEST is corrupt"));
                }
                s.checkpoint = w[1];
                s.horizon = w[2];
                s.next_file = w[3];
                named = w[5..5 + w[4] as usize].to_vec();
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        for &id in &named {
            s.tables.push(Arc::new(open_table(dir, id)?));
        }
        // Anything not named by the manifest is a leftover from a crash.
        for ent in fs::read_dir(dir)? {
            let name = ent?.file_name().to_string_lossy().into_owned();
            let stray = name.ends_with(".tmp")
                || name.strip_suffix(".sst").and_then(|n| n.parse::<u64>().ok()).is_some_and(|id| !named.contains(&id));
            if stray {
                fs::remove_file(dir.join(&name))?;
            }
        }
        s.applied = s.checkpoint;
        s.durable_ckpt = s.checkpoint;
        Ok(s)
    }

    fn manifest_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [MANIFEST_MAGIC, self.checkpoint, self.horizon, self.next_file, self.tables.len() as u64] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for t in &self.tables {
            b.extend_from_slice(&t.id.to_le_bytes());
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
        self.durable_ckpt = self.checkpoint;
        Ok(())
    }

    /// Queue a MANIFEST write as a background job; `delete` are table files
    /// to remove once it (or a newer one) is durable.
    fn queue_manifest(&mut self, delete: Vec<u64>) {
        self.manifest_seq += 1;
        self.manifest_ckpts.push((self.manifest_seq, self.checkpoint));
        self.pending.push(Job::Manifest { seq: self.manifest_seq, bytes: self.manifest_bytes(), delete, written: self.manifest_written.clone() });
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
    /// before its directory is replaced).
    pub fn busy(&self) -> bool {
        self.flushing || self.compacting || !self.manifest_ckpts.is_empty() || !self.pending.is_empty()
    }
    pub fn horizon(&self) -> Version {
        self.horizon
    }

    /// Writes are outrunning flushes: a flush is pending and the live
    /// memtable is already well past its limit. Callers that can wait (the
    /// Peacekeeper starting a new statement) should, so memory stays bounded.
    pub fn backlogged(&self) -> bool {
        self.imm.is_some() && self.mem_bytes >= 4 * self.opts.mem_limit
    }

    pub fn stats(&self) -> Stats {
        Stats {
            applied: self.applied,
            checkpoint: self.checkpoint,
            horizon: self.horizon,
            tables: self.tables.len(),
            table_bytes: self.tables.iter().map(|t| t.size).sum(),
            mem_bytes: self.mem_bytes + self.imm.as_ref().map_or(0, |m| m.iter().map(|(k, v)| rec_bytes(&k.0, v)).sum()),
        }
    }

    /// Record a change at `ver` (None = delete). `ver` must be above `applied`.
    pub fn write(&mut self, key: Vec<u8>, ver: Version, val: Option<Vec<u8>>) {
        assert!(ver > self.applied, "nadb-store: write at {} but already applied {}", ver, self.applied);
        self.mem_bytes += rec_bytes(&key, &val);
        self.mem.insert((key, Reverse(ver)), val);
    }

    /// Everything up to `ver` has been written; may schedule a flush or compaction.
    pub fn set_applied(&mut self, ver: Version) {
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
        if !self.flushing && self.imm.is_none() && (self.mem_bytes >= self.opts.mem_limit || (self.force_flush && !self.mem.is_empty())) {
            self.force_flush = false;
            let data = Arc::new(std::mem::take(&mut self.mem));
            self.mem_bytes = 0;
            self.imm = Some(data.clone());
            self.flushing = true;
            let id = self.next_file;
            self.next_file += 1;
            self.pending.push(Job::Flush { gen: self.gen, id, data, applied: self.applied });
        }
        // Size-tiered: merge the newest run of tables where each next (older)
        // table is no bigger than twice what the run holds so far. Each byte
        // is rewritten about log(size) times; merging everything each time
        // (the first version) rewrote the whole store per 4 MB flush and
        // saturated the disk during a big load (dev restore).
        if !self.compacting && self.tables.len() > self.opts.max_tables {
            let mut k = 1;
            let mut sum = self.tables[0].size;
            while k < self.tables.len() && self.tables[k].size <= 2 * sum {
                sum += self.tables[k].size;
                k += 1;
            }
            // A short run only when tables pile up regardless (keeps reads bounded).
            let run = if k >= 4 { Some(k) } else if self.tables.len() > 4 * self.opts.max_tables { Some(k.max(2)) } else { None };
            if let Some(k) = run {
                self.compacting = true;
                let id = self.next_file;
                self.next_file += 1;
                let mut horizon = self.applied.saturating_sub(self.opts.history);
                if let Some((&low, _)) = self.pins.first_key_value() {
                    horizon = horizon.min(low);
                }
                let horizon = horizon.max(self.horizon);
                let bottom = k == self.tables.len();
                self.pending.push(Job::Compact { gen: self.gen, id, inputs: self.tables[..k].to_vec(), horizon, bottom });
            }
        }
    }

    /// Jobs to run in the background; hand each result to `finish`.
    pub fn take_jobs(&mut self) -> Vec<Job> {
        std::mem::take(&mut self.pending)
    }

    pub fn finish(&mut self, done: Done) -> io::Result<()> {
        match done {
            Done::Flushed { gen, id, applied, table } => {
                if gen != self.gen {
                    let _ = fs::remove_file(table_path(&self.dir, id));
                    return Ok(());
                }
                if let Some(t) = table? {
                    self.tables.insert(0, Arc::new(t));
                }
                // Freeing a big memtable takes a while: not on the caller's thread.
                if let Some(old) = self.imm.take() {
                    std::thread::spawn(move || drop(old));
                }
                self.flushing = false;
                self.checkpoint = applied;
                self.queue_manifest(Vec::new());
            }
            Done::Compacted { gen, id, input_ids, horizon, table } => {
                self.compacting = false;
                let n = input_ids.len();
                // Flushes only add in front, so the run is still contiguous,
                // possibly further back; anything else means it is stale.
                let at = (0..(self.tables.len() + 1).saturating_sub(n)).find(|&i| self.tables[i..i + n].iter().map(|t| t.id).eq(input_ids.iter().copied()));
                let Some(at) = at.filter(|_| gen == self.gen && n > 0) else {
                    let _ = fs::remove_file(table_path(&self.dir, id));
                    return Ok(());
                };
                let table = table?;
                let out: Vec<Arc<Table>> = table.into_iter().map(Arc::new).collect();
                self.tables.splice(at..at + n, out);
                self.horizon = self.horizon.max(horizon);
                self.queue_manifest(input_ids);
            }
            Done::Manifest { result } => {
                result?;
                let w = *self.manifest_written.lock().unwrap_or_else(|p| p.into_inner());
                for (seq, ck) in &self.manifest_ckpts {
                    if *seq <= w {
                        self.durable_ckpt = self.durable_ckpt.max(*ck);
                    }
                }
                self.manifest_ckpts.retain(|(seq, _)| *seq > w);
            }
        }
        self.schedule();
        Ok(())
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
        let probe = |m: &Mem| m.range((key.to_vec(), Reverse(at))..).next().filter(|(k, _)| k.0 == key).map(|(k, v)| (k.1 .0, v.clone()));
        let hit = probe(&self.mem)
            .or_else(|| self.imm.as_deref().and_then(probe))
            .or_else(|| self.tables.iter().find_map(|t| t.get(key, at)).map(|r| (r.ver, r.val)));
        Ok(hit.and_then(|(ver, val)| val.map(|v| (ver, v))))
    }

    /// Keys in [start, end) as of version `at`, newest version of each, deletes skipped.
    pub fn scan(&self, start: &[u8], end: Option<&[u8]>, at: Version, limit: usize) -> Result<Vec<(Vec<u8>, Version, Vec<u8>)>, TooOld> {
        if at < self.horizon {
            return Err(TooOld { horizon: self.horizon });
        }
        // Walk memtables in place: copying their whole range per call cost
        // ~0.4 s per page while a big load had a large memtable (dev restore).
        let mut srcs: Vec<Box<dyn Iterator<Item = Rec> + '_>> = vec![Box::new(mem_range(&self.mem, start, end))];
        if let Some(imm) = &self.imm {
            srcs.push(Box::new(mem_range(imm, start, end)));
        }
        for t in &self.tables {
            srcs.push(Box::new(t.seek(start, u64::MAX)));
        }
        let mut out = Vec::new();
        let mut decided: Option<Vec<u8>> = None;
        for r in Merge::new(srcs) {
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

    /// A frozen copy of the state at `at` that another thread can read while
    /// this store moves on: the memtables are copied (they are small), the
    /// tables shared. A table file deleted by a later compaction stays
    /// readable through the handle the view holds.
    pub fn view(&self, at: Version) -> Result<View, TooOld> {
        if at < self.horizon || at > self.applied {
            return Err(TooOld { horizon: self.horizon });
        }
        let copy = |m: &Mem| -> Vec<Rec> {
            m.iter().filter(|((_, Reverse(v)), _)| *v <= at).map(|((k, Reverse(v)), val)| Rec { key: k.clone(), ver: *v, val: val.clone() }).collect()
        };
        let mut mems = vec![copy(&self.mem)];
        if let Some(imm) = &self.imm {
            mems.push(copy(imm));
        }
        Ok(View { at, mems, tables: self.tables.clone() })
    }

    /// Forget every version above `to` (doc 02: failures beyond the durability
    /// guarantee). Jobs already running are discarded when they come back.
    pub fn rollback(&mut self, to: Version) -> io::Result<()> {
        if to >= self.applied {
            return Ok(());
        }
        if to < self.horizon {
            return Err(io::Error::other(format!("rollback to {} is below the history horizon {}; this node needs a rebuild", to, self.horizon)));
        }
        self.gen += 1;
        self.pending.clear();
        self.flushing = false;
        self.compacting = false;
        self.mem.retain(|k, _| k.1 .0 <= to);
        if let Some(imm) = self.imm.take() {
            for (k, v) in imm.iter() {
                if k.1 .0 <= to {
                    self.mem.insert(k.clone(), v.clone());
                }
            }
        }
        self.mem_bytes = self.mem.iter().map(|(k, v)| rec_bytes(&k.0, v)).sum();
        let mut keep = Vec::new();
        let mut removed = Vec::new();
        for t in std::mem::take(&mut self.tables) {
            if t.max_ver <= to {
                keep.push(t);
                continue;
            }
            removed.push(t.id);
            if t.min_ver <= to {
                let id = self.next_file;
                self.next_file += 1;
                if let Some(nt) = write_table(&self.dir, id, t.iter().filter(|r| r.ver <= to))? {
                    keep.push(Arc::new(nt));
                }
            }
        }
        self.tables = keep;
        self.checkpoint = self.checkpoint.min(to);
        self.applied = to;
        self.write_manifest()?;
        for id in removed {
            let _ = fs::remove_file(table_path(&self.dir, id));
        }
        Ok(())
    }
}

/// Records of a memtable from `start` up to `end`, borrowed lazily.
fn mem_range<'a>(m: &'a Mem, start: &[u8], end: Option<&'a [u8]>) -> impl Iterator<Item = Rec> + 'a {
    m.range((Bound::Included((start.to_vec(), Reverse(u64::MAX))), Bound::Unbounded))
        .take_while(move |((k, _), _)| end.map_or(true, |e| k.as_slice() < e))
        .map(|((k, Reverse(v)), val)| Rec { key: k.clone(), ver: *v, val: val.clone() })
}

/// Durably install MANIFEST version `seq` unless a newer one is already in
/// place (jobs may finish out of order), then delete `delete`: those files
/// are listed by neither this version nor any newer one.
fn install_manifest(dir: &Path, seq: u64, bytes: &[u8], delete: &[u64], written: &Mutex<u64>) -> io::Result<()> {
    {
        let mut w = written.lock().unwrap_or_else(|p| p.into_inner());
        if seq > *w {
            let tmp = dir.join("MANIFEST.tmp");
            {
                let mut f = File::create(&tmp)?;
                f.write_all(bytes)?;
                f.sync_all()?;
            }
            fs::rename(&tmp, dir.join("MANIFEST"))?;
            File::open(dir)?.sync_all()?;
            *w = seq;
        }
    }
    for id in delete {
        let _ = fs::remove_file(table_path(dir, *id));
    }
    Ok(())
}
