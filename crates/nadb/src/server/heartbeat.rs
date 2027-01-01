//! Use the other direction of an established peer connection for a real
//! heartbeat while a large frame occupies the regular writer and reader.
//! Neither the transport nor a partial frame can produce an acknowledgement.

use super::*;
use nadb_core::{FEATURE_RETURN_HEARTBEAT, MARK};
use std::net::{Shutdown, TcpStream};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Pair {
    pub(super) incoming: u64,
    outgoing: u64,
}

impl Pair {
    fn live(self) -> bool {
        self.incoming != 0 && self.outgoing != 0
    }
}

struct Beat {
    pair: Pair,
    msg: Message,
}

struct Bulk {
    term: Term,
    through: Index,
    start: Instant,
}

#[derive(Default)]
struct Links {
    pair: Pair,
    since: u64,
    writer: Option<SyncSender<Beat>>,
    socket: Option<Arc<TcpStream>>,
    announced: Option<Term>,
    // Highest time seen on the regular link or accepted on the return
    // path. The first Append of a term must use the regular link.
    anchor: Option<(Term, u64)>,
    bulk: Option<Bulk>,
}

impl Links {
    fn replace(&mut self, pair: Pair, since: u64) {
        self.pair = pair;
        self.since = since;
        self.announced = None;
        self.anchor = None;
        self.bulk = None;
    }

    fn observe(&mut self, link: u64, msg: &Message) {
        if link != self.pair.incoming || !self.pair.live() {
            return;
        }
        match msg {
            Message::AppendResp { term, success: true, received, rejected, echo, .. } => {
                if rejected & (MARK | FEATURE_RETURN_HEARTBEAT) != MARK | FEATURE_RETURN_HEARTBEAT {
                    self.announced = None;
                } else if echo.is_some_and(|t| t > self.since) {
                    // Even a reply queued across a reconnect must prove
                    // that it saw an Append sent after both links opened.
                    self.announced = Some(*term);
                }
                if self.bulk.as_ref().is_some_and(|b| b.term == *term && *received >= b.through) {
                    self.bulk = None;
                }
            }
            Message::Append { term, sent: Some(t), .. } => {
                self.anchor = self.anchor.max(Some((*term, *t)));
            }
            _ => {}
        }
    }

    fn accepts(&mut self, pair: Pair, leader: Option<NodeId>, from: NodeId, term: Term, msg: &Message) -> bool {
        let Message::Append { term: t, entries, sent: Some(sent), .. } = msg else { return false };
        if pair != self.pair || !pair.live() || leader != Some(from) || *t != term || !entries.is_empty()
            || !self.anchor.is_some_and(|(a, s)| a == term && *sent > s)
        {
            return false;
        }
        self.anchor = Some((term, *sent));
        true
    }

    fn eligible(&self, pair: Pair, term: Term) -> bool {
        self.pair == pair && pair.live() && self.announced == Some(term)
            && self.bulk.as_ref().is_some_and(|b| b.term == term && b.start.elapsed() < PEER_GONE)
    }

