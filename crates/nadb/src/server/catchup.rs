//! Keep the tail after a requested snapshot until the receiver has it.
//! This only affects compaction and admission. A frame sent proves nothing:
//! only the core's match index can move the protected point forward.
use super::{Index, Node, NodeId, NodeKind, Term, COMPACT_KEEP_BYTES, COMPACT_KEEP_ENTRIES};
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::{AtomicU64, Ordering::Relaxed}};

const SECOND: u64 = 1_000_000;
pub(super) const SMALL: usize = 64 << 10;
const MAX_TAIL: usize = 4 * COMPACT_KEEP_BYTES;

pub(super) fn computes(stmt: &super::Stmt) -> bool {
    matches!(stmt, super::Stmt::Insert(i) if i.rows.iter().flatten().any(|e| !matches!(e, nadb_sql::ast::Expr::Lit(_))))
}

#[derive(Default)]
pub(super) struct CatchUp {
    active: Option<Transfer>,
    retry: BTreeMap<NodeId, u64>,
}

#[derive(Default)]
struct Rate {
    // Time spent receiving a substantial stretch of the log. Do not
    // include time waiting for new work or installing the snapshot.
    since: Option<u64>,
    sample: usize,
    bytes_per_sec: Option<u64>,
}

impl Rate {
    fn received(&mut self, now: u64, bytes: usize, pending: usize) {
        if let Some(start) = self.since {
            self.sample += bytes;
            if self.sample >= 1 << 20 && now > start {
                let speed = self.sample as u64 * SECOND / (now - start);
                self.bytes_per_sec = Some(self.bytes_per_sec.map_or(speed, |old| (old + speed) / 2));
                self.since = None;
            }
        }
        if pending < SMALL {
            self.since = None;
        } else if self.since.is_none() {
            self.since = Some(now);
            self.sample = 0;
        }
    }

    fn delay(&self, bytes: usize) -> u64 {
        // While the snapshot is on its way we have no sample yet. A
        // fast copy clears the backlog and removes the wait at once.
        self.bytes_per_sec.map_or(3 * SECOND, |speed| {
            (bytes as u64 * SECOND * 6 / 5) / speed.max(1)
        })
    }
}

struct Transfer {
    term: Term,
    peers: Vec<NodeId>,
    sent: Arc<AtomicU64>,
    frames: u64,
    began: u64,
    progress: u64,
    floor: Index,
    counted: Index,
    bytes: usize,
    pause: Option<u64>,
    installed: bool,
    rate: Rate,
    max_wait: u64,
    too_slow: bool,
}

impl CatchUp {
    pub fn start(&mut self, n: &Node, links: &BTreeMap<NodeId, u64>, at: Index, sent: Arc<AtomicU64>, now: u64) {
        if !n.is_leader() || self.active.is_some() {
            return;
        }
        // SNAPSHOT carries no node id. Protect one suffix for the live
        // data peers below the base. The first to report the new state
        // identifies itself. A backup never comes here.
        let peers: Vec<_> = n.peer_progress().into_iter().filter_map(|(id, got, _)| {
            (got < n.snapshot_index() && links.contains_key(&id)
                && n.members().contains(&(id, NodeKind::Data))
                && self.retry.get(&id).is_none_or(|t| now >= *t)).then_some(id)
        }).collect();
        if !peers.is_empty() {
            eprintln!("nadb: keeping the log after snapshot {at} for {peers:?}");
            self.active = Some(Transfer {
                term: n.term(), peers, sent, frames: 0, began: now, progress: now,
                floor: at, counted: at, bytes: 0, pause: None,
                installed: false, rate: Rate::default(), max_wait: 0, too_slow: false,
            });
        }
    }

    pub fn compact(&self, upto: Index) -> Index {
        self.active.as_ref().map_or(upto, |t| t.floor.min(upto))
    }

    pub fn update(&mut self, n: &Node, now: u64) {
        let Some(t) = &mut self.active else { return };
        let reason = if !n.is_leader() || n.term() != t.term {
            Some("term ended")
        } else {
            let got = n.peer_progress().into_iter()
                .filter(|(p, r, _)| *r >= t.floor && t.peers.contains(p))
                .max_by_key(|(_, r, _)| *r)
                .map(|(p, r, _)| (p, r));
            t.advance(now, got, n.last_index(), |i| n.entry(i).and_then(|e| e.payload.as_ref()).map_or(0, |b| b.len()))
        };
        if let Some(why) = reason {
            eprintln!("nadb: snapshot tail for {:?} at {} ({} bytes): {why}, longest queue age while pacing {} ms",
                t.peers, t.floor, t.bytes, t.max_wait / 1000);
            for &id in &t.peers {
                self.retry.insert(id, now + 180 * SECOND);
            }
            self.active = None;
        }
    }

    pub fn pacing(&self) -> bool {
        self.active.as_ref().is_some_and(|t| t.bytes >= SMALL)
    }

    pub fn hold(&mut self, now: u64, came: u64, bytes: usize) -> bool {
        self.active.as_mut().is_some_and(|t| t.hold(now, came, bytes))
    }
}

