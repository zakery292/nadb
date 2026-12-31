//! The rows of a table file without their long values, in a file beside it.
//!
//! A row lies in one piece: who wants a number of it reads the 64 KB beside
//! that number too. So a file that is mostly long values gets a companion,
//! `000123.slim.apart`: the same keys and versions, each row in its short
//! form (what is short, the caller says: `shorten_with`). A read that wants
//! none of the values left out takes the companion (`View::narrow`); all
//! else, compactions too, reads the file itself and knows nothing of this.
//!
//! The companion is a table file with a tail: how often each column was left
//! out, the footer of the file it belongs to (no other file has the same),
//! a mark and a checksum. A file for which it is not worth it gets a tail
//! alone, so it is not looked at again. One that does not fit, or is damaged
//! or cut off, is as none; a block of it that cannot be read is made again
//! from the file. It is never needed: nadb before 0.1.5 removes it at the
//! start (it knows the ending, not the name), and then it is made again.
//!
//! A flush and a compaction write it with the table: the rows are at hand. For
//! the files from before, one thread makes them beside all else, one after the
//! other, and gives way.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use crate::apart::{Pace, Share, Work};
use crate::still::Still;
use crate::table::{self, fnv64, table_path, Rec, Table, TableWriter, FOOTER};
use crate::disk;

const MARK: &[u8; 8] = b"NADBSLM1";
/// Behind the tail's body: its length, the mark, the checksum.
const END: usize = 4 + 8 + 8;
/// A companion is at most so much of its file.
const PART: u64 = 4;
/// Pieces looked at to tell whether a file has long values at all.
const LOOKS: usize = 16;

pub(crate) fn name(id: u64) -> String {
    format!("{:06}.slim{}", id, crate::apart::ENDING)
}

/// The short form of a value under this key, and tells the columns left out;
/// None: it has none, it stays as it is.
pub type Shorten = fn(&[u8], &[u8], &mut dyn FnMut(usize)) -> Option<Vec<u8>>;
static SHORTEN: OnceLock<Shorten> = OnceLock::new();

/// The disk is nearly full: none are made.
pub static HOLD: AtomicBool = AtomicBool::new(false);

/// To be said once, before a store is opened. Without it there are no companions.
pub fn shorten_with(f: Shorten) {
    let _ = SHORTEN.set(f);
}

/// By table (the first four bytes of the key): how often each column was left out.
type Cuts = BTreeMap<u32, Vec<u64>>;

pub(crate) struct Slim {
    pub rows: Arc<Table>,
    cuts: Cuts,
    /// A block of it could not be read.
    pub spoiled: AtomicBool,
    /// Then its file was made again since.
    pub renewed: AtomicBool,
}

impl Slim {
    /// Has it left out something of `table`, but nothing that is needed?
    pub fn serves(&self, table: u32, need: &[bool]) -> bool {
        !self.spoiled.load(Ordering::Relaxed) && self.cuts.get(&table).is_some_and(|c| !c.iter().zip(need).any(|(n, need)| *need && *n > 0))
    }
}

fn tail(cuts: &Cuts, id: u64, foot: &[u8]) -> Vec<u8> {
    let mut b = (cuts.len() as u32).to_le_bytes().to_vec();
    for (table, cols) in cuts {
        b.extend_from_slice(&table.to_le_bytes());
        b.extend_from_slice(&(cols.len() as u32).to_le_bytes());
        cols.iter().for_each(|n| b.extend_from_slice(&n.to_le_bytes()));
    }
    b.extend_from_slice(&id.to_le_bytes());
    b.extend_from_slice(foot);
    b.extend_from_slice(&(b.len() as u32).to_le_bytes());
    b.extend_from_slice(MARK);
    b.extend_from_slice(&fnv64(&b).to_le_bytes());
    b
}

fn read_cuts(mut b: &[u8]) -> Option<Cuts> {
    let mut word = || {
        let (x, rest) = b.split_first_chunk::<4>()?;
        b = rest;
        Some(u32::from_le_bytes(*x))
    };
    let mut cuts = Cuts::new();
    for _ in 0..word()? {
        let (table, n) = (word()?, word()?);
        let mut cols = Vec::new();
        for _ in 0..n {
            cols.push(u64::from(word()?) | u64::from(word()?) << 32);
        }
        cuts.insert(table, cols);
    }
    b.is_empty().then_some(cuts)
}

