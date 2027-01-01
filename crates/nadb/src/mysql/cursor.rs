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

/// Kept in memory for one cursor; those of the node share a part of its
/// budget for answers (`Waiting`).
const IN_MEMORY: usize = 64 << 10;
/// What a cursor takes beside its rows, and the buffer of one with a file.
const BESIDE: usize = 1 << 10;
const BUFFER: usize = 16 << 10;
/// Cursors of one connection whose rows are in a file, and the part of the
/// node's that it may have.
const FILES: usize = 64;
const PART: usize = 4;
const READ_ONLY: u8 = 1;
const ST_CURSOR_EXISTS: u16 = 0x0040;
const ST_LAST_ROW_SENT: u16 = 0x0080;

/// Why the rows of a cursor cannot wait here.
const NO_MEMORY: &str = "Out of memory for the rows of open cursors on this node: read cursors to their end or close them";
const NO_FILE: &str = "Too many open cursors with large results: read cursors to their end or close them";
const NO_DISK: &str = "Disk full for the rows of open cursors: read cursors to their end or close them, or run the query without a cursor";

/// A file of rows, and how long it is. Both are counted for the node.
struct Spilled {
    f: File,
    len: u64,
}
static OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ON_DISK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Spilled {
    /// `mine`: how many this connection has.
    fn new(mine: usize) -> Result<Spilled, &'static str> {
        let most = crate::limits::waiting_files();
        if mine >= FILES.min((most / PART).max(1)) || !crate::limits::files_to_spare() {
            return Err(NO_FILE);
        }
        OPEN.try_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n + 1).filter(|n| *n <= most)).map_err(|_| NO_FILE)?;
        // (24 and 23: no more files for this process, or for the machine.)
        nameless().map(|f| Spilled { f, len: 0 }).map_err(|e| {
            OPEN.fetch_sub(1, Ordering::AcqRel);
            if matches!(e.raw_os_error(), Some(23 | 24)) { NO_FILE } else { NO_DISK }
        })
    }

    fn write(&mut self, b: &[u8]) -> Result<(), &'static str> {
        let more = b.len() as u64;
        if !crate::room::for_waiting(ON_DISK.load(Ordering::Acquire), more) {
            return Err(NO_DISK);
        }
        ON_DISK.fetch_add(more, Ordering::AcqRel);
        self.len += more;
        self.f.write_all(b).map_err(|_| NO_DISK)
    }
}

impl Drop for Spilled {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::AcqRel);
        ON_DISK.fetch_sub(self.len, Ordering::AcqRel);
    }
}

impl Read for Spilled {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.f.read(b)
    }
}

impl Seek for Spilled {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.f.seek(to)
    }
}

/// The packets of an answer that do not go to the client yet.
#[derive(Default)]
pub(super) struct Held {
    bytes: Vec<u8>,
    memory: crate::answer::Waiting,
    file: Option<Spilled>,
    /// The connection's cursors with a file.
    mine: usize,
    /// Why some are missing: nothing of them may be used then.
    failed: Option<&'static str>,
}

impl Held {
    pub(super) fn add(&mut self, b: &[u8]) -> Result<(), &'static str> {
        if self.failed.is_none() {
            self.failed = self.write(b).err();
            if self.failed.is_some() {
                // (The query may run on for a while: nothing waits for it.)
                (self.bytes, self.file) = (Vec::new(), None);
                self.memory.holds(0);
            }
        }
        self.failed.map_or(Ok(()), Err)
    }

    fn write(&mut self, b: &[u8]) -> Result<(), &'static str> {
        let len = self.bytes.len() + b.len();
        if self.file.is_none() && len <= IN_MEMORY {
            if len > self.bytes.capacity() {
                let room = len.next_power_of_two();
                if !self.memory.holds(room + BESIDE) {
                    return Err(NO_MEMORY);
                }
                self.bytes.reserve_exact(room - self.bytes.len());
            }
            self.bytes.extend_from_slice(b);
            return Ok(());
        }
        if self.file.is_none() {
            let mut f = Spilled::new(self.mine)?;
            f.write(&std::mem::take(&mut self.bytes))?;
            if !self.memory.holds(BUFFER + BESIDE) {
                return Err(NO_MEMORY);
            }
            self.file = Some(f);
        }
        self.file.as_mut().unwrap().write(b)
    }

    fn read(self) -> std::io::Result<Cursor> {
        let rows = match self.file {
            Some(mut f) => {
                f.seek(SeekFrom::Start(0))?;
                Rows::File(BufReader::with_capacity(BUFFER, f))
            }
            None => Rows::Memory(std::io::Cursor::new(self.bytes)),
        };
        Ok(Cursor { rows, _memory: self.memory })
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
pub(super) struct Cursor {
    rows: Rows,
    _memory: crate::answer::Waiting,
}

enum Rows {
    Memory(std::io::Cursor<Vec<u8>>),
    File(BufReader<Spilled>),
}

impl Cursor {
    fn packet(&mut self) -> std::io::Result<Vec<u8>> {
        let mut seq = 0;
        match &mut self.rows {
            Rows::Memory(m) => read_packet(m, &mut seq, usize::MAX),
            Rows::File(f) => read_packet(f, &mut seq, usize::MAX),
        }
    }

    fn in_file(&self) -> bool {
        matches!(self.rows, Rows::File(_))
    }

    fn at(&mut self) -> std::io::Result<u64> {
        match &mut self.rows {
            Rows::Memory(m) => Ok(m.position()),
            Rows::File(f) => f.stream_position(),
        }
    }

    fn go(&mut self, to: u64) -> std::io::Result<()> {
        match &mut self.rows {
            Rows::Memory(m) => m.set_position(to),
            Rows::File(f) => drop(f.seek(SeekFrom::Start(to))?),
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
        self.io.held = (flags & READ_ONLY != 0).then(|| Held { mine: self.cursors().filter(|c| c.in_file()).count(), ..Held::default() });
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
            // (Said once, whatever the query made of it.)
            self.warned = Warned::default();
            return self.err(if e == NO_DISK { 1021 } else { 1041 }, "HY000", e);
        }
        let found = held.read().and_then(|mut c| look(&mut c, self.no_eof).map(|a| (c, a)));
        match found {
            Ok((c, Answer::Rows(columns))) => {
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

    fn cursors(&self) -> impl Iterator<Item = &Cursor> {
        self.stmts.values().filter_map(|s| s.cursor.as_ref())
    }

    /// Cursors wait for their client as long as `wait_timeout` says. Then they are
    /// closed; the connection goes on.
    pub(super) fn wait_with_cursors(&mut self) -> std::io::Result<()> {
        use std::io::{BufRead, ErrorKind};
        if self.cursors().next().is_none() {
            return Ok(());
        }
        self.io.w.sock().set_read_timeout(Some(Duration::from_secs(self.set.rare.idles())))?;
        let came = self.io.r.fill_buf().map(|_| ());
        self.io.w.sock().set_read_timeout(None)?;
        match came {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => self.stmts.values_mut().for_each(|s| s.cursor = None),
            other => other?,
        }
        Ok(())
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
