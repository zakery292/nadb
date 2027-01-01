//! One reading of the configured members, shared by nadb status and the
//! signed-in console. Only the presentation (table suffixes or a list) differs.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nadb_core::{NodeId, NodeKind};
use crate::cluster::Member;
use crate::mysql::{parse_json, J};

pub type Row = (Member, std::io::Result<String>);

#[derive(Default)]
pub struct Report {
    pub notes: Vec<String>,
    pub work: Vec<(String, bool)>,
    // Keep the command's table machine-readable, including "votes in" and
    // "behind by" which other commands and scripts look for.
    row: BTreeMap<NodeId, Vec<String>>,
    votes_in: BTreeMap<NodeId, f64>,
}

impl Report {
    pub fn suffix(&self, id: NodeId) -> String {
        let mut suffix: String = self.row.get(&id).into_iter().flatten().map(|s| format!("  ({s})")).collect();
        if let Some(seconds) = self.votes_in.get(&id) {
            suffix.push_str(&format!("  (votes in {seconds:.1} s)"));
        }
        suffix
    }

    fn warnings(&self) -> Vec<String> {
        let mut warnings = self.notes.clone();
        for (id, words) in &self.row {
            warnings.push(format!("Node {id}: {}", words.join(", ")));
        }
        for (id, seconds) in &self.votes_in {
            warnings.push(format!("Node {id} has just started and may vote again in {seconds} s. If another node fails now, nobody may be able to lead."));
        }
        warnings.extend(self.work.iter().filter(|w| w.1).map(|w| w.0.clone()));
        warnings
    }

    pub fn read(rows: &[Row]) -> Report {
        let mut out = Report::default();
        let mut went_on = Vec::new();
        let one_data = rows.iter().filter(|(m, _)| m.kind == NodeKind::Data).count() == 1;
        let leader_last = rows.iter().filter_map(|(_, r)| r.as_deref().ok())
            .filter(|r| crate::field(r, "role") == Some("peacekeeper"))
            .filter_map(|r| crate::field(r, "last")?.parse::<u64>().ok()).max();
        for (member, answer) in rows {
            let id = member.id;
            let mut warn = |s: String| out.row.entry(id).or_default().push(s);
            let Some(j) = answer.as_deref().ok().and_then(parse_json).filter(|j| j.get("ok") == Some(&J::Bool(true))) else {
                warn("no status available".into());
                continue;
            };
            let number = |k| j.get(k).and_then(J::str).and_then(|v| v.parse::<u64>().ok());
            let text = |k| j.get(k).and_then(J::str).filter(|v| !v.is_empty());
            for k in ["one_copy_says", "waits"] {
                if let Some(note) = text(k).filter(|w| !out.notes.iter().any(|n| n == *w)) {
                    out.notes.push(note.to_owned());
                }
            }
            if let Some(says) = text("copy_no_room_says") {
                out.notes.push(format!("Node {id}: {says}"));
            }
            if let Some(error) = text("went_on_error") {
                out.notes.push(format!("node {id}: {error}"));
            }
            if let Some(how) = text("short_rows").filter(|h| *h != "go") {
                out.notes.push(format!("node {id}: nadb short-rows {how} holds until its next start"));
            }
            if let Some(last) = number("went_on").filter(|v| *v > 0) {
                went_on.push((id, last, number("went_on_times").unwrap_or(1).max(1)));
            }
            let sys = j.get("sys");
            if sys.and_then(|s| s.get("disk_low")) == Some(&J::Bool(true)) {
                let mb = |k| sys.and_then(|s| s.get(k)).map_or(0, J::u64) >> 20;
                out.notes.push(format!("Node {id}: disk nearly full. {} MiB free, {} MiB must stay free. New data is refused until there is room.", mb("fs_free_bytes"), mb("disk_least_bytes")));
            }
            for step in crate::steps::from_json(&j).into_iter().flatten() {
                if let Some(line) = step.line() {
                    out.work.push((format!("node {id}: {line}"), step.trouble().is_some()));
                }
            }
            if let (Some(l), Some(a)) = (leader_last, number("applied")) {
                if member.kind == NodeKind::Data && l > a {
                    warn(format!("behind by {}", l - a));
                }
            }
            if let Some(ms) = number("votes_in_ms").filter(|ms| *ms > 0) {
                // A positive wait must never be displayed as zero.
                out.votes_in.insert(id, ms.div_ceil(100) as f64 / 10.0);
            }
            if member.kind == NodeKind::Data && one_data {
                warn("one copy".into());
            } else if text("role") == Some("peacekeeper") {
                match j.get("one_copy") {
                    Some(J::Num(v)) if v == "0" => {}
                    Some(J::Num(v)) if v == "1" => {
                        if text("one_copy_says").is_none() {
                            warn("only one copy of new data".into());
                        }
                    }
                    _ => warn("not known yet if there are two copies".into()),
                }
            }
        }
        out.notes.extend(crate::waiting::told_by(&went_on));
        out
    }
}

