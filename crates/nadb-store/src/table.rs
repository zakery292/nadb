//! Immutable sorted table files (doc 07 §3), format 2.
//!
//! File: data blocks, then the block index, then the bloom filter, then the
//! table's last key, then an 80-byte footer.
//! Behind the last entry of the index, one bit for each block: the block
//! before it ends with another key (`apart.rs`). Files of nadb 0.1.2 and
//! before have none, and that nadb reads over them.
//! Block on disk: u8 codec (raw or LZ4, and which checksum), u32 raw length,
//! payload, then a u64 checksum of everything before it in the block.
//! Records inside a raw block: u32 klen, key, u64 version, u8 flag
//! (1 = value, 0 = tombstone), [u32 vlen, value].
//! Record order: key ascending, version descending. All versions of one key
//! stay in one file (`write_tables` splits only between keys), so a level of
//! files with disjoint key ranges holds each key in exactly one file.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtOrd};
use std::sync::{Arc, Mutex};

use crate::{apart, disk};
use crate::still::Still;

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

/// Blocks read from table files since start, and the bytes (on disk): in
/// status, to see what reads cost.
pub static BLOCKS_READ: AtomicU64 = AtomicU64::new(0);
pub static BLOCK_BYTES_READ: AtomicU64 = AtomicU64::new(0);

pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"NADBSST2");
const OLD_MAGIC: u64 = u64::from_le_bytes(*b"NADBSST1");
pub(crate) const FOOTER: u64 = 80;
/// Raw bytes per block before compression.
pub(super) const BLOCK: usize = 16 << 10;
const BLOOM_K: u64 = 7;
/// Codecs. The first two are read only: their checksum is `fnv64`, a byte at
/// a time, which cost a scan as much as unpacking did.
const RAW_FNV: u8 = 0;
const LZ4_FNV: u8 = 1;
const RAW: u8 = 2;
const LZ4: u8 = 3;
/// Most a scan reads from a file at once.
const AHEAD: usize = 256 << 10;
/// A block larger than this (it holds a large value) is read when its first
/// record is wanted and not before: the block index has that one's key.
pub(crate) const WIDE: usize = 64 << 10;

/// Block checksum: four lanes of 64-bit words. Each step is reversible, so
/// damage within one word (8 bytes) always changes the result, and any other
/// does but for one in about 2^64.
fn sum64(data: &[u8]) -> u64 {
    const P: [u64; 4] = [0x9e37_79b1_85eb_ca87, 0xc2b2_ae3d_27d4_eb4f, 0x1656_67b1_9e37_79f9, 0x85eb_ca77_c2b2_ae63];
    let mut h = P;
    let mut words = data.chunks_exact(32);
    for w in &mut words {
        for i in 0..4 {
            h[i] = (h[i] ^ u64::from_le_bytes(w[i * 8..i * 8 + 8].try_into().unwrap())).wrapping_mul(P[i]).rotate_left(29);
        }
    }
    let mut t = data.len() as u64;
    for x in h {
        t = (t ^ x).wrapping_mul(P[0]).rotate_left(31);
    }
    for &b in words.remainder() {
        t = (t ^ b as u64).wrapping_mul(P[1]).rotate_left(27);
    }
    t ^ (t >> 32)
}

struct IdxEntry {
    key: Vec<u8>,
    ver: Version,
    off: u64,
    /// On-disk length without the trailing checksum.
    len: u32,
}

pub struct Table {
    /// Only this open handle keeps the marker alive. Views share the handle.
    pub(crate) unlinked: Arc<std::sync::atomic::AtomicBool>,
    pub id: u64,
    /// Process-unique: the block cache key (ids repeat across stores).
    uid: u64,
    file: File,
    index: Vec<IdxEntry>,
    /// See `apart.rs`; empty: not known (yet).
    apart: std::sync::OnceLock<Vec<u64>>,
    /// Blocks with one record, a large one: the index says all that is in
    /// them but the value. Known where this process wrote or read the block;
    /// empty: none is.
    lone: std::sync::OnceLock<Box<[AtomicU64]>>,
    /// As in the file: no other table has the same.
    foot: [u8; FOOTER as usize],
    bloom: Vec<u64>,
    pub count: u64,
    pub min_ver: Version,
    pub max_ver: Version,
    pub size: u64,
    pub first_key: Vec<u8>,
    pub last_key: Vec<u8>,
    /// See `slim.rs`.
    slim: Arc<crate::slim::Slot>,
    /// Of a companion: the table it belongs to.
    pub(crate) whole: std::sync::OnceLock<std::sync::Weak<Table>>,
}

impl Drop for Table {
    fn drop(&mut self) {
        crate::cache::global().forget(self.uid, self.index.len() as u32);
    }
}

pub fn table_name(id: u64) -> String {
    format!("{:06}.sst", id)
}

pub fn table_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(table_name(id))
}

fn bloom_bits(h: u64, i: u64, nbits: u64) -> u64 {
    let h2 = h.rotate_left(32) | 1;
    h.wrapping_add(i.wrapping_mul(h2)) % nbits
}

