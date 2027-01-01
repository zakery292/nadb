//! An orderly change of Peacekeeper, driven one loop turn at a time.
//! Only new requests wait here. A proposal already in the log keeps its
//! normal confirmation path. See docs/16-read-lease.md.

use super::{parse_command, Cmd, Ev, Input, Message, Node, NodeId, Output, Term};
use crate::answer::Reply;
use std::collections::VecDeque;

const LIMIT: u64 = 500_000;
const READ_WAIT: u64 = 5_000_000;

#[derive(Default)]
pub(super) struct HandOver {
    request: Option<Request>,
    waiting: VecDeque<Ev>,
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

    pub(super) fn start(&mut self, node: &Node, now: u64, reply: Reply, caller: String) {
        let why = if self.active() {
            "a hand-over is already in progress"
        } else if !node.is_leader() {
            "this node is not the Peacekeeper"
        } else if !node.can_hand_over() {
            "hand-over needs another data node and support from every voter on its current link"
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

    pub(super) fn advance(&mut self, node: &mut Node, now: u64, quiet: bool, drained: bool, outs: &mut Vec<Output>, released: &mut VecDeque<Ev>) {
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
