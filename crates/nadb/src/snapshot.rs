//! Snapshot transfer: a node whose log is behind a Peacekeeper's log base
//! copies the Peacekeeper's state instead of its log.
//!
//! On the client port, the line `SNAPSHOT` answers with a stream of frames
//! (`codec::write_frame`), all at one durably committed version `at`:
//! - header `[0][at u64][term u64]` (term of the entry at `at`)
//! - pages `[1][n u32]` then n times `[klen u32][key][vlen u32][value]`
//! - end `[2][rows u64][sum u64]`, sum = wrapping sum of fnv64 over each page body
//! - or `[3][message]` if the sender cannot go on.
//!
//! The receiver loads it into `store.incoming` beside the live store, makes it
//! durable, then writes a marker `SNAPSHOT` (at, term). Installing is then: log
//! base := (at, term) durably (the commit point), swap the directories, open
//! the new store, and only then remove the one before (`settled`). The copy is
//! read back in full before its marker is written. What a start does with an
//! install that was cut off: start.rs.

use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use nadb_core::{Index, Term};
use nadb_store::disk::{self, File};
use nadb_store::still::Still;
use nadb_store::Store;

use crate::codec::{fnv64, read_frame_max};

/// The file in a copy that says it is whole, and of which entry. It stays
/// until the copy was opened as the store.
pub const MARK: &str = "SNAPSHOT";

pub const PAGE_ROWS: usize = 4_096;
/// A page closes once it holds this many bytes; a single bigger row gets a
/// page of its own. Frames up to `MAX_FRAME` are accepted, far above any row
/// (statements are capped at 64 MiB).
pub const PAGE_BYTES: usize = 8 << 20;
pub const MAX_FRAME: usize = 512 << 20;

/// A state's first frame: this, the order of its keys, its index and term.
/// (0 from a node whose keys had no number.)
pub const HEADER: u8 = 4;

pub fn header(at: Index, term: Term) -> Vec<u8> {
    let mut b = vec![HEADER];
    b.extend_from_slice(&crate::order::OURS.to_le_bytes());
    b.extend_from_slice(&at.to_le_bytes());
    b.extend_from_slice(&term.to_le_bytes());
    b
}

pub fn page(rows: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut b = vec![1u8];
    b.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (k, v) in rows {
        b.extend_from_slice(&(k.len() as u32).to_le_bytes());
        b.extend_from_slice(k);
        b.extend_from_slice(&(v.len() as u32).to_le_bytes());
        b.extend_from_slice(v);
    }
    b
}

pub fn end(rows: u64, sum: u64) -> Vec<u8> {
    let mut b = vec![2u8];
    b.extend_from_slice(&rows.to_le_bytes());
    b.extend_from_slice(&sum.to_le_bytes());
    b
}

pub fn error(msg: &str) -> Vec<u8> {
    let mut b = vec![3u8];
    b.extend_from_slice(msg.as_bytes());
    b
}

/// Send a whole snapshot from `view` (on its own thread; blocks on the
/// connection). Returns the rows sent, or Err if the receiver went away.
pub fn send(view: nadb_store::View, term: Term, tx: &std::sync::mpsc::SyncSender<Vec<u8>>) -> Result<u64, ()> {
    tx.send(header(view.at, term)).map_err(|_| ())?;
    let (mut rows, mut sum) = (0u64, 0u64);
    let mut buf: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(PAGE_ROWS);
    let flush = |buf: &mut Vec<(Vec<u8>, Vec<u8>)>, rows: &mut u64, sum: &mut u64| -> Result<(), ()> {
        let p = page(buf);
        *sum = sum.wrapping_add(page_sum(&p));
        *rows += buf.len() as u64;
        buf.clear();
        tx.send(p).map_err(|_| ())
    };
    let mut bytes = 0usize;
    for row in view.rows() {
        bytes += row.0.len() + row.1.len() + 8;
        buf.push(row);
        if buf.len() == PAGE_ROWS || bytes >= PAGE_BYTES {
            bytes = 0;
            flush(&mut buf, &mut rows, &mut sum)?;
        }
    }
    if !buf.is_empty() {
        flush(&mut buf, &mut rows, &mut sum)?;
    }
    tx.send(end(rows, sum)).map_err(|_| ())?;
    Ok(rows)
}

