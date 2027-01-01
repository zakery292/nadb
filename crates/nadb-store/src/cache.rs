//! Block cache: decoded table blocks kept in memory, shared by every table
//! of the process (the role of InnoDB's buffer pool).
//!
//! - Blocks are immutable (table files never change), so entries never go
//!   stale; a deleted table's blocks just stop being used and age out.
//! - Every block begins in a small part, a tenth of the room, and goes from
//!   there to the main part only if it was used again, so what is read once
//!   passes by what is used often (S3-FIFO). One that went from the small
//!   part and is soon read again begins in the main part.
//! - Of a long range only the first blocks stay (`keeps`).
//! - A compaction only looks in it, and that is not counted and is no use.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::table::Page;

pub type Block = Arc<Page>;

const SHARDS: usize = 16;

struct Entry {
    block: Block,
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

type Key = (u64, u32);

#[derive(Default)]
struct Shard {
    map: HashMap<Key, Entry>,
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

impl Shard {
    /// Take blocks out until no more than `most` bytes are left; gives how many.
    fn make_room(&mut self, most: u64, cap: u64) -> u64 {
        let (mut out, mut looks) = (0, 0);
        while self.bytes > most {
            let small = self.in_small > cap / SMALL || self.main.is_empty();
            let Some(k) = (if small { self.small.pop_front() } else { self.main.pop_front() }) else { break };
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
            (out, looks) = (out + 1, 0);
            if small && self.went.insert(k) {
                self.went_order.push_back(k);
            }
        }
        while self.went_order.len() > self.map.len() {
            self.went_order.pop_front().map(|k| self.went.remove(&k));
        }
        out
    }

    fn remove(&mut self, k: &Key) -> bool {
        let Some(e) = self.map.remove(k) else { return false };
        self.bytes -= e.bytes;
        if !e.main {
            self.in_small -= e.bytes;
        }
        true
    }
}

pub struct Cache {
    shards: Vec<Mutex<Shard>>,
    capacity: AtomicU64,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub inserts: AtomicU64,
    pub evictions: AtomicU64,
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
    })
}

/// Memory a decoded block takes: its records, where they begin, and its
/// places in the cache.
pub fn block_bytes(b: &Page) -> u64 {
    b.bytes() as u64 + 256
}

