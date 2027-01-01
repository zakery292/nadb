//! Long work beside the use of the node (`nadb_store::steps`): started here,
//! told in the log and in STATUS, and shown by `nadb status` and at the end
//! of `nadb upgrade`.

use std::fmt::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nadb_store::apart::{self, Pace};
use nadb_store::steps::{self, Step};
use nadb_store::Store;

use crate::mysql::J;
use crate::server::esc;

pub fn gb(bytes: u64) -> String {
    if bytes < 1 << 30 { format!("{:.1} MB", bytes as f64 / 1048576.0) } else { format!("{:.2} GB", bytes as f64 / 1073741824.0) }
}

/// For the table files from before each said which of its blocks part two
/// keys: work it out, on a thread of its own, slower than all else. A start
/// goes on with those that are missing. Before the store's folder is changed
/// for another, it has to be stopped and to have ended.
pub fn old_files(store: &Store, dir: PathBuf) -> apart::Work {
    let mut told = None;
    apart::start(&dir, store.without_parts(), Pace::default(), crate::prio::background, move |s| {
        if let Some(line) = line(s, &mut told) {
            eprintln!("nadb: {line}");
        }
    })
    .unwrap_or_else(|e| {
        crate::server::no_thread("old-files", &e);
        apart::Work::default()
    })
}

/// The short form of a row, for the companion of its table file. Of rows
/// only: index 0, and not of the catalog.
pub fn shorten(key: &[u8], val: &[u8], cut: &mut dyn FnMut(usize)) -> Option<Vec<u8>> {
    if key.get(4..6) != Some(&[0, 0]) || key[..4] == [0; 4] {
        return None;
    }
    nadb_sql::value::shorten(val, cut)
}

/// Companions for the table files that have none (`nadb_store::slim`), a
/// tenth of the time however busy the node is. To be asked again and again:
/// some new files get theirs only here. `first`: since the store was opened;
/// then it is told how far it is, as for `old_files`.
pub fn slim_files(store: &Store, dir: PathBuf, first: bool) -> apart::Work {
    let mut told = None;
    let say = move |s: &Step| {
        if let Some(line) = line(s, &mut told) {
            eprintln!("nadb: {line}");
        }
    };
    nadb_store::slim::start(&dir, store.without_slim(), Pace::default(), crate::prio::background, first, say, |said| eprintln!("nadb: {said}")).unwrap_or_else(|e| {
        crate::server::no_thread("slim-files", &e);
        apart::Work::default()
    })
}

/// What the log says of a step: its beginning, each tenth, each error, its
/// end. `told`: the tenth that was told, and how many errors.
fn line(s: &Step, told: &mut Option<(u64, u64)>) -> Option<String> {
    let now = (if s.over { 10 } else { (s.part() / 100).min(9) }, s.errors);
    let had = told.replace(now);
    if had == Some(now) {
        return None;
    }
    let far = format!("{} of {} files, {} of {}", s.files, s.of_files, gb(s.bytes), gb(s.of_bytes));
    Some(match (&had, &s.last) {
        (None, _) => format!("{}: begins beside normal use, {} files ({}) of an older nadb to read once; nadb status shows how far it is", s.name, s.of_files, gb(s.of_bytes)),
        (Some((_, f)), Some(e)) if *f != s.errors => format!("{}: could not be done: {}", s.name, e),
        _ if s.over && s.failed.is_some() => format!("{}: ended, not all could be done: {}", s.name, far),
        _ if s.over => format!("{}: done, {} files", s.name, s.files),
        _ => format!("{}: {} %, {}", s.name, s.part() / 10, far),
    })
}

/// `nadb short-rows`: the making of companions on this node, until its next
/// start. False: no such word.
pub fn short_rows(how: &str) -> bool {
    let Some((_, m, says)) = MAKING.iter().find(|m| m.0 == how) else { return false };
    eprintln!("nadb: {}: {says}, by nadb short-rows, until the next start of this node", nadb_store::slim::STEP);
    nadb_store::slim::set_making(*m);
    true
}

use nadb_store::slim::Making;
const MAKING: [(&str, Making, &str); 3] = [
    ("stop", Making::Stopped, "no more are made; those there are stay in use"),
    ("go", Making::Usual, "made for older files in a tenth of the time"),
    ("faster", Making::Faster, "made for older files in half of the time"),
];

