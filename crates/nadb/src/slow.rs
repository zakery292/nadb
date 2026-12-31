//! Which statements read much: each one's blocks and its wait for the disk, a
//! line in the log for one that took long, and the shapes that read most.
//!
//! What leaves here is a statement's shape: its words, with `?` for every
//! value. The shape is made by the tokenizer that the statement was run by, so
//! what is a value is not guessed anew, and only what is surely a name or a
//! word of the language is kept.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nadb_sql::lexer::{tokenize, Tok};
use nadb_store::cpu::Tally;

/// Longer than this is written to the log, in microseconds; 0: nothing is (`--slow-ms`).
pub static LIMIT: AtomicU64 = AtomicU64::new(1_000_000);
/// Of a statement's text, what its shape is made from.
const TEXT: usize = 4096;
/// Of a shape, what is kept.
const SHAPE: usize = 1000;
/// Shapes kept for `most`, and how many it gives.
const SHAPES: usize = 300;
const MOST: usize = 20;
/// Lines in the log in so many seconds.
const LINES: (u64, Duration) = (10, Duration::from_secs(10));

/// One statement on the node that runs it: over when the last holder of its
/// `Reply` lets go.
pub struct Run {
    pub tally: Arc<Tally>,
    began: Instant,
    /// The beginning of its text.
    text: String,
}

impl Run {
    pub fn new(text: &str) -> Run {
        let mut end = text.len().min(TEXT);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Run { tally: Arc::default(), began: Instant::now(), text: text[..end].to_string() }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let (took, limit) = (self.began.elapsed(), LIMIT.load(Relaxed));
        let slow = limit > 0 && took.as_micros() as u64 >= limit;
        if !slow && self.tally.read.load(Relaxed) == 0 {
            return;
        }
        let shape = shape(&self.text);
        if slow {
            if let Some(before) = may_say(&mut lock(&SAID), Instant::now()) {
                // (Not `eprintln!`: it panics where nobody reads the log.)
                let _ = std::io::Write::write_all(&mut std::io::stderr(), (line(&shape, took, &self.tally) + &before + "\n").as_bytes());
            }
        }
        add(&mut lock(&READERS), shape, took, &self.tally);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn line(shape: &str, took: Duration, t: &Tally) -> String {
    format!("nadb: slow statement: {} ms, {} rows given, {} blocks visited, {} blocks read from files, {} ms waiting for those (all its threads added up): {}", took.as_millis(), t.rows.load(Relaxed), t.visited.load(Relaxed), t.read.load(Relaxed), t.wait_us.load(Relaxed) / 1000, shape)
}

/// Since when, lines since then, and slow ones without a line.
static SAID: Mutex<(Option<Instant>, u64, u64)> = Mutex::new((None, 0, 0));

/// May one more line be written? With what is to be said of those that were not.
fn may_say(said: &mut (Option<Instant>, u64, u64), now: Instant) -> Option<String> {
    if said.0.is_none_or(|t| now.duration_since(t) >= LINES.1) {
        (said.0, said.1) = (Some(now), 0);
    }
    if said.1 == LINES.0 {
        said.2 += 1;
        return None;
    }
    said.1 += 1;
    Some(match std::mem::take(&mut said.2) {
        0 => String::new(),
        n => format!(" ({n} other slow statements before it are not in the log)"),
    })
}

#[derive(Clone, Copy, Default)]
struct Sum {
    times: u64,
    ms: f64,
    longest_ms: f64,
    rows: u64,
    visited: u64,
    read: u64,
    wait_us: u64,
}

static READERS: Mutex<Option<HashMap<String, Sum>>> = Mutex::new(None);

fn add(all: &mut Option<HashMap<String, Sum>>, shape: String, took: Duration, t: &Tally) {
    let all = all.get_or_insert_default();
    if all.len() >= SHAPES && !all.contains_key(&shape) {
        // The one that read least makes room: a shape of many small reads may
        // start from nothing again, one that reads much stays.
        if let Some(least) = all.iter().min_by_key(|(_, s)| s.read).map(|(k, _)| k.clone()) {
            all.remove(&least);
        }
    }
    let (s, ms) = (all.entry(shape).or_default(), took.as_secs_f64() * 1e3);
    s.times += 1;
    s.ms += ms;
    s.longest_ms = s.longest_ms.max(ms);
    s.rows += t.rows.load(Relaxed);
    s.visited += t.visited.load(Relaxed);
    s.read += t.read.load(Relaxed);
    s.wait_us += t.wait_us.load(Relaxed);
}

/// The shapes that read most blocks from files on this node since it started, as JSON.
pub fn most() -> String {
    let mut all: Vec<(String, Sum)> = lock(&READERS).iter().flatten().map(|(k, s)| (k.clone(), *s)).collect();
    all.sort_by_key(|(_, s)| std::cmp::Reverse(s.read));
    let mut o = String::from("{\"ok\":true,\"statements\":[");
    for (i, (shape, s)) in all.iter().take(MOST).enumerate() {
        let _ = write!(o, "{}{{\"shape\":\"{}\",\"times\":{},\"ms\":{:.1},\"longest_ms\":{:.1},\"rows\":{},\"blocks_visited\":{},\"blocks_read\":{},\"disk_wait_ms\":{:.1}}}", if i > 0 { "," } else { "" }, crate::server::esc(shape), s.times, s.ms, s.longest_ms, s.rows, s.visited, s.read, s.wait_us as f64 / 1e3);
    }
    o + "]}"
}

/// A name or word that is nothing else: letters of ASCII first.
fn plain(w: &str) -> bool {
    !w.starts_with(|c: char| c.is_ascii_digit()) && w.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'@' | b'.'))
}

