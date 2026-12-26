//! Write-ahead log on a real disk, plus the hard state file.
//!
//! Log file: a sequence of records `[u32 len][entry bytes][u64 fnv64(entry bytes)]`.
//! On open, records are read until the first short or bad one (a torn write
//! from a crash); the file is cut back to that point. Truncating a conflicting
//! tail cuts the file at that entry's offset.
//!
//! Hard state (term, vote) is small and written synchronously: temp file,
//! fsync, rename, fsync the directory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use nadb_core::{Entry, HardState, Index};

use crate::codec::{fnv64, Dec, Enc};

pub struct Wal {
    file: BufWriter<File>,
    /// Byte offset where each entry's record starts (offsets[i] is index i+1).
    offsets: Vec<u64>,
    end: u64,
}

impl Wal {
    /// Open or create the log in `dir`; returns the log and the entries that survived.
    pub fn open(dir: &Path) -> io::Result<(Wal, Vec<Entry>)> {
        fs::create_dir_all(dir)?;
        let path = dir.join("log");
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let mut entries = Vec::new();
        let mut offsets = Vec::new();
        let mut pos = 0usize;
        while pos + 4 <= buf.len() {
            let n = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
            let start = pos + 4;
            if start + n + 8 > buf.len() {
                break; // torn at the end
            }
            let body = &buf[start..start + n];
            let sum = u64::from_le_bytes(buf[start + n..start + n + 8].try_into().unwrap());
            if fnv64(body) != sum {
                break;
            }
            let e = match Dec::new(body).entry() {
                Ok(e) => e,
                Err(_) => break,
            };
            if e.index != entries.len() as Index + 1 {
                break;
            }
            offsets.push(pos as u64);
            entries.push(e);
            pos = start + n + 8;
        }
        if pos < buf.len() {
            eprintln!("nadb: log had {} bytes of torn or corrupt tail; cut back to {} entries", buf.len() - pos, entries.len());
            f.set_len(pos as u64)?;
            f.sync_data()?;
        }
        f.seek(SeekFrom::Start(pos as u64))?;
        Ok((Wal { file: BufWriter::with_capacity(1 << 20, f), offsets, end: pos as u64 }, entries))
    }

    pub fn append(&mut self, entries: &[Entry]) -> io::Result<()> {
        for e in entries {
            let expected = self.offsets.len() as Index + 1;
            if e.index < expected {
                self.truncate(e.index)?;
            }
            assert_eq!(e.index, self.offsets.len() as Index + 1, "log append with a gap");
            let mut enc = Enc::new();
            enc.entry(e);
            let body = enc.0;
            self.offsets.push(self.end);
            self.file.write_all(&(body.len() as u32).to_le_bytes())?;
            self.file.write_all(&body)?;
            self.file.write_all(&fnv64(&body).to_le_bytes())?;
            self.end += 4 + body.len() as u64 + 8;
        }
        Ok(())
    }

    pub fn truncate(&mut self, from: Index) -> io::Result<()> {
        if from == 0 || from as usize > self.offsets.len() {
            return Ok(());
        }
        self.file.flush()?;
        let cut = self.offsets[from as usize - 1];
        self.offsets.truncate(from as usize - 1);
        let f = self.file.get_mut();
        f.set_len(cut)?;
        f.seek(SeekFrom::Start(cut))?;
        self.end = cut;
        Ok(())
    }

    /// Make everything written so far durable.
    pub fn sync(&mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.get_ref().sync_data()
    }
}

fn hard_state_path(dir: &Path) -> PathBuf {
    dir.join("hardstate")
}

// Two 512-byte slots, written alternately and overwritten in place with one
// fdatasync (it is on the event loop, and a rename plus two fsyncs took
// seconds on a busy disk). Each slot: counter u64, term u64, voted flag u8,
// voted id u32, fnv64 of the 21 bytes before it. The valid slot with the
// higher counter wins, so a torn write of one slot loses nothing.
const SLOT: u64 = 512;
const SLOT_LEN: usize = 8 + 8 + 1 + 4 + 8;

fn decode_slot(b: &[u8]) -> Option<(u64, HardState)> {
    if b.len() < SLOT_LEN || fnv64(&b[..21]) != u64::from_le_bytes(b[21..29].try_into().unwrap()) {
        return None;
    }
    let counter = u64::from_le_bytes(b[0..8].try_into().unwrap());
    let term = u64::from_le_bytes(b[8..16].try_into().unwrap());
    let voted_for = (b[16] == 1).then(|| u32::from_le_bytes(b[17..21].try_into().unwrap()));
    Some((counter, HardState { term, voted_for }))
}

