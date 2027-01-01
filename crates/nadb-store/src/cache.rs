//! Block cache: decoded table blocks kept in memory, shared by every table
//! of the process (the role of InnoDB's buffer pool).
//!
//! - Blocks are immutable (table files never change), so entries never go
//!   stale; a deleted table's blocks just stop being used and age out.
//! - CLOCK eviction per shard: a block used since the last sweep gets a
//!   second chance, so hot blocks stay while one-off reads pass through.
//! - Scan resistance is the callers' job: point reads fill the cache, long
//!   scans and compaction only look in it (see `table.rs`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::table::Page;

pub type Block = Arc<Page>;

const SHARDS: usize = 16;

struct Entry {
    block: Block,
    bytes: u64,
    used: bool,
}

#[derive(Default)]
struct Shard {
    map: HashMap<(u64, u32), Entry>,
    clock: VecDeque<(u64, u32)>,
    bytes: u64,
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
fn default_capacity() -> u64 {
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

/// Memory a decoded block takes (keys, values and per-record overhead).
pub fn block_bytes(b: &Page) -> u64 {
    b.bytes() as u64 + 96
}

impl Cache {
    fn shard(&self, key: (u64, u32)) -> &Mutex<Shard> {
        let h = key.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (key.1 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        &self.shards[(h >> 32) as usize % SHARDS]
    }

    pub fn get(&self, table: u64, block: u32) -> Option<Block> {
        let mut s = self.shard((table, block)).lock().unwrap();
        match s.map.get_mut(&(table, block)) {
            Some(e) => {
                e.used = true;
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(e.block.clone())
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// A range may borrow a block, but should not give every block in
    /// the range a second chance at the expense of frequently used ones.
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

    pub fn insert(&self, table: u64, block: u32, b: Block) {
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
        while s.bytes + bytes > cap {
            let Some(k) = s.clock.pop_front() else { break };
            let second_chance = match s.map.get_mut(&k) {
                Some(e) if e.used => {
                    e.used = false;
                    true
                }
                Some(_) => false,
                None => continue,
            };
            if second_chance {
                s.clock.push_back(k);
            } else if let Some(e) = s.map.remove(&k) {
                s.bytes -= e.bytes;
                self.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
        s.bytes += bytes;
        s.map.insert((table, block), Entry { block: b, bytes, used: false });
        s.clock.push_back((table, block));
        self.inserts.fetch_add(1, Ordering::Relaxed);
    }

    /// The blocks `0..blocks` of a table that is gone: nobody asks for them
    /// again, and until the whole cache was full nothing took them out (a
    /// table of eight rows, written all the time, filled memory for hours).
    pub fn forget(&self, table: u64, blocks: u32) {
        for b in 0..blocks {
            let mut s = self.shard((table, b)).lock().unwrap();
            let Some(e) = s.map.remove(&(table, b)) else { continue };
            s.bytes -= e.bytes;
            // (Their places in the clock go when half of it is such places.)
            if s.clock.len() > 2 * s.map.len() + 16 {
                let Shard { map, clock, .. } = &mut *s;
                clock.retain(|k| map.contains_key(k));
                clock.shrink_to(2 * map.len() + 16);
            }
        }
    }

    /// Change the size; a smaller size evicts down to it at once.
    pub fn set_capacity(&self, bytes: u64) {
        self.capacity.store(bytes, Ordering::SeqCst);
        let cap = bytes / SHARDS as u64;
        for sh in &self.shards {
            let mut s = sh.lock().unwrap();
            while s.bytes > cap {
                let Some(k) = s.clock.pop_front() else { break };
                if let Some(e) = s.map.remove(&k) {
                    s.bytes -= e.bytes;
                    self.evictions.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    pub fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.shards.iter().map(|s| s.lock().unwrap().bytes).sum()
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
        let places: usize = c.shards.iter().map(|s| s.lock().unwrap().clock.len()).sum();
        assert!(places <= 2 * 50 + 17 * SHARDS, "{} places in the clock for 50 blocks", places);
        assert!((0..50).all(|b| c.get(0, b).is_some()));
    }
}
