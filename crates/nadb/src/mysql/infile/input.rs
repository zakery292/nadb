//! MySQL LOCAL data is a sequence of packets, ending in an empty one.
//! Neither a packet boundary nor a socket read ends a line or a field.
use super::{Error, Infile, Io, Result};
use std::collections::VecDeque;
use std::io::{BufRead, Read};

#[derive(Default)]
pub(super) struct Input {
    space: crate::server::FileSpace,
    staged: usize,
    stop: nadb_store::cpu::Stop,
    bytes: VecDeque<u8>,
    left: usize,
    continued: bool,
    /// The end of the upload was read.
    end: bool,
    allocated: usize,
    /// The fields read so far reached the end of their line.
    line_done: bool,
    /// No further line begins.
    over: bool,
    /// The server's own file, in place of what the client sends.
    file: Option<std::io::BufReader<std::fs::File>>,
}

impl Input {
    pub(super) fn new(stop: nadb_store::cpu::Stop) -> Self {
        Self { stop, ..Self::default() }
    }

    pub(super) fn of_file(stop: nadb_store::cpu::Stop, file: std::fs::File) -> Self {
        Self { stop, file: Some(std::io::BufReader::with_capacity(64 * 1024, file)), ..Self::default() }
    }

    // Before waiting for another packet, count any page and variables
    // still in memory instead of the field buffers just dropped.
    pub(super) fn keep(&mut self, bytes: usize) -> Result<()> {
        if !self.space.reserve(bytes) {
            return Err(Error::memory());
        }
        self.space.shrink_to(bytes);
        self.staged = bytes;
        Ok(())
    }

    pub(super) fn release(&mut self) {
        self.space = Default::default();
    }

    fn fill(&mut self, io: &mut Io, need: usize) -> Result<()> {
        while self.bytes.len() < need && !self.end {
            if let Some(f) = &mut self.file {
                let data = f.fill_buf().map_err(|e| Error::Sql(1024, "HY000", format!("Error reading the file of LOAD DATA ({})", e)))?;
                let n = data.len();
                self.bytes.extend(data);
                f.consume(n);
                self.end = n == 0;
                continue;
            }
            if self.left == 0 {
                let mut h = [0; 4];
                io.r.read_exact(&mut h)?;
                if h[3] != io.seq {
                    return Err(Error::Broken);
                }
                io.seq = io.seq.wrapping_add(1);
                self.left = usize::from(h[0]) | usize::from(h[1]) << 8 | usize::from(h[2]) << 16;
                self.end = self.left == 0 && !self.continued;
                self.continued = self.left == 0xff_ffff;
                if self.left == 0 {
                    continue;
                }
            }
            let data = io.r.fill_buf()?;
            let n = data.len().min(self.left);
            if n == 0 {
                return Err(Error::Broken);
            }
            self.bytes.extend(&data[..n]);
            self.left -= n;
            io.r.consume(n);
        }
        Ok(())
    }

    pub(super) fn drain(&mut self, io: &mut Io) -> Result<()> {
        while !self.end && self.file.is_none() {
            self.bytes.clear();
            self.fill(io, 1)?;
        }
        Ok(())
    }