fn corrupt(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Builds one table file from records given in engine order.
pub struct TableWriter {
    dir: PathBuf,
    id: u64,
    name: String,
    tmp: PathBuf,
    w: BufWriter<disk::File>,
    off: u64,
    synced: u64,
    block: Vec<u8>,
    first: Option<(Vec<u8>, Version)>,
    index: Vec<IdxEntry>,
    /// Of the open block: another key than the last one before it?
    parts: bool,
    apart: Vec<u64>,
    /// Wide blocks with one record.
    lone: Vec<usize>,
    hashes: Vec<u64>,
    last_key: Option<Vec<u8>>,
    prev_ver: Version,
    count: u64,
    min_ver: Version,
    max_ver: Version,
    /// (A companion has none.)
    early: Option<crate::cache::Early>,
}

impl TableWriter {
    pub fn new(dir: &Path, id: u64) -> io::Result<TableWriter> {
        let w = TableWriter::named(dir, id, table_name(id))?;
        Ok(TableWriter { early: Some(crate::cache::Early::new()), ..w })
    }

    pub(crate) fn named(dir: &Path, id: u64, name: String) -> io::Result<TableWriter> {
        let tmp = dir.join(format!("{name}.tmp"));
        Ok(TableWriter {
            dir: dir.to_path_buf(),
            id,
            name,
            w: BufWriter::with_capacity(1 << 20, disk::File::create(&tmp)?),
            tmp,
            off: 0,
            synced: 0,
            block: Vec::with_capacity(BLOCK + 512),
            first: None,
            index: Vec::new(),
            parts: false,
            apart: Vec::new(),
            lone: Vec::new(),
            hashes: Vec::new(),
            last_key: None,
            prev_ver: 0,
            count: 0,
            min_ver: u64::MAX,
            max_ver: 0,
            early: None,
        })
    }

    /// Bytes written so far (compressed), plus the open block.
    pub fn bytes(&self) -> u64 {
        self.off + self.block.len() as u64
    }

    /// The key of the last record added.
    pub fn last_key(&self) -> Option<&[u8]> {
        self.last_key.as_deref()
    }

    pub fn add(&mut self, r: &Rec) -> io::Result<()> {
        if let Some(pk) = &self.last_key {
            assert_eq!(order(pk, self.prev_ver, &r.key, r.ver), Ordering::Less, "table records out of order");
        }
        // A large value has a block of its own: who wants the small records
        // beside it does not read it with them.
        let wide = r.val.as_ref().is_some_and(|v| v.len() > WIDE);
        if wide && !self.block.is_empty() {
            self.finish_block()?;
        }
        if self.first.is_none() {
            self.first = Some((r.key.clone(), r.ver));
            self.parts = self.last_key.as_deref() != Some(&r.key[..]);
        }
        if self.last_key.as_deref() != Some(&r.key[..]) {
            self.hashes.push(fnv64(&r.key));
            self.last_key = Some(r.key.clone());
        }
        self.prev_ver = r.ver;
        put_record(&mut self.block, r);
        self.count += 1;
        self.min_ver = self.min_ver.min(r.ver);
        self.max_ver = self.max_ver.max(r.ver);
        if self.block.len() >= BLOCK {
            if wide {
                self.lone.push(self.index.len());
            }
            self.finish_block()?;
            // Push data to disk as we go: a multi-GB merge left as dirty pages makes
            // every fsync on the machine (the Raft hard state included) wait behind it.
            if self.off - self.synced >= 8 << 20 {
                self.w.flush()?;
                crate::waits::TABLE_SYNCS.time(|| self.w.get_ref().sync_data())?;
                self.synced = self.off;
            }
        }
        Ok(())
    }

    fn finish_block(&mut self) -> io::Result<()> {
        let packed = lz4_flex::block::compress(&self.block);
        let (codec, payload): (u8, &[u8]) = if packed.len() + 64 < self.block.len() { (LZ4, &packed) } else { (RAW, &self.block) };
        let mut disk = Vec::with_capacity(payload.len() + 5);
        disk.push(codec);
        disk.extend_from_slice(&(self.block.len() as u32).to_le_bytes());
        disk.extend_from_slice(payload);
        self.w.write_all(&disk)?;
        self.w.write_all(&sum64(&disk).to_le_bytes())?;
        let (key, ver) = self.first.take().expect("block without a first record");
        if let Some(e) = &mut self.early {
            e.block(self.index.len(), &self.block, &disk);
        }
        apart::note(&mut self.apart, self.index.len(), self.parts);
        self.index.push(IdxEntry { key, ver, off: self.off, len: disk.len() as u32 });
        self.off += disk.len() as u64 + 8;
        self.block.clear();
        self.block.shrink_to(WIDE);
        Ok(())
    }

    /// Seal the file (durable, renamed into place). None if it holds no
    /// records (no file is left behind).
    pub fn finish(mut self) -> io::Result<Option<Table>> {
        let (dir, id) = (Still::from(&self.dir), self.id);
        if !self.block.is_empty() {
            self.finish_block()?;
        }
        let (early, lone) = (self.early.take(), std::mem::take(&mut self.lone));
        if !self.seal(&[])? {
            return Ok(None);
        }
        let mut t = open_table(&dir, id)?;
        if let Some(e) = early {
            t.uid = e.keep();
        }
        lone.into_iter().for_each(|i| t.is_lone(i));
        Ok(Some(t))
    }

    /// It is not wanted after all: no file is left behind.
    pub(crate) fn give_up(self) {
        drop(self.w);
        let _ = disk::remove_file(&self.tmp);
    }

    /// `finish` with `tail` behind the footer. False: it holds no records.
    pub(crate) fn seal(mut self, tail: &[u8]) -> io::Result<bool> {
        if !self.block.is_empty() {
            self.finish_block()?;
        }
        if self.count == 0 {
            drop(self.w);
            disk::remove_file(&self.tmp)?;
            return Ok(false);
        }
        let words = ((self.hashes.len() as u64 * 10).max(64)).div_ceil(64);
        let nbits = words * 64;
        let mut bloom = vec![0u64; words as usize];
        for &h in &self.hashes {
            for i in 0..BLOOM_K {
                let b = bloom_bits(h, i, nbits);
                bloom[(b / 64) as usize] |= 1 << (b % 64);
            }
        }
        let mut meta = Vec::new();
        meta.extend_from_slice(&(self.index.len() as u32).to_le_bytes());
        for e in &self.index {
            meta.extend_from_slice(&(e.key.len() as u32).to_le_bytes());
            meta.extend_from_slice(&e.key);
            meta.extend_from_slice(&e.ver.to_le_bytes());
            meta.extend_from_slice(&e.off.to_le_bytes());
            meta.extend_from_slice(&e.len.to_le_bytes());
        }
        apart::put(&mut meta, &self.apart);
        let index_len = meta.len() as u64;
        for word in &bloom {
            meta.extend_from_slice(&word.to_le_bytes());
        }
        let bloom_len = meta.len() as u64 - index_len;
        let last = self.last_key.take().unwrap_or_default();
        meta.extend_from_slice(&last);
        let off = self.off;
        self.w.write_all(&meta)?;
        for v in [off, index_len, off + index_len, bloom_len, last.len() as u64, self.count, self.min_ver, self.max_ver, fnv64(&meta), MAGIC] {
            self.w.write_all(&v.to_le_bytes())?;
        }
        self.w.write_all(tail)?;
        self.w.flush()?;
        crate::waits::TABLE_SYNCS.time(|| self.w.get_ref().sync_all())?;
        drop(self.w);
        disk::rename(&self.tmp, &self.dir.join(&self.name))?;
        // (A companion may as well not be there.)
        if tail.is_empty() {
            disk::sync_dir(&self.dir)?;
        }
        Ok(true)
    }
}

/// A small file, durable, under its name only once it is whole.
pub(crate) fn write_whole(dir: &Path, name: &str, b: &[u8]) -> io::Result<bool> {
    let tmp = dir.join(format!("{name}.tmp"));
    let mut f = disk::File::create(&tmp)?;
    f.write_all(b)?;
    f.sync_all()?;
    drop(f);
    disk::rename(&tmp, &dir.join(name))?;
    Ok(true)
}

/// A record as it lies in a block.
pub(crate) fn put_record(b: &mut Vec<u8>, r: &Rec) {
    b.extend_from_slice(&(r.key.len() as u32).to_le_bytes());
    b.extend_from_slice(&r.key);
    b.extend_from_slice(&r.ver.to_le_bytes());
    match &r.val {
        Some(v) => {
            b.push(1);
            b.extend_from_slice(&(v.len() as u32).to_le_bytes());
            b.extend_from_slice(v);
        }
        None => b.push(0),
    }
}

pub(crate) fn each_record(data: &[u8], f: &mut dyn FnMut(Rec)) -> io::Result<()> {
    let mut p = 0;
    while p < data.len() {
        let (key, ver, val) = record(data, &mut p)?;
        f(Rec { key: key.to_vec(), ver, val: val.map(<[u8]>::to_vec) });
    }
    Ok(())
}

/// Write records (already in engine order) as table `id`. Returns None if
/// there were no records (no file is left behind).
pub fn write_table(dir: &Path, id: u64, recs: impl Iterator<Item = Rec>) -> io::Result<Option<Table>> {
    let mut w = Both::new(dir, id)?;
    for r in recs {
        w.add(&r)?;
    }
    w.finish()
}

/// A table and its companion (`slim.rs`).
struct Both {
    t: TableWriter,
    beside: Option<crate::slim::Beside>,
}

impl Both {
    fn new(dir: &Path, id: u64) -> io::Result<Both> {
        Ok(Both { t: TableWriter::new(dir, id)?, beside: crate::slim::Beside::of_new(dir, id) })
    }
    fn add(&mut self, r: &Rec) -> io::Result<()> {
        self.t.add(r)?;
        if let Some(b) = &mut self.beside {
            b.add(&self.t.dir, r, self.t.bytes());
        }
        Ok(())
    }
    fn finish(mut self) -> io::Result<Option<Table>> {
        let dir = self.t.dir.clone();
        let t = self.t.finish();
        match (&t, self.beside.take()) {
            (Ok(Some(t)), Some(b)) => b.finish(&dir, t),
            (_, b) => b.into_iter().for_each(|mut b| b.give_up()),
        }
        t
    }
}

/// Write records (engine order) as a run of tables of about `target` bytes
/// each, numbered from `ids`. A file closes only between two keys, so the
/// files have disjoint key ranges.
pub fn write_tables(dir: &Path, ids: &AtomicU64, recs: impl Iterator<Item = Rec>, target: u64) -> io::Result<Vec<Table>> {
    let mut out = Vec::new();
    let mut w: Option<Both> = None;
    for r in recs {
        if let Some(cur) = &w {
            if cur.t.bytes() >= target && cur.t.last_key() != Some(&r.key[..]) {
                if let Some(t) = w.take().unwrap().finish()? {
                    out.push(t);
                }
            }
        }
        if w.is_none() {
            w = Some(Both::new(dir, ids.fetch_add(1, AtOrd::SeqCst))?);
        }
        w.as_mut().unwrap().add(&r)?;
    }
    if let Some(cur) = w {
        if let Some(t) = cur.finish()? {
            out.push(t);
        }
    }
    Ok(out)
}

pub fn open_table(dir: &Still, id: u64) -> io::Result<Table> {
    let t = open_named(dir, &table_name(id), id, None)?;
    if let Some(s) = crate::slim::beside(dir, id, &t.foot) {
        t.set_slim(s, dir.path());
    }
    Ok(t)
}

/// `end`: where the table ends, if something lies behind it.
pub(crate) fn open_named(dir: &Still, name: &str, id: u64, end: Option<u64>) -> io::Result<Table> {
    let file = dir.open(name)?;
    let size = end.unwrap_or(file.metadata()?.len());
    if size >= 8 {
        let mut m = [0u8; 8];
        file.read_exact_at(&mut m, size - 8)?;
        if u64::from_le_bytes(m) == OLD_MAGIC {
            return Err(corrupt("table is in store format 1 (before leveled compaction): wipe this node's data and restore or catch up again"));
        }
        if m[..7] == MAGIC.to_le_bytes()[..7] && u64::from_le_bytes(m) != MAGIC {
            return Err(crate::unknown_format("table", Some(u64::from_le_bytes(m)), MAGIC));
        }
    }
    if size < FOOTER {
        return Err(corrupt("table shorter than its footer"));
    }
    let mut foot = [0u8; FOOTER as usize];
    file.read_exact_at(&mut foot, size - FOOTER)?;
    let f: Vec<u64> = foot.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let (index_off, index_len, bloom_off, bloom_len, last_len, count, min_ver, max_ver, sum, magic) = (f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7], f[8], f[9]);
    if magic != MAGIC || bloom_off != index_off + index_len || bloom_off + bloom_len + last_len + FOOTER != size || bloom_len % 8 != 0 || bloom_len == 0 {
        return Err(corrupt("table footer is invalid"));
    }
    let mut meta = vec![0u8; (index_len + bloom_len + last_len) as usize];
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
    if index.is_empty() {
        return Err(corrupt("table has no blocks"));
    }
    let known = apart::take(&meta[p..index_len as usize], n).or_else(|| apart::beside(dir, id, &foot, n));
    let b0 = index_len as usize;
    let bloom = meta[b0..b0 + bloom_len as usize].chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let last_key = meta[b0 + bloom_len as usize..].to_vec();
    let first_key = index[0].key.clone();
    if last_key < first_key {
        return Err(corrupt("table key range is inverted"));
    }
    Ok(Table { id, unlinked: Default::default(), uid: crate::cache::next_table_uid(), file, index, apart: known.map(Into::into).unwrap_or_default(), lone: Default::default(), foot, bloom, count, min_ver, max_ver, size, first_key, last_key, slim: Default::default(), whole: Default::default() })
}

/// Check a block as read from disk and unpack it into `out`.
pub(crate) fn unpack(block: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    let (disk, sum) = block.split_at(block.len() - 8);
    let want = match disk.first() {
        Some(&(RAW_FNV | LZ4_FNV)) => fnv64(disk),
        _ => sum64(disk),
    };
    if want != u64::from_le_bytes(sum.try_into().unwrap()) {
        return Err(corrupt("block checksum mismatch"));
    }
    if disk.len() < 5 {
        return Err(corrupt("block header truncated"));
    }
    let raw_len = u32::from_le_bytes(disk[1..5].try_into().unwrap()) as usize;
    crate::cpu::bytes(raw_len.saturating_sub(block.len()));
    open(disk, out)
}

