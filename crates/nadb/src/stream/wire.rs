//! Peer framing after the opt-in tag. Every fragment starts with its
//! kind and remaining payload length. Only the last can be short.
use super::*;
use std::io::{self, Read, Write, ErrorKind};

pub const BROKEN: &str = "Incomplete SELECT response";

fn header(kind: u8, left: usize) -> [u8; 5] {
    let mut h = [kind; 5];
    h[1..].copy_from_slice(&(left as u32).to_le_bytes());
    h
}

pub fn decode(mut take: impl FnMut(&mut [u8]) -> Result<(), &'static str>) -> Result<Option<Frame>, &'static str> {
    let mut h = [0; 5];
    take(&mut h)?;
    if h == header(b'H', 0) { return Ok(None); }
    let kind = h[0];
    let mut left = u32::from_le_bytes(h[1..].try_into().unwrap()) as usize;
    if !matches!(kind, b'F' | b'R' | b'E' | b'X') || left == 0 || left > crate::answer::budget() {
        return Err(BROKEN);
    }
    let mut f = Frame::new(kind, left).map_err(|_| LARGE)?;
    while left > 0 {
        let n = left.min(BATCH);
        let offset = f.bytes.len();
        f.bytes.resize(offset + n, 0);
        take(&mut f.bytes[offset..])?;
        left -= n;
        if left > 0 {
            take(&mut h)?;
            if h != header(kind, left) { return Err(BROKEN); }
        }
    }
    Ok(Some(f))
}

/// Called only by the ordered client writer. A partially sent frame
/// cannot be followed by an error. Closing the link aborts both ends.
pub fn forward(w: &mut crate::sysinfo::Routed<crate::tls::Stream>, input: Input) -> io::Result<()> {
    let old = w.0.sock().write_timeout()?;
    w.0.sock().set_write_timeout(Some(POLL))?;
    let result = pump(w, &input);
    w.0.sock().set_write_timeout(old)?;
    result
}

fn pump(w: &mut crate::sysinfo::Routed<crate::tls::Stream>, input: &Input) -> io::Result<()> {
    use mpsc::RecvTimeoutError;
    let mut beat = Instant::now();
    loop {
        let f = match input.next(POLL) {
            Ok(f) => f,
            Err(RecvTimeoutError::Timeout) if input.control.waiting().is_ok() => {
                if beat.elapsed() >= Duration::from_secs(1) {
                    w.write_all(&header(b'H', 0))?;
                    beat = Instant::now();
                }
                continue;
            }
            Err(_) if input.control.waiting().is_err() => Frame::text(b'X', failure(&input.control)).map_err(io::Error::other)?,
            Err(_) => return Err(io::Error::other(BROKEN)),
        };
        let ready = boot_us();
        let mut left = f.bytes.len();
        let mut wrote = false;
        let mut last = Instant::now();
        for chunk in f.bytes.chunks(BATCH) {
            let h = header(f.kind, left);
            for mut bytes in [&h[..], chunk] {
                while !bytes.is_empty() {
                    // Only locally generated interruption errors are
                    // independent of the data at this snapshot.
                    if let Err(e) = input.control.release(ready) {
                        if wrote { return Err(io::Error::other(e)); }
                        let msg = failure(&input.control);
                        input.interrupted();
                        w.write_all(&header(b'X', msg.len()))?;
                        w.write_all(msg.as_bytes())?;
                        return w.flush();
                    }
                    let write = w.0.write_checked(bytes, || {
                        if last.elapsed() >= Duration::from_secs(60) { return Err(ErrorKind::TimedOut.into()); }
                        input.control.release(ready).map_err(io::Error::other)
                    });
                    match write {
                        Ok(0) => return Err(ErrorKind::WriteZero.into()),
                        Ok(n) => {
                            w.count(n);
                            wrote = true;
                            bytes = &bytes[n..];
                            last = Instant::now();
                        }
                        Err(e) if matches!(w.0, crate::tls::Stream::Plain(_)) && last.elapsed() < Duration::from_secs(60)
                            && matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            left -= chunk.len();
        }
        w.flush()?;
        if matches!(f.kind, b'E' | b'X') { return Ok(()); }
        beat = Instant::now();
    }
}

fn failure(control: &Control) -> String {
    let reason = control.check().err().unwrap_or(LOST);
    let code = match reason {
        DISK => 1021,
        cpu::STOPPED => 1317,
        cpu::TIMED_OUT => 3024,
        _ => 1105,
    };
    format!(r#"{{"ok":false,"error":"statement","code":{code},"detail":"{reason}"}}"#)
}

impl crate::SqlConn {
    pub fn receive_frame(&mut self) -> Result<Frame, &'static str> {
        loop {
            let f = decode(|mut dest| {
                while !dest.is_empty() {
                    if crate::mysql::LED.quiet() >= self.quiet_limit { return Err(LOST); }
                    let (_, r) = self.conn.as_mut().ok_or(BROKEN)?;
                    match r.read(dest) {
                        Ok(0) => return Err(BROKEN),
                        Ok(n) => dest = &mut dest[n..],
                        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                            // (Only once nothing comes: what the old Peacekeeper
                            // sent, it proved as it sent it.)
                            if self.moved() { return Err(LOST); }
                            if self.client.as_ref().is_some_and(|c| c.gone()) { return Err(BROKEN); }
                        }
                        Err(_) => return Err(BROKEN),
                    }
                }
                Ok(())
            })?;
            if let Some(f) = f { return Ok(f); }
            // (A beat: no row yet.)
            if self.moved() { return Err(LOST); }
            if self.client.as_ref().is_some_and(|c| c.gone()) { return Err(BROKEN); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(mut bytes: &[u8]) -> Result<Option<Frame>, &'static str> {
        decode(|buf| bytes.read_exact(buf).map_err(|_| BROKEN))
    }

    #[test]
    fn missing_fragment_bad_length_and_missing_end_cannot_complete() {
        assert!(read(&[]).is_err());
        assert!(read(&header(b'R', 0)).is_err());
        assert!(read(&header(b'R', usize::MAX)).is_err());
        assert!(read(&header(b'H', 0)).unwrap().is_none());
        let mut bytes = header(b'R', BATCH + 2).to_vec();
        bytes.resize(BATCH + 5, 1);
        assert!(read(&bytes).is_err());
        bytes.extend(header(b'E', 2));
        bytes.extend([2,3]);
        assert!(read(&bytes).is_err());
        bytes[BATCH + 5] = b'R';
        let frame = read(&bytes).unwrap().unwrap();
        assert_eq!(&frame.bytes[BATCH..], &[2,3]);
    }

    /// A read failed at a planned hand-over though its answer was here: this
    /// node had just heard of the new Peacekeeper (1 run of 10 under load).
    #[test]
    fn an_answer_that_has_come_outlives_the_change_of_peacekeeper() {
        let member = |id, client_port| crate::cluster::Member { id, kind: nadb_core::NodeKind::Data, host: "127.0.0.1".into(), peer_port: 1, client_port };
        let at = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let old = member(0, at.local_addr().unwrap().port());
        let here = std::net::TcpStream::connect(old.client_addr()).unwrap();
        here.set_read_timeout(Some(POLL)).unwrap();
        let (mut there, _) = at.accept().unwrap();
        let s = crate::tls::Stream::Plain(Arc::new(here));
        let mut c = crate::SqlConn::of_node(vec![old, member(1, 2)], 2);
        (c.at, c.quiet_limit) = (c.members[0].client_addr(), Duration::MAX);
        c.conn = Some((s.clone(), io::BufReader::new(s)));
        there.write_all(&header(b'E', 2)).unwrap();
        there.write_all(b"ok").unwrap();
        crate::links::leads(Some(1));
        assert!(c.moved());
        assert_eq!(c.receive_frame().map(|f| f.bytes), Ok(b"ok".to_vec()));
        // Nothing more comes from there: no wait for it, nor for beats.
        assert_eq!(c.receive_frame().map(|f| f.bytes), Err(LOST));
        there.write_all(&header(b'H', 0)).unwrap();
        assert_eq!(c.receive_frame().map(|f| f.bytes), Err(LOST));
        crate::links::leads(None);
    }
}
