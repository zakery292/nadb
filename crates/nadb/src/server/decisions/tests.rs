//! Exercise the actual answer queues. In the short histories the network, clock, store and
//! SQL executor are replaced by events. The client sees only a channel or a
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
const AGAIN: u64 = EXPIRES + 150_000;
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
    Sql, Console, Worked, Dependent, Ask, Echo, Win, Lose, Expire, Change, Commit, Apply, Ack, Reject, Deadline,
}

const EVENTS: [Event; 15] = [
    Sql, Console, Worked, Dependent, Ask, Echo, Win, Lose, Expire, Change, Commit, Apply, Ack, Reject, Deadline,
];

// One proposed SQL write at index 2. Its commit, publication and the
// core's Ack are separate. This state generates the legal input orders.
#[derive(Clone, Copy)]
struct History {
    t: u64,
    term: Term,
    until: u64,
    dependent: bool,
    ask: bool,
    sent: Option<u64>,
    certified: Option<(u64, Index)>,
    commit: Index,
    applied: Index,
    ack: bool,
    refused: bool,
}

const INITIAL: History = History {
    t: START, term: 1, until: 0, dependent: false, ask: false, sent: None, certified: None,
    commit: 1, applied: 1, ack: false, refused: false,
};

impl History {
    fn lease(self) -> bool { self.t < self.until }

    fn confirmed(self) -> bool { self.ack && self.applied == 2 && !self.refused }

