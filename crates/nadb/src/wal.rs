//! Write-ahead log on a real disk, plus the hard state and log base files.
//!
//! The log is a directory of segment files `wal/seg-<first index>`, each a
//! sequence of records `[u32 len][body][u64 fnv64(body)]`, a body being the
//! entry and then, as two u64, up to which index the log was synced when it
//! was written, and how often it had been cut back until then. (Older versions
//! wrote no such mark and pass over it.) A new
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
//! skipped on open. A log from before segments (one file `log`) is adopted as
//! the first segment.
//!
//! The segment is filled with zeros ahead of the records (`make_room`), so a
//! sync writes data only and not the file's new length too: about a third of
//! the time. Zeros after the last record are no record and no damage.
//!
//! Hard state (term, vote) and the log base are small and written
//! synchronously, each to two alternating slots (see below).

use std::fs;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use nadb_core::{Entry, HardState, Index, Term};
use nadb_store::disk::{self, File};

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

impl Segment {
    fn last(&self) -> Index {
        self.first + self.offsets.len() as Index - 1 // first - 1 when empty
    }
}

pub struct Wal {
    dir: PathBuf,
    segs: Vec<Segment>,
    /// The last segment, open for appends.
    file: BufWriter<File>,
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
    mark: File,
    /// What the mark file says, and whether that is synced.
    marked: Mark,
    mark_synced: bool,
}

fn seg_path(wdir: &Path, first: Index) -> PathBuf {
    wdir.join(format!("seg-{:020}", first))
}

/// What the file `flushed` says: the log is on the disk up to this entry,
/// and so many times synced entries were cut off it.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Mark {
    index: Index,
    term: Term,
    cuts: u64,
}

/// The record at `pos`: its entry, the mark in it (index, cuts), and where it ends.
fn record(buf: &[u8], pos: usize) -> Option<(Entry, Option<(Index, u64)>, usize)> {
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
    Some((e, mark, start + n + 8))
}

/// Read one segment's records; returns the entries and their offsets, the
/// byte length that held good records, and whether the last has a mark.
fn read_segment(buf: &[u8], first: Index) -> (Vec<Entry>, Vec<u64>, usize, Option<bool>) {
    let (mut entries, mut offsets, mut pos, mut marks) = (Vec::new(), Vec::new(), 0, None);
    while let Some((e, mark, end)) = record(buf, pos) {
        if e.index != first + entries.len() as Index {
            break;
        }
        offsets.push(pos as u64);
        entries.push(e);
        marks = Some(mark.is_some());
        pos = end;
    }
    (entries, offsets, pos, marks)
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
        match record(buf, pos).filter(|_| n >= 25 && (lost..far).contains(&index)) {
            Some((_, mark, end)) => {
                most = most.max(mark.map_or(lost, |(i, c)| if c < cuts { 0 } else { i }));
                pos = end;
            }
            None => pos += 1,
        }
    }
    most
}

fn mark_path(dir: &Path) -> PathBuf {
    dir.join("flushed")
}

impl Mark {
    fn bytes(&self) -> Vec<u8> {
        let mut b = [self.index.to_le_bytes(), self.term.to_le_bytes(), self.cuts.to_le_bytes()].concat();
        b.extend_from_slice(&fnv64(&b).to_le_bytes());
        b
    }
}

