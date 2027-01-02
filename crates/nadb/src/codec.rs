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

// Term, index, checksum, payload flag and (when present) length.
pub const ENTRY_HEADER: usize = 3 * 8 + 1 + 4;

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
    fn entry_header(&mut self, e: &Entry) {
        self.u64(e.term).u64(e.index).u64(e.checksum);
        if let Some(p) = &e.payload {
            self.u8(1).u32(p.len() as u32);
        } else {
            self.u8(0);
        }
    }

    pub fn entry(&mut self, e: &Entry) -> &mut Self {
        self.entry_header(e);
        if let Some(p) = &e.payload {
            self.0.extend_from_slice(p);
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
    fn field(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        if n > MAX_PEER_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "field too large"));
        }
        self.take(n)
    }
    pub fn bytes(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.field()?.to_vec())
    }
    pub fn entry(&mut self) -> io::Result<Entry> {
        self.read_entry(None)
    }

    // A large single-entry frame can supply the allocation itself. Validate
    // the same bytes in both cases, then tell decode_frame which to keep.
    fn read_entry(&mut self, reuse: Option<&mut std::ops::Range<usize>>) -> io::Result<Entry> {
        let term = self.u64()?;
        let index = self.u64()?;
        let checksum = self.u64()?;
        let payload = match self.u8()? {
            0 => None,
            1 => {
                let data = self.field()?;
                if nadb_core::entry_checksum(term, index, data) != checksum {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "entry checksum mismatch"));
                }
                if let Some(range) = reuse.filter(|_| data.len() >= nadb_core::LARGE_PAYLOAD) {
                    *range = self.pos - data.len()..self.pos;
                    None
                } else {
                    Some(std::sync::Arc::new(data.to_vec()))
                }
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "bad payload flag")),
        };
        Ok(Entry { term, index, checksum, payload })
    }
}

/// A message as a node before the read lease may receive it: without the
/// trailing fields, or nothing at all (Release). (Its decoder refuses
/// anything it does not know and drops the link: codec.rs before P428.)
pub fn for_old(m: Message) -> Option<Message> {
    match m {
        Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, .. } => Some(Message::Append { term, prev_index, prev_term, entries, commit, leader_last, durable, sent: None }),
        Message::AppendResp { term, success, received, flushed, rejected, .. } => Some(Message::AppendResp { term, success, received, flushed, rejected, echo: None }),
        Message::Release { .. } | Message::CanLead { .. } | Message::Ready { .. } | Message::HandOver { .. } => None,
        m => Some(m),
    }
}

pub fn encode_message(m: &Message) -> Vec<u8> {
    encode(m, false)
}

