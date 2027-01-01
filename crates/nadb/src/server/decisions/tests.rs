//! Exercise the actual answer queues, with the network, clock, store and
//! SQL executor replaced by events. The client sees only a channel or a
//! dispatched view. Our history contains no production queue state.
//!
//! From docs/16 §§1,4,5:
//! * A view must include all writes already reported to the client.
//! * A live lease covers the view. Otherwise a majority must answer a
//!   question sent since this read in this term, and the view must include
//!   that round's commit. An already computed result needs the proof only.
//! * A request ends once. Without proof it can time out or be redirected.
//! * A write waits for publication. Losing office while waiting makes its
//!   outcome uncertain. A definite failure would invite a duplicate retry.

use super::*;
use crate::answer::{channel, Answer};
use Event::*;

const START: u64 = 5_000_000;
const EXPIRES: u64 = START + 150_000; // 50% of the peer's 300 ms promise
const LIMIT: u64 = 3_000_000;
const REQ: u64 = 17;

type Inbox = Receiver<Answer>;

// Real core snapshots for the lease check after the view and at the answer
// gate. One peer votes and echoes our no-op, with or without a promise.
fn leader(term: Term, promise: u64) -> Node {
    let members = (0..3).map(|id| (id, NodeKind::Data)).collect();
    let hard = HardState { term: term - 1, voted_for: None };
    let mut n = Node::restore_clean(0, members, Config::default(), 0, 5, hard, (0, 0), vec![]);
    let mut work = VecDeque::from(n.step(START, Input::Tick));
    while let Some(out) = work.pop_front() {
        let input = match out {
            Output::Send { to: 1, msg: Message::PreVote { term, .. } } =>
                Input::Receive { from: 1, msg: Message::PreVoteResp { term, granted: true, current: term - 1 } },
            Output::Send { to: 1, msg: Message::RequestVote { term, .. } } =>
                Input::Receive { from: 1, msg: Message::Vote { term, granted: true } },
            Output::Flush { seq } => Input::FlushDone { seq },
            _ => continue,
        };
        work.extend(n.step(START, input));
    }
    assert_eq!((n.role(), n.term()), (Role::Leader, term));
    n.step(START, Input::Receive { from: 1, msg: Message::AppendResp {
        term, success: true, received: 1, flushed: 1, rejected: nadb_core::mark(promise), echo: Some(START),
    } });
    assert_eq!(n.commit_index(), 1);
    n
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Sql, Console, Worked, Ask, Echo, Win, Lose, Expire, Change, Commit, Apply, Ack, Reject, Deadline,
}

const EVENTS: [Event; 14] = [
    Sql, Console, Worked, Ask, Echo, Win, Lose, Expire, Change, Commit, Apply, Ack, Reject, Deadline,
];

// One proposed SQL write at index 2. Its commit, publication and the
// core's Ack are separate. This state generates the legal input orders.
#[derive(Clone, Copy)]
struct History {
    t: u64,
    term: Term,
    promised: bool,
    sent: Option<u64>,
    certified: Option<(u64, Index)>,
    commit: Index,
    applied: Index,
    ack: bool,
    refused: bool,
}

const INITIAL: History = History {
    t: START, term: 1, promised: false, sent: None, certified: None,
    commit: 1, applied: 1, ack: false, refused: false,
};

impl History {
    fn lease(self) -> bool { self.promised && self.t < EXPIRES }

    fn confirmed(self) -> bool { self.ack && self.applied == 2 && !self.refused }

