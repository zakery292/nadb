//! Immutable sorted table files (doc 07 §3).
//!
//! File: data blocks (records, then a u64 checksum of the block), then the
//! block index, then the bloom filter, then a 72-byte footer.
//! Record order: key ascending, version descending.
//! Record: u32 klen, key, u64 version, u8 flag (1 = value, 0 = tombstone), [u32 vlen, value].

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Version = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rec {
    pub key: Vec<u8>,
    pub ver: Version,
    pub val: Option<Vec<u8>>,
}

/// Engine order: key ascending, then version descending (newest first).
pub fn order(ak: &[u8], av: Version, bk: &[u8], bv: Version) -> Ordering {
    ak.cmp(bk).then(bv.cmp(&av))
}

pub fn fnv64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

const MAGIC: u64 = u64::from_le_bytes(*b"NADBSST1");
const FOOTER: u64 = 72;
const BLOCK: usize = 4096;
const BLOOM_K: u64 = 7;

struct IdxEntry {
    key: Vec<u8>,
    ver: Version,
    off: u64,
    len: u32,
}

pub struct Table {
    pub id: u64,
    file: File,
    index: Vec<IdxEntry>,
    bloom: Vec<u64>,
    pub count: u64,
    pub min_ver: Version,
    pub max_ver: Version,
    pub size: u64,
}

pub fn table_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{:06}.sst", id))
}

fn bloom_bits(h: u64, i: u64, nbits: u64) -> u64 {
    let h2 = h.rotate_left(32) | 1;
    h.wrapping_add(i.wrapping_mul(h2)) % nbits
}