/// For STATUS: what `nadb short-rows` said last (`go` if nothing).
pub fn making() -> &'static str {
    let now = nadb_store::slim::making();
    MAKING.iter().find(|m| m.1 == now).map_or("go", |m| m.0)
}

/// For STATUS.
pub fn json() -> String {
    let mut o = String::from("[");
    for s in steps::list() {
        let _ = write!(
            o,
            "{}{{\"name\":\"{}\",\"files\":{},\"of_files\":{},\"bytes\":{},\"of_bytes\":{},\"still_ms\":{},\"left_s\":{},\"over\":{},\"errors\":{},\"failed\":{}}}",
            if o.len() > 1 { "," } else { "" },
            esc(s.name), s.files, s.of_files, s.bytes, s.of_bytes,
            s.moved.elapsed().as_millis(),
            s.left().map_or("null".into(), |d| d.as_secs().to_string()),
            s.over,
            s.errors,
            s.failed.as_ref().map_or("null".into(), |f| format!("\"{}\"", esc(f))),
        );
    }
    o + "]"
}

// ---------- for who looks ----------

/// A step as STATUS tells it.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    name: String,
    files: u64,
    of_files: u64,
    bytes: u64,
    of_bytes: u64,
    still_ms: u64,
    left_s: Option<u64>,
    over: bool,
    errors: u64,
    failed: Option<String>,
}

/// So long without a step further is not a rest any more.
const STILL_MS: u64 = 60_000;

/// What the answer of STATUS says of them; None: nothing, as an error or an
/// older nadb.
pub fn read(status: &str) -> Option<Vec<Shown>> {
    let j = crate::mysql::parse_json(status)?;
    from_json(&j)
}

pub(crate) fn from_json(j: &J) -> Option<Vec<Shown>> {
    let Some(J::Arr(list)) = j.get("steps") else { return None };
    let text = |x: &J, k: &str| x.get(k).and_then(J::str).map(str::to_string);
    let n = |x: &J, k: &str| x.get(k).map_or(0, J::u64);
    Some(list.iter().map(|x| Shown {
        name: text(x, "name").unwrap_or_default(),
        files: n(x, "files"),
        of_files: n(x, "of_files"),
        bytes: n(x, "bytes"),
        of_bytes: n(x, "of_bytes"),
        still_ms: n(x, "still_ms"),
        left_s: text(x, "left_s").and_then(|s| s.parse().ok()),
        over: matches!(x.get("over"), Some(J::Bool(true))),
        errors: n(x, "errors"),
        failed: text(x, "failed"),
    }).collect())
}

fn time(s: u64) -> String {
    match s {
        0..90 => format!("{} s", s.max(1)),
        90..5400 => format!("{} min", (s + 30) / 60),
        5400..172_800 => format!("{} h", (s + 1800) / 3600),
        _ => format!("{} days", (s + 43_200) / 86_400),
    }
}

impl Shown {
    fn percent(&self) -> u64 {
        if self.over && self.failed.is_none() || self.of_bytes == 0 { 100 } else { (self.bytes as u128 * 100 / self.of_bytes as u128).min(99) as u64 }
    }

    fn far(&self) -> String {
        format!("{:>3} %  {} of {} files, {} of {}", self.percent(), self.files, self.of_files, gb(self.bytes), gb(self.of_bytes))
    }

    /// Why it does not go on as it should, if so.
    pub(crate) fn trouble(&self) -> Option<String> {
        match &self.failed {
            Some(e) => Some(format!("could not be done: {e}{}", if self.errors > 1 { format!(". ({} errors in all: the log of the node has each)", self.errors) } else { String::new() })),
            None if !self.over && self.still_ms > STILL_MS => Some(format!("stands still for {}: the disk does not answer a read or a write. Look at the log of the node and at the disk", time(self.still_ms / 1000))),
            None => None,
        }
    }

    fn left(&self) -> String {
        self.left_s.filter(|_| !self.over).map_or(String::new(), |s| format!(", about {} left", time(s)))
    }

    /// One line; None: it is done, and there is nothing to say.
    pub fn line(&self) -> Option<String> {
        if self.over && self.failed.is_none() {
            return None;
        }
        Some(format!("{}: {}{}{}", self.name, self.far().trim_start(), self.left(), self.trouble().map_or(String::new(), |t| format!("; {t}"))))
    }

