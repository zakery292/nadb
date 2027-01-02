//! Write-ahead log on a real disk, plus the hard state and log base files.
//!
//! The log is a directory of segment files `wal/seg-<first index>`, each a
//! sequence of records `[u32 len][body][u64 fnv64(body)]`, a body being the
//! entry and then, as two u64, up to which index the log was synced when it
//! was written, and how often it had been cut back until then; then the term
//! of the entry before it, so that an older file in the place of a newer one
//! does not pass for a part of this log. (Older versions wrote less, and pass
//! over what they do not know.) A new
//! segment starts once the current one passes `SEGMENT_BYTES`. Truncating a
//! conflicting tail cuts the segment holding that entry and removes later ones.
//!
//! On open, records are read until the first short or bad one. Above what was
//! synced that is a torn write from a crash, whatever good records follow it,
//! and the log is cut back to there. Below it, it is damage: what this node
//! had confirmed is gone, and it must not go on as if it had never had it
//! (docs/02, 5). Then nothing is changed and the log does not open. What was
//! synced is known from the marks in the records found after the bad place,
//! and from the file `flushed`, written after every sync of the log and not
//! synced itself: exact after a kill, and after a power cut perhaps older
//! than the last sync, never newer. (Before synced entries are cut off, that
//! file says so, durably, and counts the cut: then records from before it say
//! nothing any more. Parts of them may be left when the power goes.) So damage to the last batch is seen as a
//! torn end if the power went too and the mark had not reached the disk.
//!
//! Log compaction: entries up to the *log base* (index, term) live in the
//! storage engine instead. The base is kept in its own small file, written
//! before any segment is removed, so a crash leaves either the old base with
//! its entries still on disk or the new one. Segments wholly at or below the
//! base are deleted; entries at or below it in the first kept segment are
//! skipped on open.
//!
//! The segment is filled with zeros ahead of the records (`make_room`), so a
//! sync writes data only and not the file's new length too: about a third of
//! the time. Zeros after the last record are no record and no damage. And
//! over such zeros a small batch goes to the disk in whole blocks past the
//! kernel's memory (`Out::through`), with no flush: that would wait for what
//! everybody else has written to the same disk.
//!
//! Hard state (term, vote) and the log base are small and written
//! synchronously, each to two alternating slots (see below).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use nadb_core::{Entry, HardState, Index, Term};
use nadb_store::disk::{self, File, BLOCK};
use nadb_store::still::Still;

use crate::codec::{fnv64, Dec, Enc};

/// Start a new segment past this size.
pub const SEGMENT_BYTES: u64 = 64 << 20;
/// Zeros written ahead at a time, and the least there should be.
/// (Little of it in tests: they look at every byte.)
const ROOM: u64 = if cfg!(test) { 16 << 10 } else { 1 << 20 };
const ROOM_LEFT: u64 = ROOM / 16;

struct Segment {
    first: Index,
    path: PathBuf,
    /// Byte offset of each entry's record: offsets[i] is index first + i.
    offsets: Vec<u64>,
    end: u64,
}

/// What was read of a segment's file.
struct Read {
    first: Index,
    offsets: Vec<u64>,
    end: u64,
}

impl Segment {
    fn last(&self) -> Index {
        self.first + self.offsets.len() as Index - 1 // first - 1 when empty
    }
}

/// More than this at once is written and synced as a file.
const THROUGH: usize = 128 << 10;
/// As much is kept in memory until the next sync. (Little of it in tests: a
/// part of a batch is then written before the rest goes `through`.)
const HELD: usize = if cfg!(test) { 6 << 10 } else { 1 << 20 };

/// The last segment's file, and what is not written to it yet.
struct Out {
    f: File,
    path: PathBuf,
    /// Where `held` goes.
    at: u64,
    held: Vec<u8>,
    /// What the block that `at` is in holds before it. None: not known.
    tail: Option<Vec<u8>>,
    /// All that was ever written to it was synced (not known of a file just
    /// opened): else `through` would leave something behind.
    clean: bool,
    /// Room for whole blocks.
    blocks: Vec<u8>,
}

impl Out {
    fn new(f: File, path: PathBuf, at: u64) -> Out {
        let tail = (at % BLOCK as u64 == 0).then(Vec::new);
        Out { f, path, at, held: Vec::new(), tail, clean: false, blocks: Vec::new() }
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        if self.held.len() + data.len() > HELD {
            self.flush()?;
            if data.len() >= HELD {
                // (Not a large entry twice in memory.)
                self.f.write_all_at(data, self.at)?;
                self.at += data.len() as u64;
                self.tail = None;
                return Ok(());
            }
        }
        self.held.extend_from_slice(data);
        Ok(())
    }

    /// Write what is held; it is not synced.
    fn flush(&mut self) -> io::Result<()> {
        self.clean = false;
        if !self.held.is_empty() {
            self.f.write_all_at(&self.held, self.at)?;
            self.written();
        }
        Ok(())
    }

    /// What was held is in the file.
    fn written(&mut self) {
        let end = self.at + self.held.len() as u64;
        let block = end - end % BLOCK as u64;
        if block >= self.at {
            let t = self.tail.get_or_insert_default();
            t.clear();
            t.extend_from_slice(&self.held[(block - self.at) as usize..]);
        } else if let Some(t) = &mut self.tail {
            t.extend_from_slice(&self.held);
        }
        self.at = end;
        self.held.clear();
    }

    /// Can what is held go `through`?
    fn can(&self) -> bool {
        self.clean && self.tail.is_some() && (1..=THROUGH).contains(&self.held.len()) && self.f.may_through()
    }

    /// Put what is held on the disk in whole blocks, without a flush. The
    /// first of them may have records already: it is written again with the
    /// same ones, so a sector that arrives or does not has them either way.
    /// False: not this way; then it is still held.
    fn through(&mut self) -> io::Result<bool> {
        let Some(tail) = self.tail.as_ref().filter(|_| self.can()) else { return Ok(false) };
        let from = self.at - tail.len() as u64;
        let len = (tail.len() + self.held.len()).next_multiple_of(BLOCK);
        if self.blocks.is_empty() {
            self.blocks = vec![0; THROUGH + 3 * BLOCK];
        }
        let skip = self.blocks.as_ptr().align_offset(BLOCK);
        let b = &mut self.blocks[skip..skip + len];
        let (old, new) = b.split_at_mut(tail.len());
        old.copy_from_slice(tail);
        new[..self.held.len()].copy_from_slice(&self.held);
        new[self.held.len()..].fill(0);
        self.clean = false; // (should it fail)
        if !self.f.write_through(&self.path, b, from)? {
            return Ok(false);
        }
        self.clean = true;
        self.written();
        Ok(true)
    }
}

/// What a node that stops has not synced is written all the same.
impl Drop for Wal {
    fn drop(&mut self) {
        let _ = self.file.flush();
    }
}

pub struct Wal {
    dir: PathBuf,
    segs: Vec<Segment>,
    /// The last segment, open for appends.
    file: Out,
    /// Scratch space for ordinary records, owned by the disk thread.
    record: Enc,
    base: (Index, Term),
    /// Older segments written since the last sync (a roll happened).
    unsynced: Vec<File>,
    dir_dirty: bool,
    seg_limit: u64,
    /// The last segment's file is this long, zeros after its records.
    room: u64,
    /// Where its records ended at the last sync.
    synced: u64,
    /// The first index of each stretch of entries of one term, from the base on.
    terms: Vec<(Index, Term)>,
    /// Everything up to here is on the disk; new records say so.
    flushed: Index,
    /// Cuts of synced entries, ever.
    cuts: u64,
    /// The counter of the vote file as last told (`voted`).
    votes: u64,
    /// The store's number that the log base was written with.
    number: u64,
    mark: File,
    /// What the mark file says, and whether that is synced.
    marked: Mark,
    mark_synced: bool,
}

fn seg_name(first: Index) -> String {
    format!("seg-{:020}", first)
}

/// The segments in `wdir`: the entries they start with, in order.
pub fn firsts(wdir: &Still) -> io::Result<Vec<Index>> {
    let first = |n: &String| n.strip_prefix("seg-")?.parse().ok().filter(|i| seg_name(*i) == *n);
    let mut v: Vec<Index> = wdir.names()?.unwrap_or_default().iter().filter_map(first).collect();
    v.sort_unstable();
    Ok(v)
}

fn seg_path(wdir: &Path, first: Index) -> PathBuf {
    wdir.join(seg_name(first))
}

/// What the file `flushed` says: the log is on the disk up to this entry,
/// and so many times synced entries were cut off it. The vote file was at
/// this counter then (0 from an older version).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Mark {
    index: Index,
    term: Term,
    cuts: u64,
    votes: u64,
}

/// The record at `pos`: its entry, the mark in it (index, cuts), the term of
/// the entry before, and where it ends.
#[allow(clippy::type_complexity)]
fn record(buf: &[u8], pos: usize) -> Option<(Entry, Option<(Index, u64)>, Option<Term>, usize)> {
    let n = u32::from_le_bytes(buf.get(pos..pos + 4)?.try_into().unwrap()) as usize;
    let start = pos + 4;
    let body = buf.get(start..start + n)?;
    let sum = u64::from_le_bytes(buf.get(start + n..start + n + 8)?.try_into().unwrap());
    if fnv64(body) != sum {
        return None;
    }
    let mut d = Dec::new(body);
    let e = d.entry().ok()?;
    let mark = d.u64().ok().zip(d.u64().ok());
    Some((e, mark, d.u64().ok(), start + n + 8))
}

/// One segment's good records.
struct Good {
    entries: Vec<Entry>,
    offsets: Vec<u64>,
    /// Where the last one ends.
    end: usize,
    /// Has the last one a mark?
    marks: Option<bool>,
    /// The most cuts one of them knows of.
    cuts: u64,
    /// The term of the last one.
    term: Option<Term>,
}

/// Read one segment's records. `before`: the term of the entry before its
/// first, if known; one that says something else does not belong here.
fn read_segment(buf: &[u8], first: Index, before: Option<Term>) -> Good {
    let mut g = Good { entries: Vec::new(), offsets: Vec::new(), end: 0, marks: None, cuts: 0, term: before };
    while let Some((e, mark, after, end)) = record(buf, g.end) {
        if e.index != first + g.entries.len() as Index || after.zip(g.term).is_some_and(|(a, t)| a != t) {
            break;
        }
        g.offsets.push(g.end as u64);
        g.term = Some(e.term);
        g.entries.push(e);
        g.marks = Some(mark.is_some());
        g.cuts = g.cuts.max(mark.map_or(0, |m| m.1));
        g.end = end;
    }
    g
}