impl Transfer {
    fn advance(&mut self, now: u64, got: Option<(NodeId, Index)>, last: Index, size: impl Fn(Index) -> usize) -> Option<&'static str> {
        if self.too_slow {
            return Some("cannot catch up at this rate");
        }
        if now - self.began >= 60 * SECOND {
            return Some("time limit");
        }
        let frames = self.sent.load(Relaxed);
        if frames != self.frames {
            self.frames = frames;
            self.progress = now;
        }
        if let Some((id, matched)) = got {
            self.peers.retain(|p| *p == id);
            if matched > self.floor || !self.installed {
                self.installed = true;
                self.progress = now;
                let received: usize = (self.floor + 1..=matched.min(self.counted)).map(&size).sum();
                self.bytes -= received;
                self.rate.received(now, received, self.bytes);
                if self.rate.delay(self.bytes) > 60 * SECOND - (now - self.began) && self.rate.bytes_per_sec.is_some() {
                    return Some("cannot drain in time");
                }
                self.floor = matched;
                self.counted = self.counted.max(matched);
            }
        }
        if now - self.progress >= 5 * SECOND {
            return Some("no progress");
        }
        if last - self.floor > COMPACT_KEEP_ENTRIES {
            return Some("entry limit");
        }
        while self.counted < last {
            self.counted += 1;
            let len = size(self.counted);
            self.bytes += len;
            if len >= SMALL {
                self.pause = None;
            }
            if self.bytes > MAX_TAIL {
                return Some("byte limit");
            }
        }
        // Keep pacing during sustained writes even when the peer briefly
        // reaches the end, or it would need another copy a second later.
        if self.bytes < SMALL {
            self.pause = None;
        } else if self.installed && self.rate.since.is_none() {
            self.rate.received(now, 0, self.bytes);
        }
        None
    }

    fn hold(&mut self, now: u64, came: u64, bytes: usize) -> bool {
        if bytes < SMALL || self.bytes < SMALL || now.saturating_sub(came) >= 10 * SECOND {
            return false;
        }
        let delay = self.rate.delay(bytes);
        if delay > 3 * SECOND || self.too_slow {
            self.too_slow = true;
            return false;
        }
        let wait = now - *self.pause.get_or_insert(now) < delay;
        if wait {
            self.max_wait = self.max_wait.max(now.saturating_sub(came));
        }
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copying() -> Transfer {
        Transfer { term: 2, peers: vec![1, 2], sent: Default::default(), frames: 0, began: 0,
            progress: 0, floor: 42, counted: 42, bytes: 0, pause: None,
            installed: false, rate: Rate::default(), max_wait: 0, too_slow: false }
    }

    #[test]
    fn keep_the_snapshot_then_only_what_is_still_missing() {
        let mut c = CatchUp { active: Some(copying()), ..Default::default() };
        let row = |_| 30 << 20;
        assert_eq!(c.active.as_mut().unwrap().advance(0, None, 47, row), None);
        assert_eq!(c.compact(44), 42);
        assert_eq!(c.compact(40), 40);
        assert!(c.hold(0, 0, row(0)));
        assert!(!c.hold(1, 0, SMALL - 1));
        assert!(c.hold(SECOND - 1, 0, row(0)));
        assert!(!c.hold(3 * SECOND, 0, row(0)));
        let t = c.active.as_mut().unwrap();
        assert_eq!(t.advance(SECOND, Some((2, 45)), 48, row), None);
        assert_eq!(t.peers, [2]);
        assert_eq!(t.bytes, 90 << 20);
        assert_eq!(c.compact(46), 45);
        assert!(!c.hold(10 * SECOND, 0, row(0)));
    }

    #[test]
    fn pace_by_receipt_and_give_up_on_an_unattainable_rate() {
        let mut t = copying();
        let row = |_| 30 << 20;
        t.advance(0, Some((1, 42)), 45, row);
        t.advance(1_500_000, Some((1, 43)), 46, row);
        assert_eq!(t.rate.delay(row(0)), 1_800_000);
        assert!(t.hold(2 * SECOND, 0, row(0)));
        assert!(!t.hold(3_800_000, 0, row(0)));
        t.rate.bytes_per_sec = Some(2_000_000);
        assert!(!t.hold(4 * SECOND, 0, row(0)));
        assert_eq!(t.advance(4 * SECOND, None, 46, row), Some("cannot catch up at this rate"));
    }

    #[test]
    fn the_tail_and_the_time_are_bounded_even_for_a_live_socket() {
        let mut t = copying();
        let row = |_| 30 << 20;
        assert_eq!(t.advance(5 * SECOND, None, 42, row), Some("no progress"));
        t.sent.store(1, Relaxed);
        assert_eq!(t.advance(5 * SECOND, None, 43, row), None);
        assert_eq!(t.floor, 42);
        assert_eq!(t.advance(10 * SECOND, Some((1, 43)), 43, row), None);
        assert_eq!(t.advance(60 * SECOND, Some((1, 44)), 44, row), Some("time limit"));
        assert_eq!(copying().advance(0, None, 51, row), Some("byte limit"));
        assert_eq!(copying().advance(0, None, 43 + COMPACT_KEEP_ENTRIES, |_| 0), Some("entry limit"));
    }
}