    fn step(mut self, e: Event) -> Option<Self> {
        let lease = self.lease();
        self.t += 1;
        match e {
            // A new SQL turn starts with the catalog ready. Exercise
            // withholding it during publication on subsequent turns.
            Sql | Worked if self.commit == self.applied => {}
            Console if !lease => {} // only reads that enter the held queue
            Ask => {}
            Echo => self.certified = Some((self.sent.take()?, self.commit)),
            Win if !lease && self.t < EXPIRES => self.promised = true,
            Lose if lease => self.promised = false,
            Expire if lease => self.t = EXPIRES,
            Change if self.term == 1 => {
                self.term = 2;
                self.promised = false;
                self.sent = None;
                self.certified = None;
                self.refused = !self.confirmed();
            }
            Commit if self.commit == 1 && !self.refused => self.commit = 2,
            Apply if self.commit > self.applied => self.applied = 2,
            Ack if self.commit == 2 && !self.ack && !self.refused => self.ack = true,
            Reject if self.commit == 1 && !self.refused => self.refused = true,
            Deadline => self.t += LIMIT - 1, // equality now, late on the next tick
            _ => return None,
        }
        // Each arrival includes a request for proof. Ask alone represents
        // another reader (e.g. a stream). Share until the next heartbeat.
        if e == Ask || (matches!(e, Sql | Console | Worked) && !self.lease()) {
            if self.sent.is_none_or(|s| self.t - s >= 60_000) {
                self.sent = Some(self.t);
            }
        }
        Some(self)
    }
}

struct Client {
    kind: Event,
    came: u64,
    need: Index,
    inbox: Inbox,
    done: bool,
}

impl Client {
    fn check(&mut self, h: History, event: Event, trace: &[Event]) -> u64 {
        let answer = self.inbox.try_recv().ok();
        if self.done {
            assert!(answer.is_none(), "answered twice {trace:?}");
            return 0;
        }
        // Compare client times to the last majority's question. Do not
        // inspect the queue's turn, confirmation, or remembered term.
        let round = h.certified.is_some_and(|(sent, c)| sent >= self.came
            && (self.kind == Worked || h.applied >= c));
        let lease = self.kind != Console && h.lease();
        let ready = (lease || round) && (self.kind != Sql || h.applied == h.commit);
        let late = h.t - self.came > LIMIT;
        let mut timeouts = 0;
        if event == Change {
            assert!(answer.is_some_and(|a| a.as_str().contains("\"not_leader\"")), "lost office {trace:?}");
        } else if let Some(answer) = answer {
            if answer.as_str().contains("\"timeout\"") {
                assert!(late && !ready, "unwarranted timeout {trace:?}");
                timeouts = 1;
            } else {
                assert!(ready, "no valid proof for {:?} at {} {trace:?}", self.kind, self.came);
                let at: Index = answer.as_str().parse().unwrap();
                assert!(at >= self.need, "old answer {at} < {} {trace:?}", self.need);
            }
        } else {
            assert!(!ready, "held a proven {:?} {trace:?}", self.kind);
            assert!(!late || self.kind == Sql && h.commit > h.applied, "no end {trace:?}");
            return 0;
        }
        self.done = true;
        assert!(self.inbox.try_recv().is_err(), "two replies {trace:?}");
        timeouts
    }
}

#[derive(Default)]
struct Server {
    queue: Queue,
    round: Round,
    held: Vec<Held>,
    proving: Vec<Proving>,
    deferred: Deferred,
    confirming: large::Confirmations,
    sql: VecDeque<(u64, String, Reply)>,
    pending: BTreeMap<u64, Reply>,
    overlay: Overlay,
    acked: Index,
    addresses: BTreeMap<NodeId, String>,
}

impl Server {
    fn respond(&mut self, out: Output, node: &Node, h: History) {
        Writes {
            sql_inflight: &mut self.sql, pending: &mut self.pending, acked: &mut self.acked,
            overlay: &mut self.overlay, joining: &mut [], confirming: &mut self.confirming,
            shelf: &crate::own::Shelf::new(Arc::default(), Arc::default()),
            proving: &mut self.proving, deferred: &mut self.deferred, client_addr: &self.addresses,
        }.respond(out, node, h.applied, || h.t);
    }