/// Unpack a block whose checksum is known to be right.
fn open(disk: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    let raw_len = u32::from_le_bytes(disk[1..5].try_into().unwrap()) as usize;
    let len = match disk[0] {
        RAW | RAW_FNV => {
            out.clear();
            out.extend_from_slice(&disk[5..]);
            out.len()
        }
        LZ4 | LZ4_FNV => {
            out.resize(raw_len, 0);
            lz4_flex::block::decompress_into(&disk[5..], out).map_err(|_| corrupt("block does not decompress"))?
        }
        _ => return Err(corrupt("unknown block codec")),
    };
    if len != raw_len {
        return Err(corrupt("block length mismatch"));
    }
    Ok(())
}

/// Borrow the fields so a key scan can step over values without copying them.
fn record<'a>(data: &'a [u8], p: &mut usize) -> io::Result<(&'a [u8], Version, Option<&'a [u8]>)> {
    let mut take = |n: usize| -> io::Result<&'a [u8]> {
        let s = data.get(*p..*p + n).ok_or_else(|| corrupt("block record truncated"))?;
        *p += n;
        Ok(s)
    };
    let kl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
    let key = take(kl)?;
    let ver = u64::from_le_bytes(take(8)?.try_into().unwrap());
    let val = match take(1)?[0] {
        0 => None,
        1 => {
            let vl = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
            Some(take(vl)?)
        }
        _ => return Err(corrupt("bad record flag")),
    };
    Ok((key, ver, val))
}

/// The key of a block's last record.
pub(crate) fn last_key_in(data: &[u8]) -> io::Result<&[u8]> {
    let (mut p, mut key) = (0, None);
    while p < data.len() {
        key = Some(record(data, &mut p)?.0);
    }
    key.ok_or_else(|| corrupt("block is empty"))
}

static STOP: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// What to do when a table cannot be read any more, before the panic: a
/// server stops at once. (The panic alone was caught with those of queries:
/// the statement failed, and the node went on as a healthy one. P342.)
pub fn stop_with(f: fn(&str)) {
    let _ = STOP.set(f);
}

/// Fail-stop: a block that changed under us must never become a wrong answer.
#[cold]
fn broken(table: u64, block: usize, e: &io::Error) -> ! {
    let said = format!("nadb-store: table {:06} block {}: {}; refusing to continue", table, block, e);
    if let Some(f) = STOP.get() {
        f(&said);
    }
    panic!("{}", said)
}

/// A block unpacked: its bytes as they are in the file, and where each record
/// begins. (One piece of memory: a key looked for is compared with some of
/// its records, and each of those on its own was a wait for memory.)
#[derive(Default)]
pub struct Page {
    data: Vec<u8>,
    at: Vec<u32>,
}

// A reader often evicts a block allocated by a different reader. Returning
// each buffer to its allocating arena can leave hundreds of MiB of free
// memory there. Pass the common sizes straight to the next reader instead.
// A block ends after the record that crossed 16 KiB. Bound the spares to
// 32 of each size (under 7 MiB in all), even after a cache shrink.
const SIZES: [usize; 8] = [16, 17, 18, 19, 20, 24, 32, 64];
static SPARES: [Mutex<Vec<Vec<u8>>>; SIZES.len()] = [const { Mutex::new(Vec::new()) }; SIZES.len()];

fn buffer(len: usize) -> Vec<u8> {
    if len >= BLOCK {
        if let Some(i) = SIZES.iter().position(|&kb| len <= kb * 1024) {
            let spare = SPARES[i].lock().unwrap().pop();
            return spare.unwrap_or_else(|| Vec::with_capacity(SIZES[i] * 1024));
        }
    }
    Vec::new()
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(i) = SIZES.iter().position(|&kb| self.data.capacity() == kb * 1024) {
            let mut spare = SPARES[i].lock().unwrap();
            if spare.len() < 32 {
                self.data.clear();
                spare.push(std::mem::take(&mut self.data));
            }
        }
    }
}

impl Page {
    /// Every record is read once here: what is asked later is there.
    fn new(data: Vec<u8>) -> io::Result<Page> {
        let (mut at, mut p) = (Vec::new(), 0);
        while p < data.len() {
            at.push(p as u32);
            record(&data, &mut p)?;
        }
        at.shrink_to_fit();
        Ok(Page { data, at })
    }

    /// Of a block that is being written. None: it is not as it should be (who
    /// reads the file will say so).
    pub(crate) fn copied(block: &[u8]) -> Option<Page> {
        let mut data = buffer(block.len());
        data.extend_from_slice(block);
        Page::new(data).ok()
    }

    #[cfg(test)]
    pub fn of(recs: &[Rec]) -> Page {
        let mut data = Vec::new();
        for r in recs {
            data.extend_from_slice(&(r.key.len() as u32).to_le_bytes());
            data.extend_from_slice(&r.key);
            data.extend_from_slice(&r.ver.to_le_bytes());
            data.push(r.val.is_some() as u8);
            if let Some(v) = &r.val {
                data.extend_from_slice(&(v.len() as u32).to_le_bytes());
                data.extend_from_slice(v);
            }
        }
        Page::new(data).expect("made well")
    }

    pub fn bytes(&self) -> usize {
        self.data.capacity() + self.at.capacity() * 4
    }

    pub fn len(&self) -> usize {
        self.at.len()
    }

    /// Key and version of record `i`.
    pub fn key(&self, i: usize) -> (&[u8], Version) {
        let p = self.at[i] as usize;
        let k = p + 4 + u32::from_le_bytes(self.data[p..p + 4].try_into().unwrap()) as usize;
        (&self.data[p + 4..k], u64::from_le_bytes(self.data[k..k + 8].try_into().unwrap()))
    }

    /// Its value; None: a delete.
    pub fn val(&self, i: usize) -> Option<&[u8]> {
        let mut p = self.at[i] as usize;
        record(&self.data, &mut p).expect("read before").2
    }

    fn rec(&self, i: usize) -> Rec {
        let (key, ver) = self.key(i);
        Rec { key: key.to_vec(), ver, val: self.val(i).map(<[u8]>::to_vec) }
    }

    /// The first record from `from` on that is not `before`, as
    /// `partition_point`; quick when it is near.
    fn first_not(&self, from: usize, before: impl Fn(&[u8], Version) -> bool) -> usize {
        from + first_not(&self.at[from..], |&p| {
            let p = p as usize;
            let k = p + 4 + u32::from_le_bytes(self.data[p..p + 4].try_into().unwrap()) as usize;
            before(&self.data[p + 4..k], u64::from_le_bytes(self.data[k..k + 8].try_into().unwrap()))
        })
    }

    /// The same, wherever it is.
    fn partition(&self, before: impl Fn(&[u8], Version) -> bool) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let (k, v) = self.key(mid);
            if before(k, v) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// One disjoint run of tables. Keep only the current unpacked block and
/// reuse the caller's key buffer. What it reads stays in the cache as for
/// any range (`Cache::keeps`).
pub(super) struct Keys<'a> {
    tables: &'a [Arc<Table>],
    block: usize,
    /// Either borrow an immutable page or unpack into our own buffer.
    cached: Option<crate::cache::Block>,
    data: Vec<u8>,
    pos: usize,
    /// Blocks as read from the file, up to `ahead_end`, the next one at
    /// `ahead_pos`; twice as many each time, so a short read stays short.
    ahead: Vec<u8>,
    ahead_pos: usize,
    ahead_end: usize,
    more: usize,
    /// Of the current record, in the current block.
    val: std::ops::Range<usize>,
    /// The current record is the first of `block`, which is not read yet.
    due: bool,
}

impl<'a> Keys<'a> {
    fn bytes(&self) -> &[u8] {
        self.cached.as_ref().map_or(&self.data, |b| &b.data)
    }

    /// The current record's value (empty for a delete).
    pub fn val(&self) -> &[u8] {
        &self.bytes()[self.val.clone()]
    }

    pub fn new(tables: &'a [Arc<Table>], start: &[u8]) -> Self {
        let tables = &tables[tables.partition_point(|t| t.last_key.as_slice() < start)..];
        let block = tables.first().map_or(0, |t| t.block_at(start, Version::MAX));
        Self { tables, block, cached: None, data: Vec::new(), pos: 0, ahead: Vec::new(), ahead_pos: 0, ahead_end: block, more: 1, val: 0..0, due: false }
    }

    /// Before the first `next`: step over what is below `start` in the first
    /// block. Searched, not walked: a block holds hundreds of index entries,
    /// and a short range walked over half of them in each run.
    pub fn skip_to(&mut self, start: &[u8]) {
        let Some(t) = self.tables.first() else { return };
        if self.block >= t.index.len() || t.on_disk(self.block) > WIDE {
            return; // (`next` says what comes, without reading it.)
        }
        self.turn(t);
        // (Not kept, so without the places of its records: `next` walks.)
        if let Some(b) = &self.cached {
            self.pos = b.at.get(b.partition(|k, _| k < start)).map_or(b.data.len(), |&p| p as usize);
        }
    }

    /// Go on in the block that holds (key, version), if that is not this one:
    /// a key written 100,000 times fills many (P262).
    pub fn goto(&mut self, key: &[u8], ver: Version) {
        let Some(t) = self.tables.first() else { return };
        let block = t.block_at(key, ver);
        if block >= self.block + usize::from(self.due) {
            self.due = false;
            self.cached = None;
            self.data.clear();
            (self.block, self.pos, self.ahead_end, self.more) = (block, 0, block, 1);
        }
    }

