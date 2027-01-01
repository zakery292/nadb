//! Binary encoding for log entries (on disk and on the wire) and messages.
//! Little-endian, length-prefixed. Every disk record ends in a checksum over
//! its own bytes, so a torn write at the end of the log is detected.

use std::io::{self, Read, Write};

use nadb_core::{Entry, Index, Message, Term};

/// FNV-1a 64 over bytes (record checksum; placeholder until a real CRC).
pub fn fnv64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub struct Enc(pub Vec<u8>);

impl Enc {
    pub fn new() -> Self {
        Enc(Vec::with_capacity(64))
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
    pub fn entry(&mut self, e: &Entry) -> &mut Self {
        self.u64(e.term).u64(e.index).u64(e.checksum);
        match &e.payload {
            Some(p) => {
                self.u8(1).bytes(p);
            }
            None => {
                self.u8(0);
            }
        }
        self
    }
}

pub struct Dec<'a> {
    buf: &'a [u8],
    pos: usize,
}

fn short() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "truncated record")
}

impl<'a> Dec<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Dec { buf, pos: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(short());
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.u32()? as usize;
        if n > 64 << 20 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "field too large"));
        }
        Ok(self.take(n)?.to_vec())
    }
    pub fn entry(&mut self) -> io::Result<Entry> {
        let term = self.u64()?;
        let index = self.u64()?;
        let checksum = self.u64()?;
        let payload = match self.u8()? {
            0 => None,
            1 => Some(std::sync::Arc::new(self.bytes()?)),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "bad payload flag")),
        };
        let e = Entry { term, index, checksum, payload };
        if !e.verify() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "entry checksum mismatch"));
        }
        Ok(e)
    }
}

/// A message as a node before the read lease may receive it: without the
/// trailing fields, or nothing at all (Release). (Its decoder refuses
/// anything it does not know and drops the link: codec.rs before P428.)
pub fn for_old(m: Message) -> Option<Message> {
    match m {
        Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, .. } => Some(Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, sent: None }),
        Message::AppendResp { term, success, received, flushed, rejected, .. } => Some(Message::AppendResp { term, success, received, flushed, rejected, echo: None }),
        Message::Release { .. } => None,
        m => Some(m),
    }
}

pub fn encode_message(m: &Message) -> Vec<u8> {
    let mut e = Enc::new();
    match m {
        // (`led` trails, and only if there is one: see its sender.)
        Message::RequestVote { term, last_index, last_term, led } => {
            e.u8(1).u64(*term).u64(*last_index).u64(*last_term);
            if *led != 0 {
                e.u64(*led);
            }
        }
        Message::Vote { term, granted } => {
            e.u8(2).u64(*term).u8(*granted as u8);
        }
        Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, sent } => {
            e.u8(3).u64(*term).u64(*prev_index).u64(*prev_term).u64(*commit).u64(*leader_last).u64(*durable);
            e.u32(entries.len() as u32);
            for en in entries {
                e.entry(en);
            }
            // (Trailing: nodes before the read lease refuse it, so the link
            // writes it only to a node proven new, `for_old`.)
            if let Some(s) = sent {
                e.u64(*s);
            }
        }
        Message::AppendResp { term, success, received, flushed, rejected, echo } => {
            e.u8(4).u64(*term).u8(*success as u8).u64(*received).u64(*flushed).u64(*rejected);
            if let Some(s) = echo {
                e.u64(*s);
            }
        }
        Message::Release { term } => {
            e.u8(10).u64(*term);
        }
        Message::PreVote { term, last_index, last_term, led } => {
            e.u8(7).u64(*term).u64(*last_index).u64(*last_term);
            if *led != 0 {
                e.u64(*led);
            }
        }
        Message::PreVoteResp { term, granted, current } => {
            e.u8(8).u64(*term).u8(*granted as u8).u64(*current);
        }
        Message::Snapshot { term, index, last_term } => {
            e.u8(9).u64(*term).u64(*index).u64(*last_term);
        }
        Message::RecoveryProbe { term, nonce } => {
            e.u8(5).u64(*term).u64(*nonce);
        }
        Message::RecoveryResp { term, nonce, recovering, last_index, last_term } => {
            e.u8(6).u64(*term).u64(*nonce).u8(*recovering as u8).u64(*last_index).u64(*last_term);
        }
    }
    e.0
}

