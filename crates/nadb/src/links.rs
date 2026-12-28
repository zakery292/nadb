//! Links to the Peacekeeper that a client of the MySQL port has done with,
//! kept for the next one. Without them every login looked for the
//! Peacekeeper (a link to each node) and then opened one of its own: up to
//! four TLS handshakes and proofs beside the client's.
//!
//! A link goes back only when nothing of its client is left on it: no
//! transaction, no named lock, every statement answered (main.rs, `SqlConn`).
//! What else a node keeps by link has to be on that list. (Not on it, as each
//! statement brings them: whose it is, roles, tokens and what they say, the
//! token of temporary tables, settings, and what KILL names it by.)

use std::io::BufReader;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nadb_core::NodeId;

use crate::cluster::Member;
use crate::tls::Stream;

pub type Link = (Stream, BufReader<Stream>);

const MOST: usize = 32;
const KEEP: Duration = Duration::from_secs(30);

/// The Peacekeeper as this node knows it: its id + 1, 0 for none.
static LEADER: AtomicU64 = AtomicU64::new(0);
/// Since when, to what address; the last one in is the first one out.
static IDLE: Mutex<Vec<(Instant, String, Link)>> = Mutex::new(Vec::new());

/// From the event loop, every turn.
pub fn leads(id: Option<NodeId>) {
    LEADER.store(id.map_or(0, |i| u64::from(i) + 1), Ordering::Relaxed);
}

/// `LEADER` as it is now, to ask `moved` with later.
pub fn seen() -> u64 {
    LEADER.load(Ordering::Relaxed)
}

/// Does another node lead now than `at`, where a link opened at `seen` goes?
/// (Only once this node heard of a change since: a link can go to a
/// Peacekeeper that this node does not know of yet.)
pub fn moved(members: &[Member], at: &str, seen: u64) -> bool {
    let now = LEADER.load(Ordering::Relaxed);
    now != 0 && now != seen && members.iter().any(|m| u64::from(m.id) + 1 == now && m.client_addr() != at)
}

pub fn leader(members: &[Member]) -> Option<String> {
    let id = LEADER.load(Ordering::Relaxed);
    members.iter().find(|m| u64::from(m.id) + 1 == id).map(|m| m.client_addr())
}

fn idle() -> MutexGuard<'static, Vec<(Instant, String, Link)>> {
    IDLE.lock().unwrap_or_else(|p| p.into_inner())
}

/// (Links are closed when `out` goes, after the lock.)
fn keep_only(good: impl Fn(Instant, &str) -> bool) {
    let mut out = Vec::new();
    let mut i = idle();
    let mut n = 0;
    while n < i.len() {
        if good(i[n].0, &i[n].1) {
            n += 1;
        } else {
            out.push(i.remove(n));
        }
    }
    drop(i);
}

/// A link to the Peacekeeper of now, if one is left over.
pub fn take(members: &[Member]) -> Option<(String, Link)> {
    let to = leader(members)?;
    loop {
        let mut i = idle();
        let at = i.iter().rposition(|l| l.1 == to)?;
        let (since, addr, link) = i.remove(at);
        drop(i);
        if since.elapsed() < KEEP && !link.0.gone() {
            return Some((addr, link));
        }
    }
}

pub fn put(addr: String, link: Link) {
    // (Something unread: it belongs to nobody's next question.)
    if !link.1.buffer().is_empty() {
        return;
    }
    let mut i = idle();
    if i.len() < MOST {
        i.push((Instant::now(), addr, link));
    }
}

/// One of them did not work: neither will the others.
pub fn forget(addr: &str) {
    keep_only(|_, a| a != addr);
}

/// Close what nobody took, and links to a node that leads no more.
pub fn sweep(members: Vec<Member>) {
    let _ = crate::limits::thread("links", 128 << 10, move || loop {
        std::thread::sleep(Duration::from_secs(5));
        let to = leader(&members);
        keep_only(|since, a| since.elapsed() < KEEP && to.as_deref().is_none_or(|t| t == a));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;

    #[test]
    fn links_are_used_again_while_they_are_good() {
        let m = crate::cluster::parse("0=D@127.0.0.1:1:2,1=D@127.0.0.1:3:4").unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let ends = std::cell::RefCell::new(Vec::new());
        let link = || {
            let s = Stream::Plain(Arc::new(TcpStream::connect(l.local_addr().unwrap()).unwrap()));
            ends.borrow_mut().push(l.accept().unwrap().0);
            (s.clone(), BufReader::new(s))
        };
        let port = |l: &Link| l.0.sock().local_addr().unwrap().port();
        let (a, b, c) = (link(), link(), link());
        let (pa, pb) = (port(&a), port(&b));
        let (n0, n1) = (m[0].client_addr(), m[1].client_addr());
        put(n0.clone(), a);
        put(n0.clone(), b);
        put(n1, c);
        assert!(take(&m).is_none(), "nobody leads");
        leads(Some(0));
        let got = take(&m).unwrap();
        assert_eq!(port(&got.1), pb, "the last one first");
        put(got.0, got.1);
        ends.borrow_mut().remove(1); // the node closes b
        let got = take(&m).unwrap();
        assert_eq!(port(&got.1), pa);
        put(got.0, got.1);
        forget(&n0);
        assert!(take(&m).is_none());
        leads(Some(1));
        assert!(take(&m).is_some() && take(&m).is_none());
        let then = seen();
        assert!(!moved(&m, &n0, then), "no news since");
        leads(None);
        assert!(!moved(&m, &n0, then), "nobody else yet");
        leads(Some(0));
        assert!(moved(&m, &m[1].client_addr(), then) && !moved(&m, &n0, then));
        leads(Some(1));
        for _ in 0..MOST + 9 {
            put(n0.clone(), link());
        }
        assert_eq!(idle().len(), MOST);
        forget(&n0);
    }
}