    /// The next record: its version, and whether it is live. None for that:
    /// it is the first of a wide block, which only `open` reads. (Of many
    /// runs read side by side each held such a block, packed and unpacked.)
    pub fn next(&mut self, key: &mut Vec<u8>) -> Option<(Version, Option<bool>)> {
        // Past a record nobody wanted.
        if self.due && self.tables[0].lone(self.block) {
            self.due = false;
            if self.block < self.ahead_end {
                self.ahead_pos += self.tables[0].on_disk(self.block);
            } else {
                self.ahead_end += 1;
            }
            self.block += 1;
        } else if self.due {
            self.open();
        }
        while self.pos == self.bytes().len() {
            // (Not kept until this run's next turn, nor as spare room.)
            if self.bytes().len() > WIDE || self.data.capacity() > 2 * WIDE {
                (self.cached, self.data, self.pos, self.val) = (None, Vec::new(), 0, 0..0);
            }
            let t = self.tables.first()?;
            if self.block == t.index.len() {
                self.tables = &self.tables[1..];
                self.block = 0;
                self.ahead_end = 0;
                continue;
            }
            if t.on_disk(self.block) > WIDE {
                self.cached = None;
                self.data.clear();
                (self.pos, self.val) = (0, 0..0);
                let (k, ver) = t.starts(self.block);
                key.clear();
                key.extend_from_slice(k);
                self.due = true;
                return Some((ver, None));
            }
            self.turn(t);
        }
        #[cfg(test)]
        tests::WALKED.set(tests::WALKED.get() + 1);
        let mut pos = self.pos;
        let (k, ver, _) = self.record(&mut pos);
        key.clear();
        key.extend_from_slice(k);
        Some((ver, Some(self.step(pos))))
    }

    /// Is the record there that `next` gave, not a delete? Reads its block.
    pub fn open(&mut self) -> bool {
        self.due = false;
        self.turn(&self.tables[0]);
        if self.ahead_pos >= self.ahead.len() && self.ahead.capacity() > WIDE {
            self.ahead = Vec::new();
        }
        let mut pos = self.pos;
        self.record(&mut pos);
        if pos == self.bytes().len() {
            self.tables[0].is_lone(self.block - 1);
        }
        self.step(pos)
    }

    fn record(&self, pos: &mut usize) -> (&[u8], Version, Option<&[u8]>) {
        record(self.bytes(), pos).unwrap_or_else(|e| broken(self.tables[0].id, self.block - 1, &e))
    }

    /// Past the current record, which ends at `pos`; is it live?
    fn step(&mut self, pos: usize) -> bool {
        let val = self.record(&mut self.pos.clone()).2.map(<[u8]>::len);
        // A record ends with its value.
        self.val = pos - val.unwrap_or(0)..pos;
        self.pos = pos;
        val.is_some()
    }

    /// Unpack the next block of `t`, the first table.
    fn turn(&mut self, t: &Table) {
        crate::cpu::visited();
        self.cached = None;
        let cache = crate::cache::global();
        let (keep, key) = (cache.keeps(crate::cpu::looked()), self.block as u32);
        let mut read = Ok(());
        if self.block == self.ahead_end {
            if let Some(b) = t.cached(self.block, Some(keep)) {
                // The same per-block budget as read_blocks plus unpack.
                crate::cpu::bytes(b.data.len().max(t.on_disk(self.block)));
                self.cached = Some(b);
                self.pos = 0;
                self.block += 1;
                self.ahead_end = self.block;
                return;
            }
            self.ahead_pos = 0;
            read = t.read_blocks(self.block, self.more, &mut self.ahead).map(|n| {
                cache.missed(n);
                self.ahead_end = self.block + n;
                self.more = (n * 2).max(1);
            });
        }
        let len = t.on_disk(self.block);
        if keep {
            // (As it is in the cache, if it gets there.)
            let raw = self.ahead.get(self.ahead_pos + 1..self.ahead_pos + 5).map_or(0, |n| u32::from_le_bytes(n.try_into().unwrap()));
            self.data = buffer(raw as usize);
        }
        match read.and_then(|()| unpack(&self.ahead[self.ahead_pos..self.ahead_pos + len], &mut self.data)) {
            Ok(()) => {
                let packed = self.ahead_pos..self.ahead_pos + len - 8;
                self.ahead_pos += len;
                if keep {
                    let b = Page::new(std::mem::take(&mut self.data)).unwrap_or_else(|e| broken(t.id, self.block, &e));
                    let b = Arc::new(b);
                    cache.keep(t.uid, key, &b, &self.ahead[packed]);
                    self.cached = Some(b);
                }
            }
            Err(e) => {
                self.data = t.mended(self.block, &e);
                (self.ahead_end, self.more) = (self.block + 1, 1); // read anew from the next on
            }
        }
        self.block += 1;
        self.pos = 0;
    }
}

impl Table {
    /// Which blocks have their first key in (start, end).
    pub(super) fn blocks_in(&self, start: &[u8], end: &[u8]) -> std::ops::Range<usize> {
        let from = self.index.partition_point(|e| e.key.as_slice() <= start);
        from..from + first_not(&self.index[from..], |e| e.key.as_slice() < end)
    }

    /// The first key of block `i`.
    pub(super) fn first_of(&self, i: usize) -> &[u8] {
        &self.index[i].key
    }

    /// About how many bytes of the file are in [start, end): whole blocks.
    /// (Not records: a block holds a few rows or hundreds of index entries.)
    pub(super) fn about(&self, start: &[u8], end: &[u8]) -> u64 {
        self.about_less(start, end, 0)
    }

    /// `about`, less so many blocks.
    pub(super) fn about_less(&self, start: &[u8], end: &[u8], less: usize) -> u64 {
        let from = self.index.partition_point(|e| e.key.as_slice() < start);
        // (Most ranges end near where they start.)
        let blocks = first_not(&self.index[from..], |e| e.key.as_slice() < end).saturating_sub(less) as u64;
        (blocks as u128 * self.size as u128 / self.index.len().max(1) as u128) as u64
    }

    /// How many records are in [start, end), without the blocks at its ends.
    pub(super) fn at_least(&self, start: &[u8], end: &[u8]) -> usize {
        let at = |key: &[u8]| self.index.partition_point(|e| e.key.as_slice() < key);
        let blocks = at(end).saturating_sub(at(start) + 1);
        (blocks as u128 * self.count as u128 / self.index.len().max(1) as u128) as usize
    }

    pub fn may_contain(&self, key: &[u8]) -> bool {
        let nbits = self.bloom.len() as u64 * 64;
        let h = fnv64(key);
        (0..BLOOM_K).all(|i| {
            let b = bloom_bits(h, i, nbits);
            self.bloom[(b / 64) as usize] & (1 << (b % 64)) != 0
        })
    }

    /// Key ranges of the two tables share at least one key.
    pub fn overlaps(&self, lo: &[u8], hi: &[u8]) -> bool {
        self.first_key.as_slice() <= hi && self.last_key.as_slice() >= lo
    }

    /// Read all of it: is every block as it was written, and every record there?
    pub(super) fn check(&self) -> io::Result<()> {
        let mut n = 0;
        for i in 0..self.index.len() {
            n += Page::new(self.block_data(i)?.1)?.len() as u64;
        }
        if n != self.count {
            return Err(corrupt("table has another number of records than its footer says"));
        }
        Ok(())
    }

    /// Read up to `want` blocks from block `i` on, as they are on disk, in
    /// one go. Only range visitors ask for several. A cached page ends
    /// the batch. The visitor checks again when it reaches that page.
    fn read_blocks(&self, i: usize, want: usize, buf: &mut Vec<u8>) -> io::Result<usize> {
        let from = self.index[i].off;
        let (mut n, mut len) = (0, 0);
        for e in self.index[i..].iter().take(want) {
            let end = len + e.len as usize + 8;
            if n > 0 && (end > AHEAD || e.off != from + len as u64
                || crate::cache::global().contains(self.uid, (i + n) as u32)) {
                break;
            }
            (n, len) = (n + 1, end);
        }
        crate::cpu::bytes(len);
        buf.resize(len, 0);
        if crate::cpu::may_wait() {
            let read = |buf: &mut [u8]| crate::cpu::reading(|| crate::waits::TABLE_READS.time(|| self.file.read_exact_at(buf, from)));
            // Not with a slot for long reads in hand: on two CPUs there is
            // one, and all others stood behind whoever waited for the disk.
            if !crate::cpu::has_slot() || crate::cpu::cannot_tell() {
                read(buf)?;
            } else if !crate::cpu::reading(|| self.try_read(buf, from)) {
                crate::cpu::from_disk(|| read(buf))?;
            }
        } else if !self.try_read(buf, from) {
            crate::cpu::would_wait();
        }
        crate::cpu::has_read(n);
        BLOCKS_READ.fetch_add(n as u64, AtOrd::Relaxed);
        BLOCK_BYTES_READ.fetch_add(len as u64, AtOrd::Relaxed);
        Ok(n)
    }

    /// Read it only if the system has it in memory. False too where it cannot
    /// tell (some file systems), and for an error: who may wait finds it.
    fn try_read(&self, buf: &mut [u8], from: u64) -> bool {
        #[cfg(test)]
        if tests::NOT_IN_MEMORY.get() {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        const PREADV2: i64 = 327;
        #[cfg(target_arch = "aarch64")]
        const PREADV2: i64 = 286;
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            use std::os::fd::AsRawFd;
            const RWF_NOWAIT: i64 = 8;
            unsafe extern "C" {
                fn syscall(n: i64, ...) -> i64;
            }
            let part = io::IoSliceMut::new(buf); // (laid out as an iovec)
            let got = unsafe { syscall(PREADV2, self.file.as_raw_fd() as i64, &part as *const io::IoSliceMut, 1i64, from as i64, 0i64, RWF_NOWAIT) };
            got == part.len() as i64
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = (buf, from);
            false
        }
    }

