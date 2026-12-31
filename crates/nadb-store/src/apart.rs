//! Which blocks of a table part two keys.
//!
//! A read looks for the newest version of a key that it may see. If the
//! index says that a block begins with that key, the newest may still be the
//! last record of the block before, and that one had to be read too. One bit
//! for each block says that the block before it ends with ANOTHER key (set
//! for the first block, too). A bit that is not set, and a table without
//! bits, say nothing: both blocks are read.
//!
//! A table has its bits in the file. For those written before there were any
//! (0.1.2), `work_out` reads each such file once, slowly, and puts the bits
//! into `000123.apart` beside it: mark, table number, the table's footer,
//! number of blocks, bits, checksum. The footer has the checksum of the
//! table's index, filter and last key, so the file fits no other table. One
//! that does not fit, or is damaged, is as none. 0.1.2 looks at neither.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::steps;
use crate::still::Still;
use crate::table::{self, fnv64, table_path, Table, FOOTER};
use crate::{disk, table::BLOCKS_READ};

const MARK: &[u8; 8] = b"NADBAPT1";
pub(crate) const ENDING: &str = ".apart";
/// The name of the work for the files that have no bits.
pub const STEP: &str = "table files: index for faster reads";

pub(crate) fn name(id: u64) -> String {
    format!("{:06}{}", id, ENDING)
}

pub(crate) fn note(bits: &mut Vec<u64>, i: usize, apart: bool) {
    if i / 64 == bits.len() {
        bits.push(0);
    }
    bits[i / 64] |= (apart as u64) << (i % 64);
}

pub(crate) fn is(bits: &[u64], i: usize) -> bool {
    bits.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
}

pub(crate) fn put(out: &mut Vec<u8>, bits: &[u64]) {
    out.extend_from_slice(MARK);
    bits.iter().for_each(|w| out.extend_from_slice(&w.to_le_bytes()));
}

/// What `put` wrote for `n` blocks; None for anything else.
pub(crate) fn take(b: &[u8], n: usize) -> Option<Vec<u64>> {
    let b = b.strip_prefix(MARK)?;
    (b.len() == n.div_ceil(64) * 8).then(|| b.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect())
}

fn file(id: u64, foot: &[u8], bits: &[u64]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&id.to_le_bytes());
    b.extend_from_slice(foot);
    put(&mut b, bits);
    let sum = fnv64(&b);
    b.extend_from_slice(&sum.to_le_bytes());
    b
}

/// The bits beside table `id`, which has this footer and `n` blocks.
pub(crate) fn beside(dir: &Still, id: u64, foot: &[u8; FOOTER as usize], n: usize) -> Option<Vec<u64>> {
    let b = dir.read(&name(id)).ok()??;
    let (b, sum) = b.split_at_checked(b.len().checked_sub(8)?)?;
    if fnv64(b).to_le_bytes() != sum {
        return None;
    }
    take(b.strip_prefix(&id.to_le_bytes())?.strip_prefix(foot)?, n)
}

/// Remove a table's file and what is beside it.
pub(crate) fn remove_table(dir: &Path, id: u64) -> io::Result<()> {
    disk::remove_file(&table_path(dir, id))?;
    let own = dir.join(name(id));
    if own.exists() {
        let _ = disk::remove_file(&own); // (else at the next start)
    }
    Ok(())
}

/// Write it down for the next start.
fn keep(dir: &Path, id: u64, foot: &[u8], bits: &[u64]) -> io::Result<()> {
    let (to, tmp) = (dir.join(name(id)), dir.join(format!("{}.tmp", name(id))));
    let mut f = disk::File::create(&tmp)?;
    f.write_all(&file(id, foot, bits))?;
    f.sync_all()?;
    drop(f);
    disk::rename(&tmp, &to)?;
    // The table may have been removed meanwhile, its neighbour with it: before
    // this one had its name.
    if !table_path(dir, id).exists() {
        let _ = disk::remove_file(&to);
    }
    Ok(())
}