pub fn decode_message(buf: &[u8]) -> io::Result<Message> {
    let mut d = Dec::new(buf);
    let m = match d.u8()? {
        1 => Message::RequestVote { term: d.u64()?, last_index: d.u64()?, last_term: d.u64()?, led: if d.remaining() >= 8 { d.u64()? } else { 0 } },
        2 => Message::Vote { term: d.u64()?, granted: d.u8()? != 0 },
        3 => {
            let term: Term = d.u64()?;
            let prev_index: Index = d.u64()?;
            let prev_term = d.u64()?;
            let commit = d.u64()?;
            let leader_last = d.u64()?;
            let durable = d.u64()?;
            let n = d.u32()? as usize;
            if n > 100_000 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "too many entries"));
            }
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                entries.push(d.entry()?);
            }
            let sent = if d.remaining() >= 8 { Some(d.u64()?) } else { None };
            Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, sent }
        }
        9 => Message::Snapshot { term: d.u64()?, index: d.u64()?, last_term: d.u64()? },
        4 => Message::AppendResp {
            term: d.u64()?,
            success: d.u8()? != 0,
            received: d.u64()?,
            flushed: d.u64()?,
            rejected: d.u64()?,
            echo: if d.remaining() >= 8 { Some(d.u64()?) } else { None },
        },
        10 => Message::Release { term: d.u64()? },
        5 => Message::RecoveryProbe { term: d.u64()?, nonce: d.u64()? },
        7 => Message::PreVote { term: d.u64()?, last_index: d.u64()?, last_term: d.u64()?, led: if d.remaining() >= 8 { d.u64()? } else { 0 } },
        8 => Message::PreVoteResp { term: d.u64()?, granted: d.u8()? != 0, current: d.u64()? },
        6 => Message::RecoveryResp {
            term: d.u64()?,
            nonce: d.u64()?,
            recovering: d.u8()? != 0,
            last_index: d.u64()?,
            last_term: d.u64()?,
        },
        t => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown message tag {}", t))),
    };
    if d.remaining() != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "trailing bytes"));
    }
    Ok(m)
}

/// Frame = u32 length + body. Bodies over 64 MiB are refused.
pub fn write_frame(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(body)
}

/// The largest frame a peer reads (an Append carries whole log entries).
pub const MAX_PEER_FRAME: usize = 64 << 20;

/// The largest log entry a write may become: what fits one peer frame with
/// room for the message around it. A larger one could never reach the
/// other data nodes: it was committed by the Peacekeeper and the witness
/// alone and a data follower stayed one entry behind for good (review of
/// b00aae3: INSERT ... SELECT of 8 x 8 MiB). It is refused instead.
pub const MAX_ENTRY: usize = MAX_PEER_FRAME - (1 << 20);
const _: () = assert!(nadb_sql::alter::MAX_COPY_ENTRY == MAX_ENTRY);

pub fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    read_frame_max(r, MAX_PEER_FRAME)
}

/// As `read_frame`, refusing bodies over `max` bytes.
pub fn read_frame_max(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let e = Entry::new(3, 7, b"hello".to_vec());
        let msgs = vec![
            Message::RequestVote { term: 1, last_index: 2, last_term: 3, led: 0 },
            Message::RequestVote { term: 9, last_index: 2, last_term: 3, led: 8 },
            Message::Vote { term: 4, granted: true },
            Message::Append { term: 5, prev_index: 6, prev_term: 2, entries: vec![e.clone(), e.metadata()], commit: 4, leader_last: 9, durable: 3, sent: None },
            Message::AppendResp { term: 5, success: false, received: 3, flushed: 2, rejected: 6, echo: None },
            Message::AppendResp { term: 5, success: true, received: 3, flushed: 2, rejected: nadb_core::mark(300_000), echo: Some(77) },
            Message::Release { term: 5 },
            Message::Append { term: 5, prev_index: 6, prev_term: 2, entries: vec![e.clone()], commit: 4, leader_last: 9, durable: 3, sent: Some(123_456) },
            Message::RecoveryProbe { term: 8, nonce: 99 },
            Message::RecoveryResp { term: 8, nonce: 99, recovering: true, last_index: 10, last_term: 7 },
            Message::PreVote { term: 9, last_index: 4, last_term: 3, led: 0 },
            Message::PreVote { term: 9, last_index: 4, last_term: 3, led: 8 },
            Message::PreVoteResp { term: 9, granted: true, current: 8 },
            Message::Snapshot { term: 9, index: 40, last_term: 8 },
        ];
        for m in msgs {
            assert_eq!(decode_message(&encode_message(&m)).unwrap(), m);
        }
    }

    #[test]
    fn corrupt_entry_is_refused() {
        let e = Entry::new(3, 7, b"hello".to_vec());
        let mut buf = encode_message(&Message::Append { term: 5, prev_index: 6, prev_term: 2, entries: vec![e], commit: 4, leader_last: 9, durable: 3, sent: None });
        let last = buf.len() - 1;
        buf[last] ^= 0xff; // flip a payload byte
        assert!(decode_message(&buf).is_err());
    }

    #[test]
    fn garbage_never_panics() {
        let mut x: u64 = 1;
        for len in 0..200 {
            let buf: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            let _ = decode_message(&buf);
        }
    }
}