    fn arrive(&mut self, kind: Event, node: &Node, h: History) -> Client {
        let (reply, inbox) = channel();
        match kind {
            Sql => {
                let opts = SqlOpts { came: h.t, conn: h.t, ..Default::default() };
                self.queue.push_back((String::new(), String::new(), Stmt::Use(String::new()), None, reply, opts));
            }
            Console => self.held.push(Held { reply, line: String::new(), who: None, came: h.t, confirmed: None }),
            Worked => {
                answer(node, None, || h.t)(&reply, h.applied.to_string(), &mut self.deferred, &mut self.proving);
            }
            _ => unreachable!(),
        }
        Client { kind, came: h.t, need: if h.confirmed() { 2 } else { 1 }, inbox, done: false }
    }

    fn turn(&mut self, e: Event, node: &Node, h: History, trace: &[Event]) {
        let mut outs = Vec::new();
        if e == Change {
            refuse_sql(node, &self.addresses, &mut self.queue);
            lost(node, &self.addresses, &mut self.proving, &mut self.held);
            fail_deferred(&mut self.deferred);
        }
        self.confirming.release(h.applied, e != Change, &mut outs);
        if e == Ack {
            outs.push(Output::Ack { req: REQ, index: 2, level: Durability::Default, degraded: false });
        } else if e == Reject || e == Change && !h.ack && !self.sql.is_empty() {
            outs.push(Output::Reject { req: REQ, reason: RejectReason::Indeterminate });
        }
        for out in outs { self.respond(out, node, h); }

        self.round.finish(Some(node.term()), &mut self.queue, &mut self.held, &mut self.proving, |sent, term| {
            assert_eq!(term, h.term, "old question carried across terms {trace:?}");
            if e != Echo { return None; }
            assert_eq!(sent, h.certified.unwrap().0, "wrong question {trace:?}");
            Some(h.commit)
        });
        let gate = Gate { node, client_addr: &self.addresses, shut: 0, limit: LIMIT };
        let mut released = VecDeque::new();
        gate.release(&mut self.proving, &mut self.held, &mut released, h.applied, || h.t);
        for ev in released {
            let Ev::Client { reply, current: false, .. } = ev else { panic!("asked twice {trace:?}") };
            reply.send(h.applied.to_string()).unwrap();
        }
        gate.expire(&mut self.queue, || h.t);
        // Publication of this entry also makes its catalog available.
        if h.applied == h.commit && caught_up(h.applied, self.acked, &self.overlay) {
            while !self.queue.is_empty() {
                let (next, _) = next_read(&mut self.queue, &self.overlay, HashSet::new(), node.read_proof(h.t), h.t);
                let Some(i) = next else { break };
                let q = &mut self.queue[i];
                if after_view(&mut q.5, node, h.applied, || h.t) == Some(ReadProof::Round) { break; }
                self.queue.remove(i).unwrap().4.send(h.applied.to_string()).unwrap();
            }
        }
        if e == Ask || matches!(e, Sql | Console | Worked) && !h.lease() {
            assert_eq!(self.round.ask(h.t, node.term(), 300), h.sent == Some(h.t), "send {trace:?}");
        }
    }
}

type Leaders = [[Node; 2]; 2];

