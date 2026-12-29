//! `nadb go-on`: a person gives nodes up that will not come back with their
//! files, and the others go on without what only those had (docs/02 §5).
//!
//! It looks first, and says what can be lost. What it prints then has a code
//! that is made from what every node that answers said of itself, with a
//! number made up at each start. Each node checks it against itself before it
//! does anything: after a restart, a new entry or another node that answers,
//! the code is worth nothing. The permission is only in memory. So no script,
//! service or file can hold it.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nadb_core::{Index, NodeId, NodeKind, Term};

use crate::cluster::Member;
use crate::field;

/// This start of the node.
pub fn start() -> u32 {
    static START: OnceLock<u32> = OnceLock::new();
    *START.get_or_init(|| crate::link::random().map_or(std::process::id(), u32::from_le_bytes))
}

/// What a node that answers says of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub id: NodeId,
    /// It crashed and is not in step yet.
    pub crashed: bool,
    pub start: u32,
    pub term: Term,
    pub last: (Term, Index),
}

impl Line {
    fn text(&self) -> String {
        format!("{}:{}:{}:{}:{}:{}", self.id, if self.crashed { "crashed" } else { "up" }, self.start, self.term, self.last.0, self.last.1)
    }
    fn read(s: &str) -> Option<Line> {
        let w: Vec<&str> = s.split(':').collect();
        let [id, how, start, term, lt, li] = w[..] else { return None };
        let crashed = match how {
            "crashed" => true,
            "up" => false,
            _ => return None,
        };
        Some(Line { id: id.parse().ok()?, crashed, start: start.parse().ok()?, term: term.parse().ok()?, last: (lt.parse().ok()?, li.parse().ok()?) })
    }
}

fn list(lines: &[Line]) -> String {
    lines.iter().map(Line::text).collect::<Vec<_>>().join(",")
}

/// Typed by a person, so short; it guards against a mistake, not an attack.
fn code(members: &[(NodeId, NodeKind)], lines: &[Line]) -> String {
    let all: Vec<String> = members.iter().map(|(i, k)| format!("{i}{}", if *k == NodeKind::Data { "D" } else { "W" })).collect();
    let h = nadb_sql::hashfn::sha256(format!("nadb go-on 1\n{}\n{}", all.join(","), list(lines)).as_bytes());
    let hex: String = h[..5].iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}", &hex[..4], &hex[4..8], &hex[8..])
}

/// Those that do not answer.
fn given_up(members: &[(NodeId, NodeKind)], lines: &[Line]) -> Vec<NodeId> {
    members.iter().map(|m| m.0).filter(|i| lines.iter().all(|l| l.id != *i)).collect()
}

/// May these go on without the others? The best log among them, which is the
/// bar for their votes; or why not.
fn judge(members: &[(NodeId, NodeKind)], lines: &[Line]) -> Result<(Term, Index), String> {
    let maj = members.len() / 2 + 1;
    let data = |l: &&Line| members.contains(&(l.id, NodeKind::Data));
    let known = lines.iter().enumerate().all(|(n, l)| members.iter().any(|m| m.0 == l.id) && lines[..n].iter().all(|o| o.id != l.id));
    if !known {
        return Err("that is another cluster".into());
    }
    let gone = given_up(members, lines);
    if gone.is_empty() {
        return Err("Every node answers, so none has to be given up. If nobody leads for more than half a minute, see their logs".into());
    }
    if lines.len() < maj {
        return Err(format!(
            "Only {} of {} nodes answer with their files, and it takes {maj} to go on. This command cannot help here. Nothing is thrown away: keep the directory of every node. Start every node that still has its files; each one brings back what it had",
            lines.len(), members.len()
        ));
    }
    let crashed = lines.iter().filter(|l| l.crashed).count();
    if !lines.iter().filter(data).any(|l| l.crashed) {
        return Err("None of the nodes that answer waits for another one: they are a majority and elect a Peacekeeper by themselves. If they do not within half a minute, see their logs".into());
    }
    if crashed >= maj || lines.len() - crashed > (members.len() - 1) / 2 {
        return Err("The nodes that answer are enough to go on by themselves, within about 10 s. Look again then".into());
    }
    let best = |of: &mut dyn Iterator<Item = &Line>| of.map(|l| l.last).max().unwrap_or((0, 0));
    let (rows, all) = (best(&mut lines.iter().filter(data)), best(&mut lines.iter()));
    if all > rows {
        return Err(format!(
            "The witness knows of entries up to {}, and no data node that answers has them: they may have been confirmed, and a node that does not answer ({}) may have their rows. This command does not give them up. See nadb log compare, and docs/02-write-path.md, part 5",
            all.1, names(&gone)
        ));
    }
    Ok(rows)
}

