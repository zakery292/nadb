//! An orderly change of Peacekeeper, driven one loop turn at a time.
//! Only new requests wait here. A proposal already in the log keeps its
//! normal confirmation path. See docs/16-read-lease.md.

use super::{parse_command, Cmd, Ev, Input, Message, Node, NodeId, Output, Term};
use crate::answer::Reply;
use std::collections::VecDeque;

const LIMIT: u64 = 500_000;
const READ_WAIT: u64 = 5_000_000;
/// After an attempt that held writes for nothing, none holds them again so soon.
const REST: u64 = 5_000_000;

#[derive(Default)]
pub(super) struct HandOver {
    request: Option<Request>,
    waiting: VecDeque<Ev>,
    /// No new attempt before this moment.
    rest: u64,
}

/// What is known to be in the way before any write is held.
fn in_the_way(node: &Node, now: u64, altering: bool) -> Option<&'static str> {
    if !node.can_hand_over() {
        return Some("hand-over needs another data node and support from every voter on its current link");
    }
    if altering {
        return Some("an ALTER TABLE is running, try again after it");
    }
    node.no_successor(now)
}

struct Request {
    term: Term,
    until: u64,
    reply: Reply,
    caller: String,
    phase: Phase,
}

enum Phase {
    Reading,
    Draining,
    Checking,
    Released(NodeId),
}

impl HandOver {
    pub(super) fn holding(&self) -> bool {
        self.request.as_ref().is_some_and(|r| !matches!(r.phase, Phase::Reading))
    }

    pub(super) fn active(&self) -> bool {
        self.request.is_some()
    }

    pub(super) fn stop(&mut self, released: &mut VecDeque<Ev>) {
        if let Some(r) = self.request.take() {
            fail(&r.reply, &r.caller, "node stopping, check nadb status");
            released.append(&mut self.waiting);
        }
    }

    pub(super) fn start(&mut self, node: &Node, now: u64, altering: bool, reply: Reply, caller: String) {
        let why = if self.active() {
            "a hand-over is already in progress"
        } else if !node.is_leader() {
            "this node is not the Peacekeeper"
        } else if let Some(why) = in_the_way(node, now, altering) {
            why
        } else if now < self.rest {
            "the last attempt held writes and failed, try again in some seconds"
        } else {
            eprintln!("nadb: hand-over requested by {caller} in term {}", node.term());
            self.request = Some(Request { term: node.term(), until: now + READ_WAIT, reply, caller, phase: Phase::Reading });
            return;
        };
        fail(&reply, &caller, why);
    }