fn run(trace: &[Event], leaders: &Leaders) {
    let mut s = Server::default();
    let mut clients = Vec::new();
    let (reply, write) = channel();
    s.sql.push_back((REQ, "ok".into(), reply));
    let mut answered = false;
    let mut h = INITIAL;
    // Only this test times out requests in the loop. The other gate tests
    // use a fresh lease, a majority or an explicit refusal.
    let mut failures = READS_ROUND_FAILED.load(Ordering::Relaxed);
    // Complete every prefix, including a read on its final turn. Let the
    // disk finish and then supply no more echoes until past the deadline.
    for i in 0..trace.len() + 3 {
        let e = match trace.get(i) {
            Some(e) => *e,
            None if h.applied < h.commit => Apply,
            None => Deadline,
        };
        h = h.step(e).unwrap();
        let node = &leaders[h.term as usize - 1][h.promised as usize];
        if matches!(e, Sql | Console | Worked) {
            clients.push(s.arrive(e, node, h));
        }
        s.turn(e, node, h, trace);
        for c in &mut clients { failures += c.check(h, e, trace); }
        assert_eq!(READS_ROUND_FAILED.load(Ordering::Relaxed), failures, "timeout count {trace:?}");
        if !answered && (h.confirmed() || h.refused) {
            let a = write.try_recv().unwrap_or_else(|_| panic!("no write reply {trace:?}"));
            if h.confirmed() {
                assert_eq!(a.as_str(), "ok", "confirmed write {trace:?}");
            } else {
                assert!(a.as_str().contains("\"indeterminate\""), "unsafe retry {trace:?}");
            }
            answered = true;
        }
        assert!(write.try_recv().is_err(), "early or duplicate write reply {trace:?}");
    }
    assert!(clients.iter().all(|c| c.done), "unfinished read {trace:?}");
}

fn visit(h: History, trace: &mut Vec<Event>, leaders: &Leaders, depth: usize) -> usize {
    run(trace, leaders);
    let mut count = 1;
    if trace.len() < depth {
        for event in EVENTS {
            if let Some(next) = h.step(event) {
                trace.push(event);
                count += visit(next, trace, leaders, depth);
                trace.pop();
            }
        }
    }
    count
}

#[test]
fn every_short_order_of_answers() {
    let leaders = [[leader(1, 0), leader(1, 300_000)], [leader(2, 0), leader(2, 300_000)]];
    let count = visit(INITIAL, &mut vec![], &leaders, 6);
    assert_eq!(count, 326_354); // includes the empty history
}

#[test]
fn proof_is_checked_again_after_the_view() {
    let n = leader(1, 300_000);
    let mut s = Server::default();
    let _client = s.arrive(Sql, &n, INITIAL);
    let (next, _) = next_read(&mut s.queue, &s.overlay, HashSet::new(), n.read_proof(EXPIRES - 1), EXPIRES - 1);
    let opts = &mut s.queue[next.unwrap()].5;
    assert_eq!(after_view(opts, &n, 1, || EXPIRES), Some(ReadProof::Round));
    for proof in [(1, 2), (2, 1)] {
        opts.confirmed = Some(proof);
        assert_eq!(after_view(opts, &n, 1, || EXPIRES), Some(ReadProof::Round));
        assert!(opts.confirmed.is_none());
    }
}

#[test]
fn answers_from_rows_need_a_live_lease_to_leave_immediately() {
    let n = leader(1, 300_000);
    for t in [EXPIRES - 1, EXPIRES] {
        let mut s = Server::default();
        let (reply, back) = channel();
        leave(&n, t, &mut s.proving, reply, "denied".into());
        let client = s.arrive(Worked, &n, History { t, ..INITIAL });
        if t < EXPIRES {
            assert_eq!(back.try_recv().unwrap().as_str(), "denied");
            assert_eq!(client.inbox.try_recv().unwrap().as_str(), "1");
        } else {
            assert!(back.try_recv().is_err() && client.inbox.try_recv().is_err());
            lost(&n, &s.addresses, &mut s.proving, &mut s.held);
            for inbox in [back, client.inbox] {
                assert!(inbox.try_recv().unwrap().as_str().contains("\"not_leader\""));
            }
        }
    }
}

