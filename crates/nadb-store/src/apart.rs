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
use std::sync::atomic::{AtomicBool, Ordering};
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
    for own in [name(id), crate::slim::name(id)] {
        let own = dir.join(own);
        if own.exists() {
            let _ = disk::remove_file(&own); // (else at the next start)
        }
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
    fn rest(&self, took: Duration, read: &mut u64, stop: &AtomicBool) {
        // (In short parts: who stops it waits for it.)
        let sleep = |d: Duration| {
            let end = Instant::now() + d;
            while !stop.load(Ordering::Acquire) && Instant::now() < end {
                std::thread::sleep(end.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
            }
        };
        // (Not longer: who looks shall see that it goes on.)
        let rest = (took * self.rest).clamp(self.least, Duration::from_secs(5));
        sleep(rest);
        let now = BLOCKS_READ.load(std::sync::atomic::Ordering::Relaxed);
        if now != std::mem::replace(read, now) {
            sleep(rest * 2);
        }
    }
}

/// How long this thread was ready to run and had no CPU. (None known: 0.)
fn waited() -> Duration {
    let s = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap_or_default();
    Duration::from_nanos(s.split(' ').nth(1).and_then(|n| n.parse().ok()).unwrap_or(0))
}

/// A piece of work that shall take a fixed share of the time, however busy
/// the machine is: one part of `rest` + 1. What counts is the time it used
/// the CPU or the disk; that it had to wait for a CPU is rest already.
pub(crate) struct Share {
    began: Instant,
    waited: Duration,
}

impl Share {
    pub fn begin() -> Share {
        Share { began: Instant::now(), waited: waited() }
    }
    pub fn rest(self, pace: Pace, stop: &AtomicBool) {
        let took = self.began.elapsed().saturating_sub(waited().saturating_sub(self.waited));
        let end = self.began + took + (took * pace.rest).clamp(pace.least, Duration::from_secs(5));
        while !stop.load(Ordering::Acquire) && Instant::now() < end {
            std::thread::sleep(end.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
        }
    }
}

enum Trouble {
    /// The table itself cannot be read: a query that comes there ends the node.
    Table(io::Error),
    /// The bits could not be written down. They are known until the next start.
    Beside(io::Error),
}

/// Work out the bits of one table and keep them. False: the table is not in
/// use any more, or `stop`.
fn one(dir: &Path, t: &Arc<Table>, pace: Pace, stop: &AtomicBool, done: &mut dyn FnMut(u64)) -> Result<bool, Trouble> {
    let n = t.blocks();
    let mut bits = Vec::new();
    note(&mut bits, 0, true);
    let (mut buf, mut data) = (Vec::new(), Vec::new());
    let (mut i, mut read) = (0, BLOCKS_READ.load(std::sync::atomic::Ordering::Relaxed));
    // (Of the last block nothing is asked.)
    while i + 1 < n {
        if t.is_gone() || stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let began = Instant::now();
        let got = t.piece(i, pace.piece, &mut buf).map_err(|e| Trouble::Table(io::Error::new(e.kind(), format!("from block {i} on: {e}"))))?;
        let mut at = 0;
        for b in i..(i + got).min(n - 1) {
            let len = t.on_disk(b);
            table::unpack(&buf[at..at + len], &mut data).map_err(|e| Trouble::Table(io::Error::new(e.kind(), format!("block {b}: {e}"))))?;
            at += len;
            note(&mut bits, b + 1, table::last_key_in(&data).map_err(Trouble::Table)? != t.begins(b + 1));
        }
        i += got;
        done(buf.len() as u64);
        pace.rest(began.elapsed(), &mut read, stop);
    }
    if stop.load(Ordering::Acquire) {
        return Ok(false);
    }
    let kept = keep(dir, t.id, t.foot(), &bits);
    t.set_apart(bits);
    kept.map(|()| true).map_err(Trouble::Beside)
}

/// What a person has to know of it, and is it serious?
fn why(file: &str, t: &Trouble) -> (bool, String) {
    match t {
        Trouble::Table(e) => {
            let what = if e.kind() == io::ErrorKind::InvalidData { "This file is DAMAGED" } else { "The disk could not READ this file" };
            (true, format!("{file}: {e}. {what}: a query that needs this part of it stops the node. Look at the disk, and let this node copy its data anew from the others (docs/13-setup.md, 4a)"))
        }
        Trouble::Beside(e) => (false, format!("{file}: what was worked out could not be written beside it: {e}. The database works as before; it is done again at the next start of the node")),
    }
}

/// The work as it goes on, on a thread of its own.
#[derive(Default)]
pub struct Work(Option<(Arc<AtomicBool>, Arc<AtomicBool>)>);

impl Work {
    pub(crate) fn on_a_thread(name: &str, work: impl FnOnce(&AtomicBool) + Send + 'static) -> io::Result<Work> {
        struct End(Arc<AtomicBool>);
        impl Drop for End {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let (stop, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (asked, end) = (stop.clone(), End(ended.clone()));
        crate::threads::detached(std::thread::Builder::new().name(name.into()).stack_size(256 << 10), move || {
            let _end = end;
            work(&asked);
        })?;
        Ok(Work(Some((stop, ended))))
    }

    /// It shall end, soon and without a word: its store goes away. (Not waited
    /// for here: it may be in a read or a write that takes a while.)
    pub fn stop(&self) {
        if let Some((stop, _)) = &self.0 {
            stop.store(true, Ordering::Release);
        }
    }

    /// It touches no file any more.
    pub fn ended(&self) -> bool {
        self.0.as_ref().is_none_or(|(_, ended)| ended.load(Ordering::Acquire))
    }
}

/// Do so for `tables`, one after the other, and tell `steps` how far it is.
/// Ended early, it goes on with the next file at the next start. `first` is
/// done on the new thread before all else.
pub fn start(dir: &Path, tables: Vec<Weak<Table>>, pace: Pace, first: fn(), say: impl FnMut(&steps::Step) + Send + 'static) -> io::Result<Work> {
    if tables.is_empty() {
        steps::forget(STEP); // (of the store before)
        return Ok(Work::default());
    }
    let dir = dir.to_path_buf();
    let sizes = begin(STEP, &tables);
    let started = Work::on_a_thread("old-files", move |stop| {
        first();
        work_out(&dir, tables, sizes, pace, stop, say);
    });
    if started.is_err() {
        steps::forget(STEP);
    }
    started
}

/// The size of each.
fn begin(step: &'static str, tables: &[Weak<Table>]) -> Vec<u64> {
    let sizes: Vec<u64> = tables.iter().map(|t| t.upgrade().map_or(0, |t| t.size)).collect();
    steps::begin(step, tables.len() as u64, sizes.iter().sum());
    sizes
}

fn work_out(dir: &Path, tables: Vec<Weak<Table>>, sizes: Vec<u64>, pace: Pace, stop: &AtomicBool, say: impl FnMut(&steps::Step)) {
    each(STEP, tables, sizes, stop, say, &mut |t, done| one(dir, t, pace, stop, done).map_err(|e| why(&table::table_name(t.id), &e)));
}

/// `work` for each table, and `steps` told of it. An error: is it serious?
type OnTable<'a> = dyn FnMut(&Arc<Table>, &mut dyn FnMut(u64)) -> Result<bool, (bool, String)> + 'a;
pub(crate) fn told(step: &'static str, tables: Vec<Weak<Table>>, stop: &AtomicBool, say: impl FnMut(&steps::Step), work: &mut OnTable) {
    let sizes = begin(step, &tables);
    each(step, tables, sizes, stop, say, work);
}

fn each(step: &'static str, tables: Vec<Weak<Table>>, sizes: Vec<u64>, stop: &AtomicBool, mut say: impl FnMut(&steps::Step), work: &mut OnTable) {
    let mut tell = |f: &mut dyn FnMut(&mut steps::Step)| {
        let mut now = None;
        steps::change(step, |s| {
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
            Some(t) => work(&t, &mut |n| {
                read += n;
                tell(&mut |s| s.bytes += n);
            }),
        };
        if stop.load(Ordering::Acquire) {
            return steps::forget(step);
        }
        // (Its index and what was not read count as well.)
        tell(&mut |s| {
            s.bytes -= read;
            match &r {
                Ok(true) => (s.files, s.bytes) = (s.files + 1, s.bytes + size),
                Ok(false) => (s.of_files, s.of_bytes) = (s.of_files - 1, s.of_bytes - size),
                Err((serious, e)) => s.fail(*serious, e.clone()),
            }
        });
    }
    tell(&mut |s| s.over = true);
}

#[cfg(test)]
#[path = "apart_tests.rs"]
mod tests;
