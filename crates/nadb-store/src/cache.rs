//! Block cache: decoded table blocks kept in memory, shared by every table
//! of the process (the role of InnoDB's buffer pool).
//!
//! - Blocks are immutable (table files never change), so entries never go
//!   stale; a deleted table's blocks just stop being used and age out.
//! - There are two parts: blocks as they are in the file, which take about half
//!   the room, and unpacked ones. When room is needed unpacked ones go first,
//!   down to a fifth of it: to unpack a block costs far less than to read it.
//! - In each part (S3-FIFO) a block begins in a small one, a tenth, and goes
//!   on to the main one only if it was used again, so what is read once
//!   passes by what is used often. One that went from the small one and is
//!   soon read again begins in the main one.
//! - Of a long range only the first blocks stay (`keeps`).
//! - A compaction only looks in it, and that is not counted and is no use.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::table::Page;

pub type Block = Arc<Page>;

const SHARDS: usize = 16;

/// A block as it is kept in the large part.
#[derive(Clone)]
pub(crate) enum Kept {
    /// As in the file, without its checksum (that was looked at).
    Packed(Arc<[u8]>),
    /// Packing it saves little: it is kept ready.
    Open(Block),
}

impl Kept {
    fn bytes(&self) -> u64 {
        match self {
            Kept::Packed(b) => b.len() as u64 + OVERHEAD,
            Kept::Open(b) => block_bytes(b),
        }
    }
}

struct Entry<T> {
    what: T,
    bytes: u64,
    /// How often it was used since it was last looked at, at most `OFTEN`.
    used: u8,
    main: bool,
}

const OFTEN: u8 = 3;
/// The small part is one of so many.
const SMALL: u64 = 10;
/// So many blocks are let stay for one that goes; then one goes that was
/// used too, and nobody waits long for the lock.
const LOOKS: usize = 1000;
/// Unpacked blocks keep one of so many parts of the room, whatever else
/// wants it. While there is room for both they have all they want.
const OPEN: u64 = 5;
/// What an entry takes beside the block.
const OVERHEAD: u64 = 256;

type Key = (u64, u32);

/// S3-FIFO.
struct Part<T> {
    map: HashMap<Key, Entry<T>>,
    /// Both in the order they came; the next to be looked at is in front.
    small: VecDeque<Key>,
    main: VecDeque<Key>,
    bytes: u64,
    /// Of these, in the small part.
    in_small: u64,
    /// Blocks that went from the small part, no more than there are in `map`.
    went: HashSet<Key>,
    went_order: VecDeque<Key>,
}

impl<T> Default for Part<T> {
    fn default() -> Self {
        Part { map: HashMap::new(), small: VecDeque::new(), main: VecDeque::new(), bytes: 0, in_small: 0, went: HashSet::new(), went_order: VecDeque::new() }
    }
}

impl<T: Clone> Part<T> {
    /// Take one block out, if there is any.
    fn one_goes(&mut self) -> bool {
        let mut looks = 0;
        loop {
            let small = self.in_small > self.bytes / SMALL || self.main.is_empty();
            let Some(k) = (if small { self.small.pop_front() } else { self.main.pop_front() }) else { return false };
            // (None: its table is gone.)
            let Some(e) = self.map.get_mut(&k) else { continue };
            looks += 1;
            if e.used > 0 && looks < LOOKS {
                if small {
                    (e.used, e.main) = (0, true);
                    self.in_small -= e.bytes;
                } else {
                    e.used -= 1;
                }
                self.main.push_back(k);
                continue;
            }
            self.remove(&k);
            if small && self.went.insert(k) {
                self.went_order.push_back(k);
            }
            while self.went_order.len() > self.map.len() {
                self.went_order.pop_front().map(|k| self.went.remove(&k));
            }
            return true;
        }
    }

    fn remove(&mut self, k: &Key) -> bool {
        let Some(e) = self.map.remove(k) else { return false };
        self.bytes -= e.bytes;
        if !e.main {
            self.in_small -= e.bytes;
        }
        true
    }

    /// `of_use`: and that is a use of it.
    fn find(&mut self, k: &Key, of_use: bool) -> Option<T> {
        let e = self.map.get_mut(k)?;
        e.used = (e.used + of_use as u8).min(OFTEN);
        Some(e.what.clone())
    }

