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

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufReader;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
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

// ---------- the other end: links that other nodes have to this one ----------

/// By the node that proved to be there (only with a cluster key).
static FROM: Mutex<BTreeMap<NodeId, Vec<Weak<TcpStream>>>> = Mutex::new(BTreeMap::new());

/// Silent for so long, a node has lost what its clients left open here.
const SILENT: u64 = 5_000;

/// Nodes silent now. A link that one of them made after its others were cut
/// works: only this node does not hear it (a cut in one direction). Should
/// the rest go too, nothing tells it, so such links have to answer for
/// themselves (found by Jepsen's faults: rows were locked for 50 s again).
static DEAF: Mutex<BTreeSet<NodeId>> = Mutex::new(BTreeSet::new());

/// (After the link's other settings: this one's are stricter.)
pub fn came_from(id: NodeId, s: &Arc<TcpStream>) {
    remember(id, s);
    // (Asked after it is in the list: `cut` has it, or this sees the node.)
    if DEAF.lock().unwrap_or_else(|p| p.into_inner()).contains(&id) {
        crate::locks::answer_within(s, Duration::from_millis(SILENT));
    }
}

fn remember(id: NodeId, s: &Arc<TcpStream>) {
    let mut f = FROM.lock().unwrap_or_else(|p| p.into_inner());
    let of = f.entry(id).or_default();
    if of.len() == of.capacity() {
        of.retain(|s| s.strong_count() > 0);
    }
    of.push(Arc::downgrade(s));
}

/// Close the links of node `id`: as if it had died, its clients' open
/// transactions are rolled back and their locks given back.
fn cut(id: NodeId) -> usize {
    let of = FROM.lock().unwrap_or_else(|p| p.into_inner()).remove(&id).unwrap_or_default();
    of.iter().filter_map(Weak::upgrade).filter(|s| s.shutdown(std::net::Shutdown::Both).is_ok()).count()
}

/// Which nodes have just been silent for `SILENT`: each once until it is
/// heard again (a link made after that works, whatever its peer port does).
#[derive(Default)]
struct Silence {
    looked: u64,
    /// From when on silence counts: since it leads (only a Peacekeeper is
    /// answered all the time), and since it last stood still itself.
    since: u64,
    told: BTreeSet<NodeId>,
}

impl Silence {
    fn look(&mut self, now: u64, leads: bool, heard: &[(NodeId, u64)]) -> Vec<NodeId> {
        if !leads || now > self.looked + 2_000 {
            self.since = now;
        }
        self.looked = now;
        heard.iter().filter(|&&(id, at)| {
            let silent = now > at.max(self.since) + SILENT;
            if !silent {
                self.told.remove(&id);
            }
            silent && self.told.insert(id)
        }).map(|h| h.0).collect()
    }
}

/// A node that is cut off, or whose process stands still, closes nothing:
/// rows that its clients had locked stayed locked for a minute and more
/// (TCP's keepalive does not count while an answer is unacknowledged, and a
/// frozen process has a kernel that answers it).
pub fn watch(me: NodeId, now: impl Fn() -> u64 + Send + 'static, heard: impl Fn() -> Vec<(NodeId, u64)> + Send + 'static) {
    let _ = nadb_store::threads::detached(std::thread::Builder::new().name("silence".into()).stack_size(256 << 10), move || {
        let mut s = Silence::default();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let new = s.look(now(), seen() == u64::from(me) + 1, &heard());
            DEAF.lock().unwrap_or_else(|p| p.into_inner()).clone_from(&s.told);
            for id in new {
                let n = cut(id);
                if n > 0 {
                    eprintln!("nadb: nothing heard of node {} for {} s: closing its {} links; what its clients left open here is rolled back", id, SILENT / 1000, n);
                }
            }
        }
    });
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
    fn a_silent_node_is_told_once() {
        let mut s = Silence::default();
        let mut at = |now, leads, heard: u64| s.look(now, leads, &[(1, heard), (2, now)]);
        for now in (500..9_000).step_by(500) {
            assert!(at(now, false, 100).is_empty(), "followers do not talk to each other");
        }
        for now in (9_000..13_600).step_by(500) {
            assert!(at(now, true, 100).is_empty(), "it leads only since 8.5 s");
        }
        assert_eq!(at(14_000, true, 100), [1]);
        assert!(at(14_500, true, 100).is_empty(), "once");
        assert!(at(15_000, true, 14_900).is_empty());
        for now in (15_500..20_000).step_by(500) {
            assert!(at(now, true, 14_900).is_empty());
        }
        assert_eq!(at(20_000, true, 14_900), [1], "again after it was heard");
        assert!(at(20_500, true, 20_400).is_empty());
        // This node itself stood still for a minute.
        assert!(at(80_000, true, 20_400).is_empty());
        assert!(at(80_500, true, 80_100).is_empty());
    }

    #[test]
    fn its_links_are_closed_and_no_others() {
        use std::io::Read;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = |id| {
            let there = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let here = Arc::new(l.accept().unwrap().0);
            came_from(id, &here);
            (there, here)
        };
        let (mut a, b, gone) = (link(901), link(902), link(901));
        drop(gone);
        assert_eq!(cut(901), 1);
        assert_eq!(a.0.read(&mut [0; 9]).unwrap(), 0);
        b.0.set_nonblocking(true).unwrap();
        assert!((&b.0).read(&mut [0; 9]).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock));
        assert_eq!(cut(901), 0);
    }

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