/// What lies beside table `id` with this footer: outside None: nothing that
/// fits; inside None: it is known not to be worth it.
pub(crate) fn beside(dir: &Still, id: u64, foot: &[u8; FOOTER as usize]) -> Option<Option<Arc<Slim>>> {
    use std::os::unix::fs::FileExt;
    SHORTEN.get()?;
    let f = dir.open(&name(id)).ok()?;
    let size = f.metadata().ok()?.len();
    let mut end = [0; END];
    f.read_exact_at(&mut end, size.checked_sub(END as u64)?).ok()?;
    let len = u32::from_le_bytes(end[..4].try_into().unwrap()) as u64;
    let from = size.checked_sub(END as u64 + len)?;
    if &end[4..12] != MARK || len > 64 << 20 {
        return None;
    }
    let mut b = vec![0; len as usize + END];
    f.read_exact_at(&mut b, from).ok()?;
    let (b, sum) = b.split_at(b.len() - 8);
    if fnv64(b).to_le_bytes() != sum {
        return None;
    }
    let b = b[..len as usize].strip_suffix(&foot[..])?.strip_suffix(&id.to_le_bytes())?;
    let cuts = read_cuts(b)?;
    if from == 0 {
        return Some(None);
    }
    let rows = table::open_named(dir, &name(id), id, Some(from)).ok()?;
    Some(Some(Arc::new(Slim { rows: Arc::new(rows), cuts, spoiled: AtomicBool::new(false), renewed: AtomicBool::new(false) })))
}

/// Block `i` of the companion `t` as it was written, from the file itself.
pub(crate) fn again(t: &Table, i: usize) -> Option<Vec<u8>> {
    let (whole, short) = (t.whole.get()?.upgrade()?, SHORTEN.get()?);
    let (key, ver) = t.starts(i);
    let next = (i + 1 < t.blocks()).then(|| t.starts(i + 1));
    let mut out = Vec::new();
    for r in whole.seek(key, ver) {
        if next.is_some_and(|(k, v)| table::order(&r.key, r.ver, k, v) != std::cmp::Ordering::Less) {
            break;
        }
        table::put_record(&mut out, &shorter(r, *short, &mut |_| ()));
    }
    Some(out)
}

fn shorter(mut r: Rec, short: Shorten, cut: &mut dyn FnMut(usize)) -> Rec {
    if let Some(s) = r.val.as_deref().and_then(|v| short(&r.key, v, cut)) {
        r.val = Some(s);
    }
    r
}

/// No long value in some places all over the file, and no block that a long
/// one has made large: then it is not read as a whole.
fn plain(t: &Table, short: Shorten) -> io::Result<bool> {
    let n = t.blocks();
    let (mut buf, mut data) = (Vec::new(), Vec::new());
    for i in (0..n).step_by(n.div_ceil(LOOKS).max(1)) {
        t.piece(i, 0, &mut buf)?;
        table::unpack(&buf, &mut data)?;
        let mut long = false;
        table::each_record(&data, &mut |r| long |= r.val.as_deref().is_some_and(|v| short(&r.key, v, &mut |_| ()).is_some()))?;
        if long {
            return Ok(false);
        }
    }
    Ok((0..n).all(|i| t.on_disk(i) < 24 << 10))
}

/// A companion while its records come. Nothing that goes wrong with it is
/// an error of the table: then there is none.
pub(crate) struct Beside {
    short: Shorten,
    out: Option<TableWriter>,
    cuts: Cuts,
}

/// After so much of a table it is told whether its companion stays small.
const ENOUGH: u64 = 256 << 10;

impl Beside {
    fn new(dir: &Path, id: u64) -> Option<Beside> {
        let short = *SHORTEN.get()?;
        Some(Beside { short, out: TableWriter::named(dir, id, name(id)).ok(), cuts: Cuts::new() })
    }

    /// For a table that is being written.
    pub fn of_new(dir: &Path, id: u64) -> Option<Beside> {
        if HOLD.load(Ordering::Relaxed) {
            return None;
        }
        #[cfg(test)]
        if tests::NOT_AT_ONCE.get() {
            return None;
        }
        Beside::new(dir, id)
    }

    /// `far`: how long the table is up to here.
    pub fn add(&mut self, r: &Rec, far: u64) {
        let Some(out) = &mut self.out else { return };
        let mut cut = |c: usize| {
            let cols = self.cuts.entry(r.key.first_chunk::<4>().map_or(0, |k| u32::from_be_bytes(*k))).or_default();
            if cols.len() <= c {
                cols.resize(c + 1, 0);
            }
            cols[c] += 1;
        };
        let short = r.val.as_deref().and_then(|v| (self.short)(&r.key, v, &mut cut));
        let done = match short {
            Some(s) => out.add(&Rec { key: r.key.clone(), ver: r.ver, val: Some(s) }),
            None => out.add(r),
        };
        if done.is_err() || far > ENOUGH && out.bytes() > far / PART {
            self.give_up();
        }
    }

