//! Cursors: an execute that asks for one (CURSOR_TYPE_READ_ONLY) gets the
//! columns, and its rows by COM_STMT_FETCH, as many as it asks for. As in MySQL
//! the query runs to its end at the execute; its rows wait here, a few in
//! memory, more in a file without a name in the node's directory.
//!
//! Connector/J with `useCursorFetch` reads one packet more after the columns than a
//! plain answer has: without a cursor it would take the first row for it.
use super::*;
use std::fs::File;
use std::io::{Seek, SeekFrom};

/// Kept in memory for one cursor; a connection has at most MAX_STMTS of them.
const IN_MEMORY: usize = 64 << 10;
/// Cursors of one connection whose rows are in a file.
const FILES: usize = 64;
const READ_ONLY: u8 = 1;
const ST_CURSOR_EXISTS: u16 = 0x0040;
const ST_LAST_ROW_SENT: u16 = 0x0080;

/// The packets of an answer that do not go to the client yet.
#[derive(Default)]
pub(super) struct Held {
    bytes: Vec<u8>,
    file: Option<File>,
    /// Why some are missing: nothing of them may be used then.
    failed: Option<&'static str>,
}

impl Held {
    pub(super) fn add(&mut self, b: &[u8]) -> Result<(), &'static str> {
        if self.failed.is_none() {
            self.failed = self.write(b).err();
        }
        self.failed.map_or(Ok(()), Err)
    }

    fn write(&mut self, b: &[u8]) -> Result<(), &'static str> {
        const DISK: &str = crate::stream::DISK;
        if self.file.is_none() && self.bytes.len() + b.len() <= IN_MEMORY {
            self.bytes.extend_from_slice(b);
            return Ok(());
        }
        if crate::room::here().is_some_and(|h| h.2) {
            return Err(DISK);
        }
        if self.file.is_none() {
            let mut f = nameless().map_err(|_| DISK)?;
            f.write_all(&std::mem::take(&mut self.bytes)).map_err(|_| DISK)?;
            self.file = Some(f);
        }
        self.file.as_mut().unwrap().write_all(b).map_err(|_| DISK)
    }

    fn read(self) -> std::io::Result<Cursor> {
        Ok(match self.file {
            Some(mut f) => {
                f.seek(SeekFrom::Start(0))?;
                Cursor::File(BufReader::with_capacity(16 << 10, f))
            }
            None => Cursor::Memory(std::io::Cursor::new(self.bytes)),
        })
    }
}

/// A file that is gone once it is closed, also if the node is killed.
fn nameless() -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = crate::waiting::DIR.get().cloned().unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("cursor-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(f)
}

/// Packets as they were queued, up to and with the end of the rows.
pub(super) enum Cursor {
    Memory(std::io::Cursor<Vec<u8>>),
    File(BufReader<File>),
}

impl Cursor {
    fn packet(&mut self) -> std::io::Result<Vec<u8>> {
        let mut seq = 0;
        match self {
            Cursor::Memory(m) => read_packet(m, &mut seq, usize::MAX),
            Cursor::File(f) => read_packet(f, &mut seq, usize::MAX),
        }
    }

    fn at(&mut self) -> std::io::Result<u64> {
        match self {
            Cursor::Memory(m) => Ok(m.position()),
            Cursor::File(f) => f.stream_position(),
        }
    }

    fn go(&mut self, to: u64) -> std::io::Result<()> {
        match self {
            Cursor::Memory(m) => m.set_position(to),
            Cursor::File(f) => drop(f.seek(SeekFrom::Start(to))?),
        }
        Ok(())
    }
}

/// What an execute answered.
enum Answer {
    /// One result set: how its columns are described; the cursor is at its first row.
    Rows(Vec<Vec<u8>>),
    /// It broke off after its columns.
    Error(Vec<u8>),
    /// No rows, or several answers (CALL): it is sent as it is.
    Other,
}

fn look(c: &mut Cursor, no_eof: bool) -> std::io::Result<Answer> {
    let first = c.packet()?;
    if matches!(first.first(), None | Some(0 | 0xff)) {
        return Ok(Answer::Other);
    }
    let n = read_lenenc(&first, &mut 0).ok_or_else(|| std::io::Error::other("no number of columns"))?;
    let columns = (0..n).map(|_| c.packet()).collect::<Result<Vec<_>, _>>()?;
    if !no_eof {
        c.packet()?;
    }
    let rows = c.at()?;
    loop {
        // (A binary row begins with 0.)
        let p = c.packet()?;
        match p.first() {
            Some(0) => {}
            Some(0xff) => return Ok(Answer::Error(p)),
            _ => {
                let status = p.get(3).copied().unwrap_or(0) as u16;
                if status & ST_MORE_RESULTS != 0 {
                    return Ok(Answer::Other);
                }
                c.go(rows)?;
                return Ok(Answer::Rows(columns));
            }
        }
    }
}