    fn expire(&mut self, now: Instant) -> Option<Arc<TcpStream>> {
        // A heartbeat never resets this deadline. Closing the data socket
        // forces a reconnect and the usual prefix probe and retransmission.
        if self.bulk.as_ref().is_some_and(|b| now.duration_since(b.start) >= PEER_GONE) {
            self.replace(Pair { outgoing: 0, ..self.pair }, 0);
            self.socket.take()
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(super) struct Route(Mutex<Links>);

impl Route {
    pub(super) fn current(&self, link: u64) -> bool {
        self.0.lock().unwrap().pair.incoming == link
    }

    pub(super) fn observe(&self, link: u64, msg: &Message) {
        self.0.lock().unwrap().observe(link, msg);
    }

    pub(super) fn accepts(&self, pair: Pair, from: NodeId, node: &Node, msg: &Message) -> bool {
        node.role() == Role::Follower && !node.is_recovering()
            && self.0.lock().unwrap().accepts(pair, node.leader_hint(), from, node.term(), msg)
    }

    pub(super) fn begin(&self, term: Term, through: Index) {
        let mut links = self.0.lock().unwrap();
        if links.announced == Some(term) && links.bulk.is_none() {
            links.bulk = Some(Bulk { term, through, start: Instant::now() });
        }
    }

    pub(super) fn send(&self, msg: Message) {
        let links = self.0.lock().unwrap();
        if links.eligible(links.pair, msg.term()) {
            if let Some(tx) = &links.writer {
                let _ = tx.try_send(Beat { pair: links.pair, msg });
            }
        }
    }

    pub(super) fn expire(&self, now: Instant) {
        let socket = self.0.lock().unwrap().expire(now);
        if let Some(socket) = socket {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

// An old reader or writer exiting cannot take a newer connection down.
pub(super) struct Guard {
    route: Arc<Route>,
    id: u64,
    outbound: Option<Arc<TcpStream>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut links = self.route.0.lock().unwrap();
        let mut pair = links.pair;
        if let Some(socket) = &self.outbound {
            if pair.outgoing == self.id {
                pair.outgoing = 0;
                links.socket = None;
                links.replace(pair, 0);
            }
            drop(links);
            let _ = socket.shutdown(Shutdown::Both);
        } else if pair.incoming == self.id {
            pair.incoming = 0;
            links.writer = None;
            links.replace(pair, 0);
        }
    }
}

pub(super) fn incoming(stream: Stream, from: NodeId, id: u64, keep: &Arc<Keepalive>) -> Guard {
    let route = keep.routes[&from].clone();
    let (tx, rx) = mpsc::sync_channel::<Beat>(1);
    {
        let mut links = route.0.lock().unwrap();
        let pair = Pair { incoming: id, ..links.pair };
        links.replace(pair, boot_us().saturating_sub(keep.origin));
        links.writer = Some(tx);
    }
    let (keep, path) = (keep.clone(), route.clone());
    let spawn = nadb_store::threads::detached(thread::Builder::new().name("heartbeat-write".into()).stack_size(SMALL_STACK), move || {
        let _ = stream.sock().set_write_timeout(Some(PEER_GONE));
        let mut out = Counted(stream, &SENT_PEERS);
        while let Ok(Beat { pair, msg }) = rx.recv() {
            let term = msg.term();
            if keep.leader_term.load(Ordering::Acquire) != term || keep.streams.heard.load(Ordering::Acquire) > term
                || !path.0.lock().unwrap().eligible(pair, term)
            {
                continue;
            }
            if Frame::new(msg).write(&mut out).is_err() || out.flush().is_err() {
                break;
            }
        }
    });
    if let Err(e) = spawn {
        no_thread("heartbeat-write", &e);
    }
    Guard { route, id, outbound: None }
}

pub(super) fn outgoing(stream: &Stream, from: NodeId, keep: &Arc<Keepalive>, ev: &SyncSender<PeerEvent>, wake: &SyncSender<Ev>) -> Guard {
    static IDS: AtomicU64 = AtomicU64::new(1);
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    let route = keep.routes[&from].clone();
    let socket = stream.tcp().clone();
    {
        let mut links = route.0.lock().unwrap();
        let pair = Pair { outgoing: id, ..links.pair };
        links.replace(pair, boot_us().saturating_sub(keep.origin));
        links.socket = Some(socket.clone());
    }
    let (keep, path, ev, wake, mut r) = (keep.clone(), route.clone(), ev.clone(), wake.clone(), stream.clone());
    let spawn = nadb_store::threads::detached(thread::Builder::new().name("heartbeat-read".into()).stack_size(SMALL_STACK), move || {
        loop {
            // Bind both generations across the blocking read and again
            // when the loop takes the event. A first beat spanning a
            // connect is deliberately lost.
            let pair = path.0.lock().unwrap().pair;
            if pair.outgoing != id {
                break;
            }
            let Ok(buf) = crate::codec::read_frame_max(&mut r, 61) else { break };
            if buf.len() != 61 || buf[0] != 3 || buf[49..53] != [0; 4] {
                break;
            }
            let Ok(msg) = crate::codec::decode_frame(buf) else { break };
            if !pair.live() || path.0.lock().unwrap().pair != pair {
                continue;
            }
            if ev.try_send(PeerEvent::ReturnHeartbeat { from, pair, msg }).is_ok() && keep.asleep.swap(false, Ordering::SeqCst) {
                let _ = wake.try_send(Ev::Wake);
            }
        }
    });
    if let Err(e) = spawn {
        no_thread("heartbeat-read", &e);
    }
    Guard { route, id, outbound: Some(socket) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn append(term: Term, sent: u64) -> Message {
        Message::Append {
            term, prev_index: 9, prev_term: 2, entries: vec![],
            commit: 8, leader_last: 10, durable: 7, sent: Some(sent),
        }
    }

    fn answer(term: Term, echo: u64, received: Index) -> Message {
        Message::AppendResp {
            term, success: true, received, flushed: 7, rejected: nadb_core::mark(300_000), echo: Some(echo),
        }
    }

    #[test]
    fn replacing_either_link_or_changing_terms_invalidates_queued_heartbeats() {
        let first = Pair { incoming: 1, outgoing: 2 };
        for newer in [Pair { incoming: 3, ..first }, Pair { outgoing: 4, ..first }] {
            let mut state = Links::default();
            state.replace(first, 10);
            state.observe(1, &answer(5, 11, 9));
            state.observe(1, &append(5, 12));
            state.bulk = Some(Bulk { term: 5, through: 10, start: Instant::now() });
            assert!(state.eligible(first, 5));
            assert!(!state.eligible(first, 4));
            assert!(!state.accepts(first, None, 1, 5, &append(5, 13)));
            assert!(!state.accepts(first, Some(1), 2, 5, &append(5, 13)));
            assert!(!state.accepts(first, Some(1), 1, 6, &append(5, 13)));
            assert!(!state.accepts(first, Some(1), 1, 5, &append(6, 13)));
            assert!(state.accepts(first, Some(1), 1, 5, &append(5, 13)));
            assert!(!state.accepts(first, Some(1), 1, 5, &append(5, 13)));
            state.replace(newer, 24);
            assert!(!state.eligible(first, 5));
            assert!(!state.accepts(newer, Some(1), 1, 5, &append(5, 26)));
            state.observe(newer.incoming, &answer(5, 23, 9));
            assert_eq!(state.announced, None);
            state.observe(newer.incoming, &answer(5, 25, 9));
            state.observe(newer.incoming, &append(5, 26));
            state.bulk = Some(Bulk { term: 5, through: 10, start: Instant::now() });
            assert!(!state.eligible(first, 5));
            assert!(state.eligible(newer, 5));
            assert!(!state.accepts(first, Some(1), 1, 5, &append(5, 27)));
            assert!(state.accepts(newer, Some(1), 1, 5, &append(5, 27)));
        }
    }

    #[test]
    fn only_the_data_answer_stops_the_deadline() {
        let pair = Pair { incoming: 11, outgoing: 12 };
        for received in [9, 10] {
            let mut links = Links::default();
            links.replace(pair, 5);
            let start = Instant::now();
            links.bulk = Some(Bulk { term: 3, through: 10, start });
            for sent in 6..100 {
                links.observe(11, &answer(3, sent, 9));
            }
            assert!(links.eligible(pair, 3));
            links.observe(11, &answer(2, 100, 10));
            links.observe(10, &answer(3, 101, 10));
            assert!(links.bulk.is_some());
            links.observe(11, &answer(3, 102, received));
            links.expire(start + PEER_GONE);
            assert_eq!(links.pair.live(), received == 10);
            assert!(links.bulk.is_none());
        }
    }
}
