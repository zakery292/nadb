//! Backup of nadb itself (doc 11): every key and value of one version, in
//! one file, and back into an empty cluster.
//!
//!   nadb backup --to DIR|FILE [--node N]
//!   nadb backup verify FILE          (needs no cluster)
//!   nadb backup restore FILE
//!
//! Taking one: a data node sends its frozen view as it does to a node that
//! was left behind (snapshot.rs), on the line `BACKUP`; this side writes the
//! file. File: the line `NADB BACKUP 2`, then parts
//! `[kind u8][stored u32][raw u32][sum u64][stored bytes]`, little-endian:
//! - 0 header, as JSON; first
//! - 1 rows, LZ4: `[n u32]` then n times `[klen u32][key][vlen u32][value]`
//! - 2 end: `[parts u64][rows u64][content u64][chain u64]`; last, then nothing
//!
//! `sum` is over the part's place, kind, sizes and bytes; `chain` is over the
//! sums, `content` over the rows however they are cut into parts.
//!
//! Restoring: pieces of it go through the log as writes (nadb-sql load.rs).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nadb_core::NodeKind;
use nadb_sql::canon::{mix, row_hash};
use nadb_sql::catalog::{Catalog, Reader};
use nadb_sql::load::{mark_key, Load, Step};

use crate::cluster::Member;
use crate::codec::{fnv64, read_frame_max, Dec, Enc};
use crate::link::{connect, Role, Stream};
use crate::{die, field};

const MAGIC: &str = "NADB BACKUP ";
const FORMAT: &str = "2";
const PART_HEAD: usize = 17;

fn bad(m: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.into())
}

// ---------- the server's side ----------

/// The frozen view being sent keeps replaced files and memory from being
/// freed, so a reader may not take for ever: after ten minutes spent waiting
/// for it, it must have taken 1 MiB a second.
pub struct Paced<W> {
    to: W,
    waited: Duration,
    bytes: u64,
}

const GRACE: Duration = Duration::from_secs(600);
const LEAST: u64 = 1 << 20;

fn too_slow(waited: Duration, bytes: u64) -> bool {
    waited > GRACE && bytes < waited.as_secs() * LEAST
}

impl<W: Write> Paced<W> {
    pub fn new(to: W) -> Paced<W> {
        Paced { to, waited: Duration::ZERO, bytes: 0 }
    }
}