// For a single entry, only emit the bytes preceding the payload.
// Frame::write supplies the payload and the optional trailing timestamp.
fn encode(m: &Message, prefix_only: bool) -> Vec<u8> {
    // The single-entry prefix is the Append header and the entry header.
    let mut e = if prefix_only { Enc(Vec::with_capacity(1 + 6 * 8 + 4 + ENTRY_HEADER)) } else { Enc::new() };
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
            if prefix_only {
                e.entry_header(&entries[0]);
                return e.0;
            }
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
        Message::CanLead { term, last, sent } => {
            e.u8(11).u64(*term).u64(*last).u64(*sent);
        }
        Message::Ready { term, last, sent } => {
            e.u8(12).u64(*term).u64(*last).u64(*sent);
        }
        Message::HandOver { term, last, target } => {
            e.u8(13).u64(*term).u64(*last).u32(*target);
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

/// Holds precisely the ordinary wire bytes, with a shared middle for a
/// single-entry Append. The sender can then write directly from the log buffer.
pub struct Frame {
    head: Vec<u8>,
    rest: Option<Box<(std::sync::Arc<Vec<u8>>, Option<u64>)>>,
}

impl Frame {
    pub fn new(m: Message) -> Self {
        if let Message::Append { entries, sent, .. } = &m {
            if let [Entry { payload: Some(p), .. }] = entries.as_slice() {
                return Frame { head: encode(&m, true), rest: Some(Box::new((p.clone(), *sent))) };
            }
        }
        Frame { head: encode_message(&m), rest: None }
    }

    /// No message.
    pub fn none() -> Self {
        Frame { head: Vec::new(), rest: None }
    }

    /// Only empty Append messages can be repeated as heartbeats.
    pub fn heartbeat(&self) -> &[u8] {
        debug_assert!(self.rest.is_none());
        &self.head
    }

    pub fn len(&self) -> usize {
        self.head.len() + self.rest.as_ref().map_or(0, |r| r.0.len() + if r.1.is_some() { 8 } else { 0 })
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&(self.len() as u32).to_le_bytes())?;
        w.write_all(&self.head)?;
        if let Some(r) = &self.rest {
            w.write_all(&r.0)?;
            if let Some(sent) = r.1 {
                w.write_all(&sent.to_le_bytes())?;
            }
        }
        Ok(())
    }
}

/// Reuse the receive buffer for the one large entry. The checksum is
/// verified before anything reaches the event loop, as for smaller frames.
pub fn decode_frame(mut frame: Vec<u8>) -> io::Result<Message> {
    let mut range = 0..0;
    let mut msg = decode(&frame, Some(&mut range))?;
    if !range.is_empty() {
        let Message::Append { entries, .. } = &mut msg else { unreachable!() };
        frame.copy_within(range.clone(), 0);
        frame.truncate(range.len());
        entries[0].payload = Some(std::sync::Arc::new(frame));
    }
    Ok(msg)
}

#[cfg(test)]
pub fn decode_message(buf: &[u8]) -> io::Result<Message> {
    decode(buf, None)
}

fn decode(buf: &[u8], reuse: Option<&mut std::ops::Range<usize>>) -> io::Result<Message> {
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
            if n == 1 {
                entries.push(d.read_entry(reuse)?);
            } else {
                for _ in 0..n {
                    entries.push(d.entry()?);
                }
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
        11 => Message::CanLead { term: d.u64()?, last: d.u64()?, sent: d.u64()? },
        12 => Message::Ready { term: d.u64()?, last: d.u64()?, sent: d.u64()? },
        13 => Message::HandOver { term: d.u64()?, last: d.u64()?, target: d.u32()? },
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

fn frame_len(r: &mut impl Read, max: usize) -> io::Result<usize> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    Ok(n)
}

/// On the peer reader, overlap verification with transfer. For one
/// large entry, receive straight into the final payload. No prefix or
/// progress report reaches the core until the entire frame is valid.
pub fn read_peer(r: &mut impl Read) -> io::Result<Message> {
    let n = frame_len(r, MAX_PEER_FRAME)?;
    if n < nadb_core::LARGE_PAYLOAD {
        let mut buf = vec![0; n];
        r.read_exact(&mut buf)?;
        return decode_frame(buf);
    }
    // Append through entry count, then the first entry through field length.
    const HEADER: usize = 1 + 6 * 8 + 4 + 3 * 8 + 1 + 4;
    let mut header = [0; HEADER];
    r.read_exact(&mut header)?;
    let mut d = Dec::new(&header);
    let tag = d.u8()?;
    let (term, prev_index, prev_term) = (d.u64()?, d.u64()?, d.u64()?);
    let (commit, leader_last, durable) = (d.u64()?, d.u64()?, d.u64()?);
    if tag != 3 || d.u32()? != 1 {
        let mut buf = vec![0; n];
        buf[..HEADER].copy_from_slice(&header);
        r.read_exact(&mut buf[HEADER..])?;
        return decode_frame(buf);
    }
    let (entry_term, index, checksum) = (d.u64()?, d.u64()?, d.u64()?);
    if d.u8()? != 1 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad payload flag"));
    }
    let bytes = d.u32()? as usize;
    let trailing = (n - HEADER).checked_sub(bytes).ok_or_else(short)?;
    if trailing != 0 && trailing != 8 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "trailing bytes"));
    }
    let mut digest = nadb_core::EntryDigest::new(entry_term, index);
    let mut payload = vec![0; bytes];
    for chunk in payload.chunks_mut(256 << 10) {
        r.read_exact(chunk)?;
        digest.add(chunk);
    }
    if digest.checksum() != checksum {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "entry checksum mismatch"));
    }
    let sent = if trailing == 8 {
        let mut when = [0; 8];
        r.read_exact(&mut when)?;
        Some(u64::from_le_bytes(when))
    } else {
        None
    };
    let entry = Entry { term: entry_term, index, checksum, payload: Some(std::sync::Arc::new(payload)) };
    Ok(Message::Append { term, prev_index, prev_term, entries: vec![entry], commit, leader_last, durable, sent })
}