    pub fn give_up(&mut self) {
        if let Some(out) = self.out.take() {
            out.give_up();
        }
    }

    /// The table `t` is whole. None: there is none that is worth it.
    fn seal(mut self, dir: &Path, t: &Table) -> io::Result<Option<Arc<Slim>>> {
        if self.cuts.is_empty() || self.out.as_ref().is_some_and(|o| o.bytes() > t.size / PART) {
            self.give_up();
        }
        let Some(out) = self.out.take() else { return Ok(None) };
        out.seal(&tail(&self.cuts, t.id, t.foot()))?;
        beside(&dir.into(), t.id, t.foot().try_into().unwrap()).flatten().map(Some).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "it does not read as it was written"))
    }

    /// (Without one the thread looks at the whole table again: a part of it
    /// may be worth it.)
    pub fn finish(self, dir: &Path, t: &Table) {
        if let Ok(Some(s)) = self.seal(dir, t) {
            t.set_slim(Some(s));
        }
    }
}

/// Make the companion of one table, or note that it is not worth it. False:
/// the table is not in use any more, or `stop`.
fn one(dir: &Path, t: &Arc<Table>, short: Shorten, pace: Pace, stop: &AtomicBool, done: &mut dyn FnMut(u64)) -> io::Result<bool> {
    let mut made = None;
    if !plain(t, short)? {
        let mut out = Beside { short, out: Some(TableWriter::named(dir, t.id, name(t.id))?), cuts: Cuts::new() };
        let (mut buf, mut data, mut i) = (Vec::new(), Vec::new(), 0);
        while i < t.blocks() && out.out.is_some() {
            if t.is_gone() || stop.load(Ordering::Acquire) {
                out.give_up();
                return Ok(false);
            }
            let share = Share::begin();
            let got = t.piece(i, pace.piece, &mut buf)?;
            let mut at = 0;
            for b in i..i + got {
                table::unpack(&buf[at..at + t.on_disk(b)], &mut data)?;
                at += t.on_disk(b);
                table::each_record(&data, &mut |r| out.add(&r, t.size))?;
            }
            i += got;
            done(at as u64);
            share.rest(pace, stop);
        }
        made = out.seal(dir, t)?;
    }
    if made.is_none() {
        table::write_whole(dir, &name(t.id), &tail(&Cuts::new(), t.id, t.foot()))?;
    }
    // The table may have been removed meanwhile, before this had its name.
    if !table_path(dir, t.id).exists() {
        let _ = disk::remove_file(&dir.join(name(t.id)));
        return Ok(false);
    }
    t.set_slim(made);
    Ok(true)
}

const STEP: &str = "rows without long values";

/// Make those of `tables`, one after the other. `first` is done on the new
/// thread before all else. `told`: `steps` and `say` hear how far it is
/// (for the files from before; those of one that just runs are few), else
/// only `failed` of what went wrong. That is left until the next start.
pub fn start(dir: &Path, tables: Vec<Weak<Table>>, pace: Pace, first: fn(), told: bool, say: impl FnMut(&crate::steps::Step) + Send + 'static, failed: fn(String)) -> io::Result<Work> {
    let Some(short) = SHORTEN.get().copied().filter(|_| !tables.is_empty()) else { return Ok(Work::default()) };
    let dir = dir.to_path_buf();
    Work::on_a_thread("slim-files", move |stop| {
        first();
        let mut work = |t: &Arc<Table>, done: &mut dyn FnMut(u64)| {
            one(&dir, t, short, pace, stop, done).map_err(|e| {
                t.set_slim(None);
                (false, format!("{}: no short rows beside it, reads of it go on as before: {e}", table::table_name(t.id)))
            })
        };
        if told {
            return crate::apart::told(STEP, tables, stop, say, &mut work);
        }
        for t in tables.iter().filter_map(Weak::upgrade) {
            if stop.load(Ordering::Acquire) {
                return;
            }
            if let Err((_, e)) = work(&t, &mut |_| ()) {
                failed(e);
            }
        }
    })
}

#[cfg(test)]
pub(crate) fn now(dir: &Path, t: &Arc<Table>) -> io::Result<bool> {
    let pace = Pace { piece: 40_000, rest: 0, least: std::time::Duration::ZERO };
    one(dir, t, *SHORTEN.get().unwrap(), pace, &AtomicBool::new(false), &mut |_| ())
}

#[cfg(test)]
#[path = "slim_tests.rs"]
mod tests;