impl<W: Write> Write for Paced<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let t = Instant::now();
        let n = self.to.write(&b[..b.len().min(64 << 10)])?;
        self.waited += t.elapsed();
        self.bytes += n as u64;
        if too_slow(self.waited, self.bytes) {
            eprintln!("nadb: a backup was cut off: its reader took {} MiB in {} s", self.bytes >> 20, self.waited.as_secs());
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the reader is too slow"));
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// `LOAD <bytes> <backup> begin|rows|end` and its rows, off the wire.
pub fn read_load(rest: &str, r: &mut impl Read) -> io::Result<Load> {
    let w: Vec<&str> = rest.split(' ').collect();
    let [n, id, step] = w[..] else { return Err(bad("LOAD")) };
    let n: usize = n.parse().ok().filter(|n| *n <= crate::codec::MAX_PEER_FRAME).ok_or_else(|| bad("LOAD"))?;
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    let step = match step {
        "begin" => Step::Begin,
        "begin-fulltext" => Step::BeginFulltext(1),
        // (A 0.1.7 that leads does not know this step, and refuses it.)
        "begin-fulltext-2" => Step::BeginFulltext(2),
        "end" => Step::End,
        "rows" => {
            let mut rows = Vec::new();
            each_row(&body, |k, v, _| {
                rows.push((k.to_vec(), v.to_vec()));
                Ok(())
            })?;
            Step::Rows(rows.into())
        }
        _ => return Err(bad("LOAD")),
    };
    Ok(Load { id: id.to_string(), step })
}

// ---------- rows ----------

/// The rows of a page: key, value, and both with their lengths.
fn each_row(page: &[u8], mut f: impl FnMut(&[u8], &[u8], &[u8]) -> io::Result<()>) -> io::Result<()> {
    let n = Dec::new(page).u32()?;
    let mut at = 4;
    let take = |at: usize| -> io::Result<(usize, usize)> {
        let len = page.get(at..at + 4).ok_or_else(|| bad("a page of rows is short"))?;
        let end = at + 4 + u32::from_le_bytes(len.try_into().unwrap()) as usize;
        if end > page.len() {
            return Err(bad("a page of rows is short"));
        }
        Ok((at + 4, end))
    };
    for _ in 0..n {
        let (k, ke) = take(at)?;
        let (v, ve) = take(ke)?;
        f(&page[k..ke], &page[v..ve], &page[at..ve])?;
        at = ve;
    }
    if at != page.len() {
        return Err(bad("a page of rows is too long"));
    }
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Tally {
    rows: u64,
    hash: u64,
}

impl Tally {
    fn add(&mut self, h: u64) {
        self.rows += 1;
        self.hash = mix(self.hash.wrapping_add(h));
    }
}

/// What the rows seen so far come to.
#[derive(Default)]
struct Content {
    all: Tally,
    bytes: u64,
    last: Vec<u8>,
    /// Per table id: its rows, and all its keys (rows and index entries).
    tables: BTreeMap<u32, (u64, Tally)>,
    /// The keys of table 0.
    catalog: BTreeMap<Vec<u8>, Vec<u8>>,
    /// A restore's mark was among them (and is not counted).
    mark: Option<String>,
}

impl Content {
    fn page(&mut self, page: &[u8]) -> io::Result<()> {
        let mark = mark_key();
        each_row(page, |k, v, both| {
            if (self.all.rows > 0 || self.mark.is_some()) && k <= self.last.as_slice() {
                return Err(bad("the keys are not in order"));
            }
            self.last.clear();
            self.last.extend_from_slice(k);
            if k == mark {
                self.mark = Some(String::from_utf8_lossy(v).into_owned());
                return Ok(());
            }
            let h = row_hash(both);
            self.all.add(h);
            self.bytes += both.len() as u64;
            let id = k.get(..4).map_or(u32::MAX, |b| u32::from_be_bytes(b.try_into().unwrap()));
            let t = self.tables.entry(id).or_default();
            t.0 += u64::from(k.get(4..6) == Some(&[0, 0]));
            t.1.add(h);
            if id == 0 {
                self.catalog.insert(k.to_vec(), v.to_vec());
            }
            Ok(())
        })
    }

    /// A line per table. Fails if the catalog cannot be read.
    fn report(&self) -> Result<Vec<String>, String> {
        let cat = Catalog::load(&Keys(&self.catalog))?;
        let names: BTreeMap<u32, &str> = cat.tables.values().map(|t| (t.id, t.name.as_str())).collect();
        let mut out = vec![format!("{:<44} {:>11} {:>11}  content", "table", "rows", "keys")];
        let mut line = |name: &str, rows: String, t: &Tally| out.push(format!("{:<44} {:>11} {:>11}  {:016x}", name, rows, t.rows, t.hash));
        for (id, name) in &names {
            let (rows, t) = self.tables.get(id).copied().unwrap_or_default();
            line(name, rows.to_string(), &t);
        }
        for (id, (_, t)) in self.tables.iter().filter(|(id, _)| !names.contains_key(id)) {
            let dropped = self.catalog.contains_key(&nadb_sql::catalog::catalog_dropped_key(*id));
            let what = match id {
                0 => format!("(catalog: {} tables, {} views, counters)", cat.tables.len(), cat.views.len()),
                _ if dropped => format!("(dropped table {}, not cleared yet)", id),
                _ => format!("(keys of no table, {:08x}...)", id),
            };
            line(&what, "-".into(), t);
        }
        Ok(out)
    }
}

struct Keys<'a>(&'a BTreeMap<Vec<u8>, Vec<u8>>);

impl Reader for Keys<'_> {
    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.0.get(k).cloned()
    }
    fn scan(&self, s: &[u8], e: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.0.range(s.to_vec()..e.to_vec()).take(limit).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

// ---------- the file ----------

fn part_sum(no: u64, kind: u8, raw: u32, stored: &[u8]) -> u64 {
    let mut e = Enc::new();
    e.u64(no).u8(kind).u32(stored.len() as u32).u32(raw).u64(fnv64(stored));
    fnv64(&e.0)
}

struct Out<W> {
    w: W,
    parts: u64,
    chain: u64,
    bytes: u64,
}

impl<W: Write> Out<W> {
    fn new(mut w: W, header: &str) -> io::Result<Out<W>> {
        let first = format!("{}{}\n", MAGIC, FORMAT);
        w.write_all(first.as_bytes())?;
        let mut o = Out { w, parts: 0, chain: 0, bytes: first.len() as u64 };
        o.part(0, header.len() as u32, header.as_bytes())?;
        Ok(o)
    }

    fn part(&mut self, kind: u8, raw: u32, stored: &[u8]) -> io::Result<()> {
        let sum = part_sum(self.parts, kind, raw, stored);
        let mut e = Enc::new();
        e.u8(kind).u32(stored.len() as u32).u32(raw).u64(sum);
        self.w.write_all(&e.0)?;
        self.w.write_all(stored)?;
        self.parts += 1;
        self.chain = mix(self.chain.wrapping_add(sum));
        self.bytes += (e.0.len() + stored.len()) as u64;
        Ok(())
    }

    fn rows(&mut self, page: &[u8]) -> io::Result<()> {
        self.part(1, page.len() as u32, &lz4_flex::block::compress(page))
    }

    fn end(mut self, all: &Tally) -> io::Result<(W, u64)> {
        let mut e = Enc::new();
        e.u64(self.parts).u64(all.rows).u64(all.hash).u64(self.chain);
        self.part(2, e.0.len() as u32, &e.0)?;
        Ok((self.w, self.bytes))
    }
}

struct Info {
    header: String,
    /// Names this backup (the chain of all its parts).
    id: String,
    content: Content,
    size: u64,
}

/// Read a whole backup, checking everything; `f` gets each page of rows.
/// Only when this returns Ok was the file whole.
fn read_file(r: &mut impl BufRead, size: u64, mut f: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<Info> {
    let mut first = Vec::new();
    r.by_ref().take(32).read_until(b'\n', &mut first)?;
    let version = std::str::from_utf8(&first).ok().and_then(|l| l.strip_prefix(MAGIC)).ok_or_else(|| bad("this is not a nadb backup"))?;
    if version == "1\n" {
        // (It holds keys, as they were.)
        return Err(bad(format!("a backup of format 1 has its texts in another order: restore it with the nadb that made it, and {}", crate::order::WAY)));
    }
    if version != format!("{}\n", FORMAT) {
        return Err(bad(format!("backup format {:?} is not known to this version of nadb (it reads format {})", version.trim_end(), FORMAT)));
    }
    let mut at = first.len() as u64;
    let (mut parts, mut chain) = (0u64, 0u64);
    let mut header = None;
    let mut content = Content::default();
    let short = |at: u64| bad(format!("the backup is cut short at byte {}: it has no end", at));
    loop {
        let left = size.saturating_sub(at);
        if left < PART_HEAD as u64 {
            return Err(short(size));
        }
        let mut h = [0u8; PART_HEAD];
        r.read_exact(&mut h)?;
        let mut d = Dec::new(&h);
        let (kind, stored, raw, sum) = (d.u8()?, d.u32()?, d.u32()?, d.u64()?);
        let (no, from) = (parts, at);
        let damaged = || bad(format!("the backup is damaged: part {}, at byte {}, does not match its checksum", no, from));
        if stored as u64 > left - PART_HEAD as u64 {
            // (Also when it is the length that is damaged.)
            return Err(bad(format!("the backup is damaged or cut short: part {}, at byte {}, is longer than the rest of the file", parts, at)));
        }
        let mut body = vec![0u8; stored as usize];
        r.read_exact(&mut body)?;
        if part_sum(parts, kind, raw, &body) != sum {
            return Err(damaged());
        }
        at += PART_HEAD as u64 + stored as u64;
        match (kind, &header) {
            (0, None) => header = Some(String::from_utf8(body).map_err(|_| damaged())?),
            (1, Some(_)) if raw as usize <= crate::snapshot::MAX_FRAME => {
                let page = lz4_flex::block::decompress(&body, raw as usize).map_err(|_| damaged())?;
                drop(body);
                content.page(&page)?;
                f(&page)?;
            }
            (2, Some(h)) => {
                let mut d = Dec::new(&body);
                let said = (d.u64()?, d.u64()?, d.u64()?, d.u64()?);
                if said != (parts, content.all.rows, content.all.hash, chain) {
                    return Err(bad("the backup is damaged: its end does not match its parts"));
                }
                if at != size {
                    return Err(bad(format!("the backup is damaged: {} bytes after its end", size - at)));
                }
                if content.mark.is_some() {
                    return Err(bad("the backup is of a cluster with an unfinished restore"));
                }
                let id = format!("{:016x}", mix(chain.wrapping_add(sum)));
                return Ok(Info { header: h.clone(), id, content, size });
            }
            _ => return Err(damaged()),
        }
        parts += 1;
        chain = mix(chain.wrapping_add(sum));
    }
}

fn open(path: &str) -> io::Result<(BufReader<File>, u64)> {
    let f = File::open(path)?;
    let size = f.metadata()?.len();
    Ok((BufReader::with_capacity(1 << 20, f), size))
}

// ---------- taking one ----------

/// The state of the node at `addr`, page by page, at an index from `want`
/// up. `head` gets the index and term it is of, before any page.
fn stream(addr: &str, want: u64, mut head: impl FnMut(u64, u64) -> io::Result<()>, mut page: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(20);
    let mut pause = Duration::from_millis(50);
    // It may be a little behind, or busy sending to others.
    let mut r = loop {
        let mut s = connect(addr, Role::Client, Duration::from_secs(3))?;
        s.sock().set_read_timeout(Some(Duration::from_secs(60)))?;
        s.write_all(b"BACKUP\n")?;
        let mut r = BufReader::with_capacity(1 << 20, s);
        let h = read_frame_max(&mut r, crate::snapshot::MAX_FRAME)?;
        let mut d = Dec::new(&h);
        let why = match d.u8()? {
            crate::snapshot::HEADER => {
                if d.u32()? != crate::order::OURS {
                    return Err(bad(crate::order::ANOTHER));
                }
                let (at, term) = (d.u64()?, d.u64()?);
                if at >= want {
                    head(at, term)?;
                    break r;
                }
                format!("it is at index {}, behind {}", at, want)
            }
            3 => String::from_utf8_lossy(&h[1..]).into_owned(),
            0 => return Err(bad(crate::order::ANOTHER)),
            _ => return Err(bad("the answer is not a state (another version of nadb?)")),
        };
        if Instant::now() >= until {
            return Err(io::Error::other(why));
        }
        drop(r);
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(2));
    };
    let (mut rows, mut sum) = (0u64, 0u64);
    let mut temporary = HashSet::new();
    loop {
        let f = read_frame_max(&mut r, crate::snapshot::MAX_FRAME)?;
        match f.first() {
            Some(1) => {
                sum = sum.wrapping_add(crate::snapshot::page_sum(&f));
                rows += Dec::new(&f[1..]).u32()? as u64;
                page(&without_temporary(&f[1..], &mut temporary)?)?;
            }
            Some(2) => {
                let mut d = Dec::new(&f[1..]);
                return if (d.u64()?, d.u64()?) == (rows, sum) { Ok(()) } else { Err(bad("what arrived is not what was sent")) };
            }
            Some(3) => return Err(io::Error::other(String::from_utf8_lossy(&f[1..]).into_owned())),
            _ => return Err(bad("unknown frame")),
        }
    }
}

/// A page without the temporary tables of connections, and without the marks
/// of what this cluster's nodes looked through (nadb_sql::rules): `ids` are the tables
/// seen so far (the catalog comes before all rows).
fn without_temporary<'a>(page: &'a [u8], ids: &mut HashSet<[u8; 4]>) -> io::Result<std::borrow::Cow<'a, [u8]>> {
    let start = nadb_sql::temporary::all_prefix();
    let (mut kept, mut n, mut left_out) = (vec![0u8; 4], 0u32, false);
    let first = page.get(8..12);
    if ids.is_empty() && first.is_some_and(|k| k != [0; 4]) {
        return Ok(page.into());
    }
    each_row(page, |k, v, both| {
        let entry = k.starts_with(&start);
        if entry {
            ids.extend(v.first_chunk::<4>());
        }
        if entry || k == crate::web_backup::KEY || k.starts_with(crate::factor::PREFIX) || nadb_sql::rules::is_mark(k) || k.first_chunk::<4>().is_some_and(|id| ids.contains(id)) {
            left_out = true;
        } else {
            n += 1;
            kept.extend_from_slice(both);
        }
        Ok(())
    })?;
    if !left_out {
        return Ok(page.into());
    }
    kept[..4].copy_from_slice(&n.to_le_bytes());
    Ok(kept.into())
}