pub fn page_sum(page: &[u8]) -> u64 {
    fnv64(&page[1..])
}

fn bad(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

fn take<'a>(b: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    if b.len() < n {
        return Err(bad("snapshot page is short"));
    }
    let (h, t) = b.split_at(n);
    *b = t;
    Ok(h)
}

fn u32_of(b: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(take(b, 4)?.try_into().unwrap()))
}

fn u64_of(b: &mut &[u8]) -> io::Result<u64> {
    Ok(u64::from_le_bytes(take(b, 8)?.try_into().unwrap()))
}

pub fn incoming_dir(dir: &Path) -> PathBuf {
    dir.join("store.incoming")
}

fn marker_path(dir: &Path) -> PathBuf {
    incoming_dir(dir).join(MARK)
}

pub(crate) fn write_marker(dir: &Path, at: Index, term: Term) -> io::Result<()> {
    let mut b = Vec::new();
    b.extend_from_slice(&at.to_le_bytes());
    b.extend_from_slice(&term.to_le_bytes());
    let sum = fnv64(&b);
    b.extend_from_slice(&sum.to_le_bytes());
    let mut f = File::create(&marker_path(dir))?;
    f.write_all(&b)?;
    f.sync_all()?;
    // (`Store::open` made the name of the copy itself durable.)
    disk::sync_dir(&incoming_dir(dir))
}

pub(crate) fn read_marker(dir: &Still) -> Option<(Index, Term)> {
    let b = dir.sub("store.incoming").read(MARK).ok()??;
    if b.len() != 24 || fnv64(&b[..16]) != u64::from_le_bytes(b[16..24].try_into().unwrap()) {
        return None;
    }
    Some((u64::from_le_bytes(b[0..8].try_into().unwrap()), u64::from_le_bytes(b[8..16].try_into().unwrap())))
}

/// Put `store.incoming` in the place of `store`, which stays as `store.old`
/// until `settled`. The copy has been read in full (`fetch`, or start.rs);
/// that it is all there is looked at here again, before anything moves.
pub fn swap(dir: &Path) -> io::Result<()> {
    let (live, old, copy) = (dir.join("store"), dir.join("store.old"), incoming_dir(dir));
    let marked = read_marker(&dir.into()).ok_or_else(|| io::Error::other("store.incoming has no mark"))?.0;
    let has = nadb_store::check(&copy.as_path().into(), crate::order::OURS, false).map_err(|e| io::Error::new(e.kind(), format!("store.incoming: {e}")))?.checkpoint;
    if has != marked {
        return Err(io::Error::other(format!("store.incoming is marked as a copy at index {marked}, and has the rows up to {has}")));
    }
    // (One that still goes has the name that is needed.)
    for h in LEAVING.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let _ = h.join();
    }
    if live.exists() {
        // (With a store in place and a copy to follow it, nobody goes back to it.)
        if old.exists() {
            disk::remove_dir_all(&old)?;
        }
        disk::rename(&live, &old)?;
    }
    disk::rename(&copy, &live)?;
    disk::sync_dir(dir)
}

/// The threads that remove a store.old. The next swap waits for them: with two at
/// it one finds it gone, and a late one would take the next store.old.
static LEAVING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// The store in place was opened: the one before may go. `wait`: at a start.
/// Else not on the caller's thread, a big one takes a while.
pub fn settled(dir: &Path, wait: bool) -> io::Result<()> {
    let (mark, old) = (dir.join("store").join(MARK), dir.join("store.old"));
    if mark.exists() {
        disk::remove_file(&mark)?;
        disk::sync_dir(&dir.join("store"))?;
    }
    if !old.exists() {
        return Ok(());
    }
    if wait {
        return disk::remove_dir_all(&old);
    }
    let gone = std::thread::Builder::new().name("remove-old".into()).spawn(move || {
        let _ = disk::remove_dir_all(&old);
    });
    LEAVING.lock().unwrap_or_else(|e| e.into_inner()).extend(gone);
    Ok(())
}