fn corrupt(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Write records (already in engine order) as table `id`. Returns None if
/// there were no records (no file is left behind).
pub fn write_table(dir: &Path, id: u64, recs: impl Iterator<Item = Rec>) -> io::Result<Option<Table>> {
    let tmp = dir.join(format!("{:06}.sst.tmp", id));
    let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    let mut off = 0u64;
    let mut synced = 0u64;
    let mut block: Vec<u8> = Vec::with_capacity(BLOCK + 512);
    let mut first: Option<(Vec<u8>, Version)> = None;
    let mut index = Vec::new();
    let mut hashes = Vec::new();
    let mut last_key: Option<Vec<u8>> = None;
    let (mut count, mut min_ver, mut max_ver) = (0u64, u64::MAX, 0u64);
    let mut prev: Option<(Vec<u8>, Version)> = None;

    fn finish_block(w: &mut impl Write, block: &mut Vec<u8>, first: &mut Option<(Vec<u8>, Version)>, index: &mut Vec<IdxEntry>, off: &mut u64) -> io::Result<()> {
        w.write_all(block)?;
        w.write_all(&fnv64(block).to_le_bytes())?;
        let (key, ver) = first.take().expect("block without a first record");
        index.push(IdxEntry { key, ver, off: *off, len: block.len() as u32 });
        *off += block.len() as u64 + 8;
        block.clear();
        Ok(())
    }

    for r in recs {
        if let Some((pk, pv)) = &prev {
            assert_eq!(order(pk, *pv, &r.key, r.ver), Ordering::Less, "table records out of order");
        }
        prev = Some((r.key.clone(), r.ver));
        if first.is_none() {
            first = Some((r.key.clone(), r.ver));
        }
        if last_key.as_deref() != Some(&r.key[..]) {
            hashes.push(fnv64(&r.key));
            last_key = Some(r.key.clone());
        }
        block.extend_from_slice(&(r.key.len() as u32).to_le_bytes());
        block.extend_from_slice(&r.key);
        block.extend_from_slice(&r.ver.to_le_bytes());
        match &r.val {
            Some(v) => {
                block.push(1);
                block.extend_from_slice(&(v.len() as u32).to_le_bytes());
                block.extend_from_slice(v);
            }
            None => block.push(0),
        }
        count += 1;
        min_ver = min_ver.min(r.ver);
        max_ver = max_ver.max(r.ver);
        if block.len() >= BLOCK {
            finish_block(&mut w, &mut block, &mut first, &mut index, &mut off)?;
            // Push data to disk as we go: a multi-GB merge left as dirty pages makes
            // every fsync on the machine (the Raft hard state included) wait behind it.
            if off - synced >= 8 << 20 {
                w.flush()?;
                w.get_ref().sync_data()?;
                synced = off;
            }
        }
    }
    if !block.is_empty() {
        finish_block(&mut w, &mut block, &mut first, &mut index, &mut off)?;
    }
    if count == 0 {
        drop(w);
        fs::remove_file(&tmp)?;
        return Ok(None);
    }

    let words = ((hashes.len() as u64 * 10).max(64)).div_ceil(64);
    let nbits = words * 64;
    let mut bloom = vec![0u64; words as usize];
    for &h in &hashes {
        for i in 0..BLOOM_K {
            let b = bloom_bits(h, i, nbits);
            bloom[(b / 64) as usize] |= 1 << (b % 64);
        }
    }
    let mut meta = Vec::new();
    meta.extend_from_slice(&(index.len() as u32).to_le_bytes());
    for e in &index {
        meta.extend_from_slice(&(e.key.len() as u32).to_le_bytes());
        meta.extend_from_slice(&e.key);
        meta.extend_from_slice(&e.ver.to_le_bytes());
        meta.extend_from_slice(&e.off.to_le_bytes());
        meta.extend_from_slice(&e.len.to_le_bytes());
    }
    let index_len = meta.len() as u64;
    for word in &bloom {
        meta.extend_from_slice(&word.to_le_bytes());
    }
    let bloom_len = meta.len() as u64 - index_len;
    w.write_all(&meta)?;
    for v in [off, index_len, off + index_len, bloom_len, count, min_ver, max_ver, fnv64(&meta), MAGIC] {
        w.write_all(&v.to_le_bytes())?;
    }
    w.flush()?;
    w.get_ref().sync_all()?;
    drop(w);
    fs::rename(&tmp, table_path(dir, id))?;
    File::open(dir)?.sync_all()?;
    open_table(dir, id).map(Some)
}

pub fn open_table(dir: &Path, id: u64) -> io::Result<Table> {
    let file = File::open(table_path(dir, id))?;
    let size = file.metadata()?.len();
    if size < FOOTER {
        return Err(corrupt("table shorter than its footer"));
    }
    let mut foot = [0u8; FOOTER as usize];
    file.read_exact_at(&mut foot, size - FOOTER)?;
    let f: Vec<u64> = foot.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let (index_off, index_len, bloom_off, bloom_len, count, min_ver, max_ver, sum, magic) = (f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7], f[8]);
    if magic != MAGIC || bloom_off != index_off + index_len || bloom_off + bloom_len + FOOTER != size || bloom_len % 8 != 0 || bloom_len == 0 {
        return Err(corrupt("table footer is invalid"));
    }
    let mut meta = vec![0u8; (index_len + bloom_len) as usize];
    file.read_exact_at(&mut meta, index_off)?;
    if fnv64(&meta) != sum {
        return Err(corrupt("table index checksum mismatch"));
    }
    let mut p = 0usize;
    let rd = |p: &mut usize, n: usize| -> io::Result<&[u8]> {
        if *p + n > index_len as usize {
            return Err(corrupt("table index truncated"));
        }
        let s = &meta[*p..*p + n];
        *p += n;
        Ok(s)
    };
    let n = u32::from_le_bytes(rd(&mut p, 4)?.try_into().unwrap()) as usize;
    let mut index = Vec::with_capacity(n);
    for _ in 0..n {
        let kl = u32::from_le_bytes(rd(&mut p, 4)?.try_into().unwrap()) as usize;
        let key = rd(&mut p, kl)?.to_vec();
        let ver = u64::from_le_bytes(rd(&mut p, 8)?.try_into().unwrap());
        let off = u64::from_le_bytes(rd(&mut p, 8)?.try_into().unwrap());
        let len = u32::from_le_bytes(rd(&mut p, 4)?.try_into().unwrap());
        if off + len as u64 + 8 > index_off {
            return Err(corrupt("table block outside the data area"));
        }
        index.push(IdxEntry { key, ver, off, len });
    }
    let bloom = meta[index_len as usize..].chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    Ok(Table { id, file, index, bloom, count, min_ver, max_ver, size })
}