/// As `read_frame`, refusing bodies over `max` bytes.
pub fn read_frame_max(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut body = vec![0u8; frame_len(r, max)?];
    r.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_frame_shares_the_log_and_reuses_the_received_buffer() {
        use std::sync::Arc;
        for sent in [None, Some(123)] {
            let e = Entry::new(3, 7, vec![17; nadb_core::LARGE_PAYLOAD]);
            let bytes = e.payload.clone().unwrap();
            let m = Message::Append { term: 5, prev_index: 6, prev_term: 2, entries: vec![e], commit: 4, leader_last: 9, durable: 3, sent };
            let frame = Frame::new(m.clone());
            assert_eq!(Arc::strong_count(&bytes), 3);
            assert!(frame.head.len() < 128);
            let mut wire = Vec::new();
            frame.write(&mut wire).unwrap();
            let body = read_frame(&mut &wire[..]).unwrap();
            assert_eq!(body, encode_message(&m));
            assert_eq!(decode_message(&body).unwrap(), m);
            let buffer = body.as_ptr();
            let got = decode_frame(body).unwrap();
            assert_eq!(got, m);
            let Message::Append { entries, .. } = got else { unreachable!() };
            assert_eq!(entries[0].payload.as_ref().unwrap().as_ptr(), buffer);
            let mut bad = wire[4..].to_vec();
            bad[200] ^= 1;
            assert!(decode_frame(bad).is_err());
            assert!(decode_frame(wire[4..wire.len() - 1].to_vec()).is_err());
            wire.push(1);
            assert!(decode_frame(wire[4..].to_vec()).is_err());
        }
    }

    #[test]
    fn check_while_receiving_preserves_the_next_frame_and_rejects_corruption() {
        for sent in [None, Some(71)] {
            let e = Entry::new(2, 4, vec![7; (3 << 20) + 1]);
            for entries in [vec![e.clone()], vec![e.clone(), Entry::new(2, 5, vec![9])]] {
                let msg = Message::Append { term: 3, prev_index: 3, prev_term: 2, entries, commit: 2, leader_last: 5, durable: 1, sent };
                let mut buf = Vec::new();
                Frame::new(msg.clone()).write(&mut buf).unwrap();
                let end = buf.len();
                let next = Message::Vote { term: 4, granted: true };
                Frame::new(next.clone()).write(&mut buf).unwrap();
                let mut stream = &buf[..];
                assert_eq!(read_peer(&mut stream).unwrap(), msg);
                assert_eq!(read_peer(&mut stream).unwrap(), next);
                assert!(stream.is_empty());
                assert!(read_peer(&mut &buf[..end - 1]).is_err());
                buf[2 << 20] ^= 1;
                assert!(read_peer(&mut &buf[..]).is_err());
            }
        }
    }

    #[test]
    fn two_peer_frames_share_a_49_mib_entry() {
        let entry = Entry::new(3, 7, vec![17; 49 << 20]);
        let bytes = entry.payload.clone().unwrap();
        let msg = Message::Append { term: 5, prev_index: 6, prev_term: 2, entries: vec![entry], commit: 4, leader_last: 9, durable: 3, sent: Some(123) };
        for frame in [Frame::new(msg.clone()), Frame::new(msg)] {
            assert!(frame.rest.as_ref().is_some_and(|r| std::sync::Arc::ptr_eq(&r.0, &bytes)));
            assert_eq!(frame.head.len(), 1 + 6 * 8 + 4 + ENTRY_HEADER);
            assert_eq!(frame.len(), frame.head.len() + bytes.len() + 8);
        }
    }

    #[test]
    fn small_append_shares_the_payload_and_writes_the_same_bytes() {
        for sent in [None, Some(123)] {
            let e = Entry::new(3, 7, vec![17; 384]);
            let bytes = e.payload.clone().unwrap();
            let m = Message::Append { term: 5, prev_index: 6, prev_term: 2, entries: vec![e], commit: 4, leader_last: 9, durable: 3, sent };
            let frame = Frame::new(m.clone());
            let mut wire = Vec::new();
            frame.write(&mut wire).unwrap();
            assert_eq!(read_frame(&mut &wire[..]).unwrap(), encode_message(&m));
            assert!(frame.rest.as_ref().is_some_and(|r| std::sync::Arc::ptr_eq(&r.0, &bytes)));
        }
    }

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
            Message::CanLead { term: 5, last: 97, sent: 88 },
            Message::Ready { term: 5, last: 97, sent: 88 },
            Message::HandOver { term: 5, last: 97, target: 1 },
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