    fn put(&mut self, k: Key, what: T, bytes: u64, often: bool) {
        let main = often || self.went.contains(&k);
        self.bytes += bytes;
        if main {
            self.main.push_back(k);
        } else {
            self.in_small += bytes;
            self.small.push_back(k);
        }
        self.map.insert(k, Entry { what, bytes, used: 0, main });
    }

    /// Its table is gone.
    fn forget(&mut self, k: &Key) {
        // (Their places in the order go when half of it is such places.)
        if self.remove(k) && self.small.len() + self.main.len() > 2 * self.map.len() + 16 {
            let Part { map, small, main, .. } = self;
            for order in [small, main] {
                order.retain(|k| map.contains_key(k));
                order.shrink_to(2 * map.len() + 16);
            }
        }
    }

    /// Is it there, and was it used since it came?
    fn warmth(&self, k: &Key) -> Option<bool> {
        self.map.get(k).map(|e| e.main || e.used > 0)
    }
}

#[derive(Default)]
struct Shard {
    open: Part<Block>,
    large: Part<Kept>,
}

impl Shard {
    fn bytes(&self) -> u64 {
        self.open.bytes + self.large.bytes
    }

    /// Take blocks out until no more than `most` bytes are left; gives how
    /// many.
    fn make_room(&mut self, most: u64, cap: u64) -> u64 {
        let mut out = 0;
        while self.bytes() > most {
            let open = self.open.bytes > cap / OPEN || self.large.map.is_empty();
            if !(open && self.open.one_goes() || self.large.one_goes()) {
                break;
            }
            out += 1;
        }
        out
    }
}

pub struct Cache {
    shards: Vec<Mutex<Shard>>,
    capacity: AtomicU64,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub inserts: AtomicU64,
    pub evictions: AtomicU64,
    /// Of the hits, those that had to be unpacked.
    pub unpacked: AtomicU64,
}

/// Default size: a quarter of the machine's memory, at most 4 GiB (64 MiB
/// when memory cannot be read). `set_capacity` changes it at any time.
pub(crate) fn default_capacity() -> u64 {
    let host = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| m.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|k| k.parse::<u64>().ok()))
        .map(|kb| kb * 1024);
    // A container's memory limit (cgroup v2, then v1) wins over the host's RAM.
    // (The group this process is in, not only the outermost one: a node
    // held to 768 MiB took 4 GiB for itself. Review of 4d4405b.)
    let v1 = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes").ok().and_then(|v| v.trim().parse::<u64>().ok());
    let limit = cgroup_limit().map(|v| v as u64).or(v1).filter(|&v| v > 0 && v < (1 << 60));
    let total = match (host, limit) {
        (Some(h), Some(l)) => Some(h.min(l)),
        (h, l) => h.or(l),
    };
    total.map(|t| (t / 4).min(4 << 30)).unwrap_or(64 << 20)
}

/// The smallest memory.max on the path from this process's cgroup (v2) up
/// to the root: a container sees its own limit at the top, a systemd scope
/// sees it on its own directory.
pub fn cgroup_limit() -> Option<usize> {
    let line = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = line.lines().find_map(|l| l.strip_prefix("0::"))?.trim().to_string();
    let mut dir = std::path::PathBuf::from("/sys/fs/cgroup");
    dir.push(rel.trim_start_matches('/'));
    let mut best: Option<usize> = None;
    loop {
        if let Some(v) = std::fs::read_to_string(dir.join("memory.max")).ok().and_then(|s| s.trim().parse::<usize>().ok()) {
            best = Some(best.map_or(v, |b| b.min(v)));
        }
        if dir == std::path::Path::new("/sys/fs/cgroup") || !dir.pop() {
            return best;
        }
    }
}

pub fn global() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(|| Cache {
        shards: (0..SHARDS).map(|_| Mutex::new(Shard::default())).collect(),
        capacity: AtomicU64::new(default_capacity()),
        hits: AtomicU64::new(0),
        misses: AtomicU64::new(0),
        inserts: AtomicU64::new(0),
        evictions: AtomicU64::new(0),
        unpacked: AtomicU64::new(0),
    })
}

