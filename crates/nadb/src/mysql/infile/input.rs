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
    end: bool,
}

impl Input {
    pub(super) fn new(stop: nadb_store::cpu::Stop) -> Self {
        Self { stop, ..Self::default() }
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
        while !self.end {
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

    pub(super) fn skip(&mut self, io: &mut Io, f: &Infile, widths: &[usize]) -> Result<()> {
        for _ in 0..f.skip {
            if f.line.is_empty() {
                let end = self.row(io, f, widths)?.is_none();
                self.keep(0)?;
                if end {
                    break;
                }
                continue;
            }
            loop {
                if self.peek(io)?.is_none() {
                    return Ok(());
                }
                if self.take(io, &f.line)? {
                    break;
                }
                self.bytes.pop_front();
            }
        }
        Ok(())
    }

    /// Keep at most the columns asked for. A further field is counted so
    /// the caller can report 1262, but its contents need no storage.
    pub(super) fn row(&mut self, io: &mut Io, f: &Infile, widths: &[usize]) -> Result<Option<Vec<Option<Vec<u8>>>>> {
        if !f.prefix.is_empty() {
            while !self.take(io, &f.prefix)? {
                if self.peek(io)?.is_none() {
                    return Ok(None);
                }
                self.bytes.pop_front();
            }
        }
        if self.peek(io)?.is_none() {
            return Ok(None);
        }
        let mut row = Vec::new();
        let mut allocated = self.staged;
        loop {
            let keep = row.len() < f.columns.len();
            let mut field = Vec::new();
            let quoted = f.enclosure.is_some() && self.peek(io)? == f.enclosure;
            if quoted {
                self.bytes.pop_front();
            }
            let mut null = false;
            let last = loop {
                let Some(mut b) = self.peek(io)? else { break true };
                if !quoted {
                    if self.take(io, &f.line)? { break true; }
                    if widths.get(row.len()) == Some(&field.len()) || self.take(io, &f.field)? { break false; }
                }
                self.bytes.pop_front();
                if quoted && Some(b) == f.enclosure {
                    if self.peek(io)? == Some(b) {
                        self.bytes.pop_front();
                    } else if self.peek(io)?.is_none() || self.take(io, &f.line)? {
                        break true;
                    } else if self.take(io, &f.field)? {
                        break false;
                    }
                } else if Some(b) == f.escape && (f.escape != f.enclosure || self.peek(io)? == Some(b)) {
                    // With the same escape and enclosure, an unquoted
                    // field only treats a doubled enclosure as an escape.
                    if let Some(next) = self.peek(io)? {
                        self.bytes.pop_front();
                        null |= next == b'N' && field.is_empty();
                        b = match next {
                            b'0' => 0, b'b' => 8, b'n' => b'\n', b'r' => b'\r',
                            b't' => b'\t', b'Z' => 26, x => x,
                        };
                    }
                }
                if keep {
                    // Count capacity before allocation. In particular a
                    // client can stop halfway through an unterminated field.
                    if field.len() == field.capacity() {
                        let grow = field.capacity().max(8);
                        allocated += grow;
                        if !self.space.reserve(allocated) {
                            return Err(Error::memory());
                        }
                        field.try_reserve_exact(grow).map_err(|_| Error::memory())?;
                    }
                    field.push(b);
                }
            };
            if keep {
                let is_null = widths.is_empty() && null && field == b"N" || !quoted && f.enclosure.is_some() && field == b"NULL";
                row.push((!is_null).then_some(field));
            } else if row.len() == f.columns.len() {
                row.push(None);
            }
            if last || f.line.is_empty() && row.len() == f.columns.len() {
                return Ok(Some(row));
            }
        }
    }
}