/// `sql` with `?` for each value, and one for a list of them.
pub fn shape(sql: &str) -> String {
    let (tokens, cut) = match tokenize(sql) {
        Ok(t) => (t, sql.len() >= TEXT - 3),
        // (Cut within a text or a comment: up to where that begins.)
        Err(e) => (sql.get(..e.pos).and_then(|s| tokenize(s).ok()).unwrap_or_default(), true),
    };
    let mut out: Vec<String> = Vec::new();
    for t in tokens {
        match t.tok {
            Tok::End => break,
            Tok::Word(w) if w.eq_ignore_ascii_case("NULL") && matches!(out.last().map(String::as_str), Some("(" | ",")) => value(&mut out),
            Tok::Word(w) if plain(&w) => out.push(w),
            // (A name that is not a plain one may be made from data, as the columns of a pivot are.)
            Tok::Quoted(w) if !w.is_empty() && plain(&w) => out.push(w),
            Tok::Word(_) | Tok::Quoted(_) => out.push("?".into()),
            Tok::Str(_) | Tok::Num(_) => value(&mut out),
            Tok::Sym(s) => {
                out.push(s.into());
                // (?), (?) and so on: the rows of an INSERT.
                let n = out.len();
                if s == ")" && n >= 7 && out[n - 4] == "," && out[n - 7] == "(" && out[n - 6].starts_with('?') && out[n - 5] == ")" && out[n - 3] == "(" && out[n - 2].starts_with('?') {
                    out.truncate(n - 4);
                }
            }
        }
    }
    // Others may name an account or hold a password where no value is: only what they are.
    let first = out.iter().find(|w| *w != "(").map(|w| w.to_ascii_uppercase()).unwrap_or_default();
    if !matches!(first.as_str(), "SELECT" | "WITH" | "TABLE" | "VALUES" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE") {
        return if first.bytes().all(|b| b.is_ascii_alphabetic()) && !first.is_empty() { format!("{first} ...") } else { "...".into() };
    }
    let mut s = String::new();
    for (i, w) in out.iter().enumerate() {
        let tight = matches!(w.as_str(), "," | ")" | "." | ";") || (i > 0 && matches!(out[i - 1].as_str(), "(" | "."));
        if i > 0 && !tight {
            s.push(' ');
        }
        s.push_str(w);
        if s.len() > SHAPE {
            s.truncate(SHAPE); // (all ASCII)
            return s + " ...";
        }
    }
    if cut { s + " ..." } else { s }
}

