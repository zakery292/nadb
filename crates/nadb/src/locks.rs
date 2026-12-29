//! Named locks (MySQL's GET_LOCK). They live in the Peacekeeper's memory and
//! belong to a connection to it: they end when they are released, when that
//! connection closes, and when the node stops being the Peacekeeper (a term
//! later they are forgotten here, and a connection that held one is told and
//! closed, as it is when a MySQL server goes down).

use std::collections::HashMap;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    /// The term the locks were given in.
    term: u64,
    /// Name -> (connection, its MySQL id, how often it took the lock).
    held: HashMap<String, (u64, u64, u64)>,
    /// Connection -> the lock it waits for.
    waits: HashMap<u64, String>,
}

#[derive(Default)]
pub struct Locks {
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Debug, PartialEq)]
pub enum Got {
    Value(Option<u64>),
    /// Waiting would never end: the holder waits for this connection.
    Deadlock,
    /// This node is not (or no longer) the Peacekeeper of that term.
    NotLeader,
}

/// Names in one connection and in all (a lock is some 200 bytes).
const MOST: usize = 100_000;

impl Locks {
    /// `op` for connection `conn`, which holds locks since the term `since`
    /// (0: none). `term` tells the term this node leads in, 0 when it does
    /// not. A lock is waited for at most `wait`.
    pub fn run(&self, op: &str, name: &str, wait: Duration, conn: u64, id: u64, since: u64, term: &dyn Fn() -> u64) -> Got {
        let end = Instant::now() + wait;
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let now = term();
            if now == 0 || (since != 0 && since != now) {
                s.waits.remove(&conn);
                return Got::NotLeader;
            }
            if s.term != now {
                *s = State { term: now, ..State::default() };
            }
            let owner = s.held.get(name).copied();
            let value = match op {
                "get" => match owner {
                    Some((c, _, n)) if c == conn => {
                        s.held.insert(name.into(), (conn, id, n + 1));
                        Some(1)
                    }
                    None if s.held.len() < MOST => {
                        s.waits.remove(&conn);
                        s.held.insert(name.into(), (conn, id, 1));
                        Some(1)
                    }
                    _ => {
                        s.waits.insert(conn, name.into());
                        // Follow who waits for whom.
                        let mut at = owner.map(|o| o.0);
                        for _ in 0..=s.waits.len() {
                            at = at.and_then(|c| s.waits.get(&c)).and_then(|n| s.held.get(n)).map(|o| o.0);
                            if at == Some(conn) {
                                s.waits.remove(&conn);
                                return Got::Deadlock;
                            }
                        }
                        let left = end.saturating_duration_since(Instant::now());
                        if !left.is_zero() {
                            // (Looks again now and then: the term may be over.)
                            s = self.freed.wait_timeout(s, left.min(Duration::from_millis(100))).unwrap_or_else(|p| p.into_inner()).0;
                            continue;
                        }
                        s.waits.remove(&conn);
                        Some(0)
                    }
                },
                "release" => match owner {
                    Some((c, i, n)) if c == conn => {
                        if n > 1 {
                            s.held.insert(name.into(), (c, i, n - 1));
                        } else {
                            s.held.remove(name);
                            self.freed.notify_all();
                        }
                        Some(1)
                    }
                    Some(_) => Some(0),
                    None => None,
                },
                "all" => Some(self.drop_all(&mut s, conn)),
                "free" => Some(u64::from(owner.is_none())),
                _ => owner.map(|o| o.1),
            };
            return Got::Value(value);
        }
    }

    fn drop_all(&self, s: &mut State, conn: u64) -> u64 {
        let n = s.held.values().filter(|o| o.0 == conn).map(|o| o.2).sum();
        s.held.retain(|_, o| o.0 != conn);
        s.waits.remove(&conn);
        self.freed.notify_all();
        n
    }

    /// The connection is gone.
    pub fn end(&self, conn: u64) {
        self.drop_all(&mut self.state.lock().unwrap_or_else(|p| p.into_inner()), conn);
    }

    pub fn holds(&self, conn: u64) -> usize {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).held.values().filter(|o| o.0 == conn).count()
    }
}

/// Give a connection up when what was sent on it stays unacknowledged for so
/// long. (Else the kernel sends it again for a quarter of an hour, at longer
/// and longer intervals, also after the network is back.)
pub fn give_up_after(s: &std::net::TcpStream, wait: std::time::Duration) {
    #[cfg(target_os = "linux")]
    set(s, 6, 18, wait.as_millis() as i32); // TCP_USER_TIMEOUT
    #[cfg(not(target_os = "linux"))]
    let _ = (s, wait);
}