    /// For a terminal, to be drawn over the last one.
    fn bar(&self) -> String {
        const WIDE: u64 = 24;
        let full = (self.percent() * WIDE / 100) as usize;
        format!("[{}{}] {}{}", "#".repeat(full), "-".repeat(WIDE as usize - full), self.far(), self.left())
    }
}

/// Show on a terminal how far the node at `addr` is, until it is done, or
/// `stop`. This only looks. What to say at the end.
pub fn show(addr: &str, stop: &std::sync::atomic::AtomicBool, out: &mut impl std::io::Write) -> String {
    show_of(|| crate::request_wait(addr, "STATUS", Duration::from_secs(2)).map_err(|e| e.to_string()), stop, out)
}

/// So long without an answer that says it.
const PATIENCE: Duration = if cfg!(test) { Duration::from_millis(700) } else { Duration::from_secs(15) };

fn show_of(mut ask: impl FnMut() -> Result<String, String>, stop: &std::sync::atomic::AtomicBool, out: &mut impl std::io::Write) -> String {
    let (mut heard, mut named, mut told) = (Instant::now(), String::new(), None);
    let mut all_done = true;
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return "\nThe work goes on in the node. nadb status shows how far it is.".into();
        }
        match ask().map(|s| read(&s).ok_or(s)) {
            Ok(Ok(list)) => {
                heard = Instant::now();
                let Some(s) = list.iter().find(|s| !s.over).or(list.last()) else {
                    // (Started anew meanwhile, with nothing left to do.)
                    return "Done.".into();
                };
                if s.name != named {
                    let _ = writeln!(out, "{}{}", if named.is_empty() { "" } else { "\n" }, s.name);
                    named.clone_from(&s.name);
                }
                let _ = write!(out, "\r\x1b[K{}", s.bar());
                // (Said once; a new reason again.)
                let trouble = s.trouble();
                let kind = |t: &Option<String>| t.as_ref().map(|t| t.split(':').next().unwrap_or("").chars().filter(|c| !c.is_ascii_digit()).collect::<String>() + s.failed.as_deref().unwrap_or(""));
                if let Some(t) = trouble.as_ref().filter(|_| kind(&trouble) != told) {
                    let _ = writeln!(out, "\nThis {t}.");
                }
                told = kind(&trouble);
                let _ = out.flush();
                all_done &= s.failed.is_none();
                if list.iter().all(|s| s.over) {
                    return if all_done { "\nDone.".into() } else { "\nEnded. Not all of it could be done, see above.".into() };
                }
            }
            Ok(Err(s)) if heard.elapsed() > PATIENCE => {
                return format!("\nHow far it is is NOT KNOWN: the node answers, but does not say it ({}). Look at nadb status and at the log of the node.", s.trim().chars().take(120).collect::<String>());
            }
            Err(e) if heard.elapsed() > PATIENCE => {
                return format!("\nThe node does not answer any more ({e}), so how far it is cannot be shown. Look at nadb status and at the log of the node.");
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_person_sees() {
        let status = |more: &str| read(&format!(r#"{{"ok":true,"steps":[{{"name":"work","files":7,"of_files":16,"bytes":2147483648,"of_bytes":4294967296,{more}}}]}}"#)).unwrap().remove(0);
        let s = status(r#""still_ms":20,"left_s":200,"over":false,"failed":null"#);
        assert_eq!(s.line().unwrap(), "work: 50 %  7 of 16 files, 2.00 GB of 4.00 GB, about 3 min left");
        assert_eq!(s.bar(), "[############------------]  50 %  7 of 16 files, 2.00 GB of 4.00 GB, about 3 min left");
        // Not yet known: not said.
        assert_eq!(status(r#""still_ms":20,"left_s":null,"over":false,"failed":null"#).line().unwrap(), "work: 50 %  7 of 16 files, 2.00 GB of 4.00 GB");
        assert_eq!(status(r#""still_ms":99999999,"left_s":null,"over":true,"failed":null"#).line(), None);
        let still = status(r#""still_ms":125000,"left_s":200,"over":false,"failed":null"#).line().unwrap();
        assert!(still.contains("stands still for 2 min: the disk"), "{still}");
        for over in ["true", "false"] {
            let bad = status(&format!(r#""still_ms":1,"left_s":null,"over":{over},"failed":"000002.sst: block 3: bad""#)).line().unwrap();
            assert!(bad.contains("could not be done: 000002.sst: block 3: bad"), "{bad}");
        }
        assert!(read("{}").is_none() && read("no").is_none() && read(r#"{"steps":[]}"#).is_some_and(|l| l.is_empty()));
        assert_eq!([1, 89, 90, 5399, 5400, 172_800].map(time), ["1 s", "89 s", "2 min", "90 min", "2 h", "2 days"]);
    }

    #[test]
    fn a_serious_error_stays_in_sight() {
        let now = Instant::now();
        let mut s = Step { name: "work", files: 0, of_files: 9, bytes: 0, of_bytes: 9, began: now, moved: now, over: false, failed: None, serious: false, errors: 0, last: None };
        let (mut told, mut log) = (None, vec![]);
        log.extend(line(&s, &mut told));
        for (serious, e) in [(false, "no room 1"), (true, "DAMAGED 2"), (false, "no room 3"), (true, "DAMAGED 4")] {
            s.fail(serious, e.into());
            log.extend(line(&s, &mut told));
        }
        assert_eq!((s.failed.as_deref(), s.serious, s.errors), (Some("DAMAGED 2"), true, 4));
        assert!(log.len() == 5 && log[3].contains("no room 3") && log[4].contains("DAMAGED 4"), "{log:#?}");
        let seen = read(r#"{"steps":[{"name":"work","of_files":9,"of_bytes":9,"over":false,"errors":4,"failed":"DAMAGED 2"}]}"#).unwrap()[0].line().unwrap();
        assert!(seen.contains("DAMAGED 2. (4 errors in all"), "{seen}");
    }

    #[test]
    fn what_is_not_known_is_not_called_done() {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let end = |answers: &[&str]| {
            let mut n = 0;
            show_of(|| { n += 1; Ok(answers[(n - 1).min(answers.len() - 1)].to_string()) }, &stop, &mut Vec::new())
        };
        let step = r#"{"ok":true,"steps":[{"name":"w","files":1,"of_files":2,"bytes":1,"of_bytes":2,"over":false,"failed":null}]}"#;
        for bad in [r#"{"ok":false,"error":"busy"}"#, r#"{"ok":true,"node":1}"#, "what"] {
            for first in [bad, step] {
                let e = end(&[first, bad]);
                assert!(e.contains("NOT KNOWN") && !e.contains("Done"), "{e}");
            }
        }
        assert_eq!(end(&[step, r#"{"error":"busy"}"#, &step.replace("\"over\":false", "\"over\":true")]), "\nDone.");
        assert_eq!(end(&[step, r#"{"ok":true,"steps":[]}"#]), "Done.");
    }

    #[test]
    fn status_can_be_read_back() {
        steps::begin("a \"step\"", 3, 300);
        steps::change("a \"step\"", |s| (s.files, s.bytes) = (1, 100));
        let all = read(&format!("{{\"steps\":{}}}", json())).unwrap();
        let s = all.iter().find(|s| s.name == "a \"step\"").unwrap();
        assert!((s.files, s.of_files, s.bytes, s.of_bytes, s.over, s.left_s) == (1, 3, 100, 300, false, None) && s.failed.is_none(), "{s:?}");
    }

    #[test]
    fn the_log_says_each_tenth_once() {
        let now = Instant::now();
        let mut s = Step { name: "work", files: 0, of_files: 2, bytes: 0, of_bytes: 1000, began: now, moved: now, over: false, failed: None, serious: false, errors: 0, last: None };
        let (mut told, mut said) = (None, Vec::new());
        for b in 0..=1000 {
            (s.bytes, s.files) = (b, b / 500);
            if b == 450 {
                s.fail(false, "000001.sst: block 1: bad".into());
            }
            said.extend(line(&s, &mut told));
        }
        s.over = true;
        said.extend(line(&s, &mut told));
        assert_eq!(said.len(), 12, "{said:#?}");
        assert!(said[0].contains("begins") && said[1].starts_with("work: 10 %, 0 of 2 files") && said[5].contains("could not be done: 000001.sst: block 1: bad") && said[11].contains("not all"), "{said:#?}");
    }
}