fn value(out: &mut Vec<String>) {
    let at = |out: &[String], back: usize| out.len().checked_sub(back).map(|i| out[i].clone()).unwrap_or_default();
    // The sign of a number.
    if matches!(at(out, 1).as_str(), "-" | "+") && matches!(at(out, 2).as_str(), "(" | "," | "=" | "<" | ">" | "<=" | ">=" | "<>" | "!=") {
        out.pop();
    }
    if at(out, 1) == "," && at(out, 2).starts_with('?') {
        out.pop();
        if let Some(l) = out.last_mut() {
            *l = "?, ...".into();
        }
    } else {
        out.push("?".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        for (sql, is) in [
            ("SELECT a, `b` FROM t WHERE id = 5 AND n > -7 LIMIT 10", "SELECT a, b FROM t WHERE id = ? AND n > ? LIMIT ?"),
            ("select * from d.t where s in ('x','y''s',\"z\") -- hush", "select * from d.t where s in (?, ...)"),
            ("INSERT INTO t (a, b) VALUES (1,'x'), (-2,NULL), (3,'z')", "INSERT INTO t (a, b) VALUES (?, ...)"),
            ("SELECT SUM(a) AS `Jo Bloggs`, X'41', 0x42, b'1', _utf8mb4'x' FROM t", "SELECT SUM (a) AS ?, X ?, ..., b ?, _utf8mb4 ? FROM t"),
            ("CREATE USER jo IDENTIFIED BY 'x'", "CREATE ..."),
            ("SET PASSWORD = 'x'", "SET ..."),
            ("", "..."),
            ("'x'", "..."),
        ] {
            assert_eq!(shape(sql), is, "{sql}");
        }
    }

    /// The rule: no value of a statement gets out, wherever it stands and wherever the text is cut.
    #[test]
    fn no_value_is_ever_in_a_shape() {
        let secrets = ["7391", "SeCrEt", "geheim", "4a4b4c"];
        let texts = [
            "SELECT 'SeCrEt', \"SeCrEt\", 7391, -7391, 7391.5, .7391, 7391e7, 0x7391, X'4a4b4c', x'4a4b4c', N'SeCrEt', _latin1'SeCrEt' /* SeCrEt */ -- SeCrEt\n FROM t # SeCrEt",
            "SELECT * FROM t WHERE a = 'it''s SeCrEt' AND b = 'x\\'SeCrEt' AND c LIKE '%SeCrEt%' AND d = DATE'7391-01-01' AND e->'$.SeCrEt' = 7391 AND f REGEXP 'SeCrEt' ESCAPE '7'",
            "INSERT INTO t VALUES (7391,'SeCrEt','\u{e9}SeCrEt'),(7391,'geheim\\\\',NULL) ON DUPLICATE KEY UPDATE a='SeCrEt', b=b+7391",
            "UPDATE t SET a='SeCrEt', b=7391 WHERE `SeCrEt x`=1 AND c IN (7391,7391) LIMIT 7391",
            "/*!40101 SELECT 'SeCrEt' */ ", "WITH q AS (SELECT 7391 AS n) SELECT 'SeCrEt' FROM q", "SELECT 1 AS 'SeCrEt', 1 'SeCrEt', 1 AS `SeCrEt \u{e9}`",
            "CREATE USER 'SeCrEt'@'7391' IDENTIFIED BY 'geheim'", "SET PASSWORD FOR SeCrEt = 'geheim'", "GRANT ALL ON a.* TO SeCrEt", "PREPARE s FROM 'SELECT 7391'", "LOAD DATA INFILE 'SeCrEt' INTO TABLE t", "SELECT 7391SeCrEt, 'x' 'SeCrEt'",
        ];
        for text in texts {
            for end in (0..=text.len()).filter(|e| text.is_char_boundary(*e)) {
                let s = shape(&text[..end]);
                for bad in secrets.iter().chain(&["739", "4a4"]) {
                    assert!(!s.contains(bad), "{bad} of {:?} is in {s:?}", &text[..end]);
                }
            }
            // The same for one cut because it is long, in the line and in the list.
            let long = format!("SELECT {} {text}", "'SeCrEt', 7391, ".repeat(400));
            let run = Run::new(&long);
            assert!(run.text.len() <= TEXT);
            let said = line(&shape(&run.text), Duration::from_secs(2), &run.tally);
            run.tally.read.store(u64::MAX / 1000, Relaxed);
            drop(run);
            assert!(secrets.iter().all(|s| !said.contains(s)) && said.contains("2000 ms"), "{said}");
        }
        let list = most();
        assert!(secrets.iter().all(|s| !list.contains(s)) && list.contains("SELECT ?, ..."), "{list}");
    }

    #[test]
    fn those_that_read_most_stay_and_memory_is_bounded() {
        let mut all = None;
        let t = Tally::default();
        t.read.store(1_000_000, Relaxed);
        add(&mut all, "big".into(), Duration::from_millis(3), &t);
        t.read.store(1, Relaxed);
        for i in 0..5_000 {
            add(&mut all, format!("small {i}"), Duration::ZERO, &t);
        }
        let all = all.unwrap();
        assert!(all.len() == SHAPES && all["big"].read == 1_000_000);
        assert!(shape(&format!("SELECT {} FROM t", "a, ".repeat(1300))).len() <= SHAPE + 4);
    }

    #[test]
    fn a_flood_of_slow_ones_is_ten_lines() {
        let (mut said, now) = ((None, 0, 0), Instant::now());
        assert_eq!((0..1000).filter(|_| may_say(&mut said, now).is_some()).count(), 10);
        let next = may_say(&mut said, now + LINES.1).unwrap();
        assert!(next.contains("990 other"), "{next}");
        assert_eq!(may_say(&mut said, now + LINES.1).unwrap(), "");
    }
}
