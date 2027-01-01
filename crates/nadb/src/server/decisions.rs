//! The server's decisions about releasing an answer (docs/16, §§4–5).
//! The loop still owns the clock, the core and the store. Keep the clock
//! reads where they were, in particular *after* taking a view.

use super::*;
use crate::answer::Reply;
use nadb_core::ReadProof;
use std::collections::VecDeque;

pub(super) type Queue = VecDeque<(String, String, Stmt, Option<(u64, exec::Prepared)>, Reply, SqlOpts)>;
type Deferred = VecDeque<(u64, Reply, String)>;

#[derive(Default)]
pub(super) struct Round(Option<(u64, Term)>);

impl Round {
    /// Start a round, or share the outstanding one until the next heartbeat.
    pub(super) fn ask(&mut self, t: u64, term: Term, election_ms: u64) -> bool {
        if self.0.is_none_or(|(b, _)| t >= b + election_ms * 1000 / 5) {
            self.0 = Some((t, term));
            READS_ROUND.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// The core supplies the commit index only for a majority in this term.
    pub(super) fn finish(&mut self, leading: Option<Term>, sql_queue: &mut Queue,
        console_held: &mut [Held], proving: &mut [Proving],
        confirmed: impl FnOnce(u64, Term) -> Option<Index>,
    ) {
        if self.0.is_some_and(|(_, term)| Some(term) != leading) {
            self.0 = None;
        }
        for q in sql_queue.iter_mut() {
            if q.5.confirmed.is_some_and(|(term, _)| Some(term) != leading) {
                q.5.confirmed = None;
            }
        }
        if let Some((began, term)) = self.0 {
            if let Some(c) = confirmed(began, term) {
                for q in sql_queue.iter_mut().filter(|q| is_read(&q.2) && q.5.turn.is_some_and(|t| t <= began)) {
                    q.5.confirmed = Some((term, c));
                }
                for h in console_held.iter_mut().filter(|h| h.came <= began) {
                    h.confirmed = Some((term, c));
                }
                for p in proving.iter_mut().filter(|p| p.came <= began) {
                    p.confirmed = Some(term);
                }
                self.0 = None;
            }
        }
    }
}

pub(super) struct Gate<'a> {
    pub node: &'a Node,
    pub client_addr: &'a BTreeMap<NodeId, String>,
    pub shut: u64,
    pub limit: u64,
}

impl Gate<'_> {
    pub(super) fn release(&self, proving: &mut Vec<Proving>, console_held: &mut Vec<Held>,
        released: &mut VecDeque<Ev>, applied: Index, now: impl Fn() -> u64,
    ) {
        let Self { node, client_addr, shut, limit } = *self;
        let leading = (node.role() == Role::Leader).then(|| node.term());
        // Answers held for proof: out once a round from after them is
        // confirmed, or a lease holds now; refused when this node stops
        // leading or no majority answers in time.
        if !proving.is_empty() {
            let lease = leading.is_some() && !matches!(node.read_proof(now()), ReadProof::Round);
            let t = now();
            proving.retain_mut(|p| {
                if p.confirmed.is_some_and(|term| Some(term) != leading) {
                    p.confirmed = None;
                }
                if leading != Some(p.term) {
                    let _ = p.reply.send(not_leader_json(node, client_addr));
                } else if lease || p.confirmed == Some(p.term) {
                    let _ = p.reply.send(std::mem::take(&mut p.text));
                } else if proof_late(p.came, shut, t, limit) {
                    READS_ROUND_FAILED.fetch_add(1, Ordering::Relaxed);
                    let _ = p.reply.send(round_failed(node, limit, "the statement was not answered"));
                } else {
                    return true;
                }
                false
            });
        }
        // Console reads: answered once confirmed and applied that far
        // (any state from that commit on is the present of some moment
        // of the read), refused when this node stops leading.
        let mut i = 0;
        while i < console_held.len() {
            let h = &mut console_held[i];
            if h.confirmed.is_some_and(|(term, _)| Some(term) != leading) {
                h.confirmed = None;
            }
            let ready = h.confirmed.is_some_and(|(_, c)| applied >= c);
            if leading.is_none() || ready || proof_late(h.came, shut, now(), limit) {
                let h = console_held.swap_remove(i);
                if leading.is_none() {
                    let _ = h.reply.send(not_leader_json(node, client_addr));
                } else if ready {
                    released.push_back(Ev::Client { line: h.line, reply: h.reply, who: h.who, current: false });
                } else {
                    READS_ROUND_FAILED.fetch_add(1, Ordering::Relaxed);
                    let _ = h.reply.send(round_failed(node, limit, "the read was not answered"));
                }
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn expire(&self, sql_queue: &mut Queue, now: impl Fn() -> u64) {
        let Self { node, shut, limit, .. } = *self;
        let mut i = 0;
        while i < sql_queue.len() {
            let q = &sql_queue[i];
            if q.5.console.is_some() && q.5.stop.load(Ordering::Relaxed) {
                let (_, _, _, _, reply, _) = sql_queue.remove(i).unwrap();
                let _ = reply.send(stopped_json());
            } else if is_read(&q.2) && q.5.confirmed.is_none() && proof_late(q.5.came, shut, now(), limit) {
                let (_, _, _, _, reply, _) = sql_queue.remove(i).unwrap();
                READS_ROUND_FAILED.fetch_add(1, Ordering::Relaxed);
                let _ = reply.send(round_failed(node, limit, "the read was not answered"));
            } else {
                i += 1;
            }
        }
    }
}

/// Only the first statement of a connection can join a read round.
pub(super) fn next_read(sql_queue: &mut Queue, overlay: &Overlay, mut before: HashSet<u64>,
    proof: ReadProof, t: u64,
) -> (Option<usize>, bool) {
    let unproven = |o: &SqlOpts| o.confirmed.is_none() && proof == ReadProof::Round;
    let mut waits = false;
    let next = sql_queue.iter_mut().position(|q| {
        let turn = is_read(&q.2) && !before.contains(&q.5.conn) && !overlay.of(q.5.conn);
        before.insert(q.5.conn);
        if turn && unproven(&q.5) {
            q.5.turn.get_or_insert(t);
            waits = true;
        }
        turn && !unproven(&q.5)
    });
    (next, waits)
}

/// A proof for a different term or for a commit ahead of the view does not count.
/// None means the round was sufficient. Otherwise the caller needs this fresh proof.
pub(super) fn after_view(opts: &mut SqlOpts, node: &Node, applied: Index, now: impl FnOnce() -> u64) -> Option<ReadProof> {
    let still = opts.confirmed.is_some_and(|(term, c)| node.role() == Role::Leader && node.term() == term && applied >= c);
    if !still {
        opts.confirmed = None;
        Some(node.read_proof(now()))
    } else {
        None
    }
}

/// An answer computed from rows may depend on an earlier write.
pub(super) fn answer(node: &Node, depends_on: Option<u64>, now: impl Fn() -> u64)
    -> impl Fn(&Reply, String, &mut Deferred, &mut Vec<Proving>)
{
    let proven = node.role() == Role::Leader && !matches!(node.read_proof(now()), ReadProof::Round);
    let worked_in = node.term();
    move |reply, text, deferred, proving| match depends_on {
        Some(req) => deferred.push_back((req, reply.clone(), text)),
        None if proven => {
            let _ = reply.send(text);
        }
        None => proving.push(Proving { reply: reply.clone(), text, came: now(), term: worked_in, confirmed: None }),
    }
}

pub(super) fn lost(node: &Node, client_addr: &BTreeMap<NodeId, String>,
    proving: &mut Vec<Proving>, console_held: &mut Vec<Held>,
) {
    // Answers and console reads held for proof of leadership: there
    // is none now. Nothing of theirs was proposed: safe to retry on
    // the new Peacekeeper. The release gate only runs while leading.
    for p in proving.drain(..) {
        let _ = p.reply.send(not_leader_json(node, client_addr));
    }
    for h in console_held.drain(..) {
        let _ = h.reply.send(not_leader_json(node, client_addr));
    }
}

/// The in-flight requests and the replies that depend on them. Borrowed
/// only while dispatching an Ack or Reject from the core.
pub(super) struct Writes<'a> {
    pub sql_inflight: &'a mut VecDeque<(u64, String, Reply)>,
    pub pending: &'a mut BTreeMap<u64, Reply>,
    pub acked: &'a mut Index,
    pub overlay: &'a mut Overlay,
    pub shelf: &'a crate::own::Shelf,
    pub confirming: &'a mut large::Confirmations,
    pub joining: &'a mut [Joining],
    pub deferred: &'a mut Deferred,
    pub proving: &'a mut Vec<Proving>,
    pub client_addr: &'a BTreeMap<NodeId, String>,
}

impl Writes<'_> {
    pub(super) fn respond(self, out: Output, node: &Node, applied: Index, now: impl Fn() -> u64) {
        let Self { sql_inflight, pending, acked, overlay, shelf, confirming, joining, deferred, proving, client_addr } = self;
        match out {
            ack @ Output::Ack { index, level, .. } if level != Durability::Fast && index > applied => {
                confirming.hold(index, ack);
            }
            Output::Ack { req, index, level, degraded } if sql_inflight.iter().any(|f| f.0 == req) => {
                crate::metrics::confirmed(level, degraded);
                let i = sql_inflight.iter().position(|f| f.0 == req).unwrap();
                let (_, ok, reply) = sql_inflight.remove(i).unwrap();
                *acked = if *acked == u64::MAX { *acked } else { (*acked).max(index) };
                if applied < index { shelf.clear(); }
                if overlay.touches_accounts() {
                    crate::accounts::changed();
                }
                let _ = reply.send(ok);
                // (Its own entry confirmed: answers that waited for it
                // still need proof from after they were worked out.)
                let proven = node.role() == Role::Leader && !matches!(node.read_proof(now()), ReadProof::Round);
                while deferred.front().is_some_and(|d| d.0 <= req) {
                    let (_, reply, text) = deferred.pop_front().unwrap();
                    if proven {
                        let _ = reply.send(text);
                    } else {
                        proving.push(Proving { reply, text, came: now(), term: node.term(), confirmed: None });
                    }
                }
            }
            Output::Reject { req, .. } if sql_inflight.iter().any(|f| f.0 == req) => {
                let i = sql_inflight.iter().position(|f| f.0 == req).unwrap();
                let (_, _, reply) = sql_inflight.remove(i).unwrap();
                overlay.clear();
                DEFINED.store(0, Ordering::Release);
                fail_deferred(deferred);
                joining.iter_mut().for_each(|j| j.failed |= j.depends_on.is_some());
                let _ = reply.send("{\"ok\":false,\"error\":\"indeterminate\",\"detail\":\"leadership changed before the statement was confirmed; it may or may not have committed\"}".into());
            }
            Output::Ack { req, index, level, degraded } => {
                crate::metrics::confirmed(level, degraded);
                *acked = if *acked == u64::MAX { *acked } else { (*acked).max(index) };
                if applied < index { shelf.clear(); }
                if let Some(r) = pending.remove(&req) {
                    let _ = r.send(format!(
                        "{{\"ok\":true,\"index\":{},\"level\":\"{:?}\",\"degraded\":{},\"node\":{}}}",
                        index, level, degraded, node.id()));
                }
            }
            Output::Reject { req, reason } => {
                if let Some(r) = pending.remove(&req) {
                    let _ = r.send(match reason {
                        RejectReason::NotLeader { hint } => format!(
                            "{{\"ok\":false,\"error\":\"not_leader\",\"leader\":{}}}",
                            hint.and_then(|h| client_addr.get(&h)).map(|a| format!("\"{}\"", a)).unwrap_or("null".into())),
                        RejectReason::Indeterminate => {
                            "{\"ok\":false,\"error\":\"indeterminate\",\"detail\":\"leadership changed before the write was confirmed; it may or may not have committed\"}".to_string()
                        }
                    });
                }
            }
            _ => unreachable!("only replies to writes"),
        }
    }
}

pub(super) fn caught_up(applied: Index, acked: Index, overlay: &Overlay) -> bool {
    applied >= acked && !overlay.touches_catalog()
}

pub(super) fn refuse_sql(node: &Node, client_addr: &BTreeMap<NodeId, String>, sql_queue: &mut Queue) {
    while let Some((_, _, _, _, reply, _)) = sql_queue.pop_front() {
        let _ = reply.send(not_leader_json(node, client_addr));
    }
}

#[cfg(test)]
mod tests;