    /// Block `i` as it is on disk, checked and unpacked.
    fn block_data(&self, i: usize) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let mut buf = Vec::new();
        self.read_blocks(i, 1, &mut buf)?;
        // Only a hint for a bounded allocation. unpack checks the block.
        let size = buf.get(1..5).ok_or_else(|| corrupt("block header truncated"))?;
        let mut data = buffer(u32::from_le_bytes(size.try_into().unwrap()) as usize);
        unpack(&buf, &mut data)?;
        Ok((buf, data))
    }

    /// Block `i` from the cache. `count`: as for `Cache::open`; that it is not
    /// there is for the caller to count.
    fn cached(&self, i: usize, count: Option<bool>) -> Option<crate::cache::Block> {
        let (cache, i) = (crate::cache::global(), i as u32);
        if let Some(b) = cache.open(self.uid, i, count) {
            return Some(b);
        }
        let packed = match cache.large(self.uid, i, count)? {
            crate::cache::Kept::Open(b) => return Some(b),
            crate::cache::Kept::Packed(b) => b,
        };
        let size = u32::from_le_bytes(packed[1..5].try_into().unwrap()) as usize;
        crate::cpu::bytes(size);
        let mut data = buffer(size);
        open(&packed, &mut data).unwrap_or_else(|e| broken(self.id, i as usize, &e));
        let b = Arc::new(Page::new(data).unwrap_or_else(|e| broken(self.id, i as usize, &e)));
        if count == Some(true) {
            cache.insert(self.uid, i, b.clone());
        }
        Some(b)
    }

    /// The block to begin in for the first record at or after (key, version).
    fn block_at(&self, key: &[u8], ver: Version) -> usize {
        self.begin(self.index.partition_point(|e| order(&e.key, e.ver, key, ver) != Ordering::Greater), key)
    }

    /// The same, `next` being the first block that begins after (key,
    /// version). What is looked for may be in the block before that. Not if
    /// `next` begins with this key and the block before surely ends with
    /// another. (Rows of 64 KB have a block each: without this every read of
    /// one read two.)
    fn begin(&self, next: usize, key: &[u8]) -> usize {
        let here = self.index.get(next).is_some_and(|e| e.key == key) && self.apart.get().is_some_and(|a| apart::is(a, next));
        // (Nor if all that is in that one is another key's large value.)
        let past = next.checked_sub(1).is_some_and(|i| self.index[i].key != key && self.lone(i));
        if here || past { next } else { next.saturating_sub(1) }
    }

    /// Is a large value all there is in block `i`, for all that is known?
    fn lone(&self, i: usize) -> bool {
        self.lone.get().is_some_and(|l| l[i / 64].load(AtOrd::Relaxed) >> (i % 64) & 1 == 1)
    }

    fn is_lone(&self, i: usize) {
        let l = self.lone.get_or_init(|| (0..self.index.len().div_ceil(64)).map(|_| AtomicU64::new(0)).collect());
        l[i / 64].fetch_or(1 << (i % 64), AtOrd::Relaxed);
    }

    pub(crate) fn blocks(&self) -> usize {
        self.index.len()
    }

    pub(crate) fn begins(&self, i: usize) -> &[u8] {
        &self.index[i].key
    }

    pub(crate) fn on_disk(&self, i: usize) -> usize {
        self.index[i].len as usize + 8
    }

    pub(crate) fn foot(&self) -> &[u8] {
        &self.foot
    }

    pub(crate) fn is_gone(&self) -> bool {
        self.unlinked.load(AtOrd::Acquire)
    }

    pub(crate) fn set_apart(&self, bits: Vec<u64>) {
        let _ = self.apart.set(bits);
    }

    /// Blocks from `i` on as they are on disk, about `most` bytes of them;
    /// gives how many. Past the cache, and not counted as a read of a query.
    pub(crate) fn piece(&self, i: usize, most: usize, buf: &mut Vec<u8>) -> io::Result<usize> {
        let from = self.index[i].off;
        let mut n = 0;
        while n == 0 || self.index.get(i + n).is_some_and(|e| ((e.off - from) as usize + e.len as usize) < most) {
            n += 1;
        }
        let last = &self.index[i + n - 1];
        buf.resize((last.off - from) as usize + last.len as usize + 8, 0);
        self.file.read_exact_at(buf, from)?;
        Ok(n)
    }

    #[cfg(test)]
    pub(crate) fn bits(&self) -> Option<Vec<u64>> {
        self.apart.get().cloned()
    }

    /// Is it known which blocks part two keys?
    pub(crate) fn parts_known(&self) -> bool {
        self.apart.get().is_some()
    }

    /// Iterate from the first record at or after (key, version) in engine
    /// order. The blocks go through the block cache, and stay there if
    /// the statement has not read very much (`Cache::keeps`).
    pub fn seek(self: &Arc<Self>, key: &[u8], ver: Version) -> TableIter {
        let i = self.block_at(key, ver);
        let blk = self.load(i, Fill::Yes);
        let pos = blk.partition(|k, v| order(k, v, key, ver) == Ordering::Less);
        let mut it = TableIter { next_block: i + 1, blk, pos, ..self.iter() };
        it.retain();
        it.release();
        it
    }

    /// Every record.
    pub fn iter(self: &Arc<Self>) -> TableIter {
        TableIter { t: self.clone(), next_block: 0, blk: Arc::default(), pos: 0, fill: Fill::Range, warm: Default::default(), kept: None, resume: None }
    }

    // An index entry tells us enough to queue a block from its start.
    // Only a seek into the middle needs a read before the first turn.
    fn for_merge(self: &Arc<Self>, key: &[u8], ver: Version) -> TableIter {
        let i = self.block_at(key, ver);
        let mut it = TableIter { next_block: i, ..self.iter() };
        if let Some(e) = self.index.get(i).filter(|e| order(&e.key, e.ver, key, ver).is_lt()) {
            let _work = crate::merge_memory::block(e.len as usize + 8);
            it.load();
            it.pos = it.blk.partition(|k, v| order(k, v, key, ver).is_lt());
            it.release();
        }
        it
    }

    /// Every record, for a compaction: uses cached blocks but adds none.
    pub fn merging(self: &Arc<Self>) -> TableIter {
        TableIter { fill: Fill::No, ..self.iter() }
    }

    /// Newest version of `key` at or below `at`, if this table holds one
    /// (its value None: a delete).
    pub fn get(self: &Arc<Self>, key: &[u8], at: Version) -> Option<(Version, Option<Vec<u8>>)> {
        if self.min_ver > at || key < self.first_key.as_slice() || key > self.last_key.as_slice() || !self.may_contain(key) {
            return None;
        }
        // Records are in (key asc, version desc) order: the first record at
        // or after (key, at) is the newest visible version if its key matches.
        // It may be the first record of the next block.
        let mut i = self.block_at(key, at);
        loop {
            let blk = self.load(i, Fill::Yes);
            let p = blk.partition(|k, v| order(k, v, key, at) == Ordering::Less);
            if p < blk.len() {
                let (k, ver) = blk.key(p);
                return (k == key).then(|| (ver, blk.val(p).map(<[u8]>::to_vec)));
            }
            i += 1;
            if i >= self.index.len() {
                return None;
            }
        }
    }

    /// Show `f` the records from `start` on, by block and place, until it
    /// says false; true: the table ended first. None: a wide block is next.
    pub(super) fn walk(&self, start: &[u8], f: &mut impl FnMut(&crate::cache::Block, usize) -> bool) -> Option<bool> {
        let first = self.block_at(start, Version::MAX);
        for i in first..self.index.len() {
            if self.on_disk(i) > WIDE {
                return None;
            }
            let blk = self.load(i, if i == first { Fill::Yes } else { Fill::Range });
            let from = if i == first { blk.partition(|k, _| k < start) } else { 0 };
            if !(from..blk.len()).all(|n| f(&blk, n)) {
                return Some(false);
            }
        }
        Some(true)
    }

    /// `get` for keys asked in rising order: `spot` is where the last one
    /// was, and keys close together find their block there, without the
    /// filter, the block index and the cache. Some: the version visible at
    /// `at`, itself None if that one is a delete.
    pub fn get_on(self: &Arc<Self>, key: &[u8], at: Version, spot: &mut Option<Spot>) -> Option<Option<Vec<u8>>> {
        if self.min_ver > at || key < self.first_key.as_slice() || key > self.last_key.as_slice() {
            return None;
        }
        let before = |k: &[u8], v: Version| order(k, v, key, at) == Ordering::Less;
        let mut last = spot.take().filter(|s| s.uid == self.uid);
        let here = last.as_ref().is_some_and(|s| s.blk.len().checked_sub(1).is_some_and(|n| s.blk.key(n).0 >= key));
        if !here {
            if !self.may_contain(key) {
                *spot = last;
                return None;
            }
            let from = last.as_ref().map_or(0, |s| s.i);
            let i = self.begin(from + first_not(&self.index[from..], |e| order(&e.key, e.ver, key, at) != Ordering::Greater), key);
            last = Some(Spot { uid: self.uid, i, blk: self.load(i, Fill::Yes), pos: 0 });
        }
        let mut s = last?;
        loop {
            s.pos = s.blk.first_not(s.pos, before);
            if s.pos < s.blk.len() {
                let found = (s.blk.key(s.pos).0 == key).then(|| s.blk.val(s.pos).map(<[u8]>::to_vec));
                *spot = Some(s);
                return found;
            }
            // (As in `get`: it may be the first record of the next block.)
            if s.i + 1 >= self.index.len() {
                return None;
            }
            s = Spot { uid: self.uid, i: s.i + 1, blk: self.load(s.i + 1, Fill::Yes), pos: 0 };
        }
    }

    /// A block that cannot be read: of a companion made again from the table
    /// it belongs to, of a table itself the end.
    #[cold]
    fn mended(&self, i: usize, e: &io::Error) -> Vec<u8> {
        let Some(b) = crate::slim::again(self, i) else { broken(self.id, i, e) };
        if let Some(s) = self.whole.get().and_then(|w| w.upgrade()).and_then(|w| w.slim()) {
            if std::ptr::eq(&*s.rows, self) && !s.spoiled.swap(true, AtOrd::Relaxed) {
                eprintln!("nadb-store: {} block {i}: {e}; read from {} instead, and not used any more until it is made again", crate::slim::name(self.id), table_name(self.id));
            }
        }
        b
    }

    pub(crate) fn slim(&self) -> Option<Arc<crate::slim::Slim>> {
        self.slim.get()
    }

    /// Is there nothing to do about its companion?
    pub(crate) fn slim_known(&self) -> bool {
        self.slim.known()
    }

    pub(crate) fn set_slim(&self, s: Option<Arc<crate::slim::Slim>>, dir: &Path) {
        self.slim.set(s, dir.join(crate::slim::name(self.id)));
    }

    /// The first record of block `i`.
    pub(crate) fn starts(&self, i: usize) -> (&[u8], Version) {
        (&self.index[i].key, self.index[i].ver)
    }

    fn load(&self, i: usize, fill: Fill) -> crate::cache::Block {
        if i >= self.index.len() {
            return Arc::default();
        }
        crate::cpu::visited();
        let cache = crate::cache::global();
        let keep = fill == Fill::Yes || fill == Fill::Range && cache.keeps(crate::cpu::looked());
        let count = (fill != Fill::No).then_some(keep);
        if let Some(b) = self.cached(i, count) {
            // (One of rows costs nothing here; a large value will be copied.)
            crate::cpu::bytes(b.bytes().saturating_sub(4 * BLOCK));
            return b;
        }
        cache.missed(count.is_some() as usize);
        let read = self.block_data(i).and_then(|(packed, data)| Ok((packed, Arc::new(Page::new(data)?))));
        let b = match read {
            Ok((packed, b)) => {
                if keep {
                    cache.keep(self.uid, i as u32, &b, &packed[..packed.len() - 8]);
                }
                b
            }
            Err(e) => {
                let b = Arc::new(Page::new(self.mended(i, &e)).unwrap_or_else(|e| broken(self.id, i, &e)));
                if keep {
                    cache.insert(self.uid, i as u32, b.clone());
                }
                b
            }
        };
        b
    }
}