fn load_slots(dir: &Path) -> io::Result<Option<(u64, HardState)>> {
    let buf = match fs::read(hard_state_path(dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if buf.len() == 21 {
        // Format before the two slots.
        if fnv64(&buf[..13]) != u64::from_le_bytes(buf[13..21].try_into().unwrap()) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "hard state file is corrupt"));
        }
        let term = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        let voted_for = (buf[8] == 1).then(|| u32::from_le_bytes(buf[9..13].try_into().unwrap()));
        return Ok(Some((0, HardState { term, voted_for })));
    }
    let a = decode_slot(&buf[..buf.len().min(SLOT as usize)]);
    let b = buf.get(SLOT as usize..).and_then(decode_slot);
    match (a, b) {
        (None, None) => Err(io::Error::new(io::ErrorKind::InvalidData, "hard state file is corrupt (both slots)")),
        (Some(x), None) | (None, Some(x)) => Ok(Some(x)),
        (Some(x), Some(y)) => Ok(Some(if x.0 >= y.0 { x } else { y })),
    }
}

pub fn load_hard_state(dir: &Path) -> io::Result<Option<HardState>> {
    Ok(load_slots(dir)?.map(|(_, h)| h))
}

pub fn save_hard_state(dir: &Path, h: &HardState) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let prev = load_slots(dir)?;
    let counter = prev.as_ref().map_or(1, |(c, _)| c + 1);
    let mut b = Vec::with_capacity(SLOT_LEN);
    b.extend_from_slice(&counter.to_le_bytes());
    b.extend_from_slice(&h.term.to_le_bytes());
    b.push(h.voted_for.is_some() as u8);
    b.extend_from_slice(&h.voted_for.unwrap_or(0).to_le_bytes());
    let sum = fnv64(&b);
    b.extend_from_slice(&sum.to_le_bytes());
    let p = hard_state_path(dir);
    let fresh = prev.is_none() || fs::metadata(&p).map(|m| m.len() != 2 * SLOT).unwrap_or(true);
    if fresh {
        // First write (or old format): build both slots and install with a
        // rename, so the file is never half-made.
        let mut whole = vec![0u8; 2 * SLOT as usize];
        let at = ((counter % 2) * SLOT) as usize;
        whole[at..at + SLOT_LEN].copy_from_slice(&b);
        let tmp = dir.join("hardstate.tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&whole)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &p)?;
        return File::open(dir)?.sync_all();
    }
    let f = fs::OpenOptions::new().write(true).open(&p)?;
    f.write_all_at(&b, (counter % 2) * SLOT)?;
    f.sync_data()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nadb-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn append_reopen_truncate() {
        let d = tmpdir("wal");
        {
            let (mut w, es) = Wal::open(&d).unwrap();
            assert!(es.is_empty());
            let es: Vec<Entry> = (1..=5).map(|i| Entry::new(1, i, format!("v{}", i).into_bytes())).collect();
            w.append(&es).unwrap();
            w.truncate(4).unwrap();
            w.append(&[Entry::new(2, 4, b"new".to_vec())]).unwrap();
            w.sync().unwrap();
        }
        let (_, es) = Wal::open(&d).unwrap();
        assert_eq!(es.len(), 4);
        assert_eq!(es[3].term, 2);
        assert_eq!(es[3].payload.as_deref(), Some(&b"new"[..]));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn torn_tail_is_cut() {
        let d = tmpdir("torn");
        {
            let (mut w, _) = Wal::open(&d).unwrap();
            let es: Vec<Entry> = (1..=3).map(|i| Entry::new(1, i, vec![i as u8; 100])).collect();
            w.append(&es).unwrap();
            w.sync().unwrap();
        }
        // Chop the last record in half, as a crash mid-write would.
        let p = d.join("log");
        let len = fs::metadata(&p).unwrap().len();
        OpenOptions::new().write(true).open(&p).unwrap().set_len(len - 50).unwrap();
        let (mut w, es) = Wal::open(&d).unwrap();
        assert_eq!(es.len(), 2);
        w.append(&[Entry::new(1, 3, b"again".to_vec())]).unwrap();
        w.sync().unwrap();
        drop(w);
        let (_, es) = Wal::open(&d).unwrap();
        assert_eq!(es.len(), 3);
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
        // Tear the newest slot: the previous state is still there.
        let p = hard_state_path(&d);
        let mut buf = fs::read(&p).unwrap();
        let (newest, _) = load_slots(&d).unwrap().unwrap();
        buf[((newest % 2) * SLOT) as usize + 9] ^= 0xff;
        fs::write(&p, &buf).unwrap();
        assert_eq!(load_hard_state(&d).unwrap(), Some(HardState { term: 12, voted_for: None }));
        // Both slots torn: refused, never guessed.
        buf[(((newest + 1) % 2) * SLOT) as usize + 9] ^= 0xff;
        fs::write(&p, &buf).unwrap();
        assert!(load_hard_state(&d).is_err());
        let _ = fs::remove_dir_all(&d);
    }
}