/// Memory a decoded block takes: its records, where they begin, and its
/// places in the cache.
pub fn block_bytes(b: &Page) -> u64 {
    b.bytes() as u64 + OVERHEAD
}

impl Cache {
    fn shard(&self, key: (u64, u32)) -> &Mutex<Shard> {
        let h = key.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (key.1 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        &self.shards[(h >> 32) as usize % SHARDS]
    }

    /// A block that is ready. (None: it may be there packed, see `large`.)
    #[cfg(test)]
    pub fn get(&self, table: u64, block: u32) -> Option<Block> {
        self.open(table, block, Some(true))
    }

    /// A block that is ready. `count`: it is for a statement, and Some(true):
    /// that is a use of it. (A long range and a compaction only borrow.)
    pub(crate) fn open(&self, table: u64, block: u32, count: Option<bool>) -> Option<Block> {
        let k = (table, block);
        let b = self.shard(k).lock().unwrap().open.find(&k, count == Some(true))?;
        self.hits.fetch_add(count.is_some() as u64, Ordering::Relaxed);
        Some(b)
    }

    /// The same of the large part. A statement that does not find it there is
    /// told of by `missed`.
    pub(crate) fn large(&self, table: u64, block: u32, count: Option<bool>) -> Option<Kept> {
        let k = (table, block);
        let b = self.shard(k).lock().unwrap().large.find(&k, count == Some(true))?;
        if count.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
            self.unpacked.fetch_add(matches!(b, Kept::Packed(_)) as u64, Ordering::Relaxed);
        }
        Some(b)
    }

    /// As if there had been no room for it unpacked.
    #[cfg(test)]
    pub(crate) fn close(&self, table: u64, block: u32) {
        self.shard((table, block)).lock().unwrap().open.forget(&(table, block));
    }

    pub(crate) fn missed(&self, blocks: usize) {
        self.misses.fetch_add(blocks as u64, Ordering::Relaxed);
    }

    /// A hint for where to stop reading ahead. Do not hold the page or
    /// count a hit until the scan actually reaches it.
    pub(crate) fn contains(&self, table: u64, block: u32) -> bool {
        let k = (table, block);
        let s = self.shard(k).lock().unwrap();
        s.open.map.contains_key(&k) || s.large.map.contains_key(&k)
    }

    /// Does a range use the cache as a read by key does, when its statement
    /// has looked into so many blocks? No more than half the small part: what
    /// comes after that would only push out what it read before, and what
    /// others read. None: it is not for a statement.
    pub(crate) fn keeps(&self, looked: Option<u64>) -> bool {
        looked.is_some_and(|n| n.saturating_mul(16 << 10) <= self.capacity.load(Ordering::Relaxed) / SMALL / 2)
    }

    /// Keep a block read from a file: ready for use, and as it is there.
    pub(crate) fn keep(&self, table: u64, block: u32, b: &Block, packed: &[u8]) {
        let kept = Self::kept(b, packed);
        let open = matches!(kept, Kept::Packed(_)).then(|| b.clone());
        self.put((table, block), open.map(|b| (b, false)), Some((kept, false)));
    }

    fn kept(b: &Block, packed: &[u8]) -> Kept {
        if packed.len() * 4 > b.bytes() * 3 { Kept::Open(b.clone()) } else { Kept::Packed(packed.into()) }
    }

    /// Keep a block that was in the large part ready for use.
    pub(crate) fn insert(&self, table: u64, block: u32, b: Block) {
        self.put((table, block), Some((b, false)), None);
    }

    /// With each: does it begin in the main part?
    fn put(&self, k: Key, open: Option<(Block, bool)>, large: Option<(Kept, bool)>) {
        let mut s = self.shard(k).lock().unwrap();
        // Read the size under the shard lock: a concurrent shrink takes every
        // shard lock after storing the new size, so it cannot be missed here.
        let cap = self.capacity.load(Ordering::SeqCst) / SHARDS as u64;
        let fits = |bytes: u64, s: &mut Shard| {
            let fits = bytes <= cap;
            if fits {
                let out = s.make_room(cap - bytes, cap);
                self.evictions.fetch_add(out, Ordering::Relaxed);
                self.inserts.fetch_add(1, Ordering::Relaxed);
            }
            fits
        };
        if let Some((b, often)) = large {
            let bytes = b.bytes();
            if !s.large.map.contains_key(&k) && fits(bytes, &mut s) {
                s.large.put(k, b, bytes, often);
            }
        }
        if let Some((b, often)) = open {
            let bytes = block_bytes(&b);
            if !s.open.map.contains_key(&k) && fits(bytes, &mut s) {
                s.open.put(k, b, bytes, often);
            }
        }
    }