impl Cache {
    fn shard(&self, key: (u64, u32)) -> &Mutex<Shard> {
        let h = key.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (key.1 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        &self.shards[(h >> 32) as usize % SHARDS]
    }

    pub fn get(&self, table: u64, block: u32) -> Option<Block> {
        let b = self.used(table, block);
        self.misses.fetch_add(b.is_none() as u64, Ordering::Relaxed);
        b
    }

    /// `get`, but a block that is not there is not counted.
    pub(crate) fn used(&self, table: u64, block: u32) -> Option<Block> {
        let mut s = self.shard((table, block)).lock().unwrap();
        let e = s.map.get_mut(&(table, block))?;
        e.used = (e.used + 1).min(OFTEN);
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(e.block.clone())
    }

    /// A long range may borrow a block, but that is no use of it (`keeps`).
    pub(crate) fn for_scan(&self, table: u64, block: u32) -> Option<Block> {
        let key = (table, block);
        let s = self.shard(key).lock().unwrap();
        let page = s.map.get(&key)?.block.clone();
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(page)
    }

    /// A hint for where to stop reading ahead. Do not hold the page or
    /// count a hit until the scan actually reaches it.
    pub(crate) fn contains(&self, table: u64, block: u32) -> bool {
        let key = (table, block);
        self.shard(key).lock().unwrap().map.contains_key(&key)
    }

    /// Is it there, and was it used since it came? Not counted, and no use of it.
    fn warmth(&self, table: u64, block: u32) -> (u32, u32) {
        let key = (table, block);
        self.shard(key).lock().unwrap().map.get(&key).map_or((0, 0), |e| (1, (e.main || e.used > 0) as u32))
    }

    /// Is it there? Not counted, and no use of it.
    pub(crate) fn peek(&self, table: u64, block: u32) -> Option<Block> {
        let key = (table, block);
        self.shard(key).lock().unwrap().map.get(&key).map(|e| e.block.clone())
    }

    /// Does a range use the cache as a read by key does, when its statement
    /// has looked into so many blocks? No more than half the small part: what
    /// comes after that would only push out what it read before, and what
    /// others read. None: it is not for a statement.
    pub(crate) fn keeps(&self, looked: Option<u64>) -> bool {
        looked.is_some_and(|n| n.saturating_mul(16 << 10) <= self.capacity.load(Ordering::Relaxed) / SMALL / 2)
    }

    pub fn insert(&self, table: u64, block: u32, b: Block) {
        self.put(table, block, b, false)
    }

    /// `often`: it begins in the main part.
    fn put(&self, table: u64, block: u32, b: Block, often: bool) {
        let bytes = block_bytes(&b);
        let mut s = self.shard((table, block)).lock().unwrap();
        // Read the size under the shard lock: a concurrent shrink takes every
        // shard lock after storing the new size, so it cannot be missed here.
        let cap = self.capacity.load(Ordering::SeqCst) / SHARDS as u64;
        if bytes > cap {
            return;
        }
        if s.map.contains_key(&(table, block)) {
            return;
        }
        let out = s.make_room(cap - bytes, cap);
        self.evictions.fetch_add(out, Ordering::Relaxed);
        let main = often || s.went.contains(&(table, block));
        s.bytes += bytes;
        if main {
            s.main.push_back((table, block));
        } else {
            s.in_small += bytes;
            s.small.push_back((table, block));
        }
        s.map.insert((table, block), Entry { block: b, bytes, used: 0, main });
        self.inserts.fetch_add(1, Ordering::Relaxed);
    }

    /// The blocks `0..blocks` of a table that is gone: nobody asks for them
    /// again, and until the whole cache was full nothing took them out (a
    /// table of eight rows, written all the time, filled memory for hours).
    pub fn forget(&self, table: u64, blocks: u32) {
        for b in 0..blocks {
            let mut s = self.shard((table, b)).lock().unwrap();
            if !s.remove(&(table, b)) {
                continue;
            }
            // (Their places in the order go when half of it is such places.)
            if s.small.len() + s.main.len() > 2 * s.map.len() + 16 {
                let Shard { map, small, main, .. } = &mut *s;
                for order in [small, main] {
                    order.retain(|k| map.contains_key(k));
                    order.shrink_to(2 * map.len() + 16);
                }
            }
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
        self.shards.iter().map(|s| s.lock().unwrap().bytes).sum()
    }
}

thread_local! {
    /// Records a compaction on this thread has read since it wrote its last
    /// block: all, those from blocks in the cache, those from used ones.
    static MERGED: std::cell::Cell<[u32; 3]> = const { std::cell::Cell::new([0; 3]) };
}

/// Where a compaction reads now.
#[derive(Clone, Copy, Default)]
pub(crate) struct Warmth(u32, u32);

impl Warmth {
    pub fn of(table: u64, block: u32) -> Warmth {
        let (there, used) = global().warmth(table, block);
        Warmth(there, used)
    }
    /// It has read a record.
    pub fn record(self) {
        let [all, there, used] = MERGED.get();
        MERGED.set([all + 1, there + self.0, used + self.1]);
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
        MERGED.set([0; 3]);
        Early { table: next_table_uid(), blocks: 0 }
    }
    /// Block `i` is made of what was merged since the last one.
    pub fn block(&mut self, i: usize, data: &[u8]) {
        let [all, there, used] = MERGED.replace([0; 3]);
        // (All 0: a flush.)
        if there == 0 || there * 2 < all {
            return;
        }
        if let Some(b) = Page::copied(data) {
            global().put(self.table, i as u32, Arc::new(b), used * 2 >= all);
            self.blocks = i as u32 + 1;
        }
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
        };
        let mut same = (1..).filter(|i| std::ptr::eq(c.shard((1, *i)), c.shard((1, 0))));
        let (cold, next) = (same.next().unwrap(), same.next().unwrap());
        c.insert(1, 0, b.clone());
        c.insert(1, cold, b.clone());
        assert!(c.get(1, 0).is_some());
        assert!(c.for_scan(1, cold).is_some());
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
        }
    }

    fn held(c: &Cache, table: u64, blocks: u32) -> usize {
        (0..blocks).filter(|b| c.peek(table, *b).is_some()).count()
    }

    /// What is counted is what is there.
    fn adds_up(c: &Cache) {
        for s in &c.shards {
            let s = s.lock().unwrap();
            let sum = |small: bool| s.map.values().filter(|e| !e.main || !small).map(|e| e.bytes).sum::<u64>();
            assert_eq!((sum(false), sum(true)), (s.bytes, s.in_small));
            assert!(s.went.len() <= s.went_order.len());
            assert!(s.map.keys().all(|k| s.small.contains(k) != s.main.contains(k)));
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
        let went: Vec<u32> = (0..390).filter(|b| c.peek(1, *b).is_none()).collect();
        assert!(went.len() > 50);
        went.iter().for_each(|b| c.insert(1, *b, blk(1)));
        (100..2000).for_each(|b| c.insert(2, b, blk(1)));
        assert!(went.iter().filter(|b| c.peek(1, **b).is_some()).count() > went.len() * 9 / 10);
        adds_up(&c);
    }

    #[test]
    fn to_look_is_no_use_and_not_counted() {
        let c = of_size(SHARDS as u64 * 3 * block_bytes(&blk(1)));
        let mut same = (1..).filter(|i| std::ptr::eq(c.shard((1, *i)), c.shard((1, 0))));
        c.insert(1, 0, blk(1));
        assert!(c.peek(1, 0).is_some() && c.peek(2, 1).is_none());
        for _ in 0..3 {
            c.insert(1, same.next().unwrap(), blk(1));
        }
        assert!(c.peek(1, 0).is_none(), "the first to go");
        assert_eq!((c.hits.load(Ordering::Relaxed), c.misses.load(Ordering::Relaxed)), (0, 0));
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
            s.small.len() + s.main.len()
        }).sum();
        assert!(places <= 2 * 50 + 17 * SHARDS, "{} places for 50 blocks", places);
        assert!((0..50).all(|b| c.get(0, b).is_some()));
    }
}