impl Table {
    pub fn may_contain(&self, key: &[u8]) -> bool {
        let nbits = self.bloom.len() as u64 * 64;
        let h = fnv64(key);
        (0..BLOOM_K).all(|i| {
            let b = bloom_bits(h, i, nbits);
            self.bloom[(b / 64) as usize] & (1 << (b % 64)) != 0
        })
    }

    fn read_block(&self, i: usize) -> io::Result<Vec<Rec>> {
        let e = &self.index[i];
        let mut buf = vec![0u8; e.len as usize + 8];
        self.file.read_exact_at(&mut buf, e.off)?;
        let (data, sum) = buf.split_at(e.len as usize);
        if fnv64(data) != u64::from_le_bytes(sum.try_into().unwrap()) {
            return Err(corrupt("block checksum mismatch"));
        }
        let mut out = Vec::new();
        let mut p = 0usize;
        let take = |p: &mut usize, n: usize| -> io::Result<&[u8]> {
            if *p + n > data.len() {
                return Err(corrupt("block record truncated"));
            }
            let s = &data[*p..*p + n];
            *p += n;
            Ok(s)
        };
        while p < data.len() {
            let kl = u32::from_le_bytes(take(&mut p, 4)?.try_into().unwrap()) as usize;
            let key = take(&mut p, kl)?.to_vec();
            let ver = u64::from_le_bytes(take(&mut p, 8)?.try_into().unwrap());
            let val = match take(&mut p, 1)?[0] {
                0 => None,
                1 => {
                    let vl = u32::from_le_bytes(take(&mut p, 4)?.try_into().unwrap()) as usize;
                    Some(take(&mut p, vl)?.to_vec())
                }
                _ => return Err(corrupt("bad record flag")),
            };
            out.push(Rec { key, ver, val });
        }
        Ok(out)
    }

    /// Iterate from the first record at or after (key, version) in engine order.
    pub fn seek(self: &Arc<Self>, key: &[u8], ver: Version) -> TableIter {
        let i = self.index.partition_point(|e| order(&e.key, e.ver, key, ver) != Ordering::Greater).saturating_sub(1);
        let mut recs = self.load(i);
        let skip = recs.iter().position(|r| order(&r.key, r.ver, key, ver) != Ordering::Less).unwrap_or(recs.len());
        recs.drain(..skip);
        TableIter { t: self.clone(), next_block: i + 1, recs: recs.into_iter() }
    }

    pub fn iter(self: &Arc<Self>) -> TableIter {
        self.seek(&[], u64::MAX)
    }

    /// Newest version of `key` at or below `at`, if this table holds one.
    pub fn get(self: &Arc<Self>, key: &[u8], at: Version) -> Option<Rec> {
        if self.min_ver > at || !self.may_contain(key) {
            return None;
        }
        self.seek(key, at).next().filter(|r| r.key == key)
    }

    fn load(&self, i: usize) -> Vec<Rec> {
        if i >= self.index.len() {
            return Vec::new();
        }
        // Fail-stop: a block that changed under us must never become a wrong answer.
        self.read_block(i).unwrap_or_else(|e| panic!("nadb-store: table {:06} block {}: {}; refusing to continue", self.id, i, e))
    }
}

pub struct TableIter {
    t: Arc<Table>,
    next_block: usize,
    recs: std::vec::IntoIter<Rec>,
}

impl Iterator for TableIter {
    type Item = Rec;
    fn next(&mut self) -> Option<Rec> {
        loop {
            if let Some(r) = self.recs.next() {
                return Some(r);
            }
            if self.next_block >= self.t.index.len() {
                return None;
            }
            self.recs = self.t.load(self.next_block).into_iter();
            self.next_block += 1;
        }
    }
}
