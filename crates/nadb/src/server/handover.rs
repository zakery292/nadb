//! An orderly change of Peacekeeper, driven one loop turn at a time.
//! Only new requests wait here. A proposal already in the log keeps its
//! normal confirmation path. See docs/16-read-lease.md.

use super::{parse_command, Cmd, Ev, Input, Message, Node, NodeId, Output, Term};
use crate::answer::Reply;
use std::collections::VecDeque;

const LIMIT: u64 = 500_000;
// Keep redirecting on the existing client connections while the other
// nodes learn the new address. The peer and disk loops keep running.
const REDIRECT: u64 = 150_000;

#[derive(Default)]
pub(super) struct HandOver {
    request: Option<Request>,
    stop_at: Option<u64>,
    waiting: VecDeque<Ev>,
}

struct Request {
    term: Term,
    until: u64,
    reply: Option<Reply>,
    phase: Phase,
}

enum Phase {
    Draining,
    Checking,
    Released(NodeId),
}

impl HandOver {
    pub(super) fn active(&self) -> bool {
        self.request.is_some()
    }

    pub(super) fn stopping(&mut self, node: &Node, now: u64) -> bool {
        if self.stop_at.is_none() {
            self.stop_at = Some(now);
            if !self.active() {
                self.start(node, now, None);
            }
        }
        !self.active() && now >= self.stop_at.unwrap()
    }

    pub(super) fn start(&mut self, node: &Node, now: u64, reply: Option<Reply>) {
        let why = if self.active() || (reply.is_some() && self.stop_at.is_some()) {
            "a hand-over or stop is already in progress"
        } else if !node.is_leader() {
            "this node is not the Peacekeeper"
        } else if !node.can_hand_over() {
            "hand-over needs another data node and support from every voter on its current link"
        } else {
            self.request = Some(Request { term: node.term(), until: now + LIMIT, reply, phase: Phase::Draining });
            return;
        };
        if let Some(r) = reply {
            fail(&r, why);
        }
    }

    /// Keep the loop free for votes, confirmations, status and completions.
    /// As at the ordinary SQL queue, refuse overflow before execution.
    pub(super) fn admit(&mut self, ev: Ev) -> Option<Ev> {
        if !self.active() {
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

    pub(super) fn advance(&mut self, node: &mut Node, now: u64, drained: bool, outs: &mut Vec<Output>, released: &mut VecDeque<Ev>) {
        let Some(r) = self.request.as_mut() else { return };
        if matches!(r.phase, Phase::Checking) {
            if let Some(target) = outs.iter().find_map(|o| match o {
                Output::Send { msg: Message::HandOver { target, .. }, .. } => Some(*target),
                _ => None,
            }) {
                r.phase = Phase::Released(target);
            }
        }
        let result = match r.phase {
            Phase::Released(target) if node.term() > r.term && node.leader_hint() == Some(target) => Ok(target),
            Phase::Released(_) if now < r.until => return,
            Phase::Released(_) => Err("gave up the lease but did not see the successor lead in time, check nadb status"),
            _ if !node.is_leader() || node.term() != r.term => Err("leadership changed before hand-over"),
            _ if !node.can_hand_over() => Err("a voter lost its link or lacks hand-over support"),
            Phase::Checking if node.handing_over() => return,
            _ if now >= r.until => Err("no ready successor in time, still leading"),
            Phase::Checking => Err("hand-over cancelled before release, still leading"),
            Phase::Draining => {
                if drained {
                    outs.extend(node.step(now, Input::HandOver { until: r.until }));
                    r.phase = Phase::Checking;
                }
                return;
            }
        };
        let r = self.request.take().unwrap();
        if let Some(reply) = r.reply {
            match result {
                Ok(target) => {
                    let _ = reply.send(format!(r#"{{"ok":true,"node":{target},"term":{}}}"#, node.term()));
                }
                Err(why) => fail(&reply, why),
            }
        }
        if let Ok(target) = result {
            eprintln!("nadb: handed over to node {target} in term {}", node.term());
            if self.stop_at.is_some() {
                self.stop_at = Some(now + REDIRECT);
            }
        }
        // On success the ordinary not_leader reply now carries the new
        // address. On cancellation (still leader) run them here, in order.
        released.append(&mut self.waiting);
    }
}

fn fail(reply: &Reply, why: &str) {
    let _ = reply.send(format!(r#"{{"ok":false,"error":"hand_over","detail":"{why}"}}"#));
}