    /// The blocks `0..blocks` of a table that is gone: nobody asks for them
    /// again, and until the whole cache was full nothing took them out (a
    /// table of eight rows, written all the time, filled memory for hours).
    pub fn forget(&self, table: u64, blocks: u32) {
        for b in 0..blocks {
            let mut s = self.shard((table, b)).lock().unwrap();
            s.open.forget(&(table, b));
            s.large.forget(&(table, b));
        }
    }

    /// Change the size; a smaller size evicts down to it at once.
    pub fn set_capacity(&self, bytes: u64) {
        self.capacity.store(bytes, Ordering::SeqCst);
        let cap = bytes / SHARDS as u64;
        for sh in &self.shards {
            let mut s = sh.lock().unwrap();
            let out = s.make_room(cap, cap);
            self.evictions.fetch_add(out, Ordering::Relaxed);
        }
    }

    pub fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.shards.iter().map(|s| s.lock().unwrap().bytes()).sum()
    }
}

thread_local! {
    /// Records a compaction on this thread has read since it wrote its last
    /// block: all, and of what blocks in the cache they were (`Warmth`).
    static MERGED: std::cell::Cell<[u32; 5]> = const { std::cell::Cell::new([0; 5]) };
}

/// The block a compaction reads now: is it in the cache, and was it used
/// there; is it ready for use, and was it used so.
#[derive(Clone, Copy, Default)]
pub(crate) struct Warmth([u32; 4]);

impl Warmth {
    pub fn of(table: u64, block: u32) -> Warmth {
        let k = (table, block);
        let s = global().shard(k).lock().unwrap();
        let (open, large) = (s.open.warmth(&k), s.large.warmth(&k));
        let used = |w: Option<bool>| (w == Some(true)) as u32;
        Warmth([open.or(large).is_some() as u32, used(open) | used(large), open.is_some() as u32, used(open)])
    }
    /// It has read a record.
    pub fn record(self) {
        let mut m = MERGED.get();
        m[0] += 1;
        m[1..].iter_mut().zip(self.0).for_each(|(m, w)| *m += w);
        MERGED.set(m);
    }
}

/// The blocks of a table that is being written which are in the cache
/// already: they replace warm ones, which go with the old table. (Without
/// it all that was read often was read from the file again after each
/// compaction.) If nothing comes of the table they are forgotten.
pub(crate) struct Early {
    pub table: u64,
    blocks: u32,
}

impl Early {
    pub fn new() -> Early {
        MERGED.set([0; 5]);
        Early { table: next_table_uid(), blocks: 0 }
    }
    /// Block `i` is made of what was merged since the last one; `packed`: as
    /// it goes to the file, without the checksum.
    pub fn block(&mut self, i: usize, data: &[u8], packed: &[u8]) {
        let [all, there, used, open, open_used] = MERGED.replace([0; 5]);
        let most = |n: u32| n * 2 >= all;
        // (All 0: a flush.)
        if there == 0 || !most(there) {
            return;
        }
        let Some(b) = Page::copied(data).map(Arc::new) else { return };
        let kept = Cache::kept(&b, packed);
        let open = (most(open) && matches!(kept, Kept::Packed(_))).then(|| (b, most(open_used)));
        global().put((self.table, i as u32), open, Some((kept, most(used))));
        self.blocks = i as u32 + 1;
    }
    /// The table is there, and forgets them itself when it goes.
    pub fn keep(mut self) -> u64 {
        self.blocks = 0;
        self.table
    }
}

impl Drop for Early {
    fn drop(&mut self) {
        global().forget(self.table, self.blocks);
    }
}