/// Throw a copy away. The marker first: a power cut may leave any part of
/// it, and with the marker, once the log base reaches its index, a start
/// would put what is left in the store's place.
pub fn drop_copy(dir: &Path) -> io::Result<()> {
    let inc = incoming_dir(dir);
    if !inc.exists() {
        return Ok(());
    }
    if marker_path(dir).exists() {
        disk::remove_file(&marker_path(dir))?;
        disk::sync_dir(&inc)?;
    }
    disk::remove_dir_all(&inc)
}

/// Copy the state of the node at `addr` (its client port) into
/// `store.incoming`, durably, and mark it. Runs on its own thread.
pub fn fetch(addr: &str, dir: &Path) -> io::Result<(Index, Term)> {
    let inc = incoming_dir(dir);
    drop_copy(dir)?;
    let stream = crate::link::connect(addr, crate::link::Role::Client, Duration::from_secs(3))?;
    stream.sock().set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut w = BufWriter::new(stream.clone());
    w.write_all(b"SNAPSHOT\n")?;
    w.flush()?;
    let mut r = BufReader::with_capacity(1 << 20, stream);
    let h = read_frame_max(&mut r, MAX_FRAME)?;
    let mut hb: &[u8] = &h;
    match take(&mut hb, 1)?[0] {
        HEADER => {}
        0 => return Err(bad(crate::order::ANOTHER)),
        3 => return Err(bad(&format!("sender refused: {}", String::from_utf8_lossy(&h[1..])))),
        _ => return Err(bad("snapshot stream has no header")),
    }
    if u32_of(&mut hb)? != crate::order::OURS {
        return Err(bad(crate::order::ANOTHER));
    }
    let at = u64_of(&mut hb)?;
    let term = u64_of(&mut hb)?;
    let mut store = Store::open(&inc, crate::order::options())?;
    let (mut rows, mut sum) = (0u64, 0u64);
    loop {
        let f = read_frame_max(&mut r, MAX_FRAME)?;
        crate::copyroom::look(dir)?;
        let mut b: &[u8] = &f;
        match take(&mut b, 1)?[0] {
            1 => {
                sum = sum.wrapping_add(page_sum(&f));
                let n = u32_of(&mut b)?;
                for _ in 0..n {
                    let kl = u32_of(&mut b)? as usize;
                    let k = take(&mut b, kl)?.to_vec();
                    let vl = u32_of(&mut b)? as usize;
                    let v = take(&mut b, vl)?.to_vec();
                    store.load(k, at, v);
                }
                rows += n as u64;
                store.run_jobs_now()?;
            }
            2 => {
                let (n, s) = (u64_of(&mut b)?, u64_of(&mut b)?);
                if n != rows || s != sum {
                    return Err(bad(&format!("snapshot check failed: {} rows (sender {}), sum {:x} (sender {:x})", rows, n, sum, s)));
                }
                break;
            }
            3 => return Err(bad(&format!("sender stopped: {}", String::from_utf8_lossy(&f[1..])))),
            _ => return Err(bad("unknown snapshot frame")),
        }
    }
    store.finish_load(at)?;
    drop(store);
    // The log goes and then the store, for this one: read it as it is there.
    let has = nadb_store::check(&inc.as_path().into(), crate::order::OURS, true)?.checkpoint;
    if has != at {
        return Err(bad(&format!("the copy has the rows up to {has}, and not to {at}")));
    }
    write_marker(dir, at, term)?;
    eprintln!("nadb: copied a snapshot at index {} ({} rows) from {}", at, rows, addr);
    Ok((at, term))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_round_trip() {
        let rows = vec![(b"a".to_vec(), b"one".to_vec()), (vec![0, 255], vec![])];
        let p = page(&rows);
        let mut b: &[u8] = &p[1..];
        assert_eq!(u32_of(&mut b).unwrap(), 2);
        let kl = u32_of(&mut b).unwrap() as usize;
        assert_eq!(take(&mut b, kl).unwrap(), b"a");
        let vl = u32_of(&mut b).unwrap() as usize;
        assert_eq!(take(&mut b, vl).unwrap(), b"one");
        let kl = u32_of(&mut b).unwrap() as usize;
        assert_eq!(take(&mut b, kl).unwrap(), &[0, 255]);
        assert_eq!(u32_of(&mut b).unwrap(), 0);
        assert!(b.is_empty());
    }
}
