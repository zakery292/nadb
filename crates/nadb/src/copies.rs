//! Whether what is written now is on the disks of two data nodes or of one.
//! With two data nodes and a witness the group goes on without one of the
//! data nodes, and then a confirmed write has one copy. Only the Peacekeeper
//! knows; it says so in the log, in STATUS (`nadb status`) and in the metrics.
//!
//! How it is decided. Under load the other data node is always some
//! milliseconds behind, so comparing two numbers would say "one copy" all day.
//! We ask for how long the second copy has been missing instead: note the end
//! of the log (`Mark`), and wait until another data node has answered since
//! then and has all up to there on its disk. Then the next mark. This needs no
//! writes: a node that is away does not answer the heartbeats either. A second
//! mark is for our own disk: if that one hangs, the others hold the only copy.
//! - A mark open for `limit` (5 s): one copy. A restart that is over sooner is
//!   made good by then, and an election is long over.
//! - Complete again: for `limit` without a break each mark was reached within
//!   half of it. So a node that is back but still copies is not "complete",
//!   and one that comes and goes gives one line, not many.
//! - A mark stays open while nobody leads and while this process stands still,
//!   or a node that keeps losing the lead would never warn. The others only get
//!   a fifth of `limit` to answer afresh.
//! - `sure`: this node has seen two copies since it began to lead. If not, or
//!   if a term is missing between two of its own (another node may have led),
//!   it says "not known", never "two".
//!
//! Memory is not looked at: a write at `default` that a second data node has
//! received and not yet on disk counts as one copy here.

use nadb_core::{Index, Micros, Node, NodeId, Term};

/// What the Peacekeeper knows at this moment.
pub struct View {
    pub me: NodeId,
    pub leads: bool,
    pub leader: Option<NodeId>,
    pub term: Term,
    pub last: Index,
    /// On our own disk.
    pub flushed: Index,
    /// The other data nodes: (which, on its disk, when it last confirmed).
    pub others: Vec<(NodeId, Index, Micros)>,
}

impl View {
    pub fn of(n: &Node) -> View {
        View { me: n.id(), leads: n.is_leader(), leader: n.leader_hint(), term: n.term(), last: n.last_index(), flushed: n.flushed_index(), others: if n.is_leader() { n.data_copies() } else { Vec::new() } }
    }
}

#[derive(Default)]
struct Mark {
    at: Micros,
    upto: Index,
    /// When the one before was set: all in the log then is where it should be.
    safe: Micros,
}

impl Mark {
    fn reached(&mut self, now: Micros, last: Index) {
        *self = Mark { at: now, upto: last, safe: self.at };
    }
}

/// Said: since when (unix seconds), if it may be longer, and if it is our own
/// disk that lacks the data.
#[derive(Clone, Copy)]
struct One {
    since: u64,
    earlier: bool,
    own: bool,
}