// Many tabs should cost one round of requests. This runs only on HTTP
// workers. A missing member cannot hold the event loop or any status poll.
pub fn page(members: &[Member], target: Option<&str>) -> String {
    use crate::json::{obj, J};
    static LAST: Mutex<Option<(Instant, Arc<Vec<Row>>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if last.as_ref().is_none_or(|(at, _)| at.elapsed() >= Duration::from_millis(750)) {
        let rows = crate::glance(members, crate::GLANCE);
        *last = Some((Instant::now(), Arc::new(rows)));
    }
    let rows = last.as_ref().unwrap().1.clone();
    drop(last);
    let warnings: Vec<J> = Report::read(&rows).warnings().into_iter().map(J::from).collect();
    let nodes: Vec<_> = rows.iter().map(|(m, r)| crate::install::Seen {
        id: m.id.into(), data: m.kind == NodeKind::Data, status: r.as_ref().ok().filter(|s| crate::field(s, "ok") == Some("true")).cloned(),
    }).collect();
    let upgrade = crate::upgrade::checklist(&nodes, target);
    obj([("ok", true.into()), ("warnings", warnings.into()), ("upgrade", upgrade)]).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(a: &str, b: &str) -> Vec<Row> {
        [a, b].into_iter().enumerate().map(|(i, s)| (Member {
            id: i as NodeId, kind: NodeKind::Data, host: String::new(), peer_port: 0, client_port: 0,
        }, Ok(s.into()))).collect()
    }

    #[test]
    fn table_and_warnings_come_from_the_same_reading() {
        let leader = r#"{"ok":true,"role":"peacekeeper","last":40,"applied":40,"one_copy":1,"one_copy_says":"Only one copy of new data","went_on":30,"went_on_times":2,"waits":"waiting for a majority"}"#;
        let other = r#"{"ok":true,"role":"follower","applied":31,"votes_in_ms":3200,"sys":{"up_seconds":4,"disk_low":true,"fs_free_bytes":1048576,"disk_least_bytes":4194304},"went_on":30,"went_on_error":"not saved","copy_no_room":2,"copy_no_room_says":"No room for a copy","steps":[{"name":"index","still_ms":60001},{"name":"other","failed":"read failed","over":true}]}"#;
        let r = Report::read(&rows(leader, other));
        let all = r.warnings().join("\n");
        assert_eq!(r.suffix(1), "  (behind by 9)  (votes in 3.2 s)");
        for word in ["Only one copy", "waiting for a majority", "not saved", "2 times", "status --seen", "behind by 9", "may vote again in 3.2 s", "disk nearly full", "stands still", "read failed", "Node 1: No room for a copy"] {
            assert!(all.contains(word), "{word} missing in {all}");
        }
        assert_eq!(all.matches("status --seen").count(), 1);
    }

    #[test]
    fn only_a_running_vote_countdown_is_a_warning() {
        let steady = r#"{"ok":true,"role":"peacekeeper","one_copy":0}"#;
        let read = |ms| Report::read(&rows(steady, &format!(r#"{{"ok":true,"role":"follower","votes_in_ms":{ms},"sys":{{"up_seconds":7}}}}"#)));
        let running = read(2300);
        assert_eq!(running.suffix(1), "  (votes in 2.3 s)");
        assert_eq!(running.warnings(), ["Node 1 has just started and may vote again in 2.3 s. If another node fails now, nobody may be able to lead."]);
        assert!(read(1).warnings()[0].contains("in 0.1 s."));
        assert!(read(12000).warnings()[0].contains("in 12 s."));
        assert!(read(0).warnings().is_empty());
        assert!(read(0).suffix(1).is_empty());
    }

    #[test]
    fn ordinary_work_is_not_a_warning_and_missing_information_is_not_success() {
        let ok = r#"{"ok":true,"role":"peacekeeper","last":1,"applied":1,"one_copy":0,"steps":[{"name":"index","still_ms":60000}]}"#;
        let mut pair = rows(ok, r#"{"ok":true,"role":"follower","applied":1}"#);
        let clean = Report::read(&pair);
        assert_eq!(clean.work.len(), 1);
        assert!(clean.warnings().is_empty());
        pair[1].1 = Err(std::io::Error::other("down"));
        assert!(!Report::read(&pair).warnings().is_empty());
        pair.pop();
        assert!(Report::read(&pair).suffix(0).contains("one copy"));
    }
}