/// A process-unique number for each opened table: cache keys never collide,
/// even across stores in one process or a table id reused after a wipe.
pub fn next_table_uid() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blk(n: usize) -> Block {
        Arc::new(Page::of(&(0..n).map(|i| crate::table::Rec { key: vec![i as u8; 100], ver: 1, val: Some(vec![0; 836]) }).collect::<Vec<_>>()))
    }

    #[test]
    fn scanning_a_cold_block_does_not_displace_a_hot_one() {
        let b = blk(1);
        let c = Cache {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            capacity: AtomicU64::new(SHARDS as u64 * 2 * block_bytes(&b)),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            inserts: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        unpacked: AtomicU64::new(0),
        };
        let mut same = (1..).filter(|i| std::ptr::eq(c.shard((1, *i)), c.shard((1, 0))));
        let (cold, next) = (same.next().unwrap(), same.next().unwrap());
        c.insert(1, 0, b.clone());
        c.insert(1, cold, b.clone());
        assert!(c.get(1, 0).is_some());
        assert!(c.open(1, cold, Some(false)).is_some());
        c.insert(1, next, b);
        assert!(c.contains(1, 0));
        assert!(!c.contains(1, cold));
        assert!(c.contains(1, next));
    }

    #[test]
    fn hot_blocks_survive_a_stream_of_one_off_blocks() {
        let c = Cache {
            shards: (0..SHARDS).map(|_| Mutex::new(Shard::default())).collect(),
            capacity: AtomicU64::new(SHARDS as u64 * 20_000),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            inserts: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        unpacked: AtomicU64::new(0),
        };
        // ~1 KB per block: about 19 fit per shard.
        for b in 0..4u32 {
            c.insert(1, b, blk(1));
        }
        for round in 0..200u32 {
            for b in 0..4u32 {
                assert!(c.get(1, b).is_some(), "hot block {} lost in round {}", b, round);
            }
            for k in 0..50u32 {
                c.insert(2, round * 50 + k, blk(1));
            }
        }
        assert!(c.bytes() <= c.capacity());
        assert!(c.evictions.load(Ordering::Relaxed) > 0);
        c.set_capacity(0);
        assert_eq!(c.bytes(), 0, "shrinking to 0 empties the cache");
        assert!(c.get(1, 0).is_none());
    }

    fn of_size(capacity: u64) -> Cache {
        Cache {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            capacity: AtomicU64::new(capacity),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            inserts: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        unpacked: AtomicU64::new(0),
        }
    }

    fn held(c: &Cache, table: u64, blocks: u32) -> usize {
        (0..blocks).filter(|b| c.open(table, *b, None).is_some()).count()
    }

    /// What is counted is what is there.
    fn adds_up(c: &Cache) {
        fn part<T: Clone>(p: &Part<T>) {
            let sum = |small: bool| p.map.values().filter(|e| !e.main || !small).map(|e| e.bytes).sum::<u64>();
            assert_eq!((sum(false), sum(true)), (p.bytes, p.in_small));
            assert!(p.went.len() <= p.went_order.len());
            assert!(p.map.keys().all(|k| p.small.contains(k) != p.main.contains(k)));
        }
        for s in &c.shards {
            let s = s.lock().unwrap();
            part(&s.open);
            part(&s.large);
        }
        assert!(c.bytes() <= c.capacity());
    }

    /// The blocks are not asked for while the range goes by: with CLOCK one
    /// of ten times the cache took them all out.
    #[test]
    fn a_long_range_passes_by_what_was_used_twice() {
        let c = of_size(400 * block_bytes(&blk(1)));
        (0..200).for_each(|b| c.insert(1, b, blk(1)));
        (0..200).for_each(|b| assert!(c.get(1, b).is_some()));
        (0..4000).for_each(|b| c.insert(2, b, blk(1)));
        assert_eq!(held(&c, 1, 200), 200);
        adds_up(&c);
        // They have no right to stay for ever.
        for _ in 0..8 {
            (0..300).for_each(|b| if c.get(3, b).is_none() { c.insert(3, b, blk(1)) });
        }
        assert!(held(&c, 3, 300) > 200, "{} of 300", held(&c, 3, 300));
        adds_up(&c);
        c.set_capacity(c.capacity() / 4);
        adds_up(&c);
        c.forget(3, 300);
        adds_up(&c);
    }

    #[test]
    fn a_block_read_again_soon_after_it_went_stays_longer() {
        let c = of_size(400 * block_bytes(&blk(1)));
        (0..390).for_each(|b| c.insert(1, b, blk(1)));
        (0..100).for_each(|b| c.insert(2, b, blk(1)));
        let went: Vec<u32> = (0..390).filter(|b| c.open(1, *b, None).is_none()).collect();
        assert!(went.len() > 50);
        went.iter().for_each(|b| c.insert(1, *b, blk(1)));
        (100..2000).for_each(|b| c.insert(2, b, blk(1)));
        assert!(went.iter().filter(|b| c.open(1, **b, None).is_some()).count() > went.len() * 9 / 10);
        adds_up(&c);
    }

    #[test]
    fn to_look_is_no_use_and_not_counted() {
        let c = of_size(SHARDS as u64 * 3 * block_bytes(&blk(1)));
        let mut same = (1..).filter(|i| std::ptr::eq(c.shard((1, *i)), c.shard((1, 0))));
        c.insert(1, 0, blk(1));
        assert!(c.open(1, 0, None).is_some() && c.open(2, 1, None).is_none());
        for _ in 0..3 {
            c.insert(1, same.next().unwrap(), blk(1));
        }
        assert!(c.open(1, 0, None).is_none(), "the first to go");
        assert_eq!((c.hits.load(Ordering::Relaxed), c.misses.load(Ordering::Relaxed)), (0, 0));
    }

    /// Half of these pack well.
    #[test]
    fn unpacked_blocks_go_first_and_what_packs_badly_is_kept_ready() {
        let packed = [1u8; 300];
        let b = blk(8);
        let c = of_size(SHARDS as u64 * 20 * block_bytes(&b));
        let n = 20 * SHARDS as u32;
        (0..n).for_each(|i| c.keep(1, i, &b, if i % 2 == 0 { &packed } else { &[1; 7000] }));
        adds_up(&c);
        let large = |t: u64, n: u32| (0..n).filter_map(|i| c.large(t, i, None)).collect::<Vec<_>>();
        let all = large(1, n);
        assert!(all.len() as u32 > n * 9 / 10, "{} of {n}", all.len());
        let open = all.iter().filter(|k| matches!(k, Kept::Open(_))).count();
        assert!(open > 100 && all.len() - open > 100, "{open} of {}", all.len());
        // Those are not there twice, and the others take what is left.
        assert!((0..n).all(|i| i % 2 == 0 || c.open(1, i, None).is_none()));
        assert!((0..n).any(|i| c.open(1, i, None).is_some()));
        // Much more than fits: a fifth stays for unpacked ones.
        (0..40 * n).for_each(|i| c.keep(2, i, &b, &packed));
        adds_up(&c);
        for s in &c.shards {
            let s = s.lock().unwrap();
            let (least, cap) = (c.capacity() / SHARDS as u64 / OPEN, c.capacity() / SHARDS as u64);
            assert!(s.open.bytes + 2 * block_bytes(&b) > least && s.open.bytes < least + 2 * block_bytes(&b), "{} of {cap}", s.open.bytes);
        }
        c.forget(2, 40 * n);
        c.forget(1, n);
        assert_eq!((c.bytes(), large(1, n).len(), large(2, 40 * n).len()), (0, 0, 0));
    }

    #[test]
    fn a_table_that_is_gone_leaves_nothing() {
        let c = Cache {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            capacity: AtomicU64::new(1 << 30),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            inserts: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        unpacked: AtomicU64::new(0),
        };
        for b in 0..50 {
            c.insert(0, b, blk(1));
        }
        let stays = c.bytes();
        for t in 1..400 {
            for b in 0..50 {
                c.insert(t, b, blk(1));
            }
            c.forget(t, 50);
        }
        assert_eq!(c.bytes(), stays);
        let places: usize = c.shards.iter().map(|s| {
            let s = s.lock().unwrap();
            s.open.small.len() + s.open.main.len()
        }).sum();
        assert!(places <= 2 * 50 + 17 * SHARDS, "{} places for 50 blocks", places);
        assert!((0..50).all(|b| c.get(0, b).is_some()));
    }
}
