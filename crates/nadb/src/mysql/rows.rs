//! The MySQL port alone numbers and fragments packets. A terminal count
//! must agree with the rows delivered, even for a zero-row result.
use super::*;
use crate::stream::{Frame, Input, Progress, DISK, POLL};
use crate::answer::Reservation;
use std::sync::mpsc::RecvTimeoutError;

use crate::stream::wire::BROKEN as BAD;
const STALL: &str = "The client stopped reading the result";

struct Delivery {
    /// Time spent delivering packets, excluding waits for the next row.
    delivery: Duration,
    progress: Progress,
    rows: u64,
    types: Vec<ColType>,
    binary: bool,
    more: bool,
}

impl Delivery {
    fn new(binary: bool, more: bool) -> Self {
        Self { delivery: Duration::ZERO, progress: Progress::default(), rows: 0, types: Vec::new(), binary, more }
    }

    fn fields(&mut self, c: &mut Conn, bytes: &[u8]) -> Result<(), &'static str> {
        let j = parse_json(std::str::from_utf8(bytes).map_err(|_| BAD)?).ok_or(BAD)?;
        let Some(J::Arr(cols)) = j.get("columns") else { return Err(BAD) };
        if cols.is_empty() || !self.types.is_empty() { return Err(BAD); }
        let mut p = Vec::new();
        lenenc(&mut p, cols.len() as u64);
        c.io.queue(&p);
        for col in cols {
            let name = col.get("name").and_then(J::str).ok_or(BAD)?;
            let table = col.get("table").and_then(J::str).ok_or(BAD)?;
            let kind = col.get("type").and_then(J::str).ok_or(BAD)?;
            let mut t = computed_long(col_type(Some(kind), &[]), table);
            t.flags = col.get("flags").ok_or(BAD)?.u64() as u16 | t.flags & UNSIGNED_FLAG;
            p.clear();
            column_def(&mut p, if table.is_empty() { "" } else { &c.db }, table, name, &t);
            c.io.queue(&p);
            self.types.push(t);
        }
        c.io.queue(&c.eof_packet(false));
        Ok(())
    }

    fn data(&mut self, io: &mut Io, mut bytes: &[u8]) -> Result<(), &'static str> {
        if self.types.is_empty() || bytes.is_empty() { return Err(BAD); }
        let mut p = Vec::new();
        while !bytes.is_empty() {
            p.clear();
            if self.binary { p.resize(1 + (self.types.len() + 2).div_ceil(8), 0); }
            for (i, t) in self.types.iter().enumerate() {
                let n = u32::from_le_bytes(bytes.get(..4).ok_or(BAD)?.try_into().unwrap());
                bytes = &bytes[4..];
                if n == u32::MAX {
                    if self.binary { p[1 + (i + 2) / 8] |= 1 << ((i + 2) % 8); }
                    else { p.push(0xfb); }
                    continue;
                }
                let (b, rest) = bytes.split_at_checked(n as usize).ok_or(BAD)?;
                bytes = rest;
                if self.binary {
                    binary_bytes(&mut p, b.to_vec(), t);
                } else {
                    lenstr(&mut p, &fixed(b.to_vec(), t));
                }
            }
            io.queue(&p);
            self.rows = self.rows.checked_add(1).ok_or(BAD)?;
        }
        Ok(())
    }

    fn packet(&mut self, c: &mut Conn, f: &Frame) -> Result<Option<bool>, &'static str> {
        match f.kind {
            b'F' => self.fields(c, &f.bytes)?,
            b'R' => self.data(&mut c.io, &f.bytes)?,
            b'E' if !self.types.is_empty() => {
                let j = parse_json(std::str::from_utf8(&f.bytes).map_err(|_| BAD)?).ok_or(BAD)?;
                if j.get("found").and_then(|v| match v { J::Num(n) => n.parse::<u64>().ok(), _ => None }) != Some(self.rows) {
                    return Err(BAD);
                }
                c.hear_json(&j);
                if let Some(n) = j.get("said_id") { c.last_insert_id = n.u64(); }
                c.io.queue(&c.eof_packet(self.more));
                return Ok(Some(true));
            }
            b'X' => {
                let error = std::str::from_utf8(&f.bytes).map_err(|_| BAD)?;
                if crate::field(error, "ok") != Some("false") { return Err(BAD); }
                c.lost_tx(error);
                c.answer(error, self.binary, self.more, false);
                return Ok(Some(false));
            }
            _ => return Err(BAD),
        }
        Ok(None)
    }

    fn send(&mut self, c: &mut Conn, input: Option<&Input>) -> Result<(), &'static str> {
        let mut sent = 0;
        let ready = crate::server::boot_us();
        let start = Instant::now();
        self.progress.pending(self.delivery);
        let result = (|| {
            while sent < c.io.out.len() {
                if !self.progress.allowed(self.delivery + start.elapsed(), true) { return Err(STALL); }
                if let Some(input) = input {
                    input.control.release(ready)?;
                } else if c.sql.moved() {
                    return Err(crate::stream::LOST);
                }
                let write = c.io.w.write_checked(&c.io.out[sent..], || {
                    if !self.progress.allowed(self.delivery + start.elapsed(), true) { return Err(std::io::Error::other(STALL)); }
                    if let Some(input) = input {
                        input.control.release(ready).map_err(std::io::Error::other)?;
                    } else if c.sql.moved() {
                        return Err(std::io::Error::other(crate::stream::LOST));
                    }
                    Ok(())
                });
                match write {
                    Ok(0) => return Err(STALL),
                    Ok(n) => {
                        sent += n;
                        self.progress.wrote(self.delivery + start.elapsed(), n);
                        crate::sysinfo::SENT_CLIENTS.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Err(e) if matches!(c.io.w, Stream::Plain(_)) && matches!(e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
                    Err(_) => return Err(STALL),
                }
            }
            c.io.w.flush().map_err(|_| STALL)
        })();
        self.delivery += start.elapsed();
        if sent > 0 && result.is_err() { c.closing = true; }
        result
    }

    fn complete(&mut self, c: &mut Conn, input: &Input, frames: &[Frame]) -> Result<bool, &'static str> {
        input.control.check()?;
        let bytes: usize = frames.iter().map(|f| f.bytes.len()).sum();
        let _memory = Reservation::take(bytes.saturating_mul(5) + (64 << 10)).map_err(|_| crate::stream::LARGE)?;
        let (seq, warned, id) = (c.io.seq, c.warned.clone(), c.last_insert_id);
        // Only queue here. Even the EOF must not flush outside send's
        // lease check. Discard all packet and session state on refusal.
        let result = (|| {
            for f in frames {
                if let Some(true) = self.packet(c, f)? {
                    self.send(c, Some(input))?;
                    (c.row_count, c.rows_found) = (-1, self.rows);
                    return Ok(true);
                }
            }
            Err(BAD)
        })();
        c.io.out = Vec::new();
        if result.is_err() { (c.io.seq, c.warned, c.last_insert_id) = (seq, warned, id); }
        result
    }

    fn run(&mut self, c: &mut Conn, input: Option<&Input>) -> Result<bool, &'static str> {
        if let Some(i) = input {
            if let Some(frames) = i.complete() { return self.complete(c, i, frames); }
        }
        loop {
            if !self.progress.allowed(self.delivery, false) { return Err(STALL); }
            let f = if let Some(input) = input {
                input.control.check()?;
                match input.next(POLL) {
                    Ok(f) => f,
                    Err(RecvTimeoutError::Timeout) if !c.io.w.gone() => {
                        input.control.waiting()?;
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => return Err(STALL),
                    Err(_) => return Err(input.control.check().err().unwrap_or(BAD)),
                }
            } else {
                c.sql.receive_frame()?
            };
            // Payload, packet, temporary converted value, and the socket
            // buffer can overlap. Release the scratch after each flush.
            let _memory = Reservation::take(f.bytes.len().saturating_mul(5) + (64 << 10)).map_err(|_| crate::stream::LARGE)?;
            let seq = c.io.seq;
            let answer = self.packet(c, &f).and_then(|end| self.send(c, input).map(|_| end));
            c.io.out = Vec::new();
            match answer {
                Err(e) => { c.io.seq = seq; return Err(e); }
                Ok(Some(ok)) => {
                    if ok { (c.row_count, c.rows_found) = (-1, self.rows); }
                    return Ok(ok);
                }
                Ok(None) => {}
            }
        }
    }
}

impl Conn {
    pub(super) fn deliver(&mut self, input: Option<Input>, binary: bool, more: bool) -> bool {
        let mut d = Delivery::new(binary, more);
        let _ = self.io.w.sock().set_write_timeout(Some(POLL));
        let result = d.run(self, input.as_ref());
        if result.is_ok() {
            self.sql.spoilt = false;
        } else if input.is_none() {
            // Never pool, retry, or send a new command down an undrained link.
            if let Some((s, _)) = &self.sql.conn { let _ = s.sock().shutdown(std::net::Shutdown::Both); }
            self.sql.reset();
        }
        if result.is_err() {
            if let Some(i) = &input { i.interrupted(); }
        }
        drop(input);
        let _ = self.io.w.sock().set_write_timeout(Some(WRITE_TIMEOUT));
        match result {
            Ok(ok) => ok,
            Err(e) => {
                self.closing |= e == STALL || e == BAD;
                if !self.closing {
                    let (code, state) = if e == DISK { (1021, "HY000") } else { error_code("statement", e) };
                    self.err(code, state, e);
                } else {
                    let _ = self.io.w.sock().shutdown(std::net::Shutdown::Both);
                }
                false
            }
        }
    }
}