fn names(v: &[NodeId]) -> String {
    crate::waiting::nodes(v)
}

/// What a node is asked by `GOON CHECK|DO <code> <list>`.
#[derive(Debug, PartialEq)]
pub struct Asked {
    pub really: bool,
    code: String,
    lines: Vec<Line>,
}

pub fn read(line: &str) -> Option<Asked> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let [_, how, code, list] = w[..] else { return None };
    let really = match how {
        "CHECK" => false,
        "DO" => true,
        _ => return None,
    };
    Some(Asked { really, code: code.into(), lines: list.split(',').map(Line::read).collect::<Option<_>>()? })
}

/// Node `me` looks for itself: is that how it is? `led`: a Peacekeeper was
/// here a moment ago; `heard`: who said something just now. Gives the bar.
pub fn allowed(a: &Asked, me: &Line, members: &[(NodeId, NodeKind)], led: bool, heard: &[NodeId]) -> Result<(Term, Index), String> {
    if a.code != code(members, &a.lines) || !a.lines.contains(me) {
        return Err(format!("node {} is not as it was when that code was made", me.id));
    }
    if led {
        return Err(format!("node {} has or had a Peacekeeper just now", me.id));
    }
    let gone = given_up(members, &a.lines);
    if let Some(up) = heard.iter().find(|h| gone.contains(h)) {
        return Err(format!("node {} hears node {up}, which is to be given up: it runs", me.id));
    }
    judge(members, &a.lines)
}

/// Said in the log of each node that is asked to do it.
pub fn log(a: &Asked, members: &[(NodeId, NodeKind)]) {
    eprintln!("nadb: a person gave up {} (nadb go-on, code {}): this node goes on with what the others have, {}", names(&given_up(members, &a.lines)), a.code, list(&a.lines));
}

/// The table, what can be lost, and how to go on.
fn told(c: &[Member], members: &[(NodeId, NodeKind)], lines: &[Line], silent: &[(NodeId, String)]) -> Result<String, String> {
    let mut out = format!("{:<5} {:<8} {:>10} {:>9}  {}\n", "node", "kind", "last entry", "its term", "state");
    for m in c {
        let kind = if m.kind == NodeKind::Data { "data" } else { "witness" };
        let (li, lt, state) = match lines.iter().find(|l| l.id == m.id) {
            Some(l) => (l.last.1.to_string(), l.last.0.to_string(), if l.crashed { "crashed, is back, and waits" } else { "has not crashed" }.to_string()),
            None => ("?".into(), "?".into(), format!("does not answer ({})", silent.iter().find(|s| s.0 == m.id).map_or("", |s| &s.1))),
        };
        out += &format!("{:<5} {:<8} {:>10} {:>9}  {state}\n", m.id, kind, li, lt);
    }
    let best = judge(members, lines).map_err(|e| format!("{out}\n{e}."))?;
    let ids = |f: &dyn Fn(&&Line) -> bool| lines.iter().filter(f).map(|l| l.id).collect::<Vec<_>>();
    let (gone, crashed) = (given_up(members, lines), ids(&|l| l.crashed));
    let from = ids(&|l| l.last == best && members.contains(&(l.id, NodeKind::Data)));
    let (away, one) = (names(&gone), gone.len() == 1);
    let (has, its, it, files, is) = if one { ("has", "its", "it", "them", "is") } else { ("have", "their", "them", "those files", "are") };
    let which = capital(&names(&crashed));
    let list = gone.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    Ok(format!(
        "{out}
Nobody leads. {which} crashed and may have forgotten writes confirmed from memory.

If {away} still {has} {its} files, start {it} with {files}. That loses the least, and you do not need this command. With the files intact, writes confirmed at `instant` are safe. Recent `default` writes can be missing if {away} also crashed before saving them. Recent `fast` writes can be missing even if only the Peacekeeper crashed.

If those files are gone for good, the others can go on through entry {}, which {} {}.
  - Make sure that {away} {is} stopped. A slow or disconnected node may still have the only copy of a write.
  - You give up any `default` or `fast` writes missing from all the nodes that answer. Nobody can say how many, or whether there are any.
  - Writes confirmed at `instant` are all there.
  - Copy any old directories before restarting a node. When it rejoins, entries that the others lack can be removed.

To go on without {away}:

  nadb go-on --give-up-node {list} --code {}

The code is for exactly this state. After a restart of a node, or when another one answers, it is worth nothing, and you look again.",
        best.1, names(&from), if from.len() == 1 { "has" } else { "have" }, code(members, lines)
    ))
}