    // Check between socket reads, including while skipping lines or
    // reading one large field. Draining after an error ignores the stop.
    pub(super) fn check(&self) -> Result<()> {
        if self.stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::Sql(1317, "70100", nadb_store::cpu::STOPPED.into()));
        }
        Ok(())
    }

    fn peek(&mut self, io: &mut Io) -> Result<Option<u8>> {
        if self.bytes.is_empty() {
            self.fill(io, 1)?;
            self.check()?;
        }
        Ok(self.bytes.front().copied())
    }

    fn take(&mut self, io: &mut Io, sep: &[u8]) -> Result<bool> {
        if sep.is_empty() || self.peek(io)? != Some(sep[0]) {
            return Ok(false);
        }
        self.fill(io, sep.len())?;
        if self.bytes.len() < sep.len() || !self.bytes.iter().take(sep.len()).eq(sep) {
            return Ok(false);
        }
        self.bytes.drain(..sep.len());
        Ok(true)
    }

    fn next(&mut self, io: &mut Io) -> Result<Option<u8>> {
        let b = self.peek(io)?;
        self.bytes.pop_front();
        Ok(b)
    }

    /// The byte after an escape, and whether it was the N of a NULL.
    fn unescape(b: u8) -> (u8, bool) {
        let to = match b {
            b'0' => 0, b'b' => 8, b'n' => b'\n', b'r' => b'\r',
            b't' => b'\t', b'Z' => 26, x => x,
        };
        (to, b == b'N')
    }

    /// Go on to the next line, as MySQL's READ_INFO::next_line: whether the
    /// file is over, and whether the line had more than was read of it.
    /// Here an escape still counts and an enclosure does not.
    fn next_line(&mut self, io: &mut Io, f: &Infile) -> Result<(bool, bool)> {
        if self.line_done || self.over {
            self.line_done = false;
            return Ok((self.over, false));
        }
        if f.line.is_empty() {
            return Ok((false, false));
        }
        let mut cut = false;
        loop {
            if self.take(io, &f.line)? {
                return Ok((false, cut));
            }
            let Some(mut b) = self.next(io)? else {
                self.over = true;
                return Ok((true, cut));
            };
            // (Of a letter only the last byte is looked at, also if what
            // follows its first one is none of it.)
            let more = Self::more(b, &f.charset).unwrap_or(0);
            for _ in 0..more {
                let Some(next) = self.next(io)? else {
                    self.over = true;
                    return Ok((true, cut));
                };
                b = next;
            }
            if more > 0 && f.line.first() == Some(&b) && (f.line.len() == 1 || self.take(io, &f.line[1..])?) {
                return Ok((false, cut));
            }
            cut = true;
            if Some(b) == f.escape && self.next(io)?.is_none() {
                self.over = true;
                return Ok((true, cut));
            }
        }
    }

    pub(super) fn skip(&mut self, io: &mut Io, f: &Infile) -> Result<()> {
        for _ in 0..f.skip {
            if self.next_line(io, f)?.0 {
                self.over = true;
                break;
            }
        }
        Ok(())
    }

    fn push(&mut self, field: &mut Vec<u8>, b: u8) -> Result<()> {
        // Count capacity before allocation. In particular a client can
        // stop halfway through an unterminated field.
        if field.len() == field.capacity() {
            let grow = field.capacity().max(8);
            self.allocated += grow;
            if !self.space.reserve(self.allocated) {
                return Err(Error::memory());
            }
            field.try_reserve_exact(grow).map_err(|_| Error::memory())?;
        }
        field.push(b);
        Ok(())
    }

    /// The next line of the file. Fewer fields than columns where the line
    /// or the file ended. What follows the last of them is only noticed.
    pub(super) fn row(&mut self, io: &mut Io, f: &Infile, widths: &[usize]) -> Result<Option<Row>> {
        if self.over {
            return Ok(None);
        }
        self.allocated = self.staged;
        if !f.prefix.is_empty() {
            while !self.take(io, &f.prefix)? {
                if self.next(io)?.is_none() {
                    self.over = true;
                    return Ok(None);
                }
            }
        }
        let mut row = Row::default();
        if widths.is_empty() {
            while row.fields.len() < f.columns.len() && !self.line_done {
                let Some(field) = self.field(io, f)? else { break };
                row.fields.push(field);
            }
            if row.fields.is_empty() {
                return Ok(None);
            }
        } else {
            let Some(all) = self.fixed(io, f, widths.iter().sum())? else { return Ok(None) };
            let mut rest = &all[..];
            for &w in widths {
                if rest.is_empty() {
                    break;
                }
                let (now, later) = rest.split_at(w.min(rest.len()));
                row.fields.push(Some(now.to_vec()));
                rest = later;
            }
        }
        // (MySQL does not tell of more data if the file ends with it.)
        let (over, cut) = self.next_line(io, f)?;
        row.cut = cut && !over;
        Ok(Some(row))
    }

    /// One separated field, as MySQL's READ_INFO::read_field reads it. None
    /// at the end of the file; a field of None is NULL.
    fn field(&mut self, io: &mut Io, f: &Infile) -> Result<Option<Option<Vec<u8>>>> {
        let Some(first) = self.peek(io)? else {
            (self.line_done, self.over) = (true, true);
            return Ok(None);
        };
        let quoted = f.enclosure == Some(first);
        let mut field = Vec::new();
        if quoted {
            // Part of the value, unless a closing one is found.
            self.bytes.pop_front();
            self.push(&mut field, first)?;
        }
        let (mut null, mut closed) = (false, false);
        loop {
            if !quoted {
                // (First the line: it may begin as the field separator does.)
                if self.take(io, &f.line)? {
                    self.line_done = true;
                    break;
                }
                if self.take(io, &f.field)? {
                    break;
                }
            }
            let Some(mut b) = self.next(io)? else {
                (self.line_done, self.over) = (true, true);
                break;
            };
            // With the same escape and enclosure only a doubled one is an
            // escape.
            if Some(b) == f.escape {
                match self.peek(io)? {
                    None => {
                        self.push(&mut field, b)?;
                        continue;
                    }
                    Some(next) if f.escape != f.enclosure || next == b => {
                        self.bytes.pop_front();
                        if next >= 0x80 {
                            self.letter(io, f, &mut field, next)?;
                            continue;
                        }
                        let n;
                        (b, n) = Self::unescape(next);
                        null |= n;
                        self.push(&mut field, b)?;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            if quoted && Some(b) == f.enclosure {
                if self.peek(io)? == Some(b) {
                    self.bytes.pop_front();
                } else if self.peek(io)?.is_none() {
                    // (The last line may have no end.)
                    (self.line_done, closed) = (true, true);
                    break;
                } else if self.take(io, &f.line)? {
                    (self.line_done, closed) = (true, true);
                    break;
                } else if self.take(io, &f.field)? {
                    closed = true;
                    break;
                }
            }
            self.letter(io, f, &mut field, b)?;
        }
        if closed {
            field.remove(0);
        }
        let is_null = null && field.len() == 1 || !closed && f.enclosure.is_some() && field == b"NULL";
        Ok(Some((!is_null).then_some(field)))
    }

    /// How many bytes come after the first one of a letter.
    fn more(b: u8, charset: &str) -> Option<usize> {
        match b {
            _ if b < 0x80 || !charset.starts_with("utf8") => Some(0),
            0xc2..=0xdf => Some(1),
            0xe0..=0xef => Some(2),
            0xf0..=0xf7 if charset == "utf8mb4" => Some(3),
            _ => None,
        }
    }

    /// A letter that begins with `b`. A byte that begins none ends the load.
    /// One that is not whole is left to the column, which tells of it (1366).
    fn letter(&mut self, io: &mut Io, f: &Infile, field: &mut Vec<u8>, b: u8) -> Result<()> {
        let Some(more) = Self::more(b, &f.charset) else {
            let set = if f.charset == "utf8" { "utf8mb3" } else { &f.charset };
            let text = String::from_utf8_lossy(field).replace('\u{FFFD}', "?");
            return Err(Error::Sql(1300, "HY000", format!("Invalid {} character string: '{}'", set, text)));
        };
        if more > 0 {
            self.fill(io, more)?;
            if self.bytes.len() < more {
                // (The file ends within a letter: MySQL forgets it.)
                self.bytes.clear();
                return Ok(());
            }
        }
        self.push(field, b)?;
        if more > 0 {
            let whole: Vec<u8> = std::iter::once(b).chain(self.bytes.iter().take(more).copied()).collect();
            if whole.len() > more && std::str::from_utf8(&whole).is_ok_and(|t| t.chars().count() == 1) {
                self.bytes.drain(..more);
                for &x in &whole[1..] {
                    self.push(field, x)?;
                }
            }
        }
        Ok(())
    }

    /// A line of fixed widths, at most `most` bytes of it.
    fn fixed(&mut self, io: &mut Io, f: &Infile, most: usize) -> Result<Option<Vec<u8>>> {
        let mut all = Vec::new();
        while all.len() < most {
            if self.take(io, &f.line)? {
                self.line_done = true;
                return Ok(Some(all));
            }
            let Some(mut b) = self.next(io)? else {
                (self.line_done, self.over) = (true, true);
                return Ok((!all.is_empty()).then_some(all));
            };
            if Some(b) == f.escape {
                if let Some(next) = self.next(io)? {
                    b = Self::unescape(next).0;
                }
            }
            self.push(&mut all, b)?;
        }
        Ok(Some(all))
    }
}

#[derive(Default)]
pub(super) struct Row {
    /// None: NULL.
    pub fields: Vec<Option<Vec<u8>>>,
    /// The line went on after the last column.
    pub cut: bool,
}