/// After a bad place, where entry `lost` should be: up to where the good
/// records that are found from `pos` on say that the log was synced; not
/// those from before the last cut. (One without a mark, from an older
/// version, cannot tell: taken for damage.)
fn synced_after(buf: &[u8], mut pos: usize, lost: Index, cuts: u64) -> Index {
    let mut most = 0;
    // (term, index, checksum, a flag; and no more entries than there is room for)
    let far = lost + (buf.len() / 37) as Index + (1 << 24);
    while let Some(head) = buf.get(pos..pos + 20) {
        let n = u32::from_le_bytes(head[..4].try_into().unwrap());
        let index = Index::from_le_bytes(head[12..].try_into().unwrap());
        // (The cheap look first: a record's sum goes over all its bytes, and
        // this is asked at every byte of what a large write left.)
        match Some(pos).filter(|_| n >= 25 && (lost..far).contains(&index)).and_then(|at| record(buf, at)) {
            Some((_, mark, _, end)) => {
                most = most.max(mark.map_or(lost, |(i, c)| if c < cuts { 0 } else { i }));
                pos = end;
            }
            None => pos += 1,
        }
    }
    most
}

const MARK: &str = "flushed";

fn mark_path(dir: &Path) -> PathBuf {
    dir.join(MARK)
}

impl Mark {
    fn bytes(&self) -> Vec<u8> {
        let mut b = [self.index.to_le_bytes(), self.term.to_le_bytes(), self.cuts.to_le_bytes()].concat();
        b.extend_from_slice(&fnv64(&b).to_le_bytes());
        // (Behind its own sum, over all of it: an older version neither looks
        // here nor changes it, and what it leaves here does not fit.)
        b.extend_from_slice(&self.votes.to_le_bytes());
        b.extend_from_slice(&fnv64(&b).to_le_bytes());
        b
    }
}

/// The mark file; None: there is none.
fn load_mark(dir: &Still) -> io::Result<Option<Mark>> {
    let Some(b) = dir.read(MARK)? else { return Ok(None) };
    let word = |i: usize| b.get(8 * i..8 * i + 8).map_or(0, |w| u64::from_le_bytes(w.try_into().unwrap()));
    let mut m = Mark { index: word(0), term: word(1), cuts: word(2), votes: word(4) };
    if !b.starts_with(&m.bytes()) {
        m.votes = 0;
    }
    if !b.starts_with(&m.bytes()[..32]) {
        return Err(damaged(format!("{} is damaged", dir.show(MARK))));
    }
    Ok(Some(m))
}

/// Before anything was changed or said.
pub(crate) fn damaged(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what}. Nothing was changed, and this node does not start: others may rely on what it no longer has. When all other nodes run, copy the old directory first. Then move it aside and start with an empty one to get a copy. Not while another node is down: what only this one has would be gone. What is left here: nadb log --dir DIR (docs/02-write-path.md, 5)"))
}

/// What is in a log's files. Reading them changes nothing.
pub struct Found {
    base: (Index, Term),
    /// The store's number that the base was written with (`Whole`).
    number: u64,
    segs: Vec<Read>,
    entries: Vec<Entry>,
    /// The first place that cannot be read on from: file, byte, and the entry
    /// that should be there.
    bad: Option<(Index, usize, Index)>,
    /// Bytes to cut off the last of `segs`.
    torn: usize,
    /// Files that go, by their first entry.
    remove: Vec<Index>,
    mark: Option<Mark>,
    /// Does the last record say how far the log was synced?
    marks: Option<bool>,
    cuts: u64,
    /// The most cuts that a record knows of.
    known: u64,
    /// The highest entry that anything here says was synced.
    synced: Index,
}

impl Found {
    fn read(dir: &Still) -> io::Result<Found> {
        let (base, number) = load_base_and(dir)?.unwrap_or(((0, 0), 0));
        let wdir = dir.sub("wal");
        let firsts = firsts(&wdir)?;
        let mark = load_mark(dir)?;
        let cuts = mark.map_or(0, |m| m.cuts);
        let mut segs: Vec<Read> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut expect = base.0 + 1; // next index the log must continue with
        let mut bad: Option<(Index, usize, Index)> = None;
        let mut torn = 0; // bytes to cut off the last of `segs`
        let mut remove = Vec::new();
        let mut synced = 0;
        let mut marks = None; // has the last record one?
        let mut known = 0;
        let mut term = None; // of the last entry read
        for (i, &first) in firsts.iter().enumerate() {
            if firsts.get(i + 1).is_some_and(|&nf| nf <= base.0 + 1) {
                remove.push(first); // every entry in it is at or below the base
                continue;
            }
            let buf = wdir.read(&seg_name(first))?.unwrap_or_default();
            if first > expect && bad.is_none() {
                bad = Some((first, 0, expect)); // a gap
            }
            if let Some((_, _, lost)) = bad {
                synced = synced.max(synced_after(&buf, 0, lost, cuts));
                remove.push(first);
                continue;
            }
            let g = read_segment(&buf, first, if first == base.0 + 1 { Some(base.1) } else { term });
            marks = g.marks.or(marks);
            known = known.max(g.cuts);
            if buf[g.end..].iter().any(|b| *b != 0) {
                let lost = first + g.entries.len() as Index;
                synced = synced.max(synced_after(&buf, g.end + 1, lost, cuts));
                if record(&buf, g.end).is_some_and(|(e, mark, ..)| e.index == lost && mark.is_some_and(|m| m.1 >= cuts)) {
                    // It follows another entry than the one that is here: the
                    // file before is an old one.
                    synced = synced.max(lost);
                }
                bad = Some((first, g.end, lost));
                torn = buf.len() - g.end;
            }
            for e in g.entries {
                if e.index == base.0 && e.term != base.1 {
                    return Err(damaged(format!("the log is damaged: entry {} is of term {}, and {} says of term {}", base.0, e.term, dir.show(BASE), base.1)));
                }
                if e.index == expect {
                    entries.push(e);
                    expect += 1;
                }
            }
            term = g.term;
            segs.push(Read { first, offsets: g.offsets, end: g.end as u64 });
        }
        // (No mark in the last record: an older version wrote on, and the
        // file says nothing about that.)
        let mark = mark.filter(|_| marks != Some(false));
        let synced = synced.max(mark.map_or(0, |m| m.index)).max(clean_mark(dir)?.unwrap_or(0));
        Ok(Found { base, number, segs, entries, bad, torn, remove, mark, marks, cuts, known, synced })
    }

    pub fn base(&self) -> (Index, Term) {
        self.base
    }

    /// The store's file number when the base was written; 0: not known.
    pub fn number(&self) -> u64 {
        self.number
    }

    pub fn last(&self) -> (Index, Term) {
        self.entries.last().map_or(self.base, |e| (e.index, e.term))
    }

    /// Is all of it there that was synced?
    fn whole(&self, dir: &Still) -> io::Result<()> {
        let last = self.last().0;
        if self.synced > last {
            let (path, at, lost) = match (self.bad, self.segs.last()) {
                (Some((first, at, lost)), _) => (dir.sub("wal").show(&seg_name(first)), at, lost),
                (None, Some(s)) if s.first + s.offsets.len() as Index > self.base.0 => (dir.sub("wal").show(&seg_name(s.first)), s.end as usize, last + 1),
                _ => (dir.show("wal"), 0, last + 1),
            };
            return Err(damaged(format!("the log is damaged: {path}, byte {at}, where entry {lost} should be. Entries up to {} were on this disk", self.synced)));
        }
        let term_of = |i: Index| if i == self.base.0 { Some(self.base.1) } else { i.checked_sub(self.base.0 + 1).and_then(|i| self.entries.get(i as usize)).map(|e| e.term) };
        if let Some((i, was, is)) = self.mark.and_then(|m| Some((m.index, m.term, term_of(m.index)?))).filter(|(_, was, is)| was != is) {
            return Err(damaged(format!("the log is damaged: entry {i} is of term {is}, and the one that was on this disk of term {was}")));
        }
        if self.mark.is_none() && self.marks == Some(true) {
            return Err(damaged(format!("{} is missing", dir.show(MARK))));
        }
        if self.mark.is_some() && self.known > self.cuts {
            return Err(damaged(format!("{} is older than the log: synced entries were taken back {} times, and it knows of {}", dir.show(MARK), self.known, self.cuts)));
        }
        Ok(())
    }

    /// Is the vote file as new as any that was seen when a mark was written?
    pub fn check_vote_file(&self, dir: &Still) -> io::Result<()> {
        let (now, seen) = (vote_counter(dir)?, self.mark.map_or(0, |m| m.votes));
        if now < seen {
            return Err(damaged(format!("{} is an older one: it was written {now} times, and there was one written {seen} times", dir.show(VOTES))));
        }
        Ok(())
    }
}

/// The log of a node about to start; an error if any of it is damaged.
pub fn read(dir: &Still) -> io::Result<Found> {
    let found = Found::read(dir)?;
    found.whole(dir)?;
    Ok(found)
}

/// What a stopped node's log holds, for `nadb log`. Changes nothing.
pub struct Look {
    pub base: (Index, Term),
    /// The last entry that can be read.
    pub last: (Index, Term),
    /// The highest entry that was synced, as far as the files say.
    pub synced: Index,
    /// Why a node does not start with it.
    pub damage: Option<String>,
}

pub fn look(dir: &Still) -> io::Result<Look> {
    let found = Found::read(dir)?;
    Ok(Look { base: found.base, last: found.last(), synced: found.synced, damage: found.whole(dir).err().map(|e| e.to_string()) })
}

/// Give up every entry after `keep`, for good, as a person decided. What was
/// synced is said to end there first: from then on the rest is a torn end.
pub fn give_up_after(dir: &Path, keep: Index) -> io::Result<()> {
    let found = Found::read(&dir.into())?;
    let base = found.base;
    let term = if keep == base.0 { Some(base.1) } else { found.entries.iter().find(|e| e.index == keep).map(|e| e.term) };
    let Some(term) = term else {
        return Err(io::Error::other(format!("entry {keep} cannot be read in this log")));
    };
    if clean_path(dir).exists() {
        disk::remove_file(&clean_path(dir))?;
    }
    save_mark(dir, &Mark { index: keep, term, cuts: found.cuts + 1, votes: vote_counter(&dir.into())? })?;
    let (mut w, _, _) = Wal::open(dir)?;
    if w.last_index() > keep {
        w.truncate(keep + 1)?;
    }
    w.sync()?;
    w.sync_mark()
}