    /// Keep the loop free for votes, confirmations, status and completions.
    /// As at the ordinary SQL queue, refuse overflow before execution.
    pub(super) fn admit(&mut self, ev: Ev) -> Option<Ev> {
        if !self.holding() {
            return Some(ev);
        }
        let reply = match &ev {
            Ev::Sql { reply, .. } => reply,
            Ev::Client { line, reply, .. } if matches!(parse_command(line),
                Cmd::Write { .. } | Cmd::Web(_) | Cmd::Barrier | Cmd::Rebuild { .. }) => reply,
            _ => return Some(ev),
        };
        if self.waiting.len() < 1024 {
            self.waiting.push_back(ev);
        } else {
            let _ = reply.send(r#"{"ok":false,"error":"busy"}"#.into());
        }
        None
    }

    pub(super) fn advance(&mut self, node: &mut Node, now: u64, altering: bool, quiet: bool, drained: bool, outs: &mut Vec<Output>, released: &mut VecDeque<Ev>) {
        let Some(r) = self.request.as_mut() else { return };
        if matches!(r.phase, Phase::Checking) {
            if let Some(target) = outs.iter().find_map(|o| match o {
                Output::Send { msg: Message::HandOver { target, .. }, .. } => Some(*target),
                _ => None,
            }) {
                r.phase = Phase::Released(target);
                // Once released, allow the pre-vote, election and first
                // Append their own time even on long links.
                r.until = now + LIMIT;
            }
        }
        let result = match r.phase {
            Phase::Released(target) if node.term() > r.term && node.leader_hint() == Some(target) => Ok(target),
            Phase::Released(_) if now < r.until => return,
            Phase::Released(_) => Err("gave up the lease but did not see the successor lead in time, check nadb status"),
            _ if !node.is_leader() || node.term() != r.term => Err("leadership changed before hand-over"),
            _ if !node.can_hand_over() => Err("a voter lost its link or lacks hand-over support"),
            Phase::Reading if now >= r.until => Err("reads still running, no hand-over attempted"),
            Phase::Reading if !quiet => return,
            // (It may have begun, or the other node gone, while reads ran.)
            Phase::Reading if in_the_way(node, now, altering).is_some() => Err(in_the_way(node, now, altering).unwrap()),
            Phase::Reading => {
                r.until = now + LIMIT;
                r.phase = Phase::Draining;
                return;
            }
            Phase::Checking if node.handing_over() && now < r.until => return,
            _ if now >= r.until => Err(if matches!(node.read_proof(now), nadb_core::ReadProof::Lease { .. }) {
                "no ready successor in time, still leading under a current lease"
            } else {
                "no ready successor in time, check nadb status"
            }),
            Phase::Checking => Err("hand-over cancelled before release, check nadb status"),
            Phase::Draining => {
                if quiet && drained {
                    outs.extend(node.step(now, Input::HandOver { until: r.until }));
                    r.phase = Phase::Checking;
                }
                return;
            }
        };
        let r = self.request.take().unwrap();
        if result.is_err() && matches!(r.phase, Phase::Draining | Phase::Checking) {
            self.rest = now + REST;
        }
        match result {
            Ok(target) => {
                let _ = r.reply.send(format!(r#"{{"ok":true,"node":{target},"term":{}}}"#, node.term()));
                eprintln!("nadb: handed over to node {target} in term {}, requested by {}", node.term(), r.caller);
            }
            Err(why) => fail(&r.reply, &r.caller, why),
        }
        released.append(&mut self.waiting);
    }
}

fn fail(reply: &Reply, caller: &str, why: &str) {
    eprintln!("nadb: hand-over requested by {caller} refused: {why}");
    let _ = reply.send(format!(r#"{{"ok":false,"error":"hand_over","detail":"{why}"}}"#));
}

#[cfg(test)]
mod tests {
    use super::*;
    use nadb_core::{Config, NodeKind, Role};

    fn answer(node: &mut Node, t: u64, from: NodeId, echo: u64) {
        let at = node.last_index();
        node.step(t, Input::Receive { from, msg: Message::AppendResp { term: node.term(), success: true,
            received: at, flushed: at, rejected: nadb_core::mark(300_000), echo: Some(echo) } });
    }

    /// Two data nodes and a witness: node 0 leads, and both others answered at `t`.
    fn leader() -> (Node, u64) {
        let members = vec![(0, NodeKind::Data), (1, NodeKind::Data), (2, NodeKind::Witness)];
        let mut n = Node::new(0, members, Config::default(), 0, 5);
        let mut t = 0;
        while n.role() != Role::Leader {
            t += 1_000;
            assert!(t < 10_000_000);
            let mut outs = VecDeque::from(n.step(t, Input::Tick));
            while let Some(o) = outs.pop_front() {
                match o {
                    Output::Send { to: 1, msg: Message::PreVote { term, .. } } => outs.extend(n.step(t, Input::Receive { from: 1, msg: Message::PreVoteResp { term, granted: true, current: term - 1 } })),
                    Output::Send { to: 1, msg: Message::RequestVote { term, .. } } => outs.extend(n.step(t, Input::Receive { from: 1, msg: Message::Vote { term, granted: true } })),
                    Output::Flush { seq } => outs.extend(n.step(t, Input::FlushDone { seq })),
                    _ => {}
                }
            }
        }
        answer(&mut n, t, 1, t);
        answer(&mut n, t, 2, t);
        (n, t)
    }

    fn start(h: &mut HandOver, n: &Node, t: u64, altering: bool) -> Option<String> {
        let (reply, back) = crate::answer::channel();
        h.start(n, t, altering, reply, "test".into());
        back.try_recv().ok().map(|a| a.to_string())
    }

    fn advance(h: &mut HandOver, n: &mut Node, t: u64, altering: bool) {
        h.advance(n, t, altering, true, true, &mut Vec::new(), &mut VecDeque::new());
    }

    #[test]
    fn what_is_known_beforehand_is_refused_before_a_write_is_held() {
        let (mut n, t) = leader();
        let mut h = HandOver::default();
        assert!(start(&mut h, &n, t, true).unwrap().contains("ALTER TABLE"));
        // Only the witness still answers.
        let later = t + 1_000_000;
        answer(&mut n, later, 2, later);
        assert!(start(&mut h, &n, later, false).unwrap().contains("no other data node has answered"));
        answer(&mut n, later, 1, later);
        // An ALTER that begins while reads are waited for.
        assert_eq!(start(&mut h, &n, later, false), None);
        advance(&mut h, &mut n, later, true);
        assert!(!h.active() && !h.holding());
        // None of these held a write: the next attempt may begin at once.
        assert_eq!(start(&mut h, &n, later, false), None);
        advance(&mut h, &mut n, later, false);
        assert!(h.holding());
    }

    #[test]
    fn an_attempt_that_held_writes_for_nothing_is_not_repeated_at_once() {
        let (mut n, t) = leader();
        let mut h = HandOver::default();
        assert_eq!(start(&mut h, &n, t, false), None);
        advance(&mut h, &mut n, t, false);
        assert!(h.holding());
        let t = t + LIMIT;
        advance(&mut h, &mut n, t, false);
        assert!(!h.active());
        answer(&mut n, t, 1, t);
        assert!(start(&mut h, &n, t, false).unwrap().contains("held writes"));
        answer(&mut n, t + REST, 1, t);
        assert_eq!(start(&mut h, &n, t + REST, false), None);
    }
}