#[derive(Default)]
pub struct Copies {
    limit: Micros,
    led: bool,
    /// The term we last led; 0: none that counts.
    term: Term,
    /// When this lead began.
    began: Micros,
    /// When we last looked, and from when on the others had time to answer.
    seen: Micros,
    asked: Micros,
    theirs: Mark,
    ours: Mark,
    sure: bool,
    /// What another data node was seen to have in this lead.
    have: Index,
    good: Option<Micros>,
    one: Option<One>,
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
        if !self.led {
            if self.term == 0 {
                (self.theirs, self.ours) = (Mark { at: now, upto: 0, safe: now }, Mark { at: now, upto: 0, safe: now });
            }
            self.sure &= v.term == self.term + 1;
            (self.led, self.term, self.began, self.asked, self.have) = (true, v.term, now, now, 0);
            (self.theirs.upto, self.ours.upto) = (v.last, v.last);
        } else if now - self.seen > 1_000_000 {
            self.asked = now; // (the answers may still lie unread)
        }
        self.seen = now;
        if v.others.iter().all(|o| o.1 < self.have) {
            // It lost its files: older data has one copy too.
            (self.have, self.sure, self.good) = (0, false, None);
            self.one = self.one.map(|o| One { earlier: true, ..o });
        }
        // (With two others that have it, ours is not needed.)
        if v.flushed >= self.ours.upto || v.others.iter().filter(|o| o.1 >= self.ours.upto).count() >= 2 {
            self.ours.reached(now, v.last);
        }
        let half = self.limit / 2;
        if let Some(one) = &mut self.one {
            // Who has more on disk decides, not who answers: if the other one goes
            // away too, its disk is still the one that has the data.
            one.own = v.others.iter().any(|o| o.1 > v.flushed) && (one.own || now - self.ours.at >= half);
        }
        let Mark { at, upto, .. } = self.theirs;
        if v.others.iter().any(|o| o.1 >= upto && o.2 > at) {
            self.good = if now - at.min(self.ours.at) <= half { self.good.or(Some(at)) } else { None };
            self.have = upto;
            self.theirs.reached(now, v.last);
            if self.one.is_none() {
                self.sure = true;
            } else if self.good.is_some_and(|g| now - g >= self.limit) {
                (self.one, self.sure) = (None, true);
                let mut has: Vec<NodeId> = v.others.iter().filter(|o| o.1 >= upto).map(|o| o.0).chain([v.me]).collect();
                has.sort_unstable();
                return Some(format!("New data has two copies again: {} have everything on disk", crate::waiting::nodes(&has)));
            }
        }
        if self.one.is_none() && self.open(now) >= self.limit && now - self.asked >= self.limit / 5 {
            let own = self.ours.at < self.theirs.at;
            let safe = if own { self.ours.safe } else { self.theirs.safe };
            self.one = Some(One { since: unix.saturating_sub((now - safe) / 1_000_000), earlier: !self.sure, own });
            self.good = None;
            return self.says(now, v);
        }
        None
    }

    /// For how long a second copy has been missing.
    fn open(&self, now: Micros) -> Micros {
        now.saturating_sub(self.theirs.at.min(self.ours.at))
    }

    fn says(&self, now: Micros, v: &View) -> Option<String> {
        let One { since, earlier, own } = self.one?;
        let me = v.me;
        // (When a lead begins, all count as heard: that is no answer.)
        let away = |heard: Micros| heard <= self.began || now.saturating_sub(heard) > 1_000_000;
        let how: Vec<String> = v.others.iter().map(|(id, _, heard)| {
            // (0: it came without files, and has confirmed nothing since.)
            format!("node {id} {}", if *heard == 0 { "has no data yet" } else if away(*heard) { "is away" } else { "answers, but does not have everything on disk yet" })
        }).collect();
        let names = crate::waiting::nodes(&v.others.iter().map(|o| o.0).collect::<Vec<_>>());
        let (how, holds, todo) = match v.others.iter().max_by_key(|o| o.1) {
            Some(o) if own && away(o.2) => (format!("the disk of node {me}, which leads, does not keep up, and node {} is away", o.0), o.0, format!("Bring node {} back as it is, look at the disk of node {me}", o.0)),
            Some(o) if own => (format!("the disk of node {me}, which leads, does not keep up"), o.0, format!("Look at the disk of node {me}")),
            _ => (how.join(", "), me, format!("Bring {names} back")),
        };
        Some(format!(
            "Only one copy of new data since {} UTC{}: {how}. If the disk of node {holds} dies now, what was written since then{} is gone. {todo} and wait until this message has gone; until then do not switch off or empty node {holds}",
            crate::waiting::when(since), if earlier { " or earlier" } else { "" }, if earlier { ", and perhaps older data," } else { "" },
        ))
    }

    /// For STATUS. null: this node does not lead, or does not know it (yet).
    pub fn json(&self, now: Micros, v: &View) -> String {
        let one = match (&self.one, v.leads) {
            (Some(_), true) => "1",
            (None, true) if v.others.is_empty() || self.led && self.sure && self.open(now) < self.limit => "0",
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
            let v = View { me: 0, leads: true, leader: Some(0), term: 1, last: 100, flushed: 100, others: vec![(1, 0, S)] };
            Group { c: Copies::new(300), now: S, v, said: vec![] }
        }
        /// `secs` in steps of 10 ms with 5 writes each; the other data node
        /// answers with what `behind` says it lacks (None: it is away).
        fn run(&mut self, secs: u64, behind: impl Fn(u64) -> Option<u64>) -> usize {
            let before = self.said.len();
            for i in 0..secs * 100 {
                self.now += S / 100;
                self.v.last += 5;
                self.v.flushed = self.v.last - 3;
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
        assert!(g.json().contains("node 1 answers, but does not have everything on disk yet"));
        assert_eq!(g.run(20, |_| Some(5)), 1);
        assert_eq!(g.said[1], "New data has two copies again: nodes 0 and 1 have everything on disk");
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
            g.v.flushed = g.v.last;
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
        (g.v.leads, g.v.leader, g.v.term) = (true, Some(0), 2);
        assert_eq!(g.run(9, |_| None), 0);
        assert!(g.json().contains("09:00:01 UTC or earlier"));
        // Another one leads: this log says who knows from now on, once.
        (g.v.leads, g.v.leader) = (false, Some(1));
        assert_eq!(g.run(9, |_| None), 1);
        assert!(g.said[1].starts_with("Node 1 is the Peacekeeper now."), "{}", g.said[1]);
        (g.v.leads, g.v.leader, g.v.term) = (true, Some(0), 4);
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

    /// Node 1 is dead. The lead is lost for 0.6 s and won again, `by` terms
    /// later, every 3 s. The marks must not begin anew each time.
    fn lead_comes_and_goes(by: u64) -> Group {
        let mut g = Group::new();
        g.run(5, |_| Some(5));
        for round in 0..30 {
            for i in 0..300 {
                g.now += S / 100;
                let leads = i >= 60;
                if i == 60 {
                    g.v.term += by;
                    g.v.others = vec![(1, 0, g.now)]; // (as the core does it)
                }
                (g.v.leads, g.v.leader) = (leads, leads.then_some(0));
                g.v.last += leads as u64;
                g.v.flushed = g.v.last;
                g.said.extend(g.c.look(g.now, UNIX + g.now / S, &g.v));
                let j = g.json();
                assert!(j.contains("\"one_copy\":0") <= (by == 1 && round < 2), "{round} {i}: {j}");
                assert!(round < 3 || !leads || j.contains("\"one_copy\":1") && j.contains("node 1 is away"), "{round} {i}: {j}");
            }
        }
        g
    }

    #[test]
    fn a_lead_that_comes_and_goes() {
        let g = lead_comes_and_goes(1);
        assert!(g.said.len() == 1 && g.said[0].contains("since 2025-12-29 09:00:06 UTC: node 1 is away"), "{:?}", g.said);
        // A term is missing: another node may have led.
        let g = lead_comes_and_goes(2);
        assert!(g.said.len() == 1 && g.said[0].contains("UTC or earlier: node 1 is away"), "{:?}", g.said);
        // With both up it says "two" once the other one has answered.
        let mut g = Group::new();
        g.run(5, |_| Some(5));
        (g.v.leads, g.v.leader) = (false, None);
        g.run(20, |_| None);
        (g.v.leads, g.v.leader, g.v.term) = (true, Some(0), 2);
        g.v.others = vec![(1, 0, g.now)];
        assert!(g.json().contains("\"one_copy\":null"));
        assert_eq!(g.run(20, |i| (i > 5).then_some(5)), 0);
        assert!(g.json().contains("\"one_copy\":0"));
    }

    #[test]
    fn a_loop_that_keeps_standing_still() {
        for dead in [true, false] {
            let mut g = Group::new();
            g.run(5, |_| Some(5));
            for _ in 0..20 {
                g.now += 11 * S / 10;
                g.run(2, |_| (!dead).then_some(5));
            }
            assert_eq!((g.said.len(), g.json().contains("\"one_copy\":1")), (dead as usize, dead), "{:?}", g.said);
        }
    }

    #[test]
    fn the_disk_of_the_one_that_leads_hangs() {
        let mut g = Group::new();
        g.run(5, |_| Some(5));
        let hang = |g: &mut Group| {
            for _ in 0..800 {
                g.now += S / 100;
                g.v.last += 5;
                for o in &mut g.v.others {
                    (o.1, o.2) = (g.v.last - 5, g.now);
                }
                g.said.extend(g.c.look(g.now, UNIX + g.now / S, &g.v));
            }
        };
        hang(&mut g);
        assert!(g.said.len() == 1 && g.said[0].contains("the disk of node 0, which leads, does not keep up. If the disk of node 1 dies now") && g.said[0].ends_with("do not switch off or empty node 1"), "{:?}", g.said);
        // Now node 1 goes away too. Its disk is the only one with the data.
        for i in 0..800 {
            g.now += S / 100;
            g.said.extend(g.c.look(g.now, UNIX + g.now / S, &g.v));
            assert!(g.json().contains("do not switch off or empty node 1"), "{i}: {}", g.json());
        }
        assert!(g.said.len() == 1 && g.json().contains("does not keep up, and node 1 is away. If the disk of node 1 dies now"), "{}", g.json());
        // Our disk has caught up and node 1 is still away: now it is ours.
        g.run(3, |_| None);
        assert!(g.json().contains("node 1 is away. If the disk of node 0 dies now"), "{}", g.json());
        assert_eq!(g.run(9, |_| Some(5)), 1);
        // Two others have it: two copies without ours.
        g.v.others.push((3, 0, 0));
        hang(&mut g);
        assert_eq!(g.said.len(), 2, "{:?}", g.said);
    }
}