/// A new mark file in place of the old one.
fn save_mark(dir: &Path, m: &Mark) -> io::Result<()> {
    let mut whole = m.bytes();
    whole.resize(SLOT as usize, 0);
    let tmp = dir.join("flushed.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(&whole)?;
    f.sync_all()?;
    disk::rename(&tmp, &mark_path(dir))?;
    disk::sync_dir(dir)
}

impl Wal {
    /// Open or create the log in `dir`; returns the log, its base, and the
    /// entries after the base that survived.
    pub fn open(dir: &Path) -> io::Result<(Wal, (Index, Term), Vec<Entry>)> {
        Self::open_with(dir, SEGMENT_BYTES)
    }

    pub fn open_with(dir: &Path, seg_limit: u64) -> io::Result<(Wal, (Index, Term), Vec<Entry>)> {
        disk::create_dir_all(dir)?;
        Self::open_read(dir, seg_limit, read(&dir.into())?)
    }

    /// Go on with the log that `read` found, and nothing changed since.
    pub fn open_read(dir: &Path, seg_limit: u64, found: Found) -> io::Result<(Wal, (Index, Term), Vec<Entry>)> {
        let wdir = dir.join("wal");
        sync_if_there(&base_path(dir))?;
        // (Its name too, before a segment below it goes: after a kill in the
        // middle of its first save and then a power cut there was neither.)
        disk::sync_dir(dir)?;
        let Found { base, number, segs, mut entries, bad, torn, remove, cuts, mark, .. } = found;
        let mut segs: Vec<Segment> = segs.into_iter().map(|s| Segment { first: s.first, path: seg_path(&wdir, s.first), offsets: s.offsets, end: s.end }).collect();
        let votes = mark.map_or(0, |m| m.votes);
        let last = base.0 + entries.len() as Index;
        if let Some((first, at, lost)) = &bad {
            eprintln!("nadb: the log ends at entry {}: what is after it ({}, byte {at}) had not been synced yet; cut off", lost - 1, seg_path(&wdir, *first).display());
        }
        disk::create_dir_all(&wdir)?;
        for first in remove {
            disk::remove_file(&seg_path(&wdir, first))?;
        }
        if torn > 0 {
            let s = segs.last().unwrap();
            let f = File::open(&s.path)?;
            f.set_len(s.end)?;
            f.sync_data()?;
        }
        // Drop leading segments that hold nothing above the base.
        while segs.len() > 1 && segs[0].last() <= base.0 {
            disk::remove_file(&segs[0].path)?;
            segs.remove(0);
        }
        if segs.is_empty() || segs.last().unwrap().last() < base.0 {
            // No segment continues the log after the base: start one there
            // (first: at no moment is there none).
            let path = seg_path(&wdir, base.0 + 1);
            File::create(&path)?;
            disk::sync_dir(&wdir)?;
            for s in segs.drain(..) {
                disk::remove_file(&s.path)?;
            }
            segs.push(Segment { first: base.0 + 1, path, offsets: Vec::new(), end: 0 });
            entries.clear();
        }
        // The node says of all this that it is on its disk. After a kill it may
        // be in the kernel's memory only, and so may a removal: an old segment
        // that came back would continue the log.
        for s in &segs {
            File::open(&s.path)?.sync_data()?;
        }
        disk::sync_dir(&wdir)?;
        disk::sync_dir(dir)?;
        let active = segs.last().unwrap();
        let file = Out::new(File::open(&active.path)?, active.path.clone(), active.end);
        let (room, synced) = (file.f.len()?, active.end);
        let mut terms = vec![base];
        for e in &entries {
            if terms.last().unwrap().1 != e.term {
                terms.push((e.index, e.term));
            }
        }
        // All of that is on the disk now, and the first new record says so.
        let marked = Mark { index: last, term: terms.last().unwrap().1, cuts, votes };
        let p = mark_path(dir);
        if !p.exists() {
            save_mark(dir, &marked)?;
        }
        let mark = File::open(&p)?;
        mark.write_sector_at(&marked.bytes(), 0)?;
        mark.sync_data()?;
        let w = Wal { dir: dir.to_path_buf(), segs, file, record: Enc(Vec::new()), base, unsynced: Vec::new(), dir_dirty: false, seg_limit, room, synced, terms, flushed: last, cuts, votes, number, mark, marked, mark_synced: true };
        debug_assert_eq!(w.last_index(), last);
        Ok((w, base, entries))
    }

    fn wdir(&self) -> PathBuf {
        self.dir.join("wal")
    }

    pub fn last_index(&self) -> Index {
        self.segs.last().unwrap().last()
    }

    fn term_at(&self, i: Index) -> Term {
        self.terms.iter().rev().find(|t| t.0 <= i).map_or(self.base.1, |t| t.1)
    }

    /// Say in the mark file that the log is on the disk up to `flushed`.
    fn write_mark(&mut self) -> io::Result<()> {
        let now = Mark { index: self.flushed, term: self.term_at(self.flushed), cuts: self.cuts, votes: self.votes };
        if now != self.marked {
            self.mark.write_sector_at(&now.bytes(), 0)?;
            (self.marked, self.mark_synced) = (now, false);
        }
        Ok(())
    }

    /// The vote file was saved, durably, for the `counter`th time: the mark
    /// says so from now on.
    pub fn voted(&mut self, counter: u64) -> io::Result<()> {
        self.votes = self.votes.max(counter);
        self.write_mark()
    }

    /// The mark file is not synced with the log: then it is behind after a
    /// power cut. Does it have to be?
    pub fn mark_waits(&self) -> bool {
        !self.mark_synced
    }

    pub fn sync_mark(&mut self) -> io::Result<()> {
        if !self.mark_synced {
            self.mark.sync_data()?;
            self.mark_synced = true;
        }
        Ok(())
    }

    fn roll(&mut self) -> io::Result<()> {
        self.file.flush()?;
        let first = self.last_index() + 1;
        let path = seg_path(&self.wdir(), first);
        let f = File::create(&path)?;
        let old = std::mem::replace(&mut self.file, Out::new(f, path.clone(), 0)).f;
        old.set_len(self.segs.last().unwrap().end)?;
        self.unsynced.push(old);
        (self.room, self.synced) = (0, 0);
        self.segs.push(Segment { first, path, offsets: Vec::new(), end: 0 });
        self.dir_dirty = true;
        Ok(())
    }

    pub fn append(&mut self, entries: &[Entry]) -> io::Result<()> {
        for e in entries {
            if e.index <= self.base.0 {
                continue; // already in the engine's state
            }
            if e.index <= self.last_index() {
                self.truncate(e.index)?;
            }
            assert_eq!(e.index, self.last_index() + 1, "log append with a gap");
            if self.segs.last().unwrap().end >= self.seg_limit {
                self.roll()?;
            }
            // The whole size at once: growing a buffer of many MB copies it under a
            // lock of the allocator, for which the main loop then waits (60 ms seen).
            let size = crate::codec::ENTRY_HEADER + e.payload.as_ref().map_or(0, |p| p.len()) + 3 * 8;
            let mut large;
            let enc = if size > 64 * 1024 {
                large = Enc(Vec::with_capacity(size));
                &mut large
            } else {
                self.record.0.clear();
                self.record.0.reserve_exact(size);
                &mut self.record
            };
            enc.entry(e).u64(self.flushed).u64(self.cuts).u64(self.terms.last().unwrap().1);
            let body = &enc.0;
            if self.terms.last().unwrap().1 != e.term {
                self.terms.push((e.index, e.term));
            }
            let seg = self.segs.last_mut().unwrap();
            seg.offsets.push(seg.end);
            self.file.write_all(&(body.len() as u32).to_le_bytes())?;
            self.file.write_all(body)?;
            self.file.write_all(&fnv64(body).to_le_bytes())?;
            seg.end += 4 + body.len() as u64 + 8;
        }
        Ok(())
    }

    pub fn truncate(&mut self, from: Index) -> io::Result<()> {
        let from = from.max(self.base.0 + 1);
        if from > self.last_index() {
            return Ok(());
        }
        self.file.flush()?;
        // First of all the mark, durably: it must never name what is cut, or
        // the cut looks like damage. New records say no more than it does.
        if self.flushed >= from {
            (self.flushed, self.cuts) = (from - 1, self.cuts + 1);
            self.write_mark()?;
            self.sync_mark()?;
        }
        while self.terms.len() > 1 && self.terms.last().unwrap().0 >= from {
            self.terms.pop();
        }
        // Remove whole segments after the one holding `from`, the last one
        // first: a power cut must not leave a gap.
        while self.segs.len() > 1 && self.segs.last().unwrap().first > from {
            let s = self.segs.pop().unwrap();
            disk::remove_file(&s.path)?;
            disk::sync_dir(&self.wdir())?;
        }
        let seg = self.segs.last_mut().unwrap();
        let cut = if from >= seg.first { seg.offsets[(from - seg.first) as usize] } else { 0 };
        seg.offsets.truncate((from.max(seg.first) - seg.first) as usize);
        seg.end = cut;
        let f = File::open(&seg.path)?;
        f.set_len(cut)?;
        (self.room, self.synced) = (cut, cut);
        self.file = Out::new(f, seg.path.clone(), cut);
        // On the disk before anything is written in its place: sectors arrive
        // in any order, and an old record behind a new one of the same length
        // would be read as part of the log.
        self.sync()
    }

    /// Entries up to `base` are now in the engine's durable state: record the
    /// new base durably, then delete segments that hold nothing above it.
    /// A base past the log's end empties it (a snapshot was installed).
    /// `number`: the store's by then (`durable_number`), 0 if it has none.
    pub fn set_base(&mut self, base: (Index, Term), number: u64) -> io::Result<()> {
        if base.0 <= self.base.0 {
            return Ok(());
        }
        if base.0 > self.last_index() {
            // Past the log's end (a snapshot): make it empty first, so that a
            // crash after the base write cannot find stale entries past it.
            self.truncate(self.base.0 + 1)?;
            self.sync()?;
        }
        let past_end = base.0 > self.last_index();
        save_base_and(&self.dir, base, number)?;
        self.number = number;
        self.base = base;
        if past_end {
            self.terms = vec![base];
        }
        while self.terms.get(1).is_some_and(|t| t.0 <= base.0) {
            self.terms.remove(0);
        }
        if past_end {
            // Start the active segment right after the base (first: at no
            // moment is there none).
            self.file.flush()?;
            let path = seg_path(&self.wdir(), base.0 + 1);
            let f = File::create(&path)?;
            disk::sync_dir(&self.wdir())?;
            for s in self.segs.drain(..) {
                disk::remove_file(&s.path)?;
            }
            self.file = Out::new(f, path.clone(), 0);
            self.segs.push(Segment { first: base.0 + 1, path, offsets: Vec::new(), end: 0 });
            self.unsynced.clear();
            (self.room, self.synced) = (0, 0);
            disk::sync_dir(&self.wdir())?;
            return Ok(());
        }
        while self.segs.len() > 1 && self.segs[0].last() <= base.0 {
            let s = self.segs.remove(0);
            disk::remove_file(&s.path)?;
        }
        Ok(())
    }

    /// A snapshot at `base` replaced the engine's state: drop the whole log
    /// (it may conflict with the snapshot) and record the base. When this
    /// returns, a restart finds the base and an empty log.
    pub fn install_base(&mut self, base: (Index, Term)) -> io::Result<()> {
        assert!(base.0 > self.base.0, "snapshot {} not past the log base {}", base.0, self.base.0);
        self.truncate(self.base.0 + 1)?;
        self.set_base(base, 0) // (another store takes the place of ours)
    }

    /// Writes were taken back, and the store has this number now; or another
    /// store is used (0). One from before must not be taken for it.
    pub fn store_is(&mut self, number: u64) -> io::Result<()> {
        if number != self.number {
            save_base_and(&self.dir, self.base, number)?;
            self.number = number;
        }
        Ok(())
    }

    /// Zeros past the records, when little is left. Not in a bulk load: it
    /// would write everything twice.
    fn make_room(&mut self) {
        let end = self.segs.last().unwrap().end;
        let small = end - self.synced < ROOM_LEFT;
        self.synced = end;
        if small && end + ROOM_LEFT > self.room {
            let from = self.room.max(end);
            // (A full disk: it goes on without.)
            if self.file.f.write_all_at(&vec![0; ROOM as usize], from).is_ok() {
                self.room = from + ROOM;
            }
        }
        self.room = self.room.max(end);
    }

    /// Make everything written so far durable.
    pub fn sync(&mut self) -> io::Result<()> {
        slow_disk();
        let end = self.segs.last().unwrap().end;
        // (With the zeros that it goes over the file's length is on the disk
        // too. A file that is not new has no other to be synced with it.)
        let inside = end.next_multiple_of(BLOCK as u64).max(end + ROOM_LEFT) <= self.room;
        if inside && self.file.can() && nadb_store::waits::LOG_SYNCS.time(|| self.file.through())? {
            debug_assert!(self.unsynced.is_empty() && !self.dir_dirty);
            self.synced = end;
            self.flushed = self.last_index();
            return self.write_mark();
        }
        self.file.flush()?;
        self.make_room();
        nadb_store::waits::LOG_SYNCS.time(|| {
            for f in self.unsynced.drain(..) {
                f.sync_data()?;
            }
            self.file.f.sync_data()
        })?;
        if self.dir_dirty {
            disk::sync_dir(&self.wdir())?;
            self.dir_dirty = false;
        }
        // (Not before the file's name is there too.)
        self.file.clean = true;
        // Not before all of it is there, and before anybody is told.
        self.flushed = self.last_index();
        self.write_mark()
    }
}

// ------------------------------------------- two slots: log base, term and vote

// Two 512-byte slots, written in turn and overwritten in place with one
// fdatasync (for the vote that is on the event loop, and a rename plus two
// fsyncs took seconds on a busy disk). Each: a counter u64, the value, fnv64
// of both. The higher counter wins. A slot is inside one sector, so a power
// cut leaves the old one or the new one: a slot that cannot be read is
// damage, and perhaps the newer one, a vote that was given. A new file has
// both from the start, with counters 2 and 3. (Older versions left the other
// one empty until the second save, with counter 1; that is taken, and the
// next save makes a new file.)
const SLOT: u64 = 512;

/// The newest value, its counter, and whether the file has both slots.
type Slots = Option<(u64, Vec<u8>, bool)>;

fn load_two(dir: &Still, name: &str, len: usize) -> io::Result<Slots> {
    let Some(buf) = dir.read(name)? else { return Ok(None) };
    let slot = |i: usize| {
        let b = buf.get(i * SLOT as usize..)?.get(..len + 16)?;
        let sum = u64::from_le_bytes(b[len + 8..].try_into().unwrap());
        (fnv64(&b[..len + 8]) == sum).then(|| (u64::from_le_bytes(b[..8].try_into().unwrap()), b[8..len + 8].to_vec()))
    };
    let empty = |i: usize| buf.get(i * SLOT as usize..(i + 1) * SLOT as usize).is_some_and(|b| b.iter().all(|x| *x == 0));
    match (slot(0), slot(1)) {
        (Some(a), Some(b)) => Ok(Some(if a.0 >= b.0 { (a.0, a.1, true) } else { (b.0, b.1, true) })),
        (None, Some((1, v))) if empty(0) => Ok(Some((1, v, false))),
        _ => Err(damaged(format!("{} is damaged", dir.show(name)))),
    }
}

/// `tail` of the counter: goes behind the checksum, where an older version
/// does not look.
fn save_two(path: &Path, prev: Slots, value: &[u8], tail: impl Fn(u64) -> Vec<u8>) -> io::Result<()> {
    let slot = |counter: u64| {
        let mut b = [&counter.to_le_bytes()[..], value].concat();
        b.extend_from_slice(&fnv64(&b).to_le_bytes());
        b.extend_from_slice(&tail(counter));
        b
    };
    if let Some((c, _, true)) = prev {
        let f = File::open(path)?;
        f.write_sector_at(&slot(c + 1), ((c + 1) % 2) * SLOT)?;
        return f.sync_data();
    }
    // Both at once, with a rename: the file is never half-made.
    let mut whole = vec![0u8; 2 * SLOT as usize];
    for c in [2, 3] {
        let b = slot(c);
        let at = (c % 2 * SLOT) as usize;
        whole[at..at + b.len()].copy_from_slice(&b);
    }
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(&whole)?;
    f.sync_all()?;
    disk::rename(&tmp, path)?;
    disk::sync_dir(path.parent().expect("a file in the node's directory"))
}

const BASE: &str = "logbase";

fn base_path(dir: &Path) -> PathBuf {
    dir.join(BASE)
}

/// Behind the base: the store's number then. It counts only with the counter
/// of its slot: an older version writes a slot and leaves this as it was.
fn number_tail(counter: u64, number: u64) -> Vec<u8> {
    let mut b = [counter.to_le_bytes(), number.to_le_bytes()].concat();
    b.extend_from_slice(&fnv64(&b).to_le_bytes());
    b
}

/// Index u64, term u64; and the store's number (0: not known).
#[allow(clippy::type_complexity)]
fn load_base_and(dir: &Still) -> io::Result<Option<((Index, Term), u64)>> {
    let word = |v: &[u8], i: usize| u64::from_le_bytes(v[8 * i..8 * i + 8].try_into().unwrap());
    let Some((c, v, _)) = load_two(dir, BASE, 16)? else { return Ok(None) };
    let at = ((c % 2) * SLOT) as usize + 32;
    let tail = dir.read(BASE)?.and_then(|b| b.get(at..at + 24).map(<[u8]>::to_vec)).filter(|t| *t == number_tail(c, word(t, 1)));
    Ok(Some(((word(&v, 0), word(&v, 1)), tail.map_or(0, |t| word(&t, 1)))))
}

pub fn load_base(dir: &Still) -> io::Result<Option<(Index, Term)>> {
    Ok(load_base_and(dir)?.map(|b| b.0))
}

pub fn save_base(dir: &Path, base: (Index, Term)) -> io::Result<()> {
    save_base_and(dir, base, 0)
}

fn save_base_and(dir: &Path, base: (Index, Term), number: u64) -> io::Result<()> {
    let value = [base.0.to_le_bytes(), base.1.to_le_bytes()].concat();
    save_two(&base_path(dir), load_two(&dir.into(), BASE, 16)?, &value, |c| number_tail(c, number))
}

/// A killed process may have left a file in the kernel's memory only.
fn sync_if_there(path: &Path) -> io::Result<()> {
    if path.exists() {
        File::open(path)?.sync_data()?;
    }
    Ok(())
}

fn hard_state_path(dir: &Path) -> PathBuf {
    dir.join(VOTES)
}

/// The longest promise this node may have made to a Peacekeeper, in µs
/// (docs/16-read-lease.md): 8 bytes and their checksum, replaced whole. The
/// vote file says it as well then (else an older `promise` put in the place of
/// this one would not be noticed); gives how often that was written.
pub fn save_promise(dir: &Path, us: u64) -> io::Result<Option<u64>> {
    let mut b = us.to_le_bytes().to_vec();
    b.extend_from_slice(&fnv64(&b).to_le_bytes());
    let tmp = dir.join("promise.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&b)?;
        f.sync_all()?;
    }
    disk::rename(&tmp, &dir.join("promise"))?;
    disk::sync_dir(dir)?;
    match read_vote(&dir.into())? {
        Some(vote) => save_vote(dir, &vote, Some(us)).map(Some),
        None => Ok(None),
    }
}

/// What `save_promise` wrote: None if there is no such file; an error if it
/// cannot be read or is damaged.
pub fn load_promise(dir: &Path) -> io::Result<Option<u64>> {
    let b = match fs::read(dir.join("promise")) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if b.len() != 16 || fnv64(&b[..8]).to_le_bytes() != b[8..] {
        return Err(io::Error::other("the promise file is damaged"));
    }
    Ok(Some(u64::from_le_bytes(b[..8].try_into().unwrap())))
}

/// The promise a node waits out at its start (docs/16-read-lease.md, b): the
/// one on disk; none for a new node. A node with data and no readable
/// promise may have given any (the file lost, or an election timeout
/// longer then than now), so it waits the longest one allowed: the same
/// rule for a first start after an upgrade from a version without it.
///
/// Gives (the promise to wait out, what the file holds: 0 for none).
pub fn promise_at_start(dir: &Path, fresh: bool) -> (u64, u64) {
    let most = nadb_core::MAX_ELECTION_TIMEOUT;
    let said = vote_says(&dir.into()).unwrap_or(Some(None));
    let why = match load_promise(dir) {
        // (A vote file that does not say that all is there is of a version
        // that kept the promise in one place only.)
        Ok(Some(us)) if said.is_none_or(|p| p == Some(us)) => return (us.min(most), us),
        Ok(Some(_)) => "the promise on disk is not the one that the vote file knows of, so one of them is an older file".to_string(),
        Ok(None) if fresh && said.flatten().is_none() => return (0, 0),
        Ok(None) => "no promise on disk (lost, or written by a version before it)".to_string(),
        Err(e) => e.to_string(),
    };
    eprintln!("nadb: {}: this node votes only after the longest promise allowed ({} s)", why, most / 1_000_000);
    (most, 0)
}

const VOTES: &str = "hardstate";

/// Term u64, voted flag u8, voted id u32.
const VOTE: usize = 13;

fn decode_vote(v: &[u8]) -> HardState {
    HardState { term: u64::from_le_bytes(v[..8].try_into().unwrap()), voted_for: (v[8] == 1).then(|| u32::from_le_bytes(v[9..13].try_into().unwrap())) }
}

fn load_vote(dir: &Still) -> io::Result<Slots> {
    if let Some(b) = dir.read(VOTES)?.filter(|b| b.len() == 21) {
        // The format before the two slots.
        if fnv64(&b[..VOTE]) != u64::from_le_bytes(b[VOTE..].try_into().unwrap()) {
            return Err(damaged(format!("{} is damaged", dir.show(VOTES))));
        }
        return Ok(Some((0, b[..VOTE].to_vec(), false)));
    }
    load_two(dir, VOTES, VOTE)
}

/// How often the vote file was written.
pub fn vote_counter(dir: &Still) -> io::Result<u64> {
    Ok(load_vote(dir)?.map_or(0, |v| v.0))
}

pub fn read_vote(dir: &Still) -> io::Result<Option<HardState>> {
    Ok(load_vote(dir)?.map(|(_, v, _)| decode_vote(&v)))
}

fn clean_path(dir: &Path) -> PathBuf {
    dir.join(CLEAN)
}

const CLEAN: &str = "stopped-clean";

/// The node stops, and all it ever said is on the disk: its log ends at `last`.
pub fn mark_clean(dir: &Path, last: (Index, Term)) -> io::Result<()> {
    let mut f = fs::File::create(clean_path(dir))?;
    writeln!(f, "{} {}", last.0, last.1)?;
    f.sync_all()?;
    disk::sync_dir(dir)
}

/// Where such a stop says that the log ends, if it was the last one.
fn clean_mark(dir: &Still) -> io::Result<Option<Index>> {
    Ok(dir.read(CLEAN)?.and_then(|b| String::from_utf8_lossy(&b).split_once(' ')?.0.parse().ok()))
}

/// Whether the last stop was such a one. Asked once: the mark is gone, on the
/// disk too, before this node says anything again.
pub fn take_clean(dir: &Path, last: (Index, Term)) -> io::Result<bool> {
    let p = clean_path(dir);
    let mark = match fs::read_to_string(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    fs::remove_file(&p)?;
    disk::sync_dir(dir)?;
    Ok(mark == format!("{} {}\n", last.0, last.1))
}

/// At start: what it gives is on the disk.
pub fn load_hard_state(dir: &Path) -> io::Result<Option<HardState>> {
    let found = read_vote(&dir.into())?;
    if found.is_some() {
        sync_if_there(&hard_state_path(dir))?;
        disk::sync_dir(dir)?;
    }
    Ok(found)
}

/// A term is on the disk before anything of it is logged. So a log without a
/// vote file, or with a later term, has lost a vote that was given.
pub fn check_vote(dir: &Still, hard: &Option<HardState>, last: (Index, Term)) -> io::Result<()> {
    match hard {
        None if last.0 > 0 => Err(damaged(format!("{} is missing beside a log that ends at entry {}", dir.show(VOTES), last.0))),
        Some(h) if h.term < last.1 => Err(damaged(format!("{} says term {}, and the log has entries of term {}", dir.show(VOTES), h.term, last.1))),
        _ => Ok(()),
    }
}

/// Gives how often it was written by now, for `Wal::voted`.
pub fn save_hard_state(dir: &Path, h: &HardState) -> io::Result<u64> {
    let promise = match vote_says(&dir.into())? {
        Some(promise) => promise,
        None => load_promise(dir).unwrap_or(None),
    };
    save_vote(dir, h, promise)
}

fn save_vote(dir: &Path, h: &HardState, promise: Option<u64>) -> io::Result<u64> {
    let mut v = h.term.to_le_bytes().to_vec();
    v.push(h.voted_for.is_some() as u8);
    v.extend_from_slice(&h.voted_for.unwrap_or(0).to_le_bytes());
    let whole = dir.join(crate::parts::NODE).exists();
    let tail = |c| if whole { [&WHOLE[..], &promise.map_or(Vec::new(), |p| number_tail(c, p))].concat() } else { Vec::new() };
    let had = load_vote(&dir.into())?;
    let counter = had.as_ref().filter(|s| s.2).map_or(3, |s| s.0 + 1);
    save_two(&hard_state_path(dir), had, &v, tail)?;
    Ok(counter)
}

/// Behind the vote, once the directory has all its parts (parts.rs).
const WHOLE: &[u8; 8] = b"allparts";

/// Does the last vote written say that? False without a vote file.
pub fn vote_says_whole(dir: &Still) -> io::Result<bool> {
    Ok(vote_says(dir)?.is_some())
}

/// None: not that. Else the last promise that was saved, if one was.
fn vote_says(dir: &Still) -> io::Result<Option<Option<u64>>> {
    let Some((c, _, true)) = load_vote(dir)? else { return Ok(None) };
    let b = dir.read(VOTES)?.unwrap_or_default();
    let tail = b.get(((c % 2) * SLOT) as usize + VOTE + 16..).unwrap_or_default();
    if tail.get(..8) != Some(WHOLE) {
        return Ok(None);
    }
    let promise = tail.get(8..32).map(|t| (t, u64::from_le_bytes(t[8..16].try_into().unwrap())));
    Ok(Some(promise.filter(|(t, p)| *t == number_tail(c, *p)).map(|(_, p)| p)))
}

/// Records as the versions before the marks wrote them.
#[cfg(test)]
pub fn older_records(entries: &[Entry]) -> Vec<u8> {
    let mut raw = Vec::new();
    for e in entries {
        let mut enc = Enc::new();
        enc.entry(e);
        raw.extend_from_slice(&(enc.0.len() as u32).to_le_bytes());
        raw.extend_from_slice(&enc.0);
        raw.extend_from_slice(&fnv64(&enc.0).to_le_bytes());
    }
    raw
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::fs::FileExt;

    /// What a large write leaves when it is cut short reads as the start of a
    /// record at every byte: with a sum over each of them this takes minutes.
    #[test]
    fn a_large_torn_tail_is_passed_over_quickly() {
        let mut buf = [0u8, 0, 4, 0].repeat(1 << 20);
        let body = {
            let mut enc = Enc::new();
            enc.entry(&Entry::new(2, 9, vec![7; 100])).u64(8).u64(1).u64(2);
            enc.0
        };
        buf.extend((body.len() as u32).to_le_bytes());
        buf.extend(&body);
        buf.extend(fnv64(&body).to_le_bytes());
        let from = std::time::Instant::now();
        assert_eq!(synced_after(&buf, 0, 7, 1), 8, "the good record behind it is found");
        assert!(from.elapsed().as_secs() < 10, "{:?}", from.elapsed());
    }

    #[test]
    fn the_promise_file() {
        let d = tmpdir("promise");
        fs::create_dir_all(&d).unwrap();
        let most = nadb_core::MAX_ELECTION_TIMEOUT;
        assert_eq!(promise_at_start(&d, true), (0, 0), "a new node promised nothing");
        // (Not its election timeout now: it may have had a longer one, the
        // file lost, or it was written by an older version.)
        assert_eq!(promise_at_start(&d, false), (most, 0), "data and no promise: the longest allowed, and none on disk");
        save_promise(&d, 1_000_000).unwrap();
        assert_eq!(load_promise(&d).unwrap(), Some(1_000_000));
        assert_eq!(promise_at_start(&d, false), (1_000_000, 1_000_000));
        for bad in [&b"broken"[..], &b""[..], &[0u8; 15][..], &[0u8; 17][..]] {
            std::fs::write(d.join("promise"), bad).unwrap();
            assert!(load_promise(&d).is_err());
            assert_eq!(promise_at_start(&d, false), (most, 0), "unreadable, empty or short: the longest allowed");
        }
        // Beside a vote file that says that the directory is whole.
        std::fs::write(d.join(crate::parts::NODE), b"").unwrap();
        let vote = HardState { term: 3, voted_for: Some(1) };
        save_hard_state(&d, &vote).unwrap();
        save_promise(&d, 500_000).unwrap();
        let (file, votes) = (std::fs::read(d.join("promise")).unwrap(), std::fs::read(d.join(VOTES)).unwrap());
        save_hard_state(&d, &vote).unwrap();
        assert_eq!(promise_at_start(&d, false), (500_000, 500_000), "a vote keeps it");
        save_promise(&d, 2_000_000).unwrap();
        assert_eq!(promise_at_start(&d, false), (2_000_000, 2_000_000));
        std::fs::write(d.join("promise"), file).unwrap();
        assert_eq!(promise_at_start(&d, false), (most, 0), "an older promise file");
        assert_eq!(promise_at_start(&d, true), (most, 0));
        save_promise(&d, 2_000_000).unwrap();
        std::fs::write(d.join(VOTES), votes).unwrap();
        assert_eq!(promise_at_start(&d, false), (most, 0), "an older vote file");
        std::fs::remove_file(d.join("promise")).unwrap();
        assert_eq!(promise_at_start(&d, true), (most, 0), "none, and one was given");
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nadb-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn es(from: Index, to: Index, term: Term) -> Vec<Entry> {
        (from..=to).map(|i| Entry::new(term, i, vec![i as u8; 100])).collect()
    }

    fn segs(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d.join("wal")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn record_buffer_is_reused_and_bounded() {
        let d = tmpdir("record-buffer");
        let (mut w, _, _) = Wal::open(&d).unwrap();
        let mut entries = es(1, 2, 1);
        entries.push(Entry::new(2, 3, vec![5; 128 * 1024]));
        entries.push(Entry::new(2, 4, vec![6; 17]));
        w.append(&entries[..1]).unwrap();
        let first = w.record.0.as_ptr();
        w.append(&entries[1..2]).unwrap();
        assert_eq!(w.record.0.as_ptr(), first);
        w.append(&entries[2..3]).unwrap();
        assert_eq!(w.record.0.as_ptr(), first);
        assert!(w.record.0.capacity() <= 64 * 1024);
        w.append(&entries[3..]).unwrap();
        w.sync().unwrap();
        drop(w);
        let (mut w, _, restored) = Wal::open(&d).unwrap();
        assert_eq!(restored, entries);
        // Growing from 40 to 60 KiB must not double to an 80 KiB buffer.
        for (index, kib) in [(5, 40), (6, 60)] {
            w.append(&[Entry::new(2, index, vec![0; kib * 1024])]).unwrap();
            assert!(w.record.0.capacity() <= 64 * 1024);
        }
        drop(w);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn append_reopen_truncate() {
        let d = tmpdir("wal");
        {
            let (mut w, base, es) = Wal::open(&d).unwrap();
            assert_eq!(base, (0, 0));
            assert!(es.is_empty());
            let es: Vec<Entry> = (1..=5).map(|i| Entry::new(1, i, format!("v{}", i).into_bytes())).collect();
            w.append(&es).unwrap();
            w.truncate(4).unwrap();
            w.append(&[Entry::new(2, 4, b"new".to_vec())]).unwrap();
            w.sync().unwrap();
        }
        let (_, _, es) = Wal::open(&d).unwrap();
        assert_eq!(es.len(), 4);
        assert_eq!(es[3].term, 2);
        assert_eq!(es[3].payload.as_deref().map(|p| &p[..]), Some(&b"new"[..]));
        let _ = fs::remove_dir_all(&d);
    }

    /// Where the records of a segment end: the rest is room.
    fn records_end(p: &Path) -> u64 {
        let b = fs::read(p).unwrap();
        b.iter().rposition(|x| *x != 0).map_or(0, |i| i as u64 + 1)
    }

    #[test]
    fn room_ahead_of_the_records() {
        let d = tmpdir("room");
        let p = {
            let (mut w, _, _) = Wal::open(&d).unwrap();
            w.append(&es(1, 3, 1)).unwrap();
            w.sync().unwrap();
            d.join("wal").join(&segs(&d)[0])
        };
        let len = fs::metadata(&p).unwrap().len();
        assert!(len >= ROOM && records_end(&p) < 1000);
        // It is no damage, is used, and is not made again.
        {
            let (mut w, _, got) = Wal::open(&d).unwrap();
            assert_eq!(got.len(), 3);
            for i in 4..=50 {
                w.append(&[Entry::new(1, i, vec![7; 100])]).unwrap();
                w.sync().unwrap();
            }
            assert_eq!(fs::metadata(&p).unwrap().len(), len);
            w.truncate(20).unwrap();
            w.append(&[Entry::new(2, 20, b"x".to_vec())]).unwrap();
            w.sync().unwrap();
        }
        let (mut w, _, got) = Wal::open(&d).unwrap();
        assert_eq!((got.len(), got[19].term), (20, 2));
        // Records that never reached the disk, later ones that did.
        w.append(&[Entry::new(2, 21, vec![9; 100]), Entry::new(2, 22, vec![9; 100])]).unwrap();
        drop(w); // (writes them, without a sync)
        let end = records_end(&p);
        OpenOptions::new().write(true).open(&p).unwrap().write_all_at(&[0; 150], end - 260).unwrap();
        assert_eq!(Wal::open(&d).unwrap().2.len(), 20);
        assert_eq!(fs::metadata(&p).unwrap().len(), records_end(&p));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn torn_tail_is_cut() {
        let d = tmpdir("torn");
        {
            let (mut w, _, _) = Wal::open(&d).unwrap();
            w.append(&es(1, 2, 1)).unwrap();
            w.sync().unwrap();
            w.append(&es(3, 3, 1)).unwrap(); // not synced
        }
        // Chop the last record in half, as a crash mid-write would.
        let p = d.join("wal").join(&segs(&d)[0]);
        let len = records_end(&p);
        OpenOptions::new().write(true).open(&p).unwrap().set_len(len - 50).unwrap();
        let (mut w, _, got) = Wal::open(&d).unwrap();
        assert_eq!(got.len(), 2);
        w.append(&[Entry::new(1, 3, b"again".to_vec())]).unwrap();
        w.sync().unwrap();
        drop(w);
        let (_, _, got) = Wal::open(&d).unwrap();
        assert_eq!(got.len(), 3);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn segments_roll_truncate_across_and_reopen() {
        let d = tmpdir("roll");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.append(&es(1, 50, 1)).unwrap();
            w.sync().unwrap();
            assert!(segs(&d).len() >= 5, "expected several segments, got {:?}", segs(&d));
            // Cut back into an earlier segment: later ones go.
            w.truncate(13).unwrap();
            assert_eq!(w.last_index(), 12);
            w.append(&es(13, 20, 2)).unwrap();
            w.sync().unwrap();
        }
        let (w, _, got) = Wal::open_with(&d, 1_000).unwrap();
        assert_eq!(got.len(), 20);
        assert!(got.iter().enumerate().all(|(i, e)| e.index == i as Index + 1));
        assert_eq!(got[12].term, 2);
        assert_eq!(w.last_index(), 20);
        let _ = fs::remove_dir_all(&d);
    }

    /// A cut just where a segment begins: that segment is emptied, the one
    /// before is kept whole (planted fault 37 of
    /// docs/mutants/core-20261229-first.jsonl).
    #[test]
    fn a_cut_at_the_first_entry_of_a_segment() {
        let d = tmpdir("cut-at-first");
        let at;
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.append(&es(1, 50, 1)).unwrap();
            w.sync().unwrap();
            assert!(w.segs.len() >= 4, "expected several segments, got {:?}", segs(&d));
            at = w.segs[2].first;
            w.truncate(at).unwrap();
            assert_eq!(w.last_index(), at - 1);
            w.append(&es(at, at + 5, 2)).unwrap();
            w.sync().unwrap();
        }
        let (w, _, got) = Wal::open_with(&d, 1_000).unwrap();
        assert_eq!(got.iter().map(|e| (e.index, e.term)).collect::<Vec<_>>(), (1..=at + 5).map(|i| (i, if i < at { 1 } else { 2 })).collect::<Vec<_>>());
        assert_eq!(w.last_index(), at + 5);
        let _ = fs::remove_dir_all(&d);
    }

    /// A cut took back synced entries, others were written in their place, and
    /// a power cut left the old ones behind those: whole records with the right
    /// numbers, but from before the cut. No damage: the node starts without them.
    #[test]
    fn old_records_behind_a_torn_tail_are_no_damage() {
        let d = synced_log("old-behind");
        let (p, from) = place(&d, 14);
        let first = p.file_name().unwrap().to_str().unwrap()[4..].parse::<Index>().unwrap();
        assert!(first <= 12, "one file has 12 to 14");
        let old = fs::read(&p).unwrap();
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.truncate(12).unwrap();
            w.append(&es(12, 13, 2)).unwrap();
            w.sync().unwrap();
            w.sync_mark().unwrap();
        }
        assert_eq!(load_mark(&Still::from(&d)).unwrap().map(|m| (m.index, m.cuts)), Some((13, 1)));
        let mut now = fs::read(&p).unwrap();
        let read = read_segment(&now, first, None);
        assert_eq!((read.entries.len() as Index, read.end), (14 - first, from), "the old record starts where the new ones end");
        now.truncate(from);
        now.extend_from_slice(&old[from..]);
        assert!(record(&now, from).is_some_and(|(e, mark, ..)| e.index == 14 && mark.is_some_and(|m| m.1 == 0)));
        fs::write(&p, now).unwrap();
        let got = Wal::open_with(&d, 1_000).map(|(_, _, es)| es.iter().map(|e| (e.index, e.term)).collect::<Vec<_>>()).map_err(|e| e.to_string());
        assert_eq!(got, Ok((1..=13).map(|i| (i, if i < 12 { 1 } else { 2 })).collect()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn compaction_drops_whole_segments_and_keeps_the_tail() {
        let d = tmpdir("compact");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.append(&es(1, 60, 3)).unwrap();
            w.sync().unwrap();
            let before = segs(&d).len();
            w.set_base((45, 3), 0).unwrap();
            assert!(segs(&d).len() < before, "no segment removed");
            w.append(&es(61, 70, 3)).unwrap();
            w.sync().unwrap();
            // Compacting to exactly the end keeps the segment (no data is dropped from disk).
            w.set_base((70, 3), 0).unwrap();
            assert_eq!(w.last_index(), 70);
        }
        let (mut w, base, got) = Wal::open_with(&d, 1_000).unwrap();
        assert_eq!(base, (70, 3));
        assert!(got.is_empty());
        w.append(&es(71, 72, 4)).unwrap();
        w.sync().unwrap();
        drop(w);
        let (_, base, got) = Wal::open_with(&d, 1_000).unwrap();
        assert_eq!(base, (70, 3));
        assert_eq!(got.iter().map(|e| e.index).collect::<Vec<_>>(), vec![71, 72]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn compacted_reopen_skips_entries_below_the_base() {
        let d = tmpdir("skip");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1 << 20).unwrap();
            w.append(&es(1, 30, 1)).unwrap();
            w.sync().unwrap();
            w.set_base((20, 1), 0).unwrap(); // one segment: nothing deleted, entries skipped on open
        }
        let (_, base, got) = Wal::open_with(&d, 1 << 20).unwrap();
        assert_eq!(base, (20, 1));
        assert_eq!(got.first().map(|e| e.index), Some(21));
        assert_eq!(got.len(), 10);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn install_base_empties_the_log() {
        let d = tmpdir("install");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.append(&es(1, 40, 1)).unwrap();
            w.sync().unwrap();
            w.install_base((25, 7)).unwrap(); // below our end: the tail still goes
            assert_eq!(w.last_index(), 25);
            w.append(&es(26, 27, 7)).unwrap();
            w.sync().unwrap();
        }
        let (_, base, got) = Wal::open_with(&d, 1_000).unwrap();
        assert_eq!(base, (25, 7));
        assert_eq!(got.iter().map(|e| (e.index, e.term)).collect::<Vec<_>>(), vec![(26, 7), (27, 7)]);
        assert_eq!(segs(&d).len(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn base_past_the_end_starts_a_fresh_segment() {
        let d = tmpdir("past");
        {
            let (mut w, _, _) = Wal::open(&d).unwrap();
            w.append(&es(1, 3, 1)).unwrap();
            w.sync().unwrap();
            w.set_base((900, 5), 0).unwrap(); // a witness moving its base
            w.append(&es(901, 901, 5)).unwrap();
            w.sync().unwrap();
        }
        let (_, base, got) = Wal::open(&d).unwrap();
        assert_eq!(base, (900, 5));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].index, 901);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn torn_middle_segment_drops_later_ones() {
        let d = tmpdir("tornmid");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.append(&es(1, 40, 1)).unwrap(); // not synced
        }
        let names = segs(&d);
        assert!(names.len() >= 3);
        let p = d.join("wal").join(&names[1]);
        let len = records_end(&p);
        OpenOptions::new().write(true).open(&p).unwrap().set_len(len - 30).unwrap();
        let (w, _, got) = Wal::open_with(&d, 1_000).unwrap();
        assert!(got.iter().enumerate().all(|(i, e)| e.index == i as Index + 1));
        assert_eq!(w.last_index(), got.len() as Index);
        assert!(got.len() < 40);
        assert_eq!(segs(&d).len(), 2);
        let _ = fs::remove_dir_all(&d);
    }

    /// Every file under `d` with its bytes.
    fn image(d: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() { out.extend(image(&p)) } else { out.push((p.clone(), fs::read(&p).unwrap())) }
        }
        out.sort();
        out
    }

    fn put_back(d: &Path, files: &[(PathBuf, Vec<u8>)]) {
        let _ = fs::remove_dir_all(d);
        for (p, b) in files {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b).unwrap();
        }
    }

    /// A log of 24 entries, each three synced before the next, over several segments.
    fn synced_log(name: &str) -> PathBuf {
        let d = tmpdir(name);
        let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
        for i in 0..8 {
            w.append(&es(3 * i + 1, 3 * i + 3, 1)).unwrap();
            w.sync().unwrap();
        }
        assert!(segs(&d).len() >= 3);
        d
    }

    /// The file with entry `i`, and where in it.
    fn place(d: &Path, i: Index) -> (PathBuf, usize) {
        let first = segs(d).iter().map(|n| n[4..].parse::<Index>().unwrap()).filter(|f| *f <= i).max().unwrap();
        let p = seg_path(&d.join("wal"), first);
        let at = read_segment(&fs::read(&p).unwrap(), first, None).offsets[(i - first) as usize] as usize;
        (p, at)
    }

    /// `what` has to be refused with nothing changed; what happened if not.
    fn went_on(d: &Path, what: &str) -> Option<String> {
        let found = image(d);
        let got = Wal::open_with(d, 1_000).map(|(_, base, es)| (base, es.len()));
        match got {
            Err(_) if image(d) == found => None,
            Err(e) => Some(format!("{what}: refused ({e}), but the files were changed")),
            Ok((base, n)) => Some(format!("{what}: opened with {n} entries after base {}", base.0)),
        }
    }

    #[test]
    fn damage_below_the_last_sync_is_refused() {
        let d = synced_log("damage");
        let whole = image(&d);
        let mut bad = Vec::new();
        let mut index = 0;
        for name in segs(&d) {
            let p = d.join("wal").join(&name);
            let all = whole.iter().find(|f| f.0 == p).unwrap().1.clone();
            let offs = read_segment(&all, index + 1, None).offsets;
            let end = all.iter().rposition(|x| *x != 0).unwrap() + 1;
            for (n, at) in offs.iter().map(|o| *o as usize).enumerate() {
                index += 1;
                let next = offs.get(n + 1).map_or(end, |o| *o as usize);
                for what in ["cut before", "cut inside", "length flipped", "entry flipped", "sum flipped", "zeroed", "swapped with the next"] {
                    let mut b = all.clone();
                    match what {
                        "cut before" => b.truncate(at),
                        "cut inside" => b.truncate(at + 50),
                        "length flipped" => b[at] ^= 4,
                        "entry flipped" => b[at + 60] ^= 1,
                        "sum flipped" => b[next - 1] ^= 1,
                        "zeroed" => b[at..next].fill(0),
                        _ if n + 1 == offs.len() => continue,
                        _ => {
                            let to = offs.get(n + 2).map_or(end, |o| *o as usize);
                            b[at..to].rotate_left(next - at);
                        }
                    }
                    put_back(&d, &whole);
                    fs::write(&p, &b).unwrap();
                    bad.extend(went_on(&d, &format!("entry {index} {what}")));
                }
            }
        }
        assert_eq!(index, 24);
        let _ = fs::remove_dir_all(&d);
        assert!(bad.is_empty(), "{} went on, first: {:#?}", bad.len(), &bad[..bad.len().min(5)]);
    }

    #[test]
    fn a_missing_segment_is_refused() {
        let d = synced_log("missing");
        let whole = image(&d);
        let mut bad = Vec::new();
        for name in segs(&d) {
            put_back(&d, &whole);
            fs::remove_file(d.join("wal").join(&name)).unwrap();
            bad.extend(went_on(&d, &format!("without {name}")));
        }
        put_back(&d, &whole);
        fs::remove_dir_all(d.join("wal")).unwrap();
        bad.extend(went_on(&d, "without any"));
        let _ = fs::remove_dir_all(&d);
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn a_damaged_log_base_is_refused() {
        let d = synced_log("lostbase");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.set_base((10, 1), 0).unwrap();
            w.set_base((20, 1), 0).unwrap();
        }
        let whole = image(&d);
        assert!(!segs(&d).contains(&format!("seg-{:020}", 1)));
        let mut bad = Vec::new();
        fs::remove_file(base_path(&d)).unwrap();
        bad.extend(went_on(&d, "no base file"));
        put_back(&d, &whole);
        let newest = load_two(&Still::from(&d), BASE, 16).unwrap().unwrap().0;
        let mut b = fs::read(base_path(&d)).unwrap();
        b[((newest % 2) * SLOT) as usize + 9] ^= 1;
        fs::write(base_path(&d), &b).unwrap();
        bad.extend(went_on(&d, "newest slot flipped"));
        let _ = fs::remove_dir_all(&d);
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// (A slot lies in one sector: a cut leaves the old one or the new one.)
    #[test]
    fn a_damaged_vote_is_refused() {
        let d = tmpdir("lostvote");
        fs::create_dir_all(&d).unwrap();
        save_hard_state(&d, &HardState { term: 7, voted_for: None }).unwrap();
        save_hard_state(&d, &HardState { term: 7, voted_for: Some(2) }).unwrap();
        let newest = load_vote(&Still::from(&d)).unwrap().unwrap().0;
        let p = hard_state_path(&d);
        let mut b = fs::read(&p).unwrap();
        b[((newest % 2) * SLOT) as usize + 9] ^= 1;
        fs::write(&p, &b).unwrap();
        let got = load_hard_state(&d);
        let _ = fs::remove_dir_all(&d);
        assert!(got.is_err(), "node 2 had the vote of term 7, and now it says {got:?}");
        assert!(check_vote(&Still::from(&d), &None, (0, 0)).is_ok());
        assert!(check_vote(&Still::from(&d), &None, (3, 1)).is_err());
        assert!(check_vote(&Still::from(&d), &Some(HardState { term: 2, voted_for: None }), (3, 2)).is_ok());
        assert!(check_vote(&Still::from(&d), &Some(HardState { term: 2, voted_for: None }), (3, 3)).is_err());
    }

    /// The mark file: below a whole log it is only old, above it or of
    /// another term something is gone. Without it the records tell.
    #[test]
    fn the_mark_file() {
        let d = synced_log("mark");
        let whole = image(&d);
        let p = mark_path(&d);
        let at = |index, term| Mark { index, term, cuts: 0, votes: 0 };
        assert_eq!(load_mark(&Still::from(&d)).unwrap(), Some(at(24, 1)));
        let with = |b: Vec<u8>| {
            put_back(&d, &whole);
            fs::write(&p, b).unwrap();
            Wal::open_with(&d, 1_000).map(|(_, _, es)| es.len()).map_err(|e| e.to_string())
        };
        assert_eq!(with(at(20, 1).bytes()), Ok(24));
        assert_eq!(load_mark(&Still::from(&d)).unwrap(), Some(at(24, 1)));
        assert!(with(at(25, 1).bytes()).unwrap_err().contains("where entry 25 should be. Entries up to 25"));
        assert!(with(at(24, 2).bytes()).unwrap_err().contains("entry 24 is of term 1"));
        assert!(with(vec![7; 24]).unwrap_err().contains("flushed is damaged"));
        put_back(&d, &whole);
        fs::remove_file(&p).unwrap();
        assert!(went_on(&d, "no mark file").is_none());
        // An old one, after a power cut: only the last batch is not covered.
        for lost in 1..=24 {
            put_back(&d, &whole);
            fs::write(&p, at(18, 1).bytes()).unwrap();
            let (p, from) = place(&d, lost);
            let mut b = fs::read(&p).unwrap();
            b[from + 60] ^= 1;
            fs::write(&p, b).unwrap();
            assert_eq!(went_on(&d, "").is_none(), lost < 22, "entry {lost}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Another leader's entries in the place of synced ones: whatever of that
    /// reached the disk, it is no damage.
    #[test]
    fn the_mark_goes_down_before_the_log() {
        let d = synced_log("lower");
        let whole = image(&d);
        let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
        w.truncate(12).unwrap();
        assert_eq!(load_mark(&Still::from(&d)).unwrap(), Some(Mark { index: 11, term: 1, cuts: 1, votes: 0 }));
        w.append(&es(12, 13, 2)).unwrap();
        w.file.flush().unwrap();
        assert_eq!(load_mark(&Still::from(&d)).unwrap(), Some(Mark { index: 11, term: 1, cuts: 1, votes: 0 }));
        let b = fs::read(&w.segs.last().unwrap().path).unwrap();
        let at = *w.segs.last().unwrap().offsets.last().unwrap() as usize;
        assert_eq!(record(&b, at).unwrap().1, Some((11, 1)));
        w.sync().unwrap();
        assert_eq!(load_mark(&Still::from(&d)).unwrap(), Some(Mark { index: 13, term: 2, cuts: 1, votes: 0 }));
        // The power went after the mark: the old log is still there.
        put_back(&d, &whole);
        let low = Mark { index: 11, term: 1, cuts: 1, votes: 0 }.bytes();
        fs::write(mark_path(&d), &low).unwrap();
        assert_eq!(Wal::open_with(&d, 1_000).unwrap().2.len(), 24);
        // Or parts of it: here the first entry cut is, and later ones are not.
        put_back(&d, &whole);
        fs::write(mark_path(&d), &low).unwrap();
        let (p, from) = place(&d, 12);
        let mut b = fs::read(&p).unwrap();
        let end = record(&b, from).unwrap().3;
        b[from..end].fill(0);
        fs::write(&p, b).unwrap();
        assert_eq!(Wal::open_with(&d, 1_000).unwrap().2.len(), 11);
        let _ = fs::remove_dir_all(&d);
    }

    /// Records of an older version have no mark, and it left the file alone.
    #[test]
    fn a_log_of_an_older_version() {
        let old = |entries: &[Entry]| older_records(entries);
        let d = tmpdir("older");
        let p = seg_path(&d.join("wal"), 1);
        let write = |b: &[u8]| {
            let _ = fs::remove_dir_all(d.join("wal"));
            fs::create_dir_all(d.join("wal")).unwrap();
            fs::write(&p, b).unwrap();
        };
        let raw = old(&es(1, 9, 1));
        write(&raw);
        assert_eq!(Wal::open(&d).unwrap().2.len(), 9);
        // It cut back what we had, and wrote less than our mark says.
        write(&old(&es(1, 5, 2)));
        assert_eq!(Wal::open(&d).unwrap().2.len(), 5);
        // A torn end; and good records after a bad one, which it cannot explain.
        write(&raw[..raw.len() - 9]);
        assert_eq!(Wal::open(&d).unwrap().2.len(), 8);
        let mut b = raw.clone();
        b[raw.len() / 2] ^= 1;
        write(&b);
        assert!(went_on(&d, "").is_none());
        // It was stopped cleanly, and something is missing.
        write(&raw[..raw.len() - 9]);
        mark_clean(&d, (9, 1)).unwrap();
        assert!(went_on(&d, "").is_none());
        let _ = fs::remove_dir_all(&d);
    }

    /// The name of a new segment could not be synced: the next sync does it,
    /// or says that it cannot, and does not go past it.
    #[test]
    fn a_sync_after_a_failed_one_leaves_nothing_behind() {
        use nadb_power::{Fault, Op, Recorder, EIO};
        let d = tmpdir("dirfail");
        let r = Recorder::start(&d);
        let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
        w.append(&es(1, 40, 1)).unwrap();
        w.sync().unwrap();
        while !w.dir_dirty {
            let next = w.last_index() + 1;
            w.append(&es(next, next, 1)).unwrap();
        }
        r.inject(Some(Fault { nth: 0, on: |op| matches!(op, Op::SyncDir { .. }), errno: EIO, stays: false }), None);
        assert!(w.sync().is_err());
        let next = w.last_index() + 1;
        w.append(&es(next, next, 1)).unwrap();
        w.sync().unwrap();
        assert!(!w.dir_dirty, "done, and the new segment's name is not on the disk");
        r.stop();
        let _ = fs::remove_dir_all(&d);
    }

    /// Batches of all sizes, some past the kernel's memory and some not: the
    /// file is the one that flushes alone would have made, at every sync.
    #[test]
    fn written_through_or_flushed_it_is_the_same_log() {
        let (d, e) = (tmpdir("through"), tmpdir("flushed"));
        let (mut a, _, _) = Wal::open_with(&d, 200_000).unwrap();
        let (mut b, _, _) = Wal::open_with(&e, 200_000).unwrap();
        let (mut rng, mut next, mut through) = (nadb_core::SmallRng::new(7), 1, 0);
        for turn in 0..600 {
            let size = [0, 30, 300, 4_000, 4_096, 9_000, 150_000][rng.below(if turn % 50 == 0 { 7 } else { 6 }) as usize];
            let new: Vec<Entry> = (0..1 + rng.below(3)).map(|i| Entry::new(1, next + i, vec![next as u8 | 1; size])).collect();
            next += new.len() as Index;
            if rng.below(40) == 0 && next > 20 {
                let from = next - new.len() as Index - 3;
                a.truncate(from).unwrap();
                b.truncate(from).unwrap();
                next = from;
                continue;
            }
            a.append(&new).unwrap();
            b.append(&new).unwrap();
            if rng.below(5) == 0 {
                continue; // (synced with the next)
            }
            b.file.clean = false;
            let end = a.segs.last().unwrap().end;
            through += (a.file.can() && end.next_multiple_of(BLOCK as u64).max(end + ROOM_LEFT) <= a.room) as u32;
            a.sync().unwrap();
            b.sync().unwrap();
            assert_eq!((a.flushed, a.marked.index), (b.flushed, b.marked.index));
            for (x, y) in a.segs.iter().zip(&b.segs) {
                let (x, y, end) = (fs::read(&x.path).unwrap(), fs::read(&y.path).unwrap(), x.end as usize);
                assert!(x[..end] == y[..end], "turn {turn}");
                assert!(x[end..].iter().all(|b| *b == 0), "turn {turn}: something after the last record");
            }
        }
        assert!(through > 100, "only {through} went through");
        drop((a, b));
        assert_eq!(Wal::open_with(&d, 200_000).unwrap().2, Wal::open_with(&e, 200_000).unwrap().2);
        let _ = (fs::remove_dir_all(&d), fs::remove_dir_all(&e));
    }

    /// Of writes that were not synced, any may be on the disk: that is a torn
    /// end, however many good records come after the first one missing.
    #[test]
    fn a_last_batch_out_of_order_is_a_torn_end() {
        for limit in [1_000, 1 << 20] {
            let d = tmpdir("unordered");
            {
                let (mut w, _, _) = Wal::open_with(&d, limit).unwrap();
                w.append(&es(1, 9, 1)).unwrap();
                w.sync().unwrap();
                w.append(&es(10, 14, 1)).unwrap();
                w.file.flush().unwrap();
            }
            let whole = image(&d);
            for lost in 1..32u32 {
                put_back(&d, &whole);
                for name in segs(&d) {
                    let p = d.join("wal").join(&name);
                    let first: Index = name[4..].parse().unwrap();
                    let mut b = fs::read(&p).unwrap();
                    let offs = read_segment(&b, first, None).offsets;
                    let end = records_end(&p) as usize;
                    for (n, at) in offs.iter().enumerate() {
                        let i = first + n as Index;
                        if i >= 10 && lost & (1 << (i - 10)) != 0 {
                            b[*at as usize..offs.get(n + 1).map_or(end, |o| *o as usize)].fill(0);
                        }
                    }
                    fs::write(&p, &b).unwrap();
                }
                let got = Wal::open_with(&d, limit).unwrap().2.len();
                assert_eq!(got as u32, 9 + lost.trailing_zeros(), "lost {lost:05b}, segments of {limit}");
            }
            let _ = fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn base_file_with_a_bad_slot_is_refused() {
        let d = tmpdir("basefile");
        fs::create_dir_all(&d).unwrap();
        for i in 1..6 {
            save_base(&d, (i * 10, i)).unwrap();
            assert_eq!(load_base(&Still::from(&d)).unwrap(), Some((i * 10, i)));
        }
        // Either slot damaged: refused, the good one may be the older one.
        let p = base_path(&d);
        let whole = fs::read(&p).unwrap();
        for slot in [0, 1] {
            let mut buf = whole.clone();
            buf[slot * SLOT as usize + 9] ^= 0xff;
            fs::write(&p, &buf).unwrap();
            assert!(load_base(&Still::from(&d)).is_err());
            buf[slot * SLOT as usize..][..SLOT as usize].fill(0);
            fs::write(&p, &buf).unwrap();
            assert!(load_base(&Still::from(&d)).is_err());
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn hard_state_round_trip() {
        let d = tmpdir("hs");
        fs::create_dir_all(&d).unwrap();
        assert_eq!(load_hard_state(&d).unwrap(), None);
        let h = HardState { term: 7, voted_for: Some(2) };
        save_hard_state(&d, &h).unwrap();
        assert_eq!(load_hard_state(&d).unwrap(), Some(h.clone()));
        // Later saves alternate slots; each is read back.
        for t in 8..14 {
            let h = HardState { term: t, voted_for: if t % 3 == 0 { None } else { Some(t as u32) } };
            save_hard_state(&d, &h).unwrap();
            assert_eq!(load_hard_state(&d).unwrap(), Some(h));
        }
        // As an older version left it after its first save: one slot, counter 1.
        let p = hard_state_path(&d);
        let mut buf = vec![0u8; 2 * SLOT as usize];
        let mut b = [&1u64.to_le_bytes()[..], &7u64.to_le_bytes(), &[1, 2, 0, 0, 0]].concat();
        b.extend_from_slice(&fnv64(&b).to_le_bytes());
        buf[SLOT as usize..][..b.len()].copy_from_slice(&b);
        fs::write(&p, &buf).unwrap();
        assert_eq!(load_hard_state(&d).unwrap(), Some(h.clone()));
        save_hard_state(&d, &h).unwrap();
        assert_eq!(load_vote(&Still::from(&d)).unwrap().map(|v| (v.0, v.2)), Some((3, true)));
        // Its second save made both; one of them empty is damage.
        let mut buf = fs::read(&p).unwrap();
        buf[SLOT as usize..].fill(0);
        fs::write(&p, &buf).unwrap();
        assert!(load_hard_state(&d).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_clean_stop_counts_once_and_for_this_log_only() {
        let d = tmpdir("clean");
        fs::create_dir_all(&d).unwrap();
        assert!(!take_clean(&d, (7, 2)).unwrap());
        mark_clean(&d, (7, 2)).unwrap();
        assert!(take_clean(&d, (7, 2)).unwrap());
        assert!(!take_clean(&d, (7, 2)).unwrap());
        mark_clean(&d, (7, 2)).unwrap();
        assert!(!take_clean(&d, (6, 2)).unwrap());
        assert!(!take_clean(&d, (7, 2)).unwrap());
        let _ = fs::remove_dir_all(&d);
    }
}

/// For tests only: NADB_TEST_SYNC_MS makes each sync of the log that much
/// slower, a slow disk without root (scripts/limit-cases-test.js).
fn slow_disk() {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| std::env::var("NADB_TEST_SYNC_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}