/// `YYYYMMDD-HHMMSS`, UTC.
fn stamp(secs: u64) -> String {
    let t = nadb_sql::eval::Ctx::new(secs * 1_000_000, 0).now;
    let d: String = t[..19].chars().filter(|c| c.is_ascii_digit()).collect();
    format!("{}-{}", &d[..8], &d[8..])
}

fn folder(to: &Path, is_dir: bool) -> &Path {
    if is_dir { to } else { to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")) }
}

/// Removes the unfinished file, unless it was finished.
struct Unfinished(Option<PathBuf>);
impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

/// The unfinished file. It ends before the disk of a node's data has less
/// than `keep` bytes free: then the cluster would take no more writes.
struct Kept {
    file: File,
    dir: PathBuf,
    keep: u64,
}

impl Kept {
    fn room(&self, more: usize) -> io::Result<()> {
        crate::room::too_full(&self.dir, self.keep, more as u64).map_or(Ok(()), |e| Err(io::Error::new(io::ErrorKind::StorageFull, e)))
    }
}

impl Write for Kept {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let b = &b[..b.len().min(1 << 20)];
        self.room(b.len())?;
        self.file.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// One try, from one node. The file gets its name only when it is whole and
/// on disk.
fn take_from(m: &Member, want: u64, to: &Path, is_dir: bool, part: &str, keep: u64) -> io::Result<PathBuf> {
    let began = Instant::now();
    let taken = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let dir = folder(to, is_dir);
    let part = dir.join(part_name(&if is_dir { "nadb".into() } else { to.file_name().unwrap_or_default().to_string_lossy() }, part));
    // It holds the accounts and their password hashes: for its owner only.
    let mut how = OpenOptions::new();
    how.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    let file = how.open(&part).map_err(|e| io::Error::other(format!("{}: {}", part.display(), e)))?;
    let mut unfinished = Unfinished(Some(part.clone()));

    let mut file = Some(BufWriter::with_capacity(1 << 20, Kept { file, dir: dir.into(), keep }));
    let out: std::cell::RefCell<Option<Out<BufWriter<Kept>>>> = Default::default();
    let mut content = Content::default();
    let mut index = 0;
    stream(
        &m.client_addr(),
        want,
        |at, term| {
            index = at;
            let header = format!("{{\"nadb\":\"{}\",\"index\":{},\"term\":{},\"node\":{},\"taken\":{}}}", env!("CARGO_PKG_VERSION"), at, term, m.id, taken);
            *out.borrow_mut() = Some(Out::new(file.take().unwrap(), &header)?);
            Ok(())
        },
        |page| {
            content.page(page)?;
            match &content.mark {
                Some(id) => Err(bad(nadb_sql::load::unfinished(id))),
                None => out.borrow_mut().as_mut().unwrap().rows(page),
            }
        },
    )?;
    let (w, size) = out.into_inner().unwrap().end(&content.all)?;
    let w = w.into_inner().map_err(|e| e.into_error())?;
    w.file.sync_all()?;
    // (Others write too. To verify it takes no room.)
    w.room(0)?;
    let path = if is_dir { dir.join(format!("nadb-{}-{}.backup", stamp(taken), index)) } else { to.to_path_buf() };
    if path.exists() {
        return Err(io::Error::other(format!("{} exists already", path.display())));
    }
    fs::rename(&part, &path)?;
    unfinished.0 = None;
    File::open(dir)?.sync_all()?;
    let s = began.elapsed().as_secs_f64();
    println!(
        "wrote {}\n  index {} from node {}: {} keys, {:.1} MB, {:.1} MB in the file; {:.1} s, {:.0} keys/s, {:.1} MB/s",
        path.display(), index, m.id, content.all.rows, mb(content.bytes), mb(size), s, content.all.rows as f64 / s, mb(content.bytes) / s
    );
    Ok(path)
}

/// The unfinished file of one job.
pub fn part_name(name: &str, job: &str) -> String {
    format!("{name}.{job}.part")
}

pub fn take(members: &[Member], to: &str, node: Option<&str>) {
    write(members, Path::new(to), node, Path::new(to).is_dir(), &std::process::id().to_string()).unwrap_or_else(|e| die(&e));
}

/// The command and the console share the snapshot selection, writer and
/// retry rules. Return failures to the caller instead of exiting a server.
/// `part` tells its unfinished file from those of other jobs.
pub fn write(members: &[Member], to: &Path, node: Option<&str>, is_dir: bool, part: &str) -> Result<PathBuf, String> {
    if to.exists() && !to.is_dir() {
        return Err(format!("{} exists already: nothing was done", to.display()));
    }
    let data: Vec<&Member> = members.iter().filter(|m| m.kind == NodeKind::Data).collect();
    let keep = crate::room::kept(folder(to, is_dir), members);
    if let Some(e) = crate::room::too_full(folder(to, is_dir), keep, 0) {
        return Err(format!("no backup was started: {e}"));
    }
    let mut last = String::new();
    for round in 0..3 {
        if round > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
        // Everything confirmed before the backup was asked for is in it: the
        // node must hold what the Peacekeeper has committed now.
        let leader = crate::find_leader(members);
        // Only a commit with proof that it is the cluster's now (a lease):
        // a Peacekeeper cut off from the others has an old one, and a backup
        // up to it would leave out what a new one has confirmed since, without
        // a word. (A version without the field: as before.)
        let status = leader.as_ref().and_then(|l| crate::request(&l.client_addr(), "STATUS").ok());
        let proven = status.as_ref().is_some_and(|s| field(s, "proven") != Some("false"));
        let commit = status.as_ref().filter(|_| proven).and_then(|s| field(s, "commit")?.parse().ok());
        if status.is_some() && !proven && node.is_none() {
            last = "the Peacekeeper this machine reaches has no proof that it still leads (cut off from the others?), so what is confirmed now cannot be told".into();
            continue;
        }
        let from: Vec<&&Member> = match node {
            Some(n) => data.iter().filter(|m| m.id.to_string() == n).collect(),
            // A follower first: the Peacekeeper has the writes to do.
            None => {
                let mut l: Vec<_> = data.iter().collect();
                l.sort_by_key(|m| leader.as_ref().is_some_and(|x| x.id == m.id));
                l
            }
        };
        if from.is_empty() {
            return Err("--node must name a data node of the cluster".into());
        }
        let want = match commit {
            Some(c) => c,
            None if node.is_some() => {
                eprintln!("nadb: no Peacekeeper answers: this backup is of what the node has, which may be old");
                0
            }
            None => {
                last = "no Peacekeeper answers, so how old a node's data is cannot be told (--node N takes what node N has)".into();
                continue;
            }
        };
        for m in from {
            match take_from(m, want, to, is_dir, part, keep) {
                Ok(path) => return Ok(path),
                // (From another node it would be as large.)
                Err(e) if e.kind() == io::ErrorKind::StorageFull => return Err(format!("no backup was made, its unfinished file was removed: {e}")),
                Err(e) => {
                    last = format!("node {}: {}", m.id, e);
                    eprintln!("nadb: no backup from {}", last);
                }
            }
        }
    }
    Err(format!("no backup was made ({})", last))
}

// ---------- checking one ----------

fn whole(path: &str) -> Info {
    let read = open(path).and_then(|(mut r, size)| read_file(&mut r, size, |_| Ok(())));
    read.unwrap_or_else(|e| die(&format!("{}: {}", path, e)))
}

fn describe(path: &str, i: &Info) {
    let h = |k| field(&i.header, k).unwrap_or("?");
    println!(
        "{}: whole\n  backup {}, index {}, term {}, from node {} (nadb {}), taken {} UTC\n  {} keys, {:.1} MB, {:.1} MB in the file",
        path, i.id, h("index"), h("term"), h("node"), h("nadb"), stamp(h("taken").parse().unwrap_or(0)), i.content.all.rows, mb(i.content.bytes), mb(i.size)
    );
}

pub fn check_file(file: File) -> io::Result<()> {
    let size = file.metadata()?.len();
    let info = read_file(&mut BufReader::with_capacity(1 << 20, file), size, |_| Ok(()))?;
    info.content.report().map_err(bad)?;
    Ok(())
}

pub fn verify(path: &str) {
    let i = whole(path);
    let lines = i.content.report().unwrap_or_else(|e| die(&format!("{}: the parts are whole, but this version of nadb cannot read the catalog: {}", path, e)));
    describe(path, &i);
    lines.iter().for_each(|l| println!("  {}", l));
}

// ---------- restoring ----------

/// Rows go out in pieces of about this many bytes or this many rows (each is
/// a log entry, and a turn of the event loop); a larger row alone.
const PIECE_BYTES: usize = 1 << 20;
const PIECE_ROWS: u32 = 4_000;
/// Pieces sent and not yet confirmed.
const AHEAD: usize = 8;
/// Without a piece confirmed for this long, it gives up.
const PATIENCE: Duration = Duration::from_secs(120);

/// Sends pieces to the Peacekeeper, whichever node that is. A piece whose
/// answer was lost is sent again: loading it twice changes nothing.
struct Loader<'a> {
    members: &'a [Member],
    id: String,
    conn: Option<(Stream, BufReader<Stream>)>,
    owed: VecDeque<Vec<u8>>,
    /// The last log entry it wrote.
    index: u64,
    progress: Instant,
    again: bool,
}

impl Loader<'_> {
    fn send(&mut self, step: &str, body: &[u8]) -> Result<(), String> {
        let mut f = format!("LOAD {} {} {}\n", body.len(), self.id, step).into_bytes();
        f.extend_from_slice(body);
        if self.owed.is_empty() {
            self.progress = Instant::now();
        }
        if self.conn.as_mut().is_some_and(|c| c.0.write_all(&f).is_err()) {
            self.conn = None;
        }
        self.owed.push_back(f);
        while self.owed.len() >= AHEAD {
            self.confirm()?;
        }
        Ok(())
    }

    fn connect(&mut self) -> Option<()> {
        let l = crate::find_leader(self.members)?;
        let s = connect(&l.client_addr(), Role::Client, Duration::from_secs(3)).ok()?;
        s.sock().set_read_timeout(Some(Duration::from_secs(130))).ok()?;
        let mut w = s.clone();
        for f in &self.owed {
            w.write_all(f).ok()?;
        }
        self.conn = Some((w, BufReader::new(s)));
        Some(())
    }

    /// Waits for the oldest answer owed.
    fn confirm(&mut self) -> Result<(), String> {
        loop {
            if self.conn.is_none() && self.connect().is_none() {
                std::thread::sleep(Duration::from_millis(200));
            }
            let mut line = String::new();
            let got = self.conn.as_mut().is_some_and(|c| c.1.read_line(&mut line).is_ok_and(|n| n > 0));
            if got && field(&line, "ok") == Some("true") {
                self.index = field(&line, "index").and_then(|i| i.parse().ok()).unwrap_or(self.index);
                self.owed.pop_front();
                self.progress = Instant::now();
                return Ok(());
            }
            // (Denied: a disk is nearly full, room.rs.)
            if got && matches!(field(&line, "error"), Some("statement" | "denied")) {
                return Err(nadb_detail(&line));
            }
            // Another Peacekeeper, an election, a lost answer.
            self.conn = None;
            self.again = true;
            if self.progress.elapsed() > PATIENCE {
                return Err(format!("nothing was confirmed for {} s ({})", PATIENCE.as_secs(), if line.is_empty() { "no Peacekeeper answers" } else { line.trim() }));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn finish(&mut self) -> Result<(), String> {
        while !self.owed.is_empty() {
            self.confirm()?;
        }
        Ok(())
    }

    fn page(&mut self, page: &[u8]) -> Result<(), String> {
        let mut piece = vec![0u8; 4];
        let mut n = 0u32;
        let mut failed = None;
        let mut flush = |piece: &mut Vec<u8>, n: &mut u32| {
            piece[..4].copy_from_slice(&n.to_le_bytes());
            let sent = self.send("rows", piece);
            piece.truncate(4);
            *n = 0;
            sent.map_err(|e| {
                failed = Some(e);
                bad("stopped")
            })
        };
        let r = each_row(page, |_, _, both| {
            if n > 0 && (n == PIECE_ROWS || piece.len() + both.len() > PIECE_BYTES) {
                flush(&mut piece, &mut n)?;
            }
            piece.extend_from_slice(both);
            n += 1;
            Ok(())
        });
        let r = if n > 0 { r.and_then(|_| flush(&mut piece, &mut n)) } else { r };
        r.map_err(|e| failed.unwrap_or(e.to_string()))
    }
}

/// The text of an error answer.
fn nadb_detail(line: &str) -> String {
    let d = line.split_once("\"detail\":\"").map_or(line, |x| x.1);
    d.trim_end().trim_end_matches("\"}").replace("\\\"", "\"").to_string()
}

pub fn restore(members: &[Member], path: &str) {
    // Read in full first: nothing of a damaged file is ever written.
    let info = whole(path);
    info.content.report().unwrap_or_else(|e| die(&format!("{}: this version of nadb cannot read its catalog: {}; nothing was written", path, e)));
    describe(path, &info);
    let began = Instant::now();
    let mut l = Loader { members, id: info.id.clone(), conn: None, owed: VecDeque::new(), index: 0, progress: Instant::now(), again: false };
    let begin = match info.content.catalog.iter().map(|(k, v)| nadb_sql::fulltext::needs(k, v)).max() {
        None | Some(0) => "begin",
        Some(1) => "begin-fulltext",
        Some(_) => "begin-fulltext-2",
    };
    l.send(begin, &[]).and_then(|_| l.finish()).unwrap_or_else(|e| {
        // (One of 0.1.7 that leads only closes the connection.)
        let hint = if begin == "begin-fulltext-2" { ". The backup has a FULLTEXT index on several columns, or MATCH in a procedure or trigger: every data node must be up and run 0.1.8 or newer" } else { "" };
        die(&format!("{}{}", e, hint))
    });

    let stopped = |e: String| -> ! {
        if e.contains("no restore of backup") {
            die("another run of this same restore has finished it meanwhile: the cluster answers again, and this run has stopped");
        }
        die(&format!("the restore is NOT finished: {}\n  Until it is, the cluster answers no statement. Run the same command again. The database holds only what has been restored so far. To start over, copy the old directories first if they contain anything else. Then start with empty data directories.", e))
    };
    let mut said = Instant::now();
    let mut done = 0u64;
    let again = open(path).and_then(|(mut r, size)| {
        read_file(&mut r, size, |page| {
            l.page(page).map_err(io::Error::other)?;
            done += page.len() as u64;
            if said.elapsed() >= Duration::from_secs(5) {
                said = Instant::now();
                println!("  {:.0} of {:.0} MB", mb(done), mb(info.content.bytes));
            }
            Ok(())
        })
    });
    match again {
        Ok(a) if a.id == info.id => {}
        Ok(_) => stopped("the file was changed while it was read".into()),
        Err(e) => stopped(e.to_string()),
    }
    l.finish().unwrap_or_else(|e| stopped(e));
    let s = began.elapsed().as_secs_f64();
    println!("  loaded in {:.1} s: {:.0} keys/s, {:.1} MB/s", s, info.content.all.rows as f64 / s, mb(info.content.bytes) / s);

    // Nobody else can write yet: every data node must hold what is in the
    // file, no key more or less.
    let mut sound = 0;
    for m in members.iter().filter(|m| m.kind == NodeKind::Data) {
        let t = Instant::now();
        let mut c = Content::default();
        match stream(&m.client_addr(), l.index, |_, _| Ok(()), |p| c.page(p)) {
            Ok(()) if c.all == info.content.all && c.mark.as_ref() == Some(&info.id) => {
                sound += 1;
                println!("  node {}: the same {} keys, content {:016x} ({:.1} s)", m.id, c.all.rows, c.all.hash, t.elapsed().as_secs_f64());
            }
            Ok(()) => stopped(format!("node {} holds {} keys, content {:016x}; the backup {} keys, content {:016x}", m.id, c.all.rows, c.all.hash, info.content.all.rows, info.content.all.hash)),
            Err(e) => println!("  node {}: NOT compared: {}", m.id, e),
        }
    }
    if sound == 0 {
        stopped("no data node could be compared with the backup".into());
    }
    l.again = false;
    match l.send("end", &[]).and_then(|_| l.finish()) {
        Ok(()) => {}
        // Its answer was lost, not the step: nothing else takes the mark away.
        Err(e) if l.again && e.contains("no restore of backup") => {}
        Err(e) => stopped(e),
    }
    println!("restored: {} keys in {:.1} s, all told", info.content.all.rows, began.elapsed().as_secs_f64());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node that does not know a step takes no part of the backup.
    #[test]
    fn what_a_restore_begins_with() {
        for (w, step) in [("begin", Some(Step::Begin)), ("begin-fulltext", Some(Step::BeginFulltext(1))), ("begin-fulltext-2", Some(Step::BeginFulltext(2))), ("begin-fulltext-3", None)] {
            assert_eq!(read_load(&format!("0 x {}", w), &mut &b""[..]).ok().map(|l| l.step), step, "{}", w);
        }
    }

    fn page(rows: &[(&[u8], &[u8])]) -> Vec<u8> {
        crate::snapshot::page(&rows.iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect::<Vec<_>>())[1..].to_vec()
    }

    #[test]
    fn the_backup_job_does_not_survive_restoring_a_backup() {
        let p = page(&[(b"\0\0\0\0\xffconsole-backup", b"running"), (b"public", b"kept")]);
        assert_eq!(&*without_temporary(&p, &mut HashSet::new()).unwrap(), page(&[(b"public", b"kept")]));
    }

    #[test]
    fn backup_leaves_out_console_factors() {
        let private = b"\0\0\0\0\xfftotp0123456789abcdef";
        let p = page(&[(private, b"sealed"), (crate::web_backup::KEY, b"1-2-3"), (b"public", b"kept")]);
        assert_eq!(&*without_temporary(&p, &mut HashSet::new()).unwrap(), page(&[(b"public", b"kept")]));
    }

    fn file(pages: &[Vec<u8>]) -> Vec<u8> {
        let mut o = Out::new(Vec::new(), "{\"index\":7}").unwrap();
        let mut c = Content::default();
        for p in pages {
            c.page(p).unwrap();
            o.rows(p).unwrap();
        }
        let (b, n) = o.end(&c.all).unwrap();
        assert_eq!(b.len() as u64, n);
        b
    }

    fn read(b: &[u8]) -> io::Result<Info> {
        read_file(&mut &b[..], b.len() as u64, |_| Ok(()))
    }

    #[test]
    fn any_byte_changed_or_cut_is_refused() {
        let big = vec![7u8; 5000];
        let pages = [page(&[(b"a", b"1"), (b"b", b"")]), page(&[(b"c", &big), (b"d", b"4")])];
        let good = file(&pages);
        let i = read(&good).unwrap();
        assert_eq!((i.content.all.rows, field(&i.header, "index")), (4, Some("7")));
        for at in 0..good.len() {
            for flip in [1u8, 0x80, 0xff] {
                let mut b = good.clone();
                b[at] ^= flip;
                assert!(read(&b).is_err(), "byte {} ^ {}", at, flip);
            }
            assert!(read(&good[..at]).is_err(), "cut at {}", at);
        }
        assert!(read(&[good.clone(), vec![0]].concat()).is_err());
        assert!(read(&[good.clone(), good].concat()).is_err());
    }

    /// Whole parts, each with its right checksum, but lost, twice or in
    /// another order.
    #[test]
    fn parts_lost_or_moved_are_refused() {
        let p = [page(&[(b"a", b"1")]), page(&[(b"b", b"2")]), page(&[(b"c", b"3")])];
        let good = file(&p);
        let mut edges = vec![MAGIC.len() + FORMAT.len() + 1];
        while *edges.last().unwrap() < good.len() {
            let at = *edges.last().unwrap();
            edges.push(at + PART_HEAD + u32::from_le_bytes(good[at + 1..at + 5].try_into().unwrap()) as usize);
        }
        let parts: Vec<&[u8]> = edges.windows(2).map(|w| &good[w[0]..w[1]]).collect();
        assert_eq!(parts.len(), 5);
        let make = |order: &[usize]| [&good[..edges[0]], &order.iter().map(|i| parts[*i]).collect::<Vec<_>>().concat()].concat();
        assert!(read(&make(&[0, 1, 2, 3, 4])).is_ok());
        for order in [&[0, 2, 1, 3, 4][..], &[0, 1, 3, 4], &[0, 1, 1, 2, 3, 4], &[1, 2, 3, 4], &[0, 1, 2, 3], &[0, 4], &[0, 1, 2, 3, 4, 4]] {
            assert!(read(&make(order)).is_err(), "{:?}", order);
        }
    }

    #[test]
    fn content_does_not_depend_on_the_paging() {
        let rows: Vec<(Vec<u8>, Vec<u8>)> = (0..500u32).map(|i| (i.to_be_bytes().to_vec(), vec![i as u8; i as usize])).collect();
        let sum = |n: usize| {
            let mut c = Content::default();
            rows.chunks(n).for_each(|r| c.page(&crate::snapshot::page(r)[1..]).unwrap());
            c.all
        };
        assert_eq!(sum(1), sum(500));
        assert_eq!(sum(7), sum(130));
        let mut c = Content::default();
        assert!(c.page(&page(&[(b"b", b""), (b"a", b"")])).is_err());
        assert!(Content::default().page(&[1, 0, 0, 0, 9, 0, 0, 0]).is_err());
        assert!(Content::default().page(&[0, 0, 0, 0, 9]).is_err());
    }

    #[test]
    fn a_slow_reader_is_cut_off_in_the_end() {
        assert!(!too_slow(Duration::from_secs(599), 0));
        assert!(!too_slow(Duration::from_secs(3600), 3600 << 20));
        assert!(too_slow(Duration::from_secs(3600), 3599 << 20));
    }

    #[test]
    fn names_carry_the_time() {
        assert_eq!(stamp(1_798_329_600), "20261227-000000");
    }
}