/// How it gives way: after each piece it rests nine times as long as that
/// took (a slow disk is a busy one), and three times that while others read.
#[derive(Clone, Copy)]
pub struct Pace {
    pub piece: usize,
    pub rest: u32,
    pub least: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace { piece: 256 << 10, rest: 9, least: Duration::from_millis(5) }
    }
}

impl Pace {
    fn rest(&self, took: Duration, read: &mut u64) {
        // (Not longer: who looks shall see that it goes on.)
        let rest = (took * self.rest).clamp(self.least, Duration::from_secs(5));
        std::thread::sleep(rest);
        let now = BLOCKS_READ.load(std::sync::atomic::Ordering::Relaxed);
        if now != std::mem::replace(read, now) {
            std::thread::sleep(rest * 2);
        }
    }
}

/// Work out the bits of one table and keep them. False: the table is not in
/// use any more.
fn one(dir: &Path, t: &Arc<Table>, pace: Pace, done: &mut dyn FnMut(u64)) -> io::Result<bool> {
    let n = t.blocks();
    let mut bits = Vec::new();
    note(&mut bits, 0, true);
    let (mut buf, mut data) = (Vec::new(), Vec::new());
    let (mut i, mut read) = (0, BLOCKS_READ.load(std::sync::atomic::Ordering::Relaxed));
    // (Of the last block nothing is asked.)
    while i + 1 < n {
        if t.is_gone() {
            return Ok(false);
        }
        let began = Instant::now();
        let got = t.piece(i, pace.piece, &mut buf)?;
        let mut at = 0;
        for b in i..(i + got).min(n - 1) {
            let len = t.on_disk(b);
            table::unpack(&buf[at..at + len], &mut data).map_err(|e| io::Error::new(e.kind(), format!("block {b}: {e}")))?;
            at += len;
            note(&mut bits, b + 1, table::last_key_in(&data)? != t.begins(b + 1));
        }
        i += got;
        done(buf.len() as u64);
        pace.rest(began.elapsed(), &mut read);
    }
    let kept = keep(dir, t.id, t.foot(), &bits);
    t.set_apart(bits);
    kept.map(|()| true)
}

/// What a person has to know of it.
fn why(file: &str, e: &io::Error) -> String {
    if e.kind() == io::ErrorKind::InvalidData {
        return format!("{file}: {e}. This file is DAMAGED: a query that needs this part of it stops the node. Look at the disk, and let this node copy its data anew from the others (docs/13-setup.md, 4a)");
    }
    format!("{file}: {e}. The database works as before, only slower with this file; it is tried again at the next start of the node")
}

/// Do so for `tables`, one after the other, and tell `steps` how far it is.
/// Ended early, it goes on with the next file at the next start.
pub fn work_out(dir: &Path, tables: Vec<Weak<Table>>, pace: Pace, mut say: impl FnMut(&steps::Step)) {
    let sizes: Vec<u64> = tables.iter().map(|t| t.upgrade().map_or(0, |t| t.size)).collect();
    steps::begin(STEP, tables.len() as u64, sizes.iter().sum());
    let mut tell = |f: &mut dyn FnMut(&mut steps::Step)| {
        let mut now = None;
        steps::change(STEP, |s| {
            f(s);
            now = Some(s.clone());
        });
        if let Some(s) = now {
            say(&s);
        }
    };
    tell(&mut |_| ());
    for (t, size) in tables.into_iter().zip(sizes) {
        let mut read = 0;
        let r = match t.upgrade() {
            None => Ok(false),
            Some(t) => one(dir, &t, pace, &mut |n| {
                read += n;
                tell(&mut |s| s.bytes += n);
            }).map_err(|e| why(&table::table_name(t.id), &e)),
        };
        // (Its index and what was not read count as well.)
        tell(&mut |s| {
            s.bytes -= read;
            match &r {
                Ok(true) => (s.files, s.bytes) = (s.files + 1, s.bytes + size),
                Ok(false) => (s.of_files, s.of_bytes) = (s.of_files - 1, s.of_bytes - size),
                Err(e) => s.failed = Some(e.clone()),
            }
        });
    }
    tell(&mut |s| s.over = true);
}

#[cfg(test)]
#[path = "apart_tests.rs"]
mod tests;
