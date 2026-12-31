//! Long work beside the use of the node (`nadb_store::steps`): started here,
//! told in the log and in STATUS.

use std::fmt::Write;
use std::path::PathBuf;

use nadb_store::apart::{self, Pace};
use nadb_store::steps::{self, Step};
use nadb_store::Store;

use crate::server::esc;

pub fn gb(bytes: u64) -> String {
    if bytes < 1 << 30 { format!("{:.1} MB", bytes as f64 / 1048576.0) } else { format!("{:.2} GB", bytes as f64 / 1073741824.0) }
}

/// For the table files from before each said which of its blocks part two
/// keys: work it out, on a thread of its own, slower than all else. A start
/// goes on with those that are missing.
pub fn old_files(store: &Store, dir: PathBuf) {
    let tables = store.without_parts();
    if tables.is_empty() {
        return;
    }
    let started = nadb_store::threads::detached(std::thread::Builder::new().name("old-files".into()).stack_size(256 << 10), move || {
        crate::prio::background();
        let mut told = None;
        apart::work_out(&dir, tables, Pace::default(), |s| {
            if let Some(line) = line(s, &mut told) {
                eprintln!("nadb: {line}");
            }
        });
    });
    if let Err(e) = started {
        crate::server::no_thread("old-files", &e);
    }
}

/// What the log says of a step: its beginning, each tenth, each error, its
/// end. `told`: the tenth that was told, and the error.
fn line(s: &Step, told: &mut Option<(u64, Option<String>)>) -> Option<String> {
    let now = (if s.over { 10 } else { (s.part() / 100).min(9) }, s.failed.clone());
    let had = told.replace(now.clone());
    if had.as_ref() == Some(&now) {
        return None;
    }
    let far = format!("{} of {} files, {} of {}", s.files, s.of_files, gb(s.bytes), gb(s.of_bytes));
    Some(match (&had, &s.failed) {
        (None, _) => format!("{}: begins beside normal use, {} files ({}) of an older nadb to read once; nadb status shows how far it is", s.name, s.of_files, gb(s.of_bytes)),
        (Some((_, f)), Some(e)) if f.as_ref() != Some(e) => format!("{}: {} could not be done; the database works as before with it, only slower. It is tried again at the next start", s.name, e),
        _ if s.over && s.failed.is_some() => format!("{}: ended, not all could be done: {}", s.name, far),
        _ if s.over => format!("{}: done, {} files", s.name, s.files),
        _ => format!("{}: {} %, {}", s.name, s.part() / 10, far),
    })
}

/// For STATUS.
pub fn json() -> String {
    let mut o = String::from("[");
    for s in steps::list() {
        let _ = write!(
            o,
            "{}{{\"name\":\"{}\",\"files\":{},\"of_files\":{},\"bytes\":{},\"of_bytes\":{},\"still_ms\":{},\"left_s\":{},\"over\":{},\"failed\":{}}}",
            if o.len() > 1 { "," } else { "" },
            esc(s.name), s.files, s.of_files, s.bytes, s.of_bytes,
            s.moved.elapsed().as_millis(),
            s.left().map_or("null".into(), |d| d.as_secs().to_string()),
            s.over,
            s.failed.as_ref().map_or("null".into(), |f| format!("\"{}\"", esc(f))),
        );
    }
    o + "]"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn the_log_says_each_tenth_once() {
        let now = Instant::now();
        let mut s = Step { name: "work", files: 0, of_files: 2, bytes: 0, of_bytes: 1000, began: now, moved: now, over: false, failed: None };
        let (mut told, mut said) = (None, Vec::new());
        for b in 0..=1000 {
            (s.bytes, s.files) = (b, b / 500);
            if b == 450 {
                s.failed = Some("000001.sst: block 1: bad".into());
            }
            said.extend(line(&s, &mut told));
        }
        s.over = true;
        said.extend(line(&s, &mut told));
        assert_eq!(said.len(), 12, "{said:#?}");
        assert!(said[0].contains("begins") && said[1].starts_with("work: 10 %, 0 of 2 files") && said[5].contains("block 1: bad could not") && said[11].contains("not all"), "{said:#?}");
    }
}