#[test]
fn a_dependent_reply_waits_for_its_own_write_and_fresh_proof() {
    for (promise, reject) in [(0, false), (300_000, false), (300_000, true)] {
        let n = leader(1, promise);
        let mut s = Server::default();
        let h = History { applied: 2, commit: 2, ..INITIAL };
        let (reply, back) = channel();
        answer(&n, Some(REQ), || START)(&reply, "row".into(), &mut s.deferred, &mut s.proving);
        for req in [REQ - 1, REQ] {
            assert!(back.try_recv().is_err());
            let (w, write) = channel();
            s.sql.push_back((req, "stored".into(), w));
            let refused = reject && req == REQ;
            let out = if refused {
                Output::Reject { req, reason: RejectReason::Indeterminate }
            } else {
                Output::Ack { req, index: if req == REQ { 2 } else { 1 }, level: Durability::Instant, degraded: false }
            };
            s.respond(out, &n, h);
            assert_eq!(write.try_recv().unwrap().as_str() == "stored", !refused);
        }
        if reject {
            assert!(back.try_recv().unwrap().as_str().contains("\"retry\""));
        } else {
            if promise == 0 {
                assert!(back.try_recv().is_err());
                assert!(s.round.ask(START + 1, 1, 300));
                let h = History { t: START + 2, certified: Some((START + 1, 2)), ..h };
                s.turn(Echo, &n, h, &[Ack, Ask, Echo]);
            }
            assert_eq!(back.try_recv().unwrap().as_str(), "row");
        }
        assert!(back.try_recv().is_err());
    }
}

#[test]
fn native_writes_are_separate_and_fast_ack_closes_the_sql_gate() {
    let n = leader(1, 300_000);
    let mut s = Server::default();
    let (sql, sql_reply) = channel();
    s.sql.push_back((REQ, "stored".into(), sql));
    let (native, refused) = channel();
    s.pending.insert(REQ + 1, native);
    s.respond(Output::Reject { req: REQ + 1, reason: RejectReason::NotLeader { hint: None } }, &n, INITIAL);
    assert!(refused.try_recv().unwrap().as_str().contains("\"not_leader\""));
    assert!(sql_reply.try_recv().is_err());

    // A second catalog entry in the overlay invalidates cached rights
    // before a SQL success leaves, even before that entry is published.
    let mut b = Batch::default();
    b.put(nadb_sql::acl::mark_key(), vec![2]);
    s.overlay.push(3, 1, 1, b);
    let before = crate::accounts::changes();
    let published = History { applied: 2, commit: 2, ..INITIAL };
    s.respond(Output::Ack { req: REQ, index: 2, level: Durability::Default, degraded: false }, &n, published);
    assert_eq!(sql_reply.try_recv().unwrap().as_str(), "stored");
    assert!(crate::accounts::changes() > before);
    s.overlay.applied(3);

    let (native, fast) = channel();
    s.pending.insert(REQ + 2, native);
    let h = History { applied: 3, commit: 3, ..INITIAL };
    s.respond(Output::Ack { req: REQ + 2, index: 4, level: Durability::Fast, degraded: false }, &n, h);
    assert!(fast.try_recv().unwrap().as_str().contains("\"index\":4"));
    assert!(!caught_up(3, s.acked, &s.overlay));
    assert!(caught_up(4, s.acked, &s.overlay));
}

#[test]
fn the_question_must_follow_the_connections_previous_statement() {
    let n = leader(1, 0);
    let mut s = Server::default();
    let _client = s.arrive(Sql, &n, INITIAL);
    let blocked = HashSet::from([START]);
    assert_eq!(next_read(&mut s.queue, &s.overlay, blocked, ReadProof::Round, START), (None, false));
    // Another connection asks. Our turn comes before the echo but after
    // the question. That echo cannot cover the previous statement.
    assert!(s.round.ask(START, 1, 300));
    for t in [START + 1, START + 2] {
        assert_eq!(next_read(&mut s.queue, &s.overlay, HashSet::new(), ReadProof::Round, t), (None, true));
        s.round.finish(Some(1), &mut s.queue, &mut s.held, &mut s.proving, |_, _| Some(1));
        assert!(s.round.ask(t, 1, 300));
    }
    assert_eq!(next_read(&mut s.queue, &s.overlay, HashSet::new(), ReadProof::Round, START + 3), (Some(0), false));
}