/// The mark file; None: there is none.
fn load_mark(dir: &Path) -> io::Result<Option<Mark>> {
    let b = match fs::read(mark_path(dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let word = |i: usize| b.get(8 * i..8 * i + 8).map_or(0, |w| u64::from_le_bytes(w.try_into().unwrap()));
    let m = Mark { index: word(0), term: word(1), cuts: word(2) };
    if !b.starts_with(&m.bytes()) {
        return Err(damaged(format!("{} is damaged", mark_path(dir).display())));
    }
    Ok(Some(m))
}

/// Before anything was changed or said.
pub(crate) fn damaged(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what}. Nothing was changed, and this node does not start: others may rely on what it no longer has. The way out: when all other nodes run, move this directory away and start with an empty one, and it gets a copy. Not while another node is down: what only this one has would be gone. What is left here: nadb log --dir DIR (docs/02-write-path.md, 5)"))
}

/// What is in a log's files. Reading them changes nothing.
pub struct Found {
    base: (Index, Term),
    segs: Vec<Segment>,
    entries: Vec<Entry>,
    /// The first place that cannot be read on from: file, byte, and the entry
    /// that should be there.
    bad: Option<(PathBuf, usize, Index)>,
    /// Bytes to cut off the last of `segs`.
    torn: usize,
    remove: Vec<PathBuf>,
    mark: Option<Mark>,
    /// Does the last record say how far the log was synced?
    marks: Option<bool>,
    cuts: u64,
    /// The highest entry that anything here says was synced.
    synced: Index,
}

impl Found {
    fn read(dir: &Path, base: (Index, Term)) -> io::Result<Found> {
        let wdir = dir.join("wal");
        let mut firsts: Vec<Index> = Vec::new();
        let list = match fs::read_dir(&wdir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            l => Some(l?),
        };
        for ent in list.into_iter().flatten() {
            let name = ent?.file_name().to_string_lossy().into_owned();
            if let Some(n) = name.strip_prefix("seg-").and_then(|n| n.parse::<Index>().ok()) {
                firsts.push(n);
            }
        }
        firsts.sort_unstable();
        let mark = load_mark(dir)?;
        let cuts = mark.map_or(0, |m| m.cuts);
        let mut segs: Vec<Segment> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut expect = base.0 + 1; // next index the log must continue with
        let mut bad: Option<(PathBuf, usize, Index)> = None;
        let mut torn = 0; // bytes to cut off the last of `segs`
        let mut remove = Vec::new();
        let mut synced = 0;
        let mut marks = None; // has the last record one?
        for (i, &first) in firsts.iter().enumerate() {
            let path = seg_path(&wdir, first);
            if firsts.get(i + 1).is_some_and(|&nf| nf <= base.0 + 1) {
                remove.push(path); // every entry in it is at or below the base
                continue;
            }
            let buf = fs::read(&path)?;
            if first > expect && bad.is_none() {
                bad = Some((path.clone(), 0, expect)); // a gap
            }
            if let Some((_, _, lost)) = bad {
                synced = synced.max(synced_after(&buf, 0, lost, cuts));
                remove.push(path);
                continue;
            }
            let (es, offs, good, has) = read_segment(&buf, first);
            marks = has.or(marks);
            if buf[good..].iter().any(|b| *b != 0) {
                let lost = first + es.len() as Index;
                synced = synced.max(synced_after(&buf, good + 1, lost, cuts));
                bad = Some((path.clone(), good, lost));
                torn = buf.len() - good;
            }
            for e in es {
                if e.index == expect {
                    entries.push(e);
                    expect += 1;
                }
            }
            segs.push(Segment { first, path, offsets: offs, end: good as u64 });
        }
        // (No mark in the last record: an older version wrote on, and the
        // file says nothing about that.)
        let mark = mark.filter(|_| marks != Some(false));
        let synced = synced.max(mark.map_or(0, |m| m.index)).max(clean_mark(dir).unwrap_or(0));
        Ok(Found { base, segs, entries, bad, torn, remove, mark, marks, cuts, synced })
    }

    pub fn base(&self) -> (Index, Term) {
        self.base
    }

    pub fn last(&self) -> (Index, Term) {
        self.entries.last().map_or(self.base, |e| (e.index, e.term))
    }

    /// Is all of it there that was synced?
    fn whole(&self, dir: &Path) -> io::Result<()> {
        let last = self.base.0 + self.entries.len() as Index;
        if self.synced > last {
            let (path, at, lost) = self.bad.clone().unwrap_or_else(|| match self.segs.last() {
                Some(s) if s.last() >= self.base.0 => (s.path.clone(), s.end as usize, last + 1),
                _ => (dir.join("wal"), 0, last + 1),
            });
            return Err(damaged(format!("the log is damaged: {}, byte {at}, where entry {lost} should be. Entries up to {} were on this disk", path.display(), self.synced)));
        }
        let term_of = |i: Index| if i == self.base.0 { Some(self.base.1) } else { i.checked_sub(self.base.0 + 1).and_then(|i| self.entries.get(i as usize)).map(|e| e.term) };
        if let Some((i, was, is)) = self.mark.and_then(|m| Some((m.index, m.term, term_of(m.index)?))).filter(|(_, was, is)| was != is) {
            return Err(damaged(format!("the log is damaged: entry {i} is of term {is}, and the one that was on this disk of term {was}")));
        }
        if self.mark.is_none() && self.marks == Some(true) {
            return Err(damaged(format!("{} is missing", mark_path(dir).display())));
        }
        Ok(())
    }
}

/// The log of a node about to start; an error if any of it is damaged.
/// Changes nothing.
pub fn read(dir: &Path) -> io::Result<Found> {
    let found = Found::read(dir, load_base(dir)?.unwrap_or((0, 0)))?;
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

pub fn look(dir: &Path) -> io::Result<Look> {
    let base = load_base(dir)?.unwrap_or((0, 0));
    let found = Found::read(dir, base)?;
    let last = found.entries.last().map_or(base, |e| (e.index, e.term));
    Ok(Look { base, last, synced: found.synced, damage: found.whole(dir).err().map(|e| e.to_string()) })
}

/// Give up every entry after `keep`, for good, as a person decided. What was
/// synced is said to end there first: from then on the rest is a torn end.
pub fn give_up_after(dir: &Path, keep: Index) -> io::Result<()> {
    let base = load_base(dir)?.unwrap_or((0, 0));
    let found = Found::read(dir, base)?;
    let term = if keep == base.0 { Some(base.1) } else { found.entries.iter().find(|e| e.index == keep).map(|e| e.term) };
    let Some(term) = term else {
        return Err(io::Error::other(format!("entry {keep} cannot be read in this log")));
    };
    if clean_path(dir).exists() {
        disk::remove_file(&clean_path(dir))?;
    }
    save_mark(dir, &Mark { index: keep, term, cuts: found.cuts + 1 })?;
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
        let wdir = dir.join("wal");
        disk::create_dir_all(dir)?;
        let legacy = dir.join("log");
        if legacy.exists() {
            disk::create_dir_all(&wdir)?;
            disk::rename(&legacy, &seg_path(&wdir, 1))?;
            disk::sync_dir(&wdir)?;
            disk::sync_dir(dir)?;
        }
        Self::open_read(dir, seg_limit, read(dir)?)
    }

    /// Go on with the log that `read` found, and nothing changed since.
    pub fn open_read(dir: &Path, seg_limit: u64, found: Found) -> io::Result<(Wal, (Index, Term), Vec<Entry>)> {
        let wdir = dir.join("wal");
        sync_if_there(&base_path(dir))?;
        // (Its name too, before a segment below it goes: after a kill in the
        // middle of its first save and then a power cut there was neither.)
        disk::sync_dir(dir)?;
        let Found { base, mut segs, mut entries, bad, torn, remove, cuts, .. } = found;
        let last = base.0 + entries.len() as Index;
        if let Some((path, at, lost)) = &bad {
            eprintln!("nadb: the log ends at entry {}: what is after it ({}, byte {at}) had not been synced yet; cut off", lost - 1, path.display());
        }
        disk::create_dir_all(&wdir)?;
        for path in remove {
            disk::remove_file(&path)?;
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
        let mut f = File::open(&active.path)?;
        f.seek(SeekFrom::Start(active.end))?;
        let (room, synced) = (f.len()?, active.end);
        let mut terms = vec![base];
        for e in &entries {
            if terms.last().unwrap().1 != e.term {
                terms.push((e.index, e.term));
            }
        }
        // All of that is on the disk now, and the first new record says so.
        let marked = Mark { index: last, term: terms.last().unwrap().1, cuts };
        let p = mark_path(dir);
        if !p.exists() {
            save_mark(dir, &marked)?;
        }
        let file = File::open(&p)?;
        file.write_sector_at(&marked.bytes(), 0)?;
        file.sync_data()?;
        let w = Wal { dir: dir.to_path_buf(), segs, file: BufWriter::with_capacity(1 << 20, f), base, unsynced: Vec::new(), dir_dirty: false, seg_limit, room, synced, terms, flushed: last, cuts, mark: file, marked, mark_synced: true };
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
        let now = Mark { index: self.flushed, term: self.term_at(self.flushed), cuts: self.cuts };
        if now != self.marked {
            self.mark.write_sector_at(&now.bytes(), 0)?;
            (self.marked, self.mark_synced) = (now, false);
        }
        Ok(())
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
        let old = std::mem::replace(&mut self.file, BufWriter::with_capacity(1 << 20, f));
        let old = old.into_inner().map_err(|e| e.into_error())?;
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
            let mut enc = Enc::new();
            enc.entry(e).u64(self.flushed).u64(self.cuts);
            let body = enc.0;
            if self.terms.last().unwrap().1 != e.term {
                self.terms.push((e.index, e.term));
            }
            let seg = self.segs.last_mut().unwrap();
            seg.offsets.push(seg.end);
            self.file.write_all(&(body.len() as u32).to_le_bytes())?;
            self.file.write_all(&body)?;
            self.file.write_all(&fnv64(&body).to_le_bytes())?;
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
        let mut f = f;
        f.seek(SeekFrom::Start(cut))?;
        self.file = BufWriter::with_capacity(1 << 20, f);
        // On the disk before anything is written in its place: sectors arrive
        // in any order, and an old record behind a new one of the same length
        // would be read as part of the log.
        self.sync()
    }

    /// Entries up to `base` are now in the engine's durable state: record the
    /// new base durably, then delete segments that hold nothing above it.
    /// A base past the log's end empties it (a snapshot was installed).
    pub fn set_base(&mut self, base: (Index, Term)) -> io::Result<()> {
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
        save_base(&self.dir, base)?;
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
            self.file = BufWriter::with_capacity(1 << 20, f);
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
        self.set_base(base)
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
            if self.file.get_ref().write_all_at(&vec![0; ROOM as usize], from).is_ok() {
                self.room = from + ROOM;
            }
        }
        self.room = self.room.max(end);
    }

    /// Make everything written so far durable.
    pub fn sync(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.make_room();
        for f in self.unsynced.drain(..) {
            f.sync_data()?;
        }
        self.file.get_ref().sync_data()?;
        if self.dir_dirty {
            disk::sync_dir(&self.wdir())?;
            self.dir_dirty = false;
        }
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

fn load_two(path: &Path, len: usize) -> io::Result<Slots> {
    let buf = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let slot = |i: usize| {
        let b = buf.get(i * SLOT as usize..)?.get(..len + 16)?;
        let sum = u64::from_le_bytes(b[len + 8..].try_into().unwrap());
        (fnv64(&b[..len + 8]) == sum).then(|| (u64::from_le_bytes(b[..8].try_into().unwrap()), b[8..len + 8].to_vec()))
    };
    let empty = |i: usize| buf.get(i * SLOT as usize..(i + 1) * SLOT as usize).is_some_and(|b| b.iter().all(|x| *x == 0));
    match (slot(0), slot(1)) {
        (Some(a), Some(b)) => Ok(Some(if a.0 >= b.0 { (a.0, a.1, true) } else { (b.0, b.1, true) })),
        (None, Some((1, v))) if empty(0) => Ok(Some((1, v, false))),
        _ => Err(damaged(format!("{} is damaged", path.display()))),
    }
}

/// `tail`: goes behind the checksum, where an older version does not look.
fn save_two(path: &Path, prev: Slots, value: &[u8], tail: &[u8]) -> io::Result<()> {
    let slot = |counter: u64| {
        let mut b = [&counter.to_le_bytes()[..], value].concat();
        b.extend_from_slice(&fnv64(&b).to_le_bytes());
        b.extend_from_slice(tail);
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

fn base_path(dir: &Path) -> PathBuf {
    dir.join("logbase")
}

/// Index u64, term u64.
pub fn load_base(dir: &Path) -> io::Result<Option<(Index, Term)>> {
    let word = |v: &[u8], i: usize| u64::from_le_bytes(v[8 * i..8 * i + 8].try_into().unwrap());
    Ok(load_two(&base_path(dir), 16)?.map(|(_, v, _)| (word(&v, 0), word(&v, 1))))
}

pub fn save_base(dir: &Path, base: (Index, Term)) -> io::Result<()> {
    let p = base_path(dir);
    save_two(&p, load_two(&p, 16)?, &[base.0.to_le_bytes(), base.1.to_le_bytes()].concat(), &[])
}

/// A killed process may have left a file in the kernel's memory only.
fn sync_if_there(path: &Path) -> io::Result<()> {
    if path.exists() {
        File::open(path)?.sync_data()?;
    }
    Ok(())
}

fn hard_state_path(dir: &Path) -> PathBuf {
    dir.join("hardstate")
}

/// Term u64, voted flag u8, voted id u32.
const VOTE: usize = 13;

fn decode_vote(v: &[u8]) -> HardState {
    HardState { term: u64::from_le_bytes(v[..8].try_into().unwrap()), voted_for: (v[8] == 1).then(|| u32::from_le_bytes(v[9..13].try_into().unwrap())) }
}

fn load_vote(dir: &Path) -> io::Result<Slots> {
    let p = hard_state_path(dir);
    if fs::metadata(&p).is_ok_and(|m| m.len() == 21) {
        // The format before the two slots.
        let b = fs::read(&p)?;
        if fnv64(&b[..VOTE]) != u64::from_le_bytes(b[VOTE..].try_into().unwrap()) {
            return Err(damaged(format!("{} is damaged", p.display())));
        }
        return Ok(Some((0, b[..VOTE].to_vec(), false)));
    }
    load_two(&p, VOTE)
}

fn clean_path(dir: &Path) -> PathBuf {
    dir.join("stopped-clean")
}

/// The node stops, and all it ever said is on the disk: its log ends at `last`.
pub fn mark_clean(dir: &Path, last: (Index, Term)) -> io::Result<()> {
    let mut f = fs::File::create(clean_path(dir))?;
    writeln!(f, "{} {}", last.0, last.1)?;
    f.sync_all()?;
    disk::sync_dir(dir)
}

/// Where such a stop says that the log ends, if it was the last one.
fn clean_mark(dir: &Path) -> Option<Index> {
    fs::read_to_string(clean_path(dir)).ok()?.split_once(' ')?.0.parse().ok()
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
    let found = load_vote(dir)?.map(|(_, v, _)| decode_vote(&v));
    if found.is_some() {
        sync_if_there(&hard_state_path(dir))?;
        disk::sync_dir(dir)?;
    }
    Ok(found)
}

/// A term is on the disk before anything of it is logged. So a log without a
/// vote file, or with a later term, has lost a vote that was given.
pub fn check_vote(dir: &Path, hard: &Option<HardState>, last: (Index, Term)) -> io::Result<()> {
    match hard {
        None if last.0 > 0 => Err(damaged(format!("{} is missing beside a log that ends at entry {}", hard_state_path(dir).display(), last.0))),
        Some(h) if h.term < last.1 => Err(damaged(format!("{} says term {}, and the log has entries of term {}", hard_state_path(dir).display(), h.term, last.1))),
        _ => Ok(()),
    }
}

pub fn save_hard_state(dir: &Path, h: &HardState) -> io::Result<()> {
    let mut v = h.term.to_le_bytes().to_vec();
    v.push(h.voted_for.is_some() as u8);
    v.extend_from_slice(&h.voted_for.unwrap_or(0).to_le_bytes());
    let tail: &[u8] = if dir.join(crate::parts::NODE).exists() { WHOLE } else { &[] };
    save_two(&hard_state_path(dir), load_vote(dir)?, &v, tail)
}

/// Behind the vote, once the directory has all its parts (parts.rs).
const WHOLE: &[u8; 8] = b"allparts";

/// Does the last vote written say that? False without a vote file.
pub fn vote_says_whole(dir: &Path) -> io::Result<bool> {
    let Some((c, _, true)) = load_vote(dir)? else { return Ok(false) };
    let at = ((c % 2) * SLOT) as usize;
    Ok(fs::read(hard_state_path(dir))?.get(at..).is_some_and(|b| b.get(VOTE + 16..VOTE + 24) == Some(WHOLE)))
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

    #[test]
    fn compaction_drops_whole_segments_and_keeps_the_tail() {
        let d = tmpdir("compact");
        {
            let (mut w, _, _) = Wal::open_with(&d, 1_000).unwrap();
            w.append(&es(1, 60, 3)).unwrap();
            w.sync().unwrap();
            let before = segs(&d).len();
            w.set_base((45, 3)).unwrap();
            assert!(segs(&d).len() < before, "no segment removed");
            w.append(&es(61, 70, 3)).unwrap();
            w.sync().unwrap();
            // Compacting to exactly the end keeps the segment (no data is dropped from disk).
            w.set_base((70, 3)).unwrap();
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
            w.set_base((20, 1)).unwrap(); // one segment: nothing deleted, entries skipped on open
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
            w.set_base((900, 5)).unwrap(); // a witness moving its base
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
        let at = read_segment(&fs::read(&p).unwrap(), first).1[(i - first) as usize] as usize;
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
            let offs = read_segment(&all, index + 1).1;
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
            w.set_base((10, 1)).unwrap();
            w.set_base((20, 1)).unwrap();
        }
        let whole = image(&d);
        assert!(!segs(&d).contains(&format!("seg-{:020}", 1)));
        let mut bad = Vec::new();
        fs::remove_file(base_path(&d)).unwrap();
        bad.extend(went_on(&d, "no base file"));
        put_back(&d, &whole);
        let newest = load_two(&base_path(&d), 16).unwrap().unwrap().0;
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
        let newest = load_vote(&d).unwrap().unwrap().0;
        let p = hard_state_path(&d);
        let mut b = fs::read(&p).unwrap();
        b[((newest % 2) * SLOT) as usize + 9] ^= 1;
        fs::write(&p, &b).unwrap();
        let got = load_hard_state(&d);
        let _ = fs::remove_dir_all(&d);
        assert!(got.is_err(), "node 2 had the vote of term 7, and now it says {got:?}");
        assert!(check_vote(&d, &None, (0, 0)).is_ok());
        assert!(check_vote(&d, &None, (3, 1)).is_err());
        assert!(check_vote(&d, &Some(HardState { term: 2, voted_for: None }), (3, 2)).is_ok());
        assert!(check_vote(&d, &Some(HardState { term: 2, voted_for: None }), (3, 3)).is_err());
    }

    /// The mark file: below a whole log it is only old, above it or of
    /// another term something is gone. Without it the records tell.
    #[test]
    fn the_mark_file() {
        let d = synced_log("mark");
        let whole = image(&d);
        let p = mark_path(&d);
        let at = |index, term| Mark { index, term, cuts: 0 };
        assert_eq!(load_mark(&d).unwrap(), Some(at(24, 1)));
        let with = |b: Vec<u8>| {
            put_back(&d, &whole);
            fs::write(&p, b).unwrap();
            Wal::open_with(&d, 1_000).map(|(_, _, es)| es.len()).map_err(|e| e.to_string())
        };
        assert_eq!(with(at(20, 1).bytes()), Ok(24));
        assert_eq!(load_mark(&d).unwrap(), Some(at(24, 1)));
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
        assert_eq!(load_mark(&d).unwrap(), Some(Mark { index: 11, term: 1, cuts: 1 }));
        w.append(&es(12, 13, 2)).unwrap();
        w.file.flush().unwrap();
        assert_eq!(load_mark(&d).unwrap(), Some(Mark { index: 11, term: 1, cuts: 1 }));
        let b = fs::read(&w.segs.last().unwrap().path).unwrap();
        let at = *w.segs.last().unwrap().offsets.last().unwrap() as usize;
        assert_eq!(record(&b, at).unwrap().1, Some((11, 1)));
        w.sync().unwrap();
        assert_eq!(load_mark(&d).unwrap(), Some(Mark { index: 13, term: 2, cuts: 1 }));
        // The power went after the mark: the old log is still there.
        put_back(&d, &whole);
        let low = Mark { index: 11, term: 1, cuts: 1 }.bytes();
        fs::write(mark_path(&d), &low).unwrap();
        assert_eq!(Wal::open_with(&d, 1_000).unwrap().2.len(), 24);
        // Or parts of it: here the first entry cut is, and later ones are not.
        put_back(&d, &whole);
        fs::write(mark_path(&d), &low).unwrap();
        let (p, from) = place(&d, 12);
        let mut b = fs::read(&p).unwrap();
        let end = record(&b, from).unwrap().2;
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
                    let offs = read_segment(&b, first).1;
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
    fn legacy_single_log_file_is_adopted() {
        let d = tmpdir("legacy");
        fs::create_dir_all(&d).unwrap();
        let mut raw = Vec::new();
        for e in es(1, 4, 1) {
            let mut enc = Enc::new();
            enc.entry(&e);
            raw.extend_from_slice(&(enc.0.len() as u32).to_le_bytes());
            raw.extend_from_slice(&enc.0);
            raw.extend_from_slice(&fnv64(&enc.0).to_le_bytes());
        }
        fs::write(d.join("log"), &raw).unwrap();
        let (_, base, got) = Wal::open(&d).unwrap();
        assert_eq!(base, (0, 0));
        assert_eq!(got.len(), 4);
        assert!(!d.join("log").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn base_file_with_a_bad_slot_is_refused() {
        let d = tmpdir("basefile");
        fs::create_dir_all(&d).unwrap();
        for i in 1..6 {
            save_base(&d, (i * 10, i)).unwrap();
            assert_eq!(load_base(&d).unwrap(), Some((i * 10, i)));
        }
        // Either slot damaged: refused, the good one may be the older one.
        let p = base_path(&d);
        let whole = fs::read(&p).unwrap();
        for slot in [0, 1] {
            let mut buf = whole.clone();
            buf[slot * SLOT as usize + 9] ^= 0xff;
            fs::write(&p, &buf).unwrap();
            assert!(load_base(&d).is_err());
            buf[slot * SLOT as usize..][..SLOT as usize].fill(0);
            fs::write(&p, &buf).unwrap();
            assert!(load_base(&d).is_err());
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
        assert_eq!(load_vote(&d).unwrap().map(|v| (v.0, v.2)), Some((3, true)));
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