/// Close it when the other end's machine acknowledges nothing for so long,
/// also while nobody says anything: then it is asked every second.
pub fn answer_within(s: &std::net::TcpStream, wait: std::time::Duration) {
    #[cfg(target_os = "linux")]
    for (level, name, value) in [(1, 9, 1), (6, 4, 1), (6, 5, 1), (6, 6, wait.as_secs() as i32)] {
        set(s, level, name, value);
    }
    give_up_after(s, wait);
}

#[cfg(target_os = "linux")]
fn set(s: &std::net::TcpStream, level: i32, name: i32, value: i32) {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, value: *const i32, len: u32) -> i32;
    }
    // Safety: a plain call with a valid pointer to an i32.
    unsafe { setsockopt(s.as_raw_fd(), level, name, &value, 4) };
}

/// Notice within half a minute that the machine at the other end is gone (a
/// closed connection is noticed at once): its locks would stay for ever.
pub fn keepalive(s: &std::net::TcpStream) {
    #[cfg(target_os = "linux")]
    // SO_KEEPALIVE, TCP_KEEPIDLE, TCP_KEEPINTVL, TCP_KEEPCNT.
    for (level, name, value) in [(1, 9, 1), (6, 4, 10), (6, 5, 5), (6, 6, 3)] {
        set(s, level, name, value);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = s;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    #[test]
    fn locks_wait_nest_and_end() {
        let l = Locks::default();
        let term = AtomicU64::new(3);
        let go = |op: &str, name: &str, ms: u64, conn: u64| l.run(op, name, Duration::from_millis(ms), conn, conn + 100, 0, &|| term.load(SeqCst));
        let v = |n| Got::Value(Some(n));
        assert_eq!((go("get", "a", 0, 1), go("get", "a", 0, 1), go("get", "a", 5, 2)), (v(1), v(1), v(0)));
        assert_eq!((go("used", "a", 0, 2), go("free", "a", 0, 2), go("free", "b", 0, 2)), (v(101), v(0), v(1)));
        assert_eq!((go("release", "a", 0, 2), go("release", "b", 0, 2)), (v(0), Got::Value(None)));
        assert_eq!((go("release", "a", 0, 1), go("get", "a", 0, 2)), (v(1), v(0)), "taken twice, released once");
        // One that waits gets it as soon as it is free.
        std::thread::scope(|s| {
            let w = s.spawn(|| go("get", "a", 5000, 2));
            std::thread::sleep(Duration::from_millis(30));
            l.end(1);
            assert_eq!(w.join().unwrap(), v(1));
        });
        // 2 holds a, 1 holds b and waits for a: 2 may not wait for b.
        assert_eq!(go("get", "b", 0, 1), v(1));
        std::thread::scope(|s| {
            let w = s.spawn(|| go("get", "a", 5000, 1));
            std::thread::sleep(Duration::from_millis(30));
            assert_eq!(go("get", "b", 5000, 2), Got::Deadlock);
            assert_eq!(go("all", "", 0, 2), v(1));
            assert_eq!(w.join().unwrap(), v(1));
        });
        // Another term: nothing is held, and who held something is told.
        term.store(4, SeqCst);
        assert_eq!(l.run("release", "a", Duration::ZERO, 1, 101, 3, &|| 4), Got::NotLeader);
        assert_eq!(go("get", "a", 0, 7), v(1));
        term.store(0, SeqCst);
        assert_eq!(go("get", "a", 0, 7), Got::NotLeader);
    }
}

/// Sockets to shut once their check says so, looked at every 50 ms: the link
/// of a connection whose named locks ended (server), the client of a MySQL
/// connection whose link holding them is gone (port). A shut socket ends
/// the read waiting on it, also of an idle client (P505).
type Check = Box<dyn Fn() -> bool + Send>;
static WATCHED: std::sync::Mutex<Vec<(std::net::TcpStream, Check)>> = std::sync::Mutex::new(Vec::new());

pub fn watch(s: std::net::TcpStream, shut_when: Check) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    WATCHED.lock().unwrap_or_else(|p| p.into_inner()).push((s, shut_when));
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("lock-watch".into()).stack_size(64 << 10).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            WATCHED.lock().unwrap_or_else(|p| p.into_inner()).retain(|(s, shut)| {
                if shut() {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                    return false;
                }
                // (Ended otherwise: its peer is gone.)
                !hung_up(s)
            });
        });
    });
}

/// Has the other end closed it? (Without reading: poll for a hang-up.)
pub fn hung_up(s: &std::net::TcpStream) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        #[repr(C)]
        struct PollFd { fd: i32, events: i16, revents: i16 }
        extern "C" {
            fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32;
        }
        // POLLRDHUP | POLLHUP | POLLERR
        let mut p = PollFd { fd: s.as_raw_fd(), events: 0x2000, revents: 0 };
        // SAFETY: one valid pollfd, no wait.
        let n = unsafe { poll(&mut p, 1, 0) };
        n > 0 && p.revents & (0x2000 | 0x10 | 0x8) != 0
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = s;
        false
    }
}