/// Where `Table::get_on` found its last key: the block, and the place in it.
pub struct Spot {
    uid: u64,
    i: usize,
    blk: crate::cache::Block,
    pos: usize,
}

/// `partition_point`, quick when the answer is near the start.
fn first_not<T>(v: &[T], mut is: impl FnMut(&T) -> bool) -> usize {
    let (mut lo, mut step) = (0, 1);
    while lo + step <= v.len() && is(&v[lo + step - 1]) {
        lo += step;
        step *= 2;
    }
    let hi = (lo + step - 1).min(v.len());
    lo + v[lo..hi].partition_point(is)
}

/// Records of keys below `end` in one run of disjoint tables, last first.
/// Blocks go through the cache as for `seek`.
pub fn back(tables: Vec<Arc<Table>>, end: &[u8]) -> impl Iterator<Item = Rec> {
    let mut left = tables.partition_point(|t| t.first_key.as_slice() < end);
    let end = end.to_vec();
    let mut blocks = 0; // of tables[left], still to read
    let mut blk: crate::cache::Block = Arc::default();
    let mut i = 0;
    let mut fill = Fill::Yes;
    std::iter::from_fn(move || {
        while i == 0 {
            if blocks == 0 {
                left = left.checked_sub(1)?;
                // (Of those that begin below `end`; `block_at` may give the next.)
                blocks = tables[left].index.partition_point(|e| e.key < end).max(1);
            }
            blocks -= 1;
            blk = tables[left].load(blocks, fill);
            fill = Fill::Range;
            i = blk.partition(|k, _| k < end.as_slice());
        }
        i -= 1;
        Some(blk.rec(i))
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Fill {
    /// A read by key, or where a range begins.
    Yes,
    /// What a range reads after that: as much as `Cache::keeps`.
    Range,
    /// What a compaction reads: no use of the cache.
    No,
}

pub struct TableIter {
    t: Arc<Table>,
    next_block: usize,
    blk: crate::cache::Block,
    pos: usize,
    fill: Fill,
    /// For a compaction: of this block.
    warm: crate::cache::Warmth,
    kept: Option<crate::merge_memory::Kept<'static>>,
    // If we cannot keep the rest of this block, remember where to
    // resume in it. Its next key can still enter the heap.
    resume: Option<(Vec<u8>, Version)>,
}

impl TableIter {
    fn load(&mut self) {
        if self.fill == Fill::No && self.resume.is_none() {
            self.warm = crate::cache::Warmth::of(self.t.uid, self.next_block as u32);
        }
        self.blk = self.t.load(self.next_block, self.fill);
        self.next_block += 1;
        self.resume = None;
        self.retain();
    }

    fn retain(&mut self) {
        let bytes = self.blk.bytes();
        if bytes <= WIDE {
            self.kept = crate::merge_memory::keep(bytes);
        }
    }

    fn release(&mut self) {
        if self.pos == self.blk.len() {
            if self.resume.is_some() {
                self.next_block -= 1; // the last record, left on disk
            } else {
                self.pos = 0;
            }
        } else if self.kept.is_none() {
            // A block ends at the record that crossed BLOCK. Even in an
            // older file with a huge final value its prefix fits in BLOCK.
            let last = self.blk.len() - 1;
            if self.pos < last && self.blk.bytes() > WIDE {
                let prefix = Page::copied(&self.blk.data[..self.blk.at[last] as usize]).unwrap();
                if let Some(kept) = crate::merge_memory::keep(prefix.bytes()) {
                    let (k, v) = self.blk.key(last);
                    self.resume = Some((k.to_vec(), v));
                    self.blk = Arc::new(prefix);
                    self.kept = Some(kept);
                    return;
                }
            }
            let (k, v) = self.blk.key(self.pos);
            self.resume = Some((k.to_vec(), v));
            self.next_block -= 1;
        } else {
            return;
        }
        self.blk = Arc::default();
        self.kept = None;
    }

    /// Even a small compressed block may contain a large value.
    pub(crate) fn due(&self) -> Option<(&[u8], Version)> {
        if self.pos < self.blk.len() {
            Some(self.blk.key(self.pos))
        } else if let Some((key, ver)) = &self.resume {
            Some((key, *ver))
        } else {
            self.t.index.get(self.next_block).map(|e| (e.key.as_slice(), e.ver))
        }
    }

    // The heap already has the key. Take just the winning value.
    pub(crate) fn take_due(&mut self, r: &mut Rec) {
        let _work;
        if self.blk.len() == 0 {
            _work = crate::merge_memory::block(self.t.on_disk(self.next_block));
            self.load();
            assert_eq!(self.blk.key(self.pos), (r.key.as_slice(), r.ver), "nadb-store: a block disagrees with its index");
        }
        if self.fill == Fill::No {
            self.warm.record();
        }
        r.val = self.blk.val(self.pos).map(<[u8]>::to_vec);
        self.pos += 1;
        if self.pos == self.blk.len() || self.kept.is_none() {
            self.release();
        }
    }
}

impl Iterator for TableIter {
    type Item = Rec;
    fn next(&mut self) -> Option<Rec> {
        let (key, ver) = self.due()?;
        let mut r = Rec { key: key.to_vec(), ver, val: None };
        self.take_due(&mut r);
        Some(r)
    }
}

/// Records in engine order that can be continued elsewhere.
pub trait Versions: Iterator<Item: std::borrow::Borrow<Rec>> {
    /// Go on at the first record at or after (key, version).
    fn goto(&mut self, key: &[u8], ver: Version);
}

/// Of each key its newest record at or below `at` only. A row changed ten
/// thousand times has as many records: after a few it goes past them (P253:
/// each UPDATE of such a row walked through all).
pub struct Visible<I> {
    it: I,
    at: Version,
    key: Option<Vec<u8>>,
}

const STEPS: usize = 4;

impl<I: Versions> Visible<I> {
    pub fn new(it: I, at: Version) -> Visible<I> {
        Visible { it, at, key: None }
    }
}

impl<I: Versions> Iterator for Visible<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> {
        use std::borrow::Borrow;
        let mut steps = 0;
        loop {
            let item = self.it.next()?;
            let r: &Rec = item.borrow();
            let done = self.key.as_ref() == Some(&r.key);
            if !done && r.ver <= self.at {
                self.key.get_or_insert_with(Vec::new).clone_from(&r.key);
                return Some(item);
            }
            steps += 1;
            let to = if done { 0 } else { self.at };
            if steps >= STEPS && to < r.ver {
                steps = 0;
                self.it.goto(&r.key, to);
            }
        }
    }
}

impl Versions for TableIter {
    fn goto(&mut self, key: &[u8], ver: Version) {
        *self = self.t.clone().seek(key, ver);
    }
}

impl Versions for LevelIter {
    fn goto(&mut self, key: &[u8], ver: Version) {
        self.i = self.tables.partition_point(|t| t.last_key.as_slice() < key);
        self.cur = self.tables.get(self.i).map(|t| t.for_merge(key, ver));
    }
}

/// One level of disjoint tables (sorted by key) read as a single stream,
/// opening one table at a time.
pub struct LevelIter {
    tables: Vec<Arc<Table>>,
    i: usize,
    cur: Option<TableIter>,
}

impl LevelIter {
    pub fn new(tables: Vec<Arc<Table>>, start: &[u8]) -> LevelIter {
        let i = tables.partition_point(|t| t.last_key.as_slice() < start);
        let cur = tables.get(i).map(|t| t.for_merge(start, u64::MAX));
        LevelIter { tables, i, cur }
    }

    /// Only the newest version in this input at the given time matters.
    /// Jump past long runs of updates without copying the values.
    pub(crate) fn due(&mut self, at: Version, previous: Option<&[u8]>) -> Option<(&[u8], Version)> {
        loop {
            let cur = self.cur.as_ref()?;
            if let Some((key, ver)) = cur.due() {
                let done = Some(key) == previous;
                if !done && ver <= at {
                    break;
                }
                let wanted = if done { 0 } else { at };
                // Stay on this page for nearby versions. A fresh seek for
                // each one would read the same block hundreds of times.
                if cur.pos < cur.blk.len() {
                    let pos = cur.blk.first_not(cur.pos + 1, |k, v| k == key && (done || v > wanted));
                    let cur = self.cur.as_mut().unwrap();
                    cur.pos = pos;
                    cur.release();
                } else if ver == 0 {
                    self.next();
                } else {
                    self.goto(&key.to_vec(), wanted);
                }
            } else {
                self.i += 1;
                self.cur = self.tables.get(self.i).map(|t| t.iter());
            }
        }
        self.cur.as_ref()?.due()
    }

    pub(crate) fn take_due(&mut self, r: &mut Rec) {
        self.cur.as_mut().unwrap().take_due(r);
    }
}

impl Iterator for LevelIter {
    type Item = Rec;
    fn next(&mut self) -> Option<Rec> {
        loop {
            if let Some(r) = self.cur.as_mut()?.next() {
                return Some(r);
            }
            self.i += 1;
            self.cur = Some(self.tables.get(self.i)?.iter());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// As if the system had nothing in memory.
        pub static NOT_IN_MEMORY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Records that `Keys::next` gave.
        pub static WALKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    // Older tables may have many little records before a large last
    // one. Dropping the block must not mean reading it for every key.
    #[test]
    fn one_large_last_record_does_not_force_a_read_for_each_small_one() {
        let dir = std::env::temp_dir().join(format!("nadb-mixed-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rows = (0..=100u8).map(|i| Rec {
            key: vec![i], ver: 1, val: Some(vec![i; if i < 100 { 80 } else { 60 << 10 }]),
        });
        let table = Arc::new(write_table(&dir, 1, rows.clone()).unwrap().unwrap());
        assert_eq!(table.index.len(), 1);
        let tally = Arc::new(crate::cpu::Tally::default());
        let _by = crate::cpu::tally_by(Some(tally.clone()));
        let mut it = table.merging();
        for want in rows {
            let got = it.next().unwrap();
            assert_eq!((got.key, got.val), (want.key, want.val));
            assert!(it.blk.bytes() <= WIDE);
        }
        assert!(it.next().is_none());
        std::fs::remove_dir_all(dir).unwrap();
        assert!(tally.read.load(AtOrd::Relaxed) <= 2, "a large block was read more than twice");
    }

    /// The one slot of two CPUs was kept while its holder waited for the
    /// disk, and then it was asked for again after every block.
    #[test]
    fn a_long_read_has_no_slot_while_and_just_after_it_waits_for_the_disk() {
        use crate::cpu;
        let dir = std::env::temp_dir().join(format!("nadb-slot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = write_table(&dir, 1, (0..2000u32).map(|i| Rec { key: i.to_be_bytes().to_vec(), ver: 1, val: Some(vec![7; 300]) })).unwrap().unwrap();
        let mut buf = Vec::new();
        let _share = cpu::Share::join();
        cpu::rows(600);
        assert!(cpu::has_slot());
        t.read_blocks(0, 1, &mut buf).unwrap();
        assert!(cpu::has_slot(), "it was in memory: the slot stays");
        NOT_IN_MEMORY.set(true);
        for i in 1..20 {
            t.read_blocks(i, 1, &mut buf).unwrap();
            cpu::rows(20);
            assert!(!cpu::has_slot(), "block {i}");
        }
        NOT_IN_MEMORY.set(false);
        cpu::rows(600);
        assert!(cpu::has_slot(), "much to compute: in line again");
        drop(_share);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A visit of a few keys does not read all that lies before them in
    /// their block, and begins at the right one wherever that is: between
    /// two keys, past the last of a block, at old versions and deletes.
    #[test]
    fn a_short_visit_searches_its_first_block() {
        use crate::{Options, Store};
        use std::collections::BTreeMap;
        let dir = std::env::temp_dir().join(format!("nadb-first-block-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Store::open(&dir, Options { mem_limit: 1, history: 1000, ..Default::default() }).unwrap();
        let mut model = BTreeMap::<Vec<u8>, BTreeMap<Version, bool>>::new();
        // Three tables over one another.
        for ver in 1..=3u64 {
            let step = [1, 7, 50][ver as usize - 1];
            for i in (0..3000u32).step_by(step) {
                let (key, live) = ((i * 2).to_be_bytes().to_vec(), ver == 1 || i % 3 > 0);
                model.entry(key.clone()).or_default().insert(ver, live);
                s.write(key, ver, live.then(Vec::new));
            }
            s.set_applied(ver);
            s.run_jobs_now().unwrap();
        }
        assert_eq!(s.stats().level_tables[0], 3);
        for at in 1..=3 {
            let v = s.view(at).unwrap();
            let mut most = 0;
            for from in 0..6010u32 {
                let (a, b) = (from.to_be_bytes(), (from + 8).to_be_bytes());
                let want: Vec<_> = model.range(a.to_vec()..b.to_vec()).filter(|(_, v)| v.range(..=at).next_back().is_some_and(|v| *v.1)).map(|(k, _)| k.clone()).collect();
                let mut got = Vec::new();
                // (A statement each: what it reads stays in the cache.)
                let _by = crate::cpu::tally_by(Some(Arc::default()));
                WALKED.set(0);
                v.visit(&a, &b, |k, _| { got.push(k.to_vec()); true });
                assert_eq!(got, want, "from {from} at {at}");
                most = most.max(WALKED.get());
                let all: u64 = s.all_tables().map(|t| t.index.partition_point(|e| e.key.as_slice() < &b[..]).saturating_sub(t.index.partition_point(|e| e.key.as_slice() < &a[..])) as u64 * t.size / t.index.len() as u64).sum();
                assert_eq!(v.about(&a, &b), all);
            }
            assert!(most < 30, "{most} records read for four keys");
        }
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Of a range only the first block was kept: the next statement over the
    /// same read all others again.
    #[test]
    fn a_range_read_twice_is_read_from_the_file_once_but_not_a_very_long_one() {
        use crate::cpu::{tally_by, Tally};
        let dir = std::env::temp_dir().join(format!("nadb-range-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = Arc::new(write_table(&dir, 1, (0..2000u32).map(|i| Rec { key: i.to_be_bytes().to_vec(), ver: 1, val: Some(vec![7; 300]) })).unwrap().unwrap());
        let n = t.blocks() as u64;
        assert!(n > 30 && crate::cache::global().keeps(Some(2 * n)));
        // What a statement reads from files, if it has looked into `before` blocks.
        let read = |before: u64, f: &dyn Fn() -> usize| {
            let tally = Arc::new(Tally::default());
            tally.visited.store(before, AtOrd::Relaxed);
            let _by = tally_by(Some(tally.clone()));
            assert_eq!(f(), 2000);
            tally.read.load(AtOrd::Relaxed)
        };
        let merge = || t.merging().count();
        let forwards = || t.seek(&[], Version::MAX).count();
        let backwards = || back(vec![t.clone()], &[255]).count();
        let walk = || {
            let mut n = 0;
            t.walk(&[], &mut |_, _| { n += 1; true });
            n
        };
        let keys = || {
            let (one, mut key, mut n) = ([t.clone()], Vec::new(), 0);
            let mut keys = Keys::new(&one, &[]);
            while keys.next(&mut key).is_some() {
                assert_eq!((&key[..], keys.val()), (&(n as u32).to_be_bytes()[..], &[7; 300][..]));
                n += 1;
            }
            n
        };
        let cold = || crate::cache::global().forget(t.uid, n as u32);
        let much = 1 << 40;
        for (f, first) in [(&forwards as &dyn Fn() -> usize, 1), (&backwards, 1), (&walk, 1), (&keys, 0)] {
            cold();
            assert_eq!((read(0, &merge), read(0, &merge)), (n, n), "a compaction keeps nothing");
            assert_eq!((read(much, f), read(much, f)), (n, n - first), "of a long one the first block at most");
            assert_eq!((read(0, f), read(0, f)), (n - first, 0));
            assert_eq!((read(0, &merge), read(much, f)), (0, 0), "all use what is there");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn range_reads_skip_resident_blocks_even_in_the_middle_of_read_ahead() {
        let dir = std::env::temp_dir().join(format!("nadb-range-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Two records per block, one of them a delete. Some hits split a
        // read-ahead batch, others are consecutive or cross a table boundary.
        let mut tables = Vec::new();
        let warm = [2, 3, 7, 15, 16, 28, 31];
        for id in 0..2u8 {
            let rows = (id * 32..id * 32 + 32).map(|i| Rec {
                key: vec![i], ver: 3, val: (i % 2 == 1).then(|| vec![i; BLOCK]),
            });
            let t = Arc::new(write_table(&dir, id as u64 + 1, rows).unwrap().unwrap());
            assert_eq!(t.blocks(), 16);
            for b in 0..16 {
                if warm.contains(&(16 * id + b)) {
                    assert_eq!(t.get(&[id * 32 + b * 2 + 1], 3).unwrap().0, 3);
                }
            }
            tables.push(t);
        }
        // (Of a statement that has read so much that it keeps nothing.)
        const MUCH: u64 = 1 << 40;
        let tally = Arc::new(crate::cpu::Tally::default());
        tally.visited.store(MUCH, AtOrd::Relaxed);
        let _tally = crate::cpu::tally_by(Some(tally.clone()));
        let mut keys = Keys::new(&tables, &[]);
        let mut key = Vec::new();
        for i in 0..64u8 {
            assert_eq!(keys.next(&mut key), Some((3, Some(i % 2 == 1))));
            assert_eq!(key, [i]);
            if i % 2 == 0 {
                assert!(keys.val().is_empty());
            } else {
                assert_eq!(keys.val(), vec![i; BLOCK]);
            }
        }
        assert_eq!(keys.next(&mut key), None);
        for (i, t) in tables.iter().enumerate() {
            for b in 0..16 {
                assert_eq!(crate::cache::global().contains(t.uid, b), warm.contains(&(16 * i as u8 + b as u8)));
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(tally.visited.load(AtOrd::Relaxed), MUCH + 32);
        assert_eq!(tally.read.load(AtOrd::Relaxed), 32 - warm.len() as u64);
    }

    #[test]
    fn a_scan_can_seek_past_a_cached_version_and_still_obeys_its_limits() {
        use crate::cpu;
        let dir = std::env::temp_dir().join(format!("nadb-range-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rows = (1..=12).rev().map(|ver| Rec { key: vec![1], ver, val: Some(vec![ver as u8; BLOCK]) });
        let table = Arc::new(write_table(&dir, 1, rows).unwrap().unwrap());
        for ver in [12, 5] {
            assert_eq!(table.get(&[1], ver).unwrap().0, ver);
        }
        let tables = [table];
        let first = || Keys::new(&tables, &[1]).next(&mut Vec::new());
        let over = std::panic::catch_unwind(|| cpu::within(100, BLOCK - 1, first)).unwrap_err();
        assert_eq!(over.downcast_ref::<&str>(), Some(&cpu::TOO_LONG));

        NOT_IN_MEMORY.set(true);
        let mut keys = Keys::new(&tables, &[1]);
        let mut key = Vec::new();
        cpu::no_wait(|| {
            assert_eq!(keys.next(&mut key), Some((12, Some(true))));
            keys.goto(&key, 5);
            assert_eq!(keys.next(&mut key), Some((5, Some(true))));
            assert_eq!(keys.val(), vec![5; BLOCK]);
        });
        NOT_IN_MEMORY.set(false);
        assert_eq!(keys.next(&mut key), Some((4, Some(true))));
        assert_eq!(keys.val(), vec![4; BLOCK]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Unpacked a block takes more than twice its room in the cache.
    #[test]
    fn a_block_that_is_there_only_packed_is_not_read_again() {
        let dir = std::env::temp_dir().join(format!("nadb-packed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let row = |i: u32| Rec { key: i.to_be_bytes().to_vec(), ver: 1, val: Some(vec![i as u8; 300]) };
        let t = Arc::new(write_table(&dir, 1, (0..3000).map(row)).unwrap().unwrap());
        let cache = crate::cache::global();
        for i in 0..t.blocks() {
            let (packed, data) = t.block_data(i).unwrap();
            cache.keep(t.uid, i as u32, &Arc::new(Page::new(data).unwrap()), &packed[..packed.len() - 8]);
            cache.close(t.uid, i as u32);
        }
        let tally = Arc::new(crate::cpu::Tally::default());
        let _by = crate::cpu::tally_by(Some(tally.clone()));
        let packed = || (0..t.blocks()).filter(|i| cache.open(t.uid, *i as u32, None).is_none()).count();
        let all: Vec<Rec> = (0..3000).map(row).collect();
        // (A compaction and a long range borrow: nothing stays unpacked.)
        assert!(t.merging().eq(all.iter().cloned()));
        tally.visited.store(1 << 40, AtOrd::Relaxed);
        let (one, mut key) = ([t.clone()], Vec::new());
        let mut keys = Keys::new(&one, &[]);
        for r in &all {
            assert_eq!(keys.next(&mut key), Some((1, Some(true))));
            assert_eq!((&key, keys.val()), (&r.key, r.val.as_deref().unwrap()));
        }
        assert_eq!(packed(), t.blocks());
        for r in &all {
            assert_eq!(t.get(&r.key, 1).unwrap().1, r.val);
        }
        assert_eq!((packed(), tally.read.load(AtOrd::Relaxed)), (0, 0));
        let uid = t.uid;
        let blocks = t.blocks() as u32;
        drop(keys);
        drop((one, t));
        assert!((0..blocks).all(|b| !cache.contains(uid, b)), "a table that is gone");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// After a compaction all that was read often was read from the file again.
    #[test]
    fn blocks_that_replace_warm_ones_are_warm_and_others_are_not() {
        let dir = std::env::temp_dir().join(format!("nadb-warm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cache = crate::cache::global();
        let row = |i: u32| Rec { key: i.to_be_bytes().to_vec(), ver: 1, val: Some(vec![i as u8; 300]) };
        let flushed = Arc::new(write_table(&dir, 1, (0..4000).map(row)).unwrap().unwrap());
        let there = |t: &Table, i: u32| cache.contains(t.uid, t.block_at(&i.to_be_bytes(), 1) as u32);
        // Only the middle is asked for.
        let ask = |t: &Arc<Table>| (1000..3000).for_each(|i| assert_eq!(t.get(&row(i).key, 9).unwrap().1, row(i).val));
        ask(&flushed);
        // A few rows from another table, which is cold, go in between.
        let few = Arc::new(write_table(&dir, 2, (0..4000).step_by(100).map(|i| Rec { ver: 2, ..row(i) })).unwrap().unwrap());
        let srcs: Vec<Box<dyn Iterator<Item = Rec>>> = vec![Box::new(few.merging()), Box::new(flushed.merging())];
        let made: Vec<_> = write_tables(&dir, &AtomicU64::new(3), crate::Merge::new(srcs), 6 << 10).unwrap().into_iter().map(Arc::new).collect();
        assert!(made.len() > 2);
        let of = |i: u32| made.iter().find(|t| t.last_key >= row(i).key).unwrap();
        // (A block holds 52 rows.)
        assert!((1100..2900).all(|i| there(of(i), i)));
        assert!((0..900).chain(3100..4000).all(|i| !there(of(i), i)));
        let tally = Arc::new(crate::cpu::Tally::default());
        let _by = crate::cpu::tally_by(Some(tally.clone()));
        (1100..2900).for_each(|i| assert_eq!(of(i).get(&row(i).key, 1).unwrap().1, row(i).val));
        assert_eq!(tally.read.load(AtOrd::Relaxed), 0);
        // What is not finished leaves nothing.
        let mut w = TableWriter::new(&dir, 99).unwrap();
        let uid = w.early.as_ref().unwrap().table;
        made.iter().flat_map(|t| t.merging()).for_each(|r| w.add(&r).unwrap());
        let n = w.index.len() as u32;
        let blocks = || (0..n).filter(|b| cache.contains(uid, *b)).count();
        assert!(blocks() > 20);
        drop(w);
        assert_eq!(blocks(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cache_pays_for_the_whole_buffer() {
        let page = Page { data: Vec::with_capacity(18 << 10), at: Vec::with_capacity(32) };
        assert_eq!(page.bytes(), (18 << 10) + 32 * 4);
    }

    #[test]
    fn a_damaged_block_is_noticed_and_old_ones_are_read() {
        let raw: Vec<u8> = (0..5000u32).flat_map(|i| (i / 7).to_le_bytes()).collect();
        let packed = lz4_flex::block::compress(&raw);
        let mut out = vec![9; 77];
        for (codec, body) in [(RAW, &raw), (LZ4, &packed), (RAW_FNV, &raw), (LZ4_FNV, &packed)] {
            let mut b = vec![codec];
            b.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            b.extend_from_slice(body);
            let sum = if codec < 2 { fnv64(&b) } else { sum64(&b) };
            b.extend_from_slice(&sum.to_le_bytes());
            unpack(&b, &mut out).unwrap();
            assert!(out == raw, "codec {codec}");
            // Any one byte (the codec, a length and the sum included), a
            // swap of two words, a zeroed stretch.
            for i in (0..b.len()).step_by(if b.len() > 9000 { 97 } else { 1 }).chain(0..5) {
                let mut d = b.clone();
                d[i] ^= 1 << (i % 8);
                assert!(unpack(&d, &mut out).is_err(), "codec {codec} byte {i}");
            }
            for (i, j) in [(8, 40), (8, 16), (64, 128)] {
                let mut d = b.clone();
                for k in 0..8 {
                    d.swap(i + k, j + k);
                }
                assert!(d == b || unpack(&d, &mut out).is_err(), "codec {codec} words {i} {j}");
            }
            let mut d = b.clone();
            d[100..200].fill(0);
            assert!(d == b || unpack(&d, &mut out).is_err());
        }
    }
}
