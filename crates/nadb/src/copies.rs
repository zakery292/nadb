//! Whether what is written now is on the disks of two machines or of one.
//! With two data nodes and a witness the group goes on without one of the
//! data nodes, and then a confirmed write has one copy. Only the Peacekeeper
//! knows; it says so in the log, in STATUS (`nadb status`) and in the metrics.
//!
//! How it is decided. Under load the other data node is always some
//! milliseconds behind, so comparing two numbers would say "one copy" all day.
//! We ask for how long the second copy has been missing instead: note the end
//! of the log (`mark`), and wait until another data node has answered since
//! then and has all up to there on its disk. Then the next mark. This needs no
//! writes: a node that is away does not answer the heartbeats either.
//! - A mark open for `limit` (5 s): one copy. A restart that is over sooner is
//!   made good by then, and an election is long over.
//! - Complete again: for `limit` without a break each mark was reached within
//!   half of it. So a node that is back but still copies is not "complete",
//!   and one that comes and goes gives one line, not many.
//! - A node that has just begun to lead does not know what the other one has
//!   (`sure`), and says neither until a mark was reached or `limit` is over.

use nadb_core::{Index, Micros, Node, NodeId};

/// What the Peacekeeper knows at this moment.
pub struct View {
    pub me: NodeId,
    pub leads: bool,
    pub leader: Option<NodeId>,
    pub last: Index,
    /// The other data nodes: (which, on its disk, when it last confirmed).
    pub others: Vec<(NodeId, Index, Micros)>,
}

impl View {
    pub fn of(n: &Node) -> View {
        View { me: n.id(), leads: n.is_leader(), leader: n.leader_hint(), last: n.last_index(), others: if n.is_leader() { n.data_copies() } else { Vec::new() } }
    }
}

#[derive(Default)]
pub struct Copies {
    limit: Micros,
    led: bool,
    /// When we last looked.
    seen: Micros,
    mark: (Micros, Index),
    /// All that was in the log at `safe` is on two disks, if `sure`.
    safe: Micros,
    sure: bool,
    /// What another data node was seen to have.
    have: Index,
    good: Option<Micros>,
    /// Said: since when (unix seconds), and if it may be longer.
    one: Option<(u64, bool)>,
}

impl Copies {
    pub fn new(election_ms: u64) -> Copies {
        Copies { limit: 5_000_000.max(election_ms * 4_000), ..Default::default() }
    }

    /// At every tick; `unix`: the clock in seconds. A line for the log, if any.
    pub fn look(&mut self, now: Micros, unix: u64, v: &View) -> Option<String> {
        if !v.leads {
            self.led = false;
            // (Nobody leads: nothing is confirmed, so all stays as it was.)
            let other = v.leader.filter(|l| *l != v.me)?;
            let was = std::mem::replace(self, Copies { limit: self.limit, ..Default::default() });
            return was.one.map(|_| format!("Node {other} is the Peacekeeper now. If there is still only one copy of new data, nadb status and the log of node {other} say so"));
        }
        if v.others.is_empty() {
            return None; // one data node by design
        }
        // (After a pause of this process the answers may still lie unread.)
        if !self.led || now - self.seen > 1_000_000 {
            (self.mark, self.good) = ((now, v.last), None);
        }
        if !self.led {
            (self.led, self.have) = (true, 0);
            if self.safe == 0 {
                self.safe = now;
            }
        }
        self.seen = now;
        if v.others.iter().all(|o| o.1 < self.have) {
            // It lost its files: older data has one copy too.
            (self.have, self.sure, self.good) = (0, false, None);
            self.one = self.one.map(|(since, _)| (since, true));
        }
        let (at, upto) = self.mark;
        if v.others.iter().any(|o| o.1 >= upto && o.2 > at) {
            self.good = if now - at <= self.limit / 2 { self.good.or(Some(at)) } else { None };
            (self.safe, self.have, self.mark) = (at, upto, (now, v.last));
            if self.one.is_none() {
                self.sure = true;
            } else if self.good.is_some_and(|g| now - g >= self.limit) {
                (self.one, self.sure) = (None, true);
                let has: Vec<NodeId> = v.others.iter().filter(|o| o.1 >= upto).map(|o| o.0).collect();
                return Some(format!("New data has two copies again: {} {} everything on disk", crate::waiting::nodes(&has), if has.len() == 1 { "has" } else { "have" }));
            }
        } else if self.one.is_none() && now - at >= self.limit {
            self.one = Some((unix.saturating_sub((now - self.safe) / 1_000_000), !self.sure));
            self.good = None;
            return self.says(now, v);
        }
        None
    }