    fn step(mut self, e: Event) -> Option<Self> {
        let lease = self.lease();
        let was_confirmed = self.confirmed();
        self.t += 1;
        match e {
            // A new SQL turn starts with the catalog ready. Exercise
            // withholding it during publication on subsequent turns.
            Sql | Worked if self.commit == self.applied => {}
            Dependent if self.commit == 1 && !self.refused => self.dependent = true,
            Console if !lease => {} // only reads that enter the held queue
            Ask => {}
            Echo => self.certified = Some((self.sent.take()?, self.commit)),
            Win if !lease && self.t < AGAIN => self.until = if self.t < EXPIRES { EXPIRES } else { AGAIN },
            Lose if lease => self.until = 0,
            Expire if lease => self.t = self.until,
            Change if self.term < 3 => {
                self.term += 1;
                self.until = 0;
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
        // A computed reply resting on the overlay only becomes eligible
        // for a proof when the write it depends on succeeds.
        let freed = self.dependent && !was_confirmed && self.confirmed();
        self.ask = e == Ask || (matches!(e, Sql | Console | Worked) || freed) && !self.lease();
        if self.ask && self.sent.is_none_or(|s| self.t - s >= 60_000) {
            self.sent = Some(self.t);
        }
        Some(self)
    }
}

// The store and the client know different things. Apply adds a row to
// the view. Only a successful reply adds it to the client's history.
// Rows are inserts with distinct keys, never overwritten in these tests.
#[derive(Default)]
struct Receipts(String);

impl Receipts {
    fn success(&mut self, write: &Inbox, key: char, expected: &str) {
        let a = write.try_recv().expect("no write reply");
        assert_eq!(a.as_str(), expected);
        self.0.push(key);
    }
}

struct Client {
    kind: Event,
    came: u64,
    need: String,
    inbox: Inbox,
    done: bool,
}

impl Client {
    fn check_rows(&self, rows: &str, trace: &[Event]) {
        assert!(matches!(rows, "" | "a" | "ab"), "unexpected answer {rows:?} {trace:?}");
        assert!(rows.starts_with(&self.need), "old answer {rows:?}, missing rows from {:?} {trace:?}", self.need);
    }

    fn check(&mut self, h: History, event: Event, trace: &[Event]) -> u64 {
        let answer = self.inbox.try_recv().ok();
        if self.done {
            assert!(answer.is_none(), "answered twice {trace:?}");
            return 0;
        }
        if self.kind == Dependent {
            if h.refused {
                assert!(answer.is_some_and(|a| a.as_str().contains("\"retry\"")), "dependency lost {trace:?}");
                self.done = true;
                assert!(self.inbox.try_recv().is_err(), "two replies {trace:?}");
                return 0;
            }
            if !h.confirmed() {
                assert!(answer.is_none(), "depended on an unconfirmed write {trace:?}");
                return 0;
            }
            self.kind = Worked;
            self.came = h.t;
            self.need.push('a');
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
                self.check_rows(answer.as_str(), trace);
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
    rows: String,
    queue: Queue,
    round: Round,
    held: Vec<Held>,
    proving: Vec<Proving>,
    deferred: Deferred,
    confirming: large::Confirmations,
    joining: Vec<Joining>,
    sql: VecDeque<(u64, String, Reply)>,
    pending: BTreeMap<u64, Reply>,
    overlay: Overlay,
    acked: Index,
    addresses: BTreeMap<NodeId, String>,
}

impl Server {
    fn respond(&mut self, out: Output, node: &Node, h: History) {
        self.respond_on(out, node, h, &crate::own::Shelf::new(Arc::default(), Arc::default()));
    }

    fn respond_on(&mut self, out: Output, node: &Node, h: History, shelf: &crate::own::Shelf) {
        Writes {
            sql_inflight: &mut self.sql, pending: &mut self.pending, acked: &mut self.acked,
            overlay: &mut self.overlay, joining: &mut self.joining, confirming: &mut self.confirming,
            shelf,
            proving: &mut self.proving, deferred: &mut self.deferred, client_addr: &self.addresses,
        }.respond(out, node, h.applied, || h.t);
    }

    fn arrive(&mut self, kind: Event, node: &Node, h: History, seen: &Receipts) -> Client {
        let (reply, inbox) = channel();
        match kind {
            Sql => {
                let opts = SqlOpts { came: h.t, conn: h.t, ..Default::default() };
                self.queue.push_back((String::new(), String::new(), Stmt::Use(String::new()), None, reply, opts));
            }
            Console => self.held.push(Held { reply, line: String::new(), who: None, came: h.t, confirmed: None }),
            Worked | Dependent => {
                let req = (kind == Dependent).then_some(REQ);
                let mut view = self.rows.clone();
                if req.is_some() { view.push('a'); } // the proposed row in the overlay
                answer(node, req, || h.t)(&reply, view, &mut self.deferred, &mut self.proving);
            }
            _ => unreachable!(),
        }
        Client { kind, came: h.t, need: seen.0.clone(), inbox, done: false }
    }

    // One dispatch over the published rows. Exercise this gate also
    // when publication lags, with a ready, unchanged catalog.
    fn dispatch(&mut self, node: &Node, t: u64, applied: Index, before: HashSet<u64>) -> (bool, bool) {
        if !caught_up(applied, self.acked, &self.overlay) { return (false, false); }
        let (next, waits) = next_read(&mut self.queue, &self.overlay, before, node.read_proof(t), t);
        let Some(i) = next else { return (false, waits) };
        if after_view(&mut self.queue[i].5, node, applied, || t) == Some(ReadProof::Round) {
            return (false, true);
        }
        self.queue.remove(i).unwrap().4.send(self.rows.clone()).unwrap();
        (true, waits)
    }

    fn turn(&mut self, e: Event, node: &Node, h: History, trace: &[Event]) {
        if e == Apply { self.rows.push('a'); }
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
            reply.send(self.rows.clone()).unwrap();
        }
        gate.expire(&mut self.queue, || h.t);
        // Publication of this entry also makes its catalog available.
        if h.applied == h.commit {
            while !self.queue.is_empty() && self.dispatch(node, h.t, h.applied, HashSet::new()).0 {}
        }
        if h.ask {
            assert_eq!(self.round.ask(h.t, node.term(), 300), h.sent == Some(h.t), "send {trace:?}");
        }
    }
}

type Leaders = [[Node; 3]; 3];

fn run(trace: &[Event], leaders: &Leaders) {
    let mut s = Server::default();
    let mut clients = Vec::new();
    let (reply, write) = channel();
    s.sql.push_back((REQ, "ok".into(), reply));
    let mut answered = false;
    let mut seen = Receipts::default();
    let mut h = INITIAL;
    // Only this test times out requests in the loop. The other gate tests
    // use a fresh lease, a majority or an explicit refusal.
    let mut failures = READS_ROUND_FAILED.load(Ordering::Relaxed);
    // Complete every prefix, including a read on its final turn. Let the
    // disk finish, settle the write, then pass the deadline without echoes.
    for i in 0..trace.len() + 4 {
        let e = match trace.get(i) {
            Some(e) => *e,
            None if h.applied < h.commit => Apply,
            None if !answered && h.commit == 1 => Reject,
            None if !answered => Ack,
            None => Deadline,
        };
        h = h.step(e).unwrap();
        let node = &leaders[h.term as usize - 1][match h.until { 0 => 0, EXPIRES => 1, _ => 2 }];
        if matches!(e, Sql | Console | Worked | Dependent) {
            clients.push(s.arrive(e, node, h, &seen));
        }
        s.turn(e, node, h, trace);
        for c in &mut clients { failures += c.check(h, e, trace); }
        assert_eq!(READS_ROUND_FAILED.load(Ordering::Relaxed), failures, "timeout count {trace:?}");
        if !answered && (h.confirmed() || h.refused) {
            if h.confirmed() {
                seen.success(&write, 'a', "ok");
            } else {
                let a = write.try_recv().unwrap_or_else(|_| panic!("no write reply {trace:?}"));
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
    let leaders = [1, 2, 3].map(|term| [leader(term, 0), leader(term, 300_000), leader(term, 600_000)]);
    let count = visit(INITIAL, &mut vec![], &leaders, 6);
    assert_eq!(count, 586_584); // includes the empty history
}

#[test]
fn proof_is_checked_again_after_the_view() {
    let n = leader(1, 300_000);
    let mut s = Server::default();
    let _client = s.arrive(Sql, &n, INITIAL, &Receipts::default());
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
        let client = s.arrive(Worked, &n, History { t, ..INITIAL }, &Receipts::default());
        if t < EXPIRES {
            assert_eq!(back.try_recv().unwrap().as_str(), "denied");
            assert_eq!(client.inbox.try_recv().unwrap().as_str(), "");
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
    let _client = s.arrive(Sql, &n, INITIAL, &Receipts::default());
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

// Parser output only distinguishes two kinds of queue entry. No SQL is
// executed. A read can pass work on other connections at every stage.
fn enqueue(s: &mut Server, text: &str, conn: u64) -> Inbox {
    let st = nadb_sql::Parser::new(text).unwrap().next_stmt().unwrap().unwrap().stmt;
    let (reply, inbox) = channel();
    let opts = SqlOpts { conn, came: START, ..Default::default() };
    s.queue.push_back((String::new(), String::new(), st, None, reply, opts));
    inbox
}

#[test]
fn reads_follow_their_inserts_from_queue_to_publication() {
    let n = leader(1, 300_000);
    // Both orders within the two streams are fixed. Interleave them in
    // all six ways. The server must match each reply to the right request
    // even when both acknowledgements leave on the same publication.
    for order in [
        [Ack, Ack, Apply, Apply], [Ack, Apply, Ack, Apply], [Ack, Apply, Apply, Ack],
        [Apply, Ack, Ack, Apply], [Apply, Ack, Apply, Ack], [Apply, Apply, Ack, Ack],
    ] {
        for other in [7, 8] {
            let mut s = Server::default();
            let mut seen = Receipts::default();
            let writes = [
                enqueue(&mut s, "INSERT INTO t VALUES ('a')", 7),
                enqueue(&mut s, "INSERT INTO t VALUES ('b')", other),
            ];
            let read = enqueue(&mut s, "SELECT * FROM t", 7);
            let independent = enqueue(&mut s, "SELECT * FROM t", 9);
            let own = if other == 7 { "ab" } else { "a" };
            let check = |inbox: &Inbox, due: bool| {
                if let Ok(a) = inbox.try_recv() {
                    assert!(a.as_str().starts_with(own), "old answer to own insert {a} {order:?}");
                    assert!(due, "out of order {order:?}");
                } else {
                    assert!(!due, "no answer after publication {order:?}");
                }
            };
            // First a queued write, then running, then in the overlay.
            assert!(s.dispatch(&n, START, 1, HashSet::new()).0);
            check(&read, false);
            assert_eq!(independent.try_recv().unwrap().as_str(), "");
            let mut dependent = vec![];
            for (i, key) in ['a', 'b'].into_iter().enumerate() {
                let (_, _, _, _, reply, opts) = s.queue.pop_front().unwrap();
                s.dispatch(&n, START, 1, HashSet::from([opts.conn]));
                check(&read, false);
                let req = REQ + i as u64;
                let mut b = Batch::default();
                b.put(vec![key as u8], vec![1]);
                s.overlay.push(2 + i as u64, 1, opts.conn, b);
                s.sql.push_back((req, key.to_string(), reply));
                let (reply, inbox) = channel();
                answer(&n, Some(req), || START)(&reply, key.to_string(), &mut s.deferred, &mut s.proving);
                dependent.push(inbox);
                s.dispatch(&n, START, 1, HashSet::new());
                check(&read, false);
            }

            let mut acks = 0;
            let mut h = History { commit: 3, ..INITIAL };
            for e in order {
                h.t += 1;
                let mut outs = vec![];
                if e == Apply {
                    h.applied += 1;
                    s.rows.push(if h.applied == 2 { 'a' } else { 'b' });
                    s.overlay.applied(h.applied);
                    s.confirming.release(h.applied, true, &mut outs);
                } else {
                    outs.push(Output::Ack { req: REQ + acks, index: 2 + acks, level: Durability::Default, degraded: false });
                    acks += 1;
                }
                for out in outs { s.respond(out, &n, h); }
                let due = (acks.min(h.applied - 1)) as usize;
                for i in seen.0.len()..due {
                    let key = ['a', 'b'][i];
                    seen.success(&writes[i], key, &key.to_string());
                    assert_eq!(dependent[i].try_recv().unwrap().as_str(), key.to_string());
                }
                for inbox in writes.iter().chain(&dependent) {
                    assert!(inbox.try_recv().is_err(), "early or duplicate reply {order:?}");
                }
                s.dispatch(&n, h.t, h.applied, HashSet::new());
                check(&read, e == Apply && s.rows == own);
                // A new client reads after observing the actual write replies.
                let c = s.arrive(Sql, &n, h, &seen);
                assert!(s.dispatch(&n, h.t, h.applied, HashSet::new()).0);
                c.check_rows(c.inbox.try_recv().unwrap().as_str(), &order);
            }
            assert_eq!(seen.0, "ab");
        }
    }
}

#[test]
fn two_reads_on_one_connection_need_separate_rounds() {
    let n = leader(1, 0);
    let mut s = Server::default();
    let a = enqueue(&mut s, "SELECT * FROM t", 7);
    let b = enqueue(&mut s, "SELECT * FROM t", 7);
    let c = enqueue(&mut s, "SELECT * FROM t", 8);
    assert_eq!(s.dispatch(&n, START, 1, HashSet::new()), (false, true));
    assert!(s.round.ask(START, 1, 300));
    // The commit moves ahead of the view while the first proof is in
    // flight. This time the catalog is ready. Only after_view can stop it.
    s.round.finish(Some(1), &mut s.queue, &mut [], &mut [], |_, _| Some(2));
    s.dispatch(&n, START + 1, 1, HashSet::new());
    assert!(a.try_recv().is_err() && b.try_recv().is_err() && c.try_recv().is_err());
    // One proof was spent by the stale view. On the next turn the
    // independent read can still use its own copy of that proof.
    s.rows.push('a');
    assert_eq!(s.dispatch(&n, START + 2, 2, HashSet::new()), (true, true));
    assert_eq!(c.try_recv().unwrap().as_str(), "a");
    for (i, inbox) in [a, b].iter().enumerate() {
        let t = START + 3 + 2 * i as u64;
        assert!(inbox.try_recv().is_err());
        assert_eq!(s.dispatch(&n, t, 2, HashSet::new()), (false, true));
        assert!(s.round.ask(t, 1, 300));
        s.round.finish(Some(1), &mut s.queue, &mut [], &mut [], |_, _| Some(2));
        assert!(s.dispatch(&n, t + 1, 2, HashSet::new()).0);
        assert_eq!(inbox.try_recv().unwrap().as_str(), "a");
    }
}

#[test]
fn a_stopped_console_read_leaves_only_its_own_slot() {
    let n = leader(1, 0);
    for proven in [false, true] {
        let mut s = Server::default();
        let stop = nadb_store::cpu::Stop::default();
        let clients = [1, 2, 3].map(|conn| {
            let inbox = enqueue(&mut s, "SELECT * FROM t", conn);
            let opts = &mut s.queue.back_mut().unwrap().5;
            if conn != 1 {
                if conn == 2 { opts.stop = stop.clone(); }
                opts.console = Some(Arc::new(crate::console_sql::Job { stop: opts.stop.clone(), received: Instant::now() }));
            }
            inbox
        });
        let gate = Gate { node: &n, client_addr: &s.addresses, shut: 0, limit: LIMIT };
        gate.expire(&mut s.queue, || START);
        assert!(clients.iter().all(|c| c.try_recv().is_err()));
        next_read(&mut s.queue, &s.overlay, HashSet::new(), ReadProof::Round, START);
        assert!(s.round.ask(START, 1, 300));
        stop.store(true, Ordering::Relaxed);
        if proven { s.round.finish(Some(1), &mut s.queue, &mut [], &mut [], |_, _| Some(1)); }
        gate.expire(&mut s.queue, || START + 1);
        let a = clients[1].try_recv().unwrap();
        assert!(a.as_str().contains("\"error\":\"statement\"") && a.as_str().contains(nadb_store::cpu::STOPPED));
        if !proven { s.round.finish(Some(1), &mut s.queue, &mut [], &mut [], |_, _| Some(1)); }
        for i in [0, 2] {
            assert!(clients[i].try_recv().is_err());
            assert!(s.dispatch(&n, START + 2, 1, HashSet::new()).0);
            assert_eq!(clients[i].try_recv().unwrap().as_str(), "");
        }
        assert!(clients.iter().all(|c| c.try_recv().is_err()));
    }
}

#[test]
fn redirects_name_only_the_known_leader() {
    for (from, expected) in [(1, "\"one\""), (2, "\"two\""), (2, "null")] {
        let mut n = leader(1, 0);
        let mut s = Server {
            addresses: BTreeMap::from([(0, "old".into()), (1, "one".into()), (2, "two".into())]),
            ..Default::default()
        };
        if expected == "null" { s.addresses.remove(&from); }
        let clients = [Sql, Console, Worked].map(|e| s.arrive(e, &n, INITIAL, &Receipts::default()));
        n.step(START + 1, Input::Receive { from, msg: Message::Append {
            term: 2, prev_index: 1, prev_term: 1, entries: vec![], commit: 1, leader_last: 1, durable: 1, sent: None,
        } });
        assert_eq!(n.role(), Role::Follower);
        refuse_sql(&n, &s.addresses, &mut s.queue);
        lost(&n, &s.addresses, &mut s.proving, &mut s.held);
        let check = |inbox: &Inbox, addr: &str| {
            let a = crate::json::J::parse(inbox.try_recv().unwrap().as_str()).unwrap();
            assert_eq!(a.get("ok"), &crate::json::J::Bool(false));
            assert_eq!(a.text("error"), "not_leader");
            assert_eq!(a.get("leader"), &crate::json::J::parse(addr).unwrap());
            assert!(inbox.try_recv().is_err());
        };
        for c in clients { check(&c.inbox, expected); }
        // A queued refusal has its own hint, possibly different from the
        // most recent Append. Unknown addresses must remain null.
        for (hint, addr) in [(Some(from), expected), (Some(1), "\"one\""), (None, "null")] {
            let (reply, inbox) = channel();
            s.pending.insert(REQ, reply);
            s.respond(Output::Reject { req: REQ, reason: RejectReason::NotLeader { hint } }, &n, INITIAL);
            check(&inbox, addr);
        }
    }
}

// A native fast ACK is outside the ordinary SQL durability guarantee.
// Even here the loop closes both paths to the old view until publication.
// The client's receipt is ahead of the store, so an open gate really can
// give the client a row older than its receipt.
#[test]
fn an_early_receipt_blocks_both_paths_to_the_old_row() {
    let dir = std::env::temp_dir().join(format!("nadb-answer-view-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut store = Store::open(&dir, Default::default()).unwrap();
    store.set_applied(1);
    let n = leader(1, 300_000);
    let mut s = Server::default();
    let shelf = crate::own::Shelf::new(Arc::default(), Arc::default());
    shelf.put(crate::own::Ready {
        since: Instant::now(), view: store.view(1).unwrap(), cat: Arc::default(),
        gen: 1, tables_at: 1, term: 1, limit: LIMIT,
    });
    let (reply, inbox) = channel();
    s.pending.insert(REQ, reply);
    let ack = Output::Ack { req: REQ, index: 2, level: Durability::Fast, degraded: false };
    s.respond_on(ack, &n, INITIAL, &shelf);
    let receipt = crate::json::J::parse(inbox.try_recv().unwrap().as_str()).unwrap();
    assert!(receipt.yes("ok") && receipt.num("index") == Some(2.0));
    let mut seen = Receipts::default();
    seen.0.push('a'); // the acknowledged value, still absent from the store
    let c = s.arrive(Sql, &n, INITIAL, &seen);
    let rows = |v: &nadb_store::View| String::from_utf8(v.get(b"key").unwrap_or_default()).unwrap();
    if let Some(old) = shelf.take() { c.check_rows(&rows(&old.view), &[Ack, Sql]); }
    s.rows = rows(&store.view(1).unwrap());
    s.dispatch(&n, START, store.applied(), HashSet::new());
    if let Ok(a) = c.inbox.try_recv() { c.check_rows(a.as_str(), &[Ack, Sql]); }
    store.write(b"key".to_vec(), 2, Some(b"a".to_vec()));
    store.set_applied(2);
    s.rows = rows(&store.view(2).unwrap());
    assert!(s.dispatch(&n, START + 1, store.applied(), HashSet::new()).0);
    c.check_rows(c.inbox.try_recv().unwrap().as_str(), &[Ack, Sql, Apply]);
    assert!(c.inbox.try_recv().is_err());
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rejection_releases_the_connection_and_invalidates_dependent_joins() {
    let n = leader(1, 300_000);
    let mut s = Server::default();
    let (w, write) = channel();
    s.sql.push_back((REQ, "stored".into(), w));
    s.overlay.push(2, 1, 7, Batch::default());
    let read = enqueue(&mut s, "SELECT * FROM t", 7);
    assert!(!s.dispatch(&n, START, 1, HashSet::new()).0);
    for depends_on in [None, Some(REQ)] {
        s.joining.push(Joining {
            id: 1, seq: 1, conn: 8, reply: channel().0, result: String::new(),
            insert: false, depends_on, term: 1, failed: false,
        });
    }
    s.respond(Output::Reject { req: REQ, reason: RejectReason::Indeterminate }, &n, INITIAL);
    assert!(write.try_recv().unwrap().as_str().contains("\"indeterminate\""));
    assert!(!s.joining[0].failed && s.joining[1].failed);
    assert!(s.dispatch(&n, START + 1, 1, HashSet::new()).0);
    assert_eq!(read.try_recv().unwrap().as_str(), "");
}

#[test]
fn a_new_lease_cannot_release_an_earlier_terms_computation() {
    let mut s = Server::default();
    let c = s.arrive(Worked, &leader(1, 0), INITIAL, &Receipts::default());
    assert!(c.inbox.try_recv().is_err());
    // Exercise the guard even if the node leads again between two turns
    // without the usual lost() drain.
    let n = leader(3, 300_000);
    let gate = Gate { node: &n, client_addr: &s.addresses, shut: 0, limit: LIMIT };
    gate.release(&mut s.proving, &mut s.held, &mut VecDeque::new(), 1, || START + 1);
    assert!(c.inbox.try_recv().unwrap().as_str().contains("\"not_leader\""));
}