impl Conn {
    /// Before a statement runs with these flags of its execute.
    pub(super) fn hold_answer(&mut self, flags: u8) {
        self.io.held = (flags & READ_ONLY != 0).then(Held::default);
    }

    /// After it ran: its cursor is open, or its answer is queued after all.
    pub(super) fn open_cursor(&mut self, id: u32, seq: u8) {
        if self.io.held.is_none() {
            return;
        }
        let _ = self.io.flush();
        let held = self.io.held.take().unwrap_or_default();
        self.io.seq = seq;
        if self.closing {
            return;
        }
        if let Some(e) = held.failed {
            return self.err(1021, "HY000", e);
        }
        let in_file = held.file.is_some();
        let found = held.read().and_then(|mut c| look(&mut c, self.no_eof).map(|a| (c, a)));
        match found {
            Ok((c, Answer::Rows(columns))) => {
                if in_file && self.stmts.values().filter(|s| matches!(s.cursor, Some(Cursor::File(_)))).count() >= FILES {
                    return self.err(1041, "HY000", "Too many open cursors with large results on this connection: read them to their end or close them");
                }
                let mut p = Vec::new();
                lenenc(&mut p, columns.len() as u64);
                self.io.put(&p);
                columns.iter().for_each(|c| self.io.put(c));
                let end = self.end_with(ST_CURSOR_EXISTS);
                self.io.put(&end);
                if let Some(st) = self.stmts.get_mut(&id) {
                    st.cursor = Some(c);
                }
            }
            Ok((_, Answer::Error(p))) => self.io.put(&p),
            Ok((mut c, Answer::Other)) => {
                let _ = c.go(0);
                while let Ok(p) = c.packet() {
                    self.io.put(&p);
                }
            }
            Err(e) => self.err(1105, "HY000", &format!("the rows of the cursor cannot be read: {e}")),
        }
    }

    /// COM_STMT_FETCH.
    pub(super) fn fetch(&mut self, body: &[u8]) {
        let (Some(id), Some(n)) = (body.get(..4), body.get(4..8)) else {
            return self.err(1210, "HY000", "malformed COM_STMT_FETCH");
        };
        let [id, n] = [id, n].map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        let Some(st) = self.stmts.get_mut(&id) else {
            return self.err(1243, "HY000", "unknown prepared statement");
        };
        let Some(mut c) = st.cursor.take() else {
            return self.err(1421, "HY000", &format!("The statement ({id}) has no open cursor."));
        };
        for _ in 0..n {
            match c.packet() {
                Ok(p) if p.first() == Some(&0) => self.io.put(&p),
                // (Closed with its last row, as in MySQL.)
                Ok(_) => {
                    let end = self.end_with(ST_LAST_ROW_SENT);
                    return self.io.put(&end);
                }
                Err(e) => return self.err(1105, "HY000", &format!("the rows of the cursor cannot be read: {e}")),
            }
        }
        let end = self.end_with(ST_CURSOR_EXISTS);
        self.io.put(&end);
        if let Some(st) = self.stmts.get_mut(&id) {
            st.cursor = Some(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_wait_in_memory_and_in_a_file_and_come_back_in_order() {
        for rows in [0usize, 3, 50_000] {
            let mut h = Held::default();
            let mut packet = |b: &[u8]| h.add(&[&(b.len() as u32).to_le_bytes()[..3], &[9], b].concat()).unwrap();
            packet(&[1]);
            packet(b"\x03def");
            for i in 0..rows {
                packet(&[&[0u8][..], &(i as u32).to_le_bytes()].concat());
            }
            packet(&[0xfe, 0, 0, 2, 0, 0, 0]);
            assert_eq!(h.file.is_some(), rows > 1000);
            let mut c = h.read().unwrap();
            let Answer::Rows(columns) = look(&mut c, true).unwrap() else { panic!("no rows") };
            assert_eq!(columns, [b"\x03def"]);
            for i in 0..rows {
                assert_eq!(c.packet().unwrap()[1..], (i as u32).to_le_bytes());
            }
            assert_eq!(c.packet().unwrap()[0], 0xfe);
        }
    }
}