    fn says(&self, now: Micros, v: &View) -> Option<String> {
        let (since, earlier) = self.one?;
        let ids: Vec<NodeId> = v.others.iter().map(|o| o.0).collect();
        let how: Vec<String> = v.others.iter().map(|(id, _, heard)| {
            // (0: it came without files, and has confirmed nothing since.)
            format!("node {id} {}", if *heard == 0 { "has no data yet" } else if now - heard > 1_000_000 { "is away" } else { "is back but does not have everything yet" })
        }).collect();
        let (names, me) = (crate::waiting::nodes(&ids), v.me);
        Some(format!(
            "Only one copy of new data since {} UTC{}: {}. If the disk of node {me} dies now, what was written since then{} is gone. Bring {names} back and wait until this message has gone; until then do not switch off or empty node {me}",
            crate::waiting::when(since), if earlier { " or earlier" } else { "" }, how.join(", "), if earlier { ", and perhaps older data," } else { "" },
        ))
    }

    /// For STATUS. null: this node does not lead, or does not know it yet.
    pub fn json(&self, now: Micros, v: &View) -> String {
        let one = match (&self.one, v.leads) {
            (Some(_), true) => "1",
            (None, true) if self.sure || v.others.is_empty() => "0",
            _ => "null",
        };
        let says = if v.leads { self.says(now, v).unwrap_or_default() } else { String::new() };
        format!("\"one_copy\":{one},\"one_copy_says\":\"{}\"", crate::server::esc(&says))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Micros = 1_000_000;
    const UNIX: u64 = 1_766_998_800; // 2025-12-29 09:00:00

    struct Group {
        c: Copies,
        now: Micros,
        v: View,
        said: Vec<String>,
    }

    impl Group {
        fn new() -> Group {
            let v = View { me: 0, leads: true, leader: Some(0), last: 100, others: vec![(1, 0, S)] };
            Group { c: Copies::new(300), now: S, v, said: vec![] }
        }
        /// `secs` in steps of 10 ms with 5 writes each; the other data node
        /// answers with what `behind` says it lacks (None: it is away).
        fn run(&mut self, secs: u64, behind: impl Fn(u64) -> Option<u64>) -> usize {
            let before = self.said.len();
            for i in 0..secs * 100 {
                self.now += S / 100;
                self.v.last += 5;
                if let Some(b) = behind(i) {
                    self.v.others[0] = (1, self.v.last - b, self.now);
                }
                self.said.extend(self.c.look(self.now, UNIX + self.now / S, &self.v));
            }
            self.said.len() - before
        }
        fn json(&self) -> String {
            self.c.json(self.now, &self.v)
        }
    }

    #[test]
    fn away_back_and_complete() {
        let mut g = Group::new();
        assert!(g.json().contains("\"one_copy\":null"), "a new Peacekeeper does not know yet");
        // Never level with the log, from 5 to 500 entries behind.
        assert_eq!(g.run(60, |i| Some(5 + i % 496)), 0);
        assert!(g.json().contains("\"one_copy\":0"));
        assert_eq!(g.run(4, |_| None), 0, "a restart");
        assert_eq!(g.run(10, |_| Some(5)), 0);
        assert_eq!(g.run(30, |_| None), 1);
        let w = g.said[0].clone();
        assert!(w.starts_with("Only one copy of new data since 2025-12-29 09:01:1") && w.contains("UTC: node 1 is away.") && w.contains("do not switch off or empty node 0"), "{w}");
        assert!(g.json().contains("\"one_copy\":1") && g.json().contains(&w));
        // Back is not complete: 20 s of copying.
        assert_eq!(g.run(20, |i| Some(20_000 - 10 * i)), 0);
        assert!(g.json().contains("is back but does not have everything yet"));
        assert_eq!(g.run(20, |_| Some(5)), 1);
        assert_eq!(g.said[1], "New data has two copies again: node 1 has everything on disk");
        assert!(g.json().ends_with("\"one_copy\":0,\"one_copy_says\":\"\""));
    }

    #[test]
    fn one_that_comes_and_goes_is_told_once() {
        let mut g = Group::new();
        g.run(5, |_| Some(5));
        assert_eq!(g.run(120, |i| (i % 1000 > 600).then_some(5)), 1, "{:?}", g.said);
        // It answers, but its disk hangs.
        assert_eq!(g.run(10, |_| Some(5)), 1);
        let has = g.v.last;
        for _ in 0..600 {
            g.now += S / 100;
            g.v.last += 5;
            g.v.others[0] = (1, has, g.now);
            g.said.extend(g.c.look(g.now, UNIX, &g.v));
        }
        assert_eq!(g.said.len(), 3);
    }

    #[test]
    fn without_writes_and_after_a_pause() {
        let mut g = Group::new();
        g.run(5, |_| Some(0));
        g.now += 60 * S; // this process was stopped
        assert_eq!(g.run(1, |_| Some(5)), 0);
        for _ in 0..600 {
            g.now += S / 100; // nothing is written, and node 1 is silent
            g.said.extend(g.c.look(g.now, UNIX, &g.v));
        }
        assert_eq!(g.said.len(), 1);
    }

    #[test]
    fn a_change_of_leader() {
        let mut g = Group::new();
        assert_eq!(g.run(4, |_| None), 0);
        assert!(g.json().contains("\"one_copy\":null"));
        assert_eq!(g.run(4, |_| None), 1);
        assert!(g.said[0].contains("09:00:01 UTC or earlier: node 1") && g.said[0].contains("and perhaps older data,"), "{}", g.said[0]);
        // Without the witness nobody leads; then this node again.
        (g.v.leads, g.v.leader) = (false, None);
        assert_eq!(g.run(9, |_| None), 0);
        assert!(g.json().contains("\"one_copy\":null,\"one_copy_says\":\"\""));
        (g.v.leads, g.v.leader) = (true, Some(0));
        assert_eq!(g.run(9, |_| None), 0);
        assert!(g.json().contains("09:00:01 UTC or earlier"));
        // Another one leads: this log says who knows from now on, once.
        (g.v.leads, g.v.leader) = (false, Some(1));
        assert_eq!(g.run(9, |_| None), 1);
        assert!(g.said[1].starts_with("Node 1 is the Peacekeeper now."), "{}", g.said[1]);
        (g.v.leads, g.v.leader) = (true, Some(0));
        g.run(1, |_| None);
        assert!(g.json().contains("\"one_copy\":null"), "what it knew is old");
    }

    #[test]
    fn a_node_that_lost_its_files_and_one_data_node_by_design() {
        let mut g = Group::new();
        g.run(5, |_| Some(5));
        g.run(9, |_| None);
        g.v.others[0] = (1, 0, 0);
        assert_eq!(g.run(9, |_| None), 0);
        assert!(g.json().contains("UTC or earlier: node 1 has no data yet."), "{}", g.json());
        g.v.others.clear();
        let mut one = Group { c: Copies::new(300), ..g };
        one.said.clear();
        for _ in 0..1_000 {
            one.now += S / 10;
            one.said.extend(one.c.look(one.now, UNIX, &one.v));
        }
        assert!(one.said.is_empty() && one.json().contains("\"one_copy\":0"));
    }
}
