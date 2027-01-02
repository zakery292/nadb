//! The short way of a message to another node: the main loop gives it to the
//! socket itself, where nothing is before it. To hand it to the sending thread
//! takes a wake-up, which is most of the time a small write is on its way.
//!
//! The loop never waits here. The lock is tried only, and the socket is asked
//! to take what it has room for at once (MSG_DONTWAIT). What it does not take
//! goes to the sending thread, and so does everything after it until that
//! thread is done: the order is that of one queue.

use super::{Frame, Outgoing, Stream};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Instant;

/// A longer message is copied by the sending thread, not by the loop.
const SMALL: usize = 16 << 10;
/// As the term of a message that is none: see what the socket has not taken.
pub(super) const REST: u64 = u64::MAX;

#[derive(Default)]
pub(super) struct Open {
    /// Set while the link is up. (One with TLS is not: its records are made
    /// under locks that a reader holds as well.)
    pub sock: Option<Stream>,
    /// What the socket did not take of the last message the loop gave it.
    pub rest: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Way {
    open: Mutex<Open>,
    /// Messages given to the sending thread and not written yet.
    pub queued: AtomicUsize,
}

impl Way {
    /// The sending thread holds it while it writes.
    pub fn hold(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Did the socket take it? Else it goes to the thread. (`Some(false)`: in
    /// part, the thread has to be told.)
    fn take(&self, f: &Frame) -> Option<bool> {
        if self.queued.load(Ordering::Acquire) != 0 || f.len() > SMALL {
            return None;
        }
        let mut open = match self.open.try_lock() {
            Ok(o) => o,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        let Open { sock: Some(Stream::Plain(s)), rest } = &mut *open else { return None };
        if !rest.is_empty() {
            return None;
        }
        let mut b = Vec::with_capacity(f.len() + 4);
        f.write(&mut b).ok()?;
        let n = offer(s.as_raw_fd(), &b)?;
        crate::sysinfo::SENT_PEERS.fetch_add(n as u64, Ordering::Relaxed);
        rest.extend_from_slice(&b[n..]);
        Some(rest.is_empty())
    }
}

/// The bytes the socket takes at once. None: not one, or it is broken, which the
/// sending thread finds out.
fn offer(fd: i32, b: &[u8]) -> Option<usize> {
    extern "C" {
        fn send(fd: i32, b: *const u8, n: usize, flags: i32) -> isize;
    }
    const DONTWAIT: i32 = 0x40;
    const NOSIGNAL: i32 = 0x4000;
    // SAFETY: `b` is valid for its length, and the caller holds the socket.
    let n = unsafe { send(fd, b.as_ptr(), b.len(), DONTWAIT | NOSIGNAL) };
    usize::try_from(n).ok().filter(|n| *n > 0)
}

/// The link is at its end.
pub(super) struct Closed<'a>(pub &'a Way);
impl Drop for Closed<'_> {
    fn drop(&mut self) {
        *self.0.hold() = Open::default();
    }
}

/// So many messages of the queue are written, or lost with the link.
pub(super) struct Done<'a>(pub &'a Way, pub usize);
impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.queued.fetch_sub(self.1, Ordering::AcqRel);
    }
}

/// Another node, as the loop sees it.
pub(super) struct Peer {
    pub tx: SyncSender<Outgoing>,
    pub way: Arc<Way>,
}

impl Peer {
    /// False: the queue is full or the thread is gone. The protocol retries.
    /// `alone`: no other write waits. With more of them the thread puts many
    /// messages into one call, which costs the loop less than a call for each.
    pub fn send(&self, f: Frame, heartbeat: u64, alone: bool) -> bool {
        // (The thread keeps the last heartbeat, to repeat it.)
        let (f, hb) = match if heartbeat == 0 && alone { self.way.take(&f) } else { None } {
            Some(true) => return true,
            Some(false) => (Frame::none(), REST),
            None => (f, heartbeat),
        };
        self.way.queued.fetch_add(1, Ordering::AcqRel);
        let is = self.tx.try_send((Instant::now(), f, hb)).is_ok();
        if !is {
            self.way.queued.fetch_sub(1, Ordering::AcqRel);
        }
        is
    }
}