fn rejoin(gone: &[NodeId]) -> String {
    if let [id] = gone {
        format!("If node {id} is already getting a copy, let it finish. Otherwise, make sure it is stopped. Copy the old directory of node {id} first if it still exists. Then start node {id} with an empty directory.")
    } else {
        "Copy each old directory first if it still exists. With two or more empty directories, each node waits for the others and none can rebuild.".into()
    }
}

fn capital(s: &str) -> String {
    s[..1].to_uppercase() + &s[1..]
}

/// `nadb go-on [--give-up-node N[,N] --code CODE]`.
pub fn run(c: &[Member], give_up: Option<String>, typed: Option<String>) -> Result<String, String> {
    let members: Vec<_> = c.iter().map(|m| (m.id, m.kind)).collect();
    let (mut lines, mut silent) = (Vec::new(), Vec::new());
    for (m, r) in crate::glance(c, Duration::from_secs(5)) {
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                silent.push((m.id, e.to_string()));
                continue;
            }
        };
        let n = |k| field(&r, k).and_then(|v| v.parse::<u64>().ok());
        if field(&r, "role") == Some("peacekeeper") {
            return Err(format!("Node {} is the Peacekeeper: nothing to give up. See nadb status.", m.id));
        }
        let line = (|| Some(Line { id: m.id, crashed: field(&r, "role")? == "recovering", start: n("start")?.try_into().ok()?, term: n("term")?, last: (n("last_term")?, n("last")?) }))();
        lines.push(line.ok_or(format!("Node {} runs a version that does not know nadb go-on.", m.id))?);
    }
    lines.sort_by_key(|l| l.id);
    let said = told(c, &members, &lines, &silent)?;
    let (give_up, typed) = match (give_up, typed) {
        (None, None) => return Ok(said),
        (Some(g), Some(t)) => (g, t),
        _ => return Err("--give-up-node and --code belong together. nadb go-on alone says both".into()),
    };
    let mut named: Vec<NodeId> = give_up.split(',').map(|w| w.trim().parse().map_err(|_| "--give-up-node takes the number of a node, or several with commas".to_string())).collect::<Result<_, _>>()?;
    named.sort_unstable();
    let mut gone = given_up(&members, &lines);
    gone.sort_unstable();
    if named != gone || typed != code(&members, &lines) {
        return Err("Nothing was done: the code, or the node, is not that of the state now. Look again: nadb go-on".into());
    }
    let crashed: Vec<&Member> = c.iter().filter(|m| m.kind == NodeKind::Data && lines.iter().any(|l| l.id == m.id && l.crashed)).collect();
    // All look first: none begins if another one says no.
    for (how, whom) in [("CHECK", c.iter().filter(|m| !gone.contains(&m.id)).collect()), ("DO", crashed)] {
        for m in whom {
            let r = crate::request(&m.client_addr(), &format!("GOON {how} {typed} {}", list(&lines))).map_err(|e| format!("node {} does not answer: {e}", m.id));
            let no = match &r {
                Ok(r) if field(r, "ok") == Some("true") => continue,
                Ok(r) => field(r, "error").unwrap_or("it says nothing of use").to_string(),
                Err(e) => e.clone(),
            };
            if how == "CHECK" {
                return Err(format!("Nothing was done: {no}. Look again: nadb go-on"));
            }
            println!("Not done by node {}: {no}.", m.id);
        }
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        if let Some(l) = crate::find_leader(c) {
            return Ok(format!("The cluster goes on without {}: node {} is the Peacekeeper. nadb status says so until somebody has seen it (nadb status --seen).\n{}", names(&gone), l.id, rejoin(&gone)));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("The nodes were told to go on, but nobody leads after 30 s. See nadb status and the logs, and look again: nadb go-on".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: NodeKind = NodeKind::Data;
    const W: NodeKind = NodeKind::Witness;

    fn line(id: NodeId, crashed: bool, last: Index) -> Line {
        Line { id, crashed, start: 70 + id as u32, term: 2, last: (1, last) }
    }

    fn preview(n: NodeId, lines: &[Line]) -> Result<String, String> {
        let members: Vec<_> = (0..n).map(|id| (id, D)).collect();
        let cluster: Vec<_> = members.iter().map(|&(id, kind)| Member { id, kind, host: String::new(), peer_port: 0, client_port: 0 }).collect();
        let silent: Vec<_> = given_up(&members, lines).into_iter().map(|id| (id, "timeout".into())).collect();
        told(&cluster, &members, lines, &silent)
    }

    #[test]
    fn node_two_does_not_answer() {
        let said = preview(3, &[line(0, true, 5), line(1, false, 9)]).unwrap();
        assert_eq!(said.split("\n\n").nth(2).unwrap(), "If node 2 still has its files, start it with them. That loses the least, and you do not need this command. With the files intact, writes confirmed at `instant` are safe. Recent `default` writes can be missing if node 2 also crashed before saving them. Recent `fast` writes can be missing even if only the Peacekeeper crashed.");
        assert!(said.contains("Make sure that node 2 is stopped."));
        assert!(said.contains("nadb go-on --give-up-node 2 --code "));
    }

    #[test]
    fn node_two_answers_but_is_behind() {
        let said = preview(3, &[line(0, true, 5), line(1, false, 9), line(2, false, 4)]).unwrap_err();
        let (table, advice) = said.split_once("\n\n").unwrap();
        assert_eq!(table.lines().last().unwrap().split_whitespace().collect::<Vec<_>>(), ["2", "data", "4", "1", "has", "not", "crashed"]);
        assert_eq!(advice, "Every node answers, so none has to be given up. If nobody leads for more than half a minute, see their logs.");
    }

    #[test]
    fn two_of_five_do_not_answer() {
        let said = preview(5, &[line(0, true, 5), line(1, false, 9), line(2, false, 7)]).unwrap();
        assert_eq!(said.split("\n\n").nth(2).unwrap(), "If nodes 3 and 4 still have their files, start them with those files. That loses the least, and you do not need this command. With the files intact, writes confirmed at `instant` are safe. Recent `default` writes can be missing if nodes 3 and 4 also crashed before saving them. Recent `fast` writes can be missing even if only the Peacekeeper crashed.");
        assert!(said.contains("Make sure that nodes 3 and 4 are stopped."));
        assert!(said.contains("nadb go-on --give-up-node 3,4 --code "));
    }

    #[test]
    fn who_may_go_on() {
        let three = [(0, D), (1, D), (2, D)];
        let two_one = [(0, D), (1, D), (2, W)];
        let five = [(0, D), (1, D), (2, D), (3, D), (4, W)];
        assert_eq!(judge(&three, &[line(0, true, 5), line(1, false, 9)]), Ok((1, 9)));
        assert_eq!(judge(&two_one, &[line(0, true, 9), line(2, false, 9)]), Ok((1, 9)));
        assert_eq!(judge(&five, &[line(0, true, 5), line(1, true, 7), line(2, false, 6)]), Ok((1, 7)));
        for (members, lines, why) in [
            (&three[..], vec![line(1, true, 9)], "Only 1 of 3"),
            (&three, vec![line(0, true, 5), line(1, false, 9), line(2, false, 9)], "Every node answers"),
            (&three, vec![line(0, false, 5), line(1, false, 9)], "None of the nodes"),
            (&three, vec![line(0, true, 5), line(1, true, 9)], "by themselves"),
            (&five, vec![line(0, true, 5), line(1, false, 9), line(2, false, 9), line(3, false, 9)], "by themselves"),
            (&two_one, vec![line(0, true, 5), line(2, false, 9)], "The witness knows of entries up to 9"),
            (&three, vec![line(0, true, 5), line(7, false, 9)], "another cluster"),
            (&three, vec![line(0, true, 5), line(0, true, 5)], "another cluster"),
        ] {
            let said = judge(members, &lines).unwrap_err();
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn a_node_believes_only_what_it_sees() {
        let three = [(0, D), (1, D), (2, D)];
        let lines = vec![line(0, true, 5), line(1, false, 9)];
        let ask = |c: &str| read(&format!("GOON DO {c} {}", list(&lines))).unwrap();
        let good = ask(&code(&three, &lines));
        assert!(good.really && good.lines == lines);
        let me = &lines[0];
        assert_eq!(allowed(&good, me, &three, false, &[1]), Ok((1, 9)));
        assert!(allowed(&ask("0000-0000-00"), me, &three, false, &[1]).is_err());
        assert!(allowed(&good, me, &three, true, &[1]).unwrap_err().contains("Peacekeeper"));
        assert!(allowed(&good, me, &three, false, &[1, 2]).unwrap_err().contains("hears node 2"));
        // Started again, another entry, another term, in step again; another cluster.
        for other in [Line { start: 1, ..me.clone() }, Line { last: (1, 6), ..me.clone() }, Line { term: 3, ..me.clone() }, Line { crashed: false, ..me.clone() }] {
            assert!(allowed(&good, &other, &three, false, &[1]).is_err(), "{other:?}");
        }
        assert!(allowed(&good, me, &[(0, D), (1, D), (2, W)], false, &[1]).is_err());
        for bad in ["GOON", "GOON DO x", "GOON MAYBE x 0:up:1:1:1:1", "GOON DO x 0:up:1:1:1", "GOON DO x 0:down:1:1:1:1"] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }
}
